//! `oleaut32.dll`: BSTR strings and `VARIANT` basics (the parts runtimes call to pass text
//! and values through COM). Imports are by ordinal, see [`ORDINALS`].
//!
//! A BSTR is a pointer to UTF-16 text that is NUL-terminated and preceded by a `u32` holding
//! its length in bytes (without the terminator). Allocations are `malloc` blocks, so a BSTR
//! the title frees with `SysFreeString` is ours and never anyone else's.

/// Ordinals of `OLEAUT32.dll`: `(ordinal, name)`.
pub static ORDINALS: &[(u16, &str)] = &[
    (2, "SysAllocString"),
    (3, "SysReAllocString"),
    (4, "SysAllocStringLen"),
    (5, "SysReAllocStringLen"),
    (6, "SysFreeString"),
    (7, "SysStringLen"),
    (8, "VariantInit"),
    (9, "VariantClear"),
    (10, "VariantCopy"),
    (12, "VariantChangeType"),
    (149, "SysStringByteLen"),
    (150, "SysAllocStringByteLen"),
];

const E_INVALIDARG: i32 = 0x8007_0057_u32 as i32;
const DISP_E_TYPEMISMATCH: i32 = 0x8002_0005_u32 as i32;
const VT_BSTR: u16 = 8;
const VARIANT_SIZE: usize = 24;

/// A BSTR of `bytes` bytes, copied from `src` when given (zeroed otherwise).
unsafe fn alloc(src: *const u8, bytes: usize) -> *mut u16 {
    let Some(total) = bytes.checked_add(4 + 2) else {
        return std::ptr::null_mut();
    };
    let p = libc::malloc(total) as *mut u8;
    if p.is_null() {
        return std::ptr::null_mut();
    }
    (p as *mut u32).write_unaligned(bytes as u32);
    let text = p.add(4);
    if src.is_null() {
        std::ptr::write_bytes(text, 0, bytes);
    } else {
        std::ptr::copy_nonoverlapping(src, text, bytes);
    }
    text.add(bytes).cast::<u16>().write_unaligned(0);
    text.cast()
}

unsafe fn free(b: *mut u16) {
    if !b.is_null() {
        libc::free((b as *mut u8).sub(4).cast());
    }
}

unsafe fn byte_len(b: *const u16) -> u32 {
    if b.is_null() {
        0
    } else {
        ((b as *const u8).sub(4) as *const u32).read_unaligned()
    }
}

unsafe fn wlen(p: *const u16) -> usize {
    let mut n = 0;
    while p.add(n).read_unaligned() != 0 {
        n += 1;
    }
    n
}

/// A BSTR over these code units, NUL-terminated; NULL when the allocation fails.
pub fn alloc_bstr(units: &[u16]) -> *mut u16 {
    unsafe { alloc(units.as_ptr().cast(), units.len() * 2) }
}

/// Releases a BSTR (NULL is a no-op).
///
/// # Safety
/// `b` is NULL or a live BSTR from `alloc_bstr` / `SysAllocStringLen`.
pub unsafe fn free_bstr(b: *mut u16) {
    unsafe { free(b) }
}

/// The code units of a BSTR.
///
/// # Safety
/// `b` is NULL or a live BSTR.
pub unsafe fn bstr_units<'a>(b: *const u16) -> &'a [u16] {
    let n = (byte_len(b) / 2) as usize;
    if n == 0 {
        return &[];
    }
    unsafe { std::slice::from_raw_parts(b, n) }
}

crate::win32! {
    module "oleaut32";
    Native fn SysAllocString(s: *const u16) -> *mut u16 {
        if s.is_null() {
            return std::ptr::null_mut();
        }
        alloc(s.cast(), wlen(s) * 2)
    }
    Native fn SysAllocStringLen(s: *const u16, len: u32) -> *mut u16 {
        alloc(s.cast(), len as usize * 2)
    }
    Native fn SysAllocStringByteLen(s: *const u8, len: u32) -> *mut u16 {
        alloc(s, len as usize)
    }
    Native fn SysReAllocString(b: *mut *mut u16, s: *const u16) -> i32 {
        if b.is_null() {
            return 0;
        }
        let n = SysAllocString(s);
        if n.is_null() && !s.is_null() {
            return 0;
        }
        free(*b);
        *b = n;
        1
    }
    Native fn SysReAllocStringLen(b: *mut *mut u16, s: *const u16, len: u32) -> i32 {
        if b.is_null() {
            return 0;
        }
        // Growing a string from itself: only its own characters are there to read.
        let n = if !s.is_null() && std::ptr::eq(s, *b) {
            let keep = (len as usize).min(byte_len(s) as usize / 2);
            let n = alloc(std::ptr::null(), len as usize * 2);
            if !n.is_null() {
                std::ptr::copy_nonoverlapping(s, n, keep);
            }
            n
        } else {
            SysAllocStringLen(s, len)
        };
        if n.is_null() {
            return 0;
        }
        free(*b);
        *b = n;
        1
    }
    Native fn SysFreeString(b: *mut u16) {
        free(b)
    }
    Native fn SysStringLen(b: *const u16) -> u32 {
        byte_len(b) / 2
    }
    Native fn SysStringByteLen(b: *const u16) -> u32 {
        byte_len(b)
    }
    // VT_EMPTY: only the type field is set.
    Native fn VariantInit(v: *mut u8) {
        if !v.is_null() {
            (v as *mut u16).write_unaligned(0);
        }
    }
    Native fn VariantClear(v: *mut u8) -> i32 {
        if v.is_null() {
            return E_INVALIDARG;
        }
        if (v as *const u16).read_unaligned() == VT_BSTR {
            free(v.add(8).cast::<*mut u16>().read_unaligned());
        }
        (v as *mut u16).write_unaligned(0);
        0
    }
    // Plain values are copied; a BSTR gets its own copy.
    Native fn VariantCopy(dst: *mut u8, src: *const u8) -> i32 {
        if dst.is_null() || src.is_null() {
            return E_INVALIDARG;
        }
        if std::ptr::eq(dst, src) {
            return 0;
        }
        VariantClear(dst);
        std::ptr::copy_nonoverlapping(src, dst, VARIANT_SIZE);
        if (src as *const u16).read_unaligned() == VT_BSTR {
            let b = src.add(8).cast::<*mut u16>().read_unaligned();
            let n = if b.is_null() {
                b
            } else {
                alloc(b.cast(), byte_len(b) as usize)
            };
            dst.add(8).cast::<*mut u16>().write_unaligned(n);
        }
        0
    }
    // Same type only (a conversion needs the full coercion rules).
    Native fn VariantChangeType(dst: *mut u8, src: *const u8, _flags: u16, vt: u16) -> i32 {
        if dst.is_null() || src.is_null() {
            return E_INVALIDARG;
        }
        if (src as *const u16).read_unaligned() != vt {
            return DISP_E_TYPEMISMATCH;
        }
        VariantCopy(dst, src)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lookup_ordinal;

    fn w(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    #[test]
    fn growing_a_string_from_itself_reads_only_its_characters() {
        unsafe {
            let t = w("abc");
            let mut b = SysAllocString(t.as_ptr());
            // Bytes right after the 3 characters and their NUL would be read by a copy of 4096.
            assert_eq!(SysReAllocStringLen(&mut b, b, 4096), 1);
            assert_eq!(SysStringLen(b), 4096);
            let v = std::slice::from_raw_parts(b, 4096);
            assert_eq!(&v[..3], &t[..3]);
            assert!(v[3..].iter().all(|&c| c == 0));
            assert_eq!(SysReAllocStringLen(&mut b, b, 2), 1);
            assert_eq!(std::slice::from_raw_parts(b, 2), &t[..2]);
            assert_eq!(*b.add(2), 0);
            SysFreeString(b);
        }
    }

    #[test]
    fn bstr_lifecycle() {
        unsafe {
            let t = w("héllo");
            let b = SysAllocString(t.as_ptr());
            assert_eq!(SysStringLen(b), 5);
            assert_eq!(SysStringByteLen(b), 10);
            assert_eq!(*b.add(5), 0);
            assert_eq!(std::slice::from_raw_parts(b, 5), &t[..5]);
            let mut p = b;
            assert_eq!(SysReAllocStringLen(&mut p, w("ab").as_ptr(), 2), 1);
            assert_eq!(SysStringLen(p), 2);
            let z = SysAllocStringLen(std::ptr::null(), 3);
            assert_eq!(std::slice::from_raw_parts(z, 3), &[0, 0, 0]);
            SysFreeString(z);
            SysFreeString(p);
            assert_eq!(SysStringLen(std::ptr::null()), 0);
            assert!(SysAllocString(std::ptr::null()).is_null());
        }
    }

    #[test]
    fn variants_copy_and_clear() {
        unsafe {
            let mut a = [0u8; VARIANT_SIZE];
            let mut b = [0xffu8; VARIANT_SIZE];
            VariantInit(a.as_mut_ptr());
            VariantInit(b.as_mut_ptr());
            (a.as_mut_ptr() as *mut u16).write_unaligned(VT_BSTR);
            let s = SysAllocString(w("x").as_ptr());
            a.as_mut_ptr().add(8).cast::<*mut u16>().write_unaligned(s);
            assert_eq!(VariantCopy(b.as_mut_ptr(), a.as_ptr()), 0);
            let copy = b.as_ptr().add(8).cast::<*mut u16>().read_unaligned();
            assert_ne!(copy, s);
            assert_eq!(SysStringLen(copy), 1);
            assert_eq!(
                VariantChangeType(b.as_mut_ptr(), a.as_ptr(), 0, 3),
                DISP_E_TYPEMISMATCH
            );
            assert_eq!(VariantClear(a.as_mut_ptr()), 0);
            assert_eq!(VariantClear(b.as_mut_ptr()), 0);
            assert_eq!((a.as_ptr() as *const u16).read_unaligned(), 0);
        }
    }

    #[test]
    fn ordinals_resolve() {
        assert_eq!(
            lookup_ordinal("OLEAUT32.dll", 2).unwrap().name,
            "SysAllocString"
        );
        assert_eq!(lookup_ordinal("oleaut32", 9).unwrap().name, "VariantClear");
        assert!(lookup_ordinal("oleaut32", 9999).is_none());
        for (_, n) in ORDINALS {
            assert!(crate::lookup("oleaut32", n).is_some(), "{n}");
        }
    }
}
