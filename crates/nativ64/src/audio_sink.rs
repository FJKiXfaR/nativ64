//! Host audio output for the WASAPI-shaped client in `mmdevapi.rs`.
//!
//! Three small parts, each testable without a sound server:
//! - [`WaveFormat`]: the WAVEFORMATEX(EXTENSIBLE) a title passes to `Initialize` /
//!   `IsFormatSupported`, checked and mapped to a PulseAudio sample spec;
//! - [`Ring`]: the endpoint buffer (frames written by the title and not yet played), which
//!   gives `GetCurrentPadding`, the free space `GetBuffer` may hand out and what the mixing
//!   thread consumes each period;
//! - [`Sink`]: the PulseAudio "simple" client, loaded at run time (`libpulse-simple.so.0`,
//!   served by PulseAudio or by `pipewire-pulse`). If the library or the server is missing the
//!   sink is a null one and the caller paces itself with the clock: the title still runs.

use std::ffi::{c_char, c_int, c_void, CString};

/// Sample formats the host mix accepts (PulseAudio enum values).
const PA_SAMPLE_S16LE: c_int = 3;
const PA_SAMPLE_FLOAT32LE: c_int = 5;
const PA_SAMPLE_S32LE: c_int = 7;
const PA_SAMPLE_S24LE: c_int = 9;

/// A validated stream format.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WaveFormat {
    pub rate: u32,
    pub channels: u16,
    pub bits: u16,
    pub float: bool,
    /// Bytes per frame (`nBlockAlign`).
    pub block: u32,
}

const KSDATAFORMAT_SUBTYPE_PCM: u32 = 1;
const KSDATAFORMAT_SUBTYPE_FLOAT: u32 = 3;

impl WaveFormat {
    /// Parses a WAVEFORMATEX or WAVEFORMATEXTENSIBLE and accepts what the host can play: PCM 16,
    /// 24 (packed) or 32 bits and float32, 1 to 8 channels, 8 kHz to 192 kHz.
    ///
    /// # Safety
    /// `p` points at a WAVEFORMATEX, followed by `cbSize` bytes of extension.
    pub unsafe fn parse(p: *const u8) -> Option<WaveFormat> {
        let tag = p.cast::<u16>().read_unaligned();
        let channels = p.add(2).cast::<u16>().read_unaligned();
        let rate = p.add(4).cast::<u32>().read_unaligned();
        let bits = p.add(14).cast::<u16>().read_unaligned();
        let cb = p.add(16).cast::<u16>().read_unaligned();
        let sub = match tag {
            1 => KSDATAFORMAT_SUBTYPE_PCM,
            3 => KSDATAFORMAT_SUBTYPE_FLOAT,
            0xFFFE if cb >= 22 => p.add(24).cast::<u32>().read_unaligned(),
            _ => return None,
        };
        let float = match sub {
            KSDATAFORMAT_SUBTYPE_PCM => false,
            KSDATAFORMAT_SUBTYPE_FLOAT => true,
            _ => return None,
        };
        // The container size must match the bit depth for the formats mapped below.
        let ok_bits = if float {
            bits == 32
        } else {
            matches!(bits, 16 | 24 | 32)
        };
        if !ok_bits || channels == 0 || channels > 8 || !(8000..=192_000).contains(&rate) {
            return None;
        }
        let block = channels as u32 * (bits as u32 / 8);
        Some(WaveFormat {
            rate,
            channels,
            bits,
            float,
            block,
        })
    }

    /// The PulseAudio sample format.
    pub fn pa_format(&self) -> c_int {
        match (self.float, self.bits) {
            (true, _) => PA_SAMPLE_FLOAT32LE,
            (false, 16) => PA_SAMPLE_S16LE,
            (false, 24) => PA_SAMPLE_S24LE,
            _ => PA_SAMPLE_S32LE,
        }
    }

    /// The largest absolute sample of `data`, in 0..=1 (float32 and PCM16; 0 for other formats).
    pub fn peak(&self, data: &[u8]) -> f32 {
        match (self.float, self.bits) {
            (true, _) => data
                .as_chunks::<4>()
                .0
                .iter()
                .map(|s| f32::from_le_bytes(*s).abs())
                .fold(0.0, f32::max),
            (false, 16) => {
                data.as_chunks::<2>()
                    .0
                    .iter()
                    .map(|s| (i16::from_le_bytes(*s) as i32).unsigned_abs())
                    .max()
                    .unwrap_or(0) as f32
                    / 32768.0
            }
            _ => 0.0,
        }
    }

    /// Scales every sample of `data` (whole frames) by `gain[channel]`; formats other than
    /// float32 and PCM16 are left untouched.
    pub fn apply_gain(&self, data: &mut [u8], gain: &[f32; 8]) {
        let ch = self.channels as usize;
        if gain[..ch].iter().all(|g| *g == 1.0) {
            return;
        }
        match (self.float, self.bits) {
            (true, _) => {
                for (i, s) in data.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                    *s = (f32::from_le_bytes(*s) * gain[i % ch]).to_le_bytes();
                }
            }
            (false, 16) => {
                for (i, s) in data.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                    let v = i16::from_le_bytes(*s) as f32 * gain[i % ch];
                    *s = (v as i16).to_le_bytes();
                }
            }
            _ => {}
        }
    }
}

/// The endpoint buffer: a byte ring holding whole frames.
pub struct Ring {
    buf: Vec<u8>,
    block: usize,
    cap: usize,
    read: usize,
    queued: usize,
}

impl Ring {
    pub fn new(frames: u32, block: u32) -> Ring {
        let (block, cap) = (block.max(1) as usize, frames.max(1) as usize);
        Ring {
            buf: vec![0; block * cap],
            block,
            cap,
            read: 0,
            queued: 0,
        }
    }
    /// Capacity in frames (`GetBufferSize`).
    pub fn capacity(&self) -> u32 {
        self.cap as u32
    }
    /// Frames written and not yet played (`GetCurrentPadding`).
    pub fn padding(&self) -> u32 {
        self.queued as u32
    }
    /// Frames a `GetBuffer` may ask for.
    pub fn free(&self) -> u32 {
        (self.cap - self.queued) as u32
    }
    /// Appends `frames` frames: `data` when given (whole frames), silence otherwise.
    /// Returns false (nothing written) if they do not fit.
    pub fn push(&mut self, frames: u32, data: Option<&[u8]>) -> bool {
        let n = frames as usize;
        if n > self.cap - self.queued {
            return false;
        }
        let mut at = (self.read + self.queued) % self.cap;
        for f in 0..n {
            let dst = &mut self.buf[at * self.block..(at + 1) * self.block];
            match data {
                Some(d) => dst.copy_from_slice(&d[f * self.block..(f + 1) * self.block]),
                None => dst.fill(0),
            }
            at = (at + 1) % self.cap;
        }
        self.queued += n;
        true
    }
    /// Moves up to `frames` frames into `out` (replacing its content, padded with silence to
    /// exactly `frames`); returns how many were real.
    pub fn pop(&mut self, frames: u32, out: &mut Vec<u8>) -> u32 {
        let n = (frames as usize).min(self.queued);
        out.clear();
        out.resize(frames as usize * self.block, 0);
        for f in 0..n {
            let src = &self.buf[self.read * self.block..(self.read + 1) * self.block];
            out[f * self.block..(f + 1) * self.block].copy_from_slice(src);
            self.read = (self.read + 1) % self.cap;
        }
        self.queued -= n;
        n as u32
    }
    /// Drops everything queued (`IAudioClient::Reset`).
    pub fn clear(&mut self) {
        self.read = 0;
        self.queued = 0;
    }
}

#[repr(C)]
struct SampleSpec {
    format: c_int,
    rate: u32,
    channels: u8,
}

#[repr(C)]
struct BufferAttr {
    maxlength: u32,
    tlength: u32,
    prebuf: u32,
    minreq: u32,
    fragsize: u32,
}

type NewFn = unsafe extern "C" fn(
    *const c_char,
    *const c_char,
    c_int,
    *const c_char,
    *const c_char,
    *const SampleSpec,
    *const c_void,
    *const BufferAttr,
    *mut c_int,
) -> *mut c_void;
type WriteFn = unsafe extern "C" fn(*mut c_void, *const c_void, usize, *mut c_int) -> c_int;
type LatencyFn = unsafe extern "C" fn(*mut c_void, *mut c_int) -> u64;
type FreeFn = unsafe extern "C" fn(*mut c_void);
type FlushFn = unsafe extern "C" fn(*mut c_void, *mut c_int) -> c_int;

struct Lib {
    new: NewFn,
    write: WriteFn,
    latency: LatencyFn,
    flush: FlushFn,
    free: FreeFn,
}

fn lib() -> Option<&'static Lib> {
    static LIB: std::sync::OnceLock<Option<Lib>> = std::sync::OnceLock::new();
    LIB.get_or_init(|| unsafe {
        let h = libc::dlopen(c"libpulse-simple.so.0".as_ptr(), libc::RTLD_NOW);
        if h.is_null() {
            return None;
        }
        let sym = |n: &std::ffi::CStr| {
            let p = libc::dlsym(h, n.as_ptr());
            (!p.is_null()).then_some(p)
        };
        Some(Lib {
            new: std::mem::transmute::<*mut c_void, NewFn>(sym(c"pa_simple_new")?),
            write: std::mem::transmute::<*mut c_void, WriteFn>(sym(c"pa_simple_write")?),
            latency: std::mem::transmute::<*mut c_void, LatencyFn>(sym(c"pa_simple_get_latency")?),
            flush: std::mem::transmute::<*mut c_void, FlushFn>(sym(c"pa_simple_flush")?),
            free: std::mem::transmute::<*mut c_void, FreeFn>(sym(c"pa_simple_free")?),
        })
    })
    .as_ref()
}

/// A playback stream on the host sound server, or nothing (`handle` NULL) when there is none.
pub struct Sink {
    handle: *mut c_void,
    rate: u32,
}

// SAFETY: a pa_simple handle is used by one thread at a time (the mixing thread owns it).
unsafe impl Send for Sink {}

impl Sink {
    /// A stream for `fmt` with about `target_ms` of server-side buffering. Falls back to a
    /// silent sink (`is_live` false) if the library or the server is unavailable, or when the
    /// environment sets `NATIV64_AUDIO=null`.
    pub fn open(fmt: &WaveFormat, target_ms: u32) -> Sink {
        let null = Sink {
            handle: std::ptr::null_mut(),
            rate: fmt.rate,
        };
        if cfg!(test) || std::env::var("NATIV64_AUDIO").is_ok_and(|v| v == "null") {
            return null;
        }
        let Some(l) = lib() else { return null };
        let spec = SampleSpec {
            format: fmt.pa_format(),
            rate: fmt.rate,
            channels: fmt.channels as u8,
        };
        let bytes = |ms: u32| (fmt.rate as u64 * ms as u64 / 1000) as u32 * fmt.block;
        let attr = BufferAttr {
            maxlength: u32::MAX,
            tlength: bytes(target_ms),
            prebuf: bytes(target_ms / 2),
            minreq: bytes(10),
            fragsize: u32::MAX,
        };
        let app = CString::new("nativ64").unwrap_or_default();
        let name = CString::new("playback").unwrap_or_default();
        let mut err: c_int = 0;
        // SAFETY: valid NUL-terminated strings and structs for the call; direction 1 = playback.
        let handle = unsafe {
            (l.new)(
                std::ptr::null(),
                app.as_ptr(),
                1,
                std::ptr::null(),
                name.as_ptr(),
                &spec,
                std::ptr::null(),
                &attr,
                &mut err,
            )
        };
        if handle.is_null() && std::env::var_os("NATIV64_AUDIO_LOG").is_some() {
            eprintln!("nativ64: audio: cannot open the sound server (error {err}), silent");
        }
        Sink {
            handle,
            rate: fmt.rate,
        }
    }

    pub fn is_live(&self) -> bool {
        !self.handle.is_null()
    }

    /// Plays `data`; blocks until the server has room, which paces the caller.
    pub fn write(&mut self, data: &[u8]) -> bool {
        let Some(l) = lib().filter(|_| self.is_live()) else {
            return false;
        };
        let mut err = 0;
        // SAFETY: handle from pa_simple_new, data valid for its length.
        unsafe { (l.write)(self.handle, data.as_ptr().cast(), data.len(), &mut err) >= 0 }
    }

    /// Frames the server holds between the last write and the speakers.
    pub fn latency_frames(&mut self) -> u64 {
        let Some(l) = lib().filter(|_| self.is_live()) else {
            return 0;
        };
        let mut err = 0;
        // SAFETY: as above; returns microseconds, (pa_usec_t)-1 on error.
        let us = unsafe { (l.latency)(self.handle, &mut err) };
        if us == u64::MAX {
            0
        } else {
            us * self.rate as u64 / 1_000_000
        }
    }

    pub fn flush(&mut self) {
        if let Some(l) = lib().filter(|_| self.is_live()) {
            let mut err = 0;
            // SAFETY: as above.
            unsafe { (l.flush)(self.handle, &mut err) };
        }
    }
}

impl Drop for Sink {
    fn drop(&mut self) {
        if let Some(l) = lib().filter(|_| self.is_live()) {
            // SAFETY: freed once.
            unsafe { (l.free)(self.handle) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fmt_bytes(tag: u16, ch: u16, rate: u32, bits: u16) -> Vec<u8> {
        let mut b = vec![0u8; 18];
        b[0..2].copy_from_slice(&tag.to_le_bytes());
        b[2..4].copy_from_slice(&ch.to_le_bytes());
        b[4..8].copy_from_slice(&rate.to_le_bytes());
        b[12..14].copy_from_slice(&(ch * bits / 8).to_le_bytes());
        b[14..16].copy_from_slice(&bits.to_le_bytes());
        b
    }

    #[test]
    fn formats_are_negotiated() {
        unsafe {
            let f = WaveFormat::parse(fmt_bytes(3, 2, 48_000, 32).as_ptr()).unwrap();
            assert_eq!((f.channels, f.block, f.float), (2, 8, true));
            assert_eq!(f.pa_format(), PA_SAMPLE_FLOAT32LE);
            let f = WaveFormat::parse(fmt_bytes(1, 6, 44_100, 16).as_ptr()).unwrap();
            assert_eq!((f.channels, f.block), (6, 12));
            assert_eq!(f.pa_format(), PA_SAMPLE_S16LE);
            let f = WaveFormat::parse(fmt_bytes(1, 2, 48_000, 24).as_ptr()).unwrap();
            assert_eq!((f.block, f.pa_format()), (6, PA_SAMPLE_S24LE));
            assert!(WaveFormat::parse(fmt_bytes(1, 2, 48_000, 8).as_ptr()).is_none());
            assert!(WaveFormat::parse(fmt_bytes(2, 2, 48_000, 4).as_ptr()).is_none()); // ADPCM
            assert!(WaveFormat::parse(fmt_bytes(1, 0, 48_000, 16).as_ptr()).is_none());
            assert!(WaveFormat::parse(fmt_bytes(1, 9, 48_000, 16).as_ptr()).is_none());
            assert!(WaveFormat::parse(fmt_bytes(1, 2, 1000, 16).as_ptr()).is_none());
            // extensible float, 5.1
            let mut e = fmt_bytes(0xFFFE, 6, 48_000, 32);
            e[16..18].copy_from_slice(&22u16.to_le_bytes());
            e.resize(40, 0);
            e[24..28].copy_from_slice(&3u32.to_le_bytes());
            let f = WaveFormat::parse(e.as_ptr()).unwrap();
            assert_eq!((f.channels, f.block, f.float), (6, 24, true));
            e[24..28].copy_from_slice(&7u32.to_le_bytes()); // unknown sub-format
            assert!(WaveFormat::parse(e.as_ptr()).is_none());
        }
    }

    #[test]
    fn ring_padding_and_wrap() {
        let mut r = Ring::new(8, 4);
        assert_eq!((r.capacity(), r.padding(), r.free()), (8, 0, 8));
        let a: Vec<u8> = (0..24).collect();
        assert!(r.push(6, Some(&a)));
        assert_eq!((r.padding(), r.free()), (6, 2));
        assert!(!r.push(3, None)); // does not fit, nothing written
        assert_eq!(r.padding(), 6);
        let mut out = Vec::new();
        assert_eq!(r.pop(4, &mut out), 4);
        assert_eq!(out, &a[..16]);
        assert_eq!((r.padding(), r.free()), (2, 6));
        // wraps around the end
        let b: Vec<u8> = (100..124).collect();
        assert!(r.push(6, Some(&b)));
        assert_eq!(r.padding(), 8);
        assert_eq!(r.pop(2, &mut out), 2);
        assert_eq!(out, &a[16..24]);
        assert_eq!(r.pop(8, &mut out), 6); // underrun: padded with silence
        assert_eq!(&out[..24], &b[..]);
        assert!(out[24..].iter().all(|x| *x == 0) && out.len() == 32);
        assert_eq!(r.padding(), 0);
        assert!(r.push(8, None)); // silent flag
        r.clear();
        assert_eq!((r.padding(), r.free()), (0, 8));
    }

    #[test]
    fn gain_scales_float_and_pcm16() {
        let f = WaveFormat {
            rate: 48_000,
            channels: 2,
            bits: 32,
            float: true,
            block: 8,
        };
        let mut d = Vec::new();
        for v in [1.0f32, 1.0, 0.5, 0.5] {
            d.extend_from_slice(&v.to_le_bytes());
        }
        let mut g = [1.0f32; 8];
        g[0] = 0.5;
        g[1] = 0.0;
        f.apply_gain(&mut d, &g);
        let v: Vec<f32> = d
            .chunks(4)
            .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect();
        assert_eq!(v, [0.5, 0.0, 0.25, 0.0]);
        let p = WaveFormat {
            bits: 16,
            float: false,
            block: 4,
            ..f
        };
        let mut d = Vec::new();
        for v in [1000i16, -1000] {
            d.extend_from_slice(&v.to_le_bytes());
        }
        p.apply_gain(&mut d, &[0.5; 8]);
        assert_eq!(i16::from_le_bytes([d[0], d[1]]), 500);
        assert_eq!(i16::from_le_bytes([d[2], d[3]]), -500);
        assert_eq!(p.peak(&d), 500.0 / 32768.0);
    }

    #[test]
    fn missing_server_gives_a_silent_sink() {
        let f = WaveFormat {
            rate: 48_000,
            channels: 2,
            bits: 32,
            float: true,
            block: 8,
        };
        let mut s = Sink::open(&f, 40);
        assert!(!s.is_live()); // tests never touch the host server
        assert!(!s.write(&[0; 64]));
        assert_eq!(s.latency_frames(), 0);
    }
}
