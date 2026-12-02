//! `XGame` (`XGame*`): the title id and the process-launch calls the runtime offers.
//!
//! The title id is read from the game's `MicrosoftGame.Config` ([`crate::appconfig`]), the same
//! file the console runtime answers it from. Slot order and interface id are ABI facts of the
//! GDK client's table (`refs/xcl/crates/xcl/src/hle/xgameruntime/gdk_table.rs`): slot 3
//! `XGameGetXboxTitleId`, 4 `XLaunchNewGame`, 5 `XLaunchRestartOnCrash`. A host run is a single
//! title, so the launch calls are accepted and logged (they never happen in the first title).

use std::ffi::{c_void, CStr};

use crate::com::{Guid, E_INVALIDARG};
use crate::xgameruntime::{new_object, slot_trap, table, Table, S_OK};

/// The api id the title asks the runtime for.
pub const PROVIDER: Guid = Guid::new(
    0x973a_344e,
    0x24bf,
    0x4d0f,
    [0x84, 0x57, 0x56, 0xc5, 0x34, 0x89, 0x2b, 0x29],
);
/// The interface id the shipped client asks with (also an interface id of its own).
pub const IID: Guid = Guid::new(
    0x2549_f142,
    0x6419,
    0x4a06,
    [0x97, 0xb5, 0x93, 0x1a, 0xab, 0x7c, 0x2f, 0x34],
);
static IIDS: [Guid; 2] = [PROVIDER, IID];

/// `XGameGetXboxTitleId(uint32_t* titleId)`.
///
/// # Safety
/// `out` is NULL or writable for one `u32`.
unsafe extern "win64" fn get_title_id(_: *mut c_void, out: *mut u32) -> i32 {
    if out.is_null() {
        return E_INVALIDARG;
    }
    *out = crate::appconfig::config().title_id;
    S_OK
}

/// The text of a NUL-terminated UTF-8 pointer, when it is one.
///
/// # Safety
/// `p` is NULL or a NUL-terminated string.
unsafe fn text(p: *const u8) -> String {
    if p.is_null() {
        return String::new();
    }
    CStr::from_ptr(p.cast()).to_string_lossy().into_owned()
}

/// `XLaunchNewGame(const char* exe, const char* args, void* user)`: a single-title host run
/// keeps running the title it has.
///
/// # Safety
/// The pointers are NULL or NUL-terminated strings (the user is unused).
unsafe extern "win64" fn launch_new_game(_: *mut c_void, exe: *const u8, args: *const u8) {
    eprintln!(
        "nativ64: XLaunchNewGame({}, {}): ignored, one title runs",
        text(exe),
        text(args)
    );
}

/// `XLaunchRestartOnCrash(const char* exe, const char* args, void* user)`: nothing to restart.
///
/// # Safety
/// The pointers are NULL or NUL-terminated strings (the user is unused).
unsafe extern "win64" fn launch_restart_on_crash(_: *mut c_void, exe: *const u8, args: *const u8) {
    eprintln!(
        "nativ64: XLaunchRestartOnCrash({}, {}): ignored",
        text(exe),
        text(args)
    );
}

/// A method nobody implemented: logged once with its slot, answered `E_NOTIMPL`.
extern "win64" fn unknown<const SLOT: usize>() -> i32 {
    slot_trap::<{ crate::xgameruntime::AREA_GAME }, SLOT>()
}

const SLOTS: usize = 16;
static VTBL: Table<SLOTS> = table!(SLOTS;
    get_title_id,             // 3
    launch_new_game,          // 4
    launch_restart_on_crash,  // 5
    unknown::<6>, unknown::<7>, unknown::<8>, unknown::<9>, unknown::<10>,
    unknown::<11>, unknown::<12>, unknown::<13>, unknown::<14>, unknown::<15>,
);

/// The provider's object for `QueryApiImpl`, or None for another api.
pub fn query(api: &Guid, iid: &Guid) -> Option<*mut c_void> {
    (*api == PROVIDER && IIDS.contains(iid)).then(|| new_object(&VTBL, &IIDS))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_title_id_comes_from_the_game_config() {
        let mut id = 0u32;
        // SAFETY: writable for one u32.
        assert_eq!(unsafe { get_title_id(std::ptr::null_mut(), &mut id) }, S_OK);
        // The answer is the config's id; the shipped title's MicrosoftGame.Config names
        // 7952987A, but a test process may run without one (the id is then 0).
        assert_eq!(id, crate::appconfig::config().title_id);
    }

    #[test]
    fn the_provider_answers_its_api_and_interface() {
        assert!(query(&PROVIDER, &IID).is_some());
        assert!(query(&PROVIDER, &PROVIDER).is_some());
        assert!(query(&IID, &IID).is_none());
    }
}
