//! `oleaut32`: the BSTR allocation the C++/WinRT runtime uses.
//!
//! `vccorlib140.dll` imports exactly two entries here, both by ordinal: #4 and #6. Their call
//! sites fix which is which: the one at image offset 0x180019330 walks a structure and calls the
//! function on each of five BSTR fields in a row (SysFreeString), and the one at 0x180019266 calls
//! the other with a UTF-16 buffer and its length (SysAllocStringLen). The same mapping is the
//! published OLEAUT32 ordinal table (#4 SysFreeString, #5 SysStringLen, #6 SysAllocStringLen).
//!
//! A BSTR is a pointer past a 4-byte byte-count prefix: the code units follow, NUL-terminated.
//! `SysAllocStringLen` copies `len` units (a NULL source is only allowed for length 0, which is
//! the empty string), `SysFreeString` frees the base pointer (NULL is a no-op), and `SysStringLen`
//! answers the prefix in code units.

/// The ordinals `vccorlib140.dll` binds, and the two neighbours this module also exports.
pub static ORDINALS: &[(u16, &str)] = &[
    (2, "SysAllocString"),
    (4, "SysFreeString"),
    (5, "SysStringLen"),
    (6, "SysAllocStringLen"),
];

/// The byte count Win32 keeps in the four bytes before a BSTR pointer.
const PREFIX: usize = size_of::<u32>();

/// A BSTR over these code units, NUL-terminated; NULL when the allocation fails.
pub fn alloc_bstr(units: &[u16]) -> *mut u16 {
    let bytes = (units.len() + 1) * size_of::<u16>();
    let base = unsafe { libc::malloc(PREFIX + bytes) };
    if base.is_null() {
        return std::ptr::null_mut();
    }
    // SAFETY: the allocation is PREFIX + bytes and 4-byte aligned by malloc.
    unsafe {
        (base as *mut u32).write_unaligned(std::mem::size_of_val(units) as u32);
        let data = base.cast::<u8>().add(PREFIX).cast::<u16>();
        std::ptr::copy_nonoverlapping(units.as_ptr(), data, units.len());
        *data.add(units.len()) = 0;
        data
    }
}

/// Releases a BSTR (NULL is a no-op, as on Windows).
pub fn free_bstr(b: *mut u16) {
    if b.is_null() {
        return;
    }
    // SAFETY: the pointer came from `alloc_bstr` (or an equivalent 4-byte-prefixed allocation).
    unsafe { libc::free(b.cast::<u8>().sub(PREFIX).cast()) };
}

/// The length of a BSTR in code units (NULL is empty).
pub fn bstr_len(b: *const u16) -> u32 {
    if b.is_null() {
        return 0;
    }
    // SAFETY: the four bytes before a BSTR hold its byte count.
    (unsafe { (b.cast::<u8>().sub(PREFIX).cast::<u32>()).read_unaligned() })
        / size_of::<u16>() as u32
}

/// The code units of a BSTR.
///
/// # Safety
/// `b` is NULL or a live BSTR.
pub unsafe fn bstr_units<'a>(b: *const u16) -> &'a [u16] {
    let n = bstr_len(b) as usize;
    if n == 0 {
        return &[];
    }
    unsafe { std::slice::from_raw_parts(b, n) }
}

win32! {
    module "oleaut32";

    // BSTR SysAllocStringLen(const OLECHAR *strIn, UINT ui): copies `ui` code units.
    Native fn SysAllocStringLen(str_in: *const u16, ui: u32) -> *mut u16 {
        if str_in.is_null() {
            if ui != 0 {
                return std::ptr::null_mut();
            }
            return alloc_bstr(&[]);
        }
        // SAFETY: the caller promises `ui` readable code units.
        let units = unsafe { std::slice::from_raw_parts(str_in, ui as usize) };
        alloc_bstr(units)
    }
    // void SysFreeString(BSTR bstrString)
    Native fn SysFreeString(bstr: *mut u16) {
        free_bstr(bstr);
    }
    // UINT SysStringLen(BSTR pbstr)
    Native fn SysStringLen(bstr: *const u16) -> u32 {
        bstr_len(bstr)
    }
    // BSTR SysAllocString(const OLECHAR *psz): copies the NUL-terminated string.
    Native fn SysAllocString(psz: *const u16) -> *mut u16 {
        if psz.is_null() {
            return alloc_bstr(&[]);
        }
        let mut n = 0usize;
        // SAFETY: the caller passes a NUL-terminated string.
        while unsafe { *psz.add(n) } != 0 {
            n += 1;
        }
        // SAFETY: n code units were just scanned.
        alloc_bstr(unsafe { std::slice::from_raw_parts(psz, n) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lookup_ordinal;

    #[test]
    fn bstr_round_trip() {
        unsafe {
            let units: Vec<u16> = "héllo".encode_utf16().collect();
            let b = SysAllocStringLen(units.as_ptr(), units.len() as u32);
            assert!(!b.is_null());
            assert_eq!(SysStringLen(b), units.len() as u32);
            assert_eq!(bstr_units(b), &units[..]);
            // the NUL terminator is there, as Win32 promises
            assert_eq!(*b.add(units.len()), 0);
            SysFreeString(b);
            SysFreeString(std::ptr::null_mut()); // no-op
                                                 // the empty string is a valid BSTR, also from a NULL source with length 0
            let empty = SysAllocStringLen(std::ptr::null(), 0);
            assert!(!empty.is_null());
            assert_eq!(SysStringLen(empty), 0);
            SysFreeString(empty);
            // invalid: a NULL source with a non-zero length
            assert!(SysAllocStringLen(std::ptr::null(), 3).is_null());
            assert_eq!(SysStringLen(std::ptr::null()), 0);
        }
    }

    #[test]
    fn nul_terminated_allocation_and_ordinals() {
        unsafe {
            let text: Vec<u16> = "abc\0def\0".encode_utf16().collect();
            let b = SysAllocString(text.as_ptr());
            assert!(!b.is_null());
            assert_eq!(SysStringLen(b), 3, "the string ends at the first NUL");
            assert_eq!(bstr_units(b), &[b'a' as u16, b'b' as u16, b'c' as u16]);
            SysFreeString(b);
            // the two ordinals vccorlib binds, and their neighbours
            assert_eq!(lookup_ordinal("oleaut32", 4).unwrap().name, "SysFreeString");
            assert_eq!(
                lookup_ordinal("oleaut32", 6).unwrap().name,
                "SysAllocStringLen"
            );
            assert_eq!(lookup_ordinal("oleaut32", 5).unwrap().name, "SysStringLen");
            assert!(lookup_ordinal("oleaut32", 7).is_none());
        }
    }
}
