// SPDX-License-Identifier: Apache-2.0

//! Pure-std multi-threaded HTTP/1.1 server for `onix-x86sim-web-kiosk`.
//! Serves `/`, `/index.html`, `/health`, `/frame.png`, `/stream`,
//! `POST /input`, `POST /action`, `POST /rotate`, `POST /resize`, `POST /upload`.

use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::fd::AsRawFd;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::cli::KioskArgs;
use crate::kiosk_html::{percent_decode_plus, screenshot_download_filename};
use crate::kiosk_state::{KioskState, MAX_UPLOAD_BYTES};

static KIOSK_STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn handle_kiosk_signal(_sig: libc::c_int) {
    KIOSK_STOP.store(true, Ordering::SeqCst);
}

fn install_signal_handlers() {
    KIOSK_STOP.store(false, Ordering::SeqCst);
    unsafe {
        libc::signal(libc::SIGTERM, handle_kiosk_signal as *const () as libc::sighandler_t);
        libc::signal(libc::SIGINT, handle_kiosk_signal as *const () as libc::sighandler_t);
    }
}

fn status_reason(code: u16) -> &'static str {
    match code {
        200 => "OK",
        400 => "Bad Request",
        404 => "Not Found",
        405 => "Method Not Allowed",
        413 => "Payload Too Large",
        503 => "Service Unavailable",
        _ => "Error",
    }
}

pub const MAX_HEADER_LINE_BYTES: usize = 8 * 1024;
pub const MAX_CONTROL_BODY_BYTES: usize = 64 * 1024;

struct HttpRequest {
    method: String,
    target: String,
    version: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

enum ReadRequestOutcome {
    Eof,
    Request(HttpRequest),
    HttpError { status: u16, message: String },
}

enum BoundedLine {
    Eof,
    Line(String),
    TooLong,
}

fn read_bounded_line(reader: &mut BufReader<TcpStream>, max_len: usize) -> io::Result<BoundedLine> {
    let mut buf = Vec::new();
    let n = reader
        .take((max_len + 1) as u64)
        .read_until(b'\n', &mut buf)?;
    if n == 0 {
        return Ok(BoundedLine::Eof);
    }
    if buf.len() > max_len {
        return Ok(BoundedLine::TooLong);
    }
    let text = String::from_utf8(buf)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid UTF-8 in HTTP line"))?;
    Ok(BoundedLine::Line(text))
}

fn route_body_limit(method: &str, path: &str) -> Result<usize, (u16, String)> {
    match method {
        "GET" => Ok(0),
        "POST" => match path {
            "/input" | "/action" | "/rotate" | "/resize" => Ok(MAX_CONTROL_BODY_BYTES),
            "/upload" => Ok(MAX_UPLOAD_BYTES),
            _ => Err((404, format!("not found: {path}"))),
        },
        _ => Err((405, format!("method not allowed: {method}"))),
    }
}

fn read_exact_bounded(
    reader: &mut BufReader<TcpStream>,
    len: usize,
) -> Result<Vec<u8>, (u16, String)> {
    let mut body = Vec::with_capacity(len.min(65_536));
    let mut limited = reader.take(len as u64);
    limited
        .read_to_end(&mut body)
        .map_err(|e| (400, format!("failed reading request body: {e}")))?;
    if body.len() != len {
        return Err((
            400,
            format!("truncated request body: expected {len} bytes, got {}", body.len()),
        ));
    }
    Ok(body)
}

fn read_chunked_body_bounded(
    reader: &mut BufReader<TcpStream>,
    max_body: usize,
) -> Result<Vec<u8>, (u16, String)> {
    let mut body = Vec::new();
    loop {
        let size_line = match read_bounded_line(reader, MAX_HEADER_LINE_BYTES) {
            Ok(BoundedLine::Line(s)) => s,
            Ok(BoundedLine::TooLong) => {
                return Err((400, "chunk header line too long".to_string()));
            }
            Ok(BoundedLine::Eof) => {
                return Err((400, "unexpected EOF in chunked body".to_string()));
            }
            Err(e) => return Err((400, format!("chunked read error: {e}"))),
        };
        let trimmed = size_line.trim_end_matches(['\r', '\n']);
        let hex_part = trimmed.split(';').next().unwrap_or("").trim();
        if hex_part.is_empty() {
            return Err((400, "empty chunk size".to_string()));
        }
        let chunk_size = usize::from_str_radix(hex_part, 16)
            .map_err(|_| (400, format!("invalid chunk size: {hex_part:?}")))?;
        if chunk_size == 0 {
            // Drain optional trailer headers until blank line.
            for _ in 0..64 {
                match read_bounded_line(reader, MAX_HEADER_LINE_BYTES) {
                    Ok(BoundedLine::Line(s)) => {
                        if s.trim_end_matches(['\r', '\n']).is_empty() {
                            return Ok(body);
                        }
                    }
                    Ok(BoundedLine::TooLong) => {
                        return Err((400, "chunked trailer line too long".to_string()));
                    }
                    Ok(BoundedLine::Eof) => {
                        return Err((400, "unexpected EOF in chunked trailer".to_string()));
                    }
                    Err(e) => return Err((400, format!("chunked trailer read error: {e}"))),
                }
            }
            return Err((400, "too many chunked trailer lines".to_string()));
        }
        let Some(new_len) = body.len().checked_add(chunk_size) else {
            return Err((413, format!("request body exceeds {max_body} bytes")));
        };
        if new_len > max_body {
            return Err((413, format!("request body exceeds {max_body} bytes")));
        }
        let mut chunk = Vec::with_capacity(chunk_size.min(65_536));
        reader
            .take(chunk_size as u64)
            .read_to_end(&mut chunk)
            .map_err(|e| (400, format!("chunked payload read error: {e}")))?;
        if chunk.len() != chunk_size {
            return Err((400, "truncated chunked payload".to_string()));
        }
        let mut crlf = [0u8; 2];
        reader
            .read_exact(&mut crlf)
            .map_err(|_| (400, "truncated chunk terminator".to_string()))?;
        if &crlf != b"\r\n" {
            return Err((400, "invalid chunk terminator".to_string()));
        }
        body.extend_from_slice(&chunk);
    }
}

fn split_target(target: &str) -> (&str, Option<&str>) {
    match target.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (target, None),
    }
}

fn parse_query(query: Option<&str>) -> HashMap<String, Vec<String>> {
    let mut map: HashMap<String, Vec<String>> = HashMap::new();
    let Some(q) = query else {
        return map;
    };
    for pair in q.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = match pair.split_once('=') {
            Some((a, b)) => (percent_decode_plus(a), percent_decode_plus(b)),
            None => (percent_decode_plus(pair), String::new()),
        };
        map.entry(k).or_default().push(v);
    }
    map
}

fn read_request(reader: &mut BufReader<TcpStream>) -> io::Result<ReadRequestOutcome> {
    let req_line = match read_bounded_line(reader, MAX_HEADER_LINE_BYTES)? {
        BoundedLine::Eof => return Ok(ReadRequestOutcome::Eof),
        BoundedLine::TooLong => {
            return Ok(ReadRequestOutcome::HttpError {
                status: 400,
                message: format!("request line exceeds {MAX_HEADER_LINE_BYTES} bytes"),
            });
        }
        BoundedLine::Line(s) => s,
    };
    let line = req_line.trim_end_matches(['\r', '\n']);
    let mut parts = line.split_whitespace();
    let Some(method) = parts.next() else {
        return Ok(ReadRequestOutcome::HttpError {
            status: 400,
            message: "empty request line".to_string(),
        });
    };
    let Some(target) = parts.next() else {
        return Ok(ReadRequestOutcome::HttpError {
            status: 400,
            message: "missing request target".to_string(),
        });
    };
    let version = parts.next().unwrap_or("HTTP/1.1").to_string();

    let mut headers = HashMap::new();
    let mut header_count = 0usize;
    loop {
        let hline = match read_bounded_line(reader, MAX_HEADER_LINE_BYTES)? {
            BoundedLine::Eof => break,
            BoundedLine::TooLong => {
                return Ok(ReadRequestOutcome::HttpError {
                    status: 400,
                    message: format!("header line exceeds {MAX_HEADER_LINE_BYTES} bytes"),
                });
            }
            BoundedLine::Line(s) => s,
        };
        let trimmed = hline.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        header_count += 1;
        if header_count > 128 {
            return Ok(ReadRequestOutcome::HttpError {
                status: 400,
                message: "too many headers".to_string(),
            });
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim().to_string();
            if key == "content-length"
                && let Some(prev) = headers.get(&key)
                && prev != &val
            {
                return Ok(ReadRequestOutcome::HttpError {
                    status: 400,
                    message: "conflicting Content-Length headers".to_string(),
                });
            }
            headers.insert(key, val);
        }
    }

    let (path, _query) = split_target(target);
    let max_body = match route_body_limit(method, path) {
        Ok(limit) => limit,
        Err((status, message)) => {
            return Ok(ReadRequestOutcome::HttpError { status, message });
        }
    };

    let te_hdr = headers.get("transfer-encoding").cloned();
    let cl_hdr = headers.get("content-length").cloned();

    if te_hdr.is_some() && cl_hdr.is_some() {
        return Ok(ReadRequestOutcome::HttpError {
            status: 400,
            message: "both Transfer-Encoding and Content-Length specified".to_string(),
        });
    }

    let body = if let Some(te) = te_hdr {
        if !te.trim().eq_ignore_ascii_case("chunked") {
            return Ok(ReadRequestOutcome::HttpError {
                status: 400,
                message: format!("unsupported Transfer-Encoding: {te}"),
            });
        }
        if max_body == 0 {
            return Ok(ReadRequestOutcome::HttpError {
                status: 413,
                message: "request body not allowed for this route".to_string(),
            });
        }
        match read_chunked_body_bounded(reader, max_body) {
            Ok(b) => b,
            Err((status, message)) => {
                return Ok(ReadRequestOutcome::HttpError { status, message });
            }
        }
    } else if let Some(raw_cl) = cl_hdr {
        let trimmed_cl = raw_cl.trim();
        if trimmed_cl.is_empty() || !trimmed_cl.bytes().all(|b| b.is_ascii_digit()) {
            return Ok(ReadRequestOutcome::HttpError {
                status: 400,
                message: "invalid Content-Length".to_string(),
            });
        }
        let Ok(cl) = trimmed_cl.parse::<usize>() else {
            return Ok(ReadRequestOutcome::HttpError {
                status: 400,
                message: "invalid Content-Length".to_string(),
            });
        };
        if cl > max_body {
            return Ok(ReadRequestOutcome::HttpError {
                status: 413,
                message: format!("request body exceeds {max_body} bytes"),
            });
        }
        if cl > 0 {
            match read_exact_bounded(reader, cl) {
                Ok(b) => b,
                Err((status, message)) => {
                    return Ok(ReadRequestOutcome::HttpError { status, message });
                }
            }
        } else {
            Vec::new()
        }
    } else {
        Vec::new()
    };

    Ok(ReadRequestOutcome::Request(HttpRequest {
        method: method.to_string(),
        target: target.to_string(),
        version,
        headers,
        body,
    }))
}

fn write_response(
    stream: &mut TcpStream,
    status: u16,
    content_type: &str,
    body: &[u8],
    extra_headers: &[(&str, String)],
    close_conn: bool,
) -> io::Result<()> {
    let mut hdr = format!(
        "HTTP/1.1 {status} {}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store, no-cache, must-revalidate\r\n",
        status_reason(status),
        body.len()
    );
    if close_conn {
        hdr.push_str("Connection: close\r\n");
    }
    for (k, v) in extra_headers {
        hdr.push_str(k);
        hdr.push_str(": ");
        hdr.push_str(v);
        hdr.push_str("\r\n");
    }
    hdr.push_str("\r\n");
    stream.write_all(hdr.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()
}

fn write_json(
    stream: &mut TcpStream,
    status: u16,
    obj: &Value,
    close_conn: bool,
) -> io::Result<()> {
    let body = serde_json::to_vec(obj).unwrap_or_else(|_| b"{}".to_vec());
    write_response(
        stream,
        status,
        "application/json; charset=utf-8",
        &body,
        &[],
        close_conn,
    )
}

fn is_client_disconnected(stream: &TcpStream) -> bool {
    let fd = stream.as_raw_fd();
    let mut pfd = libc::pollfd {
        fd,
        events: libc::POLLIN | libc::POLLHUP | libc::POLLERR,
        revents: 0,
    };
    let rc = unsafe { libc::poll(&mut pfd, 1, 0) };
    if rc <= 0 {
        return false;
    }
    if (pfd.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL)) != 0 {
        return true;
    }
    if (pfd.revents & libc::POLLIN) != 0 {
        let mut byte = [0u8; 1];
        let n = unsafe {
            libc::recv(
                fd,
                byte.as_mut_ptr().cast::<libc::c_void>(),
                1,
                libc::MSG_PEEK | libc::MSG_DONTWAIT,
            )
        };
        if n == 0 {
            return true;
        }
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.kind() != io::ErrorKind::WouldBlock
                && err.kind() != io::ErrorKind::Interrupted
            {
                return true;
            }
        }
    }
    false
}

fn handle_stream(stream: &mut TcpStream, state: &KioskState) {
    let hdr = "HTTP/1.1 200 OK\r\n\
Content-Type: multipart/x-mixed-replace; boundary=frame\r\n\
Cache-Control: no-store, no-cache, must-revalidate\r\n\
Pragma: no-cache\r\n\
Connection: close\r\n\r\n";
    if stream.write_all(hdr.as_bytes()).is_err() || stream.flush().is_err() {
        return;
    }

    let mut last_ver: Option<u64> = None;
    let interval = state.interval;
    while !state.stop_flag.load(Ordering::Relaxed) {
        if is_client_disconnected(stream) {
            break;
        }
        let t0 = Instant::now();
        let res = match last_ver {
            None => state.get_latest_png(Duration::from_millis(100)),
            Some(prev) => state.wait_next_png(prev, Duration::from_millis(100)),
        };
        let Some((ver, png)) = res else {
            if is_client_disconnected(stream) {
                break;
            }
            continue;
        };
        last_ver = Some(ver);
        let part_hdr = format!(
            "--frame\r\nContent-Type: image/png\r\nContent-Length: {}\r\n\r\n",
            png.len()
        );
        if stream.write_all(part_hdr.as_bytes()).is_err()
            || stream.write_all(&png).is_err()
            || stream.write_all(b"\r\n").is_err()
            || stream.flush().is_err()
        {
            break;
        }
        let elapsed = t0.elapsed();
        if elapsed < interval {
            let sleep_dur = interval - elapsed;
            let deadline = Instant::now() + sleep_dur;
            while Instant::now() < deadline && !state.stop_flag.load(Ordering::Relaxed) {
                if is_client_disconnected(stream) {
                    return;
                }
                let rem = deadline.saturating_duration_since(Instant::now());
                thread::sleep(rem.min(Duration::from_millis(20)));
            }
        }
    }
}

fn handle_get(
    req: &HttpRequest,
    stream: &mut TcpStream,
    state: &KioskState,
    close_conn: bool,
) -> io::Result<bool> {
    let (path, query) = split_target(&req.target);
    match path {
        "/" | "/index.html" => {
            write_response(
                stream,
                200,
                "text/html; charset=utf-8",
                &state.html_page,
                &[],
                close_conn,
            )?;
            Ok(!close_conn)
        }
        "/health" => {
            write_json(stream, 200, &state.get_health(), close_conn)?;
            Ok(!close_conn)
        }
        "/frame.png" => {
            let Some((_ver, png)) = state.get_latest_png(Duration::from_secs(1)) else {
                write_json(
                    stream,
                    503,
                    &json!({"ok": false, "error": "no frame available yet"}),
                    close_conn,
                )?;
                return Ok(!close_conn);
            };
            let qparams = parse_query(query);
            let mut extra = Vec::new();
            if let Some(vals) = qparams.get("download")
                && let Some(first) = vals.first()
                && matches!(
                    first.trim().to_ascii_lowercase().as_str(),
                    "1" | "true" | "yes"
                )
            {
                let fname = screenshot_download_filename(&state.app_id, &state.title);
                extra.push((
                    "Content-Disposition",
                    format!("attachment; filename=\"{fname}\""),
                ));
            }
            write_response(stream, 200, "image/png", &png, &extra, close_conn)?;
            Ok(!close_conn)
        }
        "/stream" => {
            handle_stream(stream, state);
            Ok(false)
        }
        _ => {
            write_json(
                stream,
                404,
                &json!({"ok": false, "error": format!("not found: {path}")}),
                close_conn,
            )?;
            Ok(!close_conn)
        }
    }
}

fn handle_post(
    req: &HttpRequest,
    stream: &mut TcpStream,
    state: &KioskState,
    close_conn: bool,
) -> io::Result<bool> {
    let (path, query) = split_target(&req.target);
    let body_len = req.body.len();
    match path {
        "/input" => {
            if !(1..=MAX_CONTROL_BODY_BYTES).contains(&body_len) {
                write_json(
                    stream,
                    400,
                    &json!({"ok": false, "error": format!("request body must be between 1 and {MAX_CONTROL_BODY_BYTES} bytes")}),
                    close_conn,
                )?;
                return Ok(!close_conn);
            }
            let payload: Value = match serde_json::from_slice::<Value>(&req.body) {
                Ok(v) => v,
                Err(exc) => {
                    write_json(
                        stream,
                        400,
                        &json!({"ok": false, "error": format!("invalid JSON: {exc}")}),
                        close_conn,
                    )?;
                    return Ok(!close_conn);
                }
            };
            let events: Vec<Value> = if payload.is_object() {
                vec![payload]
            } else if let Some(arr) = payload.as_array() {
                if !arr.iter().all(Value::is_object) {
                    write_json(
                        stream,
                        400,
                        &json!({"ok": false, "error": "JSON array must contain event objects"}),
                        close_conn,
                    )?;
                    return Ok(!close_conn);
                }
                arr.clone()
            } else {
                write_json(
                    stream,
                    400,
                    &json!({"ok": false, "error": "expected JSON object or array of event objects"}),
                    close_conn,
                )?;
                return Ok(!close_conn);
            };

            let commands_sent = state.handle_input_events(&events);
            write_json(
                stream,
                200,
                &json!({"ok": true, "commands_sent": commands_sent}),
                close_conn,
            )?;
            Ok(!close_conn)
        }
        "/action" => {
            if !(1..=MAX_CONTROL_BODY_BYTES).contains(&body_len) {
                write_json(
                    stream,
                    400,
                    &json!({"ok": false, "error": format!("request body must be between 1 and {MAX_CONTROL_BODY_BYTES} bytes")}),
                    close_conn,
                )?;
                return Ok(!close_conn);
            }
            let payload: Value = match serde_json::from_slice::<Value>(&req.body) {
                Ok(v) => v,
                Err(exc) => {
                    write_json(
                        stream,
                        400,
                        &json!({"ok": false, "error": format!("invalid JSON: {exc}")}),
                        close_conn,
                    )?;
                    return Ok(!close_conn);
                }
            };
            let Some(action) = payload.as_object().and_then(|o| o.get("action")).and_then(Value::as_str) else {
                write_json(
                    stream,
                    400,
                    &json!({"ok": false, "error": r#"expected JSON object with string "action""#}),
                    close_conn,
                )?;
                return Ok(!close_conn);
            };
            match state.handle_action(action) {
                Ok(res) => write_json(stream, 200, &res, close_conn)?,
                Err(exc) => write_json(stream, 400, &json!({"ok": false, "error": exc}), close_conn)?,
            }
            Ok(!close_conn)
        }
        "/rotate" => {
            if body_len > MAX_CONTROL_BODY_BYTES {
                write_json(
                    stream,
                    413,
                    &json!({"ok": false, "error": "invalid Content-Length for /rotate"}),
                    true,
                )?;
                return Ok(false);
            }
            let payload: Value = if body_len > 0 {
                match serde_json::from_slice::<Value>(&req.body) {
                    Ok(v) if v.is_object() => v,
                    Ok(_) => {
                        write_json(
                            stream,
                            400,
                            &json!({"ok": false, "error": "expected JSON object"}),
                            close_conn,
                        )?;
                        return Ok(!close_conn);
                    }
                    Err(exc) => {
                        write_json(
                            stream,
                            400,
                            &json!({"ok": false, "error": format!("invalid JSON: {exc}")}),
                            close_conn,
                        )?;
                        return Ok(!close_conn);
                    }
                }
            } else {
                json!({})
            };
            match state.set_live_rotation(payload.get("rotate"), payload.get("step")) {
                Ok(res) => write_json(stream, 200, &res, close_conn)?,
                Err(exc) => write_json(stream, 400, &json!({"ok": false, "error": exc}), close_conn)?,
            }
            Ok(!close_conn)
        }
        "/resize" => {
            if !(1..=MAX_CONTROL_BODY_BYTES).contains(&body_len) {
                write_json(
                    stream,
                    400,
                    &json!({"ok": false, "error": format!("request body must be between 1 and {MAX_CONTROL_BODY_BYTES} bytes")}),
                    close_conn,
                )?;
                return Ok(!close_conn);
            }
            let payload: Value = match serde_json::from_slice::<Value>(&req.body) {
                Ok(v) if v.is_object() => v,
                Ok(_) => {
                    write_json(
                        stream,
                        400,
                        &json!({"ok": false, "error": "expected JSON object"}),
                        close_conn,
                    )?;
                    return Ok(!close_conn);
                }
                Err(exc) => {
                    write_json(
                        stream,
                        400,
                        &json!({"ok": false, "error": format!("invalid JSON: {exc}")}),
                        close_conn,
                    )?;
                    return Ok(!close_conn);
                }
            };
            match state.handle_resize(&payload) {
                Ok(res) => write_json(stream, 200, &res, close_conn)?,
                Err(exc) => write_json(stream, 400, &json!({"ok": false, "error": exc}), close_conn)?,
            }
            Ok(!close_conn)
        }
        "/upload" => {
            if body_len > MAX_UPLOAD_BYTES {
                write_json(
                    stream,
                    413,
                    &json!({"ok": false, "error": format!("upload must be <= {MAX_UPLOAD_BYTES} bytes")}),
                    true,
                )?;
                return Ok(false);
            }
            let qparams = parse_query(query);
            let raw_name = req.headers.get("x-filename").cloned().or_else(|| {
                qparams
                    .get("filename")
                    .and_then(|v| v.first())
                    .cloned()
            });
            match state.save_uploaded_file(raw_name.as_deref(), &req.body) {
                Ok(res) => write_json(stream, 200, &res, close_conn)?,
                Err(exc) => write_json(stream, 400, &json!({"ok": false, "error": exc}), close_conn)?,
            }
            Ok(!close_conn)
        }
        _ => {
            write_json(
                stream,
                404,
                &json!({"ok": false, "error": format!("not found: {path}")}),
                true,
            )?;
            Ok(false)
        }
    }
}

pub fn handle_connection(stream: TcpStream, state: Arc<KioskState>) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
    let Ok(write_stream) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(stream);
    let mut writer = write_stream;
    let verbose = std::env::var("ONIX_KIOSK_VERBOSE").ok().as_deref() == Some("1");

    loop {
        if state.stop_flag.load(Ordering::Relaxed) {
            break;
        }
        let req = match read_request(&mut reader) {
            Ok(ReadRequestOutcome::Request(r)) => r,
            Ok(ReadRequestOutcome::HttpError { status, message }) => {
                let _ = write_json(
                    &mut writer,
                    status,
                    &json!({"ok": false, "error": message}),
                    true,
                );
                break;
            }
            Ok(ReadRequestOutcome::Eof) | Err(_) => break,
        };
        if verbose {
            eprintln!("[x86sim-web-kiosk] {} {}", req.method, req.target);
        }
        let conn_hdr = req
            .headers
            .get("connection")
            .map(|v| v.to_ascii_lowercase())
            .unwrap_or_default();
        let close_conn = if req.version.eq_ignore_ascii_case("HTTP/1.0") {
            conn_hdr != "keep-alive"
        } else {
            conn_hdr.contains("close")
        };

        let keep_alive = match req.method.as_str() {
            "GET" => handle_get(&req, &mut writer, &state, close_conn),
            "POST" => handle_post(&req, &mut writer, &state, close_conn),
            _ => {
                let _ = write_json(
                    &mut writer,
                    405,
                    &json!({"ok": false, "error": format!("method not allowed: {}", req.method)}),
                    true,
                );
                Ok(false)
            }
        };

        match keep_alive {
            Ok(true) => continue,
            Ok(false) | Err(_) => break,
        }
    }
}

pub fn run_kiosk_server(args: &KioskArgs) -> i32 {
    let state = match KioskState::new(args) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("[x86sim-web-kiosk] initialization failed: {e}");
            return 1;
        }
    };
    state.start();

    let bind_addr = format!("{}:{}", args.host, args.port);
    let listener = match TcpListener::bind(&bind_addr) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("[x86sim-web-kiosk] bind({bind_addr}) failed: {e}");
            state.close();
            return 1;
        }
    };
    if let Err(e) = listener.set_nonblocking(true) {
        eprintln!("[x86sim-web-kiosk] set_nonblocking failed: {e}");
        state.close();
        return 1;
    }

    install_signal_handlers();
    let local = listener.local_addr().ok();
    let bound_host = local
        .map(|a| a.ip().to_string())
        .unwrap_or_else(|| args.host.clone());
    let bound_port = local.map(|a| a.port()).unwrap_or(args.port);
    eprintln!(
        "[x86sim-web-kiosk] listening on http://{bound_host}:{bound_port} (ring={}, title={:?}, app_id={:?})",
        state.ring_path, state.title, state.app_id
    );

    let listen_fd = listener.as_raw_fd();
    while !KIOSK_STOP.load(Ordering::Relaxed) && !state.stop_flag.load(Ordering::Relaxed) {
        let mut pfd = libc::pollfd {
            fd: listen_fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let rc = unsafe { libc::poll(&mut pfd, 1, 100) };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            break;
        }
        if rc == 0 {
            continue;
        }
        match listener.accept() {
            Ok((stream, _)) => {
                let _ = stream.set_nonblocking(false);
                let st = Arc::clone(&state);
                thread::spawn(move || handle_connection(stream, st));
            }
            Err(e)
                if e.kind() == io::ErrorKind::WouldBlock
                    || e.kind() == io::ErrorKind::Interrupted =>
            {
                continue;
            }
            Err(_) => break,
        }
    }

    drop(listener);
    state.close();
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{ParseOutcome, parse_kiosk_args};
    use std::time::{SystemTime, UNIX_EPOCH};

    fn http_exchange(port: u16, raw_req: &[u8]) -> String {
        let mut s = TcpStream::connect(("127.0.0.1", port)).expect("connect");
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        s.write_all(raw_req).unwrap();
        s.flush().unwrap();
        let mut resp = Vec::new();
        let _ = s.read_to_end(&mut resp);
        String::from_utf8_lossy(&resp).into_owned()
    }

    fn http_exchange_bytes(port: u16, raw_req: &[u8]) -> Vec<u8> {
        let mut s = TcpStream::connect(("127.0.0.1", port)).expect("connect");
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        s.write_all(raw_req).unwrap();
        s.flush().unwrap();
        let mut resp = Vec::new();
        let _ = s.read_to_end(&mut resp);
        resp
    }

    #[test]
    fn kiosk_http_endpoints_and_png_cache() {
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("onix-kiosk-http-{}-{ts}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let ring = dir.join("simfb.ring");
        let upload_dir = dir.join("uploads");

        let argv: Vec<String> = [
            "--host",
            "127.0.0.1",
            "--port",
            "0",
            "--synthetic-sfbr",
            ring.to_str().unwrap(),
            "--width",
            "120",
            "--height",
            "100",
            "--crop",
            "10,10,80,60",
            "--upload-dir",
            upload_dir.to_str().unwrap(),
            "--title",
            "Test Kiosk",
            "--app-id",
            "com.example.Test",
        ]
        .iter()
        .map(|v| (*v).to_string())
        .collect();

        let ParseOutcome::Parsed(kargs) = parse_kiosk_args(&argv).expect("args") else {
            panic!("expected parsed");
        };
        let state = KioskState::new(&kargs).expect("state");
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().unwrap().port();
        let stop = Arc::clone(&state.stop_flag);
        let state_srv = Arc::clone(&state);

        let srv = thread::spawn(move || {
            listener.set_nonblocking(true).unwrap();
            while !stop.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let st = Arc::clone(&state_srv);
                        thread::spawn(move || handle_connection(stream, st));
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        // 1. GET /health
        let h_resp = http_exchange(
            port,
            b"GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
        );
        assert!(h_resp.starts_with("HTTP/1.1 200 OK"));
        let h_body = h_resp.split_once("\r\n\r\n").unwrap().1;
        let h: Value = serde_json::from_str(h_body).unwrap();
        assert_eq!(h["ok"], json!(true));
        assert_eq!(h["output_width"], json!(80));
        assert_eq!(h["output_height"], json!(60));
        assert_eq!(h["png_encodes"], json!(0));
        assert_eq!(h["png_cache_hits"], json!(0));

        // 2. GET /frame.png?download=1 twice -> 1 encode, 1 cache hit
        let f1 = http_exchange_bytes(
            port,
            b"GET /frame.png?download=1 HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
        );
        let sep = f1.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        let hdr1 = String::from_utf8_lossy(&f1[..sep]);
        assert!(hdr1.contains("Content-Disposition: attachment; filename=\"com.example.Test-screenshot.png\""));
        assert_eq!(&f1[sep + 4..sep + 12], b"\x89PNG\r\n\x1a\n");

        let f2 = http_exchange_bytes(
            port,
            b"GET /frame.png HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
        );
        let sep2 = f2.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        assert_eq!(&f1[sep + 4..], &f2[sep2 + 4..]);

        // 3. POST /rotate {"rotate": 90} & invalid {"rotate": 45}
        let r90 = http_exchange(
            port,
            b"POST /rotate HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 13\r\nConnection: close\r\n\r\n{\"rotate\":90}",
        );
        assert!(r90.starts_with("HTTP/1.1 200 OK"));
        let r90_j: Value = serde_json::from_str(r90.split_once("\r\n\r\n").unwrap().1).unwrap();
        assert_eq!(r90_j, json!({"ok": true, "rotate": 90, "output_width": 60, "output_height": 80}));

        let r45 = http_exchange(
            port,
            b"POST /rotate HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 13\r\nConnection: close\r\n\r\n{\"rotate\":45}",
        );
        assert!(r45.starts_with("HTTP/1.1 400 Bad Request"));

        // 4. POST /upload with path traversal sanitization
        let up = http_exchange(
            port,
            b"POST /upload HTTP/1.1\r\nHost: 127.0.0.1\r\nX-Filename: ../../hello%20world.txt\r\nContent-Length: 5\r\nConnection: close\r\n\r\n12345",
        );
        assert!(up.starts_with("HTTP/1.1 200 OK"));
        let up_j: Value = serde_json::from_str(up.split_once("\r\n\r\n").unwrap().1).unwrap();
        assert_eq!(up_j["filename"], json!("hello world.txt"));
        assert_eq!(up_j["bytes"], json!(5));

        // 5. Verify cache counts
        let h2_resp = http_exchange(
            port,
            b"GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
        );
        let h2: Value = serde_json::from_str(h2_resp.split_once("\r\n\r\n").unwrap().1).unwrap();
        assert_eq!(h2["png_encodes"], json!(1));
        assert_eq!(h2["png_cache_hits"], json!(1));

        state.close();
        let _ = srv.join();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn http_framing_bounds_chunked_and_keepalive_close() {
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "onix-kiosk-http-bounds-{}-{ts}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let ring = dir.join("simfb.ring");
        let argv: Vec<String> = [
            "--synthetic-sfbr",
            ring.to_str().unwrap(),
            "--width",
            "64",
            "--height",
            "48",
        ]
        .iter()
        .map(|v| (*v).to_string())
        .collect();
        let ParseOutcome::Parsed(kargs) = parse_kiosk_args(&argv).expect("args") else {
            panic!("expected parsed");
        };
        let state = KioskState::new(&kargs).expect("state");
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().unwrap().port();
        let stop = Arc::clone(&state.stop_flag);
        let state_srv = Arc::clone(&state);

        let srv = thread::spawn(move || {
            listener.set_nonblocking(true).unwrap();
            while !stop.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let st = Arc::clone(&state_srv);
                        thread::spawn(move || handle_connection(stream, st));
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        // 1. Oversized header line (> 8 KiB without newline) -> 400 + Connection: close
        let mut long_req = b"GET /health HTTP/1.1\r\nX-Big: ".to_vec();
        long_req.extend(std::iter::repeat_n(b'A', MAX_HEADER_LINE_BYTES + 64));
        let r_long = http_exchange(port, &long_req);
        assert!(r_long.starts_with("HTTP/1.1 400 Bad Request"), "{r_long}");
        assert!(r_long.contains("Connection: close"), "{r_long}");

        // 2. Pre-routing 64 KiB cap on /input: Content-Length > 64 KiB -> 413 + Connection: close
        //    even without sending the body and with keep-alive default (no desync).
        let r_big_input = http_exchange(
            port,
            b"POST /input HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 100000\r\n\r\nGET /health HTTP/1.1\r\n\r\n",
        );
        assert!(
            r_big_input.starts_with("HTTP/1.1 413 Payload Too Large"),
            "{r_big_input}"
        );
        assert!(r_big_input.contains("Connection: close"), "{r_big_input}");
        assert_eq!(
            r_big_input.matches("HTTP/1.1 ").count(),
            1,
            "connection must close after 413 without parsing pipelined bytes"
        );

        // 3. GET with non-zero Content-Length -> 413 + Connection: close
        let r_get_body = http_exchange(
            port,
            b"GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 5\r\n\r\nhello",
        );
        assert!(
            r_get_body.starts_with("HTTP/1.1 413 Payload Too Large"),
            "{r_get_body}"
        );
        assert!(r_get_body.contains("Connection: close"), "{r_get_body}");

        // 4. Chunked POST /rotate works cleanly
        let r_chunked = http_exchange(
            port,
            b"POST /rotate HTTP/1.1\r\nHost: 127.0.0.1\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\nd\r\n{\"rotate\":90}\r\n0\r\n\r\n",
        );
        assert!(r_chunked.starts_with("HTTP/1.1 200 OK"), "{r_chunked}");

        // 5. Unsupported Transfer-Encoding -> 400 + Connection: close
        let r_te = http_exchange(
            port,
            b"POST /rotate HTTP/1.1\r\nHost: 127.0.0.1\r\nTransfer-Encoding: gzip\r\n\r\n",
        );
        assert!(r_te.starts_with("HTTP/1.1 400 Bad Request"), "{r_te}");
        assert!(r_te.contains("Connection: close"), "{r_te}");

        state.close();
        let _ = srv.join();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stream_handler_exits_promptly_on_idle_client_disconnect() {
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "onix-kiosk-stream-disc-{}-{ts}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let ring = dir.join("simfb.ring");
        let argv: Vec<String> = [
            "--synthetic-sfbr",
            ring.to_str().unwrap(),
            "--width",
            "32",
            "--height",
            "32",
        ]
        .iter()
        .map(|v| (*v).to_string())
        .collect();
        let ParseOutcome::Parsed(kargs) = parse_kiosk_args(&argv).expect("args") else {
            panic!("expected parsed");
        };
        // Note: do NOT call state.start() so the ring stays completely static/idle after frame 1.
        let state = KioskState::new(&kargs).expect("state");
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().unwrap().port();

        let state_conn = Arc::clone(&state);
        let conn_thread = thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept");
            handle_connection(stream, state_conn);
        });

        let mut client = TcpStream::connect(("127.0.0.1", port)).expect("connect");
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        client
            .write_all(b"GET /stream HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
            .unwrap();
        // Read initial headers + first PNG chunk so the server enters the idle wait loop.
        let mut buf = [0u8; 4096];
        let n = client.read(&mut buf).expect("read stream");
        assert!(n > 0);
        // Disconnect while no new frames are being produced.
        drop(client);

        let t0 = Instant::now();
        conn_thread.join().expect("stream handler thread must exit");
        assert!(
            t0.elapsed() < Duration::from_secs(2),
            "idle /stream handler took too long to exit: {:?}",
            t0.elapsed()
        );

        state.close();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
