//! Installs a hook over a function of this process and checks it three ways: the detour runs,
//! the trampoline reaches the replaced code, and removal puts the bytes back. Run as a child
//! process so a fault in the engine cannot take the test harness with it.

use std::sync::atomic::{AtomicUsize, Ordering};

static ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static SEEN: AtomicUsize = AtomicUsize::new(0);

/// Twice the argument.
#[inline(never)]
extern "C" fn scratch(x: u64) -> u64 {
    std::hint::black_box(x).wrapping_mul(2)
}

/// Runs the replaced code through the trampoline, then adds one.
extern "C" fn detour(x: u64) -> u64 {
    SEEN.store(x as usize, Ordering::SeqCst);
    let original: extern "C" fn(u64) -> u64 =
        unsafe { std::mem::transmute(ORIGINAL.load(Ordering::SeqCst)) };
    original(x) + 1
}

fn call(target: usize, x: u64) -> u64 {
    let f: extern "C" fn(u64) -> u64 = unsafe { std::mem::transmute(target) };
    f(x)
}

fn main() {
    let target = scratch as *const () as usize;
    assert_eq!(call(target, 21), 42, "before the hook");
    let hook = match unsafe { nativ64_mod::hook::install(target, detour as *const () as usize) } {
        Ok(hook) => hook,
        Err(e) => {
            eprintln!("install refused: {e}");
            std::process::exit(2);
        }
    };
    ORIGINAL.store(hook.original(), Ordering::SeqCst);
    assert_eq!(call(target, 21), 43, "the detour runs and reaches the original");
    assert_eq!(SEEN.load(Ordering::SeqCst), 21, "the detour saw the argument");
    let again = unsafe { nativ64_mod::hook::install(target, detour as *const () as usize) };
    assert!(again.is_err(), "a second hook on the same target is refused");
    unsafe { nativ64_mod::hook::remove(target) }.expect("removes");
    assert_eq!(call(target, 21), 42, "after removal");
    let mut now = [0u8; 5];
    unsafe { std::ptr::copy_nonoverlapping(target as *const u8, now.as_mut_ptr(), 5) };
    assert_eq!(&now[..], &hook.bytes()[..5], "the original bytes are back");
    println!("hookprobe: ok");
}
