//! The run's status file (`NATIV64_STATUS_FILE`): one line per notable event, appended as it
//! happens, for `nativ64-monitor` to follow live in a second terminal.
//!
//! Off unless the variable is set, and cheap when on: the file stays open and each event is
//! one `write` under a mutex, so no render thread waits on line buffering.

use std::io::Write;
use std::sync::Mutex;
use std::time::Instant;

/// The open file and when it was opened (events carry the seconds since then).
static FILE: Mutex<Option<(std::fs::File, Instant)>> = Mutex::new(None);

/// Whether a status file was asked for.
#[allow(dead_code)]
pub fn enabled() -> bool {
    std::env::var_os("NATIV64_STATUS_FILE").is_some()
}

/// Appends one event: `kind`, then text. A missing or unwritable file turns the feature off.
pub fn event(kind: &str, text: &str) {
    let Some(path) = std::env::var_os("NATIV64_STATUS_FILE") else {
        return;
    };
    let mut guard = FILE.lock().unwrap_or_else(|e| e.into_inner());
    if guard.is_none() {
        let Ok(file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
        else {
            return;
        };
        *guard = Some((file, Instant::now()));
    }
    if let Some((file, began)) = guard.as_mut() {
        let at = began.elapsed().as_secs_f64();
        let _ = writeln!(file, "{at:.3}\t{kind}\t{text}");
        let _ = file.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_are_off_without_the_variable() {
        // SAFETY: tests in this binary do not run in parallel with one that reads it.
        let had = std::env::var_os("NATIV64_STATUS_FILE");
        unsafe { std::env::remove_var("NATIV64_STATUS_FILE") };
        assert!(!enabled());
        event("frame", "1 33.3 ms");
        if let Some(v) = had {
            unsafe { std::env::set_var("NATIV64_STATUS_FILE", v) };
        }
    }
}
