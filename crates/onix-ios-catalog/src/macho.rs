// SPDX-License-Identifier: Apache-2.0
//! Pure-Rust Mach-O parser/validator, arm64 simulator stub emitter, and plist helpers.

use crate::error::{CatalogError, DEFAULT_IOS_VERSION};
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

pub const MH_MAGIC: u32 = 0xFEED_FACE;
pub const MH_CIGAM: u32 = 0xCEFA_EDFE;
pub const MH_MAGIC_64: u32 = 0xFEED_FACF;
pub const MH_CIGAM_64: u32 = 0xCFFA_EDFE;
pub const FAT_MAGIC: u32 = 0xCAFE_BABE;
pub const FAT_CIGAM: u32 = 0xBEBA_FECA;
pub const FAT_MAGIC_64: u32 = 0xCAFE_BABF;
pub const FAT_CIGAM_64: u32 = 0xBFBA_FECA;

pub const LC_SEGMENT_64: u32 = 0x0000_0019;
pub const LC_ENCRYPTION_INFO: u32 = 0x0000_0021;
pub const LC_VERSION_MIN_MACOSX: u32 = 0x0000_0024;
pub const LC_VERSION_MIN_IPHONEOS: u32 = 0x0000_0025;
pub const LC_VERSION_MIN_TVOS: u32 = 0x0000_002F;
pub const LC_VERSION_MIN_WATCHOS: u32 = 0x0000_0030;
pub const LC_ENCRYPTION_INFO_64: u32 = 0x0000_002C;
pub const LC_BUILD_VERSION: u32 = 0x0000_0032;

pub const CPU_TYPE_ARM64: u32 = 0x0100_000C;
pub const MH_EXECUTE: u32 = 2;
pub const PLATFORM_IOSSIMULATOR: u32 = 7;

pub fn platform_name(platform_id: u32) -> String {
    match platform_id {
        1 => "MACOS".to_string(),
        2 => "IOS".to_string(),
        3 => "TVOS".to_string(),
        4 => "WATCHOS".to_string(),
        5 => "BRIDGEOS".to_string(),
        6 => "MACCATALYST".to_string(),
        7 => "IOSSIMULATOR".to_string(),
        8 => "TVOSSIMULATOR".to_string(),
        9 => "WATCHOSSIMULATOR".to_string(),
        10 => "DRIVERKIT".to_string(),
        11 => "VISIONOS".to_string(),
        12 => "VISIONOSSIMULATOR".to_string(),
        other => format!("UNKNOWN_{other}"),
    }
}

pub fn cpu_type_name(cputype: u32) -> String {
    match cputype {
        0x0100_000C => "arm64".to_string(),
        0x0200_000C => "arm64_32".to_string(),
        0x0100_0007 => "x86_64".to_string(),
        0x0000_000C => "arm".to_string(),
        0x0000_0007 => "i386".to_string(),
        other => format!("0x{other:08x}"),
    }
}

fn read_u32(data: &[u8], offset: usize, little: bool) -> Result<u32, String> {
    let end = offset
        .checked_add(4)
        .ok_or_else(|| format!("Mach-O offset overflow at {offset}"))?;
    let bytes: [u8; 4] = data
        .get(offset..end)
        .ok_or_else(|| format!("Mach-O slice truncated at offset {offset}"))?
        .try_into()
        .map_err(|_| format!("Mach-O slice truncated at offset {offset}"))?;
    Ok(if little {
        u32::from_le_bytes(bytes)
    } else {
        u32::from_be_bytes(bytes)
    })
}

fn read_u64(data: &[u8], offset: usize, little: bool) -> Result<u64, String> {
    let end = offset
        .checked_add(8)
        .ok_or_else(|| format!("Mach-O fat offset overflow at {offset}"))?;
    let bytes: [u8; 8] = data
        .get(offset..end)
        .ok_or_else(|| format!("Mach-O fat header truncated at offset {offset}"))?
        .try_into()
        .map_err(|_| format!("Mach-O fat header truncated at offset {offset}"))?;
    Ok(if little {
        u64::from_le_bytes(bytes)
    } else {
        u64::from_be_bytes(bytes)
    })
}

#[derive(Debug, Clone)]
pub struct MachoSlice {
    pub arch: String,
    pub is_64bit: bool,
    pub platform_id: Option<u32>,
    pub platform: String,
    pub has_encryption_info: bool,
    pub cryptid: u32,
    pub encrypted: bool,
}

impl MachoSlice {
    pub fn to_json(&self) -> Value {
        json!({
            "arch": self.arch,
            "is_64bit": self.is_64bit,
            "platform_id": self.platform_id,
            "platform": self.platform,
            "has_encryption_info": self.has_encryption_info,
            "cryptid": self.cryptid,
            "encrypted": self.encrypted,
        })
    }
}

#[derive(Debug, Clone)]
pub struct MachoInfo {
    pub path: String,
    pub is_fat: bool,
    pub slices: Vec<MachoSlice>,
}

impl MachoInfo {
    pub fn to_json(&self) -> Value {
        json!({
            "path": self.path,
            "is_fat": self.is_fat,
            "slices": self.slices.iter().map(MachoSlice::to_json).collect::<Vec<_>>(),
        })
    }
}

pub fn parse_macho_slice(data: &[u8], offset: usize, size: usize) -> Result<MachoSlice, String> {
    if offset.checked_add(28).is_none_or(|end| end > data.len()) || size < 28 {
        return Err(format!("Mach-O slice truncated at offset {offset}"));
    }

    let magic_le = read_u32(data, offset, true)?;
    let (little, is_64) = match magic_le {
        MH_MAGIC_64 => (true, true),
        MH_CIGAM_64 => (false, true),
        MH_MAGIC => (true, false),
        MH_CIGAM => (false, false),
        other => {
            return Err(format!(
                "Unrecognized Mach-O magic 0x{other:08x} at offset {offset}"
            ));
        }
    };

    let hdr_size = if is_64 { 32usize } else { 28usize };
    let mut cmd_off = offset
        .checked_add(hdr_size)
        .ok_or_else(|| format!("Mach-O header offset overflow at {offset}"))?;
    if cmd_off > data.len() {
        return Err("Mach-O header truncated".to_string());
    }

    let cputype = read_u32(data, offset + 4, little)?;
    let ncmds = read_u32(data, offset + 16, little)?;
    let sizeofcmds = read_u32(data, offset + 20, little)? as usize;

    let arch = cpu_type_name(cputype);
    let mut platform_id: Option<u32> = None;
    let mut plat_name = "UNKNOWN".to_string();
    let mut cryptid: u32 = 0;
    let mut encrypted = false;
    let mut has_encryption_cmd = false;

    let slice_end = offset
        .checked_add(size)
        .ok_or_else(|| format!("Mach-O slice end overflow at offset {offset}"))?
        .min(data.len());
    let cmd_end = cmd_off
        .checked_add(sizeofcmds)
        .unwrap_or(slice_end)
        .min(slice_end);

    for _ in 0..ncmds {
        if cmd_off.checked_add(8).is_none_or(|e| e > cmd_end) {
            break;
        }
        let cmd = read_u32(data, cmd_off, little)?;
        let cmdsize = read_u32(data, cmd_off + 4, little)? as usize;
        let Some(next_cmd_off) = cmd_off.checked_add(cmdsize) else {
            break;
        };
        if cmdsize < 8 || next_cmd_off > cmd_end {
            break;
        }

        if cmd == LC_BUILD_VERSION && cmdsize >= 24 {
            let p_id = read_u32(data, cmd_off + 8, little)?;
            platform_id = Some(p_id);
            plat_name = platform_name(p_id);
        } else if matches!(
            cmd,
            LC_VERSION_MIN_IPHONEOS
                | LC_VERSION_MIN_MACOSX
                | LC_VERSION_MIN_TVOS
                | LC_VERSION_MIN_WATCHOS
        ) && cmdsize >= 16
        {
            if platform_id.is_none() {
                let inferred = match cmd {
                    LC_VERSION_MIN_IPHONEOS => {
                        if arch == "x86_64" {
                            PLATFORM_IOSSIMULATOR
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
                platform_id = Some(inferred);
                plat_name = platform_name(inferred);
            }
        } else if matches!(cmd, LC_ENCRYPTION_INFO_64 | LC_ENCRYPTION_INFO) && cmdsize >= 20 {
            let cid = read_u32(data, cmd_off + 16, little)?;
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
        is_64bit: is_64,
        platform_id,
        platform: plat_name,
        has_encryption_info: has_encryption_cmd,
        cryptid,
        encrypted,
    })
}

pub fn parse_macho_file(path: &Path) -> Result<MachoInfo, String> {
    let data = fs::read(path).map_err(|e| format!("Failed to read '{}': {e}", path.display()))?;
    if data.len() < 8 {
        return Err(format!("File too small to be a Mach-O binary: {}", path.display()));
    }

    let magic_be = read_u32(&data, 0, false)?;
    let mut slices: Vec<MachoSlice> = Vec::new();
    let mut is_fat = false;

    if magic_be == FAT_MAGIC || magic_be == FAT_CIGAM {
        is_fat = true;
        let little = magic_be == FAT_CIGAM;
        let nfat = read_u32(&data, 4, little)?;
        let mut off = 8usize;
        for _ in 0..nfat {
            let Some(next_off) = off.checked_add(20) else {
                break;
            };
            if next_off > data.len() {
                break;
            }
            let slice_off = read_u32(&data, off + 8, little)? as usize;
            let slice_size = read_u32(&data, off + 12, little)? as usize;
            off = next_off;
            slices.push(parse_macho_slice(&data, slice_off, slice_size)?);
        }
    } else if magic_be == FAT_MAGIC_64 || magic_be == FAT_CIGAM_64 {
        is_fat = true;
        let little = magic_be == FAT_CIGAM_64;
        let nfat = read_u32(&data, 4, little)?;
        let mut off = 8usize;
        for _ in 0..nfat {
            let Some(next_off) = off.checked_add(32) else {
                break;
            };
            if next_off > data.len() {
                break;
            }
            let slice_off = usize::try_from(read_u64(&data, off + 8, little)?)
                .map_err(|_| "FAT64 slice offset overflow".to_string())?;
            let slice_size = usize::try_from(read_u64(&data, off + 16, little)?)
                .map_err(|_| "FAT64 slice size overflow".to_string())?;
            off = next_off;
            slices.push(parse_macho_slice(&data, slice_off, slice_size)?);
        }
    } else {
        slices.push(parse_macho_slice(&data, 0, data.len())?);
    }

    if slices.is_empty() {
        return Err(format!("No Mach-O slices found in {}", path.display()));
    }

    Ok(MachoInfo {
        path: path.to_string_lossy().into_owned(),
        is_fat,
        slices,
    })
}

/// Encode `'MAJOR.MINOR[.PATCH]'` as Mach-O `uint32` (`XXXX.YY.ZZ`).
pub fn encode_macho_version(version_str: &str) -> u32 {
    let src = if version_str.trim().is_empty() {
        DEFAULT_IOS_VERSION
    } else {
        version_str
    };
    let mut nums: Vec<u32> = Vec::new();
    let mut cur = String::new();
    for ch in src.chars() {
        if ch.is_ascii_digit() {
            cur.push(ch);
        } else if !cur.is_empty() {
            if let Ok(n) = cur.parse::<u32>() {
                nums.push(n);
            }
            cur.clear();
        }
    }
    if !cur.is_empty()
        && let Ok(n) = cur.parse::<u32>()
    {
        nums.push(n);
    }
    let major = nums.first().copied().unwrap_or(17);
    let minor = nums.get(1).copied().unwrap_or(0);
    let patch = nums.get(2).copied().unwrap_or(0);
    ((major & 0xFFFF) << 16) | ((minor & 0xFF) << 8) | (patch & 0xFF)
}

/// Construct a valid 64-bit arm64 `PLATFORM_IOSSIMULATOR` unencrypted Mach-O executable stub.
pub fn build_macho_arm64_simulator_stub(ios_version: &str) -> Vec<u8> {
    let ver = encode_macho_version(ios_version);
    let mut cmds: Vec<u8> = Vec::with_capacity(192);

    // LC_SEGMENT_64 __PAGEZERO (72 bytes)
    cmds.extend_from_slice(&LC_SEGMENT_64.to_le_bytes());
    cmds.extend_from_slice(&72u32.to_le_bytes());
    let mut pz_name = [0u8; 16];
    pz_name[..10].copy_from_slice(b"__PAGEZERO");
    cmds.extend_from_slice(&pz_name);
    cmds.extend_from_slice(&0u64.to_le_bytes()); // vmaddr
    cmds.extend_from_slice(&0x1_0000_0000u64.to_le_bytes()); // vmsize
    cmds.extend_from_slice(&0u64.to_le_bytes()); // fileoff
    cmds.extend_from_slice(&0u64.to_le_bytes()); // filesize
    cmds.extend_from_slice(&0u32.to_le_bytes()); // maxprot
    cmds.extend_from_slice(&0u32.to_le_bytes()); // initprot
    cmds.extend_from_slice(&0u32.to_le_bytes()); // nsects
    cmds.extend_from_slice(&0u32.to_le_bytes()); // flags

    // LC_SEGMENT_64 __TEXT (72 bytes)
    cmds.extend_from_slice(&LC_SEGMENT_64.to_le_bytes());
    cmds.extend_from_slice(&72u32.to_le_bytes());
    let mut text_name = [0u8; 16];
    text_name[..6].copy_from_slice(b"__TEXT");
    cmds.extend_from_slice(&text_name);
    cmds.extend_from_slice(&0x1_0000_0000u64.to_le_bytes()); // vmaddr
    cmds.extend_from_slice(&0x4000u64.to_le_bytes()); // vmsize
    cmds.extend_from_slice(&0u64.to_le_bytes()); // fileoff
    cmds.extend_from_slice(&0x4000u64.to_le_bytes()); // filesize
    cmds.extend_from_slice(&5u32.to_le_bytes()); // maxprot (R|X)
    cmds.extend_from_slice(&5u32.to_le_bytes()); // initprot (R|X)
    cmds.extend_from_slice(&0u32.to_le_bytes()); // nsects
    cmds.extend_from_slice(&0u32.to_le_bytes()); // flags

    // LC_BUILD_VERSION: PLATFORM_IOSSIMULATOR = 7 (24 bytes)
    cmds.extend_from_slice(&LC_BUILD_VERSION.to_le_bytes());
    cmds.extend_from_slice(&24u32.to_le_bytes());
    cmds.extend_from_slice(&PLATFORM_IOSSIMULATOR.to_le_bytes());
    cmds.extend_from_slice(&ver.to_le_bytes());
    cmds.extend_from_slice(&ver.to_le_bytes());
    cmds.extend_from_slice(&0u32.to_le_bytes());

    // LC_ENCRYPTION_INFO_64: cryptid = 0 (24 bytes)
    cmds.extend_from_slice(&LC_ENCRYPTION_INFO_64.to_le_bytes());
    cmds.extend_from_slice(&24u32.to_le_bytes());
    cmds.extend_from_slice(&0x4000u32.to_le_bytes());
    cmds.extend_from_slice(&0x1000u32.to_le_bytes());
    cmds.extend_from_slice(&0u32.to_le_bytes());
    cmds.extend_from_slice(&0u32.to_le_bytes());

    let mut out: Vec<u8> = Vec::with_capacity(32 + cmds.len());
    out.extend_from_slice(&MH_MAGIC_64.to_le_bytes());
    out.extend_from_slice(&CPU_TYPE_ARM64.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // cpusubtype
    out.extend_from_slice(&MH_EXECUTE.to_le_bytes());
    out.extend_from_slice(&4u32.to_le_bytes()); // ncmds
    out.extend_from_slice(&(cmds.len() as u32).to_le_bytes());
    out.extend_from_slice(&0x0020_0085u32.to_le_bytes()); // MH_NOUNDEFS|MH_DYLDLINK|MH_TWOLEVEL|MH_PIE
    out.extend_from_slice(&0u32.to_le_bytes()); // reserved
    out.extend_from_slice(&cmds);
    out
}

// ---------- Plist Helpers ----------

pub fn read_plist_dict(path: &Path) -> Result<plist::Dictionary, CatalogError> {
    let val = plist::Value::from_file(path).map_err(|e| {
        CatalogError::new(
            format!("Failed to parse Info.plist '{}': {e}", path.display()),
            1,
        )
    })?;
    val.into_dictionary().ok_or_else(|| {
        CatalogError::new(
            format!("Plist root is not a dictionary in '{}'", path.display()),
            1,
        )
    })
}

pub fn write_plist_dict(
    path: &Path,
    dict: &plist::Dictionary,
    binary: bool,
) -> Result<(), CatalogError> {
    // Re-insert keys in sorted order to mirror `plistlib.dump(..., sort_keys=True)`
    let mut keys: Vec<String> = dict.keys().cloned().collect();
    keys.sort();
    let mut sorted = plist::Dictionary::new();
    for k in keys {
        if let Some(v) = dict.get(&k) {
            sorted.insert(k, v.clone());
        }
    }
    let val = plist::Value::Dictionary(sorted);
    let res = if binary {
        plist::to_file_binary(path, &val)
    } else {
        plist::to_file_xml(path, &val)
    };
    res.map_err(|e| {
        CatalogError::new(format!("Failed to write plist '{}': {e}", path.display()), 1)
    })
}

pub fn plist_str(dict: &plist::Dictionary, key: &str) -> String {
    match dict.get(key) {
        Some(plist::Value::String(s)) => s.clone(),
        Some(plist::Value::Integer(n)) => n
            .as_signed()
            .map(|v| v.to_string())
            .or_else(|| n.as_unsigned().map(|v| v.to_string()))
            .unwrap_or_default(),
        Some(plist::Value::Real(r)) => r.to_string(),
        Some(plist::Value::Boolean(b)) => b.to_string(),
        _ => String::new(),
    }
}

pub fn plist_value_to_json(val: &plist::Value) -> Value {
    match val {
        plist::Value::Array(arr) => Value::Array(arr.iter().map(plist_value_to_json).collect()),
        plist::Value::Dictionary(dict) => {
            let mut map = Map::new();
            let mut keys: Vec<&String> = dict.keys().collect();
            keys.sort();
            for k in keys {
                if let Some(v) = dict.get(k) {
                    map.insert(k.clone(), plist_value_to_json(v));
                }
            }
            Value::Object(map)
        }
        plist::Value::Boolean(b) => Value::Bool(*b),
        plist::Value::Data(bytes) => Value::String(format!("<{} bytes>", bytes.len())),
        plist::Value::Date(d) => Value::String(d.to_xml_format()),
        plist::Value::Real(r) => serde_json::Number::from_f64(*r)
            .map(Value::Number)
            .unwrap_or(Value::Null),
        plist::Value::Integer(i) => {
            if let Some(s) = i.as_signed() {
                json!(s)
            } else if let Some(u) = i.as_unsigned() {
                json!(u)
            } else {
                Value::Null
            }
        }
        plist::Value::String(s) => Value::String(s.clone()),
        plist::Value::Uid(u) => json!(u.get()),
        _ => Value::Null,
    }
}

// ---------- App Bundle Validation ----------

pub fn validate_simulator_app_bundle(app_dir: &Path) -> Result<Value, CatalogError> {
    let plist_path = app_dir.join("Info.plist");
    if !plist_path.is_file() {
        return Err(CatalogError::new(
            format!("App bundle missing Info.plist: {}", app_dir.display()),
            1,
        ));
    }

    let plist_dict = read_plist_dict(&plist_path).map_err(|e| {
        CatalogError::new(
            format!(
                "Failed to parse Info.plist in {}: {}",
                app_dir.display(),
                e.message
            ),
            1,
        )
    })?;

    let bundle_id = plist_str(&plist_dict, "CFBundleIdentifier");
    let executable = plist_str(&plist_dict, "CFBundleExecutable");
    let bundle_name = {
        let disp = plist_str(&plist_dict, "CFBundleDisplayName");
        if !disp.is_empty() {
            disp
        } else {
            let nm = plist_str(&plist_dict, "CFBundleName");
            if !nm.is_empty() {
                nm
            } else {
                app_dir
                    .file_name()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default()
            }
        }
    };
    let bundle_version = {
        let short = plist_str(&plist_dict, "CFBundleShortVersionString");
        if !short.is_empty() {
            short
        } else {
            plist_str(&plist_dict, "CFBundleVersion")
        }
    };

    if executable.is_empty() {
        return Err(CatalogError::new(
            format!("Info.plist missing CFBundleExecutable in {}", app_dir.display()),
            1,
        ));
    }

    let exec_rel = Path::new(&executable);
    if exec_rel.is_absolute()
        || executable.contains('\0')
        || exec_rel
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(CatalogError::new(
            format!(
                "Refusing unsafe CFBundleExecutable '{executable}' escaping {}",
                app_dir.display()
            ),
            1,
        ));
    }

    let exec_path = app_dir.join(exec_rel);
    let app_real = fs::canonicalize(app_dir).map_err(|e| {
        CatalogError::new(
            format!("Failed to canonicalize app bundle '{}': {e}", app_dir.display()),
            1,
        )
    })?;
    let exec_real = fs::canonicalize(&exec_path).map_err(|_| {
        CatalogError::new(
            format!(
                "Executable '{executable}' not found inside {}",
                app_dir.display()
            ),
            1,
        )
    })?;
    if !exec_real.starts_with(&app_real) || !exec_real.is_file() {
        return Err(CatalogError::new(
            format!(
                "Refusing CFBundleExecutable '{executable}' outside app bundle {}",
                app_dir.display()
            ),
            1,
        ));
    }

    let macho = parse_macho_file(&exec_path).map_err(|msg| {
        CatalogError::new(
            format!("Invalid Mach-O executable '{}': {msg}", exec_path.display()),
            1,
        )
    })?;

    let encrypted_slices: Vec<&MachoSlice> = macho.slices.iter().filter(|s| s.encrypted).collect();
    let sim_slices: Vec<&MachoSlice> = macho
        .slices
        .iter()
        .filter(|s| s.platform_id == Some(PLATFORM_IOSSIMULATOR))
        .collect();
    let valid_sim_slices: Vec<&MachoSlice> =
        sim_slices.iter().copied().filter(|s| !s.encrypted).collect();

    if !encrypted_slices.is_empty() && valid_sim_slices.is_empty() {
        let cids: Vec<u32> = encrypted_slices
            .iter()
            .map(|s| s.cryptid)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        return Err(CatalogError::with_details(
            format!(
                "Refusing FairPlay-encrypted binary (LC_ENCRYPTION_INFO cryptid={cids:?}): \
                 only unencrypted simulator binaries (cryptid == 0) are supported."
            ),
            1,
            json!({"macho": macho.to_json(), "bundle_id": bundle_id}),
        ));
    }

    if sim_slices.is_empty() {
        let platforms: Vec<String> = macho
            .slices
            .iter()
            .map(|s| s.platform.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        return Err(CatalogError::with_details(
            format!(
                "Refusing device-only / non-simulator binary (no PLATFORM_IOSSIMULATOR=7 slice found; \
                 platforms: {}).",
                platforms.join(", ")
            ),
            1,
            json!({"macho": macho.to_json(), "bundle_id": bundle_id}),
        ));
    }

    if sim_slices.iter().any(|s| s.encrypted) {
        return Err(CatalogError::with_details(
            "Refusing FairPlay-encrypted simulator slice (cryptid != 0).",
            1,
            json!({"macho": macho.to_json(), "bundle_id": bundle_id}),
        ));
    }

    let arches: Vec<String> = valid_sim_slices.iter().map(|s| s.arch.clone()).collect();
    let slices_json: Vec<Value> = macho.slices.iter().map(MachoSlice::to_json).collect();

    Ok(json!({
        "app_bundle": app_dir.to_string_lossy(),
        "bundle_id": bundle_id,
        "bundle_name": bundle_name,
        "bundle_version": bundle_version,
        "executable": executable,
        "executable_path": exec_path.to_string_lossy(),
        "platform": "IOSSIMULATOR",
        "cryptid": 0,
        "arches": arches,
        "slices": slices_json,
    }))
}

pub fn validate_arm64_simulator_bundle(app_dir: &Path) -> Result<Value, CatalogError> {
    let mut validation = validate_simulator_app_bundle(app_dir)?;
    let arches: Vec<String> = validation["arches"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();

    if !arches.iter().any(|a| a == "arm64") {
        return Err(CatalogError::with_details(
            format!(
                "Refusing non-arm64 simulator binary in '{}': expected CPU_TYPE_ARM64 (arm64), found arches {arches:?}.",
                app_dir.display()
            ),
            1,
            json!({"validation": validation}),
        ));
    }

    if let Some(obj) = validation.as_object_mut() {
        obj.insert("cpu_type_arm64".to_string(), Value::Bool(true));
        obj.insert("platform_id".to_string(), json!(PLATFORM_IOSSIMULATOR));
    }
    Ok(validation)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::TempDir;

    #[test]
    fn test_encode_macho_version() {
        assert_eq!(encode_macho_version("17.0"), 0x0011_0000);
        assert_eq!(encode_macho_version("17.4.1"), 0x0011_0401);
        assert_eq!(encode_macho_version(""), 0x0011_0000);
    }

    #[test]
    fn test_stub_roundtrip_validation() {
        let tmp = TempDir::new("onix-macho-test-").expect("tmp");
        let app_dir = tmp.path().join("Stub.app");
        fs::create_dir_all(&app_dir).expect("mkdir");
        let stub = build_macho_arm64_simulator_stub("17.0");
        fs::write(app_dir.join("Stub"), &stub).expect("write stub");

        let mut dict = plist::Dictionary::new();
        dict.insert(
            "CFBundleIdentifier".to_string(),
            plist::Value::String("dev.onixos.stub".to_string()),
        );
        dict.insert(
            "CFBundleExecutable".to_string(),
            plist::Value::String("Stub".to_string()),
        );
        write_plist_dict(&app_dir.join("Info.plist"), &dict, false).expect("write plist");

        let val = validate_arm64_simulator_bundle(&app_dir).expect("validate");
        assert_eq!(val["platform"], "IOSSIMULATOR");
        assert_eq!(val["platform_id"], 7);
        assert_eq!(val["cryptid"], 0);
        assert_eq!(val["cpu_type_arm64"], true);
        assert_eq!(val["arches"], json!(["arm64"]));
    }

    fn make_test_macho(cpu: u32, platform_id: u32, cryptid: u32) -> Vec<u8> {
        let mut cmds = Vec::new();
        cmds.extend_from_slice(&LC_BUILD_VERSION.to_le_bytes());
        cmds.extend_from_slice(&24u32.to_le_bytes());
        cmds.extend_from_slice(&platform_id.to_le_bytes());
        cmds.extend_from_slice(&0x0011_0000u32.to_le_bytes());
        cmds.extend_from_slice(&0x0011_0000u32.to_le_bytes());
        cmds.extend_from_slice(&0u32.to_le_bytes());

        cmds.extend_from_slice(&LC_ENCRYPTION_INFO_64.to_le_bytes());
        cmds.extend_from_slice(&24u32.to_le_bytes());
        cmds.extend_from_slice(&0x4000u32.to_le_bytes());
        cmds.extend_from_slice(&0x1000u32.to_le_bytes());
        cmds.extend_from_slice(&cryptid.to_le_bytes());
        cmds.extend_from_slice(&0u32.to_le_bytes());

        let mut out = Vec::new();
        out.extend_from_slice(&MH_MAGIC_64.to_le_bytes());
        out.extend_from_slice(&cpu.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&MH_EXECUTE.to_le_bytes());
        out.extend_from_slice(&2u32.to_le_bytes());
        out.extend_from_slice(&(cmds.len() as u32).to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&cmds);
        out
    }

    #[test]
    fn test_reject_encrypted_device_and_x86_64() {
        let tmp = TempDir::new("onix-macho-neg-").expect("tmp");
        let write_bundle = |name: &str, bytes: &[u8]| {
            let app = tmp.path().join(format!("{name}.app"));
            fs::create_dir_all(&app).expect("mkdir");
            fs::write(app.join(name), bytes).expect("write exec");
            let mut d = plist::Dictionary::new();
            d.insert(
                "CFBundleIdentifier".to_string(),
                plist::Value::String(format!("dev.onixos.{name}")),
            );
            d.insert(
                "CFBundleExecutable".to_string(),
                plist::Value::String(name.to_string()),
            );
            write_plist_dict(&app.join("Info.plist"), &d, false).expect("plist");
            app
        };

        let enc_app = write_bundle("Enc", &make_test_macho(CPU_TYPE_ARM64, 7, 1));
        let err = validate_simulator_app_bundle(&enc_app).expect_err("must reject encrypted");
        assert!(err.message.to_ascii_lowercase().contains("encrypted"));

        let dev_app = write_bundle("Dev", &make_test_macho(CPU_TYPE_ARM64, 2, 0));
        let err = validate_simulator_app_bundle(&dev_app).expect_err("must reject device");
        assert!(err.message.to_ascii_lowercase().contains("simulator"));

        let x86_app = write_bundle("X86", &make_test_macho(0x0100_0007, 7, 0));
        let err = validate_arm64_simulator_bundle(&x86_app).expect_err("must reject x86_64");
        assert!(err.message.to_ascii_lowercase().contains("arm64"));
    }

    #[test]
    fn test_duplicate_encryption_info_and_bundle_exec_escape() {
        // Second LC_ENCRYPTION_INFO_64 with cryptid=0 must NOT clear encrypted=true from first!
        let mut cmds = Vec::new();
        cmds.extend_from_slice(&LC_BUILD_VERSION.to_le_bytes());
        cmds.extend_from_slice(&24u32.to_le_bytes());
        cmds.extend_from_slice(&PLATFORM_IOSSIMULATOR.to_le_bytes());
        cmds.extend_from_slice(&0x0011_0000u32.to_le_bytes());
        cmds.extend_from_slice(&0x0011_0000u32.to_le_bytes());
        cmds.extend_from_slice(&0u32.to_le_bytes());
        for cid in [1u32, 0u32] {
            cmds.extend_from_slice(&LC_ENCRYPTION_INFO_64.to_le_bytes());
            cmds.extend_from_slice(&24u32.to_le_bytes());
            cmds.extend_from_slice(&0x4000u32.to_le_bytes());
            cmds.extend_from_slice(&0x1000u32.to_le_bytes());
            cmds.extend_from_slice(&cid.to_le_bytes());
            cmds.extend_from_slice(&0u32.to_le_bytes());
        }
        let mut macho = Vec::new();
        macho.extend_from_slice(&MH_MAGIC_64.to_le_bytes());
        macho.extend_from_slice(&CPU_TYPE_ARM64.to_le_bytes());
        macho.extend_from_slice(&0u32.to_le_bytes());
        macho.extend_from_slice(&MH_EXECUTE.to_le_bytes());
        macho.extend_from_slice(&3u32.to_le_bytes());
        macho.extend_from_slice(&(cmds.len() as u32).to_le_bytes());
        macho.extend_from_slice(&0u32.to_le_bytes());
        macho.extend_from_slice(&0u32.to_le_bytes());
        macho.extend_from_slice(&cmds);

        let sl = parse_macho_slice(&macho, 0, macho.len()).expect("parse");
        assert!(sl.encrypted);
        assert_eq!(sl.cryptid, 1);

        // CFBundleExecutable escaping app_dir via `..` must be rejected.
        let tmp = TempDir::new("onix-macho-esc-").expect("tmp");
        let outside = tmp.path().join("outside_stub");
        fs::write(&outside, build_macho_arm64_simulator_stub("17.0")).expect("write");
        let app = tmp.path().join("Escape.app");
        fs::create_dir_all(&app).expect("mkdir");
        let mut d = plist::Dictionary::new();
        d.insert(
            "CFBundleIdentifier".to_string(),
            plist::Value::String("dev.onixos.escape".to_string()),
        );
        d.insert(
            "CFBundleExecutable".to_string(),
            plist::Value::String("../outside_stub".to_string()),
        );
        write_plist_dict(&app.join("Info.plist"), &d, false).expect("plist");
        assert!(validate_simulator_app_bundle(&app).is_err());
    }
}
