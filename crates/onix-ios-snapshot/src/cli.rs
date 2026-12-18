// SPDX-License-Identifier: Apache-2.0

//! CLI argument parsing supporting `--data-root` and `--json` before or after
//! any subcommand, interleaved flags/positionals, `--flag=value`, and `--`.

use crate::ops::{CloneArgs, DeleteArgs, DiffArgs, ListArgs, RestoreArgs, SaveArgs};
use crate::store::DEFAULT_DEVICE;

#[derive(Debug, Clone)]
pub enum Subcommand {
    Save(SaveArgs),
    Restore(RestoreArgs),
    List(ListArgs),
    Diff(DiffArgs),
    Clone(CloneArgs),
    Delete(DeleteArgs),
}

impl Subcommand {
    pub fn action_name(&self) -> &'static str {
        match self {
            Self::Save(_) => "save",
            Self::Restore(_) => "restore",
            Self::List(_) => "list",
            Self::Diff(_) => "diff",
            Self::Clone(_) => "clone",
            Self::Delete(_) => "delete",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ParsedCli {
    pub data_root: Option<String>,
    pub json: bool,
    pub command: Subcommand,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseOutcome {
    Help(String),
    Error(String),
}

pub fn parse_args<I, S>(args: I) -> Result<ParsedCli, ParseOutcome>
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    let raw: Vec<String> = args.into_iter().map(Into::into).collect();
    let mut idx = 0usize;
    let mut global_data_root: Option<String> = None;
    let mut global_json = false;

    while idx < raw.len() {
        let arg = &raw[idx];
        match arg.as_str() {
            "-h" | "--help" => return Err(ParseOutcome::Help(usage_root())),
            "--json" => {
                global_json = true;
                idx += 1;
            }
            "--data-root" => {
                let val = take_value(&raw, &mut idx, "--data-root")?;
                global_data_root = Some(val);
            }
            other => {
                if let Some(val) = other.strip_prefix("--data-root=") {
                    global_data_root = Some(val.to_string());
                    idx += 1;
                } else if other.starts_with('-') {
                    return Err(ParseOutcome::Error(format!(
                        "unrecognized argument: {other}\n\n{}",
                        usage_root()
                    )));
                } else {
                    break;
                }
            }
        }
    }

    if idx >= raw.len() {
        return Err(ParseOutcome::Error(format!(
            "the following arguments are required: command\n\n{}",
            usage_root()
        )));
    }

    let cmd_name = raw[idx].as_str();
    let rest = &raw[idx + 1..];

    let (sub_data_root, sub_json, command) = match cmd_name {
        "save" => parse_save(rest)?,
        "restore" => parse_restore(rest)?,
        "list" => parse_list(rest)?,
        "diff" => parse_diff(rest)?,
        "clone" => parse_clone(rest)?,
        "delete" => parse_delete(rest)?,
        other => {
            return Err(ParseOutcome::Error(format!(
                "invalid choice: '{other}' (choose from 'save', 'restore', 'list', 'diff', 'clone', 'delete')"
            )));
        }
    };

    Ok(ParsedCli {
        data_root: sub_data_root.or(global_data_root),
        json: global_json || sub_json,
        command,
    })
}

fn take_value(args: &[String], idx: &mut usize, flag: &str) -> Result<String, ParseOutcome> {
    if *idx + 1 >= args.len() {
        return Err(ParseOutcome::Error(format!(
            "argument {flag}: expected one argument"
        )));
    }
    *idx += 1;
    let val = args[*idx].clone();
    *idx += 1;
    Ok(val)
}

fn match_value_flag(
    args: &[String],
    idx: &mut usize,
    flag: &str,
) -> Result<Option<String>, ParseOutcome> {
    let cur = args[*idx].as_str();
    if cur == flag {
        return take_value(args, idx, flag).map(Some);
    }
    if let Some(rest) = cur.strip_prefix(flag)
        && let Some(val) = rest.strip_prefix('=')
    {
        *idx += 1;
        return Ok(Some(val.to_string()));
    }
    Ok(None)
}

fn parse_save(args: &[String]) -> Result<(Option<String>, bool, Subcommand), ParseOutcome> {
    let mut sub_data_root = None;
    let mut sub_json = false;
    let mut device = DEFAULT_DEVICE.to_string();
    let mut app_container = None;
    let mut app = None;
    let mut note = String::new();
    let mut force = false;
    let mut positionals: Vec<String> = Vec::new();
    let mut after_dd = false;

    let mut idx = 0;
    while idx < args.len() {
        if !after_dd {
            match args[idx].as_str() {
                "--" => {
                    after_dd = true;
                    idx += 1;
                    continue;
                }
                "-h" | "--help" => return Err(ParseOutcome::Help(usage_save())),
                "--json" => {
                    sub_json = true;
                    idx += 1;
                    continue;
                }
                "--force" => {
                    force = true;
                    idx += 1;
                    continue;
                }
                _ => {}
            }
            if let Some(v) = match_value_flag(args, &mut idx, "--data-root")? {
                sub_data_root = Some(v);
                continue;
            }
            if let Some(v) = match_value_flag(args, &mut idx, "--device")? {
                device = v;
                continue;
            }
            if let Some(v) = match_value_flag(args, &mut idx, "--app-container")? {
                app_container = Some(v);
                continue;
            }
            if let Some(v) = match_value_flag(args, &mut idx, "--app")? {
                app = Some(v);
                continue;
            }
            if let Some(v) = match_value_flag(args, &mut idx, "--note")? {
                note = v;
                continue;
            }
            if args[idx].starts_with('-') {
                return Err(ParseOutcome::Error(format!(
                    "unrecognized argument for save: {}",
                    args[idx]
                )));
            }
        }
        positionals.push(args[idx].clone());
        idx += 1;
    }

    if positionals.is_empty() {
        return Err(ParseOutcome::Error(
            "save: the following arguments are required: NAME".to_string(),
        ));
    }
    if positionals.len() > 1 {
        return Err(ParseOutcome::Error(format!(
            "save: unrecognized arguments: {}",
            positionals[1..].join(" ")
        )));
    }

    Ok((
        sub_data_root,
        sub_json,
        Subcommand::Save(SaveArgs {
            name: positionals.remove(0),
            device,
            app_container,
            app,
            note,
            force,
        }),
    ))
}

fn parse_restore(args: &[String]) -> Result<(Option<String>, bool, Subcommand), ParseOutcome> {
    let mut sub_data_root = None;
    let mut sub_json = false;
    let mut device = None;
    let mut app_container = None;
    let mut app = None;
    let mut positionals: Vec<String> = Vec::new();
    let mut after_dd = false;

    let mut idx = 0;
    while idx < args.len() {
        if !after_dd {
            match args[idx].as_str() {
                "--" => {
                    after_dd = true;
                    idx += 1;
                    continue;
                }
                "-h" | "--help" => return Err(ParseOutcome::Help(usage_restore())),
                "--json" => {
                    sub_json = true;
                    idx += 1;
                    continue;
                }
                _ => {}
            }
            if let Some(v) = match_value_flag(args, &mut idx, "--data-root")? {
                sub_data_root = Some(v);
                continue;
            }
            if let Some(v) = match_value_flag(args, &mut idx, "--device")? {
                device = Some(v);
                continue;
            }
            if let Some(v) = match_value_flag(args, &mut idx, "--app-container")? {
                app_container = Some(v);
                continue;
            }
            if let Some(v) = match_value_flag(args, &mut idx, "--app")? {
                app = Some(v);
                continue;
            }
            if args[idx].starts_with('-') {
                return Err(ParseOutcome::Error(format!(
                    "unrecognized argument for restore: {}",
                    args[idx]
                )));
            }
        }
        positionals.push(args[idx].clone());
        idx += 1;
    }

    if positionals.is_empty() {
        return Err(ParseOutcome::Error(
            "restore: the following arguments are required: NAME".to_string(),
        ));
    }
    if positionals.len() > 1 {
        return Err(ParseOutcome::Error(format!(
            "restore: unrecognized arguments: {}",
            positionals[1..].join(" ")
        )));
    }

    Ok((
        sub_data_root,
        sub_json,
        Subcommand::Restore(RestoreArgs {
            name: positionals.remove(0),
            device,
            app_container,
            app,
        }),
    ))
}

fn parse_list(args: &[String]) -> Result<(Option<String>, bool, Subcommand), ParseOutcome> {
    let mut sub_data_root = None;
    let mut sub_json = false;
    let mut device = None;
    let mut app = None;

    let mut idx = 0;
    while idx < args.len() {
        match args[idx].as_str() {
            "-h" | "--help" => return Err(ParseOutcome::Help(usage_list())),
            "--json" => {
                sub_json = true;
                idx += 1;
                continue;
            }
            _ => {}
        }
        if let Some(v) = match_value_flag(args, &mut idx, "--data-root")? {
            sub_data_root = Some(v);
            continue;
        }
        if let Some(v) = match_value_flag(args, &mut idx, "--device")? {
            device = Some(v);
            continue;
        }
        if let Some(v) = match_value_flag(args, &mut idx, "--app")? {
            app = Some(v);
            continue;
        }
        return Err(ParseOutcome::Error(format!(
            "unrecognized argument for list: {}",
            args[idx]
        )));
    }

    Ok((
        sub_data_root,
        sub_json,
        Subcommand::List(ListArgs { device, app }),
    ))
}

fn parse_diff(args: &[String]) -> Result<(Option<String>, bool, Subcommand), ParseOutcome> {
    let mut sub_data_root = None;
    let mut sub_json = false;
    let mut positionals: Vec<String> = Vec::new();
    let mut after_dd = false;

    let mut idx = 0;
    while idx < args.len() {
        if !after_dd {
            match args[idx].as_str() {
                "--" => {
                    after_dd = true;
                    idx += 1;
                    continue;
                }
                "-h" | "--help" => return Err(ParseOutcome::Help(usage_diff())),
                "--json" => {
                    sub_json = true;
                    idx += 1;
                    continue;
                }
                _ => {}
            }
            if let Some(v) = match_value_flag(args, &mut idx, "--data-root")? {
                sub_data_root = Some(v);
                continue;
            }
            if args[idx].starts_with('-') {
                return Err(ParseOutcome::Error(format!(
                    "unrecognized argument for diff: {}",
                    args[idx]
                )));
            }
        }
        positionals.push(args[idx].clone());
        idx += 1;
    }

    if positionals.len() < 2 {
        return Err(ParseOutcome::Error(
            "diff: the following arguments are required: SNAP_A SNAP_B".to_string(),
        ));
    }
    if positionals.len() > 2 {
        return Err(ParseOutcome::Error(format!(
            "diff: unrecognized arguments: {}",
            positionals[2..].join(" ")
        )));
    }

    let snap_b = positionals.remove(1);
    let snap_a = positionals.remove(0);

    Ok((
        sub_data_root,
        sub_json,
        Subcommand::Diff(DiffArgs { snap_a, snap_b }),
    ))
}

fn parse_clone(args: &[String]) -> Result<(Option<String>, bool, Subcommand), ParseOutcome> {
    let mut sub_data_root = None;
    let mut sub_json = false;
    let mut force = false;
    let mut positionals: Vec<String> = Vec::new();
    let mut after_dd = false;

    let mut idx = 0;
    while idx < args.len() {
        if !after_dd {
            match args[idx].as_str() {
                "--" => {
                    after_dd = true;
                    idx += 1;
                    continue;
                }
                "-h" | "--help" => return Err(ParseOutcome::Help(usage_clone())),
                "--json" => {
                    sub_json = true;
                    idx += 1;
                    continue;
                }
                "--force" => {
                    force = true;
                    idx += 1;
                    continue;
                }
                _ => {}
            }
            if let Some(v) = match_value_flag(args, &mut idx, "--data-root")? {
                sub_data_root = Some(v);
                continue;
            }
            if args[idx].starts_with('-') {
                return Err(ParseOutcome::Error(format!(
                    "unrecognized argument for clone: {}",
                    args[idx]
                )));
            }
        }
        positionals.push(args[idx].clone());
        idx += 1;
    }

    if positionals.len() < 2 {
        return Err(ParseOutcome::Error(
            "clone: the following arguments are required: SRC_DEVICE DST_DEVICE".to_string(),
        ));
    }
    if positionals.len() > 2 {
        return Err(ParseOutcome::Error(format!(
            "clone: unrecognized arguments: {}",
            positionals[2..].join(" ")
        )));
    }

    let dst_device = positionals.remove(1);
    let src_device = positionals.remove(0);

    Ok((
        sub_data_root,
        sub_json,
        Subcommand::Clone(CloneArgs {
            src_device,
            dst_device,
            force,
        }),
    ))
}

fn parse_delete(args: &[String]) -> Result<(Option<String>, bool, Subcommand), ParseOutcome> {
    let mut sub_data_root = None;
    let mut sub_json = false;
    let mut positionals: Vec<String> = Vec::new();
    let mut after_dd = false;

    let mut idx = 0;
    while idx < args.len() {
        if !after_dd {
            match args[idx].as_str() {
                "--" => {
                    after_dd = true;
                    idx += 1;
                    continue;
                }
                "-h" | "--help" => return Err(ParseOutcome::Help(usage_delete())),
                "--json" => {
                    sub_json = true;
                    idx += 1;
                    continue;
                }
                _ => {}
            }
            if let Some(v) = match_value_flag(args, &mut idx, "--data-root")? {
                sub_data_root = Some(v);
                continue;
            }
            if args[idx].starts_with('-') {
                return Err(ParseOutcome::Error(format!(
                    "unrecognized argument for delete: {}",
                    args[idx]
                )));
            }
        }
        positionals.push(args[idx].clone());
        idx += 1;
    }

    if positionals.is_empty() {
        return Err(ParseOutcome::Error(
            "delete: the following arguments are required: NAME".to_string(),
        ));
    }
    if positionals.len() > 1 {
        return Err(ParseOutcome::Error(format!(
            "delete: unrecognized arguments: {}",
            positionals[1..].join(" ")
        )));
    }

    Ok((
        sub_data_root,
        sub_json,
        Subcommand::Delete(DeleteArgs {
            name: positionals.remove(0),
        }),
    ))
}

fn usage_root() -> String {
    "\
usage: onix-ios-snapshot [--data-root DIR] [--json] {save,restore,list,diff,clone,delete} ...

Instant CoW per-device & per-app state snapshots, diffing, cloning,
and atomic rollback for OnixOS iOS/iPadOS.

Subcommands:
  save     Save a device or app container snapshot
  restore  Verify manifest integrity and atomically restore a snapshot
  list     List snapshots sorted newest-first
  diff     Compare file manifests between two snapshots
  clone    Fast CoW reflink clone of device-a64-<src> -> device-a64-<dst>, stripping volatile files
  delete   Delete a saved snapshot

Options:
  --data-root DIR  Override X86SIM_DATA root directory (default: $X86SIM_DATA or ~/.local/share/x86sim)
  --json           Emit machine-readable JSON output
  -h, --help       Show this help message and exit"
        .to_string()
}

fn usage_save() -> String {
    "\
usage: onix-ios-snapshot save [--data-root DIR] [--json] [--device DEV] [--app-container DIR] [--app BUNDLE_ID] [--note TEXT] [--force] NAME"
        .to_string()
}

fn usage_restore() -> String {
    "\
usage: onix-ios-snapshot restore [--data-root DIR] [--json] [--device DEV] [--app-container DIR] [--app BUNDLE_ID] NAME"
        .to_string()
}

fn usage_list() -> String {
    "\
usage: onix-ios-snapshot list [--data-root DIR] [--json] [--device DEV] [--app BUNDLE_ID]"
        .to_string()
}

fn usage_diff() -> String {
    "\
usage: onix-ios-snapshot diff [--data-root DIR] [--json] SNAP_A SNAP_B"
        .to_string()
}

fn usage_clone() -> String {
    "\
usage: onix-ios-snapshot clone [--data-root DIR] [--json] [--force] SRC_DEVICE DST_DEVICE"
        .to_string()
}

fn usage_delete() -> String {
    "\
usage: onix-ios-snapshot delete [--data-root DIR] [--json] NAME"
        .to_string()
}
