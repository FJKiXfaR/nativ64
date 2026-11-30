//! `mfreadwrite`: the source reader factory.
//!
//! `MFCreateSourceReaderFromMediaSource` is the only entry the title binds. A source reader is
//! built on a media source and a decoder layer, neither of which this host has (see `mfplat`: the
//! source resolver resolves nothing, so no media source ever exists here). The call validates its
//! required arguments like the Windows function and answers `E_NOTIMPL` for a real source, which
//! is the documented "the feature is not implemented" result rather than a fabricated reader.

use crate::com::E_NOTIMPL;
use crate::com::E_POINTER;

crate::win32! {
    module "mfreadwrite";

    // HRESULT MFCreateSourceReaderFromMediaSource(IMFMediaSource *pMediaSource,
    //     IMFAttributes *pAttributes, IMFSourceReader **ppSourceReader)
    Native fn MFCreateSourceReaderFromMediaSource(
        source: usize,
        attributes: usize,
        out: *mut *mut std::ffi::c_void
    ) -> i32 {
        if out.is_null() {
            return E_POINTER;
        }
        unsafe { *out = std::ptr::null_mut() };
        let _ = attributes;
        if source == 0 {
            return E_POINTER;
        }
        E_NOTIMPL
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::com::E_POINTER;

    #[test]
    fn the_source_reader_factory_validates_and_refuses() {
        let mut out = std::ptr::dangling_mut::<std::ffi::c_void>();
        unsafe {
            assert_eq!(
                MFCreateSourceReaderFromMediaSource(0, 0, std::ptr::null_mut()),
                E_POINTER
            );
            assert_eq!(
                MFCreateSourceReaderFromMediaSource(0, 0, &mut out),
                E_POINTER
            );
            assert!(out.is_null(), "the out pointer is cleared");
            // a source the host cannot decode still fails cleanly
            out = std::ptr::dangling_mut::<std::ffi::c_void>();
            assert_eq!(
                MFCreateSourceReaderFromMediaSource(0x1000, 0, &mut out),
                E_NOTIMPL
            );
            assert!(out.is_null());
        }
    }
}
