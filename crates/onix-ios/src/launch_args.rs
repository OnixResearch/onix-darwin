// SPDX-License-Identifier: Apache-2.0

//! Launch argument parsing, backend/path resolution, stale reflow-shim detection,
//! and `--dry-run` / `--status` JSON emission for `onix-ios`.

use std::fs;
use std::path::Path;

use crate::audio::{resolve_audio_config, AudioConfig, AudioRequest};
use crate::common::{
    classify_open_arg, derive_isolated_device, derive_profile_device, print_usage_stderr,
    print_usage_stdout, require_arg, sanitize_desktop_id, validate_backend, validate_crop,
    validate_curtain_bg, validate_decoration, validate_input_mode, validate_opacity,
    validate_preset, validate_rotate, validate_uint, ExitError,
};
use crate::config::{
    env_nonempty, find_in_path, is_readable_file, raise_nofile_limit, resolve_data_root,
    resolve_home_dir, resolve_runtime_dir_and_export, resolve_tool_bin, resolve_xdg_data_home,
    EnvConfig,
};

pub use crate::launch_resolve::detect_display_reflow_active;

#[derive(Debug, Clone)]
pub struct LaunchState {
    pub backend_requested: String,
    pub resolved_backend: String,
    pub backend_resolver: String,
    pub remote_host: String,
    pub vphone_socket: String,
    pub qmp_sock: String,
    pub vphoned_vsock: String,
    pub vphoned_unix: String,
    pub wayland_native: bool,
    pub seamless: bool,
    pub audio_mode: String,
    pub decoration: String,
    pub curtain_bg: String,
    pub frontmost_file_explicit: String,
    pub seamless_frontmost_file: String,
    pub icon_file_source: String,
    pub drop_dir_explicit: String,
    pub drop_dir: String,
    pub activation_token: String,
    pub auto_close_on_exit_mode: String,
    pub auto_close_on_exit: bool,
    pub native_cursor_shape_mode: String,
    pub native_cursor_shape: bool,
    pub primary_selection_mode: String,
    pub primary_selection: bool,
    pub duo_auto_fold: bool,
    pub device: String,
    pub device_explicit: bool,
    pub dev_slug: String,
    pub dev_dir: String,
    pub profile: String,
    pub borderless: bool,
    pub always_on_top: bool,
    pub fullscreen: bool,
    pub opacity: Option<(f64, String)>,
    pub model: String,
    pub runtime_build: String,
    pub resolved_mode: String,
    pub serve_host: String,
    pub serve_port: String,
    pub kiosk_port: String,
    pub fps: u64,
    pub width: u64,
    pub height: u64,
    pub landscape: bool,
    pub rotate: u32,
    pub rotate_explicit: bool,
    pub direct_sfbr: bool,
    pub resolved_input_mode: String,
    pub hide_host_cursor: bool,
    pub gamepad: bool,
    pub dynamic_resize: bool,
    pub splash: bool,
    pub splash_icon_source: String,
    pub splash_text: String,
    pub hwkb: bool,
    pub auto_orientation: bool,
    pub stretch: bool,
    pub display_ctl_sock: String,
    pub simfb_ctrl_sock: String,
    pub live_reflow: bool,
    pub display_reflow_active: bool,
    pub min_display_scale: String,
    pub shared_dir: String,
    pub open_arg: String,
    pub open_arg_kind: String,
    pub open_arg_target: String,
    pub region_file: String,
    pub scene_id: String,
    pub daemon_acquired_device: String,
    pub ctrl_as_cmd: bool,
    pub clipboard_sync: bool,
    pub preset: String,
    pub wait_secs: u64,
    pub wait_home_visual: bool,
    pub app_wait_secs: u64,
    pub no_wait: bool,
    pub stop_only: bool,
    pub stop_on_exit: bool,
    pub terminate_on_exit: bool,
    pub status_only: bool,
    pub dry_run: bool,
    pub headless_verify: String,
    pub summary_file: String,
    pub title: String,
    pub app_bundle_id: String,
    pub app_id: String,
    pub open_url: String,
    pub install_path: String,
    pub uninstall_app: String,
    pub list_apps: bool,
    pub json_out: bool,
    pub isolated: bool,
    pub trim_chrome: bool,
    pub crop: String,
    pub kiosk_mode: String,
    pub data_root: String,
    pub runtime_dir: String,
    pub daemon_sock: String,
    pub ring_path: String,
    pub shm_ring: String,
    pub active_ring: String,
    pub hid_sock: String,
    pub win_sock: String,
    pub applesim_dir: String,
    pub frontmost_file: String,
    pub frontmost_req: String,
    pub reported_frontmost_file: String,
    pub has_device: bool,
    pub ring_live: bool,
    pub hid_live: bool,
    pub has_runtime: bool,
    pub first_runtime: String,
    pub hid_source: String,
    pub frontmost_current: String,
    pub window_client_name: String,
    pub qemu_sptm_available: bool,
    pub audio: AudioConfig,
}

pub enum ParseOutcome {
    Help,
    Ready(Box<LaunchState>),
}

pub fn parse_launch_args(cfg: &EnvConfig, args: &[String]) -> Result<ParseOutcome, ExitError> {
    let mut backend_requested = "auto".to_string();
    let mut remote_host = String::new();
    let mut vphone_socket = String::new();
    let mut qmp_sock = String::new();
    let mut vphoned_vsock = String::new();
    let mut vphoned_unix = String::new();
    let mut wayland_native = false;
    let mut wayland_native_explicit = false;
    let mut seamless_mode = "auto";
    let mut audio_mode = "auto".to_string();
    let mut decoration = String::new();
    let mut curtain_bg = String::new();
    let mut frontmost_file_explicit = String::new();
    let mut icon_file_explicit = String::new();
    let mut drop_dir_explicit = String::new();
    let mut activation_token = String::new();
    let mut auto_close_on_exit_mode = "auto".to_string();
    let mut native_cursor_shape_mode = "auto".to_string();
    let mut primary_selection_mode = "auto".to_string();
    let mut app_id_explicit = false;
    let mut duo_preset = false;
    let mut duo_auto_fold_mode = "auto";
    let mut device = "onix-ipad".to_string();
    let mut device_explicit = false;
    let mut profile = String::new();
    let mut borderless = false;
    let mut always_on_top = false;
    let mut fullscreen = false;
    let mut opacity: Option<(f64, String)> = None;
    let mut model = "iPad Pro 11-inch (M5)".to_string();
    let mut runtime_build = "24B8117".to_string();
    let mut mode = "auto".to_string();
    let mut serve_host = "0.0.0.0".to_string();
    let mut serve_port = "8080".to_string();
    let mut kiosk_port = "8085".to_string();
    let mut fps: u64 = 60;
    let mut width: u64 = 834;
    let mut height: u64 = 1100;
    let mut width_explicit = false;
    let mut height_explicit = false;
    let mut landscape = false;
    let mut rotate: u32 = 0;
    let mut rotate_explicit = false;
    let mut direct_sfbr = true;
    let mut input_mode = "auto".to_string();
    let mut hide_host_cursor_mode = "auto";
    let mut gamepad = true;
    let mut dynamic_resize = false;
    let mut splash_mode = "auto";
    let mut splash_icon_explicit = String::new();
    let mut splash_text_explicit = String::new();
    let mut hwkb_mode = "auto";
    let mut auto_orientation_mode = "auto";
    let mut stretch = false;
    let mut display_ctl_sock = String::new();
    let mut live_reflow_mode = "auto";
    let mut min_display_scale = String::new();
    let mut shared_dir = String::new();
    let mut shared_dir_disabled = false;
    let mut open_arg = String::new();
    let mut region_file = String::new();
    let mut scene_id = String::new();
    let mut ctrl_as_cmd = true;
    let mut clipboard_sync_mode = "auto";
    let mut preset = String::new();
    let mut wait_secs: u64 = 90;
    let mut wait_home_visual = false;
    let mut app_wait_secs: u64 = 20;
    let mut no_wait = false;
    let mut stop_only = false;
    let mut stop_on_exit = false;
    let mut terminate_on_exit = false;
    let mut status_only = false;
    let mut dry_run = false;
    let mut headless_verify = String::new();
    let mut summary_file = String::new();
    let mut title = String::new();
    let mut app_bundle_id = String::new();
    let mut app_id = String::new();
    let mut open_url = String::new();
    let mut install_path = String::new();
    let mut uninstall_app = String::new();
    let mut list_apps = false;
    let mut json_out = false;
    let mut isolated = false;
    let mut trim_chrome = false;
    let mut crop = String::new();
    let mut kiosk_mode = String::new();

    let mut i = 0;
    while i < args.len() {
        let rem = args.len() - i;
        let arg = args[i].as_str();
        match arg {
            "--backend" => {
                require_arg(arg, rem)?;
                validate_backend(&args[i + 1])?;
                backend_requested = args[i + 1].clone();
                i += 2;
            }
            "--remote-host" => {
                require_arg(arg, rem)?;
                if args[i + 1].is_empty() {
                    return Err(ExitError::new(2, "onix-ios: --remote-host cannot be empty"));
                }
                remote_host = args[i + 1].clone();
                i += 2;
            }
            "--vphone-socket" => {
                require_arg(arg, rem)?;
                vphone_socket = args[i + 1].clone();
                i += 2;
            }
            "--qmp-sock" => {
                require_arg(arg, rem)?;
                qmp_sock = args[i + 1].clone();
                i += 2;
            }
            "--vphoned-vsock" => {
                require_arg(arg, rem)?;
                vphoned_vsock = args[i + 1].clone();
                i += 2;
            }
            "--vphoned-unix" => {
                require_arg(arg, rem)?;
                vphoned_unix = args[i + 1].clone();
                i += 2;
            }
            "--wayland-native" => {
                wayland_native = true;
                wayland_native_explicit = true;
                i += 1;
            }
            "--no-wayland-native" => {
                wayland_native = false;
                wayland_native_explicit = true;
                i += 1;
            }
            "--seamless" => {
                seamless_mode = "on";
                i += 1;
            }
            "--no-seamless" => {
                seamless_mode = "off";
                i += 1;
            }
            "--audio" => {
                audio_mode = "on".to_string();
                i += 1;
            }
            "--no-audio" => {
                audio_mode = "off".to_string();
                i += 1;
            }
            "--decoration" => {
                require_arg(arg, rem)?;
                validate_decoration(&args[i + 1])?;
                decoration = args[i + 1].clone();
                i += 2;
            }
            "--curtain-bg" => {
                require_arg(arg, rem)?;
                curtain_bg = validate_curtain_bg(&args[i + 1])?;
                i += 2;
            }
            "--frontmost-file" => {
                require_arg(arg, rem)?;
                frontmost_file_explicit = args[i + 1].clone();
                i += 2;
            }
            "--icon-file" => {
                require_arg(arg, rem)?;
                icon_file_explicit = args[i + 1].clone();
                i += 2;
            }
            "--drop-dir" => {
                require_arg(arg, rem)?;
                drop_dir_explicit = args[i + 1].clone();
                i += 2;
            }
            "--activation-token" => {
                require_arg(arg, rem)?;
                activation_token = args[i + 1].clone();
                i += 2;
            }
            "--auto-close-on-exit" => {
                auto_close_on_exit_mode = "on".to_string();
                i += 1;
            }
            "--no-auto-close-on-exit" => {
                auto_close_on_exit_mode = "off".to_string();
                i += 1;
            }
            "--native-cursor-shape" => {
                native_cursor_shape_mode = "on".to_string();
                i += 1;
            }
            "--no-native-cursor-shape" => {
                native_cursor_shape_mode = "off".to_string();
                i += 1;
            }
            "--primary-selection" => {
                primary_selection_mode = "on".to_string();
                i += 1;
            }
            "--no-primary-selection" => {
                primary_selection_mode = "off".to_string();
                i += 1;
            }
            "--wayland" => {
                mode = "wayland".to_string();
                i += 1;
            }
            "--serve" => {
                mode = "serve".to_string();
                if rem >= 2 && !args[i + 1].is_empty() && args[i + 1].bytes().all(|b| b.is_ascii_digit()) {
                    serve_port = args[i + 1].clone();
                    i += 2;
                } else {
                    i += 1;
                }
            }
            "--serve-kiosk" => {
                mode = "serve-kiosk".to_string();
                if rem >= 2 && !args[i + 1].is_empty() && args[i + 1].bytes().all(|b| b.is_ascii_digit()) {
                    kiosk_port = args[i + 1].clone();
                    i += 2;
                } else {
                    i += 1;
                }
            }
            "--serve-host" => {
                require_arg(arg, rem)?;
                serve_host = args[i + 1].clone();
                i += 2;
            }
            "--device" => {
                require_arg(arg, rem)?;
                device = args[i + 1].clone();
                device_explicit = true;
                i += 2;
            }
            "--profile" => {
                require_arg(arg, rem)?;
                if args[i + 1].is_empty() {
                    return Err(ExitError::new(2, "onix-ios: --profile cannot be empty"));
                }
                profile = args[i + 1].clone();
                i += 2;
            }
            "--isolated" => {
                isolated = true;
                i += 1;
            }
            "--borderless" => {
                borderless = true;
                i += 1;
            }
            "--always-on-top" => {
                always_on_top = true;
                i += 1;
            }
            "--fullscreen" => {
                fullscreen = true;
                i += 1;
            }
            "--opacity" => {
                require_arg(arg, rem)?;
                opacity = Some(validate_opacity(&args[i + 1])?);
                i += 2;
            }
            "--model" => {
                require_arg(arg, rem)?;
                model = args[i + 1].clone();
                i += 2;
            }
            "--ipad" => {
                if !device_explicit {
                    device = "onix-ipad".to_string();
                }
                model = "iPad Pro 11-inch (M5)".to_string();
                if !width_explicit {
                    width = 834;
                }
                if !height_explicit {
                    height = 1100;
                }
                i += 1;
            }
            "--iphone" => {
                if !device_explicit {
                    device = "onix-iphone".to_string();
                }
                model = "iPhone 17 Pro".to_string();
                if !width_explicit {
                    width = 430;
                }
                if !height_explicit {
                    height = 932;
                }
                i += 1;
            }
            "--duo" => {
                if !device_explicit {
                    device = "onix-duo".to_string();
                }
                model = "iPhone Duo".to_string();
                duo_preset = true;
                if !width_explicit {
                    width = 466;
                }
                if !height_explicit {
                    height = 678;
                }
                i += 1;
            }
            "--duo-auto-fold" => {
                duo_auto_fold_mode = "on";
                i += 1;
            }
            "--no-duo-auto-fold" => {
                duo_auto_fold_mode = "off";
                i += 1;
            }
            "--landscape" => {
                landscape = true;
                if !rotate_explicit {
                    rotate = 90;
                }
                i += 1;
            }
            "--rotate" => {
                require_arg(arg, rem)?;
                rotate = validate_rotate(&args[i + 1])?;
                rotate_explicit = true;
                i += 2;
            }
            "--direct-sfbr" => {
                direct_sfbr = true;
                i += 1;
            }
            "--via-bridge" => {
                direct_sfbr = false;
                i += 1;
            }
            "--input-mode" => {
                require_arg(arg, rem)?;
                validate_input_mode(&args[i + 1])?;
                input_mode = args[i + 1].clone();
                i += 2;
            }
            "--hide-host-cursor" => {
                hide_host_cursor_mode = "on";
                i += 1;
            }
            "--show-host-cursor" => {
                hide_host_cursor_mode = "off";
                i += 1;
            }
            "--gamepad" => {
                gamepad = true;
                i += 1;
            }
            "--no-gamepad" => {
                gamepad = false;
                i += 1;
            }
            "--dynamic-resize" => {
                dynamic_resize = true;
                i += 1;
            }
            "--no-dynamic-resize" => {
                dynamic_resize = false;
                i += 1;
            }
            "--splash" => {
                splash_mode = "on";
                i += 1;
            }
            "--no-splash" => {
                splash_mode = "off";
                i += 1;
            }
            "--splash-icon" => {
                require_arg(arg, rem)?;
                splash_icon_explicit = args[i + 1].clone();
                i += 2;
            }
            "--splash-text" => {
                require_arg(arg, rem)?;
                splash_text_explicit = args[i + 1].clone();
                i += 2;
            }
            "--hwkb" => {
                hwkb_mode = "on";
                i += 1;
            }
            "--no-hwkb" => {
                hwkb_mode = "off";
                i += 1;
            }
            "--auto-orientation" => {
                auto_orientation_mode = "on";
                i += 1;
            }
            "--no-auto-orientation" => {
                auto_orientation_mode = "off";
                i += 1;
            }
            "--stretch" => {
                stretch = true;
                i += 1;
            }
            "--no-stretch" => {
                stretch = false;
                i += 1;
            }
            "--display-ctl-sock" => {
                require_arg(arg, rem)?;
                display_ctl_sock = args[i + 1].clone();
                i += 2;
            }
            "--live-reflow" => {
                live_reflow_mode = "on";
                i += 1;
            }
            "--no-live-reflow" => {
                live_reflow_mode = "off";
                i += 1;
            }
            "--min-display-scale" => {
                require_arg(arg, rem)?;
                min_display_scale = args[i + 1].clone();
                i += 2;
            }
            "--shared-dir" => {
                require_arg(arg, rem)?;
                shared_dir = args[i + 1].clone();
                shared_dir_disabled = false;
                i += 2;
            }
            "--no-shared-dir" => {
                shared_dir.clear();
                shared_dir_disabled = true;
                i += 1;
            }
            "--open-arg" => {
                if rem >= 2 && !args[i + 1].starts_with("--") {
                    open_arg = args[i + 1].clone();
                    i += 2;
                } else {
                    open_arg.clear();
                    i += 1;
                }
            }
            "--region-file" => {
                require_arg(arg, rem)?;
                region_file = args[i + 1].clone();
                i += 2;
            }
            "--scene-id" => {
                require_arg(arg, rem)?;
                scene_id = args[i + 1].clone();
                i += 2;
            }
            "--ctrl-as-cmd" => {
                ctrl_as_cmd = true;
                i += 1;
            }
            "--no-ctrl-as-cmd" => {
                ctrl_as_cmd = false;
                i += 1;
            }
            "--clipboard-sync" => {
                clipboard_sync_mode = "on";
                i += 1;
            }
            "--no-clipboard-sync" => {
                clipboard_sync_mode = "off";
                i += 1;
            }
            "--preset" => {
                require_arg(arg, rem)?;
                validate_preset(&args[i + 1])?;
                preset = args[i + 1].clone();
                i += 2;
            }
            "--runtime" => {
                require_arg(arg, rem)?;
                runtime_build = args[i + 1].clone();
                i += 2;
            }
            "--app" | "--bundle-id" => {
                require_arg(arg, rem)?;
                app_bundle_id = args[i + 1].clone();
                i += 2;
            }
            "--app-id" => {
                require_arg(arg, rem)?;
                app_id = args[i + 1].clone();
                app_id_explicit = true;
                i += 2;
            }
            "--app-wait" => {
                require_arg(arg, rem)?;
                app_wait_secs = validate_uint("--app-wait", &args[i + 1])?;
                i += 2;
            }
            "--url" => {
                require_arg(arg, rem)?;
                open_url = args[i + 1].clone();
                i += 2;
            }
            "--install" => {
                require_arg(arg, rem)?;
                install_path = args[i + 1].clone();
                i += 2;
            }
            "--uninstall" => {
                require_arg(arg, rem)?;
                uninstall_app = args[i + 1].clone();
                i += 2;
            }
            "--list-apps" => {
                list_apps = true;
                i += 1;
            }
            "--json" => {
                json_out = true;
                i += 1;
            }
            "--trim-chrome" => {
                trim_chrome = true;
                i += 1;
            }
            "--crop" => {
                require_arg(arg, rem)?;
                validate_crop(&args[i + 1])?;
                crop = args[i + 1].clone();
                i += 2;
            }
            "--kiosk" | "--kiosk=close" => {
                kiosk_mode = "close".to_string();
                i += 1;
            }
            "--kiosk=refocus" => {
                kiosk_mode = "refocus".to_string();
                i += 1;
            }
            other if other.starts_with("--kiosk=") => {
                return Err(ExitError::new(
                    2,
                    format!("onix-ios: invalid --kiosk mode '{other}' (expected close or refocus)"),
                ));
            }
            "--terminate-on-exit" => {
                terminate_on_exit = true;
                i += 1;
            }
            "--fps" => {
                require_arg(arg, rem)?;
                fps = validate_uint("--fps", &args[i + 1])?;
                i += 2;
            }
            "--width" => {
                require_arg(arg, rem)?;
                width = validate_uint("--width", &args[i + 1])?;
                width_explicit = true;
                i += 2;
            }
            "--height" => {
                require_arg(arg, rem)?;
                height = validate_uint("--height", &args[i + 1])?;
                height_explicit = true;
                i += 2;
            }
            "--title" => {
                require_arg(arg, rem)?;
                title = args[i + 1].clone();
                i += 2;
            }
            "--wait" => {
                require_arg(arg, rem)?;
                wait_secs = validate_uint("--wait", &args[i + 1])?;
                i += 2;
            }
            "--wait-home-visual" => {
                wait_home_visual = true;
                i += 1;
            }
            "--no-wait" => {
                no_wait = true;
                i += 1;
            }
            "--stop" => {
                stop_only = true;
                i += 1;
            }
            "--stop-on-exit" => {
                stop_on_exit = true;
                i += 1;
            }
            "--status" => {
                status_only = true;
                i += 1;
            }
            "--dry-run" => {
                dry_run = true;
                i += 1;
            }
            "--headless-verify" => {
                require_arg(arg, rem)?;
                headless_verify = args[i + 1].clone();
                mode = "wayland".to_string();
                i += 2;
            }
            "--summary-file" => {
                require_arg(arg, rem)?;
                summary_file = args[i + 1].clone();
                i += 2;
            }
            "-h" | "--help" => {
                print_usage_stdout();
                return Ok(ParseOutcome::Help);
            }
            other => {
                eprintln!("onix-ios: unknown option: {other}");
                print_usage_stderr();
                return Err(ExitError::silent(2));
            }
        }
    }

    if !kiosk_mode.is_empty() && app_bundle_id.is_empty() {
        return Err(ExitError::new(
            2,
            "onix-ios: --kiosk requires --app <BUNDLE_ID>",
        ));
    }
    if !scene_id.is_empty() && region_file.is_empty() {
        return Err(ExitError::new(
            2,
            "onix-ios: --scene-id requires --region-file <PATH>",
        ));
    }
    if !region_file.is_empty() {
        if scene_id.is_empty() && !app_bundle_id.is_empty() {
            scene_id = app_bundle_id.clone();
        }
        direct_sfbr = false;
    }

    if !width_explicit
        && !height_explicit
        && width < height
        && (landscape || rotate == 90 || rotate == 270)
    {
        std::mem::swap(&mut width, &mut height);
    }

    if !profile.is_empty() && !device_explicit {
        device = derive_profile_device(&profile);
    } else if isolated && !device_explicit && !app_bundle_id.is_empty() {
        device = derive_isolated_device(&app_bundle_id);
    }

    let resolved_mode = if mode == "auto" {
        if env_nonempty("WAYLAND_DISPLAY").is_some() || env_nonempty("DISPLAY").is_some() {
            "wayland".to_string()
        } else {
            "serve".to_string()
        }
    } else {
        mode
    };

    let env_seamless = env_nonempty("ONIX_IOS_SEAMLESS");
    let seamless = match (seamless_mode, env_seamless.as_deref()) {
        ("on", _) => true,
        ("off", _) => false,
        (_, Some("1")) => true,
        (_, Some("0")) => false,
        _ => {
            !app_bundle_id.is_empty()
                && resolved_mode != "serve"
                && resolved_mode != "serve-kiosk"
                && (wayland_native || !wayland_native_explicit)
        }
    };

    let mut auto_close_on_exit = false;
    let mut native_cursor_shape = false;
    let mut primary_selection = false;
    if seamless {
        if !wayland_native_explicit {
            wayland_native = true;
        }
        trim_chrome = true;
        if decoration.is_empty() {
            decoration = "ssd".to_string();
        }
        if auto_close_on_exit_mode == "auto" {
            auto_close_on_exit = true;
        }
        if native_cursor_shape_mode == "auto" {
            native_cursor_shape = true;
        }
        if primary_selection_mode == "auto" {
            primary_selection = true;
        }
        if activation_token.is_empty()
            && let Some(tok) = env_nonempty("XDG_ACTIVATION_TOKEN")
        {
            activation_token = tok;
        }
    }
    let auto_orientation = auto_orientation_mode == "on";
    if auto_close_on_exit_mode == "on" {
        auto_close_on_exit = true;
    } else if auto_close_on_exit_mode == "off" {
        auto_close_on_exit = false;
    }
    if native_cursor_shape_mode == "on" {
        native_cursor_shape = true;
    } else if native_cursor_shape_mode == "off" {
        native_cursor_shape = false;
    }
    if primary_selection_mode == "on" {
        primary_selection = true;
    } else if primary_selection_mode == "off" {
        primary_selection = false;
    }

    if !app_id_explicit && !app_bundle_id.is_empty() {
        app_id = if seamless {
            format!("dev.onixos.ios.{app_bundle_id}")
        } else {
            app_bundle_id.clone()
        };
    }

    let resolved_input_mode = if input_mode == "auto" {
        if model.to_ascii_lowercase().contains("iphone") {
            "touch".to_string()
        } else {
            "pointer".to_string()
        }
    } else {
        input_mode
    };

    let hwkb = match hwkb_mode {
        "on" => true,
        "off" => false,
        _ => resolved_input_mode == "pointer",
    };

    let hide_host_cursor = match hide_host_cursor_mode {
        "on" => true,
        "off" => false,
        _ => resolved_input_mode == "pointer",
    };

    if !shared_dir_disabled && shared_dir.is_empty() {
        let default_shared = format!("{}/iPad-Files", resolve_home_dir());
        if Path::new(&default_shared).is_dir() {
            shared_dir = default_shared;
        }
    }

    let (open_arg_kind, open_arg_target) = if !open_arg.is_empty() {
        classify_open_arg(&open_arg)
    } else {
        (String::new(), String::new())
    };

    raise_nofile_limit();

    let data_root = resolve_data_root();
    let runtime_dir = resolve_runtime_dir_and_export();
    let daemon_sock =
        env_nonempty("ONIX_IOSD_SOCK").unwrap_or_else(|| format!("{runtime_dir}/onix-iosd.sock"));

    let env_reflow = env_nonempty("ONIX_IOS_LIVE_REFLOW");
    let live_reflow = match (live_reflow_mode, env_reflow.as_deref()) {
        ("on", _) => true,
        ("off", _) | (_, Some("0" | "false")) => false,
        _ => {
            !cfg.display_reflow_shim.is_empty()
                && is_readable_file(Path::new(&cfg.display_reflow_shim))
        }
    };

    let clipboard_sync = match clipboard_sync_mode {
        "on" => true,
        "off" => false,
        _ => {
            resolved_mode == "wayland"
                && headless_verify.is_empty()
                && find_in_path("wl-paste").is_some()
                && find_in_path("wl-copy").is_some()
        }
    };

    let splash = match splash_mode {
        "on" => true,
        "off" => false,
        _ => !app_bundle_id.is_empty() && resolved_mode == "wayland",
    };

    let duo_auto_fold = match duo_auto_fold_mode {
        "on" => true,
        "off" => false,
        _ => duo_preset && wayland_native,
    };

    let window_client_name = if wayland_native {
        "onix-ios-window-wl".to_string()
    } else {
        "onix-ios-window".to_string()
    };
    let qemu_sptm_available =
        resolve_tool_bin(&cfg.qemu_sptm_bin, "qemu-system-aarch64").is_some();

    let dummy_audio = resolve_audio_config(&AudioRequest {
        cfg,
        model: &model,
        title: &title,
        app_bundle_id: &app_bundle_id,
        audio_mode: &audio_mode,
        seamless,
        data_root: &data_root,
        dev_slug: &device,
    });

    let mut state = LaunchState {
        backend_requested,
        resolved_backend: "auto".to_string(),
        backend_resolver: "explicit".to_string(),
        remote_host,
        vphone_socket,
        qmp_sock,
        vphoned_vsock,
        vphoned_unix,
        wayland_native,
        seamless,
        audio_mode,
        decoration,
        curtain_bg,
        frontmost_file_explicit,
        seamless_frontmost_file: String::new(),
        icon_file_source: String::new(),
        drop_dir_explicit,
        drop_dir: String::new(),
        activation_token,
        auto_close_on_exit_mode,
        auto_close_on_exit,
        native_cursor_shape_mode,
        native_cursor_shape,
        primary_selection_mode,
        primary_selection,
        duo_auto_fold,
        device,
        device_explicit,
        dev_slug: String::new(),
        dev_dir: String::new(),
        profile,
        borderless,
        always_on_top,
        fullscreen,
        opacity,
        model,
        runtime_build,
        resolved_mode,
        serve_host,
        serve_port,
        kiosk_port,
        fps,
        width,
        height,
        landscape,
        rotate,
        rotate_explicit,
        direct_sfbr,
        resolved_input_mode,
        hide_host_cursor,
        gamepad,
        dynamic_resize,
        splash,
        splash_icon_source: String::new(),
        splash_text: String::new(),
        hwkb,
        auto_orientation,
        stretch,
        display_ctl_sock,
        simfb_ctrl_sock: String::new(),
        live_reflow,
        display_reflow_active: false,
        min_display_scale,
        shared_dir,
        open_arg,
        open_arg_kind,
        open_arg_target,
        region_file,
        scene_id,
        daemon_acquired_device: String::new(),
        ctrl_as_cmd,
        clipboard_sync,
        preset,
        wait_secs,
        wait_home_visual,
        app_wait_secs,
        no_wait,
        stop_only,
        stop_on_exit,
        terminate_on_exit,
        status_only,
        dry_run,
        headless_verify,
        summary_file,
        title,
        app_bundle_id,
        app_id,
        open_url,
        install_path,
        uninstall_app,
        list_apps,
        json_out,
        isolated,
        trim_chrome,
        crop,
        kiosk_mode,
        data_root,
        runtime_dir,
        daemon_sock,
        ring_path: String::new(),
        shm_ring: String::new(),
        active_ring: String::new(),
        hid_sock: String::new(),
        win_sock: String::new(),
        applesim_dir: String::new(),
        frontmost_file: String::new(),
        frontmost_req: String::new(),
        reported_frontmost_file: String::new(),
        has_device: false,
        ring_live: false,
        hid_live: false,
        has_runtime: false,
        first_runtime: String::new(),
        hid_source: "oss-fallback-pending".to_string(),
        frontmost_current: String::new(),
        window_client_name,
        qemu_sptm_available,
        audio: dummy_audio,
    };

    state.compute_device_paths(cfg);
    state.resolve_backend(cfg);

    if state.title.is_empty() {
        if !state.app_bundle_id.is_empty() {
            state.title = state.app_bundle_id.clone();
        } else {
            state.title = format!("iOS ({})", state.dev_slug);
        }
    }
    if !state.profile.is_empty() {
        let suffix = format!("[{}]", state.profile);
        if !state.title.ends_with(&suffix) {
            state.title = format!("{} [{}]", state.title, state.profile);
        }
    }

    let xdg_data = resolve_xdg_data_home();
    if state.splash {
        state.splash_text = if !splash_text_explicit.is_empty() {
            splash_text_explicit
        } else {
            format!("Opening {}...", state.title)
        };
        if !splash_icon_explicit.is_empty() {
            state.splash_icon_source = splash_icon_explicit;
        } else if !state.app_bundle_id.is_empty() {
            let safe_id = sanitize_desktop_id(&state.app_bundle_id);
            let hicolor = format!("{xdg_data}/icons/hicolor/256x256/apps/onix-ios-{safe_id}.png");
            let sync = format!("{xdg_data}/icons/onix-ios/onix-ios-{safe_id}.png");
            if is_readable_file(Path::new(&hicolor)) {
                state.splash_icon_source = hicolor;
            } else if is_readable_file(Path::new(&sync)) {
                state.splash_icon_source = sync;
            }
        }
    }

    if !icon_file_explicit.is_empty() {
        state.icon_file_source = icon_file_explicit;
    } else if state.seamless {
        if !state.splash_icon_source.is_empty()
            && is_readable_file(Path::new(&state.splash_icon_source))
        {
            state.icon_file_source = state.splash_icon_source.clone();
        } else if !state.app_bundle_id.is_empty() {
            let safe_id = sanitize_desktop_id(&state.app_bundle_id);
            let hicolor = format!("{xdg_data}/icons/hicolor/256x256/apps/onix-ios-{safe_id}.png");
            let sync = format!("{xdg_data}/icons/onix-ios/onix-ios-{safe_id}.png");
            if is_readable_file(Path::new(&hicolor)) {
                state.icon_file_source = hicolor;
            } else if is_readable_file(Path::new(&sync)) {
                state.icon_file_source = sync;
            }
        }
    }

    state.refresh_audio(cfg);

    // Scan installed runtimes
    let runtimes_dir = Path::new(&state.data_root).join("runtimes");
    if let Ok(entries) = fs::read_dir(&runtimes_dir) {
        let mut dirs: Vec<_> = entries.flatten().map(|e| e.path()).collect();
        dirs.sort();
        for rt in dirs {
            let Some(name) = rt.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if name.starts_with("ios-") && rt.is_dir() && rt.join("RuntimeRoot").exists() {
                state.has_runtime = true;
                state.first_runtime = rt.to_string_lossy().into_owned();
                break;
            }
        }
    }

    if Path::new(&state.applesim_dir).join("stamp.json").is_file() {
        state.hid_source = "byo-xcode-applesim".to_string();
    } else if Path::new(&state.applesim_dir)
        .join("Platforms/iphoneos/Library/Frameworks/SimulatorHID.framework/SimulatorHID")
        .is_file()
    {
        state.hid_source = "oss-simhid-gpl3".to_string();
    }

    if let Ok(content) = fs::read_to_string(&state.frontmost_file) {
        let first = content.lines().next().unwrap_or("").trim_end_matches('\r');
        if !first.is_empty() && first != "?" {
            state.frontmost_current = first.to_string();
        }
    }

    Ok(ParseOutcome::Ready(Box::new(state)))
}
