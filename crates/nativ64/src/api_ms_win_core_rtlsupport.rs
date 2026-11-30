//! `api-ms-win-core-rtlsupport`: `RtlPcToFileHeader`, the image containing an address, and the
//! unwinding support (`RtlLookupFunctionEntry`, `RtlVirtualUnwind`, `RtlCaptureContext`,
//! `RtlRestoreContext`, `RtlUnwindEx`, `RtlUnwind`, `RtlAddFunctionTable`, `RtlDeleteFunctionTable`); the logic is in
//! [`crate::seh`].
//!
//! Images are the ranges registered with [`crate::process::register_image_range`] (the main
//! image and the guest DLLs). An address outside every registered image gives `NULL`, as on
//! Windows.

use crate::process::image_base_of;
use crate::seh;
use crate::{Export, Status};

/// The assembly functions, which cannot go through `win32!` (a Rust wrapper would change
/// the frame they capture). Also known under `kernel32`.
pub static ASM_EXPORTS: &[Export] = &[
    Export {
        module: "api-ms-win-core-rtlsupport",
        name: "RtlCaptureContext",
        addr: seh::nativ64_rtl_capture_context as *const (),
        status: Status::Native,
    },
    Export {
        module: "kernel32",
        name: "RtlCaptureContext",
        addr: seh::nativ64_rtl_capture_context as *const (),
        status: Status::Native,
    },
    Export {
        module: "api-ms-win-core-rtlsupport",
        name: "RtlRestoreContext",
        addr: seh::nativ64_rtl_restore_context as *const (),
        status: Status::Native,
    },
    Export {
        module: "kernel32",
        name: "RtlRestoreContext",
        addr: seh::nativ64_rtl_restore_context as *const (),
        status: Status::Native,
    },
    Export {
        module: "api-ms-win-core-rtlsupport",
        name: "RtlUnwindEx",
        addr: seh::nativ64_rtl_unwind_ex as *const (),
        status: Status::Native,
    },
    Export {
        module: "kernel32",
        name: "RtlUnwindEx",
        addr: seh::nativ64_rtl_unwind_ex as *const (),
        status: Status::Native,
    },
    Export {
        module: "api-ms-win-core-rtlsupport",
        name: "RtlUnwind",
        addr: seh::nativ64_rtl_unwind as *const (),
        status: Status::Native,
    },
    Export {
        module: "kernel32",
        name: "RtlUnwind",
        addr: seh::nativ64_rtl_unwind as *const (),
        status: Status::Native,
    },
];

/// Reads one machine word at `addr` of our own address space without faulting
/// (`process_vm_readv` reports EFAULT instead of raising SIGSEGV).
fn peek(addr: usize) -> Option<usize> {
    let mut value = 0usize;
    let local = libc::iovec {
        iov_base: (&mut value as *mut usize).cast(),
        iov_len: size_of::<usize>(),
    };
    let remote = libc::iovec {
        iov_base: addr as *mut libc::c_void,
        iov_len: size_of::<usize>(),
    };
    let n = unsafe { libc::process_vm_readv(libc::getpid(), &local, 1, &remote, 1, 0) };
    (n == size_of::<usize>() as isize).then_some(value)
}

/// The frame-pointer walk behind `RtlCaptureStackBackTrace`. `skip` frames are dropped (the first
/// address handed out is the return address of the caller of this function, as on Windows) and up
/// to `capture` return addresses are stored.
///
/// # Safety
/// `backtrace` is NULL or writable for `capture` words; `hash` is NULL or writable.
unsafe fn capture_backtrace(skip: u32, capture: u32, backtrace: *mut usize, hash: *mut u32) -> u16 {
    let mut frame: usize;
    // SAFETY: reading the frame pointer register is always valid.
    unsafe {
        core::arch::asm!("mov {}, rbp", out(reg) frame, options(nomem, nostack, preserves_flags))
    };
    let mut stored = 0u16;
    let mut skipped = 0u32;
    let mut value = 0u32;
    while (stored as u32) < capture && frame != 0 {
        let (Some(next), Some(ret)) = (peek(frame), peek(frame + size_of::<usize>())) else {
            break;
        };
        if ret != 0 {
            if skipped < skip {
                skipped += 1;
            } else {
                // SAFETY: the caller promised `capture` writable word slots.
                unsafe { *backtrace.add(stored as usize) = ret };
                value = value.rotate_left(5) ^ (ret as u32);
                stored += 1;
            }
        }
        if next <= frame {
            break;
        }
        frame = next;
    }
    if !hash.is_null() {
        // SAFETY: the caller promised a writable word.
        unsafe { *hash = value };
    }
    stored
}

win32! {
    module "api-ms-win-core-rtlsupport" => "kernel32";
    // Returns the base of the image holding `pc` (and stores it in `*base` when `base` is not
    // NULL), or NULL (also stored) when `pc` is in no image.
    Native fn RtlPcToFileHeader(pc: usize, base: *mut usize) -> usize {
        let b = image_base_of(pc).unwrap_or(0);
        if !base.is_null() {
            *base = b;
        }
        b
    }
    // The function table entry covering `pc` (NULL for a leaf function or an unknown address);
    // `*base` receives the image base. The history table is ignored.
    Native fn RtlLookupFunctionEntry(pc: usize, base: *mut usize, _history: usize) -> usize {
        let (b, entry) = seh::lookup_function_entry(pc);
        if !base.is_null() {
            *base = b;
        }
        entry
    }
    // USHORT RtlCaptureStackBackTrace(ULONG FramesToSkip, ULONG FramesToCapture, PVOID *BackTrace,
    // PULONG BackTraceHash): the frame-pointer walk; the hash is a rotate-xor fold of the
    // addresses (it only has to be deterministic: the CRT uses it as a stack-trace key).
    Native fn RtlCaptureStackBackTrace(
        skip: u32,
        capture: u32,
        backtrace: *mut usize,
        hash: *mut u32
    ) -> u16 {
        if backtrace.is_null() || capture == 0 {
            return 0;
        }
        unsafe { capture_backtrace(skip, capture, backtrace, hash) }
    }
    // Moves `ctx` to the caller's frame; returns the language handler of the frame when it has
    // one of `handler_type` (1 = exception, 2 = unwind). A malformed unwind info returns NULL
    // and leaves `ctx` unchanged.
    Native fn RtlVirtualUnwind(
        handler_type: u32,
        base: usize,
        pc: usize,
        entry: *const seh::RuntimeFunction,
        ctx: *mut u8,
        handler_data: *mut usize,
        establisher: *mut usize,
        ptrs: *mut usize
    ) -> usize {
        match seh::virtual_unwind(handler_type, base, pc, entry, ctx, ptrs) {
            Ok(u) => {
                if !handler_data.is_null() && u.handler != 0 {
                    *handler_data = u.handler_data;
                }
                if !establisher.is_null() {
                    *establisher = u.establisher;
                }
                u.handler
            }
            Err(_) => 0,
        }
    }
    Native fn RtlAddFunctionTable(table: usize, count: u32, base: usize) -> u8 {
        seh::add_function_table(table, count, base) as u8
    }
    Native fn RtlDeleteFunctionTable(table: usize) -> u8 {
        seh::delete_function_table(table) as u8
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::process::{register_image_range, unregister_image_range};

    #[test]
    fn registered() {
        assert!(
            crate::lookup("api-ms-win-core-rtlsupport-l1-1-0.dll", "RtlPcToFileHeader").is_some()
        );
    }

    /// The image ranges are process-global: serialize the two tests that register fake ones (they
    /// can otherwise release each other's range when the allocator hands back the same address).
    fn serial() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A base for fake images: zero-filled readable pages (no `MZ` header, so no function table
    /// is read), left mapped for the rest of the run. The image ranges stay registered after the
    /// test, so the addresses must not be handed to another test's mapping, which would then
    /// appear to lie inside an image (and a fixed fake address can fall inside what a sanitizer
    /// reserves for itself, such as ThreadSanitizer's shadow).
    fn image_space() -> usize {
        // SAFETY: maps an anonymous range of our own, never unmapped.
        unsafe {
            let size = 0x4_0000;
            let p = libc::mmap(
                std::ptr::null_mut(),
                size,
                libc::PROT_READ,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE,
                -1,
                0,
            );
            assert_ne!(p, libc::MAP_FAILED);
            (p as usize + 0xffff) & !0xffff
        }
    }

    #[test]
    fn finds_the_image_of_an_address() {
        let _serial = serial();
        let b0 = image_space();
        register_image_range(b0, 0x1000);
        register_image_range(b0 + 0x1_0000, 0x2000);
        unsafe {
            let mut b = 1usize;
            assert_eq!(RtlPcToFileHeader(b0, &mut b), b0);
            assert_eq!(b, b0);
            assert_eq!(RtlPcToFileHeader(b0 + 0x1_1fff, &mut b), b0 + 0x1_0000);
            assert_eq!(b, b0 + 0x1_0000);
        }
        // the ranges are process-global: a later test can map at the same address
        unregister_image_range(b0);
        unregister_image_range(b0 + 0x1_0000);
    }

    #[test]
    fn address_outside_every_image() {
        let _serial = serial();
        let b0 = image_space();
        register_image_range(b0, 0x1000);
        unsafe {
            let mut b = 1usize;
            assert_eq!(RtlPcToFileHeader(b0 + 0x1000, &mut b), 0);
            assert_eq!(b, 0);
            assert_eq!(RtlPcToFileHeader(0x10, &mut b), 0);
            // NULL out pointer is allowed
            assert_eq!(RtlPcToFileHeader(b0 + 0x800, std::ptr::null_mut()), b0);
        }
        unregister_image_range(b0);
    }
    #[test]
    fn capture_stack_backtrace_walks_the_frames() {
        let mut frames = [0usize; 16];
        let mut hash = 0u32;
        unsafe {
            let n =
                RtlCaptureStackBackTrace(0, frames.len() as u32, frames.as_mut_ptr(), &mut hash);
            assert!(n > 0, "at least the caller's frame");
            assert_ne!(frames[0], 0);
            assert_ne!(hash, 0);
            // skipping the first frame changes which address comes first
            let mut skipped = [0usize; 8];
            let m = RtlCaptureStackBackTrace(
                1,
                skipped.len() as u32,
                skipped.as_mut_ptr(),
                std::ptr::null_mut(),
            );
            assert!(m > 0);
            assert_ne!(skipped[0], frames[0], "one frame was skipped");
            // nothing to capture / no buffer is a no-op
            assert_eq!(
                RtlCaptureStackBackTrace(0, 0, frames.as_mut_ptr(), std::ptr::null_mut()),
                0
            );
            assert_eq!(
                RtlCaptureStackBackTrace(0, 4, std::ptr::null_mut(), std::ptr::null_mut()),
                0
            );
        }
    }
}
