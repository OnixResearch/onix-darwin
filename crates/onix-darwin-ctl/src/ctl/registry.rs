// SPDX-License-Identifier: Apache-2.0

//! Backend registry, auto-discovery, and deterministic selection policy.

use std::env;

use serde_json::{Value, json};

use crate::ctl::remote_mac::RemoteMacBackend;
use crate::ctl::vphone::VphoneBackend;
use crate::ctl::x86sim::X86SimBackend;
use crate::ctl::xnulinux::XnulinuxBackend;
use crate::ctl::{BACKEND_NAMES, BackendError, BackendOptions, DeviceBackend, host_platform_info};

#[must_use]
pub fn default_priority_order(
    os_name: Option<&str>,
    arch: Option<&str>,
    prefer: Option<&[String]>,
) -> Vec<&'static str> {
    if let Some(pref) = prefer
        && !pref.is_empty()
    {
        let mut order: Vec<&'static str> = Vec::with_capacity(BACKEND_NAMES.len());
        for item in pref {
            let norm = item.trim().to_ascii_lowercase();
            if let Some(&canonical) = BACKEND_NAMES.iter().find(|&&b| b == norm)
                && !order.contains(&canonical)
            {
                order.push(canonical);
            }
        }
        for &name in &BACKEND_NAMES {
            if !order.contains(&name) {
                order.push(name);
            }
        }
        return order;
    }

    if let Ok(env_order) = env::var("ONIX_DARWIN_BACKEND_ORDER") {
        let trimmed = env_order.trim();
        if !trimmed.is_empty() {
            let parts: Vec<String> = trimmed
                .split(',')
                .map(|p| p.trim().to_string())
                .filter(|p| !p.is_empty())
                .collect();
            if !parts.is_empty() {
                return default_priority_order(os_name, arch, Some(&parts));
            }
        }
    }

    let (host_os, host_arch) = host_platform_info();
    let eff_os = os_name.unwrap_or(host_os);
    let eff_arch = arch.unwrap_or(host_arch);

    if eff_os == "darwin" {
        return vec!["remote-mac", "vphone", "xnulinux", "x86sim"];
    }
    if eff_os == "linux" && eff_arch == "aarch64" {
        return vec!["vphone", "xnulinux", "remote-mac", "x86sim"];
    }
    vec!["x86sim", "vphone", "xnulinux", "remote-mac"]
}

pub fn build_backend(
    name: &str,
    options: &BackendOptions,
) -> Result<Box<dyn DeviceBackend>, BackendError> {
    let norm = name.trim().to_ascii_lowercase();
    match norm.as_str() {
        "x86sim" => Ok(Box::new(X86SimBackend::from_options(options))),
        "vphone" => Ok(Box::new(VphoneBackend::from_options(options))),
        "xnulinux" => Ok(Box::new(XnulinuxBackend::from_options(options))),
        "remote-mac" => Ok(Box::new(RemoteMacBackend::from_options(options))),
        _ => Err(BackendError::new(
            norm,
            format!(
                "Unknown backend '{name}' (expected one of {})",
                BACKEND_NAMES.join(", ")
            ),
            "unknown_backend",
        )),
    }
}

#[must_use]
pub fn discover_devices(options: &BackendOptions) -> Value {
    let (os_name, arch) = host_platform_info();
    let priority = default_priority_order(Some(os_name), Some(arch), None);
    let mut devices: Vec<Value> = Vec::with_capacity(priority.len());
    let mut ready_backends: Vec<&str> = Vec::new();
    let mut available_backends: Vec<&str> = Vec::new();

    for &name in &priority {
        if let Ok(backend) = build_backend(name, options) {
            let info = backend.probe();
            if info.get("ready").and_then(Value::as_bool).unwrap_or(false) {
                ready_backends.push(name);
            }
            if info
                .get("available")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                available_backends.push(name);
            }
            devices.push(info);
        }
    }

    json!({
        "ok": true,
        "host_os": os_name,
        "host_arch": arch,
        "priority_order": priority,
        "ready_backends": ready_backends,
        "available_backends": available_backends,
        "devices": devices,
    })
}

pub fn select_backend(
    requested: &str,
    options: &BackendOptions,
    prefer: Option<&[String]>,
    require_ready: bool,
) -> Result<Value, BackendError> {
    let (os_name, arch) = host_platform_info();
    let req = if requested.trim().is_empty() {
        "auto".to_string()
    } else {
        requested.trim().to_ascii_lowercase()
    };

    if req != "auto" {
        let backend = build_backend(&req, options)?;
        let info = backend.probe();
        let ready = info.get("ready").and_then(Value::as_bool).unwrap_or(false);
        let available = info
            .get("available")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let reason = info
            .get("reason")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let ok = if require_ready { ready } else { true };
        return Ok(json!({
            "ok": ok,
            "mode": "explicit",
            "requested": req,
            "selected": if ok { Value::String(req) } else { Value::Null },
            "ready": ready,
            "available": available,
            "reason": reason,
            "host_os": os_name,
            "host_arch": arch,
            "device": info,
        }));
    }

    let priority = default_priority_order(Some(os_name), Some(arch), prefer);
    let mut candidates: Vec<Value> = Vec::with_capacity(priority.len());
    for &name in &priority {
        let backend = build_backend(name, options)?;
        candidates.push(backend.probe());
    }

    for cand in &candidates {
        if cand.get("ready").and_then(Value::as_bool).unwrap_or(false) {
            let selected = cand
                .get("backend")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let reason = cand
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            return Ok(json!({
                "ok": true,
                "mode": "auto",
                "requested": "auto",
                "selected": selected,
                "selection_tier": "ready",
                "ready": true,
                "available": true,
                "reason": reason,
                "host_os": os_name,
                "host_arch": arch,
                "priority_order": priority,
                "device": cand,
                "candidates": candidates,
            }));
        }
    }

    if !require_ready {
        for cand in &candidates {
            if cand
                .get("available")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                let selected = cand
                    .get("backend")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let reason = cand
                    .get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                return Ok(json!({
                    "ok": true,
                    "mode": "auto",
                    "requested": "auto",
                    "selected": selected,
                    "selection_tier": "available",
                    "ready": false,
                    "available": true,
                    "reason": reason,
                    "host_os": os_name,
                    "host_arch": arch,
                    "priority_order": priority,
                    "device": cand,
                    "candidates": candidates,
                }));
            }
        }
    }

    Ok(json!({
        "ok": false,
        "mode": "auto",
        "requested": "auto",
        "selected": Value::Null,
        "selection_tier": "none",
        "ready": false,
        "available": false,
        "reason": "No ready or available Apple/Darwin device backend detected on this host",
        "host_os": os_name,
        "host_arch": arch,
        "priority_order": priority,
        "candidates": candidates,
    }))
}
