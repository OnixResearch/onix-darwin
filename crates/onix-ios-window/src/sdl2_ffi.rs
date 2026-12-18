// SPDX-License-Identifier: Apache-2.0

//! Thin, verified SDL2 2.x C ABI bindings for Linux (`x86_64` and `aarch64`).
//!
//! All constants and `SDL_Event` byte offsets are verified against the SDL2 2.x
//! headers (`sizeof(SDL_Event) == 56`, `align == 8`).

use std::ffi::{CStr, c_char, c_float, c_int, c_void};

/* ---------- Opaque SDL2 handle types ---------- */

#[repr(C)]
pub struct SdlWindow {
    _private: [u8; 0],
}

#[repr(C)]
pub struct SdlRenderer {
    _private: [u8; 0],
}

#[repr(C)]
pub struct SdlTexture {
    _private: [u8; 0],
}

#[repr(C)]
pub struct SdlGameController {
    _private: [u8; 0],
}

#[repr(C)]
pub struct SdlJoystick {
    _private: [u8; 0],
}

pub type SdlJoystickId = i32;

/* ---------- Geometry ---------- */

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SdlRect {
    pub x: c_int,
    pub y: c_int,
    pub w: c_int,
    pub h: c_int,
}

/* ---------- Constants ---------- */

pub const SDL_INIT_VIDEO: u32 = 0x0000_0020;
pub const SDL_INIT_GAMECONTROLLER: u32 = 0x0000_2000;
pub const SDL_INIT_EVENTS: u32 = 0x0000_4000;

pub const SDL_HINT_VIDEODRIVER: &CStr = c"SDL_VIDEODRIVER";
pub const SDL_HINT_APP_ID: &CStr = c"SDL_APP_ID";
pub const SDL_HINT_RENDER_SCALE_QUALITY: &CStr = c"SDL_RENDER_SCALE_QUALITY";
pub const SDL_HINT_VIDEO_ALLOW_SCREENSAVER: &CStr = c"SDL_VIDEO_ALLOW_SCREENSAVER";

pub const SDL_WINDOWPOS_UNDEFINED: c_int = 0x1FFF_0000;

pub const SDL_WINDOW_BORDERLESS: u32 = 0x0000_0010;
pub const SDL_WINDOW_RESIZABLE: u32 = 0x0000_0020;
pub const SDL_WINDOW_INPUT_FOCUS: u32 = 0x0000_0200;
pub const SDL_WINDOW_MOUSE_FOCUS: u32 = 0x0000_0400;
pub const SDL_WINDOW_FULLSCREEN_DESKTOP: u32 = 0x0000_1001;
pub const SDL_WINDOW_ALLOW_HIGHDPI: u32 = 0x0000_2000;
pub const SDL_WINDOW_ALWAYS_ON_TOP: u32 = 0x0000_8000;

pub const SDL_RENDERER_SOFTWARE: u32 = 0x0000_0001;
pub const SDL_RENDERER_ACCELERATED: u32 = 0x0000_0002;
pub const SDL_RENDERER_PRESENTVSYNC: u32 = 0x0000_0004;

/// On little-endian Linux (`x86_64`, `aarch64`), `SDL_PIXELFORMAT_BGRA32` is
/// identical to `SDL_PIXELFORMAT_ARGB8888` (`0x16362004`): bytes `[B, G, R, A]`.
pub const SDL_PIXELFORMAT_BGRA32: u32 = 0x1636_2004;

pub const SDL_TEXTUREACCESS_STATIC: c_int = 0;
pub const SDL_TEXTUREACCESS_STREAMING: c_int = 1;
pub const SDL_BLENDMODE_BLEND: c_int = 1;

pub const SDL_DISABLE: c_int = 0;
pub const SDL_ENABLE: c_int = 1;

/* ---------- Event types ---------- */

pub const SDL_QUIT: u32 = 0x100;
pub const SDL_WINDOWEVENT: u32 = 0x200;
pub const SDL_KEYDOWN: u32 = 0x300;
pub const SDL_KEYUP: u32 = 0x301;
pub const SDL_TEXTINPUT: u32 = 0x303;
pub const SDL_MOUSEMOTION: u32 = 0x400;
pub const SDL_MOUSEBUTTONDOWN: u32 = 0x401;
pub const SDL_MOUSEBUTTONUP: u32 = 0x402;
pub const SDL_MOUSEWHEEL: u32 = 0x403;
pub const SDL_CONTROLLERAXISMOTION: u32 = 0x650;
pub const SDL_CONTROLLERBUTTONDOWN: u32 = 0x651;
pub const SDL_CONTROLLERBUTTONUP: u32 = 0x652;
pub const SDL_CONTROLLERDEVICEADDED: u32 = 0x653;
pub const SDL_CONTROLLERDEVICEREMOVED: u32 = 0x654;
pub const SDL_FINGERDOWN: u32 = 0x700;
pub const SDL_FINGERUP: u32 = 0x701;
pub const SDL_FINGERMOTION: u32 = 0x702;
pub const SDL_MULTIGESTURE: u32 = 0x802;
pub const SDL_DROPFILE: u32 = 0x1000;

/* ---------- Window event subtypes ---------- */

pub const SDL_WINDOWEVENT_SHOWN: u8 = 1;
pub const SDL_WINDOWEVENT_HIDDEN: u8 = 2;
pub const SDL_WINDOWEVENT_EXPOSED: u8 = 3;
pub const SDL_WINDOWEVENT_RESIZED: u8 = 5;
pub const SDL_WINDOWEVENT_SIZE_CHANGED: u8 = 6;
pub const SDL_WINDOWEVENT_MINIMIZED: u8 = 7;
pub const SDL_WINDOWEVENT_RESTORED: u8 = 9;
pub const SDL_WINDOWEVENT_ENTER: u8 = 10;
pub const SDL_WINDOWEVENT_LEAVE: u8 = 11;
pub const SDL_WINDOWEVENT_FOCUS_GAINED: u8 = 12;
pub const SDL_WINDOWEVENT_FOCUS_LOST: u8 = 13;
pub const SDL_WINDOWEVENT_CLOSE: u8 = 14;

/* ---------- Mouse & keyboard modifier constants ---------- */

pub const SDL_BUTTON_LEFT: u8 = 1;
pub const SDL_BUTTON_MIDDLE: u8 = 2;
pub const SDL_BUTTON_RIGHT: u8 = 3;
pub const SDL_BUTTON_LMASK: u32 = 1 << 0;
pub const SDL_BUTTON_MMASK: u32 = 1 << 1;
pub const SDL_BUTTON_RMASK: u32 = 1 << 2;
pub const SDL_MOUSEWHEEL_FLIPPED: u32 = 1;

pub const KMOD_SHIFT: u16 = 0x0003;
pub const KMOD_CTRL: u16 = 0x00C0;
pub const KMOD_ALT: u16 = 0x0300;
pub const KMOD_GUI: u16 = 0x0C00;

pub const SDL_NUM_SCANCODES: usize = 512;

/* ---------- GameController constants ---------- */

pub const SDL_CONTROLLER_BUTTON_A: u8 = 0;
pub const SDL_CONTROLLER_BUTTON_B: u8 = 1;
pub const SDL_CONTROLLER_BUTTON_X: u8 = 2;
pub const SDL_CONTROLLER_BUTTON_Y: u8 = 3;
pub const SDL_CONTROLLER_BUTTON_LEFTSHOULDER: u8 = 9;
pub const SDL_CONTROLLER_BUTTON_RIGHTSHOULDER: u8 = 10;
pub const SDL_CONTROLLER_BUTTON_DPAD_UP: u8 = 11;
pub const SDL_CONTROLLER_BUTTON_DPAD_DOWN: u8 = 12;
pub const SDL_CONTROLLER_BUTTON_DPAD_LEFT: u8 = 13;
pub const SDL_CONTROLLER_BUTTON_DPAD_RIGHT: u8 = 14;

pub const SDL_CONTROLLER_AXIS_LEFTX: u8 = 0;
pub const SDL_CONTROLLER_AXIS_LEFTY: u8 = 1;
pub const SDL_CONTROLLER_AXIS_RIGHTX: u8 = 2;
pub const SDL_CONTROLLER_AXIS_RIGHTY: u8 = 3;
pub const SDL_CONTROLLER_AXIS_TRIGGERLEFT: u8 = 4;
pub const SDL_CONTROLLER_AXIS_TRIGGERRIGHT: u8 = 5;

/* ---------- SDL_Event (56-byte 8-byte-aligned raw buffer + typed accessors) ---------- */

#[repr(C, align(8))]
#[derive(Clone, Copy)]
pub struct SdlEvent {
    pub raw: [u8; 56],
}

impl Default for SdlEvent {
    fn default() -> Self {
        Self::zeroed()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowEventData {
    pub event: u8,
    pub data1: i32,
    pub data2: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyEventData {
    pub repeat: bool,
    pub scancode: u32,
    pub keymod: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MouseMotionData {
    pub state: u32,
    pub x: i32,
    pub y: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MouseButtonData {
    pub button: u8,
    pub x: i32,
    pub y: i32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MouseWheelData {
    pub x: i32,
    pub y: i32,
    pub direction: u32,
    pub precise_x: f32,
    pub precise_y: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TouchFingerData {
    pub x: f32,
    pub y: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MultiGestureData {
    pub d_dist: f32,
    pub x: f32,
    pub y: f32,
    pub num_fingers: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ControllerAxisData {
    pub which: SdlJoystickId,
    pub axis: u8,
    pub value: i16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ControllerButtonData {
    pub button: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ControllerDeviceData {
    pub which: i32,
}

impl SdlEvent {
    #[must_use]
    pub const fn zeroed() -> Self {
        Self { raw: [0u8; 56] }
    }

    #[must_use]
    pub fn with_type(ev_type: u32) -> Self {
        let mut ev = Self::zeroed();
        ev.raw[0..4].copy_from_slice(&ev_type.to_ne_bytes());
        ev
    }

    #[must_use]
    pub fn event_type(&self) -> u32 {
        self.read_u32(0)
    }

    #[must_use]
    pub fn window_event(&self) -> WindowEventData {
        WindowEventData {
            event: self.raw[12],
            data1: self.read_i32(16),
            data2: self.read_i32(20),
        }
    }

    #[must_use]
    pub fn key_event(&self) -> KeyEventData {
        KeyEventData {
            repeat: self.raw[13] != 0,
            scancode: self.read_u32(16),
            keymod: self.read_u16(24),
        }
    }

    #[must_use]
    pub fn text_input(&self) -> String {
        let bytes = &self.raw[12..44];
        let nul = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
        String::from_utf8_lossy(&bytes[..nul]).into_owned()
    }

    #[must_use]
    pub fn mouse_motion(&self) -> MouseMotionData {
        MouseMotionData {
            state: self.read_u32(16),
            x: self.read_i32(20),
            y: self.read_i32(24),
        }
    }

    #[must_use]
    pub fn mouse_button(&self) -> MouseButtonData {
        MouseButtonData {
            button: self.raw[16],
            x: self.read_i32(20),
            y: self.read_i32(24),
        }
    }

    #[must_use]
    pub fn mouse_wheel(&self) -> MouseWheelData {
        MouseWheelData {
            x: self.read_i32(16),
            y: self.read_i32(20),
            direction: self.read_u32(24),
            precise_x: self.read_f32(28),
            precise_y: self.read_f32(32),
        }
    }

    #[must_use]
    pub fn touch_finger(&self) -> TouchFingerData {
        TouchFingerData {
            x: self.read_f32(24),
            y: self.read_f32(28),
        }
    }

    #[must_use]
    pub fn multi_gesture(&self) -> MultiGestureData {
        MultiGestureData {
            d_dist: self.read_f32(20),
            x: self.read_f32(24),
            y: self.read_f32(28),
            num_fingers: self.read_u16(32),
        }
    }

    #[must_use]
    pub fn drop_file_ptr(&self) -> *mut c_char {
        let mut ptr_bytes = [0u8; std::mem::size_of::<usize>()];
        ptr_bytes.copy_from_slice(&self.raw[8..8 + std::mem::size_of::<usize>()]);
        usize::from_ne_bytes(ptr_bytes) as *mut c_char
    }

    #[must_use]
    pub fn controller_axis(&self) -> ControllerAxisData {
        ControllerAxisData {
            which: self.read_i32(8),
            axis: self.raw[12],
            value: self.read_i16(16),
        }
    }

    #[must_use]
    pub fn controller_button(&self) -> ControllerButtonData {
        ControllerButtonData {
            button: self.raw[12],
        }
    }

    #[must_use]
    pub fn controller_device(&self) -> ControllerDeviceData {
        ControllerDeviceData {
            which: self.read_i32(8),
        }
    }

    fn read_u16(&self, off: usize) -> u16 {
        u16::from_ne_bytes([self.raw[off], self.raw[off + 1]])
    }

    fn read_i16(&self, off: usize) -> i16 {
        i16::from_ne_bytes([self.raw[off], self.raw[off + 1]])
    }

    fn read_u32(&self, off: usize) -> u32 {
        u32::from_ne_bytes([
            self.raw[off],
            self.raw[off + 1],
            self.raw[off + 2],
            self.raw[off + 3],
        ])
    }

    fn read_i32(&self, off: usize) -> i32 {
        i32::from_ne_bytes([
            self.raw[off],
            self.raw[off + 1],
            self.raw[off + 2],
            self.raw[off + 3],
        ])
    }

    fn read_f32(&self, off: usize) -> f32 {
        f32::from_ne_bytes([
            self.raw[off],
            self.raw[off + 1],
            self.raw[off + 2],
            self.raw[off + 3],
        ])
    }
}

/* ---------- External libSDL2 C ABI functions ---------- */

unsafe extern "C" {
    pub fn SDL_Init(flags: u32) -> c_int;
    pub fn SDL_InitSubSystem(flags: u32) -> c_int;
    pub fn SDL_Quit();
    pub fn SDL_GetError() -> *const c_char;
    pub fn SDL_SetHint(name: *const c_char, value: *const c_char) -> c_int;
    pub fn SDL_GetCurrentVideoDriver() -> *const c_char;
    pub fn SDL_free(mem: *mut c_void);

    pub fn SDL_CreateWindow(
        title: *const c_char,
        x: c_int,
        y: c_int,
        w: c_int,
        h: c_int,
        flags: u32,
    ) -> *mut SdlWindow;
    pub fn SDL_DestroyWindow(window: *mut SdlWindow);
    pub fn SDL_SetWindowTitle(window: *mut SdlWindow, title: *const c_char);
    pub fn SDL_SetWindowOpacity(window: *mut SdlWindow, opacity: c_float) -> c_int;
    pub fn SDL_SetWindowFullscreen(window: *mut SdlWindow, flags: u32) -> c_int;
    pub fn SDL_SetWindowSize(window: *mut SdlWindow, w: c_int, h: c_int);
    pub fn SDL_GetWindowSize(window: *mut SdlWindow, w: *mut c_int, h: *mut c_int);
    pub fn SDL_GetWindowFlags(window: *mut SdlWindow) -> u32;
    pub fn SDL_ShowWindow(window: *mut SdlWindow);
    pub fn SDL_RestoreWindow(window: *mut SdlWindow);
    pub fn SDL_RaiseWindow(window: *mut SdlWindow);
    pub fn SDL_GetMouseFocus() -> *mut SdlWindow;

    pub fn SDL_CreateRenderer(
        window: *mut SdlWindow,
        index: c_int,
        flags: u32,
    ) -> *mut SdlRenderer;
    pub fn SDL_DestroyRenderer(renderer: *mut SdlRenderer);
    pub fn SDL_GetRendererOutputSize(
        renderer: *mut SdlRenderer,
        w: *mut c_int,
        h: *mut c_int,
    ) -> c_int;
    pub fn SDL_SetRenderDrawBlendMode(renderer: *mut SdlRenderer, blend_mode: c_int) -> c_int;
    pub fn SDL_SetRenderDrawColor(
        renderer: *mut SdlRenderer,
        r: u8,
        g: u8,
        b: u8,
        a: u8,
    ) -> c_int;
    pub fn SDL_RenderClear(renderer: *mut SdlRenderer) -> c_int;
    pub fn SDL_RenderFillRect(renderer: *mut SdlRenderer, rect: *const SdlRect) -> c_int;
    pub fn SDL_RenderDrawLine(
        renderer: *mut SdlRenderer,
        x1: c_int,
        y1: c_int,
        x2: c_int,
        y2: c_int,
    ) -> c_int;
    pub fn SDL_RenderCopy(
        renderer: *mut SdlRenderer,
        texture: *mut SdlTexture,
        srcrect: *const SdlRect,
        dstrect: *const SdlRect,
    ) -> c_int;
    pub fn SDL_RenderPresent(renderer: *mut SdlRenderer);

    pub fn SDL_CreateTexture(
        renderer: *mut SdlRenderer,
        format: u32,
        access: c_int,
        w: c_int,
        h: c_int,
    ) -> *mut SdlTexture;
    pub fn SDL_DestroyTexture(texture: *mut SdlTexture);
    pub fn SDL_SetTextureBlendMode(texture: *mut SdlTexture, blend_mode: c_int) -> c_int;
    pub fn SDL_UpdateTexture(
        texture: *mut SdlTexture,
        rect: *const SdlRect,
        pixels: *const c_void,
        pitch: c_int,
    ) -> c_int;

    pub fn SDL_EventState(ev_type: u32, state: c_int) -> u8;
    pub fn SDL_RegisterEvents(numevents: c_int) -> u32;
    pub fn SDL_PushEvent(event: *mut SdlEvent) -> c_int;
    pub fn SDL_WaitEventTimeout(event: *mut SdlEvent, timeout: c_int) -> c_int;
    pub fn SDL_PollEvent(event: *mut SdlEvent) -> c_int;
    pub fn SDL_ShowCursor(toggle: c_int) -> c_int;
    pub fn SDL_StartTextInput();
    pub fn SDL_StopTextInput();

    pub fn SDL_NumJoysticks() -> c_int;
    pub fn SDL_IsGameController(joystick_index: c_int) -> c_int;
    pub fn SDL_GameControllerOpen(joystick_index: c_int) -> *mut SdlGameController;
    pub fn SDL_GameControllerClose(gamecontroller: *mut SdlGameController);
    pub fn SDL_GameControllerGetJoystick(
        gamecontroller: *mut SdlGameController,
    ) -> *mut SdlJoystick;
    pub fn SDL_GameControllerName(gamecontroller: *mut SdlGameController) -> *const c_char;
    pub fn SDL_JoystickInstanceID(joystick: *mut SdlJoystick) -> SdlJoystickId;
}

/// Safe helper returning the latest SDL2 error string.
#[must_use]
pub fn sdl_error_string() -> String {
    unsafe {
        let p = SDL_GetError();
        if p.is_null() {
            "unknown SDL error".to_string()
        } else {
            CStr::from_ptr(p).to_string_lossy().into_owned()
        }
    }
}
