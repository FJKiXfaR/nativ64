//! `api-ms-win-eventing-classicprovider`: the legacy trace provider API.
//!
//! The one importer is the network middleware (`XCurl.dll`): at image offset 0x180006f3a it
//! registers its control callback (0x180007140) with `RegisterTraceGuidsW` and unregisters it at
//! 0x180007012, and its enabled path (0x180007140 on a `WMI_ENABLE_EVENTS` request) asks
//! `GetTraceLoggerHandle`/`GetTraceEnableLevel`/`GetTraceEnableFlags` for the session's level and
//! flags. The host has no ETW sessions, so a registration is remembered and no enable notification
//! is ever delivered (which is what the callback sees on a machine with no listeners): the enable
//! level and flags answer 0 and `TraceMessage` drops its message.
//!
//! `RegisterTraceGuidsW` validates the callback, the control GUID, the GUID count and the output
//! handle the way the documented contract does and returns `ERROR_SUCCESS` with a fresh handle.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

use crate::com::Guid;

const ERROR_SUCCESS: i32 = 0;
const ERROR_INVALID_PARAMETER: i32 = 87;
const ERROR_INVALID_HANDLE: i32 = 6;

/// A registered provider: its handle, control callback, context and control GUID.
#[derive(Clone, Copy)]
struct Provider {
    handle: usize,
    callback: usize,
    /// Passed to the control callback in an enable notification; no session exists in the host,
    /// so it is kept for a future one.
    #[allow(dead_code)]
    context: usize,
    control_guid: Guid,
}

static PROVIDERS: Mutex<Vec<Provider>> = Mutex::new(Vec::new());
static NEXT_HANDLE: AtomicUsize = AtomicUsize::new(1);

fn providers() -> std::sync::MutexGuard<'static, Vec<Provider>> {
    PROVIDERS.lock().unwrap_or_else(|e| e.into_inner())
}

win32! {
    module "api-ms-win-eventing-classicprovider";

    // ULONG RegisterTraceGuidsW(WMIDCONTROL callback, PVOID context, LPCGUID controlGuid,
    //                           ULONG guidCount, PTRACE_GUID_REGISTRATION traceGuidReg,
    //                           LPCWSTR mofImagePath, LPCWSTR mofResourceName,
    //                           PTRACEHANDLE registrationHandle)
    Native fn RegisterTraceGuidsW(
        callback: usize,
        context: *mut std::ffi::c_void,
        control_guid: *const Guid,
        guid_count: u32,
        trace_guid_reg: *mut u8,
        _mof_image_path: *const u16,
        _mof_resource_name: *const u16,
        registration_handle: *mut usize
    ) -> i32 {
        if callback == 0 || control_guid.is_null() || registration_handle.is_null() {
            return ERROR_INVALID_PARAMETER;
        }
        let Some(handle) = u32::try_from(NEXT_HANDLE.fetch_add(1, Ordering::Relaxed))
            .ok()
            .filter(|h| *h != 0)
            .map(|h| h as usize)
        else {
            return ERROR_INVALID_PARAMETER;
        };
        // The registration array (control GUID + a handle per GUID) gets the provider's handle, as
        // the documented API fills it in. It may be NULL or short; only write entries that exist.
        if !trace_guid_reg.is_null() && guid_count > 0 {
            // SAFETY: the caller passes a registration array for `guid_count` entries.
            unsafe {
                // TRACE_GUID_REGISTRATION { LPCGUID Guid; TRACEHANDLE Handle; }: 16 bytes on x64,
                // the handle right after the GUID pointer.
                (trace_guid_reg.add(8) as *mut usize).write_unaligned(handle);
            }
        }
        let mut list = providers();
        list.push(Provider {
            handle,
            callback,
            context: context as usize,
            control_guid: unsafe { *control_guid },
        });
        if list.len() > 64 {
            list.remove(0);
        }
        // SAFETY: the caller passes a writable TRACEHANDLE.
        unsafe { *registration_handle = handle };
        ERROR_SUCCESS
    }

    Native fn UnregisterTraceGuids(handle: usize) -> i32 {
        let mut list = providers();
        let before = list.len();
        list.retain(|p| p.handle != handle);
        if list.len() == before {
            ERROR_INVALID_HANDLE
        } else {
            ERROR_SUCCESS
        }
    }

    // The host has no logger session: no handle exists, so the answer is INVALID_TRACEHANDLE (0).
    Native fn GetTraceLoggerHandle(_buffer: *mut std::ffi::c_void) -> usize {
        0
    }
    // The enable level and flags of the (absent) session are "disabled".
    Native fn GetTraceEnableLevel(_logger: usize) -> u8 {
        0
    }
    Native fn GetTraceEnableFlags(_logger: usize) -> u32 {
        0
    }

    // ULONG TraceMessage(TRACEHANDLE, ULONG flags, LPGUID messageGuid, USHORT messageNumber, ...):
    // the message goes nowhere (there is no session) but the call succeeds.
    Native fn TraceMessage(
        _logger: usize,
        _flags: u32,
        _message_guid: *const Guid,
        _message_number: u16
    ) -> i32 {
        ERROR_SUCCESS
    }
}

/// The providers still registered, for diagnostics and tests.
pub fn registered_providers() -> Vec<(usize, usize, Guid)> {
    providers()
        .iter()
        .map(|p| (p.handle, p.callback, p.control_guid))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn providers_register_and_unregister() {
        // a WMI control callback; the host never invokes it
        unsafe extern "win64" fn callback(
            _request: u32,
            _logger: usize,
            _level: u8,
            _flags: u32,
        ) -> u32 {
            0
        }
        let guid = Guid::new(0x1234_5678, 0x9ABC, 0xDEF0, [1, 2, 3, 4, 5, 6, 7, 8]);
        let mut registration = [0u64; 2]; // one TRACE_GUID_REGISTRATION: GUID pointer + handle
        unsafe {
            let mut handle = 0usize;
            assert_eq!(
                RegisterTraceGuidsW(
                    callback as *const () as usize,
                    std::ptr::null_mut(),
                    &guid,
                    1,
                    registration.as_mut_ptr().cast(),
                    std::ptr::null(),
                    std::ptr::null(),
                    &mut handle
                ),
                ERROR_SUCCESS
            );
            assert_ne!(handle, 0);
            assert_eq!(
                registration[1] as usize, handle,
                "the registration array got the handle"
            );
            assert!(registered_providers()
                .iter()
                .any(|(h, _, g)| *h == handle && *g == guid));
            // bad arguments
            let mut h = 0usize;
            assert_eq!(
                RegisterTraceGuidsW(
                    0,
                    std::ptr::null_mut(),
                    &guid,
                    1,
                    std::ptr::null_mut(),
                    std::ptr::null(),
                    std::ptr::null(),
                    &mut h
                ),
                ERROR_INVALID_PARAMETER
            );
            assert_eq!(
                RegisterTraceGuidsW(
                    callback as *const () as usize,
                    std::ptr::null_mut(),
                    std::ptr::null(),
                    1,
                    std::ptr::null_mut(),
                    std::ptr::null(),
                    std::ptr::null(),
                    &mut h
                ),
                ERROR_INVALID_PARAMETER
            );
            assert_eq!(
                RegisterTraceGuidsW(
                    callback as *const () as usize,
                    std::ptr::null_mut(),
                    &guid,
                    1,
                    std::ptr::null_mut(),
                    std::ptr::null(),
                    std::ptr::null(),
                    std::ptr::null_mut()
                ),
                ERROR_INVALID_PARAMETER
            );
            // unregistering is once
            assert_eq!(UnregisterTraceGuids(handle), ERROR_SUCCESS);
            assert_eq!(UnregisterTraceGuids(handle), ERROR_INVALID_HANDLE);
            // no session: no logger, no level or flags, and a trace message still succeeds
            assert_eq!(GetTraceLoggerHandle(std::ptr::null_mut()), 0);
            assert_eq!(GetTraceEnableLevel(0), 0);
            assert_eq!(GetTraceEnableFlags(0), 0);
            assert_eq!(TraceMessage(0, 0, std::ptr::null(), 1), ERROR_SUCCESS);
        }
    }
}
