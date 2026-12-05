//! `dwmapi`: the desktop window manager of a machine that always composes.
//!
//! Composition is on (it cannot be turned off since Windows 8), a window is never cloaked, and
//! window attributes are remembered per window: `DwmSetWindowAttribute` stores, then
//! `DwmGetWindowAttribute` returns it, or the default of an attribute never set.

use crate::com::{HRESULT, S_OK};
use std::collections::HashMap;
use std::sync::Mutex;

const E_INVALIDARG: HRESULT = 0x8007_0057u32 as i32;
const DWMWA_NCRENDERING_ENABLED: u32 = 1;
const DWMWA_EXTENDED_FRAME_BOUNDS: u32 = 9;
const DWMWA_CLOAKED: u32 = 14;
/// One past the last attribute of Windows 11 (`DWMWA_LAST`).
const DWMWA_LAST: u32 = 38;

type AttrMap = HashMap<(usize, u32), Vec<u8>>;

static ATTRS: Mutex<Option<AttrMap>> = Mutex::new(None);

fn attrs<R>(f: impl FnOnce(&mut AttrMap) -> R) -> R {
    f(ATTRS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(HashMap::new))
}

/// The value of an attribute no one set: composition on, nothing cloaked, a zero otherwise.
fn default_value(hwnd: usize, attr: u32, size: usize) -> Vec<u8> {
    let mut v = vec![0u8; size];
    match attr {
        DWMWA_NCRENDERING_ENABLED if size >= 4 => v[0] = 1,
        DWMWA_EXTENDED_FRAME_BOUNDS if size >= 16 => {
            // SAFETY: GetWindowRect writes four i32 into `v`, which holds at least 16 bytes.
            unsafe { crate::user32::GetWindowRect(hwnd, v.as_mut_ptr().cast()) };
        }
        _ => {}
    }
    v
}

win32! {
    module "dwmapi";
    Native fn DwmIsCompositionEnabled(out: *mut i32) -> HRESULT {
        if out.is_null() {
            return E_INVALIDARG;
        }
        out.write_unaligned(1);
        S_OK
    }
    Native fn DwmGetWindowAttribute(hwnd: usize, attr: u32, out: *mut u8, size: u32) -> HRESULT {
        if out.is_null() || attr == 0 || attr >= DWMWA_LAST || size == 0 {
            return E_INVALIDARG;
        }
        let v = attrs(|m| m.get(&(hwnd, attr)).cloned())
            .filter(|v| v.len() == size as usize)
            .unwrap_or_else(|| default_value(hwnd, attr, size as usize));
        std::ptr::copy_nonoverlapping(v.as_ptr(), out, v.len());
        S_OK
    }
    Native fn DwmSetWindowAttribute(hwnd: usize, attr: u32, value: *const u8, size: u32) -> HRESULT {
        // read-only attributes cannot be set
        if value.is_null() || attr == 0 || attr >= DWMWA_LAST || size == 0 || size > 64
            || attr == DWMWA_EXTENDED_FRAME_BOUNDS || attr == DWMWA_CLOAKED {
            return E_INVALIDARG;
        }
        let v = std::slice::from_raw_parts(value, size as usize).to_vec();
        attrs(|m| m.insert((hwnd, attr), v));
        S_OK
    }
    // Returns once the compositor has presented: the next refresh, at 60 Hz.
    Native fn DwmFlush() -> HRESULT {
        std::thread::sleep(std::time::Duration::from_micros(16_667));
        S_OK
    }
    Native fn DwmEnableMMCSS(_enable: i32) -> HRESULT { S_OK }
    Native fn DwmExtendFrameIntoClientArea(_hwnd: usize, _margins: *const u8) -> HRESULT { S_OK }
    Native fn DwmEnableBlurBehindWindow(_hwnd: usize, _bb: *const u8) -> HRESULT { S_OK }
    // An opaque accent colour (the default blue), not opaque-blended.
    Native fn DwmGetColorizationColor(color: *mut u32, opaque_blend: *mut i32) -> HRESULT {
        if color.is_null() || opaque_blend.is_null() {
            return E_INVALIDARG;
        }
        color.write_unaligned(0xC400_78D7);
        opaque_blend.write_unaligned(0);
        S_OK
    }
    // No frame-drawing message is handled here.
    Native fn DwmDefWindowProc(_hwnd: usize, _msg: u32, _w: usize, _l: isize, _res: *mut isize) -> i32 { 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn composition_is_on() {
        let mut on = 0i32;
        unsafe {
            assert_eq!(DwmIsCompositionEnabled(&mut on), S_OK);
            assert_eq!(on, 1);
            assert_eq!(DwmIsCompositionEnabled(std::ptr::null_mut()), E_INVALIDARG);
            assert_eq!(DwmFlush(), S_OK);
            assert_eq!(DwmEnableMMCSS(1), S_OK);
        }
    }

    #[test]
    fn attributes_round_trip_per_window() {
        unsafe {
            let (a, b) = (0xD3A0_0001usize, 0xD3A0_0002usize);
            let mut v = 9u32;
            assert_eq!(
                DwmGetWindowAttribute(a, DWMWA_CLOAKED, (&mut v as *mut u32).cast(), 4),
                S_OK
            );
            assert_eq!(v, 0);
            assert_eq!(
                DwmGetWindowAttribute(a, DWMWA_NCRENDERING_ENABLED, (&mut v as *mut u32).cast(), 4),
                S_OK
            );
            assert_eq!(v, 1);
            let dark = 1u32;
            assert_eq!(
                DwmSetWindowAttribute(a, 20, (&dark as *const u32).cast(), 4),
                S_OK
            );
            let mut got = 0u32;
            assert_eq!(
                DwmGetWindowAttribute(a, 20, (&mut got as *mut u32).cast(), 4),
                S_OK
            );
            assert_eq!(got, 1);
            assert_eq!(
                DwmGetWindowAttribute(b, 20, (&mut got as *mut u32).cast(), 4),
                S_OK
            );
            assert_eq!(got, 0);
            assert_eq!(
                DwmSetWindowAttribute(a, DWMWA_CLOAKED, (&dark as *const u32).cast(), 4),
                E_INVALIDARG
            );
            assert_eq!(
                DwmSetWindowAttribute(a, 99, (&dark as *const u32).cast(), 4),
                E_INVALIDARG
            );
            assert_eq!(
                DwmGetWindowAttribute(a, 0, (&mut got as *mut u32).cast(), 4),
                E_INVALIDARG
            );
        }
        assert!(crate::lookup("dwmapi.dll", "DwmSetWindowAttribute").is_some());
    }
}
