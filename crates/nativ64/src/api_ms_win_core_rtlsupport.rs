//! `api-ms-win-core-rtlsupport`: `RtlPcToFileHeader`, the image containing an address, and the
//! unwinding support (`RtlLookupFunctionEntry`, `RtlVirtualUnwind`, `RtlCaptureContext`,
//! `RtlRestoreContext`, `RtlUnwindEx`, `RtlUnwind`, `RtlAddFunctionTable`, `RtlDeleteFunctionTable`); the logic is in
//! [`crate::seh`]. `RtlCaptureStackBackTrace` walks the caller's stack with the same unwind
//! support.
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
        name: "RtlCaptureStackBackTrace",
        addr: nativ64_rtl_capture_stack_back_trace as *const (),
        status: Status::Native,
    },
    Export {
        module: "kernel32",
        name: "RtlCaptureStackBackTrace",
        addr: nativ64_rtl_capture_stack_back_trace as *const (),
        status: Status::Native,
    },
    Export {
        module: "api-ms-win-core-rtlsupport",
        name: "RtlRestoreContext",
        addr: seh::rtl_restore_context as *const (),
        status: Status::Native,
    },
    Export {
        module: "kernel32",
        name: "RtlRestoreContext",
        addr: seh::rtl_restore_context as *const (),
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

// RtlCaptureStackBackTrace(skip, count, frames, hash): captures the context of its own caller
// (the `Rip` of the capture is the return address, `Rsp` the value after return, the other
// registers are the caller's) and hands it to `walk_stack`. Written in assembly because a Rust
// wrapper would change the frame it captures.
std::arch::global_asm!(
    ".text",
    ".globl nativ64_rtl_capture_stack_back_trace",
    ".type nativ64_rtl_capture_stack_back_trace,@function",
    "nativ64_rtl_capture_stack_back_trace:",
    "sub rsp, 0x528",
    "mov [rsp+0x500], rcx",
    "mov [rsp+0x508], rdx",
    "mov [rsp+0x510], r8",
    "mov [rsp+0x518], r9",
    "lea rcx, [rsp+0x30]",
    "call nativ64_rtl_capture_context",
    "lea rax, [rsp+0x530]",
    "mov [rsp+0x30+0x98], rax",
    "mov rax, [rsp+0x528]",
    "mov [rsp+0x30+0xf8], rax",
    "lea rcx, [rsp+0x30]",
    "mov edx, [rsp+0x500]",
    "mov r8d, [rsp+0x508]",
    "mov r9, [rsp+0x510]",
    "mov rax, [rsp+0x518]",
    "mov [rsp+0x20], rax",
    "call {walk}",
    "add rsp, 0x528",
    "ret",
    ".size nativ64_rtl_capture_stack_back_trace, .-nativ64_rtl_capture_stack_back_trace",
    walk = sym walk_stack,
);

unsafe extern "win64" {
    fn nativ64_rtl_capture_stack_back_trace(
        skip: u32,
        count: u32,
        frames: *mut usize,
        hash: *mut u32,
    ) -> u16;
}

/// The most frames one call looks at, skipped ones included.
const MAX_WALK: usize = 256;

/// The bounds `(low, high)` of the calling thread's stack: the TEB's for a guest thread, the
/// host's for any other.
fn stack_bounds() -> Option<(usize, usize)> {
    // SAFETY: ARCH_GET_GS only writes the base into `gs`; a non-zero base is a guest TEB
    // (`gs:[0x30]` is its self pointer), else the host thread's attributes are asked.
    unsafe {
        let mut gs = 0u64;
        if libc::syscall(libc::SYS_arch_prctl, 0x1004, &mut gs as *mut u64) == 0 && gs != 0 {
            let teb: usize;
            core::arch::asm!("mov {}, gs:[0x30]", out(reg) teb, options(nostack, readonly, preserves_flags));
            let teb = teb as *const usize;
            let (lo, hi) = (*teb.byte_add(0x10), *teb.byte_add(0x08));
            return (lo < hi).then_some((lo, hi));
        }
        let mut attr: libc::pthread_attr_t = std::mem::zeroed();
        if libc::pthread_getattr_np(libc::pthread_self(), &mut attr) != 0 {
            return None;
        }
        let (mut addr, mut size) = (std::ptr::null_mut(), 0usize);
        let r = libc::pthread_attr_getstack(&attr, &mut addr, &mut size);
        libc::pthread_attr_destroy(&mut attr);
        (r == 0 && size != 0).then(|| (addr as usize, addr as usize + size))
    }
}

/// Walks the frames from the context `ctx`, which is consumed: each step goes to the caller by
/// the unwind information of the image holding the return address, or by the frame-pointer
/// chain for code in no image (a leaf of an image pops its return address). Frames `skip..`
/// are stored in `out` (room for `count`); returns how many, and their hash (the sum of the
/// addresses, as a 32-bit value). The walk ends at the first step that would leave the stack
/// `lo..hi`, not go up, or fail to unwind, so a damaged stack gives a short trace, not a fault.
///
/// # Safety
/// `ctx` is a writable CONTEXT of a live thread whose stack is `lo..hi`; `out` has room for
/// `count` addresses.
pub unsafe fn walk(
    ctx: *mut u8,
    lo: usize,
    hi: usize,
    skip: usize,
    count: usize,
    out: *mut usize,
) -> (usize, u32) {
    let get = |off: usize| ctx.add(off).cast::<usize>().read_unaligned();
    // Nothing to capture, or nowhere to put it: Windows reports an empty trace.
    if count == 0 || out.is_null() {
        return (0, 0);
    }
    let (mut n, mut hash, mut seen) = (0, 0u32, 0usize);
    while seen < skip.saturating_add(count) && seen < MAX_WALK {
        let pc = get(seh::CONTEXT_RIP_OFF);
        if pc == 0 {
            break;
        }
        if seen >= skip {
            *out.add(n) = pc;
            n += 1;
            hash = hash.wrapping_add(pc as u32);
        }
        seen += 1;
        let rsp = get(seh::CONTEXT_RSP_OFF);
        if rsp & 7 != 0 || rsp < lo || rsp.saturating_add(16) > hi {
            break;
        }
        // A return address may be one past the end of a function that does not return.
        let (base, entry) = seh::lookup_function_entry(if seen > 1 { pc - 1 } else { pc });
        if base != 0 || entry != 0 {
            if seh::virtual_unwind(
                0,
                base,
                pc,
                entry as *const seh::RuntimeFunction,
                ctx,
                std::ptr::null_mut(),
            )
            .is_err()
            {
                break;
            }
        } else {
            let rbp = get(seh::CONTEXT_RAX_OFF + 8 * 5);
            if rbp & 7 != 0 || rbp < rsp || rbp.saturating_add(16) > hi {
                break;
            }
            let (ret, next) = ((rbp + 8) as *const usize, rbp as *const usize);
            ctx.add(seh::CONTEXT_RIP_OFF)
                .cast::<usize>()
                .write_unaligned(ret.read_unaligned());
            ctx.add(seh::CONTEXT_RAX_OFF + 8 * 5)
                .cast::<usize>()
                .write_unaligned(next.read_unaligned());
            ctx.add(seh::CONTEXT_RSP_OFF)
                .cast::<usize>()
                .write_unaligned(rbp + 16);
        }
        if get(seh::CONTEXT_RSP_OFF) <= rsp {
            break;
        }
    }
    (n, hash)
}

/// The Rust side of `RtlCaptureStackBackTrace`.
unsafe extern "win64" fn walk_stack(
    ctx: *mut u8,
    skip: u32,
    count: u32,
    frames: *mut usize,
    hash: *mut u32,
) -> u16 {
    let Some((lo, hi)) = stack_bounds() else {
        if !hash.is_null() {
            *hash = 0;
        }
        return 0;
    };
    let (n, h) = walk(ctx, lo, hi, skip as usize, count as usize, frames);
    if !hash.is_null() {
        *hash = h;
    }
    n as u16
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

    /// A fake stack of `words` u64 whose frame-pointer chain holds the given return addresses
    /// (innermost first); returns it and the context to start from.
    fn fake_stack(rets: &[usize]) -> (Vec<u64>, Vec<u8>) {
        let mut st = vec![0u64; 64];
        let base = st.as_ptr() as usize;
        // Frame i at word 8*i: [saved rbp -> frame i+1, return address].
        for (i, r) in rets.iter().enumerate() {
            let next = if i + 1 < rets.len() {
                base + 8 * (8 * (i + 1))
            } else {
                0
            };
            st[8 * i] = next as u64;
            st[8 * i + 1] = *r as u64;
        }
        let mut ctx = vec![0u8; seh::CONTEXT_SIZE];
        let put = |c: &mut Vec<u8>, off: usize, v: usize| {
            c[off..off + 8].copy_from_slice(&v.to_le_bytes())
        };
        put(&mut ctx, seh::CONTEXT_RIP_OFF, 0x1111);
        put(&mut ctx, seh::CONTEXT_RSP_OFF, base);
        put(&mut ctx, seh::CONTEXT_RAX_OFF + 8 * 5, base);
        (st, ctx)
    }

    #[test]
    fn the_walk_follows_the_frame_chain_outside_any_image() {
        let (st, mut ctx) = fake_stack(&[0x2222, 0x3333, 0x4444]);
        let (lo, hi) = (st.as_ptr() as usize, st.as_ptr() as usize + 8 * st.len());
        let mut ctx2 = ctx.clone();
        let mut out = [0usize; 8];
        // The context's own Rip is frame 0, then the three chain returns, then the chain ends
        // (its last saved frame pointer is 0).
        let (n, hash) = unsafe { walk(ctx.as_mut_ptr(), lo, hi, 0, 8, out.as_mut_ptr()) };
        assert_eq!(&out[..n], &[0x1111, 0x2222, 0x3333, 0x4444]);
        assert_eq!(hash, 0x1111 + 0x2222 + 0x3333 + 0x4444);

        let (n, _) = unsafe { walk(ctx2.as_mut_ptr(), lo, hi, 2, 1, out.as_mut_ptr()) };
        assert_eq!((n, out[0]), (1, 0x3333));
    }

    #[test]
    fn the_walk_stops_on_a_damaged_stack_instead_of_faulting() {
        let (st, mut ctx) = fake_stack(&[0x2222, 0x3333]);
        let (lo, hi) = (st.as_ptr() as usize, st.as_ptr() as usize + 8 * st.len());
        let mut out = [0usize; 8];
        // A frame pointer out of the stack (and one that does not go up) ends the walk.
        let mut bad = st.clone();
        bad[0] = 0xdead_beef_0000;
        let (lo2, hi2) = (bad.as_ptr() as usize, bad.as_ptr() as usize + 8 * bad.len());
        let mut c2 = ctx.clone();
        c2[seh::CONTEXT_RSP_OFF..seh::CONTEXT_RSP_OFF + 8].copy_from_slice(&lo2.to_le_bytes());
        c2[seh::CONTEXT_RAX_OFF + 40..seh::CONTEXT_RAX_OFF + 48]
            .copy_from_slice(&lo2.to_le_bytes());
        let (n, _) = unsafe { walk(c2.as_mut_ptr(), lo2, hi2, 0, 8, out.as_mut_ptr()) };
        assert_eq!(n, 2);
        // A context whose stack pointer is outside the stack gives its first frame only.
        let (n, _) = unsafe { walk(ctx.as_mut_ptr(), hi, hi + 4096, 0, 8, out.as_mut_ptr()) };
        assert_eq!(n, 1);
        let (n, _) = unsafe { walk(ctx.as_mut_ptr(), lo, hi, 0, 0, out.as_mut_ptr()) };
        assert_eq!(n, 0);
    }

    #[test]
    fn the_export_captures_its_caller() {
        let mut frames = [0usize; 16];
        let mut hash = 0u32;
        let n =
            unsafe { nativ64_rtl_capture_stack_back_trace(0, 16, frames.as_mut_ptr(), &mut hash) }
                as usize;
        assert!((1..=16).contains(&n));
        // Frame 0 is the return address into this function, so inside this test's code.
        let me = the_export_captures_its_caller as *const () as usize;
        assert!(
            frames[0] > me && frames[0] - me < 0x4000,
            "{:x} vs {:x}",
            frames[0],
            me
        );
        assert_eq!(
            hash,
            frames[..n]
                .iter()
                .fold(0u32, |h, f| h.wrapping_add(*f as u32))
        );
        let mut skipped = [0usize; 16];
        let m = unsafe {
            nativ64_rtl_capture_stack_back_trace(1, 16, skipped.as_mut_ptr(), std::ptr::null_mut())
        } as usize;
        assert!(m <= n);
        assert!(crate::lookup("kernel32.dll", "RtlCaptureStackBackTrace").is_some());
    }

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
            let n = nativ64_rtl_capture_stack_back_trace(
                0,
                frames.len() as u32,
                frames.as_mut_ptr(),
                &mut hash,
            );
            assert!(n > 0, "at least the caller's frame");
            assert_ne!(frames[0], 0);
            assert_ne!(hash, 0);
            // skipping the first frame changes which address comes first
            let mut skipped = [0usize; 8];
            let m = nativ64_rtl_capture_stack_back_trace(
                1,
                skipped.len() as u32,
                skipped.as_mut_ptr(),
                std::ptr::null_mut(),
            );
            assert!(m > 0);
            assert_ne!(skipped[0], frames[0], "one frame was skipped");
            // nothing to capture / no buffer is a no-op
            assert_eq!(
                nativ64_rtl_capture_stack_back_trace(
                    0,
                    0,
                    frames.as_mut_ptr(),
                    std::ptr::null_mut()
                ),
                0
            );
            assert_eq!(
                nativ64_rtl_capture_stack_back_trace(
                    0,
                    4,
                    std::ptr::null_mut(),
                    std::ptr::null_mut()
                ),
                0
            );
        }
    }
}
