// SPDX-License-Identifier: Apache-2.0

//! Pure-std CLI flag parsers and `--help` text matching `onix-x86sim-surface-bridge`
//! and `onix-x86sim-web-kiosk` argument interfaces.

use crate::input::{BridgeInputMode, DEFAULT_SCROLL_STEPS};
use crate::resize::DEFAULT_RESIZE_DEBOUNCE_MS;
use crate::sfbr::{CropConfig, is_valid_rotation, parse_crop_spec};
use crate::wire::FrameMode;

#[derive(Debug, Clone)]
pub struct CommonArgs {
    pub ring: Option<String>,
    pub synthetic_sfbr: Option<String>,
    pub hid_sock: Option<String>,
    pub input_log: Option<String>,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub key_delay_ms: f64,
    pub title: String,
    pub crop: Option<String>,
    pub trim_chrome: bool,
    pub trim_top_pct: Option<f64>,
    pub trim_bottom_pct: Option<f64>,
    pub rotate: Option<i32>,
    pub landscape: bool,
    pub ctrl_as_cmd: bool,
    pub scroll_steps: usize,
    pub input_mode: BridgeInputMode,
    pub hwkb: Option<bool>,
    pub region_file: Option<String>,
    pub scene_id: Option<String>,
    pub dynamic_resize: Option<bool>,
    pub simfb_ctrl_sock: Option<String>,
    pub scene_ctrl_sock: Option<String>,
    pub resize_debounce_ms: f64,
    pub auto_orientation: bool,
    pub on_drop_cmd: Option<String>,
}

#[derive(Debug, Clone)]
pub struct BridgeArgs {
    pub socket: Option<String>,
    pub stdio: bool,
    pub max_frames: u64,
    pub on_screenshot_cmd: Option<String>,
    pub on_palette_cmd: Option<String>,
    pub frame_mode: FrameMode,
    pub dmabuf_mode: bool,
    pub once: bool,
    pub common: CommonArgs,
}

#[derive(Debug, Clone)]
pub struct KioskArgs {
    pub host: String,
    pub port: u16,
    pub upload_dir: Option<String>,
    pub app_id: String,
    pub common: CommonArgs,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseOutcome<T> {
    Parsed(T),
    Help(String),
}

impl CommonArgs {
    pub fn build_crop_config(&self) -> Result<CropConfig, String> {
        let crop = parse_crop_spec(self.crop.as_deref())?;
        CropConfig::new(crop, self.trim_chrome, self.trim_top_pct, self.trim_bottom_pct)
    }

    pub fn ring_path(&self) -> &str {
        self.ring
            .as_deref()
            .or(self.synthetic_sfbr.as_deref())
            .unwrap_or("")
    }
}

fn default_common(default_fps: f64, default_title: &str) -> CommonArgs {
    CommonArgs {
        ring: None,
        synthetic_sfbr: None,
        hid_sock: None,
        input_log: None,
        width: 390,
        height: 844,
        fps: default_fps,
        key_delay_ms: 0.0,
        title: default_title.to_string(),
        crop: None,
        trim_chrome: false,
        trim_top_pct: None,
        trim_bottom_pct: None,
        rotate: None,
        landscape: false,
        ctrl_as_cmd: true,
        scroll_steps: DEFAULT_SCROLL_STEPS,
        input_mode: BridgeInputMode::Touch,
        hwkb: None,
        region_file: None,
        scene_id: None,
        dynamic_resize: None,
        simfb_ctrl_sock: None,
        scene_ctrl_sock: None,
        resize_debounce_ms: DEFAULT_RESIZE_DEBOUNCE_MS,
        auto_orientation: false,
        on_drop_cmd: None,
    }
}

struct MutExState {
    ctrl_seen: Option<&'static str>,
    hwkb_seen: Option<&'static str>,
    dyn_seen: Option<&'static str>,
    orient_seen: Option<&'static str>,
}

impl MutExState {
    fn new() -> Self {
        Self {
            ctrl_seen: None,
            hwkb_seen: None,
            dyn_seen: None,
            orient_seen: None,
        }
    }
}

fn next_val<'a>(
    flag: &str,
    inline: Option<&'a str>,
    args: &'a [String],
    idx: &mut usize,
) -> Result<&'a str, String> {
    if let Some(v) = inline {
        return Ok(v);
    }
    if *idx + 1 >= args.len() {
        return Err(format!("argument {flag}: expected one argument"));
    }
    *idx += 1;
    Ok(args[*idx].as_str())
}

fn parse_u32_flag(flag: &str, val: &str) -> Result<u32, String> {
    val.parse::<u32>()
        .map_err(|_| format!("argument {flag}: invalid int value: {val:?}"))
}

fn parse_i64_flag(flag: &str, val: &str) -> Result<i64, String> {
    val.parse::<i64>()
        .map_err(|_| format!("argument {flag}: invalid int value: {val:?}"))
}

fn parse_f64_flag(flag: &str, val: &str) -> Result<f64, String> {
    let f = val
        .parse::<f64>()
        .map_err(|_| format!("argument {flag}: invalid float value: {val:?}"))?;
    if !f.is_finite() {
        return Err(format!("argument {flag}: invalid float value: {val:?}"));
    }
    Ok(f)
}

fn try_parse_common_flag(
    flag: &str,
    inline: Option<&str>,
    args: &[String],
    idx: &mut usize,
    common: &mut CommonArgs,
    mutex: &mut MutExState,
) -> Result<bool, String> {
    match flag {
        "--ring" => {
            common.ring = Some(next_val(flag, inline, args, idx)?.to_string());
        }
        "--synthetic-sfbr" => {
            common.synthetic_sfbr = Some(next_val(flag, inline, args, idx)?.to_string());
        }
        "--hid-sock" => {
            common.hid_sock = Some(next_val(flag, inline, args, idx)?.to_string());
        }
        "--input-log" => {
            common.input_log = Some(next_val(flag, inline, args, idx)?.to_string());
        }
        "--width" => {
            common.width = parse_u32_flag(flag, next_val(flag, inline, args, idx)?)?;
        }
        "--height" => {
            common.height = parse_u32_flag(flag, next_val(flag, inline, args, idx)?)?;
        }
        "--fps" => {
            common.fps = parse_f64_flag(flag, next_val(flag, inline, args, idx)?)?;
        }
        "--key-delay-ms" => {
            common.key_delay_ms = parse_f64_flag(flag, next_val(flag, inline, args, idx)?)?;
        }
        "--title" => {
            common.title = next_val(flag, inline, args, idx)?.to_string();
        }
        "--crop" => {
            common.crop = Some(next_val(flag, inline, args, idx)?.to_string());
        }
        "--trim-chrome" => {
            ensure_no_inline(flag, inline)?;
            common.trim_chrome = true;
        }
        "--trim-top-pct" => {
            common.trim_top_pct = Some(parse_f64_flag(flag, next_val(flag, inline, args, idx)?)?);
        }
        "--trim-bottom-pct" => {
            common.trim_bottom_pct =
                Some(parse_f64_flag(flag, next_val(flag, inline, args, idx)?)?);
        }
        "--rotate" => {
            let v = parse_i64_flag(flag, next_val(flag, inline, args, idx)?)?;
            if !(i32::MIN as i64..=i32::MAX as i64).contains(&v) || !is_valid_rotation(v as i32) {
                return Err(format!(
                    "argument --rotate: invalid choice: {v} (choose from 0, 90, 180, 270)"
                ));
            }
            common.rotate = Some(v as i32);
        }
        "--landscape" => {
            ensure_no_inline(flag, inline)?;
            common.landscape = true;
        }
        "--ctrl-as-cmd" => {
            ensure_no_inline(flag, inline)?;
            if mutex.ctrl_seen == Some("--no-ctrl-as-cmd") {
                return Err("argument --ctrl-as-cmd: not allowed with argument --no-ctrl-as-cmd".to_string());
            }
            mutex.ctrl_seen = Some("--ctrl-as-cmd");
            common.ctrl_as_cmd = true;
        }
        "--no-ctrl-as-cmd" => {
            ensure_no_inline(flag, inline)?;
            if mutex.ctrl_seen == Some("--ctrl-as-cmd") {
                return Err("argument --no-ctrl-as-cmd: not allowed with argument --ctrl-as-cmd".to_string());
            }
            mutex.ctrl_seen = Some("--no-ctrl-as-cmd");
            common.ctrl_as_cmd = false;
        }
        "--scroll-steps" => {
            let v = parse_i64_flag(flag, next_val(flag, inline, args, idx)?)?;
            if v < 1 {
                return Err("--scroll-steps must be >= 1".to_string());
            }
            common.scroll_steps = v as usize;
        }
        "--input-mode" => {
            let v = next_val(flag, inline, args, idx)?;
            common.input_mode = BridgeInputMode::parse(v).ok_or_else(|| {
                format!("argument --input-mode: invalid choice: {v:?} (choose from 'touch', 'pointer')")
            })?;
        }
        "--hwkb" => {
            ensure_no_inline(flag, inline)?;
            if mutex.hwkb_seen == Some("--no-hwkb") {
                return Err("argument --hwkb: not allowed with argument --no-hwkb".to_string());
            }
            mutex.hwkb_seen = Some("--hwkb");
            common.hwkb = Some(true);
        }
        "--no-hwkb" => {
            ensure_no_inline(flag, inline)?;
            if mutex.hwkb_seen == Some("--hwkb") {
                return Err("argument --no-hwkb: not allowed with argument --hwkb".to_string());
            }
            mutex.hwkb_seen = Some("--no-hwkb");
            common.hwkb = Some(false);
        }
        "--region-file" => {
            common.region_file = Some(next_val(flag, inline, args, idx)?.to_string());
        }
        "--scene-id" => {
            common.scene_id = Some(next_val(flag, inline, args, idx)?.to_string());
        }
        "--dynamic-resize" => {
            ensure_no_inline(flag, inline)?;
            if mutex.dyn_seen == Some("--no-dynamic-resize") {
                return Err(
                    "argument --dynamic-resize: not allowed with argument --no-dynamic-resize"
                        .to_string(),
                );
            }
            mutex.dyn_seen = Some("--dynamic-resize");
            common.dynamic_resize = Some(true);
        }
        "--no-dynamic-resize" => {
            ensure_no_inline(flag, inline)?;
            if mutex.dyn_seen == Some("--dynamic-resize") {
                return Err(
                    "argument --no-dynamic-resize: not allowed with argument --dynamic-resize"
                        .to_string(),
                );
            }
            mutex.dyn_seen = Some("--no-dynamic-resize");
            common.dynamic_resize = Some(false);
        }
        "--simfb-ctrl-sock" => {
            common.simfb_ctrl_sock = Some(next_val(flag, inline, args, idx)?.to_string());
        }
        "--scene-ctrl-sock" => {
            common.scene_ctrl_sock = Some(next_val(flag, inline, args, idx)?.to_string());
        }
        "--resize-debounce-ms" => {
            common.resize_debounce_ms =
                parse_f64_flag(flag, next_val(flag, inline, args, idx)?)?;
        }
        "--auto-orientation" => {
            ensure_no_inline(flag, inline)?;
            if mutex.orient_seen == Some("--no-auto-orientation") {
                return Err(
                    "argument --auto-orientation: not allowed with argument --no-auto-orientation"
                        .to_string(),
                );
            }
            mutex.orient_seen = Some("--auto-orientation");
            common.auto_orientation = true;
        }
        "--no-auto-orientation" => {
            ensure_no_inline(flag, inline)?;
            if mutex.orient_seen == Some("--auto-orientation") {
                return Err(
                    "argument --no-auto-orientation: not allowed with argument --auto-orientation"
                        .to_string(),
                );
            }
            mutex.orient_seen = Some("--no-auto-orientation");
            common.auto_orientation = false;
        }
        "--on-drop-cmd" => {
            common.on_drop_cmd = Some(next_val(flag, inline, args, idx)?.to_string());
        }
        _ => return Ok(false),
    }
    Ok(true)
}

fn ensure_no_inline(flag: &str, inline: Option<&str>) -> Result<(), String> {
    if let Some(v) = inline {
        return Err(format!("argument {flag}: ignored explicit argument {v:?}"));
    }
    Ok(())
}

fn validate_common(common: &CommonArgs) -> Result<(), String> {
    if common.ring.is_none() && common.synthetic_sfbr.is_none() {
        return Err("either --ring <path> or --synthetic-sfbr <ring-path> is required".to_string());
    }
    if common.scroll_steps < 1 {
        return Err("--scroll-steps must be >= 1".to_string());
    }
    if common.resize_debounce_ms < 0.0 {
        return Err("--resize-debounce-ms must be >= 0".to_string());
    }
    if common.region_file.is_some() && common.scene_id.is_none() {
        return Err("--region-file requires --scene-id".to_string());
    }
    if common.scene_id.is_some()
        && common.region_file.is_none()
        && common.scene_ctrl_sock.is_none()
    {
        return Err("--scene-id requires --region-file or --scene-ctrl-sock".to_string());
    }
    let _ = common.build_crop_config()?;
    Ok(())
}

pub fn parse_bridge_args(argv: &[String]) -> Result<ParseOutcome<BridgeArgs>, String> {
    let mut socket: Option<String> = None;
    let mut stdio = false;
    let mut max_frames = 0u64;
    let mut on_screenshot_cmd: Option<String> = None;
    let mut on_palette_cmd: Option<String> = None;
    let mut frame_mode = FrameMode::Bgra;
    let mut dmabuf_mode = false;
    let mut once = false;
    let mut common = default_common(60.0, "x86Sim");
    let mut mutex = MutExState::new();

    let mut idx = 0usize;
    while idx < argv.len() {
        let raw = &argv[idx];
        if raw == "-h" || raw == "--help" {
            return Ok(ParseOutcome::Help(bridge_help_text()));
        }
        let (flag, inline) = match raw.split_once('=') {
            Some((k, v)) if k.starts_with("--") => (k, Some(v)),
            _ => (raw.as_str(), None),
        };
        match flag {
            "--socket" => {
                if stdio {
                    return Err("argument --socket: not allowed with argument --stdio".to_string());
                }
                socket = Some(next_val(flag, inline, argv, &mut idx)?.to_string());
            }
            "--stdio" => {
                ensure_no_inline(flag, inline)?;
                if socket.is_some() {
                    return Err("argument --stdio: not allowed with argument --socket".to_string());
                }
                stdio = true;
            }
            "--max-frames" => {
                let v = parse_i64_flag(flag, next_val(flag, inline, argv, &mut idx)?)?;
                max_frames = v.max(0) as u64;
            }
            "--on-screenshot-cmd" => {
                on_screenshot_cmd = Some(next_val(flag, inline, argv, &mut idx)?.to_string());
            }
            "--on-palette-cmd" => {
                on_palette_cmd = Some(next_val(flag, inline, argv, &mut idx)?.to_string());
            }
            "--frame-mode" => {
                let v = next_val(flag, inline, argv, &mut idx)?;
                frame_mode = FrameMode::parse(v).ok_or_else(|| {
                    format!(
                        "argument --frame-mode: invalid choice: {v:?} (choose from 'bgra', 'dmabuf')"
                    )
                })?;
            }
            "--dmabuf-mode" => {
                ensure_no_inline(flag, inline)?;
                dmabuf_mode = true;
            }
            "--once" => {
                ensure_no_inline(flag, inline)?;
                once = true;
            }
            _ => {
                if !try_parse_common_flag(flag, inline, argv, &mut idx, &mut common, &mut mutex)? {
                    return Err(format!("unrecognized arguments: {raw}"));
                }
            }
        }
        idx += 1;
    }

    if socket.is_none() && !stdio {
        return Err("one of the arguments --socket --stdio is required".to_string());
    }
    validate_common(&common)?;

    Ok(ParseOutcome::Parsed(BridgeArgs {
        socket,
        stdio,
        max_frames,
        on_screenshot_cmd,
        on_palette_cmd,
        frame_mode,
        dmabuf_mode,
        once,
        common,
    }))
}

pub fn parse_kiosk_args(argv: &[String]) -> Result<ParseOutcome<KioskArgs>, String> {
    let mut host = "127.0.0.1".to_string();
    let mut port = 8085u16;
    let mut upload_dir: Option<String> = None;
    let mut app_id = String::new();
    let mut common = default_common(30.0, "Onix iOS App");
    let mut mutex = MutExState::new();

    let mut idx = 0usize;
    while idx < argv.len() {
        let raw = &argv[idx];
        if raw == "-h" || raw == "--help" {
            return Ok(ParseOutcome::Help(kiosk_help_text()));
        }
        let (flag, inline) = match raw.split_once('=') {
            Some((k, v)) if k.starts_with("--") => (k, Some(v)),
            _ => (raw.as_str(), None),
        };
        match flag {
            "--host" => {
                host = next_val(flag, inline, argv, &mut idx)?.to_string();
            }
            "--port" => {
                let v = parse_i64_flag(flag, next_val(flag, inline, argv, &mut idx)?)?;
                if !(0..=65535).contains(&v) {
                    return Err(format!("argument --port: invalid port value: {v}"));
                }
                port = v as u16;
            }
            "--upload-dir" => {
                upload_dir = Some(next_val(flag, inline, argv, &mut idx)?.to_string());
            }
            "--app-id" => {
                app_id = next_val(flag, inline, argv, &mut idx)?.to_string();
            }
            _ => {
                if !try_parse_common_flag(flag, inline, argv, &mut idx, &mut common, &mut mutex)? {
                    return Err(format!("unrecognized arguments: {raw}"));
                }
            }
        }
        idx += 1;
    }

    validate_common(&common)?;

    Ok(ParseOutcome::Parsed(KioskArgs {
        host,
        port,
        upload_dir,
        app_id,
        common,
    }))
}

#[must_use]
pub fn bridge_help_text() -> String {
    "\
usage: onix-x86sim-surface-bridge (-h | --help) | (--socket SOCKET | --stdio) [OPTIONS]

Out-of-process x86Sim SFBR/simhid <-> onix-ios-window-v1 surface bridge

options:
  -h, --help                  show this help message and exit
  --socket SOCKET             Unix domain socket path to listen on
  --stdio                     Stream framed video to stdout and read NDJSON input from stdin
  --ring RING                 Path to x86Sim simfb SFBR shared-memory ring file
  --synthetic-sfbr RING_PATH  Create and populate a real v3 3-slot SFBR ring file at RING_PATH for headless testing
  --hid-sock HID_SOCK         Path to x86Sim simhid.sock Unix stream socket
  --input-log INPUT_LOG       Optional NDJSON log of received input events
  --width WIDTH               Frame width for --synthetic-sfbr (default: 390)
  --height HEIGHT             Frame height for --synthetic-sfbr (default: 844)
  --fps FPS                   Target frame rate (default: 60)
  --max-frames MAX_FRAMES     Stop after N video frames (0 = unlimited)
  --key-delay-ms MS           Optional hold/gap delay in ms for text typing
  --title TITLE               Window title reported in META_JSON
  --crop X,Y,W,H              Exact pixel crop rectangle within the source SFBR frame
  --trim-chrome               Auto-trim iOS top status bar / Dynamic Island and bottom home indicator
  --trim-top-pct PCT          Top chrome trim percentage override for --trim-chrome
  --trim-bottom-pct PCT       Bottom chrome trim percentage override for --trim-chrome
  --rotate {0,90,180,270}     Clockwise display rotation in degrees (0, 90, 180, 270); overrides --landscape
  --landscape                 Auto-rotate portrait frames 90 degrees clockwise into landscape
  --ctrl-as-cmd               Map Linux Ctrl (kVK 0x3B/0x3E) to iOS Cmd (HID 227/231) (default: enabled)
  --no-ctrl-as-cmd            Keep Linux Ctrl mapped to standard USB HID Control (224/228)
  --scroll-steps N            Interpolated touch move steps per scroll gesture (default: 4)
  --input-mode {touch,pointer}
                              Input translation mode for simhid.sock (default: touch)
  --hwkb                      Send `hwkb connect` on simhid.sock connect
  --no-hwkb                   Do not send `hwkb connect` on simhid.sock connect
  --region-file PATH          Path to an onix-ios-scenes-v1 JSON file watched live (~100ms mtime check)
  --scene-id ID               Scene identifier inside --region-file or --scene-ctrl-sock
  --dynamic-resize            Enable debounced dynamic window resize forwarding
  --no-dynamic-resize         Disable dynamic window resize forwarding
  --simfb-ctrl-sock PATH      Unix stream socket for simfb multi-display NDJSON control commands
  --scene-ctrl-sock PATH      Unix stream socket for onix-ios-scene-mux live scene resize commands
  --resize-debounce-ms N      Debounce window in ms for rapid window resize events (default: 120)
  --auto-orientation          Automatically emit simhid orientation on aspect cross
  --no-auto-orientation       Disable automatic orientation updates on window resize (default)
  --on-drop-cmd CMD           Command invoked asynchronously with dropped file path on drop_file events
  --on-screenshot-cmd CMD     Command invoked asynchronously with PNG file path on action=screenshot events
  --on-palette-cmd CMD        Command invoked asynchronously on action=palette events
  --frame-mode {bgra,dmabuf}  Frame transport encoding on --socket: 'bgra' (default) or 'dmabuf' (MSG_FRAME_DMABUF_FD via SCM_RIGHTS)
  --dmabuf-mode               Shorthand alias for --frame-mode dmabuf (emit MSG_FRAME_DMABUF_FD via SCM_RIGHTS memfd)
  --once                      Exit after serving one Unix socket client
"
    .to_string()
}

#[must_use]
pub fn kiosk_help_text() -> String {
    "\
usage: onix-x86sim-web-kiosk (-h | --help) | [OPTIONS]

Out-of-process frameless single-app web kiosk streamer for x86Sim SFBR/simhid

options:
  -h, --help                  show this help message and exit
  --host HOST                 HTTP bind host (default: 127.0.0.1)
  --port PORT                 HTTP bind port (default: 8085)
  --ring RING                 Path to x86Sim simfb SFBR shared-memory ring file
  --synthetic-sfbr RING_PATH  Create and populate a real v3 3-slot SFBR ring file at RING_PATH for headless testing
  --hid-sock HID_SOCK         Path to x86Sim simhid.sock Unix stream socket
  --input-log INPUT_LOG       Optional NDJSON log of received input events
  --crop X,Y,W,H              Exact pixel crop rectangle within the source SFBR frame
  --trim-chrome               Auto-trim iOS top status bar / Dynamic Island and bottom home indicator
  --trim-top-pct PCT          Top chrome trim percentage override for --trim-chrome
  --trim-bottom-pct PCT       Bottom chrome trim percentage override for --trim-chrome
  --rotate {0,90,180,270}     Clockwise display rotation in degrees (0, 90, 180, 270); overrides --landscape
  --landscape                 Auto-rotate portrait frames 90 degrees clockwise into landscape
  --ctrl-as-cmd               Map Linux Ctrl (kVK 0x3B/0x3E) to iOS Cmd (HID 227/231) (default: enabled)
  --no-ctrl-as-cmd            Keep Linux Ctrl mapped to standard USB HID Control (224/228)
  --scroll-steps N            Interpolated touch move steps per scroll gesture (default: 4)
  --input-mode {touch,pointer}
                              Input translation mode for simhid.sock (default: touch)
  --hwkb                      Send `hwkb connect` on simhid.sock connect
  --no-hwkb                   Do not send `hwkb connect` on simhid.sock connect
  --region-file PATH          Path to an onix-ios-scenes-v1 JSON file watched live (~100ms mtime check)
  --scene-id ID               Scene identifier inside --region-file or --scene-ctrl-sock
  --dynamic-resize            Enable debounced dynamic window resize forwarding
  --no-dynamic-resize         Disable dynamic window resize forwarding
  --simfb-ctrl-sock PATH      Unix stream socket for simfb multi-display NDJSON control commands
  --scene-ctrl-sock PATH      Unix stream socket for onix-ios-scene-mux live scene resize commands
  --resize-debounce-ms N      Debounce window in ms for rapid window resize events (default: 120)
  --auto-orientation          Automatically emit simhid orientation on aspect cross
  --no-auto-orientation       Disable automatic orientation updates on window resize (default)
  --upload-dir DIR            Directory where POST /upload files are saved
  --on-drop-cmd CMD           Command invoked asynchronously with uploaded/dropped file path
  --fps FPS                   Maximum PNG stream frame rate (default: 30)
  --title TITLE               Kiosk page title (default: Onix iOS App)
  --app-id APP_ID             iOS application bundle identifier reported in /health and status pill
  --width WIDTH               Frame width for --synthetic-sfbr (default: 390)
  --height HEIGHT             Frame height for --synthetic-sfbr (default: 844)
  --key-delay-ms MS           Optional hold/gap delay in ms for text typing
"
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|v| (*v).to_string()).collect()
    }

    #[test]
    fn parse_bridge_args_flags_and_help() {
        let help = parse_bridge_args(&s(&["--help"])).expect("help");
        match help {
            ParseOutcome::Help(txt) => {
                assert!(txt.contains("--frame-mode"));
                assert!(txt.contains("--dmabuf-mode"));
            }
            ParseOutcome::Parsed(_) => panic!("expected help"),
        }

        let parsed = parse_bridge_args(&s(&[
            "--socket",
            "/tmp/win.sock",
            "--ring",
            "/tmp/simfb.ring",
            "--frame-mode",
            "dmabuf",
            "--input-mode",
            "pointer",
            "--no-ctrl-as-cmd",
            "--rotate",
            "90",
            "--once",
        ]))
        .expect("parse");
        let ParseOutcome::Parsed(b) = parsed else {
            panic!("expected parsed");
        };
        assert_eq!(b.socket.as_deref(), Some("/tmp/win.sock"));
        assert_eq!(b.frame_mode, FrameMode::Dmabuf);
        assert_eq!(b.common.input_mode, BridgeInputMode::Pointer);
        assert!(!b.common.ctrl_as_cmd);
        assert_eq!(b.common.rotate, Some(90));
        assert!(b.once);

        assert!(parse_bridge_args(&s(&["--stdio"])).is_err());
        assert!(parse_bridge_args(&s(&["--socket", "a", "--stdio", "--ring", "r"])).is_err());
        assert!(parse_bridge_args(&s(&["--stdio", "--ring", "r", "--region-file", "s.json"])).is_err());
    }

    #[test]
    fn parse_kiosk_args_flags_and_validation() {
        let parsed = parse_kiosk_args(&s(&[
            "--host",
            "127.0.0.1",
            "--port",
            "9090",
            "--synthetic-sfbr",
            "/tmp/simfb.ring",
            "--landscape",
            "--title",
            "My App",
            "--app-id",
            "com.example.app",
        ]))
        .expect("parse");
        let ParseOutcome::Parsed(k) = parsed else {
            panic!("expected parsed");
        };
        assert_eq!(k.host, "127.0.0.1");
        assert_eq!(k.port, 9090);
        assert!(k.common.landscape);
        assert_eq!(k.common.title, "My App");
        assert_eq!(k.app_id, "com.example.app");

        assert!(parse_kiosk_args(&s(&["--port", "8085"])).is_err());
    }
}
