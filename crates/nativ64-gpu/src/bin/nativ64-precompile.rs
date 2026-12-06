//! `nativ64-precompile`: builds what a title would otherwise build on its first frames, before
//! the title opens and without a memory dump.
//!
//! - `nativ64-precompile shaders <game-dir>`: scans the game files (the executable, the package
//!   DLLs, the archives' whole-stored blocks) for `DXBC` shader containers and translates the
//!   compute ones into the shader cache. A compute program's translation does not depend on the
//!   pipeline's render targets, so the title finds the same entry: the FSPX upscaler and frame
//!   generation passes, the world's compute work, are not translated on their first dispatch.
//!   `--seconds N` bounds the scan, `--max-file-mb N` skips files above that size (default 2048).
//! - `nativ64-precompile seed <game-dir> --to <catalog>`: that scan, writing a pipeline
//!   description per compute program into `catalog` - the catalogue a later `pipelines` build
//!   warms, so the programs are built without a title run.
//! - `nativ64-precompile pipelines <dir>`: builds every pipeline description a run recorded
//!   (`NATIV64_DUMP_PIPELINES=<dir>`) into the driver's pipeline cache, so the title's first use
//!   is a cache hit. `--seconds N` stops the build after that many seconds. Each batch of
//!   descriptions builds in its own child process (`warm`), so a driver crash or a hang costs
//!   the description it stopped on and nothing else; that one is tried alone, then written off
//!   to `crashed.txt`. `done.txt` lists what earlier runs built, and is skipped.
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
            "  nativ64-precompile seed <game-dir> --to <catalog> [--seconds N] [--no-progress]"
        );
        eprintln!(
            "  nativ64-precompile pipelines <pipeline-dump-dir> [--seconds N] [--no-progress]"
        );
        eprintln!("  nativ64-precompile <pipeline-dump-dir>");
        eprintln!("  nativ64-precompile warm <pipeline-dump-dir> --these <serial,...>");
        return ExitCode::from(64);
    }
    let mut seconds: Option<u64> = None;
    let mut max_file_mb: u64 = 2048;
    let mut progress = true;
    let mut these: Option<String> = None;
    let mut to: Option<String> = None;
    let mut positional: Vec<String> = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--these" => match it.next() {
                Some(v) => these = Some(v.clone()),
                None => {
                    eprintln!("nativ64-precompile: --these needs a list of serials");
                    return ExitCode::from(64);
                }
            },
            // With `shaders`: writes a pipeline description per compute program found, so the
            // same `pipelines` build (child-isolated) can warm them without a title run.
            "--to" => match it.next() {
                Some(v) => to = Some(v.clone()),
                None => {
                    eprintln!("nativ64-precompile: --to needs a directory");
                    return ExitCode::from(64);
                }
            },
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
        [what, dir]
            if what == "shaders"
                || what == "pipelines"
                || what == "warm"
                || what == "seed"
                || what == "stage" =>
        {
            (what.clone(), dir.clone())
        }
        [dir] => ("pipelines".to_owned(), dir.clone()),
        _ => {
            eprintln!("nativ64-precompile: expected a mode and one directory");
            return ExitCode::from(64);
        }
    };
    let dir = Path::new(&dir);
    let mut panel = Panel::new(progress && std::io::stdout().is_terminal());
    let on = &mut |p: &Progress| panel.draw(p);
    if what == "shaders" || what == "seed" {
        // `seed` is `shaders` with the catalogue it writes made explicit: the game files are
        // read and every compute program becomes a pipeline description, without a title run.
        let to = match (what.as_str(), to.as_deref()) {
            ("seed", None) => {
                eprintln!("nativ64-precompile: seed needs --to <catalog>");
                return ExitCode::from(64);
            }
            (_, to) => to.map(Path::new),
        };
        let result = nativ64_gpu::backend::vk::precompile_shaders(
            dir,
            max_file_mb << 20,
            seconds.map(Duration::from_secs),
            to,
            on,
        );
        panel.finish();
        return match result {
            Ok(w) => {
                eprintln!(
                    "nativ64-precompile: {} files, {} containers ({} compute, {} FSPX), {} translated, {} cached, {} failed, {} skipped",
                    w.files, w.containers, w.compute, w.fspx, w.translated, w.cached, w.failed, w.skipped
                );
                for (what, why) in w.errors.iter().take(4) {
                    eprintln!("  {what}: {why}");
                }
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("nativ64-precompile: {e}");
                ExitCode::FAILURE
            }
        };
    }
    if what == "stage" {
        let out = to.as_deref().map(Path::new).unwrap_or(Path::new("."));
        return match nativ64_gpu::backend::vk::stages_of(Path::new(&dir), out) {
            Ok(n) => {
                eprintln!("nativ64-precompile: {n} stage(s) written to {}", out.display());
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("nativ64-precompile: {e}");
                ExitCode::FAILURE
            }
        };
    }

    if what == "warm" {
        let Some(list) = these else {
            eprintln!("nativ64-precompile: warm needs --these <serials>");
            return ExitCode::from(64);
        };
        let serials: Vec<u32> = list.split(',').filter_map(|s| s.trim().parse().ok()).collect();
        // One line per description: the parent treats silence past its limit as a hang.
        let mut out = std::io::stdout();
        let on = &mut |p: &Progress| {
            let _ = writeln!(out, "working {}", p.current);
            let _ = out.flush();
        };
        return match nativ64_gpu::backend::vk::precompile_serials(dir, Some(&serials), on) {
            Ok(_) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("nativ64-precompile: {e}");
                ExitCode::FAILURE
            }
        };
    }
    // One child process per batch: a driver crash or a hang costs the batch's remainder, not
    // the run (the serial it stopped on is tried alone, then written off to `crashed.txt`).
    match orchestrate(dir, seconds) {
        Ok(()) => {
            panel.finish();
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

/// The serials a ledger file lists, one per line.
fn read_set(path: &Path) -> std::collections::BTreeSet<u32> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.trim().parse().ok())
        .collect()
}

/// Adds one serial to a ledger file.
fn mark(path: &Path, serial: u32) {
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(f, "{serial}");
    }
}

/// What a batch's children did, counted by outcome. A refusal is the translator's answer about
/// the program, not a failure of the build, so it is counted apart from a write-off (a compiler
/// that died on the description).
#[derive(Default, Clone, Copy)]
struct Count {
    built: usize,
    refused: usize,
    written_off: usize,
}

/// Builds every description in `dir` that `done.txt` does not list and `crashed.txt` does not
/// write off, one child process per batch.
fn orchestrate(dir: &Path, seconds: Option<u64>) -> Result<(), String> {
    let mut todo: Vec<u32> = std::fs::read_dir(dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "pbin"))
        .filter_map(|p| {
            p.file_stem()
                .and_then(|s| s.to_str())
                .and_then(|s| s.parse().ok())
        })
        .collect();
    todo.sort_unstable();
    let done = read_set(&dir.join("done.txt"));
    let lost = read_set(&dir.join("crashed.txt"));
    todo.retain(|s| !done.contains(s) && !lost.contains(s));
    let total = todo.len();
    // A child loads the whole driver cache before its first build and writes it whole before it
    // exits, and that is a cost that grows with the file: a batch has to be long enough to make it
    // small next to the builds. 16 was the floor when the cache was new; the file now holds
    // thousands of pipelines, so the batch grows with it.
    // the driver cache this precompile feeds, beside the recordings it was told to build
    let cache_bytes = nativ64_gpu::backend::vk::record_dir_for_title()
        .and_then(|d| d.parent().map(|p| p.join("pipelines.bin")))
        .and_then(|f| std::fs::metadata(f).ok())
        .map_or(0, |m| m.len());
    let chunk = std::env::var("NATIV64_WARM_CHUNK")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or_else(|| (cache_bytes / (32 << 20)) as usize)
        .clamp(16, 256);
    let began = std::time::Instant::now();
    let mut c = Count::default();
    let mut at = 0usize;
    while at < todo.len() {
        if seconds.is_some_and(|s| began.elapsed().as_secs() >= s) {
            break;
        }
        let end = (at + chunk).min(todo.len());
        run_batch(dir, &todo[at..end], &mut c);
        at = end;
        eprintln!(
            "nativ64-precompile: warm {at}/{total}: {} built, {} refused, {} written off, {} s",
            c.built,
            c.refused,
            c.written_off,
            began.elapsed().as_secs()
        );
    }
    eprintln!(
        "nativ64-precompile: {} built, {} refused, {} written off, of {total}",
        c.built, c.refused, c.written_off
    );
    Ok(())
}

/// Builds `batch` in a child process. A child that dies leaves the serial it was building in
/// `.current`: that one is tried alone (the crash may have been the batch's order), and written
/// off only when it kills a second child; the rest of the batch runs either way.
fn run_batch(dir: &Path, batch: &[u32], c: &mut Count) {
    if batch.is_empty() {
        return;
    }
    if spawn(dir, batch, c).is_ok() {
        return;
    }
    let current = std::fs::read_to_string(dir.join(".current"))
        .ok()
        .and_then(|s| s.trim().parse::<u32>().ok())
        .filter(|s| batch.contains(s));
    let Some(serial) = current else {
        if batch.len() == 1 {
            mark(&dir.join("crashed.txt"), batch[0]);
            c.written_off += 1;
            return;
        }
        let mid = batch.len() / 2;
        run_batch(dir, &batch[..mid], c);
        run_batch(dir, &batch[mid..], c);
        return;
    };
    let _ = std::fs::remove_file(dir.join(".current"));
    if spawn(dir, &[serial], c).is_err() {
        mark(&dir.join("crashed.txt"), serial);
        let _ = std::fs::remove_file(dir.join(".current"));
        c.written_off += 1;
    }
    let rest = &batch[batch.iter().position(|s| *s == serial).map_or(batch.len(), |i| i + 1)..];
    run_batch(dir, rest, c);
}

/// Runs one batch in a child process. A description can sit in the driver's compiler for
/// minutes (a giant module took 130 s), so the child prints a line per description and silence
/// past `NATIV64_WARM_LIMIT` seconds (default 600) is a hang: the child is killed and its
/// `.current` names the description.
fn spawn(dir: &Path, batch: &[u32], c: &mut Count) -> Result<(), String> {
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let list: String = batch
        .iter()
        .map(|s| s.to_string())
        .collect::<Vec<_>>()
        .join(",");
    let mut child = Command::new(exe)
        .arg("warm")
        .arg(dir)
        .arg("--these")
        .arg(&list)
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|e| e.to_string())?;
    let stdout = child.stdout.take().ok_or("no child stdout")?;
    let (tx, rx) = std::sync::mpsc::channel::<u8>();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(|l| l.ok()) {
            // `made <serial> <ms> <ok>`: the description ended; 0 is the translator's refusal.
            let code = line
                .strip_prefix("made ")
                .and_then(|rest| rest.rsplit(' ').next())
                .map_or(2, |ok| u8::from(ok != "1"));
            if tx.send(code).is_err() {
                break;
            }
        }
    });
    let limit = std::env::var("NATIV64_WARM_LIMIT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(600u64);
    let mut last = std::time::Instant::now();
    loop {
        match rx.recv_timeout(Duration::from_millis(500)) {
            Ok(code) => {
                last = std::time::Instant::now();
                match code {
                    0 => c.built += 1,
                    1 => c.refused += 1,
                    _ => {}
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                if last.elapsed().as_secs() > limit {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("no answer in time".into());
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
        if let Ok(Some(status)) = child.try_wait() {
            return if status.success() {
                Ok(())
            } else {
                Err(format!("exit {status}"))
            };
        }
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("exit {status}"))
    }
}
