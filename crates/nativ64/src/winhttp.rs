//! `winhttp`: the synchronous HTTP client the network middleware binds.
//!
//! Three importers use it: `XCurl.dll`, `libHttpClient.GDK.dll` and the title executable itself.
//! The host implements the WinHTTP handle hierarchy (session → connect → request) over host TCP
//! with a synchronous HTTP/1.1 client: `WinHttpSendRequest` writes the request line and headers,
//! `WinHttpWriteData` appends the body, `WinHttpReceiveResponse` reads the status line and
//! headers, and `WinHttpQueryDataAvailable`/`WinHttpReadData` hand the decoded body out.
//! `WinHttpCrackUrl`, `WinHttpAddRequestHeaders`, `WinHttpQueryHeaders`, the options and the
//! timeouts follow their published contracts (two-call size queries included).
//!
//! The host has no TLS stack, so a secure request (`WINHTTP_FLAG_SECURE`/an `https` URL) fails at
//! send time with `ERROR_WINHTTP_SECURE_FAILURE`, the documented "the secure channel could not be
//! established" error; only plain HTTP is spoken. Status callbacks are stored and the previous
//! callback is returned, but this synchronous client has no asynchronous events to deliver.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::Mutex;
use std::time::Duration;

use crate::api_ms_win_core_errorhandling::set_last_error;

const ERROR_INVALID_HANDLE: u32 = 6;
const ERROR_INSUFFICIENT_BUFFER: u32 = 122;
const ERROR_INVALID_PARAMETER: u32 = 87;

/// WinHTTP error codes (winhttp.h).
const ERROR_WINHTTP_INTERNAL_ERROR: u32 = 12004;
const ERROR_WINHTTP_INVALID_URL: u32 = 12005;
const ERROR_WINHTTP_UNRECOGNIZED_SCHEME: u32 = 12006;
const ERROR_WINHTTP_INVALID_OPTION: u32 = 12007;
const ERROR_WINHTTP_INCORRECT_HANDLE_TYPE: u32 = 12012;
const ERROR_WINHTTP_INCORRECT_HANDLE_STATE: u32 = 12013;
const ERROR_WINHTTP_CANNOT_CONNECT: u32 = 12014;
const ERROR_WINHTTP_CONNECTION_ERROR: u32 = 12015;
const ERROR_WINHTTP_NAME_NOT_RESOLVED: u32 = 12006 + 1;
const ERROR_WINHTTP_SECURE_FAILURE: u32 = 12175;

const WINHTTP_FLAG_SECURE: u32 = 0x0080_0000;
#[cfg(test)]
const WINHTTP_ADDREQ_FLAG_ADD: u32 = 0x2000_0000;
const WINHTTP_ADDREQ_FLAG_REPLACE: u32 = 0x8000_0000;

/// `WinHttpCrackUrl` flags.
const ICU_ESCAPE: u32 = 0x8000_0000;
const ICU_DECODE: u32 = 0x1000_0000;

/// `WinHttpQueryHeaders` info levels.
const WINHTTP_QUERY_STATUS_CODE: u32 = 19;
const WINHTTP_QUERY_STATUS_TEXT: u32 = 20;
const WINHTTP_QUERY_RAW_HEADERS: u32 = 21;
const WINHTTP_QUERY_RAW_HEADERS_CRLF: u32 = 22;
const WINHTTP_QUERY_FLAG_NUMBER: u32 = 0x2000_0000;
const WINHTTP_QUERY_FLAG_NUMBER64: u32 = 0x0800_0000;

/// `WinHttpSetTimeouts` slots.
#[derive(Clone, Copy)]
struct Timeouts {
    #[allow(dead_code)]
    resolve: i32,
    connect: i32,
    send: i32,
    receive: i32,
}

impl Default for Timeouts {
    fn default() -> Self {
        Timeouts {
            resolve: 0,
            connect: 60_000,
            send: 30_000,
            receive: 30_000,
        }
    }
}

#[derive(Clone)]
struct Header {
    name: String,
    value: String,
}

struct Session {
    agent: Vec<u16>,
    #[allow(dead_code)]
    access_type: u32,
    #[allow(dead_code)]
    proxy: Vec<u16>,
    #[allow(dead_code)]
    bypass: Vec<u16>,
    #[allow(dead_code)]
    flags: u32,
    timeouts: Timeouts,
    callback: usize,
    callback_flags: u32,
    /// Stored `WinHttpSetOption` values (the option number and its bytes).
    options: Vec<(u32, Vec<u8>)>,
}

struct Connect {
    session: usize,
    host: String,
    port: u16,
}

struct Request {
    connect: usize,
    verb: String,
    path: String,
    version: u32,
    flags: u32,
    headers: Vec<Header>,
    /// The body: the `lpOptional` bytes of `WinHttpSendRequest` plus everything `WinHttpWriteData`
    /// appended, sent once the response is asked for.
    body: Vec<u8>,
    /// The request line and headers, sent on the first send.
    sent_head: bool,
    /// The response, once read.
    status: u32,
    status_text: String,
    raw_headers: String,
    response_headers: Vec<Header>,
    response_body: Vec<u8>,
    /// How much of `response_body` was already handed out.
    read: usize,
    response_ready: bool,
    stream: Option<TcpStream>,
    options: Vec<(u32, Vec<u8>)>,
}

enum Handle {
    Session(Session),
    Connect(Connect),
    Request(Request),
}

static HANDLES: Mutex<Vec<(usize, Handle)>> = Mutex::new(Vec::new());
static NEXT_HANDLE: Mutex<usize> = Mutex::new(0x1000_0000);

fn handles() -> std::sync::MutexGuard<'static, Vec<(usize, Handle)>> {
    HANDLES.lock().unwrap_or_else(|e| e.into_inner())
}

fn insert(handle: Handle) -> usize {
    let mut next = NEXT_HANDLE.lock().unwrap_or_else(|e| e.into_inner());
    let id = *next;
    *next += 0x10;
    handles().push((id, handle));
    id
}

fn with_handle<T>(id: usize, f: impl FnOnce(&mut Handle) -> T) -> Option<T> {
    let mut all = handles();
    all.iter_mut().find(|(h, _)| *h == id).map(|(_, h)| f(h))
}

/// The connect handle's host/port and its session's timeouts, read under one lock (the handle
/// table's mutex is not reentrant, so the send path must not nest `with_handle` calls).
fn connect_info(connect: usize) -> Option<(String, u16, Timeouts)> {
    let all = handles();
    let entry = all.iter().find(|(h, _)| *h == connect)?;
    let Handle::Connect(c) = &entry.1 else {
        return None;
    };
    let session = all.iter().find(|(h, _)| *h == c.session)?;
    let Handle::Session(s) = &session.1 else {
        return None;
    };
    Some((c.host.clone(), c.port, s.timeouts))
}

fn invalid_handle() -> i32 {
    set_last_error(ERROR_INVALID_HANDLE);
    0
}

fn wrong_handle_type() -> i32 {
    set_last_error(ERROR_WINHTTP_INCORRECT_HANDLE_TYPE);
    0
}

/// The UTF-8 text of a wide string and its code-unit length (without the NUL).
unsafe fn wide_text(p: *const u16, len: u32) -> Vec<u16> {
    if p.is_null() {
        return Vec::new();
    }
    let n = if len == 0xFFFF_FFFF {
        let mut n = 0;
        while unsafe { *p.add(n) } != 0 {
            n += 1;
            if n > 1 << 20 {
                break;
            }
        }
        n
    } else {
        len as usize
    };
    unsafe { std::slice::from_raw_parts(p, n) }.to_vec()
}

fn utf8(units: &[u16]) -> String {
    String::from_utf16_lossy(units)
}

fn utf16(text: &str) -> Vec<u16> {
    text.encode_utf16().collect()
}

/// Copies `units` (and its NUL) into a caller's buffer sized `capacity` code units; reports the
/// needed size when the buffer is too small, the `WinHttpQueryHeaders`/`WinHttpQueryOption`
/// two-call contract.
unsafe fn copy_wide(units: &[u16], buffer: *mut u16, capacity: *mut u32, as_number: bool) -> i32 {
    let needed = (units.len() + 1) as u32;
    if buffer.is_null() || capacity.is_null() {
        if !capacity.is_null() {
            unsafe { *capacity = needed };
        }
        if buffer.is_null() && !capacity.is_null() {
            return 1;
        }
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    }
    let given = unsafe { *capacity };
    if given < needed {
        unsafe { *capacity = needed };
        set_last_error(ERROR_INSUFFICIENT_BUFFER);
        return 0;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(units.as_ptr(), buffer, units.len());
        *buffer.add(units.len()) = 0;
        *capacity = needed;
        let _ = as_number;
    }
    1
}

/// One parsed URL.
#[derive(Default, Debug)]
pub struct Url {
    pub scheme: String,
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: String,
    pub path: String,
    pub extra: String,
    pub secure: bool,
}

/// Parses `http`/`https` URLs (`scheme://[user[:pass]@]host[:port][/path][?extra]`).
pub fn parse_url(text: &str) -> Option<Url> {
    let (scheme, rest) = text.split_once("://")?;
    let secure = match scheme.to_ascii_lowercase().as_str() {
        "http" => false,
        "https" => true,
        _ => return None,
    };
    // authority ends at the first '/', '?' or '#'
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(end);
    if authority.is_empty() {
        return None;
    }
    let (userinfo, hostport) = match authority.rsplit_once('@') {
        Some((u, h)) => (Some(u), h),
        None => (None, authority),
    };
    let (host, port) = if let Some(stripped) = hostport.strip_prefix('[') {
        // bracketed IPv6 literal
        let (host, after) = stripped.split_once(']')?;
        let port = after
            .strip_prefix(':')
            .map_or(0, |p| p.parse().ok().unwrap_or(0));
        (host.to_string(), port)
    } else {
        match hostport.rsplit_once(':') {
            Some((h, p)) if p.chars().all(|c| c.is_ascii_digit()) && !p.is_empty() => {
                (h.to_string(), p.parse().ok().unwrap_or(0))
            }
            _ => (hostport.to_string(), 0),
        }
    };
    if host.is_empty() {
        return None;
    }
    let port = if port == 0 {
        if secure {
            443
        } else {
            80
        }
    } else {
        port
    };
    let (path, extra) = match tail.find('?') {
        Some(i) => (&tail[..i], &tail[i..]),
        None => (tail, ""),
    };
    let (mut user, mut password) = (String::new(), String::new());
    if let Some(userinfo) = userinfo {
        match userinfo.split_once(':') {
            Some((u, p)) => {
                user = u.to_string();
                password = p.to_string();
            }
            None => user = userinfo.to_string(),
        }
    }
    Some(Url {
        scheme: scheme.to_string(),
        host,
        port,
        user,
        password,
        path: if path.is_empty() {
            "/".to_string()
        } else {
            path.to_string()
        },
        extra: extra.to_string(),
        secure,
    })
}

/// The Win64 `URL_COMPONENTS` layout (104 bytes): the size, then the string/length pairs.
#[repr(C)]
struct UrlComponents {
    struct_size: u32,
    _pad: u32,
    scheme: *mut u16,
    scheme_length: u32,
    scheme_number: i32,
    host_name: *mut u16,
    host_name_length: u32,
    port: u16,
    _pad2: [u8; 6],
    user_name: *mut u16,
    user_name_length: u32,
    _pad3: [u8; 4],
    password: *mut u16,
    password_length: u32,
    _pad4: [u8; 4],
    url_path: *mut u16,
    url_path_length: u32,
    _pad5: [u8; 4],
    extra_info: *mut u16,
    extra_info_length: u32,
    _pad6: [u8; 4],
}

/// Fills one component into the caller's `dw*Length`-sized buffer, setting the length.
unsafe fn put_component(text: &str, target: *mut u16, length: *mut u32, escape: bool) -> bool {
    let _ = escape;
    let units: Vec<u16> = utf16(text);
    let needed = (units.len() + 1) as u32;
    if length.is_null() {
        return false;
    }
    if target.is_null() {
        // length-only mode
        unsafe { *length = units.len() as u32 };
        return true;
    }
    let capacity = unsafe { *length };
    unsafe { *length = units.len() as u32 };
    if capacity < needed {
        return false;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(units.as_ptr(), target, units.len());
        *target.add(units.len()) = 0;
    }
    true
}

fn connect_socket(url: &Url, timeouts: &Timeouts) -> Result<TcpStream, u32> {
    let addr = format!("{}:{}", url.host, url.port);
    let addrs: Vec<SocketAddr> = match addr.to_socket_addrs() {
        Ok(a) => a.collect(),
        Err(_) => return Err(ERROR_WINHTTP_NAME_NOT_RESOLVED),
    };
    let Some(addr) = addrs.first() else {
        return Err(ERROR_WINHTTP_NAME_NOT_RESOLVED);
    };
    let timeout = if timeouts.connect > 0 {
        Duration::from_millis(timeouts.connect as u64)
    } else {
        Duration::from_secs(60)
    };
    match TcpStream::connect_timeout(addr, timeout) {
        Ok(s) => Ok(s),
        Err(e) => Err(match e.kind() {
            std::io::ErrorKind::ConnectionRefused => ERROR_WINHTTP_CANNOT_CONNECT,
            _ => ERROR_WINHTTP_CONNECTION_ERROR,
        }),
    }
}

/// A parsed response: the status code and text, the raw header block, the header list, the body.
type Response = (u32, String, String, Vec<Header>, Vec<u8>);

/// Reads the response (status line, headers and the whole body) from `stream`.
fn read_response(stream: &mut TcpStream) -> Result<Response, u32> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 4096];
    // the header block ends at the first empty line
    let header_end = loop {
        if let Some(i) = find_header_end(&buffer) {
            break i;
        }
        match stream.read(&mut chunk) {
            Ok(0) => return Err(ERROR_WINHTTP_CONNECTION_ERROR),
            Ok(n) => buffer.extend_from_slice(&chunk[..n]),
            Err(_) => return Err(ERROR_WINHTTP_CONNECTION_ERROR),
        }
    };
    let head = String::from_utf8_lossy(&buffer[..header_end]).into_owned();
    let mut body = buffer[header_end..].to_vec();
    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap_or_default();
    let mut parts = status_line.splitn(3, ' ');
    let _version = parts.next();
    let status: u32 = parts
        .next()
        .and_then(|s| s.parse().ok())
        .ok_or(ERROR_WINHTTP_INTERNAL_ERROR)?;
    let status_text = parts.next().unwrap_or_default().to_string();
    let mut headers = Vec::new();
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            headers.push(Header {
                name: name.trim().to_string(),
                value: value.trim().to_string(),
            });
        }
    }
    let header = |name: &str| -> Option<&str> {
        headers
            .iter()
            .find(|h| h.name.eq_ignore_ascii_case(name))
            .map(|h| h.value.as_str())
    };
    let chunked =
        header("transfer-encoding").is_some_and(|v| v.to_ascii_lowercase().contains("chunked"));
    if chunked {
        // read chunk-size lines until a whole body is there
        loop {
            let (decoded, consumed, done) = decode_chunks(&body);
            if done {
                body = decoded;
                break;
            }
            let _ = consumed;
            match stream.read(&mut chunk) {
                Ok(0) => {
                    body = decoded;
                    break;
                }
                Ok(n) => body.extend_from_slice(&chunk[..n]),
                Err(_) => return Err(ERROR_WINHTTP_CONNECTION_ERROR),
            }
        }
    } else if let Some(len) = header("content-length").and_then(|v| v.parse::<usize>().ok()) {
        while body.len() < len {
            match stream.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => body.extend_from_slice(&chunk[..n]),
                Err(_) => return Err(ERROR_WINHTTP_CONNECTION_ERROR),
            }
        }
        body.truncate(len);
    } else {
        // read to EOF
        loop {
            match stream.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => body.extend_from_slice(&chunk[..n]),
                Err(_) => return Err(ERROR_WINHTTP_CONNECTION_ERROR),
            }
        }
    }
    let raw = head;
    Ok((status, status_text, raw, headers, body))
}

fn find_header_end(buffer: &[u8]) -> Option<usize> {
    buffer
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|i| i + 4)
}

/// Decodes complete chunks: returns the decoded bytes, the consumed prefix length, and whether the
/// terminating zero chunk was seen.
fn decode_chunks(data: &[u8]) -> (Vec<u8>, usize, bool) {
    let mut out = Vec::new();
    let mut pos = 0;
    loop {
        let Some(line_end) = data[pos..].windows(2).position(|w| w == b"\r\n") else {
            return (out, pos, false);
        };
        let size_text = String::from_utf8_lossy(&data[pos..pos + line_end]);
        let size = u32::from_str_radix(size_text.split(';').next().unwrap_or("0").trim(), 16);
        let Ok(size) = size else {
            return (out, pos, false);
        };
        pos += line_end + 2;
        if size == 0 {
            return (out, pos, true);
        }
        let size = size as usize;
        if data.len() < pos + size + 2 {
            return (out, pos - (line_end + 2), false);
        }
        out.extend_from_slice(&data[pos..pos + size]);
        pos += size + 2;
    }
}

fn header_units(header: &Header) -> String {
    format!("{}: {}\r\n", header.name, header.value)
}

/// Builds and sends the request head over the connection.
fn send_head(request: &mut Request, host: &str, port: u16) -> Result<(), u32> {
    let Some(stream) = request.stream.as_mut() else {
        return Err(ERROR_WINHTTP_INCORRECT_HANDLE_STATE);
    };
    let version = match request.version {
        0x0000_0100 => "HTTP/1.0",
        _ => "HTTP/1.1",
    };
    let mut head = format!("{} {} {}\r\n", request.verb, request.path, version);
    let mut has_host = false;
    for header in &request.headers {
        if header.name.eq_ignore_ascii_case("host") {
            has_host = true;
        }
        head.push_str(&header_units(header));
    }
    if !has_host {
        let default = if port == 80 {
            String::new()
        } else {
            format!(":{port}")
        };
        head.push_str(&format!("Host: {host}{default}\r\n"));
    }
    head.push_str("\r\n");
    if stream.write_all(head.as_bytes()).is_err() {
        return Err(ERROR_WINHTTP_CONNECTION_ERROR);
    }
    request.sent_head = true;
    Ok(())
}

fn flush_body(request: &mut Request) -> Result<(), u32> {
    let Some(stream) = request.stream.as_mut() else {
        return Err(ERROR_WINHTTP_INCORRECT_HANDLE_STATE);
    };
    if !request.body.is_empty() && stream.write_all(&request.body).is_err() {
        return Err(ERROR_WINHTTP_CONNECTION_ERROR);
    }
    if stream.flush().is_err() {
        return Err(ERROR_WINHTTP_CONNECTION_ERROR);
    }
    Ok(())
}

win32! {
    module "winhttp";

    // HINTERNET WinHttpOpen(LPCWSTR pszAgentW, DWORD dwAccessType, LPCWSTR pszProxyW,
    //     LPCWSTR pszProxyBypassW, DWORD dwFlags)
    Native fn WinHttpOpen(
        agent: *const u16,
        access_type: u32,
        proxy: *const u16,
        bypass: *const u16,
        flags: u32
    ) -> usize {
        let session = Session {
            agent: unsafe { wide_text(agent, 0xFFFF_FFFF) },
            access_type,
            proxy: unsafe { wide_text(proxy, 0xFFFF_FFFF) },
            bypass: unsafe { wide_text(bypass, 0xFFFF_FFFF) },
            flags,
            timeouts: Timeouts::default(),
            callback: 0,
            callback_flags: 0,
            options: Vec::new(),
        };
        insert(Handle::Session(session))
    }

    // HINTERNET WinHttpConnect(HINTERNET hSession, LPCWSTR pswzServerName, INTERNET_PORT nServerPort,
    //     DWORD dwReserved)
    Native fn WinHttpConnect(session: usize, host: *const u16, port: u16, _reserved: u32) -> usize {
        if host.is_null() {
            set_last_error(ERROR_INVALID_PARAMETER);
            return 0;
        }
        let session_id = match with_handle(session, |h| match h {
            Handle::Session(s) => Some((s.agent.clone(), s.timeouts)),
            _ => None,
        }) {
            Some(Some(_)) => session,
            Some(None) => return wrong_handle_type() as usize,
            None => return invalid_handle() as usize,
        };
        let host = utf8(&unsafe { wide_text(host, 0xFFFF_FFFF) });
        if host.is_empty() {
            set_last_error(ERROR_WINHTTP_INVALID_URL);
            return 0;
        }
        insert(Handle::Connect(Connect {
            session: session_id,
            host,
            port,
        }))
    }

    // HINTERNET WinHttpOpenRequest(HINTERNET hConnect, LPCWSTR pwszVerb, LPCWSTR pwszObjectName,
    //     LPCWSTR pwszVersion, LPCWSTR pwszReferrer, LPCWSTR *ppwszAcceptTypes, DWORD dwFlags)
    Native fn WinHttpOpenRequest(
        connect: usize,
        verb: *const u16,
        object: *const u16,
        version: *const u16,
        referrer: *const u16,
        _accept_types: usize,
        flags: u32
    ) -> usize {
        match with_handle(connect, |h| matches!(h, Handle::Connect(_))) {
            Some(true) => {}
            Some(false) => return wrong_handle_type() as usize,
            None => return invalid_handle() as usize,
        }
        let verb = if verb.is_null() {
            "GET".to_string()
        } else {
            utf8(&unsafe { wide_text(verb, 0xFFFF_FFFF) })
        };
        let object = if object.is_null() {
            "/".to_string()
        } else {
            utf8(&unsafe { wide_text(object, 0xFFFF_FFFF) })
        };
        let version = if version.is_null() {
            0x0000_0101
        } else {
            let text = utf8(&unsafe { wide_text(version, 0xFFFF_FFFF) });
            if text == "HTTP/1.0" {
                0x0000_0100
            } else {
                0x0000_0101
            }
        };
        let _ = referrer;
        let request = Request {
            connect,
            verb,
            path: object,
            version,
            flags,
            headers: Vec::new(),
            body: Vec::new(),
            sent_head: false,
            status: 0,
            status_text: String::new(),
            raw_headers: String::new(),
            response_headers: Vec::new(),
            response_body: Vec::new(),
            read: 0,
            response_ready: false,
            stream: None,
            options: Vec::new(),
        };
        insert(Handle::Request(request))
    }

    // BOOL WinHttpAddRequestHeaders(HINTERNET hRequest, LPCWSTR lpszHeaders, DWORD dwHeadersLength,
    //     DWORD dwModifiers)
    Native fn WinHttpAddRequestHeaders(
        request: usize,
        headers: *const u16,
        length: u32,
        modifiers: u32
    ) -> i32 {
        let text = utf8(&unsafe { wide_text(headers, length) });
        let parsed: Vec<Header> = text
            .split(['\r', '\n'])
            .filter(|line| !line.trim().is_empty())
            .filter_map(|line| {
                line.split_once(':').map(|(n, v)| Header {
                    name: n.trim().to_string(),
                    value: v.trim().to_string(),
                })
            })
            .collect();
        match with_handle(request, |h| match h {
            Handle::Request(r) => {
                let replace = modifiers & WINHTTP_ADDREQ_FLAG_REPLACE != 0;
                for header in parsed {
                    if replace {
                        r.headers
                            .retain(|h| !h.name.eq_ignore_ascii_case(&header.name));
                    }
                    r.headers.push(header);
                }
                1
            }
            _ => wrong_handle_type(),
        }) {
            Some(v) => v,
            None => invalid_handle(),
        }
    }

    // BOOL WinHttpSendRequest(HINTERNET hRequest, LPCWSTR lpszHeaders, DWORD dwHeadersLength,
    //     LPVOID lpOptional, DWORD dwOptionalLength, DWORD dwTotalLength, DWORD_PTR dwContext)
    Native fn WinHttpSendRequest(
        request: usize,
        headers: *const u16,
        headers_length: u32,
        optional: *const u8,
        optional_length: u32,
        _total_length: u32,
        _context: usize
    ) -> i32 {
        let extra = utf8(&unsafe { wide_text(headers, headers_length) });
        let extra_headers: Vec<Header> = extra
            .split(['\r', '\n'])
            .filter(|line| !line.trim().is_empty())
            .filter_map(|line| {
                line.split_once(':').map(|(n, v)| Header {
                    name: n.trim().to_string(),
                    value: v.trim().to_string(),
                })
            })
            .collect();
        let optional = if optional.is_null() || optional_length == 0 {
            Vec::new()
        } else {
            unsafe { std::slice::from_raw_parts(optional, optional_length as usize) }.to_vec()
        };
        // the connect and session handles are resolved under their own lock before the request's
        let connect = match with_handle(request, |h| match h {
            Handle::Request(r) => Some(r.connect),
            _ => None,
        }) {
            Some(Some(c)) => c,
            Some(None) => return wrong_handle_type(),
            None => return invalid_handle(),
        };
        let Some((host, port, timeouts)) = connect_info(connect) else {
            set_last_error(ERROR_WINHTTP_INCORRECT_HANDLE_STATE);
            return 0;
        };
        let result = with_handle(request, |h| {
            let Handle::Request(r) = h else {
                return wrong_handle_type();
            };
            r.headers.extend(extra_headers);
            if !optional.is_empty() {
                r.body.extend_from_slice(&optional);
            }
            if r.flags & WINHTTP_FLAG_SECURE != 0 {
                set_last_error(ERROR_WINHTTP_SECURE_FAILURE);
                return 0;
            }
            let url = Url {
                scheme: "http".to_string(),
                host: host.clone(),
                port: if port == 0 || port == u16::MAX { 80 } else { port },
                ..Default::default()
            };
            let stream = match connect_socket(&url, &timeouts) {
                Ok(s) => s,
                Err(code) => {
                    set_last_error(code);
                    return 0;
                }
            };
            let write_timeout = if timeouts.send > 0 {
                Some(Duration::from_millis(timeouts.send as u64))
            } else {
                None
            };
            let read_timeout = if timeouts.receive > 0 {
                Some(Duration::from_millis(timeouts.receive as u64))
            } else {
                None
            };
            let _ = stream.set_write_timeout(write_timeout);
            let _ = stream.set_read_timeout(read_timeout);
            r.stream = Some(stream);
            if let Err(code) = send_head(r, &host, url.port) {
                set_last_error(code);
                return 0;
            }
            1
        });
        match result {
            Some(v) => v,
            None => invalid_handle(),
        }
    }

    // BOOL WinHttpWriteData(HINTERNET hRequest, LPCVOID lpBuffer, DWORD dwNumberOfBytesToWrite,
    //     LPDWORD lpdwNumberOfBytesWritten)
    Native fn WinHttpWriteData(
        request: usize,
        buffer: *const u8,
        length: u32,
        written: *mut u32
    ) -> i32 {
        if buffer.is_null() && length != 0 {
            set_last_error(ERROR_INVALID_PARAMETER);
            return 0;
        }
        let result = with_handle(request, |h| {
            let Handle::Request(r) = h else {
                return wrong_handle_type();
            };
            let bytes = if length == 0 {
                Vec::new()
            } else {
                unsafe { std::slice::from_raw_parts(buffer, length as usize) }.to_vec()
            };
            r.body.extend_from_slice(&bytes);
            if !written.is_null() {
                unsafe { *written = length };
            }
            1
        });
        match result {
            Some(v) => v,
            None => invalid_handle(),
        }
    }

    // BOOL WinHttpReceiveResponse(HINTERNET hRequest, LPVOID lpReserved)
    Native fn WinHttpReceiveResponse(request: usize, _reserved: *mut std::ffi::c_void) -> i32 {
        let result = with_handle(request, |h| {
            let Handle::Request(r) = h else {
                return wrong_handle_type();
            };
            if r.response_ready {
                return 1;
            }
            if !r.sent_head {
                set_last_error(ERROR_WINHTTP_INCORRECT_HANDLE_STATE);
                return 0;
            }
            if let Err(code) = flush_body(r) {
                set_last_error(code);
                return 0;
            }
            let Some(stream) = r.stream.as_mut() else {
                set_last_error(ERROR_WINHTTP_INCORRECT_HANDLE_STATE);
                return 0;
            };
            match read_response(stream) {
                Ok((status, status_text, raw, headers, body)) => {
                    r.status = status;
                    r.status_text = status_text;
                    r.raw_headers = raw;
                    r.response_headers = headers;
                    r.response_body = body;
                    r.read = 0;
                    r.response_ready = true;
                    1
                }
                Err(code) => {
                    set_last_error(code);
                    0
                }
            }
        });
        match result {
            Some(v) => v,
            None => invalid_handle(),
        }
    }

    // BOOL WinHttpQueryHeaders(HINTERNET hRequest, DWORD dwInfoLevel, LPCWSTR pwszName,
    //     LPVOID lpBuffer, LPDWORD lpdwBufferLength, LPDWORD lpdwIndex)
    Native fn WinHttpQueryHeaders(
        request: usize,
        info_level: u32,
        name: *const u16,
        buffer: *mut std::ffi::c_void,
        buffer_length: *mut u32,
        index: *mut u32
    ) -> i32 {
        let result = with_handle(request, |h| {
            let Handle::Request(r) = h else {
                return wrong_handle_type();
            };
            if !r.response_ready {
                set_last_error(ERROR_WINHTTP_INCORRECT_HANDLE_STATE);
                return 0;
            }
            let number = info_level & WINHTTP_QUERY_FLAG_NUMBER != 0;
            let level = info_level & !(WINHTTP_QUERY_FLAG_NUMBER | WINHTTP_QUERY_FLAG_NUMBER64);
            if number {
                // the numeric forms hand the value out as a DWORD (or a DWORD64), not as text
                let wide = info_level & WINHTTP_QUERY_FLAG_NUMBER64 != 0;
                let size = if wide {
                    std::mem::size_of::<u64>() as u32
                } else {
                    std::mem::size_of::<u32>() as u32
                };
                if buffer_length.is_null() {
                    set_last_error(ERROR_INVALID_PARAMETER);
                    return 0;
                }
                let given = unsafe { *buffer_length };
                unsafe { *buffer_length = size };
                if buffer.is_null() || given < size {
                    set_last_error(ERROR_INSUFFICIENT_BUFFER);
                    return 0;
                }
                let value = match level {
                    WINHTTP_QUERY_STATUS_CODE => r.status as u64,
                    _ => {
                        set_last_error(ERROR_WINHTTP_INVALID_OPTION);
                        return 0;
                    }
                };
                unsafe {
                    if wide {
                        buffer.cast::<u64>().write(value);
                    } else {
                        buffer.cast::<u32>().write(value as u32);
                    }
                }
                return 1;
            }
            let text = match level {
                WINHTTP_QUERY_STATUS_CODE if number => r.status.to_string(),
                WINHTTP_QUERY_STATUS_CODE => r.status.to_string(),
                WINHTTP_QUERY_STATUS_TEXT => r.status_text.clone(),
                WINHTTP_QUERY_RAW_HEADERS | WINHTTP_QUERY_RAW_HEADERS_CRLF => r
                    .response_headers
                    .iter()
                    .map(header_units)
                    .collect::<String>(),
                _ => {
                    if name.is_null() {
                        set_last_error(ERROR_WINHTTP_INVALID_OPTION);
                        return 0;
                    }
                    let wanted = utf8(&unsafe { wide_text(name, 0xFFFF_FFFF) });
                    match r
                        .response_headers
                        .iter()
                        .find(|h| h.name.eq_ignore_ascii_case(&wanted))
                    {
                        Some(h) => h.value.clone(),
                        None => {
                            set_last_error(ERROR_WINHTTP_INVALID_OPTION);
                            return 0;
                        }
                    }
                }
            };
            if info_level == WINHTTP_QUERY_STATUS_CODE && !number {
                // the status code is a number: the DWORD form is what callers ask for
            }
            let _ = index;
            let units = utf16(&text);
            unsafe { copy_wide(&units, buffer.cast::<u16>(), buffer_length, number) }
        });
        match result {
            Some(v) => v,
            None => invalid_handle(),
        }
    }

    // BOOL WinHttpQueryDataAvailable(HINTERNET hRequest, LPDWORD lpdwNumberOfBytesAvailable)
    Native fn WinHttpQueryDataAvailable(request: usize, available: *mut u32) -> i32 {
        if available.is_null() {
            set_last_error(ERROR_INVALID_PARAMETER);
            return 0;
        }
        let result = with_handle(request, |h| {
            let Handle::Request(r) = h else {
                return wrong_handle_type();
            };
            if !r.response_ready {
                set_last_error(ERROR_WINHTTP_INCORRECT_HANDLE_STATE);
                return 0;
            }
            unsafe { *available = (r.response_body.len() - r.read) as u32 };
            1
        });
        match result {
            Some(v) => v,
            None => invalid_handle(),
        }
    }

    // BOOL WinHttpReadData(HINTERNET hRequest, LPVOID lpBuffer, DWORD dwNumberOfBytesToRead,
    //     LPDWORD lpdwNumberOfBytesRead)
    Native fn WinHttpReadData(
        request: usize,
        buffer: *mut u8,
        length: u32,
        read: *mut u32
    ) -> i32 {
        if buffer.is_null() {
            set_last_error(ERROR_INVALID_PARAMETER);
            return 0;
        }
        let result = with_handle(request, |h| {
            let Handle::Request(r) = h else {
                return wrong_handle_type();
            };
            if !r.response_ready {
                set_last_error(ERROR_WINHTTP_INCORRECT_HANDLE_STATE);
                return 0;
            }
            let available = r.response_body.len() - r.read;
            let n = available.min(length as usize);
            if n > 0 {
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        r.response_body[r.read..].as_ptr(),
                        buffer,
                        n,
                    )
                };
            }
            r.read += n;
            if !read.is_null() {
                unsafe { *read = n as u32 };
            }
            1
        });
        match result {
            Some(v) => v,
            None => invalid_handle(),
        }
    }

    // BOOL WinHttpQueryOption(HINTERNET hInternet, DWORD dwOption, LPVOID lpBuffer,
    //     LPDWORD lpdwBufferLength)
    Native fn WinHttpQueryOption(
        handle: usize,
        option: u32,
        buffer: *mut std::ffi::c_void,
        length: *mut u32
    ) -> i32 {
        let stored = with_handle(handle, |h| match h {
            Handle::Session(s) => Some(s.options.iter().rev().find(|(o, _)| *o == option).map(|(_, v)| v.clone())),
            Handle::Request(r) => Some(r.options.iter().rev().find(|(o, _)| *o == option).map(|(_, v)| v.clone())),
            Handle::Connect(_) => None,
        });
        match stored {
            None => invalid_handle(),
            Some(None) => wrong_handle_type(),
            Some(Some(None)) => {
                set_last_error(ERROR_WINHTTP_INVALID_OPTION);
                0
            }
            Some(Some(Some(bytes))) => {
                if length.is_null() {
                    set_last_error(ERROR_INVALID_PARAMETER);
                    return 0;
                }
                let given = unsafe { *length };
                unsafe { *length = bytes.len() as u32 };
                if buffer.is_null() {
                    return 1;
                }
                if given < bytes.len() as u32 {
                    set_last_error(ERROR_INSUFFICIENT_BUFFER);
                    return 0;
                }
                unsafe {
                    std::ptr::copy_nonoverlapping(bytes.as_ptr(), buffer.cast::<u8>(), bytes.len())
                };
                1
            }
        }
    }

    // BOOL WinHttpSetOption(HINTERNET hInternet, DWORD dwOption, LPVOID lpBuffer,
    //     DWORD dwBufferLength)
    Native fn WinHttpSetOption(
        handle: usize,
        option: u32,
        buffer: *const std::ffi::c_void,
        length: u32
    ) -> i32 {
        let bytes = if buffer.is_null() || length == 0 {
            Vec::new()
        } else {
            unsafe { std::slice::from_raw_parts(buffer.cast::<u8>(), length as usize) }.to_vec()
        };
        match with_handle(handle, |h| match h {
            Handle::Session(s) => {
                s.options.retain(|(o, _)| *o != option);
                s.options.push((option, bytes.clone()));
                1
            }
            Handle::Request(r) => {
                r.options.retain(|(o, _)| *o != option);
                r.options.push((option, bytes.clone()));
                1
            }
            Handle::Connect(_) => wrong_handle_type(),
        }) {
            Some(v) => v,
            None => invalid_handle(),
        }
    }

    // BOOL WinHttpQueryOption's session form is above; the callback registration answers the old one
    Native fn WinHttpSetStatusCallback(
        handle: usize,
        callback: usize,
        callback_flags: u32,
        _reserved: usize
    ) -> usize {
        match with_handle(handle, |h| match h {
            Handle::Session(s) => {
                let old = s.callback;
                s.callback = callback;
                s.callback_flags = callback_flags;
                old
            }
            _ => 0,
        }) {
            Some(v) => v,
            None => {
                set_last_error(ERROR_INVALID_HANDLE);
                0
            }
        }
    }

    // BOOL WinHttpSetTimeouts(HINTERNET hInternet, int nResolveTimeout, int nConnectTimeout,
    //     int nSendTimeout, int nReceiveTimeout)
    Native fn WinHttpSetTimeouts(
        handle: usize,
        resolve: i32,
        connect: i32,
        send: i32,
        receive: i32
    ) -> i32 {
        if resolve < 0 || connect < 0 || send < 0 || receive < 0 {
            set_last_error(ERROR_INVALID_PARAMETER);
            return 0;
        }
        match with_handle(handle, |h| match h {
            Handle::Session(s) => {
                s.timeouts = Timeouts {
                    resolve,
                    connect,
                    send,
                    receive,
                };
                1
            }
            _ => wrong_handle_type(),
        }) {
            Some(v) => v,
            None => invalid_handle(),
        }
    }

    // BOOL WinHttpCloseHandle(HINTERNET hInternet)
    Native fn WinHttpCloseHandle(handle: usize) -> i32 {
        let mut all = handles();
        let before = all.len();
        all.retain(|(h, _)| *h != handle);
        if all.len() == before {
            set_last_error(ERROR_INVALID_HANDLE);
            return 0;
        }
        1
    }

    // BOOL WinHttpCrackUrl(LPCWSTR pwszUrl, DWORD dwUrlLength, DWORD dwFlags,
    //     LPURL_COMPONENTS lpUrlComponents)
    Native fn WinHttpCrackUrl(
        url: *const u16,
        length: u32,
        _flags: u32,
        components: *mut std::ffi::c_void
    ) -> i32 {
        if url.is_null() || components.is_null() {
            set_last_error(ERROR_INVALID_PARAMETER);
            return 0;
        }
        let text = utf8(&unsafe { wide_text(url, length) });
        let Some(parsed) = parse_url(&text) else {
            set_last_error(if text.contains("://") {
                ERROR_WINHTTP_UNRECOGNIZED_SCHEME
            } else {
                ERROR_WINHTTP_INVALID_URL
            });
            return 0;
        };
        let c = components.cast::<UrlComponents>();
        unsafe {
            let escape = _flags & ICU_ESCAPE != 0;
            let _ = _flags & ICU_DECODE;
            let mut ok = put_component(&parsed.scheme, (*c).scheme, &mut (*c).scheme_length, escape);
            ok &= put_component(&parsed.host, (*c).host_name, &mut (*c).host_name_length, escape);
            ok &= put_component(&parsed.user, (*c).user_name, &mut (*c).user_name_length, escape);
            ok &= put_component(&parsed.password, (*c).password, &mut (*c).password_length, escape);
            let path = parsed.path.clone();
            ok &= put_component(&path, (*c).url_path, &mut (*c).url_path_length, escape);
            ok &= put_component(
                &parsed.extra,
                (*c).extra_info,
                &mut (*c).extra_info_length,
                escape,
            );
            if ok {
                (*c).port = parsed.port;
                (*c).scheme_number = match parsed.scheme.to_ascii_lowercase().as_str() {
                    "http" => 2,  // INTERNET_SCHEME_HTTP
                    "https" => 3, // INTERNET_SCHEME_HTTPS
                    _ => 1,
                };
            }
            if ok {
                1
            } else {
                set_last_error(ERROR_INSUFFICIENT_BUFFER);
                0
            }
        }
    }

    // ---- proxy settings and WebSockets: a client that speaks only through a direct connection.
    // The host has no proxy and no script to fetch, so the proxy queries answer "direct" and a
    // WebSocket upgrade (which needs a response) is refused like any request that did not run.
    Native fn WinHttpGetIEProxyConfigForCurrentUser(cfg: *mut u8) -> i32 {
        if cfg.is_null() {
            set_last_error(ERROR_INVALID_PARAMETER);
            return 0;
        }
        unsafe { std::ptr::write_bytes(cfg, 0, 32) };
        1
    }
    Native fn WinHttpGetDefaultProxyConfiguration(info: *mut u8) -> i32 {
        if info.is_null() {
            set_last_error(ERROR_INVALID_PARAMETER);
            return 0;
        }
        unsafe { std::ptr::write_bytes(info, 0, 24) };
        unsafe { (info as *mut u32).write_unaligned(1) }; // WINHTTP_ACCESS_TYPE_NO_PROXY
        1
    }
    Native fn WinHttpGetProxyForUrl(session: usize, url: *const u16, _opts: *const u8, _info: *mut u8) -> i32 {
        if session == 0 || url.is_null() {
            set_last_error(ERROR_INVALID_PARAMETER);
            return 0;
        }
        set_last_error(12180); // ERROR_WINHTTP_AUTODETECTION_FAILED: no script to find
        0
    }
    Native fn WinHttpWebSocketCompleteUpgrade(_req: usize, _ctx: usize) -> usize {
        set_last_error(ERROR_WINHTTP_INCORRECT_HANDLE_STATE);
        0
    }
    Native fn WinHttpWebSocketSend(_s: usize, _ty: u32, _buf: *const u8, _n: u32) -> u32 {
        12001 // ERROR_WINHTTP_INVALID_HANDLE
    }
    Native fn WinHttpWebSocketReceive(_s: usize, _buf: *mut u8, _n: u32, _read: *mut u32, _ty: *mut u32) -> u32 {
        12001
    }
    Native fn WinHttpWebSocketShutdown(_s: usize, _status: u16, _reason: *const u8, _n: u32) -> u32 {
        12001
    }
    Native fn WinHttpWebSocketClose(_s: usize, _status: u16, _reason: *const u8, _n: u32) -> u32 {
        12001
    }
    Native fn WinHttpWebSocketQueryCloseStatus(_s: usize, _status: *mut u16, _reason: *mut u8, _n: u32, _len: *mut u32) -> u32 {
        12001
    }

}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api_ms_win_core_errorhandling::GetLastError;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    fn serve(response: &'static str) -> u16 {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut buffer = Vec::new();
            let mut chunk = [0u8; 1024];
            // read the request head
            while find_header_end(&buffer).is_none() {
                let n = socket.read(&mut chunk).unwrap();
                if n == 0 {
                    return;
                }
                buffer.extend_from_slice(&chunk[..n]);
            }
            let head_end = find_header_end(&buffer).unwrap();
            let head = String::from_utf8_lossy(&buffer[..head_end]).to_lowercase();
            // read a content-length body if the request has one
            if let Some(line) = head
                .split("\r\n")
                .find(|l| l.starts_with("content-length:"))
            {
                let len: usize = line.split(':').nth(1).unwrap().trim().parse().unwrap();
                while buffer.len() < head_end + len {
                    let n = socket.read(&mut chunk).unwrap();
                    if n == 0 {
                        break;
                    }
                    buffer.extend_from_slice(&chunk[..n]);
                }
            }
            socket.write_all(response.as_bytes()).unwrap();
            let _ = socket.flush();
        });
        port
    }

    #[test]
    fn a_get_request_is_read() {
        let port = serve("HTTP/1.1 200 OK\r\nContent-Length: 5\r\nX-Test: yes\r\n\r\nhello");
        unsafe {
            let session = WinHttpOpen(
                wide("test").as_ptr(),
                0,
                std::ptr::null(),
                std::ptr::null(),
                0,
            );
            assert_ne!(session, 0);
            let host = wide("127.0.0.1");
            let connect = WinHttpConnect(session, host.as_ptr(), port, 0);
            assert_ne!(connect, 0);
            let get = wide("GET");
            let path = wide("/index");
            let request = WinHttpOpenRequest(
                connect,
                get.as_ptr(),
                path.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                0,
            );
            assert_ne!(request, 0);
            assert_eq!(
                WinHttpSendRequest(request, std::ptr::null(), 0, std::ptr::null(), 0, 0, 0),
                1
            );
            assert_eq!(WinHttpReceiveResponse(request, std::ptr::null_mut()), 1);
            // status code, status text and a header
            let mut status = 0u32;
            let mut size = 4u32;
            assert_eq!(
                WinHttpQueryHeaders(
                    request,
                    WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                    std::ptr::null(),
                    (&mut status as *mut u32).cast(),
                    &mut size,
                    std::ptr::null_mut(),
                ),
                1
            );
            assert_eq!(status, 200);
            let name = wide("X-Test");
            let mut value = [0u16; 8];
            let mut size = 8u32;
            assert_eq!(
                WinHttpQueryHeaders(
                    request,
                    0,
                    name.as_ptr(),
                    value.as_mut_ptr().cast(),
                    &mut size,
                    std::ptr::null_mut(),
                ),
                1
            );
            assert_eq!(utf8(&value[..3]), "yes");
            // the body
            let mut available = 0u32;
            assert_eq!(WinHttpQueryDataAvailable(request, &mut available), 1);
            assert_eq!(available, 5);
            let mut body = [0u8; 8];
            let mut read = 0u32;
            assert_eq!(WinHttpReadData(request, body.as_mut_ptr(), 8, &mut read), 1);
            assert_eq!(&body[..read as usize], b"hello");
            let mut available = 1u32;
            assert_eq!(WinHttpQueryDataAvailable(request, &mut available), 1);
            assert_eq!(available, 0);
            assert_eq!(WinHttpCloseHandle(request), 1);
            assert_eq!(WinHttpCloseHandle(connect), 1);
            assert_eq!(WinHttpCloseHandle(session), 1);
            // a closed handle is invalid
            assert_eq!(WinHttpCloseHandle(session), 0);
            assert_eq!(GetLastError(), ERROR_INVALID_HANDLE);
        }
    }

    #[test]
    fn a_post_body_reaches_the_server() {
        let port = serve("HTTP/1.1 204 No Content\r\nContent-Length: 0\r\n\r\n");
        unsafe {
            let session = WinHttpOpen(std::ptr::null(), 0, std::ptr::null(), std::ptr::null(), 0);
            let host = wide("127.0.0.1");
            let connect = WinHttpConnect(session, host.as_ptr(), port, 0);
            let post = wide("POST");
            let path = wide("/submit");
            let request = WinHttpOpenRequest(
                connect,
                post.as_ptr(),
                path.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                0,
            );
            let mut head = wide("Content-Type: text/plain\r\nContent-Length: 3\r\n");
            assert_eq!(
                WinHttpAddRequestHeaders(
                    request,
                    head.as_mut_ptr(),
                    (head.len() - 1) as u32,
                    WINHTTP_ADDREQ_FLAG_ADD,
                ),
                1
            );
            assert_eq!(
                WinHttpSendRequest(request, std::ptr::null(), 0, std::ptr::null(), 0, 0, 0),
                1
            );
            let body = b"abc";
            let mut written = 0u32;
            assert_eq!(WinHttpWriteData(request, body.as_ptr(), 3, &mut written), 1);
            assert_eq!(written, 3);
            assert_eq!(WinHttpReceiveResponse(request, std::ptr::null_mut()), 1);
            let mut status = 0u32;
            let mut size = 4u32;
            assert_eq!(
                WinHttpQueryHeaders(
                    request,
                    WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                    std::ptr::null(),
                    (&mut status as *mut u32).cast(),
                    &mut size,
                    std::ptr::null_mut(),
                ),
                1
            );
            assert_eq!(status, 204);
            WinHttpCloseHandle(request);
            WinHttpCloseHandle(connect);
            WinHttpCloseHandle(session);
        }
    }

    #[test]
    fn urls_are_cracked() {
        let mut url = wide("https://user:pass@example.com:8443/a/b?q=1");
        let mut scheme = [0u16; 8];
        let mut host = [0u16; 16];
        let mut user = [0u16; 8];
        let mut password = [0u16; 8];
        let mut path = [0u16; 8];
        let mut extra = [0u16; 8];
        let mut c: UrlComponents = unsafe { std::mem::zeroed() };
        c.struct_size = std::mem::size_of::<UrlComponents>() as u32;
        c.scheme = scheme.as_mut_ptr();
        c.scheme_length = scheme.len() as u32;
        c.host_name = host.as_mut_ptr();
        c.host_name_length = host.len() as u32;
        c.user_name = user.as_mut_ptr();
        c.user_name_length = user.len() as u32;
        c.password = password.as_mut_ptr();
        c.password_length = password.len() as u32;
        c.url_path = path.as_mut_ptr();
        c.url_path_length = path.len() as u32;
        c.extra_info = extra.as_mut_ptr();
        c.extra_info_length = extra.len() as u32;
        assert_eq!(
            unsafe {
                WinHttpCrackUrl(
                    url.as_mut_ptr(),
                    (url.len() - 1) as u32,
                    0,
                    (&mut c as *mut UrlComponents).cast(),
                )
            },
            1
        );
        {
            assert_eq!(c.scheme_number, 3, "https");
            assert_eq!(c.scheme_length, 5);
            assert_eq!(String::from_utf16_lossy(&scheme[..5]), "https");
            assert_eq!(c.host_name_length, 11);
            assert_eq!(String::from_utf16_lossy(&host[..11]), "example.com");
            assert_eq!(c.port, 8443);
            assert_eq!(String::from_utf16_lossy(&user[..4]), "user");
            assert_eq!(String::from_utf16_lossy(&password[..4]), "pass");
            assert_eq!(c.url_path_length, 4);
            assert_eq!(String::from_utf16_lossy(&path[..4]), "/a/b");
            assert_eq!(c.extra_info_length, 4);
            assert_eq!(String::from_utf16_lossy(&extra[..4]), "?q=1");
        }
        // a bad scheme is an error
        let mut bad = wide("ftp://x/y");
        let mut components: UrlComponents = unsafe { std::mem::zeroed() };
        assert_eq!(
            unsafe {
                WinHttpCrackUrl(
                    bad.as_mut_ptr(),
                    (bad.len() - 1) as u32,
                    0,
                    (&mut components as *mut UrlComponents).cast(),
                )
            },
            0
        );
        assert_eq!(unsafe { GetLastError() }, ERROR_WINHTTP_UNRECOGNIZED_SCHEME);
    }

    #[test]
    fn a_secure_request_fails_at_send() {
        unsafe {
            let session = WinHttpOpen(std::ptr::null(), 0, std::ptr::null(), std::ptr::null(), 0);
            let host = wide("example.com");
            let connect = WinHttpConnect(session, host.as_ptr(), 443, 0);
            let get = wide("GET");
            let path = wide("/");
            let request = WinHttpOpenRequest(
                connect,
                get.as_ptr(),
                path.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                WINHTTP_FLAG_SECURE,
            );
            assert_eq!(
                WinHttpSendRequest(request, std::ptr::null(), 0, std::ptr::null(), 0, 0, 0),
                0
            );
            assert_eq!(GetLastError(), ERROR_WINHTTP_SECURE_FAILURE);
            WinHttpCloseHandle(request);
            WinHttpCloseHandle(connect);
            WinHttpCloseHandle(session);
        }
    }

    #[test]
    fn handles_and_options_are_validated() {
        unsafe {
            assert_eq!(WinHttpCloseHandle(0xDEAD), 0);
            assert_eq!(GetLastError(), ERROR_INVALID_HANDLE);
            let session = WinHttpOpen(std::ptr::null(), 0, std::ptr::null(), std::ptr::null(), 0);
            // timeouts are stored and validated
            assert_eq!(WinHttpSetTimeouts(session, 1, 2, 3, 4), 1);
            assert_eq!(WinHttpSetTimeouts(session, -1, 0, 0, 0), 0);
            assert_eq!(GetLastError(), ERROR_INVALID_PARAMETER);
            // options round-trip
            let value = 7u32;
            assert_eq!(
                WinHttpSetOption(
                    session,
                    99,
                    (&value as *const u32).cast(),
                    std::mem::size_of::<u32>() as u32
                ),
                1
            );
            let mut out = [0u8; 8];
            let mut size = 8u32;
            assert_eq!(
                WinHttpQueryOption(session, 99, out.as_mut_ptr().cast(), &mut size),
                1
            );
            assert_eq!(size, 4);
            assert_eq!(u32::from_ne_bytes(out[..4].try_into().unwrap()), 7);
            // an unknown option is an error
            let mut size = 8u32;
            assert_eq!(
                WinHttpQueryOption(session, 98, out.as_mut_ptr().cast(), &mut size),
                0
            );
            assert_eq!(GetLastError(), ERROR_WINHTTP_INVALID_OPTION);
            // the callback registration answers the previous one
            assert_eq!(WinHttpSetStatusCallback(session, 0x1234, 0, 0), 0);
            assert_eq!(WinHttpSetStatusCallback(session, 0, 0, 0), 0x1234);
            // a session handle is not a request handle
            assert_eq!(
                WinHttpSendRequest(session, std::ptr::null(), 0, std::ptr::null(), 0, 0, 0),
                0
            );
            assert_eq!(GetLastError(), ERROR_WINHTTP_INCORRECT_HANDLE_TYPE);
            WinHttpCloseHandle(session);
        }
    }

    #[test]
    fn chunked_bodies_are_decoded() {
        let port = serve(
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n",
        );
        unsafe {
            let session = WinHttpOpen(std::ptr::null(), 0, std::ptr::null(), std::ptr::null(), 0);
            let host = wide("127.0.0.1");
            let connect = WinHttpConnect(session, host.as_ptr(), port, 0);
            let get = wide("GET");
            let path = wide("/");
            let request = WinHttpOpenRequest(
                connect,
                get.as_ptr(),
                path.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                0,
            );
            assert_eq!(
                WinHttpSendRequest(request, std::ptr::null(), 0, std::ptr::null(), 0, 0, 0),
                1
            );
            assert_eq!(WinHttpReceiveResponse(request, std::ptr::null_mut()), 1);
            let mut available = 0u32;
            assert_eq!(WinHttpQueryDataAvailable(request, &mut available), 1);
            assert_eq!(available, 11);
            let mut body = [0u8; 16];
            let mut read = 0u32;
            assert_eq!(
                WinHttpReadData(request, body.as_mut_ptr(), 16, &mut read),
                1
            );
            assert_eq!(&body[..read as usize], b"hello world");
            WinHttpCloseHandle(request);
            WinHttpCloseHandle(connect);
            WinHttpCloseHandle(session);
        }
    }

    #[test]
    fn url_parsing_covers_the_forms() {
        let u = parse_url("http://example.com").unwrap();
        assert_eq!(
            (u.host.as_str(), u.port, u.path.as_str()),
            ("example.com", 80, "/")
        );
        let u = parse_url("https://example.com:8443/x?y=1").unwrap();
        assert_eq!(
            (u.port, u.path.as_str(), u.extra.as_str()),
            (8443, "/x", "?y=1")
        );
        assert_eq!((u.user.as_str(), u.password.as_str()), ("", ""));
        assert!(u.secure);
        let u = parse_url("http://u:p@h:81/").unwrap();
        assert_eq!(
            (u.user.as_str(), u.password.as_str(), u.port),
            ("u", "p", 81)
        );
        assert!(parse_url("ftp://h/").is_none());
        assert!(parse_url("nohost").is_none());
    }
}
