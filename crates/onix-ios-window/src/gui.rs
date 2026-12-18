// SPDX-License-Identifier: Apache-2.0

//! Interactive SDL2 Wayland/X11 GUI lifecycle and presentation loop for
//! `onix-ios-window`.

use std::env;
use std::ffi::{CStr, CString, c_int, c_void};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use onix_darwin_core::proto::Transport;
use onix_darwin_core::simhid::SimHidClient;
use onix_darwin_core::time::now_monotonic_ns;

use crate::cli::{CliOpts, spawn_hook_cmd};
use crate::gui_input::{GuiEventCtx, handle_sdl_event};
use crate::gui_readers::{
    FrameBufferState, GamepadManager, GuiSharedState, compute_fit_rect,
    gui_save_current_screenshot, send_raw_line, sfbr_reader_thread, stream_reader_thread,
    update_host_cursor,
};
use crate::sdl2_ffi::{
    SDL_BLENDMODE_BLEND, SDL_CreateRenderer, SDL_CreateTexture, SDL_CreateWindow, SDL_DROPFILE,
    SDL_DestroyRenderer, SDL_DestroyTexture, SDL_DestroyWindow, SDL_ENABLE, SDL_EventState,
    SDL_GetCurrentVideoDriver, SDL_GetRendererOutputSize, SDL_GetWindowFlags, SDL_HINT_APP_ID,
    SDL_HINT_RENDER_SCALE_QUALITY, SDL_HINT_VIDEO_ALLOW_SCREENSAVER, SDL_HINT_VIDEODRIVER,
    SDL_INIT_EVENTS, SDL_INIT_GAMECONTROLLER, SDL_INIT_VIDEO, SDL_Init, SDL_InitSubSystem,
    SDL_NUM_SCANCODES, SDL_NumJoysticks, SDL_PIXELFORMAT_BGRA32, SDL_PollEvent, SDL_Quit,
    SDL_RENDERER_ACCELERATED, SDL_RENDERER_PRESENTVSYNC, SDL_RENDERER_SOFTWARE, SDL_RaiseWindow,
    SDL_RegisterEvents, SDL_RenderClear, SDL_RenderCopy, SDL_RenderPresent, SDL_RestoreWindow,
    SDL_SetHint, SDL_SetRenderDrawColor, SDL_SetTextureBlendMode, SDL_SetWindowOpacity,
    SDL_SetWindowTitle, SDL_ShowCursor, SDL_ShowWindow, SDL_StartTextInput, SDL_StopTextInput,
    SDL_TEXTUREACCESS_STATIC, SDL_TEXTUREACCESS_STREAMING, SDL_UpdateTexture,
    SDL_WINDOW_ALLOW_HIGHDPI, SDL_WINDOW_ALWAYS_ON_TOP, SDL_WINDOW_BORDERLESS,
    SDL_WINDOW_FULLSCREEN_DESKTOP, SDL_WINDOW_INPUT_FOCUS, SDL_WINDOW_MOUSE_FOCUS,
    SDL_WINDOW_RESIZABLE, SDL_WINDOWPOS_UNDEFINED, SDL_WaitEventTimeout, SdlEvent, SdlTexture,
    sdl_error_string,
};
use crate::splash::{load_splash_icon, render_launch_splash};

pub fn run_gui(
    opts: CliOpts,
    transport: Option<Arc<Transport>>,
    simhid: Option<Arc<SimHidClient>>,
    sig_quit: Arc<AtomicBool>,
    sig_raise: Arc<AtomicBool>,
) -> i32 {
    let direct_sfbr = opts.sfbr_ring_path.is_some();

    if env::var_os("SDL_VIDEODRIVER").is_none() && env::var_os("WAYLAND_DISPLAY").is_some() {
        unsafe {
            SDL_SetHint(SDL_HINT_VIDEODRIVER.as_ptr(), c"wayland,x11".as_ptr());
        }
    }

    let app_id = opts
        .app_id
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or("org.onixos.ios-window");
    if let Ok(c_app_id) = CString::new(app_id) {
        unsafe {
            SDL_SetHint(SDL_HINT_APP_ID.as_ptr(), c_app_id.as_ptr());
        }
    }
    unsafe {
        SDL_SetHint(SDL_HINT_RENDER_SCALE_QUALITY.as_ptr(), c"2".as_ptr());
        SDL_SetHint(SDL_HINT_VIDEO_ALLOW_SCREENSAVER.as_ptr(), c"1".as_ptr());
    }

    if unsafe { SDL_Init(SDL_INIT_VIDEO | SDL_INIT_EVENTS) } != 0 {
        eprintln!("onix-ios-window: SDL_Init failed: {}", sdl_error_string());
        return 1;
    }

    let mut gamepad_enabled = opts.resolve_gamepad();
    let mut gamepads = GamepadManager::new();
    if gamepad_enabled {
        if unsafe { SDL_InitSubSystem(SDL_INIT_GAMECONTROLLER) } != 0 {
            if opts.verbose {
                eprintln!(
                    "onix-ios-window: SDL_INIT_GAMECONTROLLER unavailable (continuing): {}",
                    sdl_error_string()
                );
            }
            gamepad_enabled = false;
        } else {
            let njoy = unsafe { SDL_NumJoysticks() };
            for idx in 0..njoy {
                gamepads.open_device(idx, opts.verbose);
            }
        }
    }

    if opts.verbose {
        let drv = unsafe {
            let p = SDL_GetCurrentVideoDriver();
            if p.is_null() {
                "unknown".to_string()
            } else {
                CStr::from_ptr(p).to_string_lossy().into_owned()
            }
        };
        eprintln!(
            "onix-ios-window: video_driver={drv} app_id={app_id} mode={} gamepad={}",
            if direct_sfbr { "direct-sfbr" } else { "stream" },
            if gamepad_enabled { "on" } else { "off" }
        );
    }

    let mut win_flags = SDL_WINDOW_RESIZABLE | SDL_WINDOW_ALLOW_HIGHDPI;
    if opts.borderless {
        win_flags |= SDL_WINDOW_BORDERLESS;
    }
    if opts.always_on_top {
        win_flags |= SDL_WINDOW_ALWAYS_ON_TOP;
    }
    if opts.fullscreen {
        win_flags |= SDL_WINDOW_FULLSCREEN_DESKTOP;
    }

    let title_str = opts
        .title
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or("OnixOS iOS Window");
    let c_title =
        CString::new(title_str).unwrap_or_else(|_| CString::new("OnixOS iOS Window").unwrap());

    let win = unsafe {
        SDL_CreateWindow(
            c_title.as_ptr(),
            SDL_WINDOWPOS_UNDEFINED,
            SDL_WINDOWPOS_UNDEFINED,
            opts.init_width,
            opts.init_height,
            win_flags,
        )
    };
    if win.is_null() {
        eprintln!(
            "onix-ios-window: SDL_CreateWindow failed: {}",
            sdl_error_string()
        );
        gamepads.close_all();
        unsafe {
            SDL_Quit();
        }
        return 1;
    }

    if (opts.has_opacity || opts.opacity < 1.0)
        && unsafe { SDL_SetWindowOpacity(win, opts.opacity as f32) } != 0
        && opts.verbose
    {
        eprintln!(
            "onix-ios-window: SDL_SetWindowOpacity({:.3}) warning: {}",
            opts.opacity,
            sdl_error_string()
        );
    }

    let mut ren =
        unsafe { SDL_CreateRenderer(win, -1, SDL_RENDERER_ACCELERATED | SDL_RENDERER_PRESENTVSYNC) };
    if ren.is_null() {
        ren = unsafe { SDL_CreateRenderer(win, -1, SDL_RENDERER_SOFTWARE) };
    }
    if ren.is_null() {
        eprintln!(
            "onix-ios-window: SDL_CreateRenderer failed: {}",
            sdl_error_string()
        );
        unsafe {
            SDL_DestroyWindow(win);
        }
        gamepads.close_all();
        unsafe {
            SDL_Quit();
        }
        return 1;
    }

    unsafe {
        SDL_EventState(SDL_DROPFILE, SDL_ENABLE);
        SDL_StartTextInput();
    }

    let mut splash_active = opts.splash_is_configured();
    let mut splash_icon_tex: *mut SdlTexture = std::ptr::null_mut();
    let splash_start_ns = now_monotonic_ns();
    if splash_active {
        if let Some(ref icon_path) = opts.splash_icon_path
            && !icon_path.is_empty()
            && let Some(mut icon) = load_splash_icon(Path::new(icon_path), opts.verbose)
        {
            icon.apply_rounded_mask();
            splash_icon_tex = unsafe {
                SDL_CreateTexture(
                    ren,
                    SDL_PIXELFORMAT_BGRA32,
                    SDL_TEXTUREACCESS_STATIC,
                    icon.width as c_int,
                    icon.height as c_int,
                )
            };
            if !splash_icon_tex.is_null() {
                unsafe {
                    SDL_SetTextureBlendMode(splash_icon_tex, SDL_BLENDMODE_BLEND);
                    SDL_UpdateTexture(
                        splash_icon_tex,
                        std::ptr::null(),
                        icon.bgra.as_ptr().cast::<c_void>(),
                        (icon.width * 4) as c_int,
                    );
                }
            }
        }
        let mut init_out_w: c_int = 0;
        let mut init_out_h: c_int = 0;
        unsafe {
            SDL_GetRendererOutputSize(ren, &mut init_out_w, &mut init_out_h);
        }
        render_launch_splash(
            ren,
            init_out_w,
            init_out_h,
            splash_icon_tex,
            opts.splash_text.as_deref(),
            0,
        );
        unsafe {
            SDL_RenderPresent(ren);
        }
    }

    let mut gui_eff_mode = opts
        .input_mode
        .resolve(opts.init_width as u32, opts.init_height as u32);
    let base_event = unsafe { SDL_RegisterEvents(2) };
    if base_event == u32::MAX {
        eprintln!("onix-ios-window: SDL_RegisterEvents(2) failed");
        unsafe {
            if !splash_icon_tex.is_null() {
                SDL_DestroyTexture(splash_icon_tex);
            }
            SDL_StopTextInput();
            SDL_DestroyRenderer(ren);
            SDL_DestroyWindow(win);
        }
        gamepads.close_all();
        unsafe {
            SDL_Quit();
        }
        return 1;
    }

    let sdl_alive = Arc::new(Mutex::new(true));
    let shared = Arc::new(GuiSharedState {
        opts: opts.clone(),
        transport: transport.clone(),
        simhid: simhid.clone(),
        sdl_frame_event: base_event,
        sdl_eof_event: base_event.wrapping_add(1),
        sdl_alive: Arc::clone(&sdl_alive),
        frame: Mutex::new(FrameBufferState {
            effective_mode: Some(gui_eff_mode),
            ..FrameBufferState::default()
        }),
        is_visible: AtomicBool::new(true),
        stop: AtomicBool::new(false),
    });

    let thread_state = Arc::clone(&shared);
    let reader_handle = thread::Builder::new()
        .name(if direct_sfbr {
            "sfbr-reader".to_string()
        } else {
            "stream-reader".to_string()
        })
        .spawn(move || {
            if direct_sfbr {
                sfbr_reader_thread(thread_state);
            } else {
                stream_reader_thread(thread_state);
            }
        });

    let reader_handle = match reader_handle {
        Ok(h) => h,
        Err(e) => {
            eprintln!("onix-ios-window: failed to spawn reader thread: {e}");
            unsafe {
                if !splash_icon_tex.is_null() {
                    SDL_DestroyTexture(splash_icon_tex);
                }
                SDL_StopTextInput();
                SDL_DestroyRenderer(ren);
                SDL_DestroyWindow(win);
            }
            gamepads.close_all();
            unsafe {
                SDL_Quit();
            }
            return 1;
        }
    };

    let mut tex: *mut SdlTexture = std::ptr::null_mut();
    let mut tex_w = 0u32;
    let mut tex_h = 0u32;
    let mut rendered_seq = 0u64;
    let mut running = true;
    let mut win_visible = true;
    let init_wflags = unsafe { SDL_GetWindowFlags(win) };
    let mut win_has_focus = (init_wflags & SDL_WINDOW_INPUT_FOCUS) != 0;
    let mut pointer_in_window = (init_wflags & SDL_WINDOW_MOUSE_FOCUS) != 0;
    let mut host_cursor_hidden = false;
    update_host_cursor(
        opts.resolve_hide_host_cursor(gui_eff_mode) && win_has_focus && pointer_in_window,
        &mut host_cursor_hidden,
    );
    let mut is_fullscreen = opts.fullscreen;
    let mut is_landscape_orient = (opts.init_width > opts.init_height)
        || opts.landscape
        || matches!(opts.rotate_deg, Some(90 | 270));
    let mut suppress_keyup = [false; SDL_NUM_SCANCODES];
    let mut shot_seq = 0u64;
    let mut initial_shot_saved = false;
    let mut last_mouse_x: c_int = 0;
    let mut last_mouse_y: c_int = 0;

    while running && !sig_quit.load(Ordering::Relaxed) {
        let mut ev = SdlEvent::zeroed();
        let wait_ms = if splash_active && rendered_seq == 0 {
            20
        } else {
            50
        };
        let has_event = unsafe { SDL_WaitEventTimeout(&mut ev, wait_ms) } != 0;
        let mut need_present = false;

        if sig_raise.swap(false, Ordering::AcqRel) {
            unsafe {
                SDL_ShowWindow(win);
                SDL_RestoreWindow(win);
                SDL_RaiseWindow(win);
            }
            if !win_visible {
                win_visible = true;
                shared.is_visible.store(true, Ordering::Relaxed);
                if !direct_sfbr {
                    send_raw_line(&transport, "{\"type\":\"visibility\",\"visible\":true}\n");
                }
            }
            need_present = true;
        }

        if !has_event {
            if splash_active && rendered_seq == 0 {
                need_present = true;
            }
            if !need_present {
                continue;
            }
        } else {
            loop {
                {
                    let mut ctx = GuiEventCtx {
                        opts: &opts,
                        shared: &shared,
                        transport: &transport,
                        simhid: &simhid,
                        direct_sfbr,
                        win,
                        ren,
                        tex_w,
                        tex_h,
                        gamepad_enabled,
                        gamepads: &mut gamepads,
                        gui_eff_mode,
                        running: &mut running,
                        need_present: &mut need_present,
                        win_visible: &mut win_visible,
                        win_has_focus: &mut win_has_focus,
                        pointer_in_window: &mut pointer_in_window,
                        host_cursor_hidden: &mut host_cursor_hidden,
                        is_fullscreen: &mut is_fullscreen,
                        is_landscape_orient: &mut is_landscape_orient,
                        suppress_keyup: &mut suppress_keyup,
                        shot_seq: &mut shot_seq,
                        last_mouse_x: &mut last_mouse_x,
                        last_mouse_y: &mut last_mouse_y,
                    };
                    handle_sdl_event(&ev, &mut ctx);
                }
                if !running || unsafe { SDL_PollEvent(&mut ev) } == 0 {
                    break;
                }
            }
        }

        if !running {
            break;
        }

        if sig_raise.swap(false, Ordering::AcqRel) {
            unsafe {
                SDL_ShowWindow(win);
                SDL_RestoreWindow(win);
                SDL_RaiseWindow(win);
            }
            need_present = true;
        }

        if need_present {
            let mut mode_changed = false;
            {
                let mut f = shared.frame.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(new_title) = f.pending_title.take()
                    && let Ok(c_new) = CString::new(new_title)
                {
                    unsafe {
                        SDL_SetWindowTitle(win, c_new.as_ptr());
                    }
                }
                if let Some(eff) = f.effective_mode
                    && eff != gui_eff_mode
                {
                    gui_eff_mode = eff;
                    mode_changed = true;
                }
                if f.frame_seq != rendered_seq && !f.bgra.is_empty() && f.width > 0 && f.height > 0
                {
                    if tex.is_null() || tex_w != f.width || tex_h != f.height {
                        if !tex.is_null() {
                            unsafe {
                                SDL_DestroyTexture(tex);
                            }
                        }
                        tex = unsafe {
                            SDL_CreateTexture(
                                ren,
                                SDL_PIXELFORMAT_BGRA32,
                                SDL_TEXTUREACCESS_STREAMING,
                                f.width as c_int,
                                f.height as c_int,
                            )
                        };
                        tex_w = f.width;
                        tex_h = f.height;
                    }
                    if !tex.is_null() {
                        unsafe {
                            SDL_UpdateTexture(
                                tex,
                                std::ptr::null(),
                                f.bgra.as_ptr().cast::<c_void>(),
                                (f.width * 4) as c_int,
                            );
                        }
                        rendered_seq = f.frame_seq;
                    }
                }
            }

            if mode_changed {
                update_host_cursor(
                    opts.resolve_hide_host_cursor(gui_eff_mode)
                        && win_has_focus
                        && pointer_in_window,
                    &mut host_cursor_hidden,
                );
            }

            if rendered_seq > 0 && splash_active {
                splash_active = false;
                if !splash_icon_tex.is_null() {
                    unsafe {
                        SDL_DestroyTexture(splash_icon_tex);
                    }
                    splash_icon_tex = std::ptr::null_mut();
                }
            }

            if let Some(ref explicit_shot) = opts.save_screenshot_path
                && !initial_shot_saved
                && rendered_seq > 0
                && let Some(shot_path) =
                    gui_save_current_screenshot(&shared, Some(explicit_shot), &mut shot_seq)
            {
                initial_shot_saved = true;
                if let Some(ref cmd) = opts.on_screenshot_cmd {
                    spawn_hook_cmd(cmd, Some(&shot_path), "screenshot", opts.verbose);
                }
            }

            let mut out_w: c_int = 0;
            let mut out_h: c_int = 0;
            unsafe {
                SDL_GetRendererOutputSize(ren, &mut out_w, &mut out_h);
            }
            if rendered_seq == 0 && splash_active {
                let el_ns = now_monotonic_ns().saturating_sub(splash_start_ns);
                render_launch_splash(
                    ren,
                    out_w,
                    out_h,
                    splash_icon_tex,
                    opts.splash_text.as_deref(),
                    el_ns,
                );
            } else {
                unsafe {
                    SDL_SetRenderDrawColor(ren, 0, 0, 0, 255);
                    SDL_RenderClear(ren);
                    if !tex.is_null() && tex_w > 0 && tex_h > 0 {
                        let dst = compute_fit_rect(out_w, out_h, tex_w, tex_h);
                        SDL_RenderCopy(ren, tex, std::ptr::null(), &dst);
                    }
                }
            }
            unsafe {
                SDL_RenderPresent(ren);
            }
        }
    }

    if sig_quit.load(Ordering::Relaxed) && !direct_sfbr {
        send_raw_line(&transport, "{\"type\":\"quit\"}\n");
    }

    shared.stop.store(true, Ordering::Relaxed);
    if !direct_sfbr && let Some(ref t) = transport {
        t.shutdown_read();
    }
    if direct_sfbr || transport.as_ref().is_some_and(|t| t.is_socket()) {
        let _ = reader_handle.join();
    }

    unsafe {
        SDL_ShowCursor(SDL_ENABLE);
    }
    gamepads.close_all();
    unsafe {
        if !splash_icon_tex.is_null() {
            SDL_DestroyTexture(splash_icon_tex);
        }
        if !tex.is_null() {
            SDL_DestroyTexture(tex);
        }
        SDL_StopTextInput();
        SDL_DestroyRenderer(ren);
        SDL_DestroyWindow(win);
    }
    {
        let mut alive = sdl_alive.lock().unwrap_or_else(|e| e.into_inner());
        *alive = false;
    }
    unsafe {
        SDL_Quit();
    }
    0
}
