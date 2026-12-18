// SPDX-License-Identifier: Apache-2.0

//! `.desktop` entry generation for `onix-ios-launch install-desktop`.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use crate::cli::{CliError, InstallDesktopArgs, bash_printf_q, sanitize_id};
use crate::resolve::{Env, find_in_path};

fn resolve_exec_bin(raw: &str, env: &dyn Env) -> String {
    if raw.starts_with('/') {
        return raw.to_string();
    }
    if !raw.contains('/') {
        if let Some(found) = find_in_path(raw, env) {
            return found.to_string_lossy().into_owned();
        }
        if let Ok(exe) = std::env::current_exe() {
            return exe.to_string_lossy().into_owned();
        }
    }
    let p = Path::new(raw);
    let parent = p.parent().unwrap_or_else(|| Path::new("."));
    let parent_dir = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    let abs_parent = parent_dir
        .canonicalize()
        .or_else(|_| std::env::current_dir().map(|cwd| cwd.join(parent_dir)))
        .unwrap_or_else(|_| parent_dir.to_path_buf());
    match p.file_name() {
        Some(name) => abs_parent.join(name).to_string_lossy().into_owned(),
        None => abs_parent.to_string_lossy().into_owned(),
    }
}

fn push_kv(out: &mut String, flag: &str, val: &str) {
    if !val.is_empty() {
        out.push(' ');
        out.push_str(flag);
        out.push(' ');
        out.push_str(&bash_printf_q(val));
    }
}

fn push_tri(out: &mut String, state: Option<bool>, pos: &str, neg: &str) {
    match state {
        Some(true) => {
            out.push(' ');
            out.push_str(pos);
        }
        Some(false) => {
            out.push(' ');
            out.push_str(neg);
        }
        None => {}
    }
}

fn build_extra_flags(cfg: &InstallDesktopArgs) -> String {
    let mut extra = String::new();
    push_kv(&mut extra, "--sfbr-ring-inner", &cfg.sfbr_ring_inner);
    push_tri(
        &mut extra,
        cfg.duo_auto_fold,
        "--duo-auto-fold",
        "--no-duo-auto-fold",
    );
    push_kv(&mut extra, "--hid-sock", &cfg.hid_sock);
    push_kv(&mut extra, "--display-ctl-sock", &cfg.display_ctl_sock);
    push_kv(&mut extra, "--min-display-scale", &cfg.min_display_scale);
    push_kv(&mut extra, "--display-id", &cfg.display_id);
    push_kv(&mut extra, "--resize-debounce-ms", &cfg.resize_debounce_ms);
    if cfg.dmabuf {
        extra.push_str(" --dmabuf");
    }
    push_kv(&mut extra, "--crop", &cfg.crop);
    if cfg.trim_chrome {
        extra.push_str(" --trim-chrome");
    }
    push_kv(&mut extra, "--trim-top-pct", &cfg.trim_top_pct);
    push_kv(&mut extra, "--trim-bottom-pct", &cfg.trim_bottom_pct);
    push_kv(&mut extra, "--rotate", &cfg.rotate);
    if cfg.landscape {
        extra.push_str(" --landscape");
    }
    push_tri(
        &mut extra,
        cfg.ctrl_as_cmd,
        "--ctrl-as-cmd",
        "--no-ctrl-as-cmd",
    );
    push_kv(&mut extra, "--input-mode", &cfg.input_mode);
    push_tri(&mut extra, cfg.hwkb, "--hwkb", "--no-hwkb");
    push_tri(
        &mut extra,
        cfg.hide_host_cursor,
        "--hide-host-cursor",
        "--show-host-cursor",
    );
    push_tri(&mut extra, cfg.gamepad, "--gamepad", "--no-gamepad");
    push_kv(&mut extra, "--splash-icon", &cfg.splash_icon);
    push_kv(&mut extra, "--splash-text", &cfg.splash_text);
    push_tri(
        &mut extra,
        cfg.auto_orientation,
        "--auto-orientation",
        "--no-auto-orientation",
    );
    push_kv(&mut extra, "--on-drop-cmd", &cfg.on_drop_cmd);
    push_kv(&mut extra, "--on-screenshot-cmd", &cfg.on_screenshot_cmd);
    push_kv(&mut extra, "--on-palette-cmd", &cfg.on_palette_cmd);
    push_kv(&mut extra, "--save-screenshot", &cfg.save_screenshot);
    if cfg.borderless {
        extra.push_str(" --borderless");
    }
    if cfg.always_on_top {
        extra.push_str(" --always-on-top");
    }
    if cfg.fullscreen {
        extra.push_str(" --fullscreen");
    }
    push_kv(&mut extra, "--opacity", &cfg.opacity);
    if cfg.wayland_native {
        extra.push_str(" --wayland-native");
    }
    if cfg.seamless {
        extra.push_str(" --seamless");
    }
    push_kv(&mut extra, "--app-bundle-id", &cfg.app_bundle_id);
    push_kv(&mut extra, "--icon-file", &cfg.icon_file);
    push_kv(&mut extra, "--frontmost-file", &cfg.frontmost_file);
    push_tri(
        &mut extra,
        cfg.auto_close_on_exit,
        "--auto-close-on-exit",
        "--no-auto-close-on-exit",
    );
    push_kv(&mut extra, "--decoration", &cfg.decoration);
    push_kv(&mut extra, "--curtain-bg", &cfg.curtain_bg);
    push_kv(&mut extra, "--activation-token", &cfg.activation_token);
    push_tri(
        &mut extra,
        cfg.native_cursor_shape,
        "--native-cursor-shape",
        "--no-native-cursor-shape",
    );
    push_kv(&mut extra, "--drop-dir", &cfg.drop_dir);
    push_tri(
        &mut extra,
        cfg.primary_selection,
        "--primary-selection",
        "--no-primary-selection",
    );
    extra
}

/// Renders the `.desktop` entry path and contents without performing I/O.
pub fn render_desktop_entry(
    cfg: &InstallDesktopArgs,
    argv0: &str,
    env: &dyn Env,
) -> Result<(PathBuf, String), CliError> {
    const PFX: &str = "onix-ios-launch install-desktop";

    let raw_exec = cfg.exec_bin.as_deref().unwrap_or(argv0);
    let exec_bin = resolve_exec_bin(raw_exec, env);
    let extra_flags = build_extra_flags(cfg);

    let exec_cmd = match cfg.backend.as_str() {
        "auto" => {
            let mut cmd = format!(
                "{} --backend auto --bundle-id {} --title {}",
                bash_printf_q(&exec_bin),
                bash_printf_q(&cfg.bundle_id),
                bash_printf_q(&cfg.name),
            );
            push_kv(&mut cmd, "--host", &cfg.host);
            push_kv(&mut cmd, "--socket", &cfg.socket_path);
            push_kv(&mut cmd, "--sfbr-ring", &cfg.sfbr_ring);
            cmd.push_str(&extra_flags);
            cmd
        }
        "remote-mac" => {
            let effective_format = if (cfg.wayland_native || cfg.seamless) && !cfg.format_set {
                "bgra"
            } else {
                cfg.format.as_str()
            };
            format!(
                "{} --backend remote-mac --host {} --bundle-id {} --format {} --fps {} --title {}{}",
                bash_printf_q(&exec_bin),
                bash_printf_q(&cfg.host),
                bash_printf_q(&cfg.bundle_id),
                bash_printf_q(effective_format),
                bash_printf_q(&cfg.fps),
                bash_printf_q(&cfg.name),
                extra_flags,
            )
        }
        "x86sim" => {
            if !cfg.sfbr_ring.is_empty() {
                format!(
                    "{} --backend x86sim --sfbr-ring {} --bundle-id {} --title {}{}",
                    bash_printf_q(&exec_bin),
                    bash_printf_q(&cfg.sfbr_ring),
                    bash_printf_q(&cfg.bundle_id),
                    bash_printf_q(&cfg.name),
                    extra_flags,
                )
            } else if !cfg.socket_path.is_empty() {
                format!(
                    "{} --backend x86sim --socket {} --bundle-id {} --title {}{}",
                    bash_printf_q(&exec_bin),
                    bash_printf_q(&cfg.socket_path),
                    bash_printf_q(&cfg.bundle_id),
                    bash_printf_q(&cfg.name),
                    extra_flags,
                )
            } else {
                return Err(CliError::msg(
                    2,
                    format!("{PFX}: --socket or --sfbr-ring is required for --backend x86sim"),
                ));
            }
        }
        "xnulinux" | "vphone" => {
            if cfg.socket_path.is_empty() {
                return Err(CliError::msg(
                    2,
                    format!("{PFX}: --socket is required for --backend {}", cfg.backend),
                ));
            }
            format!(
                "{} --backend {} --socket {} --bundle-id {} --title {}{}",
                bash_printf_q(&exec_bin),
                bash_printf_q(&cfg.backend),
                bash_printf_q(&cfg.socket_path),
                bash_printf_q(&cfg.bundle_id),
                bash_printf_q(&cfg.name),
                extra_flags,
            )
        }
        other => {
            return Err(CliError::msg(
                2,
                format!("{PFX}: unsupported backend: {other}"),
            ));
        }
    };

    let output_dir = match &cfg.output_dir {
        Some(dir) => PathBuf::from(dir),
        None => {
            let base = env.get_non_empty("XDG_DATA_HOME").unwrap_or_else(|| {
                let home = env.get("HOME").unwrap_or_default();
                format!("{home}/.local/share")
            });
            PathBuf::from(base).join("applications")
        }
    };

    let safe_id = sanitize_id(&cfg.bundle_id);
    let desktop_path = output_dir.join(format!("onix-ios-{safe_id}.desktop"));

    let startup_wm_class = if cfg.seamless || !cfg.app_bundle_id.is_empty() {
        let target = if !cfg.app_bundle_id.is_empty() {
            cfg.app_bundle_id.as_str()
        } else {
            cfg.bundle_id.as_str()
        };
        format!("dev.onixos.ios.{target}")
    } else {
        cfg.bundle_id.clone()
    };

    let mut content = format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Version=1.0\n\
         Name={name}\n\
         Comment=iOS/Darwin app via OnixOS Wayland bridge ({bundle_id})\n\
         Exec={exec_cmd}\n\
         Icon={icon}\n\
         Terminal=false\n\
         Categories=Utility;X-OnixOS-iOS;\n\
         StartupNotify=true\n\
         StartupWMClass={startup_wm_class}\n",
        name = cfg.name,
        bundle_id = cfg.bundle_id,
        exec_cmd = exec_cmd,
        icon = cfg.icon,
        startup_wm_class = startup_wm_class,
    );
    if cfg.seamless {
        content.push_str("X-GNOME-UsesNotifications=true\n");
    }

    Ok((desktop_path, content))
}

/// Writes the `.desktop` entry with mode `0644` and returns its path.
pub fn run_install_desktop(
    cfg: &InstallDesktopArgs,
    argv0: &str,
    env: &dyn Env,
) -> Result<PathBuf, CliError> {
    let (desktop_path, content) = render_desktop_entry(cfg, argv0, env)?;
    if let Some(parent) = desktop_path.parent() {
        fs::create_dir_all(parent).map_err(|e| {
            CliError::msg(
                1,
                format!(
                    "onix-ios-launch install-desktop: failed to create directory {}: {e}",
                    parent.display()
                ),
            )
        })?;
    }
    fs::write(&desktop_path, content).map_err(|e| {
        CliError::msg(
            1,
            format!(
                "onix-ios-launch install-desktop: failed to write {}: {e}",
                desktop_path.display()
            ),
        )
    })?;
    fs::set_permissions(&desktop_path, fs::Permissions::from_mode(0o644)).map_err(|e| {
        CliError::msg(
            1,
            format!(
                "onix-ios-launch install-desktop: failed to chmod {}: {e}",
                desktop_path.display()
            ),
        )
    })?;
    Ok(desktop_path)
}
