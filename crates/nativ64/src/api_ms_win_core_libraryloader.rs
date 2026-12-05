//! `api-ms-win-core-libraryloader`: module handles, `GetProcAddress` and `LoadLibraryEx`.
//!
//! Modules are the main image (registered with [`crate::process::set_main_module`]) and the
//! host modules of this crate (`kernel32`, `api-ms-win-*`, `ucrtbase`, ...). A host module gets
//! a synthetic handle (never dereferenced, distinct per module) and `GetProcAddress` resolves
//! through [`crate::lookup`]. Guest DLLs the base mapped and registered with
//! [`crate::process::register_module`] come first: they have their real base as handle and
//! `GetProcAddress` (by name or ordinal) resolves through their export table. Any other DLL
//! is not found (`ERROR_MOD_NOT_FOUND`); an unknown package DLL of the loader's search
//! directories is mapped, registered and initialised on the spot by the base's runtime loader
//! (see `nativ64_loader::runtime`), and its base is the handle.
//!
//! Gaps: no reference counting (`FreeLibrary` of a valid handle always succeeds), no export
//! table for the main image (`GetProcAddress` on it fails), no ordinal lookup, no path search
//! (only the file name of a path is used) and `LOAD_LIBRARY_AS_DATAFILE` and friends are
//! ignored. Delay-load import directories are the loader's business: it binds them eagerly at
//! map time (`nativ64_loader::image`).
//! `GetModuleFileName` of a host module returns `C:\Windows\System32\<name>.dll`; of the main
//! module, the path given by the base as is.

use crate::api_ms_win_core_errorhandling::set_last_error;
use crate::process::{main_module, registered_module, registered_module_at, ExportRef};
use std::ffi::{c_char, c_void, CStr};
use std::sync::Mutex;
const ERROR_INVALID_HANDLE: u32 = 6;
const ERROR_INVALID_PARAMETER: u32 = 87;
const ERROR_INSUFFICIENT_BUFFER: u32 = 122;
const ERROR_MOD_NOT_FOUND: u32 = 126;
const ERROR_RESOURCE_TYPE_NOT_FOUND: u32 = 1813;
const ERROR_RESOURCE_NAME_NOT_FOUND: u32 = 1814;
const ERROR_RESOURCE_LANG_NOT_FOUND: u32 = 1815;

/// `GetModuleHandleEx` flags.
const GET_MODULE_HANDLE_EX_FLAG_PIN: u32 = 0x1;
const GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT: u32 = 0x2;
const GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS: u32 = 0x4;
const ERROR_PROC_NOT_FOUND: u32 = 127;

/// Synthetic handles: `HOST_BASE + index * HOST_STEP` (looks like a mapped image, never used).
const HOST_BASE: usize = 0x7ff0_0000_0000;
const HOST_STEP: usize = 0x10_0000;

/// Normalized names of the host modules handed out so far (the index is the handle's).
static HOST_MODULES: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// The last path component, without a directory.
fn file_name(name: &str) -> &str {
    name.rsplit(['\\', '/']).next().unwrap_or(name)
}

fn is_host_module(normalized: &str) -> bool {
    crate::exports().any(|e| e.module == normalized)
}

/// The handle of the host module `name` (handed out on first use), if the crate has it.
fn host_handle(name: &str) -> Option<usize> {
    let n = crate::normalize_module(file_name(name));
    if !is_host_module(&n) {
        return None;
    }
    let mut v = HOST_MODULES.lock().unwrap_or_else(|e| e.into_inner());
    let i = v.iter().position(|m| *m == n).unwrap_or_else(|| {
        v.push(n);
        v.len() - 1
    });
    Some(HOST_BASE + i * HOST_STEP)
}

fn host_name(h: usize) -> Option<String> {
    let d = h.checked_sub(HOST_BASE)?;
    if d % HOST_STEP != 0 {
        return None;
    }
    HOST_MODULES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(d / HOST_STEP)
        .cloned()
}

/// True when `name` (a file name, extension optional) designates the main module.
fn is_main_name(name: &str) -> Option<usize> {
    let m = main_module()?;
    let want = file_name(name).to_ascii_lowercase();
    let have = file_name(&m.path).to_ascii_lowercase();
    let strip = |s: &str| s.strip_suffix(".exe").unwrap_or(s).to_string();
    (!want.is_empty() && strip(&want) == strip(&have)).then_some(m.base)
}

/// Resolves a module name to a handle: the main module, the registered guest DLLs, then the
/// host modules.
fn find_module(name: &str) -> Option<usize> {
    is_main_name(name)
        .or_else(|| registered_module(file_name(name)).map(|m| m.base))
        .or_else(|| host_handle(name))
}

unsafe fn wide_to_string(p: *const u16) -> String {
    let mut n = 0;
    while *p.add(n) != 0 {
        n += 1;
    }
    String::from_utf16_lossy(std::slice::from_raw_parts(p, n))
}

unsafe fn ansi_to_string(p: *const c_char) -> String {
    CStr::from_ptr(p).to_string_lossy().into_owned()
}

/// A host path as the title sees it: `C:\` plus the path under the package root (or under
/// another package directory), separators `\`. A path outside every package directory is
/// returned as it is. Titles that find their data folder from their own module path
/// (`<dir>\<name>_Data`) need a drive-letter path to treat it as absolute.
fn title_path(host: &str) -> String {
    for dir in crate::paths::package_dirs() {
        let dir = dir.to_string_lossy().into_owned();
        let dir = dir.trim_end_matches('/');
        if let Some(rest) = host.strip_prefix(dir).and_then(|r| r.strip_prefix('/')) {
            return format!("C:\\{}", rest.replace('/', "\\"));
        }
    }
    host.to_string()
}

/// The path of module `h` (NULL = main module), or None for an unknown handle.
fn module_path(h: usize) -> Option<String> {
    let main = main_module();
    if h == 0 {
        return main.map(|m| title_path(&m.path));
    }
    if main.as_ref().is_some_and(|m| m.base == h) {
        return main.map(|m| title_path(&m.path));
    }
    if let Some(m) = registered_module_at(h) {
        return Some(title_path(&m.path));
    }
    host_name(h).map(|n| format!("C:\\Windows\\System32\\{n}.dll"))
}

/// Shared by `GetModuleHandle{A,W}`: NULL name is the main module.
fn module_handle(name: Option<String>) -> usize {
    let found = match name {
        None => main_module().map(|m| m.base),
        Some(n) => find_module(&n),
    };
    found.unwrap_or_else(|| {
        set_last_error(ERROR_MOD_NOT_FOUND);
        0
    })
}

unsafe fn module_handle_ex(flags: u32, name: usize, out: *mut usize, wide: bool) -> i32 {
    const FROM_ADDRESS: u32 = 4;
    // Pin and "unchanged refcount" are mutually exclusive.
    if out.is_null() || flags & !7 != 0 || flags & 3 == 3 {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    }
    *out = 0;
    let found = if flags & FROM_ADDRESS != 0 {
        crate::process::image_base_of(name)
    } else if name == 0 {
        main_module().map(|m| m.base)
    } else if wide {
        find_module(&wide_to_string(name as *const u16))
    } else {
        find_module(&ansi_to_string(name as *const c_char))
    };
    match found {
        Some(h) => {
            *out = h;
            1
        }
        None => {
            set_last_error(ERROR_MOD_NOT_FOUND);
            0
        }
    }
}

/// Copies `s` as UTF-16 into `buf` (capacity `size`), truncating like `GetModuleFileNameW`.
unsafe fn store_w(s: &str, buf: *mut u16, size: u32) -> u32 {
    let w: Vec<u16> = s.encode_utf16().collect();
    let cap = size as usize;
    let n = w.len().min(cap);
    std::ptr::copy_nonoverlapping(w.as_ptr(), buf, n);
    if n < cap {
        *buf.add(n) = 0;
        n as u32
    } else {
        *buf.add(cap - 1) = 0;
        set_last_error(ERROR_INSUFFICIENT_BUFFER);
        size
    }
}

unsafe fn store_a(s: &str, buf: *mut u8, size: u32) -> u32 {
    let b = s.as_bytes();
    let cap = size as usize;
    let n = b.len().min(cap);
    std::ptr::copy_nonoverlapping(b.as_ptr(), buf, n);
    if n < cap {
        *buf.add(n) = 0;
        n as u32
    } else {
        *buf.add(cap - 1) = 0;
        set_last_error(ERROR_INSUFFICIENT_BUFFER);
        size
    }
}

/// `GetModuleFileName*` common part; `store` writes the string and returns the result.
unsafe fn module_file_name(h: usize, buf: *mut c_void, size: u32, wide: bool) -> u32 {
    if size == 0 {
        set_last_error(ERROR_INSUFFICIENT_BUFFER);
        return 0;
    }
    if buf.is_null() {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    }
    let Some(path) = module_path(h) else {
        set_last_error(if h == 0 {
            ERROR_MOD_NOT_FOUND
        } else {
            ERROR_INVALID_HANDLE
        });
        return 0;
    };
    if wide {
        store_w(&path, buf as *mut u16, size)
    } else {
        store_a(&path, buf as *mut u8, size)
    }
}

unsafe fn proc_address(h: usize, name: *const c_char) -> *const c_void {
    let fail = |e| {
        set_last_error(e);
        std::ptr::null()
    };
    if name.is_null() {
        return fail(ERROR_INVALID_PARAMETER);
    }
    if let Some(m) = registered_module_at(h) {
        let r = if (name as usize) < 0x10000 {
            ExportRef::Ordinal(name as usize as u16)
        } else {
            match CStr::from_ptr(name).to_str() {
                Ok(n) => ExportRef::Name(n),
                Err(_) => return fail(ERROR_PROC_NOT_FOUND),
            }
        };
        return match m.export(r) {
            Some(a) => a as *const c_void,
            None => fail(ERROR_PROC_NOT_FOUND),
        };
    }
    let Some(module) = host_name(h) else {
        // The main module has no export table here; anything else is not a module.
        let main = main_module().is_some_and(|m| m.base == h);
        return fail(if main {
            ERROR_PROC_NOT_FOUND
        } else {
            ERROR_INVALID_HANDLE
        });
    };
    // An ordinal is a pointer value below 64 KiB.
    if (name as usize) < 0x10000 {
        return fail(ERROR_PROC_NOT_FOUND);
    }
    let Ok(n) = CStr::from_ptr(name).to_str() else {
        return fail(ERROR_PROC_NOT_FOUND);
    };
    match crate::lookup(&module, n) {
        Some(e) => e.addr as *const c_void,
        // An offline Steamworks client answers every function of its flat API.
        None if module == "steam_api64" && n.starts_with("Steam") => {
            if crate::log::on(crate::log::DEBUG) {
                eprintln!("nativ64: steam_api64!{n}: offline fallback");
            }
            crate::steam_api64::fallback(n) as *const c_void
        }
        None => fail(ERROR_PROC_NOT_FOUND),
    }
}

fn load_library(name: String) -> usize {
    if let Some(h) = find_module(&name) {
        return h;
    }
    // A package DLL nothing mapped at start: the base maps, registers and initialises it now.
    // The plug-in loaders ask this way (`GetModuleHandleA`, then `LoadLibraryA`, then
    // `GetProcAddress`; a NULL handle is a degraded run). A load that fails answers NULL with
    // the error, never an unwind into the guest.
    if let Some(base) = crate::process::load_module(file_name(&name)) {
        return base;
    }
    if crate::log::on(crate::log::DEBUG) {
        eprintln!("nativ64: LoadLibrary({name:?}) failed: module not found");
    }
    set_last_error(ERROR_MOD_NOT_FOUND);
    0
}

// ---------------------------------------------------------------- resources

/// The image a module handle names: `(base, size)`; handle NULL is the main module.
fn module_image(h: usize) -> Option<(usize, usize)> {
    let base = if h == 0 {
        main_module()?.base
    } else if main_module().is_some_and(|m| m.base == h)
        || registered_module_at(h).is_some()
        || crate::process::image_range_of(h).is_some_and(|(base, _)| base == h)
    {
        h
    } else {
        return None;
    };
    crate::process::image_range_of(base)
}

unsafe fn rd16(p: usize) -> u16 {
    unsafe { (p as *const u16).read_unaligned() }
}

unsafe fn rd32(p: usize) -> u32 {
    unsafe { (p as *const u32).read_unaligned() }
}

fn in_image(base: usize, size: usize, p: usize) -> bool {
    p >= base && p - base < size
}

/// `(address of the resource directory, its size)` of the image at `base`, if it has one.
unsafe fn resource_directory(base: usize, size: usize) -> Option<(usize, usize)> {
    if size < 0x40 || !in_image(base, size, base) {
        return None;
    }
    if unsafe { rd16(base) } != 0x5a4d {
        return None;
    }
    let nt = base + unsafe { rd32(base + 0x3c) } as usize;
    if !in_image(base, size, nt) || !in_image(base, size, nt + 0x100) {
        return None;
    }
    if unsafe { rd32(nt) } != 0x4550 {
        return None;
    }
    let opt = nt + 0x18;
    let dirs = match unsafe { rd16(opt) } {
        0x10b => opt + 96,
        0x20b => opt + 112,
        _ => return None,
    };
    let data_dir = dirs + 2 * 8; // the resource directory entry
    if !in_image(base, size, data_dir + 8) {
        return None;
    }
    let rva = unsafe { rd32(data_dir) } as usize;
    let len = unsafe { rd32(data_dir + 4) } as usize;
    if rva == 0 || len < 16 || !in_image(base, size, base + rva) {
        return None;
    }
    Some((base + rva, len))
}

/// The number of entries of a resource directory.
unsafe fn directory_count(dir: usize) -> usize {
    unsafe { rd16(dir + 12) as usize + rd16(dir + 14) as usize }
}

fn directory_entry(dir: usize, index: usize) -> usize {
    dir + 16 + index * 8
}

unsafe fn wide_eq_ci(a: usize, b: usize) -> bool {
    let mut i = 0;
    loop {
        let x = unsafe { rd16(a + i * 2) };
        let y = unsafe { rd16(b + i * 2) };
        let lower = |c: u16| -> u16 {
            if c < 0x80 && (c as u8).is_ascii_uppercase() {
                c + 32
            } else {
                c
            }
        };
        if x != y && lower(x) != lower(y) {
            return false;
        }
        match (x, y) {
            (0, 0) => return true,
            (0, _) | (_, 0) => return false,
            _ => i += 1,
        }
    }
}

/// Whether a directory entry is named/id'd `key`: an integer ID (<= 0xFFFF) or a UTF-16 string.
unsafe fn entry_matches(res_dir: usize, entry: usize, key: usize) -> bool {
    let raw = unsafe { rd32(entry) };
    let named = raw & 0x8000_0000 != 0;
    let value = (raw & 0x7fff_ffff) as usize;
    if key <= 0xFFFF {
        return !named && value == key;
    }
    if !named {
        return false;
    }
    let name = res_dir + value;
    (unsafe { rd16(name) } as usize) > 0 && unsafe { wide_eq_ci(name + 2, key) }
}

unsafe fn find_in_directory(dir: usize, res_dir: usize, key: usize) -> Option<usize> {
    for i in 0..unsafe { directory_count(dir) } {
        let entry = directory_entry(dir, i);
        if unsafe { entry_matches(res_dir, entry, key) } {
            return Some(entry);
        }
    }
    None
}

/// The subdirectory a directory entry points at, if it points at one.
fn subdirectory(res_dir: usize, entry: usize) -> Option<usize> {
    let offset = unsafe { rd32(entry + 4) };
    (offset & 0x8000_0000 != 0).then(|| res_dir + (offset & 0x7fff_ffff) as usize)
}

/// The `IMAGE_RESOURCE_DATA_ENTRY` a directory entry points at, if it points at one (that is the
/// `HRSRC` Win32 hands out).
fn data_entry(res_dir: usize, entry: usize) -> Option<usize> {
    let offset = unsafe { rd32(entry + 4) };
    (offset & 0x8000_0000 == 0).then(|| res_dir + offset as usize)
}

/// `HRSRC FindResourceExW(HMODULE, LPCWSTR type, LPCWSTR name, WORD language)`.
unsafe fn find_resource(h: usize, ty: usize, name: usize, language: u16) -> usize {
    let Some((base, size)) = module_image(h) else {
        set_last_error(ERROR_INVALID_HANDLE);
        return 0;
    };
    let Some((dir, _len)) = (unsafe { resource_directory(base, size) }) else {
        set_last_error(ERROR_RESOURCE_TYPE_NOT_FOUND);
        return 0;
    };
    let Some(type_entry) = (unsafe { find_in_directory(dir, dir, ty) }) else {
        set_last_error(ERROR_RESOURCE_TYPE_NOT_FOUND);
        return 0;
    };
    let Some(names) = subdirectory(dir, type_entry) else {
        set_last_error(ERROR_RESOURCE_NAME_NOT_FOUND);
        return 0;
    };
    let Some(name_entry) = (unsafe { find_in_directory(names, dir, name) }) else {
        set_last_error(ERROR_RESOURCE_NAME_NOT_FOUND);
        return 0;
    };
    let Some(languages) = subdirectory(dir, name_entry) else {
        set_last_error(ERROR_RESOURCE_LANG_NOT_FOUND);
        return 0;
    };
    let mut chosen = None;
    let mut neutral = None;
    let mut first = None;
    for i in 0..unsafe { directory_count(languages) } {
        let entry = directory_entry(languages, i);
        if unsafe { rd32(entry) } & 0x8000_0000 != 0 {
            continue;
        }
        first.get_or_insert(entry);
        let id = unsafe { rd32(entry) } as u16;
        if id == language {
            chosen = Some(entry);
            break;
        }
        if id == 0 {
            neutral = Some(entry);
        }
    }
    let Some(entry) = chosen.or(neutral).or(first) else {
        set_last_error(ERROR_RESOURCE_LANG_NOT_FOUND);
        return 0;
    };
    match data_entry(dir, entry) {
        Some(entry) => entry,
        None => {
            set_last_error(ERROR_RESOURCE_LANG_NOT_FOUND);
            0
        }
    }
}

unsafe fn load_resource(h: usize, resource: usize) -> usize {
    if resource == 0 {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    }
    let Some((base, size)) = module_image(h) else {
        set_last_error(ERROR_INVALID_HANDLE);
        return 0;
    };
    let offset = unsafe { rd32(resource) } as usize;
    let len = unsafe { rd32(resource + 4) } as usize;
    if offset == 0 || len == 0 || !in_image(base, size, base + offset) || offset + len > size {
        set_last_error(ERROR_INVALID_HANDLE);
        return 0;
    }
    base + offset
}

win32! {
    module "api-ms-win-core-libraryloader" => "kernel32";
    // The title only restricts where it loads its own plugins from; module lookup keeps its order.
    Native fn SetDllDirectoryW(_dir: *const u16) -> i32 { 1 }
    Native fn SetDefaultDllDirectories(_flags: u32) -> i32 { 1 }
    Native fn GetModuleHandleW(name: *const u16) -> usize {
        module_handle((!name.is_null()).then(|| wide_to_string(name)))
    }
    Native fn GetModuleHandleA(name: *const c_char) -> usize {
        module_handle((!name.is_null()).then(|| ansi_to_string(name)))
    }
    // GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS (4): `name` is an address inside the module.
    // PIN (1) and UNCHANGED_REFCOUNT (2) need no work: modules are never unloaded.
    Native fn GetModuleHandleExW(flags: u32, name: *const u16, out: *mut usize) -> i32 {
        module_handle_ex(flags, name as usize, out, true)
    }
    Native fn GetModuleHandleExA(flags: u32, name: *const c_char, out: *mut usize) -> i32 {
        module_handle_ex(flags, name as usize, out, false)
    }
    Native fn GetModuleFileNameW(h: usize, buf: *mut u16, size: u32) -> u32 {
        module_file_name(h, buf as *mut c_void, size, true)
    }
    Native fn GetModuleFileNameA(h: usize, buf: *mut u8, size: u32) -> u32 {
        module_file_name(h, buf as *mut c_void, size, false)
    }
    Native fn GetProcAddress(h: usize, name: *const c_char) -> *const c_void {
        proc_address(h, name)
    }
    // The resource entries the OpenMP runtime uses (RT_STRING blocks by id): the type/name are
    // integers when <= 0xFFFF, otherwise UTF-16 strings. The `HRSRC` is the image's own
    // IMAGE_RESOURCE_DATA_ENTRY, as Win32 hands out; LoadResource returns base + OffsetToData.
    Native fn FindResourceExW(h: usize, ty: usize, name: usize, language: u16) -> usize {
        unsafe { find_resource(h, ty, name, language) }
    }
    Native fn FindResourceW(h: usize, ty: usize, name: usize) -> usize {
        unsafe { find_resource(h, ty, name, 0) }
    }
    Native fn LoadResource(h: usize, resource: usize) -> usize {
        unsafe { load_resource(h, resource) }
    }
    Native fn SizeofResource(_h: usize, resource: usize) -> u32 {
        if resource == 0 {
            set_last_error(ERROR_INVALID_PARAMETER);
            return 0;
        }
        unsafe { rd32(resource + 4) }
    }
    Native fn LoadLibraryExW(name: *const u16, _file: usize, _flags: u32) -> usize {
        if name.is_null() {
            set_last_error(ERROR_INVALID_PARAMETER);
            return 0;
        }
        load_library(wide_to_string(name))
    }
    Native fn LoadLibraryW(name: *const u16) -> usize {
        if name.is_null() {
            set_last_error(ERROR_INVALID_PARAMETER);
            return 0;
        }
        load_library(wide_to_string(name))
    }
    Native fn LoadLibraryA(name: *const c_char) -> usize {
        if name.is_null() {
            set_last_error(ERROR_INVALID_PARAMETER);
            return 0;
        }
        load_library(ansi_to_string(name))
    }
    Native fn LoadLibraryExA(name: *const c_char, _file: usize, _flags: u32) -> usize {
        if name.is_null() {
            set_last_error(ERROR_INVALID_PARAMETER);
            return 0;
        }
        load_library(ansi_to_string(name))
    }
    Native fn FreeLibrary(h: usize) -> i32 {
        let known = main_module().is_some_and(|m| m.base == h)
            || registered_module_at(h).is_some()
            || host_name(h).is_some();
        if !known {
            set_last_error(ERROR_INVALID_HANDLE);
        }
        known as i32
    }
    // `FreeLibrary` then `ExitThread`: the caller's code may be in the module, so it never returns.
    Native fn FreeLibraryAndExitThread(h: usize, code: u32) -> ! {
        FreeLibrary(h);
        crate::handles::end_current_thread(code)
    }
    // Records that the module wants no DLL_THREAD_ATTACH/DETACH call (the base reads it);
    // ERROR_INVALID_HANDLE for an unknown module.
    Native fn DisableThreadLibraryCalls(h: usize) -> i32 {
        let known = FreeLibrary(h);
        if known != 0 {
            crate::process::disable_thread_calls(h);
        }
        known
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dll_directory_calls_succeed() {
        unsafe {
            assert_eq!(SetDllDirectoryW(std::ptr::null()), 1);
            assert_eq!(SetDefaultDllDirectories(0x1000), 1);
        }
    }
    use crate::api_ms_win_core_errorhandling::GetLastError;

    fn w(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    #[test]
    fn disable_thread_library_calls() {
        unsafe {
            let h = LoadLibraryW(w("kernel32.dll").as_ptr());
            assert_ne!(h, 0);
            assert_eq!(DisableThreadLibraryCalls(h), 1);
            assert_eq!(DisableThreadLibraryCalls(0x1234), 0);
            assert_eq!(GetLastError(), ERROR_INVALID_HANDLE);
        }
    }

    #[test]
    fn registered_both_names() {
        for n in [
            "GetModuleHandleW",
            "GetProcAddress",
            "LoadLibraryExW",
            "LoadLibraryW",
            "LoadLibraryA",
            "FreeLibrary",
            "FreeLibraryAndExitThread",
        ] {
            assert!(crate::lookup("api-ms-win-core-libraryloader-l1-2-0.dll", n).is_some());
            assert!(crate::lookup("kernel32", n).is_some());
        }
    }

    #[test]
    fn host_module_handles_and_proc_address() {
        unsafe {
            let k = LoadLibraryExW(w("KERNEL32.dll").as_ptr(), 0, 0);
            assert_ne!(k, 0);
            assert_eq!(GetModuleHandleW(w("kernel32").as_ptr()), k);
            assert_eq!(GetModuleHandleA(c"Kernel32.DLL".as_ptr()), k);
            assert_eq!(
                LoadLibraryExA(c"C:\\Windows\\System32\\kernel32.dll".as_ptr(), 0, 0),
                k
            );
            let a = LoadLibraryExW(w("api-ms-win-core-synch-l1-2-0.dll").as_ptr(), 0, 0);
            assert!(a != 0 && a != k);

            let p = GetProcAddress(k, c"GetTickCount64".as_ptr());
            assert_eq!(
                p,
                crate::api_ms_win_core_sysinfo::GetTickCount64 as *const c_void
            );
            assert!(GetProcAddress(k, c"NoSuchFunction".as_ptr()).is_null());
            assert_eq!(GetLastError(), ERROR_PROC_NOT_FOUND);
            assert!(GetProcAddress(k, 7 as *const c_char).is_null());
            assert_eq!(GetLastError(), ERROR_PROC_NOT_FOUND);
            assert!(GetProcAddress(k, std::ptr::null()).is_null());
            assert_eq!(GetLastError(), ERROR_INVALID_PARAMETER);
            assert!(GetProcAddress(0x1234, c"GetTickCount64".as_ptr()).is_null());
            assert_eq!(GetLastError(), ERROR_INVALID_HANDLE);

            assert_eq!(LoadLibraryW(w("kernel32.dll").as_ptr()), k);
            assert_eq!(LoadLibraryA(c"kernel32.dll".as_ptr()), k);
            assert_ne!(LoadLibraryW(w("xgameruntime.dll").as_ptr()), 0);
            assert_eq!(LoadLibraryW(w("nosuch.dll").as_ptr()), 0);
            assert_eq!(GetLastError(), ERROR_MOD_NOT_FOUND);
            assert_eq!(LoadLibraryW(std::ptr::null()), 0);

            assert_eq!(FreeLibrary(k), 1);
            assert_eq!(FreeLibrary(0x1234), 0);
            assert_eq!(GetLastError(), ERROR_INVALID_HANDLE);
        }
    }

    #[test]
    fn unknown_dll_is_not_found() {
        unsafe {
            assert_eq!(LoadLibraryExW(w("nosuch.dll").as_ptr(), 0, 0), 0);
            assert_eq!(GetLastError(), ERROR_MOD_NOT_FOUND);
            assert_eq!(GetModuleHandleW(w("nosuch.dll").as_ptr()), 0);
            assert_eq!(GetLastError(), ERROR_MOD_NOT_FOUND);
            assert_eq!(LoadLibraryExW(std::ptr::null(), 0, 0), 0);
            assert_eq!(GetLastError(), ERROR_INVALID_PARAMETER);
        }
    }

    #[test]
    fn module_file_names() {
        unsafe {
            let k = LoadLibraryExW(w("kernel32.dll").as_ptr(), 0, 0);
            let mut buf = [0u16; 128];
            let n = GetModuleFileNameW(k, buf.as_mut_ptr(), 128) as usize;
            assert_eq!(
                String::from_utf16_lossy(&buf[..n]),
                "C:\\Windows\\System32\\kernel32.dll"
            );
            let mut a = [0u8; 128];
            assert_eq!(GetModuleFileNameA(k, a.as_mut_ptr(), 128) as usize, n);
            // Truncation: size returned, NUL-terminated, ERROR_INSUFFICIENT_BUFFER.
            let mut small = [0xffffu16; 8];
            assert_eq!(GetModuleFileNameW(k, small.as_mut_ptr(), 8), 8);
            assert_eq!(small[7], 0);
            assert_eq!(GetLastError(), ERROR_INSUFFICIENT_BUFFER);
            assert_eq!(GetModuleFileNameW(k, buf.as_mut_ptr(), 0), 0);
            assert_eq!(GetModuleFileNameW(0x1234, buf.as_mut_ptr(), 128), 0);
            assert_eq!(GetLastError(), ERROR_INVALID_HANDLE);
            assert_eq!(GetModuleFileNameW(k, std::ptr::null_mut(), 128), 0);
        }
    }

    #[test]
    fn module_handle_ex() {
        let _g = crate::paths::MAIN_MODULE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        crate::process::set_main_module(0x1_4000_0000, "/games/prog.exe");
        crate::process::register_image_range(0x1_4000_0000, 0x1000);
        unsafe {
            let mut h = 1usize;
            assert_eq!(GetModuleHandleExW(0, std::ptr::null(), &mut h), 1);
            assert_eq!(h, 0x1_4000_0000);
            assert_eq!(
                GetModuleHandleExW(4, 0x1_4000_0800 as *const u16, &mut h),
                1
            );
            assert_eq!(h, 0x1_4000_0000);
            assert_eq!(GetModuleHandleExW(2, w("prog.exe").as_ptr(), &mut h), 1);
            assert_eq!(GetModuleHandleExA(0, c"nosuchmodule".as_ptr(), &mut h), 0);
            assert_eq!(h, 0);
            assert_eq!(
                crate::api_ms_win_core_errorhandling::GetLastError(),
                ERROR_MOD_NOT_FOUND
            );
            assert_eq!(GetModuleHandleExW(4, 0x10 as *const u16, &mut h), 0);
            // Pin and unchanged refcount together, and unknown bits, are refused.
            assert_eq!(GetModuleHandleExW(3, std::ptr::null(), &mut h), 0);
            assert_eq!(GetModuleHandleExW(8, std::ptr::null(), &mut h), 0);
            assert_eq!(
                GetModuleHandleExW(0, std::ptr::null(), std::ptr::null_mut()),
                0
            );
        }
    }

    #[test]
    fn main_module() {
        let _g = crate::paths::MAIN_MODULE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        crate::process::set_main_module(0x1_4000_0000, "/games/prog.exe");
        unsafe {
            assert_eq!(GetModuleHandleW(std::ptr::null()), 0x1_4000_0000);
            assert_eq!(GetModuleHandleW(w("PROG.exe").as_ptr()), 0x1_4000_0000);
            assert_eq!(GetModuleHandleA(c"prog".as_ptr()), 0x1_4000_0000);
            let mut buf = [0u16; 64];
            let n = GetModuleFileNameW(0, buf.as_mut_ptr(), 64) as usize;
            // The title sees a drive-letter path relative to the package root.
            assert_eq!(String::from_utf16_lossy(&buf[..n]), "C:\\prog.exe");
            let n = GetModuleFileNameW(0x1_4000_0000, buf.as_mut_ptr(), 64) as usize;
            assert_eq!(n, 11);
            assert!(GetProcAddress(0x1_4000_0000, c"Foo".as_ptr()).is_null());
            assert_eq!(GetLastError(), ERROR_PROC_NOT_FOUND);
            assert_eq!(FreeLibrary(0x1_4000_0000), 1);
        }
    }
    /// The module and image registries are process-global; these tests take turns.
    fn serial() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A minimal PE32+ image carrying one RT_STRING resource: type 6, name 1, language 0, four
    /// bytes at RVA 0x1100.
    fn fake_resource_image() -> usize {
        let size = 0x2000usize;
        // SAFETY: a fresh anonymous mapping of our own.
        let p = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                size,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        assert_ne!(p, libc::MAP_FAILED);
        let base = p as usize;
        let w16 = |off: usize, v: u16| unsafe { ((base + off) as *mut u16).write_unaligned(v) };
        let w32 = |off: usize, v: u32| unsafe { ((base + off) as *mut u32).write_unaligned(v) };
        w16(0, 0x5a4d); // MZ
        w32(0x3c, 0x40); // e_lfanew
        w32(0x40, 0x4550); // PE signature
        w16(0x58, 0x20b); // PE32+ optional header
                          // data directory 2 (resources): rva 0x1000, size 0x100
        w32(0xd8, 0x1000);
        w32(0xdc, 0x100);
        // resource directory at 0x1000: one id entry, the RT_STRING subdirectory
        let dir = 0x1000usize;
        w16(dir + 12, 0);
        w16(dir + 14, 1);
        w32(dir + 16, 6); // type RT_STRING
        w32(dir + 20, 0x8000_0020); // subdirectory at dir + 0x20
        let names = dir + 0x20;
        w16(names + 12, 0);
        w16(names + 14, 1);
        w32(names + 16, 1); // name id 1
        w32(names + 20, 0x8000_0000 | 0x40); // language directory at dir + 0x40
        let langs = dir + 0x40;
        w16(langs + 12, 0);
        w16(langs + 14, 1);
        w32(langs + 16, 0); // language 0 (neutral)
        w32(langs + 20, 0x60); // data entry at dir + 0x60
        let data_entry = dir + 0x60;
        w32(data_entry, 0x1100); // OffsetToData
        w32(data_entry + 4, 4); // Size
        unsafe {
            std::ptr::copy_nonoverlapping(b"abcd".as_ptr(), (base + 0x1100) as *mut u8, 4);
        }
        crate::process::register_image_range(base, size);
        base
    }

    fn unmap(base: usize) {
        crate::process::unregister_image_range(base);
        // SAFETY: the mapping was made by the test.
        unsafe { libc::munmap(base as *mut libc::c_void, 0x2000) };
    }

    #[test]
    fn an_unknown_package_dll_goes_to_the_runtime_loader() {
        let _serial = serial();
        fn loader(name: &str) -> Option<usize> {
            // the base maps the module and answers its base; anything else is not there
            (name.eq_ignore_ascii_case("nativ64lazy.dll") || name.eq_ignore_ascii_case("lazy.dll"))
                .then_some(0x1234_5000)
        }
        crate::process::set_module_loader(loader);
        let wide: Vec<u16> = "nativ64lazy.dll".encode_utf16().chain([0]).collect();
        let ansi = b"nativ64lazy.dll\0";
        unsafe {
            // LoadLibraryA/W hand the mapped module's base back as the handle.
            assert_eq!(LoadLibraryW(wide.as_ptr()), 0x1234_5000);
            assert_eq!(LoadLibraryA(ansi.as_ptr().cast()), 0x1234_5000);
            // The loader answers None for a name it cannot map: a load failure, not a crash.
            let missing: Vec<u16> = "nativ64missing.dll".encode_utf16().chain([0]).collect();
            assert_eq!(LoadLibraryW(missing.as_ptr()), 0);
            assert_eq!(GetLastError(), ERROR_MOD_NOT_FOUND);
            // The Ex forms ask the same loader.
            let ex = b"nativ64lazy.dll\0";
            assert_eq!(LoadLibraryExA(ex.as_ptr().cast(), 0, 0), 0x1234_5000);
        }
        crate::process::clear_module_loader();
    }

    #[test]
    fn resources_are_found_and_loaded() {
        let _serial = serial();
        let base = fake_resource_image();
        unsafe {
            let found = FindResourceExW(base, 6, 1, 0);
            assert_ne!(found, 0, "the RT_STRING resource: {}", GetLastError());
            let data = LoadResource(base, found);
            assert_eq!(data, base + 0x1100, "LoadResource returns the payload");
            assert_eq!(std::slice::from_raw_parts(data as *const u8, 4), b"abcd");
            assert_eq!(SizeofResource(base, found), 4);
            // FindResourceW is the same lookup with the neutral language
            assert_ne!(FindResourceW(base, 6, 1), 0);
            // a missing type, then a missing name, report their own errors
            assert_eq!(FindResourceExW(base, 99, 1, 0), 0);
            assert_eq!(GetLastError(), 1813);
            assert_eq!(FindResourceExW(base, 6, 99, 0), 0);
            assert_eq!(GetLastError(), 1814);
            assert_eq!(LoadResource(base, 0), 0);
            assert_eq!(GetLastError(), 87);
            assert_eq!(SizeofResource(base, 0), 0);
        }
        unmap(base);
    }

    #[test]
    fn get_module_handle_ex_resolves_names_and_addresses() {
        let _serial = serial();
        let base = fake_resource_image();
        crate::process::register_module(
            "nativ64fake.dll",
            "C:\\nativ64fake.dll",
            base,
            std::sync::Arc::new(|_| None),
        );
        unsafe {
            let mut h = 0usize;
            let name: Vec<u16> = "nativ64fake.dll".encode_utf16().chain([0]).collect();
            assert_eq!(GetModuleHandleExW(0, name.as_ptr(), &mut h), 1);
            assert_eq!(h, base);
            // by address, with the image range registered
            h = 0;
            assert_eq!(
                GetModuleHandleExW(4, (base + 0x100) as *const u16, &mut h),
                1
            );
            assert_eq!(h, base);
            // unknown names and bad flags are refused with their errors
            let missing: Vec<u16> = "nativ64nope.dll".encode_utf16().chain([0]).collect();
            assert_eq!(GetModuleHandleExW(0, missing.as_ptr(), &mut h), 0);
            assert_eq!(h, 0);
            assert_eq!(GetLastError(), 126);
            assert_eq!(GetModuleHandleExW(0x8, std::ptr::null(), &mut h), 0);
            assert_eq!(GetLastError(), 87);
            assert_eq!(
                GetModuleHandleExW(0, std::ptr::null(), std::ptr::null_mut()),
                0
            );
        }
        crate::process::unregister_module("nativ64fake.dll");
        unmap(base);
    }
}
