// SPDX-License-Identifier: Apache-2.0

//! `onix-x86sim-surface-bridge` CLI binary entrypoint.

use std::process::ExitCode;

use onix_x86sim_bridge::bridge_session::{serve_stdio, serve_unix_socket};
use onix_x86sim_bridge::cli::{ParseOutcome, parse_bridge_args};

fn main() -> ExitCode {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    match parse_bridge_args(&argv) {
        Ok(ParseOutcome::Help(text)) => {
            print!("{text}");
            ExitCode::SUCCESS
        }
        Ok(ParseOutcome::Parsed(args)) => {
            let rc = if args.socket.is_some() {
                serve_unix_socket(&args)
            } else {
                serve_stdio(&args)
            };
            ExitCode::from(rc.clamp(0, 255) as u8)
        }
        Err(msg) => {
            eprintln!("onix-x86sim-surface-bridge: error: {msg}");
            ExitCode::from(2)
        }
    }
}
