//! Resources (`ID3D12Resource`). Memory is unified: a resource is a description over title
//! memory, and its GPU address is that memory's CPU address.
//!
//! First kind: `CreateResourceAtAddressX`-style placement (device slot 133), a resource at an
//! address the title mapped itself. Committed and heap-placed resources come with their slots.

use std::ffi::c_void;

use crate::capture::objects::ResourceCapture;
use crate::d3d12::device::{E_INVALIDARG, E_OUTOFMEMORY};
use crate::d3d12::info::HeapProperties;
use crate::d3d12::object::{guid, hand_out, with_child_methods, PAGEABLE_IIDS};
use crate::texture::Layout;
use crate::xobj::{Guid, Iface, SlotTable, XObject, HRESULT, S_OK};

pub static RESOURCE_IIDS: [Guid; 4] = [
    guid(
        0x696442be,
        0xa72e,
        0x4059,
        [0xbc, 0x79, 0x5b, 0x5c, 0x98, 0x04, 0x0f, 0xad],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

/// `D3D12_RESOURCE_DESC`, as the title passes it (the newer description starts the same and
/// adds a sampler feedback mip region, ignored here).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ResourceDesc {
    pub dimension: u32,
    pub alignment: u64,
    pub width: u64,
    pub height: u32,
    pub depth_or_array_size: u16,
    pub mip_levels: u16,
    pub format: u32,
    pub sample_count: u32,
    pub sample_quality: u32,
    pub layout: u32,
    pub flags: u32,
}
const _: () = assert!(size_of::<ResourceDesc>() == 56);

/// Console fields from `+0x08` (none are read by inlined code that we know of); then ours.
#[repr(C)]
pub struct ResourceData {
    bits: u32,
    console_refs: u32,
    /// The memory the resource covers; also its GPU address.
    pub address: u64,
    pub desc: ResourceDesc,
    /// Initial barrier layout (`-1` when the creation call gives none).
    pub layout: u32,
    /// Committed resources own their memory (released with the resource), taken with these
    /// `XMemAlloc` attributes; 0 for memory the title owns.
    owned: u64,
}

/// The resource objects alive (by address), for the frame capture.
pub(crate) static LIVE: crate::capture::LiveSet = crate::capture::LiveSet::new();

/// The objects released since the last [`take_released`] (their addresses): the backend frees
/// what it made for them. Drained every submission, so it stays short. (Tests run in parallel
/// threads, each with its own backend: the list is per thread there.)
#[cfg(not(test))]
static RELEASED: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());
#[cfg(test)]
thread_local! {
    static RELEASED: std::cell::RefCell<Vec<usize>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn push_released(obj: usize) {
    #[cfg(not(test))]
    RELEASED.lock().unwrap_or_else(|e| e.into_inner()).push(obj);
    #[cfg(test)]
    RELEASED.with(|r| r.borrow_mut().push(obj));
}

/// The resource objects released since the last call, by address. The address may already
/// name a new resource.
pub(crate) fn take_released() -> Vec<usize> {
    #[cfg(not(test))]
    return std::mem::take(&mut *RELEASED.lock().unwrap_or_else(|e| e.into_inner()));
    #[cfg(test)]
    return RELEASED.with(|r| std::mem::take(&mut *r.borrow_mut()));
}

impl Drop for ResourceData {
    fn drop(&mut self) {
        // The console fields sit at `+8` of the object, whose vtable word is at `+0`. The
        // allocation is still ours while the data drops: clearing the word makes `desc_of` and
        // `info_of` refuse a released object (and its freed memory, once reused, as well).
        let obj = (self as *mut Self)
            .cast::<u8>()
            .wrapping_sub(8)
            .cast::<usize>();
        // SAFETY: `ResourceData` only lives at `+8` of an `XObject` block, inside which `obj`
        // lies (the drop runs from `XObject::release`).
        unsafe {
            if obj.read() == std::ptr::addr_of!(TABLE) as usize {
                obj.write(0);
                LIVE.remove(obj as usize);
                push_released(obj as usize);
            }
        }
        if self.owned != 0 {
            crate::xmem::free(self.address as *mut c_void, self.owned);
        }
    }
}

static TABLE: SlotTable<32> =
    with_child_methods(SlotTable::new(Iface::Resource).with_iunknown::<ResourceData>())
        .with(8, map as *const ())
        .with(9, unmap as *const ())
        .with(10, get_desc as *const ())
        .with(11, get_gpu_virtual_address as *const ());

/// The description of `ptr` when it is one of our resources (its vtable pointer is ours), else
/// `None`.
///
/// # Safety
/// `ptr` is NULL or points at readable memory of at least 8 bytes.
pub(crate) unsafe fn desc_of(ptr: *mut c_void) -> Option<ResourceDesc> {
    if ptr.is_null() || ptr.cast::<usize>().read_unaligned() != std::ptr::addr_of!(TABLE) as usize {
        return None;
    }
    Some(XObject::<ResourceData>::data(ptr).desc)
}

/// The description and memory address of `ptr` when it is one of our resources.
///
/// # Safety
/// `ptr` is NULL or points at readable memory of at least 8 bytes.
pub(crate) unsafe fn info_of(ptr: *mut c_void) -> Option<(ResourceDesc, u64)> {
    desc_of(ptr)?;
    let d = XObject::<ResourceData>::data(ptr);
    Some((d.desc, d.address))
}

/// Whether 8 bytes at `ptr` can be read without faulting. Live, a page that `mincore` reports
/// is enough: the pointers come from our own allocations, never from a range the title
/// decommitted. In replay mode the title's address ranges are reserved `PROT_NONE` before they
/// are filled, which `mincore` accepts, so the read itself is tried through the kernel (a
/// syscall that copies, so kept off the live path).
fn mapped(ptr: *mut c_void) -> bool {
    if !crate::backend::vk::replay_mode() {
        let page = ptr as usize & !4095;
        let mut v = 0u8;
        // SAFETY: `mincore` only reports on the page, whatever its address.
        return unsafe { libc::mincore(page as *mut c_void, 1, &mut v) == 0 };
    }
    let mut word = 0u64;
    let local = libc::iovec {
        iov_base: std::ptr::addr_of_mut!(word).cast(),
        iov_len: 8,
    };
    let remote = libc::iovec {
        iov_base: ptr,
        iov_len: 8,
    };
    // SAFETY: the kernel copies from our own address space and reports a fault as an error.
    unsafe { libc::process_vm_readv(libc::getpid(), &local, 1, &remote, 1, 0) == 8 }
}

/// As [`info_of`], for a pointer that may be anything: a view the title made of a resource
/// it has since released stays in the descriptor registry, and the backend reads its resource
/// long after. NULL, an unmapped page and an object that is not ours give `None`; released
/// memory that was reused cannot be told from a live resource (shortcut).
pub(crate) fn info_of_checked(ptr: *mut c_void) -> Option<(ResourceDesc, u64)> {
    if ptr.is_null() || !(ptr as usize).is_multiple_of(8) || !mapped(ptr) {
        return None;
    }
    // SAFETY: the page is mapped, so the vtable read is safe; a match makes it our object.
    unsafe { info_of(ptr) }
}

/// `ID3D12Device::CreateResourceAtAddressX(address, desc1, layout, clear, riid, out)` (device
/// slot 133): a resource over memory the title mapped itself. The clear value is not kept.
/// Shortcut: the address is not checked against the memory tables.
///
/// # Safety
/// `desc` is NULL or a description; `iid` and `out` are NULL or valid.
pub unsafe extern "win64" fn create_at_address(
    _this: *mut c_void,
    address: u64,
    desc: *const ResourceDesc,
    layout: u32,
    _clear: *const c_void,
    iid: *const Guid,
    out: *mut *mut c_void,
) -> HRESULT {
    if address == 0 || desc.is_null() {
        if !out.is_null() {
            *out = std::ptr::null_mut();
        }
        return E_INVALIDARG;
    }
    let desc = desc.read_unaligned();
    let hr = hand_out(
        &TABLE,
        Iface::Resource,
        &RESOURCE_IIDS,
        || ResourceData {
            bits: 0,
            console_refs: 0,
            address,
            desc,
            layout,
            owned: 0,
        },
        iid,
        out,
    );
    if hr == S_OK {
        LIVE.insert(*out as usize);
    }
    hr
}

/// The data of the resource `obj`, if it is one of ours (and readable).
pub fn snapshot_resource(obj: usize) -> Option<ResourceCapture> {
    if !crate::capture::has_vtbl(obj, std::ptr::addr_of!(TABLE) as usize) {
        return None;
    }
    // SAFETY: the vtable word matches, so `obj` is one of our live resources.
    let d = unsafe { XObject::<ResourceData>::data(obj as *mut c_void) };
    Some(ResourceCapture {
        obj,
        address: d.address,
        desc: d.desc,
        layout: d.layout,
    })
}

/// The bytes [`restore_resource`] writes from `obj - PREFIX_SIZE`: the whole object block.
pub fn restored_block_size() -> usize {
    XObject::<ResourceData>::block_size()
}

/// Recreates a resource at its captured address (see [`XObject::create_at`]); it owns no
/// memory and is never released. NULL when the address cannot hold an object.
///
/// # Safety
/// The memory around `c.obj` is writable and unused ([`XObject::create_at`]).
pub unsafe fn restore_resource(c: &ResourceCapture) -> *mut c_void {
    // `ResourceData`'s destructor expects to sit in an object: never build one for nothing
    if !XObject::<ResourceData>::placeable(c.obj) {
        return std::ptr::null_mut();
    }
    let obj = XObject::create_at(
        c.obj,
        &TABLE,
        Iface::Resource,
        &RESOURCE_IIDS,
        ResourceData {
            bits: 0,
            console_refs: 0,
            address: c.address,
            desc: c.desc,
            layout: c.layout,
            owned: 0,
        },
    );
    if !obj.is_null() {
        LIVE.insert(obj as usize);
    }
    obj
}

/// Shared by the committed creation slots: zeroed memory sized and aligned by `footprint`, at
/// an address that is the resource's GPU address. Shortcut: the heap properties and flags are
/// not used (all memory is the same host memory) and the clear value is not kept.
unsafe fn create_committed(
    heap: *const HeapProperties,
    desc: *const ResourceDesc,
    layout: u32,
    iid: *const Guid,
    out: *mut *mut c_void,
) -> HRESULT {
    if heap.is_null() || desc.is_null() {
        if !out.is_null() {
            *out = std::ptr::null_mut();
        }
        return E_INVALIDARG;
    }
    let desc = desc.read_unaligned();
    let info = match footprint(&desc) {
        Ok(info) => info,
        Err(why) => {
            eprintln!("nativ64: no size for committed resource {desc:?}: {why}");
            if !out.is_null() {
                *out = std::ptr::null_mut();
            }
            return E_INVALIDARG;
        }
    };
    if out.is_null() {
        // only asks whether creation would work
        return hand_out(
            &TABLE,
            Iface::Resource,
            &RESOURCE_IIDS,
            || -> ResourceData { unreachable!() },
            iid,
            out,
        );
    }
    let Ok(size) = usize::try_from(info.size) else {
        *out = std::ptr::null_mut();
        return E_INVALIDARG;
    };
    // The memory comes from `XMemAlloc`, so the title's allocation hook (its own pool for
    // graphics memory) sees the request as it would on the console.
    let attributes = crate::xmem::GPU_ALLOC_ATTRIBUTES
        | u64::from(info.alignment.max(KIB_64).trailing_zeros()) << 24;
    let address = crate::xmem::alloc(size, attributes);
    if address.is_null() {
        eprintln!("nativ64: no memory for committed resource {desc:?}");
        *out = std::ptr::null_mut();
        return E_OUTOFMEMORY;
    }
    let hr = hand_out(
        &TABLE,
        Iface::Resource,
        &RESOURCE_IIDS,
        || ResourceData {
            bits: 0,
            console_refs: 0,
            address: address as u64,
            desc,
            layout,
            owned: attributes,
        },
        iid,
        out,
    );
    if hr == S_OK {
        LIVE.insert(*out as usize);
    } else {
        crate::xmem::free(address, attributes);
    }
    hr
}

/// `ID3D12Device::CreateCommittedResource(heap, heap_flags, desc, state, clear, riid, out)`
/// (device slot 27). The initial state is not tracked (layout `-1`).
///
/// # Safety
/// Pointers are NULL or valid.
pub unsafe extern "win64" fn create_committed_resource(
    _this: *mut c_void,
    heap: *const HeapProperties,
    _heap_flags: u32,
    desc: *const ResourceDesc,
    _state: u32,
    _clear: *const c_void,
    iid: *const Guid,
    out: *mut *mut c_void,
) -> HRESULT {
    create_committed(heap, desc, u32::MAX, iid, out)
}

/// `CreateCommittedResource3(heap, heap_flags, desc1, initial_layout, clear, protected_session,
/// castable_count, castable_formats, riid, out)` (device slot 127, `+0x3f8`).
///
/// # Safety
/// Pointers are NULL or valid.
pub unsafe extern "win64" fn create_committed_resource3(
    _this: *mut c_void,
    heap: *const HeapProperties,
    _heap_flags: u32,
    desc: *const ResourceDesc,
    layout: u32,
    _clear: *const c_void,
    _protected_session: *mut c_void,
    _castable_count: u32,
    _castable: *const u32,
    iid: *const Guid,
    out: *mut *mut c_void,
) -> HRESULT {
    create_committed(heap, desc, layout, iid, out)
}

const BUFFER: u32 = 1;
const KIB_64: u64 = 64 << 10;

/// `D3D12_RESOURCE_ALLOCATION_INFO`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AllocationInfo {
    pub size: u64,
    pub alignment: u64,
}

/// What a resource takes in memory: buffers their width rounded up to 64 KiB, textures what
/// their console layout takes (`texture::Layout`). The error says why there is no known size
/// (zero or overflowing sizes, a bad alignment, a texture we cannot lay out); the API itself
/// cannot fail, it reports the documented size `u64::MAX`.
fn footprint(desc: &ResourceDesc) -> Result<AllocationInfo, String> {
    if desc.dimension != BUFFER {
        let layout = Layout::new(desc).map_err(|e| e.to_string())?;
        return Ok(AllocationInfo {
            size: layout.size,
            alignment: layout.alignment,
        });
    }
    if desc.width == 0 {
        return Err("zero width".into());
    }
    let alignment = desc.alignment.max(KIB_64);
    alignment
        .is_power_of_two()
        .then_some(())
        .ok_or("alignment is not a power of two")?;
    Ok(AllocationInfo {
        size: desc
            .width
            .checked_next_multiple_of(KIB_64)
            .ok_or("size overflows")?,
        alignment,
    })
}

/// The footprint of resources placed one after another; an unknown one gives the documented
/// size `u64::MAX`.
fn placed_together(descs: &[ResourceDesc]) -> AllocationInfo {
    placed_together_with(descs, |_, _, _| {})
}

/// `placed_together`, telling `placed(index, offset, info)` where each resource goes.
fn placed_together_with(
    descs: &[ResourceDesc],
    mut placed: impl FnMut(usize, u64, AllocationInfo),
) -> AllocationInfo {
    let unknown = AllocationInfo {
        size: u64::MAX,
        alignment: 0,
    };
    let mut total = AllocationInfo {
        size: 0,
        alignment: KIB_64,
    };
    for (index, desc) in descs.iter().enumerate() {
        let one = match footprint(desc) {
            Ok(one) => one,
            Err(why) => {
                eprintln!("nativ64: no allocation size for resource {desc:?}: {why}");
                return unknown;
            }
        };
        let Some(offset) = total.size.checked_next_multiple_of(one.alignment) else {
            return unknown;
        };
        placed(index, offset, one);
        total.size = offset.saturating_add(one.size);
        total.alignment = total.alignment.max(one.alignment);
    }
    total
}

/// `ID3D12Device::GetResourceAllocationInfo(visible_mask, count, descs)` (device slot 25). The
/// 16-byte result comes through the hidden pointer, passed first (`this` second).
///
/// # Safety
/// `out` is NULL or has room for the result; `descs` is NULL or holds `count` descriptions.
pub unsafe extern "win64" fn get_resource_allocation_info(
    out: *mut AllocationInfo,
    _this: *mut c_void,
    _visible_mask: u32,
    count: u32,
    descs: *const ResourceDesc,
) -> *mut AllocationInfo {
    let descs = if descs.is_null() {
        &[][..]
    } else {
        std::slice::from_raw_parts(descs, count as usize)
    };
    if !out.is_null() {
        out.write(placed_together(descs));
    }
    out
}

/// One `D3D12_RESOURCE_ALLOCATION_INFO1`: where a resource goes in the group, and its own
/// alignment and size.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AllocationInfo1 {
    pub offset: u64,
    pub alignment: u64,
    pub size: u64,
}

/// Stride of `D3D12_RESOURCE_DESC1` (our 56-byte description, then the 12-byte sampler
/// feedback mip region, padded).
const RESOURCE_DESC1_SIZE: usize = 0x48;

/// `ID3D12Device::GetResourceAllocationInfo2(visible_mask, count, descs1, infos)` (device slot
/// 108, `+0x360`): slot 25 for newer descriptions, which also reports each resource's
/// placement in `infos` when it is not NULL. The hidden result pointer comes first.
///
/// # Safety
/// `out` is NULL or has room for the result; `descs` is NULL or holds `count` descriptions of
/// 0x48 bytes; `infos` is NULL or has room for `count` entries.
pub unsafe extern "win64" fn get_resource_allocation_info2(
    out: *mut AllocationInfo,
    _this: *mut c_void,
    _visible_mask: u32,
    count: u32,
    descs: *const u8,
    infos: *mut AllocationInfo1,
) -> *mut AllocationInfo {
    let descs: Vec<ResourceDesc> = if descs.is_null() {
        vec![]
    } else {
        (0..count as usize)
            .map(|i| {
                descs
                    .add(i * RESOURCE_DESC1_SIZE)
                    .cast::<ResourceDesc>()
                    .read_unaligned()
            })
            .collect()
    };
    let total = placed_together_with(&descs, |index, offset, one| {
        if !infos.is_null() {
            infos.add(index).write_unaligned(AllocationInfo1 {
                offset,
                alignment: one.alignment,
                size: one.size,
            });
        }
    });
    if !out.is_null() {
        out.write(total);
    }
    out
}

/// Slot 8, `Map(subresource, read_range, out)`: memory is always mapped; a NULL `out` only asks
/// for residency.
unsafe extern "win64" fn map(
    this: *mut c_void,
    _subresource: u32,
    _read: *const c_void,
    out: *mut *mut c_void,
) -> HRESULT {
    if !out.is_null() {
        *out = crate::xobj::XObject::<ResourceData>::data(this).address as *mut c_void;
    }
    S_OK
}

/// Slot 9, `Unmap(subresource, written_range)`.
unsafe extern "win64" fn unmap(_this: *mut c_void, _subresource: u32, _written: *const c_void) {}

/// Slot 10, `GetDesc()`: returns a struct through a hidden pointer. Unlike the device methods,
/// `this` comes first (`rcx`) and the pointer second (`rdx`): the title's call site, seen with
/// gdb, loads `rcx` from the resource and `rdx` from its own stack buffer.
unsafe extern "win64" fn get_desc(this: *mut c_void, out: *mut ResourceDesc) -> *mut ResourceDesc {
    if !out.is_null() {
        out.write(crate::xobj::XObject::<ResourceData>::data(this).desc);
    }
    out
}

/// Slot 11, `GetGPUVirtualAddress()`.
unsafe extern "win64" fn get_gpu_virtual_address(this: *mut c_void) -> u64 {
    crate::xobj::XObject::<ResourceData>::data(this).address
}

/// Page pools the title registered, as `(address, pages)`; a handle is the index plus one, a
/// removed pool leaves `None`. `CopyPageMappingsBatchX` reads them.
static PAGE_POOLS: std::sync::Mutex<Vec<Option<(u64, u32)>>> = std::sync::Mutex::new(Vec::new());

fn page_pools() -> std::sync::MutexGuard<'static, Vec<Option<(u64, u32)>>> {
    PAGE_POOLS.lock().unwrap_or_else(|e| e.into_inner())
}

/// The address of the live page pool with this handle.
pub fn page_pool_address(handle: u64) -> Option<u64> {
    let index = usize::try_from(handle).ok()?.checked_sub(1)?;
    page_pools().get(index).copied().flatten().map(|(a, _)| a)
}

/// The console's `RegisterPagePoolX(address, page count, handle out)` (device slot 74, `+0x250`).
///
/// # Safety
/// `out` is NULL or writable for a handle.
pub unsafe extern "win64" fn register_page_pool(
    _this: *mut c_void,
    address: u64,
    pages: u32,
    out: *mut usize,
) -> HRESULT {
    if out.is_null() || pages == 0 || !address.is_multiple_of(KIB_64) {
        return E_INVALIDARG;
    }
    let mut pools = page_pools();
    pools.push(Some((address, pages)));
    *out = pools.len();
    S_OK
}

/// The console's `UnregisterPagePoolX(handle)` (device slot 75, `+0x258`).
pub extern "win64" fn unregister_page_pool(_this: *mut c_void, handle: usize) -> HRESULT {
    match page_pools().get_mut(handle.wrapping_sub(1)) {
        Some(pool @ Some(_)) => {
            *pool = None;
            S_OK
        }
        _ => E_INVALIDARG,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::d3d12::object::S_FALSE;
    use crate::xobj::{XObject, E_NOINTERFACE};

    #[test]
    fn page_pools_register_and_unregister() {
        unsafe {
            let n = std::ptr::null_mut();
            let (mut a, mut b) = (0usize, 0usize);
            assert_eq!(register_page_pool(n, 0x10_0000, 4, &mut a), S_OK);
            assert_eq!(register_page_pool(n, 0x20_0000, 1, &mut b), S_OK);
            assert_ne!((a, b), (0, 0));
            assert_ne!(a, b);
            assert_eq!(register_page_pool(n, 0x10_0000, 0, &mut a), E_INVALIDARG);
            assert_eq!(register_page_pool(n, 0x10_0800, 1, &mut a), E_INVALIDARG);
            assert_eq!(
                register_page_pool(n, 0x10_0000, 1, std::ptr::null_mut()),
                E_INVALIDARG
            );
        }
        let mut h = 0usize;
        unsafe { register_page_pool(std::ptr::null_mut(), 0x30_0000, 2, &mut h) };
        assert_eq!(unregister_page_pool(std::ptr::null_mut(), h), S_OK);
        assert_eq!(unregister_page_pool(std::ptr::null_mut(), h), E_INVALIDARG);
        assert_eq!(unregister_page_pool(std::ptr::null_mut(), 0), E_INVALIDARG);
    }

    fn buffer(width: u64) -> ResourceDesc {
        ResourceDesc {
            dimension: 1,
            width,
            height: 1,
            depth_or_array_size: 1,
            mip_levels: 1,
            sample_count: 1,
            layout: 1,
            ..Default::default()
        }
    }

    #[test]
    fn create_at_address_and_methods() {
        unsafe {
            let n = std::ptr::null_mut();
            let desc = buffer(0x1000);
            let mut r = n;
            assert_eq!(
                create_at_address(
                    n,
                    0x10b0_0000,
                    &desc,
                    u32::MAX,
                    std::ptr::null(),
                    &RESOURCE_IIDS[0],
                    &mut r
                ),
                S_OK
            );
            assert_eq!(get_gpu_virtual_address(r), 0x10b0_0000);
            let mut mapped = n;
            assert_eq!(map(r, 0, std::ptr::null(), &mut mapped), S_OK);
            assert_eq!(mapped as u64, 0x10b0_0000);
            assert_eq!(map(r, 0, std::ptr::null(), std::ptr::null_mut()), S_OK);
            unmap(r, 0, std::ptr::null());
            let mut got = ResourceDesc::default();
            assert_eq!(get_desc(r, &mut got), &mut got as *mut _);
            assert_eq!(got, desc);
            // a NULL buffer writes nothing and the object stays intact
            assert!(get_desc(r, std::ptr::null_mut()).is_null());
            assert_eq!(get_gpu_virtual_address(r), 0x10b0_0000);
            // through the vtable, as the title calls it
            let vtbl = *(r as *const *const *const ());
            let f: unsafe extern "win64" fn(*mut c_void) -> u64 =
                std::mem::transmute(*vtbl.add(11));
            assert_eq!(f(r), 0x10b0_0000);
            assert_eq!(XObject::<ResourceData>::data(r).layout, u32::MAX);
            // the checked reader answers for ours and for pointers that are not objects
            assert_eq!(info_of_checked(r), Some((desc, 0x10b0_0000)));
            assert_eq!(info_of_checked(n), None);
            assert_eq!(info_of_checked(0x78 as *mut c_void), None);
            assert_eq!(info_of_checked(0x7000_0000_0000 as *mut c_void), None);
            assert_eq!(XObject::<ResourceData>::release(r), 0);
        }
    }

    #[test]
    fn allocation_info_places_resources_in_order() {
        unsafe {
            let n = std::ptr::null_mut();
            let mut info = AllocationInfo {
                size: 0,
                alignment: 0,
            };
            let one = [buffer(100)];
            assert_eq!(
                get_resource_allocation_info(&mut info, n, 1, 1, one.as_ptr()),
                &mut info as *mut _
            );
            assert_eq!(
                info,
                AllocationInfo {
                    size: 65536,
                    alignment: 65536
                }
            );
            let mut big = buffer(65537);
            big.alignment = 1 << 22;
            let two = [buffer(1), big, buffer(70000)];
            get_resource_allocation_info(&mut info, n, 1, 3, two.as_ptr());
            // 64K, then 4 MiB aligned (+128K), then 128K at the next 64K
            assert_eq!(
                info,
                AllocationInfo {
                    size: (4 << 20) + 131072 + 131072,
                    alignment: 1 << 22
                }
            );
            // nothing: an empty placement
            get_resource_allocation_info(&mut info, n, 1, 0, std::ptr::null());
            assert_eq!(
                info,
                AllocationInfo {
                    size: 0,
                    alignment: 65536
                }
            );
            // unknown: zero width, a texture, bad alignment, overflow
            let mut bad = buffer(16);
            bad.alignment = 100_000;
            let mut huge = buffer(u64::MAX);
            huge.alignment = 0;
            let mut texture = buffer(16);
            texture.dimension = 3;
            for d in [buffer(0), texture, bad, huge] {
                get_resource_allocation_info(&mut info, n, 1, 1, &d);
                assert_eq!(
                    info,
                    AllocationInfo {
                        size: u64::MAX,
                        alignment: 0
                    },
                    "{d:?}"
                );
            }
            assert!(
                get_resource_allocation_info(std::ptr::null_mut(), n, 1, 0, std::ptr::null())
                    .is_null()
            );
        }
    }

    #[test]
    fn allocation_info_of_textures() {
        unsafe {
            let n = std::ptr::null_mut();
            let mut info = AllocationInfo {
                size: 0,
                alignment: 0,
            };
            // the reference render target, with a buffer placed after it
            let rt = ResourceDesc {
                dimension: 3,
                width: 3840,
                height: 2160,
                depth_or_array_size: 1,
                mip_levels: 1,
                format: 28,
                sample_count: 1,
                flags: 0x5,
                ..Default::default()
            };
            get_resource_allocation_info(&mut info, n, 1, 1, &rt);
            assert_eq!(
                info,
                AllocationInfo {
                    size: 33_521_664,
                    alignment: 65536
                }
            );
            let two = [rt, buffer(1)];
            get_resource_allocation_info(&mut info, n, 1, 2, two.as_ptr());
            assert_eq!(info.size, 512 * 65536 + 65536);
            // a small texture keeps its block alignment; the group stays 64 KiB aligned
            let small = ResourceDesc {
                width: 16,
                height: 16,
                flags: 0,
                ..rt
            };
            get_resource_allocation_info(&mut info, n, 1, 1, &small);
            assert_eq!(
                info,
                AllocationInfo {
                    size: 4096,
                    alignment: 65536
                }
            );
            // MSAA gets the 4 MiB alignment
            let msaa = ResourceDesc {
                sample_count: 4,
                ..rt
            };
            get_resource_allocation_info(&mut info, n, 1, 1, &msaa);
            assert_eq!(info.alignment, 4 << 20);
            assert_ne!(info.size, u64::MAX);
            // MSAA with mips and VAR layouts have no size
            for bad in [
                ResourceDesc {
                    sample_count: 4,
                    mip_levels: 2,
                    ..rt
                },
                ResourceDesc {
                    layout: 0x100 | 28,
                    ..rt
                },
            ] {
                get_resource_allocation_info(&mut info, n, 1, 1, &bad);
                assert_eq!(info.size, u64::MAX);
            }
        }
    }

    #[test]
    fn create_errors() {
        unsafe {
            let n = std::ptr::null_mut();
            let desc = buffer(16);
            let mut r = std::ptr::dangling_mut::<c_void>();
            let iid = &RESOURCE_IIDS[0];
            assert_eq!(
                create_at_address(n, 0, &desc, 0, std::ptr::null(), iid, &mut r),
                E_INVALIDARG
            );
            assert!(r.is_null());
            assert_eq!(
                create_at_address(
                    n,
                    0x1000,
                    std::ptr::null(),
                    0,
                    std::ptr::null(),
                    iid,
                    &mut r
                ),
                E_INVALIDARG
            );
            assert_eq!(
                create_at_address(
                    n,
                    0x1000,
                    &desc,
                    0,
                    std::ptr::null(),
                    std::ptr::null(),
                    &mut r
                ),
                E_INVALIDARG
            );
            let bad = guid(1, 2, 3, [0; 8]);
            assert_eq!(
                create_at_address(n, 0x1000, &desc, 0, std::ptr::null(), &bad, &mut r),
                E_NOINTERFACE
            );
            assert!(r.is_null());
            // NULL out only asks whether creation would work
            assert_eq!(
                create_at_address(
                    n,
                    0x1000,
                    &desc,
                    0,
                    std::ptr::null(),
                    iid,
                    std::ptr::null_mut()
                ),
                S_FALSE
            );
            assert_eq!(
                create_at_address(n, 0, &desc, 0, std::ptr::null(), iid, std::ptr::null_mut()),
                E_INVALIDARG
            );
        }
    }

    #[test]
    fn committed_resources() {
        unsafe {
            let n = std::ptr::null_mut();
            let heap = HeapProperties {
                kind: 1,
                cpu_page_property: 0,
                memory_pool: 0,
                creation_node_mask: 0,
                visible_node_mask: 0,
            };
            let desc = buffer(100);
            let iid = &RESOURCE_IIDS[0];
            let mut r = n;
            assert_eq!(
                create_committed_resource3(
                    n,
                    &heap,
                    0,
                    &desc,
                    5,
                    std::ptr::null(),
                    n,
                    0,
                    std::ptr::null(),
                    iid,
                    &mut r
                ),
                S_OK
            );
            let address = get_gpu_virtual_address(r);
            assert_eq!(address % 65536, 0);
            assert!(address >= 1 << 32);
            assert_eq!(*(address as *const u8), 0);
            assert_eq!(XObject::<ResourceData>::data(r).layout, 5);
            let mut r2 = n;
            assert_eq!(
                create_committed_resource(n, &heap, 0, &desc, 0, std::ptr::null(), iid, &mut r2),
                S_OK
            );
            assert_ne!(get_gpu_virtual_address(r2), address);
            assert_eq!(XObject::<ResourceData>::data(r2).layout, u32::MAX);
            assert_eq!(XObject::<ResourceData>::release(r), 0);
            assert_eq!(XObject::<ResourceData>::release(r2), 0);
            // errors: null heap or desc, unknown layout (zero width), null out
            let zero = buffer(0);
            let mut bad = std::ptr::dangling_mut::<c_void>();
            for (h, d) in [
                (std::ptr::null(), &desc as *const _),
                (&heap as *const _, std::ptr::null()),
                (&heap as *const _, &zero as *const _),
            ] {
                bad = std::ptr::dangling_mut::<c_void>();
                assert_eq!(
                    create_committed_resource(n, h, 0, d, 0, std::ptr::null(), iid, &mut bad),
                    E_INVALIDARG
                );
                assert!(bad.is_null());
            }
            let _ = bad;
            assert_eq!(
                create_committed_resource(
                    n,
                    &heap,
                    0,
                    &desc,
                    0,
                    std::ptr::null(),
                    iid,
                    std::ptr::null_mut()
                ),
                S_FALSE
            );
        }
    }

    #[test]
    fn allocation_info2_reports_each_placement() {
        unsafe {
            let n = std::ptr::null_mut();
            let rt = ResourceDesc {
                dimension: 3,
                width: 64,
                height: 64,
                depth_or_array_size: 1,
                mip_levels: 1,
                format: 28,
                sample_count: 1,
                flags: 0x1,
                ..Default::default()
            };
            let msaa = ResourceDesc {
                sample_count: 4,
                ..rt
            };
            // two descriptions of 0x48 bytes
            let mut raw = [0u8; 2 * RESOURCE_DESC1_SIZE];
            for (i, d) in [rt, msaa].iter().enumerate() {
                let bytes = std::slice::from_raw_parts(
                    (d as *const ResourceDesc).cast::<u8>(),
                    size_of::<ResourceDesc>(),
                );
                raw[i * RESOURCE_DESC1_SIZE..][..bytes.len()].copy_from_slice(bytes);
            }
            let mut infos = [AllocationInfo1 {
                offset: 0,
                alignment: 0,
                size: 0,
            }; 2];
            let mut total = AllocationInfo {
                size: 0,
                alignment: 0,
            };
            get_resource_allocation_info2(&mut total, n, 1, 2, raw.as_ptr(), infos.as_mut_ptr());
            let first = Layout::new(&rt).unwrap();
            assert_eq!(infos[0].offset, 0);
            assert_eq!((infos[0].size, infos[0].alignment), (first.size, 65536));
            assert_eq!(infos[1].alignment, 4 << 20);
            assert_eq!(infos[1].offset, 4 << 20);
            assert_eq!(total.alignment, 4 << 20);
            assert_eq!(total.size, infos[1].offset + infos[1].size);
        }
    }

    #[test]
    fn snapshot_restore_snapshot_and_live_set() {
        use crate::capture::{live_resources, Region};
        unsafe {
            let n = std::ptr::null_mut();
            let desc = buffer(0x1000);
            let mut r = n;
            assert_eq!(
                create_at_address(
                    n,
                    0x10b0_1000,
                    &desc,
                    7,
                    std::ptr::null(),
                    &RESOURCE_IIDS[0],
                    &mut r
                ),
                S_OK
            );
            assert!(live_resources().contains(&(r as usize)));
            let a = snapshot_resource(r as usize).unwrap();
            assert_eq!(
                (a.address, a.desc, a.layout, a.obj),
                (0x10b0_1000, desc, 7, r as usize)
            );
            let region = Region::new(8192);
            let at = region.object(0);
            let restored = restore_resource(&ResourceCapture {
                obj: at,
                ..a.clone()
            });
            assert_eq!(restored as usize, at);
            assert_eq!(info_of(restored), Some((desc, 0x10b0_1000)));
            assert_eq!(info_of_checked(restored), Some((desc, 0x10b0_1000)));
            assert_eq!(get_gpu_virtual_address(restored), 0x10b0_1000);
            assert_eq!(
                snapshot_resource(at).unwrap(),
                ResourceCapture { obj: at, ..a }
            );
            assert!(live_resources().contains(&at));
            // garbage and misplacement are refused
            assert_eq!(desc_of(region.object(1) as *mut c_void), None);
            assert!(snapshot_resource(region.object(1)).is_none());
            assert!(snapshot_resource(0).is_none());
            assert!(restore_resource(&ResourceCapture {
                obj: at + 1,
                ..snapshot_resource(at).unwrap()
            })
            .is_null());
            // a stray release never frees it
            assert!(XObject::<ResourceData>::release(restored) > 0);
            // the live set follows release
            assert_eq!(XObject::<ResourceData>::release(r), 0);
            assert!(!live_resources().contains(&(r as usize)));
            assert!(snapshot_resource(r as usize).is_none());
        }
    }
}
