//! `winmm.dll`: the multimedia timer calls a title makes for its frame pacing.

use crate::api_ms_win_core_profile::monotonic_ns;

const TIMERR_NOERROR: u32 = 0;
const TIMERR_NOCANDO: u32 = 97;

crate::win32! {
    module "winmm";
    Native fn timeGetTime() -> u32 {
        (monotonic_ns() / 1_000_000) as u32
    }
    // The host clock is already fine-grained: any period between 1 and 1000 ms is accepted.
    Native fn timeBeginPeriod(period: u32) -> u32 {
        if (1..=1000).contains(&period) { TIMERR_NOERROR } else { TIMERR_NOCANDO }
    }
    Native fn timeEndPeriod(period: u32) -> u32 {
        if (1..=1000).contains(&period) { TIMERR_NOERROR } else { TIMERR_NOCANDO }
    }
    // `TIMECAPS`: the shortest and longest period, in milliseconds.
    Native fn timeGetDevCaps(caps: *mut u32, size: u32) -> u32 {
        if caps.is_null() || size < 8 {
            return TIMERR_NOCANDO;
        }
        *caps = 1;
        *caps.add(1) = 1_000_000;
        TIMERR_NOERROR
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timers() {
        unsafe {
            let a = timeGetTime();
            assert!(timeGetTime().wrapping_sub(a) < 1000);
            assert_eq!(timeBeginPeriod(1), 0);
            assert_eq!(timeEndPeriod(1), 0);
            assert_eq!(timeBeginPeriod(0), 97);
            let mut caps = [0u32; 2];
            assert_eq!(timeGetDevCaps(caps.as_mut_ptr(), 8), 0);
            assert_eq!(caps[0], 1);
            assert!(crate::lookup("WINMM.dll", "timeGetTime").is_some());
        }
    }
}
