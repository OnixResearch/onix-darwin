// SPDX-License-Identifier: Apache-2.0

//! Wayland seat, pointer (including `axis_value120`, `BTN_SIDE`/`BTN_EXTRA`,
//! middle-click primary paste), keyboard (`libxkbcommon`, `Ctrl+Q`,
//! `Ctrl+Shift+S/P/R/H`, Super chord passthrough), touch, pinch gesture,
//! and `zwp-text-input-v3` IME dispatchers.

use std::env;
use std::os::fd::AsRawFd;
use std::path::Path;
use std::sync::atomic::Ordering;

use onix_darwin_core::image::write_bgra_as_png;
use onix_darwin_core::proto::spawn_hook_cmd;
use onix_darwin_core::simhid::{InputMode, evdev_to_kvk};
use onix_darwin_core::{MOD_ALT, MOD_CTRL, MOD_META, MOD_SHIFT};
use serde_json::json;
use wayland_client::protocol::{wl_keyboard, wl_pointer, wl_seat, wl_touch};
use wayland_client::{Connection, Dispatch, QueueHandle, WEnum};
use wayland_protocols::wp::pointer_gestures::zv1::client::zwp_pointer_gesture_pinch_v1;
use wayland_protocols::wp::text_input::zv3::client::zwp_text_input_v3;

use crate::state::WlApp;
use crate::wayland_dnd::paste_primary_selection;

// Linux evdev button & key codes (`linux/input-event-codes.h`).
const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
const BTN_MIDDLE: u32 = 0x112;
const BTN_SIDE: u32 = 0x113;
const BTN_EXTRA: u32 = 0x114;

const KEY_Q: u32 = 16;
const KEY_R: u32 = 19;
const KEY_P: u32 = 25;
const KEY_S: u32 = 31;
const KEY_H: u32 = 35;
const KEY_LEFTMETA: u32 = 125;
const KEY_RIGHTMETA: u32 = 126;

fn dispatch_scroll(app: &WlApp, dx: f64, dy: f64) {
    if dx == 0.0 && dy == 0.0 {
        return;
    }
    if let Some(ref hid) = app.simhid {
        hid.send_scroll(
            app.pointer_x,
            app.pointer_y,
            dx,
            dy,
            app.win_w as f64,
            app.win_h as f64,
        );
    } else if let Some(ref t) = app.transport {
        let line = format!(
            "{{\"type\":\"scroll\",\"dx\":{dx:.4},\"dy\":{dy:.4},\"x\":{:.5},\"y\":{:.5}}}\n",
            app.pointer_x, app.pointer_y
        );
        let _ = t.write_line(&line);
    }
}

impl Dispatch<zwp_text_input_v3::ZwpTextInputV3, ()> for WlApp {
    fn event(
        state: &mut Self,
        proxy: &zwp_text_input_v3::ZwpTextInputV3,
        event: zwp_text_input_v3::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            zwp_text_input_v3::Event::Enter { .. } => {
                state.text_input_focused = true;
                state.apply_cursor_visibility();
                proxy.enable();
                proxy.set_content_type(
                    zwp_text_input_v3::ContentHint::None,
                    zwp_text_input_v3::ContentPurpose::Normal,
                );
                proxy.commit();
            }
            zwp_text_input_v3::Event::Leave { .. } => {
                state.text_input_focused = false;
                state.apply_cursor_visibility();
                proxy.disable();
                proxy.commit();
            }
            zwp_text_input_v3::Event::CommitString { text } => {
                state.ime_pending_commit = text;
            }
            zwp_text_input_v3::Event::Done { .. } => {
                if let Some(text) = state.ime_pending_commit.take()
                    && !text.is_empty()
                {
                    state.emit_text_commit(&text);
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<zwp_pointer_gesture_pinch_v1::ZwpPointerGesturePinchV1, ()> for WlApp {
    fn event(
        state: &mut Self,
        _proxy: &zwp_pointer_gesture_pinch_v1::ZwpPointerGesturePinchV1,
        event: zwp_pointer_gesture_pinch_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            zwp_pointer_gesture_pinch_v1::Event::Begin { fingers, .. } => {
                state.pinch_active = true;
                state.pinch_fingers = fingers;
                state.pinch_last_scale = 1.0;
            }
            zwp_pointer_gesture_pinch_v1::Event::Update { scale, .. } => {
                if !state.pinch_active {
                    return;
                }
                let delta = scale - state.pinch_last_scale;
                if delta.abs() < 0.02 {
                    return;
                }
                state.pinch_last_scale = scale;
                if let Some(ref hid) = state.simhid {
                    hid.send_pinch_zoom(
                        state.pointer_x,
                        state.pointer_y,
                        delta,
                        state.win_w as f64,
                        state.win_h as f64,
                    );
                } else if let Some(ref t) = state.transport {
                    let line = format!(
                        "{{\"type\":\"pinch\",\"scale\":{scale:.4},\"delta\":{delta:.4},\"x\":{:.5},\"y\":{:.5}}}\n",
                        state.pointer_x, state.pointer_y
                    );
                    let _ = t.write_line(&line);
                }
            }
            zwp_pointer_gesture_pinch_v1::Event::End { .. } => {
                state.pinch_active = false;
                state.pinch_last_scale = 1.0;
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for WlApp {
    fn event(
        state: &mut Self,
        _proxy: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        _data: &(),
        conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_pointer::Event::Enter {
                serial,
                surface_x,
                surface_y,
                ..
            } => {
                state.pointer_entered = true;
                state.pointer_enter_serial = serial;
                let (nx, ny) = state.surface_to_content_norm(surface_x, surface_y);
                state.pointer_x = nx;
                state.pointer_y = ny;
                state.apply_cursor_visibility();
            }
            wl_pointer::Event::Leave { .. } => {
                state.pointer_entered = false;
            }
            wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } => {
                let (nx, ny) = state.surface_to_content_norm(surface_x, surface_y);
                state.pointer_x = nx;
                state.pointer_y = ny;
                if let Some(ref hid) = state.simhid {
                    if hid.effective_mode() == InputMode::Pointer {
                        hid.send_pointer_at(nx, ny);
                    } else if (state.pointer_buttons & 1) != 0 {
                        hid.send_touch_move(nx, ny);
                    }
                } else if let Some(ref t) = state.transport {
                    let line = format!(
                        "{{\"type\":\"mouse_move\",\"x\":{nx:.5},\"y\":{ny:.5},\"buttons\":{}}}\n",
                        state.pointer_buttons
                    );
                    let _ = t.write_line(&line);
                }
            }
            wl_pointer::Event::Button {
                button,
                state: btn_state,
                ..
            } => {
                let down = matches!(btn_state, WEnum::Value(wl_pointer::ButtonState::Pressed));
                if button == BTN_SIDE || button == BTN_EXTRA {
                    if down {
                        let forward = button == BTN_EXTRA;
                        if let Some(ref hid) = state.simhid {
                            hid.send_edge_swipe(forward);
                        } else {
                            state.emit_action(
                                if forward {
                                    "navigate_forward"
                                } else {
                                    "navigate_back"
                                },
                                None,
                            );
                        }
                    }
                    return;
                }

                if button == BTN_MIDDLE && !down && state.suppress_middle_release {
                    state.suppress_middle_release = false;
                    return;
                }

                if button == BTN_MIDDLE
                    && down
                    && state.opts.primary_selection
                    && state.primary_offer.is_some()
                    && paste_primary_selection(state, conn)
                {
                    state.suppress_middle_release = true;
                    return;
                }

                let (onix_btn, mask) = match button {
                    BTN_LEFT => (1, 1u32),
                    BTN_MIDDLE => (2, 2u32),
                    BTN_RIGHT => (3, 4u32),
                    _ => return,
                };
                if down {
                    state.pointer_buttons |= mask;
                } else {
                    state.pointer_buttons &= !mask;
                }
                if button == BTN_LEFT {
                    state.apply_cursor_visibility();
                }

                if let Some(ref hid) = state.simhid {
                    hid.send_mouse_button(onix_btn, down, state.pointer_x, state.pointer_y);
                } else if let Some(ref t) = state.transport {
                    let ev = if down { "mouse_down" } else { "mouse_up" };
                    let line = format!(
                        "{{\"type\":\"{ev}\",\"button\":{onix_btn},\"x\":{:.5},\"y\":{:.5}}}\n",
                        state.pointer_x, state.pointer_y
                    );
                    let _ = t.write_line(&line);
                }
            }
            wl_pointer::Event::Axis { axis, value, .. } => {
                let v = value / 10.0;
                let (dx, dy) = match axis {
                    WEnum::Value(wl_pointer::Axis::HorizontalScroll) => (-v, 0.0),
                    WEnum::Value(wl_pointer::Axis::VerticalScroll) => (0.0, -v),
                    _ => (0.0, 0.0),
                };
                if state.seat_version < 5 {
                    dispatch_scroll(state, dx, dy);
                } else {
                    state.pending_axis_dx += dx;
                    state.pending_axis_dy += dy;
                    state.has_pending_axis = true;
                }
            }
            wl_pointer::Event::AxisValue120 { axis, value120 } => {
                let step = -(value120 as f64) / 120.0;
                match axis {
                    WEnum::Value(wl_pointer::Axis::HorizontalScroll) => {
                        state.pending_v120_dx += step;
                        state.has_pending_v120 = true;
                    }
                    WEnum::Value(wl_pointer::Axis::VerticalScroll) => {
                        state.pending_v120_dy += step;
                        state.has_pending_v120 = true;
                    }
                    _ => {}
                }
            }
            wl_pointer::Event::Frame => {
                if state.has_pending_v120 {
                    dispatch_scroll(state, state.pending_v120_dx, state.pending_v120_dy);
                } else if state.has_pending_axis {
                    dispatch_scroll(state, state.pending_axis_dx, state.pending_axis_dy);
                }
                state.has_pending_v120 = false;
                state.pending_v120_dx = 0.0;
                state.pending_v120_dy = 0.0;
                state.has_pending_axis = false;
                state.pending_axis_dx = 0.0;
                state.pending_axis_dy = 0.0;
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for WlApp {
    fn event(
        state: &mut Self,
        _proxy: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_keyboard::Event::Keymap { format, fd, size } => {
                if matches!(format, WEnum::Value(wl_keyboard::KeymapFormat::XkbV1)) {
                    state.xkb.load_keymap_fd(fd.as_raw_fd(), size);
                }
            }
            wl_keyboard::Event::Leave { .. } => {
                state.release_all_pressed_keys();
            }
            wl_keyboard::Event::Modifiers {
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
                ..
            } => {
                state.key_mods =
                    state
                        .xkb
                        .update_modifiers(mods_depressed, mods_latched, mods_locked, group);
            }
            wl_keyboard::Event::Key {
                key,
                state: key_state,
                ..
            } => {
                let down = matches!(key_state, WEnum::Value(wl_keyboard::KeyState::Pressed));

                if !down
                    && let Some(pos) = state.suppressed_keys.iter().position(|&k| k == key)
                {
                    state.suppressed_keys.swap_remove(pos);
                    return;
                }

                // NEVER swallow Super (MOD4/logo) compositor chords, but still allow
                // releasing keys that were already pressed before Super was held.
                if key == KEY_LEFTMETA || key == KEY_RIGHTMETA {
                    return;
                }
                if (state.key_mods & MOD_META) != 0 && (down || !state.pressed_keys.contains(&key)) {
                    return;
                }

                // Native desktop Ctrl+Q clean window exit
                if down
                    && (state.key_mods & MOD_CTRL) != 0
                    && (state.key_mods & MOD_ALT) == 0
                    && key == KEY_Q
                {
                    if !state.suppressed_keys.contains(&key) {
                        state.suppressed_keys.push(key);
                    }
                    state.closed = true;
                    state.stop_flag.store(true, Ordering::Relaxed);
                    state.wake();
                    return;
                }

                // Power-UX Ctrl+Shift hotkeys
                if down && (state.key_mods & MOD_CTRL) != 0 && (state.key_mods & MOD_SHIFT) != 0 {
                    if key == KEY_S
                        && !state.last_bgra.is_empty()
                        && state.last_bgra_w > 0
                        && state.last_bgra_h > 0
                    {
                        if !state.suppressed_keys.contains(&key) {
                            state.suppressed_keys.push(key);
                        }
                        let shot_path = if let Some(ref p) = state.opts.save_screenshot_path {
                            p.clone()
                        } else {
                            let xdg_rt = env::var("XDG_RUNTIME_DIR")
                                .ok()
                                .filter(|s| !s.is_empty())
                                .unwrap_or_else(|| "/tmp".to_string());
                            state.shot_counter += 1;
                            format!(
                                "{xdg_rt}/onix-ios-shot-{}-{}.png",
                                std::process::id(),
                                state.shot_counter
                            )
                        };
                        if write_bgra_as_png(
                            Path::new(&shot_path),
                            &state.last_bgra,
                            state.last_bgra_w,
                            state.last_bgra_h,
                        ) {
                            state.emit_action("screenshot", Some(&shot_path));
                            if let Some(ref cmd) = state.opts.on_screenshot_cmd {
                                spawn_hook_cmd(
                                    cmd,
                                    Some(&shot_path),
                                    "screenshot",
                                    state.opts.verbose,
                                );
                            }
                        }
                        return;
                    }
                    if key == KEY_P {
                        if !state.suppressed_keys.contains(&key) {
                            state.suppressed_keys.push(key);
                        }
                        state.emit_action("palette", None);
                        if let Some(ref cmd) = state.opts.on_palette_cmd {
                            spawn_hook_cmd(cmd, None, "palette", state.opts.verbose);
                        }
                        return;
                    }
                    if key == KEY_R {
                        if !state.suppressed_keys.contains(&key) {
                            state.suppressed_keys.push(key);
                        }
                        let want_land = !state.last_orient_landscape;
                        let ok = if let Some(ref hid) = state.simhid {
                            hid.send_orientation(want_land)
                        } else if let Some(ref t) = state.transport {
                            let orient = if want_land { "landscape" } else { "portrait" };
                            let line = format!(
                                "{{\"type\":\"orientation\",\"toggle\":true,\"source\":\"ctrl_shift_r\",\"orientation\":\"{orient}\"}}\n"
                            );
                            t.write_line(&line).is_ok()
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
                        return;
                    }
                    if key == KEY_H {
                        if !state.suppressed_keys.contains(&key) {
                            state.suppressed_keys.push(key);
                        }
                        if let Some(ref hid) = state.simhid {
                            let _ = hid.send_line("button home down");
                            let _ = hid.send_line("button home up");
                        } else {
                            state.emit_action("home", None);
                        }
                        return;
                    }
                }

                let kvk = evdev_to_kvk(key);
                if let Some(ref hid) = state.simhid {
                    if let Some(k) = kvk {
                        if down {
                            if !state.pressed_keys.contains(&key) {
                                state.pressed_keys.push(key);
                            }
                        } else {
                            state.pressed_keys.retain(|&pk| pk != key);
                        }
                        hid.send_key(k, down);
                    }
                    return;
                }

                if let Some(ref t) = state.transport {
                    if down {
                        if !state.pressed_keys.contains(&key) {
                            state.pressed_keys.push(key);
                        }
                    } else {
                        state.pressed_keys.retain(|&pk| pk != key);
                    }
                    let kc = kvk.unwrap_or(key as i32);
                    let line = if down {
                        let utf8 = state.xkb.key_utf8(key);
                        format!(
                            "{}\n",
                            json!({
                                "type": "key_down",
                                "keycode": kc,
                                "text": utf8,
                                "mods": state.key_mods,
                            })
                        )
                    } else {
                        format!(
                            "{}\n",
                            json!({
                                "type": "key_up",
                                "keycode": kc,
                                "mods": state.key_mods,
                            })
                        )
                    };
                    let _ = t.write_line(&line);
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_touch::WlTouch, ()> for WlApp {
    fn event(
        state: &mut Self,
        _proxy: &wl_touch::WlTouch,
        event: wl_touch::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_touch::Event::Down { id, x, y, .. } => {
                if state.active_touch_id.is_some() {
                    return;
                }
                state.active_touch_id = Some(id);
                let (nx, ny) = state.surface_to_content_norm(x, y);
                state.touch_x = nx;
                state.touch_y = ny;
                if let Some(ref hid) = state.simhid {
                    hid.send_touch_button(true, nx, ny);
                } else if let Some(ref t) = state.transport {
                    let _ = t.write_line(&format!(
                        "{{\"type\":\"mouse_down\",\"button\":1,\"x\":{nx:.5},\"y\":{ny:.5}}}\n"
                    ));
                }
            }
            wl_touch::Event::Up { id, .. } => {
                if state.active_touch_id != Some(id) {
                    return;
                }
                state.active_touch_id = None;
                if let Some(ref hid) = state.simhid {
                    hid.send_touch_button(false, state.touch_x, state.touch_y);
                } else if let Some(ref t) = state.transport {
                    let _ = t.write_line(&format!(
                        "{{\"type\":\"mouse_up\",\"button\":1,\"x\":{:.5},\"y\":{:.5}}}\n",
                        state.touch_x, state.touch_y
                    ));
                }
            }
            wl_touch::Event::Motion { id, x, y, .. } => {
                if state.active_touch_id != Some(id) {
                    return;
                }
                let (nx, ny) = state.surface_to_content_norm(x, y);
                state.touch_x = nx;
                state.touch_y = ny;
                if let Some(ref hid) = state.simhid {
                    hid.send_touch_move(nx, ny);
                } else if let Some(ref t) = state.transport {
                    let _ = t.write_line(&format!(
                        "{{\"type\":\"mouse_move\",\"x\":{nx:.5},\"y\":{ny:.5},\"buttons\":1}}\n"
                    ));
                }
            }
            wl_touch::Event::Cancel => {
                state.release_active_touch();
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for WlApp {
    fn event(
        state: &mut Self,
        seat: &wl_seat::WlSeat,
        event: wl_seat::Event,
        _data: &(),
        _conn: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(caps),
        } = event
        {
            if caps.contains(wl_seat::Capability::Pointer) {
                if state.pointer.is_none() {
                    state.pointer = Some(seat.get_pointer(qh, ()));
                    state.attach_pointer_extensions(qh);
                }
            } else {
                if let Some(pg) = state.pinch_gesture.take() {
                    pg.destroy();
                }
                if let Some(csd) = state.cursor_shape_dev.take() {
                    csd.destroy();
                }
                if let Some(p) = state.pointer.take()
                    && state.seat_version >= 3
                {
                    p.release();
                }
            }

            if caps.contains(wl_seat::Capability::Keyboard) {
                if state.keyboard.is_none() {
                    state.keyboard = Some(seat.get_keyboard(qh, ()));
                }
            } else if let Some(k) = state.keyboard.take() {
                state.release_all_pressed_keys();
                if state.seat_version >= 3 {
                    k.release();
                }
            }

            if caps.contains(wl_seat::Capability::Touch) {
                if state.touch.is_none() {
                    state.touch = Some(seat.get_touch(qh, ()));
                }
            } else if let Some(t) = state.touch.take() {
                state.release_active_touch();
                if state.seat_version >= 3 {
                    t.release();
                }
            }
        }
    }
}
