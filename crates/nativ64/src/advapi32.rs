//! `advapi32`: tokens, the user name, event tracing / event log and the legacy crypto and
//! credential calls. Registry functions are in [`crate::api_ms_win_core_registry`].
//!
//! The process runs as the unelevated user `Player`. Event tracing and the event log accept
//! and drop every event. The CryptoAPI (`Crypt*`) and the credential store (`Cred*`) are not
//! provided: they fail with `NTE_PROVIDER_DLL_FAIL` / `ERROR_NOT_FOUND`, which callers treat
//! as "no provider" (the `bcrypt` module has the modern primitives).

use crate::api_ms_win_core_errorhandling::set_last_error;

const USER: &str = "Player";
const ERROR_INVALID_PARAMETER: u32 = 87;
const ERROR_INSUFFICIENT_BUFFER: u32 = 122;
const ERROR_NOT_FOUND: u32 = 1168;
const ERROR_NO_MORE_ITEMS: u32 = 259;
const ERROR_NO_SUCH_LOGON_SESSION: u32 = 1312;
const NTE_PROVIDER_DLL_FAIL: u32 = 0x8009_001D;
const TOKEN: usize = 0x0001_FF20;
const EVENT_SOURCE: usize = 0x0001_FF30;

fn crypt_fail() -> i32 {
    set_last_error(NTE_PROVIDER_DLL_FAIL);
    0
}

fn cred_fail() -> i32 {
    set_last_error(ERROR_NOT_FOUND);
    0
}

unsafe fn user_name<T: Copy + Default>(
    buf: *mut T,
    size: *mut u32,
    encode: impl Fn(&str) -> Vec<T>,
) -> i32 {
    if size.is_null() {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    }
    let name = encode(USER);
    let need = name.len() as u32 + 1;
    if buf.is_null() || size.read_unaligned() < need {
        size.write_unaligned(need);
        set_last_error(ERROR_INSUFFICIENT_BUFFER);
        return 0;
    }
    for (i, c) in name.iter().enumerate() {
        buf.add(i).write_unaligned(*c);
    }
    buf.add(name.len()).write_unaligned(T::default());
    size.write_unaligned(need);
    1
}

win32! {
    module "advapi32";
    // ---- tokens ----
    Native fn OpenProcessToken(_process: usize, _access: u32, token: *mut usize) -> i32 {
        if token.is_null() {
            set_last_error(ERROR_INVALID_PARAMETER);
            return 0;
        }
        token.write_unaligned(TOKEN);
        1
    }
    // TokenElevationType (18): TokenElevationTypeDefault; TokenElevation (20): not elevated.
    Native fn GetTokenInformation(token: usize, class: i32, buf: *mut u32, len: u32, ret: *mut u32) -> i32 {
        if token != TOKEN || !matches!(class, 18 | 20) {
            set_last_error(ERROR_INVALID_PARAMETER);
            return 0;
        }
        if !ret.is_null() {
            ret.write_unaligned(4);
        }
        if buf.is_null() || len < 4 {
            set_last_error(ERROR_INSUFFICIENT_BUFFER);
            return 0;
        }
        buf.write_unaligned(if class == 18 { 1 } else { 0 });
        1
    }
    Native fn AdjustTokenPrivileges(_token: usize, _all: i32, _new: *const u8, _len: u32, _old: *mut u8, _ret: *mut u32) -> i32 {
        set_last_error(0);
        1
    }
    Native fn LookupPrivilegeValueA(_system: *const u8, _name: *const u8, luid: *mut u64) -> i32 {
        if !luid.is_null() {
            luid.write_unaligned(1);
        }
        1
    }
    // A pointer into the SID: revision, count, 6-byte authority, then the sub-authorities.
    Native fn GetSidSubAuthority(sid: *mut u8, index: u32) -> *mut u32 {
        if sid.is_null() || index >= *sid.add(1) as u32 {
            set_last_error(ERROR_INVALID_PARAMETER);
            return std::ptr::null_mut();
        }
        sid.add(8 + 4 * index as usize) as *mut u32
    }
    Native fn GetUserNameW(buf: *mut u16, size: *mut u32) -> i32 {
        user_name(buf, size, |s| s.encode_utf16().collect())
    }
    Native fn GetUserNameA(buf: *mut u8, size: *mut u32) -> i32 {
        user_name(buf, size, |s| s.bytes().collect())
    }
    // ---- event log and tracing: accepted and dropped ----
    Native fn RegisterEventSourceW(_machine: *const u16, _source: *const u16) -> usize { EVENT_SOURCE }
    Native fn DeregisterEventSource(_h: usize) -> i32 { 1 }
    Native fn ReportEventW(_h: usize, _kind: u16, _cat: u16, _id: u32, _sid: *const u8, _n: u16, _data: u32, _strings: *const *const u16, _raw: *const u8) -> i32 { 1 }
    Native fn EventWrite(_h: u64, _desc: *const u8, _count: u32, _data: *const u8) -> u32 { 0 }
    Native fn EventWriteEx(_h: u64, _desc: *const u8, _filter: u64, _flags: u32, _a: *const u8, _r: *const u8, _count: u32, _data: *const u8) -> u32 { 0 }
    Native fn EventWriteString(_h: u64, _level: u8, _keyword: u64, _text: *const u16) -> u32 { 0 }
    // EVENT_ACTIVITY_CTRL_GET_ID (1) / SET_ID (2) / CREATE_ID (3) / GET_SET_ID (4) / CREATE_SET_ID (5):
    // there is no activity id, the GUID is zeroed.
    Native fn EventActivityIdControl(_code: u32, id: *mut u8) -> u32 {
        if !id.is_null() {
            std::ptr::write_bytes(id, 0, 16);
        }
        0
    }
    Native fn EnumerateTraceGuidsEx(_class: i32, _info: *const u8, _in_len: u32, _out: *mut u8, _out_len: u32, _ret: *mut u32) -> u32 { ERROR_INVALID_PARAMETER }
    // ---- time zones ----
    Native fn EnumDynamicTimeZoneInformation(_index: u32, _info: *mut u8) -> u32 { ERROR_NO_MORE_ITEMS }
    Native fn GetDynamicTimeZoneInformationEffectiveYears(_info: *const u8, _first: *mut u32, _last: *mut u32) -> u32 { 2 }
    // ---- legacy crypto and credentials: not provided ----
    Native fn CryptAcquireContextA(_prov: *mut usize, _c: *const u8, _p: *const u8, _t: u32, _f: u32) -> i32 { crypt_fail() }
    Native fn CryptAcquireContextW(_prov: *mut usize, _c: *const u16, _p: *const u16, _t: u32, _f: u32) -> i32 { crypt_fail() }
    Native fn CryptReleaseContext(_prov: usize, _f: u32) -> i32 { 1 }
    Native fn CryptCreateHash(_p: usize, _alg: u32, _k: usize, _f: u32, _h: *mut usize) -> i32 { crypt_fail() }
    Native fn CryptHashData(_h: usize, _d: *const u8, _n: u32, _f: u32) -> i32 { crypt_fail() }
    Native fn CryptGetHashParam(_h: usize, _p: u32, _d: *mut u8, _n: *mut u32, _f: u32) -> i32 { crypt_fail() }
    Native fn CryptSetHashParam(_h: usize, _p: u32, _d: *const u8, _f: u32) -> i32 { crypt_fail() }
    Native fn CryptDestroyHash(_h: usize) -> i32 { 1 }
    Native fn CryptDestroyKey(_k: usize) -> i32 { 1 }
    Native fn CryptGetUserKey(_p: usize, _spec: u32, _k: *mut usize) -> i32 { crypt_fail() }
    Native fn CryptImportKey(_p: usize, _d: *const u8, _n: u32, _pub: usize, _f: u32, _k: *mut usize) -> i32 { crypt_fail() }
    Native fn CryptExportKey(_k: usize, _x: usize, _blob: u32, _f: u32, _d: *mut u8, _n: *mut u32) -> i32 { crypt_fail() }
    Native fn CryptEncrypt(_k: usize, _h: usize, _fin: i32, _f: u32, _d: *mut u8, _n: *mut u32, _max: u32) -> i32 { crypt_fail() }
    Native fn CryptDecrypt(_k: usize, _h: usize, _fin: i32, _f: u32, _d: *mut u8, _n: *mut u32) -> i32 { crypt_fail() }
    Native fn CryptGetProvParam(_p: usize, _param: u32, _d: *mut u8, _n: *mut u32, _f: u32) -> i32 { crypt_fail() }
    Native fn CryptEnumProvidersW(_i: u32, _r: *mut u32, _f: u32, _t: *mut u32, _name: *mut u16, _n: *mut u32) -> i32 {
        set_last_error(259);
        0
    }
    Native fn CryptSignHashW(_h: usize, _spec: u32, _d: *const u16, _f: u32, _sig: *mut u8, _n: *mut u32) -> i32 { crypt_fail() }
    Native fn CredReadW(_target: *const u16, _kind: u32, _f: u32, _out: *mut *mut u8) -> i32 { cred_fail() }
    Native fn CredWriteW(_cred: *const u8, _f: u32) -> i32 {
        set_last_error(ERROR_NO_SUCH_LOGON_SESSION);
        0
    }
    Native fn CredDeleteW(_target: *const u16, _kind: u32, _f: u32) -> i32 { cred_fail() }
    Native fn CredFree(_buf: *mut u8) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api_ms_win_core_errorhandling::GetLastError;

    #[test]
    fn user_name_sizes() {
        unsafe {
            let mut n = 0u32;
            assert_eq!(GetUserNameW(std::ptr::null_mut(), &mut n), 0);
            assert_eq!((n, GetLastError()), (7, ERROR_INSUFFICIENT_BUFFER));
            let mut buf = [0xffffu16; 8];
            assert_eq!(GetUserNameW(buf.as_mut_ptr(), &mut n), 1);
            assert_eq!(String::from_utf16_lossy(&buf[..6]), "Player");
            assert_eq!(buf[6], 0);
            let mut a = [1u8; 8];
            n = 8;
            assert_eq!(GetUserNameA(a.as_mut_ptr(), &mut n), 1);
            assert_eq!((&a[..7], n), (&b"Player\0"[..], 7));
            n = 3;
            assert_eq!(GetUserNameA(a.as_mut_ptr(), &mut n), 0);
            assert_eq!(n, 7);
        }
    }

    #[test]
    fn token_and_sid() {
        unsafe {
            let mut t = 0usize;
            assert_eq!(OpenProcessToken(usize::MAX, 8, &mut t), 1);
            let (mut v, mut ret) = (9u32, 0u32);
            assert_eq!(GetTokenInformation(t, 20, &mut v, 4, &mut ret), 1);
            assert_eq!((v, ret), (0, 4));
            assert_eq!(GetTokenInformation(t, 20, &mut v, 2, &mut ret), 0);
            assert_eq!(GetLastError(), ERROR_INSUFFICIENT_BUFFER);
            assert_eq!(GetTokenInformation(t, 1, &mut v, 4, &mut ret), 0);
            assert_eq!(GetLastError(), ERROR_INVALID_PARAMETER);
            let mut sid = [1u8, 2, 0, 0, 0, 0, 0, 5, 21, 0, 0, 0, 7, 0, 0, 0];
            let p = GetSidSubAuthority(sid.as_mut_ptr(), 1);
            assert_eq!(*p, 7);
            assert!(GetSidSubAuthority(sid.as_mut_ptr(), 2).is_null());
        }
    }

    #[test]
    fn crypto_and_events() {
        unsafe {
            let mut p = 0usize;
            assert_eq!(
                CryptAcquireContextW(&mut p, std::ptr::null(), std::ptr::null(), 24, 0),
                0
            );
            assert_eq!(GetLastError(), NTE_PROVIDER_DLL_FAIL);
            assert_eq!(CredReadW(std::ptr::null(), 1, 0, std::ptr::null_mut()), 0);
            assert_eq!(GetLastError(), ERROR_NOT_FOUND);
            let mut id = [7u8; 16];
            assert_eq!(EventActivityIdControl(3, id.as_mut_ptr()), 0);
            assert_eq!(id, [0; 16]);
            assert_eq!(EventWrite(1, std::ptr::null(), 0, std::ptr::null()), 0);
            assert_eq!(
                ReportEventW(
                    RegisterEventSourceW(std::ptr::null(), std::ptr::null()),
                    1,
                    0,
                    0,
                    std::ptr::null(),
                    0,
                    0,
                    std::ptr::null(),
                    std::ptr::null()
                ),
                1
            );
        }
    }
}
