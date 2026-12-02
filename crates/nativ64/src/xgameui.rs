//! `XGameUi`: the system dialogs a title opens (a profile card, text entry).
//!
//! The api and interface ids are the console GDK table's, as another loader's table shows
//! (`refs/VIctory-NVIDIA-zxoxz`, `victory-hle/modules/xgameui.rs`): the provider `dfcd4649` and
//! the 2026 interface `eaf669df`. The title calls the profile card at slots 0x38/0x40 and the
//! text entry at 0x88-0x98 (indices 7, 8 and 17-19).
//!
//! A profile card has nothing to show, so it completes at once with no result. A text entry
//! would need a host dialog; a host run has none, so it completes as cancelled (`E_ABORT`),
//! which the title treats as "the player cancelled" and goes on. The message and error dialogs
//! are left unimplemented (nothing to show).

use std::ffi::c_void;

use crate::com::{Guid, E_INVALIDARG};
use crate::xasync::{self, AsyncBlock};
use crate::xgameruntime::{new_object, slot_trap, table, Table, S_OK};

pub const PROVIDER: Guid = Guid::new(
    0xdfcd_4649,
    0x4ff8,
    0x4043,
    [0xba, 0x07, 0x35, 0xd6, 0x07, 0xdf, 0x98, 0xb0],
);
/// The interface the title (2026) asks with; the slots take the public API's arguments.
pub const IID_2026: Guid = Guid::new(
    0xeaf6_69df,
    0x5542,
    0x4590,
    [0x99, 0xa3, 0x8d, 0xc0, 0x61, 0xf8, 0x37, 0xcc],
);
static IIDS: [Guid; 2] = [PROVIDER, IID_2026];

/// The async result identities (distinct addresses, one per operation).
static PROFILE: u8 = 0;
static TEXT: u8 = 0;

/// `XGameUiShowProfileCardAsync(block, user, xuid)`: nothing to show, so done at once.
///
/// # Safety
/// `block` is NULL or a valid async block.
unsafe extern "win64" fn profile_card_async(
    _: *mut c_void,
    block: *mut AsyncBlock,
    _user: *const c_void,
    xuid: u64,
) -> i32 {
    if block.is_null() {
        return E_INVALIDARG;
    }
    eprintln!("nativ64: profile card for {xuid:#x}: nothing to show");
    xasync::finished(block, (&raw const PROFILE).cast(), S_OK, Vec::new())
}

/// `XGameUiShowProfileCardResult(block)`: no result data.
///
/// # Safety
/// `block` is NULL or a completed async block.
unsafe extern "win64" fn profile_card_result(_: *mut c_void, block: *mut AsyncBlock) -> i32 {
    xasync::XAsyncGetResult(
        block,
        (&raw const PROFILE).cast(),
        0,
        std::ptr::null_mut(),
        std::ptr::null_mut(),
    )
}

/// The text the title asked for, from a NUL-terminated UTF-8 pointer.
///
/// # Safety
/// `p` is NULL or NUL-terminated.
unsafe fn text(p: *const u8) -> String {
    if p.is_null() {
        return String::new();
    }
    std::ffi::CStr::from_ptr(p.cast())
        .to_string_lossy()
        .into_owned()
}

/// The console's most characters for a text entry.
const MAX_LENGTH: u32 = 1024;
/// `XGameUiTextEntryInputScope::Password`.
const PASSWORD: u32 = 31;

/// `XGameUiShowTextEntryAsync(block, title, description, default, scope, max length)`: a host
/// run has no dialog, so the entry is cancelled.
///
/// # Safety
/// `block` is NULL or a valid async block; the strings are NULL or NUL-terminated.
unsafe extern "win64" fn text_entry_async(
    _: *mut c_void,
    block: *mut AsyncBlock,
    title: *const u8,
    _description: *const u8,
    _default: *const u8,
    scope: u32,
    max_length: u32,
) -> i32 {
    if block.is_null() {
        return E_INVALIDARG;
    }
    let max_length = if max_length == 0 || scope == PASSWORD {
        MAX_LENGTH
    } else {
        max_length.min(MAX_LENGTH)
    };
    eprintln!(
        "nativ64: text entry {:?} (max {max_length}): no dialog here, cancelled",
        text(title)
    );
    xasync::finished(block, (&raw const TEXT).cast(), xasync::E_ABORT, Vec::new())
}

/// `XGameUiShowTextEntryResultSize(block, out)`: bytes of the typed text, its NUL included.
///
/// # Safety
/// `out` is NULL or valid for one u32.
unsafe extern "win64" fn text_entry_size(
    _: *mut c_void,
    block: *mut AsyncBlock,
    out: *mut u32,
) -> i32 {
    if out.is_null() {
        return E_INVALIDARG;
    }
    let mut size = 0usize;
    let hr = xasync::XAsyncGetResultSize(block, &mut size);
    if hr < 0 {
        return hr;
    }
    out.write(size as u32);
    S_OK
}

/// `XGameUiShowTextEntryResult(block, size, buffer, used)`.
///
/// # Safety
/// `buffer` is NULL or valid for `size` bytes; `used` is NULL or valid for one u32.
unsafe extern "win64" fn text_entry_result(
    _: *mut c_void,
    block: *mut AsyncBlock,
    size: u32,
    buffer: *mut u8,
    used: *mut u32,
) -> i32 {
    let mut written = 0usize;
    let hr = xasync::XAsyncGetResult(
        block,
        (&raw const TEXT).cast(),
        size as usize,
        buffer.cast(),
        &mut written,
    );
    if hr < 0 || used.is_null() {
        return hr;
    }
    used.write(written as u32);
    S_OK
}

/// A method nobody implemented: logged once with its slot, answered `E_NOTIMPL`.
extern "win64" fn unknown<const SLOT: usize>() -> i32 {
    slot_trap::<{ crate::xgameruntime::AREA_UI }, SLOT>()
}

/// Slots 0-2 are `IUnknown`; 3-16 the dialogs the title does not open here; 7/8 the profile
/// card and 17-19 the text entry.
const SLOTS: usize = 24;
static VTBL: Table<SLOTS> = table!(SLOTS;
    unknown::<3>,  // message dialog
    unknown::<4>,
    unknown::<5>,  // send invite
    unknown::<6>,
    profile_card_async,  // 7 (0x38)
    profile_card_result, // 8 (0x40)
    unknown::<9>,  // achievements
    unknown::<10>,
    unknown::<11>, // player picker
    unknown::<12>, unknown::<13>,
    unknown::<14>, // error dialog
    unknown::<15>, unknown::<16>, // notification position
    text_entry_async,  // 17 (0x88)
    text_entry_size,   // 18 (0x90)
    text_entry_result, // 19 (0x98)
    unknown::<20>, unknown::<21>, unknown::<22>, unknown::<23>,
);

/// The game UI object for `QueryApiImpl`, or None for another api.
pub fn query(api: &Guid, iid: &Guid) -> Option<*mut c_void> {
    (*api == PROVIDER && IIDS.contains(iid)).then(|| new_object(&VTBL, &IIDS))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::xgameruntime::method;

    fn block() -> AsyncBlock {
        AsyncBlock {
            queue: std::ptr::null(),
            context: std::ptr::null_mut(),
            callback: None,
            internal: [0; 4],
        }
    }

    #[test]
    fn a_profile_card_completes_with_nothing_to_show() {
        let obj = query(&PROVIDER, &IID_2026).expect("the game UI provider answers");
        let mut block = block();
        // SAFETY: slot 7 is `XGameUiShowProfileCardAsync`.
        let show: unsafe extern "win64" fn(
            *mut c_void,
            *mut AsyncBlock,
            *const c_void,
            u64,
        ) -> i32 = unsafe { method(obj, 7) };
        // SAFETY: a valid block.
        assert_eq!(unsafe { show(obj, &mut block, std::ptr::null(), 1) }, S_OK);
        // SAFETY: slot 8 is its result.
        let result: unsafe extern "win64" fn(*mut c_void, *mut AsyncBlock) -> i32 =
            unsafe { method(obj, 8) };
        // SAFETY: as above.
        assert_eq!(unsafe { result(obj, &mut block) }, S_OK);
    }

    #[test]
    fn a_text_entry_is_cancelled_without_a_dialog() {
        let obj = query(&PROVIDER, &PROVIDER).expect("the provider answers for its own id");
        let mut block = block();
        // SAFETY: slot 17 is `XGameUiShowTextEntryAsync`.
        let enter: unsafe extern "win64" fn(
            *mut c_void,
            *mut AsyncBlock,
            *const u8,
            *const u8,
            *const u8,
            u32,
            u32,
        ) -> i32 = unsafe { method(obj, 17) };
        // SAFETY: a valid block and NUL-terminated strings.
        let hr = unsafe {
            enter(
                obj,
                &mut block,
                c"Name".as_ptr().cast::<u8>(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                16,
            )
        };
        assert_eq!(hr, S_OK, "the async starts");
        // the completion is the cancellation
        let mut size = 0u32;
        // SAFETY: slot 18 is the size call.
        let size_fn: unsafe extern "win64" fn(*mut c_void, *mut AsyncBlock, *mut u32) -> i32 =
            unsafe { method(obj, 18) };
        // SAFETY: a writable size.
        assert_eq!(
            unsafe { size_fn(obj, &mut block, &mut size) },
            xasync::E_ABORT
        );
        let mut used = 0u32;
        // SAFETY: slot 19 is the result call.
        let result: unsafe extern "win64" fn(
            *mut c_void,
            *mut AsyncBlock,
            u32,
            *mut u8,
            *mut u32,
        ) -> i32 = unsafe { method(obj, 19) };
        // SAFETY: as above.
        assert_eq!(
            unsafe { result(obj, &mut block, 0, std::ptr::null_mut(), &mut used) },
            xasync::E_ABORT
        );
    }

    #[test]
    fn the_abort_result_does_not_fill_a_caller_buffer() {
        // the identity check: a result read with the wrong identity is E_ABORT's
        let obj = query(&PROVIDER, &IID_2026).expect("the provider answers");
        let mut block = block();
        // SAFETY: slot 17 is the text entry.
        let enter: unsafe extern "win64" fn(
            *mut c_void,
            *mut AsyncBlock,
            *const u8,
            *const u8,
            *const u8,
            u32,
            u32,
        ) -> i32 = unsafe { method(obj, 17) };
        // SAFETY: as above.
        let _ = unsafe {
            enter(
                obj,
                &mut block,
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                0,
            )
        };
        let mut buffer = [0u8; 8];
        let mut used = 0u32;
        // SAFETY: slot 19 with a real buffer.
        let result: unsafe extern "win64" fn(
            *mut c_void,
            *mut AsyncBlock,
            u32,
            *mut u8,
            *mut u32,
        ) -> i32 = unsafe { method(obj, 19) };
        // SAFETY: as above.
        assert_eq!(
            unsafe { result(obj, &mut block, 8, buffer.as_mut_ptr(), &mut used) },
            xasync::E_ABORT
        );
        assert_eq!(buffer, [0u8; 8]);
    }

    #[test]
    fn the_provider_answers_its_api_and_interface() {
        let other = Guid::new(1, 2, 3, [4; 8]);
        assert!(query(&PROVIDER, &IID_2026).is_some());
        assert!(query(&IID_2026, &IID_2026).is_none());
        assert!(query(&other, &other).is_none());
    }
}
