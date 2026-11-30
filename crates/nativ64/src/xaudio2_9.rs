//! `xaudio2_9`: the XAudio2 engine factory.
//!
//! `Bink2Scarlett.dll` imports one entry of this DLL, ordinal #1, which is `XAudio2Create` (the
//! published ordinal for XAudio2 2.9). The engine needs an audio endpoint and a mixer this host
//! has not wired yet (the title's other audio paths use the GDK audio libraries), so the call
//! validates its arguments and answers `E_NOTIMPL`: Bink treats a failed audio initialisation as
//! "play without sound" instead of trapping. The ordinal is kept in `ORDINALS` so the loader
//! resolves the import by number.

use crate::com::E_NOTIMPL;
use crate::com::E_POINTER;

/// Ordinals of `xaudio2_9.dll`: `(ordinal, name)`.
pub static ORDINALS: &[(u16, &str)] = &[(1, "XAudio2Create")];

crate::win32! {
    module "xaudio2_9";

    // HRESULT XAudio2Create(IXAudio2 **ppXAudio2, UINT32 Flags, XAUDIO2_PROCESSOR XAudio2Processor)
    Native fn XAudio2Create(
        out: *mut *mut std::ffi::c_void,
        flags: u32,
        processor: u32
    ) -> i32 {
        if out.is_null() {
            return E_POINTER;
        }
        unsafe { *out = std::ptr::null_mut() };
        let _ = (flags, processor);
        E_NOTIMPL
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_engine_factory_validates_and_refuses() {
        assert_eq!(
            unsafe { XAudio2Create(std::ptr::null_mut(), 0, 0) },
            E_POINTER
        );
        let mut out = std::ptr::dangling_mut::<std::ffi::c_void>();
        unsafe {
            assert_eq!(XAudio2Create(&mut out, 0x8, 0), E_NOTIMPL);
            assert!(out.is_null(), "no engine is handed out");
        }
        assert_eq!(ORDINALS, &[(1, "XAudio2Create")]);
    }
}
