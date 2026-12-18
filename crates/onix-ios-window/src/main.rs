// SPDX-License-Identifier: Apache-2.0

//! Native Linux Wayland/X11 SDL2 per-app window client for `onix-ios-window-v1`
//! streams and direct zero-copy SFBR v3 shared-memory rings + `simhid.sock`.

mod cli;
mod gui;
mod gui_input;
mod gui_readers;
mod headless;
mod jpeg;
mod sdl2_ffi;
mod sdl_keymap;
mod splash;

#[cfg(test)]
mod tests;

use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use onix_darwin_core::proto::Transport;
use onix_darwin_core::simhid::SimHidClient;

use crate::cli::{ParseOutcome, parse_args, print_usage};
use crate::gui::run_gui;
use crate::headless::{
    run_headless_resize_test, run_headless_verify, run_headless_verify_sfbr,
};

static SIG_QUIT: AtomicBool = AtomicBool::new(false);
static SIG_RAISE: AtomicBool = AtomicBool::new(false);

extern "C" fn on_quit_signal(_sig: libc::c_int) {
    SIG_QUIT.store(true, Ordering::Relaxed);
}

extern "C" fn on_sigusr1(_sig: libc::c_int) {
    SIG_RAISE.store(true, Ordering::Relaxed);
}

fn install_signal_handlers() {
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);

        let mut sa_quit: libc::sigaction = std::mem::zeroed();
        sa_quit.sa_sigaction = on_quit_signal as *const () as usize;
        libc::sigemptyset(&mut sa_quit.sa_mask);
        sa_quit.sa_flags = 0;
        libc::sigaction(libc::SIGINT, &sa_quit, std::ptr::null_mut());
        libc::sigaction(libc::SIGTERM, &sa_quit, std::ptr::null_mut());

        let mut sa_usr1: libc::sigaction = std::mem::zeroed();
        sa_usr1.sa_sigaction = on_sigusr1 as *const () as usize;
        libc::sigemptyset(&mut sa_usr1.sa_mask);
        sa_usr1.sa_flags = 0;
        libc::sigaction(libc::SIGUSR1, &sa_usr1, std::ptr::null_mut());
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    let opts = match parse_args(&args) {
        ParseOutcome::Help => {
            print_usage(std::io::stdout());
            return ExitCode::SUCCESS;
        }
        ParseOutcome::Err(code) => return ExitCode::from(code as u8),
        ParseOutcome::Ok(o) => *o,
    };

    install_signal_handlers();

    let stop_flag = Arc::new(AtomicBool::new(false));
    let raise_flag = Arc::new(AtomicBool::new(false));
    let bridge_stop = Arc::clone(&stop_flag);
    let bridge_raise = Arc::clone(&raise_flag);
    let bridge_done = Arc::new(AtomicBool::new(false));
    let bridge_done_t = Arc::clone(&bridge_done);

    let sig_bridge = std::thread::spawn(move || {
        while !bridge_done_t.load(Ordering::Relaxed) {
            if SIG_QUIT.load(Ordering::Relaxed) {
                bridge_stop.store(true, Ordering::Relaxed);
            }
            if SIG_RAISE.swap(false, Ordering::AcqRel) {
                bridge_raise.store(true, Ordering::Release);
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    });

    let rc = if opts.sfbr_ring_path.is_some() {
        if opts.headless_verify_n > 0 {
            run_headless_verify_sfbr(&opts)
        } else if opts.headless_resize.is_some() {
            run_headless_resize_test(&opts)
        } else {
            let simhid = Arc::new(SimHidClient::new(
                opts.hid_sock_path.clone(),
                opts.ctrl_as_cmd,
            ));
            simhid.set_display_id(opts.display_id);
            run_gui(opts, None, Some(simhid), stop_flag, raise_flag)
        }
    } else if opts.headless_resize.is_some()
        && opts.headless_verify_n == 0
        && opts.socket_path.is_none()
    {
        run_headless_resize_test(&opts)
    } else {
        let sock_path = opts.socket_path.as_deref().map(Path::new);
        match Transport::open(sock_path) {
            Ok(transport) => {
                if opts.headless_verify_n > 0 {
                    run_headless_verify(&opts, &transport, &stop_flag)
                } else {
                    run_gui(opts, Some(Arc::new(transport)), None, stop_flag, raise_flag)
                }
            }
            Err(e) => {
                eprintln!(
                    "onix-ios-window: connect({}) failed: {e}",
                    opts.socket_path.as_deref().unwrap_or("stdio")
                );
                1
            }
        }
    };

    bridge_done.store(true, Ordering::Relaxed);
    let _ = sig_bridge.join();
    ExitCode::from(rc as u8)
}
