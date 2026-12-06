//! The loader's events, and the handlers a mod registers for them.
//!
//! The kinds are the points the loader itself knows: the image is mapped, a frame is about to be
//! presented, a simulation tick ran, a packet arrived, the process is leaving. A handler is a C
//! function so a mod in any language can register one; the loader calls them in registration
//! order and keeps running when one of them fails.

use std::sync::Mutex;

/// The image is mapped and the mod's hooks may be installed.
pub const INIT: u32 = 1;
/// A frame is about to be presented; `tick` is a frame counter.
pub const FRAME: u32 = 2;
/// A simulation tick ran; `data` is the tick's serialized payload when a mod produced one.
pub const TICK: u32 = 3;
/// A packet arrived on a channel; `data` is its payload.
pub const NET: u32 = 4;
/// The process is leaving; hooks are still installed.
pub const SHUTDOWN: u32 = 5;

/// One event as a handler sees it.
#[repr(C)]
pub struct Event<'a> {
    /// One of the kinds above.
    pub kind: u32,
    /// A frame counter or a simulation tick, depending on the kind.
    pub tick: u64,
    /// The payload: a tick's state, a packet, or nothing.
    pub data: &'a [u8],
}

/// A registered handler. `ctx` is whatever the mod passed at registration.
pub type Handler = unsafe extern "C" fn(ctx: usize, kind: u32, tick: u64, data: *const u8, len: usize);

#[derive(Default)]
struct Bus {
    handlers: Vec<(u32, usize, Handler)>,
    /// Set once a handler panicked; the loader then ignores it.
    failed: Vec<usize>,
}

static BUS: Mutex<Option<Bus>> = Mutex::new(None);

/// Registers `handler` for `kind`. Returns its index, which [`remove`] takes.
pub fn on(kind: u32, ctx: usize, handler: Handler) -> usize {
    let mut guard = BUS.lock().unwrap_or_else(|e| e.into_inner());
    let bus = guard.get_or_insert_with(Bus::default);
    bus.handlers.push((kind, ctx, handler));
    bus.handlers.len() - 1
}

/// Drops the handler at `index`, if it is still registered.
pub fn remove(index: usize) {
    let mut guard = BUS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(bus) = guard.as_mut() {
        if let Some(slot) = bus.handlers.get_mut(index) {
            // a null handler marks the slot as gone; indices stay stable for other holders
            slot.2 = noop;
            bus.failed.push(index);
        }
    }
}

unsafe extern "C" fn noop(_: usize, _: u32, _: u64, _: *const u8, _: usize) {}

/// Calls every handler registered for `kind`, in registration order.
pub fn emit(kind: u32, tick: u64, data: &[u8]) {
    let handlers: Vec<(usize, Handler)> = {
        let guard = BUS.lock().unwrap_or_else(|e| e.into_inner());
        match guard.as_ref() {
            Some(bus) => bus
                .handlers
                .iter()
                .enumerate()
                .filter(|(i, (k, _, _))| *k == kind && !bus.failed.contains(i))
                .map(|(_, &(_, ctx, f))| (ctx, f))
                .collect(),
            None => return,
        }
    };
    for (ctx, f) in handlers {
        // SAFETY: the handler was registered with this signature by the mod that owns `ctx`.
        unsafe { f(ctx, kind, tick, data.as_ptr(), data.len()) };
    }
}

/// How many handlers a kind has.
pub fn count(kind: u32) -> usize {
    let guard = BUS.lock().unwrap_or_else(|e| e.into_inner());
    guard
        .as_ref()
        .map(|b| b.handlers.iter().filter(|(k, _, _)| *k == kind).count())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    // handlers cannot unwind: they count, and never assert
    static A_CALLS: AtomicUsize = AtomicUsize::new(0);
    static B_CALLS: AtomicUsize = AtomicUsize::new(0);
    static LAST_LEN: AtomicUsize = AtomicUsize::new(0);

    unsafe extern "C" fn a(_: usize, kind: u32, _: u64, data: *const u8, len: usize) {
        if kind != FRAME {
            // a handler registered for one kind never sees another
            A_CALLS.store(usize::MAX, Ordering::SeqCst);
        }
        if len > 0 && !data.is_null() {
            LAST_LEN.store(len, Ordering::SeqCst);
        }
        A_CALLS.fetch_add(1, Ordering::SeqCst);
    }

    unsafe extern "C" fn b(_: usize, _: u32, _: u64, _: *const u8, _: usize) {
        B_CALLS.fetch_add(1, Ordering::SeqCst);
    }

    #[test]
    fn handlers_run_for_their_kind_and_stop_when_removed() {
        let (a0, b0) = (A_CALLS.load(Ordering::SeqCst), B_CALLS.load(Ordering::SeqCst));
        let ai = on(FRAME, 0, a);
        let bi = on(FRAME, 0, b);
        on(TICK, 0, b);
        on(NET, 0, b);
        emit(FRAME, 1, &[0xaa, 0xbb, 0xcc]);
        assert_eq!(A_CALLS.load(Ordering::SeqCst), a0 + 1);
        assert_eq!(LAST_LEN.load(Ordering::SeqCst), 3);
        assert_eq!(B_CALLS.load(Ordering::SeqCst), b0 + 1);
        remove(bi);
        emit(FRAME, 2, &[]);
        assert_eq!(A_CALLS.load(Ordering::SeqCst), a0 + 2);
        assert_eq!(B_CALLS.load(Ordering::SeqCst), b0 + 1, "a removed handler runs no more");
        emit(TICK, 3, &[]);
        emit(NET, 4, &[1]);
        assert_eq!(B_CALLS.load(Ordering::SeqCst), b0 + 3, "the other kinds still reach it");
        assert_eq!(count(FRAME), 2, "the removed slot still counts as registered");
        remove(ai);
    }
}
