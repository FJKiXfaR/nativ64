//! `xaudio2_9`: a working XAudio2 engine, so audio that goes through XAudio2 is heard.
//!
//! `Bink2Scarlett.dll` imports `XAudio2Create` (ordinal 1). It creates the engine, a mastering
//! voice (`CreateMasteringVoice`, flags 0, default channels and rate), then one source voice per
//! audio track (`CreateSourceVoice` with a PCM `WAVEFORMATEX`, `XAUDIO2_VOICE_NOPITCH`), starts
//! it, and feeds it `XAUDIO2_BUFFER`s while it polls `GetState` for the queue depth and played
//! samples. The call sites are in the binary: `XAudio2Create(&engine, 0x400, 1)`, the engine
//! vtable `+0x38` (CreateMasteringVoice, 7 arguments), `+0x28` (CreateSourceVoice), and on the
//! source voice `+0x98` Start, `+0xa0` Stop, `+0xa8` SubmitSourceBuffer, `+0xc8` GetState,
//! `+0x90` DestroyVoice — the published XAudio2 2.9 interface order (checked against the Windows
//! SDK `xaudio2.h`).
//!
//! The engine mixes all started source voices on its audio thread and writes 16-bit PCM to the
//! host's audio server (PulseAudio through `libpulse-simple`, looked up with `dlopen`), so the
//! title is heard; when no server or library is there the mixer still runs and drops the samples
//! (the title keeps working, silently). Source formats: 16-bit PCM, mono or stereo, any rate
//! (linear resampling to the mastering voice's rate); other formats are refused with
//! `XAUDIO2_E_INVALID_CALL` instead of being misplayed. `IXAudio2VoiceCallback` notifications
//! (`OnBufferStart/End/LoopEnd/StreamEnd`) and `IXAudio2EngineCallback` processing passes are
//! called on the audio thread, as the interface documents.
//!
//! Not implemented: effects, submix voices, output matrices/filters, `XAUDIO2_VOICE_USEFILTER`
//! behaviour, XWMA buffers (`E_NOTIMPL`), and the extension interface beyond reporting it.

use crate::com::{
    ComObject, Guid, IUnknownVtbl, E_INVALIDARG, E_NOTIMPL, E_POINTER, HRESULT, S_OK,
};
use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

/// The XAudio2 2.9 error for a call the engine cannot honour.
pub const XAUDIO2_E_INVALID_CALL: HRESULT = 0x8896_0001u32 as i32;

const IID_IXAUDIO2: Guid = Guid::new(
    0x2B02E3CF,
    0x2E0B,
    0x4EC3,
    [0xBE, 0x45, 0x1B, 0x2A, 0x3F, 0xE7, 0x21, 0x0D],
);
const IID_IXAUDIO2_EXTENSION: Guid = Guid::new(
    0x84AC29BB,
    0xD619,
    0x44D2,
    [0xB1, 0x97, 0xE4, 0xAC, 0xF7, 0xDF, 0x3E, 0xD6],
);
const IID_IXAUDIO2_OLD: Guid = Guid::new(
    0x60D8DAC8,
    0x5AA1,
    0x4E8E,
    [0xB5, 0x97, 0x2F, 0x5E, 0x28, 0x83, 0xD4, 0x84],
);

static ENGINE_IIDS: [Guid; 3] = [IID_IXAUDIO2, IID_IXAUDIO2_EXTENSION, IID_IXAUDIO2_OLD];

const XAUDIO2_DEFAULT_CHANNELS: u32 = 0;
const XAUDIO2_DEFAULT_SAMPLERATE: u32 = 0;
const XAUDIO2_VOICE_NOPITCH: u32 = 0x0002;
const XAUDIO2_LOOP_INFINITE: u32 = 255;

/// `WAVEFORMATEX`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Wfx {
    pub w_format_tag: u16,
    pub n_channels: u16,
    pub n_samples_per_sec: u32,
    pub n_avg_bytes_per_sec: u32,
    pub n_block_align: u16,
    pub w_bits_per_sample: u16,
    pub cb_size: u16,
}

/// `XAUDIO2_BUFFER`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct AudioBuffer {
    pub flags: u32,
    pub audio_bytes: u32,
    pub audio_data: *const u8,
    pub play_begin: u32,
    pub play_length: u32,
    pub loop_begin: u32,
    pub loop_length: u32,
    pub loop_count: u32,
    pub context: *mut c_void,
}

/// `XAUDIO2_VOICE_STATE`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct VoiceState {
    pub current_buffer_context: *mut c_void,
    pub buffers_queued: u32,
    pub samples_played: u64,
}

/// `XAUDIO2_VOICE_DETAILS`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct VoiceDetails {
    pub creation_flags: u32,
    pub input_channels: u32,
    pub input_sample_rate: u32,
}

/// `XAUDIO2_VOICE_SENDS`, only ever seen as NULL in this title.
#[repr(C)]
pub struct VoiceSends {
    pub output_count: u32,
    pub sends: *const c_void,
}

/// `XAUDIO2_EFFECT_CHAIN`, only ever NULL here.
#[repr(C)]
pub struct EffectChain {
    pub effect_count: u32,
    pub effect_descriptors: *const c_void,
}

/// One submitted buffer, played at `cursor` source frames from `play_begin`.
struct Pending {
    data: Vec<u8>,
    flags: u32,
    play_begin: u32,
    play_length: u32,
    loop_begin: u32,
    loop_length: u32,
    loop_count: u32,
    context: *mut c_void,
    /// Next source frame to mix (in units of source frames, may be fractional).
    cursor: f64,
    loops_done: u32,
    started: bool,
}

/// The state of one source voice shared with the mixer.
struct VoiceShared {
    format: Wfx,
    channels: u16,
    sample_rate: AtomicU32,
    bits: u16,
    /// The context of the buffer being played (for GetState).
    current_context: Mutex<Option<*mut c_void>>,
    queue: Mutex<VecDeque<Pending>>,
    started: AtomicBool,
    destroyed: AtomicBool,
    ratio_bits: AtomicU32,
    volume_bits: AtomicU32,
    samples_played: AtomicU64,
    /// `IXAudio2VoiceCallback*` (guest vtable) or NULL.
    callback: *mut c_void,
    engine: Arc<EngineShared>,
}

// SAFETY: the queue and atomics are shared with the mixer thread; the callback pointer is only
// called on that thread and stays alive for the voice's lifetime (the guest owns it).
unsafe impl Send for VoiceShared {}
unsafe impl Sync for VoiceShared {}

impl VoiceShared {
    fn ratio(&self) -> f32 {
        f32::from_bits(self.ratio_bits.load(Ordering::Relaxed))
    }

    fn volume(&self) -> f32 {
        f32::from_bits(self.volume_bits.load(Ordering::Relaxed))
    }

    fn callback(&self, slot: usize, arg: *mut c_void) {
        let cb = self.callback;
        if cb.is_null() {
            return;
        }
        // SAFETY: the guest handed this callback vtable for the voice's lifetime; the slots are
        // the published IXAudio2VoiceCallback order (0 Start, 1 PassEnd, 2 StreamEnd,
        // 3 BufferStart, 4 BufferEnd, 5 LoopEnd, 6 VoiceError).
        unsafe {
            let vt = *(cb as *const *const usize);
            if vt.is_null() {
                return;
            }
            match slot {
                0 | 3 | 4 | 5 => {
                    let f: extern "win64" fn(*mut c_void, *mut c_void) =
                        std::mem::transmute(*vt.add(slot));
                    f(cb, arg);
                }
                2 => {
                    let f: extern "win64" fn(*mut c_void) = std::mem::transmute(*vt.add(slot));
                    f(cb);
                }
                _ => {}
            }
        }
    }

    /// A copy of the piece of `data` between `start` and `end` (source frames), for validation.
    fn check_pcm(&self) -> bool {
        self.bits == 16 && matches!(self.w_format_tag(), 1 | 0xFFFE)
    }

    fn w_format_tag(&self) -> u16 {
        self.format.w_format_tag
    }
}

/// What the mixer needs from the engine.
struct EngineShared {
    channels: Mutex<u32>,
    rate: Mutex<u32>,
    voices: Mutex<Vec<Weak<VoiceShared>>>,
    engine_callbacks: Mutex<Vec<*mut c_void>>,
    stop: AtomicBool,
    thread_running: AtomicBool,
    handle: Mutex<Option<std::thread::JoinHandle<()>>>,
}

// SAFETY: the callback pointers are guest objects kept alive by the guest (engine lifetime).
unsafe impl Send for EngineShared {}
unsafe impl Sync for EngineShared {}

impl EngineShared {
    fn engine_callback(&self, slot: usize) {
        let callbacks: Vec<*mut c_void> = self
            .engine_callbacks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        for cb in callbacks {
            // SAFETY: the guest registered this IXAudio2EngineCallback and keeps it alive.
            unsafe {
                let vt = *(cb as *const *const usize);
                if vt.is_null() {
                    continue;
                }
                match slot {
                    0 => {
                        let f: extern "win64" fn(*mut c_void, u32) = std::mem::transmute(*vt);
                        f(cb, 0);
                    }
                    1 => {
                        let f: extern "win64" fn(*mut c_void) = std::mem::transmute(*vt.add(1));
                        f(cb);
                    }
                    2 => {
                        let f: extern "win64" fn(*mut c_void, HRESULT) =
                            std::mem::transmute(*vt.add(2));
                        f(cb, S_OK);
                    }
                    _ => {}
                }
            }
        }
    }
}

/// The mixer thread's view of the output device.
struct Output {
    stream: *mut c_void,
    write: unsafe extern "C" fn(*mut c_void, *const c_void, usize, *mut i32) -> i32,
    free: unsafe extern "C" fn(*mut c_void),
    lib: *mut c_void,
}

unsafe impl Send for Output {}

impl Output {
    /// Opens `libpulse-simple` playback; None makes the mixer run silently.
    fn open(rate: u32, channels: u32) -> Option<Output> {
        if std::env::var_os("NATIV64_AUDIO_NULL").is_some() {
            return None;
        }
        unsafe {
            let lib = libc::dlopen(c"libpulse-simple.so.0".as_ptr(), libc::RTLD_NOW);
            if lib.is_null() {
                return None;
            }
            let new = libc::dlsym(lib, c"pa_simple_new".as_ptr());
            let write = libc::dlsym(lib, c"pa_simple_write".as_ptr());
            let free = libc::dlsym(lib, c"pa_simple_free".as_ptr());
            if new.is_null() || write.is_null() || free.is_null() {
                libc::dlclose(lib);
                return None;
            }
            let new: unsafe extern "C" fn(
                *const libc::c_char,
                *const libc::c_char,
                i32,
                *const libc::c_char,
                *const libc::c_char,
                *const PaSampleSpec,
                *const c_void,
                *const c_void,
                *mut i32,
            ) -> *mut c_void = std::mem::transmute(new);
            let spec = PaSampleSpec {
                format: 3, // PA_SAMPLE_S16LE
                rate,
                channels: channels.min(32) as u8,
            };
            let mut error = 0i32;
            let name = c"nativ64";
            let stream_name = c"game audio";
            let stream = new(
                std::ptr::null(),
                name.as_ptr(),
                1, // PA_STREAM_PLAYBACK
                std::ptr::null(),
                stream_name.as_ptr(),
                &spec,
                std::ptr::null(),
                std::ptr::null(),
                &mut error,
            );
            if stream.is_null() {
                libc::dlclose(lib);
                return None;
            }
            eprintln!("nativ64: audio output {rate} Hz, {channels} channels (PulseAudio)");
            Some(Output {
                stream,
                write: std::mem::transmute::<
                    *mut libc::c_void,
                    unsafe extern "C" fn(*mut c_void, *const c_void, usize, *mut i32) -> i32,
                >(write),
                free: std::mem::transmute::<*mut libc::c_void, unsafe extern "C" fn(*mut c_void)>(
                    free,
                ),
                lib,
            })
        }
    }

    fn write(&mut self, samples: &[i16]) {
        let mut error = 0i32;
        // SAFETY: the stream is live and `samples` outlives the call.
        unsafe {
            let _ = (self.write)(
                self.stream,
                samples.as_ptr().cast(),
                std::mem::size_of_val(samples),
                &mut error,
            );
        }
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        // SAFETY: the stream and library handles are live.
        unsafe {
            (self.free)(self.stream);
            libc::dlclose(self.lib);
        }
    }
}

#[repr(C)]
struct PaSampleSpec {
    format: i32,
    rate: u32,
    channels: u8,
}

/// The engine object's payload.
struct EngineData {
    shared: Arc<EngineShared>,
}

impl Drop for EngineData {
    fn drop(&mut self) {
        // Bink may release the engine without calling StopEngine: stop and join the mixer.
        self.shared.stop.store(true, Ordering::Release);
        if let Some(handle) = self
            .shared
            .handle
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            let _ = handle.join();
        }
    }
}

/// The voice object's payload.
struct VoiceData {
    shared: Arc<VoiceShared>,
}

type EngineObj = ComObject<EngineVtbl, EngineData>;

// ---------------------------------------------------------------------------------------------
// Voice base interface (IXAudio2Voice), 19 slots in published order, then the source/mastering
// extras.

/// `IXAudio2Voice` methods (the interface has no `IUnknown` in XAudio2 2.9: its vtable starts
/// at `GetVoiceDetails`, so `DestroyVoice` is vtable slot 18).
#[repr(C)]
struct VoiceBaseVtbl {
    get_voice_details: unsafe extern "win64" fn(*mut c_void, *mut VoiceDetails),
    set_output_voices: unsafe extern "win64" fn(*mut c_void, *const VoiceSends) -> HRESULT,
    set_effect_chain: unsafe extern "win64" fn(*mut c_void, *const EffectChain) -> HRESULT,
    enable_effect: unsafe extern "win64" fn(*mut c_void, u32, u32) -> HRESULT,
    disable_effect: unsafe extern "win64" fn(*mut c_void, u32, u32) -> HRESULT,
    get_effect_state: unsafe extern "win64" fn(*mut c_void, u32, *mut i32),
    set_effect_parameters:
        unsafe extern "win64" fn(*mut c_void, u32, *const c_void, u32) -> HRESULT,
    get_effect_parameters: unsafe extern "win64" fn(*mut c_void, u32, *mut c_void, u32) -> HRESULT,
    set_filter_parameters: unsafe extern "win64" fn(*mut c_void, *const c_void, u32) -> HRESULT,
    get_filter_parameters: unsafe extern "win64" fn(*mut c_void, *mut c_void),
    set_output_filter_parameters:
        unsafe extern "win64" fn(*mut c_void, *const c_void, *const c_void, u32) -> HRESULT,
    get_output_filter_parameters: unsafe extern "win64" fn(*mut c_void, *const c_void, *mut c_void),
    set_volume: unsafe extern "win64" fn(*mut c_void, f32, u32) -> HRESULT,
    get_volume: unsafe extern "win64" fn(*mut c_void, *mut f32),
    set_channel_volumes: unsafe extern "win64" fn(*mut c_void, u32, *const f32, u32) -> HRESULT,
    get_channel_volumes: unsafe extern "win64" fn(*mut c_void, u32, *mut f32),
    set_output_matrix:
        unsafe extern "win64" fn(*mut c_void, *const c_void, u32, u32, *const f32, u32) -> HRESULT,
    get_output_matrix: unsafe extern "win64" fn(*mut c_void, *const c_void, u32, u32, *mut f32),
    destroy_voice: unsafe extern "win64" fn(*mut c_void),
}

#[repr(C)]
struct SourceVtbl {
    base: VoiceBaseVtbl,
    start: unsafe extern "win64" fn(*mut c_void, u32, u32) -> HRESULT,
    stop: unsafe extern "win64" fn(*mut c_void, u32, u32) -> HRESULT,
    submit_source_buffer:
        unsafe extern "win64" fn(*mut c_void, *const AudioBuffer, *const c_void) -> HRESULT,
    flush_source_buffers: unsafe extern "win64" fn(*mut c_void) -> HRESULT,
    discontinuity: unsafe extern "win64" fn(*mut c_void) -> HRESULT,
    exit_loop: unsafe extern "win64" fn(*mut c_void, u32) -> HRESULT,
    get_state: unsafe extern "win64" fn(*mut c_void, *mut VoiceState, u32),
    set_frequency_ratio: unsafe extern "win64" fn(*mut c_void, f32, u32) -> HRESULT,
    get_frequency_ratio: unsafe extern "win64" fn(*mut c_void, *mut f32),
    set_source_sample_rate: unsafe extern "win64" fn(*mut c_void, u32) -> HRESULT,
}

#[repr(C)]
struct MasteringVtbl {
    base: VoiceBaseVtbl,
    get_channel_mask: unsafe extern "win64" fn(*mut c_void, *mut u32) -> HRESULT,
}

/// A voice object: vtable pointer first (what the title sees), then our state. The voice
/// interfaces are not COM interfaces, so there is no reference count; `DestroyVoice` frees it.
#[repr(C)]
struct VoiceObj {
    vtbl: *const c_void,
    data: VoiceData,
}

impl VoiceObj {
    fn create(vtbl: *const c_void, data: VoiceData) -> *mut VoiceObj {
        Box::into_raw(Box::new(VoiceObj { vtbl, data }))
    }
}

/// The payload of a voice object: the vtable pointer is first, the payload follows.
fn voice_shared(this: *mut c_void) -> &'static VoiceShared {
    // SAFETY: `this` is a live voice object created by this module; the payload outlives calls.
    unsafe {
        &(*((this as *mut u8).add(std::mem::size_of::<*const c_void>()) as *mut VoiceData)).shared
    }
}

fn voice_drop(this: *mut c_void) {
    // SAFETY: created by `VoiceObj::create`; `DestroyVoice` is the single owner's release.
    drop(unsafe { Box::from_raw(this as *mut VoiceObj) });
}

unsafe extern "win64" fn get_voice_details(this: *mut c_void, out: *mut VoiceDetails) {
    if out.is_null() {
        return;
    }
    let shared = voice_shared(this);
    unsafe {
        *out = VoiceDetails {
            creation_flags: 0,
            input_channels: shared.channels as u32,
            input_sample_rate: shared.sample_rate.load(Ordering::Relaxed),
        };
    }
}

unsafe extern "win64" fn set_output_voices(
    _this: *mut c_void,
    _sends: *const VoiceSends,
) -> HRESULT {
    S_OK
}

unsafe extern "win64" fn set_effect_chain(
    _this: *mut c_void,
    chain: *const EffectChain,
) -> HRESULT {
    if chain.is_null() {
        S_OK
    } else {
        E_NOTIMPL
    }
}

unsafe extern "win64" fn enable_effect(_this: *mut c_void, _index: u32, _op: u32) -> HRESULT {
    E_INVALIDARG
}

unsafe extern "win64" fn disable_effect(_this: *mut c_void, _index: u32, _op: u32) -> HRESULT {
    E_INVALIDARG
}

unsafe extern "win64" fn get_effect_state(_this: *mut c_void, _index: u32, out: *mut i32) {
    if !out.is_null() {
        unsafe { *out = 0 };
    }
}

unsafe extern "win64" fn set_effect_parameters(
    _this: *mut c_void,
    _index: u32,
    _params: *const c_void,
    _size: u32,
) -> HRESULT {
    E_INVALIDARG
}

unsafe extern "win64" fn get_effect_parameters(
    _this: *mut c_void,
    _index: u32,
    _params: *mut c_void,
    _size: u32,
) -> HRESULT {
    E_INVALIDARG
}

unsafe extern "win64" fn set_filter_parameters(
    _this: *mut c_void,
    _params: *const c_void,
    _op: u32,
) -> HRESULT {
    E_NOTIMPL
}

unsafe extern "win64" fn get_filter_parameters(_this: *mut c_void, _params: *mut c_void) {}

unsafe extern "win64" fn set_output_filter_parameters(
    _this: *mut c_void,
    _destination: *const c_void,
    _params: *const c_void,
    _op: u32,
) -> HRESULT {
    E_NOTIMPL
}

unsafe extern "win64" fn get_output_filter_parameters(
    _this: *mut c_void,
    _destination: *const c_void,
    _params: *mut c_void,
) {
}

unsafe extern "win64" fn set_volume(this: *mut c_void, volume: f32, _op: u32) -> HRESULT {
    voice_shared(this)
        .volume_bits
        .store(volume.to_bits(), Ordering::Relaxed);
    S_OK
}

unsafe extern "win64" fn get_volume(this: *mut c_void, out: *mut f32) {
    if !out.is_null() {
        unsafe { *out = voice_shared(this).volume() };
    }
}

unsafe extern "win64" fn set_channel_volumes(
    _this: *mut c_void,
    _channels: u32,
    _volumes: *const f32,
    _op: u32,
) -> HRESULT {
    E_NOTIMPL
}

unsafe extern "win64" fn get_channel_volumes(_this: *mut c_void, _channels: u32, out: *mut f32) {
    if !out.is_null() {
        for i in 0.._channels as usize {
            unsafe { *out.add(i) = 1.0 };
        }
    }
}

unsafe extern "win64" fn set_output_matrix(
    _this: *mut c_void,
    _destination: *const c_void,
    _src: u32,
    _dst: u32,
    _matrix: *const f32,
    _op: u32,
) -> HRESULT {
    E_NOTIMPL
}

unsafe extern "win64" fn get_output_matrix(
    _this: *mut c_void,
    _destination: *const c_void,
    _src: u32,
    _dst: u32,
    out: *mut f32,
) {
    if !out.is_null() {
        for i in 0..(_src * _dst) as usize {
            unsafe { *out.add(i) = 0.0 };
        }
    }
}

unsafe extern "win64" fn destroy_voice(this: *mut c_void) {
    let shared = voice_shared(this);
    shared.destroyed.store(true, Ordering::Release);
    shared.started.store(false, Ordering::Release);
    shared
        .engine
        .voices
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|w| {
            w.upgrade()
                .is_some_and(|v| !v.destroyed.load(Ordering::Relaxed))
        });
    // The guest has owned this voice since creation; DestroyVoice frees it.
    voice_drop(this);
}

// Source voice extras.

unsafe extern "win64" fn source_start(this: *mut c_void, _flags: u32, _op: u32) -> HRESULT {
    let shared = voice_shared(this);
    shared.started.store(true, Ordering::Release);
    let engine = &shared.engine;
    start_engine_thread(engine);
    S_OK
}

unsafe extern "win64" fn source_stop(this: *mut c_void, _flags: u32, _op: u32) -> HRESULT {
    voice_shared(this).started.store(false, Ordering::Release);
    S_OK
}

unsafe extern "win64" fn submit_source_buffer(
    this: *mut c_void,
    buffer: *const AudioBuffer,
    _wma: *const c_void,
) -> HRESULT {
    if buffer.is_null() {
        return E_POINTER;
    }
    let shared = voice_shared(this);
    if !shared.check_pcm() {
        return XAUDIO2_E_INVALID_CALL;
    }
    let buffer = unsafe { *buffer };
    if buffer.audio_data.is_null() || buffer.audio_bytes == 0 {
        return E_INVALIDARG;
    }
    let bytes = buffer.audio_bytes as usize;
    // SAFETY: the guest passes a buffer of `AudioBytes` readable bytes (its contract).
    let data = unsafe { std::slice::from_raw_parts(buffer.audio_data, bytes) }.to_vec();
    let frame = (shared.channels as u32 * 2).max(1) as usize;
    let total_frames = (bytes / frame) as u32;
    let play_begin = buffer.play_begin.min(total_frames);
    let play_length = if buffer.play_length == 0 {
        total_frames - play_begin
    } else {
        buffer.play_length.min(total_frames - play_begin)
    };
    let pending = Pending {
        data,
        flags: buffer.flags,
        play_begin,
        play_length,
        loop_begin: buffer.loop_begin.min(play_length),
        loop_length: buffer
            .loop_length
            .min(play_length.saturating_sub(buffer.loop_begin)),
        loop_count: buffer.loop_count,
        context: buffer.context,
        cursor: 0.0,
        loops_done: 0,
        started: false,
    };
    shared
        .queue
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push_back(pending);
    start_engine_thread(&shared.engine);
    S_OK
}

unsafe extern "win64" fn flush_source_buffers(this: *mut c_void) -> HRESULT {
    voice_shared(this)
        .queue
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    S_OK
}

unsafe extern "win64" fn discontinuity(_this: *mut c_void) -> HRESULT {
    S_OK
}

unsafe extern "win64" fn exit_loop(this: *mut c_void, _op: u32) -> HRESULT {
    let shared = voice_shared(this);
    let mut queue = shared.queue.lock().unwrap_or_else(|e| e.into_inner());
    for pending in queue.iter_mut() {
        pending.loop_count = 0;
    }
    S_OK
}

unsafe extern "win64" fn get_state(this: *mut c_void, out: *mut VoiceState, _flags: u32) {
    if out.is_null() {
        return;
    }
    let shared = voice_shared(this);
    let queue = shared.queue.lock().unwrap_or_else(|e| e.into_inner());
    let current = *shared
        .current_context
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    unsafe {
        *out = VoiceState {
            current_buffer_context: current.unwrap_or(std::ptr::null_mut()),
            buffers_queued: queue.len() as u32 + u32::from(current.is_some()),
            samples_played: shared.samples_played.load(Ordering::Relaxed),
        };
    }
}

unsafe extern "win64" fn set_frequency_ratio(this: *mut c_void, ratio: f32, _op: u32) -> HRESULT {
    if !(0.0..=16.0).contains(&ratio) {
        return E_INVALIDARG;
    }
    let shared = voice_shared(this);
    if shared.format.w_format_tag != 0
    /* no NOPITCH check, ignored */
    {
        // XAUDIO2_VOICE_NOPITCH voices still accept the call; keep it simple and store it.
    }
    shared.ratio_bits.store(ratio.to_bits(), Ordering::Relaxed);
    S_OK
}

unsafe extern "win64" fn get_frequency_ratio(this: *mut c_void, out: *mut f32) {
    if !out.is_null() {
        unsafe { *out = voice_shared(this).ratio() };
    }
}

unsafe extern "win64" fn set_source_sample_rate(this: *mut c_void, rate: u32) -> HRESULT {
    if rate == 0 {
        return E_INVALIDARG;
    }
    voice_shared(this)
        .sample_rate
        .store(rate, Ordering::Relaxed);
    S_OK
}

// Mastering voice extras.

unsafe extern "win64" fn get_channel_mask(_this: *mut c_void, out: *mut u32) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    unsafe { *out = 0 };
    S_OK
}

static SOURCE_VTBL: SourceVtbl = SourceVtbl {
    base: VoiceBaseVtbl {
        get_voice_details,
        set_output_voices,
        set_effect_chain,
        enable_effect,
        disable_effect,
        get_effect_state,
        set_effect_parameters,
        get_effect_parameters,
        set_filter_parameters,
        get_filter_parameters,
        set_output_filter_parameters,
        get_output_filter_parameters,
        set_volume,
        get_volume,
        set_channel_volumes,
        get_channel_volumes,
        set_output_matrix,
        get_output_matrix,
        destroy_voice,
    },
    start: source_start,
    stop: source_stop,
    submit_source_buffer,
    flush_source_buffers,
    discontinuity,
    exit_loop,
    get_state,
    set_frequency_ratio,
    get_frequency_ratio,
    set_source_sample_rate,
};

static MASTERING_VTBL: MasteringVtbl = MasteringVtbl {
    base: VoiceBaseVtbl {
        get_voice_details,
        set_output_voices,
        set_effect_chain,
        enable_effect,
        disable_effect,
        get_effect_state,
        set_effect_parameters,
        get_effect_parameters,
        set_filter_parameters,
        get_filter_parameters,
        set_output_filter_parameters,
        get_output_filter_parameters,
        set_volume,
        get_volume,
        set_channel_volumes,
        get_channel_volumes,
        set_output_matrix,
        get_output_matrix,
        destroy_voice,
    },
    get_channel_mask,
};

// ---------------------------------------------------------------------------------------------
// Engine interface.

#[repr(C)]
struct EngineVtbl {
    unknown: IUnknownVtbl<EngineVtbl, EngineData>,
    register_for_callbacks: unsafe extern "win64" fn(*mut EngineObj, *mut c_void) -> HRESULT,
    unregister_for_callbacks: unsafe extern "win64" fn(*mut EngineObj, *mut c_void),
    create_source_voice: unsafe extern "win64" fn(
        *mut EngineObj,
        *mut *mut c_void,
        *const Wfx,
        u32,
        f32,
        *mut c_void,
        *const VoiceSends,
        *const EffectChain,
    ) -> HRESULT,
    create_submix_voice: unsafe extern "win64" fn(
        *mut EngineObj,
        *mut *mut c_void,
        u32,
        u32,
        u32,
        u32,
        *const VoiceSends,
        *const EffectChain,
    ) -> HRESULT,
    create_mastering_voice: unsafe extern "win64" fn(
        *mut EngineObj,
        *mut *mut c_void,
        u32,
        u32,
        u32,
        *const u16,
        *const EffectChain,
        i32,
    ) -> HRESULT,
    start_engine: unsafe extern "win64" fn(*mut EngineObj) -> HRESULT,
    stop_engine: unsafe extern "win64" fn(*mut EngineObj),
    commit_changes: unsafe extern "win64" fn(*mut EngineObj, u32) -> HRESULT,
    get_performance_data: unsafe extern "win64" fn(*mut EngineObj, *mut c_void),
    set_debug_configuration: unsafe extern "win64" fn(*mut EngineObj, *const c_void, *mut c_void),
}

unsafe extern "win64" fn register_for_callbacks(
    this: *mut EngineObj,
    callback: *mut c_void,
) -> HRESULT {
    if callback.is_null() {
        return E_INVALIDARG;
    }
    unsafe { &(*this).data }
        .shared
        .engine_callbacks
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(callback);
    S_OK
}

unsafe extern "win64" fn unregister_for_callbacks(this: *mut EngineObj, callback: *mut c_void) {
    unsafe { &(*this).data }
        .shared
        .engine_callbacks
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|&c| c != callback);
}

fn pcm_ok(format: &Wfx) -> bool {
    if format.n_channels == 0 || format.n_samples_per_sec == 0 {
        return false;
    }
    match format.w_format_tag {
        1 => format.w_bits_per_sample == 16,
        0xFFFE => {
            // WAVEFORMATEXTENSIBLE: the sub-format is the first 16 bytes after the base struct.
            format.w_bits_per_sample == 16 && format.cb_size >= 22
        }
        _ => false,
    }
}

unsafe extern "win64" fn create_source_voice(
    this: *mut EngineObj,
    out: *mut *mut c_void,
    format: *const Wfx,
    flags: u32,
    max_ratio: f32,
    callback: *mut c_void,
    _sends: *const VoiceSends,
    _effects: *const EffectChain,
) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    unsafe { *out = std::ptr::null_mut() };
    if format.is_null() {
        return E_POINTER;
    }
    let format = unsafe { *format };
    if !pcm_ok(&format) {
        return XAUDIO2_E_INVALID_CALL;
    }
    if max_ratio < 1.0 || max_ratio.is_nan() {
        return E_INVALIDARG;
    }
    let engine = unsafe { &(*this).data.shared };
    let shared = Arc::new(VoiceShared {
        format,
        channels: format.n_channels,
        sample_rate: AtomicU32::new(format.n_samples_per_sec),
        bits: format.w_bits_per_sample,
        current_context: Mutex::new(None),
        queue: Mutex::new(VecDeque::new()),
        started: AtomicBool::new(false),
        destroyed: AtomicBool::new(false),
        ratio_bits: AtomicU32::new(1.0f32.to_bits()),
        volume_bits: AtomicU32::new(1.0f32.to_bits()),
        samples_played: AtomicU64::new(0),
        callback,
        engine: engine.clone(),
    });
    engine
        .voices
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(Arc::downgrade(&shared));
    let _ = flags & XAUDIO2_VOICE_NOPITCH;
    let object = VoiceObj::create(
        &SOURCE_VTBL as *const _ as *const c_void,
        VoiceData { shared },
    );
    unsafe { *out = object.cast() };
    S_OK
}

unsafe extern "win64" fn create_submix_voice(
    _this: *mut EngineObj,
    out: *mut *mut c_void,
    _channels: u32,
    _rate: u32,
    _flags: u32,
    _stage: u32,
    _sends: *const VoiceSends,
    _effects: *const EffectChain,
) -> HRESULT {
    if !out.is_null() {
        unsafe { *out = std::ptr::null_mut() };
    }
    E_NOTIMPL
}

unsafe extern "win64" fn create_mastering_voice(
    this: *mut EngineObj,
    out: *mut *mut c_void,
    channels: u32,
    rate: u32,
    _flags: u32,
    _device_id: *const u16,
    _effects: *const EffectChain,
    _category: i32,
) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    unsafe { *out = std::ptr::null_mut() };
    let engine = unsafe { &(*this).data.shared };
    let channels = if channels == XAUDIO2_DEFAULT_CHANNELS {
        2
    } else {
        channels
    };
    let rate = if rate == XAUDIO2_DEFAULT_SAMPLERATE {
        48_000
    } else {
        rate
    };
    if !(1..=8).contains(&channels) || !(8_000..=192_000).contains(&rate) {
        return E_INVALIDARG;
    }
    *engine.channels.lock().unwrap_or_else(|e| e.into_inner()) = channels;
    *engine.rate.lock().unwrap_or_else(|e| e.into_inner()) = rate;
    let format = Wfx {
        w_format_tag: 1,
        n_channels: channels as u16,
        n_samples_per_sec: rate,
        n_avg_bytes_per_sec: rate * channels * 2,
        n_block_align: (channels * 2) as u16,
        w_bits_per_sample: 16,
        cb_size: 0,
    };
    let shared = Arc::new(VoiceShared {
        format,
        channels: channels as u16,
        sample_rate: AtomicU32::new(rate),
        bits: 16,
        current_context: Mutex::new(None),
        queue: Mutex::new(VecDeque::new()),
        started: AtomicBool::new(false),
        destroyed: AtomicBool::new(false),
        ratio_bits: AtomicU32::new(1.0f32.to_bits()),
        volume_bits: AtomicU32::new(1.0f32.to_bits()),
        samples_played: AtomicU64::new(0),
        callback: std::ptr::null_mut(),
        engine: engine.clone(),
    });
    let object = VoiceObj::create(
        &MASTERING_VTBL as *const _ as *const c_void,
        VoiceData { shared },
    );
    start_engine_thread(engine);
    unsafe { *out = object.cast() };
    S_OK
}

unsafe extern "win64" fn start_engine(this: *mut EngineObj) -> HRESULT {
    start_engine_thread(&unsafe { (*this).data.shared.clone() });
    S_OK
}

fn start_engine_thread(engine: &Arc<EngineShared>) {
    let mut handle = engine.handle.lock().unwrap_or_else(|e| e.into_inner());
    if handle.is_some() {
        return;
    }
    let shared = engine.clone();
    match std::thread::Builder::new()
        .name("nativ64-audio".into())
        .spawn(move || mixer_thread(shared))
    {
        Ok(h) => *handle = Some(h),
        Err(_) => engine.thread_running.store(false, Ordering::Release),
    }
}

unsafe extern "win64" fn stop_engine(this: *mut EngineObj) {
    let engine = unsafe { (*this).data.shared.clone() };
    engine.stop.store(true, Ordering::Release);
    let handle = engine
        .handle
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
    if let Some(handle) = handle {
        let _ = handle.join();
    }
    engine.stop.store(false, Ordering::Release);
    engine.thread_running.store(false, Ordering::Release);
}

unsafe extern "win64" fn commit_changes(_this: *mut EngineObj, _op: u32) -> HRESULT {
    S_OK
}

unsafe extern "win64" fn get_performance_data(_this: *mut EngineObj, out: *mut c_void) {
    if !out.is_null() {
        // SAFETY: XAUDIO2_PERFORMANCE_DATA is a POD of 64 bytes (Windows SDK).
        unsafe { std::ptr::write_bytes(out.cast::<u8>(), 0, 64) };
    }
}

unsafe extern "win64" fn set_debug_configuration(
    _this: *mut EngineObj,
    _config: *const c_void,
    _reserved: *mut c_void,
) {
}

static ENGINE_VTBL: EngineVtbl = EngineVtbl {
    unknown: IUnknownVtbl::new(),
    register_for_callbacks,
    unregister_for_callbacks,
    create_source_voice,
    create_submix_voice,
    create_mastering_voice,
    start_engine,
    stop_engine,
    commit_changes,
    get_performance_data,
    set_debug_configuration,
};

// ---------------------------------------------------------------------------------------------
// The mixer.

fn mixer_thread(engine: Arc<EngineShared>) {
    let mut output: Option<Output> = None;
    loop {
        if engine.stop.load(Ordering::Acquire) {
            break;
        }
        let rate = *engine.rate.lock().unwrap_or_else(|e| e.into_inner());
        let channels = *engine.channels.lock().unwrap_or_else(|e| e.into_inner());
        if output.is_none() {
            output = Output::open(rate, channels);
            if output.is_none() && !std::env::var_os("NATIV64_AUDIO_NULL").is_some() {
                eprintln!(
                    "xaudio2: no host audio output; mixing silently (NATIV64_AUDIO_DEBUG for details)"
                );
            }
        }
        let frames = (rate / 100).max(1) as usize; // 10 ms
        let mut mix = vec![0i32; frames * channels as usize];
        engine.engine_callback(0);
        mix_voices(&engine, &mut mix, frames, channels, rate);
        engine.engine_callback(1);
        let mut pcm = vec![0i16; mix.len()];
        for (out, s) in pcm.iter_mut().zip(mix.iter()) {
            *out = (*s).clamp(i16::MIN as i32, i16::MAX as i32) as i16;
        }
        match output.as_mut() {
            Some(o) => o.write(&pcm),
            None => std::thread::sleep(std::time::Duration::from_millis(10)),
        }
    }
    drop(output);
    engine.thread_running.store(false, Ordering::Release);
}

fn mix_voices(engine: &EngineShared, mix: &mut [i32], frames: usize, channels: u32, rate: u32) {
    engine
        .voices
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|w| w.strong_count() > 0);
    let voices: Vec<Arc<VoiceShared>> = engine
        .voices
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .filter_map(|w| w.upgrade())
        .collect();
    for voice in voices {
        if !voice.started.load(Ordering::Acquire) || voice.destroyed.load(Ordering::Acquire) {
            continue;
        }
        let volume = voice.volume();
        let ratio =
            voice.ratio() as f64 * voice.sample_rate.load(Ordering::Relaxed) as f64 / rate as f64;
        let voice_channels = voice.channels as usize;
        let frame_bytes = (voice_channels * 2).max(2);
        // The buffer being played is taken off the queue for the block and put back at the end
        // (a buffer spanning blocks stays the front buffer).
        let mut current: Option<Pending> = voice
            .queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pop_front();
        let mut out_frame = 0;
        while out_frame < frames {
            let Some(mut buffer) = current.take() else {
                break;
            };
            if !buffer.started {
                buffer.started = true;
                *voice
                    .current_context
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = Some(buffer.context);
                voice.callback(3, buffer.context);
            }
            let mut finished = false;
            while out_frame < frames {
                let play_end = buffer.play_begin + buffer.play_length;
                let looping = buffer.loop_count > 0;
                let loop_end = if looping {
                    (buffer.loop_begin + buffer.loop_length.max(1)).min(play_end)
                } else {
                    play_end
                };
                let pos = buffer.play_begin as f64 + buffer.cursor;
                if pos >= loop_end as f64 {
                    let more = buffer.loop_count == XAUDIO2_LOOP_INFINITE
                        || buffer.loops_done < buffer.loop_count;
                    if looping && more {
                        buffer.loops_done += 1;
                        buffer.cursor = buffer.loop_begin as f64;
                        voice.callback(5, buffer.context);
                        continue;
                    }
                    if buffer.flags & 0x0040 != 0 {
                        // XAUDIO2_END_OF_STREAM: the last buffer of the voice.
                        voice.callback(2, std::ptr::null_mut());
                    }
                    voice
                        .samples_played
                        .fetch_add(buffer.play_length as u64, Ordering::Relaxed);
                    voice.callback(4, buffer.context);
                    *voice
                        .current_context
                        .lock()
                        .unwrap_or_else(|e| e.into_inner()) = None;
                    match voice
                        .queue
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .pop_front()
                    {
                        Some(next) => buffer = next,
                        None => {
                            finished = true;
                            break;
                        }
                    }
                    continue;
                }
                let idx = pos as usize;
                let frac = pos - idx as f64;
                let last = buffer.data.len().saturating_sub(frame_bytes) / frame_bytes;
                let base = idx.min(last);
                let next = (base + 1).min(last);
                for out_c in 0..channels as usize {
                    let src_c = out_c.min(voice_channels - 1);
                    let at = |frame: usize, ch: usize| -> f64 {
                        let o = frame * frame_bytes + ch * 2;
                        if o + 1 >= buffer.data.len() {
                            0.0
                        } else {
                            i16::from_le_bytes([buffer.data[o], buffer.data[o + 1]]) as f64
                        }
                    };
                    let sample = at(base, src_c) + (at(next, src_c) - at(base, src_c)) * frac;
                    mix[out_frame * channels as usize + out_c] += (sample * volume as f64) as i32;
                }
                buffer.cursor += ratio;
                out_frame += 1;
            }
            if finished {
                current = None;
                break;
            }
            current = Some(buffer);
        }
        if let Some(buffer) = current {
            let mut queue = voice.queue.lock().unwrap_or_else(|e| e.into_inner());
            queue.push_front(buffer);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// The export.

crate::win32! {
    module "xaudio2_9";

    // HRESULT XAudio2Create(IXAudio2 **ppXAudio2, UINT32 Flags, XAUDIO2_PROCESSOR XAudio2Processor)
    Native fn XAudio2Create(out: *mut *mut c_void, flags: u32, processor: u32) -> i32 {
        if out.is_null() {
            return E_POINTER;
        }
        unsafe { *out = std::ptr::null_mut() };
        let _ = (flags, processor);
        let engine = Arc::new(EngineShared {
            channels: Mutex::new(2),
            rate: Mutex::new(48_000),
            voices: Mutex::new(Vec::new()),
            engine_callbacks: Mutex::new(Vec::new()),
            stop: AtomicBool::new(false),
            thread_running: AtomicBool::new(false),
            handle: Mutex::new(None),
        });
        eprintln!("nativ64: XAudio2 engine created (flags {flags:#x})");
        let object = EngineObj::create(
            &ENGINE_VTBL,
            &ENGINE_IIDS,
            EngineData { shared: engine },
        );
        unsafe { *out = object.cast() };
        S_OK
    }
}

/// Ordinal 1 of `xaudio2_9.dll`.
pub static ORDINALS: &[(u16, &str)] = &[(1, "XAudio2Create")];

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;
    use std::time::{Duration, Instant};

    fn vtable(obj: *mut c_void) -> *const *const usize {
        // SAFETY: a COM object's first word is its vtable pointer.
        unsafe { *(obj as *const *const usize) as *const *const usize }
    }

    fn engine() -> *mut c_void {
        std::env::set_var("NATIV64_AUDIO_NULL", "1");
        let mut out = std::ptr::null_mut();
        assert_eq!(
            unsafe { XAudio2Create(&mut out, 0x400, 1) },
            S_OK,
            "XAudio2Create"
        );
        assert!(!out.is_null());
        out
    }

    fn mastering(engine: *mut c_void) -> *mut c_void {
        let f: unsafe extern "win64" fn(
            *mut c_void,
            *mut *mut c_void,
            u32,
            u32,
            u32,
            *const u16,
            *const EffectChain,
            i32,
        ) -> HRESULT = unsafe { std::mem::transmute(*vtable(engine).add(7)) };
        let mut out = std::ptr::null_mut();
        assert_eq!(
            unsafe {
                f(
                    engine,
                    &mut out,
                    0,
                    0,
                    0,
                    std::ptr::null(),
                    std::ptr::null(),
                    1,
                )
            },
            S_OK
        );
        assert!(!out.is_null(), "CreateMasteringVoice");
        out
    }

    fn source(
        engine: *mut c_void,
        format: &Wfx,
        callback: *mut c_void,
    ) -> Result<*mut c_void, HRESULT> {
        let f: unsafe extern "win64" fn(
            *mut c_void,
            *mut *mut c_void,
            *const Wfx,
            u32,
            f32,
            *mut c_void,
            *const VoiceSends,
            *const EffectChain,
        ) -> HRESULT = unsafe { std::mem::transmute(*vtable(engine).add(5)) };
        let mut out = std::ptr::null_mut();
        let hr = unsafe {
            f(
                engine,
                &mut out,
                format,
                XAUDIO2_VOICE_NOPITCH,
                1.0,
                callback,
                std::ptr::null(),
                std::ptr::null(),
            )
        };
        if hr < 0 {
            return Err(hr);
        }
        assert!(!out.is_null(), "CreateSourceVoice");
        Ok(out)
    }

    fn pcm_mono(rate: u32) -> Wfx {
        Wfx {
            w_format_tag: 1,
            n_channels: 1,
            n_samples_per_sec: rate,
            n_avg_bytes_per_sec: rate * 2,
            n_block_align: 2,
            w_bits_per_sample: 16,
            cb_size: 0,
        }
    }

    fn submit(voice: *mut c_void, data: &[i16], flags: u32) -> HRESULT {
        let f: unsafe extern "win64" fn(*mut c_void, *const AudioBuffer, *const c_void) -> HRESULT =
            unsafe { std::mem::transmute(*vtable(voice).add(21)) };
        let buffer = AudioBuffer {
            flags,
            audio_bytes: std::mem::size_of_val(data) as u32,
            audio_data: data.as_ptr().cast(),
            play_begin: 0,
            play_length: 0,
            loop_begin: 0,
            loop_length: 0,
            loop_count: 0,
            context: std::ptr::dangling_mut::<c_void>(),
        };
        unsafe { f(voice, &buffer, std::ptr::null()) }
    }

    fn start(voice: *mut c_void) {
        let f: unsafe extern "win64" fn(*mut c_void, u32, u32) -> HRESULT =
            unsafe { std::mem::transmute(*vtable(voice).add(19)) };
        assert_eq!(unsafe { f(voice, 0, 0) }, S_OK);
    }

    fn state(voice: *mut c_void) -> VoiceState {
        let f: unsafe extern "win64" fn(*mut c_void, *mut VoiceState, u32) =
            unsafe { std::mem::transmute(*vtable(voice).add(25)) };
        let mut s = VoiceState::default();
        unsafe { f(voice, &mut s, 0) };
        s
    }

    fn destroy(voice: *mut c_void) {
        let f: unsafe extern "win64" fn(*mut c_void) =
            unsafe { std::mem::transmute(*vtable(voice).add(18)) };
        unsafe { f(voice) };
    }

    fn release_engine(engine: *mut c_void) {
        let f: unsafe extern "win64" fn(*mut c_void) -> u32 =
            unsafe { std::mem::transmute(*vtable(engine).add(2)) };
        assert_eq!(unsafe { f(engine) }, 0);
    }

    #[test]
    fn the_engine_hands_out_an_ixaudio2() {
        let engine = engine();
        assert!(!vtable(engine).is_null());
        release_engine(engine);
    }

    #[test]
    fn a_source_voice_plays_the_submitted_buffers() {
        let engine = engine();
        let master = mastering(engine);
        let format = pcm_mono(48_000);
        let voice = source(engine, &format, std::ptr::null_mut()).expect("CreateSourceVoice");
        start(voice);
        let samples: Vec<i16> = (0..480).map(|i| (i * 64) as i16).collect();
        assert_eq!(submit(voice, &samples, 0), S_OK);
        assert!(state(voice).buffers_queued >= 1);
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let s = state(voice);
            if s.buffers_queued == 0 && s.samples_played >= 480 {
                break;
            }
            assert!(Instant::now() < deadline, "the voice never played: {s:?}");
            std::thread::sleep(Duration::from_millis(10));
        }
        destroy(voice);
        destroy(master);
        release_engine(engine);
    }

    /// A guest `IXAudio2VoiceCallback`, enough to see `OnBufferEnd`.
    struct Callback {
        ended: AtomicBool,
    }

    static CALLBACK: Callback = Callback {
        ended: AtomicBool::new(false),
    };

    unsafe extern "win64" fn cb_pass_start(_this: *mut c_void, _bytes: u32) {}
    unsafe extern "win64" fn cb_pass_end(_this: *mut c_void) {}
    unsafe extern "win64" fn cb_stream_end(_this: *mut c_void) {}
    unsafe extern "win64" fn cb_buffer_start(_this: *mut c_void, _ctx: *mut c_void) {}
    unsafe extern "win64" fn cb_buffer_end(_this: *mut c_void, _ctx: *mut c_void) {
        CALLBACK.ended.store(true, Ordering::Release);
    }
    unsafe extern "win64" fn cb_loop_end(_this: *mut c_void, _ctx: *mut c_void) {}
    unsafe extern "win64" fn cb_voice_error(_this: *mut c_void, _ctx: *mut c_void, _hr: i32) {}

    #[repr(C)]
    struct CallbackVtbl {
        pass_start: unsafe extern "win64" fn(*mut c_void, u32),
        pass_end: unsafe extern "win64" fn(*mut c_void),
        stream_end: unsafe extern "win64" fn(*mut c_void),
        buffer_start: unsafe extern "win64" fn(*mut c_void, *mut c_void),
        buffer_end: unsafe extern "win64" fn(*mut c_void, *mut c_void),
        loop_end: unsafe extern "win64" fn(*mut c_void, *mut c_void),
        voice_error: unsafe extern "win64" fn(*mut c_void, *mut c_void, i32),
    }

    static CALLBACK_VTBL: CallbackVtbl = CallbackVtbl {
        pass_start: cb_pass_start,
        pass_end: cb_pass_end,
        stream_end: cb_stream_end,
        buffer_start: cb_buffer_start,
        buffer_end: cb_buffer_end,
        loop_end: cb_loop_end,
        voice_error: cb_voice_error,
    };

    #[repr(C)]
    struct CallbackObject {
        vtbl: *const CallbackVtbl,
    }

    // SAFETY: the vtable is a static; the object is only read.
    unsafe impl Sync for CallbackObject {}

    static CALLBACK_OBJECT: CallbackObject = CallbackObject {
        vtbl: &CALLBACK_VTBL,
    };

    #[test]
    fn a_played_buffer_calls_its_voice_callback() {
        CALLBACK.ended.store(false, Ordering::Release);
        let engine = engine();
        let master = mastering(engine);
        let format = pcm_mono(48_000);
        let cb = &CALLBACK_OBJECT as *const CallbackObject as *mut c_void;
        let voice = source(engine, &format, cb).expect("CreateSourceVoice");
        start(voice);
        let samples = vec![1000i16; 240];
        assert_eq!(submit(voice, &samples, 0x0040), S_OK);
        let deadline = Instant::now() + Duration::from_secs(5);
        while !CALLBACK.ended.load(Ordering::Acquire) {
            assert!(Instant::now() < deadline, "OnBufferEnd was never called");
            std::thread::sleep(Duration::from_millis(10));
        }
        destroy(voice);
        destroy(master);
        release_engine(engine);
    }

    #[test]
    fn formats_this_mixer_cannot_play_are_refused() {
        let engine = engine();
        assert_eq!(
            unsafe { XAudio2Create(std::ptr::null_mut(), 0, 0) },
            E_POINTER
        );
        let mut float = pcm_mono(48_000);
        float.w_format_tag = 3; // IEEE float
        assert_eq!(
            source(engine, &float, std::ptr::null_mut()).unwrap_err(),
            XAUDIO2_E_INVALID_CALL
        );
        let master = mastering(engine);
        destroy(master);
        release_engine(engine);
    }
}
