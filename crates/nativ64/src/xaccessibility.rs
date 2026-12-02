//! `XAccessibility`: closed caption properties, high contrast mode and the speech services the
//! title asks for through `QueryApiImpl`.
//!
//! The api and interface are 3e241977-6237-41e9-8559-102c2d9983f1 /
//! d722b373-8c4d-4692-9e51-d6ad9b37aa7d (the console GDK table's `XAccessibility`; the shipped
//! client library and the title both ask for it, and our runs logged the pair as refused). The
//! console layout puts at slot 3 `XClosedCaptionGetProperties`, 4 `XClosedCaptionSetEnabled`,
//! 5 `XHighContrastGetMode`, then the speech-to-text / speech-synthesizer calls at slots 6-21.
//!
//! On a PC there is no Windows high contrast theme to read, so the mode is `Off`; closed
//! captions start disabled and their properties are the console defaults (opaque black
//! background, opaque white text, transparent window, default edge/style, scale 1.0) — the same
//! values the GDK documents and XCL answers. There is no speech host either, so a synthesized
//! stream is a valid WAVE file of no samples: the title plays silence and goes on, as in the
//! reference (`refs/VIctory-NVIDIA-zxoxz`, `victory-hle/modules/speech.rs`).

use std::ffi::{c_char, c_void};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::com::{Guid, E_INVALIDARG};
use crate::xasync::E_NOT_SUFFICIENT_BUFFER;
use crate::xgameruntime::{new_object, slot_trap, table, Table, S_OK};

/// The accessibility API and its interface.
pub const PROVIDER: Guid = Guid::new(
    0x3e24_1977,
    0x6237,
    0x41e9,
    [0x85, 0x59, 0x10, 0x2c, 0x2d, 0x99, 0x83, 0xf1],
);
pub const IID: Guid = Guid::new(
    0xd722_b373,
    0x8c4d,
    0x4692,
    [0x9e, 0x51, 0xd6, 0xad, 0x9b, 0x37, 0xaa, 0x7d],
);
static IIDS: [Guid; 1] = [IID];

/// `XColor` (`XGameRuntimeTypes.h`): a union of `{A, R, G, B}` bytes and a `uint32_t`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct XColor {
    pub a: u8,
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

/// `XClosedCaptionProperties` (`XAccessibility.h`, 28 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct XClosedCaptionProperties {
    pub background_color: XColor,
    pub font_color: XColor,
    pub window_color: XColor,
    /// `XClosedCaptionFontEdgeAttribute` (0 = Default).
    pub font_edge_attribute: u32,
    /// `XClosedCaptionFontStyle` (0 = Default).
    pub font_style: u32,
    pub font_scale: f32,
    /// C++ `bool` (0/1).
    pub enabled: u8,
    pub _pad: [u8; 3],
}

const _: () = assert!(std::mem::size_of::<XColor>() == 4);
const _: () = assert!(std::mem::size_of::<XClosedCaptionProperties>() == 28);

/// Settings a title asked for with `XClosedCaptionSetEnabled` (the console keeps them for the
/// process; there is no host caption renderer to tell).
static ENABLED: AtomicBool = AtomicBool::new(false);

/// The properties a title without host captions gets: black background, white text, no window,
/// default edge and style, scale 1.
pub fn default_properties(enabled: bool) -> XClosedCaptionProperties {
    XClosedCaptionProperties {
        background_color: XColor {
            a: 0xff,
            r: 0,
            g: 0,
            b: 0,
        },
        font_color: XColor {
            a: 0xff,
            r: 0xff,
            g: 0xff,
            b: 0xff,
        },
        window_color: XColor {
            a: 0,
            r: 0,
            g: 0,
            b: 0,
        },
        font_edge_attribute: 0,
        font_style: 0,
        font_scale: 1.0,
        enabled: u8::from(enabled),
        _pad: [0; 3],
    }
}

/// `XClosedCaptionGetProperties(out)`: the console defaults with the enabled flag the title set.
///
/// # Safety
/// `out` is NULL or valid for one `XClosedCaptionProperties`.
unsafe extern "win64" fn get_properties(
    _this: *mut c_void,
    out: *mut XClosedCaptionProperties,
) -> i32 {
    if out.is_null() {
        return E_INVALIDARG;
    }
    let props = default_properties(ENABLED.load(Ordering::Acquire));
    // SAFETY: as above.
    unsafe { std::ptr::write(out, props) };
    S_OK
}

/// `XClosedCaptionSetEnabled(enabled)`: records the request (any non-zero byte is enabled) and
/// succeeds; captions are drawn by the title, which reads them back from slot 3.
///
/// # Safety
/// Unused.
unsafe extern "win64" fn set_enabled(_this: *mut c_void, enabled: u8) -> i32 {
    ENABLED.store(enabled != 0, Ordering::Release);
    S_OK
}

/// `XHighContrastGetMode(out)`: the host has no Xbox high contrast theme, so `Off`.
///
/// # Safety
/// `out` is NULL or valid for one u32.
unsafe extern "win64" fn high_contrast(_this: *mut c_void, out: *mut u32) -> i32 {
    if out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: as above.
    unsafe { *out = XHIGH_CONTRAST_MODE_OFF };
    S_OK
}

/// `XHighContrastMode` values (`XAccessibility.h`).
pub const XHIGH_CONTRAST_MODE_OFF: u32 = 0;
pub const XHIGH_CONTRAST_MODE_DARK: u32 = 1;
pub const XHIGH_CONTRAST_MODE_LIGHT: u32 = 2;

/// A WAVE file of 16 kHz mono 16-bit PCM with no samples: RIFF size 36, a 16-byte format
/// chunk (PCM, 1 channel, 16,000 Hz, 32,000 bytes/s, block 2, 16 bits), an empty data chunk.
const SILENCE: [u8; 44] =
    *b"RIFF\x24\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x80\x3e\0\0\0\x7d\0\0\x02\0\x10\0data\0\0\0\0";

/// Synthesizers and streams hold nothing, so their handles are fixed addresses and closing
/// them is free.
static SYNTHESIZER: u8 = 0;
static STREAM: u8 = 0;

/// `XSpeechSynthesizerEnumerateInstalledVoices(context, callback)`: no voice is installed, so
/// the callback never runs.
///
/// # Safety
/// Unused.
unsafe extern "win64" fn enumerate_voices(
    _: *mut c_void,
    _context: *mut c_void,
    _callback: *const c_void,
) -> i32 {
    S_OK
}

/// `XSpeechSynthesizerCreate(out)`.
///
/// # Safety
/// `out` is NULL or valid for one handle.
unsafe extern "win64" fn create(_: *mut c_void, out: *mut *const u8) -> i32 {
    if out.is_null() {
        return E_INVALIDARG;
    }
    out.write(&raw const SYNTHESIZER);
    S_OK
}

/// `XSpeechSynthesizerClose(synthesizer)` and `XSpeechStreamClose(stream)`.
///
/// # Safety
/// Unused.
unsafe extern "win64" fn close(_: *mut c_void, _handle: *const u8) -> i32 {
    S_OK
}

/// `XSpeechSynthesizerSetDefaultVoice(synthesizer)`.
///
/// # Safety
/// Unused.
unsafe extern "win64" fn set_default_voice(_: *mut c_void, _handle: *const u8) -> i32 {
    S_OK
}

/// `XSpeechSynthesizerSetCustomVoice(synthesizer, voice)`.
///
/// # Safety
/// `voice` is unused.
unsafe extern "win64" fn set_custom_voice(
    _: *mut c_void,
    _handle: *const u8,
    _voice: *const c_char,
) -> i32 {
    S_OK
}

/// `XSpeechSynthesizerCreateStreamFromText(synthesizer, text, out)`: the stream is silence.
///
/// # Safety
/// `words` is NULL or NUL-terminated; `out` is NULL or valid for one handle.
unsafe extern "win64" fn create_stream(
    _: *mut c_void,
    _handle: *const u8,
    words: *const c_char,
    out: *mut *const u8,
) -> i32 {
    if out.is_null() {
        return E_INVALIDARG;
    }
    let text = if words.is_null() {
        String::new()
    } else {
        std::ffi::CStr::from_ptr(words)
            .to_string_lossy()
            .into_owned()
    };
    eprintln!("nativ64: speech (silent): {text:?}");
    out.write(&raw const STREAM);
    S_OK
}

/// `XSpeechStreamGetWaveFormatSize(stream, out)`: bytes of the WAVE file.
///
/// # Safety
/// `out` is NULL or valid for one usize.
unsafe extern "win64" fn stream_size(_: *mut c_void, _handle: *const u8, out: *mut usize) -> i32 {
    if out.is_null() {
        return E_INVALIDARG;
    }
    out.write(SILENCE.len());
    S_OK
}

/// `XSpeechStreamReadStream(stream, size, buffer, used)`: the silent WAVE file.
///
/// # Safety
/// `buffer` is NULL or valid for `size` bytes; `used` is NULL or valid for one usize.
unsafe extern "win64" fn stream_data(
    _: *mut c_void,
    _handle: *const u8,
    size: usize,
    buffer: *mut u8,
    used: *mut usize,
) -> i32 {
    if buffer.is_null() || size < SILENCE.len() {
        return E_NOT_SUFFICIENT_BUFFER;
    }
    buffer.copy_from_nonoverlapping(SILENCE.as_ptr(), SILENCE.len());
    if !used.is_null() {
        used.write(SILENCE.len());
    }
    S_OK
}

/// A speech service call the host cannot serve: logged once per slot, answered `E_NOTIMPL`.
extern "win64" fn unknown<const SLOT: usize>() -> i32 {
    slot_trap::<{ crate::xgameruntime::AREA_USER }, SLOT>()
}

/// Slots 0-2 are `IUnknown`, 3-5 the caption and high contrast calls, 6-21 the speech services.
const SLOTS: usize = 22;
static VTBL: Table<SLOTS> = table!(SLOTS;
    get_properties,            // 3
    set_enabled,               // 4
    high_contrast,             // 5
    unknown::<6>,     // speech-to-text position hint
    unknown::<7>,     // speech-to-text send
    enumerate_voices,   // 8 installed voices
    create,             // 9 synthesizer create
    close,              // 10 synthesizer close
    set_default_voice,  // 11 default voice
    set_custom_voice,   // 12 custom voice
    create_stream,      // 13 stream from text
    close,              // 14 stream close
    stream_size,        // 15 stream size
    stream_data,        // 16 stream data
    unknown::<17>,    // begin hypothesis
    unknown::<18>,    // update hypothesis
    unknown::<19>,    // finalize hypothesis
    unknown::<20>,    // cancel hypothesis
    create_stream,      // 21 stream from SSML
);

/// The accessibility object for `QueryApiImpl`.
pub fn query(api: &Guid, iid: &Guid) -> Option<*mut c_void> {
    (*api == PROVIDER && *iid == IID).then(|| new_object(&VTBL, &IIDS))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::com::release;
    use crate::xgameruntime::method;
    use std::mem::MaybeUninit;

    #[test]
    fn the_properties_abi_matches_the_console_layout() {
        assert_eq!(std::mem::size_of::<XClosedCaptionProperties>(), 28);
        assert_eq!(std::mem::align_of::<XClosedCaptionProperties>(), 4);
        assert_eq!(
            std::mem::offset_of!(XClosedCaptionProperties, background_color),
            0
        );
        assert_eq!(
            std::mem::offset_of!(XClosedCaptionProperties, window_color),
            8
        );
        assert_eq!(
            std::mem::offset_of!(XClosedCaptionProperties, font_scale),
            0x14
        );
        assert_eq!(
            std::mem::offset_of!(XClosedCaptionProperties, enabled),
            0x18
        );
        let p = default_properties(false);
        // the exact ARGB bytes the title reads (A first, then R, G, B)
        let bg = [
            p.background_color.a,
            p.background_color.r,
            p.background_color.g,
            p.background_color.b,
        ];
        assert_eq!(bg, [0xff, 0, 0, 0]);
        let fg = [
            p.font_color.a,
            p.font_color.r,
            p.font_color.g,
            p.font_color.b,
        ];
        assert_eq!(fg, [0xff, 0xff, 0xff, 0xff]);
        assert_eq!(
            p.window_color,
            XColor {
                a: 0,
                r: 0,
                g: 0,
                b: 0
            }
        );
        assert_eq!((p.font_edge_attribute, p.font_style), (0, 0));
        assert_eq!(p.font_scale, 1.0);
        assert_eq!(p.enabled, 0);
    }

    #[test]
    fn captions_follow_the_enabled_flag_and_high_contrast_is_off() {
        unsafe {
            let obj = query(&PROVIDER, &IID).expect("the accessibility object");
            assert!(
                query(&PROVIDER, &PROVIDER).is_none(),
                "the interface GUID is required"
            );
            let get: unsafe extern "win64" fn(*mut c_void, *mut XClosedCaptionProperties) -> i32 =
                method(obj, 3);
            let set: unsafe extern "win64" fn(*mut c_void, u8) -> i32 = method(obj, 4);
            let mode: unsafe extern "win64" fn(*mut c_void, *mut u32) -> i32 = method(obj, 5);

            assert_eq!(set(obj, 0), S_OK);
            let mut props = MaybeUninit::<XClosedCaptionProperties>::zeroed();
            assert_eq!(get(obj, props.as_mut_ptr()), S_OK);
            // SAFETY: written by the call above.
            let props = props.assume_init();
            assert_eq!(props.enabled, 0);

            assert_eq!(set(obj, 42), S_OK);
            let mut after = MaybeUninit::<XClosedCaptionProperties>::zeroed();
            assert_eq!(get(obj, after.as_mut_ptr()), S_OK);
            // SAFETY: as above.
            let after = after.assume_init();
            assert_eq!(after.enabled, 1);
            assert_eq!(&after._pad, &[0, 0, 0]);
            assert_eq!(after.font_color, default_properties(true).font_color);

            let mut m = u32::MAX;
            assert_eq!(mode(obj, &mut m), S_OK);
            assert_eq!(m, XHIGH_CONTRAST_MODE_OFF);
            assert_eq!(get(obj, std::ptr::null_mut()), E_INVALIDARG);
            assert_eq!(mode(obj, std::ptr::null_mut()), E_INVALIDARG);
            // there is no voice, so a stream is an empty WAVE file of silence
            let mut synth: *const u8 = std::ptr::null();
            assert_eq!(create(obj, &mut synth), S_OK);
            assert!(!synth.is_null());
            let mut stream: *const u8 = std::ptr::null();
            assert_eq!(
                create_stream(obj, synth, c"Hello".as_ptr(), &mut stream),
                S_OK
            );
            assert!(!stream.is_null());
            let mut size = 0usize;
            assert_eq!(stream_size(obj, stream, &mut size), S_OK);
            assert_eq!(size, super::SILENCE.len());
            let mut wav = vec![0u8; size];
            let mut used = 0usize;
            assert_eq!(
                stream_data(obj, stream, size, wav.as_mut_ptr(), &mut used),
                S_OK
            );
            assert_eq!(used, 44);
            assert_eq!(&wav[..4], b"RIFF");
            assert_eq!(&wav[36..40], b"data");
            assert_eq!(u32::from_le_bytes(wav[24..28].try_into().unwrap()), 16_000);
            assert_eq!(release::<Table<SLOTS>, ()>(obj.cast()), 0);
            assert_eq!(set(obj, 0), S_OK); // reset for other tests
        }
    }
}
