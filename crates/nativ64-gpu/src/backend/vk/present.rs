//! `PresentX` on Vulkan: the first resource of plane 0 is blitted to the title's window and,
//! with a dump directory, written as a PNG (`frame_00001.png`, ...).

use super::log_once;
use super::replay::{Readback, VkBackend};
use crate::d3d12::command::Rect;
use ash::vk;
use nativ64::windowing::RawSurface;
use std::path::Path;

/// The window a frame goes to: its handle, host surface and client size.
#[derive(Clone, Copy)]
pub struct Window {
    pub hwnd: usize,
    pub surface: RawSurface,
    pub size: (u32, u32),
}

/// RGBA8 bytes of a read-back image, or None for formats the dump does not convert.
pub fn rgba8(rb: &Readback) -> Option<Vec<u8>> {
    match rb.format {
        vk::Format::R8G8B8A8_UNORM | vk::Format::R8G8B8A8_SRGB => Some(rb.bytes.clone()),
        // Single-channel planes (video luma/chroma) show as grey.
        vk::Format::R8_UNORM => Some(rb.bytes.iter().flat_map(|&v| [v, v, v, 255]).collect()),
        vk::Format::B8G8R8A8_UNORM | vk::Format::B8G8R8A8_SRGB => {
            let mut v = rb.bytes.clone();
            v.as_chunks_mut::<4>()
                .0
                .iter_mut()
                .for_each(|p| p.swap(0, 2));
            Some(v)
        }
        _ => None,
    }
}

/// Write `rgba` (`w` x `h`, 4 bytes per pixel) as a PNG file.
pub fn write_png(path: &Path, w: u32, h: u32, rgba: &[u8]) -> std::io::Result<()> {
    let file = std::io::BufWriter::new(std::fs::File::create(path)?);
    let mut enc = png::Encoder::new(file, w, h);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_compression(png::Compression::Fast);
    let mut writer = enc.write_header().map_err(std::io::Error::other)?;
    writer.write_image_data(rgba).map_err(std::io::Error::other)
}

/// Set once a present came more than `NATIV64_DUMP_AFTER_SLOW=<ms>` after the previous one: from
/// then on every frame is dumped (frame numbers drift between runs, a stall marks a scene load).
static SLOW_SEEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// The presented frame that came after the stall (0 until then).
pub static SLOW_FRAME: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Note a present for `NATIV64_DUMP_AFTER_SLOW`.
fn note_present_time(frame: u64) {
    static THRESHOLD: std::sync::OnceLock<Option<u128>> = std::sync::OnceLock::new();
    static LAST: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
    let Some(ms) = *THRESHOLD.get_or_init(|| {
        std::env::var("NATIV64_DUMP_AFTER_SLOW")
            .ok()
            .and_then(|v| v.parse().ok())
    }) else {
        return;
    };
    let now = std::time::Instant::now();
    let mut last = LAST.lock().unwrap();
    let from: u64 = std::env::var("NATIV64_DUMP_FROM")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    if frame >= from
        && last.is_some_and(|t| now.duration_since(t).as_millis() > ms)
        && !SLOW_SEEN.swap(true, std::sync::atomic::Ordering::Relaxed)
    {
        SLOW_FRAME.store(frame, std::sync::atomic::Ordering::Relaxed);
    }
    *last = Some(now);
}

/// Which presented frames are dumped: 1, 2, 4, 8, ... and every 60th, so a long run does not
/// fill the disk with 4K PNGs. `NATIV64_DUMP_FROM=<n>` skips the frames before `n` (a late frame
/// is then reached without paying for the dumps of the early ones). `NATIV64_DUMP_EVERY=<n>`
/// also keeps every `n`th frame (dense dumps around a moment of interest).
pub fn dump_wanted(frame: u64) -> bool {
    static EVERY: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let every = *EVERY.get_or_init(|| {
        std::env::var("NATIV64_DUMP_EVERY")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0)
    });
    static FROM: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let from = *FROM.get_or_init(|| {
        std::env::var("NATIV64_DUMP_FROM")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0)
    });
    if std::env::var_os("NATIV64_DUMP_AFTER_SLOW").is_some() {
        // Waiting for the stall: no periodic dumps (each costs seconds and shifts the run); then
        // the dense dump, or only the frame `NATIV64_DUMP_DRAWS` names.
        return frame >= from
            && (super::inspect::is_draws_frame(frame)
                || (SLOW_SEEN.load(std::sync::atomic::Ordering::Relaxed)
                    && std::env::var_os("NATIV64_DUMP_DRAWS").is_none()));
    }
    frame >= from
        && ((SLOW_SEEN.load(std::sync::atomic::Ordering::Relaxed)
            && std::env::var_os("NATIV64_DUMP_DRAWS").is_none())
            || frame.is_power_of_two()
            || frame.is_multiple_of(60)
            || (every > 0 && frame.is_multiple_of(every)))
}

/// The file an operator writes to ask for one screenshot (`NATIV64_SCREENSHOT_REQUEST`): its
/// contents are the PNG path to write, and the request is removed once the frame is dumped.
fn screenshot_request() -> Option<&'static std::path::PathBuf> {
    static PATH: std::sync::OnceLock<Option<std::path::PathBuf>> = std::sync::OnceLock::new();
    PATH.get_or_init(|| {
        std::env::var_os("NATIV64_SCREENSHOT_REQUEST")
            .filter(|v| !v.is_empty())
            .map(std::path::PathBuf::from)
    })
    .as_ref()
}

/// Which resource to show and whether it is a fallback: the presented one when the frame's
/// draws wrote to it, else the largest colour target they wrote to (the console's display
/// controller scans out a plane resource whose relation to the render target we cannot name
/// yet; without the fallback the window shows the empty presented surface). `None` when no
/// draw wrote anywhere: the presented resource is shown as before.
/// `NATIV64_PRESENT_PICK`: `newest` (default) shows the drawn target created last, `last` the
/// one drawn last, `largest` the biggest.
fn pick_mode() -> &'static str {
    static MODE: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();
    MODE.get_or_init(|| match std::env::var("NATIV64_PRESENT_PICK").as_deref() {
        Ok("last") => "last",
        Ok("largest") => "largest",
        _ => "newest",
    })
}

/// As [`present_source`], with each drawn target's creation order: `newest` picks the largest
/// order (the current screen's own target), `last` the last drawn, `largest` the biggest area.
pub fn present_source_with(
    presented: usize,
    drawn: &[(usize, u32, u32)],
    created: &std::collections::HashMap<usize, u64>,
    draws: &std::collections::HashMap<usize, u32>,
) -> (usize, bool) {
    if drawn.is_empty() {
        return (presented, false);
    }
    let order = |r: usize| created.get(&r).copied().unwrap_or(0);
    let count = |r: usize| draws.get(&r).copied().unwrap_or(0);
    match pick_mode() {
        "last" => (drawn.last().map(|&(r, _, _)| r).unwrap_or(presented), true),
        "largest" => (
            drawn
                .iter()
                .max_by_key(|&&(_, w, h)| u64::from(w) * u64::from(h))
                .map(|&(r, _, _)| r)
                .unwrap_or(presented),
            true,
        ),
        _ => {
            let best = drawn
                .iter()
                .max_by_key(|&&(r, w, h)| (count(r), order(r), u64::from(w) * u64::from(h)))
                .map(|&(r, _, _)| r)
                .unwrap_or(presented);
            let presented_drawn = drawn.iter().any(|&(r, _, _)| r == presented);
            let max_draws = drawn.iter().map(|&(r, _, _)| count(r)).max().unwrap_or(0);
            // The presented resource wins when the frame drew into it at least as much as into
            // any other target (or when the draw counts are unknown): a loading screen or an
            // in-world frame is drawn there directly. A target drawn far more is the screen
            // itself (a UI pass composes into its own 4K target and the presented resource is
            // the title's placeholder or an empty composite).
            let presented_count = draws.get(&presented).copied();
            if presented_drawn && presented_count.is_none_or(|c| c >= max_draws) {
                (presented, false)
            } else {
                (best, true)
            }
        }
    }
}

impl<'g> VkBackend<'g> {
    /// Dump presented images (see `dump_wanted`) as PNGs in `dir` (created when missing).
    pub fn set_dump_dir(&mut self, dir: std::path::PathBuf) {
        if let Err(e) = std::fs::create_dir_all(&dir) {
            log_once(format!("cannot create {}: {e}", dir.display()));
        }
        self.dump = Some(dir);
    }

    /// Frames presented so far.
    pub fn frames(&self) -> u64 {
        self.frames
    }

    /// Present `resource` (after the earlier submissions, which have completed): dump it, and
    /// blit `rect` of it (all when None) to `window`.
    pub fn present(&mut self, resource: usize, rect: Option<Rect>, window: Option<Window>) {
        let _call = super::profile::call(true, super::profile::Step::Present);
        // the draws of the previous frame are done: this call decides what to show from the
        // targets recorded since the last present
        self.frames += 1;
        nativ64::apitrace::note_present();
        // the input script may wait for a presented frame (`NATIV64_INPUT_WAIT_FRAME`)
        nativ64::gameinput::note_presented_frame(self.frames);
        self.draw.mem.end_frame();
        note_present_time(self.frames);
        let _timer = super::profile::present_timer(self.frames);
        if self.frames.is_multiple_of(60) {
            super::profile::report(self.frames, 60);
        }
        if self.frames.is_multiple_of(600)
            || (super::profile::enabled() && self.frames.is_multiple_of(60))
        {
            let line = self.memory_line();
            eprintln!("{line}");
        }
        if self.frames.is_multiple_of(60) && std::env::var_os("NATIV64_DRAW_STATS").is_some() {
            let s = &self.stats;
            eprintln!(
                "nativ64-draw: frame {} draws {} drawn {} skips pipeline {} memory {} target {} state {} dispatches {} dispatched {}",
                self.frames,
                s.draws,
                s.drawn,
                s.draw_skips.pipeline,
                s.draw_skips.memory,
                s.draw_skips.target,
                s.draw_skips.state,
                s.dispatches,
                s.dispatched,
            );
        }
        let (source, fallback) = present_source_with(
            resource,
            &self.frame_targets,
            &self.created_seq,
            &self.frame_draws,
        );
        let rect = if fallback { None } else { rect };
        let (image, w, h) = match self.colour_image(source) {
            Some(v) => v,
            None => {
                self.frame_targets.clear();
                self.frame_draws.clear();
                log_once("PresentX of a resource nothing rendered to: nothing shown".into());
                return;
            }
        };
        static PRESENT_LOG: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *PRESENT_LOG.get_or_init(|| std::env::var("NATIV64_PRESENT_LOG").is_ok_and(|v| v != "0"))
        {
            eprintln!(
                "nativ64-present: frame {} presented {resource:#x} shown {source:#x} {w}x{h} fallback {fallback} targets {:?} draws presented {} {:?}",
                self.frames,
                self.frame_targets.iter().map(|t| t.0).collect::<Vec<_>>(),
                self.frame_draws.get(&resource).copied().unwrap_or(0),
                self.frame_targets
                    .iter()
                    .map(|t| self.frame_draws.get(&t.0).copied().unwrap_or(0))
                    .collect::<Vec<_>>()
            );
        }
        if fallback {
            log_once(format!(
                "PresentX: {resource:#x} was not drawn this frame; showing the largest rendered \
                 target {source:#x} ({w}x{h})"
            ));
        }
        if let Some(request) = screenshot_request() {
            if request.exists() {
                let out = std::fs::read_to_string(request)
                    .ok()
                    .map(|t| std::path::PathBuf::from(t.trim()));
                let _ = std::fs::remove_file(request);
                if let Some(out) = out.filter(|p| !p.as_os_str().is_empty()) {
                    self.dump_frame_to(source, &out);
                }
            }
        }
        if let Some(dir) = self.dump.clone().filter(|_| dump_wanted(self.frames)) {
            let t = super::profile::start();
            self.dump_frame(source, &dir);
            super::profile::stop(super::profile::Phase::Dump, t);
        }
        if self.inspecting_at_present() {
            self.dump_targets();
        }
        let Some(win) = window else { return };
        let source_format = self
            .images
            .get(&source)
            .and_then(|i| i.as_ref())
            .map(|i| i.info.format)
            .unwrap_or(vk::Format::R8G8B8A8_UNORM);
        if !self.swapchains.contains_key(&win.hwnd) {
            let sc =
                match self
                    .gpu
                    .create_swapchain_for_format(win.surface, win.size, source_format)
                {
                    Ok(sc) => Some(sc),
                    Err(e) => {
                        log_once(format!("no swapchain for the window: {e}"));
                        None
                    }
                };
            self.swapchains.insert(win.hwnd, sc);
        }
        let Some(Some(sc)) = self.swapchains.get_mut(&win.hwnd) else {
            return;
        };
        sc.set_source_format(source_format);
        sc.resize(win.size.0, win.size.1);
        // The source region: the rectangle clamped to the image, or all of it.
        let r = rect
            .map(|r| {
                [
                    r[0].clamp(0, w as i32),
                    r[1].clamp(0, h as i32),
                    r[2].clamp(0, w as i32),
                    r[3].clamp(0, h as i32),
                ]
            })
            .filter(|r| r[2] > r[0] && r[3] > r[1])
            .unwrap_or([0, 0, w as i32, h as i32]);
        static PRESENT_LAYOUT_LOG: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *PRESENT_LAYOUT_LOG
            .get_or_init(|| std::env::var("NATIV64_PRESENT_LOG").is_ok_and(|v| v != "0"))
        {
            eprintln!(
                "nativ64-present: layout window {}x{} image {w}x{h} rect {r:?}",
                win.size.0, win.size.1
            );
        }
        let result = sc.present_with(|d, cb, dst, _, extent| {
            let layer = vk::ImageSubresourceLayers {
                aspect_mask: vk::ImageAspectFlags::COLOR,
                mip_level: 0,
                base_array_layer: 0,
                layer_count: 1,
            };
            // A 2D blit spans depth 0..1: a zero-thickness Z range breaks the blit VUIDs.
            let off = |x: i32, y: i32, z: i32| vk::Offset3D { x, y, z };
            let region = [vk::ImageBlit {
                src_subresource: layer,
                src_offsets: [off(r[0], r[1], 0), off(r[2], r[3], 1)],
                dst_subresource: layer,
                dst_offsets: [
                    off(0, 0, 0),
                    off(extent.width as i32, extent.height as i32, 1),
                ],
            }];
            // SAFETY: `cb` is recording; the source is in GENERAL, the target in
            // TRANSFER_DST_OPTIMAL; the source image outlives the submission.
            unsafe {
                d.cmd_blit_image(
                    cb,
                    image,
                    vk::ImageLayout::GENERAL,
                    dst,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    &region,
                    vk::Filter::LINEAR,
                )
            };
        });
        if let Err(e) = result {
            log_once(format!("present failed: {e}"));
        }
    }

    fn dump_frame(&mut self, resource: usize, dir: &Path) {
        let path = dir.join(format!("frame_{:05}.png", self.frames));
        self.dump_frame_to(resource, &path);
    }

    /// Dumps `resource` to `path` (one PNG).
    fn dump_frame_to(&mut self, resource: usize, path: &Path) {
        let Some(rb) = self.read_back(resource) else {
            return;
        };
        let Some(rgba) = rgba8(&rb) else {
            log_once(format!("the dump does not convert {:?}", rb.format));
            return;
        };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Err(e) = write_png(path, rb.width, rb.height, &rgba) {
            log_once(format!("cannot write {}: {e}", path.display()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dump_subset() {
        let picked: Vec<u64> = (1..=130).filter(|&f| dump_wanted(f)).collect();
        assert_eq!(picked, [1, 2, 4, 8, 16, 32, 60, 64, 120, 128]);
    }

    #[test]
    fn single_channel_plane_is_grey() {
        let rb = Readback {
            width: 2,
            height: 1,
            format: vk::Format::R8_UNORM,
            bytes: vec![7, 9],
        };
        assert_eq!(rgba8(&rb).unwrap(), [7, 7, 7, 255, 9, 9, 9, 255]);
    }

    #[test]
    fn bgra_is_swapped_to_rgba() {
        let rb = Readback {
            width: 1,
            height: 1,
            format: vk::Format::B8G8R8A8_UNORM,
            bytes: vec![1, 2, 3, 4],
        };
        assert_eq!(rgba8(&rb).unwrap(), [3, 2, 1, 4]);
        let rb = Readback {
            format: vk::Format::R16_UNORM,
            ..rb
        };
        assert!(rgba8(&rb).is_none());
    }
    #[test]
    fn the_presented_resource_is_shown_when_the_draws_wrote_it() {
        use super::present_source_with;
        let none: std::collections::HashMap<usize, u64> = std::collections::HashMap::new();
        let no_draws: std::collections::HashMap<usize, u32> = std::collections::HashMap::new();
        assert_eq!(
            present_source_with(5, &[(5, 1920, 1080)], &none, &no_draws),
            (5, false)
        );
        assert_eq!(
            present_source_with(7, &[(6, 3840, 2160), (7, 1920, 1080)], &none, &no_draws),
            (7, false)
        );
        assert_eq!(present_source_with(5, &[], &none, &no_draws), (5, false));
    }

    #[test]
    fn an_empty_presented_resource_falls_back_to_a_drawn_target() {
        use super::present_source_with;
        let none: std::collections::HashMap<usize, u64> = std::collections::HashMap::new();
        let no_draws: std::collections::HashMap<usize, u32> = std::collections::HashMap::new();
        // the presented resource wins as soon as the frame drew into it: another target with
        // more draws is often a cleared one (the loading frames were showing it as blank)
        let mut draws: std::collections::HashMap<usize, u32> = std::collections::HashMap::new();
        draws.insert(4, 10);
        draws.insert(9, 3);
        // the 4K target received far more draws: it is the screen, the presented resource is
        // the smaller composite (the UI screens showed blank when the presented one won)
        assert_eq!(
            present_source_with(9, &[(4, 3840, 2160), (9, 1920, 1080)], &none, &draws),
            (4, true)
        );
        // equal counts keep the presented resource
        let mut draws: std::collections::HashMap<usize, u32> = std::collections::HashMap::new();
        draws.insert(4, 3);
        draws.insert(9, 3);
        assert_eq!(
            present_source_with(9, &[(4, 3840, 2160), (9, 1920, 1080)], &none, &draws),
            (9, false)
        );
        // no UI target exists yet: the largest drawn target is the best answer
        assert_eq!(
            present_source_with(9, &[(4, 3840, 2160), (8, 1920, 1080)], &none, &no_draws),
            (4, true)
        );
        assert_eq!(
            present_source_with(9, &[(8, 800, 600)], &none, &no_draws),
            (8, true)
        );
        // with a creation order the newest resource wins even when it is smaller
        let no_draws: std::collections::HashMap<usize, u32> = std::collections::HashMap::new();
        let mut created: std::collections::HashMap<usize, u64> = std::collections::HashMap::new();
        created.insert(4, 1);
        created.insert(8, 2);
        assert_eq!(
            present_source_with(9, &[(4, 3840, 2160), (8, 1920, 1080)], &created, &no_draws),
            (8, true)
        );
    }
}
