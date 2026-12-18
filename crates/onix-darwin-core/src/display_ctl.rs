// SPDX-License-Identifier: Apache-2.0

//! Live `onix-ios-display-ctl` client (`onix-simfb-ctrl-v1` NDJSON protocol)
//! with debounced resize coalescing.

use std::io::{BufRead, BufReader, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::time::Duration;

use crate::proto::{clamp_range, format_scale_json};
use crate::time::now_monotonic_ns;
use crate::{DEFAULT_RESIZE_DEBOUNCE_MS, MAX_DIMENSION, MAX_DISPLAY_ID};

#[derive(Debug, Clone)]
pub struct DisplayCtlClient {
    pub sock_path: Option<String>,
    pub display_id: i32,
    pub debounce_ms: i32,
    pub connected: bool,
    pub requests_sent: u64,
    pub last_sent_w: u32,
    pub last_sent_h: u32,
    pub last_sent_scale: f64,
    pub pending: bool,
    pub pending_w: u32,
    pub pending_h: u32,
    pub pending_scale: f64,
    pub deadline_mono_ns: u64,
}

impl DisplayCtlClient {
    #[must_use]
    pub fn new(sock_path: Option<String>, display_id: i32, debounce_ms: i32) -> Self {
        Self {
            sock_path: sock_path.filter(|s| !s.is_empty()),
            display_id: if (0..=MAX_DISPLAY_ID).contains(&display_id) {
                display_id
            } else {
                0
            },
            debounce_ms: if debounce_ms >= 0 {
                debounce_ms
            } else {
                DEFAULT_RESIZE_DEBOUNCE_MS
            },
            connected: false,
            requests_sent: 0,
            last_sent_w: 0,
            last_sent_h: 0,
            last_sent_scale: 0.0,
            pending: false,
            pending_w: 0,
            pending_h: 0,
            pending_scale: 1.0,
            deadline_mono_ns: 0,
        }
    }

    pub fn schedule(&mut self, phys_w: u32, phys_h: u32, scale: f64) {
        if self.sock_path.is_none() {
            return;
        }
        self.pending = true;
        self.pending_w = phys_w.clamp(16, MAX_DIMENSION);
        self.pending_h = phys_h.clamp(16, MAX_DIMENSION);
        self.pending_scale = clamp_range(scale, 0.5, 4.0);
        self.deadline_mono_ns =
            now_monotonic_ns().saturating_add((self.debounce_ms as u64) * 1_000_000);
    }

    pub fn send_resize(&mut self, phys_w: u32, phys_h: u32, scale: f64, verbose: bool) -> bool {
        let Some(ref path) = self.sock_path else {
            return false;
        };
        let w = phys_w.clamp(16, MAX_DIMENSION);
        let h = phys_h.clamp(16, MAX_DIMENSION);

        let mut stream = match UnixStream::connect(path) {
            Ok(s) => s,
            Err(e) => {
                if verbose {
                    eprintln!("onix-ios-window-wl: display-ctl connect({path}) failed: {e}");
                }
                return false;
            }
        };
        let _ = stream.set_read_timeout(Some(Duration::from_millis(1500)));
        let _ = stream.set_write_timeout(Some(Duration::from_millis(1500)));

        let scale_str = format_scale_json(scale);
        let req = format!(
            "{{\"cmd\":\"display-resize\",\"display_id\":{},\"width\":{w},\"height\":{h},\"scale\":{scale_str}}}\n",
            self.display_id
        );
        if stream.write_all(req.as_bytes()).is_err() {
            return false;
        }
        let _ = stream.shutdown(Shutdown::Write);

        let mut reader = BufReader::new(stream);
        let mut reply = String::new();
        let _ = reader.read_line(&mut reply);

        let ok = serde_json::from_str::<serde_json::Value>(&reply)
            .ok()
            .and_then(|v| v.get("ok").and_then(serde_json::Value::as_bool))
            .unwrap_or(false);
        if !ok {
            if verbose {
                eprintln!(
                    "onix-ios-window-wl: display-ctl resize rejected/no-reply: {}",
                    if reply.is_empty() { "(empty)" } else { reply.trim() }
                );
            }
            return false;
        }

        self.connected = true;
        self.requests_sent += 1;
        self.last_sent_w = w;
        self.last_sent_h = h;
        self.last_sent_scale = clamp_range(scale, 0.5, 4.0);
        if verbose {
            eprintln!(
                "onix-ios-window-wl: display-ctl RESIZE id={} {w}x{h}@{scale_str} ok",
                self.display_id
            );
        }
        true
    }

    pub fn poll_flush(&mut self, verbose: bool) -> bool {
        if !self.pending {
            return false;
        }
        if now_monotonic_ns() < self.deadline_mono_ns {
            return false;
        }
        let w = self.pending_w;
        let h = self.pending_h;
        let scale = self.pending_scale;
        self.pending = false;

        if self.requests_sent > 0
            && w == self.last_sent_w
            && h == self.last_sent_h
            && (scale - self.last_sent_scale).abs() < 0.001
        {
            return false;
        }
        self.send_resize(w, h, scale, verbose)
    }

    #[must_use]
    pub fn remaining_ms(&self) -> Option<i32> {
        if !self.pending {
            return None;
        }
        let now = now_monotonic_ns();
        if now >= self.deadline_mono_ns {
            return Some(0);
        }
        let rem_ns = self.deadline_mono_ns - now;
        let rem_ms = rem_ns.div_ceil(1_000_000).min(10_000);
        Some(rem_ms as i32)
    }
}
