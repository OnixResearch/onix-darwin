// SPDX-License-Identifier: Apache-2.0

//! Hardware discovery (`probe-hardware`) and PipeWire/WirePlumber env generation (`pipewire-env`).

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::util::{
    access_mode, default_runtime_dir, expand_and_abs, is_unix_socket, read_text_file, sanitize_id,
    sanitize_prop_value, shell_quote,
};
use crate::{PIPEWIRE_ENV_SCHEMA, PROBE_SCHEMA};

const BTN_JOYSTICK: usize = 288;
const BTN_GAMEPAD: usize = 304;

const GAMEPAD_NAME_HINTS: &[&str] = &[
    "gamepad",
    "controller",
    "joystick",
    "xbox",
    "dualsense",
    "dualshock",
    "pro controller",
    "joy-con",
    "8bitdo",
    "steam deck",
    "stadia",
    "logitech f310",
    "logitech f710",
];

#[must_use]
pub fn has_capability_bit(cap_hex: Option<&str>, bit: usize) -> bool {
    let Some(hex) = cap_hex else {
        return false;
    };
    let tokens: Vec<&str> = hex.split_whitespace().collect();
    if tokens.is_empty() {
        return false;
    }
    let bits_per_word = std::mem::size_of::<libc::c_ulong>() * 8;
    let word_from_lsb = bit / bits_per_word;
    let bit_in_word = bit % bits_per_word;
    if word_from_lsb >= tokens.len() {
        return false;
    }
    let idx = tokens.len() - 1 - word_from_lsb;
    let Ok(word_val) = u128::from_str_radix(tokens[idx], 16) else {
        return false;
    };
    (word_val & (1u128 << bit_in_word)) != 0
}

fn is_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn is_gamepad_device(name: &str, key_caps: Option<&str>, sys_dev_dir: &Path) -> bool {
    if has_capability_bit(key_caps, BTN_GAMEPAD) || has_capability_bit(key_caps, BTN_JOYSTICK) {
        return true;
    }
    if let Ok(entries) = fs::read_dir(sys_dev_dir) {
        for entry in entries.flatten() {
            let fname = entry.file_name();
            let s = fname.to_string_lossy();
            if let Some(rest) = s.strip_prefix("js")
                && is_digits(rest)
            {
                return true;
            }
        }
    }
    let low = name.to_ascii_lowercase();
    GAMEPAD_NAME_HINTS.iter().any(|hint| low.contains(hint))
}

#[must_use]
pub fn discover_input_devices(dev_dir: &Path, sys_dir: &Path) -> Vec<Value> {
    let dev_input_dir = dev_dir.join("input");
    let sys_input_dir = sys_dir.join("class").join("input");

    let mut event_map: BTreeMap<u64, String> = BTreeMap::new();
    for base in [&dev_input_dir, &sys_input_dir] {
        if let Ok(entries) = fs::read_dir(base) {
            for entry in entries.flatten() {
                let fname = entry.file_name();
                let s = fname.to_string_lossy();
                if let Some(rest) = s.strip_prefix("event")
                    && is_digits(rest)
                    && let Ok(idx) = rest.parse::<u64>()
                {
                    event_map.insert(idx, s.into_owned());
                }
            }
        }
    }

    let mut devices = Vec::with_capacity(event_map.len());
    for ev in event_map.into_values() {
        let dev_path = dev_input_dir.join(&ev);
        let sys_dev_dir = sys_input_dir.join(&ev).join("device");
        let name = read_text_file(&sys_dev_dir.join("name"))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| ev.clone());
        let vendor = read_text_file(&sys_dev_dir.join("id").join("vendor"));
        let product = read_text_file(&sys_dev_dir.join("id").join("product"));
        let key_caps = read_text_file(&sys_dev_dir.join("capabilities").join("key"));
        let abs_caps = read_text_file(&sys_dev_dir.join("capabilities").join("abs"));
        let exists = dev_path.exists();
        let readable = exists && access_mode(&dev_path, libc::R_OK);
        let is_gp = is_gamepad_device(&name, key_caps.as_deref(), &sys_dev_dir);

        let mut obj = Map::new();
        obj.insert("event".to_string(), Value::String(ev));
        obj.insert(
            "device".to_string(),
            Value::String(dev_path.to_string_lossy().into_owned()),
        );
        obj.insert("name".to_string(), Value::String(name));
        obj.insert("is_gamepad".to_string(), Value::Bool(is_gp));
        obj.insert("exists".to_string(), Value::Bool(exists));
        obj.insert("readable".to_string(), Value::Bool(readable));
        if let Some(v) = vendor {
            obj.insert("vendor".to_string(), Value::String(v));
        }
        if let Some(p) = product {
            obj.insert("product".to_string(), Value::String(p));
        }
        if let Some(abs) = abs_caps {
            let has_abs = !abs.is_empty() && abs.chars().any(|c| c != '0' && c != ' ');
            obj.insert("has_abs".to_string(), Value::Bool(has_abs));
        }
        devices.push(Value::Object(obj));
    }
    devices
}

#[must_use]
pub fn discover_cameras(dev_dir: &Path, sys_dir: &Path) -> Vec<Value> {
    let mut video_map: BTreeMap<u64, String> = BTreeMap::new();
    if let Ok(entries) = fs::read_dir(dev_dir) {
        for entry in entries.flatten() {
            let fname = entry.file_name();
            let s = fname.to_string_lossy();
            if let Some(rest) = s.strip_prefix("video")
                && is_digits(rest)
                && let Ok(idx) = rest.parse::<u64>()
            {
                video_map.insert(idx, s.into_owned());
            }
        }
    }

    let mut cameras = Vec::with_capacity(video_map.len());
    for (idx, vname) in video_map {
        let dev_path = dev_dir.join(&vname);
        let sys_name = read_text_file(
            &sys_dir
                .join("class")
                .join("video4linux")
                .join(&vname)
                .join("name"),
        )
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| vname.clone());
        cameras.push(json!({
            "device": dev_path.to_string_lossy(),
            "index": idx,
            "name": sys_name,
            "readable": access_mode(&dev_path, libc::R_OK),
            "writable": access_mode(&dev_path, libc::W_OK),
        }));
    }
    cameras
}

#[must_use]
pub fn probe_audio(runtime_dir: Option<&str>) -> Value {
    let rt: PathBuf = runtime_dir
        .map(expand_and_abs)
        .unwrap_or_else(default_runtime_dir);

    let pw_env_dir = env::var("PIPEWIRE_RUNTIME_DIR")
        .unwrap_or_default()
        .trim()
        .to_string();
    let mut pw_candidates: Vec<PathBuf> = Vec::new();
    if runtime_dir.is_some() {
        pw_candidates.push(rt.join("pipewire-0"));
    } else {
        if !pw_env_dir.is_empty() {
            pw_candidates.push(expand_and_abs(&pw_env_dir).join("pipewire-0"));
        }
        pw_candidates.push(rt.join("pipewire-0"));
    }

    let mut pw_socket = pw_candidates[0].clone();
    let mut pw_available = false;
    for cand in &pw_candidates {
        if is_unix_socket(cand) {
            pw_socket = cand.clone();
            pw_available = true;
            break;
        }
    }

    let pulse_env = env::var("PULSE_SERVER")
        .unwrap_or_default()
        .trim()
        .to_string();
    let mut pulse_candidates: Vec<PathBuf> = Vec::new();
    if runtime_dir.is_none()
        && let Some(stripped) = pulse_env.strip_prefix("unix:")
    {
        pulse_candidates.push(expand_and_abs(stripped));
    }
    pulse_candidates.push(rt.join("pulse").join("native"));

    let mut pulse_socket = pulse_candidates[0].clone();
    let mut pulse_available = false;
    for cand in &pulse_candidates {
        if is_unix_socket(cand) {
            pulse_socket = cand.clone();
            pulse_available = true;
            break;
        }
    }

    let backend = if pw_available {
        "pipewire"
    } else if pulse_available {
        "pulseaudio"
    } else {
        "none"
    };

    json!({
        "runtime_dir": rt.to_string_lossy(),
        "pipewire_socket": pw_socket.to_string_lossy(),
        "pipewire_available": pw_available,
        "pulse_socket": pulse_socket.to_string_lossy(),
        "pulse_available": pulse_available,
        "backend": backend,
        "pipewire_runtime_dir_env": if pw_env_dir.is_empty() { Value::Null } else { Value::String(pw_env_dir) },
        "pulse_server_env": if pulse_env.is_empty() { Value::Null } else { Value::String(pulse_env) },
    })
}

pub struct ProbeHardwareArgs {
    pub runtime_dir: Option<String>,
    pub dev_dir: String,
    pub sys_dir: String,
}

pub fn cmd_probe_hardware(args: &ProbeHardwareArgs) -> i32 {
    let audio = probe_audio(args.runtime_dir.as_deref());
    let dev_dir = Path::new(&args.dev_dir);
    let sys_dir = Path::new(&args.sys_dir);
    let cameras = discover_cameras(dev_dir, sys_dir);
    let all_input = discover_input_devices(dev_dir, sys_dir);
    let input_total = all_input.len();
    let gamepads: Vec<Value> = all_input
        .into_iter()
        .filter(|d| d.get("is_gamepad").and_then(Value::as_bool).unwrap_or(false))
        .collect();

    let result = json!({
        "ok": true,
        "schema": PROBE_SCHEMA,
        "audio": audio,
        "cameras": cameras,
        "gamepads": gamepads,
        "input_devices_total": input_total,
    });
    println!(
        "{}",
        serde_json::to_string_pretty(&result).expect("serializable JSON")
    );
    0
}

#[must_use]
pub fn build_pipewire_env(
    bundle_id: &str,
    app_name: &str,
    media_role: &str,
    device_label: &str,
) -> Value {
    let safe_bundle = sanitize_id(bundle_id);
    let display_name = format!("{} ({device_label})", app_name.trim());
    let icon_name = format!("onix-ios-{safe_bundle}");
    let role = {
        let t = media_role.trim();
        if t.is_empty() { "production" } else { t }
    };

    let esc_display = sanitize_prop_value(&display_name);
    let esc_icon = sanitize_prop_value(&icon_name);
    let esc_bundle = sanitize_prop_value(&safe_bundle);
    let esc_role = sanitize_prop_value(role);

    let pulse_prop = format!(
        "application.name=\"{esc_display}\" application.icon_name=\"{esc_icon}\" application.id=\"{esc_bundle}\" media.role=\"{esc_role}\""
    );
    let pipewire_props = format!(
        "{{ application.name = \"{esc_display}\" application.icon_name = \"{esc_icon}\" application.id = \"{esc_bundle}\" media.role = \"{esc_role}\" }}"
    );
    let wireplumber_rule = format!(
        "# WirePlumber SPA-JSON stream tagging rule for OnixOS iOS/iPadOS\n\
         stream.rules = [\n\
         \x20 {{\n\
         \x20   matches = [\n\
         \x20     {{\n\
         \x20       application.id = \"{esc_bundle}\"\n\
         \x20     }}\n\
         \x20   ]\n\
         \x20   actions = {{\n\
         \x20     update-props = {{\n\
         \x20       application.name = \"{esc_display}\"\n\
         \x20       application.icon_name = \"{esc_icon}\"\n\
         \x20       media.role = \"{esc_role}\"\n\
         \x20       node.description = \"{esc_display}\"\n\
         \x20     }}\n\
         \x20   }}\n\
         \x20 }}\n\
         ]\n"
    );

    json!({
        "ok": true,
        "schema": PIPEWIRE_ENV_SCHEMA,
        "app": bundle_id,
        "bundle_slug": safe_bundle,
        "name": app_name,
        "application_name": display_name,
        "application_icon_name": icon_name,
        "media_role": role,
        "PULSE_PROP": pulse_prop,
        "PIPEWIRE_PROPS": pipewire_props,
        "env": {
            "PULSE_PROP": pulse_prop,
            "PIPEWIRE_PROPS": pipewire_props,
        },
        "wireplumber_conf_filename": format!("51-onix-ios-{safe_bundle}.conf"),
        "wireplumber_rule": wireplumber_rule,
    })
}

pub struct PipewireEnvArgs {
    pub app: String,
    pub name: String,
    pub format: String,
    pub role: String,
    pub device_label: String,
}

pub fn cmd_pipewire_env(args: &PipewireEnvArgs) -> i32 {
    let doc = build_pipewire_env(&args.app, &args.name, &args.role, &args.device_label);
    if args.format == "shell" {
        let pp = doc["PULSE_PROP"].as_str().unwrap_or_default();
        let pwp = doc["PIPEWIRE_PROPS"].as_str().unwrap_or_default();
        println!("export PULSE_PROP={}", shell_quote(pp));
        println!("export PIPEWIRE_PROPS={}", shell_quote(pwp));
    } else {
        println!(
            "{}",
            serde_json::to_string_pretty(&doc).expect("serializable JSON")
        );
    }
    0
}
