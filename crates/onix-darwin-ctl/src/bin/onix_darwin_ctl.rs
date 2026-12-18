// SPDX-License-Identifier: Apache-2.0

//! Executable entrypoint for `onix-darwin-ctl`.

fn main() {
    let code = onix_darwin_ctl::ctl::cli::run_from_env();
    std::process::exit(code);
}
