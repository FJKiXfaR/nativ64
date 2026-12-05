//! `ntdll`: the native API functions a title calls by name (a .NET runtime's directory
//! enumeration P/Invokes `NtQueryDirectoryFile`).
//!
//! `NtQueryDirectoryFile` lists the directory a `CreateFileW` handle opened (with
//! `FILE_FLAG_BACKUP_SEMANTICS`), synchronously: the event and the APC are ignored. The entries
//! are read once, at the first call (or a restart), from the host directory the descriptor
//! names, `.` and `..` first as Windows returns them; later calls continue from where the
//! previous one stopped. Information classes 1 (`FileDirectoryInformation`), 2
//! (`FileFullDirectoryInformation`) and 3 (`FileBothDirectoryInformation`, no short names) are
//! answered.

use std::collections::HashMap;
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;
use std::sync::Mutex;

pub(crate) const STATUS_SUCCESS: u32 = 0;
pub(crate) const STATUS_BUFFER_OVERFLOW: u32 = 0x8000_0005;
pub(crate) const STATUS_NO_MORE_FILES: u32 = 0x8000_0006;
pub(crate) const STATUS_INVALID_INFO_CLASS: u32 = 0xc000_0003;
pub(crate) const STATUS_INVALID_HANDLE: u32 = 0xc000_0008;
pub(crate) const STATUS_INVALID_PARAMETER: u32 = 0xc000_000d;
pub(crate) const STATUS_NO_SUCH_FILE: u32 = 0xc000_000f;

/// One directory entry, as the information records need it.
struct Entry {
    name: Vec<u16>,
    attributes: u32,
    size: u64,
    created: u64,
    accessed: u64,
    written: u64,
}

/// An enumeration in progress: the handle's file object (so a reused handle value starts a
/// new one), the entries and the next one to return.
struct Cursor {
    object: usize,
    entries: Vec<Entry>,
    next: usize,
}

static CURSORS: Mutex<Option<HashMap<usize, Cursor>>> = Mutex::new(None);

fn entry(name: &str, m: &std::fs::Metadata) -> Entry {
    use crate::api_ms_win_core_file::{attrs_of, filetime};
    Entry {
        name: name.encode_utf16().collect(),
        attributes: attrs_of(m),
        size: if m.is_dir() { 0 } else { m.len() },
        created: filetime(m.ctime(), m.ctime_nsec()),
        accessed: filetime(m.atime(), m.atime_nsec()),
        written: filetime(m.mtime(), m.mtime_nsec()),
    }
}

/// The entries of the directory open as `fd` that match `pattern` (`None`: all), `.` and `..`
/// first, then the rest sorted by name. `None` when `fd` is not a directory.
fn list(fd: i32, pattern: Option<&str>) -> Option<Vec<Entry>> {
    let dir = std::path::PathBuf::from(format!("/proc/self/fd/{fd}"));
    let me = std::fs::metadata(&dir).ok().filter(|m| m.is_dir())?;
    let parent = std::fs::metadata(dir.join("..")).unwrap_or_else(|_| me.clone());
    let keep = |n: &str| pattern.is_none_or(|p| crate::api_ms_win_core_file::wild_match(p, n));
    let mut out = Vec::new();
    for (n, m) in [(".", &me), ("..", &parent)] {
        if keep(n) {
            out.push(entry(n, m));
        }
    }
    let mut rest: Vec<Entry> = std::fs::read_dir(&dir)
        .ok()?
        .flatten()
        .filter_map(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            let m = std::fs::metadata(e.path()).ok()?;
            keep(&n).then(|| entry(&n, &m))
        })
        .collect();
    rest.sort_by(|a, b| a.name.cmp(&b.name));
    out.extend(rest);
    Some(out)
}

/// The fixed part of a record of `class` (the name follows it), or `None` for a class not
/// answered.
fn fixed_size(class: u32) -> Option<usize> {
    match class {
        1 => Some(64),
        2 => Some(68),
        3 => Some(94),
        _ => None,
    }
}

/// Writes `e` as a record of `class` at `out` (which has room for it), `NextEntryOffset` 0.
unsafe fn write_record(out: *mut u8, class: u32, index: u32, e: &Entry) {
    let fixed = fixed_size(class).unwrap_or(64);
    std::ptr::write_bytes(out, 0, fixed);
    let put32 = |o: usize, v: u32| (out.add(o) as *mut u32).write_unaligned(v);
    let put64 = |o: usize, v: u64| (out.add(o) as *mut u64).write_unaligned(v);
    put32(4, index);
    put64(8, e.created);
    put64(16, e.accessed);
    put64(24, e.written);
    put64(32, e.written);
    put64(40, e.size);
    put64(48, e.size.div_ceil(4096) * 4096);
    put32(56, e.attributes);
    put32(60, (e.name.len() * 2) as u32);
    std::ptr::copy_nonoverlapping(
        e.name.as_ptr() as *const u8,
        out.add(fixed),
        e.name.len() * 2,
    );
}

/// A `UNICODE_STRING` (length in bytes, max length, buffer) as text; `None` for NULL or empty.
unsafe fn unicode_string(p: *const u8) -> Option<String> {
    if p.is_null() {
        return None;
    }
    let len = (p as *const u16).read_unaligned() as usize / 2;
    let buf = (p.add(8) as *const *const u16).read_unaligned();
    (len > 0 && !buf.is_null())
        .then(|| String::from_utf16_lossy(std::slice::from_raw_parts(buf, len)))
}

/// Fills `buf` with the next entries of the enumeration on `h`; the status and the number of
/// bytes written.
unsafe fn query_directory(
    h: usize,
    buf: *mut u8,
    size: usize,
    class: u32,
    single: bool,
    pattern: Option<String>,
    restart: bool,
) -> (u32, usize) {
    let Some(fixed) = fixed_size(class) else {
        return (STATUS_INVALID_INFO_CLASS, 0);
    };
    if buf.is_null() {
        return (STATUS_INVALID_PARAMETER, 0);
    }
    let Some((fd, object)) =
        crate::handles::with_file(h, |f| (f.fd.as_raw_fd(), f as *const _ as usize))
    else {
        return (STATUS_INVALID_HANDLE, 0);
    };
    let mut guard = CURSORS.lock().unwrap_or_else(|e| e.into_inner());
    let cursors = guard.get_or_insert_with(HashMap::new);
    let fresh = restart || cursors.get(&h).is_none_or(|c| c.object != object);
    if fresh {
        let Some(entries) = list(fd, pattern.as_deref()) else {
            return (STATUS_INVALID_PARAMETER, 0);
        };
        if entries.is_empty() {
            cursors.remove(&h);
            return (STATUS_NO_SUCH_FILE, 0);
        }
        cursors.insert(
            h,
            Cursor {
                object,
                entries,
                next: 0,
            },
        );
    }
    let c = cursors.get_mut(&h).expect("cursor present");
    if c.next >= c.entries.len() {
        return (STATUS_NO_MORE_FILES, 0);
    }
    let mut used = 0usize;
    let mut last: Option<usize> = None;
    while c.next < c.entries.len() {
        let e = &c.entries[c.next];
        let start = used.next_multiple_of(8);
        let len = fixed + e.name.len() * 2;
        if start + len > size {
            break;
        }
        if let Some(prev) = last {
            (buf.add(prev) as *mut u32).write_unaligned((start - prev) as u32);
        }
        write_record(buf.add(start), class, c.next as u32, e);
        last = Some(start);
        used = start + len;
        c.next += 1;
        if single {
            break;
        }
    }
    if last.is_none() {
        // Not even one record fits.
        return (STATUS_BUFFER_OVERFLOW, 0);
    }
    (STATUS_SUCCESS, used)
}

crate::win32! {
    module "ntdll";
    // NTSTATUS NtQueryDirectoryFile(FileHandle, Event, ApcRoutine, ApcContext, IoStatusBlock,
    // FileInformation, Length, FileInformationClass, ReturnSingleEntry, FileName, RestartScan).
    Native fn NtQueryDirectoryFile(h: usize, _event: usize, _apc: usize, _apc_ctx: usize, iosb: *mut u64, buf: *mut u8, size: u32, class: u32, single: u8, name: *const u8, restart: u8) -> u32 {
        let (status, used) = query_directory(
            h,
            buf,
            size as usize,
            class,
            single != 0,
            unicode_string(name),
            restart != 0,
        );
        if !iosb.is_null() {
            iosb.write_unaligned(status as u64);
            iosb.add(1).write_unaligned(used as u64);
        }
        status
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(buf: &[u8], class: u32) -> Vec<String> {
        let fixed = fixed_size(class).unwrap();
        let mut out = Vec::new();
        let mut at = 0usize;
        loop {
            let next = u32::from_le_bytes(buf[at..at + 4].try_into().unwrap()) as usize;
            let len = u32::from_le_bytes(buf[at + 60..at + 64].try_into().unwrap()) as usize;
            let units: Vec<u16> = buf[at + fixed..at + fixed + len]
                .chunks(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect();
            out.push(String::from_utf16_lossy(&units));
            if next == 0 {
                break;
            }
            at += next;
        }
        out
    }

    #[test]
    fn lists_a_directory_handle_then_reports_the_end() {
        let dir = std::env::temp_dir().join(format!("nativ64-ntqdf-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("b.sav"), b"12345").unwrap();
        let f = std::fs::File::open(&dir).unwrap();
        let h = crate::handles::create_file_handle(f.into());
        let mut buf = vec![0u8; 4096];
        let mut iosb = [0u64; 2];
        unsafe {
            let q = |buf: &mut Vec<u8>, iosb: &mut [u64; 2], single: u8, restart: u8| {
                NtQueryDirectoryFile(
                    h,
                    0,
                    0,
                    0,
                    iosb.as_mut_ptr(),
                    buf.as_mut_ptr(),
                    buf.len() as u32,
                    2,
                    single,
                    std::ptr::null(),
                    restart,
                )
            };
            assert_eq!(q(&mut buf, &mut iosb, 0, 0), STATUS_SUCCESS);
            assert_eq!(names(&buf, 2), [".", "..", "b.sav", "sub"]);
            assert!(iosb[1] > 0);
            // `b.sav`, the third record: its size and attributes.
            let at = 2 * 72;
            assert_eq!(
                u64::from_le_bytes(buf[at + 40..at + 48].try_into().unwrap()),
                5
            );
            assert_eq!(
                u32::from_le_bytes(buf[at + 56..at + 60].try_into().unwrap()) & 0x10,
                0
            );
            assert_eq!(q(&mut buf, &mut iosb, 0, 0), STATUS_NO_MORE_FILES);
            assert_eq!(iosb[0], STATUS_NO_MORE_FILES as u64);
            // A restart lists again; a single entry at a time.
            assert_eq!(q(&mut buf, &mut iosb, 1, 1), STATUS_SUCCESS);
            assert_eq!(names(&buf, 2), ["."]);
            // A class not answered.
            let r = NtQueryDirectoryFile(
                h,
                0,
                0,
                0,
                iosb.as_mut_ptr(),
                buf.as_mut_ptr(),
                4096,
                60,
                0,
                std::ptr::null(),
                1,
            );
            assert_eq!(r, STATUS_INVALID_INFO_CLASS);
        }
        crate::handles::close_handle(h);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_pattern_filters_and_no_match_is_no_such_file() {
        let dir = std::env::temp_dir().join(format!("nativ64-ntqdf-p-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.sav"), b"").unwrap();
        std::fs::write(dir.join("a.txt"), b"").unwrap();
        let f = std::fs::File::open(&dir).unwrap();
        let h = crate::handles::create_file_handle(f.into());
        let mut buf = vec![0u8; 4096];
        let mut iosb = [0u64; 2];
        let pat = |s: &str| -> (Vec<u16>, [u8; 16]) {
            let w: Vec<u16> = s.encode_utf16().collect();
            let mut u = [0u8; 16];
            u[0..2].copy_from_slice(&((w.len() * 2) as u16).to_le_bytes());
            u[2..4].copy_from_slice(&((w.len() * 2) as u16).to_le_bytes());
            (w, u)
        };
        unsafe {
            let (w, mut u) = pat("*.SAV");
            u[8..16].copy_from_slice(&(w.as_ptr() as u64).to_le_bytes());
            let r = NtQueryDirectoryFile(
                h,
                0,
                0,
                0,
                iosb.as_mut_ptr(),
                buf.as_mut_ptr(),
                4096,
                1,
                0,
                u.as_ptr(),
                1,
            );
            assert_eq!(r, STATUS_SUCCESS);
            assert_eq!(names(&buf, 1), ["a.sav"]);
            let (w, mut u) = pat("*.none");
            u[8..16].copy_from_slice(&(w.as_ptr() as u64).to_le_bytes());
            let r = NtQueryDirectoryFile(
                h,
                0,
                0,
                0,
                iosb.as_mut_ptr(),
                buf.as_mut_ptr(),
                4096,
                1,
                0,
                u.as_ptr(),
                1,
            );
            assert_eq!(r, STATUS_NO_SUCH_FILE);
        }
        crate::handles::close_handle(h);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn module_is_registered() {
        assert!(crate::lookup("ntdll.dll", "NtQueryDirectoryFile").is_some());
    }
}
