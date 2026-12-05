//! `api-ms-win-core-registry`: an in-memory registry.
//!
//! The predefined roots (`HKEY_CLASSES_ROOT`, `HKEY_CURRENT_USER`, `HKEY_LOCAL_MACHINE`,
//! `HKEY_USERS`, `HKEY_CURRENT_CONFIG`) exist, plus HKLM's OEM key with the console's
//! `ConsoleMode` DWORD that the linked GDK `XSystemGetDeviceType` thunk reads. Titles can create
//! keys and set, query, enumerate and delete values (`W` and `A` forms). Everything lives in
//! memory; the HKCU tree is also written to `$XDG_DATA_HOME/nativ64/registry-hkcu/<title>.txt`
//! (default `~/.local/share`; `<title>` is the main module's name, so each title has its own
//! file) after each change under it and read back at the first use, so settings such as a game
//! engine's preferences survive a restart. Registry functions return their error and
//! do not set last error.
//!
//! Functions are registered under their API set and under `advapi32`, which forwards to them.

use std::collections::{BTreeMap, HashMap};
use std::ffi::c_void;
use std::sync::{Mutex, MutexGuard, OnceLock};

const ERROR_SUCCESS: i32 = 0;
const ERROR_FILE_NOT_FOUND: i32 = 2;
const ERROR_ACCESS_DENIED: i32 = 5;
const ERROR_INVALID_HANDLE: i32 = 6;
const ERROR_INVALID_PARAMETER: i32 = 87;
const ERROR_MORE_DATA: i32 = 234;
const ERROR_NO_MORE_ITEMS: i32 = 259;
const ERROR_UNSUPPORTED_TYPE: i32 = 1630;

const REG_SZ: u32 = 1;
const REG_EXPAND_SZ: u32 = 2;
const REG_DWORD: u32 = 4;
const REG_MULTI_SZ: u32 = 7;

const HKCR: usize = 0xffff_ffff_8000_0000;
const HKCU: usize = 0xffff_ffff_8000_0001;
const HKLM: usize = 0xffff_ffff_8000_0002;
const HKU: usize = 0xffff_ffff_8000_0003;
const HKCC: usize = 0xffff_ffff_8000_0005;
const ROOTS: [usize; 5] = [HKCR, HKCU, HKLM, HKU, HKCC];
const HKCU_NODE: usize = 1;
const OEM_PATH: &str = "Software\\Microsoft\\Windows NT\\CurrentVersion\\OEM";

/// Handles of opened keys: far from the predefined range, never reused.
const HANDLE_BASE: usize = 0x4e36_0000_0000;

struct Value {
    name: String,
    ty: u32,
    data: Vec<u8>,
}

struct Node {
    name: String,
    parent: usize,
    children: BTreeMap<String, usize>,
    values: BTreeMap<String, Value>,
}

struct Registry {
    nodes: Vec<Node>,
    handles: HashMap<usize, usize>,
    next_handle: usize,
    persist: bool,
}

fn fold(s: &str) -> String {
    s.to_lowercase()
}

impl Registry {
    fn new(persist: bool) -> Registry {
        let mut r = Registry {
            nodes: Vec::new(),
            handles: HashMap::new(),
            next_handle: HANDLE_BASE,
            persist,
        };
        for name in ["HKCR", "HKCU", "HKLM", "HKU", "HKCC"] {
            r.nodes.push(Node {
                name: name.into(),
                parent: usize::MAX,
                children: BTreeMap::new(),
                values: BTreeMap::new(),
            });
        }
        let oem = r.walk(2, OEM_PATH, true).0.unwrap();
        r.put(
            oem,
            "ConsoleMode",
            REG_DWORD,
            crate::output::console().console_mode.to_le_bytes().to_vec(),
        );
        if persist {
            if let Some(text) = persist_path().and_then(|p| std::fs::read_to_string(p).ok()) {
                r.load_hkcu(&text);
            }
        }
        r
    }

    fn node(&self, key: usize) -> Option<usize> {
        if let Some(i) = ROOTS.iter().position(|&r| r == key) {
            return Some(i);
        }
        self.handles.get(&key).copied()
    }

    /// Follows `path` below `at`. With `create`, missing keys are made (the flag tells whether
    /// any was). Otherwise a missing key is `None`.
    fn walk(&mut self, at: usize, path: &str, create: bool) -> (Option<usize>, bool) {
        let mut cur = at;
        let mut made = false;
        for part in path.split('\\').filter(|p| !p.is_empty()) {
            let f = fold(part);
            if let Some(&c) = self.nodes[cur].children.get(&f) {
                cur = c;
            } else if create {
                let id = self.nodes.len();
                self.nodes.push(Node {
                    name: part.to_string(),
                    parent: cur,
                    children: BTreeMap::new(),
                    values: BTreeMap::new(),
                });
                self.nodes[cur].children.insert(f, id);
                cur = id;
                made = true;
            } else {
                return (None, false);
            }
        }
        (Some(cur), made)
    }

    fn put(&mut self, node: usize, name: &str, ty: u32, data: Vec<u8>) {
        self.nodes[node].values.insert(
            fold(name),
            Value {
                name: name.to_string(),
                ty,
                data,
            },
        );
    }

    fn under_hkcu(&self, mut n: usize) -> bool {
        while n != usize::MAX {
            if n == HKCU_NODE {
                return true;
            }
            n = self.nodes[n].parent;
        }
        false
    }

    /// A handle for `node`: a predefined root stays itself, others get a fresh handle.
    fn handle_for(&mut self, node: usize) -> usize {
        if node < ROOTS.len() {
            return ROOTS[node];
        }
        self.next_handle += 4;
        self.handles.insert(self.next_handle, node);
        self.next_handle
    }

    fn changed(&self, node: usize) {
        if self.persist && self.under_hkcu(node) {
            if let Some(path) = persist_path() {
                if let Some(dir) = path.parent() {
                    let _ = std::fs::create_dir_all(dir);
                }
                let tmp = path.with_extension("tmp");
                if std::fs::write(&tmp, self.dump_hkcu()).is_ok() {
                    let _ = std::fs::rename(&tmp, &path);
                }
            }
        }
    }

    fn path_of(&self, mut n: usize) -> String {
        let mut parts = Vec::new();
        while n != HKCU_NODE {
            parts.push(self.nodes[n].name.clone());
            n = self.nodes[n].parent;
        }
        parts.reverse();
        parts.join("\\")
    }

    fn dump_hkcu(&self) -> String {
        let mut out = String::new();
        let mut stack: Vec<usize> = self.nodes[HKCU_NODE]
            .children
            .values()
            .rev()
            .copied()
            .collect();
        while let Some(n) = stack.pop() {
            let path = escape(&self.path_of(n));
            out.push_str(&format!("K\t{path}\n"));
            for v in self.nodes[n].values.values() {
                let hex: String = v.data.iter().map(|b| format!("{b:02x}")).collect();
                out.push_str(&format!(
                    "V\t{path}\t{}\t{}\t{hex}\n",
                    escape(&v.name),
                    v.ty
                ));
            }
            stack.extend(self.nodes[n].children.values().rev());
        }
        out
    }

    fn load_hkcu(&mut self, text: &str) {
        for line in text.lines() {
            let f: Vec<&str> = line.split('\t').collect();
            match f.as_slice() {
                ["K", path] => {
                    self.walk(HKCU_NODE, &unescape(path), true);
                }
                ["V", path, name, ty, hex] => {
                    let (Some(node), Ok(ty)) = (
                        self.walk(HKCU_NODE, &unescape(path), true).0,
                        ty.parse::<u32>(),
                    ) else {
                        continue;
                    };
                    let data: Option<Vec<u8>> = (0..hex.len() / 2)
                        .map(|i| u8::from_str_radix(hex.get(i * 2..i * 2 + 2)?, 16).ok())
                        .collect();
                    if let Some(data) = data {
                        self.put(node, &unescape(name), ty, data);
                    }
                }
                _ => {}
            }
        }
    }
}

fn escape(s: &str) -> String {
    s.replace('%', "%25")
        .replace('\t', "%09")
        .replace('\n', "%0A")
        .replace('\r', "%0D")
}

fn unescape(s: &str) -> String {
    s.replace("%09", "\t")
        .replace("%0A", "\n")
        .replace("%0D", "\r")
        .replace("%25", "%")
}

fn persist_path() -> Option<std::path::PathBuf> {
    let base = match std::env::var_os("XDG_DATA_HOME") {
        Some(d) if !d.is_empty() => std::path::PathBuf::from(d),
        _ => std::path::PathBuf::from(std::env::var_os("HOME")?).join(".local/share"),
    };
    Some(persist_path_in(&base, &crate::paths::title_name()))
}

/// One file per title (its main module's name), so two titles never share settings.
fn persist_path_in(base: &std::path::Path, title: &str) -> std::path::PathBuf {
    base.join("nativ64/registry-hkcu")
        .join(format!("{title}.txt"))
}

fn reg() -> MutexGuard<'static, Registry> {
    static REG: OnceLock<Mutex<Registry>> = OnceLock::new();
    REG.get_or_init(|| Mutex::new(Registry::new(!cfg!(test))))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

// ---- string helpers ----

unsafe fn wide(p: *const u16) -> String {
    if p.is_null() {
        return String::new();
    }
    let mut v = Vec::new();
    let mut i = 0;
    loop {
        let c = p.add(i).read_unaligned();
        if c == 0 {
            break;
        }
        v.push(c);
        i += 1;
    }
    String::from_utf16_lossy(&v)
}

unsafe fn narrow(p: *const u8) -> String {
    if p.is_null() {
        return String::new();
    }
    String::from_utf8_lossy(std::ffi::CStr::from_ptr(p.cast()).to_bytes()).into_owned()
}

fn is_string(ty: u32) -> bool {
    matches!(ty, REG_SZ | REG_EXPAND_SZ | REG_MULTI_SZ)
}

/// Value bytes as stored (UTF-16 for strings) from the caller's ANSI bytes.
fn ansi_to_stored(ty: u32, data: &[u8]) -> Vec<u8> {
    if !is_string(ty) {
        return data.to_vec();
    }
    let s = String::from_utf8_lossy(data);
    s.encode_utf16().flat_map(|u| u.to_le_bytes()).collect()
}

fn stored_to_ansi(ty: u32, data: &[u8]) -> Vec<u8> {
    if !is_string(ty) {
        return data.to_vec();
    }
    let units: Vec<u16> = (0..data.len() / 2)
        .map(|i| u16::from_le_bytes([data[2 * i], data[2 * i + 1]]))
        .collect();
    String::from_utf16_lossy(&units).into_bytes()
}

// ---- core operations ----

unsafe fn open(key: usize, sub: &str, create: bool, result: *mut usize, disp: *mut u32) -> i32 {
    if result.is_null() {
        return ERROR_INVALID_PARAMETER;
    }
    let mut r = reg();
    let Some(at) = r.node(key) else {
        return ERROR_INVALID_HANDLE;
    };
    let (node, made) = r.walk(at, sub, create);
    let Some(node) = node else {
        return ERROR_FILE_NOT_FOUND;
    };
    if made {
        r.changed(node);
    }
    if !disp.is_null() {
        disp.write_unaligned(if made { 1 } else { 2 });
    }
    let h = if sub.split('\\').all(str::is_empty) && at < ROOTS.len() {
        key
    } else {
        r.handle_for(node)
    };
    result.write_unaligned(h);
    ERROR_SUCCESS
}

fn close(key: usize) -> i32 {
    let mut r = reg();
    if ROOTS.contains(&key) || r.handles.remove(&key).is_some() {
        ERROR_SUCCESS
    } else {
        ERROR_INVALID_HANDLE
    }
}

/// Copies a value into the caller's buffer the way `RegQueryValueEx` does.
unsafe fn deliver(v: &Value, ansi: bool, ty: *mut u32, data: *mut u8, size: *mut u32) -> i32 {
    if !data.is_null() && size.is_null() {
        return ERROR_INVALID_PARAMETER;
    }
    let bytes = if ansi {
        stored_to_ansi(v.ty, &v.data)
    } else {
        v.data.clone()
    };
    if !ty.is_null() {
        ty.write_unaligned(v.ty);
    }
    if !size.is_null() {
        // A size-only query need not initialize the input size.
        let room = if data.is_null() {
            0
        } else {
            size.read_unaligned()
        };
        size.write_unaligned(bytes.len() as u32);
        if !data.is_null() {
            if (room as usize) < bytes.len() {
                return ERROR_MORE_DATA;
            }
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), data, bytes.len());
        }
    }
    ERROR_SUCCESS
}

unsafe fn query(
    key: usize,
    name: &str,
    ansi: bool,
    ty: *mut u32,
    data: *mut u8,
    size: *mut u32,
) -> i32 {
    let r = reg();
    let Some(n) = r.node(key) else {
        return ERROR_INVALID_HANDLE;
    };
    match r.nodes[n].values.get(&fold(name)) {
        Some(v) => deliver(v, ansi, ty, data, size),
        None => ERROR_FILE_NOT_FOUND,
    }
}

fn rrf_bit(ty: u32) -> u32 {
    match ty {
        0 => 0x1,
        REG_SZ => 0x2,
        REG_EXPAND_SZ => 0x4,
        3 => 0x8,
        REG_DWORD => 0x10,
        REG_MULTI_SZ => 0x20,
        11 => 0x40,
        _ => 0,
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn get_value(
    key: usize,
    sub: &str,
    name: &str,
    flags: u32,
    ansi: bool,
    ty: *mut u32,
    data: *mut c_void,
    size: *mut u32,
) -> i32 {
    let room = if !data.is_null() && !size.is_null() {
        size.read_unaligned()
    } else {
        0
    };
    let status = (|| {
        let mut h = 0usize;
        let st = open(key, sub, false, &mut h, std::ptr::null_mut());
        if st != ERROR_SUCCESS {
            return st;
        }
        let types = flags & 0xffff;
        let found = {
            let r = reg();
            let n = r.node(h).unwrap();
            r.nodes[n]
                .values
                .get(&fold(name))
                .map(|v| (v.ty, v.data.clone(), v.name.clone()))
        };
        if h != key {
            close(h);
        }
        let Some((vty, vdata, vname)) = found else {
            return ERROR_FILE_NOT_FOUND;
        };
        // Zero means no restriction; an expandable string counts as a string unless RRF_NOEXPAND.
        let bit = rrf_bit(vty);
        let as_sz = vty == REG_EXPAND_SZ && types & 0x2 != 0 && flags & 0x1000_0000 == 0;
        if types != 0 && types & bit == 0 && !as_sz {
            return ERROR_UNSUPPORTED_TYPE;
        }
        let v = Value {
            name: vname,
            ty: vty,
            data: vdata,
        };
        deliver(&v, ansi, ty, data.cast(), size)
    })();
    // RRF_ZEROONFAILURE uses the original capacity, not the returned required size.
    if status != ERROR_SUCCESS && flags & 0x2000_0000 != 0 && !data.is_null() {
        std::ptr::write_bytes(data.cast::<u8>(), 0, room as usize);
    }
    status
}

unsafe fn set_value(key: usize, name: &str, ansi: bool, ty: u32, data: *const u8, len: u32) -> i32 {
    if data.is_null() && len != 0 {
        return ERROR_INVALID_PARAMETER;
    }
    let bytes = if len == 0 {
        &[][..]
    } else {
        std::slice::from_raw_parts(data, len as usize)
    };
    let stored = if ansi {
        ansi_to_stored(ty, bytes)
    } else {
        bytes.to_vec()
    };
    let mut r = reg();
    let Some(n) = r.node(key) else {
        return ERROR_INVALID_HANDLE;
    };
    if n < ROOTS.len() {
        return ERROR_ACCESS_DENIED; // values cannot sit on a predefined root
    }
    r.put(n, name, ty, stored);
    r.changed(n);
    ERROR_SUCCESS
}

fn delete_value(key: usize, name: &str) -> i32 {
    let mut r = reg();
    let Some(n) = r.node(key) else {
        return ERROR_INVALID_HANDLE;
    };
    if r.nodes[n].values.remove(&fold(name)).is_some() {
        r.changed(n);
        ERROR_SUCCESS
    } else {
        ERROR_FILE_NOT_FOUND
    }
}

fn delete_key(key: usize, sub: &str, tree: bool) -> i32 {
    let mut r = reg();
    let Some(at) = r.node(key) else {
        return ERROR_INVALID_HANDLE;
    };
    let (Some(n), _) = r.walk(at, sub, false) else {
        return ERROR_FILE_NOT_FOUND;
    };
    if n < ROOTS.len() {
        if tree && sub.split('\\').all(str::is_empty) {
            // Tree deletion of a key's own contents: empty it.
            r.nodes[n].children.clear();
            r.nodes[n].values.clear();
            r.changed(n);
            return ERROR_SUCCESS;
        }
        return ERROR_ACCESS_DENIED;
    }
    if !tree && !r.nodes[n].children.is_empty() {
        return ERROR_ACCESS_DENIED;
    }
    if tree && sub.split('\\').all(str::is_empty) {
        r.nodes[n].children.clear();
        r.nodes[n].values.clear();
        r.changed(n);
        return ERROR_SUCCESS;
    }
    let parent = r.nodes[n].parent;
    let f = fold(&r.nodes[n].name);
    r.nodes[parent].children.remove(&f);
    r.changed(parent);
    ERROR_SUCCESS
}

/// Writes `s` (`ansi`: bytes) into a caller buffer of `*len` characters; `*len` gets the length
/// without the NUL on success, the size needed (with NUL) when too small.
unsafe fn put_name(s: &str, ansi: bool, buf: *mut u8, len: *mut u32) -> i32 {
    if buf.is_null() || len.is_null() {
        return ERROR_INVALID_PARAMETER;
    }
    let room = len.read_unaligned() as usize;
    if ansi {
        let b = s.as_bytes();
        if room < b.len() + 1 {
            len.write_unaligned(b.len() as u32 + 1);
            return ERROR_MORE_DATA;
        }
        std::ptr::copy_nonoverlapping(b.as_ptr(), buf, b.len());
        buf.add(b.len()).write(0);
        len.write_unaligned(b.len() as u32);
    } else {
        let u: Vec<u16> = s.encode_utf16().collect();
        if room < u.len() + 1 {
            len.write_unaligned(u.len() as u32 + 1);
            return ERROR_MORE_DATA;
        }
        let out = buf.cast::<u16>();
        for (i, c) in u.iter().enumerate() {
            out.add(i).write_unaligned(*c);
        }
        out.add(u.len()).write_unaligned(0);
        len.write_unaligned(u.len() as u32);
    }
    ERROR_SUCCESS
}

unsafe fn enum_key(key: usize, index: u32, ansi: bool, name: *mut u8, len: *mut u32) -> i32 {
    let r = reg();
    let Some(n) = r.node(key) else {
        return ERROR_INVALID_HANDLE;
    };
    let Some(&c) = r.nodes[n].children.values().nth(index as usize) else {
        return ERROR_NO_MORE_ITEMS;
    };
    put_name(&r.nodes[c].name, ansi, name, len)
}

#[allow(clippy::too_many_arguments)]
unsafe fn enum_value(
    key: usize,
    index: u32,
    ansi: bool,
    name: *mut u8,
    name_len: *mut u32,
    ty: *mut u32,
    data: *mut u8,
    size: *mut u32,
) -> i32 {
    let r = reg();
    let Some(n) = r.node(key) else {
        return ERROR_INVALID_HANDLE;
    };
    let Some(v) = r.nodes[n].values.values().nth(index as usize) else {
        return ERROR_NO_MORE_ITEMS;
    };
    let st = put_name(&v.name, ansi, name, name_len);
    if st != ERROR_SUCCESS {
        return st;
    }
    deliver(v, ansi, ty, data, size)
}

#[allow(clippy::too_many_arguments)]
unsafe fn query_info(
    key: usize,
    subkeys: *mut u32,
    max_sub: *mut u32,
    values: *mut u32,
    max_name: *mut u32,
    max_data: *mut u32,
) -> i32 {
    let r = reg();
    let Some(n) = r.node(key) else {
        return ERROR_INVALID_HANDLE;
    };
    let node = &r.nodes[n];
    let set = |p: *mut u32, v: usize| {
        if !p.is_null() {
            p.write_unaligned(v as u32);
        }
    };
    set(subkeys, node.children.len());
    set(
        max_sub,
        node.children
            .values()
            .map(|&c| r.nodes[c].name.encode_utf16().count())
            .max()
            .unwrap_or(0),
    );
    set(values, node.values.len());
    set(
        max_name,
        node.values
            .values()
            .map(|v| v.name.encode_utf16().count())
            .max()
            .unwrap_or(0),
    );
    set(
        max_data,
        node.values
            .values()
            .map(|v| v.data.len())
            .max()
            .unwrap_or(0),
    );
    ERROR_SUCCESS
}

win32! {
    module "api-ms-win-core-registry" => "advapi32";
    Native fn RegOpenKeyW(key: usize, subkey: *const u16, result: *mut usize) -> i32 {
        open(key, &wide(subkey), false, result, std::ptr::null_mut())
    }
    Native fn RegOpenKeyA(key: usize, subkey: *const u8, result: *mut usize) -> i32 {
        open(key, &narrow(subkey), false, result, std::ptr::null_mut())
    }
    Native fn RegOpenKeyExW(key: usize, subkey: *const u16, options: u32, _access: u32,
                            result: *mut usize) -> i32 {
        if options & !8 != 0 {
            return ERROR_INVALID_PARAMETER;
        }
        open(key, &wide(subkey), false, result, std::ptr::null_mut())
    }
    Native fn RegOpenKeyExA(key: usize, subkey: *const u8, options: u32, _access: u32,
                            result: *mut usize) -> i32 {
        if options & !8 != 0 {
            return ERROR_INVALID_PARAMETER;
        }
        open(key, &narrow(subkey), false, result, std::ptr::null_mut())
    }
    Native fn RegCreateKeyW(key: usize, subkey: *const u16, result: *mut usize) -> i32 {
        open(key, &wide(subkey), true, result, std::ptr::null_mut())
    }
    Native fn RegCreateKeyA(key: usize, subkey: *const u8, result: *mut usize) -> i32 {
        open(key, &narrow(subkey), true, result, std::ptr::null_mut())
    }
    Native fn RegCreateKeyExW(key: usize, subkey: *const u16, _reserved: u32, _class: *const u16,
                              _options: u32, _access: u32, _security: *const c_void,
                              result: *mut usize, disposition: *mut u32) -> i32 {
        open(key, &wide(subkey), true, result, disposition)
    }
    Native fn RegCreateKeyExA(key: usize, subkey: *const u8, _reserved: u32, _class: *const u8,
                              _options: u32, _access: u32, _security: *const c_void,
                              result: *mut usize, disposition: *mut u32) -> i32 {
        open(key, &narrow(subkey), true, result, disposition)
    }
    Native fn RegCloseKey(key: usize) -> i32 {
        close(key)
    }
    Native fn RegFlushKey(key: usize) -> i32 {
        if reg().node(key).is_some() { ERROR_SUCCESS } else { ERROR_INVALID_HANDLE }
    }
    Native fn RegQueryValueExW(key: usize, name: *const u16, reserved: *mut u32, ty: *mut u32,
                               data: *mut u8, size: *mut u32) -> i32 {
        if !reserved.is_null() {
            return ERROR_INVALID_PARAMETER;
        }
        query(key, &wide(name), false, ty, data, size)
    }
    Native fn RegQueryValueExA(key: usize, name: *const u8, reserved: *mut u32, ty: *mut u32,
                               data: *mut u8, size: *mut u32) -> i32 {
        if !reserved.is_null() {
            return ERROR_INVALID_PARAMETER;
        }
        query(key, &narrow(name), true, ty, data, size)
    }
    Native fn RegGetValueW(key: usize, subkey: *const u16, name: *const u16, flags: u32,
                           ty: *mut u32, data: *mut c_void, size: *mut u32) -> i32 {
        get_value(key, &wide(subkey), &wide(name), flags, false, ty, data, size)
    }
    Native fn RegGetValueA(key: usize, subkey: *const u8, name: *const u8, flags: u32,
                           ty: *mut u32, data: *mut c_void, size: *mut u32) -> i32 {
        get_value(key, &narrow(subkey), &narrow(name), flags, true, ty, data, size)
    }
    Native fn RegSetValueExW(key: usize, name: *const u16, _reserved: u32, ty: u32,
                             data: *const u8, len: u32) -> i32 {
        set_value(key, &wide(name), false, ty, data, len)
    }
    Native fn RegSetValueExA(key: usize, name: *const u8, _reserved: u32, ty: u32,
                             data: *const u8, len: u32) -> i32 {
        set_value(key, &narrow(name), true, ty, data, len)
    }
    Native fn RegSetKeyValueW(key: usize, subkey: *const u16, name: *const u16, ty: u32,
                              data: *const u8, len: u32) -> i32 {
        let mut h = 0usize;
        let st = open(key, &wide(subkey), true, &mut h, std::ptr::null_mut());
        if st != ERROR_SUCCESS {
            return st;
        }
        let st = set_value(h, &wide(name), false, ty, data, len);
        if h != key {
            close(h);
        }
        st
    }
    Native fn RegSetKeyValueA(key: usize, subkey: *const u8, name: *const u8, ty: u32,
                              data: *const u8, len: u32) -> i32 {
        let mut h = 0usize;
        let st = open(key, &narrow(subkey), true, &mut h, std::ptr::null_mut());
        if st != ERROR_SUCCESS {
            return st;
        }
        let st = set_value(h, &narrow(name), true, ty, data, len);
        if h != key {
            close(h);
        }
        st
    }
    Native fn RegDeleteValueW(key: usize, name: *const u16) -> i32 {
        delete_value(key, &wide(name))
    }
    Native fn RegDeleteValueA(key: usize, name: *const u8) -> i32 {
        delete_value(key, &narrow(name))
    }
    Native fn RegDeleteKeyW(key: usize, subkey: *const u16) -> i32 {
        delete_key(key, &wide(subkey), false)
    }
    Native fn RegDeleteKeyA(key: usize, subkey: *const u8) -> i32 {
        delete_key(key, &narrow(subkey), false)
    }
    Native fn RegDeleteKeyExW(key: usize, subkey: *const u16, _access: u32, _reserved: u32) -> i32 {
        delete_key(key, &wide(subkey), false)
    }
    Native fn RegDeleteKeyExA(key: usize, subkey: *const u8, _access: u32, _reserved: u32) -> i32 {
        delete_key(key, &narrow(subkey), false)
    }
    Native fn RegDeleteTreeW(key: usize, subkey: *const u16) -> i32 {
        delete_key(key, &wide(subkey), true)
    }
    Native fn RegDeleteTreeA(key: usize, subkey: *const u8) -> i32 {
        delete_key(key, &narrow(subkey), true)
    }
    Native fn RegEnumKeyExW(key: usize, index: u32, name: *mut u16, len: *mut u32,
                            _reserved: *mut u32, _class: *mut u16, _class_len: *mut u32,
                            _last_write: *mut u64) -> i32 {
        enum_key(key, index, false, name.cast(), len)
    }
    Native fn RegEnumKeyExA(key: usize, index: u32, name: *mut u8, len: *mut u32,
                            _reserved: *mut u32, _class: *mut u8, _class_len: *mut u32,
                            _last_write: *mut u64) -> i32 {
        enum_key(key, index, true, name, len)
    }
    Native fn RegEnumValueW(key: usize, index: u32, name: *mut u16, name_len: *mut u32,
                            _reserved: *mut u32, ty: *mut u32, data: *mut u8,
                            size: *mut u32) -> i32 {
        enum_value(key, index, false, name.cast(), name_len, ty, data, size)
    }
    Native fn RegEnumValueA(key: usize, index: u32, name: *mut u8, name_len: *mut u32,
                            _reserved: *mut u32, ty: *mut u32, data: *mut u8,
                            size: *mut u32) -> i32 {
        enum_value(key, index, true, name, name_len, ty, data, size)
    }
    Native fn RegQueryInfoKeyW(key: usize, _class: *mut u16, _class_len: *mut u32,
                               _reserved: *mut u32, subkeys: *mut u32, max_sub: *mut u32,
                               _max_class: *mut u32, values: *mut u32, max_name: *mut u32,
                               max_data: *mut u32, _security: *mut u32,
                               _last_write: *mut u64) -> i32 {
        query_info(key, subkeys, max_sub, values, max_name, max_data)
    }
    Native fn RegQueryInfoKeyA(key: usize, _class: *mut u8, _class_len: *mut u32,
                               _reserved: *mut u32, subkeys: *mut u32, max_sub: *mut u32,
                               _max_class: *mut u32, values: *mut u32, max_name: *mut u32,
                               max_data: *mut u32, _security: *mut u32,
                               _last_write: *mut u64) -> i32 {
        query_info(key, subkeys, max_sub, values, max_name, max_data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_title_persists_to_its_own_file() {
        let base = std::path::Path::new("/data");
        let a = persist_path_in(base, "first");
        let b = persist_path_in(base, "second");
        assert_ne!(a, b);
        assert_eq!(a, base.join("nativ64/registry-hkcu/first.txt"));
        assert!(a.starts_with(base) && !a.ends_with("registry-hkcu.txt"));
    }

    fn w(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    fn create(root: usize, path: &str) -> usize {
        let mut k = 0;
        unsafe { assert_eq!(RegCreateKeyW(root, w(path).as_ptr(), &mut k), 0) };
        k
    }

    #[test]
    fn registered_both_names() {
        for n in [
            "RegOpenKeyW",
            "RegOpenKeyExA",
            "RegCreateKeyExW",
            "RegCreateKeyA",
            "RegCloseKey",
            "RegQueryValueExW",
            "RegQueryValueExA",
            "RegSetValueExW",
            "RegDeleteValueA",
            "RegGetValueW",
        ] {
            assert!(crate::lookup("ADVAPI32.dll", n).is_some(), "{n}");
            assert!(
                crate::lookup("api-ms-win-core-registry-l1-1-0.dll", n).is_some(),
                "{n}"
            );
        }
    }

    #[test]
    fn roots_start_empty_except_oem() {
        unsafe {
            let mut k = 0usize;
            assert_eq!(
                RegOpenKeyW(HKLM, w("Software\\X").as_ptr(), &mut k),
                ERROR_FILE_NOT_FOUND
            );
            assert_eq!(RegOpenKeyW(HKLM, std::ptr::null(), &mut k), 0);
            assert_eq!(k, HKLM);
            assert_eq!(RegCloseKey(k), 0);
            let n = std::ptr::null_mut();
            assert_eq!(
                RegQueryValueExW(HKLM, w("V").as_ptr(), n, n, n.cast(), n),
                ERROR_FILE_NOT_FOUND
            );
            assert_eq!(
                RegGetValueW(HKLM, w("S").as_ptr(), w("V").as_ptr(), 0, n, n.cast(), n),
                ERROR_FILE_NOT_FOUND
            );
        }
    }

    #[test]
    fn linked_gdk_reads_console_mode() {
        unsafe {
            let mut key = 0;
            let path = w(&OEM_PATH.to_ascii_lowercase());
            assert_eq!(RegOpenKeyW(HKLM, path.as_ptr(), &mut key), 0);
            let name = w("cOnSoLeMoDe");
            let (mut ty, mut bytes) = (0, 0);
            let n = std::ptr::null_mut();
            crate::api_ms_win_core_errorhandling::SetLastError(1234);
            assert_eq!(
                RegQueryValueExW(key, name.as_ptr(), n, &mut ty, n.cast(), &mut bytes),
                0
            );
            assert_eq!((ty, bytes), (4, 4));
            let mut data = [0xaa; 6];
            bytes = 3;
            assert_eq!(
                RegQueryValueExW(
                    key,
                    name.as_ptr(),
                    n,
                    &mut ty,
                    data.as_mut_ptr().add(1),
                    &mut bytes
                ),
                ERROR_MORE_DATA
            );
            assert_eq!(bytes, 4);
            assert_eq!(data, [0xaa; 6]);
            assert_eq!(
                RegQueryValueExW(
                    key,
                    name.as_ptr(),
                    n,
                    &mut ty,
                    data.as_mut_ptr().add(1),
                    &mut bytes
                ),
                0
            );
            assert_eq!(data, [0xaa, 0x60, 0, 0, 0, 0xaa]);
            assert_eq!(crate::api_ms_win_core_errorhandling::GetLastError(), 1234);
            assert_eq!(
                RegQueryValueExW(key, name.as_ptr(), n, n, data.as_mut_ptr(), n),
                ERROR_INVALID_PARAMETER
            );
            assert_eq!(
                RegQueryValueExW(key, name.as_ptr(), &mut 0, n, n.cast(), n),
                ERROR_INVALID_PARAMETER
            );
            for missing in [w("Other"), w("")] {
                assert_eq!(
                    RegQueryValueExW(key, missing.as_ptr(), n, n, n.cast(), n),
                    ERROR_FILE_NOT_FOUND
                );
            }
            assert_eq!(
                RegQueryValueExW(key, std::ptr::null(), n, n, n.cast(), n),
                ERROR_FILE_NOT_FOUND
            );
            let mut same = 0;
            assert_eq!(RegOpenKeyW(key, std::ptr::null(), &mut same), 0);
            assert_ne!(same, 0);
            assert_eq!(RegCloseKey(same), 0);
            assert_eq!(
                RegOpenKeyW(key, w("Other").as_ptr(), &mut same),
                ERROR_FILE_NOT_FOUND
            );
            assert_eq!(RegCloseKey(key), 0);
            assert_eq!(RegOpenKeyExW(HKLM, path.as_ptr(), 0, 0x20019, &mut same), 0);
            assert_eq!(RegCloseKey(same), 0);
            assert_eq!(
                RegOpenKeyExW(HKLM, path.as_ptr(), 1, 0, &mut same),
                ERROR_INVALID_PARAMETER
            );
            assert_eq!(
                RegOpenKeyW(HKCU, path.as_ptr(), &mut same),
                ERROR_FILE_NOT_FOUND
            );
        }
    }

    #[test]
    fn get_console_mode_and_type_restrictions() {
        unsafe {
            let path = w(OEM_PATH);
            let name = w("ConsoleMode");
            let (mut ty, mut bytes) = (0, 4);
            let mut value = u32::MAX;
            let n = std::ptr::null_mut::<u32>();
            for flags in [0, 0x10, 0x18, 0xffff] {
                assert_eq!(
                    RegGetValueW(
                        HKLM,
                        path.as_ptr(),
                        name.as_ptr(),
                        flags,
                        &mut ty,
                        (&mut value as *mut u32).cast(),
                        &mut bytes
                    ),
                    0
                );
                assert_eq!((value, ty, bytes), (0x60, 4, 4));
            }
            assert_eq!(
                RegGetValueW(
                    HKLM,
                    path.as_ptr(),
                    name.as_ptr(),
                    2,
                    &mut ty,
                    (&mut value as *mut u32).cast(),
                    &mut bytes
                ),
                ERROR_UNSUPPORTED_TYPE
            );
            let mut data = [0xaau8; 5];
            bytes = 3;
            assert_eq!(
                RegGetValueW(
                    HKLM,
                    path.as_ptr(),
                    name.as_ptr(),
                    0x2000_0010,
                    &mut ty,
                    data.as_mut_ptr().cast(),
                    &mut bytes
                ),
                ERROR_MORE_DATA
            );
            assert_eq!(data, [0, 0, 0, 0xaa, 0xaa]);
            assert_eq!(bytes, 4);
            assert_eq!(
                RegGetValueW(
                    HKLM,
                    path.as_ptr(),
                    name.as_ptr(),
                    0,
                    n,
                    data.as_mut_ptr().cast(),
                    n
                ),
                ERROR_INVALID_PARAMETER
            );
        }
    }

    #[test]
    fn create_set_query_delete() {
        unsafe {
            let mut disp = 0;
            let mut k = 0;
            let n = std::ptr::null();
            assert_eq!(
                RegCreateKeyExW(
                    HKCU,
                    w("Software\\T1\\Sub").as_ptr(),
                    0,
                    n,
                    0,
                    0,
                    n.cast(),
                    &mut k,
                    &mut disp
                ),
                0
            );
            assert_eq!(disp, 1);
            let mut k2 = 0;
            assert_eq!(
                RegCreateKeyExW(
                    HKCU,
                    w("software\\t1\\SUB").as_ptr(),
                    0,
                    n,
                    0,
                    0,
                    n.cast(),
                    &mut k2,
                    &mut disp
                ),
                0
            );
            assert_eq!(disp, 2);
            // A string set through the A form reads back through the W form.
            assert_eq!(
                RegSetValueExA(
                    k,
                    c"Name".as_ptr().cast(),
                    0,
                    REG_SZ,
                    c"hi".as_ptr().cast(),
                    3
                ),
                0
            );
            let mut buf = [0u16; 8];
            let mut len = 16;
            let mut ty = 0;
            assert_eq!(
                RegQueryValueExW(
                    k2,
                    w("name").as_ptr(),
                    std::ptr::null_mut(),
                    &mut ty,
                    buf.as_mut_ptr().cast(),
                    &mut len
                ),
                0
            );
            assert_eq!((ty, len), (REG_SZ, 6));
            assert_eq!(&buf[..3], &[b'h' as u16, b'i' as u16, 0]);
            let mut a = [0u8; 8];
            len = 8;
            assert_eq!(
                RegQueryValueExA(
                    k,
                    c"NAME".as_ptr().cast(),
                    std::ptr::null_mut(),
                    &mut ty,
                    a.as_mut_ptr(),
                    &mut len
                ),
                0
            );
            assert_eq!((len, &a[..3]), (3, &b"hi\0"[..]));
            let d = 7u32.to_le_bytes();
            assert_eq!(
                RegSetValueExW(k, w("Num").as_ptr(), 0, REG_DWORD, d.as_ptr(), 4),
                0
            );
            let (mut ni, mut vc) = (0, 0);
            let z = std::ptr::null_mut::<u32>();
            let z16 = std::ptr::null_mut::<u16>();
            let z64 = std::ptr::null_mut::<u64>();
            assert_eq!(
                RegQueryInfoKeyW(k, z16, z, z, &mut ni, z, z, &mut vc, z, z, z, z64),
                0
            );
            assert_eq!((ni, vc), (0, 2));
            let mut name = [0u16; 8];
            let mut nl = 8;
            assert_eq!(
                RegEnumValueW(k, 0, name.as_mut_ptr(), &mut nl, z, &mut ty, z.cast(), z),
                0
            );
            assert_eq!(nl, 4);
            nl = 2;
            assert_eq!(
                RegEnumValueW(k, 1, name.as_mut_ptr(), &mut nl, z, &mut ty, z.cast(), z),
                ERROR_MORE_DATA
            );
            assert_eq!(
                RegEnumValueW(k, 2, name.as_mut_ptr(), &mut nl, z, &mut ty, z.cast(), z),
                ERROR_NO_MORE_ITEMS
            );
            assert_eq!(RegDeleteValueW(k, w("Num").as_ptr()), 0);
            assert_eq!(RegDeleteValueW(k, w("Num").as_ptr()), ERROR_FILE_NOT_FOUND);
            // Enumerate the parent's key names, then delete (a key with children is refused).
            let mut p = 0;
            assert_eq!(RegOpenKeyW(HKCU, w("Software\\T1").as_ptr(), &mut p), 0);
            nl = 8;
            assert_eq!(
                RegEnumKeyExW(p, 0, name.as_mut_ptr(), &mut nl, z, z16, z, z64),
                0
            );
            assert_eq!((nl, name[0]), (3, b'S' as u16));
            assert_eq!(
                RegDeleteKeyW(HKCU, w("Software\\T1").as_ptr()),
                ERROR_ACCESS_DENIED
            );
            assert_eq!(RegDeleteKeyW(p, w("Sub").as_ptr()), 0);
            assert_eq!(RegDeleteKeyW(HKCU, w("Software\\T1").as_ptr()), 0);
            assert_eq!(
                RegOpenKeyW(HKCU, w("Software\\T1").as_ptr(), &mut p),
                ERROR_FILE_NOT_FOUND
            );
            for h in [k, k2] {
                assert_eq!(RegCloseKey(h), 0);
            }
            assert_eq!(RegCloseKey(k), ERROR_INVALID_HANDLE);
        }
    }

    #[test]
    fn values_need_a_real_key() {
        unsafe {
            assert_eq!(
                RegSetValueExW(HKCU, w("V").as_ptr(), 0, REG_DWORD, [0u8; 4].as_ptr(), 4),
                ERROR_ACCESS_DENIED
            );
            let k = create(HKCU, "Software\\T2");
            assert_eq!(
                RegSetValueExW(k, w("V").as_ptr(), 0, REG_DWORD, std::ptr::null(), 4),
                ERROR_INVALID_PARAMETER
            );
            assert_eq!(RegCloseKey(k), 0);
        }
    }

    #[test]
    fn hkcu_round_trips_through_the_file_format() {
        let mut r = Registry::new(false);
        let k = r.walk(HKCU_NODE, "Software\\Co\\Game", true).0.unwrap();
        r.put(k, "a\tb", REG_SZ, vec![0, 1, 0xff]);
        r.walk(HKCU_NODE, "Empty", true);
        let text = r.dump_hkcu();
        let mut s = Registry::new(false);
        s.load_hkcu(&text);
        let k = s.walk(HKCU_NODE, "software\\co\\game", false).0.unwrap();
        let v = &s.nodes[k].values["a\tb"];
        assert_eq!((v.ty, v.data.as_slice()), (REG_SZ, &[0u8, 1, 0xff][..]));
        assert!(s.walk(HKCU_NODE, "Empty", false).0.is_some());
        assert_eq!(s.dump_hkcu(), text);
    }

    #[test]
    fn errors() {
        unsafe {
            let mut k = 0usize;
            assert_eq!(
                RegOpenKeyW(HKLM, std::ptr::null(), std::ptr::null_mut()),
                ERROR_INVALID_PARAMETER
            );
            assert_eq!(
                RegOpenKeyW(0x1234, std::ptr::null(), &mut k),
                ERROR_INVALID_HANDLE
            );
            assert_eq!(RegCloseKey(0x1234), ERROR_INVALID_HANDLE);
            assert_eq!(RegCloseKey(0), ERROR_INVALID_HANDLE);
            let n = std::ptr::null_mut();
            assert_eq!(
                RegQueryValueExW(0x1234, std::ptr::null(), n, n, n.cast(), n),
                ERROR_INVALID_HANDLE
            );
        }
    }
    #[test]
    fn the_extended_open_follows_the_same_model() {
        unsafe {
            let mut k = 0usize;
            // a NULL subkey opens the same predefined key
            assert_eq!(
                RegOpenKeyExW(HKLM, std::ptr::null(), 0, 0x20019, &mut k),
                ERROR_SUCCESS
            );
            assert_eq!(k, HKLM);
            // a made-up subkey does not exist
            assert_eq!(
                RegOpenKeyExW(HKLM, w("Software\\Nativ64").as_ptr(), 0, 0x20019, &mut k),
                ERROR_FILE_NOT_FOUND
            );
            // not a predefined root / no output / empty output pointer
            assert_eq!(
                RegOpenKeyExW(0x1234, std::ptr::null(), 0, 0x20019, &mut k),
                ERROR_INVALID_HANDLE
            );
            assert_eq!(
                RegOpenKeyExW(HKLM, std::ptr::null(), 0, 0x20019, std::ptr::null_mut()),
                ERROR_INVALID_PARAMETER
            );
        }
    }
}
