// SPDX-License-Identifier: Apache-2.0

//! Argument assembly, `--dry-run` JSON plan serialization, and backend process
//! execution (`x86sim`, `--dmabuf`, `xnulinux`, `vphone`, and `remote-mac`).

use std::fs;
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicI32, AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::cli::{CliError, LaunchArgs, bash_printf_q, normalize_json_number};
use crate::resolve::{Env, ResolvedLaunch, find_in_path, is_executable, is_socket, resolve_bridge_bin};

static CHILD_PIDS: [AtomicI32; 2] = [AtomicI32::new(0), AtomicI32::new(0)];
static TERM_SIGNAL: AtomicI32 = AtomicI32::new(0);
static TEMP_DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

extern "C" fn handle_term_signal(sig: libc::c_int) {
    TERM_SIGNAL.store(sig, Ordering::Relaxed);
    for slot in &CHILD_PIDS {
        let pid = slot.load(Ordering::Acquire);
        if pid > 0 {
            // SAFETY: `kill(2)` is async-signal-safe and `pid` is a live child PID.
            unsafe {
                libc::kill(pid, libc::SIGTERM);
            }
        }
    }
}

fn install_signal_handlers() {
    TERM_SIGNAL.store(0, Ordering::Relaxed);
    // SAFETY: Installing an async-signal-safe `SIGINT`/`SIGTERM` handler via POSIX `sigaction(2)`.
    unsafe {
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = handle_term_signal as *const () as usize;
        sa.sa_flags = libc::SA_RESTART;
        libc::sigemptyset(&mut sa.sa_mask);
        libc::sigaction(libc::SIGINT, &sa, std::ptr::null_mut());
        libc::sigaction(libc::SIGTERM, &sa, std::ptr::null_mut());
    }
}

struct RegisteredChild {
    slot: usize,
    child: Option<Child>,
}

impl RegisteredChild {
    fn new(slot: usize, child: Child) -> Self {
        let pid = i32::try_from(child.id()).unwrap_or(0);
        CHILD_PIDS[slot].store(pid, Ordering::Release);
        Self {
            slot,
            child: Some(child),
        }
    }

    fn pid(&self) -> Option<i32> {
        self.child.as_ref().and_then(|c| i32::try_from(c.id()).ok())
    }

    fn try_wait(&mut self) -> std::io::Result<Option<ExitStatus>> {
        let Some(child) = self.child.as_mut() else {
            return Ok(None);
        };
        let res = child.try_wait()?;
        if res.is_some() {
            CHILD_PIDS[self.slot].store(0, Ordering::Release);
            self.child = None;
        }
        Ok(res)
    }

    fn wait_or_terminate(&mut self) -> i32 {
        loop {
            match self.try_wait() {
                Ok(Some(status)) => return exit_code_from_status(status),
                Ok(None) => {
                    let sig = TERM_SIGNAL.load(Ordering::Relaxed);
                    if sig != 0 {
                        self.terminate_and_wait();
                        return 128 + sig;
                    }
                    thread::sleep(Duration::from_millis(20));
                }
                Err(_) => return 1,
            }
        }
    }

    fn terminate_and_wait(&mut self) {
        if let Some(pid) = self.pid()
            && pid > 0
        {
            // SAFETY: Sending `SIGTERM` to a known un-reaped child process.
            unsafe {
                libc::kill(pid, libc::SIGTERM);
            }
        }
        if let Some(mut child) = self.child.take() {
            let deadline = Instant::now() + Duration::from_millis(1500);
            let mut exited = false;
            loop {
                match child.try_wait() {
                    Ok(Some(_)) | Err(_) => {
                        exited = true;
                        break;
                    }
                    Ok(None) => {
                        if Instant::now() >= deadline {
                            break;
                        }
                        thread::sleep(Duration::from_millis(20));
                    }
                }
            }
            if !exited {
                let _ = child.kill();
                let _ = child.wait();
            }
            CHILD_PIDS[self.slot].store(0, Ordering::Release);
        }
    }
}

impl Drop for RegisteredChild {
    fn drop(&mut self) {
        self.terminate_and_wait();
    }
}

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn create(base_tmp: &str, prefix: &str) -> std::io::Result<Self> {
        let pid = std::process::id();
        let base = Path::new(base_tmp);
        for _ in 0..1024 {
            let seq = TEMP_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
            let candidate = base.join(format!("{prefix}.{pid}.{seq}"));
            let mut builder = fs::DirBuilder::new();
            builder.mode(0o700);
            match builder.create(&candidate) {
                Ok(()) => return Ok(Self(candidate)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "failed to allocate unique temporary directory",
        ))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn exit_code_from_status(status: ExitStatus) -> i32 {
    if let Some(code) = status.code() {
        return code;
    }
    if let Some(sig) = status.signal() {
        return 128 + sig;
    }
    1
}

/// JSON output structure for `onix-ios-launch --dry-run`.
#[derive(Debug, Clone, Serialize)]
pub struct DryRunPlan {
    pub ok: bool,
    pub requested_backend: String,
    pub resolved_backend: String,
    pub resolver: String,
    pub host: String,
    pub socket: String,
    pub sfbr_ring: String,
    pub sfbr_ring_inner: String,
    pub duo_auto_fold: bool,
    pub hid_sock: String,
    pub display_ctl_sock: String,
    pub display_id: u8,
    pub dmabuf: bool,
    pub bundle_id: String,
    pub app_bundle_id: String,
    pub app_id: String,
    pub crop: String,
    pub trim_chrome: bool,
    pub rotate: String,
    pub landscape: bool,
    pub input_mode: String,
    pub hwkb: Option<bool>,
    pub hide_host_cursor: Option<bool>,
    pub gamepad: Option<bool>,
    pub splash_icon: String,
    pub splash_text: String,
    pub auto_orientation: bool,
    pub borderless: bool,
    pub always_on_top: bool,
    pub fullscreen: bool,
    pub opacity: f64,
    pub wayland_native: bool,
    pub seamless: bool,
    pub icon_file: String,
    pub frontmost_file: String,
    pub auto_close_on_exit: Option<bool>,
    pub decoration: String,
    pub curtain_bg: String,
    pub activation_token: String,
    pub native_cursor_shape: Option<bool>,
    pub drop_dir: String,
    pub primary_selection: Option<bool>,
    pub window_client: String,
    pub window_argv: Vec<String>,
    pub on_screenshot_cmd: String,
    pub on_palette_cmd: String,
    pub save_screenshot: String,
}

fn push_opt(args: &mut Vec<String>, flag: &str, val: &str) {
    if !val.is_empty() {
        args.push(flag.to_string());
        args.push(val.to_string());
    }
}

fn push_tri(args: &mut Vec<String>, val: Option<bool>, pos: &str, neg: &str) {
    match val {
        Some(true) => args.push(pos.to_string()),
        Some(false) => args.push(neg.to_string()),
        None => {}
    }
}

/// Builds the common window client argument vector (`WIN_ARGS`).
pub fn build_win_args(resolved: &ResolvedLaunch) -> Vec<String> {
    let cfg = &resolved.args;
    let mut args = vec![
        "--app-id".to_string(),
        cfg.app_id.clone(),
        "--title".to_string(),
        cfg.title.clone(),
        "--width".to_string(),
        cfg.width.clone(),
        "--height".to_string(),
        cfg.height.clone(),
    ];

    push_opt(&mut args, "--crop", &cfg.crop);
    if cfg.trim_chrome {
        args.push("--trim-chrome".to_string());
    }
    push_opt(&mut args, "--trim-top-pct", &cfg.trim_top_pct);
    push_opt(&mut args, "--trim-bottom-pct", &cfg.trim_bottom_pct);
    push_opt(&mut args, "--rotate", &cfg.rotate);
    if cfg.landscape {
        args.push("--landscape".to_string());
    }
    push_tri(&mut args, cfg.ctrl_as_cmd, "--ctrl-as-cmd", "--no-ctrl-as-cmd");
    push_opt(&mut args, "--input-mode", &cfg.input_mode);
    push_tri(&mut args, cfg.hwkb, "--hwkb", "--no-hwkb");
    push_tri(
        &mut args,
        cfg.hide_host_cursor,
        "--hide-host-cursor",
        "--show-host-cursor",
    );
    push_tri(&mut args, cfg.gamepad, "--gamepad", "--no-gamepad");
    push_opt(&mut args, "--splash-icon", &cfg.splash_icon);
    push_opt(&mut args, "--splash-text", &cfg.splash_text);
    push_tri(
        &mut args,
        cfg.auto_orientation,
        "--auto-orientation",
        "--no-auto-orientation",
    );
    push_opt(&mut args, "--on-drop-cmd", &cfg.on_drop_cmd);
    push_opt(&mut args, "--on-screenshot-cmd", &cfg.on_screenshot_cmd);
    push_opt(&mut args, "--on-palette-cmd", &cfg.on_palette_cmd);
    push_opt(&mut args, "--save-screenshot", &cfg.save_screenshot);
    if cfg.borderless {
        args.push("--borderless".to_string());
    }
    if cfg.always_on_top {
        args.push("--always-on-top".to_string());
    }
    if cfg.fullscreen {
        args.push("--fullscreen".to_string());
    }
    push_opt(&mut args, "--opacity", &cfg.opacity);
    push_opt(&mut args, "--headless-verify", &cfg.headless_verify);
    push_opt(&mut args, "--summary-file", &cfg.summary_file);

    let is_wl_client = cfg.wayland_native
        || resolved
            .window_bin
            .file_name()
            .and_then(|n| n.to_str())
            == Some("onix-ios-window-wl");

    if is_wl_client {
        push_opt(&mut args, "--display-ctl-sock", &cfg.display_ctl_sock);
        push_opt(&mut args, "--display-id", &cfg.display_id);
        push_opt(&mut args, "--min-display-scale", &cfg.min_display_scale);
        push_opt(&mut args, "--resize-debounce-ms", &cfg.resize_debounce_ms);
        push_opt(&mut args, "--sfbr-ring-inner", &cfg.sfbr_ring_inner);
        push_tri(
            &mut args,
            cfg.duo_auto_fold,
            "--duo-auto-fold",
            "--no-duo-auto-fold",
        );
        push_tri(&mut args, cfg.stretch, "--stretch", "--no-stretch");
        if cfg.seamless {
            args.push("--seamless".to_string());
        }
        push_opt(&mut args, "--app-bundle-id", &cfg.app_bundle_id);
        push_opt(&mut args, "--icon-file", &cfg.icon_file);
        push_opt(&mut args, "--frontmost-file", &cfg.frontmost_file);
        push_tri(
            &mut args,
            cfg.auto_close_on_exit,
            "--auto-close-on-exit",
            "--no-auto-close-on-exit",
        );
        push_opt(&mut args, "--decoration", &cfg.decoration);
        push_opt(&mut args, "--curtain-bg", &cfg.curtain_bg);
        push_opt(&mut args, "--activation-token", &cfg.activation_token);
        push_tri(
            &mut args,
            cfg.native_cursor_shape,
            "--native-cursor-shape",
            "--no-native-cursor-shape",
        );
        push_opt(&mut args, "--drop-dir", &cfg.drop_dir);
        push_tri(
            &mut args,
            cfg.primary_selection,
            "--primary-selection",
            "--no-primary-selection",
        );
    }

    if cfg.verbose {
        args.push("--verbose".to_string());
    }

    args
}

/// Builds the `--dry-run` JSON plan, validating the backend name.
pub fn build_dry_run_plan(resolved: &ResolvedLaunch) -> Result<DryRunPlan, CliError> {
    let cfg = &resolved.args;
    match cfg.backend.as_str() {
        "" | "remote-mac" | "xnulinux" | "x86sim" | "vphone" => {}
        _ => {
            return Err(CliError::msg(
                2,
                "onix-ios-launch: --backend must be 'auto', 'remote-mac', 'xnulinux', 'x86sim', or 'vphone'",
            ));
        }
    }

    let window_client = if cfg.wayland_native {
        "onix-ios-window-wl".to_string()
    } else {
        "onix-ios-window".to_string()
    };

    let mut window_argv = vec![window_client.clone()];
    if cfg.backend == "x86sim" && !cfg.sfbr_ring.is_empty() && !cfg.dmabuf_mode {
        window_argv.push("--sfbr-ring".to_string());
        window_argv.push(cfg.sfbr_ring.clone());
        push_opt(&mut window_argv, "--hid-sock", &cfg.hid_sock);
        if cfg.fps_set {
            window_argv.push("--fps".to_string());
            window_argv.push(cfg.fps.clone());
        }
    } else if !cfg.socket_path.is_empty() {
        window_argv.push("--socket".to_string());
        window_argv.push(cfg.socket_path.clone());
    }
    window_argv.extend(build_win_args(resolved));

    let opacity = if cfg.opacity.is_empty() {
        1.0
    } else {
        normalize_json_number(&cfg.opacity)
            .parse::<f64>()
            .unwrap_or(1.0)
    };
    let display_id = if cfg.display_id.is_empty() {
        0
    } else {
        cfg.display_id.parse::<u8>().unwrap_or(0)
    };

    Ok(DryRunPlan {
        ok: true,
        requested_backend: resolved.requested_backend.clone(),
        resolved_backend: cfg.backend.clone(),
        resolver: resolved.backend_resolver.clone(),
        host: cfg.host.clone(),
        socket: cfg.socket_path.clone(),
        sfbr_ring: cfg.sfbr_ring.clone(),
        sfbr_ring_inner: cfg.sfbr_ring_inner.clone(),
        duo_auto_fold: cfg.duo_auto_fold == Some(true),
        hid_sock: cfg.hid_sock.clone(),
        display_ctl_sock: cfg.display_ctl_sock.clone(),
        display_id,
        dmabuf: cfg.dmabuf_mode,
        bundle_id: cfg.bundle_id.clone(),
        app_bundle_id: cfg.app_bundle_id.clone(),
        app_id: cfg.app_id.clone(),
        crop: cfg.crop.clone(),
        trim_chrome: cfg.trim_chrome,
        rotate: cfg.rotate.clone(),
        landscape: cfg.landscape,
        input_mode: if cfg.input_mode.is_empty() {
            "auto".to_string()
        } else {
            cfg.input_mode.clone()
        },
        hwkb: cfg.hwkb,
        hide_host_cursor: cfg.hide_host_cursor,
        gamepad: cfg.gamepad,
        splash_icon: cfg.splash_icon.clone(),
        splash_text: cfg.splash_text.clone(),
        auto_orientation: cfg.auto_orientation == Some(true),
        borderless: cfg.borderless,
        always_on_top: cfg.always_on_top,
        fullscreen: cfg.fullscreen,
        opacity,
        wayland_native: cfg.wayland_native,
        seamless: cfg.seamless,
        icon_file: cfg.icon_file.clone(),
        frontmost_file: cfg.frontmost_file.clone(),
        auto_close_on_exit: cfg.auto_close_on_exit,
        decoration: cfg.decoration.clone(),
        curtain_bg: cfg.curtain_bg.clone(),
        activation_token: cfg.activation_token.clone(),
        native_cursor_shape: cfg.native_cursor_shape,
        drop_dir: cfg.drop_dir.clone(),
        primary_selection: cfg.primary_selection,
        window_client,
        window_argv,
        on_screenshot_cmd: cfg.on_screenshot_cmd.clone(),
        on_palette_cmd: cfg.on_palette_cmd.clone(),
        save_screenshot: cfg.save_screenshot.clone(),
    })
}

/// Builds the argument list passed to `onix-x86sim-surface-bridge` in `--dmabuf` mode.
pub fn build_dmabuf_bridge_args(cfg: &LaunchArgs, bridge_sock: &Path) -> Vec<String> {
    let mut args = vec![
        "--socket".to_string(),
        bridge_sock.to_string_lossy().into_owned(),
        "--once".to_string(),
        "--ring".to_string(),
        cfg.sfbr_ring.clone(),
        "--dmabuf-mode".to_string(),
        "--title".to_string(),
        cfg.title.clone(),
    ];
    push_opt(&mut args, "--hid-sock", &cfg.hid_sock);
    if cfg.fps_set {
        args.push("--fps".to_string());
        args.push(cfg.fps.clone());
    }
    push_opt(&mut args, "--crop", &cfg.crop);
    if cfg.trim_chrome {
        args.push("--trim-chrome".to_string());
    }
    push_opt(&mut args, "--trim-top-pct", &cfg.trim_top_pct);
    push_opt(&mut args, "--trim-bottom-pct", &cfg.trim_bottom_pct);
    push_opt(&mut args, "--rotate", &cfg.rotate);
    if cfg.landscape {
        args.push("--landscape".to_string());
    }
    push_tri(&mut args, cfg.ctrl_as_cmd, "--ctrl-as-cmd", "--no-ctrl-as-cmd");
    if !cfg.input_mode.is_empty() && cfg.input_mode != "auto" {
        args.push("--input-mode".to_string());
        args.push(cfg.input_mode.clone());
    }
    push_tri(&mut args, cfg.hwkb, "--hwkb", "--no-hwkb");
    push_tri(
        &mut args,
        cfg.auto_orientation,
        "--auto-orientation",
        "--no-auto-orientation",
    );
    // Avoid double hook invocation: the window client (`onix-ios-window-wl` /
    // `onix-ios-window`) already invokes `--on-screenshot-cmd` and
    // `--on-palette-cmd` locally; `onix-ios-window-wl` also invokes
    // `--on-drop-cmd` locally, whereas SDL2 `onix-ios-window` delegates
    // socket-mode `drop_file` events to the bridge.
    if !cfg.wayland_native {
        push_opt(&mut args, "--on-drop-cmd", &cfg.on_drop_cmd);
    }
    if !cfg.display_ctl_sock.is_empty() && !cfg.wayland_native {
        args.push("--simfb-ctrl-sock".to_string());
        args.push(cfg.display_ctl_sock.clone());
    }
    args
}

/// Standard RFC 4648 base64 encoder with `=` padding and no line breaks.
pub fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = if chunk.len() > 1 {
            u32::from(chunk[1])
        } else {
            0
        };
        let b2 = if chunk.len() > 2 {
            u32::from(chunk[2])
        } else {
            0
        };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// Constructs the safely quoted remote shell command for `remote-mac`.
pub fn build_remote_cmd(cfg: &LaunchArgs) -> String {
    let mut remote_args = vec![
        "stream".to_string(),
        "--fps".to_string(),
        cfg.fps.clone(),
        "--scale".to_string(),
        cfg.scale.clone(),
        "--format".to_string(),
        cfg.format.clone(),
    ];
    if cfg.synthetic_test {
        remote_args.push("--synthetic-test".to_string());
    }
    if !cfg.bundle_id.is_empty() {
        remote_args.push("--bundle-id".to_string());
        remote_args.push(cfg.bundle_id.clone());
    } else if !cfg.app_path.is_empty() {
        remote_args.push("--app".to_string());
        remote_args.push(cfg.app_path.clone());
    } else if !cfg.window_id.is_empty() {
        remote_args.push("--window-id".to_string());
        remote_args.push(cfg.window_id.clone());
    }

    let mut quoted_args = String::new();
    for arg in &remote_args {
        quoted_args.push(' ');
        quoted_args.push_str(&bash_printf_q(arg));
    }

    if !cfg.host_bin.is_empty() {
        format!("exec {}{}", bash_printf_q(&cfg.host_bin), quoted_args)
    } else {
        format!(
            "export PATH=\"/nix/var/nix/profiles/default/bin:/run/current-system/sw/bin:$HOME/.nix-profile/bin:$HOME/.local/bin:/usr/bin:/bin\"; \
             BIN=$(command -v onix-ios-window-host || true); \
             if [ -z \"$BIN\" ]; then echo 'onix-ios-launch: onix-ios-window-host not found on remote macOS host (install packages.aarch64-darwin.onix-ios-window-host or pass --host-bin)' >&2; exit 127; fi; \
             exec \"$BIN\"{quoted_args}"
        )
    }
}

fn exec_replace(bin: &Path, args: &[String]) -> CliError {
    let err = Command::new(bin).args(args).exec();
    CliError::msg(
        1,
        format!("onix-ios-launch: failed to exec {}: {err}", bin.display()),
    )
}

fn run_x86sim_dmabuf(
    resolved: &ResolvedLaunch,
    win_args: &[String],
    sibling_dirs: &[PathBuf],
    env: &dyn Env,
) -> Result<i32, CliError> {
    let cfg = &resolved.args;
    let bridge_bin = resolve_bridge_bin(sibling_dirs, env);
    let Some(bridge_bin) = bridge_bin.filter(|p| is_executable(p)) else {
        return Err(CliError::msg(
            1,
            "onix-ios-launch: --dmabuf with --sfbr-ring requires onix-x86sim-surface-bridge on PATH (or ONIX_X86SIM_BRIDGE_BIN)",
        ));
    };

    let tmp_base = env.get_non_empty("TMPDIR").unwrap_or_else(|| "/tmp".to_string());
    let temp_dir = TempDirGuard::create(&tmp_base, "onix-ios-dmabuf").map_err(|e| {
        CliError::msg(
            1,
            format!("onix-ios-launch: failed to create temporary directory: {e}"),
        )
    })?;
    let bridge_sock = temp_dir.path().join("bridge.sock");

    install_signal_handlers();

    let bridge_args = build_dmabuf_bridge_args(cfg, &bridge_sock);
    let bridge_child = Command::new(&bridge_bin)
        .args(&bridge_args)
        .spawn()
        .map_err(|e| {
            CliError::msg(
                1,
                format!(
                    "onix-ios-launch: failed to start {}: {e}",
                    bridge_bin.display()
                ),
            )
        })?;
    let mut bridge_guard = RegisteredChild::new(0, bridge_child);

    for _ in 0..100 {
        if is_socket(&bridge_sock) {
            break;
        }
        if matches!(bridge_guard.try_wait(), Ok(Some(_))) {
            break;
        }
        if TERM_SIGNAL.load(Ordering::Relaxed) != 0 {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }

    if !is_socket(&bridge_sock) {
        bridge_guard.terminate_and_wait();
        return Err(CliError::msg(
            1,
            format!(
                "onix-ios-launch: onix-x86sim-surface-bridge failed to bind {}",
                bridge_sock.display()
            ),
        ));
    }

    let mut full_win_args = vec![
        "--socket".to_string(),
        bridge_sock.to_string_lossy().into_owned(),
    ];
    full_win_args.extend_from_slice(win_args);

    let win_child = Command::new(&resolved.window_bin)
        .args(&full_win_args)
        .spawn()
        .map_err(|e| {
            CliError::msg(
                1,
                format!(
                    "onix-ios-launch: failed to start {}: {e}",
                    resolved.window_bin.display()
                ),
            )
        })?;
    let mut win_guard = RegisteredChild::new(1, win_child);

    let win_rc = win_guard.wait_or_terminate();

    // Wait briefly for `--once` bridge to exit cleanly after window disconnect;
    // terminate if it lingers or a termination signal arrived.
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline && TERM_SIGNAL.load(Ordering::Relaxed) == 0 {
        match bridge_guard.try_wait() {
            Ok(Some(_)) | Err(_) => break,
            Ok(None) => thread::sleep(Duration::from_millis(20)),
        }
    }
    bridge_guard.terminate_and_wait();

    Ok(win_rc)
}

fn run_remote_mac(
    resolved: &ResolvedLaunch,
    win_args: &[String],
    env: &dyn Env,
) -> Result<i32, CliError> {
    let cfg = &resolved.args;
    let remote_cmd = build_remote_cmd(cfg);
    let b64_cmd = base64_encode(remote_cmd.as_bytes());
    let ssh_remote = format!(
        "/bin/bash -c 'eval \"$(printf %s {b64_cmd} | /usr/bin/base64 -d)\"'"
    );

    let (host2win_rd, host2win_wr) = std::io::pipe().map_err(|e| {
        CliError::msg(1, format!("onix-ios-launch: failed to create pipe: {e}"))
    })?;
    let (win2host_rd, win2host_wr) = std::io::pipe().map_err(|e| {
        CliError::msg(1, format!("onix-ios-launch: failed to create pipe: {e}"))
    })?;

    install_signal_handlers();

    let ssh_bin = find_in_path("ssh", env).unwrap_or_else(|| PathBuf::from("ssh"));
    let ssh_child = Command::new(&ssh_bin)
        .args([
            "-T",
            "-o",
            "BatchMode=yes",
            "-o",
            "ServerAliveInterval=15",
            &cfg.host,
            &ssh_remote,
        ])
        .stdin(Stdio::from(win2host_rd))
        .stdout(Stdio::from(host2win_wr))
        .spawn()
        .map_err(|e| {
            CliError::msg(1, format!("onix-ios-launch: failed to spawn ssh: {e}"))
        })?;
    let mut ssh_guard = RegisteredChild::new(0, ssh_child);

    let win_child = Command::new(&resolved.window_bin)
        .args(win_args)
        .stdin(Stdio::from(host2win_rd))
        .stdout(Stdio::from(win2host_wr))
        .spawn()
        .map_err(|e| {
            CliError::msg(
                1,
                format!(
                    "onix-ios-launch: failed to spawn {}: {e}",
                    resolved.window_bin.display()
                ),
            )
        })?;
    let mut win_guard = RegisteredChild::new(1, win_child);

    let win_rc = win_guard.wait_or_terminate();

    // Allow remote host up to ~1s to consume `{"type":"quit"}` and exit cleanly.
    for _ in 0..10 {
        if matches!(ssh_guard.try_wait(), Ok(Some(_))) {
            break;
        }
        if TERM_SIGNAL.load(Ordering::Relaxed) != 0 {
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }
    ssh_guard.terminate_and_wait();

    Ok(win_rc)
}

/// Validates runtime preconditions and launches the selected backend.
pub fn execute_launch(
    resolved: &ResolvedLaunch,
    sibling_dirs: &[PathBuf],
    env: &dyn Env,
) -> Result<i32, CliError> {
    let cfg = &resolved.args;

    if !is_executable(&resolved.window_bin) {
        let msg = if cfg.wayland_native {
            format!(
                "onix-ios-launch: onix-ios-window-wl binary not found or not executable: {} (set ONIX_IOS_WINDOW_WL_BIN or install onix-ios-window-wl)",
                resolved.window_bin.display()
            )
        } else {
            format!(
                "onix-ios-launch: onix-ios-window binary not found or not executable: {}",
                resolved.window_bin.display()
            )
        };
        return Err(CliError::msg(1, msg));
    }

    let win_args = build_win_args(resolved);

    match cfg.backend.as_str() {
        "x86sim" => {
            if !cfg.sfbr_ring.is_empty() && !cfg.socket_path.is_empty() {
                return Err(CliError::msg(
                    2,
                    "onix-ios-launch: --sfbr-ring and --socket are mutually exclusive",
                ));
            }
            if !cfg.sfbr_ring.is_empty() && cfg.dmabuf_mode {
                run_x86sim_dmabuf(resolved, &win_args, sibling_dirs, env)
            } else if !cfg.sfbr_ring.is_empty() {
                let mut direct_args = vec!["--sfbr-ring".to_string(), cfg.sfbr_ring.clone()];
                push_opt(&mut direct_args, "--hid-sock", &cfg.hid_sock);
                if cfg.fps_set {
                    direct_args.push("--fps".to_string());
                    direct_args.push(cfg.fps.clone());
                }
                direct_args.extend(win_args);
                Err(exec_replace(&resolved.window_bin, &direct_args))
            } else if !cfg.socket_path.is_empty() {
                let mut sock_args = vec!["--socket".to_string(), cfg.socket_path.clone()];
                sock_args.extend(win_args);
                Err(exec_replace(&resolved.window_bin, &sock_args))
            } else {
                Err(CliError::msg(
                    2,
                    "onix-ios-launch: --socket <PATH> or --sfbr-ring <PATH> is required for --backend x86sim",
                ))
            }
        }
        "xnulinux" | "vphone" => {
            if cfg.socket_path.is_empty() {
                return Err(CliError::msg(
                    2,
                    format!(
                        "onix-ios-launch: --socket <PATH> is required for --backend {}",
                        cfg.backend
                    ),
                ));
            }
            let mut sock_args = vec!["--socket".to_string(), cfg.socket_path.clone()];
            sock_args.extend(win_args);
            Err(exec_replace(&resolved.window_bin, &sock_args))
        }
        "remote-mac" => {
            if cfg.host.is_empty() {
                return Err(CliError::msg(
                    2,
                    "onix-ios-launch: --host <HOST> is required for --backend remote-mac",
                ));
            }
            if !cfg.synthetic_test
                && cfg.bundle_id.is_empty()
                && cfg.app_path.is_empty()
                && cfg.window_id.is_empty()
            {
                return Err(CliError::msg(
                    2,
                    "onix-ios-launch: specify one of --bundle-id, --app, --window-id, or --synthetic-test",
                ));
            }
            run_remote_mac(resolved, &win_args, env)
        }
        _ => Err(CliError::msg_with_usage(
            2,
            "onix-ios-launch: --backend must be 'auto', 'remote-mac', 'xnulinux', 'x86sim', or 'vphone'",
        )),
    }
}
