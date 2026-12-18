// SPDX-License-Identifier: Apache-2.0

//! `build-app`, `snapshot`, and `inspect` commands for `onix-ios`.

use std::fs;
use std::io::Write;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Command;

use plist::Value as PlistValue;
use serde_json::{json, Value};

use crate::common::{
    print_json, print_usage_stdout, require_arg, run_child_to_stderr, ExitError,
};
use crate::config::{resolve_data_root, resolve_tool_bin, resolve_xdg_cache_home, EnvConfig};
use crate::launch::onix_ios_launch_main;

fn is_git_url(source: &str) -> bool {
    source.starts_with("http://")
        || source.starts_with("https://")
        || source.starts_with("git@")
        || source.starts_with("ssh://")
        || source.starts_with("git://")
}

fn slugify_repo_name(name: &str) -> String {
    let raw: String = name
        .chars()
        .map(|c| {
            let low = c.to_ascii_lowercase();
            if low.is_ascii_lowercase() || low.is_ascii_digit() || matches!(low, '.' | '_' | '-') {
                low
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = raw.trim_matches('-');
    if trimmed.is_empty() {
        "ios-app".to_string()
    } else {
        trimmed.to_string()
    }
}

pub fn cmd_build_app(cfg: &EnvConfig, args: &[String]) -> Result<(), ExitError> {
    let mut source = String::new();
    let mut device = "onix-ipad".to_string();
    let mut scheme = String::new();
    let mut configuration = "debug".to_string();
    let mut install_app = true;
    let mut run_app = false;
    let mut landscape = false;
    let mut dry_run = false;

    let mut i = 0;
    while i < args.len() {
        let rem = args.len() - i;
        match args[i].as_str() {
            "--device" => {
                require_arg(&args[i], rem)?;
                device = args[i + 1].clone();
                i += 2;
            }
            "--scheme" => {
                require_arg(&args[i], rem)?;
                scheme = args[i + 1].clone();
                i += 2;
            }
            "--configuration" => {
                require_arg(&args[i], rem)?;
                match args[i + 1].as_str() {
                    "debug" | "release" => configuration = args[i + 1].clone(),
                    bad => {
                        return Err(ExitError::new(
                            2,
                            format!(
                                "onix-ios build-app: invalid --configuration '{bad}' (expected debug or release)"
                            ),
                        ));
                    }
                }
                i += 2;
            }
            "--install" => {
                install_app = true;
                i += 1;
            }
            "--no-install" => {
                install_app = false;
                i += 1;
            }
            "--run" => {
                run_app = true;
                i += 1;
            }
            "--landscape" => {
                landscape = true;
                i += 1;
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
                    format!("onix-ios build-app: unknown option: {other}"),
                ));
            }
            other => {
                if source.is_empty() {
                    source = other.to_string();
                    i += 1;
                } else {
                    return Err(ExitError::new(
                        2,
                        format!("onix-ios build-app: unexpected extra argument: {other}"),
                    ));
                }
            }
        }
    }

    if source.is_empty() {
        return Err(ExitError::new(
            2,
            "onix-ios build-app: <SOURCE_DIR_OR_GIT_URL> is required",
        ));
    }

    let dev_slug = device.strip_prefix("device-a64-").unwrap_or(&device).to_string();
    let (source_type, build_dir) = if is_git_url(&source) {
        let base = Path::new(&source)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let repo_name = base.strip_suffix(".git").unwrap_or(&base);
        let repo_slug = slugify_repo_name(repo_name);
        let cache_root = format!("{}/onix-ios/builds", resolve_xdg_cache_home());
        ("git", format!("{cache_root}/{repo_slug}"))
    } else {
        ("local", source.clone())
    };

    let x86sim_bin = cfg.x86sim_cmd_bin();
    let mut build_cmd = vec![
        x86sim_bin.clone(),
        "dev".to_string(),
        "build".to_string(),
        build_dir.clone(),
        "--phone".to_string(),
        dev_slug.clone(),
    ];
    if configuration == "release" {
        build_cmd.push("--release".to_string());
    }

    if dry_run {
        let out = json!({
            "ok": true,
            "action": "build-app",
            "dry_run": true,
            "source": source,
            "source_type": source_type,
            "build_dir": build_dir,
            "device": dev_slug,
            "scheme": if scheme.is_empty() { Value::Null } else { Value::String(scheme) },
            "configuration": configuration,
            "install": install_app,
            "run": run_app,
            "landscape": landscape,
            "build_command": build_cmd,
        });
        print_json(&out);
        return Ok(());
    }

    if source_type == "git" {
        if let Some(parent) = Path::new(&build_dir).parent() {
            let _ = fs::create_dir_all(parent);
        }
        if Path::new(&build_dir).join(".git").is_dir() {
            eprintln!("onix-ios build-app: updating cached repo at {build_dir}...");
            if let Ok(out) = Command::new("git")
                .args(["-C", &build_dir, "pull", "--ff-only"])
                .output()
            {
                if !out.stdout.is_empty() {
                    let _ = std::io::stderr().write_all(&out.stdout);
                }
                if !out.stderr.is_empty() {
                    let _ = std::io::stderr().write_all(&out.stderr);
                }
            }
        } else {
            eprintln!("onix-ios build-app: cloning {source} into {build_dir}...");
            let mut clone_cmd = Command::new("git");
            clone_cmd.args(["clone", "--depth", "1", &source, &build_dir]);
            run_child_to_stderr(clone_cmd, "onix-ios build-app: git clone failed")?;
        }
    } else if !Path::new(&build_dir).is_dir() {
        return Err(ExitError::new(
            1,
            format!("onix-ios build-app: source directory not found: {build_dir}"),
        ));
    }

    eprintln!(
        "onix-ios build-app: building {build_dir} ({configuration}) for {dev_slug} via x86sim dev..."
    );
    let mut cmd = Command::new(&build_cmd[0]);
    cmd.args(&build_cmd[1..]);
    if !scheme.is_empty() {
        cmd.env("XCODE_SCHEME", &scheme);
    }
    let output = cmd
        .output()
        .map_err(|e| ExitError::new(1, format!("onix-ios build-app: build failed: {e}")))?;
    if !output.status.success() {
        let _ = std::io::stderr().write_all(&output.stderr);
        return Err(ExitError::silent(output.status.code().unwrap_or(1)));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let app_bundle = stdout
        .lines()
        .map(str::trim)
        .rfind(|l| !l.is_empty())
        .unwrap_or("")
        .to_string();
    if app_bundle.is_empty() || !Path::new(&app_bundle).is_dir() {
        return Err(ExitError::new(
            1,
            format!(
                "onix-ios build-app: build completed but no .app bundle path was returned (last line: '{app_bundle}')"
            ),
        ));
    }

    let mut bundle_id = String::new();
    let info_plist = Path::new(&app_bundle).join("Info.plist");
    if info_plist.is_file()
        && let Ok(PlistValue::Dictionary(dict)) = PlistValue::from_file(&info_plist)
        && let Some(bid) = dict.get("CFBundleIdentifier").and_then(PlistValue::as_string)
    {
        bundle_id = bid.to_string();
    }

    if install_app {
        eprintln!("onix-ios build-app: installing {app_bundle} onto {dev_slug}...");
        let mut install_cmd = Command::new(&x86sim_bin);
        install_cmd.args(["x86sim", "--phone", &dev_slug, "install", &app_bundle]);
        run_child_to_stderr(install_cmd, "onix-ios build-app: install failed")?;
    }

    if run_app {
        if !bundle_id.is_empty() {
            let mut run_args = vec![
                "--device".to_string(),
                dev_slug,
                "--app".to_string(),
                bundle_id,
                "--trim-chrome".to_string(),
            ];
            if landscape {
                run_args.push("--landscape".to_string());
            }
            return onix_ios_launch_main(cfg, &run_args);
        }
        let mut dev_run_args = vec![
            "dev".to_string(),
            "run".to_string(),
            build_dir,
            "--phone".to_string(),
            dev_slug,
            "--start".to_string(),
            "--no-build".to_string(),
        ];
        if configuration == "release" {
            dev_run_args.push("--release".to_string());
        }
        let err = Command::new(&x86sim_bin).args(&dev_run_args).exec();
        return Err(ExitError::new(
            1,
            format!("onix-ios build-app: exec failed: {err}"),
        ));
    }

    let out = json!({
        "ok": true,
        "action": "build-app",
        "dry_run": false,
        "source": source,
        "source_type": source_type,
        "build_dir": build_dir,
        "device": dev_slug,
        "scheme": if scheme.is_empty() { Value::Null } else { Value::String(scheme) },
        "configuration": configuration,
        "app_bundle": app_bundle,
        "bundle_id": if bundle_id.is_empty() { Value::Null } else { Value::String(bundle_id) },
        "install": install_app,
        "run": run_app,
    });
    print_json(&out);
    Ok(())
}

pub fn cmd_snapshot(cfg: &EnvConfig, args: &[String]) -> Result<(), ExitError> {
    let Some(snap_bin) = resolve_tool_bin(&cfg.snapshot_bin, "onix-ios-snapshot") else {
        return Err(ExitError::new(
            1,
            "onix-ios snapshot: onix-ios-snapshot is not available in this build or on PATH",
        ));
    };
    let data_root = resolve_data_root();
    let has_data_root = args
        .iter()
        .any(|a| a == "--data-root" || a.starts_with("--data-root="));

    let mut cmd = Command::new(&snap_bin);
    if !has_data_root
        && let Some(first) = args.first()
        && matches!(
            first.as_str(),
            "save" | "restore" | "list" | "diff" | "clone" | "delete"
        )
    {
        cmd.arg(first)
            .arg("--data-root")
            .arg(&data_root)
            .args(&args[1..]);
        let err = cmd.exec();
        return Err(ExitError::new(
            1,
            format!("onix-ios snapshot: exec {snap_bin}: {err}"),
        ));
    }
    let err = cmd.args(args).exec();
    Err(ExitError::new(
        1,
        format!("onix-ios snapshot: exec {snap_bin}: {err}"),
    ))
}

pub fn cmd_inspect(cfg: &EnvConfig, args: &[String]) -> Result<(), ExitError> {
    if args.is_empty() {
        return Err(ExitError::new(2, "onix-ios inspect: <PATH.app> is required"));
    }
    if args[0] == "-h" || args[0] == "--help" {
        print_usage_stdout();
        return Ok(());
    }
    let Some(mux_bin) = resolve_tool_bin(&cfg.scene_mux_bin, "onix-ios-scene-mux") else {
        return Err(ExitError::new(
            1,
            "onix-ios inspect: onix-ios-scene-mux is not available in this build or on PATH",
        ));
    };
    let err = Command::new(&mux_bin)
        .arg("inspect-app")
        .args(args)
        .exec();
    Err(ExitError::new(
        1,
        format!("onix-ios inspect: exec {mux_bin}: {err}"),
    ))
}
