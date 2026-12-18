// SPDX-License-Identifier: Apache-2.0

#![recursion_limit = "256"]

//! Pure native Wayland GPU DMA-BUF + Fractional HiDPI + Text-Input v3 +
//! Seamless Shell per-app window client for `onix-ios-window-v1` streams and
//! direct SFBR v3 rings (zero SDL2, zero X11).

mod cli;
mod headless;
mod shm;
mod state;
mod wayland_dnd;
mod wayland_input;
mod wayland_shell;
mod xkb;

use std::os::fd::RawFd;
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

use onix_darwin_core::proto::Transport;
use onix_darwin_core::simhid::SimHidClient;

use crate::cli::{ParseOutcome, parse_args, print_usage};
use crate::headless::{
    run_headless_resize_test, run_headless_seamless_test, run_headless_verify,
    run_headless_verify_sfbr,
};
use crate::wayland_shell::run_wayland_gui;

static STOP_SIGNALED: AtomicBool = AtomicBool::new(false);
static RAISE_SIGNALED: AtomicBool = AtomicBool::new(false);
static WAKE_EFD_GLOBAL: AtomicI32 = AtomicI32::new(-1);

extern "C" fn on_stop_signal(_sig: libc::c_int) {
    STOP_SIGNALED.store(true, Ordering::Relaxed);
    let fd = WAKE_EFD_GLOBAL.load(Ordering::Relaxed);
    if fd >= 0 {
        let one: u64 = 1;
        unsafe {
            let _ = libc::write(
                fd,
                (&one as *const u64).cast::<libc::c_void>(),
                std::mem::size_of::<u64>(),
            );
        }
    }
}

extern "C" fn on_sigusr1(_sig: libc::c_int) {
    RAISE_SIGNALED.store(true, Ordering::Relaxed);
    let fd = WAKE_EFD_GLOBAL.load(Ordering::Relaxed);
    if fd >= 0 {
        let one: u64 = 1;
        unsafe {
            let _ = libc::write(
                fd,
                (&one as *const u64).cast::<libc::c_void>(),
                std::mem::size_of::<u64>(),
            );
        }
    }
}

fn install_signal_handlers() {
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);

        let mut sa_stop: libc::sigaction = std::mem::zeroed();
        sa_stop.sa_sigaction = on_stop_signal as *const () as usize;
        libc::sigemptyset(&mut sa_stop.sa_mask);
        sa_stop.sa_flags = 0;
        libc::sigaction(libc::SIGINT, &sa_stop, std::ptr::null_mut());
        libc::sigaction(libc::SIGTERM, &sa_stop, std::ptr::null_mut());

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

    // Bridge process-wide signal atomics into per-run Arc flags via lightweight polling or direct sync.
    let stop_flag = Arc::new(AtomicBool::new(false));
    let raise_flag = Arc::new(AtomicBool::new(false));
    let bridge_stop = Arc::clone(&stop_flag);
    let bridge_raise = Arc::clone(&raise_flag);
    let bridge_done = Arc::new(AtomicBool::new(false));
    let bridge_done_t = Arc::clone(&bridge_done);
    let _sig_bridge = std::thread::spawn(move || {
        while !bridge_done_t.load(Ordering::Relaxed) {
            if STOP_SIGNALED.load(Ordering::Relaxed) {
                bridge_stop.store(true, Ordering::Relaxed);
            }
            if RAISE_SIGNALED.swap(false, Ordering::AcqRel) {
                bridge_raise.store(true, Ordering::Release);
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    });

    let register_wake = |efd: RawFd| {
        WAKE_EFD_GLOBAL.store(efd, Ordering::Relaxed);
    };

    let rc = if opts.headless_seamless_test {
        run_headless_seamless_test(&opts, &stop_flag)
    } else if opts.sfbr_ring_path.is_some() {
        if opts.headless_verify_n > 0 {
            run_headless_verify_sfbr(&opts)
        } else if opts.headless_resize.is_some() {
            run_headless_resize_test(&opts)
        } else {
            let simhid = Arc::new(SimHidClient::new(
                opts.hid_sock_path.clone(),
                opts.ctrl_as_cmd,
            ));
            run_wayland_gui(opts, None, Some(simhid), stop_flag, raise_flag, register_wake)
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
                    run_wayland_gui(
                        opts,
                        Some(Arc::new(transport)),
                        None,
                        stop_flag,
                        raise_flag,
                        register_wake,
                    )
                }
            }
            Err(e) => {
                eprintln!("onix-ios-window-wl: transport open failed: {e}");
                1
            }
        }
    };

    bridge_done.store(true, Ordering::Relaxed);
    ExitCode::from(rc as u8)
}
