// SPDX-License-Identifier: Apache-2.0

//! Binary discovery, environment abstraction, and `--backend auto` resolution.

use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::FileTypeExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::cli::{CliError, LaunchArgs};

/// Minimal environment abstraction to allow deterministic, race-free unit tests
/// without mutating process-global environment variables.
pub trait Env {
    fn get(&self, key: &str) -> Option<String>;

    fn get_non_empty(&self, key: &str) -> Option<String> {
        self.get(key).filter(|v| !v.is_empty())
    }
}

/// Process environment implementation backed by `std::env::var`.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemEnv;

impl Env for SystemEnv {
    fn get(&self, key: &str) -> Option<String> {
        std::env::var(key).ok()
    }
}

/// Well-known system paths probed during `--backend auto` fallback.
#[derive(Debug, Clone)]
pub struct ProbePaths {
    pub x86sim_shm: PathBuf,
    pub xnulinux_fb: PathBuf,
}

impl ProbePaths {
    pub fn system() -> Self {
        Self {
            x86sim_shm: PathBuf::from("/dev/shm/x86sim-fb"),
            xnulinux_fb: PathBuf::from("/var/tmp/xnu-fb"),
        }
    }
}

/// Returns `true` if `path` refers to a regular file (following symlinks) with
/// execute permission for the current process.
pub fn is_executable(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    let Ok(cstr) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `cstr` is a valid NUL-terminated path passed to POSIX `access(2)`.
    unsafe { libc::access(cstr.as_ptr(), libc::X_OK) == 0 }
}

/// Returns `true` if `path` is readable by the current process (`[[ -r path ]]`).
pub fn is_readable(path: &Path) -> bool {
    let Ok(cstr) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `cstr` is a valid NUL-terminated path passed to POSIX `access(2)`.
    unsafe { libc::access(cstr.as_ptr(), libc::R_OK) == 0 }
}

/// Returns `true` if `path` is a Unix domain socket (`[[ -S path ]]`).
pub fn is_socket(path: &Path) -> bool {
    std::fs::metadata(path)
        .map(|m| m.file_type().is_socket())
        .unwrap_or(false)
}

/// Searches `PATH` (or checks a direct path if `name` contains `/`) for an
/// executable binary.
pub fn find_in_path(name: &str, env: &dyn Env) -> Option<PathBuf> {
    if name.contains('/') {
        let p = PathBuf::from(name);
        return is_executable(&p).then_some(p);
    }
    let path_var = env.get_non_empty("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(name);
        if is_executable(&candidate) {
            return Some(candidate);
        }
    }
    None
}

/// Computes candidate sibling directories for co-located binaries, checking
/// `argv[0]`'s parent (if it contains `/`) and `current_exe()`'s parent.
pub fn script_dirs(argv0: Option<&str>) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(a0) = argv0
        && a0.contains('/')
        && let Some(parent) = Path::new(a0).parent()
    {
        let resolved = if parent.as_os_str().is_empty() {
            PathBuf::from(".")
        } else {
            parent.to_path_buf()
        };
        let abs = resolved
            .canonicalize()
            .or_else(|_| std::env::current_dir().map(|cwd| cwd.join(&resolved)))
            .unwrap_or(resolved);
        dirs.push(abs);
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(parent) = exe.parent()
    {
        let p = parent.to_path_buf();
        if !dirs.contains(&p) {
            dirs.push(p);
        }
    }
    if dirs.is_empty() {
        dirs.push(PathBuf::from("."));
    }
    dirs
}

/// Resolves the window client binary (`onix-ios-window` or `onix-ios-window-wl`).
pub fn resolve_window_bin(
    wayland_native: bool,
    sibling_dirs: &[PathBuf],
    env: &dyn Env,
) -> PathBuf {
    let (env_key, bin_name) = if wayland_native {
        ("ONIX_IOS_WINDOW_WL_BIN", "onix-ios-window-wl")
    } else {
        ("ONIX_IOS_WINDOW_BIN", "onix-ios-window")
    };

    if let Some(override_bin) = env.get_non_empty(env_key) {
        return PathBuf::from(override_bin);
    }
    for dir in sibling_dirs {
        let candidate = dir.join(bin_name);
        if is_executable(&candidate) {
            return candidate;
        }
    }
    if let Some(found) = find_in_path(bin_name, env) {
        return found;
    }
    sibling_dirs
        .first()
        .cloned()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(bin_name)
}

/// Resolves `onix-darwin-ctl` via `ONIX_DARWIN_CTL_BIN`, sibling directory, or `PATH`.
pub fn resolve_ctl_bin(sibling_dirs: &[PathBuf], env: &dyn Env) -> Option<PathBuf> {
    if let Some(override_bin) = env.get_non_empty("ONIX_DARWIN_CTL_BIN") {
        return Some(PathBuf::from(override_bin));
    }
    for dir in sibling_dirs {
        let candidate = dir.join("onix-darwin-ctl");
        if is_executable(&candidate) {
            return Some(candidate);
        }
    }
    find_in_path("onix-darwin-ctl", env)
}

/// Resolves `onix-x86sim-surface-bridge` via env override, sibling directory, or `PATH`.
pub fn resolve_bridge_bin(sibling_dirs: &[PathBuf], env: &dyn Env) -> Option<PathBuf> {
    if let Some(override_bin) = env.get_non_empty("ONIX_X86SIM_BRIDGE_BIN") {
        return Some(PathBuf::from(override_bin));
    }
    if let Some(override_bin) = env.get_non_empty("ONIX_X86SIM_SURFACE_BRIDGE_BIN") {
        return Some(PathBuf::from(override_bin));
    }
    for dir in sibling_dirs {
        let candidate = dir.join("onix-x86sim-surface-bridge");
        if is_executable(&candidate) {
            return Some(candidate);
        }
    }
    find_in_path("onix-x86sim-surface-bridge", env)
}

/// Resolved launch context after seamless expansion, defaults, `--backend auto`
/// selection, and window binary discovery.
#[derive(Debug, Clone)]
pub struct ResolvedLaunch {
    pub args: LaunchArgs,
    pub requested_backend: String,
    pub backend_resolver: String,
    pub window_bin: PathBuf,
}

fn app_title_from_path(app_path: &str) -> String {
    let trimmed = app_path.trim_end_matches('/');
    let base = Path::new(trimmed)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(trimmed);
    if base.len() > 4 && base.ends_with(".app") {
        base[..base.len() - 4].to_string()
    } else {
        base.to_string()
    }
}

fn query_darwin_ctl(ctl_bin: &Path, host: &str, socket_path: &str) -> Option<String> {
    let mut cmd = Command::new(ctl_bin);
    cmd.args(["select", "--backend", "auto", "--json"]);
    if !host.is_empty() {
        cmd.args(["--host", host]);
    }
    if !socket_path.is_empty() {
        cmd.args(["--socket", socket_path]);
    }
    cmd.stdin(Stdio::null()).stderr(Stdio::null());
    let output = cmd.output().ok()?;
    if output.stdout.is_empty() {
        return None;
    }
    let val: serde_json::Value = serde_json::from_slice(&output.stdout).ok()?;
    let selected = val.get("selected").and_then(|v| v.as_str())?;
    match selected {
        "remote-mac" | "xnulinux" | "x86sim" | "vphone" => Some(selected.to_string()),
        _ => None,
    }
}

/// Applies seamless defaults, `app_id`/`title` defaults, `--backend auto`
/// resolution, and window client selection.
pub fn resolve_launch(
    mut cfg: LaunchArgs,
    sibling_dirs: &[PathBuf],
    env: &dyn Env,
    probes: &ProbePaths,
) -> Result<ResolvedLaunch, CliError> {
    if cfg.seamless {
        cfg.wayland_native = true;
        cfg.trim_chrome = true;
        if cfg.decoration.is_empty() {
            cfg.decoration = "ssd".to_string();
        }
        if cfg.auto_close_on_exit.is_none() {
            cfg.auto_close_on_exit = Some(true);
        }
        if cfg.native_cursor_shape.is_none() {
            cfg.native_cursor_shape = Some(true);
        }
        if cfg.primary_selection.is_none() {
            cfg.primary_selection = Some(true);
        }
        if cfg.app_bundle_id.is_empty() && !cfg.bundle_id.is_empty() {
            cfg.app_bundle_id = cfg.bundle_id.clone();
        }
        if cfg.activation_token.is_empty()
            && let Some(tok) = env.get_non_empty("XDG_ACTIVATION_TOKEN")
        {
            cfg.activation_token = tok;
        }
    }

    if cfg.app_id.is_empty() {
        if !cfg.app_bundle_id.is_empty() {
            cfg.app_id = format!("dev.onixos.ios.{}", cfg.app_bundle_id);
        } else if !cfg.bundle_id.is_empty() {
            cfg.app_id = cfg.bundle_id.clone();
        } else {
            cfg.app_id = "org.onixos.ios-window".to_string();
        }
    }

    if cfg.title.is_empty() {
        if !cfg.bundle_id.is_empty() {
            cfg.title = cfg.bundle_id.clone();
        } else if !cfg.app_bundle_id.is_empty() {
            cfg.title = cfg.app_bundle_id.clone();
        } else if !cfg.app_path.is_empty() {
            cfg.title = app_title_from_path(&cfg.app_path);
        } else {
            cfg.title = "OnixOS iOS Window".to_string();
        }
    }

    let requested_backend = cfg.backend.clone();
    let mut backend_resolver = "explicit".to_string();

    if cfg.backend == "auto" {
        if !cfg.sfbr_ring.is_empty() {
            cfg.backend = "x86sim".to_string();
            backend_resolver = "sfbr-ring".to_string();
        } else {
            if let Some(ctl_bin) = resolve_ctl_bin(sibling_dirs, env)
                && is_executable(&ctl_bin)
                && let Some(selected) = query_darwin_ctl(&ctl_bin, &cfg.host, &cfg.socket_path)
            {
                cfg.backend = selected;
                backend_resolver = "onix-darwin-ctl".to_string();
            }

            if cfg.backend == "auto" {
                backend_resolver = "fallback".to_string();
                let x86sim_ring_env = env.get_non_empty("ONIX_X86SIM_RING");
                let vphone_qmp_env = env.get_non_empty("ONIX_VPHONE_QMP");
                let xnulinux_fb_env = env.get_non_empty("ONIX_XNULINUX_FB_DUMP");
                let remote_mac_env = env.get_non_empty("ONIX_REMOTE_MAC_HOST");

                if !cfg.host.is_empty() {
                    cfg.backend = "remote-mac".to_string();
                } else if !cfg.socket_path.is_empty() {
                    if x86sim_ring_env.is_some() || cfg.socket_path.contains("x86sim") {
                        cfg.backend = "x86sim".to_string();
                    } else if vphone_qmp_env.is_some() || cfg.socket_path.contains("vphone") {
                        cfg.backend = "vphone".to_string();
                    } else {
                        cfg.backend = "xnulinux".to_string();
                    }
                } else if x86sim_ring_env
                    .as_deref()
                    .is_some_and(|p| is_readable(Path::new(p)))
                    || (cfg!(all(target_os = "linux", target_arch = "x86_64"))
                        && is_readable(&probes.x86sim_shm))
                {
                    cfg.backend = "x86sim".to_string();
                } else if vphone_qmp_env
                    .as_deref()
                    .is_some_and(|p| is_socket(Path::new(p)))
                {
                    cfg.backend = "vphone".to_string();
                } else if xnulinux_fb_env
                    .as_deref()
                    .is_some_and(|p| is_readable(Path::new(p)))
                    || is_readable(&probes.xnulinux_fb)
                {
                    cfg.backend = "xnulinux".to_string();
                } else if let Some(remote_host) = remote_mac_env {
                    cfg.backend = "remote-mac".to_string();
                    cfg.host = remote_host;
                } else {
                    return Err(CliError::msg(
                        2,
                        "onix-ios-launch: --backend auto could not detect any available backend (pass --backend <name>, --host <HOST>, --socket <PATH>, or --sfbr-ring <PATH>)",
                    ));
                }
            }
        }

        if cfg.verbose {
            eprintln!(
                "onix-ios-launch: --backend auto resolved to '{}' via {}",
                cfg.backend, backend_resolver
            );
        }
    }

    let window_bin = resolve_window_bin(cfg.wayland_native, sibling_dirs, env);
    if cfg.wayland_native && !cfg.format_set {
        cfg.format = "bgra".to_string();
    }

    Ok(ResolvedLaunch {
        args: cfg,
        requested_backend,
        backend_resolver,
        window_bin,
    })
}
