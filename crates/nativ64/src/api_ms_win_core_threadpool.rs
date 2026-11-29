//! `api-ms-win-core-threadpool`: the work/timer/wait objects and the pool their callbacks run on.
//!
//! The importers and their call sites fix the contract (`XCurl.dll` is the busiest client; its
//! timer and wait paths at image offsets 0x1800063d0-0x1800064e4 are the reference here):
//!
//! * A callback is `(PTP_CALLBACK_INSTANCE instance, PVOID context, object)`. The instance is
//!   what `CallbackMayRunLong` and `DisassociateCurrentThreadFromCallback` take; the same callback
//!   re-arms its wait object from inside itself, so a second `SetThreadpoolWait` can arrive while
//!   the previous wait's callback is still running.
//! * `SetThreadpoolTimer(timer, pftDueTime, msPeriod, msWindowLength)` takes a `FILETIME` in 100 ns
//!   units: negative is relative to now (the caller multiplies its milliseconds by -10000), zero
//!   period is a one-shot, a NULL due time cancels. The window length only ever hints at batching,
//!   which this pool does not need.
//! * `SetThreadpoolWait(wait, hEvent, pftTimeout)`: NULL event cancels; a NULL timeout waits
//!   forever. A fired wait is not re-armed by itself.
//! * `WaitForThreadpool{Work,Timer,Wait}Callbacks(object, cancel)` waits for running callbacks and,
//!   with `cancel` set, drops the ones still pending.
//!
//! The callbacks run on a small fixed pool of host threads created on first use (the console
//! pool is larger, but a fixed set is enough for the middleware's timers and waits and keeps the
//! behaviour deterministic). Each callback gets a real callback instance so the `CallbackMayRunLong`
//! / `Disassociate…` pair sees the pointer it expects.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::handles::{self, Handle};

const WAIT_OBJECT_0: u32 = 0;
const WAIT_TIMEOUT: u32 = 0x102;

/// How many host threads the pool keeps. The middleware uses the pool for short callbacks; a
/// handful of threads is enough, and `CallbackMayRunLong` only reports that it *may* run long.
fn worker_count() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get().clamp(2, 8))
        .unwrap_or(4)
}

/// A callback instance, opaque to the caller. One exists per callback invocation.
#[repr(C)]
pub struct CallbackInstance {
    _private: usize,
}

type WorkCallback = unsafe extern "win64" fn(*mut CallbackInstance, *mut c_void, *mut Work);
type TimerCallback = unsafe extern "win64" fn(*mut CallbackInstance, *mut c_void, *mut Timer);
type WaitCallback = unsafe extern "win64" fn(*mut CallbackInstance, *mut c_void, *mut Wait);

// ---------------------------------------------------------------- the pool

enum Job {
    Work(Arc<Work>),
    Legacy(usize, usize),
}

struct Pool {
    jobs: Mutex<VecDeque<Job>>,
    ready: Condvar,
}

static POOL: OnceLock<&'static Pool> = OnceLock::new();

fn pool() -> &'static Pool {
    POOL.get_or_init(|| {
        let pool: &'static Pool = Box::leak(Box::new(Pool {
            jobs: Mutex::new(VecDeque::new()),
            ready: Condvar::new(),
        }));
        for _ in 0..worker_count() {
            std::thread::spawn(move || worker_loop(pool));
        }
        pool
    })
}

fn submit(job: Job) {
    let pool = pool();
    let mut q = pool.jobs.lock().unwrap_or_else(|e| e.into_inner());
    q.push_back(job);
    pool.ready.notify_one();
}

fn worker_loop(pool: &'static Pool) {
    loop {
        let job = {
            let mut q = pool.jobs.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if let Some(job) = q.pop_front() {
                    break job;
                }
                q = pool.ready.wait(q).unwrap_or_else(|e| e.into_inner());
            }
        };
        match job {
            Job::Legacy(function, context) => {
                let f: unsafe extern "win64" fn(*mut c_void) =
                    unsafe { std::mem::transmute(function) };
                let mut instance = CallbackInstance { _private: 0 };
                // The legacy callback has no instance argument; keep the object for symmetry.
                let _ = &mut instance;
                unsafe { f(context as *mut c_void) };
            }
            Job::Work(work) => work.run(),
        }
    }
}

// ---------------------------------------------------------------- work objects

#[derive(Default)]
struct WorkState {
    pending: u32,
    running: u32,
    closed: bool,
}

/// `PTP_WORK`.
#[repr(C)]
pub struct Work {
    callback: WorkCallback,
    context: usize,
    state: Mutex<WorkState>,
    done: Condvar,
}

impl Work {
    fn run(self: &Arc<Self>) {
        {
            let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if s.pending == 0 {
                // cancelled by WaitForThreadpoolWorkCallbacks
                self.done.notify_all();
                return;
            }
            s.pending -= 1;
            s.running += 1;
        }
        let mut instance = CallbackInstance { _private: 0 };
        unsafe {
            (self.callback)(
                &mut instance,
                self.context as *mut c_void,
                Arc::as_ptr(self) as *mut Work,
            )
        };
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.running -= 1;
        self.done.notify_all();
    }

    fn wait(&self, cancel: bool) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if cancel {
            s.pending = 0;
        }
        while s.pending > 0 || s.running > 0 {
            s = self.done.wait(s).unwrap_or_else(|e| e.into_inner());
        }
    }
}

// ---------------------------------------------------------------- timer objects

#[derive(Default)]
struct TimerState {
    /// When the callback is next due; `None` disarms.
    due: Option<Instant>,
    period: u32,
    pending: u32,
    running: u32,
    closed: bool,
}

/// `PTP_TIMER`.
#[repr(C)]
pub struct Timer {
    callback: TimerCallback,
    context: usize,
    state: Mutex<TimerState>,
    changed: Condvar,
    done: Condvar,
}

impl Timer {
    /// Runs on its own thread: sleeps to the due time, fires, reschedules when periodic.
    fn thread(self: &Arc<Self>) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            let due = match s.due {
                Some(due) => due,
                None => {
                    if s.closed {
                        return;
                    }
                    s = self.changed.wait(s).unwrap_or_else(|e| e.into_inner());
                    continue;
                }
            };
            let now = Instant::now();
            if due > now {
                let (next, _) = self
                    .changed
                    .wait_timeout(s, due - now)
                    .unwrap_or_else(|e| e.into_inner());
                s = next;
                continue;
            }
            // Fire: the period controls whether it comes back.
            s.due = if s.period > 0 {
                Some(now + Duration::from_millis(u64::from(s.period)))
            } else {
                None
            };
            s.pending += 1;
            s.running += 1;
            drop(s);
            let mut instance = CallbackInstance { _private: 0 };
            unsafe {
                (self.callback)(
                    &mut instance,
                    self.context as *mut c_void,
                    Arc::as_ptr(self) as *mut Timer,
                )
            };
            s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            s.pending -= 1;
            s.running -= 1;
            self.done.notify_all();
        }
    }

    fn wait(&self, cancel: bool) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if cancel {
            s.due = None;
        }
        while s.pending > 0 || s.running > 0 {
            s = self.done.wait(s).unwrap_or_else(|e| e.into_inner());
        }
    }
}

// ---------------------------------------------------------------- wait objects

#[derive(Default)]
struct WaitState {
    /// The armed event and its timeout in milliseconds (`u32::MAX` = forever).
    armed: Option<(Handle, u32)>,
    generation: u64,
    running: u32,
    closed: bool,
}

/// `PTP_WAIT`.
#[repr(C)]
pub struct Wait {
    callback: WaitCallback,
    context: usize,
    state: Mutex<WaitState>,
    changed: Condvar,
    done: Condvar,
}

impl Wait {
    /// Runs on its own thread: waits for the armed event, fires the callback, and waits to be
    /// re-armed (a fired wait is one-shot, as on Windows).
    fn thread(self: &Arc<Self>) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            let Some((event, timeout)) = s.armed else {
                if s.closed {
                    return;
                }
                s = self.changed.wait(s).unwrap_or_else(|e| e.into_inner());
                continue;
            };
            let generation = s.generation;
            drop(s);
            let result = handles::wait(&[event], false, timeout);
            s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if s.generation != generation {
                // re-armed or disarmed while we waited: start over with the new state
                continue;
            }
            if result == WAIT_OBJECT_0 || result == WAIT_TIMEOUT {
                s.armed = None;
                s.running += 1;
                drop(s);
                let mut instance = CallbackInstance { _private: 0 };
                unsafe {
                    (self.callback)(
                        &mut instance,
                        self.context as *mut c_void,
                        Arc::as_ptr(self) as *mut Wait,
                    )
                };
                s = self.state.lock().unwrap_or_else(|e| e.into_inner());
                s.running -= 1;
                self.done.notify_all();
            }
            // WAIT_FAILED (a closed event) disarms.
            else {
                s.armed = None;
            }
        }
    }

    fn wait(&self, cancel: bool) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if cancel {
            s.armed = None;
            s.generation += 1;
        }
        while s.running > 0 {
            s = self.done.wait(s).unwrap_or_else(|e| e.into_inner());
        }
    }
}

// ---------------------------------------------------------------- FILETIME due times

/// A `FILETIME` in 100 ns units: negative is relative to now, positive is since 1601-01-01.
fn due_time(pft: *const u64) -> Option<Instant> {
    if pft.is_null() {
        return None;
    }
    // SAFETY: the caller passes a FILETIME pointer it owns.
    let ft = unsafe { pft.read_unaligned() } as i64;
    if ft < 0 {
        return Some(Instant::now() + Duration::from_nanos((ft.unsigned_abs()) * 100));
    }
    // 11644473600 seconds between 1601 and 1970.
    let unix_100ns = (ft as u64).saturating_sub(11_644_473_600 * 10_000_000);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let target = Duration::from_nanos(unix_100ns * 100);
    Some(Instant::now() + target.saturating_sub(now))
}

fn timeout_ms(pft: *const u64) -> u32 {
    match due_time(pft) {
        None => u32::MAX,
        Some(at) => u32::try_from(at.saturating_duration_since(Instant::now()).as_millis())
            .unwrap_or(u32::MAX - 1)
            .max(1),
    }
}

/// Queues a legacy `QueueUserWorkItem` callback on the same pool (called by the legacy module).
pub fn submit_legacy(function: usize, context: usize) -> bool {
    if function == 0 {
        return false;
    }
    submit(Job::Legacy(function, context));
    true
}

// ---------------------------------------------------------------- exports

static FREE_WHEN_CALLED: AtomicUsize = AtomicUsize::new(0);

win32! {
    module "api-ms-win-core-threadpool" => "kernel32";

    Native fn CreateThreadpoolWork(callback: usize, context: *mut c_void, _env: *const c_void) -> *mut Work {
        if callback == 0 {
            return std::ptr::null_mut();
        }
        let work = Arc::new(Work {
            // SAFETY: the importer passes a callback of this shape.
            callback: unsafe { std::mem::transmute::<usize, WorkCallback>(callback) },
            context: context as usize,
            state: Mutex::new(WorkState::default()),
            done: Condvar::new(),
        });
        Arc::into_raw(work) as *mut Work
    }
    Native fn SubmitThreadpoolWork(work: *mut Work) {
        if work.is_null() {
            return;
        }
        // Take one more strong reference for the queued job; the caller keeps the one it owns.
        // SAFETY: the pointer is a live Arc<Work> from CreateThreadpoolWork.
        unsafe { Arc::increment_strong_count(work) };
        let arc = unsafe { Arc::from_raw(work) };
        {
            let mut s = arc.state.lock().unwrap_or_else(|e| e.into_inner());
            if s.closed {
                return;
            }
            s.pending += 1;
        }
        submit(Job::Work(arc));
    }
    Native fn WaitForThreadpoolWorkCallbacks(work: *mut Work, cancel: i32) {
        if work.is_null() {
            return;
        }
        // SAFETY: a live Arc<Work>.
        unsafe { (*work).wait(cancel != 0) };
    }
    Native fn CloseThreadpoolWork(work: *mut Work) {
        if work.is_null() {
            return;
        }
        {
            // SAFETY: a live Arc<Work>.
            let w = unsafe { &*work };
            let mut s = w.state.lock().unwrap_or_else(|e| e.into_inner());
            s.closed = true;
        }
        // SAFETY: drops the reference created by CreateThreadpoolWork; queued jobs hold theirs.
        drop(unsafe { Arc::from_raw(work) });
    }

    Native fn CreateThreadpoolTimer(callback: usize, context: *mut c_void, _env: *const c_void) -> *mut Timer {
        if callback == 0 {
            return std::ptr::null_mut();
        }
        let timer = Arc::new(Timer {
            // SAFETY: the importer passes a callback of this shape.
            callback: unsafe { std::mem::transmute::<usize, TimerCallback>(callback) },
            context: context as usize,
            state: Mutex::new(TimerState::default()),
            changed: Condvar::new(),
            done: Condvar::new(),
        });
        let thread = Arc::clone(&timer);
        std::thread::spawn(move || thread.thread());
        Arc::into_raw(timer) as *mut Timer
    }
    Native fn SetThreadpoolTimer(timer: *mut Timer, due: *const u64, period: u32, _window: u32) {
        if timer.is_null() {
            return;
        }
        // SAFETY: a live Arc<Timer>.
        let t = unsafe { &*timer };
        let mut s = t.state.lock().unwrap_or_else(|e| e.into_inner());
        s.due = due_time(due);
        s.period = if due.is_null() { 0 } else { period };
        t.changed.notify_all();
    }
    Native fn WaitForThreadpoolTimerCallbacks(timer: *mut Timer, cancel: i32) {
        if timer.is_null() {
            return;
        }
        // SAFETY: a live Arc<Timer>.
        unsafe { (*timer).wait(cancel != 0) };
    }
    Native fn CloseThreadpoolTimer(timer: *mut Timer) {
        if timer.is_null() {
            return;
        }
        {
            // SAFETY: a live Arc<Timer>.
            let t = unsafe { &*timer };
            let mut s = t.state.lock().unwrap_or_else(|e| e.into_inner());
            s.closed = true;
            s.due = None;
            t.changed.notify_all();
        }
        // SAFETY: drops the reference created by CreateThreadpoolTimer; its thread holds one too.
        drop(unsafe { Arc::from_raw(timer) });
    }

    Native fn CreateThreadpoolWait(callback: usize, context: *mut c_void, _env: *const c_void) -> *mut Wait {
        if callback == 0 {
            return std::ptr::null_mut();
        }
        let wait = Arc::new(Wait {
            // SAFETY: the importer passes a callback of this shape.
            callback: unsafe { std::mem::transmute::<usize, WaitCallback>(callback) },
            context: context as usize,
            state: Mutex::new(WaitState::default()),
            changed: Condvar::new(),
            done: Condvar::new(),
        });
        let thread = Arc::clone(&wait);
        std::thread::spawn(move || thread.thread());
        Arc::into_raw(wait) as *mut Wait
    }
    Native fn SetThreadpoolWait(wait: *mut Wait, event: Handle, timeout: *const u64) {
        if wait.is_null() {
            return;
        }
        // SAFETY: a live Arc<Wait>.
        let w = unsafe { &*wait };
        let mut s = w.state.lock().unwrap_or_else(|e| e.into_inner());
        s.generation += 1;
        s.armed = if event == 0 { None } else { Some((event, timeout_ms(timeout))) };
        w.changed.notify_all();
    }
    Native fn WaitForThreadpoolWaitCallbacks(wait: *mut Wait, cancel: i32) {
        if wait.is_null() {
            return;
        }
        // SAFETY: a live Arc<Wait>.
        unsafe { (*wait).wait(cancel != 0) };
    }
    Native fn CloseThreadpoolWait(wait: *mut Wait) {
        if wait.is_null() {
            return;
        }
        {
            // SAFETY: a live Arc<Wait>.
            let w = unsafe { &*wait };
            let mut s = w.state.lock().unwrap_or_else(|e| e.into_inner());
            s.closed = true;
            s.armed = None;
            s.generation += 1;
            w.changed.notify_all();
        }
        // SAFETY: drops the reference created by CreateThreadpoolWait; its thread holds one too.
        drop(unsafe { Arc::from_raw(wait) });
    }

    Native fn CallbackMayRunLong(instance: *mut CallbackInstance) -> i32 {
        (!instance.is_null()) as i32
    }
    Native fn DisassociateCurrentThreadFromCallback(instance: *mut CallbackInstance) {
        let _ = instance;
    }
    Native fn FreeLibraryWhenCallbackReturns(instance: *mut CallbackInstance, module: usize) {
        let _ = instance;
        FREE_WHEN_CALLED.store(module, Ordering::Relaxed);
        // The host never unloads a guest module from a callback (the loader keeps its images for
        // the process lifetime), so there is nothing to do here beyond accepting the call.
    }
}

/// Set by `FreeLibraryWhenCallbackReturns` (diagnostics).
pub fn free_library_when_callback_returns_requested() -> usize {
    FREE_WHEN_CALLED.load(Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    static WORK_CALLS: AtomicU32 = AtomicU32::new(0);
    static WORK_ARG: AtomicUsize = AtomicUsize::new(0);
    static TIMER_CALLS: AtomicU32 = AtomicU32::new(0);
    static ONCE_CALLS: AtomicU32 = AtomicU32::new(0);
    static WAIT_CALLS: AtomicU32 = AtomicU32::new(0);
    static LEGACY_CALLS: AtomicU32 = AtomicU32::new(0);
    static INSTANCE_SEEN: AtomicUsize = AtomicUsize::new(0);

    unsafe extern "win64" fn work_cb(
        instance: *mut CallbackInstance,
        context: *mut c_void,
        work: *mut Work,
    ) {
        INSTANCE_SEEN.store(instance as usize, Ordering::SeqCst);
        WORK_ARG.store(context as usize ^ work as usize, Ordering::SeqCst);
        WORK_CALLS.fetch_add(1, Ordering::SeqCst);
    }
    unsafe extern "win64" fn timer_cb(_: *mut CallbackInstance, _: *mut c_void, _: *mut Timer) {
        TIMER_CALLS.fetch_add(1, Ordering::SeqCst);
    }
    unsafe extern "win64" fn once_cb(_: *mut CallbackInstance, _: *mut c_void, _: *mut Timer) {
        ONCE_CALLS.fetch_add(1, Ordering::SeqCst);
    }
    unsafe extern "win64" fn wait_cb(_: *mut CallbackInstance, _: *mut c_void, _: *mut Wait) {
        WAIT_CALLS.fetch_add(1, Ordering::SeqCst);
    }
    unsafe extern "win64" fn legacy_cb(_: *mut c_void) {
        LEGACY_CALLS.fetch_add(1, Ordering::SeqCst);
    }

    fn spin_until(f: impl Fn() -> bool) -> bool {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(5) {
            if f() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        f()
    }

    #[test]
    fn a_work_object_runs_and_waits() {
        unsafe {
            WORK_CALLS.store(0, Ordering::SeqCst);
            let w = CreateThreadpoolWork(
                work_cb as *const () as usize,
                0x1234 as *mut c_void,
                std::ptr::null(),
            );
            assert!(!w.is_null());
            SubmitThreadpoolWork(w);
            WaitForThreadpoolWorkCallbacks(w, 0);
            assert_eq!(WORK_CALLS.load(Ordering::SeqCst), 1);
            assert_ne!(
                INSTANCE_SEEN.load(Ordering::SeqCst),
                0,
                "a callback instance is passed"
            );
            CloseThreadpoolWork(w);
            // closing and waiting an idle object is harmless
            let w = CreateThreadpoolWork(
                work_cb as *const () as usize,
                std::ptr::null_mut(),
                std::ptr::null(),
            );
            WaitForThreadpoolWorkCallbacks(w, 1);
            CloseThreadpoolWork(w);
        }
    }

    #[test]
    fn a_relative_timer_fires_once_and_cancels() {
        ONCE_CALLS.store(0, Ordering::SeqCst);
        let t = unsafe {
            CreateThreadpoolTimer(
                once_cb as *const () as usize,
                std::ptr::null_mut(),
                std::ptr::null(),
            )
        };
        assert!(!t.is_null());
        // -10 ms in 100 ns units, as the importer computes it
        let due = (-100_000i64) as u64;
        unsafe { SetThreadpoolTimer(t, &due, 0, 0) };
        assert!(spin_until(|| ONCE_CALLS.load(Ordering::SeqCst) == 1));
        // a one-shot does not repeat
        std::thread::sleep(Duration::from_millis(60));
        assert_eq!(ONCE_CALLS.load(Ordering::SeqCst), 1);
        unsafe {
            // a NULL due time cancels everything pending
            SetThreadpoolTimer(t, std::ptr::null(), 0, 0);
            WaitForThreadpoolTimerCallbacks(t, 1);
            CloseThreadpoolTimer(t);
        }
    }

    #[test]
    fn a_periodic_timer_repeats() {
        unsafe {
            TIMER_CALLS.store(0, Ordering::SeqCst);
            let t = CreateThreadpoolTimer(
                timer_cb as *const () as usize,
                std::ptr::null_mut(),
                std::ptr::null(),
            );
            let due = (-1_000i64) as u64; // 100 µs
            SetThreadpoolTimer(t, &due, 5, 0);
            assert!(spin_until(|| TIMER_CALLS.load(Ordering::SeqCst) >= 3));
            SetThreadpoolTimer(t, std::ptr::null(), 0, 0);
            WaitForThreadpoolTimerCallbacks(t, 1);
            CloseThreadpoolTimer(t);
        }
    }

    #[test]
    fn a_wait_object_fires_on_its_event() {
        WAIT_CALLS.store(0, Ordering::SeqCst);
        let event = unsafe {
            crate::api_ms_win_core_synch::CreateEventW(std::ptr::null(), 1, 0, std::ptr::null())
        };
        assert_ne!(event, 0);
        let w = unsafe {
            CreateThreadpoolWait(
                wait_cb as *const () as usize,
                std::ptr::null_mut(),
                std::ptr::null(),
            )
        };
        assert!(!w.is_null());
        unsafe {
            SetThreadpoolWait(w, event, std::ptr::null());
            crate::api_ms_win_core_synch::SetEvent(event);
        }
        assert!(spin_until(|| WAIT_CALLS.load(Ordering::SeqCst) >= 1));
        // disarmed after firing: the event stays set without another callback
        std::thread::sleep(Duration::from_millis(40));
        assert_eq!(WAIT_CALLS.load(Ordering::SeqCst), 1);
        unsafe {
            SetThreadpoolWait(w, 0, std::ptr::null());
            WaitForThreadpoolWaitCallbacks(w, 1);
            CloseThreadpoolWait(w);
            crate::api_ms_win_core_handle::CloseHandle(event);
        }
    }

    #[test]
    fn callback_instance_calls_are_accepted() {
        let mut instance = CallbackInstance { _private: 0 };
        unsafe {
            assert_eq!(CallbackMayRunLong(&mut instance), 1);
            DisassociateCurrentThreadFromCallback(&mut instance);
            assert_eq!(CallbackMayRunLong(std::ptr::null_mut()), 0);
            FreeLibraryWhenCallbackReturns(&mut instance, 0x1000);
        }
        assert_eq!(free_library_when_callback_returns_requested(), 0x1000);
    }

    #[test]
    fn legacy_queue_user_work_item_runs() {
        LEGACY_CALLS.store(0, Ordering::SeqCst);
        let ok = unsafe {
            crate::api_ms_win_core_threadpool_legacy::QueueUserWorkItem(
                legacy_cb as *const () as usize,
                std::ptr::null_mut(),
                0,
            )
        };
        assert_eq!(ok, 1);
        assert!(spin_until(|| LEGACY_CALLS.load(Ordering::SeqCst) == 1));
    }
}
