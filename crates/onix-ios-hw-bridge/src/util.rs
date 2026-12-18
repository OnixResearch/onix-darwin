// SPDX-License-Identifier: Apache-2.0

//! Common filesystem, AF_UNIX socket, signal, process, and `simhid.sock` helpers.

use std::env;
use std::ffi::CString;
use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use regex::Regex;
use serde_json::{Value, json};

static UNIX_PATH_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
static GLOBAL_STOP: AtomicBool = AtomicBool::new(false);

fn unix_path_lock() -> &'static Mutex<()> {
    UNIX_PATH_LOCK.get_or_init(|| Mutex::new(()))
}

extern "C" fn handle_termination_signal(_sig: libc::c_int) {
    GLOBAL_STOP.store(true, Ordering::SeqCst);
}

/// Reset and install SIGINT/SIGTERM handlers backed by the process-global stop flag.
pub fn install_signal_handlers() {
    GLOBAL_STOP.store(false, Ordering::SeqCst);
    unsafe {
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = handle_termination_signal as *const () as libc::sighandler_t;
        libc::sigemptyset(&mut sa.sa_mask);
        sa.sa_flags = 0;
        libc::sigaction(libc::SIGINT, &sa, std::ptr::null_mut());
        libc::sigaction(libc::SIGTERM, &sa, std::ptr::null_mut());
    }
}

#[must_use]
pub fn signal_stop_requested() -> bool {
    GLOBAL_STOP.load(Ordering::SeqCst)
}

pub fn request_signal_stop() {
    GLOBAL_STOP.store(true, Ordering::SeqCst);
}

#[must_use]
pub fn current_uid() -> u32 {
    unsafe { libc::geteuid() }
}

#[must_use]
pub fn unix_timestamp_f64() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

/// Expand leading `~` and resolve `.`/`..` against the current working directory
/// without requiring the target path to exist on disk (matching Python `os.path.abspath(os.path.expanduser(p))`).
#[must_use]
pub fn expand_and_abs(raw: &str) -> PathBuf {
    let expanded = if let Some(rest) = raw.strip_prefix("~/") {
        if let Ok(home) = env::var("HOME") {
            PathBuf::from(home).join(rest)
        } else {
            PathBuf::from(raw)
        }
    } else if raw == "~" {
        env::var("HOME").map_or_else(|_| PathBuf::from(raw), PathBuf::from)
    } else {
        PathBuf::from(raw)
    };

    let joined = if expanded.is_absolute() {
        expanded
    } else {
        env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("/"))
            .join(expanded)
    };

    normalize_lexical(&joined)
}

#[must_use]
pub fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(seg) => out.push(seg),
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from("/")
    } else {
        out
    }
}

#[must_use]
pub fn default_runtime_dir() -> PathBuf {
    if let Ok(xdg) = env::var("XDG_RUNTIME_DIR") {
        let trimmed = xdg.trim();
        if !trimmed.is_empty() {
            return expand_and_abs(trimmed);
        }
    }
    let uid = unsafe { libc::getuid() };
    let run_user = PathBuf::from(format!("/run/user/{uid}"));
    if run_user.is_dir() {
        return run_user;
    }
    PathBuf::from(format!("/tmp/onix-ios-{uid}"))
}

#[must_use]
pub fn default_mpris_sock() -> PathBuf {
    default_runtime_dir().join("onix-ios-mpris.sock")
}

#[must_use]
pub fn sanitize_id(raw: &str) -> String {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"[^A-Za-z0-9._-]").expect("valid regex"));
    let cleaned = re.replace_all(raw.trim(), "_");
    if cleaned.is_empty() {
        "app".to_string()
    } else {
        cleaned.into_owned()
    }
}

#[must_use]
pub fn sanitize_prop_value(raw: &str) -> String {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"[\r\n\x00-\x1f\x7f]+").expect("valid regex"));
    let cleaned = re.replace_all(raw, " ");
    cleaned
        .trim()
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
}

/// POSIX shell quoting matching Python `shlex.quote`.
#[must_use]
pub fn shell_quote(s: &str) -> String {
    if s.is_empty() {
        return "''".to_string();
    }
    let safe = s.bytes().all(|b| {
        b.is_ascii_alphanumeric()
            || matches!(b, b'_' | b'@' | b'%' | b'+' | b'=' | b':' | b',' | b'.' | b'/' | b'-')
    });
    if safe {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\"'\"'"))
    }
}

#[must_use]
pub fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    (meta.permissions().mode() & 0o111) != 0 && access_mode(path, libc::X_OK)
}

#[must_use]
pub fn access_mode(path: &Path, mode: libc::c_int) -> bool {
    let Ok(cpath) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    unsafe { libc::access(cpath.as_ptr(), mode) == 0 }
}

#[must_use]
pub fn which(name: &str) -> Option<String> {
    if name.contains('/') {
        let p = Path::new(name);
        return is_executable_file(p).then(|| p.to_string_lossy().into_owned());
    }
    let path_var = env::var_os("PATH")?;
    for dir in env::split_paths(&path_var) {
        let cand = dir.join(name);
        if is_executable_file(&cand) {
            return Some(cand.to_string_lossy().into_owned());
        }
    }
    None
}

#[must_use]
pub fn is_unix_socket(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|m| m.file_type().is_socket())
}

pub fn unlink_socket_safe(path: &Path) {
    if let Ok(meta) = fs::symlink_metadata(path)
        && meta.file_type().is_socket()
    {
        let _ = fs::remove_file(path);
    }
}

/// Connect an `AF_UNIX` `SOCK_STREAM` socket, safely handling paths near `UNIX_PATH_MAX`.
pub fn connect_unix_socket(sock_path: &Path, timeout: Option<Duration>) -> io::Result<UnixStream> {
    let abs = expand_and_abs(&sock_path.to_string_lossy());
    let stream = if abs.as_os_str().as_bytes().len() < 100 {
        UnixStream::connect(&abs)?
    } else {
        let parent = abs
            .parent()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "socket has no parent"))?;
        let base = abs
            .file_name()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "socket has no basename"))?;
        let _guard = unix_path_lock().lock().unwrap_or_else(|e| e.into_inner());
        let prev = env::current_dir()?;
        env::set_current_dir(parent)?;
        let res = UnixStream::connect(Path::new(base));
        let _ = env::set_current_dir(prev);
        res?
    };
    if let Some(dur) = timeout {
        stream.set_read_timeout(Some(dur))?;
        stream.set_write_timeout(Some(dur))?;
    }
    Ok(stream)
}

/// Bind an `AF_UNIX` `SOCK_STREAM` listener, removing stale sockets and handling long paths.
pub fn bind_unix_socket(sock_path: &Path) -> io::Result<UnixListener> {
    let abs = expand_and_abs(&sock_path.to_string_lossy());
    if let Some(parent) = abs.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }

    if let Ok(meta) = fs::symlink_metadata(&abs) {
        if meta.file_type().is_socket() {
            let _ = fs::remove_file(&abs);
        } else {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("Refusing to unlink non-socket path: {}", abs.display()),
            ));
        }
    }

    if abs.as_os_str().as_bytes().len() < 100 {
        UnixListener::bind(&abs)
    } else {
        let parent = abs
            .parent()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "socket has no parent"))?;
        let base = abs
            .file_name()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "socket has no basename"))?;
        let _guard = unix_path_lock().lock().unwrap_or_else(|e| e.into_inner());
        let prev = env::current_dir()?;
        env::set_current_dir(parent)?;
        let res = UnixListener::bind(Path::new(base));
        let _ = env::set_current_dir(prev);
        res
    }
}

/// Read exactly `n` bytes from `reader`. Returns `Ok(None)` on clean EOF at byte 0,
/// or `Err(UnexpectedEof)` if EOF arrives mid-frame.
pub fn recv_exact<R: Read>(reader: &mut R, n: usize) -> io::Result<Option<Vec<u8>>> {
    if n == 0 {
        return Ok(Some(Vec::new()));
    }
    let mut buf = vec![0u8; n];
    let mut got = 0usize;
    while got < n {
        match reader.read(&mut buf[got..]) {
            Ok(0) => {
                if got == 0 {
                    return Ok(None);
                }
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    format!("truncated socket read: expected {n} bytes, got {got}"),
                ));
            }
            Ok(k) => got += k,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(Some(buf))
}

/// Read exactly `n` bytes from `reader`, preserving partial reads across
/// `WouldBlock`/`TimedOut` so stream framing never desynchronizes.
///
/// - Returns `Ok(None)` on clean EOF at byte 0.
/// - Returns `Err(TimedOut)` only if `got == 0` when a read timeout/WouldBlock occurs.
/// - Once `got > 0`, retries across `WouldBlock`/`TimedOut` until all `n` bytes arrive,
///   EOF (`UnexpectedEof`), a fatal error, or `stop`/signal termination (`Interrupted`).
pub fn recv_exact_interruptible<R: Read>(
    reader: &mut R,
    n: usize,
    stop: &AtomicBool,
) -> io::Result<Option<Vec<u8>>> {
    if n == 0 {
        return Ok(Some(Vec::new()));
    }
    let mut buf = vec![0u8; n];
    let mut got = 0usize;
    while got < n {
        if stop.load(Ordering::SeqCst) || signal_stop_requested() {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "stop requested during socket read",
            ));
        }
        match reader.read(&mut buf[got..]) {
            Ok(0) => {
                if got == 0 {
                    return Ok(None);
                }
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    format!("truncated socket read: expected {n} bytes, got {got}"),
                ));
            }
            Ok(k) => got += k,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                if got == 0 {
                    return Err(io::Error::new(io::ErrorKind::TimedOut, e));
                }
                continue;
            }
            Err(e) => return Err(e),
        }
    }
    Ok(Some(buf))
}

#[must_use]
pub fn pid_is_alive(pid: i64) -> bool {
    if pid <= 0 || pid > i64::from(libc::pid_t::MAX) {
        return false;
    }
    let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
    if rc == 0 {
        return true;
    }
    io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

pub fn write_state_file(path: Option<&Path>, payload: &Value) {
    let Some(path) = path else {
        return;
    };
    let abs = expand_and_abs(&path.to_string_lossy());
    if let Some(parent) = abs.parent()
        && !parent.as_os_str().is_empty()
    {
        let _ = fs::create_dir_all(parent);
    }
    let tmp = PathBuf::from(format!("{}.tmp.{}", abs.display(), std::process::id()));
    if let Ok(text) = serde_json::to_string_pretty(payload)
        && fs::write(&tmp, text).is_ok()
    {
        let _ = fs::rename(&tmp, &abs);
    }
}

pub fn remove_state_file(path: Option<&Path>) {
    if let Some(path) = path {
        let abs = expand_and_abs(&path.to_string_lossy());
        let _ = fs::remove_file(abs);
    }
}

#[must_use]
pub fn read_bridge_state(path: &Path) -> Value {
    let abs = expand_and_abs(&path.to_string_lossy());
    let abs_str = abs.to_string_lossy().into_owned();
    if !abs.is_file() {
        return json!({
            "active": false,
            "state_file": abs_str,
            "present": false,
        });
    }
    let text = match fs::read_to_string(&abs) {
        Ok(t) => t,
        Err(e) => {
            return json!({
                "active": false,
                "state_file": abs_str,
                "present": true,
                "error": e.to_string(),
            });
        }
    };
    let doc: Value = match serde_json::from_str(&text) {
        Ok(v) => v,
        Err(e) => {
            return json!({
                "active": false,
                "state_file": abs_str,
                "present": true,
                "error": e.to_string(),
            });
        }
    };
    let Some(mut map) = doc.as_object().cloned() else {
        return json!({
            "active": false,
            "state_file": abs_str,
            "present": true,
            "error": "invalid state JSON",
        });
    };
    let alive = map
        .get("pid")
        .and_then(Value::as_i64)
        .is_some_and(pid_is_alive);
    map.insert("state_file".to_string(), Value::String(abs_str));
    map.insert("present".to_string(), Value::Bool(true));
    map.insert("active".to_string(), Value::Bool(alive));
    if !alive {
        map.insert("stale".to_string(), Value::Bool(true));
    }
    Value::Object(map)
}

#[must_use]
pub fn read_text_file(path: &Path) -> Option<String> {
    let bytes = fs::read(path).ok()?;
    Some(String::from_utf8_lossy(&bytes).trim().to_string())
}

/// Thread-safe persistent `AF_UNIX` line client for `simhid.sock`.
pub struct SimHidClient {
    hid_sock_path: PathBuf,
    connect_retries: usize,
    retry_delay: Duration,
    inner: Mutex<SimHidInner>,
}

struct SimHidInner {
    sock: Option<UnixStream>,
    commands_sent: u64,
}

impl SimHidClient {
    #[must_use]
    pub fn new(hid_sock_path: &Path, connect_retries: usize, retry_delay: Duration) -> Self {
        Self {
            hid_sock_path: expand_and_abs(&hid_sock_path.to_string_lossy()),
            connect_retries: connect_retries.max(1),
            retry_delay,
            inner: Mutex::new(SimHidInner {
                sock: None,
                commands_sent: 0,
            }),
        }
    }

    #[must_use]
    pub fn commands_sent(&self) -> u64 {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).commands_sent
    }

    fn connect_with_retries(&self) -> io::Result<UnixStream> {
        let mut last_err = None;
        for attempt in 0..self.connect_retries {
            match connect_unix_socket(&self.hid_sock_path, Some(Duration::from_secs(5))) {
                Ok(s) => return Ok(s),
                Err(e) => {
                    last_err = Some(e);
                    if attempt + 1 < self.connect_retries && !self.retry_delay.is_zero() {
                        thread::sleep(self.retry_delay);
                    }
                }
            }
        }
        Err(last_err.unwrap_or_else(|| io::Error::other("failed to connect to simhid.sock")))
    }

    pub fn send_line(&self, line: &str) -> io::Result<()> {
        let trimmed = line.trim_end_matches(['\r', '\n']);
        let mut payload = Vec::with_capacity(trimmed.len() + 1);
        payload.extend_from_slice(trimmed.as_bytes());
        payload.push(b'\n');

        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        for attempt in 0..2 {
            if guard.sock.is_none() {
                guard.sock = Some(self.connect_with_retries()?);
            }
            if let Some(ref mut sock) = guard.sock {
                match sock.write_all(&payload) {
                    Ok(()) => {
                        guard.commands_sent += 1;
                        return Ok(());
                    }
                    Err(e) => {
                        guard.sock = None;
                        if attempt == 1 {
                            return Err(e);
                        }
                    }
                }
            }
        }
        Ok(())
    }

    pub fn send_lines<S: AsRef<str>>(&self, lines: &[S]) -> io::Result<()> {
        for line in lines {
            self.send_line(line.as_ref())?;
        }
        Ok(())
    }

    pub fn close(&self) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.sock = None;
    }
}

/// Wait on a `UnixListener` with short polling intervals so stop signals are observed promptly.
pub fn accept_with_stop(
    listener: &UnixListener,
    stop: &Arc<AtomicBool>,
    poll_interval: Duration,
) -> io::Result<Option<UnixStream>> {
    listener.set_nonblocking(true)?;
    loop {
        if stop.load(Ordering::SeqCst) || signal_stop_requested() {
            return Ok(None);
        }
        match listener.accept() {
            Ok((stream, _)) => {
                stream.set_nonblocking(false)?;
                return Ok(Some(stream));
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(poll_interval);
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
}

/// Create a unique temporary directory under `std::env::temp_dir()`.
pub fn make_temp_dir(prefix: &str) -> io::Result<PathBuf> {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let base = env::temp_dir();
    let pid = std::process::id();
    for _ in 0..64 {
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let ts = onix_darwin_core::time::now_monotonic_ns();
        let dir = base.join(format!("{prefix}{pid}-{ts}-{seq}"));
        match fs::create_dir(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "failed creating temporary directory",
    ))
}
