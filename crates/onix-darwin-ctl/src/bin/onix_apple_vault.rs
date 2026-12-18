// SPDX-License-Identifier: Apache-2.0

//! Executable entrypoint for `onix-apple-vault`.

fn main() {
    let code = onix_darwin_ctl::vault::cli::run_from_env();
    std::process::exit(code);
}
