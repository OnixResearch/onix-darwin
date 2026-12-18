// SPDX-License-Identifier: Apache-2.0

//! CLI options, `--help` output, validation, and safe shell-tokenized hook
//! command spawning for `onix-ios-window`.

use std::env;
use std::io::Write;
use std::process::{Command, Stdio};

use onix_darwin_core::proto::parse_resize_test_spec;
use onix_darwin_core::sfbr::{CropRect, SfbrCropOpts, parse_crop_spec};
use onix_darwin_core::simhid::InputMode;
use onix_darwin_core::{DEFAULT_RESIZE_DEBOUNCE_MS, MAX_DISPLAY_ID};

#[derive(Debug, Clone)]
pub struct CliOpts {
    pub title: Option<String>,
    pub app_id: Option<String>,
    pub socket_path: Option<String>,
    pub sfbr_ring_path: Option<String>,
    pub sfbr_ring_inner_path: Option<String>,
    pub duo_auto_fold: bool,
    pub hid_sock_path: Option<String>,
    pub display_ctl_sock: Option<String>,
    pub display_id: i32,
    pub resize_debounce_ms: i32,
    pub headless_resize: Option<(u32, u32, f64)>,
    pub on_drop_cmd: Option<String>,
    pub on_screenshot_cmd: Option<String>,
    pub on_palette_cmd: Option<String>,
    pub save_screenshot_path: Option<String>,
    pub splash_icon_path: Option<String>,
    pub splash_text: Option<String>,
    pub summary_file: Option<String>,
    pub init_width: i32,
    pub init_height: i32,
    pub headless_verify_n: i32,
    pub fps: i32,
    pub borderless: bool,
    pub always_on_top: bool,
    pub fullscreen: bool,
    pub has_opacity: bool,
    pub opacity: f64,
    pub crop: Option<CropRect>,
    pub trim_chrome: bool,
    pub trim_top_pct: Option<f64>,
    pub trim_bottom_pct: Option<f64>,
    pub rotate_deg: Option<i32>,
    pub landscape: bool,
    pub ctrl_as_cmd_set: bool,
    pub ctrl_as_cmd: bool,
    pub input_mode: InputMode,
    pub hwkb: Option<bool>,
    pub hide_host_cursor: Option<bool>,
    pub gamepad: Option<bool>,
    pub auto_orientation: bool,
    pub verbose: bool,
}

impl Default for CliOpts {
    fn default() -> Self {
        Self {
            title: None,
            app_id: None,
            socket_path: None,
            sfbr_ring_path: None,
            sfbr_ring_inner_path: None,
            duo_auto_fold: false,
            hid_sock_path: None,
            display_ctl_sock: None,
            display_id: 0,
            resize_debounce_ms: DEFAULT_RESIZE_DEBOUNCE_MS,
            headless_resize: None,
            on_drop_cmd: None,
            on_screenshot_cmd: None,
            on_palette_cmd: None,
            save_screenshot_path: None,
            splash_icon_path: None,
            splash_text: None,
            summary_file: None,
            init_width: 430,
            init_height: 932,
            headless_verify_n: 0,
            fps: 60,
            borderless: false,
            always_on_top: false,
            fullscreen: false,
            has_opacity: false,
            opacity: 1.0,
            crop: None,
            trim_chrome: false,
            trim_top_pct: None,
            trim_bottom_pct: None,
            rotate_deg: None,
            landscape: false,
            ctrl_as_cmd_set: false,
            ctrl_as_cmd: false,
            input_mode: InputMode::Auto,
            hwkb: None,
            hide_host_cursor: None,
            gamepad: None,
            auto_orientation: false,
            verbose: false,
        }
    }
}

impl CliOpts {
    #[must_use]
    pub fn resolve_hwkb(&self, effective_mode: InputMode) -> bool {
        self.hwkb
            .unwrap_or(effective_mode == InputMode::Pointer)
    }

    #[must_use]
    pub fn resolve_hide_host_cursor(&self, effective_mode: InputMode) -> bool {
        self.hide_host_cursor
            .unwrap_or(effective_mode == InputMode::Pointer)
    }

    #[must_use]
    pub fn resolve_gamepad(&self) -> bool {
        self.gamepad.unwrap_or(self.sfbr_ring_path.is_some())
    }

    #[must_use]
    pub fn splash_is_configured(&self) -> bool {
        self.splash_icon_path
            .as_deref()
            .is_some_and(|s| !s.is_empty())
            || self.splash_text.as_deref().is_some_and(|s| !s.is_empty())
    }

    #[must_use]
    pub fn sfbr_crop_opts(&self) -> SfbrCropOpts {
        SfbrCropOpts {
            crop: self.crop,
            trim_chrome: self.trim_chrome,
            trim_top_pct: self.trim_top_pct,
            trim_bottom_pct: self.trim_bottom_pct,
            rotate_deg: self.rotate_deg,
            landscape: self.landscape,
            dynamic_landscape_270: false,
            has_display_ctl: false,
            min_display_scale: 0.0,
        }
    }
}

pub enum ParseOutcome {
    Help,
    Ok(Box<CliOpts>),
    Err(i32),
}

pub fn print_usage(mut out: impl Write) {
    let _ = write!(
        out,
        concat!(
            "Usage: onix-ios-window [OPTIONS]\n",
            "\n",
            "Native Wayland SDL2 per-app window client for onix-ios-window-v1 streams\n",
            "and direct zero-copy SFBR v3 shared-memory rings.\n",
            "\n",
            "Options:\n",
            "  --title <TITLE>         Window title (default: \"OnixOS iOS Window\")\n",
            "  --app-id <BUNDLE_ID>    Wayland xdg_toplevel app_id (e.g. com.apple.clock)\n",
            "  --width <PX>            Initial window width (default: 430)\n",
            "  --height <PX>           Initial window height (default: 932)\n",
            "  --borderless            Create borderless window (SDL_WINDOW_BORDERLESS)\n",
            "  --always-on-top         Float window above others (SDL_WINDOW_ALWAYS_ON_TOP)\n",
            "  --fullscreen            Start in borderless desktop fullscreen\n",
            "  --opacity <0.1..1.0>    Window opacity in (0.0, 1.0] (default: 1.0)\n",
            "  --socket <PATH>         Connect to AF_UNIX stream socket instead of stdin/stdout\n",
            "  --sfbr-ring <PATH>      Direct zero-copy mmap of SFBR v3 shared-memory ring\n",
            "  --sfbr-ring-inner <PATH> Second SFBR v3 ring for iPhone Duo inner unfolded display\n",
            "  --duo-auto-fold         Auto-fold/unfold iPhone Duo & hot-swap outer/inner rings\n",
            "  --no-duo-auto-fold      Disable iPhone Duo auto-fold (default)\n",
            "  --hid-sock <PATH>       Connect directly to simhid.sock in --sfbr-ring mode\n",
            "  --display-ctl-sock <PATH> Unix socket for live onix-ios-display-ctl resize\n",
            "  --display-id <N>        Virtual display ID 0..7 (default: 0)\n",
            "  --resize-debounce-ms <MS> Debounce window for live resizes in ms (default: 75)\n",
            "  --resize-test <WxH@SCALE> Deterministic headless display-ctl resize test\n",
            "  --crop <X,Y,W,H>        Crop rectangle on source SFBR frame\n",
            "  --trim-chrome           Aspect-aware iOS/iPadOS status bar & home indicator trim\n",
            "  --trim-top-pct <F>      Override top chrome trim percentage [0..100)\n",
            "  --trim-bottom-pct <F>   Override bottom chrome trim percentage [0..100)\n",
            "  --rotate <0|90|180|270> Clockwise display rotation with inverse input remap\n",
            "  --landscape             Alias for --rotate 90 when source frame is portrait\n",
            "  --ctrl-as-cmd           Map Linux Ctrl -> macOS/iOS Cmd (default ON in --sfbr-ring)\n",
            "  --no-ctrl-as-cmd        Keep Linux Ctrl mapped to USB HID Control (224/228)\n",
            "  --input-mode <MODE>     Direct input mode: auto, pointer, or touch (default: auto)\n",
            "  --hwkb                  Send hwkb connect on simhid.sock (default ON in pointer mode)\n",
            "  --no-hwkb               Do not send hwkb connect on simhid.sock\n",
            "  --hide-host-cursor      Hide Linux host cursor inside window (default ON in pointer mode)\n",
            "  --show-host-cursor      Keep Linux host cursor visible inside window\n",
            "  --gamepad               Enable SDL2 GameController -> simhid/NDJSON (default ON in --sfbr-ring)\n",
            "  --no-gamepad            Disable SDL2 GameController input forwarding\n",
            "  --splash-icon <PATH>    LaunchScreen icon file (PPM P6, PAM P7, ONIXRGBA, PNG, BMP, or JPEG)\n",
            "  --splash-text <TEXT>    Optional LaunchScreen status caption shown before frame 1\n",
            "  --auto-orientation      Sync guest orientation when window crosses square aspect\n",
            "  --no-auto-orientation   Disable automatic resize orientation sync (default)\n",
            "  --fps <N>               Target poll FPS in --sfbr-ring mode (default: 60)\n",
            "  --on-drop-cmd <CMD>     Command invoked with dropped file path in --sfbr-ring mode\n",
            "  --on-screenshot-cmd <CMD> Command invoked with PNG path on Ctrl+Shift+S or --save-screenshot\n",
            "  --on-palette-cmd <CMD>  Command invoked on Ctrl+Shift+P command palette hotkey\n",
            "  --save-screenshot <PATH> Save last decoded frame as standard RGBA PNG to PATH\n",
            "  --headless-verify <N>   Decode N video frames without display, emit probe,\n",
            "                          print JSON verification summary to stderr, exit 0\n",
            "  --summary-file <PATH>   Write --headless-verify JSON summary to PATH ('-' for stdout)\n",
            "  --verbose               Log metadata and driver diagnostics to stderr\n",
            "  -h, --help              Show this help\n",
        )
    );
}

fn parse_crop_trimmed(spec: &str) -> Option<CropRect> {
    let parts: Vec<&str> = spec.split(',').map(str::trim).collect();
    if parts.len() != 4 {
        return None;
    }
    let normalized = parts.join(",");
    parse_crop_spec(&normalized)
}

#[must_use]
pub fn parse_args(args: &[String]) -> ParseOutcome {
    let mut opts = CliOpts::default();
    if let Ok(v) = env::var("ONIX_IOS_DISPLAY_CTL_SOCK")
        && !v.is_empty()
    {
        opts.display_ctl_sock = Some(v);
    }

    let mut i = 1usize;
    while i < args.len() {
        let arg = args[i].as_str();
        let next = |idx: &mut usize| -> Option<String> {
            if *idx + 1 < args.len() {
                *idx += 1;
                Some(args[*idx].clone())
            } else {
                None
            }
        };

        match arg {
            "--title" if i + 1 < args.len() => opts.title = next(&mut i),
            "--app-id" if i + 1 < args.len() => opts.app_id = next(&mut i),
            "--width" if i + 1 < args.len() => {
                opts.init_width = next(&mut i).and_then(|s| s.parse().ok()).unwrap_or(0);
            }
            "--height" if i + 1 < args.len() => {
                opts.init_height = next(&mut i).and_then(|s| s.parse().ok()).unwrap_or(0);
            }
            "--borderless" => opts.borderless = true,
            "--always-on-top" => opts.always_on_top = true,
            "--fullscreen" => opts.fullscreen = true,
            "--opacity" if i + 1 < args.len() => {
                let val = next(&mut i).unwrap_or_default();
                let Ok(op) = val.parse::<f64>() else {
                    eprintln!(
                        "onix-ios-window: invalid --opacity '{val}' (must be in (0.0, 1.0])"
                    );
                    return ParseOutcome::Err(2);
                };
                if !(op.is_finite() && op > 0.0 && op <= 1.0) {
                    eprintln!(
                        "onix-ios-window: invalid --opacity '{val}' (must be in (0.0, 1.0])"
                    );
                    return ParseOutcome::Err(2);
                }
                opts.has_opacity = true;
                opts.opacity = op;
            }
            "--socket" if i + 1 < args.len() => opts.socket_path = next(&mut i),
            "--sfbr-ring" if i + 1 < args.len() => opts.sfbr_ring_path = next(&mut i),
            "--sfbr-ring-inner" if i + 1 < args.len() => opts.sfbr_ring_inner_path = next(&mut i),
            "--duo-auto-fold" => opts.duo_auto_fold = true,
            "--no-duo-auto-fold" => opts.duo_auto_fold = false,
            "--hid-sock" if i + 1 < args.len() => opts.hid_sock_path = next(&mut i),
            "--display-ctl-sock" if i + 1 < args.len() => opts.display_ctl_sock = next(&mut i),
            "--display-id" if i + 1 < args.len() => {
                let val = next(&mut i).unwrap_or_default();
                let Ok(did) = val.parse::<i32>() else {
                    eprintln!(
                        "onix-ios-window: invalid --display-id '{val}' (expected 0..{MAX_DISPLAY_ID})"
                    );
                    return ParseOutcome::Err(2);
                };
                if !(0..=MAX_DISPLAY_ID).contains(&did) {
                    eprintln!(
                        "onix-ios-window: invalid --display-id '{val}' (expected 0..{MAX_DISPLAY_ID})"
                    );
                    return ParseOutcome::Err(2);
                }
                opts.display_id = did;
            }
            "--resize-debounce-ms" if i + 1 < args.len() => {
                let val = next(&mut i).unwrap_or_default();
                let Ok(ms) = val.parse::<i32>() else {
                    eprintln!("onix-ios-window: invalid --resize-debounce-ms '{val}'");
                    return ParseOutcome::Err(2);
                };
                if !(0..=10000).contains(&ms) {
                    eprintln!("onix-ios-window: invalid --resize-debounce-ms '{val}'");
                    return ParseOutcome::Err(2);
                }
                opts.resize_debounce_ms = ms;
            }
            "--resize-test" | "--headless-resize-test" if i + 1 < args.len() => {
                let spec = next(&mut i).unwrap_or_default();
                let Some(parsed) = parse_resize_test_spec(&spec) else {
                    eprintln!(
                        "onix-ios-window: invalid {arg} '{spec}' (expected WxH[@SCALE])"
                    );
                    return ParseOutcome::Err(2);
                };
                opts.headless_resize = Some(parsed);
            }
            "--crop" if i + 1 < args.len() => {
                let spec = next(&mut i).unwrap_or_default();
                let Some(rect) = parse_crop_trimmed(&spec) else {
                    eprintln!("onix-ios-window: invalid --crop '{spec}' (expected X,Y,W,H)");
                    return ParseOutcome::Err(2);
                };
                opts.crop = Some(rect);
            }
            "--trim-chrome" => opts.trim_chrome = true,
            "--trim-top-pct" if i + 1 < args.len() => {
                let val = next(&mut i).unwrap_or_default();
                let Ok(pct) = val.parse::<f64>() else {
                    eprintln!(
                        "onix-ios-window: invalid --trim-top-pct '{val}' (must be in [0, 100))"
                    );
                    return ParseOutcome::Err(2);
                };
                if !pct.is_finite() || !(0.0..100.0).contains(&pct) {
                    eprintln!(
                        "onix-ios-window: invalid --trim-top-pct '{val}' (must be in [0, 100))"
                    );
                    return ParseOutcome::Err(2);
                }
                opts.trim_top_pct = Some(pct);
            }
            "--trim-bottom-pct" if i + 1 < args.len() => {
                let val = next(&mut i).unwrap_or_default();
                let Ok(pct) = val.parse::<f64>() else {
                    eprintln!(
                        "onix-ios-window: invalid --trim-bottom-pct '{val}' (must be in [0, 100))"
                    );
                    return ParseOutcome::Err(2);
                };
                if !pct.is_finite() || !(0.0..100.0).contains(&pct) {
                    eprintln!(
                        "onix-ios-window: invalid --trim-bottom-pct '{val}' (must be in [0, 100))"
                    );
                    return ParseOutcome::Err(2);
                }
                opts.trim_bottom_pct = Some(pct);
            }
            "--rotate" if i + 1 < args.len() => {
                let val = next(&mut i).unwrap_or_default();
                let Ok(deg) = val.parse::<i32>() else {
                    eprintln!(
                        "onix-ios-window: invalid --rotate '{val}' (must be 0, 90, 180, or 270)"
                    );
                    return ParseOutcome::Err(2);
                };
                if !matches!(deg, 0 | 90 | 180 | 270) {
                    eprintln!(
                        "onix-ios-window: invalid --rotate '{val}' (must be 0, 90, 180, or 270)"
                    );
                    return ParseOutcome::Err(2);
                }
                opts.rotate_deg = Some(deg);
            }
            "--landscape" => opts.landscape = true,
            "--ctrl-as-cmd" => {
                opts.ctrl_as_cmd_set = true;
                opts.ctrl_as_cmd = true;
            }
            "--no-ctrl-as-cmd" => {
                opts.ctrl_as_cmd_set = true;
                opts.ctrl_as_cmd = false;
            }
            "--input-mode" if i + 1 < args.len() => {
                let val = next(&mut i).unwrap_or_default();
                let Some(mode) = InputMode::parse(&val) else {
                    eprintln!(
                        "onix-ios-window: invalid --input-mode '{val}' (expected auto, pointer, or touch)"
                    );
                    return ParseOutcome::Err(2);
                };
                opts.input_mode = mode;
            }
            "--hwkb" => opts.hwkb = Some(true),
            "--no-hwkb" => opts.hwkb = Some(false),
            "--hide-host-cursor" => opts.hide_host_cursor = Some(true),
            "--show-host-cursor" => opts.hide_host_cursor = Some(false),
            "--gamepad" => opts.gamepad = Some(true),
            "--no-gamepad" => opts.gamepad = Some(false),
            "--splash-icon" if i + 1 < args.len() => opts.splash_icon_path = next(&mut i),
            "--splash-text" if i + 1 < args.len() => opts.splash_text = next(&mut i),
            "--auto-orientation" => opts.auto_orientation = true,
            "--no-auto-orientation" => opts.auto_orientation = false,
            "--fps" if i + 1 < args.len() => {
                let val = next(&mut i).unwrap_or_default();
                let Ok(f) = val.parse::<i32>() else {
                    eprintln!("onix-ios-window: --fps requires a positive integer");
                    return ParseOutcome::Err(2);
                };
                if f <= 0 {
                    eprintln!("onix-ios-window: --fps requires a positive integer");
                    return ParseOutcome::Err(2);
                }
                opts.fps = f.min(240);
            }
            "--on-drop-cmd" if i + 1 < args.len() => opts.on_drop_cmd = next(&mut i),
            "--on-screenshot-cmd" if i + 1 < args.len() => opts.on_screenshot_cmd = next(&mut i),
            "--on-palette-cmd" if i + 1 < args.len() => opts.on_palette_cmd = next(&mut i),
            "--save-screenshot" if i + 1 < args.len() => opts.save_screenshot_path = next(&mut i),
            "--headless-verify" if i + 1 < args.len() => {
                let val = next(&mut i).unwrap_or_default();
                let Ok(n) = val.parse::<i32>() else {
                    eprintln!("onix-ios-window: --headless-verify requires N > 0");
                    return ParseOutcome::Err(2);
                };
                if n <= 0 {
                    eprintln!("onix-ios-window: --headless-verify requires N > 0");
                    return ParseOutcome::Err(2);
                }
                opts.headless_verify_n = n;
            }
            "--summary-file" if i + 1 < args.len() => opts.summary_file = next(&mut i),
            "--verbose" => opts.verbose = true,
            "-h" | "--help" => return ParseOutcome::Help,
            other => {
                eprintln!("onix-ios-window: unknown option: {other}");
                print_usage(std::io::stderr());
                return ParseOutcome::Err(2);
            }
        }
        i += 1;
    }

    if opts.sfbr_ring_path.is_some() && opts.socket_path.is_some() {
        eprintln!("onix-ios-window: --sfbr-ring and --socket are mutually exclusive");
        return ParseOutcome::Err(2);
    }

    if !opts.ctrl_as_cmd_set {
        opts.ctrl_as_cmd = opts.sfbr_ring_path.is_some();
    }

    if opts.init_width <= 0 {
        opts.init_width = 430;
    }
    if opts.init_height <= 0 {
        opts.init_height = 932;
    }

    ParseOutcome::Ok(Box::new(opts))
}

/// Splits a hook command string into argv tokens respecting single/double quotes
/// and backslash escapes without invoking a shell (prevents shell injection).
#[must_use]
pub fn tokenize_hook_cmd(cmd: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let bytes = cmd.as_bytes();
    let mut i = 0usize;

    while i < bytes.len() && tokens.len() < 61 {
        while i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b'\n' | b'\r') {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }

        let mut tok = Vec::new();
        let mut quote: Option<u8> = None;
        while i < bytes.len() {
            let b = bytes[i];
            if let Some(q) = quote {
                if b == q {
                    quote = None;
                    i += 1;
                } else if q == b'"' && b == b'\\' && i + 1 < bytes.len() {
                    i += 1;
                    tok.push(bytes[i]);
                    i += 1;
                } else {
                    tok.push(b);
                    i += 1;
                }
            } else if matches!(b, b' ' | b'\t' | b'\n' | b'\r') {
                break;
            } else if b == b'\'' || b == b'"' {
                quote = Some(b);
                i += 1;
            } else if b == b'\\' && i + 1 < bytes.len() {
                i += 1;
                tok.push(bytes[i]);
                i += 1;
            } else {
                tok.push(b);
                i += 1;
            }
        }
        tokens.push(String::from_utf8_lossy(&tok).into_owned());
    }

    tokens
}

/// Spawns a hook command safely via `execvp` (`Command::new`) without a shell,
/// appending `arg_opt` as a single final argv entry, and reaps it asynchronously.
pub fn spawn_hook_cmd(cmd: &str, arg_opt: Option<&str>, label: &str, verbose: bool) {
    let tokens = tokenize_hook_cmd(cmd);
    if tokens.is_empty() {
        return;
    }

    if verbose {
        if let Some(a) = arg_opt {
            eprintln!(
                "onix-ios-window: spawning {label} command '{}' for '{a}'",
                tokens[0]
            );
        } else {
            eprintln!("onix-ios-window: spawning {label} command '{}'", tokens[0]);
        }
    }

    let mut proc_cmd = Command::new(&tokens[0]);
    if tokens.len() > 1 {
        proc_cmd.args(&tokens[1..]);
    }
    if let Some(a) = arg_opt {
        proc_cmd.arg(a);
    }
    proc_cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    match proc_cmd.spawn() {
        Ok(mut child) => {
            // Detach a tiny reaper so long-lived GUI sessions never accumulate zombies.
            let _ = std::thread::Builder::new()
                .name("hook-reaper".to_string())
                .spawn(move || {
                    let _ = child.wait();
                });
        }
        Err(e) if verbose => {
            eprintln!(
                "onix-ios-window: failed to spawn {label} command '{}': {e}",
                tokens[0]
            );
        }
        Err(_) => {}
    }
}
