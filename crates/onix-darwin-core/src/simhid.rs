// SPDX-License-Identifier: Apache-2.0

//! Direct `simhid.sock` client (`@<N> ` multi-display prefixing, touch/pointer/
//! scroll/edge-swipe/pinch/key/orientation/iPhone Duo pose), plus input/decoration
//! mode enums and Linux evdev -> macOS Carbon kVK -> USB HID Usage Page 7 maps.

use std::io::Write;
use std::os::unix::net::UnixStream;
use std::sync::Mutex;
use std::time::Duration;

use crate::MAX_DISPLAY_ID;
use crate::proto::{clamp_range, clamp01};
use crate::sfbr::{DuoPose, SfbrGeom};
use crate::time::sleep_ms;

pub const SIMHID_EDGE_MARGIN: f64 = 0.04;
pub const SIMHID_SCROLL_STEPS: i32 = 4;
pub const SIMHID_WHEEL_NOTCH_PX: f64 = 40.0;
pub const SIMHID_HID_LEFT_CTRL: i32 = 224;
pub const SIMHID_EDGE_SWIPE_STEPS: i32 = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputMode {
    Auto,
    Pointer,
    Touch,
}

impl InputMode {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Pointer => "pointer",
            Self::Touch => "touch",
        }
    }

    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "auto" => Some(Self::Auto),
            "pointer" => Some(Self::Pointer),
            "touch" => Some(Self::Touch),
            _ => None,
        }
    }

    #[must_use]
    pub fn resolve(self, w: u32, h: u32) -> Self {
        match self {
            Self::Pointer => Self::Pointer,
            Self::Touch => Self::Touch,
            Self::Auto => {
                if w == 0 || h == 0 {
                    Self::Touch
                } else if w >= h || (h as f64) / (w as f64) < 1.8 {
                    Self::Pointer
                } else {
                    Self::Touch
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecorationMode {
    Ssd,
    Csd,
    Auto,
}

impl DecorationMode {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ssd => "ssd",
            Self::Csd => "csd",
            Self::Auto => "auto",
        }
    }

    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "ssd" => Some(Self::Ssd),
            "csd" => Some(Self::Csd),
            "auto" => Some(Self::Auto),
            _ => None,
        }
    }
}

/// macOS Carbon kVK virtual keycode -> USB HID Usage Page 7.
#[must_use]
pub const fn kvk_to_hid_usage(kvk: i32, ctrl_as_cmd: bool) -> Option<i32> {
    let usage = match kvk {
        0x00 => 0x04, // A
        0x01 => 0x16, // S
        0x02 => 0x07, // D
        0x03 => 0x09, // F
        0x04 => 0x0B, // H
        0x05 => 0x0A, // G
        0x06 => 0x1D, // Z
        0x07 => 0x1B, // X
        0x08 => 0x06, // C
        0x09 => 0x19, // V
        0x0B => 0x05, // B
        0x0C => 0x14, // Q
        0x0D => 0x1A, // W
        0x0E => 0x08, // E
        0x0F => 0x15, // R
        0x10 => 0x1C, // Y
        0x11 => 0x17, // T
        0x12 => 0x1E, // 1
        0x13 => 0x1F, // 2
        0x14 => 0x20, // 3
        0x15 => 0x21, // 4
        0x16 => 0x23, // 6
        0x17 => 0x22, // 5
        0x18 => 0x2E, // Equal
        0x19 => 0x26, // 9
        0x1A => 0x24, // 7
        0x1B => 0x2D, // Minus
        0x1C => 0x25, // 8
        0x1D => 0x27, // 0
        0x1E => 0x30, // RightBracket
        0x1F => 0x12, // O
        0x20 => 0x18, // U
        0x21 => 0x2F, // LeftBracket
        0x22 => 0x0C, // I
        0x23 => 0x13, // P
        0x24 => 0x28, // Return
        0x25 => 0x0F, // L
        0x26 => 0x0D, // J
        0x27 => 0x34, // Quote
        0x28 => 0x0E, // K
        0x29 => 0x33, // Semicolon
        0x2A => 0x31, // Backslash
        0x2B => 0x36, // Comma
        0x2C => 0x38, // Slash
        0x2D => 0x11, // N
        0x2E => 0x10, // M
        0x2F => 0x37, // Period
        0x30 => 0x2B, // Tab
        0x31 => 0x2C, // Space
        0x32 => 0x35, // Grave
        0x33 => 0x2A, // Backspace
        0x35 => 0x29, // Escape
        0x36 => 0xE7, // RightCommand
        0x37 => 0xE3, // LeftCommand
        0x38 => 0xE1, // LeftShift
        0x39 => 0x39, // CapsLock
        0x3A => 0xE2, // LeftAlt
        0x3B => {
            if ctrl_as_cmd {
                0xE3
            } else {
                0xE0
            }
        }
        0x3C => 0xE5, // RightShift
        0x3D => 0xE6, // RightAlt
        0x3E => {
            if ctrl_as_cmd {
                0xE7
            } else {
                0xE4
            }
        }
        0x4C => 0x58, // KeypadEnter
        0x60 => 0x3E, // F5
        0x61 => 0x3F, // F6
        0x62 => 0x40, // F7
        0x63 => 0x3C, // F3
        0x64 => 0x41, // F8
        0x65 => 0x42, // F9
        0x67 => 0x44, // F11
        0x6D => 0x43, // F10
        0x6F => 0x45, // F12
        0x73 => 0x4A, // Home
        0x74 => 0x4B, // PageUp
        0x75 => 0x4C, // ForwardDelete
        0x76 => 0x3D, // F4
        0x77 => 0x4D, // End
        0x78 => 0x3B, // F2
        0x79 => 0x4E, // PageDown
        0x7A => 0x3A, // F1
        0x7B => 0x50, // LeftArrow
        0x7C => 0x4F, // RightArrow
        0x7D => 0x51, // DownArrow
        0x7E => 0x52, // UpArrow
        _ => return None,
    };
    Some(usage)
}

/// Linux evdev keycode (`linux/input-event-codes.h`) -> macOS Carbon kVK virtual keycode.
#[must_use]
pub const fn evdev_to_kvk(code: u32) -> Option<i32> {
    let kvk = match code {
        30 => 0x00,  // KEY_A
        31 => 0x01,  // KEY_S
        32 => 0x02,  // KEY_D
        33 => 0x03,  // KEY_F
        35 => 0x04,  // KEY_H
        34 => 0x05,  // KEY_G
        44 => 0x06,  // KEY_Z
        45 => 0x07,  // KEY_X
        46 => 0x08,  // KEY_C
        47 => 0x09,  // KEY_V
        48 => 0x0B,  // KEY_B
        16 => 0x0C,  // KEY_Q
        17 => 0x0D,  // KEY_W
        18 => 0x0E,  // KEY_E
        19 => 0x0F,  // KEY_R
        21 => 0x10,  // KEY_Y
        20 => 0x11,  // KEY_T
        2 => 0x12,   // KEY_1
        3 => 0x13,   // KEY_2
        4 => 0x14,   // KEY_3
        5 => 0x15,   // KEY_4
        7 => 0x16,   // KEY_6
        6 => 0x17,   // KEY_5
        13 => 0x18,  // KEY_EQUAL
        10 => 0x19,  // KEY_9
        8 => 0x1A,   // KEY_7
        12 => 0x1B,  // KEY_MINUS
        9 => 0x1C,   // KEY_8
        11 => 0x1D,  // KEY_0
        27 => 0x1E,  // KEY_RIGHTBRACE
        24 => 0x1F,  // KEY_O
        22 => 0x20,  // KEY_U
        26 => 0x21,  // KEY_LEFTBRACE
        23 => 0x22,  // KEY_I
        25 => 0x23,  // KEY_P
        28 => 0x24,  // KEY_ENTER
        38 => 0x25,  // KEY_L
        36 => 0x26,  // KEY_J
        40 => 0x27,  // KEY_APOSTROPHE
        37 => 0x28,  // KEY_K
        39 => 0x29,  // KEY_SEMICOLON
        43 => 0x2A,  // KEY_BACKSLASH
        51 => 0x2B,  // KEY_COMMA
        53 => 0x2C,  // KEY_SLASH
        49 => 0x2D,  // KEY_N
        50 => 0x2E,  // KEY_M
        52 => 0x2F,  // KEY_DOT
        15 => 0x30,  // KEY_TAB
        57 => 0x31,  // KEY_SPACE
        41 => 0x32,  // KEY_GRAVE
        14 => 0x33,  // KEY_BACKSPACE
        1 => 0x35,   // KEY_ESC
        126 => 0x36, // KEY_RIGHTMETA
        125 => 0x37, // KEY_LEFTMETA
        42 => 0x38,  // KEY_LEFTSHIFT
        58 => 0x39,  // KEY_CAPSLOCK
        56 => 0x3A,  // KEY_LEFTALT
        29 => 0x3B,  // KEY_LEFTCTRL
        54 => 0x3C,  // KEY_RIGHTSHIFT
        100 => 0x3D, // KEY_RIGHTALT
        97 => 0x3E,  // KEY_RIGHTCTRL
        96 => 0x4C,  // KEY_KPENTER
        63 => 0x60,  // KEY_F5
        64 => 0x61,  // KEY_F6
        65 => 0x62,  // KEY_F7
        61 => 0x63,  // KEY_F3
        66 => 0x64,  // KEY_F8
        67 => 0x65,  // KEY_F9
        87 => 0x67,  // KEY_F11
        68 => 0x6D,  // KEY_F10
        88 => 0x6F,  // KEY_F12
        102 => 0x73, // KEY_HOME
        104 => 0x74, // KEY_PAGEUP
        111 => 0x75, // KEY_DELETE
        62 => 0x76,  // KEY_F4
        107 => 0x77, // KEY_END
        60 => 0x78,  // KEY_F2
        109 => 0x79, // KEY_PAGEDOWN
        59 => 0x7A,  // KEY_F1
        105 => 0x7B, // KEY_LEFT
        106 => 0x7C, // KEY_RIGHT
        108 => 0x7D, // KEY_DOWN
        103 => 0x7E, // KEY_UP
        _ => return None,
    };
    Some(kvk)
}

#[derive(Debug)]
struct SimHidInner {
    sock_path: Option<String>,
    stream: Option<UnixStream>,
    ctrl_as_cmd: bool,
    active_display_id: i32,
    geom: Option<SfbrGeom>,
    effective_mode: InputMode,
    hwkb_enabled: bool,
    mode_configured: bool,
    session_init_sent: bool,
    right_ctrl_down: bool,
    commands_sent: u64,
}

pub struct SimHidClient {
    inner: Mutex<SimHidInner>,
}

impl SimHidClient {
    #[must_use]
    pub fn new(sock_path: Option<String>, ctrl_as_cmd: bool) -> Self {
        Self {
            inner: Mutex::new(SimHidInner {
                sock_path: sock_path.filter(|s| !s.is_empty()),
                stream: None,
                ctrl_as_cmd,
                active_display_id: 0,
                geom: None,
                effective_mode: InputMode::Touch,
                hwkb_enabled: false,
                mode_configured: false,
                session_init_sent: false,
                right_ctrl_down: false,
                commands_sent: 0,
            }),
        }
    }

    #[must_use]
    pub fn has_sock(&self) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .sock_path
            .is_some()
    }

    #[must_use]
    pub fn commands_sent(&self) -> u64 {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .commands_sent
    }

    pub fn set_display_id(&self, display_id: i32) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.active_display_id = if (0..=MAX_DISPLAY_ID).contains(&display_id) {
            display_id
        } else {
            0
        };
    }

    #[must_use]
    pub fn display_id(&self) -> i32 {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .active_display_id
    }

    #[must_use]
    pub fn effective_mode(&self) -> InputMode {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .effective_mode
    }

    pub fn set_geom(&self, geom: SfbrGeom) {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .geom = Some(geom);
    }

    fn connect_path(path: &str) -> Option<UnixStream> {
        for attempt in 0..3 {
            if let Ok(s) = UnixStream::connect(path) {
                let _ = s.set_write_timeout(Some(Duration::from_millis(250)));
                return Some(s);
            }
            if attempt < 2 {
                sleep_ms(20);
            }
        }
        None
    }

    fn write_raw_locked(inner: &mut SimHidInner, line: &str) -> bool {
        let Some(ref mut stream) = inner.stream else {
            return false;
        };
        if line.len() + 2 > 256 {
            return false;
        }
        let mut buf = [0u8; 256];
        buf[..line.len()].copy_from_slice(line.as_bytes());
        buf[line.len()] = b'\n';
        if stream.write_all(&buf[..line.len() + 1]).is_err() {
            return false;
        }
        inner.commands_sent += 1;
        true
    }

    fn maybe_send_init_locked(inner: &mut SimHidInner) -> bool {
        if !inner.mode_configured || inner.session_init_sent || inner.stream.is_none() {
            return true;
        }
        if inner.hwkb_enabled && !Self::write_raw_locked(inner, "hwkb connect") {
            return false;
        }
        if inner.effective_mode == InputMode::Pointer
            && !Self::write_raw_locked(inner, "trackpad on")
        {
            return false;
        }
        inner.session_init_sent = true;
        true
    }

    pub fn configure_mode(&self, effective_mode: InputMode, hwkb_enabled: bool) {
        let release_right_ctrl = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let release = inner.effective_mode != effective_mode && inner.right_ctrl_down;
            if release {
                inner.right_ctrl_down = false;
            }
            let changed = !inner.mode_configured
                || inner.effective_mode != effective_mode
                || inner.hwkb_enabled != hwkb_enabled;
            inner.effective_mode = effective_mode;
            inner.hwkb_enabled = hwkb_enabled;
            inner.mode_configured = true;
            if changed {
                inner.session_init_sent = false;
            }
            if !inner.session_init_sent
                && (inner.hwkb_enabled || inner.effective_mode == InputMode::Pointer)
                && let Some(path) = inner.sock_path.clone()
            {
                if inner.stream.is_none() {
                    inner.stream = Self::connect_path(&path);
                }
                if inner.stream.is_some() && !Self::maybe_send_init_locked(&mut inner) {
                    inner.stream = None;
                    inner.session_init_sent = false;
                }
            }
            release
        };
        if release_right_ctrl {
            let _ = self.send_line(&format!("key up {SIMHID_HID_LEFT_CTRL}"));
        }
    }

    pub fn send_line(&self, line: &str) -> bool {
        if line.len() + 2 > 256 {
            return false;
        }
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(path) = inner.sock_path.clone() else {
            return false;
        };
        for _ in 0..2 {
            if inner.stream.is_none() {
                inner.stream = Self::connect_path(&path);
                if inner.stream.is_some() {
                    inner.session_init_sent = false;
                }
            }
            if inner.stream.is_none() {
                return false;
            }
            if Self::maybe_send_init_locked(&mut inner) && Self::write_raw_locked(&mut inner, line) {
                return true;
            }
            inner.stream = None;
            inner.session_init_sent = false;
        }
        false
    }

    pub fn send_screen_line(&self, line: &str) -> bool {
        let did = self.display_id();
        if did > 1 {
            self.send_line(&format!("@{did} {line}"))
        } else {
            self.send_line(line)
        }
    }

    fn remap_point(&self, wx: f64, wy: f64) -> (f64, f64) {
        let nx = clamp01(wx);
        let ny = clamp01(wy);
        let geom = self.inner.lock().unwrap_or_else(|e| e.into_inner()).geom;
        let Some(g) = geom else {
            return (nx, ny);
        };
        let (cx_n, cy_n) = match g.rotate_deg {
            90 => (ny, 1.0 - nx),
            180 => (1.0 - nx, 1.0 - ny),
            270 => (1.0 - ny, nx),
            _ => (nx, ny),
        };
        if g.crop_x == 0 && g.crop_y == 0 && g.crop_w == g.src_w && g.crop_h == g.src_h {
            (clamp01(cx_n), clamp01(cy_n))
        } else {
            (
                clamp01(((g.crop_x as f64) + cx_n * (g.crop_w as f64)) / (g.src_w as f64)),
                clamp01(((g.crop_y as f64) + cy_n * (g.crop_h as f64)) / (g.src_h as f64)),
            )
        }
    }

    fn remap_pointer_point(&self, wx: f64, wy: f64) -> (f64, f64) {
        let geom = self.inner.lock().unwrap_or_else(|e| e.into_inner()).geom;
        if let Some(g) = geom
            && g.ui_landscape_270
        {
            let nx = clamp01(wx);
            let ny = clamp01(wy);
            let top_px = (g.src_w as f64) - ((g.crop_x + g.crop_w) as f64);
            let fx = clamp01(((g.crop_y as f64) + nx * (g.crop_h as f64)) / (g.src_h as f64));
            let fy = clamp01((top_px + ny * (g.crop_w as f64)) / (g.src_w as f64));
            return (fx, fy);
        }
        self.remap_point(wx, wy)
    }

    fn edge_name(x: f64, y: f64) -> &'static str {
        if y >= 1.0 - SIMHID_EDGE_MARGIN {
            "bottom"
        } else if y <= SIMHID_EDGE_MARGIN {
            "top"
        } else if x <= SIMHID_EDGE_MARGIN {
            "left"
        } else if x >= 1.0 - SIMHID_EDGE_MARGIN {
            "right"
        } else {
            "none"
        }
    }

    pub fn send_touch_move(&self, wx: f64, wy: f64) {
        let (fx, fy) = self.remap_point(wx, wy);
        let _ = self.send_screen_line(&format!("touch move {fx:.5} {fy:.5}"));
    }

    pub fn send_pointer_at(&self, wx: f64, wy: f64) {
        let (fx, fy) = self.remap_pointer_point(wx, wy);
        let _ = self.send_screen_line(&format!("pointer at {fx:.5} {fy:.5}"));
    }

    pub fn send_touch_button(&self, down: bool, wx: f64, wy: f64) {
        let (fx, fy) = self.remap_point(wx, wy);
        let line = if down {
            format!("touch down {fx:.5} {fy:.5} {}", Self::edge_name(fx, fy))
        } else {
            format!("touch up {fx:.5} {fy:.5}")
        };
        let _ = self.send_screen_line(&line);
    }

    pub fn send_mouse_button(&self, onix_btn: i32, down: bool, wx: f64, wy: f64) {
        if self.effective_mode() == InputMode::Pointer {
            match onix_btn {
                1 => {
                    self.send_pointer_at(wx, wy);
                    let _ = self.send_screen_line(if down {
                        "pointer button down"
                    } else {
                        "pointer button up"
                    });
                }
                2 => {
                    let _ = self.send_line(if down {
                        "button home down"
                    } else {
                        "button home up"
                    });
                }
                3 => {
                    self.send_pointer_at(wx, wy);
                    if down {
                        if self.send_line(&format!("key down {SIMHID_HID_LEFT_CTRL}")) {
                            self.inner
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .right_ctrl_down = true;
                        }
                        let _ = self.send_screen_line("pointer button down");
                    } else {
                        let _ = self.send_screen_line("pointer button up");
                        self.inner
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .right_ctrl_down = false;
                        let _ = self.send_line(&format!("key up {SIMHID_HID_LEFT_CTRL}"));
                    }
                }
                _ => {}
            }
            return;
        }
        match onix_btn {
            1 => self.send_touch_button(down, wx, wy),
            2 => {
                let _ = self.send_line(if down {
                    "button home down"
                } else {
                    "button home up"
                });
            }
            3 => {
                let was_ctrl = {
                    let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                    let prev = g.right_ctrl_down;
                    if !down {
                        g.right_ctrl_down = false;
                    }
                    prev
                };
                if !down && was_ctrl {
                    let _ = self.send_screen_line("pointer button up");
                    let _ = self.send_line(&format!("key up {SIMHID_HID_LEFT_CTRL}"));
                } else {
                    let _ = self.send_line(if down {
                        "button lock down"
                    } else {
                        "button lock up"
                    });
                }
            }
            _ => {}
        }
    }

    pub fn send_orientation(&self, landscape: bool) -> bool {
        self.send_line(if landscape {
            "orientation landscapeLeft"
        } else {
            "orientation portrait"
        })
    }

    pub fn send_scroll(&self, wx: f64, wy: f64, dx: f64, dy: f64, pw: f64, ph: f64) {
        if self.effective_mode() == InputMode::Pointer {
            let px_dx = dx * SIMHID_WHEEL_NOTCH_PX;
            let px_dy = -dy * SIMHID_WHEEL_NOTCH_PX;
            if px_dx == 0.0 && px_dy == 0.0 {
                return;
            }
            let (fx, fy) = self.remap_pointer_point(wx, wy);
            let eff_pw = pw.max(1.0);
            let eff_ph = ph.max(1.0);
            let _ = self.send_screen_line(&format!(
                "wheel px {px_dx:.2} {px_dy:.2} {fx:.5} {fy:.5} {eff_pw:.1} {eff_ph:.1}"
            ));
            return;
        }

        const STEP: f64 = 0.08;
        let wdx = clamp_range(dx * STEP, -0.4, 0.4);
        let wdy = clamp_range(dy * STEP, -0.4, 0.4);
        let (sx, sy) = self.remap_point(wx, wy);
        let (ex, ey) = self.remap_point(clamp01(wx + wdx), clamp01(wy + wdy));

        let _ = self.send_screen_line(&format!("touch down {sx:.5} {sy:.5} none"));
        for i in 1..=SIMHID_SCROLL_STEPS {
            let t = (i as f64) / (SIMHID_SCROLL_STEPS as f64);
            let mx = clamp01(sx + (ex - sx) * t);
            let my = clamp01(sy + (ey - sy) * t);
            let _ = self.send_screen_line(&format!("touch move {mx:.5} {my:.5}"));
        }
        let _ = self.send_screen_line(&format!("touch up {ex:.5} {ey:.5}"));
    }

    pub fn send_edge_swipe(&self, forward: bool) {
        let wx0 = if forward { 0.985 } else { 0.015 };
        let wx1 = if forward { 0.550 } else { 0.450 };
        let wy = 0.500;
        let (sx, sy) = self.remap_point(wx0, wy);
        let (ex, ey) = self.remap_point(wx1, wy);

        let _ = self.send_screen_line(&format!(
            "touch down {sx:.5} {sy:.5} {}",
            Self::edge_name(sx, sy)
        ));
        for i in 1..=SIMHID_EDGE_SWIPE_STEPS {
            let t = (i as f64) / (SIMHID_EDGE_SWIPE_STEPS as f64);
            let mx = clamp01(sx + (ex - sx) * t);
            let my = clamp01(sy + (ey - sy) * t);
            let _ = self.send_screen_line(&format!("touch move {mx:.5} {my:.5}"));
        }
        let _ = self.send_screen_line(&format!("touch up {ex:.5} {ey:.5}"));
    }

    pub fn send_pinch_zoom(&self, wx: f64, wy: f64, scale_delta: f64, pw: f64, ph: f64) {
        if scale_delta == 0.0 {
            return;
        }
        if self.effective_mode() == InputMode::Pointer {
            let _ = self.send_line(&format!("key down {SIMHID_HID_LEFT_CTRL}"));
            self.send_scroll(wx, wy, 0.0, scale_delta * 6.0, pw, ph);
            let _ = self.send_line(&format!("key up {SIMHID_HID_LEFT_CTRL}"));
        } else {
            self.send_scroll(wx, wy, 0.0, scale_delta * 4.0, pw, ph);
        }
    }

    pub fn send_key(&self, kvk: i32, down: bool) {
        let ctrl_as_cmd = self
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .ctrl_as_cmd;
        let Some(usage) = kvk_to_hid_usage(kvk, ctrl_as_cmd) else {
            return;
        };
        let state = if down { "down" } else { "up" };
        let _ = self.send_line(&format!("key {state} {usage}"));
    }

    pub fn send_duo_pose(&self, pose: DuoPose) -> bool {
        if !self.has_sock() {
            return false;
        }
        self.send_line(match pose {
            DuoPose::Unfolded => "unfold",
            DuoPose::Folded => "fold",
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_mode_resolution() {
        assert_eq!(InputMode::Auto.resolve(1668, 2420), InputMode::Pointer);
        assert_eq!(InputMode::Auto.resolve(1179, 2556), InputMode::Touch);
        assert_eq!(InputMode::Auto.resolve(1280, 800), InputMode::Pointer);
    }

    #[test]
    fn keycode_mapping_ctrl_as_cmd() {
        assert_eq!(evdev_to_kvk(30), Some(0x00)); // KEY_A -> kVK_ANSI_A
        assert_eq!(kvk_to_hid_usage(0x3B, true), Some(0xE3));
        assert_eq!(kvk_to_hid_usage(0x3B, false), Some(0xE0));
        assert_eq!(kvk_to_hid_usage(0x3E, true), Some(0xE7));
        assert_eq!(kvk_to_hid_usage(0x3E, false), Some(0xE4));
    }

    #[test]
    fn right_click_ctrl_released_on_mode_change_and_write_timeout_set() {
        use std::io::Read;
        use std::os::unix::net::UnixListener;

        let sock_path = std::env::temp_dir().join(format!(
            "onix-simhid-test-{}-{}.sock",
            std::process::id(),
            crate::time::now_monotonic_ns()
        ));
        let _ = std::fs::remove_file(&sock_path);
        let listener = UnixListener::bind(&sock_path).expect("bind test sock");

        let client = SimHidClient::new(Some(sock_path.to_string_lossy().into_owned()), true);
        let srv_handle = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().expect("accept");
            let mut data = String::new();
            let _ = conn.read_to_string(&mut data);
            data
        });

        client.configure_mode(InputMode::Pointer, true);
        {
            let inner = client.inner.lock().unwrap();
            let timeout = inner
                .stream
                .as_ref()
                .expect("connected")
                .write_timeout()
                .expect("write_timeout");
            assert_eq!(timeout, Some(Duration::from_millis(250)));
        }

        // Right-click down in Pointer mode holds LEFT_CTRL; switching to Touch must release it.
        client.send_mouse_button(3, true, 0.5, 0.5);
        client.configure_mode(InputMode::Touch, false);
        drop(client);

        let lines = srv_handle.join().expect("server thread");
        assert!(
            lines.contains(&format!("key down {SIMHID_HID_LEFT_CTRL}\n")),
            "expected key down in:\n{lines}"
        );
        assert!(
            lines.contains(&format!("key up {SIMHID_HID_LEFT_CTRL}\n")),
            "expected key up after mode change in:\n{lines}"
        );
        let _ = std::fs::remove_file(&sock_path);
    }
}
