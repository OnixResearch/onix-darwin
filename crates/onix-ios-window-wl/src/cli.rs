// SPDX-License-Identifier: Apache-2.0

//! CLI options, `--help` text, and compiled Wayland protocol manifest for
//! `onix-ios-window-wl`.

use std::env;
use std::io::Write;
use std::path::Path;

use onix_darwin_core::image::parse_curtain_bg;
use onix_darwin_core::proto::parse_resize_test_spec;
use onix_darwin_core::sfbr::{CropRect, SfbrCropOpts, parse_crop_spec};
use onix_darwin_core::simhid::{DecorationMode, InputMode};
use onix_darwin_core::{DEFAULT_RESIZE_DEBOUNCE_MS, MAX_DISPLAY_ID};
use wayland_client::Proxy;
use wayland_protocols::wp::cursor_shape::v1::client::wp_cursor_shape_manager_v1::WpCursorShapeManagerV1;
use wayland_protocols::wp::fractional_scale::v1::client::wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1;
use wayland_protocols::wp::linux_dmabuf::zv1::client::zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1;
use wayland_protocols::wp::pointer_gestures::zv1::client::zwp_pointer_gestures_v1::ZwpPointerGesturesV1;
use wayland_protocols::wp::primary_selection::zv1::client::zwp_primary_selection_device_manager_v1::ZwpPrimarySelectionDeviceManagerV1;
use wayland_protocols::wp::text_input::zv3::client::zwp_text_input_manager_v3::ZwpTextInputManagerV3;
use wayland_protocols::wp::viewporter::client::wp_viewporter::WpViewporter;
use wayland_protocols::xdg::activation::v1::client::xdg_activation_v1::XdgActivationV1;
use wayland_protocols::xdg::decoration::zv1::client::zxdg_decoration_manager_v1::ZxdgDecorationManagerV1;
use wayland_protocols::xdg::shell::client::xdg_wm_base::XdgWmBase;
use wayland_protocols::xdg::toplevel_icon::v1::client::xdg_toplevel_icon_manager_v1::XdgToplevelIconManagerV1;

/// Compile-time verified manifest of all 11 Wayland extension protocols wired
/// into `onix-ios-window-wl`.
#[must_use]
pub fn compiled_protocols() -> Vec<&'static str> {
    let checks: [(&'static str, &'static str); 11] = [
        ("xdg-shell", XdgWmBase::interface().name),
        ("wp-fractional-scale-v1", WpFractionalScaleManagerV1::interface().name),
        ("wp-viewporter", WpViewporter::interface().name),
        ("zwp-linux-dmabuf-v1", ZwpLinuxDmabufV1::interface().name),
        ("zwp-text-input-v3", ZwpTextInputManagerV3::interface().name),
        ("xdg-toplevel-icon-v1", XdgToplevelIconManagerV1::interface().name),
        ("zxdg-decoration-manager-v1", ZxdgDecorationManagerV1::interface().name),
        ("wp-cursor-shape-v1", WpCursorShapeManagerV1::interface().name),
        ("xdg-activation-v1", XdgActivationV1::interface().name),
        ("zwp-primary-selection-v1", ZwpPrimarySelectionDeviceManagerV1::interface().name),
        ("zwp-pointer-gestures-v1", ZwpPointerGesturesV1::interface().name),
    ];
    checks
        .into_iter()
        .filter(|(_, iface)| !iface.is_empty())
        .map(|(name, _)| name)
        .collect()
}

#[derive(Debug, Clone)]
pub struct CliOpts {
    pub title: Option<String>,
    pub app_id: Option<String>,
    pub app_bundle_id: Option<String>,
    pub resolved_app_id: String,
    pub frontmost_file: Option<String>,
    pub curtain_r: u8,
    pub curtain_g: u8,
    pub curtain_b: u8,
    pub curtain_bg_hex: String,
    pub auto_close_on_exit: bool,
    pub auto_close_on_exit_set: bool,
    pub icon_file: Option<String>,
    pub decoration_mode: DecorationMode,
    pub decoration_mode_set: bool,
    pub activation_token: Option<String>,
    pub native_cursor_shape: bool,
    pub native_cursor_shape_set: bool,
    pub drop_dir: Option<String>,
    pub primary_selection: bool,
    pub primary_selection_set: bool,
    pub seamless: bool,
    pub headless_seamless_test: bool,
    pub socket_path: Option<String>,
    pub sfbr_ring_path: Option<String>,
    pub sfbr_ring_inner_path: Option<String>,
    pub hid_sock_path: Option<String>,
    pub display_ctl_sock: Option<String>,
    pub display_id: i32,
    pub resize_debounce_ms: i32,
    pub headless_resize: Option<(u32, u32, f64)>,
    pub duo_auto_fold: bool,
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
    pub opacity: Option<f64>,
    pub crop: Option<CropRect>,
    pub trim_chrome: bool,
    pub trim_top_pct: Option<f64>,
    pub trim_bottom_pct: Option<f64>,
    pub rotate_deg: Option<i32>,
    pub landscape: bool,
    pub stretch: bool,
    pub ctrl_as_cmd_set: bool,
    pub ctrl_as_cmd: bool,
    pub input_mode: InputMode,
    pub hwkb: Option<bool>,
    pub hide_host_cursor: Option<bool>,
    pub gamepad: Option<bool>,
    pub auto_orientation: bool,
    pub min_display_scale: f64,
    pub verbose: bool,
}

impl Default for CliOpts {
    fn default() -> Self {
        Self {
            title: None,
            app_id: None,
            app_bundle_id: None,
            resolved_app_id: String::new(),
            frontmost_file: None,
            curtain_r: 0x1E,
            curtain_g: 0x1E,
            curtain_b: 0x2E,
            curtain_bg_hex: "1e1e2e".to_string(),
            auto_close_on_exit: false,
            auto_close_on_exit_set: false,
            icon_file: None,
            decoration_mode: DecorationMode::Ssd,
            decoration_mode_set: false,
            activation_token: None,
            native_cursor_shape: true,
            native_cursor_shape_set: false,
            drop_dir: None,
            primary_selection: true,
            primary_selection_set: false,
            seamless: false,
            headless_seamless_test: false,
            socket_path: None,
            sfbr_ring_path: None,
            sfbr_ring_inner_path: None,
            hid_sock_path: None,
            display_ctl_sock: None,
            display_id: 0,
            resize_debounce_ms: DEFAULT_RESIZE_DEBOUNCE_MS,
            headless_resize: None,
            duo_auto_fold: false,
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
            opacity: None,
            crop: None,
            trim_chrome: false,
            trim_top_pct: None,
            trim_bottom_pct: None,
            rotate_deg: None,
            landscape: false,
            stretch: false,
            ctrl_as_cmd_set: false,
            ctrl_as_cmd: false,
            input_mode: InputMode::Auto,
            hwkb: None,
            hide_host_cursor: None,
            gamepad: None,
            auto_orientation: false,
            min_display_scale: 0.0,
            verbose: false,
        }
    }
}

impl CliOpts {
    #[must_use]
    pub fn resolve_icon_path(&self) -> Option<&Path> {
        if let Some(ref p) = self.icon_file
            && !p.is_empty()
        {
            return Some(Path::new(p));
        }
        if let Some(ref p) = self.splash_icon_path
            && !p.is_empty()
        {
            return Some(Path::new(p));
        }
        None
    }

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
    pub fn sfbr_crop_opts(&self, dynamic_landscape_270: bool) -> SfbrCropOpts {
        SfbrCropOpts {
            crop: self.crop,
            trim_chrome: self.trim_chrome,
            trim_top_pct: self.trim_top_pct,
            trim_bottom_pct: self.trim_bottom_pct,
            rotate_deg: self.rotate_deg,
            landscape: self.landscape,
            dynamic_landscape_270,
            has_display_ctl: self.display_ctl_sock.is_some(),
            min_display_scale: self.min_display_scale,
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
            "Usage: onix-ios-window-wl [OPTIONS]\n\n",
            "Pure native Wayland GPU DMA-BUF + Fractional HiDPI + Text-Input v3 + Seamless Shell\n",
            "per-app window client for onix-ios-window-v1 streams and direct SFBR v3 rings (zero SDL2).\n\n",
            "Options:\n",
            "  --title <TITLE>           Window title (default: \"OnixOS iOS Window\")\n",
            "  --app-id <APP_ID>         Explicit Wayland xdg_toplevel app_id override\n",
            "  --app-bundle-id <BID>     Target iOS bundle ID (sets default app_id=dev.onixos.ios.<BID>)\n",
            "  --frontmost-file <PATH>   Poll frontmost bundle ID for App-Only Curtain & auto-close\n",
            "  --curtain-bg <RRGGBB>     Desktop-themed curtain background color (default: 1e1e2e)\n",
            "  --auto-close-on-exit      Cleanly close window if target app exits to SpringBoard (>500ms)\n",
            "  --no-auto-close-on-exit   Keep window open when returning to SpringBoard\n",
            "  --icon-file <PATH>        App icon (PPM P6, PAM P7, ONIXRGBA) for xdg-toplevel-icon-v1 & curtain\n",
            "  --decoration <ssd|csd|auto> Window decoration preference via zxdg-decoration-manager-v1 (default: ssd)\n",
            "  --activation-token <TOK>  Wayland xdg-activation-v1 token (default: $XDG_ACTIVATION_TOKEN)\n",
            "  --native-cursor-shape     Use wp-cursor-shape-v1 native Linux cursors when host cursor is shown (default)\n",
            "  --no-native-cursor-shape  Disable wp-cursor-shape-v1 cursor shape requests\n",
            "  --drop-dir <DIR>          Stage Wayland DnD dropped payloads (URIs/text/PNG) into DIR\n",
            "  --primary-selection       Enable zwp-primary-selection-v1 middle-click paste (default)\n",
            "  --no-primary-selection    Disable zwp-primary-selection-v1 middle-click paste\n",
            "  --seamless                Preset: --trim-chrome --decoration ssd --auto-close-on-exit\n",
            "                            --native-cursor-shape --primary-selection\n",
            "  --headless-seamless-test  Deterministic headless verification of seamless curtain, auto-close,\n",
            "                            suspended zero-CPU idle, icon loader, and all 11 Wayland protocols\n",
            "  --width <PX>              Initial logical window width (default: 430)\n",
            "  --height <PX>             Initial logical window height (default: 932)\n",
            "  --borderless              Borderless mode hint\n",
            "  --always-on-top           Always-on-top mode hint\n",
            "  --fullscreen              Start fullscreen via xdg_toplevel_set_fullscreen\n",
            "  --opacity <0.1..1.0>      Window opacity in (0.0, 1.0] (default: 1.0)\n",
            "  --socket <PATH>           Connect to AF_UNIX stream socket (supports SCM_RIGHTS DMA-BUF)\n",
            "  --sfbr-ring <PATH>        Direct zero-copy mmap of SFBR v3 shared-memory ring\n",
            "  --sfbr-ring-inner <PATH>  Second SFBR v3 ring for iPhone Duo inner unfolded display\n",
            "  --duo-auto-fold           Auto-fold/unfold iPhone Duo & hot-swap outer/inner SFBR rings on resize\n",
            "  --no-duo-auto-fold        Disable iPhone Duo auto-fold (default)\n",
            "  --hid-sock <PATH>         Connect directly to simhid.sock in --sfbr-ring mode\n",
            "  --display-ctl-sock <PATH> Unix socket for live onix-ios-display-ctl resize (default: $ONIX_IOS_DISPLAY_CTL_SOCK)\n",
            "  --display-id <N>          Virtual display ID 0..7 (default: 0; >1 routes simhid with @N and derives -N.ring)\n",
            "  --min-display-scale <F>   Minimum backing scale sent to display-ctl (e.g. 2.0 for Retina Display 0)\n",
            "  --resize-debounce-ms <MS> Debounce window for live configure resizes in ms (default: 75)\n",
            "  --headless-resize-test <WxH@SCALE>  Deterministic headless resize test (e.g. 1280x800@2)\n",
            "  --crop <X,Y,W,H>          Crop rectangle on source SFBR frame\n",
            "  --trim-chrome             Aspect-aware iOS/iPadOS status bar & home indicator trim\n",
            "  --trim-top-pct <F>        Override top chrome trim percentage [0..100)\n",
            "  --trim-bottom-pct <F>     Override bottom chrome trim percentage [0..100)\n",
            "  --rotate <0|90|180|270>   Clockwise display rotation with inverse input remap\n",
            "  --landscape               Alias for --rotate 90 when source frame is portrait\n",
            "  --stretch                 Stretch frame to fill window (disables default aspect-preserving fit)\n",
            "  --no-stretch              Preserve aspect ratio with backdrop padding & exact input remap (default)\n",
            "  --ctrl-as-cmd             Map Linux Ctrl -> macOS/iOS Cmd (default ON in --sfbr-ring)\n",
            "  --no-ctrl-as-cmd          Keep Linux Ctrl mapped to USB HID Control (224/228)\n",
            "  --input-mode <MODE>       Direct input mode: auto, pointer, or touch (default: auto)\n",
            "  --hwkb / --no-hwkb        Enable/disable hwkb connect on simhid.sock\n",
            "  --hide-host-cursor        Hide Linux host cursor via wl_pointer_set_cursor(NULL)\n",
            "  --show-host-cursor        Keep Linux host cursor visible inside window\n",
            "  --gamepad / --no-gamepad  Compatibility flag forwarded by onix-ios-launch\n",
            "  --splash-icon <PATH>      Fallback icon file (PPM P6, PAM P7, ONIXRGBA)\n",
            "  --splash-text <TEXT>      Compatibility flag forwarded by onix-ios-launch\n",
            "  --auto-orientation        Sync guest orientation when window crosses square aspect\n",
            "  --no-auto-orientation     Disable automatic resize orientation sync (default)\n",
            "  --fps <N>                 Target poll FPS in --sfbr-ring mode (default: 60)\n",
            "  --on-drop-cmd <CMD>       Command invoked with Wayland DnD dropped file path\n",
            "  --on-screenshot-cmd <CMD> Command invoked with saved PNG path\n",
            "  --on-palette-cmd <CMD>    Command invoked on Ctrl+Shift+P\n",
            "  --save-screenshot <PATH>  Save last decoded frame as RGBA PNG to PATH\n",
            "  --headless-verify <N>     Decode N frames without compositor, emit JSON summary\n",
            "  --summary-file <PATH>     Write headless verification JSON summary to PATH ('-' for stdout)\n",
            "  --verbose                 Log Wayland protocol & frame diagnostics to stderr\n",
            "  -h, --help                Show this help\n",
        )
    );
}

#[must_use]
pub fn parse_args(args: &[String]) -> ParseOutcome {
    let mut opts = CliOpts::default();
    if let Ok(v) = env::var("ONIX_IOS_DISPLAY_CTL_SOCK")
        && !v.is_empty()
    {
        opts.display_ctl_sock = Some(v);
    }
    if let Ok(v) = env::var("XDG_ACTIVATION_TOKEN")
        && !v.is_empty()
    {
        opts.activation_token = Some(v);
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
            "--app-bundle-id" if i + 1 < args.len() => opts.app_bundle_id = next(&mut i),
            "--frontmost-file" if i + 1 < args.len() => opts.frontmost_file = next(&mut i),
            "--curtain-bg" if i + 1 < args.len() => {
                let val = next(&mut i).unwrap_or_default();
                let Some((r, g, b, norm)) = parse_curtain_bg(&val) else {
                    eprintln!("onix-ios-window-wl: invalid --curtain-bg '{val}' (expected RRGGBB)");
                    return ParseOutcome::Err(2);
                };
                opts.curtain_r = r;
                opts.curtain_g = g;
                opts.curtain_b = b;
                opts.curtain_bg_hex = norm;
            }
            "--auto-close-on-exit" => {
                opts.auto_close_on_exit = true;
                opts.auto_close_on_exit_set = true;
            }
            "--no-auto-close-on-exit" => {
                opts.auto_close_on_exit = false;
                opts.auto_close_on_exit_set = true;
            }
            "--icon-file" if i + 1 < args.len() => opts.icon_file = next(&mut i),
            "--decoration" if i + 1 < args.len() => {
                let val = next(&mut i).unwrap_or_default();
                let Some(mode) = DecorationMode::parse(&val) else {
                    eprintln!(
                        "onix-ios-window-wl: invalid --decoration '{val}' (expected ssd|csd|auto)"
                    );
                    return ParseOutcome::Err(2);
                };
                opts.decoration_mode = mode;
                opts.decoration_mode_set = true;
            }
            "--activation-token" if i + 1 < args.len() => opts.activation_token = next(&mut i),
            "--native-cursor-shape" => {
                opts.native_cursor_shape = true;
                opts.native_cursor_shape_set = true;
            }
            "--no-native-cursor-shape" => {
                opts.native_cursor_shape = false;
                opts.native_cursor_shape_set = true;
            }
            "--drop-dir" if i + 1 < args.len() => opts.drop_dir = next(&mut i),
            "--primary-selection" => {
                opts.primary_selection = true;
                opts.primary_selection_set = true;
            }
            "--no-primary-selection" => {
                opts.primary_selection = false;
                opts.primary_selection_set = true;
            }
            "--seamless" => {
                opts.seamless = true;
                opts.trim_chrome = true;
                if !opts.decoration_mode_set {
                    opts.decoration_mode = DecorationMode::Ssd;
                }
                if !opts.auto_close_on_exit_set {
                    opts.auto_close_on_exit = true;
                }
                if !opts.native_cursor_shape_set {
                    opts.native_cursor_shape = true;
                }
                if !opts.primary_selection_set {
                    opts.primary_selection = true;
                }
            }
            "--headless-seamless-test" => opts.headless_seamless_test = true,
            "--width" if i + 1 < args.len() => {
                opts.init_width = next(&mut i)
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0);
            }
            "--height" if i + 1 < args.len() => {
                opts.init_height = next(&mut i)
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0);
            }
            "--borderless" => opts.borderless = true,
            "--always-on-top" => opts.always_on_top = true,
            "--fullscreen" => opts.fullscreen = true,
            "--opacity" if i + 1 < args.len() => {
                let val = next(&mut i).unwrap_or_default();
                let Ok(op) = val.parse::<f64>() else {
                    eprintln!("onix-ios-window-wl: invalid --opacity '{val}'");
                    return ParseOutcome::Err(2);
                };
                if !(op > 0.0 && op <= 1.0) {
                    eprintln!("onix-ios-window-wl: invalid --opacity '{val}'");
                    return ParseOutcome::Err(2);
                }
                opts.opacity = Some(op);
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
                        "onix-ios-window-wl: invalid --display-id '{val}' (expected 0..{MAX_DISPLAY_ID})"
                    );
                    return ParseOutcome::Err(2);
                };
                if !(0..=MAX_DISPLAY_ID).contains(&did) {
                    eprintln!(
                        "onix-ios-window-wl: invalid --display-id '{val}' (expected 0..{MAX_DISPLAY_ID})"
                    );
                    return ParseOutcome::Err(2);
                }
                opts.display_id = did;
            }
            "--min-display-scale" if i + 1 < args.len() => {
                let val = next(&mut i).unwrap_or_default();
                let Ok(ms) = val.parse::<f64>() else {
                    eprintln!(
                        "onix-ios-window-wl: invalid --min-display-scale '{val}' (expected 0..4)"
                    );
                    return ParseOutcome::Err(2);
                };
                if !(0.0..=4.0).contains(&ms) {
                    eprintln!(
                        "onix-ios-window-wl: invalid --min-display-scale '{val}' (expected 0..4)"
                    );
                    return ParseOutcome::Err(2);
                }
                opts.min_display_scale = ms;
            }
            "--resize-debounce-ms" if i + 1 < args.len() => {
                let val = next(&mut i).unwrap_or_default();
                let Ok(ms) = val.parse::<i32>() else {
                    eprintln!("onix-ios-window-wl: invalid --resize-debounce-ms '{val}'");
                    return ParseOutcome::Err(2);
                };
                if !(0..=10000).contains(&ms) {
                    eprintln!("onix-ios-window-wl: invalid --resize-debounce-ms '{val}'");
                    return ParseOutcome::Err(2);
                }
                opts.resize_debounce_ms = ms;
            }
            "--headless-resize-test" if i + 1 < args.len() => {
                let spec = next(&mut i).unwrap_or_default();
                let Some(parsed) = parse_resize_test_spec(&spec) else {
                    eprintln!(
                        "onix-ios-window-wl: invalid --headless-resize-test '{spec}' (expected WxH[@SCALE])"
                    );
                    return ParseOutcome::Err(2);
                };
                opts.headless_resize = Some(parsed);
            }
            "--crop" if i + 1 < args.len() => {
                let spec = next(&mut i).unwrap_or_default();
                let Some(rect) = parse_crop_spec(&spec) else {
                    eprintln!("onix-ios-window-wl: invalid --crop '{spec}'");
                    return ParseOutcome::Err(2);
                };
                opts.crop = Some(rect);
            }
            "--trim-chrome" => opts.trim_chrome = true,
            "--trim-top-pct" if i + 1 < args.len() => {
                let val = next(&mut i).unwrap_or_default();
                let Ok(pct) = val.parse::<f64>() else {
                    eprintln!("onix-ios-window-wl: invalid --trim-top-pct '{val}'");
                    return ParseOutcome::Err(2);
                };
                if !(0.0..100.0).contains(&pct) {
                    eprintln!("onix-ios-window-wl: invalid --trim-top-pct '{val}'");
                    return ParseOutcome::Err(2);
                }
                opts.trim_top_pct = Some(pct);
            }
            "--trim-bottom-pct" if i + 1 < args.len() => {
                let val = next(&mut i).unwrap_or_default();
                let Ok(pct) = val.parse::<f64>() else {
                    eprintln!("onix-ios-window-wl: invalid --trim-bottom-pct '{val}'");
                    return ParseOutcome::Err(2);
                };
                if !(0.0..100.0).contains(&pct) {
                    eprintln!("onix-ios-window-wl: invalid --trim-bottom-pct '{val}'");
                    return ParseOutcome::Err(2);
                }
                opts.trim_bottom_pct = Some(pct);
            }
            "--rotate" if i + 1 < args.len() => {
                let val = next(&mut i).unwrap_or_default();
                let Ok(deg) = val.parse::<i32>() else {
                    eprintln!("onix-ios-window-wl: invalid --rotate '{val}'");
                    return ParseOutcome::Err(2);
                };
                if !matches!(deg, 0 | 90 | 180 | 270) {
                    eprintln!("onix-ios-window-wl: invalid --rotate '{val}'");
                    return ParseOutcome::Err(2);
                }
                opts.rotate_deg = Some(deg);
            }
            "--landscape" => opts.landscape = true,
            "--stretch" => opts.stretch = true,
            "--no-stretch" => opts.stretch = false,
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
                let Some(m) = InputMode::parse(&val) else {
                    eprintln!("onix-ios-window-wl: invalid --input-mode '{val}'");
                    return ParseOutcome::Err(2);
                };
                opts.input_mode = m;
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
                    eprintln!("onix-ios-window-wl: --fps requires a positive integer");
                    return ParseOutcome::Err(2);
                };
                if f <= 0 {
                    eprintln!("onix-ios-window-wl: --fps requires a positive integer");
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
                    eprintln!("onix-ios-window-wl: --headless-verify requires N > 0");
                    return ParseOutcome::Err(2);
                };
                if n <= 0 {
                    eprintln!("onix-ios-window-wl: --headless-verify requires N > 0");
                    return ParseOutcome::Err(2);
                }
                opts.headless_verify_n = n;
            }
            "--summary-file" if i + 1 < args.len() => opts.summary_file = next(&mut i),
            "--verbose" => opts.verbose = true,
            "-h" | "--help" => return ParseOutcome::Help,
            other => {
                eprintln!("onix-ios-window-wl: unknown option: {other}");
                print_usage(std::io::stderr());
                return ParseOutcome::Err(2);
            }
        }
        i += 1;
    }

    if opts.sfbr_ring_path.is_some() && opts.socket_path.is_some() {
        eprintln!("onix-ios-window-wl: --sfbr-ring and --socket are mutually exclusive");
        return ParseOutcome::Err(2);
    }

    if let Some(ref aid) = opts.app_id
        && !aid.is_empty()
    {
        opts.resolved_app_id = aid.clone();
    } else if let Some(ref bid) = opts.app_bundle_id
        && !bid.is_empty()
    {
        opts.resolved_app_id = format!("dev.onixos.ios.{bid}");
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
