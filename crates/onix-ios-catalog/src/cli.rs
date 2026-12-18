// SPDX-License-Identifier: Apache-2.0
//! CLI argument parser and subcommand dispatcher matching `onix-ios-catalog.py`.

use crate::builder::{BuildLocalArgs, cmd_build_local};
use crate::catalog::{cmd_info, cmd_list, cmd_search};
use crate::error::{CatalogError, DEFAULT_DEVICE, DEFAULT_IOS_VERSION, VERSION};
use crate::installer::{InstallArgs, InstallGithubArgs, cmd_install, cmd_install_github};
use crate::scaffold::{cmd_scaffold_c_gui, cmd_scaffold_demo};
use crate::tui::{StoreArgs, cmd_store};

pub enum CommandAction {
    Help(String),
    Version,
    List {
        catalog: Option<String>,
        category: Option<String>,
        ipad_only: bool,
        json: bool,
    },
    Search {
        catalog: Option<String>,
        query: String,
        category: Option<String>,
        ipad_only: bool,
        json: bool,
    },
    Info {
        catalog: Option<String>,
        app_id: String,
        device: String,
        json: bool,
    },
    InstallGithub(InstallGithubArgs),
    Install(InstallArgs),
    ScaffoldDemo {
        out_dir: String,
        name: Option<String>,
        bundle_id: Option<String>,
        force: bool,
        json: bool,
    },
    ScaffoldCGui {
        out_dir: String,
        name: Option<String>,
        bundle_id: Option<String>,
        width: i64,
        height: i64,
        force: bool,
        json: bool,
    },
    BuildLocal(Box<BuildLocalArgs>),
    Store(Box<StoreArgs>),
}

impl CommandAction {
    pub fn wants_json(&self) -> bool {
        match self {
            Self::List { json, .. }
            | Self::Search { json, .. }
            | Self::Info { json, .. }
            | Self::ScaffoldDemo { json, .. }
            | Self::ScaffoldCGui { json, .. } => *json,
            Self::InstallGithub(a) => a.json || a.dry_run,
            Self::Install(a) => a.json || a.dry_run,
            Self::BuildLocal(a) => a.json || a.dry_run,
            Self::Store(a) => a.json,
            Self::Help(_) | Self::Version => false,
        }
    }
}

pub fn top_help() -> String {
    format!(
        r#"usage: onix-ios-catalog [-h] [--catalog CATALOG] [--version]
                        {{list,search,info,install-github,install,scaffold-demo,scaffold-c-gui,build-local,store}} ...

Curated Open-Source iPadOS/iOS App Catalog, Zero-Mac Cross-Compile Builder & Onix App Center TUI for OnixOS

subcommands:
  list           List curated open-source apps
  search         Fuzzy-search curated open-source apps
  info           Show full metadata and install/build commands for an app
  install-github Install an unencrypted simulator .app.zip/.ipa release from GitHub (or fall back to build-app)
  install        Install or build an app by catalog ID
  scaffold-demo  Generate a minimal open-source SwiftUI iPad demo project for `onix-ios build-app`
  scaffold-c-gui Generate a zero-SDK pure-C arm64 iOS Simulator GUI app speaking onix-direct-surface-v1
  build-local    Zero-Mac local cross-compile builder targeting arm64-apple-ios17.0-simulator
  store          Interactive 'Onix App Center' TUI (with --headless-dump and --json modes)

options:
  -h, --help         Show this help message and exit
  --catalog CATALOG  Path to catalog.json (overrides ONIX_IOS_CATALOG_FILE)
  --version          Show program version ({VERSION}) and exit

Quick Zero-Mac arm64 iOS Simulator GUI workflow (Linux, zero Apple SDK):
  onix-ios-catalog scaffold-c-gui ./OnixDirectCard --name OnixDirectCard
  onix-ios-catalog build-local ./OnixDirectCard --toolchain clang
  onix-ios-direct-exec run-with-surface ./OnixDirectCard/.onix-build/OnixDirectCard.app"#
    )
}

fn subcommand_help(sub: &str) -> String {
    match sub {
        "list" => "usage: onix-ios-catalog list [--catalog FILE] [--category CAT] [--ipad-only] [--json]".to_string(),
        "search" => "usage: onix-ios-catalog search QUERY [--catalog FILE] [--category CAT] [--ipad-only] [--json]".to_string(),
        "info" => "usage: onix-ios-catalog info APP_ID [--catalog FILE] [--device DEV] [--json]".to_string(),
        "install-github" => "usage: onix-ios-catalog install-github TARGET [--asset-pattern PAT] [--onix-ios-bin BIN] [--device DEV] [--scheme SCHEME] [--build-fallback] [--run] [--dry-run] [--release-json FILE] [--json]".to_string(),
        "install" => "usage: onix-ios-catalog install CATALOG_ID [--catalog FILE] [--device DEV] [--onix-ios-bin BIN] [--asset-pattern PAT] [--release-json FILE] [--build-fallback] [--run] [--dry-run] [--json]".to_string(),
        "scaffold-demo" => "usage: onix-ios-catalog scaffold-demo OUT_DIR [--name NAME] [--bundle-id ID] [--force] [--json]".to_string(),
        "scaffold-c-gui" => "usage: onix-ios-catalog scaffold-c-gui OUT_DIR [--name NAME] [--bundle-id ID] [--width W] [--height H] [--force] [--json]".to_string(),
        "build-local" => "usage: onix-ios-catalog build-local PROJECT_DIR [--out DIR] [--name NAME] [--bundle-id ID] [--scheme SCHEME] [--ios-version VER] [--toolchain {auto,clang,swiftc,zig}] [--sdk DIR] [--clang-bin BIN] [--lld-bin BIN] [--swiftc-bin BIN] [--zig-bin BIN] [--ssh-bin BIN] [--plist-format {xml,binary}] [--emit-macho-stub] [--remote-mac HOST] [--watch] [--watch-once] [--watch-wait-change] [--watch-interval SEC] [--watch-timeout SEC] [--on-rebuild CMD] [--onix-ios-bin BIN] [--device DEV] [--dry-run] [--json]".to_string(),
        "store" => "usage: onix-ios-catalog store [--catalog FILE] [--category CAT] [--ipad-only] [--search QUERY] [--select ID] [--installed-dir DIR] [--headless-dump] [--json] [--device DEV] [--onix-ios-bin BIN] [--snapshot-bin BIN] [--width N]".to_string(),
        _ => top_help(),
    }
}

/// Split `--flag=value` into `("--flag", Some("value"))` or return `(arg, None)`.
fn split_flag(arg: &str) -> (&str, Option<&str>) {
    if arg.starts_with("--")
        && let Some((k, v)) = arg.split_once('=')
    {
        return (k, Some(v));
    }
    (arg, None)
}

fn take_val(
    flag: &str,
    inline: Option<&str>,
    args: &[String],
    idx: &mut usize,
) -> Result<String, CatalogError> {
    if let Some(v) = inline {
        return Ok(v.to_string());
    }
    if *idx + 1 >= args.len() {
        return Err(CatalogError::new(
            format!("argument {flag}: expected one argument"),
            2,
        ));
    }
    *idx += 1;
    Ok(args[*idx].clone())
}

pub fn parse_args(raw_args: &[String]) -> Result<CommandAction, CatalogError> {
    let mut global_catalog: Option<String> = None;
    let mut i = 0usize;

    while i < raw_args.len() {
        let arg = &raw_args[i];
        let (flag, inline) = split_flag(arg);
        match flag {
            "-h" | "--help" => return Ok(CommandAction::Help(top_help())),
            "--version" => return Ok(CommandAction::Version),
            "--catalog" => {
                global_catalog = Some(take_val(flag, inline, raw_args, &mut i)?);
                i += 1;
            }
            _ if arg.starts_with('-') => {
                return Err(CatalogError::new(
                    format!("unrecognized argument: {arg}"),
                    2,
                ));
            }
            _ => break,
        }
    }

    if i >= raw_args.len() {
        return Err(CatalogError::new(
            "the following arguments are required: subcommand (use --help for usage)",
            2,
        ));
    }

    let sub = raw_args[i].as_str();
    let rest = &raw_args[i + 1..];

    // Check for subcommand --help/-h early
    for tok in rest {
        if tok == "--" {
            break;
        }
        if tok == "-h" || tok == "--help" {
            return Ok(CommandAction::Help(subcommand_help(sub)));
        }
    }

    match sub {
        "list" => parse_list(rest, global_catalog),
        "search" => parse_search(rest, global_catalog),
        "info" => parse_info(rest, global_catalog),
        "install-github" => parse_install_github(rest, global_catalog),
        "install" => parse_install(rest, global_catalog),
        "scaffold-demo" => parse_scaffold_demo(rest, global_catalog),
        "scaffold-c-gui" => parse_scaffold_c_gui(rest, global_catalog),
        "build-local" => parse_build_local(rest, global_catalog),
        "store" => parse_store(rest, global_catalog),
        other => Err(CatalogError::new(
            format!("invalid subcommand '{other}' (use --help for available subcommands)"),
            2,
        )),
    }
}

fn parse_list(args: &[String], mut catalog: Option<String>) -> Result<CommandAction, CatalogError> {
    let mut category: Option<String> = None;
    let mut ipad_only = false;
    let mut json = false;
    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_flag(&args[i]);
        match flag {
            "--catalog" => catalog = Some(take_val(flag, inline, args, &mut i)?),
            "--category" => category = Some(take_val(flag, inline, args, &mut i)?),
            "--ipad-only" => ipad_only = true,
            "--json" => json = true,
            other => return Err(CatalogError::new(format!("unrecognized argument: {other}"), 2)),
        }
        i += 1;
    }
    Ok(CommandAction::List {
        catalog,
        category,
        ipad_only,
        json,
    })
}

fn parse_search(args: &[String], mut catalog: Option<String>) -> Result<CommandAction, CatalogError> {
    let mut query: Option<String> = None;
    let mut category: Option<String> = None;
    let mut ipad_only = false;
    let mut json = false;
    let mut i = 0;
    let mut positional_only = false;
    while i < args.len() {
        if !positional_only && args[i] == "--" {
            positional_only = true;
            i += 1;
            continue;
        }
        if !positional_only && args[i].starts_with('-') {
            let (flag, inline) = split_flag(&args[i]);
            match flag {
                "--catalog" => catalog = Some(take_val(flag, inline, args, &mut i)?),
                "--category" => category = Some(take_val(flag, inline, args, &mut i)?),
                "--ipad-only" => ipad_only = true,
                "--json" => json = true,
                other => return Err(CatalogError::new(format!("unrecognized argument: {other}"), 2)),
            }
        } else if query.is_none() {
            query = Some(args[i].clone());
        } else {
            return Err(CatalogError::new(
                format!("unrecognized argument: {}", args[i]),
                2,
            ));
        }
        i += 1;
    }
    let query = query.ok_or_else(|| CatalogError::new("search requires QUERY argument", 2))?;
    Ok(CommandAction::Search {
        catalog,
        query,
        category,
        ipad_only,
        json,
    })
}

fn parse_info(args: &[String], mut catalog: Option<String>) -> Result<CommandAction, CatalogError> {
    let mut app_id: Option<String> = None;
    let mut device = DEFAULT_DEVICE.to_string();
    let mut json = false;
    let mut i = 0;
    let mut positional_only = false;
    while i < args.len() {
        if !positional_only && args[i] == "--" {
            positional_only = true;
            i += 1;
            continue;
        }
        if !positional_only && args[i].starts_with('-') {
            let (flag, inline) = split_flag(&args[i]);
            match flag {
                "--catalog" => catalog = Some(take_val(flag, inline, args, &mut i)?),
                "--device" => device = take_val(flag, inline, args, &mut i)?,
                "--json" => json = true,
                other => return Err(CatalogError::new(format!("unrecognized argument: {other}"), 2)),
            }
        } else if app_id.is_none() {
            app_id = Some(args[i].clone());
        } else {
            return Err(CatalogError::new(
                format!("unrecognized argument: {}", args[i]),
                2,
            ));
        }
        i += 1;
    }
    let app_id = app_id.ok_or_else(|| CatalogError::new("info requires APP_ID argument", 2))?;
    Ok(CommandAction::Info {
        catalog,
        app_id,
        device,
        json,
    })
}

fn parse_install_github(
    args: &[String],
    _catalog: Option<String>,
) -> Result<CommandAction, CatalogError> {
    let mut target: Option<String> = None;
    let mut asset_pattern: Option<String> = None;
    let mut onix_ios_bin: Option<String> = None;
    let mut device = DEFAULT_DEVICE.to_string();
    let mut scheme: Option<String> = None;
    let mut build_fallback = false;
    let mut run = false;
    let mut dry_run = false;
    let mut release_json: Option<String> = None;
    let mut json = false;
    let mut i = 0;
    let mut positional_only = false;
    while i < args.len() {
        if !positional_only && args[i] == "--" {
            positional_only = true;
            i += 1;
            continue;
        }
        if !positional_only && args[i].starts_with('-') {
            let (flag, inline) = split_flag(&args[i]);
            match flag {
                "--catalog" => {
                    let _ = take_val(flag, inline, args, &mut i)?;
                }
                "--asset-pattern" => asset_pattern = Some(take_val(flag, inline, args, &mut i)?),
                "--onix-ios-bin" => onix_ios_bin = Some(take_val(flag, inline, args, &mut i)?),
                "--device" => device = take_val(flag, inline, args, &mut i)?,
                "--scheme" => scheme = Some(take_val(flag, inline, args, &mut i)?),
                "--build-fallback" => build_fallback = true,
                "--run" => run = true,
                "--dry-run" => dry_run = true,
                "--release-json" => release_json = Some(take_val(flag, inline, args, &mut i)?),
                "--json" => json = true,
                other => return Err(CatalogError::new(format!("unrecognized argument: {other}"), 2)),
            }
        } else if target.is_none() {
            target = Some(args[i].clone());
        } else {
            return Err(CatalogError::new(
                format!("unrecognized argument: {}", args[i]),
                2,
            ));
        }
        i += 1;
    }
    let target =
        target.ok_or_else(|| CatalogError::new("install-github requires TARGET argument", 2))?;
    Ok(CommandAction::InstallGithub(InstallGithubArgs {
        target,
        asset_pattern,
        onix_ios_bin,
        device,
        scheme,
        build_fallback,
        run,
        dry_run,
        release_json,
        json,
    }))
}

fn parse_install(
    args: &[String],
    mut catalog: Option<String>,
) -> Result<CommandAction, CatalogError> {
    let mut catalog_id: Option<String> = None;
    let mut device = DEFAULT_DEVICE.to_string();
    let mut onix_ios_bin: Option<String> = None;
    let mut asset_pattern: Option<String> = None;
    let mut release_json: Option<String> = None;
    let mut build_fallback = false;
    let mut run = false;
    let mut dry_run = false;
    let mut json = false;
    let mut i = 0;
    let mut positional_only = false;
    while i < args.len() {
        if !positional_only && args[i] == "--" {
            positional_only = true;
            i += 1;
            continue;
        }
        if !positional_only && args[i].starts_with('-') {
            let (flag, inline) = split_flag(&args[i]);
            match flag {
                "--catalog" => catalog = Some(take_val(flag, inline, args, &mut i)?),
                "--device" => device = take_val(flag, inline, args, &mut i)?,
                "--onix-ios-bin" => onix_ios_bin = Some(take_val(flag, inline, args, &mut i)?),
                "--asset-pattern" => asset_pattern = Some(take_val(flag, inline, args, &mut i)?),
                "--release-json" => release_json = Some(take_val(flag, inline, args, &mut i)?),
                "--build-fallback" => build_fallback = true,
                "--run" => run = true,
                "--dry-run" => dry_run = true,
                "--json" => json = true,
                other => return Err(CatalogError::new(format!("unrecognized argument: {other}"), 2)),
            }
        } else if catalog_id.is_none() {
            catalog_id = Some(args[i].clone());
        } else {
            return Err(CatalogError::new(
                format!("unrecognized argument: {}", args[i]),
                2,
            ));
        }
        i += 1;
    }
    let catalog_id =
        catalog_id.ok_or_else(|| CatalogError::new("install requires CATALOG_ID argument", 2))?;
    Ok(CommandAction::Install(InstallArgs {
        catalog,
        catalog_id,
        device,
        onix_ios_bin,
        asset_pattern,
        release_json,
        build_fallback,
        run,
        dry_run,
        json,
    }))
}

fn parse_scaffold_demo(
    args: &[String],
    _catalog: Option<String>,
) -> Result<CommandAction, CatalogError> {
    let mut out_dir: Option<String> = None;
    let mut name: Option<String> = None;
    let mut bundle_id: Option<String> = None;
    let mut force = false;
    let mut json = false;
    let mut i = 0;
    let mut positional_only = false;
    while i < args.len() {
        if !positional_only && args[i] == "--" {
            positional_only = true;
            i += 1;
            continue;
        }
        if !positional_only && args[i].starts_with('-') {
            let (flag, inline) = split_flag(&args[i]);
            match flag {
                "--catalog" => {
                    let _ = take_val(flag, inline, args, &mut i)?;
                }
                "--name" => name = Some(take_val(flag, inline, args, &mut i)?),
                "--bundle-id" => bundle_id = Some(take_val(flag, inline, args, &mut i)?),
                "--force" => force = true,
                "--json" => json = true,
                other => return Err(CatalogError::new(format!("unrecognized argument: {other}"), 2)),
            }
        } else if out_dir.is_none() {
            out_dir = Some(args[i].clone());
        } else {
            return Err(CatalogError::new(
                format!("unrecognized argument: {}", args[i]),
                2,
            ));
        }
        i += 1;
    }
    let out_dir =
        out_dir.ok_or_else(|| CatalogError::new("scaffold-demo requires OUT_DIR argument", 2))?;
    Ok(CommandAction::ScaffoldDemo {
        out_dir,
        name,
        bundle_id,
        force,
        json,
    })
}

fn parse_scaffold_c_gui(
    args: &[String],
    _catalog: Option<String>,
) -> Result<CommandAction, CatalogError> {
    let mut out_dir: Option<String> = None;
    let mut name: Option<String> = None;
    let mut bundle_id: Option<String> = None;
    let mut width: i64 = 640;
    let mut height: i64 = 480;
    let mut force = false;
    let mut json = false;
    let mut i = 0;
    let mut positional_only = false;
    while i < args.len() {
        if !positional_only && args[i] == "--" {
            positional_only = true;
            i += 1;
            continue;
        }
        if !positional_only && args[i].starts_with('-') {
            let (flag, inline) = split_flag(&args[i]);
            match flag {
                "--catalog" => {
                    let _ = take_val(flag, inline, args, &mut i)?;
                }
                "--name" => name = Some(take_val(flag, inline, args, &mut i)?),
                "--bundle-id" => bundle_id = Some(take_val(flag, inline, args, &mut i)?),
                "--width" => {
                    let v = take_val(flag, inline, args, &mut i)?;
                    width = v.parse::<i64>().map_err(|_| {
                        CatalogError::new(format!("invalid --width integer: '{v}'"), 2)
                    })?;
                }
                "--height" => {
                    let v = take_val(flag, inline, args, &mut i)?;
                    height = v.parse::<i64>().map_err(|_| {
                        CatalogError::new(format!("invalid --height integer: '{v}'"), 2)
                    })?;
                }
                "--force" => force = true,
                "--json" => json = true,
                other => return Err(CatalogError::new(format!("unrecognized argument: {other}"), 2)),
            }
        } else if out_dir.is_none() {
            out_dir = Some(args[i].clone());
        } else {
            return Err(CatalogError::new(
                format!("unrecognized argument: {}", args[i]),
                2,
            ));
        }
        i += 1;
    }
    let out_dir =
        out_dir.ok_or_else(|| CatalogError::new("scaffold-c-gui requires OUT_DIR argument", 2))?;
    Ok(CommandAction::ScaffoldCGui {
        out_dir,
        name,
        bundle_id,
        width,
        height,
        force,
        json,
    })
}

fn parse_build_local(
    args: &[String],
    _catalog: Option<String>,
) -> Result<CommandAction, CatalogError> {
    let mut project_dir: Option<String> = None;
    let mut out: Option<String> = None;
    let mut name: Option<String> = None;
    let mut bundle_id: Option<String> = None;
    let mut scheme: Option<String> = None;
    let mut ios_version = DEFAULT_IOS_VERSION.to_string();
    let mut toolchain = "auto".to_string();
    let mut sdk: Option<String> = None;
    let mut clang_bin: Option<String> = None;
    let mut lld_bin: Option<String> = None;
    let mut swiftc_bin: Option<String> = None;
    let mut zig_bin: Option<String> = None;
    let mut ssh_bin: Option<String> = None;
    let mut plist_format = "xml".to_string();
    let mut emit_macho_stub = false;
    let mut remote_mac: Option<String> = None;
    let mut watch = false;
    let mut watch_once = false;
    let mut watch_wait_change = false;
    let mut watch_interval: f64 = 0.5;
    let mut watch_timeout: f64 = 10.0;
    let mut on_rebuild: Option<String> = None;
    let mut onix_ios_bin: Option<String> = None;
    let mut device = DEFAULT_DEVICE.to_string();
    let mut dry_run = false;
    let mut json = false;

    let mut i = 0;
    let mut positional_only = false;
    while i < args.len() {
        if !positional_only && args[i] == "--" {
            positional_only = true;
            i += 1;
            continue;
        }
        if !positional_only && args[i].starts_with('-') {
            let (flag, inline) = split_flag(&args[i]);
            match flag {
                "--catalog" => {
                    let _ = take_val(flag, inline, args, &mut i)?;
                }
                "--out" => out = Some(take_val(flag, inline, args, &mut i)?),
                "--name" => name = Some(take_val(flag, inline, args, &mut i)?),
                "--bundle-id" => bundle_id = Some(take_val(flag, inline, args, &mut i)?),
                "--scheme" => scheme = Some(take_val(flag, inline, args, &mut i)?),
                "--ios-version" => ios_version = take_val(flag, inline, args, &mut i)?,
                "--toolchain" => {
                    let v = take_val(flag, inline, args, &mut i)?;
                    if !matches!(v.as_str(), "auto" | "clang" | "swiftc" | "zig") {
                        return Err(CatalogError::new(
                            format!(
                                "invalid --toolchain choice '{v}' (choose from 'auto', 'clang', 'swiftc', 'zig')"
                            ),
                            2,
                        ));
                    }
                    toolchain = v;
                }
                "--sdk" => sdk = Some(take_val(flag, inline, args, &mut i)?),
                "--clang-bin" => clang_bin = Some(take_val(flag, inline, args, &mut i)?),
                "--lld-bin" => lld_bin = Some(take_val(flag, inline, args, &mut i)?),
                "--swiftc-bin" => swiftc_bin = Some(take_val(flag, inline, args, &mut i)?),
                "--zig-bin" => zig_bin = Some(take_val(flag, inline, args, &mut i)?),
                "--ssh-bin" => ssh_bin = Some(take_val(flag, inline, args, &mut i)?),
                "--plist-format" => {
                    let v = take_val(flag, inline, args, &mut i)?;
                    if !matches!(v.as_str(), "xml" | "binary") {
                        return Err(CatalogError::new(
                            format!("invalid --plist-format choice '{v}' (choose from 'xml', 'binary')"),
                            2,
                        ));
                    }
                    plist_format = v;
                }
                "--emit-macho-stub" => emit_macho_stub = true,
                "--remote-mac" => remote_mac = Some(take_val(flag, inline, args, &mut i)?),
                "--watch" => watch = true,
                "--watch-once" => watch_once = true,
                "--watch-wait-change" => watch_wait_change = true,
                "--watch-interval" => {
                    let v = take_val(flag, inline, args, &mut i)?;
                    watch_interval = v.parse::<f64>().map_err(|_| {
                        CatalogError::new(format!("invalid --watch-interval float: '{v}'"), 2)
                    })?;
                }
                "--watch-timeout" => {
                    let v = take_val(flag, inline, args, &mut i)?;
                    watch_timeout = v.parse::<f64>().map_err(|_| {
                        CatalogError::new(format!("invalid --watch-timeout float: '{v}'"), 2)
                    })?;
                }
                "--on-rebuild" => on_rebuild = Some(take_val(flag, inline, args, &mut i)?),
                "--onix-ios-bin" => onix_ios_bin = Some(take_val(flag, inline, args, &mut i)?),
                "--device" => device = take_val(flag, inline, args, &mut i)?,
                "--dry-run" => dry_run = true,
                "--json" => json = true,
                other => return Err(CatalogError::new(format!("unrecognized argument: {other}"), 2)),
            }
        } else if project_dir.is_none() {
            project_dir = Some(args[i].clone());
        } else {
            return Err(CatalogError::new(
                format!("unrecognized argument: {}", args[i]),
                2,
            ));
        }
        i += 1;
    }

    let project_dir = project_dir
        .ok_or_else(|| CatalogError::new("build-local requires PROJECT_DIR argument", 2))?;
    Ok(CommandAction::BuildLocal(Box::new(BuildLocalArgs {
        project_dir,
        out,
        name,
        bundle_id,
        scheme,
        ios_version,
        toolchain,
        sdk,
        clang_bin,
        lld_bin,
        swiftc_bin,
        zig_bin,
        ssh_bin,
        plist_format,
        emit_macho_stub,
        remote_mac,
        watch,
        watch_once,
        watch_wait_change,
        watch_interval,
        watch_timeout,
        on_rebuild,
        onix_ios_bin,
        device,
        dry_run,
        json,
    })))
}

fn parse_store(args: &[String], mut catalog: Option<String>) -> Result<CommandAction, CatalogError> {
    let mut category: Option<String> = None;
    let mut ipad_only = false;
    let mut search: Option<String> = None;
    let mut select: Option<String> = None;
    let mut installed_dir: Vec<String> = Vec::new();
    let mut headless_dump = false;
    let mut json = false;
    let mut device = DEFAULT_DEVICE.to_string();
    let mut onix_ios_bin: Option<String> = None;
    let mut snapshot_bin: Option<String> = None;
    let mut width: usize = 108;

    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_flag(&args[i]);
        match flag {
            "--catalog" => catalog = Some(take_val(flag, inline, args, &mut i)?),
            "--category" => category = Some(take_val(flag, inline, args, &mut i)?),
            "--ipad-only" => ipad_only = true,
            "--search" => search = Some(take_val(flag, inline, args, &mut i)?),
            "--select" => select = Some(take_val(flag, inline, args, &mut i)?),
            "--installed-dir" => installed_dir.push(take_val(flag, inline, args, &mut i)?),
            "--headless-dump" => headless_dump = true,
            "--json" => json = true,
            "--device" => device = take_val(flag, inline, args, &mut i)?,
            "--onix-ios-bin" => onix_ios_bin = Some(take_val(flag, inline, args, &mut i)?),
            "--snapshot-bin" => snapshot_bin = Some(take_val(flag, inline, args, &mut i)?),
            "--width" => {
                let v = take_val(flag, inline, args, &mut i)?;
                width = v.parse::<usize>().map_err(|_| {
                    CatalogError::new(format!("invalid --width integer: '{v}'"), 2)
                })?;
            }
            other => return Err(CatalogError::new(format!("unrecognized argument: {other}"), 2)),
        }
        i += 1;
    }

    Ok(CommandAction::Store(Box::new(StoreArgs {
        catalog,
        category,
        ipad_only,
        search,
        select,
        installed_dir: if installed_dir.is_empty() {
            None
        } else {
            Some(installed_dir)
        },
        headless_dump,
        json,
        device,
        onix_ios_bin,
        snapshot_bin,
        width,
    })))
}

pub fn dispatch(action: CommandAction) -> Result<i32, CatalogError> {
    match action {
        CommandAction::Help(text) => {
            println!("{text}");
            Ok(0)
        }
        CommandAction::Version => {
            println!("onix-ios-catalog {VERSION}");
            Ok(0)
        }
        CommandAction::List {
            catalog,
            category,
            ipad_only,
            json,
        } => cmd_list(catalog.as_deref(), category.as_deref(), ipad_only, json),
        CommandAction::Search {
            catalog,
            query,
            category,
            ipad_only,
            json,
        } => cmd_search(
            catalog.as_deref(),
            &query,
            category.as_deref(),
            ipad_only,
            json,
        ),
        CommandAction::Info {
            catalog,
            app_id,
            device,
            json,
        } => cmd_info(catalog.as_deref(), &app_id, &device, json),
        CommandAction::InstallGithub(args) => cmd_install_github(&args),
        CommandAction::Install(args) => cmd_install(&args),
        CommandAction::ScaffoldDemo {
            out_dir,
            name,
            bundle_id,
            force,
            json,
        } => cmd_scaffold_demo(
            &out_dir,
            name.as_deref(),
            bundle_id.as_deref(),
            force,
            json,
        ),
        CommandAction::ScaffoldCGui {
            out_dir,
            name,
            bundle_id,
            width,
            height,
            force,
            json,
        } => cmd_scaffold_c_gui(
            &out_dir,
            name.as_deref(),
            bundle_id.as_deref(),
            width,
            height,
            force,
            json,
        ),
        CommandAction::BuildLocal(args) => cmd_build_local(&args),
        CommandAction::Store(args) => cmd_store(&args),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|x| (*x).to_string()).collect()
    }

    #[test]
    fn test_parse_version_and_help() {
        assert!(matches!(
            parse_args(&s(&["--version"])).expect("ver"),
            CommandAction::Version
        ));
        assert!(matches!(
            parse_args(&s(&["--help"])).expect("help"),
            CommandAction::Help(_)
        ));
        assert!(matches!(
            parse_args(&s(&["build-local", "--help"])).expect("sub help"),
            CommandAction::Help(_)
        ));
    }

    #[test]
    fn test_parse_global_and_subcommand_flags() {
        let act = parse_args(&s(&[
            "--catalog=/tmp/c.json",
            "list",
            "--ipad-only",
            "--category=developer",
            "--json",
        ]))
        .expect("list");
        assert!(act.wants_json());
        match act {
            CommandAction::List {
                catalog,
                category,
                ipad_only,
                json,
            } => {
                assert_eq!(catalog.as_deref(), Some("/tmp/c.json"));
                assert_eq!(category.as_deref(), Some("developer"));
                assert!(ipad_only);
                assert!(json);
            }
            _ => panic!("expected List"),
        }

        let store = parse_args(&s(&[
            "store",
            "--installed-dir",
            "/a",
            "--installed-dir",
            "/b",
            "--headless-dump",
            "--width=120",
        ]))
        .expect("store");
        match store {
            CommandAction::Store(st) => {
                assert_eq!(st.installed_dir, Some(vec!["/a".to_string(), "/b".to_string()]));
                assert!(st.headless_dump);
                assert_eq!(st.width, 120);
            }
            _ => panic!("expected Store"),
        }

        assert!(parse_args(&s(&["build-local", "./p", "--toolchain", "bogus"])).is_err());
    }
}
