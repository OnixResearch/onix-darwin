// SPDX-License-Identifier: Apache-2.0

//! Layer B.2 Milestone 2: Minimal Zero-SpringBoard CARenderServer / IOSurface
//! Host Compositor & Surface Registry server (`onix-ios-direct-surface`).

use std::fs::{self, File};
use std::io::Write;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::atomic::{Ordering, fence};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

use onix_darwin_core::proto::{MsgType, OnixHeader};
use onix_darwin_core::{MAX_DIMENSION, ONIX_PROTO_VERSION};
use serde_json::{Value, json};

use crate::surface_ipc::{
    LineReaderState, MAX_LINE_BYTES, MAX_SURFACE_BYTES, MmapRegion, RecvLine, SfbrWriter,
    create_backing_memfd, dup_fd, listen_unix_socket, recv_line_with_fd_buffered,
    send_all_with_optional_fd, set_socket_sndtimeo, sig_stop,
};

pub const MAX_SURFACES: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameMode {
    Bgra,
    Dmabuf,
}

#[derive(Debug, Clone)]
pub struct SurfaceCliOpts {
    pub self_test_client: bool,
    pub surface_sock: Option<String>,
    pub window_sock: Option<String>,
    pub sfbr_ring: Option<String>,
    pub title: Option<String>,
    pub input_log: Option<String>,
    pub client_report: Option<String>,
    pub frame_mode: FrameMode,
    pub wait_window: bool,
    pub once: bool,
    pub verbose: bool,
    pub max_frames: u32,

    pub width: u32,
    pub height: u32,
    pub frames: u32,
    pub resize_at: u32,
    pub resize_width: u32,
    pub resize_height: u32,
    pub frame_delay_ms: u32,
    pub wait_input_ms: u32,
}

impl Default for SurfaceCliOpts {
    fn default() -> Self {
        Self {
            self_test_client: false,
            surface_sock: None,
            window_sock: None,
            sfbr_ring: None,
            title: None,
            input_log: None,
            client_report: None,
            frame_mode: FrameMode::Bgra,
            wait_window: false,
            once: false,
            verbose: false,
            max_frames: 0,
            width: 160,
            height: 120,
            frames: 5,
            resize_at: 4,
            resize_width: 240,
            resize_height: 180,
            frame_delay_ms: 25,
            wait_input_ms: 1500,
        }
    }
}

struct IoSurface {
    id: u32,
    width: u32,
    height: u32,
    stride: u32,
    size_bytes: usize,
    memfd: OwnedFd,
    mapped: MmapRegion,
    last_seq: u64,
    damage_x: u32,
    damage_y: u32,
    damage_w: u32,
    damage_h: u32,
}

struct SharedState {
    win_fd: Option<RawFd>,
    surf_client_fd: Option<RawFd>,
    win_connected: bool,
    win_quit_seen: bool,
    stop_requested: bool,
    next_surface_id: u32,
    frames_published: u64,
    input_events_relayed: u64,
    surfaces: Vec<Option<IoSurface>>,
    sfbr: SfbrWriter,
    input_log: Option<File>,
}

struct ServerContext {
    opts: SurfaceCliOpts,
    mu: Mutex<SharedState>,
    win_cond: Condvar,
    win_write_mu: Mutex<()>,
    surf_write_mu: Mutex<()>,
}

impl ServerContext {
    fn send_surface_line(&self, cfd: RawFd, line: &str, pass_fd: Option<RawFd>) -> bool {
        let _guard = self.surf_write_mu.lock().unwrap_or_else(|e| e.into_inner());
        send_all_with_optional_fd(cfd, line.as_bytes(), pass_fd)
    }

    fn send_window_meta_ready(&self, wfd: RawFd) -> bool {
        let title = self
            .opts
            .title
            .as_deref()
            .unwrap_or("OnixOS Direct Surface");
        let meta = json!({
            "event": "ready",
            "protocol": "onix-ios-window-v1",
            "surface_protocol": "onix-direct-surface-v1",
            "title": title,
            "zero_springboard": true,
            "layer": "B.2-M2",
        })
        .to_string();
        let hdr = OnixHeader {
            version: ONIX_PROTO_VERSION,
            msg_type: MsgType::MetaJson,
            width: 0,
            height: 0,
            payload_len: meta.len() as u32,
        }
        .encode();

        let _guard = self.win_write_mu.lock().unwrap_or_else(|e| e.into_inner());
        send_all_with_optional_fd(wfd, &hdr, None)
            && send_all_with_optional_fd(wfd, meta.as_bytes(), None)
    }

    fn publish_frame_to_window(&self, frame: &WindowFramePayload<'_>) -> bool {
        let _wguard = self.win_write_mu.lock().unwrap_or_else(|e| e.into_inner());
        let wfd = {
            let st = self.mu.lock().unwrap_or_else(|e| e.into_inner());
            st.win_fd
        };
        let Some(wfd) = wfd else {
            return false;
        };

        if self.opts.frame_mode == FrameMode::Dmabuf
            && let Some(mfd) = frame.dup_memfd
        {
            let meta = format!(
                "{{\"surface_id\":{},\"seq\":{},\"stride\":{},\"format\":\"BGRA8888\",\"damage\":[{},{},{},{}]}}",
                frame.surface_id,
                frame.seq,
                frame.stride,
                frame.dx,
                frame.dy,
                frame.dw,
                frame.dh,
            );
            let hdr = OnixHeader {
                version: ONIX_PROTO_VERSION,
                msg_type: MsgType::FrameDmabufFd,
                width: frame.width,
                height: frame.height,
                payload_len: meta.len() as u32,
            }
            .encode();
            return send_all_with_optional_fd(wfd, &hdr, Some(mfd))
                && send_all_with_optional_fd(wfd, meta.as_bytes(), None);
        }

        if let Some(bgra) = frame.tight_bgra
            && !bgra.is_empty()
        {
            let hdr = OnixHeader {
                version: ONIX_PROTO_VERSION,
                msg_type: MsgType::FrameBgra,
                width: frame.width,
                height: frame.height,
                payload_len: bgra.len() as u32,
            }
            .encode();
            return send_all_with_optional_fd(wfd, &hdr, None)
                && send_all_with_optional_fd(wfd, bgra, None);
        }

        false
    }

    fn relay_input_event_to_surface(&self, raw_event: &str) {
        if raw_event.is_empty() {
            return;
        }
        let trimmed = raw_event.trim();
        let event_val = match serde_json::from_str::<Value>(trimmed) {
            Ok(v) if v.is_object() => v,
            _ => Value::String(trimmed.to_owned()),
        };
        let msg = format!("{}\n", json!({ "op": "INPUT_EVENT", "event": event_val }));

        let _sguard = self.surf_write_mu.lock().unwrap_or_else(|e| e.into_inner());
        let cfd = {
            let mut st = self.mu.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(ref mut fp) = st.input_log {
                let _ = writeln!(fp, "{raw_event}");
                let _ = fp.flush();
            }
            st.input_events_relayed += 1;
            st.surf_client_fd
        };
        if let Some(cfd) = cfd {
            let _ = send_all_with_optional_fd(cfd, msg.as_bytes(), None);
        }
    }
}

struct WindowFramePayload<'a> {
    surface_id: u32,
    seq: u64,
    width: u32,
    height: u32,
    stride: u32,
    dx: u32,
    dy: u32,
    dw: u32,
    dh: u32,
    dup_memfd: Option<RawFd>,
    tight_bgra: Option<&'a [u8]>,
}

fn find_surface_idx(surfaces: &[Option<IoSurface>], id: u32) -> Option<usize> {
    surfaces
        .iter()
        .position(|slot| slot.as_ref().is_some_and(|s| s.id == id))
}

fn find_free_slot(surfaces: &[Option<IoSurface>]) -> Option<usize> {
    surfaces.iter().position(Option::is_none)
}

fn parse_damage(val: &Value) -> Option<(u32, u32, u32, u32)> {
    if let Some(arr) = val.get("damage").and_then(Value::as_array)
        && arr.len() >= 4
    {
        let x = arr[0].as_u64()? as u32;
        let y = arr[1].as_u64()? as u32;
        let w = arr[2].as_u64()? as u32;
        let h = arr[3].as_u64()? as u32;
        return Some((x, y, w, h));
    }
    if let Some(obj) = val.get("damage_rect").and_then(Value::as_object) {
        let x = obj.get("x")?.as_u64()? as u32;
        let y = obj.get("y")?.as_u64()? as u32;
        let w = obj.get("w")?.as_u64()? as u32;
        let h = obj.get("h")?.as_u64()? as u32;
        return Some((x, y, w, h));
    }
    None
}

fn window_thread_main(ctx: Arc<ServerContext>, win_listen_fd: RawFd) {
    while !sig_stop() {
        let stop = {
            let st = ctx.mu.lock().unwrap_or_else(|e| e.into_inner());
            st.stop_requested
        };
        if stop {
            break;
        }

        let mut pfd = libc::pollfd {
            fd: win_listen_fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let prc = unsafe { libc::poll(&mut pfd, 1, 50) };
        if prc <= 0 {
            continue;
        }

        let wfd_raw = unsafe {
            libc::accept4(
                win_listen_fd,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                libc::SOCK_CLOEXEC,
            )
        };
        if wfd_raw < 0 {
            if std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            break;
        }
        let wfd_owned = unsafe { OwnedFd::from_raw_fd(wfd_raw) };
        let wfd = wfd_owned.as_raw_fd();
        set_socket_sndtimeo(wfd, 1);

        if ctx.opts.verbose {
            eprintln!("onix-ios-direct-surface: window client connected (fd={wfd})");
        }

        if !ctx.send_window_meta_ready(wfd) {
            drop(wfd_owned);
            continue;
        }

        {
            let mut st = ctx.mu.lock().unwrap_or_else(|e| e.into_inner());
            st.win_fd = Some(wfd);
            st.win_connected = true;
            ctx.win_cond.notify_all();
        }

        let mut win_line_state = LineReaderState::default();
        while !sig_stop() {
            let stop_now = {
                let st = ctx.mu.lock().unwrap_or_else(|e| e.into_inner());
                st.stop_requested
            };
            if stop_now {
                break;
            }
            match recv_line_with_fd_buffered(wfd, 4096, Some(50), &mut win_line_state) {
                RecvLine::Timeout => continue,
                RecvLine::Eof | RecvLine::Error => break,
                RecvLine::Line(line, _) => {
                    if line.is_empty() {
                        continue;
                    }
                    if ctx.opts.verbose {
                        eprintln!("onix-ios-direct-surface: relay input: {line}");
                    }
                    ctx.relay_input_event_to_surface(&line);
                    if line.contains("\"quit\"") {
                        let mut st = ctx.mu.lock().unwrap_or_else(|e| e.into_inner());
                        st.win_quit_seen = true;
                        break;
                    }
                }
            }
        }

        let once_done = {
            let _wguard = ctx.win_write_mu.lock().unwrap_or_else(|e| e.into_inner());
            let mut st = ctx.mu.lock().unwrap_or_else(|e| e.into_inner());
            if st.win_fd == Some(wfd) {
                st.win_fd = None;
                st.win_connected = false;
            }
            drop(st);
            drop(wfd_owned);
            ctx.opts.once
        };

        if ctx.opts.verbose {
            eprintln!("onix-ios-direct-surface: window client disconnected");
        }
        if once_done {
            break;
        }
    }
}

fn handle_surface_request(
    ctx: &ServerContext,
    cfd: RawFd,
    line: &str,
    bgra_scratch: &mut Vec<u8>,
) {
    let Ok(val) = serde_json::from_str::<Value>(line) else {
        let _ = ctx.send_surface_line(cfd, "{\"ok\":false,\"error\":\"missing op\"}\n", None);
        return;
    };
    let Some(op) = val.get("op").and_then(Value::as_str) else {
        let _ = ctx.send_surface_line(cfd, "{\"ok\":false,\"error\":\"missing op\"}\n", None);
        return;
    };

    match op {
        "PING" => {
            let _ = ctx.send_surface_line(
                cfd,
                "{\"ok\":true,\"op\":\"PING\",\"protocol\":\"onix-direct-surface-v1\"}\n",
                None,
            );
        }
        "CREATE_SURFACE" => handle_create_surface(ctx, cfd, &val),
        "RESIZE_SURFACE" => handle_resize_surface(ctx, cfd, &val),
        "COMMIT_SURFACE" => handle_commit_surface(ctx, cfd, &val, bgra_scratch),
        "DESTROY_SURFACE" => handle_destroy_surface(ctx, cfd, &val),
        _ => {
            let _ = ctx.send_surface_line(cfd, "{\"ok\":false,\"error\":\"unknown op\"}\n", None);
        }
    }
}

fn handle_create_surface(ctx: &ServerContext, cfd: RawFd, val: &Value) {
    let w64 = val.get("width").and_then(Value::as_u64).unwrap_or(0);
    let h64 = val.get("height").and_then(Value::as_u64).unwrap_or(0);
    if w64 == 0 || h64 == 0 || w64 > MAX_DIMENSION as u64 || h64 > MAX_DIMENSION as u64 {
        let _ = ctx.send_surface_line(
            cfd,
            "{\"ok\":false,\"op\":\"CREATE_SURFACE\",\"error\":\"invalid dimensions\"}\n",
            None,
        );
        return;
    }
    let w = w64 as u32;
    let h = h64 as u32;
    let tight = w * 4;
    let stride = match val.get("stride").and_then(Value::as_u64) {
        Some(s) if s >= tight as u64 && s <= (MAX_DIMENSION as u64) * 4 => s as u32,
        _ => tight,
    };
    let bytes64 = (stride as u64).saturating_mul(h as u64);
    if bytes64 == 0 || bytes64 > MAX_SURFACE_BYTES as u64 {
        let _ = ctx.send_surface_line(
            cfd,
            "{\"ok\":false,\"op\":\"CREATE_SURFACE\",\"error\":\"surface too large\"}\n",
            None,
        );
        return;
    }
    let bytes = bytes64 as usize;

    let id = {
        let mut st = ctx.mu.lock().unwrap_or_else(|e| e.into_inner());
        if find_free_slot(&st.surfaces).is_none() {
            drop(st);
            let _ = ctx.send_surface_line(
                cfd,
                "{\"ok\":false,\"op\":\"CREATE_SURFACE\",\"error\":\"surface registry full\"}\n",
                None,
            );
            return;
        }
        st.next_surface_id += 1;
        st.next_surface_id
    };

    let Some(mfd) = create_backing_memfd(&format!("onix-iosurface-{id}"), bytes) else {
        let _ = ctx.send_surface_line(
            cfd,
            "{\"ok\":false,\"op\":\"CREATE_SURFACE\",\"error\":\"memfd allocation failed\"}\n",
            None,
        );
        return;
    };
    let Some(mapped) = MmapRegion::map_rw_shared(mfd.as_raw_fd(), bytes) else {
        let _ = ctx.send_surface_line(
            cfd,
            "{\"ok\":false,\"op\":\"CREATE_SURFACE\",\"error\":\"mmap failed\"}\n",
            None,
        );
        return;
    };
    let raw_mfd = mfd.as_raw_fd();

    {
        let mut st = ctx.mu.lock().unwrap_or_else(|e| e.into_inner());
        let Some(slot_idx) = find_free_slot(&st.surfaces) else {
            drop(st);
            let _ = ctx.send_surface_line(
                cfd,
                "{\"ok\":false,\"op\":\"CREATE_SURFACE\",\"error\":\"surface registry full\"}\n",
                None,
            );
            return;
        };
        st.surfaces[slot_idx] = Some(IoSurface {
            id,
            width: w,
            height: h,
            stride,
            size_bytes: bytes,
            memfd: mfd,
            mapped,
            last_seq: 0,
            damage_x: 0,
            damage_y: 0,
            damage_w: w,
            damage_h: h,
        });
    }

    let resp = format!(
        "{{\"ok\":true,\"op\":\"CREATE_SURFACE\",\"surface_id\":{id},\"width\":{w},\"height\":{h},\"stride\":{stride},\"bytes\":{bytes},\"format\":\"BGRA8888\"}}\n"
    );
    let _ = ctx.send_surface_line(cfd, &resp, Some(raw_mfd));
}

fn handle_resize_surface(ctx: &ServerContext, cfd: RawFd, val: &Value) {
    let id64 = val.get("surface_id").and_then(Value::as_u64);
    let w64 = val.get("width").and_then(Value::as_u64).unwrap_or(0);
    let h64 = val.get("height").and_then(Value::as_u64).unwrap_or(0);
    let Some(id64) = id64 else {
        let _ = ctx.send_surface_line(
            cfd,
            "{\"ok\":false,\"op\":\"RESIZE_SURFACE\",\"error\":\"invalid parameters\"}\n",
            None,
        );
        return;
    };
    if w64 == 0 || h64 == 0 || w64 > MAX_DIMENSION as u64 || h64 > MAX_DIMENSION as u64 {
        let _ = ctx.send_surface_line(
            cfd,
            "{\"ok\":false,\"op\":\"RESIZE_SURFACE\",\"error\":\"invalid parameters\"}\n",
            None,
        );
        return;
    }

    let id = id64 as u32;
    let w = w64 as u32;
    let h = h64 as u32;
    let tight = w * 4;
    let stride = match val.get("stride").and_then(Value::as_u64) {
        Some(s) if s >= tight as u64 && s <= (MAX_DIMENSION as u64) * 4 => s as u32,
        _ => tight,
    };
    let bytes64 = (stride as u64).saturating_mul(h as u64);
    if bytes64 == 0 || bytes64 > MAX_SURFACE_BYTES as u64 {
        let _ = ctx.send_surface_line(
            cfd,
            "{\"ok\":false,\"op\":\"RESIZE_SURFACE\",\"error\":\"surface too large\"}\n",
            None,
        );
        return;
    }
    let bytes = bytes64 as usize;

    let Some(new_mfd) = create_backing_memfd(&format!("onix-iosurface-{id}-r"), bytes) else {
        let _ = ctx.send_surface_line(
            cfd,
            "{\"ok\":false,\"op\":\"RESIZE_SURFACE\",\"error\":\"memfd allocation failed\"}\n",
            None,
        );
        return;
    };
    let Some(new_mapped) = MmapRegion::map_rw_shared(new_mfd.as_raw_fd(), bytes) else {
        let _ = ctx.send_surface_line(
            cfd,
            "{\"ok\":false,\"op\":\"RESIZE_SURFACE\",\"error\":\"mmap failed\"}\n",
            None,
        );
        return;
    };
    let raw_new_mfd = new_mfd.as_raw_fd();

    let old_resources = {
        let mut st = ctx.mu.lock().unwrap_or_else(|e| e.into_inner());
        let Some(idx) = find_surface_idx(&st.surfaces, id) else {
            drop(st);
            let _ = ctx.send_surface_line(
                cfd,
                "{\"ok\":false,\"op\":\"RESIZE_SURFACE\",\"error\":\"unknown surface_id\"}\n",
                None,
            );
            return;
        };
        let surf = st.surfaces[idx].as_mut().expect("found surface");
        surf.width = w;
        surf.height = h;
        surf.stride = stride;
        surf.size_bytes = bytes;
        let old_mfd = std::mem::replace(&mut surf.memfd, new_mfd);
        let old_mapped = std::mem::replace(&mut surf.mapped, new_mapped);
        surf.damage_x = 0;
        surf.damage_y = 0;
        surf.damage_w = w;
        surf.damage_h = h;
        (old_mapped, old_mfd)
    };
    drop(old_resources);

    let resp = format!(
        "{{\"ok\":true,\"op\":\"RESIZE_SURFACE\",\"surface_id\":{id},\"width\":{w},\"height\":{h},\"stride\":{stride},\"bytes\":{bytes},\"format\":\"BGRA8888\"}}\n"
    );
    let _ = ctx.send_surface_line(cfd, &resp, Some(raw_new_mfd));
}

fn handle_commit_surface(
    ctx: &ServerContext,
    cfd: RawFd,
    val: &Value,
    bgra_scratch: &mut Vec<u8>,
) {
    let Some(id64) = val.get("surface_id").and_then(Value::as_u64) else {
        let _ = ctx.send_surface_line(
            cfd,
            "{\"ok\":false,\"op\":\"COMMIT_SURFACE\",\"error\":\"missing surface_id\"}\n",
            None,
        );
        return;
    };
    let req_seq = val.get("seq").and_then(Value::as_u64).unwrap_or(0);
    let id = id64 as u32;

    if ctx.opts.wait_window && ctx.opts.window_sock.is_some() {
        let mut st = ctx.mu.lock().unwrap_or_else(|e| e.into_inner());
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !st.win_connected && !st.stop_requested && !sig_stop() {
            let now = std::time::Instant::now();
            if now >= deadline {
                break;
            }
            let (guard, timeout_res) = ctx
                .win_cond
                .wait_timeout(st, deadline.saturating_duration_since(now))
                .unwrap_or_else(|e| e.into_inner());
            st = guard;
            if timeout_res.timed_out() {
                break;
            }
        }
    }

    fence(Ordering::Acquire);

    let has_window = ctx.opts.window_sock.is_some();
    let has_sfbr = ctx
        .opts
        .sfbr_ring
        .as_deref()
        .is_some_and(|s| !s.is_empty());

    let (seq, w, h, stride, dx, dy, dw, dh, pub_sfbr, dup_mfd_owned, has_bgra_copy) = {
        let mut st = ctx.mu.lock().unwrap_or_else(|e| e.into_inner());
        let Some(idx) = find_surface_idx(&st.surfaces, id) else {
            drop(st);
            let _ = ctx.send_surface_line(
                cfd,
                "{\"ok\":false,\"op\":\"COMMIT_SURFACE\",\"error\":\"unknown surface_id\"}\n",
                None,
            );
            return;
        };

        let (seq, w, h, stride, dx, dy, dw, dh) = {
            let s = st.surfaces[idx].as_mut().expect("found surface");
            let seq = if req_seq == 0 {
                s.last_seq + 1
            } else {
                req_seq
            };
            s.last_seq = seq;
            let w = s.width;
            let h = s.height;
            let stride = s.stride;
            let (mut dx, mut dy, mut dw, mut dh) = parse_damage(val).unwrap_or((0, 0, w, h));
            if dx >= w {
                dx = 0;
            }
            if dy >= h {
                dy = 0;
            }
            if dw == 0 || dx.saturating_add(dw) > w {
                dw = w - dx;
            }
            if dh == 0 || dy.saturating_add(dh) > h {
                dh = h - dy;
            }
            s.damage_x = dx;
            s.damage_y = dy;
            s.damage_w = dw;
            s.damage_h = dh;
            (seq, w, h, stride, dx, dy, dw, dh)
        };

        // Borrow disjoint fields of SharedState
        let SharedState {
            ref surfaces,
            ref mut sfbr,
            ..
        } = *st;
        let s = surfaces[idx].as_ref().expect("found surface");
        let pixels = s.mapped.as_slice();

        let pub_sfbr = if has_sfbr {
            sfbr.publish(pixels, w, h, stride)
        } else {
            false
        };

        let mut dup_mfd_owned: Option<OwnedFd> = None;
        let mut has_bgra_copy = false;
        let tight_bytes = (w as usize) * (h as usize) * 4;
        if has_window && ctx.opts.frame_mode == FrameMode::Dmabuf {
            dup_mfd_owned = dup_fd(s.memfd.as_raw_fd());
        } else if has_window && ctx.opts.frame_mode == FrameMode::Bgra {
            bgra_scratch.resize(tight_bytes, 0);
            let row_bytes = (w as usize) * 4;
            let stride_usize = stride as usize;
            if stride_usize == row_bytes && pixels.len() >= tight_bytes {
                bgra_scratch.copy_from_slice(&pixels[..tight_bytes]);
                has_bgra_copy = true;
            } else if pixels.len() >= (h as usize) * stride_usize {
                for y in 0..(h as usize) {
                    let src_off = y * stride_usize;
                    let dst_off = y * row_bytes;
                    bgra_scratch[dst_off..dst_off + row_bytes]
                        .copy_from_slice(&pixels[src_off..src_off + row_bytes]);
                }
                has_bgra_copy = true;
            }
        }

        (
            seq,
            w,
            h,
            stride,
            dx,
            dy,
            dw,
            dh,
            pub_sfbr,
            dup_mfd_owned,
            has_bgra_copy,
        )
    };

    let pub_win = if has_window {
        let payload = WindowFramePayload {
            surface_id: id,
            seq,
            width: w,
            height: h,
            stride,
            dx,
            dy,
            dw,
            dh,
            dup_memfd: dup_mfd_owned.as_ref().map(AsRawFd::as_raw_fd),
            tight_bgra: if has_bgra_copy {
                Some(bgra_scratch.as_slice())
            } else {
                None
            },
        };
        ctx.publish_frame_to_window(&payload)
    } else {
        false
    };
    drop(dup_mfd_owned);

    {
        let mut st = ctx.mu.lock().unwrap_or_else(|e| e.into_inner());
        st.frames_published += 1;
        if ctx.opts.max_frames > 0 && st.frames_published >= ctx.opts.max_frames as u64 {
            st.stop_requested = true;
        }
    }

    let resp = format!(
        "{{\"ok\":true,\"op\":\"COMMIT_SURFACE\",\"surface_id\":{id},\"seq\":{seq},\"width\":{w},\"height\":{h},\"published_window\":{},\"published_sfbr\":{}}}\n",
        if pub_win { "true" } else { "false" },
        if pub_sfbr { "true" } else { "false" }
    );
    let _ = ctx.send_surface_line(cfd, &resp, None);
}

fn handle_destroy_surface(ctx: &ServerContext, cfd: RawFd, val: &Value) {
    let Some(id64) = val.get("surface_id").and_then(Value::as_u64) else {
        let _ = ctx.send_surface_line(
            cfd,
            "{\"ok\":false,\"op\":\"DESTROY_SURFACE\",\"error\":\"missing surface_id\"}\n",
            None,
        );
        return;
    };
    let id = id64 as u32;
    let removed = {
        let mut st = ctx.mu.lock().unwrap_or_else(|e| e.into_inner());
        let Some(idx) = find_surface_idx(&st.surfaces, id) else {
            drop(st);
            let _ = ctx.send_surface_line(
                cfd,
                "{\"ok\":false,\"op\":\"DESTROY_SURFACE\",\"error\":\"unknown surface_id\"}\n",
                None,
            );
            return;
        };
        st.surfaces[idx].take()
    };
    drop(removed);

    let resp = format!("{{\"ok\":true,\"op\":\"DESTROY_SURFACE\",\"surface_id\":{id}}}\n");
    let _ = ctx.send_surface_line(cfd, &resp, None);
}

pub fn run_server(opts: &SurfaceCliOpts) -> i32 {
    let Some(surface_sock) = opts.surface_sock.as_deref().filter(|s| !s.is_empty()) else {
        eprintln!("onix-ios-direct-surface: --surface-sock <PATH> is required");
        return 2;
    };

    let input_log = if let Some(path) = opts.input_log.as_deref().filter(|s| !s.is_empty()) {
        match File::create(path) {
            Ok(f) => Some(f),
            Err(e) => {
                eprintln!("onix-ios-direct-surface: cannot open --input-log {path}: {e}");
                return 1;
            }
        }
    } else {
        None
    };

    let Some(surf_listen) = listen_unix_socket(surface_sock) else {
        return 1;
    };

    let win_listen = if let Some(wsock) = opts.window_sock.as_deref().filter(|s| !s.is_empty()) {
        match listen_unix_socket(wsock) {
            Some(fd) => Some(fd),
            None => {
                drop(surf_listen);
                let _ = fs::remove_file(surface_sock);
                return 1;
            }
        }
    } else {
        None
    };

    let surfaces: Vec<Option<IoSurface>> = (0..MAX_SURFACES).map(|_| None).collect();
    let ctx = Arc::new(ServerContext {
        opts: opts.clone(),
        mu: Mutex::new(SharedState {
            win_fd: None,
            surf_client_fd: None,
            win_connected: false,
            win_quit_seen: false,
            stop_requested: false,
            next_surface_id: 0,
            frames_published: 0,
            input_events_relayed: 0,
            surfaces,
            sfbr: SfbrWriter::new(opts.sfbr_ring.clone()),
            input_log,
        }),
        win_cond: Condvar::new(),
        win_write_mu: Mutex::new(()),
        surf_write_mu: Mutex::new(()),
    });

    let win_thread = win_listen.as_ref().map(|wfd| {
        let ctx_clone = Arc::clone(&ctx);
        let raw_fd = wfd.as_raw_fd();
        thread::spawn(move || window_thread_main(ctx_clone, raw_fd))
    });

    if opts.verbose {
        eprintln!(
            "onix-ios-direct-surface: listening surface={} window={} sfbr={} mode={}",
            surface_sock,
            opts.window_sock.as_deref().unwrap_or("(none)"),
            opts.sfbr_ring.as_deref().unwrap_or("(none)"),
            if opts.frame_mode == FrameMode::Dmabuf {
                "dmabuf"
            } else {
                "bgra"
            }
        );
    }

    let mut bgra_scratch: Vec<u8> = Vec::new();
    let surf_listen_raw = surf_listen.as_raw_fd();

    while !sig_stop() {
        let stop = {
            let st = ctx.mu.lock().unwrap_or_else(|e| e.into_inner());
            st.stop_requested
        };
        if stop {
            break;
        }

        let mut pfd = libc::pollfd {
            fd: surf_listen_raw,
            events: libc::POLLIN,
            revents: 0,
        };
        let prc = unsafe { libc::poll(&mut pfd, 1, 50) };
        if prc <= 0 {
            let quit_done = {
                let st = ctx.mu.lock().unwrap_or_else(|e| e.into_inner());
                opts.once && st.win_quit_seen && st.surf_client_fd.is_none()
            };
            if quit_done {
                break;
            }
            continue;
        }

        let cfd_raw = unsafe {
            libc::accept4(
                surf_listen_raw,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                libc::SOCK_CLOEXEC,
            )
        };
        if cfd_raw < 0 {
            if std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            break;
        }
        let cfd_owned = unsafe { OwnedFd::from_raw_fd(cfd_raw) };
        let cfd = cfd_owned.as_raw_fd();
        set_socket_sndtimeo(cfd, 1);

        {
            let mut st = ctx.mu.lock().unwrap_or_else(|e| e.into_inner());
            st.surf_client_fd = Some(cfd);
        }

        if opts.verbose {
            eprintln!("onix-ios-direct-surface: surface client connected (fd={cfd})");
        }

        let mut surf_line_state = LineReaderState::default();
        while !sig_stop() {
            match recv_line_with_fd_buffered(cfd, MAX_LINE_BYTES, Some(50), &mut surf_line_state) {
                RecvLine::Timeout => {
                    let stop_now = {
                        let st = ctx.mu.lock().unwrap_or_else(|e| e.into_inner());
                        st.stop_requested
                    };
                    if stop_now {
                        break;
                    }
                }
                RecvLine::Eof | RecvLine::Error => break,
                RecvLine::Line(line, _) => {
                    if !line.is_empty() {
                        handle_surface_request(&ctx, cfd, &line, &mut bgra_scratch);
                    }
                }
            }
        }

        let orphaned_surfaces: Vec<Option<IoSurface>> = {
            let _sguard = ctx.surf_write_mu.lock().unwrap_or_else(|e| e.into_inner());
            let mut st = ctx.mu.lock().unwrap_or_else(|e| e.into_inner());
            st.surf_client_fd = None;
            st.surfaces.iter_mut().map(Option::take).collect()
        };
        drop(orphaned_surfaces);
        drop(cfd_owned);

        if opts.once {
            break;
        }
    }

    {
        let mut st = ctx.mu.lock().unwrap_or_else(|e| e.into_inner());
        st.stop_requested = true;
        ctx.win_cond.notify_all();
    }

    if let Some(handle) = win_thread {
        let _ = handle.join();
    }

    {
        let mut st = ctx.mu.lock().unwrap_or_else(|e| e.into_inner());
        for slot in &mut st.surfaces {
            slot.take();
        }
        st.sfbr.close();
        st.input_log = None;
    }

    drop(surf_listen);
    let _ = fs::remove_file(surface_sock);
    if let Some(wfd) = win_listen {
        drop(wfd);
        if let Some(wsock) = opts.window_sock.as_deref() {
            let _ = fs::remove_file(wsock);
        }
    }

    0
}
