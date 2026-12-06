//! Vulkan backend (G2.1): instance, device choice, one queue, zero-copy import of host memory
//! and a device-local image with read-back. Nothing here knows about D3D12 or windows.
//!
//! The loader (`libvulkan.so.1`) is opened at run time; a machine without it gets
//! `VkError::Load`, never a link error. Driver failures are `VkError`s, not panics.

#[cfg(test)]
mod bary_tests;
mod bindless;
mod capture;
mod composite;
mod compute;
mod debugview;
mod device;
mod draw;
pub mod dxrender;
mod dxstatic;
mod fault;
pub(crate) mod feedback;
mod format;
mod gpumem;
mod gputime;
mod image;
mod imgheap;
mod indirect;
mod inspect;
mod instance;
mod memory;
mod mesh;
#[cfg(test)]
mod mesh_tests;
mod parallel;
mod passmap;
mod pdump;

/// The folder a title run records pipeline descriptions to: what `nativ64-precompile` builds
/// when it is given no folder.
pub use pdump::record_dir_for_title;
mod pipecache;
mod pipeline;
pub(crate) mod pool;
#[cfg(test)]
mod pool_chunks_probe;
#[cfg(test)]
mod pool_sparse_probe;
mod present;
mod profile;
mod readback;
mod replay;
mod replay_select;
mod residency;
mod restore;
mod rgb9e5;
mod rootblock;
mod sampler;
mod sanitize;
pub(crate) mod skiptally;
mod staging;
mod status;
pub(crate) mod subgroup;
mod swapchain;
mod tcache;
mod textures;
mod twin;
mod watch;

use crate::fx::HashSet;
use ash::vk;
use std::fmt;
use std::sync::{Mutex, OnceLock};

pub use compute::DispatchSkips;
#[cfg(test)]
pub(crate) use device::{entry, loader_lock};
pub use device::{AdapterInfo, Gpu};
pub use draw::DrawSkips;
pub use memory::{AlignedBuf, HostBuffer};
pub use present::{dump_wanted, note_timed_dump, write_png, Window};
pub use replay::{Readback, ReplayStats, VkBackend};
pub use replay_select::ReplayPasses;
pub use restore::{enter_replay_mode, replay_mode, PlaneHash};
pub use swapchain::Swapchain;

#[derive(Debug)]
pub enum VkError {
    /// The Vulkan loader could not be opened.
    Load(String),
    /// A Vulkan call failed (name of the call, result).
    Vk(&'static str, vk::Result),
    /// No physical device is usable (or the override matched none); the text says why.
    NoDevice(String),
    /// Host pointer or length not aligned to `minImportedHostPointerAlignment`.
    Misaligned { value: usize, align: usize },
    /// No memory type satisfies the request.
    NoMemoryType,
    /// An image exceeds a D3D12 or physical-device limit.
    ImageLimit {
        dimension: &'static str,
        requested: u32,
        max: u32,
    },
    /// A caller mistake (zero size, ...).
    Invalid(&'static str),
}

impl fmt::Display for VkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            VkError::Load(e) => write!(f, "cannot load the Vulkan loader: {e}"),
            VkError::Vk(call, r) => write!(f, "{call} failed: {r}"),
            VkError::NoDevice(e) => write!(f, "no usable Vulkan device: {e}"),
            VkError::Misaligned { value, align } => {
                write!(f, "{value:#x} is not a multiple of {align:#x}")
            }
            VkError::NoMemoryType => write!(f, "no suitable memory type"),
            VkError::ImageLimit {
                dimension,
                requested,
                max,
            } => {
                write!(f, "image {dimension} {requested} exceeds the limit {max}")
            }
            VkError::Invalid(e) => write!(f, "invalid argument: {e}"),
        }
    }
}

impl std::error::Error for VkError {}

pub type Result<T> = std::result::Result<T, VkError>;

/// Attach the name of the failing call to a raw Vulkan result; a lost device is reported first
/// (`NATIV64_VK_FAULT`), whichever call saw it.
fn vk_try<T>(call: &'static str, r: ash::prelude::VkResult<T>) -> Result<T> {
    r.map_err(|e| {
        fault::on_error(e);
        VkError::Vk(call, e)
    })
}

/// `NATIV64_VA_LOG=1`: appends `+`/`-` lines (time in ms, GPU address, length, kind, detail) for
/// every device-addressable allocation we make or free, to `/tmp/nativ64-va.log` (a path
/// given as the value is used instead): maps a faulting GPU address back to its object.
pub(crate) fn va_log(add: bool, kind: &str, addr: u64, len: usize, detail: &str) {
    va_line(if add { '+' } else { '-' }, kind, addr, len, detail);
}

/// Whether `NATIV64_VA_LOG` is set.
pub(crate) fn va_logging() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("NATIV64_VA_LOG").is_ok_and(|v| !v.is_empty() && v != "0"))
}

/// A line of the address log; `op` is `+`, `-`, or `?` for what a lost submission used.
pub(crate) fn va_line(op: char, kind: &str, addr: u64, len: usize, detail: &str) {
    use std::io::Write;
    static F: OnceLock<Option<Mutex<std::fs::File>>> = OnceLock::new();
    static T0: OnceLock<std::time::Instant> = OnceLock::new();
    let f = F.get_or_init(|| {
        let v = std::env::var("NATIV64_VA_LOG")
            .ok()
            .filter(|v| !v.is_empty() && v != "0")?;
        let path = if v == "1" {
            "/tmp/nativ64-va.log".to_string()
        } else {
            v
        };
        std::fs::File::create(path).ok().map(Mutex::new)
    });
    let Some(f) = f else { return };
    let ms = T0
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_millis();
    let _ = writeln!(
        f.lock().unwrap(),
        "{ms} {op} {kind} {addr:#x} {len:#x} {detail}"
    );
}

/// Print `msg` to stderr unless the same message was already printed.
fn log_once(msg: String) {
    static SEEN: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    let seen = SEEN.get_or_init(Default::default);
    if seen.lock().unwrap().insert(msg.clone()) {
        eprintln!("nativ64-gpu: {msg}");
    }
}

/// Like `log_once`, for messages that carry variable values (addresses, counts): once per
/// pattern, the numbers left out of the key, so the set stays bounded. The first message of
/// a pattern is printed in full.
fn log_once_pattern(msg: String) {
    static SEEN: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    let seen = SEEN.get_or_init(Default::default);
    if seen.lock().unwrap().insert(number_pattern(&msg)) {
        eprintln!("nativ64-gpu: {msg}");
    }
}

/// `msg` with every word that starts with a digit (`12`, `0x1f00`) replaced by `#`.
fn number_pattern(msg: &str) -> String {
    let mut out = String::with_capacity(msg.len());
    let mut in_number = false;
    let mut prev_alnum = false;
    for c in msg.chars() {
        let alnum = c.is_ascii_alphanumeric();
        if in_number && alnum {
            continue;
        }
        in_number = c.is_ascii_digit() && !prev_alnum;
        if in_number {
            out.push('#');
        } else {
            out.push(c);
        }
        prev_alnum = alnum;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn number_pattern_drops_values() {
        assert_eq!(
            number_pattern("vertex buffer 0x1f00, groups [2, 30, 1] for v4"),
            "vertex buffer #, groups [#, #, #] for v4"
        );
    }

    /// Held by every test that drains the process-wide list of changed memory
    /// (`GpuMemory::sync`, which `execute` calls): run beside one that expects a change, it
    /// could take it. Also held by the test that measures the process's shared memory.
    pub fn gpu_changes_lock() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A page mapped `PROT_NONE`: readable by nothing, so the GPU memory model must refuse it.
    /// A plain `Vec` or `Box` is inside a readable `malloc` mapping, which the model imports
    /// like any other host memory the title's allocator hands out.
    pub fn unmapped_page() -> usize {
        // SAFETY: an anonymous no-access mapping, leaked for the test process's lifetime.
        let p = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                4096,
                libc::PROT_NONE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        assert_ne!(p as isize, -1);
        p as usize
    }

    /// A `Gpu`, or None after printing the skip line (no loader or no suitable device).
    pub fn gpu_or_skip() -> Option<Gpu> {
        super::rootblock::FULL_ROOT_ADDRESS.set(true);
        match Gpu::open() {
            Ok(g) => Some(g),
            Err(e) => {
                println!("skipped: no Vulkan device ({e})");
                None
            }
        }
    }

    #[test]
    fn errors_display() {
        let e = VkError::Misaligned {
            value: 3,
            align: 4096,
        };
        assert!(e.to_string().contains("0x1000"));
    }
}

/// Writes the native stage blobs of one pipeline description (`<file>.pbin`) into `out`, one file
/// per stage named after it (`compute.bin`, `vertex.bin`, ...): what the disassembler reads.
pub fn stages_of(file: &std::path::Path, out: &std::path::Path) -> std::result::Result<usize, String> {
    let bytes = std::fs::read(file).map_err(|e| format!("{}: {e}", file.display()))?;
    let Some((pd, _rect, _formats)) = pdump::decode(&bytes) else {
        return Err(format!("{}: not a pipeline dump", file.display()));
    };
    std::fs::create_dir_all(out).map_err(|e| format!("{}: {e}", out.display()))?;
    for stage in &pd.stages {
        let path = out.join(format!("{}.bin", stage.name));
        std::fs::write(&path, &stage.bytes).map_err(|e| format!("{}: {e}", path.display()))?;
    }
    Ok(pd.stages.len())
}

/// Builds every pipeline description in `dir` into the driver's pipeline cache, without a title:
/// the offline prewarm for `nativ64-precompile <dir>` (the descriptions come from a run that had
/// `NATIV64_DUMP_PIPELINES=<dir>`). Prints the build statistics, including how many of the built
/// pipelines read their own code (`s_getpc`: the FSPX upscaler/frame-generation programs), and
/// saves the cache the game then starts warm from.
pub fn precompile(dir: &std::path::Path, on: ProgressFn) -> std::result::Result<usize, String> {
    precompile_serials(dir, None, on)
}

/// [`precompile`] over `only` when it is given: the warm worker builds its batch, so a driver
/// crash costs the batch's remainder, not the whole run.
pub fn precompile_serials(
    dir: &std::path::Path,
    only: Option<&[u32]>,
    on: ProgressFn,
) -> std::result::Result<usize, String> {
    // A description builds to completion on this thread: a driver crash then leaves the serial
    // it was building in the dump's `.current`, and the next run skips that one and goes on.
    // Deferred compiles would die on a worker after the loop had moved past the description.
    std::env::set_var("NATIV64_ASYNC_COMPILE", "0");
    if std::env::var_os("NATIV64_APP_ID").is_none() {
        eprintln!(
            "nativ64-precompile: NATIV64_APP_ID is not set: the cache goes to the default \
             `title` folder, which a title run (named by its exe) does not read"
        );
    }
    let mut gpu = Gpu::open().map_err(|e| format!("no GPU: {e}"))?;
    // Load the cache the title's runs use, so the pipelines built here join it (a rebuild
    // resumes: the ones already in it are hits).
    gpu.persist_pipelines();
    let mut draw = draw::DrawState::new(&gpu);
    let built = pdump::build_serials(&gpu, &mut draw, dir, only, on)?;
    pipeline::report_stats();
    gpu.save_pipeline_cache();
    Ok(built)
}

/// What [`precompile_shaders`] found and translated.
#[derive(Default, Debug)]
pub struct ShaderWarm {
    pub files: u64,
    pub containers: u64,
    /// Containers with an `ACCC` part: the console's own FSPX programs (the upscaler's compute
    /// passes among them).
    pub fspx: u64,
    /// Containers of a kind whose translation is not render-target dependent and was attempted
    /// (compute).
    pub compute: u64,
    pub translated: u64,
    /// Already in the shader cache.
    pub cached: u64,
    pub failed: u64,
    /// Containers whose translation needs the pipeline (render targets, link) and was skipped.
    pub skipped: u64,
    /// Failures per normalized reason (instruction offsets and filenames removed).
    pub reasons: std::collections::BTreeMap<String, u64>,
    /// The first failures, as `(what, error)`.
    pub errors: Vec<(String, String)>,
}

/// What a precompile has done so far, handed to the caller so it can render a progress display
/// (a fixed panel on a terminal) instead of the periodic log lines.
pub struct Progress<'a> {
    /// The phase: `"shaders"` (scanning and translating) or `"pipelines"` (building).
    pub phase: &'a str,
    /// Items done and the total when it is known up front (the shader scan counts its files
    /// first; the pipeline build counts its descriptions).
    pub done: u64,
    pub total: Option<u64>,
    /// Files scanned (shaders) or descriptions seen (pipelines).
    pub items: u64,
    pub translated: u64,
    /// Already in the cache: a resumed item, not new work.
    pub cached: u64,
    pub failed: u64,
    /// What is being worked on now (a file or a pipeline serial), empty when nothing.
    pub current: &'a str,
    pub elapsed: std::time::Duration,
}

/// The progress callback the precompile entry points call.
pub type ProgressFn<'a> = &'a mut dyn FnMut(&Progress);

/// A translation error with the offsets a corpus-wide tally should not split on: the failing
/// instruction's `+0x...`, the pipeline's ` at ...` and the chunk number are kept out of the key.
fn reason_key(why: &str) -> String {
    let mut out = String::new();
    let mut rest = why;
    while let Some(i) = rest.find(" at +0x") {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        // skip " at +0x..." up to the next space
        if let Some(j) = rest[1..].find(' ') {
            rest = &rest[1 + j..];
        } else {
            rest = "";
        }
    }
    out.push_str(rest);
    out.trim().to_string()
}

/// Scans the game files under `root` for DXBC shader containers and translates the compute ones
/// into the shader cache, without opening the title and without any memory dump: the console
/// program is in the game files themselves (raw `DXBC` containers in the executable and package
/// DLLs, and the ones the archives store whole). A later run finds them in the cache instead of
/// translating each at its first dispatch. Offline, a compute program's cache key is the same as
/// in the title (no render targets, no link), so the entry is a hit there; vertex/pixel programs
/// depend on the pipeline's targets and are left to the run that creates the pipeline.
///
/// `max_file` skips larger files (archives are tens of GiB); `limit` stops after that many
/// seconds. Requires the host GPU for its subgroup size and host capabilities (the translation's
/// cache key holds both), and `NATIV64_SHADER_CACHE` set or `1` for the default folder.
pub fn precompile_shaders(
    root: &std::path::Path,
    max_file: u64,
    limit: Option<std::time::Duration>,
    dump: Option<&std::path::Path>,
    on: ProgressFn,
) -> std::result::Result<ShaderWarm, String> {
    use std::io::{Read, Seek, SeekFrom};
    let gpu = Gpu::open().map_err(|e| format!("no GPU: {e}"))?;
    let host = gpu.host();
    let subgroup = gpu.subgroups.size;
    if !crate::shader::cache::enabled() {
        std::env::set_var("NATIV64_SHADER_CACHE", "1");
    }
    let began = std::time::Instant::now();
    // The scan's progress needs a total: count the files first (a metadata walk, no reads).
    let mut total = 0u64;
    {
        let mut stack = vec![root.to_path_buf()];
        while let Some(dir) = stack.pop() {
            let Ok(rd) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in rd.flatten() {
                let Ok(meta) = entry.metadata() else { continue };
                if meta.is_dir() {
                    stack.push(entry.path());
                } else if meta.is_file() && meta.len() <= max_file {
                    total += 1;
                }
            }
        }
    }
    let mut next_report = std::time::Instant::now();
    // At most every 200 ms: the scan spends minutes inside one archive, so the report is
    // emitted per chunk too, not only per file.
    let mut tick = |w: &ShaderWarm, current: &str| {
        let now = std::time::Instant::now();
        if now < next_report {
            return;
        }
        next_report = now + std::time::Duration::from_millis(200);
        on(&Progress {
            phase: "shaders",
            done: w.files,
            total: Some(total),
            items: w.containers,
            translated: w.translated,
            cached: w.cached,
            failed: w.failed,
            current,
            elapsed: began.elapsed(),
        });
    };
    let mut w = ShaderWarm::default();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in rd.flatten() {
            if limit.is_some_and(|l| began.elapsed() >= l) {
                return Ok(w);
            }
            tick(&w, "");
            let path = entry.path();
            let Ok(meta) = entry.metadata() else { continue };
            if meta.is_dir() {
                stack.push(path);
                continue;
            }
            if !meta.is_file() || meta.len() > max_file {
                continue;
            }
            w.files += 1;
            let Ok(mut f) = std::fs::File::open(&path) else {
                continue;
            };
            let name = path.to_string_lossy();
            // Read in chunks with an overlap a container cannot exceed: a shader blob is far
            // smaller than this, so every magic at a chunk's start has its whole container.
            const CHUNK: u64 = 64 << 20;
            const OVERLAP: u64 = 8 << 20;
            let mut at = 0u64;
            while at < meta.len() {
                let want = (meta.len() - at).min(CHUNK + OVERLAP) as usize;
                let mut chunk = vec![0u8; want];
                if f.seek(SeekFrom::Start(at)).is_err() {
                    break;
                }
                let Ok(read) = f.read(&mut chunk) else { break };
                chunk.truncate(read);
                tick(&w, &name);
                let mut pos = 0;
                while let Some(off) = find_magic(&chunk[pos..], b"DXBC") {
                    let start = pos + off;
                    // The container's own bytes: read from the magic with a generous cap; the
                    // chunk may end inside it.
                    let mut bytes = chunk[start..].to_vec();
                    if bytes.len() < 1 << 20 {
                        let mut more = vec![0u8; (1 << 20) - bytes.len()];
                        if let Ok(n) = f.read(&mut more) {
                            bytes.extend_from_slice(&more[..n]);
                        }
                    }
                    let Ok(parsed) = crate::shader::parse(&bytes) else {
                        pos = start + 4;
                        continue;
                    };
                    // The container's real length: parse succeeded, so cut the read-ahead.
                    let len = match crate::shader::container::Container::parse(&bytes) {
                        Ok(c) => c.total_size.min(bytes.len()),
                        Err(_) => bytes.len(),
                    };
                    let bytes = &bytes[..len];
                    w.containers += 1;
                    if parsed.parts.iter().any(|(fourcc, _)| fourcc == b"ACCC") {
                        w.fspx += 1;
                    }
                    if !matches!(parsed.kind, crate::shader::container::ProgramKind::Compute) {
                        w.skipped += 1;
                        pos = start + 4;
                        continue;
                    }
                    w.compute += 1;
                    if let Some(dir) = dump {
                        // A compute pipeline's description is the program alone: no root
                        // signature model (the shader's own bindings are the layout), no render
                        // targets, no link. The serial is the program's hash, so a rerun writes
                        // the same file and the build ledger (`done.txt`) lines up.
                        let serial = crate::shader::fnv1a64(bytes) as u32;
                        let pd = crate::d3d12::pipeline::PipelineData::for_precompile(
                            u64::from(serial),
                            None,
                            vec![crate::d3d12::pipeline::Stage {
                                name: "compute",
                                bytes: std::sync::Arc::from(bytes),
                            }],
                            None,
                        );
                        pdump::dump(dir, &pd, false, &[]);
                    }
                    let (hits, misses) = crate::shader::cache::counts();
                    match crate::shader::cache::translate_stage(
                        bytes,
                        &parsed,
                        &[],
                        None,
                        subgroup,
                        host,
                    ) {
                        Ok(_) => {
                            if crate::shader::cache::counts() == (hits, misses) {
                                w.cached += 1;
                            } else if crate::shader::cache::counts().1 > misses {
                                w.translated += 1;
                            } else {
                                w.cached += 1;
                            }
                        }
                        Err(e) => {
                            w.failed += 1;
                            *w.reasons.entry(reason_key(&e.to_string())).or_default() += 1;
                            if w.errors.len() < 8 {
                                w.errors.push((
                                    format!("{}@{}", path.display(), at + start as u64),
                                    e.to_string(),
                                ));
                            }
                        }
                    }
                    pos = start + 4;
                }
                let advance = CHUNK.min(meta.len() - at);
                if advance == 0 {
                    break;
                }
                at += advance;
            }
        }
    }
    eprintln!(
        "nativ64-precompile: shaders: {} file(s), {} container(s) ({} FSPX/ACCC); compute {}: {} translated, {} cached, {} failed, {} skipped (pipeline-dependent stage)",
        w.files, w.containers, w.fspx, w.compute, w.translated, w.cached, w.failed, w.skipped
    );
    for (what, why) in &w.errors {
        eprintln!("nativ64-precompile: {what}: {why}");
    }
    let mut by_count: Vec<(&String, &u64)> = w.reasons.iter().collect();
    by_count.sort_by(|a, b| b.1.cmp(a.1));
    for (why, n) in by_count.iter().take(30) {
        eprintln!("nativ64-precompile: {n:6} skipped: {why}");
    }
    Ok(w)
}

/// The first occurrence of `needle` in `hay`.
fn find_magic(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}
