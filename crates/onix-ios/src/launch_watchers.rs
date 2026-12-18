// SPDX-License-Identifier: Apache-2.0

//! Readiness polling, frontmost state IPC, bidirectional Wayland <-> iOS clipboard sync,
//! and kiosk foreground watcher threads for `x86sim`.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::os::unix::fs::MetadataExt;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use sha2::{Digest, Sha256};

use crate::common::{sfbr_ring_seq, write_frontmost_atomic, ExitError};
use crate::config::is_nonempty_file;
use crate::launch_args::LaunchState;

pub(crate) fn request_frontmost(dev_dir: &str, frontmost_req: &str, pid: &str) {
    let tmp_dir = format!("{dev_dir}/data/tmp");
    if !Path::new(&tmp_dir).is_dir() {
        return;
    }
    let stage = format!("{frontmost_req}.new.{}", std::process::id());
    let body = if pid.is_empty() {
        String::new()
    } else {
        format!("{pid}\n")
    };
    if fs::write(&stage, body).is_err() {
        return;
    }
    if fs::rename(&stage, frontmost_req).is_err() {
        let _ = fs::remove_file(&stage);
    }
}

pub(crate) fn read_frontmost_state(frontmost_file: &str, pid: &str) -> (String, String) {
    let mut line1 = String::new();
    let mut scenes = String::new();
    let Ok(content) = fs::read_to_string(frontmost_file) else {
        return (line1, scenes);
    };
    let pid_prefix = format!("pid {pid} ");
    for (idx, raw) in content.lines().enumerate() {
        let line = raw.trim_end_matches('\r');
        if idx == 0 {
            if line != "?" {
                line1 = line.to_string();
            }
            continue;
        }
        if !pid.is_empty() && line.starts_with(&pid_prefix) {
            let parts: Vec<&str> = line.split_whitespace().collect();
            if parts.len() >= 5 {
                scenes = parts[4].to_string();
            }
        }
    }
    (line1, scenes)
}

pub(crate) fn wait_for_device_ready(
    x86sim_bin: &str,
    state: &LaunchState,
    child_env: &BTreeMap<String, String>,
    already_running: bool,
    boot_start_epoch: i64,
) {
    if state.wait_home_visual {
        eprintln!(
            "onix-ios: waiting up to {}s for {} Home Screen (visual)...",
            state.wait_secs, state.dev_slug
        );
        let _ = Command::new(x86sim_bin)
            .args([
                "x86sim",
                "--phone",
                &state.dev_slug,
                "wait",
                "home",
                &state.wait_secs.to_string(),
            ])
            .envs(child_env)
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .status();
        return;
    }

    eprintln!(
        "onix-ios: waiting up to {}s for {} readiness (openurl + simfb ring)...",
        state.wait_secs, state.dev_slug
    );
    let openurl_log = format!("{}/data/var/log/x86sim-openurl.log", state.dev_dir);
    let max_ticks = (state.wait_secs * 2).max(1);

    for _ in 0..max_ticks {
        let live_ring = if is_nonempty_file(Path::new(&state.ring_path)) {
            Some(state.ring_path.as_str())
        } else if is_nonempty_file(Path::new(&state.shm_ring)) {
            Some(state.shm_ring.as_str())
        } else {
            None
        };

        if let Some(ring) = live_ring
            && let Ok(log_text) = fs::read_to_string(&openurl_log)
            && log_text.contains("openurl: ready")
        {
            let log_fresh = if already_running {
                true
            } else {
                fs::metadata(&openurl_log)
                    .map(|m| m.mtime() >= boot_start_epoch - 1)
                    .unwrap_or(false)
            };
            if log_fresh {
                let ps_ok = match Command::new(x86sim_bin)
                    .args(["x86sim", "--phone", &state.dev_slug, "ps"])
                    .envs(child_env)
                    .output()
                {
                    Ok(out) if out.status.success() => {
                        let stdout = String::from_utf8_lossy(&out.stdout);
                        stdout.trim().is_empty()
                            || (stdout.contains("SpringBoard") && stdout.contains("openurl"))
                    }
                    _ => false,
                };
                if ps_ok {
                    let seq = sfbr_ring_seq(Path::new(ring));
                    if seq > 0 {
                        thread::sleep(Duration::from_secs(1));
                        eprintln!(
                            "onix-ios: {} ready (openurl ready, ring seq={seq}).",
                            state.dev_slug
                        );
                        return;
                    }
                    thread::sleep(Duration::from_secs(1));
                    let seq2 = sfbr_ring_seq(Path::new(ring));
                    let list_ok = seq2 > 0
                        || Command::new(x86sim_bin)
                            .args([
                                "x86sim",
                                "--phone",
                                &state.dev_slug,
                                "listapps",
                                "--json",
                            ])
                            .envs(child_env)
                            .stdout(Stdio::null())
                            .stderr(Stdio::null())
                            .status()
                            .map(|s| s.success())
                            .unwrap_or(false);
                    if list_ok {
                        eprintln!(
                            "onix-ios: {} ready (openurl ready, settled).",
                            state.dev_slug
                        );
                        return;
                    }
                }
            }
        }
        thread::sleep(Duration::from_millis(500));
    }
    eprintln!(
        "onix-ios: readiness wait reached {}s for {}; continuing.",
        state.wait_secs, state.dev_slug
    );
}

pub(crate) fn wait_for_ring(ring_path: &str, shm_ring: &str) -> Result<String, ExitError> {
    for _ in 0..150 {
        if is_nonempty_file(Path::new(ring_path)) {
            return Ok(ring_path.to_string());
        }
        if is_nonempty_file(Path::new(shm_ring)) {
            return Ok(shm_ring.to_string());
        }
        thread::sleep(Duration::from_millis(200));
    }
    Err(ExitError::new(
        1,
        format!("onix-ios: timed out waiting for simfb ring at {ring_path} (or {shm_ring})"),
    ))
}

fn sha256_bytes(data: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(data);
    h.finalize().into()
}

fn read_wayland_clipboard() -> Option<Vec<u8>> {
    for mime in ["text/plain;charset=utf-8", "text/plain"] {
        if let Ok(out) = Command::new("wl-paste")
            .args(["--no-newline", "--type", mime])
            .output()
            && out.status.success()
        {
            return Some(out.stdout);
        }
    }
    None
}

fn write_wayland_clipboard(data: &[u8]) -> bool {
    let mut cmd = Command::new("wl-copy");
    cmd.args(["--type", "text/plain;charset=utf-8"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let Ok(mut child) = cmd.spawn() else {
        return false;
    };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(data);
    }
    for _ in 0..20 {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) => thread::sleep(Duration::from_millis(10)),
            Err(_) => return false,
        }
    }
    let _ = thread::Builder::new()
        .name("wl-copy-reaper".to_string())
        .spawn(move || {
            let _ = child.wait();
        });
    true
}

fn read_ios_clipboard(x86sim_bin: &str, dev_slug: &str) -> Option<Vec<u8>> {
    Command::new(x86sim_bin)
        .args(["x86sim", "--phone", dev_slug, "pbpaste"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| o.stdout)
}

fn write_ios_clipboard(x86sim_bin: &str, dev_slug: &str, data: &[u8]) -> bool {
    let Ok(mut child) = Command::new(x86sim_bin)
        .args(["x86sim", "--phone", dev_slug, "pbcopy"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(data);
    }
    child.wait().map(|s| s.success()).unwrap_or(false)
}

pub(crate) fn spawn_clipboard_sync_thread(
    x86sim_bin: String,
    dev_slug: String,
    stop: Arc<AtomicBool>,
) -> JoinHandle<()> {
    thread::spawn(move || {
        let mut last_w = read_wayland_clipboard().map(|d| sha256_bytes(&d));
        let mut last_i = read_ios_clipboard(&x86sim_bin, &dev_slug).map(|d| sha256_bytes(&d));
        while !stop.load(Ordering::SeqCst) {
            for _ in 0..15 {
                if stop.load(Ordering::SeqCst) {
                    return;
                }
                thread::sleep(Duration::from_millis(50));
            }
            if let Some(w) = read_wayland_clipboard() {
                let wh = sha256_bytes(&w);
                if Some(wh) != last_w {
                    last_w = Some(wh);
                    if Some(wh) != last_i && write_ios_clipboard(&x86sim_bin, &dev_slug, &w) {
                        last_i = Some(wh);
                    }
                    continue;
                }
            }
            if let Some(i_data) = read_ios_clipboard(&x86sim_bin, &dev_slug) {
                let ih = sha256_bytes(&i_data);
                if Some(ih) != last_i {
                    last_i = Some(ih);
                    if Some(ih) != last_w && write_wayland_clipboard(&i_data) {
                        last_w = Some(ih);
                    }
                }
            }
        }
    })
}

pub(crate) struct KioskWatcherParams {
    pub x86sim_bin: String,
    pub dev_slug: String,
    pub dev_dir: String,
    pub frontmost_file: String,
    pub frontmost_req: String,
    pub seamless: bool,
    pub seamless_frontmost_file: String,
    pub app_bundle_id: String,
    pub kiosk_mode: String,
    pub initial_darwin_pid: String,
    pub target_pid: libc::pid_t,
    pub stop: Arc<AtomicBool>,
    pub kiosk_closed: Arc<AtomicBool>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct KioskDebounceState {
    pub seen_app: bool,
    pub home_streak: u64,
}

impl KioskDebounceState {
    pub(crate) const SEEN_HOME_THRESHOLD: u64 = 3;
    pub(crate) const UNSEEN_HOME_THRESHOLD: u64 = 20;

    pub(crate) fn step(&mut self, is_front: bool, left_to_home: bool) -> bool {
        if is_front {
            self.seen_app = true;
            self.home_streak = 0;
            return false;
        }
        if left_to_home {
            self.home_streak = self.home_streak.saturating_add(1);
            let threshold = if self.seen_app {
                Self::SEEN_HOME_THRESHOLD
            } else {
                Self::UNSEEN_HOME_THRESHOLD
            };
            self.home_streak >= threshold
        } else {
            self.home_streak = 0;
            false
        }
    }

    pub(crate) fn reset_streak(&mut self) {
        self.home_streak = 0;
    }
}

pub(crate) fn spawn_kiosk_watcher_thread(p: KioskWatcherParams) -> JoinHandle<()> {
    thread::spawn(move || {
        let mut debounce = KioskDebounceState::default();
        let mut ticks: u64 = 0;
        let mut app_pid = p.initial_darwin_pid;

        while !p.stop.load(Ordering::SeqCst) {
            if unsafe { libc::kill(p.target_pid, 0) } != 0 {
                break;
            }
            if app_pid.is_empty()
                && ticks.is_multiple_of(4)
                && let Ok(out) = Command::new(&p.x86sim_bin)
                    .args(["x86sim", "--phone", &p.dev_slug, "pidof", &p.app_bundle_id])
                    .output()
            {
                let raw = String::from_utf8_lossy(&out.stdout);
                let digits: String = raw
                    .trim()
                    .chars()
                    .take_while(|c| c.is_ascii_digit())
                    .collect();
                if let Ok(n) = digits.parse::<u64>()
                    && n > 0
                {
                    app_pid = digits;
                }
            }
            request_frontmost(&p.dev_dir, &p.frontmost_req, &app_pid);
            for _ in 0..10 {
                if p.stop.load(Ordering::SeqCst) {
                    return;
                }
                thread::sleep(Duration::from_millis(50));
            }
            if unsafe { libc::kill(p.target_pid, 0) } != 0 {
                break;
            }
            ticks += 1;
            let (fm_line1, fm_scenes) = read_frontmost_state(&p.frontmost_file, &app_pid);
            if p.seamless && !fm_line1.is_empty() {
                write_frontmost_atomic(&p.seamless_frontmost_file, &fm_line1);
            }
            let is_front = fm_line1 == p.app_bundle_id
                || fm_scenes.parse::<i64>().map(|n| n > 0).unwrap_or(false);
            let left_to_home = fm_line1 == "com.apple.springboard"
                || fm_scenes == "0"
                || fm_scenes == "-1";
            if debounce.step(is_front, left_to_home) {
                if p.kiosk_mode == "close" {
                    eprintln!(
                        "onix-ios: {} returned to Home Screen; closing kiosk window.",
                        p.app_bundle_id
                    );
                    p.kiosk_closed.store(true, Ordering::SeqCst);
                    let _ = unsafe { libc::kill(p.target_pid, libc::SIGTERM) };
                    break;
                } else if p.kiosk_mode == "refocus" {
                    eprintln!(
                        "onix-ios: {} left foreground; refocusing in kiosk mode.",
                        p.app_bundle_id
                    );
                    if fm_scenes == "-1" {
                        app_pid.clear();
                    }
                    debounce.reset_streak();
                    let _ = Command::new(&p.x86sim_bin)
                        .args(["x86sim", "--phone", &p.dev_slug, "app", &p.app_bundle_id])
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status();
                    thread::sleep(Duration::from_secs(1));
                }
            }
        }
    })
}
