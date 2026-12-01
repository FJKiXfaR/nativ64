//! File mappings: `CreateFileMappingW/A`, `OpenFileMappingW/A`, `MapViewOfFile(Ex)`,
//! `UnmapViewOfFile(Ex)`, `UnmapViewOfFile2`, `FlushViewOfFile` (`api-ms-win-core-memory`).
//!
//! * A section is a handle object ([`crate::handles::SectionObj`]) holding a descriptor: a
//!   duplicate of the file's own descriptor, or an anonymous `memfd` of the requested size for a
//!   pagefile-backed section (file handle `-1`). Named sections are shared through the handle
//!   table's names, so a second `CreateFileMappingW` or `OpenFileMappingW` with the same name
//!   reaches the same `memfd` (`ERROR_ALREADY_EXISTS` on the create; the size is then ignored).
//! * A view is a `VirtualAlloc` allocation (so `VirtualQuery`, the placement rules and the 64 KiB
//!   granularity are shared) over which the file is mapped with `MAP_FIXED`. A shared view
//!   (`FILE_MAP_WRITE`) is `MAP_SHARED`; `FILE_MAP_COPY` is `MAP_PRIVATE`. A view outlives the
//!   handle that made it.
//! * Errors follow Windows: `ERROR_INVALID_PARAMETER` (87), `ERROR_ACCESS_DENIED` (5) for access
//!   the section was not created for, `ERROR_MAPPED_ALIGNMENT` (1132) for an offset that is not a
//!   multiple of 64 KiB, `ERROR_FILE_INVALID` (1006) for an empty file.
//!
//! shortcuts: `SEC_IMAGE` sections are refused; `SEC_RESERVE` / `SEC_COMMIT` / `SEC_LARGE_PAGES`
//! and the security attributes are ignored; access rights of the file handle are not compared
//! with the page protection (a read-only descriptor fails the shared writable map).

use crate::api_ms_win_core_errorhandling::set_last_error;
use crate::api_ms_win_core_memory as mem;
use crate::handles;
use std::collections::HashMap;
use std::ffi::c_void;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::Mutex;

const ERROR_ACCESS_DENIED: u32 = 5;
const ERROR_NOT_ENOUGH_MEMORY: u32 = 8;
const ERROR_INVALID_PARAMETER: u32 = 87;
const ERROR_FILE_INVALID: u32 = 1006;
const ERROR_MAPPED_ALIGNMENT: u32 = 1132;
const ERROR_INVALID_ADDRESS: u32 = 487;

const PAGE_READONLY: u32 = 0x02;
const PAGE_READWRITE: u32 = 0x04;
const PAGE_WRITECOPY: u32 = 0x08;
const PAGE_EXECUTE_READ: u32 = 0x20;
const PAGE_EXECUTE_READWRITE: u32 = 0x40;
const PAGE_EXECUTE_WRITECOPY: u32 = 0x80;
const SEC_IMAGE: u32 = 0x0100_0000;

const FILE_MAP_COPY: u32 = 0x1;
const FILE_MAP_WRITE: u32 = 0x2;
const FILE_MAP_EXECUTE: u32 = 0x20;

const INVALID_HANDLE_VALUE: usize = usize::MAX;
const GRANULARITY: u64 = 64 << 10;
const PAGE: usize = 4096;

/// Live views: base -> length (as asked, before page rounding).
static VIEWS: Mutex<Option<HashMap<usize, usize>>> = Mutex::new(None);

fn views() -> std::sync::MutexGuard<'static, Option<HashMap<usize, usize>>> {
    VIEWS.lock().unwrap_or_else(|e| e.into_inner())
}

fn writable(protect: u32) -> bool {
    matches!(protect & 0xff, PAGE_READWRITE | PAGE_EXECUTE_READWRITE)
}

fn anonymous(size: u64) -> Result<OwnedFd, u32> {
    // SAFETY: plain syscalls; the descriptor is owned right after creation.
    unsafe {
        let fd = libc::memfd_create(c"nativ64-section".as_ptr(), libc::MFD_CLOEXEC);
        if fd < 0 {
            return Err(ERROR_NOT_ENOUGH_MEMORY);
        }
        let fd = OwnedFd::from_raw_fd(fd);
        if libc::ftruncate(fd.as_raw_fd(), size as libc::off_t) != 0 {
            return Err(ERROR_NOT_ENOUGH_MEMORY);
        }
        Ok(fd)
    }
}

/// `CreateFileMapping` core. `file` is a file handle or `-1`.
pub fn create_mapping(
    file: usize,
    protect: u32,
    size: u64,
    name: Option<String>,
) -> handles::Handle {
    if protect & SEC_IMAGE != 0 || protect & 0xff == 0 {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    }
    let base = protect & 0xff;
    if !matches!(
        base,
        PAGE_READONLY
            | PAGE_READWRITE
            | PAGE_WRITECOPY
            | PAGE_EXECUTE_READ
            | PAGE_EXECUTE_READWRITE
            | PAGE_EXECUTE_WRITECOPY
    ) {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    }
    // A name already in use returns the existing section whatever the arguments.
    if let Some(n) = &name {
        let h = handles::open_section(n);
        if h != 0 {
            set_last_error(handles::ERROR_ALREADY_EXISTS);
            return h;
        }
    }
    let (fd, size) = if file == INVALID_HANDLE_VALUE {
        if size == 0 {
            set_last_error(ERROR_INVALID_PARAMETER);
            return 0;
        }
        match anonymous(size) {
            Ok(fd) => (fd, size),
            Err(e) => {
                set_last_error(e);
                return 0;
            }
        }
    } else {
        let Some((dup, len)) = handles::with_file(file, |f| {
            let mut st: libc::stat = unsafe { std::mem::zeroed() };
            let len = if unsafe { libc::fstat(f.fd.as_raw_fd(), &mut st) } == 0 {
                st.st_size as u64
            } else {
                0
            };
            (f.fd.try_clone(), len)
        }) else {
            return 0;
        };
        let Ok(dup) = dup else {
            set_last_error(ERROR_NOT_ENOUGH_MEMORY);
            return 0;
        };
        let size = if size == 0 { len } else { size };
        if size == 0 {
            set_last_error(ERROR_FILE_INVALID);
            return 0;
        }
        if size > len {
            // A writable section grows the file; a read-only one cannot be larger than it.
            // SAFETY: the descriptor is ours.
            if !writable(protect) || unsafe { libc::ftruncate(dup.as_raw_fd(), size as _) } != 0 {
                set_last_error(ERROR_NOT_ENOUGH_MEMORY);
                return 0;
            }
        }
        (dup, size)
    };
    handles::create_section(name, fd, size, protect)
}

/// `OpenFileMapping` core.
pub fn open_mapping(name: Option<String>) -> handles::Handle {
    match name {
        Some(n) => handles::open_section(&n),
        None => {
            set_last_error(ERROR_INVALID_PARAMETER);
            0
        }
    }
}

/// `MapViewOfFileEx` core: the view's base address, or the Windows error code.
pub fn map_view(
    section: handles::Handle,
    access: u32,
    offset: u64,
    bytes: usize,
    base: usize,
) -> Result<usize, u32> {
    let Some(res) = handles::with_section(section, |s| (s.fd.try_clone(), s.size, s.protect))
    else {
        return Err(6);
    };
    let (fd, size, protect) = res;
    let fd = fd.map_err(|_| ERROR_NOT_ENOUGH_MEMORY)?;
    // Copy-on-write only for `FILE_MAP_COPY` alone (`FILE_MAP_ALL_ACCESS` has the bit but also
    // write): a private copy of any section, even a read-only one.
    let copy = access & !FILE_MAP_EXECUTE == FILE_MAP_COPY;
    let write = access & FILE_MAP_WRITE != 0;
    let exec = access & FILE_MAP_EXECUTE != 0;
    if write && !writable(protect) {
        return Err(ERROR_ACCESS_DENIED);
    }
    if !offset.is_multiple_of(GRANULARITY) {
        return Err(ERROR_MAPPED_ALIGNMENT);
    }
    if offset >= size {
        return Err(ERROR_INVALID_PARAMETER);
    }
    let len = if bytes == 0 {
        (size - offset) as usize
    } else {
        if bytes as u64 > size - offset {
            return Err(ERROR_INVALID_PARAMETER);
        }
        bytes
    };
    if base != 0 && !(base as u64).is_multiple_of(GRANULARITY) {
        return Err(ERROR_MAPPED_ALIGNMENT);
    }
    let (win, prot) = match (write, copy, exec) {
        (true, _, false) => (PAGE_READWRITE, libc::PROT_READ | libc::PROT_WRITE),
        (true, _, true) => (
            PAGE_EXECUTE_READWRITE,
            libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC,
        ),
        (_, true, false) => (PAGE_WRITECOPY, libc::PROT_READ | libc::PROT_WRITE),
        (_, true, true) => (
            PAGE_EXECUTE_WRITECOPY,
            libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC,
        ),
        (_, _, false) => (PAGE_READONLY, libc::PROT_READ),
        (_, _, true) => (PAGE_EXECUTE_READ, libc::PROT_READ | libc::PROT_EXEC),
    };
    let at = mem::alloc(base, len, mem::MEM_RESERVE | mem::MEM_COMMIT, win, None)?;
    let flags = libc::MAP_FIXED
        | if copy {
            libc::MAP_PRIVATE
        } else {
            libc::MAP_SHARED
        };
    // SAFETY: `at..at+len` is the allocation just made; MAP_FIXED replaces its anonymous pages.
    let p = unsafe {
        libc::mmap(
            at as *mut c_void,
            len.next_multiple_of(PAGE),
            prot,
            flags,
            fd.as_raw_fd(),
            offset as libc::off_t,
        )
    };
    if p == libc::MAP_FAILED {
        let e = std::io::Error::last_os_error().raw_os_error();
        let _ = mem::release(at);
        return Err(if e == Some(libc::EACCES) {
            ERROR_ACCESS_DENIED
        } else {
            ERROR_NOT_ENOUGH_MEMORY
        });
    }
    views().get_or_insert_with(HashMap::new).insert(at, len);
    Ok(at)
}

/// `UnmapViewOfFile` core: unmaps the view that contains `addr`.
pub fn unmap_view(addr: usize) -> Result<(), u32> {
    let base = {
        let mut g = views();
        let v = g.as_mut();
        let Some(b) = v.as_ref().and_then(|v| containing(v, addr)) else {
            return Err(ERROR_INVALID_ADDRESS);
        };
        v.unwrap().remove(&b);
        b
    };
    mem::release(base)
}

/// The base of the view that holds `addr`.
fn containing(v: &HashMap<usize, usize>, addr: usize) -> Option<usize> {
    v.iter()
        .find(|(&b, &l)| addr >= b && addr < b + l.next_multiple_of(PAGE))
        .map(|(&b, _)| b)
}

/// Whether `base` is the start of a live view (`VirtualQuery` then says `MEM_MAPPED`).
pub fn is_view(base: usize) -> bool {
    views().as_ref().is_some_and(|v| v.contains_key(&base))
}

/// Drops the record of the view at `base`, which was released through `VirtualFree`.
pub fn forget_view(base: usize) {
    if let Some(v) = views().as_mut() {
        v.remove(&base);
    }
}

/// `FlushViewOfFile` core: writes the pages of `addr..addr+bytes` (to the end of the view when
/// `bytes` is 0) back to the file.
pub fn flush_view(addr: usize, bytes: usize) -> Result<(), u32> {
    let g = views();
    let Some((&b, &len)) = g.as_ref().and_then(|v| {
        v.iter()
            .find(|(&b, &l)| addr >= b && addr < b + l.next_multiple_of(PAGE))
    }) else {
        return Err(ERROR_INVALID_PARAMETER);
    };
    let end = if bytes == 0 { b + len } else { addr + bytes };
    if end > b + len.next_multiple_of(PAGE) {
        return Err(ERROR_INVALID_PARAMETER);
    }
    let start = addr & !(PAGE - 1);
    // SAFETY: the range lies inside a live view.
    unsafe {
        libc::msync(
            start as *mut c_void,
            (end - start).next_multiple_of(PAGE),
            libc::MS_ASYNC,
        )
    };
    Ok(())
}

fn size64(hi: u32, lo: u32) -> u64 {
    (hi as u64) << 32 | lo as u64
}

unsafe fn map_ret(r: Result<usize, u32>) -> *mut c_void {
    match r {
        Ok(a) => a as *mut c_void,
        Err(e) => {
            set_last_error(e);
            std::ptr::null_mut()
        }
    }
}

fn bool_ret(r: Result<(), u32>) -> i32 {
    match r {
        Ok(()) => 1,
        Err(e) => {
            set_last_error(e);
            0
        }
    }
}

crate::win32! {
    module "api-ms-win-core-memory" => "kernel32";
    Native fn CreateFileMappingW(file: usize, _attrs: *const c_void, protect: u32, size_hi: u32, size_lo: u32, name: *const u16) -> usize {
        create_mapping(file, protect, size64(size_hi, size_lo), handles::name_w(name))
    }
    Native fn CreateFileMappingA(file: usize, _attrs: *const c_void, protect: u32, size_hi: u32, size_lo: u32, name: *const u8) -> usize {
        create_mapping(file, protect, size64(size_hi, size_lo), handles::name_a(name))
    }
    Native fn CreateFileMappingNumaW(file: usize, _attrs: *const c_void, protect: u32, size_hi: u32, size_lo: u32, name: *const u16, _node: u32) -> usize {
        create_mapping(file, protect, size64(size_hi, size_lo), handles::name_w(name))
    }
    Native fn OpenFileMappingW(_access: u32, _inherit: i32, name: *const u16) -> usize {
        open_mapping(handles::name_w(name))
    }
    Native fn OpenFileMappingA(_access: u32, _inherit: i32, name: *const u8) -> usize {
        open_mapping(handles::name_a(name))
    }
    Native fn MapViewOfFile(section: usize, access: u32, off_hi: u32, off_lo: u32, bytes: usize) -> *mut c_void {
        map_ret(map_view(section, access, size64(off_hi, off_lo), bytes, 0))
    }
    Native fn MapViewOfFileEx(section: usize, access: u32, off_hi: u32, off_lo: u32, bytes: usize, base: usize) -> *mut c_void {
        map_ret(map_view(section, access, size64(off_hi, off_lo), bytes, base))
    }
    Native fn UnmapViewOfFile(base: usize) -> i32 {
        bool_ret(unmap_view(base))
    }
    Native fn UnmapViewOfFileEx(base: usize, _flags: u32) -> i32 {
        bool_ret(unmap_view(base))
    }
    Native fn UnmapViewOfFile2(process: usize, base: usize, _flags: u32) -> i32 {
        if process != usize::MAX {
            set_last_error(6);
            return 0;
        }
        bool_ret(unmap_view(base))
    }
    Native fn FlushViewOfFile(addr: usize, bytes: usize) -> i32 {
        bool_ret(flush_view(addr, bytes))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api_ms_win_core_errorhandling::GetLastError;

    fn err() -> u32 {
        unsafe { GetLastError() }
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    const ANY: usize = usize::MAX;
    const FILE_MAP_READ: u32 = 0x4;

    #[test]
    fn anonymous_section_maps_reads_and_unmaps() {
        unsafe {
            let h = CreateFileMappingW(
                ANY,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                0x2000,
                std::ptr::null(),
            );
            assert_ne!(h, 0);
            let p = MapViewOfFile(h, FILE_MAP_WRITE, 0, 0, 0) as *mut u8;
            assert!(!p.is_null());
            assert_eq!(*p, 0);
            *p.add(0x1fff) = 7;
            let q = MapViewOfFile(h, FILE_MAP_READ, 0, 0, 0x2000) as *mut u8;
            assert_eq!(*q.add(0x1fff), 7, "views of one section share their pages");
            assert_eq!(FlushViewOfFile(p as usize, 0), 1);
            assert_eq!(UnmapViewOfFile(p as usize), 1);
            assert_eq!(UnmapViewOfFile(p as usize), 0);
            assert_eq!(err(), ERROR_INVALID_ADDRESS);
            assert_eq!(UnmapViewOfFile(q as usize), 1);
            assert_eq!(handles::close_handle(h), 1);
        }
    }

    #[test]
    fn named_section_is_shared_and_opened() {
        unsafe {
            let n = wide("nativ64-test-shared");
            let a =
                CreateFileMappingW(ANY, std::ptr::null(), PAGE_READWRITE, 0, 0x1000, n.as_ptr());
            assert_ne!(a, 0);
            assert_eq!(err(), 0);
            let b =
                CreateFileMappingW(ANY, std::ptr::null(), PAGE_READWRITE, 0, 0x9000, n.as_ptr());
            assert_ne!(b, 0);
            assert_eq!(err(), handles::ERROR_ALREADY_EXISTS);
            let c = OpenFileMappingW(0xf001f, 0, n.as_ptr());
            assert_ne!(c, 0);
            let p = MapViewOfFile(a, FILE_MAP_WRITE, 0, 0, 0) as *mut u32;
            *p = 0xdead_beef;
            let q = MapViewOfFile(c, FILE_MAP_READ, 0, 0, 0) as *mut u32;
            assert_eq!(*q, 0xdead_beef);
            assert!(MapViewOfFile(a, FILE_MAP_READ, 0, 0, 0x2000).is_null());
            assert_eq!(err(), ERROR_INVALID_PARAMETER);
            for h in [a, b, c] {
                handles::close_handle(h);
            }
            UnmapViewOfFile(p as usize);
            UnmapViewOfFile(q as usize);
            let missing = wide("nativ64-test-missing");
            assert_eq!(OpenFileMappingW(4, 0, missing.as_ptr()), 0);
            assert_eq!(err(), 2);
        }
    }

    #[test]
    fn file_backed_section_reads_the_file_and_checks_arguments() {
        use std::io::Write;
        let path = std::env::temp_dir().join(format!("nativ64-fm-{}", std::process::id()));
        std::fs::File::create(&path)
            .unwrap()
            .write_all(b"hello mapping")
            .unwrap();
        let fd: OwnedFd = std::fs::File::open(&path).unwrap().into();
        let file = handles::create_file_handle(fd);
        unsafe {
            let h = CreateFileMappingW(
                file,
                std::ptr::null(),
                PAGE_READONLY,
                0,
                0,
                std::ptr::null(),
            );
            assert_ne!(h, 0);
            handles::close_handle(file);
            let p = MapViewOfFile(h, FILE_MAP_READ, 0, 0, 0) as *const u8;
            assert!(!p.is_null());
            assert_eq!(std::slice::from_raw_parts(p, 13), b"hello mapping");
            assert!(MapViewOfFile(h, FILE_MAP_WRITE, 0, 0, 0).is_null());
            assert_eq!(err(), ERROR_ACCESS_DENIED);
            assert!(MapViewOfFile(h, FILE_MAP_READ, 0, 0x1000, 0).is_null());
            assert_eq!(err(), ERROR_MAPPED_ALIGNMENT);
            assert!(MapViewOfFile(h, FILE_MAP_READ, 0, 0, 14).is_null());
            assert_eq!(err(), ERROR_INVALID_PARAMETER);
            let info = mem::query(p as usize).unwrap();
            assert_eq!((info.state, info.protect), (mem::MEM_COMMIT, PAGE_READONLY));
            assert_eq!(UnmapViewOfFile(p as usize), 1);
            handles::close_handle(h);
            assert_eq!(
                CreateFileMappingW(
                    ANY,
                    std::ptr::null(),
                    PAGE_READWRITE,
                    0,
                    0,
                    std::ptr::null()
                ),
                0
            );
            assert_eq!(err(), ERROR_INVALID_PARAMETER);
            assert_eq!(
                CreateFileMappingW(ANY, std::ptr::null(), 0x1, 0, 4096, std::ptr::null()),
                0
            );
        }
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn copy_view_does_not_write_back() {
        unsafe {
            let h = CreateFileMappingW(
                ANY,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                0x1000,
                std::ptr::null(),
            );
            let w = MapViewOfFile(h, FILE_MAP_WRITE, 0, 0, 0) as *mut u8;
            *w = 1;
            let c = MapViewOfFile(h, FILE_MAP_COPY, 0, 0, 0) as *mut u8;
            assert_eq!(*c, 1);
            *c = 9;
            assert_eq!(*w, 1);
            UnmapViewOfFile(w as usize);
            UnmapViewOfFile(c as usize);
            handles::close_handle(h);
        }
    }

    #[test]
    fn all_access_is_a_shared_write_view() {
        unsafe {
            let h = CreateFileMappingW(
                ANY,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                0x1000,
                std::ptr::null(),
            );
            let w = MapViewOfFile(h, 0xf001f, 0, 0, 0) as *mut u8;
            assert!(!w.is_null(), "FILE_MAP_ALL_ACCESS maps");
            *w = 5;
            let r = MapViewOfFile(h, FILE_MAP_READ, 0, 0, 0) as *mut u8;
            assert_eq!(*r, 5, "shared, not a copy");
            UnmapViewOfFile(w as usize);
            UnmapViewOfFile(r as usize);
            handles::close_handle(h);
        }
    }

    #[test]
    fn copy_view_of_a_read_only_section() {
        unsafe {
            for prot in [PAGE_READONLY, PAGE_EXECUTE_READ] {
                let h =
                    CreateFileMappingW(ANY, std::ptr::null(), prot, 0, 0x1000, std::ptr::null());
                assert_ne!(h, 0);
                let c = MapViewOfFile(h, FILE_MAP_COPY, 0, 0, 0) as *mut u8;
                assert!(!c.is_null());
                *c = 3;
                assert_eq!(UnmapViewOfFile(c as usize), 1);
                handles::close_handle(h);
            }
        }
    }

    #[test]
    fn views_unmap_by_inner_address_and_free_through_virtualfree() {
        unsafe {
            let h = CreateFileMappingW(
                ANY,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                0x3000,
                std::ptr::null(),
            );
            let p = MapViewOfFile(h, FILE_MAP_WRITE, 0, 0, 0) as usize;
            assert_eq!(mem::query(p + 0x1800).unwrap().kind, mem::MEM_MAPPED);
            assert_eq!(
                UnmapViewOfFile(p + 0x1800),
                1,
                "an interior address unmaps the view"
            );
            assert!(!is_view(p));
            let q = MapViewOfFile(h, FILE_MAP_WRITE, 0, 0, 0) as usize;
            assert!(is_view(q));
            assert!(mem::free(q, 0, mem::MEM_RELEASE).is_ok());
            assert!(!is_view(q), "VirtualFree drops the view record");
            // A new allocation at the same address is not mistaken for the old view.
            let again = mem::alloc(
                q,
                0x1000,
                mem::MEM_RESERVE | mem::MEM_COMMIT,
                PAGE_READWRITE,
                None,
            );
            if let Ok(a) = again {
                assert_eq!(mem::query(a).unwrap().kind, mem::MEM_PRIVATE);
                mem::release(a).unwrap();
            }
            handles::close_handle(h);
        }
    }
}
