// SPDX-License-Identifier: Apache-2.0

//! Runtime environment configuration, tool binary discovery, and filesystem/socket helpers.

use std::collections::HashMap;
use std::env;
use std::fs;
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct EnvConfig {
    pub self_arg0: String,
    pub host_arch: String,
    pub x86sim_bin: String,
    pub bridge_bin: String,
    pub launch_bin: String,
    pub window_bin: String,
    pub web_kiosk_bin: String,
    pub vphone_bridge_bin: String,
    pub qemu_sptm_bin: String,
    pub snapshot_bin: String,
    pub scene_mux_bin: String,
    pub darwin_ctl_bin: String,
    pub catalog_bin: String,
    pub display_ctl_bin: String,
    pub display_reflow_shim: String,
    pub window_wl_bin: String,
    pub onix_ios_mcp_bin: String,
    pub hw_bridge_bin: String,
}

impl EnvConfig {
    #[must_use]
    pub fn from_env(self_arg0: String) -> Self {
        let build_arch = env_nonempty("ONIX_IOS_BUILD_ARCH").unwrap_or_else(|| {
            env_nonempty("ONIX_IOS_HOST_SYSTEM")
                .and_then(|s| s.split('-').next().map(ToString::to_string))
                .unwrap_or_else(|| env::consts::ARCH.to_string())
        });
        let host_arch = env_nonempty("ONIX_IOS_ARCH").unwrap_or(build_arch);

        Self {
            self_arg0,
            host_arch,
            x86sim_bin: env_or_empty("ONIX_IOS_X86SIM_BIN"),
            bridge_bin: env_or_empty("ONIX_IOS_BRIDGE_BIN"),
            launch_bin: env_or_empty("ONIX_IOS_LAUNCH_BIN"),
            window_bin: env_or_empty("ONIX_IOS_WINDOW_BIN"),
            web_kiosk_bin: env_or_empty("ONIX_IOS_WEB_KIOSK_BIN"),
            vphone_bridge_bin: env_or_empty("ONIX_IOS_VPHONE_BRIDGE_BIN"),
            qemu_sptm_bin: env_or_empty("ONIX_IOS_QEMU_SPTM_BIN"),
            snapshot_bin: env_or_empty("ONIX_IOS_SNAPSHOT_BIN"),
            scene_mux_bin: env_or_empty("ONIX_IOS_SCENE_MUX_BIN"),
            darwin_ctl_bin: env_or_empty("ONIX_IOS_DARWIN_CTL_BIN"),
            catalog_bin: env_or_empty("ONIX_IOS_CATALOG_BIN"),
            display_ctl_bin: env_or_empty("ONIX_IOS_DISPLAY_CTL_BIN"),
            display_reflow_shim: env_or_empty("ONIX_IOS_DISPLAY_REFLOW_SHIM"),
            window_wl_bin: env_or_empty("ONIX_IOS_WINDOW_WL_BIN"),
            onix_ios_mcp_bin: env_or_empty("ONIX_IOS_MCP_BIN"),
            hw_bridge_bin: env_or_empty("ONIX_IOS_HW_BRIDGE_BIN"),
        }
    }

    #[must_use]
    pub fn x86sim_cmd_bin(&self) -> String {
        resolve_tool_bin(&self.x86sim_bin, "x86sim").unwrap_or_else(|| {
            if !self.x86sim_bin.is_empty() {
                self.x86sim_bin.clone()
            } else {
                "x86sim".to_string()
            }
        })
    }
}

#[must_use]
pub fn env_nonempty(key: &str) -> Option<String> {
    env::var(key).ok().filter(|v| !v.is_empty())
}

#[must_use]
pub fn env_or_empty(key: &str) -> String {
    env::var(key).unwrap_or_default()
}

#[must_use]
pub fn is_executable(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    meta.is_file() && (meta.permissions().mode() & 0o111) != 0
}

#[must_use]
pub fn is_readable_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    fs::File::open(path).is_ok()
}

#[must_use]
pub fn is_nonempty_file(path: &Path) -> bool {
    fs::metadata(path)
        .map(|m| m.is_file() && m.len() > 0)
        .unwrap_or(false)
}

#[must_use]
pub fn is_unix_socket(path: &Path) -> bool {
    fs::metadata(path)
        .map(|m| m.file_type().is_socket())
        .unwrap_or(false)
}

#[must_use]
pub fn is_socket_or_symlink(path: &Path) -> bool {
    if is_unix_socket(path) {
        return true;
    }
    fs::symlink_metadata(path)
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false)
}

#[must_use]
pub fn find_in_path(name: &str) -> Option<String> {
    if name.is_empty() {
        return None;
    }
    if name.contains('/') {
        let p = Path::new(name);
        return is_executable(p).then(|| name.to_string());
    }
    let path_var = env::var_os("PATH")?;
    for dir in env::split_paths(&path_var) {
        let cand = dir.join(name);
        if is_executable(&cand) {
            return Some(cand.to_string_lossy().into_owned());
        }
    }
    None
}

#[must_use]
pub fn resolve_tool_bin(configured: &str, fallback_name: &str) -> Option<String> {
    if !configured.is_empty() && is_executable(Path::new(configured)) {
        return Some(configured.to_string());
    }
    find_in_path(fallback_name)
}

#[must_use]
pub fn resolve_self_bin(bin: &str) -> String {
    if bin.starts_with('/') {
        return bin.to_string();
    }
    if let Some(found) = find_in_path(bin) {
        return found;
    }
    let p = Path::new(bin);
    let parent = p.parent().unwrap_or_else(|| Path::new("."));
    let base = p
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| bin.to_string());
    let abs_dir = if parent.as_os_str().is_empty() {
        env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
    } else {
        fs::canonicalize(parent).unwrap_or_else(|_| {
            env::current_dir()
                .map(|c| c.join(parent))
                .unwrap_or_else(|_| parent.to_path_buf())
        })
    };
    format!("{}/{}", abs_dir.to_string_lossy(), base)
}

#[must_use]
pub fn resolve_home_dir() -> String {
    env_nonempty("HOME").unwrap_or_else(|| "/tmp".to_string())
}

#[must_use]
pub fn resolve_xdg_data_home() -> String {
    env_nonempty("XDG_DATA_HOME")
        .unwrap_or_else(|| format!("{}/.local/share", resolve_home_dir()))
}

#[must_use]
pub fn resolve_xdg_cache_home() -> String {
    env_nonempty("XDG_CACHE_HOME")
        .unwrap_or_else(|| format!("{}/.cache", resolve_home_dir()))
}

#[must_use]
pub fn resolve_data_root() -> String {
    env_nonempty("X86SIM_DATA")
        .unwrap_or_else(|| format!("{}/x86sim", resolve_xdg_data_home()))
}

#[must_use]
pub fn current_uid() -> u32 {
    unsafe { libc::getuid() }
}

fn is_writable_dir(path: &Path) -> bool {
    if !path.is_dir() {
        return false;
    }
    let Ok(c_path) = std::ffi::CString::new(path.to_string_lossy().as_bytes()) else {
        return false;
    };
    unsafe { libc::access(c_path.as_ptr(), libc::W_OK) == 0 }
}

#[must_use]
pub fn resolve_runtime_dir() -> String {
    let uid = current_uid();
    let rdir = env_nonempty("XDG_RUNTIME_DIR")
        .unwrap_or_else(|| format!("/run/user/{uid}"));
    if is_writable_dir(Path::new(&rdir)) {
        rdir
    } else {
        let fallback = format!("/tmp/onix-ios-{uid}");
        let _ = fs::create_dir_all(&fallback);
        fallback
    }
}

#[must_use]
pub fn resolve_runtime_dir_and_export() -> String {
    self::resolve_runtime_dir()
}

/// Cache `--help` outputs per binary path during a launch so we only run `--help` once per tool.
#[derive(Debug, Default)]
pub struct FlagSupportCache {
    cache: HashMap<String, String>,
}

impl FlagSupportCache {
    pub fn supports(&mut self, bin: &str, flag: &str) -> bool {
        if bin.is_empty() || !is_executable(Path::new(bin)) {
            return false;
        }
        let help = self.cache.entry(bin.to_string()).or_insert_with(|| {
            match Command::new(bin).arg("--help").output() {
                Ok(out) => {
                    let mut combined = String::from_utf8_lossy(&out.stdout).into_owned();
                    combined.push('\n');
                    combined.push_str(&String::from_utf8_lossy(&out.stderr));
                    combined
                }
                Err(_) => String::new(),
            }
        });
        help.contains(flag)
    }
}

#[must_use]
pub fn hostname_or_localhost() -> String {
    let mut buf = [0u8; 256];
    let rc = unsafe { libc::gethostname(buf.as_mut_ptr().cast::<libc::c_char>(), buf.len()) };
    if rc == 0 {
        let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        let name = String::from_utf8_lossy(&buf[..len]).trim().to_string();
        if !name.is_empty() {
            return name;
        }
    }
    "localhost".to_string()
}

pub fn raise_nofile_limit() {
    let mut lim = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut lim) } != 0 {
        return;
    }
    let target: libc::rlim_t = if lim.rlim_max == libc::RLIM_INFINITY || lim.rlim_max >= 65536 {
        65536
    } else {
        lim.rlim_max
    };
    if lim.rlim_cur < target {
        lim.rlim_cur = target;
        let _ = unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &lim) };
    }
}

/// Send `SIGTERM` to `child`, wait up to `timeout` for a clean exit, then escalate to `SIGKILL`
/// and `wait()` so shutdown can never hang indefinitely.
pub fn terminate_and_wait_bounded(child: &mut Child, timeout: Duration) -> Option<ExitStatus> {
    if let Ok(Some(status)) = child.try_wait() {
        return Some(status);
    }
    let pid = child.id() as libc::pid_t;
    if pid > 0 {
        let _ = unsafe { libc::kill(pid, libc::SIGTERM) };
    }
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status),
            Ok(None) => {
                if Instant::now() >= deadline {
                    break;
                }
                thread::sleep(Duration::from_millis(20));
            }
            Err(_) => return None,
        }
    }
    if pid > 0 {
        let _ = unsafe { libc::kill(pid, libc::SIGKILL) };
    }
    child.wait().ok()
}
