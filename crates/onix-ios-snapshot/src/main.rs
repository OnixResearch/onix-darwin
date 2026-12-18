// SPDX-License-Identifier: Apache-2.0

//! `onix-ios-snapshot` — Instant CoW per-device & per-app state snapshots,
//! diffing, cloning, and atomic rollback for OnixOS iOS/iPadOS simulators.

mod cli;
mod diff;
mod error;
mod ops;
mod store;

#[cfg(test)]
mod tests;

use std::io::{self, Write};
use std::process::ExitCode;

use serde::Serialize;

use crate::cli::{ParseOutcome, Subcommand, parse_args};
use crate::error::SnapshotError;
use crate::ops::{
    CommandOutput, cmd_clone, cmd_delete, cmd_diff, cmd_list, cmd_restore, cmd_save, render_human,
};
use crate::store::resolve_data_root;

/// JSON error envelope (fields ordered alphabetically for sorted-key JSON output).
#[derive(Serialize)]
struct ErrorEnvelope<'a> {
    action: &'a str,
    error: &'a str,
    ok: bool,
}

fn dispatch(command: &Subcommand, data_root: &std::path::Path) -> Result<CommandOutput, SnapshotError> {
    match command {
        Subcommand::Save(args) => cmd_save(args, data_root).map(CommandOutput::Save),
        Subcommand::Restore(args) => cmd_restore(args, data_root).map(CommandOutput::Restore),
        Subcommand::List(args) => cmd_list(args, data_root).map(CommandOutput::List),
        Subcommand::Diff(args) => cmd_diff(args, data_root).map(CommandOutput::Diff),
        Subcommand::Clone(args) => cmd_clone(args, data_root).map(CommandOutput::Clone),
        Subcommand::Delete(args) => cmd_delete(args, data_root).map(CommandOutput::Delete),
    }
}

fn run<I, S>(argv: I) -> i32
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    let parsed = match parse_args(argv) {
        Ok(p) => p,
        Err(ParseOutcome::Help(text)) => {
            let _ = writeln!(io::stdout(), "{text}");
            return 0;
        }
        Err(ParseOutcome::Error(msg)) => {
            let _ = writeln!(io::stderr(), "onix-ios-snapshot: {msg}");
            return 2;
        }
    };

    let data_root = resolve_data_root(parsed.data_root.as_deref());
    let action = parsed.command.action_name();

    match dispatch(&parsed.command, &data_root) {
        Ok(output) => {
            if parsed.json {
                match output.to_json_pretty() {
                    Ok(body) => {
                        let _ = writeln!(io::stdout(), "{body}");
                    }
                    Err(err) => {
                        let _ = writeln!(io::stderr(), "onix-ios-snapshot {action}: {}", err.message);
                        return 1;
                    }
                }
            } else {
                let _ = writeln!(io::stdout(), "{}", render_human(&output));
            }
            0
        }
        Err(err) => {
            if parsed.json {
                let env = ErrorEnvelope {
                    action,
                    error: &err.message,
                    ok: false,
                };
                if let Ok(body) = serde_json::to_string_pretty(&env) {
                    let _ = writeln!(io::stdout(), "{body}");
                }
            } else {
                let _ = writeln!(io::stderr(), "onix-ios-snapshot {action}: {}", err.message);
            }
            err.exit_code
        }
    }
}

fn main() -> ExitCode {
    let code = run(std::env::args().skip(1));
    ExitCode::from(u8::try_from(code.clamp(0, 255)).unwrap_or(1))
}
