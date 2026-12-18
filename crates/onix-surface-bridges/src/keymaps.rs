// SPDX-License-Identifier: Apache-2.0

//! Keycode, ASCII text, and pointer button translation tables shared by
//! `onix-xnulinux-surface-bridge` (Linux evdev) and `onix-vphone-surface-bridge`
//! (QEMU `QKeyCode`).

// Linux evdev constants expected by kexts/XnuInput (struct Event { u16 type, u16 code, s32 value })
pub const EV_SYN: u16 = 0;
pub const EV_KEY: u16 = 1;
pub const EV_REL: u16 = 2;
pub const EV_ABS: u16 = 3;
pub const SYN_REPORT: u16 = 0;
pub const ABS_X: u16 = 0x00;
pub const ABS_Y: u16 = 0x01;
pub const REL_WHEEL: u16 = 0x08;
pub const BTN_LEFT: u16 = 0x110;
pub const BTN_RIGHT: u16 = 0x111;
pub const BTN_MIDDLE: u16 = 0x112;
pub const KEY_LEFTSHIFT: u16 = 42;

/// Protocol button mapping (matching SDL2 / onix-ios-window-v1): 1=left, 2=middle, 3=right.
#[must_use]
pub const fn button_to_evdev(button: i64) -> u16 {
    match button {
        2 => BTN_MIDDLE,
        3 => BTN_RIGHT,
        _ => BTN_LEFT,
    }
}

/// Protocol button mapping (per `onix-ios-window-v1`): 1=left, 2=middle, 3=right.
#[must_use]
pub const fn button_to_qmp(button: i64) -> &'static str {
    match button {
        2 => "middle",
        3 => "right",
        _ => "left",
    }
}

/// macOS Carbon `kVK_*` keycodes -> Linux evdev keycodes (`< 0x100`, matching XnuInput's `linuxToHid`).
#[must_use]
pub const fn kvk_to_evdev(kvk: i64) -> Option<u16> {
    let code = match kvk {
        0x00 => 30,  // A
        0x01 => 31,  // S
        0x02 => 32,  // D
        0x03 => 33,  // F
        0x04 => 35,  // H
        0x05 => 34,  // G
        0x06 => 44,  // Z
        0x07 => 45,  // X
        0x08 => 46,  // C
        0x09 => 47,  // V
        0x0B => 48,  // B
        0x0C => 16,  // Q
        0x0D => 17,  // W
        0x0E => 18,  // E
        0x0F => 19,  // R
        0x10 => 21,  // Y
        0x11 => 20,  // T
        0x12 => 2,   // 1
        0x13 => 3,   // 2
        0x14 => 4,   // 3
        0x15 => 5,   // 4
        0x16 => 7,   // 6
        0x17 => 6,   // 5
        0x18 => 13,  // Equal
        0x19 => 10,  // 9
        0x1A => 8,   // 7
        0x1B => 12,  // Minus
        0x1C => 9,   // 8
        0x1D => 11,  // 0
        0x1E => 27,  // RightBracket
        0x1F => 24,  // O
        0x20 => 22,  // U
        0x21 => 26,  // LeftBracket
        0x22 => 23,  // I
        0x23 => 25,  // P
        0x24 => 28,  // Return
        0x25 => 38,  // L
        0x26 => 36,  // J
        0x27 => 40,  // Quote
        0x28 => 37,  // K
        0x29 => 39,  // Semicolon
        0x2A => 43,  // Backslash
        0x2B => 51,  // Comma
        0x2C => 53,  // Slash
        0x2D => 49,  // N
        0x2E => 50,  // M
        0x2F => 52,  // Period
        0x30 => 15,  // Tab
        0x31 => 57,  // Space
        0x32 => 41,  // Grave
        0x33 => 14,  // Delete / Backspace
        0x35 => 1,   // Escape
        0x37 => 125, // Command / LeftMeta
        0x38 => 42,  // LeftShift
        0x39 => 58,  // CapsLock
        0x3A => 56,  // LeftOption / LeftAlt
        0x3B => 29,  // LeftControl
        0x3C => 54,  // RightShift
        0x3D => 100, // RightOption / RightAlt
        0x3E => 97,  // RightControl
        0x4C => 96,  // KeypadEnter
        0x60 => 63,  // F5
        0x61 => 64,  // F6
        0x62 => 65,  // F7
        0x63 => 61,  // F3
        0x64 => 66,  // F8
        0x65 => 67,  // F9
        0x67 => 87,  // F11
        0x6D => 68,  // F10
        0x6F => 88,  // F12
        0x72 => 110, // Help/Insert
        0x73 => 102, // Home
        0x74 => 104, // PageUp
        0x75 => 111, // ForwardDelete
        0x76 => 62,  // F4
        0x77 => 107, // End
        0x78 => 60,  // F2
        0x79 => 109, // PageDown
        0x7A => 59,  // F1
        0x7B => 105, // LeftArrow
        0x7C => 106, // RightArrow
        0x7D => 108, // DownArrow
        0x7E => 103, // UpArrow
        _ => return None,
    };
    Some(code)
}

#[must_use]
const fn ascii_plain_evdev(ch: char) -> Option<u16> {
    let code = match ch {
        '1' => 2,
        '2' => 3,
        '3' => 4,
        '4' => 5,
        '5' => 6,
        '6' => 7,
        '7' => 8,
        '8' => 9,
        '9' => 10,
        '0' => 11,
        '-' => 12,
        '=' => 13,
        '\t' => 15,
        'q' => 16,
        'w' => 17,
        'e' => 18,
        'r' => 19,
        't' => 20,
        'y' => 21,
        'u' => 22,
        'i' => 23,
        'o' => 24,
        'p' => 25,
        '[' => 26,
        ']' => 27,
        '\n' | '\r' => 28,
        'a' => 30,
        's' => 31,
        'd' => 32,
        'f' => 33,
        'g' => 34,
        'h' => 35,
        'j' => 36,
        'k' => 37,
        'l' => 38,
        ';' => 39,
        '\'' => 40,
        '`' => 41,
        '\\' => 43,
        'z' => 44,
        'x' => 45,
        'c' => 46,
        'v' => 47,
        'b' => 48,
        'n' => 49,
        'm' => 50,
        ',' => 51,
        '.' => 52,
        '/' => 53,
        ' ' => 57,
        _ => return None,
    };
    Some(code)
}

#[must_use]
const fn ascii_shifted_evdev(ch: char) -> Option<u16> {
    let code = match ch {
        '!' => 2,
        '@' => 3,
        '#' => 4,
        '$' => 5,
        '%' => 6,
        '^' => 7,
        '&' => 8,
        '*' => 9,
        '(' => 10,
        ')' => 11,
        '_' => 12,
        '+' => 13,
        '{' => 26,
        '}' => 27,
        ':' => 39,
        '"' => 40,
        '~' => 41,
        '|' => 43,
        '<' => 51,
        '>' => 52,
        '?' => 53,
        _ => return None,
    };
    Some(code)
}

/// US-layout ASCII character -> `(needs_shift, evdev_keycode)` for `text` events.
#[must_use]
pub fn ascii_to_evdev(ch: char) -> Option<(bool, u16)> {
    if let Some(code) = ascii_shifted_evdev(ch) {
        return Some((true, code));
    }
    if ch.is_ascii_uppercase()
        && let Some(code) = ascii_plain_evdev(ch.to_ascii_lowercase())
    {
        return Some((true, code));
    }
    ascii_plain_evdev(ch).map(|code| (false, code))
}

/// macOS Carbon `kVK_*` keycodes -> QEMU `QKeyCode` names.
#[must_use]
pub const fn kvk_to_qcode(kvk: i64) -> Option<&'static str> {
    let qcode = match kvk {
        0x00 => "a",
        0x01 => "s",
        0x02 => "d",
        0x03 => "f",
        0x04 => "h",
        0x05 => "g",
        0x06 => "z",
        0x07 => "x",
        0x08 => "c",
        0x09 => "v",
        0x0B => "b",
        0x0C => "q",
        0x0D => "w",
        0x0E => "e",
        0x0F => "r",
        0x10 => "y",
        0x11 => "t",
        0x12 => "1",
        0x13 => "2",
        0x14 => "3",
        0x15 => "4",
        0x16 => "6",
        0x17 => "5",
        0x18 => "equal",
        0x19 => "9",
        0x1A => "7",
        0x1B => "minus",
        0x1C => "8",
        0x1D => "0",
        0x1E => "bracket_right",
        0x1F => "o",
        0x20 => "u",
        0x21 => "bracket_left",
        0x22 => "i",
        0x23 => "p",
        0x24 => "ret",
        0x25 => "l",
        0x26 => "j",
        0x27 => "apostrophe",
        0x28 => "k",
        0x29 => "semicolon",
        0x2A => "backslash",
        0x2B => "comma",
        0x2C => "slash",
        0x2D => "n",
        0x2E => "m",
        0x2F => "dot",
        0x30 => "tab",
        0x31 => "spc",
        0x32 => "grave_accent",
        0x33 => "backspace",
        0x35 => "esc",
        0x37 => "meta_l",
        0x38 => "shift",
        0x39 => "caps_lock",
        0x3A => "alt",
        0x3B => "ctrl",
        0x3C => "shift_r",
        0x3D => "alt_r",
        0x3E => "ctrl_r",
        0x4C => "kp_enter",
        0x60 => "f5",
        0x61 => "f6",
        0x62 => "f7",
        0x63 => "f3",
        0x64 => "f8",
        0x65 => "f9",
        0x67 => "f11",
        0x6D => "f10",
        0x6F => "f12",
        0x72 => "insert",
        0x73 => "home",
        0x74 => "pgup",
        0x75 => "delete",
        0x76 => "f4",
        0x77 => "end",
        0x78 => "f2",
        0x79 => "pgdn",
        0x7A => "f1",
        0x7B => "left",
        0x7C => "right",
        0x7D => "down",
        0x7E => "up",
        _ => return None,
    };
    Some(qcode)
}

#[must_use]
const fn ascii_plain_qcode(ch: char) -> Option<&'static str> {
    let qcode = match ch {
        '0' => "0",
        '1' => "1",
        '2' => "2",
        '3' => "3",
        '4' => "4",
        '5' => "5",
        '6' => "6",
        '7' => "7",
        '8' => "8",
        '9' => "9",
        'a' => "a",
        'b' => "b",
        'c' => "c",
        'd' => "d",
        'e' => "e",
        'f' => "f",
        'g' => "g",
        'h' => "h",
        'i' => "i",
        'j' => "j",
        'k' => "k",
        'l' => "l",
        'm' => "m",
        'n' => "n",
        'o' => "o",
        'p' => "p",
        'q' => "q",
        'r' => "r",
        's' => "s",
        't' => "t",
        'u' => "u",
        'v' => "v",
        'w' => "w",
        'x' => "x",
        'y' => "y",
        'z' => "z",
        '-' => "minus",
        '=' => "equal",
        '[' => "bracket_left",
        ']' => "bracket_right",
        ';' => "semicolon",
        '\'' => "apostrophe",
        '`' => "grave_accent",
        '\\' => "backslash",
        ',' => "comma",
        '.' => "dot",
        '/' => "slash",
        ' ' => "spc",
        '\n' | '\r' => "ret",
        '\t' => "tab",
        _ => return None,
    };
    Some(qcode)
}

#[must_use]
const fn ascii_shifted_qcode(ch: char) -> Option<&'static str> {
    let qcode = match ch {
        '!' => "1",
        '@' => "2",
        '#' => "3",
        '$' => "4",
        '%' => "5",
        '^' => "6",
        '&' => "7",
        '*' => "8",
        '(' => "9",
        ')' => "0",
        '_' => "minus",
        '+' => "equal",
        '{' => "bracket_left",
        '}' => "bracket_right",
        ':' => "semicolon",
        '"' => "apostrophe",
        '~' => "grave_accent",
        '|' => "backslash",
        '<' => "comma",
        '>' => "dot",
        '?' => "slash",
        _ => return None,
    };
    Some(qcode)
}

/// US-layout ASCII character -> `(needs_shift, qcode)` for `text` events.
#[must_use]
pub fn ascii_to_qcode(ch: char) -> Option<(bool, &'static str)> {
    if let Some(qcode) = ascii_shifted_qcode(ch) {
        return Some((true, qcode));
    }
    if ch.is_ascii_uppercase()
        && let Some(qcode) = ascii_plain_qcode(ch.to_ascii_lowercase())
    {
        return Some((true, qcode));
    }
    ascii_plain_qcode(ch).map(|qcode| (false, qcode))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evdev_keymap_and_ascii_tables_complete() {
        assert_eq!(kvk_to_evdev(0x00), Some(30)); // A
        assert_eq!(kvk_to_evdev(0x24), Some(28)); // Return
        assert_eq!(kvk_to_evdev(0x35), Some(1)); // Escape
        assert_eq!(kvk_to_evdev(0x37), Some(125)); // LeftMeta
        assert_eq!(kvk_to_evdev(0x7A), Some(59)); // F1
        assert_eq!(kvk_to_evdev(0x6F), Some(88)); // F12
        assert_eq!(kvk_to_evdev(0x7B), Some(105)); // LeftArrow
        assert_eq!(kvk_to_evdev(0x7E), Some(103)); // UpArrow
        assert_eq!(kvk_to_evdev(0xFF), None);

        assert_eq!(button_to_evdev(1), BTN_LEFT);
        assert_eq!(button_to_evdev(2), BTN_MIDDLE);
        assert_eq!(button_to_evdev(3), BTN_RIGHT);
        assert_eq!(button_to_evdev(99), BTN_LEFT);

        assert_eq!(ascii_to_evdev('a'), Some((false, 30)));
        assert_eq!(ascii_to_evdev('A'), Some((true, 30)));
        assert_eq!(ascii_to_evdev('0'), Some((false, 11)));
        assert_eq!(ascii_to_evdev(')'), Some((true, 11)));
        assert_eq!(ascii_to_evdev(' '), Some((false, 57)));
        assert_eq!(ascii_to_evdev('\n'), Some((false, 28)));
        assert_eq!(ascii_to_evdev('?'), Some((true, 53)));
        assert_eq!(ascii_to_evdev('\u{1F600}'), None);
    }

    #[test]
    fn qcode_keymap_and_ascii_tables_complete() {
        assert_eq!(kvk_to_qcode(0x00), Some("a"));
        assert_eq!(kvk_to_qcode(0x24), Some("ret"));
        assert_eq!(kvk_to_qcode(0x35), Some("esc"));
        assert_eq!(kvk_to_qcode(0x37), Some("meta_l"));
        assert_eq!(kvk_to_qcode(0x7A), Some("f1"));
        assert_eq!(kvk_to_qcode(0x6F), Some("f12"));
        assert_eq!(kvk_to_qcode(0x7B), Some("left"));
        assert_eq!(kvk_to_qcode(0x7E), Some("up"));
        assert_eq!(kvk_to_qcode(0xFF), None);

        assert_eq!(button_to_qmp(1), "left");
        assert_eq!(button_to_qmp(2), "middle");
        assert_eq!(button_to_qmp(3), "right");
        assert_eq!(button_to_qmp(42), "left");

        assert_eq!(ascii_to_qcode('a'), Some((false, "a")));
        assert_eq!(ascii_to_qcode('A'), Some((true, "a")));
        assert_eq!(ascii_to_qcode(' '), Some((false, "spc")));
        assert_eq!(ascii_to_qcode('\n'), Some((false, "ret")));
        assert_eq!(ascii_to_qcode('@'), Some((true, "2")));
        assert_eq!(ascii_to_qcode('?'), Some((true, "slash")));
        assert_eq!(ascii_to_qcode('\u{1F600}'), None);
    }
}
