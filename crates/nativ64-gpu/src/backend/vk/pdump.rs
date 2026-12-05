//! Pipeline dumps and the offline precompile: the title records each pipeline description it
//! creates (`NATIV64_DUMP_PIPELINES=<dir>`), and `nativ64-precompile <dir>` builds all of them
//! into the driver's pipeline cache **without opening the title**, so every later run finds a
//! warm cache - the shader/pipeline warm-up.
//!
//! The dump holds everything `build()` reads from a description (stages' bytecode, fixed-function
//! state, the root signature model), in a small binary format that only this tool pair knows.

use super::Gpu;
use crate::d3d12::pipeline::{GraphicsState, InputElement, PipelineData, Stage};
use crate::d3d12::rootsig::{Binding, Parameter, Range, RootSignature, StaticSampler};
use std::path::Path;

const MAGIC: &[u8; 8] = b"N64PIPE1";

/// Bytes written for one pipeline: `serial`, `rect`, the varied target formats, then the
/// description.
pub fn encode(pd: &PipelineData, rect: bool, formats: &[u32]) -> Vec<u8> {
    let mut w = Writer::default();
    w.bytes(MAGIC);
    w.u64(pd.serial);
    w.u8(u8::from(rect));
    w.u32s(formats);
    match &pd.root {
        None => w.u8(0),
        Some(r) => {
            w.u8(1);
            w.u32(r.version);
            w.u32(r.flags);
            w.u32(r.parameters.len() as u32);
            for p in &r.parameters {
                w.u32(p.visibility);
                match &p.binding {
                    Binding::Table(ranges) => {
                        w.u8(0);
                        w.u32(ranges.len() as u32);
                        for x in ranges {
                            w.u32(x.kind);
                            w.u32(x.count);
                            w.u32(x.base_register);
                            w.u32(x.space);
                            w.u32(x.flags);
                            w.u32(x.offset);
                        }
                    }
                    Binding::Constants {
                        register,
                        space,
                        count,
                    } => {
                        w.u8(1);
                        w.u32(*register);
                        w.u32(*space);
                        w.u32(*count);
                    }
                    Binding::Descriptor {
                        kind,
                        register,
                        space,
                        flags,
                    } => {
                        w.u8(2);
                        w.u32(*kind);
                        w.u32(*register);
                        w.u32(*space);
                        w.u32(*flags);
                    }
                }
            }
            w.u32(r.samplers.len() as u32);
            for s in &r.samplers {
                for x in s.words {
                    w.u32(x);
                }
                w.u32(s.flags);
            }
        }
    }
    w.u32(pd.stages.len() as u32);
    for st in &pd.stages {
        w.name(st.name);
        w.bytes(&st.bytes);
    }
    match &pd.graphics {
        None => w.u8(0),
        Some(g) => {
            w.u8(1);
            w.u32s(&g.target_formats);
            w.u32(g.depth_format);
            w.u32(g.topology_type);
            w.u32(g.sample_count);
            w.u32(g.sample_quality);
            w.u32(g.input_layout.len() as u32);
            for e in &g.input_layout {
                w.name(&e.name);
                w.u32(e.index);
                w.u32(e.format);
                w.u32(e.slot);
                w.u32(e.offset);
                w.u32(e.class);
                w.u32(e.step_rate);
            }
            w.u8(u8::from(g.stream));
            w.bytes(&g.raw);
        }
    }
    w.done
}

/// The description `encode` wrote, or None for a file that is not one.
pub fn decode(bytes: &[u8]) -> Option<(PipelineData, bool, Vec<u32>)> {
    let mut r = Reader { bytes, at: 0 };
    if r.bytes()? != MAGIC {
        return None;
    }
    let serial = r.u64()?;
    let rect = r.u8()? != 0;
    let formats = r.u32s()?;
    let root = if r.u8()? != 0 {
        let version = r.u32()?;
        let flags = r.u32()?;
        let mut parameters = Vec::new();
        for _ in 0..r.u32()? {
            let visibility = r.u32()?;
            let binding = match r.u8()? {
                0 => {
                    let mut ranges = Vec::new();
                    for _ in 0..r.u32()? {
                        ranges.push(Range {
                            kind: r.u32()?,
                            count: r.u32()?,
                            base_register: r.u32()?,
                            space: r.u32()?,
                            flags: r.u32()?,
                            offset: r.u32()?,
                        });
                    }
                    Binding::Table(ranges)
                }
                1 => Binding::Constants {
                    register: r.u32()?,
                    space: r.u32()?,
                    count: r.u32()?,
                },
                2 => Binding::Descriptor {
                    kind: r.u32()?,
                    register: r.u32()?,
                    space: r.u32()?,
                    flags: r.u32()?,
                },
                _ => return None,
            };
            parameters.push(Parameter {
                visibility,
                binding,
            });
        }
        let mut samplers = Vec::new();
        for _ in 0..r.u32()? {
            let mut words = [0u32; 13];
            for x in &mut words {
                *x = r.u32()?;
            }
            samplers.push(StaticSampler {
                words,
                flags: r.u32()?,
            });
        }
        Some(RootSignature {
            version,
            parameters,
            samplers,
            flags,
        })
    } else {
        None
    };
    let mut stages = Vec::new();
    for _ in 0..r.u32()? {
        let name = r.name()?;
        let bytes = r.bytes()?.to_vec();
        // the graphics description's five stage names (build() still refuses the ones it does
        // not translate, so a geometry pipeline dumps and comes back as a failed build)
        let name = match name.as_str() {
            "vertex" => "vertex",
            "pixel" => "pixel",
            "mesh" => "mesh",
            "compute" => "compute",
            "geometry" => "geometry",
            "hull" => "hull",
            "domain" => "domain",
            _ => return None,
        };
        stages.push(Stage {
            name,
            bytes: bytes.into(),
        });
    }
    let graphics = if r.u8()? != 0 {
        let target_formats = r.u32s()?;
        let depth_format = r.u32()?;
        let topology_type = r.u32()?;
        let sample_count = r.u32()?;
        let sample_quality = r.u32()?;
        let mut input_layout = Vec::new();
        for _ in 0..r.u32()? {
            input_layout.push(InputElement {
                name: r.name()?,
                index: r.u32()?,
                format: r.u32()?,
                slot: r.u32()?,
                offset: r.u32()?,
                class: r.u32()?,
                step_rate: r.u32()?,
            });
        }
        let stream = r.u8()? != 0;
        let raw = r.bytes()?.to_vec();
        Some(GraphicsState {
            target_formats,
            depth_format,
            topology_type,
            sample_count,
            sample_quality,
            input_layout,
            stream,
            raw,
        })
    } else {
        None
    };
    let pd = PipelineData::for_precompile(serial, root, stages, graphics);
    Some((pd, rect, formats))
}

/// `NATIV64_DUMP_PIPELINES=<dir>`: writes the description of a pipeline about to be built.
pub fn dump(dir: &Path, pd: &PipelineData, rect: bool, formats: &[u32]) {
    let _ = std::fs::create_dir_all(dir);
    let _ = std::fs::write(
        dir.join(format!("{:010}.pbin", pd.serial)),
        encode(pd, rect, formats),
    );
}

/// Builds every dumped pipeline into the driver's pipeline cache. Called by
/// `nativ64-precompile` through `VkBackend::precompile`; the GPU is opened and the cache saved by
/// the caller.
pub fn build_all(
    gpu: &Gpu,
    draw: &mut super::draw::DrawState<'_>,
    dir: &Path,
    on: super::ProgressFn,
) -> Result<usize, String> {
    build_serials(gpu, draw, dir, None, on)
}

/// The serials a ledger file lists, one per line.
fn read_serials(path: &Path) -> std::collections::BTreeSet<u32> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.trim().parse().ok())
        .collect()
}

/// Adds one serial to a ledger file.
fn append_serial(path: &Path, serial: u32) {
    append_line(path, &serial.to_string());
}

/// Appends one line to a ledger file.
fn append_line(path: &Path, line: &str) {
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(f, "{line}");
    }
}

/// A line the prewarm parent reads as progress: it counts a silence longer than its limit as a
/// hang, and the item the child last named is the one it was on.
fn report(line: &str) {
    use std::io::Write;
    let mut out = std::io::stdout();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

/// [`build_all`] over `only` when it is given (the warm worker builds its batch), skipping what
/// `done.txt` and `crashed.txt` already hold: a resumed run does not redo a description the
/// driver cache has, nor one the driver's compiler dies on.
pub fn build_serials(
    gpu: &Gpu,
    draw: &mut super::draw::DrawState<'_>,
    dir: &Path,
    only: Option<&[u32]>,
    on: super::ProgressFn,
) -> Result<usize, String> {
    let entries = std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let mut files: Vec<std::path::PathBuf> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "pbin"))
        .collect();
    files.sort();
    // What a run built (`done.txt`) is in the driver cache: a resumed run leaves it alone.
    let built_ledger = dir.join("done.txt");
    let done = read_serials(&built_ledger);
    if let Some(only) = only {
        files.retain(|f| {
            f.file_stem()
                .and_then(|s| s.to_str())
                .and_then(|s| s.parse::<u32>().ok())
                .is_some_and(|s| only.contains(&s))
        });
    }
    // A build that kills the driver leaves the serial it was building in `.current`: the next
    // run moves it to `crashed.txt` and skips it, so one description cannot stall the prewarm.
    let ledger = dir.join("crashed.txt");
    let mut crashed: std::collections::BTreeSet<u32> = std::fs::read_to_string(&ledger)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.trim().parse().ok())
        .collect();
    let current = dir.join(".current");
    if let Ok(s) = std::fs::read_to_string(&current) {
        if let Ok(serial) = s.trim().parse::<u32>() {
            if crashed.insert(serial) {
                let list: String = crashed.iter().map(|s| format!("{s}\n")).collect();
                let _ = std::fs::write(&ledger, list);
            }
        }
        let _ = std::fs::remove_file(&current);
    }
    if draw.bindless().is_none() {
        return Err("no bindless descriptor set".into());
    }
    let began = std::time::Instant::now();
    let total = files.len() as u64;
    let mut built = 0usize;
    let mut failed = 0usize;
    for (index, file) in files.into_iter().enumerate() {
        on(&super::Progress {
            phase: "pipelines",
            done: index as u64 + 1,
            total: Some(total),
            items: total,
            translated: built as u64,
            cached: 0,
            failed: failed as u64,
            current: file.file_name().and_then(|n| n.to_str()).unwrap_or(""),
            elapsed: began.elapsed(),
        });
        let Ok(bytes) = std::fs::read(&file) else {
            continue;
        };
        let serial: u32 = file
            .file_stem()
            .and_then(|s| s.to_str())
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        if crashed.contains(&serial) || done.contains(&serial) {
            continue;
        }
        let _ = std::fs::write(&current, serial.to_string());
        // The prewarm parent reads these lines: silence past its limit is a hang, and the line
        // it last saw names the description that was in flight.
        let item = std::time::Instant::now();
        report(&format!("at {serial}"));
        let Some((pd, rect, formats)) = decode(&bytes) else {
            eprintln!(
                "nativ64-precompile: {} is not a pipeline dump",
                file.display()
            );
            continue;
        };
        let Some(Some(bl)) = draw.bindless.as_mut() else {
            return Err("no bindless descriptor set".into());
        };
        let outcome = draw
            .pipelines
            .get(bl, &mut draw.samplers, &pd, rect, &formats);
        let ok = match outcome {
            super::pipeline::Outcome::Built(_) => {
                built += 1;
                append_serial(&built_ledger, serial);
                true
            }
            super::pipeline::Outcome::Pending(_) => false,
            super::pipeline::Outcome::Failed(w) => {
                failed += 1;
                // A refusal is what this translator cannot say about the program; it is written
                // down for the report, and the next run tries it again (a fix may change it).
                append_line(&dir.join("refused.txt"), &format!("{serial} {w}"));
                eprintln!("nativ64-precompile: pipeline {}: {w}", pd.serial);
                false
            }
        };
        report(&format!(
            "made {serial} {} {}",
            item.elapsed().as_millis(),
            u8::from(ok)
        ));
        let _ = std::fs::remove_file(&current);
    }
    eprintln!(
        "nativ64-precompile: {built} pipeline(s) built, {failed} failed, {} skipped (crashed earlier), from {}",
        crashed.len(),
        dir.display()
    );
    let _ = gpu;
    Ok(built)
}

#[derive(Default)]
struct Writer {
    done: Vec<u8>,
}

impl Writer {
    fn bytes(&mut self, b: &[u8]) {
        self.u32(b.len() as u32);
        self.done.extend_from_slice(b);
    }
    fn name(&mut self, s: &str) {
        self.bytes(s.as_bytes());
    }
    fn u8(&mut self, v: u8) {
        self.done.push(v);
    }
    fn u32(&mut self, v: u32) {
        self.done.extend_from_slice(&v.to_le_bytes());
    }
    fn u32s(&mut self, v: &[u32]) {
        self.u32(v.len() as u32);
        for x in v {
            self.u32(*x);
        }
    }
    fn u64(&mut self, v: u64) {
        self.done.extend_from_slice(&v.to_le_bytes());
    }
}

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let s = self.bytes.get(self.at..self.at + n)?;
        self.at += n;
        Some(s)
    }
    fn u8(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }
    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }
    fn u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }
    fn u32s(&mut self) -> Option<Vec<u32>> {
        let n = self.u32()? as usize;
        (0..n).map(|_| self.u32()).collect()
    }
    fn bytes(&mut self) -> Option<&'a [u8]> {
        let n = self.u32()? as usize;
        self.take(n)
    }
    fn name(&mut self) -> Option<String> {
        Some(String::from_utf8_lossy(self.bytes()?).into_owned())
    }
}
