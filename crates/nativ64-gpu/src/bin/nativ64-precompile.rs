//! Builds every pipeline a `NATIV64_DUMP_PIPELINES=<dir>` run recorded into the driver's pipeline
//! cache, without opening the title: the shader/pipeline warm-up.
//!
//!   nativ64-precompile <dump-dir>
//!
//! The cache is the one every run loads (`NATIV64_PIPELINE_CACHE`, or
//! `$XDG_CACHE_HOME/nativ64/pipelines.bin`), so a title run after this compiles nothing again.
use std::path::PathBuf;

fn main() {
    let Some(dir) = std::env::args().nth(1).map(PathBuf::from) else {
        eprintln!("usage: nativ64-precompile <dump-dir>");
        std::process::exit(64);
    };
    match nativ64_gpu::precompile_pipelines(&dir) {
        Ok(n) => eprintln!("nativ64-precompile: {n} pipeline(s) in the driver pipeline cache"),
        Err(e) => {
            eprintln!("nativ64-precompile: {e}");
            std::process::exit(2);
        }
    }
}
