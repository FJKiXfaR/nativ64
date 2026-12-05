//! More of `api-ms-win-core-file` (and `-l2`): sizes and pointers, handle information, paths,
//! the temporary directory, drives, copy / move / replace. Same path rule as
//! [`crate::api_ms_win_core_file`] (reads see the write directory first, anything that
//! changes a file lives under the write directory).
//!
//! Paths the process asks for are reported Windows-style on a single fixed drive:
//! `GetTempPathW` is `C:\Users\Player\AppData\Local\Temp\` (so a temp file is created under
//! the write directory), `GetDriveTypeW` says `C:` is a fixed disk and `GetLogicalDrives` only
//! has bit 2. A host path (leading `/`) is reported as it is. Not modelled: `GetFinalPathNameByHandleW`
//! (handles do not remember a path: `ERROR_NOT_SUPPORTED`), `GetFileInformationByHandleEx`
//! other than the basic and standard classes, hard links, and file attributes other than
//! read-only (`SetFileAttributesW` changes only that bit).

use crate::api_ms_win_core_errorhandling::set_last_error;
use crate::api_ms_win_core_file::{
    attributes, errno, exists_in_view, filetime, io_error, last_error_of, missing_error, move_file,
    open_path, prepare_parent, stat_path, write_target,
};
use crate::handles::{self, ERROR_INVALID_PARAMETER};
use std::ffi::c_void;
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;

const INVALID_FILE_SIZE: u32 = 0xFFFF_FFFF;
const INVALID_SET_FILE_POINTER: u32 = 0xFFFF_FFFF;
const INVALID_FILE_ATTRIBUTES: u32 = 0xFFFF_FFFF;
const FILE_ATTRIBUTE_READONLY: u32 = 1;
const ERROR_ACCESS_DENIED: u32 = 5;
const ERROR_NOT_SUPPORTED: u32 = 50;
const ERROR_ALREADY_EXISTS: u32 = 183;
const ERROR_INSUFFICIENT_BUFFER: u32 = 122;
const ERROR_BUFFER_OVERFLOW: u32 = 111;
const MOVEFILE_REPLACE_EXISTING: u32 = 1;
const GENERIC_READ: u32 = 0x8000_0000;
const OPEN_EXISTING: u32 = 3;
const CREATE_NEW: u32 = 1;
const DRIVE_FIXED: u32 = 3;
const TEMP_DIR: &str = "C:\\Users\\Player\\AppData\\Local\\Temp\\";

/// The current directory as a title path; starts as the package root, `C:\`.
pub(crate) fn current_dir() -> String {
    crate::api_ms_win_core_processenvironment::current_dir()
}

fn is_absolute(p: &str) -> bool {
    let b = p.as_bytes();
    p.starts_with('/')
        || p.starts_with('\\')
        || (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':')
}

/// `path` unchanged when it is absolute (a drive, a root, a host path, a namespace), else made
/// absolute against the current directory: how every file API sees a relative name.
pub(crate) fn resolve_relative(path: &str) -> std::borrow::Cow<'_, str> {
    if path.is_empty() || is_absolute(path) {
        path.into()
    } else {
        full_path(path).into()
    }
}

/// `path` made absolute against the current directory, with `.` and `..` resolved and
/// repeated separators collapsed. A host path keeps `/`, a Windows path gets `\`.
pub(crate) fn full_path(path: &str) -> String {
    let joined = if is_absolute(path) && !(path.starts_with('\\') && !path.starts_with("\\\\")) {
        path.to_string()
    } else {
        let cwd = current_dir();
        // A rooted path without a drive (`\x`) keeps the current drive.
        if path.starts_with('\\') {
            let drive = if cwd.as_bytes().get(1) == Some(&b':') {
                &cwd[..2]
            } else {
                ""
            };
            format!("{drive}{path}")
        } else {
            format!("{}/{}", cwd.trim_end_matches(['/', '\\']), path)
        }
    };
    let host = joined.starts_with('/');
    let (prefix, rest) = if host {
        ("", &joined[..])
    } else if joined.len() >= 2 && joined.as_bytes()[1] == b':' {
        (&joined[..2], &joined[2..])
    } else {
        ("", &joined[..])
    };
    let mut parts: Vec<&str> = Vec::new();
    for c in rest.split(['/', '\\']) {
        match c {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            c => parts.push(c),
        }
    }
    if host {
        format!("/{}", parts.join("/"))
    } else {
        format!("{prefix}\\{}", parts.join("\\"))
    }
}

/// Copies `s` as UTF-16 plus a NUL into `buf` (`size` units); the length without the NUL, or
/// the size needed with it when `size` is too small (nothing written then).
unsafe fn put_wide(s: &str, buf: *mut u16, size: u32) -> u32 {
    let w: Vec<u16> = s.encode_utf16().collect();
    if buf.is_null() || w.len() >= size as usize {
        return w.len() as u32 + 1;
    }
    std::ptr::copy_nonoverlapping(w.as_ptr(), buf, w.len());
    buf.add(w.len()).write_unaligned(0);
    w.len() as u32
}

fn status(r: Result<(), u32>) -> i32 {
    match r {
        Ok(()) => 1,
        Err(e) => {
            set_last_error(e);
            0
        }
    }
}

/// Copies the file at `from` (read view) to `to` (write directory).
fn copy_file(from: &str, to: &str, fail_if_exists: bool) -> Result<(), u32> {
    let m = stat_path(from).map_err(|e| io_error(&e))?;
    if m.is_dir() {
        return Err(ERROR_ACCESS_DENIED);
    }
    if exists_in_view(to) && fail_if_exists {
        return Err(80); // ERROR_FILE_EXISTS
    }
    let dst = write_target(to)?;
    prepare_parent(to, &dst)?;
    let (src, _) = open_path(from, GENERIC_READ, OPEN_EXISTING)?;
    let mut input = std::fs::File::from(src);
    let mut output = std::fs::File::create(&dst).map_err(|e| io_error(&e))?;
    std::io::copy(&mut input, &mut output).map_err(|e| io_error(&e))?;
    Ok(())
}

win32! {
    module "api-ms-win-core-file" => "kernel32";
    // The low half of the size; the high half goes to `high` when it is not NULL.
    Native fn GetFileSize(h: usize, high: *mut u32) -> u32 {
        let r = handles::with_file(h, |f| {
            let mut st: libc::stat = std::mem::zeroed();
            (libc::fstat(f.fd.as_raw_fd(), &mut st) == 0).then_some(st.st_size as u64)
        });
        match r {
            Some(Some(size)) => {
                if !high.is_null() {
                    high.write_unaligned((size >> 32) as u32);
                }
                set_last_error(0);
                size as u32
            }
            Some(None) => {
                set_last_error(last_error_of(errno()));
                INVALID_FILE_SIZE
            }
            None => INVALID_FILE_SIZE,
        }
    }
    // `distance_high` (when not NULL) extends the distance to 64 bits and receives the new
    // high half. method: 0 begin, 1 current, 2 end.
    Native fn SetFilePointer(h: usize, distance: i32, distance_high: *mut i32, method: u32) -> u32 {
        let wide = if distance_high.is_null() {
            distance as i64
        } else {
            (distance_high.read_unaligned() as i64) << 32 | distance as u32 as i64
        };
        let r = handles::with_file(h, |f| {
            let mut pos = f.pos.lock().unwrap_or_else(|e| e.into_inner());
            let base = match method {
                0 => 0,
                1 => *pos as i64,
                2 => {
                    let mut st: libc::stat = std::mem::zeroed();
                    if libc::fstat(f.fd.as_raw_fd(), &mut st) != 0 {
                        return None;
                    }
                    st.st_size
                }
                _ => return None,
            };
            let new = base.checked_add(wide).filter(|n| *n >= 0)?;
            *pos = new as u64;
            Some(new)
        });
        match r {
            Some(Some(new)) => {
                if !distance_high.is_null() {
                    distance_high.write_unaligned((new >> 32) as i32);
                }
                set_last_error(0);
                new as u32
            }
            Some(None) => {
                set_last_error(ERROR_INVALID_PARAMETER);
                INVALID_SET_FILE_POINTER
            }
            None => INVALID_SET_FILE_POINTER,
        }
    }
    Native fn CreateFileA(path: *const u8, access: u32, share: u32, security: *const c_void, disposition: u32, flags: u32, template: usize) -> usize {
        let Some(p) = handles::name_a(path) else {
            set_last_error(ERROR_INVALID_PARAMETER);
            return usize::MAX;
        };
        let w: Vec<u16> = p.encode_utf16().chain(Some(0)).collect();
        crate::api_ms_win_core_file::CreateFileW(w.as_ptr(), access, share, security, disposition, flags, template)
    }
    // BY_HANDLE_FILE_INFORMATION (52 bytes). The index is the inode.
    Native fn GetFileInformationByHandle(h: usize, out: *mut u8) -> i32 {
        if out.is_null() {
            set_last_error(ERROR_INVALID_PARAMETER);
            return 0;
        }
        let r = handles::with_file(h, |f| {
            let mut st: libc::stat = std::mem::zeroed();
            (libc::fstat(f.fd.as_raw_fd(), &mut st) == 0).then_some(st)
        });
        let Some(Some(st)) = r else {
            if r.is_some() {
                set_last_error(last_error_of(errno()));
            }
            return 0;
        };
        let mut info = [0u8; 52];
        let attrs = if st.st_mode & libc::S_IFMT == libc::S_IFDIR { 0x10 } else { 0x80 }
            | if st.st_mode & 0o222 == 0 { FILE_ATTRIBUTE_READONLY } else { 0 };
        let attrs = if attrs & FILE_ATTRIBUTE_READONLY != 0 { attrs & !0x80 } else { attrs };
        info[0..4].copy_from_slice(&attrs.to_le_bytes());
        info[4..12].copy_from_slice(&filetime(st.st_ctime, st.st_ctime_nsec).to_le_bytes());
        info[12..20].copy_from_slice(&filetime(st.st_atime, st.st_atime_nsec).to_le_bytes());
        info[20..28].copy_from_slice(&filetime(st.st_mtime, st.st_mtime_nsec).to_le_bytes());
        info[28..32].copy_from_slice(&(st.st_dev as u32).to_le_bytes());
        info[32..36].copy_from_slice(&((st.st_size as u64 >> 32) as u32).to_le_bytes());
        info[36..40].copy_from_slice(&(st.st_size as u32).to_le_bytes());
        info[40..44].copy_from_slice(&(st.st_nlink as u32).to_le_bytes());
        info[44..48].copy_from_slice(&((st.st_ino >> 32) as u32).to_le_bytes());
        info[48..52].copy_from_slice(&(st.st_ino as u32).to_le_bytes());
        std::ptr::copy_nonoverlapping(info.as_ptr(), out, 52);
        1
    }
    // Only the read-only bit changes, and only for a file under the write directory (a package
    // file is read-only already: asking for the same state succeeds).
    Native fn SetFileAttributesW(path: *const u16, attrs: u32) -> i32 {
        let Some(p) = handles::name_w(path) else {
            set_last_error(ERROR_INVALID_PARAMETER);
            return 0;
        };
        if attributes(&p) == INVALID_FILE_ATTRIBUTES {
            set_last_error(missing_error(&p));
            return 0;
        }
        let Some(host) = crate::paths::map_write_path(&resolve_relative(&p)).filter(|h| h.exists()) else {
            return 1;
        };
        let Ok(m) = std::fs::metadata(&host) else {
            return 1;
        };
        let mut perm = m.permissions();
        let mode = m.mode();
        let new = if attrs & FILE_ATTRIBUTE_READONLY != 0 { mode & !0o222 } else { mode | 0o200 };
        std::os::unix::fs::PermissionsExt::set_mode(&mut perm, new);
        status(std::fs::set_permissions(&host, perm).map_err(|e| io_error(&e)))
    }
    // Times are not stored: the call succeeds for a real file handle.
    Native fn SetFileTime(h: usize, _created: *const u64, _accessed: *const u64, _written: *const u64) -> i32 {
        handles::with_file(h, |_| 1).unwrap_or(0)
    }
    Native fn GetFullPathNameW(path: *const u16, size: u32, buf: *mut u16, file_part: *mut *mut u16) -> u32 {
        let Some(p) = handles::name_w(path).filter(|p| !p.is_empty()) else {
            set_last_error(ERROR_INVALID_PARAMETER);
            return 0;
        };
        let full = full_path(&p);
        let n = put_wide(&full, buf, size);
        if !file_part.is_null() {
            let ok = !buf.is_null() && (n as usize) < size as usize;
            file_part.write_unaligned(if ok && !full.ends_with(['\\', '/']) {
                let sep = full.rfind(['\\', '/']).map_or(0, |i| i + 1);
                buf.add(full[..sep].encode_utf16().count())
            } else {
                std::ptr::null_mut()
            });
        }
        n
    }
    // Short names do not exist here: the long name is the path itself (made absolute), if it exists.
    Native fn GetLongPathNameW(path: *const u16, buf: *mut u16, size: u32) -> u32 {
        let Some(p) = handles::name_w(path).filter(|p| !p.is_empty()) else {
            set_last_error(ERROR_INVALID_PARAMETER);
            return 0;
        };
        let full = full_path(&p);
        if attributes(&full) == INVALID_FILE_ATTRIBUTES {
            set_last_error(missing_error(&full));
            return 0;
        }
        put_wide(&full, buf, size)
    }
    Native fn GetTempPathW(size: u32, buf: *mut u16) -> u32 {
        put_wide(TEMP_DIR, buf, size)
    }
    // `dir\<prefix 3 chars><unique hex>.tmp`; with `unique` 0 a free name is picked and the
    // file created; otherwise the name is built and nothing is created.
    Native fn GetTempFileNameW(dir: *const u16, prefix: *const u16, unique: u32, out: *mut u16) -> u32 {
        let (Some(dir), Some(prefix)) = (handles::name_w(dir), handles::name_w(prefix)) else {
            set_last_error(ERROR_INVALID_PARAMETER);
            return 0;
        };
        if out.is_null() {
            set_last_error(ERROR_INVALID_PARAMETER);
            return 0;
        }
        let prefix: String = prefix.chars().take(3).collect();
        let base = dir.trim_end_matches(['\\', '/']);
        let name = |n: u32| format!("{base}\\{prefix}{n:X}.tmp");
        let mut n = unique;
        let path = if unique != 0 {
            name(unique)
        } else {
            let seed = std::process::id() ^ (std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.subsec_nanos()));
            let mut tries = 0u32;
            loop {
                n = ((seed.wrapping_add(tries) & 0xFFFF) | 1).max(1);
                let p = name(n);
                match open_path(&p, 0x4000_0000, CREATE_NEW) {
                    Ok(_) => break p,
                    Err(e) if (e == ERROR_ALREADY_EXISTS || e == 80) && tries < 1000 => tries += 1,
                    Err(e) => {
                        set_last_error(e);
                        return 0;
                    }
                }
            }
        };
        // MAX_PATH units, like the API.
        let w: Vec<u16> = path.encode_utf16().collect();
        if w.len() >= 260 {
            set_last_error(ERROR_BUFFER_OVERFLOW);
            return 0;
        }
        std::ptr::copy_nonoverlapping(w.as_ptr(), out, w.len());
        out.add(w.len()).write_unaligned(0);
        n
    }
    Native fn GetDriveTypeW(root: *const u16) -> u32 {
        let r = handles::name_w(root);
        match r.as_deref() {
            None => DRIVE_FIXED,
            Some(p) if p.is_empty() || p.starts_with('/') => DRIVE_FIXED,
            Some(p) if p.len() >= 2 && p.as_bytes()[1] == b':' && p.as_bytes()[0].eq_ignore_ascii_case(&b'C') => DRIVE_FIXED,
            Some(_) => 1, // DRIVE_NO_ROOT_DIR
        }
    }
    Native fn GetLogicalDrives() -> u32 { 1 << 2 }
    Native fn GetFinalPathNameByHandleW(h: usize, _buf: *mut u16, _size: u32, _flags: u32) -> u32 {
        if handles::with_file(h, |_| ()).is_some() {
            set_last_error(ERROR_NOT_SUPPORTED);
        }
        0
    }
}

pub mod l2 {
    //! `api-ms-win-core-file-l2`: copy, move, replace, reopen and information classes.
    use super::*;

    const FILE_BASIC_INFO: i32 = 0;
    const FILE_STANDARD_INFO: i32 = 1;
    const FILE_END_OF_FILE_INFO: i32 = 6;

    win32! {
        module "api-ms-win-core-file-l2" => "kernel32";
        Native fn CopyFileW(from: *const u16, to: *const u16, fail_if_exists: i32) -> i32 {
            match (handles::name_w(from), handles::name_w(to)) {
                (Some(f), Some(t)) => status(copy_file(&f, &t, fail_if_exists != 0)),
                _ => {
                    set_last_error(ERROR_INVALID_PARAMETER);
                    0
                }
            }
        }
        // The progress routine, cancel flag and data are ignored; COPY_FILE_FAIL_IF_EXISTS (1).
        Native fn CopyFileExW(from: *const u16, to: *const u16, _progress: usize, _data: usize, _cancel: *mut i32, flags: u32) -> i32 {
            match (handles::name_w(from), handles::name_w(to)) {
                (Some(f), Some(t)) => status(copy_file(&f, &t, flags & 1 != 0)),
                _ => {
                    set_last_error(ERROR_INVALID_PARAMETER);
                    0
                }
            }
        }
        Native fn MoveFileW(from: *const u16, to: *const u16) -> i32 {
            match (handles::name_w(from), handles::name_w(to)) {
                (Some(f), Some(t)) => status(move_file(&f, &t, 0)),
                _ => {
                    set_last_error(ERROR_INVALID_PARAMETER);
                    0
                }
            }
        }
        Native fn MoveFileExA(from: *const u8, to: *const u8, flags: u32) -> i32 {
            match (handles::name_a(from), handles::name_a(to)) {
                (Some(f), Some(t)) => status(move_file(&f, &t, flags)),
                _ => {
                    set_last_error(ERROR_INVALID_PARAMETER);
                    0
                }
            }
        }
        // The replacement takes the replaced file's name; the optional backup keeps the old one.
        Native fn ReplaceFileW(replaced: *const u16, replacement: *const u16, backup: *const u16, _flags: u32, _ex: *const c_void, _res: *const c_void) -> i32 {
            let (Some(old), Some(new)) = (handles::name_w(replaced), handles::name_w(replacement)) else {
                set_last_error(ERROR_INVALID_PARAMETER);
                return 0;
            };
            if !exists_in_view(&old) {
                set_last_error(missing_error(&old));
                return 0;
            }
            if let Some(b) = handles::name_w(backup) {
                if let Err(e) = copy_file(&old, &b, false) {
                    set_last_error(e);
                    return 0;
                }
            }
            status(move_file(&new, &old, MOVEFILE_REPLACE_EXISTING))
        }
        // A new handle on the same open file (access and flags are not changed).
        Native fn ReOpenFile(h: usize, _access: u32, _share: u32, _flags: u32) -> usize {
            let Some(fd) = handles::with_file(h, |f| libc::fcntl(f.fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 3)) else {
                return usize::MAX;
            };
            if fd < 0 {
                set_last_error(last_error_of(errno()));
                return usize::MAX;
            }
            handles::create_file_handle(std::os::fd::FromRawFd::from_raw_fd(fd))
        }
        // FileBasicInfo (0, 40 bytes: times, attributes) and FileStandardInfo (1, 24 bytes).
        Native fn GetFileInformationByHandleEx(h: usize, class: i32, out: *mut u8, size: u32) -> i32 {
            let need = match class {
                FILE_BASIC_INFO => 40,
                FILE_STANDARD_INFO => 24,
                _ => {
                    set_last_error(ERROR_NOT_SUPPORTED);
                    return 0;
                }
            };
            if out.is_null() || (size as usize) < need {
                set_last_error(ERROR_INSUFFICIENT_BUFFER);
                return 0;
            }
            let mut by_handle = [0u8; 52];
            if GetFileInformationByHandle(h, by_handle.as_mut_ptr()) == 0 {
                return 0;
            }
            let b = |r: std::ops::Range<usize>| &by_handle[r];
            let mut o = vec![0u8; need];
            if class == FILE_BASIC_INFO {
                o[0..8].copy_from_slice(b(4..12)); // CreationTime
                o[8..16].copy_from_slice(b(12..20)); // LastAccessTime
                o[16..24].copy_from_slice(b(20..28)); // LastWriteTime
                o[24..32].copy_from_slice(b(20..28)); // ChangeTime
                o[32..36].copy_from_slice(b(0..4));
            } else {
                let size = (u32::from_le_bytes(by_handle[32..36].try_into().unwrap()) as u64) << 32
                    | u32::from_le_bytes(by_handle[36..40].try_into().unwrap()) as u64;
                o[0..8].copy_from_slice(&size.to_le_bytes()); // AllocationSize
                o[8..16].copy_from_slice(&size.to_le_bytes()); // EndOfFile
                o[16..20].copy_from_slice(b(40..44)); // NumberOfLinks
                o[21] = (u32::from_le_bytes(by_handle[0..4].try_into().unwrap()) & 0x10 != 0) as u8;
            }
            std::ptr::copy_nonoverlapping(o.as_ptr(), out, need);
            1
        }
        // FileEndOfFileInfo (6) truncates or extends; the basic class is accepted and ignored.
        Native fn SetFileInformationByHandle(h: usize, class: i32, info: *const u8, size: u32) -> i32 {
            match class {
                FILE_END_OF_FILE_INFO if size >= 8 && !info.is_null() => {
                    let len = (info as *const i64).read_unaligned();
                    match handles::with_file(h, |f| libc::ftruncate(f.fd.as_raw_fd(), len as libc::off_t) == 0) {
                        Some(true) => 1,
                        Some(false) => {
                            set_last_error(ERROR_ACCESS_DENIED);
                            0
                        }
                        None => 0,
                    }
                }
                FILE_BASIC_INFO => handles::with_file(h, |_| 1).unwrap_or(0),
                _ => {
                    set_last_error(ERROR_NOT_SUPPORTED);
                    0
                }
            }
        }
        Native fn DeleteVolumeMountPointW(_mount: *const u16) -> i32 {
            set_last_error(ERROR_NOT_SUPPORTED);
            0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::l2::*;
    use super::*;
    use crate::api_ms_win_core_errorhandling::GetLastError;
    use crate::api_ms_win_core_file::tests::sandbox;
    use crate::api_ms_win_core_file::{CreateFileW, GetFileAttributesW, ReadFile, WriteFile};

    fn w(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }
    fn read_back(path: &str) -> String {
        std::fs::read_to_string(crate::paths::map_write_path(path).unwrap()).unwrap()
    }

    #[test]
    fn full_paths_resolve_dots_and_keep_the_style() {
        let _g = crate::paths::MAIN_MODULE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        assert_eq!(full_path("/a/b/../c//d/."), "/a/c/d");
        assert_eq!(full_path("C:\\x\\..\\y\\z.txt"), "C:\\y\\z.txt");
        assert_eq!(full_path("C:/up/../../top"), "C:\\top");
        // Relative paths hang off the current directory.
        crate::api_ms_win_core_processenvironment::reset_current_dir_for_tests();
        assert_eq!(current_dir(), "C:\\");
        assert_eq!(full_path("sub\\f"), "C:\\sub\\f");
        assert_eq!(full_path("saves"), "C:\\saves");
        assert_eq!(full_path("\\x"), "C:\\x");
        unsafe {
            let mut buf = [0u16; 64];
            let src = w("/t/dir/file.bin");
            let mut part: *mut u16 = std::ptr::null_mut();
            assert_eq!(
                GetFullPathNameW(src.as_ptr(), 64, buf.as_mut_ptr(), &mut part),
                15
            );
            assert_eq!(String::from_utf16_lossy(&buf[..15]), "/t/dir/file.bin");
            assert_eq!(part.offset_from(buf.as_ptr()), 7);
            // Too small: the size needed, nothing written, no file part.
            assert_eq!(
                GetFullPathNameW(src.as_ptr(), 4, buf.as_mut_ptr(), &mut part),
                16
            );
            assert!(part.is_null());
            assert_eq!(
                GetFullPathNameW(w("").as_ptr(), 64, buf.as_mut_ptr(), &mut part),
                0
            );
            assert_eq!(GetLastError(), ERROR_INVALID_PARAMETER);
        }
    }

    #[test]
    fn temp_path_drives_and_temp_names() {
        unsafe {
            let mut buf = [0u16; 128];
            let n = GetTempPathW(128, buf.as_mut_ptr()) as usize;
            assert_eq!(String::from_utf16_lossy(&buf[..n]), TEMP_DIR);
            assert_eq!(GetTempPathW(4, buf.as_mut_ptr()), n as u32 + 1);
            assert_eq!(GetLogicalDrives(), 4);
            assert_eq!(GetDriveTypeW(w("C:\\").as_ptr()), DRIVE_FIXED);
            assert_eq!(GetDriveTypeW(w("Z:\\").as_ptr()), 1);
            let mut name = [0u16; 260];
            assert_eq!(
                GetTempFileNameW(
                    w("C:\\tmp\\").as_ptr(),
                    w("abcdef").as_ptr(),
                    0x2a,
                    name.as_mut_ptr()
                ),
                0x2a
            );
            let end = name.iter().position(|&c| c == 0).unwrap();
            assert_eq!(String::from_utf16_lossy(&name[..end]), "C:\\tmp\\abc2A.tmp");
        }
    }

    #[test]
    fn size_pointer_information_and_reopen() {
        let dir = std::env::temp_dir().join(format!("nativ64-ext-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("data.bin");
        std::fs::write(&f, b"0123456789").unwrap();
        unsafe {
            let p = w(f.to_str().unwrap());
            let h = CreateFileW(
                p.as_ptr(),
                GENERIC_READ,
                1,
                std::ptr::null(),
                OPEN_EXISTING,
                0,
                0,
            );
            assert_ne!(h, usize::MAX);
            let mut high = 77u32;
            assert_eq!(GetFileSize(h, &mut high), 10);
            assert_eq!(high, 0);
            assert_eq!(SetFilePointer(h, -3, std::ptr::null_mut(), 2), 7);
            let mut b = [0u8; 8];
            let mut got = 0u32;
            assert_eq!(
                ReadFile(h, b.as_mut_ptr(), 8, &mut got, std::ptr::null()),
                1
            );
            assert_eq!(&b[..got as usize], b"789");
            // A negative result is refused.
            assert_eq!(
                SetFilePointer(h, -1, std::ptr::null_mut(), 0),
                INVALID_SET_FILE_POINTER
            );
            assert_eq!(GetLastError(), ERROR_INVALID_PARAMETER);
            let mut info = [0u8; 52];
            assert_eq!(GetFileInformationByHandle(h, info.as_mut_ptr()), 1);
            assert_eq!(u32::from_le_bytes(info[36..40].try_into().unwrap()), 10);
            assert_eq!(u32::from_le_bytes(info[40..44].try_into().unwrap()), 1);
            let mut std_info = [0u8; 24];
            assert_eq!(
                GetFileInformationByHandleEx(h, 1, std_info.as_mut_ptr(), 24),
                1
            );
            assert_eq!(u64::from_le_bytes(std_info[8..16].try_into().unwrap()), 10);
            assert_eq!(
                GetFileInformationByHandleEx(h, 1, std_info.as_mut_ptr(), 8),
                0
            );
            assert_eq!(GetLastError(), ERROR_INSUFFICIENT_BUFFER);
            let h2 = ReOpenFile(h, 0, 0, 0);
            assert_ne!(h2, usize::MAX);
            assert_eq!(GetFileSize(h2, std::ptr::null_mut()), 10);
            assert_eq!(
                GetFileSize(0xdead_0000, std::ptr::null_mut()),
                INVALID_FILE_SIZE
            );
            assert_eq!(
                GetFileInformationByHandle(0xdead_0000, info.as_mut_ptr()),
                0
            );
            crate::api_ms_win_core_handle::CloseHandle(h2);
            crate::api_ms_win_core_handle::CloseHandle(h);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn copy_move_replace_and_attributes_in_the_write_directory() {
        // The write directory's name follows the main module: keep other tests from changing it.
        let _g = crate::paths::MAIN_MODULE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _root = sandbox();
        unsafe {
            let a = w("C:\\ext\\a.txt");
            let h = CreateFileW(a.as_ptr(), 0x4000_0000, 0, std::ptr::null(), 2, 0, 0);
            assert_ne!(h, usize::MAX);
            let mut n = 0u32;
            assert_eq!(
                WriteFile(h, b"hello".as_ptr(), 5, &mut n, std::ptr::null()),
                1
            );
            crate::api_ms_win_core_handle::CloseHandle(h);
            let b = w("C:\\ext\\sub\\b.txt");
            // The parent must exist, as on Windows.
            assert_eq!(CopyFileW(a.as_ptr(), b.as_ptr(), 1), 0);
            assert_eq!(GetLastError(), 3);
            let made = crate::api_ms_win_core_file::CreateDirectoryW(
                w("C:\\ext\\sub").as_ptr(),
                std::ptr::null(),
            );
            assert_eq!(made, 1);
            assert_eq!(CopyFileW(a.as_ptr(), b.as_ptr(), 1), 1);
            assert_eq!(read_back("C:\\ext\\sub\\b.txt"), "hello");
            // FailIfExists.
            assert_eq!(CopyFileW(a.as_ptr(), b.as_ptr(), 1), 0);
            assert_eq!(GetLastError(), 80);
            assert_eq!(CopyFileW(a.as_ptr(), b.as_ptr(), 0), 1);
            assert_eq!(CopyFileW(w("C:\\ext\\none").as_ptr(), b.as_ptr(), 0), 0);
            assert_eq!(GetLastError(), 2);
            let c = w("C:\\ext\\c.txt");
            assert_eq!(MoveFileW(a.as_ptr(), c.as_ptr()), 1);
            assert_eq!(GetFileAttributesW(a.as_ptr()), INVALID_FILE_ATTRIBUTES);
            assert_eq!(MoveFileW(c.as_ptr(), b.as_ptr()), 0);
            assert_eq!(GetLastError(), ERROR_ALREADY_EXISTS);
            // ReplaceFile: the replacement takes the old name, the old content goes to the backup.
            let bak = w("C:\\ext\\old.bak");
            assert_eq!(
                ReplaceFileW(
                    b.as_ptr(),
                    c.as_ptr(),
                    bak.as_ptr(),
                    0,
                    std::ptr::null(),
                    std::ptr::null()
                ),
                1
            );
            assert_eq!(read_back("C:\\ext\\old.bak"), "hello");
            // Read-only attribute round trip.
            assert_eq!(SetFileAttributesW(b.as_ptr(), FILE_ATTRIBUTE_READONLY), 1);
            assert_eq!(GetFileAttributesW(b.as_ptr()), FILE_ATTRIBUTE_READONLY);
            assert_eq!(SetFileAttributesW(b.as_ptr(), 0x80), 1);
            assert_eq!(GetFileAttributesW(b.as_ptr()), 0x80);
            assert_eq!(SetFileAttributesW(w("C:\\ext\\missing").as_ptr(), 0x80), 0);
            assert_eq!(GetLastError(), 2);
            // Truncate through the information class.
            let h = CreateFileW(b.as_ptr(), 0xC000_0000, 0, std::ptr::null(), 3, 0, 0);
            let len = 2i64;
            assert_eq!(
                SetFileInformationByHandle(h, 6, &len as *const i64 as *const u8, 8),
                1
            );
            assert_eq!(GetFileSize(h, std::ptr::null_mut()), 2);
            crate::api_ms_win_core_handle::CloseHandle(h);
        }
    }

    #[test]
    fn current_directory_follows_set() {
        let _g = crate::paths::MAIN_MODULE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        unsafe {
            let mut buf = [0u16; 512];
            let n = crate::api_ms_win_core_processenvironment::GetCurrentDirectoryW(
                512,
                buf.as_mut_ptr(),
            );
            assert!(n > 0);
            let tmp = std::env::temp_dir();
            let p = w(tmp.to_str().unwrap());
            assert_eq!(
                crate::api_ms_win_core_processenvironment::SetCurrentDirectoryW(p.as_ptr()),
                1
            );
            let n = crate::api_ms_win_core_processenvironment::GetCurrentDirectoryW(
                512,
                buf.as_mut_ptr(),
            ) as usize;
            assert_eq!(
                String::from_utf16_lossy(&buf[..n]),
                full_path(tmp.to_str().unwrap())
            );
            assert_eq!(
                crate::api_ms_win_core_processenvironment::SetCurrentDirectoryW(
                    w("/nonexistent/zz").as_ptr()
                ),
                0
            );
            assert_eq!(
                crate::api_ms_win_core_processenvironment::GetCurrentDirectoryW(2, buf.as_mut_ptr())
                    as usize,
                n + 1
            );
        }
    }

    #[test]
    fn relative_files_follow_the_current_directory() {
        let _g = crate::paths::MAIN_MODULE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("n64-cwd-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("marker.txt"), b"x").unwrap();
        unsafe {
            let d = w(dir.to_str().unwrap());
            assert_eq!(
                crate::api_ms_win_core_processenvironment::SetCurrentDirectoryW(d.as_ptr()),
                1
            );
            assert!(crate::api_ms_win_core_file::stat_path("marker.txt").is_ok());
            assert!(crate::api_ms_win_core_file::open_path("marker.txt", 0x8000_0000, 3).is_ok());
            let rel = w("marker.txt");
            assert_ne!(
                crate::api_ms_win_core_file::GetFileAttributesW(rel.as_ptr()),
                u32::MAX
            );
            assert!(crate::api_ms_win_core_file::stat_path("nothing-here.txt").is_err());
            // The CRT and the Win32 call agree on the directory.
            let mut buf = [0u16; 512];
            let n = crate::api_ms_win_core_processenvironment::GetCurrentDirectoryW(
                512,
                buf.as_mut_ptr(),
            ) as usize;
            let mut c = [0u16; 512];
            let r = crate::api_ms_win_crt_environment::_wgetcwd(c.as_mut_ptr(), 512);
            assert!(!r.is_null());
            assert_eq!(&c[..n], &buf[..n]);
            assert_eq!(c[n], 0);
        }
        crate::api_ms_win_core_processenvironment::reset_current_dir_for_tests();
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
