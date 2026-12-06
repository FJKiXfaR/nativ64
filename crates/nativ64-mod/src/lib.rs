//! A runtime mod loader: hooks installed in memory, a table of functions a mod calls, and a
//! host that loads mods from a directory. `docs/modloader.md` states the design.
//!
//! Nothing here writes to the files the title ships. A hook rewrites the mapped code of a
//! function and the same call puts the original bytes back.

pub mod api;
pub mod decode;
pub mod events;
pub mod hook;
pub mod host;
pub mod symbols;

use std::sync::Mutex;

/// Where log lines go: the loader installs a sink, tests leave the default.
static SINK: Mutex<Option<fn(u32, &str)>> = Mutex::new(None);

/// Routes the runtime's log lines to `f` (called on whichever thread logs).
pub fn set_logger(f: fn(u32, &str)) {
    *SINK.lock().unwrap_or_else(|e| e.into_inner()) = Some(f);
}

/// Writes one line at `level` (see [`api::LOG_ERROR`] and its neighbours).
pub fn log(level: u32, msg: &str) {
    let sink = *SINK.lock().unwrap_or_else(|e| e.into_inner());
    match sink {
        Some(f) => f(level, msg),
        None => eprintln!("nativ64-mod: [{level}] {msg}"),
    }
}
