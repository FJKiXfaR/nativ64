//! `XStore` offline: the run is the installed game, so the store queries that only decide
//! "may this user play it" answer with the current package's product and no purchase needed.
//!
//! The api/interface pair and the slot order are the console GDK's XStore context table as
//! listed by another loader (0dd112ac-…/b09d803c-…; slot 3 create, 4 close, 5-60 the queries).
//! Only the calls the title makes are implemented; the rest are traps that log their slot once
//! and answer `E_NOTIMPL`, so a run says which further query it wants. There is no service to
//! ask, so nothing here can be right for a title that needs a real entitlement: the result is
//! the documented "current game is owned" answer, as an offline console would give.

use std::ffi::c_void;
use std::sync::Mutex;

use crate::com::Guid;
use crate::xasync::{self, AsyncBlock};
use crate::xgameruntime::{new_object, table, Table, E_NOTIMPL, S_OK};

pub const PROVIDER: Guid = Guid::new(
    0x0dd1_12ac,
    0x7c24,
    0x448c,
    [0xb9, 0x2b, 0x39, 0x60, 0xfb, 0x5b, 0xd3, 0x0c],
);
pub const IID: Guid = Guid::new(
    0xb09d_803c,
    0x2414,
    0x4a05,
    [0x82, 0xc6, 0x66, 0xdf, 0xdc, 0x9e, 0x9a, 0x44],
);
static IIDS: [Guid; 1] = [IID];

/// The context handle: a handle is the address of this tag.
static CONTEXT: u8 = 0;
static RESULT: u8 = 0;

fn product_id() -> String {
    let c = crate::appconfig::config();
    if c.identity_name.is_empty() {
        "9N0000000000".to_string()
    } else {
        c.identity_name.clone()
    }
}

const E_INVALIDARG: i32 = 0x8007_0057u32 as i32;

fn put<T>(out: *mut T, value: T) -> i32 {
    if out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: checked non-null; the title passes room for a `T`.
    unsafe { out.write(value) };
    S_OK
}

/// Slot 3: `XStoreCreateContext(user, *context)`: one offline context, valid for the run.
unsafe extern "win64" fn create_context(
    _this: *mut c_void,
    user: *mut c_void,
    out: *mut *mut c_void,
) -> i32 {
    eprintln!("nativ64: XStoreCreateContext (user {user:p})");
    put(out, (&raw const CONTEXT).cast_mut().cast())
}

/// Slot 4: `XStoreCloseContextHandle(context)`.
unsafe extern "win64" fn close_context(_this: *mut c_void, _context: *mut c_void) {}

/// Slot 11: `XStoreQueryProductForCurrentGameAsync(context, async)`: the installed game.
unsafe extern "win64" fn query_product_for_current_game_async(
    _this: *mut c_void,
    _context: *mut c_void,
    block: *mut AsyncBlock,
) -> i32 {
    eprintln!(
        "nativ64: XStoreQueryProductForCurrentGameAsync -> {}",
        product_id()
    );
    xasync::finished(
        block,
        (&raw const RESULT).cast(),
        S_OK,
        product_id().into_bytes(),
    )
}

/// Slot 12: `XStoreQueryProductForCurrentGameResult(async, size, *id, *used)`.
unsafe extern "win64" fn query_product_for_current_game_result(
    _this: *mut c_void,
    block: *mut AsyncBlock,
    size: usize,
    buffer: *mut c_void,
    used: *mut usize,
) -> i32 {
    xasync::XAsyncGetResult(block, (&raw const RESULT).cast(), size, buffer, used)
}

/// The interface the durable-licence calls live on (its only two slots are 71 and 72).
pub const IID_DURABLES: Guid = Guid::new(
    0x2d42_fea5,
    0xe71d,
    0x4b76,
    [0x97, 0xcd, 0xc5, 0x0a, 0xfb, 0xb3, 0xae, 0x5d],
);
static DURABLES_IIDS: [Guid; 1] = [IID_DURABLES];

/// The one licence handle: a handle is the address of this tag.
static LICENSE: u8 = 0;
static LICENSE_RESULT: u8 = 0;

fn license() -> *mut c_void {
    (&raw const LICENSE).cast_mut().cast()
}

/// Slot 71 of the durables interface: `XStoreAcquireLicenseForDurablesAsync(context, storeId,
/// async)`. Offline the installed content is licensed; the result is our licence handle.
unsafe extern "win64" fn acquire_license_for_durables_async(
    _this: *mut c_void,
    _context: *mut c_void,
    _store_id: *const u8,
    block: *mut AsyncBlock,
) -> i32 {
    eprintln!("nativ64: XStoreAcquireLicenseForDurablesAsync -> licensed");
    xasync::finished(
        block,
        (&raw const LICENSE_RESULT).cast(),
        S_OK,
        (license() as usize).to_le_bytes().to_vec(),
    )
}

/// Slot 72 of the durables interface: `XStoreAcquireLicenseForDurablesResult(async, *licence)`.
unsafe extern "win64" fn acquire_license_for_durables_result(
    _this: *mut c_void,
    block: *mut AsyncBlock,
    out: *mut *mut c_void,
) -> i32 {
    xasync::XAsyncGetResult(
        block,
        (&raw const LICENSE_RESULT).cast(),
        size_of::<*mut c_void>(),
        out.cast(),
        std::ptr::null_mut(),
    )
}

/// Slot 22 of the context interface: `XStoreIsLicenseValid(context, licence)`.
unsafe extern "win64" fn is_license_valid(
    _this: *mut c_void,
    _context: *mut c_void,
    licence: *mut c_void,
) -> bool {
    licence == license()
}

/// Slot 23 of the context interface: `XStoreCloseLicenseHandle(licence)`.
unsafe extern "win64" fn close_license(_this: *mut c_void, _licence: *mut c_void) {}

/// A slot the title called that this host does not implement: logged once, `E_NOTIMPL`.
extern "win64" fn trap_body<const SLOT: usize>() -> i32 {
    static SEEN: Mutex<Option<std::collections::HashSet<usize>>> = Mutex::new(None);
    let first = SEEN
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(std::collections::HashSet::new)
        .insert(SLOT);
    if first {
        eprintln!("nativ64: unimplemented XStore method, slot {SLOT}");
    }
    E_NOTIMPL
}

const fn trap<const SLOT: usize>() -> extern "win64" fn() -> i32 {
    trap_body::<SLOT>
}

/// Slots 0-2 are `IUnknown`, 3-60 the XStore context table's methods.
const SLOTS: usize = 61;
static VTBL: Table<SLOTS> = table!(SLOTS;
    create_context,                                 // 3
    close_context,                                  // 4
    trap::<5>(),                                    // 5 associated products async
    trap::<6>(),                                    // 6 associated products result
    trap::<7>(),                                    // 7 products async
    trap::<8>(),                                    // 8 products result
    trap::<9>(),                                    // 9 entitled products async
    trap::<10>(),                                   // 10 entitled products result
    query_product_for_current_game_async,           // 11
    query_product_for_current_game_result,          // 12
    trap::<13>(), trap::<14>(),                     // 13-14 product for package
    trap::<15>(), trap::<16>(), trap::<17>(),       // 15-17 enumerate pages
    trap::<18>(), trap::<19>(),                     // 18-19 page results/close
    trap::<20>(), trap::<21>(),                     // 20-21 acquire package license
    is_license_valid,                               // 22
    close_license,                                  // 23
    trap::<24>(), trap::<25>(),                     // 24-25 can acquire store id
    trap::<26>(), trap::<27>(),                     // 26-27 can acquire package
    trap::<28>(), trap::<29>(),                     // 28-29 game license
    trap::<30>(), trap::<31>(), trap::<32>(),       // 30-32 add-on licenses
    trap::<33>(), trap::<34>(),                     // 33-34 consumable balance
    trap::<35>(), trap::<36>(),                     // 35-36 consumable fulfillment
    trap::<37>(), trap::<38>(), trap::<39>(),       // 37-39 collections id
    trap::<40>(), trap::<41>(), trap::<42>(),       // 40-42 purchase id
    trap::<43>(), trap::<44>(), trap::<45>(),       // 43-45
    trap::<46>(), trap::<47>(), trap::<48>(),       // 46-48
    trap::<49>(), trap::<50>(), trap::<51>(),       // 49-51
    trap::<52>(), trap::<53>(), trap::<54>(),       // 52-54
    trap::<55>(), trap::<56>(), trap::<57>(),       // 55-57
    trap::<58>(), trap::<59>(), trap::<60>(),       // 58-60
);

/// The durable-licence interface: slots 0-2 `IUnknown`, 71 and 72 the two methods the GDK
/// table names; the rest are traps.
const DURABLES_SLOTS: usize = 73;
static DURABLES_VTBL: Table<DURABLES_SLOTS> = table!(DURABLES_SLOTS;
    trap::<3>(), trap::<4>(), trap::<5>(), trap::<6>(), trap::<7>(), trap::<8>(), trap::<9>(),
    trap::<10>(), trap::<11>(), trap::<12>(), trap::<13>(), trap::<14>(), trap::<15>(),
    trap::<16>(), trap::<17>(), trap::<18>(), trap::<19>(), trap::<20>(), trap::<21>(),
    trap::<22>(), trap::<23>(), trap::<24>(), trap::<25>(), trap::<26>(), trap::<27>(),
    trap::<28>(), trap::<29>(), trap::<30>(), trap::<31>(), trap::<32>(), trap::<33>(),
    trap::<34>(), trap::<35>(), trap::<36>(), trap::<37>(), trap::<38>(), trap::<39>(),
    trap::<40>(), trap::<41>(), trap::<42>(), trap::<43>(), trap::<44>(), trap::<45>(),
    trap::<46>(), trap::<47>(), trap::<48>(), trap::<49>(), trap::<50>(), trap::<51>(),
    trap::<52>(), trap::<53>(), trap::<54>(), trap::<55>(), trap::<56>(), trap::<57>(),
    trap::<58>(), trap::<59>(), trap::<60>(), trap::<61>(), trap::<62>(), trap::<63>(),
    trap::<64>(), trap::<65>(), trap::<66>(), trap::<67>(), trap::<68>(), trap::<69>(),
    trap::<70>(),                                    // 70
    acquire_license_for_durables_async,              // 71
    acquire_license_for_durables_result,             // 72
);

/// The XStore provider object for `(api, interface)`.
pub fn query(api: &Guid, iid: &Guid) -> Option<*mut c_void> {
    if *api != PROVIDER {
        return None;
    }
    if *iid == IID {
        Some(new_object(&VTBL, &IIDS))
    } else if *iid == IID_DURABLES {
        Some(new_object(&DURABLES_VTBL, &DURABLES_IIDS))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_provider_answers_its_two_interfaces_only() {
        assert!(query(&PROVIDER, &IID).is_some());
        assert!(query(&PROVIDER, &IID_DURABLES).is_some());
        assert!(query(&IID, &PROVIDER).is_none());
        assert!(query(&PROVIDER, &GUID_NONE).is_none());
    }

    /// A Guid that is neither interface (all zeros is no real API id).
    const GUID_NONE: Guid = Guid::new(0, 0, 0, [0; 8]);

    #[test]
    fn a_licence_handle_is_valid_while_it_is_ours() {
        assert!(unsafe { is_license_valid(std::ptr::null_mut(), std::ptr::null_mut(), license()) });
        assert!(!unsafe {
            is_license_valid(
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        });
    }

    #[test]
    fn the_current_game_product_is_the_package_identity() {
        // the identity comes from MicrosoftGame.Config; with none the stable default is used
        let id = product_id();
        assert!(!id.is_empty());
        assert!(id.is_ascii());
    }
}
