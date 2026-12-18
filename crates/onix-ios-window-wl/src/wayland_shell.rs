// SPDX-License-Identifier: Apache-2.0

//! Wayland registry, shell (`xdg-shell`, `xdg-toplevel-icon-v1`,
//! `zxdg-decoration-manager-v1`, `xdg-activation-v1`, `wp-fractional-scale-v1`,
//! `wp-viewporter`, `zwp-linux-dmabuf-v1`, `wl_surface.frame` VSync,
//! `SUSPENDED` zero-CPU idle, Niri-smooth compositor-synchronized resize
//! transactions), and main Wayland GUI event loop.

use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use onix_darwin_core::display_ctl::DisplayCtlClient;
use onix_darwin_core::image::{AppIcon, CurtainState};
use onix_darwin_core::proto::{Transport, clamp_range, format_scale_json};
use onix_darwin_core::sfbr::{
    DuoPose, resolve_initial_sfbr_ring_path, sfbr_frame_matches_target,
};
use onix_darwin_core::simhid::{DecorationMode, InputMode, SimHidClient};
use onix_darwin_core::time::now_monotonic_ns;
use onix_darwin_core::{DRM_FORMAT_MOD_LINEAR, MAX_DMABUF_MODIFIERS};
use wayland_client::protocol::{
    wl_buffer, wl_callback, wl_compositor, wl_data_device_manager, wl_registry, wl_seat, wl_shm,
    wl_shm_pool, wl_surface,
};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::wp::cursor_shape::v1::client::{
    wp_cursor_shape_device_v1, wp_cursor_shape_manager_v1,
};
use wayland_protocols::wp::fractional_scale::v1::client::{
    wp_fractional_scale_manager_v1, wp_fractional_scale_v1,
};
use wayland_protocols::wp::linux_dmabuf::zv1::client::{
    zwp_linux_buffer_params_v1, zwp_linux_dmabuf_v1,
};
use wayland_protocols::wp::pointer_gestures::zv1::client::zwp_pointer_gestures_v1;
use wayland_protocols::wp::primary_selection::zv1::client::zwp_primary_selection_device_manager_v1;
use wayland_protocols::wp::text_input::zv3::client::zwp_text_input_manager_v3;
use wayland_protocols::wp::viewporter::client::{wp_viewport, wp_viewporter};
use wayland_protocols::xdg::activation::v1::client::xdg_activation_v1;
use wayland_protocols::xdg::decoration::zv1::client::{
    zxdg_decoration_manager_v1, zxdg_toplevel_decoration_v1,
};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};
use wayland_protocols::xdg::toplevel_icon::v1::client::{
    xdg_toplevel_icon_manager_v1, xdg_toplevel_icon_v1,
};

use crate::cli::CliOpts;
use crate::shm::{BufferTag, ShmSlot};
use crate::state::{
    DmabufModEntry, SharedFrameState, WlApp, sfbr_reader_thread, wire_reader_thread,
};
use crate::xkb::XkbTracker;

// Eventless Wayland objects delegated as no-op.
delegate_noop!(WlApp: ignore wl_compositor::WlCompositor);
delegate_noop!(WlApp: ignore wl_surface::WlSurface);
delegate_noop!(WlApp: ignore wl_shm::WlShm);
delegate_noop!(WlApp: ignore wl_shm_pool::WlShmPool);
delegate_noop!(WlApp: ignore wl_data_device_manager::WlDataDeviceManager);
delegate_noop!(WlApp: ignore wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1);
delegate_noop!(WlApp: ignore wp_viewporter::WpViewporter);
delegate_noop!(WlApp: ignore wp_viewport::WpViewport);
delegate_noop!(WlApp: ignore zwp_linux_buffer_params_v1::ZwpLinuxBufferParamsV1);
delegate_noop!(WlApp: ignore zwp_text_input_manager_v3::ZwpTextInputManagerV3);
delegate_noop!(WlApp: ignore xdg_toplevel_icon_v1::XdgToplevelIconV1);
delegate_noop!(WlApp: ignore zxdg_decoration_manager_v1::ZxdgDecorationManagerV1);
delegate_noop!(WlApp: ignore wp_cursor_shape_manager_v1::WpCursorShapeManagerV1);
delegate_noop!(WlApp: ignore wp_cursor_shape_device_v1::WpCursorShapeDeviceV1);
delegate_noop!(WlApp: ignore xdg_activation_v1::XdgActivationV1);
delegate_noop!(WlApp: ignore zwp_primary_selection_device_manager_v1::ZwpPrimarySelectionDeviceManagerV1);
delegate_noop!(WlApp: ignore zwp_pointer_gestures_v1::ZwpPointerGesturesV1);

impl Dispatch<wl_buffer::WlBuffer, BufferTag> for WlApp {
    fn event(
        state: &mut Self,
        buffer: &wl_buffer::WlBuffer,
        event: wl_buffer::Event,
        tag: &BufferTag,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let wl_buffer::Event::Release = event {
            match *tag {
                BufferTag::ShmSlot(idx) => {
                    if let Some(slot) = state.shm_slots.get_mut(idx)
                        && slot.buffer.as_ref() == Some(buffer)
                    {
                        slot.busy = false;
                    }
                }
                BufferTag::Icon => {}
                BufferTag::Dmabuf => {
                    buffer.destroy();
                }
            }
        }
    }
}

impl Dispatch<wl_callback::WlCallback, ()> for WlApp {
    fn event(
        state: &mut Self,
        cb: &wl_callback::WlCallback,
        event: wl_callback::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let wl_callback::Event::Done { .. } = event
            && state.frame_cb.as_ref().is_some_and(|c| c == cb)
        {
            state.frame_cb = None;
            state.frame_pending = false;
            state.wake();
        }
    }
}

impl Dispatch<zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1, ()> for WlApp {
    fn event(
        state: &mut Self,
        _proxy: &zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1,
        event: zwp_linux_dmabuf_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            zwp_linux_dmabuf_v1::Event::Format { format } => {
                if state.dmabuf_mods.len() < MAX_DMABUF_MODIFIERS {
                    state.dmabuf_mods.push(DmabufModEntry {
                        fourcc: format,
                        modifier: DRM_FORMAT_MOD_LINEAR,
                    });
                }
            }
            zwp_linux_dmabuf_v1::Event::Modifier {
                format,
                modifier_hi,
                modifier_lo,
            } => {
                state.dmabuf_has_modifiers = true;
                if state.dmabuf_mods.len() < MAX_DMABUF_MODIFIERS {
                    let modifier = ((modifier_hi as u64) << 32) | (modifier_lo as u64);
                    state
                        .dmabuf_mods
                        .push(DmabufModEntry { fourcc: format, modifier });
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for WlApp {
    fn event(
        _state: &mut Self,
        wm_base: &xdg_wm_base::XdgWmBase,
        event: xdg_wm_base::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm_base.pong(serial);
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, ()> for WlApp {
    fn event(
        state: &mut Self,
        xdg_surface: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            let defer_ack = state.configured
                && state.resize_just_changed
                && !state.in_resizing
                && state.display_ctl.sock_path.is_some()
                && !state.curtain.curtain_active
                && state.has_first_frame
                && state.attached_buf_w > 0
                && state.attached_buf_h > 0;
            state.resize_just_changed = false;

            if defer_ack {
                state.pending_resize_ack = true;
                state.pending_resize_serial = serial;
                state.pending_resize_deadline_ns = now_monotonic_ns().saturating_add(110_000_000);
                state
                    .shared
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .fast_sfbr_poll = true;
                let _ = state.display_ctl.poll_flush(state.opts.verbose);
                state.wake();
                return;
            }

            if state.pending_resize_ack {
                state.pending_resize_ack = false;
                state
                    .shared
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .fast_sfbr_poll = false;
            }

            xdg_surface.ack_configure(serial);
            let was_configured = state.configured;
            state.configured = true;
            if !state.activation_applied_on_map {
                state.activation_applied_on_map = true;
                state.apply_activation(false);
            }
            if state.attached_buf_w > 0
                && state.attached_buf_h > 0
                && !(state.in_resizing && state.need_recompose)
            {
                state.apply_viewport_and_scale(state.attached_buf_w, state.attached_buf_h);
                if let Some(ref surface) = state.surface {
                    surface.commit();
                }
            }
            if !was_configured || state.need_recompose {
                state.wake();
            }
        }
    }
}

impl Dispatch<xdg_toplevel::XdgToplevel, ()> for WlApp {
    fn event(
        state: &mut Self,
        _toplevel: &xdg_toplevel::XdgToplevel,
        event: xdg_toplevel::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            xdg_toplevel::Event::Configure {
                width,
                height,
                states,
            } => {
                let mut now_suspended = false;
                let mut now_resizing = false;
                for chunk in states.as_chunks::<4>().0 {
                    let st = u32::from_ne_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                    if st == xdg_toplevel::State::Suspended as u32 {
                        now_suspended = true;
                    }
                    if st == xdg_toplevel::State::Resizing as u32 {
                        now_resizing = true;
                    }
                }
                let ended_resizing = state.in_resizing && !now_resizing;
                state.in_resizing = now_resizing;

                let was_suspended = {
                    let mut sh = state.shared.lock().unwrap_or_else(|e| e.into_inner());
                    let prev = sh.suspended;
                    sh.suspended = now_suspended;
                    prev
                };
                if was_suspended != now_suspended {
                    if state.opts.verbose {
                        eprintln!(
                            "onix-ios-window-wl: toplevel {} (zero-CPU idle {})",
                            if now_suspended { "SUSPENDED" } else { "RESUMED" },
                            if now_suspended { "engaged" } else { "released" }
                        );
                    }
                    if !now_suspended {
                        state.frame_pending = false;
                        state.wake();
                    }
                }

                let dims_changed =
                    width > 0 && height > 0 && (width != state.win_w || height != state.win_h);
                if dims_changed {
                    state.win_w = width;
                    state.win_h = height;
                    state.need_recompose = true;
                    state.resize_just_changed = true;
                    let scale = clamp_range((state.scale_120 as f64) / 120.0, 0.5, 4.0);
                    if let Some(ref t) = state.transport {
                        let scale_str = format_scale_json(scale);
                        let _ = t.write_line(&format!(
                            "{{\"type\":\"resize\",\"width\":{width},\"height\":{height},\"scale\":{scale_str}}}\n"
                        ));
                    }
                    state.schedule_dynamic_resize();
                } else if (ended_resizing || !state.configured)
                    && state.display_ctl.sock_path.is_some()
                    && state.win_w > 0
                    && state.win_h > 0
                {
                    state.schedule_dynamic_resize();
                }

                if state.opts.auto_orientation
                    && state.win_w > 0
                    && state.win_h > 0
                    && state.win_w != state.win_h
                {
                    let want_land = state.win_w > state.win_h;
                    if (dims_changed || want_land)
                        && (!state.has_last_orient || state.last_orient_landscape != want_land)
                    {
                        let ok = if let Some(ref hid) = state.simhid {
                            hid.send_orientation(want_land)
                        } else if let Some(ref t) = state.transport {
                            let orient = if want_land { "landscape" } else { "portrait" };
                            t.write_line(&format!(
                                "{{\"type\":\"orientation\",\"orientation\":\"{orient}\"}}\n"
                            ))
                            .is_ok()
                        } else {
                            false
                        };
                        if ok {
                            state.last_orient_landscape = want_land;
                            state.has_last_orient = true;
                            let mut sh = state.shared.lock().unwrap_or_else(|e| e.into_inner());
                            sh.dynamic_landscape_rot = want_land;
                            sh.orient_dirty = true;
                        }
                    }
                }
            }
            xdg_toplevel::Event::Close => {
                state.closed = true;
                state.stop_flag.store(true, Ordering::Relaxed);
            }
            _ => {}
        }
    }
}

impl Dispatch<zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1, ()> for WlApp {
    fn event(
        state: &mut Self,
        _dec: &zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1,
        event: zxdg_toplevel_decoration_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let zxdg_toplevel_decoration_v1::Event::Configure { mode } = event
            && state.opts.verbose
        {
            let m = match mode {
                WEnum::Value(zxdg_toplevel_decoration_v1::Mode::ServerSide) => "ssd",
                _ => "csd",
            };
            eprintln!("onix-ios-window-wl: decoration configured mode={m}");
        }
    }
}

impl Dispatch<xdg_toplevel_icon_manager_v1::XdgToplevelIconManagerV1, ()> for WlApp {
    fn event(
        _state: &mut Self,
        _mgr: &xdg_toplevel_icon_manager_v1::XdgToplevelIconManagerV1,
        _event: xdg_toplevel_icon_manager_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wp_fractional_scale_v1::WpFractionalScaleV1, ()> for WlApp {
    fn event(
        state: &mut Self,
        _frac: &wp_fractional_scale_v1::WpFractionalScaleV1,
        event: wp_fractional_scale_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event
            && scale > 0
        {
            let scale_changed = scale != state.scale_120;
            state.scale_120 = scale;
            if state.opts.verbose {
                eprintln!(
                    "onix-ios-window-wl: fractional scale {:.4} ({scale}/120)",
                    (scale as f64) / 120.0
                );
            }
            if scale_changed && state.configured {
                state.schedule_dynamic_resize();
            }
            if state.attached_buf_w > 0 && state.attached_buf_h > 0 && !state.pending_resize_ack {
                state.apply_viewport_and_scale(state.attached_buf_w, state.attached_buf_h);
                if let Some(ref surface) = state.surface {
                    surface.commit();
                }
            }
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for WlApp {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _data: &(),
        _conn: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        else {
            return;
        };

        if interface == wl_compositor::WlCompositor::interface().name {
            let v = version.min(4);
            state.compositor_version = v;
            state.compositor = Some(registry.bind(name, v, qh, ()));
        } else if interface == wl_shm::WlShm::interface().name {
            state.shm = Some(registry.bind(name, 1, qh, ()));
        } else if interface == wl_seat::WlSeat::interface().name {
            let v = version.min(9);
            state.seat_version = v;
            state.seat = Some(registry.bind(name, v, qh, ()));
        } else if interface == wl_data_device_manager::WlDataDeviceManager::interface().name {
            let v = version.min(3);
            state.data_device_mgr_version = v;
            state.data_device_mgr = Some(registry.bind(name, v, qh, ()));
        } else if interface == xdg_wm_base::XdgWmBase::interface().name {
            let v = version.min(6);
            state.xdg_wm_base_version = v;
            state.xdg_wm_base = Some(registry.bind(name, v, qh, ()));
        } else if interface
            == wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1::interface().name
        {
            state.frac_scale_mgr = Some(registry.bind(name, 1, qh, ()));
        } else if interface == wp_viewporter::WpViewporter::interface().name {
            state.viewporter = Some(registry.bind(name, 1, qh, ()));
        } else if interface == zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1::interface().name {
            let v = version.min(3);
            state.dmabuf_version = v;
            state.dmabuf = Some(registry.bind(name, v, qh, ()));
        } else if interface == zwp_text_input_manager_v3::ZwpTextInputManagerV3::interface().name {
            state.text_input_mgr = Some(registry.bind(name, 1, qh, ()));
        } else if interface
            == xdg_toplevel_icon_manager_v1::XdgToplevelIconManagerV1::interface().name
        {
            state.toplevel_icon_mgr = Some(registry.bind(name, 1, qh, ()));
        } else if interface == zxdg_decoration_manager_v1::ZxdgDecorationManagerV1::interface().name
        {
            state.decoration_mgr = Some(registry.bind(name, 1, qh, ()));
        } else if interface == wp_cursor_shape_manager_v1::WpCursorShapeManagerV1::interface().name {
            state.cursor_shape_mgr = Some(registry.bind(name, 1, qh, ()));
        } else if interface == xdg_activation_v1::XdgActivationV1::interface().name {
            state.activation_mgr = Some(registry.bind(name, 1, qh, ()));
        } else if interface
            == zwp_primary_selection_device_manager_v1::ZwpPrimarySelectionDeviceManagerV1::interface()
                .name
        {
            state.primary_sel_mgr = Some(registry.bind(name, 1, qh, ()));
        } else if interface == zwp_pointer_gestures_v1::ZwpPointerGesturesV1::interface().name {
            state.pointer_gestures = Some(registry.bind(name, version.min(3), qh, ()));
        }
    }
}

pub fn run_wayland_gui(
    opts: CliOpts,
    transport: Option<Arc<Transport>>,
    simhid: Option<Arc<SimHidClient>>,
    stop_flag: Arc<AtomicBool>,
    raise_flag: Arc<AtomicBool>,
    register_wake_efd: impl Fn(RawFd),
) -> i32 {
    let raw_efd = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
    if raw_efd < 0 {
        eprintln!(
            "onix-ios-window-wl: eventfd failed: {}",
            std::io::Error::last_os_error()
        );
        return 1;
    }
    let wake_efd_owned = unsafe { OwnedFd::from_raw_fd(raw_efd) };
    let wake_efd = wake_efd_owned.as_raw_fd();
    register_wake_efd(wake_efd);

    let initial_ring = opts
        .sfbr_ring_path
        .as_deref()
        .map(|p| {
            resolve_initial_sfbr_ring_path(
                p,
                opts.sfbr_ring_inner_path.as_deref(),
                opts.display_id,
                opts.duo_auto_fold,
            )
        })
        .unwrap_or_default();

    if let Some(ref hid) = simhid {
        hid.set_display_id(opts.display_id);
    }

    let mut app_icon = opts
        .resolve_icon_path()
        .map(|p| AppIcon::load_file(p, opts.verbose))
        .unwrap_or_default();
    if app_icon.loaded {
        app_icon.apply_rounded_mask();
    }

    let curtain_enabled = opts
        .frontmost_file
        .as_deref()
        .is_some_and(|s| !s.is_empty());
    let shared = Arc::new(Mutex::new(SharedFrameState::new(initial_ring)));
    let display_ctl = DisplayCtlClient::new(
        opts.display_ctl_sock.clone(),
        opts.display_id,
        opts.resize_debounce_ms,
    );
    let current_title = opts
        .title
        .clone()
        .unwrap_or_else(|| "OnixOS iOS Window".to_string());
    let duo_pose = if opts.init_width >= opts.init_height {
        DuoPose::Unfolded
    } else {
        DuoPose::Folded
    };
    let effective_hide_cursor = opts.hide_host_cursor.unwrap_or(false);

    let mut app = WlApp {
        win_w: opts.init_width,
        win_h: opts.init_height,
        opts,
        transport,
        simhid,
        display_ctl,
        shared: Arc::clone(&shared),
        wake_efd,
        stop_flag: Arc::clone(&stop_flag),
        compositor: None,
        compositor_version: 0,
        shm: None,
        seat: None,
        seat_version: 0,
        data_device_mgr: None,
        data_device_mgr_version: 0,
        xdg_wm_base: None,
        xdg_wm_base_version: 0,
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
        app_icon,
        icon_shm: ShmSlot::default(),
        curtain: CurtainState::new(curtain_enabled),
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
        effective_hide_cursor,
        last_orient_landscape: false,
        has_last_orient: false,
        shot_counter: 0,
        current_title,
        shm_slots: [ShmSlot::default(), ShmSlot::default()],
        last_bgra: Vec::new(),
        last_bgra_w: 0,
        last_bgra_h: 0,
        duo_pose,
        duo_hinge_commands_sent: 0,
    };

    let Ok(conn) = Connection::connect_to_env() else {
        eprintln!("onix-ios-window-wl: failed to connect to Wayland display (is WAYLAND_DISPLAY set?)");
        register_wake_efd(-1);
        return 1;
    };

    let mut event_queue = conn.new_event_queue::<WlApp>();
    let qh = event_queue.handle();
    let display = conn.display();
    let _registry = display.get_registry(&qh, ());

    if event_queue.roundtrip(&mut app).is_err() || event_queue.roundtrip(&mut app).is_err() {
        eprintln!("onix-ios-window-wl: initial Wayland roundtrip failed");
        register_wake_efd(-1);
        return 1;
    }

    let (Some(compositor), Some(_shm), Some(xdg_wm_base)) = (
        app.compositor.clone(),
        app.shm.clone(),
        app.xdg_wm_base.clone(),
    ) else {
        eprintln!("onix-ios-window-wl: compositor missing required globals (compositor/shm/xdg_wm_base)");
        register_wake_efd(-1);
        return 1;
    };

    let surface = compositor.create_surface(&qh, ());
    let xdg_surface = xdg_wm_base.get_xdg_surface(&surface, &qh, ());
    let xdg_toplevel = xdg_surface.get_toplevel(&qh, ());
    xdg_toplevel.set_title(app.current_title.clone());
    if !app.opts.resolved_app_id.is_empty() {
        xdg_toplevel.set_app_id(app.opts.resolved_app_id.clone());
    }
    if app.opts.fullscreen {
        xdg_toplevel.set_fullscreen(None);
    }

    if let Some(ref dec_mgr) = app.decoration_mgr {
        let dec = dec_mgr.get_toplevel_decoration(&xdg_toplevel, &qh, ());
        match app.opts.decoration_mode {
            DecorationMode::Ssd => dec.set_mode(zxdg_toplevel_decoration_v1::Mode::ServerSide),
            DecorationMode::Csd => dec.set_mode(zxdg_toplevel_decoration_v1::Mode::ClientSide),
            DecorationMode::Auto => dec.unset_mode(),
        }
        app.toplevel_decoration = Some(dec);
    }

    app.surface = Some(surface.clone());
    app.xdg_surface = Some(xdg_surface);
    app.xdg_toplevel = Some(xdg_toplevel);

    app.apply_toplevel_icon(&qh);

    if let Some(ref mgr) = app.frac_scale_mgr {
        app.frac_scale = Some(mgr.get_fractional_scale(&surface, &qh, ()));
    }
    if let Some(ref vp) = app.viewporter {
        app.viewport = Some(vp.get_viewport(&surface, &qh, ()));
    }
    if let (Some(ti_mgr), Some(seat)) = (app.text_input_mgr.clone(), app.seat.clone()) {
        app.text_input = Some(ti_mgr.get_text_input(&seat, &qh, ()));
    }
    if let (Some(ddm), Some(seat)) = (app.data_device_mgr.clone(), app.seat.clone()) {
        app.data_device = Some(ddm.get_data_device(&seat, &qh, ()));
    }
    if app.opts.primary_selection
        && let (Some(ps_mgr), Some(seat)) = (app.primary_sel_mgr.clone(), app.seat.clone())
    {
        app.primary_dev = Some(ps_mgr.get_device(&seat, &qh, ()));
    }
    app.attach_pointer_extensions(&qh);

    surface.commit();
    if event_queue.roundtrip(&mut app).is_err() {
        eprintln!("onix-ios-window-wl: Wayland surface commit roundtrip failed");
        register_wake_efd(-1);
        return 1;
    }

    if app.opts.verbose {
        let yn = |b: bool| if b { "yes" } else { "no" };
        eprintln!(
            "onix-ios-window-wl: connected (dmabuf={} v{}, frac_scale={}, viewporter={}, text_input_v3={}, dnd={}, icon={}, ssd={}, cursor_shape={}, activation={}, primary_sel={}, gestures={}, xdg_v{}, seat_v{})",
            yn(app.dmabuf.is_some()),
            app.dmabuf_version,
            yn(app.frac_scale.is_some()),
            yn(app.viewport.is_some()),
            yn(app.text_input.is_some()),
            yn(app.data_device.is_some()),
            yn(app.toplevel_icon_mgr.is_some()),
            yn(app.toplevel_decoration.is_some()),
            yn(app.cursor_shape_dev.is_some()),
            yn(app.activation_mgr.is_some()),
            yn(app.primary_dev.is_some()),
            yn(app.pinch_gesture.is_some()),
            app.xdg_wm_base_version,
            app.seat_version,
        );
    }

    // Spawn background reader thread (SFBR ring or ONIX wire transport).
    let reader_handle = if app.opts.sfbr_ring_path.is_some() {
        let opts_c = app.opts.clone();
        let hid_c = app.simhid.clone();
        let sh_c = Arc::clone(&shared);
        let st_c = Arc::clone(&stop_flag);
        Some(thread::spawn(move || {
            sfbr_reader_thread(opts_c, hid_c, sh_c, st_c, wake_efd);
        }))
    } else if let Some(ref t) = app.transport {
        let t_c = Arc::clone(t);
        let sh_c = Arc::clone(&shared);
        let st_c = Arc::clone(&stop_flag);
        let verb = app.opts.verbose;
        Some(thread::spawn(move || {
            wire_reader_thread(t_c, sh_c, st_c, wake_efd, verb);
        }))
    } else {
        None
    };

    let mut present_copy = Vec::<u8>::new();

    while !stop_flag.load(Ordering::Relaxed) && !app.closed {
        if raise_flag.swap(false, Ordering::AcqRel) {
            app.apply_activation(true);
            if let Some(ref tl) = app.xdg_toplevel {
                tl.set_title(app.current_title.clone());
            }
            if let Some(ref s) = app.surface {
                s.commit();
            }
            if let Some(ref t) = app.transport {
                let _ = t.write_line("{\"type\":\"visibility\",\"visible\":true}\n");
            }
            let _ = conn.flush();
        }

        // Poll frontmost app file for App-Only Curtain & Auto-Close on Exit
        if app.curtain.enabled {
            let now_ns = now_monotonic_ns();
            if app.curtain.last_poll_mono_ns == 0
                || now_ns.saturating_sub(app.curtain.last_poll_mono_ns) >= 40_000_000
            {
                let prev_curtain = app.curtain.curtain_active;
                let fm_path = app.opts.frontmost_file.as_deref().map(Path::new);
                app.curtain.poll_file(
                    fm_path,
                    app.opts.app_bundle_id.as_deref(),
                    app.opts.auto_close_on_exit,
                    now_ns,
                );
                if prev_curtain != app.curtain.curtain_active {
                    app.curtain_drawn_for_state = false;
                    if prev_curtain && !app.curtain.curtain_active {
                        app.need_recompose = true;
                    }
                }
            }
            if app.curtain.auto_closed_on_exit {
                if app.opts.verbose {
                    eprintln!(
                        "onix-ios-window-wl: target app exited to SpringBoard (>500ms); auto-closing window"
                    );
                }
                app.closed = true;
                break;
            }
        }

        // Drain pending frames & metadata from reader thread (paced to wl_surface.frame VSync)
        let vsync_ok = app.vsync_ready();
        let (title_opt, dmabuf_opt, bgra_dims, reader_done, is_suspended) = {
            let mut sh = shared.lock().unwrap_or_else(|e| e.into_inner());
            let title_opt = sh.pending_title.take();
            let is_suspended = sh.suspended;
            let mut dmabuf_opt = None;
            let mut bgra_dims = None;

            if app.curtain.curtain_active {
                if sh.pending_dmabuf.take().is_some() {
                    app.curtain.curtain_frames_suppressed += 1;
                }
                if sh.has_pending_bgra {
                    sh.has_pending_bgra = false;
                    app.curtain.curtain_frames_suppressed += 1;
                }
            } else if app.configured && !is_suspended && vsync_ok {
                if let Some(dm) = sh.pending_dmabuf.take() {
                    dmabuf_opt = Some(dm);
                } else if sh.has_pending_bgra && !sh.pending_bgra.is_empty() {
                    present_copy.clear();
                    present_copy.extend_from_slice(&sh.pending_bgra);
                    bgra_dims = Some((sh.pending_bgra_w, sh.pending_bgra_h));
                    sh.has_pending_bgra = false;
                }
            }
            (title_opt, dmabuf_opt, bgra_dims, sh.reader_done, is_suspended)
        };

        if let Some(new_title) = title_opt {
            app.current_title = new_title;
            if let Some(ref tl) = app.xdg_toplevel {
                tl.set_title(app.current_title.clone());
            }
        }

        if app.configured && app.curtain.curtain_active && !is_suspended {
            if !app.curtain_drawn_for_state
                || app.curtain_drawn_w != app.win_w
                || app.curtain_drawn_h != app.win_h
            {
                app.present_curtain(&conn, &qh);
            }
        } else if let Some(dm) = dmabuf_opt {
            app.curtain.live_frames_rendered += 1;
            if app.pending_resize_ack {
                if let Some(ref xs) = app.xdg_surface {
                    xs.ack_configure(app.pending_resize_serial);
                }
                app.pending_resize_ack = false;
                shared
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .fast_sfbr_poll = false;
            }
            app.present_dmabuf(&conn, &qh, dm);
        } else if let Some((bw, bh)) = bgra_dims {
            app.curtain.live_frames_rendered += 1;
            let mut synced_ack = false;
            let mut skip_stale = false;
            if app.pending_resize_ack {
                let now_r = now_monotonic_ns();
                let matches =
                    sfbr_frame_matches_target(bw, bh, app.resize_target_w, app.resize_target_h);
                if matches || now_r >= app.pending_resize_deadline_ns {
                    synced_ack = matches;
                    if let Some(ref xs) = app.xdg_surface {
                        xs.ack_configure(app.pending_resize_serial);
                    }
                    app.pending_resize_ack = false;
                    shared
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .fast_sfbr_poll = false;
                    if synced_ack {
                        app.xfade_active = false;
                    }
                } else {
                    skip_stale = true;
                }
            }
            if !skip_stale {
                if !synced_ack
                    && app.display_ctl.sock_path.is_some()
                    && !app.last_bgra.is_empty()
                    && (bw != app.last_bgra_w || bh != app.last_bgra_h)
                {
                    app.begin_resize_crossfade();
                }
                app.present_bgra(&conn, &qh, &present_copy, bw, bh, true);
            }
        } else if app.pending_resize_ack && now_monotonic_ns() >= app.pending_resize_deadline_ns {
            if let Some(ref xs) = app.xdg_surface {
                xs.ack_configure(app.pending_resize_serial);
            }
            app.pending_resize_ack = false;
            shared
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .fast_sfbr_poll = false;
            if !app.last_bgra.is_empty() && app.last_bgra_w > 0 && app.last_bgra_h > 0 {
                let last_copy = app.last_bgra.clone();
                let (lw, lh) = (app.last_bgra_w, app.last_bgra_h);
                app.present_bgra(&conn, &qh, &last_copy, lw, lh, false);
            } else {
                if app.attached_buf_w > 0 && app.attached_buf_h > 0 {
                    app.apply_viewport_and_scale(app.attached_buf_w, app.attached_buf_h);
                }
                if let Some(ref surface) = app.surface {
                    surface.commit();
                }
                let _ = conn.flush();
            }
        } else if (app.need_recompose || app.xfade_active)
            && !app.pending_resize_ack
            && app.configured
            && !is_suspended
            && !app.curtain.curtain_active
            && !app.last_bgra.is_empty()
            && app.last_bgra_w > 0
            && app.last_bgra_h > 0
            && vsync_ok
        {
            let last_copy = app.last_bgra.clone();
            let (lw, lh) = (app.last_bgra_w, app.last_bgra_h);
            app.present_bgra(&conn, &qh, &last_copy, lw, lh, false);
        }

        let _ = app.display_ctl.poll_flush(app.opts.verbose);
        if reader_done {
            break;
        }

        if event_queue.dispatch_pending(&mut app).is_err() {
            break;
        }
        if stop_flag.load(Ordering::Relaxed) || app.closed {
            break;
        }
        if let Err(e) = conn.flush()
            && app.opts.verbose
        {
            eprintln!("onix-ios-window-wl: Wayland flush error: {e}");
        }

        let Some(guard) = event_queue.prepare_read() else {
            continue;
        };

        let mut poll_timeout_ms = if app.curtain.enabled { 50 } else { 100 };
        if (app.frame_pending || app.xfade_active || app.pending_resize_ack)
            && !is_suspended
            && poll_timeout_ms > 16
        {
            poll_timeout_ms = 16;
        }
        if let Some(rem) = app.display_ctl.remaining_ms()
            && rem < poll_timeout_ms
        {
            poll_timeout_ms = rem;
        }

        let wl_fd = guard.connection_fd().as_raw_fd();
        let mut pfds = [
            libc::pollfd {
                fd: wl_fd,
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: wake_efd,
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        let prc = unsafe { libc::poll(pfds.as_mut_ptr(), 2, poll_timeout_ms) };
        if prc < 0 {
            drop(guard);
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            break;
        }

        if (pfds[0].revents & libc::POLLIN) != 0 {
            if guard.read().is_err() {
                break;
            }
            if event_queue.dispatch_pending(&mut app).is_err() {
                break;
            }
        } else {
            drop(guard);
        }

        if (pfds[1].revents & libc::POLLIN) != 0 {
            let mut drained = 0u64;
            unsafe {
                let _ = libc::read(
                    wake_efd,
                    (&mut drained as *mut u64).cast::<libc::c_void>(),
                    std::mem::size_of::<u64>(),
                );
            }
        }
    }

    if let Some(ref t) = app.transport {
        let _ = t.write_line("{\"type\":\"quit\"}\n");
    }

    stop_flag.store(true, Ordering::Relaxed);
    if let Some(handle) = reader_handle {
        let should_join = match app.transport {
            Some(ref t) => {
                t.shutdown_read();
                t.is_socket()
            }
            None => true,
        };
        if should_join {
            let _ = handle.join();
        }
    }

    let proto_err = conn.protocol_error();
    if let Some(ref perr) = proto_err {
        eprintln!(
            "onix-ios-window-wl: Wayland protocol error on {}#{} code={}: {}",
            perr.object_interface, perr.object_id, perr.code, perr.message
        );
    }

    register_wake_efd(-1);
    drop(wake_efd_owned);
    if proto_err.is_none() { 0 } else { 1 }
}
