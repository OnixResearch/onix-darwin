// SPDX-License-Identifier: Apache-2.0

//! Binary entrypoint for `onix-xnulinux-surface-bridge`.

use std::process::ExitCode;

fn main() -> ExitCode {
    let mut args = std::env::args();
    let prog = args
        .next()
        .unwrap_or_else(|| "onix-xnulinux-surface-bridge".to_string());
    let rc = onix_surface_bridges::xnulinux::run_cli(&prog, args);
    ExitCode::from(u8::try_from(rc).unwrap_or(1))
}
