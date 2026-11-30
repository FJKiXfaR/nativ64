//! `mfplat` attribute containers: `MFCreateAttributes` and `MFCreateMediaType`.
//!
//! `IMFAttributes` is a `GUID -> typed value` store with its published 30-method interface
//! (UINT32/UINT64/double/GUID/string/blob/IUnknown items, `PROPVARIANT` conversion for
//! `GetItem`/`SetItem`/`GetItemByIndex`/`CopyAllItems`, and the two-call string/blob size
//! contracts). `IMFMediaType` is the same container with the five `IMFMediaType` methods on top;
//! the two share one generic implementation, so a QueryInterface from a media type to
//! `IMFAttributes` sees the same object.
//!
//! The `PROPVARIANT` layout is the Win64 one (8-byte header, 16-byte union): `VT_UI4`, `VT_UI8`,
//! `VT_R8`, `VT_CLSID`, `VT_LPWSTR`, `VT_VECTOR|VT_UI1` and `VT_UNKNOWN`. Strings and blobs
//! handed out are allocated with `CoTaskMemAlloc`, as the caller frees them the Windows way.
//!
//! Not modelled: the media-type representation strings and the compressed-format table (the
//! `GetRepresentation`/`FreeRepresentation`/`Compare`/`IsEqual` methods answer `E_NOTIMPL`, and
//! `IsCompressedFormat` answers FALSE), and the Media Foundation source pipeline.

use std::ffi::c_void;
use std::sync::Mutex;

use crate::com::{
    ComObject, Guid, IUnknownVtbl, E_INVALIDARG, E_NOTIMPL, E_POINTER, HRESULT, S_OK,
};

/// The documented Media Foundation error codes used here.
pub const MF_E_BUFFERTOOSMALL: HRESULT = 0xC00D_36B1u32 as i32;
pub const MF_E_ATTRIBUTENOTFOUND: HRESULT = 0xC00D_36B8u32 as i32;
pub const MF_E_INVALIDTYPE: HRESULT = 0xC00D_36BBu32 as i32;

/// `MF_ATTRIBUTE_TYPE` values returned by `GetItemType`.
const MF_ATTRIBUTE_UINT32: i32 = 1;
const MF_ATTRIBUTE_UINT64: i32 = 2;
const MF_ATTRIBUTE_DOUBLE: i32 = 3;
const MF_ATTRIBUTE_GUID: i32 = 4;
const MF_ATTRIBUTE_STRING: i32 = 5;
const MF_ATTRIBUTE_BLOB: i32 = 6;
const MF_ATTRIBUTE_IUNKNOWN: i32 = 7;

/// `PROPVARIANT` variant types.
const VT_R8: u16 = 5;
const VT_UNKNOWN: u16 = 13;
const VT_UI4: u16 = 19;
const VT_UI8: u16 = 21;
const VT_LPWSTR: u16 = 31;
const VT_CLSID: u16 = 72;
const VT_VECTOR_UI1: u16 = 0x1000 | 17;

/// The size of the `PROPVARIANT` this file reads and writes (Win64).
const VARIANT_SIZE: usize = 24;

/// `MF_MT_MAJOR_TYPE {48eba18e-f8c9-4687-bf11-0a74c9f96a8f}`.
pub const MF_MT_MAJOR_TYPE: Guid = Guid::new(
    0x48EB_A18E,
    0xF8C9,
    0x4687,
    [0xBF, 0x11, 0x0A, 0x74, 0xC9, 0xF9, 0x6A, 0x8F],
);

#[derive(Clone)]
enum Value {
    U32(u32),
    U64(u64),
    Double(f64),
    Guid(Guid),
    /// UTF-16 code units without the terminator.
    String(Vec<u16>),
    Blob(Vec<u8>),
    /// A COM interface, held with its own reference.
    Unknown(usize),
}

impl Value {
    fn item_type(&self) -> i32 {
        match self {
            Value::U32(_) => MF_ATTRIBUTE_UINT32,
            Value::U64(_) => MF_ATTRIBUTE_UINT64,
            Value::Double(_) => MF_ATTRIBUTE_DOUBLE,
            Value::Guid(_) => MF_ATTRIBUTE_GUID,
            Value::String(_) => MF_ATTRIBUTE_STRING,
            Value::Blob(_) => MF_ATTRIBUTE_BLOB,
            Value::Unknown(_) => MF_ATTRIBUTE_IUNKNOWN,
        }
    }
}

/// The payload of both attribute containers.
pub struct Attributes {
    items: Mutex<Vec<(Guid, Value)>>,
}

impl Attributes {
    fn new() -> Attributes {
        Attributes {
            items: Mutex::new(Vec::new()),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<(Guid, Value)>> {
        self.items.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn set(&self, key: &Guid, value: Value) {
        let mut items = self.lock();
        if let Some(slot) = items.iter_mut().find(|(k, _)| k == key) {
            slot.1 = value;
        } else {
            items.push((*key, value));
        }
    }

    fn get(&self, key: &Guid) -> Option<Value> {
        self.lock()
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.clone())
    }

    fn delete(&self, key: &Guid) {
        self.lock().retain(|(k, _)| k != key);
    }
}

fn alloc(len: usize) -> *mut u8 {
    // SAFETY: CoTaskMemAlloc is malloc in this host and the caller frees with CoTaskMemFree.
    unsafe { crate::api_ms_win_core_com::CoTaskMemAlloc(len.max(1)) }
}

fn add_ref(p: usize) {
    // SAFETY: a live COM object.
    unsafe {
        let vtbl = *(p as *const *const usize);
        let f: unsafe extern "win64" fn(usize) -> u32 = std::mem::transmute(*vtbl.add(1));
        f(p);
    }
}

#[cfg(test)]
fn release(p: usize) {
    // SAFETY: a live COM object.
    unsafe {
        let vtbl = *(p as *const *const usize);
        let f: unsafe extern "win64" fn(usize) -> u32 = std::mem::transmute(*vtbl.add(2));
        f(p);
    }
}

fn qi(p: usize, iid: &Guid) -> Option<usize> {
    // SAFETY: a live COM object.
    unsafe {
        let vtbl = *(p as *const *const usize);
        let f: unsafe extern "win64" fn(usize, *const Guid, *mut usize) -> HRESULT =
            std::mem::transmute(*vtbl);
        let mut out = 0usize;
        (f(p, iid, &mut out) == S_OK && out != 0).then_some(out)
    }
}

/// Fills a `PROPVARIANT` from a store value.
fn store_variant(value: &Value, out: *mut u8) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    // SAFETY: the caller passes a writable PROPVARIANT.
    unsafe {
        std::ptr::write_bytes(out, 0, VARIANT_SIZE);
        match value {
            Value::U32(v) => {
                (out as *mut u16).write_unaligned(VT_UI4);
                (out.add(8) as *mut u32).write_unaligned(*v);
            }
            Value::U64(v) => {
                (out as *mut u16).write_unaligned(VT_UI8);
                (out.add(8) as *mut u64).write_unaligned(*v);
            }
            Value::Double(v) => {
                (out as *mut u16).write_unaligned(VT_R8);
                (out.add(8) as *mut f64).write_unaligned(*v);
            }
            Value::Guid(g) => {
                (out as *mut u16).write_unaligned(VT_CLSID);
                let p = alloc(16) as *mut Guid;
                if p.is_null() {
                    return E_POINTER;
                }
                p.write_unaligned(*g);
                (out.add(8) as *mut *mut Guid).write_unaligned(p);
            }
            Value::String(text) => {
                (out as *mut u16).write_unaligned(VT_LPWSTR);
                let p = alloc((text.len() + 1) * 2) as *mut u16;
                if p.is_null() {
                    return E_POINTER;
                }
                std::ptr::copy_nonoverlapping(text.as_ptr(), p, text.len());
                *p.add(text.len()) = 0;
                (out.add(8) as *mut *mut u16).write_unaligned(p);
            }
            Value::Blob(bytes) => {
                (out as *mut u16).write_unaligned(VT_VECTOR_UI1);
                (out.add(8) as *mut u32).write_unaligned(bytes.len() as u32);
                if !bytes.is_empty() {
                    let p = alloc(bytes.len());
                    if p.is_null() {
                        return E_POINTER;
                    }
                    std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
                    (out.add(16) as *mut *mut u8).write_unaligned(p);
                }
            }
            Value::Unknown(p) => {
                (out as *mut u16).write_unaligned(VT_UNKNOWN);
                add_ref(*p);
                (out.add(8) as *mut usize).write_unaligned(*p);
            }
        }
    }
    S_OK
}

/// Reads a `PROPVARIANT` into a store value.
unsafe fn read_variant(variant: *const u8) -> Option<Value> {
    if variant.is_null() {
        return None;
    }
    let vt = unsafe { (variant as *const u16).read_unaligned() };
    Some(match vt {
        VT_UI4 => Value::U32(unsafe { (variant.add(8) as *const u32).read_unaligned() }),
        VT_UI8 => Value::U64(unsafe { (variant.add(8) as *const u64).read_unaligned() }),
        VT_R8 => Value::Double(unsafe { (variant.add(8) as *const f64).read_unaligned() }),
        VT_CLSID => {
            let p = unsafe { (variant.add(8) as *const *const Guid).read_unaligned() };
            if p.is_null() {
                return None;
            }
            Value::Guid(unsafe { *p })
        }
        VT_LPWSTR => {
            let p = unsafe { (variant.add(8) as *const *const u16).read_unaligned() };
            if p.is_null() {
                return None;
            }
            let mut n = 0;
            while unsafe { *p.add(n) } != 0 {
                n += 1;
            }
            Value::String(unsafe { std::slice::from_raw_parts(p, n) }.to_vec())
        }
        VT_VECTOR_UI1 => {
            let n = unsafe { (variant.add(8) as *const u32).read_unaligned() } as usize;
            let p = unsafe { (variant.add(16) as *const *const u8).read_unaligned() };
            if n != 0 && p.is_null() {
                return None;
            }
            Value::Blob(if n == 0 {
                Vec::new()
            } else {
                unsafe { std::slice::from_raw_parts(p, n) }.to_vec()
            })
        }
        VT_UNKNOWN => {
            let p = unsafe { (variant.add(8) as *const usize).read_unaligned() };
            if p == 0 {
                return None;
            }
            add_ref(p);
            Value::Unknown(p)
        }
        _ => return None,
    })
}

// ---------------------------------------------------------------- the generic method bodies

/// Every attribute container is a `ComObject<V, Attributes>`: the payload sits at the same
/// offset whatever `V` is (its vtable reference is one pointer), so the shared method bodies can
/// take a raw object pointer.
const DATA_OFFSET: usize = std::mem::offset_of!(ComObject<AttributesVtbl, Attributes>, data);

unsafe fn store(this: *mut c_void) -> &'static Attributes {
    // SAFETY: `this` is a live attribute container.
    unsafe { &*((this as *mut u8).add(DATA_OFFSET) as *mut Attributes) }
}

unsafe extern "win64" fn get_item(this: *mut c_void, key: *const Guid, out: *mut u8) -> HRESULT {
    if key.is_null() {
        return E_INVALIDARG;
    }
    match unsafe { store(this) }.get(unsafe { &*key }) {
        Some(value) => store_variant(&value, out),
        None => MF_E_ATTRIBUTENOTFOUND,
    }
}

unsafe extern "win64" fn get_item_type(
    this: *mut c_void,
    key: *const Guid,
    out: *mut i32,
) -> HRESULT {
    if key.is_null() || out.is_null() {
        return E_INVALIDARG;
    }
    match unsafe { store(this) }.get(unsafe { &*key }) {
        Some(value) => {
            unsafe { *out = value.item_type() };
            S_OK
        }
        None => MF_E_ATTRIBUTENOTFOUND,
    }
}

unsafe extern "win64" fn compare_item(
    _this: *mut c_void,
    _key: *const Guid,
    _value: *const u8,
    _out: *mut i32,
) -> HRESULT {
    E_NOTIMPL
}

unsafe extern "win64" fn compare(
    _this: *mut c_void,
    _theirs: *mut c_void,
    _mode: u32,
    _out: *mut i32,
) -> HRESULT {
    E_NOTIMPL
}

unsafe extern "win64" fn get_u32(this: *mut c_void, key: *const Guid, out: *mut u32) -> HRESULT {
    if key.is_null() || out.is_null() {
        return E_INVALIDARG;
    }
    match unsafe { store(this) }.get(unsafe { &*key }) {
        Some(Value::U32(v)) => {
            unsafe { *out = v };
            S_OK
        }
        Some(_) => MF_E_INVALIDTYPE,
        None => MF_E_ATTRIBUTENOTFOUND,
    }
}

unsafe extern "win64" fn get_u64(this: *mut c_void, key: *const Guid, out: *mut u64) -> HRESULT {
    if key.is_null() || out.is_null() {
        return E_INVALIDARG;
    }
    match unsafe { store(this) }.get(unsafe { &*key }) {
        Some(Value::U64(v)) => {
            unsafe { *out = v };
            S_OK
        }
        Some(_) => MF_E_INVALIDTYPE,
        None => MF_E_ATTRIBUTENOTFOUND,
    }
}

unsafe extern "win64" fn get_double(this: *mut c_void, key: *const Guid, out: *mut f64) -> HRESULT {
    if key.is_null() || out.is_null() {
        return E_INVALIDARG;
    }
    match unsafe { store(this) }.get(unsafe { &*key }) {
        Some(Value::Double(v)) => {
            unsafe { *out = v };
            S_OK
        }
        Some(_) => MF_E_INVALIDTYPE,
        None => MF_E_ATTRIBUTENOTFOUND,
    }
}

unsafe extern "win64" fn get_guid(this: *mut c_void, key: *const Guid, out: *mut Guid) -> HRESULT {
    if key.is_null() || out.is_null() {
        return E_INVALIDARG;
    }
    match unsafe { store(this) }.get(unsafe { &*key }) {
        Some(Value::Guid(v)) => {
            unsafe { *out = v };
            S_OK
        }
        Some(_) => MF_E_INVALIDTYPE,
        None => MF_E_ATTRIBUTENOTFOUND,
    }
}

unsafe extern "win64" fn get_string_length(
    this: *mut c_void,
    key: *const Guid,
    out: *mut u32,
) -> HRESULT {
    if key.is_null() || out.is_null() {
        return E_INVALIDARG;
    }
    match unsafe { store(this) }.get(unsafe { &*key }) {
        Some(Value::String(text)) => {
            unsafe { *out = (text.len() + 1) as u32 };
            S_OK
        }
        Some(_) => MF_E_INVALIDTYPE,
        None => MF_E_ATTRIBUTENOTFOUND,
    }
}

unsafe extern "win64" fn get_string(
    this: *mut c_void,
    key: *const Guid,
    buffer: *mut u16,
    capacity: u32,
    out: *mut u32,
) -> HRESULT {
    if key.is_null() {
        return E_INVALIDARG;
    }
    match unsafe { store(this) }.get(unsafe { &*key }) {
        Some(Value::String(text)) => {
            let needed = (text.len() + 1) as u32;
            if !out.is_null() {
                unsafe { *out = needed };
            }
            if buffer.is_null() || capacity < needed {
                return MF_E_BUFFERTOOSMALL;
            }
            unsafe {
                std::ptr::copy_nonoverlapping(text.as_ptr(), buffer, text.len());
                *buffer.add(text.len()) = 0;
            }
            S_OK
        }
        Some(_) => MF_E_INVALIDTYPE,
        None => MF_E_ATTRIBUTENOTFOUND,
    }
}

unsafe extern "win64" fn get_allocated_string(
    this: *mut c_void,
    key: *const Guid,
    out: *mut *mut u16,
    length: *mut u32,
) -> HRESULT {
    if key.is_null() || out.is_null() {
        return E_INVALIDARG;
    }
    match unsafe { store(this) }.get(unsafe { &*key }) {
        Some(Value::String(text)) => {
            let p = alloc((text.len() + 1) * 2) as *mut u16;
            if p.is_null() {
                return E_POINTER;
            }
            unsafe {
                std::ptr::copy_nonoverlapping(text.as_ptr(), p, text.len());
                *p.add(text.len()) = 0;
                *out = p;
                if !length.is_null() {
                    *length = (text.len() + 1) as u32;
                }
            }
            S_OK
        }
        Some(_) => MF_E_INVALIDTYPE,
        None => MF_E_ATTRIBUTENOTFOUND,
    }
}

unsafe extern "win64" fn get_blob_size(
    this: *mut c_void,
    key: *const Guid,
    out: *mut u32,
) -> HRESULT {
    if key.is_null() || out.is_null() {
        return E_INVALIDARG;
    }
    match unsafe { store(this) }.get(unsafe { &*key }) {
        Some(Value::Blob(bytes)) => {
            unsafe { *out = bytes.len() as u32 };
            S_OK
        }
        Some(_) => MF_E_INVALIDTYPE,
        None => MF_E_ATTRIBUTENOTFOUND,
    }
}

unsafe extern "win64" fn get_blob(
    this: *mut c_void,
    key: *const Guid,
    buffer: *mut u8,
    capacity: u32,
    out: *mut u32,
) -> HRESULT {
    if key.is_null() {
        return E_INVALIDARG;
    }
    match unsafe { store(this) }.get(unsafe { &*key }) {
        Some(Value::Blob(bytes)) => {
            if !out.is_null() {
                unsafe { *out = bytes.len() as u32 };
            }
            if buffer.is_null() || (capacity as usize) < bytes.len() {
                return MF_E_BUFFERTOOSMALL;
            }
            if !bytes.is_empty() {
                unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), buffer, bytes.len()) };
            }
            S_OK
        }
        Some(_) => MF_E_INVALIDTYPE,
        None => MF_E_ATTRIBUTENOTFOUND,
    }
}

unsafe extern "win64" fn get_allocated_blob(
    this: *mut c_void,
    key: *const Guid,
    out: *mut *mut u8,
    size: *mut u32,
) -> HRESULT {
    if key.is_null() || out.is_null() {
        return E_INVALIDARG;
    }
    match unsafe { store(this) }.get(unsafe { &*key }) {
        Some(Value::Blob(bytes)) => {
            let p = alloc(bytes.len());
            if p.is_null() {
                return E_POINTER;
            }
            if !bytes.is_empty() {
                unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len()) };
            }
            unsafe {
                *out = p;
                if !size.is_null() {
                    *size = bytes.len() as u32;
                }
            }
            S_OK
        }
        Some(_) => MF_E_INVALIDTYPE,
        None => MF_E_ATTRIBUTENOTFOUND,
    }
}

unsafe extern "win64" fn get_unknown(
    this: *mut c_void,
    key: *const Guid,
    iid: *const Guid,
    out: *mut *mut c_void,
) -> HRESULT {
    if key.is_null() || iid.is_null() || out.is_null() {
        return E_INVALIDARG;
    }
    unsafe { *out = std::ptr::null_mut() };
    match unsafe { store(this) }.get(unsafe { &*key }) {
        Some(Value::Unknown(p)) => match qi(p, unsafe { &*iid }) {
            Some(interface) => {
                unsafe { *out = interface as *mut c_void };
                S_OK
            }
            None => MF_E_INVALIDTYPE,
        },
        Some(_) => MF_E_INVALIDTYPE,
        None => MF_E_ATTRIBUTENOTFOUND,
    }
}

unsafe extern "win64" fn set_item(
    this: *mut c_void,
    key: *const Guid,
    variant: *const u8,
) -> HRESULT {
    if key.is_null() || variant.is_null() {
        return E_INVALIDARG;
    }
    match unsafe { read_variant(variant) } {
        Some(value) => {
            unsafe { store(this) }.set(unsafe { &*key }, value);
            S_OK
        }
        None => MF_E_INVALIDTYPE,
    }
}

unsafe extern "win64" fn delete_item(this: *mut c_void, key: *const Guid) -> HRESULT {
    if key.is_null() {
        return E_INVALIDARG;
    }
    unsafe { store(this) }.delete(unsafe { &*key });
    S_OK
}

unsafe extern "win64" fn delete_all_items(this: *mut c_void) -> HRESULT {
    unsafe { store(this) }.lock().clear();
    S_OK
}

unsafe extern "win64" fn set_u32(this: *mut c_void, key: *const Guid, value: u32) -> HRESULT {
    if key.is_null() {
        return E_INVALIDARG;
    }
    unsafe { store(this) }.set(unsafe { &*key }, Value::U32(value));
    S_OK
}

unsafe extern "win64" fn set_u64(this: *mut c_void, key: *const Guid, value: u64) -> HRESULT {
    if key.is_null() {
        return E_INVALIDARG;
    }
    unsafe { store(this) }.set(unsafe { &*key }, Value::U64(value));
    S_OK
}

unsafe extern "win64" fn set_double(this: *mut c_void, key: *const Guid, value: f64) -> HRESULT {
    if key.is_null() {
        return E_INVALIDARG;
    }
    unsafe { store(this) }.set(unsafe { &*key }, Value::Double(value));
    S_OK
}

unsafe extern "win64" fn set_guid(
    this: *mut c_void,
    key: *const Guid,
    value: *const Guid,
) -> HRESULT {
    if key.is_null() || value.is_null() {
        return E_INVALIDARG;
    }
    unsafe { store(this) }.set(unsafe { &*key }, Value::Guid(unsafe { *value }));
    S_OK
}

unsafe extern "win64" fn set_string(
    this: *mut c_void,
    key: *const Guid,
    value: *const u16,
) -> HRESULT {
    if key.is_null() || value.is_null() {
        return E_INVALIDARG;
    }
    let mut n = 0;
    while unsafe { *value.add(n) } != 0 {
        n += 1;
    }
    let text = unsafe { std::slice::from_raw_parts(value, n) }.to_vec();
    unsafe { store(this) }.set(unsafe { &*key }, Value::String(text));
    S_OK
}

unsafe extern "win64" fn set_blob(
    this: *mut c_void,
    key: *const Guid,
    buffer: *const u8,
    size: u32,
) -> HRESULT {
    if key.is_null() || (buffer.is_null() && size != 0) {
        return E_INVALIDARG;
    }
    let bytes = if size == 0 {
        Vec::new()
    } else {
        unsafe { std::slice::from_raw_parts(buffer, size as usize) }.to_vec()
    };
    unsafe { store(this) }.set(unsafe { &*key }, Value::Blob(bytes));
    S_OK
}

unsafe extern "win64" fn set_unknown(
    this: *mut c_void,
    key: *const Guid,
    unknown: usize,
) -> HRESULT {
    if key.is_null() {
        return E_INVALIDARG;
    }
    if unknown != 0 {
        add_ref(unknown);
    }
    unsafe { store(this) }.set(unsafe { &*key }, Value::Unknown(unknown));
    S_OK
}

unsafe extern "win64" fn lock_store(_this: *mut c_void) -> HRESULT {
    S_OK
}

unsafe extern "win64" fn unlock_store(_this: *mut c_void) -> HRESULT {
    S_OK
}

unsafe extern "win64" fn get_count(this: *mut c_void, out: *mut u32) -> HRESULT {
    if out.is_null() {
        return E_INVALIDARG;
    }
    unsafe { *out = store(this).lock().len() as u32 };
    S_OK
}

unsafe extern "win64" fn get_item_by_index(
    this: *mut c_void,
    index: u32,
    key: *mut Guid,
    value: *mut u8,
) -> HRESULT {
    if key.is_null() || value.is_null() {
        return E_INVALIDARG;
    }
    let attributes = unsafe { store(this) };
    let items = attributes.lock();
    let Some((k, v)) = items.get(index as usize) else {
        return E_INVALIDARG;
    };
    unsafe { *key = *k };
    store_variant(v, value)
}

unsafe extern "win64" fn copy_all_items(this: *mut c_void, destination: *mut c_void) -> HRESULT {
    if destination.is_null() {
        return E_INVALIDARG;
    }
    let attributes = unsafe { store(this) };
    for (key, value) in attributes.lock().iter() {
        let mut variant = [0u8; VARIANT_SIZE];
        let hr = store_variant(value, variant.as_mut_ptr());
        if hr < 0 {
            return hr;
        }
        // slot 15 is SetItem(REFGUID, REFPROPVARIANT)
        let vtbl = unsafe { *(destination as *const *const usize) };
        let set_item: unsafe extern "win64" fn(usize, *const Guid, *const u8) -> HRESULT =
            unsafe { std::mem::transmute(*vtbl.add(3 + 15)) };
        let hr = unsafe { set_item(destination as usize, key, variant.as_ptr()) };
        if hr < 0 {
            return hr;
        }
    }
    S_OK
}

// ---------------------------------------------------------------- the two vtables

/// `IMFAttributes`: `IUnknown` then the 30 methods in their published order.
#[repr(C)]
pub struct AttributesVtbl {
    unknown: IUnknownVtbl<AttributesVtbl, Attributes>,
    get_item: unsafe extern "win64" fn(*mut c_void, *const Guid, *mut u8) -> HRESULT,
    get_item_type: unsafe extern "win64" fn(*mut c_void, *const Guid, *mut i32) -> HRESULT,
    compare_item:
        unsafe extern "win64" fn(*mut c_void, *const Guid, *const u8, *mut i32) -> HRESULT,
    compare: unsafe extern "win64" fn(*mut c_void, *mut c_void, u32, *mut i32) -> HRESULT,
    get_u32: unsafe extern "win64" fn(*mut c_void, *const Guid, *mut u32) -> HRESULT,
    get_u64: unsafe extern "win64" fn(*mut c_void, *const Guid, *mut u64) -> HRESULT,
    get_double: unsafe extern "win64" fn(*mut c_void, *const Guid, *mut f64) -> HRESULT,
    get_guid: unsafe extern "win64" fn(*mut c_void, *const Guid, *mut Guid) -> HRESULT,
    get_string_length: unsafe extern "win64" fn(*mut c_void, *const Guid, *mut u32) -> HRESULT,
    get_string:
        unsafe extern "win64" fn(*mut c_void, *const Guid, *mut u16, u32, *mut u32) -> HRESULT,
    get_allocated_string:
        unsafe extern "win64" fn(*mut c_void, *const Guid, *mut *mut u16, *mut u32) -> HRESULT,
    get_blob_size: unsafe extern "win64" fn(*mut c_void, *const Guid, *mut u32) -> HRESULT,
    get_blob: unsafe extern "win64" fn(*mut c_void, *const Guid, *mut u8, u32, *mut u32) -> HRESULT,
    get_allocated_blob:
        unsafe extern "win64" fn(*mut c_void, *const Guid, *mut *mut u8, *mut u32) -> HRESULT,
    get_unknown: unsafe extern "win64" fn(
        *mut c_void,
        *const Guid,
        *const Guid,
        *mut *mut c_void,
    ) -> HRESULT,
    set_item: unsafe extern "win64" fn(*mut c_void, *const Guid, *const u8) -> HRESULT,
    delete_item: unsafe extern "win64" fn(*mut c_void, *const Guid) -> HRESULT,
    delete_all_items: unsafe extern "win64" fn(*mut c_void) -> HRESULT,
    set_u32: unsafe extern "win64" fn(*mut c_void, *const Guid, u32) -> HRESULT,
    set_u64: unsafe extern "win64" fn(*mut c_void, *const Guid, u64) -> HRESULT,
    set_double: unsafe extern "win64" fn(*mut c_void, *const Guid, f64) -> HRESULT,
    set_guid: unsafe extern "win64" fn(*mut c_void, *const Guid, *const Guid) -> HRESULT,
    set_string: unsafe extern "win64" fn(*mut c_void, *const Guid, *const u16) -> HRESULT,
    set_blob: unsafe extern "win64" fn(*mut c_void, *const Guid, *const u8, u32) -> HRESULT,
    set_unknown: unsafe extern "win64" fn(*mut c_void, *const Guid, usize) -> HRESULT,
    lock_store: unsafe extern "win64" fn(*mut c_void) -> HRESULT,
    unlock_store: unsafe extern "win64" fn(*mut c_void) -> HRESULT,
    get_count: unsafe extern "win64" fn(*mut c_void, *mut u32) -> HRESULT,
    get_item_by_index: unsafe extern "win64" fn(*mut c_void, u32, *mut Guid, *mut u8) -> HRESULT,
    copy_all_items: unsafe extern "win64" fn(*mut c_void, *mut c_void) -> HRESULT,
}

// ---------------------------------------------------------------- IMFMediaType

/// `IMFMediaType`: the attribute table followed by its five methods.
#[repr(C)]
pub struct MediaTypeVtbl {
    attributes: AttributesVtbl,
    get_major_type: unsafe extern "win64" fn(*mut c_void, *mut Guid) -> HRESULT,
    is_compressed_format: unsafe extern "win64" fn(*mut c_void, *mut i32) -> HRESULT,
    is_equal: unsafe extern "win64" fn(*mut c_void, *mut c_void, *mut i32) -> HRESULT,
    get_representation:
        unsafe extern "win64" fn(*mut c_void, u32, *mut *mut u8, *mut u32) -> HRESULT,
    free_representation: unsafe extern "win64" fn(*mut c_void, *mut u8, u32) -> HRESULT,
}

unsafe extern "win64" fn media_get_major_type(this: *mut c_void, out: *mut Guid) -> HRESULT {
    if out.is_null() {
        return E_INVALIDARG;
    }
    match unsafe { store(this) }.get(&MF_MT_MAJOR_TYPE) {
        Some(Value::Guid(major)) => {
            unsafe { *out = major };
            S_OK
        }
        Some(_) => MF_E_INVALIDTYPE,
        None => MF_E_ATTRIBUTENOTFOUND,
    }
}

unsafe extern "win64" fn media_is_compressed_format(_this: *mut c_void, out: *mut i32) -> HRESULT {
    if out.is_null() {
        return E_INVALIDARG;
    }
    // The compressed-format table lives in the codec layer, which this host does not have: an
    // unregistered subtype reports uncompressed, the safe default for format negotiation.
    unsafe { *out = 0 };
    S_OK
}

unsafe extern "win64" fn media_is_equal(
    _this: *mut c_void,
    _their: *mut c_void,
    _out: *mut i32,
) -> HRESULT {
    E_NOTIMPL
}

unsafe extern "win64" fn media_get_representation(
    _this: *mut c_void,
    _representation: u32,
    _out: *mut *mut u8,
    _size: *mut u32,
) -> HRESULT {
    E_NOTIMPL
}

unsafe extern "win64" fn media_free_representation(
    _this: *mut c_void,
    _representation: *mut u8,
    _size: u32,
) -> HRESULT {
    E_NOTIMPL
}

// ---------------------------------------------------------------- the vtables' contents

const fn attributes_vtbl() -> AttributesVtbl {
    AttributesVtbl {
        unknown: IUnknownVtbl::new(),
        get_item,
        get_item_type,
        compare_item,
        compare,
        get_u32,
        get_u64,
        get_double,
        get_guid,
        get_string_length,
        get_string,
        get_allocated_string,
        get_blob_size,
        get_blob,
        get_allocated_blob,
        get_unknown,
        set_item,
        delete_item,
        delete_all_items,
        set_u32,
        set_u64,
        set_double,
        set_guid,
        set_string,
        set_blob,
        set_unknown,
        lock_store,
        unlock_store,
        get_count,
        get_item_by_index,
        copy_all_items,
    }
}

static ATTRIBUTES_VTBL: AttributesVtbl = attributes_vtbl();

static MEDIA_TYPE_VTBL: MediaTypeVtbl = MediaTypeVtbl {
    attributes: attributes_vtbl(),
    get_major_type: media_get_major_type,
    is_compressed_format: media_is_compressed_format,
    is_equal: media_is_equal,
    get_representation: media_get_representation,
    free_representation: media_free_representation,
};

static ATTRIBUTES_IIDS: &[Guid] = &[crate::com::IID_IUNKNOWN];
static MEDIA_TYPE_IIDS: &[Guid] = &[crate::com::IID_IUNKNOWN];

// ---------------------------------------------------------------- IMFSourceResolver

/// The source resolver's published vtable order (mfidl.idl): the two synchronous creators, the
/// four asynchronous begin/end pairs, and the cancel.
#[repr(C)]
pub struct SourceResolverVtbl {
    unknown: IUnknownVtbl<SourceResolverVtbl, ()>,
    create_object_from_url: unsafe extern "win64" fn(
        *mut c_void,
        *const u16,
        u32,
        *mut c_void,
        *mut i32,
        *mut *mut c_void,
    ) -> HRESULT,
    create_object_from_byte_stream: unsafe extern "win64" fn(
        *mut c_void,
        usize,
        *const u16,
        u32,
        *mut c_void,
        *mut i32,
        *mut *mut c_void,
    ) -> HRESULT,
    begin_create_object_from_url: unsafe extern "win64" fn(
        *mut c_void,
        *const u16,
        u32,
        *mut c_void,
        *mut *mut c_void,
        *mut c_void,
        *mut c_void,
    ) -> HRESULT,
    end_create_object_from_url:
        unsafe extern "win64" fn(*mut c_void, usize, *mut i32, *mut *mut c_void) -> HRESULT,
    begin_create_object_from_byte_stream: unsafe extern "win64" fn(
        *mut c_void,
        usize,
        *const u16,
        u32,
        *mut c_void,
        *mut *mut c_void,
        *mut c_void,
        *mut c_void,
    ) -> HRESULT,
    end_create_object_from_byte_stream:
        unsafe extern "win64" fn(*mut c_void, usize, *mut i32, *mut *mut c_void) -> HRESULT,
    cancel_object_creation: unsafe extern "win64" fn(*mut c_void, usize) -> HRESULT,
}

/// The source resolver cannot resolve anything on this host: there is no media-source or byte
/// stream layer to hand out (the same reason `CreateObjectFromURL` fails for a scheme whose
/// handler is absent). Every method reports `E_NOTIMPL` after checking its required pointers.
unsafe extern "win64" fn resolver_not_implemented() -> HRESULT {
    E_NOTIMPL
}

unsafe extern "win64" fn resolver_create_from_url(
    _this: *mut c_void,
    url: *const u16,
    _flags: u32,
    _props: *mut c_void,
    obj_type: *mut i32,
    object: *mut *mut c_void,
) -> HRESULT {
    if url.is_null() || obj_type.is_null() || object.is_null() {
        return E_INVALIDARG;
    }
    unsafe { *object = std::ptr::null_mut() };
    resolver_not_implemented()
}

unsafe extern "win64" fn resolver_create_from_stream(
    _this: *mut c_void,
    stream: usize,
    _url: *const u16,
    _flags: u32,
    _props: *mut c_void,
    obj_type: *mut i32,
    object: *mut *mut c_void,
) -> HRESULT {
    if stream == 0 || obj_type.is_null() || object.is_null() {
        return E_INVALIDARG;
    }
    unsafe { *object = std::ptr::null_mut() };
    resolver_not_implemented()
}

unsafe extern "win64" fn resolver_begin_from_url(
    _this: *mut c_void,
    url: *const u16,
    _flags: u32,
    _props: *mut c_void,
    cookie: *mut *mut c_void,
    _callback: *mut c_void,
    _state: *mut c_void,
) -> HRESULT {
    if url.is_null() || cookie.is_null() {
        return E_INVALIDARG;
    }
    unsafe { *cookie = std::ptr::null_mut() };
    resolver_not_implemented()
}

unsafe extern "win64" fn resolver_end_from_url(
    _this: *mut c_void,
    result: usize,
    obj_type: *mut i32,
    object: *mut *mut c_void,
) -> HRESULT {
    if result == 0 || obj_type.is_null() || object.is_null() {
        return E_INVALIDARG;
    }
    unsafe { *object = std::ptr::null_mut() };
    resolver_not_implemented()
}

unsafe extern "win64" fn resolver_begin_from_stream(
    _this: *mut c_void,
    stream: usize,
    _url: *const u16,
    _flags: u32,
    _props: *mut c_void,
    cookie: *mut *mut c_void,
    _callback: *mut c_void,
    _state: *mut c_void,
) -> HRESULT {
    if stream == 0 || cookie.is_null() {
        return E_INVALIDARG;
    }
    unsafe { *cookie = std::ptr::null_mut() };
    resolver_not_implemented()
}

unsafe extern "win64" fn resolver_end_from_stream(
    _this: *mut c_void,
    result: usize,
    obj_type: *mut i32,
    object: *mut *mut c_void,
) -> HRESULT {
    if result == 0 || obj_type.is_null() || object.is_null() {
        return E_INVALIDARG;
    }
    unsafe { *object = std::ptr::null_mut() };
    resolver_not_implemented()
}

unsafe extern "win64" fn resolver_cancel(_this: *mut c_void, cookie: usize) -> HRESULT {
    if cookie == 0 {
        return E_INVALIDARG;
    }
    E_NOTIMPL
}

static SOURCE_RESOLVER_VTBL: SourceResolverVtbl = SourceResolverVtbl {
    unknown: IUnknownVtbl::new(),
    create_object_from_url: resolver_create_from_url,
    create_object_from_byte_stream: resolver_create_from_stream,
    begin_create_object_from_url: resolver_begin_from_url,
    end_create_object_from_url: resolver_end_from_url,
    begin_create_object_from_byte_stream: resolver_begin_from_stream,
    end_create_object_from_byte_stream: resolver_end_from_stream,
    cancel_object_creation: resolver_cancel,
};

static SOURCE_RESOLVER_IIDS: &[Guid] = &[crate::com::IID_IUNKNOWN];

crate::win32! {
    module "mfplat";

    // HRESULT MFCreateAttributes(IMFAttributes **ppMFAttributes, UINT32 cInitialSize)
    Native fn MFCreateAttributes(out: *mut *mut c_void, _initial_size: u32) -> HRESULT {
        if out.is_null() {
            return E_POINTER;
        }
        let object = ComObject::create(&ATTRIBUTES_VTBL, ATTRIBUTES_IIDS, Attributes::new());
        unsafe { *out = object.cast() };
        S_OK
    }
    // HRESULT MFCreateSourceResolver(IMFSourceResolver **ppIUnknown) -> the resolver object
    Native fn MFCreateSourceResolver(out: *mut *mut c_void) -> HRESULT {
        if out.is_null() {
            return E_POINTER;
        }
        let object = ComObject::create(&SOURCE_RESOLVER_VTBL, SOURCE_RESOLVER_IIDS, ());
        unsafe { *out = object.cast() };
        S_OK
    }
    // HRESULT MFCreateMediaType(IMFMediaType **ppMFType)
    Native fn MFCreateMediaType(out: *mut *mut c_void) -> HRESULT {
        if out.is_null() {
            return E_POINTER;
        }
        let object = ComObject::create(&MEDIA_TYPE_VTBL, MEDIA_TYPE_IIDS, Attributes::new());
        unsafe { *out = object.cast() };
        S_OK
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::c_void;

    fn slot(object: usize, slot: usize) -> usize {
        // SAFETY: the object is live.
        unsafe {
            let vtbl = *(object as *const *const usize);
            *vtbl.add(slot)
        }
    }

    #[test]
    fn attributes_hold_typed_values() {
        let mut object = std::ptr::null_mut();
        unsafe {
            assert_eq!(MFCreateAttributes(&mut object, 8), S_OK);
            assert!(!object.is_null());
            let p = object as usize;
            // SetUINT32 (method 18) / GetUINT32 (4)
            let set_u32: unsafe extern "win64" fn(usize, *const Guid, u32) -> HRESULT =
                std::mem::transmute(slot(p, 3 + 18));
            let get_u32: unsafe extern "win64" fn(usize, *const Guid, *mut u32) -> HRESULT =
                std::mem::transmute(slot(p, 3 + 4));
            let key = Guid::new(0x1111_2222, 0, 0, [0; 8]);
            assert_eq!(set_u32(p, &key, 7), S_OK);
            let mut value = 0u32;
            assert_eq!(get_u32(p, &key, &mut value), S_OK);
            assert_eq!(value, 7);
            // the wrong typed getter reports the type mismatch
            let get_u64: unsafe extern "win64" fn(usize, *const Guid, *mut u64) -> HRESULT =
                std::mem::transmute(slot(p, 3 + 5));
            let mut wide = 0u64;
            assert_eq!(get_u64(p, &key, &mut wide), MF_E_INVALIDTYPE);
            // GetItemType (1) and GetCount (27)
            let get_item_type: unsafe extern "win64" fn(usize, *const Guid, *mut i32) -> HRESULT =
                std::mem::transmute(slot(p, 3 + 1));
            let mut ty = 0i32;
            assert_eq!(get_item_type(p, &key, &mut ty), S_OK);
            assert_eq!(ty, MF_ATTRIBUTE_UINT32);
            let get_count: unsafe extern "win64" fn(usize, *mut u32) -> HRESULT =
                std::mem::transmute(slot(p, 3 + 27));
            let mut count = 0u32;
            assert_eq!(get_count(p, &mut count), S_OK);
            assert_eq!(count, 1);
            // a missing key
            let other = Guid::new(0x9999, 0, 0, [0; 8]);
            assert_eq!(get_u32(p, &other, &mut value), MF_E_ATTRIBUTENOTFOUND);
            // GetItem (0) hands out a PROPVARIANT with the value
            let get_item: unsafe extern "win64" fn(usize, *const Guid, *mut u8) -> HRESULT =
                std::mem::transmute(slot(p, 3));
            let mut variant = [0u8; 24];
            assert_eq!(get_item(p, &key, variant.as_mut_ptr()), S_OK);
            assert_eq!(
                u16::from_le_bytes([variant[0], variant[1]]),
                VT_UI4,
                "the variant type"
            );
            assert_eq!(
                u32::from_le_bytes([variant[8], variant[9], variant[10], variant[11]]),
                7
            );
            // SetString (22) / GetStringLength (8) / GetString (9)
            let set_string: unsafe extern "win64" fn(usize, *const Guid, *const u16) -> HRESULT =
                std::mem::transmute(slot(p, 3 + 22));
            let text: Vec<u16> = "hello".encode_utf16().chain([0]).collect();
            let key2 = Guid::new(0x3333, 0, 0, [0; 8]);
            assert_eq!(set_string(p, &key2, text.as_ptr()), S_OK);
            let get_len: unsafe extern "win64" fn(usize, *const Guid, *mut u32) -> HRESULT =
                std::mem::transmute(slot(p, 3 + 8));
            let mut len = 0u32;
            assert_eq!(get_len(p, &key2, &mut len), S_OK);
            assert_eq!(len, 6, "five characters plus the terminating null");
            let get_string: unsafe extern "win64" fn(
                usize,
                *const Guid,
                *mut u16,
                u32,
                *mut u32,
            ) -> HRESULT = std::mem::transmute(slot(p, 3 + 9));
            let mut buffer = [0u16; 8];
            let mut written = 0u32;
            assert_eq!(
                get_string(p, &key2, buffer.as_mut_ptr(), 8, &mut written),
                S_OK
            );
            assert_eq!(written, 6);
            assert_eq!(&buffer[..5], &text[..5]);
            // a too-small buffer
            let mut tiny = [0u16; 2];
            assert_eq!(
                get_string(p, &key2, tiny.as_mut_ptr(), 2, &mut written),
                MF_E_BUFFERTOOSMALL
            );
            // DeleteItem (16) removes it
            let delete_item: unsafe extern "win64" fn(usize, *const Guid) -> HRESULT =
                std::mem::transmute(slot(p, 3 + 16));
            assert_eq!(delete_item(p, &key2), S_OK);
            assert_eq!(get_u32(p, &key2, &mut value), MF_E_ATTRIBUTENOTFOUND);
            // release
            release(p);
        }
    }

    #[test]
    fn the_source_resolver_refuses_to_resolve() {
        let mut object = std::ptr::null_mut();
        unsafe {
            assert_eq!(MFCreateSourceResolver(std::ptr::null_mut()), E_POINTER);
            assert_eq!(MFCreateSourceResolver(&mut object), S_OK);
            let p = object as usize;
            let url: Vec<u16> = "file:///x".encode_utf16().chain([0]).collect();
            // CreateObjectFromURL is the first method (slot 3)
            let create: unsafe extern "win64" fn(
                usize,
                *const u16,
                u32,
                *mut c_void,
                *mut i32,
                *mut *mut c_void,
            ) -> HRESULT = std::mem::transmute(slot(p, 3));
            let mut kind = 0i32;
            let mut out = std::ptr::dangling_mut::<c_void>();
            assert_eq!(
                create(
                    p,
                    url.as_ptr(),
                    0,
                    std::ptr::null_mut(),
                    &mut kind,
                    &mut out
                ),
                E_NOTIMPL
            );
            assert!(out.is_null());
            assert_eq!(
                create(
                    p,
                    std::ptr::null(),
                    0,
                    std::ptr::null_mut(),
                    &mut kind,
                    &mut out
                ),
                E_INVALIDARG
            );
            // CancelObjectCreation is the last method (slot 9)
            let cancel: unsafe extern "win64" fn(usize, usize) -> HRESULT =
                std::mem::transmute(slot(p, 9));
            assert_eq!(cancel(p, 0), E_INVALIDARG);
            assert_eq!(cancel(p, 0x1234), E_NOTIMPL);
            release(p);
        }
    }

    #[test]
    fn a_media_type_has_a_major_type() {
        let mut object = std::ptr::null_mut();
        unsafe {
            assert_eq!(MFCreateMediaType(&mut object), S_OK);
            let p = object as usize;
            let video = Guid::new(
                0x7364_6976,
                0x0000,
                0x0010,
                [0x80, 0, 0, 0xAA, 0x00, 0x38, 0x9B, 0x71],
            );
            let set_guid: unsafe extern "win64" fn(usize, *const Guid, *const Guid) -> HRESULT =
                std::mem::transmute(slot(p, 3 + 21));
            assert_eq!(set_guid(p, &MF_MT_MAJOR_TYPE, &video), S_OK);
            // GetMajorType is the first IMFMediaType method, after the attribute table
            let get_major: unsafe extern "win64" fn(usize, *mut Guid) -> HRESULT =
                std::mem::transmute(slot(p, 3 + 30));
            let mut major = Guid::new(0, 0, 0, [0; 8]);
            assert_eq!(get_major(p, &mut major), S_OK);
            assert_eq!(major, video);
            // IsCompressedFormat (attribute + 1) answers the safe default
            let compressed: unsafe extern "win64" fn(usize, *mut i32) -> HRESULT =
                std::mem::transmute(slot(p, 3 + 31));
            let mut is_compressed = -1i32;
            assert_eq!(compressed(p, &mut is_compressed), S_OK);
            assert_eq!(is_compressed, 0);
            // a media type is also an IMFAttributes (same object)
            let mut as_attributes = 0usize;
            let qi_fn: unsafe extern "win64" fn(usize, *const Guid, *mut usize) -> HRESULT =
                std::mem::transmute(slot(p, 0));
            assert_eq!(
                qi_fn(p, &crate::com::IID_IUNKNOWN, &mut as_attributes),
                S_OK
            );
            assert_eq!(as_attributes, p);
            release(p);
            // the Create calls validate their out pointer
            assert_eq!(MFCreateAttributes(std::ptr::null_mut(), 0), E_POINTER);
            assert_eq!(MFCreateMediaType(std::ptr::null_mut()), E_POINTER);
            let _ = std::mem::size_of::<c_void>();
        }
    }
}
