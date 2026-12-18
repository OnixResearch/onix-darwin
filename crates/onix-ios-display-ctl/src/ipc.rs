// SPDX-License-Identifier: Apache-2.0

//! AF_UNIX NDJSON and `simhid.sock` line-protocol client helpers.

use std::fs;
use std::io::{Read, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

use serde_json::Value;

const MAX_REPLY_BYTES: usize = 262_144;

fn resolve_socket_path(sock_path: &str) -> PathBuf {
    fs::canonicalize(sock_path).unwrap_or_else(|_| PathBuf::from(sock_path))
}

fn timeout_duration(timeout_secs: f64) -> Duration {
    let secs = if timeout_secs.is_finite() && timeout_secs > 0.0 {
        timeout_secs
    } else {
        2.0
    };
    Duration::from_secs_f64(secs)
}

pub fn send_unix_ndjson(
    sock_path: &str,
    payload: &Value,
    timeout_secs: f64,
    expect_reply: bool,
) -> Result<Option<Value>, String> {
    if sock_path.is_empty() {
        return Err("no socket path configured".to_string());
    }
    let mut raw = serde_json::to_string(payload).map_err(|e| e.to_string())?;
    raw.push('\n');

    let target = resolve_socket_path(sock_path);
    let mut stream = UnixStream::connect(&target).map_err(|e| e.to_string())?;
    let dur = timeout_duration(timeout_secs);
    let _ = stream.set_read_timeout(Some(dur));
    let _ = stream.set_write_timeout(Some(dur));

    stream
        .write_all(raw.as_bytes())
        .map_err(|e| e.to_string())?;
    let _ = stream.shutdown(Shutdown::Write);

    if !expect_reply {
        return Ok(None);
    }

    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    while !buf.contains(&b'\n') && buf.len() < MAX_REPLY_BYTES {
        let n = stream.read(&mut chunk).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        let take = n.min(MAX_REPLY_BYTES - buf.len());
        buf.extend_from_slice(&chunk[..take]);
    }

    if buf.is_empty() {
        return Err("empty reply from socket".to_string());
    }

    let first_line = match buf.iter().position(|&b| b == b'\n') {
        Some(idx) => &buf[..idx],
        None => &buf[..],
    };
    let text = String::from_utf8_lossy(first_line);
    let parsed: Value = serde_json::from_str(text.trim()).map_err(|e| e.to_string())?;
    if !parsed.is_object() {
        return Err("reply is not a JSON object".to_string());
    }
    Ok(Some(parsed))
}

pub fn send_hid_line(hid_sock: &str, line: &str, timeout_secs: f64) -> bool {
    if hid_sock.is_empty() || line.is_empty() {
        return false;
    }
    let mut raw = line.trim_end_matches(['\r', '\n']).to_string();
    raw.push('\n');

    let target = resolve_socket_path(hid_sock);
    let res = (|| -> std::io::Result<()> {
        let mut stream = UnixStream::connect(&target)?;
        let dur = timeout_duration(timeout_secs);
        let _ = stream.set_read_timeout(Some(dur));
        let _ = stream.set_write_timeout(Some(dur));
        stream.write_all(raw.as_bytes())?;
        let _ = stream.shutdown(Shutdown::Write);
        Ok(())
    })();

    match res {
        Ok(()) => true,
        Err(err) => {
            eprintln!("onix-ios-display-ctl: simhid.sock send failed: {err}");
            false
        }
    }
}
