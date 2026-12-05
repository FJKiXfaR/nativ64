//! `secur32` (also `sspicli`, `security`): the SSPI entry points, with no security package.
//!
//! An offline machine still has SSPI: the library loads, `InitSecurityInterface` returns the
//! function table, and asking for a package fails (`SEC_E_SECPKG_NOT_FOUND`). Network
//! libraries (libcurl's NTLM / Schannel code) rely on that to finish their global init and
//! only fail when they actually authenticate. Every table entry that needs a package returns
//! `SEC_E_UNSUPPORTED_FUNCTION`; `FreeContextBuffer` succeeds (nothing is ever allocated).

use std::ffi::c_void;

const SEC_E_OK: i32 = 0;
const SEC_E_SECPKG_NOT_FOUND: u32 = 0x8009_0305;
const SEC_E_UNSUPPORTED_FUNCTION: u32 = 0x8009_0302;
const SEC_E_INVALID_HANDLE: u32 = 0x8009_0301;
/// `SECURITY_SUPPORT_PROVIDER_INTERFACE_VERSION_3`.
const TABLE_VERSION: u32 = 3;
const SLOTS: usize = 32;

/// `SecurityFunctionTable{A,W}`: the version, then function pointers in a fixed order.
#[repr(C)]
struct Table {
    version: u32,
    slots: [*const (); SLOTS],
}
// The table is read-only after construction and only holds function addresses.
unsafe impl Sync for Table {}

unsafe extern "win64" fn unsupported() -> u32 {
    SEC_E_UNSUPPORTED_FUNCTION
}
unsafe extern "win64" fn invalid_handle() -> u32 {
    SEC_E_INVALID_HANDLE
}
unsafe extern "win64" fn not_found() -> u32 {
    SEC_E_SECPKG_NOT_FOUND
}
unsafe extern "win64" fn ok() -> i32 {
    SEC_E_OK
}
unsafe extern "win64" fn no_packages(count: *mut u32, info: *mut *mut c_void) -> i32 {
    if !count.is_null() {
        count.write_unaligned(0);
    }
    if !info.is_null() {
        info.write_unaligned(std::ptr::null_mut());
    }
    SEC_E_OK
}

const fn table() -> Table {
    let mut slots = [unsupported as *const (); SLOTS];
    slots[0] = no_packages as *const (); // EnumerateSecurityPackages
    slots[2] = not_found as *const (); // AcquireCredentialsHandle
    slots[3] = invalid_handle as *const (); // FreeCredentialsHandle
    slots[8] = invalid_handle as *const (); // DeleteSecurityContext
    slots[15] = ok as *const (); // FreeContextBuffer
    slots[16] = not_found as *const (); // QuerySecurityPackageInfo
    Table {
        version: TABLE_VERSION,
        slots,
    }
}

static TABLE: Table = table();

win32! {
    module "secur32" => "sspicli";
    Native fn InitSecurityInterfaceW() -> *const c_void { &TABLE as *const Table as *const c_void }
    Native fn InitSecurityInterfaceA() -> *const c_void { &TABLE as *const Table as *const c_void }
    Native fn EnumerateSecurityPackagesW(count: *mut u32, info: *mut *mut c_void) -> i32 {
        no_packages(count, info)
    }
    Native fn EnumerateSecurityPackagesA(count: *mut u32, info: *mut *mut c_void) -> i32 {
        no_packages(count, info)
    }
    Native fn QuerySecurityPackageInfoW(_name: *const u16, _info: *mut *mut c_void) -> u32 {
        SEC_E_SECPKG_NOT_FOUND
    }
    Native fn QuerySecurityPackageInfoA(_name: *const u8, _info: *mut *mut c_void) -> u32 {
        SEC_E_SECPKG_NOT_FOUND
    }
    Native fn FreeContextBuffer(_buf: *mut c_void) -> i32 { SEC_E_OK }
    Native fn AcquireCredentialsHandleW(
        _principal: *const u16, _package: *const u16, _usage: u32, _logon: *const c_void,
        _auth: *const c_void, _get_key: *const c_void, _key_arg: *const c_void,
        _cred: *mut c_void, _expiry: *mut u64
    ) -> u32 {
        SEC_E_SECPKG_NOT_FOUND
    }
    Native fn AcquireCredentialsHandleA(
        _principal: *const u8, _package: *const u8, _usage: u32, _logon: *const c_void,
        _auth: *const c_void, _get_key: *const c_void, _key_arg: *const c_void,
        _cred: *mut c_void, _expiry: *mut u64
    ) -> u32 {
        SEC_E_SECPKG_NOT_FOUND
    }
    Native fn FreeCredentialsHandle(_cred: *mut c_void) -> u32 { SEC_E_INVALID_HANDLE }
    Native fn DeleteSecurityContext(_ctx: *mut c_void) -> u32 { SEC_E_INVALID_HANDLE }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn init_returns_a_table_without_packages() {
        unsafe {
            let t = InitSecurityInterfaceW() as *const Table;
            assert_eq!((*t).version, TABLE_VERSION);
            assert_eq!(InitSecurityInterfaceA() as *const Table, t);
            // QuerySecurityPackageInfoW through the table: package not found.
            let q: unsafe extern "win64" fn(*const u16, *mut *mut c_void) -> u32 =
                std::mem::transmute((*t).slots[16]);
            assert_eq!(
                q(std::ptr::null(), std::ptr::null_mut()),
                SEC_E_SECPKG_NOT_FOUND
            );
            // A slot that needs a package is unsupported.
            let i: unsafe extern "win64" fn() -> u32 = std::mem::transmute((*t).slots[5]);
            assert_eq!(i(), SEC_E_UNSUPPORTED_FUNCTION);
            let (mut n, mut p) = (7u32, std::ptr::dangling_mut::<c_void>());
            assert_eq!(EnumerateSecurityPackagesW(&mut n, &mut p), 0);
            assert_eq!((n, p.is_null()), (0, true));
        }
    }

    #[test]
    fn module_is_known_under_its_aliases() {
        assert!(crate::lookup("secur32.dll", "InitSecurityInterfaceW").is_some());
        assert!(crate::lookup("SSPICLI.dll", "InitSecurityInterfaceW").is_some());
    }
}
