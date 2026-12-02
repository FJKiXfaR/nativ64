//! `XDisplay`: the display modes a title asks the console about, and the shell calls around
//! them (HDR mode, display timeout deferrals, URI launching, screenshots).
//!
//! The api and interface ids are the console GDK table's, as another loader's table and the
//! title's own requests show (`refs/VIctory-NVIDIA-zxoxz`, `victory-hle/modules/display.rs`):
//! the HDR provider `03f0fe74`/`35f07670`, the shell provider `1b339674` (its interface id is
//! the provider's) and the capture provider `a4f1aee2`/`22e672d7`. Our runs logged the HDR pair
//! as refused; it is answered here.
//!
//! A host run presents SDR, so `XDisplayTryEnableHdrMode` answers 2 (`Disabled`): the title then
//! renders SDR, which is what we present. The display deferral is accepted (a host process
//! cannot hold the display awake, and not holding it only lets it sleep); URI launching and
//! screenshots answer `E_NOT_SUPPORTED`, which the title's callers treat as "no store, no
//! capture" — the same answers the reference gives.

use std::ffi::{c_char, c_void};

use crate::com::Guid;
use crate::xasync::E_NOT_SUFFICIENT_BUFFER;
use crate::xgameruntime::{new_object, slot_trap, table, Table, S_OK};

/// The HDR provider and the interface the shipped client asks with.
pub const HDR_PROVIDER: Guid = Guid::new(
    0x03f0_fe74,
    0xfdd9,
    0x4e5c,
    [0xb6, 0x30, 0xf9, 0x33, 0x9c, 0x47, 0xac, 0xc5],
);
pub const HDR_IID: Guid = Guid::new(
    0x35f0_7670,
    0x706e,
    0x4bfb,
    [0x94, 0x76, 0x09, 0x07, 0x98, 0xc5, 0xeb, 0xf3],
);
/// The shell provider: launching URIs and display timeout deferrals; its interface id is the
/// provider's.
pub const SHELL: Guid = Guid::new(
    0x1b33_9674,
    0x328d,
    0x4283,
    [0xa2, 0x00, 0x31, 0x71, 0xf1, 0x8d, 0x36, 0x39],
);
/// The capture provider and the interface the title (2026) asks with.
pub const CAPTURE_PROVIDER: Guid = Guid::new(
    0xa4f1_aee2,
    0x4bf1,
    0x4485,
    [0xb0, 0x08, 0xa7, 0xc2, 0x6d, 0x52, 0xac, 0x27],
);
pub const CAPTURE_IID: Guid = Guid::new(
    0x22e6_72d7,
    0xb4e3,
    0x406c,
    [0xbd, 0x50, 0x8f, 0x0d, 0x25, 0x23, 0x6f, 0x9e],
);

static HDR_IIDS: [Guid; 2] = [HDR_PROVIDER, HDR_IID];
static SHELL_IIDS: [Guid; 1] = [SHELL];
static CAPTURE_IIDS: [Guid; 2] = [CAPTURE_PROVIDER, CAPTURE_IID];

/// HDR: 2 is `Disabled` (we present SDR).
pub const XDISPLAY_HDR_MODE_DISABLED: u32 = 2;

const E_NOT_SUPPORTED: i32 = 0x8000_4005u32 as i32;

/// `XDisplayTryEnableHdrMode(preference, out mode info)`: SDR presentation, so disabled. The
/// mode info is left as the title passed it (the reference does not fill it either).
///
/// # Safety
/// `info` is unused.
unsafe extern "win64" fn try_enable_hdr(
    _: *mut c_void,
    preference: u32,
    _info: *mut c_void,
) -> u32 {
    eprintln!("nativ64: XDisplayTryEnableHdrMode({preference}): disabled, SDR presentation");
    XDISPLAY_HDR_MODE_DISABLED
}

/// `XLaunchUri(user, uri)`: no store, browser or console app exists here.
///
/// # Safety
/// `uri` is NULL or NUL-terminated.
unsafe extern "win64" fn launch_uri(
    _: *mut c_void,
    _user: *const c_void,
    uri: *const c_char,
) -> i32 {
    let text = if uri.is_null() {
        String::new()
    } else {
        std::ffi::CStr::from_ptr(uri).to_string_lossy().into_owned()
    };
    eprintln!("nativ64: XLaunchUri({text}): not supported");
    E_NOT_SUPPORTED
}

/// The deferral handle: one fixed address; closing it is free.
static DEFERRAL: u8 = 0;

/// `XDisplayAcquireDeferral(out)`: accepted (the host process cannot hold the display awake,
/// and not holding it only lets it blank).
///
/// # Safety
/// `out` is NULL or valid for one handle.
unsafe extern "win64" fn acquire_deferral(_: *mut c_void, out: *mut *mut c_void) -> i32 {
    if out.is_null() {
        return E_NOT_SUFFICIENT_BUFFER;
    }
    out.write((&raw const DEFERRAL).cast_mut().cast());
    S_OK
}

/// `XDisplayCloseDeferral(handle)`.
///
/// # Safety
/// Unused.
unsafe extern "win64" fn close_deferral(_: *mut c_void, _handle: *mut c_void) {}

/// `XCaptureTakeScreenshot(user, result)`: no capture is available here.
///
/// # Safety
/// Unused.
unsafe extern "win64" fn take_screenshot(
    _: *mut c_void,
    _user: *const c_void,
    _out: *mut c_void,
) -> i32 {
    eprintln!("nativ64: XCaptureTakeScreenshot: not supported");
    E_NOT_SUPPORTED
}

/// A method nobody implemented: logged once with its slot, answered `E_NOTIMPL`.
extern "win64" fn unknown<const SLOT: usize>() -> i32 {
    slot_trap::<{ crate::xgameruntime::AREA_USER }, SLOT>()
}

const HDR_SLOTS: usize = 8;
static HDR_VTBL: Table<HDR_SLOTS> = table!(HDR_SLOTS;
    unknown::<3>,    // QueryDisplayInformation
    try_enable_hdr,  // 4
    unknown::<5>, unknown::<6>, unknown::<7>,
);

const SHELL_SLOTS: usize = 8;
static SHELL_VTBL: Table<SHELL_SLOTS> = table!(SHELL_SLOTS;
    launch_uri,       // 3
    acquire_deferral, // 4
    close_deferral,   // 5
    unknown::<6>, unknown::<7>,
);

const CAPTURE_SLOTS: usize = 8;
static CAPTURE_VTBL: Table<CAPTURE_SLOTS> = table!(CAPTURE_SLOTS;
    unknown::<3>,      // diagnostic screenshot
    unknown::<4>,      // diagnostic clip
    take_screenshot,   // 5
    unknown::<6>, unknown::<7>,
);

/// The display, shell or capture object for `QueryApiImpl`, or None for another api.
pub fn query(api: &Guid, iid: &Guid) -> Option<*mut c_void> {
    if *api == HDR_PROVIDER && HDR_IIDS.contains(iid) {
        return Some(new_object(&HDR_VTBL, &HDR_IIDS));
    }
    if *api == SHELL && *iid == SHELL {
        return Some(new_object(&SHELL_VTBL, &SHELL_IIDS));
    }
    if *api == CAPTURE_PROVIDER && CAPTURE_IIDS.contains(iid) {
        return Some(new_object(&CAPTURE_VTBL, &CAPTURE_IIDS));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::xgameruntime::method;

    #[test]
    fn hdr_is_disabled_and_the_shell_accepts_a_deferral() {
        let hdr = query(&HDR_PROVIDER, &HDR_IID).expect("the HDR provider answers");
        // SAFETY: slot 4 of the HDR object is `XDisplayTryEnableHdrMode`.
        let enable: unsafe extern "win64" fn(*mut c_void, u32, *mut c_void) -> u32 =
            unsafe { method(hdr, 4) };
        // SAFETY: as above.
        assert_eq!(
            unsafe { enable(hdr, 0, std::ptr::null_mut()) },
            XDISPLAY_HDR_MODE_DISABLED
        );
        let shell = query(&SHELL, &SHELL).expect("the shell provider answers");
        // SAFETY: slot 4 of the shell object is `XDisplayAcquireDeferral`.
        let acquire: unsafe extern "win64" fn(*mut c_void, *mut *mut c_void) -> i32 =
            unsafe { method(shell, 4) };
        let mut handle = std::ptr::null_mut();
        // SAFETY: the handle is writable.
        assert_eq!(unsafe { acquire(shell, &mut handle) }, S_OK);
        assert!(!handle.is_null());
        // SAFETY: slot 5 is `XDisplayCloseDeferral`.
        let close: unsafe extern "win64" fn(*mut c_void, *mut c_void) = unsafe { method(shell, 5) };
        // SAFETY: the handle came from `acquire`.
        unsafe { close(shell, handle) };
    }

    #[test]
    fn uri_launching_and_screenshots_are_not_supported() {
        let shell = query(&SHELL, &SHELL).expect("the shell provider answers");
        // SAFETY: slot 3 of the shell object is `XLaunchUri`.
        let launch: unsafe extern "win64" fn(*mut c_void, *const c_void, *const c_char) -> i32 =
            unsafe { method(shell, 3) };
        // SAFETY: a NUL-terminated string.
        let uri = c"https://example.invalid/".as_ptr();
        // SAFETY: as above.
        assert_eq!(
            unsafe { launch(shell, std::ptr::null(), uri) },
            E_NOT_SUPPORTED
        );
        let capture = query(&CAPTURE_PROVIDER, &CAPTURE_IID).expect("the capture provider answers");
        // SAFETY: slot 5 of the capture object is `XCaptureTakeScreenshot`.
        let shot: unsafe extern "win64" fn(*mut c_void, *const c_void, *mut c_void) -> i32 =
            unsafe { method(capture, 5) };
        // SAFETY: as above.
        assert_eq!(
            unsafe { shot(capture, std::ptr::null(), std::ptr::null_mut()) },
            E_NOT_SUPPORTED
        );
    }

    #[test]
    fn the_providers_answer_their_own_pairs_only() {
        let other = Guid::new(1, 2, 3, [4; 8]);
        assert!(query(&HDR_PROVIDER, &HDR_IID).is_some());
        assert!(query(&HDR_PROVIDER, &HDR_PROVIDER).is_some());
        assert!(query(&SHELL, &SHELL).is_some());
        assert!(query(&CAPTURE_PROVIDER, &CAPTURE_IID).is_some());
        assert!(query(&HDR_PROVIDER, &SHELL).is_none());
        assert!(query(&other, &other).is_none());
    }
}
