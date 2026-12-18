// SPDX-License-Identifier: Apache-2.0

//! Companion `--self-test-client` for `onix-ios-direct-surface` (real
//! `SCM_RIGHTS` `memfd` client with mid-stream `RESIZE_SURFACE` and input
//! event drain).

use std::fs::File;
use std::io::Write;
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::sync::atomic::{Ordering, fence};

use serde_json::{Value, json};

use crate::surface_ipc::{
    LineReaderState, MmapRegion, RecvLine, connect_unix_socket, fstat_size, now_monotonic_ms,
    recv_line_with_fd, recv_line_with_fd_buffered, send_all_with_optional_fd,
};
use crate::surface_server::SurfaceCliOpts;

pub fn paint_animated_bgra(buf: &mut [u8], width: u32, height: u32, stride: u32, seq: u32) {
    let stride_usize = stride as usize;
    for y in 0..height {
        let row_off = (y as usize) * stride_usize;
        for x in 0..width {
            let off = row_off + (x as usize) * 4;
            buf[off] = ((x.wrapping_mul(3)).wrapping_add(seq.wrapping_mul(17)) & 0xFF) as u8;
            buf[off + 1] = ((y.wrapping_mul(5)).wrapping_add(seq.wrapping_mul(29)) & 0xFF) as u8;
            buf[off + 2] = (((x ^ y).wrapping_add(seq.wrapping_mul(13))) & 0xFF) as u8;
            buf[off + 3] = 0xFF;
        }
    }
    fence(Ordering::Release);
}

#[derive(Default)]
struct ClientInputTracker {
    count: u32,
    saw_mouse_move: bool,
    saw_quit: bool,
    events: Vec<Value>,
}

impl ClientInputTracker {
    fn record(&mut self, line: &str) {
        self.count += 1;
        if line.contains("\"mouse_move\"") {
            self.saw_mouse_move = true;
        }
        if line.contains("\"quit\"") {
            self.saw_quit = true;
        }
        if self.events.len() < 64
            && let Ok(val) = serde_json::from_str::<Value>(line)
        {
            self.events.push(val);
        }
    }
}

fn client_read_op_reply(
    sock_fd: RawFd,
    expected_op: &str,
    tracker: &mut ClientInputTracker,
    timeout_ms: i32,
) -> Option<(Value, Option<OwnedFd>)> {
    let deadline = now_monotonic_ms().saturating_add(timeout_ms.max(0) as u64);
    loop {
        let now = now_monotonic_ms();
        if now >= deadline {
            return None;
        }
        let rem = deadline.saturating_sub(now).min(i32::MAX as u64) as i32;
        match recv_line_with_fd(sock_fd, 4096, Some(rem)) {
            RecvLine::Line(line, fd) => {
                let Ok(val) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                let op = val.get("op").and_then(Value::as_str).unwrap_or("");
                if op == "INPUT_EVENT" {
                    tracker.record(&line);
                    continue;
                }
                if op == expected_op {
                    return Some((val, fd));
                }
            }
            RecvLine::Timeout | RecvLine::Eof | RecvLine::Error => return None,
        }
    }
}

fn client_drain_input(
    sock_fd: RawFd,
    tracker: &mut ClientInputTracker,
    wait_ms: u32,
    stop_on_quit: bool,
) {
    let deadline = now_monotonic_ms().saturating_add(wait_ms as u64);
    let mut line_state = LineReaderState::default();
    while now_monotonic_ms() < deadline {
        if stop_on_quit && tracker.saw_quit {
            break;
        }
        let now = now_monotonic_ms();
        let rem = deadline.saturating_sub(now).min(50) as i32;
        match recv_line_with_fd_buffered(sock_fd, 4096, Some(rem), &mut line_state) {
            RecvLine::Timeout => continue,
            RecvLine::Eof | RecvLine::Error => break,
            RecvLine::Line(line, _) => {
                if let Ok(val) = serde_json::from_str::<Value>(&line)
                    && val.get("op").and_then(Value::as_str) == Some("INPUT_EVENT")
                {
                    tracker.record(&line);
                }
            }
        }
    }
}

fn emit_report(opts: &SurfaceCliOpts, report: &Value, is_err: bool) {
    let text = format!("{report}\n");
    if let Some(path) = opts.client_report.as_deref().filter(|s| !s.is_empty()) {
        if let Ok(mut f) = File::create(path) {
            let _ = f.write_all(text.as_bytes());
        }
    } else if is_err {
        eprint!("{text}");
    } else {
        print!("{text}");
        let _ = std::io::stdout().flush();
    }
}

pub fn run_self_test_client(opts: &SurfaceCliOpts) -> i32 {
    let Some(surface_sock) = opts.surface_sock.as_deref().filter(|s| !s.is_empty()) else {
        eprintln!("onix-ios-direct-surface: --self-test-client requires --surface-sock <PATH>");
        return 2;
    };

    let Some(sock) = connect_unix_socket(surface_sock, 100) else {
        eprintln!(
            "onix-ios-direct-surface: self-test connect({surface_sock}) failed: {}",
            std::io::Error::last_os_error()
        );
        return 1;
    };
    let sock_fd = sock.as_raw_fd();

    let mut tracker = ClientInputTracker::default();
    let mut cur_w = opts.width;
    let mut cur_h = opts.height;
    let mut frames_committed: u32 = 0;

    let fail = |frames_committed: u32, err_msg: &str| -> i32 {
        let report = json!({
            "ok": false,
            "protocol": "onix-direct-surface-v1",
            "frames_committed": frames_committed,
            "error": err_msg,
        });
        emit_report(opts, &report, true);
        1
    };

    // 1. CREATE_SURFACE
    let req = format!(
        "{{\"op\":\"CREATE_SURFACE\",\"width\":{cur_w},\"height\":{cur_h},\"format\":\"BGRA8888\"}}\n"
    );
    if !send_all_with_optional_fd(sock_fd, req.as_bytes(), None) {
        return fail(frames_committed, "failed sending CREATE_SURFACE");
    }
    let Some((resp, mfd_opt)) = client_read_op_reply(sock_fd, "CREATE_SURFACE", &mut tracker, 5000)
    else {
        return fail(frames_committed, "failed reading CREATE_SURFACE reply");
    };
    let ok_flag = resp.get("ok").and_then(Value::as_bool).unwrap_or(false);
    let id64 = resp.get("surface_id").and_then(Value::as_u64);
    let stride64 = resp.get("stride").and_then(Value::as_u64);
    let bytes64 = resp.get("bytes").and_then(Value::as_u64);
    let (Some(id64), Some(stride64), Some(bytes64), Some(mut mfd)) = (id64, stride64, bytes64, mfd_opt)
    else {
        return fail(
            frames_committed,
            "CREATE_SURFACE reply invalid or missing SCM_RIGHTS fd",
        );
    };
    if !ok_flag {
        return fail(
            frames_committed,
            "CREATE_SURFACE reply invalid or missing SCM_RIGHTS fd",
        );
    }
    if fstat_size(mfd.as_raw_fd()).is_none_or(|sz| sz < bytes64) {
        return fail(frames_committed, "CREATE_SURFACE memfd size mismatch");
    }

    let mut fds_received: u32 = 1;
    let surface_id = id64 as u32;
    let mut cur_stride = stride64 as u32;
    let mut cur_bytes = bytes64 as usize;
    let mut resized = false;

    let Some(mut mapped) = MmapRegion::map_rw_shared(mfd.as_raw_fd(), cur_bytes) else {
        return fail(frames_committed, "mmap of CREATE_SURFACE memfd failed");
    };

    // 2. Draw animated frames, optional mid-stream resize, commit
    for seq in 1..=opts.frames {
        if opts.resize_at > 0
            && seq == opts.resize_at
            && opts.resize_width > 0
            && opts.resize_height > 0
        {
            let rreq = format!(
                "{{\"op\":\"RESIZE_SURFACE\",\"surface_id\":{surface_id},\"width\":{},\"height\":{}}}\n",
                opts.resize_width, opts.resize_height
            );
            if !send_all_with_optional_fd(sock_fd, rreq.as_bytes(), None) {
                return fail(frames_committed, "failed sending RESIZE_SURFACE");
            }
            let Some((rresp, new_mfd_opt)) =
                client_read_op_reply(sock_fd, "RESIZE_SURFACE", &mut tracker, 5000)
            else {
                return fail(frames_committed, "failed reading RESIZE_SURFACE reply");
            };
            let rok = rresp.get("ok").and_then(Value::as_bool).unwrap_or(false);
            let rstride = rresp.get("stride").and_then(Value::as_u64);
            let rbytes = rresp.get("bytes").and_then(Value::as_u64);
            let (Some(rstride), Some(rbytes), Some(new_mfd)) = (rstride, rbytes, new_mfd_opt)
            else {
                return fail(
                    frames_committed,
                    "RESIZE_SURFACE reply invalid or missing SCM_RIGHTS fd",
                );
            };
            if !rok {
                return fail(
                    frames_committed,
                    "RESIZE_SURFACE reply invalid or missing SCM_RIGHTS fd",
                );
            }
            if fstat_size(new_mfd.as_raw_fd()).is_none_or(|sz| sz < rbytes) {
                return fail(frames_committed, "RESIZE_SURFACE memfd size mismatch");
            }
            let Some(new_mapped) = MmapRegion::map_rw_shared(new_mfd.as_raw_fd(), rbytes as usize)
            else {
                return fail(frames_committed, "mmap of RESIZE_SURFACE memfd failed");
            };
            mapped = new_mapped;
            mfd = new_mfd;
            cur_w = opts.resize_width;
            cur_h = opts.resize_height;
            cur_stride = rstride as u32;
            cur_bytes = rbytes as usize;
            let _ = cur_bytes;
            fds_received += 1;
            resized = true;
        }

        paint_animated_bgra(mapped.as_mut_slice(), cur_w, cur_h, cur_stride, seq);

        let creq = format!(
            "{{\"op\":\"COMMIT_SURFACE\",\"surface_id\":{surface_id},\"seq\":{seq},\"damage\":[0,0,{cur_w},{cur_h}]}}\n"
        );
        if !send_all_with_optional_fd(sock_fd, creq.as_bytes(), None) {
            return fail(frames_committed, "failed sending COMMIT_SURFACE");
        }
        let Some((cresp, _)) = client_read_op_reply(sock_fd, "COMMIT_SURFACE", &mut tracker, 15000)
        else {
            return fail(frames_committed, "failed reading COMMIT_SURFACE reply");
        };
        if cresp.get("ok").and_then(Value::as_bool) != Some(true) {
            return fail(frames_committed, "COMMIT_SURFACE returned ok=false");
        }
        frames_committed += 1;

        if opts.frame_delay_ms > 0 {
            client_drain_input(sock_fd, &mut tracker, opts.frame_delay_ms, false);
        }
    }

    // 3. Drain relayed input NDJSON
    if opts.wait_input_ms > 0 {
        client_drain_input(sock_fd, &mut tracker, opts.wait_input_ms, true);
    }

    // 4. DESTROY_SURFACE
    let dreq = format!("{{\"op\":\"DESTROY_SURFACE\",\"surface_id\":{surface_id}}}\n");
    if send_all_with_optional_fd(sock_fd, dreq.as_bytes(), None) {
        let _ = client_read_op_reply(sock_fd, "DESTROY_SURFACE", &mut tracker, 2000);
    }

    drop(mapped);
    drop(mfd);
    drop(sock);

    let report = json!({
        "ok": true,
        "protocol": "onix-direct-surface-v1",
        "surface_id": surface_id,
        "frames_committed": frames_committed,
        "initial_width": opts.width,
        "initial_height": opts.height,
        "final_width": cur_w,
        "final_height": cur_h,
        "resized": resized,
        "scm_rights_fds_received": fds_received,
        "input_events_received": tracker.count,
        "saw_mouse_move": tracker.saw_mouse_move,
        "saw_quit": tracker.saw_quit,
        "events": tracker.events,
    });
    emit_report(opts, &report, false);
    0
}
