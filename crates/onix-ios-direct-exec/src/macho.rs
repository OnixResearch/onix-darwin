// SPDX-License-Identifier: Apache-2.0

//! Pure-Rust Mach-O & Info.plist validator and Milestone 3 interpose shim
//! inspector (`inspect-shim`).

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{INSPECT_SHIM_SCHEMA, abspath, abspath_expanded, to_darling_path};

pub const MH_MAGIC: u32 = 0xFEED_FACE;
pub const MH_CIGAM: u32 = 0xCEFA_EDFE;
pub const MH_MAGIC_64: u32 = 0xFEED_FACF;
pub const MH_CIGAM_64: u32 = 0xCFFA_EDFE;
pub const FAT_MAGIC: u32 = 0xCAFE_BABE;
pub const FAT_CIGAM: u32 = 0xBEBA_FECA;
pub const FAT_MAGIC_64: u32 = 0xCAFE_BABF;
pub const FAT_CIGAM_64: u32 = 0xBFBA_FECA;

pub const LC_LOAD_DYLIB: u32 = 0x0000_000C;
pub const LC_LOAD_WEAK_DYLIB: u32 = 0x8000_0018;
pub const LC_REEXPORT_DYLIB: u32 = 0x8000_001F;
pub const LC_LAZY_LOAD_DYLIB: u32 = 0x0000_0020;
pub const LC_LOAD_UPWARD_DYLIB: u32 = 0x8000_0023;
pub const LC_ENCRYPTION_INFO: u32 = 0x0000_0021;
pub const LC_VERSION_MIN_MACOSX: u32 = 0x0000_0024;
pub const LC_VERSION_MIN_IPHONEOS: u32 = 0x0000_0025;
pub const LC_VERSION_MIN_TVOS: u32 = 0x0000_002F;
pub const LC_VERSION_MIN_WATCHOS: u32 = 0x0000_0030;
pub const LC_ENCRYPTION_INFO_64: u32 = 0x0000_002C;
pub const LC_BUILD_VERSION: u32 = 0x0000_0032;

pub const CPU_TYPE_ARM64: u32 = 0x0100_000C;
pub const PLATFORM_IOSSIMULATOR: u32 = 7;
pub const MH_EXECUTE: u32 = 2;
pub const MH_DYLIB: u32 = 6;

pub const TIER_DIRECT_EXEC: &str = "milestone1_direct_exec";
pub const TIER_SCENE_SHIM_REQUIRED: &str = "milestone2_scene_shim_required";
pub const TIER_INTERPOSE_READY: &str = "milestone3_interpose_ready";
pub const TIER_UNSUPPORTED: &str = "unsupported_encrypted_or_device_only";

pub const UI_SCENE_FRAMEWORKS: &[&str] = &[
    "UIKit",
    "UIKitCore",
    "SwiftUI",
    "WebKit",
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

pub const GPU_FRAMEWORKS: &[&str] = &[
    "Metal",
    "MetalKit",
    "MetalPerformanceShaders",
    "MetalFX",
    "QuartzCore",
    "CoreImage",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MachoSlice {
    pub arch: String,
    pub cputype: u32,
    pub cpusubtype: u32,
    pub is_64bit: bool,
    pub filetype: String,
    pub flags: u32,
    pub platform_id: Option<u32>,
    pub platform: String,
    pub minos: Option<String>,
    pub sdk: Option<String>,
    pub has_encryption_info: bool,
    pub cryptid: u32,
    pub encrypted: bool,
    pub dylibs: Vec<String>,
    pub weak_dylibs: Vec<String>,
    pub frameworks: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MachoInfo {
    pub is_fat: bool,
    pub slice_count: usize,
    pub slices: Vec<MachoSlice>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlistSummary {
    pub bundle_id: String,
    pub display_name: String,
    pub executable: String,
    pub version: String,
    pub short_version: String,
}

fn cpu_type_name(cputype: u32) -> String {
    match cputype {
        0x0100_000C => "arm64".to_owned(),
        0x0200_000C => "arm64_32".to_owned(),
        0x0100_0007 => "x86_64".to_owned(),
        0x0000_000C => "arm".to_owned(),
        0x0000_0007 => "i386".to_owned(),
        other => format!("0x{other:08x}"),
    }
}

fn filetype_name(filetype: u32) -> String {
    match filetype {
        1 => "MH_OBJECT".to_owned(),
        2 => "MH_EXECUTE".to_owned(),
        3 => "MH_FVMLIB".to_owned(),
        4 => "MH_CORE".to_owned(),
        5 => "MH_PRELOAD".to_owned(),
        6 => "MH_DYLIB".to_owned(),
        7 => "MH_DYLINKER".to_owned(),
        8 => "MH_BUNDLE".to_owned(),
        9 => "MH_DYLIB_STUB".to_owned(),
        10 => "MH_DSYM".to_owned(),
        11 => "MH_KEXT_BUNDLE".to_owned(),
        other => format!("0x{other:x}"),
    }
}

fn platform_name(pid: u32) -> String {
    match pid {
        1 => "MACOS".to_owned(),
        2 => "IOS".to_owned(),
        3 => "TVOS".to_owned(),
        4 => "WATCHOS".to_owned(),
        5 => "BRIDGEOS".to_owned(),
        6 => "MACCATALYST".to_owned(),
        7 => "IOSSIMULATOR".to_owned(),
        8 => "TVOSSIMULATOR".to_owned(),
        9 => "WATCHOSSIMULATOR".to_owned(),
        10 => "DRIVERKIT".to_owned(),
        11 => "VISIONOS".to_owned(),
        12 => "VISIONOSSIMULATOR".to_owned(),
        other => format!("UNKNOWN_{other}"),
    }
}

fn decode_packed_version(ver: u32) -> String {
    let major = (ver >> 16) & 0xFFFF;
    let minor = (ver >> 8) & 0xFF;
    let patch = ver & 0xFF;
    format!("{major}.{minor}.{patch}")
}

fn framework_name_from_dylib(path: &str) -> Option<String> {
    let re = Regex::new(r"/([^/]+)\.framework/").ok()?;
    re.captures(path).map(|caps| caps[1].to_owned())
}

fn is_dylib_load_cmd(cmd: u32) -> bool {
    matches!(
        cmd,
        LC_LOAD_DYLIB
            | LC_LOAD_WEAK_DYLIB
            | LC_REEXPORT_DYLIB
            | LC_LAZY_LOAD_DYLIB
            | LC_LOAD_UPWARD_DYLIB
    )
}

fn read_u32(data: &[u8], off: usize, big_endian: bool) -> Result<u32, String> {
    let end = off
        .checked_add(4)
        .ok_or_else(|| format!("offset overflow reading u32 at offset {off}"))?;
    let bytes: [u8; 4] = data
        .get(off..end)
        .ok_or_else(|| format!("unexpected EOF reading u32 at offset {off}"))?
        .try_into()
        .map_err(|_| format!("slice conversion failed at offset {off}"))?;
    Ok(if big_endian {
        u32::from_be_bytes(bytes)
    } else {
        u32::from_le_bytes(bytes)
    })
}

fn read_u64(data: &[u8], off: usize, big_endian: bool) -> Result<u64, String> {
    let end = off
        .checked_add(8)
        .ok_or_else(|| format!("offset overflow reading u64 at offset {off}"))?;
    let bytes: [u8; 8] = data
        .get(off..end)
        .ok_or_else(|| format!("unexpected EOF reading u64 at offset {off}"))?
        .try_into()
        .map_err(|_| format!("slice conversion failed at offset {off}"))?;
    Ok(if big_endian {
        u64::from_be_bytes(bytes)
    } else {
        u64::from_le_bytes(bytes)
    })
}

fn parse_macho_slice(data: &[u8], offset: usize, size: usize) -> Result<MachoSlice, String> {
    if offset.checked_add(28).is_none_or(|end| end > data.len()) || size < 28 {
        return Err(format!("Mach-O slice truncated at offset {offset}"));
    }

    let magic_le = read_u32(data, offset, false)?;
    let (big_endian, is_64) = match magic_le {
        MH_MAGIC_64 => (false, true),
        MH_CIGAM_64 => (true, true),
        MH_MAGIC => (false, false),
        MH_CIGAM => (true, false),
        other => {
            return Err(format!(
                "Unrecognized Mach-O magic 0x{other:08x} at offset {offset}"
            ));
        }
    };

    let hdr_size = if is_64 { 32usize } else { 28usize };
    let mut cmd_off = offset
        .checked_add(hdr_size)
        .ok_or_else(|| "Mach-O header offset overflow".to_owned())?;
    if cmd_off > data.len() {
        return Err("Mach-O header truncated".to_owned());
    }

    let cputype = read_u32(data, offset + 4, big_endian)?;
    let cpusubtype = read_u32(data, offset + 8, big_endian)?;
    let filetype = read_u32(data, offset + 12, big_endian)?;
    let ncmds = read_u32(data, offset + 16, big_endian)?;
    let sizeofcmds = read_u32(data, offset + 20, big_endian)? as usize;
    let flags = read_u32(data, offset + 24, big_endian)?;

    let arch = cpu_type_name(cputype);
    let mut platform_id: Option<u32> = None;
    let mut plat_name = "UNKNOWN".to_owned();
    let mut minos: Option<String> = None;
    let mut sdk: Option<String> = None;
    let mut cryptid: u32 = 0;
    let mut encrypted = false;
    let mut has_encryption_cmd = false;
    let mut dylibs: Vec<String> = Vec::new();
    let mut weak_dylibs: Vec<String> = Vec::new();
    let mut frameworks_set: BTreeSet<String> = BTreeSet::new();

    let slice_end = offset
        .checked_add(size)
        .ok_or_else(|| "Mach-O slice end overflow".to_owned())?
        .min(data.len());
    let cmd_end = cmd_off
        .checked_add(sizeofcmds)
        .unwrap_or(slice_end)
        .min(slice_end);

    for _ in 0..ncmds {
        if cmd_off.checked_add(8).is_none_or(|end| end > cmd_end) {
            break;
        }
        let cmd = read_u32(data, cmd_off, big_endian)?;
        let cmdsize = read_u32(data, cmd_off + 4, big_endian)? as usize;
        let Some(next_cmd_off) = cmd_off.checked_add(cmdsize) else {
            break;
        };
        if cmdsize < 8 || next_cmd_off > cmd_end {
            break;
        }

        if cmd == LC_BUILD_VERSION && cmdsize >= 24 {
            let p_id = read_u32(data, cmd_off + 8, big_endian)?;
            let p_minos = read_u32(data, cmd_off + 12, big_endian)?;
            let p_sdk = read_u32(data, cmd_off + 16, big_endian)?;
            platform_id = Some(p_id);
            plat_name = platform_name(p_id);
            minos = Some(decode_packed_version(p_minos));
            sdk = Some(decode_packed_version(p_sdk));
        } else if matches!(
            cmd,
            LC_VERSION_MIN_IPHONEOS
                | LC_VERSION_MIN_MACOSX
                | LC_VERSION_MIN_TVOS
                | LC_VERSION_MIN_WATCHOS
        ) && cmdsize >= 16
        {
            if platform_id.is_none() {
                let v_minos = read_u32(data, cmd_off + 8, big_endian)?;
                let v_sdk = read_u32(data, cmd_off + 12, big_endian)?;
                let pid = match cmd {
                    LC_VERSION_MIN_IPHONEOS => {
                        if arch == "x86_64" {
                            7
                        } else {
                            2
                        }
                    }
                    LC_VERSION_MIN_MACOSX => 1,
                    LC_VERSION_MIN_TVOS => {
                        if arch == "x86_64" {
                            8
                        } else {
                            3
                        }
                    }
                    LC_VERSION_MIN_WATCHOS => {
                        if arch == "x86_64" {
                            9
                        } else {
                            4
                        }
                    }
                    _ => 0,
                };
                platform_id = Some(pid);
                plat_name = platform_name(pid);
                minos = Some(decode_packed_version(v_minos));
                sdk = Some(decode_packed_version(v_sdk));
            }
        } else if is_dylib_load_cmd(cmd) && cmdsize >= 24 {
            let name_off = read_u32(data, cmd_off + 8, big_endian)? as usize;
            if name_off >= 8 && name_off < cmdsize {
                let raw_slice = &data[cmd_off + name_off..next_cmd_off];
                let nul_idx = raw_slice
                    .iter()
                    .position(|&b| b == 0)
                    .unwrap_or(raw_slice.len());
                let dylib_path = String::from_utf8_lossy(&raw_slice[..nul_idx]).into_owned();
                if cmd == LC_LOAD_WEAK_DYLIB {
                    weak_dylibs.push(dylib_path.clone());
                } else {
                    dylibs.push(dylib_path.clone());
                }
                if let Some(fw) = framework_name_from_dylib(&dylib_path) {
                    frameworks_set.insert(fw);
                }
            }
        } else if matches!(cmd, LC_ENCRYPTION_INFO_64 | LC_ENCRYPTION_INFO) && cmdsize >= 20 {
            let cid = read_u32(data, cmd_off + 16, big_endian)?;
            has_encryption_cmd = true;
            encrypted |= cid != 0;
            if cid != 0 {
                cryptid = cid;
            }
        }

        cmd_off = next_cmd_off;
    }

    Ok(MachoSlice {
        arch,
        cputype,
        cpusubtype,
        is_64bit: is_64,
        filetype: filetype_name(filetype),
        flags,
        platform_id,
        platform: plat_name,
        minos,
        sdk,
        has_encryption_info: has_encryption_cmd,
        cryptid,
        encrypted,
        dylibs,
        weak_dylibs,
        frameworks: frameworks_set.into_iter().collect(),
    })
}

pub fn parse_macho_file(path: &Path) -> Result<MachoInfo, String> {
    let data = fs::read(path)
        .map_err(|e| format!("Failed to read Mach-O file {}: {e}", path.display()))?;
    if data.len() < 8 {
        return Err(format!(
            "File too small to be a Mach-O binary: {}",
            path.display()
        ));
    }

    let magic_be = read_u32(&data, 0, true)?;
    let mut slices = Vec::new();
    let mut is_fat = false;

    if magic_be == FAT_MAGIC || magic_be == FAT_CIGAM {
        is_fat = true;
        let big_endian = magic_be == FAT_MAGIC;
        let nfat = read_u32(&data, 4, big_endian)? as usize;
        if nfat == 0 {
            return Err("FAT header declares zero architectures".to_owned());
        }
        let mut off = 8usize;
        for _ in 0..nfat {
            let Some(next_off) = off.checked_add(20) else {
                break;
            };
            if next_off > data.len() {
                break;
            }
            let s_off = read_u32(&data, off + 8, big_endian)? as usize;
            let s_size = read_u32(&data, off + 12, big_endian)? as usize;
            off = next_off;
            slices.push(parse_macho_slice(&data, s_off, s_size)?);
        }
    } else if magic_be == FAT_MAGIC_64 || magic_be == FAT_CIGAM_64 {
        is_fat = true;
        let big_endian = magic_be == FAT_MAGIC_64;
        let nfat = read_u32(&data, 4, big_endian)? as usize;
        if nfat == 0 {
            return Err("FAT64 header declares zero architectures".to_owned());
        }
        let mut off = 8usize;
        for _ in 0..nfat {
            let Some(next_off) = off.checked_add(32) else {
                break;
            };
            if next_off > data.len() {
                break;
            }
            let s_off = usize::try_from(read_u64(&data, off + 8, big_endian)?)
                .map_err(|_| "FAT_MAGIC_64 slice offset overflow".to_owned())?;
            let s_size = usize::try_from(read_u64(&data, off + 16, big_endian)?)
                .map_err(|_| "FAT_MAGIC_64 slice size overflow".to_owned())?;
            off = next_off;
            slices.push(parse_macho_slice(&data, s_off, s_size)?);
        }
    } else {
        slices.push(parse_macho_slice(&data, 0, data.len())?);
    }

    Ok(MachoInfo {
        is_fat,
        slice_count: slices.len(),
        slices,
    })
}

fn plist_string(dict: &plist::Dictionary, key: &str) -> String {
    match dict.get(key) {
        Some(plist::Value::String(s)) => s.clone(),
        Some(plist::Value::Integer(i)) => i.to_string(),
        Some(plist::Value::Real(f)) => f.to_string(),
        Some(plist::Value::Boolean(b)) => b.to_string(),
        _ => String::new(),
    }
}

/// Resolve `<BINARY_OR_APP>` to `(abs_target, abs_executable, plist_summary_or_none)`.
pub fn resolve_target_executable(
    target_path: &str,
) -> Result<(String, String, Option<PlistSummary>), String> {
    let abs_target = abspath(target_path);
    let target = Path::new(&abs_target);
    if target.is_dir() {
        let plist_path = target.join("Info.plist");
        if !plist_path.is_file() {
            return Err(format!(
                "Info.plist not found in bundle directory: {abs_target}"
            ));
        }
        let val = plist::Value::from_file(&plist_path)
            .map_err(|e| format!("Failed to parse Info.plist {}: {e}", plist_path.display()))?;
        let dict = val.as_dictionary().ok_or_else(|| {
            format!(
                "Info.plist root is not a dictionary: {}",
                plist_path.display()
            )
        })?;
        let exe_name = plist_string(dict, "CFBundleExecutable").trim().to_owned();
        if exe_name.is_empty() {
            return Err(format!(
                "CFBundleExecutable is missing or empty in {}",
                plist_path.display()
            ));
        }
        let exe_rel = Path::new(&exe_name);
        if exe_rel.is_absolute()
            || exe_name.contains('\0')
            || exe_rel
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err(format!(
                "Refusing unsafe CFBundleExecutable '{exe_name}' escaping {abs_target}"
            ));
        }
        let target_real = fs::canonicalize(target)
            .map_err(|e| format!("Failed canonicalizing bundle {abs_target}: {e}"))?;
        let exe_joined = target.join(exe_rel);
        let exe_real = fs::canonicalize(&exe_joined)
            .map_err(|_| format!("CFBundleExecutable not found: {}", exe_joined.display()))?;
        if !exe_real.starts_with(&target_real) || !exe_real.is_file() {
            return Err(format!(
                "Refusing CFBundleExecutable '{exe_name}' outside bundle {abs_target}"
            ));
        }
        let exe_path = exe_real.to_string_lossy().into_owned();
        let disp = plist_string(dict, "CFBundleDisplayName");
        let name = plist_string(dict, "CFBundleName");
        let display_name = if !disp.is_empty() {
            disp
        } else if !name.is_empty() {
            name
        } else {
            exe_name.clone()
        };
        let summary = PlistSummary {
            bundle_id: plist_string(dict, "CFBundleIdentifier"),
            display_name,
            executable: exe_name,
            version: plist_string(dict, "CFBundleVersion"),
            short_version: plist_string(dict, "CFBundleShortVersionString"),
        };
        return Ok((abs_target, exe_path, Some(summary)));
    }

    if target.is_file() {
        return Ok((abs_target.clone(), abs_target, None));
    }

    Err(format!("Target path does not exist: {abs_target}"))
}

/// Validate a Milestone 3 interpose shim dylib for guest `DYLD_INSERT_LIBRARIES`
/// injection. Strictly requires an unencrypted (`cryptid == 0`) arm64
/// `PLATFORM_IOSSIMULATOR` (7) `MH_DYLIB` (6) Mach-O slice.
#[must_use]
pub fn inspect_shim_dylib(shim_path: &str) -> Value {
    let abs_path = abspath_expanded(shim_path);
    let darling_path = to_darling_path(&abs_path);

    if !Path::new(&abs_path).is_file() {
        return json!({
            "ok": false,
            "schema": INSPECT_SHIM_SCHEMA,
            "path": abs_path,
            "darling_path": darling_path,
            "filetype": Value::Null,
            "arch": Value::Null,
            "arches": [],
            "platform": Value::Null,
            "platform_id": Value::Null,
            "platforms": [],
            "encrypted": false,
            "cryptid": 0,
            "is_dylib": false,
            "milestone3_ready": false,
            "macho": Value::Null,
            "errors": [format!("Shim dylib does not exist: {abs_path}")],
        });
    }

    let macho = match parse_macho_file(Path::new(&abs_path)) {
        Ok(m) => m,
        Err(exc) => {
            return json!({
                "ok": false,
                "schema": INSPECT_SHIM_SCHEMA,
                "path": abs_path,
                "darling_path": darling_path,
                "filetype": Value::Null,
                "arch": Value::Null,
                "arches": [],
                "platform": Value::Null,
                "platform_id": Value::Null,
                "platforms": [],
                "encrypted": false,
                "cryptid": 0,
                "is_dylib": false,
                "milestone3_ready": false,
                "macho": Value::Null,
                "errors": [format!("Failed to parse shim Mach-O: {exc}")],
            });
        }
    };

    let slices = &macho.slices;
    let any_encrypted = slices.iter().any(|s| s.encrypted);
    let filetypes_present: Vec<String> = slices
        .iter()
        .map(|s| s.filetype.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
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
    let has_dylib = slices.iter().any(|s| s.filetype == "MH_DYLIB");

    let valid_slices: Vec<&MachoSlice> = slices
        .iter()
        .filter(|s| {
            s.filetype == "MH_DYLIB"
                && s.arch == "arm64"
                && s.platform_id == Some(PLATFORM_IOSSIMULATOR)
                && !s.encrypted
        })
        .collect();

    let mut errors: Vec<String> = Vec::new();
    if any_encrypted {
        errors.push(
            "Refusing encrypted shim dylib (LC_ENCRYPTION_INFO_64 cryptid != 0): \
             Milestone 3 interpose shims must be unencrypted clean-room builds."
                .to_owned(),
        );
    }
    if !has_dylib {
        let found = if filetypes_present.is_empty() {
            "none".to_owned()
        } else {
            filetypes_present.join(", ")
        };
        errors.push(format!(
            "Refusing non-dylib Mach-O for --shim-dylib (expected MH_DYLIB=6; found filetypes: {found})."
        ));
    }
    if !platforms_present.iter().any(|p| p == "IOSSIMULATOR") {
        let found = if platforms_present.is_empty() {
            "none".to_owned()
        } else {
            platforms_present.join(", ")
        };
        errors.push(format!(
            "Refusing non-simulator shim dylib (expected PLATFORM_IOSSIMULATOR=7; found platforms: {found})."
        ));
    }
    if !arches_present.iter().any(|a| a == "arm64") {
        let found = if arches_present.is_empty() {
            "none".to_owned()
        } else {
            arches_present.join(", ")
        };
        errors.push(format!(
            "Refusing non-arm64 shim dylib (expected arm64; found arches: {found})."
        ));
    }
    if valid_slices.is_empty() && errors.is_empty() {
        errors.push(
            "No unencrypted arm64 PLATFORM_IOSSIMULATOR MH_DYLIB slice found.".to_owned(),
        );
    }

    let primary = valid_slices.first().copied().or_else(|| slices.first());
    let milestone3_ready = !valid_slices.is_empty() && !any_encrypted && errors.is_empty();

    json!({
        "ok": milestone3_ready,
        "schema": INSPECT_SHIM_SCHEMA,
        "path": abs_path,
        "darling_path": darling_path,
        "filetype": primary.map(|p| p.filetype.as_str()),
        "arch": primary.map(|p| p.arch.as_str()),
        "arches": arches_present,
        "platform": primary.map(|p| p.platform.as_str()),
        "platform_id": primary.and_then(|p| p.platform_id),
        "platforms": platforms_present,
        "encrypted": any_encrypted,
        "cryptid": primary.map_or(0, |p| p.cryptid),
        "is_dylib": has_dylib,
        "milestone3_ready": milestone3_ready,
        "macho": macho,
        "errors": errors,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TempDirGuard;

    fn pack_ver(maj: u32, minor: u32, patch: u32) -> u32 {
        ((maj & 0xFFFF) << 16) | ((minor & 0xFF) << 8) | (patch & 0xFF)
    }

    fn pad8(mut data: Vec<u8>) -> Vec<u8> {
        let rem = data.len() % 8;
        if rem != 0 {
            data.resize(data.len() + (8 - rem), 0);
        }
        data
    }

    fn mk_load_dylib(path: &str, cmd: u32) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(&24u32.to_le_bytes());
        body.extend_from_slice(&0u32.to_le_bytes());
        body.extend_from_slice(&pack_ver(1, 0, 0).to_le_bytes());
        body.extend_from_slice(&pack_ver(1, 0, 0).to_le_bytes());
        body.extend_from_slice(path.as_bytes());
        body.push(0);
        let total_len = pad8(vec![0; 8 + body.len()]).len() as u32;
        let mut out = Vec::new();
        out.extend_from_slice(&cmd.to_le_bytes());
        out.extend_from_slice(&total_len.to_le_bytes());
        out.extend_from_slice(&body);
        pad8(out)
    }

    pub fn build_test_macho(
        cputype: u32,
        filetype: u32,
        platform: u32,
        dylibs: &[&str],
        cryptid: u32,
    ) -> Vec<u8> {
        let mut cmds: Vec<Vec<u8>> = Vec::new();
        let mut bv = Vec::new();
        for w in [
            LC_BUILD_VERSION,
            24,
            platform,
            pack_ver(18, 0, 0),
            pack_ver(18, 2, 0),
            0,
        ] {
            bv.extend_from_slice(&w.to_le_bytes());
        }
        cmds.push(bv);
        for d in dylibs {
            cmds.push(mk_load_dylib(d, LC_LOAD_DYLIB));
        }
        let mut enc = Vec::new();
        for w in [LC_ENCRYPTION_INFO_64, 24, 0x4000, 0x1000, cryptid, 0] {
            enc.extend_from_slice(&w.to_le_bytes());
        }
        cmds.push(enc);
        let blob: Vec<u8> = cmds.iter().flatten().copied().collect();
        let mut hdr = Vec::new();
        for w in [
            MH_MAGIC_64,
            cputype,
            0,
            filetype,
            cmds.len() as u32,
            blob.len() as u32,
            0x200085,
            0,
        ] {
            hdr.extend_from_slice(&w.to_le_bytes());
        }
        hdr.extend_from_slice(&blob);
        hdr
    }

    #[test]
    fn parse_and_inspect_valid_and_invalid_shims() {
        let tmp = TempDirGuard::new("onix-macho-test-").expect("tempdir");
        let valid = tmp.path().join("ok.dylib");
        fs::write(
            &valid,
            build_test_macho(
                CPU_TYPE_ARM64,
                MH_DYLIB,
                PLATFORM_IOSSIMULATOR,
                &["/usr/lib/libSystem.B.dylib"],
                0,
            ),
        )
        .expect("write");
        let res = inspect_shim_dylib(&valid.to_string_lossy());
        assert_eq!(res["ok"], Value::Bool(true));
        assert_eq!(res["milestone3_ready"], Value::Bool(true));
        assert_eq!(res["filetype"], json!("MH_DYLIB"));
        assert_eq!(res["arch"], json!("arm64"));
        assert_eq!(res["platform"], json!("IOSSIMULATOR"));

        let enc = tmp.path().join("enc.dylib");
        fs::write(
            &enc,
            build_test_macho(
                CPU_TYPE_ARM64,
                MH_DYLIB,
                PLATFORM_IOSSIMULATOR,
                &["/usr/lib/libSystem.B.dylib"],
                1,
            ),
        )
        .expect("write");
        let bad = inspect_shim_dylib(&enc.to_string_lossy());
        assert_eq!(bad["ok"], Value::Bool(false));
        assert_eq!(bad["encrypted"], Value::Bool(true));
    }
}
