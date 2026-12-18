// SPDX-License-Identifier: Apache-2.0

//! `onix-ios-hw-bridge` CLI binary entrypoint.

use std::env;
use std::process::ExitCode;

fn main() -> ExitCode {
    let argv: Vec<String> = env::args().collect();
    let code = onix_ios_hw_bridge::cli::run(&argv);
    ExitCode::from(u8::try_from(code).unwrap_or(1))
}
