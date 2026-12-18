// SPDX-License-Identifier: Apache-2.0

//! `onix-x86sim-web-kiosk` CLI binary entrypoint.

use std::process::ExitCode;

use onix_x86sim_bridge::cli::{ParseOutcome, parse_kiosk_args};
use onix_x86sim_bridge::kiosk_http::run_kiosk_server;

fn main() -> ExitCode {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    match parse_kiosk_args(&argv) {
        Ok(ParseOutcome::Help(text)) => {
            print!("{text}");
            ExitCode::SUCCESS
        }
        Ok(ParseOutcome::Parsed(args)) => {
            let rc = run_kiosk_server(&args);
            ExitCode::from(rc.clamp(0, 255) as u8)
        }
        Err(msg) => {
            eprintln!("onix-x86sim-web-kiosk: error: {msg}");
            ExitCode::from(2)
        }
    }
}
