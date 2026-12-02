//! `nativ64-precompile`: builds what a title would otherwise build on its first frames, before
//! the title opens and without a memory dump.
//!
//! - `nativ64-precompile shaders <game-dir>`: scans the game files (the executable, the package
//!   DLLs, the archives' whole-stored blocks) for `DXBC` shader containers and translates the
//!   compute ones into the shader cache. A compute program's translation does not depend on the
//!   pipeline's render targets, so the title finds the same entry: the FSPX upscaler and frame
//!   generation passes, the world's compute work, are not translated on their first dispatch.
//!   `--seconds N` bounds the scan, `--max-file-mb N` skips files above that size (default 2048).
//! - `nativ64-precompile pipelines <dir>`: builds every pipeline description a run recorded
//!   (`NATIV64_DUMP_PIPELINES=<dir>`) into the driver's pipeline cache, so the title's first use
//!   is a cache hit. `--seconds N` stops the build after that many seconds.
//! - `nativ64-precompile <dir>`: same as `pipelines <dir>`.

use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || args.iter().any(|a| a == "-h" || a == "--help") {
        eprintln!("usage:");
        eprintln!("  nativ64-precompile shaders <game-dir> [--seconds N] [--max-file-mb N]");
        eprintln!("  nativ64-precompile pipelines <pipeline-dump-dir> [--seconds N]");
        eprintln!("  nativ64-precompile <pipeline-dump-dir>");
        return ExitCode::from(64);
    }
    let mut seconds: Option<u64> = None;
    let mut max_file_mb: u64 = 2048;
    let mut positional: Vec<String> = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--seconds" => match it.next().and_then(|v| v.parse().ok()) {
                Some(n) => seconds = Some(n),
                None => {
                    eprintln!("nativ64-precompile: --seconds needs a number");
                    return ExitCode::from(64);
                }
            },
            "--max-file-mb" => match it.next().and_then(|v| v.parse().ok()) {
                Some(n) => max_file_mb = n,
                None => {
                    eprintln!("nativ64-precompile: --max-file-mb needs a number");
                    return ExitCode::from(64);
                }
            },
            other => positional.push(other.to_owned()),
        }
    }
    let (what, dir) = match positional.as_slice() {
        [what, dir] if what == "shaders" || what == "pipelines" => (what.clone(), dir.clone()),
        [dir] => ("pipelines".to_owned(), dir.clone()),
        _ => {
            eprintln!("nativ64-precompile: expected a mode and one directory");
            return ExitCode::from(64);
        }
    };
    let dir = Path::new(&dir);
    if what == "shaders" {
        let result = nativ64_gpu::backend::vk::precompile_shaders(
            dir,
            max_file_mb << 20,
            seconds.map(Duration::from_secs),
        );
        return match result {
            Ok(_) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("nativ64-precompile: {e}");
                ExitCode::FAILURE
            }
        };
    }
    match nativ64_gpu::backend::vk::precompile(dir) {
        Ok(built) => {
            eprintln!("nativ64-precompile: {built} pipeline(s) built and cached");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("nativ64-precompile: {e}");
            ExitCode::FAILURE
        }
    }
}
