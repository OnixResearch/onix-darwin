// SPDX-License-Identifier: Apache-2.0

//! Wayland client runtime state (`WlApp`), shared reader-thread frame queue,
//! SHM/DMA-BUF/curtain/crossfade presentation, and background SFBR/wire reader
//! threads.

use std::env;
use std::os::fd::{AsFd, AsRawFd, OwnedFd, RawFd};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use onix_darwin_core::display_ctl::DisplayCtlClient;
use onix_darwin_core::image::{
    AppIcon, CurtainState, read_trimmed_first_line, render_curtain_bgra,
};
use onix_darwin_core::proto::{
    DmabufMeta, MsgType, ReadStatus, Transport, clamp_range, clamp01, hash_dmabuf_fd_pixels,
    parse_dmabuf_meta, round_nonneg_double,
};
use onix_darwin_core::sfbr::{
    DuoPose, SfbrReader, compose_aspect_fit_bgra, compose_crossfade_bgra,
    compute_aspect_fit_canvas, duo_target_pose_for_dims, resolve_duo_inner_ring_path,
    sample_frame_edge_color, sfbr_expand_height_for_trim,
};
use onix_darwin_core::simhid::{InputMode, SimHidClient, evdev_to_kvk};
use onix_darwin_core::time::{now_monotonic_ns, sleep_ms};
use onix_darwin_core::{
    DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR, MAX_BGRA_PAYLOAD, MAX_DIMENSION,
    MAX_META_PAYLOAD, VSYNC_FALLBACK_NS,
};
use serde_json::json;
use wayland_client::protocol::{
    wl_callback, wl_compositor, wl_data_device, wl_data_device_manager, wl_data_offer,
    wl_keyboard, wl_pointer, wl_seat, wl_shm, wl_surface, wl_touch,
};
use wayland_client::{Connection, QueueHandle};
use wayland_protocols::wp::cursor_shape::v1::client::{
    wp_cursor_shape_device_v1, wp_cursor_shape_manager_v1,
};
use wayland_protocols::wp::fractional_scale::v1::client::{
    wp_fractional_scale_manager_v1, wp_fractional_scale_v1,
};
use wayland_protocols::wp::linux_dmabuf::zv1::client::zwp_linux_dmabuf_v1;
use wayland_protocols::wp::pointer_gestures::zv1::client::{
    zwp_pointer_gesture_pinch_v1, zwp_pointer_gestures_v1,
};
use wayland_protocols::wp::primary_selection::zv1::client::{
    zwp_primary_selection_device_manager_v1, zwp_primary_selection_device_v1,
    zwp_primary_selection_offer_v1,
};
use wayland_protocols::wp::text_input::zv3::client::{
    zwp_text_input_manager_v3, zwp_text_input_v3,
};
use wayland_protocols::wp::viewporter::client::{wp_viewport, wp_viewporter};
use wayland_protocols::xdg::activation::v1::client::xdg_activation_v1;
use wayland_protocols::xdg::decoration::zv1::client::{
    zxdg_decoration_manager_v1, zxdg_toplevel_decoration_v1,
};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};
use wayland_protocols::xdg::toplevel_icon::v1::client::xdg_toplevel_icon_manager_v1;

use crate::cli::CliOpts;
use crate::shm::{BufferTag, ShmSlot};
use crate::xkb::XkbTracker;

#[derive(Debug, Default, Clone)]
pub struct OfferMimeFlags {
    pub has_uri_list: bool,
    pub has_text_utf8: bool,
    pub has_text_plain: bool,
    pub has_image_png: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct DmabufModEntry {
    pub fourcc: u32,
    pub modifier: u64,
}

pub struct PendingDmabuf {
    pub fd: OwnedFd,
    pub width: u32,
    pub height: u32,
    pub meta: DmabufMeta,
}

pub struct SharedFrameState {
    pub suspended: bool,
    pub fast_sfbr_poll: bool,
    pub dynamic_landscape_rot: bool,
    pub orient_dirty: bool,
    pub active_sfbr_ring: String,
    pub sfbr_ring_dirty: bool,

    pub has_pending_bgra: bool,
    pub pending_bgra: Vec<u8>,
    pub pending_bgra_w: u32,
    pub pending_bgra_h: u32,

    pub pending_dmabuf: Option<PendingDmabuf>,

    pub pending_title: Option<String>,
    pub reader_done: bool,
}

impl SharedFrameState {
    #[must_use]
    pub fn new(initial_ring: String) -> Self {
        Self {
            suspended: false,
            fast_sfbr_poll: false,
            dynamic_landscape_rot: false,
            orient_dirty: false,
            active_sfbr_ring: initial_ring,
            sfbr_ring_dirty: false,
            has_pending_bgra: false,
            pending_bgra: Vec::new(),
            pending_bgra_w: 0,
            pending_bgra_h: 0,
            pending_dmabuf: None,
            pending_title: None,
            reader_done: false,
        }
    }
}

pub fn wake_eventfd(efd: RawFd) {
    if efd >= 0 {
        let one: u64 = 1;
        unsafe {
            let _ = libc::write(
                efd,
                (&one as *const u64).cast::<libc::c_void>(),
                std::mem::size_of::<u64>(),
            );
        }
    }
}

pub struct WlApp {
    pub opts: CliOpts,
    pub transport: Option<Arc<Transport>>,
    pub simhid: Option<Arc<SimHidClient>>,
    pub display_ctl: DisplayCtlClient,
    pub shared: Arc<Mutex<SharedFrameState>>,
    pub wake_efd: RawFd,
    pub stop_flag: Arc<AtomicBool>,

    // Wayland globals
    pub compositor: Option<wl_compositor::WlCompositor>,
    pub compositor_version: u32,
    pub shm: Option<wl_shm::WlShm>,
    pub seat: Option<wl_seat::WlSeat>,
    pub seat_version: u32,
    pub data_device_mgr: Option<wl_data_device_manager::WlDataDeviceManager>,
    pub data_device_mgr_version: u32,
    pub xdg_wm_base: Option<xdg_wm_base::XdgWmBase>,
    pub xdg_wm_base_version: u32,
    pub frac_scale_mgr: Option<wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1>,
    pub viewporter: Option<wp_viewporter::WpViewporter>,
    pub dmabuf: Option<zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1>,
    pub dmabuf_version: u32,
    pub dmabuf_mods: Vec<DmabufModEntry>,
    pub dmabuf_has_modifiers: bool,
    pub text_input_mgr: Option<zwp_text_input_manager_v3::ZwpTextInputManagerV3>,
    pub toplevel_icon_mgr: Option<xdg_toplevel_icon_manager_v1::XdgToplevelIconManagerV1>,
    pub decoration_mgr: Option<zxdg_decoration_manager_v1::ZxdgDecorationManagerV1>,
    pub cursor_shape_mgr: Option<wp_cursor_shape_manager_v1::WpCursorShapeManagerV1>,
    pub activation_mgr: Option<xdg_activation_v1::XdgActivationV1>,
    pub primary_sel_mgr:
        Option<zwp_primary_selection_device_manager_v1::ZwpPrimarySelectionDeviceManagerV1>,
    pub pointer_gestures: Option<zwp_pointer_gestures_v1::ZwpPointerGesturesV1>,

    // Surface & shell objects
    pub surface: Option<wl_surface::WlSurface>,
    pub xdg_surface: Option<xdg_surface::XdgSurface>,
    pub xdg_toplevel: Option<xdg_toplevel::XdgToplevel>,
    pub toplevel_decoration: Option<zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1>,
    pub frac_scale: Option<wp_fractional_scale_v1::WpFractionalScaleV1>,
    pub viewport: Option<wp_viewport::WpViewport>,
    pub text_input: Option<zwp_text_input_v3::ZwpTextInputV3>,
    pub data_device: Option<wl_data_device::WlDataDevice>,
    pub primary_dev: Option<zwp_primary_selection_device_v1::ZwpPrimarySelectionDeviceV1>,

    // Seat devices
    pub pointer: Option<wl_pointer::WlPointer>,
    pub cursor_shape_dev: Option<wp_cursor_shape_device_v1::WpCursorShapeDeviceV1>,
    pub pinch_gesture: Option<zwp_pointer_gesture_pinch_v1::ZwpPointerGesturePinchV1>,
    pub keyboard: Option<wl_keyboard::WlKeyboard>,
    pub touch: Option<wl_touch::WlTouch>,
    pub xkb: XkbTracker,

    // Input state
    pub pointer_entered: bool,
    pub pointer_enter_serial: u32,
    pub pointer_x: f64,
    pub pointer_y: f64,
    pub pointer_buttons: u32,
    pub suppress_middle_release: bool,

    pub has_pending_axis: bool,
    pub pending_axis_dx: f64,
    pub pending_axis_dy: f64,
    pub has_pending_v120: bool,
    pub pending_v120_dx: f64,
    pub pending_v120_dy: f64,

    pub pinch_active: bool,
    pub pinch_fingers: u32,
    pub pinch_last_scale: f64,

    pub touch_x: f64,
    pub touch_y: f64,
    pub active_touch_id: Option<i32>,

    pub key_mods: u32,
    pub pressed_keys: Vec<u32>,
    pub suppressed_keys: Vec<u32>,
    pub text_input_focused: bool,
    pub ime_pending_commit: Option<String>,

    // DnD / clipboard / primary selection
    pub dnd_offer: Option<(wl_data_offer::WlDataOffer, Arc<Mutex<OfferMimeFlags>>)>,
    pub dnd_serial: u32,
    pub drop_counter: u64,
    pub clipboard_offer: Option<(wl_data_offer::WlDataOffer, Arc<Mutex<OfferMimeFlags>>)>,
    pub primary_offer: Option<(
        zwp_primary_selection_offer_v1::ZwpPrimarySelectionOfferV1,
        Arc<Mutex<OfferMimeFlags>>,
    )>,

    // Window & Niri-smooth resize transaction state
    pub win_w: i32,
    pub win_h: i32,
    pub scale_120: u32,
    pub configured: bool,
    pub activation_applied_on_map: bool,
    pub closed: bool,
    pub in_resizing: bool,
    pub pending_resize_ack: bool,
    pub resize_just_changed: bool,
    pub pending_resize_serial: u32,
    pub pending_resize_deadline_ns: u64,
    pub resize_target_w: u32,
    pub resize_target_h: u32,

    pub xfade_prev_bgra: Vec<u8>,
    pub xfade_prev_w: u32,
    pub xfade_prev_h: u32,
    pub xfade_start_ns: u64,
    pub xfade_active: bool,

    // VSync
    pub frame_cb: Option<wl_callback::WlCallback>,
    pub frame_pending: bool,
    pub frame_cb_armed_ns: u64,

    // Icon & curtain
    pub app_icon: AppIcon,
    pub icon_shm: ShmSlot,
    pub curtain: CurtainState,
    pub curtain_drawn_for_state: bool,
    pub curtain_drawn_w: i32,
    pub curtain_drawn_h: i32,

    // Content & presentation
    pub has_first_frame: bool,
    pub last_frame_w: u32,
    pub last_frame_h: u32,
    pub attached_buf_w: u32,
    pub attached_buf_h: u32,
    pub applied_buffer_scale: u32,
    pub content_x0: f64,
    pub content_y0: f64,
    pub content_w: f64,
    pub content_h: f64,
    pub need_recompose: bool,
    pub effective_mode: InputMode,
    pub effective_hwkb: bool,
    pub effective_hide_cursor: bool,
    pub last_orient_landscape: bool,
    pub has_last_orient: bool,
    pub shot_counter: u64,
    pub current_title: String,

    pub shm_slots: [ShmSlot; 2],
    pub last_bgra: Vec<u8>,
    pub last_bgra_w: u32,
    pub last_bgra_h: u32,

    pub duo_pose: DuoPose,
    pub duo_hinge_commands_sent: u64,
}

impl WlApp {
    pub fn wake(&self) {
        wake_eventfd(self.wake_efd);
    }

    #[must_use]
    pub fn logical_surface_dims(&self) -> (f64, f64) {
        if self.viewport.is_none() && self.attached_buf_w > 0 && self.attached_buf_h > 0 {
            let scale = self.applied_buffer_scale.max(1) as f64;
            (
                (self.attached_buf_w as f64) / scale,
                (self.attached_buf_h as f64) / scale,
            )
        } else {
            (self.win_w.max(0) as f64, self.win_h.max(0) as f64)
        }
    }

    #[must_use]
    pub fn surface_to_content_norm(&self, sx: f64, sy: f64) -> (f64, f64) {
        let (surf_w, surf_h) = self.logical_surface_dims();
        let ux = if surf_w > 0.0 { sx / surf_w } else { 0.0 };
        let uy = if surf_h > 0.0 { sy / surf_h } else { 0.0 };
        let cw = if self.content_w > 1e-6 {
            self.content_w
        } else {
            1.0
        };
        let ch = if self.content_h > 1e-6 {
            self.content_h
        } else {
            1.0
        };
        (
            clamp01((ux - self.content_x0) / cw),
            clamp01((uy - self.content_y0) / ch),
        )
    }

    pub fn release_all_pressed_keys(&mut self) {
        let keys = std::mem::take(&mut self.pressed_keys);
        self.suppressed_keys.clear();
        self.key_mods = 0;
        let _ = self.xkb.update_modifiers(0, 0, 0, 0);
        for key in keys {
            let kvk = evdev_to_kvk(key);
            if let Some(ref hid) = self.simhid {
                if let Some(k) = kvk {
                    hid.send_key(k, false);
                }
            } else if let Some(ref t) = self.transport {
                let kc = kvk.unwrap_or(key as i32);
                let line = format!(
                    "{}\n",
                    json!({
                        "type": "key_up",
                        "keycode": kc,
                        "mods": 0,
                    })
                );
                let _ = t.write_line(&line);
            }
        }
    }

    pub fn release_active_touch(&mut self) {
        if self.active_touch_id.take().is_some() {
            if let Some(ref hid) = self.simhid {
                hid.send_touch_button(false, self.touch_x, self.touch_y);
            } else if let Some(ref t) = self.transport {
                let _ = t.write_line(&format!(
                    "{{\"type\":\"mouse_up\",\"button\":1,\"x\":{:.5},\"y\":{:.5}}}\n",
                    self.touch_x, self.touch_y
                ));
            }
        }
    }

    pub fn emit_action(&self, action: &str, extra_path: Option<&str>) {
        let Some(ref t) = self.transport else {
            return;
        };
        let line = match extra_path.filter(|s| !s.is_empty()) {
            Some(p) => format!("{}\n", json!({"type": "action", "action": action, "path": p})),
            None => format!("{}\n", json!({"type": "action", "action": action})),
        };
        let _ = t.write_line(&line);
    }

    pub fn emit_text_commit(&self, text: &str) {
        if text.is_empty() {
            return;
        }
        if let Some(ref t) = self.transport {
            let line = format!("{}\n", json!({"type": "text", "text": text}));
            let _ = t.write_line(&line);
        }
    }

    pub fn apply_cursor_visibility(&self) {
        let Some(ref pointer) = self.pointer else {
            return;
        };
        if !self.pointer_entered {
            return;
        }
        if self.effective_hide_cursor {
            pointer.set_cursor(self.pointer_enter_serial, None, 0, 0);
            return;
        }
        if self.opts.native_cursor_shape
            && let Some(ref csd) = self.cursor_shape_dev
        {
            let shape = if self.text_input_focused {
                wp_cursor_shape_device_v1::Shape::Text
            } else if self.effective_mode == InputMode::Pointer && (self.pointer_buttons & 1) != 0 {
                wp_cursor_shape_device_v1::Shape::Pointer
            } else {
                wp_cursor_shape_device_v1::Shape::Default
            };
            csd.set_shape(self.pointer_enter_serial, shape);
        }
    }

    pub fn attach_pointer_extensions(&mut self, qh: &QueueHandle<Self>) {
        let Some(ref pointer) = self.pointer else {
            return;
        };
        if self.cursor_shape_dev.is_none()
            && let Some(ref mgr) = self.cursor_shape_mgr
        {
            self.cursor_shape_dev = Some(mgr.get_pointer(pointer, qh, ()));
        }
        if self.pinch_gesture.is_none()
            && let Some(ref pg) = self.pointer_gestures
        {
            self.pinch_gesture = Some(pg.get_pinch_gesture(pointer, qh, ()));
        }
    }

    #[must_use]
    pub fn dmabuf_modifier_supported(&self, fourcc: u32, modifier: u64) -> bool {
        if self.dmabuf.is_none() || self.dmabuf_version < 2 {
            return false;
        }
        if self.dmabuf_mods.is_empty() {
            return modifier == DRM_FORMAT_MOD_LINEAR;
        }
        self.dmabuf_mods.iter().any(|entry| {
            entry.fourcc == fourcc
                && (entry.modifier == modifier
                    || (modifier == DRM_FORMAT_MOD_LINEAR
                        && entry.modifier == DRM_FORMAT_MOD_INVALID))
        })
    }

    pub fn arm_frame_callback(&mut self, qh: &QueueHandle<Self>) {
        let Some(ref surface) = self.surface else {
            return;
        };
        if let Some(old) = self.frame_cb.take() {
            drop(old);
        }
        let cb = surface.frame(qh, ());
        self.frame_cb = Some(cb);
        self.frame_pending = true;
        self.frame_cb_armed_ns = now_monotonic_ns();
    }

    #[must_use]
    pub fn vsync_ready(&self) -> bool {
        if !self.frame_pending {
            return true;
        }
        now_monotonic_ns().saturating_sub(self.frame_cb_armed_ns) >= VSYNC_FALLBACK_NS
    }

    pub fn apply_toplevel_icon(&mut self, qh: &QueueHandle<Self>) {
        let (Some(mgr), Some(toplevel), Some(shm)) = (
            self.toplevel_icon_mgr.clone(),
            self.xdg_toplevel.clone(),
            self.shm.clone(),
        ) else {
            return;
        };
        if !self.app_icon.loaded
            || self.app_icon.bgra.is_empty()
            || self.app_icon.width == 0
            || self.app_icon.height == 0
        {
            return;
        }
        let src_w = self.app_icon.width;
        let src_h = self.app_icon.height;
        let mut side = src_w.max(src_h);
        if side > 256 {
            side = 128;
        }
        if side == 0 {
            return;
        }

        if !self
            .icon_shm
            .ensure(&shm, qh, side, side, wl_shm::Format::Argb8888, BufferTag::Icon)
        {
            return;
        }

        let mut dst_w = side;
        let mut dst_h = side;
        if src_w > src_h {
            dst_h = (((side as u64) * (src_h as u64)) / (src_w as u64)).max(1) as u32;
        } else if src_h > src_w {
            dst_w = (((side as u64) * (src_w as u64)) / (src_h as u64)).max(1) as u32;
        }
        let ox = (side - dst_w) / 2;
        let oy = (side - dst_h) / 2;

        if let Some(dst) = self.icon_shm.as_mut_slice() {
            dst.fill(0);
            for dy in 0..dst_h {
                let sy = ((((dy as u64) * (src_h as u64)) / (dst_h as u64)) as u32).min(src_h - 1);
                for dx in 0..dst_w {
                    let sx =
                        ((((dx as u64) * (src_w as u64)) / (dst_w as u64)) as u32).min(src_w - 1);
                    let s_off = ((sy as usize) * (src_w as usize) + (sx as usize)) * 4;
                    let d_off = (((oy + dy) as usize) * (side as usize) + ((ox + dx) as usize)) * 4;
                    let a = self.app_icon.bgra[s_off + 3] as u32;
                    dst[d_off] = ((self.app_icon.bgra[s_off] as u32 * a + 127) / 255) as u8;
                    dst[d_off + 1] = ((self.app_icon.bgra[s_off + 1] as u32 * a + 127) / 255) as u8;
                    dst[d_off + 2] = ((self.app_icon.bgra[s_off + 2] as u32 * a + 127) / 255) as u8;
                    dst[d_off + 3] = a as u8;
                }
            }
        }

        if let Some(ref buf) = self.icon_shm.buffer {
            let icon = mgr.create_icon(qh, ());
            icon.add_buffer(buf, 1);
            mgr.set_icon(&toplevel, Some(&icon));
            icon.destroy();
        }
    }

    fn read_runtime_activation_token(&self) -> Option<String> {
        if let Ok(xdg_rt) = env::var("XDG_RUNTIME_DIR")
            && !xdg_rt.is_empty()
        {
            let keys = [
                Some(self.opts.resolved_app_id.as_str()),
                self.opts.app_bundle_id.as_deref(),
            ];
            for key in keys.into_iter().flatten() {
                if key.is_empty() {
                    continue;
                }
                let p = format!("{xdg_rt}/onix-ios-{key}.activation-token");
                if let Some(tok) = read_trimmed_first_line(Path::new(&p))
                    && !tok.is_empty()
                {
                    return Some(tok);
                }
            }
        }
        self.opts
            .activation_token
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
    }

    pub fn apply_activation(&self, check_runtime_file: bool) {
        let (Some(mgr), Some(surface)) = (self.activation_mgr.as_ref(), self.surface.as_ref())
        else {
            return;
        };
        let tok = if check_runtime_file {
            self.read_runtime_activation_token()
        } else {
            self.opts
                .activation_token
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
        };
        if let Some(token) = tok {
            mgr.activate(token, surface);
        }
    }

    pub fn apply_viewport_and_scale(&mut self, buf_w: u32, buf_h: u32) {
        let Some(ref surface) = self.surface else {
            return;
        };
        if buf_w == 0 || buf_h == 0 {
            return;
        }
        let dst_w = if self.win_w > 0 {
            self.win_w
        } else {
            buf_w as i32
        };
        let dst_h = if self.win_h > 0 {
            self.win_h
        } else {
            buf_h as i32
        };

        if let Some(ref vp) = self.viewport {
            surface.set_buffer_scale(1);
            self.applied_buffer_scale = 1;
            vp.set_source(0.0, 0.0, buf_w as f64, buf_h as f64);
            vp.set_destination(dst_w, dst_h);
        } else {
            let mut int_scale = ((self.scale_120 + 60) / 120).max(1);
            if int_scale > 1 && (!buf_w.is_multiple_of(int_scale) || !buf_h.is_multiple_of(int_scale)) {
                int_scale = 1;
            }
            surface.set_buffer_scale(int_scale as i32);
            self.applied_buffer_scale = int_scale;
        }
    }

    pub fn damage_surface(&self, surface: &wl_surface::WlSurface, buf_w: u32, buf_h: u32) {
        if self.compositor_version >= 4 {
            surface.damage_buffer(0, 0, buf_w as i32, buf_h as i32);
        } else {
            let (lw, lh) = self.logical_surface_dims();
            let dw = if lw > 0.0 { lw.ceil() as i32 } else { buf_w as i32 };
            let dh = if lh > 0.0 { lh.ceil() as i32 } else { buf_h as i32 };
            surface.damage(0, 0, dw, dh);
        }
    }

    pub fn on_frame_dimensions(&mut self, w: u32, h: u32) {
        self.last_frame_w = w;
        self.last_frame_h = h;
        if !self.has_first_frame {
            self.has_first_frame = true;
            self.effective_mode = self.opts.input_mode.resolve(w, h);
            self.effective_hwkb = self.opts.resolve_hwkb(self.effective_mode);
            self.effective_hide_cursor = self.opts.resolve_hide_host_cursor(self.effective_mode);
            if let Some(ref hid) = self.simhid {
                hid.configure_mode(self.effective_mode, self.effective_hwkb);
            }
            self.apply_cursor_visibility();
        }
    }

    pub fn begin_resize_crossfade(&mut self) {
        if self.last_bgra.is_empty() || self.last_bgra_w == 0 || self.last_bgra_h == 0 {
            return;
        }
        self.xfade_prev_bgra.clear();
        self.xfade_prev_bgra.extend_from_slice(&self.last_bgra);
        self.xfade_prev_w = self.last_bgra_w;
        self.xfade_prev_h = self.last_bgra_h;
        self.xfade_start_ns = now_monotonic_ns();
        self.xfade_active = true;
    }

    pub fn present_curtain(&mut self, conn: &Connection, qh: &QueueHandle<Self>) {
        let (Some(surface), Some(shm)) = (self.surface.clone(), self.shm.clone()) else {
            return;
        };
        let w = (if self.win_w > 0 { self.win_w as u32 } else { 430 }).min(MAX_DIMENSION);
        let h = (if self.win_h > 0 { self.win_h as u32 } else { 932 }).min(MAX_DIMENSION);

        let slot_idx = if !self.shm_slots[0].busy {
            0
        } else if !self.shm_slots[1].busy {
            1
        } else {
            0
        };
        if !self.shm_slots[slot_idx].ensure(
            &shm,
            qh,
            w,
            h,
            wl_shm::Format::Xrgb8888,
            BufferTag::ShmSlot(slot_idx),
        ) {
            return;
        }

        if let Some(buf) = self.shm_slots[slot_idx].as_mut_slice() {
            render_curtain_bgra(
                buf,
                w,
                h,
                self.opts.curtain_r,
                self.opts.curtain_g,
                self.opts.curtain_b,
                &self.app_icon,
            );
        }

        self.shm_slots[slot_idx].busy = true;
        self.content_x0 = 0.0;
        self.content_y0 = 0.0;
        self.content_w = 1.0;
        self.content_h = 1.0;
        self.need_recompose = false;
        self.apply_viewport_and_scale(w, h);
        if let Some(ref wl_buf) = self.shm_slots[slot_idx].buffer {
            surface.attach(Some(wl_buf), 0, 0);
        }
        self.attached_buf_w = w;
        self.attached_buf_h = h;
        self.damage_surface(&surface, w, h);
        self.arm_frame_callback(qh);
        surface.commit();
        let _ = conn.flush();
        self.curtain_drawn_for_state = true;
        self.curtain_drawn_w = w as i32;
        self.curtain_drawn_h = h as i32;
    }

    pub fn present_bgra(
        &mut self,
        conn: &Connection,
        qh: &QueueHandle<Self>,
        bgra: &[u8],
        w: u32,
        h: u32,
        update_last_bgra: bool,
    ) {
        let (Some(surface), Some(shm)) = (self.surface.clone(), self.shm.clone()) else {
            return;
        };
        if w == 0 || h == 0 || bgra.len() < (w as usize) * (h as usize) * 4 {
            return;
        }

        let mut layout = compute_aspect_fit_canvas(w, h, self.win_w, self.win_h, self.opts.stretch);
        let slot_idx = if !self.shm_slots[0].busy {
            0
        } else if !self.shm_slots[1].busy {
            1
        } else {
            0
        };
        if !self.shm_slots[slot_idx].ensure(
            &shm,
            qh,
            layout.canvas_w,
            layout.canvas_h,
            wl_shm::Format::Xrgb8888,
            BufferTag::ShmSlot(slot_idx),
        ) {
            layout = compute_aspect_fit_canvas(w, h, self.win_w, self.win_h, true);
            if !self.shm_slots[slot_idx].ensure(
                &shm,
                qh,
                layout.canvas_w,
                layout.canvas_h,
                wl_shm::Format::Xrgb8888,
                BufferTag::ShmSlot(slot_idx),
            ) {
                return;
            }
        }

        let mut fill_rgb = (self.opts.curtain_r, self.opts.curtain_g, self.opts.curtain_b);
        if self.display_ctl.sock_path.is_some()
            && (layout.canvas_w != w || layout.canvas_h != h)
            && let Some(edge) = sample_frame_edge_color(bgra, w, h)
        {
            fill_rgb = edge;
        }

        if let Some(dst) = self.shm_slots[slot_idx].as_mut_slice() {
            compose_aspect_fit_bgra(dst, &layout, bgra, w, h, fill_rgb);
            if self.xfade_active
                && !self.xfade_prev_bgra.is_empty()
                && self.xfade_prev_w > 0
                && self.xfade_prev_h > 0
            {
                let el = now_monotonic_ns().saturating_sub(self.xfade_start_ns);
                if el >= 140_000_000 {
                    self.xfade_active = false;
                } else {
                    let t = (el as f64) / 140_000_000.0;
                    let inv = 1.0 - t;
                    compose_crossfade_bgra(
                        dst,
                        layout.canvas_w,
                        layout.canvas_h,
                        &self.xfade_prev_bgra,
                        self.xfade_prev_w,
                        self.xfade_prev_h,
                        1.0 - inv * inv * inv,
                    );
                }
            }
        }

        if update_last_bgra {
            let bytes = (w as usize) * (h as usize) * 4;
            self.last_bgra.clear();
            self.last_bgra.extend_from_slice(&bgra[..bytes]);
            self.last_bgra_w = w;
            self.last_bgra_h = h;
        }

        self.content_x0 = layout.content_x0;
        self.content_y0 = layout.content_y0;
        self.content_w = layout.content_w;
        self.content_h = layout.content_h;
        self.need_recompose = false;

        self.on_frame_dimensions(w, h);
        if self.opts.verbose
            && (layout.canvas_w != self.attached_buf_w || layout.canvas_h != self.attached_buf_h)
        {
            eprintln!(
                "onix-ios-window-wl: present frame={w}x{h} canvas={}x{} win={}x{} content=({:.4},{:.4} {:.4}x{:.4}) stretch={}",
                layout.canvas_w,
                layout.canvas_h,
                self.win_w,
                self.win_h,
                layout.content_x0,
                layout.content_y0,
                layout.content_w,
                layout.content_h,
                if self.opts.stretch { "yes" } else { "no" }
            );
        }

        self.shm_slots[slot_idx].busy = true;
        self.apply_viewport_and_scale(layout.canvas_w, layout.canvas_h);
        if let Some(ref wl_buf) = self.shm_slots[slot_idx].buffer {
            surface.attach(Some(wl_buf), 0, 0);
        }
        self.attached_buf_w = layout.canvas_w;
        self.attached_buf_h = layout.canvas_h;
        self.damage_surface(&surface, layout.canvas_w, layout.canvas_h);
        self.arm_frame_callback(qh);
        surface.commit();
        let _ = conn.flush();
    }

    pub fn present_dmabuf(
        &mut self,
        conn: &Connection,
        qh: &QueueHandle<Self>,
        pending: PendingDmabuf,
    ) {
        let Some(surface) = self.surface.clone() else {
            return;
        };
        let w = pending.width;
        let h = pending.height;
        if w == 0 || h == 0 {
            return;
        }

        if self.dmabuf_modifier_supported(pending.meta.fourcc, pending.meta.modifier)
            && let Some(ref dmabuf) = self.dmabuf
        {
            let params = dmabuf.create_params(qh, ());
            let mod_hi = (pending.meta.modifier >> 32) as u32;
            let mod_lo = (pending.meta.modifier & 0xFFFF_FFFF) as u32;
            params.add(
                pending.fd.as_fd(),
                0,
                pending.meta.offset,
                pending.meta.stride,
                mod_hi,
                mod_lo,
            );
            let buf = params.create_immed(
                w as i32,
                h as i32,
                pending.meta.fourcc,
                wayland_protocols::wp::linux_dmabuf::zv1::client::zwp_linux_buffer_params_v1::Flags::empty(),
                qh,
                BufferTag::Dmabuf,
            );
            params.destroy();

            self.content_x0 = 0.0;
            self.content_y0 = 0.0;
            self.content_w = 1.0;
            self.content_h = 1.0;
            self.need_recompose = false;
            self.on_frame_dimensions(w, h);
            self.apply_viewport_and_scale(w, h);
            surface.attach(Some(&buf), 0, 0);
            self.attached_buf_w = w;
            self.attached_buf_h = h;
            self.damage_surface(&surface, w, h);
            self.arm_frame_callback(qh);
            surface.commit();
            let _ = conn.flush();
            return;
        }

        // Seamless wl_shm fallback when compositor lacks zwp_linux_dmabuf_v1 or rejects modifier
        let mut tmp = Vec::new();
        if hash_dmabuf_fd_pixels(
            pending.fd.as_raw_fd(),
            w,
            h,
            &pending.meta,
            Some(&mut tmp),
        )
        .is_some()
            && !tmp.is_empty()
        {
            self.present_bgra(conn, qh, &tmp, w, h, true);
        }
    }

    pub fn schedule_dynamic_resize(&mut self) {
        if self.win_w <= 0 || self.win_h <= 0 {
            return;
        }
        let scale = clamp_range((self.scale_120 as f64) / 120.0, 0.5, 4.0);
        let eff_scale = if self.opts.min_display_scale > 0.0 && scale < self.opts.min_display_scale
        {
            clamp_range(self.opts.min_display_scale, 0.5, 4.0)
        } else {
            scale
        };
        let mut phys_w = round_nonneg_double((self.win_w as f64) * eff_scale) as u32;
        let mut phys_h = round_nonneg_double((self.win_h as f64) * eff_scale) as u32;
        if self.opts.min_display_scale > 0.0 {
            if (phys_w & 1) != 0 {
                phys_w += 1;
            }
            if (phys_h & 1) != 0 {
                phys_h += 1;
            }
        }
        phys_w = phys_w.clamp(16, MAX_DIMENSION);
        phys_h = phys_h.clamp(16, MAX_DIMENSION);

        self.resize_target_w = phys_w;
        self.resize_target_h = phys_h;

        if self.display_ctl.sock_path.is_some() {
            let dyn_land = self
                .shared
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .dynamic_landscape_rot;
            let crop_opts = self.opts.sfbr_crop_opts(dyn_land);
            let ctl_h = sfbr_expand_height_for_trim(&crop_opts, phys_w, phys_h);
            self.display_ctl.schedule(phys_w, ctl_h, eff_scale);
            if !self.in_resizing {
                self.display_ctl.deadline_mono_ns = 0;
            } else if self.display_ctl.debounce_ms > 60 {
                self.display_ctl.deadline_mono_ns = now_monotonic_ns().saturating_add(60_000_000);
            }
        }

        if self.opts.duo_auto_fold {
            let next_pose =
                duo_target_pose_for_dims(self.win_w as u32, self.win_h as u32, self.duo_pose);
            if next_pose != self.duo_pose {
                self.duo_pose = next_pose;
                if let Some(ref hid) = self.simhid {
                    if hid.send_duo_pose(next_pose) {
                        self.duo_hinge_commands_sent += 1;
                    }
                    hid.set_display_id(if next_pose == DuoPose::Unfolded {
                        2
                    } else {
                        self.opts.display_id
                    });
                }
                if let Some(ref base_ring) = self.opts.sfbr_ring_path {
                    let next_ring = if next_pose == DuoPose::Unfolded {
                        resolve_duo_inner_ring_path(
                            Some(base_ring.as_str()),
                            self.opts.sfbr_ring_inner_path.as_deref(),
                            self.opts.duo_auto_fold,
                        )
                        .unwrap_or_else(|| base_ring.clone())
                    } else {
                        base_ring.clone()
                    };
                    if let Ok(mut sh) = self.shared.lock() {
                        sh.active_sfbr_ring = next_ring.clone();
                        sh.sfbr_ring_dirty = true;
                    }
                    if self.opts.verbose {
                        eprintln!(
                            "onix-ios-window-wl: duo auto-fold -> {} (ring={next_ring})",
                            next_pose.as_str()
                        );
                    }
                }
            }
        }
    }
}

pub fn wire_reader_thread(
    transport: Arc<Transport>,
    shared: Arc<Mutex<SharedFrameState>>,
    stop: Arc<AtomicBool>,
    wake_efd: RawFd,
    verbose: bool,
) {
    let mut payload = Vec::<u8>::new();
    while !stop.load(Ordering::Relaxed) {
        let (hdr, hdr_fd) = match transport.read_header(Some(&stop)) {
            Ok(Some(v)) => v,
            Ok(None) => break,
            Err(e) => {
                if verbose {
                    eprintln!("onix-ios-window-wl: reader error: {e}");
                }
                break;
            }
        };

        let max_len = if hdr.msg_type == MsgType::MetaJson {
            MAX_META_PAYLOAD
        } else {
            MAX_BGRA_PAYLOAD
        };
        if (hdr.payload_len as usize) > max_len {
            break;
        }
        payload.resize(hdr.payload_len as usize, 0);
        let payload_fd = if hdr.payload_len > 0 {
            match transport.read_exact(&mut payload, Some(&stop)) {
                Ok((ReadStatus::Ok, fd)) => fd,
                Ok((ReadStatus::Eof, _)) | Err(_) => break,
            }
        } else {
            None
        };
        let dmabuf_fd = hdr_fd.or(payload_fd);

        match hdr.msg_type {
            MsgType::FrameBgra => {
                drop(dmabuf_fd);
                let expected = (hdr.width as u64) * (hdr.height as u64) * 4;
                if hdr.width > 0
                    && hdr.height > 0
                    && hdr.width <= MAX_DIMENSION
                    && hdr.height <= MAX_DIMENSION
                    && (hdr.payload_len as u64) == expected
                {
                    let mut sh = shared.lock().unwrap_or_else(|e| e.into_inner());
                    sh.pending_bgra.clear();
                    sh.pending_bgra.extend_from_slice(&payload);
                    sh.pending_bgra_w = hdr.width;
                    sh.pending_bgra_h = hdr.height;
                    sh.has_pending_bgra = true;
                    drop(sh);
                    wake_eventfd(wake_efd);
                }
            }
            MsgType::FrameDmabufFd => {
                if let Some(fd) = dmabuf_fd
                    && hdr.width > 0
                    && hdr.height > 0
                    && hdr.width <= MAX_DIMENSION
                    && hdr.height <= MAX_DIMENSION
                {
                    let meta = parse_dmabuf_meta(&String::from_utf8_lossy(&payload), hdr.width);
                    let mut sh = shared.lock().unwrap_or_else(|e| e.into_inner());
                    sh.pending_dmabuf = Some(PendingDmabuf {
                        fd,
                        width: hdr.width,
                        height: hdr.height,
                        meta,
                    });
                    drop(sh);
                    wake_eventfd(wake_efd);
                }
            }
            MsgType::MetaJson => {
                drop(dmabuf_fd);
                if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&payload)
                    && let Some(t) = v.get("title").and_then(serde_json::Value::as_str)
                    && !t.is_empty()
                {
                    let mut sh = shared.lock().unwrap_or_else(|e| e.into_inner());
                    sh.pending_title = Some(t.to_string());
                    drop(sh);
                    wake_eventfd(wake_efd);
                }
            }
            MsgType::FrameJpeg | MsgType::Unknown(_) => {
                drop(dmabuf_fd);
            }
        }
    }
    shared
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .reader_done = true;
    wake_eventfd(wake_efd);
}

pub fn sfbr_reader_thread(
    opts: CliOpts,
    simhid: Option<Arc<SimHidClient>>,
    shared: Arc<Mutex<SharedFrameState>>,
    stop: Arc<AtomicBool>,
    wake_efd: RawFd,
) {
    let mut current_ring = {
        let mut sh = shared.lock().unwrap_or_else(|e| e.into_inner());
        sh.sfbr_ring_dirty = false;
        sh.active_sfbr_ring.clone()
    };
    let mut reader = SfbrReader::new(&current_ring);
    let mut local_bgra = Vec::<u8>::new();
    let mut last_seq = 0u64;
    let poll_ms = if opts.fps > 0 {
        (1000 / opts.fps as u64).max(2)
    } else {
        16
    };

    while !stop.load(Ordering::Relaxed) {
        let (is_suspended, dyn_land, fast_poll, orient_changed, swap_ring) = {
            let mut sh = shared.lock().unwrap_or_else(|e| e.into_inner());
            let oc = sh.orient_dirty;
            sh.orient_dirty = false;
            let sr = if sh.sfbr_ring_dirty {
                sh.sfbr_ring_dirty = false;
                Some(sh.active_sfbr_ring.clone())
            } else {
                None
            };
            (sh.suspended, sh.dynamic_landscape_rot, sh.fast_sfbr_poll, oc, sr)
        };

        if let Some(next_ring) = swap_ring
            && next_ring != current_ring
        {
            current_ring = next_ring;
            reader.switch_path(&current_ring);
            last_seq = 0;
        }
        if orient_changed {
            last_seq = 0;
        }

        if is_suspended {
            reader.last_stamp_mono_ns = 0;
            sleep_ms(100);
            continue;
        }

        let crop_opts = opts.sfbr_crop_opts(dyn_land);
        if let Some((seq, geom)) = reader.read_latest(&crop_opts, last_seq, true, &mut local_bgra) {
            last_seq = seq;
            if let Some(ref hid) = simhid {
                hid.set_geom(geom);
            }
            let bytes = (geom.out_w as usize) * (geom.out_h as usize) * 4;
            let mut sh = shared.lock().unwrap_or_else(|e| e.into_inner());
            sh.pending_bgra.clear();
            sh.pending_bgra.extend_from_slice(&local_bgra[..bytes]);
            sh.pending_bgra_w = geom.out_w;
            sh.pending_bgra_h = geom.out_h;
            sh.has_pending_bgra = true;
            drop(sh);
            wake_eventfd(wake_efd);
        } else {
            sleep_ms(if fast_poll { 4 } else { poll_ms });
        }
    }

    shared
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .reader_done = true;
    wake_eventfd(wake_efd);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::os::unix::net::UnixListener;

    fn make_test_app(simhid: Option<Arc<SimHidClient>>) -> WlApp {
        WlApp {
            opts: CliOpts::default(),
            transport: None,
            simhid,
            display_ctl: DisplayCtlClient::new(None, 0, 75),
            shared: Arc::new(Mutex::new(SharedFrameState::new(String::new()))),
            wake_efd: -1,
            stop_flag: Arc::new(AtomicBool::new(false)),
            compositor: None,
            compositor_version: 4,
            shm: None,
            seat: None,
            seat_version: 5,
            data_device_mgr: None,
            data_device_mgr_version: 3,
            xdg_wm_base: None,
            xdg_wm_base_version: 6,
            frac_scale_mgr: None,
            viewporter: None,
            dmabuf: None,
            dmabuf_version: 0,
            dmabuf_mods: Vec::new(),
            dmabuf_has_modifiers: false,
            text_input_mgr: None,
            toplevel_icon_mgr: None,
            decoration_mgr: None,
            cursor_shape_mgr: None,
            activation_mgr: None,
            primary_sel_mgr: None,
            pointer_gestures: None,
            surface: None,
            xdg_surface: None,
            xdg_toplevel: None,
            toplevel_decoration: None,
            frac_scale: None,
            viewport: None,
            text_input: None,
            data_device: None,
            primary_dev: None,
            pointer: None,
            cursor_shape_dev: None,
            pinch_gesture: None,
            keyboard: None,
            touch: None,
            xkb: XkbTracker::new(),
            pointer_entered: false,
            pointer_enter_serial: 0,
            pointer_x: 0.0,
            pointer_y: 0.0,
            pointer_buttons: 0,
            suppress_middle_release: false,
            has_pending_axis: false,
            pending_axis_dx: 0.0,
            pending_axis_dy: 0.0,
            has_pending_v120: false,
            pending_v120_dx: 0.0,
            pending_v120_dy: 0.0,
            pinch_active: false,
            pinch_fingers: 0,
            pinch_last_scale: 1.0,
            touch_x: 0.0,
            touch_y: 0.0,
            active_touch_id: None,
            key_mods: 0,
            pressed_keys: Vec::new(),
            suppressed_keys: Vec::new(),
            text_input_focused: false,
            ime_pending_commit: None,
            dnd_offer: None,
            dnd_serial: 0,
            drop_counter: 0,
            clipboard_offer: None,
            primary_offer: None,
            win_w: 430,
            win_h: 932,
            scale_120: 120,
            configured: false,
            activation_applied_on_map: false,
            closed: false,
            in_resizing: false,
            pending_resize_ack: false,
            resize_just_changed: false,
            pending_resize_serial: 0,
            pending_resize_deadline_ns: 0,
            resize_target_w: 0,
            resize_target_h: 0,
            xfade_prev_bgra: Vec::new(),
            xfade_prev_w: 0,
            xfade_prev_h: 0,
            xfade_start_ns: 0,
            xfade_active: false,
            frame_cb: None,
            frame_pending: false,
            frame_cb_armed_ns: 0,
            app_icon: AppIcon::default(),
            icon_shm: ShmSlot::default(),
            curtain: CurtainState::new(false),
            curtain_drawn_for_state: false,
            curtain_drawn_w: 0,
            curtain_drawn_h: 0,
            has_first_frame: false,
            last_frame_w: 0,
            last_frame_h: 0,
            attached_buf_w: 0,
            attached_buf_h: 0,
            applied_buffer_scale: 1,
            content_x0: 0.0,
            content_y0: 0.0,
            content_w: 1.0,
            content_h: 1.0,
            need_recompose: false,
            effective_mode: InputMode::Touch,
            effective_hwkb: false,
            effective_hide_cursor: false,
            last_orient_landscape: false,
            has_last_orient: false,
            shot_counter: 0,
            current_title: String::new(),
            shm_slots: [ShmSlot::default(), ShmSlot::default()],
            last_bgra: Vec::new(),
            last_bgra_w: 0,
            last_bgra_h: 0,
            duo_pose: DuoPose::Folded,
            duo_hinge_commands_sent: 0,
        }
    }

    #[test]
    fn surface_to_content_norm_respects_buffer_scale_without_viewporter() {
        let mut app = make_test_app(None);
        // No wp_viewporter: attached buffer 1280x800 at integer scale 2 => logical 640x400.
        app.attached_buf_w = 1280;
        app.attached_buf_h = 800;
        app.applied_buffer_scale = 2;
        let (nx, ny) = app.surface_to_content_norm(320.0, 200.0);
        assert!((nx - 0.5).abs() < 1e-6, "nx={nx}");
        assert!((ny - 0.5).abs() < 1e-6, "ny={ny}");
    }

    #[test]
    fn release_all_pressed_keys_and_active_touch_emit_up_events() {
        let sock_path = env::temp_dir().join(format!(
            "onix-wl-state-test-{}-{}.sock",
            std::process::id(),
            now_monotonic_ns()
        ));
        let _ = std::fs::remove_file(&sock_path);
        let listener = UnixListener::bind(&sock_path).expect("bind");
        let srv = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().expect("accept");
            let mut out = String::new();
            let _ = conn.read_to_string(&mut out);
            out
        });

        let hid = Arc::new(SimHidClient::new(
            Some(sock_path.to_string_lossy().into_owned()),
            true,
        ));
        let mut app = make_test_app(Some(hid));
        app.pressed_keys = vec![30, 31]; // KEY_A, KEY_S
        app.suppressed_keys = vec![25];
        app.key_mods = 3;
        app.active_touch_id = Some(7);
        app.touch_x = 0.25;
        app.touch_y = 0.75;

        app.release_all_pressed_keys();
        app.release_active_touch();
        assert!(app.pressed_keys.is_empty());
        assert!(app.suppressed_keys.is_empty());
        assert_eq!(app.key_mods, 0);
        assert!(app.active_touch_id.is_none());

        drop(app);
        let lines = srv.join().expect("srv");
        assert!(lines.contains("key up 4\n"), "missing KEY_A up in:\n{lines}");
        assert!(lines.contains("key up 22\n"), "missing KEY_S up in:\n{lines}");
        assert!(
            lines.contains("touch up 0.25000 0.75000\n"),
            "missing touch up in:\n{lines}"
        );
        let _ = std::fs::remove_file(&sock_path);
    }
}
