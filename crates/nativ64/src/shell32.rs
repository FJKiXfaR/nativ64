//! `shell32`: known folders, argument splitting and the shell calls a title makes at start-up.
//!
//! The user is `Player` and the profile `C:\Users\Player`; every known folder is a path under
//! it (or under `C:\ProgramData`, `C:\Windows`, `C:\Program Files`). The paths are Windows
//! style and go through the usual path rule, so anything the title writes there lands in the
//! write directory. `SHFileOperationW` and `ShellExecuteW` fail (no shell, no file
//! associations): `ShellExecuteW` returns 31 (`SE_ERR_NOASSOC`).

use crate::api_ms_win_core_errorhandling::set_last_error;
use crate::com::{Guid, HRESULT};
use crate::handles::name_w;

const PROFILE: &str = "C:\\Users\\Player";
const E_INVALIDARG: HRESULT = 0x8007_0057u32 as HRESULT;
const E_OUTOFMEMORY: HRESULT = 0x8007_000Eu32 as HRESULT;
const HR_FILE_NOT_FOUND: HRESULT = 0x8007_0002u32 as HRESULT;
const ERROR_ALREADY_EXISTS: u32 = 183;

const fn guid(d1: u32, d2: u16, d3: u16, d4: [u8; 8]) -> Guid {
    Guid {
        data1: d1,
        data2: d2,
        data3: d3,
        data4: d4,
    }
}

/// The folder behind a `KNOWNFOLDERID`.
fn known_folder(id: &Guid) -> Option<String> {
    let table: [(Guid, &str); 11] = [
        (
            guid(
                0x5E6C858F,
                0x0E22,
                0x4760,
                [0x9A, 0xFE, 0xEA, 0x33, 0x17, 0xB6, 0x71, 0x73],
            ),
            "",
        ),
        (
            guid(
                0xFDD39AD0,
                0x238F,
                0x46AF,
                [0xAD, 0xB4, 0x6C, 0x85, 0x48, 0x03, 0x69, 0xC7],
            ),
            "\\Documents",
        ),
        (
            guid(
                0xF1B32785,
                0x6FBA,
                0x4FCF,
                [0x9D, 0x55, 0x7B, 0x8E, 0x7F, 0x15, 0x70, 0x91],
            ),
            "\\AppData\\Local",
        ),
        (
            guid(
                0xA520A1A4,
                0x1780,
                0x4FF6,
                [0xBD, 0x18, 0x16, 0x73, 0x43, 0xC5, 0xAF, 0x16],
            ),
            "\\AppData\\LocalLow",
        ),
        (
            guid(
                0x3EB685DB,
                0x65F9,
                0x4CF6,
                [0xA0, 0x3A, 0xE3, 0xEF, 0x65, 0x72, 0x9F, 0x3D],
            ),
            "\\AppData\\Roaming",
        ),
        (
            guid(
                0x4C5C32FF,
                0xBB9D,
                0x43B0,
                [0xB5, 0xB4, 0x2D, 0x72, 0xE5, 0x4E, 0xAA, 0xA4],
            ),
            "\\Saved Games",
        ),
        (
            guid(
                0xB4BFCC3A,
                0xDB2C,
                0x424C,
                [0xB0, 0x29, 0x7F, 0xE9, 0x9A, 0x87, 0xC6, 0x41],
            ),
            "\\Desktop",
        ),
        (
            guid(
                0x62AB5D82,
                0xFDC1,
                0x4DC3,
                [0xA9, 0xDD, 0x07, 0x0D, 0x1D, 0x49, 0x5D, 0x97],
            ),
            "!C:\\ProgramData",
        ),
        (
            guid(
                0xF38BF404,
                0x1D43,
                0x42F2,
                [0x93, 0x05, 0x67, 0xDE, 0x0B, 0x28, 0xFC, 0x23],
            ),
            "!C:\\Windows",
        ),
        (
            guid(
                0x1AC14E77,
                0x02E7,
                0x4E5D,
                [0xB7, 0x44, 0x2E, 0xB1, 0xAE, 0x51, 0x98, 0xB7],
            ),
            "!C:\\Windows\\System32",
        ),
        (
            guid(
                0x905E63B6,
                0xC1BF,
                0x494E,
                [0xB2, 0x9C, 0x65, 0xB7, 0x32, 0xD3, 0xD2, 0x1A],
            ),
            "!C:\\Program Files",
        ),
    ];
    table
        .iter()
        .find(|(g, _)| g == id)
        .map(|(_, p)| match p.strip_prefix('!') {
            Some(abs) => abs.to_string(),
            None => format!("{PROFILE}{p}"),
        })
}

/// The folder of a `CSIDL_*` value (flags such as `CSIDL_FLAG_CREATE` masked off).
fn csidl_folder(csidl: i32) -> Option<String> {
    let rel = match csidl & 0xff {
        0 | 0x10 => "\\Desktop",      // DESKTOP, DESKTOPDIRECTORY
        5 | 0x0c => "\\Documents",    // PERSONAL, MYDOCUMENTS
        0x1a => "\\AppData\\Roaming", // APPDATA
        0x1c => "\\AppData\\Local",   // LOCAL_APPDATA
        0x28 => "",                   // PROFILE
        0x23 => return Some("C:\\ProgramData".into()),
        0x24 => return Some("C:\\Windows".into()),
        0x25 => return Some("C:\\Windows\\System32".into()),
        0x26 | 0x2a => return Some("C:\\Program Files".into()),
        _ => return None,
    };
    Some(format!("{PROFILE}{rel}"))
}

/// Splits a command line by the rules of `CommandLineToArgvW` (the C runtime's too): `2n`
/// backslashes before a quote make `n` and toggle quoting, `2n+1` make `n` and a literal quote;
/// a doubled quote inside quotes is a literal quote.
fn split_command_line(line: &[u16]) -> Vec<Vec<u16>> {
    let (q, bs, sp, tab) = (b'"' as u16, b'\\' as u16, b' ' as u16, b'\t' as u16);
    let mut args = Vec::new();
    let mut i = 0;
    loop {
        while i < line.len() && (line[i] == sp || line[i] == tab) {
            i += 1;
        }
        if i >= line.len() {
            return args;
        }
        let (mut arg, mut quoted) = (Vec::new(), false);
        while i < line.len() && (quoted || (line[i] != sp && line[i] != tab)) {
            let mut slashes = 0;
            while i < line.len() && line[i] == bs {
                slashes += 1;
                i += 1;
            }
            if i < line.len() && line[i] == q {
                arg.extend(std::iter::repeat_n(bs, slashes / 2));
                if slashes % 2 == 1 {
                    arg.push(q);
                } else if quoted && line.get(i + 1) == Some(&q) {
                    arg.push(q);
                    i += 1;
                } else {
                    quoted = !quoted;
                }
                i += 1;
            } else {
                arg.extend(std::iter::repeat_n(bs, slashes));
                if i < line.len() && (quoted || (line[i] != sp && line[i] != tab)) {
                    arg.push(line[i]);
                    i += 1;
                }
            }
        }
        args.push(arg);
    }
}

unsafe fn wide_alloc(s: &str) -> *mut u16 {
    let w: Vec<u16> = s.encode_utf16().chain(Some(0)).collect();
    let p = libc::malloc(w.len() * 2) as *mut u16;
    if !p.is_null() {
        std::ptr::copy_nonoverlapping(w.as_ptr(), p, w.len());
    }
    p
}

win32! {
    module "shell32";
    // The path is a `CoTaskMemAlloc` block (freed with `CoTaskMemFree`).
    Native fn SHGetKnownFolderPath(id: *const Guid, _flags: u32, _token: usize, out: *mut *mut u16) -> HRESULT {
        if id.is_null() || out.is_null() {
            return E_INVALIDARG;
        }
        out.write_unaligned(std::ptr::null_mut());
        let Some(path) = known_folder(&*id) else {
            return HR_FILE_NOT_FOUND;
        };
        let p = wide_alloc(&path);
        if p.is_null() {
            return E_OUTOFMEMORY;
        }
        out.write_unaligned(p);
        0
    }
    // `out` is MAX_PATH units.
    Native fn SHGetFolderPathW(_hwnd: usize, csidl: i32, _token: usize, _flags: u32, out: *mut u16) -> HRESULT {
        if out.is_null() {
            return E_INVALIDARG;
        }
        let Some(path) = csidl_folder(csidl) else {
            return E_INVALIDARG;
        };
        for (i, c) in path.encode_utf16().chain(Some(0)).enumerate() {
            out.add(i).write_unaligned(c);
        }
        0
    }
    // Creates the directory and its missing parents; 0, or a Win32 error (`ERROR_ALREADY_EXISTS`).
    Native fn SHCreateDirectoryExW(_hwnd: usize, path: *const u16, _sa: *const u8) -> i32 {
        let Some(p) = name_w(path).filter(|p| !p.is_empty()) else {
            return 87;
        };
        let full = crate::api_ms_win_core_file_ext::full_path(&p);
        let (prefix, rest) = if let Some(host) = full.strip_prefix('/') { ("", host) } else if full.len() >= 3 { (&full[..2], &full[3..]) } else { ("", "") };
        let sep = if full.starts_with('/') { "/" } else { "\\" };
        let mut cur = String::from(prefix);
        let mut result = 0;
        for part in rest.split(['/', '\\']).filter(|c| !c.is_empty()) {
            cur = format!("{cur}{sep}{part}");
            let w: Vec<u16> = cur.encode_utf16().chain(Some(0)).collect();
            if crate::api_ms_win_core_file::CreateDirectoryW(w.as_ptr(), std::ptr::null()) == 0 {
                let e = crate::api_ms_win_core_errorhandling::GetLastError();
                result = if e == ERROR_ALREADY_EXISTS { ERROR_ALREADY_EXISTS as i32 } else { e as i32 };
                if e != ERROR_ALREADY_EXISTS {
                    return result;
                }
            } else {
                result = 0;
            }
        }
        result
    }
    Native fn SHFileOperationW(_op: *mut u8) -> i32 { 0x402 } // DE_ERROR_MAX: failed
    Native fn ShellExecuteW(_hwnd: usize, _verb: *const u16, _file: *const u16, _params: *const u16, _dir: *const u16, _show: i32) -> usize { 31 }
    // One LocalAlloc block: the pointer array (NULL-terminated) then the strings. An empty
    // line gives the program path as the only argument.
    Native fn CommandLineToArgvW(line: *const u16, argc: *mut i32) -> *mut *mut u16 {
        if line.is_null() || argc.is_null() {
            set_last_error(87);
            return std::ptr::null_mut();
        }
        let mut n = 0;
        while line.add(n).read_unaligned() != 0 {
            n += 1;
        }
        let text = std::slice::from_raw_parts(line, n);
        let args: Vec<Vec<u16>> = if text.is_empty() {
            let exe = crate::process::main_module().map(|m| m.path).unwrap_or_default();
            vec![exe.encode_utf16().collect()]
        } else {
            split_command_line(text)
        };
        let ptrs = (args.len() + 1) * 8;
        let strings: usize = args.iter().map(|a| (a.len() + 1) * 2).sum();
        let block = libc::malloc(ptrs + strings) as *mut u8;
        if block.is_null() {
            set_last_error(8);
            return std::ptr::null_mut();
        }
        let mut at = block.add(ptrs) as *mut u16;
        for (i, a) in args.iter().enumerate() {
            (block as *mut *mut u16).add(i).write_unaligned(at);
            std::ptr::copy_nonoverlapping(a.as_ptr(), at, a.len());
            at.add(a.len()).write_unaligned(0);
            at = at.add(a.len() + 1);
        }
        (block as *mut *mut u16).add(args.len()).write_unaligned(std::ptr::null_mut());
        argc.write_unaligned(args.len() as i32);
        block as *mut *mut u16
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }
    fn s(v: &[u16]) -> String {
        String::from_utf16_lossy(v)
    }

    #[test]
    fn command_line_rules() {
        let split = |t: &str| {
            split_command_line(&w(t))
                .iter()
                .map(|a| s(a))
                .collect::<Vec<_>>()
        };
        assert_eq!(split("a b  c"), ["a", "b", "c"]);
        assert_eq!(split("\"a b\" c"), ["a b", "c"]);
        assert_eq!(split(r#"a\\b "c\"d" e\\"#), [r"a\\b", r#"c"d"#, r"e\\"]);
        assert_eq!(split(r#""a\\" b"#), [r"a\", "b"]);
        assert_eq!(split(r#""a""b""#), [r#"a"b"#]);
        assert_eq!(split("   "), Vec::<String>::new());
        assert_eq!(split("x\ty"), ["x", "y"]);
    }

    #[test]
    fn argv_block_and_known_folders() {
        unsafe {
            let line = w("prog.exe \"two words\"\0");
            let mut argc = 0;
            let argv = CommandLineToArgvW(line.as_ptr(), &mut argc);
            assert_eq!(argc, 2);
            let a1 = *argv.add(1);
            assert_eq!(name_w(a1).unwrap(), "two words");
            assert!((*argv.add(2)).is_null());
            libc::free(argv.cast());
            assert!(CommandLineToArgvW(std::ptr::null(), &mut argc).is_null());

            let local = guid(
                0xF1B32785,
                0x6FBA,
                0x4FCF,
                [0x9D, 0x55, 0x7B, 0x8E, 0x7F, 0x15, 0x70, 0x91],
            );
            let mut p = std::ptr::null_mut();
            assert_eq!(SHGetKnownFolderPath(&local, 0, 0, &mut p), 0);
            assert_eq!(name_w(p).unwrap(), "C:\\Users\\Player\\AppData\\Local");
            libc::free(p.cast());
            let unknown = guid(1, 2, 3, [0; 8]);
            assert_eq!(
                SHGetKnownFolderPath(&unknown, 0, 0, &mut p),
                HR_FILE_NOT_FOUND
            );
            assert!(p.is_null());
            let mut buf = [0u16; 260];
            assert_eq!(
                SHGetFolderPathW(0, 0x1c | 0x8000, 0, 0, buf.as_mut_ptr()),
                0
            );
            assert_eq!(
                name_w(buf.as_ptr()).unwrap(),
                "C:\\Users\\Player\\AppData\\Local"
            );
            assert_eq!(
                SHGetFolderPathW(0, 0x7f, 0, 0, buf.as_mut_ptr()),
                E_INVALIDARG
            );
            assert_eq!(
                ShellExecuteW(
                    0,
                    std::ptr::null(),
                    std::ptr::null(),
                    std::ptr::null(),
                    std::ptr::null(),
                    1
                ),
                31
            );
        }
    }

    #[test]
    fn create_directory_tree() {
        let _g = crate::paths::MAIN_MODULE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _root = crate::api_ms_win_core_file::tests::sandbox();
        unsafe {
            let p: Vec<u16> = "C:\\shell32\\a\\b\\c\0".encode_utf16().collect();
            assert_eq!(SHCreateDirectoryExW(0, p.as_ptr(), std::ptr::null()), 0);
            assert_eq!(
                SHCreateDirectoryExW(0, p.as_ptr(), std::ptr::null()),
                ERROR_ALREADY_EXISTS as i32
            );
            assert_eq!(
                crate::api_ms_win_core_file::GetFileAttributesW(p.as_ptr()),
                0x10
            );
        }
    }
}
