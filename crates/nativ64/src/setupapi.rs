//! `setupapi`: device enumeration on a machine with no devices of any class.
//!
//! `SetupDiGetClassDevs*` returns a valid, empty device information set (as Windows does when
//! nothing matches); enumerating it ends at once with `ERROR_NO_MORE_ITEMS`, and no device
//! interface exists to ask the detail of. A set is closed once with `SetupDiDestroyDeviceInfoList`.

use crate::api_ms_win_core_errorhandling::set_last_error;
use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

const ERROR_INVALID_HANDLE: u32 = 6;
const ERROR_INVALID_PARAMETER: u32 = 87;
const ERROR_NO_MORE_ITEMS: u32 = 259;
const INVALID_HANDLE_VALUE: usize = usize::MAX;
const DIGCF_ALLCLASSES: u32 = 0x4;
const DIGCF_DEVICEINTERFACE: u32 = 0x10;

static NEXT: AtomicUsize = AtomicUsize::new(0x5E70_0000);
static SETS: Mutex<Option<HashSet<usize>>> = Mutex::new(None);

fn sets<R>(f: impl FnOnce(&mut HashSet<usize>) -> R) -> R {
    f(SETS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(HashSet::new))
}

/// A new empty set; `INVALID_HANDLE_VALUE` (`ERROR_INVALID_PARAMETER`) for flags that name
/// neither a class nor all classes while asking for device interfaces.
fn open_set(class: *const u8, flags: u32) -> usize {
    if flags & DIGCF_DEVICEINTERFACE != 0 && class.is_null() && flags & DIGCF_ALLCLASSES == 0 {
        set_last_error(ERROR_INVALID_PARAMETER);
        return INVALID_HANDLE_VALUE;
    }
    let h = NEXT.fetch_add(0x10, Ordering::Relaxed);
    sets(|s| s.insert(h));
    h
}

/// Enumeration of an empty set: `ERROR_NO_MORE_ITEMS`, or `ERROR_INVALID_HANDLE` for a bad set.
fn enumerate(set: usize) -> i32 {
    set_last_error(if sets(|s| s.contains(&set)) {
        ERROR_NO_MORE_ITEMS
    } else {
        ERROR_INVALID_HANDLE
    });
    0
}

/// Calls that need a device or interface of the set, and none exists.
fn no_such_device(set: usize) -> i32 {
    set_last_error(if sets(|s| s.contains(&set)) {
        ERROR_INVALID_PARAMETER
    } else {
        ERROR_INVALID_HANDLE
    });
    0
}

win32! {
    module "setupapi";
    Native fn SetupDiGetClassDevsA(class: *const u8, _enumerator: *const u8, _hwnd: usize, flags: u32) -> usize {
        open_set(class, flags)
    }
    Native fn SetupDiGetClassDevsW(class: *const u8, _enumerator: *const u16, _hwnd: usize, flags: u32) -> usize {
        open_set(class, flags)
    }
    Native fn SetupDiGetClassDevsExA(class: *const u8, _e: *const u8, _hwnd: usize, flags: u32, _set: usize, _m: *const u8, _r: *mut u8) -> usize {
        open_set(class, flags)
    }
    Native fn SetupDiGetClassDevsExW(class: *const u8, _e: *const u16, _hwnd: usize, flags: u32, _set: usize, _m: *const u16, _r: *mut u8) -> usize {
        open_set(class, flags)
    }
    Native fn SetupDiCreateDeviceInfoList(_class: *const u8, _hwnd: usize) -> usize { open_set(std::ptr::null(), DIGCF_ALLCLASSES) }
    Native fn SetupDiDestroyDeviceInfoList(set: usize) -> i32 {
        if sets(|s| s.remove(&set)) {
            1
        } else {
            set_last_error(ERROR_INVALID_HANDLE);
            0
        }
    }
    Native fn SetupDiEnumDeviceInfo(set: usize, _index: u32, _data: *mut u8) -> i32 { enumerate(set) }
    Native fn SetupDiEnumDeviceInterfaces(set: usize, _info: *const u8, _class: *const u8, _index: u32, _data: *mut u8) -> i32 {
        enumerate(set)
    }
    // (set, interface data, detail, size, required size, device info data)
    Native fn SetupDiGetDeviceInterfaceDetailA(set: usize, _i: *const u8, _d: *mut u8, _n: u32, _req: *mut u32, _info: *mut u8) -> i32 {
        no_such_device(set)
    }
    Native fn SetupDiGetDeviceInterfaceDetailW(set: usize, _i: *const u8, _d: *mut u8, _n: u32, _req: *mut u32, _info: *mut u8) -> i32 {
        no_such_device(set)
    }
    Native fn SetupDiGetDeviceRegistryPropertyA(set: usize, _info: *const u8, _p: u32, _ty: *mut u32, _b: *mut u8, _n: u32, _req: *mut u32) -> i32 {
        no_such_device(set)
    }
    Native fn SetupDiGetDeviceRegistryPropertyW(set: usize, _info: *const u8, _p: u32, _ty: *mut u32, _b: *mut u8, _n: u32, _req: *mut u32) -> i32 {
        no_such_device(set)
    }
    Native fn SetupDiGetDeviceInstanceIdW(set: usize, _info: *const u8, _b: *mut u16, _n: u32, _req: *mut u32) -> i32 {
        no_such_device(set)
    }
    Native fn SetupDiOpenDeviceInfoW(set: usize, _id: *const u16, _hwnd: usize, _flags: u32, _out: *mut u8) -> i32 {
        no_such_device(set)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api_ms_win_core_errorhandling::GetLastError;
    use std::ptr::{null, null_mut};

    #[test]
    fn an_empty_set_enumerates_nothing_and_closes_once() {
        unsafe {
            let class = [0u8; 16];
            let set = SetupDiGetClassDevsA(class.as_ptr(), null(), 0, 0x12);
            assert_ne!(set, INVALID_HANDLE_VALUE);
            assert_eq!(
                SetupDiEnumDeviceInterfaces(set, null(), class.as_ptr(), 0, null_mut()),
                0
            );
            assert_eq!(GetLastError(), ERROR_NO_MORE_ITEMS);
            assert_eq!(SetupDiEnumDeviceInfo(set, 0, null_mut()), 0);
            assert_eq!(GetLastError(), ERROR_NO_MORE_ITEMS);
            assert_eq!(
                SetupDiGetDeviceInterfaceDetailW(
                    set,
                    null(),
                    null_mut(),
                    0,
                    null_mut(),
                    null_mut()
                ),
                0
            );
            assert_eq!(GetLastError(), ERROR_INVALID_PARAMETER);
            assert_eq!(SetupDiDestroyDeviceInfoList(set), 1);
            assert_eq!(SetupDiDestroyDeviceInfoList(set), 0);
            assert_eq!(GetLastError(), ERROR_INVALID_HANDLE);
            assert_eq!(SetupDiEnumDeviceInfo(set, 0, null_mut()), 0);
            assert_eq!(GetLastError(), ERROR_INVALID_HANDLE);
        }
    }

    #[test]
    fn interface_sets_need_a_class() {
        unsafe {
            assert_eq!(
                SetupDiGetClassDevsW(null(), null(), 0, DIGCF_DEVICEINTERFACE),
                INVALID_HANDLE_VALUE
            );
            assert_eq!(GetLastError(), ERROR_INVALID_PARAMETER);
            let all =
                SetupDiGetClassDevsW(null(), null(), 0, DIGCF_DEVICEINTERFACE | DIGCF_ALLCLASSES);
            assert_ne!(all, INVALID_HANDLE_VALUE);
            assert_eq!(SetupDiDestroyDeviceInfoList(all), 1);
        }
        assert!(crate::lookup("SETUPAPI.dll", "SetupDiGetClassDevsA").is_some());
    }
}
