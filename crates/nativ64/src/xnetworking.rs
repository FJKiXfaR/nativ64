//! `XNetworking`: the GDK's networking helpers — the preferred multiplayer UDP port, per-URL
//! HTTP security information, server certificate verification and the connectivity hint.
//!
//! The api/interface pair is 37e56907-2f10-41e8-b72f-36edb185331a /
//! bf2346b2-39af-4658-b5ea-44713c7e83b3 (the console GDK slot table; the shipped client library
//! asks for it at its GUID table in libHttpClient.GDK.dll and our runs logged the refusal). The
//! slots: 3-7 the UDP multiplayer port and its change registration, 8-13 the per-URL security
//! information (UTF-8 and UTF-16, each begin/size/result), 14 certificate verification, 15-17
//! the connectivity hint and its change registration, 18-20 configuration settings/statistics.
//!
//! The host has ordinary internet access but no WinHTTP/TLS stack inside the runtime, so:
//! the multiplayer port is the GDK default 3074; the security information says TLS 1.2 and 1.3
//! are enabled and pins no certificate thumbprints (the GDK default for a title without pins);
//! the connectivity hint reports internet access, unrestricted cost and an Ethernet interface,
//! as the Windows API would; verifying a server certificate needs a WinHTTP request handle that
//! this host's HTTP layer never produces (TLS is refused upstream in WinHTTP), so slot 14 answers
//! `E_NOTIMPL` and names itself once; configuration settings and statistics are not served.

use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::com::{Guid, E_INVALIDARG};
use crate::xasync::{self, AsyncBlock};
use crate::xgameruntime::{new_object, table, Table, E_NOTIMPL, S_OK};

/// The networking API and interface.
pub const PROVIDER: Guid = Guid::new(
    0x37e5_6907,
    0x2f10,
    0x41e8,
    [0xb7, 0x2f, 0x36, 0xed, 0xb1, 0x85, 0x33, 0x1a],
);
pub const IID: Guid = Guid::new(
    0xbf23_46b2,
    0x39af,
    0x4658,
    [0xb5, 0xea, 0x44, 0x71, 0x3c, 0x7e, 0x83, 0xb3],
);
static IIDS: [Guid; 1] = [IID];

/// The Xbox Live multiplayer UDP port (`XNetworking.h`'s default).
pub const DEFAULT_UDP_PORT: u16 = 3074;

/// `WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2 | WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_3`.
pub const DEFAULT_TLS_FLAGS: u32 = 0x0000_0800 | 0x0000_2000;

/// `XNetworkingThumbprint`: one pinned certificate thumbprint.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Thumbprint {
    pub thumbprint_type: u32,
    pub thumbprint_buffer_byte_count: usize,
    pub thumbprint_buffer: *const u8,
}

/// `XNetworkingSecurityInformation`: the TLS protocol flags and pinned thumbprints of a URL.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SecurityInformation {
    pub enabled_http_security_protocol_flags: u32,
    pub thumbprint_count: usize,
    pub thumbprints: *const Thumbprint,
}

/// `XNetworkingConnectivityHint`: how the console's network looks to a title.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConnectivityHint {
    pub connectivity_level: u32,
    pub connectivity_cost: u32,
    pub iana_interface_type: u32,
    pub network_initialized: bool,
    pub approaching_data_limit: bool,
    pub over_data_limit: bool,
    pub roaming: bool,
}

const _: () = assert!(std::mem::size_of::<Thumbprint>() == 24);
const _: () = assert!(std::mem::size_of::<SecurityInformation>() == 24);
const _: () = assert!(std::mem::size_of::<ConnectivityHint>() == 16);

/// `XNetworkingConnectivityLevelHint::LocalAccess`: the host has a network but the title gets no
/// internet (its HTTP layer has no TLS, so every request would fail). Reporting
/// `InternetAccess` made the shipped client library's crash-reporter upload path fault inside
/// itself (a null the failed WinHTTP request never filled), and reporting `None` left the title
/// waiting at boot for a network state it never saw; local access is the true state and lets it
/// boot offline.
pub const CONNECTIVITY_LOCAL: u32 = 2;
/// `XNetworkingConnectivityCostHint::Unrestricted`.
pub const COST_UNRESTRICTED: u32 = 1;
/// `IF_TYPE_ETHERNET_CSMACD`.
pub const INTERFACE_ETHERNET: u32 = 6;

static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);

static UDP_PORT_ID: u8 = 0;
static SEC_INFO_ID: u8 = 0;
static SEC_INFO_UTF16_ID: u8 = 0;

/// The security information of a host without certificate pins: TLS 1.2/1.3 on, no thumbprints,
/// written as bytes so no struct padding is ever read.
fn default_security_info() -> Vec<u8> {
    let mut out = vec![0u8; std::mem::size_of::<SecurityInformation>()];
    out[..4].copy_from_slice(&DEFAULT_TLS_FLAGS.to_le_bytes());
    out
}

/// `XNetworkingQueryPreferredLocalUdpMultiplayerPort(out)`.
///
/// # Safety
/// `out` is NULL or valid for one u16.
unsafe extern "win64" fn udp_port(_this: *mut c_void, out: *mut u16) -> i32 {
    if out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: as above.
    unsafe { *out = DEFAULT_UDP_PORT };
    S_OK
}

/// `XNetworkingQueryPreferredLocalUdpMultiplayerPortAsync`.
///
/// # Safety
/// `block` is a valid async block.
unsafe extern "win64" fn udp_port_async(_this: *mut c_void, block: *mut AsyncBlock) -> i32 {
    xasync::finished(
        block,
        (&raw const UDP_PORT_ID).cast(),
        S_OK,
        DEFAULT_UDP_PORT.to_le_bytes().to_vec(),
    )
}

/// `XNetworkingQueryPreferredLocalUdpMultiplayerPortAsyncResult`.
///
/// # Safety
/// `out` is NULL or valid for one u16.
unsafe extern "win64" fn udp_port_result(block: *mut AsyncBlock, out: *mut u16) -> i32 {
    if out.is_null() {
        return E_INVALIDARG;
    }
    xasync::XAsyncGetResult(
        block,
        (&raw const UDP_PORT_ID).cast(),
        std::mem::size_of::<u16>(),
        out.cast(),
        std::ptr::null_mut(),
    )
}

/// `XNetworkingRegisterPreferredLocalUdpMultiplayerPortChanged(queue, context, callback, token)`.
///
/// # Safety
/// `token` is NULL or valid for one u64.
unsafe extern "win64" fn register_port_changed(
    _this: *mut c_void,
    _queue: *mut c_void,
    _context: *mut c_void,
    _callback: *const c_void,
    token: *mut u64,
) -> i32 {
    if token.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: as above.
    unsafe { *token = NEXT_TOKEN.fetch_add(1, Ordering::Relaxed) };
    S_OK
}

/// `XNetworkingUnregisterPreferredLocalUdpMultiplayerPortChanged(token, wait)`.
///
/// # Safety
/// The arguments are unused.
unsafe extern "win64" fn unregister_port_changed(
    _this: *mut c_void,
    _token: u64,
    _wait: bool,
) -> bool {
    true
}

/// `XNetworkingQuerySecurityInformationForUrlAsync(url, block)`.
///
/// # Safety
/// `url` is NULL or a NUL-terminated string; `block` is valid.
unsafe extern "win64" fn security_info_async(
    _this: *mut c_void,
    url: *const u8,
    block: *mut AsyncBlock,
) -> i32 {
    if url.is_null() {
        return E_INVALIDARG;
    }
    xasync::finished(
        block,
        (&raw const SEC_INFO_ID).cast(),
        S_OK,
        default_security_info(),
    )
}

/// `XNetworkingQuerySecurityInformationForUrlAsyncResultSize`.
///
/// # Safety
/// `out` is NULL or valid for one usize.
unsafe extern "win64" fn security_info_result_size(block: *mut AsyncBlock, out: *mut usize) -> i32 {
    if out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: as above.
    xasync::XAsyncGetResultSize(block, out)
}

/// The shared result path of both security-information queries: the buffer receives the struct
/// and `out` is pointed at it.
///
/// # Safety
/// `buffer` is NULL or valid for `size` bytes; `used` and `out` are NULL or valid.
unsafe fn security_info_result(
    identity: *const u8,
    block: *mut AsyncBlock,
    size: usize,
    used: *mut usize,
    buffer: *mut u8,
    out: *mut *mut SecurityInformation,
) -> i32 {
    if !out.is_null() {
        // SAFETY: as above.
        unsafe { *out = std::ptr::null_mut() };
    }
    let mut got = 0usize;
    let hr = xasync::XAsyncGetResult(block, identity.cast(), size, buffer.cast(), &mut got);
    if !used.is_null() {
        // SAFETY: as above.
        unsafe { *used = got };
    }
    if hr >= 0 && !out.is_null() {
        // SAFETY: as above.
        unsafe { *out = buffer.cast::<SecurityInformation>() };
    }
    hr
}

/// `XNetworkingQuerySecurityInformationForUrlAsyncResult(block, size, used, buffer, out)`.
///
/// # Safety
/// The pointers follow the GDK contract.
unsafe extern "win64" fn security_info_result_at(
    _this: *mut c_void,
    block: *mut AsyncBlock,
    size: usize,
    used: *mut usize,
    buffer: *mut u8,
    out: *mut *mut SecurityInformation,
) -> i32 {
    // SAFETY: as above.
    unsafe { security_info_result(&raw const SEC_INFO_ID, block, size, used, buffer, out) }
}

/// `XNetworkingQuerySecurityInformationForUrlUtf16Async(url, block)`.
///
/// # Safety
/// `url` is NULL or a NUL-terminated UTF-16 string; `block` is valid.
unsafe extern "win64" fn security_info_utf16_async(
    _this: *mut c_void,
    url: *const u16,
    block: *mut AsyncBlock,
) -> i32 {
    if url.is_null() {
        return E_INVALIDARG;
    }
    xasync::finished(
        block,
        (&raw const SEC_INFO_UTF16_ID).cast(),
        S_OK,
        default_security_info(),
    )
}

/// `XNetworkingQuerySecurityInformationForUrlUtf16AsyncResultSize`.
///
/// # Safety
/// `out` is NULL or valid for one usize.
unsafe extern "win64" fn security_info_utf16_size(block: *mut AsyncBlock, out: *mut usize) -> i32 {
    if out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: as above.
    xasync::XAsyncGetResultSize(block, out)
}

/// `XNetworkingQuerySecurityInformationForUrlUtf16AsyncResult`.
///
/// # Safety
/// The pointers follow the GDK contract.
unsafe extern "win64" fn security_info_utf16_result_at(
    _this: *mut c_void,
    block: *mut AsyncBlock,
    size: usize,
    used: *mut usize,
    buffer: *mut u8,
    out: *mut *mut SecurityInformation,
) -> i32 {
    // SAFETY: as above.
    unsafe { security_info_result(&raw const SEC_INFO_UTF16_ID, block, size, used, buffer, out) }
}

/// `XNetworkingVerifyServerCertificate(request, security information)`: verifying a live server
/// certificate needs the WinHTTP request handle TLS would create, and this host's WinHTTP
/// refuses TLS, so there is never a handle to inspect; refused, named once.
///
/// # Safety
/// The pointers are unused beyond the NULL check.
unsafe extern "win64" fn verify_server_certificate(
    _this: *mut c_void,
    request: *mut c_void,
    _security_info: *const SecurityInformation,
) -> i32 {
    if request.is_null() {
        return E_INVALIDARG;
    }
    static LOGGED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if !LOGGED.swap(true, Ordering::Relaxed) {
        eprintln!(
            "nativ64: XNetworkingVerifyServerCertificate refused: the host's HTTP layer has no TLS"
        );
    }
    E_NOTIMPL
}

/// `XNetworkingGetConnectivityHint(out)`: local network access without internet for the title
/// (see [`CONNECTIVITY_LOCAL`]); the cost and interface describe the host's connection.
///
/// # Safety
/// `out` is NULL or valid for one `ConnectivityHint`.
unsafe extern "win64" fn connectivity_hint(_this: *mut c_void, out: *mut ConnectivityHint) -> i32 {
    if out.is_null() {
        return E_INVALIDARG;
    }
    let hint = ConnectivityHint {
        connectivity_level: CONNECTIVITY_LOCAL,
        connectivity_cost: COST_UNRESTRICTED,
        iana_interface_type: INTERFACE_ETHERNET,
        network_initialized: true,
        approaching_data_limit: false,
        over_data_limit: false,
        roaming: false,
    };
    // SAFETY: as above.
    unsafe { std::ptr::write(out, hint) };
    S_OK
}

/// `XNetworkingRegisterConnectivityHintChanged(queue, context, callback, token)`.
///
/// # Safety
/// `token` is NULL or valid for one u64.
unsafe extern "win64" fn register_hint_changed(
    _this: *mut c_void,
    _queue: *mut c_void,
    _context: *mut c_void,
    _callback: *const c_void,
    token: *mut u64,
) -> i32 {
    if token.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: as above.
    unsafe { *token = NEXT_TOKEN.fetch_add(1, Ordering::Relaxed) };
    S_OK
}

/// `XNetworkingUnregisterConnectivityHintChanged(token, wait)`.
///
/// # Safety
/// The arguments are unused.
unsafe extern "win64" fn unregister_hint_changed(
    _this: *mut c_void,
    _token: u64,
    _wait: bool,
) -> bool {
    true
}

/// A slot the GDK table names but this host does not serve: logged once, refused.
extern "win64" fn trap_body<const SLOT: usize>() -> i32 {
    use std::sync::Mutex;
    static SEEN: Mutex<Option<std::collections::HashSet<usize>>> = Mutex::new(None);
    let first = SEEN
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(std::collections::HashSet::new)
        .insert(SLOT);
    if first {
        eprintln!("nativ64: unimplemented XNetworking method, slot {SLOT}");
    }
    E_NOTIMPL
}

const fn trap<const SLOT: usize>() -> extern "win64" fn() -> i32 {
    trap_body::<SLOT>
}

/// Slots 0-2 are `IUnknown`, 3-20 the methods the console GDK table names.
const SLOTS: usize = 21;
static VTBL: Table<SLOTS> = table!(SLOTS;
    udp_port,                       // 3
    udp_port_async,                 // 4
    udp_port_result,                // 5
    register_port_changed,          // 6
    unregister_port_changed,        // 7
    security_info_async,            // 8
    security_info_result_size,      // 9
    security_info_result_at,        // 10
    security_info_utf16_async,      // 11
    security_info_utf16_size,       // 12
    security_info_utf16_result_at,  // 13
    verify_server_certificate,      // 14
    connectivity_hint,              // 15
    register_hint_changed,          // 16
    unregister_hint_changed,        // 17
    trap::<18>(),                   // 18 query configuration setting
    trap::<19>(),                   // 19 set configuration setting
    trap::<20>(),                   // 20 query statistics
);

/// The networking object for `QueryApiImpl`.
pub fn query(api: &Guid, iid: &Guid) -> Option<*mut c_void> {
    (*api == PROVIDER && *iid == IID).then(|| new_object(&VTBL, &IIDS))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::com::release;
    use crate::xgameruntime::method;
    use std::ffi::c_void;

    #[test]
    fn the_struct_sizes_match_the_gdk_abi() {
        assert_eq!(std::mem::size_of::<Thumbprint>(), 24);
        assert_eq!(std::mem::size_of::<SecurityInformation>(), 24);
        assert_eq!(std::mem::size_of::<ConnectivityHint>(), 16);
    }

    #[test]
    fn the_multiplayer_port_is_the_xbox_live_one() {
        unsafe {
            let obj = query(&PROVIDER, &IID).expect("the networking object");
            let port: unsafe extern "win64" fn(*mut c_void, *mut u16) -> i32 = method(obj, 3);
            let mut p = 0u16;
            assert_eq!(port(obj, &mut p), S_OK);
            assert_eq!(p, DEFAULT_UDP_PORT);
            assert_eq!(port(obj, std::ptr::null_mut()), E_INVALIDARG);

            let mut block = AsyncBlock {
                queue: std::ptr::null(),
                context: std::ptr::null_mut(),
                callback: None,
                internal: [0; 4],
            };
            let begin: unsafe extern "win64" fn(*mut c_void, *mut AsyncBlock) -> i32 =
                method(obj, 4);
            let result: unsafe extern "win64" fn(*mut AsyncBlock, *mut u16) -> i32 = method(obj, 5);
            assert_eq!(begin(obj, &mut block), S_OK);
            assert_eq!(xasync::XAsyncGetStatus(&mut block, true), S_OK);
            p = 0;
            assert_eq!(result(&mut block, &mut p), S_OK);
            assert_eq!(p, DEFAULT_UDP_PORT);
            assert_eq!(release::<Table<SLOTS>, ()>(obj.cast()), 0);
        }
    }

    #[test]
    fn the_security_information_enables_tls_and_pins_nothing() {
        unsafe {
            let obj = query(&PROVIDER, &IID).expect("the networking object");
            let start: unsafe extern "win64" fn(*mut c_void, *const u8, *mut AsyncBlock) -> i32 =
                method(obj, 8);
            let size: unsafe extern "win64" fn(*mut AsyncBlock, *mut usize) -> i32 = method(obj, 9);
            let result: unsafe extern "win64" fn(
                *mut c_void,
                *mut AsyncBlock,
                usize,
                *mut usize,
                *mut u8,
                *mut *mut SecurityInformation,
            ) -> i32 = method(obj, 10);
            let mut block = AsyncBlock {
                queue: std::ptr::null(),
                context: std::ptr::null_mut(),
                callback: None,
                internal: [0; 4],
            };
            let url = c"https://example.invalid/".as_ptr().cast::<u8>();
            assert_eq!(start(obj, url, &mut block), S_OK);
            assert_eq!(xasync::XAsyncGetStatus(&mut block, true), S_OK);
            let mut need = 0usize;
            assert_eq!(size(&mut block, &mut need), S_OK);
            assert_eq!(need, std::mem::size_of::<SecurityInformation>());
            #[repr(C, align(8))]
            struct Aligned([u8; 24]);
            let mut buf = Aligned([0u8; 24]);
            let mut used = 0usize;
            let mut out = std::ptr::null_mut();
            assert_eq!(
                result(
                    obj,
                    &mut block,
                    buf.0.len(),
                    &mut used,
                    buf.0.as_mut_ptr(),
                    &mut out
                ),
                S_OK
            );
            assert_eq!(used, need);
            let info = &*out;
            assert_eq!(info.enabled_http_security_protocol_flags, DEFAULT_TLS_FLAGS);
            assert_eq!(info.thumbprint_count, 0);
            assert!(info.thumbprints.is_null());
            assert_eq!(release::<Table<SLOTS>, ()>(obj.cast()), 0);
        }
    }

    #[test]
    fn the_connectivity_hint_reports_the_host_network() {
        unsafe {
            let obj = query(&PROVIDER, &IID).expect("the networking object");
            let hint: unsafe extern "win64" fn(*mut c_void, *mut ConnectivityHint) -> i32 =
                method(obj, 15);
            let mut h = ConnectivityHint {
                connectivity_level: 0,
                connectivity_cost: 0,
                iana_interface_type: 0,
                network_initialized: false,
                approaching_data_limit: true,
                over_data_limit: true,
                roaming: true,
            };
            assert_eq!(hint(obj, &mut h), S_OK);
            assert_eq!(h.connectivity_level, CONNECTIVITY_LOCAL);
            assert_eq!(h.connectivity_cost, COST_UNRESTRICTED);
            assert_eq!(h.iana_interface_type, INTERFACE_ETHERNET);
            assert!(h.network_initialized);
            assert!(!h.approaching_data_limit && !h.over_data_limit && !h.roaming);
            assert_eq!(hint(obj, std::ptr::null_mut()), E_INVALIDARG);
            // a change registration yields a token
            let register: unsafe extern "win64" fn(
                *mut c_void,
                *mut c_void,
                *mut c_void,
                *const c_void,
                *mut u64,
            ) -> i32 = method(obj, 16);
            let mut token = 0u64;
            assert_eq!(
                register(
                    obj,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null(),
                    &mut token
                ),
                S_OK
            );
            assert_ne!(token, 0);
            let unregister: unsafe extern "win64" fn(*mut c_void, u64, bool) -> bool =
                method(obj, 17);
            assert!(unregister(obj, token, true));
            assert_eq!(release::<Table<SLOTS>, ()>(obj.cast()), 0);
        }
    }
}
