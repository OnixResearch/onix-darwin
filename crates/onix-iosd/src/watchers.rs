// SPDX-License-Identifier: GPL-3.0-or-later

//! Background watcher loops for `onix-iosd`:
//! frontmost app tracker, XDG portal theme sync, notification log tailing,
//! rich Wayland <-> iOS clipboard bridge, and Share Sheet outbox watcher.

use std::collections::{HashMap, HashSet};
use std::env;
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use serde_json::{Map, json};
use sha2::{Digest, Sha256};

use crate::core::{
    CLIPBOARD_SEEN_IMAGES_MAX, PNG_SIG, is_valid_bundle_id, parse_log_notification_line,
    parse_openurl_frontmost_line,
};
use crate::daemon::{
    OnixIosDaemon, default_runtime_dir, file_ino_and_size, run_command_with_timeout, unix_now_secs,
};

fn sha256_hex(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    let mut out = String::with_capacity(64);
    for b in digest {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn read_tailed_chunk(path: &PathBuf, state: &mut (u64, u64)) -> Option<String> {
    let meta = fs::metadata(path).ok()?;
    let (ino, size) = file_ino_and_size(&meta);
    let (prev_ino, mut prev_off) = *state;
    if ino != prev_ino || size < prev_off {
        prev_off = 0;
    }
    if size <= prev_off {
        return None;
    }
    let mut fh = File::open(path).ok()?;
    fh.seek(SeekFrom::Start(prev_off)).ok()?;
    let mut buf = Vec::new();
    fh.read_to_end(&mut buf).ok()?;
    let new_off = fh.stream_position().unwrap_or(size);
    *state = (ino, new_off);
    Some(String::from_utf8_lossy(&buf).into_owned())
}

pub fn frontmost_loop(daemon: Arc<OnixIosDaemon>) {
    let openurl_path = PathBuf::from(&daemon.dev_dir).join("data/var/log/x86sim-openurl.log");
    let mut log_state = fs::metadata(&openurl_path)
        .map(|m| file_ino_and_size(&m))
        .unwrap_or((0, 0));
    let interval = Duration::from_secs_f64(daemon.cfg.frontmost_interval);

    while !daemon.wait_stop(interval) {
        if let Some(chunk) = read_tailed_chunk(&openurl_path, &mut log_state) {
            for line in chunk.lines() {
                if let Some(bid) = parse_openurl_frontmost_line(line) {
                    let _ = daemon.write_frontmost(&daemon.cfg.dev_slug, &bid, "log");
                }
            }
        }

        let simhid_sock = PathBuf::from(&daemon.dev_dir).join("data/simhid.sock");
        if !simhid_sock.exists() {
            continue;
        }

        let skip_poll = {
            let st = daemon.state.lock().unwrap_or_else(|e| e.into_inner());
            st.frontmost_state
                .get(&daemon.cfg.dev_slug)
                .is_some_and(|cur| {
                    cur.source == "rpc" && (unix_now_secs() - cur.updated_at) < 2.0
                })
        };
        if skip_poll {
            continue;
        }

        if let Ok(out) = daemon.run_x86sim(
            &["--phone", &daemon.cfg.dev_slug, "frontmost"],
            None,
            Duration::from_secs(3),
            None,
        ) && out.status_code == 0
        {
            let text = out.stdout_lossy();
            let out_bid = text.trim().lines().next().unwrap_or("").trim();
            if !out_bid.is_empty() && is_valid_bundle_id(out_bid) {
                let existing_bid = {
                    let st = daemon.state.lock().unwrap_or_else(|e| e.into_inner());
                    st.frontmost_state
                        .get(&daemon.cfg.dev_slug)
                        .map(|e| e.bundle_id.clone())
                };
                if existing_bid.as_deref() != Some(out_bid) {
                    let _ = daemon.write_frontmost(&daemon.cfg.dev_slug, out_bid, "poll");
                }
            }
        }
    }
}

pub fn theme_loop(daemon: Arc<OnixIosDaemon>) {
    let interval = Duration::from_secs_f64(daemon.cfg.theme_interval);
    while !daemon.wait_stop(interval) {
        let mut req = Map::new();
        req.insert("theme".to_string(), json!("auto"));
        let _ = daemon.cmd_sync_theme(&req);
    }
}

pub fn notification_tail_loop(daemon: Arc<OnixIosDaemon>) {
    let log_dir = PathBuf::from(&daemon.dev_dir).join("data/var/log");
    let notif_path = log_dir.join("x86sim-notifications.jsonl");
    let openurl_path = log_dir.join("x86sim-openurl.log");

    let mut states: HashMap<PathBuf, (u64, u64)> = HashMap::new();
    for p in [&notif_path, &openurl_path] {
        let init = fs::metadata(p)
            .map(|m| file_ino_and_size(&m))
            .unwrap_or((0, 0));
        states.insert(p.clone(), init);
    }

    let interval = Duration::from_secs_f64(daemon.cfg.notify_interval);
    while !daemon.wait_stop(interval) {
        for (path, kind) in [(&notif_path, "jsonl"), (&openurl_path, "openurl")] {
            let entry = states.entry(path.clone()).or_insert((0, 0));
            if let Some(chunk) = read_tailed_chunk(path, entry) {
                for line in chunk.lines() {
                    if let Some((app, title, body)) = parse_log_notification_line(kind, line) {
                        let _ = daemon.dispatch_notification(&app, &title, &body, None);
                    }
                }
            }
        }
    }
}

pub fn outbox_loop(daemon: Arc<OnixIosDaemon>) {
    let interval = Duration::from_secs_f64(daemon.cfg.outbox_interval);
    while !daemon.wait_stop(interval) {
        let _ = daemon.cmd_scan_outbox(None);
    }
}

fn read_wayland_text(wl_paste_bin: &str) -> Option<Vec<u8>> {
    for mime in ["text/plain;charset=utf-8", "text/plain"] {
        let args = vec![
            "--no-newline".to_string(),
            "--type".to_string(),
            mime.to_string(),
        ];
        match run_command_with_timeout(wl_paste_bin, &args, None, None, Duration::from_secs(2)) {
            Ok(out) if out.status_code == 0 => return Some(out.stdout),
            Ok(_) => {}
            Err(_) => return None,
        }
    }
    None
}

static ACTIVE_WL_COPY: OnceLock<Mutex<Option<Child>>> = OnceLock::new();

pub fn write_wayland_text(wl_copy_bin: &str, data: &[u8]) -> bool {
    let slot = ACTIVE_WL_COPY.get_or_init(|| Mutex::new(None));
    if let Some(mut prev) = slot.lock().unwrap_or_else(|e| e.into_inner()).take()
        && prev.try_wait().ok().flatten().is_none()
    {
        let _ = prev.kill();
        let _ = prev.wait();
    }

    let mut cmd = Command::new(wl_copy_bin);
    cmd.args(["--type", "text/plain;charset=utf-8"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    let Ok(mut child) = cmd.spawn() else {
        return false;
    };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(data);
        let _ = stdin.flush();
    }
    // Reap immediately if it exited synchronously; otherwise hold at most one active
    // `wl-copy` selection owner instead of leaking an unbounded thread per write.
    if child.try_wait().ok().flatten().is_none() {
        let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
        *guard = Some(child);
    }
    true
}

fn read_wayland_png(wl_paste_bin: &str) -> Option<Vec<u8>> {
    let lt_args = vec!["--list-types".to_string()];
    let lt = run_command_with_timeout(wl_paste_bin, &lt_args, None, None, Duration::from_secs(2))
        .ok()?;
    if lt.status_code != 0 {
        return None;
    }
    let text = lt.stdout_lossy();
    let has_png = text.lines().any(|ln| ln.trim() == "image/png");
    if !has_png {
        return None;
    }
    let img_args = vec!["--type".to_string(), "image/png".to_string()];
    let r = run_command_with_timeout(wl_paste_bin, &img_args, None, None, Duration::from_secs(3))
        .ok()?;
    if r.status_code == 0 && r.stdout.starts_with(PNG_SIG) {
        Some(r.stdout)
    } else {
        None
    }
}

fn read_ios_text(daemon: &OnixIosDaemon) -> Option<Vec<u8>> {
    let r = daemon
        .run_x86sim(
            &["--phone", &daemon.cfg.dev_slug, "pbpaste"],
            None,
            Duration::from_secs(5),
            None,
        )
        .ok()?;
    if r.status_code == 0 {
        Some(r.stdout)
    } else {
        None
    }
}

fn write_ios_text(daemon: &OnixIosDaemon, data: &[u8]) -> bool {
    daemon
        .run_x86sim(
            &["--phone", &daemon.cfg.dev_slug, "pbcopy"],
            Some(data),
            Duration::from_secs(5),
            None,
        )
        .is_ok_and(|r| r.status_code == 0)
}

fn send_ios_png(daemon: &OnixIosDaemon, png_bytes: &[u8], sha_hex: &str) -> bool {
    let stage_dir = PathBuf::from(default_runtime_dir()).join("onix-iosd-clip");
    if fs::create_dir_all(&stage_dir).is_err() {
        return false;
    }
    let prefix = &sha_hex[..sha_hex.len().min(16)];
    let staged = stage_dir.join(format!("clip-{prefix}.png"));
    let staged_str = staged.to_string_lossy().into_owned();
    let ok = if fs::write(&staged, png_bytes).is_ok() {
        daemon
            .run_x86sim(
                &["--phone", &daemon.cfg.dev_slug, "addmedia", &staged_str],
                None,
                Duration::from_secs(10),
                None,
            )
            .is_ok_and(|r| r.status_code == 0)
    } else {
        false
    };
    let _ = fs::remove_file(&staged);
    ok
}

pub fn clipboard_loop(daemon: Arc<OnixIosDaemon>) {
    if env::var("WAYLAND_DISPLAY").ok().is_none_or(|v| v.is_empty()) {
        return;
    }
    let w0 = read_wayland_text(&daemon.cfg.wl_paste_bin);
    let i0 = read_ios_text(&daemon);
    let mut last_w = w0.as_deref().map(sha256_hex);
    let mut last_i = i0.as_deref().map(sha256_hex);
    let mut seen_images: HashSet<String> = HashSet::new();
    if let Some(img0) = read_wayland_png(&daemon.cfg.wl_paste_bin) {
        seen_images.insert(sha256_hex(&img0));
    }

    let interval = Duration::from_secs_f64(daemon.cfg.clipboard_interval);
    while !daemon.wait_stop(interval) {
        if let Some(w) = read_wayland_text(&daemon.cfg.wl_paste_bin) {
            let w_sha = sha256_hex(&w);
            if last_w.as_deref() != Some(w_sha.as_str())
                && last_i.as_deref() != Some(w_sha.as_str())
                && write_ios_text(&daemon, &w)
            {
                last_w = Some(w_sha.clone());
                last_i = Some(w_sha);
                let mut st = daemon.state.lock().unwrap_or_else(|e| e.into_inner());
                st.stats.clipboard_text_syncs += 1;
                continue;
            }
            last_w = Some(w_sha);
        }

        if let Some(i) = read_ios_text(&daemon) {
            let i_sha = sha256_hex(&i);
            if last_i.as_deref() != Some(i_sha.as_str())
                && last_w.as_deref() != Some(i_sha.as_str())
            {
                if write_wayland_text(&daemon.cfg.wl_copy_bin, &i) {
                    last_i = Some(i_sha.clone());
                    last_w = Some(i_sha);
                    let mut st = daemon.state.lock().unwrap_or_else(|e| e.into_inner());
                    st.stats.clipboard_text_syncs += 1;
                }
            } else {
                last_i = Some(i_sha);
            }
        }

        if let Some(img) = read_wayland_png(&daemon.cfg.wl_paste_bin) {
            let img_sha = sha256_hex(&img);
            if !seen_images.contains(&img_sha) && send_ios_png(&daemon, &img, &img_sha) {
                seen_images.insert(img_sha.clone());
                if seen_images.len() > CLIPBOARD_SEEN_IMAGES_MAX {
                    seen_images.clear();
                    seen_images.insert(img_sha);
                }
                let mut st = daemon.state.lock().unwrap_or_else(|e| e.into_inner());
                st.stats.clipboard_image_syncs += 1;
            }
        }
    }
}
