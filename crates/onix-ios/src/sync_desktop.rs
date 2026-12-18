// SPDX-License-Identifier: Apache-2.0

//! Bulk `.desktop` entry and icon/MIME synchronization (`sync-desktop`) for `onix-ios`.

use std::collections::HashSet;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

use serde_json::{json, Value};

use crate::common::{
    desktop_quote, print_json, print_usage_stdout, require_arg, sanitize_desktop_id,
    sanitize_desktop_value, validate_crop, validate_input_mode, ExitError,
};
use crate::config::{
    env_nonempty, is_readable_file, resolve_self_bin, resolve_xdg_data_home, EnvConfig,
};
use crate::desktop::{
    dview_to_linux, extract_plist_handlers, find_best_icon, CURATED_SYSTEM_APPS,
};

pub fn cmd_sync_desktop(cfg: &EnvConfig, args: &[String]) -> Result<(), ExitError> {
    let mut device = String::new();
    let mut device_explicit = false;
    let xdg_data = resolve_xdg_data_home();
    let mut output_dir = format!("{xdg_data}/applications");
    let mut icon_dir = format!("{xdg_data}/icons/onix-ios");
    let mut icon_dir_explicit = false;
    let mut apps_csv = String::new();
    let mut include_system = false;
    let mut trim_chrome = false;
    let mut crop = String::new();
    let mut kiosk_flag = String::new();
    let mut landscape = false;
    let mut input_mode = String::new();
    let mut auto_orientation = false;
    let mut shared_dir = String::new();
    let mut isolated = false;
    let mut terminate_on_exit = false;
    let mut seamless_mode = "auto";
    let mut legacy_flags_set = false;
    let mut listapps_json = String::new();
    let mut exec_bin = resolve_self_bin(&cfg.self_arg0);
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
            "--output-dir" => {
                require_arg(&args[i], rem)?;
                output_dir = args[i + 1].clone();
                i += 2;
            }
            "--icon-dir" => {
                require_arg(&args[i], rem)?;
                icon_dir = args[i + 1].clone();
                icon_dir_explicit = true;
                i += 2;
            }
            "--apps" => {
                require_arg(&args[i], rem)?;
                apps_csv = args[i + 1].clone();
                i += 2;
            }
            "--include-system" => {
                include_system = true;
                i += 1;
            }
            "--seamless" => {
                seamless_mode = "on";
                i += 1;
            }
            "--no-seamless" => {
                seamless_mode = "off";
                i += 1;
            }
            "--trim-chrome" => {
                trim_chrome = true;
                legacy_flags_set = true;
                i += 1;
            }
            "--crop" => {
                require_arg(&args[i], rem)?;
                validate_crop(&args[i + 1])?;
                crop = args[i + 1].clone();
                legacy_flags_set = true;
                i += 2;
            }
            "--kiosk" => {
                kiosk_flag = "--kiosk".to_string();
                legacy_flags_set = true;
                i += 1;
            }
            "--kiosk=close" => {
                kiosk_flag = "--kiosk=close".to_string();
                legacy_flags_set = true;
                i += 1;
            }
            "--kiosk=refocus" => {
                kiosk_flag = "--kiosk=refocus".to_string();
                legacy_flags_set = true;
                i += 1;
            }
            other if other.starts_with("--kiosk=") => {
                return Err(ExitError::new(
                    2,
                    format!(
                        "onix-ios sync-desktop: invalid --kiosk mode '{other}' (expected close or refocus)"
                    ),
                ));
            }
            "--landscape" => {
                landscape = true;
                legacy_flags_set = true;
                i += 1;
            }
            "--input-mode" => {
                require_arg(&args[i], rem)?;
                validate_input_mode(&args[i + 1])?;
                input_mode = args[i + 1].clone();
                legacy_flags_set = true;
                i += 2;
            }
            "--auto-orientation" => {
                auto_orientation = true;
                legacy_flags_set = true;
                i += 1;
            }
            "--no-auto-orientation" => {
                auto_orientation = false;
                i += 1;
            }
            "--shared-dir" => {
                require_arg(&args[i], rem)?;
                shared_dir = args[i + 1].clone();
                i += 2;
            }
            "--isolated" => {
                isolated = true;
                legacy_flags_set = true;
                i += 1;
            }
            "--terminate-on-exit" => {
                terminate_on_exit = true;
                legacy_flags_set = true;
                i += 1;
            }
            "--listapps-json" => {
                require_arg(&args[i], rem)?;
                listapps_json = args[i + 1].clone();
                i += 2;
            }
            "--exec-bin" => {
                require_arg(&args[i], rem)?;
                exec_bin = args[i + 1].clone();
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
                    format!("onix-ios sync-desktop: unknown option: {other}"),
                ));
            }
        }
    }

    let seamless = match seamless_mode {
        "on" => true,
        "off" => false,
        _ if env_nonempty("ONIX_IOS_SEAMLESS").as_deref() == Some("1") => true,
        _ => env_nonempty("WAYLAND_DISPLAY").is_some() && !legacy_flags_set,
    };

    if seamless && !icon_dir_explicit {
        icon_dir = format!("{xdg_data}/icons/hicolor/256x256/apps");
    }

    exec_bin = resolve_self_bin(&exec_bin);
    let query_device_raw = if device.is_empty() {
        "onix-ipad"
    } else {
        device.as_str()
    };
    let query_device = query_device_raw
        .strip_prefix("device-a64-")
        .unwrap_or(query_device_raw);

    let json_text = if !listapps_json.is_empty() {
        if !is_readable_file(Path::new(&listapps_json)) {
            return Err(ExitError::new(
                1,
                format!("onix-ios sync-desktop: cannot read --listapps-json file: {listapps_json}"),
            ));
        }
        fs::read_to_string(&listapps_json).map_err(|e| {
            ExitError::new(
                1,
                format!(
                    "onix-ios sync-desktop: cannot read --listapps-json file: {listapps_json}: {e}"
                ),
            )
        })?
    } else {
        let out = Command::new(cfg.x86sim_cmd_bin())
            .args(["x86sim", "--phone", query_device, "listapps", "--json"])
            .output()
            .map_err(|e| {
                ExitError::new(1, format!("onix-ios sync-desktop: listapps failed: {e}"))
            })?;
        if !out.status.success() {
            return Err(ExitError::silent(out.status.code().unwrap_or(1)));
        }
        String::from_utf8_lossy(&out.stdout).into_owned()
    };

    let parsed: Value = serde_json::from_str(&json_text).map_err(|e| {
        ExitError::new(1, format!("onix-ios sync-desktop: invalid listapps JSON: {e}"))
    })?;
    let Some(apps_obj) = parsed.as_object() else {
        return Err(ExitError::new(
            1,
            "onix-ios sync-desktop: listapps JSON must be an object keyed by bundle ID",
        ));
    };

    let explicit_set: Option<HashSet<String>> = if apps_csv.is_empty() {
        None
    } else {
        Some(
            apps_csv
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .collect(),
        )
    };

    let mut keys: Vec<&String> = apps_obj.keys().collect();
    keys.sort();

    let mut selected = Vec::new();
    for bid in keys {
        let Some(info) = apps_obj.get(bid).and_then(Value::as_object) else {
            continue;
        };
        let app_type = info
            .get("ApplicationType")
            .and_then(Value::as_str)
            .unwrap_or("");
        if let Some(ref eset) = explicit_set {
            if !eset.contains(bid) {
                continue;
            }
        } else if include_system {
            if app_type == "Hidden" {
                continue;
            }
        } else if app_type != "User" && !CURATED_SYSTEM_APPS.contains(&bid.as_str()) {
            continue;
        }
        selected.push((bid.clone(), info));
    }

    if !dry_run {
        fs::create_dir_all(&output_dir).map_err(|e| {
            ExitError::new(1, format!("onix-ios sync-desktop: mkdir output_dir: {e}"))
        })?;
        fs::create_dir_all(&icon_dir).map_err(|e| {
            ExitError::new(1, format!("onix-ios sync-desktop: mkdir icon_dir: {e}"))
        })?;
    }

    let device_arg = if device_explicit {
        device.as_str()
    } else {
        ""
    };
    let mut results = Vec::new();

    for (bid, info) in selected {
        let disp = info
            .get("CFBundleDisplayName")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let bname = info
            .get("CFBundleName")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let display_name = if !disp.is_empty() {
            disp.to_string()
        } else if !bname.is_empty() {
            bname.to_string()
        } else {
            bid.clone()
        };

        let raw_path = info.get("Path").and_then(Value::as_str).unwrap_or("");
        let bundle_path = dview_to_linux(raw_path);
        let safe_id = sanitize_desktop_id(&bid);
        let desktop_file = format!("{output_dir}/onix-ios-{safe_id}.desktop");
        let icon_out_path = format!("{icon_dir}/onix-ios-{safe_id}.png");

        let mut icon_extracted = false;
        let mut icon_converted_cgbi = false;
        let mut icon_width: Option<u32> = None;
        let mut icon_height: Option<u32> = None;
        let mut icon_field = "application-x-executable".to_string();

        if let Some(best) = find_best_icon(&bundle_path) {
            icon_extracted = true;
            icon_converted_cgbi = best.was_cgbi;
            icon_width = Some(best.width);
            icon_height = Some(best.height);
            icon_field = icon_out_path.clone();
            if !dry_run {
                fs::write(&icon_out_path, &best.std_bytes).map_err(|e| {
                    ExitError::new(1, format!("onix-ios sync-desktop: write icon: {e}"))
                })?;
                let _ = fs::set_permissions(&icon_out_path, fs::Permissions::from_mode(0o644));
            }
        }

        let (url_schemes, mime_types) = extract_plist_handlers(&bundle_path);

        let (exec_cmd, startup_wm_class) = if seamless {
            let mut ea = vec![
                exec_bin.clone(),
                "open".to_string(),
                bid.clone(),
                "--seamless".to_string(),
            ];
            if !device_arg.is_empty() {
                ea.push("--device".to_string());
                ea.push(device_arg.to_string());
            }
            if isolated {
                ea.push("--isolated".to_string());
            }
            if !crop.is_empty() {
                ea.push("--crop".to_string());
                ea.push(crop.clone());
            }
            if landscape {
                ea.push("--landscape".to_string());
            }
            if !input_mode.is_empty() {
                ea.push("--input-mode".to_string());
                ea.push(input_mode.clone());
            }
            if auto_orientation {
                ea.push("--auto-orientation".to_string());
            }
            if !shared_dir.is_empty() {
                ea.push("--shared-dir".to_string());
                ea.push(shared_dir.clone());
            }
            if !kiosk_flag.is_empty() {
                ea.push(kiosk_flag.clone());
            }
            if terminate_on_exit {
                ea.push("--terminate-on-exit".to_string());
            }
            let joined = ea
                .iter()
                .map(|p| desktop_quote(p))
                .collect::<Vec<_>>()
                .join(" ");
            (format!("{joined} %u"), format!("dev.onixos.ios.{bid}"))
        } else {
            let mut ea = vec![
                exec_bin.clone(),
                "--app".to_string(),
                bid.clone(),
                "--title".to_string(),
                display_name.clone(),
            ];
            if !device_arg.is_empty() {
                ea.push("--device".to_string());
                ea.push(device_arg.to_string());
            }
            if isolated {
                ea.push("--isolated".to_string());
            }
            if trim_chrome {
                ea.push("--trim-chrome".to_string());
            }
            if !crop.is_empty() {
                ea.push("--crop".to_string());
                ea.push(crop.clone());
            }
            if landscape {
                ea.push("--landscape".to_string());
            }
            if !input_mode.is_empty() {
                ea.push("--input-mode".to_string());
                ea.push(input_mode.clone());
            }
            if auto_orientation {
                ea.push("--auto-orientation".to_string());
            }
            if !shared_dir.is_empty() {
                ea.push("--shared-dir".to_string());
                ea.push(shared_dir.clone());
            }
            if !kiosk_flag.is_empty() {
                ea.push(kiosk_flag.clone());
            }
            if terminate_on_exit {
                ea.push("--terminate-on-exit".to_string());
            }
            let joined = ea
                .iter()
                .map(|p| desktop_quote(p))
                .collect::<Vec<_>>()
                .join(" ");
            (format!("{joined} --open-arg %u"), bid.clone())
        };

        let safe_name = sanitize_desktop_value(&display_name);
        let safe_bid = sanitize_desktop_value(&bid);
        let safe_icon = sanitize_desktop_value(&icon_field);
        let safe_wm_class = sanitize_desktop_value(&startup_wm_class);
        let mut lines = vec![
            "[Desktop Entry]".to_string(),
            "Type=Application".to_string(),
            "Version=1.0".to_string(),
            format!("Name={safe_name}"),
            format!("Comment=iOS App ({safe_bid}) via onix-ios"),
            format!("Exec={exec_cmd}"),
            format!("Icon={safe_icon}"),
            "Terminal=false".to_string(),
            "Categories=Utility;Mobile;".to_string(),
            "StartupNotify=true".to_string(),
            format!("StartupWMClass={safe_wm_class}"),
        ];
        if seamless {
            lines.push("X-GNOME-UsesNotifications=true".to_string());
        }
        if !mime_types.is_empty() {
            lines.push(format!("MimeType={};", mime_types.join(";")));
        }
        let desktop_content = format!("{}\n", lines.join("\n"));
        if !dry_run {
            fs::write(&desktop_file, desktop_content).map_err(|e| {
                ExitError::new(1, format!("onix-ios sync-desktop: write desktop: {e}"))
            })?;
            let _ = fs::set_permissions(&desktop_file, fs::Permissions::from_mode(0o644));
        }

        results.push(json!({
            "bundle_id": bid,
            "name": display_name,
            "desktop_file": desktop_file,
            "startup_wm_class": startup_wm_class,
            "icon": icon_field,
            "icon_extracted": icon_extracted,
            "icon_converted_cgbi": icon_converted_cgbi,
            "icon_width": icon_width,
            "icon_height": icon_height,
            "url_schemes": url_schemes,
            "mime_types": mime_types,
            "exec": exec_cmd,
        }));
    }

    let out = json!({
        "ok": true,
        "action": "sync-desktop",
        "dry_run": dry_run,
        "seamless": seamless,
        "count": results.len(),
        "output_dir": output_dir,
        "icon_dir": icon_dir,
        "apps": results,
    });
    print_json(&out);
    Ok(())
}
