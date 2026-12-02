//! Fake Thread and Process Environment Blocks, reachable through `gs` like on Windows.
//!
//! Windows code reads `gs:[0x30]` (the TEB itself), `gs:[0x58]` (static TLS array),
//! `gs:[0x60]` (the PEB) and so on. Rust and glibc on x86-64 Linux use `fs` for their own
//! thread pointer, so `gs` is free: we point it at a zeroed TEB per guest thread.
//!
//! Gap: threads created by nativ64 itself (`CreateThread`) do not get a TEB yet. When they
//! do, they must call [`install_for_current_thread`] (and set up static TLS) on the new
//! thread before running guest code.

use crate::stubs::errno;
use crate::LoadError;
use std::sync::OnceLock;

pub const TEB_SIZE: usize = 0x2000;
const PEB_SIZE: usize = 0x1000;

const ARCH_SET_GS: libc::c_long = 0x1001;

// TEB offsets (x64).
pub const TEB_EXCEPTION_LIST: usize = 0x00;
pub const TEB_STACK_BASE: usize = 0x08;
pub const TEB_STACK_LIMIT: usize = 0x10;
pub const TEB_SELF: usize = 0x30;
pub const TEB_PROCESS_ID: usize = 0x40;
pub const TEB_THREAD_ID: usize = 0x48;
pub const TEB_TLS_POINTER: usize = 0x58;
pub const TEB_PEB: usize = 0x60;
pub const TEB_LAST_ERROR: usize = 0x68;
// PEB offsets (x64).
pub const PEB_IMAGE_BASE: usize = 0x10;
pub const PEB_PROCESS_PARAMETERS: usize = 0x20;
pub const PEB_PROCESS_HEAP: usize = 0x30;

static PEB: OnceLock<usize> = OnceLock::new();

fn alloc_zeroed_pages(len: usize, what: &'static str) -> Result<*mut u8, LoadError> {
    let p = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            len,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
            -1,
            0,
        )
    };
    if p == libc::MAP_FAILED {
        return Err(LoadError::Os(what, errno()));
    }
    Ok(p.cast())
}

unsafe fn put(base: *mut u8, off: usize, v: usize) {
    base.add(off).cast::<usize>().write(v);
}

/// The process's PEB, allocated on first use (zeroed, then ProcessHeap filled in).
pub fn peb() -> Result<*mut u8, LoadError> {
    if let Some(&p) = PEB.get() {
        return Ok(p as *mut u8);
    }
    let p = alloc_zeroed_pages(PEB_SIZE, "mmap(PEB)")?;
    // SAFETY: `p` is a fresh writable page.
    unsafe {
        put(p, PEB_PROCESS_HEAP, process_heap());
        put(p, PEB_PROCESS_PARAMETERS, process_parameters());
    }
    match PEB.set(p as usize) {
        Ok(()) => Ok(p),
        Err(_) => {
            // Lost a race: use the winner's block.
            unsafe { libc::munmap(p.cast(), PEB_SIZE) };
            Ok(PEB.get().copied().unwrap_or(0) as *mut u8)
        }
    }
}

/// Calls a no-argument win64 export of kernel32 that returns a pointer (0 when absent).
fn call_ptr(name: &str) -> usize {
    match nativ64::lookup("kernel32", name) {
        Some(e) => {
            // SAFETY: the export is a win64 function taking no argument.
            let f: extern "win64" fn() -> usize = unsafe { std::mem::transmute(e.addr) };
            f()
        }
        None => 0,
    }
}

/// Length in UTF-16 units of the NUL-terminated string at `p`.
unsafe fn wlen(p: *const u16) -> usize {
    let mut n = 0;
    while *p.add(n) != 0 {
        n += 1;
    }
    n
}

/// An `RTL_USER_PROCESS_PARAMETERS` (normalized, never freed): the command line, the image
/// path (the command line's first word) and the environment block. Windows code reads
/// `PEB.ProcessParameters` for these and for the console flags.
fn process_parameters() -> usize {
    const SIZE: usize = 0x1000;
    let Ok(p) = alloc_zeroed_pages(SIZE, "mmap(process parameters)") else {
        return 0;
    };
    let cmd = call_ptr("GetCommandLineW") as *const u16;
    // SAFETY: `p` is a fresh writable page; `cmd`, when set, is a NUL-terminated string that
    // lives for the process.
    unsafe {
        p.cast::<u32>().write(SIZE as u32); // MaximumLength
        p.add(4).cast::<u32>().write(0x400); // Length
        p.add(8).cast::<u32>().write(1); // Flags: RTL_USER_PROC_PARAMS_NORMALIZED
        let ustr = |at: usize, s: *const u16, units: usize| {
            p.add(at).cast::<u16>().write((units * 2) as u16);
            p.add(at + 2).cast::<u16>().write((units * 2 + 2) as u16);
            p.add(at + 8).cast::<usize>().write(s as usize);
        };
        if !cmd.is_null() {
            let n = wlen(cmd);
            ustr(0x70, cmd, n); // CommandLine
            let units = std::slice::from_raw_parts(cmd, n);
            let end = if units.first() == Some(&(b'"' as u16)) {
                units[1..]
                    .iter()
                    .position(|&c| c == b'"' as u16)
                    .map_or(n, |i| i + 2)
            } else {
                units.iter().position(|&c| c == b' ' as u16).unwrap_or(n)
            };
            ustr(0x60, cmd, end); // ImagePathName (the first word, quotes kept)
        }
        let env = call_ptr("GetEnvironmentStringsW");
        p.add(0x80).cast::<usize>().write(env);
    }
    p as usize
}

/// Sets `PEB.ImageBaseAddress` (the main executable's base).
pub fn set_image_base(base: u64) -> Result<(), LoadError> {
    let p = peb()?;
    // SAFETY: the PEB page is ours and writable.
    unsafe { put(p, PEB_IMAGE_BASE, base as usize) };
    Ok(())
}

/// nativ64's process heap handle if it exports `GetProcessHeap`, else 0.
fn process_heap() -> usize {
    match nativ64::lookup("kernel32", "GetProcessHeap") {
        Some(e) => {
            // SAFETY: the export is a win64 function taking no argument.
            let f: extern "win64" fn() -> usize = unsafe { std::mem::transmute(e.addr) };
            f()
        }
        None => 0,
    }
}

/// A thread's TEB. Unmapped on drop (the thread must not touch `gs` afterwards).
pub struct Teb {
    ptr: *mut u8,
    stack_lo: usize,
}

impl Teb {
    pub fn as_ptr(&self) -> *mut u8 {
        self.ptr
    }

    /// Sets `TEB.ThreadLocalStoragePointer`.
    pub fn set_tls_pointer(&self, array: *mut usize) {
        // SAFETY: the TEB is ours and writable.
        unsafe { put(self.ptr, TEB_TLS_POINTER, array as usize) };
    }
}

impl Drop for Teb {
    fn drop(&mut self) {
        nativ64::api_ms_win_core_memory::unregister_stack(self.stack_lo);
        unsafe { libc::munmap(self.ptr.cast(), TEB_SIZE) };
    }
}

/// Allocates a TEB for the calling thread and points `gs` at it.
/// `stack_base` is the high end of the stack, `stack_limit` the low end.
pub fn install_for_current_thread(stack_base: usize, stack_limit: usize) -> Result<Teb, LoadError> {
    let peb = peb()?;
    let ptr = alloc_zeroed_pages(TEB_SIZE, "mmap(TEB)")?;
    // SAFETY: `ptr` is a fresh writable block of TEB_SIZE bytes.
    unsafe {
        put(ptr, TEB_EXCEPTION_LIST, usize::MAX);
        put(ptr, TEB_STACK_BASE, stack_base);
        put(ptr, TEB_STACK_LIMIT, stack_limit);
        put(ptr, TEB_SELF, ptr as usize);
        put(ptr, TEB_PROCESS_ID, libc::getpid() as usize);
        put(ptr, TEB_THREAD_ID, libc::syscall(libc::SYS_gettid) as usize);
        put(ptr, TEB_PEB, peb as usize);
    }
    let r = unsafe { libc::syscall(libc::SYS_arch_prctl, ARCH_SET_GS, ptr as usize) };
    if r != 0 {
        let e = errno();
        unsafe { libc::munmap(ptr.cast(), TEB_SIZE) };
        return Err(LoadError::Os("arch_prctl(ARCH_SET_GS)", e));
    }
    nativ64::api_ms_win_core_memory::register_stack(stack_limit, stack_base);
    Ok(Teb {
        ptr,
        stack_lo: stack_limit,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peb_has_process_parameters() {
        let peb = peb().unwrap();
        // SAFETY: the PEB page and the parameters block are ours and live for the process.
        unsafe {
            let pp = peb.add(PEB_PROCESS_PARAMETERS).cast::<*const u8>().read();
            assert!(!pp.is_null());
            assert_eq!(pp.add(8).cast::<u32>().read(), 1, "normalized flag");
            let env = pp.add(0x80).cast::<usize>().read();
            assert_ne!(env, 0, "environment block");
        }
    }
}
