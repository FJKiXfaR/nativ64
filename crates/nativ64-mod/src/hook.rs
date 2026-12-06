//! Installing a jump over a function's first bytes, and taking it back out.
//!
//! A hook copies the instructions of a prologue into a trampoline that ends with a jump back
//! into the function, then rewrites the prologue with a jump to the detour. The detour reaches
//! the original code through the trampoline. Everything happens in memory this process owns:
//! the bytes on disk are never touched.

use crate::decode::{decode, DecodeError, Reloc};
use std::collections::HashMap;
use std::sync::Mutex;

/// The smallest jump this engine writes: `jmp rel32`.
const JUMP: usize = 5;

/// Why a hook could not be installed.
#[derive(Debug)]
pub enum HookError {
    /// The decoder refused an instruction in the prologue.
    Decode(DecodeError),
    /// An instruction in the prologue cannot be moved (it branches to a place whose distance
    /// would change the encoding, or it is longer than the space it would be moved into).
    Unmovable { at: usize },
    /// No executable page within two gigabytes of the target.
    Arena,
    /// The operating system refused a protection change.
    Protect(std::io::Error),
    /// Another hook already owns these bytes.
    Taken { target: usize },
    /// The function is shorter than the jump that would be written over it.
    TooShort,
}

impl std::fmt::Display for HookError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Decode(e) => write!(f, "the prologue does not decode: {e}"),
            Self::Unmovable { at } => {
                write!(f, "the instruction at {at:#x} cannot be moved into a trampoline")
            }
            Self::Arena => write!(f, "no executable page within two gigabytes of the target"),
            Self::Protect(e) => write!(f, "cannot change page protection: {e}"),
            Self::Taken { target } => write!(f, "{target:#x} already has a hook"),
            Self::TooShort => write!(f, "the function is shorter than a five-byte jump"),
        }
    }
}

impl std::error::Error for HookError {}

/// The bytes a hook took from a function and the trampoline that stands in for them.
pub struct Stolen {
    /// The original bytes replaced by the jump.
    pub original: Vec<u8>,
    /// The moved code, ending with a jump back to `target + original.len()`.
    pub trampoline: Vec<u8>,
}

/// Copies the prologue of the function at `target` into a trampoline placed at `tramp`.
///
/// `code` is the function's bytes; the copy stops once it covers a five-byte jump. Branches
/// inside the copied window are pointed at their copies, branches out of it have their
/// displacement recomputed, and `[rip + n]` operands move with the copy.
pub fn steal(target: usize, code: &[u8], tramp: usize) -> Result<Stolen, HookError> {
    // first pass: where each copied instruction starts
    let mut spans: Vec<(usize, usize, Reloc)> = Vec::new();
    let mut taken = 0usize;
    while taken < JUMP {
        let insn = decode(&code[taken..]).map_err(HookError::Decode)?;
        let len = insn.len as usize;
        if taken + len > code.len() {
            return Err(HookError::Decode(DecodeError::Truncated));
        }
        spans.push((taken, len, insn.reloc));
        taken += len;
        if taken > 64 {
            return Err(HookError::TooShort);
        }
    }
    let mut out = Vec::with_capacity(taken + JUMP);
    for &(at, len, reloc) in &spans {
        let from = target + at;
        let to = tramp + out.len();
        out.extend_from_slice(&code[at..at + len]);
        match reloc {
            Reloc::None => {}
            Reloc::Rel8 { at: field } => {
                let disp = code[at + field as usize] as i8 as i64;
                let dest = from as i64 + len as i64 + disp;
                let dest = relocated(dest, target, tramp, &spans)?;
                let new = dest - (to as i64 + len as i64);
                let Ok(v) = i8::try_from(new) else {
                    return Err(HookError::Unmovable { at: from });
                };
                let at_field = out.len() - len + field as usize;
                out[at_field] = v as u8;
            }
            Reloc::Rel32 { at: field } => {
                let disp = i32::from_le_bytes(
                    code[at + field as usize..at + field as usize + 4]
                        .try_into()
                        .expect("four bytes of a decoded instruction"),
                ) as i64;
                let dest = from as i64 + len as i64 + disp;
                let dest = relocated(dest, target, tramp, &spans)?;
                let new = dest - (to as i64 + len as i64);
                let Ok(v) = i32::try_from(new) else {
                    return Err(HookError::Unmovable { at: from });
                };
                let end = out.len() - len + field as usize;
                out[end..end + 4].copy_from_slice(&v.to_le_bytes());
            }
            Reloc::Rip32 { at: field } => {
                let disp = i32::from_le_bytes(
                    code[at + field as usize..at + field as usize + 4]
                        .try_into()
                        .expect("four bytes of a decoded instruction"),
                ) as i64;
                let dest = from as i64 + len as i64 + disp;
                let new = dest - (to as i64 + len as i64);
                let Ok(v) = i32::try_from(new) else {
                    return Err(HookError::Unmovable { at: from });
                };
                let end = out.len() - len + field as usize;
                out[end..end + 4].copy_from_slice(&v.to_le_bytes());
            }
        }
    }
    // jump back to just past what was taken
    let back = target as i64 + taken as i64;
    let here = tramp as i64 + out.len() as i64 + JUMP as i64;
    let Ok(disp) = i32::try_from(back - here) else {
        return Err(HookError::Arena);
    };
    out.push(0xe9);
    out.extend_from_slice(&disp.to_le_bytes());
    Ok(Stolen {
        original: code[..taken].to_vec(),
        trampoline: out,
    })
}

/// Where a branch target lands once the code moves: inside the copied window it names the copy,
/// outside it stays where it was.
fn relocated(
    dest: i64,
    target: usize,
    tramp: usize,
    spans: &[(usize, usize, Reloc)],
) -> Result<i64, HookError> {
    let target = target as i64;
    for &(at, len, _) in spans {
        let start = target + at as i64;
        if dest >= start && dest < start + len as i64 {
            return Ok(tramp as i64 + at as i64 + (dest - start));
        }
    }
    Ok(dest)
}

/// One installed hook.
pub struct Hook {
    target: usize,
    trampoline: usize,
    original: Vec<u8>,
}

impl Hook {
    /// The address of the code that does what the target did before the hook.
    pub fn original(&self) -> usize {
        self.trampoline
    }

    pub fn target(&self) -> usize {
        self.target
    }

    /// The bytes the hook replaced, which removal puts back.
    pub fn bytes(&self) -> &[u8] {
        &self.original
    }
}

/// The installed hooks, by target.
static HOOKS: Mutex<Option<HashMap<usize, Store>>> = Mutex::new(None);

/// What a target's page looked like before its protection was changed.
struct Store {
    hook: Hook,
    tramp_page: usize,
    tramp_len: usize,
}

/// Installs a jump from `target` to `detour`, returning the hook whose `original` the detour
/// calls to run the replaced code.
///
/// # Safety
///
/// `target` must be the address of an executable function this process owns, whose first bytes
/// are not being executed by another thread.
pub unsafe fn install(target: usize, detour: usize) -> Result<Hook, HookError> {
    let mut guard = HOOKS.lock().unwrap_or_else(|e| e.into_inner());
    let hooks = guard.get_or_insert_with(HashMap::new);
    if hooks.contains_key(&target) {
        return Err(HookError::Taken { target });
    }
    // the prologue, read before anything is written, never past the end of its page
    let room = 0x1000 - (target & 0xfff);
    let mut prologue = [0u8; 64];
    let read = room.min(prologue.len());
    std::ptr::copy_nonoverlapping(target as *const u8, prologue.as_mut_ptr(), read);
    let trampoline = arena(target, 0x1000).ok_or(HookError::Arena)?;
    if std::env::var_os("N64_HOOK_TRACE").is_some() {
        eprintln!("install: target {target:#x} trampoline {trampoline:#x} read {read}");
    }
    let stolen = steal(target, &prologue[..read], trampoline)?;
    std::ptr::copy_nonoverlapping(
        stolen.trampoline.as_ptr(),
        trampoline as *mut u8,
        stolen.trampoline.len(),
    );
    let disp = i32::try_from(detour as i64 - (target as i64 + JUMP as i64))
        .map_err(|_| HookError::Arena)?;
    if std::env::var_os("N64_HOOK_TRACE").is_some() {
        eprintln!("install: stolen {:02x?}", &stolen.original[..]);
        eprintln!("install: tramp  {:02x?}", &stolen.trampoline[..]);
    }
    let mut jump = [0u8; JUMP];
    jump[0] = 0xe9;
    jump[1..].copy_from_slice(&disp.to_le_bytes());
    protect(target & !0xfff, 0x1000, libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC)?;
    std::ptr::copy_nonoverlapping(jump.as_ptr(), target as *mut u8, JUMP);
    protect(target & !0xfff, 0x1000, libc::PROT_READ | libc::PROT_EXEC)?;
    let original = stolen.original;
    hooks.insert(
        target,
        Store {
            hook: Hook {
                target,
                trampoline,
                original: original.clone(),
            },
            tramp_page: trampoline,
            tramp_len: 0x1000,
        },
    );
    Ok(Hook {
        target,
        trampoline,
        original,
    })
}

/// The trampoline of the hook installed at `target`, or `None` when nothing is installed there.
pub fn trampoline_of(target: usize) -> Option<usize> {
    let guard = HOOKS.lock().unwrap_or_else(|e| e.into_inner());
    guard
        .as_ref()
        .and_then(|h| h.get(&target))
        .map(|s| s.hook.trampoline)
}

/// Writes the original bytes back and frees the trampoline.
pub unsafe fn remove(target: usize) -> Result<(), HookError> {
    let mut guard = HOOKS.lock().unwrap_or_else(|e| e.into_inner());
    let Some(store) = guard.as_mut().and_then(|h| h.remove(&target)) else {
        return Ok(());
    };
    let page = target & !0xfff;
    protect(page, 0x1000, libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC)?;
    std::ptr::copy_nonoverlapping(
        store.hook.original.as_ptr(),
        target as *mut u8,
        store.hook.original.len(),
    );
    protect(page, 0x1000, libc::PROT_READ | libc::PROT_EXEC)?;
    libc::munmap(
        store.tramp_page as *mut libc::c_void,
        store.tramp_len,
    );
    Ok(())
}

fn protect(at: usize, len: usize, prot: i32) -> Result<(), HookError> {
    let rc = unsafe {
        libc::mprotect(
            at as *mut libc::c_void,
            len,
            prot,
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(HookError::Protect(std::io::Error::last_os_error()))
    }
}

/// A page of executable memory within two gigabytes of `near`, so a `jmp rel32` reaches it.
fn arena(near: usize, len: usize) -> Option<usize> {
    const PROT: i32 = libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC;
    const FLAGS: i32 = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS;
    let len = len.max(0x1000);
    // walk outwards from the target in 64 KiB steps: the first free slot that a rel32 reaches
    let mut delta = 0x1_0000usize;
    while delta < 0x7f00_0000 {
        for probe in [near.checked_sub(delta), near.checked_add(delta)] {
            let Some(probe) = probe else { continue };
            let at = probe & !0xfff;
            let p = unsafe {
                libc::mmap(
                    at as *mut libc::c_void,
                    len,
                    PROT,
                    FLAGS | libc::MAP_FIXED_NOREPLACE,
                    -1,
                    0,
                )
            };
            if p != libc::MAP_FAILED {
                return Some(p as usize);
            }
        }
        delta += 0x1_0000;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static ORIGINAL: AtomicUsize = AtomicUsize::new(0);
    static SEEN: AtomicUsize = AtomicUsize::new(0);
    /// The tests patch the same function: one at a time.
    static LOCK: Mutex<()> = Mutex::new(());

    /// Twice the argument, in a function the test installs a hook over.
    #[inline(never)]
    extern "C" fn scratch(x: u64) -> u64 {
        std::hint::black_box(x).wrapping_mul(2)
    }

    /// Runs the replaced code through the trampoline, then adds one.
    extern "C" fn detour(x: u64) -> u64 {
        SEEN.store(x as usize, Ordering::SeqCst);
        let original: extern "C" fn(u64) -> u64 =
            unsafe { std::mem::transmute(ORIGINAL.load(Ordering::SeqCst)) };
        original(x) + 1
    }

    fn call(target: usize, x: u64) -> u64 {
        let f: extern "C" fn(u64) -> u64 = unsafe { std::mem::transmute(target) };
        f(x)
    }

    #[test]
    #[ignore = "patches live code; exercises/hookprobe runs it in a child process"]
    fn a_hook_runs_the_detour_and_the_original_through_the_trampoline() {
        let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let target = scratch as *const () as usize;
        assert_eq!(call(target, 21), 42);
        let hook = unsafe { install(target, detour as *const () as usize) }.expect("installs");
        ORIGINAL.store(hook.original(), Ordering::SeqCst);
        assert_eq!(call(target, 21), 43);
        assert_eq!(SEEN.load(Ordering::SeqCst), 21);
        unsafe { remove(target) }.expect("removes");
        assert_eq!(call(target, 21), 42);
        // the bytes are back
        let mut now = [0u8; 5];
        unsafe { std::ptr::copy_nonoverlapping(target as *const u8, now.as_mut_ptr(), 5) };
        assert_eq!(&now[..], &hook.original[..5]);
    }

    #[test]
    #[ignore = "patches live code; exercises/hookprobe runs it in a child process"]
    fn a_second_hook_on_the_same_target_is_refused() {
        let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let target = scratch as *const () as usize;
        let hook = unsafe { install(target, detour as *const () as usize) }.expect("installs");
        assert!(matches!(
            unsafe { install(target, detour as *const () as usize) },
            Err(HookError::Taken { .. })
        ));
        unsafe { remove(target) }.expect("removes");
        drop(hook);
    }

    #[test]
    fn the_trampoline_keeps_a_relative_call_working() {
        // call rel32 to the next instruction: the copy must still reach the same place
        let mut code = vec![0u8; 16];
        code[0] = 0x55; // push rbp
        code[1] = 0xe8; // call rel32
        code[2..6].copy_from_slice(&0i32.to_le_bytes());
        code[6] = 0x5d; // pop rbp
        code[7] = 0xc3; // ret
        let target = 0x1000_0000usize;
        let tramp = 0x1001_0000usize;
        let stolen = steal(target, &code, tramp).expect("steals");
        assert_eq!(&stolen.original[..], &code[..6]);
        assert_eq!(stolen.trampoline[0], 0x55);
        assert_eq!(stolen.trampoline[1], 0xe8);
        let disp = i32::from_le_bytes(stolen.trampoline[2..6].try_into().unwrap());
        let lands = (tramp as i64 + 6) + disp as i64;
        assert_eq!(lands, (target + 6) as i64);
        // and a jump back to just past the replaced bytes
        assert_eq!(stolen.trampoline[6], 0xe9);
        let back = i32::from_le_bytes(stolen.trampoline[7..11].try_into().unwrap());
        assert_eq!((tramp as i64 + 11) + back as i64, (target + 6) as i64);
    }

    #[test]
    fn a_branch_inside_the_stolen_bytes_is_pointed_at_its_copy() {
        // jmp +2, four nops, ret: the branch target lies inside what was taken
        let code = [0xebu8, 0x02, 0x90, 0x90, 0x90, 0x90, 0xc3];
        let target = 0x2000_0000usize;
        let tramp = 0x2001_0000usize;
        let stolen = steal(target, &code, tramp).expect("steals");
        let disp = stolen.trampoline[1] as i8;
        let lands = (tramp as i64 + 2) + disp as i64;
        assert_eq!(lands, (tramp + 4) as i64);
    }

    #[test]
    fn an_instruction_the_decoder_refuses_stops_the_hook() {
        // 0x06 is not an instruction in 64-bit mode
        assert!(matches!(
            steal(0x1000, &[0x06, 0x90, 0x90, 0x90, 0x90, 0x90, 0xc3], 0x8000),
            Err(HookError::Decode(_))
        ));
    }
}
