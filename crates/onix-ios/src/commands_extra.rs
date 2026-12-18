// SPDX-License-Identifier: Apache-2.0

//! Interactive command palette (`palette`) and MCP server dispatch (`mcp`) for `onix-ios`.

use std::fs;
use std::io::Write;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};

use serde_json::{json, Value};

use crate::build_app::cmd_snapshot;
use crate::common::{
    derive_profile_device, format_local_timestamp, print_json, print_usage_stdout, require_arg,
    run_child_to_stderr, send_simhid_lines, ExitError,
};
use crate::config::{
    find_in_path, is_socket_or_symlink, resolve_data_root, resolve_home_dir, resolve_self_bin,
    resolve_tool_bin, EnvConfig,
};
use crate::device::{cmd_faceid, cmd_screenshot, cmd_theme};

const PALETTE_ACTIONS: &[(&str, &str)] = &[
    ("theme-dark", "Theme: Dark Mode"),
    ("theme-light", "Theme: Light Mode"),
    ("rotate-toggle", "Rotate: Toggle Portrait / Landscape"),
    ("faceid-match", "Face ID: Match"),
    ("faceid-fail", "Face ID: Fail"),
    ("appswitcher", "App Switcher"),
    ("home", "Home Screen"),
    ("screenshot-clipboard", "Screenshot to Clipboard"),
    ("snapshot-save", "Snapshot: Save State"),
    ("open-shared-dir", "Open Shared Files Directory"),
    ("quit-app", "Quit App"),
];

fn run_dmenu(bin: &str, args: &[&str], input: &str) -> String {
    let Ok(mut child) = Command::new(bin)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return String::new();
    };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(input.as_bytes());
    }
    child
        .wait_with_output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

pub fn cmd_palette(cfg: &EnvConfig, args: &[String]) -> Result<(), ExitError> {
    let mut device = "onix-ipad".to_string();
    let mut device_explicit = false;
    let mut profile = String::new();
    let mut app = String::new();
    let mut list_actions = false;
    let mut choose = String::new();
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
                        "onix-ios palette: --profile cannot be empty",
                    ));
                }
                profile = args[i + 1].clone();
                i += 2;
            }
            "--app" | "--bundle-id" => {
                require_arg(&args[i], rem)?;
                app = args[i + 1].clone();
                i += 2;
            }
            "--list-actions" => {
                list_actions = true;
                i += 1;
            }
            "--choose" => {
                require_arg(&args[i], rem)?;
                choose = args[i + 1].clone();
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
                    format!("onix-ios palette: unknown option: {other}"),
                ));
            }
        }
    }

    if list_actions {
        let arr: Vec<Value> = PALETTE_ACTIONS
            .iter()
            .map(|(id, label)| json!({ "id": id, "label": label }))
            .collect();
        print_json(&Value::Array(arr));
        return Ok(());
    }

    if !profile.is_empty() && !device_explicit {
        device = derive_profile_device(&profile);
    }

    let dev_slug = device.strip_prefix("device-a64-").unwrap_or(&device).to_string();
    let data_root = resolve_data_root();
    let dev_dir = format!("{data_root}/var/device-a64-{dev_slug}");
    let hid_sock = format!("{dev_dir}/data/simhid.sock");
    let self_bin = resolve_self_bin(&cfg.self_arg0);
    let x86sim_bin = cfg.x86sim_cmd_bin();

    if choose.is_empty() {
        let menu_input = PALETTE_ACTIONS
            .iter()
            .map(|(id, label)| format!("{id} \u{2014} {label}"))
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        let prompt_fuzzel = format!("onix-ios ({dev_slug}) > ");
        let prompt_other = format!("onix-ios ({dev_slug})");
        let selection = if find_in_path("fuzzel").is_some() {
            run_dmenu("fuzzel", &["--dmenu", "--prompt", &prompt_fuzzel], &menu_input)
        } else if find_in_path("wofi").is_some() {
            run_dmenu("wofi", &["--dmenu", "--prompt", &prompt_other], &menu_input)
        } else if find_in_path("rofi").is_some() {
            run_dmenu("rofi", &["-dmenu", "-p", &prompt_other], &menu_input)
        } else if find_in_path("dmenu").is_some() {
            run_dmenu("dmenu", &["-p", &prompt_other], &menu_input)
        } else {
            return Err(ExitError::new(
                1,
                "onix-ios palette: no menu launcher found (install fuzzel, wofi, rofi, or dmenu, or pass --choose <ACTION> / --list-actions)",
            ));
        };
        let selection = selection.replace('\r', "");
        if selection.is_empty() {
            let out = json!({
                "ok": true,
                "action": "palette",
                "cancelled": true,
                "device": dev_slug,
            });
            print_json(&out);
            return Ok(());
        }
        choose = selection
            .split_whitespace()
            .next()
            .unwrap_or("")
            .to_string();
    }

    let mut simhid_cmd = String::new();
    let plan_cmd: Vec<String>;
    let mut target_app = app.clone();
    let snap_name = format!("palette-{}", format_local_timestamp());
    let shared_target = {
        let link = format!("{dev_dir}/data/Media/Downloads/Linux-Files");
        if Path::new(&link).exists() || fs::symlink_metadata(&link).is_ok() {
            link
        } else {
            format!("{}/iPad-Files", resolve_home_dir())
        }
    };

    match choose.as_str() {
        "theme-dark" => {
            plan_cmd = vec![
                self_bin,
                "theme".to_string(),
                "dark".to_string(),
                "--device".to_string(),
                dev_slug.clone(),
            ];
        }
        "theme-light" => {
            plan_cmd = vec![
                self_bin,
                "theme".to_string(),
                "light".to_string(),
                "--device".to_string(),
                dev_slug.clone(),
            ];
        }
        "rotate-toggle" => {
            let cur_orient = fs::read_to_string(format!("{dev_dir}/data/orientation"))
                .ok()
                .and_then(|s| s.lines().next().map(|l| l.trim().to_ascii_lowercase()))
                .unwrap_or_default();
            let next_orient = if cur_orient.starts_with("landscape") {
                "portrait"
            } else {
                "landscapeLeft"
            };
            simhid_cmd = format!("orientation {next_orient}");
            plan_cmd = vec![
                x86sim_bin.clone(),
                "x86sim".to_string(),
                "--phone".to_string(),
                dev_slug.clone(),
                "orientation".to_string(),
                next_orient.to_string(),
            ];
        }
        "faceid-match" => {
            simhid_cmd = "biometric match face".to_string();
            plan_cmd = vec![
                self_bin,
                "faceid".to_string(),
                "match".to_string(),
                "--device".to_string(),
                dev_slug.clone(),
            ];
        }
        "faceid-fail" => {
            simhid_cmd = "biometric nomatch face".to_string();
            plan_cmd = vec![
                self_bin,
                "faceid".to_string(),
                "fail".to_string(),
                "--device".to_string(),
                dev_slug.clone(),
            ];
        }
        "appswitcher" => {
            simhid_cmd = "appswitcher".to_string();
            plan_cmd = vec![
                x86sim_bin.clone(),
                "x86sim".to_string(),
                "--phone".to_string(),
                dev_slug.clone(),
                "appswitcher".to_string(),
            ];
        }
        "home" => {
            simhid_cmd = "button home down; button home up".to_string();
            plan_cmd = vec![
                x86sim_bin.clone(),
                "x86sim".to_string(),
                "--phone".to_string(),
                dev_slug.clone(),
                "home".to_string(),
            ];
        }
        "screenshot-clipboard" => {
            plan_cmd = vec![
                self_bin,
                "screenshot".to_string(),
                "--device".to_string(),
                dev_slug.clone(),
                "--clipboard".to_string(),
            ];
        }
        "snapshot-save" => {
            let mut cmd = vec![
                self_bin,
                "snapshot".to_string(),
                "save".to_string(),
                snap_name.clone(),
                "--device".to_string(),
                dev_slug.clone(),
            ];
            if !app.is_empty() {
                cmd.push("--app".to_string());
                cmd.push(app.clone());
            }
            plan_cmd = cmd;
        }
        "open-shared-dir" => {
            plan_cmd = vec!["xdg-open".to_string(), shared_target.clone()];
        }
        "quit-app" => {
            if target_app.is_empty()
                && let Ok(content) = fs::read_to_string(format!("{dev_dir}/data/tmp/x86sim-frontmost"))
            {
                let first = content.lines().next().unwrap_or("").trim_end_matches('\r');
                if !first.is_empty() && first != "?" {
                    target_app = first.to_string();
                }
            }
            plan_cmd = vec![
                x86sim_bin.clone(),
                "x86sim".to_string(),
                "--phone".to_string(),
                dev_slug.clone(),
                "terminate".to_string(),
                if target_app.is_empty() {
                    "<frontmost>".to_string()
                } else {
                    target_app.clone()
                },
            ];
        }
        other => {
            return Err(ExitError::new(
                2,
                format!(
                    "onix-ios palette: unknown action '{other}' (run 'onix-ios palette --list-actions')"
                ),
            ));
        }
    }

    if dry_run {
        let out = json!({
            "ok": true,
            "action": "palette",
            "dry_run": true,
            "chosen": choose,
            "device": dev_slug,
            "app": if app.is_empty() { Value::Null } else { Value::String(app) },
            "hid_sock": hid_sock,
            "simhid_command": if simhid_cmd.is_empty() { Value::Null } else { Value::String(simhid_cmd) },
            "command": plan_cmd,
        });
        print_json(&out);
        return Ok(());
    }

    match choose.as_str() {
        "theme-dark" => {
            return cmd_theme(
                cfg,
                &["dark".to_string(), "--device".to_string(), dev_slug],
            );
        }
        "theme-light" => {
            return cmd_theme(
                cfg,
                &["light".to_string(), "--device".to_string(), dev_slug],
            );
        }
        "rotate-toggle" => {
            if is_socket_or_symlink(Path::new(&hid_sock)) {
                send_simhid_lines(&hid_sock, &[&simhid_cmd])
                    .map_err(|e| ExitError::new(1, format!("onix-ios palette: {e}")))?;
            } else {
                let mut cmd = Command::new(&plan_cmd[0]);
                cmd.args(&plan_cmd[1..]);
                run_child_to_stderr(cmd, "onix-ios palette rotate-toggle")?;
            }
            let out = json!({
                "ok": true,
                "action": "palette",
                "dry_run": false,
                "chosen": choose,
                "device": dev_slug,
                "simhid_command": simhid_cmd,
            });
            print_json(&out);
        }
        "faceid-match" => {
            return cmd_faceid(&["match".to_string(), "--device".to_string(), dev_slug]);
        }
        "faceid-fail" => {
            return cmd_faceid(&["fail".to_string(), "--device".to_string(), dev_slug]);
        }
        "appswitcher" => {
            if is_socket_or_symlink(Path::new(&hid_sock)) {
                send_simhid_lines(&hid_sock, &["appswitcher"])
                    .map_err(|e| ExitError::new(1, format!("onix-ios palette: {e}")))?;
            } else {
                let mut cmd = Command::new(&plan_cmd[0]);
                cmd.args(&plan_cmd[1..]);
                run_child_to_stderr(cmd, "onix-ios palette appswitcher")?;
            }
            let out = json!({
                "ok": true,
                "action": "palette",
                "dry_run": false,
                "chosen": choose,
                "device": dev_slug,
                "simhid_command": "appswitcher",
            });
            print_json(&out);
        }
        "home" => {
            if is_socket_or_symlink(Path::new(&hid_sock)) {
                send_simhid_lines(
                    &hid_sock,
                    &["button home down", "SLEEP_MS:100", "button home up"],
                )
                .map_err(|e| ExitError::new(1, format!("onix-ios palette: {e}")))?;
            } else {
                let mut cmd = Command::new(&plan_cmd[0]);
                cmd.args(&plan_cmd[1..]);
                run_child_to_stderr(cmd, "onix-ios palette home")?;
            }
            let out = json!({
                "ok": true,
                "action": "palette",
                "dry_run": false,
                "chosen": choose,
                "device": dev_slug,
                "simhid_command": simhid_cmd,
            });
            print_json(&out);
        }
        "screenshot-clipboard" => {
            return cmd_screenshot(&[
                "--device".to_string(),
                dev_slug,
                "--clipboard".to_string(),
            ]);
        }
        "snapshot-save" => {
            let mut sargs = vec![
                "save".to_string(),
                snap_name,
                "--device".to_string(),
                dev_slug,
            ];
            if !app.is_empty() {
                sargs.push("--app".to_string());
                sargs.push(app);
            }
            return cmd_snapshot(cfg, &sargs);
        }
        "open-shared-dir" => {
            let _ = fs::create_dir_all(&shared_target);
            let _ = Command::new("xdg-open")
                .arg(&shared_target)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn();
            let out = json!({
                "ok": true,
                "action": "palette",
                "dry_run": false,
                "chosen": choose,
                "device": dev_slug,
                "target": shared_target,
            });
            print_json(&out);
        }
        "quit-app" => {
            if target_app.is_empty() {
                return Err(ExitError::new(
                    1,
                    "onix-ios palette quit-app: no --app specified and no frontmost app recorded",
                ));
            }
            let mut cmd = Command::new(&x86sim_bin);
            cmd.args(["x86sim", "--phone", &dev_slug, "terminate", &target_app]);
            run_child_to_stderr(cmd, "onix-ios palette quit-app")?;
            let out = json!({
                "ok": true,
                "action": "palette",
                "dry_run": false,
                "chosen": choose,
                "device": dev_slug,
                "app": target_app,
            });
            print_json(&out);
        }
        _ => {}
    }
    Ok(())
}

pub fn cmd_mcp(cfg: &EnvConfig, args: &[String]) -> Result<(), ExitError> {
    let mut device = "onix-ipad".to_string();
    let mut device_explicit = false;
    let mut profile = String::new();
    let mut backend = "auto".to_string();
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
                    return Err(ExitError::new(2, "onix-ios mcp: --profile cannot be empty"));
                }
                profile = args[i + 1].clone();
                i += 2;
            }
            "--backend" => {
                require_arg(&args[i], rem)?;
                match args[i + 1].as_str() {
                    "semantic" | "x86sim" | "auto" | "darwin-ctl" => {
                        backend = args[i + 1].clone();
                    }
                    bad => {
                        return Err(ExitError::new(
                            2,
                            format!(
                                "onix-ios mcp: invalid --backend '{bad}' (expected semantic, x86sim, auto, or darwin-ctl)"
                            ),
                        ));
                    }
                }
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
                    format!("onix-ios mcp: unknown option: {other}"),
                ));
            }
        }
    }

    if !profile.is_empty() && !device_explicit {
        device = derive_profile_device(&profile);
    }

    let data_root = resolve_data_root();
    let dev_slug = device.strip_prefix("device-a64-").unwrap_or(&device).to_string();
    let dev_dir = format!("{data_root}/var/device-a64-{dev_slug}");
    let ctl_bin = resolve_tool_bin(&cfg.darwin_ctl_bin, "onix-darwin-ctl");
    let mcp_bin = resolve_tool_bin(&cfg.onix_ios_mcp_bin, "onix-ios-mcp");

    let (resolved_backend, mcp_cmd) = match backend.as_str() {
        "semantic" => {
            if let Some(bin) = mcp_bin {
                ("semantic", vec![bin, "serve".to_string()])
            } else if dry_run {
                ("semantic", vec!["onix-ios-mcp".to_string(), "serve".to_string()])
            } else {
                return Err(ExitError::new(
                    1,
                    "onix-ios mcp: onix-ios-mcp is not available in this build or on PATH",
                ));
            }
        }
        "x86sim" => ("x86sim", vec![cfg.x86sim_cmd_bin(), "mcp".to_string()]),
        "darwin-ctl" => {
            if let Some(bin) = ctl_bin {
                ("darwin-ctl", vec![bin, "mcp-serve".to_string()])
            } else if dry_run {
                (
                    "darwin-ctl",
                    vec!["onix-darwin-ctl".to_string(), "mcp-serve".to_string()],
                )
            } else {
                return Err(ExitError::new(
                    1,
                    "onix-ios mcp: onix-darwin-ctl is not available in this build or on PATH",
                ));
            }
        }
        _ => {
            if let Some(bin) = resolve_tool_bin(&cfg.x86sim_bin, "x86sim") {
                ("x86sim", vec![bin, "mcp".to_string()])
            } else if let Some(bin) = mcp_bin {
                ("semantic", vec![bin, "serve".to_string()])
            } else if let Some(bin) = ctl_bin {
                ("darwin-ctl", vec![bin, "mcp-serve".to_string()])
            } else if dry_run {
                ("semantic", vec!["onix-ios-mcp".to_string(), "serve".to_string()])
            } else {
                return Err(ExitError::new(
                    1,
                    "onix-ios mcp: neither x86sim, onix-ios-mcp, nor onix-darwin-ctl is available",
                ));
            }
        }
    };

    if dry_run {
        let out = json!({
            "ok": true,
            "action": "mcp",
            "dry_run": true,
            "device": dev_slug,
            "backend": backend,
            "resolved_backend": resolved_backend,
            "transport": "stdio",
            "command": mcp_cmd,
        });
        print_json(&out);
        return Ok(());
    }

    let err = Command::new(&mcp_cmd[0])
        .args(&mcp_cmd[1..])
        .env("X86SIM_DEVICE", &dev_dir)
        .env("ONIX_IOS_DEVICE", &dev_slug)
        .exec();
    Err(ExitError::new(1, format!("onix-ios mcp: exec failed: {err}")))
}
