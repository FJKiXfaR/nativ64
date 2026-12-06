//! The table a mod is handed: a versioned C structure whose first two fields are its shape.
//!
//! A mod built against an older table keeps working because it reads `size` first and only
//! calls the pointers that fit. Nothing in the table names a Rust type, so a mod may be
//! written in any language that can call C.

use std::ffi::{c_char, c_void, CStr};
use std::sync::atomic::{AtomicUsize, Ordering};

/// The table version this runtime fills. A mod states the lowest it accepts.
pub const ABI: u32 = 1;

/// Log levels, low to high.
pub const LOG_ERROR: u32 = 1;
pub const LOG_WARN: u32 = 2;
pub const LOG_INFO: u32 = 3;
pub const LOG_DEBUG: u32 = 4;

/// A hook as a mod sees it: an opaque handle it passes back to the table.
#[repr(C)]
pub struct N64Hook {
    target: usize,
}

/// What a mod is given.
#[repr(C)]
pub struct N64ModApi {
    /// The table's version, [`ABI`].
    pub abi: u32,
    /// The table's size in bytes, so a mod can tell which fields exist.
    pub size: u32,
    /// Jumps `target` to `detour`, or returns null with the reason logged.
    ///
    /// # Safety
    ///
    /// `target` must be a function of a loaded image whose bytes may be rewritten.
    pub hook_install:
        unsafe extern "C" fn(target: *mut c_void, detour: *mut c_void) -> *mut N64Hook,
    /// The address that runs what `target` ran before the hook.
    ///
    /// # Safety
    ///
    /// `hook` must come from [`Self::hook_install`] and still be installed.
    pub hook_original: unsafe extern "C" fn(hook: *mut N64Hook) -> *mut c_void,
    /// Puts the original bytes back and frees the trampoline.
    ///
    /// # Safety
    ///
    /// As [`Self::hook_original`]. The handle is invalid afterwards.
    pub hook_remove: unsafe extern "C" fn(hook: *mut N64Hook) -> i32,
    /// Changes the protection of mapped pages, returning 0 or an operating-system error.
    ///
    /// # Safety
    ///
    /// The range must be mapped.
    pub protect: unsafe extern "C" fn(
        addr: *mut c_void,
        len: usize,
        prot: u32,
        old: *mut u32,
    ) -> i32,
    /// The base address of a loaded image by file name, or null.
    ///
    /// # Safety
    ///
    /// `name` must point at a NUL-terminated string.
    pub module_base: unsafe extern "C" fn(name: *const c_char) -> *mut c_void,
    /// Writes one line to the loader's log.
    ///
    /// # Safety
    ///
    /// `msg` must point at a NUL-terminated string.
    pub log: unsafe extern "C" fn(level: u32, msg: *const c_char),
}

/// What a mod exports: `n64_mod_init` returns this.
#[repr(C)]
pub struct N64ModInfo {
    /// The lowest table version the mod accepts.
    pub api_min: u32,
    /// A NUL-terminated name, shown in the log.
    pub name: *const c_char,
    /// A NUL-terminated version, shown in the log.
    pub version: *const c_char,
    /// Called once with the table; returns 0 to stay loaded.
    ///
    /// # Safety
    ///
    /// The host passes a table that lives as long as the mod.
    pub init: unsafe extern "C" fn(api: *const N64ModApi) -> i32,
    /// Called before the process exits, if `init` returned 0.
    ///
    /// # Safety
    ///
    /// Called once, on the thread that unloads.
    pub shutdown: Option<unsafe extern "C" fn()>,
}

/// Where the runtime finds the images the title was loaded from, set by the host.
static MODULE_RESOLVER: AtomicUsize = AtomicUsize::new(0);

/// Gives the table an image lookup. The host calls this once before any mod loads; without it
/// [`N64ModApi::module_base`] returns null.
pub fn set_module_resolver(f: unsafe extern "C" fn(*const c_char) -> *mut c_void) {
    MODULE_RESOLVER.store(f as usize, Ordering::SeqCst);
}

/// The table this runtime hands out.
pub fn table() -> N64ModApi {
    N64ModApi {
        abi: ABI,
        size: std::mem::size_of::<N64ModApi>() as u32,
        hook_install,
        hook_original,
        hook_remove,
        protect,
        module_base,
        log,
    }
}

unsafe extern "C" fn hook_install(
    target: *mut c_void,
    detour: *mut c_void,
) -> *mut N64Hook {
    match crate::hook::install(target as usize, detour as usize) {
        Ok(hook) => {
            let handle = Box::new(N64Hook {
                target: hook.target(),
            });
            // the trampoline belongs to the hook table, not to the handle
            std::mem::forget(hook);
            Box::into_raw(handle)
        }
        Err(e) => {
            crate::log(LOG_ERROR, &format!("hook at {target:p} refused: {e}"));
            std::ptr::null_mut()
        }
    }
}

unsafe extern "C" fn hook_original(hook: *mut N64Hook) -> *mut c_void {
    let Some(hook) = hook.as_ref() else {
        return std::ptr::null_mut();
    };
    match crate::hook::trampoline_of(hook.target) {
        Some(trampoline) => trampoline as *mut c_void,
        None => std::ptr::null_mut(),
    }
}

unsafe extern "C" fn hook_remove(hook: *mut N64Hook) -> i32 {
    if hook.is_null() {
        return -1;
    }
    let handle = Box::from_raw(hook);
    match crate::hook::remove(handle.target) {
        Ok(()) => 0,
        Err(e) => {
            crate::log(LOG_ERROR, &format!("hook removal failed: {e}"));
            -1
        }
    }
}

unsafe extern "C" fn protect(
    addr: *mut c_void,
    len: usize,
    prot: u32,
    old: *mut u32,
) -> i32 {
    if !old.is_null() {
        // there is no portable way to read the old protection; a caller that needs it asks
        // the operating system itself
        *old = 0;
    }
    libc::mprotect(addr, len, prot as i32)
}

unsafe extern "C" fn module_base(name: *const c_char) -> *mut c_void {
    let f = MODULE_RESOLVER.load(Ordering::SeqCst);
    if f == 0 || name.is_null() {
        return std::ptr::null_mut();
    }
    let f: unsafe extern "C" fn(*const c_char) -> *mut c_void = std::mem::transmute(f);
    f(name)
}

unsafe extern "C" fn log(level: u32, msg: *const c_char) {
    if msg.is_null() {
        return;
    }
    let text = CStr::from_ptr(msg).to_string_lossy();
    crate::log(level, &text);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_describes_itself_before_anything_else() {
        let t = table();
        assert_eq!(t.abi, ABI);
        assert_eq!(t.size as usize, std::mem::size_of::<N64ModApi>());
        // the two fields a mod reads first come first
        assert_eq!(std::mem::offset_of!(N64ModApi, abi), 0);
        assert_eq!(std::mem::offset_of!(N64ModApi, size), 4);
    }
}
