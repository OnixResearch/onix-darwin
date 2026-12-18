// SPDX-License-Identifier: Apache-2.0

//! Comprehensive unit and integration tests for `onix-ios-window`.

use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use onix_darwin_core::image::encode_bgra_as_png;
use onix_darwin_core::proto::{MsgType, OnixHeader, Transport, fnv1a_64};
use onix_darwin_core::simhid::{InputMode, kvk_to_hid_usage};
use onix_darwin_core::{
    MOD_ALT, MOD_CTRL, MOD_META, MOD_SHIFT, ONIX_PROTO_VERSION, SFBR_HEADER_SIZE, SFBR_OFF_LATEST,
    SFBR_OFF_SEQ, SFBR_OFF_SLOT_DESCS, SFBR_OFF_VERSION, SFBR_OFF_WANT_NS, SFBR_SLOT_DESC_SIZE,
    SFBR_WANT_VERSION,
};
use serde_json::Value;

use crate::cli::{ParseOutcome, parse_args, print_usage, tokenize_hook_cmd};
use crate::gui_readers::compute_fit_rect;
use crate::headless::{run_headless_verify, run_headless_verify_sfbr};
use crate::jpeg::decode_jpeg_to_bgra;
use crate::sdl_keymap::{
    SDL_SCANCODE_A, SDL_SCANCODE_BACKSPACE, SDL_SCANCODE_ESCAPE, SDL_SCANCODE_F1, SDL_SCANCODE_F12,
    SDL_SCANCODE_LCTRL, SDL_SCANCODE_LEFT, SDL_SCANCODE_RCTRL, SDL_SCANCODE_RETURN,
    SDL_SCANCODE_SPACE, SDL_SCANCODE_TAB, control_key_text, gamepad_axis_changed,
    gamepad_trigger_is_down, normalize_gamepad_axis, sdl_button_to_onix_button,
    sdl_gamepad_button_name, sdl_mod_to_onix_mods, sdl_scancode_to_macos_kvk,
};
use crate::sdl2_ffi::{
    KMOD_ALT, KMOD_CTRL, KMOD_GUI, KMOD_SHIFT, SDL_BUTTON_LEFT, SDL_BUTTON_MIDDLE,
    SDL_BUTTON_RIGHT, SDL_CONTROLLER_BUTTON_A, SDL_CONTROLLER_BUTTON_DPAD_UP,
    SDL_CONTROLLER_BUTTON_RIGHTSHOULDER, SDL_KEYDOWN, SDL_WINDOWEVENT,
    SDL_WINDOWEVENT_SIZE_CHANGED, SdlEvent, SdlRect,
};
use crate::splash::{decode_splash_icon_bytes, isqrt_u64, splash_glyph_5x7};

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "onix-ios-window-test-{}-{tag}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        Self { path: dir }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Genuine `cjpeg -quality 90` 2x2 RGB JPEG (red, green, blue, white).
fn sample_valid_jpeg_2x2_rgb() -> &'static [u8] {
    &[
        0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, 0x4A, 0x46, 0x49, 0x46, 0x00, 0x01, 0x01, 0x00, 0x00,
        0x01, 0x00, 0x01, 0x00, 0x00, 0xFF, 0xDB, 0x00, 0x43, 0x00, 0x03, 0x02, 0x02, 0x03, 0x02,
        0x02, 0x03, 0x03, 0x03, 0x03, 0x04, 0x03, 0x03, 0x04, 0x05, 0x08, 0x05, 0x05, 0x04, 0x04,
        0x05, 0x0A, 0x07, 0x07, 0x06, 0x08, 0x0C, 0x0A, 0x0C, 0x0C, 0x0B, 0x0A, 0x0B, 0x0B, 0x0D,
        0x0E, 0x12, 0x10, 0x0D, 0x0E, 0x11, 0x0E, 0x0B, 0x0B, 0x10, 0x16, 0x10, 0x11, 0x13, 0x14,
        0x15, 0x15, 0x15, 0x0C, 0x0F, 0x17, 0x18, 0x16, 0x14, 0x18, 0x12, 0x14, 0x15, 0x14, 0xFF,
        0xDB, 0x00, 0x43, 0x01, 0x03, 0x04, 0x04, 0x05, 0x04, 0x05, 0x09, 0x05, 0x05, 0x09, 0x14,
        0x0D, 0x0B, 0x0D, 0x14, 0x14, 0x14, 0x14, 0x14, 0x14, 0x14, 0x14, 0x14, 0x14, 0x14, 0x14,
        0x14, 0x14, 0x14, 0x14, 0x14, 0x14, 0x14, 0x14, 0x14, 0x14, 0x14, 0x14, 0x14, 0x14, 0x14,
        0x14, 0x14, 0x14, 0x14, 0x14, 0x14, 0x14, 0x14, 0x14, 0x14, 0x14, 0x14, 0x14, 0x14, 0x14,
        0x14, 0x14, 0x14, 0x14, 0x14, 0x14, 0x14, 0x14, 0xFF, 0xC0, 0x00, 0x11, 0x08, 0x00, 0x02,
        0x00, 0x02, 0x03, 0x01, 0x22, 0x00, 0x02, 0x11, 0x01, 0x03, 0x11, 0x01, 0xFF, 0xC4, 0x00,
        0x1F, 0x00, 0x00, 0x01, 0x05, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0A, 0x0B,
        0xFF, 0xC4, 0x00, 0xB5, 0x10, 0x00, 0x02, 0x01, 0x03, 0x03, 0x02, 0x04, 0x03, 0x05, 0x05,
        0x04, 0x04, 0x00, 0x00, 0x01, 0x7D, 0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21,
        0x31, 0x41, 0x06, 0x13, 0x51, 0x61, 0x07, 0x22, 0x71, 0x14, 0x32, 0x81, 0x91, 0xA1, 0x08,
        0x23, 0x42, 0xB1, 0xC1, 0x15, 0x52, 0xD1, 0xF0, 0x24, 0x33, 0x62, 0x72, 0x82, 0x09, 0x0A,
        0x16, 0x17, 0x18, 0x19, 0x1A, 0x25, 0x26, 0x27, 0x28, 0x29, 0x2A, 0x34, 0x35, 0x36, 0x37,
        0x38, 0x39, 0x3A, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4A, 0x53, 0x54, 0x55, 0x56,
        0x57, 0x58, 0x59, 0x5A, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69, 0x6A, 0x73, 0x74, 0x75,
        0x76, 0x77, 0x78, 0x79, 0x7A, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89, 0x8A, 0x92, 0x93,
        0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9A, 0xA2, 0xA3, 0xA4, 0xA5, 0xA6, 0xA7, 0xA8, 0xA9,
        0xAA, 0xB2, 0xB3, 0xB4, 0xB5, 0xB6, 0xB7, 0xB8, 0xB9, 0xBA, 0xC2, 0xC3, 0xC4, 0xC5, 0xC6,
        0xC7, 0xC8, 0xC9, 0xCA, 0xD2, 0xD3, 0xD4, 0xD5, 0xD6, 0xD7, 0xD8, 0xD9, 0xDA, 0xE1, 0xE2,
        0xE3, 0xE4, 0xE5, 0xE6, 0xE7, 0xE8, 0xE9, 0xEA, 0xF1, 0xF2, 0xF3, 0xF4, 0xF5, 0xF6, 0xF7,
        0xF8, 0xF9, 0xFA, 0xFF, 0xC4, 0x00, 0x1F, 0x01, 0x00, 0x03, 0x01, 0x01, 0x01, 0x01, 0x01,
        0x01, 0x01, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x02, 0x03, 0x04, 0x05,
        0x06, 0x07, 0x08, 0x09, 0x0A, 0x0B, 0xFF, 0xC4, 0x00, 0xB5, 0x11, 0x00, 0x02, 0x01, 0x02,
        0x04, 0x04, 0x03, 0x04, 0x07, 0x05, 0x04, 0x04, 0x00, 0x01, 0x02, 0x77, 0x00, 0x01, 0x02,
        0x03, 0x11, 0x04, 0x05, 0x21, 0x31, 0x06, 0x12, 0x41, 0x51, 0x07, 0x61, 0x71, 0x13, 0x22,
        0x32, 0x81, 0x08, 0x14, 0x42, 0x91, 0xA1, 0xB1, 0xC1, 0x09, 0x23, 0x33, 0x52, 0xF0, 0x15,
        0x62, 0x72, 0xD1, 0x0A, 0x16, 0x24, 0x34, 0xE1, 0x25, 0xF1, 0x17, 0x18, 0x19, 0x1A, 0x26,
        0x27, 0x28, 0x29, 0x2A, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3A, 0x43, 0x44, 0x45, 0x46, 0x47,
        0x48, 0x49, 0x4A, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5A, 0x63, 0x64, 0x65, 0x66,
        0x67, 0x68, 0x69, 0x6A, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7A, 0x82, 0x83, 0x84,
        0x85, 0x86, 0x87, 0x88, 0x89, 0x8A, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9A,
        0xA2, 0xA3, 0xA4, 0xA5, 0xA6, 0xA7, 0xA8, 0xA9, 0xAA, 0xB2, 0xB3, 0xB4, 0xB5, 0xB6, 0xB7,
        0xB8, 0xB9, 0xBA, 0xC2, 0xC3, 0xC4, 0xC5, 0xC6, 0xC7, 0xC8, 0xC9, 0xCA, 0xD2, 0xD3, 0xD4,
        0xD5, 0xD6, 0xD7, 0xD8, 0xD9, 0xDA, 0xE2, 0xE3, 0xE4, 0xE5, 0xE6, 0xE7, 0xE8, 0xE9, 0xEA,
        0xF2, 0xF3, 0xF4, 0xF5, 0xF6, 0xF7, 0xF8, 0xF9, 0xFA, 0xFF, 0xDA, 0x00, 0x0C, 0x03, 0x01,
        0x00, 0x02, 0x11, 0x03, 0x11, 0x00, 0x3F, 0x00, 0xFB, 0xAF, 0xF6, 0x6F, 0xF0, 0x1F, 0x86,
        0xB5, 0x2F, 0xD9, 0xE3, 0xE1, 0x75, 0xDD, 0xDF, 0x87, 0x74, 0x9B, 0xAB, 0xBB, 0x8F, 0x0B,
        0x69, 0x72, 0xCD, 0x3C, 0xF6, 0x31, 0x3C, 0x92, 0x3B, 0x5A, 0x44, 0x59, 0x99, 0x8A, 0xE4,
        0x92, 0x49, 0x24, 0x9E, 0xB9, 0xA2, 0x8A, 0x2B, 0xF1, 0xDC, 0x7F, 0xFB, 0xDD, 0x6F, 0xF1,
        0x4B, 0xF3, 0x67, 0xE0, 0x59, 0x9F, 0xFB, 0xF5, 0x7F, 0xF1, 0xCB, 0xF3, 0x67, 0xFF, 0xD9,
    ]
}

/// Genuine `cjpeg -quality 90 -grayscale` 2x2 Luma JPEG.
fn sample_valid_jpeg_2x2_gray() -> &'static [u8] {
    &[
        0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, 0x4A, 0x46, 0x49, 0x46, 0x00, 0x01, 0x01, 0x00, 0x00,
        0x01, 0x00, 0x01, 0x00, 0x00, 0xFF, 0xDB, 0x00, 0x43, 0x00, 0x03, 0x02, 0x02, 0x03, 0x02,
        0x02, 0x03, 0x03, 0x03, 0x03, 0x04, 0x03, 0x03, 0x04, 0x05, 0x08, 0x05, 0x05, 0x04, 0x04,
        0x05, 0x0A, 0x07, 0x07, 0x06, 0x08, 0x0C, 0x0A, 0x0C, 0x0C, 0x0B, 0x0A, 0x0B, 0x0B, 0x0D,
        0x0E, 0x12, 0x10, 0x0D, 0x0E, 0x11, 0x0E, 0x0B, 0x0B, 0x10, 0x16, 0x10, 0x11, 0x13, 0x14,
        0x15, 0x15, 0x15, 0x0C, 0x0F, 0x17, 0x18, 0x16, 0x14, 0x18, 0x12, 0x14, 0x15, 0x14, 0xFF,
        0xC0, 0x00, 0x0B, 0x08, 0x00, 0x02, 0x00, 0x02, 0x01, 0x01, 0x11, 0x00, 0xFF, 0xC4, 0x00,
        0x1F, 0x00, 0x00, 0x01, 0x05, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0A, 0x0B,
        0xFF, 0xC4, 0x00, 0xB5, 0x10, 0x00, 0x02, 0x01, 0x03, 0x03, 0x02, 0x04, 0x03, 0x05, 0x05,
        0x04, 0x04, 0x00, 0x00, 0x01, 0x7D, 0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21,
        0x31, 0x41, 0x06, 0x13, 0x51, 0x61, 0x07, 0x22, 0x71, 0x14, 0x32, 0x81, 0x91, 0xA1, 0x08,
        0x23, 0x42, 0xB1, 0xC1, 0x15, 0x52, 0xD1, 0xF0, 0x24, 0x33, 0x62, 0x72, 0x82, 0x09, 0x0A,
        0x16, 0x17, 0x18, 0x19, 0x1A, 0x25, 0x26, 0x27, 0x28, 0x29, 0x2A, 0x34, 0x35, 0x36, 0x37,
        0x38, 0x39, 0x3A, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4A, 0x53, 0x54, 0x55, 0x56,
        0x57, 0x58, 0x59, 0x5A, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69, 0x6A, 0x73, 0x74, 0x75,
        0x76, 0x77, 0x78, 0x79, 0x7A, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89, 0x8A, 0x92, 0x93,
        0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9A, 0xA2, 0xA3, 0xA4, 0xA5, 0xA6, 0xA7, 0xA8, 0xA9,
        0xAA, 0xB2, 0xB3, 0xB4, 0xB5, 0xB6, 0xB7, 0xB8, 0xB9, 0xBA, 0xC2, 0xC3, 0xC4, 0xC5, 0xC6,
        0xC7, 0xC8, 0xC9, 0xCA, 0xD2, 0xD3, 0xD4, 0xD5, 0xD6, 0xD7, 0xD8, 0xD9, 0xDA, 0xE1, 0xE2,
        0xE3, 0xE4, 0xE5, 0xE6, 0xE7, 0xE8, 0xE9, 0xEA, 0xF1, 0xF2, 0xF3, 0xF4, 0xF5, 0xF6, 0xF7,
        0xF8, 0xF9, 0xFA, 0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3F, 0x00, 0xFB, 0xD7,
        0xC3, 0xBF, 0x0A, 0xFC, 0x15, 0x6D, 0xE1, 0xFD, 0x32, 0x28, 0xBC, 0x21, 0xA0, 0xC5, 0x14,
        0x76, 0xB1, 0x22, 0x22, 0x69, 0x90, 0x05, 0x50, 0x10, 0x00, 0x00, 0x0B, 0xC0, 0xAF, 0xFF,
        0xD9,
    ]
}

fn svec(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_string()).collect()
}

/* ---------- CLI tests ---------- */

#[test]
fn cli_defaults_and_flags() {
    let args = svec(&[
        "onix-ios-window",
        "--title",
        "Safari",
        "--app-id",
        "com.apple.mobilesafari",
        "--width",
        "800",
        "--height",
        "600",
        "--borderless",
        "--always-on-top",
        "--fullscreen",
        "--opacity",
        "0.92",
        "--crop",
        " 20 , 40 , 120 , 80 ",
        "--trim-chrome",
        "--trim-top-pct",
        "5.5",
        "--trim-bottom-pct",
        "3.0",
        "--rotate",
        "90",
        "--landscape",
        "--input-mode",
        "pointer",
        "--hwkb",
        "--hide-host-cursor",
        "--gamepad",
        "--splash-icon",
        "/tmp/icon.ppm",
        "--splash-text",
        "Loading...",
        "--auto-orientation",
        "--fps",
        "999",
        "--headless-verify",
        "5",
        "--summary-file",
        "-",
        "--verbose",
    ]);
    let ParseOutcome::Ok(opts) = parse_args(&args) else {
        panic!("expected valid CLI parse");
    };
    assert_eq!(opts.title.as_deref(), Some("Safari"));
    assert_eq!(opts.app_id.as_deref(), Some("com.apple.mobilesafari"));
    assert_eq!((opts.init_width, opts.init_height), (800, 600));
    assert!(opts.borderless && opts.always_on_top && opts.fullscreen);
    assert!((opts.opacity - 0.92).abs() < 1e-9);
    assert_eq!(opts.crop.map(|c| (c.x, c.y, c.w, c.h)), Some((20, 40, 120, 80)));
    assert!(opts.trim_chrome);
    assert_eq!(opts.rotate_deg, Some(90));
    assert_eq!(opts.input_mode, InputMode::Pointer);
    assert_eq!(opts.fps, 240);
    assert!(opts.splash_is_configured());
    assert!(!opts.ctrl_as_cmd); // non-SFBR default
}

#[test]
fn cli_sfbr_defaults_and_rejections() {
    let ParseOutcome::Ok(sfbr_opts) = parse_args(&svec(&[
        "onix-ios-window",
        "--sfbr-ring",
        "/dev/shm/simfb.ring",
    ])) else {
        panic!("expected ok");
    };
    assert!(sfbr_opts.ctrl_as_cmd);
    assert!(sfbr_opts.resolve_gamepad());

    // Mutual exclusivity
    assert!(matches!(
        parse_args(&svec(&[
            "onix-ios-window",
            "--sfbr-ring",
            "/tmp/a",
            "--socket",
            "/tmp/b",
        ])),
        ParseOutcome::Err(2)
    ));

    // Invalid opacity values
    for bad in ["0", "0.0", "-0.1", "1.5", "1.01", "notanumber", "NaN"] {
        assert!(
            matches!(
                parse_args(&svec(&["onix-ios-window", "--opacity", bad])),
                ParseOutcome::Err(2)
            ),
            "opacity '{bad}' must be rejected"
        );
    }

    // Invalid input mode, rotate, crop, unknown option
    assert!(matches!(
        parse_args(&svec(&["onix-ios-window", "--input-mode", "bogus"])),
        ParseOutcome::Err(2)
    ));
    assert!(matches!(
        parse_args(&svec(&["onix-ios-window", "--rotate", "45"])),
        ParseOutcome::Err(2)
    ));
    assert!(matches!(
        parse_args(&svec(&["onix-ios-window", "--crop", "0,0,0,10"])),
        ParseOutcome::Err(2)
    ));
    assert!(matches!(
        parse_args(&svec(&["onix-ios-window", "--bogus-flag"])),
        ParseOutcome::Err(2)
    ));

    // Help
    assert!(matches!(
        parse_args(&svec(&["onix-ios-window", "--help"])),
        ParseOutcome::Help
    ));
    let mut help = Vec::new();
    print_usage(&mut help);
    let help_str = String::from_utf8(help).expect("utf8 help");
    for flag in [
        "--sfbr-ring",
        "--hid-sock",
        "--headless-verify",
        "--splash-icon",
        "--opacity",
        "--input-mode",
    ] {
        assert!(help_str.contains(flag), "help missing {flag}");
    }
}

#[test]
fn hook_command_tokenizer_handles_quotes_and_escapes() {
    let toks = tokenize_hook_cmd(r#"/usr/bin/python3 "/tmp/my script.py" 'arg with spaces' --opt=a\ b"#);
    assert_eq!(
        toks,
        vec![
            "/usr/bin/python3",
            "/tmp/my script.py",
            "arg with spaces",
            "--opt=a b",
        ]
    );
}

/* ---------- JPEG decoder tests ---------- */

#[test]
fn jpeg_decode_valid_and_corrupt() {
    let mut bgra = Vec::new();
    let (w, h) =
        decode_jpeg_to_bgra(sample_valid_jpeg_2x2_rgb(), &mut bgra).expect("valid 2x2 RGB JPEG");
    assert_eq!((w, h), (2, 2));
    assert_eq!(bgra.len(), 16);
    assert!(bgra.as_chunks::<4>().0.iter().all(|px| px[3] == 255));

    // Grayscale JPEG also decodes cleanly to BGRA with B==G==R and A==255
    let (gw, gh) = decode_jpeg_to_bgra(sample_valid_jpeg_2x2_gray(), &mut bgra)
        .expect("valid 2x2 Grayscale JPEG");
    assert_eq!((gw, gh), (2, 2));
    assert_eq!(bgra.len(), 16);
    assert!(
        bgra.as_chunks::<4>().0.iter()
            .all(|px| px[0] == px[1] && px[1] == px[2] && px[3] == 255)
    );

    // Corrupt payloads MUST include "libjpeg" in the error string.
    for bad in [
        &b""[..],
        &b"not-a-valid-jpeg-stream"[..],
        &[0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x02][..],
        &[0xFF, 0xD8, 0x00, 0x00, 0xFF, 0xD9][..],
    ] {
        let err = decode_jpeg_to_bgra(bad, &mut bgra).expect_err("corrupt JPEG must fail");
        assert!(
            err.contains("libjpeg"),
            "error '{err}' must contain 'libjpeg'"
        );
    }
}

/* ---------- Splash icon decoder tests ---------- */

#[test]
fn splash_icon_decoders_all_formats() {
    // 1. ONIXRGBA
    let mut raw = b"ONIXRGBA".to_vec();
    raw.extend_from_slice(&2u32.to_le_bytes());
    raw.extend_from_slice(&1u32.to_le_bytes());
    raw.extend_from_slice(&[10, 20, 30, 200, 40, 50, 60, 255]);
    let ic1 = decode_splash_icon_bytes(&raw, false).expect("ONIXRGBA");
    assert_eq!((ic1.width, ic1.height), (2, 1));
    assert_eq!(&ic1.bgra[0..4], &[30, 20, 10, 200]);

    // 2. PPM P6 with comment
    let mut ppm = b"P6\n# test\n2 1\n255\n".to_vec();
    ppm.extend_from_slice(&[0xAA, 0xBB, 0xCC, 0x11, 0x22, 0x33]);
    let ic2 = decode_splash_icon_bytes(&ppm, false).expect("PPM P6");
    assert_eq!((ic2.width, ic2.height), (2, 1));
    assert_eq!(&ic2.bgra[0..4], &[0xCC, 0xBB, 0xAA, 0xFF]);

    // 3. PAM P7 (DEPTH 4)
    let mut pam = b"P7\nWIDTH 1\nHEIGHT 1\nDEPTH 4\nMAXVAL 255\nENDHDR\n".to_vec();
    pam.extend_from_slice(&[12, 34, 56, 78]);
    let ic3 = decode_splash_icon_bytes(&pam, false).expect("PAM P7");
    assert_eq!(&ic3.bgra[0..4], &[56, 34, 12, 78]);

    // 4. PNG roundtrip via onix-darwin-core encoder
    let orig_bgra = vec![
        0x10, 0x20, 0x30, 0xFF, 0x40, 0x50, 0x60, 0x80, 0x70, 0x80, 0x90, 0xFF, 0xA0, 0xB0, 0xC0,
        0x40,
    ];
    let png = encode_bgra_as_png(&orig_bgra, 2, 2).expect("encode PNG");
    let ic4 = decode_splash_icon_bytes(&png, false).expect("decode PNG");
    assert_eq!((ic4.width, ic4.height), (2, 2));
    assert_eq!(ic4.bgra, orig_bgra);

    // 5. BMP (24-bit bottom-up 2x1)
    let mut bmp = vec![0u8; 54 + 8]; // row stride = ceil(6/4)*4 = 8
    bmp[0..2].copy_from_slice(b"BM");
    bmp[10..14].copy_from_slice(&54u32.to_le_bytes());
    bmp[14..18].copy_from_slice(&40u32.to_le_bytes());
    bmp[18..22].copy_from_slice(&2i32.to_le_bytes());
    bmp[22..26].copy_from_slice(&1i32.to_le_bytes());
    bmp[26..28].copy_from_slice(&1u16.to_le_bytes());
    bmp[28..30].copy_from_slice(&24u16.to_le_bytes());
    bmp[54..60].copy_from_slice(&[1, 2, 3, 4, 5, 6]);
    let ic5 = decode_splash_icon_bytes(&bmp, false).expect("decode BMP");
    assert_eq!((ic5.width, ic5.height), (2, 1));
    assert_eq!(&ic5.bgra[0..8], &[1, 2, 3, 255, 4, 5, 6, 255]);

    // 6. JPEG
    let ic6 = decode_splash_icon_bytes(sample_valid_jpeg_2x2_rgb(), false).expect("decode JPEG splash");
    assert_eq!((ic6.width, ic6.height), (2, 2));

    // Rounded mask & splash helpers
    let mut big = decode_splash_icon_bytes(
        &encode_bgra_as_png(&vec![0xFFu8; 32 * 32 * 4], 32, 32).expect("png"),
        false,
    )
    .expect("32x32 icon");
    big.apply_rounded_mask();
    assert_eq!(big.bgra[3], 0); // top-left corner masked transparent
    assert_eq!(big.bgra[(16 * 32 + 16) * 4 + 3], 255); // center opaque
    assert_eq!(isqrt_u64(144), 12);
    assert_eq!(splash_glyph_5x7(b'a'), splash_glyph_5x7(b'A'));
}

/* ---------- SDL2 ABI & Keymap tests ---------- */

#[test]
fn sdl2_abi_layout_and_event_accessors() {
    assert_eq!(std::mem::size_of::<SdlEvent>(), 56);
    assert_eq!(std::mem::align_of::<SdlEvent>(), 8);
    assert_eq!(std::mem::size_of::<SdlRect>(), 16);

    let mut ev = SdlEvent::with_type(SDL_WINDOWEVENT);
    ev.raw[12] = SDL_WINDOWEVENT_SIZE_CHANGED;
    ev.raw[16..20].copy_from_slice(&1280i32.to_ne_bytes());
    ev.raw[20..24].copy_from_slice(&800i32.to_ne_bytes());
    assert_eq!(ev.event_type(), SDL_WINDOWEVENT);
    let wev = ev.window_event();
    assert_eq!(wev.event, SDL_WINDOWEVENT_SIZE_CHANGED);
    assert_eq!((wev.data1, wev.data2), (1280, 800));

    let mut kev = SdlEvent::with_type(SDL_KEYDOWN);
    kev.raw[13] = 1;
    kev.raw[16..20].copy_from_slice(&SDL_SCANCODE_A.to_ne_bytes());
    kev.raw[24..26].copy_from_slice(&(KMOD_CTRL | KMOD_SHIFT).to_ne_bytes());
    let kd = kev.key_event();
    assert!(kd.repeat);
    assert_eq!(kd.scancode, SDL_SCANCODE_A);
    assert_eq!(kd.keymod, KMOD_CTRL | KMOD_SHIFT);

    let fit = compute_fit_rect(1000, 500, 100, 100);
    assert_eq!(
        fit,
        SdlRect {
            x: 250,
            y: 0,
            w: 500,
            h: 500
        }
    );
}

#[test]
fn sdl_keymap_and_gamepad_helpers() {
    assert_eq!(sdl_scancode_to_macos_kvk(SDL_SCANCODE_A), Some(0));
    assert_eq!(sdl_scancode_to_macos_kvk(SDL_SCANCODE_RETURN), Some(36));
    assert_eq!(sdl_scancode_to_macos_kvk(SDL_SCANCODE_SPACE), Some(49));
    assert_eq!(sdl_scancode_to_macos_kvk(SDL_SCANCODE_ESCAPE), Some(53));
    assert_eq!(sdl_scancode_to_macos_kvk(SDL_SCANCODE_F1), Some(122));
    assert_eq!(sdl_scancode_to_macos_kvk(SDL_SCANCODE_F12), Some(111));
    assert_eq!(sdl_scancode_to_macos_kvk(SDL_SCANCODE_LEFT), Some(123));

    // Ctrl -> Cmd HID mapping roundtrip
    let lctrl_kvk = sdl_scancode_to_macos_kvk(SDL_SCANCODE_LCTRL).expect("lctrl");
    let rctrl_kvk = sdl_scancode_to_macos_kvk(SDL_SCANCODE_RCTRL).expect("rctrl");
    assert_eq!(kvk_to_hid_usage(lctrl_kvk, true), Some(227));
    assert_eq!(kvk_to_hid_usage(lctrl_kvk, false), Some(224));
    assert_eq!(kvk_to_hid_usage(rctrl_kvk, true), Some(231));
    assert_eq!(kvk_to_hid_usage(rctrl_kvk, false), Some(228));

    assert_eq!(
        sdl_mod_to_onix_mods(KMOD_CTRL | KMOD_SHIFT, true),
        MOD_META | MOD_SHIFT
    );
    assert_eq!(
        sdl_mod_to_onix_mods(KMOD_CTRL | KMOD_ALT | KMOD_GUI, false),
        MOD_CTRL | MOD_ALT | MOD_META
    );

    assert_eq!(sdl_button_to_onix_button(SDL_BUTTON_LEFT), Some(1));
    assert_eq!(sdl_button_to_onix_button(SDL_BUTTON_MIDDLE), Some(2));
    assert_eq!(sdl_button_to_onix_button(SDL_BUTTON_RIGHT), Some(3));
    assert_eq!(control_key_text(SDL_SCANCODE_RETURN), "\r");
    assert_eq!(control_key_text(SDL_SCANCODE_TAB), "\t");
    assert_eq!(control_key_text(SDL_SCANCODE_BACKSPACE), "\x08");
    assert_eq!(control_key_text(SDL_SCANCODE_ESCAPE), "\x1b");

    assert_eq!(sdl_gamepad_button_name(SDL_CONTROLLER_BUTTON_A), Some("a"));
    assert_eq!(
        sdl_gamepad_button_name(SDL_CONTROLLER_BUTTON_DPAD_UP),
        Some("up")
    );
    assert_eq!(
        sdl_gamepad_button_name(SDL_CONTROLLER_BUTTON_RIGHTSHOULDER),
        Some("r1")
    );
    assert_eq!(normalize_gamepad_axis(1000), 0.0);
    assert!((normalize_gamepad_axis(32767) - 1.0).abs() < 1e-6);
    assert!((normalize_gamepad_axis(-32768) + 1.0).abs() < 1e-6);
    assert!(!gamepad_trigger_is_down(1000));
    assert!(gamepad_trigger_is_down(20000));
    assert!(gamepad_axis_changed(0.0, 0.5));
    assert!(!gamepad_axis_changed(0.5, 0.50001));
}

/* ---------- End-to-end wire + SCM_RIGHTS + JPEG + SFBR headless tests ---------- */

fn pack_msg(msg_type: MsgType, w: u32, h: u32, payload: &[u8]) -> Vec<u8> {
    let hdr = OnixHeader {
        version: ONIX_PROTO_VERSION,
        msg_type,
        width: w,
        height: h,
        payload_len: payload.len() as u32,
    };
    let mut out = hdr.encode().to_vec();
    out.extend_from_slice(payload);
    out
}

fn send_with_fd(sock_fd: i32, data: &[u8], fd_to_send: i32) {
    let mut iov = libc::iovec {
        iov_base: data.as_ptr() as *mut libc::c_void,
        iov_len: data.len(),
    };
    #[repr(C)]
    union CtrlBuf {
        buf: [u8; 64],
        _align: libc::cmsghdr,
    }
    let mut ctrl = CtrlBuf { buf: [0u8; 64] };
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = unsafe { ctrl.buf.as_mut_ptr().cast::<libc::c_void>() };
    msg.msg_controllen = unsafe { libc::CMSG_SPACE(std::mem::size_of::<i32>() as u32) as _ };

    unsafe {
        let cmsg = libc::CMSG_FIRSTHDR(&msg);
        (*cmsg).cmsg_level = libc::SOL_SOCKET;
        (*cmsg).cmsg_type = libc::SCM_RIGHTS;
        (*cmsg).cmsg_len = libc::CMSG_LEN(std::mem::size_of::<i32>() as u32) as _;
        std::ptr::copy_nonoverlapping(
            (&fd_to_send as *const i32).cast::<u8>(),
            libc::CMSG_DATA(cmsg),
            std::mem::size_of::<i32>(),
        );
        let rc = libc::sendmsg(sock_fd, &msg, 0);
        assert_eq!(rc as usize, data.len(), "sendmsg failed");
    }
}

#[test]
fn headless_unix_socket_bgra_jpeg_meta_and_dmabuf_scm_rights() {
    let td = TempDir::new("wire-e2e");
    let sock_path = td.path.join("bridge.sock");
    let summary_path = td.path.join("summary.json");
    let shot_path = td.path.join("shot.png");

    let listener = UnixListener::bind(&sock_path).expect("bind unix socket");
    let events_rx = Arc::new(Mutex::new(Vec::<Value>::new()));
    let events_srv = Arc::clone(&events_rx);

    let srv = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        // 1. META_JSON
        let meta = pack_msg(
            MsgType::MetaJson,
            0,
            0,
            br#"{"event":"ready","title":"Test App"}"#,
        );
        stream.write_all(&meta).expect("write meta");

        // 2. FRAME_DMABUF_FD with real SCM_RIGHTS memfd
        let memfd_raw = unsafe { libc::memfd_create(c"test_dmabuf".as_ptr(), 0) };
        assert!(memfd_raw >= 0);
        let memfd = unsafe { OwnedFd::from_raw_fd(memfd_raw) };
        let dmabuf_pixels = [0x42u8; 4 * 4 * 4];
        let written = unsafe {
            libc::write(
                memfd.as_raw_fd(),
                dmabuf_pixels.as_ptr().cast::<libc::c_void>(),
                dmabuf_pixels.len(),
            )
        };
        assert_eq!(written as usize, dmabuf_pixels.len());
        let dmabuf_pkt = pack_msg(
            MsgType::FrameDmabufFd,
            4,
            4,
            br#"{"stride":16,"offset":0,"format":"XR24"}"#,
        );
        send_with_fd(stream.as_raw_fd(), &dmabuf_pkt, memfd.as_raw_fd());

        // 3. FRAME_JPEG
        let jpg_pkt = pack_msg(MsgType::FrameJpeg, 2, 2, sample_valid_jpeg_2x2_rgb());
        stream.write_all(&jpg_pkt).expect("write jpeg");

        // 4. FRAME_BGRA
        let bgra_pixels = vec![0x10, 0x20, 0x30, 0xFF, 0x40, 0x50, 0x60, 0xFF];
        let bgra_pkt = pack_msg(MsgType::FrameBgra, 2, 1, &bgra_pixels);
        stream.write_all(&bgra_pkt).expect("write bgra");

        // Read client NDJSON events until quit
        let reader = BufReader::new(stream);
        for line in reader.lines().map_while(Result::ok) {
            if let Ok(v) = serde_json::from_str::<Value>(&line) {
                let is_quit = v.get("type").and_then(Value::as_str) == Some("quit");
                events_srv.lock().unwrap().push(v);
                if is_quit {
                    break;
                }
            }
        }
    });

    let ParseOutcome::Ok(opts) = parse_args(&svec(&[
        "onix-ios-window",
        "--socket",
        sock_path.to_str().unwrap(),
        "--save-screenshot",
        shot_path.to_str().unwrap(),
        "--headless-verify",
        "3",
        "--summary-file",
        summary_path.to_str().unwrap(),
    ])) else {
        panic!("parse args failed");
    };

    let transport = Transport::open(Some(&sock_path)).expect("connect");
    let stop = AtomicBool::new(false);
    let rc = run_headless_verify(&opts, &transport, &stop);
    drop(transport);
    srv.join().expect("server thread");

    assert_eq!(rc, 0);
    let summary: Value =
        serde_json::from_str(&fs::read_to_string(&summary_path).expect("read summary"))
            .expect("json");
    assert_eq!(summary["ok"], true);
    assert_eq!(summary["frames_decoded"], 3);
    assert_eq!(summary["dmabuf_frames"], 1);
    assert_eq!(summary["jpeg_frames"], 1);
    assert_eq!(summary["bgra_frames"], 1);
    assert_eq!(summary["meta_frames"], 1);
    assert_eq!(summary["last_title"], "Test App");
    assert_eq!(summary["screenshot_saved"], true);
    assert!(fs::read(&shot_path).expect("png").starts_with(b"\x89PNG\r\n\x1a\n"));

    let evs = events_rx.lock().unwrap().clone();
    assert_eq!(evs.len(), 2);
    assert_eq!(evs[0]["type"], "mouse_move");
    assert_eq!(evs[1]["type"], "quit");
}

#[test]
fn headless_unix_socket_corrupt_jpeg_reports_libjpeg_error() {
    let td = TempDir::new("corrupt-jpg");
    let sock_path = td.path.join("bad.sock");
    let summary_path = td.path.join("summary.json");
    let listener = UnixListener::bind(&sock_path).expect("bind");

    let srv = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        let pkt = pack_msg(MsgType::FrameJpeg, 16, 16, b"not-a-valid-jpeg-stream");
        let _ = stream.write_all(&pkt);
    });

    let ParseOutcome::Ok(opts) = parse_args(&svec(&[
        "onix-ios-window",
        "--socket",
        sock_path.to_str().unwrap(),
        "--headless-verify",
        "1",
        "--summary-file",
        summary_path.to_str().unwrap(),
    ])) else {
        panic!("parse");
    };
    let transport = Transport::open(Some(&sock_path)).expect("connect");
    let rc = run_headless_verify(&opts, &transport, &AtomicBool::new(false));
    drop(transport);
    srv.join().expect("join");

    assert_eq!(rc, 1);
    let summary: Value =
        serde_json::from_str(&fs::read_to_string(&summary_path).expect("read")).expect("json");
    assert_eq!(summary["ok"], false);
    assert!(
        summary["error"]
            .as_str()
            .unwrap_or("")
            .contains("libjpeg")
    );
}

#[test]
fn headless_direct_sfbr_crop_rotate_and_simhid_probes() {
    let td = TempDir::new("sfbr-e2e");
    let ring_path = td.path.join("simfb.ring");
    let hid_sock = td.path.join("simhid.sock");
    let summary_path = td.path.join("summary.json");
    let shot_path = td.path.join("sfbr-shot.png");
    let icon_path = td.path.join("icon.ppm");

    // Write synthetic PPM P6 splash icon
    let mut ppm = b"P6\n4 4\n255\n".to_vec();
    ppm.extend_from_slice(&[0x20u8; 4 * 4 * 3]);
    fs::write(&icon_path, ppm).expect("write ppm");

    // Create real v3 SFBR ring (16x16 with padded stride)
    let w = 16u32;
    let h = 16u32;
    let stride = 128u32; // padded > 16*4
    let slot_bytes = stride * h;
    let slots = 3u32;
    let total = SFBR_HEADER_SIZE + (slots as usize) * (slot_bytes as usize);
    let mut ring_buf = vec![0u8; total];
    ring_buf[0..4].copy_from_slice(b"SFBR");
    ring_buf[SFBR_OFF_VERSION..SFBR_OFF_VERSION + 4]
        .copy_from_slice(&SFBR_WANT_VERSION.to_le_bytes());
    ring_buf[8..12].copy_from_slice(&slots.to_le_bytes());
    ring_buf[12..16].copy_from_slice(&slot_bytes.to_le_bytes());

    let mut frame_tight = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let off = ((y * w + x) * 4) as usize;
            frame_tight[off] = (x * 7) as u8;
            frame_tight[off + 1] = (y * 11) as u8;
            frame_tight[off + 2] = ((x ^ y) * 5) as u8;
            frame_tight[off + 3] = 255;
        }
    }
    for y in 0..h {
        let s_off = (y * w * 4) as usize;
        let d_off = SFBR_HEADER_SIZE + (y * stride) as usize;
        ring_buf[d_off..d_off + (w * 4) as usize]
            .copy_from_slice(&frame_tight[s_off..s_off + (w * 4) as usize]);
    }
    let desc = SFBR_OFF_SLOT_DESCS;
    ring_buf[desc..desc + 8].copy_from_slice(&1u64.to_le_bytes());
    ring_buf[desc + 16..desc + 20].copy_from_slice(&w.to_le_bytes());
    ring_buf[desc + 20..desc + 24].copy_from_slice(&h.to_le_bytes());
    ring_buf[desc + 24..desc + 28].copy_from_slice(&stride.to_le_bytes());
    ring_buf[SFBR_OFF_LATEST..SFBR_OFF_LATEST + 4].copy_from_slice(&0u32.to_le_bytes());
    ring_buf[SFBR_OFF_SEQ..SFBR_OFF_SEQ + 8].copy_from_slice(&1u64.to_le_bytes());
    let mut rf = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(&ring_path)
        .expect("create ring");
    rf.write_all(&ring_buf).expect("write ring");
    drop(rf);

    // Mock simhid server
    let listener = UnixListener::bind(&hid_sock).expect("bind simhid");
    let hid_lines = Arc::new(Mutex::new(Vec::<String>::new()));
    let hid_srv_lines = Arc::clone(&hid_lines);
    let hid_thread = thread::spawn(move || {
        if let Ok((stream, _)) = listener.accept() {
            for line in BufReader::new(stream).lines().map_while(Result::ok) {
                if !line.trim().is_empty() {
                    hid_srv_lines.lock().unwrap().push(line.trim().to_string());
                }
            }
        }
    });

    let ParseOutcome::Ok(opts) = parse_args(&svec(&[
        "onix-ios-window",
        "--sfbr-ring",
        ring_path.to_str().unwrap(),
        "--hid-sock",
        hid_sock.to_str().unwrap(),
        "--crop",
        "2,4,8,4",
        "--rotate",
        "90",
        "--input-mode",
        "pointer",
        "--hwkb",
        "--splash-icon",
        icon_path.to_str().unwrap(),
        "--save-screenshot",
        shot_path.to_str().unwrap(),
        "--headless-verify",
        "1",
        "--summary-file",
        summary_path.to_str().unwrap(),
    ])) else {
        panic!("parse sfbr args");
    };

    let rc = run_headless_verify_sfbr(&opts);
    hid_thread.join().expect("hid thread");

    assert_eq!(rc, 0);
    let summary: Value =
        serde_json::from_str(&fs::read_to_string(&summary_path).expect("summary")).expect("json");
    assert_eq!(summary["ok"], true);
    assert_eq!(summary["mode"], "direct-sfbr");
    assert_eq!(summary["last_width"], 4);
    assert_eq!(summary["last_height"], 8);
    assert_eq!(summary["rotate"], 90);
    assert_eq!(summary["input_mode"], "pointer");
    assert_eq!(summary["hwkb"], true);
    assert_eq!(summary["hide_host_cursor"], true);
    assert_eq!(summary["gamepad_enabled"], true);
    assert_eq!(summary["splash_configured"], true);
    assert_eq!(summary["splash_icon_loaded"], true);
    assert_eq!(summary["screenshot_saved"], true);
    assert_eq!(summary["ctrl_as_cmd"], true);
    assert_eq!(summary["ctrl_left_hid"], 227);
    assert_eq!(summary["ctrl_right_hid"], 231);

    // Check want_ns was stamped into SFBR header
    let updated_ring = fs::read(&ring_path).expect("read updated ring");
    let want_ns = u64::from_le_bytes(
        updated_ring[SFBR_OFF_WANT_NS..SFBR_OFF_WANT_NS + 8]
            .try_into()
            .unwrap(),
    );
    assert!(want_ns > 0, "expected SFBR want_ns > 0");

    // Verify exact simhid lines
    let got_hid = hid_lines.lock().unwrap().clone();
    assert!(got_hid.contains(&"hwkb connect".to_string()), "{got_hid:?}");
    assert!(got_hid.contains(&"trackpad on".to_string()), "{got_hid:?}");
    assert!(
        got_hid.contains(&"pointer at 0.37500 0.37500".to_string()),
        "{got_hid:?}"
    );

    // Verify screenshot PNG decodes back to the same cropped+rotated pixels & checksum
    let shot_bytes = fs::read(&shot_path).expect("read png");
    let shot_icon = decode_splash_icon_bytes(&shot_bytes, false).expect("decode saved png");
    assert_eq!((shot_icon.width, shot_icon.height), (4, 8));
    assert_eq!(
        summary["pixel_checksum"],
        format!("0x{:016x}", fnv1a_64(&shot_icon.bgra))
    );
    const { assert!(SFBR_SLOT_DESC_SIZE == 32) };
}

#[test]
fn push_sdl_event_bails_when_sdl_alive_is_false() {
    use crate::gui_readers::push_sdl_event;
    let alive = Mutex::new(false);
    // Must return without touching SDL2 (which is not initialized in unit tests).
    push_sdl_event(&alive, 0x8000);
}

#[test]
fn focus_lost_keeps_window_visible_and_direct_sfbr_filters_key_repeat() {
    use crate::gui_input::{GuiEventCtx, handle_sdl_event};
    use crate::gui_readers::{FrameBufferState, GamepadManager, GuiSharedState};
    use crate::sdl2_ffi::{
        SDL_KEYDOWN, SDL_NUM_SCANCODES, SDL_WINDOWEVENT, SDL_WINDOWEVENT_FOCUS_LOST,
        SDL_WINDOWEVENT_MINIMIZED, SdlEvent,
    };
    use onix_darwin_core::simhid::{InputMode, SimHidClient};
    use std::io::Read;
    use std::os::unix::net::UnixListener;

    let tmp = TempDir::new("gui-input-reg");
    let hid_sock = tmp.path.join("simhid.sock");
    let listener = UnixListener::bind(&hid_sock).expect("bind hid sock");
    let srv = thread::spawn(move || {
        let (mut conn, _) = listener.accept().expect("accept");
        let mut out = String::new();
        let _ = conn.read_to_string(&mut out);
        out
    });

    let opts = crate::cli::CliOpts::default();
    let simhid = Some(Arc::new(SimHidClient::new(
        Some(hid_sock.to_string_lossy().into_owned()),
        true,
    )));
    let shared = Arc::new(GuiSharedState {
        opts: opts.clone(),
        transport: None,
        simhid: simhid.clone(),
        sdl_frame_event: 0x8000,
        sdl_eof_event: 0x8001,
        sdl_alive: Arc::new(Mutex::new(false)),
        frame: Mutex::new(FrameBufferState::default()),
        is_visible: AtomicBool::new(true),
        stop: AtomicBool::new(false),
    });

    let mut gamepads = GamepadManager::new();
    let mut running = true;
    let mut need_present = false;
    let mut win_visible = true;
    let mut win_has_focus = true;
    let mut pointer_in_window = true;
    let mut host_cursor_hidden = false;
    let mut is_fullscreen = false;
    let mut is_landscape_orient = false;
    let mut suppress_keyup = [false; SDL_NUM_SCANCODES];
    let mut shot_seq = 0u64;
    let mut last_mouse_x = 0;
    let mut last_mouse_y = 0;

    {
        let mut ctx = GuiEventCtx {
            opts: &opts,
            shared: &shared,
            transport: &None,
            simhid: &simhid,
            direct_sfbr: true,
            win: std::ptr::null_mut(),
            ren: std::ptr::null_mut(),
            tex_w: 100,
            tex_h: 100,
            gamepad_enabled: false,
            gamepads: &mut gamepads,
            gui_eff_mode: InputMode::Touch,
            running: &mut running,
            need_present: &mut need_present,
            win_visible: &mut win_visible,
            win_has_focus: &mut win_has_focus,
            pointer_in_window: &mut pointer_in_window,
            host_cursor_hidden: &mut host_cursor_hidden,
            is_fullscreen: &mut is_fullscreen,
            is_landscape_orient: &mut is_landscape_orient,
            suppress_keyup: &mut suppress_keyup,
            shot_seq: &mut shot_seq,
            last_mouse_x: &mut last_mouse_x,
            last_mouse_y: &mut last_mouse_y,
        };

        // Focus loss must NOT pause rendering or clear win_visible.
        let mut focus_lost = SdlEvent::with_type(SDL_WINDOWEVENT);
        focus_lost.raw[12] = SDL_WINDOWEVENT_FOCUS_LOST;
        handle_sdl_event(&focus_lost, &mut ctx);
        assert!(!*ctx.win_has_focus);
        assert!(*ctx.win_visible);
        assert!(ctx.shared.is_visible.load(Ordering::Relaxed));

        // Minimize MUST pause visibility.
        let mut minimized = SdlEvent::with_type(SDL_WINDOWEVENT);
        minimized.raw[12] = SDL_WINDOWEVENT_MINIMIZED;
        handle_sdl_event(&minimized, &mut ctx);
        assert!(!*ctx.win_visible);
        assert!(!ctx.shared.is_visible.load(Ordering::Relaxed));

        // Direct SFBR must send initial keydown and drop repeat keydown.
        let mut kd_first = SdlEvent::with_type(SDL_KEYDOWN);
        kd_first.raw[13] = 0; // repeat = false
        kd_first.raw[16..20].copy_from_slice(&4u32.to_ne_bytes()); // SDL_SCANCODE_A
        handle_sdl_event(&kd_first, &mut ctx);

        let mut kd_repeat = SdlEvent::with_type(SDL_KEYDOWN);
        kd_repeat.raw[13] = 1; // repeat = true
        kd_repeat.raw[16..20].copy_from_slice(&4u32.to_ne_bytes()); // SDL_SCANCODE_A
        handle_sdl_event(&kd_repeat, &mut ctx);
    }

    drop(shared);
    drop(simhid);

    let lines = srv.join().expect("hid server");
    assert_eq!(lines.matches("key down 4\n").count(), 1, "got:\n{lines}");
}
