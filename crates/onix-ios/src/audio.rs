// SPDX-License-Identifier: Apache-2.0

//! Live PipeWire `simaudio-tap.sock` auto-attach and audio delegation for `onix-ios`.

use std::collections::BTreeMap;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command};
use std::time::Duration;

use crate::common::{sanitize_desktop_id, ExitError};
use crate::config::{
    env_nonempty, is_executable, is_unix_socket, resolve_tool_bin, terminate_and_wait_bounded,
    EnvConfig,
};

#[derive(Debug, Clone)]
pub struct AudioConfig {
    pub bridge_app_name: String,
    pub pulse_prop: String,
    pub pipewire_props: String,
    pub bridge_enabled: bool,
    pub tap_sock: String,
    pub tap_exists: bool,
    pub hw_bridge_bin: Option<String>,
    pub bridge_cmd: Option<Vec<String>>,
}

#[must_use]
pub fn resolve_audio_tap_sock(root_dir: &str, device_slug: &str) -> String {
    if let Some(override_sock) = env_nonempty("ONIX_IOS_AUDIO_TAP_SOCK") {
        override_sock
    } else {
        format!("{root_dir}/var/run-a64-{device_slug}/simaudio-tap.sock")
    }
}

pub struct AudioRequest<'a> {
    pub cfg: &'a EnvConfig,
    pub model: &'a str,
    pub title: &'a str,
    pub app_bundle_id: &'a str,
    pub audio_mode: &'a str,
    pub seamless: bool,
    pub data_root: &'a str,
    pub dev_slug: &'a str,
}

#[must_use]
pub fn resolve_audio_config(req: &AudioRequest<'_>) -> AudioConfig {
    let device_label = if req.model.to_ascii_lowercase().contains("iphone") {
        "iPhone"
    } else {
        "iPad"
    };
    let clean_title: String = req
        .title
        .chars()
        .filter(|&c| c != '"' && c != '\r' && c != '\n')
        .collect();
    let app_title = if clean_title.is_empty() {
        device_label.to_string()
    } else {
        clean_title
    };
    let bridge_app_name = app_title.clone();
    let app_name = format!("{app_title} ({device_label})");
    let icon_name = if req.app_bundle_id.is_empty() {
        "onix-ios".to_string()
    } else {
        format!("onix-ios-{}", sanitize_desktop_id(req.app_bundle_id))
    };

    let default_pulse_prop = format!(
        "application.name=\"{app_name}\" application.icon_name={icon_name} media.role=production"
    );
    let default_pipewire_props = format!(
        "{{ application.name = \"{app_name}\" application.icon_name = \"{icon_name}\" media.role = \"production\" }}"
    );
    let pulse_prop = env_nonempty("PULSE_PROP").unwrap_or(default_pulse_prop);
    let pipewire_props = env_nonempty("PIPEWIRE_PROPS").unwrap_or(default_pipewire_props);

    let env_audio = env_nonempty("ONIX_IOS_AUDIO");
    let bridge_enabled = match (req.audio_mode, env_audio.as_deref()) {
        ("on", _) => true,
        ("off", _) => false,
        (_, Some("0")) => false,
        (_, Some("1")) => true,
        _ => req.seamless,
    };

    let tap_sock = resolve_audio_tap_sock(req.data_root, req.dev_slug);
    let tap_exists = is_unix_socket(Path::new(&tap_sock));
    let hw_bridge_bin = resolve_tool_bin(&req.cfg.hw_bridge_bin, "onix-ios-hw-bridge");

    let bridge_cmd = if bridge_enabled {
        let cmd_bin = hw_bridge_bin
            .clone()
            .unwrap_or_else(|| "onix-ios-hw-bridge".to_string());
        Some(vec![
            cmd_bin,
            "audio-bridge".to_string(),
            "--tap-sock".to_string(),
            tap_sock.clone(),
            "--app".to_string(),
            bridge_app_name.clone(),
        ])
    } else {
        None
    };

    AudioConfig {
        bridge_app_name,
        pulse_prop,
        pipewire_props,
        bridge_enabled,
        tap_sock,
        tap_exists,
        hw_bridge_bin,
        bridge_cmd,
    }
}

pub struct AudioSidecar {
    child: Option<Child>,
}

impl AudioSidecar {
    #[must_use]
    pub fn inactive() -> Self {
        Self { child: None }
    }

    #[must_use]
    pub fn start(
        cfg: &EnvConfig,
        audio: &AudioConfig,
        child_env: &BTreeMap<String, String>,
    ) -> Self {
        if !audio.bridge_enabled {
            return Self { child: None };
        }
        if audio.tap_sock.is_empty() || !is_unix_socket(Path::new(&audio.tap_sock)) {
            return Self { child: None };
        }
        let configured = audio
            .hw_bridge_bin
            .as_deref()
            .unwrap_or(cfg.hw_bridge_bin.as_str());
        let Some(bridge_bin) = resolve_tool_bin(configured, "onix-ios-hw-bridge") else {
            return Self { child: None };
        };
        if !is_executable(Path::new(&bridge_bin)) {
            return Self { child: None };
        }
        eprintln!(
            "onix-ios: attaching PipeWire audio bridge ({}, app={})...",
            audio.tap_sock, audio.bridge_app_name
        );
        let child = Command::new(&bridge_bin)
            .args([
                "audio-bridge",
                "--tap-sock",
                &audio.tap_sock,
                "--app",
                &audio.bridge_app_name,
            ])
            .envs(child_env)
            .spawn()
            .ok();
        Self { child }
    }

    #[must_use]
    pub fn is_running(&self) -> bool {
        self.child.is_some()
    }

    pub fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = terminate_and_wait_bounded(&mut child, Duration::from_millis(1500));
        }
    }
}

impl Drop for AudioSidecar {
    fn drop(&mut self) {
        self.stop();
    }
}

pub fn cmd_audio(cfg: &EnvConfig, args: &[String]) -> Result<(), ExitError> {
    let Some(bin) = resolve_tool_bin(&cfg.hw_bridge_bin, "onix-ios-hw-bridge") else {
        return Err(ExitError::new(
            1,
            "onix-ios audio: onix-ios-hw-bridge not found in this build or on PATH",
        ));
    };
    let err = Command::new(&bin).arg("audio-bridge").args(args).exec();
    Err(ExitError::new(1, format!("onix-ios audio: exec {bin}: {err}")))
}
