// SPDX-License-Identifier: Apache-2.0

//! Launch orchestration entrypoint, `remote-mac` and `vphone` backends,
//! Wayland window client argument forwarding, and signal-aware child helpers.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use crate::audio::AudioSidecar;
use crate::common::{notify_seamless_frontmost, print_json, ExitError};
use crate::config::{
    env_nonempty, is_readable_file, is_unix_socket, resolve_tool_bin, terminate_and_wait_bounded,
    EnvConfig, FlagSupportCache,
};
use crate::launch_args::{parse_launch_args, LaunchState, ParseOutcome};
use crate::launch_x86sim::launch_x86sim;
use crate::png_icon::resolve_icon_ppm;

static SIGNAL_STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn handle_term_signal(_sig: libc::c_int) {
    SIGNAL_STOP.store(true, Ordering::SeqCst);
}

pub(crate) fn install_signal_handlers() {
    SIGNAL_STOP.store(false, Ordering::SeqCst);
    unsafe {
        libc::signal(
            libc::SIGTERM,
            handle_term_signal as *const () as libc::sighandler_t,
        );
        libc::signal(
            libc::SIGINT,
            handle_term_signal as *const () as libc::sighandler_t,
        );
    }
}

pub(crate) fn base_child_env(state: &LaunchState) -> BTreeMap<String, String> {
    let mut env_map = BTreeMap::new();
    env_map.insert("PULSE_PROP".to_string(), state.audio.pulse_prop.clone());
    env_map.insert(
        "PIPEWIRE_PROPS".to_string(),
        state.audio.pipewire_props.clone(),
    );
    if !state.runtime_dir.is_empty() {
        env_map.insert("XDG_RUNTIME_DIR".to_string(), state.runtime_dir.clone());
    }
    if env_nonempty("PIPEWIRE_RUNTIME_DIR").is_none()
        && is_unix_socket(Path::new(&format!("{}/pipewire-0", state.runtime_dir)))
    {
        env_map.insert(
            "PIPEWIRE_RUNTIME_DIR".to_string(),
            state.runtime_dir.clone(),
        );
    }
    if env_nonempty("PULSE_SERVER").is_none()
        && is_unix_socket(Path::new(&format!("{}/pulse/native", state.runtime_dir)))
    {
        env_map.insert(
            "PULSE_SERVER".to_string(),
            format!("unix:{}/pulse/native", state.runtime_dir),
        );
    }
    env_map
}

pub(crate) fn wait_child_signal_aware(child: &mut Child) -> i32 {
    loop {
        if SIGNAL_STOP.load(Ordering::SeqCst) {
            return terminate_and_wait_bounded(child, Duration::from_millis(1500))
                .and_then(|s| s.code())
                .unwrap_or(143);
        }
        match child.try_wait() {
            Ok(Some(status)) => return status.code().unwrap_or(1),
            Ok(None) => thread::sleep(Duration::from_millis(25)),
            Err(_) => return 1,
        }
    }
}

pub(crate) fn kill_and_wait_child(child: &mut Option<Child>) {
    if let Some(mut ch) = child.take() {
        let _ = terminate_and_wait_bounded(&mut ch, Duration::from_millis(1500));
    }
}

pub(crate) fn prepare_window_client_args(
    cfg: &EnvConfig,
    state: &LaunchState,
    launch_bin: &str,
    splash_ppm: &str,
    flags: &mut FlagSupportCache,
    launch_args: &mut Vec<String>,
    child_env: &mut BTreeMap<String, String>,
) {
    if state.wayland_native {
        let resolved_wl = resolve_tool_bin(&cfg.window_wl_bin, "onix-ios-window-wl");
        if let Some(ref wl) = resolved_wl {
            child_env.insert("ONIX_IOS_WINDOW_WL_BIN".to_string(), wl.clone());
        }
        if flags.supports(launch_bin, "--wayland-native") {
            launch_args.push("--wayland-native".to_string());
        } else if let Some(ref wl) = resolved_wl {
            child_env.insert("ONIX_IOS_WINDOW_BIN".to_string(), wl.clone());
        } else {
            eprintln!(
                "onix-ios: --wayland-native requested but onix-ios-window-wl not found; falling back to onix-ios-window."
            );
        }
    }
    if state.duo_auto_fold && flags.supports(launch_bin, "--duo-auto-fold") {
        launch_args.push("--duo-auto-fold".to_string());
    }
    if state.seamless && flags.supports(launch_bin, "--seamless") {
        launch_args.push("--seamless".to_string());
    }
    if state.seamless
        && !state.app_bundle_id.is_empty()
        && flags.supports(launch_bin, "--app-bundle-id")
    {
        launch_args.push("--app-bundle-id".to_string());
        launch_args.push(state.app_bundle_id.clone());
    }
    if !state.seamless_frontmost_file.is_empty()
        && (state.seamless || !state.frontmost_file_explicit.is_empty())
        && flags.supports(launch_bin, "--frontmost-file")
    {
        launch_args.push("--frontmost-file".to_string());
        launch_args.push(state.seamless_frontmost_file.clone());
    }
    if state.auto_close_on_exit_mode == "on" || (state.seamless && state.auto_close_on_exit) {
        if flags.supports(launch_bin, "--auto-close-on-exit") {
            launch_args.push("--auto-close-on-exit".to_string());
        }
    } else if state.auto_close_on_exit_mode == "off"
        && flags.supports(launch_bin, "--no-auto-close-on-exit")
    {
        launch_args.push("--no-auto-close-on-exit".to_string());
    }
    if !state.decoration.is_empty() && flags.supports(launch_bin, "--decoration") {
        launch_args.push("--decoration".to_string());
        launch_args.push(state.decoration.clone());
    }
    if !state.curtain_bg.is_empty() && flags.supports(launch_bin, "--curtain-bg") {
        launch_args.push("--curtain-bg".to_string());
        launch_args.push(state.curtain_bg.clone());
    }
    if state.native_cursor_shape_mode == "on" || (state.seamless && state.native_cursor_shape) {
        if flags.supports(launch_bin, "--native-cursor-shape") {
            launch_args.push("--native-cursor-shape".to_string());
        }
    } else if state.native_cursor_shape_mode == "off"
        && flags.supports(launch_bin, "--no-native-cursor-shape")
    {
        launch_args.push("--no-native-cursor-shape".to_string());
    }
    if state.primary_selection_mode == "on" || (state.seamless && state.primary_selection) {
        if flags.supports(launch_bin, "--primary-selection") {
            launch_args.push("--primary-selection".to_string());
        }
    } else if state.primary_selection_mode == "off"
        && flags.supports(launch_bin, "--no-primary-selection")
    {
        launch_args.push("--no-primary-selection".to_string());
    }
    if !state.drop_dir.is_empty() && flags.supports(launch_bin, "--drop-dir") {
        let _ = fs::create_dir_all(&state.drop_dir);
        launch_args.push("--drop-dir".to_string());
        launch_args.push(state.drop_dir.clone());
    }
    if !state.icon_file_source.is_empty()
        && is_readable_file(Path::new(&state.icon_file_source))
        && flags.supports(launch_bin, "--icon-file")
        && let Some(resolved_icon) = resolve_icon_ppm(
            &state.icon_file_source,
            splash_ppm,
            &state.splash_icon_source,
            &state.app_bundle_id,
            &state.runtime_dir,
        )
        && is_readable_file(Path::new(&resolved_icon))
    {
        launch_args.push("--icon-file".to_string());
        launch_args.push(resolved_icon);
    }
    if !state.activation_token.is_empty() && flags.supports(launch_bin, "--activation-token") {
        launch_args.push("--activation-token".to_string());
        launch_args.push(state.activation_token.clone());
    }
    if !state.display_ctl_sock.is_empty() && flags.supports(launch_bin, "--display-ctl-sock") {
        launch_args.push("--display-ctl-sock".to_string());
        launch_args.push(state.display_ctl_sock.clone());
    }
    if !state.min_display_scale.is_empty() && flags.supports(launch_bin, "--min-display-scale") {
        launch_args.push("--min-display-scale".to_string());
        launch_args.push(state.min_display_scale.clone());
    }
    if state.stretch && flags.supports(launch_bin, "--stretch") {
        launch_args.push("--stretch".to_string());
    }
}

fn push_common_window_flags(
    state: &LaunchState,
    launch_bin: &str,
    flags: &mut FlagSupportCache,
    launch_args: &mut Vec<String>,
) {
    if state.trim_chrome && flags.supports(launch_bin, "--trim-chrome") {
        launch_args.push("--trim-chrome".to_string());
    }
    if !state.crop.is_empty() && flags.supports(launch_bin, "--crop") {
        launch_args.push("--crop".to_string());
        launch_args.push(state.crop.clone());
    }
    if state.rotate_explicit && flags.supports(launch_bin, "--rotate") {
        launch_args.push("--rotate".to_string());
        launch_args.push(state.rotate.to_string());
    } else if state.landscape && flags.supports(launch_bin, "--landscape") {
        launch_args.push("--landscape".to_string());
    }
    if state.hide_host_cursor && flags.supports(launch_bin, "--hide-host-cursor") {
        launch_args.push("--hide-host-cursor".to_string());
    } else if !state.hide_host_cursor && flags.supports(launch_bin, "--show-host-cursor") {
        launch_args.push("--show-host-cursor".to_string());
    }
    if state.borderless && flags.supports(launch_bin, "--borderless") {
        launch_args.push("--borderless".to_string());
    }
    if state.always_on_top && flags.supports(launch_bin, "--always-on-top") {
        launch_args.push("--always-on-top".to_string());
    }
    if state.fullscreen && flags.supports(launch_bin, "--fullscreen") {
        launch_args.push("--fullscreen".to_string());
    }
    if let Some((_, ref op_s)) = state.opacity
        && flags.supports(launch_bin, "--opacity")
    {
        launch_args.push("--opacity".to_string());
        launch_args.push(op_s.clone());
    }
    if !state.headless_verify.is_empty() {
        launch_args.push("--headless-verify".to_string());
        launch_args.push(state.headless_verify.clone());
    }
    if !state.summary_file.is_empty() {
        launch_args.push("--summary-file".to_string());
        launch_args.push(state.summary_file.clone());
    }
}

fn launch_remote_mac(
    cfg: &EnvConfig,
    state: &LaunchState,
    mut child_env: BTreeMap<String, String>,
) -> Result<(), ExitError> {
    if state.stop_only {
        eprintln!(
            "onix-ios: --stop applies only to local x86sim devices (remote-mac streams from '{}').",
            state.remote_host
        );
        return Ok(());
    }
    if state.remote_host.is_empty() {
        return Err(ExitError::new(
            2,
            "onix-ios: --backend remote-mac requires --remote-host <HOST> (e.g. cproof-brittonr) or ONIX_IOS_REMOTE_HOST.",
        ));
    }
    if state.app_bundle_id.is_empty() {
        return Err(ExitError::new(
            2,
            format!(
                "onix-ios: --backend remote-mac requires an app (e.g. 'onix-ios open Safari --remote-host {}' or '--app <BUNDLE_ID>').",
                state.remote_host
            ),
        ));
    }
    let Some(launch_bin) = resolve_tool_bin(&cfg.launch_bin, "onix-ios-launch") else {
        return Err(ExitError::new(
            1,
            "onix-ios: onix-ios-launch not found in this build or on PATH",
        ));
    };

    let mut flags = FlagSupportCache::default();
    let mut launch_args = vec![
        "--backend".to_string(),
        "remote-mac".to_string(),
        "--host".to_string(),
        state.remote_host.clone(),
        "--bundle-id".to_string(),
        state.app_bundle_id.clone(),
        "--title".to_string(),
        state.title.clone(),
        "--fps".to_string(),
        state.fps.to_string(),
        "--width".to_string(),
        state.width.to_string(),
        "--height".to_string(),
        state.height.to_string(),
    ];
    if !state.app_id.is_empty() {
        launch_args.push("--app-id".to_string());
        launch_args.push(state.app_id.clone());
    }
    push_common_window_flags(state, &launch_bin, &mut flags, &mut launch_args);

    if state.seamless && !state.app_bundle_id.is_empty() {
        notify_seamless_frontmost(
            &state.daemon_sock,
            &state.dev_slug,
            &state.app_bundle_id,
            &state.seamless_frontmost_file,
        );
    }
    prepare_window_client_args(
        cfg,
        state,
        &launch_bin,
        "",
        &mut flags,
        &mut launch_args,
        &mut child_env,
    );
    let mut audio_sidecar = AudioSidecar::start(cfg, &state.audio, &child_env);
    if audio_sidecar.is_running() {
        install_signal_handlers();
        let mut child = Command::new(&launch_bin)
            .args(&launch_args)
            .envs(&child_env)
            .spawn()
            .map_err(|e| ExitError::new(1, format!("onix-ios: spawn {launch_bin}: {e}")))?;
        let rc = wait_child_signal_aware(&mut child);
        audio_sidecar.stop();
        return if rc == 0 {
            Ok(())
        } else {
            Err(ExitError::silent(rc))
        };
    }

    let err = Command::new(&launch_bin)
        .args(&launch_args)
        .envs(&child_env)
        .exec();
    Err(ExitError::new(
        1,
        format!("onix-ios: exec {launch_bin}: {err}"),
    ))
}

struct VphoneGuard {
    audio: AudioSidecar,
    bridge: Option<Child>,
    temp_sock: Option<String>,
}

impl Drop for VphoneGuard {
    fn drop(&mut self) {
        self.audio.stop();
        kill_and_wait_child(&mut self.bridge);
        if let Some(ref sock) = self.temp_sock {
            let _ = fs::remove_file(sock);
        }
    }
}

fn launch_vphone(
    cfg: &EnvConfig,
    state: &LaunchState,
    mut child_env: BTreeMap<String, String>,
) -> Result<(), ExitError> {
    if state.stop_only {
        eprintln!(
            "onix-ios: --stop is managed by the vphone/QEMU VM service (or stop qemu-vphone directly)."
        );
        return Ok(());
    }
    let Some(launch_bin) = resolve_tool_bin(&cfg.launch_bin, "onix-ios-launch") else {
        return Err(ExitError::new(
            1,
            "onix-ios: onix-ios-launch not found in this build or on PATH",
        ));
    };

    let mut vphone_bridge_child: Option<Child> = None;
    let mut vphone_temp_sock: Option<String> = None;

    let vphone_connect_sock = if !state.qmp_sock.is_empty() {
        if !is_unix_socket(Path::new(&state.qmp_sock)) {
            return Err(ExitError::new(
                1,
                format!(
                    "onix-ios: vphone QMP socket not found: {} (start qemu-vphone/qemu-sptm, or use --remote-host <MAC_HOST> e.g. cproof-brittonr)",
                    state.qmp_sock
                ),
            ));
        }
        let Some(bridge_bin) =
            resolve_tool_bin(&cfg.vphone_bridge_bin, "onix-vphone-surface-bridge")
        else {
            return Err(ExitError::new(
                1,
                "onix-ios: onix-vphone-surface-bridge not found in this build or on PATH",
            ));
        };
        let sock = if !state.vphone_socket.is_empty() {
            state.vphone_socket.clone()
        } else {
            let tmp = format!(
                "{}/onix-ios-vphone-{}.sock",
                state.runtime_dir,
                std::process::id()
            );
            vphone_temp_sock = Some(tmp.clone());
            tmp
        };
        let _ = fs::remove_file(&sock);

        let mut bargs = vec![
            "--socket".to_string(),
            sock.clone(),
            "--qmp".to_string(),
            state.qmp_sock.clone(),
            "--fps".to_string(),
            state.fps.to_string(),
            "--title".to_string(),
            state.title.clone(),
        ];
        if !state.app_bundle_id.is_empty() {
            bargs.push("--bundle-id".to_string());
            bargs.push(state.app_bundle_id.clone());
        }
        if !state.vphoned_vsock.is_empty() {
            bargs.push("--vphoned-vsock".to_string());
            bargs.push(state.vphoned_vsock.clone());
        } else if !state.vphoned_unix.is_empty() {
            bargs.push("--vphoned-unix".to_string());
            bargs.push(state.vphoned_unix.clone());
        }
        if !state.headless_verify.is_empty() {
            bargs.push("--once".to_string());
        }
        let child = Command::new(&bridge_bin)
            .args(&bargs)
            .envs(&child_env)
            .spawn()
            .map_err(|e| ExitError::new(1, format!("onix-ios: spawn {bridge_bin}: {e}")))?;
        vphone_bridge_child = Some(child);

        for _ in 0..50 {
            if is_unix_socket(Path::new(&sock)) {
                break;
            }
            thread::sleep(Duration::from_millis(100));
        }
        if !is_unix_socket(Path::new(&sock)) {
            kill_and_wait_child(&mut vphone_bridge_child);
            if let Some(ref tmp) = vphone_temp_sock {
                let _ = fs::remove_file(tmp);
            }
            return Err(ExitError::new(
                1,
                format!("onix-ios: onix-vphone-surface-bridge failed to open {sock}"),
            ));
        }
        sock
    } else if !state.vphone_socket.is_empty() {
        if !is_unix_socket(Path::new(&state.vphone_socket)) {
            return Err(ExitError::new(
                1,
                format!(
                    "onix-ios: vphone surface socket not found: {} (pass --qmp-sock <QMP_PATH> to auto-start onix-vphone-surface-bridge, or --remote-host <MAC_HOST>)",
                    state.vphone_socket
                ),
            ));
        }
        state.vphone_socket.clone()
    } else {
        return Err(ExitError::new(
            1,
            format!(
                "onix-ios: vphone backend on {} requires a live --vphone-socket <PATH> or --qmp-sock <PATH> (start qemu-vphone/vphone service, or pass --remote-host <MAC_HOST> e.g. cproof-brittonr)",
                cfg.host_arch
            ),
        ));
    };

    let mut flags = FlagSupportCache::default();
    let mut launch_args = vec![
        "--backend".to_string(),
        "vphone".to_string(),
        "--socket".to_string(),
        vphone_connect_sock,
        "--title".to_string(),
        state.title.clone(),
        "--width".to_string(),
        state.width.to_string(),
        "--height".to_string(),
        state.height.to_string(),
    ];
    if !state.app_id.is_empty() {
        launch_args.push("--app-id".to_string());
        launch_args.push(state.app_id.clone());
    }
    push_common_window_flags(state, &launch_bin, &mut flags, &mut launch_args);

    if state.seamless && !state.app_bundle_id.is_empty() {
        notify_seamless_frontmost(
            &state.daemon_sock,
            &state.dev_slug,
            &state.app_bundle_id,
            &state.seamless_frontmost_file,
        );
    }
    prepare_window_client_args(
        cfg,
        state,
        &launch_bin,
        "",
        &mut flags,
        &mut launch_args,
        &mut child_env,
    );

    let audio_sidecar = AudioSidecar::start(cfg, &state.audio, &child_env);
    if vphone_bridge_child.is_some() || audio_sidecar.is_running() {
        install_signal_handlers();
        let _guard = VphoneGuard {
            audio: audio_sidecar,
            bridge: vphone_bridge_child,
            temp_sock: vphone_temp_sock,
        };
        let mut child = Command::new(&launch_bin)
            .args(&launch_args)
            .envs(&child_env)
            .spawn()
            .map_err(|e| ExitError::new(1, format!("onix-ios: spawn {launch_bin}: {e}")))?;
        let rc = wait_child_signal_aware(&mut child);
        drop(_guard);
        return if rc == 0 {
            Ok(())
        } else {
            Err(ExitError::silent(rc))
        };
    }

    let err = Command::new(&launch_bin)
        .args(&launch_args)
        .envs(&child_env)
        .exec();
    Err(ExitError::new(
        1,
        format!("onix-ios: exec {launch_bin}: {err}"),
    ))
}

pub fn onix_ios_launch_main(cfg: &EnvConfig, args: &[String]) -> Result<(), ExitError> {
    let mut state = match parse_launch_args(cfg, args)? {
        ParseOutcome::Help => return Ok(()),
        ParseOutcome::Ready(s) => s,
    };

    if state.status_only || state.dry_run {
        let out = state.to_status_or_dry_run_json(cfg);
        print_json(&out);
        return Ok(());
    }

    let child_env = base_child_env(&state);
    if state.resolved_backend == "remote-mac" {
        return launch_remote_mac(cfg, &state, child_env);
    }
    if state.resolved_backend == "vphone" {
        return launch_vphone(cfg, &state, child_env);
    }
    launch_x86sim(cfg, &mut state, child_env)
}
