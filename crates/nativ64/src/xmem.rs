//! `xmem.dll`: the console memory API.
//!
//! The title's BVH builder asks `XMemVirtualQuery` for a page's console memory
//! attributes. The host has no console memory classes, so every committed page reports
//! graphics memory (the builder is the only caller, and it wants graphics memory for the
//! BVH); the rest of the answer is `VirtualQuery`'s.

use crate::registry::{Export, Status};

/// `sizeof(MEMORY_BASIC_INFORMATION)` on x64.
const MBI: usize = 48;
/// `sizeof(BasicInformation)`: the host structure plus the console fields.
const BASIC_INFORMATION: usize = 64;
const MEM_COMMIT: u32 = 0x1000;
/// The console's graphics-memory flag (the value the reference layer reports).
const GRAPHICS: u64 = 3;

/// `BOOL XMemVirtualQuery(HANDLE process, const void *address, BasicInformation *out)`.
#[allow(non_snake_case)]
unsafe extern "win64" fn XMemVirtualQuery(_process: usize, address: usize, out: *mut u8) -> i32 {
    if out.is_null() {
        return 0;
    }
    // SAFETY: the title gives room for the whole 64-byte BasicInformation.
    let n = unsafe { crate::api_ms_win_core_memory::virtual_query(address, out, MBI) };
    if n == 0 {
        return 0;
    }
    // SAFETY: `virtual_query` wrote the 48-byte MEMORY_BASIC_INFORMATION; the console
    // fields follow it in the title's larger structure.
    unsafe {
        std::ptr::write_bytes(out.add(MBI), 0, BASIC_INFORMATION - MBI);
        let state = (out.add(32) as *const u32).read_unaligned();
        if state == MEM_COMMIT {
            (out.add(MBI) as *mut u64).write_unaligned(GRAPHICS);
        }
    }
    1
}

pub static EXPORTS: &[Export] = &[Export {
    module: "xmem",
    name: "XMemVirtualQuery",
    addr: XMemVirtualQuery as *const (),
    status: Status::Native,
}];
