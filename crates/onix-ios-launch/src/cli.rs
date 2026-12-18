// SPDX-License-Identifier: Apache-2.0

//! CLI usage banner, argument parsing, validation, and escaping helpers for
//! `onix-ios-launch`.

use std::fmt;

pub const USAGE_TEXT: &str = "\
Usage:
  onix-ios-launch --backend auto [OPTIONS]
  onix-ios-launch --backend remote-mac --host <HOST> (--bundle-id <ID> | --app <PATH> | --window-id <ID> | --synthetic-test) [OPTIONS]
  onix-ios-launch --backend x86sim (--sfbr-ring <PATH> [--hid-sock <PATH>] | --socket <PATH>) [OPTIONS]
  onix-ios-launch --backend <xnulinux|vphone> --socket <PATH> [OPTIONS]
  onix-ios-launch install-desktop --bundle-id <ID> --name <NAME> [OPTIONS]

Launch options:
  --backend <auto|remote-mac|xnulinux|x86sim|vphone>   Transport backend (required for launching)
  --host <HOST>                     SSH host for remote-mac (e.g. cproof-brittonr)
  --host-bin <PATH>                 Remote onix-ios-window-host path (auto-detected if unset)
  --bundle-id <ID>                  iOS/Catalyst bundle ID (also sets Wayland --app-id)
  --app <PATH>                      Remote macOS .app bundle path
  --window-id <ID>                  Specific remote CGWindowID
  --socket <PATH>                   Local AF_UNIX socket path for xnulinux/x86sim/vphone backend
  --sfbr-ring <PATH>                Direct zero-copy SFBR v3 shared-memory ring path (x86sim direct mode)
  --sfbr-ring-inner <PATH>          Second SFBR v3 ring for iPhone Duo inner unfolded display
  --duo-auto-fold                   Auto-fold/unfold iPhone Duo & hot-swap outer/inner SFBR rings on resize
  --no-duo-auto-fold                Disable iPhone Duo auto-fold (default)
  --hid-sock <PATH>                 Direct simhid.sock AF_UNIX socket path (x86sim direct mode)
  --display-ctl-sock <PATH>         Unix socket for live onix-ios-display-ctl resize (forwarded to onix-ios-window-wl)
  --min-display-scale <F>           Minimum backing scale sent to display-ctl (forwarded to onix-ios-window-wl)
  --display-id <N>                  Virtual display ID 0..7 (default: 0, forwarded to onix-ios-window-wl)
  --resize-debounce-ms <MS>         Live configure resize debounce in ms (forwarded to onix-ios-window-wl)
  --dmabuf                          Pass --dmabuf-mode to onix-x86sim-surface-bridge (SCM_RIGHTS DMA-BUF frames)
  --crop <X,Y,W,H>                  Crop rectangle on source SFBR frame
  --trim-chrome                     Aspect-aware iOS/iPadOS status bar & home indicator trim
  --trim-top-pct <F>                Override top chrome trim percentage [0..100)
  --trim-bottom-pct <F>             Override bottom chrome trim percentage [0..100)
  --rotate <0|90|180|270>           Clockwise display rotation with inverse input remap
  --landscape                       Alias for --rotate 90 when source frame is portrait
  --stretch                         Stretch frame to fill window (disables default aspect-preserving fit)
  --no-stretch                      Preserve frame aspect ratio with backdrop padding (default)
  --ctrl-as-cmd                     Map Linux Ctrl -> macOS/iOS Cmd (default ON in --sfbr-ring mode)
  --no-ctrl-as-cmd                  Keep Linux Ctrl mapped to USB HID Control (224/228)
  --input-mode <auto|pointer|touch> Direct input mode (default: auto)
  --hwkb                            Send hwkb connect on simhid.sock (default ON in pointer mode)
  --no-hwkb                         Do not send hwkb connect on simhid.sock
  --hide-host-cursor                Hide Linux host cursor inside window (default ON in pointer mode)
  --show-host-cursor                Keep Linux host cursor visible inside window
  --gamepad                         Enable SDL2 GameController forwarding (default ON in --sfbr-ring)
  --no-gamepad                      Disable SDL2 GameController forwarding
  --splash-icon <PATH>              LaunchScreen icon (PPM P6, PAM P7, ONIXRGBA, or JPEG)
  --splash-text <TEXT>              LaunchScreen status caption shown before frame 1
  --auto-orientation                Sync guest orientation when window crosses square aspect
  --no-auto-orientation             Disable automatic resize orientation sync (default)
  --on-drop-cmd <CMD>               Command invoked with dropped file path in --sfbr-ring mode
  --on-screenshot-cmd <CMD>         Command invoked with saved PNG path on Ctrl+Shift+S / --save-screenshot
  --on-palette-cmd <CMD>            Command invoked on Ctrl+Shift+P command palette hotkey
  --save-screenshot <PATH>          Save last decoded frame as standard RGBA PNG to PATH
  --borderless                      Create borderless window (SDL_WINDOW_BORDERLESS)
  --always-on-top                   Float window above others (SDL_WINDOW_ALWAYS_ON_TOP)
  --fullscreen                      Start in borderless desktop fullscreen
  --opacity <0.1..1.0>              Window opacity in (0.0, 1.0] (default: 1.0)
  --wayland-native                  Use pure native Wayland DMA-BUF client (onix-ios-window-wl, zero SDL2)
  --seamless                        Enable seamless Wayland app mode (implies --wayland-native, --trim-chrome, --decoration ssd, --auto-close-on-exit, --native-cursor-shape, --primary-selection)
  --no-seamless                     Disable seamless Wayland app mode
  --app-bundle-id <BID>             Target iOS bundle ID for curtain/auto-close (sets default app_id=dev.onixos.ios.<BID>)
  --icon-file <PATH>                Toplevel icon file (PPM/PAM/ONIXRGBA) for xdg-toplevel-icon-v1
  --frontmost-file <PATH>           Frontmost app bundle ID file for App-Only Curtain & auto-close
  --auto-close-on-exit              Auto-close window when target app returns to SpringBoard
  --no-auto-close-on-exit           Keep window open when target app returns to SpringBoard
  --decoration <ssd|csd|auto>       Wayland decoration preference via zxdg-decoration-manager-v1
  --curtain-bg <RRGGBB>             Hex RGB backdrop color for App-Only Curtain (default: 1e1e2e)
  --activation-token <TOKEN>        Wayland xdg-activation-v1 focus token
  --native-cursor-shape             Use wp-cursor-shape-v1 native Linux cursor shapes
  --no-native-cursor-shape          Disable wp-cursor-shape-v1 native cursor shapes
  --drop-dir <DIR>                  Directory for Wayland drag-and-drop staged payloads
  --primary-selection               Enable zwp-primary-selection-v1 middle-click paste
  --no-primary-selection            Disable zwp-primary-selection-v1 middle-click paste
  --fps <N>                         Stream/poll FPS (default: 30 remote-mac, 60 direct SFBR)
  --scale <F>                       Stream scale factor (remote-mac, default: 1.0)
  --format <bgra|jpeg>              Frame pixel encoding (remote-mac, default: jpeg)
  --synthetic-test                  Use synthetic test stream on remote-mac host
  --title <TITLE>                   Wayland window title
  --app-id <ID>                     Override Wayland xdg_toplevel app_id
  --width <PX>                      Initial window width (default: 430)
  --height <PX>                     Initial window height (default: 932)
  --headless-verify <N>             Headless verification mode (decode N frames, emit JSON summary)
  --summary-file <PATH>             Path to write --headless-verify summary JSON
  --dry-run                         Resolve backend selection and print JSON plan without launching
  --verbose                         Verbose diagnostics on stderr

install-desktop options:
  --bundle-id <ID>                  iOS/Catalyst bundle ID (required)
  --name <NAME>                     Launcher display name (required)
  --backend <auto|remote-mac|xnulinux|x86sim|vphone>   Backend (default: remote-mac)
  --host <HOST>                     SSH host (default: cproof-brittonr)
  --socket <PATH>                   Unix socket path (for xnulinux/x86sim/vphone backend)
  --sfbr-ring <PATH>                Direct SFBR v3 ring path (for x86sim backend)
  --sfbr-ring-inner <PATH>          Second SFBR v3 ring for iPhone Duo inner unfolded display
  --duo-auto-fold                   Auto-fold/unfold iPhone Duo on resize
  --no-duo-auto-fold                Disable iPhone Duo auto-fold
  --hid-sock <PATH>                 Direct simhid.sock path (for x86sim backend)
  --display-ctl-sock <PATH>         Unix socket for live onix-ios-display-ctl resize
  --min-display-scale <F>           Minimum backing scale sent to display-ctl
  --display-id <N>                  Virtual display ID 0..7
  --resize-debounce-ms <MS>         Live configure resize debounce in ms
  --dmabuf                          Enable --dmabuf-mode on onix-x86sim-surface-bridge
  --crop <X,Y,W,H>                  Crop rectangle forwarded to launcher
  --trim-chrome                     Enable aspect-aware chrome trim
  --trim-top-pct <F>                Override top chrome trim percentage
  --trim-bottom-pct <F>             Override bottom chrome trim percentage
  --rotate <0|90|180|270>           Clockwise display rotation
  --landscape                       Landscape rotation alias
  --ctrl-as-cmd                     Map Ctrl -> Cmd
  --no-ctrl-as-cmd                  Disable Ctrl -> Cmd mapping
  --input-mode <auto|pointer|touch> Direct input mode forwarded to launcher
  --hwkb                            Enable hardware keyboard connection on connect
  --no-hwkb                         Disable hardware keyboard connection on connect
  --hide-host-cursor                Hide host cursor inside window
  --show-host-cursor                Show host cursor inside window
  --gamepad                         Enable SDL2 GameController forwarding
  --no-gamepad                      Disable SDL2 GameController forwarding
  --splash-icon <PATH>              LaunchScreen icon forwarded to launcher
  --splash-text <TEXT>              LaunchScreen caption forwarded to launcher
  --auto-orientation                Enable automatic resize orientation sync
  --no-auto-orientation             Disable automatic resize orientation sync
  --on-drop-cmd <CMD>               Drop handler command
  --on-screenshot-cmd <CMD>         Screenshot hook command forwarded to launcher
  --on-palette-cmd <CMD>            Command palette hook forwarded to launcher
  --save-screenshot <PATH>          Screenshot output path forwarded to launcher
  --borderless                      Create borderless window
  --always-on-top                   Keep window always on top
  --fullscreen                      Start in borderless desktop fullscreen
  --opacity <0.1..1.0>              Window opacity in (0.0, 1.0]
  --wayland-native                  Use pure native Wayland DMA-BUF client (onix-ios-window-wl)
  --seamless                        Enable seamless Wayland app mode (StartupWMClass=dev.onixos.ios.<bid>, --seamless in Exec=)
  --no-seamless                     Disable seamless Wayland app mode
  --app-bundle-id <BID>             Target iOS bundle ID forwarded to launcher
  --icon-file <PATH>                Toplevel icon file forwarded to launcher
  --frontmost-file <PATH>           Frontmost app file forwarded to launcher
  --auto-close-on-exit              Forward --auto-close-on-exit to launcher
  --no-auto-close-on-exit           Forward --no-auto-close-on-exit to launcher
  --decoration <ssd|csd|auto>       Wayland decoration mode forwarded to launcher
  --curtain-bg <RRGGBB>             Curtain hex RGB color forwarded to launcher
  --activation-token <TOKEN>        xdg-activation token forwarded to launcher
  --native-cursor-shape             Forward --native-cursor-shape to launcher
  --no-native-cursor-shape          Forward --no-native-cursor-shape to launcher
  --drop-dir <DIR>                  Wayland drag-and-drop directory forwarded to launcher
  --primary-selection               Forward --primary-selection to launcher
  --no-primary-selection            Forward --no-primary-selection to launcher
  --format <bgra|jpeg>              Frame format (default: jpeg)
  --fps <N>                         Stream FPS (default: 30)
  --icon <NAME_OR_PATH>             Desktop icon name/path (default: application-x-executable)
  --output-dir <DIR>                Destination directory (default: $XDG_DATA_HOME/applications or ~/.local/share/applications)
  --exec-bin <PATH>                 Path to onix-ios-launch written into Exec=
";

/// Error outcome from CLI parsing or validation, carrying the exact exit code
/// and optional usage display instruction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliError {
    pub message: Option<String>,
    pub exit_code: i32,
    pub show_usage: bool,
}

impl CliError {
    pub fn usage_exit(code: i32) -> Self {
        Self {
            message: None,
            exit_code: code,
            show_usage: true,
        }
    }

    pub fn msg(code: i32, message: impl Into<String>) -> Self {
        Self {
            message: Some(message.into()),
            exit_code: code,
            show_usage: false,
        }
    }

    pub fn msg_with_usage(code: i32, message: impl Into<String>) -> Self {
        Self {
            message: Some(message.into()),
            exit_code: code,
            show_usage: true,
        }
    }
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(ref m) = self.message {
            write!(f, "{m}")
        } else {
            Ok(())
        }
    }
}

/// Top-level parsed command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Help,
    InstallDesktop(Box<InstallDesktopArgs>),
    Launch(Box<LaunchArgs>),
}

/// Parsed options for `onix-ios-launch install-desktop`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallDesktopArgs {
    pub bundle_id: String,
    pub name: String,
    pub backend: String,
    pub host: String,
    pub socket_path: String,
    pub sfbr_ring: String,
    pub sfbr_ring_inner: String,
    pub duo_auto_fold: Option<bool>,
    pub hid_sock: String,
    pub display_ctl_sock: String,
    pub min_display_scale: String,
    pub display_id: String,
    pub resize_debounce_ms: String,
    pub dmabuf: bool,
    pub crop: String,
    pub trim_chrome: bool,
    pub trim_top_pct: String,
    pub trim_bottom_pct: String,
    pub rotate: String,
    pub landscape: bool,
    pub ctrl_as_cmd: Option<bool>,
    pub input_mode: String,
    pub hwkb: Option<bool>,
    pub hide_host_cursor: Option<bool>,
    pub gamepad: Option<bool>,
    pub splash_icon: String,
    pub splash_text: String,
    pub auto_orientation: Option<bool>,
    pub on_drop_cmd: String,
    pub on_screenshot_cmd: String,
    pub on_palette_cmd: String,
    pub save_screenshot: String,
    pub borderless: bool,
    pub always_on_top: bool,
    pub fullscreen: bool,
    pub opacity: String,
    pub wayland_native: bool,
    pub seamless: bool,
    pub app_bundle_id: String,
    pub icon_file: String,
    pub frontmost_file: String,
    pub auto_close_on_exit: Option<bool>,
    pub decoration: String,
    pub curtain_bg: String,
    pub activation_token: String,
    pub native_cursor_shape: Option<bool>,
    pub drop_dir: String,
    pub primary_selection: Option<bool>,
    pub format: String,
    pub format_set: bool,
    pub fps: String,
    pub icon: String,
    pub output_dir: Option<String>,
    pub exec_bin: Option<String>,
}

impl Default for InstallDesktopArgs {
    fn default() -> Self {
        Self {
            bundle_id: String::new(),
            name: String::new(),
            backend: "remote-mac".to_string(),
            host: "cproof-brittonr".to_string(),
            socket_path: String::new(),
            sfbr_ring: String::new(),
            sfbr_ring_inner: String::new(),
            duo_auto_fold: None,
            hid_sock: String::new(),
            display_ctl_sock: String::new(),
            min_display_scale: String::new(),
            display_id: String::new(),
            resize_debounce_ms: String::new(),
            dmabuf: false,
            crop: String::new(),
            trim_chrome: false,
            trim_top_pct: String::new(),
            trim_bottom_pct: String::new(),
            rotate: String::new(),
            landscape: false,
            ctrl_as_cmd: None,
            input_mode: String::new(),
            hwkb: None,
            hide_host_cursor: None,
            gamepad: None,
            splash_icon: String::new(),
            splash_text: String::new(),
            auto_orientation: None,
            on_drop_cmd: String::new(),
            on_screenshot_cmd: String::new(),
            on_palette_cmd: String::new(),
            save_screenshot: String::new(),
            borderless: false,
            always_on_top: false,
            fullscreen: false,
            opacity: String::new(),
            wayland_native: false,
            seamless: false,
            app_bundle_id: String::new(),
            icon_file: String::new(),
            frontmost_file: String::new(),
            auto_close_on_exit: None,
            decoration: String::new(),
            curtain_bg: String::new(),
            activation_token: String::new(),
            native_cursor_shape: None,
            drop_dir: String::new(),
            primary_selection: None,
            format: "jpeg".to_string(),
            format_set: false,
            fps: "30".to_string(),
            icon: "application-x-executable".to_string(),
            output_dir: None,
            exec_bin: None,
        }
    }
}

/// Parsed options for the main `onix-ios-launch` invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchArgs {
    pub backend: String,
    pub host: String,
    pub host_bin: String,
    pub bundle_id: String,
    pub app_path: String,
    pub window_id: String,
    pub socket_path: String,
    pub sfbr_ring: String,
    pub sfbr_ring_inner: String,
    pub duo_auto_fold: Option<bool>,
    pub hid_sock: String,
    pub display_ctl_sock: String,
    pub display_id: String,
    pub resize_debounce_ms: String,
    pub dmabuf_mode: bool,
    pub crop: String,
    pub trim_chrome: bool,
    pub trim_top_pct: String,
    pub trim_bottom_pct: String,
    pub rotate: String,
    pub landscape: bool,
    pub stretch: Option<bool>,
    pub min_display_scale: String,
    pub ctrl_as_cmd: Option<bool>,
    pub input_mode: String,
    pub hwkb: Option<bool>,
    pub hide_host_cursor: Option<bool>,
    pub gamepad: Option<bool>,
    pub splash_icon: String,
    pub splash_text: String,
    pub auto_orientation: Option<bool>,
    pub on_drop_cmd: String,
    pub on_screenshot_cmd: String,
    pub on_palette_cmd: String,
    pub save_screenshot: String,
    pub borderless: bool,
    pub always_on_top: bool,
    pub fullscreen: bool,
    pub opacity: String,
    pub wayland_native: bool,
    pub seamless: bool,
    pub app_bundle_id: String,
    pub icon_file: String,
    pub frontmost_file: String,
    pub auto_close_on_exit: Option<bool>,
    pub decoration: String,
    pub curtain_bg: String,
    pub activation_token: String,
    pub native_cursor_shape: Option<bool>,
    pub drop_dir: String,
    pub primary_selection: Option<bool>,
    pub fps: String,
    pub fps_set: bool,
    pub scale: String,
    pub format: String,
    pub format_set: bool,
    pub synthetic_test: bool,
    pub title: String,
    pub app_id: String,
    pub width: String,
    pub height: String,
    pub headless_verify: String,
    pub summary_file: String,
    pub dry_run: bool,
    pub verbose: bool,
}

impl Default for LaunchArgs {
    fn default() -> Self {
        Self {
            backend: String::new(),
            host: String::new(),
            host_bin: String::new(),
            bundle_id: String::new(),
            app_path: String::new(),
            window_id: String::new(),
            socket_path: String::new(),
            sfbr_ring: String::new(),
            sfbr_ring_inner: String::new(),
            duo_auto_fold: None,
            hid_sock: String::new(),
            display_ctl_sock: String::new(),
            display_id: String::new(),
            resize_debounce_ms: String::new(),
            dmabuf_mode: false,
            crop: String::new(),
            trim_chrome: false,
            trim_top_pct: String::new(),
            trim_bottom_pct: String::new(),
            rotate: String::new(),
            landscape: false,
            stretch: None,
            min_display_scale: String::new(),
            ctrl_as_cmd: None,
            input_mode: String::new(),
            hwkb: None,
            hide_host_cursor: None,
            gamepad: None,
            splash_icon: String::new(),
            splash_text: String::new(),
            auto_orientation: None,
            on_drop_cmd: String::new(),
            on_screenshot_cmd: String::new(),
            on_palette_cmd: String::new(),
            save_screenshot: String::new(),
            borderless: false,
            always_on_top: false,
            fullscreen: false,
            opacity: String::new(),
            wayland_native: false,
            seamless: false,
            app_bundle_id: String::new(),
            icon_file: String::new(),
            frontmost_file: String::new(),
            auto_close_on_exit: None,
            decoration: String::new(),
            curtain_bg: String::new(),
            activation_token: String::new(),
            native_cursor_shape: None,
            drop_dir: String::new(),
            primary_selection: None,
            fps: "30".to_string(),
            fps_set: false,
            scale: "1.0".to_string(),
            format: "jpeg".to_string(),
            format_set: false,
            synthetic_test: false,
            title: String::new(),
            app_id: String::new(),
            width: "430".to_string(),
            height: "932".to_string(),
            headless_verify: String::new(),
            summary_file: String::new(),
            dry_run: false,
            verbose: false,
        }
    }
}

/// Replaces any byte outside `[A-Za-z0-9._-]` with `_`, matching
/// `tr -c 'A-Za-z0-9._-' '_'`.
pub fn sanitize_id(input: &str) -> String {
    input
        .bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-') {
                b as char
            } else {
                '_'
            }
        })
        .collect()
}

/// Validates opacity strictly in `(0.0, 1.0]`, matching Bash `validate_opacity`.
pub fn validate_opacity(val: &str) -> bool {
    if val.is_empty() {
        return false;
    }
    let (int_part, frac_part) = match val.split_once('.') {
        Some((i, f)) => {
            if f.is_empty() || !f.bytes().all(|b| b.is_ascii_digit()) {
                return false;
            }
            if !i.bytes().all(|b| b.is_ascii_digit()) {
                return false;
            }
            (i, f)
        }
        None => {
            if !val.bytes().all(|b| b.is_ascii_digit()) {
                return false;
            }
            (val, "")
        }
    };

    let trimmed_int = int_part.trim_start_matches('0');
    match trimmed_int {
        "" => frac_part.bytes().any(|b| (b'1'..=b'9').contains(&b)),
        "1" => frac_part.bytes().all(|b| b == b'0'),
        _ => false,
    }
}

/// Normalizes a validated decimal string for JSON output (e.g. `.5` -> `0.5`).
pub fn normalize_json_number(val: &str) -> String {
    if val.starts_with('.') {
        format!("0{val}")
    } else {
        val.to_string()
    }
}

/// Validates `--decoration` values (`ssd`, `csd`, or `auto`).
pub fn validate_decoration(val: &str) -> bool {
    matches!(val, "ssd" | "csd" | "auto")
}

/// Validates `--curtain-bg` (`RRGGBB` hex, optional leading `#`), returning the
/// stripped 6-character hex string on success.
pub fn validate_curtain_bg(val: &str) -> Option<String> {
    let stripped = val.strip_prefix('#').unwrap_or(val);
    if stripped.len() == 6 && stripped.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(stripped.to_string())
    } else {
        None
    }
}

/// Validates `--display-id` (single ASCII digit `'0'..='7'`).
pub fn validate_display_id(val: &str) -> bool {
    val.len() == 1 && matches!(val.as_bytes()[0], b'0'..=b'7')
}

/// Validates `--resize-debounce-ms` (non-empty ASCII digits).
pub fn validate_resize_debounce_ms(val: &str) -> bool {
    !val.is_empty() && val.bytes().all(|b| b.is_ascii_digit())
}

/// Validates `--input-mode` (`auto`, `pointer`, or `touch`).
pub fn validate_input_mode(val: &str) -> bool {
    matches!(val, "auto" | "pointer" | "touch")
}

/// Quotes a string identically to GNU Bash `printf '%q'`.
pub fn bash_printf_q(s: &str) -> String {
    if s.is_empty() {
        return "''".to_string();
    }

    let has_ctrl = s.bytes().any(|b| b < 0x20 || b == 0x7f);
    if has_ctrl {
        let mut out = String::from("$'");
        for b in s.bytes() {
            match b {
                b'\'' => out.push_str("\\'"),
                b'\\' => out.push_str("\\\\"),
                b'\n' => out.push_str("\\n"),
                b'\r' => out.push_str("\\r"),
                b'\t' => out.push_str("\\t"),
                0x07 => out.push_str("\\a"),
                0x08 => out.push_str("\\b"),
                0x0c => out.push_str("\\f"),
                0x0b => out.push_str("\\v"),
                0x1b => out.push_str("\\E"),
                0x20..=0x7e => out.push(b as char),
                _ => out.push_str(&format!("\\{:03o}", b)),
            }
        }
        out.push('\'');
        return out;
    }

    let mut out = String::with_capacity(s.len() + 4);
    for (idx, ch) in s.chars().enumerate() {
        let safe = match ch {
            'a'..='z'
            | 'A'..='Z'
            | '0'..='9'
            | '%'
            | '+'
            | '-'
            | '.'
            | '/'
            | ':'
            | '='
            | '@'
            | '_' => true,
            '#' | '~' => idx > 0,
            _ => !ch.is_ascii(),
        };
        if !safe {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

fn next_val(args: &[String], idx: &mut usize, prefix: &str, flag: &str) -> Result<String, CliError> {
    if *idx + 1 >= args.len() {
        return Err(CliError::msg(
            2,
            format!("{prefix}: missing argument for {flag}"),
        ));
    }
    *idx += 1;
    Ok(args[*idx].clone())
}

/// Parses CLI arguments (excluding `argv[0]`).
pub fn parse_command(args: &[String]) -> Result<Command, CliError> {
    if args.is_empty() {
        return Err(CliError::usage_exit(2));
    }
    if args[0] == "install-desktop" {
        return parse_install_desktop(&args[1..]);
    }
    parse_launch(args)
}

fn parse_install_desktop(args: &[String]) -> Result<Command, CliError> {
    const PFX: &str = "onix-ios-launch install-desktop";
    let mut cfg = InstallDesktopArgs::default();
    let mut i = 0;

    while i < args.len() {
        let flag = args[i].as_str();
        match flag {
            "--bundle-id" => cfg.bundle_id = next_val(args, &mut i, PFX, flag)?,
            "--name" => cfg.name = next_val(args, &mut i, PFX, flag)?,
            "--backend" => cfg.backend = next_val(args, &mut i, PFX, flag)?,
            "--host" => cfg.host = next_val(args, &mut i, PFX, flag)?,
            "--socket" => cfg.socket_path = next_val(args, &mut i, PFX, flag)?,
            "--sfbr-ring" => cfg.sfbr_ring = next_val(args, &mut i, PFX, flag)?,
            "--sfbr-ring-inner" => cfg.sfbr_ring_inner = next_val(args, &mut i, PFX, flag)?,
            "--duo-auto-fold" => cfg.duo_auto_fold = Some(true),
            "--no-duo-auto-fold" => cfg.duo_auto_fold = Some(false),
            "--hid-sock" => cfg.hid_sock = next_val(args, &mut i, PFX, flag)?,
            "--display-ctl-sock" => cfg.display_ctl_sock = next_val(args, &mut i, PFX, flag)?,
            "--min-display-scale" => cfg.min_display_scale = next_val(args, &mut i, PFX, flag)?,
            "--display-id" => cfg.display_id = next_val(args, &mut i, PFX, flag)?,
            "--resize-debounce-ms" => {
                cfg.resize_debounce_ms = next_val(args, &mut i, PFX, flag)?;
            }
            "--dmabuf" | "--dmabuf-mode" => cfg.dmabuf = true,
            "--crop" => cfg.crop = next_val(args, &mut i, PFX, flag)?,
            "--trim-chrome" => cfg.trim_chrome = true,
            "--trim-top-pct" => cfg.trim_top_pct = next_val(args, &mut i, PFX, flag)?,
            "--trim-bottom-pct" => cfg.trim_bottom_pct = next_val(args, &mut i, PFX, flag)?,
            "--rotate" => cfg.rotate = next_val(args, &mut i, PFX, flag)?,
            "--landscape" => cfg.landscape = true,
            "--ctrl-as-cmd" => cfg.ctrl_as_cmd = Some(true),
            "--no-ctrl-as-cmd" => cfg.ctrl_as_cmd = Some(false),
            "--input-mode" => cfg.input_mode = next_val(args, &mut i, PFX, flag)?,
            "--hwkb" => cfg.hwkb = Some(true),
            "--no-hwkb" => cfg.hwkb = Some(false),
            "--hide-host-cursor" => cfg.hide_host_cursor = Some(true),
            "--show-host-cursor" => cfg.hide_host_cursor = Some(false),
            "--gamepad" => cfg.gamepad = Some(true),
            "--no-gamepad" => cfg.gamepad = Some(false),
            "--splash-icon" => cfg.splash_icon = next_val(args, &mut i, PFX, flag)?,
            "--splash-text" => cfg.splash_text = next_val(args, &mut i, PFX, flag)?,
            "--auto-orientation" => cfg.auto_orientation = Some(true),
            "--no-auto-orientation" => cfg.auto_orientation = Some(false),
            "--on-drop-cmd" => cfg.on_drop_cmd = next_val(args, &mut i, PFX, flag)?,
            "--on-screenshot-cmd" => cfg.on_screenshot_cmd = next_val(args, &mut i, PFX, flag)?,
            "--on-palette-cmd" => cfg.on_palette_cmd = next_val(args, &mut i, PFX, flag)?,
            "--save-screenshot" => cfg.save_screenshot = next_val(args, &mut i, PFX, flag)?,
            "--borderless" => cfg.borderless = true,
            "--always-on-top" => cfg.always_on_top = true,
            "--fullscreen" => cfg.fullscreen = true,
            "--opacity" => {
                let v = next_val(args, &mut i, PFX, flag)?;
                if !validate_opacity(&v) {
                    return Err(CliError::msg(
                        2,
                        format!("{PFX}: invalid --opacity '{v}' (must be in (0.0, 1.0])"),
                    ));
                }
                cfg.opacity = v;
            }
            "--wayland-native" => cfg.wayland_native = true,
            "--seamless" => cfg.seamless = true,
            "--no-seamless" => cfg.seamless = false,
            "--app-bundle-id" => cfg.app_bundle_id = next_val(args, &mut i, PFX, flag)?,
            "--icon-file" => cfg.icon_file = next_val(args, &mut i, PFX, flag)?,
            "--frontmost-file" => cfg.frontmost_file = next_val(args, &mut i, PFX, flag)?,
            "--auto-close-on-exit" => cfg.auto_close_on_exit = Some(true),
            "--no-auto-close-on-exit" => cfg.auto_close_on_exit = Some(false),
            "--decoration" => {
                let v = next_val(args, &mut i, PFX, flag)?;
                if !validate_decoration(&v) {
                    return Err(CliError::msg(
                        2,
                        format!("{PFX}: invalid --decoration '{v}' (expected ssd, csd, or auto)"),
                    ));
                }
                cfg.decoration = v;
            }
            "--curtain-bg" => {
                let v = next_val(args, &mut i, PFX, flag)?;
                let Some(hex) = validate_curtain_bg(&v) else {
                    return Err(CliError::msg(
                        2,
                        format!("{PFX}: invalid --curtain-bg '{v}' (expected RRGGBB hex)"),
                    ));
                };
                cfg.curtain_bg = hex;
            }
            "--activation-token" => cfg.activation_token = next_val(args, &mut i, PFX, flag)?,
            "--native-cursor-shape" => cfg.native_cursor_shape = Some(true),
            "--no-native-cursor-shape" => cfg.native_cursor_shape = Some(false),
            "--drop-dir" => cfg.drop_dir = next_val(args, &mut i, PFX, flag)?,
            "--primary-selection" => cfg.primary_selection = Some(true),
            "--no-primary-selection" => cfg.primary_selection = Some(false),
            "--format" => {
                cfg.format = next_val(args, &mut i, PFX, flag)?;
                cfg.format_set = true;
            }
            "--fps" => cfg.fps = next_val(args, &mut i, PFX, flag)?,
            "--icon" => cfg.icon = next_val(args, &mut i, PFX, flag)?,
            "--output-dir" => cfg.output_dir = Some(next_val(args, &mut i, PFX, flag)?),
            "--exec-bin" => cfg.exec_bin = Some(next_val(args, &mut i, PFX, flag)?),
            "-h" | "--help" => return Ok(Command::Help),
            other => {
                return Err(CliError::msg(2, format!("{PFX}: unknown option: {other}")));
            }
        }
        i += 1;
    }

    if cfg.bundle_id.is_empty() || cfg.name.is_empty() {
        return Err(CliError::msg(
            2,
            format!("{PFX}: --bundle-id and --name are required"),
        ));
    }

    if !cfg.input_mode.is_empty() && !validate_input_mode(&cfg.input_mode) {
        return Err(CliError::msg(
            2,
            format!(
                "{PFX}: invalid --input-mode '{}' (expected auto, pointer, or touch)",
                cfg.input_mode
            ),
        ));
    }

    Ok(Command::InstallDesktop(Box::new(cfg)))
}

fn parse_launch(args: &[String]) -> Result<Command, CliError> {
    const PFX: &str = "onix-ios-launch";
    let mut cfg = LaunchArgs::default();
    let mut i = 0;

    while i < args.len() {
        let flag = args[i].as_str();
        match flag {
            "--backend" => cfg.backend = next_val(args, &mut i, PFX, flag)?,
            "--host" => cfg.host = next_val(args, &mut i, PFX, flag)?,
            "--host-bin" => cfg.host_bin = next_val(args, &mut i, PFX, flag)?,
            "--bundle-id" => cfg.bundle_id = next_val(args, &mut i, PFX, flag)?,
            "--app" => cfg.app_path = next_val(args, &mut i, PFX, flag)?,
            "--window-id" => cfg.window_id = next_val(args, &mut i, PFX, flag)?,
            "--socket" => cfg.socket_path = next_val(args, &mut i, PFX, flag)?,
            "--sfbr-ring" => cfg.sfbr_ring = next_val(args, &mut i, PFX, flag)?,
            "--sfbr-ring-inner" => cfg.sfbr_ring_inner = next_val(args, &mut i, PFX, flag)?,
            "--duo-auto-fold" => cfg.duo_auto_fold = Some(true),
            "--no-duo-auto-fold" => cfg.duo_auto_fold = Some(false),
            "--hid-sock" => cfg.hid_sock = next_val(args, &mut i, PFX, flag)?,
            "--display-ctl-sock" => cfg.display_ctl_sock = next_val(args, &mut i, PFX, flag)?,
            "--min-display-scale" => cfg.min_display_scale = next_val(args, &mut i, PFX, flag)?,
            "--display-id" => {
                let v = next_val(args, &mut i, PFX, flag)?;
                if !validate_display_id(&v) {
                    return Err(CliError::msg(
                        2,
                        format!("{PFX}: invalid --display-id '{v}' (expected integer 0..7)"),
                    ));
                }
                cfg.display_id = v;
            }
            "--resize-debounce-ms" => {
                let v = next_val(args, &mut i, PFX, flag)?;
                if !validate_resize_debounce_ms(&v) {
                    return Err(CliError::msg(
                        2,
                        format!(
                            "{PFX}: invalid --resize-debounce-ms '{v}' (expected non-negative integer)"
                        ),
                    ));
                }
                cfg.resize_debounce_ms = v;
            }
            "--dmabuf" | "--dmabuf-mode" => cfg.dmabuf_mode = true,
            "--crop" => cfg.crop = next_val(args, &mut i, PFX, flag)?,
            "--trim-chrome" => cfg.trim_chrome = true,
            "--trim-top-pct" => cfg.trim_top_pct = next_val(args, &mut i, PFX, flag)?,
            "--trim-bottom-pct" => cfg.trim_bottom_pct = next_val(args, &mut i, PFX, flag)?,
            "--rotate" => cfg.rotate = next_val(args, &mut i, PFX, flag)?,
            "--landscape" => cfg.landscape = true,
            "--stretch" => cfg.stretch = Some(true),
            "--no-stretch" => cfg.stretch = Some(false),
            "--ctrl-as-cmd" => cfg.ctrl_as_cmd = Some(true),
            "--no-ctrl-as-cmd" => cfg.ctrl_as_cmd = Some(false),
            "--input-mode" => {
                let v = next_val(args, &mut i, PFX, flag)?;
                if !validate_input_mode(&v) {
                    return Err(CliError::msg(
                        2,
                        format!(
                            "{PFX}: invalid --input-mode '{v}' (expected auto, pointer, or touch)"
                        ),
                    ));
                }
                cfg.input_mode = v;
            }
            "--hwkb" => cfg.hwkb = Some(true),
            "--no-hwkb" => cfg.hwkb = Some(false),
            "--hide-host-cursor" => cfg.hide_host_cursor = Some(true),
            "--show-host-cursor" => cfg.hide_host_cursor = Some(false),
            "--gamepad" => cfg.gamepad = Some(true),
            "--no-gamepad" => cfg.gamepad = Some(false),
            "--splash-icon" => cfg.splash_icon = next_val(args, &mut i, PFX, flag)?,
            "--splash-text" => cfg.splash_text = next_val(args, &mut i, PFX, flag)?,
            "--auto-orientation" => cfg.auto_orientation = Some(true),
            "--no-auto-orientation" => cfg.auto_orientation = Some(false),
            "--on-drop-cmd" => cfg.on_drop_cmd = next_val(args, &mut i, PFX, flag)?,
            "--on-screenshot-cmd" => cfg.on_screenshot_cmd = next_val(args, &mut i, PFX, flag)?,
            "--on-palette-cmd" => cfg.on_palette_cmd = next_val(args, &mut i, PFX, flag)?,
            "--save-screenshot" => cfg.save_screenshot = next_val(args, &mut i, PFX, flag)?,
            "--borderless" => cfg.borderless = true,
            "--always-on-top" => cfg.always_on_top = true,
            "--fullscreen" => cfg.fullscreen = true,
            "--opacity" => {
                let v = next_val(args, &mut i, PFX, flag)?;
                if !validate_opacity(&v) {
                    return Err(CliError::msg(
                        2,
                        format!("{PFX}: invalid --opacity '{v}' (must be in (0.0, 1.0])"),
                    ));
                }
                cfg.opacity = v;
            }
            "--wayland-native" => cfg.wayland_native = true,
            "--seamless" => cfg.seamless = true,
            "--no-seamless" => cfg.seamless = false,
            "--app-bundle-id" => cfg.app_bundle_id = next_val(args, &mut i, PFX, flag)?,
            "--icon-file" => cfg.icon_file = next_val(args, &mut i, PFX, flag)?,
            "--frontmost-file" => cfg.frontmost_file = next_val(args, &mut i, PFX, flag)?,
            "--auto-close-on-exit" => cfg.auto_close_on_exit = Some(true),
            "--no-auto-close-on-exit" => cfg.auto_close_on_exit = Some(false),
            "--decoration" => {
                let v = next_val(args, &mut i, PFX, flag)?;
                if !validate_decoration(&v) {
                    return Err(CliError::msg(
                        2,
                        format!("{PFX}: invalid --decoration '{v}' (expected ssd, csd, or auto)"),
                    ));
                }
                cfg.decoration = v;
            }
            "--curtain-bg" => {
                let v = next_val(args, &mut i, PFX, flag)?;
                let Some(hex) = validate_curtain_bg(&v) else {
                    return Err(CliError::msg(
                        2,
                        format!("{PFX}: invalid --curtain-bg '{v}' (expected RRGGBB hex)"),
                    ));
                };
                cfg.curtain_bg = hex;
            }
            "--activation-token" => cfg.activation_token = next_val(args, &mut i, PFX, flag)?,
            "--native-cursor-shape" => cfg.native_cursor_shape = Some(true),
            "--no-native-cursor-shape" => cfg.native_cursor_shape = Some(false),
            "--drop-dir" => cfg.drop_dir = next_val(args, &mut i, PFX, flag)?,
            "--primary-selection" => cfg.primary_selection = Some(true),
            "--no-primary-selection" => cfg.primary_selection = Some(false),
            "--fps" => {
                cfg.fps = next_val(args, &mut i, PFX, flag)?;
                cfg.fps_set = true;
            }
            "--scale" => cfg.scale = next_val(args, &mut i, PFX, flag)?,
            "--format" => {
                cfg.format = next_val(args, &mut i, PFX, flag)?;
                cfg.format_set = true;
            }
            "--synthetic-test" => cfg.synthetic_test = true,
            "--title" => cfg.title = next_val(args, &mut i, PFX, flag)?,
            "--app-id" => cfg.app_id = next_val(args, &mut i, PFX, flag)?,
            "--width" => cfg.width = next_val(args, &mut i, PFX, flag)?,
            "--height" => cfg.height = next_val(args, &mut i, PFX, flag)?,
            "--headless-verify" => cfg.headless_verify = next_val(args, &mut i, PFX, flag)?,
            "--summary-file" => cfg.summary_file = next_val(args, &mut i, PFX, flag)?,
            "--dry-run" => cfg.dry_run = true,
            "--verbose" => cfg.verbose = true,
            "-h" | "--help" => return Ok(Command::Help),
            other => {
                return Err(CliError::msg(2, format!("{PFX}: unknown option: {other}")));
            }
        }
        i += 1;
    }

    Ok(Command::Launch(Box::new(cfg)))
}
