//! Where DXGI swapchains show their frames: one Vulkan device for the process (opened at first
//! use, also the adapter DXGI reports) and one Vulkan swapchain per window.

use crate::backend::vk::{AdapterInfo, Gpu, Swapchain};
use nativ64::windowing::{window_client_size, window_surface};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

/// What the adapter reports when no Vulkan device opens.
pub struct Adapter {
    pub name: String,
    pub vendor_id: u32,
    pub device_id: u32,
    pub vram: u64,
}

/// The most video memory the adapter admits: the project's VRAM budget, so a title sizing its
/// pools from `DedicatedVideoMemory` stays inside it.
const VRAM_CAP: u64 = 4 << 30;

static GPU: OnceLock<Option<&'static Gpu>> = OnceLock::new();

/// The process's Vulkan device (None, logged once, when none opens).
pub fn gpu() -> Option<&'static Gpu> {
    *GPU.get_or_init(|| match Gpu::open() {
        Ok(g) => {
            eprintln!("nativ64-gpu: DXGI adapter on {}", g.name());
            Some(&*Box::leak(Box::new(g)))
        }
        Err(e) => {
            eprintln!("nativ64-gpu: no Vulkan for DXGI ({e}); a software-like adapter is reported");
            None
        }
    })
}

/// The adapter DXGI describes.
pub fn adapter() -> Adapter {
    match gpu() {
        Some(g) => {
            let AdapterInfo {
                vendor_id,
                device_id,
                vram,
            } = g.adapter_info();
            Adapter {
                name: g.name().to_string(),
                vendor_id,
                device_id,
                vram: vram.min(VRAM_CAP),
            }
        }
        None => Adapter {
            name: "nativ64 adapter".into(),
            vendor_id: 0x1414,
            device_id: 0x8c,
            vram: 1 << 30,
        },
    }
}

struct Chain(Swapchain<'static>);
// SAFETY: the swapchain's Vulkan handles are plain ids and its staging mapping is only touched
// through `&mut` under the `CHAINS` lock.
unsafe impl Send for Chain {}

static CHAINS: Mutex<Option<HashMap<usize, Chain>>> = Mutex::new(None);
static FRAMES: Mutex<u64> = Mutex::new(0);

fn dump_dir() -> Option<PathBuf> {
    std::env::var_os("NATIV64_DUMP_FRAMES")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
}

/// Shows `w` x `h` pixels (R, G, B, A bytes) in `hwnd`. Never fails for the title: a window
/// without a surface or a device that cannot present is logged once and skipped.
pub fn present(hwnd: usize, w: u32, h: u32, rgba: &[u8]) {
    let frame = {
        let mut f = FRAMES.lock().unwrap_or_else(|e| e.into_inner());
        *f += 1;
        *f
    };
    if frame == 1 || frame.is_power_of_two() {
        eprintln!("nativ64-gpu: DXGI present {frame}: {w}x{h} into window {hwnd:#x}");
    }
    nativ64::gameinput::set_presented_frame(frame);
    if let Some(dir) = dump_dir() {
        if crate::backend::vk::dump_wanted(frame) {
            let _ = std::fs::create_dir_all(&dir);
            let path = dir.join(format!("frame_{frame:05}.png"));
            if let Err(e) = crate::backend::vk::write_png(&path, w, h, rgba) {
                eprintln!("nativ64-gpu: dump {}: {e}", path.display());
            }
            super::render::dump_last_target(&dir, frame);
        }
    }
    let Some(gpu) = gpu() else { return };
    let mut chains = CHAINS.lock().unwrap_or_else(|e| e.into_inner());
    let chains = chains.get_or_insert_with(HashMap::new);
    let size = window_client_size(hwnd).map(|(a, b)| (a.max(0) as u32, b.max(0) as u32));
    if let std::collections::hash_map::Entry::Vacant(e) = chains.entry(hwnd) {
        let Some(surface) = window_surface(hwnd) else {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| eprintln!("nativ64-gpu: window {hwnd:#x} has no surface yet"));
            return;
        };
        match gpu.create_swapchain(surface, size.unwrap_or((w, h))) {
            Ok(sc) => {
                e.insert(Chain(sc));
            }
            Err(e) => {
                eprintln!("nativ64-gpu: swapchain for window {hwnd:#x}: {e}");
                return;
            }
        }
    }
    let Some(Chain(sc)) = chains.get_mut(&hwnd) else {
        return;
    };
    if let Some((cw, ch)) = size {
        sc.resize(cw, ch);
    }
    if let Err(e) = sc.present_rgba(w, h, rgba) {
        eprintln!("nativ64-gpu: present: {e}");
    }
}

/// Forgets the window's swapchain (the window goes away or the title makes another).
pub fn forget(hwnd: usize) {
    if let Some(m) = CHAINS.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        m.remove(&hwnd);
    }
}
