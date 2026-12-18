// SPDX-License-Identifier: Apache-2.0

//! `remote-mac` DeviceBackend (`onix-ios-window-host` over SSH or local `--host-cmd`).
//!
//! Hard invariants:
//!   - Strictly respects macOS TCC (Screen Recording & Accessibility): surfaces status and
//!     operator instructions via `check-permissions` / `check-tcc` and never bypasses TCC.
//!   - Speaks the locked 20-byte LE `onix-ios-window-v1` frame protocol + NDJSON input.

use std::env;
use std::io::Write;
use std::process::{Command, Output, Stdio};

use serde_json::{Map, Value, json};

use crate::ctl::codec::{encode_bgra, infer_image_format, write_image_bytes};
use crate::ctl::{
    BackendError, BackendOptions, DeviceBackend, base64_encode, clamp01, host_platform_info,
    is_executable_path, parse_int_auto, shlex_quote, shlex_split, which_bin,
};

pub const PROTO_MAGIC: &[u8; 4] = b"ONIX";
pub const PROTO_VERSION: u16 = 1;
pub const MSG_FRAME_BGRA: u16 = 1;
pub const MSG_FRAME_JPEG: u16 = 2;
pub const MSG_META_JSON: u16 = 3;

fn key_name_to_kvk(norm: &str) -> Option<u32> {
    let kvk = match norm {
        "a" => 0x00,
        "s" => 0x01,
        "d" => 0x02,
        "f" => 0x03,
        "h" => 0x04,
        "g" => 0x05,
        "z" => 0x06,
        "x" => 0x07,
        "c" => 0x08,
        "v" => 0x09,
        "b" => 0x0B,
        "q" => 0x0C,
        "w" => 0x0D,
        "e" => 0x0E,
        "r" => 0x0F,
        "y" => 0x10,
        "t" => 0x11,
        "1" => 0x12,
        "2" => 0x13,
        "3" => 0x14,
        "4" => 0x15,
        "6" => 0x16,
        "5" => 0x17,
        "9" => 0x19,
        "7" => 0x1A,
        "8" => 0x1C,
        "0" => 0x1D,
        "o" => 0x1F,
        "u" => 0x20,
        "i" => 0x22,
        "p" => 0x23,
        "return" | "enter" | "ret" => 0x24,
        "l" => 0x25,
        "j" => 0x26,
        "k" => 0x28,
        "n" => 0x2D,
        "m" => 0x2E,
        "tab" => 0x30,
        "space" | "spc" => 0x31,
        "backspace" | "delete" => 0x33,
        "escape" | "esc" => 0x35,
        "home" => 0x73,
        "pageup" => 0x74,
        "end" => 0x77,
        "pagedown" => 0x79,
        "left" => 0x7B,
        "right" => 0x7C,
        "down" => 0x7D,
        "up" => 0x7E,
        _ => return None,
    };
    Some(kvk)
}

pub type ParsedVideoFrame = (u16, u32, u32, Vec<u8>);

pub fn parse_onix_stream(data: &[u8]) -> Result<(Vec<Value>, Option<ParsedVideoFrame>), String> {
    let mut metas: Vec<Value> = Vec::new();
    let mut first_frame: Option<ParsedVideoFrame> = None;
    let mut pos = 0usize;
    let total = data.len();

    while pos + 20 <= total {
        let magic = &data[pos..pos + 4];
        let ver = u16::from_le_bytes([data[pos + 4], data[pos + 5]]);
        let mtype = u16::from_le_bytes([data[pos + 6], data[pos + 7]]);
        let w = u32::from_le_bytes([data[pos + 8], data[pos + 9], data[pos + 10], data[pos + 11]]);
        let h = u32::from_le_bytes([
            data[pos + 12],
            data[pos + 13],
            data[pos + 14],
            data[pos + 15],
        ]);
        let plen = u32::from_le_bytes([
            data[pos + 16],
            data[pos + 17],
            data[pos + 18],
            data[pos + 19],
        ]) as usize;

        if magic != PROTO_MAGIC || ver != PROTO_VERSION {
            return Err(format!(
                "Invalid onix-ios-window-v1 header at offset {pos}: magic={magic:?}, ver={ver}"
            ));
        }
        pos += 20;
        if pos.saturating_add(plen) > total {
            return Err(format!(
                "Truncated onix-ios-window-v1 payload at offset {pos}: need {plen}, have {}",
                total - pos
            ));
        }
        let payload = &data[pos..pos + plen];
        pos += plen;

        if mtype == MSG_META_JSON {
            if let Ok(v) = serde_json::from_slice::<Value>(payload) {
                metas.push(v);
            }
        } else if (mtype == MSG_FRAME_BGRA || mtype == MSG_FRAME_JPEG) && first_frame.is_none() {
            first_frame = Some((mtype, w, h, payload.to_vec()));
        }
    }

    if pos < total {
        return Err(format!(
            "Trailing truncated onix-ios-window-v1 header at offset {pos}: {} trailing bytes",
            total - pos
        ));
    }

    Ok((metas, first_frame))
}

fn validate_ssh_host(host: &str) -> Result<&str, BackendError> {
    let trimmed = host.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('-')
        || trimmed.chars().any(|c| c.is_whitespace() || c == '\0')
    {
        return Err(BackendError::new(
            "remote-mac",
            format!("Invalid SSH host {host:?}: must not be empty, start with '-', or contain whitespace"),
            "invalid_host",
        ));
    }
    Ok(trimmed)
}

#[derive(Debug, Clone)]
pub struct RemoteMacBackend {
    pub host: Option<String>,
    pub host_bin: Option<String>,
    pub host_cmd: Option<String>,
    pub bundle_id: Option<String>,
    pub app_path: Option<String>,
    pub window_id: Option<String>,
    pub synthetic_test: bool,
}

impl RemoteMacBackend {
    pub const DISPLAY_NAME: &'static str =
        "Remote macOS (onix-ios-window-host over SSH / local host-cmd)";
    pub const ISOLATION_BOUNDARY: &'static str =
        "ssh_or_subprocess:onix-ios-window-host+onix-ios-window-v1";

    #[must_use]
    pub fn from_options(opts: &BackendOptions) -> Self {
        let host = opts
            .host
            .clone()
            .or_else(|| env::var("ONIX_REMOTE_MAC_HOST").ok().filter(|s| !s.is_empty()));
        let host_bin = opts.host_bin.clone().or_else(|| {
            env::var("ONIX_REMOTE_MAC_HOST_BIN")
                .ok()
                .filter(|s| !s.is_empty())
        });
        let mut host_cmd = opts.host_cmd.clone().or_else(|| {
            env::var("ONIX_REMOTE_MAC_HOST_CMD")
                .ok()
                .filter(|s| !s.is_empty())
        });
        let bundle_id = opts.bundle_id.clone().or_else(|| {
            env::var("ONIX_REMOTE_MAC_BUNDLE_ID")
                .ok()
                .filter(|s| !s.is_empty())
        });
        let app_path = opts
            .app_path
            .clone()
            .or_else(|| env::var("ONIX_REMOTE_MAC_APP").ok().filter(|s| !s.is_empty()));
        let window_id = opts.window_id.clone().or_else(|| {
            env::var("ONIX_REMOTE_MAC_WINDOW_ID")
                .ok()
                .filter(|s| !s.is_empty())
        });

        let (os_name, arch) = host_platform_info();
        if host_cmd.is_none()
            && host.is_none()
            && os_name == "darwin"
            && arch == "aarch64"
            && let Some(local_host) = which_bin("onix-ios-window-host")
        {
            host_cmd = Some(local_host);
        }

        Self {
            host,
            host_bin,
            host_cmd,
            bundle_id,
            app_path,
            window_id,
            synthetic_test: opts.synthetic_test,
        }
    }

    fn build_command(&self, host_args: &[String]) -> Result<Vec<String>, BackendError> {
        if let Some(ref hc) = self.host_cmd {
            let mut argv = shlex_split(hc)
                .map_err(|e| BackendError::new("remote-mac", e, "invalid_host_cmd"))?;
            if argv.is_empty() {
                return Err(BackendError::new(
                    "remote-mac",
                    "Empty --host-cmd command",
                    "invalid_host_cmd",
                ));
            }
            argv.extend_from_slice(host_args);
            return Ok(argv);
        }
        if let Some(ref host) = self.host {
            let valid_host = validate_ssh_host(host)?;
            let quoted_args = host_args
                .iter()
                .map(|a| shlex_quote(a))
                .collect::<Vec<_>>()
                .join(" ");
            let remote_cmd = if let Some(ref hb) = self.host_bin {
                format!("exec {} {quoted_args}", shlex_quote(hb))
            } else {
                format!(
                    "export PATH=\"/nix/var/nix/profiles/default/bin:/run/current-system/sw/bin:\
                     $HOME/.nix-profile/bin:$HOME/.local/bin:/usr/bin:/bin\"; \
                     BIN=$(command -v onix-ios-window-host || true); \
                     if [ -z \"$BIN\" ]; then echo \"onix-ios-window-host not found on remote macOS host\" >&2; exit 127; fi; \
                     exec \"$BIN\" {quoted_args}"
                )
            };
            let b64 = base64_encode(remote_cmd.as_bytes());
            return Ok(vec![
                "ssh".to_string(),
                "-T".to_string(),
                "-o".to_string(),
                "BatchMode=yes".to_string(),
                "-o".to_string(),
                "ConnectTimeout=5".to_string(),
                "--".to_string(),
                valid_host.to_string(),
                format!("/bin/bash -c 'eval \"$(printf %s {b64} | /usr/bin/base64 -d)\"'"),
            ]);
        }
        Err(BackendError::new(
            "remote-mac",
            "remote-mac requires --host <ssh-host> or --host-cmd <local-command>",
            "remote_mac_unconfigured",
        ))
    }

    fn exec_host(
        &self,
        host_args: &[String],
        stdin_bytes: Option<&[u8]>,
        strict_stdin: bool,
    ) -> Result<Output, BackendError> {
        let argv = self.build_command(host_args)?;
        let mut cmd = Command::new(&argv[0]);
        cmd.args(&argv[1..])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if stdin_bytes.is_some() {
            cmd.stdin(Stdio::piped());
        } else {
            cmd.stdin(Stdio::null());
        }

        let mut child = cmd.spawn().map_err(|e| {
            BackendError::new(
                "remote-mac",
                format!("Failed invoking remote-mac host command: {e}"),
                "exec_error",
            )
        })?;

        let stdin_writer = if let Some(bytes) = stdin_bytes
            && let Some(mut stdin) = child.stdin.take()
        {
            let owned = bytes.to_vec();
            Some(std::thread::spawn(move || stdin.write_all(&owned)))
        } else {
            None
        };

        let output = child.wait_with_output().map_err(|e| {
            BackendError::new(
                "remote-mac",
                format!("Failed waiting for remote-mac host command: {e}"),
                "exec_error",
            )
        })?;

        if let Some(handle) = stdin_writer {
            match handle.join() {
                Ok(Ok(())) => {}
                Ok(Err(e)) if strict_stdin => {
                    return Err(BackendError::new(
                        "remote-mac",
                        format!("Failed writing NDJSON input to remote-mac host command: {e}"),
                        "stdin_write_error",
                    ));
                }
                Ok(Err(_)) => {}
                Err(_) if strict_stdin => {
                    return Err(BackendError::new(
                        "remote-mac",
                        "stdin writer thread panicked".to_string(),
                        "stdin_write_error",
                    ));
                }
                Err(_) => {}
            }
        }

        Ok(output)
    }

    pub fn check_tcc(&self) -> Result<Value, BackendError> {
        let mut proc = self.exec_host(&["check-permissions".to_string()], None, false)?;
        if !proc.status.success() {
            let proc2 = self.exec_host(&["check-tcc".to_string()], None, false)?;
            if proc2.status.success() {
                proc = proc2;
            } else {
                let rc = proc.status.code().unwrap_or(-1);
                let err = if !proc.stderr.is_empty() {
                    String::from_utf8_lossy(&proc.stderr).trim().to_string()
                } else {
                    String::from_utf8_lossy(&proc.stdout).trim().to_string()
                };
                return Err(BackendError::new(
                    "remote-mac",
                    format!("check-permissions failed (rc={rc}): {err}"),
                    "tcc_check_failed",
                ));
            }
        }
        let report: Value = serde_json::from_slice(&proc.stdout).map_err(|e| {
            BackendError::new(
                "remote-mac",
                format!("Invalid JSON from check-permissions: {e}"),
                "bad_json",
            )
        })?;
        Ok(json!({
            "ok": true,
            "backend": "remote-mac",
            "tcc": report,
        }))
    }

    fn stream_target_args(&self) -> Vec<String> {
        if self.synthetic_test {
            return vec!["--synthetic-test".to_string()];
        }
        if let Some(ref bid) = self.bundle_id {
            return vec!["--bundle-id".to_string(), bid.clone()];
        }
        if let Some(ref ap) = self.app_path {
            return vec!["--app".to_string(), ap.clone()];
        }
        if let Some(ref wid) = self.window_id {
            return vec!["--window-id".to_string(), wid.clone()];
        }
        vec!["--synthetic-test".to_string()]
    }

    fn send_ndjson_events(&self, events: &[Value]) -> Result<Map<String, Value>, BackendError> {
        let mut ndjson = String::new();
        for ev in events {
            let line = serde_json::to_string(ev)
                .map_err(|e| BackendError::new("remote-mac", e.to_string(), "serialize_error"))?;
            ndjson.push_str(&line);
            ndjson.push('\n');
        }
        ndjson.push_str("{\"type\":\"quit\"}\n");

        let mut cmd_args = vec!["stream".to_string()];
        cmd_args.extend(self.stream_target_args());
        cmd_args.extend([
            "--format".to_string(),
            "bgra".to_string(),
            "--frames".to_string(),
            "1".to_string(),
        ]);

        let proc = self.exec_host(&cmd_args, Some(ndjson.as_bytes()), true)?;
        if !proc.status.success() {
            let rc = proc.status.code().unwrap_or(-1);
            let err = String::from_utf8_lossy(&proc.stderr).trim().to_string();
            return Err(BackendError::new(
                "remote-mac",
                format!("remote-mac input stream failed (rc={rc}): {err}"),
                "input_failed",
            ));
        }

        let metas = parse_onix_stream(&proc.stdout)
            .map(|(m, _)| m)
            .unwrap_or_default();
        let warnings: Vec<Value> = metas
            .iter()
            .filter(|m| m.get("event").and_then(Value::as_str) == Some("warning"))
            .cloned()
            .collect();

        let mut map = Map::new();
        map.insert("events_sent".to_string(), json!(events.len()));
        map.insert("warnings".to_string(), Value::Array(warnings));
        map.insert("meta".to_string(), Value::Array(metas));
        Ok(map)
    }
}

impl DeviceBackend for RemoteMacBackend {
    fn name(&self) -> &'static str {
        "remote-mac"
    }

    fn capabilities(&self) -> Value {
        json!({
            "backend": "remote-mac",
            "display_name": Self::DISPLAY_NAME,
            "isolation_boundary": Self::ISOLATION_BOUNDARY,
            "supported_hosts": ["x86_64-linux", "aarch64-linux", "aarch64-darwin"],
            "screenshot": true,
            "screenshot_formats": ["png", "bgra", "ppm", "jpeg"],
            "input_tap": true,
            "input_swipe": true,
            "input_text": true,
            "input_key": true,
            "apps_list": true,
            "apps_launch": true,
            "window_stream": true,
            "tcc_check": true,
            "byo_assets_required": false,
            "protocol": "onix-ios-window-v1",
        })
    }

    fn probe(&self) -> Value {
        let (os_name, arch) = host_platform_info();
        let ssh_bin = which_bin("ssh");
        let configured = self.host_cmd.is_some() || self.host.is_some();
        let mut tcc_report: Value = Value::Null;
        let mut ready = false;

        if let Some(ref hc) = self.host_cmd {
            match self.check_tcc() {
                Ok(res) => {
                    tcc_report = res.get("tcc").cloned().unwrap_or(Value::Null);
                    ready = true;
                }
                Err(_) => {
                    if let Ok(parts) = shlex_split(hc)
                        && let Some(cmd0) = parts.first()
                    {
                        ready = which_bin(cmd0).is_some() || is_executable_path(cmd0);
                    }
                }
            }
        } else if self.host.is_some() {
            ready = ssh_bin.is_some();
        }

        let available =
            ready || (ssh_bin.is_some() && configured) || (os_name == "darwin" && arch == "aarch64");

        let reason = if ready && let Some(ref hc) = self.host_cmd {
            format!("Local/override host-cmd configured ({hc})")
        } else if ready && let Some(ref host) = self.host {
            format!("SSH remote macOS host configured ({host})")
        } else {
            "No remote-mac --host or --host-cmd configured (set ONIX_REMOTE_MAC_HOST or pass --host)"
                .to_string()
        };

        json!({
            "backend": "remote-mac",
            "display_name": Self::DISPLAY_NAME,
            "ready": ready,
            "available": available,
            "reason": reason,
            "host_os": os_name,
            "host_arch": arch,
            "tcc": tcc_report,
            "endpoints": {
                "host": self.host,
                "host_bin": self.host_bin,
                "host_cmd": self.host_cmd,
                "ssh_available": ssh_bin.is_some(),
            },
            "capabilities": self.capabilities(),
            "license_isolation": "Apache-2.0 onix-ios-window-host over SSH/subprocess; respects macOS TCC strictly",
        })
    }

    fn list_apps(&self, ios_only: bool) -> Result<Value, BackendError> {
        let mut args = vec!["list-apps".to_string()];
        if ios_only {
            args.push("--ios-only".to_string());
        }
        let proc = self.exec_host(&args, None, false)?;
        if !proc.status.success() {
            let rc = proc.status.code().unwrap_or(-1);
            let err = if !proc.stderr.is_empty() {
                String::from_utf8_lossy(&proc.stderr).trim().to_string()
            } else {
                String::from_utf8_lossy(&proc.stdout).trim().to_string()
            };
            return Err(BackendError::new(
                "remote-mac",
                format!("list-apps failed (rc={rc}): {err}"),
                "list_apps_failed",
            ));
        }
        let parsed: Value = serde_json::from_slice(&proc.stdout).map_err(|e| {
            BackendError::new(
                "remote-mac",
                format!("Invalid JSON from list-apps: {e}"),
                "bad_json",
            )
        })?;
        let apps: Vec<Value> = if let Some(arr) = parsed.get("apps").and_then(Value::as_array) {
            arr.clone()
        } else if let Some(arr) = parsed.as_array() {
            arr.clone()
        } else {
            Vec::new()
        };
        let count = apps.len();
        Ok(json!({
            "ok": true,
            "backend": "remote-mac",
            "ios_only": ios_only,
            "apps": apps,
            "count": count,
        }))
    }

    fn launch_app(
        &self,
        bundle_id: &str,
        app_path: Option<&str>,
        args: Option<&[String]>,
    ) -> Result<Value, BackendError> {
        if self.host_cmd.is_some() {
            let mut cmd_args = vec![
                "launch".to_string(),
                "--bundle-id".to_string(),
                bundle_id.to_string(),
            ];
            if let Some(ap) = app_path {
                cmd_args.push("--app".to_string());
                cmd_args.push(ap.to_string());
            }
            let proc = self.exec_host(&cmd_args, None, false)?;
            if proc.status.success() {
                let out_str = String::from_utf8_lossy(&proc.stdout).trim().to_string();
                let res_obj = if out_str.is_empty() {
                    Value::String(String::new())
                } else {
                    serde_json::from_str::<Value>(&out_str).unwrap_or(Value::String(out_str))
                };
                return Ok(json!({
                    "ok": true,
                    "backend": "remote-mac",
                    "bundle_id": bundle_id,
                    "launched": true,
                    "result": res_obj,
                }));
            }
            let rc = proc.status.code().unwrap_or(-1);
            let err = if !proc.stderr.is_empty() {
                String::from_utf8_lossy(&proc.stderr).trim().to_string()
            } else {
                String::from_utf8_lossy(&proc.stdout).trim().to_string()
            };
            return Err(BackendError::new(
                "remote-mac",
                format!("launch failed (rc={rc}): {err}"),
                "launch_failed",
            ));
        }

        if let Some(ref host) = self.host {
            let valid_host = validate_ssh_host(host)?;
            let mut target = if let Some(ap) = app_path {
                format!("open {}", shlex_quote(ap))
            } else {
                format!("open -b {}", shlex_quote(bundle_id))
            };
            if let Some(extra) = args
                && !extra.is_empty()
            {
                let quoted = extra
                    .iter()
                    .map(|a| shlex_quote(a))
                    .collect::<Vec<_>>()
                    .join(" ");
                target.push_str(" --args ");
                target.push_str(&quoted);
            }
            let b64 = base64_encode(target.as_bytes());
            let out = Command::new("ssh")
                .args([
                    "-T",
                    "-o",
                    "BatchMode=yes",
                    "-o",
                    "ConnectTimeout=5",
                    "--",
                    valid_host,
                    &format!("/bin/bash -c 'eval \"$(printf %s {b64} | /usr/bin/base64 -d)\"'"),
                ])
                .output()
                .map_err(|e| {
                    BackendError::new(
                        "remote-mac",
                        format!("Failed invoking ssh open: {e}"),
                        "exec_error",
                    )
                })?;
            if !out.status.success() {
                let rc = out.status.code().unwrap_or(-1);
                let err = if !out.stderr.is_empty() {
                    String::from_utf8_lossy(&out.stderr).trim().to_string()
                } else {
                    String::from_utf8_lossy(&out.stdout).trim().to_string()
                };
                return Err(BackendError::new(
                    "remote-mac",
                    format!("SSH open failed (rc={rc}): {err}"),
                    "launch_failed",
                ));
            }
            return Ok(json!({
                "ok": true,
                "backend": "remote-mac",
                "bundle_id": bundle_id,
                "launched": true,
                "method": "ssh_open",
            }));
        }

        Err(BackendError::new(
            "remote-mac",
            "remote-mac launch requires --host or --host-cmd",
            "remote_mac_unconfigured",
        ))
    }

    fn screenshot(&self, out_path: &str, fmt: Option<&str>) -> Result<Value, BackendError> {
        let target_fmt = infer_image_format(Some(out_path), fmt);
        let stream_fmt = if target_fmt == "jpeg" { "jpeg" } else { "bgra" };
        let mut cmd_args = vec!["stream".to_string()];
        cmd_args.extend(self.stream_target_args());
        cmd_args.extend([
            "--format".to_string(),
            stream_fmt.to_string(),
            "--frames".to_string(),
            "1".to_string(),
        ]);

        let proc = self.exec_host(&cmd_args, Some(b"{\"type\":\"quit\"}\n"), false)?;
        if !proc.status.success() {
            let rc = proc.status.code().unwrap_or(-1);
            let err = String::from_utf8_lossy(&proc.stderr).trim().to_string();
            return Err(BackendError::new(
                "remote-mac",
                format!("remote-mac stream screenshot failed (rc={rc}): {err}"),
                "screenshot_failed",
            ));
        }

        let (metas, frame) = parse_onix_stream(&proc.stdout).map_err(|e| {
            BackendError::new(
                "remote-mac",
                format!("Failed parsing onix-ios-window-v1 stream: {e}"),
                "stream_parse_error",
            )
        })?;
        let Some((mtype, w, h, raw_payload)) = frame else {
            return Err(BackendError::new(
                "remote-mac",
                format!("No video frame received from onix-ios-window-host (meta={metas:?})"),
                "no_frame",
            ));
        };

        let payload = if mtype == MSG_FRAME_BGRA {
            encode_bgra(w, h, &raw_payload, &target_fmt)
                .map_err(|e| BackendError::new("remote-mac", e, "encode_error"))?
        } else if mtype == MSG_FRAME_JPEG {
            if target_fmt != "jpeg" {
                return Err(BackendError::new(
                    "remote-mac",
                    format!(
                        "Host returned JPEG frame but output format '{target_fmt}' was requested"
                    ),
                    "format_mismatch",
                ));
            }
            raw_payload
        } else {
            return Err(BackendError::new(
                "remote-mac",
                format!("Unexpected frame msg_type={mtype}"),
                "unexpected_frame",
            ));
        };

        let mut meta = write_image_bytes(out_path, w, h, &payload, &target_fmt)
            .map_err(|e| BackendError::new("remote-mac", e, "io_error"))?;
        meta.insert("ok".to_string(), json!(true));
        meta.insert("backend".to_string(), json!("remote-mac"));
        meta.insert("stream_meta".to_string(), Value::Array(metas));
        Ok(Value::Object(meta))
    }

    fn input_tap(&self, x: f64, y: f64, button: i32) -> Result<Value, BackendError> {
        let nx = clamp01(x);
        let ny = clamp01(y);
        let mut res = self.send_ndjson_events(&[
            json!({"type": "mouse_move", "x": nx, "y": ny}),
            json!({"type": "mouse_down", "x": nx, "y": ny, "button": button}),
            json!({"type": "mouse_up", "x": nx, "y": ny, "button": button}),
        ])?;
        res.insert("ok".to_string(), json!(true));
        res.insert("backend".to_string(), json!("remote-mac"));
        res.insert("action".to_string(), json!("tap"));
        res.insert("x".to_string(), json!(nx));
        res.insert("y".to_string(), json!(ny));
        res.insert("button".to_string(), json!(button));
        Ok(Value::Object(res))
    }

    fn input_swipe(
        &self,
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
        duration_ms: i32,
        steps: i32,
    ) -> Result<Value, BackendError> {
        let sx = clamp01(x1);
        let sy = clamp01(y1);
        let ex = clamp01(x2);
        let ey = clamp01(y2);
        let nsteps = steps.max(1);
        let mut evs = vec![
            json!({"type": "mouse_move", "x": sx, "y": sy}),
            json!({"type": "mouse_down", "x": sx, "y": sy, "button": 1}),
        ];
        for i in 1..=nsteps {
            let frac = f64::from(i) / f64::from(nsteps);
            evs.push(json!({
                "type": "mouse_move",
                "x": sx + (ex - sx) * frac,
                "y": sy + (ey - sy) * frac,
            }));
        }
        evs.push(json!({"type": "mouse_up", "x": ex, "y": ey, "button": 1}));
        let mut res = self.send_ndjson_events(&evs)?;
        res.insert("ok".to_string(), json!(true));
        res.insert("backend".to_string(), json!("remote-mac"));
        res.insert("action".to_string(), json!("swipe"));
        res.insert("x1".to_string(), json!(sx));
        res.insert("y1".to_string(), json!(sy));
        res.insert("x2".to_string(), json!(ex));
        res.insert("y2".to_string(), json!(ey));
        res.insert("duration_ms".to_string(), json!(duration_ms));
        res.insert("steps".to_string(), json!(nsteps));
        Ok(Value::Object(res))
    }

    fn input_text(&self, text: &str) -> Result<Value, BackendError> {
        let mut res = self.send_ndjson_events(&[json!({"type": "text", "text": text})])?;
        res.insert("ok".to_string(), json!(true));
        res.insert("backend".to_string(), json!("remote-mac"));
        res.insert("action".to_string(), json!("text"));
        res.insert("length".to_string(), json!(text.chars().count()));
        Ok(Value::Object(res))
    }

    fn input_key(&self, key: &str, action: &str) -> Result<Value, BackendError> {
        let norm = key.trim().to_ascii_lowercase();
        let act = action.trim().to_ascii_lowercase();
        if !matches!(act.as_str(), "press" | "down" | "up") {
            return Err(BackendError::new(
                "remote-mac",
                format!("Invalid key action '{action}'"),
                "invalid_input",
            ));
        }
        let kvk = key_name_to_kvk(&norm)
            .or_else(|| parse_int_auto(&norm).and_then(|v| u32::try_from(v).ok()));
        let Some(code) = kvk else {
            return Err(BackendError::new(
                "remote-mac",
                format!("Unknown remote-mac key '{key}'"),
                "invalid_input",
            ));
        };
        let mut evs: Vec<Value> = Vec::new();
        if matches!(act.as_str(), "press" | "down") {
            evs.push(json!({"type": "key_down", "keycode": code}));
        }
        if matches!(act.as_str(), "press" | "up") {
            evs.push(json!({"type": "key_up", "keycode": code}));
        }
        let mut res = self.send_ndjson_events(&evs)?;
        res.insert("ok".to_string(), json!(true));
        res.insert("backend".to_string(), json!("remote-mac"));
        res.insert("action".to_string(), json!("key"));
        res.insert("key".to_string(), json!(norm));
        res.insert("keycode".to_string(), json!(code));
        res.insert("key_action".to_string(), json!(act));
        Ok(Value::Object(res))
    }
}
