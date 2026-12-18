// SPDX-License-Identifier: Apache-2.0

//! USB HID key mapping, coordinate formatting, simhid Unix socket I/O,
//! display size parsing, and path/process utilities.

use std::env;
use std::ffi::CString;
use std::fs;
use std::io::{Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::FileTypeExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, Instant};

use regex::Regex;

pub const DEFAULT_DEVICE: &str = "onix-ipad";

pub const HID_LEFT_SHIFT: u16 = 225;
pub const HID_LEFT_GUI: u16 = 227;
pub const HID_RETURN: u16 = 40;
pub const HID_BACKSPACE: u16 = 42;

/// USB HID Keyboard/Keypad Usage Page (0x07) mapping for ASCII characters -> `(usage_id, shift_needed)`.
pub fn usb_hid_ascii(ch: char) -> Option<(u16, bool)> {
    let pair = match ch {
        'a' => (4, false),
        'b' => (5, false),
        'c' => (6, false),
        'd' => (7, false),
        'e' => (8, false),
        'f' => (9, false),
        'g' => (10, false),
        'h' => (11, false),
        'i' => (12, false),
        'j' => (13, false),
        'k' => (14, false),
        'l' => (15, false),
        'm' => (16, false),
        'n' => (17, false),
        'o' => (18, false),
        'p' => (19, false),
        'q' => (20, false),
        'r' => (21, false),
        's' => (22, false),
        't' => (23, false),
        'u' => (24, false),
        'v' => (25, false),
        'w' => (26, false),
        'x' => (27, false),
        'y' => (28, false),
        'z' => (29, false),
        'A' => (4, true),
        'B' => (5, true),
        'C' => (6, true),
        'D' => (7, true),
        'E' => (8, true),
        'F' => (9, true),
        'G' => (10, true),
        'H' => (11, true),
        'I' => (12, true),
        'J' => (13, true),
        'K' => (14, true),
        'L' => (15, true),
        'M' => (16, true),
        'N' => (17, true),
        'O' => (18, true),
        'P' => (19, true),
        'Q' => (20, true),
        'R' => (21, true),
        'S' => (22, true),
        'T' => (23, true),
        'U' => (24, true),
        'V' => (25, true),
        'W' => (26, true),
        'X' => (27, true),
        'Y' => (28, true),
        'Z' => (29, true),
        '1' => (30, false),
        '2' => (31, false),
        '3' => (32, false),
        '4' => (33, false),
        '5' => (34, false),
        '6' => (35, false),
        '7' => (36, false),
        '8' => (37, false),
        '9' => (38, false),
        '0' => (39, false),
        '!' => (30, true),
        '@' => (31, true),
        '#' => (32, true),
        '$' => (33, true),
        '%' => (34, true),
        '^' => (35, true),
        '&' => (36, true),
        '*' => (37, true),
        '(' => (38, true),
        ')' => (39, true),
        '\n' | '\r' => (40, false),
        '\t' => (43, false),
        ' ' => (44, false),
        '-' => (45, false),
        '_' => (45, true),
        '=' => (46, false),
        '+' => (46, true),
        '[' => (47, false),
        '{' => (47, true),
        ']' => (48, false),
        '}' => (48, true),
        '\\' => (49, false),
        '|' => (49, true),
        ';' => (51, false),
        ':' => (51, true),
        '\'' => (52, false),
        '"' => (52, true),
        '`' => (53, false),
        '~' => (53, true),
        ',' => (54, false),
        '<' => (54, true),
        '.' => (55, false),
        '>' => (55, true),
        '/' => (56, false),
        '?' => (56, true),
        _ => return None,
    };
    Some(pair)
}

/// Format a screen coordinate without trailing `.0` noise or scientific notation.
pub fn fmt_coord(value: f64) -> String {
    if (value - value.round()).abs() < 1e-6 {
        return format!("{}", value.round() as i64);
    }
    let s = format!("{value:.2}");
    let trimmed = s.trim_end_matches('0').trim_end_matches('.');
    if trimmed.is_empty() || trimmed == "-0" {
        "0".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Prefix `simhid.sock` commands with `@<display_id> ` when routing to `display_id > 1`.
pub fn prefix_display_commands(commands: &[String], display_id: Option<i64>) -> Vec<String> {
    let Some(did) = display_id else {
        return commands.to_vec();
    };
    if did <= 1 {
        return commands.to_vec();
    }
    let prefix = format!("@{did} ");
    commands
        .iter()
        .map(|cmd| {
            if cmd.starts_with('@') {
                cmd.clone()
            } else {
                format!("{prefix}{cmd}")
            }
        })
        .collect()
}

pub fn parse_display_size(size_str: &str) -> Result<(u32, u32), String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"^\s*(\d+)\s*[xX]\s*(\d+)\s*$").expect("valid display size regex")
    });
    let Some(caps) = re.captures(size_str) else {
        return Err(format!(
            "Invalid display size '{size_str}' (expected WxH, e.g. 2560x1440)"
        ));
    };
    let w: u32 = caps[1]
        .parse()
        .map_err(|_| format!("Invalid display size '{size_str}'"))?;
    let h: u32 = caps[2]
        .parse()
        .map_err(|_| format!("Invalid display size '{size_str}'"))?;
    if w == 0 || h == 0 {
        return Err(format!("Display dimensions must be positive: '{size_str}'"));
    }
    Ok((w, h))
}

pub fn expand_tilde(path: &str) -> String {
    if path == "~" {
        return env::var("HOME").unwrap_or_else(|_| "~".to_string());
    }
    if let Some(rest) = path.strip_prefix("~/")
        && let Ok(home) = env::var("HOME")
    {
        return PathBuf::from(home).join(rest).to_string_lossy().into_owned();
    }
    path.to_string()
}

pub fn normalize_device_slug(device: Option<&str>) -> String {
    let env_dev = env::var("ONIX_IOS_DEVICE").unwrap_or_default();
    let raw = device
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(if env_dev.trim().is_empty() {
            DEFAULT_DEVICE
        } else {
            env_dev.as_str()
        })
        .trim();
    let slug = if raw.is_empty() { DEFAULT_DEVICE } else { raw };
    let stripped = slug.strip_prefix("device-a64-").unwrap_or(slug);
    if stripped.is_empty()
        || stripped == "."
        || stripped.contains('/')
        || stripped.contains('\\')
        || stripped.contains("..")
        || stripped.contains('\0')
    {
        DEFAULT_DEVICE.to_string()
    } else {
        stripped.to_string()
    }
}

pub fn resolve_data_root(explicit: Option<&str>) -> String {
    if let Some(exp) = explicit
        && !exp.is_empty()
    {
        return expand_tilde(exp);
    }
    if let Ok(env_root) = env::var("X86SIM_DATA") {
        let t = env_root.trim();
        if !t.is_empty() {
            return expand_tilde(t);
        }
    }
    if let Ok(xdg_data) = env::var("XDG_DATA_HOME") {
        let t = xdg_data.trim();
        if !t.is_empty() {
            return PathBuf::from(expand_tilde(t))
                .join("x86sim")
                .to_string_lossy()
                .into_owned();
        }
    }
    let home = env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
    PathBuf::from(home)
        .join(".local")
        .join("share")
        .join("x86sim")
        .to_string_lossy()
        .into_owned()
}

pub fn resolve_runtime_dir() -> String {
    if let Ok(rdir) = env::var("XDG_RUNTIME_DIR") {
        let t = rdir.trim();
        if !t.is_empty() && Path::new(t).is_dir() {
            return t.to_string();
        }
    }
    env::temp_dir().to_string_lossy().into_owned()
}

pub fn is_executable_file(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    let Ok(c_path) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    unsafe { libc::access(c_path.as_ptr(), libc::X_OK) == 0 }
}

pub fn which(binary: &str) -> Option<String> {
    if binary.contains('/') {
        let p = Path::new(binary);
        return is_executable_file(p).then(|| binary.to_string());
    }
    let path_env = env::var_os("PATH")?;
    for dir in env::split_paths(&path_env) {
        let cand = dir.join(binary);
        if is_executable_file(&cand) {
            return Some(cand.to_string_lossy().into_owned());
        }
    }
    None
}

pub fn is_unix_socket(path: &str) -> bool {
    fs::metadata(path)
        .map(|m| m.file_type().is_socket())
        .unwrap_or(false)
}

pub fn probe_unix_socket(path: &str, timeout: Duration) -> bool {
    if path.is_empty() || !is_unix_socket(path) {
        return false;
    }
    match UnixStream::connect(path) {
        Ok(stream) => {
            let _ = stream.set_read_timeout(Some(timeout));
            let _ = stream.set_write_timeout(Some(timeout));
            true
        }
        Err(_) => false,
    }
}

pub fn send_unix_lines(sock_path: &str, lines: &[String], timeout: Duration) -> Result<(), String> {
    if !Path::new(sock_path).exists() {
        return Err(format!("simhid.sock not found at {sock_path}"));
    }
    let mut stream = UnixStream::connect(sock_path)
        .map_err(|e| format!("Failed to connect to {sock_path}: {e}"))?;
    let _ = stream.set_write_timeout(Some(timeout));
    let _ = stream.set_read_timeout(Some(timeout));

    let mut payload = String::new();
    for ln in lines {
        payload.push_str(ln);
        payload.push('\n');
    }
    stream
        .write_all(payload.as_bytes())
        .map_err(|e| format!("Failed writing to {sock_path}: {e}"))?;
    stream
        .flush()
        .map_err(|e| format!("Failed flushing {sock_path}: {e}"))?;
    Ok(())
}

/// POSIX shell-style command line splitter (mirrors Python `shlex.split`).
pub fn shlex_split(input: &str) -> Result<Vec<String>, String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut in_token = false;
    let mut in_single = false;
    let mut in_double = false;
    let mut chars = input.chars().peekable();

    while let Some(c) = chars.next() {
        if in_single {
            if c == '\'' {
                in_single = false;
            } else {
                current.push(c);
            }
        } else if in_double {
            match c {
                '"' => in_double = false,
                '\\' => {
                    if let Some(&next) = chars.peek()
                        && matches!(next, '"' | '\\' | '$' | '`' | '\n')
                    {
                        chars.next();
                        if next != '\n' {
                            current.push(next);
                        }
                    } else {
                        current.push('\\');
                    }
                }
                _ => current.push(c),
            }
        } else {
            match c {
                '\'' => {
                    in_single = true;
                    in_token = true;
                }
                '"' => {
                    in_double = true;
                    in_token = true;
                }
                '\\' => {
                    if let Some(next) = chars.next() {
                        if next != '\n' {
                            current.push(next);
                            in_token = true;
                        }
                    } else {
                        return Err("Trailing backslash in command string".to_string());
                    }
                }
                c if c.is_whitespace() => {
                    if in_token {
                        args.push(std::mem::take(&mut current));
                        in_token = false;
                    }
                }
                _ => {
                    current.push(c);
                    in_token = true;
                }
            }
        }
    }

    if in_single || in_double {
        return Err("Unclosed quote in command string".to_string());
    }
    if in_token {
        args.push(current);
    }
    Ok(args)
}

pub struct CmdOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
}

/// Run a child command with captured stdout/stderr and a wall-clock timeout.
pub fn run_command_with_timeout(
    program: &str,
    args: &[String],
    env_overrides: &[(&str, &str)],
    timeout: Duration,
) -> Result<CmdOutput, String> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in env_overrides {
        cmd.env(k, v);
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Failed to spawn '{program}': {e}"))?;

    let mut stdout_pipe = child.stdout.take();
    let mut stderr_pipe = child.stderr.take();

    let out_handle = thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(ref mut p) = stdout_pipe {
            let _ = p.read_to_end(&mut buf);
        }
        String::from_utf8_lossy(&buf).into_owned()
    });
    let err_handle = thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(ref mut p) = stderr_pipe {
            let _ = p.read_to_end(&mut buf);
        }
        String::from_utf8_lossy(&buf).into_owned()
    });

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = out_handle.join();
                    let _ = err_handle.join();
                    return Err(format!(
                        "Command '{program}' timed out after {}s",
                        timeout.as_secs_f64()
                    ));
                }
                thread::sleep(Duration::from_millis(5));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("Failed waiting for '{program}': {e}"));
            }
        }
    };

    let stdout = out_handle.join().unwrap_or_default();
    let stderr = err_handle.join().unwrap_or_default();
    let exit_code = status.code().unwrap_or(-1);

    Ok(CmdOutput {
        exit_code,
        stdout,
        stderr,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fmt_coord_strips_trailing_zeros() {
        assert_eq!(fmt_coord(170.0), "170");
        assert_eq!(fmt_coord(132.5), "132.5");
        assert_eq!(fmt_coord(132.25), "132.25");
        assert_eq!(fmt_coord(-0.0), "0");
        assert_eq!(fmt_coord(110.0), "110");
    }

    #[test]
    fn prefix_display_commands_routes_secondary() {
        let cmds = vec!["pointer click 10 20".to_string()];
        assert_eq!(prefix_display_commands(&cmds, None), cmds);
        assert_eq!(prefix_display_commands(&cmds, Some(1)), cmds);
        assert_eq!(
            prefix_display_commands(&cmds, Some(2)),
            vec!["@2 pointer click 10 20".to_string()]
        );
        let already = vec!["@3 touch down 1 2".to_string()];
        assert_eq!(prefix_display_commands(&already, Some(2)), already);
    }

    #[test]
    fn parse_display_size_works() {
        assert_eq!(parse_display_size("2560x1440").expect("ok"), (2560, 1440));
        assert_eq!(parse_display_size(" 1920 X 1080 ").expect("ok"), (1920, 1080));
        assert!(parse_display_size("0x100").is_err());
        assert!(parse_display_size("bad").is_err());
    }

    #[test]
    fn shlex_split_handles_quotes_and_escapes() {
        assert_eq!(
            shlex_split("python3 '/tmp/my script.py' --flag \"hello world\"").expect("ok"),
            vec!["python3", "/tmp/my script.py", "--flag", "hello world"]
        );
        assert!(shlex_split("unclosed 'quote").is_err());
    }

    #[test]
    fn usb_hid_ascii_covers_upper_lower_digits_and_symbols() {
        assert_eq!(usb_hid_ascii('a'), Some((4, false)));
        assert_eq!(usb_hid_ascii('W'), Some((26, true)));
        assert_eq!(usb_hid_ascii('i'), Some((12, false)));
        assert_eq!(usb_hid_ascii('\n'), Some((40, false)));
        assert_eq!(usb_hid_ascii('?'), Some((56, true)));
        assert_eq!(usb_hid_ascii('€'), None);
    }

    #[test]
    fn normalize_device_slug_rejects_traversal() {
        assert_eq!(normalize_device_slug(Some("onix-iphone")), "onix-iphone");
        assert_eq!(
            normalize_device_slug(Some("device-a64-my-pad")),
            "my-pad"
        );
        assert_eq!(normalize_device_slug(Some("../etc")), DEFAULT_DEVICE);
        assert_eq!(normalize_device_slug(Some("a/b")), DEFAULT_DEVICE);
        assert_eq!(normalize_device_slug(Some("..")), DEFAULT_DEVICE);
        assert_eq!(normalize_device_slug(Some(".")), DEFAULT_DEVICE);
    }
}
