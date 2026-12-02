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
//!
//! On a terminal the run draws a fixed progress panel — the phase, the percentage, an estimate
//! of the time left, the counters and the item being worked on; `--no-progress` prints a line
//! every ten seconds instead. Both phases resume: the shader cache and the pipeline cache keep
//! what earlier runs built, so a rerun starts from there (an interrupted or `--seconds`-limited
//! run loses only the item it was on).

use std::io::{IsTerminal, Write};
use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;

use nativ64_gpu::backend::vk::Progress;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || args.iter().any(|a| a == "-h" || a == "--help") {
        eprintln!("usage:");
        eprintln!("  nativ64-precompile shaders <game-dir> [--seconds N] [--max-file-mb N] [--no-progress]");
        eprintln!(
            "  nativ64-precompile pipelines <pipeline-dump-dir> [--seconds N] [--no-progress]"
        );
        eprintln!("  nativ64-precompile <pipeline-dump-dir>");
        return ExitCode::from(64);
    }
    let mut seconds: Option<u64> = None;
    let mut max_file_mb: u64 = 2048;
    let mut progress = true;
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
            "--no-progress" => progress = false,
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
    let mut panel = Panel::new(progress && std::io::stdout().is_terminal());
    let on = &mut |p: &Progress| panel.draw(p);
    if what == "shaders" {
        let result = nativ64_gpu::backend::vk::precompile_shaders(
            dir,
            max_file_mb << 20,
            seconds.map(Duration::from_secs),
            on,
        );
        panel.finish();
        return match result {
            Ok(_) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("nativ64-precompile: {e}");
                ExitCode::FAILURE
            }
        };
    }
    match nativ64_gpu::backend::vk::precompile(dir, on) {
        Ok(built) => {
            panel.finish();
            eprintln!("nativ64-precompile: {built} pipeline(s) built and cached");
            ExitCode::SUCCESS
        }
        Err(e) => {
            panel.finish();
            eprintln!("nativ64-precompile: {e}");
            ExitCode::FAILURE
        }
    }
}

/// The progress display: a fixed block of lines redrawn in place on a terminal, or one line
/// every ten seconds when the output is not a terminal.
struct Panel {
    lines: usize,
    tty: bool,
    last_plain: Option<std::time::Instant>,
}

/// The time left at the current rate, when the total and a rate are known.
fn eta(p: &Progress) -> Option<Duration> {
    let total = p.total.filter(|t| *t > 0)?;
    if p.done == 0 || p.done >= total {
        return None;
    }
    let per_item = p.elapsed.as_secs_f64() / p.done as f64;
    Some(Duration::from_secs_f64(per_item * (total - p.done) as f64))
}

fn clock(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

/// A bar of `width` cells at `fraction`.
fn bar(fraction: f64, width: usize) -> String {
    let filled = ((fraction * width as f64) as usize).min(width);
    (0..width)
        .map(|i| if i < filled { '#' } else { '-' })
        .collect()
}

impl Panel {
    fn new(tty: bool) -> Self {
        Self {
            lines: 0,
            tty,
            last_plain: None,
        }
    }

    fn draw(&mut self, p: &Progress) {
        if !self.tty {
            let now = std::time::Instant::now();
            if self
                .last_plain
                .is_none_or(|t| now.duration_since(t) >= Duration::from_secs(10))
            {
                self.last_plain = Some(now);
                println!(
                    "nativ64-precompile: {}: {} done, {} cached, {} failed, {} elapsed",
                    p.phase,
                    p.done,
                    p.cached,
                    p.failed,
                    clock(p.elapsed)
                );
            }
            return;
        }
        let fraction = match p.total {
            Some(t) if t > 0 => (p.done as f64 / t as f64).clamp(0.0, 1.0),
            _ => 0.0,
        };
        let eta = eta(p)
            .map(|d| format!("eta {}", clock(d)))
            .unwrap_or_else(|| "eta --:--".to_string());
        let total = p.total.map(|t| t.to_string()).unwrap_or_else(|| "?".into());
        let mut lines = Vec::new();
        lines.push(format!(
            "nativ64-precompile   {}   elapsed {}   {}",
            p.phase,
            clock(p.elapsed),
            eta
        ));
        lines.push(format!(
            "[{}] {:5.1}%   {}/{}",
            bar(fraction, 24),
            100.0 * fraction,
            p.done,
            total
        ));
        lines.push(if p.phase == "shaders" {
            format!(
                "containers {}   translated {}   cached {}   failed {}",
                p.items, p.translated, p.cached, p.failed
            )
        } else {
            format!(
                "built {}   failed {}   (descriptions {})",
                p.translated, p.failed, p.items
            )
        });
        if !p.current.is_empty() {
            lines.push(format!("now {}", p.current));
        }
        let mut out = String::new();
        if self.lines > 0 {
            out.push_str(&format!("\x1b[{}A", self.lines));
        }
        for line in &lines {
            out.push_str("\x1b[2K");
            out.push_str(line);
            out.push('\n');
        }
        // A shorter drawing must blank the lines the previous one used.
        for _ in lines.len()..self.lines {
            out.push_str("\x1b[2K\n");
        }
        let _ = std::io::stdout().write_all(out.as_bytes());
        let _ = std::io::stdout().flush();
        self.lines = lines.len();
    }

    fn finish(&mut self) {
        if self.tty && self.lines > 0 {
            let mut out = String::new();
            out.push_str(&format!("\x1b[{}A", self.lines));
            for _ in 0..self.lines {
                out.push_str("\x1b[2K\n");
            }
            out.push_str(&format!("\x1b[{}A", self.lines));
            let _ = std::io::stdout().write_all(out.as_bytes());
            let _ = std::io::stdout().flush();
            self.lines = 0;
        }
    }
}
