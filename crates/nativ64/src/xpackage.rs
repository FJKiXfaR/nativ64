//! `XPackage`: the title's package identity, its mount point and its (fully installed) chunks.
//!
//! The api/interface pair is af406016-e850-4aa8-a88d-2f3dcb9dac7e /
//! 0b9d556e-ab70-43f4-baa0-9999ac4cb040 — the console GDK's `XPackage` table, which the shipped
//! client library asks for (in its GUID table at 0x1800bd4e8) and which our runs logged as
//! refused. The slot order is that table's: 3 the current package identifier, 4 packaged-ness,
//! 5-10 the installation monitor, 11 the user locale, 12-19 chunk availability/install,
//! 24-26 the mount path, 27 the identifier of a name, 30 write stats, 37-38 mounting with UI,
//! 39 enumerating packages, 41 the package kind.
//!
//! A host run is one unpacked package: it is always "installed", every chunk is ready, the
//! mount path is the package root next to the executable and the identifier is built from the
//! `MicrosoftGame.Config` identity (`<Identity Name="…" Version="…">`); the publisher hash a
//! console identifier carries is not in the file, so that suffix is the stable literal
//! `nativ64`. The locale is the first `<Resource Language="…">` of the same file.

use std::ffi::c_void;

use crate::com::{Guid, E_INVALIDARG};
use crate::xasync::{self, AsyncBlock};
use crate::xgameruntime::{new_object, table, Table, E_NOTIMPL, S_OK};

/// The package API and the interface the GDK client asks for.
pub const PROVIDER: Guid = Guid::new(
    0xaf40_6016,
    0xe850,
    0x4aa8,
    [0xa8, 0x8d, 0x2f, 0x3d, 0xcb, 0x9d, 0xac, 0x7e],
);
pub const IID: Guid = Guid::new(
    0x0b9d_556e,
    0xab70,
    0x43f4,
    [0xba, 0xa0, 0x99, 0x99, 0xac, 0x4c, 0xb0, 0x40],
);
static IIDS: [Guid; 1] = [IID];

/// `XPackageKind::Game`.
pub const PACKAGE_KIND_GAME: u32 = 0;
/// `XPackageChunkAvailability::Ready`: the chunk is installed.
pub const CHUNK_READY: u32 = 0;

pub const E_BUFFER_TOO_SMALL: i32 = 0x8007_007Au32 as i32;

/// `XPackageInstallationProgress` (`XPackage.h`, 32 bytes): a fully installed package.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InstallationProgress {
    pub total_bytes: u64,
    pub installed_bytes: u64,
    pub launch_bytes: u64,
    pub launchable: bool,
    pub completed: bool,
    pub _pad: [u8; 6],
}

const _: () = assert!(std::mem::size_of::<InstallationProgress>() == 32);

/// The identifier of this run's package: `<Identity Name>_<Version>_x64__nativ64`.
pub fn package_identifier() -> String {
    let config = crate::appconfig::config();
    if config.identity_name.is_empty() {
        return "nativ64_1.0.0.0_x64__nativ64".to_string();
    }
    let version = if config.identity_version.is_empty() {
        "1.0.0.0"
    } else {
        &config.identity_version
    };
    format!("{}_{version}_x64__nativ64", config.identity_name)
}

/// The mount path of the package: the package root next to the executable.
fn mount_path() -> String {
    crate::paths::package_root().to_string_lossy().into_owned()
}

fn write_cstr(text: &str, size: usize, buffer: *mut u8) -> i32 {
    let bytes = text.as_bytes();
    if buffer.is_null() || size < bytes.len() + 1 {
        return E_BUFFER_TOO_SMALL;
    }
    // SAFETY: the caller provided `size` bytes.
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), buffer, bytes.len());
        *buffer.add(bytes.len()) = 0;
    }
    S_OK
}

/// `XPackageGetCurrentProcessPackageIdentifier(size, buffer)`.
///
/// # Safety
/// `buffer` is NULL or valid for `size` bytes.
unsafe extern "win64" fn current_package_identifier(
    _this: *mut c_void,
    size: usize,
    buffer: *mut u8,
) -> i32 {
    write_cstr(&package_identifier(), size, buffer)
}

/// `XPackageIsPackagedProcess()`: this run is one unpacked package.
extern "win64" fn is_packaged(_this: *mut c_void) -> bool {
    true
}

/// The single monitor handle: a fully installed package never changes.
static MONITOR: u64 = 0x4e41_5449_5650_4b47; // "NATIVPKG"

/// `XPackageCreateInstallationMonitor(id, chunk count, selectors, interval, queue, out)`.
///
/// # Safety
/// `out` is NULL or valid for one monitor handle.
unsafe extern "win64" fn create_installation_monitor(
    _this: *mut c_void,
    _id: *const u8,
    _chunk_count: u32,
    _selectors: *const c_void,
    _interval_ms: u32,
    _queue: *mut c_void,
    out: *mut *const u64,
) -> i32 {
    if out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: as above.
    unsafe { *out = &MONITOR };
    S_OK
}

/// `XPackageCloseInstallationMonitorHandle(monitor)`.
///
/// # Safety
/// The monitor handle is ours; nothing is owned.
unsafe extern "win64" fn close_installation_monitor(_this: *mut c_void, _monitor: *const u64) {}

/// `XPackageGetInstallationProgress(monitor, out)`: everything installed, completed.
///
/// # Safety
/// `out` is NULL or valid for one `InstallationProgress`.
unsafe extern "win64" fn installation_progress(
    _this: *mut c_void,
    _monitor: *const u64,
    out: *mut InstallationProgress,
) {
    if out.is_null() {
        return;
    }
    let progress = InstallationProgress {
        total_bytes: 1,
        installed_bytes: 1,
        launch_bytes: 1,
        launchable: true,
        completed: true,
        _pad: [0; 6],
    };
    // SAFETY: as above.
    unsafe { std::ptr::write(out, progress) };
}

/// `XPackageUpdateInstallationMonitor(monitor, interval)`: false, the progress did not change.
///
/// # Safety
/// The monitor handle is unused.
unsafe extern "win64" fn update_installation_monitor(
    _this: *mut c_void,
    _monitor: *const u64,
    _interval_ms: u32,
) -> bool {
    false
}

/// `XPackageRegisterInstallationProgressChanged(monitor, context, callback, token)`.
///
/// # Safety
/// `token` is NULL or valid for one u64.
unsafe extern "win64" fn register_progress_changed(
    _this: *mut c_void,
    _monitor: *const u64,
    _context: *mut c_void,
    _callback: *const c_void,
    token: *mut u64,
) -> i32 {
    if !token.is_null() {
        // SAFETY: as above.
        unsafe { *token = 1 };
    }
    S_OK
}

/// `XPackageUnregisterInstallationProgressChanged(monitor, token, wait)`.
///
/// # Safety
/// The arguments are unused.
unsafe extern "win64" fn unregister_progress_changed(
    _this: *mut c_void,
    _monitor: *const u64,
    _token: u64,
    _wait: bool,
) -> bool {
    true
}

/// `XPackageGetUserLocale(size, buffer)`: the first language of the title's config.
///
/// # Safety
/// `buffer` is NULL or valid for `size` bytes.
unsafe extern "win64" fn user_locale(_this: *mut c_void, size: usize, buffer: *mut u8) -> i32 {
    write_cstr(&crate::appconfig::config().language, size, buffer)
}

/// `XPackageFindChunkAvailability(id, count, selectors, out)`: every chunk is ready.
///
/// # Safety
/// `out` is NULL or valid for one u32.
unsafe extern "win64" fn find_chunk_availability(
    _this: *mut c_void,
    _id: *const u8,
    _count: u32,
    _selectors: *const c_void,
    out: *mut u32,
) -> i32 {
    if out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: as above.
    unsafe { *out = CHUNK_READY };
    S_OK
}

/// `XPackageChangeChunkInstallOrder(id, count, selectors)`: everything is installed; accepted.
///
/// # Safety
/// The arguments are unused.
unsafe extern "win64" fn change_chunk_install_order(
    _this: *mut c_void,
    _id: *const u8,
    _count: u32,
    _selectors: *const c_void,
) -> i32 {
    S_OK
}

/// `XPackageInstallChunks(id, count, selectors, interval, suppress, queue, out)`: a monitor for
/// the chunks, which are already installed.
///
/// # Safety
/// `out` is NULL or valid for one monitor.
#[allow(clippy::too_many_arguments)]
unsafe extern "win64" fn install_chunks(
    _this: *mut c_void,
    _id: *const u8,
    _count: u32,
    _selectors: *const c_void,
    _interval_ms: u32,
    _suppress: bool,
    _queue: *mut c_void,
    out: *mut *const u64,
) -> i32 {
    if out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: as above.
    unsafe { *out = &MONITOR };
    S_OK
}

static INSTALL_ID: u8 = 0;

/// `XPackageInstallChunksAsync`: the chunks are installed at once.
///
/// # Safety
/// `block` is a valid async block.
#[allow(clippy::too_many_arguments)]
unsafe extern "win64" fn install_chunks_async(
    _this: *mut c_void,
    _id: *const u8,
    _count: u32,
    _selectors: *const c_void,
    _interval_ms: u32,
    _suppress: bool,
    block: *mut AsyncBlock,
) -> i32 {
    let monitor = &MONITOR as *const u64 as usize;
    xasync::finished(
        block,
        (&raw const INSTALL_ID).cast(),
        S_OK,
        monitor.to_le_bytes().to_vec(),
    )
}

/// `XPackageInstallChunksResult`: the monitor the async call made.
///
/// # Safety
/// `out` is NULL or valid for one monitor.
unsafe extern "win64" fn install_chunks_result(
    block: *mut AsyncBlock,
    out: *mut *const u64,
) -> i32 {
    if out.is_null() {
        return E_INVALIDARG;
    }
    let mut bytes = [0u8; std::mem::size_of::<usize>()];
    let hr = xasync::XAsyncGetResult(
        block,
        (&raw const INSTALL_ID).cast(),
        bytes.len(),
        bytes.as_mut_ptr().cast(),
        std::ptr::null_mut(),
    );
    if hr < 0 {
        return hr;
    }
    // SAFETY: as above.
    unsafe { *out = usize::from_le_bytes(bytes) as *const u64 };
    S_OK
}

/// `XPackageEstimateDownloadSize(id, count, selectors, size, confirm)`: nothing to download.
///
/// # Safety
/// `size` and `confirm` are NULL or valid.
unsafe extern "win64" fn estimate_download_size(
    _this: *mut c_void,
    _id: *const u8,
    _count: u32,
    _selectors: *const c_void,
    size: *mut u64,
    confirm: *mut bool,
) -> i32 {
    if !size.is_null() {
        // SAFETY: as above.
        unsafe { *size = 0 };
    }
    if !confirm.is_null() {
        // SAFETY: as above.
        unsafe { *confirm = false };
    }
    S_OK
}

/// `XPackageUninstallChunks(id, count, selectors)`: nothing to uninstall (installed content is
/// the single package this host runs).
///
/// # Safety
/// The arguments are unused.
unsafe extern "win64" fn uninstall_chunks(
    _this: *mut c_void,
    _id: *const u8,
    _count: u32,
    _selectors: *const c_void,
) -> i32 {
    S_OK
}

/// A mounted package: the host path.
pub struct PackageMount {
    path: String,
}

static MOUNT_ID: u8 = 0;

/// `XPackageMountWithUiAsync(id, block)`: there is no picker; the package mounts right away.
///
/// # Safety
/// `block` is a valid async block.
unsafe extern "win64" fn mount_with_ui_async(
    _this: *mut c_void,
    _id: *const u8,
    block: *mut AsyncBlock,
) -> i32 {
    let mount = Box::into_raw(Box::new(PackageMount { path: mount_path() }));
    xasync::finished(
        block,
        (&raw const MOUNT_ID).cast(),
        S_OK,
        (mount as usize).to_le_bytes().to_vec(),
    )
}

/// `XPackageMountWithUiResult(block, out)`: the mount handle the async call made.
///
/// # Safety
/// `out` is NULL or valid for one mount.
unsafe extern "win64" fn mount_with_ui_result(
    block: *mut AsyncBlock,
    out: *mut *mut PackageMount,
) -> i32 {
    if out.is_null() {
        return E_INVALIDARG;
    }
    let mut bytes = [0u8; std::mem::size_of::<usize>()];
    let hr = xasync::XAsyncGetResult(
        block,
        (&raw const MOUNT_ID).cast(),
        bytes.len(),
        bytes.as_mut_ptr().cast(),
        std::ptr::null_mut(),
    );
    if hr < 0 {
        return hr;
    }
    // SAFETY: as above.
    unsafe { *out = usize::from_le_bytes(bytes) as *mut PackageMount };
    S_OK
}

/// `XPackageGetMountPathSize(mount, out)`.
///
/// # Safety
/// `out` is NULL or valid for one usize.
unsafe extern "win64" fn mount_path_size(
    _this: *mut c_void,
    mount: *mut PackageMount,
    out: *mut usize,
) -> i32 {
    if mount.is_null() || out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: a mount we returned.
    let mount = unsafe { &*mount };
    // SAFETY: as above.
    unsafe { *out = mount.path.len() + 1 };
    S_OK
}

/// `XPackageGetMountPath(mount, size, buffer)`.
///
/// # Safety
/// `buffer` is NULL or valid for `size` bytes.
unsafe extern "win64" fn mount_path_at(
    _this: *mut c_void,
    mount: *mut PackageMount,
    size: usize,
    buffer: *mut u8,
) -> i32 {
    if mount.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: a mount we returned.
    let mount = unsafe { &*mount };
    write_cstr(&mount.path, size, buffer)
}

/// `XPackageCloseMountHandle(mount)`.
///
/// # Safety
/// `mount` is a mount we returned, or NULL.
unsafe extern "win64" fn close_mount(_this: *mut c_void, mount: *mut PackageMount) {
    if !mount.is_null() {
        // SAFETY: as above.
        drop(unsafe { Box::from_raw(mount) });
    }
}

/// `XPackageGetIdentifier(name, size, buffer)`: the identifier of our single package.
///
/// # Safety
/// `buffer` is NULL or valid for `size` bytes.
unsafe extern "win64" fn package_identifier_of(
    _this: *mut c_void,
    _name: *const u8,
    size: usize,
    buffer: *mut u8,
) -> i32 {
    write_cstr(&package_identifier(), size, buffer)
}

/// `XPackageGetWriteStats(out)`: no writes recorded.
///
/// # Safety
/// `out` is NULL or valid for four u64.
unsafe extern "win64" fn write_stats(_this: *mut c_void, out: *mut [u64; 4]) -> i32 {
    if out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: as above.
    unsafe { *out = [0; 4] };
    S_OK
}

/// `XPackageGetPackageKind(id, out)`: a game.
///
/// # Safety
/// `out` is NULL or valid for one u32.
unsafe extern "win64" fn get_package_kind(
    _this: *mut c_void,
    _id: *const u8,
    out: *mut u32,
) -> i32 {
    if out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: as above.
    unsafe { *out = PACKAGE_KIND_GAME };
    S_OK
}

/// `XPackageEnumeratePackages(kind, scope, context, callback)`: no related packages offline.
///
/// # Safety
/// The callback is not called.
unsafe extern "win64" fn enumerate_packages(
    _this: *mut c_void,
    _kind: u32,
    _scope: u32,
    _context: *mut c_void,
    _callback: *const c_void,
) -> i32 {
    S_OK
}

/// A slot the GDK table names but this host does not implement: logged once, refused.
extern "win64" fn trap_body<const SLOT: usize>() -> i32 {
    use std::sync::Mutex;
    static SEEN: Mutex<Option<std::collections::HashSet<usize>>> = Mutex::new(None);
    let first = SEEN
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(std::collections::HashSet::new)
        .insert(SLOT);
    if first {
        eprintln!("nativ64: unimplemented XPackage method, slot {SLOT}");
    }
    E_NOTIMPL
}

/// The slot's function pointer (a distinct address per slot, as `table!` wants).
const fn trap<const SLOT: usize>() -> extern "win64" fn() -> i32 {
    trap_body::<SLOT>
}

/// Slots 0-2 are `IUnknown`, 3-41 the methods the console GDK table names.
const SLOTS: usize = 42;
static VTBL: Table<SLOTS> = table!(SLOTS;
    current_package_identifier,   // 3
    is_packaged,                  // 4
    create_installation_monitor,  // 5
    close_installation_monitor,   // 6
    installation_progress,        // 7
    update_installation_monitor,  // 8
    register_progress_changed,    // 9
    unregister_progress_changed,  // 10
    user_locale,                  // 11
    find_chunk_availability,      // 12
    trap::<13>(),                 // 13 enumerate chunk availability
    change_chunk_install_order,   // 14
    install_chunks,               // 15
    install_chunks_async,         // 16
    install_chunks_result,        // 17
    estimate_download_size,       // 18
    uninstall_chunks,             // 19
    trap::<20>(),                 // 20
    trap::<21>(),                 // 21
    trap::<22>(),                 // 22 unregister package installed
    trap::<23>(),                 // 23
    mount_path_size,              // 24
    mount_path_at,                // 25
    close_mount,                  // 26
    package_identifier_of,        // 27
    trap::<28>(),                 // 28
    trap::<29>(),                 // 29
    write_stats,                  // 30
    trap::<31>(),                 // 31
    trap::<32>(),                 // 32 uninstall UWP instance
    trap::<33>(),                 // 33 enumerate features
    trap::<34>(),                 // 34 uninstall package
    trap::<35>(),                 // 35
    trap::<36>(),                 // 36
    mount_with_ui_async,          // 37
    mount_with_ui_result,         // 38
    enumerate_packages,           // 39
    trap::<40>(),                 // 40 register package installed
    get_package_kind,             // 41
);

/// The package object for `QueryApiImpl`.
pub fn query(api: &Guid, iid: &Guid) -> Option<*mut c_void> {
    (*api == PROVIDER && *iid == IID).then(|| new_object(&VTBL, &IIDS))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::com::release;
    use crate::xgameruntime::method;
    use std::ffi::c_void;

    #[test]
    fn the_identifier_and_locale_come_from_the_config() {
        let id = package_identifier();
        assert!(id.ends_with("_x64__nativ64"), "{id}");
        assert!(!crate::appconfig::config().language.is_empty());
        unsafe {
            let obj = query(&PROVIDER, &IID).expect("the package object");
            let ident: unsafe extern "win64" fn(*mut c_void, usize, *mut u8) -> i32 =
                method(obj, 3);
            let mut buf = vec![0xffu8; 256];
            assert_eq!(ident(obj, buf.len(), buf.as_mut_ptr()), S_OK);
            let text = std::ffi::CStr::from_ptr(buf.as_ptr().cast());
            assert_eq!(text.to_str().unwrap(), id);
            // a short buffer is refused
            let mut small = [0xffu8; 2];
            assert_eq!(
                ident(obj, small.len(), small.as_mut_ptr()),
                E_BUFFER_TOO_SMALL
            );
            assert_eq!(small, [0xff; 2]);
            // the locale
            let locale: unsafe extern "win64" fn(*mut c_void, usize, *mut u8) -> i32 =
                method(obj, 11);
            assert_eq!(locale(obj, buf.len(), buf.as_mut_ptr()), S_OK);
            let text = std::ffi::CStr::from_ptr(buf.as_ptr().cast());
            assert_eq!(text.to_str().unwrap(), crate::appconfig::config().language);
            // packaged process, game kind
            let packaged: extern "win64" fn(*mut c_void) -> bool = method(obj, 4);
            assert!(packaged(obj));
            let kind: unsafe extern "win64" fn(*mut c_void, *const u8, *mut u32) -> i32 =
                method(obj, 41);
            let mut k = u32::MAX;
            assert_eq!(kind(obj, std::ptr::null(), &mut k), S_OK);
            assert_eq!(k, PACKAGE_KIND_GAME);
            assert_eq!(release::<Table<SLOTS>, ()>(obj.cast()), 0);
        }
    }

    #[test]
    fn the_package_is_installed_so_the_monitor_and_chunks_are_ready() {
        unsafe {
            let obj = query(&PROVIDER, &IID).expect("the package object");
            let create: unsafe extern "win64" fn(
                *mut c_void,
                *const u8,
                u32,
                *const c_void,
                u32,
                *mut c_void,
                *mut *const u64,
            ) -> i32 = method(obj, 5);
            let progress: unsafe extern "win64" fn(
                *mut c_void,
                *const u64,
                *mut InstallationProgress,
            ) = method(obj, 7);
            let mut monitor = std::ptr::null();
            assert_eq!(
                create(
                    obj,
                    std::ptr::null(),
                    0,
                    std::ptr::null(),
                    1000,
                    std::ptr::null_mut(),
                    &mut monitor
                ),
                S_OK
            );
            assert!(!monitor.is_null());
            let mut p = InstallationProgress::default();
            progress(obj, monitor, &mut p);
            assert_eq!(p.total_bytes, 1);
            assert!(p.launchable && p.completed);
            // chunks are ready and nothing needs downloading
            let availability: unsafe extern "win64" fn(
                *mut c_void,
                *const u8,
                u32,
                *const c_void,
                *mut u32,
            ) -> i32 = method(obj, 12);
            let mut avail = u32::MAX;
            assert_eq!(
                availability(obj, std::ptr::null(), 0, std::ptr::null(), &mut avail),
                S_OK
            );
            assert_eq!(avail, CHUNK_READY);
            let estimate: unsafe extern "win64" fn(
                *mut c_void,
                *const u8,
                u32,
                *const c_void,
                *mut u64,
                *mut bool,
            ) -> i32 = method(obj, 18);
            let mut size = u64::MAX;
            let mut confirm = true;
            assert_eq!(
                estimate(
                    obj,
                    std::ptr::null(),
                    0,
                    std::ptr::null(),
                    &mut size,
                    &mut confirm
                ),
                S_OK
            );
            assert_eq!(size, 0);
            assert!(!confirm);
            assert_eq!(release::<Table<SLOTS>, ()>(obj.cast()), 0);
        }
    }

    #[test]
    fn the_package_mounts_at_the_package_root() {
        unsafe {
            let obj = query(&PROVIDER, &IID).expect("the package object");
            let mut block = AsyncBlock {
                queue: std::ptr::null(),
                context: std::ptr::null_mut(),
                callback: None,
                internal: [0; 4],
            };
            let mount_begin: unsafe extern "win64" fn(
                *mut c_void,
                *const u8,
                *mut AsyncBlock,
            ) -> i32 = method(obj, 37);
            let mount_result: unsafe extern "win64" fn(
                *mut AsyncBlock,
                *mut *mut PackageMount,
            ) -> i32 = method(obj, 38);
            assert_eq!(mount_begin(obj, std::ptr::null(), &mut block), S_OK);
            assert_eq!(xasync::XAsyncGetStatus(&mut block, true), S_OK);
            let mut mount = std::ptr::null_mut();
            assert_eq!(mount_result(&mut block, &mut mount), S_OK);
            assert!(!mount.is_null());
            let size: unsafe extern "win64" fn(*mut c_void, *mut PackageMount, *mut usize) -> i32 =
                method(obj, 24);
            let path: unsafe extern "win64" fn(
                *mut c_void,
                *mut PackageMount,
                usize,
                *mut u8,
            ) -> i32 = method(obj, 25);
            let close: unsafe extern "win64" fn(*mut c_void, *mut PackageMount) = method(obj, 26);
            let mut n = 0usize;
            assert_eq!(size(obj, mount, &mut n), S_OK);
            let mut buf = vec![0xffu8; n];
            assert_eq!(path(obj, mount, n, buf.as_mut_ptr()), S_OK);
            let text = std::ffi::CStr::from_ptr(buf.as_ptr().cast())
                .to_str()
                .unwrap();
            assert_eq!(text, crate::paths::package_root().to_string_lossy());
            close(obj, mount);
            assert_eq!(release::<Table<SLOTS>, ()>(obj.cast()), 0);
        }
    }
}
