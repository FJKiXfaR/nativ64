//! COM objects with a runtime-built vtable.
//!
//! An object is a [`Hdr`] (vtable pointer first, then the reference count, the interface ids
//! it answers and how to free it) followed by its data. Vtables are `[usize]` slices built once
//! per interface: `IUnknown` first, the methods an interface implements, and for every other
//! slot a small machine-code thunk that logs "unimplemented <interface>::<method>" once and
//! returns `E_NOTIMPL` (a `void` method just ignores the value), so a title never crashes on a
//! missing method and the log says which one to write next.

use std::collections::HashSet;
use std::ffi::c_void;
use std::sync::atomic::{fence, AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};

pub use nativ64::com::{
    Guid, E_FAIL, E_INVALIDARG, E_NOINTERFACE, E_NOTIMPL, E_POINTER, HRESULT, IID_IUNKNOWN,
    S_FALSE, S_OK,
};

/// `DXGI_ERROR_NOT_FOUND`
pub const DXGI_ERROR_NOT_FOUND: HRESULT = 0x887A_0002_u32 as i32;
/// `DXGI_ERROR_MORE_DATA`
pub const DXGI_ERROR_MORE_DATA: HRESULT = 0x887A_0003_u32 as i32;
/// `DXGI_ERROR_UNSUPPORTED`
pub const DXGI_ERROR_UNSUPPORTED: HRESULT = 0x887A_0004_u32 as i32;

/// Builds a `Guid` from the usual textual groups.
pub const fn guid(a: u32, b: u16, c: u16, d: [u8; 8]) -> Guid {
    Guid::new(a, b, c, d)
}

/// Extra `QueryInterface` answers: a new reference to another object for `iid`.
pub type QiHook = unsafe fn(*mut Hdr, &Guid) -> Option<*mut Hdr>;

/// The start of every object.
#[repr(C)]
pub struct Hdr {
    vtbl: *const usize,
    refs: AtomicU32,
    iids: &'static [Guid],
    /// Answers `QueryInterface` for any id (placeholder objects).
    any: bool,
    hook: Option<QiHook>,
    free: unsafe fn(*mut Hdr),
    /// The interface table index (`names`), to check what a pointer the title gave back is.
    pub kind: usize,
}

/// An object: header, then data.
#[repr(C)]
pub struct Obj<T> {
    pub hdr: Hdr,
    pub data: T,
}

unsafe fn free_obj<T>(h: *mut Hdr) {
    drop(Box::from_raw(h as *mut Obj<T>));
}

impl<T> Obj<T> {
    /// A new object with one reference, answering `IUnknown` and `iids`.
    pub fn new(kind: usize, vtbl: &'static [usize], iids: &'static [Guid], data: T) -> *mut Obj<T> {
        Box::into_raw(Box::new(Obj {
            hdr: Hdr {
                vtbl: vtbl.as_ptr(),
                refs: AtomicU32::new(1),
                iids,
                any: false,
                hook: None,
                free: free_obj::<T>,
                kind,
            },
            data,
        }))
    }
}

impl Hdr {
    pub fn ref_count(&self) -> u32 {
        self.refs.load(Ordering::Acquire)
    }
    pub fn set_hook(&mut self, hook: QiHook) {
        self.hook = Some(hook);
    }
    pub fn answer_any(&mut self) {
        self.any = true;
    }
}

/// The data of `this`, when it is an object of interface `kind`.
///
/// # Safety
/// `this` is NULL or a pointer whose first fields are an [`Hdr`] (an object of ours), and `T`
/// is the data type objects of that `kind` carry.
pub unsafe fn data_of<'a, T>(this: *mut c_void, kind: usize) -> Option<&'a T> {
    let h = this as *mut Hdr;
    if h.is_null() || (*h).kind != kind {
        return None;
    }
    Some(&(*(this as *mut Obj<T>)).data)
}

/// `this` as an object header.
///
/// # Safety
/// `this` is a live object of ours.
pub unsafe fn hdr<'a>(this: *mut c_void) -> &'a Hdr {
    &*(this as *const Hdr)
}

pub unsafe extern "win64" fn add_ref(this: *mut c_void) -> u32 {
    (*(this as *mut Hdr)).refs.fetch_add(1, Ordering::Relaxed) + 1
}

pub unsafe extern "win64" fn release(this: *mut c_void) -> u32 {
    let h = this as *mut Hdr;
    let prev = (*h).refs.fetch_sub(1, Ordering::Release);
    if prev == 0 {
        // released past zero: keep it at zero, never free twice
        (*h).refs.store(0, Ordering::Relaxed);
        return 0;
    }
    if prev == 1 {
        fence(Ordering::Acquire);
        ((*h).free)(h);
    }
    prev - 1
}

pub unsafe extern "win64" fn query_interface(
    this: *mut c_void,
    iid: *const Guid,
    out: *mut *mut c_void,
) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    *out = std::ptr::null_mut();
    if iid.is_null() {
        return E_POINTER;
    }
    let h = this as *mut Hdr;
    let iid = *iid;
    if (*h).any || iid == IID_IUNKNOWN || (*h).iids.contains(&iid) {
        add_ref(this);
        *out = this;
        return S_OK;
    }
    if let Some(hook) = (*h).hook {
        if let Some(p) = hook(h, &iid) {
            *out = p as *mut c_void;
            return S_OK;
        }
    }
    if std::env::var_os("NATIV64_D3D11_LOG").is_some() {
        eprintln!(
            "nativ64-gpu: QueryInterface refused on {} for {:08x}-{:04x}-{:04x}-{:02x?}",
            slot_name_of_kind((*h).kind),
            iid.data1,
            iid.data2,
            iid.data3,
            iid.data4
        );
    }
    E_NOINTERFACE
}

fn slot_name_of_kind(kind: usize) -> &'static str {
    super::names::IFACES.get(kind).map_or("?", |i| i.name)
}

/// `QueryInterface` as a method the title calls on `this` for an interface it asked by `iid`,
/// written to `out`: the common tail of every `GetBuffer`, `GetParent`, `GetDevice`...
///
/// # Safety
/// `obj` is a live object of ours; `iid` and `out` as for `query_interface`.
pub unsafe fn query_into(obj: *mut c_void, iid: *const Guid, out: *mut *mut c_void) -> HRESULT {
    query_interface(obj, iid, out)
}

// ---------------------------------------------------------------- unimplemented slots

/// Every interface table's name and method names (space-separated, from slot 0).
pub struct Iface {
    pub name: &'static str,
    pub slots: &'static str,
}

fn iface_of(i: usize) -> &'static Iface {
    &super::names::IFACES[i]
}

fn slot_name(i: usize, slot: usize) -> String {
    iface_of(i)
        .slots
        .split_ascii_whitespace()
        .nth(slot)
        .map_or_else(|| format!("slot{slot}"), str::to_string)
}

/// The text logged for an unimplemented method.
pub fn unimplemented_message(iface: usize, slot: usize) -> String {
    format!(
        "nativ64: unimplemented D3D11/DXGI method {}::{} (slot {slot}, +{:#x})",
        iface_of(iface).name,
        slot_name(iface, slot),
        slot * 8
    )
}

extern "win64" fn unimplemented(id: u32) -> HRESULT {
    static SEEN: Mutex<Option<HashSet<u32>>> = Mutex::new(None);
    let first = SEEN
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(HashSet::new)
        .insert(id);
    if first {
        eprintln!(
            "{}",
            unimplemented_message((id >> 16) as usize, (id & 0xffff) as usize)
        );
    }
    E_NOTIMPL
}

/// Thunks live in executable pages of their own: `mov ecx, id; movabs rax, f; jmp rax`.
struct Arena {
    next: usize,
    end: usize,
}
const THUNK: usize = 64;
static ARENA: Mutex<Arena> = Mutex::new(Arena { next: 0, end: 0 });

/// The address of a thunk that reports slot `slot` of interface `iface` as unimplemented.
pub fn stub(iface: usize, slot: usize) -> usize {
    let mut a = ARENA.lock().unwrap_or_else(|e| e.into_inner());
    if a.next + THUNK > a.end {
        const CHUNK: usize = 64 * 1024;
        // SAFETY: a private anonymous mapping, never freed (thunks live for the process).
        let p = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                CHUNK,
                libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        assert!(p != libc::MAP_FAILED, "nativ64: no memory for COM thunks");
        a.next = p as usize;
        a.end = a.next + CHUNK;
    }
    let at = a.next;
    a.next += THUNK;
    let id = ((iface as u32) << 16) | slot as u32;
    let mut code = [0u8; 17];
    code[0] = 0xB9;
    code[1..5].copy_from_slice(&id.to_le_bytes());
    code[5] = 0x48;
    code[6] = 0xB8;
    code[7..15].copy_from_slice(&(unimplemented as *const () as usize as u64).to_le_bytes());
    code[15] = 0xFF;
    code[16] = 0xE0;
    // SAFETY: `at..at+THUNK` is inside the writable, executable mapping and not shared.
    unsafe { std::ptr::copy_nonoverlapping(code.as_ptr(), at as *mut u8, code.len()) };
    at
}

/// `NATIV64_D3D11_CALLS=1`: every implemented method of the context and the swapchain logs its
/// name when called (one line per call).
fn calls_traced() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("NATIV64_D3D11_CALLS").is_some())
}

extern "win64" fn trace_call(id: u32) {
    let (i, s) = ((id >> 16) as usize, (id & 0xffff) as usize);
    if iface_of(i).name.contains("DeviceContext") || iface_of(i).name.contains("SwapChain") {
        eprintln!("nativ64-call {}::{}", iface_of(i).name, slot_name(i, s));
    }
}

/// A thunk that logs the call and then continues in `real` with the arguments untouched.
fn trace_thunk(iface: usize, slot: usize, real: usize) -> usize {
    let at = stub(iface, slot);
    let id = ((iface as u32) << 16) | slot as u32;
    let mut c: Vec<u8> = vec![0x51, 0x52, 0x41, 0x50, 0x41, 0x51]; // push rcx, rdx, r8, r9
    c.extend([0x48, 0x83, 0xEC, 0x28]); // sub rsp, 0x28
    c.push(0xB9);
    c.extend(id.to_le_bytes()); // mov ecx, id
    c.extend([0x48, 0xB8]);
    c.extend((trace_call as *const () as usize as u64).to_le_bytes()); // movabs rax, trace_call
    c.extend([0xFF, 0xD0]); // call rax
    c.extend([0x48, 0x83, 0xC4, 0x28]); // add rsp, 0x28
    c.extend([0x41, 0x59, 0x41, 0x58, 0x5A, 0x59]); // pop r9, r8, rdx, rcx
    c.extend([0x48, 0xB8]);
    c.extend((real as u64).to_le_bytes()); // movabs rax, real
    c.extend([0xFF, 0xE0]); // jmp rax
    assert!(c.len() <= THUNK);
    // SAFETY: `at..at+THUNK` is this thunk's own slot in the executable mapping.
    unsafe { std::ptr::copy_nonoverlapping(c.as_ptr(), at as *mut u8, c.len()) };
    at
}

/// A vtable for interface `iface` (one slot per method name `names` lists): `IUnknown`, then
/// `over` (method name, function), then thunks for the rest. Built once; the slice lives for
/// the process. A name `over` gives that the interface lacks panics (a layout mistake).
pub fn vtable(iface: usize, over: &[(&str, usize)]) -> &'static [usize] {
    vtable_n(
        iface,
        // a few thunks past the last known method: a revision of the interface newer than ours
        iface_of(iface).slots.split_ascii_whitespace().count() + 8,
        over,
    )
}

/// As `vtable`, with `slots` entries (placeholders have more than their names list).
pub fn vtable_n(iface: usize, slots: usize, over: &[(&str, usize)]) -> &'static [usize] {
    let mut v = vec![0usize; slots];
    v[0] = query_interface as *const () as usize;
    v[1] = add_ref as *const () as usize;
    v[2] = release as *const () as usize;
    for (s, e) in v.iter_mut().enumerate().skip(3) {
        *e = stub(iface, s);
    }
    for &(name, f) in over {
        let s = iface_of(iface)
            .slots
            .split_ascii_whitespace()
            .position(|n| n == name)
            .unwrap_or_else(|| panic!("{} has no method {name}", iface_of(iface).name));
        assert!(s >= 3 && s < slots, "slot {s} outside the table");
        v[s] = if calls_traced() {
            trace_thunk(iface, s, f)
        } else {
            f
        };
    }
    Box::leak(v.into_boxed_slice())
}

/// A table built on first use.
pub struct Table(OnceLock<&'static [usize]>);
impl Table {
    pub const fn new() -> Table {
        Table(OnceLock::new())
    }
    pub fn get(&self, build: impl FnOnce() -> &'static [usize]) -> &'static [usize] {
        self.0.get_or_init(build)
    }
}
impl Default for Table {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dx::names::*;

    static IIDS: [Guid; 1] = [Guid::new(1, 2, 3, [4; 8])];

    #[test]
    fn refcount_query_and_free() {
        static T: Table = Table::new();
        let vt = T.get(|| vtable_n(DXGI_ADAPTER, 8, &[]));
        let o = Obj::new(DXGI_ADAPTER, vt, &IIDS, 5u32);
        let p = o as *mut c_void;
        unsafe {
            assert_eq!((*o).hdr.ref_count(), 1);
            let mut out = std::ptr::null_mut();
            assert_eq!(query_interface(p, &IIDS[0], &mut out), S_OK);
            assert_eq!(out, p);
            assert_eq!((*o).hdr.ref_count(), 2);
            assert_eq!(query_interface(p, &IID_IUNKNOWN, &mut out), S_OK);
            assert_eq!(release(p), 2);
            assert_eq!(release(p), 1);
            let other = Guid::new(9, 9, 9, [9; 8]);
            assert_eq!(query_interface(p, &other, &mut out), E_NOINTERFACE);
            assert!(out.is_null());
            assert_eq!(query_interface(p, std::ptr::null(), &mut out), E_POINTER);
            assert_eq!(data_of::<u32>(p, DXGI_ADAPTER), Some(&5));
            assert!(data_of::<u32>(p, DXGI_OUTPUT).is_none());
            assert_eq!(release(p), 0);
        }
    }

    #[test]
    fn unfilled_slots_return_not_implemented_without_crashing() {
        let vt = vtable_n(D3D11_DEVICE, 70, &[]);
        assert_eq!(vt.len(), 70);
        for s in [3usize, 20, 69] {
            // SAFETY: the thunk takes no argument and returns an HRESULT.
            let f: extern "win64" fn() -> HRESULT = unsafe { std::mem::transmute(vt[s]) };
            assert_eq!(f(), E_NOTIMPL);
        }
        assert_eq!(
            unimplemented_message(D3D11_DEVICE, 5),
            "nativ64: unimplemented D3D11/DXGI method ID3D11Device::CreateTexture2D (slot 5, +0x28)"
        );
    }
}
