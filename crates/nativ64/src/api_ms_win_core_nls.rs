//! National language support of `kernel32`: code pages, character classification, case mapping,
//! string comparison and locale data.
//!
//! The process runs with the American English locale of [`crate::api_ms_win_core_localization`]
//! (LCID 0x0409). The ANSI code page is 1252 and the OEM code page 437. Only these code pages
//! plus UTF-8 (65001), US-ASCII (20127) and ISO 8859-1 (28591) are "installed".
//!
//! Limits: case mapping is per UTF-16 unit and one-to-one (a unit whose mapping is longer, or
//! outside the BMP, maps to itself); string comparison is by code unit after the optional case
//! fold, not by the linguistic collation of Windows (so it orders `a` < `B` only with
//! `NORM_IGNORECASE` / `LINGUISTIC_IGNORECASE`, and sorts accents after `z`). Sort keys and
//! the other `LCMAP_*` transforms (full width, kana, Chinese variants) are not produced: those
//! flags fail with `ERROR_INVALID_FLAGS`. Locale data covers the common numeric, name and
//! currency fields; any other `LCTYPE` fails with `ERROR_INVALID_FLAGS`.

use crate::api_ms_win_core_errorhandling::set_last_error;
use crate::api_ms_win_core_localization::{DEFAULT_LCID, DEFAULT_LOCALE_NAME};
use std::ffi::c_void;

const ERROR_INSUFFICIENT_BUFFER: u32 = 122;
const ERROR_INVALID_FLAGS: u32 = 1004;
const ERROR_INVALID_PARAMETER: u32 = 87;

const ACP: u32 = 1252;
const OEMCP: u32 = 437;

const LCMAP_LOWERCASE: u32 = 0x100;
const LCMAP_UPPERCASE: u32 = 0x200;
const LCMAP_LINGUISTIC_CASING: u32 = 0x0100_0000;
const LCMAP_BYTEREV: u32 = 0x800;
const LOCALE_RETURN_NUMBER: u32 = 0x2000_0000;
const LOCALE_NOUSEROVERRIDE: u32 = 0x8000_0000;
const NORM_IGNORECASE: u32 = 1;
const LINGUISTIC_IGNORECASE: u32 = 0x10;

const CT_CTYPE1: u32 = 1;
const C1_UPPER: u16 = 0x1;
const C1_LOWER: u16 = 0x2;
const C1_DIGIT: u16 = 0x4;
const C1_SPACE: u16 = 0x8;
const C1_PUNCT: u16 = 0x10;
const C1_CNTRL: u16 = 0x20;
const C1_BLANK: u16 = 0x40;
const C1_XDIGIT: u16 = 0x80;
const C1_ALPHA: u16 = 0x100;

fn valid_code_page(cp: u32) -> bool {
    matches!(cp, 0 | 1 | 2 | 3 | 437 | 1252 | 20127 | 28591 | 65001)
}

/// `CT_CTYPE1` bits of one UTF-16 unit.
fn ctype1(u: u16) -> u16 {
    let Some(c) = char::from_u32(u as u32) else {
        return 0;
    };
    let mut t = 0;
    if c.is_alphabetic() {
        t |= C1_ALPHA;
    }
    if c.is_uppercase() {
        t |= C1_UPPER;
    }
    if c.is_lowercase() {
        t |= C1_LOWER;
    }
    if c.is_ascii_digit() {
        t |= C1_DIGIT;
    }
    if c.is_ascii_hexdigit() {
        t |= C1_XDIGIT;
    }
    if c.is_whitespace() {
        t |= C1_SPACE;
    }
    if c == ' ' || c == '\t' || c == '\u{a0}' {
        t |= C1_BLANK;
    }
    if c.is_control() {
        t |= C1_CNTRL;
    }
    if c.is_ascii_punctuation()
        || (!c.is_ascii() && !c.is_alphanumeric() && !c.is_whitespace() && !c.is_control())
    {
        t |= C1_PUNCT;
    }
    t
}

fn map_unit(u: u16, flags: u32) -> u16 {
    let Some(c) = char::from_u32(u as u32) else {
        return u;
    };
    let mapped = if flags & LCMAP_UPPERCASE != 0 {
        let mut it = c.to_uppercase();
        (it.len() == 1).then(|| it.next()).flatten()
    } else if flags & LCMAP_LOWERCASE != 0 {
        let mut it = c.to_lowercase();
        (it.len() == 1).then(|| it.next()).flatten()
    } else {
        None
    };
    match mapped {
        Some(m) if (m as u32) <= 0xffff => m as u16,
        _ => u,
    }
}

/// The `len` units at `p`, or up to the NUL when `len` is negative.
unsafe fn units<'a>(p: *const u16, len: i32) -> &'a [u16] {
    if p.is_null() {
        return &[];
    }
    let n = if len < 0 {
        let mut n = 0;
        while p.add(n).read_unaligned() != 0 {
            n += 1;
        }
        n
    } else {
        len as usize
    };
    std::slice::from_raw_parts(p, n)
}

unsafe fn lc_map(flags: u32, src: *const u16, src_len: i32, dst: *mut u16, dst_len: i32) -> i32 {
    if src.is_null() || src_len == 0 || dst_len < 0 || (dst_len > 0 && dst.is_null()) {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    }
    let case = LCMAP_LOWERCASE | LCMAP_UPPERCASE;
    if flags & !(case | LCMAP_LINGUISTIC_CASING | LCMAP_BYTEREV) != 0
        || flags & case == case
        || (flags & LCMAP_BYTEREV != 0 && flags & case != 0)
    {
        set_last_error(ERROR_INVALID_FLAGS);
        return 0;
    }
    let s = units(src, src_len);
    // A negative length counts the NUL too, and the output gets it.
    let total = if src_len < 0 { s.len() + 1 } else { s.len() };
    if dst_len == 0 {
        return total as i32;
    }
    if (dst_len as usize) < total {
        set_last_error(ERROR_INSUFFICIENT_BUFFER);
        return 0;
    }
    for (i, &u) in s.iter().enumerate() {
        let v = if flags & LCMAP_BYTEREV != 0 {
            u.swap_bytes()
        } else {
            map_unit(u, flags)
        };
        dst.add(i).write_unaligned(v);
    }
    if total > s.len() {
        dst.add(s.len()).write_unaligned(0);
    }
    total as i32
}

/// 1 less, 2 equal, 3 greater (`CSTR_*`).
fn compare(a: &[u16], b: &[u16], ignore_case: bool) -> i32 {
    let fold = |u: u16| {
        if ignore_case {
            map_unit(u, LCMAP_UPPERCASE)
        } else {
            u
        }
    };
    let ord = a.iter().map(|&u| fold(u)).cmp(b.iter().map(|&u| fold(u)));
    match ord {
        std::cmp::Ordering::Less => 1,
        std::cmp::Ordering::Equal => 2,
        std::cmp::Ordering::Greater => 3,
    }
}

unsafe fn compare_strings(flags: u32, s1: *const u16, l1: i32, s2: *const u16, l2: i32) -> i32 {
    if s1.is_null() || s2.is_null() {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    }
    compare(
        units(s1, l1),
        units(s2, l2),
        flags & (NORM_IGNORECASE | LINGUISTIC_IGNORECASE) != 0,
    )
}

/// The text of one locale field, or `None` for an unsupported `LCTYPE`.
fn locale_field(lctype: u32) -> Option<String> {
    Some(
        match lctype & !(LOCALE_RETURN_NUMBER | LOCALE_NOUSEROVERRIDE) {
            0x01 => "0409".into(),                          // LOCALE_ILANGUAGE
            0x02 => "English (United States)".into(),       // LOCALE_SLANGUAGE
            0x03 => "ENU".into(),                           // LOCALE_SABBREVLANGNAME
            0x04 | 0x1001 => "English".into(), // LOCALE_SNATIVELANGNAME / SENGLISHLANGUAGENAME
            0x05 => "1".into(),                // LOCALE_ICOUNTRY
            0x06 | 0x08 | 0x1002 => "United States".into(), // LOCALE_SCOUNTRY / SNATIVECTRYNAME / SENGLISHCOUNTRYNAME
            0x07 => "USA".into(),                           // LOCALE_SABBREVCTRYNAME
            0x0b => OEMCP.to_string(),                      // LOCALE_IDEFAULTCODEPAGE
            0x0c => ",".into(),                             // LOCALE_SLIST
            0x0d => "1".into(),                             // LOCALE_IMEASURE (US customary)
            0x0e => ".".into(),                             // LOCALE_SDECIMAL
            0x0f => ",".into(),                             // LOCALE_STHOUSAND
            0x10 => "3;0".into(),                           // LOCALE_SGROUPING
            0x11 => "2".into(),                             // LOCALE_IDIGITS
            0x12 => "1".into(),                             // LOCALE_ILZERO
            0x14 => "$".into(),                             // LOCALE_SCURRENCY
            0x15 => "USD".into(),                           // LOCALE_SINTLSYMBOL
            0x16 => ".".into(),                             // LOCALE_SMONDECIMALSEP
            0x17 => ",".into(),                             // LOCALE_SMONTHOUSANDSEP
            0x18 => "3;0".into(),                           // LOCALE_SMONGROUPING
            0x19 => "2".into(),                             // LOCALE_ICURRDIGITS
            0x1d => "/".into(),                             // LOCALE_SDATE
            0x1e => ":".into(),                             // LOCALE_STIME
            0x1f => "M/d/yyyy".into(),                      // LOCALE_SSHORTDATE
            0x20 => "dddd, MMMM d, yyyy".into(),            // LOCALE_SLONGDATE
            0x1003 => "h:mm:ss tt".into(),                  // LOCALE_STIMEFORMAT
            0x1004 => ACP.to_string(),                      // LOCALE_IDEFAULTANSICODEPAGE
            0x50 => "".into(),                              // LOCALE_SPOSITIVESIGN
            0x51 => "-".into(),                             // LOCALE_SNEGATIVESIGN
            0x59 => "en".into(),                            // LOCALE_SISO639LANGNAME
            0x5a => "US".into(),                            // LOCALE_SISO3166CTRYNAME
            0x5c => DEFAULT_LOCALE_NAME.into(),             // LOCALE_SNAME
            _ => return None,
        },
    )
}

unsafe fn locale_info(lctype: u32, buf: *mut u16, len: i32, number_out: bool) -> i32 {
    let Some(text) = locale_field(lctype) else {
        set_last_error(ERROR_INVALID_FLAGS);
        return 0;
    };
    if lctype & LOCALE_RETURN_NUMBER != 0 {
        // `LOCALE_ILANGUAGE` is the language id as four hex digits; the other numbers are decimal.
        let radix = if lctype & !(LOCALE_RETURN_NUMBER | LOCALE_NOUSEROVERRIDE) == 0x01 {
            16
        } else {
            10
        };
        let v = u32::from_str_radix(text.trim(), radix).unwrap_or(0);
        // The number is written as a DWORD: two UTF-16 units of buffer.
        if len == 0 {
            return 2;
        }
        if len < 2 || buf.is_null() {
            set_last_error(ERROR_INSUFFICIENT_BUFFER);
            return 0;
        }
        (buf as *mut u32).write_unaligned(v);
        return 2;
    }
    let _ = number_out;
    let n = text.encode_utf16().count() + 1;
    if len < 0 || (len > 0 && buf.is_null()) {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    }
    if len == 0 {
        return n as i32;
    }
    if (len as usize) < n {
        set_last_error(ERROR_INSUFFICIENT_BUFFER);
        return 0;
    }
    for (i, u) in text.encode_utf16().enumerate() {
        buf.add(i).write_unaligned(u);
    }
    buf.add(n - 1).write_unaligned(0);
    n as i32
}

/// Locale names this process knows: the default, the invariant locale and plain `en`.
unsafe fn known_locale_name(name: *const u16) -> bool {
    if name.is_null() {
        return true;
    }
    let n = String::from_utf16_lossy(units(name, -1));
    n.is_empty()
        || n.eq_ignore_ascii_case(DEFAULT_LOCALE_NAME)
        || n.eq_ignore_ascii_case("en")
        || n == "!x-sys-default-locale"
}

win32! {
    module "api-ms-win-core-localization" => "kernel32";
    Native fn GetACP() -> u32 { ACP }
    Native fn GetOEMCP() -> u32 { OEMCP }
    Native fn IsValidCodePage(cp: u32) -> i32 { valid_code_page(cp) as i32 }
    Native fn GetUserDefaultLCID() -> u32 { DEFAULT_LCID }
    Native fn GetSystemDefaultLCID() -> u32 { DEFAULT_LCID }
    Native fn GetThreadLocale() -> u32 { DEFAULT_LCID }
    Native fn SetThreadLocale(_lcid: u32) -> i32 { 1 }
    Native fn IsValidLocale(lcid: u32, _flags: u32) -> i32 {
        matches!(lcid, 0x0409 | 0x0800 | 0x0400 | 0x007f | 0x1000) as i32
    }
    Native fn IsValidLocaleName(name: *const u16) -> i32 { known_locale_name(name) as i32 }
    // CPINFO: MaxCharSize (u32), DefaultChar[2], LeadByte[12]. Every supported page is
    // single-byte except UTF-8 (up to 4 bytes).
    Native fn GetCPInfo(cp: u32, info: *mut u8) -> i32 {
        if info.is_null() || !valid_code_page(cp) {
            set_last_error(ERROR_INVALID_PARAMETER);
            return 0;
        }
        std::ptr::write_bytes(info, 0, 20);
        let cp = match cp {
            0 => ACP,
            1 => OEMCP,
            2 | 3 => ACP,
            c => c,
        };
        let max: u32 = if cp == 65001 { 4 } else { 1 };
        (info as *mut u32).write_unaligned(max);
        *info.add(4) = b'?';
        1
    }
    // `src` holds `count` units (-1: up to the NUL, counting it); `out` gets one u16 per unit.
    // Only CT_CTYPE1 is supported (CT_CTYPE2 and CT_CTYPE3 fail with ERROR_INVALID_FLAGS).
    Native fn GetStringTypeW(kind: u32, src: *const u16, count: i32, out: *mut u16) -> i32 {
        if src.is_null() || out.is_null() || count == 0 || count < -1 {
            set_last_error(ERROR_INVALID_PARAMETER);
            return 0;
        }
        if kind != CT_CTYPE1 {
            set_last_error(ERROR_INVALID_FLAGS);
            return 0;
        }
        let s = units(src, count);
        let n = if count < 0 { s.len() + 1 } else { s.len() };
        for i in 0..n {
            let u = if i < s.len() { s[i] } else { 0 };
            out.add(i).write_unaligned(ctype1(u));
        }
        1
    }
    Native fn GetStringTypeExW(_lcid: u32, kind: u32, src: *const u16, count: i32, out: *mut u16) -> i32 {
        GetStringTypeW(kind, src, count, out)
    }
    Native fn LCMapStringW(_lcid: u32, flags: u32, src: *const u16, src_len: i32, dst: *mut u16, dst_len: i32) -> i32 {
        lc_map(flags, src, src_len, dst, dst_len)
    }
    Native fn LCMapStringEx(_name: *const u16, flags: u32, src: *const u16, src_len: i32, dst: *mut u16, dst_len: i32, _ver: *const c_void, _reserved: *const c_void, _param: usize) -> i32 {
        lc_map(flags, src, src_len, dst, dst_len)
    }
    Native fn CompareStringW(_lcid: u32, flags: u32, s1: *const u16, l1: i32, s2: *const u16, l2: i32) -> i32 {
        compare_strings(flags, s1, l1, s2, l2)
    }
    Native fn CompareStringEx(_name: *const u16, flags: u32, s1: *const u16, l1: i32, s2: *const u16, l2: i32, _ver: *const c_void, _reserved: *const c_void, _param: usize) -> i32 {
        compare_strings(flags, s1, l1, s2, l2)
    }
    // Ordinal comparison: code unit by code unit, optionally ignoring (invariant) case.
    Native fn CompareStringOrdinal(s1: *const u16, l1: i32, s2: *const u16, l2: i32, ignore_case: i32) -> i32 {
        if s1.is_null() || s2.is_null() {
            set_last_error(ERROR_INVALID_PARAMETER);
            return 0;
        }
        compare(units(s1, l1), units(s2, l2), ignore_case != 0)
    }
    Native fn GetLocaleInfoW(_lcid: u32, lctype: u32, buf: *mut u16, len: i32) -> i32 {
        locale_info(lctype, buf, len, false)
    }
    Native fn GetLocaleInfoEx(name: *const u16, lctype: u32, buf: *mut u16, len: i32) -> i32 {
        if !known_locale_name(name) {
            set_last_error(ERROR_INVALID_PARAMETER);
            return 0;
        }
        locale_info(lctype, buf, len, false)
    }
    // Calls `callback(name)` for the default locale (`EnumSystemLocalesW`: an 8-hex-digit LCID
    // string) and stops when it returns FALSE.
    Native fn EnumSystemLocalesW(callback: Option<unsafe extern "win64" fn(*const u16) -> i32>, _flags: u32) -> i32 {
        let Some(cb) = callback else {
            set_last_error(ERROR_INVALID_PARAMETER);
            return 0;
        };
        let name: Vec<u16> = format!("{:08x}", DEFAULT_LCID).encode_utf16().chain(Some(0)).collect();
        cb(name.as_ptr());
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api_ms_win_core_errorhandling::GetLastError;

    fn w(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    #[test]
    fn code_pages() {
        unsafe {
            assert_eq!(GetACP(), 1252);
            assert_eq!(GetOEMCP(), 437);
            assert_eq!(IsValidCodePage(65001), 1);
            assert_eq!(IsValidCodePage(932), 0);
            let mut info = [0xffu8; 20];
            assert_eq!(GetCPInfo(1252, info.as_mut_ptr()), 1);
            assert_eq!(info[..6], [1, 0, 0, 0, b'?', 0]);
            assert!(info[6..].iter().all(|&b| b == 0));
            assert_eq!(GetCPInfo(65001, info.as_mut_ptr()), 1);
            assert_eq!(info[0], 4);
            assert_eq!(GetCPInfo(932, info.as_mut_ptr()), 0);
            assert_eq!(GetLastError(), ERROR_INVALID_PARAMETER);
        }
    }

    #[test]
    fn string_types() {
        unsafe {
            let s = w("aZ5 ?\n");
            let mut t = [0u16; 7];
            assert_eq!(
                GetStringTypeW(CT_CTYPE1, s.as_ptr(), s.len() as i32, t.as_mut_ptr()),
                1
            );
            assert_eq!(t[0], C1_ALPHA | C1_LOWER | C1_XDIGIT);
            assert_eq!(t[1], C1_ALPHA | C1_UPPER);
            assert_eq!(t[2], C1_DIGIT | C1_XDIGIT);
            assert_eq!(t[3], C1_SPACE | C1_BLANK);
            assert_eq!(t[4], C1_PUNCT);
            assert_eq!(t[5], C1_SPACE | C1_CNTRL);
            assert_eq!(t[6], 0, "untouched past the count");
            assert_eq!(GetStringTypeW(2, s.as_ptr(), 1, t.as_mut_ptr()), 0);
            assert_eq!(GetLastError(), ERROR_INVALID_FLAGS);
        }
    }

    #[test]
    fn case_mapping_sizes_and_errors() {
        unsafe {
            let s = w("Hé\u{df}x");
            let mut d = [0u16; 8];
            assert_eq!(
                LCMapStringW(
                    0x409,
                    LCMAP_UPPERCASE,
                    s.as_ptr(),
                    4,
                    std::ptr::null_mut(),
                    0
                ),
                4
            );
            assert_eq!(
                LCMapStringW(0x409, LCMAP_UPPERCASE, s.as_ptr(), 4, d.as_mut_ptr(), 8),
                4
            );
            // The sharp s has a two-letter uppercase: it maps to itself.
            assert_eq!(String::from_utf16_lossy(&d[..4]), "HÉ\u{df}X");
            assert_eq!(
                LCMapStringW(0x409, LCMAP_LOWERCASE, s.as_ptr(), 4, d.as_mut_ptr(), 3),
                0
            );
            assert_eq!(GetLastError(), ERROR_INSUFFICIENT_BUFFER);
            // -1 counts and copies the NUL.
            let z = [b'a' as u16, 0];
            assert_eq!(
                LCMapStringEx(
                    std::ptr::null(),
                    LCMAP_UPPERCASE,
                    z.as_ptr(),
                    -1,
                    d.as_mut_ptr(),
                    8,
                    std::ptr::null(),
                    std::ptr::null(),
                    0
                ),
                2
            );
            assert_eq!(d[..2], [b'A' as u16, 0]);
            assert_eq!(
                LCMapStringW(0x409, 0x40, s.as_ptr(), 4, d.as_mut_ptr(), 8),
                0
            );
            assert_eq!(GetLastError(), ERROR_INVALID_FLAGS);
        }
    }

    #[test]
    fn comparisons() {
        unsafe {
            let a = w("abc");
            let b = w("ABD");
            assert_eq!(CompareStringOrdinal(a.as_ptr(), 3, b.as_ptr(), 3, 1), 1);
            assert_eq!(CompareStringOrdinal(a.as_ptr(), 3, b.as_ptr(), 2, 1), 3);
            assert_eq!(CompareStringOrdinal(a.as_ptr(), 2, b.as_ptr(), 2, 1), 2);
            assert_eq!(CompareStringOrdinal(a.as_ptr(), 2, b.as_ptr(), 2, 0), 3);
            assert_eq!(
                CompareStringW(0x409, NORM_IGNORECASE, a.as_ptr(), 2, b.as_ptr(), 2),
                2
            );
            assert_eq!(
                CompareStringW(0x409, 0, a.as_ptr(), -1, std::ptr::null(), 0),
                0
            );
            assert_eq!(GetLastError(), ERROR_INVALID_PARAMETER);
        }
    }

    #[test]
    fn locale_info() {
        unsafe {
            let mut b = [0u16; 16];
            assert_eq!(GetLocaleInfoW(0x409, 0x0e, b.as_mut_ptr(), 16), 2);
            assert_eq!(b[..2], [b'.' as u16, 0]);
            assert_eq!(GetLocaleInfoW(0x409, 0x0e, std::ptr::null_mut(), 0), 2);
            assert_eq!(GetLocaleInfoW(0x409, 0x5c, b.as_mut_ptr(), 3), 0);
            assert_eq!(GetLastError(), ERROR_INSUFFICIENT_BUFFER);
            let mut cp = [0u16; 2];
            assert_eq!(
                GetLocaleInfoW(0x409, 0x1004 | LOCALE_RETURN_NUMBER, cp.as_mut_ptr(), 2),
                2
            );
            assert_eq!(u32::from(cp[0]) | u32::from(cp[1]) << 16, 1252);
            // The language id is hex text: "0409" is 0x409.
            assert_eq!(
                GetLocaleInfoW(0x409, 0x01 | LOCALE_RETURN_NUMBER, cp.as_mut_ptr(), 2),
                2
            );
            assert_eq!(u32::from(cp[0]) | u32::from(cp[1]) << 16, 0x409);
            assert_eq!(GetLocaleInfoW(0x409, 0x7777, b.as_mut_ptr(), 16), 0);
            assert_eq!(GetLastError(), ERROR_INVALID_FLAGS);
            let en = w("en-US\0");
            assert_eq!(GetLocaleInfoEx(en.as_ptr(), 0x5a, b.as_mut_ptr(), 16), 3);
            let fr = w("fr-FR\0");
            assert_eq!(GetLocaleInfoEx(fr.as_ptr(), 0x5a, b.as_mut_ptr(), 16), 0);
        }
    }
}
