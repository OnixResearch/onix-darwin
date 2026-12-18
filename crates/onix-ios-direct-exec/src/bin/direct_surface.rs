// SPDX-License-Identifier: Apache-2.0

//! `onix-ios-direct-surface` — Layer B.2 Milestone 2: Minimal Zero-SpringBoard
//! CARenderServer / IOSurface Host Compositor & Surface Registry.

use std::process::ExitCode;

use onix_ios_direct_exec::surface_client::run_self_test_client;
use onix_ios_direct_exec::surface_ipc::install_signal_handlers;
use onix_ios_direct_exec::surface_server::{FrameMode, SurfaceCliOpts, run_server};

fn print_usage(to_stderr: bool) {
    let text = "\
Usage: onix-ios-direct-surface [OPTIONS]

Layer B.2 Milestone 2: Minimal Zero-SpringBoard CARenderServer / IOSurface
Host Compositor & Surface Registry (Apache-2.0, zero Apple binaries).

Server options:
  --surface-sock <PATH>    AF_UNIX socket for onix-direct-surface-v1 clients
  --window-sock <PATH>     AF_UNIX socket serving onix-ios-window-v1 to onix-ios-window
  --sfbr-ring <PATH>       Publish committed frames to SFBR v3 3-slot shm ring
  --frame-mode <bgra|dmabuf>  Window frame encoding (default: bgra)
  --title <STR>            Window title advertised in MSG_META_JSON
  --wait-window            Wait for window client connection before first commit
  --max-frames <N>         Stop cleanly after publishing N commits (0=unlimited)
  --once                   Exit cleanly after first session completes
  --input-log <PATH>       Record relayed window NDJSON input events to file
  --verbose                Enable diagnostic logging on stderr

Self-test client options:
  --self-test-client       Run real SCM_RIGHTS memfd direct-exec test client
  --width <W>              Initial surface width (default: 160)
  --height <H>             Initial surface height (default: 120)
  --frames <N>             Number of animated BGRA frames to commit (default: 5)
  --resize-at <K>          Trigger RESIZE_SURFACE before frame K (default: 4, 0=off)
  --resize-width <W>       Resized surface width (default: 240)
  --resize-height <H>      Resized surface height (default: 180)
  --frame-delay-ms <MS>    Inter-frame delay in ms (default: 25)
  --wait-input-ms <MS>     Post-commit input relay wait in ms (default: 1500)
  --client-report <PATH>   Write JSON report to file instead of stdout";

    if to_stderr {
        eprintln!("{text}");
    } else {
        println!("{text}");
    }
}

fn parse_u32_or_zero(s: &str) -> u32 {
    s.parse::<u32>().unwrap_or(0)
}

fn run_main() -> i32 {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut opts = SurfaceCliOpts::default();
    let mut i = 0usize;

    while i < args.len() {
        let arg = args[i].as_str();
        let next = |idx: &mut usize| -> Option<String> {
            if *idx + 1 < args.len() {
                *idx += 1;
                Some(args[*idx].clone())
            } else {
                None
            }
        };

        match arg {
            "--help" | "-h" => {
                print_usage(false);
                return 0;
            }
            "--surface-sock" => {
                let Some(v) = next(&mut i) else {
                    eprintln!("onix-ios-direct-surface: missing value for --surface-sock");
                    print_usage(true);
                    return 2;
                };
                opts.surface_sock = Some(v);
            }
            "--window-sock" => {
                let Some(v) = next(&mut i) else {
                    eprintln!("onix-ios-direct-surface: missing value for --window-sock");
                    print_usage(true);
                    return 2;
                };
                opts.window_sock = Some(v);
            }
            "--sfbr-ring" => {
                let Some(v) = next(&mut i) else {
                    eprintln!("onix-ios-direct-surface: missing value for --sfbr-ring");
                    print_usage(true);
                    return 2;
                };
                opts.sfbr_ring = Some(v);
            }
            "--frame-mode" => {
                let Some(v) = next(&mut i) else {
                    eprintln!("onix-ios-direct-surface: missing value for --frame-mode");
                    print_usage(true);
                    return 2;
                };
                match v.as_str() {
                    "bgra" => opts.frame_mode = FrameMode::Bgra,
                    "dmabuf" => opts.frame_mode = FrameMode::Dmabuf,
                    other => {
                        eprintln!("onix-ios-direct-surface: invalid --frame-mode: {other}");
                        return 2;
                    }
                }
            }
            "--title" => {
                let Some(v) = next(&mut i) else {
                    eprintln!("onix-ios-direct-surface: missing value for --title");
                    print_usage(true);
                    return 2;
                };
                opts.title = Some(v);
            }
            "--wait-window" => opts.wait_window = true,
            "--max-frames" => {
                let Some(v) = next(&mut i) else {
                    eprintln!("onix-ios-direct-surface: missing value for --max-frames");
                    print_usage(true);
                    return 2;
                };
                opts.max_frames = parse_u32_or_zero(&v);
            }
            "--once" => opts.once = true,
            "--input-log" => {
                let Some(v) = next(&mut i) else {
                    eprintln!("onix-ios-direct-surface: missing value for --input-log");
                    print_usage(true);
                    return 2;
                };
                opts.input_log = Some(v);
            }
            "--verbose" | "-v" => opts.verbose = true,
            "--self-test-client" => opts.self_test_client = true,
            "--width" => {
                let Some(v) = next(&mut i) else {
                    eprintln!("onix-ios-direct-surface: missing value for --width");
                    print_usage(true);
                    return 2;
                };
                opts.width = parse_u32_or_zero(&v);
            }
            "--height" => {
                let Some(v) = next(&mut i) else {
                    eprintln!("onix-ios-direct-surface: missing value for --height");
                    print_usage(true);
                    return 2;
                };
                opts.height = parse_u32_or_zero(&v);
            }
            "--frames" => {
                let Some(v) = next(&mut i) else {
                    eprintln!("onix-ios-direct-surface: missing value for --frames");
                    print_usage(true);
                    return 2;
                };
                opts.frames = parse_u32_or_zero(&v);
            }
            "--resize-at" => {
                let Some(v) = next(&mut i) else {
                    eprintln!("onix-ios-direct-surface: missing value for --resize-at");
                    print_usage(true);
                    return 2;
                };
                opts.resize_at = parse_u32_or_zero(&v);
            }
            "--resize-width" => {
                let Some(v) = next(&mut i) else {
                    eprintln!("onix-ios-direct-surface: missing value for --resize-width");
                    print_usage(true);
                    return 2;
                };
                opts.resize_width = parse_u32_or_zero(&v);
            }
            "--resize-height" => {
                let Some(v) = next(&mut i) else {
                    eprintln!("onix-ios-direct-surface: missing value for --resize-height");
                    print_usage(true);
                    return 2;
                };
                opts.resize_height = parse_u32_or_zero(&v);
            }
            "--frame-delay-ms" => {
                let Some(v) = next(&mut i) else {
                    eprintln!("onix-ios-direct-surface: missing value for --frame-delay-ms");
                    print_usage(true);
                    return 2;
                };
                opts.frame_delay_ms = parse_u32_or_zero(&v);
            }
            "--wait-input-ms" => {
                let Some(v) = next(&mut i) else {
                    eprintln!("onix-ios-direct-surface: missing value for --wait-input-ms");
                    print_usage(true);
                    return 2;
                };
                opts.wait_input_ms = parse_u32_or_zero(&v);
            }
            "--client-report" => {
                let Some(v) = next(&mut i) else {
                    eprintln!("onix-ios-direct-surface: missing value for --client-report");
                    print_usage(true);
                    return 2;
                };
                opts.client_report = Some(v);
            }
            other => {
                eprintln!("onix-ios-direct-surface: unknown argument: {other}");
                print_usage(true);
                return 2;
            }
        }
        i += 1;
    }

    install_signal_handlers();

    if opts.self_test_client {
        run_self_test_client(&opts)
    } else {
        run_server(&opts)
    }
}

fn main() -> ExitCode {
    let code = run_main();
    ExitCode::from(u8::try_from(code).unwrap_or(1))
}
