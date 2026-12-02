use crate::api_ms_win_core_errorhandling::set_last_error;
use crate::api_ms_win_crt_runtime::full_command_line;
use std::ffi::{c_char, c_void, CStr};
use std::sync::Mutex;

const ERROR_SUCCESS: u32 = 0;
const ERROR_INVALID_PARAMETER: u32 = 87;
const ERROR_ENVVAR_NOT_FOUND: u32 = 203;

/// The title's environment variables, `(name, value)`. It starts empty (the host's variables
/// are not the title's); names compare ignoring ASCII case.
static VARIABLES: Mutex<Vec<(Vec<u8>, Vec<u8>)>> = Mutex::new(Vec::new());

/// The name at `p`; `None` (with the last error set) when null, empty or holding a `=`.
///
/// # Safety
/// `p` is null or a NUL-terminated string.
unsafe fn variable_name<'a>(p: *const c_char) -> Option<&'a [u8]> {
    let name = (!p.is_null()).then(|| unsafe { CStr::from_ptr(p) }.to_bytes());
    let name = name.filter(|n| !n.is_empty() && !n.contains(&b'='));
    if name.is_none() {
        set_last_error(ERROR_INVALID_PARAMETER);
    }
    name
}

/// The current directory as a title path; `None` until set, meaning the package root.
static CURRENT_DIR: Mutex<Option<String>> = Mutex::new(None);

/// The current directory: the package root as `C:\` until `SetCurrentDirectory`, so every path
/// the title sees stays in drive form (`GetModuleFileName` says `C:\...` too).
pub(crate) fn current_dir() -> String {
    CURRENT_DIR
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .unwrap_or_else(|| "C:\\".to_string())
}

/// Back to the default current directory (tests share the process state).
#[cfg(test)]
pub(crate) fn reset_current_dir_for_tests() {
    *CURRENT_DIR.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

fn set_current_dir(p: &str) -> i32 {
    let full = crate::api_ms_win_core_file_ext::full_path(p);
    match crate::api_ms_win_core_file::stat_path(&full) {
        Ok(m) if m.is_dir() => {
            *CURRENT_DIR.lock().unwrap_or_else(|e| e.into_inner()) = Some(full);
            crate::process::params_changed();
            1
        }
        Ok(_) => {
            set_last_error(267); // ERROR_DIRECTORY
            0
        }
        Err(_) => {
            set_last_error(crate::api_ms_win_core_file::missing_error(&full));
            0
        }
    }
}

/// The UTF-16 string at `p` (NUL-terminated) as UTF-8 bytes.
///
/// # Safety
/// `p` is a NUL-terminated UTF-16 string.
unsafe fn wide_bytes(p: *const u16) -> Vec<u8> {
    let mut v = Vec::new();
    while p.add(v.len()).read_unaligned() != 0 {
        v.push(p.add(v.len()).read_unaligned());
    }
    String::from_utf16_lossy(&v).into_bytes()
}

/// Copies `s` as UTF-16 plus a NUL into `buf` (`size` units); returns the length without the
/// NUL, or the size needed with it when it does not fit (the `GetEnvironmentVariableW` rule).
unsafe fn put_wide(s: &[u8], buf: *mut u16, size: u32) -> u32 {
    let w: Vec<u16> = String::from_utf8_lossy(s).encode_utf16().collect();
    if buf.is_null() || w.len() >= size as usize {
        return w.len() as u32 + 1;
    }
    std::ptr::copy_nonoverlapping(w.as_ptr(), buf, w.len());
    buf.add(w.len()).write_unaligned(0);
    set_last_error(ERROR_SUCCESS);
    w.len() as u32
}

/// `%NAME%` references of `src` replaced by their value; an unknown name stays as written.
fn expand(src: &[u8]) -> Vec<u8> {
    let vars = VARIABLES.lock().unwrap_or_else(|e| e.into_inner());
    let mut out = Vec::new();
    let mut i = 0;
    while i < src.len() {
        if src[i] == b'%' {
            if let Some(len) = src[i + 1..].iter().position(|&c| c == b'%') {
                let name = &src[i + 1..i + 1 + len];
                if let Some((_, v)) = vars.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)) {
                    if !name.is_empty() {
                        out.extend_from_slice(v);
                        i += len + 2;
                        continue;
                    }
                }
                // Unknown: the whole `%NAME%` stays.
                out.extend_from_slice(&src[i..i + len + 2]);
                i += len + 2;
                continue;
            }
        }
        out.push(src[i]);
        i += 1;
    }
    out
}

/// The environment block, `name=value` entries each followed by a NUL and a final empty one.
fn block() -> Vec<Vec<u8>> {
    let vars = VARIABLES.lock().unwrap_or_else(|e| e.into_inner());
    vars.iter()
        .map(|(n, v)| [n.as_slice(), b"=", v.as_slice()].concat())
        .collect()
}

win32! {
    module "api-ms-win-core-processenvironment" => "kernel32";
    // The whole command line, program name included, as the CRT startup sees it.
    Native fn GetCommandLineA() -> *const c_char {
        full_command_line().0
    }
    Native fn GetCommandLineW() -> *const u16 {
        full_command_line().1
    }
    // The value's length when it fits `size` with its NUL, else the size it needs.
    Native fn GetEnvironmentVariableA(name: *const c_char, buf: *mut u8, size: u32) -> u32 {
        let Some(name) = variable_name(name) else {
            return 0;
        };
        let vars = VARIABLES.lock().unwrap_or_else(|e| e.into_inner());
        let Some((_, v)) = vars.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)) else {
            set_last_error(ERROR_ENVVAR_NOT_FOUND);
            return 0;
        };
        if buf.is_null() || v.len() >= size as usize {
            return v.len() as u32 + 1;
        }
        std::ptr::copy_nonoverlapping(v.as_ptr(), buf, v.len());
        *buf.add(v.len()) = 0;
        // So that a caller can tell an empty value from a failure.
        set_last_error(ERROR_SUCCESS);
        v.len() as u32
    }
    Native fn GetEnvironmentVariableW(name: *const u16, buf: *mut u16, size: u32) -> u32 {
        if name.is_null() {
            set_last_error(ERROR_INVALID_PARAMETER);
            return 0;
        }
        let name = wide_bytes(name);
        if name.is_empty() || name.contains(&b'=') {
            set_last_error(ERROR_INVALID_PARAMETER);
            return 0;
        }
        let value = {
            let vars = VARIABLES.lock().unwrap_or_else(|e| e.into_inner());
            vars.iter().find(|(n, _)| n.eq_ignore_ascii_case(&name)).map(|(_, v)| v.clone())
        };
        match value {
            Some(v) => put_wide(&v, buf, size),
            None => {
                set_last_error(ERROR_ENVVAR_NOT_FOUND);
                0
            }
        }
    }
    Native fn SetEnvironmentVariableW(name: *const u16, value: *const u16) -> i32 {
        if name.is_null() {
            set_last_error(ERROR_INVALID_PARAMETER);
            return 0;
        }
        let name = wide_bytes(name);
        let value = (!value.is_null()).then(|| wide_bytes(value));
        // Reuse the narrow path through NUL-terminated copies.
        let n = std::ffi::CString::new(name).unwrap_or_default();
        match value {
            Some(v) => {
                let v = std::ffi::CString::new(v).unwrap_or_default();
                SetEnvironmentVariableA(n.as_ptr(), v.as_ptr())
            }
            None => SetEnvironmentVariableA(n.as_ptr(), std::ptr::null()),
        }
    }
    // A malloc'ed UTF-16 block `A=1\0B=2\0\0`; release it with `FreeEnvironmentStringsW`.
    Native fn GetEnvironmentStringsW() -> *mut u16 {
        let mut w: Vec<u16> = Vec::new();
        for e in block() {
            w.extend(String::from_utf8_lossy(&e).encode_utf16());
            w.push(0);
        }
        w.push(0);
        if w.len() == 1 {
            w.push(0);
        }
        let p = libc::malloc(w.len() * 2) as *mut u16;
        if !p.is_null() {
            std::ptr::copy_nonoverlapping(w.as_ptr(), p, w.len());
        }
        p
    }
    Native fn GetEnvironmentStringsA() -> *mut u8 {
        let mut b: Vec<u8> = Vec::new();
        for e in block() {
            b.extend_from_slice(&e);
            b.push(0);
        }
        b.push(0);
        if b.len() == 1 {
            b.push(0);
        }
        let p = libc::malloc(b.len()) as *mut u8;
        if !p.is_null() {
            std::ptr::copy_nonoverlapping(b.as_ptr(), p, b.len());
        }
        p
    }
    Native fn FreeEnvironmentStringsW(p: *mut c_void) -> i32 {
        libc::free(p);
        1
    }
    Native fn FreeEnvironmentStringsA(p: *mut c_void) -> i32 {
        libc::free(p);
        1
    }
    // The size needed with the NUL; nothing is written when it exceeds `size`.
    Native fn ExpandEnvironmentStringsW(src: *const u16, dst: *mut u16, size: u32) -> u32 {
        if src.is_null() {
            set_last_error(ERROR_INVALID_PARAMETER);
            return 0;
        }
        let out = expand(&wide_bytes(src));
        let w: Vec<u16> = String::from_utf8_lossy(&out).encode_utf16().collect();
        let need = w.len() as u32 + 1;
        if !dst.is_null() && need <= size {
            std::ptr::copy_nonoverlapping(w.as_ptr(), dst, w.len());
            dst.add(w.len()).write_unaligned(0);
        }
        need
    }
    // The length without the NUL when it fits `size`, else the size needed with it.
    Native fn GetCurrentDirectoryW(size: u32, buf: *mut u16) -> u32 {
        put_wide(current_dir().as_bytes(), buf, size)
    }
    Native fn GetCurrentDirectoryA(size: u32, buf: *mut u8) -> u32 {
        let d = current_dir();
        if buf.is_null() || d.len() >= size as usize {
            return d.len() as u32 + 1;
        }
        std::ptr::copy_nonoverlapping(d.as_ptr(), buf, d.len());
        buf.add(d.len()).write_unaligned(0);
        d.len() as u32
    }
    // The directory must exist (in the write directory or the package).
    Native fn SetCurrentDirectoryW(path: *const u16) -> i32 {
        let Some(p) = crate::handles::name_w(path).filter(|p| !p.is_empty()) else {
            set_last_error(ERROR_INVALID_PARAMETER);
            return 0;
        };
        set_current_dir(&p)
    }
    Native fn SetCurrentDirectoryA(path: *const u8) -> i32 {
        let Some(p) = crate::handles::name_a(path).filter(|p| !p.is_empty()) else {
            set_last_error(ERROR_INVALID_PARAMETER);
            return 0;
        };
        set_current_dir(&p)
    }
    // A null value removes the variable.
    Native fn SetEnvironmentVariableA(name: *const c_char, value: *const c_char) -> i32 {
        let Some(name) = variable_name(name) else {
            return 0;
        };
        let mut vars = VARIABLES.lock().unwrap_or_else(|e| e.into_inner());
        let at = vars.iter().position(|(n, _)| n.eq_ignore_ascii_case(name));
        if value.is_null() {
            let Some(at) = at else {
                set_last_error(ERROR_ENVVAR_NOT_FOUND);
                return 0;
            };
            vars.remove(at);
            drop(vars);
            crate::process::params_changed();
            return 1;
        }
        let value = CStr::from_ptr(value).to_bytes().to_vec();
        match at {
            Some(at) => vars[at].1 = value,
            None => vars.push((name.to_vec(), value)),
        }
        drop(vars);
        crate::process::params_changed();
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn narrow_and_wide_agree() {
        unsafe {
            let a = std::ffi::CStr::from_ptr(GetCommandLineA())
                .to_str()
                .unwrap();
            let w = GetCommandLineW();
            let mut v = Vec::new();
            let mut i = 0;
            while *w.add(i) != 0 {
                v.push(*w.add(i));
                i += 1;
            }
            assert_eq!(String::from_utf16(&v).unwrap(), a);
            assert_eq!(GetCommandLineA(), GetCommandLineA());
        }
    }

    #[test]
    fn environment_variables() {
        use crate::api_ms_win_core_errorhandling::GetLastError;
        let name = c"Nativ64_Test_Var".as_ptr();
        let mut buf = [0xaau8; 8];
        let p = buf.as_mut_ptr();
        unsafe {
            assert_eq!(GetEnvironmentVariableA(name, p, 8), 0);
            assert_eq!(GetLastError(), ERROR_ENVVAR_NOT_FOUND);
            assert_eq!(SetEnvironmentVariableA(name, std::ptr::null()), 0);
            assert_eq!(SetEnvironmentVariableA(name, c"value".as_ptr()), 1);
            // Too small, NUL included: the needed size, nothing written.
            assert_eq!(GetEnvironmentVariableA(name, p, 5), 6);
            assert_eq!(buf[0], 0xaa);
            let other_case = c"NATIV64_TEST_VAR".as_ptr();
            assert_eq!(GetEnvironmentVariableA(other_case, p, 6), 5);
            assert_eq!(&buf[..6], b"value\0");
            assert_eq!(SetEnvironmentVariableA(other_case, c"".as_ptr()), 1);
            assert_eq!(GetEnvironmentVariableA(name, p, 8), 0);
            assert_eq!(GetLastError(), ERROR_SUCCESS);
            assert_eq!(SetEnvironmentVariableA(name, std::ptr::null()), 1);
            assert_eq!(GetEnvironmentVariableA(name, p, 8), 0);
            assert_eq!(SetEnvironmentVariableA(c"a=b".as_ptr(), name), 0);
            assert_eq!(GetLastError(), ERROR_INVALID_PARAMETER);
        }
    }

    fn w(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    #[test]
    fn wide_variables_block_and_expansion() {
        use crate::api_ms_win_core_errorhandling::GetLastError;
        unsafe {
            let name = w("Nativ64_W_Var");
            let mut buf = [0xaaaau16; 8];
            assert_eq!(
                GetEnvironmentVariableW(name.as_ptr(), buf.as_mut_ptr(), 8),
                0
            );
            assert_eq!(GetLastError(), ERROR_ENVVAR_NOT_FOUND);
            assert_eq!(
                SetEnvironmentVariableW(name.as_ptr(), w("héllo").as_ptr()),
                1
            );
            assert_eq!(
                GetEnvironmentVariableW(name.as_ptr(), buf.as_mut_ptr(), 4),
                6
            );
            assert_eq!(buf[0], 0xaaaa);
            assert_eq!(
                GetEnvironmentVariableW(name.as_ptr(), buf.as_mut_ptr(), 8),
                5
            );
            assert_eq!(String::from_utf16_lossy(&buf[..5]), "héllo");
            // The block lists it, ends with an empty entry, and the narrow view agrees.
            let p = GetEnvironmentStringsW();
            let mut entries = Vec::new();
            let mut i = 0;
            loop {
                let mut e = Vec::new();
                while *p.add(i) != 0 {
                    e.push(*p.add(i));
                    i += 1;
                }
                i += 1;
                if e.is_empty() {
                    break;
                }
                entries.push(String::from_utf16_lossy(&e));
            }
            assert!(entries.contains(&"Nativ64_W_Var=héllo".to_string()));
            assert_eq!(FreeEnvironmentStringsW(p.cast()), 1);
            let mut out = [0u16; 32];
            let src = w("a %nativ64_w_var% b %NOPE% c %");
            let need = ExpandEnvironmentStringsW(src.as_ptr(), out.as_mut_ptr(), 32);
            assert_eq!(
                String::from_utf16_lossy(&out[..need as usize - 1]),
                "a héllo b %NOPE% c %"
            );
            assert_eq!(
                ExpandEnvironmentStringsW(src.as_ptr(), out.as_mut_ptr(), 3),
                need
            );
            assert_eq!(SetEnvironmentVariableW(name.as_ptr(), std::ptr::null()), 1);
            assert_eq!(
                SetEnvironmentVariableW(std::ptr::null(), std::ptr::null()),
                0
            );
        }
    }
}
