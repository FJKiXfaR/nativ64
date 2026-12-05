//! `api-ms-win-core-timezone`: `FILETIME` <-> `SYSTEMTIME` conversions (UTC) and the current
//! time zone (`GetTimeZoneInformation`, `GetDynamicTimeZoneInformation`).
//!
//! The time zone is the host's offset now, reported as a zone without daylight saving
//! (`TIME_ZONE_ID_UNKNOWN`, no transition dates), which matches the local-time conversions that
//! apply the current offset whatever the date (`filetime::local_offset_now`). The zone's names
//! are the host's abbreviation (`CET`, `UTC`...), not Windows' registry names.
//!
//! The calendar is Windows': years 1601 through 30827, a date that does not exist (February 30)
//! or a `FILETIME` of 2^63 or more fails with `ERROR_INVALID_PARAMETER` and leaves the output
//! untouched. See `filetime.rs`.

use crate::api_ms_win_core_errorhandling::set_last_error;
use crate::filetime;

const ERROR_INVALID_PARAMETER: u32 = 87;

unsafe fn filetime_to_systemtime(ft: *const u64, st: *mut u16) -> i32 {
    if ft.is_null() || st.is_null() {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    }
    // SAFETY: `ft` is a non-NULL FILETIME; it may be 4-byte aligned only.
    let Some(sys) = filetime::to_systemtime(unsafe { ft.read_unaligned() }) else {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    };
    for (i, v) in sys.iter().enumerate() {
        // SAFETY: `st` is a non-NULL SYSTEMTIME of eight WORDs.
        unsafe { st.add(i).write_unaligned(*v) };
    }
    1
}

unsafe fn systemtime_to_filetime(st: *const u16, ft: *mut u64) -> i32 {
    if st.is_null() || ft.is_null() {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    }
    let mut sys = [0u16; 8];
    for (i, v) in sys.iter_mut().enumerate() {
        // SAFETY: `st` is a non-NULL SYSTEMTIME of eight WORDs.
        *v = unsafe { st.add(i).read_unaligned() };
    }
    let Some(value) = filetime::from_systemtime(&sys) else {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    };
    // SAFETY: `ft` is a non-NULL FILETIME.
    unsafe { ft.write_unaligned(value) };
    1
}

/// `TIME_ZONE_INFORMATION`: Bias, StandardName[32], StandardDate, StandardBias, DaylightName[32],
/// DaylightDate, DaylightBias.
const TZI_SIZE: usize = 172;
/// `DYNAMIC_TIME_ZONE_INFORMATION`: the above, TimeZoneKeyName[128], DynamicDaylightTimeDisabled.
const DTZI_SIZE: usize = 432;
const TIME_ZONE_ID_UNKNOWN: u32 = 0;
const TIME_ZONE_ID_INVALID: u32 = u32::MAX;

/// The host's zone abbreviation now (empty when it cannot say).
fn zone_name() -> String {
    // SAFETY: a NULL out pointer is allowed.
    let now = unsafe { libc::time(std::ptr::null_mut()) };
    // SAFETY: a zeroed `tm` is a valid value, and `localtime_r` fills it.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: both pointers are valid for the call; `tm_zone` points into static storage.
    unsafe {
        if libc::localtime_r(&now, &mut tm).is_null() || tm.tm_zone.is_null() {
            return String::new();
        }
        std::ffi::CStr::from_ptr(tm.tm_zone)
            .to_string_lossy()
            .into_owned()
    }
}

/// Fills the `TIME_ZONE_INFORMATION` at `out` (and the dynamic tail when `size` holds it).
unsafe fn fill_time_zone(out: *mut u8, size: usize) -> u32 {
    if out.is_null() {
        set_last_error(ERROR_INVALID_PARAMETER);
        return TIME_ZONE_ID_INVALID;
    }
    // SAFETY: the caller's structure holds `size` bytes.
    unsafe { std::ptr::write_bytes(out, 0, size) };
    let bias = -(filetime::local_offset_now() / 60) as i32;
    let name: Vec<u16> = zone_name().encode_utf16().take(31).collect();
    // SAFETY: every offset below lies within the structure (`size` >= TZI_SIZE).
    unsafe {
        (out as *mut i32).write_unaligned(bias);
        for (i, c) in name.iter().enumerate() {
            (out.add(4 + i * 2) as *mut u16).write_unaligned(*c);
            (out.add(88 + i * 2) as *mut u16).write_unaligned(*c);
            if size >= DTZI_SIZE {
                (out.add(TZI_SIZE + i * 2) as *mut u16).write_unaligned(*c);
            }
        }
    }
    TIME_ZONE_ID_UNKNOWN
}

win32! {
    module "api-ms-win-core-timezone" => "kernel32";
    Native fn GetTimeZoneInformation(out: *mut u8) -> u32 {
        fill_time_zone(out, TZI_SIZE)
    }
    Native fn GetDynamicTimeZoneInformation(out: *mut u8) -> u32 {
        fill_time_zone(out, DTZI_SIZE)
    }
    Native fn FileTimeToSystemTime(ft: *const u64, st: *mut u16) -> i32 {
        filetime_to_systemtime(ft, st)
    }
    Native fn SystemTimeToFileTime(st: *const u16, ft: *mut u64) -> i32 {
        systemtime_to_filetime(st, ft)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api_ms_win_core_errorhandling::GetLastError;
    use crate::lookup;

    #[test]
    fn time_zone_is_the_host_offset_without_daylight_saving() {
        let mut tzi = [0xaau8; DTZI_SIZE + 8];
        let r = unsafe { fill_time_zone(tzi.as_mut_ptr(), DTZI_SIZE) };
        assert_eq!(r, TIME_ZONE_ID_UNKNOWN);
        let bias = i32::from_le_bytes(tzi[0..4].try_into().unwrap());
        assert_eq!(bias as i64, -(filetime::local_offset_now() / 60));
        // No transition dates, no extra biases.
        assert!(tzi[68..88].iter().all(|&b| b == 0));
        assert!(tzi[152..TZI_SIZE].iter().all(|&b| b == 0));
        // The dynamic tail is written, the bytes past it are not.
        assert_eq!(tzi[DTZI_SIZE - 1], 0);
        assert_eq!(tzi[DTZI_SIZE], 0xaa);
        assert_eq!(
            unsafe { fill_time_zone(std::ptr::null_mut(), TZI_SIZE) },
            TIME_ZONE_ID_INVALID
        );
    }

    #[test]
    fn registered_under_both_names() {
        for name in [
            "FileTimeToSystemTime",
            "SystemTimeToFileTime",
            "GetTimeZoneInformation",
            "GetDynamicTimeZoneInformation",
        ] {
            assert!(
                lookup("api-ms-win-core-timezone-l1-1-0.dll", name).is_some(),
                "{name}"
            );
            assert!(lookup("kernel32.dll", name).is_some(), "{name}");
        }
    }

    #[test]
    fn epoch_round_trips() {
        let epoch = filetime::UNIX_EPOCH_AS_FILETIME;
        let mut st = [0u16; 8];
        let mut back = 0u64;
        unsafe {
            assert_eq!(FileTimeToSystemTime(&epoch, st.as_mut_ptr()), 1);
            assert_eq!(st, [1970, 1, 4, 1, 0, 0, 0, 0]);
            assert_eq!(SystemTimeToFileTime(st.as_ptr(), &mut back), 1);
            assert_eq!(back, epoch);
        }
    }

    #[test]
    fn failures_set_the_error_and_keep_the_output() {
        let mut st = [0x1234u16; 8];
        let mut ft = 0xdead_beefu64;
        unsafe {
            // 2^63 ticks and more.
            let huge = 1u64 << 63;
            assert_eq!(FileTimeToSystemTime(&huge, st.as_mut_ptr()), 0);
            assert_eq!(GetLastError(), ERROR_INVALID_PARAMETER);
            assert_eq!(st, [0x1234; 8]);
            // February 30.
            set_last_error(0);
            let bad = [2021u16, 2, 0, 30, 0, 0, 0, 0];
            assert_eq!(SystemTimeToFileTime(bad.as_ptr(), &mut ft), 0);
            assert_eq!(GetLastError(), ERROR_INVALID_PARAMETER);
            assert_eq!(ft, 0xdead_beef);
            // NULL pointers.
            set_last_error(0);
            assert_eq!(
                FileTimeToSystemTime(std::ptr::null(), std::ptr::null_mut()),
                0
            );
            assert_eq!(GetLastError(), ERROR_INVALID_PARAMETER);
            set_last_error(0);
            assert_eq!(
                SystemTimeToFileTime(std::ptr::null(), std::ptr::null_mut()),
                0
            );
            assert_eq!(GetLastError(), ERROR_INVALID_PARAMETER);
        }
    }

    #[test]
    fn unaligned_buffers_work() {
        let mut raw = [0u8; 40];
        let ft = filetime::UNIX_EPOCH_AS_FILETIME;
        let mut st = [0u16; 8];
        unsafe {
            raw.as_mut_ptr().add(1).cast::<u64>().write_unaligned(ft);
            assert_eq!(
                FileTimeToSystemTime(raw.as_ptr().add(1).cast(), st.as_mut_ptr()),
                1
            );
        }
        assert_eq!(st[0], 1970);
    }
}
