// SPDX-License-Identifier: Apache-2.0

//! Proof-Carrying Noble `.npkg` v3 (`NPKG\x03\x00\x00\x00`) & `NFAT` v3 Borealis CoopMat
//! Accelerator Loader for Apple M2 Ultra (`onix-darwin-core`).
//!
//! Pure-core structural verifier + W^X RX (`mmap` -> `mprotect(PROT_READ | PROT_EXEC)`)
//! execution binding for Noble-emitted Apple AMX v2 quantized tile kernels
//! (`amx_v2_int4_lut_i32_tile`, `amx_v2_xnor_1bit_i32_tile`) and LMS-pinned `NFAT` v3
//! Borealis `SPV_KHR_cooperative_matrix` SPIR-V 1.5 compute shaders (`8x8`, `32x32`, fused Q4).
//!
//! # Security Boundary
//! Structural validation here checks `.npkg` v3 wire geometry, `ELF64 EM_AARCH64 ET_DYN`
//! carrier, `NPTB` proof-table presence, and symtab bounds. Production admission MUST first
//! pass cryptographic SP 800-208 LMS/HSS verification and `#![no_std]` `NoStdLeanKernel` CIC
//! replay via `noble-verify-core::npkg_v3_core::verify_npkg_v3_and_admit` before calling
//! [`NobleAdmittedAmxV2::seal_rx_from_admitted_npkg_v3`].

use std::fmt;

/// Magic header for Noble `.npkg` v3 containers (`b"NPKG\x03\x00\x00\x00"`).
pub const NPKG_V3_MAGIC: [u8; 8] = *b"NPKG\x03\x00\x00\x00";
/// Magic header for Noble `.npkg` v3 embedded `NLD1` proof table (`b"NPTB\x01\x00\x00\x00"`).
pub const NPTB_MAGIC: [u8; 8] = *b"NPTB\x01\x00\x00\x00";
/// Magic header for Noble `NFAT` v3 accelerator slice containers (`b"NFAT\x03\x00\x00\x00"`).
pub const NFAT_V3_MAGIC: [u8; 8] = *b"NFAT\x03\x00\x00\x00";

/// Total byte size of the `.npkg` v3 header (`512 B` v1/v2 base + `64 B` v3 extension).
pub const NPKG_V3_HEADER_BYTES: usize = 576;
/// Byte size of one flat `.npkg` symtab record.
pub const NPKG_SYMTAB_ENTRY_BYTES: usize = 128;
/// Mandatory `verification_depth` wire value for `.npkg` v3 (`SPEC_VERIFIED`).
pub const NPKG_V3_DEPTH_SPEC_VERIFIED: u32 = 3;
/// Header flag requiring an embedded `exec_text` RX section.
pub const NPKG_FLAG_HAS_EXEC_TEXT: u32 = 1 << 0;
/// Header flag requiring an embedded `NPTB` proof table.
pub const NPKG_FLAG_HAS_PROOF_TABLE: u32 = 1 << 6;
/// ELF64 `e_machine` value for `AArch64`.
pub const ELF_EM_AARCH64: u16 = 183;
/// ELF64 `e_type` value for `ET_DYN`.
pub const ELF_ET_DYN: u16 = 3;
/// SPIR-V magic word (`0x07230203`).
pub const SPIRV_MAGIC: u32 = 0x0723_0203;

/// Borealis `SPV_KHR_cooperative_matrix` & Qwen3-4B-4bit `NFAT` v3 slice architecture IDs.
pub const NFAT_ARCH_BOREALIS_COOPMAT_8X8: u32 = 6;
pub const NFAT_ARCH_BOREALIS_COOPMAT_32X32: u32 = 7;
pub const NFAT_ARCH_BOREALIS_COOPMAT_Q4: u32 = 8;
pub const NFAT_ARCH_BOREALIS_Q4_GEMV_BF16: u32 = 9;
pub const NFAT_ARCH_BOREALIS_RMSNORM_BF16: u32 = 10;
pub const NFAT_ARCH_BOREALIS_QK_NORM_ROPE_KV: u32 = 11;
pub const NFAT_ARCH_BOREALIS_GQA_ATTN_DECODE: u32 = 12;
pub const NFAT_ARCH_BOREALIS_SWIGLU: u32 = 13;
pub const NFAT_ARCH_BOREALIS_EMBED_Q4: u32 = 14;
pub const NFAT_ARCH_BOREALIS_ARGMAX_F32: u32 = 15;
pub const NFAT_ARCH_BOREALIS_Q4_GEMV_UVEC4_16LANE: u32 = 16;
pub const NFAT_ARCH_BOREALIS_Q4_GEMV_UVEC4_2ROW: u32 = 17;
pub const NFAT_ARCH_BOREALIS_Q4_FUSED_GATE_UP_SWIGLU_UVEC4: u32 = 18;
pub const NFAT_ARCH_BOREALIS_RMSNORM_VEC4_BF16: u32 = 19;
pub const NFAT_ARCH_BOREALIS_Q4_GEMV_UVEC4_4ROW: u32 = 20;
pub const NFAT_ARCH_BOREALIS_Q4_GEMM_PREFILL4_UVEC4: u32 = 21;
pub const NFAT_ARCH_BOREALIS_GQA_ATTN_FLASH8_VEC4: u32 = 22;
pub const NFAT_ARCH_BOREALIS_ARGMAX_VEC4_F32: u32 = 23;
pub const NFAT_ARCH_BOREALIS_Q4_GEMV_UVEC4_32LANE: u32 = 24;
pub const NFAT_ARCH_BOREALIS_Q4_FUSED_GATE_UP_SWIGLU_1ROW_UVEC4: u32 = 25;
pub const NFAT_ARCH_BOREALIS_RMSNORM_REG_VEC4_BF16: u32 = 26;
pub const NFAT_ARCH_BOREALIS_Q4_GEMV_UVEC4_8LANE: u32 = 27;
pub const NFAT_ARCH_BOREALIS_Q4_FUSED_GATE_UP_SWIGLU_8LANE_UVEC4: u32 = 28;
pub const NFAT_ARCH_BOREALIS_Q4_GEMV_UVEC4_8LANE_2ROW: u32 = 29;
pub const NFAT_ARCH_BOREALIS_MOE_Q4_GEMV_UVEC4_BF16: u32 = 30;
pub const NFAT_ARCH_BOREALIS_MOE_TOPK_ROUTER_F32: u32 = 31;
pub const NFAT_ARCH_BOREALIS_ROPE_KV_NONORM_D128: u32 = 32;
pub const NFAT_ARCH_BOREALIS_GQA_ATTN_FLASH8_D64: u32 = 33;
pub const NFAT_ARCH_BOREALIS_RMSNORM_REG_VEC4_4096_BF16: u32 = 34;
pub const NFAT_ARCH_BOREALIS_Q2_GEMV_UVEC4_BF16: u32 = 35;
pub const NFAT_ARCH_BOREALIS_TERNARY158_GEMV_UVEC4_BF16: u32 = 36;
pub const NFAT_ARCH_BOREALIS_KV_QUANT_Q4_WRITE: u32 = 37;
pub const NFAT_ARCH_BOREALIS_GQA_ATTN_FLASH8_Q4KV_D128: u32 = 38;
pub const NFAT_ARCH_BOREALIS_SPEC_VERIFY_ARGMAX_BATCH4_F32: u32 = 39;
pub const NFAT_ARCH_BOREALIS_Q8_GEMV_BF16: u32 = 40;
pub const NFAT_ARCH_BOREALIS_MOE_FUSED_GATE_UP_SWIGLU_Q4: u32 = 41;
pub const NFAT_ARCH_BOREALIS_MOE_FUSED_DOWN_REDUCE_Q4: u32 = 42;
pub const NFAT_ARCH_BOREALIS_Q4_GEMM_BATCH_UVEC4_BF16: u32 = 43;
pub const NFAT_ARCH_BOREALIS_RMSNORM_BATCH_VEC4_BF16: u32 = 44;
pub const NFAT_ARCH_BOREALIS_GQA_ATTN_FLASH8_Q4KV_BATCH_D128: u32 = 45;
pub const NFAT_ARCH_BOREALIS_MOE_FUSED_GATE_UP_SWIGLU_Q2: u32 = 46;
pub const NFAT_ARCH_BOREALIS_MOE_FUSED_DOWN_REDUCE_Q2: u32 = 47;
pub const NFAT_ARCH_BOREALIS_Q4_GEMM_BATCH16_UVEC4_BF16: u32 = 48;
pub const NFAT_ARCH_BOREALIS_BF16_GEMV_VEC4: u32 = 49;
pub const NFAT_ARCH_BOREALIS_MLA_QK_ROPE_D192_KV_PACK: u32 = 50;
pub const NFAT_ARCH_BOREALIS_MLA_ATTN_FLASH8_D192_V128: u32 = 51;
pub const NFAT_ARCH_BOREALIS_MLA_ATTN_FLASH8_Q4KV_BATCH_D192_V128: u32 = 52;
pub const NFAT_ARCH_BOREALIS_COOPMAT_Q4_GEMM_BATCH16_F32: u32 = 53;
pub const NFAT_ARCH_BOREALIS_MLA_KV_NORM_ROPE_LATENT_WRITE: u32 = 54;
pub const NFAT_ARCH_BOREALIS_MLA_Q_ABSORB_ROPE_D576: u32 = 55;
pub const NFAT_ARCH_BOREALIS_MLA_LATENT_ATTN_FLASH8_D576: u32 = 56;
pub const NFAT_ARCH_BOREALIS_MLA_V_ABSORB_BF16: u32 = 57;
pub const NFAT_ARCH_BOREALIS_RESIDUAL_RMSNORM_VEC4_BF16: u32 = 58;
pub const NFAT_ARCH_BOREALIS_K_NORM_ROPE_Q4_WRITE_FUSED: u32 = 59;
pub const NFAT_ARCH_BOREALIS_KV_Q4_PROMOTE_SLOT: u32 = 60;
pub const NFAT_ARCH_BOREALIS_GQA_ATTN_FLASH8_Q4KV_SCORE_D128: u32 = 61;
pub const NFAT_ARCH_BOREALIS_MOE_BATCHED_GATE_UP_SWIGLU_Q4: u32 = 62;
pub const NFAT_ARCH_BOREALIS_MOE_BATCHED_DOWN_REDUCE_Q4: u32 = 63;

/// Disjoint `NFAT` v3 architecture ID offset for native Apple Metal 3.1 MSL compute slices.
/// Every Metal slice carries `arch_id = NFAT_ARCH_METAL_OFFSET + spirv_arch_id` (`1006..=1058`),
/// strictly disjoint from the Vulkan SPIR-V 1.5 namespace (`6..=999`).
pub const NFAT_ARCH_METAL_OFFSET: u32 = 1000;

/// Disjoint `NFAT` v3 architecture ID offset for native NVIDIA Blackwell PTX 8.8 `sm_121a` slices.
/// Every PTX slice carries `arch_id = NFAT_ARCH_PTX_OFFSET + spirv_arch_id` (`2006..=2058`),
/// strictly disjoint from both Vulkan SPIR-V 1.5 (`< 1000`) and Apple Metal 3.1 (`1000..=1999`).
pub const NFAT_ARCH_PTX_OFFSET: u32 = 2000;

/// Map a canonical Borealis SPIR-V `arch_id` (`< 1000`) to its Apple Metal 3.1 `NFAT` v3 `arch_id`.
pub const fn metal_arch_id(spirv_arch_id: u32) -> u32 {
    NFAT_ARCH_METAL_OFFSET + spirv_arch_id
}

/// Map a canonical Borealis SPIR-V `arch_id` (`< 1000`) to its Blackwell PTX 8.8 `NFAT` v3 `arch_id`.
pub const fn ptx_arch_id(spirv_arch_id: u32) -> u32 {
    NFAT_ARCH_PTX_OFFSET + spirv_arch_id
}

/// Symbol name of the Noble AMX v2 `INT8 x INT4-LUT -> INT32` (`16x64`) microkernel.
pub const SYM_AMX_V2_INT4_LUT: &str = "amx_v2_int4_lut_i32_tile";
/// Symbol name of the Noble AMX v2 `XNOR 1-bit -> INT32` (`32x32`) microkernel.
pub const SYM_AMX_V2_XNOR_1BIT: &str = "amx_v2_xnor_1bit_i32_tile";

/// Fail-closed error returned by Noble `.npkg` v3 or `NFAT` v3 inspection/loading.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NobleNpkgAmxError {
    Truncated(&'static str),
    BadMagic(&'static str),
    InvalidHeader(String),
    InvalidElf(String),
    InvalidSymbol(String),
    InvalidNfat(String),
    RuntimeGuard(i64),
    OsMapFailed(i32),
}

impl fmt::Display for NobleNpkgAmxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated(what) => write!(f, "truncated {what}"),
            Self::BadMagic(what) => write!(f, "bad magic for {what}"),
            Self::InvalidHeader(m) => write!(f, "invalid .npkg v3 header: {m}"),
            Self::InvalidElf(m) => write!(f, "invalid ELF64 carrier: {m}"),
            Self::InvalidSymbol(m) => write!(f, "invalid symbol entry: {m}"),
            Self::InvalidNfat(m) => write!(f, "invalid NFAT v3 slice: {m}"),
            Self::RuntimeGuard(rc) => write!(f, "AMX v2 kernel guard rejected call (rc={rc})"),
            Self::OsMapFailed(err) => write!(f, "OS W^X RX mapping failed (errno={err})"),
        }
    }
}

impl std::error::Error for NobleNpkgAmxError {}

/// Validated exported AArch64 symbol parsed from a Noble `.npkg` v3 flat symtab.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NpkgV3Symbol {
    pub name: String,
    pub isa_profile: String,
    pub exec_offset: usize,
    pub size_bytes: usize,
    pub stack_bound_bytes: u32,
}

/// Pure-core structural view of a Noble `.npkg` v3 container (`&[u8]`, zero I/O, zero unsafe).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedNpkgV3View<'a> {
    pub flags: u32,
    pub verification_depth: u32,
    pub proof_table_count: u32,
    pub metadata_bytes: &'a [u8],
    pub exec_text_bytes: &'a [u8],
    pub payload_bytes: &'a [u8],
    pub proof_table_bytes: &'a [u8],
    pub symbols: Vec<NpkgV3Symbol>,
    pub borealis_coopmat_spirv_blake3: Option<String>,
    pub apple_metal_msl31_nfat_blake3: Option<String>,
    pub blackwell_ptx88_nfat_blake3: Option<String>,
    pub gpu_vcgen_lean_cert_blake3: Option<String>,
}

/// Pure-core validated `NFAT` v3 Borealis `SPV_KHR_cooperative_matrix` SPIR-V 1.5 slice.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedNfatV3SpirvSlice<'a> {
    pub arch_id: u32,
    pub claimed_blake3: [u8; 32],
    pub spirv_bytes: &'a [u8],
}

/// Pure-core validated `NFAT` v3 native Apple Metal 3.1 MSL compute shader slice.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedNfatV3MetalSlice<'a> {
    pub arch_id: u32,
    pub claimed_blake3: [u8; 32],
    pub msl_source: &'a str,
}

/// Pure-core validated `NFAT` v3 native NVIDIA Blackwell PTX 8.8 `sm_121a` compute shader slice.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedNfatV3PtxSlice<'a> {
    pub arch_id: u32,
    pub claimed_blake3: [u8; 32],
    pub ptx_source: &'a str,
}

fn read_u16_le(buf: &[u8], off: usize) -> Result<u16, NobleNpkgAmxError> {
    let s = buf
        .get(off..off + 2)
        .ok_or(NobleNpkgAmxError::Truncated("u16 field"))?;
    Ok(u16::from_le_bytes([s[0], s[1]]))
}

fn read_u32_le(buf: &[u8], off: usize) -> Result<u32, NobleNpkgAmxError> {
    let s = buf
        .get(off..off + 4)
        .ok_or(NobleNpkgAmxError::Truncated("u32 field"))?;
    Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn read_u64_le(buf: &[u8], off: usize) -> Result<u64, NobleNpkgAmxError> {
    let s = buf
        .get(off..off + 8)
        .ok_or(NobleNpkgAmxError::Truncated("u64 field"))?;
    Ok(u64::from_le_bytes([
        s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7],
    ]))
}

fn checked_slice<'a>(
    buf: &'a [u8],
    off: u64,
    len: u64,
    what: &'static str,
) -> Result<&'a [u8], NobleNpkgAmxError> {
    let s = usize::try_from(off).map_err(|_| NobleNpkgAmxError::Truncated(what))?;
    let l = usize::try_from(len).map_err(|_| NobleNpkgAmxError::Truncated(what))?;
    let e = s
        .checked_add(l)
        .ok_or(NobleNpkgAmxError::Truncated(what))?;
    buf.get(s..e).ok_or(NobleNpkgAmxError::Truncated(what))
}

fn parse_nul_str(field: &[u8], what: &str) -> Result<String, NobleNpkgAmxError> {
    let end = field.iter().position(|&b| b == 0).unwrap_or(field.len());
    if end == 0 {
        return Err(NobleNpkgAmxError::InvalidSymbol(format!("empty {what}")));
    }
    if field[end..].iter().any(|&b| b != 0) {
        return Err(NobleNpkgAmxError::InvalidSymbol(format!(
            "non-zero trailing padding in {what}"
        )));
    }
    std::str::from_utf8(&field[..end])
        .map(str::to_string)
        .map_err(|_| NobleNpkgAmxError::InvalidSymbol(format!("non-utf8 {what}")))
}

/// Pure-core fail-closed structural parser for Noble `.npkg` v3 containers targeting `EM_AARCH64`.
pub fn parse_npkg_v3_structure(npkg_bytes: &[u8]) -> Result<ParsedNpkgV3View<'_>, NobleNpkgAmxError> {
    if npkg_bytes.len() < NPKG_V3_HEADER_BYTES {
        return Err(NobleNpkgAmxError::Truncated(".npkg v3 header"));
    }
    if npkg_bytes[0..8] != NPKG_V3_MAGIC {
        return Err(NobleNpkgAmxError::BadMagic(".npkg v3"));
    }
    let version = read_u32_le(npkg_bytes, 8)?;
    if version != 3 {
        return Err(NobleNpkgAmxError::InvalidHeader(format!(
            "expected version=3, got {version}"
        )));
    }
    let flags = read_u32_le(npkg_bytes, 12)?;
    if (flags & NPKG_FLAG_HAS_EXEC_TEXT) == 0 || (flags & NPKG_FLAG_HAS_PROOF_TABLE) == 0 {
        return Err(NobleNpkgAmxError::InvalidHeader(format!(
            "missing mandatory HAS_EXEC_TEXT/HAS_PROOF_TABLE flags (0x{flags:08x})"
        )));
    }

    let symtab_off = read_u64_le(npkg_bytes, 144)?;
    let symtab_count = read_u32_le(npkg_bytes, 152)?;
    let symtab_entry_size = read_u32_le(npkg_bytes, 156)?;
    let metadata_off = read_u64_le(npkg_bytes, 160)?;
    let metadata_len = read_u64_le(npkg_bytes, 168)?;
    let payload_off = read_u64_le(npkg_bytes, 176)?;
    let payload_len = read_u64_le(npkg_bytes, 184)?;
    let exec_text_off = read_u64_le(npkg_bytes, 192)?;
    let exec_text_len = read_u64_le(npkg_bytes, 200)?;
    let total_file_len = read_u64_le(npkg_bytes, 240)?;
    let reserved_zero = read_u64_le(npkg_bytes, 248)?;

    let proof_table_off = read_u64_le(npkg_bytes, 512)?;
    let proof_table_len = read_u64_le(npkg_bytes, 520)?;
    let proof_table_count = read_u32_le(npkg_bytes, 528)?;
    let verification_depth = read_u32_le(npkg_bytes, 536)?;
    let v3_reserved_zero = read_u32_le(npkg_bytes, 540)?;

    if reserved_zero != 0 || v3_reserved_zero != 0 {
        return Err(NobleNpkgAmxError::InvalidHeader(
            "non-zero reserved header bytes".into(),
        ));
    }
    if total_file_len != npkg_bytes.len() as u64 {
        return Err(NobleNpkgAmxError::InvalidHeader(format!(
            "total_file_len={total_file_len} != actual {}",
            npkg_bytes.len()
        )));
    }
    if verification_depth != NPKG_V3_DEPTH_SPEC_VERIFIED {
        return Err(NobleNpkgAmxError::InvalidHeader(format!(
            "verification_depth={verification_depth} != SPEC_VERIFIED ({NPKG_V3_DEPTH_SPEC_VERIFIED})"
        )));
    }
    if symtab_entry_size as usize != NPKG_SYMTAB_ENTRY_BYTES || symtab_count == 0 {
        return Err(NobleNpkgAmxError::InvalidHeader(
            "invalid symtab geometry".into(),
        ));
    }
    if proof_table_count != symtab_count {
        return Err(NobleNpkgAmxError::InvalidHeader(format!(
            "proof_table_count={proof_table_count} != symtab_count={symtab_count}"
        )));
    }

    let symtab_len = u64::from(symtab_count)
        .checked_mul(u64::from(symtab_entry_size))
        .ok_or(NobleNpkgAmxError::Truncated("symtab length"))?;
    let symtab_slice = checked_slice(npkg_bytes, symtab_off, symtab_len, "symtab")?;
    let metadata_bytes = checked_slice(npkg_bytes, metadata_off, metadata_len, "metadata")?;
    let exec_text_bytes = checked_slice(npkg_bytes, exec_text_off, exec_text_len, "exec_text")?;
    let payload_bytes = checked_slice(npkg_bytes, payload_off, payload_len, "payload")?;
    let proof_table_bytes =
        checked_slice(npkg_bytes, proof_table_off, proof_table_len, "proof_table")?;

    if proof_table_bytes.len() < 16 || proof_table_bytes[0..8] != NPTB_MAGIC {
        return Err(NobleNpkgAmxError::BadMagic("NPTB proof table"));
    }

    // Verify ELF64 EM_AARCH64 ET_DYN carrier header
    if payload_bytes.len() < 64 || &payload_bytes[0..4] != b"\x7FELF" {
        return Err(NobleNpkgAmxError::InvalidElf(
            "missing ELF64 magic in payload".into(),
        ));
    }
    if payload_bytes[4] != 2 || payload_bytes[5] != 1 {
        return Err(NobleNpkgAmxError::InvalidElf(
            "expected 64-bit little-endian ELF".into(),
        ));
    }
    let e_type = read_u16_le(payload_bytes, 16)?;
    let e_machine = read_u16_le(payload_bytes, 18)?;
    if e_type != ELF_ET_DYN || e_machine != ELF_EM_AARCH64 {
        return Err(NobleNpkgAmxError::InvalidElf(format!(
            "expected ET_DYN(3)/EM_AARCH64(183), got type={e_type} machine={e_machine}"
        )));
    }

    let mut symbols = Vec::with_capacity(symtab_count as usize);
    for idx in 0..symtab_count as usize {
        let entry = &symtab_slice[idx * NPKG_SYMTAB_ENTRY_BYTES..(idx + 1) * NPKG_SYMTAB_ENTRY_BYTES];
        let name = parse_nul_str(&entry[0..64], "symbol name")?;
        let exec_offset = read_u32_le(entry, 64)? as usize;
        let size_bytes = read_u32_le(entry, 68)? as usize;
        let stack_bound_bytes = read_u32_le(entry, 72)?;
        let isa_profile = parse_nul_str(&entry[80..128], "symbol isa_profile")?;
        if size_bytes == 0 || !exec_offset.is_multiple_of(4) || !size_bytes.is_multiple_of(4) {
            return Err(NobleNpkgAmxError::InvalidSymbol(format!(
                "symbol `{name}` unaligned or empty (off={exec_offset}, len={size_bytes})"
            )));
        }
        let end = exec_offset.checked_add(size_bytes).ok_or_else(|| {
            NobleNpkgAmxError::InvalidSymbol(format!("symbol `{name}` extent overflow"))
        })?;
        if end > exec_text_bytes.len() {
            return Err(NobleNpkgAmxError::InvalidSymbol(format!(
                "symbol `{name}` span [{exec_offset}..{end}) exceeds exec_text {}",
                exec_text_bytes.len()
            )));
        }
        symbols.push(NpkgV3Symbol {
            name,
            isa_profile,
            exec_offset,
            size_bytes,
            stack_bound_bytes,
        });
    }

    let parsed_meta = std::str::from_utf8(metadata_bytes)
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok());
    let borealis_coopmat_spirv_blake3 = parsed_meta.as_ref().and_then(|v| {
        v.get("borealis_coopmat_spirv_blake3")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
    });
    let apple_metal_msl31_nfat_blake3 = parsed_meta.as_ref().and_then(|v| {
        v.get("apple_metal_msl31_nfat_blake3")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
    });
    let blackwell_ptx88_nfat_blake3 = parsed_meta.as_ref().and_then(|v| {
        v.get("blackwell_ptx88_nfat_blake3")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
    });
    let gpu_vcgen_lean_cert_blake3 = parsed_meta.as_ref().and_then(|v| {
        v.get("gpu_vcgen_lean_cert_blake3")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
    });

    Ok(ParsedNpkgV3View {
        flags,
        verification_depth,
        proof_table_count,
        metadata_bytes,
        exec_text_bytes,
        payload_bytes,
        proof_table_bytes,
        symbols,
        borealis_coopmat_spirv_blake3,
        apple_metal_msl31_nfat_blake3,
        blackwell_ptx88_nfat_blake3,
        gpu_vcgen_lean_cert_blake3,
    })
}

/// Pure-core fail-closed parser & SPIR-V magic check for any single- or multi-slice Noble `NFAT` v3
/// Borealis SPIR-V 1.5 accelerator container (`arch_id` in `{6..=15}`).
pub fn parse_nfat_v3_spirv_slice(
    nfat_bytes: &[u8],
    expected_arch_id: u32,
) -> Result<ParsedNfatV3SpirvSlice<'_>, NobleNpkgAmxError> {
    if nfat_bytes.len() < 16 {
        return Err(NobleNpkgAmxError::Truncated("NFAT v3 header"));
    }
    if nfat_bytes[0..8] != NFAT_V3_MAGIC {
        return Err(NobleNpkgAmxError::BadMagic("NFAT v3"));
    }
    let slice_count = read_u32_le(nfat_bytes, 8)? as usize;
    if slice_count == 0 || nfat_bytes[12..16] != [0, 0, 0, 0] {
        return Err(NobleNpkgAmxError::InvalidNfat(
            "expected slice_count >= 1 and zero reserved header bytes".into(),
        ));
    }
    let dir_end = 16usize
        .checked_add(slice_count.checked_mul(64).ok_or_else(|| {
            NobleNpkgAmxError::InvalidNfat("NFAT v3 directory size overflow".into())
        })?)
        .ok_or_else(|| NobleNpkgAmxError::InvalidNfat("NFAT v3 directory offset overflow".into()))?;
    if nfat_bytes.len() < dir_end {
        return Err(NobleNpkgAmxError::Truncated("NFAT v3 directory"));
    }
    for i in 0..slice_count {
        let rec = 16 + i * 64;
        let arch_id = read_u32_le(nfat_bytes, rec)?;
        if arch_id != expected_arch_id {
            continue;
        }
        if nfat_bytes[rec + 4..rec + 8] != [0, 0, 0, 0]
            || nfat_bytes[rec + 24..rec + 32] != [0u8; 8]
        {
            return Err(NobleNpkgAmxError::InvalidNfat(
                "non-zero reserved record bytes".into(),
            ));
        }
        let slice_off = usize::try_from(read_u64_le(nfat_bytes, rec + 8)?)
            .map_err(|_| NobleNpkgAmxError::InvalidNfat("slice_off overflow".into()))?;
        let slice_len = usize::try_from(read_u64_le(nfat_bytes, rec + 16)?)
            .map_err(|_| NobleNpkgAmxError::InvalidNfat("slice_len overflow".into()))?;
        if slice_off < dir_end || !slice_off.is_multiple_of(16) {
            return Err(NobleNpkgAmxError::InvalidNfat(
                "slice_off unaligned or overlaps directory".into(),
            ));
        }
        let slice_end = slice_off
            .checked_add(slice_len)
            .ok_or_else(|| NobleNpkgAmxError::InvalidNfat("slice extent overflow".into()))?;
        if slice_end > nfat_bytes.len() || (slice_count == 1 && slice_end != nfat_bytes.len()) {
            return Err(NobleNpkgAmxError::InvalidNfat(
                "trailing bytes or truncated slice".into(),
            ));
        }
        if slice_count == 1 && nfat_bytes[dir_end..slice_off].iter().any(|&b| b != 0) {
            return Err(NobleNpkgAmxError::InvalidNfat(
                "non-zero padding gap before slice".into(),
            ));
        }
        let spirv_bytes = &nfat_bytes[slice_off..slice_end];
        if spirv_bytes.len() < 20
            || !spirv_bytes.len().is_multiple_of(4)
            || read_u32_le(spirv_bytes, 0)? != SPIRV_MAGIC
        {
            return Err(NobleNpkgAmxError::InvalidNfat(
                "slice payload is not a valid SPIR-V binary".into(),
            ));
        }
        let mut claimed_blake3 = [0u8; 32];
        claimed_blake3.copy_from_slice(&nfat_bytes[rec + 32..rec + 64]);
        return Ok(ParsedNfatV3SpirvSlice {
            arch_id,
            claimed_blake3,
            spirv_bytes,
        });
    }
    Err(NobleNpkgAmxError::InvalidNfat(format!(
        "arch_id={expected_arch_id} not found in {slice_count}-slice NFAT v3"
    )))
}

/// Fail-closed structural verifier for an emitted Noble Apple Metal 3.1 MSL compute slice.
/// Enforces UTF-8, `#include <metal_stdlib>`, `using namespace metal;`, exact entry point
/// signature, exact `[[buffer(0..=expected_storage_buffers)]]` bindings, balanced braces,
/// and forbids inline assembly, preprocessor macros, and `reinterpret_cast`.
pub fn verify_msl31_slice_structure<'a>(
    expected_entry: &str,
    expected_storage_buffers: usize,
    msl_bytes: &'a [u8],
) -> Result<&'a str, NobleNpkgAmxError> {
    let src = std::str::from_utf8(msl_bytes)
        .map_err(|e| NobleNpkgAmxError::InvalidNfat(format!("MSL slice non-utf8: {e}")))?;
    if !src.contains("#include <metal_stdlib>") || !src.contains("using namespace metal;") {
        return Err(NobleNpkgAmxError::InvalidNfat(format!(
            "MSL slice `{expected_entry}` missing metal_stdlib preamble"
        )));
    }
    let entry_pat = format!("kernel void {expected_entry}(");
    if !src.contains(&entry_pat) {
        return Err(NobleNpkgAmxError::InvalidNfat(format!(
            "MSL slice missing expected entry `{entry_pat}`"
        )));
    }
    for idx in 0..=expected_storage_buffers {
        let pat = format!("[[buffer({idx})]]");
        if !src.contains(&pat) {
            return Err(NobleNpkgAmxError::InvalidNfat(format!(
                "MSL slice `{expected_entry}` missing `{pat}`"
            )));
        }
    }
    let extra_pat = format!("[[buffer({})]]", expected_storage_buffers + 1);
    if src.contains(&extra_pat) {
        return Err(NobleNpkgAmxError::InvalidNfat(format!(
            "MSL slice `{expected_entry}` declares unexpected extra `{extra_pat}`"
        )));
    }
    for forbidden in ["asm(", "__asm", "#pragma", "#define", "reinterpret_cast"] {
        if src.contains(forbidden) {
            return Err(NobleNpkgAmxError::InvalidNfat(format!(
                "MSL slice `{expected_entry}` contains forbidden token `{forbidden}`"
            )));
        }
    }
    let open = src.matches('{').count();
    let close = src.matches('}').count();
    if open == 0 || open != close {
        return Err(NobleNpkgAmxError::InvalidNfat(format!(
            "MSL slice `{expected_entry}` unbalanced braces ({open} vs {close})"
        )));
    }
    Ok(src)
}

/// Pure-core fail-closed parser & structural Metal 3.1 MSL verifier for any single- or
/// multi-slice Noble `NFAT` v3 Apple Metal container (`arch_id >= 1000`).
pub fn parse_nfat_v3_metal_slice<'a>(
    nfat_bytes: &'a [u8],
    expected_arch_id: u32,
    expected_entry: &str,
    expected_storage_buffers: usize,
) -> Result<ParsedNfatV3MetalSlice<'a>, NobleNpkgAmxError> {
    if expected_arch_id < NFAT_ARCH_METAL_OFFSET {
        return Err(NobleNpkgAmxError::InvalidNfat(format!(
            "Apple Metal NFAT arch_id={expected_arch_id} below offset {NFAT_ARCH_METAL_OFFSET}"
        )));
    }
    if nfat_bytes.len() < 16 {
        return Err(NobleNpkgAmxError::Truncated("Apple Metal NFAT v3 header"));
    }
    if nfat_bytes[0..8] != NFAT_V3_MAGIC {
        return Err(NobleNpkgAmxError::BadMagic("Apple Metal NFAT v3"));
    }
    let slice_count = read_u32_le(nfat_bytes, 8)? as usize;
    if slice_count == 0 || nfat_bytes[12..16] != [0, 0, 0, 0] {
        return Err(NobleNpkgAmxError::InvalidNfat(
            "expected slice_count >= 1 and zero reserved header bytes".into(),
        ));
    }
    let dir_end = 16usize
        .checked_add(slice_count.checked_mul(64).ok_or_else(|| {
            NobleNpkgAmxError::InvalidNfat("Metal NFAT v3 directory size overflow".into())
        })?)
        .ok_or_else(|| {
            NobleNpkgAmxError::InvalidNfat("Metal NFAT v3 directory offset overflow".into())
        })?;
    if nfat_bytes.len() < dir_end {
        return Err(NobleNpkgAmxError::Truncated("Apple Metal NFAT v3 directory"));
    }
    for i in 0..slice_count {
        let rec = 16 + i * 64;
        let arch_id = read_u32_le(nfat_bytes, rec)?;
        if arch_id != expected_arch_id {
            continue;
        }
        if nfat_bytes[rec + 4..rec + 8] != [0, 0, 0, 0]
            || nfat_bytes[rec + 24..rec + 32] != [0u8; 8]
        {
            return Err(NobleNpkgAmxError::InvalidNfat(
                "non-zero reserved record bytes in Metal NFAT v3".into(),
            ));
        }
        let slice_off = usize::try_from(read_u64_le(nfat_bytes, rec + 8)?)
            .map_err(|_| NobleNpkgAmxError::InvalidNfat("slice_off overflow".into()))?;
        let slice_len = usize::try_from(read_u64_le(nfat_bytes, rec + 16)?)
            .map_err(|_| NobleNpkgAmxError::InvalidNfat("slice_len overflow".into()))?;
        if slice_off < dir_end || !slice_off.is_multiple_of(16) {
            return Err(NobleNpkgAmxError::InvalidNfat(
                "Metal slice_off unaligned or overlaps directory".into(),
            ));
        }
        let slice_end = slice_off
            .checked_add(slice_len)
            .ok_or_else(|| NobleNpkgAmxError::InvalidNfat("Metal slice extent overflow".into()))?;
        if slice_end > nfat_bytes.len() || (slice_count == 1 && slice_end != nfat_bytes.len()) {
            return Err(NobleNpkgAmxError::InvalidNfat(
                "trailing bytes or truncated Metal slice".into(),
            ));
        }
        let payload = &nfat_bytes[slice_off..slice_end];
        let msl_source =
            verify_msl31_slice_structure(expected_entry, expected_storage_buffers, payload)?;
        let mut claimed_blake3 = [0u8; 32];
        claimed_blake3.copy_from_slice(&nfat_bytes[rec + 32..rec + 64]);
        return Ok(ParsedNfatV3MetalSlice {
            arch_id,
            claimed_blake3,
            msl_source,
        });
    }
    Err(NobleNpkgAmxError::InvalidNfat(format!(
        "Apple Metal arch_id={expected_arch_id} not found in {slice_count}-slice NFAT v3"
    )))
}

/// Fail-closed structural verifier for an emitted Noble Blackwell PTX 8.8 `sm_121a` compute slice.
pub fn verify_ptx88_slice_structure<'a>(
    expected_entry: &str,
    ptx_bytes: &'a [u8],
) -> Result<&'a str, NobleNpkgAmxError> {
    let src = std::str::from_utf8(ptx_bytes)
        .map_err(|e| NobleNpkgAmxError::InvalidNfat(format!("PTX slice non-utf8: {e}")))?;
    if !src.contains(".version ")
        || !src.contains(".target sm_121a")
        || !src.contains(".address_size 64")
    {
        return Err(NobleNpkgAmxError::InvalidNfat(format!(
            "PTX slice `{expected_entry}` missing .version/.target sm_121a/.address_size 64"
        )));
    }
    let entry_pat = format!(".visible .entry {expected_entry}(");
    if !src.contains(&entry_pat) {
        return Err(NobleNpkgAmxError::InvalidNfat(format!(
            "PTX slice missing expected `{entry_pat}`"
        )));
    }
    if !src.contains("ret;") {
        return Err(NobleNpkgAmxError::InvalidNfat(format!(
            "PTX slice `{expected_entry}` missing terminating ret;"
        )));
    }
    let open = src.matches('{').count();
    let close = src.matches('}').count();
    if open == 0 || open != close {
        return Err(NobleNpkgAmxError::InvalidNfat(format!(
            "PTX slice `{expected_entry}` unbalanced braces ({open} vs {close})"
        )));
    }
    Ok(src)
}

/// Pure-core fail-closed parser & structural Blackwell PTX 8.8 verifier for any single- or
/// multi-slice Noble `NFAT` v3 Blackwell PTX container (`arch_id >= 2000`).
pub fn parse_nfat_v3_ptx_slice<'a>(
    nfat_bytes: &'a [u8],
    expected_arch_id: u32,
    expected_entry: &str,
) -> Result<ParsedNfatV3PtxSlice<'a>, NobleNpkgAmxError> {
    if expected_arch_id < NFAT_ARCH_PTX_OFFSET {
        return Err(NobleNpkgAmxError::InvalidNfat(format!(
            "Blackwell PTX NFAT arch_id={expected_arch_id} below offset {NFAT_ARCH_PTX_OFFSET}"
        )));
    }
    if nfat_bytes.len() < 16 {
        return Err(NobleNpkgAmxError::Truncated("Blackwell PTX NFAT v3 header"));
    }
    if nfat_bytes[0..8] != NFAT_V3_MAGIC {
        return Err(NobleNpkgAmxError::BadMagic("Blackwell PTX NFAT v3"));
    }
    let slice_count = read_u32_le(nfat_bytes, 8)? as usize;
    if slice_count == 0 || nfat_bytes[12..16] != [0, 0, 0, 0] {
        return Err(NobleNpkgAmxError::InvalidNfat(
            "expected slice_count >= 1 and zero reserved header bytes".into(),
        ));
    }
    let dir_end = 16usize
        .checked_add(slice_count.checked_mul(64).ok_or_else(|| {
            NobleNpkgAmxError::InvalidNfat("PTX NFAT v3 directory size overflow".into())
        })?)
        .ok_or_else(|| {
            NobleNpkgAmxError::InvalidNfat("PTX NFAT v3 directory offset overflow".into())
        })?;
    if nfat_bytes.len() < dir_end {
        return Err(NobleNpkgAmxError::Truncated("Blackwell PTX NFAT v3 directory"));
    }
    for i in 0..slice_count {
        let rec = 16 + i * 64;
        let arch_id = read_u32_le(nfat_bytes, rec)?;
        if arch_id != expected_arch_id {
            continue;
        }
        if nfat_bytes[rec + 4..rec + 8] != [0, 0, 0, 0]
            || nfat_bytes[rec + 24..rec + 32] != [0u8; 8]
        {
            return Err(NobleNpkgAmxError::InvalidNfat(
                "non-zero reserved record bytes in PTX NFAT v3".into(),
            ));
        }
        let slice_off = usize::try_from(read_u64_le(nfat_bytes, rec + 8)?)
            .map_err(|_| NobleNpkgAmxError::InvalidNfat("slice_off overflow".into()))?;
        let slice_len = usize::try_from(read_u64_le(nfat_bytes, rec + 16)?)
            .map_err(|_| NobleNpkgAmxError::InvalidNfat("slice_len overflow".into()))?;
        if slice_off < dir_end || !slice_off.is_multiple_of(16) {
            return Err(NobleNpkgAmxError::InvalidNfat(
                "PTX slice_off unaligned or overlaps directory".into(),
            ));
        }
        let slice_end = slice_off
            .checked_add(slice_len)
            .ok_or_else(|| NobleNpkgAmxError::InvalidNfat("PTX slice extent overflow".into()))?;
        if slice_end > nfat_bytes.len() || (slice_count == 1 && slice_end != nfat_bytes.len()) {
            return Err(NobleNpkgAmxError::InvalidNfat(
                "trailing bytes or truncated PTX slice".into(),
            ));
        }
        let payload = &nfat_bytes[slice_off..slice_end];
        let ptx_source = verify_ptx88_slice_structure(expected_entry, payload)?;
        let mut claimed_blake3 = [0u8; 32];
        claimed_blake3.copy_from_slice(&nfat_bytes[rec + 32..rec + 64]);
        return Ok(ParsedNfatV3PtxSlice {
            arch_id,
            claimed_blake3,
            ptx_source,
        });
    }
    Err(NobleNpkgAmxError::InvalidNfat(format!(
        "Blackwell PTX arch_id={expected_arch_id} not found in {slice_count}-slice NFAT v3"
    )))
}

/// W^X RX-sealed Apple M2 Ultra AMX v2 microkernel loader bound to an admitted Noble `.npkg` v3.
#[cfg(target_arch = "aarch64")]
pub struct NobleAdmittedAmxV2 {
    rx_base: *mut libc::c_void,
    map_len: usize,
    lut_offset: usize,
    xnor_offset: usize,
}

#[cfg(target_arch = "aarch64")]
// SAFETY: Sealed `PROT_READ | PROT_EXEC` mapping is immutable and both AMX v2 kernels are
// stateless 0-byte-stack pure functions safe to invoke concurrently across independent AMX clusters.
unsafe impl Send for NobleAdmittedAmxV2 {}
#[cfg(target_arch = "aarch64")]
// SAFETY: See `Send` above.
unsafe impl Sync for NobleAdmittedAmxV2 {}

#[cfg(target_arch = "aarch64")]
impl NobleAdmittedAmxV2 {
    /// Parse an already-admitted Noble `.npkg` v3 container, seal its AArch64 `exec_text`
    /// W^X (`PROT_READ | PROT_EXEC`), and resolve `amx_v2_int4_lut_i32_tile` +
    /// `amx_v2_xnor_1bit_i32_tile` symtab offsets.
    ///
    /// # Safety
    /// Caller must have verified cryptographic admission (LMS/HSS signature + `#![no_std]`
    /// `NoStdLeanKernel` CIC replay via `noble-verify-core::verify_npkg_v3_and_admit`) and
    /// confirmed Apple AMX v2 hardware support on the host CPU.
    pub unsafe fn seal_rx_from_admitted_npkg_v3(
        npkg_bytes: &[u8],
    ) -> Result<Self, NobleNpkgAmxError> {
        let view = parse_npkg_v3_structure(npkg_bytes)?;
        let lut_sym = view
            .symbols
            .iter()
            .find(|s| s.name == SYM_AMX_V2_INT4_LUT && s.stack_bound_bytes == 0)
            .ok_or_else(|| {
                NobleNpkgAmxError::InvalidSymbol(format!("missing `{SYM_AMX_V2_INT4_LUT}`"))
            })?;
        let xnor_sym = view
            .symbols
            .iter()
            .find(|s| s.name == SYM_AMX_V2_XNOR_1BIT && s.stack_bound_bytes == 0)
            .ok_or_else(|| {
                NobleNpkgAmxError::InvalidSymbol(format!("missing `{SYM_AMX_V2_XNOR_1BIT}`"))
            })?;

        let page_size = 16_384usize;
        let map_len = view.exec_text_bytes.len().div_ceil(page_size) * page_size;
        // SAFETY: Anonymous private RW mapping followed by exact copy and W^X transition to RX.
        let mem = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                map_len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        if mem == libc::MAP_FAILED {
            let err = std::io::Error::last_os_error().raw_os_error().unwrap_or(-1);
            return Err(NobleNpkgAmxError::OsMapFailed(err));
        }
        // SAFETY: `mem` has `map_len >= view.exec_text_bytes.len()` writable bytes.
        unsafe {
            std::ptr::copy_nonoverlapping(
                view.exec_text_bytes.as_ptr(),
                mem.cast::<u8>(),
                view.exec_text_bytes.len(),
            );
            if libc::mprotect(mem, map_len, libc::PROT_READ | libc::PROT_EXEC) != 0 {
                let err = std::io::Error::last_os_error().raw_os_error().unwrap_or(-1);
                libc::munmap(mem, map_len);
                return Err(NobleNpkgAmxError::OsMapFailed(err));
            }
        }
        Ok(Self {
            rx_base: mem,
            map_len,
            lut_offset: lut_sym.exec_offset,
            xnor_offset: xnor_sym.exec_offset,
        })
    }

    /// Invoke the W^X-sealed `amx_v2_int4_lut_i32_tile` (`16x64` `i32`) kernel.
    ///
    /// # Safety
    /// Caller must satisfy alignment (`a_panel` 128B, `b_panel` 256B, `lut_64b` 64B,
    /// `z_out_4096b` 128B) and buffer lengths for `k_octs`.
    pub unsafe fn call_int4_lut_i32_tile(
        &self,
        a_panel: *const i8,
        b_panel: *const u8,
        lut_64b: *const i8,
        z_out_4096b: *mut i32,
        k_octs: u64,
    ) -> Result<(), NobleNpkgAmxError> {
        type LutFn = unsafe extern "C" fn(*const i8, *const u8, *const i8, *mut i32, u64) -> i64;
        // SAFETY: `lut_offset` was validated 4-byte aligned within `rx_base[..map_len]`.
        let f: LutFn = unsafe { std::mem::transmute(self.rx_base.cast::<u8>().add(self.lut_offset)) };
        // SAFETY: Caller guarantees buffer alignment and lengths.
        let rc = unsafe { f(a_panel, b_panel, lut_64b, z_out_4096b, k_octs) };
        if rc == 0 {
            Ok(())
        } else {
            Err(NobleNpkgAmxError::RuntimeGuard(rc))
        }
    }

    /// Invoke the W^X-sealed `amx_v2_xnor_1bit_i32_tile` (`32x32` `i32`) kernel.
    ///
    /// # Safety
    /// Caller must satisfy alignment (`a_quads` 256B, `b_quads` 256B, `z_out_4096b` 128B)
    /// and buffer lengths for `k_quads`.
    pub unsafe fn call_xnor_1bit_i32_tile(
        &self,
        a_quads: *const u16,
        b_quads: *const u16,
        z_out_4096b: *mut i32,
        k_quads: u64,
    ) -> Result<(), NobleNpkgAmxError> {
        type XnorFn = unsafe extern "C" fn(*const u16, *const u16, *mut i32, u64) -> i64;
        // SAFETY: `xnor_offset` was validated 4-byte aligned within `rx_base[..map_len]`.
        let f: XnorFn =
            unsafe { std::mem::transmute(self.rx_base.cast::<u8>().add(self.xnor_offset)) };
        // SAFETY: Caller guarantees buffer alignment and lengths.
        let rc = unsafe { f(a_quads, b_quads, z_out_4096b, k_quads) };
        if rc == 0 {
            Ok(())
        } else {
            Err(NobleNpkgAmxError::RuntimeGuard(rc))
        }
    }
}

#[cfg(target_arch = "aarch64")]
impl Drop for NobleAdmittedAmxV2 {
    fn drop(&mut self) {
        // SAFETY: `rx_base` was returned by `mmap` with length `map_len`.
        unsafe {
            libc::munmap(self.rx_base, self.map_len);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_npkg_v3() -> Vec<u8> {
        let mut symtab = vec![0u8; 2 * NPKG_SYMTAB_ENTRY_BYTES];
        symtab[0..SYM_AMX_V2_INT4_LUT.len()].copy_from_slice(SYM_AMX_V2_INT4_LUT.as_bytes());
        symtab[64..68].copy_from_slice(&0u32.to_le_bytes());
        symtab[68..72].copy_from_slice(&8u32.to_le_bytes());
        symtab[80..92].copy_from_slice(b"aarch64-neon");
        let s1 = NPKG_SYMTAB_ENTRY_BYTES;
        symtab[s1..s1 + SYM_AMX_V2_XNOR_1BIT.len()]
            .copy_from_slice(SYM_AMX_V2_XNOR_1BIT.as_bytes());
        symtab[s1 + 64..s1 + 68].copy_from_slice(&8u32.to_le_bytes());
        symtab[s1 + 68..s1 + 72].copy_from_slice(&8u32.to_le_bytes());
        symtab[s1 + 80..s1 + 92].copy_from_slice(b"aarch64-neon");

        let meta = br#"{"borealis_coopmat_spirv_blake3":"520a70c84f60cf226b8a90afdf1317f45890d5a5b678073b6c81bb68c7638176","apple_metal_msl31_nfat_blake3":"8610cd64869938d872dd042ae6ccb46be74cb9719db3a351b1b24fc9ada5fdf1"}"#;
        let exec_text = [0u8; 16];
        let mut elf = vec![0u8; 64];
        elf[0..4].copy_from_slice(b"\x7FELF");
        elf[4] = 2;
        elf[5] = 1;
        elf[16..18].copy_from_slice(&ELF_ET_DYN.to_le_bytes());
        elf[18..20].copy_from_slice(&ELF_EM_AARCH64.to_le_bytes());
        let mut nptb = vec![0u8; 32];
        nptb[0..8].copy_from_slice(&NPTB_MAGIC);

        let symtab_off = NPKG_V3_HEADER_BYTES;
        let meta_off = symtab_off + symtab.len();
        let exec_off = 4096usize;
        let payload_off = 8192usize;
        let pt_off = payload_off + elf.len();
        let total = pt_off + nptb.len();

        let mut buf = vec![0u8; total];
        buf[0..8].copy_from_slice(&NPKG_V3_MAGIC);
        buf[8..12].copy_from_slice(&3u32.to_le_bytes());
        buf[12..16].copy_from_slice(
            &(NPKG_FLAG_HAS_EXEC_TEXT | NPKG_FLAG_HAS_PROOF_TABLE).to_le_bytes(),
        );
        buf[144..152].copy_from_slice(&(symtab_off as u64).to_le_bytes());
        buf[152..156].copy_from_slice(&2u32.to_le_bytes());
        buf[156..160].copy_from_slice(&(NPKG_SYMTAB_ENTRY_BYTES as u32).to_le_bytes());
        buf[160..168].copy_from_slice(&(meta_off as u64).to_le_bytes());
        buf[168..176].copy_from_slice(&(meta.len() as u64).to_le_bytes());
        buf[176..184].copy_from_slice(&(payload_off as u64).to_le_bytes());
        buf[184..192].copy_from_slice(&(elf.len() as u64).to_le_bytes());
        buf[192..200].copy_from_slice(&(exec_off as u64).to_le_bytes());
        buf[200..208].copy_from_slice(&(exec_text.len() as u64).to_le_bytes());
        buf[240..248].copy_from_slice(&(total as u64).to_le_bytes());
        buf[512..520].copy_from_slice(&(pt_off as u64).to_le_bytes());
        buf[520..528].copy_from_slice(&(nptb.len() as u64).to_le_bytes());
        buf[528..532].copy_from_slice(&2u32.to_le_bytes());
        buf[536..540].copy_from_slice(&NPKG_V3_DEPTH_SPEC_VERIFIED.to_le_bytes());

        buf[symtab_off..symtab_off + symtab.len()].copy_from_slice(&symtab);
        buf[meta_off..meta_off + meta.len()].copy_from_slice(meta);
        buf[exec_off..exec_off + exec_text.len()].copy_from_slice(&exec_text);
        buf[payload_off..payload_off + elf.len()].copy_from_slice(&elf);
        buf[pt_off..pt_off + nptb.len()].copy_from_slice(&nptb);
        buf
    }

    #[test]
    fn parse_npkg_v3_and_fail_closed_tamper_controls() {
        let valid = synthetic_npkg_v3();
        let view = parse_npkg_v3_structure(&valid).expect("valid .npkg v3 must parse");
        assert_eq!(view.symbols.len(), 2);
        assert_eq!(view.symbols[0].name, SYM_AMX_V2_INT4_LUT);
        assert_eq!(view.symbols[1].name, SYM_AMX_V2_XNOR_1BIT);
        assert_eq!(
            view.borealis_coopmat_spirv_blake3.as_deref(),
            Some("520a70c84f60cf226b8a90afdf1317f45890d5a5b678073b6c81bb68c7638176")
        );
        assert_eq!(
            view.apple_metal_msl31_nfat_blake3.as_deref(),
            Some("8610cd64869938d872dd042ae6ccb46be74cb9719db3a351b1b24fc9ada5fdf1")
        );

        let mut bad_magic = valid.clone();
        bad_magic[4] = 2;
        assert!(matches!(
            parse_npkg_v3_structure(&bad_magic),
            Err(NobleNpkgAmxError::BadMagic(_))
        ));

        let mut bad_elf = valid.clone();
        bad_elf[8192 + 18] = 62; // EM_X86_64 instead of EM_AARCH64
        assert!(matches!(
            parse_npkg_v3_structure(&bad_elf),
            Err(NobleNpkgAmxError::InvalidElf(_))
        ));
    }

    #[test]
    fn parse_nfat_v3_spirv_slice_roundtrip_and_tamper() {
        let mut spv = vec![0u8; 24];
        spv[0..4].copy_from_slice(&SPIRV_MAGIC.to_le_bytes());
        let mut nfat = vec![0u8; 80 + spv.len()];
        nfat[0..8].copy_from_slice(&NFAT_V3_MAGIC);
        nfat[8..12].copy_from_slice(&1u32.to_le_bytes());
        nfat[16..20].copy_from_slice(&NFAT_ARCH_BOREALIS_COOPMAT_32X32.to_le_bytes());
        nfat[24..32].copy_from_slice(&80u64.to_le_bytes());
        nfat[32..40].copy_from_slice(&(spv.len() as u64).to_le_bytes());
        nfat[80..].copy_from_slice(&spv);

        let parsed = parse_nfat_v3_spirv_slice(&nfat, NFAT_ARCH_BOREALIS_COOPMAT_32X32)
            .expect("valid nfat v3 must parse");
        assert_eq!(parsed.spirv_bytes, &spv[..]);

        assert!(parse_nfat_v3_spirv_slice(&nfat, NFAT_ARCH_BOREALIS_COOPMAT_8X8).is_err());
        let mut bad_spv = nfat;
        bad_spv[80] ^= 0xFF;
        assert!(parse_nfat_v3_spirv_slice(&bad_spv, NFAT_ARCH_BOREALIS_COOPMAT_32X32).is_err());
    }

    #[test]
    fn parse_nfat_v3_metal_slice_roundtrip_and_fail_closed_controls() {
        let msl = b"#include <metal_stdlib>\nusing namespace metal;\nkernel void noble_swiglu(\n    device float* b_g [[buffer(0)]],\n    device float* b_u [[buffer(1)]],\n    device float* b_o [[buffer(2)]],\n    constant uint* pc [[buffer(3)]]) { (void)b_g; (void)b_u; (void)b_o; (void)pc; }\n";
        let arch = metal_arch_id(NFAT_ARCH_BOREALIS_SWIGLU);
        let mut nfat = vec![0u8; 80 + msl.len()];
        nfat[0..8].copy_from_slice(&NFAT_V3_MAGIC);
        nfat[8..12].copy_from_slice(&1u32.to_le_bytes());
        nfat[16..20].copy_from_slice(&arch.to_le_bytes());
        nfat[24..32].copy_from_slice(&80u64.to_le_bytes());
        nfat[32..40].copy_from_slice(&(msl.len() as u64).to_le_bytes());
        nfat[80..].copy_from_slice(msl);

        let parsed = parse_nfat_v3_metal_slice(&nfat, arch, "noble_swiglu", 3)
            .expect("valid metal nfat v3 slice must parse");
        assert_eq!(parsed.arch_id, 1013);
        assert!(parsed.msl_source.contains("kernel void noble_swiglu("));

        // Fail-closed controls: arch < 1000, wrong entry name, wrong buffer count, forbidden asm
        assert!(parse_nfat_v3_metal_slice(&nfat, NFAT_ARCH_BOREALIS_SWIGLU, "noble_swiglu", 3).is_err());
        assert!(parse_nfat_v3_metal_slice(&nfat, arch, "wrong_entry", 3).is_err());
        assert!(parse_nfat_v3_metal_slice(&nfat, arch, "noble_swiglu", 2).is_err());
        assert!(verify_msl31_slice_structure(
            "noble_swiglu",
            3,
            b"#include <metal_stdlib>\nusing namespace metal;\nkernel void noble_swiglu(device float* a [[buffer(0)]], device float* b [[buffer(1)]], device float* c [[buffer(2)]], constant uint* pc [[buffer(3)]]) { asm(\"nop\"); }\n"
        )
        .is_err());
    }
}
