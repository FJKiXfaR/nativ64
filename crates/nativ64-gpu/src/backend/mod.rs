//! Execution backends for the recorded D3D12 streams: the Vulkan one, and a null one that
//! only counts (tests, headless runs without a dump directory, `NATIV64_GPU_BACKEND=null`).
//!
//! The backend is chosen at the first submission or present: Vulkan when a device opens and
//! there is something to show it on (the title's window, or `NATIV64_DUMP_FRAMES`) or
//! `NATIV64_GPU_BACKEND=vulkan` forces it, else null.
//! While the only missing piece is a window, the choice is retried at the next call.

mod trace;
pub mod vk;

use self::vk::draw;
use crate::d3d12::command::{Command, Rect};
use nativ64::windowing::{main_window, window_client_size, window_surface};
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};

/// What the queue and `PresentX` ask of a backend. Every `execute` completes before it
/// returns (the first synchronisation step of docs/gpu.md).
pub trait Backend: Send {
    fn name(&self) -> &'static str;
    /// Replay `lists` in order.
    fn execute(&mut self, lists: &[Vec<Command>]);
    /// Show `resource` (a resource of ours, as a pointer) after the earlier submissions,
    /// restricted to `rect` when given.
    fn present(&mut self, resource: usize, rect: Option<Rect>);
    /// Whether the device was lost: `with` then destroys what is left of it, opens a new one and
    /// retries the call (`vkWaitForFences`/`vkQueueSubmit`/`vkQueuePresentKHR` say so).
    fn lost(&self) -> bool {
        false
    }
}

/// Counts and completes at once.
#[derive(Default)]
pub struct NullBackend {
    pub lists: u64,
    pub commands: u64,
    pub presents: u64,
}

impl Backend for NullBackend {
    fn name(&self) -> &'static str {
        "null"
    }
    fn execute(&mut self, lists: &[Vec<Command>]) {
        self.lists += lists.len() as u64;
        self.commands += lists.iter().map(|l| l.len() as u64).sum::<u64>();
        trace::execute(lists);
    }
    fn present(&mut self, _: usize, _: Option<Rect>) {
        self.presents += 1;
        trace::present(None);
    }
}

/// The Vulkan replay on a device that lives for the whole run, presenting to the title's window.
struct VulkanBackend(vk::VkBackend<'static>, vk::ReplayStats);

// SAFETY: the replay is only used under the `CURRENT` mutex; its Vulkan handles are plain ids
// and function tables, and the queue is behind its own mutex.
unsafe impl Send for VulkanBackend {}

impl Backend for VulkanBackend {
    fn name(&self) -> &'static str {
        "vulkan"
    }
    fn execute(&mut self, lists: &[Vec<Command>]) {
        trace::execute(lists);
        self.0.execute(lists);
    }
    fn lost(&self) -> bool {
        self.0.device_lost
    }
    fn present(&mut self, resource: usize, rect: Option<Rect>) {
        let window = main_window().and_then(|hwnd| {
            let surface = window_surface(hwnd)?;
            let size = window_client_size(hwnd)
                .map_or((0, 0), |(w, h)| (w.max(0) as u32, h.max(0) as u32));
            Some(vk::Window {
                hwnd,
                surface,
                size,
            })
        });
        if window.is_none() {
            crate::backend::vk::log_once("present: no host window (the frame is not shown)".into());
        }
        let (now, before) = (self.0.stats, self.1);
        self.1 = now;
        let (a, b) = (now.draw_skips, before.draw_skips);
        trace::present(Some(format!(
            "drawn={} skips=pipe:{},mem:{},target:{},state:{}",
            now.drawn - before.drawn,
            a.pipeline - b.pipeline,
            a.memory - b.memory,
            a.target - b.target,
            a.state - b.state
        )));
        self.0.present(resource, rect, window);
    }
}

/// The chosen backend and the GPU context it borrows. `gpu` is the raw pointer of the context
/// the backend was made from (`&'static` for the backend's lifetime, `Box` again when the device
/// is torn down), `retry` is set while the choice might still change (null only for lack of a
/// window or a dump directory).
struct Current {
    backend: Box<dyn Backend>,
    gpu: Option<*mut vk::Gpu>,
    retry: bool,
}

/// SAFETY: the raw GPU pointer is only used under the same mutex, and only after the backend
/// that borrowed it has been dropped.
unsafe impl Send for Current {}

static CURRENT: Mutex<Option<Current>> = Mutex::new(None);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn dump_dir() -> Option<PathBuf> {
    std::env::var_os("NATIV64_DUMP_FRAMES")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
}

/// The backend for this run, and whether to choose again at the next call.
fn select() -> Current {
    let null = |retry| Current {
        backend: Box::new(NullBackend::default()) as Box<dyn Backend>,
        gpu: None,
        retry,
    };
    if std::env::var("NATIV64_GPU_BACKEND").as_deref() == Ok("null") {
        return null(false);
    }
    // `vulkan` forces Vulkan with neither window nor dump directory (memory measurements).
    let forced = std::env::var("NATIV64_GPU_BACKEND").as_deref() == Ok("vulkan");
    let dump = dump_dir();
    let has_window = main_window().and_then(window_surface).is_some();
    if !has_window && dump.is_none() && !forced {
        return null(true);
    }
    match vk::Gpu::open() {
        Ok(gpu) => {
            eprintln!(
                "nativ64-gpu: Vulkan backend on {} ({})",
                gpu.name(),
                if has_window {
                    "window"
                } else if dump.is_some() {
                    "dump only"
                } else {
                    "headless"
                }
            );
            let gpu: *mut vk::Gpu = Box::into_raw(Box::new(gpu));
            // SAFETY: the pointer outlives the backend that borrows it (destroyed in `with`
            // only after the backend is dropped).
            let gpu_ref: &'static vk::Gpu = unsafe { &*gpu };
            let mut b = vk::VkBackend::new(gpu_ref);
            if let Some(d) = dump {
                b.set_dump_dir(d);
            }
            Current {
                backend: Box::new(VulkanBackend(b, Default::default())),
                gpu: Some(gpu),
                retry: false,
            }
        }
        Err(e) => {
            eprintln!("nativ64-gpu: no Vulkan ({e}); null backend until the next try");
            null(!matches!(
                std::env::var("NATIV64_GPU_BACKEND").as_deref(),
                Ok("null")
            ))
        }
    }
}

/// Run `f` on the run's backend, choosing it first when needed. A lost device (a mesh shader
/// that faults it, say) is torn down - its backend dropped, the device destroyed - a fresh one
/// opened in its place, and `f` retried once: the new backend rebuilds its pipelines, views and
/// uploads as the retried lists ask for them, so the title's frame continues.
pub fn with<R>(mut f: impl FnMut(&mut dyn Backend) -> R) -> R {
    let mut cur = lock(&CURRENT);
    if cur.as_ref().is_none_or(|c| c.retry) {
        *cur = Some(select());
    }
    let r = f(cur.as_mut().unwrap().backend.as_mut());
    if !cur.as_ref().unwrap().backend.lost() {
        LOSSES_IN_A_ROW.store(0, std::sync::atomic::Ordering::Relaxed);
        return r;
    }
    // one loss is recovered without giving anything up (the retried submission may pass on the
    // new device); only a loss that repeats before a frame is shown names a draw to skip
    let repeated = LOSSES_IN_A_ROW.fetch_add(1, std::sync::atomic::Ordering::Relaxed) >= 1;
    // the lost device: the backend's objects go with it, then the device itself
    let old = cur.take().expect("a selected backend");
    {
        let Current { backend, gpu, .. } = old;
        drop(backend);
        if let Some(gpu) = gpu {
            // SAFETY: the only borrow of the pointer was the backend, dropped just now.
            drop(unsafe { Box::from_raw(gpu) });
        }
    }
    eprintln!(
        "nativ64-gpu: the device was lost: its objects and device are destroyed, a new device \
         and backend replace it (the lost pipelines are skipped from now on)"
    );
    let rebuilds = REBUILDS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    if repeated {
        // the same submission lost the device twice: the fault is deterministic there, so the
        // most recent draw is named bad and the submission is dropped (its frame comes from the
        // next one)
        let last: Vec<usize> = draw::last_drawn().iter().rev().take(1).copied().collect();
        draw::note_bad_serials(&last);
        eprintln!(
            "nativ64-gpu: the device was lost again before a frame was shown ({rebuilds} rebuilds): \
             the failing submission is dropped, its frame comes from the next one"
        );
    } else {
        // the first loss of the frame: the retried submission may well pass on the new device
        let _ = rebuilds;
    }
    if rebuilds >= MAX_REBUILDS {
        eprintln!(
            "nativ64-gpu: {MAX_REBUILDS} device rebuilds: the driver keeps losing the device \
             (the fault is in a translated program, see native-gaps.md); stopping the replay \
             instead of rebuilding again"
        );
        std::process::exit(9);
    }
    *cur = Some(select());
    let cur = cur.as_mut().expect("a backend");
    if repeated {
        // hand the call back without replaying it: retrying a submission that just faulted the
        // device keeps the loop going
        return r;
    }
    f(cur.backend.as_mut())
}

/// Rebuilds allowed in one run: past this the same fault is not going to heal itself, and each
/// rebuild re-uploads the title's textures (the GPU memory goes from a few GB back to a full
/// load).
const MAX_REBUILDS: u32 = 6;
static REBUILDS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// How many device losses happened since a frame was last shown; the second one in a row names
/// the draw to skip.
static LOSSES_IN_A_ROW: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn null_backend_counts() {
        let mut n = NullBackend::default();
        n.execute(&[vec![Command::Topology(4)], vec![]]);
        n.present(0, None);
        assert_eq!((n.lists, n.commands, n.presents), (2, 1, 1));
    }
}
