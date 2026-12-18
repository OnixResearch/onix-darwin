// SPDX-License-Identifier: Apache-2.0

//! Bidirectional PipeWire / CoreAudio tap `<BII` audio bridge (`audio-bridge`).

use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

pub use crate::audio_control::{
    AudioControlArgs, cmd_audio_control, parse_wpctl_volume_output, query_wpctl_target,
};
use crate::audio_live::{LivePipewireConfig, serve_audio_pipewire};
use crate::probe::probe_audio;
use crate::util::{
    accept_with_stop, bind_unix_socket, connect_unix_socket, default_runtime_dir, expand_and_abs,
    install_signal_handlers, is_unix_socket, make_temp_dir, recv_exact, recv_exact_interruptible,
    remove_state_file, sanitize_id, sanitize_prop_value, signal_stop_requested, unix_timestamp_f64,
    unlink_socket_safe, which, write_state_file,
};
use crate::{AUDIO_BRIDGE_SCHEMA, VERSION, crc32_ieee};

pub const DEFAULT_AUDIO_RATE: u32 = 48_000;
pub const DEFAULT_AUDIO_CHANNELS: u32 = 2;
pub const DEFAULT_AUDIO_FORMAT: &str = "s16le";
pub const DEFAULT_AUDIO_FRAME_SAMPLES: u32 = 960;

pub const TAP_HEADER_SIZE: usize = 9;
pub const TAP_OPEN_PAYLOAD_SIZE: usize = 8;

pub const TAP_OP_OPEN: u8 = 1;
pub const TAP_OP_DATA: u8 = 2;
pub const TAP_OP_CLOSE: u8 = 3;
pub const TAP_OP_MIC_DATA: u8 = 4;
pub const TAP_OP_MIC_OFF: u8 = 5;

#[must_use]
pub fn tap_op_name(op: u8) -> String {
    match op {
        TAP_OP_OPEN => "OPEN".to_string(),
        TAP_OP_DATA => "DATA".to_string(),
        TAP_OP_CLOSE => "CLOSE".to_string(),
        TAP_OP_MIC_DATA => "MIC_DATA".to_string(),
        TAP_OP_MIC_OFF => "MIC_OFF".to_string(),
        other => format!("OP_{other}"),
    }
}

#[derive(Debug, Clone)]
pub struct AudioPipewireProps {
    pub app: String,
    pub application_name: String,
    pub application_id: String,
    pub media_role: String,
    pub pulse_prop: String,
    pub pipewire_props: String,
    pub pw_cat_props: String,
}

#[must_use]
pub fn build_audio_pipewire_props(
    app: &str,
    bundle_id: Option<&str>,
    media_role: &str,
) -> AudioPipewireProps {
    let app_clean = {
        let t = app.trim();
        if t.is_empty() { "iPad" } else { t }
    }
    .to_string();
    let application_name = format!("Onix iOS ({app_clean})");
    let raw_id = bundle_id
        .map(str::to_string)
        .unwrap_or_else(|| format!("onix-ios-{app_clean}"));
    let application_id = sanitize_id(&raw_id);
    let role = {
        let t = media_role.trim();
        if t.is_empty() { "Multimedia" } else { t }
    }
    .to_string();

    let esc_name = sanitize_prop_value(&application_name);
    let esc_id = sanitize_prop_value(&application_id);
    let esc_role = sanitize_prop_value(&role);

    let pulse_prop = format!(
        "application.name=\"{esc_name}\" application.id=\"{esc_id}\" media.role=\"{esc_role}\""
    );
    let pipewire_props = format!(
        "{{ application.name = \"{esc_name}\" application.id = \"{esc_id}\" media.role = \"{esc_role}\" node.description = \"{esc_name}\" }}"
    );
    let pw_cat_props = format!(
        "application.name=\"{esc_name}\" application.id=\"{esc_id}\" media.role=\"{esc_role}\""
    );

    AudioPipewireProps {
        app: app_clean,
        application_name,
        application_id,
        media_role: role,
        pulse_prop,
        pipewire_props,
        pw_cat_props,
    }
}

fn pw_format_name(sample_format: &str, tool: &str) -> &'static str {
    let fmt = sample_format.trim().to_ascii_lowercase();
    if tool == "pacat" {
        match fmt.as_str() {
            "f32le" | "f32" => "float32le",
            _ => "s16le",
        }
    } else {
        match fmt.as_str() {
            "f32le" | "f32" => "f32",
            _ => "s16",
        }
    }
}

#[derive(Debug, Clone)]
pub struct PipewireAudioPlan {
    pub tool: String,
    pub binary_found: bool,
    pub pw_cat: Option<String>,
    pub pw_play: Option<String>,
    pub pw_record: Option<String>,
    pub pacat: Option<String>,
    pub playback_cmd: Vec<String>,
    pub capture_cmd: Vec<String>,
}

#[must_use]
pub fn build_pipewire_audio_commands(
    rate: u32,
    channels: u32,
    sample_format: &str,
    props: &AudioPipewireProps,
    prefer_tool: Option<&str>,
) -> PipewireAudioPlan {
    let pw_cat = which("pw-cat");
    let pw_play = which("pw-play");
    let pw_record = which("pw-record");
    let pacat = which("pacat");

    let rate_s = rate.to_string();
    let ch_s = channels.to_string();

    let (tool, binary_found, playback_cmd, capture_cmd) = if prefer_tool == Some("pacat")
        || (prefer_tool.is_none()
            && pw_cat.is_none()
            && pw_play.is_none()
            && pw_record.is_none()
            && pacat.is_some())
    {
        let bin = pacat.clone().unwrap_or_else(|| "pacat".to_string());
        let fmt = pw_format_name(sample_format, "pacat").to_string();
        let pb = vec![
            bin.clone(),
            "--playback".to_string(),
            "--raw".to_string(),
            "--rate".to_string(),
            rate_s.clone(),
            "--channels".to_string(),
            ch_s.clone(),
            "--format".to_string(),
            fmt.clone(),
            "--client-name".to_string(),
            props.application_name.clone(),
            "--stream-name".to_string(),
            format!("{} Playback", props.application_name),
            "--property".to_string(),
            format!("application.name={}", props.application_name),
            "--property".to_string(),
            format!("media.role={}", props.media_role),
        ];
        let cap = vec![
            bin,
            "--record".to_string(),
            "--raw".to_string(),
            "--rate".to_string(),
            rate_s,
            "--channels".to_string(),
            ch_s,
            "--format".to_string(),
            fmt,
            "--client-name".to_string(),
            props.application_name.clone(),
            "--stream-name".to_string(),
            format!("{} Capture", props.application_name),
            "--property".to_string(),
            format!("application.name={}", props.application_name),
            "--property".to_string(),
            format!("media.role={}", props.media_role),
        ];
        ("pacat".to_string(), pacat.is_some(), pb, cap)
    } else if prefer_tool == Some("pw-play")
        || (prefer_tool.is_none()
            && pw_cat.is_none()
            && (pw_play.is_some() || pw_record.is_some()))
    {
        let pb_bin = pw_play.clone().unwrap_or_else(|| "pw-play".to_string());
        let cap_bin = pw_record.clone().unwrap_or_else(|| "pw-record".to_string());
        let fmt = pw_format_name(sample_format, "pw-cat").to_string();
        let pb = vec![
            pb_bin,
            "--raw".to_string(),
            "--rate".to_string(),
            rate_s.clone(),
            "--channels".to_string(),
            ch_s.clone(),
            "--format".to_string(),
            fmt.clone(),
            "--properties".to_string(),
            props.pw_cat_props.clone(),
            "-".to_string(),
        ];
        let cap = vec![
            cap_bin,
            "--raw".to_string(),
            "--rate".to_string(),
            rate_s,
            "--channels".to_string(),
            ch_s,
            "--format".to_string(),
            fmt,
            "--properties".to_string(),
            props.pw_cat_props.clone(),
            "-".to_string(),
        ];
        (
            "pw-play/pw-record".to_string(),
            pw_play.is_some() && pw_record.is_some(),
            pb,
            cap,
        )
    } else {
        let cat_bin = pw_cat.clone().unwrap_or_else(|| "pw-cat".to_string());
        let fmt = pw_format_name(sample_format, "pw-cat").to_string();
        let pb = vec![
            cat_bin.clone(),
            "--playback".to_string(),
            "--raw".to_string(),
            "--rate".to_string(),
            rate_s.clone(),
            "--channels".to_string(),
            ch_s.clone(),
            "--format".to_string(),
            fmt.clone(),
            "--properties".to_string(),
            props.pw_cat_props.clone(),
            "-".to_string(),
        ];
        let cap = vec![
            cat_bin,
            "--record".to_string(),
            "--raw".to_string(),
            "--rate".to_string(),
            rate_s,
            "--channels".to_string(),
            ch_s,
            "--format".to_string(),
            fmt,
            "--properties".to_string(),
            props.pw_cat_props.clone(),
            "-".to_string(),
        ];
        ("pw-cat".to_string(), pw_cat.is_some(), pb, cap)
    };

    PipewireAudioPlan {
        tool,
        binary_found,
        pw_cat,
        pw_play,
        pw_record,
        pacat,
        playback_cmd,
        capture_cmd,
    }
}

fn round_digits(val: f64, digits: i32) -> f64 {
    let scale = 10f64.powi(digits);
    (val * scale).round() / scale
}

#[must_use]
pub fn compute_pcm_rms_s16le(data: &[u8]) -> (f64, f64) {
    let count = data.len() / 2;
    if count == 0 {
        return (0.0, -120.0);
    }
    let mut sq_sum = 0.0f64;
    for chunk in data.as_chunks::<2>().0 {
        let s = f64::from(i16::from_le_bytes([chunk[0], chunk[1]])) / 32_768.0;
        sq_sum += s * s;
    }
    let rms = (sq_sum / count as f64).sqrt();
    let dbfs = if rms > 1e-12 {
        20.0 * rms.log10()
    } else {
        -120.0
    };
    (round_digits(rms, 6), round_digits(dbfs, 3))
}

#[must_use]
pub fn compute_pcm_rms_f32le(data: &[u8]) -> (f64, f64) {
    let count = data.len() / 4;
    if count == 0 {
        return (0.0, -120.0);
    }
    let mut sq_sum = 0.0f64;
    for chunk in data.as_chunks::<4>().0 {
        let s = f64::from(f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
        sq_sum += s * s;
    }
    let rms = (sq_sum / count as f64).sqrt();
    let dbfs = if rms > 1e-12 {
        20.0 * rms.log10()
    } else {
        -120.0
    };
    (round_digits(rms, 6), round_digits(dbfs, 3))
}

#[must_use]
pub fn generate_test_pcm_s16le(
    frame_idx: u32,
    frame_samples: u32,
    channels: u32,
    rate: u32,
) -> Vec<u8> {
    let mut out = Vec::with_capacity((frame_samples as usize) * (channels as usize) * 2);
    let base_sample = u64::from(frame_idx) * u64::from(frame_samples);
    let rate_f = f64::from(rate);
    for i in 0..frame_samples {
        let t = (base_sample + u64::from(i)) as f64 / rate_f;
        for ch in 0..channels {
            let freq = if ch % 2 == 0 { 440.0 } else { 660.0 };
            let val = (16_384.0 * (2.0 * std::f64::consts::PI * freq * t).sin())
                .round()
                .clamp(-32_768.0, 32_767.0) as i16;
            out.extend_from_slice(&val.to_le_bytes());
        }
    }
    out
}

#[must_use]
pub fn generate_test_pcm_f32le(
    frame_idx: u32,
    frame_samples: u32,
    channels: u32,
    rate: u32,
) -> Vec<u8> {
    let mut out = Vec::with_capacity((frame_samples as usize) * (channels as usize) * 4);
    let base_sample = u64::from(frame_idx) * u64::from(frame_samples);
    let rate_f = f64::from(rate);
    for i in 0..frame_samples {
        let t = (base_sample + u64::from(i)) as f64 / rate_f;
        for ch in 0..channels {
            let freq = if ch % 2 == 0 { 440.0 } else { 880.0 };
            let val = (0.5 * (2.0 * std::f64::consts::PI * freq * t).sin()) as f32;
            out.extend_from_slice(&val.to_le_bytes());
        }
    }
    out
}

#[must_use]
pub fn downmix_f32le_to_mono(data: &[u8], channels: u32) -> Vec<u8> {
    if channels <= 1 {
        return data.to_vec();
    }
    let ch = channels as usize;
    let total_floats = data.len() / 4;
    let frames = total_floats / ch;
    if frames == 0 {
        return Vec::new();
    }
    let inv = 1.0f32 / (channels as f32);
    let mut out = Vec::with_capacity(frames * 4);
    for f in 0..frames {
        let mut sum = 0.0f32;
        for c in 0..ch {
            let off = (f * ch + c) * 4;
            let sample =
                f32::from_le_bytes([data[off], data[off + 1], data[off + 2], data[off + 3]]);
            sum += sample;
        }
        out.extend_from_slice(&(sum * inv).to_le_bytes());
    }
    out
}

pub fn tap_send_packet(
    sock: &mut UnixStream,
    op: u8,
    stream_id: u32,
    payload: &[u8],
) -> io::Result<()> {
    let mut hdr = [0u8; TAP_HEADER_SIZE];
    hdr[0] = op;
    hdr[1..5].copy_from_slice(&stream_id.to_le_bytes());
    hdr[5..9].copy_from_slice(&(payload.len() as u32).to_le_bytes());
    sock.write_all(&hdr)?;
    if !payload.is_empty() {
        sock.write_all(payload)?;
    }
    Ok(())
}

pub fn tap_recv_packet(sock: &mut UnixStream) -> io::Result<Option<(u8, u32, Vec<u8>)>> {
    let Some(raw_hdr) = recv_exact(sock, TAP_HEADER_SIZE)? else {
        return Ok(None);
    };
    let op = raw_hdr[0];
    let stream_id = u32::from_le_bytes([raw_hdr[1], raw_hdr[2], raw_hdr[3], raw_hdr[4]]);
    let payload_len =
        u32::from_le_bytes([raw_hdr[5], raw_hdr[6], raw_hdr[7], raw_hdr[8]]) as usize;
    if payload_len > 64 * 1024 * 1024 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("tap packet payload_len too large: {payload_len}"),
        ));
    }
    let Some(payload) = recv_exact(sock, payload_len)? else {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "unexpected EOF reading tap packet payload",
        ));
    };
    Ok(Some((op, stream_id, payload)))
}

/// Receive a `<BII` tap packet while preserving partial reads across
/// `WouldBlock`/`TimedOut`. Only returns `Err(TimedOut)` before any byte of the
/// header has arrived; once a header begins or has been parsed, continues reading
/// until the complete packet arrives or `stop` is requested.
pub fn tap_recv_packet_interruptible<R: Read>(
    reader: &mut R,
    stop: &AtomicBool,
) -> io::Result<Option<(u8, u32, Vec<u8>)>> {
    let Some(raw_hdr) = recv_exact_interruptible(reader, TAP_HEADER_SIZE, stop)? else {
        return Ok(None);
    };
    let op = raw_hdr[0];
    let stream_id = u32::from_le_bytes([raw_hdr[1], raw_hdr[2], raw_hdr[3], raw_hdr[4]]);
    let payload_len =
        u32::from_le_bytes([raw_hdr[5], raw_hdr[6], raw_hdr[7], raw_hdr[8]]) as usize;
    if payload_len > 64 * 1024 * 1024 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("tap packet payload_len too large: {payload_len}"),
        ));
    }
    if payload_len == 0 {
        return Ok(Some((op, stream_id, Vec::new())));
    }
    let mut payload = vec![0u8; payload_len];
    let mut got = 0usize;
    while got < payload_len {
        if stop.load(Ordering::SeqCst) || signal_stop_requested() {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "stop requested while reading tap packet payload",
            ));
        }
        match reader.read(&mut payload[got..]) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    format!("unexpected EOF reading tap packet payload ({got}/{payload_len})"),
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
                continue;
            }
            Err(e) => return Err(e),
        }
    }
    Ok(Some((op, stream_id, payload)))
}

pub fn unpack_tap_open_payload(payload: &[u8]) -> Result<(u32, u32), String> {
    if payload.len() != TAP_OPEN_PAYLOAD_SIZE {
        return Err(format!("OPEN payload size {} != 8", payload.len()));
    }
    let rate = u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]);
    let ch = u32::from_le_bytes([payload[4], payload[5], payload[6], payload[7]]);
    Ok((rate, ch))
}

fn pack_tap_open_payload(rate: u32, channels: u32) -> [u8; TAP_OPEN_PAYLOAD_SIZE] {
    let mut buf = [0u8; TAP_OPEN_PAYLOAD_SIZE];
    buf[0..4].copy_from_slice(&rate.to_le_bytes());
    buf[4..8].copy_from_slice(&channels.to_le_bytes());
    buf
}

pub fn run_audio_loopback_sockets(
    playback_sock_path: &Path,
    capture_sock_path: &Path,
    rate: u32,
    channels: u32,
    frame_samples: u32,
    test_frames: u32,
) -> Result<Value, String> {
    let frame_bytes = (frame_samples as usize) * (channels as usize) * 2;
    let (tx_q, rx_q) = mpsc::channel::<Option<Vec<u8>>>();
    let server_errors: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));

    let pb_srv = bind_unix_socket(playback_sock_path).map_err(|e| e.to_string())?;
    let cap_srv = bind_unix_socket(capture_sock_path).map_err(|e| e.to_string())?;

    let err_pb = Arc::clone(&server_errors);
    let t_pb = thread::spawn(move || {
        let res: io::Result<()> = (|| {
            let (mut conn, _) = pb_srv.accept()?;
            conn.set_read_timeout(Some(Duration::from_secs(5)))?;
            while let Some(chunk) = recv_exact(&mut conn, frame_bytes)? {
                let _ = tx_q.send(Some(chunk));
            }
            Ok(())
        })();
        if let Err(e) = res {
            err_pb
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .push(format!("playback_server: {e}"));
        }
        let _ = tx_q.send(None);
    });

    let err_cap = Arc::clone(&server_errors);
    let t_cap = thread::spawn(move || {
        let res: io::Result<()> = (|| {
            let (mut conn, _) = cap_srv.accept()?;
            conn.set_write_timeout(Some(Duration::from_secs(5)))?;
            while let Ok(Some(item)) = rx_q.recv_timeout(Duration::from_secs(5)) {
                conn.write_all(&item)?;
            }
            Ok(())
        })();
        if let Err(e) = res {
            err_cap
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .push(format!("capture_server: {e}"));
        }
    });

    let t0 = Instant::now();
    let mut tx_buf: Vec<u8> = Vec::with_capacity(frame_bytes * test_frames as usize);
    let mut rx_buf: Vec<u8> = Vec::with_capacity(frame_bytes * test_frames as usize);
    let mut frames_sent: u32 = 0;
    let mut frames_received: u32 = 0;

    let cli_res: Result<(), String> = (|| {
        let mut pb_cli =
            connect_unix_socket(playback_sock_path, Some(Duration::from_secs(5)))
                .map_err(|e| e.to_string())?;
        let mut cap_cli =
            connect_unix_socket(capture_sock_path, Some(Duration::from_secs(5)))
                .map_err(|e| e.to_string())?;
        for idx in 0..test_frames {
            let frame = generate_test_pcm_s16le(idx, frame_samples, channels, rate);
            pb_cli.write_all(&frame).map_err(|e| e.to_string())?;
            tx_buf.extend_from_slice(&frame);
            frames_sent += 1;

            let echoed = recv_exact(&mut cap_cli, frame_bytes)
                .map_err(|e| e.to_string())?
                .ok_or_else(|| format!("capture.sock closed early at frame {idx}"))?;
            rx_buf.extend_from_slice(&echoed);
            frames_received += 1;
        }
        Ok(())
    })();

    let _ = t_pb.join();
    let _ = t_cap.join();
    unlink_socket_safe(playback_sock_path);
    unlink_socket_safe(capture_sock_path);

    cli_res?;
    let errs = server_errors.lock().unwrap_or_else(|p| p.into_inner());
    if !errs.is_empty() {
        return Err(errs.join("; "));
    }

    let elapsed_ms = round_digits(t0.elapsed().as_secs_f64() * 1000.0, 3);
    let tx_crc = crc32_ieee(&tx_buf);
    let rx_crc = crc32_ieee(&rx_buf);
    let (tx_rms, tx_dbfs) = compute_pcm_rms_s16le(&tx_buf);
    let (rx_rms, rx_dbfs) = compute_pcm_rms_s16le(&rx_buf);

    Ok(json!({
        "frames_requested": test_frames,
        "frames_sent": frames_sent,
        "frames_received": frames_received,
        "frame_bytes": frame_bytes,
        "bytes_sent": tx_buf.len(),
        "bytes_received": rx_buf.len(),
        "byte_exact": tx_buf == rx_buf,
        "tx_crc32": format!("0x{tx_crc:08x}"),
        "rx_crc32": format!("0x{rx_crc:08x}"),
        "crc32_match": tx_crc == rx_crc,
        "tx_rms": tx_rms,
        "rx_rms": rx_rms,
        "tx_dbfs": tx_dbfs,
        "rx_dbfs": rx_dbfs,
        "elapsed_ms": elapsed_ms,
    }))
}

#[derive(Default)]
struct TapLoopbackSrvStats {
    open_rate: u32,
    open_channels: u32,
    data_frames_received: u32,
    data_bytes_received: usize,
    mic_frames_sent: u32,
    mic_bytes_sent: usize,
    closed: bool,
    errors: Vec<String>,
}

pub fn run_tap_loopback_roundtrip(
    tap_sock_path: &Path,
    rate: u32,
    channels: u32,
    frame_samples: u32,
    test_frames: u32,
) -> Result<Value, String> {
    let srv = bind_unix_socket(tap_sock_path).map_err(|e| e.to_string())?;
    let stats = Arc::new(Mutex::new(TapLoopbackSrvStats::default()));
    let stats_srv = Arc::clone(&stats);

    let t_srv = thread::spawn(move || {
        let res: Result<(), String> = (|| {
            let (mut conn, _) = srv.accept().map_err(|e| e.to_string())?;
            conn.set_read_timeout(Some(Duration::from_secs(5)))
                .map_err(|e| e.to_string())?;
            conn.set_write_timeout(Some(Duration::from_secs(5)))
                .map_err(|e| e.to_string())?;
            let mut stream_channels = channels;
            while let Some((op, stream_id, payload)) =
                tap_recv_packet(&mut conn).map_err(|e| e.to_string())?
            {
                match op {
                    TAP_OP_OPEN => {
                        let (s_rate, s_ch) = unpack_tap_open_payload(&payload)?;
                        stream_channels = s_ch.max(1);
                        let mut st = stats_srv.lock().unwrap_or_else(|p| p.into_inner());
                        st.open_rate = s_rate;
                        st.open_channels = s_ch;
                    }
                    TAP_OP_DATA => {
                        let mono = downmix_f32le_to_mono(&payload, stream_channels);
                        tap_send_packet(&mut conn, TAP_OP_MIC_DATA, stream_id, &mono)
                            .map_err(|e| e.to_string())?;
                        let send_mic_off = {
                            let mut st = stats_srv.lock().unwrap_or_else(|p| p.into_inner());
                            st.data_frames_received += 1;
                            st.data_bytes_received += payload.len();
                            st.mic_frames_sent += 1;
                            st.mic_bytes_sent += mono.len();
                            st.mic_frames_sent == test_frames
                        };
                        if send_mic_off {
                            tap_send_packet(&mut conn, TAP_OP_MIC_OFF, 0, &[])
                                .map_err(|e| e.to_string())?;
                        }
                    }
                    TAP_OP_CLOSE => {
                        stats_srv.lock().unwrap_or_else(|p| p.into_inner()).closed = true;
                        break;
                    }
                    _ => {}
                }
            }
            Ok(())
        })();
        if let Err(e) = res {
            stats_srv
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .errors
                .push(e);
        }
    });

    let t0 = Instant::now();
    let mut client_ops: Vec<String> = Vec::new();
    let mut tx_data_buf: Vec<u8> = Vec::new();
    let mut expected_mic_buf: Vec<u8> = Vec::new();
    let mut rx_mic_buf: Vec<u8> = Vec::new();
    let mut got_mic_off = false;

    let cli_res: Result<(), String> = (|| {
        let mut cli =
            connect_unix_socket(tap_sock_path, Some(Duration::from_secs(5)))
                .map_err(|e| e.to_string())?;
        // 1. OPEN
        tap_send_packet(&mut cli, TAP_OP_OPEN, 1, &pack_tap_open_payload(rate, channels))
            .map_err(|e| e.to_string())?;
        client_ops.push("OPEN".to_string());

        // 2. DATA -> MIC_DATA
        for idx in 0..test_frames {
            let pcm = generate_test_pcm_f32le(idx, frame_samples, channels, rate);
            let expected_mic = downmix_f32le_to_mono(&pcm, channels);
            tap_send_packet(&mut cli, TAP_OP_DATA, 1, &pcm).map_err(|e| e.to_string())?;
            client_ops.push("DATA".to_string());
            tx_data_buf.extend_from_slice(&pcm);
            expected_mic_buf.extend_from_slice(&expected_mic);

            let (r_op, _r_sid, r_payload) = tap_recv_packet(&mut cli)
                .map_err(|e| e.to_string())?
                .ok_or_else(|| format!("tap socket closed waiting for MIC_DATA #{idx}"))?;
            if r_op != TAP_OP_MIC_DATA {
                return Err(format!("expected MIC_DATA (4), got op={r_op}"));
            }
            client_ops.push("MIC_DATA".to_string());
            rx_mic_buf.extend_from_slice(&r_payload);
        }

        // 3. MIC_OFF
        let pkt = tap_recv_packet(&mut cli).map_err(|e| e.to_string())?;
        match pkt {
            Some((TAP_OP_MIC_OFF, _, _)) => {
                client_ops.push("MIC_OFF".to_string());
                got_mic_off = true;
            }
            other => return Err(format!("expected MIC_OFF (5), got {other:?}")),
        }

        // 4. CLOSE
        tap_send_packet(&mut cli, TAP_OP_CLOSE, 1, &[]).map_err(|e| e.to_string())?;
        client_ops.push("CLOSE".to_string());
        Ok(())
    })();

    let _ = t_srv.join();
    unlink_socket_safe(tap_sock_path);

    cli_res?;
    let st = stats.lock().unwrap_or_else(|p| p.into_inner());
    if !st.errors.is_empty() {
        return Err(st.errors.join("; "));
    }

    let elapsed_ms = round_digits(t0.elapsed().as_secs_f64() * 1000.0, 3);
    let data_crc = crc32_ieee(&tx_data_buf);
    let exp_mic_crc = crc32_ieee(&expected_mic_buf);
    let rx_mic_crc = crc32_ieee(&rx_mic_buf);
    let (data_rms, data_dbfs) = compute_pcm_rms_f32le(&tx_data_buf);
    let (mic_rms, mic_dbfs) = compute_pcm_rms_f32le(&rx_mic_buf);

    let mut phases: Vec<String> = Vec::new();
    for op_name in &client_ops {
        if phases.last() != Some(op_name) {
            phases.push(op_name.clone());
        }
    }

    let round_trip_ok = rx_mic_buf == expected_mic_buf
        && rx_mic_crc == exp_mic_crc
        && got_mic_off
        && st.closed
        && st.data_frames_received == test_frames;

    Ok(json!({
        "protocol": "<BII",
        "header_bytes": TAP_HEADER_SIZE,
        "tap_sock": expand_and_abs(&tap_sock_path.to_string_lossy()).to_string_lossy(),
        "open_rate": st.open_rate,
        "open_channels": st.open_channels,
        "frames_sent": test_frames,
        "data_frames_received": st.data_frames_received,
        "mic_frames_received": st.mic_frames_sent,
        "data_bytes": tx_data_buf.len(),
        "mic_bytes": rx_mic_buf.len(),
        "data_crc32": format!("0x{data_crc:08x}"),
        "expected_mic_crc32": format!("0x{exp_mic_crc:08x}"),
        "mic_crc32": format!("0x{rx_mic_crc:08x}"),
        "mic_byte_exact": rx_mic_buf == expected_mic_buf,
        "mic_crc32_match": rx_mic_crc == exp_mic_crc,
        "data_rms": data_rms,
        "data_dbfs": data_dbfs,
        "mic_rms": mic_rms,
        "mic_dbfs": mic_dbfs,
        "got_mic_off": got_mic_off,
        "closed": st.closed,
        "ops_phases": phases,
        "elapsed_ms": elapsed_ms,
        "round_trip_ok": round_trip_ok,
    }))
}

pub fn serve_tap_loopback(
    tap_sock_path: &Path,
    once: bool,
    mic_frames: u32,
    state_file: Option<&Path>,
    props: &AudioPipewireProps,
) -> Result<Value, String> {
    let abs_sock = expand_and_abs(&tap_sock_path.to_string_lossy());
    let srv = bind_unix_socket(&abs_sock).map_err(|e| e.to_string())?;
    install_signal_handlers();
    let stop = Arc::new(AtomicBool::new(false));

    write_state_file(
        state_file,
        &json!({
            "schema": AUDIO_BRIDGE_SCHEMA,
            "pid": std::process::id(),
            "backend": "loopback-tap",
            "app": props.app,
            "application_name": props.application_name,
            "tap_sock": abs_sock.to_string_lossy(),
            "started_at": unix_timestamp_f64(),
        }),
    );

    let ready = json!({
        "ok": true,
        "schema": AUDIO_BRIDGE_SCHEMA,
        "event": "ready",
        "mode": "serve-tap",
        "backend": "loopback",
        "tap_sock": abs_sock.to_string_lossy(),
        "protocol": "<BII",
    });
    println!(
        "{}",
        serde_json::to_string(&ready).expect("serializable JSON")
    );
    let _ = io::stdout().flush();

    let mut sessions: u64 = 0;
    let mut total_data_frames: u64 = 0;
    let mut total_mic_frames: u64 = 0;
    let mut total_data_bytes: usize = 0;
    let mut total_mic_bytes: usize = 0;
    let mut last_ops: Vec<String> = Vec::new();

    let loop_res: Result<(), String> = (|| {
        while !signal_stop_requested() {
            let Some(mut conn) =
                accept_with_stop(&srv, &stop, Duration::from_millis(25)).map_err(|e| e.to_string())?
            else {
                break;
            };
            sessions += 1;
            let mut session_ops: Vec<String> = Vec::new();
            let mut stream_channels: u32 = 2;
            let mut mic_sent_this_session: u32 = 0;
            let mut mic_off_sent = false;
            let _ = conn.set_read_timeout(Some(Duration::from_secs(5)));
            let _ = conn.set_write_timeout(Some(Duration::from_secs(5)));

            while !signal_stop_requested() {
                let pkt = match tap_recv_packet(&mut conn) {
                    Ok(Some(p)) => p,
                    Ok(None) | Err(_) => break,
                };
                let (op, stream_id, payload) = pkt;
                session_ops.push(tap_op_name(op));
                match op {
                    TAP_OP_OPEN => {
                        if let Ok((_s_rate, s_ch)) = unpack_tap_open_payload(&payload) {
                            stream_channels = s_ch.max(1);
                        }
                    }
                    TAP_OP_DATA => {
                        total_data_frames += 1;
                        total_data_bytes += payload.len();
                        if !mic_off_sent {
                            let mono = downmix_f32le_to_mono(&payload, stream_channels);
                            if tap_send_packet(&mut conn, TAP_OP_MIC_DATA, stream_id, &mono)
                                .is_err()
                            {
                                break;
                            }
                            session_ops.push("MIC_DATA".to_string());
                            total_mic_frames += 1;
                            total_mic_bytes += mono.len();
                            mic_sent_this_session += 1;
                            if mic_frames > 0 && mic_sent_this_session >= mic_frames {
                                if tap_send_packet(&mut conn, TAP_OP_MIC_OFF, 0, &[]).is_err() {
                                    break;
                                }
                                session_ops.push("MIC_OFF".to_string());
                                mic_off_sent = true;
                            }
                        }
                    }
                    TAP_OP_CLOSE => {
                        if !mic_off_sent {
                            let _ = tap_send_packet(&mut conn, TAP_OP_MIC_OFF, 0, &[]);
                            session_ops.push("MIC_OFF".to_string());
                        }
                        break;
                    }
                    _ => {}
                }
            }
            last_ops = session_ops;
            if once {
                break;
            }
        }
        Ok(())
    })();

    drop(srv);
    unlink_socket_safe(&abs_sock);
    remove_state_file(state_file);

    loop_res?;

    Ok(json!({
        "ok": true,
        "schema": AUDIO_BRIDGE_SCHEMA,
        "version": VERSION,
        "mode": "serve-tap",
        "backend": "loopback",
        "tap_sock": abs_sock.to_string_lossy(),
        "sessions": sessions,
        "data_frames": total_data_frames,
        "mic_frames": total_mic_frames,
        "data_bytes": total_data_bytes,
        "mic_bytes": total_mic_bytes,
        "last_session_ops": last_ops,
    }))
}

pub struct AudioBridgeArgs {
    pub app: String,
    pub bundle_id: Option<String>,
    pub media_role: String,
    pub rate: u32,
    pub channels: u32,
    pub format: String,
    pub frame_samples: u32,
    pub backend: String,
    pub loopback_test: bool,
    pub test_frames: u32,
    pub runtime_dir: Option<String>,
    pub playback_sock: Option<String>,
    pub capture_sock: Option<String>,
    pub tap_sock: Option<String>,
    pub serve_tap: bool,
    pub once: bool,
    pub mic_frames: u32,
    pub state_file: Option<String>,
    pub dry_run: bool,
    pub emit_json: bool,
}

pub fn cmd_audio_bridge(args: &AudioBridgeArgs) -> Result<i32, String> {
    let rt: PathBuf = args
        .runtime_dir
        .as_deref()
        .map(expand_and_abs)
        .unwrap_or_else(default_runtime_dir);
    let props = build_audio_pipewire_props(
        &args.app,
        args.bundle_id.as_deref(),
        &args.media_role,
    );
    let cmd_plan = build_pipewire_audio_commands(
        args.rate,
        args.channels,
        &args.format,
        &props,
        None,
    );

    let mut backend = if args.loopback_test {
        "loopback".to_string()
    } else {
        args.backend.clone()
    };
    let auto_fallback_loopback = if backend == "auto" {
        let audio_probe = probe_audio(args.runtime_dir.as_deref());
        let has_audio = audio_probe["backend"].as_str().unwrap_or("none") != "none";
        if has_audio && cmd_plan.binary_found {
            backend = "pipewire".to_string();
            false
        } else {
            backend = "loopback".to_string();
            true
        }
    } else {
        false
    };

    let mut pb_sock = args
        .playback_sock
        .as_deref()
        .map(expand_and_abs)
        .unwrap_or_else(|| rt.join("onix-ios-audio-playback.sock"));
    let mut cap_sock = args
        .capture_sock
        .as_deref()
        .map(expand_and_abs)
        .unwrap_or_else(|| rt.join("onix-ios-audio-capture.sock"));
    let tap_sock = args.tap_sock.as_deref().map(expand_and_abs);
    let state_file = args
        .state_file
        .as_deref()
        .map(expand_and_abs)
        .unwrap_or_else(|| rt.join("onix-ios-audio-bridge.json"));

    if args.dry_run {
        let sample_bytes = if args.format.contains("f32") { 4u32 } else { 2u32 };
        let doc = json!({
            "ok": true,
            "schema": AUDIO_BRIDGE_SCHEMA,
            "version": VERSION,
            "dry_run": true,
            "backend": backend,
            "app": props.app,
            "application_name": props.application_name,
            "application_id": props.application_id,
            "media_role": props.media_role,
            "format": {
                "rate": args.rate,
                "channels": args.channels,
                "sample_format": args.format,
                "frame_samples": args.frame_samples,
                "frame_bytes": args.frame_samples * args.channels * sample_bytes,
            },
            "pipewire_props": props.pipewire_props,
            "pulse_prop": props.pulse_prop,
            "pw_cat_props": props.pw_cat_props,
            "tool": cmd_plan.tool,
            "binary_found": cmd_plan.binary_found,
            "playback_cmd": cmd_plan.playback_cmd,
            "capture_cmd": cmd_plan.capture_cmd,
            "sockets": {
                "playback": pb_sock.to_string_lossy(),
                "capture": cap_sock.to_string_lossy(),
                "tap": tap_sock.as_ref().map(|p| p.to_string_lossy().into_owned()),
            },
            "tap_protocol": {
                "header": "<BII",
                "header_bytes": TAP_HEADER_SIZE,
                "ops": {
                    "OPEN": TAP_OP_OPEN,
                    "DATA": TAP_OP_DATA,
                    "CLOSE": TAP_OP_CLOSE,
                    "MIC_DATA": TAP_OP_MIC_DATA,
                    "MIC_OFF": TAP_OP_MIC_OFF,
                },
            },
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&doc).expect("serializable JSON")
        );
        return Ok(0);
    }

    if backend == "loopback" {
        if args.serve_tap {
            let Some(ref tpath) = tap_sock else {
                eprintln!(
                    "onix-ios-hw-bridge audio-bridge: --serve-tap requires --tap-sock <PATH>"
                );
                return Ok(2);
            };
            let res = serve_tap_loopback(
                tpath,
                args.once,
                args.mic_frames,
                Some(&state_file),
                &props,
            )?;
            println!(
                "{}",
                serde_json::to_string_pretty(&res).expect("serializable JSON")
            );
            return Ok(0);
        }

        if let Some(ref tpath) = tap_sock {
            if auto_fallback_loopback
                && !args.loopback_test
                && !args.serve_tap
                && is_unix_socket(tpath)
            {
                eprintln!(
                    "PipeWire unavailable; leaving existing tap socket untouched ({})",
                    tpath.display()
                );
                return Ok(0);
            }
            let tap_res = run_tap_loopback_roundtrip(
                tpath,
                args.rate,
                args.channels,
                args.frame_samples,
                args.test_frames,
            )?;
            let ok = tap_res["round_trip_ok"].as_bool().unwrap_or(false);
            let out_doc = json!({
                "ok": ok,
                "schema": AUDIO_BRIDGE_SCHEMA,
                "version": VERSION,
                "mode": "loopback-tap",
                "backend": "loopback",
                "app": props.app,
                "application_name": props.application_name,
                "media_role": props.media_role,
                "pipewire_props": props.pipewire_props,
                "pulse_prop": props.pulse_prop,
                "tap_loopback": tap_res,
            });
            println!(
                "{}",
                serde_json::to_string_pretty(&out_doc).expect("serializable JSON")
            );
            return Ok(if ok { 0 } else { 1 });
        }

        let temp_dir = if args.playback_sock.is_none()
            && args.capture_sock.is_none()
            && args.runtime_dir.is_none()
        {
            let td = make_temp_dir("onix-audio-lb-").map_err(|e| e.to_string())?;
            pb_sock = td.join("playback.sock");
            cap_sock = td.join("capture.sock");
            Some(td)
        } else {
            None
        };

        let lb_res = run_audio_loopback_sockets(
            &pb_sock,
            &cap_sock,
            args.rate,
            args.channels,
            args.frame_samples,
            args.test_frames,
        );
        if let Some(td) = temp_dir {
            let _ = fs::remove_dir_all(td);
        }
        let lb_res = lb_res?;
        let ok = lb_res["byte_exact"].as_bool().unwrap_or(false)
            && lb_res["crc32_match"].as_bool().unwrap_or(false)
            && lb_res["frames_received"].as_u64().unwrap_or(0) == u64::from(args.test_frames);
        let out_doc = json!({
            "ok": ok,
            "schema": AUDIO_BRIDGE_SCHEMA,
            "version": VERSION,
            "mode": "loopback",
            "backend": "loopback",
            "app": props.app,
            "application_name": props.application_name,
            "media_role": props.media_role,
            "format": {
                "rate": args.rate,
                "channels": args.channels,
                "sample_format": args.format,
                "frame_samples": args.frame_samples,
                "frame_bytes": lb_res["frame_bytes"],
            },
            "pipewire_props": props.pipewire_props,
            "pulse_prop": props.pulse_prop,
            "sockets": {
                "playback": pb_sock.to_string_lossy(),
                "capture": cap_sock.to_string_lossy(),
            },
            "loopback": lb_res,
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&out_doc).expect("serializable JSON")
        );
        return Ok(if ok { 0 } else { 1 });
    }

    serve_audio_pipewire(&LivePipewireConfig {
        playback_sock: &pb_sock,
        capture_sock: &cap_sock,
        tap_sock: tap_sock.as_deref(),
        rate: args.rate,
        channels: args.channels,
        sample_format: &args.format,
        frame_samples: args.frame_samples,
        props: &props,
        cmd_plan: &cmd_plan,
        state_file: Some(&state_file),
    })
}
