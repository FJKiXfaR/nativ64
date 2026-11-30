//! `NATIV64_API_WATCH=1`: the API call each thread is currently inside, and a stall guard.
//!
//! A console title that stops presenting gives no log line to say where it waits: every
//! reimplemented Win32/GDK call goes through `win32!`, so that macro records the call name in
//! `enter` and a watchdog thread (started by `nativ64-run`) prints the recorded names when no
//! present has happened for a few seconds. The recording is off unless the environment asks.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::Instant;

static ON: AtomicBool = AtomicBool::new(false);
/// Starts of the process, for relative times in reports.
static START: OnceLock<Instant> = OnceLock::new();
/// Milliseconds from `START` of the last present.
static LAST_PRESENT: AtomicU64 = AtomicU64::new(0);
static PRESENTS: AtomicU64 = AtomicU64::new(0);

fn on() -> bool {
    ON.load(Ordering::Relaxed)
}

fn start() -> Instant {
    *START.get_or_init(Instant::now)
}

fn now_ms() -> u64 {
    start().elapsed().as_millis() as u64
}

fn calls() -> MutexGuard<'static, HashMap<u64, &'static str>> {
    static CALLS: OnceLock<Mutex<HashMap<u64, &'static str>>> = OnceLock::new();
    CALLS
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

fn thread_id() -> u64 {
    // SAFETY: Linux gettid has no preconditions.
    unsafe { libc::syscall(libc::SYS_gettid) as u64 }
}

/// An API call in progress; dropping it clears the record.
pub struct Guard;

/// `NATIV64_API_LOG=<substring>`: print each API call whose name contains it (once per thread
/// and call, so a stream of `GetCurrentReading` does not bury the interesting calls).
fn log_filter(name: &'static str) -> bool {
    static FILTER: OnceLock<Option<String>> = OnceLock::new();
    let f = FILTER.get_or_init(|| {
        std::env::var("NATIV64_API_LOG")
            .ok()
            .filter(|v| !v.is_empty())
    });
    match f {
        Some(filter) => {
            if !name.contains(filter.as_str()) {
                return false;
            }
            static SEEN: OnceLock<Mutex<std::collections::HashSet<(&'static str, u64)>>> =
                OnceLock::new();
            SEEN.get_or_init(|| Mutex::new(std::collections::HashSet::new()))
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert((name, thread_id()))
        }
        None => false,
    }
}

/// Record `name` as the calling thread's current API (a no-op unless `NATIV64_API_WATCH`).
pub fn enter(name: &'static str) -> Guard {
    if on() {
        calls().insert(thread_id(), name);
    }
    if log_filter(name) {
        eprintln!("nativ64-api: {name}");
    }
    Guard
}

impl Drop for Guard {
    fn drop(&mut self) {
        if on() {
            calls().remove(&thread_id());
        }
    }
}

/// `NATIV64_API_WATCH=2`: report every few seconds even while presents continue (a title
/// that keeps presenting but stops loading shows what its other threads are waiting in).
pub fn periodic() -> bool {
    static INIT: OnceLock<bool> = OnceLock::new();
    *INIT.get_or_init(|| std::env::var("NATIV64_API_WATCH").is_ok_and(|v| v == "2"))
}

/// The watchdog was asked for (`NATIV64_API_WATCH=1`).
pub fn wanted() -> bool {
    static INIT: OnceLock<bool> = OnceLock::new();
    *INIT.get_or_init(|| {
        let v = std::env::var("NATIV64_API_WATCH").is_ok_and(|v| v != "0");
        ON.store(v, Ordering::Relaxed);
        v
    })
}

/// A present happened.
pub fn note_present() {
    if on() {
        PRESENTS.fetch_add(1, Ordering::Relaxed);
        LAST_PRESENT.store(now_ms(), Ordering::Relaxed);
    }
}

/// Presents so far (0 without `NATIV64_API_WATCH`).
pub fn presents() -> u64 {
    PRESENTS.load(Ordering::Relaxed)
}

/// Milliseconds since the last present, or `None` when no present happened yet.
pub fn since_present_ms() -> Option<u64> {
    (presents() > 0).then(|| now_ms().saturating_sub(LAST_PRESENT.load(Ordering::Relaxed)))
}

/// One line: every thread's current API call, longest-waiting first by tid order.
pub fn report() -> String {
    let c = calls();
    let mut rows: Vec<_> = c.iter().map(|(t, n)| (*t, *n)).collect();
    rows.sort_unstable();
    rows.iter()
        .map(|(t, n)| format!("{t}:{n}"))
        .collect::<Vec<_>>()
        .join(" ")
}
