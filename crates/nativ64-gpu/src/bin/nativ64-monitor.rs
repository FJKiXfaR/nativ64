//! `nativ64-monitor`: follows a run's status file (`NATIV64_STATUS_FILE=<path>`) live, in a
//! second terminal beside the title — what `nativ64-monitor` shows in the reference build.
//!
//! The title's process appends one line per notable event (`frame`, `pipeline`, `skipped`);
//! this tool tails the file and draws a fixed panel: the frame count and last frame time, the
//! pipelines built and skipped, and the last few events. A pause in the game can then be told
//! apart from a pipeline being built: a long gap without a `frame` event while a `pipeline`
//! line is being waited on means the title is waiting for a compile.
//!
//! Usage: `nativ64-monitor [status-file]` (the variable's value when no argument is given).

use std::io::{BufRead, BufReader, IsTerminal, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::time::Duration;

/// Events kept for the panel.
const KEEP: usize = 12;

struct Event {
    at: f64,
    kind: String,
    text: String,
}

impl Event {
    fn parse(line: &str) -> Option<Self> {
        let mut parts = line.splitn(3, '\t');
        let at = parts.next()?.parse().ok()?;
        let kind = parts.next()?.to_string();
        let text = parts.next().unwrap_or("").to_string();
        Some(Self { at, kind, text })
    }
}

/// What the panel shows, from the events seen.
#[derive(Default)]
struct State {
    events: Vec<Event>,
    frames: u64,
    last_frame: f64,
    built: u64,
    skipped: u64,
}

impl State {
    fn push(&mut self, e: Event) {
        match e.kind.as_str() {
            "frame" => {
                self.frames += 1;
                let mut text = e.text.split_whitespace();
                if let Some(ms) = text.next().and_then(|_| text.next()) {
                    if let Some(v) = ms.strip_suffix("ms").and_then(|v| v.parse::<f64>().ok()) {
                        self.last_frame = v;
                    }
                }
            }
            "pipeline" => self.built += 1,
            "skipped" => self.skipped += 1,
            _ => {}
        }
        self.events.push(e);
        if self.events.len() > KEEP {
            self.events.remove(0);
        }
    }

    /// The pipeline being built when the last frame is older than the last event.
    fn waiting(&self) -> Option<&str> {
        let last = self.events.last()?;
        if last.kind == "pipeline" && last.at - self.last_frame_at()? > 2.0 {
            Some(last.text.split_whitespace().next().unwrap_or(""))
        } else {
            None
        }
    }

    /// The time of the last frame event, when one was seen.
    fn last_frame_at(&self) -> Option<f64> {
        self.events
            .iter()
            .rev()
            .find(|e| e.kind == "frame")
            .map(|e| e.at)
    }
}

fn clock(seconds: f64) -> String {
    let s = seconds.max(0.0) as u64;
    format!("{}:{:02}", s / 60, s % 60)
}

fn drive(state: &mut State, panel: &mut Panel, tty: bool, line: &str) {
    if let Some(e) = Event::parse(line) {
        let text = format!("{:>8}  {:<9} {}", clock(e.at), e.kind, e.text);
        state.push(e);
        if !tty {
            println!("{text}");
        }
    }
    if tty {
        panel.draw(state);
    }
}

fn main() {
    let path = std::env::args()
        .nth(1)
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("NATIV64_STATUS_FILE").map(PathBuf::from));
    let Some(path) = path else {
        eprintln!("usage: nativ64-monitor [status-file]   (or set NATIV64_STATUS_FILE)");
        std::process::exit(64);
    };
    let tty = std::io::stdout().is_terminal();
    let mut panel = Panel::new(tty);
    let mut state = State::default();
    // Start from wherever the file is now: the monitor shows what happens next.
    let mut position: u64 = 0;
    loop {
        match std::fs::File::open(&path) {
            Ok(mut file) => {
                let len = file.metadata().map(|m| m.len()).unwrap_or(0);
                if len < position {
                    // truncated (a new run): start over
                    state = State::default();
                    position = 0;
                }
                if len > position && file.seek(SeekFrom::Start(position)).is_ok() {
                    let reader = BufReader::new(&mut file);
                    for line in reader.lines().map_while(Result::ok) {
                        position += line.len() as u64 + 1;
                        drive(&mut state, &mut panel, tty, &line);
                    }
                }
            }
            Err(_) => {
                if tty {
                    panel.draw(&state);
                }
            }
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// The fixed panel: the counts, then the recent events.
struct Panel {
    lines: usize,
    tty: bool,
}

impl Panel {
    fn new(tty: bool) -> Self {
        Self { lines: 0, tty }
    }

    fn draw(&mut self, state: &State) {
        if !self.tty {
            return;
        }
        let mut lines = Vec::new();
        lines.push("nativ64-monitor: the title's pipeline work".to_string());
        lines.push(format!(
            "frames {}   last frame {:.1} ms   pipelines built {}   skipped {}",
            state.frames, state.last_frame, state.built, state.skipped
        ));
        match state.waiting() {
            Some(serial) => lines.push(format!(
                "waiting for pipeline {serial} (a compile, not a pause)"
            )),
            None => lines.push("running".to_string()),
        }
        lines.push(String::new());
        for e in &state.events {
            lines.push(format!("{:>8}  {:<9} {}", clock(e.at), e.kind, e.text));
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
        for _ in lines.len()..self.lines {
            out.push_str("\x1b[2K\n");
        }
        let _ = std::io::stdout().write_all(out.as_bytes());
        let _ = std::io::stdout().flush();
        self.lines = lines.len();
    }
}
