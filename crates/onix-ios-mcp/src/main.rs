// SPDX-License-Identifier: Apache-2.0

//! `onix-ios-mcp` — Semantic Accessibility-Tree MCP v2 Server & CLI for OnixOS iOS/iPadOS.
//!
//! Pure Apache-2.0 Rust binary. ZERO Nix store references to `x86sim` or
//! `qemu-vphone`; ZERO proprietary Apple binaries.

mod ax_tree;
mod cli;
mod engine;
mod hid;
mod schema;
mod server;
mod sfbr_png;
mod tools;

use std::env;
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let code = cli::run_cli(&args);
    ExitCode::from(code as u8)
}
