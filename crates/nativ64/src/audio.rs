//! The host audio output behind the title's endpoints: one PulseAudio playback stream fed from a
//! bounded ring of interleaved float32 stereo at 48 kHz.
//!
//! The title's audio engine renders the final mix into the spatial audio objects of its render
//! stream (`mmdevapi.rs`); that stream hands each period here, and this module writes it to the
//! host. XAudio2's mixer uses the same ring, so both audio paths go out the same way. Opening the
//! stream happens on the writer thread, the first time there is something to play: a title that
//! never renders audio never opens an output (and never stalls on a missing audio server).
//!
//! `libpulse-simple` is looked up with `dlopen`, so no audio library is needed at load time. With
//! no library, no server, or `NATIV64_AUDIO_NULL` set, the ring is drained and dropped: the title
//! keeps running, silently, instead of blocking its audio thread on hardware that is not there.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

/// Interleaved stereo float32 samples at this rate (the title's mix format).
pub const SAMPLE_RATE: u32 = 48_000;

/// How much audio may wait in the ring: 200 ms. A title that renders in bursts stays under this.
const MAX_QUEUED: usize = SAMPLE_RATE as usize / 5 * 2;

static SINK: OnceLock<Arc<Sink>> = OnceLock::new();

/// The process-wide output.
pub fn sink() -> Arc<Sink> {
    SINK.get_or_init(|| {
        let sink = Arc::new(Sink {
            inner: Mutex::new(Ring::default()),
            stop: AtomicBool::new(false),
        });
        let shared = sink.clone();
        std::thread::Builder::new()
            .name("nativ64-output".into())
            .spawn(move || writer(shared))
            .ok();
        sink
    })
    .clone()
}

/// The ring plus the small amount of state the writer needs.
#[derive(Default)]
struct Ring {
    samples: VecDeque<f32>,
    /// Set once a writer pass could not open an output; the ring is then drained silently.
    silent: bool,
}

/// The output endpoint. Samples pushed from the title's audio thread are played by the writer.
pub struct Sink {
    inner: Mutex<Ring>,
    stop: AtomicBool,
}

impl Sink {
    /// Queues one period of interleaved stereo float32. Never blocks for audio hardware; a full
    /// ring drops its oldest samples (the mix is behind anyway).
    pub fn push(&self, samples: &[f32]) {
        if samples.is_empty() || self.stop.load(Ordering::Acquire) {
            return;
        }
        let mut ring = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if ring.silent {
            return;
        }
        ring.samples.extend(samples.iter().copied());
        while ring.samples.len() > MAX_QUEUED {
            ring.samples.pop_front();
        }
        drop(ring);
    }

    /// Stops the writer (the endpoint is going away).
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Release);
    }

    /// Samples waiting (diagnostics and tests).
    pub fn queued(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .samples
            .len()
    }
}

/// Converts a stream of interleaved mono objects and writes them at the output's pace.
fn writer(sink: Arc<Sink>) {
    let mut output: Option<Output> = None;
    loop {
        if sink.stop.load(Ordering::Acquire) {
            break;
        }
        let chunk: Vec<f32> = {
            let mut ring = sink.inner.lock().unwrap_or_else(|e| e.into_inner());
            if ring.samples.len() < 960 {
                // less than 10 ms: wait for the next period
                drop(ring);
                std::thread::sleep(std::time::Duration::from_millis(4));
                continue;
            }
            if ring.silent {
                ring.samples.clear();
                drop(ring);
                std::thread::sleep(std::time::Duration::from_millis(10));
                continue;
            }
            // one period: 480 frames * 2 channels
            ring.samples.drain(..960).collect()
        };
        if output.is_none() {
            output = Output::open();
            if output.is_none() {
                sink.inner.lock().unwrap_or_else(|e| e.into_inner()).silent = true;
                continue;
            }
        }
        if let Some(o) = output.as_mut() {
            o.write(&chunk);
        }
    }
    drop(output);
}

#[repr(C)]
struct PaSampleSpec {
    format: i32,
    rate: u32,
    channels: u8,
}

/// The host playback stream (`pa_simple`).
struct Output {
    stream: *mut c_void,
    write: unsafe extern "C" fn(*mut c_void, *const c_void, usize, *mut i32) -> i32,
    free: unsafe extern "C" fn(*mut c_void),
    lib: *mut c_void,
}

impl Output {
    fn open() -> Option<Output> {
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
                format: 5, // PA_SAMPLE_FLOAT32LE
                rate: SAMPLE_RATE,
                channels: 2,
            };
            let mut error = 0i32;
            let stream = new(
                std::ptr::null(),
                c"nativ64".as_ptr(),
                1, // PA_STREAM_PLAYBACK
                std::ptr::null(),
                c"game audio".as_ptr(),
                &spec,
                std::ptr::null(),
                std::ptr::null(),
                &mut error,
            );
            if stream.is_null() {
                libc::dlclose(lib);
                return None;
            }
            eprintln!("nativ64: audio output open: {SAMPLE_RATE} Hz, 2 channels (PulseAudio)");
            Some(Output {
                stream,
                write: std::mem::transmute::<
                    *mut c_void,
                    unsafe extern "C" fn(*mut c_void, *const c_void, usize, *mut i32) -> i32,
                >(write),
                free: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut c_void)>(free),
                lib,
            })
        }
    }

    fn write(&mut self, samples: &[f32]) {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ring_bounds_what_waits() {
        std::env::set_var("NATIV64_AUDIO_NULL", "1");
        let sink = Sink {
            inner: Mutex::new(Ring::default()),
            stop: AtomicBool::new(false),
        };
        sink.push(&[0.0; 960]);
        assert_eq!(sink.queued(), 960);
        // A burst bigger than the bound keeps only the newest part.
        for _ in 0..40 {
            sink.push(&[0.25; 960]);
        }
        assert!(sink.queued() <= MAX_QUEUED);
        sink.stop();
    }

    #[test]
    fn a_stopped_sink_takes_nothing() {
        let sink = Sink {
            inner: Mutex::new(Ring::default()),
            stop: AtomicBool::new(false),
        };
        sink.stop();
        sink.push(&[1.0; 960]);
        assert_eq!(sink.queued(), 0);
    }
}

#[cfg(test)]
mod manual {
    use super::*;

    /// Manual check: plays a two-second 440 Hz stereo tone on the host output.
    #[test]
    #[ignore]
    fn play_a_tone() {
        std::env::remove_var("NATIV64_AUDIO_NULL");
        let sink = sink();
        let mut phase = 0.0f32;
        for _ in 0..200 {
            let mut period = vec![0f32; 960];
            for frame in 0..480 {
                let sample = (phase * std::f32::consts::TAU).sin() * 0.2;
                phase = (phase + 440.0 / SAMPLE_RATE as f32) % 1.0;
                period[frame * 2] = sample;
                period[frame * 2 + 1] = sample;
            }
            sink.push(&period);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        std::thread::sleep(std::time::Duration::from_millis(300));
        sink.stop();
    }
}
