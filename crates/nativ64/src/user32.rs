//! `user32`: the wide-character window and message functions, and the display, cursor, keyboard
//! and clipboard queries a PC title makes. Windows and messages come from [`crate::windowing`]
//! (the ANSI layer lives in the `ext_ms_win_rtcore_ntuser_*` modules); this file converts the
//! UTF-16 arguments and adds the rest.
//!
//! The machine has one primary monitor, `\\.\DISPLAY1`, 1920x1080 at 60 Hz (also offered at
//! 1280x720, 2560x1440 and 3840x2160; 32 bits per pixel), whatever the host really has. The
//! cursor sits at the centre of it and moves only through `SetCursorPos`; `ClipCursor` is
//! accepted and not enforced; `ShowCursor` keeps its display counter. There is no keyboard
//! state (every key is up), no clipboard (`OpenClipboard` fails), no raw input devices, no
//! timers that fire (`SetTimer` returns an id, `WM_TIMER` is never posted) and no dialogs:
//! `DialogBoxParam*` fail and `MessageBox*` log the text to stderr and answer `IDOK`.
//! `GetWindowLong*` keeps what `SetWindowLong*` stored in a side table (a missing value is 0).

use crate::api_ms_win_core_errorhandling::set_last_error;
use crate::handles::{name_a, name_w};
use crate::windowing::{self, Msg, WndClassExA};
use std::collections::HashMap;
use std::ffi::CString;
use std::sync::atomic::{AtomicI32, AtomicU32, AtomicUsize, Ordering};
use std::sync::Mutex;

const ERROR_INVALID_PARAMETER: u32 = 87;
const ERROR_INVALID_WINDOW_HANDLE: u32 = 1400;
const ERROR_ACCESS_DENIED: u32 = 5;
const ERROR_INSUFFICIENT_BUFFER: u32 = 122;
const WM_QUIT: u32 = 0x0012;
const PM_REMOVE: u32 = 1;
const WAIT_TIMEOUT: u32 = 258;

/// The one monitor.
const MONITOR: usize = 0x0001_FF01;
const DESKTOP: usize = 0x0001_FF00;
const WINDOW_STATION: usize = 0x0001_FF02;
const SCREEN: (i32, i32) = (1920, 1080);
const MODES: [(u32, u32, u32); 4] = [
    (1920, 1080, 60),
    (1280, 720, 60),
    (2560, 1440, 60),
    (3840, 2160, 60),
];

static CURSOR: Mutex<(i32, i32)> = Mutex::new((960, 540));
/// The pointer position (screen coordinates) the window backend last reported.
pub fn set_cursor_position(x: i32, y: i32) {
    *CURSOR.lock().unwrap_or_else(|e| e.into_inner()) =
        (x.clamp(0, SCREEN.0 - 1), y.clamp(0, SCREEN.1 - 1));
}
pub fn cursor_position() -> (i32, i32) {
    *CURSOR.lock().unwrap_or_else(|e| e.into_inner())
}
static CURSOR_COUNT: AtomicI32 = AtomicI32::new(0);
static NEXT_MESSAGE: AtomicU32 = AtomicU32::new(0xC100);
static NEXT_HANDLE: AtomicUsize = AtomicUsize::new(0x0002_0000);
static NEXT_TIMER: AtomicUsize = AtomicUsize::new(1);
static LONGS: Mutex<Option<HashMap<(usize, i32), isize>>> = Mutex::new(None);
static MESSAGE_NAMES: Mutex<Vec<(String, u32)>> = Mutex::new(Vec::new());

fn fake_handle() -> usize {
    NEXT_HANDLE.fetch_add(2, Ordering::Relaxed)
}

#[repr(C)]
pub struct WndClassExW {
    pub cb_size: u32,
    pub style: u32,
    pub wnd_proc: usize,
    pub cb_cls_extra: i32,
    pub cb_wnd_extra: i32,
    pub h_instance: usize,
    pub h_icon: usize,
    pub h_cursor: usize,
    pub hbr_background: usize,
    pub menu_name: *const u16,
    pub class_name: *const u16,
    pub h_icon_sm: usize,
}

#[repr(C)]
pub struct WndClassW {
    pub style: u32,
    pub wnd_proc: usize,
    pub cb_cls_extra: i32,
    pub cb_wnd_extra: i32,
    pub h_instance: usize,
    pub h_icon: usize,
    pub h_cursor: usize,
    pub hbr_background: usize,
    pub menu_name: *const u16,
    pub class_name: *const u16,
}

/// A class or window name argument: an atom (pointer below 64 KiB) or a UTF-16 string.
enum Name {
    Atom(usize),
    Text(CString),
    None,
}

impl Name {
    unsafe fn from_w(p: *const u16) -> Name {
        if p.is_null() {
            Name::None
        } else if (p as usize) < 0x10000 {
            Name::Atom(p as usize)
        } else {
            let s = name_w(p).unwrap_or_default().replace('\0', "");
            Name::Text(CString::new(s).unwrap_or_default())
        }
    }
    fn ptr(&self) -> *const u8 {
        match self {
            Name::Atom(a) => *a as *const u8,
            Name::Text(c) => c.as_ptr().cast(),
            Name::None => std::ptr::null(),
        }
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn register(
    style: u32,
    proc_: usize,
    ci: i32,
    wi: i32,
    inst: usize,
    icon: usize,
    cursor: usize,
    brush: usize,
    class: *const u16,
    small: usize,
) -> u16 {
    let name = Name::from_w(class);
    let wc = WndClassExA {
        cb_size: std::mem::size_of::<WndClassExA>() as u32,
        style,
        wnd_proc: proc_,
        cb_cls_extra: ci,
        cb_wnd_extra: wi,
        h_instance: inst,
        h_icon: icon,
        h_cursor: cursor,
        hbr_background: brush,
        menu_name: std::ptr::null(),
        class_name: name.ptr(),
        h_icon_sm: small,
    };
    windowing::register_class(&wc)
}

fn rect_write(out: *mut i32, l: i32, t: i32, r: i32, b: i32) {
    unsafe {
        out.write_unaligned(l);
        out.add(1).write_unaligned(t);
        out.add(2).write_unaligned(r);
        out.add(3).write_unaligned(b);
    }
}

unsafe fn rect_read(p: *const i32) -> [i32; 4] {
    [
        p.read_unaligned(),
        p.add(1).read_unaligned(),
        p.add(2).read_unaligned(),
        p.add(3).read_unaligned(),
    ]
}

/// `GetMessage`: waits (1 ms polls) for a message; false (0) on `WM_QUIT`.
unsafe fn get_message(msg: *mut Msg, hwnd: usize, min: u32, max: u32) -> i32 {
    if msg.is_null() {
        set_last_error(998);
        return -1;
    }
    loop {
        if windowing::peek_message(msg, hwnd, min, max, PM_REMOVE) {
            return ((*msg).message != WM_QUIT) as i32;
        }
        if hwnd != 0 && hwnd != usize::MAX && windowing::window_info(hwnd).is_none() {
            return -1;
        }
        crate::handles::suspend::blocking(|| {
            std::thread::sleep(std::time::Duration::from_millis(1))
        });
    }
}

/// Waits for `handles` (or a queued message when `QS_*` input bits are set) up to `ms`.
unsafe fn msg_wait(count: u32, handles: *const usize, wait_all: i32, ms: u32, mask: u32) -> u32 {
    let start = std::time::Instant::now();
    loop {
        let mut probe = Msg::default();
        if mask != 0 && windowing::peek_message(&mut probe, 0, 0, 0, 0) {
            return count; // WAIT_OBJECT_0 + count
        }
        if count > 0 {
            let r =
                crate::api_ms_win_core_synch::WaitForMultipleObjects(count, handles, wait_all, 0);
            if r != WAIT_TIMEOUT {
                return r;
            }
        }
        if ms != 0xFFFF_FFFF && start.elapsed().as_millis() >= ms as u128 {
            return WAIT_TIMEOUT;
        }
        crate::handles::suspend::blocking(|| {
            std::thread::sleep(std::time::Duration::from_millis(1))
        });
    }
}

fn metric(i: i32) -> i32 {
    match i {
        0 | 16 | 61 | 78 => SCREEN.0, // CXSCREEN, CXFULLSCREEN, CXMAXIMIZED(approx), CXVIRTUALSCREEN
        1 | 17 | 62 | 79 => SCREEN.1, // CYSCREEN, CYFULLSCREEN, CYMAXIMIZED, CYVIRTUALSCREEN
        11..=14 => 32,                // icon and cursor sizes
        15 => 20,                     // CYMENU
        2 | 3 => 17,                  // scrollbar arrows
        4 => 23,                      // CYCAPTION
        5 | 6 | 7 | 8 | 32 | 33 => 1 + (i >= 32) as i32 * 7, // borders, frame
        19 | 43 | 75 => 1,            // MOUSEPRESENT, CMOUSEBUTTONS, MOUSEWHEELPRESENT
        21 | 22 | 34 | 35 | 36 | 37 => 100, // misc sizes (MINTRACK etc.)
        76 | 77 => 0,                 // XVIRTUALSCREEN, YVIRTUALSCREEN
        80 => 1,                      // CMONITORS
        81 => 1,                      // SAMEDISPLAYFORMAT
        49 | 50 => 16,                // SMICON, small icons
        _ => 0,
    }
}

fn mode(index: u32) -> Option<(u32, u32, u32)> {
    match index {
        // ENUM_CURRENT_SETTINGS (-1) and ENUM_REGISTRY_SETTINGS (-2).
        0xFFFF_FFFF | 0xFFFF_FFFE => Some(MODES[0]),
        i => MODES.get(i as usize).copied(),
    }
}

/// Fills a DEVMODE with `m`. `wide`: DEVMODEW (220 bytes) else DEVMODEA (156).
unsafe fn fill_devmode(dm: *mut u8, m: (u32, u32, u32), wide: bool) {
    let (size, size_at, fields_at, bpp_at) = if wide {
        (220, 68, 72, 168)
    } else {
        (156, 36, 40, 104)
    };
    std::ptr::write_bytes(dm, 0, size);
    let dev = b"\\\\.\\DISPLAY1";
    for (i, &c) in dev.iter().enumerate() {
        if wide {
            (dm as *mut u16).add(i).write_unaligned(c as u16);
        } else {
            *dm.add(i) = c;
        }
    }
    (dm.add(size_at) as *mut u16).write_unaligned(size as u16);
    // DM_BITSPERPEL | DM_PELSWIDTH | DM_PELSHEIGHT | DM_DISPLAYFREQUENCY
    (dm.add(fields_at) as *mut u32)
        .write_unaligned(0x0004_0000 | 0x0008_0000 | 0x0010_0000 | 0x0040_0000);
    for (k, v) in [32, m.0, m.1, 0, m.2].into_iter().enumerate() {
        (dm.add(bpp_at + 4 * k) as *mut u32).write_unaligned(v);
    }
}

unsafe fn monitor_info(info: *mut u8, wide: bool) -> i32 {
    if info.is_null() {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    }
    let cb = (info as *const u32).read_unaligned();
    if cb != 40 && cb != 72 {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    }
    rect_write(info.add(4) as *mut i32, 0, 0, SCREEN.0, SCREEN.1);
    rect_write(info.add(20) as *mut i32, 0, 0, SCREEN.0, SCREEN.1);
    (info.add(36) as *mut u32).write_unaligned(1); // MONITORINFOF_PRIMARY
    if cb == 72 {
        let dev = b"\\\\.\\DISPLAY1\0";
        for (i, &c) in dev.iter().enumerate() {
            if wide {
                (info.add(40) as *mut u16).add(i).write_unaligned(c as u16);
            } else {
                *info.add(40 + i) = c;
            }
        }
    }
    1
}

/// `GWLP_WNDPROC`: the window procedure, read and replaced (subclassing) for real.
const GWLP_WNDPROC: i32 = -4;

fn long_key(hwnd: usize, index: i32) -> (usize, i32) {
    (hwnd, index)
}

fn get_long(hwnd: usize, index: i32) -> isize {
    if windowing::window_info(hwnd).is_none() {
        set_last_error(ERROR_INVALID_WINDOW_HANDLE);
        return 0;
    }
    if index == GWLP_WNDPROC {
        return windowing::window_proc(hwnd).unwrap_or(0) as isize;
    }
    LONGS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .and_then(|m| m.get(&long_key(hwnd, index)).copied())
        .unwrap_or(0)
}

fn set_long(hwnd: usize, index: i32, value: isize) -> isize {
    if windowing::window_info(hwnd).is_none() {
        set_last_error(ERROR_INVALID_WINDOW_HANDLE);
        return 0;
    }
    if index == GWLP_WNDPROC {
        return windowing::set_window_proc(hwnd, value as usize).unwrap_or(0) as isize;
    }
    LONGS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(HashMap::new)
        .insert(long_key(hwnd, index), value)
        .unwrap_or(0)
}

unsafe fn message_box(text: *const u16, caption: *const u16) -> i32 {
    eprintln!(
        "nativ64: MessageBox \"{}\": {}",
        name_w(caption).unwrap_or_default(),
        name_w(text).unwrap_or_default()
    );
    1 // IDOK
}

unsafe fn message_box_a(text: *const u8, caption: *const u8) -> i32 {
    eprintln!(
        "nativ64: MessageBox \"{}\": {}",
        name_a(caption).unwrap_or_default(),
        name_a(text).unwrap_or_default()
    );
    1
}

win32! {
    module "user32";
    // ---- classes, windows, messages ----
    Native fn RegisterClassExW(wc: *const WndClassExW) -> u16 {
        if wc.is_null() || (*wc).cb_size as usize != std::mem::size_of::<WndClassExW>() {
            set_last_error(ERROR_INVALID_PARAMETER);
            return 0;
        }
        let c = &*wc;
        register(c.style, c.wnd_proc, c.cb_cls_extra, c.cb_wnd_extra, c.h_instance, c.h_icon, c.h_cursor, c.hbr_background, c.class_name, c.h_icon_sm)
    }
    Native fn RegisterClassW(wc: *const WndClassW) -> u16 {
        if wc.is_null() {
            set_last_error(ERROR_INVALID_PARAMETER);
            return 0;
        }
        let c = &*wc;
        register(c.style, c.wnd_proc, c.cb_cls_extra, c.cb_wnd_extra, c.h_instance, c.h_icon, c.h_cursor, c.hbr_background, c.class_name, 0)
    }
    // Classes are never released: the call succeeds for a name that was registered.
    Native fn UnregisterClassW(_class: *const u16, _instance: usize) -> i32 { 1 }
    Native fn CreateWindowExW(ex_style: u32, class: *const u16, name: *const u16, style: u32,
        x: i32, y: i32, w: i32, h: i32, parent: usize, menu: usize, instance: usize, param: usize) -> usize {
        let class = Name::from_w(class);
        let title = Name::from_w(name);
        windowing::create_window(ex_style, class.ptr(), title.ptr(), style, x, y, w, h, parent, menu, instance, param)
    }
    Native fn DefWindowProcW(hwnd: usize, msg: u32, w: usize, l: isize) -> isize {
        windowing::def_window_proc(hwnd, msg, w, l)
    }
    Native fn CallWindowProcW(proc_addr: usize, hwnd: usize, msg: u32, w: usize, l: isize) -> isize {
        windowing::call_window_proc(proc_addr, hwnd, msg, w, l)
    }
    Native fn DestroyWindow(hwnd: usize) -> i32 {
        if crate::log::on(crate::log::LIFE) {
            eprintln!("nativ64: DestroyWindow {hwnd:#x}");
        }
        windowing::destroy_window(hwnd) as i32
    }
    Native fn PeekMessageW(msg: *mut Msg, hwnd: usize, min: u32, max: u32, flags: u32) -> i32 {
        windowing::peek_message(msg, hwnd, min, max, flags) as i32
    }
    Native fn GetMessageW(msg: *mut Msg, hwnd: usize, min: u32, max: u32) -> i32 {
        get_message(msg, hwnd, min, max)
    }
    Native fn DispatchMessageW(msg: *const Msg) -> isize { windowing::dispatch_message(msg) }
    Native fn SendMessageW(hwnd: usize, msg: u32, w: usize, l: isize) -> isize {
        windowing::send_message(hwnd, msg, w, l)
    }
    Native fn SendMessageTimeoutA(hwnd: usize, msg: u32, w: usize, l: isize, _flags: u32, _timeout: u32, result: *mut usize) -> isize {
        let r = windowing::send_message(hwnd, msg, w, l);
        if !result.is_null() {
            result.write_unaligned(r as usize);
        }
        1
    }
    Native fn PostThreadMessageW(thread: u32, msg: u32, w: usize, l: isize) -> i32 {
        if thread == windowing::current_thread() {
            return windowing::post_message(0, msg, w, l) as i32;
        }
        set_last_error(ERROR_INVALID_PARAMETER);
        0
    }
    Native fn PostQuitMessage(code: i32) {
        if crate::log::on(crate::log::LIFE) {
            eprintln!("nativ64: PostQuitMessage {code}");
        }
        windowing::post_message(0, WM_QUIT, code as usize, 0);
    }
    Native fn MsgWaitForMultipleObjects(count: u32, handles: *const usize, wait_all: i32, ms: u32, mask: u32) -> u32 {
        msg_wait(count, handles, wait_all, ms, mask)
    }
    Native fn MsgWaitForMultipleObjectsEx(count: u32, handles: *const usize, ms: u32, mask: u32, _flags: u32) -> u32 {
        msg_wait(count, handles, 0, ms, mask)
    }
    Native fn RegisterWindowMessageA(name: *const u8) -> u32 {
        let Some(n) = name_a(name) else {
            set_last_error(ERROR_INVALID_PARAMETER);
            return 0;
        };
        let mut v = MESSAGE_NAMES.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, id)) = v.iter().find(|(s, _)| *s == n) {
            return *id;
        }
        let id = NEXT_MESSAGE.fetch_add(1, Ordering::Relaxed);
        v.push((n, id));
        id
    }
    Native fn IsWindowVisible(hwnd: usize) -> i32 {
        windowing::window_info(hwnd).is_some_and(|(v, ..)| v) as i32
    }
    Native fn IsIconic(hwnd: usize) -> i32 {
        windowing::window_info(hwnd).is_some_and(|(_, _, _, min)| min) as i32
    }
    Native fn GetParent(hwnd: usize) -> usize { windowing::window_info(hwnd).map_or(0, |i| i.1) }
    Native fn GetTopWindow(_parent: usize) -> usize {
        windowing::top_level_windows().first().copied().unwrap_or(0)
    }
    Native fn GetWindowThreadProcessId(hwnd: usize, pid: *mut u32) -> u32 {
        let Some((_, _, tid, _)) = windowing::window_info(hwnd) else {
            set_last_error(ERROR_INVALID_WINDOW_HANDLE);
            return 0;
        };
        if !pid.is_null() {
            pid.write_unaligned(std::process::id());
        }
        tid
    }
    Native fn EnumWindows(proc_: Option<unsafe extern "win64" fn(usize, isize) -> i32>, param: isize) -> i32 {
        let Some(f) = proc_ else {
            set_last_error(ERROR_INVALID_PARAMETER);
            return 0;
        };
        for h in windowing::top_level_windows() {
            if f(h, param) == 0 {
                break;
            }
        }
        1
    }
    // The client rectangle starts at 0,0; the window rectangle is in screen coordinates.
    Native fn GetClientRect(hwnd: usize, out: *mut i32) -> i32 {
        match (windowing::window_rect(hwnd), out.is_null()) {
            (Some((_, _, w, h)), false) => {
                rect_write(out, 0, 0, w, h);
                1
            }
            _ => {
                set_last_error(ERROR_INVALID_WINDOW_HANDLE);
                0
            }
        }
    }
    Native fn GetWindowRect(hwnd: usize, out: *mut i32) -> i32 {
        match (windowing::window_rect(hwnd), out.is_null()) {
            (Some((x, y, w, h)), false) => {
                rect_write(out, x, y, x + w, y + h);
                1
            }
            _ => {
                set_last_error(ERROR_INVALID_WINDOW_HANDLE);
                0
            }
        }
    }
    Native fn GetWindowPlacement(hwnd: usize, out: *mut u8) -> i32 {
        // WINDOWPLACEMENT (44 bytes): length, flags, showCmd, ptMinPosition, ptMaxPosition, rcNormalPosition.
        let (Some((x, y, w, h)), false) = (windowing::window_rect(hwnd), out.is_null()) else {
            set_last_error(ERROR_INVALID_WINDOW_HANDLE);
            return 0;
        };
        std::ptr::write_bytes(out, 0, 44);
        (out as *mut u32).write_unaligned(44);
        (out.add(8) as *mut u32).write_unaligned(if windowing::window_info(hwnd).is_some_and(|i| i.0) { 1 } else { 0 });
        rect_write(out.add(28) as *mut i32, x, y, x + w, y + h);
        1
    }
    Native fn MoveWindow(hwnd: usize, x: i32, y: i32, w: i32, h: i32, _repaint: i32) -> i32 {
        windowing::set_window_rect(hwnd, x, y, w, h) as i32
    }
    // flags: SWP_NOSIZE 1, SWP_NOMOVE 2.
    Native fn SetWindowPos(hwnd: usize, _after: usize, x: i32, y: i32, w: i32, h: i32, flags: u32) -> i32 {
        let Some((ox, oy, ow, oh)) = windowing::window_rect(hwnd) else {
            set_last_error(ERROR_INVALID_WINDOW_HANDLE);
            return 0;
        };
        let (nx, ny) = if flags & 2 != 0 { (ox, oy) } else { (x, y) };
        let (nw, nh) = if flags & 1 != 0 { (ow, oh) } else { (w, h) };
        windowing::set_window_rect(hwnd, nx, ny, nw, nh) as i32
    }
    Native fn UpdateWindow(hwnd: usize) -> i32 { windowing::window_info(hwnd).is_some() as i32 }
    Native fn ValidateRect(_hwnd: usize, _rect: *const i32) -> i32 { 1 }
    Native fn SetWindowTextW(hwnd: usize, _text: *const u16) -> i32 { windowing::window_info(hwnd).is_some() as i32 }
    Native fn GetWindowLongA(hwnd: usize, index: i32) -> i32 { get_long(hwnd, index) as i32 }
    Native fn GetWindowLongPtrW(hwnd: usize, index: i32) -> isize { get_long(hwnd, index) }
    Native fn SetWindowLongA(hwnd: usize, index: i32, v: i32) -> i32 { set_long(hwnd, index, v as isize) as i32 }
    Native fn SetWindowLongPtrA(hwnd: usize, index: i32, v: isize) -> isize { set_long(hwnd, index, v) }
    Native fn SetWindowLongPtrW(hwnd: usize, index: i32, v: isize) -> isize { set_long(hwnd, index, v) }
    // Windows have no frame here: the client area is the window.
    Native fn AdjustWindowRect(_rect: *mut i32, _style: u32, _menu: i32) -> i32 { 1 }
    Native fn AdjustWindowRectExForDpi(_rect: *mut i32, _style: u32, _menu: i32, _ex: u32, _dpi: u32) -> i32 { 1 }
    Native fn ClientToScreen(hwnd: usize, pt: *mut i32) -> i32 {
        let Some((x, y, _, _)) = windowing::window_rect(hwnd) else {
            set_last_error(ERROR_INVALID_WINDOW_HANDLE);
            return 0;
        };
        pt.write_unaligned(pt.read_unaligned() + x);
        pt.add(1).write_unaligned(pt.add(1).read_unaligned() + y);
        1
    }
    Native fn ScreenToClient(hwnd: usize, pt: *mut i32) -> i32 {
        let Some((x, y, _, _)) = windowing::window_rect(hwnd) else {
            set_last_error(ERROR_INVALID_WINDOW_HANDLE);
            return 0;
        };
        pt.write_unaligned(pt.read_unaligned() - x);
        pt.add(1).write_unaligned(pt.add(1).read_unaligned() - y);
        1
    }
    Native fn GetDC(_hwnd: usize) -> usize { 0x0001_FF10 }
    Native fn ReleaseDC(_hwnd: usize, _dc: usize) -> i32 { 1 }
    // ---- rectangles ----
    Native fn CopyRect(dst: *mut i32, src: *const i32) -> i32 {
        if dst.is_null() || src.is_null() { return 0; }
        let r = rect_read(src);
        rect_write(dst, r[0], r[1], r[2], r[3]);
        1
    }
    Native fn InflateRect(rect: *mut i32, dx: i32, dy: i32) -> i32 {
        if rect.is_null() { return 0; }
        let r = rect_read(rect);
        rect_write(rect, r[0] - dx, r[1] - dy, r[2] + dx, r[3] + dy);
        1
    }
    Native fn OffsetRect(rect: *mut i32, dx: i32, dy: i32) -> i32 {
        if rect.is_null() { return 0; }
        let r = rect_read(rect);
        rect_write(rect, r[0] + dx, r[1] + dy, r[2] + dx, r[3] + dy);
        1
    }
    // The union of two rectangles; an empty one (right <= left or bottom <= top) is ignored.
    Native fn UnionRect(dst: *mut i32, a: *const i32, b: *const i32) -> i32 {
        if dst.is_null() || a.is_null() || b.is_null() { return 0; }
        let (a, b) = (rect_read(a), rect_read(b));
        let empty = |r: &[i32; 4]| r[2] <= r[0] || r[3] <= r[1];
        let out = match (empty(&a), empty(&b)) {
            (true, true) => {
                rect_write(dst, 0, 0, 0, 0);
                return 0;
            }
            (true, false) => b,
            (false, true) => a,
            _ => [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])],
        };
        rect_write(dst, out[0], out[1], out[2], out[3]);
        1
    }
    // The point is passed by value as one 64-bit register (x low, y high).
    Native fn PtInRect(rect: *const i32, pt: i64) -> i32 {
        if rect.is_null() { return 0; }
        let r = rect_read(rect);
        let (x, y) = (pt as i32, (pt >> 32) as i32);
        (x >= r[0] && x < r[2] && y >= r[1] && y < r[3]) as i32
    }
    // ---- metrics and display ----
    Native fn GetSystemMetrics(index: i32) -> i32 { metric(index) }
    // SPI_GETWORKAREA (0x30); a few flags report their plain default; anything else fails.
    Native fn SystemParametersInfoW(action: u32, param: u32, pv: *mut u8, _winini: u32) -> i32 {
        match action {
            0x30 if !pv.is_null() => {
                rect_write(pv as *mut i32, 0, 0, SCREEN.0, SCREEN.1);
                1
            }
            0x10 | 0x0E | 0x2000 | 0x2001 | 0x2002 => {
                // SPI_GETSCREENSAVEACTIVE / GETSNAPTODEFBUTTON / foreground lock: a zero BOOL / DWORD.
                if !pv.is_null() {
                    (pv as *mut u32).write_unaligned(0);
                }
                1
            }
            0x68 if !pv.is_null() => {
                (pv as *mut u32).write_unaligned(3); // SPI_GETWHEELSCROLLLINES
                1
            }
            _ => {
                let _ = param;
                set_last_error(ERROR_INVALID_PARAMETER);
                0
            }
        }
    }
    Native fn EnumDisplayMonitors(_dc: usize, _clip: *const i32, proc_: Option<unsafe extern "win64" fn(usize, usize, *const i32, isize) -> i32>, data: isize) -> i32 {
        let Some(f) = proc_ else {
            set_last_error(ERROR_INVALID_PARAMETER);
            return 0;
        };
        let r = [0, 0, SCREEN.0, SCREEN.1];
        f(MONITOR, 0, r.as_ptr(), data);
        1
    }
    Native fn GetMonitorInfoW(_m: usize, info: *mut u8) -> i32 { monitor_info(info, true) }
    Native fn GetMonitorInfoA(_m: usize, info: *mut u8) -> i32 { monitor_info(info, false) }
    Native fn MonitorFromPoint(_pt: i64, _flags: u32) -> usize { MONITOR }
    Native fn MonitorFromRect(_rect: *const i32, _flags: u32) -> usize { MONITOR }
    Native fn MonitorFromWindow(_hwnd: usize, _flags: u32) -> usize { MONITOR }
    Native fn EnumDisplaySettingsW(device: *const u16, index: u32, dm: *mut u8) -> i32 {
        let Some(m) = mode(index).filter(|_| !dm.is_null() && display_device_ok(name_w(device))) else {
            return 0;
        };
        fill_devmode(dm, m, true);
        1
    }
    Native fn EnumDisplaySettingsA(device: *const u8, index: u32, dm: *mut u8) -> i32 {
        let Some(m) = mode(index).filter(|_| !dm.is_null() && display_device_ok(name_a(device))) else {
            return 0;
        };
        fill_devmode(dm, m, false);
        1
    }
    // DISPLAY_DEVICEW: cb, DeviceName[32], DeviceString[128], StateFlags (ATTACHED | PRIMARY), DeviceID[128], DeviceKey[128].
    Native fn EnumDisplayDevicesW(device: *const u16, index: u32, out: *mut u8, _flags: u32) -> i32 {
        if out.is_null() || index != 0 || !device.is_null() {
            return 0;
        }
        std::ptr::write_bytes(out.add(4), 0, 836);
        for (i, c) in "\\\\.\\DISPLAY1".encode_utf16().enumerate() {
            (out.add(4) as *mut u16).add(i).write_unaligned(c);
        }
        for (i, c) in "Display".encode_utf16().enumerate() {
            (out.add(68) as *mut u16).add(i).write_unaligned(c);
        }
        (out.add(324) as *mut u32).write_unaligned(5);
        1
    }
    Native fn EnumDisplayDevicesA(device: *const u8, index: u32, out: *mut u8, _flags: u32) -> i32 {
        if out.is_null() || index != 0 || !device.is_null() {
            return 0;
        }
        std::ptr::write_bytes(out.add(4), 0, 420);
        let name = b"\\\\.\\DISPLAY1";
        std::ptr::copy_nonoverlapping(name.as_ptr(), out.add(4), name.len());
        std::ptr::copy_nonoverlapping(b"Display".as_ptr(), out.add(36), 7);
        (out.add(164) as *mut u32).write_unaligned(5);
        1
    }
    // No display topology: zero paths and modes.
    Native fn GetDisplayConfigBufferSizes(_flags: u32, paths: *mut u32, modes: *mut u32) -> i32 {
        if paths.is_null() || modes.is_null() {
            return ERROR_INVALID_PARAMETER as i32;
        }
        paths.write_unaligned(0);
        modes.write_unaligned(0);
        0
    }
    Native fn QueryDisplayConfig(_flags: u32, paths: *mut u32, _p: *mut u8, modes: *mut u32, _m: *mut u8, _topology: *mut i32) -> i32 {
        if paths.is_null() || modes.is_null() {
            return ERROR_INVALID_PARAMETER as i32;
        }
        paths.write_unaligned(0);
        modes.write_unaligned(0);
        0
    }
    Native fn DisplayConfigGetDeviceInfo(_packet: *mut u8) -> i32 { ERROR_INVALID_PARAMETER as i32 }
    // ---- window station and desktop ----
    Native fn GetDesktopWindow() -> usize { DESKTOP }
    Native fn GetProcessWindowStation() -> usize { WINDOW_STATION }
    Native fn GetThreadDesktop(_tid: u32) -> usize { DESKTOP + 1 }
    // UOI_FLAGS (1): USEROBJECTFLAGS with WSF_VISIBLE; UOI_NAME (2).
    Native fn GetUserObjectInformationW(_h: usize, index: i32, out: *mut u8, len: u32, needed: *mut u32) -> i32 {
        user_object(index, out, len, needed, true)
    }
    Native fn GetUserObjectInformationA(_h: usize, index: i32, out: *mut u8, len: u32, needed: *mut u32) -> i32 {
        user_object(index, out, len, needed, false)
    }
    // ---- cursor, icons, keyboard, pointers, clipboard, hotkeys ----
    Native fn GetCursorPos(pt: *mut i32) -> i32 {
        if pt.is_null() { return 0; }
        let (x, y) = *CURSOR.lock().unwrap_or_else(|e| e.into_inner());
        pt.write_unaligned(x);
        pt.add(1).write_unaligned(y);
        1
    }
    Native fn SetCursorPos(x: i32, y: i32) -> i32 {
        *CURSOR.lock().unwrap_or_else(|e| e.into_inner()) = (x.clamp(0, SCREEN.0 - 1), y.clamp(0, SCREEN.1 - 1));
        1
    }
    Native fn ClipCursor(_rect: *const i32) -> i32 { 1 }
    // The display counter: +1 to show, -1 to hide; the new value.
    Native fn ShowCursor(show: i32) -> i32 {
        if show != 0 { CURSOR_COUNT.fetch_add(1, Ordering::Relaxed) + 1 } else { CURSOR_COUNT.fetch_sub(1, Ordering::Relaxed) - 1 }
    }
    Native fn SetCursor(_cursor: usize) -> usize { 0 }
    Native fn LoadCursorA(_inst: usize, _name: *const u8) -> usize { fake_handle() }
    Native fn LoadIconA(_inst: usize, _name: *const u8) -> usize { fake_handle() }
    Native fn LoadIconW(_inst: usize, _name: *const u16) -> usize { fake_handle() }
    Native fn LoadImageA(_inst: usize, _name: *const u8, _kind: u32, _cx: i32, _cy: i32, _flags: u32) -> usize { fake_handle() }
    Native fn LoadImageW(_inst: usize, _name: *const u16, _kind: u32, _cx: i32, _cy: i32, _flags: u32) -> usize { fake_handle() }
    Native fn CreateIconFromResourceEx(_bits: *const u8, _size: u32, _icon: i32, _ver: u32, _cx: i32, _cy: i32, _flags: u32) -> usize { fake_handle() }
    Native fn LookupIconIdFromDirectoryEx(_bits: *const u8, _icon: i32, _cx: i32, _cy: i32, _flags: u32) -> i32 { 1 }
    Native fn DestroyCursor(_c: usize) -> i32 { 1 }
    Native fn DestroyIcon(_c: usize) -> i32 { 1 }
    Native fn GetIconInfo(_icon: usize, _info: *mut u8) -> i32 {
        set_last_error(ERROR_ACCESS_DENIED);
        0
    }
    Native fn GetKeyState(vk: i32) -> i16 { crate::keyboard::key_state(vk) }
    Native fn GetAsyncKeyState(vk: i32) -> i16 { crate::keyboard::async_key_state(vk) }
    Native fn GetKeyboardLayout(_tid: u32) -> usize { 0x0409_0409 }
    Native fn GetKeyboardLayoutNameW(out: *mut u16) -> i32 {
        if out.is_null() { return 0; }
        for (i, c) in "00000409".encode_utf16().chain(Some(0)).enumerate() {
            out.add(i).write_unaligned(c);
        }
        1
    }
    Native fn MapVirtualKeyA(code: u32, kind: u32) -> u32 { crate::keyboard::map_virtual_key(code, kind) }
    Native fn MapVirtualKeyW(code: u32, kind: u32) -> u32 { crate::keyboard::map_virtual_key(code, kind) }
    Native fn MapVirtualKeyExA(code: u32, kind: u32, _layout: usize) -> u32 { crate::keyboard::map_virtual_key(code, kind) }
    // The characters of a US layout; dead keys and compositions do not exist.
    Native fn ToUnicode(vk: u32, _scan: u32, state: *const u8, buf: *mut u16, len: i32, _flags: u32) -> i32 {
        let st = if state.is_null() { None } else { Some(std::slice::from_raw_parts(state, 256)) };
        match crate::keyboard::to_unicode(vk, st) {
            Some(c) if !buf.is_null() && len >= 1 => {
                buf.write_unaligned(c);
                1
            }
            _ => 0,
        }
    }
    Native fn GetKeyNameTextW(_lparam: i32, _buf: *mut u16, _size: i32) -> i32 { 0 }
    Native fn GetDoubleClickTime() -> u32 { 500 }
    Native fn GetCaretBlinkTime() -> u32 { 530 }
    Native fn GetMessageExtraInfo() -> isize { 0 }
    Native fn GetActiveWindow() -> usize { windowing::focus_window().unwrap_or(0) }
    Native fn GetFocus() -> usize { windowing::focus_window().unwrap_or(0) }
    Native fn GetForegroundWindow() -> usize { windowing::focus_window().unwrap_or(0) }
    Native fn SetFocus(_hwnd: usize) -> usize { 0 }
    Native fn SetForegroundWindow(_hwnd: usize) -> i32 { 1 }
    Native fn AllowSetForegroundWindow(_pid: u32) -> i32 { 1 }
    Native fn SetCapture(_hwnd: usize) -> usize { 0 }
    Native fn ReleaseCapture() -> i32 { 1 }
    Native fn TrackMouseEvent(_track: *mut u8) -> i32 { 1 }
    Native fn RegisterHotKey(_hwnd: usize, _id: i32, _mods: u32, _vk: u32) -> i32 { 1 }
    Native fn UnregisterHotKey(_hwnd: usize, _id: i32) -> i32 { 1 }
    Native fn RegisterRawInputDevices(devices: *const u8, count: u32, size: u32) -> i32 {
        if devices.is_null() || size != 16 {
            set_last_error(ERROR_INVALID_PARAMETER);
            return 0;
        }
        crate::keyboard::register_raw(devices, count);
        1
    }
    // The mouse and the keyboard (RAWINPUTDEVICELIST: handle, type).
    Native fn GetRawInputDeviceList(list: *mut u8, count: *mut u32, _size: u32) -> u32 {
        let devs = crate::keyboard::raw_devices();
        if count.is_null() {
            return u32::MAX;
        }
        if list.is_null() || count.read_unaligned() < devs.len() as u32 {
            count.write_unaligned(devs.len() as u32);
            return if list.is_null() { 0 } else { u32::MAX };
        }
        for (i, (h, t)) in devs.iter().enumerate() {
            (list.add(i * 16) as *mut usize).write_unaligned(*h);
            (list.add(i * 16 + 8) as *mut u32).write_unaligned(*t);
        }
        count.write_unaligned(devs.len() as u32);
        devs.len() as u32
    }
    // RIDI_DEVICEINFO (0x2000000b) only: no device name path exists.
    Native fn GetRawInputDeviceInfoW(dev: usize, cmd: u32, data: *mut u8, size: *mut u32) -> u32 {
        if cmd != 0x2000_000b || size.is_null() {
            return u32::MAX;
        }
        let Some(info) = crate::keyboard::raw_device_info(dev) else { return u32::MAX; };
        if data.is_null() || size.read_unaligned() < 32 {
            size.write_unaligned(32);
            return if data.is_null() { 0 } else { u32::MAX };
        }
        std::ptr::copy_nonoverlapping(info.as_ptr(), data, 32);
        32
    }
    // RID_INPUT (0x10000003) and RID_HEADER (0x10000005) of a WM_INPUT handle.
    Native fn GetRawInputData(h: usize, cmd: u32, data: *mut u8, size: *mut u32, _hdr: u32) -> u32 {
        if size.is_null() || (cmd != 0x1000_0003 && cmd != 0x1000_0005) {
            return u32::MAX;
        }
        let Some(b) = crate::keyboard::raw_data(h, cmd == 0x1000_0005) else { return u32::MAX; };
        if data.is_null() {
            size.write_unaligned(b.len() as u32);
            return 0;
        }
        if size.read_unaligned() < b.len() as u32 {
            size.write_unaligned(b.len() as u32);
            return u32::MAX;
        }
        std::ptr::copy_nonoverlapping(b.as_ptr(), data, b.len());
        b.len() as u32
    }
    Native fn GetRawInputBuffer(_data: *mut u8, _size: *mut u32, _hdr: u32) -> u32 { 0 }
    Native fn EnableMouseInPointer(_enable: i32) -> i32 { 1 }
    Native fn IsMouseInPointerEnabled() -> i32 { 0 }
    Native fn GetPointerInfo(_id: u32, _info: *mut u8) -> i32 {
        set_last_error(ERROR_INVALID_PARAMETER);
        0
    }
    Native fn RegisterDeviceNotificationW(_h: usize, _filter: *const u8, _flags: u32) -> usize { fake_handle() }
    Native fn UnregisterDeviceNotification(_h: usize) -> i32 { 1 }
    Native fn OpenClipboard(_hwnd: usize) -> i32 {
        set_last_error(ERROR_ACCESS_DENIED);
        0
    }
    Native fn CloseClipboard() -> i32 { 0 }
    Native fn EmptyClipboard() -> i32 { 0 }
    Native fn GetClipboardData(_format: u32) -> usize { 0 }
    Native fn SetClipboardData(_format: u32, _h: usize) -> usize { 0 }
    Native fn IsClipboardFormatAvailable(_format: u32) -> i32 { 0 }
    // ---- timers, dialogs ----
    // The timer id (the requested one when `id` is not 0); no `WM_TIMER` is ever posted.
    Native fn SetTimer(_hwnd: usize, id: usize, _ms: u32, _proc: usize) -> usize {
        if id != 0 { id } else { NEXT_TIMER.fetch_add(1, Ordering::Relaxed) }
    }
    Native fn KillTimer(_hwnd: usize, _id: usize) -> i32 { 1 }
    Native fn MessageBoxW(_hwnd: usize, text: *const u16, caption: *const u16, _kind: u32) -> i32 { message_box(text, caption) }
    Native fn MessageBoxA(_hwnd: usize, text: *const u8, caption: *const u8, _kind: u32) -> i32 { message_box_a(text, caption) }
    Native fn DialogBoxParamW(_inst: usize, _template: *const u16, _parent: usize, _proc: usize, _param: isize) -> isize {
        set_last_error(ERROR_INVALID_PARAMETER);
        -1
    }
    Native fn DialogBoxParamA(_inst: usize, _template: *const u8, _parent: usize, _proc: usize, _param: isize) -> isize {
        set_last_error(ERROR_INVALID_PARAMETER);
        -1
    }
    Native fn EndDialog(_dlg: usize, _result: isize) -> i32 { 0 }
    Native fn GetDlgItem(_dlg: usize, _id: i32) -> usize { 0 }
    Native fn SendDlgItemMessageA(_dlg: usize, _id: i32, _msg: u32, _w: usize, _l: isize) -> isize { 0 }
    Native fn SendDlgItemMessageW(_dlg: usize, _id: i32, _msg: u32, _w: usize, _l: isize) -> isize { 0 }
    Native fn SetDlgItemTextA(_dlg: usize, _id: i32, _text: *const u8) -> i32 { 0 }
    Native fn SetDlgItemTextW(_dlg: usize, _id: i32, _text: *const u16) -> i32 { 0 }
}

fn display_device_ok(name: Option<String>) -> bool {
    name.is_none_or(|n| n.is_empty() || n.eq_ignore_ascii_case("\\\\.\\DISPLAY1"))
}

unsafe fn user_object(index: i32, out: *mut u8, len: u32, needed: *mut u32, wide: bool) -> i32 {
    let name = if wide {
        "WinSta0"
            .encode_utf16()
            .chain(Some(0))
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<u8>>()
    } else {
        b"WinSta0\0".to_vec()
    };
    let data: Vec<u8> = match index {
        1 => [0u32, 0, 1].iter().flat_map(|v| v.to_le_bytes()).collect(), // USEROBJECTFLAGS
        2 => name,
        _ => {
            set_last_error(ERROR_INVALID_PARAMETER);
            return 0;
        }
    };
    if !needed.is_null() {
        needed.write_unaligned(data.len() as u32);
    }
    if out.is_null() || (len as usize) < data.len() {
        set_last_error(ERROR_INSUFFICIENT_BUFFER);
        return 0;
    }
    std::ptr::copy_nonoverlapping(data.as_ptr(), out, data.len());
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    #[test]
    fn window_life_through_the_wide_api() {
        unsafe {
            let class = w("user32_test_class");
            let wc = WndClassExW {
                cb_size: std::mem::size_of::<WndClassExW>() as u32,
                style: 0,
                wnd_proc: DefWindowProcW as *const () as usize,
                cb_cls_extra: 0,
                cb_wnd_extra: 0,
                h_instance: 0,
                h_icon: 0,
                h_cursor: 0,
                hbr_background: 0,
                menu_name: std::ptr::null(),
                class_name: class.as_ptr(),
                h_icon_sm: 0,
            };
            assert!(RegisterClassExW(&wc) >= 0xC000);
            assert_eq!(RegisterClassExW(std::ptr::null()), 0);
            let h = CreateWindowExW(
                0,
                class.as_ptr(),
                w("t").as_ptr(),
                0,
                5,
                6,
                640,
                480,
                0,
                0,
                0,
                0,
            );
            assert_ne!(h, 0);
            let mut r = [0i32; 4];
            assert_eq!(GetClientRect(h, r.as_mut_ptr()), 1);
            assert_eq!(r, [0, 0, 640, 480]);
            assert_eq!(GetWindowRect(h, r.as_mut_ptr()), 1);
            assert_eq!(r, [5, 6, 645, 486]);
            assert_eq!(SetWindowPos(h, 0, 0, 0, 800, 600, 2), 1);
            assert_eq!(GetWindowRect(h, r.as_mut_ptr()), 1);
            assert_eq!(r, [5, 6, 805, 606]);
            let mut p = [10, 20];
            assert_eq!(ClientToScreen(h, p.as_mut_ptr()), 1);
            assert_eq!(p, [15, 26]);
            assert_eq!(ScreenToClient(h, p.as_mut_ptr()), 1);
            assert_eq!(p, [10, 20]);
            assert_eq!(IsWindowVisible(h), 0);
            // Window longs: stored per window and index; zero before.
            assert_eq!(GetWindowLongPtrW(h, -21), 0);
            assert_eq!(SetWindowLongPtrW(h, -21, 1234), 0);
            assert_eq!(GetWindowLongPtrW(h, -21), 1234);
            assert_eq!(GetWindowLongPtrW(0xdead, -21), 0);
            // GWLP_WNDPROC is the real procedure; setting it subclasses the window.
            let def = DefWindowProcW as *const () as usize as isize;
            assert_eq!(GetWindowLongPtrW(h, -4), def);
            // A subclass forwards to the old procedure; NULL answers 0.
            assert_eq!(CallWindowProcW(def as usize, h, 0x0081, 0, 0), 1);
            assert_eq!(CallWindowProcW(0, h, 0x0081, 0, 0), 0);
            unsafe extern "win64" fn sub(_h: usize, _m: u32, _w: usize, _l: isize) -> isize {
                77
            }
            assert_eq!(
                SetWindowLongPtrW(h, -4, sub as *const () as usize as isize),
                def
            );
            assert_eq!(GetWindowLongPtrW(h, -4), sub as *const () as usize as isize);
            assert_eq!(SendMessageW(h, 0x400, 0, 0), 77);
            // Messages: a posted quit ends GetMessageW.
            PostQuitMessage(7);
            let mut m = Msg::default();
            assert_eq!(GetMessageW(&mut m, 0, 0, 0), 0);
            assert_eq!((m.message, m.wparam), (WM_QUIT, 7));
            assert_eq!(DestroyWindow(h), 1);
            assert_eq!(GetClientRect(h, r.as_mut_ptr()), 0);
        }
    }

    #[test]
    fn display_and_metrics() {
        unsafe {
            assert_eq!(
                (
                    GetSystemMetrics(0),
                    GetSystemMetrics(1),
                    GetSystemMetrics(80)
                ),
                (1920, 1080, 1)
            );
            let mut info = [0u8; 72];
            info[..4].copy_from_slice(&72u32.to_le_bytes());
            assert_eq!(GetMonitorInfoW(MONITOR, info.as_mut_ptr()), 1);
            assert_eq!(u32::from_le_bytes(info[12..16].try_into().unwrap()), 1920);
            assert_eq!(info[36], 1);
            assert_eq!(u16::from_le_bytes([info[40], info[41]]), b'\\' as u16);
            info[..4].copy_from_slice(&13u32.to_le_bytes());
            assert_eq!(GetMonitorInfoW(MONITOR, info.as_mut_ptr()), 0);
            let mut dm = [0u8; 220];
            assert_eq!(
                EnumDisplaySettingsW(std::ptr::null(), 0xFFFF_FFFF, dm.as_mut_ptr()),
                1
            );
            assert_eq!(u32::from_le_bytes(dm[172..176].try_into().unwrap()), 1920);
            assert_eq!(u32::from_le_bytes(dm[184..188].try_into().unwrap()), 60);
            assert_eq!(
                EnumDisplaySettingsW(std::ptr::null(), 99, dm.as_mut_ptr()),
                0
            );
            assert_eq!(
                EnumDisplaySettingsW(w("\\\\.\\DISPLAY9").as_ptr(), 0, dm.as_mut_ptr()),
                0
            );
            let mut dd = [0u8; 840];
            assert_eq!(
                EnumDisplayDevicesW(std::ptr::null(), 0, dd.as_mut_ptr(), 0),
                1
            );
            assert_eq!(u32::from_le_bytes(dd[324..328].try_into().unwrap()), 5);
            assert_eq!(
                EnumDisplayDevicesW(std::ptr::null(), 1, dd.as_mut_ptr(), 0),
                0
            );
            let mut ms = 0u32;
            unsafe extern "win64" fn cb(m: usize, _dc: usize, r: *const i32, d: isize) -> i32 {
                assert_eq!(m, MONITOR);
                assert_eq!(*r.add(2), 1920);
                (d as *mut u32).write(1);
                1
            }
            assert_eq!(
                EnumDisplayMonitors(0, std::ptr::null(), Some(cb), &mut ms as *mut u32 as isize),
                1
            );
            assert_eq!(ms, 1);
        }
    }

    #[test]
    fn cursor_rects_and_messages() {
        unsafe {
            assert_eq!(SetCursorPos(10, 5000), 1);
            let mut pt = [0i32; 2];
            assert_eq!(GetCursorPos(pt.as_mut_ptr()), 1);
            assert_eq!(pt, [10, 1079]);
            let before = ShowCursor(1);
            assert_eq!(ShowCursor(0), before - 1);
            let (a, b) = ([0, 0, 10, 10], [5, 5, 20, 8]);
            let mut u = [0i32; 4];
            assert_eq!(UnionRect(u.as_mut_ptr(), a.as_ptr(), b.as_ptr()), 1);
            assert_eq!(u, [0, 0, 20, 10]);
            assert_eq!(
                UnionRect(u.as_mut_ptr(), [0; 4].as_ptr(), [0; 4].as_ptr()),
                0
            );
            assert_eq!(PtInRect(a.as_ptr(), 9 | (9 << 32)), 1);
            assert_eq!(PtInRect(a.as_ptr(), 10 | (9 << 32)), 0);
            let mut r = [0, 0, 4, 4];
            InflateRect(r.as_mut_ptr(), 1, 2);
            OffsetRect(r.as_mut_ptr(), 3, 3);
            assert_eq!(r, [2, 1, 8, 9]);
            let n1 = RegisterWindowMessageA(c"nativ64_msg".as_ptr().cast());
            assert!(n1 >= 0xC100);
            assert_eq!(RegisterWindowMessageA(c"nativ64_msg".as_ptr().cast()), n1);
            assert_ne!(RegisterWindowMessageA(c"nativ64_msg2".as_ptr().cast()), n1);
            assert_eq!(SystemParametersInfoW(0x30, 0, r.as_mut_ptr().cast(), 0), 1);
            assert_eq!(r, [0, 0, 1920, 1080]);
            assert_eq!(SystemParametersInfoW(0x7777, 0, std::ptr::null_mut(), 0), 0);
            assert_eq!(
                MsgWaitForMultipleObjects(0, std::ptr::null(), 0, 5, 0),
                WAIT_TIMEOUT
            );
            assert_eq!(MessageBoxW(0, w("hello").as_ptr(), w("cap").as_ptr(), 0), 1);
            assert_eq!(DialogBoxParamW(0, std::ptr::null(), 0, 0, 0), -1);
        }
    }
}
