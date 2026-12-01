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
//! Limits: a thread stopped while it holds a host lock (the handle table, `malloc`) keeps it,
//! so the suspender must not take the same lock before resuming it (a collector that
//! allocates through the libc heap while the world is stopped can deadlock); a thread inside a
//! system call is interrupted by the signal (the call restarts, or fails with `EINTR` as for any
//! signal); only the integer, control and floating-point (`fxsave` area) parts of the `CONTEXT`
//! are kept.

use crate::seh::{
    CONTEXT_EFLAGS_OFF, CONTEXT_FLAGS_OFF, CONTEXT_MXCSR_OFF, CONTEXT_RAX_OFF, CONTEXT_RIP_OFF,
    CONTEXT_SEGCS_OFF, CONTEXT_SIZE,
};
use std::cell::{Cell, UnsafeCell};
use std::sync::atomic::{AtomicU32, Ordering::*};
use std::sync::Once;

/// The signal is `SIGRTMIN() + SIGNAL_OFFSET` (offset 2 is the GPU fault report, 1 is free).
const SIGNAL_OFFSET: i32 = 3;

const RUNNING: u32 = 0;
const REQUESTED: u32 = 1;
const PARKED: u32 = 2;
const GO: u32 = 3;

/// `CONTEXT_AMD64 | CONTROL | INTEGER | FLOATING_POINT`, what a stop records.
const CONTEXT_STOP_FLAGS: u32 = 0x10_000b;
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
}

/// Makes `p` the record the signal handler of this thread fills in (null: none).
pub fn register_current(p: *const Parked) {
    MY_PARK.with(|c| c.set(p));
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

unsafe extern "C" fn on_signal(_sig: i32, _info: *mut libc::siginfo_t, uc: *mut libc::c_void) {
    let p = MY_PARK.with(|c| c.get());
    if p.is_null() {
        return;
    }
    let park = &*p;
    if park.state.load(Acquire) != REQUESTED {
        return;
    }
    let uc = uc as *mut libc::ucontext_t;
    let g = &mut (*uc).uc_mcontext.gregs;
    let c = (*park.ctx.get()).0.as_mut_ptr();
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
    park.state.store(REQUESTED, Release);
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
        park.state.store(RUNNING, Release);
        return false;
    }
    let ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 50_000_000,
    };
    for _ in 0..200 {
        if park.state.load(Acquire) == PARKED {
            return true;
        }
        futex(&park.state, libc::FUTEX_WAIT, REQUESTED, &ts);
    }
    // The thread never answered (blocked signal, exiting): withdraw, unless it just parked.
    park.state
        .compare_exchange(REQUESTED, RUNNING, AcqRel, Acquire)
        .is_err()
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
    (out.add(CONTEXT_FLAGS_OFF) as *mut u32).write_unaligned(flags);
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
