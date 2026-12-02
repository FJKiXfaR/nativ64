//! `ws2_32`: Winsock start-up, the per-thread error code, event objects and a machine with no
//! network.
//!
//! Winsock events (`WSACreateEvent` ...) are plain manual-reset event objects of
//! [`crate::handles`], so the generic wait functions see them. No socket can be created
//! (`WSAENETDOWN`), so every call that takes a socket fails with `WSAENOTSOCK`.
//!
//! `WSAStartup` negotiates down to Winsock 2.2 (requested major 0 or above 2 is
//! `WSAVERNOTSUPPORTED`), fills `WSADATA` (64-bit layout, 408 bytes) and counts the call;
//! `WSACleanup` undoes one (`WSANOTINITIALISED` and `SOCKET_ERROR` when unbalanced).
//! Imports by ordinal resolve through [`crate::lookup_ordinal`]. No Wine oracle is vendored.

use std::cell::Cell;
use std::sync::atomic::{AtomicU32, Ordering};

pub const WSAVERNOTSUPPORTED: i32 = 10092;
pub const WSANOTINITIALISED: i32 = 10093;
pub const WSAEINVAL: i32 = 10022;
pub const WSAEFAULT: i32 = 10014;
pub const WSAHOST_NOT_FOUND: i32 = 11001;
pub const WSA_INVALID_HANDLE: i32 = 6;
pub const WSA_INVALID_PARAMETER: i32 = 87;
pub const WSAENOTSOCK: i32 = 10038;
pub const WSAEAFNOSUPPORT: i32 = 10047;
pub const WSAENETDOWN: i32 = 10050;
const SOCKET_ERROR: i32 = -1;
const INVALID_SOCKET: usize = usize::MAX;
const WSA_WAIT_FAILED: u32 = 0xFFFF_FFFF;
const AF_INET: i32 = 2;
const AF_INET6: i32 = 23;
const WSADATA_SIZE: usize = 408;

static STARTUPS: AtomicU32 = AtomicU32::new(0);

thread_local! {
    static LAST_ERROR: Cell<i32> = const { Cell::new(0) };
}

fn set_error(e: i32) {
    LAST_ERROR.with(|c| c.set(e));
}

/// Records `e` (also as the Win32 last error, which Winsock shares) and returns `SOCKET_ERROR`.
fn fail(e: i32) -> i32 {
    set_error(e);
    crate::api_ms_win_core_errorhandling::set_last_error(e as u32);
    SOCKET_ERROR
}

/// Whether a socket call can proceed to the socket lookup: Winsock must be started.
fn no_such_socket() -> i32 {
    fail(if STARTUPS.load(Ordering::SeqCst) == 0 {
        WSANOTINITIALISED
    } else {
        WSAENOTSOCK
    })
}

extern "C" {
    #[link_name = "inet_pton"]
    fn inet_pton_host(af: i32, src: *const u8, dst: *mut u8) -> i32;
    #[link_name = "inet_ntop"]
    fn inet_ntop_host(af: i32, src: *const u8, dst: *mut u8, size: u32) -> *const u8;
}

/// The host family of a Winsock one (`AF_INET6` is 23 there, 10 here).
fn host_family(af: i32) -> Option<i32> {
    match af {
        AF_INET => Some(libc::AF_INET),
        AF_INET6 => Some(libc::AF_INET6),
        _ => None,
    }
}

/// Ordinals of `ws2_32.dll` (stable since Windows 95): `(ordinal, name)`.
pub static ORDINALS: &[(u16, &str)] = &[
    (1, "accept"),
    (2, "bind"),
    (3, "closesocket"),
    (4, "connect"),
    (5, "getpeername"),
    (6, "getsockname"),
    (7, "getsockopt"),
    (8, "htonl"),
    (9, "htons"),
    (10, "ioctlsocket"),
    (11, "inet_addr"),
    (12, "inet_ntoa"),
    (13, "listen"),
    (14, "ntohl"),
    (15, "ntohs"),
    (16, "recv"),
    (17, "recvfrom"),
    (18, "select"),
    (19, "send"),
    (20, "sendto"),
    (21, "setsockopt"),
    (22, "shutdown"),
    (23, "socket"),
    (57, "gethostname"),
    (111, "WSAGetLastError"),
    (112, "WSASetLastError"),
    (115, "WSAStartup"),
    (116, "WSACleanup"),
    (151, "__WSAFDIsSet"),
];

win32! {
    module "ws2_32";
    Native fn WSAStartup(version: u16, data: *mut u8) -> i32 {
        let (major, minor) = ((version & 0xff) as u8, (version >> 8) as u8);
        if major == 0 || major > 2 {
            return WSAVERNOTSUPPORTED;
        }
        if data.is_null() {
            return WSAEINVAL;
        }
        let negotiated: u16 = if major == 2 { 2 | (minor.min(2) as u16) << 8 } else { version };
        std::ptr::write_bytes(data, 0, WSADATA_SIZE);
        *(data as *mut u16) = negotiated;
        *(data.add(2) as *mut u16) = 2 | 2 << 8;
        let desc = b"WinSock 2.0";
        std::ptr::copy_nonoverlapping(desc.as_ptr(), data.add(16), desc.len());
        let status = b"Running";
        std::ptr::copy_nonoverlapping(status.as_ptr(), data.add(16 + 257), status.len());
        STARTUPS.fetch_add(1, Ordering::SeqCst);
        0
    }
    Native fn WSACleanup() -> i32 {
        let ok = STARTUPS
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_ok();
        if ok {
            0
        } else {
            set_error(WSANOTINITIALISED);
            SOCKET_ERROR
        }
    }
    // The host name, NUL-terminated, in `name[..len]`; WSAEFAULT when it does not fit.
    Native fn gethostname(name: *mut u8, len: i32) -> i32 {
        if name.is_null() || len < 0 {
            set_error(WSAEFAULT);
            return SOCKET_ERROR;
        }
        let mut buf = [0u8; 256];
        if libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) != 0 {
            set_error(WSAEFAULT);
            return SOCKET_ERROR;
        }
        buf[255] = 0;
        let n = buf.iter().position(|&b| b == 0).unwrap_or(255);
        if n + 1 > len as usize {
            set_error(WSAEFAULT);
            return SOCKET_ERROR;
        }
        std::ptr::copy_nonoverlapping(buf.as_ptr(), name, n + 1);
        0
    }
    // No network: every name is unknown. The error is also the return value (not -1).
    Native fn getaddrinfo(_node: *const u8, _service: *const u8, _hints: *const u8, res: *mut *mut u8) -> i32 {
        if !res.is_null() {
            *res = std::ptr::null_mut();
        }
        set_error(WSAHOST_NOT_FOUND);
        WSAHOST_NOT_FOUND
    }
    // Nothing is ever allocated by getaddrinfo, so there is nothing to free.
    Native fn freeaddrinfo(_res: *mut u8) {}
    Native fn bind(_s: usize, _a: *const u8, _l: i32) -> i32 { no_such_socket() }
    Native fn connect(_s: usize, _a: *const u8, _l: i32) -> i32 { no_such_socket() }
    Native fn listen(_s: usize, _b: i32) -> i32 { no_such_socket() }
    Native fn shutdown(_s: usize, _how: i32) -> i32 { no_such_socket() }
    Native fn send(_s: usize, _b: *const u8, _l: i32, _f: i32) -> i32 { no_such_socket() }
    Native fn recv(_s: usize, _b: *mut u8, _l: i32, _f: i32) -> i32 { no_such_socket() }
    Native fn sendto(_s: usize, _b: *const u8, _l: i32, _f: i32, _to: *const u8, _tl: i32) -> i32 { no_such_socket() }
    Native fn recvfrom(_s: usize, _b: *mut u8, _l: i32, _f: i32, _from: *mut u8, _fl: *mut i32) -> i32 { no_such_socket() }
    Native fn setsockopt(_s: usize, _lv: i32, _n: i32, _v: *const u8, _l: i32) -> i32 { no_such_socket() }
    Native fn getsockopt(_s: usize, _lv: i32, _n: i32, _v: *mut u8, _l: *mut i32) -> i32 { no_such_socket() }
    Native fn ioctlsocket(_s: usize, _cmd: i32, _arg: *mut u32) -> i32 { no_such_socket() }
    Native fn getsockname(_s: usize, _a: *mut u8, _l: *mut i32) -> i32 { no_such_socket() }
    Native fn getpeername(_s: usize, _a: *mut u8, _l: *mut i32) -> i32 { no_such_socket() }
    Native fn WSASendDisconnect(_s: usize, _d: *const u8) -> i32 { no_such_socket() }
    Native fn closesocket(_s: usize) -> i32 { no_such_socket() }
    // WSAIoctl(s, code, in, in_len, out, out_len, returned, overlapped, completion)
    Native fn WSAIoctl(_s: usize, _code: u32, _i: *const u8, _il: u32, _o: *mut u8, _ol: u32,
        _ret: *mut u32, _ov: *mut u8, _cb: usize) -> i32 { no_such_socket() }
    Native fn WSASend(_s: usize, _b: *const u8, _n: u32, _sent: *mut u32, _f: u32, _ov: *mut u8, _cb: usize) -> i32 {
        no_such_socket()
    }
    Native fn WSARecv(_s: usize, _b: *mut u8, _n: u32, _got: *mut u32, _f: *mut u32, _ov: *mut u8, _cb: usize) -> i32 {
        no_such_socket()
    }
    // A machine with no network: no socket can be created.
    Native fn socket(_af: i32, _ty: i32, _proto: i32) -> usize {
        fail(WSAENETDOWN);
        INVALID_SOCKET
    }
    Native fn WSASocketA(_af: i32, _ty: i32, _proto: i32, _info: *const u8, _group: u32, _flags: u32) -> usize {
        fail(WSAENETDOWN);
        INVALID_SOCKET
    }
    Native fn WSASocketW(_af: i32, _ty: i32, _proto: i32, _info: *const u8, _group: u32, _flags: u32) -> usize {
        fail(WSAENETDOWN);
        INVALID_SOCKET
    }
    Native fn accept(_s: usize, _a: *mut u8, _l: *mut i32) -> usize {
        no_such_socket();
        INVALID_SOCKET
    }
    // select with three empty sets (and nothing to wait for) is WSAEINVAL; else the sets name no socket.
    Native fn select(_n: i32, r: *mut u32, w: *mut u32, e: *mut u32, _timeout: *const u8) -> i32 {
        let count = |p: *mut u32| if p.is_null() { 0 } else { p.read_unaligned() };
        if count(r) + count(w) + count(e) == 0 {
            return fail(WSAEINVAL);
        }
        no_such_socket()
    }
    Native fn __WSAFDIsSet(_s: usize, _set: *mut u8) -> i32 { 0 }
    Native fn WSAPoll(fds: *mut u8, n: u32, _timeout: i32) -> i32 {
        if fds.is_null() || n == 0 {
            return fail(WSAEINVAL);
        }
        // WSAPOLLFD { SOCKET fd; SHORT events; SHORT revents } = 16 bytes: POLLNVAL (0x4) each
        for i in 0..n as usize {
            (fds.add(i * 16 + 10) as *mut i16).write_unaligned(0x4);
        }
        n as i32
    }
    // ---- events: manual-reset event objects
    Native fn WSACreateEvent() -> usize {
        crate::handles::create_event(None, true, false)
    }
    Native fn WSACloseEvent(ev: usize) -> i32 {
        if crate::handles::close_handle(ev) == 0 {
            fail(WSA_INVALID_HANDLE);
            return 0;
        }
        1
    }
    Native fn WSASetEvent(ev: usize) -> i32 {
        if crate::handles::set_event(ev) == 0 {
            fail(WSA_INVALID_HANDLE);
            return 0;
        }
        1
    }
    Native fn WSAResetEvent(ev: usize) -> i32 {
        if crate::handles::reset_event(ev) == 0 {
            fail(WSA_INVALID_HANDLE);
            return 0;
        }
        1
    }
    // 1..=64 events; returns WSA_WAIT_EVENT_0 + index, WSA_WAIT_TIMEOUT (0x102) or WSA_WAIT_FAILED.
    Native fn WSAWaitForMultipleEvents(count: u32, events: *const usize, wait_all: i32, ms: u32, _alertable: i32) -> u32 {
        if events.is_null() || count == 0 || count > crate::handles::MAXIMUM_WAIT_OBJECTS {
            fail(WSA_INVALID_PARAMETER);
            return WSA_WAIT_FAILED;
        }
        let list = std::slice::from_raw_parts(events, count as usize);
        let r = crate::handles::wait(list, wait_all != 0, ms);
        if r == WSA_WAIT_FAILED {
            fail(WSA_INVALID_HANDLE);
        }
        r
    }
    // Event notification needs a socket, and none exists.
    Native fn WSAEventSelect(_s: usize, _ev: usize, _mask: i32) -> i32 { no_such_socket() }
    Native fn WSAEnumNetworkEvents(_s: usize, _ev: usize, _out: *mut u8) -> i32 { no_such_socket() }
    // ---- byte order and address text
    Native fn htons(v: u16) -> u16 { v.to_be() }
    Native fn ntohs(v: u16) -> u16 { u16::from_be(v) }
    Native fn htonl(v: u32) -> u32 { v.to_be() }
    Native fn ntohl(v: u32) -> u32 { u32::from_be(v) }
    // 1 on success, 0 for text that is no address, -1 (WSAEAFNOSUPPORT) for another family.
    Native fn inet_pton(af: i32, src: *const u8, dst: *mut u8) -> i32 {
        let Some(af) = host_family(af) else { return fail(WSAEAFNOSUPPORT) };
        if src.is_null() || dst.is_null() {
            return fail(WSAEFAULT);
        }
        inet_pton_host(af, src.cast(), dst.cast())
    }
    // Returns `dst`, or NULL with WSAEAFNOSUPPORT / WSAEFAULT.
    Native fn inet_ntop(af: i32, src: *const u8, dst: *mut u8, size: usize) -> *const u8 {
        let Some(af) = host_family(af) else {
            fail(WSAEAFNOSUPPORT);
            return std::ptr::null();
        };
        if src.is_null() || dst.is_null() {
            fail(WSAEFAULT);
            return std::ptr::null();
        }
        if inet_ntop_host(af, src.cast(), dst.cast(), size.min(u32::MAX as usize) as u32).is_null() {
            fail(WSAEFAULT);
            return std::ptr::null();
        }
        dst
    }
    Native fn WSAGetLastError() -> i32 {
        LAST_ERROR.with(|c| c.get())
    }
    Native fn WSASetLastError(e: i32) {
        set_error(e)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{lookup, lookup_ordinal};
    use std::ptr::null_mut;

    #[test]
    fn ordinals_resolve_to_the_named_exports() {
        let a = lookup_ordinal("WS2_32.dll", 115).unwrap();
        assert_eq!(a.name, "WSAStartup");
        assert_eq!(a.addr, lookup("ws2_32", "WSAStartup").unwrap().addr);
        assert!(lookup_ordinal("ws2_32.dll", 9999).is_none());
        assert!(lookup_ordinal("kernel32.dll", 115).is_none());
        // ordinals without an implementation resolve to nothing
        assert!(lookup_ordinal("ws2_32.dll", 11).is_none());
        assert_eq!(lookup_ordinal("ws2_32.dll", 23).unwrap().name, "socket");
    }

    #[test]
    fn startup_and_cleanup_balance() {
        unsafe {
            let mut d = [0xAAu8; WSADATA_SIZE];
            assert_eq!(WSAStartup(0x0202, d.as_mut_ptr()), 0);
            assert_eq!(u16::from_le_bytes([d[0], d[1]]), 0x0202);
            assert_eq!(u16::from_le_bytes([d[2], d[3]]), 0x0202);
            assert_eq!(&d[16..27], b"WinSock 2.0");
            assert_eq!(WSAStartup(0x0101, d.as_mut_ptr()), 0);
            assert_eq!(u16::from_le_bytes([d[0], d[1]]), 0x0101);
            assert_eq!(WSAStartup(0x0003, d.as_mut_ptr()), WSAVERNOTSUPPORTED);
            assert_eq!(WSAStartup(0x0202, std::ptr::null_mut()), WSAEINVAL);
            assert_eq!(WSACleanup(), 0);
            assert_eq!(WSACleanup(), 0);
        }
    }

    #[test]
    fn gethostname_fills_the_buffer_or_reports_wsaefault() {
        unsafe {
            let mut buf = [0xAAu8; 300];
            assert_eq!(gethostname(buf.as_mut_ptr(), 300), 0);
            let n = buf.iter().position(|&b| b == 0).unwrap();
            assert!(n > 0);
            // exactly large enough, then one byte too small
            let mut tight = vec![0xAAu8; n + 1];
            assert_eq!(gethostname(tight.as_mut_ptr(), (n + 1) as i32), 0);
            assert_eq!(&tight[..], &buf[..n + 1]);
            WSASetLastError(0);
            assert_eq!(gethostname(tight.as_mut_ptr(), n as i32), SOCKET_ERROR);
            assert_eq!(WSAGetLastError(), WSAEFAULT);
            WSASetLastError(0);
            assert_eq!(gethostname(null_mut(), 16), SOCKET_ERROR);
            assert_eq!(WSAGetLastError(), WSAEFAULT);
            assert_eq!(gethostname(buf.as_mut_ptr(), -1), SOCKET_ERROR);
            assert_eq!(gethostname(buf.as_mut_ptr(), 0), SOCKET_ERROR);
        }
        assert_eq!(
            lookup_ordinal("ws2_32.dll", 57).unwrap().name,
            "gethostname"
        );
    }

    #[test]
    fn getaddrinfo_finds_no_host() {
        unsafe {
            let mut res = 0x1234 as *mut u8;
            let name = b"example.org\0";
            let r = getaddrinfo(name.as_ptr(), null_mut(), std::ptr::null(), &mut res);
            assert_eq!(r, WSAHOST_NOT_FOUND);
            assert!(res.is_null());
            assert_eq!(WSAGetLastError(), WSAHOST_NOT_FOUND);
            assert_eq!(
                getaddrinfo(name.as_ptr(), null_mut(), std::ptr::null(), null_mut()),
                WSAHOST_NOT_FOUND
            );
            freeaddrinfo(res);
        }
    }

    #[test]
    fn events_are_manual_reset_objects() {
        unsafe {
            let ev = WSACreateEvent();
            assert_ne!(ev, 0);
            assert_eq!(WSAWaitForMultipleEvents(1, &ev, 0, 0, 0), 0x102);
            assert_eq!(WSASetEvent(ev), 1);
            // manual reset: stays signaled
            assert_eq!(WSAWaitForMultipleEvents(1, &ev, 0, 0, 0), 0);
            assert_eq!(WSAWaitForMultipleEvents(1, &ev, 1, 0, 0), 0);
            let list = [ev, WSACreateEvent()];
            assert_eq!(WSAWaitForMultipleEvents(2, list.as_ptr(), 0, 0, 0), 0);
            assert_eq!(WSAWaitForMultipleEvents(2, list.as_ptr(), 1, 0, 0), 0x102);
            assert_eq!(WSAResetEvent(ev), 1);
            assert_eq!(WSAWaitForMultipleEvents(1, &ev, 0, 10, 0), 0x102);
            assert_eq!(WSACloseEvent(list[1]), 1);
            assert_eq!(WSACloseEvent(ev), 1);
            assert_eq!(WSACloseEvent(ev), 0);
            assert_eq!(WSAGetLastError(), WSA_INVALID_HANDLE);
            assert_eq!(WSASetEvent(ev), 0);
            assert_eq!(WSAWaitForMultipleEvents(1, &ev, 0, 0, 0), WSA_WAIT_FAILED);
            assert_eq!(WSAGetLastError(), WSA_INVALID_HANDLE);
            assert_eq!(WSAWaitForMultipleEvents(0, &ev, 0, 0, 0), WSA_WAIT_FAILED);
            assert_eq!(WSAGetLastError(), WSA_INVALID_PARAMETER);
            assert_eq!(WSAWaitForMultipleEvents(65, &ev, 0, 0, 0), WSA_WAIT_FAILED);
        }
    }

    #[test]
    fn no_network_no_sockets() {
        unsafe {
            assert_eq!(socket(2, 1, 6), INVALID_SOCKET);
            assert_eq!(WSAGetLastError(), WSAENETDOWN);
            assert_eq!(WSASocketW(2, 2, 17, std::ptr::null(), 0, 0), INVALID_SOCKET);
            let mut d = [0u8; WSADATA_SIZE];
            assert_eq!(WSAStartup(0x0202, d.as_mut_ptr()), 0);
            // a parallel test may drain the start-ups: both answers are correct
            let ok = |e| e == WSAENOTSOCK || e == WSANOTINITIALISED;
            assert_eq!(closesocket(5), SOCKET_ERROR);
            assert!(ok(WSAGetLastError()));
            assert_eq!(WSAEventSelect(5, 0, 0x21), SOCKET_ERROR);
            assert!(ok(WSAGetLastError()));
            assert_eq!(accept(5, null_mut(), null_mut()), INVALID_SOCKET);
            assert_eq!(
                select(0, null_mut(), null_mut(), null_mut(), std::ptr::null()),
                SOCKET_ERROR
            );
            assert_eq!(WSAGetLastError(), WSAEINVAL);
            assert_eq!(WSACleanup(), 0);
        }
    }

    #[test]
    fn byte_order_and_address_text() {
        unsafe {
            assert_eq!(htons(0x1234), 0x3412);
            assert_eq!(ntohl(htonl(0xDEADBEEF)), 0xDEADBEEF);
            let mut a = [0u8; 4];
            assert_eq!(
                inet_pton(AF_INET, c"10.1.2.3".as_ptr().cast(), a.as_mut_ptr()),
                1
            );
            assert_eq!(a, [10, 1, 2, 3]);
            assert_eq!(
                inet_pton(AF_INET, c"nope".as_ptr().cast(), a.as_mut_ptr()),
                0
            );
            assert_eq!(
                inet_pton(99, c"1".as_ptr().cast(), a.as_mut_ptr()),
                SOCKET_ERROR
            );
            assert_eq!(WSAGetLastError(), WSAEAFNOSUPPORT);
            let mut t = [0u8; 16];
            let r = inet_ntop(AF_INET, a.as_ptr(), t.as_mut_ptr(), 16);
            assert_eq!(r, t.as_ptr());
            assert_eq!(&t[..9], b"10.1.2.3\0");
            let mut v6 = [0u8; 16];
            v6[15] = 1;
            let mut t6 = [0u8; 46];
            assert!(!inet_ntop(AF_INET6, v6.as_ptr(), t6.as_mut_ptr(), 46).is_null());
            assert_eq!(&t6[..4], b"::1\0");
            assert!(inet_ntop(AF_INET, a.as_ptr(), t.as_mut_ptr(), 4).is_null());
        }
    }

    #[test]
    fn unbalanced_cleanup_sets_the_error() {
        std::thread::spawn(|| unsafe {
            WSASetLastError(0);
            // other tests may hold startups: drain them
            while WSACleanup() == 0 {}
            assert_eq!(WSAGetLastError(), WSANOTINITIALISED);
            WSASetLastError(5);
            assert_eq!(WSAGetLastError(), 5);
        })
        .join()
        .unwrap();
    }
}
