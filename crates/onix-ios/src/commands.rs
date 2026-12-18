// SPDX-License-Identifier: Apache-2.0

//! Fuzzy app resolution/open, `.ipa` direct runner, and sub-tool delegation
//! (`catalog`, `ax`, `store`, `camera`).

use std::fs;
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Command;

use plist::Value as PlistValue;
use serde_json::json;

use crate::common::{
    derive_isolated_device, derive_profile_device, print_json, print_usage_stdout, require_arg,
    resolve_app_name, sanitize_desktop_id, ExitError,
};
use crate::config::{is_readable_file, resolve_tool_bin, resolve_xdg_data_home, EnvConfig};
use crate::desktop::extract_plist_icon_prefixes;
use crate::launch::onix_ios_launch_main;
use crate::png_icon::decode_or_convert_png;

pub fn cmd_resolve_app(cfg: &EnvConfig, args: &[String]) -> Result<(), ExitError> {
    let mut query = String::new();
    let mut listapps_json = String::new();
    let mut device = "onix-ipad".to_string();
    let mut device_explicit = false;
    let mut profile = String::new();

    let mut i = 0;
    while i < args.len() {
        let rem = args.len() - i;
        match args[i].as_str() {
            "--listapps-json" => {
                require_arg(&args[i], rem)?;
                listapps_json = args[i + 1].clone();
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
                        "onix-ios resolve-app: --profile cannot be empty",
                    ));
                }
                profile = args[i + 1].clone();
                i += 2;
            }
            "--" => {
                i += 1;
                if i < args.len() {
                    query = args[i].clone();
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
                    format!("onix-ios resolve-app: unknown option: {other}"),
                ));
            }
            other => {
                if query.is_empty() {
                    query = other.to_string();
                    i += 1;
                } else {
                    return Err(ExitError::new(
                        2,
                        format!("onix-ios resolve-app: unexpected extra argument: {other}"),
                    ));
                }
            }
        }
    }

    if query.is_empty() {
        return Err(ExitError::new(
            2,
            "onix-ios resolve-app: <QUERY> is required",
        ));
    }
    if !profile.is_empty() && !device_explicit {
        device = derive_profile_device(&profile);
    }
    let dev_slug = device.strip_prefix("device-a64-").unwrap_or(&device);
    let resolved = resolve_app_name(cfg, &query, &listapps_json, dev_slug)?;
    print_json(&resolved.to_json_value());
    Ok(())
}

fn is_open_value_opt(opt: &str) -> bool {
    matches!(
        opt,
        "--backend"
            | "--remote-host"
            | "--vphone-socket"
            | "--qmp-sock"
            | "--vphoned-vsock"
            | "--vphoned-unix"
            | "--serve-host"
            | "--opacity"
            | "--model"
            | "--rotate"
            | "--shared-dir"
            | "--region-file"
            | "--scene-id"
            | "--preset"
            | "--runtime"
            | "--app-id"
            | "--app-wait"
            | "--url"
            | "--install"
            | "--uninstall"
            | "--crop"
            | "--fps"
            | "--width"
            | "--height"
            | "--wait"
            | "--headless-verify"
            | "--summary-file"
            | "--splash-icon"
            | "--splash-text"
            | "--decoration"
            | "--curtain-bg"
            | "--frontmost-file"
            | "--icon-file"
            | "--drop-dir"
            | "--activation-token"
            | "--display-ctl-sock"
            | "--min-display-scale"
    )
}

pub fn cmd_open(cfg: &EnvConfig, args: &[String]) -> Result<(), ExitError> {
    let mut query = String::new();
    let mut positional_open_arg = String::new();
    let mut listapps_json = String::new();
    let mut device = "onix-ipad".to_string();
    let mut device_explicit = false;
    let mut profile = String::new();
    let mut isolated = false;
    let mut is_iphone = false;
    let mut is_duo = false;
    let mut has_input_mode = false;
    let mut has_title = false;
    let mut has_kiosk = false;
    let mut has_splash = false;
    let mut extra_args: Vec<String> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        let rem = args.len() - i;
        let arg = args[i].as_str();
        match arg {
            "--listapps-json" => {
                require_arg(arg, rem)?;
                listapps_json = args[i + 1].clone();
                i += 2;
            }
            "--device" => {
                require_arg(arg, rem)?;
                device = args[i + 1].clone();
                device_explicit = true;
                extra_args.push(args[i].clone());
                extra_args.push(args[i + 1].clone());
                i += 2;
            }
            "--profile" => {
                require_arg(arg, rem)?;
                if args[i + 1].is_empty() {
                    return Err(ExitError::new(2, "onix-ios open: --profile cannot be empty"));
                }
                profile = args[i + 1].clone();
                extra_args.push(args[i].clone());
                extra_args.push(args[i + 1].clone());
                i += 2;
            }
            "--ipad" => {
                if !device_explicit {
                    device = "onix-ipad".to_string();
                }
                is_iphone = false;
                is_duo = false;
                extra_args.push(args[i].clone());
                i += 1;
            }
            "--iphone" => {
                if !device_explicit {
                    device = "onix-iphone".to_string();
                }
                is_iphone = true;
                is_duo = false;
                extra_args.push(args[i].clone());
                i += 1;
            }
            "--duo" => {
                if !device_explicit {
                    device = "onix-duo".to_string();
                }
                is_duo = true;
                is_iphone = false;
                extra_args.push(args[i].clone());
                i += 1;
            }
            "--isolated" => {
                isolated = true;
                extra_args.push(args[i].clone());
                i += 1;
            }
            "--input-mode" => {
                require_arg(arg, rem)?;
                has_input_mode = true;
                extra_args.push(args[i].clone());
                extra_args.push(args[i + 1].clone());
                i += 2;
            }
            "--title" => {
                require_arg(arg, rem)?;
                has_title = true;
                extra_args.push(args[i].clone());
                extra_args.push(args[i + 1].clone());
                i += 2;
            }
            "--kiosk" => {
                has_kiosk = true;
                extra_args.push(args[i].clone());
                i += 1;
            }
            other if other.starts_with("--kiosk=") => {
                has_kiosk = true;
                extra_args.push(args[i].clone());
                i += 1;
            }
            "--splash" | "--no-splash" => {
                has_splash = true;
                extra_args.push(args[i].clone());
                i += 1;
            }
            "--audio" | "--no-audio" => {
                extra_args.push(args[i].clone());
                i += 1;
            }
            "--serve" | "--serve-kiosk" => {
                if rem >= 2 && !args[i + 1].is_empty() && args[i + 1].bytes().all(|b| b.is_ascii_digit()) {
                    extra_args.push(args[i].clone());
                    extra_args.push(args[i + 1].clone());
                    i += 2;
                } else {
                    extra_args.push(args[i].clone());
                    i += 1;
                }
            }
            "--open-arg" => {
                if rem >= 2 && !args[i + 1].starts_with("--") {
                    extra_args.push(args[i].clone());
                    extra_args.push(args[i + 1].clone());
                    i += 2;
                } else {
                    extra_args.push(args[i].clone());
                    i += 1;
                }
            }
            "-h" | "--help" => {
                print_usage_stdout();
                return Ok(());
            }
            other if is_open_value_opt(other) => {
                require_arg(other, rem)?;
                extra_args.push(args[i].clone());
                extra_args.push(args[i + 1].clone());
                i += 2;
            }
            other if other.starts_with('-') => {
                extra_args.push(args[i].clone());
                i += 1;
            }
            other => {
                if query.is_empty() {
                    query = other.to_string();
                    i += 1;
                } else if positional_open_arg.is_empty() {
                    positional_open_arg = other.to_string();
                    extra_args.push("--open-arg".to_string());
                    extra_args.push(other.to_string());
                    i += 1;
                } else {
                    return Err(ExitError::new(
                        2,
                        format!("onix-ios open: unexpected extra argument: {other}"),
                    ));
                }
            }
        }
    }

    if query.is_empty() {
        return Err(ExitError::new(
            2,
            "onix-ios open: <APP_NAME_OR_BUNDLE_ID> is required",
        ));
    }

    if !profile.is_empty() && !device_explicit {
        device = derive_profile_device(&profile);
    } else if isolated && !device_explicit && !query.is_empty() {
        device = derive_isolated_device(&query);
    }
    let dev_slug = device.strip_prefix("device-a64-").unwrap_or(&device);
    let resolved = resolve_app_name(cfg, &query, &listapps_json, dev_slug)?;

    let mut launch_args = vec![
        "--app".to_string(),
        resolved.bundle_id,
        "--trim-chrome".to_string(),
    ];
    if !has_title {
        launch_args.push("--title".to_string());
        launch_args.push(resolved.name);
    }
    if !is_iphone && !is_duo && !has_input_mode {
        launch_args.push("--input-mode".to_string());
        launch_args.push("pointer".to_string());
    }
    if !has_kiosk {
        launch_args.push("--kiosk".to_string());
    }
    if !has_splash {
        launch_args.push("--splash".to_string());
    }
    launch_args.extend(extra_args);

    onix_ios_launch_main(cfg, &launch_args)
}

const MAX_ZIP_ENTRY_BYTES: u64 = 64 * 1024 * 1024;

struct IpaMetadata {
    bundle_id: String,
    name: String,
    icon_entry: Option<String>,
}

fn inspect_ipa_archive(ipa_path: &str, icon_out_dir: Option<&str>) -> Result<IpaMetadata, ExitError> {
    let file = fs::File::open(ipa_path).map_err(|e| {
        ExitError::new(
            1,
            format!("onix-ios run-ipa: invalid .ipa archive '{ipa_path}': {e}"),
        )
    })?;
    let mut zf = zip::ZipArchive::new(file).map_err(|e| {
        ExitError::new(
            1,
            format!("onix-ios run-ipa: invalid .ipa archive '{ipa_path}': {e}"),
        )
    })?;

    let mut names: Vec<String> = (0..zf.len())
        .filter_map(|i| zf.by_index(i).ok().map(|e| e.name().to_string()))
        .collect();
    names.sort();

    let mut info_entry: Option<String> = None;
    let mut app_prefix = String::new();
    let mut app_dir_name = String::new();

    for raw_name in &names {
        let norm = raw_name.strip_prefix("./").unwrap_or(raw_name);
        if norm.starts_with("__MACOSX/") {
            continue;
        }
        if let Some(rest) = norm.strip_prefix("Payload/")
            && let Some(app_part) = rest.strip_suffix("/Info.plist")
            && !app_part.contains('/')
            && app_part.ends_with(".app")
        {
            info_entry = Some(raw_name.clone());
            app_prefix = format!("Payload/{app_part}/");
            app_dir_name = app_part.to_string();
            break;
        }
    }

    let Some(info_entry_name) = info_entry else {
        return Err(ExitError::new(
            1,
            format!("onix-ios run-ipa: no Payload/*.app/Info.plist found in '{ipa_path}'"),
        ));
    };

    let mut plist_bytes = Vec::new();
    {
        let entry = zf.by_name(&info_entry_name).map_err(|e| {
            ExitError::new(
                1,
                format!("onix-ios run-ipa: failed to read {info_entry_name}: {e}"),
            )
        })?;
        entry
            .take(MAX_ZIP_ENTRY_BYTES + 1)
            .read_to_end(&mut plist_bytes)
            .map_err(|e| {
                ExitError::new(
                    1,
                    format!("onix-ios run-ipa: failed to read {info_entry_name}: {e}"),
                )
            })?;
        if (plist_bytes.len() as u64) > MAX_ZIP_ENTRY_BYTES {
            return Err(ExitError::new(
                1,
                format!(
                    "onix-ios run-ipa: {info_entry_name} exceeds {MAX_ZIP_ENTRY_BYTES}-byte limit"
                ),
            ));
        }
    }

    let pl_val = PlistValue::from_reader(std::io::Cursor::new(&plist_bytes)).map_err(|e| {
        ExitError::new(
            1,
            format!("onix-ios run-ipa: failed to parse {info_entry_name}: {e}"),
        )
    })?;
    let Some(pl) = pl_val.as_dictionary() else {
        return Err(ExitError::new(
            1,
            format!("onix-ios run-ipa: {info_entry_name} is not a plist dictionary"),
        ));
    };

    let bundle_id = pl
        .get("CFBundleIdentifier")
        .and_then(PlistValue::as_string)
        .unwrap_or("")
        .trim()
        .to_string();
    if bundle_id.is_empty() {
        return Err(ExitError::new(
            1,
            format!("onix-ios run-ipa: missing CFBundleIdentifier in {info_entry_name}"),
        ));
    }

    let fallback_name = app_dir_name
        .strip_suffix(".app")
        .unwrap_or(&app_dir_name);
    let disp = pl
        .get("CFBundleDisplayName")
        .and_then(PlistValue::as_string)
        .unwrap_or("")
        .trim();
    let bname = pl
        .get("CFBundleName")
        .and_then(PlistValue::as_string)
        .unwrap_or("")
        .trim();
    let display_name = if !disp.is_empty() {
        disp.to_string()
    } else if !bname.is_empty() {
        bname.to_string()
    } else if !fallback_name.is_empty() {
        fallback_name.to_string()
    } else {
        bundle_id.clone()
    };

    let prefixes_low: Vec<String> = extract_plist_icon_prefixes(pl)
        .into_iter()
        .map(|p| p.to_ascii_lowercase())
        .collect();

    let mut primary = Vec::new();
    let mut fallback = Vec::new();
    for raw_name in &names {
        let norm = raw_name.strip_prefix("./").unwrap_or(raw_name);
        let Some(rel) = norm.strip_prefix(&app_prefix) else {
            continue;
        };
        if rel.matches('/').count() > 1 {
            continue;
        }
        let fn_part = rel.rsplit('/').next().unwrap_or(rel);
        let low = fn_part.to_ascii_lowercase();
        if !low.ends_with(".png") {
            continue;
        }
        if low.starts_with("appicon") || prefixes_low.iter().any(|p| low.starts_with(p)) {
            primary.push(raw_name.clone());
        } else if low.contains("icon") {
            fallback.push(raw_name.clone());
        }
    }

    let cands = if !primary.is_empty() {
        primary
    } else {
        fallback
    };
    type IpaIconScore = (u64, u32, String);
    let mut best: Option<(IpaIconScore, String, Vec<u8>)> = None;
    for cand in cands {
        let mut buf = Vec::new();
        if let Ok(entry) = zf.by_name(&cand) {
            if entry
                .take(MAX_ZIP_ENTRY_BYTES + 1)
                .read_to_end(&mut buf)
                .is_err()
                || (buf.len() as u64) > MAX_ZIP_ENTRY_BYTES
            {
                continue;
            }
        } else {
            continue;
        }
        let Some(parsed) = decode_or_convert_png(&buf) else {
            continue;
        };
        let score = (
            u64::from(parsed.width) * u64::from(parsed.height),
            parsed.width.max(parsed.height),
            cand.clone(),
        );
        let better = match &best {
            None => true,
            Some((bscore, _, _)) => score > *bscore,
        };
        if better {
            best = Some((score, cand, parsed.std_bytes));
        }
    }

    let mut icon_entry = None;
    if let Some((_, cand, std_png)) = best {
        icon_entry = Some(cand);
        if let Some(out_dir) = icon_out_dir {
            let _ = fs::create_dir_all(out_dir);
            let out_file = format!("{out_dir}/onix-ios-{}.png", sanitize_desktop_id(&bundle_id));
            let tmp_file = format!("{out_file}.tmp.{}", std::process::id());
            if fs::write(&tmp_file, &std_png).is_ok() {
                let _ = fs::set_permissions(&tmp_file, fs::Permissions::from_mode(0o644));
                let _ = fs::rename(&tmp_file, &out_file);
            }
        }
    }

    Ok(IpaMetadata {
        bundle_id,
        name: display_name,
        icon_entry,
    })
}

pub fn cmd_run_ipa(cfg: &EnvConfig, args: &[String]) -> Result<(), ExitError> {
    let mut ipa_path = String::new();
    let mut device = "onix-ipad".to_string();
    let mut device_explicit = false;
    let mut profile = String::new();
    let mut isolated = false;
    let mut dry_run = false;
    let mut has_title = false;
    let mut has_kiosk = false;
    let mut has_splash = false;
    let mut extra_args: Vec<String> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        let rem = args.len() - i;
        let arg = args[i].as_str();
        match arg {
            "--device" => {
                require_arg(arg, rem)?;
                device = args[i + 1].clone();
                device_explicit = true;
                i += 2;
            }
            "--profile" => {
                require_arg(arg, rem)?;
                if args[i + 1].is_empty() {
                    return Err(ExitError::new(
                        2,
                        "onix-ios run-ipa: --profile cannot be empty",
                    ));
                }
                profile = args[i + 1].clone();
                i += 2;
            }
            "--isolated" => {
                isolated = true;
                i += 1;
            }
            "--ipad" => {
                if !device_explicit {
                    device = "onix-ipad".to_string();
                }
                extra_args.push(args[i].clone());
                i += 1;
            }
            "--iphone" => {
                if !device_explicit {
                    device = "onix-iphone".to_string();
                }
                extra_args.push(args[i].clone());
                i += 1;
            }
            "--duo" => {
                if !device_explicit {
                    device = "onix-duo".to_string();
                }
                extra_args.push(args[i].clone());
                i += 1;
            }
            "--open-arg" => {
                if rem >= 2 && !args[i + 1].starts_with("--") {
                    extra_args.push(args[i].clone());
                    extra_args.push(args[i + 1].clone());
                    i += 2;
                } else {
                    extra_args.push(args[i].clone());
                    i += 1;
                }
            }
            "--dry-run" => {
                dry_run = true;
                i += 1;
            }
            "--title" => {
                require_arg(arg, rem)?;
                has_title = true;
                extra_args.push(args[i].clone());
                extra_args.push(args[i + 1].clone());
                i += 2;
            }
            "--kiosk" => {
                has_kiosk = true;
                extra_args.push(args[i].clone());
                i += 1;
            }
            other if other.starts_with("--kiosk=") => {
                has_kiosk = true;
                extra_args.push(args[i].clone());
                i += 1;
            }
            "--splash" | "--no-splash" => {
                has_splash = true;
                extra_args.push(args[i].clone());
                i += 1;
            }
            "--audio" | "--no-audio" => {
                extra_args.push(args[i].clone());
                i += 1;
            }
            "--serve" | "--serve-kiosk" => {
                if rem >= 2 && !args[i + 1].is_empty() && args[i + 1].bytes().all(|b| b.is_ascii_digit()) {
                    extra_args.push(args[i].clone());
                    extra_args.push(args[i + 1].clone());
                    i += 2;
                } else {
                    extra_args.push(args[i].clone());
                    i += 1;
                }
            }
            "--" => {
                i += 1;
                if i < args.len() && ipa_path.is_empty() {
                    ipa_path = args[i].clone();
                    i += 1;
                }
            }
            "-h" | "--help" => {
                print_usage_stdout();
                return Ok(());
            }
            other if is_open_value_opt(other) || other == "--input-mode" => {
                require_arg(other, rem)?;
                extra_args.push(args[i].clone());
                extra_args.push(args[i + 1].clone());
                i += 2;
            }
            other if other.starts_with('-') => {
                extra_args.push(args[i].clone());
                i += 1;
            }
            other => {
                if ipa_path.is_empty() {
                    ipa_path = other.to_string();
                    i += 1;
                } else {
                    return Err(ExitError::new(
                        2,
                        format!("onix-ios run-ipa: unexpected extra argument: {other}"),
                    ));
                }
            }
        }
    }

    if ipa_path.is_empty() {
        return Err(ExitError::new(
            2,
            "onix-ios run-ipa: <PATH.ipa> is required",
        ));
    }
    if !is_readable_file(Path::new(&ipa_path)) {
        return Err(ExitError::new(
            1,
            format!("onix-ios run-ipa: .ipa file not found or unreadable: {ipa_path}"),
        ));
    }

    let icon_out_dir = if dry_run {
        None
    } else {
        Some(format!(
            "{}/icons/hicolor/256x256/apps",
            resolve_xdg_data_home()
        ))
    };

    let meta = inspect_ipa_archive(&ipa_path, icon_out_dir.as_deref())?;

    if !profile.is_empty() && !device_explicit {
        device = derive_profile_device(&profile);
    } else if isolated && !device_explicit && !meta.bundle_id.is_empty() {
        device = derive_isolated_device(&meta.bundle_id);
    }
    let dev_slug = device.strip_prefix("device-a64-").unwrap_or(&device).to_string();

    if dry_run {
        let out = json!({
            "ok": true,
            "action": "run-ipa",
            "dry_run": true,
            "ipa_path": ipa_path,
            "bundle_id": meta.bundle_id,
            "name": meta.name,
            "device": dev_slug,
            "icon_entry": meta.icon_entry,
        });
        print_json(&out);
        return Ok(());
    }

    let mut launch_args = Vec::new();
    if device_explicit {
        launch_args.push("--device".to_string());
        launch_args.push(dev_slug);
    }
    launch_args.extend([
        "--install".to_string(),
        ipa_path,
        "--app".to_string(),
        meta.bundle_id,
        "--trim-chrome".to_string(),
    ]);
    if !profile.is_empty() {
        launch_args.push("--profile".to_string());
        launch_args.push(profile);
    }
    if isolated {
        launch_args.push("--isolated".to_string());
    }
    if !has_title {
        launch_args.push("--title".to_string());
        launch_args.push(meta.name);
    }
    if !has_kiosk {
        launch_args.push("--kiosk".to_string());
    }
    if !has_splash {
        launch_args.push("--splash".to_string());
    }
    launch_args.extend(extra_args);

    onix_ios_launch_main(cfg, &launch_args)
}

pub fn cmd_catalog(cfg: &EnvConfig, args: &[String]) -> Result<(), ExitError> {
    let Some(bin) = resolve_tool_bin(&cfg.catalog_bin, "onix-ios-catalog") else {
        return Err(ExitError::new(
            1,
            "onix-ios catalog: onix-ios-catalog is not available in this build or on PATH",
        ));
    };
    let err = Command::new(&bin).args(args).exec();
    Err(ExitError::new(
        1,
        format!("onix-ios catalog: exec {bin}: {err}"),
    ))
}

pub fn cmd_ax(cfg: &EnvConfig, args: &[String]) -> Result<(), ExitError> {
    let Some(bin) = resolve_tool_bin(&cfg.onix_ios_mcp_bin, "onix-ios-mcp") else {
        return Err(ExitError::new(
            1,
            "onix-ios ax: onix-ios-mcp is not available in this build or on PATH",
        ));
    };
    let err = Command::new(&bin).args(args).exec();
    Err(ExitError::new(1, format!("onix-ios ax: exec {bin}: {err}")))
}

pub fn cmd_store(cfg: &EnvConfig, args: &[String]) -> Result<(), ExitError> {
    let Some(bin) = resolve_tool_bin(&cfg.catalog_bin, "onix-ios-catalog") else {
        return Err(ExitError::new(
            1,
            "onix-ios store: onix-ios-catalog is not available in this build or on PATH",
        ));
    };
    let err = Command::new(&bin).arg("store").args(args).exec();
    Err(ExitError::new(
        1,
        format!("onix-ios store: exec {bin}: {err}"),
    ))
}

pub fn cmd_camera(cfg: &EnvConfig, args: &[String]) -> Result<(), ExitError> {
    let Some(bin) = resolve_tool_bin(&cfg.hw_bridge_bin, "onix-ios-hw-bridge") else {
        return Err(ExitError::new(
            1,
            "onix-ios camera: onix-ios-hw-bridge not found in this build or on PATH",
        ));
    };
    let err = Command::new(&bin).arg("camera-bridge").args(args).exec();
    Err(ExitError::new(
        1,
        format!("onix-ios camera: exec {bin}: {err}"),
    ))
}
