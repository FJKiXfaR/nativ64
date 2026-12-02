//! `winhttp`: the HTTP client of a machine with no network and no proxy.
//!
//! Sessions, connections and requests are real handles (opened, validated and closed as on
//! Windows, `WinHttpConnect` and `WinHttpOpenRequest` do not touch the network), but sending a
//! request fails at once with `ERROR_WINHTTP_NAME_NOT_RESOLVED`, the answer of a resolver that
//! knows no host (the same as the `ws2_32` resolver gives). Everything that needs a response
//! then fails with `ERROR_WINHTTP_INCORRECT_HANDLE_STATE`. The proxy settings say "no proxy,
//! no auto-detection".

use crate::api_ms_win_core_errorhandling::set_last_error;
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

type Bool = i32;

const ERROR_INVALID_HANDLE: u32 = 6;
const ERROR_INVALID_PARAMETER: u32 = 87;
const ERROR_WINHTTP_INVALID_OPTION: u32 = 12009;
const ERROR_WINHTTP_NAME_NOT_RESOLVED: u32 = 12007;
const ERROR_WINHTTP_INCORRECT_HANDLE_TYPE: u32 = 12018;
const ERROR_WINHTTP_INCORRECT_HANDLE_STATE: u32 = 12019;
const ERROR_WINHTTP_AUTODETECTION_FAILED: u32 = 12180;
const WINHTTP_ACCESS_TYPE_NO_PROXY: u32 = 1;
const WINHTTP_INVALID_STATUS_CALLBACK: usize = usize::MAX;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Session,
    Connection,
    Request,
}

struct Handle {
    kind: Kind,
    parent: usize,
    callback: usize,
}

static NEXT: AtomicUsize = AtomicUsize::new(0x4854_0000);
static HANDLES: Mutex<Option<HashMap<usize, Handle>>> = Mutex::new(None);

fn handles<R>(f: impl FnOnce(&mut HashMap<usize, Handle>) -> R) -> R {
    f(HANDLES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(HashMap::new))
}

fn open(kind: Kind, parent: usize) -> usize {
    let h = NEXT.fetch_add(0x10, Ordering::Relaxed);
    handles(|t| {
        t.insert(
            h,
            Handle {
                kind,
                parent,
                callback: 0,
            },
        )
    });
    h
}

/// Checks that `h` is a handle of one of `kinds`: otherwise sets the error
/// (`ERROR_INVALID_HANDLE` for an unknown handle, `ERROR_WINHTTP_INCORRECT_HANDLE_TYPE` for a
/// handle of another kind).
fn check(h: usize, kinds: &[Kind]) -> bool {
    match handles(|t| t.get(&h).map(|x| x.kind)) {
        None => {
            set_last_error(ERROR_INVALID_HANDLE);
            false
        }
        Some(k) if !kinds.contains(&k) => {
            set_last_error(ERROR_WINHTTP_INCORRECT_HANDLE_TYPE);
            false
        }
        Some(_) => true,
    }
}

/// A call that is valid on any handle and only has to be accepted.
fn accept(h: usize) -> Bool {
    if handles(|t| t.contains_key(&h)) {
        1
    } else {
        set_last_error(ERROR_INVALID_HANDLE);
        0
    }
}

/// A call that needs a response, which a request never gets here.
fn no_response(h: usize) -> Bool {
    if check(h, &[Kind::Request]) {
        set_last_error(ERROR_WINHTTP_INCORRECT_HANDLE_STATE);
    }
    0
}

fn close(h: usize) -> Bool {
    let known = handles(|t| {
        if t.remove(&h).is_none() {
            return false;
        }
        // The children of a closed handle go with it.
        loop {
            let orphans: Vec<usize> = t
                .iter()
                .filter(|(_, x)| x.parent != 0 && !t.contains_key(&x.parent))
                .map(|(k, _)| *k)
                .collect();
            if orphans.is_empty() {
                break;
            }
            for o in orphans {
                t.remove(&o);
            }
        }
        true
    });
    if !known {
        set_last_error(ERROR_INVALID_HANDLE);
    }
    known as Bool
}

/// `WINHTTP_CURRENT_USER_IE_PROXY_CONFIG` and `WINHTTP_PROXY_INFO`: no proxy configured.
unsafe fn clear(out: *mut u8, len: usize) -> Bool {
    if out.is_null() {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    }
    std::ptr::write_bytes(out, 0, len);
    1
}

win32! {
    module "winhttp";
    // (agent, access type, proxy, bypass, flags)
    Native fn WinHttpOpen(_agent: *const u16, _access: u32, _proxy: *const u16, _bypass: *const u16, _flags: u32) -> usize {
        set_last_error(0);
        open(Kind::Session, 0)
    }
    // (session, server, port, reserved): nothing is contacted until a request is sent.
    Native fn WinHttpConnect(session: usize, server: *const u16, _port: u16, _reserved: u32) -> usize {
        if !check(session, &[Kind::Session]) {
            return 0;
        }
        if server.is_null() || *server == 0 {
            set_last_error(ERROR_INVALID_PARAMETER);
            return 0;
        }
        set_last_error(0);
        open(Kind::Connection, session)
    }
    // (connection, verb, object, version, referrer, accept types, flags)
    Native fn WinHttpOpenRequest(conn: usize, _verb: *const u16, _object: *const u16, _version: *const u16,
                                 _referrer: *const u16, _accept: *const usize, _flags: u32) -> usize {
        if !check(conn, &[Kind::Connection]) {
            return 0;
        }
        set_last_error(0);
        open(Kind::Request, conn)
    }
    Native fn WinHttpCloseHandle(h: usize) -> Bool { close(h) }
    // (request, headers, length, modifiers)
    Native fn WinHttpAddRequestHeaders(req: usize, headers: *const u16, _len: u32, _modifiers: u32) -> Bool {
        if !check(req, &[Kind::Request]) {
            return 0;
        }
        if headers.is_null() {
            set_last_error(ERROR_INVALID_PARAMETER);
            return 0;
        }
        1
    }
    // (request, headers, length, optional data, length, total length, context)
    Native fn WinHttpSendRequest(req: usize, _h: *const u16, _hl: u32, _data: *const u8, _dl: u32, _total: u32, _ctx: usize) -> Bool {
        if check(req, &[Kind::Request]) {
            set_last_error(ERROR_WINHTTP_NAME_NOT_RESOLVED);
        }
        0
    }
    Native fn WinHttpReceiveResponse(req: usize, _reserved: usize) -> Bool { no_response(req) }
    Native fn WinHttpQueryDataAvailable(req: usize, _n: *mut u32) -> Bool { no_response(req) }
    Native fn WinHttpReadData(req: usize, _buf: *mut u8, _n: u32, _read: *mut u32) -> Bool { no_response(req) }
    Native fn WinHttpWriteData(req: usize, _buf: *const u8, _n: u32, _written: *mut u32) -> Bool { no_response(req) }
    // (request, info level, name, buffer, length, index)
    Native fn WinHttpQueryHeaders(req: usize, _level: u32, _name: *const u16, _buf: *mut u8, _len: *mut u32, _index: *mut u32) -> Bool {
        no_response(req)
    }
    Native fn WinHttpSetOption(h: usize, _option: u32, _buf: *const u8, _len: u32) -> Bool { accept(h) }
    Native fn WinHttpQueryOption(h: usize, _option: u32, _buf: *mut u8, _len: *mut u32) -> Bool {
        if accept(h) == 1 {
            set_last_error(ERROR_WINHTTP_INVALID_OPTION);
        }
        0
    }
    // (handle, resolve, connect, send, receive)
    Native fn WinHttpSetTimeouts(h: usize, _resolve: i32, _connect: i32, _send: i32, _receive: i32) -> Bool { accept(h) }
    // Returns the previous callback (never called: nothing is asynchronous here).
    Native fn WinHttpSetStatusCallback(h: usize, callback: usize, _flags: u32, _reserved: usize) -> usize {
        match handles(|t| t.get_mut(&h).map(|x| std::mem::replace(&mut x.callback, callback))) {
            Some(prev) => prev,
            None => {
                set_last_error(ERROR_INVALID_HANDLE);
                WINHTTP_INVALID_STATUS_CALLBACK
            }
        }
    }
    // `WINHTTP_CURRENT_USER_IE_PROXY_CONFIG`: no auto-detect, no script, no proxy.
    Native fn WinHttpGetIEProxyConfigForCurrentUser(cfg: *mut u8) -> Bool { clear(cfg, 32) }
    // `WINHTTP_PROXY_INFO`: direct access.
    Native fn WinHttpGetDefaultProxyConfiguration(info: *mut u8) -> Bool {
        if clear(info, 24) == 1 {
            *(info as *mut u32) = WINHTTP_ACCESS_TYPE_NO_PROXY;
            1
        } else {
            0
        }
    }
    // (session, url, auto-proxy options, proxy info): no script can be found or downloaded.
    Native fn WinHttpGetProxyForUrl(session: usize, url: *const u16, _opts: *const u8, _info: *mut u8) -> Bool {
        if !check(session, &[Kind::Session]) {
            return 0;
        }
        set_last_error(if url.is_null() { ERROR_INVALID_PARAMETER } else { ERROR_WINHTTP_AUTODETECTION_FAILED });
        0
    }
    // WebSockets: an upgrade never happens, so there is no socket to use. The three calls that
    // return an error code (not a BOOL) give `ERROR_INVALID_HANDLE`.
    Native fn WinHttpWebSocketCompleteUpgrade(req: usize, _ctx: usize) -> usize {
        no_response(req);
        0
    }
    Native fn WinHttpWebSocketSend(_s: usize, _ty: u32, _buf: *const u8, _n: u32) -> u32 { ERROR_INVALID_HANDLE }
    Native fn WinHttpWebSocketReceive(_s: usize, _buf: *mut u8, _n: u32, _read: *mut u32, _ty: *mut u32) -> u32 { ERROR_INVALID_HANDLE }
    Native fn WinHttpWebSocketShutdown(_s: usize, _status: u16, _reason: *const u8, _n: u32) -> u32 { ERROR_INVALID_HANDLE }
    Native fn WinHttpWebSocketClose(_s: usize, _status: u16, _reason: *const u8, _n: u32) -> u32 { ERROR_INVALID_HANDLE }
    Native fn WinHttpWebSocketQueryCloseStatus(_s: usize, _status: *mut u16, _reason: *mut u8, _n: u32, _len: *mut u32) -> u32 {
        ERROR_INVALID_HANDLE
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api_ms_win_core_errorhandling::GetLastError;
    use std::ptr::{null, null_mut};

    fn w(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    #[test]
    fn registered() {
        assert!(crate::lookup("winhttp.dll", "WinHttpSendRequest").is_some());
    }

    #[test]
    fn a_request_goes_through_the_handle_chain_and_fails_to_resolve() {
        unsafe {
            let s = WinHttpOpen(null(), 0, null(), null(), 0);
            assert_ne!(s, 0);
            // A connection needs a session and a server name.
            assert_eq!(WinHttpConnect(0x1234, w("h").as_ptr(), 443, 0), 0);
            assert_eq!(GetLastError(), ERROR_INVALID_HANDLE);
            assert_eq!(WinHttpConnect(s, null(), 443, 0), 0);
            assert_eq!(GetLastError(), ERROR_INVALID_PARAMETER);
            let c = WinHttpConnect(s, w("example.invalid").as_ptr(), 443, 0);
            assert_ne!(c, 0);
            // A request is opened on a connection, not on a session.
            assert_eq!(
                WinHttpOpenRequest(s, null(), null(), null(), null(), null(), 0),
                0
            );
            assert_eq!(GetLastError(), ERROR_WINHTTP_INCORRECT_HANDLE_TYPE);
            let r = WinHttpOpenRequest(c, null(), null(), null(), null(), null(), 0);
            assert_ne!(r, 0);

            assert_eq!(
                WinHttpAddRequestHeaders(r, w("A: b").as_ptr(), u32::MAX, 0),
                1
            );
            assert_eq!(WinHttpSetTimeouts(r, 1, 2, 3, 4), 1);
            assert_eq!(WinHttpSendRequest(r, null(), 0, null(), 0, 0, 0), 0);
            assert_eq!(GetLastError(), ERROR_WINHTTP_NAME_NOT_RESOLVED);
            let mut n = 0u32;
            assert_eq!(WinHttpReceiveResponse(r, 0), 0);
            assert_eq!(GetLastError(), ERROR_WINHTTP_INCORRECT_HANDLE_STATE);
            assert_eq!(WinHttpQueryDataAvailable(r, &mut n), 0);
            assert_eq!(WinHttpReadData(r, null_mut(), 0, &mut n), 0);
            assert_eq!(WinHttpQueryOption(r, 1, null_mut(), &mut n), 0);
            assert_eq!(GetLastError(), ERROR_WINHTTP_INVALID_OPTION);

            // Closing the session closes what hangs from it.
            assert_eq!(WinHttpCloseHandle(s), 1);
            assert_eq!(WinHttpCloseHandle(r), 0);
            assert_eq!(GetLastError(), ERROR_INVALID_HANDLE);
            assert_eq!(WinHttpSendRequest(c, null(), 0, null(), 0, 0, 0), 0);
            assert_eq!(GetLastError(), ERROR_INVALID_HANDLE);
        }
    }

    #[test]
    fn the_status_callback_is_remembered() {
        unsafe {
            let s = WinHttpOpen(null(), 1, null(), null(), 0);
            assert_eq!(WinHttpSetStatusCallback(s, 0x55, 0, 0), 0);
            assert_eq!(WinHttpSetStatusCallback(s, 0, 0, 0), 0x55);
            assert_eq!(
                WinHttpSetStatusCallback(0x99, 1, 0, 0),
                WINHTTP_INVALID_STATUS_CALLBACK
            );
            WinHttpCloseHandle(s);
        }
    }

    #[test]
    fn the_proxy_settings_say_no_proxy() {
        unsafe {
            let mut cfg = [0xffu8; 32];
            assert_eq!(WinHttpGetIEProxyConfigForCurrentUser(cfg.as_mut_ptr()), 1);
            assert_eq!(cfg, [0u8; 32]);
            assert_eq!(WinHttpGetIEProxyConfigForCurrentUser(null_mut()), 0);
            assert_eq!(GetLastError(), ERROR_INVALID_PARAMETER);

            let mut info = [0xffu8; 24];
            assert_eq!(WinHttpGetDefaultProxyConfiguration(info.as_mut_ptr()), 1);
            assert_eq!(u32::from_le_bytes(info[..4].try_into().unwrap()), 1);
            assert!(info[8..].iter().all(|&b| b == 0));

            let s = WinHttpOpen(null(), 0, null(), null(), 0);
            let mut out = [0u8; 24];
            let url = w("http://example.invalid/");
            assert_eq!(
                WinHttpGetProxyForUrl(s, url.as_ptr(), null(), out.as_mut_ptr()),
                0
            );
            assert_eq!(GetLastError(), ERROR_WINHTTP_AUTODETECTION_FAILED);
            WinHttpCloseHandle(s);
        }
    }

    #[test]
    fn websocket_calls_report_an_invalid_handle() {
        unsafe {
            assert_eq!(WinHttpWebSocketSend(1, 0, null(), 0), ERROR_INVALID_HANDLE);
            assert_eq!(WinHttpWebSocketCompleteUpgrade(0x77, 0), 0);
            assert_eq!(GetLastError(), ERROR_INVALID_HANDLE);
        }
    }
}
