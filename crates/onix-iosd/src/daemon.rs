// SPDX-License-Identifier: GPL-3.0-or-later

//! Imperative Shell for `onix-iosd`: daemon state, OS/filesystem/subprocess helpers,
//! AF_UNIX server loop, and RPC client transport.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::core::{
    OUTBOX_URL_TXT_MAX_BYTES, PoolSlot, classify_curtain_state, classify_outbox_entry,
    normalize_dev_slug, parse_proc_stat_is_zombie, parse_ring_idle_ms, preset_features,
    sanitize_icon_id,
};
use crate::watchers;

static SIGNAL_STOP: AtomicBool = AtomicBool::new(false);
static ATOMIC_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

extern "C" fn on_term_signal(_sig: libc::c_int) {
    SIGNAL_STOP.store(true, Ordering::SeqCst);
}

pub fn unix_now_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

pub fn is_pid_alive(pid: i32) -> bool {
    if pid <= 0 {
        return false;
    }
    // SAFETY: `kill(pid, 0)` is a standard POSIX process existence check with no memory safety impact.
    let rc = unsafe { libc::kill(pid, 0) };
    if rc != 0 {
        let err = io::Error::last_os_error();
        return matches!(err.raw_os_error(), Some(libc::EPERM));
    }
    if let Ok(stat_txt) = fs::read_to_string(format!("/proc/{pid}/stat"))
        && parse_proc_stat_is_zombie(&stat_txt)
    {
        return false;
    }
    true
}

pub fn send_sigusr1(pid: i32) -> Result<(), String> {
    if pid <= 0 {
        return Err(format!("invalid pid {pid}"));
    }
    // SAFETY: `kill(pid, SIGUSR1)` sends a standard signal to a validated positive PID.
    let rc = unsafe { libc::kill(pid, libc::SIGUSR1) };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error().to_string())
    }
}

pub fn home_dir() -> String {
    env::var("HOME")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "/".to_string())
}

pub fn expand_tilde(path: &str) -> String {
    if path == "~" {
        return home_dir();
    }
    if let Some(rest) = path.strip_prefix("~/") {
        return PathBuf::from(home_dir())
            .join(rest)
            .to_string_lossy()
            .into_owned();
    }
    path.to_string()
}

pub fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() && !path.is_absolute() {
                    out.push("..");
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}

pub fn realpath_best_effort(path: &Path) -> String {
    if let Ok(canon) = fs::canonicalize(path) {
        return canon.to_string_lossy().into_owned();
    }
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("/"))
            .join(path)
    };
    let mut cur = abs.as_path();
    let mut tail: Vec<&std::ffi::OsStr> = Vec::new();
    while let Some(name) = cur.file_name() {
        let Some(parent) = cur.parent() else {
            break;
        };
        tail.push(name);
        if let Ok(mut resolved) = fs::canonicalize(parent) {
            for comp in tail.into_iter().rev() {
                resolved.push(comp);
            }
            return resolved.to_string_lossy().into_owned();
        }
        cur = parent;
    }
    normalize_lexical(&abs).to_string_lossy().into_owned()
}

pub fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    meta.is_file() && (meta.permissions().mode() & 0o111) != 0
}

pub fn resolve_in_path(bin: &str) -> Option<String> {
    let candidate = bin.trim();
    if candidate.is_empty() {
        return None;
    }
    if candidate.contains('/') {
        let p = Path::new(candidate);
        return if is_executable_file(p) {
            Some(candidate.to_string())
        } else {
            None
        };
    }
    let path_var = env::var_os("PATH")?;
    for dir in env::split_paths(&path_var) {
        let full = dir.join(candidate);
        if is_executable_file(&full) {
            return Some(full.to_string_lossy().into_owned());
        }
    }
    None
}

pub fn default_runtime_dir() -> String {
    if let Ok(rt) = env::var("XDG_RUNTIME_DIR")
        && !rt.is_empty()
    {
        return rt;
    }
    // SAFETY: `getuid()` is a standard POSIX call with no invariants or side effects.
    let uid = unsafe { libc::getuid() };
    format!("/tmp/onix-iosd-{uid}")
}

pub fn default_socket_path() -> String {
    PathBuf::from(default_runtime_dir())
        .join("onix-iosd.sock")
        .to_string_lossy()
        .into_owned()
}

pub fn default_xdg_data_home() -> String {
    if let Ok(d) = env::var("XDG_DATA_HOME")
        && !d.is_empty()
    {
        return d;
    }
    PathBuf::from(home_dir())
        .join(".local")
        .join("share")
        .to_string_lossy()
        .into_owned()
}

pub fn default_x86sim_data() -> String {
    if let Ok(d) = env::var("X86SIM_DATA")
        && !d.is_empty()
    {
        return d;
    }
    PathBuf::from(default_xdg_data_home())
        .join("x86sim")
        .to_string_lossy()
        .into_owned()
}

pub fn default_shared_dir() -> String {
    PathBuf::from(home_dir())
        .join("iPad-Files")
        .to_string_lossy()
        .into_owned()
}

pub fn default_ring_idle_ms() -> u64 {
    let raw = env::var("SIMFB_RING_IDLE_MS").ok();
    parse_ring_idle_ms(raw.as_deref())
}

pub fn device_dir_for(data_root: &str, dev_slug: &str) -> String {
    PathBuf::from(data_root)
        .join("var")
        .join(format!("device-a64-{dev_slug}"))
        .to_string_lossy()
        .into_owned()
}

pub fn frontmost_file_for(dev_slug: &str) -> String {
    let slug = normalize_dev_slug(dev_slug);
    PathBuf::from(default_runtime_dir())
        .join(format!("onix-ios-{slug}.frontmost"))
        .to_string_lossy()
        .into_owned()
}

pub fn activation_token_file_for(app: &str) -> String {
    let safe_raw = sanitize_icon_id(app);
    let safe = if safe_raw.is_empty() {
        "app"
    } else {
        safe_raw.as_str()
    };
    PathBuf::from(default_runtime_dir())
        .join(format!("onix-ios-{safe}.activation-token"))
        .to_string_lossy()
        .into_owned()
}

pub fn ensure_dir_mode(dir: &Path, mode: u32) -> io::Result<()> {
    if !dir.exists() {
        fs::create_dir_all(dir)?;
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(mode));
    }
    Ok(())
}

pub fn write_atomic_text(path: &str, content: &str) -> io::Result<()> {
    let p = Path::new(path);
    if let Some(parent) = p.parent()
        && !parent.as_os_str().is_empty()
    {
        ensure_dir_mode(parent, 0o700)?;
    }
    let seq = ATOMIC_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = format!("{path}.tmp.{}.{seq}", std::process::id());
    {
        let mut fh = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&tmp)?;
        fh.write_all(content.as_bytes())?;
        fh.flush()?;
    }
    fs::rename(&tmp, path)
}

pub fn write_preset_features(dev_dir: &str, preset: &str) -> io::Result<()> {
    let Some(spec) = preset_features(preset) else {
        return Ok(());
    };
    fs::create_dir_all(dev_dir)?;
    let target = PathBuf::from(dev_dir).join("features.json");
    let mut content =
        serde_json::to_string(&spec).map_err(|e| io::Error::other(e.to_string()))?;
    content.push('\n');
    let seq = ATOMIC_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = format!("{}.tmp.{}.{seq}", target.display(), std::process::id());
    {
        let mut fh = File::create(&tmp)?;
        fh.write_all(content.as_bytes())?;
        fh.flush()?;
    }
    fs::rename(&tmp, &target)
}

pub fn extract_outbox_target(file_path: &str) -> (String, String) {
    let low = file_path.to_lowercase();
    let mut preview: Option<Vec<u8>> = None;
    let mut file_size: Option<usize> = None;

    let read_res: io::Result<()> = (|| {
        if low.ends_with(".url") || low.ends_with(".webloc") {
            let mut fh = File::open(file_path)?;
            let mut buf = vec![0u8; 65536];
            let n = fh.read(&mut buf)?;
            buf.truncate(n);
            preview = Some(buf);
        } else if low.ends_with(".txt") {
            let meta = fs::metadata(file_path)?;
            let sz = usize::try_from(meta.len()).unwrap_or(usize::MAX);
            file_size = Some(sz);
            if sz > 0 && sz <= OUTBOX_URL_TXT_MAX_BYTES {
                let mut fh = File::open(file_path)?;
                let mut buf = vec![0u8; OUTBOX_URL_TXT_MAX_BYTES];
                let n = fh.read(&mut buf)?;
                buf.truncate(n);
                preview = Some(buf);
            }
        }
        Ok(())
    })();

    if read_res.is_err() {
        return (file_path.to_string(), "file".to_string());
    }

    let classified = classify_outbox_entry(file_path, preview.as_deref(), file_size);
    if classified.ignored {
        return (file_path.to_string(), "file".to_string());
    }
    match classified.target {
        Some(target) => (target, classified.kind.to_string()),
        None => (file_path.to_string(), "file".to_string()),
    }
}

pub fn ensure_safe_symlink(link_path: &str, source_dir: &str) -> io::Result<Map<String, Value>> {
    let p = Path::new(link_path);
    if let Some(parent) = p.parent() {
        fs::create_dir_all(parent)?;
    }
    let status = match fs::symlink_metadata(p) {
        Ok(meta) => {
            if !meta.file_type().is_symlink() {
                "skipped_existing_non_symlink"
            } else {
                let current = fs::read_link(p)?;
                if current == Path::new(source_dir) {
                    "unchanged"
                } else {
                    fs::remove_file(p)?;
                    symlink(source_dir, p)?;
                    "updated"
                }
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            symlink(source_dir, p)?;
            "created"
        }
        Err(e) => return Err(e),
    };
    let mut entry = Map::new();
    entry.insert("path".to_string(), json!(link_path));
    entry.insert("target".to_string(), json!(source_dir));
    entry.insert("status".to_string(), json!(status));
    Ok(entry)
}

pub fn resolve_app_icon(app: &str) -> Option<String> {
    let xdg_data = PathBuf::from(default_xdg_data_home());
    let sanitized = sanitize_icon_id(app);
    let candidates = [
        xdg_data
            .join("icons/hicolor/256x256/apps")
            .join(format!("onix-ios-{app}.png")),
        xdg_data
            .join("icons/hicolor/256x256/apps")
            .join(format!("onix-ios-{sanitized}.png")),
        xdg_data.join("icons/onix-ios").join(format!("{app}.png")),
        xdg_data
            .join("icons/onix-ios")
            .join(format!("{sanitized}.png")),
    ];
    for path in candidates {
        if path.is_file() {
            return Some(path.to_string_lossy().into_owned());
        }
    }
    None
}

#[derive(Debug, Clone)]
pub struct CmdOutput {
    pub status_code: i32,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

impl CmdOutput {
    pub fn stdout_lossy(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }

    pub fn stderr_lossy(&self) -> String {
        String::from_utf8_lossy(&self.stderr).into_owned()
    }
}

pub struct RunningChild {
    pub child: Child,
    pub stdout_handle: Option<thread::JoinHandle<Vec<u8>>>,
    pub stderr_handle: Option<thread::JoinHandle<Vec<u8>>>,
}

pub enum SpawnWaitResult {
    Exited(CmdOutput),
    Running(RunningChild),
}

fn spawn_pipe_reader<R: Read + Send + 'static>(mut reader: R) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = reader.read_to_end(&mut buf);
        buf
    })
}

fn collect_running(mut running: RunningChild, code: i32) -> CmdOutput {
    let stdout = running
        .stdout_handle
        .take()
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    let stderr = running
        .stderr_handle
        .take()
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    CmdOutput {
        status_code: code,
        stdout,
        stderr,
    }
}

pub fn finish_running_child(
    mut running: RunningChild,
    timeout: Duration,
) -> Result<CmdOutput, String> {
    let deadline = Instant::now() + timeout;
    loop {
        match running.child.try_wait() {
            Ok(Some(status)) => {
                let code = status.code().unwrap_or(-1);
                return Ok(collect_running(running, code));
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = running.child.kill();
                    let _ = running.child.wait();
                    return Err(format!("command timed out after {}s", timeout.as_secs_f64()));
                }
                thread::sleep(Duration::from_millis(10));
            }
            Err(e) => {
                let _ = running.child.kill();
                let _ = running.child.wait();
                return Err(e.to_string());
            }
        }
    }
}

pub fn run_command_with_timeout(
    program: &str,
    args: &[String],
    input: Option<&[u8]>,
    extra_env: Option<&[(&str, String)]>,
    timeout: Duration,
) -> Result<CmdOutput, String> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        });
    if let Some(vars) = extra_env {
        for (k, v) in vars {
            cmd.env(k, v);
        }
    }

    let mut child = cmd.spawn().map_err(|e| format!("{program}: {e}"))?;
    let stdout_handle = child.stdout.take().map(spawn_pipe_reader);
    let stderr_handle = child.stderr.take().map(spawn_pipe_reader);

    if let Some(bytes) = input
        && let Some(mut stdin) = child.stdin.take()
    {
        let data = bytes.to_vec();
        thread::spawn(move || {
            let _ = stdin.write_all(&data);
            let _ = stdin.flush();
        });
    }

    finish_running_child(
        RunningChild {
            child,
            stdout_handle,
            stderr_handle,
        },
        timeout,
    )
}

pub fn spawn_and_wait_brief(
    program: &str,
    args: &[String],
    wait: Duration,
    detached: bool,
    capture_stdout: bool,
) -> Result<SpawnWaitResult, String> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(if capture_stdout {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stderr(Stdio::piped());
    if detached {
        cmd.process_group(0);
    }

    let mut child = cmd.spawn().map_err(|e| format!("{program}: {e}"))?;
    let stdout_handle = child.stdout.take().map(spawn_pipe_reader);
    let stderr_handle = child.stderr.take().map(spawn_pipe_reader);
    let mut running = RunningChild {
        child,
        stdout_handle,
        stderr_handle,
    };

    let deadline = Instant::now() + wait;
    loop {
        match running.child.try_wait() {
            Ok(Some(status)) => {
                let code = status.code().unwrap_or(-1);
                return Ok(SpawnWaitResult::Exited(collect_running(running, code)));
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    return Ok(SpawnWaitResult::Running(running));
                }
                thread::sleep(Duration::from_millis(10));
            }
            Err(e) => return Err(e.to_string()),
        }
    }
}

#[derive(Debug, Clone)]
pub struct DaemonConfig {
    pub socket_path: String,
    pub dev_slug: String,
    pub model: String,
    pub preset: String,
    pub shared_dir: String,
    pub linux_dirs: Vec<String>,
    pub ring_idle_ms: u64,
    pub pool_size: usize,
    pub theme_sync_enabled: bool,
    pub clipboard_sync_enabled: bool,
    pub notifications_enabled: bool,
    pub outbox_watch_enabled: bool,
    pub auto_open_outbox: bool,
    pub frontmost_poll_enabled: bool,
    pub x86sim_bin: String,
    pub notify_bin: String,
    pub gdbus_bin: String,
    pub portal_cmd: Option<String>,
    pub xdg_open_bin: String,
    pub wl_paste_bin: String,
    pub wl_copy_bin: String,
    pub theme_interval: f64,
    pub clipboard_interval: f64,
    pub notify_interval: f64,
    pub outbox_interval: f64,
    pub frontmost_interval: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FrontmostEntry {
    pub device: String,
    pub bundle_id: String,
    pub frontmost_file: String,
    pub updated_at: f64,
    pub source: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WindowEntry {
    pub app: String,
    pub app_id: String,
    pub pid: i32,
    pub device: String,
    pub title: String,
    pub activation_token: Option<String>,
    pub activation_token_file: String,
    pub frontmost_file: String,
    pub registered_at: f64,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct DaemonStats {
    pub requests: u64,
    pub acquires: u64,
    pub releases: u64,
    pub theme_syncs: u64,
    pub theme_changes: u64,
    pub shared_dir_syncs: u64,
    pub notifications_sent: u64,
    pub outbox_scans: u64,
    pub outbox_events: u64,
    pub outbox_routed: u64,
    pub window_focuses: u64,
    pub xdg_activations: u64,
    pub frontmost_updates: u64,
    pub media_commands: u64,
    pub clipboard_text_syncs: u64,
    pub clipboard_image_syncs: u64,
    pub biometrics: u64,
    pub locations: u64,
    pub pushes: u64,
    pub started_at: f64,
}

pub struct DaemonState {
    pub warm_ready: bool,
    pub current_theme: Option<String>,
    pub current_contrast: String,
    pub current_accent_rgb: Option<[f64; 3]>,
    pub frontmost_state: HashMap<String, FrontmostEntry>,
    pub pool_slots: BTreeMap<String, PoolSlot>,
    pub windows: BTreeMap<String, WindowEntry>,
    pub outbox_inbound: HashSet<String>,
    pub outbox_events: Vec<Value>,
    pub notify_supports_actions: bool,
    pub stats: DaemonStats,
}

pub struct OnixIosDaemon {
    pub cfg: DaemonConfig,
    pub data_root: String,
    pub dev_dir: String,
    pub started_at: f64,
    pub stop_pair: (Mutex<bool>, Condvar),
    pub state: Mutex<DaemonState>,
    pub theme_lock: Mutex<()>,
    pub outbox_lock: Mutex<()>,
    pub outbox_seen: Mutex<HashMap<String, (u64, u64)>>,
}

impl OnixIosDaemon {
    pub fn new(cfg: DaemonConfig) -> Arc<Self> {
        let data_root = default_x86sim_data();
        let dev_dir = device_dir_for(&data_root, &cfg.dev_slug);
        let started_at = unix_now_secs();
        let stats = DaemonStats {
            started_at,
            ..DaemonStats::default()
        };
        let state = DaemonState {
            warm_ready: false,
            current_theme: None,
            current_contrast: "normal".to_string(),
            current_accent_rgb: None,
            frontmost_state: HashMap::new(),
            pool_slots: BTreeMap::new(),
            windows: BTreeMap::new(),
            outbox_inbound: HashSet::new(),
            outbox_events: Vec::new(),
            notify_supports_actions: true,
            stats,
        };
        Arc::new(Self {
            cfg,
            data_root,
            dev_dir,
            started_at,
            stop_pair: (Mutex::new(false), Condvar::new()),
            state: Mutex::new(state),
            theme_lock: Mutex::new(()),
            outbox_lock: Mutex::new(()),
            outbox_seen: Mutex::new(HashMap::new()),
        })
    }

    pub fn is_stopping(&self) -> bool {
        if SIGNAL_STOP.load(Ordering::SeqCst) {
            return true;
        }
        *self.stop_pair.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn request_stop(&self) {
        let mut guard = self.stop_pair.0.lock().unwrap_or_else(|e| e.into_inner());
        *guard = true;
        self.stop_pair.1.notify_all();
    }

    /// Wait up to `dur` for a stop request. Returns `true` if stopping.
    pub fn wait_stop(&self, dur: Duration) -> bool {
        let deadline = Instant::now() + dur;
        let mut guard = self.stop_pair.0.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if *guard || SIGNAL_STOP.load(Ordering::SeqCst) {
                return true;
            }
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let slice = (deadline - now).min(Duration::from_millis(200));
            let (new_guard, _) = self
                .stop_pair
                .1
                .wait_timeout(guard, slice)
                .unwrap_or_else(|e| e.into_inner());
            guard = new_guard;
        }
    }

    pub fn run_x86sim(
        &self,
        sim_args: &[&str],
        input_bytes: Option<&[u8]>,
        timeout: Duration,
        extra_env: Option<&[(&str, String)]>,
    ) -> Result<CmdOutput, String> {
        let mut args = Vec::with_capacity(sim_args.len() + 1);
        args.push("x86sim".to_string());
        for a in sim_args {
            args.push((*a).to_string());
        }
        let mut env_pairs = vec![("SIMFB_RING_IDLE_MS", self.cfg.ring_idle_ms.to_string())];
        if let Some(extra) = extra_env {
            env_pairs.extend_from_slice(extra);
        }
        run_command_with_timeout(
            &self.cfg.x86sim_bin,
            &args,
            input_bytes,
            Some(&env_pairs),
            timeout,
        )
    }

    pub fn clone_cow_device(&self, slot_device: &str, preset: &str) -> Result<(String, bool), String> {
        let dst = device_dir_for(&self.data_root, slot_device);
        let dst_path = Path::new(&dst);
        if let Some(parent) = dst_path.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let mut reflinked = false;
        if !dst_path.is_dir() {
            if Path::new(&self.dev_dir).is_dir() {
                fs::create_dir_all(dst_path).map_err(|e| e.to_string())?;
                let src_dot = format!("{}/.", self.dev_dir);
                let cp_args = vec![
                    "-a".to_string(),
                    "--reflink=auto".to_string(),
                    src_dot,
                    dst.clone(),
                ];
                let res = run_command_with_timeout("cp", &cp_args, None, None, Duration::from_secs(60));
                match res {
                    Ok(out) if out.status_code == 0 => {
                        reflinked = true;
                    }
                    Ok(out) => {
                        let _ = fs::remove_dir_all(dst_path);
                        let err = out.stderr_lossy().trim().to_string();
                        return Err(format!(
                            "CoW clone failed: {}",
                            if err.is_empty() {
                                out.status_code.to_string()
                            } else {
                                err
                            }
                        ));
                    }
                    Err(e) => {
                        let _ = fs::remove_dir_all(dst_path);
                        return Err(format!("CoW clone failed: {e}"));
                    }
                }
                for rel in ["data/var/log", "data/var/run", "data/tmp"] {
                    let sub = dst_path.join(rel);
                    let _ = fs::remove_dir_all(&sub);
                    let _ = fs::create_dir_all(&sub);
                }
                for rel in [
                    "data/simhid.sock",
                    "data/framebuffer.bgra",
                    "launcher.json.lock",
                    ".lifecycle.lock",
                ] {
                    let p = dst_path.join(rel);
                    if fs::symlink_metadata(&p).is_ok() {
                        let _ = fs::remove_file(&p);
                    }
                }
            } else {
                fs::create_dir_all(dst_path.join("data/var/log")).map_err(|e| e.to_string())?;
                fs::create_dir_all(dst_path.join("data/Media/Downloads"))
                    .map_err(|e| e.to_string())?;
            }
            fs::write(dst_path.join("name"), format!("{slot_device}\n"))
                .map_err(|e| e.to_string())?;
        }
        write_preset_features(&dst, preset).map_err(|e| e.to_string())?;
        Ok((dst, reflinked))
    }

    pub fn init_pool(&self) {
        if self.cfg.pool_size == 0 {
            return;
        }
        for idx in 1..=self.cfg.pool_size {
            let slot_dev = format!("pool-{}-{idx}", self.cfg.dev_slug);
            match self.clone_cow_device(&slot_dev, "minimal") {
                Ok((dst, reflinked)) => {
                    let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    st.pool_slots.insert(
                        slot_dev.clone(),
                        PoolSlot {
                            device: slot_dev,
                            device_dir: dst,
                            state: "idle".to_string(),
                            pooled: true,
                            isolated: true,
                            app: None,
                            preset: "minimal".to_string(),
                            reflinked,
                            acquired_at: None,
                            released_at: None,
                        },
                    );
                }
                Err(exc) => {
                    eprintln!("onix-iosd: warning: failed to pre-warm pool slot {slot_dev}: {exc}");
                }
            }
        }
    }

    pub fn has_installed_runtime(&self) -> bool {
        let runtimes_dir = PathBuf::from(&self.data_root).join("runtimes");
        let Ok(entries) = fs::read_dir(&runtimes_dir) else {
            return false;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            if name.to_string_lossy().starts_with("ios-")
                && entry.path().join("RuntimeRoot").exists()
            {
                return true;
            }
        }
        false
    }

    pub fn maybe_warm_primary_device(&self) {
        if !self.has_installed_runtime() {
            return;
        }
        if !Path::new(&self.dev_dir).is_dir() {
            let _ = self.run_x86sim(
                &[
                    "device",
                    "create",
                    "--model",
                    &self.cfg.model,
                    &self.cfg.dev_slug,
                ],
                None,
                Duration::from_secs(60),
                None,
            );
        }
        if Path::new(&self.dev_dir).is_dir() {
            let _ = write_preset_features(&self.dev_dir, &self.cfg.preset);
        }
        match self.run_x86sim(
            &["--phone", &self.cfg.dev_slug, "ps"],
            None,
            Duration::from_secs(10),
            None,
        ) {
            Ok(ps) if ps.status_code == 0 => {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                st.warm_ready = true;
            }
            _ => {
                if let Ok(started) = self.run_x86sim(
                    &["start", &self.cfg.dev_slug],
                    None,
                    Duration::from_secs(90),
                    None,
                ) && started.status_code == 0
                {
                    let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    st.warm_ready = true;
                }
            }
        }
    }

    pub fn ensure_frontmost_entry(&self, dev_slug: &str) -> FrontmostEntry {
        let dev = normalize_dev_slug(dev_slug);
        let fm_path = frontmost_file_for(&dev);
        {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = st.frontmost_state.get(&dev) {
                return entry.clone();
            }
        }
        let mut bundle_id = "com.apple.springboard".to_string();
        if Path::new(&fm_path).is_file()
            && let Ok(text) = fs::read_to_string(&fm_path)
        {
            bundle_id = text.lines().next().unwrap_or("").trim().to_string();
        }
        let entry = FrontmostEntry {
            device: dev.clone(),
            bundle_id,
            frontmost_file: fm_path,
            updated_at: unix_now_secs(),
            source: "init".to_string(),
        };
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.frontmost_state
            .entry(dev)
            .or_insert(entry)
            .clone()
    }

    pub fn write_frontmost(
        &self,
        dev_slug: &str,
        bundle_id: &str,
        source: &str,
    ) -> io::Result<Value> {
        let dev = normalize_dev_slug(dev_slug);
        let curtain = classify_curtain_state(Some(bundle_id));
        let clean_bid = curtain.bundle_id.clone();
        let fm_path = frontmost_file_for(&dev);
        let now = unix_now_secs();
        let content = if clean_bid.is_empty() {
            String::new()
        } else {
            format!("{clean_bid}\n")
        };
        write_atomic_text(&fm_path, &content)?;
        let prev_bid = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let prev = st.frontmost_state.get(&dev).map(|e| e.bundle_id.clone());
            st.frontmost_state.insert(
                dev.clone(),
                FrontmostEntry {
                    device: dev.clone(),
                    bundle_id: clean_bid.clone(),
                    frontmost_file: fm_path.clone(),
                    updated_at: now,
                    source: source.to_string(),
                },
            );
            st.stats.frontmost_updates += 1;
            prev
        };
        let changed = prev_bid.as_deref() != Some(clean_bid.as_str());
        Ok(json!({
            "ok": true,
            "device": dev,
            "bundle_id": clean_bid,
            "previous_bundle_id": prev_bid,
            "is_springboard": curtain.is_springboard,
            "curtain_active": curtain.curtain_active,
            "frontmost_file": fm_path,
            "updated_at": now,
            "changed": changed,
        }))
    }

    pub fn serve(self: &Arc<Self>) -> i32 {
        SIGNAL_STOP.store(false, Ordering::SeqCst);

        let sock_path = Path::new(&self.cfg.socket_path);
        if let Some(parent) = sock_path.parent()
            && !parent.as_os_str().is_empty()
            && let Err(e) = ensure_dir_mode(parent, 0o700)
        {
            eprintln!("onix-iosd: failed creating socket directory: {e}");
            return 1;
        }
        if fs::symlink_metadata(sock_path).is_ok() {
            let _ = fs::remove_file(sock_path);
        }

        self.init_pool();
        self.seed_outbox_seen();
        let fm_init_path = frontmost_file_for(&self.cfg.dev_slug);
        if !Path::new(&fm_init_path).is_file() {
            let _ = self.write_frontmost(&self.cfg.dev_slug, "com.apple.springboard", "init");
        } else {
            let _ = self.ensure_frontmost_entry(&self.cfg.dev_slug);
        }

        let listener = match UnixListener::bind(sock_path) {
            Ok(l) => l,
            Err(e) => {
                eprintln!("onix-iosd: failed to bind {}: {e}", self.cfg.socket_path);
                return 1;
            }
        };
        let _ = fs::set_permissions(sock_path, fs::Permissions::from_mode(0o600));
        if let Err(e) = listener.set_nonblocking(true) {
            eprintln!("onix-iosd: failed setting socket nonblocking: {e}");
            let _ = fs::remove_file(sock_path);
            return 1;
        }

        // SAFETY: `on_term_signal` only stores to an `AtomicBool`, which is async-signal-safe.
        unsafe {
            libc::signal(
                libc::SIGINT,
                on_term_signal as *const () as libc::sighandler_t,
            );
            libc::signal(
                libc::SIGTERM,
                on_term_signal as *const () as libc::sighandler_t,
            );
        }

        if self.has_installed_runtime() {
            let d = Arc::clone(self);
            let _ = thread::Builder::new()
                .name("warm-device".to_string())
                .spawn(move || d.maybe_warm_primary_device());
        }

        if self.cfg.frontmost_poll_enabled {
            let d = Arc::clone(self);
            let _ = thread::Builder::new()
                .name("frontmost-poll".to_string())
                .spawn(move || watchers::frontmost_loop(d));
        }

        if self.cfg.theme_sync_enabled {
            let d = Arc::clone(self);
            let _ = thread::Builder::new()
                .name("theme-sync".to_string())
                .spawn(move || watchers::theme_loop(d));
        }

        if self.cfg.notifications_enabled {
            let d = Arc::clone(self);
            let _ = thread::Builder::new()
                .name("notify-tail".to_string())
                .spawn(move || watchers::notification_tail_loop(d));
        }

        if self.cfg.clipboard_sync_enabled
            && env::var("WAYLAND_DISPLAY").is_ok_and(|v| !v.is_empty())
        {
            let d = Arc::clone(self);
            let _ = thread::Builder::new()
                .name("clipboard-sync".to_string())
                .spawn(move || watchers::clipboard_loop(d));
        }

        if self.cfg.outbox_watch_enabled {
            let d = Arc::clone(self);
            let _ = thread::Builder::new()
                .name("outbox-watch".to_string())
                .spawn(move || watchers::outbox_loop(d));
        }

        while !self.is_stopping() {
            match listener.accept() {
                Ok((stream, _)) => {
                    let d = Arc::clone(self);
                    let _ = thread::spawn(move || d.handle_client(stream));
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(25));
                }
                Err(_) => {
                    if self.is_stopping() {
                        break;
                    }
                    thread::sleep(Duration::from_millis(25));
                }
            }
        }

        self.request_stop();
        drop(listener);
        if fs::symlink_metadata(sock_path).is_ok() {
            let _ = fs::remove_file(sock_path);
        }
        0
    }
}

pub fn file_ino_and_size(meta: &fs::Metadata) -> (u64, u64) {
    (meta.ino(), meta.len())
}

pub fn send_socket_request(
    socket_path: &str,
    payload: &Value,
    timeout: Duration,
) -> Result<Value, String> {
    let expanded = expand_tilde(socket_path);
    let mut stream = UnixStream::connect(&expanded).map_err(|e| e.to_string())?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    let mut wire = serde_json::to_string(payload).map_err(|e| e.to_string())?;
    wire.push('\n');
    stream
        .write_all(wire.as_bytes())
        .map_err(|e| e.to_string())?;
    let _ = stream.shutdown(std::net::Shutdown::Write);
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).map_err(|e| e.to_string())?;
    let text = String::from_utf8_lossy(&raw);
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(json!({
            "ok": false,
            "error": "empty response from onix-iosd",
        }));
    }
    let first_line = trimmed.lines().next().unwrap_or("");
    serde_json::from_str(first_line).map_err(|e| e.to_string())
}
