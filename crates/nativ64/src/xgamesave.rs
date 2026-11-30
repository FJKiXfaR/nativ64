//! `XGameSave`: the title's save containers, each a folder of named blobs on the host.
//!
//! The api/interface pair is 704c3f58-e629-4cc2-b197-30511b996fe2 /
//! 1bfff3af-f14a-40a3-8e35-9ada906593f9 (the console GDK table; both the title and the shipped
//! client library ask for it, and our runs logged the refusal right before the terms screen
//! refused to accept — the title writes its profile/save and re-reads it). The slot order below
//! is that table's: 3 provider init, 7 quota, 10/16/17 containers, 20/21/22 blob reads,
//! 23-29 updates and their submissions, 30-32 the save-files folder helpers.
//!
//! A provider is a directory `write_dir()/gamesave/<configuration id>/`; a container is a
//! subdirectory and each blob one file in it, with names percent-encoded so any GDK name is a
//! legal host file name. Updates collect writes and deletes and apply them when submitted, the
//! way a console save is committed at once. The quota is the GDK's default 256 MiB. The async
//! calls complete through `xasync` (a block already over: the result is ready when the call
//! returns, as the GDK documents for a local save).

use crate::com::{Guid, E_INVALIDARG};
use crate::xasync::{self, AsyncBlock};
use crate::xgameruntime::{new_object, table, Table, E_NOTIMPL, S_OK};
use std::ffi::c_void;
use std::path::{Path, PathBuf};

/// The save API and its interface.
pub const PROVIDER: Guid = Guid::new(
    0x704c_3f58,
    0xe629,
    0x4cc2,
    [0xb1, 0x97, 0x30, 0x51, 0x1b, 0x99, 0x6f, 0xe2],
);
pub const IID: Guid = Guid::new(
    0x1bff_f3af,
    0xf14a,
    0x40a3,
    [0x8e, 0x35, 0x9a, 0xda, 0x90, 0x65, 0x93, 0xf9],
);
static IIDS: [Guid; 1] = [IID];

/// The GDK's default save quota.
pub const QUOTA: i64 = 256 << 20;

// Error codes of the save API (`XGameSave.h`).
pub const E_GS_INVALID_CONTAINER_NAME: i32 = 0x8083_0001u32 as i32;
pub const E_GS_PROVIDED_BUFFER_TOO_SMALL: i32 = 0x8083_0007u32 as i32;
pub const E_GS_BLOB_NOT_FOUND: i32 = 0x8083_0008u32 as i32;
pub const E_GS_CONTAINER_NOT_FOUND: i32 = 0x8083_0010u32 as i32;

/// `XGameSaveContainerInfo` (`XGameSave.h`): the names point into the callback's own storage.
#[repr(C)]
pub struct ContainerInfo {
    pub name: *const u8,
    pub display_name: *const u8,
    pub blob_count: u32,
    pub total_size: u64,
    pub last_modified_time: i64,
    pub needs_sync: bool,
}

/// `XGameSaveBlobInfo`: a blob's name and size.
#[repr(C)]
pub struct BlobInfo {
    pub name: *const u8,
    pub size: u32,
}

/// `XGameSaveBlob`: a blob's info and a pointer to the bytes handed out by a read.
#[repr(C)]
pub struct Blob {
    pub info: BlobInfo,
    pub data: *mut u8,
}

const _: () = assert!(std::mem::size_of::<ContainerInfo>() == 48);
const _: () = assert!(std::mem::size_of::<BlobInfo>() == 16);
const _: () = assert!(std::mem::size_of::<Blob>() == 24);

pub type ContainerCallback = unsafe extern "win64" fn(*const ContainerInfo, *mut c_void) -> bool;
pub type BlobCallback = unsafe extern "win64" fn(*const BlobInfo, *mut c_void) -> bool;

/// A provider: the configuration's save directory.
pub struct SaveProvider {
    root: PathBuf,
}

/// A container: one save slot, a directory of blob files.
pub struct SaveContainer {
    dir: PathBuf,
}

/// An update: the writes and deletes submitted together.
pub struct SaveUpdate {
    dir: PathBuf,
    /// blob name → new contents, or None for a delete.
    ops: Vec<(String, Option<Vec<u8>>)>,
}

/// File-system form of a container or blob name: everything outside `[A-Za-z0-9._-]` becomes
/// `%XX`, so any GDK name is a legal host file name and maps back exactly.
fn encode(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for b in name.bytes() {
        if b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-' {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    if out.is_empty() {
        out.push('%');
    }
    out
}

fn decode(file: &str) -> String {
    let bytes = file.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(v) = u8::from_str_radix(&file[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The save root of the current title.
fn root_dir() -> PathBuf {
    crate::paths::write_dir().join("gamesave")
}

fn config_dir(config: Option<String>) -> PathBuf {
    let id = match config {
        Some(c) if !c.is_empty() => encode(&c),
        _ => "default".to_string(),
    };
    let dir = root_dir().join(id);
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// The blobs of `dir` as (name, path, size), sorted by name.
fn blobs_of(dir: &Path) -> Vec<(String, PathBuf, u64)> {
    let mut v: Vec<(String, PathBuf, u64)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .map(|e| {
            let name = decode(&e.file_name().to_string_lossy());
            let size = e.metadata().map(|m| m.len()).unwrap_or(0);
            (name, e.path(), size)
        })
        .collect();
    v.sort();
    v
}

/// The containers of `root` as (name, directory), sorted by name.
fn containers_of(root: &Path) -> Vec<(String, PathBuf)> {
    let mut v: Vec<(String, PathBuf)> = std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| (decode(&e.file_name().to_string_lossy()), e.path()))
        .collect();
    v.sort();
    v
}

fn container_name(name: *const u8) -> Option<String> {
    if name.is_null() {
        return None;
    }
    // SAFETY: a NUL-terminated string by the API's contract.
    let text = unsafe { std::ffi::CStr::from_ptr(name.cast()) }
        .to_string_lossy()
        .into_owned();
    (text.len() <= 256 && !text.is_empty()).then_some(text)
}

/// A new provider object for `config` (the configuration id).
///
/// # Safety
/// `out` is NULL or valid for one pointer.
unsafe extern "win64" fn initialize(
    _this: *mut c_void,
    _user: *mut c_void,
    config: *const u8,
    _sync_on_demand: bool,
    out: *mut *mut SaveProvider,
) -> i32 {
    if out.is_null() {
        return E_INVALIDARG;
    }
    let text = if config.is_null() {
        None
    } else {
        // SAFETY: a NUL-terminated string by the API's contract.
        Some(
            unsafe { std::ffi::CStr::from_ptr(config.cast()) }
                .to_string_lossy()
                .into_owned(),
        )
    };
    let provider = Box::into_raw(Box::new(SaveProvider {
        root: config_dir(text),
    }));
    // SAFETY: as above.
    unsafe { *out = provider };
    S_OK
}

static INIT_ID: u8 = 0;

/// `XGameSaveInitializeProviderAsync`: the provider is ready at once.
///
/// # Safety
/// `block` is a valid async block.
unsafe extern "win64" fn initialize_async(
    this: *mut c_void,
    user: *mut c_void,
    config: *const u8,
    sync: bool,
    block: *mut AsyncBlock,
) -> i32 {
    let mut provider: *mut SaveProvider = std::ptr::null_mut();
    // SAFETY: our own slot.
    let hr = unsafe { initialize(this, user, config, sync, &mut provider) };
    if hr < 0 {
        return hr;
    }
    let bytes = (provider as usize).to_le_bytes().to_vec();
    // SAFETY: a valid block by the contract.
    xasync::finished(block, (&raw const INIT_ID).cast(), S_OK, bytes)
}

/// `XGameSaveInitializeProviderResult`: the provider the async call made.
///
/// # Safety
/// `out` is NULL or valid for one pointer.
unsafe extern "win64" fn initialize_result(
    block: *mut AsyncBlock,
    out: *mut *mut SaveProvider,
) -> i32 {
    if out.is_null() {
        return E_INVALIDARG;
    }
    let mut bytes = [0u8; std::mem::size_of::<usize>()];
    // SAFETY: the sizes match the eight bytes the async call stored.
    let hr = xasync::XAsyncGetResult(
        block,
        (&raw const INIT_ID).cast(),
        bytes.len(),
        bytes.as_mut_ptr().cast(),
        std::ptr::null_mut(),
    );
    if hr < 0 {
        return hr;
    }
    let provider = usize::from_le_bytes(bytes) as *mut SaveProvider;
    // SAFETY: as above.
    unsafe { *out = provider };
    S_OK
}

/// `XGameSaveCloseProvider`: the title is done with the save system.
///
/// # Safety
/// `provider` is a provider we returned, or NULL.
unsafe extern "win64" fn close_provider(_this: *mut c_void, provider: *mut SaveProvider) {
    if !provider.is_null() {
        // SAFETY: as above.
        drop(unsafe { Box::from_raw(provider) });
    }
}

fn provider_root(provider: *mut SaveProvider) -> Option<PathBuf> {
    // SAFETY: the title passes back a provider we returned.
    unsafe { provider.as_ref() }.map(|p| p.root.clone())
}

fn container_dir(container: *mut SaveContainer) -> Option<PathBuf> {
    // SAFETY: the title passes back a container we returned.
    unsafe { container.as_ref() }.map(|c| c.dir.clone())
}

/// `XGameSaveGetRemainingQuota(provider, out)`: the fixed quota, since saves live on the host's
/// file system and are never synced.
///
/// # Safety
/// `out` is NULL or valid for one i64.
unsafe extern "win64" fn remaining_quota(
    _this: *mut c_void,
    _provider: *mut SaveProvider,
    out: *mut i64,
) -> i32 {
    if out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: as above.
    unsafe { *out = QUOTA };
    S_OK
}

static QUOTA_ID: u8 = 0;

/// `XGameSaveGetRemainingQuotaAsync`.
///
/// # Safety
/// `block` is a valid async block.
unsafe extern "win64" fn remaining_quota_async(
    this: *mut c_void,
    provider: *mut SaveProvider,
    block: *mut AsyncBlock,
) -> i32 {
    let mut quota = 0i64;
    // SAFETY: our own slot.
    let hr = unsafe { remaining_quota(this, provider, &mut quota) };
    if hr < 0 {
        return hr;
    }
    xasync::finished(
        block,
        (&raw const QUOTA_ID).cast(),
        S_OK,
        quota.to_le_bytes().to_vec(),
    )
}

/// `XGameSaveGetRemainingQuotaResult`.
///
/// # Safety
/// `out` is NULL or valid for one i64.
unsafe extern "win64" fn remaining_quota_result(block: *mut AsyncBlock, out: *mut i64) -> i32 {
    if out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: the sizes match what the async call stored.
    xasync::XAsyncGetResult(
        block,
        (&raw const QUOTA_ID).cast(),
        std::mem::size_of::<i64>(),
        out.cast(),
        std::ptr::null_mut(),
    )
}

/// `XGameSaveDeleteContainer(provider, name)`.
///
/// # Safety
/// `name` is NULL or a NUL-terminated string.
unsafe extern "win64" fn delete_container(
    _this: *mut c_void,
    provider: *mut SaveProvider,
    name: *const u8,
) -> i32 {
    let Some(root) = provider_root(provider) else {
        return E_INVALIDARG;
    };
    let Some(name) = container_name(name) else {
        return E_GS_INVALID_CONTAINER_NAME;
    };
    let dir = root.join(encode(&name));
    if !dir.is_dir() {
        return E_GS_CONTAINER_NOT_FOUND;
    }
    match std::fs::remove_dir_all(&dir) {
        Ok(()) => S_OK,
        Err(_) => crate::com::E_FAIL,
    }
}

static DELETE_ID: u8 = 0;

/// `XGameSaveDeleteContainerAsync`.
///
/// # Safety
/// `block` is a valid async block.
unsafe extern "win64" fn delete_container_async(
    this: *mut c_void,
    provider: *mut SaveProvider,
    name: *const u8,
    block: *mut AsyncBlock,
) -> i32 {
    // SAFETY: our own slot.
    let hr = unsafe { delete_container(this, provider, name) };
    xasync::finished(block, (&raw const DELETE_ID).cast(), hr, Vec::new())
}

/// `XGameSaveDeleteContainerResult`: answers the async call's status.
///
/// # Safety
/// `block` is a valid async block.
unsafe extern "win64" fn delete_container_result(block: *mut AsyncBlock) -> i32 {
    let mut size = 0usize;
    // SAFETY: a valid block by the contract.
    xasync::XAsyncGetResultSize(block, &mut size)
}

/// `XGameSaveCreateContainer(provider, name, out)`: creates the container's directory.
///
/// # Safety
/// `out` is NULL or valid for one pointer.
unsafe extern "win64" fn create_container(
    _this: *mut c_void,
    provider: *mut SaveProvider,
    name: *const u8,
    out: *mut *mut SaveContainer,
) -> i32 {
    if out.is_null() {
        return E_INVALIDARG;
    }
    let Some(root) = provider_root(provider) else {
        return E_INVALIDARG;
    };
    let Some(name) = container_name(name) else {
        return E_GS_INVALID_CONTAINER_NAME;
    };
    let dir = root.join(encode(&name));
    if let Err(_e) = std::fs::create_dir_all(&dir) {
        return crate::com::E_FAIL;
    }
    // SAFETY: as above.
    unsafe { *out = Box::into_raw(Box::new(SaveContainer { dir })) };
    S_OK
}

/// `XGameSaveCloseContainer`.
///
/// # Safety
/// `container` is a container we returned, or NULL.
unsafe extern "win64" fn close_container(_this: *mut c_void, container: *mut SaveContainer) {
    if !container.is_null() {
        // SAFETY: as above.
        drop(unsafe { Box::from_raw(container) });
    }
}

/// The container info of `dir`, with `name`/`display` C strings the caller owns for the callback.
fn container_info_of(
    name: &str,
    dir: &Path,
) -> (ContainerInfo, std::ffi::CString, std::ffi::CString) {
    let blobs = blobs_of(dir);
    let total = blobs.iter().map(|b| b.2).sum::<u64>();
    let modified = std::fs::metadata(dir)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let name_c = std::ffi::CString::new(name.as_bytes()).unwrap_or_default();
    let display_c = std::ffi::CString::new(name.as_bytes()).unwrap_or_default();
    (
        ContainerInfo {
            name: name_c.as_ptr().cast(),
            display_name: display_c.as_ptr().cast(),
            blob_count: blobs.len() as u32,
            total_size: total,
            last_modified_time: modified,
            needs_sync: false,
        },
        name_c,
        display_c,
    )
}

/// `XGameSaveGetContainerInfo(provider, name, context, callback)`: calls back once with the
/// container's info, or reports the container as not found.
///
/// # Safety
/// `callback` is NULL or a valid function pointer called with `context`.
unsafe extern "win64" fn get_container_info(
    _this: *mut c_void,
    provider: *mut SaveProvider,
    name: *const u8,
    context: *mut c_void,
    callback: Option<ContainerCallback>,
) -> i32 {
    let Some(root) = provider_root(provider) else {
        return E_INVALIDARG;
    };
    let Some(name) = container_name(name) else {
        return E_GS_INVALID_CONTAINER_NAME;
    };
    let dir = root.join(encode(&name));
    if !dir.is_dir() {
        return E_GS_CONTAINER_NOT_FOUND;
    }
    let (info, _name_c, _display_c) = container_info_of(&name, &dir);
    if let Some(callback) = callback {
        // SAFETY: called with the storage alive for the call.
        unsafe { callback(&info, context) };
    }
    S_OK
}

fn enumerate_containers(
    root: &Path,
    prefix: Option<&str>,
    context: *mut c_void,
    callback: Option<ContainerCallback>,
) -> i32 {
    let Some(callback) = callback else {
        return S_OK;
    };
    for (name, dir) in containers_of(root) {
        if let Some(prefix) = prefix {
            if !name
                .to_ascii_lowercase()
                .starts_with(&prefix.to_ascii_lowercase())
            {
                continue;
            }
        }
        let (info, _name_c, _display_c) = container_info_of(&name, &dir);
        // SAFETY: called with the strings alive for the call.
        if !unsafe { callback(&info, context) } {
            break;
        }
    }
    S_OK
}

/// `XGameSaveEnumerateContainerInfo`.
///
/// # Safety
/// `callback` is NULL or a valid function pointer.
unsafe extern "win64" fn enumerate_container_info(
    _this: *mut c_void,
    provider: *mut SaveProvider,
    context: *mut c_void,
    callback: Option<ContainerCallback>,
) -> i32 {
    match provider_root(provider) {
        Some(root) => enumerate_containers(&root, None, context, callback),
        None => E_INVALIDARG,
    }
}

/// `XGameSaveEnumerateContainerInfoByName`: the containers whose name starts with `prefix`
/// (case-insensitively, as the GDK documents).
///
/// # Safety
/// `callback` is NULL or a valid function pointer; `prefix` is NULL or a C string.
unsafe extern "win64" fn enumerate_container_info_by_name(
    _this: *mut c_void,
    provider: *mut SaveProvider,
    prefix: *const u8,
    context: *mut c_void,
    callback: Option<ContainerCallback>,
) -> i32 {
    let Some(root) = provider_root(provider) else {
        return E_INVALIDARG;
    };
    let prefix = if prefix.is_null() {
        None
    } else {
        // SAFETY: a NUL-terminated string by the contract.
        Some(
            unsafe { std::ffi::CStr::from_ptr(prefix.cast()) }
                .to_string_lossy()
                .into_owned(),
        )
    };
    enumerate_containers(&root, prefix.as_deref(), context, callback)
}

fn read_layout(dir: &Path, names: &[String]) -> Result<(Vec<u8>, u32), i32> {
    let all = blobs_of(dir);
    let mut picked: Vec<(String, Vec<u8>)> = Vec::new();
    for name in names {
        let Some((_, path, _)) = all.iter().find(|(n, ..)| n == name) else {
            return Err(E_GS_BLOB_NOT_FOUND);
        };
        let data = std::fs::read(path).map_err(|_| E_GS_BLOB_NOT_FOUND)?;
        picked.push((name.clone(), data));
    }
    // layout: [Blob; n] then the name strings, then the blob bytes (8-aligned); the pointer
    // fields hold offsets from the buffer start until `fix_up` turns them into pointers
    let n = picked.len();
    let blobs_at = n * std::mem::size_of::<Blob>();
    let mut names_bytes: Vec<u8> = Vec::new();
    let mut name_offsets = Vec::with_capacity(n);
    for (name, _) in &picked {
        name_offsets.push(blobs_at + names_bytes.len());
        names_bytes.extend_from_slice(name.as_bytes());
        names_bytes.push(0);
    }
    let data_at = (blobs_at + names_bytes.len()).next_multiple_of(8);
    let mut data_bytes: Vec<u8> = Vec::new();
    let mut data_offsets = Vec::with_capacity(n);
    for (_, data) in &picked {
        data_offsets.push(data_at + data_bytes.len());
        data_bytes.extend_from_slice(data);
    }
    let mut out = vec![0u8; data_at + data_bytes.len()];
    out[blobs_at..blobs_at + names_bytes.len()].copy_from_slice(&names_bytes);
    out[data_at..].copy_from_slice(&data_bytes);
    for i in 0..n {
        let at = i * std::mem::size_of::<Blob>();
        out[at..at + 8].copy_from_slice(&(name_offsets[i] as u64).to_le_bytes());
        out[at + 8..at + 12].copy_from_slice(&(picked[i].1.len() as u32).to_le_bytes());
        out[at + 16..at + 24].copy_from_slice(&(data_offsets[i] as u64).to_le_bytes());
    }
    Ok((out, n as u32))
}

/// Turn the offsets a read layout recorded into pointers into the same buffer.
///
/// # Safety
/// `buf` holds a layout from `read_layout`; `count` blobs.
unsafe fn fix_up(buf: *mut u8, count: u32) {
    for k in 0..count as usize {
        // SAFETY: within the layout's Blob array.
        let blob = unsafe { &mut *buf.add(k * std::mem::size_of::<Blob>()).cast::<Blob>() };
        let name_off = blob.info.name as usize;
        let data_off = blob.data as usize;
        // SAFETY: offsets are inside the buffer by construction.
        blob.info.name = unsafe { buf.add(name_off) };
        // SAFETY: as above.
        blob.data = unsafe { buf.add(data_off) };
    }
}

unsafe fn read_names(names: *const *const u8, count: u32) -> Result<Vec<String>, i32> {
    if count == 0 {
        return Ok(Vec::new());
    }
    if names.is_null() {
        return Err(E_INVALIDARG);
    }
    let mut out = Vec::with_capacity(count as usize);
    for i in 0..count as usize {
        // SAFETY: `count` pointers by the contract.
        let name = unsafe { *names.add(i) };
        out.push(container_name(name).ok_or(E_INVALIDARG)?);
    }
    Ok(out)
}

/// `XGameSaveReadBlobData(container, names, count, size, out)`: writes the blobs into the caller's
/// buffer in the GDK's `XGameSaveBlob` layout.
///
/// # Safety
/// `names` has `count` entries; `out` is NULL or valid for `size` bytes.
unsafe extern "win64" fn read_blob_data(
    _this: *mut c_void,
    container: *mut SaveContainer,
    names: *const *const u8,
    count: *mut u32,
    size: usize,
    out: *mut Blob,
) -> i32 {
    if count.is_null() {
        return E_INVALIDARG;
    }
    let Some(dir) = container_dir(container) else {
        return E_INVALIDARG;
    };
    // SAFETY: per the contract.
    let requested = match unsafe { read_names(names, *count) } {
        Ok(v) => v,
        Err(e) => return e,
    };
    let (bytes, n) = match read_layout(&dir, &requested) {
        Ok(v) => v,
        Err(e) => return e,
    };
    if out.is_null() || size < bytes.len() {
        return E_GS_PROVIDED_BUFFER_TOO_SMALL;
    }
    // SAFETY: `out` has `size` bytes.
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), out.cast::<u8>(), bytes.len());
        fix_up(out.cast(), n);
        *count = n;
    }
    S_OK
}

static READ_ID: u8 = 0;

/// `XGameSaveReadBlobDataAsync`: the read is ready at once.
///
/// # Safety
/// `names` has `count` entries; `block` is a valid async block.
unsafe extern "win64" fn read_blob_data_async(
    _this: *mut c_void,
    container: *mut SaveContainer,
    names: *const *const u8,
    count: u32,
    block: *mut AsyncBlock,
) -> i32 {
    let Some(dir) = container_dir(container) else {
        return E_INVALIDARG;
    };
    // SAFETY: per the contract.
    let requested = match unsafe { read_names(names, count) } {
        Ok(v) => v,
        Err(e) => return e,
    };
    let (body, n) = match read_layout(&dir, &requested) {
        Ok(v) => v,
        Err(e) => return e,
    };
    // the count travels in front of the layout and the Result drops it
    let mut bytes = Vec::with_capacity(4 + body.len());
    bytes.extend_from_slice(&n.to_le_bytes());
    bytes.extend_from_slice(&body);
    xasync::finished(block, (&raw const READ_ID).cast(), S_OK, bytes)
}

/// `XGameSaveReadBlobDataResult`: copies the async read's layout into the caller's buffer.
///
/// # Safety
/// `out` is NULL or valid for `size` bytes; `count` is NULL or valid.
unsafe extern "win64" fn read_blob_data_result(
    block: *mut AsyncBlock,
    size: usize,
    out: *mut Blob,
    count: *mut u32,
) -> i32 {
    let mut need = 0usize;
    // SAFETY: a valid block by the contract.
    let hr = xasync::XAsyncGetResultSize(block, &mut need);
    if hr < 0 {
        return hr;
    }
    if need < 4 {
        return crate::com::E_FAIL;
    }
    let body_size = need - 4;
    if out.is_null() || size < body_size {
        // not consumed: the documented retry with a bigger buffer must succeed
        return E_GS_PROVIDED_BUFFER_TOO_SMALL;
    }
    let mut tmp = vec![0u8; need];
    // SAFETY: sizes match.
    let hr = xasync::XAsyncGetResult(
        block,
        (&raw const READ_ID).cast(),
        need,
        tmp.as_mut_ptr().cast(),
        std::ptr::null_mut(),
    );
    if hr < 0 {
        return hr;
    }
    let n = u32::from_le_bytes(tmp[..4].try_into().unwrap_or([0; 4]));
    // SAFETY: `out` has `size` bytes and body_size = need - 4.
    unsafe {
        std::ptr::copy_nonoverlapping(tmp[4..].as_ptr(), out.cast::<u8>(), body_size);
        fix_up(out.cast(), n);
        if !count.is_null() {
            *count = n;
        }
    }
    S_OK
}

/// `XGameSaveCreateUpdate(container, display name, out)`: an empty update of the container.
///
/// # Safety
/// `out` is NULL or valid for one pointer.
unsafe extern "win64" fn create_update(
    _this: *mut c_void,
    container: *mut SaveContainer,
    _display: *const u8,
    out: *mut *mut SaveUpdate,
) -> i32 {
    if out.is_null() {
        return E_INVALIDARG;
    }
    let Some(dir) = container_dir(container) else {
        return E_INVALIDARG;
    };
    // SAFETY: as above.
    unsafe {
        *out = Box::into_raw(Box::new(SaveUpdate {
            dir,
            ops: Vec::new(),
        }))
    };
    S_OK
}

/// The update behind a handle, when it is not NULL (the title passes back ours).
fn update_ops(update: *mut SaveUpdate) -> Option<&'static mut SaveUpdate> {
    if update.is_null() {
        return None;
    }
    // SAFETY: the title passes back an update we returned and has not closed.
    unsafe { update.as_mut() }
}

/// `XGameSaveCloseUpdate`: drops the unsubmitted writes and the update.
///
/// # Safety
/// `update` is an update we returned, or NULL.
unsafe extern "win64" fn close_update(_this: *mut c_void, update: *mut SaveUpdate) {
    if !update.is_null() {
        // SAFETY: as above.
        drop(unsafe { Box::from_raw(update) });
    }
}

/// `XGameSaveSubmitBlobWrite(update, name, data, size)`: queues a write; nothing is on disk
/// until the update is submitted.
///
/// # Safety
/// `data` holds `size` bytes; `name` is NULL or a C string.
unsafe extern "win64" fn submit_blob_write(
    _this: *mut c_void,
    update: *mut SaveUpdate,
    name: *const u8,
    data: *const u8,
    size: usize,
) -> i32 {
    let Some(update) = update_ops(update) else {
        return E_INVALIDARG;
    };
    let Some(name) = container_name(name) else {
        return E_INVALIDARG;
    };
    let mut bytes = vec![0u8; size];
    if size != 0 {
        if data.is_null() {
            return E_INVALIDARG;
        }
        // SAFETY: `data` has `size` bytes.
        unsafe { std::ptr::copy_nonoverlapping(data, bytes.as_mut_ptr(), size) };
    }
    update.ops.push((name, Some(bytes)));
    S_OK
}

/// `XGameSaveSubmitBlobDelete(update, name)`: queues a delete for the update.
///
/// # Safety
/// `name` is NULL or a C string.
unsafe extern "win64" fn submit_blob_delete(
    _this: *mut c_void,
    update: *mut SaveUpdate,
    name: *const u8,
) -> i32 {
    let Some(update) = update_ops(update) else {
        return E_INVALIDARG;
    };
    let Some(name) = container_name(name) else {
        return E_INVALIDARG;
    };
    update.ops.push((name, None));
    S_OK
}

/// Writes the update's queued operations to the container directory.
fn apply_update(update: &mut SaveUpdate) -> i32 {
    if let Err(_e) = std::fs::create_dir_all(&update.dir) {
        return crate::com::E_FAIL;
    }
    for (name, data) in update.ops.drain(..) {
        let path = update.dir.join(encode(&name));
        match data {
            Some(bytes) => {
                if std::fs::write(&path, bytes).is_err() {
                    return crate::com::E_FAIL;
                }
            }
            None => {
                let _ = std::fs::remove_file(&path);
            }
        }
    }
    S_OK
}

/// `XGameSaveSubmitUpdate(update)`: commits the queued writes and deletes.
///
/// # Safety
/// `update` is an update we returned.
unsafe extern "win64" fn submit_update(_this: *mut c_void, update: *mut SaveUpdate) -> i32 {
    let Some(update) = update_ops(update) else {
        return E_INVALIDARG;
    };
    apply_update(update)
}

static SUBMIT_ID: u8 = 0;

/// `XGameSaveSubmitUpdateAsync`: the update is applied at once.
///
/// # Safety
/// `block` is a valid async block.
unsafe extern "win64" fn submit_update_async(
    _this: *mut c_void,
    update: *mut SaveUpdate,
    block: *mut AsyncBlock,
) -> i32 {
    // SAFETY: our own slot.
    let hr = unsafe { submit_update(_this, update) };
    xasync::finished(block, (&raw const SUBMIT_ID).cast(), hr, Vec::new())
}

/// `XGameSaveSubmitUpdateResult`: the async submission's status.
///
/// # Safety
/// `block` is a valid async block.
unsafe extern "win64" fn submit_update_result(block: *mut AsyncBlock) -> i32 {
    let mut size = 0usize;
    // SAFETY: a valid block by the contract.
    xasync::XAsyncGetResultSize(block, &mut size)
}

/// `XGameSaveEnumerateBlobInfo(container, context, callback)`: the blobs, sorted by name.
///
/// # Safety
/// `callback` is NULL or a valid function pointer.
unsafe extern "win64" fn enumerate_blob_info(
    _this: *mut c_void,
    container: *mut SaveContainer,
    context: *mut c_void,
    callback: Option<BlobCallback>,
) -> i32 {
    let Some(dir) = container_dir(container) else {
        return E_INVALIDARG;
    };
    let Some(callback) = callback else {
        return S_OK;
    };
    for (name, _, size) in blobs_of(&dir) {
        let name_c = match std::ffi::CString::new(name.as_bytes()) {
            Ok(c) => c,
            Err(_) => continue,
        };
        let info = BlobInfo {
            name: name_c.as_ptr().cast(),
            size: size.min(u32::MAX as u64) as u32,
        };
        // SAFETY: called with the strings alive for the call.
        if !unsafe { callback(&info, context) } {
            break;
        }
    }
    S_OK
}

/// `XGameSaveEnumerateBlobInfoByName`: the blobs whose name starts with `prefix`.
///
/// # Safety
/// `callback` is NULL or a valid function pointer; `prefix` is NULL or a C string.
unsafe extern "win64" fn enumerate_blob_info_by_name(
    _this: *mut c_void,
    container: *mut SaveContainer,
    prefix: *const u8,
    context: *mut c_void,
    callback: Option<BlobCallback>,
) -> i32 {
    let Some(dir) = container_dir(container) else {
        return E_INVALIDARG;
    };
    let Some(callback) = callback else {
        return S_OK;
    };
    let prefix = if prefix.is_null() {
        String::new()
    } else {
        // SAFETY: a NUL-terminated string by the contract.
        unsafe { std::ffi::CStr::from_ptr(prefix.cast()) }
            .to_string_lossy()
            .into_owned()
    };
    let prefix = prefix.to_ascii_lowercase();
    for (name, _, size) in blobs_of(&dir) {
        if !name.to_ascii_lowercase().starts_with(&prefix) {
            continue;
        }
        let name_c = match std::ffi::CString::new(name.as_bytes()) {
            Ok(c) => c,
            Err(_) => continue,
        };
        let info = BlobInfo {
            name: name_c.as_ptr().cast(),
            size: size.min(u32::MAX as u64) as u32,
        };
        // SAFETY: called with the strings alive for the call.
        if !unsafe { callback(&info, context) } {
            break;
        }
    }
    S_OK
}

/// `XGameSaveFilesGetFolderWithUiAsync`, `...Result` and `...GetRemainingQuota`: the save-files
/// folder helper needs a system picker UI the host does not have; refused once each.
extern "win64" fn files_trap<const SLOT: usize>() -> i32 {
    use std::sync::Mutex;
    static SEEN: Mutex<Option<std::collections::HashSet<usize>>> = Mutex::new(None);
    let first = SEEN
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(std::collections::HashSet::new)
        .insert(SLOT);
    if first {
        eprintln!("nativ64: unimplemented XGameSave save-files method, slot {SLOT}");
    }
    E_NOTIMPL
}

const fn trap<const SLOT: usize>() -> extern "win64" fn() -> i32 {
    files_trap::<SLOT>
}

/// Slots 0-2 are `IUnknown`, 3-32 the save methods the console GDK table names.
const SLOTS: usize = 33;
static VTBL: Table<SLOTS> = table!(SLOTS;
    initialize,                  // 3
    initialize_async,            // 4
    initialize_result,           // 5
    close_provider,              // 6
    remaining_quota,             // 7
    remaining_quota_async,       // 8
    remaining_quota_result,      // 9
    delete_container,            // 10
    delete_container_async,      // 11
    delete_container_result,     // 12
    get_container_info,          // 13
    enumerate_container_info,    // 14
    enumerate_container_info_by_name, // 15
    create_container,            // 16
    close_container,             // 17
    enumerate_blob_info,         // 18
    enumerate_blob_info_by_name, // 19
    read_blob_data,              // 20
    read_blob_data_async,        // 21
    read_blob_data_result,       // 22
    create_update,               // 23
    close_update,                // 24
    submit_blob_write,           // 25
    submit_blob_delete,          // 26
    submit_update,               // 27
    submit_update_async,         // 28
    submit_update_result,        // 29
    trap::<30>(),                // 30 save files: folder with UI (async)
    trap::<31>(),                // 31 save files: folder with UI result
    trap::<32>(),                // 32 save files: remaining quota
);

/// The save object for `QueryApiImpl`.
pub fn query(api: &Guid, iid: &Guid) -> Option<*mut c_void> {
    (*api == PROVIDER && *iid == IID).then(|| new_object(&VTBL, &IIDS))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::com::release;
    use crate::xgameruntime::method;
    use std::ffi::c_void;
    use std::sync::Mutex;

    fn provider_for_test() -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "nativ64-xgamesave-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    fn new_provider(root: &Path) -> *mut SaveProvider {
        Box::into_raw(Box::new(SaveProvider {
            root: root.to_path_buf(),
        }))
    }

    /// An 8-byte aligned buffer for the `XGameSaveBlob` layouts.
    #[repr(C, align(8))]
    struct Aligned([u8; 128]);

    #[test]
    fn names_round_trip_through_the_file_system_form() {
        for name in ["save", "slot 1", "a/b", "umlaut-\u{fc}", "%41", ".."] {
            assert_eq!(decode(&encode(name)), name, "{name}");
        }
        // a separator is escaped, so a name never leaves its container directory
        assert!(!encode("a/b").contains('/'));
        assert!(!encode("").is_empty());
    }

    #[test]
    fn a_write_is_committed_by_the_update_and_read_back() {
        let root = provider_for_test();
        let p = new_provider(&root);
        unsafe {
            let obj = query(&PROVIDER, &IID).expect("the save object");
            let create: unsafe extern "win64" fn(
                *mut c_void,
                *mut SaveProvider,
                *const u8,
                *mut *mut SaveContainer,
            ) -> i32 = method(obj, 16);
            let close: unsafe extern "win64" fn(*mut c_void, *mut SaveContainer) = method(obj, 17);
            let new_update: unsafe extern "win64" fn(
                *mut c_void,
                *mut SaveContainer,
                *const u8,
                *mut *mut SaveUpdate,
            ) -> i32 = method(obj, 23);
            let close_update: unsafe extern "win64" fn(*mut c_void, *mut SaveUpdate) =
                method(obj, 24);
            let write: unsafe extern "win64" fn(
                *mut c_void,
                *mut SaveUpdate,
                *const u8,
                *const u8,
                usize,
            ) -> i32 = method(obj, 25);
            let delete: unsafe extern "win64" fn(*mut c_void, *mut SaveUpdate, *const u8) -> i32 =
                method(obj, 26);
            let submit: unsafe extern "win64" fn(*mut c_void, *mut SaveUpdate) -> i32 =
                method(obj, 27);
            let read: unsafe extern "win64" fn(
                *mut c_void,
                *mut SaveContainer,
                *const *const u8,
                *mut u32,
                usize,
                *mut Blob,
            ) -> i32 = method(obj, 20);
            let enumerate: unsafe extern "win64" fn(
                *mut c_void,
                *mut SaveContainer,
                *mut c_void,
                Option<BlobCallback>,
            ) -> i32 = method(obj, 18);

            let mut container = std::ptr::null_mut();
            assert_eq!(
                create(obj, p, c"slot 1".as_ptr().cast(), &mut container),
                S_OK
            );
            assert!(!container.is_null());
            let mut ignored = std::ptr::null_mut();
            assert_eq!(
                create(obj, p, std::ptr::null(), &mut ignored),
                E_GS_INVALID_CONTAINER_NAME
            );
            assert_eq!(
                create(obj, p, c"".as_ptr().cast(), &mut ignored),
                E_GS_INVALID_CONTAINER_NAME
            );

            let mut update = std::ptr::null_mut();
            assert_eq!(
                new_update(obj, container, c"display".as_ptr().cast(), &mut update),
                S_OK
            );
            assert!(!update.is_null());
            let bytes = b"hello save";
            assert_eq!(
                write(
                    obj,
                    update,
                    c"profile".as_ptr().cast(),
                    bytes.as_ptr(),
                    bytes.len()
                ),
                S_OK
            );
            assert_eq!(
                write(
                    obj,
                    update,
                    c"gone".as_ptr().cast(),
                    bytes.as_ptr(),
                    bytes.len()
                ),
                S_OK
            );
            assert_eq!(delete(obj, update, c"gone".as_ptr().cast()), S_OK);

            // nothing is on disk until the update is submitted
            let names: [*const u8; 1] = [c"profile".as_ptr().cast()];
            let mut out = Aligned([0u8; 128]);
            let mut count = 1u32;
            assert_eq!(
                read(
                    obj,
                    container,
                    names.as_ptr(),
                    &mut count,
                    out.0.len(),
                    out.0.as_mut_ptr().cast()
                ),
                E_GS_BLOB_NOT_FOUND
            );
            assert_eq!(submit(obj, update), S_OK);
            close_update(obj, update);

            count = 1;
            assert_eq!(
                read(
                    obj,
                    container,
                    names.as_ptr(),
                    &mut count,
                    out.0.len(),
                    out.0.as_mut_ptr().cast()
                ),
                S_OK
            );
            assert_eq!(count, 1);
            let blob = &*(out.0.as_ptr() as *const Blob);
            assert_eq!(blob.info.size as usize, bytes.len());
            let data = std::slice::from_raw_parts(blob.data, blob.info.size as usize);
            assert_eq!(data, bytes);
            assert_eq!(
                std::ffi::CStr::from_ptr(blob.info.name.cast())
                    .to_str()
                    .unwrap(),
                "profile"
            );

            // a buffer that is too small is refused and the count is untouched
            #[repr(C, align(8))]
            struct Small([u8; 8]);
            let mut small = Small([0u8; 8]);
            let mut one = 1u32;
            assert_eq!(
                read(
                    obj,
                    container,
                    names.as_ptr(),
                    &mut one,
                    small.0.len(),
                    small.0.as_mut_ptr().cast()
                ),
                E_GS_PROVIDED_BUFFER_TOO_SMALL
            );
            assert_eq!(one, 1);

            // enumeration sees the committed blob
            static SEEN: Mutex<Vec<(String, u32)>> = Mutex::new(Vec::new());
            unsafe extern "win64" fn cb(info: *const BlobInfo, _context: *mut c_void) -> bool {
                // SAFETY: the call passes a live info.
                let info = unsafe { &*info };
                // SAFETY: as above.
                let name = unsafe { std::ffi::CStr::from_ptr(info.name.cast()) }
                    .to_string_lossy()
                    .into_owned();
                SEEN.lock().unwrap().push((name, info.size));
                true
            }
            SEEN.lock().unwrap().clear();
            assert_eq!(
                enumerate(obj, container, std::ptr::null_mut(), Some(cb)),
                S_OK
            );
            let seen = SEEN.lock().unwrap().clone();
            assert_eq!(seen, vec![("profile".to_string(), bytes.len() as u32)]);

            close(obj, container);
            assert_eq!(release::<Table<SLOTS>, ()>(obj.cast()), 0);
            assert!(query(&PROVIDER, &PROVIDER).is_none());
        }
        drop(unsafe { Box::from_raw(p) });
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_async_pair_completes_with_the_result() {
        let root = provider_for_test();
        unsafe {
            let obj = query(&PROVIDER, &IID).expect("the save object");
            let mut block = AsyncBlock {
                queue: std::ptr::null(),
                context: std::ptr::null_mut(),
                callback: None,
                internal: [0; 4],
            };
            let init_begin: unsafe extern "win64" fn(
                *mut c_void,
                *mut c_void,
                *const u8,
                bool,
                *mut AsyncBlock,
            ) -> i32 = method(obj, 4);
            let init_result: unsafe extern "win64" fn(
                *mut AsyncBlock,
                *mut *mut SaveProvider,
            ) -> i32 = method(obj, 5);
            assert_eq!(
                init_begin(
                    obj,
                    std::ptr::null_mut(),
                    std::ptr::null(),
                    false,
                    &mut block
                ),
                S_OK
            );
            assert_eq!(xasync::XAsyncGetStatus(&mut block, true), S_OK);
            let mut provider = std::ptr::null_mut();
            assert_eq!(init_result(&mut block, &mut provider), S_OK);
            assert!(!provider.is_null());

            // quota through the async pair
            let quota_begin: unsafe extern "win64" fn(
                *mut c_void,
                *mut SaveProvider,
                *mut AsyncBlock,
            ) -> i32 = method(obj, 8);
            let quota_result: unsafe extern "win64" fn(*mut AsyncBlock, *mut i64) -> i32 =
                method(obj, 9);
            assert_eq!(quota_begin(obj, provider, &mut block), S_OK);
            assert_eq!(xasync::XAsyncGetStatus(&mut block, true), S_OK);
            let mut quota = 0i64;
            assert_eq!(quota_result(&mut block, &mut quota), S_OK);
            assert_eq!(quota, QUOTA);

            // a container, an update submitted asynchronously, and an asynchronous read
            let create: unsafe extern "win64" fn(
                *mut c_void,
                *mut SaveProvider,
                *const u8,
                *mut *mut SaveContainer,
            ) -> i32 = method(obj, 16);
            let new_update: unsafe extern "win64" fn(
                *mut c_void,
                *mut SaveContainer,
                *const u8,
                *mut *mut SaveUpdate,
            ) -> i32 = method(obj, 23);
            let write: unsafe extern "win64" fn(
                *mut c_void,
                *mut SaveUpdate,
                *const u8,
                *const u8,
                usize,
            ) -> i32 = method(obj, 25);
            let submit_begin: unsafe extern "win64" fn(
                *mut c_void,
                *mut SaveUpdate,
                *mut AsyncBlock,
            ) -> i32 = method(obj, 28);
            let submit_result: unsafe extern "win64" fn(*mut AsyncBlock) -> i32 = method(obj, 29);
            let read_begin: unsafe extern "win64" fn(
                *mut c_void,
                *mut SaveContainer,
                *const *const u8,
                u32,
                *mut AsyncBlock,
            ) -> i32 = method(obj, 21);
            let read_result: unsafe extern "win64" fn(
                *mut AsyncBlock,
                usize,
                *mut Blob,
                *mut u32,
            ) -> i32 = method(obj, 22);

            let mut container = std::ptr::null_mut();
            assert_eq!(
                create(obj, provider, c"slot".as_ptr().cast(), &mut container),
                S_OK
            );
            let mut update = std::ptr::null_mut();
            assert_eq!(
                new_update(obj, container, c"display".as_ptr().cast(), &mut update),
                S_OK
            );
            let bytes = b"async bytes";
            assert_eq!(
                write(
                    obj,
                    update,
                    c"blob".as_ptr().cast(),
                    bytes.as_ptr(),
                    bytes.len()
                ),
                S_OK
            );
            assert_eq!(submit_begin(obj, update, &mut block), S_OK);
            assert_eq!(xasync::XAsyncGetStatus(&mut block, true), S_OK);
            assert_eq!(submit_result(&mut block), S_OK);

            let names: [*const u8; 1] = [c"blob".as_ptr().cast()];
            assert_eq!(
                read_begin(obj, container, names.as_ptr(), 1, &mut block),
                S_OK
            );
            assert_eq!(xasync::XAsyncGetStatus(&mut block, true), S_OK);
            #[repr(C, align(8))]
            struct Aligned([u8; 128]);
            let mut out = Aligned([0u8; 128]);
            let mut count = 0u32;
            assert_eq!(
                read_result(
                    &mut block,
                    out.0.len(),
                    out.0.as_mut_ptr().cast(),
                    &mut count
                ),
                S_OK
            );
            assert_eq!(count, 1);
            let blob = &*(out.0.as_ptr() as *const Blob);
            let data = std::slice::from_raw_parts(blob.data, blob.info.size as usize);
            assert_eq!(data, bytes);

            let close_provider: unsafe extern "win64" fn(*mut c_void, *mut SaveProvider) =
                method(obj, 6);
            let close_container: unsafe extern "win64" fn(*mut c_void, *mut SaveContainer) =
                method(obj, 17);
            close_container(obj, container);
            close_provider(obj, provider);
            assert_eq!(release::<Table<SLOTS>, ()>(obj.cast()), 0);
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn quota_and_containers_are_answered() {
        let root = provider_for_test();
        std::fs::create_dir_all(root.join("existing")).unwrap();
        std::fs::write(root.join("existing").join("blob"), b"1234").unwrap();
        let p = new_provider(&root);
        unsafe {
            let obj = query(&PROVIDER, &IID).expect("the save object");
            let quota: unsafe extern "win64" fn(*mut c_void, *mut SaveProvider, *mut i64) -> i32 =
                method(obj, 7);
            let mut q = 0i64;
            assert_eq!(quota(obj, p, &mut q), S_OK);
            assert_eq!(q, QUOTA);
            assert_eq!(quota(obj, p, std::ptr::null_mut()), E_INVALIDARG);

            let info: unsafe extern "win64" fn(
                *mut c_void,
                *mut SaveProvider,
                *const u8,
                *mut c_void,
                Option<ContainerCallback>,
            ) -> i32 = method(obj, 13);
            static GOT: Mutex<Vec<(String, u32, u64)>> = Mutex::new(Vec::new());
            unsafe extern "win64" fn cb(ci: *const ContainerInfo, _context: *mut c_void) -> bool {
                // SAFETY: live for the call.
                let ci = unsafe { &*ci };
                // SAFETY: as above.
                let name = unsafe { std::ffi::CStr::from_ptr(ci.name.cast()) }
                    .to_string_lossy()
                    .into_owned();
                GOT.lock()
                    .unwrap()
                    .push((name, ci.blob_count, ci.total_size));
                true
            }
            assert_eq!(
                info(
                    obj,
                    p,
                    c"existing".as_ptr().cast(),
                    std::ptr::null_mut(),
                    Some(cb)
                ),
                S_OK
            );
            let got = GOT.lock().unwrap().clone();
            assert_eq!(got, vec![("existing".to_string(), 1, 4)]);
            assert_eq!(
                info(
                    obj,
                    p,
                    c"missing".as_ptr().cast(),
                    std::ptr::null_mut(),
                    None
                ),
                E_GS_CONTAINER_NOT_FOUND
            );
            assert_eq!(release::<Table<SLOTS>, ()>(obj.cast()), 0);
        }
        drop(unsafe { Box::from_raw(p) });
        let _ = std::fs::remove_dir_all(&root);
    }
}
