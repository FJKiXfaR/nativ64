//! `api-ms-win-core-com` (forwarded to `combase`): the COM runtime entry points.
//!
//! There is no class registry: `CoCreateInstance` knows `MMDeviceEnumerator` (`mmdevapi.rs`) and
//! reports any other class as unregistered.

use crate::com::{
    ComObject, Guid, IUnknownVtbl, E_FAIL, E_INVALIDARG, E_NOINTERFACE, E_NOTIMPL, E_POINTER,
    HRESULT, S_FALSE, S_OK,
};
use std::cell::Cell;
use std::ffi::c_void;
use std::sync::Mutex;

pub const REGDB_E_CLASSNOTREG: HRESULT = 0x8004_0154u32 as i32;

pub const CO_E_NOTINITIALIZED: HRESULT = 0x8004_01F0u32 as i32;
pub const RPC_E_CHANGED_MODE: HRESULT = 0x8001_0106u32 as i32;

/// The apartment kinds COM and WinRT share (`APTTYPE_STA` = 0, `APTTYPE_MTA` = 1).
pub const APARTMENT_STA: u32 = 0;
pub const APARTMENT_MTA: u32 = 1;

thread_local! {
    /// Nesting count of `CoInitializeEx` / `RoInitialize` on this thread.
    static INIT_COUNT: Cell<u32> = const { Cell::new(0) };
    /// The kind of apartment this thread was initialized into, while it is initialized.
    static APARTMENT: Cell<Option<u32>> = const { Cell::new(None) };
    /// The OLE context token of this thread's apartment (opaque, stable while initialized).
    static CONTEXT_TOKEN: Cell<usize> = const { Cell::new(0) };
}

/// The apartment kind of this thread, if it is initialized (COM or WinRT).
pub fn current_apartment() -> Option<u32> {
    APARTMENT.with(|c| c.get())
}

/// One `CoInitializeEx` / `RoInitialize` on this thread: `S_OK` when this initializes it, `S_FALSE`
/// when the thread already is in the same apartment, `RPC_E_CHANGED_MODE` for the other apartment.
pub fn init_apartment(kind: u32) -> HRESULT {
    match APARTMENT.with(|c| c.get()) {
        None => {
            APARTMENT.with(|c| c.set(Some(kind)));
            INIT_COUNT.with(|c| c.set(1));
            S_OK
        }
        Some(already) if already == kind => {
            INIT_COUNT.with(|c| c.set(c.get() + 1));
            S_FALSE
        }
        Some(_) => RPC_E_CHANGED_MODE,
    }
}

/// One `CoUninitialize` / `RoUninitialize`; the last one leaves the apartment.
pub fn uninit_apartment() {
    INIT_COUNT.with(|c| {
        let n = c.get();
        if n == 0 {
            return;
        }
        c.set(n - 1);
        if n == 1 {
            APARTMENT.with(|a| a.set(None));
            CONTEXT_TOKEN.with(|t| t.set(0));
        }
    });
}

/// The OLE context token of this thread: a stable, non-zero opaque value while initialized.
pub fn context_token() -> Option<usize> {
    current_apartment()?;
    let token = CONTEXT_TOKEN.with(|t| {
        if t.get() == 0 {
            t.set(next_token());
        }
        t.get()
    });
    Some(token)
}

/// A unique non-zero token value (a host address would do too: callers only compare it).
fn next_token() -> usize {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0x1000);
    NEXT.fetch_add(0x10, std::sync::atomic::Ordering::Relaxed)
}

/// `CoAddRefServerProcess` / `CoReleaseServerProcess` count, as on Windows.
static SERVER_PROCESS_REFS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// CLSIDs already reported, so each missing class is logged once.
static REPORTED: Mutex<Vec<Guid>> = Mutex::new(Vec::new());

fn fmt_guid(g: &Guid) -> String {
    format!(
        "{{{:08X}-{:04X}-{:04X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}}}",
        g.data1,
        g.data2,
        g.data3,
        g.data4[0],
        g.data4[1],
        g.data4[2],
        g.data4[3],
        g.data4[4],
        g.data4[5],
        g.data4[6],
        g.data4[7]
    )
}

fn random_guid() -> Guid {
    let mut b = [0u8; 16];
    let mut done = 0;
    while done < 16 {
        let n = unsafe { libc::getrandom(b[done..].as_mut_ptr().cast(), 16 - done, 0) };
        if n <= 0 {
            break;
        }
        done += n as usize;
    }
    if done < 16 {
        // Fallback: mix the clock and a stack address; unique enough for a GUID.
        let t = crate::api_ms_win_core_profile::monotonic_ns();
        let a = &b as *const _ as u64;
        b[..8].copy_from_slice(&t.to_le_bytes());
        b[8..].copy_from_slice(&a.to_le_bytes());
    }
    b[6] = (b[6] & 0x0F) | 0x40; // version 4
    b[8] = (b[8] & 0x3F) | 0x80; // RFC 4122 variant
    Guid {
        data1: u32::from_be_bytes([b[0], b[1], b[2], b[3]]),
        data2: u16::from_be_bytes([b[4], b[5]]),
        data3: u16::from_be_bytes([b[6], b[7]]),
        data4: [b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]],
    }
}

// ---------------------------------------------------------------- interface streams and IMarshal

pub const IID_IMARSHAL: Guid = Guid::new(0x0000_0003, 0, 0, [0xC0, 0, 0, 0, 0, 0, 0, 0x46]);
pub const IID_ISTREAM: Guid = Guid::new(0x0000_000C, 0, 0, [0xC0, 0, 0, 0, 0, 0, 0, 0x46]);
/// `CLSID_InProcFreeMarshaler`: what a free-threaded marshaler names for unmarshaling in-process.
pub const CLSID_INPROC_FREE_MARSHALER: Guid =
    Guid::new(0x0000_033C, 0, 0, [0xC0, 0, 0, 0, 0, 0, 0, 0x46]);
/// `MSHCTX_INPROC`.
const MSHCTX_INPROC: u32 = 1;

/// Puts the object's own room for a marshaled byte stream: an in-memory `IStream`.
#[repr(C)]
pub struct Stream {
    bytes: Mutex<Vec<u8>>,
    position: Mutex<usize>,
}

type StreamObj = ComObject<StreamVtbl, Stream>;

#[repr(C)]
struct StreamVtbl {
    unknown: IUnknownVtbl<StreamVtbl, Stream>,
    seek: unsafe extern "win64" fn(*mut StreamObj, i64, u32, *mut u64) -> HRESULT,
    read: unsafe extern "win64" fn(*mut StreamObj, *mut c_void, u32, *mut u32) -> HRESULT,
    write: unsafe extern "win64" fn(*mut StreamObj, *const c_void, u32, *mut u32) -> HRESULT,
    copy_to:
        unsafe extern "win64" fn(*mut StreamObj, *mut c_void, u64, *mut u64, *mut u64) -> HRESULT,
    commit: unsafe extern "win64" fn(*mut StreamObj, u32) -> HRESULT,
    revert: unsafe extern "win64" fn(*mut StreamObj) -> HRESULT,
    lock_region: unsafe extern "win64" fn(*mut StreamObj, u64, u64, u32) -> HRESULT,
    unlock_region: unsafe extern "win64" fn(*mut StreamObj, u64, u64, u32) -> HRESULT,
    stat: unsafe extern "win64" fn(*mut StreamObj, *mut u8, u32) -> HRESULT,
    clone: unsafe extern "win64" fn(*mut StreamObj, *mut *mut c_void) -> HRESULT,
}

unsafe extern "win64" fn stream_seek(
    this: *mut StreamObj,
    move_by: i64,
    origin: u32,
    new_position: *mut u64,
) -> HRESULT {
    // SAFETY: `this` is a live stream object.
    let obj = unsafe { &*this };
    let len = obj
        .data
        .bytes
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .len() as i64;
    let mut position = obj.data.position.lock().unwrap_or_else(|e| e.into_inner());
    let base = match origin {
        0 => 0,
        1 => *position as i64,
        2 => len,
        _ => return E_INVALIDARG,
    };
    let Some(target) = base.checked_add(move_by) else {
        return E_INVALIDARG;
    };
    if target < 0 {
        return E_INVALIDARG;
    }
    *position = target as usize;
    if !new_position.is_null() {
        unsafe { *new_position = target as u64 };
    }
    S_OK
}

unsafe extern "win64" fn stream_read(
    this: *mut StreamObj,
    buffer: *mut c_void,
    count: u32,
    read: *mut u32,
) -> HRESULT {
    // SAFETY: `this` is a live stream object.
    let obj = unsafe { &*this };
    let bytes = obj.data.bytes.lock().unwrap_or_else(|e| e.into_inner());
    let mut position = obj.data.position.lock().unwrap_or_else(|e| e.into_inner());
    let available = bytes.len().saturating_sub(*position);
    let n = (count as usize).min(available);
    if n > 0 && !buffer.is_null() {
        // SAFETY: the caller passes `count` writable bytes.
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr().add(*position), buffer.cast::<u8>(), n)
        };
    }
    *position += n;
    if !read.is_null() {
        unsafe { *read = n as u32 };
    }
    S_OK
}

unsafe extern "win64" fn stream_write(
    this: *mut StreamObj,
    buffer: *const c_void,
    count: u32,
    written: *mut u32,
) -> HRESULT {
    if buffer.is_null() && count != 0 {
        return E_POINTER;
    }
    // SAFETY: `this` is a live stream object.
    let obj = unsafe { &*this };
    let mut bytes = obj.data.bytes.lock().unwrap_or_else(|e| e.into_inner());
    let mut position = obj.data.position.lock().unwrap_or_else(|e| e.into_inner());
    let end = *position + count as usize;
    if end > bytes.len() {
        bytes.resize(end, 0);
    }
    if count > 0 {
        // SAFETY: the caller passes `count` readable bytes.
        unsafe {
            std::ptr::copy_nonoverlapping(
                buffer.cast::<u8>(),
                bytes.as_mut_ptr().add(*position),
                count as usize,
            )
        };
    }
    *position = end;
    if !written.is_null() {
        unsafe { *written = count };
    }
    S_OK
}

unsafe extern "win64" fn stream_copy_to(
    _this: *mut StreamObj,
    _dest: *mut c_void,
    _count: u64,
    _read: *mut u64,
    _written: *mut u64,
) -> HRESULT {
    E_NOTIMPL
}

unsafe extern "win64" fn stream_commit(_this: *mut StreamObj, _flags: u32) -> HRESULT {
    S_OK
}

unsafe extern "win64" fn stream_revert(_this: *mut StreamObj) -> HRESULT {
    E_NOTIMPL
}

unsafe extern "win64" fn stream_lock(_this: *mut StreamObj, _a: u64, _b: u64, _c: u32) -> HRESULT {
    E_NOTIMPL
}

unsafe extern "win64" fn stream_unlock(
    _this: *mut StreamObj,
    _a: u64,
    _b: u64,
    _c: u32,
) -> HRESULT {
    E_NOTIMPL
}

unsafe extern "win64" fn stream_stat(
    _this: *mut StreamObj,
    _stat: *mut u8,
    _flags: u32,
) -> HRESULT {
    E_NOTIMPL
}

unsafe extern "win64" fn stream_clone(_this: *mut StreamObj, out: *mut *mut c_void) -> HRESULT {
    if !out.is_null() {
        unsafe { *out = std::ptr::null_mut() };
    }
    E_NOTIMPL
}

static STREAM_VTBL: StreamVtbl = StreamVtbl {
    unknown: IUnknownVtbl::new(),
    seek: stream_seek,
    read: stream_read,
    write: stream_write,
    copy_to: stream_copy_to,
    commit: stream_commit,
    revert: stream_revert,
    lock_region: stream_lock,
    unlock_region: stream_unlock,
    stat: stream_stat,
    clone: stream_clone,
};

static STREAM_IIDS: &[Guid] = &[IID_ISTREAM];

fn create_stream() -> *mut c_void {
    ComObject::create(
        &STREAM_VTBL,
        STREAM_IIDS,
        Stream {
            bytes: Mutex::new(Vec::new()),
            position: Mutex::new(0),
        },
    )
    .cast()
}

/// The free-threaded marshaler `CoCreateFreeThreadedMarshaler` hands out: an `IMarshal` that
/// marshals any interface of its outer object as the pointer itself (the process is one address
/// space, which is exactly the shortcut an agile object may take in-process).
#[repr(C)]
pub struct FreeThreadedMarshaler {
    outer: usize,
}

type FtmObj = ComObject<FtmVtbl, FreeThreadedMarshaler>;

#[repr(C)]
struct FtmVtbl {
    unknown: IUnknownVtbl<FtmVtbl, FreeThreadedMarshaler>,
    get_unmarshal_class: unsafe extern "win64" fn(
        *mut FtmObj,
        *const Guid,
        *mut c_void,
        u32,
        *mut c_void,
        u32,
        *mut Guid,
    ) -> HRESULT,
    get_marshal_size_max: unsafe extern "win64" fn(
        *mut FtmObj,
        *const Guid,
        *mut c_void,
        u32,
        *mut c_void,
        u32,
        *mut u32,
    ) -> HRESULT,
    marshal_interface: unsafe extern "win64" fn(
        *mut FtmObj,
        *mut c_void,
        *const Guid,
        *mut c_void,
        u32,
        *mut c_void,
        u32,
    ) -> HRESULT,
    unmarshal_interface: unsafe extern "win64" fn(
        *mut FtmObj,
        *mut c_void,
        *const Guid,
        *mut *mut c_void,
    ) -> HRESULT,
    release_marshal_data: unsafe extern "win64" fn(*mut FtmObj, *mut c_void) -> HRESULT,
    disconnect_object: unsafe extern "win64" fn(*mut FtmObj, u32) -> HRESULT,
}

/// The vtable slots both sides use (IUnknown first): QI 0, AddRef 1, Release 2, then IMarshal.
unsafe fn vtable_slot(p: usize, slot: usize) -> usize {
    // SAFETY: `p` is a live COM object.
    let vtbl = unsafe { *(p as *const *const usize) };
    unsafe { *vtbl.add(slot) }
}

/// QIs `p` for `iid`; the returned reference (if any) is the caller's.
unsafe fn qi(p: usize, iid: &Guid) -> Option<usize> {
    let f: unsafe extern "win64" fn(usize, *const Guid, *mut usize) -> HRESULT =
        unsafe { std::mem::transmute(vtable_slot(p, 0)) };
    let mut out = 0usize;
    (unsafe { f(p, iid, &mut out) } == S_OK && out != 0).then_some(out)
}

unsafe fn release_object(p: usize) {
    let f: unsafe extern "win64" fn(usize) -> u32 =
        unsafe { std::mem::transmute(vtable_slot(p, 2)) };
    unsafe { f(p) };
}

/// Writes an interface pointer into a stream (the only marshaled form this host uses).
unsafe fn stream_write_pointer(stream: usize, pointer: usize) -> bool {
    let f: unsafe extern "win64" fn(usize, *const c_void, u32, *mut u32) -> HRESULT =
        unsafe { std::mem::transmute(vtable_slot(stream, 5)) };
    let mut written = 0u32;
    // SAFETY: the pointer is a valid 8-byte value.
    let hr = unsafe {
        f(
            stream,
            (&pointer as *const usize).cast(),
            size_of::<usize>() as u32,
            &mut written,
        )
    };
    hr == S_OK && written as usize == size_of::<usize>()
}

/// Reads an interface pointer from a stream.
unsafe fn stream_read_pointer(stream: usize) -> Option<usize> {
    let f: unsafe extern "win64" fn(usize, *mut c_void, u32, *mut u32) -> HRESULT =
        unsafe { std::mem::transmute(vtable_slot(stream, 4)) };
    let mut pointer = 0usize;
    let mut read = 0u32;
    // SAFETY: a writable 8-byte slot.
    let hr = unsafe {
        f(
            stream,
            (&mut pointer as *mut usize).cast(),
            size_of::<usize>() as u32,
            &mut read,
        )
    };
    (hr == S_OK && read as usize == size_of::<usize>() && pointer != 0).then_some(pointer)
}

unsafe extern "win64" fn ftm_get_unmarshal_class(
    _this: *mut FtmObj,
    _iid: *const Guid,
    _interface: *mut c_void,
    _dest_context: u32,
    _dest_context_data: *mut c_void,
    _flags: u32,
    class: *mut Guid,
) -> HRESULT {
    if class.is_null() {
        return E_POINTER;
    }
    unsafe { *class = CLSID_INPROC_FREE_MARSHALER };
    S_OK
}

unsafe extern "win64" fn ftm_get_marshal_size_max(
    _this: *mut FtmObj,
    _iid: *const Guid,
    _interface: *mut c_void,
    _dest_context: u32,
    _dest_context_data: *mut c_void,
    _flags: u32,
    size: *mut u32,
) -> HRESULT {
    if size.is_null() {
        return E_POINTER;
    }
    unsafe { *size = size_of::<usize>() as u32 };
    S_OK
}

unsafe extern "win64" fn ftm_marshal_interface(
    _this: *mut FtmObj,
    stream: *mut c_void,
    _iid: *const Guid,
    interface: *mut c_void,
    _dest_context: u32,
    _dest_context_data: *mut c_void,
    _flags: u32,
) -> HRESULT {
    if stream.is_null() || interface.is_null() {
        return E_INVALIDARG;
    }
    let added = {
        let f: unsafe extern "win64" fn(usize) -> u32 =
            unsafe { std::mem::transmute(vtable_slot(interface as usize, 1)) };
        unsafe { f(interface as usize) }
    };
    let _ = added;
    if unsafe { stream_write_pointer(stream as usize, interface as usize) } {
        S_OK
    } else {
        unsafe { release_object(interface as usize) };
        E_FAIL
    }
}

unsafe extern "win64" fn ftm_unmarshal_interface(
    _this: *mut FtmObj,
    stream: *mut c_void,
    iid: *const Guid,
    out: *mut *mut c_void,
) -> HRESULT {
    if stream.is_null() || iid.is_null() || out.is_null() {
        return E_POINTER;
    }
    unsafe { *out = std::ptr::null_mut() };
    let seek: unsafe extern "win64" fn(usize, i64, u32, *mut u64) -> HRESULT =
        unsafe { std::mem::transmute(vtable_slot(stream as usize, 3)) };
    unsafe { seek(stream as usize, 0, 0, std::ptr::null_mut()) };
    let Some(interface) = (unsafe { stream_read_pointer(stream as usize) }) else {
        return E_FAIL;
    };
    match unsafe { qi(interface, &*iid) } {
        Some(qi) => {
            unsafe { *out = qi as *mut c_void };
            S_OK
        }
        None => E_NOINTERFACE,
    }
}

unsafe extern "win64" fn ftm_release_marshal_data(
    _this: *mut FtmObj,
    _stream: *mut c_void,
) -> HRESULT {
    S_OK
}

unsafe extern "win64" fn ftm_disconnect_object(_this: *mut FtmObj, _reserved: u32) -> HRESULT {
    S_OK
}

static FTM_VTBL: FtmVtbl = FtmVtbl {
    unknown: IUnknownVtbl::new(),
    get_unmarshal_class: ftm_get_unmarshal_class,
    get_marshal_size_max: ftm_get_marshal_size_max,
    marshal_interface: ftm_marshal_interface,
    unmarshal_interface: ftm_unmarshal_interface,
    release_marshal_data: ftm_release_marshal_data,
    disconnect_object: ftm_disconnect_object,
};

static FTM_IIDS: &[Guid] = &[IID_IMARSHAL];

win32! {
    module "api-ms-win-core-com" => "combase";
    Native fn CoInitializeEx(_reserved: *mut u8, flags: u32) -> HRESULT {
        // COINIT_APARTMENTTHREADED 0x2; COINIT_MULTITHREADED is 0. The other bits
        // (COINIT_DISABLE_OLE1 0x4, COINIT_SPEED_OVER_MEMORY 0x8) do not change the apartment.
        let kind = if flags & 0x2 != 0 { APARTMENT_STA } else { APARTMENT_MTA };
        init_apartment(kind)
    }
    // The legacy entry point: single-threaded apartment, same counting.
    Native fn CoInitialize(_reserved: *mut u8) -> HRESULT {
        CoInitializeEx(std::ptr::null_mut(), 2)
    }
    // APTTYPE_STA (0) / APTTYPE_MTA (1) with APTTYPEQUALIFIER_NONE (0) once initialized;
    // CO_E_NOTINITIALIZED before. (APTTYPE is an int, so the out parameters are *mut i32.)
    Native fn CoGetApartmentType(apartment_type: *mut i32, qualifier: *mut i32) -> HRESULT {
        if apartment_type.is_null() || qualifier.is_null() {
            return E_INVALIDARG;
        }
        let Some(kind) = current_apartment() else {
            return CO_E_NOTINITIALIZED;
        };
        // APTTYPE_STA 0 / APTTYPE_MTA 1; APTTYPEQUALIFIER_NONE 0 for an explicit initialization.
        *apartment_type = kind as i32;
        *qualifier = 0;
        S_OK
    }
    // Proxy security is not modelled; objects are in-process.
    Native fn CoSetProxyBlanket(_proxy: *mut u8, _a: u32, _b: u32, _c: *const u16, _d: u32, _e: u32, _f: *const u8, _g: u32) -> HRESULT {
        S_OK
    }
    Native fn CoUninitialize() {
        uninit_apartment();
    }
    Native fn CoGetContextToken(out: *mut usize) -> HRESULT {
        if out.is_null() {
            return E_INVALIDARG;
        }
        match context_token() {
            Some(token) => {
                *out = token;
                S_OK
            }
            None => CO_E_NOTINITIALIZED,
        }
    }
    Native fn CoAddRefServerProcess() -> u32 {
        SERVER_PROCESS_REFS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1
    }
    Native fn CoReleaseServerProcess() -> u32 {
        use std::sync::atomic::Ordering;
        let mut n = SERVER_PROCESS_REFS.load(Ordering::Relaxed);
        loop {
            if n == 0 {
                return 0;
            }
            match SERVER_PROCESS_REFS.compare_exchange(n, n - 1, Ordering::Relaxed, Ordering::Relaxed) {
                Ok(_) => return n - 1,
                Err(current) => n = current,
            }
        }
    }
    Native fn CoCreateGuid(out: *mut Guid) -> HRESULT {
        if out.is_null() {
            return E_INVALIDARG;
        }
        *out = random_guid();
        S_OK
    }
    Native fn CoCreateInstance(
        clsid: *const Guid,
        outer: *mut u8,
        _context: u32,
        iid: *const Guid,
        out: *mut *mut u8
    ) -> HRESULT {
        if out.is_null() {
            return E_INVALIDARG;
        }
        *out = std::ptr::null_mut();
        if !clsid.is_null() {
            let c = *clsid;
            if c == crate::mmdevapi::CLSID_MMDEVICE_ENUMERATOR {
                return crate::mmdevapi::create_enumerator(outer, iid, out.cast());
            }
            let mut seen = REPORTED.lock().unwrap_or_else(|e| e.into_inner());
            if !seen.contains(&c) {
                seen.push(c);
                eprintln!("nativ64: CoCreateInstance {}: no such class", fmt_guid(&c));
            }
        }
        REGDB_E_CLASSNOTREG
    }
    Native fn CoTaskMemAlloc(size: usize) -> *mut u8 {
        libc::malloc(size.max(1)).cast()
    }
    Native fn CoTaskMemFree(p: *mut u8) {
        libc::free(p.cast());
    }
    Native fn PropVariantClear(pv: *mut u8) -> HRESULT {
        if pv.is_null() {
            return E_INVALIDARG;
        }
        // Shortcut: the contents (strings, arrays, interfaces) are not released.
        std::ptr::write_bytes(pv, 0, 24);
        S_OK
    }
    Native fn CoCreateFreeThreadedMarshaler(outer: *mut c_void, out: *mut *mut c_void) -> HRESULT {
        if out.is_null() {
            return E_POINTER;
        }
        unsafe { *out = std::ptr::null_mut() };
        let marshaler = ComObject::create(
            &FTM_VTBL,
            FTM_IIDS,
            FreeThreadedMarshaler {
                outer: outer as usize,
            },
        );
        unsafe { *out = marshaler.cast() };
        S_OK
    }
    // Marshals an interface of this process into an in-memory stream: through the object's own
    // IMarshal when it has one (the free-threaded marshaler writes the pointer), else the pointer
    // itself (one address space, so this is the same value the unmarshal side reads back).
    Native fn CoMarshalInterThreadInterfaceInStream(riid: *const Guid, interface: *mut c_void, out: *mut *mut c_void) -> HRESULT {
        if out.is_null() || interface.is_null() || riid.is_null() {
            return E_POINTER;
        }
        unsafe { *out = std::ptr::null_mut() };
        let stream = create_stream();
        if let Some(marshaler) = unsafe { qi(interface as usize, &IID_IMARSHAL) } {
            // slots: 3 GetUnmarshalClass, 4 GetMarshalSizeMax, 5 MarshalInterface, 6 ...
            let marshal: unsafe extern "win64" fn(usize, *mut c_void, *const Guid, *mut c_void, u32, *mut c_void, u32) -> HRESULT =
                unsafe { std::mem::transmute(vtable_slot(marshaler, 5)) };
            let hr = unsafe {
                marshal(
                    marshaler,
                    stream,
                    riid,
                    interface,
                    MSHCTX_INPROC,
                    std::ptr::null_mut(),
                    0,
                )
            };
            unsafe { release_object(marshaler) };
            if hr < 0 {
                unsafe { release_object(stream as usize) };
                return hr;
            }
        } else if !unsafe { stream_write_pointer(stream as usize, interface as usize) } {
            unsafe { release_object(stream as usize) };
            return E_FAIL;
        }
        unsafe { *out = stream };
        S_OK
    }
    Native fn CoGetInterfaceAndReleaseStream(stream: *mut c_void, riid: *const Guid, out: *mut *mut c_void) -> HRESULT {
        if stream.is_null() || riid.is_null() || out.is_null() {
            return E_POINTER;
        }
        unsafe { *out = std::ptr::null_mut() };
        // the stream is read from its beginning, like CoUnmarshalInterface does
        let seek: unsafe extern "win64" fn(usize, i64, u32, *mut u64) -> HRESULT =
            unsafe { std::mem::transmute(vtable_slot(stream as usize, 3)) };
        unsafe { seek(stream as usize, 0, 0, std::ptr::null_mut()) };
        let result = match unsafe { stream_read_pointer(stream as usize) } {
            Some(interface) => match unsafe { qi(interface, &*riid) } {
                Some(qi) => {
                    unsafe { *out = qi as *mut c_void };
                    S_OK
                }
                None => E_NOINTERFACE,
            },
            None => E_FAIL,
        };
        unsafe { release_object(stream as usize) };
        result
    }
    // The host has no COM+ context object: an initialized thread gets E_NOINTERFACE (the caller
    // treats the context as absent), an uninitialized one CO_E_NOTINITIALIZED.
    Native fn CoGetObjectContext(riid: *const Guid, out: *mut *mut c_void) -> HRESULT {
        if riid.is_null() || out.is_null() {
            return E_POINTER;
        }
        unsafe { *out = std::ptr::null_mut() };
        if current_apartment().is_none() {
            return CO_E_NOTINITIALIZED;
        }
        E_NOINTERFACE
    }
    Native fn StringFromGUID2(guid: *const Guid, buf: *mut u16, max: i32) -> i32 {
        if guid.is_null() || buf.is_null() || max < 39 {
            return 0;
        }
        for (i, c) in fmt_guid(&*guid).bytes().enumerate() {
            *buf.add(i) = c as u16;
        }
        *buf.add(38) = 0;
        39
    }
}

/// The same functions under their `ole32` name, which forwards to `combase`.
macro_rules! ole32_aliases {
    ($($n:ident),*) => {
        pub static OLE32: &[crate::Export] = &[
            $(crate::Export { module: "ole32", name: stringify!($n), addr: $n as *const (),
                status: crate::Status::Native }),*
        ];
    };
}
ole32_aliases!(
    CoInitialize,
    CoInitializeEx,
    CoUninitialize,
    CoCreateGuid,
    CoCreateInstance,
    CoTaskMemAlloc,
    CoTaskMemFree,
    PropVariantClear,
    StringFromGUID2,
    CoGetApartmentType,
    CoSetProxyBlanket,
    CoCreateFreeThreadedMarshaler
);

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr::{null, null_mut};

    #[test]
    fn init_counts_per_thread() {
        unsafe {
            // COINIT_APARTMENTTHREADED then the same mode nests; the other mode is a mode change.
            assert_eq!(CoInitializeEx(null_mut(), 2), S_OK);
            assert_eq!(CoInitializeEx(null_mut(), 2), S_FALSE);
            assert_eq!(CoInitializeEx(null_mut(), 0), RPC_E_CHANGED_MODE);
            CoUninitialize();
            CoUninitialize(); // leaves the apartment
            assert_eq!(CoInitializeEx(null_mut(), 0), S_OK);
            CoUninitialize();
            CoUninitialize(); // extra call: no underflow
            assert_eq!(CoInitializeEx(null_mut(), 0), S_OK);
            CoUninitialize();
            std::thread::spawn(|| assert_eq!(CoInitializeEx(null_mut(), 0), S_OK))
                .join()
                .unwrap();
        }
    }

    #[test]
    fn the_apartment_type_and_context_token() {
        unsafe {
            let (mut kind, mut qualifier) = (99i32, 99i32);
            assert_eq!(
                CoGetApartmentType(&mut kind, &mut qualifier),
                CO_E_NOTINITIALIZED
            );
            assert_eq!(CoGetApartmentType(null_mut(), &mut qualifier), E_INVALIDARG);
            let mut token = 0usize;
            assert_eq!(CoGetContextToken(&mut token), CO_E_NOTINITIALIZED);
            assert_eq!(CoInitializeEx(null_mut(), 0), S_OK); // MTA
            assert_eq!(CoGetApartmentType(&mut kind, &mut qualifier), S_OK);
            assert_eq!((kind, qualifier), (APARTMENT_MTA as i32, 0));
            assert_eq!(CoGetContextToken(&mut token), S_OK);
            assert_ne!(token, 0);
            let mut again = 0usize;
            assert_eq!(CoGetContextToken(&mut again), S_OK);
            assert_eq!(again, token, "the token is stable on a thread");
            CoUninitialize();
            assert_eq!(
                CoGetApartmentType(&mut kind, &mut qualifier),
                CO_E_NOTINITIALIZED
            );
            CoUninitialize();
            assert_eq!(CoAddRefServerProcess(), 1);
            assert_eq!(CoAddRefServerProcess(), 2);
            assert_eq!(CoReleaseServerProcess(), 1);
            assert_eq!(CoReleaseServerProcess(), 0);
            assert_eq!(CoReleaseServerProcess(), 0, "the count does not wrap");
        }
    }

    #[test]
    fn guid_is_v4_and_unique() {
        unsafe {
            let (mut a, mut b) = (Guid::new(0, 0, 0, [0; 8]), Guid::new(0, 0, 0, [0; 8]));
            assert_eq!(CoCreateGuid(&mut a), S_OK);
            assert_eq!(CoCreateGuid(&mut b), S_OK);
            assert_ne!(a, b);
            assert_eq!(a.data3 >> 12, 4);
            assert_eq!(a.data4[0] >> 6, 2);
            assert_eq!(CoCreateGuid(null_mut()), E_INVALIDARG);
        }
    }

    #[test]
    fn create_instance_fails_cleanly() {
        unsafe {
            let clsid = Guid::new(0x1234_5678, 0x9ABC, 0xDEF0, [1, 2, 3, 4, 5, 6, 7, 8]);
            let mut out = std::ptr::dangling_mut::<u8>();
            assert_eq!(
                CoCreateInstance(&clsid, null_mut(), 1, null(), &mut out),
                REGDB_E_CLASSNOTREG
            );
            assert!(out.is_null());
            assert_eq!(
                CoCreateInstance(&clsid, null_mut(), 1, null(), null_mut()),
                E_INVALIDARG
            );
        }
    }

    #[test]
    fn task_mem_and_propvariant() {
        unsafe {
            CoTaskMemFree(null_mut());
            let p = CoTaskMemAlloc(0);
            assert!(!p.is_null());
            CoTaskMemFree(p);
            let mut pv = [0xAAu8; 24];
            assert_eq!(PropVariantClear(pv.as_mut_ptr()), S_OK);
            assert_eq!(pv, [0u8; 24]);
            assert_eq!(PropVariantClear(null_mut()), E_INVALIDARG);
        }
    }

    #[test]
    fn string_from_guid() {
        unsafe {
            let g = Guid::new(0x1234_ABCD, 0x00EF, 0x0123, [0xC0, 1, 2, 3, 4, 5, 6, 0x4F]);
            let mut buf = [0xFFFFu16; 40];
            assert_eq!(StringFromGUID2(&g, buf.as_mut_ptr(), 40), 39);
            let s = String::from_utf16(&buf[..38]).unwrap();
            assert_eq!(s, "{1234ABCD-00EF-0123-C001-02030405064F}");
            assert_eq!(buf[38], 0);
            assert_eq!(buf[39], 0xFFFF);
            assert_eq!(StringFromGUID2(&g, buf.as_mut_ptr(), 38), 0);
            assert_eq!(StringFromGUID2(null(), buf.as_mut_ptr(), 40), 0);
        }
    }
    // ---------------------------------------------------------------- marshaling tests

    /// A minimal COM object with one method, so QI identity can be checked.
    #[repr(C)]
    struct TestVtbl {
        unknown: IUnknownVtbl<TestVtbl, u32>,
        ping: unsafe extern "win64" fn(*mut ComObject<TestVtbl, u32>) -> u32,
    }

    unsafe extern "win64" fn test_ping(this: *mut ComObject<TestVtbl, u32>) -> u32 {
        unsafe { (*this).data }
    }

    static TEST_VTBL: TestVtbl = TestVtbl {
        unknown: IUnknownVtbl::new(),
        ping: test_ping,
    };
    static TEST_IIDS: &[Guid] = &[Guid::new(
        0x1234_5678,
        0x9ABC,
        0xDEF0,
        [1, 2, 3, 4, 5, 6, 7, 8],
    )];

    fn test_object() -> usize {
        ComObject::create(&TEST_VTBL, TEST_IIDS, 42).cast::<c_void>() as usize
    }

    #[test]
    fn interfaces_marshal_through_an_in_memory_stream() {
        let iid = TEST_IIDS[0];
        let object = test_object();
        unsafe {
            // without a marshaler the pointer itself is the stream's content
            let mut stream = std::ptr::null_mut();
            assert_eq!(
                CoMarshalInterThreadInterfaceInStream(&iid, object as *mut c_void, &mut stream),
                S_OK
            );
            assert!(!stream.is_null());
            let mut out = std::ptr::null_mut();
            assert_eq!(CoGetInterfaceAndReleaseStream(stream, &iid, &mut out), S_OK);
            assert_eq!(out as usize, object, "the same interface comes back");
            let call: unsafe extern "win64" fn(usize) -> u32 =
                std::mem::transmute(vtable_slot(out as usize, 3));
            assert_eq!(call(out as usize), 42);
            release_object(out as usize);
            // an interface the object does not answer is refused (and the stream released)
            let mut stream = std::ptr::null_mut();
            assert_eq!(
                CoMarshalInterThreadInterfaceInStream(&iid, object as *mut c_void, &mut stream),
                S_OK
            );
            let other = Guid::new(0xDEAD_BEEF, 0, 0, [0; 8]);
            assert_eq!(
                CoGetInterfaceAndReleaseStream(stream, &other, &mut out),
                E_NOINTERFACE
            );
            assert_eq!(out, std::ptr::null_mut());
            // null arguments
            assert_eq!(
                CoMarshalInterThreadInterfaceInStream(&iid, std::ptr::null_mut(), &mut stream),
                E_POINTER
            );
            assert_eq!(
                CoMarshalInterThreadInterfaceInStream(
                    &iid,
                    object as *mut c_void,
                    std::ptr::null_mut()
                ),
                E_POINTER
            );
            assert_eq!(
                CoGetInterfaceAndReleaseStream(std::ptr::null_mut(), &iid, &mut out),
                E_POINTER
            );
            release_object(object);
        }
    }

    #[test]
    fn a_free_threaded_marshaler_marshals_itself() {
        unsafe {
            let mut ftm = std::ptr::null_mut();
            assert_eq!(
                CoCreateFreeThreadedMarshaler(std::ptr::null_mut(), &mut ftm),
                S_OK
            );
            assert!(!ftm.is_null());
            // it answers IMarshal, names its unmarshal class and its size
            let marshaler = qi(ftm as usize, &IID_IMARSHAL).expect("IMarshal");
            release_object(marshaler);
            let mut class = Guid::new(0, 0, 0, [0; 8]);
            let get_class: unsafe extern "win64" fn(
                usize,
                *const Guid,
                *mut c_void,
                u32,
                *mut c_void,
                u32,
                *mut Guid,
            ) -> HRESULT = std::mem::transmute(vtable_slot(ftm as usize, 3));
            assert_eq!(
                get_class(
                    ftm as usize,
                    std::ptr::null(),
                    std::ptr::null_mut(),
                    1,
                    std::ptr::null_mut(),
                    0,
                    &mut class
                ),
                S_OK
            );
            assert_eq!(class, CLSID_INPROC_FREE_MARSHALER);
            let mut size = 0u32;
            let get_size: unsafe extern "win64" fn(
                usize,
                *const Guid,
                *mut c_void,
                u32,
                *mut c_void,
                u32,
                *mut u32,
            ) -> HRESULT = std::mem::transmute(vtable_slot(ftm as usize, 4));
            assert_eq!(
                get_size(
                    ftm as usize,
                    std::ptr::null(),
                    std::ptr::null_mut(),
                    1,
                    std::ptr::null_mut(),
                    0,
                    &mut size
                ),
                S_OK
            );
            assert_eq!(size, size_of::<usize>() as u32);
            // marshaling the marshaler goes through its own IMarshal (pointer form)
            let mut stream = std::ptr::null_mut();
            assert_eq!(
                CoMarshalInterThreadInterfaceInStream(&IID_IMARSHAL, ftm.cast(), &mut stream),
                S_OK
            );
            let mut out = std::ptr::null_mut();
            assert_eq!(
                CoGetInterfaceAndReleaseStream(stream, &IID_IMARSHAL, &mut out),
                S_OK
            );
            assert_eq!(out, ftm.cast());
            release_object(out as usize);
            release_object(ftm as usize);
            assert_eq!(
                CoCreateFreeThreadedMarshaler(std::ptr::null_mut(), std::ptr::null_mut()),
                E_POINTER
            );
        }
    }

    #[test]
    fn an_absent_object_context_is_reported() {
        unsafe {
            let iid = Guid::new(0x0000_01DA, 0, 0, [0xC0, 0, 0, 0, 0, 0, 0, 0x46]);
            let mut out = std::ptr::null_mut();
            assert_eq!(CoGetObjectContext(&iid, &mut out), CO_E_NOTINITIALIZED);
            assert_eq!(CoInitializeEx(std::ptr::null_mut(), 0), S_OK);
            assert_eq!(CoGetObjectContext(&iid, &mut out), E_NOINTERFACE);
            assert_eq!(out, std::ptr::null_mut());
            CoUninitialize();
            assert_eq!(CoGetObjectContext(std::ptr::null(), &mut out), E_POINTER);
            assert_eq!(CoGetObjectContext(&iid, std::ptr::null_mut()), E_POINTER);
        }
    }
    #[test]
    fn the_internal_stream_round_trips_a_pointer() {
        let stream = create_stream();
        unsafe {
            assert!(stream_write_pointer(stream as usize, 0x1234_5678));
            let seek: unsafe extern "win64" fn(usize, i64, u32, *mut u64) -> HRESULT =
                std::mem::transmute(vtable_slot(stream as usize, 3));
            let mut pos = 1u64;
            assert_eq!(seek(stream as usize, 0, 0, &mut pos), S_OK);
            assert_eq!(pos, 0);
            assert_eq!(stream_read_pointer(stream as usize), Some(0x1234_5678));
            // a second read is at the end of the stream: rewind and repeat
            assert_eq!(seek(stream as usize, 0, 0, &mut pos), S_OK);
            assert_eq!(stream_read_pointer(stream as usize), Some(0x1234_5678));
            release_object(stream as usize);
        }
    }

    #[test]
    fn ole32_names_and_legacy_calls() {
        for n in [
            "CoInitialize",
            "CoCreateGuid",
            "CoTaskMemAlloc",
            "CoGetApartmentType",
            "StringFromGUID2",
        ] {
            assert!(crate::lookup("ole32.dll", n).is_some(), "{n}");
        }
        unsafe {
            let (mut kind, mut q) = (9, 9);
            // This thread has not initialized COM yet.
            assert_eq!(
                CoGetApartmentType(&mut kind, &mut q),
                0x800401F0u32 as HRESULT
            );
            assert_eq!(CoInitialize(null_mut()), S_OK);
            assert_eq!(CoInitialize(null_mut()), S_FALSE);
            assert_eq!(CoGetApartmentType(&mut kind, &mut q), S_OK);
            // CoInitialize asks for the single-threaded apartment
            assert_eq!((kind, q), (0, 0));
            assert_eq!(CoGetApartmentType(null_mut(), &mut q), E_INVALIDARG);
            CoUninitialize();
            CoUninitialize();
        }
    }
}
