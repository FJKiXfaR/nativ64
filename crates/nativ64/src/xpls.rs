//! `XPersistentLocalStorage` (`XPLS`): where the title keeps its saves and settings, and how
//! much room it may use there.
//!
//! The console mounts it as a drive; a host run gives the title a writable folder under
//! `$XDG_DATA_HOME/nativ64/pls` (default `~/.local/share`). The path is handed out as a host
//! path: the file APIs keep a path that starts with `/` as written (`paths`), so appending
//! Windows separators to it still lands in that folder.
//!
//! Slot order and interface ids are ABI facts of the GDK client's table (the same one another
//! loader's tables were read from, `refs/xcl/crates/xcl/src/hle/xgameruntime/gdk_table.rs`):
//! slot 3 `GetPathSize`, 4 `GetPath`, 5 `GetSpaceInfo`, 6 `PromptUserForSpaceAsync`, 7
//! `PromptUserForSpaceResult`. The quota comes from the title's `MicrosoftGame.Config`
//! (`<PersistentLocalStorage><SizeMB>`, [`crate::appconfig`]), as does the console runtime.

use std::ffi::{c_void, CString};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use crate::com::{Guid, E_INVALIDARG};
use crate::xasync::{self, AsyncBlock, E_NOT_SUFFICIENT_BUFFER};
use crate::xgameruntime::{new_object, slot_trap, table, Table, S_OK};

/// The api id the title asks the runtime for (also an interface id).
pub const PROVIDER: Guid = Guid::new(
    0xf4fa_f4d4,
    0x2d04,
    0x4fce,
    [0xb3, 0xe0, 0x47, 0x4a, 0x71, 0x3a, 0x3e, 0x84],
);
/// The interface id the shipped client asks with.
pub const IID: Guid = Guid::new(
    0x41a4_e10c,
    0x5a7e,
    0x41d9,
    [0x8c, 0x37, 0x37, 0xbd, 0xe6, 0x2a, 0x07, 0xd6],
);
/// The v1 interface id some client builds ask with.
const IID_V1: Guid = Guid::new(
    0xd294_11df,
    0x0794,
    0x4553,
    [0x8b, 0x27, 0x95, 0xfc, 0x02, 0xd0, 0xf7, 0x5d],
);
static IIDS: [Guid; 3] = [PROVIDER, IID, IID_V1];

/// The folder the title may use: `$XDG_DATA_HOME/nativ64/pls` (default `~/.local/share`).
fn folder() -> PathBuf {
    let base = std::env::var_os("XDG_DATA_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|s| !s.is_empty())
                .map(|h| PathBuf::from(h).join(".local/share"))
        })
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    base.join("nativ64/pls")
}

/// The path handed to the title, created if needed.
fn path_text() -> String {
    let d = folder();
    let _ = std::fs::create_dir_all(&d);
    d.to_string_lossy().into_owned()
}

/// `XPersistentLocalStorageGetPathSize(size_t* size)`.
///
/// # Safety
/// `size` is NULL or writable for one `usize`.
unsafe extern "win64" fn get_path_size(_: *mut c_void, size: *mut usize) -> i32 {
    if size.is_null() {
        return E_INVALIDARG;
    }
    *size = path_text().len() + 1;
    S_OK
}

/// `XPersistentLocalStorageGetPath(size_t size, char* path, size_t* used)`.
///
/// # Safety
/// `path` is NULL or writable for `size` bytes; `used` is NULL or writable for one `usize`.
unsafe extern "win64" fn get_path(
    _: *mut c_void,
    size: usize,
    path: *mut u8,
    used: *mut usize,
) -> i32 {
    let text = path_text();
    let need = text.len() + 1;
    if !used.is_null() {
        *used = need;
    }
    if path.is_null() || size < need {
        return E_NOT_SUFFICIENT_BUFFER;
    }
    std::ptr::copy_nonoverlapping(text.as_ptr(), path, text.len());
    path.add(text.len()).write(0);
    S_OK
}

/// `XPersistentLocalStorageSpaceInfo` (`XPersistentLocalStorage.h`): four 64-bit byte counts.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SpaceInfo {
    pub available_free_bytes: u64,
    pub total_free_bytes: u64,
    pub used_bytes: u64,
    pub total_bytes: u64,
}

/// Bytes the title occupies under `root`: the sizes of regular files, recursively. Links and
/// other reparse points are never followed and never counted.
fn used_bytes(root: &Path) -> u64 {
    let mut used = 0u64;
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_symlink() {
                continue;
            } else if kind.is_dir() {
                pending.push(entry.path());
            } else if kind.is_file() {
                used = used.saturating_add(entry.metadata().map(|m| m.len()).unwrap_or(0));
            }
        }
    }
    used
}

/// The host's free bytes on the filesystem holding `dir`: `(available to a user, free)`.
fn host_free(dir: &Path) -> Option<(u64, u64)> {
    let c = CString::new(dir.as_os_str().as_bytes()).ok()?;
    // SAFETY: an initialized statvfs and a NUL-terminated path.
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: as above.
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    let block = st.f_frsize as u64;
    Some((st.f_bavail as u64 * block, st.f_bfree as u64 * block))
}

/// `XPersistentLocalStorageGetSpaceInfo(XPersistentLocalStorageSpaceInfo* info)`: the
/// title's quota bounds the free figures.
///
/// # Safety
/// `info` is NULL or writable for one [`SpaceInfo`].
unsafe extern "win64" fn get_space_info(_: *mut c_void, info: *mut SpaceInfo) -> i32 {
    if info.is_null() {
        return E_INVALIDARG;
    }
    let quota = crate::appconfig::config().pls_quota;
    let used = used_bytes(&folder());
    let remaining = quota.saturating_sub(used);
    let (available, free) = host_free(&folder()).unwrap_or((quota, quota));
    *info = SpaceInfo {
        available_free_bytes: available.min(remaining),
        total_free_bytes: free.min(remaining),
        used_bytes: used,
        total_bytes: quota,
    };
    S_OK
}

/// Identity of the `PromptUserForSpace` result.
static PROMPT_ID: u8 = 0;

/// `XPersistentLocalStoragePromptUserForSpaceAsync(uint64_t bytes, XAsyncBlock* block)`:
/// there is no system UI to show, so the request is granted at once.
///
/// # Safety
/// `block` is NULL or a valid async block.
unsafe extern "win64" fn prompt_async(_: *mut c_void, bytes: u64, block: *mut AsyncBlock) -> i32 {
    if block.is_null() {
        return E_INVALIDARG;
    }
    eprintln!("nativ64: XPersistentLocalStoragePromptUserForSpaceAsync({bytes} bytes): granted");
    xasync::finished(block, (&raw const PROMPT_ID).cast(), S_OK, Vec::new())
}

/// `XPersistentLocalStoragePromptUserForSpaceResult(XAsyncBlock* block)`.
///
/// # Safety
/// `block` is NULL or a completed async block.
unsafe extern "win64" fn prompt_result(_: *mut c_void, block: *mut AsyncBlock) -> i32 {
    xasync::XAsyncGetResult(
        block,
        (&raw const PROMPT_ID).cast(),
        0,
        std::ptr::null_mut(),
        std::ptr::null_mut(),
    )
}

/// A method nobody implemented: logged once with its slot, answered `E_NOTIMPL`.
extern "win64" fn unknown<const SLOT: usize>() -> i32 {
    slot_trap::<{ crate::xgameruntime::AREA_PLS }, SLOT>()
}

const SLOTS: usize = 32;
static VTBL: Table<SLOTS> = table!(SLOTS;
    get_path_size,   // 3
    get_path,        // 4
    get_space_info,  // 5
    prompt_async,    // 6
    prompt_result,   // 7
    unknown::<8>, unknown::<9>, unknown::<10>, unknown::<11>, unknown::<12>,
    unknown::<13>, unknown::<14>, unknown::<15>, unknown::<16>, unknown::<17>,
    unknown::<18>, unknown::<19>, unknown::<20>, unknown::<21>, unknown::<22>,
    unknown::<23>, unknown::<24>, unknown::<25>, unknown::<26>, unknown::<27>,
    unknown::<28>, unknown::<29>, unknown::<30>, unknown::<31>,
);

/// The provider's object for `QueryApiImpl`, or None for another api.
pub fn query(api: &Guid, iid: &Guid) -> Option<*mut c_void> {
    (*api == PROVIDER && IIDS.contains(iid)).then(|| new_object(&VTBL, &IIDS))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_path_is_a_folder_below_the_data_home() {
        let text = path_text();
        assert!(text.ends_with("/nativ64/pls"), "{text}");
        assert!(Path::new(&text).is_dir(), "{text}");
        // a host path (the file APIs keep it as written), so appending a Windows separator
        // still names a file in the folder
        assert!(text.starts_with('/'), "{text}");
        assert!(Path::new(&text).is_absolute());
    }

    #[test]
    fn the_space_info_is_bounded_by_the_quota() {
        let quota = crate::appconfig::config().pls_quota;
        let mut info = SpaceInfo::default();
        // SAFETY: writable for one SpaceInfo.
        let hr = unsafe { get_space_info(std::ptr::null_mut(), &mut info) };
        assert_eq!(hr, S_OK);
        assert_eq!(info.total_bytes, quota);
        assert!(info.available_free_bytes <= info.total_bytes);
        assert!(info.total_free_bytes <= info.total_bytes);
        assert_eq!(info.used_bytes, used_bytes(&folder()));
    }

    #[test]
    fn the_path_size_and_path_agree() {
        let mut size = 0usize;
        // SAFETY: writable for one usize.
        assert_eq!(
            unsafe { get_path_size(std::ptr::null_mut(), &mut size) },
            S_OK
        );
        let mut buffer = vec![0u8; size];
        let mut used = 0usize;
        // SAFETY: `buffer` holds `size` bytes.
        assert_eq!(
            unsafe { get_path(std::ptr::null_mut(), size, buffer.as_mut_ptr(), &mut used) },
            S_OK
        );
        assert_eq!(used, size);
        let text = String::from_utf8(buffer[..size - 1].to_vec()).unwrap();
        assert!(text.ends_with("/nativ64/pls"));
    }

    #[test]
    fn the_provider_answers_its_api_and_interface() {
        assert!(query(&PROVIDER, &IID).is_some());
        assert!(query(&PROVIDER, &IID_V1).is_some());
        assert!(query(&PROVIDER, &PROVIDER).is_some());
        assert!(query(&crate::com::Guid::new(0, 0, 0, [0; 8]), &IID).is_none());
    }
}
