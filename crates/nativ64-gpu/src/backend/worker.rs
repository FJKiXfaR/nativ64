//! The GPU thread (docs/gpu.md, "Asynchronous queue"): the title's threads hand submissions,
//! presents and queue signals over and return; one thread replays them on the backend, each
//! completed on the GPU before the next, so a fence moves only once the work before it is
//! done. Items of one queue run in submission order; a queue whose oldest item is a fence `Wait`
//! or a list at a `Wait{32,64}BitValueX` not reached yet is passed over for the other queues.
//! `NATIV64_GPU_SYNC=1` (and unit tests) run them on the calling thread.

use crate::d3d12::command::{Command, Rect};
use crate::d3d12::fence;
use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Once, OnceLock};
use std::time::{Duration, Instant};

/// What the GPU thread runs. The `usize` after each variant's tag is the queue object that
/// submitted it (0 when unknown).
pub enum Work {
    /// A submission's recorded lists, and the upload memory their commands point into (the
    /// lists may be reset at once, so the submission owns it until replayed).
    Execute(usize, Vec<Vec<Command>>, Vec<Arc<[u8]>>),
    /// `PresentX` planes.
    Present(usize, Vec<(usize, Option<Rect>)>),
    /// A queue `Signal`: the fence object (referenced while queued) and its new value.
    Signal(usize, usize, u64),
    /// A queue `Wait`: the fence object (referenced while queued) and the value it must reach
    /// before the queue's later items run.
    Wait(usize, usize, u64),
}

/// The most items queued at once: a submitting thread waits past it.
const MAX_QUEUED: usize = 256;

/// How long the oldest item may stay blocked, with nothing else runnable, before it runs anyway.
const VALVE: Duration = Duration::from_secs(2);

/// How often a blocked queue re-reads the memory its waits watch: the title's CPU writes do
/// not wake the GPU thread.
const POLL: Duration = Duration::from_millis(1);

struct Item<W> {
    w: W,
    seq: u64,
    /// The hold, once `ready` said no.
    held: Option<Held>,
}

/// A hold in progress, for its log line.
struct Held {
    since: Instant,
    /// What the item waited for when it was held.
    what: String,
    /// Items completed at the last check that said no: the one that released it came after.
    done: u64,
}

/// How a hold ended: the item or the CPU that released it, given the items completed at the last
/// check that said no and now, and the last of them.
fn released_by(before: u64, now: u64, last: &str) -> String {
    match now.saturating_sub(before) {
        // a write or signal of the title's CPU, between two polls
        0 => "the CPU".into(),
        // items are named only when tracing
        1 if last.is_empty() => "an item".into(),
        n if last.is_empty() => format!("one of {n} items"),
        1 => last.into(),
        n => format!("one of the {n} items up to {last}"),
    }
}

struct State<W> {
    items: VecDeque<Item<W>>,
    /// Sequence number and queue of the items being run.
    running: Vec<(u64, usize)>,
    /// Presents queued or running.
    presents: usize,
    /// The next sequence number: a drain waits for items below the value it saw, not for
    /// an empty queue, which other threads may keep filling. Items do not run in push order.
    pushed: u64,
    /// Since when nothing was runnable though items are queued.
    blocked_since: Option<Instant>,
    /// Items completed, and the name of the last one.
    done: u64,
    last: String,
    /// Held items that ran once ready, and forced ones (for the logs).
    resolved: u64,
    forced: u64,
}

/// A FIFO of work served by one thread, with back-pressure on presents (`frames` at most in
/// flight) and on its length. Per queue the order is the push order; across queues an item
/// that is not `ready` is passed over.
pub(crate) struct Fifo<W> {
    state: Mutex<State<W>>,
    cv: Condvar,
    frames: fn() -> usize,
    is_present: fn(&W) -> bool,
    queue: fn(&W) -> usize,
    ready: fn(&W) -> bool,
    /// What the item waits for, for the log of a hold.
    describe: fn(&W) -> String,
    /// The item's kind and queue, for the log of the hold it releases.
    name: fn(&W) -> String,
    /// Whether each item run is named: a string per item, so only when tracing (a field so
    /// tests can force it).
    pub(crate) named: fn() -> bool,
    /// The valve's delay (a field so tests can shorten it).
    pub(crate) limit: Duration,
}

impl<W> Fifo<W> {
    pub(crate) const fn new(
        frames: fn() -> usize,
        is_present: fn(&W) -> bool,
        queue: fn(&W) -> usize,
        ready: fn(&W) -> bool,
        describe: fn(&W) -> String,
        name: fn(&W) -> String,
    ) -> Self {
        Fifo {
            state: Mutex::new(State {
                items: VecDeque::new(),
                running: Vec::new(),
                presents: 0,
                pushed: 0,
                blocked_since: None,
                done: 0,
                last: String::new(),
                resolved: 0,
                forced: 0,
            }),
            cv: Condvar::new(),
            frames,
            is_present,
            queue,
            ready,
            describe,
            name,
            named: trace,
            limit: VALVE,
        }
    }

    fn lock(&self) -> MutexGuard<'_, State<W>> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn wait<'a>(&self, s: MutexGuard<'a, State<W>>) -> MutexGuard<'a, State<W>> {
        self.cv.wait(s).unwrap_or_else(|e| e.into_inner())
    }

    /// Queues `w`, first waiting while the queue is full or, for a present, while `frames`
    /// presents are in flight.
    pub(crate) fn push(&self, w: W) {
        let present = (self.is_present)(&w);
        let frames = (self.frames)().max(1);
        let mut s = self.lock();
        // blocked on the GPU thread: its compiles and imports now hold the title up
        let mut held = None;
        while s.items.len() >= MAX_QUEUED || (present && s.presents >= frames) {
            held.get_or_insert_with(nativ64::stall::waiting);
            s = self.wait(s);
        }
        drop(held);
        if present {
            s.presents += 1;
        }
        let seq = s.pushed;
        s.items.push_back(Item { w, seq, held: None });
        s.pushed += 1;
        self.cv.notify_all();
    }

    /// Waits until the items `queue` pushed before the call have run, and the items being run
    /// at the call. Not for later items, nor for what other queues have waiting: their holds
    /// may last until the caller goes on.
    pub(crate) fn drain(&self, queue: usize) {
        let mut s = self.lock();
        let target = s.pushed;
        let at_call: Vec<u64> = s.running.iter().map(|r| r.0).collect();
        let mut held = None;
        while s
            .items
            .iter()
            .any(|i| i.seq < target && (self.queue)(&i.w) == queue)
            || s.running
                .iter()
                .any(|&(n, q)| at_call.contains(&n) || (n < target && q == queue))
        {
            held.get_or_insert_with(nativ64::stall::waiting);
            s = self.wait(s);
        }
    }

    /// The index of the oldest item that is the oldest of its queue and ready.
    fn runnable(&self, s: &mut State<W>) -> Option<usize> {
        let mut seen: Vec<usize> = Vec::new();
        let done = s.done;
        for (i, it) in s.items.iter_mut().enumerate() {
            let q = (self.queue)(&it.w);
            if seen.contains(&q) {
                continue;
            }
            seen.push(q);
            if (self.ready)(&it.w) {
                return Some(i);
            }
            it.held
                .get_or_insert_with(|| Held {
                    since: Instant::now(),
                    what: (self.describe)(&it.w),
                    done,
                })
                .done = done;
        }
        None
    }

    /// Runs the next item (waiting for one) with `run`: false when it panicked (the item is
    /// counted as done; the caller decides, the GPU thread aborts).
    pub(crate) fn serve_one(&self, run: &mut impl FnMut(W)) -> bool {
        let (w, seq) = {
            let mut s = self.lock();
            loop {
                if s.items.is_empty() {
                    s.blocked_since = None;
                    s = self.wait(s);
                    continue;
                }
                if let Some(i) = self.runnable(&mut s) {
                    s.blocked_since = None;
                    let it = s.items.remove(i).expect("index from runnable");
                    if let Some(h) = &it.held {
                        s.resolved += 1;
                        let n = s.resolved;
                        if n <= 20 || n.is_multiple_of(1000) || trace() {
                            eprintln!(
                                "nativ64-gpu: hold #{n}: {}, ran after {} ms, released by {}",
                                h.what,
                                h.since.elapsed().as_millis(),
                                released_by(h.done, s.done, &s.last)
                            );
                        }
                    }
                    s.running.push((it.seq, (self.queue)(&it.w)));
                    break (it.w, it.seq);
                }
                let since = *s.blocked_since.get_or_insert_with(Instant::now);
                if since.elapsed() >= self.limit {
                    // Never satisfied (a wait on memory nothing writes, a lost write): going
                    // on is a wrong picture for a while, stopping is a frozen title.
                    s.blocked_since = None;
                    s.forced += 1;
                    if s.forced % 100 == 1 || trace() {
                        eprintln!(
                            "nativ64-gpu: held work forced after {} s: {}",
                            self.limit.as_secs(),
                            (self.describe)(&s.items[0].w)
                        );
                    }
                    let it = s.items.pop_front().expect("items is not empty");
                    s.running.push((it.seq, (self.queue)(&it.w)));
                    break (it.w, it.seq);
                }
                s = self
                    .cv
                    .wait_timeout(s, POLL)
                    .unwrap_or_else(|e| e.into_inner())
                    .0;
            }
        };
        let present = (self.is_present)(&w);
        let name = if (self.named)() {
            (self.name)(&w)
        } else {
            String::new()
        };
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(w)));
        let mut s = self.lock();
        s.running.retain(|r| r.0 != seq);
        s.done += 1;
        s.last = name;
        if present {
            s.presents -= 1;
        }
        self.cv.notify_all();
        r.is_ok()
    }
}

fn frames() -> usize {
    static N: OnceLock<usize> = OnceLock::new();
    *N.get_or_init(|| {
        std::env::var("NATIV64_GPU_FRAMES")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(2)
    })
}

static FIFO: Fifo<Work> = Fifo::new(
    frames,
    |w| matches!(w, Work::Present(..)),
    queue_of,
    ready,
    describe,
    name,
);

/// `NATIV64_WAIT_TRACE` logs every hold, not only the first 20 and each 1000th.
fn trace() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("NATIV64_WAIT_TRACE").is_some())
}

fn name(w: &Work) -> String {
    let q = queue_of(w);
    match w {
        Work::Execute(..) => format!("a submission of queue {q:#x}"),
        Work::Present(..) => format!("a present of queue {q:#x}"),
        Work::Signal(_, f, v) => format!("the signal of fence {f:#x} to {v} by queue {q:#x}"),
        Work::Wait(..) => format!("a wait of queue {q:#x}"),
    }
}

fn queue_of(w: &Work) -> usize {
    match w {
        Work::Execute(q, ..) | Work::Present(q, _) | Work::Signal(q, ..) | Work::Wait(q, ..) => *q,
    }
}

/// Whether `c` only sets list state: no work of its own, lost at the end of the list.
fn sets_state(c: &Command) -> bool {
    matches!(
        c,
        Command::SetPipeline { .. }
            | Command::ClearState { .. }
            | Command::Topology(_)
            | Command::Viewports(_)
            | Command::Scissors(_)
            | Command::BlendFactor(_)
            | Command::StencilRef(_)
            | Command::DepthBounds { .. }
            | Command::IndexBuffer(_)
            | Command::VertexBuffers { .. }
            | Command::StreamOutput { .. }
            | Command::RenderTargets { .. }
            | Command::Predication { .. }
            | Command::Heaps(_)
            | Command::RootSignature { .. }
            | Command::RootTable { .. }
            | Command::RootConstants { .. }
            | Command::RootView { .. }
    )
}

/// The `WaitValue` commands before an item's first work (`split_at_waits` leaves none after).
fn leading_waits(w: &Work) -> impl Iterator<Item = &Command> {
    let lists: &[Vec<Command>] = match w {
        Work::Execute(_, lists, _) => lists,
        _ => &[],
    };
    lists
        .iter()
        .flatten()
        .take_while(|c| matches!(c, Command::WaitValue { .. }) || sets_state(c))
        .filter(|c| matches!(c, Command::WaitValue { .. }))
}

/// The word a wait watches, None while its memory is not committed.
fn watched(address: u64, wide: bool) -> Option<u64> {
    let len = if wide { 8 } else { 4 };
    if address == 0 || !nativ64::api_ms_win_core_memory::is_committed(address as usize, len) {
        return None;
    }
    // SAFETY: committed title memory, read once as plain bytes (the title or the GPU may be
    // writing it: a stale value only delays the wait by one poll).
    Some(unsafe {
        if wide {
            (address as *const u64).read_unaligned()
        } else {
            u64::from((address as *const u32).read_unaligned())
        }
    })
}

/// Whether `D3D12_COMPARISON_FUNC` `comparison` holds between `value` and `reference`; an
/// unknown function holds.
fn compare(comparison: u32, value: u64, reference: u64) -> bool {
    match comparison {
        1 => false,
        2 => value < reference,
        3 => value == reference,
        4 => value <= reference,
        5 => value > reference,
        6 => value != reference,
        7 => value >= reference,
        _ => true,
    }
}

/// Whether an item may run: an `Execute` whose leading waits all hold (memory that is not
/// committed does not hold), a `Wait` whose fence got there; a `Signal` or `Present` always.
fn ready(w: &Work) -> bool {
    if let Work::Wait(_, f, value) = *w {
        // SAFETY: a fence object, referenced by `wait` until the item runs.
        return unsafe { fence::completed(f as *mut c_void) } >= value;
    }
    leading_waits(w).all(|c| match *c {
        Command::WaitValue {
            address,
            comparison,
            reference,
            mask,
            wide,
        } => watched(address, wide).is_some_and(|v| compare(comparison, v & mask, reference)),
        _ => true,
    })
}

/// The waits of an item and what they read now, for the log of a forced one.
fn describe(w: &Work) -> String {
    if let Work::Wait(q, f, value) = *w {
        // SAFETY: as in `ready`.
        let now = unsafe { fence::completed(f as *mut c_void) };
        return format!("queue {q:#x} waits for fence {f:#x} value {value}, now {now}");
    }
    let waits: Vec<String> = leading_waits(w)
        .filter_map(|c| match *c {
            Command::WaitValue {
                address,
                comparison,
                reference,
                wide,
                ..
            } => {
                let now =
                    watched(address, wide).map_or("not committed".into(), |v| format!("{v:#x}"));
                Some(format!(
                    "({address:#x}, {comparison}, {reference:#x}, {now})"
                ))
            }
            _ => None,
        })
        .collect();
    format!("queue {:#x} waits [{}]", queue_of(w), waits.join(", "))
}

/// Cuts a submission so that no `WaitValue` follows work in its segment: one that does starts
/// a new segment. List boundaries are kept. The second part of a list cut in the middle is
/// replayed as a list of its own, so the state the first part set is set again in it.
pub fn split_at_waits(lists: Vec<Vec<Command>>) -> Vec<Vec<Vec<Command>>> {
    let mut out: Vec<Vec<Vec<Command>>> = vec![Vec::new()];
    // whether the segment being built holds work
    let mut work = false;
    for list in lists {
        // most lists wait for nothing: their state is not copied
        let last = list
            .iter()
            .rposition(|c| matches!(c, Command::WaitValue { .. }));
        let mut state: Vec<Command> = Vec::new();
        let mut cur: Vec<Command> = Vec::new();
        for (i, c) in list.into_iter().enumerate() {
            let wait = matches!(c, Command::WaitValue { .. });
            if wait && work {
                if !cur.is_empty() {
                    out.last_mut()
                        .expect("a segment")
                        .push(std::mem::replace(&mut cur, state.clone()));
                }
                out.push(Vec::new());
                work = false;
            }
            let sets = sets_state(&c);
            if sets && last.is_some_and(|l| i < l) {
                if matches!(c, Command::ClearState { .. }) {
                    state.clear();
                }
                state.push(c.clone());
            }
            work |= !wait && !sets;
            cur.push(c);
        }
        out.last_mut().expect("a segment").push(cur);
    }
    out
}

/// The queue, its thread started at first use; None when items run on the caller.
fn fifo() -> Option<&'static Fifo<Work>> {
    static SYNC: OnceLock<bool> = OnceLock::new();
    let sync = *SYNC
        .get_or_init(|| cfg!(test) || std::env::var("NATIV64_GPU_SYNC").is_ok_and(|v| v != "0"));
    if sync {
        return None;
    }
    static START: Once = Once::new();
    START.call_once(|| {
        let spawned = std::thread::Builder::new()
            .name("nativ64-gpu".into())
            .spawn(|| loop {
                // idempotent: marks this thread's compiles and imports as the GPU thread's
                nativ64::stall::mark_gpu_thread();
                if !FIFO.serve_one(&mut run) {
                    // Going on would let the signals after the lost item advance fences over
                    // work that never ran: the title would read results that are not there.
                    eprintln!("nativ64-gpu: a GPU thread item panicked; aborting");
                    std::process::abort();
                }
            });
        if let Err(e) = spawned {
            panic!("nativ64-gpu: no GPU thread: {e}");
        }
    });
    Some(&FIFO)
}

fn run(w: Work) {
    match w {
        Work::Execute(_, lists, _keep) => super::with(|b| {
            // under the backend's lock, before it replays (its queue idle), on any backend:
            // the null one too, or the registry grows unbounded on headless runs
            crate::d3d12::descriptor::sweep();
            b.execute(&lists)
        }),
        Work::Present(_, planes) => super::with(|b| b.present(&planes)),
        Work::Signal(_, f, value) => {
            let f = f as *mut c_void;
            // SAFETY: a fence object, referenced by `signal` until now.
            unsafe {
                fence::set(f, value);
                fence::unhold(f);
            }
        }
        // SAFETY: a fence object, referenced by `wait` until now.
        Work::Wait(_, f, _) => unsafe { fence::unhold(f as *mut c_void) },
    }
}

fn submit(w: Work) {
    match fifo() {
        Some(q) => q.push(w),
        None => run(w),
    }
}

/// Replays `lists` after the earlier work.
///
/// `keep` is the upload memory the commands point into: it is freed once they are replayed.
/// `queue` is the submitting queue object (0 when unknown): its items keep their order, those
/// of other queues may pass one that waits.
pub fn execute(queue: usize, lists: Vec<Vec<Command>>, keep: Vec<Arc<[u8]>>) {
    for segment in split_at_waits(lists) {
        // an empty submission stays one (empty) item, as before
        submit(Work::Execute(queue, segment, keep.clone()));
    }
}

/// Shows `planes` after the earlier work.
pub fn present(queue: usize, planes: Vec<(usize, Option<Rect>)>) {
    submit(Work::Present(queue, planes));
}

/// Moves `fence` to `value` once the earlier work is complete.
///
/// # Safety
/// `fence` is a live fence object of ours.
pub unsafe fn signal(queue: usize, fence: *mut c_void, value: u64) {
    fence::hold(fence);
    submit(Work::Signal(queue, fence as usize, value));
}

/// Holds the later items of `queue` until `fence` reaches `value` (by a signal of another queue
/// or of the CPU). Without the GPU thread it does nothing: the earlier work has run.
///
/// # Safety
/// `fence` is a live fence object of ours.
pub unsafe fn wait(queue: usize, fence: *mut c_void, value: u64) {
    fence::hold(fence);
    submit(Work::Wait(queue, fence as usize, value));
}

/// Waits until the items `queue` submitted before the call have completed, and what is running.
pub fn drain(queue: usize) {
    if let Some(q) = fifo() {
        q.drain(queue);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    use std::sync::atomic::AtomicBool;

    /// Items are `(id, present, queue, gate)`: ready once `GATES[gate]` is set (255: always).
    type T = (u32, bool, usize, usize);
    static GATES: [AtomicBool; 7] = [const { AtomicBool::new(false) }; 7];

    fn t(id: u32, present: bool) -> T {
        (id, present, 0, 255)
    }

    fn fifo(frames: fn() -> usize) -> Arc<Fifo<T>> {
        Arc::new(Fifo::new(
            frames,
            |w: &T| w.1,
            |w: &T| w.2,
            |w: &T| w.3 == 255 || GATES[w.3].load(Ordering::SeqCst),
            |w: &T| format!("item {}", w.0),
            |w: &T| format!("item {}", w.0),
        ))
    }

    #[test]
    fn items_run_in_order_and_drain_waits_for_the_last() {
        let q = fifo(|| 2);
        let done = Arc::new(Mutex::new(Vec::new()));
        let server = {
            let (q, done) = (q.clone(), done.clone());
            std::thread::spawn(move || {
                for _ in 0..5 {
                    q.serve_one(&mut |(id, ..)| {
                        std::thread::sleep(Duration::from_millis(5));
                        done.lock().unwrap().push(id);
                    });
                }
            })
        };
        for id in 0..5 {
            q.push(t(id, false));
        }
        q.drain(0);
        assert_eq!(*done.lock().unwrap(), vec![0, 1, 2, 3, 4]);
        server.join().unwrap();
    }

    #[test]
    fn drain_does_not_wait_for_items_pushed_after_it() {
        let q = fifo(|| 2);
        q.push(t(0, false));
        let drained = Arc::new(AtomicUsize::new(0));
        let drainer = {
            let (q, drained) = (q.clone(), drained.clone());
            std::thread::spawn(move || {
                q.drain(0);
                drained.store(1, Ordering::SeqCst);
            })
        };
        std::thread::sleep(Duration::from_millis(20));
        // the queue never empties: one more item comes in before each one runs
        for id in 1..4 {
            q.push(t(id, false));
            q.serve_one(&mut |_| {});
        }
        drainer.join().unwrap();
        assert_eq!(drained.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_present_waits_while_the_frames_in_flight_are_queued() {
        let q = fifo(|| 1);
        q.push(t(0, true));
        let pushed = Arc::new(AtomicUsize::new(0));
        let pusher = {
            let (q, pushed) = (q.clone(), pushed.clone());
            std::thread::spawn(move || {
                // not a present: queued at once
                q.push(t(1, false));
                pushed.fetch_add(1, Ordering::SeqCst);
                q.push(t(2, true));
                pushed.fetch_add(1, Ordering::SeqCst);
            })
        };
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(pushed.load(Ordering::SeqCst), 1, "the second present waits");
        let mut seen = Vec::new();
        q.serve_one(&mut |(id, ..)| seen.push(id));
        pusher.join().unwrap();
        assert_eq!(pushed.load(Ordering::SeqCst), 2);
        for _ in 0..2 {
            q.serve_one(&mut |(id, ..)| seen.push(id));
        }
        assert_eq!(seen, vec![0, 1, 2]);
    }

    #[test]
    fn a_panicking_item_is_reported_to_the_caller_that_aborts() {
        let q = fifo(|| 1);
        q.push(t(0, true));
        q.push(t(1, false));
        let mut seen = Vec::new();
        assert!(
            !q.serve_one(&mut |_| panic!("item")),
            "the panic is reported"
        );
        assert!(q.serve_one(&mut |(id, ..)| seen.push(id)));
        q.drain(0);
        assert_eq!(seen, vec![1]);
        // the panicked present no longer counts as in flight: another one is queued at once
        q.push(t(2, true));
        q.serve_one(&mut |(id, ..)| seen.push(id));
        assert_eq!(seen, vec![1, 2]);
    }

    #[test]
    fn a_blocked_item_is_passed_over_by_another_queue_then_runs_once_ready() {
        let q = fifo(|| 2);
        q.push((1, false, 2, 0)); // queue B, waits for gate 0
        q.push((2, false, 1, 255)); // queue A, sets gate 0
        let mut seen = Vec::new();
        for _ in 0..2 {
            q.serve_one(&mut |(id, ..)| {
                seen.push(id);
                if id == 2 {
                    GATES[0].store(true, Ordering::SeqCst);
                }
            });
        }
        assert_eq!(seen, vec![2, 1]);
    }

    #[test]
    fn a_hold_names_what_released_it() {
        assert_eq!(released_by(4, 4, "item 2"), "the CPU");
        assert_eq!(released_by(4, 5, "item 2"), "item 2");
        assert_eq!(
            released_by(4, 7, "item 2"),
            "one of the 3 items up to item 2"
        );
        assert_eq!(released_by(4, 5, ""), "an item");
        assert_eq!(released_by(4, 7, ""), "one of 3 items");
        let mut q = fifo(|| 2);
        Arc::get_mut(&mut q).expect("not shared yet").named = || true;
        q.push((1, false, 2, 4)); // held until gate 4
        q.push((2, false, 1, 255));
        q.serve_one(&mut |_| GATES[4].store(true, Ordering::SeqCst));
        let s = q.lock();
        let h = s.items[0].held.as_ref().expect("item 1 was held");
        assert_eq!(h.what, "item 1");
        assert_eq!(released_by(h.done, s.done, &s.last), "item 2");
    }

    #[test]
    fn items_of_one_queue_keep_their_order_even_if_the_second_is_ready_first() {
        let q = fifo(|| 2);
        q.push((1, false, 7, 3)); // gate 3 is never set here
        q.push((2, false, 7, 255));
        q.push((3, false, 8, 255));
        let mut seen = Vec::new();
        q.serve_one(&mut |(id, ..)| seen.push(id));
        assert_eq!(
            seen,
            vec![3],
            "queue 7's second item does not pass its first"
        );
        GATES[3].store(true, Ordering::SeqCst);
        for _ in 0..2 {
            q.serve_one(&mut |(id, ..)| seen.push(id));
        }
        assert_eq!(seen, vec![3, 1, 2]);
    }

    #[test]
    fn the_valve_runs_a_never_ready_item_after_its_limit() {
        let mut f = Fifo::new(
            || 2,
            |w: &T| w.1,
            |w: &T| w.2,
            |w: &T| w.3 == 255 || GATES[w.3].load(Ordering::SeqCst),
            |w: &T| format!("item {}", w.0),
            |w: &T| format!("item {}", w.0),
        );
        f.limit = Duration::from_millis(20);
        let q = Arc::new(f);
        q.push((1, false, 1, 1)); // gate 1 is never set
        let start = std::time::Instant::now();
        let mut seen = Vec::new();
        q.serve_one(&mut |(id, ..)| seen.push(id));
        assert_eq!(seen, vec![1]);
        assert!(start.elapsed() >= Duration::from_millis(20));
    }

    #[test]
    fn drain_waits_for_an_earlier_held_item_even_when_later_ones_ran() {
        let q = fifo(|| 2);
        q.push((1, false, 1, 2)); // held until gate 2
        q.push((2, false, 2, 255));
        let mut seen = Vec::new();
        q.serve_one(&mut |(id, ..)| seen.push(id));
        assert_eq!(seen, vec![2]);
        let drained = Arc::new(AtomicBool::new(false));
        let drainer = {
            let (q, drained) = (q.clone(), drained.clone());
            std::thread::spawn(move || {
                q.drain(1);
                drained.store(true, Ordering::SeqCst);
            })
        };
        std::thread::sleep(Duration::from_millis(30));
        assert!(!drained.load(Ordering::SeqCst), "item 1 has not run");
        GATES[2].store(true, Ordering::SeqCst);
        q.serve_one(&mut |(id, ..)| seen.push(id));
        drainer.join().unwrap();
        assert_eq!(seen, vec![2, 1]);
    }

    #[test]
    fn drain_leaves_the_held_items_of_other_queues_but_waits_for_what_runs() {
        let q = fifo(|| 2);
        q.push((1, false, 1, 5)); // gate 5 is never set
        q.push((2, false, 2, 255));
        let server = {
            let q = q.clone();
            std::thread::spawn(move || {
                q.serve_one(&mut |_| {
                    while !GATES[6].load(Ordering::SeqCst) {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                })
            })
        };
        while q.lock().running.is_empty() {
            std::thread::sleep(Duration::from_millis(1));
        }
        // queue 3 has nothing queued, but item 2 is running
        let drained = Arc::new(AtomicBool::new(false));
        let drainer = {
            let (q, drained) = (q.clone(), drained.clone());
            std::thread::spawn(move || {
                q.drain(3);
                drained.store(true, Ordering::SeqCst);
            })
        };
        std::thread::sleep(Duration::from_millis(30));
        assert!(!drained.load(Ordering::SeqCst), "item 2 is running");
        GATES[6].store(true, Ordering::SeqCst);
        drainer.join().unwrap();
        assert!(server.join().unwrap());
        // queue 1's item is still held: only queue 1 would wait for it
        q.drain(2);
        assert_eq!(q.lock().items.len(), 1);
    }

    fn wait(address: u64) -> Command {
        Command::WaitValue {
            address,
            comparison: 7,
            reference: 1,
            mask: u64::MAX,
            wide: false,
        }
    }

    #[test]
    fn a_wait_after_a_command_starts_a_segment() {
        let other = || Command::Barriers(Vec::new());
        // no waits: one segment
        assert_eq!(split_at_waits(vec![vec![other()], vec![other()]]).len(), 1);
        // leading and consecutive waits stay with their list
        let s = split_at_waits(vec![vec![wait(8), wait(16), other()]]);
        assert_eq!(s.len(), 1);
        // a wait after a command, in the same list: cut, the wait leads the second
        let s = split_at_waits(vec![vec![other(), wait(8), other()]]);
        assert_eq!(s.len(), 2);
        assert_eq!(s[0], vec![vec![other()]]);
        assert!(matches!(s[1][0][0], Command::WaitValue { .. }));
        assert_eq!(s[1][0].len(), 2);
        // a wait leading a later list after commands of an earlier one: cut at the boundary
        let s = split_at_waits(vec![vec![other()], vec![wait(8), wait(16)]]);
        assert_eq!(s.len(), 2);
        assert_eq!(s[0], vec![vec![other()]]);
        assert_eq!(s[1][0].len(), 2);
    }

    #[test]
    fn a_list_cut_in_the_middle_keeps_its_state() {
        let work = || Command::Barriers(Vec::new());
        let s = split_at_waits(vec![vec![
            Command::Topology(1),
            Command::ClearState { pipeline: 5 },
            Command::StencilRef(3),
            work(),
            wait(8),
            Command::SetPipeline { pipeline: 6 },
            work(),
            wait(16),
            work(),
        ]]);
        assert_eq!(s.len(), 3);
        // what ClearState dropped is not set again
        let clear = || Command::ClearState { pipeline: 5 };
        assert_eq!(s[1][0][..2], [clear(), Command::StencilRef(3)]);
        assert_eq!(s[1][0][2], wait(8));
        assert_eq!(
            s[2][0],
            vec![
                clear(),
                Command::StencilRef(3),
                Command::SetPipeline { pipeline: 6 },
                wait(16),
                work()
            ]
        );
    }

    #[test]
    fn waits_after_state_or_in_a_later_list_are_leading() {
        let s = split_at_waits(vec![
            vec![Command::Topology(4), wait(8)],
            vec![wait(16), Command::Barriers(Vec::new())],
        ]);
        assert_eq!(s.len(), 1, "state is not work");
        let w = Work::Execute(0, s.into_iter().next().unwrap(), Vec::new());
        assert_eq!(leading_waits(&w).count(), 2);
    }

    #[test]
    fn a_fence_wait_is_ready_once_the_fence_got_there() {
        let mut f: *mut c_void = std::ptr::null_mut();
        // SAFETY: a fence made here, released once at the end.
        unsafe {
            let iid = &fence::FENCE_IIDS[0];
            let r = fence::create_fence(std::ptr::null_mut(), 1, 0, iid, &mut f);
            assert_eq!(r, 0);
            let w = Work::Wait(7, f as usize, 2);
            assert_eq!(queue_of(&w), 7);
            assert!(!ready(&w));
            fence::set(f, 2);
            assert!(ready(&w));
            fence::unhold(f);
        }
    }
}
