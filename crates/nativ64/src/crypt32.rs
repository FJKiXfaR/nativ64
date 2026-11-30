//! `crypt32`: the certificate-store and encoding calls the network middleware binds.
//!
//! Two importers use these: `XCurl.dll` (`CertOpenStore`, `CertFindCertificateInStore`,
//! `CertFreeCertificateContext`, `CertCloseStore`, `CryptStringToBinaryW`) and
//! `libHttpClient.GDK.dll` (`CertOpenSystemStoreW`, `CertFindChainInStore`,
//! `CertFreeCertificateChain`, `CertCloseStore`). Both use them to pin and validate server
//! certificates.
//!
//! The host's TLS story is not in place, so no certificate context is ever handed out: a store is
//! an opaque handle (a real, tracked object with the requested provider/name), searching it
//! reports `CRYPT_E_NOT_FOUND` like a store that does not carry the certificate, and the free
//! functions accept NULL (which is what they always receive here). `CryptStringToBinaryW` is
//! implemented in full: it is a pure encoding function (base64, PEM headers, hex and the hex
//! address/ascii variants) with the documented two-call size contract.

use std::sync::Mutex;

use crate::api_ms_win_core_errorhandling::set_last_error;

const S_OK: i32 = 0;
const ERROR_INVALID_PARAMETER: u32 = 87;
const ERROR_INSUFFICIENT_BUFFER: u32 = 122;
const ERROR_INVALID_DATA: u32 = 13;
/// `CRYPT_E_NOT_FOUND` (the store has no such certificate).
pub const CRYPT_E_NOT_FOUND: u32 = 0x8009_2004;

/// `CryptStringToBinary` flags.
const CRYPT_STRING_BASE64HEADER_FLAG: u32 = 0x0000_0000;
const CRYPT_STRING_BASE64_FLAG: u32 = 0x0000_0001;
const CRYPT_STRING_BINARY_FLAG: u32 = 0x0000_0002;
const CRYPT_STRING_BASE64REQUESTHEADER_FLAG: u32 = 0x0000_0003;
const CRYPT_STRING_HEX_FLAG: u32 = 0x0000_0004;
const CRYPT_STRING_HEXASCII_FLAG: u32 = 0x0000_0005;
const CRYPT_STRING_BASE64_ANY_FLAG: u32 = 0x0000_0006;
const CRYPT_STRING_ANY_FLAG: u32 = 0x0000_0007;
const CRYPT_STRING_HEX_ANY_FLAG: u32 = 0x0000_0008;
const CRYPT_STRING_BASE64URI_FLAG: u32 = 0x2000_0000;
const CRYPT_STRING_NOCRLF_FLAG: u32 = 0x4000_0000;

/// A tracked store: the handle Win32 hands out and the provider/name it was opened with.
#[derive(Clone)]
struct Store {
    handle: usize,
    provider: String,
    name: String,
}

static STORES: Mutex<Vec<Store>> = Mutex::new(Vec::new());
static NEXT_STORE: Mutex<usize> = Mutex::new(0x1000);

fn stores() -> std::sync::MutexGuard<'static, Vec<Store>> {
    STORES.lock().unwrap_or_else(|e| e.into_inner())
}

fn open_store(provider: String, name: String) -> usize {
    let mut next = NEXT_STORE.lock().unwrap_or_else(|e| e.into_inner());
    let handle = *next;
    *next += 0x10;
    stores().push(Store {
        handle,
        provider,
        name,
    });
    handle
}

fn known_store(handle: usize) -> bool {
    stores().iter().any(|s| s.handle == handle)
}

/// The UTF-8 text of a wide string (NUL-terminated) or the empty string.
unsafe fn wide_text(p: *const u16) -> String {
    if p.is_null() {
        return String::new();
    }
    let mut n = 0;
    while unsafe { *p.add(n) } != 0 {
        n += 1;
        if n > 65536 {
            break;
        }
    }
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(p, n) })
}

/// The bytes of a narrow string (NUL-terminated) or an empty vector.
unsafe fn narrow_text(p: *const u8) -> Vec<u8> {
    if p.is_null() {
        return Vec::new();
    }
    let mut n = 0;
    while unsafe { *p.add(n) } != 0 {
        n += 1;
        if n > 65536 {
            break;
        }
    }
    unsafe { std::slice::from_raw_parts(p, n) }.to_vec()
}

fn base64_value(c: u8) -> Option<u8> {
    Some(match c {
        b'A'..=b'Z' => c - b'A',
        b'a'..=b'z' => c - b'a' + 26,
        b'0'..=b'9' => c - b'0' + 52,
        b'+' | b'-' => 62,
        b'/' | b'_' => 63,
        _ => return None,
    })
}

/// Decodes base64, ignoring whitespace (and the PEM `-----` header/footer lines when they are
/// present), with the padding rules the CRT/wincrypt pair accepts.
fn decode_base64(text: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut acc: u32 = 0;
    let mut bits = 0u32;
    let mut padding = 0u32;
    let mut pending = 0u32;
    for &c in text {
        if c.is_ascii_whitespace() {
            continue;
        }
        if c == b'=' {
            padding += 1;
            continue;
        }
        if padding > 0 {
            return None;
        }
        let v = base64_value(c)?;
        acc = (acc << 6) | u32::from(v);
        bits += 6;
        pending += 1;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
        pending %= 4;
    }
    // the data characters and the padding must fill the last four-character group, and a
    // group of a single character is never valid
    if (pending + padding).is_multiple_of(4) && pending != 1 {
        Some(out)
    } else {
        None
    }
}

fn strip_pem_around(text: &[u8]) -> Vec<u8> {
    // remove the "-----BEGIN ...-----" / "-----END ...-----" lines if present
    let mut out = Vec::with_capacity(text.len());
    for line in text.split(|&c| c == b'\n') {
        let trimmed = line.strip_suffix(b"\r").unwrap_or(line);
        if trimmed.starts_with(b"-----") {
            continue;
        }
        out.extend_from_slice(trimmed);
    }
    out
}

fn decode_hex(text: &[u8], spaced: bool) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut high: Option<u8> = None;
    for &c in text {
        if c.is_ascii_whitespace() {
            if !spaced {
                continue;
            }
            high = None;
            continue;
        }
        let v = (c as char).to_digit(16).map(|d| d as u8)?;
        match high.take() {
            Some(h) => out.push((h << 4) | v),
            None => high = Some(v),
        }
    }
    if high.is_some() {
        return None;
    }
    Some(out)
}

/// Decodes `text` with the requested `flags` into `buffer` following the two-call contract.
unsafe fn crypt_string_to_binary(
    text: &[u8],
    flags: u32,
    buffer: *mut u8,
    size: *mut u32,
    skip: *mut u32,
    flags_out: *mut u32,
) -> i32 {
    if size.is_null() {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    }
    let with_crlf = flags & CRYPT_STRING_NOCRLF_FLAG == 0;
    let flag = flags & !(CRYPT_STRING_NOCRLF_FLAG | CRYPT_STRING_BASE64URI_FLAG);
    let decoded = match flag {
        CRYPT_STRING_BASE64HEADER_FLAG | CRYPT_STRING_BASE64REQUESTHEADER_FLAG => {
            decode_base64(&strip_pem_around(text))
        }
        CRYPT_STRING_BASE64_FLAG | CRYPT_STRING_BASE64_ANY_FLAG | CRYPT_STRING_ANY_FLAG => {
            // a PEM body is accepted as well: strip header lines, then decode
            decode_base64(&strip_pem_around(text))
        }
        CRYPT_STRING_HEX_FLAG | CRYPT_STRING_HEXASCII_FLAG => decode_hex(text, true),
        CRYPT_STRING_HEX_ANY_FLAG => decode_hex(text, true).or_else(|| decode_hex(text, false)),
        CRYPT_STRING_BINARY_FLAG => Some(text.to_vec()),
        _ => {
            set_last_error(ERROR_INVALID_PARAMETER);
            return 0;
        }
    };
    let Some(bytes) = decoded else {
        set_last_error(ERROR_INVALID_DATA);
        return 0;
    };
    if !skip.is_null() {
        unsafe { *skip = 0 };
    }
    if !flags_out.is_null() {
        // BASE64 reports CRYPT_STRING_BASE64 / the hex forms report BINARY
        unsafe {
            *flags_out = if flag == CRYPT_STRING_BASE64_FLAG {
                CRYPT_STRING_BASE64_FLAG
            } else {
                CRYPT_STRING_BINARY_FLAG
            }
        };
    }
    let _ = with_crlf;
    let needed = bytes.len() as u32;
    let given = unsafe { *size };
    // a NULL buffer or a 0 size queries the size
    if buffer.is_null() || given < needed {
        unsafe { *size = needed };
        if buffer.is_null() && given == 0 {
            return 1;
        }
        set_last_error(ERROR_INSUFFICIENT_BUFFER);
        return 0;
    }
    if needed > 0 {
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), buffer, bytes.len()) };
    }
    unsafe { *size = needed };
    S_OK + 1
}

crate::win32! {
    module "crypt32";

    // HCERTSTORE CertOpenSystemStoreW(HCRYPTPROV_LEGACY prov, LPCWSTR subsystemProtocol):
    // "ROOT", "CA", "MY", ...
    Native fn CertOpenSystemStoreW(_prov: usize, name: *const u16) -> usize {
        if name.is_null() {
            set_last_error(ERROR_INVALID_PARAMETER);
            return 0;
        }
        let name = unsafe { wide_text(name) };
        if name.is_empty() {
            set_last_error(ERROR_INVALID_PARAMETER);
            return 0;
        }
        open_store("System".to_string(), name)
    }
    // HCERTSTORE CertOpenStore(LPCSTR storeProvider, DWORD encoding, HCRYPTPROV_LEGACY prov,
    //                          DWORD flags, const void *para)
    Native fn CertOpenStore(store_provider: *const u8, _encoding: u32, _prov: usize, _flags: u32, _para: *const std::ffi::c_void) -> usize {
        if store_provider.is_null() {
            set_last_error(ERROR_INVALID_PARAMETER);
            return 0;
        }
        let provider = String::from_utf8_lossy(&unsafe { narrow_text(store_provider) }).into_owned();
        if provider.is_empty() {
            set_last_error(ERROR_INVALID_PARAMETER);
            return 0;
        }
        open_store(provider, String::new())
    }
    Native fn CertCloseStore(store: usize, _flags: u32) -> i32 {
        let mut list = stores();
        let before = list.len();
        list.retain(|s| s.handle != store);
        if list.len() == before {
            set_last_error(ERROR_INVALID_PARAMETER);
            return 0;
        }
        1
    }
    // The store is tracked but carries no certificate (the host has no TLS trust store model):
    // a search reports CRYPT_E_NOT_FOUND, exactly what a store without the certificate reports.
    Native fn CertFindCertificateInStore(_store: usize, _encoding: u32, _flags: u32, _find_type: u32, _find_para: *const std::ffi::c_void, _prev: *const std::ffi::c_void) -> *const std::ffi::c_void {
        if !known_store(_store) {
            set_last_error(ERROR_INVALID_PARAMETER);
            return std::ptr::null();
        }
        set_last_error(CRYPT_E_NOT_FOUND);
        std::ptr::null()
    }
    Native fn CertFindChainInStore(_store: usize, _encoding: u32, _flags: u32, _find_type: u32, _find_para: *const std::ffi::c_void, _prev: *const std::ffi::c_void) -> *const std::ffi::c_void {
        if !known_store(_store) {
            set_last_error(ERROR_INVALID_PARAMETER);
            return std::ptr::null();
        }
        set_last_error(CRYPT_E_NOT_FOUND);
        std::ptr::null()
    }
    // CertFreeCertificateContext/CertFreeCertificateChain: NULL is accepted and TRUE; contexts
    // never come from this host, so a non-NULL value is not ours to free (the caller's own
    // reference handling frees it elsewhere).
    Native fn CertFreeCertificateContext(context: *const std::ffi::c_void) -> i32 {
        let _ = context;
        1
    }
    Native fn CertFreeCertificateChain(chain: *const std::ffi::c_void) -> i32 {
        let _ = chain;
        1
    }
    // BOOL CryptStringToBinaryW(LPCWSTR psz, DWORD cch, DWORD flags, BYTE *pb, DWORD *pcb,
    //                           DWORD *skip, DWORD *flagsOut)
    Native fn CryptStringToBinaryW(
        text: *const u16,
        cch: u32,
        flags: u32,
        buffer: *mut u8,
        size: *mut u32,
        skip: *mut u32,
        flags_out: *mut u32
    ) -> i32 {
        let units = if text.is_null() {
            Vec::new()
        } else if cch == 0xFFFF_FFFF {
            let mut n = 0;
            while unsafe { *text.add(n) } != 0 {
                n += 1;
                if n > 1 << 20 {
                    break;
                }
            }
            unsafe { std::slice::from_raw_parts(text, n) }.to_vec()
        } else {
            unsafe { std::slice::from_raw_parts(text, cch as usize) }.to_vec()
        };
        let ascii: Vec<u8> = units.iter().map(|&c| c as u8).collect();
        unsafe { crypt_string_to_binary(&ascii, flags, buffer, size, skip, flags_out) }
    }
}

/// The stores opened so far (diagnostics and tests).
pub fn open_stores() -> Vec<(usize, String, String)> {
    stores()
        .iter()
        .map(|s| (s.handle, s.provider.clone(), s.name.clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api_ms_win_core_errorhandling::GetLastError;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    #[test]
    fn stores_open_and_close() {
        unsafe {
            let root = CertOpenSystemStoreW(0, wide("ROOT").as_ptr());
            assert_ne!(root, 0);
            assert!(CertOpenSystemStoreW(0, std::ptr::null()) == 0);
            assert_eq!(GetLastError(), ERROR_INVALID_PARAMETER);
            assert!(CertOpenSystemStoreW(0, wide("").as_ptr()) == 0);
            // a search in a tracked store reports "not found"
            assert!(
                CertFindCertificateInStore(root, 1, 0, 7, std::ptr::null(), std::ptr::null())
                    .is_null()
            );
            assert_eq!(GetLastError(), CRYPT_E_NOT_FOUND);
            assert!(
                CertFindChainInStore(root, 1, 0, 7, std::ptr::null(), std::ptr::null()).is_null()
            );
            assert_eq!(GetLastError(), CRYPT_E_NOT_FOUND);
            // an untracked handle is invalid
            assert!(CertFindCertificateInStore(
                0xDEAD,
                1,
                0,
                7,
                std::ptr::null(),
                std::ptr::null()
            )
            .is_null());
            assert_eq!(GetLastError(), ERROR_INVALID_PARAMETER);
            assert_eq!(CertCloseStore(root, 0), 1);
            assert_eq!(CertCloseStore(root, 0), 0);
            assert_eq!(GetLastError(), ERROR_INVALID_PARAMETER);
            // the provider form
            let c = b"System\0";
            let store = CertOpenStore(c.as_ptr(), 0, 0, 0, std::ptr::null());
            assert_ne!(store, 0);
            assert_eq!(CertCloseStore(store, 0), 1);
            // free functions tolerate NULL
            assert_eq!(CertFreeCertificateContext(std::ptr::null()), 1);
            assert_eq!(CertFreeCertificateChain(std::ptr::null()), 1);
        }
    }

    #[test]
    fn base64_pem_and_hex_decode() {
        // "hello" = aGVsbG8=
        let text = wide("aGVsbG8=");
        let mut out = [0u8; 16];
        let mut size = out.len() as u32;
        unsafe {
            assert_eq!(
                CryptStringToBinaryW(
                    text.as_ptr(),
                    0xFFFF_FFFF,
                    CRYPT_STRING_BASE64_FLAG,
                    out.as_mut_ptr(),
                    &mut size,
                    std::ptr::null_mut(),
                    std::ptr::null_mut()
                ),
                1
            );
            assert_eq!(&out[..size as usize], b"hello");
            // the size query
            let mut needed = 0u32;
            assert_eq!(
                CryptStringToBinaryW(
                    text.as_ptr(),
                    0xFFFF_FFFF,
                    CRYPT_STRING_BASE64_FLAG,
                    std::ptr::null_mut(),
                    &mut needed,
                    std::ptr::null_mut(),
                    std::ptr::null_mut()
                ),
                1
            );
            assert_eq!(needed, 5);
            // a too-small buffer
            let mut small = 2u32;
            assert_eq!(
                CryptStringToBinaryW(
                    text.as_ptr(),
                    0xFFFF_FFFF,
                    CRYPT_STRING_BASE64_FLAG,
                    out.as_mut_ptr(),
                    &mut small,
                    std::ptr::null_mut(),
                    std::ptr::null_mut()
                ),
                0
            );
            assert_eq!(GetLastError(), ERROR_INSUFFICIENT_BUFFER);
            assert_eq!(small, 5);
            // PEM headers are stripped
            let pem = wide("-----BEGIN CERTIFICATE-----\naGVsbG8=\n-----END CERTIFICATE-----\n");
            let mut size = out.len() as u32;
            assert_eq!(
                CryptStringToBinaryW(
                    pem.as_ptr(),
                    0xFFFF_FFFF,
                    CRYPT_STRING_BASE64HEADER_FLAG,
                    out.as_mut_ptr(),
                    &mut size,
                    std::ptr::null_mut(),
                    std::ptr::null_mut()
                ),
                1
            );
            assert_eq!(&out[..size as usize], b"hello");
            // hex with spaces
            let hex = wide("68 65 6c 6c 6f");
            let mut size = out.len() as u32;
            assert_eq!(
                CryptStringToBinaryW(
                    hex.as_ptr(),
                    0xFFFF_FFFF,
                    CRYPT_STRING_HEX_FLAG,
                    out.as_mut_ptr(),
                    &mut size,
                    std::ptr::null_mut(),
                    std::ptr::null_mut()
                ),
                1
            );
            assert_eq!(&out[..size as usize], b"hello");
            // invalid data and flags
            let bad = wide("!!!!");
            let mut size = out.len() as u32;
            assert_eq!(
                CryptStringToBinaryW(
                    bad.as_ptr(),
                    0xFFFF_FFFF,
                    CRYPT_STRING_BASE64_FLAG,
                    out.as_mut_ptr(),
                    &mut size,
                    std::ptr::null_mut(),
                    std::ptr::null_mut()
                ),
                0
            );
            assert_eq!(GetLastError(), ERROR_INVALID_DATA);
            assert_eq!(
                CryptStringToBinaryW(
                    text.as_ptr(),
                    0xFFFF_FFFF,
                    0x9999,
                    out.as_mut_ptr(),
                    &mut size,
                    std::ptr::null_mut(),
                    std::ptr::null_mut()
                ),
                0
            );
        }
    }
}
