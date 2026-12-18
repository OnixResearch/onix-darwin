// SPDX-License-Identifier: Apache-2.0

//! Local `x86sim` backend lifecycle, stale reflow-shim auto-upgrade, browser stream
//! (`serve` / `serve-kiosk`), and Wayland window launch orchestration.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use crate::audio::AudioSidecar;
use crate::common::{
    daemon_rpc, ensure_shared_dir_links, notify_seamless_frontmost, sanitize_desktop_id,
    shell_quote, write_frontmost_atomic, ExitError,
};
use crate::config::{
    env_nonempty, hostname_or_localhost, is_readable_file, is_socket_or_symlink, is_unix_socket,
    resolve_self_bin, resolve_tool_bin, EnvConfig, FlagSupportCache,
};
use crate::desktop::cmd_handle_drop;
use crate::launch::{
    base_child_env, install_signal_handlers, kill_and_wait_child, prepare_window_client_args,
    wait_child_signal_aware,
};
use crate::launch_args::{detect_display_reflow_active, LaunchState};
use crate::launch_resolve::resolve_simfb_ctrl_sock;
use crate::launch_watchers::{
    read_frontmost_state, request_frontmost, spawn_clipboard_sync_thread,
    spawn_kiosk_watcher_thread, wait_for_device_ready, wait_for_ring, KioskWatcherParams,
};
use crate::png_icon::convert_png_to_ppm;

fn join_thread_bounded(handle: Option<JoinHandle<()>>, timeout: Duration) {
    let Some(h) = handle else {
        return;
    };
    let deadline = Instant::now() + timeout;
    while !h.is_finished() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
    if h.is_finished() {
        let _ = h.join();
    }
}

struct X86simCleanupGuard {
    audio: AudioSidecar,
    surface_bridge: Option<Child>,
    bg_stop: Arc<AtomicBool>,
    clipboard_thread: Option<JoinHandle<()>>,
    kiosk_thread: Option<JoinHandle<()>>,
    win_sock: String,
    x86sim_bin: String,
    dev_slug: String,
    app_bundle_id: String,
    terminate_on_exit: bool,
    stop_on_exit: bool,
    daemon_sock: String,
    daemon_acquired_device: String,
}

impl X86simCleanupGuard {
    fn new(x86sim_bin: String, state: &LaunchState) -> Self {
        Self {
            audio: AudioSidecar::inactive(),
            surface_bridge: None,
            bg_stop: Arc::new(AtomicBool::new(false)),
            clipboard_thread: None,
            kiosk_thread: None,
            win_sock: String::new(),
            x86sim_bin,
            dev_slug: state.dev_slug.clone(),
            app_bundle_id: state.app_bundle_id.clone(),
            terminate_on_exit: false,
            stop_on_exit: false,
            daemon_sock: state.daemon_sock.clone(),
            daemon_acquired_device: String::new(),
        }
    }

    fn arm_lifecycle(&mut self, state: &LaunchState) {
        self.dev_slug = state.dev_slug.clone();
        self.app_bundle_id = state.app_bundle_id.clone();
        self.terminate_on_exit = state.terminate_on_exit;
        self.stop_on_exit = state.stop_on_exit;
    }

    fn release_daemon(&mut self) {
        if !self.daemon_acquired_device.is_empty() {
            let acquired = std::mem::take(&mut self.daemon_acquired_device);
            if is_unix_socket(Path::new(&self.daemon_sock)) {
                let req = json!({
                    "cmd": "release",
                    "device": acquired,
                })
                .to_string();
                let _ = daemon_rpc(&self.daemon_sock, &req);
            }
        }
    }
}

impl Drop for X86simCleanupGuard {
    fn drop(&mut self) {
        self.bg_stop.store(true, Ordering::SeqCst);
        self.audio.stop();
        kill_and_wait_child(&mut self.surface_bridge);
        if !self.win_sock.is_empty() {
            let _ = fs::remove_file(&self.win_sock);
        }
        if self.terminate_on_exit && !self.app_bundle_id.is_empty() {
            let _ = Command::new(&self.x86sim_bin)
                .args([
                    "x86sim",
                    "--phone",
                    &self.dev_slug,
                    "terminate",
                    &self.app_bundle_id,
                ])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        if self.stop_on_exit {
            let _ = Command::new(&self.x86sim_bin)
                .args(["x86sim", "stop", &self.dev_slug])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        self.release_daemon();
        join_thread_bounded(self.kiosk_thread.take(), Duration::from_millis(1500));
        join_thread_bounded(self.clipboard_thread.take(), Duration::from_millis(500));
    }
}

fn reprobe_display_ctl_sock(cfg: &EnvConfig, state: &mut LaunchState) {
    state.simfb_ctrl_sock =
        resolve_simfb_ctrl_sock(&state.runtime_dir, &state.dev_slug, &state.data_root);
    if state.display_ctl_sock.is_empty()
        && state.live_reflow
        && is_unix_socket(Path::new(&state.simfb_ctrl_sock))
        && (state.display_reflow_active
            || detect_display_reflow_active(
                &state.dev_dir,
                &state.runtime_dir,
                &state.dev_slug,
                &cfg.display_reflow_shim,
            ))
    {
        state.display_ctl_sock = state.simfb_ctrl_sock.clone();
        if state.min_display_scale.is_empty() {
            state.min_display_scale = "2".to_string();
        }
        eprintln!(
            "onix-ios: live arbitrary-WxH UIKit reflow active on Display 0 ({})",
            state.display_ctl_sock
        );
    }
}

fn active_dynamic_resize_ctrl_sock(state: &LaunchState) -> Option<&str> {
    if !state.dynamic_resize {
        return None;
    }
    if !state.display_ctl_sock.is_empty() && is_unix_socket(Path::new(&state.display_ctl_sock)) {
        return Some(state.display_ctl_sock.as_str());
    }
    if !state.simfb_ctrl_sock.is_empty() && is_unix_socket(Path::new(&state.simfb_ctrl_sock)) {
        return Some(state.simfb_ctrl_sock.as_str());
    }
    None
}

fn build_splash_ppm(state: &LaunchState) -> String {
    if !state.splash
        || state.splash_icon_source.is_empty()
        || !is_readable_file(Path::new(&state.splash_icon_source))
    {
        return String::new();
    }
    let low = state.splash_icon_source.to_ascii_lowercase();
    if low.ends_with(".ppm") {
        state.splash_icon_source.clone()
    } else if low.ends_with(".png") {
        let slug = if state.app_bundle_id.is_empty() {
            "default".to_string()
        } else {
            sanitize_desktop_id(&state.app_bundle_id)
        };
        let out_ppm = format!("{}/onix-ios-splash-{slug}.ppm", state.runtime_dir);
        if convert_png_to_ppm(Path::new(&state.splash_icon_source), Path::new(&out_ppm)).is_ok() {
            out_ppm
        } else {
            String::new()
        }
    } else {
        state.splash_icon_source.clone()
    }
}

struct ServeKioskCtx<'a> {
    cfg: &'a EnvConfig,
    state: &'a mut LaunchState,
    cleanup: &'a mut X86simCleanupGuard,
    x86sim_bin: String,
    kiosk_bin: &'a str,
    child_env: &'a BTreeMap<String, String>,
    drop_cmd: &'a str,
    app_darwin_pid: String,
}

fn run_serve_kiosk(
    ctx: ServeKioskCtx<'_>,
    flags: &mut FlagSupportCache,
) -> Result<(), ExitError> {
    let ServeKioskCtx {
        cfg,
        state,
        cleanup,
        x86sim_bin,
        kiosk_bin,
        child_env,
        drop_cmd,
        app_darwin_pid,
    } = ctx;
    let active_ring = wait_for_ring(&state.ring_path, &state.shm_ring)?;
    reprobe_display_ctl_sock(cfg, state);
    install_signal_handlers();
    cleanup.arm_lifecycle(state);

    let mut kargs = vec![
        "--host".to_string(),
        state.serve_host.clone(),
        "--port".to_string(),
        state.kiosk_port.clone(),
        "--ring".to_string(),
        active_ring,
        "--fps".to_string(),
        state.fps.to_string(),
        "--title".to_string(),
        state.title.clone(),
    ];
    if is_socket_or_symlink(Path::new(&state.hid_sock)) {
        kargs.push("--hid-sock".to_string());
        kargs.push(state.hid_sock.clone());
    }
    if !state.app_id.is_empty() {
        kargs.push("--app-id".to_string());
        kargs.push(state.app_id.clone());
    }
    if state.trim_chrome {
        kargs.push("--trim-chrome".to_string());
    }
    if !state.crop.is_empty() {
        kargs.push("--crop".to_string());
        kargs.push(state.crop.clone());
    }
    if state.rotate_explicit && flags.supports(kiosk_bin, "--rotate") {
        kargs.push("--rotate".to_string());
        kargs.push(state.rotate.to_string());
    } else if state.landscape && flags.supports(kiosk_bin, "--landscape") {
        kargs.push("--landscape".to_string());
    }
    if state.ctrl_as_cmd && flags.supports(kiosk_bin, "--ctrl-as-cmd") {
        kargs.push("--ctrl-as-cmd".to_string());
    } else if !state.ctrl_as_cmd && flags.supports(kiosk_bin, "--no-ctrl-as-cmd") {
        kargs.push("--no-ctrl-as-cmd".to_string());
    }
    if flags.supports(kiosk_bin, "--input-mode") {
        kargs.push("--input-mode".to_string());
        kargs.push(state.resolved_input_mode.clone());
    }
    if state.hwkb && flags.supports(kiosk_bin, "--hwkb") {
        kargs.push("--hwkb".to_string());
    } else if !state.hwkb && flags.supports(kiosk_bin, "--no-hwkb") {
        kargs.push("--no-hwkb".to_string());
    }
    if state.auto_orientation && flags.supports(kiosk_bin, "--auto-orientation") {
        kargs.push("--auto-orientation".to_string());
    } else if !state.auto_orientation && flags.supports(kiosk_bin, "--no-auto-orientation") {
        kargs.push("--no-auto-orientation".to_string());
    }
    if state.dynamic_resize && flags.supports(kiosk_bin, "--dynamic-resize") {
        kargs.push("--dynamic-resize".to_string());
    } else if !state.dynamic_resize && flags.supports(kiosk_bin, "--no-dynamic-resize") {
        kargs.push("--no-dynamic-resize".to_string());
    }
    if let Some(ctrl_sock) = active_dynamic_resize_ctrl_sock(state)
        && flags.supports(kiosk_bin, "--simfb-ctrl-sock")
    {
        kargs.push("--simfb-ctrl-sock".to_string());
        kargs.push(ctrl_sock.to_string());
    }
    if !state.region_file.is_empty() && flags.supports(kiosk_bin, "--region-file") {
        kargs.push("--region-file".to_string());
        kargs.push(state.region_file.clone());
    }
    if !state.scene_id.is_empty() && flags.supports(kiosk_bin, "--scene-id") {
        kargs.push("--scene-id".to_string());
        kargs.push(state.scene_id.clone());
    }
    if flags.supports(kiosk_bin, "--on-drop-cmd") {
        kargs.push("--on-drop-cmd".to_string());
        kargs.push(drop_cmd.to_string());
    }

    let host_name = hostname_or_localhost();
    eprintln!("onix-ios: streaming frameless single-app kiosk UI at:");
    eprintln!("  http://{}:{}", host_name, state.kiosk_port);
    eprintln!("  http://127.0.0.1:{}", state.kiosk_port);

    let kiosk_closed = Arc::new(AtomicBool::new(false));
    cleanup.audio = AudioSidecar::start(cfg, &state.audio, child_env);
    let mut child = Command::new(kiosk_bin)
        .args(&kargs)
        .envs(child_env)
        .spawn()
        .map_err(|e| ExitError::new(1, format!("onix-ios: spawn {kiosk_bin}: {e}")))?;

    if !state.kiosk_mode.is_empty() {
        cleanup.kiosk_thread = Some(spawn_kiosk_watcher_thread(KioskWatcherParams {
            x86sim_bin,
            dev_slug: state.dev_slug.clone(),
            dev_dir: state.dev_dir.clone(),
            frontmost_file: state.frontmost_file.clone(),
            frontmost_req: state.frontmost_req.clone(),
            seamless: state.seamless,
            seamless_frontmost_file: state.seamless_frontmost_file.clone(),
            app_bundle_id: state.app_bundle_id.clone(),
            kiosk_mode: state.kiosk_mode.clone(),
            initial_darwin_pid: app_darwin_pid,
            target_pid: child.id() as libc::pid_t,
            stop: Arc::clone(&cleanup.bg_stop),
            kiosk_closed: Arc::clone(&kiosk_closed),
        }));
    }

    let rc = wait_child_signal_aware(&mut child);
    if kiosk_closed.load(Ordering::SeqCst) || rc == 0 {
        Ok(())
    } else {
        Err(ExitError::silent(rc))
    }
}

fn append_wayland_common_tail(
    state: &LaunchState,
    launch_bin: &str,
    splash_ppm: &str,
    palette_cmd: &str,
    screenshot_cmd: &str,
    flags: &mut FlagSupportCache,
    launch_args: &mut Vec<String>,
) {
    if state.auto_orientation && flags.supports(launch_bin, "--auto-orientation") {
        launch_args.push("--auto-orientation".to_string());
    } else if !state.auto_orientation && flags.supports(launch_bin, "--no-auto-orientation") {
        launch_args.push("--no-auto-orientation".to_string());
    }
    if state.hide_host_cursor && flags.supports(launch_bin, "--hide-host-cursor") {
        launch_args.push("--hide-host-cursor".to_string());
    } else if !state.hide_host_cursor && flags.supports(launch_bin, "--show-host-cursor") {
        launch_args.push("--show-host-cursor".to_string());
    }
    if state.gamepad && flags.supports(launch_bin, "--gamepad") {
        launch_args.push("--gamepad".to_string());
    } else if !state.gamepad && flags.supports(launch_bin, "--no-gamepad") {
        launch_args.push("--no-gamepad".to_string());
    }
    if state.dynamic_resize && flags.supports(launch_bin, "--dynamic-resize") {
        launch_args.push("--dynamic-resize".to_string());
    }
    if state.splash {
        if !splash_ppm.is_empty()
            && is_readable_file(Path::new(splash_ppm))
            && flags.supports(launch_bin, "--splash-icon")
        {
            launch_args.push("--splash-icon".to_string());
            launch_args.push(splash_ppm.to_string());
        }
        if !state.splash_text.is_empty() && flags.supports(launch_bin, "--splash-text") {
            launch_args.push("--splash-text".to_string());
            launch_args.push(state.splash_text.clone());
        }
    }
    if flags.supports(launch_bin, "--on-palette-cmd") {
        launch_args.push("--on-palette-cmd".to_string());
        launch_args.push(palette_cmd.to_string());
    }
    if flags.supports(launch_bin, "--on-screenshot-cmd") {
        launch_args.push("--on-screenshot-cmd".to_string());
        launch_args.push(screenshot_cmd.to_string());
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
}

struct BridgeSpawnCtx<'a> {
    state: &'a LaunchState,
    bridge_bin: &'a str,
    active_ring: &'a str,
    drop_cmd: &'a str,
    palette_cmd: &'a str,
    screenshot_cmd: &'a str,
    child_env: &'a BTreeMap<String, String>,
}

fn spawn_surface_bridge(
    ctx: &BridgeSpawnCtx<'_>,
    flags: &mut FlagSupportCache,
) -> Result<Child, ExitError> {
    let BridgeSpawnCtx {
        state,
        bridge_bin,
        active_ring,
        drop_cmd,
        palette_cmd,
        screenshot_cmd,
        child_env,
    } = *ctx;
    let mut bargs = vec![
        "--ring".to_string(),
        active_ring.to_string(),
        "--socket".to_string(),
        state.win_sock.clone(),
        "--fps".to_string(),
        state.fps.to_string(),
        "--title".to_string(),
        state.title.clone(),
    ];
    if is_socket_or_symlink(Path::new(&state.hid_sock)) {
        bargs.push("--hid-sock".to_string());
        bargs.push(state.hid_sock.clone());
    }
    if state.trim_chrome {
        bargs.push("--trim-chrome".to_string());
    }
    if !state.crop.is_empty() {
        bargs.push("--crop".to_string());
        bargs.push(state.crop.clone());
    }
    if state.rotate_explicit && flags.supports(bridge_bin, "--rotate") {
        bargs.push("--rotate".to_string());
        bargs.push(state.rotate.to_string());
    } else if state.landscape && flags.supports(bridge_bin, "--landscape") {
        bargs.push("--landscape".to_string());
    }
    if state.ctrl_as_cmd && flags.supports(bridge_bin, "--ctrl-as-cmd") {
        bargs.push("--ctrl-as-cmd".to_string());
    } else if !state.ctrl_as_cmd && flags.supports(bridge_bin, "--no-ctrl-as-cmd") {
        bargs.push("--no-ctrl-as-cmd".to_string());
    }
    if flags.supports(bridge_bin, "--input-mode") {
        bargs.push("--input-mode".to_string());
        bargs.push(state.resolved_input_mode.clone());
    }
    if state.hwkb && flags.supports(bridge_bin, "--hwkb") {
        bargs.push("--hwkb".to_string());
    } else if !state.hwkb && flags.supports(bridge_bin, "--no-hwkb") {
        bargs.push("--no-hwkb".to_string());
    }
    if state.auto_orientation && flags.supports(bridge_bin, "--auto-orientation") {
        bargs.push("--auto-orientation".to_string());
    } else if !state.auto_orientation && flags.supports(bridge_bin, "--no-auto-orientation") {
        bargs.push("--no-auto-orientation".to_string());
    }
    if state.dynamic_resize && flags.supports(bridge_bin, "--dynamic-resize") {
        bargs.push("--dynamic-resize".to_string());
    } else if !state.dynamic_resize && flags.supports(bridge_bin, "--no-dynamic-resize") {
        bargs.push("--no-dynamic-resize".to_string());
    }
    if let Some(ctrl_sock) = active_dynamic_resize_ctrl_sock(state)
        && flags.supports(bridge_bin, "--simfb-ctrl-sock")
    {
        bargs.push("--simfb-ctrl-sock".to_string());
        bargs.push(ctrl_sock.to_string());
    }
    if !state.region_file.is_empty() && flags.supports(bridge_bin, "--region-file") {
        bargs.push("--region-file".to_string());
        bargs.push(state.region_file.clone());
    }
    if !state.scene_id.is_empty() && flags.supports(bridge_bin, "--scene-id") {
        bargs.push("--scene-id".to_string());
        bargs.push(state.scene_id.clone());
    }
    if flags.supports(bridge_bin, "--on-drop-cmd") {
        bargs.push("--on-drop-cmd".to_string());
        bargs.push(drop_cmd.to_string());
    }
    if flags.supports(bridge_bin, "--on-palette-cmd") {
        bargs.push("--on-palette-cmd".to_string());
        bargs.push(palette_cmd.to_string());
    }
    if flags.supports(bridge_bin, "--on-screenshot-cmd") {
        bargs.push("--on-screenshot-cmd".to_string());
        bargs.push(screenshot_cmd.to_string());
    }

    if bridge_bin.is_empty() {
        return Err(ExitError::new(
            1,
            "onix-ios: onix-x86sim-surface-bridge is not available in this build or on PATH",
        ));
    }
    let mut bchild = Some(
        Command::new(bridge_bin)
            .args(&bargs)
            .envs(child_env)
            .spawn()
            .map_err(|e| ExitError::new(1, format!("onix-ios: spawn {bridge_bin}: {e}")))?,
    );
    for _ in 0..50 {
        if is_unix_socket(Path::new(&state.win_sock)) {
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }
    if !is_unix_socket(Path::new(&state.win_sock)) {
        kill_and_wait_child(&mut bchild);
        return Err(ExitError::new(
            1,
            format!("onix-ios: surface bridge failed to open {}", state.win_sock),
        ));
    }
    Ok(bchild.expect("bridge child"))
}

pub(crate) fn launch_x86sim(
    cfg: &EnvConfig,
    state: &mut LaunchState,
    mut child_env: BTreeMap<String, String>,
) -> Result<(), ExitError> {
    let Some(x86sim_bin) = resolve_tool_bin(&cfg.x86sim_bin, "x86sim") else {
        return Err(ExitError::new(
            1,
            format!(
                "onix-ios: x86sim backend requires x86sim (x86_64-linux only); on {} use --backend vphone --qmp-sock <PATH> or --remote-host <MAC_HOST> (e.g. cproof-brittonr).",
                cfg.host_arch
            ),
        ));
    };

    if state.stop_only {
        let _ = fs::remove_file(format!(
            "{}/onix-ios-{}.reflow-shim",
            state.runtime_dir, state.dev_slug
        ));
        let err = Command::new(&x86sim_bin)
            .args(["x86sim", "stop", &state.dev_slug])
            .envs(&child_env)
            .exec();
        return Err(ExitError::new(
            1,
            format!("onix-ios: exec {x86sim_bin}: {err}"),
        ));
    }

    // Guard created BEFORE onix-iosd acquire & surface bridge spawn so ANY early return
    // cleans up surface_bridge, audio sidecar, and releases daemon_acquired_device cleanly.
    let mut cleanup = X86simCleanupGuard::new(x86sim_bin.clone(), state);

    // Optional fast onix-iosd acquire probe for --isolated when daemon socket is present
    if state.isolated
        && !state.device_explicit
        && !state.app_bundle_id.is_empty()
        && is_unix_socket(Path::new(&state.daemon_sock))
    {
        let req = json!({
            "cmd": "acquire",
            "app": state.app_bundle_id,
            "isolated": true,
        })
        .to_string();
        if let Ok(resp_str) = daemon_rpc(&state.daemon_sock, &req)
            && let Ok(resp) = serde_json::from_str::<Value>(&resp_str)
            && resp.get("ok").and_then(Value::as_bool) == Some(true)
            && let Some(acq) = resp
                .get("device")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
        {
            state.device = acq.to_string();
            state.compute_device_paths(cfg);
            state.refresh_audio(cfg);
            child_env = base_child_env(state);
            state.daemon_acquired_device = state.dev_slug.clone();
            cleanup.dev_slug = state.dev_slug.clone();
            cleanup.daemon_acquired_device = state.dev_slug.clone();
            eprintln!(
                "onix-ios: acquired isolated device '{}' from onix-iosd.",
                state.dev_slug
            );
        }
    }

    let need_web_kiosk = state.resolved_mode == "serve-kiosk"
        && state.uninstall_app.is_empty()
        && !state.list_apps
        && (state.install_path.is_empty()
            || !state.app_bundle_id.is_empty()
            || !state.open_url.is_empty()
            || !state.open_arg.is_empty());
    let web_kiosk_bin = resolve_tool_bin(&cfg.web_kiosk_bin, "onix-x86sim-web-kiosk");
    if need_web_kiosk && web_kiosk_bin.is_none() {
        return Err(ExitError::new(
            1,
            "onix-ios: --serve-kiosk requires onix-x86sim-web-kiosk (not available in this build or on PATH); use --serve for the built-in browser stream.",
        ));
    }

    // 1. Ensure iOS Simulator Runtime is installed
    if !state.has_runtime {
        eprintln!(
            "onix-ios: no iOS runtime installed; downloading public iOS runtime build {} (~8 GB, no Apple ID)...",
            state.runtime_build
        );
        let st = Command::new(&x86sim_bin)
            .args(["x86sim", "runtime", "fetch", &state.runtime_build])
            .envs(&child_env)
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .status()
            .map_err(|e| ExitError::new(1, format!("onix-ios: runtime fetch: {e}")))?;
        if !st.success() {
            return Err(ExitError::silent(st.code().unwrap_or(1)));
        }
    }

    // 2. Ensure device exists
    if !state.has_device {
        eprintln!(
            "onix-ios: creating device '{}' ({})...",
            state.dev_slug, state.model
        );
        let st = Command::new(&x86sim_bin)
            .args([
                "x86sim",
                "device",
                "create",
                "--model",
                &state.model,
                &state.dev_slug,
            ])
            .envs(&child_env)
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .status()
            .map_err(|e| ExitError::new(1, format!("onix-ios: device create: {e}")))?;
        if !st.success() {
            return Err(ExitError::silent(st.code().unwrap_or(1)));
        }
    }

    if !state.shared_dir.is_empty() {
        ensure_shared_dir_links(&state.shared_dir, &state.dev_dir);
    }

    if !state.preset.is_empty() {
        eprintln!(
            "onix-ios: applying feature preset '{}' to {}...",
            state.preset, state.dev_slug
        );
        let _ = Command::new(&x86sim_bin)
            .args([
                "aot",
                "--device",
                &state.dev_dir,
                "features",
                "preset",
                &state.preset,
            ])
            .envs(&child_env)
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .status();
    }

    // 3. Start device or auto-upgrade once if stale reflow shim
    let mut already_running = Command::new(&x86sim_bin)
        .args(["x86sim", "--phone", &state.dev_slug, "ps"])
        .envs(&child_env)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);

    let reflow_marker = format!(
        "{}/onix-ios-{}.reflow-shim",
        state.runtime_dir, state.dev_slug
    );
    if already_running
        && state.live_reflow
        && state.display_ctl_sock.is_empty()
        && !cfg.display_reflow_shim.is_empty()
        && is_readable_file(Path::new(&cfg.display_reflow_shim))
    {
        state.simfb_ctrl_sock =
            resolve_simfb_ctrl_sock(&state.runtime_dir, &state.dev_slug, &state.data_root);
        let sock_ok = is_unix_socket(Path::new(&state.simfb_ctrl_sock));
        let shim_ok = detect_display_reflow_active(
            &state.dev_dir,
            &state.runtime_dir,
            &state.dev_slug,
            &cfg.display_reflow_shim,
        );
        if !sock_ok || !shim_ok {
            eprintln!(
                "onix-ios: restarting {} once to enable live arbitrary-WxH UIKit reflow...",
                state.dev_slug
            );
            let _ = Command::new(&x86sim_bin)
                .args(["x86sim", "stop", &state.dev_slug])
                .envs(&child_env)
                .stdout(Stdio::inherit())
                .stderr(Stdio::inherit())
                .status();
            let _ = fs::remove_file(&reflow_marker);
            already_running = false;
        }
    }

    // Capture boot_start_epoch AFTER any stale-reflow restart stop completes.
    let boot_start_epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);

    if !already_running {
        eprintln!("onix-ios: starting {}...", state.dev_slug);
        let mut start_cmd = Command::new(&x86sim_bin);
        start_cmd
            .args(["x86sim", "start", &state.dev_slug])
            .envs(&child_env)
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit());
        if state.live_reflow
            && !cfg.display_reflow_shim.is_empty()
            && is_readable_file(Path::new(&cfg.display_reflow_shim))
        {
            let existing = env_nonempty("X86SIM_INSERT").unwrap_or_default();
            let inserted = if existing.is_empty() {
                cfg.display_reflow_shim.clone()
            } else if existing.split(':').any(|p| p == cfg.display_reflow_shim) {
                existing
            } else {
                format!("{existing}:{}", cfg.display_reflow_shim)
            };
            let _ = fs::write(&reflow_marker, format!("{}\n", cfg.display_reflow_shim));
            start_cmd.env("X86SIM_INSERT", inserted);
            state.display_reflow_active = true;
        } else {
            let _ = fs::remove_file(&reflow_marker);
        }
        let st = start_cmd
            .status()
            .map_err(|e| ExitError::new(1, format!("onix-ios: start: {e}")))?;
        if !st.success() {
            return Err(ExitError::silent(st.code().unwrap_or(1)));
        }
    } else {
        eprintln!("onix-ios: {} is already running.", state.dev_slug);
    }

    if !state.no_wait {
        wait_for_device_ready(&x86sim_bin, state, &child_env, already_running, boot_start_epoch);
    }

    // 4b. App lifecycle commands
    if !state.install_path.is_empty() {
        eprintln!(
            "onix-ios: installing '{}' on {}...",
            state.install_path, state.dev_slug
        );
        let st = Command::new(&x86sim_bin)
            .args([
                "x86sim",
                "--phone",
                &state.dev_slug,
                "install",
                &state.install_path,
            ])
            .envs(&child_env)
            .status()
            .map_err(|e| ExitError::new(1, format!("onix-ios: install: {e}")))?;
        if !st.success() {
            return Err(ExitError::silent(st.code().unwrap_or(1)));
        }
        if state.app_bundle_id.is_empty()
            && state.open_url.is_empty()
            && state.open_arg.is_empty()
            && state.uninstall_app.is_empty()
            && !state.list_apps
        {
            return Ok(());
        }
    }

    if !state.uninstall_app.is_empty() {
        eprintln!(
            "onix-ios: uninstalling '{}' from {}...",
            state.uninstall_app, state.dev_slug
        );
        let st = Command::new(&x86sim_bin)
            .args([
                "x86sim",
                "--phone",
                &state.dev_slug,
                "uninstall",
                &state.uninstall_app,
            ])
            .envs(&child_env)
            .status()
            .map_err(|e| ExitError::new(1, format!("onix-ios: uninstall: {e}")))?;
        if !st.success() {
            return Err(ExitError::silent(st.code().unwrap_or(1)));
        }
        return Ok(());
    }

    if state.list_apps {
        let mut args = vec!["x86sim", "--phone", &state.dev_slug, "listapps"];
        if state.json_out {
            args.push("--json");
        }
        cleanup.release_daemon();
        let err = Command::new(&x86sim_bin).args(&args).envs(&child_env).exec();
        return Err(ExitError::new(
            1,
            format!("onix-ios: exec {x86sim_bin}: {err}"),
        ));
    }

    // 4c. File drop, app launch, URL open
    if state.open_arg_kind == "file" && !state.open_arg_target.is_empty() {
        eprintln!(
            "onix-ios: routing file argument '{}' to {}...",
            state.open_arg_target, state.dev_slug
        );
        let mut dargs = vec!["--device".to_string(), state.dev_slug.clone()];
        if !state.app_bundle_id.is_empty() {
            dargs.push("--app".to_string());
            dargs.push(state.app_bundle_id.clone());
        }
        dargs.push("--".to_string());
        dargs.push(state.open_arg_target.clone());
        let _ = cmd_handle_drop(cfg, &dargs);
    }

    let mut app_darwin_pid = String::new();
    if !state.app_bundle_id.is_empty() {
        eprintln!(
            "onix-ios: launching {} on {}...",
            state.app_bundle_id, state.dev_slug
        );
        let launch_out = Command::new(&x86sim_bin)
            .args([
                "x86sim",
                "--phone",
                &state.dev_slug,
                "launch",
                &state.app_bundle_id,
            ])
            .envs(&child_env)
            .output();
        match launch_out {
            Ok(out) if out.status.success() => {
                let text = String::from_utf8_lossy(&out.stdout);
                let tail = text.rsplit(": ").next().unwrap_or("").trim();
                let digits: String = tail.chars().take_while(|c| c.is_ascii_digit()).collect();
                if digits.parse::<u64>().map(|n| n > 0).unwrap_or(false) {
                    app_darwin_pid = digits;
                }
            }
            Ok(out) => {
                let msg = format!(
                    "{}{}",
                    String::from_utf8_lossy(&out.stdout),
                    String::from_utf8_lossy(&out.stderr)
                );
                eprintln!(
                    "onix-ios: launch fallback via openurl app trigger ({})",
                    msg.trim()
                );
                let _ = Command::new(&x86sim_bin)
                    .args([
                        "x86sim",
                        "--phone",
                        &state.dev_slug,
                        "app",
                        &state.app_bundle_id,
                    ])
                    .envs(&child_env)
                    .status();
            }
            Err(e) => {
                eprintln!("onix-ios: launch fallback via openurl app trigger ({e})");
                let _ = Command::new(&x86sim_bin)
                    .args([
                        "x86sim",
                        "--phone",
                        &state.dev_slug,
                        "app",
                        &state.app_bundle_id,
                    ])
                    .envs(&child_env)
                    .status();
            }
        }

        if !state.no_wait && state.app_wait_secs > 0 {
            eprintln!(
                "onix-ios: waiting up to {}s for {} to become frontmost...",
                state.app_wait_secs, state.app_bundle_id
            );
            let ticks = state.app_wait_secs * 2;
            for tick in 0..ticks {
                if app_darwin_pid.is_empty()
                    && tick % 4 == 0
                    && let Ok(out) = Command::new(&x86sim_bin)
                        .args([
                            "x86sim",
                            "--phone",
                            &state.dev_slug,
                            "pidof",
                            &state.app_bundle_id,
                        ])
                        .envs(&child_env)
                        .output()
                {
                    let raw = String::from_utf8_lossy(&out.stdout);
                    let digits: String = raw
                        .trim()
                        .chars()
                        .take_while(|c| c.is_ascii_digit())
                        .collect();
                    if digits.parse::<u64>().map(|n| n > 0).unwrap_or(false) {
                        app_darwin_pid = digits;
                    }
                }
                request_frontmost(&state.dev_dir, &state.frontmost_req, &app_darwin_pid);
                thread::sleep(Duration::from_millis(500));
                let (fm_line1, fm_scenes) =
                    read_frontmost_state(&state.frontmost_file, &app_darwin_pid);
                if state.seamless && !fm_line1.is_empty() {
                    write_frontmost_atomic(&state.seamless_frontmost_file, &fm_line1);
                }
                if fm_line1 == state.app_bundle_id
                    || fm_scenes.parse::<i64>().map(|n| n > 0).unwrap_or(false)
                {
                    break;
                }
            }
        }

        if state.seamless {
            notify_seamless_frontmost(
                &state.daemon_sock,
                &state.dev_slug,
                &state.app_bundle_id,
                &state.seamless_frontmost_file,
            );
        }
    }

    if !state.open_url.is_empty() {
        eprintln!(
            "onix-ios: opening URL '{}' on {}...",
            state.open_url, state.dev_slug
        );
        let st = Command::new(&x86sim_bin)
            .args([
                "x86sim",
                "--phone",
                &state.dev_slug,
                "openurl",
                &state.open_url,
            ])
            .envs(&child_env)
            .status()
            .map_err(|e| ExitError::new(1, format!("onix-ios: openurl: {e}")))?;
        if !st.success() {
            return Err(ExitError::silent(st.code().unwrap_or(1)));
        }
    }

    if state.open_arg_kind == "url" && !state.open_arg_target.is_empty() {
        eprintln!(
            "onix-ios: opening URL argument '{}' on {}...",
            state.open_arg_target, state.dev_slug
        );
        let st = Command::new(&x86sim_bin)
            .args([
                "x86sim",
                "--phone",
                &state.dev_slug,
                "openurl",
                &state.open_arg_target,
            ])
            .envs(&child_env)
            .status()
            .map_err(|e| ExitError::new(1, format!("onix-ios: openurl: {e}")))?;
        if !st.success() {
            return Err(ExitError::silent(st.code().unwrap_or(1)));
        }
    }

    let self_bin = resolve_self_bin(&cfg.self_arg0);
    let mut drop_cmd = format!(
        "{} handle-drop --device {}",
        shell_quote(&self_bin),
        shell_quote(&state.dev_slug)
    );
    if !state.app_bundle_id.is_empty() {
        drop_cmd.push_str(&format!(" --app {}", shell_quote(&state.app_bundle_id)));
    }
    let mut palette_cmd = format!(
        "{} palette --device {}",
        shell_quote(&self_bin),
        shell_quote(&state.dev_slug)
    );
    if !state.app_bundle_id.is_empty() {
        palette_cmd.push_str(&format!(" --app {}", shell_quote(&state.app_bundle_id)));
    }
    let screenshot_cmd = format!("{} handle-screenshot --clipboard", shell_quote(&self_bin));

    if state.resolved_mode == "serve" {
        let host_name = hostname_or_localhost();
        eprintln!("onix-ios: streaming interactive iOS UI at:");
        eprintln!("  http://{}:{}", host_name, state.serve_port);
        eprintln!("  http://127.0.0.1:{}", state.serve_port);
        state.audio.tap_exists = is_unix_socket(Path::new(&state.audio.tap_sock));
        let need_audio = state.audio.bridge_enabled && state.audio.tap_exists;
        if state.stop_on_exit
            || state.terminate_on_exit
            || !state.daemon_acquired_device.is_empty()
            || need_audio
        {
            install_signal_handlers();
            cleanup.arm_lifecycle(state);
            cleanup.audio = AudioSidecar::start(cfg, &state.audio, &child_env);
            let mut ch = Command::new(&x86sim_bin)
                .args([
                    "x86sim",
                    "serve",
                    "--host",
                    &state.serve_host,
                    "--port",
                    &state.serve_port,
                ])
                .envs(&child_env)
                .spawn()
                .map_err(|e| ExitError::new(1, format!("onix-ios: serve: {e}")))?;
            let rc = wait_child_signal_aware(&mut ch);
            drop(cleanup);
            return if rc == 0 {
                Ok(())
            } else {
                Err(ExitError::silent(rc))
            };
        }
        cleanup.release_daemon();
        let err = Command::new(&x86sim_bin)
            .args([
                "x86sim",
                "serve",
                "--host",
                &state.serve_host,
                "--port",
                &state.serve_port,
            ])
            .envs(&child_env)
            .exec();
        return Err(ExitError::new(
            1,
            format!("onix-ios: exec {x86sim_bin}: {err}"),
        ));
    }

    let mut flags = FlagSupportCache::default();

    if state.resolved_mode == "serve-kiosk" {
        let Some(kiosk_bin) = web_kiosk_bin else {
            return Err(ExitError::new(
                1,
                "onix-ios: --serve-kiosk requires onix-x86sim-web-kiosk (not available in this build or on PATH); use --serve for the built-in browser stream.",
            ));
        };
        let res = run_serve_kiosk(
            ServeKioskCtx {
                cfg,
                state,
                cleanup: &mut cleanup,
                x86sim_bin,
                kiosk_bin: &kiosk_bin,
                child_env: &child_env,
                drop_cmd: &drop_cmd,
                app_darwin_pid,
            },
            &mut flags,
        );
        drop(cleanup);
        return res;
    }

    // 5. Wayland window mode
    let active_ring = wait_for_ring(&state.ring_path, &state.shm_ring)?;
    // Re-probe Display 0 simfb-ctrl.sock after boot BEFORE spawning surface bridge or window client
    reprobe_display_ctl_sock(cfg, state);
    install_signal_handlers();
    cleanup.arm_lifecycle(state);

    let splash_ppm = build_splash_ppm(state);
    let launch_bin = resolve_tool_bin(&cfg.launch_bin, "onix-ios-launch")
        .unwrap_or_else(|| cfg.launch_bin.clone());
    let bridge_bin = resolve_tool_bin(&cfg.bridge_bin, "onix-x86sim-surface-bridge")
        .unwrap_or_else(|| cfg.bridge_bin.clone());

    let mut use_direct_sfbr = state.direct_sfbr && flags.supports(&launch_bin, "--sfbr-ring");
    if state.dynamic_resize
        && use_direct_sfbr
        && !flags.supports(&launch_bin, "--dynamic-resize")
        && flags.supports(&bridge_bin, "--dynamic-resize")
    {
        use_direct_sfbr = false;
    }

    let mut launch_args: Vec<String>;

    if use_direct_sfbr {
        launch_args = vec![
            "--backend".to_string(),
            "x86sim".to_string(),
            "--sfbr-ring".to_string(),
            active_ring,
            "--title".to_string(),
            state.title.clone(),
            "--width".to_string(),
            state.width.to_string(),
            "--height".to_string(),
            state.height.to_string(),
            "--fps".to_string(),
            state.fps.to_string(),
        ];
        if is_socket_or_symlink(Path::new(&state.hid_sock)) {
            launch_args.push("--hid-sock".to_string());
            launch_args.push(state.hid_sock.clone());
        }
        if !state.app_id.is_empty() {
            launch_args.push("--app-id".to_string());
            launch_args.push(state.app_id.clone());
        }
        if state.trim_chrome {
            launch_args.push("--trim-chrome".to_string());
        }
        if !state.crop.is_empty() {
            launch_args.push("--crop".to_string());
            launch_args.push(state.crop.clone());
        }
        if state.rotate_explicit {
            launch_args.push("--rotate".to_string());
            launch_args.push(state.rotate.to_string());
        } else if state.landscape {
            launch_args.push("--landscape".to_string());
        }
        if state.ctrl_as_cmd {
            launch_args.push("--ctrl-as-cmd".to_string());
        } else {
            launch_args.push("--no-ctrl-as-cmd".to_string());
        }
        if flags.supports(&launch_bin, "--input-mode") {
            launch_args.push("--input-mode".to_string());
            launch_args.push(state.resolved_input_mode.clone());
        }
        if state.hwkb && flags.supports(&launch_bin, "--hwkb") {
            launch_args.push("--hwkb".to_string());
        } else if !state.hwkb && flags.supports(&launch_bin, "--no-hwkb") {
            launch_args.push("--no-hwkb".to_string());
        }
        if flags.supports(&launch_bin, "--on-drop-cmd") {
            launch_args.push("--on-drop-cmd".to_string());
            launch_args.push(drop_cmd);
        }
        append_wayland_common_tail(
            state,
            &launch_bin,
            &splash_ppm,
            &palette_cmd,
            &screenshot_cmd,
            &mut flags,
            &mut launch_args,
        );
    } else {
        let _ = fs::remove_file(&state.win_sock);
        cleanup.win_sock = state.win_sock.clone();
        cleanup.surface_bridge = Some(spawn_surface_bridge(
            &BridgeSpawnCtx {
                state,
                bridge_bin: &bridge_bin,
                active_ring: &active_ring,
                drop_cmd: &drop_cmd,
                palette_cmd: &palette_cmd,
                screenshot_cmd: &screenshot_cmd,
                child_env: &child_env,
            },
            &mut flags,
        )?);
        launch_args = vec![
            "--backend".to_string(),
            "x86sim".to_string(),
            "--socket".to_string(),
            state.win_sock.clone(),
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
        append_wayland_common_tail(
            state,
            &launch_bin,
            &splash_ppm,
            &palette_cmd,
            &screenshot_cmd,
            &mut flags,
            &mut launch_args,
        );
    }

    if !state.headless_verify.is_empty() {
        launch_args.push("--headless-verify".to_string());
        launch_args.push(state.headless_verify.clone());
    }
    if !state.summary_file.is_empty() {
        launch_args.push("--summary-file".to_string());
        launch_args.push(state.summary_file.clone());
    }

    prepare_window_client_args(
        cfg,
        state,
        &launch_bin,
        &splash_ppm,
        &mut flags,
        &mut launch_args,
        &mut child_env,
    );

    cleanup.audio = AudioSidecar::start(cfg, &state.audio, &child_env);
    let kiosk_closed = Arc::new(AtomicBool::new(false));

    let mut launch_child = Command::new(&launch_bin)
        .args(&launch_args)
        .envs(&child_env)
        .spawn()
        .map_err(|e| ExitError::new(1, format!("onix-ios: spawn {launch_bin}: {e}")))?;

    if state.headless_verify.is_empty() {
        if state.clipboard_sync && env_nonempty("WAYLAND_DISPLAY").is_some() {
            cleanup.clipboard_thread = Some(spawn_clipboard_sync_thread(
                x86sim_bin.clone(),
                state.dev_slug.clone(),
                Arc::clone(&cleanup.bg_stop),
            ));
        }
        if !state.kiosk_mode.is_empty() {
            cleanup.kiosk_thread = Some(spawn_kiosk_watcher_thread(KioskWatcherParams {
                x86sim_bin,
                dev_slug: state.dev_slug.clone(),
                dev_dir: state.dev_dir.clone(),
                frontmost_file: state.frontmost_file.clone(),
                frontmost_req: state.frontmost_req.clone(),
                seamless: state.seamless,
                seamless_frontmost_file: state.seamless_frontmost_file.clone(),
                app_bundle_id: state.app_bundle_id.clone(),
                kiosk_mode: state.kiosk_mode.clone(),
                initial_darwin_pid: app_darwin_pid,
                target_pid: launch_child.id() as libc::pid_t,
                stop: Arc::clone(&cleanup.bg_stop),
                kiosk_closed: Arc::clone(&kiosk_closed),
            }));
        }
    }

    let rc = wait_child_signal_aware(&mut launch_child);
    drop(cleanup);
    if kiosk_closed.load(Ordering::SeqCst) || rc == 0 {
        Ok(())
    } else {
        Err(ExitError::silent(rc))
    }
}
