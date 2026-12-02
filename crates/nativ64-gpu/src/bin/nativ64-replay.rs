//! Replays a frame capture offline: see `nativ64_gpu::capture::replay` and docs/gpu.md.

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    std::process::exit(nativ64_gpu::capture::replay::main(&args));
}
