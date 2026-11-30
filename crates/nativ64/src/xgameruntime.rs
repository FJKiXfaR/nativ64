//! `xgameruntime`: the console game runtime DLL a title loads at startup.
//!
//! The title's runtime thunk library does `LoadLibraryExW("xgameruntime.dll")`, resolves the
//! six bootstrap exports below with `GetProcAddress` and calls `InitializeApiImplEx2` with the
//! runtime version and flags. Individual runtime APIs (`XSystem*`, `XUser*`, ...) are then
//! fetched one by one through `QueryApiImpl`.
//!
//! Initialization keeps a reference count. `QueryApiImpl` serves the implemented
//! providers and refuses unknown API/interface pairs with `E_GAMERUNTIME_API_NOT_FOUND`
//! and a NULL output, logging each refused pair once. `XErrorReport` is accepted and
//! ignored. No Wine oracle exists for this module (Wine has no game runtime).

use std::collections::HashSet;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Mutex;

use crate::com::{
    add_ref, query_interface, release, ComObject, Guid, IUnknownVtbl, E_INVALIDARG, E_POINTER,
};

/// A vtable as an array of untyped slots: slots 0-2 are `IUnknown`.
#[repr(C)]
pub struct Table<const N: usize>(pub [*const (); N]);

// SAFETY: the slots are function pointers, never written.
unsafe impl<const N: usize> Sync for Table<N> {}

/// An object over a [`Table`].
pub type Obj<const N: usize> = ComObject<Table<N>, ()>;

/// A new object (one reference) answering `QueryInterface` for `iids`.
pub fn new_object<const N: usize>(table: &'static Table<N>, iids: &'static [Guid]) -> *mut c_void {
    Obj::<N>::create(table, iids, ()) as *mut c_void
}

/// `Table<$n>` with the `IUnknown` slots filled in (for an object whose payload is `$t`, `()` by
/// default), then the given methods (slot 3 on).
macro_rules! table {
    ($n:expr; $($slot:expr),* $(,)?) => {
        $crate::xgameruntime::table!($n, (); $($slot),*)
    };
    ($n:expr, $t:ty; $($slot:expr),* $(,)?) => {
        $crate::xgameruntime::Table::<$n>([
            $crate::com::query_interface::<$crate::xgameruntime::Table<$n>, $t> as *const (),
            $crate::com::add_ref::<$crate::xgameruntime::Table<$n>, $t> as *const (),
            $crate::com::release::<$crate::xgameruntime::Table<$n>, $t> as *const (),
            $($slot as *const ()),*
        ])
    };
}
pub(crate) use table;

/// Names of the areas a [`slot_trap`] can belong to.
pub const AREAS: [&str; 3] = ["user", "task queue", "game save"];
pub const AREA_USER: usize = 0;
pub const AREA_QUEUE: usize = 1;
pub const AREA_SAVE: usize = 2;

static TRAPPED: Mutex<Option<HashSet<(usize, usize)>>> = Mutex::new(None);

/// A method nobody implemented yet: logs the area and slot the first time, answers `E_NOTIMPL`.
pub extern "win64" fn slot_trap<const AREA: usize, const SLOT: usize>() -> i32 {
    let first = TRAPPED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(HashSet::new)
        .insert((AREA, SLOT));
    if first {
        eprintln!(
            "nativ64: unimplemented xgameruntime {} method, slot {SLOT} (offset {:#x})",
            AREAS[AREA],
            SLOT * 8
        );
    }
    E_NOTIMPL
}

/// Calls slot `slot` (index) of `obj` as the title does (tests).
///
/// # Safety
/// `F` is the slot's real signature.
#[cfg(test)]
pub unsafe fn method<F: Copy>(obj: *mut c_void, slot: usize) -> F {
    let table = *(obj as *const *const *const ());
    std::mem::transmute_copy(&*table.add(slot))
}

static TRACE: AtomicBool = AtomicBool::new(false);

/// Enables provider method tracing alongside the loader's import trace.
pub fn set_trace_enabled(enabled: bool) {
    TRACE.store(enabled, Ordering::Relaxed);
}

pub(crate) fn trace_enabled() -> bool {
    TRACE.load(Ordering::Relaxed)
}

pub const S_OK: i32 = 0;
pub const E_NOTIMPL: i32 = 0x8000_4001u32 as i32;

/// "API not found": what a provider the host does not offer answers.
pub const E_API_NOT_FOUND: i32 = 0x8924_010Du32 as i32;

/// The system API (`XSystem*`) as the title asks for it.
pub const API_SYSTEM: Guid = Guid::new(
    0xe349bd1a,
    0xfc20,
    0x4e40,
    [0xb9, 0x9c, 0x41, 0x78, 0xcc, 0x6b, 0x40, 0x9f],
);
pub const IID_SYSTEM: Guid = Guid::new(
    0x1861cf2e,
    0xe18b,
    0x4834,
    [0xa9, 0xf5, 0xb4, 0xa4, 0xe6, 0xef, 0xb4, 0xcf],
);
/// `E_NOT_SUFFICIENT_BUFFER`.
pub const E_BUFFER_TOO_SMALL: i32 = 0x8007_007Au32 as i32;
/// The sandbox the title is told it runs in.
pub const SANDBOX_ID: &[u8] = b"RETAIL\0";
/// What `XSystemGetConsoleId` answers on a PC and in RETAIL: the console id format (38
/// characters, the size titles reserve) filled with zeros.
pub const CONSOLE_ID: &[u8] = b"00000000.00000000.00000000.00000000.00\0";

extern "win64" fn trap<const SLOT: usize>() -> ! {
    eprintln!(
        "nativ64: unimplemented xgameruntime {} slot {SLOT}",
        guid_string(&API_SYSTEM)
    );
    // SAFETY: abort never returns.
    unsafe { libc::abort() }
}

type SystemObj = ComObject<SystemVtbl, ()>;

/// Slots 0-2 are `IUnknown`, 3 is the console id, 4 the sandbox id; the others are traps.
#[repr(C)]
struct SystemVtbl {
    unknown: IUnknownVtbl<SystemVtbl, ()>,
    console_id: unsafe extern "win64" fn(*mut SystemObj, usize, *mut u8, *mut usize) -> i32,
    sandbox_id: unsafe extern "win64" fn(*mut SystemObj, usize, *mut u8, *mut usize) -> i32,
    slot5: extern "win64" fn() -> !,
    slot6: extern "win64" fn() -> !,
    slot7: extern "win64" fn() -> !,
    slot8: extern "win64" fn() -> !,
    slot9: extern "win64" fn() -> !,
    slot10: extern "win64" fn() -> !,
    slot11: extern "win64" fn() -> !,
    slot12: extern "win64" fn() -> !,
}

/// Copies the NUL-terminated `text` into the caller's buffer, reporting the size it needs.
///
/// # Safety
/// `buffer` is NULL or valid for `size` bytes; `used` is NULL or valid.
unsafe fn write_cstr(text: &[u8], size: usize, buffer: *mut u8, used: *mut usize) -> i32 {
    if buffer.is_null() && size != 0 {
        return E_POINTER;
    }
    if !used.is_null() {
        *used = text.len();
    }
    if size < text.len() {
        return E_BUFFER_TOO_SMALL;
    }
    std::ptr::copy_nonoverlapping(text.as_ptr(), buffer, text.len());
    S_OK
}

/// `GetConsoleId(size, buffer, used)`: the console id with its terminator.
///
/// # Safety
/// `buffer` is NULL or valid for `size` bytes; `used` is NULL or valid.
unsafe extern "win64" fn console_id(
    _this: *mut SystemObj,
    size: usize,
    buffer: *mut u8,
    used: *mut usize,
) -> i32 {
    write_cstr(CONSOLE_ID, size, buffer, used)
}

/// `GetXboxLiveSandboxId(size, buffer, used)`: the id with its terminator.
///
/// # Safety
/// `buffer` is NULL or valid for `size` bytes; `used` is NULL or valid.
unsafe extern "win64" fn sandbox_id(
    _this: *mut SystemObj,
    size: usize,
    buffer: *mut u8,
    used: *mut usize,
) -> i32 {
    write_cstr(SANDBOX_ID, size, buffer, used)
}

static SYSTEM_VTBL: SystemVtbl = SystemVtbl {
    unknown: IUnknownVtbl {
        query_interface: query_interface::<SystemVtbl, ()>,
        add_ref: add_ref::<SystemVtbl, ()>,
        release: release::<SystemVtbl, ()>,
    },
    console_id,
    sandbox_id,
    slot5: trap::<5>,
    slot6: trap::<6>,
    slot7: trap::<7>,
    slot8: trap::<8>,
    slot9: trap::<9>,
    slot10: trap::<10>,
    slot11: trap::<11>,
    slot12: trap::<12>,
};
static SYSTEM_IIDS: [Guid; 1] = [IID_SYSTEM];

/// The feature probe's provider id, which is also its interface id.
pub const API_FEATURE: Guid = Guid::new(
    0x8836_fe87,
    0xedb9,
    0x4fe3,
    [0x8d, 0xad, 0x05, 0xf0, 0xd2, 0xcd, 0x5b, 0x40],
);
static FEATURE_IIDS: [Guid; 1] = [API_FEATURE];

/// `IsFeatureAvailable(feature)`: the console runtime has every feature of its list except two
/// (the numbering is the public header's; 1 and 14 and anything past 21 are absent).
extern "win64" fn is_feature_available(_this: *mut c_void, feature: u32) -> bool {
    matches!(feature, 0 | 2..=13 | 15..=21)
}

static FEATURE_VTBL: Table<4> = table!(4; is_feature_available);

/// The telemetry event provider (`XGameEventWrite`), whose id is also its interface id.
pub const API_EVENT: Guid = Guid::new(
    0xbbfb_dcc7,
    0xbfe7,
    0x409b,
    [0xa5, 0xca, 0xed, 0xf0, 0x54, 0x96, 0x0b, 0x4d],
);
static EVENT_IIDS: [Guid; 1] = [API_EVENT];

/// `XGameEventWrite(user, service config id, session id, name, dimensions, measurements)`:
/// events go nowhere, and the title is told they were written.
extern "win64" fn event_write(_this: *mut c_void) -> i32 {
    S_OK
}

static EVENT_VTBL: Table<4> = table!(4; event_write);

/// The answer to a request for an API: the system, feature, event, user and task queue APIs exist.
/// `XSystemGetAnalyticsInfo`'s result (`XSystem.h`): two `XVersion`s (four u16 each) and two
/// 64-byte NUL-terminated strings. Facts: the console's OS build 10.0.25398.0, family
/// "Windows.Xbox", form "Xbox Series X" / "Xbox Series S" (the virtual console is one).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct AnalyticsInfo {
    pub os_version: [u16; 4],
    pub hosting_os_version: [u16; 4],
    pub family: [u8; 64],
    pub form: [u8; 64],
}

const _: () = assert!(std::mem::size_of::<AnalyticsInfo>() == 144);

fn fixed64(text: &str) -> [u8; 64] {
    let mut out = [0u8; 64];
    let bytes = text.as_bytes();
    out[..bytes.len().min(63)].copy_from_slice(&bytes[..bytes.len().min(63)]);
    out
}

/// Slot 3 of the analytics interface: `XSystemGetAnalyticsInfo(*info)` (sret).
///
/// The object is handed out by `QueryApiImpl` (api/iid below), and its one method fills the
/// 144-byte structure: `this` first as for the other table objects, then the result pointer.
///
/// # Safety
/// `out` is NULL or writable for [`AnalyticsInfo`].
pub unsafe extern "win64" fn get_analytics_info(
    _this: *mut c_void,
    out: *mut AnalyticsInfo,
) -> *mut AnalyticsInfo {
    if out.is_null() {
        return out;
    }
    // SAFETY: checked non-null; the title passes room for the whole structure.
    unsafe {
        out.write(AnalyticsInfo {
            os_version: [10, 0, 25398, 0],
            hosting_os_version: [10, 0, 25398, 0],
            family: fixed64("Windows.Xbox"),
            form: fixed64(match crate::output::DEVICE_TYPE {
                6 => "Xbox Series S",
                _ => "Xbox Series X",
            }),
        })
    };
    out
}

/// The analytics api/interface (`XSystemGetAnalyticsInfo` lives on it, slot 3).
pub const API_ANALYTICS: Guid = Guid::new(
    0xb884_675d,
    0xb738,
    0x4a9c,
    [0x81, 0x5d, 0x9a, 0x9a, 0x1e, 0x0c, 0x6c, 0x9b],
);
static ANALYTICS_IIDS: [Guid; 1] = [API_ANALYTICS];
const ANALYTICS_SLOTS: usize = 4;
static ANALYTICS_VTBL: Table<ANALYTICS_SLOTS> = table!(ANALYTICS_SLOTS;
    get_analytics_info, // 3
);

/// Dispatches implemented system, feature, event, user, task queue and game save APIs.
fn query_api(api: &Guid, iid: &Guid) -> Option<*mut c_void> {
    if *api == API_SYSTEM && *iid == IID_SYSTEM {
        Some(SystemObj::create(&SYSTEM_VTBL, &SYSTEM_IIDS, ()) as *mut c_void)
    } else if *api == API_FEATURE && *iid == API_FEATURE {
        Some(new_object(&FEATURE_VTBL, &FEATURE_IIDS))
    } else if *api == API_EVENT && *iid == API_EVENT {
        Some(new_object(&EVENT_VTBL, &EVENT_IIDS))
    } else if *api == API_DISPLAY && *iid == API_DISPLAY {
        Some(DisplayObj::create(&DISPLAY_VTBL, &DISPLAY_IIDS, ()) as *mut c_void)
    } else if *api == API_GAME && *iid == IID_GAME {
        Some(GameObj::create(&GAME_VTBL, &GAME_IIDS, ()) as *mut c_void)
    } else if *api == API_PLS && *iid == IID_PLS {
        Some(PlsObj::create(&PLS_VTBL, &PLS_IIDS, ()) as *mut c_void)
    } else if *api == API_ANALYTICS && *iid == API_ANALYTICS {
        Some(new_object(&ANALYTICS_VTBL, &ANALYTICS_IIDS))
    } else if *api == API_HDR && *iid == IID_HDR {
        Some(HdrObj::create(&HDR_VTBL, &HDR_IIDS, ()) as *mut c_void)
    } else {
        crate::xuser::query(api, iid)
            .or_else(|| crate::xasync::query(api, iid))
            .or_else(|| crate::xaccessibility::query(api, iid))
            .or_else(|| crate::xgamesave::query(api, iid))
            .or_else(|| crate::xpackage::query(api, iid))
            .or_else(|| crate::xnetworking::query(api, iid))
            .or_else(|| crate::xstore::query(api, iid))
    }
}

/// The display API (`XDisplay*`): the runtime's interface for keeping the screen on during a
/// long operation and for handing a URI to the platform.
///
/// The title's GDK client library asks for it with this GUID as both api and interface and calls
/// three methods of it (reverse-engineered from the shipped `libHttpClient.GDK.dll`, which
/// `lea`s this GUID at 0x1800bd350 and calls the acquired object's vtable slots 3, 4 and 5):
///
/// * slot 3 with `(user handle, URI)` (function at 0x1800650ec),
/// * slot 4 with one out pointer, then releases the object (0x18006020c),
/// * slot 5 with one handle, then releases the object (0x180060298).
pub const API_DISPLAY: Guid = Guid::new(
    0x1b33_9674,
    0x328d,
    0x4283,
    [0xa2, 0x00, 0x31, 0x71, 0xf1, 0x8d, 0x36, 0x39],
);
static DISPLAY_IIDS: [Guid; 1] = [API_DISPLAY];

/// The deferral handle a "display timeout deferral" gets: there is nothing to defer on the host,
/// so one dummy handle is all a title can hold (and closing it does nothing).
pub const DISPLAY_DEFERRAL: usize = 1;

type DisplayObj = ComObject<DisplayVtbl, ()>;

/// `XLaunchUri(user, uri)`: the host has no shell to hand a URI to, so the call is refused.
///
/// # Safety
/// `uri` is NULL or a NUL-terminated string.
unsafe extern "win64" fn display_launch_uri(
    _this: *mut DisplayObj,
    _user: *mut c_void,
    uri: *const u8,
) -> i32 {
    let text = if uri.is_null() {
        String::new()
    } else {
        // SAFETY: as above.
        std::ffi::CStr::from_ptr(uri.cast())
            .to_string_lossy()
            .into_owned()
    };
    if first_request(API_DISPLAY, API_DISPLAY) {
        eprintln!("nativ64: XLaunchUri({text}) refused: no shell on the host");
    }
    E_NOTIMPL
}

/// `XDisplayAcquireTimeoutDeferral(out)`: a dummy handle, so a title stops asking the system to
/// keep the screen on while it loads.
///
/// # Safety
/// `out` is NULL or valid for one handle.
unsafe extern "win64" fn display_acquire(this: *mut DisplayObj, out: *mut usize) -> i32 {
    let _ = this;
    if out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: as above.
    unsafe { *out = DISPLAY_DEFERRAL };
    S_OK
}

/// `XDisplayCloseTimeoutDeferralHandle(handle)`: nothing was deferred, nothing to close.
///
/// # Safety
/// `this` is our display object (unused).
unsafe extern "win64" fn display_close(_this: *mut DisplayObj, _handle: usize) {}

/// Slots 0-2 are `IUnknown`, 3-5 are the display methods above.
#[repr(C)]
struct DisplayVtbl {
    unknown: IUnknownVtbl<DisplayVtbl, ()>,
    launch_uri: unsafe extern "win64" fn(*mut DisplayObj, *mut c_void, *const u8) -> i32,
    acquire: unsafe extern "win64" fn(*mut DisplayObj, *mut usize) -> i32,
    close: unsafe extern "win64" fn(*mut DisplayObj, usize),
}

static DISPLAY_VTBL: DisplayVtbl = DisplayVtbl {
    unknown: IUnknownVtbl {
        query_interface: query_interface::<DisplayVtbl, ()>,
        add_ref: add_ref::<DisplayVtbl, ()>,
        release: release::<DisplayVtbl, ()>,
    },
    launch_uri: display_launch_uri,
    acquire: display_acquire,
    close: display_close,
};

/// The game API (`XGame*`): the title's Xbox id and the launch calls a single-title host does not
/// take. The shipped `libHttpClient.GDK.dll` asks for it as api 973a344e-… / interface
/// 2549f142-… and calls slot 3 (the address of the pair is at 0x1800bd320, the interface at
/// 0x1800bd338 in that file); the GDK table puts `XGameGetXboxTitleId` there, with the launch
/// methods at slots 4 and 5.
pub const API_GAME: Guid = Guid::new(
    0x973a_344e,
    0x24bf,
    0x4d0f,
    [0x84, 0x57, 0x56, 0xc5, 0x34, 0x89, 0x2b, 0x29],
);
pub const IID_GAME: Guid = Guid::new(
    0x2549_f142,
    0x6419,
    0x4a06,
    [0x97, 0xb5, 0x93, 0x1a, 0xab, 0x7c, 0x2f, 0x34],
);
static GAME_IIDS: [Guid; 1] = [IID_GAME];

type GameObj = ComObject<GameVtbl, ()>;

/// `XGameGetXboxTitleId(out)`: the title id of `MicrosoftGame.Config` (0 and `S_OK` when the
/// file is not beside the executable, which is what the console runtime answers for a title
/// without one).
///
/// # Safety
/// `out` is NULL or valid for one u32.
unsafe extern "win64" fn game_title_id(_this: *mut GameObj, out: *mut u32) -> i32 {
    if out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: as above.
    unsafe { *out = crate::appconfig::config().title_id };
    S_OK
}

/// `XLaunchNewGame(exe, args, user)`: a single-title host has nothing to launch; the call
/// returns no status at all (its GDK prototype is void), so ignoring it is the whole behaviour.
///
/// # Safety
/// `exe` and `args` are NULL or NUL-terminated strings.
unsafe extern "win64" fn game_launch_new(
    _this: *mut GameObj,
    exe: *const u8,
    args: *const u8,
    _user: *mut c_void,
) {
    let text = |p: *const u8| {
        if p.is_null() {
            String::new()
        } else {
            // SAFETY: as above.
            std::ffi::CStr::from_ptr(p.cast())
                .to_string_lossy()
                .into_owned()
        }
    };
    static LOGGED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if !LOGGED.swap(true, Ordering::Relaxed) {
        eprintln!(
            "nativ64: XLaunchNewGame({}, {}) ignored: a single title runs",
            text(exe),
            text(args)
        );
    }
}

/// `XLaunchRestartOnCrash(args, reserved)`: the host restarts the title itself when wanted, so
/// the request is accepted and has no further effect.
///
/// # Safety
/// `args` is unused.
unsafe extern "win64" fn game_restart_on_crash(
    _this: *mut GameObj,
    _args: *const u8,
    _reserved: u32,
) -> i32 {
    S_OK
}

/// Slots 0-2 are `IUnknown`, 3 the title id, 4 the launch and 5 the restart request.
#[repr(C)]
struct GameVtbl {
    unknown: IUnknownVtbl<GameVtbl, ()>,
    title_id: unsafe extern "win64" fn(*mut GameObj, *mut u32) -> i32,
    launch_new: unsafe extern "win64" fn(*mut GameObj, *const u8, *const u8, *mut c_void),
    restart_on_crash: unsafe extern "win64" fn(*mut GameObj, *const u8, u32) -> i32,
}

static GAME_VTBL: GameVtbl = GameVtbl {
    unknown: IUnknownVtbl {
        query_interface: query_interface::<GameVtbl, ()>,
        add_ref: add_ref::<GameVtbl, ()>,
        release: release::<GameVtbl, ()>,
    },
    title_id: game_title_id,
    launch_new: game_launch_new,
    restart_on_crash: game_restart_on_crash,
};

/// The persistent local storage API (`XPersistentLocalStorage*`): the host folder a title may
/// keep data in across runs, and its quota. The shipped client asks for api
/// f4faf4d4-… / interface 41a4e10c-… and calls slots 3-8 (the GDK table names them: path size,
/// path, space info, the two async space-prompt calls and a drive mount).
pub const API_PLS: Guid = Guid::new(
    0xf4fa_f4d4,
    0x2d04,
    0x4fce,
    [0xb3, 0xe0, 0x47, 0x4a, 0x71, 0x3a, 0x3e, 0x84],
);
pub const IID_PLS: Guid = Guid::new(
    0x41a4_e10c,
    0x5a7e,
    0x41d9,
    [0x8c, 0x37, 0x37, 0xbd, 0xe6, 0x2a, 0x07, 0xd6],
);
static PLS_IIDS: [Guid; 1] = [IID_PLS];

/// `XPersistentLocalStorageSpaceInfo` (`XPersistentLocalStorage.h`, four u64 fields in this
/// order): the host's free bytes bounded by the quota still unused, the used and quota bytes.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlsSpaceInfo {
    pub available_free_bytes: u64,
    pub total_free_bytes: u64,
    pub used_bytes: u64,
    pub total_bytes: u64,
}

type PlsObj = ComObject<PlsVtbl, ()>;

fn pls_path() -> String {
    crate::appconfig::pls_dir().to_string_lossy().into_owned()
}

/// `XPersistentLocalStorageGetPathSize(out)`: the path's length including its terminator.
///
/// # Safety
/// `out` is NULL or valid for one usize.
unsafe extern "win64" fn pls_path_size(_this: *mut PlsObj, out: *mut usize) -> i32 {
    if out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: as above.
    unsafe { *out = pls_path().len() + 1 };
    S_OK
}

/// `XPersistentLocalStorageGetPath(size, buffer, used)`: the path as a C string.
///
/// # Safety
/// `buffer` is NULL or valid for `size` bytes; `used` is NULL or valid.
unsafe extern "win64" fn pls_path_at(
    _this: *mut PlsObj,
    size: usize,
    buffer: *mut u8,
    used: *mut usize,
) -> i32 {
    let mut path = pls_path().into_bytes();
    path.push(0);
    // SAFETY: as above.
    unsafe { write_cstr(&path, size, buffer, used) }
}

/// `XPersistentLocalStorageGetSpaceInfo(out)`: host free space bounded by the title's quota.
///
/// # Safety
/// `out` is NULL or valid for one `PlsSpaceInfo`.
unsafe extern "win64" fn pls_space_info(_this: *mut PlsObj, out: *mut PlsSpaceInfo) -> i32 {
    if out.is_null() {
        return E_INVALIDARG;
    }
    let quota = crate::appconfig::config().pls_quota;
    let dir = crate::appconfig::pls_dir();
    let used = crate::appconfig::used_bytes(&dir);
    let (avail, total) = crate::appconfig::free_space(&dir);
    let remaining = quota.saturating_sub(used);
    // A host that cannot tell leaves the remaining quota as the free figure, as the storage
    // APIs do when the file system query fails.
    let (avail, total) = if total == 0 {
        (quota, quota)
    } else {
        (avail, total)
    };
    let info = PlsSpaceInfo {
        available_free_bytes: avail.min(remaining),
        total_free_bytes: total.min(remaining),
        used_bytes: used,
        total_bytes: quota,
    };
    // SAFETY: as above.
    unsafe { *out = info };
    S_OK
}

/// `XPersistentLocalStoragePromptUserForSpaceAsync`: there is no prompt to show and no way for a
/// title to ask the host for more quota; refused, and the caller keeps its current space.
///
/// # Safety
/// Unused (the async block is not touched).
unsafe extern "win64" fn pls_prompt_async(
    _this: *mut PlsObj,
    _bytes: u64,
    _block: *mut c_void,
) -> i32 {
    E_NOTIMPL
}

/// `XPersistentLocalStoragePromptUserForSpaceResult`: nothing was prompted.
///
/// # Safety
/// Unused (the async block is not touched).
unsafe extern "win64" fn pls_prompt_result(_this: *mut PlsObj, _block: *mut c_void) -> i32 {
    E_NOTIMPL
}

/// Slots 0-2 are `IUnknown`, then the methods the GDK table puts at slots 3-7.
#[repr(C)]
struct PlsVtbl {
    unknown: IUnknownVtbl<PlsVtbl, ()>,
    path_size: unsafe extern "win64" fn(*mut PlsObj, *mut usize) -> i32,
    path: unsafe extern "win64" fn(*mut PlsObj, usize, *mut u8, *mut usize) -> i32,
    space_info: unsafe extern "win64" fn(*mut PlsObj, *mut PlsSpaceInfo) -> i32,
    prompt_async: unsafe extern "win64" fn(*mut PlsObj, u64, *mut c_void) -> i32,
    prompt_result: unsafe extern "win64" fn(*mut PlsObj, *mut c_void) -> i32,
}

static PLS_VTBL: PlsVtbl = PlsVtbl {
    unknown: IUnknownVtbl {
        query_interface: query_interface::<PlsVtbl, ()>,
        add_ref: add_ref::<PlsVtbl, ()>,
        release: release::<PlsVtbl, ()>,
    },
    path_size: pls_path_size,
    path: pls_path_at,
    space_info: pls_space_info,
    prompt_async: pls_prompt_async,
    prompt_result: pls_prompt_result,
};

/// The HDR display API: a second XDisplay interface (`XDisplayTryEnableHdrMode`). The shipped
/// client asks for api 03f0fe74-… / interface 35f07670-… (in libHttpClient.GDK.dll the pair is
/// at 0x1800bd290/0x1800bd2a8) and calls slot 4 with a mode in edx and an out result in r8; the
/// GDK table names it and nothing else.
pub const API_HDR: Guid = Guid::new(
    0x03f0_fe74,
    0xfdd9,
    0x4e5c,
    [0xb6, 0x30, 0xf9, 0x33, 0x9c, 0x47, 0xac, 0xc5],
);
pub const IID_HDR: Guid = Guid::new(
    0x35f0_7670,
    0x706e,
    0x4bfb,
    [0x94, 0x76, 0x09, 0x07, 0x98, 0xc5, 0xeb, 0xf3],
);
static HDR_IIDS: [Guid; 1] = [IID_HDR];

/// `XDisplayHdrMode`: `Automatic` (0), `Enable` (1), `Disable` (2) (`XDisplay.h`).
type HdrObj = ComObject<HdrVtbl, ()>;

/// Slots the GDK table does not name are traps (the title does not call them).
extern "win64" fn hdr_trap<const SLOT: usize>() -> i32 {
    static SEEN_TRAPS: Mutex<Option<HashSet<usize>>> = Mutex::new(None);
    let first = SEEN_TRAPS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(HashSet::new)
        .insert(SLOT);
    if first {
        eprintln!("nativ64: unimplemented XDisplay HDR method, slot {SLOT}");
    }
    E_NOTIMPL
}

/// `XDisplayTryEnableHdrMode(mode, out)`: the host presents SDR, so every mode leaves the display
/// in `XDisplayHdrModeResult_Disabled` (0) and the call succeeds; the title keeps rendering SDR
/// without retrying an HDR mode the display cannot take.
///
/// # Safety
/// `out` is NULL or valid for one u32 result.
unsafe extern "win64" fn hdr_try_enable(_this: *mut HdrObj, _mode: u32, out: *mut u32) -> i32 {
    if out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: as above.
    unsafe { *out = 0 };
    S_OK
}

/// Slots 0-2 are `IUnknown`, 3 an unnamed method, 4 the HDR try, 5+ unnamed.
#[repr(C)]
struct HdrVtbl {
    unknown: IUnknownVtbl<HdrVtbl, ()>,
    slot3: extern "win64" fn() -> i32,
    try_enable: unsafe extern "win64" fn(*mut HdrObj, u32, *mut u32) -> i32,
    slot5: extern "win64" fn() -> i32,
}

static HDR_VTBL: HdrVtbl = HdrVtbl {
    unknown: IUnknownVtbl {
        query_interface: query_interface::<HdrVtbl, ()>,
        add_ref: add_ref::<HdrVtbl, ()>,
        release: release::<HdrVtbl, ()>,
    },
    slot3: hdr_trap::<3>,
    try_enable: hdr_try_enable,
    slot5: hdr_trap::<5>,
};

static SEEN: Mutex<Option<HashSet<(Guid, Guid)>>> = Mutex::new(None);

fn guid_string(g: &Guid) -> String {
    format!(
        "{:08x}-{:04x}-{:04x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        g.data1,
        g.data2,
        g.data3,
        g.data4[0],
        g.data4[1],
        g.data4[2],
        g.data4[3],
        g.data4[4],
        g.data4[5],
        g.data4[6],
        g.data4[7]
    )
}

/// Records a (api, interface) request; true the first time the pair is seen.
fn first_request(api: Guid, iid: Guid) -> bool {
    SEEN.lock()
        .unwrap()
        .get_or_insert_with(HashSet::new)
        .insert((api, iid))
}

static INIT_COUNT: AtomicU32 = AtomicU32::new(0);

/// Number of active `InitializeApiImpl*` calls (not yet balanced by `UninitializeApiImpl`).
pub fn init_count() -> u32 {
    INIT_COUNT.load(Ordering::SeqCst)
}

fn initialize() -> i32 {
    INIT_COUNT.fetch_add(1, Ordering::SeqCst);
    S_OK
}

win32! {
    module "xgameruntime";
    // Also serve direct imports; the linked GDK thunk instead reads OEM\ConsoleMode.
    Native fn XSystemGetDeviceType() -> u32 {
        crate::output::DEVICE_TYPE
    }
    // (api GUID, interface GUID, out object): only known interface layouts are served.
    Native fn QueryApiImpl(api: *const Guid, iid: *const Guid, out: *mut *mut c_void) -> i32 {
        if !out.is_null() {
            *out = std::ptr::null_mut();
        }
        if api.is_null() || iid.is_null() {
            return E_API_NOT_FOUND;
        }
        if let Some(obj) = query_api(&*api, &*iid) {
            if !out.is_null() {
                *out = obj;
                return S_OK;
            }
            release(obj as *mut SystemObj);
            return E_INVALIDARG;
        }
        if first_request(*api, *iid) {
            eprintln!(
                "nativ64: xgameruntime api {} interface {} refused",
                guid_string(&*api),
                guid_string(&*iid)
            );
        }
        E_API_NOT_FOUND
    }
    // Pre-versioned entry: (major, minor).
    Native fn InitializeApiImpl(_major: u32, _minor: u32) -> i32 {
        initialize()
    }
    Native fn InitializeApiImplEx(_version: u64, _api: u64, _flags: u32) -> i32 {
        initialize()
    }
    // `out` receives the runtime's internal context handle when not NULL.
    Native fn InitializeApiImplEx2(_version: u64, _api: u64, _flags: u32,
                                   out: *mut *const c_void) -> i32 {
        if !out.is_null() {
            *out = std::ptr::null();
        }
        initialize()
    }
    Native fn UninitializeApiImpl() -> i32 {
        let _ = INIT_COUNT.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1));
        S_OK
    }
    // (hresult, message): diagnostics only.
    Native fn XErrorReport(_hr: i32, _msg: *const c_void) -> i32 {
        S_OK
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lookup;

    #[test]
    fn bootstrap_exports_are_resolvable_by_file_name() {
        for n in [
            "QueryApiImpl",
            "InitializeApiImpl",
            "InitializeApiImplEx",
            "InitializeApiImplEx2",
            "UninitializeApiImpl",
            "XErrorReport",
            "XSystemGetDeviceType",
        ] {
            assert!(lookup("xgameruntime.dll", n).is_some(), "{n}");
        }
    }

    #[test]
    fn device_type_is_the_lower_tier_current_generation_console() {
        let e = lookup("xgameruntime.dll", "XSystemGetDeviceType").unwrap();
        let f: unsafe extern "win64" fn() -> u32 = unsafe { std::mem::transmute(e.addr) };
        assert_eq!(unsafe { f() }, 6);
    }

    #[test]
    fn guid_text_and_first_request() {
        let g = Guid::new(
            0x073b7dcb,
            0x1fcf,
            0x4030,
            [0x94, 0xbe, 0xe3, 0xc9, 0xeb, 0x62, 0x34, 0x28],
        );
        assert_eq!(guid_string(&g), "073b7dcb-1fcf-4030-94be-e3c9eb623428");
        let h = Guid::new(9, 9, 9, [9; 8]);
        assert!(first_request(g, h));
        assert!(!first_request(g, h));
    }

    #[test]
    fn feature_probe_lists_the_console_features() {
        unsafe {
            let mut obj = std::ptr::null_mut();
            assert_eq!(QueryApiImpl(&API_FEATURE, &API_FEATURE, &mut obj), S_OK);
            let probe: extern "win64" fn(*mut c_void, u32) -> bool = method(obj, 3);
            for f in 0..=22 {
                assert_eq!(probe(obj, f), f != 1 && f != 14 && f != 22, "feature {f}");
            }
            assert!(!probe(obj, u32::MAX));
        }
    }

    #[test]
    fn event_writes_succeed_and_go_nowhere() {
        unsafe {
            let mut obj = std::ptr::null_mut();
            assert_eq!(QueryApiImpl(&API_EVENT, &API_EVENT, &mut obj), S_OK);
            let write: extern "win64" fn(*mut c_void) -> i32 = method(obj, 3);
            assert_eq!(write(obj), S_OK);
        }
    }

    #[test]
    fn display_api_defers_the_screen_timeout() {
        unsafe {
            let mut obj = std::ptr::null_mut();
            assert_eq!(QueryApiImpl(&API_DISPLAY, &API_DISPLAY, &mut obj), S_OK);
            assert!(!obj.is_null());
            let o = obj as *mut DisplayObj;
            // Slot 4 is XDisplayAcquireTimeoutDeferral(out): a handle for the title.
            let acquire: unsafe extern "win64" fn(*mut DisplayObj, *mut usize) -> i32 =
                method(obj, 4);
            let mut handle = 0usize;
            assert_eq!(acquire(o, &mut handle), S_OK);
            assert_eq!(handle, DISPLAY_DEFERRAL);
            assert_eq!(acquire(o, std::ptr::null_mut()), E_INVALIDARG);
            // Slot 5 is XDisplayCloseTimeoutDeferralHandle(handle): closing cannot fail.
            let close: unsafe extern "win64" fn(*mut DisplayObj, usize) = method(obj, 5);
            close(o, handle);
            // Slot 3 is XLaunchUri(user, uri): refused, the host has no shell.
            let launch: unsafe extern "win64" fn(*mut DisplayObj, *mut c_void, *const u8) -> i32 =
                method(obj, 3);
            let uri = b"https://example.invalid/\0";
            assert_eq!(launch(o, std::ptr::null_mut(), uri.as_ptr()), E_NOTIMPL);
            assert_eq!(launch(o, std::ptr::null_mut(), std::ptr::null()), E_NOTIMPL);
            // IUnknown answers, and the object releases like the shipped client expects.
            assert_eq!(release(o), 0);
            // The interface GUID has to match the api GUID, as the client asks for it.
            assert_eq!(
                QueryApiImpl(&API_DISPLAY, &API_FEATURE, &mut obj),
                E_API_NOT_FOUND
            );
        }
    }

    #[test]
    fn game_api_gives_the_title_id_and_ignores_launching() {
        unsafe {
            let mut obj = std::ptr::null_mut();
            assert_eq!(QueryApiImpl(&API_GAME, &IID_GAME, &mut obj), S_OK);
            let o = obj as *mut GameObj;
            let id: unsafe extern "win64" fn(*mut GameObj, *mut u32) -> i32 = method(obj, 3);
            let mut title = 0u32;
            assert_eq!(id(o, &mut title), S_OK);
            // the tests have no MicrosoftGame.Config beside the process: the documented 0
            assert_eq!(title, crate::appconfig::config().title_id);
            assert_eq!(id(o, std::ptr::null_mut()), E_INVALIDARG);
            let launch: unsafe extern "win64" fn(*mut GameObj, *const u8, *const u8, *mut c_void) =
                method(obj, 4);
            launch(o, std::ptr::null(), std::ptr::null(), std::ptr::null_mut());
            let restart: unsafe extern "win64" fn(*mut GameObj, *const u8, u32) -> i32 =
                method(obj, 5);
            assert_eq!(restart(o, std::ptr::null(), 0), S_OK);
            assert_eq!(release(o), 0);
            // an interface GUID that is not the GDK's is refused
            assert_eq!(
                QueryApiImpl(&API_GAME, &API_GAME, &mut obj),
                E_API_NOT_FOUND
            );
        }
    }

    #[test]
    fn persistent_local_storage_reports_path_and_quota() {
        unsafe {
            let mut obj = std::ptr::null_mut();
            assert_eq!(QueryApiImpl(&API_PLS, &IID_PLS, &mut obj), S_OK);
            let o = obj as *mut PlsObj;
            let size: unsafe extern "win64" fn(*mut PlsObj, *mut usize) -> i32 = method(obj, 3);
            let path: unsafe extern "win64" fn(*mut PlsObj, usize, *mut u8, *mut usize) -> i32 =
                method(obj, 4);
            let mut needed = 0usize;
            assert_eq!(size(o, &mut needed), S_OK);
            let expected = crate::appconfig::pls_dir().to_string_lossy().into_owned();
            assert_eq!(needed, expected.len() + 1);
            let mut buf = vec![0xffu8; needed];
            let mut used = 0usize;
            assert_eq!(path(o, needed, buf.as_mut_ptr(), &mut used), S_OK);
            assert_eq!(used, needed);
            assert_eq!(&buf[..needed - 1], expected.as_bytes());
            assert_eq!(buf[needed - 1], 0);
            // a short buffer reports the needed size and writes nothing
            let mut small = [0xffu8; 4];
            assert_eq!(
                path(o, 4, small.as_mut_ptr(), &mut used),
                E_BUFFER_TOO_SMALL
            );
            assert_eq!(used, needed);
            assert_eq!(small, [0xff; 4]);
            assert_eq!(path(o, 4, std::ptr::null_mut(), &mut used), E_POINTER);
            // the space info is bounded by the configured quota
            let space: unsafe extern "win64" fn(*mut PlsObj, *mut PlsSpaceInfo) -> i32 =
                method(obj, 5);
            let mut info = PlsSpaceInfo {
                available_free_bytes: 0,
                total_free_bytes: 0,
                used_bytes: 0,
                total_bytes: 0,
            };
            assert_eq!(space(o, &mut info), S_OK);
            assert_eq!(info.total_bytes, crate::appconfig::config().pls_quota);
            assert!(info.available_free_bytes <= info.total_bytes);
            assert!(info.total_free_bytes <= info.total_bytes);
            assert_eq!(space(o, std::ptr::null_mut()), E_INVALIDARG);
            // no prompt can be shown
            let prompt: unsafe extern "win64" fn(*mut PlsObj, u64, *mut c_void) -> i32 =
                method(obj, 6);
            assert_eq!(prompt(o, 1 << 30, std::ptr::null_mut()), E_NOTIMPL);
            let result: unsafe extern "win64" fn(*mut PlsObj, *mut c_void) -> i32 = method(obj, 7);
            assert_eq!(result(o, std::ptr::null_mut()), E_NOTIMPL);
            assert_eq!(release(o), 0);
        }
    }

    #[test]
    fn hdr_mode_stays_disabled_on_an_sdr_host() {
        unsafe {
            let mut obj = std::ptr::null_mut();
            assert_eq!(QueryApiImpl(&API_HDR, &IID_HDR, &mut obj), S_OK);
            let o = obj as *mut HdrObj;
            let try_enable: unsafe extern "win64" fn(*mut HdrObj, u32, *mut u32) -> i32 =
                method(obj, 4);
            for mode in 0..=2u32 {
                let mut result = 0xffff_ffffu32;
                assert_eq!(try_enable(o, mode, &mut result), S_OK, "mode {mode}");
                // XDisplayHdrModeResult_Disabled
                assert_eq!(result, 0);
            }
            assert_eq!(try_enable(o, 1, std::ptr::null_mut()), E_INVALIDARG);
            assert_eq!(release(o), 0);
        }
    }

    #[test]
    fn console_id_slot_checks_its_buffer() {
        unsafe {
            let mut obj = std::ptr::null_mut();
            assert_eq!(QueryApiImpl(&API_SYSTEM, &IID_SYSTEM, &mut obj), S_OK);
            let o = obj as *mut SystemObj;
            // Slot 3 is XSystemGetConsoleId: 38 characters plus the terminator, the size titles
            // allocate (XSystemConsoleIdBytes = 39).
            assert_eq!(CONSOLE_ID.len(), 39);
            let get_console: unsafe extern "win64" fn(
                *mut SystemObj,
                usize,
                *mut u8,
                *mut usize,
            ) -> i32 = method(o.cast(), 3);
            let mut id = [0xffu8; 39];
            let mut used = 0usize;
            assert_eq!(get_console(o, 39, id.as_mut_ptr(), &mut used), S_OK);
            assert_eq!(used, 39);
            assert_eq!(&id[..38], b"00000000.00000000.00000000.00000000.00");
            assert_eq!(id[38], 0);
            let mut small = [0xffu8; 8];
            assert_eq!(
                get_console(o, 8, small.as_mut_ptr(), &mut used),
                E_BUFFER_TOO_SMALL
            );
            assert_eq!(used, 39);
            assert_eq!(small, [0xff; 8]);
            assert_eq!(
                get_console(o, 8, std::ptr::null_mut(), &mut used),
                E_POINTER
            );
            assert_eq!(release(o), 0);
        }
    }

    #[test]
    fn system_api_gives_the_sandbox_id() {
        unsafe {
            let mut obj = std::ptr::null_mut();
            assert_eq!(QueryApiImpl(&API_SYSTEM, &IID_SYSTEM, &mut obj), S_OK);
            let o = obj as *mut SystemObj;
            let mut buf = [0xffu8; 16];
            let mut used = 0usize;
            assert_eq!(sandbox_id(o, 16, buf.as_mut_ptr(), &mut used), S_OK);
            assert_eq!(used, 7);
            assert_eq!(&buf[..7], b"RETAIL\0");
            // Too small a buffer: error, the needed size is reported, nothing written.
            let mut small = [0xffu8; 4];
            assert_eq!(
                sandbox_id(o, 4, small.as_mut_ptr(), &mut used),
                E_BUFFER_TOO_SMALL
            );
            assert_eq!(used, 7);
            assert_eq!(small, [0xff; 4]);
            assert_eq!(sandbox_id(o, 4, std::ptr::null_mut(), &mut used), E_POINTER);
            let mut id = [0xffu8; 64];
            assert_eq!(console_id(o, 64, id.as_mut_ptr(), &mut used), S_OK);
            assert_eq!(used, 39);
            assert_eq!(&id[..39], CONSOLE_ID);
            assert_eq!(
                console_id(o, 8, id.as_mut_ptr(), &mut used),
                E_BUFFER_TOO_SMALL
            );
            assert_eq!(used, 39);
            assert_eq!(release(o), 0);
            // The interface GUID must match too.
            assert_eq!(
                QueryApiImpl(&API_SYSTEM, &API_SYSTEM, &mut obj),
                E_API_NOT_FOUND
            );
            assert!(obj.is_null());
        }
    }

    #[test]
    fn user_and_task_queue_apis_are_served() {
        use crate::{xasync, xuser};
        unsafe {
            for (api, iid) in [
                (xuser::PROVIDER, xuser::IID),
                (xuser::PROVIDER, xuser::GAMERTAG_IID),
                (xasync::PROVIDER, xasync::PROVIDER),
            ] {
                let mut obj = std::ptr::null_mut();
                assert_eq!(QueryApiImpl(&api, &iid, &mut obj), S_OK);
                assert!(!obj.is_null());
                assert_eq!(release(obj as *mut SystemObj), 0);
            }
            // XAsyncBegin (task queue slot 6) refuses a null block.
            let mut q = std::ptr::null_mut();
            QueryApiImpl(&xasync::PROVIDER, &xasync::PROVIDER, &mut q);
            let begin: unsafe extern "win64" fn(
                *mut c_void,
                *mut c_void,
                *const c_void,
                *const u8,
                usize,
            ) -> i32 = method(q, 6);
            assert!(
                begin(
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null(),
                    std::ptr::null(),
                    0,
                ) < 0
            );
            let mut obj = std::ptr::null_mut();
            assert_eq!(
                QueryApiImpl(&xuser::PROVIDER, &xasync::PROVIDER, &mut obj),
                E_API_NOT_FOUND
            );
            assert!(obj.is_null());
        }
    }

    #[test]
    fn init_and_uninit_balance() {
        unsafe {
            let base = init_count();
            let mut out = std::ptr::dangling::<c_void>();
            assert_eq!(InitializeApiImplEx2(1, 2, 6, &mut out), S_OK);
            assert!(out.is_null());
            assert_eq!(InitializeApiImplEx(1, 2, 6), S_OK);
            assert_eq!(init_count(), base + 2);
            assert_eq!(UninitializeApiImpl(), S_OK);
            assert_eq!(UninitializeApiImpl(), S_OK);
            assert_eq!(init_count(), base);
            let g = Guid::new(1, 2, 3, [4; 8]);
            let mut obj = std::ptr::dangling_mut::<c_void>();
            assert_eq!(QueryApiImpl(&g, &g, &mut obj), E_API_NOT_FOUND);
            assert!(obj.is_null());
            assert_eq!(
                QueryApiImpl(std::ptr::null(), &g, &mut obj),
                E_API_NOT_FOUND
            );
        }
    }
    #[test]
    fn the_analytics_info_is_the_console_identity() {
        let mut info = std::mem::MaybeUninit::<AnalyticsInfo>::zeroed();
        let out = unsafe { get_analytics_info(std::ptr::null_mut(), info.as_mut_ptr()) };
        assert_eq!(out, info.as_mut_ptr());
        // SAFETY: filled by the call above.
        let info = unsafe { info.assume_init() };
        assert_eq!(info.os_version, [10, 0, 25398, 0]);
        assert_eq!(&info.family[..11], b"Windows.Xbo");
        assert!(info.form.starts_with(b"Xbox Series "));
        assert_eq!(std::mem::size_of::<AnalyticsInfo>(), 144);
    }
}
