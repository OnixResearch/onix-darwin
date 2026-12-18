// SPDX-License-Identifier: Apache-2.0

//! `onix-ios-scene-mux` — Layer B Multi-Window Scene Multiplexer & Mach-O App Inspector.
//!
//! Subcommands:
//!   - `sync-scenes`: Extracts iPadOS Stage Manager / Split-View scenes into an
//!     atomic `onix-ios-scenes-v1` JSON region file, optionally serves live AF_UNIX
//!     NDJSON control commands, and optionally spawns/reaps per-scene bridge+window pairs.
//!   - `inspect-app`: Parses Mach-O 32/64-bit / Universal FAT binaries and Info.plist
//!     (XML + binary bplist00) for Stage Manager & direct Mach-O readiness (`onix-ios-app-inspect-v1`).

mod inspect;
mod layout;
mod macho;
mod mux;
mod resize;
mod spawner;

use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::inspect::inspect_app_bundle;
use crate::layout::{
    DEFAULT_INTERVAL, DEFAULT_MIN_SIZE, DEFAULT_SCALE, DEFAULT_SCREEN_HEIGHT,
    DEFAULT_SCREEN_WIDTH, SceneMap, abs_path, detect_screen_from_ax, extract_scenes_from_ax,
    load_ax_source, parse_layout_spec,
};
use crate::mux::{SceneMuxConfig, SceneMuxController, bind_control_socket, serve_control_socket};
use crate::resize::WindowResizeCoordinator;
use crate::spawner::{SceneWindowSpawner, SpawnerConfig};

static SIGNAL_STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn handle_signal(_sig: libc::c_int) {
    SIGNAL_STOP.store(true, Ordering::SeqCst);
}

fn install_signal_handlers() {
    SIGNAL_STOP.store(false, Ordering::SeqCst);
    unsafe {
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = handle_signal as *const () as usize;
        libc::sigemptyset(&mut sa.sa_mask);
        sa.sa_flags = 0;
        libc::sigaction(libc::SIGINT, &sa, std::ptr::null_mut());
        libc::sigaction(libc::SIGTERM, &sa, std::ptr::null_mut());
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
    }
}

struct SyncScenesArgs {
    region_file: Option<PathBuf>,
    ax_json: Option<String>,
    ax_cmd: Option<String>,
    layout: Vec<String>,
    layout_points: bool,
    scale: String,
    screen_width: Option<i64>,
    screen_height: Option<i64>,
    min_size: i64,
    include_system: bool,
    watch: bool,
    interval: f64,
    control_sock: Option<PathBuf>,
    simfb_ctrl_sock: Option<String>,
    auto_orientation: bool,
    spawn_windows: bool,
    bridge_bin: Option<String>,
    window_bin: Option<String>,
    ring: Option<String>,
    hid_sock: Option<String>,
    socket_dir: Option<PathBuf>,
    input_mode: Option<String>,
    print_json: bool,
}

impl Default for SyncScenesArgs {
    fn default() -> Self {
        Self {
            region_file: None,
            ax_json: None,
            ax_cmd: None,
            layout: Vec::new(),
            layout_points: false,
            scale: format!("{DEFAULT_SCALE:.1}"),
            screen_width: None,
            screen_height: None,
            min_size: DEFAULT_MIN_SIZE,
            include_system: false,
            watch: false,
            interval: DEFAULT_INTERVAL,
            control_sock: None,
            simfb_ctrl_sock: None,
            auto_orientation: false,
            spawn_windows: false,
            bridge_bin: None,
            window_bin: None,
            ring: None,
            hid_sock: None,
            socket_dir: None,
            input_mode: None,
            print_json: false,
        }
    }
}

struct InspectAppArgs {
    path: PathBuf,
    compact: bool,
}

enum CommandChoice {
    Help(String),
    SyncScenes(Box<SyncScenesArgs>),
    InspectApp(InspectAppArgs),
}

const TOP_USAGE: &str = "\
usage: onix-ios-scene-mux [-h] {sync-scenes,inspect-app} ...

Layer B Multi-Window Scene Multiplexer & Direct Mach-O Readiness Analyzer (Apache-2.0)

subcommands:
  sync-scenes   Extract iPadOS Stage Manager / Split-View scenes into an onix-ios-scenes-v1 region file
  inspect-app   Inspect a .app bundle (or Mach-O binary) for Layer B.1 Stage Manager & Layer B.2 direct Mach-O readiness
";

const SYNC_USAGE: &str = "\
usage: onix-ios-scene-mux sync-scenes [OPTIONS]

options:
  --region-file PATH         Path to write atomic onix-ios-scenes-v1 JSON
  --ax-json PATH             Path to iPadOS accessibility/window tree JSON ('-' for stdin)
  --ax-cmd CMD               Command producing live AX/window JSON on stdout (shell=False)
  --layout SPEC              Explicit scene rect spec id:x,y,w,h[:title] (repeatable)
  --layout-points            Treat --layout coordinates as logical iPad points and multiply by --scale
  --scale VALUE              Points-to-pixels scale multiplier (float or 'auto'; default 2.0)
  --screen-width INT         Screen width in pixels (default 1668 or auto)
  --screen-height INT        Screen height in pixels (default 2420 or auto)
  --min-size INT             Minimum window dimension in pixels (default 32)
  --include-system           Include system overlay bundles (SpringBoard, InputUI)
  --watch                    Poll AX source continuously at --interval seconds
  --interval FLOAT           Polling interval in seconds (default 0.25)
  --control-sock PATH        Bind AF_UNIX NDJSON control socket
  --simfb-ctrl-sock PATH     Optional AF_UNIX NDJSON simfb control socket for display-resize forwarding
  --auto-orientation         Emit simhid orientation on --hid-sock when resize-display flips aspect
  --no-auto-orientation      Disable automatic orientation sync on resize-display (default)
  --spawn-windows            Auto-spawn/reap per-scene bridge + ios-window pairs
  --bridge-bin PATH          Path to onix-x86sim-surface-bridge
  --window-bin PATH          Path to onix-ios-window
  --ring PATH                Shared SFBR ring path
  --hid-sock PATH            Shared simhid.sock path
  --socket-dir PATH          Directory for per-scene Unix sockets
  --input-mode MODE          Optional bridge input mode (auto|pointer|touch)
  --print-json               Print resulting onix-ios-scenes-v1 JSON to stdout
  -h, --help                 Show this help message
";

const INSPECT_USAGE: &str = "\
usage: onix-ios-scene-mux inspect-app [-h] [--compact] path

positional arguments:
  path        Path to .app bundle directory or Mach-O executable

options:
  --compact   Emit single-line compact JSON
  -h, --help  Show this help message
";

fn take_arg_value(
    args: &[String],
    idx: &mut usize,
    inline_val: Option<&str>,
    flag: &str,
) -> Result<String, String> {
    if let Some(v) = inline_val {
        return Ok(v.to_string());
    }
    *idx += 1;
    args.get(*idx)
        .cloned()
        .ok_or_else(|| format!("argument {flag}: expected one argument"))
}

fn parse_sync_scenes_args(args: &[String]) -> Result<CommandChoice, String> {
    let mut cfg = SyncScenesArgs::default();
    let mut orientation_set: Option<bool> = None;
    let mut i = 0usize;

    while i < args.len() {
        let raw = &args[i];
        if raw == "-h" || raw == "--help" {
            return Ok(CommandChoice::Help(SYNC_USAGE.to_string()));
        }
        let (flag, inline_val) = match raw.split_once('=') {
            Some((k, v)) if k.starts_with("--") => (k, Some(v)),
            _ => (raw.as_str(), None),
        };

        match flag {
            "--region-file" => {
                cfg.region_file = Some(PathBuf::from(take_arg_value(args, &mut i, inline_val, flag)?));
            }
            "--ax-json" => {
                cfg.ax_json = Some(take_arg_value(args, &mut i, inline_val, flag)?);
            }
            "--ax-cmd" => {
                cfg.ax_cmd = Some(take_arg_value(args, &mut i, inline_val, flag)?);
            }
            "--layout" => {
                cfg.layout
                    .push(take_arg_value(args, &mut i, inline_val, flag)?);
            }
            "--layout-points" => {
                if inline_val.is_some() {
                    return Err(format!("argument {flag}: ignored explicit argument"));
                }
                cfg.layout_points = true;
            }
            "--scale" => {
                cfg.scale = take_arg_value(args, &mut i, inline_val, flag)?;
            }
            "--screen-width" => {
                let v = take_arg_value(args, &mut i, inline_val, flag)?;
                cfg.screen_width = Some(
                    v.parse::<i64>()
                        .map_err(|_| format!("argument {flag}: invalid int value: {v:?}"))?,
                );
            }
            "--screen-height" => {
                let v = take_arg_value(args, &mut i, inline_val, flag)?;
                cfg.screen_height = Some(
                    v.parse::<i64>()
                        .map_err(|_| format!("argument {flag}: invalid int value: {v:?}"))?,
                );
            }
            "--min-size" => {
                let v = take_arg_value(args, &mut i, inline_val, flag)?;
                cfg.min_size = v
                    .parse::<i64>()
                    .map_err(|_| format!("argument {flag}: invalid int value: {v:?}"))?;
            }
            "--include-system" => {
                if inline_val.is_some() {
                    return Err(format!("argument {flag}: ignored explicit argument"));
                }
                cfg.include_system = true;
            }
            "--watch" => {
                if inline_val.is_some() {
                    return Err(format!("argument {flag}: ignored explicit argument"));
                }
                cfg.watch = true;
            }
            "--interval" => {
                let v = take_arg_value(args, &mut i, inline_val, flag)?;
                cfg.interval = v
                    .parse::<f64>()
                    .map_err(|_| format!("argument {flag}: invalid float value: {v:?}"))?;
            }
            "--control-sock" => {
                cfg.control_sock = Some(PathBuf::from(take_arg_value(args, &mut i, inline_val, flag)?));
            }
            "--simfb-ctrl-sock" => {
                cfg.simfb_ctrl_sock = Some(take_arg_value(args, &mut i, inline_val, flag)?);
            }
            "--auto-orientation" => {
                if inline_val.is_some() {
                    return Err(format!("argument {flag}: ignored explicit argument"));
                }
                if orientation_set == Some(false) {
                    return Err("argument --auto-orientation: not allowed with --no-auto-orientation".to_string());
                }
                orientation_set = Some(true);
                cfg.auto_orientation = true;
            }
            "--no-auto-orientation" => {
                if inline_val.is_some() {
                    return Err(format!("argument {flag}: ignored explicit argument"));
                }
                if orientation_set == Some(true) {
                    return Err("argument --no-auto-orientation: not allowed with --auto-orientation".to_string());
                }
                orientation_set = Some(false);
                cfg.auto_orientation = false;
            }
            "--spawn-windows" => {
                if inline_val.is_some() {
                    return Err(format!("argument {flag}: ignored explicit argument"));
                }
                cfg.spawn_windows = true;
            }
            "--bridge-bin" => {
                cfg.bridge_bin = Some(take_arg_value(args, &mut i, inline_val, flag)?);
            }
            "--window-bin" => {
                cfg.window_bin = Some(take_arg_value(args, &mut i, inline_val, flag)?);
            }
            "--ring" => {
                cfg.ring = Some(take_arg_value(args, &mut i, inline_val, flag)?);
            }
            "--hid-sock" => {
                cfg.hid_sock = Some(take_arg_value(args, &mut i, inline_val, flag)?);
            }
            "--socket-dir" => {
                cfg.socket_dir = Some(PathBuf::from(take_arg_value(args, &mut i, inline_val, flag)?));
            }
            "--input-mode" => {
                let v = take_arg_value(args, &mut i, inline_val, flag)?;
                if !matches!(v.as_str(), "auto" | "pointer" | "touch") {
                    return Err(format!(
                        "argument --input-mode: invalid choice: {v:?} (choose from 'auto', 'pointer', 'touch')"
                    ));
                }
                cfg.input_mode = Some(v);
            }
            "--print-json" => {
                if inline_val.is_some() {
                    return Err(format!("argument {flag}: ignored explicit argument"));
                }
                cfg.print_json = true;
            }
            other => {
                return Err(format!("unrecognized argument: {other}"));
            }
        }
        i += 1;
    }

    Ok(CommandChoice::SyncScenes(Box::new(cfg)))
}

fn parse_inspect_app_args(args: &[String]) -> Result<CommandChoice, String> {
    let mut path: Option<PathBuf> = None;
    let mut compact = false;
    let mut after_double_dash = false;

    for raw in args {
        if !after_double_dash {
            if raw == "-h" || raw == "--help" {
                return Ok(CommandChoice::Help(INSPECT_USAGE.to_string()));
            }
            if raw == "--" {
                after_double_dash = true;
                continue;
            }
            if raw == "--compact" {
                compact = true;
                continue;
            }
            if raw.starts_with('-') {
                return Err(format!("unrecognized argument: {raw}"));
            }
        }
        if path.is_some() {
            return Err(format!("unrecognized positional argument: {raw}"));
        }
        path = Some(PathBuf::from(raw));
    }

    let target = path.ok_or_else(|| "the following arguments are required: path".to_string())?;
    Ok(CommandChoice::InspectApp(InspectAppArgs {
        path: target,
        compact,
    }))
}

fn parse_cli(argv: &[String]) -> Result<CommandChoice, String> {
    let Some(first) = argv.first() else {
        return Err("the following arguments are required: subcommand".to_string());
    };
    match first.as_str() {
        "-h" | "--help" => Ok(CommandChoice::Help(TOP_USAGE.to_string())),
        "sync-scenes" => parse_sync_scenes_args(&argv[1..]),
        "inspect-app" => parse_inspect_app_args(&argv[1..]),
        other => Err(format!(
            "invalid choice: {other:?} (choose from 'sync-scenes', 'inspect-app')"
        )),
    }
}

fn cmd_sync_scenes(args: SyncScenesArgs) -> Result<(), String> {
    let initial_ax = if args.ax_json.is_some() || args.ax_cmd.is_some() {
        load_ax_source(
            args.ax_json.as_deref(),
            args.ax_cmd.as_deref(),
            Duration::from_secs(10),
        )?
    } else {
        None
    };

    let (detected_w, detected_h, detected_scale) = initial_ax
        .as_ref()
        .map_or((None, None, None), detect_screen_from_ax);

    let scale = if args.scale == "auto" {
        detected_scale.unwrap_or(DEFAULT_SCALE)
    } else {
        let parsed = args
            .scale
            .parse::<f64>()
            .map_err(|_| format!("invalid --scale value: {:?}", args.scale))?;
        if !parsed.is_finite() || parsed <= 0.0 {
            return Err("--scale must be positive".to_string());
        }
        parsed
    };

    let screen_width = args
        .screen_width
        .or(detected_w)
        .unwrap_or(DEFAULT_SCREEN_WIDTH);
    let screen_height = args
        .screen_height
        .or(detected_h)
        .unwrap_or(DEFAULT_SCREEN_HEIGHT);

    let spawner = if args.spawn_windows {
        let bridge_bin = args
            .bridge_bin
            .filter(|s| !s.is_empty())
            .ok_or("--spawn-windows requires --bridge-bin, --window-bin, and --ring")?;
        let window_bin = args
            .window_bin
            .filter(|s| !s.is_empty())
            .ok_or("--spawn-windows requires --bridge-bin, --window-bin, and --ring")?;
        let ring = args
            .ring
            .filter(|s| !s.is_empty())
            .ok_or("--spawn-windows requires --bridge-bin, --window-bin, and --ring")?;
        let region_file = args
            .region_file
            .clone()
            .ok_or("--spawn-windows requires --region-file")?;

        Some(SceneWindowSpawner::new(SpawnerConfig {
            bridge_bin,
            window_bin,
            ring_path: ring,
            region_file,
            hid_sock: args.hid_sock.clone(),
            socket_dir: args.socket_dir.clone(),
            input_mode: args.input_mode.clone(),
        })?)
    } else {
        None
    };

    let resize_coordinator = WindowResizeCoordinator::new(
        args.simfb_ctrl_sock.clone(),
        args.hid_sock.clone(),
        args.auto_orientation,
        args.min_size,
    );

    let has_ax_source = args.ax_json.is_some() || args.ax_cmd.is_some();
    let has_region_file = args.region_file.is_some();

    let controller = Arc::new(SceneMuxController::new(
        SceneMuxConfig {
            region_file: args.region_file,
            screen_width,
            screen_height,
            scale,
            ax_json: args.ax_json,
            ax_cmd: args.ax_cmd,
            include_system: args.include_system,
            min_size: args.min_size,
        },
        spawner,
        resize_coordinator,
    ));

    let mut initial_scenes = SceneMap::new();
    if let Some(ref ax) = initial_ax {
        initial_scenes.extend(extract_scenes_from_ax(
            ax,
            scale,
            screen_width,
            screen_height,
            args.include_system,
            args.min_size,
        ));
    }
    if !args.layout.is_empty() {
        let layout_scale = if args.layout_points { scale } else { 1.0 };
        for spec in &args.layout {
            let (sid, sinfo) = parse_layout_spec(spec, screen_width, screen_height, layout_scale)?;
            initial_scenes.insert(sid, sinfo);
        }
    }

    let doc = controller.set_scenes(initial_scenes, true, false)?;

    // One-shot mode (neither --watch nor --control-sock)
    if !args.watch && args.control_sock.is_none() {
        if args.print_json || !has_region_file {
            let out = serde_json::to_string_pretty(&doc)
                .map_err(|e| format!("serialize region doc: {e}"))?;
            let mut stdout = io::stdout().lock();
            writeln!(stdout, "{out}").map_err(|e| format!("write stdout: {e}"))?;
            stdout.flush().map_err(|e| format!("flush stdout: {e}"))?;
        }
        controller.close_spawner();
        return Ok(());
    }

    install_signal_handlers();

    let ctrl_thread = if let Some(ref sock_path) = args.control_sock {
        let full_sock = abs_path(sock_path)
            .map_err(|e| format!("resolve {}: {e}", sock_path.display()))?;
        let listener = bind_control_socket(&full_sock)?;
        let ctrl_clone = Arc::clone(&controller);
        Some(std::thread::spawn(move || {
            serve_control_socket(listener, full_sock, ctrl_clone);
        }))
    } else {
        None
    };

    let interval = Duration::from_secs_f64(args.interval.max(0.02));
    while !controller.is_stopped() {
        if SIGNAL_STOP.load(Ordering::SeqCst) {
            controller.request_stop();
            break;
        }
        if args.watch && has_ax_source
            && let Err(exc) = controller.sync_from_ax(false)
        {
            eprintln!("onix-ios-scene-mux: poll warning: {exc}");
        }
        // Poll in slices up to 50ms so SIGINT/SIGTERM wakes promptly even for large --interval.
        let mut remaining = interval;
        while !remaining.is_zero() && !controller.is_stopped() {
            if SIGNAL_STOP.load(Ordering::SeqCst) {
                controller.request_stop();
                break;
            }
            let step = remaining.min(Duration::from_millis(50));
            if controller.wait_stop(step) {
                break;
            }
            remaining = remaining.saturating_sub(step);
        }
    }

    controller.request_stop();
    if let Some(handle) = ctrl_thread {
        let _ = handle.join();
    }
    controller.close_spawner();
    Ok(())
}

fn cmd_inspect_app(args: InspectAppArgs) -> Result<(), String> {
    let report = inspect_app_bundle(&args.path)?;
    let out = if args.compact {
        serde_json::to_string(&report)
    } else {
        serde_json::to_string_pretty(&report)
    }
    .map_err(|e| format!("serialize inspect report: {e}"))?;
    let mut stdout = io::stdout().lock();
    writeln!(stdout, "{out}").map_err(|e| format!("write stdout: {e}"))?;
    stdout.flush().map_err(|e| format!("flush stdout: {e}"))?;
    Ok(())
}

fn main() -> ExitCode {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    match parse_cli(&argv) {
        Ok(CommandChoice::Help(text)) => {
            print!("{text}");
            ExitCode::SUCCESS
        }
        Ok(CommandChoice::SyncScenes(args)) => match cmd_sync_scenes(*args) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("onix-ios-scene-mux: error: {e}");
                ExitCode::from(1)
            }
        },
        Ok(CommandChoice::InspectApp(args)) => match cmd_inspect_app(args) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("onix-ios-scene-mux: error: {e}");
                ExitCode::from(1)
            }
        },
        Err(e) => {
            eprintln!("onix-ios-scene-mux: error: {e}");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_cli_parse_sync_scenes() {
        let argv: Vec<String> = [
            "sync-scenes",
            "--layout",
            "app.left:0,0,800,1200:Left",
            "--layout=app.right:800,0,800,1200:Right",
            "--screen-width",
            "1600",
            "--screen-height=2400",
            "--auto-orientation",
            "--watch",
            "--interval",
            "0.1",
            "--print-json",
        ]
        .iter()
        .map(|s| (*s).to_string())
        .collect();

        match parse_cli(&argv).unwrap() {
            CommandChoice::SyncScenes(a) => {
                assert_eq!(a.layout.len(), 2);
                assert_eq!(a.screen_width, Some(1600));
                assert_eq!(a.screen_height, Some(2400));
                assert!(a.auto_orientation);
                assert!(a.watch);
                assert!((a.interval - 0.1).abs() < 1e-9);
                assert!(a.print_json);
            }
            _ => panic!("expected SyncScenes"),
        }
    }

    #[test]
    fn test_cli_parse_mutually_exclusive_orientation() {
        let argv: Vec<String> = [
            "sync-scenes",
            "--auto-orientation",
            "--no-auto-orientation",
        ]
        .iter()
        .map(|s| (*s).to_string())
        .collect();
        assert!(parse_cli(&argv).is_err());
    }

    #[test]
    fn test_cli_parse_inspect_app() {
        let argv: Vec<String> = ["inspect-app", "--compact", "/tmp/Test.app"]
            .iter()
            .map(|s| (*s).to_string())
            .collect();
        match parse_cli(&argv).unwrap() {
            CommandChoice::InspectApp(a) => {
                assert_eq!(a.path, PathBuf::from("/tmp/Test.app"));
                assert!(a.compact);
            }
            _ => panic!("expected InspectApp"),
        }
    }
}
