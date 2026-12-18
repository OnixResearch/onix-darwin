// SPDX-License-Identifier: Apache-2.0

//! Background frame-reader threads (stream/socket/SCM_RIGHTS and direct SFBR v3),
//! SDL2 GameController slot manager, HiDPI coordinate normalization, and
//! simhid pinch/gamepad/screenshot helpers for `onix-ios-window`.

use std::env;
use std::ffi::{CStr, c_int};
use std::os::fd::AsRawFd;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use onix_darwin_core::image::write_bgra_as_png;
use onix_darwin_core::proto::{
    MsgType, ReadStatus, Transport, clamp_range, clamp01, hash_dmabuf_fd_pixels, parse_dmabuf_meta,
};
use onix_darwin_core::sfbr::{SfbrGeom, SfbrReader, resolve_initial_sfbr_ring_path};
use onix_darwin_core::simhid::{InputMode, SimHidClient};
use onix_darwin_core::time::{now_monotonic_ns, sleep_ms};
use onix_darwin_core::{MAX_BGRA_PAYLOAD, MAX_DIMENSION, MAX_META_PAYLOAD};
use serde_json::Value;

use crate::cli::CliOpts;
use crate::jpeg::{MAX_JPEG_PAYLOAD, decode_jpeg_to_bgra};
use crate::sdl2_ffi::{
    SDL_DISABLE, SDL_ENABLE, SDL_GameControllerClose, SDL_GameControllerGetJoystick,
    SDL_GameControllerName, SDL_GameControllerOpen, SDL_GetRendererOutputSize, SDL_GetWindowSize,
    SDL_IsGameController, SDL_JoystickInstanceID, SDL_PushEvent, SDL_ShowCursor, SdlEvent,
    SdlGameController, SdlJoystickId, SdlRect, SdlRenderer, SdlWindow,
};

pub const MAX_GAMEPADS: usize = 8;

#[derive(Default)]
pub struct FrameBufferState {
    pub bgra: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub frame_seq: u64,
    pub effective_mode: Option<InputMode>,
    pub last_geom: Option<SfbrGeom>,
    pub pending_title: Option<String>,
}

pub struct GuiSharedState {
    pub opts: CliOpts,
    pub transport: Option<Arc<Transport>>,
    pub simhid: Option<Arc<SimHidClient>>,
    pub sdl_frame_event: u32,
    pub sdl_eof_event: u32,
    pub sdl_alive: Arc<Mutex<bool>>,
    pub frame: Mutex<FrameBufferState>,
    pub is_visible: AtomicBool,
    pub stop: AtomicBool,
}

#[derive(Clone, Copy)]
pub struct GamepadSlot {
    pub ctrl: *mut SdlGameController,
    pub instance_id: SdlJoystickId,
    pub lx: f64,
    pub ly: f64,
    pub rx: f64,
    pub ry: f64,
    pub l2_down: bool,
    pub r2_down: bool,
}

impl Default for GamepadSlot {
    fn default() -> Self {
        Self {
            ctrl: std::ptr::null_mut(),
            instance_id: -1,
            lx: 0.0,
            ly: 0.0,
            rx: 0.0,
            ry: 0.0,
            l2_down: false,
            r2_down: false,
        }
    }
}

pub struct GamepadManager {
    slots: [GamepadSlot; MAX_GAMEPADS],
}

impl GamepadManager {
    pub fn new() -> Self {
        Self {
            slots: [GamepadSlot::default(); MAX_GAMEPADS],
        }
    }

    pub fn find_mut(&mut self, id: SdlJoystickId) -> Option<&mut GamepadSlot> {
        self.slots
            .iter_mut()
            .find(|s| !s.ctrl.is_null() && s.instance_id == id)
    }

    pub fn open_device(&mut self, device_index: c_int, verbose: bool) {
        unsafe {
            if SDL_IsGameController(device_index) == 0 {
                return;
            }
            let ctrl = SDL_GameControllerOpen(device_index);
            if ctrl.is_null() {
                return;
            }
            let joy = SDL_GameControllerGetJoystick(ctrl);
            let id = if joy.is_null() {
                -1
            } else {
                SDL_JoystickInstanceID(joy)
            };
            if id < 0 || self.find_mut(id).is_some() {
                SDL_GameControllerClose(ctrl);
                return;
            }
            for slot in &mut self.slots {
                if slot.ctrl.is_null() {
                    *slot = GamepadSlot {
                        ctrl,
                        instance_id: id,
                        ..GamepadSlot::default()
                    };
                    if verbose {
                        let name_ptr = SDL_GameControllerName(ctrl);
                        let cname = if name_ptr.is_null() {
                            "unknown".to_string()
                        } else {
                            CStr::from_ptr(name_ptr).to_string_lossy().into_owned()
                        };
                        eprintln!("onix-ios-window: gamepad connected (id={id}, name={cname})");
                    }
                    return;
                }
            }
            SDL_GameControllerClose(ctrl);
        }
    }

    pub fn close_by_id(&mut self, id: SdlJoystickId, verbose: bool) {
        for slot in &mut self.slots {
            if !slot.ctrl.is_null() && slot.instance_id == id {
                if verbose {
                    eprintln!("onix-ios-window: gamepad disconnected (id={id})");
                }
                unsafe {
                    SDL_GameControllerClose(slot.ctrl);
                }
                *slot = GamepadSlot::default();
                return;
            }
        }
    }

    pub fn close_all(&mut self) {
        for slot in &mut self.slots {
            if !slot.ctrl.is_null() {
                unsafe {
                    SDL_GameControllerClose(slot.ctrl);
                }
                *slot = GamepadSlot::default();
            }
        }
    }
}

pub fn push_sdl_event(sdl_alive: &Mutex<bool>, ev_type: u32) {
    let alive = sdl_alive.lock().unwrap_or_else(|e| e.into_inner());
    if !*alive {
        return;
    }
    let mut ev = SdlEvent::with_type(ev_type);
    unsafe {
        SDL_PushEvent(&mut ev);
    }
}

pub fn update_host_cursor(should_hide: bool, currently_hidden: &mut bool) {
    if should_hide && !*currently_hidden {
        unsafe {
            SDL_ShowCursor(SDL_DISABLE);
        }
        *currently_hidden = true;
    } else if !should_hide && *currently_hidden {
        unsafe {
            SDL_ShowCursor(SDL_ENABLE);
        }
        *currently_hidden = false;
    }
}

pub fn stream_reader_thread(st: Arc<GuiSharedState>) {
    let Some(ref transport) = st.transport else {
        push_sdl_event(&st.sdl_alive, st.sdl_eof_event);
        return;
    };

    let mut payload = Vec::<u8>::new();
    let mut decode_buf = Vec::<u8>::new();

    while !st.stop.load(Ordering::Relaxed) {
        let (hdr, hdr_fd) = match transport.read_header(Some(&st.stop)) {
            Ok(Some(v)) => v,
            Ok(None) => break,
            Err(e) => {
                if !st.stop.load(Ordering::Relaxed) {
                    eprintln!("onix-ios-window: stream error: {e}");
                }
                break;
            }
        };

        let max_len = match hdr.msg_type {
            MsgType::FrameJpeg => MAX_JPEG_PAYLOAD,
            MsgType::MetaJson => MAX_META_PAYLOAD,
            _ => MAX_BGRA_PAYLOAD,
        };
        if (hdr.payload_len as usize) > max_len {
            eprintln!("onix-ios-window: oversized payload {}", hdr.payload_len);
            break;
        }

        payload.resize(hdr.payload_len as usize, 0);
        let payload_fd = if hdr.payload_len > 0 {
            match transport.read_exact(&mut payload, Some(&st.stop)) {
                Ok((ReadStatus::Ok, fd)) => fd,
                _ => break,
            }
        } else {
            None
        };

        let dmabuf_fd = hdr_fd.or(payload_fd);

        match hdr.msg_type {
            MsgType::MetaJson => {
                drop(dmabuf_fd);
                let text = String::from_utf8_lossy(&payload);
                if let Ok(v) = serde_json::from_str::<Value>(&text) {
                    if let Some(title) = v.get("title").and_then(Value::as_str)
                        && !title.is_empty()
                    {
                        let mut f = st.frame.lock().unwrap_or_else(|e| e.into_inner());
                        f.pending_title = Some(title.to_string());
                        drop(f);
                        push_sdl_event(&st.sdl_alive, st.sdl_frame_event);
                    }
                    let ev_type = v.get("event").and_then(Value::as_str).unwrap_or("");
                    let is_err_or_warn =
                        v.get("error").is_some() || ev_type == "error" || ev_type == "warning";
                    if is_err_or_warn {
                        let label = if ev_type.is_empty() { "error" } else { ev_type };
                        eprintln!("onix-ios-window: backend {label}: {text}");
                    } else if st.opts.verbose {
                        eprintln!("onix-ios-window: [meta] {text}");
                    }
                } else if st.opts.verbose {
                    eprintln!("onix-ios-window: [meta] {text}");
                }
            }
            MsgType::FrameBgra => {
                drop(dmabuf_fd);
                let expected = (hdr.width as u64) * (hdr.height as u64) * 4;
                if hdr.width == 0
                    || hdr.height == 0
                    || hdr.width > MAX_DIMENSION
                    || hdr.height > MAX_DIMENSION
                    || (hdr.payload_len as u64) != expected
                {
                    eprintln!(
                        "onix-ios-window: bad BGRA frame {}x{} len={}",
                        hdr.width, hdr.height, hdr.payload_len
                    );
                    continue;
                }
                let mut f = st.frame.lock().unwrap_or_else(|e| e.into_inner());
                f.bgra.clear();
                f.bgra.extend_from_slice(&payload);
                f.width = hdr.width;
                f.height = hdr.height;
                f.effective_mode = Some(st.opts.input_mode.resolve(hdr.width, hdr.height));
                f.frame_seq += 1;
                drop(f);
                push_sdl_event(&st.sdl_alive, st.sdl_frame_event);
            }
            MsgType::FrameJpeg => {
                drop(dmabuf_fd);
                match decode_jpeg_to_bgra(&payload, &mut decode_buf) {
                    Ok((fw, fh)) => {
                        let mut f = st.frame.lock().unwrap_or_else(|e| e.into_inner());
                        f.bgra.clear();
                        f.bgra.extend_from_slice(&decode_buf);
                        f.width = fw;
                        f.height = fh;
                        f.effective_mode = Some(st.opts.input_mode.resolve(fw, fh));
                        f.frame_seq += 1;
                        drop(f);
                        push_sdl_event(&st.sdl_alive, st.sdl_frame_event);
                    }
                    Err(err) => {
                        eprintln!("onix-ios-window: {err}");
                    }
                }
            }
            MsgType::FrameDmabufFd => {
                if let Some(fd) = dmabuf_fd
                    && hdr.width > 0
                    && hdr.height > 0
                    && hdr.width <= MAX_DIMENSION
                    && hdr.height <= MAX_DIMENSION
                {
                    let meta_str = String::from_utf8_lossy(&payload);
                    let dmeta = parse_dmabuf_meta(&meta_str, hdr.width);
                    if hash_dmabuf_fd_pixels(
                        fd.as_raw_fd(),
                        hdr.width,
                        hdr.height,
                        &dmeta,
                        Some(&mut decode_buf),
                    )
                    .is_some()
                    {
                        let mut f = st.frame.lock().unwrap_or_else(|e| e.into_inner());
                        f.bgra.clear();
                        f.bgra.extend_from_slice(&decode_buf);
                        f.width = hdr.width;
                        f.height = hdr.height;
                        f.effective_mode = Some(st.opts.input_mode.resolve(hdr.width, hdr.height));
                        f.frame_seq += 1;
                        drop(f);
                        push_sdl_event(&st.sdl_alive, st.sdl_frame_event);
                    } else if st.opts.verbose {
                        eprintln!(
                            "onix-ios-window: received dmabuf fd={} ({}x{})",
                            fd.as_raw_fd(),
                            hdr.width,
                            hdr.height
                        );
                    }
                }
            }
            MsgType::Unknown(_) => {
                drop(dmabuf_fd);
            }
        }
    }

    push_sdl_event(&st.sdl_alive, st.sdl_eof_event);
}

pub fn sfbr_reader_thread(st: Arc<GuiSharedState>) {
    let base_ring = st.opts.sfbr_ring_path.as_deref().unwrap_or("");
    let initial_ring = resolve_initial_sfbr_ring_path(
        base_ring,
        st.opts.sfbr_ring_inner_path.as_deref(),
        st.opts.display_id,
        st.opts.duo_auto_fold,
    );
    let mut reader = SfbrReader::new(&initial_ring);
    let crop_opts = st.opts.sfbr_crop_opts();

    let mut local_bgra = Vec::<u8>::new();
    let mut last_seq = 0u64;
    let mut was_visible = true;
    let mut hid_mode_ready = false;

    let fps = if st.opts.fps > 0 { st.opts.fps } else { 60 } as u64;
    let frame_interval_ns = 1_000_000_000 / fps;

    while !st.stop.load(Ordering::Relaxed) {
        if !st.is_visible.load(Ordering::Relaxed) {
            was_visible = false;
            for _ in 0..10 {
                if st.stop.load(Ordering::Relaxed) || st.is_visible.load(Ordering::Relaxed) {
                    break;
                }
                sleep_ms(50);
            }
            continue;
        }
        if !was_visible {
            reader.last_stamp_mono_ns = 0;
            was_visible = true;
        }

        let t0 = now_monotonic_ns();
        if let Some((seq, geom)) = reader.read_latest(&crop_opts, last_seq, true, &mut local_bgra) {
            last_seq = seq;
            let eff_mode = st.opts.input_mode.resolve(geom.src_w, geom.src_h);
            if let Some(ref simhid) = st.simhid {
                simhid.set_geom(geom);
                if !hid_mode_ready {
                    let eff_hwkb = st.opts.resolve_hwkb(eff_mode);
                    simhid.configure_mode(eff_mode, eff_hwkb);
                    if st.opts.auto_orientation && st.opts.init_width != st.opts.init_height {
                        let want_land = st.opts.init_width > st.opts.init_height;
                        let src_land = geom.src_w > geom.src_h;
                        if want_land != src_land {
                            let _ = simhid.send_orientation(want_land);
                        }
                    }
                    hid_mode_ready = true;
                }
            }

            let frame_bytes = (geom.out_w as usize) * (geom.out_h as usize) * 4;
            let mut f = st.frame.lock().unwrap_or_else(|e| e.into_inner());
            f.bgra.clear();
            f.bgra.extend_from_slice(&local_bgra[..frame_bytes]);
            f.width = geom.out_w;
            f.height = geom.out_h;
            f.effective_mode = Some(eff_mode);
            f.last_geom = Some(geom);
            f.frame_seq += 1;
            drop(f);

            push_sdl_event(&st.sdl_alive, st.sdl_frame_event);

            let elapsed = now_monotonic_ns().saturating_sub(t0);
            if elapsed < frame_interval_ns {
                let rem_ms = (frame_interval_ns - elapsed) / 1_000_000;
                if rem_ms > 0 {
                    sleep_ms(rem_ms);
                }
            }
        } else {
            sleep_ms(4);
        }
    }
}

#[must_use]
pub fn compute_fit_rect(win_w: c_int, win_h: c_int, tex_w: u32, tex_h: u32) -> SdlRect {
    if win_w <= 0 || win_h <= 0 || tex_w == 0 || tex_h == 0 {
        return SdlRect {
            x: 0,
            y: 0,
            w: win_w,
            h: win_h,
        };
    }
    let win_aspect = (win_w as f64) / (win_h as f64);
    let tex_aspect = (tex_w as f64) / (tex_h as f64);
    if win_aspect > tex_aspect {
        let w = ((win_h as f64) * tex_aspect + 0.5) as c_int;
        SdlRect {
            x: (win_w - w) / 2,
            y: 0,
            w,
            h: win_h,
        }
    } else {
        let h = ((win_w as f64) / tex_aspect + 0.5) as c_int;
        SdlRect {
            x: 0,
            y: (win_h - h) / 2,
            w: win_w,
            h,
        }
    }
}

pub fn normalize_window_point(
    win: *mut SdlWindow,
    ren: *mut SdlRenderer,
    px: c_int,
    py: c_int,
    tex_w: u32,
    tex_h: u32,
) -> (f64, f64) {
    let mut win_w: c_int = 0;
    let mut win_h: c_int = 0;
    let mut out_w: c_int = 0;
    let mut out_h: c_int = 0;
    unsafe {
        SDL_GetWindowSize(win, &mut win_w, &mut win_h);
        SDL_GetRendererOutputSize(ren, &mut out_w, &mut out_h);
    }
    if out_w <= 0 || out_h <= 0 {
        out_w = win_w;
        out_h = win_h;
    }
    let sx = if win_w > 0 {
        (out_w as f64) / (win_w as f64)
    } else {
        1.0
    };
    let sy = if win_h > 0 {
        (out_h as f64) / (win_h as f64)
    } else {
        1.0
    };
    let dst = compute_fit_rect(out_w, out_h, tex_w, tex_h);
    let rx = (px as f64) * sx;
    let ry = (py as f64) * sy;
    let nx = if dst.w > 0 {
        (rx - (dst.x as f64)) / (dst.w as f64)
    } else {
        0.0
    };
    let ny = if dst.h > 0 {
        (ry - (dst.y as f64)) / (dst.h as f64)
    } else {
        0.0
    };
    (clamp01(nx), clamp01(ny))
}

pub fn normalize_window_fraction(
    win: *mut SdlWindow,
    ren: *mut SdlRenderer,
    fx: f64,
    fy: f64,
    tex_w: u32,
    tex_h: u32,
) -> (f64, f64) {
    let mut win_w: c_int = 0;
    let mut win_h: c_int = 0;
    let mut out_w: c_int = 0;
    let mut out_h: c_int = 0;
    unsafe {
        SDL_GetWindowSize(win, &mut win_w, &mut win_h);
        SDL_GetRendererOutputSize(ren, &mut out_w, &mut out_h);
    }
    if out_w <= 0 || out_h <= 0 {
        out_w = win_w;
        out_h = win_h;
    }
    if out_w <= 0 || out_h <= 0 || tex_w == 0 || tex_h == 0 {
        return (clamp01(fx), clamp01(fy));
    }
    let dst = compute_fit_rect(out_w, out_h, tex_w, tex_h);
    let rx = clamp01(fx) * (out_w as f64);
    let ry = clamp01(fy) * (out_h as f64);
    let nx = if dst.w > 0 {
        (rx - (dst.x as f64)) / (dst.w as f64)
    } else {
        0.0
    };
    let ny = if dst.h > 0 {
        (ry - (dst.y as f64)) / (dst.h as f64)
    } else {
        0.0
    };
    (clamp01(nx), clamp01(ny))
}

fn remap_point_with_geom(geom: Option<SfbrGeom>, wx: f64, wy: f64) -> (f64, f64) {
    let nx = clamp01(wx);
    let ny = clamp01(wy);
    let Some(g) = geom else {
        return (nx, ny);
    };
    let (cx_n, cy_n) = match g.rotate_deg {
        90 => (ny, 1.0 - nx),
        180 => (1.0 - nx, 1.0 - ny),
        270 => (1.0 - ny, nx),
        _ => (nx, ny),
    };
    if g.crop_x == 0 && g.crop_y == 0 && g.crop_w == g.src_w && g.crop_h == g.src_h {
        (clamp01(cx_n), clamp01(cy_n))
    } else {
        (
            clamp01(((g.crop_x as f64) + cx_n * (g.crop_w as f64)) / (g.src_w as f64)),
            clamp01(((g.crop_y as f64) + cy_n * (g.crop_h as f64)) / (g.src_h as f64)),
        )
    }
}

pub fn simhid_send_pinch_touch2(
    simhid: &SimHidClient,
    geom: Option<SfbrGeom>,
    wx: f64,
    wy: f64,
    scale: f64,
) {
    let r0 = 0.12;
    let r1 = clamp_range(r0 * scale, 0.02, 0.45);
    let (x1a, y1a) = remap_point_with_geom(geom, clamp01(wx - r0), wy);
    let (x2a, y2a) = remap_point_with_geom(geom, clamp01(wx + r0), wy);
    let (x1b, y1b) = remap_point_with_geom(geom, clamp01(wx - r1), wy);
    let (x2b, y2b) = remap_point_with_geom(geom, clamp01(wx + r1), wy);

    let _ = simhid.send_screen_line(&format!(
        "touch2 down {x1a:.5} {y1a:.5} {x2a:.5} {y2a:.5}"
    ));
    let _ = simhid.send_screen_line(&format!(
        "touch2 move {x1b:.5} {y1b:.5} {x2b:.5} {y2b:.5}"
    ));
    let _ = simhid.send_screen_line(&format!(
        "touch2 up {x1b:.5} {y1b:.5} {x2b:.5} {y2b:.5}"
    ));
}

pub fn simhid_send_gamepad_button(simhid: &SimHidClient, name: &str, down: bool) {
    let state = if down { "down" } else { "up" };
    let _ = simhid.send_line(&format!("gamepad {name} {state}"));
}

pub fn simhid_send_gamepad_stick(simhid: &SimHidClient, side: &str, x: f64, y: f64) {
    let cx = clamp_range(x, -1.0, 1.0);
    let cy = clamp_range(y, -1.0, 1.0);
    let _ = simhid.send_line(&format!("gamepad stick {side} {cx:.4} {cy:.4}"));
}

pub fn gui_save_current_screenshot(
    st: &GuiSharedState,
    explicit_path: Option<&str>,
    shot_seq: &mut u64,
) -> Option<String> {
    let (copy, w, h) = {
        let f = st.frame.lock().unwrap_or_else(|e| e.into_inner());
        let bytes = (f.width as usize)
            .saturating_mul(f.height as usize)
            .saturating_mul(4);
        if bytes == 0 || f.bgra.len() < bytes {
            return None;
        }
        (f.bgra[..bytes].to_vec(), f.width, f.height)
    };

    let out_path = if let Some(p) = explicit_path.filter(|s| !s.is_empty()) {
        p.to_string()
    } else {
        let rt = env::var("XDG_RUNTIME_DIR")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "/tmp".to_string());
        *shot_seq += 1;
        format!("{rt}/onix-ios-shot-{}-{}.png", std::process::id(), *shot_seq)
    };

    if write_bgra_as_png(Path::new(&out_path), &copy, w, h) {
        Some(out_path)
    } else {
        None
    }
}

pub fn send_json_line(transport: &Option<Arc<Transport>>, val: &Value) {
    if let Some(t) = transport {
        let _ = t.write_line(&format!("{val}\n"));
    }
}

pub fn send_raw_line(transport: &Option<Arc<Transport>>, line: &str) {
    if let Some(t) = transport {
        let _ = t.write_line(line);
    }
}
