// SPDX-License-Identifier: Apache-2.0

//! Zero-SpringBoard Darling execution plan builder (`plan`).

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde_json::{Value, json};

use crate::discovery::probe_runtime;
use crate::macho::{
    GPU_FRAMEWORKS, MachoSlice, PLATFORM_IOSSIMULATOR, TIER_DIRECT_EXEC, TIER_INTERPOSE_READY,
    TIER_SCENE_SHIM_REQUIRED, TIER_UNSUPPORTED, UI_SCENE_FRAMEWORKS, inspect_shim_dylib,
    parse_macho_file, resolve_target_executable,
};
use crate::{PLAN_SCHEMA, abspath, abspath_expanded, to_darling_path, uuid_v4_upper};

#[derive(Debug, Clone, Default)]
pub struct PlanOptions<'a> {
    pub runtime_arg: Option<&'a str>,
    pub data_root_arg: Option<&'a str>,
    pub darling_arg: Option<&'a str>,
    pub prefix_arg: Option<&'a str>,
    pub udid_arg: Option<&'a str>,
    pub allow_uikit_experimental: bool,
    pub shim_dylib_arg: Option<&'a str>,
    pub target_args: &'a [String],
}

#[must_use]
pub fn build_zero_springboard_env(
    runtime_root: &str,
    prefix: &str,
    udid: &str,
    home_dir: Option<&str>,
    shim_dylib: Option<&str>,
) -> BTreeMap<String, String> {
    let rt_darling = to_darling_path(runtime_root);
    let prefix_abs = abspath(prefix);
    let host_home = match home_dir {
        Some(h) if !h.is_empty() => abspath(h),
        _ => format!("{prefix_abs}.simhome"),
    };
    let host_tmp = Path::new(&host_home).join("tmp");
    let home_darling = to_darling_path(&host_home);
    let tmp_darling = format!("{}/", to_darling_path(&host_tmp.to_string_lossy()));

    let guest_path = ["/usr/bin", "/bin", "/usr/sbin", "/sbin"]
        .iter()
        .map(|p| format!("{rt_darling}{p}"))
        .collect::<Vec<_>>()
        .join(":");

    let mut env = BTreeMap::new();
    env.insert("DPREFIX".to_owned(), prefix_abs.clone());
    env.insert("X86SIM_DPREFIX".to_owned(), prefix_abs);
    env.insert("X86SIM_PRIVATE_SHM".to_owned(), "1".to_owned());

    env.insert("DYLD_ROOT_PATH".to_owned(), rt_darling.clone());
    env.insert("DYLD_SHARED_REGION".to_owned(), "use".to_owned());
    env.insert("SIMULATOR_ROOT".to_owned(), rt_darling.clone());
    env.insert("SIMULATOR_RUNTIME_ROOT".to_owned(), rt_darling.clone());
    env.insert("IPHONE_SIMULATOR_ROOT".to_owned(), rt_darling.clone());
    env.insert(
        "DYLD_FALLBACK_FRAMEWORK_PATH".to_owned(),
        format!("{rt_darling}/System/Library/Frameworks"),
    );
    env.insert(
        "DYLD_FALLBACK_LIBRARY_PATH".to_owned(),
        format!("{rt_darling}/usr/lib"),
    );

    env.insert("SIMULATOR_UDID".to_owned(), udid.to_owned());
    env.insert("SIMULATOR_ARCHS".to_owned(), "arm64".to_owned());
    env.insert(
        "SIMULATOR_SHARED_RESOURCES_DIRECTORY".to_owned(),
        home_darling.clone(),
    );
    env.insert(
        "IPHONE_SHARED_RESOURCES_DIRECTORY".to_owned(),
        home_darling.clone(),
    );
    env.insert("SIMULATOR_HOST_HOME".to_owned(), home_darling.clone());
    env.insert(
        "SIMULATOR_LOG_ROOT".to_owned(),
        format!("{home_darling}/Library/Logs"),
    );
    env.insert("HOME".to_owned(), home_darling.clone());
    env.insert("CFFIXED_USER_HOME".to_owned(), home_darling);
    env.insert("TMPDIR".to_owned(), tmp_darling);
    env.insert("LIBC_FATAL_STDERR_".to_owned(), "1".to_owned());
    env.insert("PATH".to_owned(), guest_path);

    if let Some(shim) = shim_dylib
        && !shim.is_empty()
    {
        env.insert("DYLD_INSERT_LIBRARIES".to_owned(), to_darling_path(shim));
    }

    env
}

pub const GUEST_ENV_KEYS: &[&str] = &[
    "LIBC_FATAL_STDERR_",
    "DYLD_ROOT_PATH",
    "DYLD_INSERT_LIBRARIES",
    "DYLD_SHARED_REGION",
    "DYLD_FALLBACK_FRAMEWORK_PATH",
    "DYLD_FALLBACK_LIBRARY_PATH",
    "SIMULATOR_ROOT",
    "SIMULATOR_RUNTIME_ROOT",
    "IPHONE_SIMULATOR_ROOT",
    "SIMULATOR_UDID",
    "SIMULATOR_ARCHS",
    "SIMULATOR_SHARED_RESOURCES_DIRECTORY",
    "IPHONE_SHARED_RESOURCES_DIRECTORY",
    "SIMULATOR_HOST_HOME",
    "SIMULATOR_LOG_ROOT",
    "HOME",
    "CFFIXED_USER_HOME",
    "TMPDIR",
    "PATH",
    "ONIX_DIRECT_SURFACE_SOCK",
    "ONIX_DIRECT_SURFACE_HOST_SOCK",
    "ONIX_DIRECT_SURFACE_W",
    "ONIX_DIRECT_SURFACE_H",
];

#[must_use]
pub fn build_darling_argv(
    darling_bin: &str,
    exe_path: &str,
    sim_env: &BTreeMap<String, String>,
    target_args: &[String],
) -> Vec<String> {
    let mut argv = vec![darling_bin.to_owned(), "shell".to_owned(), "env".to_owned()];
    for &key in GUEST_ENV_KEYS {
        if let Some(val) = sim_env.get(key) {
            argv.push(format!("{key}={val}"));
        }
    }
    argv.push(to_darling_path(exe_path));
    argv.extend(target_args.iter().cloned());
    argv
}

pub fn build_exec_plan(target_path: &str, opts: &PlanOptions<'_>) -> Result<Value, String> {
    let (abs_target, exe_path, plist_info) = resolve_target_executable(target_path)?;
    let macho = parse_macho_file(Path::new(&exe_path))?;
    let slices = &macho.slices;

    let arm64_sim_slices: Vec<&MachoSlice> = slices
        .iter()
        .filter(|s| {
            s.arch == "arm64" && s.platform_id == Some(PLATFORM_IOSSIMULATOR) && !s.encrypted
        })
        .collect();
    let any_sim_unencrypted: Vec<&MachoSlice> = slices
        .iter()
        .filter(|s| s.platform_id == Some(PLATFORM_IOSSIMULATOR) && !s.encrypted)
        .collect();
    let any_encrypted = slices.iter().any(|s| s.encrypted);

    let platforms_present: Vec<String> = slices
        .iter()
        .map(|s| s.platform.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let arches_present: Vec<String> = slices
        .iter()
        .map(|s| s.arch.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();

    let fw_source: Vec<&MachoSlice> = if !arm64_sim_slices.is_empty() {
        arm64_sim_slices.clone()
    } else if !any_sim_unencrypted.is_empty() {
        any_sim_unencrypted.clone()
    } else {
        slices.iter().collect()
    };

    let frameworks: Vec<String> = fw_source
        .iter()
        .flat_map(|s| s.frameworks.iter().cloned())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();

    let ui_frameworks: Vec<String> = frameworks
        .iter()
        .filter(|fw| UI_SCENE_FRAMEWORKS.contains(&fw.as_str()))
        .cloned()
        .collect();
    let gpu_frameworks: Vec<String> = frameworks
        .iter()
        .filter(|fw| GPU_FRAMEWORKS.contains(&fw.as_str()))
        .cloned()
        .collect();

    let mut errors: Vec<String> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();

    let mut shim_inspection: Option<Value> = None;
    let mut validated_shim_dylib: Option<String> = None;
    if let Some(shim_arg) = opts.shim_dylib_arg
        && !shim_arg.is_empty()
    {
        let insp = inspect_shim_dylib(shim_arg);
        if insp["milestone3_ready"].as_bool() == Some(true) {
            validated_shim_dylib = insp["path"].as_str().map(ToOwned::to_owned);
        } else if let Some(errs) = insp["errors"].as_array() {
            for serr in errs {
                if let Some(s) = serr.as_str() {
                    errors.push(format!("Invalid --shim-dylib: {s}"));
                }
            }
        }
        shim_inspection = Some(insp);
    }

    let tier = if arm64_sim_slices.is_empty() {
        if any_encrypted {
            errors.push(
                "Refusing encrypted binary (LC_ENCRYPTION_INFO_64 cryptid != 0): \
                 onix-ios-direct-exec strictly validates unencrypted simulator slices and never bypasses FairPlay encryption."
                    .to_owned(),
            );
        }
        if !platforms_present.iter().any(|p| p == "IOSSIMULATOR") {
            let found = if platforms_present.is_empty() {
                "none".to_owned()
            } else {
                platforms_present.join(", ")
            };
            errors.push(format!(
                "Refusing non-simulator binary (no PLATFORM_IOSSIMULATOR=7 slice; found platforms: {found})."
            ));
        } else if !arches_present.iter().any(|a| a == "arm64") {
            let found = if arches_present.is_empty() {
                "none".to_owned()
            } else {
                arches_present.join(", ")
            };
            errors.push(format!(
                "Refusing binary without an arm64 PLATFORM_IOSSIMULATOR slice (found arches: {found})."
            ));
        } else {
            errors.push("No unencrypted arm64 PLATFORM_IOSSIMULATOR slice found.".to_owned());
        }
        TIER_UNSUPPORTED
    } else if !ui_frameworks.is_empty() {
        if validated_shim_dylib.is_some() {
            TIER_INTERPOSE_READY
        } else {
            let suffix = if opts.allow_uikit_experimental {
                "Proceeding experimentally because --allow-uikit-experimental was set."
            } else {
                "Pass --shim-dylib <PATH> (Milestone 3) or --allow-uikit-experimental to attempt launch."
            };
            warnings.push(format!(
                "Binary links UI/scene framework(s) ({}); \
                 Milestone 2 CARenderServer/IOSurface/FBSWorkspace scene shim is required for interactive UI. {suffix}",
                ui_frameworks.join(", ")
            ));
            TIER_SCENE_SHIM_REQUIRED
        }
    } else {
        TIER_DIRECT_EXEC
    };

    if !gpu_frameworks.is_empty() && tier != TIER_UNSUPPORTED {
        warnings.push(format!(
            "Binary links GPU framework(s) ({}); \
             Metal compute requires iosurfaced/metalhostd or software fallback.",
            gpu_frameworks.join(", ")
        ));
    }

    let probe = probe_runtime(opts.runtime_arg, opts.data_root_arg, opts.darling_arg);
    let runtime_root = probe["runtime_root"]
        .as_str()
        .map(ToOwned::to_owned)
        .or_else(|| opts.runtime_arg.filter(|s| !s.is_empty()).map(abspath));
    let darling_bin = probe["darling_bin"]
        .as_str()
        .map(ToOwned::to_owned)
        .or_else(|| opts.darling_arg.filter(|s| !s.is_empty()).map(abspath));

    if probe["milestone1_ready"].as_bool() != Some(true) && tier != TIER_UNSUPPORTED {
        let missing_list: Vec<&str> = probe["missing"]
            .as_array()
            .map(|arr| arr.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        warnings.push(format!(
            "Runtime probe reported missing Milestone 1 component(s): {}",
            missing_list.join(", ")
        ));
    }

    let udid = opts
        .udid_arg
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_uppercase)
        .unwrap_or_else(uuid_v4_upper);

    let udid_short: String = udid.to_ascii_lowercase().chars().take(8).collect();
    let prefix = match opts.prefix_arg.filter(|s| !s.is_empty()) {
        Some(p) => abspath_expanded(p),
        None => std::env::temp_dir()
            .join(format!("onix-ios-direct-exec-{udid_short}"))
            .to_string_lossy()
            .into_owned(),
    };

    let ok = errors.is_empty();
    let mut sim_env: BTreeMap<String, String> = BTreeMap::new();
    let mut argv: Vec<String> = Vec::new();
    if let Some(rt) = runtime_root.as_deref() {
        sim_env = build_zero_springboard_env(
            rt,
            &prefix,
            &udid,
            None,
            validated_shim_dylib.as_deref(),
        );
        if let Some(db) = darling_bin.as_deref()
            && ok
            && tier != TIER_UNSUPPORTED
        {
            argv = build_darling_argv(db, &exe_path, &sim_env, opts.target_args);
        }
    }

    let primary_slice = arm64_sim_slices
        .first()
        .copied()
        .or_else(|| any_sim_unencrypted.first().copied())
        .or_else(|| slices.first());

    let bundle_id = plist_info
        .as_ref()
        .map(|p| p.bundle_id.as_str())
        .unwrap_or("");

    Ok(json!({
        "ok": ok,
        "schema": PLAN_SCHEMA,
        "zero_springboard": true,
        "target": abs_target,
        "executable": exe_path,
        "bundle_id": bundle_id,
        "plist": plist_info,
        "tier": tier,
        "arch": primary_slice.map(|s| s.arch.as_str()),
        "platform": primary_slice.map(|s| s.platform.as_str()),
        "platform_id": primary_slice.and_then(|s| s.platform_id),
        "filetype": primary_slice.map(|s| s.filetype.as_str()),
        "encrypted": any_encrypted,
        "shim_dylib": validated_shim_dylib,
        "shim_inspection": shim_inspection,
        "macho": macho,
        "frameworks": frameworks,
        "ui_frameworks": ui_frameworks,
        "gpu_frameworks": gpu_frameworks,
        "runtime_root": runtime_root,
        "darling_bin": darling_bin,
        "prefix": prefix,
        "udid": udid,
        "env": sim_env,
        "argv": argv,
        "warnings": warnings,
        "errors": errors,
    }))
}
