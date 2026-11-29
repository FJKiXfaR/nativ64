//! `api-ms-win-core-winrt-string`: the `HSTRING` reference-counted string handles.
//!
//! `HSTRING` is opaque to callers: they only pass it to these functions (and, as the one
//! importer, the C++/WinRT runtime in `vccorlib140.dll`, does, to `WindowsGetStringRawBuffer` and
//! `WindowsGetStringLen` and back). The representation is therefore ours, laid out so that a
//! string *reference* fits the caller's `HSTRING_HEADER`: that structure is **24 bytes** on
//! x86-64, which the importer's call site proves — it allocates the header at `rsp+0x20` and the
//! out `HSTRING` at `rsp+0x38` (image offset 0x180019016), zeroing exactly those 32 bytes for the
//! empty case, and it calls `WindowsDeleteString` even on a reference (and on NULL), so both must
//! answer `S_OK` without freeing anything.
//!
//! Layout (24 bytes, shared by owned strings and references; callers never read it):
//! `{ kind: u32, length: u32, data: u64, refs: u32, pad: u32 }`. An owned string is a boxed
//! header + copied UTF-16 data and is refcounted; a reference points at caller memory. `kind` 0
//! is the shared empty string, 1 an owned string, 2 a string reference. NULL is the empty string
//! everywhere except `WindowsCreateStringReference`, whose callers never pass it (they turn a
//! zero length into NULL themselves).

use std::ffi::c_void;

const E_INVALIDARG: i32 = 0x8007_0057_u32 as i32;
const E_POINTER: i32 = 0x8000_4003_u32 as i32;
const S_OK: i32 = 0;

/// `HSTRING_MAX_LENGTH`: the longest string these APIs create, in UTF-16 code units.
const MAX_LENGTH: usize = 0xFFFF_FFFE;

const KIND_EMPTY: u32 = 0;
const KIND_OWNED: u32 = 1;
const KIND_REFERENCE: u32 = 2;
/// Marks a boxed owned string, so `WindowsDeleteString` can tell our objects from garbage.
const OWNED_MAGIC: u64 = 0x6E61_7469_7636_3448; // "nativ64H"

#[repr(C)]
struct Header {
    kind: u32,
    length: u32,
    /// UTF-16 data, as`usize` so the empty-string header can live in a `static`.
    data: usize,
    refs: u32,
    _pad: u32,
}
const _: () = assert!(size_of::<Header>() == 24);

static EMPTY_TEXT: [u16; 1] = [0];
static EMPTY: Header = Header {
    kind: KIND_EMPTY,
    length: 0,
    data: 0,
    refs: 0,
    _pad: 0,
};

#[repr(C)]
struct Owned {
    header: Header,
    magic: u64,
    /// The copied code units; `header.data` points into this.
    data: Vec<u16>,
}

/// The `HSTRING` value of the shared empty string.
fn empty() -> usize {
    &EMPTY as *const Header as usize
}

fn kind(h: usize) -> Option<(u32, u32, usize)> {
    if h == 0 {
        return None;
    }
    // SAFETY: every HSTRING handed out is one of ours or the caller's 24-byte header; read it as
    // a possibly unaligned `Header`.
    let h = unsafe { (h as *const Header).read_unaligned() };
    Some((h.kind, h.length, h.data))
}

/// The code units of `h`; NULL and the empty string are empty.
///
/// # Safety
/// `h` is NULL or a live HSTRING.
unsafe fn units<'a>(h: usize) -> &'a [u16] {
    let Some((kind, length, data)) = kind(h) else {
        return &[];
    };
    if kind > KIND_REFERENCE || data == 0 {
        return &[];
    }
    unsafe { std::slice::from_raw_parts(data as *const u16, length as usize) }
}

/// A new owned `HSTRING` over `data`, one reference.
fn create_owned(data: &[u16]) -> usize {
    let mut boxed = Box::new(Owned {
        header: Header {
            kind: KIND_OWNED,
            length: data.len() as u32,
            data: 0,
            refs: 1,
            _pad: 0,
        },
        magic: OWNED_MAGIC,
        data: data.to_vec(),
    });
    boxed.header.data = boxed.data.as_ptr() as usize;
    Box::into_raw(boxed) as usize
}

/// Records a string reference in the caller's header; the value is the header's address.
///
/// # Safety
/// `header` is 24 writable bytes; `source` is NULL or `length` readable code units.
unsafe fn create_reference(source: *const u16, length: u32, header: *mut c_void) -> usize {
    let h = Header {
        kind: KIND_REFERENCE,
        length,
        data: source as usize,
        refs: 0,
        _pad: 0,
    };
    unsafe { (header as *mut Header).write_unaligned(h) };
    header as usize
}

/// `HRESULT WindowsGetStringLen(HSTRING) -> UINT32` (the length is the return, the HRESULT is the
/// upper bits in the ABI's `LONG` return? No: this function returns `UINT32` directly.)
fn effective(h: usize) -> Option<(u32, usize)> {
    let (kind, length, data) = kind(h)?;
    (kind <= KIND_REFERENCE).then_some((length, data))
}

/// An owned `HSTRING` over these code units, holding one reference for the caller.
pub fn hstring_from_units(units: &[u16]) -> usize {
    if units.is_empty() {
        empty()
    } else {
        create_owned(units)
    }
}

/// The code units of an `HSTRING`; what the other host modules (a class id, a path) need to read.
///
/// # Safety
/// `h` is NULL or a live `HSTRING` handed out by this module.
pub unsafe fn hstring_units<'a>(h: usize) -> &'a [u16] {
    unsafe { units(h) }
}

/// Releases one reference (NULL and string references are no-ops, as on Windows).
pub fn hstring_release(h: usize) {
    let _ = unsafe { WindowsDeleteString(h) };
}

win32! {
    module "api-ms-win-core-winrt-string";

    // `HRESULT WindowsCreateString(PCNZWCH sourceString, UINT32 length, HSTRING *hstring)`.
    Native fn WindowsCreateString(source: *const u16, length: u32, out: *mut usize) -> i32 {
        if out.is_null() {
            return E_POINTER;
        }
        unsafe { *out = 0 };
        if length as usize > MAX_LENGTH {
            return E_INVALIDARG;
        }
        // SAFETY: the caller promises `length` readable code units when the pointer is not NULL.
        let data = if source.is_null() {
            if length != 0 {
                return E_INVALIDARG;
            }
            &[][..]
        } else {
            unsafe { std::slice::from_raw_parts(source, length as usize) }
        };
        if data.is_empty() {
            unsafe { *out = empty() };
            return S_OK;
        }
        unsafe { *out = create_owned(data) };
        S_OK
    }

    // `HRESULT WindowsCreateStringReference(PCNZWCH sourceString, UINT32 length,
    // HSTRING_HEADER *hstringHeader, HSTRING *hstring)`.
    Native fn WindowsCreateStringReference(source: *const u16, length: u32, header: *mut c_void, out: *mut usize) -> i32 {
        if header.is_null() || out.is_null() {
            return E_POINTER;
        }
        unsafe { *out = 0 };
        if length as usize > MAX_LENGTH || (length != 0 && source.is_null()) {
            return E_INVALIDARG;
        }
        if length == 0 {
            // The importer turns an empty length into a NULL HSTRING itself; an empty reference
            // still needs a header here, and the empty marker does the same job.
            unsafe { *out = empty() };
            return S_OK;
        }
        // SAFETY: 24 writable bytes at `header`, `length` readable units at `source`.
        unsafe { *out = create_reference(source, length, header) };
        S_OK
    }

    // `UINT32 WindowsGetStringLen(HSTRING hstring)`: the length in UTF-16 code units (the
    // importer calls it with only the string and reads `eax`, image offset 0x18001c6f9).
    Native fn WindowsGetStringLen(hstring: usize) -> u32 {
        effective(hstring).map_or(0, |(n, _)| n)
    }

    // `HRESULT WindowsGetStringRawBuffer(HSTRING hstring, UINT32 *length) -> PCWSTR`.
    Native fn WindowsGetStringRawBuffer(hstring: usize, length: *mut u32) -> *const u16 {
        let (n, data) = effective(hstring).unwrap_or((0, 0));
        if !length.is_null() {
            unsafe { *length = n };
        }
        if data == 0 {
            return &EMPTY_TEXT as *const u16;
        }
        data as *const u16
    }

    // `HRESULT WindowsDeleteString(HSTRING hstring)`.
    Native fn WindowsDeleteString(hstring: usize) -> i32 {
        if hstring == 0 {
            return S_OK;
        }
        let Some((kind, _, _)) = kind(hstring) else {
            return E_INVALIDARG;
        };
        match kind {
            KIND_EMPTY | KIND_REFERENCE => S_OK,
            KIND_OWNED => {
                // SAFETY: an owned HSTRING is a live boxed `Owned` with at least this reference.
                unsafe {
                    let owned = hstring as *mut Owned;
                    if (*owned).magic != OWNED_MAGIC {
                        return E_INVALIDARG;
                    }
                    let refs = (*owned).header.refs;
                    if refs > 1 {
                        (*owned).header.refs = refs - 1;
                    } else {
                        drop(Box::from_raw(owned));
                    }
                }
                S_OK
            }
            _ => E_INVALIDARG,
        }
    }

    // `HRESULT WindowsDuplicateString(HSTRING string, HSTRING *newString)`.
    Native fn WindowsDuplicateString(hstring: usize, out: *mut usize) -> i32 {
        if out.is_null() {
            return E_POINTER;
        }
        unsafe { *out = 0 };
        if hstring == 0 {
            return S_OK;
        }
        let Some((kind, _, _)) = kind(hstring) else {
            return E_INVALIDARG;
        };
        if kind > KIND_REFERENCE {
            return E_INVALIDARG;
        }
        // SAFETY: a live HSTRING as checked above.
        let copy = unsafe { units(hstring) }.to_vec();
        if copy.is_empty() {
            unsafe { *out = empty() };
        } else {
            unsafe { *out = create_owned(&copy) };
        }
        S_OK
    }

    // `BOOL WindowsIsStringEmpty(HSTRING string)`.
    Native fn WindowsIsStringEmpty(hstring: usize) -> i32 {
        effective(hstring).is_none_or(|(n, _)| n == 0) as i32
    }

    // `HRESULT WindowsStringHasEmbeddedNull(HSTRING string, BOOL *hasEmbedNull)`.
    Native fn WindowsStringHasEmbeddedNull(hstring: usize, out: *mut i32) -> i32 {
        if out.is_null() {
            return E_INVALIDARG;
        }
        // SAFETY: NULL or a live HSTRING.
        let has = unsafe { units(hstring) }.contains(&0);
        unsafe { *out = has as i32 };
        S_OK
    }

    // `HRESULT WindowsCompareStringOrdinal(HSTRING string1, HSTRING string2, INT32 *result)`:
    // ordinal (UTF-16 code unit) comparison, `-1` / `0` / `1`.
    Native fn WindowsCompareStringOrdinal(a: usize, b: usize, result: *mut i32) -> i32 {
        if result.is_null() {
            return E_INVALIDARG;
        }
        // SAFETY: both are NULL or live HSTRINGs.
        let (x, y) = unsafe { (units(a), units(b)) };
        let order = match x.cmp(y) {
            std::cmp::Ordering::Less => -1,
            std::cmp::Ordering::Equal => 0,
            std::cmp::Ordering::Greater => 1,
        };
        unsafe { *result = order };
        S_OK
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn units_of(h: usize) -> Vec<u16> {
        unsafe { units(h).to_vec() }
    }

    #[test]
    fn create_read_and_delete() {
        let text: Vec<u16> = "héllo".encode_utf16().collect();
        let mut h = 0usize;
        unsafe {
            assert_eq!(
                WindowsCreateString(text.as_ptr(), text.len() as u32, &mut h),
                S_OK
            );
            assert_ne!(h, 0);
            let mut n = 99u32;
            let buffer = WindowsGetStringRawBuffer(h, &mut n);
            assert_eq!(n, 5);
            // a created string owns a copy, so the buffer is ours with the same code units
            assert_eq!(std::slice::from_raw_parts(buffer, 5), &text[..]);
            assert_eq!(units_of(h), text);
            assert_eq!(WindowsIsStringEmpty(h), 0);
            assert_eq!(WindowsDeleteString(h), S_OK);
        }
        let mut empty_h = 0usize;
        unsafe {
            assert_eq!(WindowsCreateString(std::ptr::null(), 0, &mut empty_h), S_OK);
            assert_eq!(WindowsIsStringEmpty(empty_h), 1);
            assert_eq!(WindowsGetStringLen(empty_h), 0);
            assert_eq!(WindowsDeleteString(empty_h), S_OK);
        }
    }

    #[test]
    fn references_live_in_the_callers_header() {
        let text: Vec<u16> = "ref".encode_utf16().collect();
        let mut header = [0u64; 3];
        let mut h = 0usize;
        unsafe {
            assert_eq!(
                WindowsCreateStringReference(
                    text.as_ptr(),
                    text.len() as u32,
                    header.as_mut_ptr().cast(),
                    &mut h
                ),
                S_OK
            );
            assert_eq!(h, header.as_mut_ptr() as usize);
            assert_eq!(WindowsGetStringLen(h), 3);
            assert_eq!(
                WindowsGetStringRawBuffer(h, std::ptr::null_mut()),
                text.as_ptr()
            );
            // deleting a reference is a no-op, as the importer expects
            assert_eq!(WindowsDeleteString(h), S_OK);
            assert_eq!(WindowsGetStringLen(h), 3);
        }
    }

    #[test]
    fn duplicate_compares_and_embedded_nulls() {
        let text: Vec<u16> = [b'a' as u16, 0, b'b' as u16].to_vec();
        let mut a = 0usize;
        let mut b = 0usize;
        unsafe {
            assert_eq!(WindowsCreateString(text.as_ptr(), 3, &mut a), S_OK);
            assert_eq!(WindowsDuplicateString(a, &mut b), S_OK);
            assert_ne!(a, b, "a duplicate is its own string");
            assert_eq!(units_of(b), text);
            assert_eq!(WindowsDeleteString(a), S_OK);
            assert_eq!(units_of(b), text, "the duplicate survives the original");
            let mut has = 0i32;
            assert_eq!(WindowsStringHasEmbeddedNull(b, &mut has), S_OK);
            assert_eq!(has, 1);
            let plain: Vec<u16> = "abc".encode_utf16().collect();
            let mut c = 0usize;
            assert_eq!(WindowsCreateString(plain.as_ptr(), 3, &mut c), S_OK);
            assert_eq!(WindowsStringHasEmbeddedNull(c, &mut has), S_OK);
            assert_eq!(has, 0);
            let mut order = 99i32;
            assert_eq!(WindowsCompareStringOrdinal(b, c, &mut order), S_OK);
            assert_eq!(order, -1, "a NUL code unit sorts below 'b'");
            assert_eq!(WindowsCompareStringOrdinal(c, c, &mut order), S_OK);
            assert_eq!(order, 0);
            assert_eq!(WindowsCompareStringOrdinal(c, b, &mut order), S_OK);
            assert_eq!(order, 1);
            // NULL is the empty string
            assert_eq!(WindowsCompareStringOrdinal(0, 0, &mut order), S_OK);
            assert_eq!(order, 0);
            assert_eq!(WindowsCompareStringOrdinal(0, c, &mut order), S_OK);
            assert_eq!(order, -1);
            assert_eq!(WindowsDeleteString(c), S_OK);
            assert_eq!(WindowsDeleteString(b), S_OK);
        }
    }

    #[test]
    fn bad_arguments_are_refused() {
        let text: Vec<u16> = "x".encode_utf16().collect();
        unsafe {
            let mut h = 77usize;
            assert_eq!(
                WindowsCreateString(std::ptr::null(), 1, &mut h),
                E_INVALIDARG
            );
            assert_eq!(h, 0);
            assert_eq!(
                WindowsCreateString(text.as_ptr(), 1, std::ptr::null_mut()),
                E_POINTER
            );
            assert_eq!(
                WindowsCreateStringReference(text.as_ptr(), 1, std::ptr::null_mut(), &mut h),
                E_POINTER
            );
            assert_eq!(
                WindowsCreateStringReference(
                    text.as_ptr(),
                    1,
                    (&mut h as *mut usize).cast(),
                    std::ptr::null_mut()
                ),
                E_POINTER
            );
            assert_eq!(
                WindowsCreateStringReference(
                    std::ptr::null(),
                    1,
                    (&mut h as *mut usize).cast(),
                    &mut h
                ),
                E_INVALIDARG
            );
            assert_eq!(
                WindowsCreateString(text.as_ptr(), u32::MAX, &mut h),
                E_INVALIDARG
            );
            assert_eq!(WindowsDeleteString(0), S_OK);
            // an unknown kind in a real header is refused instead of freed
            let mut bogus = [0u64; 3];
            bogus.as_mut_ptr().cast::<u32>().write_unaligned(9);
            assert_eq!(
                WindowsDeleteString(bogus.as_mut_ptr() as usize),
                E_INVALIDARG
            );
        }
    }
}
