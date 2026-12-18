// SPDX-License-Identifier: Apache-2.0

//! `vphone-linux` DeviceBackend (strictly out-of-process QMP + `vphoned` IPC).
//!
//! License Firewall:
//!   - NEVER links or references `qemu-vphone` (`AGPL-3.0-or-later`) Nix store paths.
//!   - Display capture & input: QEMU QMP Unix socket (`screendump` PPM->PNG/BGRA,
//!     `input-send-event`, `send-key`, `query-status`).
//!   - App & device control: `vphoned` HTTP/1.1 JSON-RPC (`POST /v1/rpc`) over
//!     `AF_VSOCK:1339` (on Linux, with 4 MiB socket buffers) or `AF_UNIX` (`--vphoned-unix`).

use std::env;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};

use crate::ctl::codec::{encode_bgra, infer_image_format, parse_ppm_p6_to_bgra, write_image_bytes};
use crate::ctl::{
    BackendError, BackendOptions, DeviceBackend, clamp_int, host_platform_info, is_unix_socket,
    make_unique_temp_dir, which_bin,
};

fn button_to_qmp(button: i32) -> &'static str {
    match button {
        2 => "middle",
        3 => "right",
        _ => "left",
    }
}

fn key_name_to_qcode(norm: &str) -> String {
    match norm {
        "return" | "enter" | "ret" => "ret".to_string(),
        "escape" | "esc" => "esc".to_string(),
        "backspace" => "backspace".to_string(),
        "delete" => "delete".to_string(),
        "tab" => "tab".to_string(),
        "space" | "spc" => "spc".to_string(),
        "home" => "home".to_string(),
        "end" => "end".to_string(),
        "pageup" | "pgup" => "pgup".to_string(),
        "pagedown" | "pgdn" => "pgdn".to_string(),
        "left" => "left".to_string(),
        "right" => "right".to_string(),
        "up" => "up".to_string(),
        "down" => "down".to_string(),
        "shift" => "shift".to_string(),
        "ctrl" => "ctrl".to_string(),
        "alt" => "alt".to_string(),
        "meta" => "meta_l".to_string(),
        "capslock" => "caps_lock".to_string(),
        other => other.to_string(),
    }
}

fn ascii_to_qcode_plain(ch: char) -> Option<String> {
    match ch {
        '-' => Some("minus".to_string()),
        '=' => Some("equal".to_string()),
        '[' => Some("bracket_left".to_string()),
        ']' => Some("bracket_right".to_string()),
        ';' => Some("semicolon".to_string()),
        '\'' => Some("apostrophe".to_string()),
        '`' => Some("grave_accent".to_string()),
        '\\' => Some("backslash".to_string()),
        ',' => Some("comma".to_string()),
        '.' => Some("dot".to_string()),
        '/' => Some("slash".to_string()),
        ' ' => Some("spc".to_string()),
        '\n' | '\r' => Some("ret".to_string()),
        '\t' => Some("tab".to_string()),
        '0'..='9' | 'a'..='z' => Some(ch.to_string()),
        _ => None,
    }
}

fn ascii_to_qcode_shifted(ch: char) -> Option<&'static str> {
    match ch {
        '!' => Some("1"),
        '@' => Some("2"),
        '#' => Some("3"),
        '$' => Some("4"),
        '%' => Some("5"),
        '^' => Some("6"),
        '&' => Some("7"),
        '*' => Some("8"),
        '(' => Some("9"),
        ')' => Some("0"),
        '_' => Some("minus"),
        '+' => Some("equal"),
        '{' => Some("bracket_left"),
        '}' => Some("bracket_right"),
        ':' => Some("semicolon"),
        '"' => Some("apostrophe"),
        '~' => Some("grave_accent"),
        '|' => Some("backslash"),
        '<' => Some("comma"),
        '>' => Some("dot"),
        '?' => Some("slash"),
        _ => None,
    }
}

#[must_use]
pub fn norm_to_abs(nx: f64, ny: f64) -> (i32, i32) {
    let fx = nx.clamp(0.0, 1.0);
    let fy = ny.clamp(0.0, 1.0);
    (
        clamp_int(fx * 32767.0, 0, 32767),
        clamp_int(fy * 32767.0, 0, 32767),
    )
}

pub fn parse_vsock_spec(spec: &str) -> Result<(u32, u32), String> {
    if let Some((cid_s, port_s)) = spec.split_once(':') {
        let cid = cid_s
            .trim()
            .parse::<u32>()
            .map_err(|e| format!("Invalid vsock CID '{cid_s}': {e}"))?;
        let port = port_s
            .trim()
            .parse::<u32>()
            .map_err(|e| format!("Invalid vsock port '{port_s}': {e}"))?;
        Ok((cid, port))
    } else {
        let cid = spec
            .trim()
            .parse::<u32>()
            .map_err(|e| format!("Invalid vsock CID '{spec}': {e}"))?;
        Ok((cid, 1339))
    }
}

pub struct QmpClient {
    reader: BufReader<UnixStream>,
    writer: UnixStream,
}

impl QmpClient {
    pub fn connect(path: &str, timeout: Duration) -> Result<Self, String> {
        let stream = UnixStream::connect(path)
            .map_err(|e| format!("Failed connecting to QMP socket {path}: {e}"))?;
        let _ = stream.set_read_timeout(Some(timeout));
        let _ = stream.set_write_timeout(Some(timeout));
        let writer = stream
            .try_clone()
            .map_err(|e| format!("Failed cloning QMP socket: {e}"))?;
        let reader = BufReader::new(stream);
        let mut client = Self { reader, writer };
        let greeting = client.read_json_line()?;
        if greeting.get("QMP").is_none() {
            return Err(format!("Unexpected QMP greeting from {path}: {greeting}"));
        }
        let cap = client.execute("qmp_capabilities", None)?;
        if let Some(err) = cap.get("error") {
            return Err(format!("qmp_capabilities failed: {err}"));
        }
        Ok(client)
    }

    fn read_json_line(&mut self) -> Result<Value, String> {
        let mut line = String::new();
        let n = self
            .reader
            .read_line(&mut line)
            .map_err(|e| format!("QMP socket read error: {e}"))?;
        if n == 0 {
            return Err("QMP socket closed unexpectedly".to_string());
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return Err("Empty QMP line".to_string());
        }
        serde_json::from_str(trimmed).map_err(|e| format!("Invalid QMP JSON: {e}"))
    }

    pub fn execute(&mut self, cmd: &str, arguments: Option<Value>) -> Result<Value, String> {
        let mut msg = json!({"execute": cmd});
        if let Some(args) = arguments
            && let Some(obj) = msg.as_object_mut()
        {
            obj.insert("arguments".to_string(), args);
        }
        let mut payload =
            serde_json::to_string(&msg).map_err(|e| format!("QMP serialize error: {e}"))?;
        payload.push('\n');
        self.writer
            .write_all(payload.as_bytes())
            .map_err(|e| format!("QMP write error: {e}"))?;
        self.writer
            .flush()
            .map_err(|e| format!("QMP flush error: {e}"))?;

        loop {
            let reply = self.read_json_line()?;
            if reply.get("return").is_some() || reply.get("error").is_some() {
                return Ok(reply);
            }
        }
    }

    pub fn query_status(&mut self) -> Result<Value, String> {
        let res = self.execute("query-status", None)?;
        if let Some(err) = res.get("error") {
            return Err(format!("QMP query-status failed: {err}"));
        }
        Ok(res.get("return").cloned().unwrap_or_else(|| json!({})))
    }

    pub fn screendump_bgra(&mut self, tmp_ppm_path: &Path) -> Result<(u32, u32, Vec<u8>), String> {
        let res = self.execute(
            "screendump",
            Some(json!({"filename": tmp_ppm_path.to_string_lossy()})),
        )?;
        if let Some(err) = res.get("error") {
            return Err(format!("QMP screendump failed: {err}"));
        }
        let ppm_bytes =
            fs::read(tmp_ppm_path).map_err(|e| format!("Failed reading screendump PPM: {e}"))?;
        parse_ppm_p6_to_bgra(&ppm_bytes)
    }

    pub fn input_send_event(&mut self, events: Value) -> Result<Value, String> {
        let res = self.execute("input-send-event", Some(json!({"events": events})))?;
        if let Some(err) = res.get("error") {
            return Err(format!("QMP input-send-event failed: {err}"));
        }
        Ok(res)
    }

    pub fn send_key(
        &mut self,
        qcodes: &[String],
        hold_time_ms: Option<i32>,
    ) -> Result<Value, String> {
        let keys: Vec<Value> = qcodes
            .iter()
            .map(|qc| json!({"type": "qcode", "data": qc}))
            .collect();
        let mut args = json!({"keys": keys});
        if let Some(ht) = hold_time_ms
            && let Some(obj) = args.as_object_mut()
        {
            obj.insert("hold-time".to_string(), json!(ht));
        }
        let res = self.execute("send-key", Some(args))?;
        if let Some(err) = res.get("error") {
            return Err(format!("QMP send-key failed: {err}"));
        }
        Ok(res)
    }
}

const MAX_HTTP_HEADER_BYTES: usize = 64 * 1024;
const MAX_HTTP_BODY_BYTES: usize = 16 * 1024 * 1024;
const MAX_HYBRID_HANDSHAKE_BYTES: usize = 256;

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

fn find_crlf(buf: &[u8], start: usize) -> Option<usize> {
    if start >= buf.len() {
        return None;
    }
    buf[start..]
        .windows(2)
        .position(|w| w == b"\r\n")
        .map(|rel| start + rel)
}

fn decode_http_chunked(raw: &[u8], max_bytes: usize) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    loop {
        let line_end = find_crlf(raw, pos)
            .ok_or_else(|| "truncated chunked encoding: missing chunk-size CRLF".to_string())?;
        let size_line = std::str::from_utf8(&raw[pos..line_end])
            .map_err(|e| format!("invalid UTF-8 in chunk size line: {e}"))?;
        let hex_part = size_line.split(';').next().unwrap_or("").trim();
        let chunk_size = usize::from_str_radix(hex_part, 16)
            .map_err(|_| format!("invalid hex chunk size {hex_part:?}"))?;
        pos = line_end + 2;
        if chunk_size == 0 {
            // Expect final CRLF (or optional trailers followed by CRLF).
            if raw[pos..].starts_with(b"\r\n") {
                return Ok(out);
            }
            let mut tpos = pos;
            loop {
                let tend = find_crlf(raw, tpos).ok_or_else(|| {
                    "truncated chunked encoding: missing terminating CRLF".to_string()
                })?;
                if tend == tpos {
                    return Ok(out);
                }
                tpos = tend + 2;
            }
        }
        let next_total = out
            .len()
            .checked_add(chunk_size)
            .ok_or_else(|| "chunked body size overflow".to_string())?;
        if next_total > max_bytes {
            return Err(format!(
                "vphoned chunked HTTP body exceeds {max_bytes}-byte limit"
            ));
        }
        let data_end = pos
            .checked_add(chunk_size)
            .ok_or_else(|| "chunked body offset overflow".to_string())?;
        if data_end.checked_add(2).is_none_or(|e| e > raw.len()) {
            return Err(format!(
                "truncated chunked body: expected {chunk_size} bytes + CRLF"
            ));
        }
        if &raw[data_end..data_end + 2] != b"\r\n" {
            return Err("malformed chunked encoding: missing CRLF after chunk payload".to_string());
        }
        out.extend_from_slice(&raw[pos..data_end]);
        pos = data_end + 2;
    }
}

fn http_jsonrpc_exchange<S: Read + Write>(
    stream: &mut S,
    method: &str,
    params: &Value,
) -> Result<Value, String> {
    let body = serde_json::to_vec(&json!({
        "method": method,
        "params": params,
        "id": 1,
    }))
    .map_err(|e| format!("Failed serializing vphoned RPC body: {e}"))?;

    let header = format!(
        "POST /v1/rpc HTTP/1.1\r\n\
         Host: localhost\r\n\
         Connection: close\r\n\
         Content-Type: application/json\r\n\
         Content-Length: {}\r\n\
         \r\n",
        body.len()
    );
    let mut req_bytes = Vec::with_capacity(header.len() + body.len());
    req_bytes.extend_from_slice(header.as_bytes());
    req_bytes.extend_from_slice(&body);
    stream
        .write_all(&req_bytes)
        .and_then(|()| stream.flush())
        .map_err(|e| format!("vphoned write error: {e}"))?;

    let mut raw: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 65536];
    let header_end = loop {
        if let Some(pos) = find_header_end(&raw) {
            if pos > MAX_HTTP_HEADER_BYTES {
                return Err(format!(
                    "vphoned HTTP response headers exceed {MAX_HTTP_HEADER_BYTES}-byte limit"
                ));
            }
            break pos;
        }
        if raw.len() > MAX_HTTP_HEADER_BYTES {
            return Err(format!(
                "vphoned HTTP response headers exceed {MAX_HTTP_HEADER_BYTES}-byte limit"
            ));
        }
        let n = stream
            .read(&mut chunk)
            .map_err(|e| format!("vphoned read error: {e}"))?;
        if n == 0 {
            return Err(format!(
                "Incomplete HTTP response from vphoned: {:?}",
                String::from_utf8_lossy(&raw)
            ));
        }
        raw.extend_from_slice(&chunk[..n]);
    };

    let header_str = String::from_utf8_lossy(&raw[..header_end]);
    let mut lines = header_str.split("\r\n");
    let status_line = lines.next().unwrap_or("");
    let mut content_length: Option<usize> = None;
    let mut is_chunked = false;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim();
            if key.eq_ignore_ascii_case("content-length") {
                let parsed = v
                    .trim()
                    .parse::<usize>()
                    .map_err(|_| format!("invalid vphoned Content-Length: {:?}", v.trim()))?;
                if parsed > MAX_HTTP_BODY_BYTES {
                    return Err(format!(
                        "vphoned Content-Length {parsed} exceeds {MAX_HTTP_BODY_BYTES}-byte limit"
                    ));
                }
                content_length = Some(parsed);
            } else if key.eq_ignore_ascii_case("transfer-encoding")
                && v.split(',')
                    .any(|tok| tok.trim().eq_ignore_ascii_case("chunked"))
            {
                is_chunked = true;
            }
        }
    }

    let mut body_buf = raw[header_end + 4..].to_vec();
    if is_chunked {
        let max_wire = MAX_HTTP_BODY_BYTES.saturating_add(MAX_HTTP_HEADER_BYTES);
        loop {
            if let Ok(decoded) = decode_http_chunked(&body_buf, MAX_HTTP_BODY_BYTES) {
                body_buf = decoded;
                break;
            }
            if body_buf.len() > max_wire {
                return Err(format!(
                    "vphoned chunked HTTP response exceeds {MAX_HTTP_BODY_BYTES}-byte limit"
                ));
            }
            let n = stream
                .read(&mut chunk)
                .map_err(|e| format!("vphoned body read error: {e}"))?;
            if n == 0 {
                body_buf = decode_http_chunked(&body_buf, MAX_HTTP_BODY_BYTES)?;
                break;
            }
            body_buf.extend_from_slice(&chunk[..n]);
        }
    } else if let Some(cl) = content_length {
        while body_buf.len() < cl {
            let n = stream
                .read(&mut chunk)
                .map_err(|e| format!("vphoned body read error: {e}"))?;
            if n == 0 {
                return Err(format!(
                    "vphoned truncated HTTP body: expected {cl} bytes, got {}",
                    body_buf.len()
                ));
            }
            body_buf.extend_from_slice(&chunk[..n]);
        }
        body_buf.truncate(cl);
    } else {
        loop {
            if body_buf.len() > MAX_HTTP_BODY_BYTES {
                return Err(format!(
                    "vphoned HTTP body exceeds {MAX_HTTP_BODY_BYTES}-byte limit"
                ));
            }
            let n = stream
                .read(&mut chunk)
                .map_err(|e| format!("vphoned body read error: {e}"))?;
            if n == 0 {
                break;
            }
            body_buf.extend_from_slice(&chunk[..n]);
        }
    }

    let status_code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok());
    if status_code != Some(200) {
        let preview_len = body_buf.len().min(256);
        return Err(format!(
            "vphoned HTTP error {status_line}: {:?}",
            String::from_utf8_lossy(&body_buf[..preview_len])
        ));
    }

    let reply: Value = serde_json::from_slice(&body_buf)
        .map_err(|e| format!("Invalid JSON from vphoned: {e}"))?;
    if let Some(err) = reply.get("error")
        && !err.is_null()
    {
        return Err(format!("vphoned RPC {method} error: {err}"));
    }
    Ok(reply)
}

#[cfg(target_os = "linux")]
fn open_vsock_stream(cid: u32, port: u32, timeout: Duration) -> Result<std::fs::File, String> {
    use std::os::fd::FromRawFd;

    const SO_VM_SOCKETS_BUFFER_SIZE: libc::c_int = 0;
    const SO_VM_SOCKETS_BUFFER_MAX_SIZE: libc::c_int = 2;

    let fd = unsafe { libc::socket(libc::AF_VSOCK, libc::SOCK_STREAM, 0) };
    if fd < 0 {
        return Err(format!(
            "Failed creating AF_VSOCK socket: {}",
            std::io::Error::last_os_error()
        ));
    }
    let file = unsafe { std::fs::File::from_raw_fd(fd) };

    let buf_sz: u64 = 4 << 20;
    for opt in [SO_VM_SOCKETS_BUFFER_MAX_SIZE, SO_VM_SOCKETS_BUFFER_SIZE] {
        unsafe {
            let _ = libc::setsockopt(
                fd,
                libc::AF_VSOCK,
                opt,
                (&raw const buf_sz).cast::<libc::c_void>(),
                std::mem::size_of::<u64>() as libc::socklen_t,
            );
        }
    }

    let tv = libc::timeval {
        tv_sec: timeout.as_secs() as libc::time_t,
        tv_usec: timeout.subsec_micros() as libc::suseconds_t,
    };
    for opt in [libc::SO_RCVTIMEO, libc::SO_SNDTIMEO] {
        unsafe {
            let _ = libc::setsockopt(
                fd,
                libc::SOL_SOCKET,
                opt,
                (&raw const tv).cast::<libc::c_void>(),
                std::mem::size_of::<libc::timeval>() as libc::socklen_t,
            );
        }
    }

    let mut addr: libc::sockaddr_vm = unsafe { std::mem::zeroed() };
    addr.svm_family = libc::AF_VSOCK as libc::sa_family_t;
    addr.svm_cid = cid;
    addr.svm_port = port;

    let rc = unsafe {
        libc::connect(
            fd,
            (&raw const addr).cast::<libc::sockaddr>(),
            std::mem::size_of::<libc::sockaddr_vm>() as libc::socklen_t,
        )
    };
    if rc != 0 {
        return Err(format!(
            "Failed connecting AF_VSOCK {cid}:{port}: {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(file)
}

#[cfg(not(target_os = "linux"))]
fn open_vsock_stream(_cid: u32, _port: u32, _timeout: Duration) -> Result<std::fs::File, String> {
    Err("AF_VSOCK is unavailable on this host".to_string())
}

pub fn vphoned_rpc(
    method: &str,
    params: &Value,
    vsock_spec: Option<&str>,
    unix_path: Option<&str>,
    uds_hybrid: bool,
    timeout: Duration,
) -> Result<Value, String> {
    if let Some(upath) = unix_path.filter(|s| !s.is_empty()) {
        let mut stream = UnixStream::connect(upath)
            .map_err(|e| format!("Failed connecting to vphoned Unix socket {upath}: {e}"))?;
        let _ = stream.set_read_timeout(Some(timeout));
        let _ = stream.set_write_timeout(Some(timeout));
        if uds_hybrid {
            stream
                .write_all(b"CONNECT 1339\n")
                .map_err(|e| format!("vphoned UDS hybrid handshake write failed: {e}"))?;
            let mut ok_line: Vec<u8> = Vec::new();
            let mut byte = [0u8; 1];
            loop {
                let n = stream
                    .read(&mut byte)
                    .map_err(|e| format!("vphoned UDS hybrid handshake read failed: {e}"))?;
                if n == 0 {
                    return Err("vphoned UDS hybrid handshake closed".to_string());
                }
                ok_line.push(byte[0]);
                if byte[0] == b'\n' {
                    break;
                }
                if ok_line.len() >= MAX_HYBRID_HANDSHAKE_BYTES {
                    return Err(format!(
                        "vphoned UDS hybrid handshake exceeded {MAX_HYBRID_HANDSHAKE_BYTES} bytes"
                    ));
                }
            }
            if !ok_line.starts_with(b"OK") {
                return Err(format!(
                    "vphoned UDS hybrid handshake rejected: {:?}",
                    String::from_utf8_lossy(&ok_line)
                ));
            }
        }
        return http_jsonrpc_exchange(&mut stream, method, params);
    }

    if let Some(vspec) = vsock_spec.filter(|s| !s.is_empty()) {
        let (cid, port) = parse_vsock_spec(vspec)?;
        let mut stream = open_vsock_stream(cid, port, timeout)?;
        return http_jsonrpc_exchange(&mut stream, method, params);
    }

    Err("Either vsock_spec or unix_path must be specified".to_string())
}

#[derive(Debug, Clone)]
pub struct VphoneBackend {
    pub qmp_sock: String,
    pub vphoned_vsock: Option<String>,
    pub vphoned_unix: Option<String>,
    pub vphoned_uds_hybrid: bool,
    pub timeout: Duration,
}

impl VphoneBackend {
    pub const DISPLAY_NAME: &'static str = "vphone-linux (QEMU vresearch101 QMP + vphoned IPC)";
    pub const ISOLATION_BOUNDARY: &'static str =
        "out_of_process_ipc:qmp_unix+vphoned_vsock_or_unix";

    #[must_use]
    pub fn from_options(opts: &BackendOptions) -> Self {
        let xdg_rt = env::var("XDG_RUNTIME_DIR")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        let default_qmp = match &xdg_rt {
            Some(rt) => Path::new(rt)
                .join("onix-vphone-qmp.sock")
                .to_string_lossy()
                .into_owned(),
            None => "/run/onix-vphone/qmp.sock".to_string(),
        };
        let default_vph = match &xdg_rt {
            Some(rt) => Path::new(rt)
                .join("onix-vphoned.sock")
                .to_string_lossy()
                .into_owned(),
            None => "/run/onix-vphone/vphoned.sock".to_string(),
        };

        let qmp_sock = opts
            .qmp
            .clone()
            .or_else(|| env::var("ONIX_VPHONE_QMP").ok().filter(|s| !s.is_empty()))
            .unwrap_or(default_qmp);
        let vphoned_vsock = opts
            .vphoned_vsock
            .clone()
            .or_else(|| env::var("ONIX_VPHONE_VSOCK").ok().filter(|s| !s.is_empty()));
        let vphoned_unix = opts
            .vphoned_unix
            .clone()
            .or_else(|| env::var("ONIX_VPHONE_UNIX").ok().filter(|s| !s.is_empty()))
            .or_else(|| {
                if vphoned_vsock.is_some() {
                    None
                } else {
                    Some(default_vph)
                }
            });
        let vphoned_uds_hybrid = match opts.vphoned_uds_hybrid {
            Some(b) => b,
            None => matches!(
                env::var("ONIX_VPHONE_UDS_HYBRID")
                    .unwrap_or_default()
                    .trim(),
                "1" | "true" | "yes"
            ),
        };

        Self {
            qmp_sock,
            vphoned_vsock,
            vphoned_unix,
            vphoned_uds_hybrid,
            timeout: Duration::from_secs(10),
        }
    }

    fn open_qmp(&self) -> Result<QmpClient, BackendError> {
        if !is_unix_socket(Some(&self.qmp_sock)) {
            return Err(BackendError::new(
                "vphone",
                format!("QMP socket not reachable at {}", self.qmp_sock),
                "qmp_unavailable",
            ));
        }
        QmpClient::connect(&self.qmp_sock, self.timeout)
            .map_err(|e| BackendError::new("vphone", e, "qmp_error"))
    }

    fn vphoned_call(&self, method: &str, params: &Value) -> Result<Value, BackendError> {
        let unix_target = self
            .vphoned_unix
            .as_deref()
            .filter(|p| is_unix_socket(Some(p)));
        let vsock_target = if unix_target.is_none() {
            self.vphoned_vsock.as_deref()
        } else {
            None
        };
        if unix_target.is_none() && vsock_target.is_none() {
            return Err(BackendError::new(
                "vphone",
                format!(
                    "vphoned endpoint unavailable (checked unix={:?}, vsock={:?})",
                    self.vphoned_unix, self.vphoned_vsock
                ),
                "vphoned_unavailable",
            ));
        }
        vphoned_rpc(
            method,
            params,
            vsock_target,
            unix_target,
            self.vphoned_uds_hybrid,
            self.timeout,
        )
        .map_err(|e| BackendError::new("vphone", format!("vphoned {method} failed: {e}"), "vphoned_error"))
    }
}

impl DeviceBackend for VphoneBackend {
    fn name(&self) -> &'static str {
        "vphone"
    }

    fn capabilities(&self) -> Value {
        json!({
            "backend": "vphone",
            "display_name": Self::DISPLAY_NAME,
            "isolation_boundary": Self::ISOLATION_BOUNDARY,
            "supported_hosts": ["x86_64-linux", "aarch64-linux"],
            "screenshot": true,
            "screenshot_formats": ["png", "bgra", "ppm"],
            "input_tap": true,
            "input_swipe": true,
            "input_text": true,
            "input_key": true,
            "apps_list": true,
            "apps_launch": true,
            "window_stream": true,
            "tcc_check": false,
            "byo_assets_required": true,
            "protocol": "qmp+vphoned-jsonrpc",
        })
    }

    fn probe(&self) -> Value {
        let (os_name, arch) = host_platform_info();
        let qmp_exists = is_unix_socket(Some(&self.qmp_sock));
        let mut qmp_status: Value = Value::Null;
        let mut qmp_live = false;
        if qmp_exists
            && let Ok(mut client) =
                QmpClient::connect(&self.qmp_sock, self.timeout.min(Duration::from_secs(2)))
            && let Ok(st) = client.query_status()
        {
            qmp_status = st;
            qmp_live = true;
        }

        let vphoned_unix_live = is_unix_socket(self.vphoned_unix.as_deref());
        let vphoned_configured = self.vphoned_vsock.is_some() || vphoned_unix_live;
        let bridge_bin = which_bin("onix-vphone-surface-bridge");
        let qemu_bin = which_bin("qemu-vphone-aarch64");

        let ready = qmp_live || vphoned_unix_live;
        let available = ready
            || (os_name == "linux"
                && (bridge_bin.is_some() || qemu_bin.is_some() || self.vphoned_vsock.is_some()));

        let reason = if ready {
            let mut parts: Vec<String> = Vec::new();
            if qmp_live {
                let st = qmp_status
                    .get("status")
                    .and_then(Value::as_str)
                    .unwrap_or("connected");
                parts.push(format!("QMP ({st}) at {}", self.qmp_sock));
            }
            if vphoned_unix_live {
                if let Some(ref up) = self.vphoned_unix {
                    parts.push(format!("vphoned Unix socket at {up}"));
                }
            } else if let Some(ref vs) = self.vphoned_vsock {
                parts.push(format!("vphoned vsock {vs}"));
            }
            format!("Live vphone endpoints detected: {}", parts.join(", "))
        } else if available {
            "vphone tooling available on host; no running QMP/vphoned socket detected".to_string()
        } else {
            "No running vphone QMP or vphoned socket found".to_string()
        };

        json!({
            "backend": "vphone",
            "display_name": Self::DISPLAY_NAME,
            "ready": ready,
            "available": available,
            "reason": reason,
            "host_os": os_name,
            "host_arch": arch,
            "qmp_status": qmp_status,
            "endpoints": {
                "qmp_sock": self.qmp_sock,
                "qmp_live": qmp_live,
                "vphoned_vsock": self.vphoned_vsock,
                "vphoned_unix": self.vphoned_unix,
                "vphoned_unix_live": vphoned_unix_live,
                "vphoned_configured": vphoned_configured,
            },
            "capabilities": self.capabilities(),
            "license_isolation": "AGPL-3.0-or-later qemu-vphone isolated strictly out-of-process behind QMP and AF_VSOCK/AF_UNIX",
        })
    }

    fn device_info(&self) -> Value {
        let mut info = self.probe();
        if let Some(obj) = info.as_object_mut() {
            match self.vphoned_call("device.info", &json!({})) {
                Ok(rpc_res) => {
                    let res = rpc_res.get("result").cloned().unwrap_or(rpc_res);
                    obj.insert("device_info".to_string(), res);
                }
                Err(exc) => {
                    obj.insert("device_info_error".to_string(), json!(exc.message));
                }
            }
        }
        info
    }

    fn list_apps(&self, ios_only: bool) -> Result<Value, BackendError> {
        let reply = self.vphoned_call("apps.list", &json!({"ios_only": ios_only}))?;
        let result = reply.get("result").unwrap_or(&reply);
        let apps: Vec<Value> = if let Some(arr) = result.get("apps").and_then(Value::as_array) {
            arr.clone()
        } else if let Some(arr) = result.as_array() {
            arr.clone()
        } else {
            Vec::new()
        };
        let count = apps.len();
        Ok(json!({
            "ok": true,
            "backend": "vphone",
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
        let mut params = json!({"bundle_id": bundle_id});
        if let Some(obj) = params.as_object_mut() {
            if let Some(ap) = app_path {
                obj.insert("app_path".to_string(), json!(ap));
            }
            if let Some(extra) = args
                && !extra.is_empty()
            {
                obj.insert("args".to_string(), json!(extra));
            }
        }
        let reply = self.vphoned_call("apps.launch", &params)?;
        let res = reply.get("result").cloned().unwrap_or(reply);
        Ok(json!({
            "ok": true,
            "backend": "vphone",
            "bundle_id": bundle_id,
            "launched": true,
            "result": res,
        }))
    }

    fn screenshot(&self, out_path: &str, fmt: Option<&str>) -> Result<Value, BackendError> {
        let target_fmt = infer_image_format(Some(out_path), fmt);
        let mut qmp = self.open_qmp()?;
        let tmp_dir = make_unique_temp_dir("onix-vphone-shot-")
            .map_err(|e| BackendError::new("vphone", e, "io_error"))?;
        let tmp_ppm = tmp_dir.join("frame.ppm");
        let dump_res = qmp.screendump_bgra(&tmp_ppm);
        let _ = fs::remove_file(&tmp_ppm);
        let _ = fs::remove_dir(&tmp_dir);

        let (width, height, bgra) = dump_res.map_err(|e| {
            BackendError::new(
                "vphone",
                format!("QMP screendump failed: {e}"),
                "qmp_screendump_failed",
            )
        })?;
        let payload = encode_bgra(width, height, &bgra, &target_fmt)
            .map_err(|e| BackendError::new("vphone", e, "encode_error"))?;
        let mut meta = write_image_bytes(out_path, width, height, &payload, &target_fmt)
            .map_err(|e| BackendError::new("vphone", e, "io_error"))?;
        meta.insert("ok".to_string(), json!(true));
        meta.insert("backend".to_string(), json!("vphone"));
        meta.insert("qmp_sock".to_string(), json!(self.qmp_sock));
        Ok(Value::Object(meta))
    }

    fn input_tap(&self, x: f64, y: f64, button: i32) -> Result<Value, BackendError> {
        let (ax, ay) = norm_to_abs(x, y);
        let btn_name = button_to_qmp(button);
        let mut qmp = self.open_qmp()?;
        qmp.input_send_event(json!([
            {"type": "abs", "data": {"axis": "x", "value": ax}},
            {"type": "abs", "data": {"axis": "y", "value": ay}},
            {"type": "btn", "data": {"down": true, "button": btn_name}},
        ]))
        .and_then(|_| {
            qmp.input_send_event(json!([
                {"type": "btn", "data": {"down": false, "button": btn_name}},
            ]))
        })
        .map_err(|e| {
            BackendError::new("vphone", format!("QMP tap failed: {e}"), "qmp_input_failed")
        })?;

        Ok(json!({
            "ok": true,
            "backend": "vphone",
            "action": "tap",
            "x": x,
            "y": y,
            "abs_x": ax,
            "abs_y": ay,
            "button": btn_name,
        }))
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
        let (sx, sy) = norm_to_abs(x1, y1);
        let (ex, ey) = norm_to_abs(x2, y2);
        let nsteps = steps.max(1);
        let clamped_ms = duration_ms.clamp(0, 5000) as u64;
        let step_delay = if clamped_ms > 0 {
            Duration::from_millis(clamped_ms) / (nsteps as u32)
        } else {
            Duration::ZERO
        };
        let mut qmp = self.open_qmp()?;
        let res: Result<(), String> = (|| {
            qmp.input_send_event(json!([
                {"type": "abs", "data": {"axis": "x", "value": sx}},
                {"type": "abs", "data": {"axis": "y", "value": sy}},
                {"type": "btn", "data": {"down": true, "button": "left"}},
            ]))?;
            for i in 1..=nsteps {
                if !step_delay.is_zero() {
                    std::thread::sleep(step_delay);
                }
                let frac = f64::from(i) / f64::from(nsteps);
                let cx = clamp_int(f64::from(sx) + f64::from(ex - sx) * frac, 0, 32767);
                let cy = clamp_int(f64::from(sy) + f64::from(ey - sy) * frac, 0, 32767);
                qmp.input_send_event(json!([
                    {"type": "abs", "data": {"axis": "x", "value": cx}},
                    {"type": "abs", "data": {"axis": "y", "value": cy}},
                ]))?;
            }
            qmp.input_send_event(json!([
                {"type": "btn", "data": {"down": false, "button": "left"}},
            ]))?;
            Ok(())
        })();
        res.map_err(|e| {
            BackendError::new(
                "vphone",
                format!("QMP swipe failed: {e}"),
                "qmp_input_failed",
            )
        })?;

        Ok(json!({
            "ok": true,
            "backend": "vphone",
            "action": "swipe",
            "x1": x1,
            "y1": y1,
            "x2": x2,
            "y2": y2,
            "duration_ms": duration_ms,
            "steps": nsteps,
        }))
    }

    fn input_text(&self, text: &str) -> Result<Value, BackendError> {
        let mut keys_seq: Vec<Vec<String>> = Vec::new();
        let mut skipped: Vec<String> = Vec::new();
        for ch in text.chars() {
            if let Some(qc) = ascii_to_qcode_shifted(ch) {
                keys_seq.push(vec!["shift".to_string(), qc.to_string()]);
            } else if ch.is_ascii_uppercase() {
                if let Some(qc) = ascii_to_qcode_plain(ch.to_ascii_lowercase()) {
                    keys_seq.push(vec!["shift".to_string(), qc]);
                } else {
                    skipped.push(ch.to_string());
                }
            } else if let Some(qc) = ascii_to_qcode_plain(ch) {
                keys_seq.push(vec![qc]);
            } else {
                skipped.push(ch.to_string());
            }
        }
        if keys_seq.is_empty() {
            return Err(BackendError::new(
                "vphone",
                "No mappable ASCII characters in text input",
                "invalid_input",
            ));
        }
        let mut qmp = self.open_qmp()?;
        for combo in &keys_seq {
            qmp.send_key(combo, None).map_err(|e| {
                BackendError::new(
                    "vphone",
                    format!("QMP text input failed: {e}"),
                    "qmp_input_failed",
                )
            })?;
        }
        Ok(json!({
            "ok": true,
            "backend": "vphone",
            "action": "text",
            "length": text.chars().count(),
            "keys_sent": keys_seq.len(),
            "skipped": skipped,
        }))
    }

    fn input_key(&self, key: &str, action: &str) -> Result<Value, BackendError> {
        let norm = key.trim().to_ascii_lowercase();
        let act = action.trim().to_ascii_lowercase();
        if !matches!(act.as_str(), "press" | "down" | "up") {
            return Err(BackendError::new(
                "vphone",
                format!("Invalid key action '{action}'"),
                "invalid_input",
            ));
        }
        let qcode = key_name_to_qcode(&norm);
        let mut qmp = self.open_qmp()?;
        let res = if act == "press" {
            qmp.send_key(std::slice::from_ref(&qcode), None)
        } else {
            qmp.input_send_event(json!([
                {
                    "type": "key",
                    "data": {
                        "down": act == "down",
                        "key": {"type": "qcode", "data": qcode},
                    }
                }
            ]))
        };
        res.map_err(|e| {
            BackendError::new(
                "vphone",
                format!("QMP key input failed: {e}"),
                "qmp_input_failed",
            )
        })?;
        Ok(json!({
            "ok": true,
            "backend": "vphone",
            "action": "key",
            "key": qcode,
            "key_action": act,
        }))
    }
}
