//! `XSystem` and `XAnalytics`: the console's identity and sandbox, and how analytics describe
//! the device.
//!
//! The api and interface ids are the console GDK table's, as another loader's table and the
//! title's own requests show (`refs/VIctory-NVIDIA-zxoxz`, `victory-hle/modules/xsystem.rs`):
//! the system provider `e349bd1a` (the 2026 interface `1861cf2e` is already answered by the
//! system object in [`crate::xgameruntime`]; the older `6fd71f09` the shipped 2022-era client
//! asks with is answered here with the same slots) and the analytics provider `b884675d`, whose
//! interface id is the provider's. Our runs logged the analytics pair as refused; it is
//! answered here.
//!
//! The answers are fixed: one offline retail console of the model [`crate::output::console`]
//! names. Analytics describe the host as a console (the "Xbox" family and the model's form),
//! because that is the platform the title asks about.

use std::ffi::c_void;

use crate::com::Guid;
use crate::xgameruntime::{new_object, table, Table, API_SYSTEM, IID_SYSTEM_2022};

/// Analytics information; its interface id is the provider's.
pub const ANALYTICS: Guid = Guid::new(
    0xb884_675d,
    0xb738,
    0x4a9c,
    [0x81, 0x5d, 0x9a, 0x9a, 0x1e, 0x0c, 0x6c, 0x9b],
);
static ANALYTICS_IIDS: [Guid; 2] = [ANALYTICS, ANALYTICS];

/// `XVersion` (`XGameRuntimeTypes.h`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Version {
    pub major: u16,
    pub minor: u16,
    pub build: u16,
    pub revision: u16,
}

/// `XSystemAnalyticsInfo` (`XSystem.h`, 0x90 bytes): the OS versions and two NUL-terminated
/// 64-byte names.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AnalyticsInfo {
    pub os: Version,
    pub hosting_os: Version,
    pub family: [u8; 64],
    pub form: [u8; 64],
}

const _: () = assert!(std::mem::size_of::<AnalyticsInfo>() == 0x90);

/// The OS the console reports.
const OS: Version = Version {
    major: 10,
    minor: 0,
    build: 22000,
    revision: 0,
};

/// A NUL-padded 64-byte name.
fn padded(text: &str) -> [u8; 64] {
    let mut out = [0; 64];
    let bytes = text.as_bytes();
    let n = bytes.len().min(64);
    out[..n].copy_from_slice(&bytes[..n]);
    out
}

/// The console's form: the model the run was told it is.
fn form() -> [u8; 64] {
    // output::console() distinguishes the models by their GDK device type (6 and 7).
    if crate::output::console().device_type == crate::output::SERIES_X.device_type {
        padded("Xbox Series X")
    } else {
        padded("Xbox Series S")
    }
}

/// `XSystemGetAnalyticsInfo(out)`: a struct this large comes back through the caller's buffer,
/// whose address is also the return value.
///
/// # Safety
/// `out` is NULL or valid for one [`AnalyticsInfo`].
unsafe extern "win64" fn analytics_info(
    _: *mut c_void,
    out: *mut AnalyticsInfo,
) -> *mut AnalyticsInfo {
    if out.is_null() {
        return std::ptr::null_mut();
    }
    let info = AnalyticsInfo {
        os: OS,
        hosting_os: OS,
        family: padded("Xbox"),
        form: form(),
    };
    out.write(info);
    out
}

const ANALYTICS_SLOTS: usize = 4;
static ANALYTICS_VTBL: Table<ANALYTICS_SLOTS> = table!(ANALYTICS_SLOTS; analytics_info);

/// The analytics object (and the older system interface) for `QueryApiImpl`, or None for
/// another api.
pub fn query(api: &Guid, iid: &Guid) -> Option<*mut c_void> {
    if *api == API_SYSTEM && *iid == IID_SYSTEM_2022 {
        return Some(crate::xgameruntime::system_object_2022());
    }
    if *api == ANALYTICS && *iid == ANALYTICS {
        return Some(new_object(&ANALYTICS_VTBL, &ANALYTICS_IIDS));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::xgameruntime::{method, S_OK};

    #[test]
    fn analytics_describe_a_console() {
        let obj = query(&ANALYTICS, &ANALYTICS).expect("the analytics provider answers");
        let mut info = std::mem::MaybeUninit::<AnalyticsInfo>::uninit();
        // SAFETY: slot 3 writes one AnalyticsInfo.
        let get: unsafe extern "win64" fn(*mut c_void, *mut AnalyticsInfo) -> *mut AnalyticsInfo =
            unsafe { method(obj, 3) };
        let at = info.as_mut_ptr();
        // SAFETY: the buffer is writable.
        assert_eq!(unsafe { get(obj, at) }, at);
        // SAFETY: written by the call.
        let info = unsafe { info.assume_init() };
        assert_eq!(info.os, OS);
        assert_eq!(&info.family[..5], b"Xbox\0");
        assert!(info.form.starts_with(b"Xbox Series "));
        // NUL-terminated inside the 64 bytes
        assert!(info.family.contains(&0));
        assert!(info.form.contains(&0));
    }

    #[test]
    fn the_older_system_interface_is_served_with_the_same_slots() {
        let obj = query(&API_SYSTEM, &IID_SYSTEM_2022).expect("the older interface answers");
        // SAFETY: slot 4 is `XGetXboxLiveSandboxId`.
        let sandbox: unsafe extern "win64" fn(*mut c_void, usize, *mut u8, *mut usize) -> i32 =
            unsafe { method(obj, 4) };
        let mut buffer = [0xffu8; 8];
        let mut used = 0usize;
        // SAFETY: the buffer holds 8 bytes.
        assert_eq!(
            unsafe { sandbox(obj, 8, buffer.as_mut_ptr(), &mut used) },
            S_OK
        );
        assert_eq!(&buffer[..7], b"RETAIL\0");
        assert_eq!(used, 7);
    }

    #[test]
    fn the_provider_answers_its_own_pairs_only() {
        let other = Guid::new(1, 2, 3, [4; 8]);
        assert!(query(&ANALYTICS, &ANALYTICS).is_some());
        assert!(query(&API_SYSTEM, &IID_SYSTEM_2022).is_some());
        assert!(query(&API_SYSTEM, &API_SYSTEM).is_none());
        assert!(query(&ANALYTICS, &other).is_none());
        assert!(query(&other, &other).is_none());
    }
}
