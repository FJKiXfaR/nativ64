//! Host stalls: work of our own that holds the title up (compiling a submission's pipelines,
//! importing its memory), which the hardware it was made for does not have. Only that work is
//! marked ([`busy`]), never a wait for the GPU: a title bound by it keeps its sleeps.
//!
//! A title's hang detector counts one-second sleeps without progress and stops the process
//! after enough of them, and forgives a sleep that overran by far (the process was held up as
//! a whole, e.g. suspended). A host stall is reported to it that way: a one-second `Sleep`
//! overlapping marked work that lasts half a second or more returns after more than two
//! seconds, and so does one during which shorter pieces of it took that long in all (traced).
//! `NATIV64_STALL_SHIM=0` turns this off.
//!
//! Work marked on the GPU thread ([`mark_gpu_thread`]) holds the title up only while a title
//! thread is blocked on that thread ([`waiting`]): the title otherwise runs on, and its
//! sleeps are not stretched for work it does not wait for. A title thread waiting on an event
//! that a GPU-thread signal sets ([`arm_gpu_event`], a fence's `SetEventOnCompletion`) is
//! blocked on that thread too, and so is one in a short `Sleep` ([`short_sleep`]): a title
//! that polls for its renderer's frame between `Sleep(1)` calls waits on the GPU thread's
//! compiles without any object to wait on.
//!
//! `NATIV64_STALL_TRACE=1` logs every one-second sleep (`watchdog sleep`): how long the title
//! was held, how long the GPU thread was busy, and whether the sleep was stretched.

use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

/// Marked work shorter than this, alone or in all during a sleep, is not a stall.
const STALL: Duration = Duration::from_millis(500);
/// How much past twice its duration a stretched sleep returns.
const MARGIN: Duration = Duration::from_millis(100);

/// What `NATIV64_STALL_SHIM` asks for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    /// `0`: no stretching.
    Off,
    /// The default: sleeps overlapping a stall are stretched.
    On,
    /// `force` (diagnostics): every one-second sleep is stretched, so no detector fires.
    Force,
}

fn mode_of(value: Option<&str>) -> Mode {
    match value {
        Some("0") => Mode::Off,
        Some("force") => Mode::Force,
        _ => Mode::On,
    }
}

fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| mode_of(std::env::var("NATIV64_STALL_SHIM").ok().as_deref()))
}

/// The stalls of the process.
static STALLS: Stalls = Stalls::new();

struct Stalls {
    /// One lock, so that a reader never sees a call both in progress and ended.
    state: Mutex<State>,
    /// Sleeps stretched for the calls they overlapped adding up to a stall.
    summed: AtomicU64,
}

/// A busy period runs from the start of a call made while none was in progress until no call
/// is: calls that overlap, on any threads, count their time once.
/// Times are milliseconds since `now`'s first call, plus one.
struct State {
    /// Calls in progress on title threads.
    calls: u32,
    /// Calls in progress on the GPU thread: a stall only while `waiters` is not 0.
    deferred: u32,
    /// Title threads blocked on the GPU thread.
    waiters: u32,
    /// When the current busy period began (meaningful while `calls` is not 0).
    since: u64,
    /// When the last stall ended, 0 when there was none.
    ended: u64,
    /// The milliseconds of all the busy periods that ended.
    total: u64,
    /// When the GPU thread's current marked work began (meaningful while `deferred` is not 0),
    /// waited for or not (traced only).
    gpu_since: u64,
    /// The milliseconds of the GPU thread's marked work that ended (traced only).
    gpu_total: u64,
}

fn now() -> u64 {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    EPOCH.get_or_init(Instant::now).elapsed().as_millis() as u64 + 1
}

impl State {
    /// Whether the title is held up now.
    fn active(&self) -> bool {
        self.calls != 0 || (self.deferred != 0 && self.waiters != 0)
    }

    /// Applies `change`, opening or closing the busy period if it flips `active`.
    fn change(&mut self, at: u64, change: impl FnOnce(&mut State)) {
        let before = self.active();
        let gpu_before = self.deferred != 0;
        change(self);
        match (gpu_before, self.deferred != 0) {
            (false, true) => self.gpu_since = at,
            (true, false) => self.gpu_total += at.saturating_sub(self.gpu_since),
            _ => {}
        }
        match (before, self.active()) {
            (false, true) => self.since = at,
            (true, false) => {
                let took = at.saturating_sub(self.since);
                self.total += took;
                if took >= STALL.as_millis() as u64 {
                    self.ended = at;
                }
            }
            _ => {}
        }
    }

    #[cfg(test)]
    fn begin(&mut self, at: u64) {
        self.change(at, |s| s.calls += 1);
    }

    #[cfg(test)]
    fn end(&mut self, at: u64) {
        self.change(at, |s| s.calls -= 1);
    }

    /// Whether a stall ended at or after `from`, or one is in progress at `at`.
    fn overlap(&self, from: u64, at: u64) -> bool {
        (self.active() && at.saturating_sub(self.since) >= STALL.as_millis() as u64)
            || (self.ended != 0 && self.ended >= from)
    }

    /// The milliseconds spent in calls up to `at`.
    fn spent(&self, at: u64) -> u64 {
        let running = if self.active() {
            at.saturating_sub(self.since)
        } else {
            0
        };
        self.total + running
    }

    /// The milliseconds of the GPU thread's marked work up to `at`, waited for or not.
    fn gpu_spent(&self, at: u64) -> u64 {
        let running = if self.deferred != 0 {
            at.saturating_sub(self.gpu_since)
        } else {
            0
        };
        self.gpu_total + running
    }
}

impl Stalls {
    const fn new() -> Self {
        Stalls {
            state: Mutex::new(State {
                calls: 0,
                deferred: 0,
                waiters: 0,
                since: 0,
                ended: 0,
                total: 0,
                gpu_since: 0,
                gpu_total: 0,
            }),
            summed: AtomicU64::new(0),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    // the clock is read under the lock, so that the times follow the order of the changes
    fn busy(&self, deferred: bool) -> Busy<'_> {
        self.state().change(now(), |s| {
            if deferred {
                s.deferred += 1
            } else {
                s.calls += 1
            }
        });
        Busy {
            stalls: self,
            deferred,
        }
    }

    fn waiting(&self) -> Waiting<'_> {
        self.state().change(now(), |s| s.waiters += 1);
        Waiting { stalls: self }
    }

    /// A short sleep of a title thread, counted as a wait for the GPU thread while it lasts.
    fn short_sleep(&self, duration: Duration) {
        let _waiting = self.waiting();
        thread::sleep(duration);
    }

    /// The time, the milliseconds spent in calls up to it, and those of the GPU thread's work.
    fn spent(&self) -> (u64, u64, u64) {
        let state = self.state();
        let at = now();
        (at, state.spent(at), state.gpu_spent(at))
    }

    /// Sleeps `duration`, stretched when a stall overlaps it; whether it was.
    #[cfg(test)]
    fn sleep(&self, duration: Duration) -> bool {
        self.sleep_traced(duration, false)
    }

    fn sleep_traced(&self, duration: Duration, trace: bool) -> bool {
        let start = Instant::now();
        let (from, before, gpu_before) = self.spent();
        thread::sleep(duration);
        let (at, spent, gpu, waiters, overlap) = {
            let state = self.state();
            let at = now();
            (
                at,
                state.spent(at).saturating_sub(before),
                state.gpu_spent(at).saturating_sub(gpu_before),
                state.waiters,
                state.overlap(from, at),
            )
        };
        let stretch = if overlap {
            true
        } else if spent >= STALL.as_millis() as u64 {
            // many short calls: the title is as held up as by one long one
            let n = self.summed.fetch_add(1, SeqCst) + 1;
            if n <= 5 || n.is_multiple_of(30) {
                eprintln!(
                    "nativ64: stall shim: compiles and imports took {spent} of {} ms of a \
                     sleep, stretched ({n} so far)",
                    at - from
                );
            }
            true
        } else {
            false
        };
        if trace {
            eprintln!(
                "nativ64: watchdog sleep {} ms: title held {spent} ms, GPU thread busy {gpu} ms, \
                 {waiters} title threads waiting on it, {}",
                at - from,
                if stretch { "stretched" } else { "kept" }
            );
        }
        if stretch {
            thread::sleep((duration * 2 + MARGIN).saturating_sub(start.elapsed()));
        }
        stretch
    }
}

/// Host work that may stall the title, in progress until it drops.
pub struct Busy<'a> {
    stalls: &'a Stalls,
    deferred: bool,
}

impl Drop for Busy<'_> {
    fn drop(&mut self) {
        let mut state = self.stalls.state();
        let deferred = self.deferred;
        state.change(now(), |s| {
            if deferred {
                s.deferred -= 1
            } else {
                s.calls -= 1
            }
        });
    }
}

/// Host work of unknown length that counts as a stall only once it has run `after`: a recording
/// that takes milliseconds, as most do, is what a title bound by it does all the time and stays
/// unmarked, while one that goes on for seconds (a scene's worth of indirect draws) holds the
/// title up like a compile does. [`Overrun::check`] is called as the work goes on; the mark
/// starts at the call that finds `after` passed and ends when the value drops.
pub struct Overrun<'a> {
    stalls: &'a Stalls,
    deferred: bool,
    start: Instant,
    after: Duration,
    busy: Option<Busy<'a>>,
}

impl<'a> Overrun<'a> {
    fn new(stalls: &'a Stalls, deferred: bool, after: Duration) -> Self {
        Overrun {
            stalls,
            deferred,
            start: Instant::now(),
            after,
            busy: None,
        }
    }

    /// Marks the work as busy if it has run for `after` by now.
    pub fn check(&mut self) {
        if self.busy.is_none() && self.start.elapsed() >= self.after {
            self.busy = Some(self.stalls.busy(self.deferred));
        }
    }
}

/// Starts timing host work that is marked [`busy`] only once it has run for `after` (see
/// [`Overrun`]). Like `busy`, a stall for title threads only while one waits for the GPU
/// thread, when called on it.
pub fn busy_after(after: Duration) -> Overrun<'static> {
    Overrun::new(&STALLS, GPU_THREAD.with(std::cell::Cell::get), after)
}

/// A title thread blocked on the GPU thread, until it drops.
pub struct Waiting<'a> {
    stalls: &'a Stalls,
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.stalls.state().change(now(), |s| s.waiters -= 1);
    }
}

thread_local! {
    static GPU_THREAD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Declares the calling thread the GPU thread: what it marks with [`busy`] holds the title up
/// only while a title thread is [`waiting`] for it.
pub fn mark_gpu_thread() {
    GPU_THREAD.with(|g| g.set(true));
}

/// A title thread is about to block on the GPU thread (a full queue, a drain), until the guard
/// drops: marked work on the GPU thread counts as a stall meanwhile. Not for any other wait.
pub fn waiting() -> Waiting<'static> {
    STALLS.waiting()
}

/// Events that a GPU-thread signal will set, with how many pending signals will set each.
static GPU_EVENTS: Mutex<Vec<(usize, u32)>> = Mutex::new(Vec::new());

fn gpu_events() -> MutexGuard<'static, Vec<(usize, u32)>> {
    GPU_EVENTS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Event `h` will be set by a signal the GPU thread reaches (a fence's `SetEventOnCompletion`
/// for an unreached value): a title thread waiting on it is [`waiting`] for that thread. Each
/// call is undone by one [`disarm_gpu_event`].
pub fn arm_gpu_event(h: usize) {
    let mut events = gpu_events();
    match events.iter_mut().find(|(e, _)| *e == h) {
        Some((_, n)) => *n += 1,
        None => events.push((h, 1)),
    }
}

/// The signal an [`arm_gpu_event`] call announced has set `h`, or will never come.
pub fn disarm_gpu_event(h: usize) {
    let mut events = gpu_events();
    if let Some(i) = events.iter().position(|(e, _)| *e == h) {
        events[i].1 -= 1;
        if events[i].1 == 0 {
            events.swap_remove(i);
        }
    }
}

/// Title threads blocked on the GPU thread now.
#[cfg(test)]
pub(crate) fn waiters() -> u32 {
    STALLS.state().waiters
}

/// Whether a wait on `handles` is a wait for the GPU thread: one of them is armed.
pub fn waits_for_gpu(handles: &[usize]) -> bool {
    let events = gpu_events();
    !events.is_empty() && handles.iter().any(|h| events.iter().any(|(e, _)| e == h))
}

/// Marks host work that holds the title up, until the guard drops. Not for waits on the GPU,
/// nor for anything a title bound by it does all the time.
pub fn busy() -> Busy<'static> {
    STALLS.busy(GPU_THREAD.with(std::cell::Cell::get))
}

/// `thread::sleep(duration)`, stretched past twice `duration` when a stall overlaps it.
pub(crate) fn sleep(duration: Duration) {
    static TRACE: OnceLock<bool> = OnceLock::new();
    match mode() {
        Mode::Off => crate::handles::suspend::blocking(|| thread::sleep(duration)),
        Mode::On => {
            let trace =
                *TRACE.get_or_init(|| std::env::var("NATIV64_STALL_TRACE").is_ok_and(|v| v == "1"));
            crate::handles::suspend::blocking(|| {
                STALLS.sleep_traced(duration, trace);
            })
        }
        Mode::Force => crate::handles::suspend::blocking(|| {
            thread::sleep(duration * 2 + MARGIN);
        }),
    }
}

/// A title thread's `Sleep` shorter than the one-second tick of hang detectors: what a title
/// polling for work of the GPU thread does between two looks (a main thread waiting for its
/// renderer's frame with `Sleep(1)`), with no object to wait on. While it lasts the thread
/// counts as blocked on the GPU thread ([`waiting`]): marked work there holds the title up.
/// A thread that sleeps for any other reason during such work only makes the detector's
/// sleeps longer while the work goes on.
pub(crate) fn short_sleep(duration: Duration) {
    if mode() == Mode::Off {
        crate::handles::suspend::blocking(|| thread::sleep(duration))
    } else {
        crate::handles::suspend::blocking(|| STALLS.short_sleep(duration))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NAP: Duration = Duration::from_millis(50);

    fn timed(stalls: &Stalls) -> Duration {
        let t = Instant::now();
        stalls.sleep(NAP);
        t.elapsed()
    }

    #[test]
    fn work_is_marked_only_after_it_overran() {
        let stalls = Stalls::new();
        let mut o = Overrun::new(&stalls, false, NAP);
        o.check();
        assert_eq!(stalls.state().calls, 0, "too early to be a stall");
        thread::sleep(NAP);
        o.check();
        o.check();
        assert_eq!(stalls.state().calls, 1, "marked once");
        drop(o);
        assert_eq!(stalls.state().calls, 0);
        // never checked past `after`: nothing was marked, nothing to undo
        drop(Overrun::new(&stalls, true, Duration::from_secs(3600)));
        assert_eq!(stalls.state().deferred, 0);
    }

    #[test]
    fn only_zero_turns_the_shim_off_and_force_forces_it() {
        assert_eq!(mode_of(None), Mode::On);
        assert_eq!(mode_of(Some("1")), Mode::On);
        assert_eq!(mode_of(Some("0")), Mode::Off);
        assert_eq!(mode_of(Some("force")), Mode::Force);
    }

    #[test]
    fn a_title_polling_with_short_sleeps_waits_on_the_gpu_threads_work() {
        // a main thread waiting for its renderer's frame: `Sleep(1)` between two looks, while
        // the GPU thread compiles (the title's hang watchdog fired on a cold cache this way)
        let stalls = Stalls::new();
        let nap = STALL * 2;
        let done = std::sync::atomic::AtomicBool::new(false);
        let poll = |stalls: &Stalls| {
            while !done.load(SeqCst) {
                stalls.short_sleep(Duration::from_millis(1));
            }
        };
        // without work on the GPU thread, polling is not a stall
        thread::scope(|s| {
            s.spawn(|| poll(&stalls));
            let t = Instant::now();
            let stretched = stalls.sleep(nap);
            let took = t.elapsed();
            done.store(true, SeqCst);
            assert!(!stretched && took < nap * 2, "{took:?}");
        });
        assert_eq!(stalls.state().waiters, 0);
        done.store(false, SeqCst);
        let busy = stalls.busy(true);
        thread::scope(|s| {
            s.spawn(|| poll(&stalls));
            let t = Instant::now();
            let stretched = stalls.sleep(nap);
            let took = t.elapsed();
            done.store(true, SeqCst);
            assert!(stretched && took >= nap * 2 + MARGIN, "{took:?}");
        });
        drop(busy);
    }

    #[test]
    fn overlap_needs_a_long_call_in_progress_or_one_ended_in_the_sleep() {
        let min = STALL.as_millis() as u64;
        let mut state = Stalls::new().state.into_inner().unwrap();
        assert!(!state.overlap(1, 10 * min));
        state.begin(1000);
        assert!(!state.overlap(1000, 1000 + min - 1));
        assert!(state.overlap(1000, 1000 + min));
        state.end(1000 + min - 1);
        assert!(!state.overlap(1000, 6000));
        state.begin(5000 - min);
        state.end(5000);
        assert!(state.overlap(4999, 6000));
        assert!(state.overlap(5000, 6000));
        assert!(!state.overlap(5001, 6001));
    }

    #[test]
    fn overlapping_calls_count_their_time_once_up_to_the_last_end() {
        let mut state = Stalls::new().state.into_inner().unwrap();
        // B starts during A and outlives it: its tail counts
        state.begin(100);
        state.begin(200);
        state.end(300);
        assert_eq!(state.spent(450), 350);
        state.end(500);
        assert_eq!(state.spent(900), 400);
        // together they were a stall, ended with the last one
        state.begin(1000);
        state.begin(1300);
        state.end(1400);
        state.end(1600);
        assert!(state.overlap(1600, 1700));
        assert_eq!(state.spent(1700), 1000);
    }

    #[test]
    fn a_reader_never_counts_a_call_twice() {
        let stalls = Stalls::new();
        let (start, from) = (Instant::now(), now());
        thread::scope(|s| {
            let calls: Vec<_> = (0..2)
                .map(|_| {
                    s.spawn(|| {
                        while start.elapsed() < NAP * 4 {
                            let _busy = stalls.busy(false);
                            thread::sleep(Duration::from_millis(1));
                        }
                    })
                })
                .collect();
            let mut last = 0;
            while !calls.iter().all(|c| c.is_finished()) {
                let (at, spent, _) = stalls.spent();
                assert!(spent >= last, "{spent} after {last}");
                assert!(spent <= at - from, "{spent} in {} ms", at - from);
                last = spent;
            }
        });
    }

    #[test]
    fn a_sleep_without_a_stall_keeps_its_duration() {
        let stalls = Stalls::new();
        assert!(timed(&stalls) < NAP * 2);
        // a short call is not a stall, during the sleep or before it
        drop(stalls.busy(false));
        let _short = stalls.busy(false);
        assert!(timed(&stalls) < NAP * 2);
    }

    #[test]
    fn a_sleep_during_a_stall_runs_past_twice_its_duration() {
        let stalls = Stalls::new();
        let busy = stalls.busy(false);
        thread::sleep(STALL);
        assert!(timed(&stalls) >= NAP * 2 + MARGIN);
        drop(busy);
    }

    #[test]
    fn a_stall_ending_inside_a_sleep_stretches_it() {
        let stalls = Stalls::new();
        let busy = stalls.busy(false);
        thread::sleep(STALL);
        let t = Instant::now();
        thread::scope(|s| {
            let sleeper = s.spawn(|| stalls.sleep(NAP * 4));
            thread::sleep(NAP);
            drop(busy);
            sleeper.join().unwrap();
        });
        assert!(t.elapsed() >= NAP * 8 + MARGIN);
        // once it is past, sleeps are ordinary again
        thread::sleep(NAP);
        assert!(timed(&stalls) < NAP * 2);
    }

    #[test]
    fn short_calls_that_add_up_to_a_stall_stretch_the_sleep() {
        let stalls = Stalls::new();
        let nap = STALL * 2;
        let t = Instant::now();
        thread::scope(|s| {
            let sleeper = s.spawn(|| stalls.sleep(nap));
            for _ in 0..4 {
                let _busy = stalls.busy(false);
                thread::sleep(STALL * 2 / 5);
            }
            sleeper.join().unwrap();
        });
        assert!(t.elapsed() >= nap * 2 + MARGIN);
        assert_eq!(stalls.summed.load(SeqCst), 1);
        // the calls before a sleep do not count in it
        let t = Instant::now();
        stalls.sleep(NAP);
        assert!(t.elapsed() < NAP * 2);
        assert!(stalls.spent().1 >= 4 * (STALL * 2 / 5).as_millis() as u64);
    }

    #[test]
    fn work_on_the_gpu_thread_stalls_only_while_a_title_thread_waits() {
        let stalls = Stalls::new();
        let busy = stalls.busy(true);
        thread::sleep(STALL);
        // nobody waits for it: the sleep keeps its duration
        assert!(timed(&stalls) < NAP * 2);
        assert_eq!(stalls.spent().1, 0);
        let waiting = stalls.waiting();
        thread::sleep(STALL);
        assert!(timed(&stalls) >= NAP * 2 + MARGIN);
        assert!(stalls.spent().1 >= STALL.as_millis() as u64);
        drop(waiting);
        // the wait ended with the work still going on: ordinary again
        assert!(!stalls.state().active());
        thread::sleep(STALL / 2);
        assert!(timed(&stalls) < NAP * 2);
        drop(busy);
    }

    #[test]
    fn a_nested_call_leaves_the_older_one_in_progress() {
        let stalls = Stalls::new();
        let outer = stalls.busy(false);
        thread::sleep(STALL);
        drop(stalls.busy(false));
        assert!(stalls.state().overlap(now() + 1, now()));
        drop(outer);
        assert!(!stalls.state().overlap(now() + 1, now()));
    }

    #[test]
    fn a_gpu_bound_frame_rhythm_keeps_the_sleeps() {
        let stalls = Stalls::new();
        let nap = STALL * 2;
        let done = std::sync::atomic::AtomicBool::new(false);
        thread::scope(|s| {
            // frames that wait for the GPU most of the time, with a little marked work
            s.spawn(|| {
                while !done.load(SeqCst) {
                    let busy = stalls.busy(false);
                    thread::sleep(Duration::from_millis(2));
                    drop(busy);
                    thread::sleep(Duration::from_millis(60));
                }
            });
            let t = Instant::now();
            stalls.sleep(nap);
            let took = t.elapsed();
            done.store(true, SeqCst);
            assert!(took < nap * 2, "{took:?}");
        });
        assert_eq!(stalls.summed.load(SeqCst), 0);
    }

    #[test]
    fn armed_events_are_counted_per_signal() {
        // handles no other test uses: the registry is the process's
        let (a, b) = (0x7ead_0001, 0x7ead_0002);
        assert!(!waits_for_gpu(&[a, b]));
        arm_gpu_event(a);
        arm_gpu_event(a);
        assert!(waits_for_gpu(&[b, a]));
        assert!(!waits_for_gpu(&[b]));
        disarm_gpu_event(a);
        assert!(waits_for_gpu(&[a]), "one signal still pending");
        disarm_gpu_event(a);
        disarm_gpu_event(a); // an extra disarm is ignored
        assert!(!waits_for_gpu(&[a]));
    }

    #[test]
    fn the_gpu_threads_work_is_timed_whether_waited_for_or_not() {
        let mut s = Stalls::new().state.into_inner().unwrap();
        s.change(10, |s| s.deferred += 1);
        assert!(!s.active(), "nobody waits");
        assert_eq!(s.gpu_spent(30), 20);
        s.change(40, |s| s.deferred -= 1);
        assert_eq!(s.gpu_spent(100), 30);
        assert_eq!(s.spent(100), 0, "not a stall: the title ran on");
    }

    #[test]
    fn a_traced_sleep_during_a_waited_stall_is_stretched() {
        let stalls = Stalls::new();
        let _busy = stalls.busy(true);
        let _waiting = stalls.waiting();
        let t = Instant::now();
        assert!(stalls.sleep_traced(STALL, true));
        assert!(t.elapsed() >= STALL * 2 + MARGIN);
    }
}
