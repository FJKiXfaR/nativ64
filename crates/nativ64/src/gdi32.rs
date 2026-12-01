//! `gdi32` and `opengl32`: the handful of calls a Direct3D title makes around its window.
//!
//! There is no GDI: device contexts are opaque handles, pixel-format calls succeed (pixel format
//! 1 is always chosen), `SwapBuffers` does nothing and `GetDeviceCaps` describes the one
//! 1920x1080, 32-bit, 60 Hz, 96 dpi display of [`crate::user32`]. There is no OpenGL: every
//! `wgl*` call fails (NULL context), so a title that probes OpenGL falls back to Direct3D.

use crate::api_ms_win_core_errorhandling::set_last_error;
use std::sync::atomic::{AtomicUsize, Ordering};

static NEXT_DC: AtomicUsize = AtomicUsize::new(0x0001_FF40);

fn caps(index: i32) -> i32 {
    match index {
        8 | 118 => 1920,  // HORZRES, DESKTOPHORZRES
        10 | 117 => 1080, // VERTRES, DESKTOPVERTRES
        4 => 508,         // HORZSIZE (mm at 96 dpi)
        6 => 286,         // VERTSIZE
        12 => 32,         // BITSPIXEL
        14 => 1,          // PLANES
        24 => -1,         // NUMCOLORS: more than 256
        88 | 90 => 96,    // LOGPIXELSX / Y
        116 => 60,        // VREFRESH
        _ => 0,
    }
}

win32! {
    module "gdi32";
    Native fn ChoosePixelFormat(_dc: usize, _pfd: *const u8) -> i32 { 1 }
    Native fn SetPixelFormat(_dc: usize, _format: i32, _pfd: *const u8) -> i32 { 1 }
    Native fn SwapBuffers(_dc: usize) -> i32 { 1 }
    Native fn GetDeviceCaps(_dc: usize, index: i32) -> i32 { caps(index) }
    Native fn CreateCompatibleDC(_dc: usize) -> usize { NEXT_DC.fetch_add(2, Ordering::Relaxed) }
    Native fn DeleteDC(_dc: usize) -> i32 { 1 }
    Native fn GetObjectA(_h: usize, _len: i32, _out: *mut u8) -> i32 { 0 }
    Native fn GetTextExtentPoint32W(_dc: usize, _text: *const u16, _n: i32, _size: *mut i32) -> i32 {
        set_last_error(6);
        0
    }
}

pub mod opengl32 {
    //! The `wgl*` entry points: all fail.
    use super::set_last_error;

    win32! {
        module "opengl32";
        Native fn wglCreateContext(_dc: usize) -> usize {
            set_last_error(2000); // ERROR_INVALID_PIXEL_FORMAT
            0
        }
        Native fn wglDeleteContext(_ctx: usize) -> i32 { 0 }
        Native fn wglMakeCurrent(_dc: usize, _ctx: usize) -> i32 { 0 }
        Native fn wglGetCurrentContext() -> usize { 0 }
        Native fn wglGetCurrentDC() -> usize { 0 }
        Native fn wglGetProcAddress(_name: *const u8) -> usize { 0 }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_caps_and_failing_gl() {
        unsafe {
            assert_eq!(
                (
                    GetDeviceCaps(0, 8),
                    GetDeviceCaps(0, 10),
                    GetDeviceCaps(0, 88)
                ),
                (1920, 1080, 96)
            );
            assert_eq!(GetDeviceCaps(0, 12) * GetDeviceCaps(0, 14), 32);
            assert_eq!(GetDeviceCaps(0, 9999), 0);
            assert_eq!(
                (
                    ChoosePixelFormat(0, std::ptr::null()),
                    SetPixelFormat(0, 1, std::ptr::null()),
                    SwapBuffers(0)
                ),
                (1, 1, 1)
            );
            assert_ne!(CreateCompatibleDC(0), CreateCompatibleDC(0));
            assert_eq!(opengl32::wglCreateContext(1), 0);
            assert_eq!(crate::api_ms_win_core_errorhandling::GetLastError(), 2000);
            assert_eq!(opengl32::wglMakeCurrent(1, 1), 0);
            assert!(crate::lookup("opengl32.dll", "wglGetProcAddress").is_some());
        }
    }
}
