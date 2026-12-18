// SPDX-License-Identifier: Apache-2.0

//! Device control commands: `faceid`, `location`, `theme`, `push`,
//! `screenshot`, and `handle-screenshot` for `onix-ios`.

use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Stdio};

use regex::Regex;
use serde_json::{json, Map, Value};

use crate::common::{
    derive_profile_device, format_local_timestamp, print_json, print_usage_stdout, require_arg,
    run_child_to_stderr, send_simhid_lines, validate_crop, validate_rotate, validate_uint,
    ExitError,
};
use crate::config::{
    env_nonempty, find_in_path, is_nonempty_file, is_socket_or_symlink, resolve_data_root,
    resolve_home_dir, resolve_runtime_dir, EnvConfig,
};
use crate::png_icon::capture_sfbr_screenshot;

pub fn cmd_faceid(args: &[String]) -> Result<(), ExitError> {
    let mut mode = String::new();
    let mut device = "onix-ipad".to_string();
    let mut device_explicit = false;
    let mut profile = String::new();
    let mut dry_run = false;

    let mut i = 0;
    while i < args.len() {
        let rem = args.len() - i;
        match args[i].as_str() {
            "--device" => {
                require_arg(&args[i], rem)?;
                device = args[i + 1].clone();
                device_explicit = true;
                i += 2;
            }
            "--profile" => {
                require_arg(&args[i], rem)?;
                if args[i + 1].is_empty() {
                    return Err(ExitError::new(
                        2,
                        "onix-ios faceid: --profile cannot be empty",
                    ));
                }
                profile = args[i + 1].clone();
                i += 2;
            }
            "--dry-run" => {
                dry_run = true;
                i += 1;
            }
            "-h" | "--help" => {
                print_usage_stdout();
                return Ok(());
            }
            other if other.starts_with('-') => {
                return Err(ExitError::new(
                    2,
                    format!("onix-ios faceid: unknown option: {other}"),
                ));
            }
            other => {
                if mode.is_empty() {
                    mode = other.to_string();
                    i += 1;
                } else {
                    return Err(ExitError::new(
                        2,
                        format!("onix-ios faceid: unexpected extra argument: {other}"),
                    ));
                }
            }
        }
    }

    if mode.is_empty() {
        mode = "match".to_string();
    }
    let hid_verb = match mode.as_str() {
        "match" => "match",
        "fail" | "nomatch" => "nomatch",
        "enroll" => "enroll",
        "unenroll" => "unenroll",
        other => {
            return Err(ExitError::new(
                2,
                format!(
                    "onix-ios faceid: invalid action '{other}' (expected match, fail, enroll, or unenroll)"
                ),
            ));
        }
    };

    if !profile.is_empty() && !device_explicit {
        device = derive_profile_device(&profile);
    }
    let data_root = resolve_data_root();
    let dev_slug = device.strip_prefix("device-a64-").unwrap_or(&device).to_string();
    let dev_dir = format!("{data_root}/var/device-a64-{dev_slug}");
    let hid_sock = format!("{dev_dir}/data/simhid.sock");
    let hid_cmd = format!("biometric {hid_verb} face");

    if !dry_run {
        if !is_socket_or_symlink(Path::new(&hid_sock)) {
            return Err(ExitError::new(
                1,
                format!("onix-ios faceid: simhid socket not found at {hid_sock} (is {dev_slug} running?)"),
            ));
        }
        send_simhid_lines(&hid_sock, &[&hid_cmd])
            .map_err(|e| ExitError::new(1, format!("onix-ios faceid: {e}")))?;
    }

    let out = json!({
        "ok": true,
        "action": "faceid",
        "dry_run": dry_run,
        "mode": mode,
        "hid_verb": hid_verb,
        "device": dev_slug,
        "hid_sock": hid_sock,
        "command": hid_cmd,
    });
    print_json(&out);
    Ok(())
}

pub fn cmd_location(cfg: &EnvConfig, args: &[String]) -> Result<(), ExitError> {
    let mut device = "onix-ipad".to_string();
    let mut device_explicit = false;
    let mut profile = String::new();
    let mut dry_run = false;
    let mut clear_mode = false;
    let mut pos: Vec<String> = Vec::new();
    let neg_coord_re =
        Regex::new(r"^-[0-9]+(\.[0-9]+)?(,-?[0-9]+(\.[0-9]+)?)?$").expect("valid regex");

    let mut i = 0;
    while i < args.len() {
        let rem = args.len() - i;
        match args[i].as_str() {
            "--device" => {
                require_arg(&args[i], rem)?;
                device = args[i + 1].clone();
                device_explicit = true;
                i += 2;
            }
            "--profile" => {
                require_arg(&args[i], rem)?;
                if args[i + 1].is_empty() {
                    return Err(ExitError::new(
                        2,
                        "onix-ios location: --profile cannot be empty",
                    ));
                }
                profile = args[i + 1].clone();
                i += 2;
            }
            "--dry-run" => {
                dry_run = true;
                i += 1;
            }
            "-h" | "--help" => {
                print_usage_stdout();
                return Ok(());
            }
            "--" => {
                i += 1;
                while i < args.len() {
                    pos.push(args[i].clone());
                    i += 1;
                }
            }
            "clear" => {
                clear_mode = true;
                i += 1;
            }
            other => {
                if other.starts_with('-') && !neg_coord_re.is_match(other) {
                    return Err(ExitError::new(
                        2,
                        format!("onix-ios location: unknown option: {other}"),
                    ));
                }
                pos.push(other.to_string());
                i += 1;
            }
        }
    }

    if !profile.is_empty() && !device_explicit {
        device = derive_profile_device(&profile);
    }
    let dev_slug = device.strip_prefix("device-a64-").unwrap_or(&device).to_string();

    let (loc_mode, lat_json, lon_json, loc_cmd) = if clear_mode {
        if !pos.is_empty() {
            return Err(ExitError::new(
                2,
                "onix-ios location: 'clear' takes no coordinate arguments",
            ));
        }
        (
            "clear",
            Value::Null,
            Value::Null,
            vec![
                cfg.x86sim_cmd_bin(),
                "x86sim".to_string(),
                "--phone".to_string(),
                dev_slug.clone(),
                "location".to_string(),
                "clear".to_string(),
            ],
        )
    } else {
        let (raw_lat, raw_lon) = if pos.len() == 1 && pos[0].contains(',') {
            let (a, b) = pos[0].split_once(',').unwrap_or(("", ""));
            (a.to_string(), b.to_string())
        } else if pos.len() == 2 {
            (pos[0].clone(), pos[1].clone())
        } else {
            return Err(ExitError::new(
                2,
                "onix-ios location: expected <LAT> <LON> or clear",
            ));
        };
        let lat: f64 = raw_lat.trim().parse().map_err(|_| {
            ExitError::new(
                2,
                format!(
                    "onix-ios location: invalid coordinates '{raw_lat}' '{raw_lon}' (expected lat in [-90,90], lon in [-180,180])"
                ),
            )
        })?;
        let lon: f64 = raw_lon.trim().parse().map_err(|_| {
            ExitError::new(
                2,
                format!(
                    "onix-ios location: invalid coordinates '{raw_lat}' '{raw_lon}' (expected lat in [-90,90], lon in [-180,180])"
                ),
            )
        })?;
        if !lat.is_finite()
            || !lon.is_finite()
            || !(-90.0..=90.0).contains(&lat)
            || !(-180.0..=180.0).contains(&lon)
        {
            return Err(ExitError::new(
                2,
                format!(
                    "onix-ios location: invalid coordinates '{raw_lat}' '{raw_lon}' (expected lat in [-90,90], lon in [-180,180])"
                ),
            ));
        }
        let lat_s = serde_json::to_string(&lat).unwrap_or_else(|_| lat.to_string());
        let lon_s = serde_json::to_string(&lon).unwrap_or_else(|_| lon.to_string());
        (
            "set",
            json!(lat),
            json!(lon),
            vec![
                cfg.x86sim_cmd_bin(),
                "x86sim".to_string(),
                "--phone".to_string(),
                dev_slug.clone(),
                "location".to_string(),
                "set".to_string(),
                format!("{lat_s},{lon_s}"),
            ],
        )
    };

    if !dry_run {
        let mut cmd = Command::new(&loc_cmd[0]);
        cmd.args(&loc_cmd[1..]);
        run_child_to_stderr(cmd, "onix-ios location")?;
    }

    let out = json!({
        "ok": true,
        "action": "location",
        "dry_run": dry_run,
        "mode": loc_mode,
        "device": dev_slug,
        "lat": lat_json,
        "lon": lon_json,
        "command": loc_cmd,
    });
    print_json(&out);
    Ok(())
}

pub fn cmd_theme(cfg: &EnvConfig, args: &[String]) -> Result<(), ExitError> {
    let mut theme_mode = String::new();
    let mut device = "onix-ipad".to_string();
    let mut device_explicit = false;
    let mut profile = String::new();
    let mut dry_run = false;

    let mut i = 0;
    while i < args.len() {
        let rem = args.len() - i;
        match args[i].as_str() {
            "--device" => {
                require_arg(&args[i], rem)?;
                device = args[i + 1].clone();
                device_explicit = true;
                i += 2;
            }
            "--profile" => {
                require_arg(&args[i], rem)?;
                if args[i + 1].is_empty() {
                    return Err(ExitError::new(
                        2,
                        "onix-ios theme: --profile cannot be empty",
                    ));
                }
                profile = args[i + 1].clone();
                i += 2;
            }
            "--dry-run" => {
                dry_run = true;
                i += 1;
            }
            "-h" | "--help" => {
                print_usage_stdout();
                return Ok(());
            }
            other if other.starts_with('-') => {
                return Err(ExitError::new(
                    2,
                    format!("onix-ios theme: unknown option: {other}"),
                ));
            }
            other => {
                if theme_mode.is_empty() {
                    theme_mode = other.to_string();
                    i += 1;
                } else {
                    return Err(ExitError::new(
                        2,
                        format!("onix-ios theme: unexpected extra argument: {other}"),
                    ));
                }
            }
        }
    }

    if !matches!(theme_mode.as_str(), "dark" | "light") {
        return Err(ExitError::new(
            2,
            format!("onix-ios theme: expected 'dark' or 'light' (got '{theme_mode}')"),
        ));
    }

    if !profile.is_empty() && !device_explicit {
        device = derive_profile_device(&profile);
    }
    let dev_slug = device.strip_prefix("device-a64-").unwrap_or(&device).to_string();
    let theme_cmd = vec![
        cfg.x86sim_cmd_bin(),
        "x86sim".to_string(),
        "--phone".to_string(),
        dev_slug.clone(),
        "ui".to_string(),
        "appearance".to_string(),
        theme_mode.clone(),
    ];

    if !dry_run {
        let mut cmd = Command::new(&theme_cmd[0]);
        cmd.args(&theme_cmd[1..]);
        run_child_to_stderr(cmd, "onix-ios theme")?;
    }

    let out = json!({
        "ok": true,
        "action": "theme",
        "dry_run": dry_run,
        "theme": theme_mode,
        "device": dev_slug,
        "command": theme_cmd,
    });
    print_json(&out);
    Ok(())
}

pub fn cmd_push(cfg: &EnvConfig, args: &[String]) -> Result<(), ExitError> {
    let mut bundle_id = String::new();
    let mut title = String::new();
    let mut body = String::new();
    let mut badge: Option<u64> = None;
    let mut sound = String::new();
    let mut device = "onix-ipad".to_string();
    let mut device_explicit = false;
    let mut profile = String::new();
    let mut dry_run = false;

    let mut i = 0;
    while i < args.len() {
        let rem = args.len() - i;
        match args[i].as_str() {
            "--app" | "--bundle-id" => {
                require_arg(&args[i], rem)?;
                bundle_id = args[i + 1].clone();
                i += 2;
            }
            "--title" => {
                require_arg(&args[i], rem)?;
                title = args[i + 1].clone();
                i += 2;
            }
            "--body" => {
                require_arg(&args[i], rem)?;
                body = args[i + 1].clone();
                i += 2;
            }
            "--badge" => {
                require_arg(&args[i], rem)?;
                badge = Some(validate_uint("--badge", &args[i + 1])?);
                i += 2;
            }
            "--sound" => {
                require_arg(&args[i], rem)?;
                sound = args[i + 1].clone();
                i += 2;
            }
            "--device" => {
                require_arg(&args[i], rem)?;
                device = args[i + 1].clone();
                device_explicit = true;
                i += 2;
            }
            "--profile" => {
                require_arg(&args[i], rem)?;
                if args[i + 1].is_empty() {
                    return Err(ExitError::new(
                        2,
                        "onix-ios push: --profile cannot be empty",
                    ));
                }
                profile = args[i + 1].clone();
                i += 2;
            }
            "--dry-run" => {
                dry_run = true;
                i += 1;
            }
            "-h" | "--help" => {
                print_usage_stdout();
                return Ok(());
            }
            other if other.starts_with('-') => {
                return Err(ExitError::new(
                    2,
                    format!("onix-ios push: unknown option: {other}"),
                ));
            }
            other => {
                if bundle_id.is_empty() {
                    bundle_id = other.to_string();
                    i += 1;
                } else {
                    return Err(ExitError::new(
                        2,
                        format!("onix-ios push: unexpected extra argument: {other}"),
                    ));
                }
            }
        }
    }

    if bundle_id.is_empty() {
        return Err(ExitError::new(2, "onix-ios push: <BUNDLE_ID> is required"));
    }
    if title.is_empty() && body.is_empty() {
        return Err(ExitError::new(
            2,
            "onix-ios push: at least one of --title or --body is required",
        ));
    }

    if !profile.is_empty() && !device_explicit {
        device = derive_profile_device(&profile);
    }
    let dev_slug = device.strip_prefix("device-a64-").unwrap_or(&device).to_string();

    let mut alert = Map::new();
    if !title.is_empty() {
        alert.insert("title".to_string(), Value::String(title));
    }
    if !body.is_empty() {
        alert.insert("body".to_string(), Value::String(body));
    }
    let mut aps = Map::new();
    aps.insert("alert".to_string(), Value::Object(alert));
    if let Some(b) = badge {
        aps.insert("badge".to_string(), json!(b));
    }
    if !sound.is_empty() {
        aps.insert("sound".to_string(), Value::String(sound));
    }
    let payload = json!({
        "Simulator Target Bundle": bundle_id,
        "aps": Value::Object(aps),
    });

    let push_cmd = vec![
        cfg.x86sim_cmd_bin(),
        "x86sim".to_string(),
        "--phone".to_string(),
        dev_slug.clone(),
        "push".to_string(),
        bundle_id.clone(),
        "-".to_string(),
    ];

    if !dry_run {
        let mut child = Command::new(&push_cmd[0])
            .args(&push_cmd[1..])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| ExitError::new(1, format!("onix-ios push: {e}")))?;
        if let Some(mut stdin) = child.stdin.take() {
            let line = format!("{payload}\n");
            let _ = stdin.write_all(line.as_bytes());
        }
        let output = child
            .wait_with_output()
            .map_err(|e| ExitError::new(1, format!("onix-ios push: {e}")))?;
        if !output.stdout.is_empty() {
            let _ = std::io::stderr().write_all(&output.stdout);
        }
        if !output.stderr.is_empty() {
            let _ = std::io::stderr().write_all(&output.stderr);
        }
        if !output.status.success() {
            return Err(ExitError::silent(output.status.code().unwrap_or(1)));
        }
    }

    let out = json!({
        "ok": true,
        "action": "push",
        "dry_run": dry_run,
        "device": dev_slug,
        "bundle_id": bundle_id,
        "payload": payload,
        "command": push_cmd,
    });
    print_json(&out);
    Ok(())
}

fn copy_png_to_wayland_clipboard(png_path: &str) -> bool {
    if env_nonempty("WAYLAND_DISPLAY").is_none() {
        return false;
    }
    if find_in_path("wl-copy").is_none() {
        return false;
    }
    let Ok(file) = fs::File::open(png_path) else {
        return false;
    };
    Command::new("wl-copy")
        .args(["--type", "image/png"])
        .stdin(Stdio::from(file))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

pub fn cmd_screenshot(args: &[String]) -> Result<(), ExitError> {
    let mut device = "onix-ipad".to_string();
    let mut device_explicit = false;
    let mut profile = String::new();
    let mut output = String::new();
    let mut clipboard = false;
    let mut trim_chrome = false;
    let mut crop = String::new();
    let mut rotate: u32 = 0;
    let mut ring_override = String::new();
    let mut dry_run = false;

    let mut i = 0;
    while i < args.len() {
        let rem = args.len() - i;
        match args[i].as_str() {
            "--device" => {
                require_arg(&args[i], rem)?;
                device = args[i + 1].clone();
                device_explicit = true;
                i += 2;
            }
            "--profile" => {
                require_arg(&args[i], rem)?;
                if args[i + 1].is_empty() {
                    return Err(ExitError::new(
                        2,
                        "onix-ios screenshot: --profile cannot be empty",
                    ));
                }
                profile = args[i + 1].clone();
                i += 2;
            }
            "--output" => {
                require_arg(&args[i], rem)?;
                output = args[i + 1].clone();
                i += 2;
            }
            "--clipboard" => {
                clipboard = true;
                i += 1;
            }
            "--trim-chrome" => {
                trim_chrome = true;
                i += 1;
            }
            "--crop" => {
                require_arg(&args[i], rem)?;
                validate_crop(&args[i + 1])?;
                crop = args[i + 1].clone();
                i += 2;
            }
            "--rotate" => {
                require_arg(&args[i], rem)?;
                rotate = validate_rotate(&args[i + 1])?;
                i += 2;
            }
            "--ring" => {
                require_arg(&args[i], rem)?;
                ring_override = args[i + 1].clone();
                i += 2;
            }
            "--dry-run" => {
                dry_run = true;
                i += 1;
            }
            "-h" | "--help" => {
                print_usage_stdout();
                return Ok(());
            }
            other => {
                return Err(ExitError::new(
                    2,
                    format!("onix-ios screenshot: unknown option: {other}"),
                ));
            }
        }
    }

    if !profile.is_empty() && !device_explicit {
        device = derive_profile_device(&profile);
    }

    let runtime_dir = resolve_runtime_dir();
    let dev_slug = device.strip_prefix("device-a64-").unwrap_or(&device).to_string();
    let ring_path = format!("{runtime_dir}/x86sim-a64-{dev_slug}-simfb.ring");
    let shm_ring = format!("/dev/shm/x86sim-a64-{dev_slug}-simfb.ring");
    let active_ring = if !ring_override.is_empty() {
        ring_override
    } else if is_nonempty_file(Path::new(&ring_path)) {
        ring_path
    } else if is_nonempty_file(Path::new(&shm_ring)) {
        shm_ring
    } else {
        ring_path
    };

    if output.is_empty() {
        let pic_dir = env_nonempty("XDG_PICTURES_DIR")
            .unwrap_or_else(|| format!("{}/Pictures", resolve_home_dir()));
        output = format!("{pic_dir}/onix-ios-{}.png", format_local_timestamp());
    }

    if dry_run {
        let out = json!({
            "ok": true,
            "action": "screenshot",
            "dry_run": true,
            "device": dev_slug,
            "ring_path": active_ring,
            "output": output,
            "clipboard": clipboard,
            "trim_chrome": trim_chrome,
            "crop": if crop.is_empty() { Value::Null } else { Value::String(crop) },
            "rotate": rotate,
        });
        print_json(&out);
        return Ok(());
    }

    if !is_nonempty_file(Path::new(&active_ring)) {
        return Err(ExitError::new(
            1,
            format!(
                "onix-ios screenshot: simfb SFBR ring not found or empty at {active_ring} (is {dev_slug} running?)"
            ),
        ));
    }

    let cap = capture_sfbr_screenshot(
        Path::new(&active_ring),
        Path::new(&output),
        trim_chrome,
        if crop.is_empty() { None } else { Some(&crop) },
        rotate,
    )
    .map_err(|e| ExitError::new(1, format!("onix-ios screenshot: {e}")))?;

    let copied_clipboard = if clipboard {
        copy_png_to_wayland_clipboard(&output)
    } else {
        false
    };

    let out = json!({
        "ok": true,
        "action": "screenshot",
        "dry_run": false,
        "device": dev_slug,
        "ring_path": active_ring,
        "output": output,
        "width": cap.width,
        "height": cap.height,
        "seq": cap.seq,
        "clipboard": clipboard,
        "copied_clipboard": copied_clipboard,
        "trim_chrome": trim_chrome,
        "crop": if crop.is_empty() { Value::Null } else { Value::String(crop) },
        "rotate": rotate,
    });
    print_json(&out);
    Ok(())
}

pub fn cmd_handle_screenshot(args: &[String]) -> Result<(), ExitError> {
    let mut clipboard = false;
    let mut output_dir = env_nonempty("XDG_PICTURES_DIR")
        .unwrap_or_else(|| format!("{}/Pictures", resolve_home_dir()));
    let mut dry_run = false;
    let mut src_path = String::new();

    let mut i = 0;
    while i < args.len() {
        let rem = args.len() - i;
        match args[i].as_str() {
            "--clipboard" => {
                clipboard = true;
                i += 1;
            }
            "--output-dir" => {
                require_arg(&args[i], rem)?;
                output_dir = args[i + 1].clone();
                i += 2;
            }
            "--dry-run" => {
                dry_run = true;
                i += 1;
            }
            "--" => {
                i += 1;
                if i < args.len() {
                    src_path = args[i].clone();
                    i += 1;
                }
            }
            "-h" | "--help" => {
                print_usage_stdout();
                return Ok(());
            }
            other if other.starts_with('-') => {
                return Err(ExitError::new(
                    2,
                    format!("onix-ios handle-screenshot: unknown option: {other}"),
                ));
            }
            other => {
                if src_path.is_empty() {
                    src_path = other.to_string();
                    i += 1;
                } else {
                    return Err(ExitError::new(
                        2,
                        format!("onix-ios handle-screenshot: unexpected extra argument: {other}"),
                    ));
                }
            }
        }
    }

    if src_path.is_empty() {
        return Err(ExitError::new(
            2,
            "onix-ios handle-screenshot: <PNG_PATH> is required",
        ));
    }
    if !dry_run && !Path::new(&src_path).is_file() {
        return Err(ExitError::new(
            1,
            format!("onix-ios handle-screenshot: file not found: {src_path}"),
        ));
    }

    let ts = format_local_timestamp();
    let mut dest_file = format!("{output_dir}/onix-ios-{ts}.png");
    if Path::new(&dest_file).exists() {
        dest_file = format!("{output_dir}/onix-ios-{ts}-{}.png", std::process::id());
    }

    let mut copied_clipboard = false;
    if !dry_run {
        fs::create_dir_all(&output_dir)
            .map_err(|e| ExitError::new(1, format!("onix-ios handle-screenshot: mkdir: {e}")))?;
        fs::copy(&src_path, &dest_file)
            .map_err(|e| ExitError::new(1, format!("onix-ios handle-screenshot: copy: {e}")))?;
        let _ = fs::set_permissions(&dest_file, fs::Permissions::from_mode(0o644));
        if clipboard {
            copied_clipboard = copy_png_to_wayland_clipboard(&dest_file);
        }
        if (env_nonempty("WAYLAND_DISPLAY").is_some() || env_nonempty("DISPLAY").is_some())
            && find_in_path("notify-send").is_some()
        {
            let _ = Command::new("notify-send")
                .args(["onix-ios", &format!("Screenshot saved: {dest_file}")])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }

    let out = json!({
        "ok": true,
        "action": "handle-screenshot",
        "dry_run": dry_run,
        "source": src_path,
        "output": dest_file,
        "output_dir": output_dir,
        "clipboard": clipboard,
        "copied_clipboard": copied_clipboard,
    });
    print_json(&out);
    Ok(())
}
