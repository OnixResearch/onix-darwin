// SPDX-License-Identifier: Apache-2.0

//! QEMU QMP Unix-socket client, binary PPM (`P6`) -> BGRA8888 decoder, and
//! `vphoned` HTTP/1.1 JSON-RPC client (`AF_VSOCK` / `AF_UNIX` / Firecracker UDS hybrid).

use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use serde_json::{Map, Value, json};

pub const MAX_QMP_LINE_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_VPHONED_HEADER_BYTES: usize = 64 * 1024;
pub const MAX_VPHONED_BODY_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_VPHONED_HANDSHAKE_BYTES: usize = 4 * 1024;

#[must_use]
const fn is_ppm_ws(b: u8) -> bool {
    matches!(b, 0x20 | 0x09 | 0x0A | 0x0D)
}

/// Parse binary PPM (`P6`, maxval 255) into tightly packed BGRA8888.
pub fn parse_ppm_p6_to_bgra(data: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    let n = data.len();
    let mut pos = 0usize;
    let mut tokens: Vec<&[u8]> = Vec::with_capacity(4);

    while tokens.len() < 4 {
        while pos < n {
            let b = data[pos];
            if is_ppm_ws(b) {
                pos += 1;
            } else if b == b'#' {
                match data[pos..].iter().position(|&c| c == b'\n') {
                    Some(rel) => pos += rel + 1,
                    None => pos = n,
                }
            } else {
                break;
            }
        }
        if pos >= n {
            return Err("Truncated PPM header".to_string());
        }
        let start = pos;
        while pos < n && !is_ppm_ws(data[pos]) && data[pos] != b'#' {
            pos += 1;
        }
        tokens.push(&data[start..pos]);
    }

    if tokens[0] != b"P6" {
        return Err(format!(
            "Unsupported PPM magic: {:?} (expected b\"P6\")",
            String::from_utf8_lossy(tokens[0])
        ));
    }
    let width: i64 = std::str::from_utf8(tokens[1])
        .map_err(|_| "Invalid UTF-8 in PPM width".to_string())?
        .parse()
        .map_err(|_| "Invalid PPM width".to_string())?;
    let height: i64 = std::str::from_utf8(tokens[2])
        .map_err(|_| "Invalid UTF-8 in PPM height".to_string())?
        .parse()
        .map_err(|_| "Invalid PPM height".to_string())?;
    let maxval: i64 = std::str::from_utf8(tokens[3])
        .map_err(|_| "Invalid UTF-8 in PPM maxval".to_string())?
        .parse()
        .map_err(|_| "Invalid PPM maxval".to_string())?;

    if width <= 0 || height <= 0 {
        return Err(format!("Invalid PPM dimensions: {width}x{height}"));
    }
    if maxval != 255 {
        return Err(format!(
            "Unsupported PPM maxval: {maxval} (expected 255)"
        ));
    }

    // PPM P6 has exactly one single whitespace byte after maxval.
    if pos >= n || !is_ppm_ws(data[pos]) {
        return Err("Missing whitespace delimiter after PPM maxval".to_string());
    }
    pos += 1;

    let w_u32 = u32::try_from(width).map_err(|_| format!("PPM width overflow: {width}"))?;
    let h_u32 = u32::try_from(height).map_err(|_| format!("PPM height overflow: {height}"))?;
    let pixel_count = (w_u32 as usize)
        .checked_mul(h_u32 as usize)
        .ok_or_else(|| "PPM pixel count overflow".to_string())?;
    let rgb_len = pixel_count
        .checked_mul(3)
        .ok_or_else(|| "PPM RGB byte length overflow".to_string())?;
    let avail = n.saturating_sub(pos);
    if avail < rgb_len {
        return Err(format!(
            "Truncated PPM pixel data: got {avail}, expected {rgb_len}"
        ));
    }

    let bgra_len = pixel_count
        .checked_mul(4)
        .ok_or_else(|| "PPM BGRA byte length overflow".to_string())?;
    let rgb = &data[pos..pos + rgb_len];
    let mut bgra = vec![0u8; bgra_len];
    for (src, dst) in rgb
        .as_chunks::<3>()
        .0
        .iter()
        .zip(bgra.as_chunks_mut::<4>().0.iter_mut())
    {
        dst[0] = src[2]; // B
        dst[1] = src[1]; // G
        dst[2] = src[0]; // R
        dst[3] = 0xFF; // A
    }
    Ok((w_u32, h_u32, bgra))
}

/// Abstract QMP command transport so `VphoneInputSink` can be tested both in-memory
/// and against a live Unix-socket mock QMP server.
pub trait QmpTransport: Send + Sync {
    fn input_send_event(&self, events: Vec<Value>) -> Result<Value, String>;
    fn send_key(&self, qcodes: &[&str], hold_time_ms: Option<u64>) -> Result<Value, String>;
}

struct QmpConn {
    reader: BufReader<UnixStream>,
    writer: UnixStream,
}

/// Thread-safe QEMU QMP Unix-socket client.
pub struct QmpClient {
    path: PathBuf,
    timeout_secs: f64,
    inner: Mutex<Option<QmpConn>>,
}

impl QmpClient {
    fn open_conn(path: &Path, timeout_secs: f64) -> Result<QmpConn, String> {
        let stream = UnixStream::connect(path)
            .map_err(|e| format!("failed to connect to QMP socket {}: {e}", path.display()))?;
        if timeout_secs.is_finite() && timeout_secs > 0.0 {
            let dur = Duration::from_secs_f64(timeout_secs);
            let _ = stream.set_read_timeout(Some(dur));
            let _ = stream.set_write_timeout(Some(dur));
        }
        let writer = stream
            .try_clone()
            .map_err(|e| format!("failed to clone QMP socket: {e}"))?;
        let mut conn = QmpConn {
            reader: BufReader::new(stream),
            writer,
        };
        let greeting = read_qmp_json_line(&mut conn.reader)?;
        if greeting.get("QMP").is_none() {
            return Err(format!(
                "Unexpected QMP greeting from {}: {greeting}",
                path.display()
            ));
        }

        let cap_payload = b"{\"execute\":\"qmp_capabilities\"}\n";
        let cap = execute_payload_on_conn(&mut conn, cap_payload)?;
        if let Some(err) = cap.get("error") {
            return Err(format!("qmp_capabilities failed: {err}"));
        }
        Ok(conn)
    }

    pub fn connect(path: &Path, timeout_secs: f64) -> Result<Self, String> {
        let conn = Self::open_conn(path, timeout_secs)?;
        Ok(Self {
            path: path.to_path_buf(),
            timeout_secs,
            inner: Mutex::new(Some(conn)),
        })
    }

    pub fn execute(&self, cmd: &str, arguments: Option<Value>) -> Result<Value, String> {
        let mut msg = Map::new();
        msg.insert("execute".to_string(), Value::String(cmd.to_string()));
        if let Some(args) = arguments {
            msg.insert("arguments".to_string(), args);
        }
        let mut payload =
            serde_json::to_vec(&Value::Object(msg)).map_err(|e| format!("QMP encode error: {e}"))?;
        payload.push(b'\n');

        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_none() {
            let fresh = Self::open_conn(&self.path, self.timeout_secs)?;
            *guard = Some(fresh);
        }
        let res = {
            let Some(conn) = guard.as_mut() else {
                return Err("QMP connection unavailable".to_string());
            };
            execute_payload_on_conn(conn, &payload)
        };
        if res.is_err() {
            // Drop socket immediately on any mid-exchange timeout/error so delayed
            // replies on the old connection can never desync subsequent commands.
            *guard = None;
        }
        res
    }

    pub fn screendump_bgra(&self, tmp_ppm_path: &Path) -> Result<(u32, u32, Vec<u8>), String> {
        let res = self.execute(
            "screendump",
            Some(json!({ "filename": tmp_ppm_path.to_string_lossy() })),
        )?;
        if let Some(err) = res.get("error") {
            return Err(format!("QMP screendump failed: {err}"));
        }
        let ppm_bytes = fs::read(tmp_ppm_path)
            .map_err(|e| format!("failed reading screendump {}: {e}", tmp_ppm_path.display()))?;
        parse_ppm_p6_to_bgra(&ppm_bytes)
    }
}

fn execute_payload_on_conn(conn: &mut QmpConn, payload: &[u8]) -> Result<Value, String> {
    conn.writer
        .write_all(payload)
        .map_err(|e| format!("QMP write error: {e}"))?;
    conn.writer
        .flush()
        .map_err(|e| format!("QMP flush error: {e}"))?;

    loop {
        let reply = read_qmp_json_line(&mut conn.reader)?;
        // Skip asynchronous QMP {"event": ...} notifications.
        if reply.get("return").is_some() || reply.get("error").is_some() {
            return Ok(reply);
        }
    }
}

impl QmpTransport for QmpClient {
    fn input_send_event(&self, events: Vec<Value>) -> Result<Value, String> {
        self.execute("input-send-event", Some(json!({ "events": events })))
    }

    fn send_key(&self, qcodes: &[&str], hold_time_ms: Option<u64>) -> Result<Value, String> {
        let keys: Vec<Value> = qcodes
            .iter()
            .map(|&qc| json!({ "type": "qcode", "data": qc }))
            .collect();
        let mut args = Map::new();
        args.insert("keys".to_string(), Value::Array(keys));
        if let Some(hold) = hold_time_ms {
            args.insert("hold-time".to_string(), Value::from(hold));
        }
        self.execute("send-key", Some(Value::Object(args)))
    }
}

fn read_qmp_json_line(reader: &mut BufReader<UnixStream>) -> Result<Value, String> {
    let mut raw = Vec::new();
    let n = reader
        .take((MAX_QMP_LINE_BYTES + 1) as u64)
        .read_until(b'\n', &mut raw)
        .map_err(|e| format!("QMP read error: {e}"))?;
    if n == 0 {
        return Err("QMP socket closed unexpectedly".to_string());
    }
    if raw.len() > MAX_QMP_LINE_BYTES {
        return Err(format!(
            "QMP JSON line exceeded maximum size ({MAX_QMP_LINE_BYTES} bytes)"
        ));
    }
    let text = String::from_utf8_lossy(&raw);
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err("Empty QMP line".to_string());
    }
    serde_json::from_str::<Value>(trimmed).map_err(|e| format!("QMP JSON parse error: {e}"))
}

/// Parse `CID:PORT` or `CID` (defaulting port to `1339`).
pub fn parse_vsock_spec(spec: &str) -> Result<(u32, u32), String> {
    if let Some((cid_s, port_s)) = spec.split_once(':') {
        let cid = cid_s
            .parse::<u32>()
            .map_err(|_| format!("invalid vsock CID: {cid_s:?}"))?;
        let port = port_s
            .parse::<u32>()
            .map_err(|_| format!("invalid vsock port: {port_s:?}"))?;
        Ok((cid, port))
    } else {
        let cid = spec
            .parse::<u32>()
            .map_err(|_| format!("invalid vsock CID: {spec:?}"))?;
        Ok((cid, 1339))
    }
}

#[cfg(target_os = "linux")]
struct VsockStream {
    fd: std::os::fd::OwnedFd,
}

#[cfg(target_os = "linux")]
impl VsockStream {
    fn connect(cid: u32, port: u32, timeout_secs: f64) -> Result<Self, String> {
        use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

        const SO_VM_SOCKETS_BUFFER_SIZE: libc::c_int = 0;
        const SO_VM_SOCKETS_BUFFER_MAX_SIZE: libc::c_int = 6;

        let raw_fd =
            unsafe { libc::socket(libc::AF_VSOCK, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
        if raw_fd < 0 {
            return Err(format!(
                "AF_VSOCK socket() failed: {}",
                io::Error::last_os_error()
            ));
        }
        let fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };

        // Match vphone-linux's 4 MiB send-buffer sizing so iOS vsock credit never stalls.
        let buf_sz: u64 = 4 << 20;
        for opt in [SO_VM_SOCKETS_BUFFER_MAX_SIZE, SO_VM_SOCKETS_BUFFER_SIZE] {
            unsafe {
                let _ = libc::setsockopt(
                    fd.as_raw_fd(),
                    libc::AF_VSOCK,
                    opt,
                    (&buf_sz as *const u64).cast::<libc::c_void>(),
                    std::mem::size_of::<u64>() as libc::socklen_t,
                );
            }
        }

        if timeout_secs.is_finite() && timeout_secs > 0.0 {
            let secs = timeout_secs.trunc() as libc::time_t;
            let usecs = (timeout_secs.fract() * 1_000_000.0) as libc::suseconds_t;
            let tv = libc::timeval {
                tv_sec: secs,
                tv_usec: usecs,
            };
            for opt in [libc::SO_RCVTIMEO, libc::SO_SNDTIMEO] {
                unsafe {
                    let _ = libc::setsockopt(
                        fd.as_raw_fd(),
                        libc::SOL_SOCKET,
                        opt,
                        (&tv as *const libc::timeval).cast::<libc::c_void>(),
                        std::mem::size_of::<libc::timeval>() as libc::socklen_t,
                    );
                }
            }
        }

        let mut addr: libc::sockaddr_vm = unsafe { std::mem::zeroed() };
        addr.svm_family = libc::AF_VSOCK as libc::sa_family_t;
        addr.svm_port = port;
        addr.svm_cid = cid;

        let rc = unsafe {
            libc::connect(
                fd.as_raw_fd(),
                (&addr as *const libc::sockaddr_vm).cast::<libc::sockaddr>(),
                std::mem::size_of::<libc::sockaddr_vm>() as libc::socklen_t,
            )
        };
        if rc < 0 {
            return Err(format!(
                "AF_VSOCK connect({cid}:{port}) failed: {}",
                io::Error::last_os_error()
            ));
        }
        Ok(Self { fd })
    }
}

#[cfg(target_os = "linux")]
impl Read for VsockStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        use std::os::fd::AsRawFd;
        loop {
            let n = unsafe {
                libc::recv(
                    self.fd.as_raw_fd(),
                    buf.as_mut_ptr().cast::<libc::c_void>(),
                    buf.len(),
                    0,
                )
            };
            if n < 0 {
                let err = io::Error::last_os_error();
                if err.raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                return Err(err);
            }
            return Ok(n as usize);
        }
    }
}

#[cfg(target_os = "linux")]
impl Write for VsockStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        use std::os::fd::AsRawFd;
        loop {
            let n = unsafe {
                libc::send(
                    self.fd.as_raw_fd(),
                    buf.as_ptr().cast::<libc::c_void>(),
                    buf.len(),
                    libc::MSG_NOSIGNAL,
                )
            };
            if n < 0 {
                let err = io::Error::last_os_error();
                if err.raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                return Err(err);
            }
            return Ok(n as usize);
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[must_use]
pub fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

fn decode_chunked_body<S: Read>(
    stream: &mut S,
    initial: Vec<u8>,
    max_body: usize,
) -> Result<Vec<u8>, String> {
    const MAX_CHUNK_LINE: usize = 4096;
    let mut buf = initial;
    let mut pos = 0usize;
    let mut out = Vec::new();
    let mut tmp = [0u8; 8192];

    let read_more = |stream: &mut S, buf: &mut Vec<u8>, pos: &mut usize, tmp: &mut [u8]| -> Result<usize, String> {
        if *pos > 0 && (*pos >= 65_536 || *pos == buf.len()) {
            buf.drain(..*pos);
            *pos = 0;
        }
        let n = stream
            .read(tmp)
            .map_err(|e| format!("vphoned chunked read error: {e}"))?;
        if n > 0 {
            buf.extend_from_slice(&tmp[..n]);
        }
        Ok(n)
    };

    loop {
        // Read chunk-size line terminated by CRLF.
        let crlf_rel = loop {
            if let Some(rel) = buf[pos..].windows(2).position(|w| w == b"\r\n") {
                break rel;
            }
            if buf.len() - pos > MAX_CHUNK_LINE {
                return Err("vphoned chunk header line too long".to_string());
            }
            let n = read_more(stream, &mut buf, &mut pos, &mut tmp)?;
            if n == 0 {
                return Err("Truncated chunked HTTP response from vphoned".to_string());
            }
        };
        let line_bytes = &buf[pos..pos + crlf_rel];
        let line_str = std::str::from_utf8(line_bytes)
            .map_err(|_| "Invalid UTF-8 in vphoned chunk header".to_string())?;
        let hex_part = line_str.split(';').next().unwrap_or("").trim();
        if hex_part.is_empty() {
            return Err("Empty chunk size from vphoned".to_string());
        }
        let chunk_size = usize::from_str_radix(hex_part, 16)
            .map_err(|_| format!("Invalid chunk size from vphoned: {hex_part:?}"))?;
        pos += crlf_rel + 2;

        if chunk_size == 0 {
            // Consume optional trailer lines up to the terminating empty CRLF line.
            let mut trailer_bytes = 0usize;
            loop {
                let tr_rel = loop {
                    if let Some(rel) = buf[pos..].windows(2).position(|w| w == b"\r\n") {
                        break rel;
                    }
                    if trailer_bytes + (buf.len() - pos) > MAX_VPHONED_HEADER_BYTES {
                        return Err("vphoned chunked trailers exceeded maximum size".to_string());
                    }
                    let n = read_more(stream, &mut buf, &mut pos, &mut tmp)?;
                    if n == 0 {
                        // Tolerate clean EOF right after 0\r\n\r\n if trailers were already empty,
                        // otherwise fail on truncated trailer.
                        return Err("Truncated chunked HTTP trailer from vphoned".to_string());
                    }
                };
                pos += tr_rel + 2;
                trailer_bytes += tr_rel + 2;
                if tr_rel == 0 {
                    return Ok(out);
                }
                if trailer_bytes > MAX_VPHONED_HEADER_BYTES {
                    return Err("vphoned chunked trailers exceeded maximum size".to_string());
                }
            }
        }

        let new_len = out
            .len()
            .checked_add(chunk_size)
            .ok_or_else(|| "vphoned chunked body size overflow".to_string())?;
        if new_len > max_body {
            return Err(format!(
                "vphoned chunked body exceeded maximum size ({max_body} bytes)"
            ));
        }

        while buf.len() - pos < chunk_size + 2 {
            let n = read_more(stream, &mut buf, &mut pos, &mut tmp)?;
            if n == 0 {
                return Err("Truncated chunked HTTP body from vphoned".to_string());
            }
        }
        if &buf[pos + chunk_size..pos + chunk_size + 2] != b"\r\n" {
            return Err("Invalid chunk terminator from vphoned".to_string());
        }
        out.extend_from_slice(&buf[pos..pos + chunk_size]);
        pos += chunk_size + 2;
    }
}

/// Issue one HTTP/1.1 JSON-RPC request (`POST /v1/rpc`) over an already-connected stream.
pub fn vphoned_rpc_on_stream<S: Read + Write>(
    stream: &mut S,
    method: &str,
    params: &Value,
) -> Result<Value, String> {
    let body = serde_json::to_vec(&json!({
        "method": method,
        "params": params,
        "id": 1,
    }))
    .map_err(|e| format!("vphoned JSON encode error: {e}"))?;

    let mut req = format!(
        "POST /v1/rpc HTTP/1.1\r\n\
         Host: localhost\r\n\
         Connection: close\r\n\
         Content-Type: application/json\r\n\
         Content-Length: {}\r\n\
         \r\n",
        body.len()
    )
    .into_bytes();
    req.extend_from_slice(&body);
    stream
        .write_all(&req)
        .map_err(|e| format!("vphoned write error: {e}"))?;
    stream
        .flush()
        .map_err(|e| format!("vphoned flush error: {e}"))?;

    let mut raw = Vec::new();
    let mut chunk = [0u8; 8192];
    let header_end = loop {
        if let Some(idx) = find_header_end(&raw) {
            if idx > MAX_VPHONED_HEADER_BYTES {
                return Err(format!(
                    "vphoned HTTP header exceeded maximum size ({MAX_VPHONED_HEADER_BYTES} bytes)"
                ));
            }
            break idx;
        }
        if raw.len() >= MAX_VPHONED_HEADER_BYTES {
            return Err(format!(
                "vphoned HTTP header exceeded maximum size ({MAX_VPHONED_HEADER_BYTES} bytes)"
            ));
        }
        let max_read = (MAX_VPHONED_HEADER_BYTES + 4)
            .saturating_sub(raw.len())
            .min(chunk.len());
        let n = stream
            .read(&mut chunk[..max_read])
            .map_err(|e| format!("vphoned read error: {e}"))?;
        if n == 0 {
            return Err(format!(
                "Incomplete HTTP response from vphoned: {:?}",
                String::from_utf8_lossy(&raw)
            ));
        }
        raw.extend_from_slice(&chunk[..n]);
    };

    let header_bytes = &raw[..header_end];
    let mut body_buf = raw[header_end + 4..].to_vec();
    if body_buf.len() > MAX_VPHONED_BODY_BYTES {
        return Err(format!(
            "vphoned HTTP body exceeded maximum size ({MAX_VPHONED_BODY_BYTES} bytes)"
        ));
    }

    let header_text = String::from_utf8_lossy(header_bytes);
    let mut header_lines = header_text.split("\r\n");
    let status_line = header_lines.next().unwrap_or("");
    let mut content_length: Option<usize> = None;
    let mut is_chunked = false;
    for line in header_lines {
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim();
            let val = v.trim();
            if key.eq_ignore_ascii_case("content-length") {
                if val.is_empty() || !val.bytes().all(|b| b.is_ascii_digit()) {
                    return Err(format!("Invalid Content-Length from vphoned: {val:?}"));
                }
                let parsed = val
                    .parse::<usize>()
                    .map_err(|_| format!("Invalid Content-Length from vphoned: {val:?}"))?;
                if let Some(prev) = content_length
                    && prev != parsed
                {
                    return Err("Conflicting Content-Length headers from vphoned".to_string());
                }
                content_length = Some(parsed);
            } else if key.eq_ignore_ascii_case("transfer-encoding") {
                let lower = val.to_ascii_lowercase();
                if lower.split(',').any(|tok| tok.trim() == "chunked") {
                    is_chunked = true;
                } else {
                    return Err(format!("Unsupported Transfer-Encoding from vphoned: {val:?}"));
                }
            }
        }
    }

    let body_bytes: Vec<u8> = if is_chunked {
        decode_chunked_body(stream, body_buf, MAX_VPHONED_BODY_BYTES)?
    } else if let Some(cl) = content_length {
        if cl > MAX_VPHONED_BODY_BYTES {
            return Err(format!(
                "vphoned Content-Length {cl} exceeds maximum ({MAX_VPHONED_BODY_BYTES} bytes)"
            ));
        }
        while body_buf.len() < cl {
            let rem = (cl - body_buf.len()).min(chunk.len());
            let n = stream
                .read(&mut chunk[..rem])
                .map_err(|e| format!("vphoned body read error: {e}"))?;
            if n == 0 {
                return Err(format!(
                    "Truncated HTTP body from vphoned: got {} of {cl} bytes",
                    body_buf.len()
                ));
            }
            body_buf.extend_from_slice(&chunk[..n]);
        }
        body_buf.truncate(cl);
        body_buf
    } else {
        loop {
            let n = stream
                .read(&mut chunk)
                .map_err(|e| format!("vphoned body read error: {e}"))?;
            if n == 0 {
                break;
            }
            if body_buf.len() + n > MAX_VPHONED_BODY_BYTES {
                return Err(format!(
                    "vphoned HTTP body exceeded maximum size ({MAX_VPHONED_BODY_BYTES} bytes)"
                ));
            }
            body_buf.extend_from_slice(&chunk[..n]);
        }
        body_buf
    };

    if status_line.split_whitespace().nth(1) != Some("200") {
        let preview_len = body_bytes.len().min(256);
        return Err(format!(
            "vphoned HTTP error {status_line}: {:?}",
            String::from_utf8_lossy(&body_bytes[..preview_len])
        ));
    }
    let reply: Value = serde_json::from_slice(&body_bytes)
        .map_err(|e| format!("vphoned JSON decode error: {e}"))?;
    if let Some(err) = reply.get("error")
        && !err.is_null()
    {
        return Err(format!("vphoned RPC {method} error: {err}"));
    }
    Ok(reply)
}

/// Issue one HTTP/1.1 JSON-RPC request to `vphoned` (`POST /v1/rpc`).
pub fn vphoned_rpc(
    method: &str,
    params: &Value,
    vsock_spec: Option<&str>,
    unix_path: Option<&Path>,
    uds_hybrid: bool,
    timeout_secs: f64,
) -> Result<Value, String> {
    if vsock_spec.is_none() && unix_path.is_none() {
        return Err("Either vsock_spec or unix_path must be specified".to_string());
    }

    if let Some(path) = unix_path {
        let mut sock = UnixStream::connect(path)
            .map_err(|e| format!("vphoned Unix connect {} failed: {e}", path.display()))?;
        if timeout_secs.is_finite() && timeout_secs > 0.0 {
            let dur = Duration::from_secs_f64(timeout_secs);
            let _ = sock.set_read_timeout(Some(dur));
            let _ = sock.set_write_timeout(Some(dur));
        }
        if uds_hybrid {
            sock.write_all(b"CONNECT 1339\n")
                .map_err(|e| format!("vphoned UDS hybrid write failed: {e}"))?;
            let mut ok_line = Vec::new();
            let mut b = [0u8; 1];
            while !ok_line.contains(&b'\n') {
                if ok_line.len() >= MAX_VPHONED_HANDSHAKE_BYTES {
                    return Err(format!(
                        "vphoned UDS hybrid handshake exceeded maximum size ({MAX_VPHONED_HANDSHAKE_BYTES} bytes)"
                    ));
                }
                let n = sock
                    .read(&mut b)
                    .map_err(|e| format!("vphoned UDS hybrid read failed: {e}"))?;
                if n == 0 {
                    return Err("vphoned UDS hybrid handshake closed".to_string());
                }
                ok_line.push(b[0]);
            }
            if !ok_line.starts_with(b"OK") {
                return Err(format!(
                    "vphoned UDS hybrid handshake rejected: {:?}",
                    String::from_utf8_lossy(&ok_line)
                ));
            }
        }
        return vphoned_rpc_on_stream(&mut sock, method, params);
    }

    let spec = vsock_spec.unwrap_or("3:1339");
    let (cid, port) = parse_vsock_spec(spec)?;
    #[cfg(target_os = "linux")]
    {
        let mut sock = VsockStream::connect(cid, port, timeout_secs)?;
        vphoned_rpc_on_stream(&mut sock, method, params)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (cid, port);
        Err("AF_VSOCK is unavailable on this host".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ppm_p6_parser_handles_comments_and_errors() {
        let mut ppm = b"P6\n# synthetic vphone frame\n2 2\n# maxval\n255\n".to_vec();
        ppm.extend_from_slice(&[
            10, 20, 30, // pixel 0
            40, 50, 60, // pixel 1
            70, 80, 90, // pixel 2
            100, 110, 120, // pixel 3
        ]);
        let (w, h, bgra) = parse_ppm_p6_to_bgra(&ppm).expect("valid ppm");
        assert_eq!((w, h), (2, 2));
        assert_eq!(
            bgra,
            vec![
                30, 20, 10, 0xFF, // pixel 0 BGRA
                60, 50, 40, 0xFF, // pixel 1 BGRA
                90, 80, 70, 0xFF, // pixel 2 BGRA
                120, 110, 100, 0xFF, // pixel 3 BGRA
            ]
        );

        assert!(parse_ppm_p6_to_bgra(b"P3\n1 1\n255\n1 2 3").is_err());
        assert!(parse_ppm_p6_to_bgra(b"P6\n0 1\n255\n").is_err());
        assert!(parse_ppm_p6_to_bgra(b"P6\n1 1\n65535\n\x00\x00\x00").is_err());
        assert!(parse_ppm_p6_to_bgra(b"P6\n2 2\n255\n\x01\x02").is_err());
    }

    #[test]
    fn vsock_spec_parsing() {
        assert_eq!(parse_vsock_spec("3:1339").expect("cid:port"), (3, 1339));
        assert_eq!(parse_vsock_spec("5").expect("default port"), (5, 1339));
        assert!(parse_vsock_spec("bad:1339").is_err());
    }

    #[test]
    fn vphoned_http_error_and_rpc_error_paths() {
        struct FakeHttpStream {
            written: Vec<u8>,
            response: io::Cursor<Vec<u8>>,
        }
        impl Read for FakeHttpStream {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                self.response.read(buf)
            }
        }
        impl Write for FakeHttpStream {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.written.extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let mut s_500 = FakeHttpStream {
            written: Vec::new(),
            response: io::Cursor::new(
                b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 4\r\n\r\nboom".to_vec(),
            ),
        };
        let err = vphoned_rpc_on_stream(&mut s_500, "apps.launch", &json!({})).unwrap_err();
        assert!(err.contains("500"), "{err}");

        let body = br#"{"id":1,"error":{"code":-32000,"message":"not found"}}"#;
        let mut raw = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n",
            body.len()
        )
        .into_bytes();
        raw.extend_from_slice(body);
        let mut s_rpc_err = FakeHttpStream {
            written: Vec::new(),
            response: io::Cursor::new(raw),
        };
        let err2 = vphoned_rpc_on_stream(&mut s_rpc_err, "apps.launch", &json!({})).unwrap_err();
        assert!(err2.contains("not found"), "{err2}");

        let mut s_eof = FakeHttpStream {
            written: Vec::new(),
            response: io::Cursor::new(
                b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n{\"id\":1,\"result\":{\"ok\":true}}"
                    .to_vec(),
            ),
        };
        let ok = vphoned_rpc_on_stream(&mut s_eof, "apps.launch", &json!({"bundle_id": "x"}))
            .expect("valid rpc without content-length");
        assert_eq!(ok["result"]["ok"], json!(true));
    }

    #[test]
    fn vphoned_http_strict_status_chunked_truncation_and_caps() {
        struct FakeHttpStream {
            written: Vec<u8>,
            response: io::Cursor<Vec<u8>>,
        }
        impl Read for FakeHttpStream {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                self.response.read(buf)
            }
        }
        impl Write for FakeHttpStream {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.written.extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        // 1. Exact status 200 check: "500 Error 200" and "2000 Weird" must fail.
        for bad_status in [
            b"HTTP/1.1 500 Error 200\r\nContent-Length: 10\r\n\r\n{\"id\":1}\r\n".as_slice(),
            b"HTTP/1.1 2000 Weird\r\nContent-Length: 10\r\n\r\n{\"id\":1}\r\n".as_slice(),
        ] {
            let mut s = FakeHttpStream {
                written: Vec::new(),
                response: io::Cursor::new(bad_status.to_vec()),
            };
            let err = vphoned_rpc_on_stream(&mut s, "ping", &json!({})).unwrap_err();
            assert!(err.contains("HTTP error"), "{err}");
        }

        // 2. Chunked transfer encoding decoded cleanly across multiple chunks + extension + trailer.
        let chunked = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n\
            a;ext=1\r\n{\"id\":1,\"r\r\n\
            13\r\nesult\":{\"ok\":true}}\r\n\
            0\r\nX-Trailer: ok\r\n\r\n";
        let mut s_chunk = FakeHttpStream {
            written: Vec::new(),
            response: io::Cursor::new(chunked.to_vec()),
        };
        let ok = vphoned_rpc_on_stream(&mut s_chunk, "ping", &json!({})).expect("chunked ok");
        assert_eq!(ok["result"]["ok"], json!(true));

        // 3. Truncated Content-Length body rejected on premature EOF.
        let mut s_trunc = FakeHttpStream {
            written: Vec::new(),
            response: io::Cursor::new(
                b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n{\"id\":1}".to_vec(),
            ),
        };
        let err_trunc = vphoned_rpc_on_stream(&mut s_trunc, "ping", &json!({})).unwrap_err();
        assert!(err_trunc.contains("Truncated"), "{err_trunc}");

        // 4. Oversized header (> 64 KiB) rejected.
        let mut huge_hdr = b"HTTP/1.1 200 OK\r\nX-Pad: ".to_vec();
        huge_hdr.extend(std::iter::repeat_n(b'a', MAX_VPHONED_HEADER_BYTES + 128));
        huge_hdr.extend_from_slice(b"\r\n\r\n{}");
        let mut s_hdr = FakeHttpStream {
            written: Vec::new(),
            response: io::Cursor::new(huge_hdr),
        };
        let err_hdr = vphoned_rpc_on_stream(&mut s_hdr, "ping", &json!({})).unwrap_err();
        assert!(err_hdr.contains("header exceeded"), "{err_hdr}");

        // 5. Oversized Content-Length (> 16 MiB) rejected before allocation.
        let mut s_big = FakeHttpStream {
            written: Vec::new(),
            response: io::Cursor::new(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n",
                    MAX_VPHONED_BODY_BYTES + 1
                )
                .into_bytes(),
            ),
        };
        let err_big = vphoned_rpc_on_stream(&mut s_big, "ping", &json!({})).unwrap_err();
        assert!(err_big.contains("exceeds maximum"), "{err_big}");
    }

    #[test]
    fn qmp_timeout_drops_socket_and_reconnects_without_desync() {
        use std::os::unix::net::UnixListener;
        use std::time::{SystemTime, UNIX_EPOCH};

        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("onix-qmp-desync-{}-{ts}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("qmp.sock");
        let listener = UnixListener::bind(&sock).expect("bind qmp");

        let srv = std::thread::spawn(move || {
            // Connection 1: greet, accept qmp_capabilities, stall on slow_cmd (causing client timeout),
            // then asynchronously send a late stale reply that MUST NOT be observed by subsequent commands.
            let stale_sender = {
                let (mut conn1, _) = listener.accept().expect("accept 1");
                conn1
                    .write_all(b"{\"QMP\":{\"version\":{}}}\r\n")
                    .expect("greet 1");
                let mut r1 = BufReader::new(conn1.try_clone().unwrap());
                let mut line = String::new();
                r1.read_line(&mut line).unwrap(); // qmp_capabilities
                conn1.write_all(b"{\"return\":{}}\r\n").unwrap();
                line.clear();
                r1.read_line(&mut line).unwrap(); // slow_cmd
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(150));
                    let _ = conn1.write_all(b"{\"return\":{\"stale\":true}}\r\n");
                })
            };

            // Connection 2: clean reconnect after drop -> returns fresh reply immediately.
            {
                let (mut conn2, _) = listener.accept().expect("accept 2");
                conn2
                    .write_all(b"{\"QMP\":{\"version\":{}}}\r\n")
                    .expect("greet 2");
                let mut r2 = BufReader::new(conn2.try_clone().unwrap());
                let mut line = String::new();
                r2.read_line(&mut line).unwrap(); // qmp_capabilities
                conn2.write_all(b"{\"return\":{}}\r\n").unwrap();
                line.clear();
                r2.read_line(&mut line).unwrap(); // fresh_cmd
                conn2
                    .write_all(b"{\"return\":{\"fresh\":true}}\r\n")
                    .unwrap();
            }
            let _ = stale_sender.join();
        });

        let client = QmpClient::connect(&sock, 0.1).expect("connect");
        let err = client.execute("slow_cmd", None).unwrap_err();
        assert!(err.contains("QMP read error"), "{err}");

        let ok = client.execute("fresh_cmd", None).expect("reconnect & succeed");
        assert_eq!(ok["return"]["fresh"], json!(true));
        assert!(ok["return"].get("stale").is_none());

        srv.join().expect("srv join");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn qmp_line_reader_rejects_oversized_line() {
        let (mut tx, rx) = UnixStream::pair().expect("pair");
        let writer = std::thread::spawn(move || {
            let chunk = vec![b'x'; 65_536];
            let mut sent = 0usize;
            while sent <= MAX_QMP_LINE_BYTES + 1024 {
                if tx.write_all(&chunk).is_err() {
                    break;
                }
                sent += chunk.len();
            }
        });
        let mut reader = BufReader::new(rx);
        let err = read_qmp_json_line(&mut reader).unwrap_err();
        assert!(err.contains("exceeded maximum size"), "{err}");
        drop(reader);
        let _ = writer.join();
    }

    #[test]
    fn vphoned_uds_hybrid_caps_handshake_line() {
        use std::os::unix::net::UnixListener;
        use std::time::{SystemTime, UNIX_EPOCH};

        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("onix-vph-hs-{}-{ts}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("vph.sock");
        let listener = UnixListener::bind(&sock).expect("bind");

        let srv = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().expect("accept");
            let mut tmp = [0u8; 64];
            let _ = conn.read(&mut tmp);
            let big = vec![b'A'; MAX_VPHONED_HANDSHAKE_BYTES + 128];
            let _ = conn.write_all(&big);
        });

        let err = vphoned_rpc("ping", &json!({}), None, Some(&sock), true, 2.0).unwrap_err();
        assert!(err.contains("handshake exceeded"), "{err}");
        let _ = srv.join();
        let _ = fs::remove_dir_all(&dir);
    }
}
