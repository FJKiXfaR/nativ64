//! On-disk cache of translated shaders (`NATIV64_SHADER_CACHE=<dir>`, `1` for the default
//! `$XDG_CACHE_HOME/nativ64/shaders`): the translation from the console bytecode to SPIR-V is
//! the part the driver's pipeline cache cannot save, and it is what a title pays at the first
//! use of each of its thousands of pipelines. A cached entry is keyed by the stage bytecode,
//! what the translation is told about the pipeline (target formats, the host's subgroup size,
//! whether a link is passed) and the translator revision below, so a changed translator never
//! serves an old translation.
//!
//! The cache is off unless the variable is set: a normal run must not pay for it, and the shader
//! test corpus must not write thousands of files. `nativ64-precompile` and the game launcher set
//! it, so the first in-game use of a pipeline is a read of a few kilobytes.
//!
//! The entry is our own encoding of [`Translated`] and its samplers; a field added to either must
//! be added to `encode`/`decode` and the format version bumped.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use super::container::ProgramKind;
use super::io::{self, Link, StageError};
use super::resource::{PointerForm, RootPointer, SamplerDesc, Translated};
use super::spirv::Host;
use super::ParsedShader;

const MAGIC: &[u8; 8] = b"N64SHDR1";
/// The entry format. Bump with any field added to the encoding below.
const FORMAT: u32 = 3;
/// Bump whenever the translator's output changes for the same input (any change under
/// `shader/io.rs`, `shader/spirv/`, `shader/structure/` or `shader/gfx10.rs`). A stale entry is
/// then simply not found.
const TRANSLATOR_REVISION: u32 = 5;

/// `NATIV64_SHADER_CACHE_LOG=1`: print each lookup's hit/miss and the time it took.
fn log_lookups() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("NATIV64_SHADER_CACHE_LOG").is_some())
}

static HITS: AtomicU64 = AtomicU64::new(0);
static MISSES: AtomicU64 = AtomicU64::new(0);

/// Translations found in the cache and made since the start (offline prewarm counts them).
pub(crate) fn counts() -> (u64, u64) {
    (HITS.load(Ordering::Relaxed), MISSES.load(Ordering::Relaxed))
}

/// The directory entries live in, or `None` when the cache is off.
fn dir() -> Option<PathBuf> {
    match std::env::var_os("NATIV64_SHADER_CACHE") {
        None => None,
        Some(v) if v == "0" || v == "off" => None,
        Some(v) if v.is_empty() || v == "1" || v == "default" => {
            let base = std::env::var_os("XDG_CACHE_HOME")
                .map(PathBuf::from)
                .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
                .unwrap_or_else(|| PathBuf::from("/tmp"));
            Some(base.join("nativ64").join("shaders"))
        }
        Some(v) => Some(PathBuf::from(v)),
    }
}

/// Whether translations are being cached (the variable is set).
pub fn enabled() -> bool {
    dir().is_some()
}

fn eat(h: &mut u64, bytes: &[u8]) {
    for &b in bytes {
        *h ^= u64::from(b);
        *h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
}

/// The cache key of one translation: a 64-bit FNV-1a over every input the translator sees.
fn key(parts: &[&[u8]], kind: ProgramKind, targets: &[u32], subgroup: u32, host: Host) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    eat(&mut h, &FORMAT.to_le_bytes());
    eat(&mut h, &TRANSLATOR_REVISION.to_le_bytes());
    let kind_id: u16 = match kind {
        ProgramKind::Pixel => 0,
        ProgramKind::Vertex => 1,
        ProgramKind::Geometry => 2,
        ProgramKind::Hull => 3,
        ProgramKind::Domain => 4,
        ProgramKind::Compute => 5,
        ProgramKind::Mesh => 6,
        ProgramKind::Amplification => 7,
        ProgramKind::Other(v) => 0x8000 | (v & 0x7fff),
    };
    eat(&mut h, &kind_id.to_le_bytes());
    eat(&mut h, &[u8::from(host.image_int64)]);
    for part in parts {
        eat(&mut h, &(part.len() as u64).to_le_bytes());
        eat(&mut h, part);
    }
    eat(&mut h, &(targets.len() as u64).to_le_bytes());
    for t in targets {
        eat(&mut h, &t.to_le_bytes());
    }
    eat(&mut h, &subgroup.to_le_bytes());
    h
}

fn put_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn encode_stage(translated: &Translated, out: &mut Vec<u8>) {
    put_u32(out, translated.words.len() as u32);
    for w in &translated.words {
        put_u32(out, *w);
    }
    put_u32(out, translated.samplers.len() as u32);
    for s in &translated.samplers {
        out.extend_from_slice(&s.address);
        out.extend_from_slice(&[
            s.mag_filter,
            s.min_filter,
            s.mip_filter,
            s.aniso_log2,
            s.compare,
            s.reduction,
        ]);
        out.extend_from_slice(&s.lod_bias.to_le_bytes());
        out.extend_from_slice(&s.min_lod.to_le_bytes());
        out.extend_from_slice(&s.max_lod.to_le_bytes());
        out.push(s.border);
        out.push(u8::from(s.depth));
    }
    put_u32(out, translated.pointers.len() as u32);
    for p in &translated.pointers {
        let (kind, low) = match p.form {
            PointerForm::Pair => (0u8, 0u8),
            PointerForm::Page(low) => (1, low),
        };
        out.extend([p.dword, kind, low]);
        put_u32(out, p.len);
    }
    let flags = u8::from(translated.images)
        | u8::from(translated.storage_images) << 1
        | u8::from(translated.memory_addresses) << 2
        | u8::from(translated.code) << 3;
    out.push(flags);
}

/// Reads one stage back; the reader is checked against the entry's end by the caller.
fn decode_stage(data: &[u8], at: &mut usize) -> Option<Translated> {
    let take_u32 = |at: &mut usize| -> Option<u32> {
        let end = *at + 4;
        let v = u32::from_le_bytes(data.get(*at..end)?.try_into().ok()?);
        *at = end;
        Some(v)
    };
    let count = take_u32(at)? as usize;
    let bytes = count.checked_mul(4)?;
    let end = *at + bytes;
    let slice = data.get(*at..end)?;
    let mut words = Vec::with_capacity(count);
    for chunk in slice.as_chunks::<4>().0 {
        words.push(u32::from_le_bytes(*chunk));
    }
    *at = end;
    let samplers_len = take_u32(at)? as usize;
    let mut samplers = Vec::with_capacity(samplers_len);
    for _ in 0..samplers_len {
        let address: [u8; 3] = data.get(*at..*at + 3)?.try_into().ok()?;
        *at += 3;
        let fields = data.get(*at..*at + 6)?;
        *at += 6;
        let lod_bias = i16::from_le_bytes(data.get(*at..*at + 2)?.try_into().ok()?);
        *at += 2;
        let min_lod = u16::from_le_bytes(data.get(*at..*at + 2)?.try_into().ok()?);
        *at += 2;
        let max_lod = u16::from_le_bytes(data.get(*at..*at + 2)?.try_into().ok()?);
        *at += 2;
        let border = *data.get(*at)?;
        let depth = *data.get(*at + 1)? != 0;
        *at += 2;
        samplers.push(SamplerDesc {
            address,
            mag_filter: fields[0],
            min_filter: fields[1],
            mip_filter: fields[2],
            aniso_log2: fields[3],
            compare: fields[4],
            reduction: fields[5],
            lod_bias,
            min_lod,
            max_lod,
            border,
            depth,
        });
    }
    let pointer_count = take_u32(at)? as usize;
    let mut pointers = Vec::with_capacity(pointer_count);
    for _ in 0..pointer_count {
        let [dword, kind, low]: [u8; 3] = data.get(*at..*at + 3)?.try_into().ok()?;
        *at += 3;
        let len = take_u32(at)?;
        let form = match kind {
            0 => PointerForm::Pair,
            1 => PointerForm::Page(low),
            _ => return None,
        };
        pointers.push(RootPointer { dword, form, len });
    }
    let flags = *data.get(*at)?;
    *at += 1;
    Some(Translated {
        words,
        samplers,
        images: flags & 1 != 0,
        storage_images: flags & 2 != 0,
        memory_addresses: flags & 4 != 0,
        code: flags & 8 != 0,
        pointers,
        full_subgroups: 0,
    })
}

fn store(path: &PathBuf, entries: &[&Translated]) {
    let Some(parent) = path.parent() else { return };
    let _ = std::fs::create_dir_all(parent);
    let mut out = Vec::new();
    out.extend_from_slice(MAGIC);
    put_u32(&mut out, FORMAT);
    put_u32(&mut out, entries.len() as u32);
    for entry in entries {
        encode_stage(entry, &mut out);
    }
    // Write a temporary file and rename it: a run killed mid-write leaves the old entry.
    let tmp = path.with_extension("tmp");
    if std::fs::write(&tmp, &out).is_ok() {
        let _ = std::fs::rename(&tmp, path);
    }
}

fn load(path: &PathBuf, want: usize) -> Option<Vec<Translated>> {
    let data = std::fs::read(path).ok()?;
    if data.get(..8)? != MAGIC {
        return None;
    }
    let mut at = 8;
    let format = u32::from_le_bytes(data.get(at..at + 4)?.try_into().ok()?);
    at += 4;
    if format != FORMAT {
        return None;
    }
    let count = u32::from_le_bytes(data.get(at..at + 4)?.try_into().ok()?) as usize;
    at += 4;
    if count != want {
        return None;
    }
    let mut entries = Vec::with_capacity(count);
    for _ in 0..count {
        entries.push(decode_stage(&data, &mut at)?);
    }
    (at == data.len()).then_some(entries)
}

/// [`io::translate_stage`] through the cache.
pub fn translate_stage(
    bytes: &[u8],
    p: &ParsedShader,
    targets: &[u32],
    link: Option<&Link>,
    subgroup: u32,
    host: Host,
) -> Result<Translated, StageError> {
    let Some(dir) = dir() else {
        return io::translate_stage_on(p, targets, link, subgroup, host);
    };
    let linked = [u8::from(link.is_some())];
    let h = key(&[bytes, &linked], p.kind, targets, subgroup, host);
    let path = dir.join(format!("{h:016x}.bin"));
    let t = std::time::Instant::now();
    if let Some(mut entries) = load(&path, 1) {
        HITS.fetch_add(1, Ordering::Relaxed);
        if log_lookups() {
            eprintln!(
                "nativ64-gpu: shader cache hit {h:016x} in {:.3} ms",
                t.elapsed().as_secs_f64() * 1e3
            );
        }
        return Ok(entries.remove(0));
    }
    let translated = io::translate_stage_on(p, targets, link, subgroup, host)?;
    store(&path, &[&translated]);
    MISSES.fetch_add(1, Ordering::Relaxed);
    if log_lookups() {
        eprintln!(
            "nativ64-gpu: shader cache miss {h:016x} translated in {:.3} ms",
            t.elapsed().as_secs_f64() * 1e3
        );
    }
    Ok(translated)
}

/// [`io::translate_pair`] through the cache.
#[allow(clippy::too_many_arguments)]
pub fn translate_pair(
    vs_bytes: &[u8],
    ps_bytes: &[u8],
    vs: &ParsedShader,
    ps: &ParsedShader,
    targets: &[u32],
    subgroup: u32,
    host: Host,
    dual_source: bool,
) -> Result<(Translated, Translated), StageError> {
    let Some(dir) = dir() else {
        return io::translate_pair_on(vs, ps, targets, subgroup, host, dual_source);
    };
    let h = key(
        &[vs_bytes, ps_bytes, &[1, u8::from(dual_source)]],
        ProgramKind::Vertex,
        targets,
        subgroup,
        host,
    );
    let path = dir.join(format!("{h:016x}.bin"));
    if let Some(mut entries) = load(&path, 2) {
        HITS.fetch_add(1, Ordering::Relaxed);
        let second = entries.pop().expect("two entries were read");
        let first = entries.pop().expect("two entries were read");
        return Ok((first, second));
    }
    let (a, b) = io::translate_pair_on(vs, ps, targets, subgroup, host, dual_source)?;
    store(&path, &[&a, &b]);
    MISSES.fetch_add(1, Ordering::Relaxed);
    Ok((a, b))
}

/// Prints the hit/miss line (once) at the end of a run that had the cache on.
pub fn summary() {
    if !enabled() {
        return;
    }
    let hits = HITS.load(Ordering::Relaxed);
    let misses = MISSES.load(Ordering::Relaxed);
    if hits + misses > 0 {
        eprintln!("nativ64-gpu: shader cache: {hits} hit(s), {misses} miss(es)");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Translated {
        Translated {
            words: vec![0x0723_0223, 1, 2, 3, 4, 5],
            samplers: vec![SamplerDesc {
                address: [0, 3, 6],
                mag_filter: 1,
                min_filter: 2,
                mip_filter: 1,
                aniso_log2: 3,
                compare: 4,
                reduction: 2,
                lod_bias: -12,
                min_lod: 100,
                max_lod: 4000,
                border: 2,
                depth: true,
            }],
            images: true,
            storage_images: false,
            memory_addresses: true,
            code: true,
            pointers: Vec::new(),
            full_subgroups: 0,
        }
    }

    #[test]
    fn entries_round_trip() {
        let dir = std::env::temp_dir().join(format!(
            "nativ64-shader-cache-test-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("test.bin");
        let a = sample();
        let b = Translated {
            words: vec![9, 8, 7],
            samplers: Vec::new(),
            images: false,
            storage_images: true,
            memory_addresses: false,
            code: false,
            pointers: Vec::new(),
            full_subgroups: 0,
        };
        store(&path, &[&a, &b]);
        let entries = load(&path, 2).expect("two entries");
        assert_eq!(entries[0].words, a.words);
        assert_eq!(entries[0].samplers.len(), 1);
        let s = &entries[0].samplers[0];
        assert_eq!(
            (s.address, s.mag_filter, s.min_filter, s.mip_filter),
            ([0, 3, 6], 1, 2, 1)
        );
        assert_eq!((s.aniso_log2, s.compare, s.reduction), (3, 4, 2));
        assert_eq!((s.lod_bias, s.min_lod, s.max_lod), (-12, 100, 4000));
        assert_eq!((s.border, s.depth), (2, true));
        assert!(entries[0].images && !entries[0].storage_images && entries[0].memory_addresses);
        assert!(entries[0].code && !entries[1].code);
        assert_eq!(entries[1].words, b.words);
        assert!(entries[1].samplers.is_empty());
        assert!(!entries[1].images && entries[1].storage_images);
        // a truncated or foreign file is not an entry
        let short = path.with_extension("short");
        std::fs::write(&short, b"nope").unwrap();
        assert!(load(&short, 2).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn keys_separate_the_inputs() {
        assert_ne!(
            key(&[b"aa"], ProgramKind::Vertex, &[], 32, Host::default()),
            key(&[b"ab"], ProgramKind::Vertex, &[], 32, Host::default())
        );
        assert_ne!(
            key(&[b"aa"], ProgramKind::Vertex, &[], 32, Host::default()),
            key(&[b"aa"], ProgramKind::Pixel, &[], 32, Host::default())
        );
        assert_ne!(
            key(&[b"aa"], ProgramKind::Vertex, &[1], 32, Host::default()),
            key(&[b"aa"], ProgramKind::Vertex, &[], 32, Host::default())
        );
        assert_ne!(
            key(&[b"aa"], ProgramKind::Vertex, &[], 32, Host::default()),
            key(&[b"aa"], ProgramKind::Vertex, &[], 64, Host::default())
        );
        assert_eq!(
            key(&[b"aa"], ProgramKind::Vertex, &[1, 2], 32, Host::default()),
            key(&[b"aa"], ProgramKind::Vertex, &[1, 2], 32, Host::default())
        );
    }
}
