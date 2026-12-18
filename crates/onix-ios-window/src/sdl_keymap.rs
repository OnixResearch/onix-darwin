// SPDX-License-Identifier: Apache-2.0

//! SDL2 scancode -> macOS Carbon `kVK_*` virtual keycodes, modifier flags,
//! mouse button translation, and GameController button/axis normalization.

use onix_darwin_core::proto::clamp_range;
use onix_darwin_core::{MOD_ALT, MOD_CTRL, MOD_META, MOD_SHIFT};

use crate::sdl2_ffi::{
    KMOD_ALT, KMOD_CTRL, KMOD_GUI, KMOD_SHIFT, SDL_BUTTON_LEFT, SDL_BUTTON_MIDDLE,
    SDL_BUTTON_RIGHT, SDL_CONTROLLER_BUTTON_A, SDL_CONTROLLER_BUTTON_B,
    SDL_CONTROLLER_BUTTON_DPAD_DOWN, SDL_CONTROLLER_BUTTON_DPAD_LEFT,
    SDL_CONTROLLER_BUTTON_DPAD_RIGHT, SDL_CONTROLLER_BUTTON_DPAD_UP,
    SDL_CONTROLLER_BUTTON_LEFTSHOULDER, SDL_CONTROLLER_BUTTON_RIGHTSHOULDER,
    SDL_CONTROLLER_BUTTON_X, SDL_CONTROLLER_BUTTON_Y,
};

pub const GAMEPAD_DEADZONE: f64 = 0.15;

/* ---------- Verified SDL2 scancode constants ---------- */

pub const SDL_SCANCODE_A: u32 = 4;
pub const SDL_SCANCODE_B: u32 = 5;
pub const SDL_SCANCODE_C: u32 = 6;
pub const SDL_SCANCODE_D: u32 = 7;
pub const SDL_SCANCODE_E: u32 = 8;
pub const SDL_SCANCODE_F: u32 = 9;
pub const SDL_SCANCODE_G: u32 = 10;
pub const SDL_SCANCODE_H: u32 = 11;
pub const SDL_SCANCODE_I: u32 = 12;
pub const SDL_SCANCODE_J: u32 = 13;
pub const SDL_SCANCODE_K: u32 = 14;
pub const SDL_SCANCODE_L: u32 = 15;
pub const SDL_SCANCODE_M: u32 = 16;
pub const SDL_SCANCODE_N: u32 = 17;
pub const SDL_SCANCODE_O: u32 = 18;
pub const SDL_SCANCODE_P: u32 = 19;
pub const SDL_SCANCODE_Q: u32 = 20;
pub const SDL_SCANCODE_R: u32 = 21;
pub const SDL_SCANCODE_S: u32 = 22;
pub const SDL_SCANCODE_T: u32 = 23;
pub const SDL_SCANCODE_U: u32 = 24;
pub const SDL_SCANCODE_V: u32 = 25;
pub const SDL_SCANCODE_W: u32 = 26;
pub const SDL_SCANCODE_X: u32 = 27;
pub const SDL_SCANCODE_Y: u32 = 28;
pub const SDL_SCANCODE_Z: u32 = 29;
pub const SDL_SCANCODE_1: u32 = 30;
pub const SDL_SCANCODE_2: u32 = 31;
pub const SDL_SCANCODE_3: u32 = 32;
pub const SDL_SCANCODE_4: u32 = 33;
pub const SDL_SCANCODE_5: u32 = 34;
pub const SDL_SCANCODE_6: u32 = 35;
pub const SDL_SCANCODE_7: u32 = 36;
pub const SDL_SCANCODE_8: u32 = 37;
pub const SDL_SCANCODE_9: u32 = 38;
pub const SDL_SCANCODE_0: u32 = 39;
pub const SDL_SCANCODE_RETURN: u32 = 40;
pub const SDL_SCANCODE_ESCAPE: u32 = 41;
pub const SDL_SCANCODE_BACKSPACE: u32 = 42;
pub const SDL_SCANCODE_TAB: u32 = 43;
pub const SDL_SCANCODE_SPACE: u32 = 44;
pub const SDL_SCANCODE_MINUS: u32 = 45;
pub const SDL_SCANCODE_EQUALS: u32 = 46;
pub const SDL_SCANCODE_LEFTBRACKET: u32 = 47;
pub const SDL_SCANCODE_RIGHTBRACKET: u32 = 48;
pub const SDL_SCANCODE_BACKSLASH: u32 = 49;
pub const SDL_SCANCODE_SEMICOLON: u32 = 51;
pub const SDL_SCANCODE_APOSTROPHE: u32 = 52;
pub const SDL_SCANCODE_GRAVE: u32 = 53;
pub const SDL_SCANCODE_COMMA: u32 = 54;
pub const SDL_SCANCODE_PERIOD: u32 = 55;
pub const SDL_SCANCODE_SLASH: u32 = 56;
pub const SDL_SCANCODE_CAPSLOCK: u32 = 57;
pub const SDL_SCANCODE_F1: u32 = 58;
pub const SDL_SCANCODE_F2: u32 = 59;
pub const SDL_SCANCODE_F3: u32 = 60;
pub const SDL_SCANCODE_F4: u32 = 61;
pub const SDL_SCANCODE_F5: u32 = 62;
pub const SDL_SCANCODE_F6: u32 = 63;
pub const SDL_SCANCODE_F7: u32 = 64;
pub const SDL_SCANCODE_F8: u32 = 65;
pub const SDL_SCANCODE_F9: u32 = 66;
pub const SDL_SCANCODE_F10: u32 = 67;
pub const SDL_SCANCODE_F11: u32 = 68;
pub const SDL_SCANCODE_F12: u32 = 69;
pub const SDL_SCANCODE_HOME: u32 = 74;
pub const SDL_SCANCODE_PAGEUP: u32 = 75;
pub const SDL_SCANCODE_DELETE: u32 = 76;
pub const SDL_SCANCODE_END: u32 = 77;
pub const SDL_SCANCODE_PAGEDOWN: u32 = 78;
pub const SDL_SCANCODE_RIGHT: u32 = 79;
pub const SDL_SCANCODE_LEFT: u32 = 80;
pub const SDL_SCANCODE_DOWN: u32 = 81;
pub const SDL_SCANCODE_UP: u32 = 82;
pub const SDL_SCANCODE_KP_MINUS: u32 = 86;
pub const SDL_SCANCODE_KP_PLUS: u32 = 87;
pub const SDL_SCANCODE_KP_ENTER: u32 = 88;
pub const SDL_SCANCODE_KP_0: u32 = 98;
pub const SDL_SCANCODE_LCTRL: u32 = 224;
pub const SDL_SCANCODE_LSHIFT: u32 = 225;
pub const SDL_SCANCODE_LALT: u32 = 226;
pub const SDL_SCANCODE_LGUI: u32 = 227;
pub const SDL_SCANCODE_RCTRL: u32 = 228;
pub const SDL_SCANCODE_RSHIFT: u32 = 229;
pub const SDL_SCANCODE_RALT: u32 = 230;
pub const SDL_SCANCODE_RGUI: u32 = 231;

/// Maps an SDL2 physical scancode to a macOS Carbon `kVK_*` virtual keycode.
#[must_use]
pub const fn sdl_scancode_to_macos_kvk(sc: u32) -> Option<i32> {
    let kvk = match sc {
        SDL_SCANCODE_A => 0,
        SDL_SCANCODE_S => 1,
        SDL_SCANCODE_D => 2,
        SDL_SCANCODE_F => 3,
        SDL_SCANCODE_H => 4,
        SDL_SCANCODE_G => 5,
        SDL_SCANCODE_Z => 6,
        SDL_SCANCODE_X => 7,
        SDL_SCANCODE_C => 8,
        SDL_SCANCODE_V => 9,
        SDL_SCANCODE_B => 11,
        SDL_SCANCODE_Q => 12,
        SDL_SCANCODE_W => 13,
        SDL_SCANCODE_E => 14,
        SDL_SCANCODE_R => 15,
        SDL_SCANCODE_Y => 16,
        SDL_SCANCODE_T => 17,
        SDL_SCANCODE_1 => 18,
        SDL_SCANCODE_2 => 19,
        SDL_SCANCODE_3 => 20,
        SDL_SCANCODE_4 => 21,
        SDL_SCANCODE_6 => 22,
        SDL_SCANCODE_5 => 23,
        SDL_SCANCODE_EQUALS => 24,
        SDL_SCANCODE_9 => 25,
        SDL_SCANCODE_7 => 26,
        SDL_SCANCODE_MINUS => 27,
        SDL_SCANCODE_8 => 28,
        SDL_SCANCODE_0 => 29,
        SDL_SCANCODE_RIGHTBRACKET => 30,
        SDL_SCANCODE_O => 31,
        SDL_SCANCODE_U => 32,
        SDL_SCANCODE_LEFTBRACKET => 33,
        SDL_SCANCODE_I => 34,
        SDL_SCANCODE_P => 35,
        SDL_SCANCODE_RETURN | SDL_SCANCODE_KP_ENTER => 36,
        SDL_SCANCODE_L => 37,
        SDL_SCANCODE_J => 38,
        SDL_SCANCODE_APOSTROPHE => 39,
        SDL_SCANCODE_K => 40,
        SDL_SCANCODE_SEMICOLON => 41,
        SDL_SCANCODE_BACKSLASH => 42,
        SDL_SCANCODE_COMMA => 43,
        SDL_SCANCODE_SLASH => 44,
        SDL_SCANCODE_N => 45,
        SDL_SCANCODE_M => 46,
        SDL_SCANCODE_PERIOD => 47,
        SDL_SCANCODE_TAB => 48,
        SDL_SCANCODE_SPACE => 49,
        SDL_SCANCODE_GRAVE => 50,
        SDL_SCANCODE_BACKSPACE => 51,
        SDL_SCANCODE_ESCAPE => 53,
        SDL_SCANCODE_RGUI => 54,
        SDL_SCANCODE_LGUI => 55,
        SDL_SCANCODE_LSHIFT => 56,
        SDL_SCANCODE_CAPSLOCK => 57,
        SDL_SCANCODE_LALT => 58,
        SDL_SCANCODE_LCTRL => 59,
        SDL_SCANCODE_RSHIFT => 60,
        SDL_SCANCODE_RALT => 61,
        SDL_SCANCODE_RCTRL => 62,
        SDL_SCANCODE_F5 => 96,
        SDL_SCANCODE_F6 => 97,
        SDL_SCANCODE_F7 => 98,
        SDL_SCANCODE_F3 => 99,
        SDL_SCANCODE_F8 => 100,
        SDL_SCANCODE_F9 => 101,
        SDL_SCANCODE_F11 => 103,
        SDL_SCANCODE_F10 => 109,
        SDL_SCANCODE_F12 => 111,
        SDL_SCANCODE_HOME => 115,
        SDL_SCANCODE_PAGEUP => 116,
        SDL_SCANCODE_DELETE => 117,
        SDL_SCANCODE_F4 => 118,
        SDL_SCANCODE_END => 119,
        SDL_SCANCODE_F2 => 120,
        SDL_SCANCODE_PAGEDOWN => 121,
        SDL_SCANCODE_F1 => 122,
        SDL_SCANCODE_LEFT => 123,
        SDL_SCANCODE_RIGHT => 124,
        SDL_SCANCODE_DOWN => 125,
        SDL_SCANCODE_UP => 126,
        _ => return None,
    };
    Some(kvk)
}

#[must_use]
pub const fn sdl_mod_to_onix_mods(sdl_mod: u16, ctrl_as_cmd: bool) -> u32 {
    let mut m = 0u32;
    if (sdl_mod & KMOD_SHIFT) != 0 {
        m |= MOD_SHIFT;
    }
    if (sdl_mod & KMOD_CTRL) != 0 {
        m |= if ctrl_as_cmd { MOD_META } else { MOD_CTRL };
    }
    if (sdl_mod & KMOD_ALT) != 0 {
        m |= MOD_ALT;
    }
    if (sdl_mod & KMOD_GUI) != 0 {
        m |= MOD_META;
    }
    m
}

#[must_use]
pub const fn sdl_button_to_onix_button(sdl_btn: u8) -> Option<i32> {
    match sdl_btn {
        SDL_BUTTON_LEFT => Some(1),
        SDL_BUTTON_MIDDLE => Some(2),
        SDL_BUTTON_RIGHT => Some(3),
        _ => None,
    }
}

#[must_use]
pub const fn control_key_text(sc: u32) -> &'static str {
    match sc {
        SDL_SCANCODE_RETURN | SDL_SCANCODE_KP_ENTER => "\r",
        SDL_SCANCODE_TAB => "\t",
        SDL_SCANCODE_BACKSPACE => "\x08",
        SDL_SCANCODE_ESCAPE => "\x1b",
        _ => "",
    }
}

#[must_use]
pub const fn sdl_gamepad_button_name(btn: u8) -> Option<&'static str> {
    match btn {
        SDL_CONTROLLER_BUTTON_A => Some("a"),
        SDL_CONTROLLER_BUTTON_B => Some("b"),
        SDL_CONTROLLER_BUTTON_X => Some("x"),
        SDL_CONTROLLER_BUTTON_Y => Some("y"),
        SDL_CONTROLLER_BUTTON_DPAD_UP => Some("up"),
        SDL_CONTROLLER_BUTTON_DPAD_DOWN => Some("down"),
        SDL_CONTROLLER_BUTTON_DPAD_LEFT => Some("left"),
        SDL_CONTROLLER_BUTTON_DPAD_RIGHT => Some("right"),
        SDL_CONTROLLER_BUTTON_LEFTSHOULDER => Some("l1"),
        SDL_CONTROLLER_BUTTON_RIGHTSHOULDER => Some("r1"),
        _ => None,
    }
}

#[must_use]
pub fn normalize_gamepad_axis(raw: i16) -> f64 {
    let v = if raw < 0 {
        (raw as f64) / 32768.0
    } else {
        (raw as f64) / 32767.0
    };
    let v = clamp_range(v, -1.0, 1.0);
    if v > -GAMEPAD_DEADZONE && v < GAMEPAD_DEADZONE {
        0.0
    } else {
        v
    }
}

#[must_use]
pub fn gamepad_trigger_is_down(raw: i16) -> bool {
    let v = if raw > 0 {
        (raw as f64) / 32767.0
    } else {
        0.0
    };
    v >= GAMEPAD_DEADZONE
}

#[must_use]
pub fn gamepad_axis_changed(prev: f64, next: f64) -> bool {
    if next == 0.0 {
        prev != 0.0
    } else {
        (next - prev).abs() > 1e-4
    }
}
