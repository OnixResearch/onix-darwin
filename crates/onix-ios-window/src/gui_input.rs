// SPDX-License-Identifier: Apache-2.0

//! SDL2 event dispatch for interactive GUI mode: window lifecycle, gamepads,
//! mouse/wheel/touch/pinch/drop-file, hotkeys, and keyboard/text forwarding.

use std::ffi::{CStr, c_int, c_void};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use onix_darwin_core::proto::{Transport, clamp_range};
use onix_darwin_core::simhid::{InputMode, SimHidClient};
use serde_json::json;

use crate::cli::{CliOpts, spawn_hook_cmd};
use crate::gui_readers::{
    GamepadManager, GuiSharedState, compute_fit_rect, gui_save_current_screenshot,
    normalize_window_fraction, normalize_window_point, send_json_line, send_raw_line,
    simhid_send_gamepad_button, simhid_send_gamepad_stick, simhid_send_pinch_touch2,
    update_host_cursor,
};
use crate::sdl_keymap::{
    SDL_SCANCODE_0, SDL_SCANCODE_B, SDL_SCANCODE_EQUALS, SDL_SCANCODE_F, SDL_SCANCODE_F11,
    SDL_SCANCODE_H, SDL_SCANCODE_KP_0, SDL_SCANCODE_KP_MINUS, SDL_SCANCODE_KP_PLUS,
    SDL_SCANCODE_MINUS, SDL_SCANCODE_P, SDL_SCANCODE_R, SDL_SCANCODE_S, SDL_SCANCODE_TAB,
    control_key_text, gamepad_axis_changed, gamepad_trigger_is_down, normalize_gamepad_axis,
    sdl_button_to_onix_button, sdl_gamepad_button_name, sdl_mod_to_onix_mods,
    sdl_scancode_to_macos_kvk,
};
use crate::sdl2_ffi::{
    KMOD_CTRL, KMOD_SHIFT, SDL_BUTTON_LMASK, SDL_BUTTON_MMASK, SDL_BUTTON_RMASK,
    SDL_CONTROLLER_AXIS_LEFTX, SDL_CONTROLLER_AXIS_LEFTY, SDL_CONTROLLER_AXIS_RIGHTX,
    SDL_CONTROLLER_AXIS_RIGHTY, SDL_CONTROLLER_AXIS_TRIGGERLEFT, SDL_CONTROLLER_AXIS_TRIGGERRIGHT,
    SDL_CONTROLLERAXISMOTION, SDL_CONTROLLERBUTTONDOWN, SDL_CONTROLLERBUTTONUP,
    SDL_CONTROLLERDEVICEADDED, SDL_CONTROLLERDEVICEREMOVED, SDL_DROPFILE, SDL_FINGERDOWN,
    SDL_FINGERMOTION, SDL_FINGERUP, SDL_GetMouseFocus, SDL_GetRendererOutputSize,
    SDL_GetWindowSize, SDL_KEYDOWN, SDL_KEYUP, SDL_MOUSEBUTTONDOWN, SDL_MOUSEBUTTONUP,
    SDL_MOUSEMOTION, SDL_MOUSEWHEEL, SDL_MOUSEWHEEL_FLIPPED, SDL_MULTIGESTURE, SDL_NUM_SCANCODES,
    SDL_QUIT, SDL_SetWindowFullscreen, SDL_SetWindowSize, SDL_TEXTINPUT,
    SDL_WINDOW_FULLSCREEN_DESKTOP, SDL_WINDOWEVENT, SDL_WINDOWEVENT_CLOSE, SDL_WINDOWEVENT_ENTER,
    SDL_WINDOWEVENT_EXPOSED, SDL_WINDOWEVENT_FOCUS_GAINED, SDL_WINDOWEVENT_FOCUS_LOST,
    SDL_WINDOWEVENT_HIDDEN, SDL_WINDOWEVENT_LEAVE, SDL_WINDOWEVENT_MINIMIZED,
    SDL_WINDOWEVENT_RESIZED, SDL_WINDOWEVENT_RESTORED, SDL_WINDOWEVENT_SHOWN,
    SDL_WINDOWEVENT_SIZE_CHANGED, SDL_free, SdlEvent, SdlRenderer, SdlWindow,
};

pub struct GuiEventCtx<'a> {
    pub opts: &'a CliOpts,
    pub shared: &'a Arc<GuiSharedState>,
    pub transport: &'a Option<Arc<Transport>>,
    pub simhid: &'a Option<Arc<SimHidClient>>,
    pub direct_sfbr: bool,
    pub win: *mut SdlWindow,
    pub ren: *mut SdlRenderer,
    pub tex_w: u32,
    pub tex_h: u32,
    pub gamepad_enabled: bool,
    pub gamepads: &'a mut GamepadManager,
    pub gui_eff_mode: InputMode,
    pub running: &'a mut bool,
    pub need_present: &'a mut bool,
    pub win_visible: &'a mut bool,
    pub win_has_focus: &'a mut bool,
    pub pointer_in_window: &'a mut bool,
    pub host_cursor_hidden: &'a mut bool,
    pub is_fullscreen: &'a mut bool,
    pub is_landscape_orient: &'a mut bool,
    pub suppress_keyup: &'a mut [bool; SDL_NUM_SCANCODES],
    pub shot_seq: &'a mut u64,
    pub last_mouse_x: &'a mut c_int,
    pub last_mouse_y: &'a mut c_int,
}

fn clamp_win_dim(v: c_int, lo: c_int, hi: c_int) -> c_int {
    v.clamp(lo, hi)
}

pub fn handle_sdl_event(ev: &SdlEvent, ctx: &mut GuiEventCtx<'_>) {
    let ev_type = ev.event_type();
    if ev_type == SDL_QUIT {
        if !ctx.direct_sfbr {
            send_raw_line(ctx.transport, "{\"type\":\"quit\"}\n");
        }
        *ctx.running = false;
    } else if ev_type == ctx.shared.sdl_eof_event {
        *ctx.running = false;
    } else if ev_type == ctx.shared.sdl_frame_event {
        *ctx.need_present = true;
    } else if ev_type == SDL_WINDOWEVENT {
        handle_window_event(ev, ctx);
    } else if ev_type == SDL_CONTROLLERDEVICEADDED && ctx.gamepad_enabled {
        ctx.gamepads
            .open_device(ev.controller_device().which, ctx.opts.verbose);
    } else if ev_type == SDL_CONTROLLERDEVICEREMOVED && ctx.gamepad_enabled {
        ctx.gamepads
            .close_by_id(ev.controller_device().which, ctx.opts.verbose);
    } else if (ev_type == SDL_CONTROLLERBUTTONDOWN || ev_type == SDL_CONTROLLERBUTTONUP)
        && ctx.gamepad_enabled
    {
        handle_gamepad_button(ev, ev_type == SDL_CONTROLLERBUTTONDOWN, ctx);
    } else if ev_type == SDL_CONTROLLERAXISMOTION && ctx.gamepad_enabled {
        handle_gamepad_axis(ev, ctx);
    } else if ev_type == SDL_DROPFILE {
        handle_drop_file(ev, ctx);
    } else if ev_type == SDL_MULTIGESTURE {
        handle_multigesture(ev, ctx);
    } else if ev_type == SDL_MOUSEMOTION {
        handle_mouse_motion(ev, ctx);
    } else if ev_type == SDL_MOUSEBUTTONDOWN || ev_type == SDL_MOUSEBUTTONUP {
        handle_mouse_button(ev, ev_type == SDL_MOUSEBUTTONDOWN, ctx);
    } else if ev_type == SDL_MOUSEWHEEL {
        handle_mouse_wheel(ev, ctx);
    } else if ev_type == SDL_FINGERDOWN || ev_type == SDL_FINGERUP || ev_type == SDL_FINGERMOTION {
        handle_touch_finger(ev, ev_type, ctx);
    } else if ev_type == SDL_KEYDOWN || ev_type == SDL_KEYUP {
        handle_key_event(ev, ev_type == SDL_KEYDOWN, ctx);
    } else if ev_type == SDL_TEXTINPUT && !ctx.direct_sfbr {
        let txt = ev.text_input();
        if !txt.is_empty() {
            send_json_line(ctx.transport, &json!({ "type": "text", "text": txt }));
        }
    }
}

fn handle_window_event(ev: &SdlEvent, ctx: &mut GuiEventCtx<'_>) {
    let wev = ev.window_event();
    match wev.event {
        SDL_WINDOWEVENT_CLOSE => {
            if !ctx.direct_sfbr {
                send_raw_line(ctx.transport, "{\"type\":\"quit\"}\n");
            }
            *ctx.running = false;
        }
        SDL_WINDOWEVENT_SIZE_CHANGED | SDL_WINDOWEVENT_RESIZED => {
            let rw = wev.data1;
            let rh = wev.data2;
            if wev.event == SDL_WINDOWEVENT_SIZE_CHANGED && !ctx.direct_sfbr {
                send_raw_line(
                    ctx.transport,
                    &format!("{{\"type\":\"resize\",\"width\":{rw},\"height\":{rh}}}\n"),
                );
            }
            if ctx.opts.auto_orientation && rw > 0 && rh > 0 && rw != rh {
                let want_landscape = rw > rh;
                if want_landscape != *ctx.is_landscape_orient {
                    *ctx.is_landscape_orient = want_landscape;
                    if ctx.direct_sfbr {
                        if let Some(hid) = ctx.simhid {
                            let _ = hid.send_orientation(*ctx.is_landscape_orient);
                        }
                    } else {
                        let ori = if *ctx.is_landscape_orient {
                            "landscape"
                        } else {
                            "portrait"
                        };
                        send_raw_line(
                            ctx.transport,
                            &format!("{{\"type\":\"orientation\",\"orientation\":\"{ori}\"}}\n"),
                        );
                    }
                }
            }
            *ctx.need_present = true;
        }
        SDL_WINDOWEVENT_EXPOSED => {
            *ctx.need_present = true;
        }
        SDL_WINDOWEVENT_ENTER => {
            *ctx.pointer_in_window = true;
            update_host_cursor(
                ctx.opts.resolve_hide_host_cursor(ctx.gui_eff_mode)
                    && *ctx.win_has_focus
                    && *ctx.pointer_in_window,
                ctx.host_cursor_hidden,
            );
        }
        SDL_WINDOWEVENT_LEAVE => {
            *ctx.pointer_in_window = false;
            update_host_cursor(false, ctx.host_cursor_hidden);
        }
        SDL_WINDOWEVENT_FOCUS_LOST => {
            *ctx.win_has_focus = false;
            update_host_cursor(false, ctx.host_cursor_hidden);
        }
        SDL_WINDOWEVENT_MINIMIZED | SDL_WINDOWEVENT_HIDDEN => {
            *ctx.win_has_focus = false;
            update_host_cursor(false, ctx.host_cursor_hidden);
            if *ctx.win_visible {
                *ctx.win_visible = false;
                ctx.shared.is_visible.store(false, Ordering::Relaxed);
                if !ctx.direct_sfbr {
                    send_raw_line(
                        ctx.transport,
                        "{\"type\":\"visibility\",\"visible\":false}\n",
                    );
                }
            }
        }
        SDL_WINDOWEVENT_SHOWN | SDL_WINDOWEVENT_RESTORED | SDL_WINDOWEVENT_FOCUS_GAINED => {
            if wev.event == SDL_WINDOWEVENT_FOCUS_GAINED {
                *ctx.win_has_focus = true;
                if unsafe { SDL_GetMouseFocus() } == ctx.win {
                    *ctx.pointer_in_window = true;
                }
                update_host_cursor(
                    ctx.opts.resolve_hide_host_cursor(ctx.gui_eff_mode)
                        && *ctx.win_has_focus
                        && *ctx.pointer_in_window,
                    ctx.host_cursor_hidden,
                );
            }
            if !*ctx.win_visible {
                *ctx.win_visible = true;
                ctx.shared.is_visible.store(true, Ordering::Relaxed);
                if !ctx.direct_sfbr {
                    send_raw_line(ctx.transport, "{\"type\":\"visibility\",\"visible\":true}\n");
                }
            }
            *ctx.need_present = true;
        }
        _ => {}
    }
}

fn handle_gamepad_button(ev: &SdlEvent, down: bool, ctx: &mut GuiEventCtx<'_>) {
    if let Some(bname) = sdl_gamepad_button_name(ev.controller_button().button) {
        if ctx.direct_sfbr {
            if let Some(hid) = ctx.simhid {
                simhid_send_gamepad_button(hid, bname, down);
            }
        } else {
            let state = if down { "down" } else { "up" };
            send_raw_line(
                ctx.transport,
                &format!("{{\"type\":\"gamepad\",\"button\":\"{bname}\",\"state\":\"{state}\"}}\n"),
            );
        }
    }
}

fn handle_gamepad_axis(ev: &SdlEvent, ctx: &mut GuiEventCtx<'_>) {
    let ax = ev.controller_axis();
    let Some(slot) = ctx.gamepads.find_mut(ax.which) else {
        return;
    };
    match ax.axis {
        SDL_CONTROLLER_AXIS_LEFTX | SDL_CONTROLLER_AXIS_LEFTY => {
            let nv = normalize_gamepad_axis(ax.value);
            let target = if ax.axis == SDL_CONTROLLER_AXIS_LEFTX {
                &mut slot.lx
            } else {
                &mut slot.ly
            };
            if gamepad_axis_changed(*target, nv) {
                *target = nv;
                if ctx.direct_sfbr {
                    if let Some(hid) = ctx.simhid {
                        simhid_send_gamepad_stick(hid, "left", slot.lx, slot.ly);
                    }
                } else {
                    send_raw_line(
                        ctx.transport,
                        &format!(
                            "{{\"type\":\"gamepad\",\"stick\":\"left\",\"x\":{:.4},\"y\":{:.4}}}\n",
                            slot.lx, slot.ly
                        ),
                    );
                }
            }
        }
        SDL_CONTROLLER_AXIS_RIGHTX | SDL_CONTROLLER_AXIS_RIGHTY => {
            let nv = normalize_gamepad_axis(ax.value);
            let target = if ax.axis == SDL_CONTROLLER_AXIS_RIGHTX {
                &mut slot.rx
            } else {
                &mut slot.ry
            };
            if gamepad_axis_changed(*target, nv) {
                *target = nv;
                if ctx.direct_sfbr {
                    if let Some(hid) = ctx.simhid {
                        simhid_send_gamepad_stick(hid, "right", slot.rx, slot.ry);
                    }
                } else {
                    send_raw_line(
                        ctx.transport,
                        &format!(
                            "{{\"type\":\"gamepad\",\"stick\":\"right\",\"x\":{:.4},\"y\":{:.4}}}\n",
                            slot.rx, slot.ry
                        ),
                    );
                }
            }
        }
        SDL_CONTROLLER_AXIS_TRIGGERLEFT | SDL_CONTROLLER_AXIS_TRIGGERRIGHT => {
            let down = gamepad_trigger_is_down(ax.value);
            let (is_left, prev) = if ax.axis == SDL_CONTROLLER_AXIS_TRIGGERLEFT {
                (true, &mut slot.l2_down)
            } else {
                (false, &mut slot.r2_down)
            };
            if down != *prev {
                *prev = down;
                let btn = if is_left { "l2" } else { "r2" };
                if ctx.direct_sfbr {
                    if let Some(hid) = ctx.simhid {
                        simhid_send_gamepad_button(hid, btn, down);
                    }
                } else {
                    let state = if down { "down" } else { "up" };
                    send_raw_line(
                        ctx.transport,
                        &format!(
                            "{{\"type\":\"gamepad\",\"button\":\"{btn}\",\"state\":\"{state}\"}}\n"
                        ),
                    );
                }
            }
        }
        _ => {}
    }
}

fn handle_drop_file(ev: &SdlEvent, ctx: &mut GuiEventCtx<'_>) {
    let fptr = ev.drop_file_ptr();
    if fptr.is_null() {
        return;
    }
    let file_str = unsafe { CStr::from_ptr(fptr) }.to_string_lossy().into_owned();
    if ctx.direct_sfbr {
        if let Some(ref cmd) = ctx.opts.on_drop_cmd {
            spawn_hook_cmd(cmd, Some(&file_str), "drop", ctx.opts.verbose);
        }
    } else {
        send_json_line(
            ctx.transport,
            &json!({ "type": "drop_file", "path": file_str }),
        );
    }
    unsafe {
        SDL_free(fptr.cast::<c_void>());
    }
}

fn handle_multigesture(ev: &SdlEvent, ctx: &mut GuiEventCtx<'_>) {
    let mg = ev.multi_gesture();
    if mg.num_fingers == 2 && mg.d_dist.abs() > 1e-5 {
        let scale = clamp_range(1.0 + (mg.d_dist as f64) * 4.0, 0.1, 10.0);
        let (nx, ny) = normalize_window_fraction(
            ctx.win,
            ctx.ren,
            mg.x as f64,
            mg.y as f64,
            ctx.tex_w,
            ctx.tex_h,
        );
        if ctx.direct_sfbr {
            if let Some(hid) = ctx.simhid {
                let geom = ctx
                    .shared
                    .frame
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .last_geom;
                simhid_send_pinch_touch2(hid, geom, nx, ny, scale);
            }
        } else {
            send_raw_line(
                ctx.transport,
                &format!(
                    "{{\"type\":\"pinch\",\"x\":{nx:.6},\"y\":{ny:.6},\"scale\":{scale:.6}}}\n"
                ),
            );
        }
    }
}

fn handle_mouse_motion(ev: &SdlEvent, ctx: &mut GuiEventCtx<'_>) {
    let mm = ev.mouse_motion();
    *ctx.last_mouse_x = mm.x;
    *ctx.last_mouse_y = mm.y;
    if !*ctx.pointer_in_window {
        *ctx.pointer_in_window = true;
        update_host_cursor(
            ctx.opts.resolve_hide_host_cursor(ctx.gui_eff_mode)
                && *ctx.win_has_focus
                && *ctx.pointer_in_window,
            ctx.host_cursor_hidden,
        );
    }
    let (nx, ny) = normalize_window_point(ctx.win, ctx.ren, mm.x, mm.y, ctx.tex_w, ctx.tex_h);
    if ctx.direct_sfbr {
        if let Some(hid) = ctx.simhid {
            if hid.effective_mode() == InputMode::Pointer {
                hid.send_pointer_at(nx, ny);
            } else if (mm.state & SDL_BUTTON_LMASK) != 0 {
                hid.send_touch_move(nx, ny);
            }
        }
    } else {
        let mut btn_mask = 0u32;
        if (mm.state & SDL_BUTTON_LMASK) != 0 {
            btn_mask |= 1;
        }
        if (mm.state & SDL_BUTTON_MMASK) != 0 {
            btn_mask |= 2;
        }
        if (mm.state & SDL_BUTTON_RMASK) != 0 {
            btn_mask |= 4;
        }
        send_raw_line(
            ctx.transport,
            &format!(
                "{{\"type\":\"mouse_move\",\"x\":{nx:.6},\"y\":{ny:.6},\"buttons\":{btn_mask}}}\n"
            ),
        );
    }
}

fn handle_mouse_button(ev: &SdlEvent, down: bool, ctx: &mut GuiEventCtx<'_>) {
    let mb = ev.mouse_button();
    let Some(btn) = sdl_button_to_onix_button(mb.button) else {
        return;
    };
    *ctx.last_mouse_x = mb.x;
    *ctx.last_mouse_y = mb.y;
    let (nx, ny) = normalize_window_point(ctx.win, ctx.ren, mb.x, mb.y, ctx.tex_w, ctx.tex_h);
    if ctx.direct_sfbr {
        if let Some(hid) = ctx.simhid {
            hid.send_mouse_button(btn, down, nx, ny);
        }
    } else {
        let kind = if down { "mouse_down" } else { "mouse_up" };
        send_raw_line(
            ctx.transport,
            &format!("{{\"type\":\"{kind}\",\"button\":{btn},\"x\":{nx:.6},\"y\":{ny:.6}}}\n"),
        );
    }
}

fn handle_mouse_wheel(ev: &SdlEvent, ctx: &mut GuiEventCtx<'_>) {
    let mw = ev.mouse_wheel();
    let mut dx = if mw.precise_x != 0.0 || mw.precise_y != 0.0 {
        mw.precise_x as f64
    } else {
        mw.x as f64
    };
    let mut dy = if mw.precise_x != 0.0 || mw.precise_y != 0.0 {
        mw.precise_y as f64
    } else {
        mw.y as f64
    };
    if mw.direction == SDL_MOUSEWHEEL_FLIPPED {
        dx = -dx;
        dy = -dy;
    }
    let (nx, ny) = normalize_window_point(
        ctx.win,
        ctx.ren,
        *ctx.last_mouse_x,
        *ctx.last_mouse_y,
        ctx.tex_w,
        ctx.tex_h,
    );
    if ctx.direct_sfbr {
        if let Some(hid) = ctx.simhid {
            let mut out_w: c_int = 0;
            let mut out_h: c_int = 0;
            unsafe {
                SDL_GetRendererOutputSize(ctx.ren, &mut out_w, &mut out_h);
            }
            let dst = compute_fit_rect(out_w, out_h, ctx.tex_w, ctx.tex_h);
            let pw = if dst.w > 0 {
                dst.w as f64
            } else {
                ctx.tex_w.max(1) as f64
            };
            let ph = if dst.h > 0 {
                dst.h as f64
            } else {
                ctx.tex_h.max(1) as f64
            };
            hid.send_scroll(nx, ny, dx, dy, pw, ph);
        }
    } else {
        send_raw_line(
            ctx.transport,
            &format!(
                "{{\"type\":\"scroll\",\"dx\":{dx:.4},\"dy\":{dy:.4},\"x\":{nx:.6},\"y\":{ny:.6}}}\n"
            ),
        );
    }
}

fn handle_touch_finger(ev: &SdlEvent, ev_type: u32, ctx: &mut GuiEventCtx<'_>) {
    let tf = ev.touch_finger();
    let (nx, ny) = normalize_window_fraction(
        ctx.win,
        ctx.ren,
        tf.x as f64,
        tf.y as f64,
        ctx.tex_w,
        ctx.tex_h,
    );
    if ctx.direct_sfbr {
        if let Some(hid) = ctx.simhid {
            if ev_type == SDL_FINGERMOTION {
                hid.send_touch_move(nx, ny);
            } else {
                hid.send_touch_button(ev_type == SDL_FINGERDOWN, nx, ny);
            }
        }
    } else if ev_type == SDL_FINGERMOTION {
        send_raw_line(
            ctx.transport,
            &format!("{{\"type\":\"mouse_move\",\"x\":{nx:.6},\"y\":{ny:.6},\"buttons\":1}}\n"),
        );
    } else {
        let kind = if ev_type == SDL_FINGERDOWN {
            "mouse_down"
        } else {
            "mouse_up"
        };
        send_raw_line(
            ctx.transport,
            &format!("{{\"type\":\"{kind}\",\"button\":1,\"x\":{nx:.6},\"y\":{ny:.6}}}\n"),
        );
    }
}

fn handle_key_event(ev: &SdlEvent, down: bool, ctx: &mut GuiEventCtx<'_>) {
    let ke = ev.key_event();
    let sc = ke.scancode;
    let sc_idx = sc as usize;
    let ctrl_shift = ((ke.keymod & KMOD_CTRL) != 0) && ((ke.keymod & KMOD_SHIFT) != 0);

    if !down && sc_idx < SDL_NUM_SCANCODES && ctx.suppress_keyup[sc_idx] {
        ctx.suppress_keyup[sc_idx] = false;
        return;
    }

    // F11 or Ctrl+Shift+F: toggle borderless desktop fullscreen
    if down && (sc == SDL_SCANCODE_F11 || (ctrl_shift && sc == SDL_SCANCODE_F)) {
        if !ke.repeat {
            *ctx.is_fullscreen = !*ctx.is_fullscreen;
            unsafe {
                SDL_SetWindowFullscreen(
                    ctx.win,
                    if *ctx.is_fullscreen {
                        SDL_WINDOW_FULLSCREEN_DESKTOP
                    } else {
                        0
                    },
                );
            }
            *ctx.need_present = true;
        }
        if sc_idx < SDL_NUM_SCANCODES {
            ctx.suppress_keyup[sc_idx] = true;
        }
        return;
    }

    if down && ctrl_shift && handle_ctrl_shift_hotkey(sc, ke.repeat, ctx) {
        if sc_idx < SDL_NUM_SCANCODES {
            ctx.suppress_keyup[sc_idx] = true;
        }
        return;
    }

    let Some(kvk) = sdl_scancode_to_macos_kvk(sc) else {
        return;
    };
    if ctx.direct_sfbr {
        if !(down && ke.repeat)
            && let Some(hid) = ctx.simhid
        {
            hid.send_key(kvk, down);
        }
    } else {
        let out_kvk = if ctx.opts.ctrl_as_cmd {
            match kvk {
                59 => 55,
                62 => 54,
                other => other,
            }
        } else {
            kvk
        };
        let mods = sdl_mod_to_onix_mods(ke.keymod, ctx.opts.ctrl_as_cmd);
        if down {
            let ct = control_key_text(sc);
            send_json_line(
                ctx.transport,
                &json!({
                    "type": "key_down",
                    "keycode": out_kvk,
                    "text": ct,
                    "mods": mods,
                }),
            );
        } else {
            send_raw_line(
                ctx.transport,
                &format!("{{\"type\":\"key_up\",\"keycode\":{out_kvk},\"mods\":{mods}}}\n"),
            );
        }
    }
}

fn handle_ctrl_shift_hotkey(sc: u32, repeat: bool, ctx: &mut GuiEventCtx<'_>) -> bool {
    match sc {
        SDL_SCANCODE_R => {
            if !repeat {
                *ctx.is_landscape_orient = !*ctx.is_landscape_orient;
                if ctx.direct_sfbr {
                    if let Some(hid) = ctx.simhid {
                        let _ = hid.send_orientation(*ctx.is_landscape_orient);
                    }
                } else {
                    let ori = if *ctx.is_landscape_orient {
                        "landscape"
                    } else {
                        "portrait"
                    };
                    send_raw_line(
                        ctx.transport,
                        &format!(
                            "{{\"type\":\"orientation\",\"toggle\":true,\"source\":\"ctrl_shift_r\",\"orientation\":\"{ori}\"}}\n"
                        ),
                    );
                }
            }
            true
        }
        SDL_SCANCODE_S => {
            if !repeat
                && let Some(shot_path) =
                    gui_save_current_screenshot(ctx.shared, None, ctx.shot_seq)
            {
                if let Some(ref cmd) = ctx.opts.on_screenshot_cmd {
                    spawn_hook_cmd(cmd, Some(&shot_path), "screenshot", ctx.opts.verbose);
                }
                if !ctx.direct_sfbr {
                    send_json_line(
                        ctx.transport,
                        &json!({
                            "type": "action",
                            "action": "screenshot",
                            "path": shot_path,
                        }),
                    );
                }
            }
            true
        }
        SDL_SCANCODE_B => {
            if !repeat {
                if ctx.direct_sfbr {
                    if let Some(hid) = ctx.simhid {
                        let _ = hid.send_line("biometric match face");
                    }
                } else {
                    send_raw_line(
                        ctx.transport,
                        "{\"type\":\"action\",\"action\":\"biometric_match\"}\n",
                    );
                }
            }
            true
        }
        SDL_SCANCODE_H => {
            if !repeat {
                if ctx.direct_sfbr {
                    if let Some(hid) = ctx.simhid {
                        let _ = hid.send_line("button home down");
                        let _ = hid.send_line("button home up");
                    }
                } else {
                    send_raw_line(ctx.transport, "{\"type\":\"action\",\"action\":\"home\"}\n");
                }
            }
            true
        }
        SDL_SCANCODE_TAB => {
            if !repeat {
                if ctx.direct_sfbr {
                    if let Some(hid) = ctx.simhid {
                        let _ = hid.send_line("appswitcher");
                    }
                } else {
                    send_raw_line(
                        ctx.transport,
                        "{\"type\":\"action\",\"action\":\"appswitcher\"}\n",
                    );
                }
            }
            true
        }
        SDL_SCANCODE_P => {
            if !repeat {
                if let Some(ref cmd) = ctx.opts.on_palette_cmd {
                    spawn_hook_cmd(cmd, None, "palette", ctx.opts.verbose);
                }
                if !ctx.direct_sfbr {
                    send_raw_line(
                        ctx.transport,
                        "{\"type\":\"action\",\"action\":\"palette\"}\n",
                    );
                }
            }
            true
        }
        SDL_SCANCODE_0 | SDL_SCANCODE_KP_0 => {
            if !repeat && !*ctx.is_fullscreen {
                let nw = clamp_win_dim(ctx.opts.init_width, 160, 3840);
                let nh = clamp_win_dim(ctx.opts.init_height, 160, 2160);
                unsafe {
                    SDL_SetWindowSize(ctx.win, nw, nh);
                }
                *ctx.need_present = true;
            }
            true
        }
        SDL_SCANCODE_EQUALS | SDL_SCANCODE_KP_PLUS | SDL_SCANCODE_MINUS | SDL_SCANCODE_KP_MINUS => {
            if !repeat && !*ctx.is_fullscreen {
                let factor = if sc == SDL_SCANCODE_EQUALS || sc == SDL_SCANCODE_KP_PLUS {
                    1.15
                } else {
                    0.87
                };
                let mut cw: c_int = 0;
                let mut ch: c_int = 0;
                unsafe {
                    SDL_GetWindowSize(ctx.win, &mut cw, &mut ch);
                }
                let nw = clamp_win_dim(((cw as f64) * factor + 0.5) as c_int, 160, 3840);
                let nh = clamp_win_dim(((ch as f64) * factor + 0.5) as c_int, 160, 2160);
                unsafe {
                    SDL_SetWindowSize(ctx.win, nw, nh);
                }
                *ctx.need_present = true;
            }
            true
        }
        _ => false,
    }
}
