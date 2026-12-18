// SPDX-License-Identifier: Apache-2.0

//! Unified Waydroid-style launcher & `.desktop` installer for OnixOS iOS/Darwin
//! per-app Wayland windows (`remote-mac`, `xnulinux`, `vphone`, and `x86sim`
//! direct SFBR v3 / DMA-BUF modes).

mod cli;
mod desktop;
mod exec;
mod resolve;

#[cfg(test)]
mod tests;

use std::process::ExitCode;

use crate::cli::{CliError, Command, USAGE_TEXT, parse_command};
use crate::desktop::run_install_desktop;
use crate::exec::{build_dry_run_plan, execute_launch};
use crate::resolve::{ProbePaths, SystemEnv, resolve_launch, script_dirs};

fn run() -> Result<i32, CliError> {
    let mut raw_args = std::env::args();
    let argv0 = raw_args
        .next()
        .unwrap_or_else(|| "onix-ios-launch".to_string());
    let args: Vec<String> = raw_args.collect();

    let env = SystemEnv;
    match parse_command(&args)? {
        Command::Help => {
            print!("{USAGE_TEXT}");
            Ok(0)
        }
        Command::InstallDesktop(cfg) => {
            let desktop_path = run_install_desktop(&cfg, &argv0, &env)?;
            println!("{}", desktop_path.display());
            Ok(0)
        }
        Command::Launch(cfg) => {
            let dirs = script_dirs(Some(&argv0));
            let resolved = resolve_launch(*cfg, &dirs, &env, &ProbePaths::system())?;
            if resolved.args.dry_run {
                let plan = build_dry_run_plan(&resolved)?;
                let json = serde_json::to_string(&plan).map_err(|e| {
                    CliError::msg(
                        1,
                        format!("onix-ios-launch: failed to serialize dry-run JSON: {e}"),
                    )
                })?;
                println!("{json}");
                return Ok(0);
            }
            execute_launch(&resolved, &dirs, &env)
        }
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(code) => ExitCode::from(u8::try_from(code).unwrap_or(1)),
        Err(err) => {
            if let Some(msg) = err.message {
                eprintln!("{msg}");
            }
            if err.show_usage {
                eprint!("{USAGE_TEXT}");
            }
            ExitCode::from(u8::try_from(err.exit_code).unwrap_or(1))
        }
    }
}
