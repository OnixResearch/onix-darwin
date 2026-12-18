// SPDX-License-Identifier: Apache-2.0

//! Shared wire framing, signal handling, Unix-socket server loop, and helper
//! utilities for `onix-xnulinux-surface-bridge` and `onix-vphone-surface-bridge`.

pub mod keymaps;
pub mod qmp;
pub mod vphone;
pub mod xnulinux;

/// Result of CLI argument parsing (either parsed args or `--help` text).
#[derive(Debug, Clone, PartialEq)]
pub enum ParseOutcome<T> {
    Args(T),
    Help(String),
}

use std::fs;
use std::io::{self, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use onix_darwin_core::proto::{MsgType, OnixHeader};
use onix_darwin_core::{ONIX_HEADER_SIZE, ONIX_PROTO_VERSION};
use serde_json::Value;

/// Global process termination flag set by `SIGTERM`/`SIGINT` handlers.
static SIGNAL_STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn handle_termination_signal(_sig: libc::c_int) {
    SIGNAL_STOP.store(true, Ordering::SeqCst);
}

/// Install `SIGTERM` and `SIGINT` handlers without `SA_RESTART` so blocking
/// syscalls (`poll`/`accept`) wake up immediately on termination signals.
pub fn install_signal_handlers() {
    SIGNAL_STOP.store(false, Ordering::SeqCst);
    unsafe {
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = handle_termination_signal as *const () as usize;
        libc::sigemptyset(&mut sa.sa_mask);
        sa.sa_flags = 0;
        libc::sigaction(libc::SIGTERM, &sa, std::ptr::null_mut());
        libc::sigaction(libc::SIGINT, &sa, std::ptr::null_mut());
    }
}

/// Returns `true` if `SIGTERM` or `SIGINT` has been received.
#[must_use]
pub fn signal_stop_requested() -> bool {
    SIGNAL_STOP.load(Ordering::SeqCst)
}

/// Thread-safe one-shot / waitable stop event (mirrors Python `threading.Event`).
#[derive(Debug, Default)]
pub struct StopSignal {
    state: Mutex<bool>,
    cvar: Condvar,
}

impl StopSignal {
    #[must_use]
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(false),
            cvar: Condvar::new(),
        })
    }

    pub fn set(&self) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        *guard = true;
        self.cvar.notify_all();
    }

    #[must_use]
    pub fn is_set(&self) -> bool {
        *self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Wait until signaled or `timeout` elapses. Returns `true` if signaled.
    pub fn wait_timeout(&self, timeout: Duration) -> bool {
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if *guard {
            return true;
        }
        let (guard, _) = self
            .cvar
            .wait_timeout_while(guard, timeout, |set| !*set)
            .unwrap_or_else(|e| e.into_inner());
        *guard
    }
}

/// Pack a `onix-ios-window-v1` 20-byte LE header followed by `payload`.
#[must_use]
pub fn pack_frame(msg_type: MsgType, width: u32, height: u32, payload: &[u8]) -> Vec<u8> {
    let payload_len = u32::try_from(payload.len()).unwrap_or(u32::MAX);
    let hdr = OnixHeader {
        version: ONIX_PROTO_VERSION,
        msg_type,
        width,
        height,
        payload_len,
    };
    let mut out = Vec::with_capacity(ONIX_HEADER_SIZE + payload.len());
    out.extend_from_slice(&hdr.encode());
    out.extend_from_slice(payload);
    out
}

/// Pack a compact UTF-8 JSON metadata frame (`MSG_META_JSON`, width=0, height=0).
#[must_use]
pub fn pack_meta(obj: &Value) -> Vec<u8> {
    let raw = serde_json::to_vec(obj).unwrap_or_else(|_| b"{}".to_vec());
    pack_frame(MsgType::MetaJson, 0, 0, &raw)
}

/// Round a float with half-to-even ties (matching Python 3 `int(round(v))`)
/// and clamp to `[lo, hi]`.
#[must_use]
pub fn clamp_int(v: f64, lo: i32, hi: i32) -> i32 {
    if !v.is_finite() {
        return lo;
    }
    let rounded = v.round_ties_even();
    if rounded <= f64::from(lo) {
        lo
    } else if rounded >= f64::from(hi) {
        hi
    } else {
        rounded as i32
    }
}

/// Convert normalized `[0.0, 1.0]` coordinates into `0..=32767` absolute axes.
#[must_use]
pub fn norm_to_abs(nx: f64, ny: f64) -> (i32, i32) {
    let fx = if nx.is_finite() {
        nx.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let fy = if ny.is_finite() {
        ny.clamp(0.0, 1.0)
    } else {
        0.0
    };
    (
        clamp_int(fx * 32767.0, 0, 32767),
        clamp_int(fy * 32767.0, 0, 32767),
    )
}

/// Extract a finite float from a JSON value (accepting numbers or numeric strings).
#[must_use]
pub fn json_as_f64(val: &Value) -> Option<f64> {
    val.as_f64()
        .or_else(|| val.as_str().and_then(|s| s.parse::<f64>().ok()))
        .filter(|v| v.is_finite())
}

/// Extract an integer from a JSON value (accepting integers, floats, or numeric strings).
#[must_use]
pub fn json_as_i64(val: &Value) -> Option<i64> {
    val.as_i64()
        .or_else(|| val.as_u64().and_then(|u| i64::try_from(u).ok()))
        .or_else(|| val.as_f64().filter(|f| f.is_finite()).map(|f| f as i64))
        .or_else(|| val.as_str().and_then(|s| s.parse::<i64>().ok()))
}

/// Ensure parent directory exists for a file or socket path.
pub fn ensure_parent_dir(path: &Path) -> io::Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    Ok(())
}

/// RAII Unix socket listener wrapper that removes the socket file on drop.
pub struct BoundUnixListener {
    listener: UnixListener,
    path: std::path::PathBuf,
}

impl BoundUnixListener {
    pub fn bind(path: &Path) -> io::Result<Self> {
        if path.exists() {
            let _ = fs::remove_file(path);
        }
        ensure_parent_dir(path)?;
        let listener = UnixListener::bind(path)?;
        listener.set_nonblocking(true)?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        Ok(Self {
            listener,
            path: path.to_path_buf(),
        })
    }

    /// Wait for a client connection, returning `Ok(None)` when `SIGTERM`/`SIGINT`
    /// is received.
    pub fn accept_interruptible(&self) -> io::Result<Option<UnixStream>> {
        let fd = self.listener.as_raw_fd();
        loop {
            if signal_stop_requested() {
                return Ok(None);
            }
            let mut pfd = libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            };
            let rc = unsafe { libc::poll(&mut pfd, 1, 100) };
            if rc < 0 {
                let err = io::Error::last_os_error();
                if err.raw_os_error() == Some(libc::EINTR) {
                    if signal_stop_requested() {
                        return Ok(None);
                    }
                    continue;
                }
                return Err(err);
            }
            if rc == 0 {
                continue;
            }
            if (pfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL)) != 0 {
                return Ok(None);
            }
            match self.listener.accept() {
                Ok((stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    return Ok(Some(stream));
                }
                Err(e)
                    if e.kind() == io::ErrorKind::WouldBlock
                        || e.kind() == io::ErrorKind::Interrupted =>
                {
                    if signal_stop_requested() {
                        return Ok(None);
                    }
                }
                Err(e) => return Err(e),
            }
        }
    }
}

impl Drop for BoundUnixListener {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Write all bytes to a raw stream fd without triggering `SIGPIPE`.
pub fn write_all_fd(fd: RawFd, mut data: &[u8], is_socket: bool) -> io::Result<()> {
    while !data.is_empty() {
        let n = if is_socket {
            #[cfg(target_os = "linux")]
            let flags = libc::MSG_NOSIGNAL;
            #[cfg(not(target_os = "linux"))]
            let flags = 0;
            unsafe { libc::send(fd, data.as_ptr().cast::<libc::c_void>(), data.len(), flags) }
        } else {
            unsafe { libc::write(fd, data.as_ptr().cast::<libc::c_void>(), data.len()) }
        };
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return Err(err);
        }
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "write returned 0 bytes",
            ));
        }
        data = &data[n as usize..];
    }
    Ok(())
}

/// Output writer abstraction for a bridge session (either Unix socket or stdout).
pub enum SessionWriter {
    Socket(UnixStream),
    Stdout(io::Stdout),
}

impl SessionWriter {
    pub fn send_all(&mut self, data: &[u8]) -> io::Result<()> {
        match self {
            Self::Socket(sock) => write_all_fd(sock.as_raw_fd(), data, true),
            Self::Stdout(stdout) => {
                let mut lock = stdout.lock();
                lock.write_all(data)?;
                lock.flush()
            }
        }
    }

    #[must_use]
    pub fn raw_socket_fd(&self) -> Option<RawFd> {
        match self {
            Self::Socket(sock) => Some(sock.as_raw_fd()),
            Self::Stdout(_) => None,
        }
    }

    pub fn shutdown_read_if_socket(&self) {
        if let Self::Socket(sock) = self {
            let _ = sock.shutdown(std::net::Shutdown::Read);
        }
    }
}

/// Returns `true` for expected client-disconnect I/O errors.
#[must_use]
pub fn is_disconnect_err(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::BrokenPipe
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::UnexpectedEof
    ) || matches!(
        err.raw_os_error(),
        Some(libc::EPIPE | libc::ECONNRESET | libc::ESHUTDOWN)
    )
}

/// Split `--flag=value` into `("--flag", Some("value"))` or return `(arg, None)`.
#[must_use]
pub fn split_long_opt(arg: &str) -> (&str, Option<&str>) {
    if arg.starts_with("--")
        && let Some((k, v)) = arg.split_once('=')
    {
        return (k, Some(v));
    }
    (arg, None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use onix_darwin_core::ONIX_MAGIC;
    use serde_json::json;

    #[test]
    fn pack_frame_and_meta_wire_format() {
        let payload = vec![1u8, 2, 3, 4];
        let pkt = pack_frame(MsgType::FrameBgra, 320, 240, &payload);
        assert_eq!(pkt.len(), ONIX_HEADER_SIZE + 4);
        assert_eq!(&pkt[0..4], &ONIX_MAGIC);
        let raw_hdr: [u8; ONIX_HEADER_SIZE] = pkt[..ONIX_HEADER_SIZE].try_into().expect("20 bytes");
        let hdr = OnixHeader::decode(&raw_hdr).expect("valid header");
        assert_eq!(hdr.version, ONIX_PROTO_VERSION);
        assert_eq!(hdr.msg_type, MsgType::FrameBgra);
        assert_eq!(hdr.width, 320);
        assert_eq!(hdr.height, 240);
        assert_eq!(hdr.payload_len, 4);
        assert_eq!(&pkt[ONIX_HEADER_SIZE..], &payload);

        let meta_pkt = pack_meta(&json!({"event": "ready", "backend": "test"}));
        let meta_hdr: [u8; ONIX_HEADER_SIZE] = meta_pkt[..ONIX_HEADER_SIZE]
            .try_into()
            .expect("20 bytes");
        let decoded = OnixHeader::decode(&meta_hdr).expect("valid meta header");
        assert_eq!(decoded.msg_type, MsgType::MetaJson);
        assert_eq!(decoded.width, 0);
        assert_eq!(decoded.height, 0);
        let parsed: Value =
            serde_json::from_slice(&meta_pkt[ONIX_HEADER_SIZE..]).expect("valid json");
        assert_eq!(parsed["event"], "ready");
        assert_eq!(parsed["backend"], "test");
    }

    #[test]
    fn clamp_int_and_norm_to_abs_match_python_rounding() {
        // Python 3 round(16383.5) == 16384 (half to even)
        assert_eq!(norm_to_abs(0.5, 0.5), (16384, 16384));
        assert_eq!(norm_to_abs(0.0, 1.0), (0, 32767));
        assert_eq!(norm_to_abs(-0.5, 2.0), (0, 32767));
        assert_eq!(norm_to_abs(f64::NAN, f64::INFINITY), (0, 0));
        assert_eq!(clamp_int(2.5, 0, 10), 2);
        assert_eq!(clamp_int(3.5, 0, 10), 4);
        assert_eq!(clamp_int(-200.0, -127, 127), -127);
        assert_eq!(clamp_int(200.0, -127, 127), 127);
    }

    #[test]
    fn stop_signal_wakes_waiter() {
        let stop = StopSignal::new();
        assert!(!stop.is_set());
        assert!(!stop.wait_timeout(Duration::from_millis(5)));
        let stop_clone = Arc::clone(&stop);
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(10));
            stop_clone.set();
        });
        assert!(stop.wait_timeout(Duration::from_secs(2)));
        assert!(stop.is_set());
        t.join().expect("thread join");
    }

    #[test]
    fn json_as_f64_rejects_non_finite_strings() {
        assert_eq!(json_as_f64(&json!(1.25)), Some(1.25));
        assert_eq!(json_as_f64(&json!("-3.5")), Some(-3.5));
        assert_eq!(json_as_f64(&json!("NaN")), None);
        assert_eq!(json_as_f64(&json!("nan")), None);
        assert_eq!(json_as_f64(&json!("inf")), None);
        assert_eq!(json_as_f64(&json!("-inf")), None);
        assert_eq!(json_as_f64(&json!("Infinity")), None);
        assert_eq!(json_as_f64(&json!("-Infinity")), None);
    }
}
