//! Waitable timer objects of the handle table (`CreateWaitableTimerExW`, `SetWaitableTimer`, ...).
//!
//! * A timer is signaled when its due time passes. A manual-reset timer stays signaled until it
//!   is set again; a synchronization (auto-reset) timer is released by one successful wait, like
//!   an auto-reset event. A period makes it fire again every period.
//! * `SetWaitableTimer` always un-signals the timer and replaces any earlier setting. A negative
//!   due time is relative (100 ns units), a positive one is an absolute `FILETIME` (a time in the
//!   past fires at once), zero fires at once. `CancelWaitableTimer` only stops the future firings:
//!   the signaled state stays.
//! * One host thread per setting sleeps until the due time and signals under the kernel lock,
//!   exactly as `SetEvent` does. It holds the timer's shared state, not the object, and ends when
//!   the setting is replaced, cancelled or the last handle is closed (the object's `Drop`), which
//!   a generation counter tells it.
//! * A completion routine is accepted and never called: the waits here are not alertable (no
//!   APCs yet), as for the other objects.

use super::*;
use std::sync::Condvar;
use std::time::Duration;

pub const CREATE_WAITABLE_TIMER_MANUAL_RESET: u32 = 1;

struct TimerState {
    manual: bool,
    signaled: bool,
    /// Bumped by every setting, cancel and close: a firing thread of another generation ends.
    generation: u64,
}

pub(super) struct Shared {
    state: Mutex<TimerState>,
    waiters: Waiters,
    cv: Condvar,
}

pub struct TimerObj {
    shared: Arc<Shared>,
}

impl TimerObj {
    pub(super) fn waiters(&self) -> &Waiters {
        &self.shared.waiters
    }

    pub(super) fn signaled(&self) -> bool {
        lock(&self.shared.state).signaled
    }

    /// A successful wait took the timer: an auto-reset one is un-signaled.
    pub(super) fn taken(&self) {
        let mut s = lock(&self.shared.state);
        if !s.manual {
            s.signaled = false;
        }
    }
}

impl Drop for TimerObj {
    fn drop(&mut self) {
        let mut s = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        s.generation += 1;
        self.shared.cv.notify_all();
    }
}

pub fn create_timer(name: Option<String>, manual: bool) -> Handle {
    create(name, || {
        Object::Timer(TimerObj {
            shared: Arc::new(Shared {
                state: Mutex::new(TimerState {
                    manual,
                    signaled: false,
                    generation: 0,
                }),
                waiters: Waiters::default(),
                cv: Condvar::new(),
            }),
        })
    })
    .0
}

fn shared_of(h: Handle) -> Option<Arc<Shared>> {
    match kernel().get(h).as_deref() {
        Some(Object::Timer(t)) => Some(t.shared.clone()),
        _ => {
            set_last_error(ERROR_INVALID_HANDLE);
            None
        }
    }
}

/// The current time as a `FILETIME`.
fn filetime_now() -> i64 {
    let d = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    (crate::filetime::UNIX_EPOCH_AS_FILETIME + (d.as_nanos() / 100) as u64) as i64
}

/// How long from now a due time is: negative is relative, positive an absolute `FILETIME`.
fn delay_of(due: i64, now_ft: i64) -> Duration {
    let ticks = if due < 0 {
        due.unsigned_abs()
    } else {
        (due - now_ft).max(0) as u64
    };
    Duration::from_nanos(ticks.saturating_mul(100))
}

/// The firing thread of one setting.
fn run(shared: Arc<Shared>, generation: u64, first: Instant, period: Option<Duration>) {
    let mut next = first;
    loop {
        {
            let mut s = shared.state.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if s.generation != generation {
                    return;
                }
                let now = Instant::now();
                if now >= next {
                    break;
                }
                s = shared
                    .cv
                    .wait_timeout(s, next - now)
                    .unwrap_or_else(|e| e.into_inner())
                    .0;
            }
        }
        {
            let _k = kernel();
            let mut s = lock(&shared.state);
            if s.generation != generation {
                return;
            }
            s.signaled = true;
            drop(s);
            shared.waiters.wake();
        }
        let Some(p) = period else { return };
        // A late thread skips the periods it missed instead of firing in a burst.
        let now = Instant::now();
        while next <= now {
            next += p.max(Duration::from_millis(1));
        }
    }
}

/// `SetWaitableTimer`: `due` as described above, `period_ms` 0 for a one-shot timer.
pub fn set_timer(h: Handle, due: i64, period_ms: i32) -> bool {
    if period_ms < 0 {
        set_last_error(ERROR_INVALID_PARAMETER);
        return false;
    }
    let Some(shared) = shared_of(h) else {
        return false;
    };
    let generation = {
        let _k = kernel();
        let mut s = lock(&shared.state);
        s.generation += 1;
        s.signaled = false;
        shared.cv.notify_all();
        s.generation
    };
    let first = Instant::now() + delay_of(due, filetime_now());
    let period = (period_ms > 0).then(|| Duration::from_millis(period_ms as u64));
    let sh = shared.clone();
    if std::thread::Builder::new()
        .name("waitable-timer".into())
        .spawn(move || run(sh, generation, first, period))
        .is_err()
    {
        set_last_error(8); // ERROR_NOT_ENOUGH_MEMORY
        return false;
    }
    true
}

/// `CancelWaitableTimer`: no more firings; the signaled state is kept.
pub fn cancel_timer(h: Handle) -> bool {
    let Some(shared) = shared_of(h) else {
        return false;
    };
    let _k = kernel();
    lock(&shared.state).generation += 1;
    shared.cv.notify_all();
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    const REL_MS: i64 = -10_000;

    fn last_error() -> u32 {
        // SAFETY: reads the calling thread's last error.
        unsafe { crate::api_ms_win_core_errorhandling::GetLastError() }
    }

    fn wait_ms(h: Handle, ms: u32) -> u32 {
        wait(&[h], false, ms)
    }

    #[test]
    fn a_relative_timer_fires_once_and_auto_resets() {
        let t = create_timer(None, false);
        assert_ne!(t, 0);
        assert_eq!(wait_ms(t, 20), WAIT_TIMEOUT);
        assert!(set_timer(t, 40 * REL_MS, 0));
        assert_eq!(wait_ms(t, 5), WAIT_TIMEOUT);
        assert_eq!(wait_ms(t, 2000), WAIT_OBJECT_0);
        // Released by that one wait; and it was one-shot.
        assert_eq!(wait_ms(t, 120), WAIT_TIMEOUT);
        close_handle(t);
    }

    #[test]
    fn a_manual_timer_stays_signaled_until_set_again() {
        let t = create_timer(None, true);
        assert!(set_timer(t, 10 * REL_MS, 0));
        assert_eq!(wait_ms(t, 2000), WAIT_OBJECT_0);
        assert_eq!(wait_ms(t, 0), WAIT_OBJECT_0);
        assert!(set_timer(t, 10_000 * REL_MS, 0));
        assert_eq!(wait_ms(t, 0), WAIT_TIMEOUT);
        close_handle(t);
    }

    #[test]
    fn a_periodic_timer_fires_again() {
        let t = create_timer(None, false);
        assert!(set_timer(t, 10 * REL_MS, 30));
        for _ in 0..3 {
            assert_eq!(wait_ms(t, 2000), WAIT_OBJECT_0);
        }
        assert!(cancel_timer(t));
        assert_eq!(wait_ms(t, 150), WAIT_TIMEOUT);
        close_handle(t);
    }

    #[test]
    fn cancel_stops_a_pending_firing_but_keeps_the_signal() {
        let t = create_timer(None, true);
        assert!(set_timer(t, 60 * REL_MS, 0));
        assert!(cancel_timer(t));
        assert_eq!(wait_ms(t, 200), WAIT_TIMEOUT);
        assert!(set_timer(t, 0, 0));
        assert_eq!(wait_ms(t, 2000), WAIT_OBJECT_0);
        assert!(cancel_timer(t));
        assert_eq!(wait_ms(t, 0), WAIT_OBJECT_0);
        close_handle(t);
    }

    #[test]
    fn setting_again_replaces_the_earlier_setting() {
        let t = create_timer(None, true);
        assert!(set_timer(t, 50 * REL_MS, 0));
        assert!(set_timer(t, 100_000 * REL_MS, 0));
        assert_eq!(wait_ms(t, 200), WAIT_TIMEOUT);
        close_handle(t);
    }

    #[test]
    fn absolute_times_fire_at_that_time_or_at_once_when_past() {
        let t = create_timer(None, true);
        let now = filetime_now();
        assert!(set_timer(t, now + 40 * 10_000, 0));
        assert_eq!(wait_ms(t, 0), WAIT_TIMEOUT);
        assert_eq!(wait_ms(t, 2000), WAIT_OBJECT_0);
        assert!(set_timer(t, now - 10_000_000, 0));
        assert_eq!(wait_ms(t, 2000), WAIT_OBJECT_0);
        close_handle(t);
    }

    #[test]
    fn bad_arguments_and_handles_fail() {
        let t = create_timer(None, false);
        assert!(!set_timer(t, 0, -1));
        assert_eq!(last_error(), ERROR_INVALID_PARAMETER);
        let e = create_event(None, true, false);
        assert!(!set_timer(e, 0, 0));
        assert_eq!(last_error(), ERROR_INVALID_HANDLE);
        assert!(!cancel_timer(0x7770));
        close_handle(t);
        close_handle(e);
    }

    #[test]
    fn a_named_timer_is_shared_and_a_waiter_wakes() {
        let a = create_timer(Some("t-shared".into()), true);
        let b = create_timer(Some("t-shared".into()), true);
        assert_eq!(last_error(), ERROR_ALREADY_EXISTS);
        let w = std::thread::spawn(move || wait_ms(b, 5000));
        std::thread::sleep(Duration::from_millis(30));
        assert!(set_timer(a, 20 * REL_MS, 0));
        assert_eq!(w.join().unwrap(), WAIT_OBJECT_0);
        close_handle(a);
    }
}
