//! GPU-hang bisection switches: leave pipelines out of a run by serial, stage, shader bytes or
//! description fingerprint, and name every created pipeline with its fingerprint.
//!
//! A pipeline serial is unique only within a run, so a serial list read from one run can miss
//! every pipeline of the next. A stage kind, a shader's bytes and (for a fixed description) the
//! fingerprint do not move, which is what the other three switches use.

use crate::d3d12::pipeline::PipelineData;

/// The fingerprint of a pipeline's description: every stage's name and bytecode, the graphics
/// state, the varied target formats, the serial and the rectangle-list flag.
pub fn fingerprint(pd: &PipelineData, rect: bool, formats: &[u32]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    let mut eat = |bytes: &[u8]| {
        for &b in bytes {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
    };
    for st in &pd.stages {
        eat(st.name.as_bytes());
        eat(&st.bytes);
    }
    if let Some(g) = &pd.graphics {
        eat(&g.raw);
        for f in &g.target_formats {
            eat(&f.to_le_bytes());
        }
    }
    eat(&pd.serial.to_le_bytes());
    eat(&[u8::from(rect)]);
    for f in formats {
        eat(&f.to_le_bytes());
    }
    h
}

fn list(name: &str) -> &'static [String] {
    static PIPELINE: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    static STAGE: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    static SHADER: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    static FINGERPRINT: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    let cell = match name {
        "NATIV64_SKIP_PIPELINE" => &PIPELINE,
        "NATIV64_SKIP_STAGE" => &STAGE,
        "NATIV64_SKIP_SHADER" => &SHADER,
        _ => &FINGERPRINT,
    };
    cell.get_or_init(|| {
        std::env::var(name)
            .ok()
            .map(|v| {
                v.split(',')
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default()
    })
}

/// Whether `NATIV64_LOG_FINGERPRINTS` asks every created pipeline to be named with its
/// description hash.
pub fn log_fingerprints() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("NATIV64_LOG_FINGERPRINTS").is_some())
}

/// Why this pipeline must not be replayed, or None to build it normally.
pub fn reason(pd: &PipelineData, rect: bool, formats: &[u32], fingerprint: u64) -> Option<String> {
    let serial = pd.serial.to_string();
    if list("NATIV64_SKIP_PIPELINE").contains(&serial) {
        return Some(format!("skipped (NATIV64_SKIP_PIPELINE names {serial})"));
    }
    let stages = list("NATIV64_SKIP_STAGE");
    if let Some(stage) = pd
        .stages
        .iter()
        .find(|st| stages.iter().any(|w| *w == st.name.to_ascii_lowercase()))
    {
        return Some(format!("skipped (NATIV64_SKIP_STAGE names {})", stage.name));
    }
    let shaders = list("NATIV64_SKIP_SHADER");
    if let Some(stage) = pd.stages.iter().find(|st| {
        let hash = format!("{:016x}", crate::shader::fnv1a64(&st.bytes));
        shaders.contains(&hash)
    }) {
        return Some(format!(
            "skipped (NATIV64_SKIP_SHADER names a {} blob)",
            stage.name
        ));
    }
    let fingerprints = list("NATIV64_SKIP_FINGERPRINT");
    if fingerprints.contains(&format!("{fingerprint:016x}")) {
        return Some(format!(
            "skipped (NATIV64_SKIP_FINGERPRINT names {fingerprint:016x})"
        ));
    }
    let _ = (rect, formats);
    None
}

/// A pipeline's serial and the fingerprint of its description, so a device-loss report that
/// names serials can name fingerprints.
fn serial_fingerprints() -> &'static std::sync::Mutex<std::collections::HashMap<usize, u64>> {
    static MAP: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<usize, u64>>> =
        std::sync::OnceLock::new();
    MAP.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

/// Registers `serial`'s fingerprint (called when a pipeline is created).
pub fn note_serial(serial: usize, fingerprint: u64) {
    serial_fingerprints()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(serial, fingerprint);
}
