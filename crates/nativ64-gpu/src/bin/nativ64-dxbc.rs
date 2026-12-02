//! DXBC (Direct3D 10/11 shader) blobs: `nativ64-dxbc [--disasm | --stats | --spirv [-o out.spv] |
//! --spirv --stats] <file or dir>...`.
//!
//! * `--disasm` lists each blob's signatures and program.
//! * `--stats` counts the blobs that parse and decode, per stage, and the opcodes seen
//!   (unknown opcodes and operands that do not decode apart).
//! * `--spirv --stats` translates every vertex/pixel blob and validates the module with
//!   `spirv-val` when it is in PATH, listing the refusals by first unsupported feature;
//!   `--spirv <blob> -o out.spv` writes one module.
//!
//! Exit status 1 if a blob does not parse or decode.

use nativ64_gpu::dxbc::{container, decode, disasm, translate};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

fn files(args: &[String]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for a in args {
        let p = Path::new(a);
        if p.is_dir() {
            let mut v: Vec<PathBuf> = std::fs::read_dir(p)
                .into_iter()
                .flatten()
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_file())
                .collect();
            v.sort();
            out.extend(v);
        } else {
            out.push(p.to_path_buf());
        }
    }
    out
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mode = args.first().map(String::as_str);
    match mode {
        Some("--disasm") => disasm_files(&files(&args[1..])),
        Some("--stats") => stats(&files(&args[1..])),
        Some("--spirv") => match args.get(1).map(String::as_str) {
            Some("--stats") => spirv_stats(&files(&args[2..])),
            Some(f) if args.len() == 4 && args[2] == "-o" => spirv_write(f, &args[3]),
            _ => usage(),
        },
        _ => usage(),
    }
}

fn usage() -> ExitCode {
    eprintln!(
        "usage: nativ64-dxbc --disasm <blob|dir>...\n       nativ64-dxbc --stats <blob|dir>...\n       \
         nativ64-dxbc --spirv --stats <blob|dir>...\n       nativ64-dxbc --spirv <blob> -o <out.spv>"
    );
    ExitCode::from(2)
}

fn sig_line(c: &container::Container, tag: &[u8; 4]) -> String {
    let Some(s) = c.signature(tag) else {
        return String::new();
    };
    let mut o = format!("// {}\n", String::from_utf8_lossy(tag));
    for e in s {
        o += &format!(
            "//   {}{} reg {} mask {:04b} sv {} type {}\n",
            e.name, e.semantic_index, e.register, e.mask, e.system_value, e.component_type
        );
    }
    o
}

fn disasm_files(paths: &[PathBuf]) -> ExitCode {
    let mut bad = false;
    for p in paths {
        println!("// {}", p.display());
        let Ok(bytes) = std::fs::read(p) else {
            eprintln!("{}: unreadable", p.display());
            bad = true;
            continue;
        };
        let c = match container::parse(&bytes) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("{}: {e:?}", p.display());
                bad = true;
                continue;
            }
        };
        for t in [b"ISGN", b"ISG1", b"PCSG", b"OSGN", b"OSG1", b"OSG5"] {
            print!("{}", sig_line(&c, t));
        }
        if let Some(r) = c.rdef() {
            for b in &r.bindings {
                println!(
                    "// bind {} kind {} slot {} x{}",
                    b.name, b.kind, b.bind_point, b.bind_count
                );
            }
            for b in &r.buffers {
                println!("// cbuffer {} size {}", b.name, b.size);
            }
        }
        match c.program().map(decode::decode) {
            Some(Ok(p)) => print!("{}", disasm::program(&p)),
            Some(Err(e)) => {
                eprintln!("{}: {e:?}", p.display());
                bad = true;
            }
            None => {
                eprintln!("{}: no program chunk", p.display());
                bad = true;
            }
        }
    }
    ExitCode::from(bad as u8)
}

fn stats(paths: &[PathBuf]) -> ExitCode {
    let (mut parsed, mut decoded, mut insts, mut undecoded_insts) = (0, 0, 0, 0);
    let mut kinds: BTreeMap<&str, usize> = BTreeMap::new();
    let mut ops: BTreeMap<String, usize> = BTreeMap::new();
    let mut unknown: BTreeMap<u32, usize> = BTreeMap::new();
    let mut shader_models: BTreeMap<String, usize> = BTreeMap::new();
    let mut bad = Vec::new();
    for p in paths {
        let Ok(bytes) = std::fs::read(p) else {
            bad.push(format!("{}: unreadable", p.display()));
            continue;
        };
        let c = match container::parse(&bytes) {
            Ok(c) => c,
            Err(e) => {
                bad.push(format!("{}: container {e:?}", p.display()));
                continue;
            }
        };
        parsed += 1;
        let Some(chunk) = c.program() else {
            bad.push(format!("{}: no program chunk", p.display()));
            continue;
        };
        let prog = match decode::decode(chunk) {
            Ok(p) => p,
            Err(e) => {
                bad.push(format!("{}: {e:?}", p.display()));
                continue;
            }
        };
        decoded += 1;
        *kinds.entry(prog.kind.name()).or_default() += 1;
        *shader_models
            .entry(format!(
                "{}_{}_{}",
                prog.kind.name(),
                prog.major,
                prog.minor
            ))
            .or_default() += 1;
        for i in &prog.insts {
            insts += 1;
            match i.name() {
                Some(n) => *ops.entry(n.to_string()).or_default() += 1,
                None => *unknown.entry(i.opcode).or_default() += 1,
            }
            if !i.valid {
                undecoded_insts += 1;
            }
        }
    }
    println!(
        "blobs {}: container parsed {parsed}, decoded {decoded}, instructions {insts}, \
         undecoded instructions {undecoded_insts}",
        paths.len()
    );
    println!("stages: {kinds:?}");
    println!("models: {shader_models:?}");
    println!("unknown opcodes: {unknown:?}");
    let mut v: Vec<_> = ops.into_iter().collect();
    v.sort_by_key(|(n, c)| (std::cmp::Reverse(*c), n.clone()));
    for (n, c) in v {
        println!("{c:8} {n}");
    }
    for b in &bad {
        eprintln!("{b}");
    }
    ExitCode::from(!bad.is_empty() as u8)
}

fn validate(words: &[u32], tmp: &Path) -> Option<Result<(), String>> {
    let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    std::fs::write(tmp, bytes).ok()?;
    let out = Command::new("spirv-val")
        .arg("--target-env")
        .arg("vulkan1.2")
        .arg(tmp)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .ok()?;
    Some(if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr)
            .lines()
            .next()
            .unwrap_or("")
            .to_string())
    })
}

fn spirv_stats(paths: &[PathBuf]) -> ExitCode {
    let tmp = std::env::temp_dir().join(format!("nativ64-dxbc-{}.spv", std::process::id()));
    #[derive(Default)]
    struct Stage {
        parsed: usize,
        translated: usize,
        valid: usize,
        invalid: usize,
        refusals: BTreeMap<String, usize>,
        invalids: BTreeMap<String, usize>,
    }
    let mut stages: BTreeMap<&str, Stage> = BTreeMap::new();
    let mut have_val = true;
    for p in paths {
        let Ok(bytes) = std::fs::read(p) else {
            continue;
        };
        let Ok(c) = container::parse(&bytes) else {
            continue;
        };
        let Some(prog) = c.program().and_then(|d| decode::decode(d).ok()) else {
            continue;
        };
        let st = stages.entry(prog.kind.name()).or_default();
        st.parsed += 1;
        match translate::translate(&c, &prog) {
            Ok(words) => {
                st.translated += 1;
                match have_val.then(|| validate(&words, &tmp)).flatten() {
                    Some(Ok(())) => st.valid += 1,
                    Some(Err(e)) => {
                        st.invalid += 1;
                        *st.invalids.entry(e).or_default() += 1;
                    }
                    None => have_val = false,
                }
            }
            Err(e) => *st.refusals.entry(e.to_string()).or_default() += 1,
        }
    }
    let _ = std::fs::remove_file(&tmp);
    for (name, st) in stages {
        println!(
            "{name}: parsed {}, translated {}, spirv-val ok {}, invalid {}{}",
            st.parsed,
            st.translated,
            st.valid,
            st.invalid,
            if have_val {
                ""
            } else {
                " (spirv-val not found)"
            }
        );
        let mut r: Vec<_> = st.refusals.into_iter().collect();
        r.sort_by_key(|(n, c)| (std::cmp::Reverse(*c), n.clone()));
        for (n, c) in r {
            println!("  refused {c:6} {n}");
        }
        for (n, c) in st.invalids {
            println!("  invalid {c:6} {n}");
        }
    }
    ExitCode::SUCCESS
}

fn spirv_write(blob: &str, out: &str) -> ExitCode {
    let go = || -> Result<Vec<u32>, String> {
        let bytes = std::fs::read(blob).map_err(|e| e.to_string())?;
        let c = container::parse(&bytes).map_err(|e| format!("{e:?}"))?;
        let chunk = c.program().ok_or("no program chunk")?;
        let prog = decode::decode(chunk).map_err(|e| format!("{e:?}"))?;
        translate::translate(&c, &prog).map_err(|e| e.to_string())
    };
    match go() {
        Ok(w) => {
            let b: Vec<u8> = w.iter().flat_map(|x| x.to_le_bytes()).collect();
            match std::fs::write(out, b) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("{out}: {e}");
                    ExitCode::FAILURE
                }
            }
        }
        Err(e) => {
            eprintln!("{blob}: {e}");
            ExitCode::FAILURE
        }
    }
}
