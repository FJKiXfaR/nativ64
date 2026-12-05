//! `FormatMessageA` / `FormatMessageW` (`api-ms-win-core-localization`).
//!
//! Sources: `FORMAT_MESSAGE_FROM_STRING`, and `FORMAT_MESSAGE_FROM_SYSTEM` for a small table of
//! the common Win32 error texts (an id not in the table fails with `ERROR_MR_MID_NOT_FOUND`,
//! as Windows does for an id without text; the English texts end with `\r\n`).
//! `FORMAT_MESSAGE_FROM_HMODULE` has no message tables to read and fails with
//! `ERROR_RESOURCE_TYPE_NOT_FOUND`.
//! Inserts: `%1`..`%99` with an optional `!` format `!` (`s`, `S`, `d`, `i`, `u`, `x`, `X`, `c`,
//! with an optional width / `0` flag), `%%`, `%n` (CR LF), `%r`, `%t`, `%0` (no trailing
//! newline, after text already emitted, `%n` included). The arguments are the
//! `FORMAT_MESSAGE_ARGUMENT_ARRAY` array, or else a `va_list *` (on x64 a `char **` to the
//! argument slots, one dereference away from the same array). String inserts are pointers in the width of the
//! function (narrow for `A`, UTF-16 for `W`); a missing array leaves the insert empty.
//! `FORMAT_MESSAGE_MAX_WIDTH_MASK` line wrapping is not applied (the width is ignored, but
//! the line breaks stay as written).

use crate::api_ms_win_core_errorhandling::set_last_error;

const ALLOCATE_BUFFER: u32 = 0x100;
const IGNORE_INSERTS: u32 = 0x200;
const ARGUMENT_ARRAY: u32 = 0x2000;
const FROM_STRING: u32 = 0x400;
const FROM_HMODULE: u32 = 0x800;
const FROM_SYSTEM: u32 = 0x1000;
const ERROR_INVALID_PARAMETER: u32 = 87;
const ERROR_INSUFFICIENT_BUFFER: u32 = 122;
const ERROR_MR_MID_NOT_FOUND: u32 = 317;
const ERROR_RESOURCE_TYPE_NOT_FOUND: u32 = 1813;
const ERROR_NOT_ENOUGH_MEMORY: u32 = 8;

fn system_text(id: u32) -> Option<&'static str> {
    Some(match id {
        0 => "The operation completed successfully.",
        2 => "The system cannot find the file specified.",
        3 => "The system cannot find the path specified.",
        5 => "Access is denied.",
        6 => "The handle is invalid.",
        8 => "Not enough memory resources are available to process this command.",
        32 => "The process cannot access the file because it is being used by another process.",
        50 => "The request is not supported.",
        80 => "The file exists.",
        87 => "The parameter is incorrect.",
        122 => "The data area passed to a system call is too small.",
        126 => "The specified module could not be found.",
        127 => "The specified procedure could not be found.",
        183 => "Cannot create a file when that file already exists.",
        1400 => "Invalid window handle.",
        _ => return None,
    })
}

/// The decoded insert at index `n` (1-based) for one conversion; `args` is the argument array.
unsafe fn insert(n: usize, conv: &str, args: *const usize, wide: bool) -> String {
    if args.is_null() || n == 0 {
        return String::new();
    }
    let v = args.add(n - 1).read_unaligned();
    let (flags, kind) = conv.split_at(conv.len().saturating_sub(1));
    let zero = flags.starts_with('0');
    let width: usize = flags
        .trim_start_matches('0')
        .split('.')
        .next()
        .and_then(|w| w.parse().ok())
        .unwrap_or(0);
    let body = match kind {
        "d" | "i" => (v as i32).to_string(),
        "u" => (v as u32).to_string(),
        "x" => format!("{:x}", v as u32),
        "X" => format!("{:X}", v as u32),
        "c" => char::from_u32(v as u32)
            .map(String::from)
            .unwrap_or_default(),
        _ => {
            // "s", "S" or no conversion: a string pointer.
            if v == 0 {
                "(null)".to_string()
            } else if wide {
                crate::handles::name_w(v as *const u16).unwrap_or_default()
            } else {
                crate::handles::name_a(v as *const u8).unwrap_or_default()
            }
        }
    };
    if body.chars().count() >= width {
        body
    } else if zero {
        format!("{}{body}", "0".repeat(width - body.chars().count()))
    } else {
        format!("{}{body}", " ".repeat(width - body.chars().count()))
    }
}

/// Expands the escapes and inserts of `src`.
unsafe fn expand(src: &str, ignore_inserts: bool, args: *const usize, wide: bool) -> String {
    let chars: Vec<char> = src.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] != '%' || i + 1 >= chars.len() {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        let c = chars[i + 1];
        if c.is_ascii_digit() && c != '0' && !ignore_inserts {
            let mut j = i + 1;
            let mut n = 0usize;
            while j < chars.len() && chars[j].is_ascii_digit() && j < i + 3 {
                n = n * 10 + chars[j].to_digit(10).unwrap_or(0) as usize;
                j += 1;
            }
            let mut conv = String::from("s");
            if chars.get(j) == Some(&'!') {
                if let Some(end) = chars[j + 1..].iter().position(|&x| x == '!') {
                    conv = chars[j + 1..j + 1 + end].iter().collect();
                    j += end + 2;
                }
            }
            out.push_str(&insert(n, &conv, args, wide));
            i = j;
            continue;
        }
        match c {
            '%' => out.push('%'),
            'n' => out.push_str("\r\n"),
            'r' => out.push('\r'),
            't' => out.push('\t'),
            '0' => {
                // Nothing after it; what was emitted (a `%n` too) stays.
                return out;
            }
            ' ' | '.' | '!' => out.push(c),
            // An unknown escape stays literal when inserts are ignored (`%1`).
            other => {
                out.push('%');
                out.push(other);
            }
        }
        i += 2;
    }
    out
}

unsafe fn format(
    flags: u32,
    source: &str,
    id: u32,
    args: *const usize,
    wide: bool,
) -> Result<String, u32> {
    let text = if flags & FROM_STRING != 0 {
        source.to_string()
    } else if flags & FROM_SYSTEM != 0 {
        system_text(id)
            .map(|t| format!("{t}%n"))
            .ok_or(ERROR_MR_MID_NOT_FOUND)?
    } else if flags & FROM_HMODULE != 0 {
        return Err(ERROR_RESOURCE_TYPE_NOT_FOUND);
    } else {
        return Err(ERROR_INVALID_PARAMETER);
    };
    // Without ARGUMENT_ARRAY, `args` is a `va_list *`: the slots are behind one pointer.
    let slots = if flags & (ARGUMENT_ARRAY | IGNORE_INSERTS) == 0 && !args.is_null() {
        (args as *const *const usize).read_unaligned()
    } else {
        args
    };
    Ok(expand(&text, flags & IGNORE_INSERTS != 0, slots, wide))
}

win32! {
    module "api-ms-win-core-localization" => "kernel32";
    // `buf` holds `size` units; with `ALLOCATE_BUFFER` it is the address of the pointer to
    // fill (a block released with `LocalFree`) and `size` the minimum. Returns the length
    // without the NUL, or 0 with the last error set.
    Native fn FormatMessageW(flags: u32, source: *const u16, id: u32, _lang: u32, buf: *mut u16, size: u32, args: *const usize) -> u32 {
        let src = if flags & FROM_STRING != 0 { crate::handles::name_w(source).unwrap_or_default() } else { String::new() };
        let text = match format(flags, &src, id, args, true) {
            Ok(t) => t,
            Err(e) => {
                set_last_error(e);
                return 0;
            }
        };
        let w: Vec<u16> = text.encode_utf16().collect();
        if buf.is_null() {
            set_last_error(ERROR_INVALID_PARAMETER);
            return 0;
        }
        if flags & ALLOCATE_BUFFER != 0 {
            let p = libc::malloc((w.len() + 1).max(size as usize) * 2) as *mut u16;
            if p.is_null() {
                set_last_error(ERROR_NOT_ENOUGH_MEMORY);
                return 0;
            }
            std::ptr::copy_nonoverlapping(w.as_ptr(), p, w.len());
            p.add(w.len()).write_unaligned(0);
            (buf as *mut *mut u16).write_unaligned(p);
        } else {
            if w.len() + 1 > size as usize {
                set_last_error(ERROR_INSUFFICIENT_BUFFER);
                return 0;
            }
            std::ptr::copy_nonoverlapping(w.as_ptr(), buf, w.len());
            buf.add(w.len()).write_unaligned(0);
        }
        w.len() as u32
    }
    Native fn FormatMessageA(flags: u32, source: *const u8, id: u32, _lang: u32, buf: *mut u8, size: u32, args: *const usize) -> u32 {
        let src = if flags & FROM_STRING != 0 { crate::handles::name_a(source).unwrap_or_default() } else { String::new() };
        let text = match format(flags, &src, id, args, false) {
            Ok(t) => t,
            Err(e) => {
                set_last_error(e);
                return 0;
            }
        };
        let b = text.as_bytes();
        if buf.is_null() {
            set_last_error(ERROR_INVALID_PARAMETER);
            return 0;
        }
        if flags & ALLOCATE_BUFFER != 0 {
            let p = libc::malloc((b.len() + 1).max(size as usize)) as *mut u8;
            if p.is_null() {
                set_last_error(ERROR_NOT_ENOUGH_MEMORY);
                return 0;
            }
            std::ptr::copy_nonoverlapping(b.as_ptr(), p, b.len());
            p.add(b.len()).write_unaligned(0);
            (buf as *mut *mut u8).write_unaligned(p);
        } else {
            if b.len() + 1 > size as usize {
                set_last_error(ERROR_INSUFFICIENT_BUFFER);
                return 0;
            }
            std::ptr::copy_nonoverlapping(b.as_ptr(), buf, b.len());
            buf.add(b.len()).write_unaligned(0);
        }
        b.len() as u32
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api_ms_win_core_errorhandling::GetLastError;

    fn w(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }
    fn text(buf: &[u16], n: u32) -> String {
        String::from_utf16_lossy(&buf[..n as usize])
    }

    #[test]
    fn system_messages_and_buffers() {
        unsafe {
            let mut buf = [0u16; 128];
            let n = FormatMessageW(
                FROM_SYSTEM | IGNORE_INSERTS,
                std::ptr::null(),
                5,
                0,
                buf.as_mut_ptr(),
                128,
                std::ptr::null(),
            );
            assert_eq!(text(&buf, n), "Access is denied.\r\n");
            assert_eq!(
                FormatMessageW(
                    FROM_SYSTEM,
                    std::ptr::null(),
                    5,
                    0,
                    buf.as_mut_ptr(),
                    4,
                    std::ptr::null()
                ),
                0
            );
            assert_eq!(GetLastError(), ERROR_INSUFFICIENT_BUFFER);
            assert_eq!(
                FormatMessageW(
                    FROM_SYSTEM,
                    std::ptr::null(),
                    0xdead,
                    0,
                    buf.as_mut_ptr(),
                    128,
                    std::ptr::null()
                ),
                0
            );
            assert_eq!(GetLastError(), ERROR_MR_MID_NOT_FOUND);
            assert_eq!(
                FormatMessageW(
                    0,
                    std::ptr::null(),
                    5,
                    0,
                    buf.as_mut_ptr(),
                    128,
                    std::ptr::null()
                ),
                0
            );
            assert_eq!(GetLastError(), ERROR_INVALID_PARAMETER);
            assert_eq!(
                FormatMessageW(
                    FROM_HMODULE,
                    std::ptr::null(),
                    5,
                    0,
                    buf.as_mut_ptr(),
                    128,
                    std::ptr::null()
                ),
                0
            );
            assert_eq!(GetLastError(), ERROR_RESOURCE_TYPE_NOT_FOUND);
            // ALLOCATE_BUFFER hands back a block to release.
            let mut p: *mut u16 = std::ptr::null_mut();
            let n = FormatMessageW(
                FROM_SYSTEM | ALLOCATE_BUFFER,
                std::ptr::null(),
                2,
                0,
                &mut p as *mut _ as *mut u16,
                0,
                std::ptr::null(),
            );
            assert_eq!(crate::handles::name_w(p).unwrap().len(), n as usize);
            libc::free(p.cast());
        }
    }

    #[test]
    fn inserts_and_escapes() {
        unsafe {
            let mut buf = [0u16; 128];
            let src = w("%1 has %2!d! items, hex %2!04x!, %3%%%n.%0\r\n");
            let name = w("box");
            let args = [name.as_ptr() as usize, 42usize, 0usize];
            let n = FormatMessageW(
                FROM_STRING | ARGUMENT_ARRAY,
                src.as_ptr(),
                0,
                0,
                buf.as_mut_ptr(),
                128,
                args.as_ptr(),
            );
            assert_eq!(text(&buf, n), "box has 42 items, hex 002a, (null)%\r\n.");
            // Ignored inserts stay literal.
            let n = FormatMessageW(
                FROM_STRING | IGNORE_INSERTS,
                src.as_ptr(),
                0,
                0,
                buf.as_mut_ptr(),
                128,
                std::ptr::null(),
            );
            assert!(text(&buf, n).starts_with("%1 has %2!d!"));
            // With IGNORE_INSERTS the va_list pointer is never read (a bogus one must not fault).
            let n = FormatMessageW(
                FROM_STRING | IGNORE_INSERTS,
                src.as_ptr(),
                0,
                0,
                buf.as_mut_ptr(),
                128,
                std::ptr::dangling::<usize>(),
            );
            assert!(text(&buf, n).starts_with("%1 has %2!d!"));
            // Narrow flavour with narrow string inserts.
            let mut a = [0u8; 64];
            let s = b"%1!s!!\0";
            let who = b"you\0";
            let args = [who.as_ptr() as usize];
            let n = FormatMessageA(
                FROM_STRING | ARGUMENT_ARRAY,
                s.as_ptr(),
                0,
                0,
                a.as_mut_ptr(),
                64,
                args.as_ptr(),
            );
            assert_eq!(&a[..n as usize], b"you!");
            // Without ARGUMENT_ARRAY the argument is a `va_list *`.
            let va: *const usize = args.as_ptr();
            let n = FormatMessageA(
                FROM_STRING,
                s.as_ptr(),
                0,
                0,
                a.as_mut_ptr(),
                64,
                &va as *const *const usize as *const usize,
            );
            assert_eq!(&a[..n as usize], b"you!");
            // `%0` keeps a CRLF already emitted.
            let t = w("line%n%0");
            let n = FormatMessageW(
                FROM_STRING,
                t.as_ptr(),
                0,
                0,
                buf.as_mut_ptr(),
                128,
                std::ptr::null(),
            );
            assert_eq!(text(&buf, n), "line\r\n");
        }
    }
}
