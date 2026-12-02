//! `xinput1_4` / `xinput1_3`: XUSER_MAX_COUNT = 4 slots, of which only slot 0 can be connected,
//! and only when a physical gamepad is selected by the GameInput reader ([`crate::gameinput`],
//! `NATIV64_GAMEPAD=0` disables it). With none, every call answers `ERROR_DEVICE_NOT_CONNECTED`.
//! Keyboard and script buttons are not reported here (they are GameInput's virtual pad).

use crate::gameinput::{self, PhysicalPad};
use std::sync::Mutex;

const ERROR_SUCCESS: u32 = 0;
const ERROR_EMPTY: u32 = 4306;
const ERROR_BAD_ARGUMENTS: u32 = 160;
const ERROR_DEVICE_NOT_CONNECTED: u32 = 1167;
const XUSER_MAX_COUNT: u32 = 4;

/// The `XINPUT_GAMEPAD` of a physical pad (12 bytes): GameInput bit order to XInput's.
fn gamepad(p: &PhysicalPad) -> [u8; 12] {
    const MAP: [(u32, u16); 12] = [
        (gameinput::UP, 0x1),
        (gameinput::DOWN, 0x2),
        (gameinput::LEFT, 0x4),
        (gameinput::RIGHT, 0x8),
        (gameinput::MENU, 0x10),
        (gameinput::VIEW, 0x20),
        (0x1000, 0x40),
        (0x2000, 0x80),
        (gameinput::LEFT_SHOULDER, 0x100),
        (gameinput::RIGHT_SHOULDER, 0x200),
        (gameinput::A, 0x1000),
        (gameinput::B, 0x2000),
    ];
    let mut buttons = MAP
        .iter()
        .filter(|(g, _)| p.buttons & g != 0)
        .fold(0u16, |a, (_, x)| a | x);
    if p.buttons & gameinput::X != 0 {
        buttons |= 0x4000;
    }
    if p.buttons & gameinput::Y != 0 {
        buttons |= 0x8000;
    }
    let trig = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    let stick = |v: f32| (v.clamp(-1.0, 1.0) * 32767.0).round() as i16;
    let mut out = [0u8; 12];
    out[0..2].copy_from_slice(&buttons.to_le_bytes());
    out[2] = trig(p.left_trigger);
    out[3] = trig(p.right_trigger);
    out[4..6].copy_from_slice(&stick(p.left_x).to_le_bytes());
    out[6..8].copy_from_slice(&stick(p.left_y).to_le_bytes());
    out[8..10].copy_from_slice(&stick(p.right_x).to_le_bytes());
    out[10..12].copy_from_slice(&stick(p.right_y).to_le_bytes());
    out
}

/// Last reported gamepad and the packet number: it moves when the state changes.
static LAST: Mutex<([u8; 12], u32)> = Mutex::new(([0; 12], 0));

fn packet(pad: [u8; 12]) -> u32 {
    let mut l = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if l.0 != pad || l.1 == 0 {
        l.0 = pad;
        l.1 += 1;
    }
    l.1
}

/// The connected pad of a user index, or the error code to return.
fn pad_of(user: u32) -> Result<PhysicalPad, u32> {
    if user >= XUSER_MAX_COUNT {
        return Err(ERROR_BAD_ARGUMENTS);
    }
    if user != 0 {
        return Err(ERROR_DEVICE_NOT_CONNECTED);
    }
    gameinput::physical_pad().ok_or(ERROR_DEVICE_NOT_CONNECTED)
}

fn get_state(user: u32, state: *mut u8, pad: Result<PhysicalPad, u32>) -> u32 {
    let _ = user;
    match pad {
        Err(e) => e,
        Ok(_) if state.is_null() => ERROR_BAD_ARGUMENTS,
        Ok(p) => {
            let g = gamepad(&p);
            // SAFETY: XINPUT_STATE is 16 bytes: packet number then the gamepad.
            unsafe {
                (state as *mut u32).write_unaligned(packet(g));
                std::ptr::copy_nonoverlapping(g.as_ptr(), state.add(4), 12);
            }
            ERROR_SUCCESS
        }
    }
}

win32! {
    module "xinput1_4" => "xinput1_3";
    Native fn XInputGetState(user: u32, state: *mut u8) -> u32 { get_state(user, state, pad_of(user)) }
    // Rumble: accepted on a connected pad (there is no motor to drive).
    Native fn XInputSetState(user: u32, vibration: *const u8) -> u32 {
        match pad_of(user) {
            Err(e) => e,
            Ok(_) if vibration.is_null() => ERROR_BAD_ARGUMENTS,
            Ok(_) => ERROR_SUCCESS,
        }
    }
    // XINPUT_CAPABILITIES (20 bytes): gamepad type, full button and axis masks, rumble.
    Native fn XInputGetCapabilities(user: u32, _flags: u32, caps: *mut u8) -> u32 {
        match pad_of(user) {
            Err(e) => e,
            Ok(_) if caps.is_null() => ERROR_BAD_ARGUMENTS,
            Ok(_) => {
                let mut c = [0u8; 20];
                c[0] = 1; // XINPUT_DEVTYPE_GAMEPAD
                c[1] = 1; // XINPUT_DEVSUBTYPE_GAMEPAD
                c[4..6].copy_from_slice(&0xF3FFu16.to_le_bytes());
                c[6] = 255;
                c[7] = 255;
                for i in [8usize, 10, 12, 14] {
                    c[i..i + 2].copy_from_slice(&(-64i16 as u16).to_le_bytes());
                }
                c[16..18].copy_from_slice(&0xFFFFu16.to_le_bytes());
                c[18..20].copy_from_slice(&0xFFFFu16.to_le_bytes());
                std::ptr::copy_nonoverlapping(c.as_ptr(), caps, 20);
                ERROR_SUCCESS
            }
        }
    }
    Native fn XInputEnable(_enable: i32) {}
    // XINPUT_BATTERY_INFORMATION: a wired device (type 1, level full 3).
    Native fn XInputGetBatteryInformation(user: u32, _dev: u8, out: *mut u8) -> u32 {
        match pad_of(user) {
            Err(e) => e,
            Ok(_) if out.is_null() => ERROR_BAD_ARGUMENTS,
            Ok(_) => {
                out.write(1);
                out.add(1).write(3);
                ERROR_SUCCESS
            }
        }
    }
    // Key events are not synthesized: nothing waits.
    Native fn XInputGetKeystroke(user: u32, _reserved: u32, _key: *mut u8) -> u32 {
        match pad_of(user) {
            Err(e) => e,
            Ok(_) => ERROR_EMPTY,
        }
    }
    Native fn XInputGetAudioDeviceIds(user: u32, _r: *mut u16, _rn: *mut u32, _c: *mut u16, _cn: *mut u32) -> u32 {
        match pad_of(user) {
            Err(e) => e,
            Ok(_) => ERROR_DEVICE_NOT_CONNECTED,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pad(buttons: u32) -> PhysicalPad {
        PhysicalPad {
            buttons,
            left_trigger: 1.0,
            right_trigger: 0.5,
            left_x: 1.0,
            left_y: -1.0,
            right_x: 0.0,
            right_y: 0.25,
        }
    }

    #[test]
    fn no_pad_means_not_connected_in_every_slot() {
        let mut s = [0u8; 16];
        unsafe {
            for u in 0..4 {
                assert_eq!(
                    XInputGetState(u, s.as_mut_ptr()),
                    ERROR_DEVICE_NOT_CONNECTED
                );
                assert_eq!(XInputSetState(u, s.as_ptr()), ERROR_DEVICE_NOT_CONNECTED);
                assert_eq!(
                    XInputGetCapabilities(u, 0, s.as_mut_ptr()),
                    ERROR_DEVICE_NOT_CONNECTED
                );
            }
            assert_eq!(XInputGetState(4, s.as_mut_ptr()), ERROR_BAD_ARGUMENTS);
            assert_eq!(XInputGetState(0xFF, s.as_mut_ptr()), ERROR_BAD_ARGUMENTS);
        }
        assert!(crate::lookup("XINPUT1_4.dll", "XInputGetState").is_some());
        assert!(crate::lookup("xinput1_3.dll", "XInputGetState").is_some());
    }

    #[test]
    fn a_physical_pad_converts_to_xinput_layout() {
        let g = gamepad(&pad(gameinput::A
            | gameinput::X
            | gameinput::UP
            | gameinput::MENU
            | gameinput::RIGHT_SHOULDER));
        assert_eq!(
            u16::from_le_bytes([g[0], g[1]]),
            0x1000 | 0x4000 | 0x1 | 0x10 | 0x200
        );
        assert_eq!((g[2], g[3]), (255, 128));
        assert_eq!(i16::from_le_bytes([g[4], g[5]]), 32767);
        assert_eq!(i16::from_le_bytes([g[6], g[7]]), -32767);
        assert_eq!(i16::from_le_bytes([g[10], g[11]]), 8192);
    }

    #[test]
    fn state_carries_a_packet_number_that_moves_on_change() {
        let mut a = [0u8; 16];
        let mut b = [0u8; 16];
        assert_eq!(get_state(0, a.as_mut_ptr(), Ok(pad(gameinput::B))), 0);
        assert_eq!(get_state(0, b.as_mut_ptr(), Ok(pad(gameinput::B))), 0);
        assert_eq!(a, b);
        assert_eq!(u16::from_le_bytes([a[4], a[5]]), 0x2000);
        assert_eq!(get_state(0, b.as_mut_ptr(), Ok(pad(gameinput::Y))), 0);
        assert_ne!(a[..4], b[..4]);
        assert_eq!(
            get_state(0, std::ptr::null_mut(), Ok(pad(0))),
            ERROR_BAD_ARGUMENTS
        );
    }
}
