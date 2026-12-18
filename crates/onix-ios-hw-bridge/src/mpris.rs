// SPDX-License-Identifier: Apache-2.0

//! AF_UNIX NDJSON MPRIS2 media-key bridge (`mpris`) and client (`mpris-send`).

use std::env;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::MPRIS_SCHEMA;
use crate::util::{
    SimHidClient, accept_with_stop, bind_unix_socket, connect_unix_socket, expand_and_abs,
    install_signal_handlers, signal_stop_requested, unlink_socket_safe, which,
};

pub const DEFAULT_MPRIS_APP_NAME: &str = "iPad";
pub const DEFAULT_MPRIS_BUS_NAME: &str = "org.mpris.MediaPlayer2.onix_ios";

pub const MPRIS_ALL_ACTIONS: &[&str] = &[
    "PlayPause",
    "Play",
    "Pause",
    "Next",
    "Previous",
    "VolumeUp",
    "VolumeDown",
    "Mute",
    "Metadata",
    "Status",
    "Shutdown",
];

#[must_use]
pub fn mpris_hid_commands(action: &str) -> Option<&'static [&'static str]> {
    match action {
        "PlayPause" | "Play" | "Pause" => Some(&["key down 205 12", "key up 205 12"]),
        "Next" => Some(&["key down 181 12", "key up 181 12"]),
        "Previous" => Some(&["key down 182 12", "key up 182 12"]),
        "VolumeUp" => Some(&["button volup down", "button volup up"]),
        "VolumeDown" => Some(&["button voldown down", "button voldown up"]),
        "Mute" => Some(&["key down 226 12", "key up 226 12"]),
        _ => None,
    }
}

#[must_use]
pub fn normalize_mpris_action(raw: &str) -> Option<&'static str> {
    let key: String = raw
        .trim()
        .chars()
        .filter(|c| !matches!(c, '-' | '_') && !c.is_whitespace())
        .map(|c| c.to_ascii_lowercase())
        .collect();
    match key.as_str() {
        "playpause" => Some("PlayPause"),
        "play" => Some("Play"),
        "pause" => Some("Pause"),
        "next" => Some("Next"),
        "previous" => Some("Previous"),
        "volumeup" => Some("VolumeUp"),
        "volumedown" => Some("VolumeDown"),
        "mute" => Some("Mute"),
        "metadata" => Some("Metadata"),
        "status" => Some("Status"),
        "shutdown" => Some("Shutdown"),
        _ => None,
    }
}

struct MprisState {
    playback_status: String,
    muted: bool,
    actions_handled: u64,
    metadata: Map<String, Value>,
    dbus_registered: bool,
}

pub struct MprisBridgeServer {
    hid_sock: PathBuf,
    control_sock: PathBuf,
    app_name: String,
    bus_name: String,
    hid: SimHidClient,
    state: Mutex<MprisState>,
    stop: Arc<AtomicBool>,
    gdbus_bin: Option<String>,
    dbus_available: bool,
}

impl MprisBridgeServer {
    #[must_use]
    pub fn new(
        hid_sock: &Path,
        control_sock: &Path,
        app_name: String,
        bus_name: String,
        enable_dbus: bool,
    ) -> Self {
        let hid_abs = expand_and_abs(&hid_sock.to_string_lossy());
        let ctl_abs = expand_and_abs(&control_sock.to_string_lossy());
        let gdbus_bin = if enable_dbus { which("gdbus") } else { None };
        let has_bus = env::var("DBUS_SESSION_BUS_ADDRESS")
            .ok()
            .is_some_and(|v| !v.trim().is_empty());
        let dbus_available = enable_dbus && gdbus_bin.is_some() && has_bus;

        let mut metadata = Map::new();
        metadata.insert(
            "mpris:trackid".to_string(),
            Value::String("/org/mpris/MediaPlayer2/TrackList/NoTrack".to_string()),
        );
        metadata.insert("xesam:title".to_string(), Value::String(app_name.clone()));
        metadata.insert(
            "xesam:artist".to_string(),
            Value::Array(vec![Value::String(app_name.clone())]),
        );
        metadata.insert("xesam:album".to_string(), Value::String(String::new()));

        Self {
            hid: SimHidClient::new(&hid_abs, 5, Duration::from_millis(50)),
            hid_sock: hid_abs,
            control_sock: ctl_abs,
            app_name,
            bus_name,
            state: Mutex::new(MprisState {
                playback_status: "Stopped".to_string(),
                muted: false,
                actions_handled: 0,
                metadata,
                dbus_registered: false,
            }),
            stop: Arc::new(AtomicBool::new(false)),
            gdbus_bin,
            dbus_available,
        }
    }

    fn try_dbus_emit_properties_changed(&self, playback_status: &str) -> bool {
        if !self.dbus_available {
            return false;
        }
        let Some(ref gdbus) = self.gdbus_bin else {
            return false;
        };
        let status_arg = format!("{{'PlaybackStatus': <'{playback_status}'>}}");
        let Ok(mut child) = Command::new(gdbus)
            .args([
                "emit",
                "--session",
                "--object-path",
                "/org/mpris/MediaPlayer2",
                "--signal",
                "org.freedesktop.DBus.Properties.PropertiesChanged",
                "org.mpris.MediaPlayer2.Player",
                &status_arg,
                "@as []",
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        else {
            return false;
        };

        let deadline = std::time::Instant::now() + Duration::from_millis(500);
        loop {
            match child.try_wait() {
                Ok(Some(_)) => return true,
                Ok(None) => {
                    if std::time::Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        return false;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(_) => return false,
            }
        }
    }

    pub fn handle_request(&self, req: &Map<String, Value>) -> (Value, bool) {
        let raw_action = req
            .get("action")
            .or_else(|| req.get("cmd"))
            .and_then(|v| v.as_str().map(str::to_string).or_else(|| Some(v.to_string())))
            .unwrap_or_default();

        let Some(action) = normalize_mpris_action(&raw_action) else {
            return (
                json!({
                    "ok": false,
                    "schema": MPRIS_SCHEMA,
                    "error": format!("unknown MPRIS action: {raw_action:?}"),
                    "supported_actions": MPRIS_ALL_ACTIONS,
                }),
                false,
            );
        };

        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.actions_handled += 1;

        if action == "Status" {
            return (
                json!({
                    "ok": true,
                    "schema": MPRIS_SCHEMA,
                    "action": "Status",
                    "app_name": self.app_name,
                    "bus_name": self.bus_name,
                    "playback_status": st.playback_status,
                    "muted": st.muted,
                    "metadata": Value::Object(st.metadata.clone()),
                    "actions_handled": st.actions_handled,
                    "commands_sent": self.hid.commands_sent(),
                    "hid_sock": self.hid_sock.to_string_lossy(),
                    "control_sock": self.control_sock.to_string_lossy(),
                    "dbus_available": self.dbus_available,
                    "dbus_registered": st.dbus_registered,
                }),
                false,
            );
        }

        if action == "Metadata" {
            if let Some(meta_obj) = req.get("metadata").and_then(Value::as_object) {
                for (k, v) in meta_obj {
                    st.metadata.insert(k.clone(), v.clone());
                }
            }
            if let Some(title) = req.get("title").filter(|v| !v.is_null()) {
                let s = title
                    .as_str()
                    .map_or_else(|| title.to_string(), str::to_string);
                st.metadata
                    .insert("xesam:title".to_string(), Value::String(s));
            }
            if let Some(artist) = req.get("artist").filter(|v| !v.is_null()) {
                let arr = if let Some(a) = artist.as_array() {
                    a.clone()
                } else {
                    let s = artist
                        .as_str()
                        .map_or_else(|| artist.to_string(), str::to_string);
                    vec![Value::String(s)]
                };
                st.metadata
                    .insert("xesam:artist".to_string(), Value::Array(arr));
            }
            if let Some(album) = req.get("album").filter(|v| !v.is_null()) {
                let s = album
                    .as_str()
                    .map_or_else(|| album.to_string(), str::to_string);
                st.metadata
                    .insert("xesam:album".to_string(), Value::String(s));
            }
            return (
                json!({
                    "ok": true,
                    "schema": MPRIS_SCHEMA,
                    "action": "Metadata",
                    "app_name": self.app_name,
                    "bus_name": self.bus_name,
                    "playback_status": st.playback_status,
                    "metadata": Value::Object(st.metadata.clone()),
                }),
                false,
            );
        }

        if action == "Shutdown" {
            self.stop.store(true, Ordering::SeqCst);
            return (
                json!({
                    "ok": true,
                    "schema": MPRIS_SCHEMA,
                    "action": "Shutdown",
                    "shutting_down": true,
                    "actions_handled": st.actions_handled,
                    "commands_sent": self.hid.commands_sent(),
                }),
                true,
            );
        }

        let hid_lines = mpris_hid_commands(action).expect("known HID action");
        if let Err(exc) = self.hid.send_lines(hid_lines) {
            return (
                json!({
                    "ok": false,
                    "schema": MPRIS_SCHEMA,
                    "action": action,
                    "error": format!("failed sending HID commands to {}: {exc}", self.hid_sock.display()),
                }),
                false,
            );
        }

        match action {
            "Play" => st.playback_status = "Playing".to_string(),
            "Pause" => st.playback_status = "Paused".to_string(),
            "PlayPause" => {
                st.playback_status = if st.playback_status == "Playing" {
                    "Paused".to_string()
                } else {
                    "Playing".to_string()
                };
            }
            "Mute" => st.muted = !st.muted,
            _ => {}
        }

        if matches!(action, "Play" | "Pause" | "PlayPause")
            && self.try_dbus_emit_properties_changed(&st.playback_status)
        {
            st.dbus_registered = true;
        }

        (
            json!({
                "ok": true,
                "schema": MPRIS_SCHEMA,
                "action": action,
                "hid_commands": hid_lines,
                "playback_status": st.playback_status,
                "muted": st.muted,
                "commands_sent": self.hid.commands_sent(),
            }),
            false,
        )
    }

    fn serve_client(&self, mut conn: UnixStream) -> bool {
        let mut shutdown = false;
        let _ = conn.set_read_timeout(Some(Duration::from_secs(5)));
        let _ = conn.set_write_timeout(Some(Duration::from_secs(5)));
        let Ok(reader_stream) = conn.try_clone() else {
            return false;
        };
        let mut reader = BufReader::new(reader_stream);
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) => break,
                Ok(_) => {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let (resp, should_stop) = match serde_json::from_str::<Value>(trimmed) {
                        Ok(Value::Object(map)) => self.handle_request(&map),
                        Ok(_) => (
                            json!({
                                "ok": false,
                                "schema": MPRIS_SCHEMA,
                                "error": "invalid NDJSON request: request must be a JSON object",
                            }),
                            false,
                        ),
                        Err(exc) => (
                            json!({
                                "ok": false,
                                "schema": MPRIS_SCHEMA,
                                "error": format!("invalid NDJSON request: {exc}"),
                            }),
                            false,
                        ),
                    };
                    let mut payload = serde_json::to_string(&resp).expect("serializable JSON");
                    payload.push('\n');
                    if conn.write_all(payload.as_bytes()).is_err() {
                        break;
                    }
                    if should_stop {
                        shutdown = true;
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        shutdown
    }

    pub fn serve_forever(&self) -> Result<(), String> {
        let listener = bind_unix_socket(&self.control_sock).map_err(|e| e.to_string())?;
        install_signal_handlers();

        let ready = json!({
            "ok": true,
            "schema": MPRIS_SCHEMA,
            "event": "ready",
            "app_name": self.app_name,
            "bus_name": self.bus_name,
            "hid_sock": self.hid_sock.to_string_lossy(),
            "control_sock": self.control_sock.to_string_lossy(),
            "dbus_available": self.dbus_available,
        });
        println!("{}", serde_json::to_string(&ready).expect("serializable JSON"));
        let _ = std::io::stdout().flush();

        let res = (|| -> Result<(), String> {
            while !self.stop.load(Ordering::SeqCst) && !signal_stop_requested() {
                match accept_with_stop(&listener, &self.stop, Duration::from_millis(25)) {
                    Ok(Some(conn)) => {
                        if self.serve_client(conn) {
                            break;
                        }
                    }
                    Ok(None) => break,
                    Err(e) => {
                        if self.stop.load(Ordering::SeqCst) || signal_stop_requested() {
                            break;
                        }
                        return Err(e.to_string());
                    }
                }
            }
            Ok(())
        })();

        self.hid.close();
        drop(listener);
        unlink_socket_safe(&self.control_sock);
        res
    }
}

pub struct MprisArgs {
    pub hid_sock: String,
    pub control_sock: String,
    pub app_name: String,
    pub bus_name: String,
    pub no_dbus: bool,
}

pub fn cmd_mpris(args: &MprisArgs) -> Result<i32, String> {
    let server = MprisBridgeServer::new(
        Path::new(&args.hid_sock),
        Path::new(&args.control_sock),
        args.app_name.clone(),
        args.bus_name.clone(),
        !args.no_dbus,
    );
    server.serve_forever()?;
    Ok(0)
}

pub struct MprisSendArgs {
    pub control_sock: String,
    pub timeout: f64,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub action: String,
}

pub fn cmd_mpris_send(args: &MprisSendArgs) -> i32 {
    let Some(action) = normalize_mpris_action(&args.action) else {
        let err = json!({
            "ok": false,
            "schema": MPRIS_SCHEMA,
            "error": format!("unknown MPRIS action: {:?}", args.action),
            "supported_actions": MPRIS_ALL_ACTIONS,
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&err).expect("serializable JSON")
        );
        return 2;
    };

    let mut req = Map::new();
    req.insert("action".to_string(), Value::String(action.to_string()));
    if let Some(ref title) = args.title {
        req.insert("title".to_string(), Value::String(title.clone()));
    }
    if let Some(ref artist) = args.artist {
        req.insert("artist".to_string(), Value::String(artist.clone()));
    }
    if let Some(ref album) = args.album {
        req.insert("album".to_string(), Value::String(album.clone()));
    }

    let timeout = Duration::from_secs_f64(args.timeout.max(0.01));
    let mut sock = match connect_unix_socket(Path::new(&args.control_sock), Some(timeout)) {
        Ok(s) => s,
        Err(exc) => {
            let err = json!({
                "ok": false,
                "schema": MPRIS_SCHEMA,
                "error": format!("failed connecting to MPRIS control socket {}: {exc}", args.control_sock),
            });
            println!(
                "{}",
                serde_json::to_string_pretty(&err).expect("serializable JSON")
            );
            return 1;
        }
    };

    let mut line_out = serde_json::to_string(&Value::Object(req)).expect("serializable JSON");
    line_out.push('\n');
    if let Err(exc) = sock.write_all(line_out.as_bytes()) {
        let err = json!({
            "ok": false,
            "schema": MPRIS_SCHEMA,
            "error": format!("failed sending MPRIS request: {exc}"),
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&err).expect("serializable JSON")
        );
        return 1;
    }

    let mut reader = BufReader::new(sock);
    let mut resp_line = String::new();
    match reader.read_line(&mut resp_line) {
        Ok(0) | Err(_) => {
            let err = json!({
                "ok": false,
                "schema": MPRIS_SCHEMA,
                "error": "empty response from MPRIS server",
            });
            println!(
                "{}",
                serde_json::to_string_pretty(&err).expect("serializable JSON")
            );
            return 1;
        }
        Ok(_) => {}
    }

    match serde_json::from_str::<Value>(&resp_line) {
        Ok(resp) => {
            println!(
                "{}",
                serde_json::to_string_pretty(&resp).expect("serializable JSON")
            );
            if resp.get("ok").and_then(Value::as_bool).unwrap_or(false) {
                0
            } else {
                1
            }
        }
        Err(exc) => {
            let err = json!({
                "ok": false,
                "schema": MPRIS_SCHEMA,
                "error": format!("invalid JSON response from MPRIS server: {exc}"),
            });
            println!(
                "{}",
                serde_json::to_string_pretty(&err).expect("serializable JSON")
            );
            1
        }
    }
}
