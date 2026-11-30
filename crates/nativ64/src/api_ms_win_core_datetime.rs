//! `api-ms-win-core-datetime`: `GetDateFormatEx` and `GetTimeFormatEx`.
//!
//! The one importer is the title executable, and its call sites fix the use: it passes a
//! `SYSTEMTIME` and a custom picture string (`"yyyy-MM-dd"` at image address 0x14678eb60,
//! `"ddd',' dd MMM yyyy"` at 0x14678e830, `"HH':'mm':'ss"` at 0x14678e898), asks for the result
//! in a fixed buffer (e.g. 18 wide characters) and for a `"%s %s GMT"` composite afterwards. The
//! locale name is NULL (the host's own locale) and the language the title runs in is en-US (see
//! `api_ms_win_core_localization`), so the names below are the English ones.
//!
//! Picture syntax: a picture character repeats for a particular form, `'...'` is a literal (a
//! doubled `''` is one quote), any other character is copied as is. Dates: `d`/`dd`/`ddd`/`dddd`
//! (day number, short name, long name), `M`/`MM`/`MMM`/`MMMM` (month), `y`/`yy`/`yyyy` (year),
//! `g` (era). Times: `h`/`hh` (12-hour), `H`/`HH` (24-hour), `m`/`mm`, `s`/`ss`, `t`/`tt`/`ttt`
//! (AM/PM marker forms).
//!
//! Return values follow the Win32 contract: the number of wide characters written including the
//! terminating NUL; 0 with `ERROR_INSUFFICIENT_BUFFER` when the buffer is too small; with a
//! 0-length buffer the required count (including the NUL) is returned.

use crate::api_ms_win_core_errorhandling::set_last_error;

const ERROR_INVALID_PARAMETER: u32 = 87;
const ERROR_INSUFFICIENT_BUFFER: u32 = 122;

/// `SYSTEMTIME`, the only input shape these functions take.
#[repr(C)]
pub struct SystemTime {
    year: u16,
    month: u16,
    day_of_week: u16,
    day: u16,
    hour: u16,
    minute: u16,
    second: u16,
    milliseconds: u16,
}

const MONTHS_SHORT: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];
const MONTHS_LONG: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];
const DAYS_SHORT: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const DAYS_LONG: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];

const DATE_SHORTDATE: u32 = 0x1;
const DATE_LONGDATE: u32 = 0x2;
const TIME_NOMINUTESORSECONDS: u32 = 0x1;
const TIME_NOSECONDS: u32 = 0x2;
const TIME_NOTIMEMARKER: u32 = 0x4;
const TIME_FORCE24HOURFORMAT: u32 = 0x8;

/// Appends the quoted literal that starts after the opening quote at `i`; returns the index after
/// the closing quote (or the end of the picture).
fn quoted(picture: &[u16], mut i: usize, out: &mut Vec<u16>) -> usize {
    while i < picture.len() {
        if picture[i] == b'\'' as u16 {
            if i + 1 < picture.len() && picture[i + 1] == b'\'' as u16 {
                out.push(b'\'' as u16);
                i += 2;
                continue;
            }
            return i + 1;
        }
        out.push(picture[i]);
        i += 1;
    }
    i
}

/// The run length of the picture character at `i` and the character itself.
fn run(picture: &[u16], i: usize) -> (u16, usize) {
    let c = picture[i];
    let mut n = 1;
    while i + n < picture.len() && picture[i + n] == c {
        n += 1;
    }
    (c, n)
}

fn push_ascii(out: &mut Vec<u16>, text: &str) {
    out.extend(text.encode_utf16());
}

fn format_date(picture: &[u16], st: &SystemTime) -> Vec<u16> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < picture.len() {
        if picture[i] == b'\'' as u16 {
            i = quoted(picture, i + 1, &mut out);
            continue;
        }
        let (c, n) = run(picture, i);
        match c as u8 as char {
            'd' if n == 1 => push_ascii(&mut out, &format!("{}", st.day)),
            'd' if n == 2 => push_ascii(&mut out, &format!("{:02}", st.day)),
            'd' if n == 3 => push_ascii(&mut out, DAYS_SHORT[(st.day_of_week as usize).min(6)]),
            'd' => push_ascii(&mut out, DAYS_LONG[(st.day_of_week as usize).min(6)]),
            'M' if n == 1 => push_ascii(&mut out, &format!("{}", st.month)),
            'M' if n == 2 => push_ascii(&mut out, &format!("{:02}", st.month)),
            'M' if n == 3 => {
                push_ascii(&mut out, MONTHS_SHORT[(st.month.clamp(1, 12) - 1) as usize])
            }
            'M' => push_ascii(&mut out, MONTHS_LONG[(st.month.clamp(1, 12) - 1) as usize]),
            'y' if n == 1 => push_ascii(&mut out, &format!("{}", st.year)),
            'y' if n == 2 => push_ascii(&mut out, &format!("{:02}", st.year % 100)),
            'y' => push_ascii(&mut out, &format!("{:04}", st.year)),
            'g' => push_ascii(&mut out, "A.D."),
            _ => out.extend(std::iter::repeat_n(c, n)),
        }
        i += n;
    }
    out
}

fn format_time(picture: &[u16], st: &SystemTime) -> Vec<u16> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < picture.len() {
        if picture[i] == b'\'' as u16 {
            i = quoted(picture, i + 1, &mut out);
            continue;
        }
        let (c, n) = run(picture, i);
        match c as u8 as char {
            'h' => {
                let hour = match st.hour % 12 {
                    0 => 12,
                    h => h,
                };
                push_ascii(
                    &mut out,
                    &format!("{hour:0width$}", width = if n == 1 { 0 } else { 2 }),
                );
            }
            'H' => push_ascii(
                &mut out,
                &format!("{:0width$}", st.hour, width = if n == 1 { 0 } else { 2 }),
            ),
            'm' => push_ascii(
                &mut out,
                &format!("{:0width$}", st.minute, width = if n == 1 { 0 } else { 2 }),
            ),
            's' => push_ascii(
                &mut out,
                &format!("{:0width$}", st.second, width = if n == 1 { 0 } else { 2 }),
            ),
            't' => {
                let (a, p) = if st.hour < 12 { ("A", "P") } else { ("P", "A") };
                push_ascii(
                    &mut out,
                    match n {
                        1 => a,
                        2 => {
                            if st.hour < 12 {
                                "AM"
                            } else {
                                "PM"
                            }
                        }
                        _ => {
                            if st.hour < 12 {
                                "A.M."
                            } else {
                                "P.M."
                            }
                        }
                    },
                );
                let _ = p;
            }
            _ => out.extend(std::iter::repeat_n(c, n)),
        }
        i += n;
    }
    out
}

/// Copies `units` to the caller's buffer following the Win32 length rules.
unsafe fn store(units: &[u16], buffer: *mut u16, size: i32) -> i32 {
    let needed = units.len() + 1;
    if size == 0 {
        return i32::try_from(needed).unwrap_or(0);
    }
    if buffer.is_null() || size < 0 {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    }
    if (size as usize) < needed {
        set_last_error(ERROR_INSUFFICIENT_BUFFER);
        return 0;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(units.as_ptr(), buffer, units.len());
        *buffer.add(units.len()) = 0;
    }
    i32::try_from(needed).unwrap_or(0)
}

/// The picture string at `picture` (non-NULL), without its terminator.
unsafe fn read_picture(picture: *const u16) -> Vec<u16> {
    let mut n = 0;
    while unsafe { *picture.add(n) } != 0 {
        n += 1;
    }
    unsafe { std::slice::from_raw_parts(picture, n) }.to_vec()
}

win32! {
    module "api-ms-win-core-datetime" => "kernel32";

    // int GetDateFormatEx(LPCWSTR locale, DWORD flags, const SYSTEMTIME *date, LPCWSTR picture,
    //                     LPWSTR out, int cchOut, LPCWSTR calendar)
    Native fn GetDateFormatEx(
        _locale: *const u16,
        flags: u32,
        date: *const SystemTime,
        picture: *const u16,
        out: *mut u16,
        count: i32,
        _calendar: *const u16
    ) -> i32 {
        if date.is_null() {
            set_last_error(ERROR_INVALID_PARAMETER);
            return 0;
        }
        let st = unsafe { &*date };
        let units: Vec<u16> = if !picture.is_null() {
            unsafe { read_picture(picture) }
        } else if flags & DATE_LONGDATE != 0 {
            "dddd, MMMM d, yyyy".encode_utf16().collect()
        } else {
            "M/d/yyyy".encode_utf16().collect()
        };
        let _ = DATE_SHORTDATE;
        let text = format_date(&units, st);
        unsafe { store(&text, out, count) }
    }
    // int GetTimeFormatEx(LPCWSTR locale, DWORD flags, const SYSTEMTIME *time, LPCWSTR picture,
    //                     LPWSTR out, int cchOut)
    Native fn GetTimeFormatEx(
        _locale: *const u16,
        flags: u32,
        time: *const SystemTime,
        picture: *const u16,
        out: *mut u16,
        count: i32
    ) -> i32 {
        if time.is_null() {
            set_last_error(ERROR_INVALID_PARAMETER);
            return 0;
        }
        let st = unsafe { &*time };
        let units: Vec<u16> = if !picture.is_null() {
            unsafe { read_picture(picture) }
        } else {
            // The en-US defaults, with the flags that drop parts.
            let mut picture = String::new();
            if flags & TIME_FORCE24HOURFORMAT != 0 {
                picture.push_str(if flags & TIME_NOMINUTESORSECONDS != 0 {
                    "H"
                } else if flags & TIME_NOSECONDS != 0 {
                    "H:mm"
                } else {
                    "H:mm:ss"
                });
            } else {
                picture.push_str(if flags & TIME_NOMINUTESORSECONDS != 0 {
                    "h"
                } else if flags & TIME_NOSECONDS != 0 {
                    "h:mm"
                } else {
                    "h:mm:ss"
                });
                if flags & TIME_NOTIMEMARKER == 0 {
                    picture.push_str(" tt");
                }
            }
            picture.encode_utf16().collect()
        };
        let text = format_time(&units, st);
        unsafe { store(&text, out, count) }
    }
}

impl SystemTime {
    /// A `SYSTEMTIME` for tests and callers.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        year: u16,
        month: u16,
        day_of_week: u16,
        day: u16,
        hour: u16,
        minute: u16,
        second: u16,
        milliseconds: u16,
    ) -> SystemTime {
        SystemTime {
            year,
            month,
            day_of_week,
            day,
            hour,
            minute,
            second,
            milliseconds,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api_ms_win_core_errorhandling::GetLastError;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    /// 2026-11-30 15:04:05, a Monday.
    fn moment() -> SystemTime {
        SystemTime::new(2026, 11, 1, 30, 15, 4, 5, 0)
    }

    fn date_text(st: &SystemTime, picture: &str) -> String {
        let mut out = [0u16; 64];
        let picture = wide(picture);
        let n = unsafe {
            GetDateFormatEx(
                std::ptr::null(),
                0,
                st,
                picture.as_ptr(),
                out.as_mut_ptr(),
                out.len() as i32,
                std::ptr::null(),
            )
        };
        assert!(n > 0);
        String::from_utf16(&out[..n as usize - 1]).unwrap()
    }

    fn time_text(st: &SystemTime, picture: &str) -> String {
        let mut out = [0u16; 64];
        let picture = wide(picture);
        let n = unsafe {
            GetTimeFormatEx(
                std::ptr::null(),
                0,
                st,
                picture.as_ptr(),
                out.as_mut_ptr(),
                out.len() as i32,
            )
        };
        assert!(n > 0);
        String::from_utf16(&out[..n as usize - 1]).unwrap()
    }

    #[test]
    fn custom_date_pictures() {
        let st = moment();
        assert_eq!(date_text(&st, "yyyy-MM-dd"), "2026-11-30");
        assert_eq!(date_text(&st, "ddd',' dd MMM yyyy"), "Mon, 30 Nov 2026");
        assert_eq!(date_text(&st, "dddd, MMMM d"), "Monday, November 30");
        assert_eq!(date_text(&st, "yy/M/d"), "26/11/30");
        // the default short form and the size query
        let mut out = [0u16; 32];
        unsafe {
            let n = GetDateFormatEx(
                std::ptr::null(),
                DATE_SHORTDATE,
                &st,
                std::ptr::null(),
                out.as_mut_ptr(),
                out.len() as i32,
                std::ptr::null(),
            );
            assert_eq!(
                String::from_utf16(&out[..n as usize - 1]).unwrap(),
                "11/30/2026"
            );
            assert_eq!(
                GetDateFormatEx(
                    std::ptr::null(),
                    DATE_SHORTDATE,
                    &st,
                    std::ptr::null(),
                    std::ptr::null_mut(),
                    0,
                    std::ptr::null()
                ),
                11
            );
            // a too-small buffer, then a NULL date
            let picture = wide("yyyy-MM-dd");
            assert_eq!(
                GetDateFormatEx(
                    std::ptr::null(),
                    0,
                    &st,
                    picture.as_ptr(),
                    out.as_mut_ptr(),
                    10,
                    std::ptr::null()
                ),
                0
            );
            assert_eq!(GetLastError(), 122);
            assert_eq!(
                GetDateFormatEx(
                    std::ptr::null(),
                    0,
                    std::ptr::null(),
                    picture.as_ptr(),
                    out.as_mut_ptr(),
                    out.len() as i32,
                    std::ptr::null()
                ),
                0
            );
            assert_eq!(GetLastError(), 87);
        }
    }

    #[test]
    fn custom_time_pictures() {
        let st = moment();
        assert_eq!(time_text(&st, "HH':'mm':'ss"), "15:04:05");
        assert_eq!(time_text(&st, "h':'mm tt"), "3:04 PM");
        let midnight = SystemTime::new(2026, 1, 4, 1, 0, 0, 0, 0);
        assert_eq!(time_text(&midnight, "h':'mm tt"), "12:00 AM");
        let mut out = [0u16; 32];
        unsafe {
            let n = GetTimeFormatEx(
                std::ptr::null(),
                0,
                &st,
                std::ptr::null(),
                out.as_mut_ptr(),
                out.len() as i32,
            );
            assert!(String::from_utf16(&out[..n as usize - 1])
                .unwrap()
                .ends_with("PM"));
            let n = GetTimeFormatEx(
                std::ptr::null(),
                TIME_FORCE24HOURFORMAT,
                &st,
                std::ptr::null(),
                out.as_mut_ptr(),
                out.len() as i32,
            );
            assert_eq!(
                String::from_utf16(&out[..n as usize - 1]).unwrap(),
                "15:04:05"
            );
            let n = GetTimeFormatEx(
                std::ptr::null(),
                TIME_NOSECONDS,
                &st,
                std::ptr::null(),
                out.as_mut_ptr(),
                out.len() as i32,
            );
            assert_eq!(
                String::from_utf16(&out[..n as usize - 1]).unwrap(),
                "3:04 PM"
            );
            assert_eq!(
                GetTimeFormatEx(
                    std::ptr::null(),
                    0,
                    std::ptr::null(),
                    std::ptr::null(),
                    out.as_mut_ptr(),
                    out.len() as i32
                ),
                0
            );
        }
    }
}
