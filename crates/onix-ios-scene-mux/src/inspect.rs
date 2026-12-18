// SPDX-License-Identifier: Apache-2.0

//! Layer B.2 Info.plist (XML + binary bplist00) parser and Stage Manager /
//! direct Mach-O readiness analyzer (`onix-ios-app-inspect-v1`).

use std::collections::BTreeSet;
use std::path::Path;

use plist::Value as PlistValue;
use serde::{Deserialize, Serialize};

use crate::layout::abs_path;
use crate::macho::{MachoInfo, PLATFORM_IOSSIMULATOR, parse_macho_file};

pub const INSPECT_SCHEMA: &str = "onix-ios-app-inspect-v1";

const UI_SCENE_FRAMEWORKS: &[&str] = &[
    "UIKit",
    "UIKitCore",
    "SwiftUI",
    "WebKit",
    "QuartzCore",
    "FrontBoardServices",
    "SceneKit",
    "SpriteKit",
    "RealityKit",
    "MetalKit",
    "AVKit",
    "MapKit",
    "SafariServices",
    "QuickLook",
    "PencilKit",
];

const GPU_FRAMEWORKS: &[&str] = &[
    "Metal",
    "MetalKit",
    "MetalPerformanceShaders",
    "MetalFX",
    "QuartzCore",
    "SceneKit",
    "SpriteKit",
    "RealityKit",
    "CoreImage",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentTypeInfo {
    pub content_types: Vec<String>,
    pub extensions: Vec<String>,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlistInfo {
    pub bundle_id: String,
    pub device_families: Vec<i64>,
    pub device_family_names: Vec<String>,
    pub display_name: String,
    pub document_types: Vec<DocumentTypeInfo>,
    pub executable: String,
    pub has_scene_manifest: bool,
    pub requires_full_screen: bool,
    pub short_version: String,
    pub supports_ipad: bool,
    pub supports_iphone: bool,
    pub supports_multiple_scenes: bool,
    pub url_schemes: Vec<String>,
    pub version: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InspectReport {
    pub bundle_id: String,
    pub bundle_path: String,
    pub direct_macho_tier: String,
    pub display_name: String,
    pub executable_path: String,
    pub frameworks: Vec<String>,
    pub macho: MachoInfo,
    pub plist: Option<PlistInfo>,
    pub required_mach_bootstrap_services: Vec<String>,
    pub schema: String,
    pub simulator_slice_compatible: bool,
    pub stage_manager_multi_window_ready: bool,
    pub stage_manager_reasons: Vec<String>,
}

fn device_family_name(code: i64) -> String {
    match code {
        1 => "iphone".to_string(),
        2 => "ipad".to_string(),
        3 => "tv".to_string(),
        4 => "watch".to_string(),
        7 => "vision".to_string(),
        other => other.to_string(),
    }
}

fn plist_to_string(val: &PlistValue) -> String {
    match val {
        PlistValue::String(s) => s.clone(),
        PlistValue::Integer(i) => {
            if let Some(s) = i.as_signed() {
                s.to_string()
            } else if let Some(u) = i.as_unsigned() {
                u.to_string()
            } else {
                String::new()
            }
        }
        PlistValue::Real(r) => r.to_string(),
        PlistValue::Boolean(b) => {
            if *b {
                "True".to_string()
            } else {
                "False".to_string()
            }
        }
        _ => String::new(),
    }
}

fn plist_to_bool(val: Option<&PlistValue>) -> bool {
    match val {
        Some(PlistValue::Boolean(b)) => *b,
        Some(PlistValue::Integer(i)) => {
            i.as_signed().is_some_and(|v| v != 0) || i.as_unsigned().is_some_and(|v| v != 0)
        }
        Some(PlistValue::String(s)) => !s.is_empty(),
        Some(PlistValue::Array(a)) => !a.is_empty(),
        Some(PlistValue::Dictionary(d)) => !d.is_empty(),
        _ => false,
    }
}

fn plist_dict_str(dict: &plist::Dictionary, key: &str) -> String {
    dict.get(key).map(plist_to_string).unwrap_or_default()
}

pub fn parse_info_plist(plist_path: &Path) -> Result<PlistInfo, String> {
    let raw = PlistValue::from_file(plist_path)
        .map_err(|e| format!("parse Info.plist {}: {e}", plist_path.display()))?;
    let dict = raw
        .as_dictionary()
        .ok_or_else(|| format!("Info.plist root is not a dictionary: {}", plist_path.display()))?;

    let mut device_families: Vec<i64> = Vec::new();
    if let Some(df_val) = dict.get("UIDeviceFamily") {
        match df_val {
            PlistValue::Integer(i) => {
                if let Some(v) = i.as_signed() {
                    device_families.push(v);
                }
            }
            PlistValue::Array(arr) => {
                for item in arr {
                    match item {
                        PlistValue::Integer(i) => {
                            if let Some(v) = i.as_signed()
                                && v >= 0
                            {
                                device_families.push(v);
                            }
                        }
                        PlistValue::String(s)
                            if !s.is_empty() && s.chars().all(|c| c.is_ascii_digit()) =>
                        {
                            if let Ok(v) = s.parse::<i64>() {
                                device_families.push(v);
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    let scene_manifest = dict
        .get("UIApplicationSceneManifest")
        .and_then(PlistValue::as_dictionary);
    let has_scene_manifest = scene_manifest.is_some();
    let supports_multiple_scenes = scene_manifest
        .is_some_and(|m| plist_to_bool(m.get("UIApplicationSupportsMultipleScenes")));

    let mut url_schemes: Vec<String> = Vec::new();
    if let Some(PlistValue::Array(entries)) = dict.get("CFBundleURLTypes") {
        for entry in entries {
            if let Some(edict) = entry.as_dictionary()
                && let Some(PlistValue::Array(schemes)) = edict.get("CFBundleURLSchemes")
            {
                for scheme in schemes {
                    let s = plist_to_string(scheme).trim().to_string();
                    if !s.is_empty() && !url_schemes.contains(&s) {
                        url_schemes.push(s);
                    }
                }
            }
        }
    }

    let mut document_types: Vec<DocumentTypeInfo> = Vec::new();
    if let Some(PlistValue::Array(entries)) = dict.get("CFBundleDocumentTypes") {
        for entry in entries {
            if let Some(edict) = entry.as_dictionary() {
                let name = plist_dict_str(edict, "CFBundleTypeName");
                let content_types = edict
                    .get("LSItemContentTypes")
                    .and_then(PlistValue::as_array)
                    .map(|a| a.iter().map(plist_to_string).collect())
                    .unwrap_or_default();
                let extensions = edict
                    .get("CFBundleTypeExtensions")
                    .and_then(PlistValue::as_array)
                    .map(|a| a.iter().map(plist_to_string).collect())
                    .unwrap_or_default();
                document_types.push(DocumentTypeInfo {
                    name,
                    content_types,
                    extensions,
                });
            }
        }
    }

    let display_name = {
        let dn = plist_dict_str(dict, "CFBundleDisplayName");
        if !dn.is_empty() {
            dn
        } else {
            plist_dict_str(dict, "CFBundleName")
        }
    };

    let supports_iphone = device_families.contains(&1);
    let supports_ipad = device_families.contains(&2);
    let device_family_names = device_families
        .iter()
        .map(|&f| device_family_name(f))
        .collect();

    Ok(PlistInfo {
        bundle_id: plist_dict_str(dict, "CFBundleIdentifier"),
        display_name,
        executable: plist_dict_str(dict, "CFBundleExecutable"),
        version: plist_dict_str(dict, "CFBundleVersion"),
        short_version: plist_dict_str(dict, "CFBundleShortVersionString"),
        device_families,
        device_family_names,
        supports_iphone,
        supports_ipad,
        has_scene_manifest,
        supports_multiple_scenes,
        requires_full_screen: plist_to_bool(dict.get("UIRequiresFullScreen")),
        url_schemes,
        document_types,
    })
}

/// Return exact Mach bootstrap services required for Layer B.2 direct execution.
#[must_use]
pub fn compute_bootstrap_services(frameworks: &[String], direct_tier: &str) -> Vec<String> {
    if direct_tier == "unsupported_encrypted_or_device_only" {
        return Vec::new();
    }

    let has_fw = |name: &str| frameworks.iter().any(|f| f == name);
    let has_any = |list: &[&str]| frameworks.iter().any(|f| list.contains(&f.as_str()));

    let mut services: Vec<String> = vec![
        "com.apple.cfprefsd.xpc.daemon".to_string(),
        "com.apple.notifyd".to_string(),
        "com.apple.mobilegestalt.xpc".to_string(),
        "com.apple.logd".to_string(),
    ];

    let mut add = |name: &str| {
        if !services.iter().any(|s| s == name) {
            services.push(name.to_string());
        }
    };

    if direct_tier == "uikit_scene_shim_required" || has_any(UI_SCENE_FRAMEWORKS) {
        add("com.apple.frontboard.systemappservices");
        add("com.apple.runningboard");
        add("com.apple.backboard.hid.services");
        add("IndigoHIDRegistrationPort");
        add("com.apple.CARenderServer");
        add("com.apple.IOSurface.Remote");
        add("com.apple.pasteboard.pasted");
        add("com.apple.lsd");
        add("com.apple.fontservicesd");
    }

    if has_any(GPU_FRAMEWORKS) {
        add("com.apple.metal.simulator");
        add("com.apple.IOSurface.Remote");
    }

    if has_fw("WebKit") || has_fw("SafariServices") {
        add("com.apple.nsurlsessiond");
        add("com.apple.trustd");
    }

    if has_fw("Security") || has_fw("LocalAuthentication") {
        add("com.apple.securityd");
        if has_fw("LocalAuthentication") {
            add("com.apple.CoreAuthentication.daemon");
        }
    }

    if has_fw("CoreLocation") || has_fw("MapKit") {
        add("com.apple.locationd");
        if has_fw("MapKit") {
            add("com.apple.geod");
        }
    }

    if has_fw("UserNotifications") {
        add("com.apple.usernotifications.usernotificationservice");
    }

    if has_fw("AVFoundation") || has_fw("AudioToolbox") || has_fw("CoreAudio") {
        add("com.apple.audio.systemsoundserver-simd");
    }

    if has_fw("FileProvider") || has_fw("UniformTypeIdentifiers") {
        add("com.apple.FileCoordination");
    }

    services
}

/// Inspect an iOS/iPadOS `.app` bundle (or raw Mach-O executable) for Layer B readiness.
pub fn inspect_app_bundle(target_path: &Path) -> Result<InspectReport, String> {
    let abs_target =
        abs_path(target_path).map_err(|e| format!("resolve {}: {e}", target_path.display()))?;
    let plist_info: Option<PlistInfo>;
    let exe_path;

    if abs_target.is_dir() {
        let plist_path = abs_target.join("Info.plist");
        if !plist_path.is_file() {
            return Err(format!(
                "Info.plist not found in bundle: {}",
                abs_target.display()
            ));
        }
        let parsed = parse_info_plist(&plist_path)?;
        if parsed.executable.is_empty() {
            return Err(format!(
                "CFBundleExecutable missing in {}",
                plist_path.display()
            ));
        }
        exe_path = abs_target.join(&parsed.executable);
        if !exe_path.is_file() {
            return Err(format!(
                "CFBundleExecutable not found: {}",
                exe_path.display()
            ));
        }
        plist_info = Some(parsed);
    } else if abs_target.is_file() {
        plist_info = None;
        exe_path = abs_target.clone();
    } else {
        return Err(format!(
            "Target path does not exist: {}",
            abs_target.display()
        ));
    }

    let macho = parse_macho_file(&exe_path)?;
    let slices = &macho.slices;

    let compatible_slices: Vec<_> = slices
        .iter()
        .filter(|s| s.platform_id == Some(PLATFORM_IOSSIMULATOR) && !s.encrypted)
        .collect();
    let simulator_slice_compatible = !compatible_slices.is_empty();

    let any_encrypted = slices.iter().any(|s| s.encrypted);
    let platforms_present: BTreeSet<&str> = slices.iter().map(|s| s.platform.as_str()).collect();

    let mut fw_set: BTreeSet<String> = BTreeSet::new();
    if simulator_slice_compatible {
        for s in &compatible_slices {
            for fw in &s.frameworks {
                fw_set.insert(fw.clone());
            }
        }
    } else {
        for s in slices {
            for fw in &s.frameworks {
                fw_set.insert(fw.clone());
            }
        }
    }
    let frameworks: Vec<String> = fw_set.into_iter().collect();
    let has_ui_frameworks = frameworks
        .iter()
        .any(|f| UI_SCENE_FRAMEWORKS.contains(&f.as_str()));

    let direct_tier = if !simulator_slice_compatible {
        "unsupported_encrypted_or_device_only"
    } else if has_ui_frameworks {
        "uikit_scene_shim_required"
    } else {
        "headless_cli"
    };

    let mut reasons: Vec<String> = Vec::new();
    if simulator_slice_compatible {
        let arches: Vec<&str> = compatible_slices
            .iter()
            .map(|s| s.arch.as_str())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        reasons.push(format!(
            "unencrypted IOSSIMULATOR slice present ({})",
            arches.join(", ")
        ));
    } else {
        if any_encrypted {
            reasons.push(
                "binary carries FairPlay encryption (cryptid != 0; unsupported)".to_string(),
            );
        }
        if !platforms_present.contains("IOSSIMULATOR") {
            let joined = if platforms_present.is_empty() {
                "none".to_string()
            } else {
                platforms_present
                    .iter()
                    .copied()
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            reasons.push(format!(
                "no PLATFORM_IOSSIMULATOR slice (found platforms: {joined})"
            ));
        }
    }

    if let Some(ref pi) = plist_info {
        if pi.supports_ipad {
            reasons.push("UIDeviceFamily includes iPad (2)".to_string());
        } else {
            reasons.push("UIDeviceFamily does not include iPad (2)".to_string());
        }
        if pi.supports_multiple_scenes {
            reasons.push("UIApplicationSupportsMultipleScenes is true".to_string());
        } else {
            reasons.push("UIApplicationSupportsMultipleScenes is false or missing".to_string());
        }
        if pi.requires_full_screen {
            reasons.push(
                "UIRequiresFullScreen is true (restricts Stage Manager / Split View resizing)"
                    .to_string(),
            );
        }
    } else {
        reasons.push("raw Mach-O binary without Info.plist bundle metadata".to_string());
    }

    let stage_manager_ready = simulator_slice_compatible
        && plist_info
            .as_ref()
            .is_some_and(|pi| pi.supports_ipad && pi.supports_multiple_scenes && !pi.requires_full_screen);

    let bootstrap_services = compute_bootstrap_services(&frameworks, direct_tier);

    let bundle_id = plist_info
        .as_ref()
        .map(|p| p.bundle_id.clone())
        .unwrap_or_default();
    let display_name = plist_info
        .as_ref()
        .map(|p| p.display_name.clone())
        .unwrap_or_else(|| {
            exe_path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
        });

    Ok(InspectReport {
        schema: INSPECT_SCHEMA.to_string(),
        bundle_path: abs_target.to_string_lossy().into_owned(),
        executable_path: exe_path.to_string_lossy().into_owned(),
        bundle_id,
        display_name,
        plist: plist_info,
        macho,
        frameworks,
        simulator_slice_compatible,
        stage_manager_multi_window_ready: stage_manager_ready,
        stage_manager_reasons: reasons,
        direct_macho_tier: direct_tier.to_string(),
        required_mach_bootstrap_services: bootstrap_services,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::macho::test_helpers::{CPU_TYPE_ARM64, build_macho_64, wrap_fat};
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

    fn mk_temp_dir(prefix: &str) -> std::path::PathBuf {
        let seq = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "onix-inspect-{prefix}-{}-{seq}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn test_inspect_binary_plist_stage_manager_ready() {
        let dir = mk_temp_dir("stage");
        let app = dir.join("StageApp.app");
        fs::create_dir_all(&app).unwrap();

        let mut scene_manifest = plist::Dictionary::new();
        scene_manifest.insert(
            "UIApplicationSupportsMultipleScenes".to_string(),
            PlistValue::Boolean(true),
        );

        let mut url_entry = plist::Dictionary::new();
        url_entry.insert(
            "CFBundleURLSchemes".to_string(),
            PlistValue::Array(vec![PlistValue::String("stageapp".to_string())]),
        );

        let mut root = plist::Dictionary::new();
        root.insert(
            "CFBundleIdentifier".to_string(),
            PlistValue::String("com.example.StageApp".to_string()),
        );
        root.insert(
            "CFBundleDisplayName".to_string(),
            PlistValue::String("StageApp".to_string()),
        );
        root.insert(
            "CFBundleExecutable".to_string(),
            PlistValue::String("StageApp".to_string()),
        );
        root.insert(
            "UIDeviceFamily".to_string(),
            PlistValue::Array(vec![
                PlistValue::Integer(1.into()),
                PlistValue::Integer(2.into()),
            ]),
        );
        root.insert(
            "UIApplicationSceneManifest".to_string(),
            PlistValue::Dictionary(scene_manifest),
        );
        root.insert(
            "CFBundleURLTypes".to_string(),
            PlistValue::Array(vec![PlistValue::Dictionary(url_entry)]),
        );

        PlistValue::Dictionary(root)
            .to_file_binary(app.join("Info.plist"))
            .unwrap();

        let macho = build_macho_64(
            CPU_TYPE_ARM64,
            PLATFORM_IOSSIMULATOR,
            &[
                "/usr/lib/libSystem.B.dylib",
                "/System/Library/Frameworks/UIKit.framework/UIKit",
                "/System/Library/Frameworks/Metal.framework/Metal",
            ],
            &["/System/Library/Frameworks/SwiftUI.framework/SwiftUI"],
            0,
        );
        fs::write(app.join("StageApp"), macho).unwrap();

        let rep = inspect_app_bundle(&app).unwrap();
        assert_eq!(rep.schema, INSPECT_SCHEMA);
        assert_eq!(rep.bundle_id, "com.example.StageApp");
        assert!(rep.simulator_slice_compatible);
        assert!(rep.stage_manager_multi_window_ready);
        assert_eq!(rep.direct_macho_tier, "uikit_scene_shim_required");
        assert_eq!(rep.frameworks, vec!["Metal", "SwiftUI", "UIKit"]);
        assert!(
            rep.required_mach_bootstrap_services
                .contains(&"com.apple.CARenderServer".to_string())
        );
        assert!(
            rep.required_mach_bootstrap_services
                .contains(&"com.apple.metal.simulator".to_string())
        );
        assert_eq!(rep.plist.as_ref().unwrap().url_schemes, vec!["stageapp"]);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_inspect_encrypted_device_only_and_fat_headless() {
        let dir = mk_temp_dir("enc-fat");

        // Encrypted device-only
        let app_b = dir.join("DeviceOnly.app");
        fs::create_dir_all(&app_b).unwrap();
        let mut pb = plist::Dictionary::new();
        pb.insert(
            "CFBundleIdentifier".to_string(),
            PlistValue::String("com.example.DeviceOnly".to_string()),
        );
        pb.insert(
            "CFBundleExecutable".to_string(),
            PlistValue::String("DeviceOnly".to_string()),
        );
        pb.insert(
            "UIDeviceFamily".to_string(),
            PlistValue::Array(vec![PlistValue::Integer(1.into())]),
        );
        PlistValue::Dictionary(pb)
            .to_file_xml(app_b.join("Info.plist"))
            .unwrap();
        let macho_b = build_macho_64(
            CPU_TYPE_ARM64,
            2, // PLATFORM_IOS
            &["/System/Library/Frameworks/UIKit.framework/UIKit"],
            &[],
            1, // cryptid=1
        );
        fs::write(app_b.join("DeviceOnly"), macho_b).unwrap();

        let rep_b = inspect_app_bundle(&app_b).unwrap();
        assert!(!rep_b.simulator_slice_compatible);
        assert!(!rep_b.stage_manager_multi_window_ready);
        assert_eq!(rep_b.direct_macho_tier, "unsupported_encrypted_or_device_only");
        assert!(rep_b.required_mach_bootstrap_services.is_empty());

        // Universal FAT headless CLI
        let raw_bin = dir.join("HeadlessTool");
        let fat = wrap_fat(&[(
            CPU_TYPE_ARM64,
            build_macho_64(
                CPU_TYPE_ARM64,
                PLATFORM_IOSSIMULATOR,
                &["/System/Library/Frameworks/Foundation.framework/Foundation"],
                &[],
                0,
            ),
        )]);
        fs::write(&raw_bin, fat).unwrap();

        let rep_c = inspect_app_bundle(&raw_bin).unwrap();
        assert!(rep_c.macho.is_fat);
        assert!(rep_c.simulator_slice_compatible);
        assert_eq!(rep_c.direct_macho_tier, "headless_cli");
        assert!(!rep_c.stage_manager_multi_window_ready);
        assert!(
            rep_c
                .required_mach_bootstrap_services
                .contains(&"com.apple.cfprefsd.xpc.daemon".to_string())
        );
        assert!(
            !rep_c
                .required_mach_bootstrap_services
                .contains(&"com.apple.CARenderServer".to_string())
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
