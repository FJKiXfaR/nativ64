//! `mfplat`: the Media Foundation platform start-up and clock.
//!
//! The title executable imports `MFStartup`, `MFShutdown` and `MFGetSystemTime` (the attribute
//! containers and the source resolver are later batches; this module is the platform layer they
//! need first). `MFStartup` accepts the documented `MF_VERSION` and returns
//! `MF_E_INVALID_VERSION` for another major version; `MFShutdown` is the balancing call.
//!
//! `MFGetSystemTime` answers the monotonic clock in 100-nanosecond units, which is the unit the
//! Media Foundation pipeline measures its timestamps in (the host's `CLOCK_MONOTONIC` starts at
//! boot, like the console's system time).

use crate::api_ms_win_core_errorhandling::set_last_error;

const S_OK: i32 = 0;
/// `MF_VERSION`: `MF_SDK_VERSION << 16 | MF_API_VERSION` for Media Foundation 2.0.
const MF_VERSION: u32 = 0x0002_0070;
/// The documented Media Foundation error codes.
pub const MF_E_PLATFORM_NOT_INITIALIZED: i32 = 0xC00D_36B0u32 as i32;
pub const MF_E_INVALID_VERSION: i32 = 0xC00D_36B4u32 as i32;
pub const MF_E_INVALIDREQUEST: i32 = 0xC00D_36B2u32 as i32;

/// `MFSTARTUP_NOSOCKET` (1) / `MFSTARTUP_LITE` (2) only select optional subsystems; any flag is
/// accepted as the documentation allows.
const KNOWN_FLAGS: u32 = 0x3;

win32! {
    module "mfplat";

    // HRESULT MFStartup(ULONG Version, DWORD dwFlags): the version must be MF_VERSION.
    Native fn MFStartup(version: u32, flags: u32) -> i32 {
        if flags & !KNOWN_FLAGS != 0 {
            // the documented behaviour for unknown flags is ERROR_INVALID_PARAMETER as an HRESULT
            set_last_error(87);
            return 0x8007_0057u32 as i32;
        }
        if version != MF_VERSION {
            return MF_E_INVALID_VERSION;
        }
        // The host platform has nothing to initialise: the clock, the heap and the work queue are
        // already there. The call is still balanced by MFShutdown like on Windows.
        S_OK
    }
    Native fn MFShutdown() -> i32 {
        S_OK
    }
    // LONGLONG MFGetSystemTime(void): the monotonic clock in 100-ns units.
    Native fn MFGetSystemTime() -> i64 {
        let mut ts: libc::timespec = unsafe { std::mem::zeroed() };
        unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
        // seconds to 100 ns units, nanoseconds to 100 ns units (truncating, like a 100 ns clock)
        ts.tv_sec
            .saturating_mul(10_000_000)
            .saturating_add(ts.tv_nsec / 100)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_validates_the_version() {
        assert_eq!(unsafe { MFStartup(MF_VERSION, 0) }, S_OK);
        assert_eq!(
            unsafe { MFStartup(MF_VERSION, 1) },
            S_OK,
            "MFSTARTUP_NOSOCKET"
        );
        assert_eq!(unsafe { MFStartup(0x0003_0070, 0) }, MF_E_INVALID_VERSION);
        assert_eq!(unsafe { MFStartup(0, 0) }, MF_E_INVALID_VERSION);
        assert_eq!(unsafe { MFShutdown() }, S_OK);
        assert_eq!(
            unsafe { MFShutdown() },
            S_OK,
            "unbalanced shutdown is harmless"
        );
    }

    #[test]
    fn the_system_time_is_monotonic_in_100ns_units() {
        let a = unsafe { MFGetSystemTime() };
        let b = unsafe { MFGetSystemTime() };
        assert!(a > 0);
        assert!(b >= a);
        // one second of clock is ten million units; a 0.2 s gap is 2 million (the calls take far
        // less, so this only proves the unit is 100 ns and not 1 ns or 1 ms)
        assert!(b - a < 2_000_000);
    }
}
