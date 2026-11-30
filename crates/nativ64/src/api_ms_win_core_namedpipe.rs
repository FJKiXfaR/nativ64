//! `api-ms-win-core-namedpipe`: the two client-side pipe calls the title binds.
//!
//! The title executable imports `SetNamedPipeHandleState` and `WaitNamedPipeW`; both are used by
//! its "is a helper service listening on a named pipe?" probe (WaitNamedPipeW with a 2000 ms
//! timeout, then SetNamedPipeHandleState for message mode). The host has no pipe server, and
//! nothing in the host creates a pipe instance: `CreateNamedPipeW` is not imported by any shipped
//! binary. A pipe name therefore only resolves when its host FIFO exists under
//! `<write dir>/pipes/` (a later `CreateNamedPipeW` would create it there), which is what
//! `WaitNamedPipeW` reports as `ERROR_FILE_NOT_FOUND`.
//!
//! `SetNamedPipeHandleState` validates the handle (a file handle, as a pipe client handle would
//! be) and the mode bits, remembers the mode for the handle, and succeeds like Windows does for a
//! pipe that supports the requested mode. The collection timeouts only matter to a message-mode
//! server, which the host does not have.

use std::collections::HashMap;
use std::sync::Mutex;

use crate::api_ms_win_core_errorhandling::set_last_error;

const ERROR_FILE_NOT_FOUND: u32 = 2;
const ERROR_INVALID_HANDLE: u32 = 6;
const ERROR_INVALID_PARAMETER: u32 = 87;

/// The bits `SetNamedPipeHandleState` accepts in the mode word: `PIPE_WAIT`/`PIPE_NOWAIT` (1),
/// `PIPE_READMODE_BYTE`/`PIPE_READMODE_MESSAGE` (2), `PIPE_TYPE_BYTE`/`PIPE_TYPE_MESSAGE` (4) and
/// `PIPE_ACCEPT_REMOTE_CLIENTS`/`PIPE_REJECT_REMOTE_CLIENTS` (8).
const PIPE_MODE_BITS: u32 = 0xF;

/// The pipe name of a `\\.\pipe\<name>` or `\\?\pipe\<name>` path, lowercased.
fn pipe_name(name: *const u16) -> Option<String> {
    if name.is_null() {
        return None;
    }
    let mut n = 0;
    // SAFETY: the caller passes a NUL-terminated string.
    while unsafe { *name.add(n) } != 0 {
        n += 1;
        if n > 4096 {
            return None;
        }
    }
    // SAFETY: n code units were just scanned.
    let text = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(name, n) });
    let rest = text
        .strip_prefix("\\\\.\\pipe\\")
        .or_else(|| text.strip_prefix("\\\\?\\pipe\\"))
        .or_else(|| text.strip_prefix("\\\\.\\PIPE\\"))
        .or_else(|| text.strip_prefix("\\\\?\\PIPE\\"))?;
    if rest.is_empty() || rest.contains('/') || rest.contains('\\') {
        return None;
    }
    Some(rest.to_ascii_lowercase())
}

/// The host file that stands for a pipe instance (created by a future `CreateNamedPipeW`).
pub(crate) fn pipe_host_path(pipe: &str) -> std::path::PathBuf {
    crate::paths::write_dir().join("pipes").join(pipe)
}

/// The mode word remembered for a client handle.
static PIPE_MODES: Mutex<Option<HashMap<usize, u32>>> = Mutex::new(None);

win32! {
    module "api-ms-win-core-namedpipe" => "kernel32";

    // BOOL WaitNamedPipeW(LPCWSTR name, DWORD timeout): TRUE when an instance is available. The
    // timeout only matters when the name exists but every instance is busy, which cannot happen
    // without a server here.
    Native fn WaitNamedPipeW(name: *const u16, _timeout: u32) -> i32 {
        let Some(pipe) = pipe_name(name) else {
            set_last_error(ERROR_INVALID_PARAMETER);
            return 0;
        };
        if pipe_host_path(&pipe).exists() {
            1
        } else {
            set_last_error(ERROR_FILE_NOT_FOUND);
            0
        }
    }
    // BOOL SetNamedPipeHandleState(HANDLE hPipe, LPDWORD mode, LPDWORD collectTimeout,
    //                              LPDWORD maxCollect): NULL leaves the mode unchanged.
    Native fn SetNamedPipeHandleState(
        handle: usize,
        mode: *const u32,
        _collect_timeout: *const u32,
        _max_collect: *const u32
    ) -> i32 {
        // A pipe client handle is a file handle in this host (created by CreateFileW).
        let known = crate::handles::with_file(handle, |_| ()).is_some();
        if !known {
            set_last_error(ERROR_INVALID_HANDLE);
            return 0;
        }
        if !mode.is_null() {
            // SAFETY: the caller passes a readable mode word.
            let mode = unsafe { *mode };
            if mode & !PIPE_MODE_BITS != 0 {
                set_last_error(ERROR_INVALID_PARAMETER);
                return 0;
            }
            let mut table = PIPE_MODES.lock().unwrap_or_else(|e| e.into_inner());
            table
                .get_or_insert_with(HashMap::new)
                .insert(handle, mode);
        }
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    #[test]
    fn a_pipe_that_does_not_exist_is_not_found() {
        // the write directory depends on XDG_DATA_HOME, which a parallel test sets once
        let _env = crate::paths::env_test_lock();
        unsafe {
            set_last_error(0);
            assert_eq!(
                WaitNamedPipeW(wide("\\\\.\\pipe\\nativ64-no-such-pipe").as_ptr(), 0),
                0
            );
            assert_eq!(
                crate::api_ms_win_core_errorhandling::GetLastError(),
                ERROR_FILE_NOT_FOUND
            );
            // a malformed name
            assert_eq!(WaitNamedPipeW(wide("not-a-pipe").as_ptr(), 0), 0);
            assert_eq!(
                crate::api_ms_win_core_errorhandling::GetLastError(),
                ERROR_INVALID_PARAMETER
            );
            assert_eq!(WaitNamedPipeW(std::ptr::null(), 0), 0);
            // an instance appears once its host file exists
            let pipe = pipe_host_path("nativ64-test-pipe");
            std::fs::create_dir_all(pipe.parent().unwrap()).unwrap();
            std::fs::write(&pipe, b"").unwrap();
            assert_eq!(
                WaitNamedPipeW(wide("\\\\.\\pipe\\NATIV64-TEST-PIPE").as_ptr(), 1000),
                1
            );
            let _ = std::fs::remove_file(&pipe);
        }
    }

    #[test]
    fn the_mode_is_validated_and_remembered() {
        // a real file handle stands in for the pipe client handle
        let path = std::env::temp_dir().join(format!("nativ64-pipe-{}.bin", std::process::id()));
        std::fs::write(&path, b"x").unwrap();
        let fd = std::fs::File::open(&path).unwrap();
        let handle = crate::handles::create_file_handle(std::os::fd::OwnedFd::from(fd));
        unsafe {
            let mode: u32 = 2; // PIPE_READMODE_MESSAGE
            let timeout: u32 = 0;
            assert_eq!(
                SetNamedPipeHandleState(handle, &mode, &timeout, std::ptr::null()),
                1
            );
            // NULL mode is a no-op
            assert_eq!(
                SetNamedPipeHandleState(
                    handle,
                    std::ptr::null(),
                    std::ptr::null(),
                    std::ptr::null()
                ),
                1
            );
            // unknown bits are refused
            let bad: u32 = 0x10;
            assert_eq!(
                SetNamedPipeHandleState(handle, &bad, std::ptr::null(), std::ptr::null()),
                0
            );
            assert_eq!(
                crate::api_ms_win_core_errorhandling::GetLastError(),
                ERROR_INVALID_PARAMETER
            );
            // a handle that is not a file is refused
            assert_eq!(
                SetNamedPipeHandleState(0xDEAD, &mode, std::ptr::null(), std::ptr::null()),
                0
            );
            assert_eq!(
                crate::api_ms_win_core_errorhandling::GetLastError(),
                ERROR_INVALID_HANDLE
            );
            crate::api_ms_win_core_handle::CloseHandle(handle);
        }
        let _ = std::fs::remove_file(&path);
    }
}
