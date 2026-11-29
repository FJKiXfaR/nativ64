//! `api-ms-win-core-winrt-error`: the per-thread error information C++/WinRT propagates.
//!
//! The one importer is `vccorlib140.dll`, and its call sites fix the contract:
//! `RoOriginateError(HRESULT, HSTRING message)` returns a BOOL and is called with a NULL message
//! (image offset 0x180018f61), `RoTransformError(old, new, message)` likewise replaces an error
//! the thread had already originated (0x180018f81), `SetRestrictedErrorInfo` is called both with
//! NULL to clear the thread's error (0x180018fdf) and with the runtime's own
//! `IRestrictedErrorInfo` object (0x18001a606), and `GetRestrictedErrorInfo` hands that object
//! back, AddRef'd, for the runtime to call `GetErrorDetails`/`GetReference` on
//! (0x180018e58-0x180018eee).
//!
//! So the host keeps the same two ways of holding an error per thread: an originated
//! (HRESULT, message) pair, and a restricted error info object the runtime set. Reading the
//! originated pair builds a real `IRestrictedErrorInfo` object (the documented IID
//! {82BA7092-4C88-427D-A7BC-16DD93FEB67E}) whose `GetErrorDetails` hands out BSTRs the caller frees
//! through OLEAUT32, which is exactly what the C++/WinRT runtime does.

use crate::api_ms_win_core_winrt_string::hstring_units;
use crate::com::{ComObject, Guid, IUnknownVtbl, E_POINTER, HRESULT, S_FALSE, S_OK};
use crate::oleaut32::alloc_bstr;
use std::cell::RefCell;

/// `IRestrictedErrorInfo`'s interface id.
pub const IID_IRESTRICTED_ERROR_INFO: Guid = Guid::new(
    0x82BA_7092,
    0x4C88,
    0x427D,
    [0xA7, 0xBC, 0x16, 0xDD, 0x93, 0xFE, 0xB6, 0x7E],
);

/// `GetErrorDetails(BSTR *description, HRESULT *error, BSTR *restrictedDescription,
/// BSTR *capabilitySid)`.
type GetErrorDetails = unsafe extern "win64" fn(
    *mut ComObject<RestrictedVtbl, RestrictedError>,
    *mut *mut u16,
    *mut HRESULT,
    *mut *mut u16,
    *mut *mut u16,
) -> HRESULT;

/// `GetReference(BSTR *reference)`.
type GetReference = unsafe extern "win64" fn(
    *mut ComObject<RestrictedVtbl, RestrictedError>,
    *mut *mut u16,
) -> HRESULT;

#[repr(C)]
struct RestrictedVtbl {
    unknown: IUnknownVtbl<RestrictedVtbl, RestrictedError>,
    get_error_details: GetErrorDetails,
    get_reference: GetReference,
}

/// The payload of the `IRestrictedErrorInfo` object the host builds for an originated error.
#[repr(C)]
pub struct RestrictedError {
    error: HRESULT,
    message: Vec<u16>,
}

unsafe extern "win64" fn get_error_details(
    this: *mut ComObject<RestrictedVtbl, RestrictedError>,
    description: *mut *mut u16,
    error: *mut HRESULT,
    restricted_description: *mut *mut u16,
    capability_sid: *mut *mut u16,
) -> HRESULT {
    // SAFETY: `this` is a live object of ours.
    let data = unsafe { &(*this).data };
    if !description.is_null() {
        unsafe { *description = alloc_bstr(&data.message) };
    }
    if !error.is_null() {
        unsafe { *error = data.error };
    }
    if !restricted_description.is_null() {
        // The restricted description is the same text here: the host has no capability SID.
        unsafe { *restricted_description = alloc_bstr(&data.message) };
    }
    if !capability_sid.is_null() {
        unsafe { *capability_sid = std::ptr::null_mut() };
    }
    S_OK
}

unsafe extern "win64" fn get_reference(
    _this: *mut ComObject<RestrictedVtbl, RestrictedError>,
    reference: *mut *mut u16,
) -> HRESULT {
    if !reference.is_null() {
        // An empty reference: the host has no symbol reference to point the caller at.
        unsafe { *reference = alloc_bstr(&[]) };
    }
    S_OK
}

static RESTRICTED_VTBL: RestrictedVtbl = RestrictedVtbl {
    unknown: IUnknownVtbl::new(),
    get_error_details,
    get_reference,
};

static RESTRICTED_IIDS: &[Guid] = &[IID_IRESTRICTED_ERROR_INFO];

/// Builds the `IRestrictedErrorInfo` object for an originated error, one reference for the caller.
fn make_error_object(error: HRESULT, message: &[u16]) -> usize {
    ComObject::create(
        &RESTRICTED_VTBL,
        RESTRICTED_IIDS,
        RestrictedError {
            error,
            message: message.to_vec(),
        },
    ) as usize
}

fn add_ref(object: usize) {
    // SAFETY: `object` is a live COM object.
    unsafe {
        let vtbl = *(object as *const *const usize);
        let add: unsafe extern "win64" fn(usize) -> u32 = std::mem::transmute(*vtbl.add(1));
        add(object);
    }
}

fn release(object: usize) {
    // SAFETY: `object` is a live COM object.
    unsafe {
        let vtbl = *(object as *const *const usize);
        let rel: unsafe extern "win64" fn(usize) -> u32 = std::mem::transmute(*vtbl.add(2));
        rel(object);
    }
}

#[derive(Default)]
struct Originated {
    error: HRESULT,
    message: Vec<u16>,
}

#[derive(Default)]
struct Slots {
    /// The (HRESULT, message) an `RoOriginateError`/`RoTransformError` recorded.
    originated: Option<Originated>,
    /// An `IRestrictedErrorInfo` the runtime set, or one built from `originated`.
    object: Option<usize>,
}

thread_local! {
    static SLOTS: RefCell<Slots> = RefCell::new(Slots::default());
}

/// The latest error this thread originated, as `(hr, message)`; the tests and diagnostics use it.
pub fn originated_error() -> Option<(HRESULT, Vec<u16>)> {
    SLOTS.with(|s| {
        s.borrow()
            .originated
            .as_ref()
            .map(|o| (o.error, o.message.clone()))
    })
}

win32! {
    module "api-ms-win-core-winrt-error";

    // BOOL RoOriginateError(HRESULT error, HSTRING message): TRUE when this call recorded it.
    Native fn RoOriginateError(error: HRESULT, message: usize) -> i32 {
        SLOTS.with(|s| {
            let mut slots = s.borrow_mut();
            // A restricted error info object takes precedence; the first originated error wins.
            if slots.object.is_some() || slots.originated.is_some() {
                return 0;
            }
            let message = unsafe { hstring_units(message) }.to_vec();
            slots.originated = Some(Originated { error, message });
            1
        })
    }
    // BOOL RoTransformError(HRESULT oldError, HRESULT newError, HSTRING message).
    Native fn RoTransformError(old_error: HRESULT, new_error: HRESULT, message: usize) -> i32 {
        SLOTS.with(|s| {
            let mut slots = s.borrow_mut();
            if slots.object.is_some() {
                return 0;
            }
            match slots.originated.as_mut() {
                Some(o) if o.error == old_error => {
                    o.error = new_error;
                    o.message = unsafe { hstring_units(message) }.to_vec();
                    1
                }
                _ => 0,
            }
        })
    }
    // HRESULT GetRestrictedErrorInfo(IRestrictedErrorInfo **ppRestrictedErrorInfo):
    // S_OK with an AddRef'd object, S_FALSE when the thread has no error.
    Native fn GetRestrictedErrorInfo(out: *mut usize) -> HRESULT {
        if out.is_null() {
            return E_POINTER;
        }
        unsafe { *out = 0 };
        SLOTS.with(|s| {
            let mut slots = s.borrow_mut();
            if slots.object.is_none() {
                let Some(originated) = slots.originated.as_ref() else {
                    return S_FALSE;
                };
                let object = make_error_object(originated.error, &originated.message);
                add_ref(object); // the slot keeps its own reference
                slots.object = Some(object);
            }
            let object = slots.object.unwrap();
            add_ref(object);
            unsafe { *out = object };
            S_OK
        })
    }
    // HRESULT SetRestrictedErrorInfo(IRestrictedErrorInfo *pRestrictedErrorInfo); NULL clears.
    Native fn SetRestrictedErrorInfo(object: usize) -> HRESULT {
        SLOTS.with(|s| {
            let mut slots = s.borrow_mut();
            if slots.object == Some(object) && object != 0 {
                return S_OK;
            }
            if object != 0 {
                add_ref(object);
            }
            let previous = slots.object;
            slots.object = if object == 0 { None } else { Some(object) };
            if let Some(old) = previous {
                release(old);
            }
            // Setting an error replaces (or, with NULL, clears) the originated record too.
            slots.originated = None;
            S_OK
        })
    }
}

/// The `IRestrictedErrorInfo` vtable the host builds, for tests that need the object's identity.
#[doc(hidden)]
pub fn restricted_error_object(error: HRESULT, message: &[u16]) -> usize {
    make_error_object(error, message)
}

/// Releases a raw COM reference (helper for tests and callers of [`restricted_error_object`]).
///
/// # Safety
/// `object` is a live COM object reference.
pub unsafe fn release_object(object: usize) {
    release(object);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api_ms_win_core_winrt_string::{hstring_from_units, hstring_release};
    use crate::com::IID_IUNKNOWN;
    use crate::oleaut32::{bstr_units, free_bstr};

    /// The function pointer at `slot` of a COM object's vtable.
    unsafe fn vtable_slot(object: usize, slot: usize) -> usize {
        // SAFETY: `object` is a live COM object.
        let vtbl = unsafe { *(object as *const *const usize) };
        unsafe { *vtbl.add(slot) }
    }

    #[test]
    fn originating_and_capturing_an_error() {
        let message: Vec<u16> = "boom".encode_utf16().collect();
        let text = hstring_from_units(&message);
        unsafe {
            assert_eq!(RoOriginateError(0x8000_4005u32 as i32, text), 1);
            // the first error wins
            assert_eq!(RoOriginateError(0x8000_4001u32 as i32, 0), 0);
            assert_eq!(
                originated_error(),
                Some((0x8000_4005u32 as i32, message.clone()))
            );
            let mut info = 0usize;
            assert_eq!(GetRestrictedErrorInfo(&mut info), S_OK);
            assert_ne!(info, 0);
            // the object answers IRestrictedErrorInfo and IUnknown
            let mut out = 0usize;
            let qi: unsafe extern "win64" fn(usize, *const Guid, *mut usize) -> HRESULT =
                std::mem::transmute(vtable_slot(info, 0));
            assert_eq!(qi(info, &IID_IRESTRICTED_ERROR_INFO, &mut out), S_OK);
            assert_eq!(out, info);
            out = 0;
            assert_eq!(qi(info, &IID_IUNKNOWN, &mut out), S_OK);
            // GetErrorDetails hands out BSTRs plus the HRESULT
            let get_details: unsafe extern "win64" fn(
                usize,
                *mut *mut u16,
                *mut HRESULT,
                *mut *mut u16,
                *mut *mut u16,
            ) -> HRESULT = std::mem::transmute(vtable_slot(info, 3));
            let (mut description, mut error, mut restricted, mut sid) = (
                std::ptr::null_mut::<u16>(),
                0i32,
                std::ptr::null_mut::<u16>(),
                0x1234 as *mut u16,
            );
            assert_eq!(
                get_details(
                    info,
                    &mut description,
                    &mut error,
                    &mut restricted,
                    &mut sid
                ),
                S_OK
            );
            assert_eq!(error, 0x8000_4005u32 as i32);
            assert_eq!(bstr_units(description), &message[..]);
            assert_eq!(bstr_units(restricted), &message[..]);
            assert!(sid.is_null());
            free_bstr(description);
            free_bstr(restricted);
            // GetReference gives an empty BSTR
            let get_reference: unsafe extern "win64" fn(usize, *mut *mut u16) -> HRESULT =
                std::mem::transmute(vtable_slot(info, 4));
            let mut reference = std::ptr::null_mut::<u16>();
            assert_eq!(get_reference(info, &mut reference), S_OK);
            assert_eq!(bstr_units(reference), &[]);
            free_bstr(reference);
            release_object(info);
            // clearing brings the thread back to no error
            assert_eq!(SetRestrictedErrorInfo(0), S_OK);
            assert_eq!(originated_error(), None);
            assert_eq!(GetRestrictedErrorInfo(&mut info), S_FALSE);
            assert_eq!(info, 0);
            hstring_release(text);
        }
    }

    #[test]
    fn transforming_an_originated_error() {
        let old = 0x8000_4005u32 as i32;
        let new = 0x8000_000Bu32 as i32;
        let first = hstring_from_units(&"first".encode_utf16().collect::<Vec<_>>());
        let second = hstring_from_units(&"second".encode_utf16().collect::<Vec<_>>());
        unsafe {
            assert_eq!(
                RoTransformError(old, new, first),
                0,
                "nothing originated yet"
            );
            assert_eq!(RoOriginateError(old, first), 1);
            assert_eq!(
                RoTransformError(0x8000_4001u32 as i32, new, second),
                0,
                "the old code must match"
            );
            assert_eq!(RoTransformError(old, new, second), 1);
            let (error, message) = originated_error().unwrap();
            assert_eq!(error, new);
            assert_eq!(message, "second".encode_utf16().collect::<Vec<_>>());
            SetRestrictedErrorInfo(0);
            hstring_release(first);
            hstring_release(second);
        }
    }

    #[test]
    fn a_set_object_is_handed_back() {
        let object = restricted_error_object(
            0x8007_000Eu32 as i32,
            &"out of memory".encode_utf16().collect::<Vec<_>>(),
        );
        unsafe {
            assert_eq!(SetRestrictedErrorInfo(object), S_OK);
            let mut got = 0usize;
            assert_eq!(GetRestrictedErrorInfo(&mut got), S_OK);
            assert_eq!(got, object, "the same object comes back");
            release_object(got);
            release_object(object);
            // a second set of the same object is idempotent
            assert_eq!(SetRestrictedErrorInfo(object), S_OK);
            assert_eq!(SetRestrictedErrorInfo(0), S_OK);
            assert_eq!(GetRestrictedErrorInfo(std::ptr::null_mut()), E_POINTER);
        }
    }
}
