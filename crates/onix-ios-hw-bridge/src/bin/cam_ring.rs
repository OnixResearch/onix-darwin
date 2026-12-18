// SPDX-License-Identifier: Apache-2.0

//! `onix-ios-cam-ring` — Zero-copy V4L2 + synthetic `ONIXCAM1` camera ring producer binary.

use std::env;
use std::fs::File;
use std::io::{self, Write};
use std::process::ExitCode;

use onix_darwin_core::time::now_monotonic_ns;
use onix_ios_hw_bridge::cam_ring_core::{
    CamRingConfig, CaptureOutcome, FourccKind, ONIXCAM_DEFAULT_FPS, ONIXCAM_DEFAULT_HEIGHT,
    ONIXCAM_DEFAULT_SLOTS, ONIXCAM_DEFAULT_WIDTH, ONIXCAM_HEADER_SIZE, ONIXCAM_HEADER_VER,
    ONIXCAM_MAX_SLOTS, PatternKind, run_pattern_mode, run_v4l2_mode,
};
use onix_ios_hw_bridge::util::install_signal_handlers;
use onix_ios_hw_bridge::{CAM_RING_SCHEMA, VERSION};

fn print_usage<W: Write>(mut w: W) {
    let _ = writeln!(
        w,
        "Usage: onix-ios-cam-ring (--device /dev/videoN | --pattern colorbars|gradient)\n\
         \x20                        --ring <PATH> [options]\n\
         \n\
         Zero-copy ONIXCAM1 shared-memory camera ring producer (Apache-2.0, Rust).\n\
         \n\
         Options:\n\
         \x20 --device <PATH>          Live V4L2 MMAP capture device (e.g. /dev/video0)\n\
         \x20 --pattern <NAME>         Synthetic headless pattern: colorbars | gradient\n\
         \x20 --ring <PATH>            Output ONIXCAM1 shared-memory ring file path (required)\n\
         \x20 --width <PX>             Frame width in pixels (default: {ONIXCAM_DEFAULT_WIDTH})\n\
         \x20 --height <PX>            Frame height in pixels (default: {ONIXCAM_DEFAULT_HEIGHT})\n\
         \x20 --fps <N>                Target frames per second; 0 = unpaced (default: {ONIXCAM_DEFAULT_FPS})\n\
         \x20 --fourcc <BGRA|YUYV>     Ring pixel format (default: BGRA)\n\
         \x20 --slots <1..8>           Number of ring frame slots (default: {ONIXCAM_DEFAULT_SLOTS})\n\
         \x20 --frames <N>             Stop after N frames; 0 = run until SIGINT/SIGTERM (default: 0)\n\
         \x20 --summary-file <JSON>    Write JSON capture telemetry & FNV-1a 64-bit checksum\n\
         \x20 --json                   Also print JSON summary to stdout on exit\n\
         \x20 -V, --version            Show version and exit\n\
         \x20 -h, --help               Show this help and exit"
    );
}

fn parse_u32_range(s: &str, min_v: u32, max_v: u32) -> Option<u32> {
    let val = s.parse::<u32>().ok()?;
    (val >= min_v && val <= max_v).then_some(val)
}

fn format_summary_json(
    cfg: &CamRingConfig,
    outcome: &CaptureOutcome,
    elapsed_ms: f64,
    measured_fps: f64,
) -> String {
    let (mode_str, source_str) = match cfg.pattern {
        Some(p) => ("pattern", p.as_str()),
        None => ("v4l2", cfg.device.as_deref().unwrap_or("")),
    };
    let src_json = serde_json::to_string(source_str).expect("valid string");
    let ring_json = serde_json::to_string(&cfg.ring_path).expect("valid string");

    format!(
        "{{\n\
         \x20 \"ok\": true,\n\
         \x20 \"schema\": \"{CAM_RING_SCHEMA}\",\n\
         \x20 \"version\": \"{VERSION}\",\n\
         \x20 \"magic\": \"ONIXCAM1\",\n\
         \x20 \"header_version\": {ONIXCAM_HEADER_VER},\n\
         \x20 \"header_size\": {ONIXCAM_HEADER_SIZE},\n\
         \x20 \"mode\": \"{mode_str}\",\n\
         \x20 \"source\": {src_json},\n\
         \x20 \"ring_path\": {ring_json},\n\
         \x20 \"ring\": {ring_json},\n\
         \x20 \"width\": {},\n\
         \x20 \"height\": {},\n\
         \x20 \"stride\": {},\n\
         \x20 \"fourcc\": \"{}\",\n\
         \x20 \"ring_slots\": {},\n\
         \x20 \"frame_bytes\": {},\n\
         \x20 \"ring_total_bytes\": {},\n\
         \x20 \"frames_written\": {},\n\
         \x20 \"seq\": {},\n\
         \x20 \"active_slot\": {},\n\
         \x20 \"timestamp_ns\": {},\n\
         \x20 \"elapsed_ms\": {elapsed_ms:.3},\n\
         \x20 \"fps\": {measured_fps:.3},\n\
         \x20 \"target_fps\": {},\n\
         \x20 \"pixel_checksum_fnv1a64\": \"0x{:016x}\",\n\
         \x20 \"pixel_checksum_u64\": {}\n\
         }}\n",
        outcome.width,
        outcome.height,
        outcome.stride,
        cfg.fourcc.as_str(),
        cfg.slots,
        outcome.frame_bytes,
        outcome.map_size,
        outcome.frames_written,
        outcome.last_seq,
        outcome.last_slot,
        outcome.last_ts_ns,
        cfg.fps,
        outcome.last_checksum,
        outcome.last_checksum,
    )
}

fn run(argv: &[String]) -> i32 {
    let mut cfg = CamRingConfig {
        device: None,
        pattern: None,
        ring_path: String::new(),
        summary_path: None,
        width: ONIXCAM_DEFAULT_WIDTH,
        height: ONIXCAM_DEFAULT_HEIGHT,
        fps: ONIXCAM_DEFAULT_FPS,
        slots: ONIXCAM_DEFAULT_SLOTS,
        max_frames: 0,
        fourcc: FourccKind::Bgra,
        emit_json: false,
    };

    let mut i = 1usize;
    while i < argv.len() {
        let raw = &argv[i];
        let (flag, inline_val) = match raw.split_once('=') {
            Some((k, v)) if k.starts_with("--") => (k, Some(v)),
            _ => (raw.as_str(), None),
        };

        if flag == "-h" || flag == "--help" {
            print_usage(io::stdout());
            return 0;
        }
        if flag == "-V" || flag == "--version" {
            println!("onix-ios-cam-ring {VERSION} (ONIXCAM1)");
            return 0;
        }
        if flag == "--json" {
            cfg.emit_json = true;
            i += 1;
            continue;
        }

        let val = if let Some(v) = inline_val {
            v
        } else {
            if i + 1 >= argv.len() {
                eprintln!("onix-ios-cam-ring: missing value for {flag}");
                return 2;
            }
            i += 1;
            argv[i].as_str()
        };

        match flag {
            "--device" => cfg.device = Some(val.to_string()),
            "--pattern" => match val {
                "colorbars" => cfg.pattern = Some(PatternKind::Colorbars),
                "gradient" => cfg.pattern = Some(PatternKind::Gradient),
                _ => {
                    eprintln!(
                        "onix-ios-cam-ring: unknown pattern '{val}' (expected colorbars|gradient)"
                    );
                    return 2;
                }
            },
            "--ring" => cfg.ring_path = val.to_string(),
            "--summary-file" => cfg.summary_path = Some(val.to_string()),
            "--width" => match parse_u32_range(val, 16, 7680) {
                Some(w) => cfg.width = w,
                None => {
                    eprintln!("onix-ios-cam-ring: invalid --width '{val}'");
                    return 2;
                }
            },
            "--height" => match parse_u32_range(val, 16, 4320) {
                Some(h) => cfg.height = h,
                None => {
                    eprintln!("onix-ios-cam-ring: invalid --height '{val}'");
                    return 2;
                }
            },
            "--fps" => match parse_u32_range(val, 0, 240) {
                Some(f) => cfg.fps = f,
                None => {
                    eprintln!("onix-ios-cam-ring: invalid --fps '{val}'");
                    return 2;
                }
            },
            "--slots" => match parse_u32_range(val, 1, ONIXCAM_MAX_SLOTS) {
                Some(s) => cfg.slots = s,
                None => {
                    eprintln!("onix-ios-cam-ring: invalid --slots '{val}'");
                    return 2;
                }
            },
            "--frames" => match val.parse::<u64>() {
                Ok(n) => cfg.max_frames = n,
                Err(_) => {
                    eprintln!("onix-ios-cam-ring: invalid --frames '{val}'");
                    return 2;
                }
            },
            "--fourcc" => match val {
                "BGRA" | "bgra" => cfg.fourcc = FourccKind::Bgra,
                "YUYV" | "yuyv" => cfg.fourcc = FourccKind::Yuyv,
                _ => {
                    eprintln!("onix-ios-cam-ring: invalid --fourcc '{val}' (expected BGRA|YUYV)");
                    return 2;
                }
            },
            _ => {
                eprintln!("onix-ios-cam-ring: unknown argument '{flag}'");
                return 2;
            }
        }
        i += 1;
    }

    if cfg.ring_path.is_empty() {
        eprintln!("onix-ios-cam-ring: --ring <PATH> is required");
        return 2;
    }
    if cfg.device.is_some() == cfg.pattern.is_some() {
        eprintln!(
            "onix-ios-cam-ring: specify exactly one of --device <PATH> or --pattern <colorbars|gradient>"
        );
        return 2;
    }

    install_signal_handlers();

    let t0_ns = now_monotonic_ns();
    let res = if cfg.pattern.is_some() {
        run_pattern_mode(&cfg)
    } else {
        run_v4l2_mode(&mut cfg)
    };

    let outcome = match res {
        Ok(o) => o,
        Err(msg) => {
            eprintln!("onix-ios-cam-ring: {msg}");
            return 1;
        }
    };

    let t1_ns = now_monotonic_ns();
    let elapsed_ms = if t1_ns > t0_ns {
        ((t1_ns - t0_ns) as f64 / 1e6).max(0.001)
    } else {
        0.001
    };
    let measured_fps = (outcome.frames_written as f64) / (elapsed_ms / 1000.0);

    let summary_text = format_summary_json(&cfg, &outcome, elapsed_ms, measured_fps);
    if let Some(ref spath) = cfg.summary_path
        && !spath.is_empty()
    {
        match File::create(spath).and_then(|mut f| f.write_all(summary_text.as_bytes())) {
            Ok(()) => {}
            Err(e) => {
                eprintln!("onix-ios-cam-ring: failed writing --summary-file {spath}: {e}");
                return 1;
            }
        }
    }
    if cfg.emit_json {
        print!("{summary_text}");
    }

    0
}

fn main() -> ExitCode {
    let argv: Vec<String> = env::args().collect();
    let code = run(&argv);
    ExitCode::from(u8::try_from(code).unwrap_or(1))
}
