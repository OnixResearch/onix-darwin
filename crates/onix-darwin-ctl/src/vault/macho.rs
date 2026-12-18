// SPDX-License-Identifier: Apache-2.0

//! Pure-Rust Mach-O (thin 32/64-bit & FAT/FAT64) and IPA ZIP + Info.plist
//! inspector (zero FairPlay decryption or DRM bypass).

use std::fs::File;
use std::io::{Cursor, Read};
use std::path::Path;

use serde_json::{Value, json};
use zip::ZipArchive;

// Mach-O constants (from <mach-o/loader.h> and <mach-o/fat.h>)
pub const FAT_MAGIC: u32 = 0xCAFE_BABE;
pub const FAT_CIGAM: u32 = 0xBEBA_FECA;
pub const FAT_MAGIC_64: u32 = 0xCAFE_BABF;
pub const FAT_CIGAM_64: u32 = 0xBFBA_FECA;

pub const MH_MAGIC: u32 = 0xFEED_FACE;
pub const MH_CIGAM: u32 = 0xCEFA_EDFE;
pub const MH_MAGIC_64: u32 = 0xFEED_FACF;
pub const MH_CIGAM_64: u32 = 0xCFFA_EDFE;

pub const CPU_ARCH_ABI64: i32 = 0x0100_0000;
pub const CPU_ARCH_ABI64_32: i32 = 0x0200_0000;
pub const CPU_TYPE_X86: i32 = 7;
pub const CPU_TYPE_X86_64: i32 = CPU_TYPE_X86 | CPU_ARCH_ABI64;
pub const CPU_TYPE_ARM: i32 = 12;
pub const CPU_TYPE_ARM64: i32 = CPU_TYPE_ARM | CPU_ARCH_ABI64;
pub const CPU_TYPE_ARM64_32: i32 = CPU_TYPE_ARM | CPU_ARCH_ABI64_32;
pub const CPU_SUBTYPE_MASK: i32 = 0x00FF_FFFF;
pub const CPU_SUBTYPE_ARM64E: i32 = 2;

pub const LC_ENCRYPTION_INFO: u32 = 0x21;
pub const LC_VERSION_MIN_MACOSX: u32 = 0x24;
pub const LC_VERSION_MIN_IPHONEOS: u32 = 0x25;
pub const LC_ENCRYPTION_INFO_64: u32 = 0x2C;
pub const LC_VERSION_MIN_TVOS: u32 = 0x2F;
pub const LC_VERSION_MIN_WATCHOS: u32 = 0x30;
pub const LC_BUILD_VERSION: u32 = 0x32;

const MAX_IPA_ENTRY_BYTES: u64 = 64 * 1024 * 1024;

fn read_zip_entry_capped<R: Read>(
    reader: R,
    max_bytes: u64,
    label: &str,
) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    reader
        .take(max_bytes + 1)
        .read_to_end(&mut out)
        .map_err(|e| format!("Failed reading {label}: {e}"))?;
    if (out.len() as u64) > max_bytes {
        return Err(format!(
            "{label} exceeds maximum allowed size ({max_bytes} bytes)"
        ));
    }
    Ok(out)
}

#[must_use]
pub fn platform_name(plat_id: u32) -> String {
    match plat_id {
        1 => "macos".to_string(),
        2 => "ios".to_string(),
        3 => "tvos".to_string(),
        4 => "watchos".to_string(),
        5 => "bridgeos".to_string(),
        6 => "mac_catalyst".to_string(),
        7 => "ios_simulator".to_string(),
        8 => "tvos_simulator".to_string(),
        9 => "watchos_simulator".to_string(),
        10 => "driverkit".to_string(),
        11 => "visionos".to_string(),
        12 => "visionos_simulator".to_string(),
        other => format!("unknown({other})"),
    }
}

#[must_use]
fn legacy_platform_name(cmd: u32) -> Option<&'static str> {
    match cmd {
        LC_VERSION_MIN_MACOSX => Some("macos"),
        LC_VERSION_MIN_IPHONEOS => Some("ios"),
        LC_VERSION_MIN_TVOS => Some("tvos"),
        LC_VERSION_MIN_WATCHOS => Some("watchos"),
        _ => None,
    }
}

#[must_use]
pub fn cpu_arch_name(cputype: i32, cpusubtype: i32) -> String {
    let subtype = cpusubtype & CPU_SUBTYPE_MASK;
    match cputype {
        CPU_TYPE_ARM64 => {
            if subtype == CPU_SUBTYPE_ARM64E {
                "arm64e".to_string()
            } else {
                "arm64".to_string()
            }
        }
        CPU_TYPE_X86_64 => "x86_64".to_string(),
        CPU_TYPE_ARM => "arm".to_string(),
        CPU_TYPE_X86 => "i386".to_string(),
        CPU_TYPE_ARM64_32 => "arm64_32".to_string(),
        other => format!("unknown(0x{:x})", other as u32),
    }
}

#[must_use]
pub fn format_packed_version(val: u32) -> String {
    ::onix_darwin_core::vein_shared::format_packed_version(val)
}

fn read_u32(buf: &[u8], off: usize, big_endian: bool) -> u32 {
    let bytes = [buf[off], buf[off + 1], buf[off + 2], buf[off + 3]];
    if big_endian {
        u32::from_be_bytes(bytes)
    } else {
        u32::from_le_bytes(bytes)
    }
}

fn read_i32(buf: &[u8], off: usize, big_endian: bool) -> i32 {
    read_u32(buf, off, big_endian) as i32
}

fn read_u64(buf: &[u8], off: usize, big_endian: bool) -> u64 {
    let bytes = [
        buf[off],
        buf[off + 1],
        buf[off + 2],
        buf[off + 3],
        buf[off + 4],
        buf[off + 5],
        buf[off + 6],
        buf[off + 7],
    ];
    if big_endian {
        u64::from_be_bytes(bytes)
    } else {
        u64::from_le_bytes(bytes)
    }
}

pub fn parse_macho_slice(buf: &[u8], offset: usize, size: usize) -> Result<Value, String> {
    if offset.checked_add(28).is_none_or(|end| end > buf.len()) || size < 28 {
        return Err(format!("Mach-O slice truncated at offset {offset}"));
    }

    let magic_le = read_u32(buf, offset, false);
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

    let cmd_off = if is_64 {
        if offset.checked_add(32).is_none_or(|end| end > buf.len()) {
            return Err("Mach-O 64-bit header truncated".to_string());
        }
        offset + 32
    } else {
        offset + 28
    };

    let cputype = read_i32(buf, offset + 4, big_endian);
    let cpusubtype = read_i32(buf, offset + 8, big_endian);
    let filetype = read_u32(buf, offset + 12, big_endian);
    let ncmds = read_u32(buf, offset + 16, big_endian);
    let sizeofcmds = read_u32(buf, offset + 20, big_endian) as usize;
    let flags = read_u32(buf, offset + 24, big_endian);

    let arch = cpu_arch_name(cputype, cpusubtype);
    let mut platforms: Vec<String> = Vec::new();
    let mut build_versions: Vec<Value> = Vec::new();
    let mut cryptid: u32 = 0;
    let mut encrypted = false;
    let mut has_encryption_info = false;

    let slice_end = offset.saturating_add(size);
    let cmds_end = cmd_off.saturating_add(sizeofcmds);
    let end_of_cmds = slice_end.min(cmds_end).min(buf.len());
    let mut pos = cmd_off;

    for _ in 0..ncmds {
        if pos.saturating_add(8) > end_of_cmds {
            break;
        }
        let cmd = read_u32(buf, pos, big_endian);
        let cmdsize = read_u32(buf, pos + 4, big_endian) as usize;
        if cmdsize < 8 || pos.saturating_add(cmdsize) > end_of_cmds {
            break;
        }

        if cmd == LC_BUILD_VERSION && cmdsize >= 24 {
            let plat_id = read_u32(buf, pos + 8, big_endian);
            let minos = read_u32(buf, pos + 12, big_endian);
            let sdk = read_u32(buf, pos + 16, big_endian);
            let plat_name = platform_name(plat_id);
            if !platforms.contains(&plat_name) {
                platforms.push(plat_name.clone());
            }
            build_versions.push(json!({
                "platform": plat_name,
                "platform_id": plat_id,
                "minos": format_packed_version(minos),
                "sdk": format_packed_version(sdk),
            }));
        } else if let Some(plat_name) = legacy_platform_name(cmd) {
            if cmdsize >= 16 {
                let version = read_u32(buf, pos + 8, big_endian);
                let sdk = read_u32(buf, pos + 12, big_endian);
                let plat_string = plat_name.to_string();
                if !platforms.contains(&plat_string) {
                    platforms.push(plat_string.clone());
                }
                build_versions.push(json!({
                    "platform": plat_string,
                    "minos": format_packed_version(version),
                    "sdk": format_packed_version(sdk),
                }));
            }
        } else if (cmd == LC_ENCRYPTION_INFO_64 && cmdsize >= 24)
            || (cmd == LC_ENCRYPTION_INFO && cmdsize >= 20)
        {
            let cid = read_u32(buf, pos + 16, big_endian);
            has_encryption_info = true;
            cryptid = cid;
            if cid != 0 {
                encrypted = true;
            }
        }

        pos = pos.saturating_add(cmdsize);
    }

    Ok(json!({
        "arch": arch,
        "bits": if is_64 { 64 } else { 32 },
        "filetype": filetype,
        "flags": flags,
        "platforms": platforms,
        "build_versions": build_versions,
        "has_encryption_info": has_encryption_info,
        "cryptid": cryptid,
        "encrypted": encrypted,
    }))
}

pub fn parse_macho(buf: &[u8]) -> Result<Vec<Value>, String> {
    if buf.len() < 8 {
        return Err("Mach-O binary is smaller than 8 bytes".to_string());
    }

    let magic_be = read_u32(buf, 0, true);
    let mut slices = Vec::new();

    if magic_be == FAT_MAGIC || magic_be == FAT_CIGAM {
        let big_endian = magic_be == FAT_MAGIC;
        let nfat_arch = read_u32(buf, 4, big_endian) as usize;
        if nfat_arch == 0 {
            return Err("FAT header declares zero architectures (nfat_arch == 0)".to_string());
        }
        let mut entry_off = 8usize;
        for i in 0..nfat_arch {
            if entry_off.saturating_add(20) > buf.len() {
                return Err(format!("FAT arch table truncated at entry {i}"));
            }
            let off = read_u32(buf, entry_off + 8, big_endian) as usize;
            let sz = read_u32(buf, entry_off + 12, big_endian) as usize;
            slices.push(parse_macho_slice(buf, off, sz)?);
            entry_off += 20;
        }
        return Ok(slices);
    }

    if magic_be == FAT_MAGIC_64 || magic_be == FAT_CIGAM_64 {
        let big_endian = magic_be == FAT_MAGIC_64;
        let nfat_arch = read_u32(buf, 4, big_endian) as usize;
        if nfat_arch == 0 {
            return Err("FAT64 header declares zero architectures (nfat_arch == 0)".to_string());
        }
        let mut entry_off = 8usize;
        for i in 0..nfat_arch {
            if entry_off.saturating_add(32) > buf.len() {
                return Err(format!("FAT64 arch table truncated at entry {i}"));
            }
            let off = read_u64(buf, entry_off + 8, big_endian) as usize;
            let sz = read_u64(buf, entry_off + 16, big_endian) as usize;
            slices.push(parse_macho_slice(buf, off, sz)?);
            entry_off += 32;
        }
        return Ok(slices);
    }

    Ok(vec![parse_macho_slice(buf, 0, buf.len())?])
}

#[must_use]
fn is_app_info_plist(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("Payload/") else {
        return false;
    };
    let Some(app_name) = rest.strip_suffix(".app/Info.plist") else {
        return false;
    };
    !app_name.is_empty() && !app_name.contains('/')
}

pub fn inspect_ipa(ipa_path: &Path) -> Result<Value, String> {
    if !ipa_path.is_file() {
        return Err(format!("IPA file not found: {}", ipa_path.display()));
    }

    let file = File::open(ipa_path).map_err(|e| e.to_string())?;
    let mut archive = ZipArchive::new(file).map_err(|e| e.to_string())?;

    let mut plist_candidates: Vec<String> = Vec::new();
    let mut all_names: Vec<String> = Vec::with_capacity(archive.len());
    for i in 0..archive.len() {
        let entry = archive.by_index(i).map_err(|e| e.to_string())?;
        let name = entry.name().to_string();
        if is_app_info_plist(&name) {
            plist_candidates.push(name.clone());
        }
        all_names.push(name);
    }

    if plist_candidates.is_empty() {
        return Err("No Payload/*.app/Info.plist found inside IPA archive".to_string());
    }
    plist_candidates.sort();
    let plist_entry = &plist_candidates[0];
    let app_dir = plist_entry
        .rsplit_once('/')
        .map(|(dir, _)| dir)
        .unwrap_or("Payload");

    let plist_bytes = {
        let zf = archive.by_name(plist_entry).map_err(|e| e.to_string())?;
        read_zip_entry_capped(zf, MAX_IPA_ENTRY_BYTES, plist_entry)?
    };

    let plist_val = plist::Value::from_reader(Cursor::new(&plist_bytes))
        .map_err(|e| format!("Failed to parse Info.plist: {e}"))?;
    let Some(dict) = plist_val.as_dictionary() else {
        return Err("Info.plist root is not a dictionary".to_string());
    };

    let bundle_id: Value = match dict.get("CFBundleIdentifier").and_then(plist::Value::as_string) {
        Some(s) => Value::String(s.to_string()),
        None => Value::Null,
    };

    let executable = match dict.get("CFBundleExecutable").and_then(plist::Value::as_string) {
        Some(s) if !s.is_empty() => s.to_string(),
        _ => return Err("Info.plist missing CFBundleExecutable".to_string()),
    };

    let exe_entry = format!("{app_dir}/{executable}");
    if !all_names.iter().any(|n| n == &exe_entry) {
        return Err(format!("Executable '{exe_entry}' not found in IPA archive"));
    }

    let macho_bytes = {
        let zf = archive.by_name(&exe_entry).map_err(|e| e.to_string())?;
        read_zip_entry_capped(zf, MAX_IPA_ENTRY_BYTES, &exe_entry)?
    };

    let slices = parse_macho(&macho_bytes)?;

    let mut archs: Vec<String> = Vec::new();
    let mut platforms: Vec<String> = Vec::new();
    let mut encrypted = false;
    let mut warnings: Vec<String> = Vec::new();

    for sl in &slices {
        if let Some(a) = sl.get("arch").and_then(Value::as_str)
            && !archs.iter().any(|x| x == a)
        {
            archs.push(a.to_string());
        }
        if let Some(plats) = sl.get("platforms").and_then(Value::as_array) {
            for p in plats.iter().filter_map(Value::as_str) {
                if !platforms.iter().any(|x| x == p) {
                    platforms.push(p.to_string());
                }
            }
        }
        if sl.get("encrypted").and_then(Value::as_bool).unwrap_or(false) {
            encrypted = true;
        }
    }

    if encrypted {
        warnings.push(
            "FairPlay encryption detected (LC_ENCRYPTION_INFO(_64) cryptid != 0): \
             cannot run without an unencrypted or operator-decrypted build \
             (onix-apple-vault performs zero decryption or DRM bypass)."
                .to_string(),
        );
    }

    let primary_platform: Value = platforms
        .first()
        .cloned()
        .map(Value::String)
        .unwrap_or(Value::Null);

    Ok(json!({
        "ok": true,
        "ipa": ipa_path.to_string_lossy(),
        "bundle_id": bundle_id,
        "executable": executable,
        "archs": archs,
        "platform": primary_platform,
        "platforms": platforms,
        "encrypted": encrypted,
        "warnings": warnings,
        "slices": slices,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use zip::write::SimpleFileOptions;

    fn make_macho64(cputype: i32, cpusubtype: i32, platform_id: u32, cryptid: u32) -> Vec<u8> {
        let mut cmds = Vec::new();
        // LC_BUILD_VERSION (0x32), size 24
        cmds.extend_from_slice(&LC_BUILD_VERSION.to_le_bytes());
        cmds.extend_from_slice(&24u32.to_le_bytes());
        cmds.extend_from_slice(&platform_id.to_le_bytes());
        cmds.extend_from_slice(&(17u32 << 16).to_le_bytes());
        cmds.extend_from_slice(&(17u32 << 16).to_le_bytes());
        cmds.extend_from_slice(&0u32.to_le_bytes());
        // LC_ENCRYPTION_INFO_64 (0x2C), size 24
        cmds.extend_from_slice(&LC_ENCRYPTION_INFO_64.to_le_bytes());
        cmds.extend_from_slice(&24u32.to_le_bytes());
        cmds.extend_from_slice(&0x4000u32.to_le_bytes());
        cmds.extend_from_slice(&0x1000u32.to_le_bytes());
        cmds.extend_from_slice(&cryptid.to_le_bytes());
        cmds.extend_from_slice(&0u32.to_le_bytes());

        let mut hdr = Vec::new();
        hdr.extend_from_slice(&MH_MAGIC_64.to_le_bytes());
        hdr.extend_from_slice(&cputype.to_le_bytes());
        hdr.extend_from_slice(&cpusubtype.to_le_bytes());
        hdr.extend_from_slice(&2u32.to_le_bytes());
        hdr.extend_from_slice(&2u32.to_le_bytes());
        hdr.extend_from_slice(&(cmds.len() as u32).to_le_bytes());
        hdr.extend_from_slice(&0u32.to_le_bytes());
        hdr.extend_from_slice(&0u32.to_le_bytes());
        hdr.extend_from_slice(&cmds);
        hdr
    }

    fn write_test_ipa(path: &Path, macho: &[u8]) {
        let f = File::create(path).expect("create ipa");
        let mut zw = zip::ZipWriter::new(f);
        let opts = SimpleFileOptions::default();
        zw.start_file("Payload/SmokeApp.app/Info.plist", opts)
            .expect("start plist");
        let plist_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleIdentifier</key>
    <string>org.onixos.smoke</string>
    <key>CFBundleExecutable</key>
    <string>SmokeApp</string>
</dict>
</plist>"#;
        zw.write_all(plist_xml.as_bytes()).expect("write plist");
        zw.start_file("Payload/SmokeApp.app/SmokeApp", opts)
            .expect("start exe");
        zw.write_all(macho).expect("write exe");
        zw.finish().expect("finish zip");
    }

    #[test]
    fn inspect_clear_encrypted_and_universal_ipas() {
        let tmp = std::env::temp_dir().join(format!(
            "onix-ipa-test-{}-{}",
            std::process::id(),
            onix_darwin_core::time::now_realtime_ns()
        ));
        std::fs::create_dir_all(&tmp).unwrap();

        let arm64_clear = make_macho64(CPU_TYPE_ARM64, 0, 2, 0);
        let clear_path = tmp.join("clear.ipa");
        write_test_ipa(&clear_path, &arm64_clear);
        let clear = inspect_ipa(&clear_path).expect("clear");
        assert_eq!(clear["ok"], Value::Bool(true));
        assert_eq!(clear["bundle_id"], "org.onixos.smoke");
        assert_eq!(clear["encrypted"], Value::Bool(false));
        assert_eq!(clear["platform"], "ios");
        assert_eq!(clear["archs"][0], "arm64");

        let arm64_enc = make_macho64(CPU_TYPE_ARM64, 0, 2, 1);
        let enc_path = tmp.join("enc.ipa");
        write_test_ipa(&enc_path, &arm64_enc);
        let enc = inspect_ipa(&enc_path).expect("enc");
        assert_eq!(enc["encrypted"], Value::Bool(true));
        assert!(!enc["warnings"].as_array().unwrap().is_empty());

        let x86_clear = make_macho64(CPU_TYPE_X86_64, 3, 7, 0);
        let off1 = 64u32;
        let off2 = off1 + arm64_clear.len() as u32;
        let mut fat = Vec::new();
        fat.extend_from_slice(&FAT_MAGIC.to_be_bytes());
        fat.extend_from_slice(&2u32.to_be_bytes());
        fat.extend_from_slice(&CPU_TYPE_ARM64.to_be_bytes());
        fat.extend_from_slice(&0i32.to_be_bytes());
        fat.extend_from_slice(&off1.to_be_bytes());
        fat.extend_from_slice(&(arm64_clear.len() as u32).to_be_bytes());
        fat.extend_from_slice(&12u32.to_be_bytes());
        fat.extend_from_slice(&CPU_TYPE_X86_64.to_be_bytes());
        fat.extend_from_slice(&3i32.to_be_bytes());
        fat.extend_from_slice(&off2.to_be_bytes());
        fat.extend_from_slice(&(x86_clear.len() as u32).to_be_bytes());
        fat.extend_from_slice(&12u32.to_be_bytes());
        fat.resize(off1 as usize, 0);
        fat.extend_from_slice(&arm64_clear);
        fat.extend_from_slice(&x86_clear);

        let univ_path = tmp.join("univ.ipa");
        write_test_ipa(&univ_path, &fat);
        let univ = inspect_ipa(&univ_path).expect("univ");
        assert_eq!(univ["encrypted"], Value::Bool(false));
        assert_eq!(univ["archs"], json!(["arm64", "x86_64"]));
        assert_eq!(univ["platforms"], json!(["ios", "ios_simulator"]));

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
