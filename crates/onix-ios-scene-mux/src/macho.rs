// SPDX-License-Identifier: Apache-2.0

//! Pure-Rust Mach-O 32/64-bit and Universal FAT binary parser for Layer B.2.

use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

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

pub const PLATFORM_IOSSIMULATOR: u32 = 7;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MachoSlice {
    pub arch: String,
    pub cpusubtype: u32,
    pub cputype: u32,
    pub cryptid: u32,
    pub dylibs: Vec<String>,
    pub encrypted: bool,
    pub filetype: String,
    pub flags: u32,
    pub frameworks: Vec<String>,
    pub has_encryption_info: bool,
    pub is_64bit: bool,
    pub minos: Option<String>,
    pub platform: String,
    pub platform_id: Option<u32>,
    pub sdk: Option<String>,
    pub weak_dylibs: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MachoInfo {
    pub is_fat: bool,
    pub slice_count: usize,
    pub slices: Vec<MachoSlice>,
}

fn cpu_type_name(cputype: u32) -> String {
    match cputype {
        0x0100_000C => "arm64".to_string(),
        0x0200_000C => "arm64_32".to_string(),
        0x0100_0007 => "x86_64".to_string(),
        0x0000_000C => "arm".to_string(),
        0x0000_0007 => "i386".to_string(),
        other => format!("0x{other:08x}"),
    }
}

fn filetype_name(filetype: u32) -> String {
    match filetype {
        1 => "MH_OBJECT".to_string(),
        2 => "MH_EXECUTE".to_string(),
        3 => "MH_FVMLIB".to_string(),
        4 => "MH_CORE".to_string(),
        5 => "MH_PRELOAD".to_string(),
        6 => "MH_DYLIB".to_string(),
        7 => "MH_DYLINKER".to_string(),
        8 => "MH_BUNDLE".to_string(),
        9 => "MH_DYLIB_STUB".to_string(),
        10 => "MH_DSYM".to_string(),
        11 => "MH_KEXT_BUNDLE".to_string(),
        other => format!("0x{other:x}"),
    }
}

fn platform_name_for(platform_id: u32) -> String {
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

#[must_use]
pub fn decode_packed_version(ver: u32) -> String {
    ::onix_darwin_core::vein_shared::format_packed_version(ver)
}

#[must_use]
pub fn framework_name_from_dylib(path: &str) -> Option<String> {
    let mut rest = path;
    while let Some(idx) = rest.find(".framework/") {
        let prefix = &rest[..idx];
        if let Some(slash) = prefix.rfind('/') {
            let candidate = &prefix[slash + 1..];
            if !candidate.is_empty() {
                return Some(candidate.to_string());
            }
        }
        rest = &rest[idx + ".framework/".len()..];
    }
    None
}

#[derive(Clone, Copy)]
enum Endian {
    Little,
    Big,
}

fn read_u32(data: &[u8], off: usize, endian: Endian) -> Option<u32> {
    let bytes: [u8; 4] = data.get(off..off.checked_add(4)?)?.try_into().ok()?;
    Some(match endian {
        Endian::Little => u32::from_le_bytes(bytes),
        Endian::Big => u32::from_be_bytes(bytes),
    })
}

fn read_u64(data: &[u8], off: usize, endian: Endian) -> Option<u64> {
    let bytes: [u8; 8] = data.get(off..off.checked_add(8)?)?.try_into().ok()?;
    Some(match endian {
        Endian::Little => u64::from_le_bytes(bytes),
        Endian::Big => u64::from_be_bytes(bytes),
    })
}

fn read_u32_be(data: &[u8], off: usize) -> Option<u32> {
    read_u32(data, off, Endian::Big)
}

pub fn parse_macho_slice(data: &[u8], offset: usize, size: usize) -> Result<MachoSlice, String> {
    if offset.checked_add(28).is_none_or(|end| end > data.len()) || size < 28 {
        return Err(format!("Mach-O slice truncated at offset {offset}"));
    }

    let magic_le = read_u32(data, offset, Endian::Little)
        .ok_or_else(|| format!("Mach-O slice truncated at offset {offset}"))?;
    let (endian, is_64) = match magic_le {
        MH_MAGIC_64 => (Endian::Little, true),
        MH_CIGAM_64 => (Endian::Big, true),
        MH_MAGIC => (Endian::Little, false),
        MH_CIGAM => (Endian::Big, false),
        _ => {
            return Err(format!(
                "Unrecognized Mach-O magic 0x{magic_le:08x} at offset {offset}"
            ));
        }
    };

    let hdr_size: usize = if is_64 { 32 } else { 28 };
    if offset
        .checked_add(hdr_size)
        .is_none_or(|end| end > data.len())
    {
        return Err("Mach-O header truncated".to_string());
    }

    let cputype = read_u32(data, offset + 4, endian).ok_or("Mach-O header truncated")?;
    let cpusubtype = read_u32(data, offset + 8, endian).ok_or("Mach-O header truncated")?;
    let filetype = read_u32(data, offset + 12, endian).ok_or("Mach-O header truncated")?;
    let ncmds = read_u32(data, offset + 16, endian).ok_or("Mach-O header truncated")?;
    let sizeofcmds =
        read_u32(data, offset + 20, endian).ok_or("Mach-O header truncated")? as usize;
    let flags = read_u32(data, offset + 24, endian).ok_or("Mach-O header truncated")?;

    let arch = cpu_type_name(cputype);

    let mut platform_id: Option<u32> = None;
    let mut platform_name = "UNKNOWN".to_string();
    let mut minos: Option<String> = None;
    let mut sdk: Option<String> = None;
    let mut cryptid: u32 = 0;
    let mut encrypted = false;
    let mut has_encryption_cmd = false;
    let mut dylibs: Vec<String> = Vec::new();
    let mut weak_dylibs: Vec<String> = Vec::new();
    let mut frameworks: Vec<String> = Vec::new();

    let slice_end = offset.checked_add(size).unwrap_or(data.len()).min(data.len());
    let mut cmd_off = offset
        .checked_add(hdr_size)
        .ok_or_else(|| "Mach-O load command offset overflow".to_string())?;
    let cmd_end = slice_end.min(cmd_off.checked_add(sizeofcmds).unwrap_or(slice_end));

    for _ in 0..ncmds {
        if cmd_off.checked_add(8).is_none_or(|end| end > cmd_end) {
            break;
        }
        let Some(cmd) = read_u32(data, cmd_off, endian) else {
            break;
        };
        let Some(cmdsize_u32) = read_u32(data, cmd_off + 4, endian) else {
            break;
        };
        let cmdsize = cmdsize_u32 as usize;
        let Some(next_cmd_off) = cmd_off.checked_add(cmdsize) else {
            break;
        };
        if cmdsize < 8 || next_cmd_off > cmd_end {
            break;
        }

        if cmd == LC_BUILD_VERSION && cmdsize >= 24 {
            if let (Some(p_id), Some(p_minos), Some(p_sdk)) = (
                read_u32(data, cmd_off + 8, endian),
                read_u32(data, cmd_off + 12, endian),
                read_u32(data, cmd_off + 16, endian),
            ) {
                platform_id = Some(p_id);
                platform_name = platform_name_for(p_id);
                minos = Some(decode_packed_version(p_minos));
                sdk = Some(decode_packed_version(p_sdk));
            }
        } else if matches!(
            cmd,
            LC_VERSION_MIN_IPHONEOS
                | LC_VERSION_MIN_MACOSX
                | LC_VERSION_MIN_TVOS
                | LC_VERSION_MIN_WATCHOS
        ) && cmdsize >= 16
        {
            if platform_id.is_none()
                && let (Some(v_minos), Some(v_sdk)) = (
                    read_u32(data, cmd_off + 8, endian),
                    read_u32(data, cmd_off + 12, endian),
                )
            {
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
                platform_name = platform_name_for(pid);
                minos = Some(decode_packed_version(v_minos));
                sdk = Some(decode_packed_version(v_sdk));
            }
        } else if is_dylib_load_cmd(cmd) && cmdsize >= 24 {
            if let Some(name_off_u32) = read_u32(data, cmd_off + 8, endian) {
                let name_off = name_off_u32 as usize;
                if (8..cmdsize).contains(&name_off)
                    && let Some(name_start) = cmd_off.checked_add(name_off)
                    && let Some(raw_slice) = data.get(name_start..next_cmd_off)
                {
                    let end = raw_slice
                        .iter()
                        .position(|&b| b == 0)
                        .unwrap_or(raw_slice.len());
                    let dylib_path = String::from_utf8_lossy(&raw_slice[..end]).into_owned();
                    if cmd == LC_LOAD_WEAK_DYLIB {
                        weak_dylibs.push(dylib_path.clone());
                    } else {
                        dylibs.push(dylib_path.clone());
                    }
                    if let Some(fw) = framework_name_from_dylib(&dylib_path)
                        && !frameworks.contains(&fw)
                    {
                        frameworks.push(fw);
                    }
                }
            }
        } else if matches!(cmd, LC_ENCRYPTION_INFO_64 | LC_ENCRYPTION_INFO)
            && cmdsize >= 20
            && let Some(cid) = read_u32(data, cmd_off + 16, endian)
        {
            encrypted |= cid != 0;
            if cid != 0 {
                cryptid = cid;
            }
            has_encryption_cmd = true;
        }

        cmd_off = next_cmd_off;
    }

    frameworks.sort();

    Ok(MachoSlice {
        arch,
        cputype,
        cpusubtype,
        is_64bit: is_64,
        filetype: filetype_name(filetype),
        flags,
        platform_id,
        platform: platform_name,
        minos,
        sdk,
        has_encryption_info: has_encryption_cmd,
        cryptid,
        encrypted,
        dylibs,
        weak_dylibs,
        frameworks,
    })
}

pub fn parse_macho_bytes(data: &[u8], label: &str) -> Result<MachoInfo, String> {
    if data.len() < 8 {
        return Err(format!("File too small to be Mach-O: {label}"));
    }

    let magic_be = read_u32_be(data, 0).ok_or_else(|| format!("File too small: {label}"))?;
    let mut slices = Vec::new();
    let is_fat;

    if magic_be == FAT_MAGIC || magic_be == FAT_CIGAM {
        is_fat = true;
        let endian = if magic_be == FAT_MAGIC {
            Endian::Big
        } else {
            Endian::Little
        };
        let nfat = read_u32(data, 4, endian).unwrap_or(0) as usize;
        if nfat == 0 {
            return Err(format!("FAT Mach-O header declares zero slices: {label}"));
        }
        let mut off = 8usize;
        for _ in 0..nfat {
            let Some(next_off) = off.checked_add(20) else {
                break;
            };
            if next_off > data.len() {
                break;
            }
            let s_off = read_u32(data, off + 8, endian).unwrap_or(0) as usize;
            let s_size = read_u32(data, off + 12, endian).unwrap_or(0) as usize;
            off = next_off;
            slices.push(parse_macho_slice(data, s_off, s_size)?);
        }
    } else if magic_be == FAT_MAGIC_64 || magic_be == FAT_CIGAM_64 {
        is_fat = true;
        let endian = if magic_be == FAT_MAGIC_64 {
            Endian::Big
        } else {
            Endian::Little
        };
        let nfat = read_u32(data, 4, endian).unwrap_or(0) as usize;
        if nfat == 0 {
            return Err(format!("FAT64 Mach-O header declares zero slices: {label}"));
        }
        let mut off = 8usize;
        for _ in 0..nfat {
            let Some(next_off) = off.checked_add(32) else {
                break;
            };
            if next_off > data.len() {
                break;
            }
            let s_off = usize::try_from(read_u64(data, off + 8, endian).unwrap_or(0))
                .map_err(|_| "FAT64 slice offset overflow".to_string())?;
            let s_size = usize::try_from(read_u64(data, off + 16, endian).unwrap_or(0))
                .map_err(|_| "FAT64 slice size overflow".to_string())?;
            off = next_off;
            slices.push(parse_macho_slice(data, s_off, s_size)?);
        }
    } else {
        is_fat = false;
        slices.push(parse_macho_slice(data, 0, data.len())?);
    }

    Ok(MachoInfo {
        is_fat,
        slice_count: slices.len(),
        slices,
    })
}

pub fn parse_macho_file(path: &Path) -> Result<MachoInfo, String> {
    let data = fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    parse_macho_bytes(&data, &path.display().to_string())
}

#[cfg(test)]
pub(crate) mod test_helpers {
    use super::*;

    pub const CPU_TYPE_ARM64: u32 = 0x0100_000C;
    pub const CPU_TYPE_X86_64: u32 = 0x0100_0007;
    pub const MH_EXECUTE: u32 = 2;

    pub fn pack_version(major: u32, minor: u32, patch: u32) -> u32 {
        ((major & 0xFFFF) << 16) | ((minor & 0xFF) << 8) | (patch & 0xFF)
    }

    fn pad8(mut data: Vec<u8>) -> Vec<u8> {
        let rem = data.len() % 8;
        if rem != 0 {
            data.resize(data.len() + (8 - rem), 0);
        }
        data
    }

    pub fn mk_load_dylib(path: &str, cmd: u32) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(&24u32.to_le_bytes()); // name offset
        body.extend_from_slice(&0u32.to_le_bytes()); // timestamp
        body.extend_from_slice(&pack_version(1, 0, 0).to_le_bytes());
        body.extend_from_slice(&pack_version(1, 0, 0).to_le_bytes());
        body.extend_from_slice(path.as_bytes());
        body.push(0);
        let cmdsize = pad8(vec![0u8; 8 + body.len()]).len() as u32;
        let mut out = Vec::new();
        out.extend_from_slice(&cmd.to_le_bytes());
        out.extend_from_slice(&cmdsize.to_le_bytes());
        out.extend_from_slice(&body);
        pad8(out)
    }

    pub fn mk_build_version(platform: u32, minos: (u32, u32, u32), sdk: (u32, u32, u32)) -> Vec<u8> {
        let mut out = Vec::with_capacity(24);
        out.extend_from_slice(&LC_BUILD_VERSION.to_le_bytes());
        out.extend_from_slice(&24u32.to_le_bytes());
        out.extend_from_slice(&platform.to_le_bytes());
        out.extend_from_slice(&pack_version(minos.0, minos.1, minos.2).to_le_bytes());
        out.extend_from_slice(&pack_version(sdk.0, sdk.1, sdk.2).to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out
    }

    pub fn mk_version_min(cmd: u32, minos: (u32, u32, u32), sdk: (u32, u32, u32)) -> Vec<u8> {
        let mut out = Vec::with_capacity(16);
        out.extend_from_slice(&cmd.to_le_bytes());
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&pack_version(minos.0, minos.1, minos.2).to_le_bytes());
        out.extend_from_slice(&pack_version(sdk.0, sdk.1, sdk.2).to_le_bytes());
        out
    }

    pub fn mk_encryption_info_64(cryptid: u32) -> Vec<u8> {
        let mut out = Vec::with_capacity(24);
        out.extend_from_slice(&LC_ENCRYPTION_INFO_64.to_le_bytes());
        out.extend_from_slice(&24u32.to_le_bytes());
        out.extend_from_slice(&0x4000u32.to_le_bytes());
        out.extend_from_slice(&0x1000u32.to_le_bytes());
        out.extend_from_slice(&cryptid.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out
    }

    pub fn build_macho_64(
        cputype: u32,
        platform: u32,
        dylibs: &[&str],
        weak_dylibs: &[&str],
        cryptid: u32,
    ) -> Vec<u8> {
        let mut cmds = Vec::new();
        cmds.push(mk_build_version(platform, (18, 0, 0), (18, 2, 0)));
        for d in dylibs {
            cmds.push(mk_load_dylib(d, LC_LOAD_DYLIB));
        }
        for wd in weak_dylibs {
            cmds.push(mk_load_dylib(wd, LC_LOAD_WEAK_DYLIB));
        }
        cmds.push(mk_encryption_info_64(cryptid));
        let ncmds = cmds.len() as u32;
        let cmd_blob: Vec<u8> = cmds.into_iter().flatten().collect();

        let mut hdr = Vec::with_capacity(32 + cmd_blob.len());
        hdr.extend_from_slice(&MH_MAGIC_64.to_le_bytes());
        hdr.extend_from_slice(&cputype.to_le_bytes());
        hdr.extend_from_slice(&0u32.to_le_bytes());
        hdr.extend_from_slice(&MH_EXECUTE.to_le_bytes());
        hdr.extend_from_slice(&ncmds.to_le_bytes());
        hdr.extend_from_slice(&(cmd_blob.len() as u32).to_le_bytes());
        hdr.extend_from_slice(&0x20_0085u32.to_le_bytes());
        hdr.extend_from_slice(&0u32.to_le_bytes());
        hdr.extend_from_slice(&cmd_blob);
        hdr
    }

    pub fn wrap_fat(slices: &[(u32, Vec<u8>)]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&FAT_MAGIC.to_be_bytes());
        out.extend_from_slice(&(slices.len() as u32).to_be_bytes());

        let mut cur_off = 0x1000usize;
        let mut offsets = Vec::new();
        for (_, data) in slices {
            offsets.push(cur_off);
            cur_off = (cur_off + data.len() + 0xFFF) & !0xFFF;
        }

        for ((cputype, data), &off) in slices.iter().zip(offsets.iter()) {
            out.extend_from_slice(&cputype.to_be_bytes());
            out.extend_from_slice(&0u32.to_be_bytes());
            out.extend_from_slice(&(off as u32).to_be_bytes());
            out.extend_from_slice(&(data.len() as u32).to_be_bytes());
            out.extend_from_slice(&12u32.to_be_bytes());
        }

        for ((_, data), &off) in slices.iter().zip(offsets.iter()) {
            out.resize(off, 0);
            out.extend_from_slice(data);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::test_helpers::*;
    use super::*;

    #[test]
    fn test_decode_version_and_framework_name() {
        assert_eq!(decode_packed_version(pack_version(18, 2, 1)), "18.2.1");
        assert_eq!(
            framework_name_from_dylib("/System/Library/Frameworks/UIKit.framework/UIKit"),
            Some("UIKit".to_string())
        );
        assert_eq!(
            framework_name_from_dylib("/usr/lib/libSystem.B.dylib"),
            None
        );
    }

    #[test]
    fn test_parse_thin_arm64_simulator() {
        let bytes = build_macho_64(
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
        let info = parse_macho_bytes(&bytes, "test.bin").unwrap();
        assert!(!info.is_fat);
        assert_eq!(info.slice_count, 1);
        let s = &info.slices[0];
        assert_eq!(s.arch, "arm64");
        assert!(s.is_64bit);
        assert_eq!(s.filetype, "MH_EXECUTE");
        assert_eq!(s.platform_id, Some(7));
        assert_eq!(s.platform, "IOSSIMULATOR");
        assert_eq!(s.minos.as_deref(), Some("18.0.0"));
        assert_eq!(s.sdk.as_deref(), Some("18.2.0"));
        assert!(s.has_encryption_info);
        assert_eq!(s.cryptid, 0);
        assert!(!s.encrypted);
        assert_eq!(s.frameworks, vec!["Metal", "SwiftUI", "UIKit"]);
        assert_eq!(s.weak_dylibs.len(), 1);
        assert_eq!(s.dylibs.len(), 3);
    }

    #[test]
    fn test_parse_fat_universal_two_slices() {
        let arm64 = build_macho_64(
            CPU_TYPE_ARM64,
            PLATFORM_IOSSIMULATOR,
            &["/System/Library/Frameworks/Foundation.framework/Foundation"],
            &[],
            0,
        );
        let x86_64 = build_macho_64(
            CPU_TYPE_X86_64,
            PLATFORM_IOSSIMULATOR,
            &["/System/Library/Frameworks/Foundation.framework/Foundation"],
            &[],
            0,
        );
        let fat = wrap_fat(&[(CPU_TYPE_ARM64, arm64), (CPU_TYPE_X86_64, x86_64)]);
        let info = parse_macho_bytes(&fat, "fat.bin").unwrap();
        assert!(info.is_fat);
        assert_eq!(info.slice_count, 2);
        assert_eq!(info.slices[0].arch, "arm64");
        assert_eq!(info.slices[1].arch, "x86_64");
    }

    #[test]
    fn test_parse_legacy_version_min_x86_64_simulator() {
        let cmd = mk_version_min(LC_VERSION_MIN_IPHONEOS, (14, 0, 0), (15, 0, 0));
        let mut hdr = Vec::new();
        hdr.extend_from_slice(&MH_MAGIC_64.to_le_bytes());
        hdr.extend_from_slice(&CPU_TYPE_X86_64.to_le_bytes());
        hdr.extend_from_slice(&0u32.to_le_bytes());
        hdr.extend_from_slice(&MH_EXECUTE.to_le_bytes());
        hdr.extend_from_slice(&1u32.to_le_bytes());
        hdr.extend_from_slice(&(cmd.len() as u32).to_le_bytes());
        hdr.extend_from_slice(&0u32.to_le_bytes());
        hdr.extend_from_slice(&0u32.to_le_bytes());
        hdr.extend_from_slice(&cmd);

        let info = parse_macho_bytes(&hdr, "legacy.bin").unwrap();
        let s = &info.slices[0];
        assert_eq!(s.arch, "x86_64");
        assert_eq!(s.platform_id, Some(7));
        assert_eq!(s.platform, "IOSSIMULATOR");
        assert_eq!(s.minos.as_deref(), Some("14.0.0"));
        assert_eq!(s.sdk.as_deref(), Some("15.0.0"));
    }

    #[test]
    fn test_parse_invalid_and_truncated() {
        assert!(parse_macho_bytes(&[0u8; 4], "tiny").is_err());
        assert!(parse_macho_bytes(&[0xDE, 0xAD, 0xBE, 0xEF, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0], "bad").is_err());
    }

    #[test]
    fn test_fairplay_sticky_and_cmd_end_bound() {
        // Two LC_ENCRYPTION_INFO_64 commands (cryptid=1 followed by cryptid=0) must stay encrypted.
        let cmds = [mk_encryption_info_64(1), mk_encryption_info_64(0)];
        let cmd_blob: Vec<u8> = cmds.into_iter().flatten().collect();

        let mut hdr = Vec::with_capacity(32 + cmd_blob.len());
        hdr.extend_from_slice(&MH_MAGIC_64.to_le_bytes());
        hdr.extend_from_slice(&CPU_TYPE_ARM64.to_le_bytes());
        hdr.extend_from_slice(&0u32.to_le_bytes());
        hdr.extend_from_slice(&MH_EXECUTE.to_le_bytes());
        hdr.extend_from_slice(&2u32.to_le_bytes());
        hdr.extend_from_slice(&(cmd_blob.len() as u32).to_le_bytes());
        hdr.extend_from_slice(&0u32.to_le_bytes());
        hdr.extend_from_slice(&0u32.to_le_bytes());
        hdr.extend_from_slice(&cmd_blob);

        let info = parse_macho_bytes(&hdr, "dup-crypt.bin").unwrap();
        assert!(info.slices[0].encrypted);
        assert_eq!(info.slices[0].cryptid, 1);

        // Command declaring cmdsize beyond sizeofcmds (cmd_end) must not be parsed.
        let mut bad_cmd = mk_encryption_info_64(1);
        // Set sizeofcmds smaller than bad_cmd.len() while trailing bytes exist in the file.
        let mut hdr2 = Vec::new();
        hdr2.extend_from_slice(&MH_MAGIC_64.to_le_bytes());
        hdr2.extend_from_slice(&CPU_TYPE_ARM64.to_le_bytes());
        hdr2.extend_from_slice(&0u32.to_le_bytes());
        hdr2.extend_from_slice(&MH_EXECUTE.to_le_bytes());
        hdr2.extend_from_slice(&1u32.to_le_bytes());
        hdr2.extend_from_slice(&16u32.to_le_bytes()); // sizeofcmds < 24
        hdr2.extend_from_slice(&0u32.to_le_bytes());
        hdr2.extend_from_slice(&0u32.to_le_bytes());
        hdr2.append(&mut bad_cmd);
        let info2 = parse_macho_bytes(&hdr2, "cmd-oob.bin").unwrap();
        assert!(!info2.slices[0].has_encryption_info);
        assert!(!info2.slices[0].encrypted);
    }
}
