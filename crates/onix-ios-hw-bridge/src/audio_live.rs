// SPDX-License-Identifier: Apache-2.0

//! Live PipeWire (`pw-cat`/`pw-play`/`pw-record`/`pacat`) bidirectional audio bridge workers.

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::os::unix::io::AsRawFd;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::audio::{
    AudioPipewireProps, PipewireAudioPlan, TAP_OP_CLOSE, TAP_OP_DATA, TAP_OP_MIC_DATA,
    TAP_OP_MIC_OFF, TAP_OP_OPEN, build_pipewire_audio_commands, tap_recv_packet_interruptible,
    tap_send_packet, unpack_tap_open_payload,
};
use crate::util::{
    accept_with_stop, bind_unix_socket, install_signal_handlers, remove_state_file,
    signal_stop_requested, unix_timestamp_f64, unlink_socket_safe, write_state_file,
};
use crate::{AUDIO_BRIDGE_SCHEMA, VERSION};

const MAX_TAP_STREAMS: usize = 64;

fn spawn_pw_proc(
    cmd: &[String],
    props: &AudioPipewireProps,
    stdin_pipe: bool,
    stdout_pipe: bool,
) -> io::Result<Child> {
    let mut c = Command::new(&cmd[0]);
    c.args(&cmd[1..])
        .env("PULSE_PROP", &props.pulse_prop)
        .env("PIPEWIRE_PROPS", &props.pipewire_props)
        .stdin(if stdin_pipe {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(if stdout_pipe {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stderr(Stdio::null());
    c.spawn()
}

fn terminate_child(child: &mut Child) {
    if child.try_wait().ok().flatten().is_none() {
        unsafe {
            libc::kill(child.id() as libc::pid_t, libc::SIGTERM);
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if child.try_wait().ok().flatten().is_some() {
                return;
            }
            thread::sleep(Duration::from_millis(20));
        }
        let _ = child.kill();
        let _ = child.wait();
    }
}

pub struct LivePipewireConfig<'a> {
    pub playback_sock: &'a Path,
    pub capture_sock: &'a Path,
    pub tap_sock: Option<&'a Path>,
    pub rate: u32,
    pub channels: u32,
    pub sample_format: &'a str,
    pub frame_samples: u32,
    pub props: &'a AudioPipewireProps,
    pub cmd_plan: &'a PipewireAudioPlan,
    pub state_file: Option<&'a Path>,
}

pub fn serve_audio_pipewire(cfg: &LivePipewireConfig<'_>) -> Result<i32, String> {
    if !cfg.cmd_plan.binary_found {
        let doc = json!({
            "ok": false,
            "schema": AUDIO_BRIDGE_SCHEMA,
            "error": "No PipeWire/PulseAudio streaming CLI found on PATH (need pw-cat, pw-play/pw-record, or pacat)",
            "available_tools": {
                "pw_cat": cfg.cmd_plan.pw_cat,
                "pw_play": cfg.cmd_plan.pw_play,
                "pw_record": cfg.cmd_plan.pw_record,
                "pacat": cfg.cmd_plan.pacat,
            },
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&doc).expect("serializable JSON")
        );
        return Ok(1);
    }

    install_signal_handlers();
    let stop = Arc::new(AtomicBool::new(false));
    let sample_bytes = if cfg.sample_format.contains("f32") {
        4usize
    } else {
        2usize
    };
    let chunk_bytes = ((cfg.frame_samples as usize) * (cfg.channels as usize) * sample_bytes).max(256);

    let mut handles: Vec<thread::JoinHandle<()>> = Vec::new();
    let active_cap_child: Arc<Mutex<Option<Child>>> = Arc::new(Mutex::new(None));

    if let Some(tap_path) = cfg.tap_sock {
        let tap_srv = bind_unix_socket(tap_path).map_err(|e| e.to_string())?;
        let stop_t = Arc::clone(&stop);
        let props_t = cfg.props.clone();
        handles.push(thread::spawn(move || {
            while !stop_t.load(Ordering::SeqCst) && !signal_stop_requested() {
                let Ok(Some(mut conn)) =
                    accept_with_stop(&tap_srv, &stop_t, Duration::from_millis(25))
                else {
                    break;
                };
                let _ = conn.set_read_timeout(Some(Duration::from_millis(500)));
                let _ = conn.set_write_timeout(Some(Duration::from_millis(500)));
                let conn_closed = Arc::new(AtomicBool::new(false));
                let send_conn = conn.try_clone().ok();
                let send_lock = Arc::new(Mutex::new(send_conn));

                let mic_plan =
                    build_pipewire_audio_commands(48_000, 1, "f32le", &props_t, None);
                let mut mic_proc =
                    spawn_pw_proc(&mic_plan.capture_cmd, &props_t, false, true).ok();
                let mic_stdout = mic_proc.as_mut().and_then(|p| p.stdout.take());

                let t_mic = {
                    let stop_m = Arc::clone(&stop_t);
                    let closed_m = Arc::clone(&conn_closed);
                    let lock_m = Arc::clone(&send_lock);
                    thread::spawn(move || {
                        if let Some(mut out) = mic_stdout {
                            let mut buf = vec![0u8; 960 * 4];
                            while !stop_m.load(Ordering::SeqCst)
                                && !signal_stop_requested()
                                && !closed_m.load(Ordering::SeqCst)
                            {
                                match out.read(&mut buf) {
                                    Ok(0) | Err(_) => break,
                                    Ok(n) => {
                                        let mut g = lock_m.lock().unwrap_or_else(|p| p.into_inner());
                                        if let Some(ref mut s) = *g
                                            && tap_send_packet(s, TAP_OP_MIC_DATA, 0, &buf[..n])
                                                .is_err()
                                        {
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                        let mut g = lock_m.lock().unwrap_or_else(|p| p.into_inner());
                        if let Some(ref mut s) = *g {
                            let _ = tap_send_packet(s, TAP_OP_MIC_OFF, 0, &[]);
                        }
                    })
                };

                let mut streams: HashMap<u32, Child> = HashMap::new();
                while !stop_t.load(Ordering::SeqCst) && !signal_stop_requested() {
                    match tap_recv_packet_interruptible(&mut conn, &stop_t) {
                        Ok(Some((op, stream_id, payload))) => match op {
                            TAP_OP_OPEN => {
                                if let Ok((s_rate, s_ch)) = unpack_tap_open_payload(&payload) {
                                    if let Some(mut old) = streams.remove(&stream_id) {
                                        drop(old.stdin.take());
                                        terminate_child(&mut old);
                                    }
                                    streams.retain(|_, c| c.try_wait().ok().flatten().is_none());
                                    if streams.len() < MAX_TAP_STREAMS {
                                        let st_plan = build_pipewire_audio_commands(
                                            s_rate.max(8000),
                                            s_ch.max(1),
                                            "f32le",
                                            &props_t,
                                            None,
                                        );
                                        if let Ok(child) = spawn_pw_proc(
                                            &st_plan.playback_cmd,
                                            &props_t,
                                            true,
                                            false,
                                        ) {
                                            streams.insert(stream_id, child);
                                        }
                                    }
                                }
                            }
                            TAP_OP_DATA => {
                                let mut write_failed = false;
                                if let Some(child) = streams.get_mut(&stream_id)
                                    && let Some(ref mut sin) = child.stdin
                                    && !payload.is_empty()
                                    && (sin.write_all(&payload).is_err() || sin.flush().is_err())
                                {
                                    write_failed = true;
                                }
                                if write_failed
                                    && let Some(mut dead) = streams.remove(&stream_id)
                                {
                                    drop(dead.stdin.take());
                                    terminate_child(&mut dead);
                                }
                            }
                            TAP_OP_CLOSE => {
                                if let Some(mut child) = streams.remove(&stream_id) {
                                    drop(child.stdin.take());
                                    terminate_child(&mut child);
                                }
                            }
                            _ => {}
                        },
                        Ok(None) => break,
                        Err(e)
                            if matches!(
                                e.kind(),
                                io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                            ) =>
                        {
                            continue;
                        }
                        Err(_) => break,
                    }
                }

                conn_closed.store(true, Ordering::SeqCst);
                let _ = conn.shutdown(Shutdown::Both);
                if let Some(ref mut mp) = mic_proc {
                    terminate_child(mp);
                }
                let _ = t_mic.join();
                for mut child in streams.into_values() {
                    drop(child.stdin.take());
                    terminate_child(&mut child);
                }
            }
        }));
    } else {
        let pb_srv = bind_unix_socket(cfg.playback_sock).map_err(|e| e.to_string())?;
        let cap_srv = bind_unix_socket(cfg.capture_sock).map_err(|e| e.to_string())?;

        let stop_pb = Arc::clone(&stop);
        let pb_cmd = cfg.cmd_plan.playback_cmd.clone();
        let props_pb = cfg.props.clone();
        handles.push(thread::spawn(move || {
            let mut buf = vec![0u8; chunk_bytes];
            while !stop_pb.load(Ordering::SeqCst) && !signal_stop_requested() {
                let Ok(Some(mut conn)) =
                    accept_with_stop(&pb_srv, &stop_pb, Duration::from_millis(25))
                else {
                    break;
                };
                let _ = conn.set_read_timeout(Some(Duration::from_millis(500)));
                let _ = conn.set_write_timeout(Some(Duration::from_millis(500)));
                let Ok(mut child) = spawn_pw_proc(&pb_cmd, &props_pb, true, false) else {
                    continue;
                };
                while !stop_pb.load(Ordering::SeqCst) && !signal_stop_requested() {
                    match conn.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            if let Some(ref mut sin) = child.stdin
                                && (sin.write_all(&buf[..n]).is_err() || sin.flush().is_err())
                            {
                                break;
                            }
                        }
                        Err(e)
                            if matches!(
                                e.kind(),
                                io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                            ) =>
                        {
                            continue;
                        }
                        Err(_) => break,
                    }
                }
                drop(child.stdin.take());
                terminate_child(&mut child);
            }
        }));

        let stop_cap = Arc::clone(&stop);
        let cap_cmd = cfg.cmd_plan.capture_cmd.clone();
        let props_cap = cfg.props.clone();
        let cap_child_slot = Arc::clone(&active_cap_child);
        handles.push(thread::spawn(move || {
            let mut buf = vec![0u8; chunk_bytes];
            while !stop_cap.load(Ordering::SeqCst) && !signal_stop_requested() {
                let Ok(Some(mut conn)) =
                    accept_with_stop(&cap_srv, &stop_cap, Duration::from_millis(25))
                else {
                    break;
                };
                let _ = conn.set_write_timeout(Some(Duration::from_millis(500)));
                let Ok(mut child) = spawn_pw_proc(&cap_cmd, &props_cap, false, true) else {
                    continue;
                };
                let sout_opt = child.stdout.take();
                {
                    let mut guard = cap_child_slot.lock().unwrap_or_else(|p| p.into_inner());
                    *guard = Some(child);
                }
                if let Some(mut sout) = sout_opt {
                    let fd = sout.as_raw_fd();
                    while !stop_cap.load(Ordering::SeqCst) && !signal_stop_requested() {
                        let mut pfd = libc::pollfd {
                            fd,
                            events: libc::POLLIN,
                            revents: 0,
                        };
                        let prc = unsafe { libc::poll(&mut pfd, 1, 100) };
                        if prc < 0 {
                            if io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                                continue;
                            }
                            break;
                        }
                        if prc == 0 {
                            continue;
                        }
                        match sout.read(&mut buf) {
                            Ok(0) | Err(_) => break,
                            Ok(n) => {
                                if conn.write_all(&buf[..n]).is_err() {
                                    break;
                                }
                            }
                        }
                    }
                }
                let _ = conn.shutdown(Shutdown::Both);
                if let Some(mut c) = cap_child_slot
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .take()
                {
                    terminate_child(&mut c);
                }
            }
        }));
    }

    let pb_val = if cfg.tap_sock.is_some() {
        Value::Null
    } else {
        Value::String(cfg.playback_sock.to_string_lossy().into_owned())
    };
    let cap_val = if cfg.tap_sock.is_some() {
        Value::Null
    } else {
        Value::String(cfg.capture_sock.to_string_lossy().into_owned())
    };
    let tap_val = cfg
        .tap_sock
        .map_or(Value::Null, |p| Value::String(p.to_string_lossy().into_owned()));

    write_state_file(
        cfg.state_file,
        &json!({
            "schema": AUDIO_BRIDGE_SCHEMA,
            "pid": std::process::id(),
            "backend": "pipewire",
            "tool": cfg.cmd_plan.tool,
            "app": cfg.props.app,
            "application_name": cfg.props.application_name,
            "media_role": cfg.props.media_role,
            "rate": cfg.rate,
            "channels": cfg.channels,
            "sample_format": cfg.sample_format,
            "playback_sock": pb_val,
            "capture_sock": cap_val,
            "tap_sock": tap_val,
            "started_at": unix_timestamp_f64(),
        }),
    );

    let ready = json!({
        "ok": true,
        "schema": AUDIO_BRIDGE_SCHEMA,
        "version": VERSION,
        "event": "ready",
        "backend": "pipewire",
        "tool": cfg.cmd_plan.tool,
        "application_name": cfg.props.application_name,
        "media_role": cfg.props.media_role,
        "playback_sock": pb_val,
        "capture_sock": cap_val,
        "tap_sock": tap_val,
    });
    println!(
        "{}",
        serde_json::to_string(&ready).expect("serializable JSON")
    );
    let _ = io::stdout().flush();

    while !signal_stop_requested() {
        thread::sleep(Duration::from_millis(50));
    }

    stop.store(true, Ordering::SeqCst);
    if let Some(mut c) = active_cap_child
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .take()
    {
        terminate_child(&mut c);
    }
    for h in handles {
        let _ = h.join();
    }
    if let Some(tap_path) = cfg.tap_sock {
        unlink_socket_safe(tap_path);
    } else {
        unlink_socket_safe(cfg.playback_sock);
        unlink_socket_safe(cfg.capture_sock);
    }
    remove_state_file(cfg.state_file);
    Ok(0)
}
