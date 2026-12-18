// SPDX-License-Identifier: Apache-2.0

//! Layer B.2 Milestones 1, 2 & 3: Zero-SpringBoard arm64 iOS Simulator Mach-O
//! Runner (`onix-ios-direct-exec`) and CARenderServer / IOSurface Host Shim
//! (`onix-ios-direct-surface`).

pub mod discovery;
pub mod exec;
pub mod macho;
pub mod plan;
pub mod shim_build;
pub mod surface_client;
pub mod surface_ipc;
pub mod surface_server;
#[cfg(test)]
mod unit_tests;

use std::fs::{self, File};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub const VERSION: &str = "0.4.0";

pub const PROBE_SCHEMA: &str = "onix-ios-direct-exec-probe-v1";
pub const PLAN_SCHEMA: &str = "onix-ios-direct-exec-plan-v1";
pub const RUN_SCHEMA: &str = "onix-ios-direct-exec-run-v1";
pub const SURFACE_RUN_SCHEMA: &str = "onix-ios-direct-exec-surface-run-v1";
pub const SMOKE_SCHEMA: &str = "onix-ios-direct-exec-smoke-v1";
pub const INSPECT_SHIM_SCHEMA: &str = "onix-ios-direct-exec-inspect-shim-v1";
pub const BUILD_SHIM_SCHEMA: &str = "onix-ios-direct-exec-build-shim-v1";
pub const BUILD_DEMO_SCHEMA: &str = "onix-ios-direct-exec-build-demo-v1";

pub const DARLING_HOST_ROOT: &str = "/Volumes/SystemRoot";
pub const DEFAULT_TIMEOUT_SECS: f64 = 120.0;
pub const DEFAULT_SURFACE_WIDTH: u32 = 430;
pub const DEFAULT_SURFACE_HEIGHT: u32 = 932;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Expand a leading `~` or `~/` using `$HOME`.
#[must_use]
pub fn expanduser(path: &str) -> String {
    if path == "~" {
        if let Ok(home) = std::env::var("HOME")
            && !home.is_empty()
        {
            return home;
        }
    } else if let Some(rest) = path.strip_prefix("~/")
        && let Ok(home) = std::env::var("HOME")
        && !home.is_empty()
    {
        return PathBuf::from(home)
            .join(rest)
            .to_string_lossy()
            .into_owned();
    }
    path.to_owned()
}

/// Lexical `os.path.abspath` equivalent (does not require target to exist and
/// does not dereference symlinks).
#[must_use]
pub fn abspath(path: &str) -> String {
    let p = Path::new(path);
    let combined = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("/"))
            .join(p)
    };
    normalize_path(&combined).to_string_lossy().into_owned()
}

/// Expand `~` then compute lexical absolute path.
#[must_use]
pub fn abspath_expanded(path: &str) -> String {
    abspath(&expanduser(path))
}

#[must_use]
pub fn normalize_path(path: &Path) -> PathBuf {
    let mut parts: Vec<std::ffi::OsString> = Vec::new();
    let mut is_abs = false;
    for comp in path.components() {
        match comp {
            Component::RootDir => {
                is_abs = true;
                parts.clear();
            }
            Component::Prefix(p) => {
                parts.push(p.as_os_str().to_os_string());
            }
            Component::CurDir => {}
            Component::ParentDir => {
                if !parts.is_empty() {
                    parts.pop();
                } else if !is_abs {
                    parts.push(std::ffi::OsString::from(".."));
                }
            }
            Component::Normal(s) => {
                parts.push(s.to_os_string());
            }
        }
    }
    let mut out = if is_abs {
        PathBuf::from("/")
    } else {
        PathBuf::new()
    };
    for part in parts {
        out.push(part);
    }
    if out.as_os_str().is_empty() {
        if is_abs {
            PathBuf::from("/")
        } else {
            PathBuf::from(".")
        }
    } else {
        out
    }
}

#[must_use]
pub fn to_darling_path(linux_path: &str) -> String {
    let abs = abspath(linux_path);
    if abs.starts_with("/Volumes/SystemRoot/") || abs == DARLING_HOST_ROOT {
        return abs;
    }
    format!("{DARLING_HOST_ROOT}{abs}")
}

#[must_use]
pub fn is_executable(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    use std::os::unix::fs::PermissionsExt;
    match fs::metadata(path) {
        Ok(meta) => (meta.permissions().mode() & 0o111) != 0,
        Err(_) => false,
    }
}

fn fill_random_bytes(buf: &mut [u8]) {
    if let Ok(mut f) = File::open("/dev/urandom")
        && f.read_exact(buf).is_ok()
    {
        return;
    }
    let mut seed = onix_darwin_core::time::now_realtime_ns()
        ^ ((std::process::id() as u64) << 32)
        ^ TEMP_COUNTER.fetch_add(1, Ordering::Relaxed).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    for chunk in buf.chunks_mut(8) {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        let bytes = seed.to_le_bytes();
        for (dst, src) in chunk.iter_mut().zip(bytes.iter()) {
            *dst = *src;
        }
    }
}

#[must_use]
pub fn uuid_v4_upper() -> String {
    let mut b = [0u8; 16];
    fill_random_bytes(&mut b);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    format!(
        "{:02X}{:02X}{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}",
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7], b[8], b[9], b[10], b[11], b[12], b[13],
        b[14], b[15]
    )
}

/// Minimal POSIX `shlex.split` equivalent for compiler/linker command strings.
#[must_use]
pub fn shlex_split(input: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut in_token = false;
    let mut in_single = false;
    let mut in_double = false;
    let mut chars = input.chars().peekable();

    while let Some(ch) = chars.next() {
        if in_single {
            if ch == '\'' {
                in_single = false;
            } else {
                cur.push(ch);
            }
        } else if in_double {
            if ch == '"' {
                in_double = false;
            } else if ch == '\\' {
                if let Some(&next) = chars.peek() {
                    if matches!(next, '"' | '\\' | '$' | '`' | '\n') {
                        cur.push(chars.next().unwrap_or(ch));
                    } else {
                        cur.push(ch);
                    }
                } else {
                    cur.push(ch);
                }
            } else {
                cur.push(ch);
            }
        } else if ch.is_ascii_whitespace() {
            if in_token {
                tokens.push(std::mem::take(&mut cur));
                in_token = false;
            }
        } else if ch == '\'' {
            in_single = true;
            in_token = true;
        } else if ch == '"' {
            in_double = true;
            in_token = true;
        } else if ch == '\\' {
            in_token = true;
            if let Some(next) = chars.next() {
                cur.push(next);
            }
        } else {
            in_token = true;
            cur.push(ch);
        }
    }
    if in_token {
        tokens.push(cur);
    }
    tokens
}

/// RAII temporary directory removed unconditionally on drop.
pub struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    pub fn new(prefix: &str) -> Result<Self, String> {
        let base = std::env::temp_dir();
        for _ in 0..64 {
            let mut rnd = [0u8; 6];
            fill_random_bytes(&mut rnd);
            let mut hex = String::with_capacity(12);
            for byte in rnd {
                use std::fmt::Write;
                let _ = write!(&mut hex, "{byte:02x}");
            }
            let cand = base.join(format!("{prefix}{hex}"));
            match fs::create_dir(&cand) {
                Ok(()) => return Ok(Self { path: cand }),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(format!("failed creating temp dir {}: {e}", cand.display())),
            }
        }
        Err(format!("failed allocating unique temp dir with prefix {prefix}"))
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        if self.path.is_dir() {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn darling_path_prefixing() {
        assert_eq!(to_darling_path("/tmp/foo"), "/Volumes/SystemRoot/tmp/foo");
        assert_eq!(
            to_darling_path("/Volumes/SystemRoot/tmp/foo"),
            "/Volumes/SystemRoot/tmp/foo"
        );
    }

    #[test]
    fn shlex_splitting() {
        assert_eq!(shlex_split("zig cc"), vec!["zig", "cc"]);
        assert_eq!(
            shlex_split("'/path with space/clang' -O2 \"--arg=1 2\""),
            vec!["/path with space/clang", "-O2", "--arg=1 2"]
        );
    }

    #[test]
    fn uuid_format_valid() {
        let u = uuid_v4_upper();
        assert_eq!(u.len(), 36);
        assert_eq!(&u[8..9], "-");
        assert_eq!(&u[13..14], "-");
        assert_eq!(&u[14..15], "4");
        assert_eq!(&u[18..19], "-");
        assert_eq!(&u[23..24], "-");
    }
}
