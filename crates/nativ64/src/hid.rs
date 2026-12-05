//! `hid`: the HID class library of a machine with no HID device.
//!
//! No HID device path exists (setupapi enumerates none), so there is no device handle and no
//! preparsed data: the `HidD_*` calls fail with `ERROR_INVALID_HANDLE` and the `HidP_*` parsers
//! with `HIDP_STATUS_INVALID_PREPARSED_DATA`. Only the class GUID is real.

use crate::api_ms_win_core_errorhandling::set_last_error;

const ERROR_INVALID_HANDLE: u32 = 6;
/// `HIDP_STATUS_INVALID_PREPARSED_DATA`.
const INVALID_PREPARSED_DATA: i32 = 0xC011_0001u32 as i32;

/// `GUID_DEVINTERFACE_HID`, `{4D1E55B2-F16F-11CF-88CB-001111000030}`.
const HID_GUID: [u8; 16] = [
    0xB2, 0x55, 0x1E, 0x4D, 0x6F, 0xF1, 0xCF, 0x11, 0x88, 0xCB, 0x00, 0x11, 0x11, 0x00, 0x00, 0x30,
];

/// A `BOOLEAN` call on a handle that cannot exist.
fn no_device() -> u8 {
    set_last_error(ERROR_INVALID_HANDLE);
    0
}

win32! {
    module "hid";
    Native fn HidD_GetHidGuid(out: *mut u8) {
        if !out.is_null() {
            std::ptr::copy_nonoverlapping(HID_GUID.as_ptr(), out, 16);
        }
    }
    Native fn HidD_GetAttributes(_h: usize, _a: *mut u8) -> u8 { no_device() }
    Native fn HidD_GetPreparsedData(_h: usize, out: *mut usize) -> u8 {
        if !out.is_null() {
            out.write_unaligned(0);
        }
        no_device()
    }
    Native fn HidD_FreePreparsedData(_p: usize) -> u8 { no_device() }
    Native fn HidD_GetManufacturerString(_h: usize, _b: *mut u8, _n: u32) -> u8 { no_device() }
    Native fn HidD_GetProductString(_h: usize, _b: *mut u8, _n: u32) -> u8 { no_device() }
    Native fn HidD_GetSerialNumberString(_h: usize, _b: *mut u8, _n: u32) -> u8 { no_device() }
    Native fn HidD_GetIndexedString(_h: usize, _i: u32, _b: *mut u8, _n: u32) -> u8 { no_device() }
    Native fn HidD_GetFeature(_h: usize, _b: *mut u8, _n: u32) -> u8 { no_device() }
    Native fn HidD_SetFeature(_h: usize, _b: *const u8, _n: u32) -> u8 { no_device() }
    Native fn HidD_GetInputReport(_h: usize, _b: *mut u8, _n: u32) -> u8 { no_device() }
    Native fn HidD_SetOutputReport(_h: usize, _b: *const u8, _n: u32) -> u8 { no_device() }
    Native fn HidD_GetNumInputBuffers(_h: usize, _n: *mut u32) -> u8 { no_device() }
    Native fn HidD_SetNumInputBuffers(_h: usize, _n: u32) -> u8 { no_device() }
    Native fn HidD_FlushQueue(_h: usize) -> u8 { no_device() }
    Native fn HidP_GetCaps(_p: usize, _c: *mut u8) -> i32 { INVALID_PREPARSED_DATA }
    Native fn HidP_GetButtonCaps(_t: i32, _c: *mut u8, len: *mut u16, _p: usize) -> i32 {
        if !len.is_null() {
            len.write_unaligned(0);
        }
        INVALID_PREPARSED_DATA
    }
    Native fn HidP_GetValueCaps(_t: i32, _c: *mut u8, len: *mut u16, _p: usize) -> i32 {
        if !len.is_null() {
            len.write_unaligned(0);
        }
        INVALID_PREPARSED_DATA
    }
    Native fn HidP_GetData(_t: i32, _d: *mut u8, len: *mut u32, _p: usize, _r: *mut u8, _rl: u32) -> i32 {
        if !len.is_null() {
            len.write_unaligned(0);
        }
        INVALID_PREPARSED_DATA
    }
    Native fn HidP_MaxDataListLength(_t: i32, _p: usize) -> u32 { 0 }
    Native fn HidP_MaxUsageListLength(_t: i32, _page: u16, _p: usize) -> u32 { 0 }
    Native fn HidP_SetUsages(_t: i32, _page: u16, _link: u16, _u: *mut u16, len: *mut u32, _p: usize, _r: *mut u8, _rl: u32) -> i32 {
        if !len.is_null() {
            len.write_unaligned(0);
        }
        INVALID_PREPARSED_DATA
    }
    Native fn HidP_GetUsages(_t: i32, _page: u16, _link: u16, _u: *mut u16, len: *mut u32, _p: usize, _r: *const u8, _rl: u32) -> i32 {
        if !len.is_null() {
            len.write_unaligned(0);
        }
        INVALID_PREPARSED_DATA
    }
    Native fn HidP_SetUsageValue(_t: i32, _page: u16, _link: u16, _u: u16, _v: u32, _p: usize, _r: *mut u8, _rl: u32) -> i32 {
        INVALID_PREPARSED_DATA
    }
    Native fn HidP_GetUsageValue(_t: i32, _page: u16, _link: u16, _u: u16, v: *mut u32, _p: usize, _r: *const u8, _rl: u32) -> i32 {
        if !v.is_null() {
            v.write_unaligned(0);
        }
        INVALID_PREPARSED_DATA
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api_ms_win_core_errorhandling::GetLastError;
    use std::ptr::null_mut;

    #[test]
    fn class_guid_is_the_hid_one() {
        let mut g = [0u8; 16];
        unsafe { HidD_GetHidGuid(g.as_mut_ptr()) };
        assert_eq!(u32::from_le_bytes(g[..4].try_into().unwrap()), 0x4D1E_55B2);
        assert_eq!(u16::from_le_bytes([g[4], g[5]]), 0xF16F);
        assert_eq!(&g[8..], &[0x88, 0xCB, 0, 0x11, 0x11, 0, 0, 0x30]);
    }

    #[test]
    fn everything_else_fails_cleanly() {
        unsafe {
            let mut pre = 7usize;
            assert_eq!(HidD_GetPreparsedData(1, &mut pre), 0);
            assert_eq!(pre, 0);
            assert_eq!(GetLastError(), ERROR_INVALID_HANDLE);
            assert_eq!(HidD_GetAttributes(1, null_mut()), 0);
            let mut n = 5u16;
            assert_eq!(
                HidP_GetButtonCaps(0, null_mut(), &mut n, 0),
                INVALID_PREPARSED_DATA
            );
            assert_eq!(n, 0);
            assert_eq!(HidP_GetCaps(0, null_mut()), INVALID_PREPARSED_DATA);
            assert_eq!(HidP_MaxDataListLength(0, 0), 0);
        }
        assert!(crate::lookup("HID.DLL", "HidP_GetData").is_some());
    }
}
