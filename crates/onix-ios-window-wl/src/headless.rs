// SPDX-License-Identifier: Apache-2.0

//! Deterministic headless verification modes (wire/DMA-BUF, direct SFBR v3,
//! live display-ctl resize, and seamless curtain/auto-close/zero-CPU idle).

use std::fs;
use std::io::Write;
use std::os::fd::AsRawFd;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use onix_darwin_core::display_ctl::DisplayCtlClient;
use onix_darwin_core::image::{AppIcon, CurtainState, render_curtain_bgra, write_bgra_as_png};
use onix_darwin_core::proto::{
    MsgType, ReadStatus, Transport, fnv1a_64, format_scale_json, hash_dmabuf_fd_pixels,
    parse_dmabuf_meta, spawn_hook_cmd,
};
use onix_darwin_core::sfbr::{
    DuoPose, SfbrGeom, SfbrReader, duo_target_pose_for_dims, resolve_duo_inner_ring_path,
    resolve_initial_sfbr_ring_path,
};
use onix_darwin_core::simhid::{InputMode, SimHidClient, kvk_to_hid_usage};
use onix_darwin_core::time::{now_monotonic_ns, sleep_ms};
use onix_darwin_core::{
    MAX_BGRA_PAYLOAD, MAX_DIMENSION, MAX_META_PAYLOAD, ONIX_HEADER_SIZE, SFBR_HEADER_SIZE,
};
use serde_json::{Value, json};

use crate::cli::{CliOpts, compiled_protocols};

pub fn emit_summary_json(opts: &CliOpts, val: &Value) {
    let line = val.to_string();
    if let Some(ref path) = opts.summary_file {
        if path == "-" {
            let mut out = std::io::stdout().lock();
            let _ = writeln!(out, "{line}");
            let _ = out.flush();
            return;
        }
        if fs::write(path, format!("{line}\n")).is_ok() {
            return;
        }
    }
    let mut err = std::io::stderr().lock();
    let _ = writeln!(err, "{line}");
    let _ = err.flush();
}

fn execute_debounced_headless_resize(
    opts: &CliOpts,
    ctl: &mut DisplayCtlClient,
    hid: Option<&SimHidClient>,
    duo_pose: &mut DuoPose,
    duo_hinge_cmds: &mut u64,
) -> Result<(), String> {
    let Some((rw, rh, rscale)) = opts.headless_resize else {
        return Ok(());
    };

    if ctl.sock_path.is_some() {
        let inter_w = if rw > 48 { rw - 16 } else { rw };
        let inter_h = if rh > 48 { rh - 16 } else { rh };
        ctl.schedule(inter_w, inter_h, rscale);
        ctl.schedule(rw, rh, rscale);

        let wait_limit_ns =
            now_monotonic_ns().saturating_add((opts.resize_debounce_ms as u64 + 2000) * 1_000_000);
        while ctl.pending {
            if let Some(rem) = ctl.remaining_ms()
                && rem > 0
            {
                sleep_ms((rem as u64).min(20));
            }
            if ctl.poll_flush(opts.verbose) {
                break;
            }
            if !ctl.pending || now_monotonic_ns() >= wait_limit_ns {
                break;
            }
        }
        if !ctl.connected || ctl.requests_sent == 0 {
            return Err(format!(
                "failed to send RESIZE {rw}x{rh} to display-ctl socket {}",
                ctl.sock_path.as_deref().unwrap_or("")
            ));
        }
    }

    if opts.duo_auto_fold {
        let next_pose = duo_target_pose_for_dims(rw, rh, *duo_pose);
        if next_pose != *duo_pose {
            *duo_pose = next_pose;
            if let Some(h) = hid
                && h.send_duo_pose(next_pose)
            {
                *duo_hinge_cmds += 1;
            }
        }
    }

    Ok(())
}

pub fn run_headless_resize_test(opts: &CliOpts) -> i32 {
    let mut ctl = DisplayCtlClient::new(
        opts.display_ctl_sock.clone(),
        opts.display_id,
        opts.resize_debounce_ms,
    );
    let hid = SimHidClient::new(opts.hid_sock_path.clone(), opts.ctrl_as_cmd);
    let mut duo_pose = if opts.init_width >= opts.init_height {
        DuoPose::Unfolded
    } else {
        DuoPose::Folded
    };
    let mut duo_hinge_cmds = 0u64;
    let mut active_ring = opts.sfbr_ring_path.clone().unwrap_or_default();

    let mut result: Result<(), String> = Ok(());
    if opts.display_ctl_sock.as_deref().is_none_or(str::is_empty) && !opts.duo_auto_fold {
        result = Err(
            "--headless-resize-test requires --display-ctl-sock (or ONIX_IOS_DISPLAY_CTL_SOCK)"
                .to_string(),
        );
    }
    if result.is_ok() {
        let hid_ref = opts.hid_sock_path.as_ref().map(|_| &hid);
        result = execute_debounced_headless_resize(
            opts,
            &mut ctl,
            hid_ref,
            &mut duo_pose,
            &mut duo_hinge_cmds,
        );
    }
    if result.is_ok()
        && opts.duo_auto_fold
        && duo_pose == DuoPose::Unfolded
        && let Some(inner) = resolve_duo_inner_ring_path(
            opts.sfbr_ring_path.as_deref(),
            opts.sfbr_ring_inner_path.as_deref(),
            opts.duo_auto_fold,
        )
    {
        active_ring = inner;
    }

    let scale_val: Value = {
        let raw = if ctl.requests_sent > 0 {
            ctl.last_sent_scale
        } else {
            opts.headless_resize.map_or(1.0, |(_, _, s)| s)
        };
        serde_json::from_str(&format_scale_json(raw)).unwrap_or(json!(1))
    };

    let protos = compiled_protocols();
    match result {
        Ok(()) => {
            emit_summary_json(
                opts,
                &json!({
                    "ok": true,
                    "client": "onix-ios-window-wl",
                    "protocol": "onix-ios-window-v1",
                    "mode": "headless-resize-test",
                    "zero_sdl2": true,
                    "protocols_compiled": protos,
                    "display_ctl_connected": ctl.connected,
                    "display_ctl_sock": opts.display_ctl_sock.as_deref().unwrap_or(""),
                    "display_id": ctl.display_id,
                    "resize_debounce_ms": ctl.debounce_ms,
                    "resize_requests_sent": ctl.requests_sent,
                    "last_resize_w": ctl.last_sent_w,
                    "last_resize_h": ctl.last_sent_h,
                    "last_resize_scale": scale_val,
                    "dmabuf_zero_copy_supported": true,
                    "dmabuf_frames": 0,
                    "duo_auto_fold": opts.duo_auto_fold,
                    "duo_pose": duo_pose.as_str(),
                    "duo_hinge_commands_sent": duo_hinge_cmds,
                    "active_sfbr_ring": active_ring,
                }),
            );
            0
        }
        Err(err) => {
            emit_summary_json(
                opts,
                &json!({
                    "ok": false,
                    "client": "onix-ios-window-wl",
                    "protocol": "onix-ios-window-v1",
                    "mode": "headless-resize-test",
                    "zero_sdl2": true,
                    "protocols_compiled": protos,
                    "display_ctl_connected": ctl.connected,
                    "display_ctl_sock": opts.display_ctl_sock.as_deref().unwrap_or(""),
                    "display_id": ctl.display_id,
                    "resize_debounce_ms": ctl.debounce_ms,
                    "resize_requests_sent": ctl.requests_sent,
                    "last_resize_w": ctl.last_sent_w,
                    "last_resize_h": ctl.last_sent_h,
                    "dmabuf_zero_copy_supported": true,
                    "dmabuf_frames": 0,
                    "duo_auto_fold": opts.duo_auto_fold,
                    "duo_pose": duo_pose.as_str(),
                    "duo_hinge_commands_sent": duo_hinge_cmds,
                    "error": err,
                }),
            );
            1
        }
    }
}

pub fn run_headless_verify(opts: &CliOpts, transport: &Transport, stop: &AtomicBool) -> i32 {
    let mut payload = Vec::<u8>::new();
    let mut bgra = Vec::<u8>::new();
    let mut ctl = DisplayCtlClient::new(
        opts.display_ctl_sock.clone(),
        opts.display_id,
        opts.resize_debounce_ms,
    );
    let mut duo_pose = if opts.init_width >= opts.init_height {
        DuoPose::Unfolded
    } else {
        DuoPose::Folded
    };
    let mut duo_hinge_cmds = 0u64;
    let mut ran_resize_test = false;

    let target = opts.headless_verify_n;
    let mut decoded = 0i32;
    let mut bgra_frames = 0i32;
    let mut dmabuf_frames = 0i32;
    let mut meta_frames = 0i32;
    let mut last_w = 0u32;
    let mut last_h = 0u32;
    let mut checksum = 0u64;
    let mut has_last_bgra = false;
    let mut screenshot_saved = false;
    let mut sent_mouse_move = false;
    let mut last_meta_title = String::new();

    let t_start_ns = now_monotonic_ns();
    let mut err_msg: Option<String> = None;

    while decoded < target {
        let (hdr, hdr_fd) = match transport.read_header(Some(stop)) {
            Ok(Some(v)) => v,
            Ok(None) => {
                err_msg = Some(format!(
                    "unexpected EOF after {decoded}/{target} video frames (meta_frames={meta_frames})"
                ));
                break;
            }
            Err(e) => {
                err_msg = Some(e);
                break;
            }
        };

        let max_len = if hdr.msg_type == MsgType::MetaJson {
            MAX_META_PAYLOAD
        } else {
            MAX_BGRA_PAYLOAD
        };
        if (hdr.payload_len as usize) > max_len {
            err_msg = Some(format!(
                "payload_len {} exceeds limit {max_len} for msg_type {}",
                hdr.payload_len,
                hdr.msg_type.as_u16()
            ));
            break;
        }

        payload.resize(hdr.payload_len as usize, 0);
        let payload_fd = if hdr.payload_len > 0 {
            match transport.read_exact(&mut payload, Some(stop)) {
                Ok((ReadStatus::Ok, fd)) => fd,
                Ok((ReadStatus::Eof, _)) | Err(_) => {
                    err_msg = Some(format!(
                        "truncated payload (expected {} bytes)",
                        hdr.payload_len
                    ));
                    break;
                }
            }
        } else {
            None
        };

        let dmabuf_fd = hdr_fd.or(payload_fd);

        match hdr.msg_type {
            MsgType::FrameBgra => {
                drop(dmabuf_fd);
                if hdr.width == 0
                    || hdr.height == 0
                    || hdr.width > MAX_DIMENSION
                    || hdr.height > MAX_DIMENSION
                {
                    err_msg = Some(format!("invalid BGRA dimensions {}x{}", hdr.width, hdr.height));
                    break;
                }
                let expected = (hdr.width as u64) * (hdr.height as u64) * 4;
                if (hdr.payload_len as u64) != expected {
                    err_msg = Some(format!(
                        "BGRA payload_len mismatch: got {}, expected {expected}",
                        hdr.payload_len
                    ));
                    break;
                }
                checksum ^= fnv1a_64(&payload);
                if opts.save_screenshot_path.is_some() {
                    bgra.clear();
                    bgra.extend_from_slice(&payload);
                    has_last_bgra = true;
                }
                last_w = hdr.width;
                last_h = hdr.height;
                bgra_frames += 1;
                decoded += 1;
            }
            MsgType::FrameJpeg => {
                drop(dmabuf_fd);
                err_msg = Some(
                    "MSG_FRAME_JPEG not supported in pure Wayland DMA-BUF/BGRA client (use --format bgra)"
                        .to_string(),
                );
                break;
            }
            MsgType::MetaJson => {
                drop(dmabuf_fd);
                if hdr.payload_len == 0 {
                    err_msg = Some("empty META_JSON payload".to_string());
                    break;
                }
                let text = String::from_utf8_lossy(&payload);
                if !text.trim_start().starts_with('{') {
                    err_msg = Some("META_JSON payload is not a JSON object".to_string());
                    break;
                }
                if let Ok(v) = serde_json::from_str::<Value>(&text)
                    && let Some(t) = v.get("title").and_then(Value::as_str)
                {
                    last_meta_title = t.to_string();
                }
                meta_frames += 1;
            }
            MsgType::FrameDmabufFd => {
                if hdr.width == 0
                    || hdr.height == 0
                    || hdr.width > MAX_DIMENSION
                    || hdr.height > MAX_DIMENSION
                {
                    err_msg = Some(format!(
                        "invalid DMABUF dimensions {}x{}",
                        hdr.width, hdr.height
                    ));
                    break;
                }
                if transport.is_socket() && dmabuf_fd.is_none() {
                    err_msg = Some("FRAME_DMABUF_FD on socket missing SCM_RIGHTS fd".to_string());
                    break;
                }
                let meta_str = String::from_utf8_lossy(&payload);
                let dmeta = parse_dmabuf_meta(&meta_str, hdr.width);
                if let Some(ref fd) = dmabuf_fd {
                    let copy_arg = opts.save_screenshot_path.as_ref().map(|_| &mut bgra);
                    if let Some(frame_hash) = hash_dmabuf_fd_pixels(
                        fd.as_raw_fd(),
                        hdr.width,
                        hdr.height,
                        &dmeta,
                        copy_arg,
                    ) {
                        checksum ^= frame_hash;
                        if opts.save_screenshot_path.is_some() && !bgra.is_empty() {
                            has_last_bgra = true;
                        }
                    } else {
                        let mut st: libc::stat = unsafe { std::mem::zeroed() };
                        if unsafe { libc::fstat(fd.as_raw_fd(), &mut st) } == 0 {
                            checksum ^= (st.st_size as u64)
                                ^ ((hdr.width as u64) << 16)
                                ^ (hdr.height as u64);
                        }
                    }
                } else {
                    checksum ^= fnv1a_64(&payload);
                }
                last_w = hdr.width;
                last_h = hdr.height;
                dmabuf_frames += 1;
                decoded += 1;
            }
            MsgType::Unknown(raw) => {
                err_msg = Some(format!("unknown msg_type: {raw}"));
                break;
            }
        }

        if decoded == 1 && !sent_mouse_move {
            let _ = transport.write_line("{\"type\":\"mouse_move\",\"x\":0.5,\"y\":0.5}\n");
            sent_mouse_move = true;
            if opts.headless_resize.is_some() && !ran_resize_test {
                ran_resize_test = true;
                if let Err(e) = execute_debounced_headless_resize(
                    opts,
                    &mut ctl,
                    None,
                    &mut duo_pose,
                    &mut duo_hinge_cmds,
                ) {
                    err_msg = Some(e);
                    break;
                }
            }
        }
    }

    if err_msg.is_none()
        && let Some(ref shot_path) = opts.save_screenshot_path
        && has_last_bgra
        && !bgra.is_empty()
        && last_w > 0
        && last_h > 0
    {
        if !write_bgra_as_png(Path::new(shot_path), &bgra, last_w, last_h) {
            err_msg = Some(format!("failed to save PNG screenshot to {shot_path}"));
        } else {
            screenshot_saved = true;
            if let Some(ref cmd) = opts.on_screenshot_cmd {
                spawn_hook_cmd(cmd, Some(shot_path), "screenshot", opts.verbose);
            }
        }
    }

    let protos = compiled_protocols();
    if let Some(err) = err_msg {
        emit_summary_json(
            opts,
            &json!({
                "ok": false,
                "client": "onix-ios-window-wl",
                "protocol": "onix-ios-window-v1",
                "zero_sdl2": true,
                "protocols_compiled": protos,
                "frames_target": target,
                "frames_decoded": decoded,
                "meta_frames": meta_frames,
                "error": err,
            }),
        );
        return 1;
    }

    let elapsed_ns = now_monotonic_ns().saturating_sub(t_start_ns).max(1);
    let effective_fps = if decoded > 0 {
        (decoded as f64) / ((elapsed_ns as f64) / 1e9)
    } else {
        0.0
    };
    let avg_frame_ms = if decoded > 0 {
        ((elapsed_ns as f64) / 1e6) / (decoded as f64)
    } else {
        0.0
    };

    let _ = transport.write_line("{\"type\":\"quit\"}\n");

    let eff_mode = opts.input_mode.resolve(last_w, last_h);
    let eff_hwkb = opts.resolve_hwkb(eff_mode);
    let eff_hide_cursor = opts.resolve_hide_host_cursor(eff_mode);
    let title = if !last_meta_title.is_empty() {
        last_meta_title.as_str()
    } else {
        opts.title.as_deref().unwrap_or("")
    };

    emit_summary_json(
        opts,
        &json!({
            "ok": true,
            "client": "onix-ios-window-wl",
            "protocol": "onix-ios-window-v1",
            "zero_sdl2": true,
            "protocols_compiled": protos,
            "header_bytes": ONIX_HEADER_SIZE,
            "frames_target": target,
            "frames_decoded": decoded,
            "bgra_frames": bgra_frames,
            "jpeg_frames": 0,
            "dmabuf_frames": dmabuf_frames,
            "meta_frames": meta_frames,
            "last_width": last_w,
            "last_height": last_h,
            "input_mode": eff_mode.as_str(),
            "hwkb": eff_hwkb,
            "auto_orientation": opts.auto_orientation,
            "hide_host_cursor": eff_hide_cursor,
            "sigusr1_raise_supported": true,
            "fractional_scale_supported": true,
            "dmabuf_zero_copy_supported": true,
            "text_input_v3_supported": true,
            "wayland_dnd_supported": true,
            "display_ctl_connected": ctl.connected,
            "display_ctl_sock": opts.display_ctl_sock.as_deref().unwrap_or(""),
            "display_id": ctl.display_id,
            "resize_debounce_ms": ctl.debounce_ms,
            "resize_requests_sent": ctl.requests_sent,
            "last_resize_w": ctl.last_sent_w,
            "last_resize_h": ctl.last_sent_h,
            "duo_auto_fold": opts.duo_auto_fold,
            "duo_pose": duo_pose.as_str(),
            "duo_hinge_commands_sent": duo_hinge_cmds,
            "fullscreen": opts.fullscreen,
            "screenshot_saved": screenshot_saved,
            "effective_fps": (effective_fps * 100.0).round() / 100.0,
            "avg_frame_ms": (avg_frame_ms * 1000.0).round() / 1000.0,
            "last_title": title,
            "events_sent": ["mouse_move", "quit"],
            "pixel_checksum": format!("0x{checksum:016x}"),
        }),
    );
    0
}

pub fn run_headless_verify_sfbr(opts: &CliOpts) -> i32 {
    let base_ring = opts.sfbr_ring_path.as_deref().unwrap_or("");
    let mut active_ring = resolve_initial_sfbr_ring_path(
        base_ring,
        opts.sfbr_ring_inner_path.as_deref(),
        opts.display_id,
        opts.duo_auto_fold,
    );
    let mut reader = SfbrReader::new(&active_ring);
    let hid = SimHidClient::new(opts.hid_sock_path.clone(), opts.ctrl_as_cmd);
    hid.set_display_id(opts.display_id);
    let mut ctl = DisplayCtlClient::new(
        opts.display_ctl_sock.clone(),
        opts.display_id,
        opts.resize_debounce_ms,
    );
    let mut duo_pose = if opts.init_width >= opts.init_height {
        DuoPose::Unfolded
    } else {
        DuoPose::Folded
    };
    let mut duo_hinge_cmds = 0u64;
    let mut ran_resize_test = false;

    let mut bgra = Vec::<u8>::new();
    let target = opts.headless_verify_n;
    let mut decoded = 0i32;
    let mut last_seq = 0u64;
    let mut checksum = 0u64;
    let mut last_geom = SfbrGeom::default();
    let mut effective_mode = InputMode::Touch;
    let mut effective_hwkb = false;
    let mut sent_probes = false;
    let mut screenshot_saved = false;
    let mut err_msg: Option<String> = None;

    let crop_opts = opts.sfbr_crop_opts(false);
    let t_start_ns = now_monotonic_ns();
    let deadline_ns = t_start_ns.saturating_add(15_000_000_000);

    while decoded < target {
        if let Some((seq, geom)) = reader.read_latest(&crop_opts, last_seq, true, &mut bgra) {
            last_seq = seq;
            last_geom = geom;
            hid.set_geom(geom);
            let frame_bytes = (geom.out_w as usize) * (geom.out_h as usize) * 4;
            checksum ^= fnv1a_64(&bgra[..frame_bytes]);
            decoded += 1;

            if !sent_probes {
                effective_mode = opts.input_mode.resolve(geom.src_w, geom.src_h);
                effective_hwkb = opts.resolve_hwkb(effective_mode);
                hid.configure_mode(effective_mode, effective_hwkb);

                if opts.hid_sock_path.is_some() {
                    if effective_mode == InputMode::Pointer {
                        hid.send_pointer_at(0.5, 0.5);
                        if geom.rotate_deg != 0 {
                            hid.send_pointer_at(0.25, 0.10);
                        }
                        if opts.input_mode == InputMode::Auto {
                            hid.send_touch_move(0.5, 0.5);
                            if geom.rotate_deg != 0 {
                                hid.send_touch_move(0.25, 0.10);
                            }
                        }
                    } else {
                        hid.send_touch_move(0.5, 0.5);
                        if geom.rotate_deg != 0 {
                            hid.send_touch_move(0.25, 0.10);
                        }
                    }
                    if opts.auto_orientation && opts.init_width != opts.init_height {
                        let want_land = opts.init_width > opts.init_height;
                        let src_land = geom.src_w > geom.src_h;
                        if want_land != src_land {
                            let _ = hid.send_orientation(want_land);
                        }
                    }
                }
                sent_probes = true;
            }

            if opts.headless_resize.is_some() && !ran_resize_test {
                ran_resize_test = true;
                let prev_pose = duo_pose;
                let hid_ref = opts.hid_sock_path.as_ref().map(|_| &hid);
                if let Err(e) = execute_debounced_headless_resize(
                    opts,
                    &mut ctl,
                    hid_ref,
                    &mut duo_pose,
                    &mut duo_hinge_cmds,
                ) {
                    err_msg = Some(e);
                    break;
                }
                if opts.duo_auto_fold && duo_pose != prev_pose {
                    if duo_pose == DuoPose::Unfolded {
                        if let Some(inner) = resolve_duo_inner_ring_path(
                            opts.sfbr_ring_path.as_deref(),
                            opts.sfbr_ring_inner_path.as_deref(),
                            opts.duo_auto_fold,
                        ) {
                            active_ring = inner;
                        }
                        hid.set_display_id(2);
                    } else {
                        active_ring = base_ring.to_string();
                        hid.set_display_id(opts.display_id);
                    }
                    reader.switch_path(&active_ring);
                    last_seq = 0;
                    if opts.hid_sock_path.is_some() {
                        if effective_mode == InputMode::Pointer {
                            hid.send_pointer_at(0.5, 0.5);
                        } else {
                            hid.send_touch_move(0.5, 0.5);
                        }
                    }
                }
            }
            continue;
        }

        if now_monotonic_ns() >= deadline_ns {
            err_msg = Some(format!(
                "timed out waiting for SFBR frames at {active_ring} ({decoded}/{target} decoded)"
            ));
            break;
        }
        sleep_ms(2);
    }

    if err_msg.is_none()
        && let Some(ref shot_path) = opts.save_screenshot_path
        && !bgra.is_empty()
        && last_geom.out_w > 0
        && last_geom.out_h > 0
    {
        if !write_bgra_as_png(Path::new(shot_path), &bgra, last_geom.out_w, last_geom.out_h) {
            err_msg = Some(format!("failed to save PNG screenshot to {shot_path}"));
        } else {
            screenshot_saved = true;
            if let Some(ref cmd) = opts.on_screenshot_cmd {
                spawn_hook_cmd(cmd, Some(shot_path), "screenshot", opts.verbose);
            }
        }
    }

    let protos = compiled_protocols();
    if let Some(err) = err_msg {
        emit_summary_json(
            opts,
            &json!({
                "ok": false,
                "client": "onix-ios-window-wl",
                "protocol": "sfbr-direct-v3",
                "mode": "direct-sfbr",
                "zero_sdl2": true,
                "protocols_compiled": protos,
                "frames_target": target,
                "frames_decoded": decoded,
                "error": err,
            }),
        );
        return 1;
    }

    let elapsed_ns = now_monotonic_ns().saturating_sub(t_start_ns).max(1);
    let effective_fps = if decoded > 0 {
        (decoded as f64) / ((elapsed_ns as f64) / 1e9)
    } else {
        0.0
    };
    let avg_frame_ms = if decoded > 0 {
        ((elapsed_ns as f64) / 1e6) / (decoded as f64)
    } else {
        0.0
    };

    let ctrl_left_hid = kvk_to_hid_usage(0x3B, opts.ctrl_as_cmd).unwrap_or(-1);
    let ctrl_right_hid = kvk_to_hid_usage(0x3E, opts.ctrl_as_cmd).unwrap_or(-1);
    let eff_hide_cursor = opts.resolve_hide_host_cursor(effective_mode);

    emit_summary_json(
        opts,
        &json!({
            "ok": true,
            "client": "onix-ios-window-wl",
            "protocol": "sfbr-direct-v3",
            "mode": "direct-sfbr",
            "zero_sdl2": true,
            "protocols_compiled": protos,
            "header_bytes": SFBR_HEADER_SIZE,
            "frames_target": target,
            "frames_decoded": decoded,
            "bgra_frames": decoded,
            "jpeg_frames": 0,
            "dmabuf_frames": 0,
            "meta_frames": 0,
            "source_width": last_geom.src_w,
            "source_height": last_geom.src_h,
            "crop": {
                "x": last_geom.crop_x,
                "y": last_geom.crop_y,
                "w": last_geom.crop_w,
                "h": last_geom.crop_h,
            },
            "trim_chrome": opts.trim_chrome,
            "rotate": last_geom.rotate_deg,
            "last_width": last_geom.out_w,
            "last_height": last_geom.out_h,
            "want_stamps": reader.want_stamps,
            "last_seq": last_seq,
            "ctrl_as_cmd": opts.ctrl_as_cmd,
            "ctrl_left_hid": ctrl_left_hid,
            "ctrl_right_hid": ctrl_right_hid,
            "input_mode": effective_mode.as_str(),
            "input_mode_requested": opts.input_mode.as_str(),
            "hwkb": effective_hwkb,
            "auto_orientation": opts.auto_orientation,
            "hide_host_cursor": eff_hide_cursor,
            "sigusr1_raise_supported": true,
            "fractional_scale_supported": true,
            "dmabuf_zero_copy_supported": true,
            "text_input_v3_supported": true,
            "wayland_dnd_supported": true,
            "display_ctl_connected": ctl.connected,
            "display_ctl_sock": opts.display_ctl_sock.as_deref().unwrap_or(""),
            "display_id": ctl.display_id,
            "resize_debounce_ms": ctl.debounce_ms,
            "resize_requests_sent": ctl.requests_sent,
            "last_resize_w": ctl.last_sent_w,
            "last_resize_h": ctl.last_sent_h,
            "duo_auto_fold": opts.duo_auto_fold,
            "duo_pose": duo_pose.as_str(),
            "duo_hinge_commands_sent": duo_hinge_cmds,
            "active_sfbr_ring": active_ring,
            "screenshot_saved": screenshot_saved,
            "effective_fps": (effective_fps * 100.0).round() / 100.0,
            "avg_frame_ms": (avg_frame_ms * 1000.0).round() / 1000.0,
            "hid_commands_sent": hid.commands_sent(),
            "last_title": opts.title.as_deref().unwrap_or(""),
            "pixel_checksum": format!("0x{checksum:016x}"),
        }),
    );
    0
}

pub fn run_headless_seamless_test(opts: &CliOpts, stop: &AtomicBool) -> i32 {
    let icon_path = opts.resolve_icon_path();
    let mut icon = icon_path
        .map(|p| AppIcon::load_file(p, opts.verbose))
        .unwrap_or_default();
    if icon.loaded {
        icon.apply_rounded_mask();
    }

    let mut cs = CurtainState::new(opts.frontmost_file.as_deref().is_some_and(|s| !s.is_empty()));
    let mut reader = opts.sfbr_ring_path.as_deref().filter(|s| !s.is_empty()).map(|p| {
        let initial = resolve_initial_sfbr_ring_path(
            p,
            opts.sfbr_ring_inner_path.as_deref(),
            opts.display_id,
            opts.duo_auto_fold,
        );
        SfbrReader::new(initial)
    });

    let mut bgra = Vec::<u8>::new();
    let mut curtain_rendered = false;
    let mut last_seq = 0u64;
    let mut checksum = 0u64;
    let mut last_geom = SfbrGeom::default();
    let mut tested_suspended = false;
    let mut suspended_want_stamps_delta = 0u64;
    let mut unsuspend_resumed = true;

    let target_frames = if opts.headless_verify_n > 0 {
        opts.headless_verify_n as u64
    } else {
        1
    };
    let crop_opts = opts.sfbr_crop_opts(false);
    let fm_path = opts.frontmost_file.as_deref().map(Path::new);
    let deadline_ns = now_monotonic_ns().saturating_add(15_000_000_000);

    if reader.is_some() || fm_path.is_some() {
        while now_monotonic_ns() < deadline_ns && !stop.load(Ordering::Relaxed) {
            let now_ns = now_monotonic_ns();
            cs.poll_file(
                fm_path,
                opts.app_bundle_id.as_deref(),
                opts.auto_close_on_exit,
                now_ns,
            );
            if cs.auto_closed_on_exit {
                break;
            }

            if let Some(ref mut r) = reader {
                if let Some((seq, geom)) = r.read_latest(&crop_opts, last_seq, true, &mut bgra) {
                    last_seq = seq;
                    last_geom = geom;
                    if cs.curtain_active {
                        cs.curtain_frames_suppressed += 1;
                        if !curtain_rendered {
                            let cw = if geom.out_w > 0 && geom.out_w <= 512 {
                                geom.out_w
                            } else {
                                128
                            };
                            let ch = if geom.out_h > 0 && geom.out_h <= 512 {
                                geom.out_h
                            } else {
                                128
                            };
                            let mut cbuf = vec![0u8; (cw as usize) * (ch as usize) * 4];
                            render_curtain_bgra(
                                &mut cbuf,
                                cw,
                                ch,
                                opts.curtain_r,
                                opts.curtain_g,
                                opts.curtain_b,
                                &icon,
                            );
                            curtain_rendered = true;
                        }
                    } else {
                        cs.live_frames_rendered += 1;
                        let frame_bytes = (geom.out_w as usize) * (geom.out_h as usize) * 4;
                        checksum ^= fnv1a_64(&bgra[..frame_bytes]);
                        if !tested_suspended && r.want_stamps >= 1 {
                            let stamps_before = r.want_stamps;
                            r.last_stamp_mono_ns = 0;
                            let _ = r.read_latest(&crop_opts, last_seq, false, &mut bgra);
                            suspended_want_stamps_delta = r.want_stamps.saturating_sub(stamps_before);
                            r.stamp_want();
                            unsuspend_resumed = r.want_stamps > stamps_before;
                            tested_suspended = true;
                        }
                        if !opts.auto_close_on_exit && cs.live_frames_rendered >= target_frames {
                            break;
                        }
                    }
                    continue;
                }
            } else if cs.curtain_active {
                cs.curtain_frames_suppressed += 1;
                if !curtain_rendered {
                    let mut cbuf = vec![0u8; 128 * 128 * 4];
                    render_curtain_bgra(
                        &mut cbuf,
                        128,
                        128,
                        opts.curtain_r,
                        opts.curtain_g,
                        opts.curtain_b,
                        &icon,
                    );
                    curtain_rendered = true;
                }
            } else {
                cs.live_frames_rendered += 1;
                if !opts.auto_close_on_exit && cs.live_frames_rendered >= target_frames {
                    break;
                }
            }
            sleep_ms(10);
        }
    } else {
        let mut cbuf = vec![0u8; 128 * 128 * 4];
        render_curtain_bgra(
            &mut cbuf,
            128,
            128,
            opts.curtain_r,
            opts.curtain_g,
            opts.curtain_b,
            &icon,
        );
        curtain_rendered = true;
    }

    let mut ok = true;
    let mut err = String::new();
    if opts.frontmost_file.is_some() && opts.auto_close_on_exit && !cs.auto_closed_on_exit {
        ok = false;
        err = format!(
            "timed out waiting for auto_close_on_exit (target_seen={}, last_frontmost='{}')",
            cs.target_seen_frontmost, cs.last_frontmost
        );
    } else if tested_suspended && (suspended_want_stamps_delta != 0 || !unsuspend_resumed) {
        ok = false;
        err = format!(
            "suspended zero-CPU want_ns pause failed (delta={suspended_want_stamps_delta}, resumed={unsuspend_resumed})"
        );
    }

    let has_ring = reader.is_some();
    let want_stamps = reader.as_ref().map_or(0, |r| r.want_stamps);
    let act_tok_set = opts
        .activation_token
        .as_deref()
        .is_some_and(|s| !s.is_empty());

    emit_summary_json(
        opts,
        &json!({
            "ok": ok,
            "client": "onix-ios-window-wl",
            "protocol": if has_ring { "sfbr-direct-v3" } else { "onix-ios-window-v1" },
            "mode": "headless-seamless-test",
            "zero_sdl2": true,
            "protocols_compiled": compiled_protocols(),
            "toplevel_icon_supported": true,
            "ssd_decoration_supported": true,
            "cursor_shape_supported": true,
            "xdg_activation_supported": true,
            "primary_selection_supported": true,
            "pointer_gestures_supported": true,
            "axis_value120_supported": true,
            "vsync_frame_pacing_supported": true,
            "suspended_zero_cpu_supported": true,
            "suspended_zero_cpu_verified": tested_suspended,
            "suspended_want_stamps_delta": suspended_want_stamps_delta,
            "app_curtain_mode": cs.enabled || opts.app_bundle_id.as_deref().is_some_and(|s| !s.is_empty()),
            "curtain_bg": opts.curtain_bg_hex,
            "curtain_rendered": curtain_rendered,
            "curtain_frames_suppressed": cs.curtain_frames_suppressed,
            "live_frames_rendered": cs.live_frames_rendered,
            "auto_close_on_exit": opts.auto_close_on_exit,
            "auto_closed_on_exit": cs.auto_closed_on_exit,
            "decoration_mode": opts.decoration_mode.as_str(),
            "seamless": opts.seamless,
            "native_cursor_shape": opts.native_cursor_shape,
            "primary_selection": opts.primary_selection,
            "activation_token_configured": act_tok_set,
            "icon_file": icon_path.and_then(Path::to_str).unwrap_or(""),
            "icon_loaded": icon.loaded,
            "icon_width": icon.width,
            "icon_height": icon.height,
            "app_bundle_id": opts.app_bundle_id.as_deref().unwrap_or(""),
            "app_id": opts.resolved_app_id,
            "frontmost_file": opts.frontmost_file.as_deref().unwrap_or(""),
            "dnd_drop_dir": opts.drop_dir.as_deref().unwrap_or(""),
            "want_stamps": want_stamps,
            "last_width": last_geom.out_w,
            "last_height": last_geom.out_h,
            "pixel_checksum": format!("0x{checksum:016x}"),
            "error": err,
        }),
    );

    if ok { 0 } else { 1 }
}
