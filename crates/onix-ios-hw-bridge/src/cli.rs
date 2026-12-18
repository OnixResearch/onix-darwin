// SPDX-License-Identifier: Apache-2.0

//! CLI parser and subcommand dispatcher for `onix-ios-hw-bridge`.

use crate::VERSION;
use crate::audio::{
    AudioBridgeArgs, AudioControlArgs, DEFAULT_AUDIO_CHANNELS, DEFAULT_AUDIO_FORMAT,
    DEFAULT_AUDIO_FRAME_SAMPLES, DEFAULT_AUDIO_RATE, cmd_audio_bridge, cmd_audio_control,
};
use crate::cam_ring_core::{
    ONIXCAM_DEFAULT_FPS, ONIXCAM_DEFAULT_HEIGHT, ONIXCAM_DEFAULT_SLOTS, ONIXCAM_DEFAULT_WIDTH,
};
use crate::camera::{CameraBridgeArgs, MediaStatusArgs, cmd_camera_bridge, cmd_media_status};
use crate::gamepad::{DEFAULT_AXIS_MAX, DEFAULT_DEADZONE, GamepadArgs, cmd_gamepad};
use crate::mpris::{
    DEFAULT_MPRIS_APP_NAME, DEFAULT_MPRIS_BUS_NAME, MprisArgs, MprisSendArgs, cmd_mpris,
    cmd_mpris_send,
};
use crate::probe::{PipewireEnvArgs, ProbeHardwareArgs, cmd_pipewire_env, cmd_probe_hardware};
use crate::util::default_mpris_sock;

fn print_top_help() {
    println!(
        "Usage: onix-ios-hw-bridge [-V|--version] [-h|--help] <subcommand> [options]\n\
         \n\
         Native Linux hardware pass-through bridge v{VERSION} (evdev gamepad, MPRIS2, PipeWire audio, V4L2/ONIXCAM1 camera) for OnixOS iOS/iPadOS\n\
         \n\
         Subcommands:\n\
         \x20 gamepad         Bridge Linux evdev gamepad or synthetic events to simhid.sock\n\
         \x20 mpris           Run MPRIS2 AF_UNIX NDJSON media-key bridge daemon forwarding to simhid.sock\n\
         \x20 mpris-send      Send an MPRIS2 action to a running `onix-ios-hw-bridge mpris` daemon\n\
         \x20 pipewire-env    Generate PULSE_PROP, PIPEWIRE_PROPS, and WirePlumber rule snippet\n\
         \x20 probe-hardware  Probe PipeWire/PulseAudio sockets, V4L2 cameras, and evdev gamepads as JSON\n\
         \x20 audio-bridge    Bidirectional PCM AF_UNIX <-> PipeWire audio bridge (--tap-sock <BII & loopback)\n\
         \x20 audio-control   Live PipeWire/WirePlumber (`wpctl`) volume, mute, and status control\n\
         \x20 camera-bridge   Manage onix-ios-cam-ring, validate ONIXCAM1 ring, and expose cam-ctl.sock\n\
         \x20 media-status    Unified JSON snapshot of PipeWire audio, V4L2 cameras, and ONIXCAM1 telemetry"
    );
}

struct ArgCursor<'a> {
    args: &'a [String],
    pos: usize,
}

impl<'a> ArgCursor<'a> {
    fn new(args: &'a [String]) -> Self {
        Self { args, pos: 0 }
    }

    fn next_flag(&mut self) -> Option<(&'a str, Option<&'a str>)> {
        let raw = self.args.get(self.pos)?;
        self.pos += 1;
        if let Some((k, v)) = raw.split_once('=')
            && k.starts_with("--")
        {
            return Some((k, Some(v)));
        }
        Some((raw.as_str(), None))
    }

    fn take_val(&mut self, flag: &str, inline: Option<&'a str>) -> Result<&'a str, String> {
        if let Some(v) = inline {
            return Ok(v);
        }
        let val = self
            .args
            .get(self.pos)
            .ok_or_else(|| format!("missing value for {flag}"))?;
        self.pos += 1;
        Ok(val.as_str())
    }
}

fn parse_and_run_gamepad(rest: &[String]) -> Result<i32, i32> {
    let mut cfg = GamepadArgs {
        hid_sock: None,
        evdev: None,
        synthetic_events: None,
        deadzone: DEFAULT_DEADZONE,
        axis_max: DEFAULT_AXIS_MAX,
        trigger_threshold: None,
        list_devices: false,
        dev_dir: "/dev".to_string(),
        sys_dir: "/sys".to_string(),
        emit_json: false,
    };
    let mut cur = ArgCursor::new(rest);
    while let Some((flag, inline)) = cur.next_flag() {
        match flag {
            "-h" | "--help" => {
                println!(
                    "Usage: onix-ios-hw-bridge gamepad [--hid-sock PATH] [--evdev PATH | --synthetic-events PATH] [--deadzone F] [--axis-max N] [--trigger-threshold N] [--list-devices] [--dev-dir DIR] [--sys-dir DIR] [--json]"
                );
                return Ok(0);
            }
            "--list-devices" => cfg.list_devices = true,
            "--json" => cfg.emit_json = true,
            "--hid-sock" => {
                cfg.hid_sock = Some(cur.take_val(flag, inline).map_err(err2)?.to_string());
            }
            "--evdev" => {
                cfg.evdev = Some(cur.take_val(flag, inline).map_err(err2)?.to_string());
            }
            "--synthetic-events" => {
                cfg.synthetic_events = Some(cur.take_val(flag, inline).map_err(err2)?.to_string());
            }
            "--deadzone" => {
                let v = cur.take_val(flag, inline).map_err(err2)?;
                cfg.deadzone = v
                    .parse::<f64>()
                    .map_err(|_| err2(format!("invalid --deadzone '{v}'")))?;
            }
            "--axis-max" => {
                let v = cur.take_val(flag, inline).map_err(err2)?;
                cfg.axis_max = v
                    .parse::<i32>()
                    .map_err(|_| err2(format!("invalid --axis-max '{v}'")))?;
            }
            "--trigger-threshold" => {
                let v = cur.take_val(flag, inline).map_err(err2)?;
                cfg.trigger_threshold = Some(
                    v.parse::<i32>()
                        .map_err(|_| err2(format!("invalid --trigger-threshold '{v}'")))?,
                );
            }
            "--dev-dir" => cfg.dev_dir = cur.take_val(flag, inline).map_err(err2)?.to_string(),
            "--sys-dir" => cfg.sys_dir = cur.take_val(flag, inline).map_err(err2)?.to_string(),
            other => return Err(err2(format!("unknown gamepad argument '{other}'"))),
        }
    }
    match cmd_gamepad(&cfg) {
        Ok(rc) => Ok(rc),
        Err(msg) => {
            eprintln!("onix-ios-hw-bridge: {msg}");
            Ok(1)
        }
    }
}

fn parse_and_run_mpris(rest: &[String]) -> Result<i32, i32> {
    let mut hid_sock: Option<String> = None;
    let mut control_sock = default_mpris_sock().to_string_lossy().into_owned();
    let mut app_name = DEFAULT_MPRIS_APP_NAME.to_string();
    let mut bus_name = DEFAULT_MPRIS_BUS_NAME.to_string();
    let mut no_dbus = false;

    let mut cur = ArgCursor::new(rest);
    while let Some((flag, inline)) = cur.next_flag() {
        match flag {
            "-h" | "--help" => {
                println!(
                    "Usage: onix-ios-hw-bridge mpris --hid-sock PATH [--control-sock PATH] [--app-name NAME] [--bus-name NAME] [--no-dbus]"
                );
                return Ok(0);
            }
            "--no-dbus" => no_dbus = true,
            "--hid-sock" => {
                hid_sock = Some(cur.take_val(flag, inline).map_err(err2)?.to_string());
            }
            "--control-sock" => {
                control_sock = cur.take_val(flag, inline).map_err(err2)?.to_string();
            }
            "--app-name" => app_name = cur.take_val(flag, inline).map_err(err2)?.to_string(),
            "--bus-name" => bus_name = cur.take_val(flag, inline).map_err(err2)?.to_string(),
            other => return Err(err2(format!("unknown mpris argument '{other}'"))),
        }
    }
    let Some(hid_sock) = hid_sock else {
        return Err(err2("mpris: --hid-sock is required".to_string()));
    };
    let args = MprisArgs {
        hid_sock,
        control_sock,
        app_name,
        bus_name,
        no_dbus,
    };
    match cmd_mpris(&args) {
        Ok(rc) => Ok(rc),
        Err(msg) => {
            eprintln!("onix-ios-hw-bridge: {msg}");
            Ok(1)
        }
    }
}

fn parse_and_run_mpris_send(rest: &[String]) -> Result<i32, i32> {
    let mut control_sock = default_mpris_sock().to_string_lossy().into_owned();
    let mut timeout: f64 = 5.0;
    let mut title: Option<String> = None;
    let mut artist: Option<String> = None;
    let mut album: Option<String> = None;
    let mut action: Option<String> = None;

    let mut cur = ArgCursor::new(rest);
    while let Some((flag, inline)) = cur.next_flag() {
        match flag {
            "-h" | "--help" => {
                println!(
                    "Usage: onix-ios-hw-bridge mpris-send [--control-sock PATH] [--timeout SEC] [--title T] [--artist A] [--album B] <action>"
                );
                return Ok(0);
            }
            "--control-sock" => {
                control_sock = cur.take_val(flag, inline).map_err(err2)?.to_string();
            }
            "--timeout" => {
                let v = cur.take_val(flag, inline).map_err(err2)?;
                timeout = v
                    .parse::<f64>()
                    .map_err(|_| err2(format!("invalid --timeout '{v}'")))?;
            }
            "--title" => title = Some(cur.take_val(flag, inline).map_err(err2)?.to_string()),
            "--artist" => artist = Some(cur.take_val(flag, inline).map_err(err2)?.to_string()),
            "--album" => album = Some(cur.take_val(flag, inline).map_err(err2)?.to_string()),
            other if other.starts_with('-') => {
                return Err(err2(format!("unknown mpris-send argument '{other}'")));
            }
            positional => {
                if action.is_some() {
                    return Err(err2(format!(
                        "unexpected extra positional argument '{positional}'"
                    )));
                }
                action = Some(positional.to_string());
            }
        }
    }
    let Some(action) = action else {
        return Err(err2("mpris-send: <action> is required".to_string()));
    };
    Ok(cmd_mpris_send(&MprisSendArgs {
        control_sock,
        timeout,
        title,
        artist,
        album,
        action,
    }))
}

fn parse_and_run_pipewire_env(rest: &[String]) -> Result<i32, i32> {
    let mut app: Option<String> = None;
    let mut name: Option<String> = None;
    let mut format = "json".to_string();
    let mut role = "production".to_string();
    let mut device_label = "iPad".to_string();

    let mut cur = ArgCursor::new(rest);
    while let Some((flag, inline)) = cur.next_flag() {
        match flag {
            "-h" | "--help" => {
                println!(
                    "Usage: onix-ios-hw-bridge pipewire-env --app BUNDLE_ID --name NAME [--format json|shell] [--role ROLE] [--device-label LABEL]"
                );
                return Ok(0);
            }
            "--app" => app = Some(cur.take_val(flag, inline).map_err(err2)?.to_string()),
            "--name" => name = Some(cur.take_val(flag, inline).map_err(err2)?.to_string()),
            "--format" => {
                let v = cur.take_val(flag, inline).map_err(err2)?;
                if v != "json" && v != "shell" {
                    return Err(err2(format!(
                        "invalid --format '{v}' (expected json|shell)"
                    )));
                }
                format = v.to_string();
            }
            "--role" => role = cur.take_val(flag, inline).map_err(err2)?.to_string(),
            "--device-label" => {
                device_label = cur.take_val(flag, inline).map_err(err2)?.to_string();
            }
            other => return Err(err2(format!("unknown pipewire-env argument '{other}'"))),
        }
    }
    let Some(app) = app else {
        return Err(err2("pipewire-env: --app is required".to_string()));
    };
    let Some(name) = name else {
        return Err(err2("pipewire-env: --name is required".to_string()));
    };
    Ok(cmd_pipewire_env(&PipewireEnvArgs {
        app,
        name,
        format,
        role,
        device_label,
    }))
}

fn parse_and_run_probe_hardware(rest: &[String]) -> Result<i32, i32> {
    let mut cfg = ProbeHardwareArgs {
        runtime_dir: None,
        dev_dir: "/dev".to_string(),
        sys_dir: "/sys".to_string(),
    };
    let mut cur = ArgCursor::new(rest);
    while let Some((flag, inline)) = cur.next_flag() {
        match flag {
            "-h" | "--help" => {
                println!(
                    "Usage: onix-ios-hw-bridge probe-hardware [--runtime-dir DIR] [--dev-dir DIR] [--sys-dir DIR]"
                );
                return Ok(0);
            }
            "--runtime-dir" => {
                cfg.runtime_dir = Some(cur.take_val(flag, inline).map_err(err2)?.to_string());
            }
            "--dev-dir" => cfg.dev_dir = cur.take_val(flag, inline).map_err(err2)?.to_string(),
            "--sys-dir" => cfg.sys_dir = cur.take_val(flag, inline).map_err(err2)?.to_string(),
            other => return Err(err2(format!("unknown probe-hardware argument '{other}'"))),
        }
    }
    Ok(cmd_probe_hardware(&cfg))
}

fn parse_and_run_audio_bridge(rest: &[String]) -> Result<i32, i32> {
    let mut cfg = AudioBridgeArgs {
        app: "iPad".to_string(),
        bundle_id: None,
        media_role: "Multimedia".to_string(),
        rate: DEFAULT_AUDIO_RATE,
        channels: DEFAULT_AUDIO_CHANNELS,
        format: DEFAULT_AUDIO_FORMAT.to_string(),
        frame_samples: DEFAULT_AUDIO_FRAME_SAMPLES,
        backend: "auto".to_string(),
        loopback_test: false,
        test_frames: 16,
        runtime_dir: None,
        playback_sock: None,
        capture_sock: None,
        tap_sock: None,
        serve_tap: false,
        once: false,
        mic_frames: 0,
        state_file: None,
        dry_run: false,
        emit_json: false,
    };
    let mut cur = ArgCursor::new(rest);
    while let Some((flag, inline)) = cur.next_flag() {
        match flag {
            "-h" | "--help" => {
                println!(
                    "Usage: onix-ios-hw-bridge audio-bridge [--app NAME] [--bundle-id ID] [--media-role ROLE] [--rate HZ] [--channels N] [--format s16le|f32le] [--frame-samples N] [--backend auto|pipewire|loopback] [--loopback-test] [--test-frames N] [--runtime-dir DIR] [--playback-sock PATH] [--capture-sock PATH] [--tap-sock PATH] [--serve-tap] [--once] [--mic-frames N] [--state-file PATH] [--dry-run] [--json]"
                );
                return Ok(0);
            }
            "--loopback-test" => cfg.loopback_test = true,
            "--serve-tap" => cfg.serve_tap = true,
            "--once" => cfg.once = true,
            "--dry-run" => cfg.dry_run = true,
            "--json" => cfg.emit_json = true,
            "--app" => cfg.app = cur.take_val(flag, inline).map_err(err2)?.to_string(),
            "--bundle-id" => {
                cfg.bundle_id = Some(cur.take_val(flag, inline).map_err(err2)?.to_string());
            }
            "--media-role" => {
                cfg.media_role = cur.take_val(flag, inline).map_err(err2)?.to_string();
            }
            "--rate" => {
                let v = cur.take_val(flag, inline).map_err(err2)?;
                cfg.rate = v
                    .parse::<u32>()
                    .map_err(|_| err2(format!("invalid --rate '{v}'")))?;
            }
            "--channels" => {
                let v = cur.take_val(flag, inline).map_err(err2)?;
                cfg.channels = v
                    .parse::<u32>()
                    .map_err(|_| err2(format!("invalid --channels '{v}'")))?;
            }
            "--format" => {
                let v = cur.take_val(flag, inline).map_err(err2)?;
                if v != "s16le" && v != "f32le" {
                    return Err(err2(format!(
                        "invalid --format '{v}' (expected s16le|f32le)"
                    )));
                }
                cfg.format = v.to_string();
            }
            "--frame-samples" => {
                let v = cur.take_val(flag, inline).map_err(err2)?;
                cfg.frame_samples = v
                    .parse::<u32>()
                    .map_err(|_| err2(format!("invalid --frame-samples '{v}'")))?;
            }
            "--backend" => {
                let v = cur.take_val(flag, inline).map_err(err2)?;
                if v != "auto" && v != "pipewire" && v != "loopback" {
                    return Err(err2(format!(
                        "invalid --backend '{v}' (expected auto|pipewire|loopback)"
                    )));
                }
                cfg.backend = v.to_string();
            }
            "--test-frames" => {
                let v = cur.take_val(flag, inline).map_err(err2)?;
                cfg.test_frames = v
                    .parse::<u32>()
                    .map_err(|_| err2(format!("invalid --test-frames '{v}'")))?;
            }
            "--runtime-dir" => {
                cfg.runtime_dir = Some(cur.take_val(flag, inline).map_err(err2)?.to_string());
            }
            "--playback-sock" => {
                cfg.playback_sock = Some(cur.take_val(flag, inline).map_err(err2)?.to_string());
            }
            "--capture-sock" => {
                cfg.capture_sock = Some(cur.take_val(flag, inline).map_err(err2)?.to_string());
            }
            "--tap-sock" => {
                cfg.tap_sock = Some(cur.take_val(flag, inline).map_err(err2)?.to_string());
            }
            "--mic-frames" => {
                let v = cur.take_val(flag, inline).map_err(err2)?;
                cfg.mic_frames = v
                    .parse::<u32>()
                    .map_err(|_| err2(format!("invalid --mic-frames '{v}'")))?;
            }
            "--state-file" => {
                cfg.state_file = Some(cur.take_val(flag, inline).map_err(err2)?.to_string());
            }
            other => return Err(err2(format!("unknown audio-bridge argument '{other}'"))),
        }
    }
    match cmd_audio_bridge(&cfg) {
        Ok(rc) => Ok(rc),
        Err(msg) => {
            eprintln!("onix-ios-hw-bridge: {msg}");
            Ok(1)
        }
    }
}

fn parse_and_run_audio_control(rest: &[String]) -> Result<i32, i32> {
    let mut cfg = AudioControlArgs {
        target: "@DEFAULT_AUDIO_SINK@".to_string(),
        volume: None,
        mute: false,
        unmute: false,
        toggle_mute: false,
        status: false,
        dry_run: false,
        emit_json: false,
    };
    let mut cur = ArgCursor::new(rest);
    while let Some((flag, inline)) = cur.next_flag() {
        match flag {
            "-h" | "--help" => {
                println!(
                    "Usage: onix-ios-hw-bridge audio-control [--target NODE] [--volume 0..150] [--mute] [--unmute] [--toggle-mute] [--status] [--dry-run] [--json]"
                );
                return Ok(0);
            }
            "--mute" => cfg.mute = true,
            "--unmute" => cfg.unmute = true,
            "--toggle-mute" => cfg.toggle_mute = true,
            "--status" => cfg.status = true,
            "--dry-run" => cfg.dry_run = true,
            "--json" => cfg.emit_json = true,
            "--target" => cfg.target = cur.take_val(flag, inline).map_err(err2)?.to_string(),
            "--volume" => {
                let v = cur.take_val(flag, inline).map_err(err2)?;
                cfg.volume = Some(
                    v.parse::<i32>()
                        .map_err(|_| err2(format!("invalid --volume '{v}'")))?,
                );
            }
            other => return Err(err2(format!("unknown audio-control argument '{other}'"))),
        }
    }
    Ok(cmd_audio_control(&cfg))
}

fn parse_and_run_camera_bridge(rest: &[String]) -> Result<i32, i32> {
    let mut cfg = CameraBridgeArgs {
        device: "auto".to_string(),
        pattern: "colorbars".to_string(),
        width: ONIXCAM_DEFAULT_WIDTH,
        height: ONIXCAM_DEFAULT_HEIGHT,
        fps: ONIXCAM_DEFAULT_FPS,
        fourcc: "BGRA".to_string(),
        slots: ONIXCAM_DEFAULT_SLOTS,
        ring: None,
        frames: 0,
        ctl_sock: None,
        cam_ring_bin: None,
        runtime_dir: None,
        state_file: None,
        dev_dir: "/dev".to_string(),
        sys_dir: "/sys".to_string(),
        no_fallback: false,
        dry_run: false,
        emit_json: false,
    };
    let mut cur = ArgCursor::new(rest);
    while let Some((flag, inline)) = cur.next_flag() {
        match flag {
            "-h" | "--help" => {
                println!(
                    "Usage: onix-ios-hw-bridge camera-bridge [--device auto|/dev/videoN|test-pattern] [--pattern colorbars|gradient] [--width PX] [--height PX] [--fps N] [--fourcc BGRA|YUYV] [--slots 1..8] [--ring PATH] [--frames N] [--ctl-sock PATH] [--cam-ring-bin PATH] [--runtime-dir DIR] [--state-file PATH] [--dev-dir DIR] [--sys-dir DIR] [--no-fallback] [--dry-run] [--json]"
                );
                return Ok(0);
            }
            "--no-fallback" => cfg.no_fallback = true,
            "--dry-run" => cfg.dry_run = true,
            "--json" => cfg.emit_json = true,
            "--device" => cfg.device = cur.take_val(flag, inline).map_err(err2)?.to_string(),
            "--pattern" => {
                let v = cur.take_val(flag, inline).map_err(err2)?;
                if v != "colorbars" && v != "gradient" {
                    return Err(err2(format!(
                        "invalid --pattern '{v}' (expected colorbars|gradient)"
                    )));
                }
                cfg.pattern = v.to_string();
            }
            "--width" => {
                let v = cur.take_val(flag, inline).map_err(err2)?;
                cfg.width = v
                    .parse::<u32>()
                    .map_err(|_| err2(format!("invalid --width '{v}'")))?;
            }
            "--height" => {
                let v = cur.take_val(flag, inline).map_err(err2)?;
                cfg.height = v
                    .parse::<u32>()
                    .map_err(|_| err2(format!("invalid --height '{v}'")))?;
            }
            "--fps" => {
                let v = cur.take_val(flag, inline).map_err(err2)?;
                cfg.fps = v
                    .parse::<u32>()
                    .map_err(|_| err2(format!("invalid --fps '{v}'")))?;
            }
            "--fourcc" => {
                let v = cur.take_val(flag, inline).map_err(err2)?;
                if v != "BGRA" && v != "YUYV" {
                    return Err(err2(format!(
                        "invalid --fourcc '{v}' (expected BGRA|YUYV)"
                    )));
                }
                cfg.fourcc = v.to_string();
            }
            "--slots" => {
                let v = cur.take_val(flag, inline).map_err(err2)?;
                cfg.slots = v
                    .parse::<u32>()
                    .map_err(|_| err2(format!("invalid --slots '{v}'")))?;
            }
            "--ring" => cfg.ring = Some(cur.take_val(flag, inline).map_err(err2)?.to_string()),
            "--frames" => {
                let v = cur.take_val(flag, inline).map_err(err2)?;
                cfg.frames = v
                    .parse::<u64>()
                    .map_err(|_| err2(format!("invalid --frames '{v}'")))?;
            }
            "--ctl-sock" => {
                cfg.ctl_sock = Some(cur.take_val(flag, inline).map_err(err2)?.to_string());
            }
            "--cam-ring-bin" => {
                cfg.cam_ring_bin = Some(cur.take_val(flag, inline).map_err(err2)?.to_string());
            }
            "--runtime-dir" => {
                cfg.runtime_dir = Some(cur.take_val(flag, inline).map_err(err2)?.to_string());
            }
            "--state-file" => {
                cfg.state_file = Some(cur.take_val(flag, inline).map_err(err2)?.to_string());
            }
            "--dev-dir" => cfg.dev_dir = cur.take_val(flag, inline).map_err(err2)?.to_string(),
            "--sys-dir" => cfg.sys_dir = cur.take_val(flag, inline).map_err(err2)?.to_string(),
            other => return Err(err2(format!("unknown camera-bridge argument '{other}'"))),
        }
    }
    match cmd_camera_bridge(&cfg) {
        Ok(rc) => Ok(rc),
        Err(msg) => {
            eprintln!("onix-ios-hw-bridge: {msg}");
            Ok(1)
        }
    }
}

fn parse_and_run_media_status(rest: &[String]) -> Result<i32, i32> {
    let mut cfg = MediaStatusArgs {
        runtime_dir: None,
        dev_dir: "/dev".to_string(),
        sys_dir: "/sys".to_string(),
        ring: None,
        audio_state: None,
        camera_state: None,
        skip_wpctl: false,
    };
    let mut cur = ArgCursor::new(rest);
    while let Some((flag, inline)) = cur.next_flag() {
        match flag {
            "-h" | "--help" => {
                println!(
                    "Usage: onix-ios-hw-bridge media-status [--runtime-dir DIR] [--dev-dir DIR] [--sys-dir DIR] [--ring PATH] [--audio-state PATH] [--camera-state PATH] [--skip-wpctl]"
                );
                return Ok(0);
            }
            "--skip-wpctl" => cfg.skip_wpctl = true,
            "--runtime-dir" => {
                cfg.runtime_dir = Some(cur.take_val(flag, inline).map_err(err2)?.to_string());
            }
            "--dev-dir" => cfg.dev_dir = cur.take_val(flag, inline).map_err(err2)?.to_string(),
            "--sys-dir" => cfg.sys_dir = cur.take_val(flag, inline).map_err(err2)?.to_string(),
            "--ring" => cfg.ring = Some(cur.take_val(flag, inline).map_err(err2)?.to_string()),
            "--audio-state" => {
                cfg.audio_state = Some(cur.take_val(flag, inline).map_err(err2)?.to_string());
            }
            "--camera-state" => {
                cfg.camera_state = Some(cur.take_val(flag, inline).map_err(err2)?.to_string());
            }
            other => return Err(err2(format!("unknown media-status argument '{other}'"))),
        }
    }
    Ok(cmd_media_status(&cfg))
}

fn err2(msg: String) -> i32 {
    eprintln!("onix-ios-hw-bridge: {msg}");
    2
}

pub fn run(argv: &[String]) -> i32 {
    if argv.len() < 2 {
        print_top_help();
        return 2;
    }
    let first = argv[1].as_str();
    let rest = &argv[2..];
    match first {
        "-h" | "--help" => {
            print_top_help();
            0
        }
        "-V" | "--version" => {
            println!("onix-ios-hw-bridge {VERSION}");
            0
        }
        "gamepad" => parse_and_run_gamepad(rest).unwrap_or_else(|e| e),
        "mpris" => parse_and_run_mpris(rest).unwrap_or_else(|e| e),
        "mpris-send" => parse_and_run_mpris_send(rest).unwrap_or_else(|e| e),
        "pipewire-env" => parse_and_run_pipewire_env(rest).unwrap_or_else(|e| e),
        "probe-hardware" => parse_and_run_probe_hardware(rest).unwrap_or_else(|e| e),
        "audio-bridge" => parse_and_run_audio_bridge(rest).unwrap_or_else(|e| e),
        "audio-control" => parse_and_run_audio_control(rest).unwrap_or_else(|e| e),
        "camera-bridge" => parse_and_run_camera_bridge(rest).unwrap_or_else(|e| e),
        "media-status" => parse_and_run_media_status(rest).unwrap_or_else(|e| e),
        other => err2(format!("unknown subcommand '{other}'")),
    }
}
