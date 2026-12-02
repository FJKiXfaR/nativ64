//! Keyboard and mouse as Win32 sees them: the key table behind `GetKeyState` and
//! `GetAsyncKeyState`, the window messages (`WM_KEYDOWN`/`WM_KEYUP`, `WM_CHAR` through
//! `TranslateMessage`, `WM_MOUSEMOVE`, the button and wheel messages) and the cursor position.
//!
//! A window backend feeds it host events: Linux evdev key codes through [`key_event`],
//! window-relative pointer positions through [`pointer_move`], evdev button codes through
//! [`pointer_button`]. The layout is a US QWERTY one (no keymap is read), and the window is
//! taken to sit at the screen origin, so client and screen coordinates agree.
//!
//! `NATIV64_KEY_SCRIPT` drives the same path without a person at the keyboard: comma-separated
//! entries, the seconds counted from the first poll after the main window exists:
//! - `<vk hex>@<seconds>[+<duration>]`: that virtual key goes down and, after the duration
//!   (0.15 s by default), up (`0d@20`: Enter at 20 s).
//! - `click:<x>:<y>@<seconds>`: the pointer moves to the client point and the left button is
//!   pressed and released 0.1 s later.
//! - `move:<x>:<y>@<seconds>`: the pointer moves.
//! - `focus:0@<seconds>` / `focus:1@<seconds>`: the window loses / gains the keyboard focus.
//! - `size:min@<seconds>` / `size:restore@<seconds>`: the window is minimized / restored.

use crate::windowing::Msg;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

pub const WM_KEYDOWN: u32 = 0x0100;
pub const WM_KEYUP: u32 = 0x0101;
pub const WM_CHAR: u32 = 0x0102;
pub const WM_SYSKEYDOWN: u32 = 0x0104;
pub const WM_SYSKEYUP: u32 = 0x0105;
pub const WM_MOUSEMOVE: u32 = 0x0200;
pub const WM_LBUTTONDOWN: u32 = 0x0201;
pub const WM_LBUTTONUP: u32 = 0x0202;
pub const WM_RBUTTONDOWN: u32 = 0x0204;
pub const WM_RBUTTONUP: u32 = 0x0205;
pub const WM_MBUTTONDOWN: u32 = 0x0207;
pub const WM_MBUTTONUP: u32 = 0x0208;
pub const WM_MOUSEWHEEL: u32 = 0x020A;

const VK_LBUTTON: usize = 1;
const VK_RBUTTON: usize = 2;
const VK_MBUTTON: usize = 4;
const VK_SHIFT: usize = 0x10;
const VK_CONTROL: usize = 0x11;
const VK_MENU: usize = 0x12;
const VK_CAPITAL: usize = 0x14;
const VK_LSHIFT: usize = 0xA0;
const VK_RSHIFT: usize = 0xA1;
const VK_LCONTROL: usize = 0xA2;
const VK_RCONTROL: usize = 0xA3;
const VK_LMENU: usize = 0xA4;
const VK_RMENU: usize = 0xA5;

const MK_LBUTTON: usize = 1;
const MK_RBUTTON: usize = 2;
const MK_SHIFT: usize = 4;
const MK_CONTROL: usize = 8;
const MK_MBUTTON: usize = 0x10;

/// Bit 7: down now. Bit 0: toggled (caps lock). Bit 6: went down since the last async query.
struct Keys {
    state: [u8; 256],
    pressed_since_query: [bool; 256],
}

static KEYS: Mutex<Keys> = Mutex::new(Keys {
    state: [0; 256],
    pressed_since_query: [false; 256],
});

fn keys<R>(f: impl FnOnce(&mut Keys) -> R) -> R {
    f(&mut KEYS.lock().unwrap_or_else(|e| e.into_inner()))
}

/// `(virtual key, scan code, extended)` of a Linux evdev key code (a US QWERTY keyboard).
pub fn evdev_key(code: u32) -> Option<(u8, u8, bool)> {
    let plain = |vk: u8| Some((vk, code as u8, false));
    let ext = |vk: u8, scan: u8| Some((vk, scan, true));
    match code {
        1 => plain(0x1B),
        2..=10 => plain(0x31 + (code - 2) as u8),
        11 => plain(0x30),
        12 => plain(0xBD),
        13 => plain(0xBB),
        14 => plain(0x08),
        15 => plain(0x09),
        16..=25 => plain(b"QWERTYUIOP"[(code - 16) as usize]),
        26 => plain(0xDB),
        27 => plain(0xDD),
        28 => plain(0x0D),
        29 => plain(0xA2),
        30..=38 => plain(b"ASDFGHJKL"[(code - 30) as usize]),
        39 => plain(0xBA),
        40 => plain(0xDE),
        41 => plain(0xC0),
        42 => plain(0xA0),
        43 => plain(0xDC),
        44..=50 => plain(b"ZXCVBNM"[(code - 44) as usize]),
        51 => plain(0xBC),
        52 => plain(0xBE),
        53 => plain(0xBF),
        54 => plain(0xA1),
        55 => plain(0x6A),
        56 => plain(0xA4),
        57 => plain(0x20),
        58 => plain(0x14),
        59..=68 => plain(0x70 + (code - 59) as u8),
        69 => plain(0x90),
        70 => plain(0x91),
        71..=73 => plain(0x67 + (code - 71) as u8),
        74 => plain(0x6D),
        75..=77 => plain(0x64 + (code - 75) as u8),
        78 => plain(0x6B),
        79..=81 => plain(0x61 + (code - 79) as u8),
        82 => plain(0x60),
        83 => plain(0x6E),
        87 => plain(0x7A),
        88 => plain(0x7B),
        96 => ext(0x0D, 0x1C),
        97 => ext(0xA3, 0x1D),
        98 => ext(0x6F, 0x35),
        99 => ext(0x2C, 0x37),
        100 => ext(0xA5, 0x38),
        102 => ext(0x24, 0x47),
        103 => ext(0x26, 0x48),
        104 => ext(0x21, 0x49),
        105 => ext(0x25, 0x4B),
        106 => ext(0x27, 0x4D),
        107 => ext(0x23, 0x4F),
        108 => ext(0x28, 0x50),
        109 => ext(0x22, 0x51),
        110 => ext(0x2D, 0x52),
        111 => ext(0x2E, 0x53),
        125 => ext(0x5B, 0x5B),
        126 => ext(0x5C, 0x5C),
        _ => None,
    }
}

/// The scan code of a virtual key (the inverse of the table above), with its extended flag.
pub fn vk_scan(vk: u8) -> (u8, bool) {
    (1..=126)
        .filter_map(evdev_key)
        .find(|&(v, _, _)| v == vk)
        .map_or((0, false), |(_, s, e)| (s, e))
}

/// `GetKeyState`: bit 15 down, bit 0 toggled; the generic shift / control / menu keys answer for
/// both sides.
pub fn key_state(vk: i32) -> i16 {
    let vk = (vk & 0xff) as usize;
    keys(|k| {
        let down = |v: usize| k.state[v] & 0x80 != 0;
        let d = match vk {
            VK_SHIFT => down(VK_LSHIFT) || down(VK_RSHIFT),
            VK_CONTROL => down(VK_LCONTROL) || down(VK_RCONTROL),
            VK_MENU => down(VK_LMENU) || down(VK_RMENU),
            v => down(v),
        };
        ((d as u16) << 15 | (k.state[vk] & 1) as u16) as i16
    })
}

/// `GetAsyncKeyState`: bit 15 down now, bit 0 pressed since the previous call for that key.
pub fn async_key_state(vk: i32) -> i16 {
    let v = (vk & 0xff) as usize;
    let was = keys(|k| std::mem::take(&mut k.pressed_since_query[v]));
    ((key_state(vk) as u16 & 0x8000) | was as u16) as i16
}

fn modifiers() -> usize {
    let held = |vk: i32| key_state(vk) < 0;
    let mut m = 0;
    if held(VK_SHIFT as i32) {
        m |= MK_SHIFT;
    }
    if held(VK_CONTROL as i32) {
        m |= MK_CONTROL;
    }
    if held(VK_LBUTTON as i32) {
        m |= MK_LBUTTON;
    }
    if held(VK_RBUTTON as i32) {
        m |= MK_RBUTTON;
    }
    if held(VK_MBUTTON as i32) {
        m |= MK_MBUTTON;
    }
    m
}

/// A virtual key goes down or up: updates the table and returns the message. A repeat of a held
/// key is a `WM_KEYDOWN` with the previous-state bit; Alt makes it a system key message.
pub fn vk_event(hwnd: usize, vk: u8, down: bool) -> Option<Msg> {
    let (scan, ext) = vk_scan(vk);
    let (was, alt) = keys(|k| {
        let was = k.state[vk as usize] & 0x80 != 0;
        let alt = k.state[VK_LMENU] & 0x80 != 0 || k.state[VK_RMENU] & 0x80 != 0;
        if down {
            k.state[vk as usize] |= 0x80;
            if !was {
                k.pressed_since_query[vk as usize] = true;
                if vk as usize == VK_CAPITAL {
                    k.state[vk as usize] ^= 1;
                }
            }
        } else {
            k.state[vk as usize] &= !0x80;
        }
        (was, alt)
    });
    if !down && !was {
        return None;
    }
    let mut lp: u32 = 1 | (scan as u32) << 16 | (ext as u32) << 24;
    if was || !down {
        lp |= 1 << 30;
    }
    if !down {
        lp |= 1 << 31;
    }
    let msg = match (
        down,
        alt && vk as usize != VK_LMENU && vk as usize != VK_RMENU,
    ) {
        (true, true) => WM_SYSKEYDOWN,
        (false, true) => WM_SYSKEYUP,
        (true, false) => WM_KEYDOWN,
        (false, false) => WM_KEYUP,
    };
    Some(Msg::new(hwnd, msg, vk as usize, lp as isize))
}

/// A host key (Linux evdev code) goes down or up.
pub fn key_event(hwnd: usize, code: u32, down: bool) -> Option<Msg> {
    let (vk, _, _) = evdev_key(code)?;
    vk_event(hwnd, vk, down)
}

/// Every key still held goes up (the window lost the keyboard focus).
pub fn release_all(hwnd: usize) -> Vec<Msg> {
    let held: Vec<u8> = keys(|k| {
        (0..=255u8)
            .filter(|&v| v as usize >= 8 && k.state[v as usize] & 0x80 != 0)
            .collect()
    });
    held.into_iter()
        .filter_map(|v| vk_event(hwnd, v, false))
        .collect()
}

/// The UTF-16 unit `TranslateMessage` posts for a key (US layout), `None` for a key with none.
pub fn char_for(vk: u8, shift: bool, caps: bool) -> Option<u16> {
    let c = match vk {
        0x08 => 8,
        0x09 => 9,
        0x0D => 13,
        0x1B => 27,
        0x20 => 32,
        b'A'..=b'Z' => {
            let upper = shift != caps;
            if upper {
                vk as u16
            } else {
                vk as u16 + 32
            }
        }
        b'0'..=b'9' => {
            if shift {
                b")!@#$%^&*("[(vk - b'0') as usize] as u16
            } else {
                vk as u16
            }
        }
        0x60..=0x69 => (b'0' + (vk - 0x60)) as u16,
        0x6A => b'*' as u16,
        0x6B => b'+' as u16,
        0x6D => b'-' as u16,
        0x6E => b'.' as u16,
        0x6F => b'/' as u16,
        _ => {
            let (lo, hi) = match vk {
                0xBA => (b';', b':'),
                0xBB => (b'=', b'+'),
                0xBC => (b',', b'<'),
                0xBD => (b'-', b'_'),
                0xBE => (b'.', b'>'),
                0xBF => (b'/', b'?'),
                0xC0 => (b'`', b'~'),
                0xDB => (b'[', b'{'),
                0xDC => (b'\\', b'|'),
                0xDD => (b']', b'}'),
                0xDE => (b'\'', b'"'),
                _ => return None,
            };
            (if shift { hi } else { lo }) as u16
        }
    };
    Some(c)
}

/// `TranslateMessage` for a key-down message: the `WM_CHAR` to post, if any.
pub fn translate(msg: &Msg) -> Option<Msg> {
    if msg.message != WM_KEYDOWN && msg.message != WM_SYSKEYDOWN {
        return None;
    }
    let ctrl = key_state(VK_CONTROL as i32) < 0;
    if ctrl && msg.wparam != 0x0D && msg.wparam != 0x08 {
        return None;
    }
    let shift = key_state(VK_SHIFT as i32) < 0;
    let caps = key_state(VK_CAPITAL as i32) & 1 != 0;
    let c = char_for(msg.wparam as u8, shift, caps)?;
    let m = if msg.message == WM_SYSKEYDOWN {
        0x0106
    } else {
        WM_CHAR
    };
    Some(Msg::new(msg.hwnd, m, c as usize, msg.lparam))
}

fn point_lparam(x: i32, y: i32) -> isize {
    ((x as i16 as u16 as u32) | ((y as i16 as u16 as u32) << 16)) as isize
}

/// The pointer moved to client point `(x, y)`.
pub fn pointer_move(hwnd: usize, x: i32, y: i32) -> Msg {
    crate::user32::set_cursor_position(x, y);
    Msg::new(hwnd, WM_MOUSEMOVE, modifiers(), point_lparam(x, y))
}

/// A pointer button (Linux `BTN_LEFT` 0x110, `BTN_RIGHT` 0x111, `BTN_MIDDLE` 0x112) changed.
pub fn pointer_button(hwnd: usize, code: u32, down: bool) -> Option<Msg> {
    let (vk, dn, up) = match code {
        0x110 => (VK_LBUTTON, WM_LBUTTONDOWN, WM_LBUTTONUP),
        0x111 => (VK_RBUTTON, WM_RBUTTONDOWN, WM_RBUTTONUP),
        0x112 => (VK_MBUTTON, WM_MBUTTONDOWN, WM_MBUTTONUP),
        _ => return None,
    };
    keys(|k| {
        if down {
            k.state[vk] |= 0x80;
            k.pressed_since_query[vk] = true;
        } else {
            k.state[vk] &= !0x80;
        }
    });
    let (x, y) = crate::user32::cursor_position();
    Some(Msg::new(
        hwnd,
        if down { dn } else { up },
        modifiers(),
        point_lparam(x, y),
    ))
}

/// The wheel turned by `notches` (positive away from the user). The point is in screen
/// coordinates, as Windows sends it.
pub fn pointer_wheel(hwnd: usize, notches: i32) -> Msg {
    let (x, y) = crate::user32::cursor_position();
    let delta = (notches * 120) as i16 as u16 as usize;
    Msg::new(
        hwnd,
        WM_MOUSEWHEEL,
        modifiers() | delta << 16,
        point_lparam(x, y),
    )
}

/// `MapVirtualKey`: type 0 virtual key to scan code, 1 scan code to virtual key (left/right
/// keys generic), 2 virtual key to unshifted character, 3 scan code to virtual key (left/right
/// told apart). A scan code with an `0xE0` high byte is an extended key. 0 when unmapped.
pub fn map_virtual_key(code: u32, kind: u32) -> u32 {
    match kind {
        0 | 4 => {
            let vk = match code {
                0x10 => 0xA0,
                0x11 => 0xA2,
                0x12 => 0xA4,
                v => v,
            };
            let (scan, ext) = vk_scan(vk as u8);
            if scan == 0 {
                0
            } else if ext && kind == 4 {
                0xE000 | scan as u32
            } else {
                scan as u32
            }
        }
        1 | 3 | 5 => {
            let ext = code & 0xFF00 == 0xE000 || code & 0xFF00 == 0xE100;
            let scan = (code & 0xFF) as u8;
            let found = (1..=126u32)
                .filter_map(evdev_key)
                .find(|&(_, s, e)| s == scan && e == ext)
                .or_else(|| {
                    (1..=126u32)
                        .filter_map(evdev_key)
                        .find(|&(_, s, e)| s == scan && !e)
                });
            let Some((vk, _, _)) = found else {
                return 0;
            };
            if kind == 3 {
                return vk as u32;
            }
            match vk {
                0xA0 | 0xA1 => 0x10,
                0xA2 | 0xA3 => 0x11,
                0xA4 | 0xA5 => 0x12,
                v => v as u32,
            }
        }
        2 => char_for(code as u8, false, false)
            .filter(|&c| c >= 32)
            .map_or(0, |c| match c as u8 {
                b'a'..=b'z' => c as u32 - 32,
                _ => c as u32,
            }),
        _ => 0,
    }
}

/// `ToUnicode` over a 256-byte key state array (bit 7 down, bit 0 toggled): one unit or 0.
pub fn to_unicode(vk: u32, state: Option<&[u8]>) -> Option<u16> {
    let bit = |v: usize, m: u8| state.is_some_and(|s| s.get(v).is_some_and(|b| b & m != 0));
    let shift = bit(VK_SHIFT, 0x80) || bit(VK_LSHIFT, 0x80) || bit(VK_RSHIFT, 0x80);
    if bit(VK_CONTROL, 0x80) && !bit(VK_MENU, 0x80) {
        return None;
    }
    char_for(vk as u8, shift, bit(VK_CAPITAL, 1))
}

// ---- raw input ----

pub const WM_INPUT: u32 = 0x00FF;
/// The handles `GetRawInputDeviceList` reports.
pub const RAW_KEYBOARD: usize = 0x0010_0001;
pub const RAW_MOUSE: usize = 0x0010_0002;
const RIDEV_REMOVE: u32 = 0x01;
const RIDEV_PAGEONLY: u32 = 0x20;
const RIDEV_NOLEGACY: u32 = 0x30;
const RIDEV_INPUTSINK: u32 = 0x100;
const RIDEV_EXCLUDE: u32 = 0x10;

/// A registered raw input device class (`RAWINPUTDEVICE`): `(flags, target window)`.
#[derive(Clone, Copy, Default)]
struct Reg {
    flags: u32,
    target: usize,
    on: bool,
}

#[derive(Default)]
struct Raw {
    keyboard: Reg,
    mouse: Reg,
    next: usize,
    /// `HRAWINPUT` handle to its `RAWINPUT` bytes, oldest first.
    queue: Vec<(usize, Vec<u8>)>,
    last: Option<(i32, i32)>,
}

static RAW: Mutex<Option<Raw>> = Mutex::new(None);

fn raw<R>(f: impl FnOnce(&mut Raw) -> R) -> R {
    f(RAW
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(Raw::default))
}

/// `RegisterRawInputDevices` over `count` 16-byte `RAWINPUTDEVICE` records: the mouse (usage page 1,
/// usage 2) and keyboard (usage 6) classes, or the whole page 1 with `RIDEV_PAGEONLY`.
///
/// # Safety
/// `devices` must point to `count` readable records.
pub unsafe fn register_raw(devices: *const u8, count: u32) {
    for i in 0..count as usize {
        let d = devices.add(i * 16);
        let page = (d as *const u16).read_unaligned();
        let usage = (d.add(2) as *const u16).read_unaligned();
        let flags = (d.add(4) as *const u32).read_unaligned();
        let target = (d.add(8) as *const usize).read_unaligned();
        if page != 1 {
            continue;
        }
        let reg = Reg {
            flags,
            target,
            on: flags & RIDEV_REMOVE == 0 && flags & RIDEV_EXCLUDE == 0,
        };
        let all = flags & RIDEV_PAGEONLY != 0;
        raw(|r| {
            if all || usage == 6 {
                r.keyboard = reg;
            }
            if all || usage == 2 {
                r.mouse = reg;
            }
        });
    }
}

/// The two devices `GetRawInputDeviceList` reports: `(handle, RIM_TYPE*)`.
pub fn raw_devices() -> [(usize, u32); 2] {
    [(RAW_MOUSE, 0), (RAW_KEYBOARD, 1)]
}

/// `RID_DEVICE_INFO` (32 bytes) of a device.
pub fn raw_device_info(dev: usize) -> Option<[u8; 32]> {
    let mut b = [0u8; 32];
    let w = |b: &mut [u8; 32], o: usize, v: u32| b[o..o + 4].copy_from_slice(&v.to_le_bytes());
    w(&mut b, 0, 32);
    match dev {
        RAW_KEYBOARD => {
            w(&mut b, 4, 1);
            w(&mut b, 8, 7); // enhanced 101/102-key
            w(&mut b, 16, 12);
            w(&mut b, 20, 3);
            w(&mut b, 24, 104);
        }
        RAW_MOUSE => {
            w(&mut b, 4, 0);
            w(&mut b, 8, 1);
            w(&mut b, 12, 3);
            w(&mut b, 16, 125);
        }
        _ => return None,
    }
    Some(b)
}

/// The `WM_INPUT` for a legacy message, and whether the legacy message is dropped
/// (`RIDEV_NOLEGACY`). `None` when no raw device class covers the message.
pub fn raw_input_for(m: &Msg) -> Option<(Msg, bool)> {
    let u32b = |v: u32| v.to_le_bytes();
    let (is_kb, reg_of): (bool, fn(&Raw) -> Reg) = match m.message {
        WM_KEYDOWN | WM_KEYUP | WM_SYSKEYDOWN | WM_SYSKEYUP => (true, |r| r.keyboard),
        WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONDOWN | WM_RBUTTONUP
        | WM_MBUTTONDOWN | WM_MBUTTONUP | WM_MOUSEWHEEL => (false, |r| r.mouse),
        _ => return None,
    };
    raw(|r| {
        let reg = reg_of(r);
        if !reg.on {
            return None;
        }
        let mut b = Vec::with_capacity(48);
        b.extend(u32b(if is_kb { 1 } else { 0 })); // RIM_TYPEKEYBOARD / RIM_TYPEMOUSE
        b.extend(u32b(if is_kb { 40 } else { 48 }));
        b.extend((if is_kb { RAW_KEYBOARD } else { RAW_MOUSE } as u64).to_le_bytes());
        b.extend(0u64.to_le_bytes()); // wParam: RIM_INPUT
        if is_kb {
            let up = m.message == WM_KEYUP || m.message == WM_SYSKEYUP;
            let scan = (m.lparam >> 16) as u16 & 0xFF;
            let ext = m.lparam >> 24 & 1 != 0;
            b.extend(scan.to_le_bytes());
            b.extend((up as u16 | (ext as u16) << 1).to_le_bytes());
            b.extend(0u16.to_le_bytes());
            b.extend((m.wparam as u16).to_le_bytes());
            b.extend(u32b(m.message));
            b.extend(u32b(0));
        } else {
            let x = (m.lparam & 0xFFFF) as i16 as i32;
            let y = (m.lparam >> 16 & 0xFFFF) as i16 as i32;
            let (mut flags, mut data) = (0u16, 0u16);
            let (mut dx, mut dy) = (0, 0);
            match m.message {
                WM_MOUSEMOVE => {
                    if let Some((px, py)) = r.last {
                        (dx, dy) = (x - px, y - py);
                    }
                }
                WM_LBUTTONDOWN => flags = 1,
                WM_LBUTTONUP => flags = 2,
                WM_RBUTTONDOWN => flags = 4,
                WM_RBUTTONUP => flags = 8,
                WM_MBUTTONDOWN => flags = 0x10,
                WM_MBUTTONUP => flags = 0x20,
                _ => {
                    flags = 0x400;
                    data = (m.wparam >> 16) as u16;
                }
            }
            r.last = Some((x, y));
            if m.message == WM_MOUSEMOVE && dx == 0 && dy == 0 {
                return None;
            }
            b.extend(0u16.to_le_bytes()); // usFlags: relative
            b.extend(0u16.to_le_bytes());
            b.extend(flags.to_le_bytes());
            b.extend(data.to_le_bytes());
            b.extend(u32b(0));
            b.extend(dx.to_le_bytes());
            b.extend(dy.to_le_bytes());
            b.extend(u32b(0));
        }
        r.next += 1;
        let handle = 0x2000_0000 + r.next;
        r.queue.push((handle, b));
        if r.queue.len() > 1024 {
            r.queue.remove(0);
        }
        let hwnd = if reg.target != 0 { reg.target } else { m.hwnd };
        let sink = reg.flags & RIDEV_INPUTSINK != 0;
        let _ = sink;
        Some((
            Msg::new(hwnd, WM_INPUT, 0, handle as isize),
            reg.flags & RIDEV_NOLEGACY == RIDEV_NOLEGACY,
        ))
    })
}

/// `GetRawInputData`: the `RAWINPUT` bytes of `handle` (`header_only`: just the 24-byte header).
pub fn raw_data(handle: usize, header_only: bool) -> Option<Vec<u8>> {
    raw(|r| {
        let (_, b) = r.queue.iter().find(|(h, _)| *h == handle)?;
        Some(if header_only {
            b[..24].to_vec()
        } else {
            b.clone()
        })
    })
}

// ---- NATIV64_KEY_SCRIPT ----

#[derive(Clone, Copy, Debug, PartialEq)]
enum Step {
    Key(u8, bool),
    Move(i32, i32),
    Button(bool),
    /// The window gains (true) or loses the focus.
    Focus(bool),
    /// The window is minimized (true) or restored.
    Minimize(bool),
}

struct Script {
    start: Option<Instant>,
    /// `(seconds, step)`, sorted; consumed from the front.
    steps: Vec<(f64, Step)>,
    next: usize,
}

static SCRIPT: Mutex<Option<Script>> = Mutex::new(None);

fn parse_script(text: &str) -> Vec<(f64, Step)> {
    let mut steps = Vec::new();
    for entry in text.split(',').map(str::trim).filter(|e| !e.is_empty()) {
        let Some((what, when)) = entry.split_once('@') else {
            eprintln!("nativ64: NATIV64_KEY_SCRIPT: bad entry {entry:?} skipped");
            continue;
        };
        let (at, dur) = match when.split_once('+') {
            Some((a, d)) => (a.parse::<f64>(), d.parse::<f64>().ok()),
            None => (when.parse::<f64>(), None),
        };
        let Ok(at) = at else {
            eprintln!("nativ64: NATIV64_KEY_SCRIPT: bad time in {entry:?} skipped");
            continue;
        };
        let parts: Vec<&str> = what.split(':').collect();
        match parts.as_slice() {
            [kind @ ("click" | "move"), x, y] => {
                let (Ok(x), Ok(y)) = (x.parse(), y.parse()) else {
                    eprintln!("nativ64: NATIV64_KEY_SCRIPT: bad point in {entry:?} skipped");
                    continue;
                };
                steps.push((at, Step::Move(x, y)));
                if *kind == "click" {
                    steps.push((at + 0.02, Step::Button(true)));
                    steps.push((at + dur.unwrap_or(0.1), Step::Button(false)));
                }
            }
            ["focus", v @ ("0" | "1")] => steps.push((at, Step::Focus(*v == "1"))),
            ["size", v @ ("min" | "restore")] => steps.push((at, Step::Minimize(*v == "min"))),
            [vk] => match u8::from_str_radix(vk, 16) {
                Ok(vk) => {
                    steps.push((at, Step::Key(vk, true)));
                    steps.push((at + dur.unwrap_or(0.15), Step::Key(vk, false)));
                }
                Err(_) => eprintln!("nativ64: NATIV64_KEY_SCRIPT: bad key in {entry:?} skipped"),
            },
            _ => eprintln!("nativ64: NATIV64_KEY_SCRIPT: bad entry {entry:?} skipped"),
        }
    }
    steps.sort_by(|a, b| a.0.total_cmp(&b.0));
    steps
}

/// The scripted messages due now for `hwnd` (empty without `NATIV64_KEY_SCRIPT`). The clock
/// starts at the first call.
pub fn poll_script(hwnd: usize) -> Vec<Msg> {
    static ENV: OnceLock<Option<String>> = OnceLock::new();
    let env = ENV.get_or_init(|| std::env::var("NATIV64_KEY_SCRIPT").ok());
    if env.is_none() {
        return Vec::new();
    }
    poll_script_at(hwnd, Instant::now(), env.clone())
}

fn poll_script_at(hwnd: usize, now: Instant, env: Option<String>) -> Vec<Msg> {
    let mut g = SCRIPT.lock().unwrap_or_else(|e| e.into_inner());
    if g.is_none() {
        let Some(text) = env else {
            return Vec::new();
        };
        *g = Some(Script {
            start: None,
            steps: parse_script(&text),
            next: 0,
        });
    }
    let s = g.as_mut().unwrap();
    let start = *s.start.get_or_insert(now);
    let t = now.saturating_duration_since(start);
    let mut out = Vec::new();
    while s.next < s.steps.len() && Duration::from_secs_f64(s.steps[s.next].0) <= t {
        let step = s.steps[s.next].1;
        s.next += 1;
        if std::env::var_os("NATIV64_KEY_SCRIPT_LOG").is_some() {
            eprintln!("nativ64: key script {:.2}s: {step:?}", t.as_secs_f64());
        }
        match step {
            Step::Key(vk, down) => out.extend(vk_event(hwnd, vk, down)),
            Step::Move(x, y) => out.push(pointer_move(hwnd, x, y)),
            Step::Button(down) => out.extend(pointer_button(hwnd, 0x110, down)),
            Step::Focus(on) => {
                if !on {
                    out.extend(release_all(hwnd));
                }
                out.push(Msg::new(hwnd, 0x0006, on as usize, 0));
            }
            Step::Minimize(min) => {
                out.extend(crate::windowing::size_message(hwnd, min));
                out.push(Msg::new(
                    hwnd,
                    0x0006,
                    (!min) as usize | (min as usize) << 16,
                    0,
                ));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_maps_letters_and_arrows() {
        assert_eq!(evdev_key(30), Some((b'A', 30, false)));
        assert_eq!(evdev_key(28), Some((0x0D, 28, false)));
        assert_eq!(evdev_key(103), Some((0x26, 0x48, true)));
        assert_eq!(vk_scan(0x26), (0x48, true));
        assert_eq!(evdev_key(0), None);
    }

    #[test]
    fn key_state_follows_events_and_sides() {
        let m = vk_event(7, 0xA0, true).unwrap();
        assert_eq!((m.message, m.wparam), (WM_KEYDOWN, 0xA0));
        assert!(key_state(VK_SHIFT as i32) < 0);
        assert!(key_state(VK_CONTROL as i32) >= 0);
        // A repeat carries the previous-state bit.
        let r = vk_event(7, 0xA0, true).unwrap();
        assert_ne!(r.lparam & (1 << 30), 0);
        let u = vk_event(7, 0xA0, false).unwrap();
        assert_eq!((u.message, u.lparam as u32 >> 30), (WM_KEYUP, 3));
        assert!(key_state(VK_SHIFT as i32) >= 0);
        assert!(vk_event(7, 0xA0, false).is_none());
    }

    #[test]
    fn async_state_reports_press_since_last_query() {
        let vk = 0x7B;
        vk_event(7, vk, true);
        vk_event(7, vk, false);
        assert_eq!(async_key_state(vk as i32) & 1, 1);
        assert_eq!(async_key_state(vk as i32), 0);
    }

    #[test]
    fn chars_follow_shift_and_caps() {
        assert_eq!(char_for(b'A', false, false), Some(b'a' as u16));
        assert_eq!(char_for(b'A', true, false), Some(b'A' as u16));
        assert_eq!(char_for(b'A', true, true), Some(b'a' as u16));
        assert_eq!(char_for(b'1', true, false), Some(b'!' as u16));
        assert_eq!(char_for(0xBA, true, false), Some(b':' as u16));
        assert_eq!(char_for(0x25, false, false), None);
        let m = Msg::new(5, WM_KEYDOWN, 0x20, 1);
        assert_eq!(
            translate(&m).map(|c| (c.message, c.wparam)),
            Some((WM_CHAR, 32))
        );
        assert!(translate(&Msg::new(5, WM_KEYUP, 0x20, 1)).is_none());
    }

    #[test]
    fn virtual_key_mapping_goes_both_ways() {
        assert_eq!(map_virtual_key(0x41, 0), 30);
        assert_eq!(map_virtual_key(30, 1), 0x41);
        assert_eq!(map_virtual_key(0x2A, 3), 0xA0);
        assert_eq!(map_virtual_key(0x2A, 1), 0x10);
        assert_eq!(map_virtual_key(0xE04B, 1), 0x25);
        assert_eq!(map_virtual_key(0x26, 4), 0xE048);
        assert_eq!(map_virtual_key(0x41, 2), 0x41);
        assert_eq!(map_virtual_key(0xBA, 2), b';' as u32);
        assert_eq!(map_virtual_key(0, 3), 0);
        let mut st = [0u8; 256];
        assert_eq!(to_unicode(0x41, Some(&st)), Some(b'a' as u16));
        st[VK_SHIFT] = 0x80;
        assert_eq!(to_unicode(0x41, Some(&st)), Some(b'A' as u16));
        assert_eq!(to_unicode(0x41, None), Some(b'a' as u16));
    }

    #[test]
    fn raw_input_follows_registration() {
        let down = Msg::new(5, WM_KEYDOWN, 0x41, 1 | 30 << 16);
        assert!(raw_input_for(&down).is_none());
        let mut dev = [0u8; 16];
        dev[0..2].copy_from_slice(&1u16.to_le_bytes());
        dev[2..4].copy_from_slice(&6u16.to_le_bytes());
        dev[4..8].copy_from_slice(&RIDEV_INPUTSINK.to_le_bytes());
        dev[8..16].copy_from_slice(&77usize.to_le_bytes());
        unsafe { register_raw(dev.as_ptr(), 1) };
        let (m, legacy_dropped) = raw_input_for(&down).unwrap();
        assert_eq!((m.hwnd, m.message, legacy_dropped), (77, WM_INPUT, false));
        let b = raw_data(m.lparam as usize, false).unwrap();
        assert_eq!(b.len(), 40);
        assert_eq!(u16::from_le_bytes([b[24], b[25]]), 30); // make code
        assert_eq!(u16::from_le_bytes([b[30], b[31]]), 0x41); // virtual key
        assert_eq!(raw_data(m.lparam as usize, true).unwrap().len(), 24);
        assert!(raw_data(1, false).is_none());
        assert_eq!(raw_device_info(RAW_MOUSE).unwrap()[4], 0);
        assert!(raw_device_info(3).is_none());
    }

    #[test]
    fn pointer_messages_pack_the_point() {
        let m = pointer_move(9, 100, 50);
        assert_eq!((m.message, m.lparam), (WM_MOUSEMOVE, 100 | 50 << 16));
        let d = pointer_button(9, 0x110, true).unwrap();
        assert_eq!(
            (d.message, d.wparam & MK_LBUTTON),
            (WM_LBUTTONDOWN, MK_LBUTTON)
        );
        assert!(key_state(VK_LBUTTON as i32) < 0);
        let u = pointer_button(9, 0x110, false).unwrap();
        assert_eq!((u.message, u.wparam & MK_LBUTTON), (WM_LBUTTONUP, 0));
        assert_eq!(pointer_wheel(9, -1).wparam >> 16, 0xFF88);
    }

    #[test]
    fn script_parses_and_fires_in_order() {
        let steps = parse_script("0d@2,click:10:20@1+0.5,zz@1,move:3:4");
        assert_eq!(steps.len(), 5);
        assert_eq!(steps[0], (1.0, Step::Move(10, 20)));
        assert_eq!(steps[2], (1.5, Step::Button(false)));
        assert_eq!(steps[3], (2.0, Step::Key(0x0d, true)));
        assert_eq!(steps[4], (2.15, Step::Key(0x0d, false)));
    }
}
