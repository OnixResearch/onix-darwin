// SPDX-License-Identifier: Apache-2.0

//! Backend resolution, device/socket path derivation, stale reflow-shim detection,
//! and `--dry-run` / `--status` JSON serialization for `LaunchState`.

use std::fs;
use std::path::Path;

use serde_json::{json, Map, Value};

use crate::audio::{resolve_audio_config, AudioRequest};
use crate::common::sanitize_desktop_id;
use crate::config::{
    current_uid, env_nonempty, is_nonempty_file, is_unix_socket, resolve_tool_bin, EnvConfig,
};
use crate::launch_args::LaunchState;

#[must_use]
pub(crate) fn resolve_simfb_ctrl_sock_with_fallback(
    runtime_dir: &str,
    dev_slug: &str,
    data_root: &str,
    fallback_dir: &str,
) -> String {
    let primary = format!("{runtime_dir}/x86sim-a64-{dev_slug}-simfb-ctrl.sock");
    if is_unix_socket(Path::new(&primary)) {
        return primary;
    }
    let fallback = format!("{fallback_dir}/x86sim-a64-{dev_slug}-simfb-ctrl.sock");
    let is_temp_data_root = data_root.starts_with("/tmp/")
        || data_root.starts_with("/build/")
        || data_root.starts_with("/var/tmp/");
    if !is_temp_data_root && fallback != primary && is_unix_socket(Path::new(&fallback)) {
        return fallback;
    }
    primary
}

#[must_use]
pub(crate) fn resolve_simfb_ctrl_sock(
    runtime_dir: &str,
    dev_slug: &str,
    data_root: &str,
) -> String {
    let fallback_dir = format!("/run/user/{}", current_uid());
    resolve_simfb_ctrl_sock_with_fallback(runtime_dir, dev_slug, data_root, &fallback_dir)
}

#[must_use]
pub fn detect_display_reflow_active(
    dev_dir: &str,
    runtime_dir: &str,
    dev_slug: &str,
    display_reflow_shim: &str,
) -> bool {
    let boot_plist = format!("{dev_dir}/data/var/run/launchd_bootstrap.plist");
    let sb_plist = format!("{dev_dir}/LaunchDaemons/com.apple.SpringBoard.plist");
    let marker = format!("{runtime_dir}/onix-ios-{dev_slug}.reflow-shim");

    if !display_reflow_shim.is_empty() {
        if let Ok(bytes) = fs::read(&boot_plist) {
            return String::from_utf8_lossy(&bytes).contains(display_reflow_shim);
        }
        if let Ok(text) = fs::read_to_string(&marker)
            && text.trim_end_matches('\n') == display_reflow_shim
        {
            return true;
        }
        return false;
    }

    if let Ok(bytes) = fs::read(&boot_plist) {
        if String::from_utf8_lossy(&bytes).contains("libonix_display_reflow.dylib") {
            return true;
        }
        if let Ok(sb_bytes) = fs::read(&sb_plist)
            && String::from_utf8_lossy(&sb_bytes).contains("libonix_display_reflow.dylib")
        {
            return true;
        }
        return false;
    }
    if let Ok(sb_bytes) = fs::read(&sb_plist)
        && String::from_utf8_lossy(&sb_bytes).contains("libonix_display_reflow.dylib")
    {
        return true;
    }
    Path::new(&marker).is_file()
}

impl LaunchState {
    pub fn compute_device_paths(&mut self, cfg: &EnvConfig) {
        self.dev_slug = self
            .device
            .strip_prefix("device-a64-")
            .unwrap_or(&self.device)
            .to_string();
        self.dev_dir = format!("{}/var/device-a64-{}", self.data_root, self.dev_slug);
        self.ring_path = format!(
            "{}/x86sim-a64-{}-simfb.ring",
            self.runtime_dir, self.dev_slug
        );
        self.shm_ring = format!("/dev/shm/x86sim-a64-{}-simfb.ring", self.dev_slug);
        self.hid_sock = format!("{}/data/simhid.sock", self.dev_dir);

        let pid = std::process::id();
        self.win_sock = if !self.scene_id.is_empty() {
            let scene_slug = sanitize_desktop_id(&self.scene_id);
            format!(
                "{}/onix-ios-{}-{}-{pid}.sock",
                self.runtime_dir, self.dev_slug, scene_slug
            )
        } else if !self.region_file.is_empty() {
            format!(
                "{}/onix-ios-{}-region-{pid}.sock",
                self.runtime_dir, self.dev_slug
            )
        } else {
            format!("{}/onix-ios-{}.sock", self.runtime_dir, self.dev_slug)
        };

        self.applesim_dir = env_nonempty("X86SIM_APPLESIM")
            .unwrap_or_else(|| format!("{}/applesim", self.data_root));
        self.frontmost_file = format!("{}/data/tmp/x86sim-frontmost", self.dev_dir);
        self.frontmost_req = format!("{}/data/tmp/x86sim-frontmost.req", self.dev_dir);
        self.seamless_frontmost_file = if !self.frontmost_file_explicit.is_empty() {
            self.frontmost_file_explicit.clone()
        } else {
            format!("{}/onix-ios-{}.frontmost", self.runtime_dir, self.dev_slug)
        };
        self.drop_dir = if !self.drop_dir_explicit.is_empty() {
            self.drop_dir_explicit.clone()
        } else if self.seamless {
            if !self.app_bundle_id.is_empty() {
                format!(
                    "{}/onix-ios-inbox-{}-{}",
                    self.runtime_dir,
                    self.dev_slug,
                    sanitize_desktop_id(&self.app_bundle_id)
                )
            } else {
                format!("{}/onix-ios-inbox-{}", self.runtime_dir, self.dev_slug)
            }
        } else {
            String::new()
        };

        self.has_device = Path::new(&self.dev_dir).is_dir();

        if is_nonempty_file(Path::new(&self.ring_path)) {
            self.ring_live = true;
            self.active_ring = self.ring_path.clone();
        } else if is_nonempty_file(Path::new(&self.shm_ring)) {
            self.ring_live = true;
            self.active_ring = self.shm_ring.clone();
        } else {
            self.ring_live = false;
            self.active_ring = self.ring_path.clone();
        }

        self.hid_live = is_unix_socket(Path::new(&self.hid_sock));
        self.simfb_ctrl_sock =
            resolve_simfb_ctrl_sock(&self.runtime_dir, &self.dev_slug, &self.data_root);
        self.display_reflow_active = detect_display_reflow_active(
            &self.dev_dir,
            &self.runtime_dir,
            &self.dev_slug,
            &cfg.display_reflow_shim,
        );

        if self.display_ctl_sock.is_empty()
            && let Some(env_ctl) = env_nonempty("ONIX_IOS_DISPLAY_CTL_SOCK")
        {
            self.display_ctl_sock = env_ctl;
        }
        if self.display_ctl_sock.is_empty()
            && self.live_reflow
            && is_unix_socket(Path::new(&self.simfb_ctrl_sock))
            && self.display_reflow_active
        {
            self.display_ctl_sock = self.simfb_ctrl_sock.clone();
            if self.min_display_scale.is_empty() {
                self.min_display_scale = "2".to_string();
            }
        }

        self.reported_frontmost_file =
            if self.seamless || !self.frontmost_file_explicit.is_empty() {
                self.seamless_frontmost_file.clone()
            } else {
                self.frontmost_file.clone()
            };
    }

    pub fn resolve_backend(&mut self, cfg: &EnvConfig) {
        self.resolved_backend = self.backend_requested.clone();
        self.backend_resolver = "explicit".to_string();

        if self.vphone_socket.is_empty()
            && let Some(v) = env_nonempty("ONIX_IOS_VPHONE_SOCKET")
        {
            self.vphone_socket = v;
        }
        if self.qmp_sock.is_empty() {
            if let Some(v) = env_nonempty("ONIX_IOS_QMP_SOCK") {
                self.qmp_sock = v;
            } else if let Some(v) = env_nonempty("ONIX_VPHONE_QMP") {
                self.qmp_sock = v;
            }
        }

        if self.backend_requested != "auto" {
            if self.resolved_backend == "remote-mac" && self.remote_host.is_empty() {
                self.remote_host = env_nonempty("ONIX_IOS_REMOTE_HOST")
                    .or_else(|| env_nonempty("ONIX_REMOTE_MAC_HOST"))
                    .unwrap_or_default();
            }
            return;
        }

        if !self.remote_host.is_empty() {
            self.resolved_backend = "remote-mac".to_string();
            self.backend_resolver = "remote-host-flag".to_string();
            return;
        }

        if !self.vphone_socket.is_empty() || !self.qmp_sock.is_empty() {
            self.resolved_backend = "vphone".to_string();
            self.backend_resolver = "vphone-socket-flag".to_string();
            return;
        }

        let resolved_x86sim = resolve_tool_bin(&cfg.x86sim_bin, "x86sim");
        if cfg.host_arch == "x86_64" && resolved_x86sim.is_some() {
            self.resolved_backend = "x86sim".to_string();
            self.backend_resolver = "x86_64-local".to_string();
            return;
        }

        let vphone_cands = [
            format!("{}/onix-vphone.sock", self.runtime_dir),
            format!("{}/vphone.sock", self.runtime_dir),
            "/run/vphone/onix-vphone.sock".to_string(),
        ];
        for cand in &vphone_cands {
            if is_unix_socket(Path::new(cand)) {
                self.vphone_socket = cand.clone();
                self.resolved_backend = "vphone".to_string();
                self.backend_resolver = "vphone-local-socket".to_string();
                return;
            }
        }
        let qmp_cands = [
            format!("{}/vphone-qmp.sock", self.runtime_dir),
            "/run/vphone/qmp.sock".to_string(),
            "/tmp/vphone-qmp.sock".to_string(),
        ];
        for cand in &qmp_cands {
            if is_unix_socket(Path::new(cand)) {
                self.qmp_sock = cand.clone();
                self.resolved_backend = "vphone".to_string();
                self.backend_resolver = "vphone-qmp-socket".to_string();
                return;
            }
        }

        if let Some(env_host) = env_nonempty("ONIX_IOS_REMOTE_HOST")
            .or_else(|| env_nonempty("ONIX_REMOTE_MAC_HOST"))
        {
            self.remote_host = env_host;
            self.resolved_backend = "remote-mac".to_string();
            self.backend_resolver = "env-remote-host".to_string();
            return;
        }

        let resolved_vphone_bridge =
            resolve_tool_bin(&cfg.vphone_bridge_bin, "onix-vphone-surface-bridge");
        if cfg.host_arch == "aarch64" || resolved_vphone_bridge.is_some() {
            self.resolved_backend = "vphone".to_string();
            self.backend_resolver = "aarch64-default".to_string();
            return;
        }

        self.resolved_backend = "remote-mac".to_string();
        self.backend_resolver = "fallback-hint".to_string();
    }

    pub fn refresh_audio(&mut self, cfg: &EnvConfig) {
        self.audio = resolve_audio_config(&AudioRequest {
            cfg,
            model: &self.model,
            title: &self.title,
            app_bundle_id: &self.app_bundle_id,
            audio_mode: &self.audio_mode,
            seamless: self.seamless,
            data_root: &self.data_root,
            dev_slug: &self.dev_slug,
        });
    }

    #[must_use]
    pub fn to_status_or_dry_run_json(&self, cfg: &EnvConfig) -> Value {
        let action = if self.status_only {
            "status"
        } else {
            "dry-run"
        };
        let opt_str = |s: &str| {
            if s.is_empty() {
                Value::Null
            } else {
                Value::String(s.to_string())
            }
        };
        let mut m = Map::new();
        m.insert("ok".into(), Value::Bool(true));
        m.insert("action".into(), Value::String(action.into()));
        m.insert("backend".into(), Value::String(self.resolved_backend.clone()));
        m.insert(
            "backend_requested".into(),
            Value::String(self.backend_requested.clone()),
        );
        m.insert(
            "backend_resolver".into(),
            Value::String(self.backend_resolver.clone()),
        );
        m.insert("arch".into(), Value::String(cfg.host_arch.clone()));
        m.insert("remote_host".into(), opt_str(&self.remote_host));
        m.insert("vphone_socket".into(), opt_str(&self.vphone_socket));
        m.insert("qmp_sock".into(), opt_str(&self.qmp_sock));
        m.insert("wayland_native".into(), Value::Bool(self.wayland_native));
        m.insert("seamless".into(), Value::Bool(self.seamless));
        m.insert(
            "auto_close_on_exit".into(),
            Value::Bool(self.auto_close_on_exit),
        );
        m.insert("decoration".into(), opt_str(&self.decoration));
        m.insert("curtain_bg".into(), opt_str(&self.curtain_bg));
        m.insert(
            "native_cursor_shape".into(),
            Value::Bool(self.native_cursor_shape),
        );
        m.insert(
            "primary_selection".into(),
            Value::Bool(self.primary_selection),
        );
        m.insert("drop_dir".into(), opt_str(&self.drop_dir));
        m.insert("icon_file".into(), opt_str(&self.icon_file_source));
        m.insert("activation_token".into(), opt_str(&self.activation_token));
        m.insert("duo_auto_fold".into(), Value::Bool(self.duo_auto_fold));
        m.insert(
            "window_client".into(),
            Value::String(self.window_client_name.clone()),
        );
        m.insert(
            "qemu_sptm_available".into(),
            Value::Bool(self.qemu_sptm_available),
        );
        m.insert("device".into(), Value::String(self.dev_slug.clone()));
        m.insert("profile".into(), opt_str(&self.profile));
        m.insert("model".into(), Value::String(self.model.clone()));
        m.insert(
            "runtime_build".into(),
            Value::String(self.runtime_build.clone()),
        );
        m.insert("has_runtime".into(), Value::Bool(self.has_runtime));
        m.insert("installed_runtime".into(), opt_str(&self.first_runtime));
        m.insert("has_device".into(), Value::Bool(self.has_device));
        m.insert("hid_source".into(), Value::String(self.hid_source.clone()));
        m.insert("ring_path".into(), Value::String(self.active_ring.clone()));
        m.insert("ring_live".into(), Value::Bool(self.ring_live));
        m.insert("hid_sock".into(), Value::String(self.hid_sock.clone()));
        m.insert("hid_live".into(), Value::Bool(self.hid_live));
        m.insert("display_ctl_sock".into(), opt_str(&self.display_ctl_sock));
        m.insert("live_reflow".into(), Value::Bool(self.live_reflow));
        m.insert(
            "display_reflow_shim".into(),
            opt_str(&cfg.display_reflow_shim),
        );
        m.insert("min_display_scale".into(), opt_str(&self.min_display_scale));
        m.insert("mode".into(), Value::String(self.resolved_mode.clone()));
        m.insert("title".into(), Value::String(self.title.clone()));
        m.insert("win_sock".into(), Value::String(self.win_sock.clone()));
        m.insert(
            "serve_url".into(),
            Value::String(format!("http://{}:{}", self.serve_host, self.serve_port)),
        );
        m.insert(
            "kiosk_url".into(),
            Value::String(format!("http://{}:{}", self.serve_host, self.kiosk_port)),
        );
        m.insert("app".into(), opt_str(&self.app_bundle_id));
        m.insert("app_id".into(), opt_str(&self.app_id));
        m.insert("url".into(), opt_str(&self.open_url));
        m.insert("open_arg".into(), opt_str(&self.open_arg));
        m.insert("open_arg_kind".into(), opt_str(&self.open_arg_kind));
        m.insert("open_arg_target".into(), opt_str(&self.open_arg_target));
        m.insert("shared_dir".into(), opt_str(&self.shared_dir));
        m.insert("region_file".into(), opt_str(&self.region_file));
        m.insert("scene_id".into(), opt_str(&self.scene_id));
        m.insert(
            "input_mode".into(),
            Value::String(self.resolved_input_mode.clone()),
        );
        m.insert("hwkb".into(), Value::Bool(self.hwkb));
        m.insert("hide_host_cursor".into(), Value::Bool(self.hide_host_cursor));
        m.insert("gamepad".into(), Value::Bool(self.gamepad));
        m.insert("dynamic_resize".into(), Value::Bool(self.dynamic_resize));
        m.insert("splash".into(), Value::Bool(self.splash));
        m.insert("splash_icon".into(), opt_str(&self.splash_icon_source));
        m.insert("splash_text".into(), opt_str(&self.splash_text));
        m.insert(
            "pulse_prop".into(),
            Value::String(self.audio.pulse_prop.clone()),
        );
        m.insert(
            "pipewire_props".into(),
            Value::String(self.audio.pipewire_props.clone()),
        );
        m.insert(
            "audio_bridge_enabled".into(),
            Value::Bool(self.audio.bridge_enabled),
        );
        m.insert(
            "audio_tap_sock".into(),
            Value::String(self.audio.tap_sock.clone()),
        );
        m.insert("audio_tap_exists".into(), Value::Bool(self.audio.tap_exists));
        m.insert(
            "audio_app_name".into(),
            Value::String(self.audio.bridge_app_name.clone()),
        );
        m.insert(
            "audio_bridge_cmd".into(),
            match &self.audio.bridge_cmd {
                Some(cmd) => json!(cmd),
                None => Value::Null,
            },
        );
        m.insert("auto_orientation".into(), Value::Bool(self.auto_orientation));
        m.insert("stretch".into(), Value::Bool(self.stretch));
        m.insert("install_path".into(), opt_str(&self.install_path));
        m.insert("uninstall_app".into(), opt_str(&self.uninstall_app));
        m.insert("list_apps".into(), Value::Bool(self.list_apps));
        m.insert("isolated".into(), Value::Bool(self.isolated));
        m.insert("borderless".into(), Value::Bool(self.borderless));
        m.insert("always_on_top".into(), Value::Bool(self.always_on_top));
        m.insert("fullscreen".into(), Value::Bool(self.fullscreen));
        m.insert(
            "opacity".into(),
            self.opacity
                .as_ref()
                .map(|(v, _)| json!(v))
                .unwrap_or(Value::Null),
        );
        m.insert("trim_chrome".into(), Value::Bool(self.trim_chrome));
        m.insert("crop".into(), opt_str(&self.crop));
        m.insert("kiosk".into(), opt_str(&self.kiosk_mode));
        m.insert("landscape".into(), Value::Bool(self.landscape));
        m.insert("rotate".into(), json!(self.rotate));
        m.insert("direct_sfbr".into(), Value::Bool(self.direct_sfbr));
        m.insert("ctrl_as_cmd".into(), Value::Bool(self.ctrl_as_cmd));
        m.insert("clipboard_sync".into(), Value::Bool(self.clipboard_sync));
        m.insert("preset".into(), opt_str(&self.preset));
        m.insert("wait_home_visual".into(), Value::Bool(self.wait_home_visual));
        m.insert(
            "terminate_on_exit".into(),
            Value::Bool(self.terminate_on_exit),
        );
        m.insert("app_wait".into(), json!(self.app_wait_secs));
        m.insert(
            "frontmost_file".into(),
            Value::String(self.reported_frontmost_file.clone()),
        );
        m.insert("frontmost".into(), opt_str(&self.frontmost_current));
        m.insert("fps".into(), json!(self.fps));
        m.insert("width".into(), json!(self.width));
        m.insert("height".into(), json!(self.height));
        m.insert("data_root".into(), Value::String(self.data_root.clone()));
        Value::Object(m)
    }
}
