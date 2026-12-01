//! Suspending a running thread (`SuspendThread` on a started thread, `GetThreadContext`,
//! `SetThreadContext`), which a stop-the-world garbage collector needs.
//!
//! The suspender sends the target a real-time signal ([`SIGNAL_OFFSET`] above `SIGRTMIN`). The
//! handler, running on the target, copies the interrupted registers into the thread's
//! [`Parked`] record as a Windows `CONTEXT`, publishes `PARKED` and sleeps on a futex until
//! `ResumeThread` publishes `GO`; it then loads the (possibly edited) `CONTEXT` back into the
//! signal frame and returns, so the thread continues where it was, or where `SetThreadContext`
//! put it. The suspender returns once the target is parked, so a following `GetThreadContext`
//! sees the registers at the stop.
//!
//! Host locks: a thread must not be stopped while it holds the kernel lock or a per-object lock
//! (the suspender needs them to resume it). Those locks are taken through [`Held`], which counts
//! the thread as "in a host section"; the handler then only records a pending request, and the
//! section's end re-raises the signal to the thread itself, which stops outside any lock.
//! A lock of the libc heap is not covered: a collector that allocates through it while the
//! world is stopped can still deadlock.
//!
//! Limits: a thread inside a system call is interrupted by the signal (the call restarts, or fails with `EINTR` as for any
//! signal); only the integer, control and floating-point (`fxsave` area) parts of the `CONTEXT`
//! are kept.

use crate::seh::{
    CONTEXT_EFLAGS_OFF, CONTEXT_FLAGS_OFF, CONTEXT_MXCSR_OFF, CONTEXT_RAX_OFF, CONTEXT_RIP_OFF,
    CONTEXT_SEGCS_OFF, CONTEXT_SIZE,
};
use std::cell::{Cell, UnsafeCell};
use std::ops::{Deref, DerefMut};
use std::sync::atomic::{AtomicU32, Ordering::*};
use std::sync::Once;

/// The signal is `SIGRTMIN() + SIGNAL_OFFSET` (offset 2 is the GPU fault report, 1 is free).
const SIGNAL_OFFSET: i32 = 3;

const RUNNING: u32 = 0;
const REQUESTED: u32 = 1;
const PARKED: u32 = 2;
const GO: u32 = 3;
/// The thread left the registry (it is ending): nothing will ever park it.
const GONE: u32 = 4;

/// `CONTEXT_AMD64 | CONTROL | INTEGER | FLOATING_POINT`, what a stop records.
const CONTEXT_STOP_FLAGS: u32 = 0x10_000b;
/// `CONTEXT_XSTATE`: never filled, so never reported.
const CONTEXT_XSTATE: u32 = 0x20;
const CONTEXT_FP_OFF: usize = 0x100;
const FXSAVE_SIZE: usize = 512;

#[repr(C, align(16))]
struct Ctx([u8; CONTEXT_SIZE]);

/// Per-thread record of a stop.
pub struct Parked {
    state: AtomicU32,
    ctx: Box<UnsafeCell<Ctx>>,
}

// SAFETY: `ctx` is written by the target while `state` is REQUESTED/PARKED-entering and by the
// owner of the suspend transition (the thread lock) while PARKED; the state word orders them.
unsafe impl Sync for Parked {}

impl Parked {
    pub fn new() -> Parked {
        Parked {
            state: AtomicU32::new(RUNNING),
            ctx: Box::new(UnsafeCell::new(Ctx([0; CONTEXT_SIZE]))),
        }
    }

    pub fn is_parked(&self) -> bool {
        self.state.load(Acquire) == PARKED
    }
}

thread_local! {
    /// The record of the calling thread's own object, for the signal handler.
    static MY_PARK: Cell<*const Parked> = const { Cell::new(std::ptr::null()) };
    /// Nesting depth of the host sections (locks) the thread is in.
    static IN_HOST: Cell<u32> = const { Cell::new(0) };
    /// A stop request arrived inside a host section.
    static PENDING: Cell<bool> = const { Cell::new(false) };
}

/// Makes `p` the record the signal handler of this thread fills in. Null: the thread is
/// ending, so its previous record is published as gone.
pub fn register_current(p: *const Parked) {
    let old = MY_PARK.with(|c| c.replace(p));
    if p.is_null() && !old.is_null() {
        // SAFETY: the record lives as long as the thread's object, which the caller holds.
        let park = unsafe { &*old };
        park.state.store(GONE, Release);
        futex(
            &park.state,
            libc::FUTEX_WAKE,
            i32::MAX as u32,
            std::ptr::null(),
        );
    }
}

/// Marks the thread as inside a host section until dropped; see the module comment.
pub struct Section;

impl Section {
    pub fn enter() -> Section {
        IN_HOST.with(|c| c.set(c.get() + 1));
        Section
    }
}

impl Drop for Section {
    fn drop(&mut self) {
        let left = IN_HOST.with(|c| {
            c.set(c.get() - 1);
            c.get() == 0
        });
        if left && PENDING.with(|c| c.replace(false)) {
            // SAFETY: tgkill of this very thread.
            unsafe {
                libc::syscall(
                    libc::SYS_tgkill,
                    libc::getpid(),
                    libc::syscall(libc::SYS_gettid),
                    libc::SIGRTMIN() + SIGNAL_OFFSET,
                )
            };
        }
    }
}

/// A lock guard that keeps its thread from being stopped while held.
pub struct Held<G> {
    guard: G, // dropped before `_s`: the lock is free when a pending stop is taken
    _s: Section,
}

impl<G> Held<G> {
    /// Opens the section, then takes the lock with `f`, so no stop lands while it is held.
    pub fn new(f: impl FnOnce() -> G) -> Held<G> {
        let s = Section::enter();
        Held { guard: f(), _s: s }
    }
}

impl<G: Deref> Deref for Held<G> {
    type Target = G::Target;
    fn deref(&self) -> &G::Target {
        &self.guard
    }
}

impl<G: DerefMut> DerefMut for Held<G> {
    fn deref_mut(&mut self) -> &mut G::Target {
        &mut self.guard
    }
}

/// x86 encoding order of the general registers in a `CONTEXT`, as `ucontext` indexes.
const GREG: [i32; 16] = [
    libc::REG_RAX,
    libc::REG_RCX,
    libc::REG_RDX,
    libc::REG_RBX,
    libc::REG_RSP,
    libc::REG_RBP,
    libc::REG_RSI,
    libc::REG_RDI,
    libc::REG_R8,
    libc::REG_R9,
    libc::REG_R10,
    libc::REG_R11,
    libc::REG_R12,
    libc::REG_R13,
    libc::REG_R14,
    libc::REG_R15,
];

fn futex(addr: &AtomicU32, op: i32, val: u32, ts: *const libc::timespec) {
    // SAFETY: a plain futex call on a live atomic.
    unsafe {
        libc::syscall(
            libc::SYS_futex,
            addr.as_ptr(),
            op | libc::FUTEX_PRIVATE_FLAG,
            val,
            ts,
        )
    };
}

/// Writes the registers of the machine context `uc` into the `CONTEXT` at `c`.
unsafe fn save(c: *mut u8, uc: *mut libc::ucontext_t) {
    let g = &(*uc).uc_mcontext.gregs;
    std::ptr::write_bytes(c, 0, CONTEXT_SIZE);
    (c.add(CONTEXT_FLAGS_OFF) as *mut u32).write(CONTEXT_STOP_FLAGS);
    let fp = (*uc).uc_mcontext.fpregs;
    if !fp.is_null() {
        std::ptr::copy_nonoverlapping(fp as *const u8, c.add(CONTEXT_FP_OFF), FXSAVE_SIZE);
        (c.add(CONTEXT_MXCSR_OFF) as *mut u32).write((*fp).mxcsr);
    }
    (c.add(CONTEXT_SEGCS_OFF) as *mut u16).write(g[libc::REG_CSGSFS as usize] as u16);
    (c.add(CONTEXT_EFLAGS_OFF) as *mut u32).write(g[libc::REG_EFL as usize] as u32);
    for (i, r) in GREG.iter().enumerate() {
        (c.add(CONTEXT_RAX_OFF + 8 * i) as *mut u64).write(g[*r as usize] as u64);
    }
    (c.add(CONTEXT_RIP_OFF) as *mut u64).write(g[libc::REG_RIP as usize] as u64);
}

extern "C" {
    fn getcontext(ucp: *mut libc::ucontext_t) -> i32;
}

/// `SetThreadContext` of a thread that has not run yet: `rip` (control) replaces its start
/// routine and `rcx` (integer) its parameter.
///
/// # Safety
/// `src` must be readable for `CONTEXT_SIZE` bytes.
pub unsafe fn edit_initial(src: *const u8, entry: &mut usize, arg: &mut usize) {
    let flags = (src.add(CONTEXT_FLAGS_OFF) as *const u32).read_unaligned();
    if flags & 0x1 != 0 {
        *entry = (src.add(CONTEXT_RIP_OFF) as *const u64).read_unaligned() as usize;
    }
    if flags & 0x2 != 0 {
        *arg = (src.add(CONTEXT_RAX_OFF + 8) as *const u64).read_unaligned() as usize;
    }
}

/// `GetThreadContext` of the calling thread: its registers as of this call.
///
/// # Safety
/// `out` must be writable for `CONTEXT_SIZE` bytes.
pub unsafe fn get_context_self(out: *mut u8) -> bool {
    let flags = (out.add(CONTEXT_FLAGS_OFF) as *const u32).read_unaligned();
    let mut uc: libc::ucontext_t = std::mem::zeroed();
    if getcontext(&mut uc) != 0 {
        return false;
    }
    save(out, &mut uc);
    (out.add(CONTEXT_FLAGS_OFF) as *mut u32).write_unaligned(flags & !CONTEXT_XSTATE);
    true
}

/// The `CONTEXT` of a thread that was created suspended and has not run: it starts at
/// `entry` with `arg` in `rcx`.
///
/// # Safety
/// `out` must be writable for `CONTEXT_SIZE` bytes.
pub unsafe fn initial_context(out: *mut u8, entry: usize, arg: usize) {
    let flags = (out.add(CONTEXT_FLAGS_OFF) as *const u32).read_unaligned();
    std::ptr::write_bytes(out, 0, CONTEXT_SIZE);
    (out.add(CONTEXT_FLAGS_OFF) as *mut u32).write_unaligned(flags & !CONTEXT_XSTATE);
    (out.add(CONTEXT_SEGCS_OFF) as *mut u16).write_unaligned(0x33);
    (out.add(CONTEXT_EFLAGS_OFF) as *mut u32).write_unaligned(0x200);
    (out.add(CONTEXT_MXCSR_OFF) as *mut u32).write_unaligned(0x1f80);
    (out.add(CONTEXT_RIP_OFF) as *mut u64).write_unaligned(entry as u64);
    (out.add(CONTEXT_RAX_OFF + 8) as *mut u64).write_unaligned(arg as u64);
}

unsafe extern "C" fn on_signal(_sig: i32, _info: *mut libc::siginfo_t, uc: *mut libc::c_void) {
    let p = MY_PARK.with(|c| c.get());
    if p.is_null() {
        return;
    }
    let park = &*p;
    if park.state.load(Acquire) != REQUESTED {
        return;
    }
    if IN_HOST.with(|c| c.get()) > 0 {
        // Holding a host lock: stop when the section ends.
        PENDING.with(|c| c.set(true));
        return;
    }
    let uc = uc as *mut libc::ucontext_t;
    let g = &mut (*uc).uc_mcontext.gregs;
    let c = (*park.ctx.get()).0.as_mut_ptr();
    let fp = (*uc).uc_mcontext.fpregs;
    save(c, uc);
    park.state.store(PARKED, Release);
    futex(
        &park.state,
        libc::FUTEX_WAKE,
        i32::MAX as u32,
        std::ptr::null(),
    );
    while park.state.load(Acquire) == PARKED {
        futex(&park.state, libc::FUTEX_WAIT, PARKED, std::ptr::null());
    }
    // Resumed: continue from the (possibly edited) context.
    for (i, r) in GREG.iter().enumerate() {
        g[*r as usize] = (c.add(CONTEXT_RAX_OFF + 8 * i) as *const u64).read() as i64;
    }
    g[libc::REG_RIP as usize] = (c.add(CONTEXT_RIP_OFF) as *const u64).read() as i64;
    g[libc::REG_EFL as usize] = (c.add(CONTEXT_EFLAGS_OFF) as *const u32).read() as i64;
    if !fp.is_null() {
        std::ptr::copy_nonoverlapping(c.add(CONTEXT_FP_OFF), fp as *mut u8, FXSAVE_SIZE);
        (*fp).mxcsr = (c.add(CONTEXT_MXCSR_OFF) as *const u32).read();
    }
    let _ = park.state.compare_exchange(GO, RUNNING, AcqRel, Acquire);
}

fn install() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| unsafe {
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = on_signal as *const () as usize;
        sa.sa_flags = libc::SA_SIGINFO | libc::SA_RESTART;
        libc::sigemptyset(&mut sa.sa_mask);
        libc::sigaction(libc::SIGRTMIN() + SIGNAL_OFFSET, &sa, std::ptr::null_mut());
    });
}

/// Stops the thread `tid`, whose record is `park`; true once it is parked.
pub fn stop(park: &Parked, tid: u32) -> bool {
    install();
    let mut cur = park.state.load(Acquire);
    loop {
        if cur == GONE {
            return false;
        }
        match park.state.compare_exchange(cur, REQUESTED, AcqRel, Acquire) {
            Ok(_) => break,
            Err(c) => cur = c,
        }
    }
    // SAFETY: tgkill on a thread of this process.
    let r = unsafe {
        libc::syscall(
            libc::SYS_tgkill,
            libc::getpid(),
            tid as libc::c_long,
            libc::SIGRTMIN() + SIGNAL_OFFSET,
        )
    };
    if r != 0 {
        let _ = park
            .state
            .compare_exchange(REQUESTED, RUNNING, AcqRel, Acquire);
        return false;
    }
    let ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 50_000_000,
    };
    for _ in 0..200 {
        match park.state.load(Acquire) {
            PARKED => return true,
            GONE => return false,
            _ => {}
        }
        futex(&park.state, libc::FUTEX_WAIT, REQUESTED, &ts);
    }
    // The thread never answered (blocked signal, exiting): withdraw, unless it just parked.
    match park
        .state
        .compare_exchange(REQUESTED, RUNNING, AcqRel, Acquire)
    {
        Ok(_) => false,
        Err(s) => s == PARKED,
    }
}

/// Lets a parked thread go on; false when it was not parked.
pub fn go(park: &Parked) -> bool {
    if park
        .state
        .compare_exchange(PARKED, GO, AcqRel, Acquire)
        .is_err()
    {
        return false;
    }
    futex(
        &park.state,
        libc::FUTEX_WAKE,
        i32::MAX as u32,
        std::ptr::null(),
    );
    true
}

/// Copies the parked thread's `CONTEXT` into `out` (`CONTEXT_SIZE` bytes), keeping the
/// caller's `ContextFlags`. False when the thread is not parked.
///
/// # Safety
/// `out` must be writable for `CONTEXT_SIZE` bytes.
pub unsafe fn get_context(park: &Parked, out: *mut u8) -> bool {
    if !park.is_parked() {
        return false;
    }
    let flags = (out.add(CONTEXT_FLAGS_OFF) as *const u32).read_unaligned();
    std::ptr::copy_nonoverlapping((*park.ctx.get()).0.as_ptr(), out, CONTEXT_SIZE);
    (out.add(CONTEXT_FLAGS_OFF) as *mut u32).write_unaligned(flags & !CONTEXT_XSTATE);
    true
}

/// Replaces the parts of the parked thread's `CONTEXT` that the `ContextFlags` of `src` name
/// (control: rip, rsp, flags, `cs`; integer; floating point). False when the thread is not
/// parked.
///
/// # Safety
/// `src` must be readable for `CONTEXT_SIZE` bytes.
pub unsafe fn set_context(park: &Parked, src: *const u8) -> bool {
    if !park.is_parked() {
        return false;
    }
    let flags = (src.add(CONTEXT_FLAGS_OFF) as *const u32).read_unaligned();
    let dst = (*park.ctx.get()).0.as_mut_ptr();
    let copy =
        |off: usize, len: usize| std::ptr::copy_nonoverlapping(src.add(off), dst.add(off), len);
    let rsp = CONTEXT_RAX_OFF + 8 * 4;
    if flags & 0x1 != 0 {
        copy(CONTEXT_SEGCS_OFF, 2);
        copy(CONTEXT_EFLAGS_OFF, 4);
        copy(rsp, 8);
        copy(CONTEXT_RIP_OFF, 8);
    }
    if flags & 0x2 != 0 {
        copy(CONTEXT_RAX_OFF, 8 * 4);
        copy(rsp + 8, 8 * 11);
    }
    if flags & 0x8 != 0 {
        copy(CONTEXT_MXCSR_OFF, 4);
        copy(CONTEXT_FP_OFF, FXSAVE_SIZE);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    fn gettid() -> u32 {
        unsafe { libc::syscall(libc::SYS_gettid) as u32 }
    }

    #[test]
    fn a_gone_thread_is_not_waited_for() {
        let p = Parked::new();
        register_current(&p);
        register_current(std::ptr::null());
        let t = Instant::now();
        assert!(!stop(&p, gettid()));
        assert!(t.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn a_stop_inside_a_host_section_waits_for_its_end() {
        let park = Arc::new(Parked::new());
        let tid = Arc::new(AtomicUsize::new(0));
        let (p2, t2) = (park.clone(), tid.clone());
        let th = std::thread::spawn(move || {
            register_current(&*p2);
            let s = Section::enter();
            t2.store(gettid() as usize, SeqCst);
            // Wait for the request, which must not park the thread yet.
            while p2.state.load(Acquire) != REQUESTED {
                std::thread::yield_now();
            }
            std::thread::sleep(Duration::from_millis(150));
            assert!(!p2.is_parked(), "stopped inside a host section");
            drop(s);
            register_current(std::ptr::null());
        });
        while tid.load(SeqCst) == 0 {
            std::thread::yield_now();
        }
        assert!(stop(&park, tid.load(SeqCst) as u32));
        assert!(go(&park));
        th.join().unwrap();
    }
}
