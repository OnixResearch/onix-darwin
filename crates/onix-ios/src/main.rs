// SPDX-License-Identifier: Apache-2.0

//! Unified cross-architecture iOS launcher entrypoint (`onix-ios`).

mod audio;
mod build_app;
mod commands;
mod commands_extra;
mod common;
mod config;
mod desktop;
mod device;
mod display;
mod launch;
mod launch_args;
mod launch_resolve;
mod launch_watchers;
mod launch_x86sim;
mod png_icon;
mod sync_desktop;

#[cfg(test)]
mod tests;

use std::env;
use std::process::ExitCode;

use crate::common::ExitError;
use crate::config::EnvConfig;

pub(crate) fn dispatch(cfg: &EnvConfig, args: &[String]) -> Result<(), ExitError> {
    if let Some((first, rest)) = args.split_first() {
        match first.as_str() {
            "open" => return commands::cmd_open(cfg, rest),
            "catalog" => return commands::cmd_catalog(cfg, rest),
            "display" => return display::cmd_display(cfg, rest),
            "resolve-app" => return commands::cmd_resolve_app(cfg, rest),
            "run-ipa" => return commands::cmd_run_ipa(cfg, rest),
            "install-desktop" => return desktop::cmd_install_desktop(cfg, rest),
            "sync-desktop" => return sync_desktop::cmd_sync_desktop(cfg, rest),
            "install-mime-handlers" => return desktop::cmd_install_mime_handlers(cfg, rest),
            "handle-drop" => return desktop::cmd_handle_drop(cfg, rest),
            "handle-screenshot" => return device::cmd_handle_screenshot(rest),
            "build-app" => return build_app::cmd_build_app(cfg, rest),
            "snapshot" => return build_app::cmd_snapshot(cfg, rest),
            "inspect" => return build_app::cmd_inspect(cfg, rest),
            "faceid" => return device::cmd_faceid(rest),
            "location" => return device::cmd_location(cfg, rest),
            "theme" => return device::cmd_theme(cfg, rest),
            "push" => return device::cmd_push(cfg, rest),
            "screenshot" => return device::cmd_screenshot(rest),
            "palette" => return commands_extra::cmd_palette(cfg, rest),
            "mcp" => return commands_extra::cmd_mcp(cfg, rest),
            "ax" => return commands::cmd_ax(cfg, rest),
            "store" => return commands::cmd_store(cfg, rest),
            "audio" => return audio::cmd_audio(cfg, rest),
            "camera" => return commands::cmd_camera(cfg, rest),
            "fold" => return display::cmd_hinge_action("fold", rest),
            "unfold" => return display::cmd_hinge_action("unfold", rest),
            "hinge" => return display::cmd_hinge_action("hinge", rest),
            "display-out" => return display::cmd_display_out(cfg, rest),
            _ => {}
        }
    }
    launch::onix_ios_launch_main(cfg, args)
}

fn main() -> ExitCode {
    let mut raw_args = env::args();
    let arg0 = raw_args
        .next()
        .unwrap_or_else(|| "onix-ios".to_string());
    let args: Vec<String> = raw_args.collect();
    let cfg = EnvConfig::from_env(arg0);

    match dispatch(&cfg, &args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            if !err.message.is_empty() {
                eprintln!("{}", err.message);
            }
            let code = u8::try_from(err.code.clamp(0, 255)).unwrap_or(1);
            ExitCode::from(code)
        }
    }
}
