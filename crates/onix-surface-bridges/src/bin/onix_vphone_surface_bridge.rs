// SPDX-License-Identifier: Apache-2.0

//! Binary entrypoint for `onix-vphone-surface-bridge`.

use std::process::ExitCode;

fn main() -> ExitCode {
    let mut args = std::env::args();
    let prog = args
        .next()
        .unwrap_or_else(|| "onix-vphone-surface-bridge".to_string());
    let rc = onix_surface_bridges::vphone::run_cli(&prog, args);
    ExitCode::from(u8::try_from(rc).unwrap_or(1))
}
