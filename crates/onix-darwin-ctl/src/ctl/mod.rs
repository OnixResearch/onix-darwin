// SPDX-License-Identifier: Apache-2.0

//! Unified Apache-2.0 `DeviceBackend` control plane and MCP server for `onix-darwin-ctl`.

pub mod apple_compute;
pub mod aspen_lease;
pub mod cli;
pub mod codec;
pub mod mcp;
pub mod registry;
pub mod remote_mac;
pub mod vault_bridge;
pub mod vphone;
pub mod x86sim;
pub mod xnulinux;

use std::fmt;
use std::fs::{self, File};
use std::os::unix::fs::FileTypeExt;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

pub const BACKEND_NAMES: [&str; 4] = ["x86sim", "vphone", "xnulinux", "remote-mac"];

#[derive(Debug, Clone)]
pub struct BackendError {
    pub backend: String,
    pub code: String,
    pub message: String,
}

impl BackendError {
    #[must_use]
    pub fn new(
        backend: impl Into<String>,
        message: impl Into<String>,
        code: impl Into<String>,
    ) -> Self {
        Self {
            backend: backend.into(),
            code: code.into(),
            message: message.into(),
        }
    }

    #[must_use]
    pub fn to_json(&self) -> Value {
        json!({
            "ok": false,
            "backend": self.backend,
            "code": self.code,
            "error": self.message,
        })
    }
}

impl fmt::Display for BackendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for BackendError {}

#[derive(Debug, Clone, Default)]
pub struct BackendOptions {
    pub ring: Option<String>,
    pub hid_sock: Option<String>,
    pub agent_sim_bin: Option<String>,
    pub x86sim_bin: Option<String>,
    pub qmp: Option<String>,
    pub vphoned_vsock: Option<String>,
    pub vphoned_unix: Option<String>,
    pub vphoned_uds_hybrid: Option<bool>,
    pub fb_dump: Option<String>,
    pub fb_width: Option<u32>,
    pub fb_height: Option<u32>,
    pub input_in: Option<String>,
    pub control_sock: Option<String>,
    pub socket: Option<String>,
    pub surface_sock: Option<String>,
    pub host: Option<String>,
    pub host_bin: Option<String>,
    pub host_cmd: Option<String>,
    pub bundle_id: Option<String>,
    pub app_path: Option<String>,
    pub window_id: Option<String>,
    pub synthetic_test: bool,
}

impl BackendOptions {
    #[must_use]
    pub fn from_json_map(map: &serde_json::Map<String, Value>) -> Self {
        let get_str = |k: &str| -> Option<String> {
            map.get(k)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        };
        let get_u32 = |k: &str| -> Option<u32> {
            map.get(k)
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok())
        };
        let get_bool = |k: &str| -> Option<bool> { map.get(k).and_then(Value::as_bool) };

        Self {
            ring: get_str("ring"),
            hid_sock: get_str("hid_sock"),
            agent_sim_bin: get_str("agent_sim_bin"),
            x86sim_bin: get_str("x86sim_bin"),
            qmp: get_str("qmp"),
            vphoned_vsock: get_str("vphoned_vsock"),
            vphoned_unix: get_str("vphoned_unix"),
            vphoned_uds_hybrid: get_bool("vphoned_uds_hybrid"),
            fb_dump: get_str("fb_dump"),
            fb_width: get_u32("fb_width"),
            fb_height: get_u32("fb_height"),
            input_in: get_str("input_in"),
            control_sock: get_str("control_sock"),
            socket: get_str("socket"),
            surface_sock: get_str("surface_sock"),
            host: get_str("host"),
            host_bin: get_str("host_bin"),
            host_cmd: get_str("host_cmd"),
            bundle_id: get_str("bundle_id"),
            app_path: get_str("app_path"),
            window_id: get_str("window_id"),
            synthetic_test: get_bool("synthetic_test").unwrap_or(false),
        }
    }
}

/// Return normalized `(os_name, arch_name)` matching Python `platform.system().lower()`
/// and `platform.machine().lower()` (`darwin` on macOS, `linux` on Linux).
#[must_use]
pub fn host_platform_info() -> (&'static str, &'static str) {
    let os_name = match std::env::consts::OS {
        "macos" => "darwin",
        other => other,
    };
    let arch = match std::env::consts::ARCH {
        "amd64" | "x86_64" => "x86_64",
        "arm64" | "aarch64" => "aarch64",
        other => other,
    };
    (os_name, arch)
}

#[must_use]
pub fn is_unix_socket(path: Option<&str>) -> bool {
    let Some(p) = path.filter(|s| !s.is_empty()) else {
        return false;
    };
    fs::metadata(p)
        .map(|m| m.file_type().is_socket())
        .unwrap_or(false)
}

#[must_use]
pub fn is_readable_file(path: Option<&str>) -> bool {
    let Some(p) = path.filter(|s| !s.is_empty()) else {
        return false;
    };
    let Ok(meta) = fs::metadata(p) else {
        return false;
    };
    meta.is_file() && File::open(p).is_ok()
}

#[must_use]
pub fn which_bin(name: &str) -> Option<String> {
    crate::vault::which_tool(name).map(|p| p.to_string_lossy().into_owned())
}

#[must_use]
pub fn is_executable_path(path: &str) -> bool {
    !path.is_empty() && crate::vault::is_executable_file(Path::new(path))
}

#[must_use]
pub fn clamp01(value: f64) -> f64 {
    value.clamp(0.0, 1.0)
}

#[must_use]
pub fn clamp_int(value: f64, lo: i32, hi: i32) -> i32 {
    let iv = value.round() as i64;
    let lo64 = i64::from(lo);
    let hi64 = i64::from(hi);
    if iv < lo64 {
        lo
    } else if iv > hi64 {
        hi
    } else {
        iv as i32
    }
}

/// Parse an integer string supporting decimal, `0x` hex, `0o` octal, and `0b` binary
/// prefixes (matching Python `int(s, 0)`).
#[must_use]
pub fn parse_int_auto(s: &str) -> Option<i64> {
    let t = s.trim();
    if let Some(hex) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        i64::from_str_radix(hex, 16).ok()
    } else if let Some(oct) = t.strip_prefix("0o").or_else(|| t.strip_prefix("0O")) {
        i64::from_str_radix(oct, 8).ok()
    } else if let Some(bin) = t.strip_prefix("0b").or_else(|| t.strip_prefix("0B")) {
        i64::from_str_radix(bin, 2).ok()
    } else {
        t.parse::<i64>().ok()
    }
}

/// Pure-Rust RFC 4648 standard Base64 encoder (zero extra dependencies).
#[must_use]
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
        out.push(TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// POSIX shell word splitting (mirrors Python `shlex.split`).
pub fn shlex_split(input: &str) -> Result<Vec<String>, String> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut in_word = false;
    let mut chars = input.chars().peekable();

    while let Some(ch) = chars.next() {
        match ch {
            ' ' | '\t' | '\n' | '\r' => {
                if in_word {
                    words.push(std::mem::take(&mut cur));
                    in_word = false;
                }
            }
            '\'' => {
                in_word = true;
                let mut closed = false;
                for c in chars.by_ref() {
                    if c == '\'' {
                        closed = true;
                        break;
                    }
                    cur.push(c);
                }
                if !closed {
                    return Err("No closing single quotation".to_string());
                }
            }
            '"' => {
                in_word = true;
                let mut closed = false;
                while let Some(c) = chars.next() {
                    if c == '"' {
                        closed = true;
                        break;
                    }
                    if c == '\\' {
                        match chars.peek().copied() {
                            Some(esc @ ('"' | '\\' | '$' | '`' | '\n')) => {
                                chars.next();
                                if esc != '\n' {
                                    cur.push(esc);
                                }
                            }
                            _ => cur.push('\\'),
                        }
                    } else {
                        cur.push(c);
                    }
                }
                if !closed {
                    return Err("No closing double quotation".to_string());
                }
            }
            '\\' => {
                in_word = true;
                if let Some(next_c) = chars.next() {
                    cur.push(next_c);
                } else {
                    return Err("Trailing backslash in command string".to_string());
                }
            }
            other => {
                in_word = true;
                cur.push(other);
            }
        }
    }
    if in_word {
        words.push(cur);
    }
    Ok(words)
}

/// POSIX single-quote escaping (mirrors Python `shlex.quote`).
#[must_use]
pub fn shlex_quote(s: &str) -> String {
    if s.is_empty() {
        return "''".to_string();
    }
    let safe = s.bytes().all(|b| {
        b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'@' | b'%' | b'+' | b'=' | b':' | b',' | b'.' | b'/' | b'-' | b'_'
            )
    });
    if safe {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\"'\"'"))
    }
}

pub fn make_unique_temp_dir(prefix: &str) -> Result<PathBuf, String> {
    let base = std::env::temp_dir();
    let pid = std::process::id();
    for attempt in 0u64..1000 {
        let ns = onix_darwin_core::time::now_realtime_ns().wrapping_add(attempt);
        let cand = base.join(format!("{prefix}{pid}-{ns}"));
        match fs::create_dir(&cand) {
            Ok(()) => return Ok(cand),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("Failed creating temp dir: {e}")),
        }
    }
    Err("Failed to allocate unique temporary directory".to_string())
}

pub fn make_unique_temp_file(prefix: &str, suffix: &str) -> Result<PathBuf, String> {
    let base = std::env::temp_dir();
    let pid = std::process::id();
    for attempt in 0u64..1000 {
        let ns = onix_darwin_core::time::now_realtime_ns().wrapping_add(attempt);
        let cand = base.join(format!("{prefix}{pid}-{ns}{suffix}"));
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&cand)
        {
            Ok(_) => return Ok(cand),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("Failed creating temp file: {e}")),
        }
    }
    Err("Failed to allocate unique temporary file".to_string())
}

pub trait DeviceBackend {
    fn name(&self) -> &'static str;
    fn probe(&self) -> Value;
    fn capabilities(&self) -> Value;
    fn list_apps(&self, ios_only: bool) -> Result<Value, BackendError>;
    fn launch_app(
        &self,
        bundle_id: &str,
        app_path: Option<&str>,
        args: Option<&[String]>,
    ) -> Result<Value, BackendError>;
    fn screenshot(&self, out_path: &str, fmt: Option<&str>) -> Result<Value, BackendError>;
    fn input_tap(&self, x: f64, y: f64, button: i32) -> Result<Value, BackendError>;
    fn input_swipe(
        &self,
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
        duration_ms: i32,
        steps: i32,
    ) -> Result<Value, BackendError>;
    fn input_text(&self, text: &str) -> Result<Value, BackendError>;
    fn input_key(&self, key: &str, action: &str) -> Result<Value, BackendError>;
    fn device_info(&self) -> Value {
        self.probe()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shlex_and_base64_helpers() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");

        assert_eq!(
            shlex_split("foo 'bar baz' \"qux \\\"1\\\"\"").unwrap(),
            vec!["foo", "bar baz", "qux \"1\""]
        );
        assert_eq!(shlex_quote("simple-arg_1"), "simple-arg_1");
        assert_eq!(shlex_quote("has space"), "'has space'");
        assert_eq!(parse_int_auto("0x28"), Some(40));
        assert_eq!(parse_int_auto("42"), Some(42));
    }
}
