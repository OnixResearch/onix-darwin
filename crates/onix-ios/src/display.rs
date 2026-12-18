// SPDX-License-Identifier: Apache-2.0

//! Display control delegation, foldable hinge actions (`fold`/`unfold`/`hinge`),
//! and secondary display (`display-out`) management for `onix-ios`.

use std::fs;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Command;

use plist::{Dictionary, Value as PlistValue};
use serde_json::{json, Map, Number, Value};

use crate::common::{
    derive_profile_device, print_json, print_usage_stdout, require_arg,
    resolve_simhid_sock_for_device, send_simhid_lines, validate_uint, ExitError,
};
use crate::config::{
    env_nonempty, is_readable_file, is_socket_or_symlink, is_unix_socket, resolve_data_root,
    resolve_runtime_dir, resolve_tool_bin, EnvConfig,
};

pub fn cmd_display(cfg: &EnvConfig, args: &[String]) -> Result<(), ExitError> {
    let Some(bin) = resolve_tool_bin(&cfg.display_ctl_bin, "onix-ios-display-ctl") else {
        return Err(ExitError::new(
            1,
            "onix-ios display: onix-ios-display-ctl is not available in this build or on PATH",
        ));
    };
    let err = Command::new(&bin).args(args).exec();
    Err(ExitError::new(1, format!("onix-ios display: exec {bin}: {err}")))
}

fn parse_hinge_degrees(raw: &str) -> Result<(Value, String), ExitError> {
    let v: f64 = raw.trim().parse().map_err(|_| {
        ExitError::new(
            2,
            format!("onix-ios hinge: invalid degree value '{raw}' (expected number in [0, 180])"),
        )
    })?;
    if !v.is_finite() || !(0.0..=180.0).contains(&v) {
        return Err(ExitError::new(
            2,
            format!("onix-ios hinge: invalid degree value '{raw}' (expected number in [0, 180])"),
        ));
    }
    if (v - v.round()).abs() < 1e-6 {
        let iv = v.round() as i64;
        Ok((Value::Number(Number::from(iv)), iv.to_string()))
    } else {
        let rounded = (v * 100.0).round() / 100.0;
        let num = Number::from_f64(rounded).ok_or_else(|| {
            ExitError::new(
                2,
                format!("onix-ios hinge: invalid degree value '{raw}' (expected number in [0, 180])"),
            )
        })?;
        let text = serde_json::to_string(&rounded).unwrap_or_else(|_| rounded.to_string());
        Ok((Value::Number(num), text))
    }
}

pub fn cmd_hinge_action(action: &str, args: &[String]) -> Result<(), ExitError> {
    let mut device = "onix-duo".to_string();
    let mut device_explicit = false;
    let mut profile = String::new();
    let mut dry_run = false;
    let mut deg = String::new();
    let mut ms = String::new();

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
                        format!("onix-ios {action}: --profile cannot be empty"),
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
                    format!("onix-ios {action}: unknown option: {other}"),
                ));
            }
            other => {
                if action == "hinge" && deg.is_empty() {
                    deg = other.to_string();
                    i += 1;
                } else if action == "hinge" && ms.is_empty() {
                    ms = other.to_string();
                    i += 1;
                } else {
                    return Err(ExitError::new(
                        2,
                        format!("onix-ios {action}: unexpected extra argument: {other}"),
                    ));
                }
            }
        }
    }

    if !profile.is_empty() && !device_explicit {
        device = derive_profile_device(&profile);
    }

    let (hid_cmd, deg_json, ms_json) = match action {
        "fold" => ("fold".to_string(), json!(0), Value::Null),
        "unfold" => ("unfold".to_string(), json!(180), Value::Null),
        "hinge" => {
            if deg.is_empty() {
                return Err(ExitError::new(
                    2,
                    "onix-ios hinge: requires <DEG> in [0, 180]",
                ));
            }
            let (deg_val, deg_str) = parse_hinge_degrees(&deg)?;
            if !ms.is_empty() {
                let ms_u = validate_uint("duration_ms", &ms)?;
                (format!("hinge {deg_str} {ms_u}"), deg_val, json!(ms_u))
            } else {
                (format!("hinge {deg_str}"), deg_val, Value::Null)
            }
        }
        _ => {
            return Err(ExitError::new(
                2,
                format!("onix-ios: unknown hinge action '{action}'"),
            ));
        }
    };

    let data_root = resolve_data_root();
    let dev_slug = device.strip_prefix("device-a64-").unwrap_or(&device).to_string();
    let hid_sock = resolve_simhid_sock_for_device(&data_root, &dev_slug);

    if !dry_run {
        if !is_socket_or_symlink(Path::new(&hid_sock)) {
            return Err(ExitError::new(
                1,
                format!("onix-ios {action}: simhid socket not found at {hid_sock} (is {dev_slug} running?)"),
            ));
        }
        send_simhid_lines(&hid_sock, &[&hid_cmd])
            .map_err(|e| ExitError::new(1, format!("onix-ios {action}: {e}")))?;
    }

    let out = json!({
        "ok": true,
        "action": action,
        "dry_run": dry_run,
        "device": dev_slug,
        "degrees": deg_json,
        "duration_ms": ms_json,
        "hid_sock": hid_sock,
        "command": hid_cmd,
    });
    print_json(&out);
    Ok(())
}

fn parse_size_wxh(size_s: &str) -> Result<(i64, i64), ExitError> {
    let sep = size_s.find(['x', 'X']).ok_or_else(|| {
        ExitError::new(
            2,
            format!("onix-ios display-out: invalid --size '{size_s}' (expected WxH, e.g. 2560x1440)"),
        )
    })?;
    let w_str = &size_s[..sep];
    let h_str = &size_s[sep + 1..];
    if w_str.is_empty()
        || h_str.is_empty()
        || !w_str.bytes().all(|b| b.is_ascii_digit())
        || !h_str.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(ExitError::new(
            2,
            format!("onix-ios display-out: invalid --size '{size_s}' (expected WxH, e.g. 2560x1440)"),
        ));
    }
    let w: i64 = w_str.parse().unwrap_or(0);
    let h: i64 = h_str.parse().unwrap_or(0);
    Ok((w, h))
}

fn plist_to_json(v: &PlistValue) -> Value {
    match v {
        PlistValue::Array(arr) => Value::Array(arr.iter().map(plist_to_json).collect()),
        PlistValue::Dictionary(dict) => {
            let mut map = Map::new();
            for (k, val) in dict {
                map.insert(k.clone(), plist_to_json(val));
            }
            Value::Object(map)
        }
        PlistValue::Boolean(b) => Value::Bool(*b),
        PlistValue::Data(bytes) => Value::String(base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            bytes,
        )),
        PlistValue::Date(d) => Value::String(d.to_xml_format()),
        PlistValue::Real(r) => Number::from_f64(*r).map_or(Value::Null, Value::Number),
        PlistValue::Integer(i) => {
            if let Some(s) = i.as_signed() {
                Value::Number(Number::from(s))
            } else if let Some(u) = i.as_unsigned() {
                Value::Number(Number::from(u))
            } else {
                Value::Null
            }
        }
        PlistValue::String(s) => Value::String(s.clone()),
        PlistValue::Uid(u) => Value::Number(Number::from(u.get())),
        _ => Value::Null,
    }
}

fn plist_screen_id(v: &PlistValue) -> Option<i64> {
    let dict = v.as_dictionary()?;
    let sid = dict.get("screenID")?;
    if let Some(i) = sid.as_signed_integer() {
        Some(i)
    } else if let Some(u) = sid.as_unsigned_integer() {
        i64::try_from(u).ok()
    } else if let Some(f) = sid.as_real() {
        Some(f as i64)
    } else if let Some(s) = sid.as_string() {
        s.parse::<i64>().ok()
    } else {
        None
    }
}

fn write_plist_xml_atomic(cap_path: &str, data: &Dictionary) -> Result<(), ExitError> {
    let path = Path::new(cap_path);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| ExitError::new(1, format!("onix-ios display-out: mkdir: {e}")))?;
    }
    let tmp = format!("{cap_path}.tmp.{}", std::process::id());
    PlistValue::Dictionary(data.clone())
        .to_file_xml(&tmp)
        .map_err(|e| ExitError::new(1, format!("onix-ios display-out: write plist: {e}")))?;
    fs::rename(&tmp, path)
        .map_err(|e| ExitError::new(1, format!("onix-ios display-out: rename plist: {e}")))?;
    Ok(())
}

pub fn cmd_display_out(cfg: &EnvConfig, args: &[String]) -> Result<(), ExitError> {
    let mut idx = 0usize;
    let mut subcmd = "status".to_string();
    if let Some(first) = args.first() {
        match first.as_str() {
            "enable" | "disable" | "open" | "status" => {
                subcmd = first.clone();
                idx = 1;
            }
            "-h" | "--help" => {
                print_usage_stdout();
                return Ok(());
            }
            s if s.starts_with('-') => {}
            other => {
                return Err(ExitError::new(
                    2,
                    format!(
                        "onix-ios display-out: unknown subcommand '{other}' (expected enable, disable, open, or status)"
                    ),
                ));
            }
        }
    }

    let mut device = "onix-ipad".to_string();
    let mut device_explicit = false;
    let mut profile = String::new();
    let mut size = "2560x1440".to_string();
    let mut scale_str = "2".to_string();
    let mut mode = "external".to_string();
    let mut display_id: i64 = 2;
    let mut wayland_native = false;
    let mut title = String::new();
    let mut cap_override = String::new();
    let mut dry_run = false;

    while idx < args.len() {
        let rem = args.len() - idx;
        match args[idx].as_str() {
            "--device" => {
                require_arg(&args[idx], rem)?;
                device = args[idx + 1].clone();
                device_explicit = true;
                idx += 2;
            }
            "--profile" => {
                require_arg(&args[idx], rem)?;
                if args[idx + 1].is_empty() {
                    return Err(ExitError::new(
                        2,
                        "onix-ios display-out: --profile cannot be empty",
                    ));
                }
                profile = args[idx + 1].clone();
                idx += 2;
            }
            "--size" => {
                require_arg(&args[idx], rem)?;
                let _ = parse_size_wxh(&args[idx + 1])?;
                size = args[idx + 1].clone();
                idx += 2;
            }
            "--scale" => {
                require_arg(&args[idx], rem)?;
                scale_str = args[idx + 1].clone();
                idx += 2;
            }
            "--mode" => {
                require_arg(&args[idx], rem)?;
                match args[idx + 1].as_str() {
                    "integrated" | "external" => mode = args[idx + 1].clone(),
                    bad => {
                        return Err(ExitError::new(
                            2,
                            format!("onix-ios display-out: invalid --mode '{bad}' (expected integrated or external)"),
                        ));
                    }
                }
                idx += 2;
            }
            "--display-id" => {
                require_arg(&args[idx], rem)?;
                let v = validate_uint("--display-id", &args[idx + 1])?;
                if !(2..=4).contains(&v) {
                    return Err(ExitError::new(
                        2,
                        format!(
                            "onix-ios display-out: --display-id must be between 2 and 4 (got '{}')",
                            args[idx + 1]
                        ),
                    ));
                }
                display_id = v as i64;
                idx += 2;
            }
            "--wayland-native" => {
                wayland_native = true;
                idx += 1;
            }
            "--title" => {
                require_arg(&args[idx], rem)?;
                title = args[idx + 1].clone();
                idx += 2;
            }
            "--capabilities" => {
                require_arg(&args[idx], rem)?;
                cap_override = args[idx + 1].clone();
                idx += 2;
            }
            "--dry-run" => {
                dry_run = true;
                idx += 1;
            }
            "-h" | "--help" => {
                print_usage_stdout();
                return Ok(());
            }
            other => {
                return Err(ExitError::new(
                    2,
                    format!("onix-ios display-out: unknown option: {other}"),
                ));
            }
        }
    }

    if !profile.is_empty() && !device_explicit {
        device = derive_profile_device(&profile);
    }

    let data_root = resolve_data_root();
    let runtime_dir = resolve_runtime_dir();
    let dev_slug = device.strip_prefix("device-a64-").unwrap_or(&device).to_string();
    let dev_dir = format!("{data_root}/var/device-a64-{dev_slug}");
    let hid_sock = resolve_simhid_sock_for_device(&data_root, &dev_slug);

    let cap_path = if !cap_override.is_empty() {
        cap_override
    } else if let Some(env_cap) = env_nonempty("SIMULATOR_CAPABILITIES") {
        env_cap
    } else {
        let nested = format!("{dev_dir}/data/Library/CoreSimulator/capabilities.plist");
        if Path::new(&nested).is_file() {
            nested
        } else {
            format!("{dev_dir}/capabilities.plist")
        }
    };

    let mut ring_path = format!("{runtime_dir}/x86sim-a64-{dev_slug}-simfb-{display_id}.ring");
    let shm_ring = format!("/dev/shm/x86sim-a64-{dev_slug}-simfb-{display_id}.ring");
    if is_readable_file(Path::new(&shm_ring)) && !is_readable_file(Path::new(&ring_path)) {
        ring_path = shm_ring;
    }

    if subcmd == "open" {
        let mut client_bin = None;
        let mut client_name = "onix-ios-window";
        if wayland_native {
            client_bin = resolve_tool_bin(&cfg.window_wl_bin, "onix-ios-window-wl");
            client_name = "onix-ios-window-wl";
        }
        if client_bin.is_none() {
            client_bin = resolve_tool_bin(&cfg.window_bin, "onix-ios-window");
            client_name = "onix-ios-window";
        }
        if title.is_empty() {
            title = format!("iOS Display {display_id} ({dev_slug})");
        }

        let mut ctl_sock = String::new();
        if wayland_native {
            if let Some(env_ctl) = env_nonempty("ONIX_IOS_DISPLAY_CTL_SOCK") {
                ctl_sock = env_ctl;
            } else {
                let cands = [
                    format!("{runtime_dir}/x86sim-a64-{dev_slug}-simfb-ctrl.sock"),
                    format!("{dev_dir}/data/simfb-ctrl.sock"),
                    format!("{runtime_dir}/onix-ios-display-ctl-{dev_slug}.sock"),
                    format!("{runtime_dir}/onix-ios-display-ctl.sock"),
                ];
                for cand in &cands {
                    if is_unix_socket(Path::new(cand)) {
                        ctl_sock = cand.clone();
                        break;
                    }
                }
            }
        }

        let bin_str = client_bin
            .clone()
            .unwrap_or_else(|| client_name.to_string());
        let mut win_cmd = vec![
            bin_str,
            "--sfbr-ring".to_string(),
            ring_path.clone(),
            "--display-id".to_string(),
            display_id.to_string(),
            "--title".to_string(),
            title.clone(),
        ];
        if is_socket_or_symlink(Path::new(&hid_sock)) || dry_run {
            win_cmd.push("--hid-sock".to_string());
            win_cmd.push(hid_sock.clone());
        }
        if !ctl_sock.is_empty() {
            win_cmd.push("--display-ctl-sock".to_string());
            win_cmd.push(ctl_sock.clone());
        }

        if dry_run {
            let out = json!({
                "ok": true,
                "action": "display-out",
                "subcommand": "open",
                "dry_run": true,
                "device": dev_slug,
                "display_id": display_id,
                "ring_path": ring_path,
                "hid_sock": hid_sock,
                "display_ctl_sock": if ctl_sock.is_empty() { Value::Null } else { Value::String(ctl_sock) },
                "simhid_prefix": format!("@{display_id} "),
                "wayland_native": wayland_native,
                "window_client": client_name,
                "title": title,
                "command": win_cmd,
            });
            print_json(&out);
            return Ok(());
        }

        let Some(real_bin) = client_bin else {
            return Err(ExitError::new(
                1,
                format!(
                    "onix-ios display-out open: window client ({client_name}) is not available in this build or on PATH"
                ),
            ));
        };
        let err = Command::new(&real_bin).args(&win_cmd[1..]).exec();
        return Err(ExitError::new(
            1,
            format!("onix-ios display-out open: exec {real_bin}: {err}"),
        ));
    }

    let (width, height) = parse_size_wxh(&size)?;
    let scale: f64 = scale_str.trim().parse().map_err(|_| {
        ExitError::new(
            2,
            format!("onix-ios display-out: invalid scale '{scale_str}'"),
        )
    })?;
    if width <= 0 || height <= 0 || !scale.is_finite() || scale <= 0.0 || scale > 4.0 {
        return Err(ExitError::new(
            2,
            "onix-ios display-out: width/height must be > 0 and scale in (0, 4]",
        ));
    }

    let cap_exists = Path::new(&cap_path).is_file();
    let mut plist_data = Dictionary::new();
    if cap_exists {
        let loaded = PlistValue::from_file(&cap_path).map_err(|e| {
            ExitError::new(
                1,
                format!("onix-ios display-out: failed to load {cap_path}: {e}"),
            )
        })?;
        if let Some(d) = loaded.into_dictionary() {
            plist_data = d;
        }
    }

    let displays: Vec<PlistValue> = plist_data
        .get("Displays")
        .and_then(PlistValue::as_array)
        .cloned()
        .unwrap_or_default();

    if subcmd == "status" {
        let matched = displays
            .iter()
            .find(|d| plist_screen_id(d) == Some(display_id));
        let enabled = matched
            .and_then(PlistValue::as_dictionary)
            .map(|d| {
                d.get("enabled")
                    .and_then(PlistValue::as_boolean)
                    .unwrap_or(true)
            })
            .unwrap_or(false);
        let disp_cfg = matched.map(plist_to_json).unwrap_or(Value::Null);
        let out = json!({
            "ok": true,
            "action": "display-out",
            "subcommand": "status",
            "device": dev_slug,
            "display_id": display_id,
            "capabilities_plist": cap_path,
            "capabilities_exists": cap_exists,
            "enabled": enabled,
            "display_config": disp_cfg,
            "ring_path": ring_path,
            "ring_exists": Path::new(&ring_path).exists(),
            "hid_sock": hid_sock,
            "simhid_prefix": format!("@{display_id} "),
        });
        print_json(&out);
        return Ok(());
    }

    if subcmd == "enable" {
        let display_name = if mode == "external" {
            format!("external-{}", display_id - 2)
        } else {
            format!("LCD-{}", display_id - 1)
        };
        let display_class = if mode == "external" { "TVOut" } else { "LCD" };

        let mut entry = Dictionary::new();
        entry.insert("screenID".to_string(), PlistValue::Integer(display_id.into()));
        entry.insert("name".to_string(), PlistValue::String(display_name.clone()));
        entry.insert(
            "displayClass".to_string(),
            PlistValue::String(display_class.to_string()),
        );
        entry.insert("mode".to_string(), PlistValue::String(mode.clone()));
        entry.insert("width".to_string(), PlistValue::Integer(width.into()));
        entry.insert("height".to_string(), PlistValue::Integer(height.into()));
        entry.insert("scale".to_string(), PlistValue::Real(scale));
        entry.insert("enabled".to_string(), PlistValue::Boolean(true));

        let entry_json = plist_to_json(&PlistValue::Dictionary(entry.clone()));

        if !dry_run {
            let mut new_displays: Vec<PlistValue> = displays
                .into_iter()
                .filter(|d| plist_screen_id(d) != Some(display_id))
                .collect();
            new_displays.push(PlistValue::Dictionary(entry));
            plist_data.insert("Displays".to_string(), PlistValue::Array(new_displays));

            if let Some(PlistValue::Dictionary(caps_obj)) = plist_data.get_mut("capabilities")
                && let Some(PlistValue::Array(caps_disps)) = caps_obj.get_mut("displays")
            {
                    let simfb_disp_type = if mode == "external" {
                        "tvOut"
                    } else {
                        "integrated"
                    };
                    let mut simfb_entry = Dictionary::new();
                    simfb_entry
                        .insert("screenID".to_string(), PlistValue::Integer(display_id.into()));
                    simfb_entry.insert(
                        "displayName".to_string(),
                        PlistValue::String(display_name.clone()),
                    );
                    simfb_entry.insert(
                        "deviceName".to_string(),
                        PlistValue::String(format!("external-{}", (display_id - 2).max(0))),
                    );
                    simfb_entry.insert(
                        "displayType".to_string(),
                        PlistValue::String(simfb_disp_type.to_string()),
                    );
                    simfb_entry.insert("width".to_string(), PlistValue::Integer(width.into()));
                    simfb_entry.insert("height".to_string(), PlistValue::Integer(height.into()));
                    let scale_val = if scale.fract() == 0.0 {
                        PlistValue::Integer((scale as i64).into())
                    } else {
                        PlistValue::Real(scale)
                    };
                    simfb_entry.insert("scale".to_string(), scale_val);
                    simfb_entry.insert(
                        "hasDigitizer".to_string(),
                        PlistValue::Boolean(mode != "external"),
                    );
                    simfb_entry.insert("powerState".to_string(), PlistValue::Integer(1.into()));
                    simfb_entry.insert("refreshRate".to_string(), PlistValue::Integer(60.into()));
                    simfb_entry.insert(
                        "colorspace".to_string(),
                        PlistValue::String("sRGB".to_string()),
                    );

                caps_disps.retain(|d| plist_screen_id(d) != Some(display_id));
                caps_disps.push(PlistValue::Dictionary(simfb_entry));
            }
            write_plist_xml_atomic(&cap_path, &plist_data)?;
        }

        let out = json!({
            "ok": true,
            "action": "display-out",
            "subcommand": "enable",
            "dry_run": dry_run,
            "device": dev_slug,
            "display_id": display_id,
            "mode": mode,
            "width": width,
            "height": height,
            "scale": scale,
            "capabilities_plist": cap_path,
            "ring_path": ring_path,
            "simhid_prefix": format!("@{display_id} "),
            "display_config": entry_json,
        });
        print_json(&out);
        return Ok(());
    }

    if subcmd == "disable" {
        let before_len = displays.len();
        let remaining: Vec<PlistValue> = displays
            .into_iter()
            .filter(|d| plist_screen_id(d) != Some(display_id))
            .collect();
        let mut removed = remaining.len() != before_len;

        if let Some(PlistValue::Dictionary(caps_obj)) = plist_data.get_mut("capabilities")
            && let Some(PlistValue::Array(caps_disps)) = caps_obj.get_mut("displays")
        {
            let c_before = caps_disps.len();
            if !dry_run {
                caps_disps.retain(|d| plist_screen_id(d) != Some(display_id));
                if caps_disps.len() != c_before {
                    removed = true;
                }
            } else if caps_disps
                .iter()
                .any(|d| plist_screen_id(d) == Some(display_id))
            {
                removed = true;
            }
        }
        if !dry_run && cap_exists {
            plist_data.insert("Displays".to_string(), PlistValue::Array(remaining));
            write_plist_xml_atomic(&cap_path, &plist_data)?;
        }

        let out = json!({
            "ok": true,
            "action": "display-out",
            "subcommand": "disable",
            "dry_run": dry_run,
            "device": dev_slug,
            "display_id": display_id,
            "removed": removed,
            "capabilities_plist": cap_path,
        });
        print_json(&out);
        return Ok(());
    }

    Ok(())
}
