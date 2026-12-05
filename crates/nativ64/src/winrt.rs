//! WinRT basics (`api-ms-win-core-winrt*`, forwarded to `combase`): `RoInitialize`, activation
//! factories and the `HSTRING` functions.
//!
//! * There is no WinRT class registry: `RoGetActivationFactory` / `RoActivateInstance` fail with
//!   `REGDB_E_CLASSNOTREG` (what Windows reports for an unregistered runtime class), logging each
//!   class name once, so a title probing for an optional runtime class takes its fallback.
//! * An `HSTRING` is the address of a 24-byte header `{flags: u32, length: u32, buffer: *const
//!   u16, refs: u32}`; `NULL` is the empty string. A string made by `WindowsCreateString` has its
//!   header and a NUL-terminated buffer in one `malloc` block and is reference counted
//!   (`WindowsDuplicateString` adds a reference); `WindowsCreateStringReference` writes a
//!   header into the caller's `HSTRING_HEADER` (also 24 bytes) pointing at the caller's buffer,
//!   which the caller keeps alive; deleting a reference string does nothing.
//! * Error info (`GetRestrictedErrorInfo`, `RoOriginateError`...) is accepted and not stored.

use crate::com::{E_INVALIDARG, E_POINTER, HRESULT, S_FALSE, S_OK};
use std::cell::Cell;
use std::collections::HashSet;
use std::sync::Mutex;

pub const REGDB_E_CLASSNOTREG: HRESULT = 0x8004_0154u32 as i32;
/// `RPC_E_CHANGED_MODE`: initialised before with the other apartment model.
const RPC_E_CHANGED_MODE: HRESULT = 0x8001_0106u32 as i32;
const RO_INIT_MULTITHREADED: i32 = 1;
const FLAG_REFERENCE: u32 = 1;

#[repr(C)]
struct Header {
    flags: u32,
    length: u32,
    buffer: *const u16,
    refs: std::sync::atomic::AtomicU32,
}

thread_local! {
    /// `(nesting, model)` of `RoInitialize` on this thread.
    static INIT: Cell<(u32, i32)> = const { Cell::new((0, 0)) };
}

static SEEN: Mutex<Option<HashSet<String>>> = Mutex::new(None);

static EMPTY: [u16; 1] = [0];

/// The UTF-16 content of an `HSTRING`.
///
/// # Safety
/// `h` must be NULL or a live `HSTRING`.
unsafe fn units<'a>(h: usize) -> &'a [u16] {
    if h == 0 {
        return &[];
    }
    let hd = &*(h as *const Header);
    std::slice::from_raw_parts(hd.buffer, hd.length as usize)
}

/// A new heap string holding `s`; the address, or 0 when `malloc` fails.
unsafe fn make(s: &[u16]) -> usize {
    let size = std::mem::size_of::<Header>() + (s.len() + 1) * 2;
    let p = libc::malloc(size) as *mut u8;
    if p.is_null() {
        return 0;
    }
    let buf = p.add(std::mem::size_of::<Header>()) as *mut u16;
    std::ptr::copy_nonoverlapping(s.as_ptr(), buf, s.len());
    *buf.add(s.len()) = 0;
    std::ptr::write(
        p as *mut Header,
        Header {
            flags: 0,
            length: s.len() as u32,
            buffer: buf,
            refs: std::sync::atomic::AtomicU32::new(1),
        },
    );
    p as usize
}

unsafe fn create(src: *const u16, len: u32, out: *mut usize) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    if len == 0 {
        *out = 0;
        return S_OK;
    }
    if src.is_null() {
        return E_POINTER;
    }
    let h = make(std::slice::from_raw_parts(src, len as usize));
    if h == 0 {
        return 0x8007_000Eu32 as i32; // E_OUTOFMEMORY
    }
    *out = h;
    S_OK
}

unsafe fn delete(h: usize) -> HRESULT {
    if h == 0 {
        return S_OK;
    }
    let hd = &*(h as *const Header);
    if hd.flags & FLAG_REFERENCE == 0
        && hd.refs.fetch_sub(1, std::sync::atomic::Ordering::AcqRel) == 1
    {
        libc::free(h as *mut _);
    }
    S_OK
}

unsafe fn name_of(class: usize) -> String {
    String::from_utf16_lossy(units(class))
}

unsafe fn no_class(class: usize) -> HRESULT {
    let n = name_of(class);
    let mut g = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if g.get_or_insert_with(HashSet::new).insert(n.clone()) {
        eprintln!("nativ64: RoGetActivationFactory {n}: no such class");
    }
    REGDB_E_CLASSNOTREG
}

crate::win32! {
    module "api-ms-win-core-winrt" => "combase";
    Native fn RoInitialize(kind: i32) -> HRESULT {
        INIT.with(|c| {
            let (n, model) = c.get();
            if n > 0 && model != kind && (model == RO_INIT_MULTITHREADED || kind == RO_INIT_MULTITHREADED) {
                return RPC_E_CHANGED_MODE;
            }
            c.set((n + 1, kind));
            if n == 0 { S_OK } else { S_FALSE }
        })
    }
    Native fn RoUninitialize() {
        INIT.with(|c| {
            let (n, m) = c.get();
            c.set((n.saturating_sub(1), m));
        });
    }
    Native fn RoGetActivationFactory(class: usize, _iid: *const u8, factory: *mut *mut u8) -> HRESULT {
        if factory.is_null() {
            return E_POINTER;
        }
        *factory = std::ptr::null_mut();
        no_class(class)
    }
    Native fn RoActivateInstance(class: usize, instance: *mut *mut u8) -> HRESULT {
        if instance.is_null() {
            return E_POINTER;
        }
        *instance = std::ptr::null_mut();
        no_class(class)
    }
}

/// `api-ms-win-core-winrt-error`.
pub mod error {
    use super::*;

    crate::win32! {
    module "api-ms-win-core-winrt-error" => "combase";
    Native fn RoSetErrorReportingFlags(_flags: u32) -> HRESULT {
        S_OK
    }
    Native fn RoGetErrorReportingFlags(flags: *mut u32) -> HRESULT {
        if flags.is_null() {
            return E_POINTER;
        }
        *flags = 0;
        S_OK
    }
    Native fn RoOriginateError(_error: HRESULT, _message: usize) -> i32 {
        0
    }
    Native fn RoOriginateErrorW(_error: HRESULT, _len: u32, _message: *const u16) -> i32 {
        0
    }
    Native fn RoTransformError(_old: HRESULT, _new: HRESULT, _message: usize) -> i32 {
        0
    }
    Native fn GetRestrictedErrorInfo(info: *mut *mut u8) -> HRESULT {
        if info.is_null() {
            return E_POINTER;
        }
        *info = std::ptr::null_mut();
        S_OK
    }
    Native fn SetRestrictedErrorInfo(_info: *mut u8) -> HRESULT {
        S_OK
    }
    }
}

/// `api-ms-win-core-winrt-string`.
pub mod string {
    use super::*;

    crate::win32! {
    module "api-ms-win-core-winrt-string" => "combase";
    Native fn WindowsCreateString(src: *const u16, len: u32, out: *mut usize) -> HRESULT {
        create(src, len, out)
    }
    Native fn WindowsCreateStringReference(src: *const u16, len: u32, header: *mut u8, out: *mut usize) -> HRESULT {
        if out.is_null() || header.is_null() {
            return E_POINTER;
        }
        if len == 0 {
            *out = 0;
            return S_OK;
        }
        if src.is_null() {
            return E_INVALIDARG;
        }
        std::ptr::write(
            header as *mut Header,
            Header {
                flags: FLAG_REFERENCE,
                length: len,
                buffer: src,
                refs: std::sync::atomic::AtomicU32::new(0),
            },
        );
        *out = header as usize;
        S_OK
    }
    Native fn WindowsDeleteString(h: usize) -> HRESULT {
        delete(h)
    }
    Native fn WindowsDuplicateString(h: usize, out: *mut usize) -> HRESULT {
        if out.is_null() {
            return E_POINTER;
        }
        if h != 0 {
            let hd = &*(h as *const Header);
            if hd.flags & FLAG_REFERENCE == 0 {
                hd.refs.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
                *out = h;
                return S_OK;
            }
        }
        create(units(h).as_ptr(), units(h).len() as u32, out)
    }
    Native fn WindowsGetStringLen(h: usize) -> u32 {
        units(h).len() as u32
    }
    Native fn WindowsGetStringRawBuffer(h: usize, len: *mut u32) -> *const u16 {
        if !len.is_null() {
            *len = units(h).len() as u32;
        }
        if h == 0 { EMPTY.as_ptr() } else { units(h).as_ptr() }
    }
    Native fn WindowsIsStringEmpty(h: usize) -> i32 {
        units(h).is_empty() as i32
    }
    Native fn WindowsStringHasEmbeddedNull(h: usize, out: *mut i32) -> HRESULT {
        if out.is_null() {
            return E_POINTER;
        }
        *out = units(h).contains(&0) as i32;
        S_OK
    }
    Native fn WindowsCompareStringOrdinal(a: usize, b: usize, out: *mut i32) -> HRESULT {
        if out.is_null() {
            return E_INVALIDARG;
        }
        *out = match units(a).cmp(units(b)) {
            std::cmp::Ordering::Less => -1,
            std::cmp::Ordering::Equal => 0,
            std::cmp::Ordering::Greater => 1,
        };
        S_OK
    }
    Native fn WindowsConcatString(a: usize, b: usize, out: *mut usize) -> HRESULT {
        if out.is_null() {
            return E_POINTER;
        }
        let mut v = units(a).to_vec();
        v.extend_from_slice(units(b));
        create(v.as_ptr(), v.len() as u32, out)
    }
    Native fn WindowsSubstring(h: usize, start: u32, out: *mut usize) -> HRESULT {
        let s = units(h);
        if out.is_null() {
            return E_POINTER;
        }
        if start as usize > s.len() {
            return E_INVALIDARG;
        }
        let t = &s[start as usize..];
        create(t.as_ptr(), t.len() as u32, out)
    }
    Native fn WindowsSubstringWithSpecifiedLength(h: usize, start: u32, len: u32, out: *mut usize) -> HRESULT {
        let s = units(h);
        if out.is_null() {
            return E_POINTER;
        }
        let end = start as usize + len as usize;
        if end > s.len() {
            return E_INVALIDARG;
        }
        let t = &s[start as usize..end];
        create(t.as_ptr(), t.len() as u32, out)
    }
    }
}

#[cfg(test)]
mod tests {
    use super::error::*;
    use super::string::*;
    use super::*;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    #[test]
    fn strings_create_read_duplicate_and_delete() {
        unsafe {
            let w = wide("Windows.Foo");
            let mut h = 1usize;
            assert_eq!(
                WindowsCreateString(w.as_ptr(), w.len() as u32, &mut h),
                S_OK
            );
            let mut n = 0;
            let p = WindowsGetStringRawBuffer(h, &mut n);
            assert_eq!(std::slice::from_raw_parts(p, n as usize), &w[..]);
            assert_eq!(*p.add(n as usize), 0, "the buffer is NUL terminated");
            let mut d = 0usize;
            assert_eq!(WindowsDuplicateString(h, &mut d), S_OK);
            assert_eq!(d, h, "a heap string is shared by reference count");
            assert_eq!(WindowsDeleteString(h), S_OK);
            assert_eq!(WindowsGetStringLen(d), w.len() as u32);
            let mut c = 9;
            assert_eq!(WindowsCompareStringOrdinal(d, h, &mut c), S_OK);
            assert_eq!(c, 0);
            assert_eq!(WindowsDeleteString(d), S_OK);
            let mut e = 5usize;
            assert_eq!(WindowsCreateString(std::ptr::null(), 0, &mut e), S_OK);
            assert_eq!(e, 0, "the empty string is NULL");
            assert_eq!(WindowsIsStringEmpty(0), 1);
            let mut n = 7;
            assert_eq!(*WindowsGetStringRawBuffer(0, &mut n), 0);
            assert_eq!(n, 0);
            assert_eq!(WindowsCreateString(std::ptr::null(), 3, &mut e), E_POINTER);
        }
    }

    #[test]
    fn reference_concat_and_substring() {
        unsafe {
            let w = wide("abc");
            let mut hd = std::mem::MaybeUninit::<[u64; 3]>::zeroed();
            let mut r = 0usize;
            assert_eq!(
                WindowsCreateStringReference(w.as_ptr(), 3, hd.as_mut_ptr() as *mut u8, &mut r),
                S_OK
            );
            assert_eq!(units(r), &w[..]);
            let mut dup = 0usize;
            WindowsDuplicateString(r, &mut dup);
            assert_ne!(dup, r, "a reference string is copied on duplication");
            let mut cat = 0usize;
            assert_eq!(WindowsConcatString(r, dup, &mut cat), S_OK);
            assert_eq!(String::from_utf16_lossy(units(cat)), "abcabc");
            let mut sub = 0usize;
            assert_eq!(WindowsSubstring(cat, 4, &mut sub), S_OK);
            assert_eq!(String::from_utf16_lossy(units(sub)), "bc");
            assert_eq!(WindowsSubstring(cat, 7, &mut sub), E_INVALIDARG);
            let mut cmp = 0;
            WindowsCompareStringOrdinal(r, cat, &mut cmp);
            assert_eq!(cmp, -1);
            for h in [r, dup, cat, sub] {
                assert_eq!(WindowsDeleteString(h), S_OK);
            }
        }
    }

    #[test]
    fn initialize_counts_and_unregistered_class_fails() {
        unsafe {
            assert_eq!(RoInitialize(1), S_OK);
            assert_eq!(RoInitialize(1), S_FALSE);
            assert_eq!(RoInitialize(0), RPC_E_CHANGED_MODE);
            RoUninitialize();
            RoUninitialize();
            let w = wide("Windows.Gaming.Input.Gamepad");
            let mut h = 0usize;
            WindowsCreateString(w.as_ptr(), w.len() as u32, &mut h);
            let mut f = std::ptr::dangling_mut::<u8>();
            assert_eq!(
                RoGetActivationFactory(h, std::ptr::null(), &mut f),
                REGDB_E_CLASSNOTREG
            );
            assert!(f.is_null());
            assert_eq!(RoSetErrorReportingFlags(5), S_OK);
            WindowsDeleteString(h);
        }
    }
}
