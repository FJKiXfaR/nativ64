//! `api-ms-win-core-handle`: closing and duplicating handles of the table in `handles.rs`.

use crate::api_ms_win_core_errorhandling::set_last_error;
use crate::handles::{self, ERROR_INVALID_HANDLE, ERROR_INVALID_PARAMETER};

/// `GetCurrentProcess()`: the only process a handle can be duplicated within or to.
const CURRENT_PROCESS: usize = usize::MAX;

win32! {
    module "api-ms-win-core-handle" => "kernel32";
    // Inheritance and protect-from-close are not modelled: the flags are accepted for a valid
    // handle and read back as 0.
    Native fn SetHandleInformation(h: usize, _mask: u32, _flags: u32) -> i32 {
        if handles::with_any(h) { 1 } else { set_last_error(ERROR_INVALID_HANDLE); 0 }
    }
    Native fn GetHandleInformation(h: usize, flags: *mut u32) -> i32 {
        if flags.is_null() || !handles::with_any(h) {
            set_last_error(ERROR_INVALID_HANDLE);
            return 0;
        }
        *flags = 0;
        1
    }
    Native fn CloseHandle(h: usize) -> i32 {
        let r = handles::close_handle(h);
        if r != 0 {
            crate::api_ms_win_core_console::forget_std(h);
        }
        r
    }

    // Same-process only; access rights and inheritance are not modelled (every duplicate has
    // full access), so `DUPLICATE_SAME_ACCESS` and the access mask make no difference.
    Native fn DuplicateHandle(src_process: usize, src: usize, dst_process: usize, dst: *mut usize,
                              _access: u32, _inherit: i32, options: u32) -> i32 {
        if src_process != CURRENT_PROCESS || dst_process != CURRENT_PROCESS {
            set_last_error(ERROR_INVALID_HANDLE);
            return 0;
        }
        let close = options & handles::DUPLICATE_CLOSE_SOURCE != 0;
        if dst.is_null() && !close {
            set_last_error(ERROR_INVALID_PARAMETER);
            return 0;
        }
        match handles::duplicate_handle(src, close) {
            Some(h) => {
                if !dst.is_null() {
                    *dst = h;
                }
                1
            }
            None => 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handle_information_is_accepted_for_live_handles_only() {
        unsafe {
            let e = handles::create_event(None, true, false);
            let mut f = 7u32;
            assert_eq!(SetHandleInformation(e, 3, 1), 1);
            assert_eq!(GetHandleInformation(e, &mut f), 1);
            assert_eq!(f, 0);
            assert_eq!(CloseHandle(e), 1);
            assert_eq!(SetHandleInformation(e, 3, 1), 0);
            assert_eq!(GetHandleInformation(e, &mut f), 0);
        }
    }
}
