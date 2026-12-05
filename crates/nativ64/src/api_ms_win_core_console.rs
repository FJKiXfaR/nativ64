//! `api-ms-win-core-console` and the standard handles.
//!
//! `GetStdHandle` hands out handles that own a duplicate of descriptors 0, 1 and 2 (made on
//! first use), so `ReadFile` / `WriteFile` / `GetFileType` / `CloseHandle` work on them like on
//! any file. `SetStdHandle` replaces one. There is never a Windows console: `GetConsoleMode`
//! and the console readers fail with `ERROR_INVALID_HANDLE` (what Windows reports for a
//! redirected handle, which makes a CRT fall back to `WriteFile`); `WriteConsoleA/W` still
//! write the text (UTF-16 as UTF-8) to the handle so a title that calls it directly is heard.
//! The console code pages are 437 (OEM) as on a default Windows install.

use crate::api_ms_win_core_errorhandling::set_last_error;
use crate::handles::{self, Handle};
use std::ffi::c_void;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::Mutex;

const ERROR_INVALID_HANDLE: u32 = 6;
const ERROR_INVALID_PARAMETER: u32 = 87;
const INVALID_HANDLE_VALUE: usize = usize::MAX;
pub const FILE_TYPE_UNKNOWN: u32 = 0;
pub const FILE_TYPE_DISK: u32 = 1;
pub const FILE_TYPE_CHAR: u32 = 2;
pub const FILE_TYPE_PIPE: u32 = 3;

/// stdin, stdout, stderr: 0 until first asked for or set.
static STD: Mutex<[Handle; 3]> = Mutex::new([0; 3]);

/// Index into `STD` of `STD_INPUT_HANDLE` (-10), `STD_OUTPUT_HANDLE` (-11), `STD_ERROR_HANDLE` (-12).
fn std_index(id: u32) -> Option<usize> {
    match id as i32 {
        -10 => Some(0),
        -11 => Some(1),
        -12 => Some(2),
        _ => None,
    }
}

/// Forgets `h` as a standard handle once it is closed, so `GetStdHandle` makes a new one.
pub(crate) fn forget_std(h: Handle) {
    for slot in STD.lock().unwrap_or_else(|e| e.into_inner()).iter_mut() {
        if *slot == h {
            *slot = 0;
        }
    }
}

fn dup_std(fd: i32) -> Option<Handle> {
    // SAFETY: duplicating a descriptor we do not own.
    let d = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 3) };
    if d < 0 {
        return None;
    }
    // SAFETY: a descriptor we just created.
    Some(handles::create_stream_handle(unsafe {
        OwnedFd::from_raw_fd(d)
    }))
}

/// The file type of a handle, from its descriptor.
pub fn file_type(h: usize) -> u32 {
    handles::with_file(h, |f| {
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: a valid descriptor and an output buffer.
        if unsafe { libc::fstat(f.fd.as_raw_fd(), &mut st) } < 0 {
            return FILE_TYPE_UNKNOWN;
        }
        match st.st_mode & libc::S_IFMT {
            libc::S_IFREG | libc::S_IFBLK | libc::S_IFDIR => FILE_TYPE_DISK,
            libc::S_IFCHR => FILE_TYPE_CHAR,
            libc::S_IFIFO | libc::S_IFSOCK => FILE_TYPE_PIPE,
            _ => FILE_TYPE_UNKNOWN,
        }
    })
    .unwrap_or(FILE_TYPE_UNKNOWN)
}

fn write_all(h: usize, bytes: &[u8]) -> bool {
    handles::with_file(h, |f| {
        let mut off = 0;
        while off < bytes.len() {
            // SAFETY: a valid descriptor and an in-bounds buffer.
            let r = unsafe {
                libc::write(
                    f.fd.as_raw_fd(),
                    bytes[off..].as_ptr() as *const c_void,
                    bytes.len() - off,
                )
            };
            if r < 0 {
                if std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                return false;
            }
            off += r as usize;
        }
        true
    })
    .unwrap_or(false)
}

win32! {
    module "api-ms-win-core-console" => "kernel32";
    // NULL when the process has no such handle, INVALID_HANDLE_VALUE (and a last error) for an
    // unknown id.
    Native fn GetStdHandle(id: u32) -> usize {
        let Some(i) = std_index(id) else {
            set_last_error(ERROR_INVALID_HANDLE);
            return INVALID_HANDLE_VALUE;
        };
        let mut std = STD.lock().unwrap_or_else(|e| e.into_inner());
        if std[i] == 0 {
            std[i] = dup_std(i as i32).unwrap_or(0);
        }
        std[i]
    }
    Native fn SetStdHandle(id: u32, h: usize) -> i32 {
        let Some(i) = std_index(id) else {
            set_last_error(ERROR_INVALID_HANDLE);
            return 0;
        };
        STD.lock().unwrap_or_else(|e| e.into_inner())[i] = if h == INVALID_HANDLE_VALUE { 0 } else { h };
        1
    }
    Native fn GetConsoleMode(_h: usize, _mode: *mut u32) -> i32 {
        set_last_error(ERROR_INVALID_HANDLE);
        0
    }
    Native fn SetConsoleMode(_h: usize, _mode: u32) -> i32 {
        set_last_error(ERROR_INVALID_HANDLE);
        0
    }
    Native fn GetConsoleCP() -> u32 { 437 }
    Native fn GetConsoleOutputCP() -> u32 { 437 }
    Native fn SetConsoleCP(_cp: u32) -> i32 { 1 }
    Native fn SetConsoleOutputCP(_cp: u32) -> i32 { 1 }
    Native fn GetConsoleWindow() -> usize { 0 }
    // A process with no console: attaching or allocating one fails like on a service.
    Native fn AllocConsole() -> i32 {
        set_last_error(5);
        0
    }
    Native fn AttachConsole(_pid: u32) -> i32 {
        set_last_error(6);
        0
    }
    Native fn FreeConsole() -> i32 { 1 }
    Native fn SetConsoleCtrlHandler(_routine: usize, _add: i32) -> i32 { 1 }
    Native fn SetConsoleTitleA(_title: *const u8) -> i32 { 1 }
    Native fn SetConsoleTitleW(_title: *const u16) -> i32 { 1 }
    Native fn ReadConsoleA(_h: usize, _buf: *mut u8, _n: u32, _read: *mut u32, _ctl: *const c_void) -> i32 {
        set_last_error(ERROR_INVALID_HANDLE);
        0
    }
    Native fn ReadConsoleW(_h: usize, _buf: *mut u16, _n: u32, _read: *mut u32, _ctl: *const c_void) -> i32 {
        set_last_error(ERROR_INVALID_HANDLE);
        0
    }
    Native fn WriteConsoleA(h: usize, buf: *const u8, n: u32, written: *mut u32, _reserved: *const c_void) -> i32 {
        if buf.is_null() && n != 0 {
            set_last_error(ERROR_INVALID_PARAMETER);
            return 0;
        }
        let bytes = if n == 0 { &[][..] } else { std::slice::from_raw_parts(buf, n as usize) };
        if !write_all(h, bytes) {
            return 0;
        }
        if !written.is_null() {
            *written = n;
        }
        1
    }
    // `n` UTF-16 units, written as UTF-8 (unpaired surrogates as U+FFFD).
    Native fn WriteConsoleW(h: usize, buf: *const u16, n: u32, written: *mut u32, _reserved: *const c_void) -> i32 {
        if buf.is_null() && n != 0 {
            set_last_error(ERROR_INVALID_PARAMETER);
            return 0;
        }
        let units = if n == 0 { &[][..] } else { std::slice::from_raw_parts(buf, n as usize) };
        let text = String::from_utf16_lossy(units);
        if !write_all(h, text.as_bytes()) {
            return 0;
        }
        if !written.is_null() {
            *written = n;
        }
        1
    }

    // CONSOLE_SCREEN_BUFFER_INFO (22 bytes): an 80x25 buffer, the cursor at home, the default
    // grey-on-black attributes and the whole buffer in the window. A standard handle (the real
    // duplicate GetStdHandle makes, or one of the pseudo ids before one is made) has a console
    // buffer; anything else fails as Windows does for a handle that is not a console.
    Native fn GetConsoleScreenBufferInfo(h: usize, out: *mut u8) -> i32 {
        if out.is_null() {
            set_last_error(ERROR_INVALID_PARAMETER);
            return 0;
        }
        let known = if matches!(h as i32, -10 | -11 | -12) {
            true
        } else {
            let std = STD.lock().unwrap_or_else(|e| e.into_inner());
            std.iter().any(|slot| *slot == h)
        };
        if !known {
            set_last_error(ERROR_INVALID_HANDLE);
            return 0;
        }
        let put16 = |at: usize, v: u16| unsafe { (out.add(at) as *mut u16).write_unaligned(v) };
        put16(0, 80); // dwSize.X
        put16(2, 25); // dwSize.Y
        put16(4, 0); // dwCursorPosition.X
        put16(6, 0); // dwCursorPosition.Y
        put16(8, 0x7); // wAttributes
        put16(10, 0); // srWindow.Left
        put16(12, 0); // srWindow.Top
        put16(14, 79); // srWindow.Right
        put16(16, 24); // srWindow.Bottom
        put16(18, 80); // dwMaximumWindowSize.X
        put16(20, 25); // dwMaximumWindowSize.Y
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api_ms_win_core_errorhandling::GetLastError;

    fn pipe_handles() -> (usize, usize) {
        let mut fds = [0i32; 2];
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        let (r, w) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
        (
            handles::create_file_handle(r),
            handles::create_file_handle(w),
        )
    }

    #[test]
    fn std_handles_exist_and_are_stable() {
        unsafe {
            let a = GetStdHandle(-11i32 as u32);
            assert_ne!(a, 0);
            assert_ne!(a, INVALID_HANDLE_VALUE);
            assert_eq!(a, GetStdHandle(-11i32 as u32));
            assert_eq!(GetStdHandle(7), INVALID_HANDLE_VALUE);
            assert_eq!(GetLastError(), ERROR_INVALID_HANDLE);
            assert_eq!(SetStdHandle(7, 0), 0);
        }
    }

    #[test]
    fn set_std_handle_replaces_and_pipe_writes_work() {
        unsafe {
            let (r, w) = pipe_handles();
            let old = GetStdHandle(-12i32 as u32);
            assert_eq!(SetStdHandle(-12i32 as u32, w), 1);
            assert_eq!(GetStdHandle(-12i32 as u32), w);
            let text: Vec<u16> = "héllo".encode_utf16().collect();
            let mut done = 0u32;
            assert_eq!(
                WriteConsoleW(w, text.as_ptr(), 5, &mut done, std::ptr::null()),
                1
            );
            assert_eq!(done, 5);
            assert_eq!(
                WriteConsoleA(w, b"!".as_ptr(), 1, &mut done, std::ptr::null()),
                1
            );
            let mut buf = [0u8; 16];
            let mut got = 0u32;
            assert_eq!(
                crate::api_ms_win_core_file::ReadFile(
                    r,
                    buf.as_mut_ptr(),
                    16,
                    &mut got,
                    std::ptr::null()
                ),
                1
            );
            assert_eq!(&buf[..got as usize], "héllo!".as_bytes());
            assert_eq!(crate::api_ms_win_core_file::GetFileType(w), FILE_TYPE_PIPE);
            SetStdHandle(-12i32 as u32, old);
        }
    }

    #[test]
    fn console_calls_report_no_console() {
        unsafe {
            let mut mode = 0u32;
            assert_eq!(GetConsoleMode(GetStdHandle(-11i32 as u32), &mut mode), 0);
            assert_eq!(GetLastError(), ERROR_INVALID_HANDLE);
            assert_eq!(
                crate::api_ms_win_core_file::GetFileType(0xdead_0000),
                FILE_TYPE_UNKNOWN
            );
            assert_eq!(GetLastError(), ERROR_INVALID_HANDLE);
            assert_eq!(GetConsoleOutputCP(), 437);
            assert_eq!(
                WriteConsoleA(
                    1,
                    std::ptr::null(),
                    3,
                    std::ptr::null_mut(),
                    std::ptr::null()
                ),
                0
            );
            assert_eq!(GetLastError(), ERROR_INVALID_PARAMETER);
        }
    }

    #[test]
    fn std_handle_writes_append_to_a_redirected_file() {
        let path = std::env::temp_dir().join(format!("nativ64-stdlog-{}", std::process::id()));
        let file = std::fs::File::create(&path).unwrap();
        let h = handles::create_stream_handle(file.into());
        let write = |b: &[u8]| unsafe {
            let mut n = 0u32;
            assert_eq!(
                crate::api_ms_win_core_file::WriteFile(
                    h,
                    b.as_ptr(),
                    b.len() as u32,
                    &mut n,
                    std::ptr::null()
                ),
                1
            );
            assert_eq!(n as usize, b.len());
        };
        write(b"one\n");
        write(b"two\n");
        assert_eq!(std::fs::read(&path).unwrap(), b"one\ntwo\n");
        std::fs::remove_file(&path).unwrap();
        handles::close_handle(h);
    }

    #[test]
    fn closing_a_std_handle_clears_its_slot() {
        unsafe {
            let (r, w) = pipe_handles();
            // Stdin's slot, which the other tests leave alone.
            assert_eq!(SetStdHandle(-10i32 as u32, r), 1);
            assert_eq!(GetStdHandle(-10i32 as u32), r);
            assert_eq!(crate::api_ms_win_core_handle::CloseHandle(r), 1);
            let again = GetStdHandle(-10i32 as u32);
            assert_ne!(again, r);
            handles::close_handle(again);
            handles::close_handle(w);
            forget_std(again);
        }
    }
}
