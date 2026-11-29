//! `api-ms-win-core-threadpool-legacy`: `QueueUserWorkItem`, the pre-Vista way to run a function
//! on the system thread pool. The callback is `DWORD WINAPI WorkItem(PVOID context)` with no
//! callback instance; it runs on the same host pool the other threadpool objects use.

use std::ffi::c_void;

win32! {
    module "api-ms-win-core-threadpool-legacy";

    Native fn QueueUserWorkItem(function: usize, context: *mut c_void, flags: u32) -> i32 {
        // WT_EXECUTEDEFAULT 0, WT_EXECUTEINIOTHREAD 1, WT_EXECUTEINUITHREAD 2,
        // WT_EXECUTEINWAITTHREAD 4, WT_EXECUTEONLYONCE 8, WT_EXECUTELONGFUNCTION 0x10,
        // WT_EXECUTEINTIMERTHREAD 0x20, WT_EXECUTEINPERSISTENTTHREAD 0x80,
        // WT_TRANSFER_IMPERSONATION 0x100. All of them only choose a thread flavour, which one
        // host pool covers.
        const KNOWN_FLAGS: u32 = 0x1ff;
        if function == 0 || flags & !KNOWN_FLAGS != 0 {
            crate::api_ms_win_core_errorhandling::set_last_error(87); // ERROR_INVALID_PARAMETER
            return 0;
        }
        crate::api_ms_win_core_threadpool::submit_legacy(function, context as usize) as i32
    }
}
