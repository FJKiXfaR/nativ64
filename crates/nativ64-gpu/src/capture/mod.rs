//! Frame capture and offline replay: the frontend side.
//!
//! A capture records what one frame did at the backend boundary (the `execute` and `present`
//! calls of the GPU thread) together with what those calls need to run again in another
//! process: the objects the commands point at, the view registry and the memory the GPU reads.
//! The replay maps the captured addresses itself, recreates every object in place (the
//! pointers also live inside title memory and in the views), and feeds the same calls to a
//! backend. This module holds the part that does not depend on the backend: the encoding and
//! the objects.
//!
//! What each struct is, in the file that holds it:
//!
//! - [`wire`]: the little-endian encoding ([`wire::Wire`]) of everything below, and of
//!   [`Command`](crate::d3d12::command::Command) with its sub-types.
//! - [`objects::ResourceCapture`]: a resource object: its address, description and initial
//!   layout (the memory it covers is title memory, captured apart; restored with no ownership).
//! - [`objects::HeapCapture`]: a descriptor heap: description, first descriptor, and the memory
//!   range the backend imports whole (its descriptors are in captured memory).
//! - [`objects::PipelineCapture`]: a pipeline: root signature model, stages with their
//!   bytecode, graphics state and the serial the backend caches by.
//! - [`objects::RootSignatureCapture`], [`objects::CommandSignatureCapture`],
//!   [`objects::QueryHeapCapture`]: the other objects commands name.
//! - `Vec<(u32, View)>`: the view registry ([`crate::d3d12::descriptor::snapshot_views`]),
//!   each view at the index the descriptor slots in memory hold.
//!
//! Restoring is `restore_*` in the module of each object kind (`resource`, `descriptor`,
//! `pipeline`, `rootobj`, `signature`, `query`): the object is written at its captured address
//! with [`XObject::create_at`](crate::xobj::XObject::create_at) and never released.
//! `snapshot_*` reads a live object into the matching struct. [`live_resources`] and
//! [`live_heaps`] list what a capture has to snapshot.

pub mod file;
pub mod objects;
pub mod replay;
pub mod wire;

use std::collections::HashSet;
use std::hash::BuildHasherDefault;
use std::sync::Mutex;

use crate::fx::FxHasher;

/// A set of object addresses: insert at creation, remove at release.
pub(crate) struct LiveSet(Mutex<Option<HashSet<usize, BuildHasherDefault<FxHasher>>>>);

impl LiveSet {
    pub(crate) const fn new() -> Self {
        LiveSet(Mutex::new(None))
    }

    fn with<R>(&self, f: impl FnOnce(&mut HashSet<usize, BuildHasherDefault<FxHasher>>) -> R) -> R {
        let mut g = self.0.lock().unwrap_or_else(|e| e.into_inner());
        f(g.get_or_insert_with(HashSet::default))
    }

    pub(crate) fn insert(&self, obj: usize) {
        self.with(|s| s.insert(obj));
    }

    pub(crate) fn remove(&self, obj: usize) {
        self.with(|s| s.remove(&obj));
    }

    /// The members, lowest first.
    pub(crate) fn list(&self) -> Vec<usize> {
        let mut v: Vec<usize> = self.with(|s| s.iter().copied().collect());
        v.sort_unstable();
        v
    }
}

/// The resource objects alive, by address, lowest first.
pub fn live_resources() -> Vec<usize> {
    crate::d3d12::resource::LIVE.list()
}

/// The descriptor heap objects alive, by address, lowest first.
pub fn live_heaps() -> Vec<usize> {
    crate::d3d12::descriptor::LIVE_HEAPS.list()
}

/// Whether `obj` is a readable 8-byte-aligned address whose first word is `vtbl` (the address of
/// an object kind's table): the check that a pointer names an object of that kind.
pub(crate) fn has_vtbl(obj: usize, vtbl: usize) -> bool {
    if obj == 0 || !obj.is_multiple_of(8) {
        return false;
    }
    let mut v = 0u8;
    // SAFETY: `mincore` only reports on the page, whatever its address.
    let mapped = unsafe { libc::mincore((obj & !4095) as *mut std::ffi::c_void, 1, &mut v) == 0 };
    // SAFETY: the page is mapped and the pointer aligned, so the read cannot fault.
    mapped && unsafe { (obj as *const usize).read() } == vtbl
}

/// An anonymous read-write mapping for tests that recreate objects in place.
#[cfg(test)]
pub(crate) struct Region {
    pub(crate) base: usize,
    len: usize,
}

#[cfg(test)]
impl Region {
    pub(crate) fn new(len: usize) -> Region {
        // SAFETY: an anonymous private mapping at a kernel-chosen address.
        let p = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        assert_ne!(p, libc::MAP_FAILED);
        Region {
            base: p as usize,
            len,
        }
    }

    /// The address of the `k`-th object slot: a title pointer with room for its block.
    pub(crate) fn object(&self, k: usize) -> usize {
        self.base + 256 + k * 1024
    }
}

#[cfg(test)]
impl Drop for Region {
    fn drop(&mut self) {
        // SAFETY: the mapping made in `new`.
        unsafe { libc::munmap(self.base as *mut std::ffi::c_void, self.len) };
    }
}
