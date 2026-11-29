//! `api-ms-win-core-winrt`: apartment initialization, activation factories and the apartment
//! shutdown notifications.
//!
//! The one importer is the C++/WinRT runtime (`vccorlib140.dll`), and its call sites fix the
//! contract: `RoInitialize` gets the apartment kind (0 = single-threaded, 1 = multithreaded;
//! image offset 0x1800251f0), `RoGetActivationFactory` gets the class id as an `HSTRING`, a
//! `REFIID` and a `void **` (0x1800253c0), and the apartment identifier is the token the COM side
//! already keeps for the thread (0x1800258e0). The apartment model itself is shared with
//! `CoInitializeEx` in `api_ms_win_core_com`, because WinRT and COM use the same apartments.
//!
//! The host registers no WinRT classes of its own: an unknown class id answers
//! `REGDB_E_CLASSNOTREG`, which is exactly what Windows answers for a class nobody registered.
//! `RoRegisterActivationFactories` is the documented way for a runtime to supply factories, and it
//! is implemented for real, so a module that grows a WinRT class can hook it in there.

use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

use crate::api_ms_win_core_com::{
    context_token, current_apartment, init_apartment, uninit_apartment, APARTMENT_MTA,
    APARTMENT_STA, CO_E_NOTINITIALIZED, REGDB_E_CLASSNOTREG,
};
use crate::api_ms_win_core_winrt_string::{hstring_from_units, hstring_release, hstring_units};
use crate::com::{Guid, E_INVALIDARG, HRESULT, S_OK};

/// A factory callback, the type `RoRegisterActivationFactories` takes:
/// `HRESULT (*)(HSTRING activatableClassId, IActivationFactory **factory)`.
type GetActivationFactory = unsafe extern "win64" fn(usize, *mut *mut c_void) -> HRESULT;

/// One `RoRegisterActivationFactories` call: the class ids and the callback they share.
struct Registration {
    cookie: usize,
    class_ids: Vec<Vec<u16>>,
    callback: usize,
}

static REGISTRATIONS: Mutex<Vec<Registration>> = Mutex::new(Vec::new());

/// One `RoRegisterForApartmentShutdown` call.
struct ShutdownCallback {
    cookie: usize,
    /// The callback and context are kept for the process lifetime: the host never shuts an
    /// apartment down, so they are not invoked (Windows calls them when the UI apartment ends).
    #[allow(dead_code)]
    callback: usize,
    #[allow(dead_code)]
    context: usize,
}

static SHUTDOWN_CALLBACKS: Mutex<Vec<ShutdownCallback>> = Mutex::new(Vec::new());

/// Cookies for both registries: unique, never reused.
static NEXT_COOKIE: AtomicUsize = AtomicUsize::new(1);

fn next_cookie() -> usize {
    NEXT_COOKIE.fetch_add(1, Ordering::Relaxed)
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

win32! {
    module "api-ms-win-core-winrt";

    // `RO_INIT_SINGLETHREADED` 0, `RO_INIT_MULTITHREADED` 1; anything else is invalid.
    Native fn RoInitialize(init_type: u32) -> HRESULT {
        let kind = match init_type {
            0 => APARTMENT_STA,
            1 => APARTMENT_MTA,
            _ => return E_INVALIDARG,
        };
        init_apartment(kind)
    }
    Native fn RoUninitialize() {
        uninit_apartment();
    }
    // HRESULT RoGetApartmentIdentifier(UINT64 *apartmentIdentifier)
    Native fn RoGetApartmentIdentifier(out: *mut u64) -> HRESULT {
        if out.is_null() {
            return E_INVALIDARG;
        }
        match context_token() {
            Some(token) => {
                *out = token as u64;
                S_OK
            }
            None => CO_E_NOTINITIALIZED,
        }
    }
    // HRESULT RoRegisterForApartmentShutdown(PINITIALIZESPY_CALLBACK callback, UINT_PTR context,
    // RO_APARTMENT_SHUTDOWN_COOKIE *cookie)
    Native fn RoRegisterForApartmentShutdown(
        callback: usize,
        context: usize,
        cookie: *mut usize
    ) -> HRESULT {
        if cookie.is_null() || callback == 0 {
            return E_INVALIDARG;
        }
        if current_apartment().is_none() {
            return CO_E_NOTINITIALIZED;
        }
        let c = next_cookie();
        lock(&SHUTDOWN_CALLBACKS).push(ShutdownCallback {
            cookie: c,
            callback,
            context,
        });
        *cookie = c;
        S_OK
    }
    Native fn RoUnregisterForApartmentShutdown(cookie: usize) {
        lock(&SHUTDOWN_CALLBACKS).retain(|s| s.cookie != cookie);
    }
    // HRESULT RoRegisterActivationFactories(HSTRING *classIds, PFNGETACTIVATIONFACTORY callback,
    // UINT32 count, RO_REGISTRATION_COOKIE *cookie)
    Native fn RoRegisterActivationFactories(
        class_ids: *const usize,
        callback: usize,
        count: u32,
        cookie: *mut usize
    ) -> HRESULT {
        if class_ids.is_null() || callback == 0 || count == 0 || cookie.is_null() {
            return E_INVALIDARG;
        }
        let ids: Vec<Vec<u16>> = (0..count as usize)
            // SAFETY: `count` HSTRINGs as the caller promises.
            .map(|i| unsafe { hstring_units(*class_ids.add(i)) }.to_vec())
            .collect();
        let c = next_cookie();
        lock(&REGISTRATIONS).push(Registration {
            cookie: c,
            class_ids: ids,
            callback,
        });
        *cookie = c;
        S_OK
    }
    Native fn RoRevokeActivationFactories(cookie: usize) {
        lock(&REGISTRATIONS).retain(|r| r.cookie != cookie);
    }
    Native fn RoGetActivationFactory(
        class_id: usize,
        iid: *const Guid,
        out: *mut *mut c_void
    ) -> HRESULT {
        if out.is_null() || iid.is_null() {
            return E_INVALIDARG;
        }
        *out = std::ptr::null_mut();
        if class_id == 0 {
            return E_INVALIDARG;
        }
        // SAFETY: a live HSTRING handed out by the string module.
        let wanted = unsafe { hstring_units(class_id) };
        // Find the registration first and release the registry lock before the callback runs: a
        // factory may itself activate another class.
        let found = lock(&REGISTRATIONS)
            .iter()
            .find(|r| r.class_ids.iter().any(|id| id == wanted))
            .map(|r| (r.callback, wanted.to_vec()));
        let Some((callback, units)) = found else {
            return REGDB_E_CLASSNOTREG;
        };
        let class_hstring = hstring_from_units(&units);
        // SAFETY: the callback was registered with this signature.
        let call: GetActivationFactory = unsafe { std::mem::transmute(callback) };
        let hr = unsafe { call(class_hstring, out) };
        hstring_release(class_hstring);
        hr
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api_ms_win_core_com::RPC_E_CHANGED_MODE;
    use crate::api_ms_win_core_winrt_string::hstring_from_units;
    use crate::com::S_FALSE;

    static FACTORY_CLASS: Mutex<Vec<u16>> = Mutex::new(Vec::new());
    // The fake object a registered factory hands out (only an identity is needed).
    static FAKE_FACTORY: usize = 0x1234_5678;

    unsafe extern "win64" fn factory_callback(class_id: usize, out: *mut *mut c_void) -> HRESULT {
        // SAFETY: a live HSTRING.
        let units = unsafe { hstring_units(class_id) };
        *lock(&FACTORY_CLASS) = units.to_vec();
        unsafe { *out = FAKE_FACTORY as *mut c_void };
        S_OK
    }

    #[test]
    fn initialize_counts_and_modes() {
        assert_eq!(unsafe { RoInitialize(1) }, S_OK, "multithreaded");
        assert_eq!(
            unsafe { RoInitialize(1) },
            S_FALSE,
            "already initialized, same mode"
        );
        assert_eq!(unsafe { RoInitialize(0) }, RPC_E_CHANGED_MODE);
        assert_eq!(unsafe { RoInitialize(9) }, E_INVALIDARG);
        let mut id = 0u64;
        assert_eq!(unsafe { RoGetApartmentIdentifier(&mut id) }, S_OK);
        assert_ne!(id, 0);
        unsafe { RoUninitialize() };
        unsafe { RoUninitialize() };
        // the last call left the apartment: the identifier is no longer available
        assert_eq!(
            unsafe { RoGetApartmentIdentifier(&mut id) },
            CO_E_NOTINITIALIZED
        );
        assert_eq!(
            unsafe { RoGetApartmentIdentifier(std::ptr::null_mut()) },
            E_INVALIDARG
        );
        unsafe { RoUninitialize() }; // an extra one is harmless
                                     // single-threaded this time
        assert_eq!(unsafe { RoInitialize(0) }, S_OK);
        unsafe { RoUninitialize() };
    }

    #[test]
    fn registered_factories_are_found_and_revoked() {
        let class_units: Vec<u16> = "Nativ64.Test".encode_utf16().collect();
        let class_id = hstring_from_units(&class_units);
        let mut cookie = 0usize;
        unsafe {
            assert_eq!(
                RoRegisterActivationFactories(
                    &class_id,
                    factory_callback as *const () as usize,
                    1,
                    &mut cookie
                ),
                S_OK
            );
        }
        assert_ne!(cookie, 0);
        let iid = Guid::new(0x0000_0035, 0x0000, 0x0000, [0xC0, 0, 0, 0, 0, 0, 0, 0x46]);
        let mut out = std::ptr::null_mut();
        unsafe {
            assert_eq!(RoInitialize(0), S_OK);
            assert_eq!(RoGetActivationFactory(class_id, &iid, &mut out), S_OK);
            assert_eq!(
                out as usize, FAKE_FACTORY,
                "the factory's object is passed back"
            );
            assert_eq!(
                *lock(&FACTORY_CLASS),
                class_units,
                "the callback sees the class id"
            );
            // an unknown class is not registered
            let unknown = hstring_from_units(&"Nativ64.Unknown".encode_utf16().collect::<Vec<_>>());
            out = std::ptr::null_mut();
            assert_eq!(
                RoGetActivationFactory(unknown, &iid, &mut out),
                REGDB_E_CLASSNOTREG
            );
            assert!(out.is_null());
            // null arguments
            assert_eq!(
                RoGetActivationFactory(class_id, std::ptr::null(), &mut out),
                E_INVALIDARG
            );
            assert_eq!(
                RoGetActivationFactory(class_id, &iid, std::ptr::null_mut()),
                E_INVALIDARG
            );
            assert_eq!(RoGetActivationFactory(0, &iid, &mut out), E_INVALIDARG);
            hstring_release(unknown);
            // after revoking, the class is unknown again
            RoRevokeActivationFactories(cookie);
            assert_eq!(
                RoGetActivationFactory(class_id, &iid, &mut out),
                REGDB_E_CLASSNOTREG
            );
            hstring_release(class_id);
            RoUninitialize();
        }
    }

    #[test]
    fn apartment_shutdown_callbacks_register() {
        unsafe {
            assert_eq!(RoInitialize(0), S_OK);
            let mut cookie = 0usize;
            assert_eq!(
                RoRegisterForApartmentShutdown(0x1000, 0x2000, &mut cookie),
                S_OK
            );
            assert_ne!(cookie, 0);
            assert_eq!(
                RoRegisterForApartmentShutdown(0x1000, 0x2000, std::ptr::null_mut()),
                E_INVALIDARG
            );
            assert_eq!(
                RoRegisterForApartmentShutdown(0, 0x2000, &mut cookie),
                E_INVALIDARG
            );
            RoUnregisterForApartmentShutdown(cookie);
            RoUnregisterForApartmentShutdown(cookie); // unregistering twice is harmless
            RoUninitialize();
            // registration outside an initialized apartment is refused
            assert_eq!(
                RoRegisterForApartmentShutdown(0x1000, 0x2000, &mut cookie),
                CO_E_NOTINITIALIZED
            );
        }
    }
}
