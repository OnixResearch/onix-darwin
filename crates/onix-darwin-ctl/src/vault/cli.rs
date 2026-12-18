// SPDX-License-Identifier: Apache-2.0

//! CLI argument parsing and subcommand dispatch for `onix-apple-vault`.

use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

use serde_json::{Value, json};

use crate::vault::macho::inspect_ipa;
use crate::vault::{
    MANIFEST_SCHEMA, VAULT_SUBDIRS, default_vault_dir, init_vault, is_in_nix_store,
    verify_manifest, which_tool,
};

const TOP_HELP: &str = "\
usage: onix-apple-vault [-h] {init,verify-manifest,inspect-ipa,apfs-create,apfs-ls,apfs-cat} ...

Onix Darwin BYO Apple asset vault verifier, IPA inspector, and rootless APFS wrapper

positional arguments:
  {init,verify-manifest,inspect-ipa,apfs-create,apfs-ls,apfs-cat}
    init                Initialize structured 0700 BYO Apple asset vault directories
    verify-manifest     Fail-closed validator for onix-apple-vault-manifest-v1
    inspect-ipa         Inspect IPA ZIP + Mach-O 64-bit/FAT headers (zero decryption)
    apfs-create         Create a rootless APFS image via hakios-mkapfs subprocess
    apfs-ls             List an APFS directory via hakios-apfs-tool subprocess
    apfs-cat            Read a file from an APFS image via hakios-apfs-tool subprocess

options:
  -h, --help            show this help message and exit";

fn split_flag_value(arg: &str) -> (&str, Option<&str>) {
    if let Some((flag, val)) = arg.split_once('=') {
        (flag, Some(val))
    } else {
        (arg, None)
    }
}

fn next_value(
    args: &[String],
    idx: &mut usize,
    inline: Option<&str>,
    flag: &str,
) -> Result<String, String> {
    if let Some(v) = inline {
        return Ok(v.to_string());
    }
    if *idx + 1 >= args.len() {
        return Err(format!("argument {flag}: expected one argument"));
    }
    *idx += 1;
    Ok(args[*idx].clone())
}

fn emit_json(val: &Value) {
    if let Ok(s) = serde_json::to_string_pretty(val) {
        println!("{s}");
    }
}

fn cmd_init(args: &[String]) -> i32 {
    let mut vault_dir: Option<String> = None;
    let mut as_json = false;
    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_flag_value(&args[i]);
        match flag {
            "-h" | "--help" => {
                println!(
                    "usage: onix-apple-vault init [-h] [--vault-dir VAULT_DIR] [--json]\n\n\
                     Initialize structured 0700 BYO Apple asset vault directories"
                );
                return 0;
            }
            "--vault-dir" => match next_value(args, &mut i, inline, "--vault-dir") {
                Ok(v) => vault_dir = Some(v),
                Err(e) => {
                    eprintln!("onix-apple-vault init: error: {e}");
                    return 2;
                }
            },
            "--json" => as_json = true,
            other => {
                eprintln!("onix-apple-vault init: error: unrecognized argument: {other}");
                return 2;
            }
        }
        i += 1;
    }

    let dir = match vault_dir {
        Some(d) => PathBuf::from(d),
        None => default_vault_dir(),
    };

    match init_vault(&dir) {
        Ok(val) => {
            if as_json {
                emit_json(&val);
            } else {
                println!(
                    "Initialized BYO Apple asset vault at {} (mode 0700)",
                    dir.display()
                );
                for sub in VAULT_SUBDIRS {
                    println!("  - {}/", dir.join(sub).display());
                }
                println!("  - {}", dir.join("README.md").display());
            }
            0
        }
        Err(msg) => {
            if as_json {
                emit_json(&json!({"ok": false, "error": msg}));
            } else {
                eprintln!("error: {msg}");
            }
            1
        }
    }
}

fn cmd_verify_manifest(args: &[String]) -> i32 {
    let mut manifest: Option<String> = None;
    let mut as_json = false;
    let mut metadata_only = false;
    let mut i = 0;
    while i < args.len() {
        let (flag, _) = split_flag_value(&args[i]);
        match flag {
            "-h" | "--help" => {
                println!(
                    "usage: onix-apple-vault verify-manifest [-h] [--json] [--metadata-only] manifest\n\n\
                     Fail-closed validator for onix-apple-vault-manifest-v1"
                );
                return 0;
            }
            "--json" => as_json = true,
            "--metadata-only" => metadata_only = true,
            other if other.starts_with('-') => {
                eprintln!("onix-apple-vault verify-manifest: error: unrecognized argument: {other}");
                return 2;
            }
            pos => {
                if manifest.is_some() {
                    eprintln!("onix-apple-vault verify-manifest: error: unexpected argument: {pos}");
                    return 2;
                }
                manifest = Some(pos.to_string());
            }
        }
        i += 1;
    }

    let Some(manifest_str) = manifest else {
        eprintln!("onix-apple-vault verify-manifest: error: the following arguments are required: manifest");
        return 2;
    };

    let res = verify_manifest(PathBuf::from(&manifest_str).as_path(), metadata_only);
    if as_json {
        emit_json(&res.to_json());
    } else if res.ok {
        let mode = if metadata_only {
            "metadata-only".to_string()
        } else {
            format!("{} sha256 verified", res.checked_hashes)
        };
        println!(
            "OK: {MANIFEST_SCHEMA} valid ({} assets, {mode})",
            res.asset_count
        );
    } else {
        eprintln!(
            "FAIL: manifest verification failed with {} error(s):",
            res.errors.len()
        );
        for err in &res.errors {
            eprintln!("  - {err}");
        }
    }
    if res.ok { 0 } else { 1 }
}

fn cmd_inspect_ipa(args: &[String]) -> i32 {
    let mut ipa: Option<String> = None;
    let mut as_json = false;
    let mut i = 0;
    while i < args.len() {
        let (flag, _) = split_flag_value(&args[i]);
        match flag {
            "-h" | "--help" => {
                println!(
                    "usage: onix-apple-vault inspect-ipa [-h] [--json] ipa\n\n\
                     Inspect IPA ZIP + Mach-O 64-bit/FAT headers (zero decryption)"
                );
                return 0;
            }
            "--json" => as_json = true,
            other if other.starts_with('-') => {
                eprintln!("onix-apple-vault inspect-ipa: error: unrecognized argument: {other}");
                return 2;
            }
            pos => {
                if ipa.is_some() {
                    eprintln!("onix-apple-vault inspect-ipa: error: unexpected argument: {pos}");
                    return 2;
                }
                ipa = Some(pos.to_string());
            }
        }
        i += 1;
    }

    let Some(ipa_str) = ipa else {
        eprintln!("onix-apple-vault inspect-ipa: error: the following arguments are required: ipa");
        return 2;
    };

    let ipa_path = PathBuf::from(&ipa_str);
    match inspect_ipa(&ipa_path) {
        Ok(res) => {
            if as_json {
                emit_json(&res);
            } else {
                let bundle_id = res
                    .get("bundle_id")
                    .and_then(Value::as_str)
                    .unwrap_or("None");
                let executable = res
                    .get("executable")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let archs: Vec<&str> = res
                    .get("archs")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(Value::as_str).collect())
                    .unwrap_or_default();
                let plats: Vec<&str> = res
                    .get("platforms")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(Value::as_str).collect())
                    .unwrap_or_default();
                let encrypted = res
                    .get("encrypted")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                println!("IPA:        {}", ipa_path.display());
                println!("Bundle ID:  {bundle_id}");
                println!("Executable: {executable}");
                println!(
                    "Archs:      {}",
                    if archs.is_empty() {
                        "none".to_string()
                    } else {
                        archs.join(", ")
                    }
                );
                println!(
                    "Platforms:  {}",
                    if plats.is_empty() {
                        "unknown".to_string()
                    } else {
                        plats.join(", ")
                    }
                );
                println!("Encrypted:  {}", if encrypted { "yes" } else { "no" });
                if let Some(warnings) = res.get("warnings").and_then(Value::as_array) {
                    for w in warnings.iter().filter_map(Value::as_str) {
                        eprintln!("WARNING:    {w}");
                    }
                }
            }
            0
        }
        Err(err) => {
            if as_json {
                emit_json(&json!({"ok": false, "error": err}));
            } else {
                eprintln!("error: failed to inspect IPA: {err}");
            }
            1
        }
    }
}

fn require_tool(name: &str) -> Result<PathBuf, String> {
    which_tool(name).ok_or_else(|| {
        format!(
            "Required external tool '{name}' not found on PATH (must be invoked out-of-process)"
        )
    })
}

fn cmd_apfs_create(args: &[String]) -> i32 {
    let mut src: Option<String> = None;
    let mut out: Option<String> = None;
    let mut volume = "Data".to_string();
    let mut slack: i64 = 16;
    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_flag_value(&args[i]);
        match flag {
            "-h" | "--help" => {
                println!(
                    "usage: onix-apple-vault apfs-create [-h] --src SRC --out OUT [--volume VOLUME] [--slack SLACK]\n\n\
                     Create a rootless APFS image via hakios-mkapfs subprocess"
                );
                return 0;
            }
            "--src" => match next_value(args, &mut i, inline, "--src") {
                Ok(v) => src = Some(v),
                Err(e) => {
                    eprintln!("onix-apple-vault apfs-create: error: {e}");
                    return 2;
                }
            },
            "--out" => match next_value(args, &mut i, inline, "--out") {
                Ok(v) => out = Some(v),
                Err(e) => {
                    eprintln!("onix-apple-vault apfs-create: error: {e}");
                    return 2;
                }
            },
            "--volume" => match next_value(args, &mut i, inline, "--volume") {
                Ok(v) => volume = v,
                Err(e) => {
                    eprintln!("onix-apple-vault apfs-create: error: {e}");
                    return 2;
                }
            },
            "--slack" => match next_value(args, &mut i, inline, "--slack") {
                Ok(v) => match v.parse::<i64>() {
                    Ok(n) => slack = n,
                    Err(_) => {
                        eprintln!("onix-apple-vault apfs-create: error: invalid int value: '{v}'");
                        return 2;
                    }
                },
                Err(e) => {
                    eprintln!("onix-apple-vault apfs-create: error: {e}");
                    return 2;
                }
            },
            other => {
                eprintln!("onix-apple-vault apfs-create: error: unrecognized argument: {other}");
                return 2;
            }
        }
        i += 1;
    }

    let (Some(src_str), Some(out_str)) = (src, out) else {
        eprintln!("onix-apple-vault apfs-create: error: --src and --out are required");
        return 2;
    };

    let src_dir = PathBuf::from(&src_str);
    let out_img = PathBuf::from(&out_str);

    if !src_dir.is_dir() {
        eprintln!("error: source directory does not exist: {}", src_dir.display());
        return 1;
    }
    if is_in_nix_store(&out_str) {
        eprintln!("error: refusing to write APFS image inside /nix/store/: {out_str}");
        return 1;
    }
    if slack < 0 {
        eprintln!("error: --slack must be non-negative");
        return 1;
    }

    let mkapfs = match require_tool("hakios-mkapfs") {
        Ok(p) => p,
        Err(e) => {
            eprintln!("error: {e}");
            return 1;
        }
    };

    if let Some(parent) = out_img.parent()
        && !parent.as_os_str().is_empty()
        && let Err(e) = fs::create_dir_all(parent)
    {
        eprintln!("error: failed creating parent directory: {e}");
        return 1;
    }

    match Command::new(mkapfs)
        .arg("-o")
        .arg(&out_img)
        .arg("--slack")
        .arg(slack.to_string())
        .arg(format!("{volume}={}", src_dir.display()))
        .status()
    {
        Ok(st) => st.code().unwrap_or(1),
        Err(e) => {
            eprintln!("error: failed running hakios-mkapfs: {e}");
            1
        }
    }
}

fn cmd_apfs_ls(args: &[String]) -> i32 {
    let mut pos: Vec<String> = Vec::new();
    for arg in args {
        match arg.as_str() {
            "-h" | "--help" => {
                println!(
                    "usage: onix-apple-vault apfs-ls [-h] image [path]\n\n\
                     List an APFS directory via hakios-apfs-tool subprocess"
                );
                return 0;
            }
            other if other.starts_with('-') => {
                eprintln!("onix-apple-vault apfs-ls: error: unrecognized argument: {other}");
                return 2;
            }
            _ => pos.push(arg.clone()),
        }
    }

    if pos.is_empty() || pos.len() > 2 {
        eprintln!("onix-apple-vault apfs-ls: error: expected <image> [path]");
        return 2;
    }

    let img = PathBuf::from(&pos[0]);
    let target_path = pos.get(1).map(String::as_str).unwrap_or("/");

    if !img.is_file() {
        eprintln!("error: APFS image does not exist: {}", img.display());
        return 1;
    }
    let tool = match require_tool("hakios-apfs-tool") {
        Ok(p) => p,
        Err(e) => {
            eprintln!("error: {e}");
            return 1;
        }
    };

    match Command::new(tool)
        .arg("ls")
        .arg(&img)
        .arg(target_path)
        .status()
    {
        Ok(st) => st.code().unwrap_or(1),
        Err(e) => {
            eprintln!("error: failed running hakios-apfs-tool: {e}");
            1
        }
    }
}

fn cmd_apfs_cat(args: &[String]) -> i32 {
    let mut pos: Vec<String> = Vec::new();
    for arg in args {
        match arg.as_str() {
            "-h" | "--help" => {
                println!(
                    "usage: onix-apple-vault apfs-cat [-h] image path\n\n\
                     Read a file from an APFS image via hakios-apfs-tool subprocess"
                );
                return 0;
            }
            other if other.starts_with('-') => {
                eprintln!("onix-apple-vault apfs-cat: error: unrecognized argument: {other}");
                return 2;
            }
            _ => pos.push(arg.clone()),
        }
    }

    if pos.len() != 2 {
        eprintln!("onix-apple-vault apfs-cat: error: expected <image> <path>");
        return 2;
    }

    let img = PathBuf::from(&pos[0]);
    let target_path = &pos[1];

    if !img.is_file() {
        eprintln!("error: APFS image does not exist: {}", img.display());
        return 1;
    }
    let tool = match require_tool("hakios-apfs-tool") {
        Ok(p) => p,
        Err(e) => {
            eprintln!("error: {e}");
            return 1;
        }
    };

    match Command::new(tool)
        .arg("cat")
        .arg(&img)
        .arg(target_path)
        .status()
    {
        Ok(st) => st.code().unwrap_or(1),
        Err(e) => {
            eprintln!("error: failed running hakios-apfs-tool: {e}");
            1
        }
    }
}

pub fn run(args: &[String]) -> i32 {
    if args.is_empty() {
        eprintln!("{TOP_HELP}");
        return 2;
    }
    match args[0].as_str() {
        "-h" | "--help" => {
            println!("{TOP_HELP}");
            0
        }
        "init" => cmd_init(&args[1..]),
        "verify-manifest" => cmd_verify_manifest(&args[1..]),
        "inspect-ipa" => cmd_inspect_ipa(&args[1..]),
        "apfs-create" => cmd_apfs_create(&args[1..]),
        "apfs-ls" => cmd_apfs_ls(&args[1..]),
        "apfs-cat" => cmd_apfs_cat(&args[1..]),
        other => {
            eprintln!("onix-apple-vault: error: invalid choice: '{other}'");
            2
        }
    }
}

pub fn run_from_env() -> i32 {
    let args: Vec<String> = env::args().skip(1).collect();
    run(&args)
}
