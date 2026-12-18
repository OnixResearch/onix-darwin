// SPDX-License-Identifier: Apache-2.0

//! `onix-vphone-surface-bridge` — License-firewalled QEMU QMP + `vphoned` bridge
//! for `onix-ios-window-v1`.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use onix_darwin_core::proto::MsgType;
use serde_json::{Map, Value, json};

use crate::keymaps::{ascii_to_qcode, button_to_qmp, kvk_to_qcode};
use crate::qmp::{QmpClient, QmpTransport, vphoned_rpc};
use crate::{
    BoundUnixListener, ParseOutcome, SessionWriter, StopSignal, clamp_int, ensure_parent_dir,
    install_signal_handlers, is_disconnect_err, json_as_f64, json_as_i64, norm_to_abs, pack_frame,
    pack_meta, signal_stop_requested, split_long_opt,
};

static TMP_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

/// Translates `onix-ios-window-v1` NDJSON events into QEMU QMP input commands.
pub struct VphoneInputSink<Q: QmpTransport> {
    qmp: Arc<Q>,
    inner: Mutex<VphoneInputSinkState>,
}

struct VphoneInputSinkState {
    log_file: Option<File>,
    events_received: u64,
    qmp_commands_sent: u64,
}

impl<Q: QmpTransport> VphoneInputSink<Q> {
    pub fn open(qmp: Arc<Q>, log_path: Option<&Path>) -> io::Result<Self> {
        let log_file = match log_path {
            Some(p) => {
                ensure_parent_dir(p)?;
                Some(OpenOptions::new().create(true).append(true).open(p)?)
            }
            None => None,
        };
        Ok(Self {
            qmp,
            inner: Mutex::new(VphoneInputSinkState {
                log_file,
                events_received: 0,
                qmp_commands_sent: 0,
            }),
        })
    }

    /// Process one NDJSON event. Returns `Ok(false)` when client requests `quit`.
    pub fn handle_event(&self, ev: &Value) -> Result<bool, String> {
        {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.events_received += 1;
            if let Some(ref mut log_fp) = guard.log_file
                && let Ok(line) = serde_json::to_string(ev)
            {
                let _ = writeln!(log_fp, "{line}");
                let _ = log_fp.flush();
            }
        }

        let etype = ev.get("type").and_then(Value::as_str).unwrap_or("");
        if etype == "quit" {
            return Ok(false);
        }

        match etype {
            "mouse_move" => {
                let (ax, ay) = norm_to_abs(
                    ev.get("x").and_then(json_as_f64).unwrap_or(0.0),
                    ev.get("y").and_then(json_as_f64).unwrap_or(0.0),
                );
                self.qmp.input_send_event(vec![
                    json!({"type": "abs", "data": {"axis": "x", "value": ax}}),
                    json!({"type": "abs", "data": {"axis": "y", "value": ay}}),
                ])?;
                self.inc_commands(1);
            }
            "mouse_down" | "mouse_up" => {
                let mut qmp_events = Vec::new();
                if let (Some(xv), Some(yv)) = (ev.get("x"), ev.get("y")) {
                    let (ax, ay) = norm_to_abs(
                        json_as_f64(xv).unwrap_or(0.0),
                        json_as_f64(yv).unwrap_or(0.0),
                    );
                    qmp_events.push(json!({"type": "abs", "data": {"axis": "x", "value": ax}}));
                    qmp_events.push(json!({"type": "abs", "data": {"axis": "y", "value": ay}}));
                }
                let btn_name = button_to_qmp(ev.get("button").and_then(json_as_i64).unwrap_or(1));
                qmp_events.push(json!({
                    "type": "btn",
                    "data": { "down": etype == "mouse_down", "button": btn_name }
                }));
                self.qmp.input_send_event(qmp_events)?;
                self.inc_commands(1);
            }
            "scroll" => {
                let mut qmp_events = Vec::new();
                if let (Some(xv), Some(yv)) = (ev.get("x"), ev.get("y")) {
                    let (ax, ay) = norm_to_abs(
                        json_as_f64(xv).unwrap_or(0.0),
                        json_as_f64(yv).unwrap_or(0.0),
                    );
                    qmp_events.push(json!({"type": "abs", "data": {"axis": "x", "value": ax}}));
                    qmp_events.push(json!({"type": "abs", "data": {"axis": "y", "value": ay}}));
                }
                let dy = ev.get("dy").and_then(json_as_f64).unwrap_or(0.0);
                let mut notches = clamp_int(dy.abs(), 0, 16);
                if notches == 0 && dy != 0.0 {
                    notches = 1;
                }
                let wheel_btn = if dy > 0.0 { "wheel-up" } else { "wheel-down" };
                for _ in 0..notches {
                    qmp_events
                        .push(json!({"type": "btn", "data": {"down": true, "button": wheel_btn}}));
                    qmp_events
                        .push(json!({"type": "btn", "data": {"down": false, "button": wheel_btn}}));
                }
                if !qmp_events.is_empty() {
                    self.qmp.input_send_event(qmp_events)?;
                    self.inc_commands(1);
                }
            }
            "key_down" | "key_up" => {
                let kvk = ev.get("keycode").and_then(json_as_i64).unwrap_or(-1);
                if let Some(qcode) = kvk_to_qcode(kvk) {
                    self.qmp.input_send_event(vec![json!({
                        "type": "key",
                        "data": {
                            "down": etype == "key_down",
                            "key": { "type": "qcode", "data": qcode }
                        }
                    })])?;
                    self.inc_commands(1);
                }
            }
            "text" => {
                let text = match ev.get("text") {
                    Some(Value::String(s)) => s.clone(),
                    Some(Value::Null) | None => String::new(),
                    Some(other) => other.to_string(),
                };
                for ch in text.chars() {
                    if let Some((shifted, qcode)) = ascii_to_qcode(ch) {
                        if shifted {
                            self.qmp.send_key(&["shift", qcode], None)?;
                        } else {
                            self.qmp.send_key(&[qcode], None)?;
                        }
                        self.inc_commands(1);
                    }
                }
            }
            "resize" => {}
            _ => {}
        }

        Ok(true)
    }

    fn inc_commands(&self, n: u64) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.qmp_commands_sent += n;
    }

    #[must_use]
    pub fn counts(&self) -> (u64, u64) {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        (guard.events_received, guard.qmp_commands_sent)
    }

    pub fn close(&self) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.log_file = None;
    }
}

/// Parsed command-line arguments for `onix-vphone-surface-bridge`.
#[derive(Debug, Clone, PartialEq)]
pub struct VphoneArgs {
    pub socket: Option<PathBuf>,
    pub stdio: bool,
    pub qmp: PathBuf,
    pub qmp_timeout: f64,
    pub bundle_id: Option<String>,
    pub title: Option<String>,
    pub vphoned_vsock: Option<String>,
    pub vphoned_unix: Option<PathBuf>,
    pub vphoned_uds_hybrid: bool,
    pub vphoned_timeout: f64,
    pub input_log: Option<PathBuf>,
    pub fps: f64,
    pub max_frames: i64,
    pub once: bool,
}

pub fn vphone_usage(prog: &str) -> String {
    format!(
        "usage: {prog} [-h] (--socket SOCKET | --stdio) --qmp QMP [--qmp-timeout QMP_TIMEOUT] [--bundle-id BUNDLE_ID] [--title TITLE] [--vphoned-vsock VPHONED_VSOCK | --vphoned-unix VPHONED_UNIX] [--vphoned-uds-hybrid] [--vphoned-timeout VPHONED_TIMEOUT] [--input-log INPUT_LOG] [--fps FPS] [--max-frames MAX_FRAMES] [--once]\n\
\n\
QEMU QMP + vphoned <-> onix-ios-window-v1 surface & input bridge (Apache-2.0)\n\
\n\
options:\n\
  -h, --help            show this help message and exit\n\
  --socket SOCKET       Unix domain socket path to listen on\n\
  --stdio               Stream framed video to stdout and read NDJSON input from stdin\n\
  --qmp QMP             Path to QEMU QMP Unix domain socket\n\
  --qmp-timeout QMP_TIMEOUT\n\
                        QMP socket timeout in seconds (default: 10.0)\n\
  --bundle-id BUNDLE_ID Optional iOS app bundle ID to launch via vphoned apps.launch\n\
  --title TITLE         Optional window title metadata\n\
  --vphoned-vsock VPHONED_VSOCK\n\
                        vphoned AF_VSOCK address CID:PORT (e.g. 3:1339)\n\
  --vphoned-unix VPHONED_UNIX\n\
                        vphoned Unix socket path (for testing or virtio-vsock-uds)\n\
  --vphoned-uds-hybrid  Send Firecracker 'CONNECT 1339' handshake before HTTP on --vphoned-unix\n\
  --vphoned-timeout VPHONED_TIMEOUT\n\
                        vphoned RPC timeout in seconds (default: 30.0)\n\
  --input-log INPUT_LOG Optional NDJSON log of received input events\n\
  --fps FPS             Target QMP screendump capture rate (default: 30.0)\n\
  --max-frames MAX_FRAMES\n\
                        Stop after N video frames (0 = unlimited)\n\
  --once                Exit after serving one Unix socket client\n"
    )
}

pub fn parse_vphone_args<I, S>(prog: &str, args: I) -> Result<ParseOutcome<VphoneArgs>, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let items: Vec<String> = args.into_iter().map(|s| s.as_ref().to_string()).collect();
    let mut socket: Option<PathBuf> = None;
    let mut stdio = false;
    let mut qmp: Option<PathBuf> = None;
    let mut qmp_timeout = 10.0f64;
    let mut bundle_id: Option<String> = None;
    let mut title: Option<String> = None;
    let mut vphoned_vsock: Option<String> = None;
    let mut vphoned_unix: Option<PathBuf> = None;
    let mut vphoned_uds_hybrid = false;
    let mut vphoned_timeout = 30.0f64;
    let mut input_log: Option<PathBuf> = None;
    let mut fps = 30.0f64;
    let mut max_frames = 0i64;
    let mut once = false;

    let mut i = 0usize;
    while i < items.len() {
        let raw = &items[i];
        let (flag, inline_val) = split_long_opt(raw);
        let take_val = |idx: &mut usize, name: &str| -> Result<String, String> {
            if let Some(v) = inline_val {
                return Ok(v.to_string());
            }
            *idx += 1;
            items
                .get(*idx)
                .cloned()
                .ok_or_else(|| format!("argument {name}: expected one argument"))
        };

        match flag {
            "-h" | "--help" => return Ok(ParseOutcome::Help(vphone_usage(prog))),
            "--socket" => socket = Some(PathBuf::from(take_val(&mut i, "--socket")?)),
            "--stdio" => {
                if inline_val.is_some() {
                    return Err("argument --stdio: ignored explicit argument".to_string());
                }
                stdio = true;
            }
            "--qmp" => qmp = Some(PathBuf::from(take_val(&mut i, "--qmp")?)),
            "--qmp-timeout" => {
                let s = take_val(&mut i, "--qmp-timeout")?;
                qmp_timeout = s
                    .parse::<f64>()
                    .map_err(|_| format!("argument --qmp-timeout: invalid float value: {s:?}"))?;
            }
            "--bundle-id" => bundle_id = Some(take_val(&mut i, "--bundle-id")?),
            "--title" => title = Some(take_val(&mut i, "--title")?),
            "--vphoned-vsock" => vphoned_vsock = Some(take_val(&mut i, "--vphoned-vsock")?),
            "--vphoned-unix" => {
                vphoned_unix = Some(PathBuf::from(take_val(&mut i, "--vphoned-unix")?));
            }
            "--vphoned-uds-hybrid" => vphoned_uds_hybrid = true,
            "--vphoned-timeout" => {
                let s = take_val(&mut i, "--vphoned-timeout")?;
                vphoned_timeout = s
                    .parse::<f64>()
                    .map_err(|_| format!("argument --vphoned-timeout: invalid float value: {s:?}"))?;
            }
            "--input-log" => input_log = Some(PathBuf::from(take_val(&mut i, "--input-log")?)),
            "--fps" => {
                let s = take_val(&mut i, "--fps")?;
                fps = s
                    .parse::<f64>()
                    .map_err(|_| format!("argument --fps: invalid float value: {s:?}"))?;
            }
            "--max-frames" => {
                let s = take_val(&mut i, "--max-frames")?;
                max_frames = s
                    .parse::<i64>()
                    .map_err(|_| format!("argument --max-frames: invalid int value: {s:?}"))?;
            }
            "--once" => once = true,
            other => return Err(format!("unrecognized arguments: {other}")),
        }
        i += 1;
    }

    if socket.is_some() && stdio {
        return Err("argument --stdio: not allowed with argument --socket".to_string());
    }
    if socket.is_none() && !stdio {
        return Err("one of the arguments --socket --stdio is required".to_string());
    }
    if vphoned_vsock.is_some() && vphoned_unix.is_some() {
        return Err(
            "argument --vphoned-unix: not allowed with argument --vphoned-vsock".to_string(),
        );
    }
    let Some(qmp) = qmp else {
        return Err("the following arguments are required: --qmp".to_string());
    };

    Ok(ParseOutcome::Args(VphoneArgs {
        socket,
        stdio,
        qmp,
        qmp_timeout,
        bundle_id,
        title,
        vphoned_vsock,
        vphoned_unix,
        vphoned_uds_hybrid,
        vphoned_timeout,
        input_log,
        fps,
        max_frames,
        once,
    }))
}

struct TempShotDir {
    dir: PathBuf,
    ppm: PathBuf,
}

impl TempShotDir {
    fn create() -> io::Result<Self> {
        let base = std::env::temp_dir();
        let pid = std::process::id();
        for _ in 0..64 {
            let seq = TMP_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = base.join(format!("onix-vphone-shot-{pid}-{seq}"));
            match fs::create_dir(&dir) {
                Ok(()) => {
                    let ppm = dir.join("frame.ppm");
                    return Ok(Self { dir, ppm });
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "failed to allocate unique temp screendump directory",
        ))
    }
}

impl Drop for TempShotDir {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.ppm);
        let _ = fs::remove_dir(&self.dir);
    }
}

/// Run one connected vphone session over either a Unix socket or stdin/stdout.
pub fn run_session<R>(args: &VphoneArgs, writer: &mut SessionWriter, recv_reader: R) -> i32
where
    R: Read + Send + 'static,
{
    let qmp = match QmpClient::connect(&args.qmp, args.qmp_timeout) {
        Ok(c) => Arc::new(c),
        Err(e) => {
            eprintln!("[vphone-bridge] {e}");
            return 1;
        }
    };
    let sink = match VphoneInputSink::open(Arc::clone(&qmp), args.input_log.as_deref()) {
        Ok(s) => Arc::new(s),
        Err(e) => {
            eprintln!("[vphone-bridge] failed opening input log: {e}");
            return 1;
        }
    };

    let vphoned_result: Option<Value> = if let Some(ref bid) = args.bundle_id
        && (args.vphoned_vsock.is_some() || args.vphoned_unix.is_some())
    {
        match vphoned_rpc(
            "apps.launch",
            &json!({ "bundle_id": bid }),
            args.vphoned_vsock.as_deref(),
            args.vphoned_unix.as_deref(),
            args.vphoned_uds_hybrid,
            args.vphoned_timeout,
        ) {
            Ok(res) => Some(res),
            Err(e) => {
                eprintln!("[vphone-bridge] {e}");
                return 1;
            }
        }
    } else {
        None
    };

    let shot_dir = match TempShotDir::create() {
        Ok(d) => d,
        Err(e) => {
            eprintln!("[vphone-bridge] temp dir creation failed: {e}");
            return 1;
        }
    };

    let stop_event = StopSignal::new();
    let reader_done = StopSignal::new();

    let reader_sink = Arc::clone(&sink);
    let reader_stop = Arc::clone(&stop_event);
    let reader_done_clone = Arc::clone(&reader_done);
    let reader_handle = std::thread::spawn(move || {
        let mut buf_reader = BufReader::new(recv_reader);
        let mut raw_line = Vec::new();
        loop {
            if reader_stop.is_set() {
                break;
            }
            match buf_reader.read_until(b'\n', &mut raw_line) {
                Ok(0) => break,
                Ok(_) => {
                    let line_str = String::from_utf8_lossy(&raw_line);
                    let trimmed = line_str.trim();
                    let should_stop = if trimmed.is_empty() {
                        false
                    } else {
                        match serde_json::from_str::<Value>(trimmed) {
                            Ok(ev) => {
                                if ev.is_object() {
                                    match reader_sink.handle_event(&ev) {
                                        Ok(true) => false,
                                        Ok(false) => true,
                                        Err(exc) => {
                                            eprintln!("[vphone-bridge] input error: {exc}");
                                            false
                                        }
                                    }
                                } else {
                                    false
                                }
                            }
                            Err(exc) => {
                                eprintln!("[vphone-bridge] bad JSON event: {exc}");
                                false
                            }
                        }
                    };
                    raw_line.clear();
                    if should_stop {
                        reader_stop.set();
                        break;
                    }
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock
                            | io::ErrorKind::TimedOut
                            | io::ErrorKind::Interrupted
                    ) =>
                {
                    continue;
                }
                Err(_) => break,
            }
        }
        reader_stop.set();
        reader_done_clone.set();
    });

    let mut frames_sent = 0u64;
    let mut exit_code = 0i32;

    let title = args
        .title
        .as_deref()
        .or(args.bundle_id.as_deref())
        .unwrap_or("vphone");
    let mut meta_map = Map::new();
    meta_map.insert("event".to_string(), json!("ready"));
    meta_map.insert("backend".to_string(), json!("vphone"));
    meta_map.insert("protocol".to_string(), json!("onix-ios-window-v1"));
    meta_map.insert("title".to_string(), json!(title));
    meta_map.insert("qmp".to_string(), json!(args.qmp.to_string_lossy()));
    meta_map.insert("bundle_id".to_string(), json!(args.bundle_id));
    if let Some(ref vr) = vphoned_result {
        meta_map.insert("vphoned_launch".to_string(), vr.clone());
    }

    if let Err(err) = writer.send_all(&pack_meta(&Value::Object(meta_map))) {
        if !is_disconnect_err(&err) {
            eprintln!("[vphone-bridge] ready meta write failed: {err}");
            exit_code = 1;
        }
    } else {
        let fps = if args.fps.is_finite() {
            args.fps.max(1.0)
        } else {
            30.0
        };
        let interval = Duration::from_secs_f64(1.0 / fps);

        while !stop_event.is_set() && !signal_stop_requested() {
            let t0 = Instant::now();
            let (width, height, bgra) = match qmp.screendump_bgra(&shot_dir.ppm) {
                Ok(f) => f,
                Err(e) => {
                    eprintln!("[vphone-bridge] {e}");
                    exit_code = 1;
                    break;
                }
            };
            if let Err(err) = writer.send_all(&pack_frame(MsgType::FrameBgra, width, height, &bgra))
            {
                if !is_disconnect_err(&err) {
                    eprintln!("[vphone-bridge] frame write failed: {err}");
                    exit_code = 1;
                }
                break;
            }
            frames_sent += 1;

            if args.max_frames > 0 && frames_sent >= args.max_frames as u64 {
                break;
            }

            let dt = t0.elapsed();
            if dt < interval {
                stop_event.wait_timeout(interval - dt);
            }
        }
    }

    stop_event.set();
    writer.shutdown_read_if_socket();
    let wait_dur = if writer.raw_socket_fd().is_some() {
        Duration::from_millis(500)
    } else if signal_stop_requested() {
        Duration::from_millis(10)
    } else {
        Duration::from_millis(100)
    };
    let finished = reader_done.wait_timeout(wait_dur);

    let (events_received, qmp_commands_sent) = sink.counts();
    let summary = json!({
        "event": "closed",
        "backend": "vphone",
        "frames_sent": frames_sent,
        "input_events_received": events_received,
        "qmp_commands_sent": qmp_commands_sent,
    });
    let _ = writer.send_all(&pack_meta(&summary));

    if finished || writer.raw_socket_fd().is_some() {
        let _ = reader_handle.join();
    }

    sink.close();
    drop(shot_dir);
    if let Ok(s) = serde_json::to_string(&summary) {
        eprintln!("[vphone-bridge] session summary: {s}");
    }
    exit_code
}

pub fn serve_unix_socket(args: &VphoneArgs) -> i32 {
    let Some(sock_path) = args.socket.as_deref() else {
        eprintln!("[vphone-bridge] --socket path missing");
        return 2;
    };
    let listener = match BoundUnixListener::bind(sock_path) {
        Ok(l) => l,
        Err(e) => {
            eprintln!(
                "[vphone-bridge] failed to bind unix://{}: {e}",
                sock_path.display()
            );
            return 1;
        }
    };
    eprintln!(
        "[vphone-bridge] listening on unix://{}",
        sock_path.display()
    );
    install_signal_handlers();

    let mut last_rc = 0i32;
    while !signal_stop_requested() {
        let conn = match listener.accept_interruptible() {
            Ok(Some(c)) => c,
            Ok(None) => break,
            Err(_) => break,
        };
        let reader_conn = match conn.try_clone() {
            Ok(c) => {
                let _ = c.set_read_timeout(Some(Duration::from_millis(50)));
                c
            }
            Err(e) => {
                eprintln!("[vphone-bridge] failed to clone socket: {e}");
                continue;
            }
        };
        let mut writer = SessionWriter::Socket(conn);
        last_rc = run_session(args, &mut writer, reader_conn);
        if args.once {
            break;
        }
    }
    if args.once { last_rc } else { 0 }
}

pub fn serve_stdio(args: &VphoneArgs) -> i32 {
    install_signal_handlers();
    let mut writer = SessionWriter::Stdout(io::stdout());
    run_session(args, &mut writer, io::stdin())
}

pub fn run_cli<I, S>(prog: &str, args: I) -> i32
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    match parse_vphone_args(prog, args) {
        Ok(ParseOutcome::Help(text)) => {
            print!("{text}");
            0
        }
        Ok(ParseOutcome::Args(parsed)) => {
            if parsed.socket.is_some() {
                serve_unix_socket(&parsed)
            } else {
                serve_stdio(&parsed)
            }
        }
        Err(msg) => {
            eprintln!("usage: {prog} [-h] (--socket SOCKET | --stdio) --qmp QMP ...");
            eprintln!("{prog}: error: {msg}");
            2
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::qmp::find_header_end;
    use onix_darwin_core::ONIX_HEADER_SIZE;
    use onix_darwin_core::proto::OnixHeader;
    use std::os::unix::net::{UnixListener, UnixStream};

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "onix-vphone-test-{}-{}-{id}",
            label,
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[derive(Default)]
    struct MockQmp {
        sent_events: Mutex<Vec<Vec<Value>>>,
        sent_keys: Mutex<Vec<Vec<String>>>,
    }

    impl QmpTransport for MockQmp {
        fn input_send_event(&self, events: Vec<Value>) -> Result<Value, String> {
            self.sent_events
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(events);
            Ok(json!({ "return": {} }))
        }

        fn send_key(&self, qcodes: &[&str], _hold_time_ms: Option<u64>) -> Result<Value, String> {
            self.sent_keys
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(qcodes.iter().map(|s| (*s).to_string()).collect());
            Ok(json!({ "return": {} }))
        }
    }

    #[test]
    fn cli_parsing_valid_and_errors() {
        let help = parse_vphone_args("onix-vphone-surface-bridge", ["-h"]).expect("help");
        match help {
            ParseOutcome::Help(s) => {
                assert!(s.contains("--qmp"));
                assert!(s.contains("--vphoned-vsock"));
                assert!(s.contains("--vphoned-uds-hybrid"));
            }
            ParseOutcome::Args(_) => panic!("expected help"),
        }

        let parsed = parse_vphone_args(
            "onix-vphone-surface-bridge",
            [
                "--socket",
                "/tmp/b.sock",
                "--qmp=/tmp/qmp.sock",
                "--bundle-id",
                "com.example.vphone",
                "--vphoned-unix",
                "/tmp/vphoned.sock",
                "--vphoned-uds-hybrid",
                "--fps=60",
                "--max-frames",
                "10",
                "--once",
            ],
        )
        .expect("valid args");
        match parsed {
            ParseOutcome::Args(a) => {
                assert_eq!(a.socket, Some(PathBuf::from("/tmp/b.sock")));
                assert_eq!(a.qmp, PathBuf::from("/tmp/qmp.sock"));
                assert_eq!(a.bundle_id.as_deref(), Some("com.example.vphone"));
                assert_eq!(a.vphoned_unix, Some(PathBuf::from("/tmp/vphoned.sock")));
                assert!(a.vphoned_uds_hybrid);
                assert_eq!(a.fps, 60.0);
                assert_eq!(a.max_frames, 10);
                assert!(a.once);
            }
            ParseOutcome::Help(_) => panic!("expected args"),
        }

        assert!(parse_vphone_args("prog", ["--stdio"]).is_err());
        assert!(parse_vphone_args("prog", ["--qmp", "/tmp/q"]).is_err());
        assert!(
            parse_vphone_args(
                "prog",
                [
                    "--stdio",
                    "--qmp",
                    "/tmp/q",
                    "--vphoned-vsock",
                    "3:1339",
                    "--vphoned-unix",
                    "/tmp/v",
                ]
            )
            .is_err()
        );
    }

    #[test]
    fn vphone_input_sink_qmp_translation() {
        let mock = Arc::new(MockQmp::default());
        let sink = VphoneInputSink::open(Arc::clone(&mock), None).expect("open");

        assert!(
            sink.handle_event(&json!({"type": "mouse_move", "x": 0.5, "y": 0.5}))
                .expect("ok")
        );
        assert!(
            sink.handle_event(&json!({"type": "mouse_down", "button": 1, "x": 0.25, "y": 0.75}))
                .expect("ok")
        );
        assert!(
            sink.handle_event(&json!({"type": "mouse_up", "button": 2}))
                .expect("ok")
        );
        assert!(
            sink.handle_event(&json!({"type": "scroll", "dy": -2.0, "x": 0.5, "y": 0.5}))
                .expect("ok")
        );
        assert!(
            sink.handle_event(&json!({"type": "key_down", "keycode": 0x24}))
                .expect("ok")
        );
        assert!(
            sink.handle_event(&json!({"type": "key_up", "keycode": 0x24}))
                .expect("ok")
        );
        assert!(
            sink.handle_event(&json!({"type": "text", "text": "Hi!"}))
                .expect("ok")
        );
        assert!(!sink.handle_event(&json!({"type": "quit"})).expect("quit"));

        let events = mock.sent_events.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(
            events[0],
            vec![
                json!({"type": "abs", "data": {"axis": "x", "value": 16384}}),
                json!({"type": "abs", "data": {"axis": "y", "value": 16384}}),
            ]
        );
        assert_eq!(
            events[2],
            vec![json!({"type": "btn", "data": {"down": false, "button": "middle"}})]
        );
        assert_eq!(events[3].len(), 6);
        assert_eq!(
            events[4],
            vec![json!({"type": "key", "data": {"down": true, "key": {"type": "qcode", "data": "ret"}}})]
        );

        let keys = mock.sent_keys.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(
            *keys,
            vec![
                vec!["shift".to_string(), "h".to_string()],
                vec!["i".to_string()],
                vec!["shift".to_string(), "1".to_string()],
            ]
        );
        assert_eq!(sink.counts(), (8, 9));
    }

    #[test]
    fn vphone_input_sink_scroll_edge_cases_and_log() {
        let dir = temp_dir("sink-log");
        let log_path = dir.join("events.ndjson");
        let mock = Arc::new(MockQmp::default());
        let sink = VphoneInputSink::open(Arc::clone(&mock), Some(&log_path)).expect("open");

        assert!(
            sink.handle_event(&json!({"type": "scroll", "dy": 0.0}))
                .expect("ok")
        );
        assert_eq!(sink.counts(), (1, 0));

        assert!(
            sink.handle_event(&json!({"type": "scroll", "dy": 0.1}))
                .expect("ok")
        );
        assert_eq!(sink.counts(), (2, 1));
        {
            let events = mock.sent_events.lock().unwrap_or_else(|e| e.into_inner());
            assert_eq!(
                events[0],
                vec![
                    json!({"type": "btn", "data": {"down": true, "button": "wheel-up"}}),
                    json!({"type": "btn", "data": {"down": false, "button": "wheel-up"}}),
                ]
            );
        }

        sink.close();
        let logged = fs::read_to_string(&log_path).expect("read log");
        assert_eq!(logged.lines().count(), 2);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn live_mock_qmp_and_vphoned_end_to_end() {
        let dir = temp_dir("e2e");
        let qmp_sock = dir.join("qmp.sock");
        let vphoned_sock = dir.join("vphoned.sock");
        let bridge_sock = dir.join("bridge.sock");

        let qmp_listener = UnixListener::bind(&qmp_sock).expect("bind qmp");
        let qmp_cmds: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
        let qmp_cmds_srv = Arc::clone(&qmp_cmds);
        let qmp_thread = std::thread::spawn(move || {
            let (mut conn, _) = qmp_listener.accept().expect("qmp accept");
            conn.write_all(
                b"{\"QMP\":{\"version\":{\"qemu\":{\"major\":10,\"minor\":2,\"micro\":2}},\"capabilities\":[\"oob\"]}}\r\n",
            )
            .expect("greeting");
            let mut reader = BufReader::new(conn.try_clone().expect("clone"));
            let mut line = String::new();
            let mut frame_idx = 0u8;
            loop {
                line.clear();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    break;
                }
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let req: Value = serde_json::from_str(trimmed).expect("qmp req");
                qmp_cmds_srv
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(req.clone());
                match req["execute"].as_str().unwrap_or("") {
                    "qmp_capabilities" => {
                        let _ = conn.write_all(b"{\"event\":\"RESUME\"}\r\n{\"return\":{}}\r\n");
                    }
                    "screendump" => {
                        let filename = req["arguments"]["filename"].as_str().expect("filename");
                        let mut ppm = format!("P6\n# frame {frame_idx}\n8 6\n255\n").into_bytes();
                        ppm.extend(std::iter::repeat_n(frame_idx, 8 * 6 * 3));
                        frame_idx = frame_idx.wrapping_add(1);
                        fs::write(filename, ppm).expect("write ppm");
                        let _ = conn.write_all(b"{\"return\":{}}\r\n");
                    }
                    "input-send-event" | "send-key" => {
                        let _ = conn.write_all(b"{\"return\":{}}\r\n");
                    }
                    _ => {
                        let _ = conn.write_all(b"{\"error\":{\"class\":\"CommandNotFound\"}}\r\n");
                    }
                }
            }
        });

        let vph_listener = UnixListener::bind(&vphoned_sock).expect("bind vphoned");
        let vph_thread = std::thread::spawn(move || {
            let (mut conn, _) = vph_listener.accept().expect("vphoned accept");
            let mut buf = [0u8; 64];
            let n = conn.read(&mut buf).expect("read handshake");
            assert!(buf[..n].starts_with(b"CONNECT 1339\n"));
            conn.write_all(b"OK 42\n").expect("write OK");

            let mut req_buf = Vec::new();
            let mut tmp = [0u8; 4096];
            while find_header_end(&req_buf).is_none() {
                let k = conn.read(&mut tmp).expect("read http");
                if k == 0 {
                    break;
                }
                req_buf.extend_from_slice(&tmp[..k]);
            }
            let hdr_end = find_header_end(&req_buf).expect("http header");
            let body_str = String::from_utf8_lossy(&req_buf[hdr_end + 4..]);
            let rpc: Value = serde_json::from_str(&body_str).expect("rpc json");
            assert_eq!(rpc["method"], "apps.launch");
            assert_eq!(rpc["params"]["bundle_id"], "com.example.vphone");

            let resp_body = r#"{"id":1,"result":{"launched":true,"pid":4242}}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                resp_body.len(),
                resp_body
            );
            conn.write_all(resp.as_bytes()).expect("write resp");
        });

        let args = VphoneArgs {
            socket: Some(bridge_sock.clone()),
            stdio: false,
            qmp: qmp_sock.clone(),
            qmp_timeout: 5.0,
            bundle_id: Some("com.example.vphone".to_string()),
            title: None,
            vphoned_vsock: None,
            vphoned_unix: Some(vphoned_sock.clone()),
            vphoned_uds_hybrid: true,
            vphoned_timeout: 5.0,
            input_log: None,
            fps: 240.0,
            max_frames: 10,
            once: true,
        };
        let srv = std::thread::spawn(move || serve_unix_socket(&args));

        for _ in 0..100 {
            if bridge_sock.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        let mut client = UnixStream::connect(&bridge_sock).expect("connect bridge");
        let mut hdr_buf = [0u8; ONIX_HEADER_SIZE];
        let mut ready_meta: Option<Value> = None;
        let mut frames = 0u32;

        loop {
            if client.read_exact(&mut hdr_buf).is_err() {
                break;
            }
            let hdr = OnixHeader::decode(&hdr_buf).expect("valid header");
            let mut payload = vec![0u8; hdr.payload_len as usize];
            client.read_exact(&mut payload).expect("payload");
            match hdr.msg_type {
                MsgType::MetaJson => {
                    let v: Value = serde_json::from_slice(&payload).expect("meta");
                    if v["event"] == "ready" {
                        ready_meta = Some(v);
                    }
                }
                MsgType::FrameBgra => {
                    assert_eq!((hdr.width, hdr.height), (8, 6));
                    assert_eq!(payload.len(), 8 * 6 * 4);
                    frames += 1;
                    if frames == 2 {
                        client
                            .write_all(b"{\"type\":\"mouse_move\",\"x\":0.5,\"y\":0.5}\n{\"type\":\"quit\"}\n")
                            .expect("send input");
                        let _ = client.flush();
                        break;
                    }
                }
                other => panic!("unexpected msg {other:?}"),
            }
        }
        drop(client);

        assert_eq!(srv.join().expect("bridge join"), 0);
        qmp_thread.join().expect("qmp join");
        vph_thread.join().expect("vphoned join");

        let ready = ready_meta.expect("ready meta received");
        assert_eq!(ready["backend"], "vphone");
        assert_eq!(ready["title"], "com.example.vphone");
        assert_eq!(ready["vphoned_launch"]["result"]["pid"], 4242);
        assert_eq!(frames, 2);

        let cmds = qmp_cmds.lock().unwrap_or_else(|e| e.into_inner());
        assert!(cmds.iter().any(|c| c["execute"] == "qmp_capabilities"));
        assert!(cmds.iter().any(|c| c["execute"] == "screendump"));
        assert!(cmds.iter().any(|c| c["execute"] == "input-send-event"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn vphone_scroll_ignores_non_finite_dy_strings() {
        let mock = Arc::new(MockQmp::default());
        let sink = VphoneInputSink::open(Arc::clone(&mock), None).expect("open");
        for bad in ["NaN", "inf", "-inf", "Infinity", "-Infinity"] {
            assert!(
                sink.handle_event(&json!({"type": "scroll", "dy": bad}))
                    .expect("ok")
            );
        }
        assert_eq!(sink.counts(), (5, 0));
        assert!(
            mock.sent_events
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_empty()
        );
    }

    #[test]
    fn vphone_max_frames_exits_without_500ms_stall() {
        let dir = temp_dir("fast-exit");
        let qmp_sock = dir.join("qmp.sock");
        let bridge_sock = dir.join("bridge.sock");

        let qmp_listener = UnixListener::bind(&qmp_sock).expect("bind qmp");
        let qmp_thread = std::thread::spawn(move || {
            let (mut conn, _) = qmp_listener.accept().expect("qmp accept");
            conn.write_all(b"{\"QMP\":{\"version\":{}}}\r\n")
                .expect("greeting");
            let mut reader = BufReader::new(conn.try_clone().expect("clone"));
            let mut line = String::new();
            loop {
                line.clear();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    break;
                }
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let req: Value = serde_json::from_str(trimmed).expect("qmp req");
                match req["execute"].as_str().unwrap_or("") {
                    "qmp_capabilities" => {
                        let _ = conn.write_all(b"{\"return\":{}}\r\n");
                    }
                    "screendump" => {
                        let filename = req["arguments"]["filename"].as_str().expect("filename");
                        let mut ppm = b"P6\n4 4\n255\n".to_vec();
                        ppm.extend(std::iter::repeat_n(0x42u8, 4 * 4 * 3));
                        fs::write(filename, ppm).expect("write ppm");
                        let _ = conn.write_all(b"{\"return\":{}}\r\n");
                    }
                    _ => {
                        let _ = conn.write_all(b"{\"return\":{}}\r\n");
                    }
                }
            }
        });

        let args = VphoneArgs {
            socket: Some(bridge_sock.clone()),
            stdio: false,
            qmp: qmp_sock,
            qmp_timeout: 2.0,
            bundle_id: None,
            title: None,
            vphoned_vsock: None,
            vphoned_unix: None,
            vphoned_uds_hybrid: false,
            vphoned_timeout: 2.0,
            input_log: None,
            fps: 120.0,
            max_frames: 1,
            once: true,
        };
        let srv = std::thread::spawn(move || serve_unix_socket(&args));
        for _ in 0..100 {
            if bridge_sock.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }

        let mut client = UnixStream::connect(&bridge_sock).expect("connect");
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let t0 = Instant::now();
        let mut buf = Vec::new();
        let _ = client.read_to_end(&mut buf);
        assert_eq!(srv.join().expect("bridge join"), 0);
        let elapsed = t0.elapsed();
        assert!(
            elapsed < Duration::from_millis(400),
            "expected fast exit without 500ms stall, took {elapsed:?}"
        );
        drop(client);
        qmp_thread.join().expect("qmp join");
        let _ = fs::remove_dir_all(&dir);
    }
}
