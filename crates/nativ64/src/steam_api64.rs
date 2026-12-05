//! `steam_api64`: an offline Steamworks client, for a title that wants the Steam API but runs
//! without a Steam client (no network, no overlay, no account).
//!
//! The flat API answers as a client that is running and signed in as one fixed local account:
//! `SteamAPI_Init` succeeds, `RestartAppIfNecessary` says the title was started by Steam, the
//! interface getters (`SteamAPI_SteamUser_v023`...) return a valid zeroed object, and
//! `GetSteamID` returns the account, and the name, language and country getters return text. Every other function the title resolves with
//! `GetProcAddress` (see [`fallback`]) is a no-op returning 0, which every Steamworks call reads
//! as "nothing": false, no result, empty list, null string. Callbacks never fire.

use std::ffi::c_void;

/// The fixed local account: an individual, public-universe account with id 1.
const LOCAL_STEAM_ID: u64 = 0x0110_0001_0000_0001;

/// What an interface getter returns: an object no one reads (the flat API takes it as a handle).
static INTERFACE: [u64; 8] = [0; 8];

crate::win32! {
    module "steam_api64";
    Native fn SteamAPI_Init() -> u8 { 1 }
    Native fn SteamAPI_InitSafe() -> u8 { 1 }
    // `ESteamAPIInitResult`: k_ESteamAPIInitResult_OK.
    Native fn SteamAPI_InitFlat(_err: *mut c_void) -> i32 { 0 }
    Native fn SteamInternal_SteamAPI_Init(_versions: *const u8, _err: *mut c_void) -> i32 { 0 }
    Native fn SteamAPI_IsSteamRunning() -> u8 { 1 }
    // Handles are non-zero when valid.
    Native fn SteamAPI_GetHSteamPipe() -> i32 { 1 }
    Native fn SteamAPI_GetHSteamUser() -> i32 { 1 }
    Native fn SteamAPI_RestartAppIfNecessary(_app: u32) -> u8 { 0 }
    Native fn SteamAPI_Shutdown() {}
    Native fn SteamAPI_RunCallbacks() {}
    Native fn SteamAPI_ISteamUser_BLoggedOn(_this: *const c_void) -> u8 { 1 }
    Native fn SteamAPI_ISteamUser_GetSteamID(_this: *const c_void) -> u64 { LOCAL_STEAM_ID }
    // Strings are never null: a title reads them without a check.
    Native fn SteamAPI_ISteamFriends_GetPersonaName(_this: *const c_void) -> *const u8 {
        c"Player".as_ptr().cast()
    }
    Native fn SteamAPI_ISteamFriends_GetFriendPersonaName(_this: *const c_void, _id: u64) -> *const u8 {
        c"Player".as_ptr().cast()
    }
    Native fn SteamAPI_ISteamApps_GetCurrentGameLanguage(_this: *const c_void) -> *const u8 {
        c"english".as_ptr().cast()
    }
    Native fn SteamAPI_ISteamApps_GetAvailableGameLanguages(_this: *const c_void) -> *const u8 {
        c"english".as_ptr().cast()
    }
    Native fn SteamAPI_ISteamUtils_GetIPCountry(_this: *const c_void) -> *const u8 {
        c"US".as_ptr().cast()
    }
}

/// Any function: nothing happened, 0.
#[inline(never)]
unsafe extern "win64" fn nothing() -> usize {
    0
}

/// An interface getter such as `SteamAPI_SteamUser_v023`.
#[inline(never)]
unsafe extern "win64" fn interface() -> *const u64 {
    INTERFACE.as_ptr()
}

/// Whether `name` returns an interface object: `SteamAPI_SteamUser_v023`-style getters, the
/// client factory and the client's `GetISteam*` accessors.
fn returns_interface(name: &str) -> bool {
    let versioned = name
        .strip_prefix("SteamAPI_Steam")
        .is_some_and(|rest| rest.contains("_v") && !rest.contains("ISteam"));
    versioned
        || name.starts_with("SteamInternal_CreateInterface")
        || name.starts_with("SteamInternal_FindOrCreate")
        || name.starts_with("SteamAPI_ISteamClient_GetISteam")
}

/// The address `GetProcAddress` answers for a `steam_api64` function nativ64 does not list.
pub fn fallback(name: &str) -> usize {
    if returns_interface(name) {
        interface as *const () as usize
    } else {
        nothing as *const () as usize
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn init_succeeds_and_the_account_is_fixed() {
        unsafe {
            assert_eq!(SteamAPI_Init(), 1);
            assert_eq!(SteamAPI_RestartAppIfNecessary(480), 0);
            assert_eq!(
                SteamAPI_ISteamUser_GetSteamID(std::ptr::null()),
                LOCAL_STEAM_ID
            );
        }
    }

    #[test]
    fn unlisted_functions_do_nothing_and_getters_return_an_object() {
        let f: unsafe extern "win64" fn() -> usize =
            unsafe { std::mem::transmute(fallback("SteamAPI_ISteamUserStats_GetStatInt32")) };
        assert_eq!(unsafe { f() }, 0);
        let g: unsafe extern "win64" fn() -> *const u64 =
            unsafe { std::mem::transmute(fallback("SteamAPI_SteamUser_v023")) };
        assert!(!unsafe { g() }.is_null());
        assert_eq!(
            fallback("SteamAPI_ISteamUser_GetSteamID_x"),
            fallback("anything")
        );
    }

    #[test]
    fn module_is_registered() {
        assert!(crate::lookup("steam_api64.dll", "SteamAPI_Init").is_some());
    }
}
