// SPDX-License-Identifier: Apache-2.0

//! Fail-closed startup admission of Noble `.npkg` v3 (Lean 4.35 `#![no_std]` `NoStdLeanKernel`
//! CIC replay + SP 800-208 LMS signature) + 10-shader Borealis `NFAT` v3 bundle + live `aarch64`
//! W^X RX Apple AMX v2 silicon self-test.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Instant;

use noble_verify_core::lean_kernel_nostd::{
    checkpoint_base_env, BaseCheckpointRoots, DeltaCodeBinding, KernelCheckLimits,
};
use noble_verify_core::npkg_core::NpkgCoreIsaProfile;
use noble_verify_core::npkg_v3_core::{
    verify_npkg_v3_and_admit, NpkgV3AdmissionPolicy, NpkgV3Auth, ReleaseKeyCustodyProfile,
};
use noble_verify_core::option_b_dag::{ByteListLayout, OptionBNoStdExprAst};
use noble_verify_core::pqc_lms::{LmsPublicKey, LmsSignature};
use onix_darwin_core::noble_npkg_amx::{
    parse_nfat_v3_spirv_slice, parse_npkg_v3_structure, NFAT_ARCH_BOREALIS_ARGMAX_F32,
    NFAT_ARCH_BOREALIS_ARGMAX_VEC4_F32, NFAT_ARCH_BOREALIS_BF16_GEMV_VEC4,
    NFAT_ARCH_BOREALIS_COOPMAT_32X32, NFAT_ARCH_BOREALIS_COOPMAT_8X8,
    NFAT_ARCH_BOREALIS_COOPMAT_Q4, NFAT_ARCH_BOREALIS_COOPMAT_Q4_GEMM_BATCH16_F32,
    NFAT_ARCH_BOREALIS_EMBED_Q4, NFAT_ARCH_BOREALIS_GQA_ATTN_DECODE,
    NFAT_ARCH_BOREALIS_GQA_ATTN_FLASH8_D64, NFAT_ARCH_BOREALIS_GQA_ATTN_FLASH8_Q4KV_BATCH_D128,
    NFAT_ARCH_BOREALIS_GQA_ATTN_FLASH8_Q4KV_D128, NFAT_ARCH_BOREALIS_GQA_ATTN_FLASH8_VEC4,
    NFAT_ARCH_BOREALIS_KV_QUANT_Q4_WRITE, NFAT_ARCH_BOREALIS_MLA_ATTN_FLASH8_D192_V128,
    NFAT_ARCH_BOREALIS_MLA_ATTN_FLASH8_Q4KV_BATCH_D192_V128,
    NFAT_ARCH_BOREALIS_MLA_KV_NORM_ROPE_LATENT_WRITE,
    NFAT_ARCH_BOREALIS_MLA_LATENT_ATTN_FLASH8_D576, NFAT_ARCH_BOREALIS_MLA_QK_ROPE_D192_KV_PACK,
    NFAT_ARCH_BOREALIS_MLA_Q_ABSORB_ROPE_D576, NFAT_ARCH_BOREALIS_MLA_V_ABSORB_BF16,
    NFAT_ARCH_BOREALIS_MOE_FUSED_DOWN_REDUCE_Q2, NFAT_ARCH_BOREALIS_MOE_FUSED_DOWN_REDUCE_Q4,
    NFAT_ARCH_BOREALIS_MOE_FUSED_GATE_UP_SWIGLU_Q2,
    NFAT_ARCH_BOREALIS_MOE_FUSED_GATE_UP_SWIGLU_Q4, NFAT_ARCH_BOREALIS_MOE_Q4_GEMV_UVEC4_BF16,
    NFAT_ARCH_BOREALIS_MOE_TOPK_ROUTER_F32, NFAT_ARCH_BOREALIS_Q2_GEMV_UVEC4_BF16,
    NFAT_ARCH_BOREALIS_Q4_FUSED_GATE_UP_SWIGLU_1ROW_UVEC4,
    NFAT_ARCH_BOREALIS_Q4_FUSED_GATE_UP_SWIGLU_8LANE_UVEC4,
    NFAT_ARCH_BOREALIS_Q4_FUSED_GATE_UP_SWIGLU_UVEC4, NFAT_ARCH_BOREALIS_Q4_GEMM_BATCH16_UVEC4_BF16,
    NFAT_ARCH_BOREALIS_Q4_GEMM_BATCH_UVEC4_BF16, NFAT_ARCH_BOREALIS_Q4_GEMM_PREFILL4_UVEC4,
    NFAT_ARCH_BOREALIS_Q4_GEMV_BF16, NFAT_ARCH_BOREALIS_Q4_GEMV_UVEC4_16LANE,
    NFAT_ARCH_BOREALIS_Q4_GEMV_UVEC4_2ROW, NFAT_ARCH_BOREALIS_Q4_GEMV_UVEC4_32LANE,
    NFAT_ARCH_BOREALIS_Q4_GEMV_UVEC4_4ROW, NFAT_ARCH_BOREALIS_Q4_GEMV_UVEC4_8LANE,
    NFAT_ARCH_BOREALIS_Q4_GEMV_UVEC4_8LANE_2ROW, NFAT_ARCH_BOREALIS_Q8_GEMV_BF16,
    NFAT_ARCH_BOREALIS_QK_NORM_ROPE_KV, NFAT_ARCH_BOREALIS_RESIDUAL_RMSNORM_VEC4_BF16,
    NFAT_ARCH_BOREALIS_RMSNORM_BATCH_VEC4_BF16, NFAT_ARCH_BOREALIS_RMSNORM_BF16,
    NFAT_ARCH_BOREALIS_RMSNORM_REG_VEC4_4096_BF16, NFAT_ARCH_BOREALIS_RMSNORM_REG_VEC4_BF16,
    NFAT_ARCH_BOREALIS_RMSNORM_VEC4_BF16, NFAT_ARCH_BOREALIS_ROPE_KV_NONORM_D128,
    NFAT_ARCH_BOREALIS_SPEC_VERIFY_ARGMAX_BATCH4_F32, NFAT_ARCH_BOREALIS_SWIGLU,
    NFAT_ARCH_BOREALIS_TERNARY158_GEMV_UVEC4_BF16, SYM_AMX_V2_INT4_LUT, SYM_AMX_V2_XNOR_1BIT,
};
use serde::Serialize;

const AMX_V2_KERNEL_VALID_PRED: &str = "NobleAmxV2.amxKernelWordsValid";
const AMX_V2_LUT_CODE_DEF: &str = "NobleAmxV2.amxInt4LutCode";
const AMX_V2_XNOR_CODE_DEF: &str = "NobleAmxV2.amxXnor1BitCode";

#[derive(Clone, Debug, Serialize)]
pub(crate) struct ShaderSliceAttestation {
    pub(crate) arch_id: u32,
    pub(crate) bytes: usize,
    pub(crate) sha_b3_hex: String,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct NobleAdmissionAttestation {
    pub(crate) noble_admitted: bool,
    pub(crate) npkg_v3_bytes: usize,
    pub(crate) npkg_v3_blake3: String,
    pub(crate) nfat_v3_bytes: usize,
    pub(crate) nfat_v3_blake3: String,
    pub(crate) lms_pinned_nfat_match: bool,
    pub(crate) lean4_replay_ms: f64,
    pub(crate) lean4_replayed_symbols: usize,
    pub(crate) lean4_axioms_standard_only: bool,
    pub(crate) tamper_self_test_rejected: bool,
    pub(crate) amx_wx_rx_executed: bool,
    pub(crate) amx_wx_int4_lut_max_abs_err: i64,
    pub(crate) amx_wx_xnor_1bit_max_abs_err: i64,
    pub(crate) shaders: Vec<ShaderSliceAttestation>,
}

pub(crate) struct AdmittedNobleBundle {
    pub(crate) attestation: NobleAdmissionAttestation,
    pub(crate) spirv_by_arch: BTreeMap<u32, Vec<u8>>,
}

fn mk_amx_valid_stmt(code_def: &str) -> OptionBNoStdExprAst {
    OptionBNoStdExprAst::app_chain(
        OptionBNoStdExprAst::Const("Eq".to_string()),
        vec![
            OptionBNoStdExprAst::Const("Bool".to_string()),
            OptionBNoStdExprAst::app_chain(
                OptionBNoStdExprAst::Const(AMX_V2_KERNEL_VALID_PRED.to_string()),
                vec![OptionBNoStdExprAst::Const(code_def.to_string())],
            ),
            OptionBNoStdExprAst::Const("Bool.true".to_string()),
        ],
    )
}

fn read_32(path: &Path) -> Result<[u8; 32], String> {
    let v = std::fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    if v.len() != 32 {
        return Err(format!("{} expected 32 bytes, got {}", path.display(), v.len()));
    }
    let mut out = [0u8; 32];
    out.copy_from_slice(&v);
    Ok(out)
}

/// Fail-closed cryptographic, Lean 4.35 CIC, and native AArch64 W^X AMX v2 admission.
pub fn admit_noble_bundle(bundle_dir: &Path) -> Result<AdmittedNobleBundle, String> {
    let npkg_bytes = std::fs::read(bundle_dir.join("noble_qwen3_m2_ultra.npkg"))
        .map_err(|e| format!("read .npkg v3: {e}"))?;
    let nfat_bytes = std::fs::read(bundle_dir.join("noble_qwen3_borealis.nfat3"))
        .map_err(|e| format!("read .nfat3: {e}"))?;
    let base_ndjson = std::fs::read(bundle_dir.join("base_checkpoint.ndjson"))
        .map_err(|e| format!("read base_checkpoint.ndjson: {e}"))?;
    let pk_bytes = std::fs::read(bundle_dir.join("lms_pubkey.bin"))
        .map_err(|e| format!("read lms_pubkey.bin: {e}"))?;
    let sig_bytes = std::fs::read(bundle_dir.join("lms_sig.bin"))
        .map_err(|e| format!("read lms_sig.bin: {e}"))?;
    let lut_pin = read_32(&bundle_dir.join("lut_meaning_pin.bin"))?;
    let xnor_pin = read_32(&bundle_dir.join("xnor_meaning_pin.bin"))?;

    let limits = KernelCheckLimits {
        max_steps: 40_000_000,
        max_depth: 512,
        max_expr_nodes: 2_000_000,
        max_decls: 100_000,
    };
    let checkpoint = checkpoint_base_env(
        &base_ndjson,
        BaseCheckpointRoots::AllDeclsInDag,
        64 * 1024 * 1024,
        &limits,
    )
    .map_err(|e| format!("checkpoint Lean 4.35 base env: {e}"))?;

    let pk = LmsPublicKey::from_bytes(&pk_bytes).map_err(|e| format!("parse LMS pubkey: {e}"))?;
    let sig = LmsSignature::from_bytes(&sig_bytes).map_err(|e| format!("parse LMS sig: {e}"))?;

    let isa = NpkgCoreIsaProfile::Aarch64Neon.as_str().to_string();
    let mut stmts = BTreeMap::new();
    stmts.insert((isa.clone(), SYM_AMX_V2_INT4_LUT.to_string()), mk_amx_valid_stmt(AMX_V2_LUT_CODE_DEF));
    stmts.insert((isa.clone(), SYM_AMX_V2_XNOR_1BIT.to_string()), mk_amx_valid_stmt(AMX_V2_XNOR_CODE_DEF));

    let mut bindings = BTreeMap::new();
    bindings.insert(
        (isa.clone(), SYM_AMX_V2_INT4_LUT.to_string()),
        DeltaCodeBinding {
            code_def: AMX_V2_LUT_CODE_DEF.to_string(),
            code_layout: ByteListLayout::ChunkedListU8,
            meaning_closure_blake3: lut_pin,
        },
    );
    bindings.insert(
        (isa.clone(), SYM_AMX_V2_XNOR_1BIT.to_string()),
        DeltaCodeBinding {
            code_def: AMX_V2_XNOR_CODE_DEF.to_string(),
            code_layout: ByteListLayout::ChunkedListU8,
            meaning_closure_blake3: xnor_pin,
        },
    );

    let policy = NpkgV3AdmissionPolicy {
        base_checkpoint: &checkpoint,
        expected_symbol_spec_ids: None,
        expected_statements: &stmts,
        symbol_bindings: &bindings,
        limits,
    };
    let auth = NpkgV3Auth::PinnedLmsSignatureV3 {
        pubkey: &pk,
        signature: &sig,
        custody: ReleaseKeyCustodyProfile::ProductionRelease,
    };

    // 1. REAL #![no_std] NoStdLeanKernel CIC replay + SP 800-208 LMS verification
    let t0 = Instant::now();
    let admitted = verify_npkg_v3_and_admit(&npkg_bytes, &auth, &policy)
        .map_err(|e| format!("FAIL-CLOSED: .npkg v3 admission rejected: {e}"))?;
    let lean4_replay_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let view = admitted.view();
    if !(view.admitted() && view.spec_verified() && view.code_bound() && view.authenticated()) {
        return Err("FAIL-CLOSED: .npkg v3 view flags incomplete".into());
    }
    let mut standard_only = true;
    for rec in view.replayed_symbols() {
        let used = rec
            .kernel_report()
            .target_axioms_used()
            .ok_or_else(|| "missing target axioms report".to_string())?;
        for ax in used {
            if !matches!(ax.as_str(), "propext" | "Classical.choice" | "Quot.sound") {
                standard_only = false;
            }
        }
    }
    if !standard_only {
        return Err("FAIL-CLOSED: non-standard Lean axiom detected".into());
    }

    // 2. Live 1-byte tamper self-test (proves admission is live, not stubbed)
    let mut tampered = npkg_bytes.clone();
    let mid = tampered.len() / 2;
    tampered[mid] ^= 0x01;
    let tamper_rejected = verify_npkg_v3_and_admit(&tampered, &auth, &policy).is_err();
    if !tamper_rejected {
        return Err("FAIL-CLOSED: tamper self-test failed to reject mutated .npkg v3".into());
    }

    // 3. Cross-check LMS-authenticated metadata pin against noble_qwen3_borealis.nfat3 BLAKE3
    let parsed_npkg = parse_npkg_v3_structure(&npkg_bytes)
        .map_err(|e| format!("onix-darwin-core parse_npkg_v3_structure: {e}"))?;
    let pinned_nfat_hex = parsed_npkg
        .borealis_coopmat_spirv_blake3
        .ok_or_else(|| "FAIL-CLOSED: .npkg v3 missing LMS-pinned NFAT BLAKE3".to_string())?;
    let actual_nfat_hex = blake3::hash(&nfat_bytes).to_hex().to_string();
    if actual_nfat_hex != pinned_nfat_hex {
        return Err(format!(
            "FAIL-CLOSED: NFAT v3 BLAKE3 mismatch (actual={actual_nfat_hex}, lms_pin={pinned_nfat_hex})"
        ));
    }

    // 4. Extract & BLAKE3-verify all 35 Borealis SPIR-V 1.5 slices (arch_id = 6..=40)
    let arch_ids = [
        NFAT_ARCH_BOREALIS_COOPMAT_8X8,
        NFAT_ARCH_BOREALIS_COOPMAT_32X32,
        NFAT_ARCH_BOREALIS_COOPMAT_Q4,
        NFAT_ARCH_BOREALIS_Q4_GEMV_BF16,
        NFAT_ARCH_BOREALIS_RMSNORM_BF16,
        NFAT_ARCH_BOREALIS_QK_NORM_ROPE_KV,
        NFAT_ARCH_BOREALIS_GQA_ATTN_DECODE,
        NFAT_ARCH_BOREALIS_SWIGLU,
        NFAT_ARCH_BOREALIS_EMBED_Q4,
        NFAT_ARCH_BOREALIS_ARGMAX_F32,
        NFAT_ARCH_BOREALIS_Q4_GEMV_UVEC4_16LANE,
        NFAT_ARCH_BOREALIS_Q4_GEMV_UVEC4_2ROW,
        NFAT_ARCH_BOREALIS_Q4_FUSED_GATE_UP_SWIGLU_UVEC4,
        NFAT_ARCH_BOREALIS_RMSNORM_VEC4_BF16,
        NFAT_ARCH_BOREALIS_Q4_GEMV_UVEC4_4ROW,
        NFAT_ARCH_BOREALIS_Q4_GEMM_PREFILL4_UVEC4,
        NFAT_ARCH_BOREALIS_GQA_ATTN_FLASH8_VEC4,
        NFAT_ARCH_BOREALIS_ARGMAX_VEC4_F32,
        NFAT_ARCH_BOREALIS_Q4_GEMV_UVEC4_32LANE,
        NFAT_ARCH_BOREALIS_Q4_FUSED_GATE_UP_SWIGLU_1ROW_UVEC4,
        NFAT_ARCH_BOREALIS_RMSNORM_REG_VEC4_BF16,
        NFAT_ARCH_BOREALIS_Q4_GEMV_UVEC4_8LANE,
        NFAT_ARCH_BOREALIS_Q4_FUSED_GATE_UP_SWIGLU_8LANE_UVEC4,
        NFAT_ARCH_BOREALIS_Q4_GEMV_UVEC4_8LANE_2ROW,
        NFAT_ARCH_BOREALIS_MOE_Q4_GEMV_UVEC4_BF16,
        NFAT_ARCH_BOREALIS_MOE_TOPK_ROUTER_F32,
        NFAT_ARCH_BOREALIS_ROPE_KV_NONORM_D128,
        NFAT_ARCH_BOREALIS_GQA_ATTN_FLASH8_D64,
        NFAT_ARCH_BOREALIS_RMSNORM_REG_VEC4_4096_BF16,
        NFAT_ARCH_BOREALIS_Q2_GEMV_UVEC4_BF16,
        NFAT_ARCH_BOREALIS_TERNARY158_GEMV_UVEC4_BF16,
        NFAT_ARCH_BOREALIS_KV_QUANT_Q4_WRITE,
        NFAT_ARCH_BOREALIS_GQA_ATTN_FLASH8_Q4KV_D128,
        NFAT_ARCH_BOREALIS_SPEC_VERIFY_ARGMAX_BATCH4_F32,
        NFAT_ARCH_BOREALIS_Q8_GEMV_BF16,
        NFAT_ARCH_BOREALIS_MOE_FUSED_GATE_UP_SWIGLU_Q4,
        NFAT_ARCH_BOREALIS_MOE_FUSED_DOWN_REDUCE_Q4,
        NFAT_ARCH_BOREALIS_Q4_GEMM_BATCH_UVEC4_BF16,
        NFAT_ARCH_BOREALIS_RMSNORM_BATCH_VEC4_BF16,
        NFAT_ARCH_BOREALIS_GQA_ATTN_FLASH8_Q4KV_BATCH_D128,
        NFAT_ARCH_BOREALIS_MOE_FUSED_GATE_UP_SWIGLU_Q2,
        NFAT_ARCH_BOREALIS_MOE_FUSED_DOWN_REDUCE_Q2,
        NFAT_ARCH_BOREALIS_Q4_GEMM_BATCH16_UVEC4_BF16,
        NFAT_ARCH_BOREALIS_BF16_GEMV_VEC4,
        NFAT_ARCH_BOREALIS_MLA_QK_ROPE_D192_KV_PACK,
        NFAT_ARCH_BOREALIS_MLA_ATTN_FLASH8_D192_V128,
        NFAT_ARCH_BOREALIS_MLA_ATTN_FLASH8_Q4KV_BATCH_D192_V128,
        NFAT_ARCH_BOREALIS_COOPMAT_Q4_GEMM_BATCH16_F32,
        NFAT_ARCH_BOREALIS_MLA_KV_NORM_ROPE_LATENT_WRITE,
        NFAT_ARCH_BOREALIS_MLA_Q_ABSORB_ROPE_D576,
        NFAT_ARCH_BOREALIS_MLA_LATENT_ATTN_FLASH8_D576,
        NFAT_ARCH_BOREALIS_MLA_V_ABSORB_BF16,
        NFAT_ARCH_BOREALIS_RESIDUAL_RMSNORM_VEC4_BF16,
    ];
    let mut spirv_by_arch = BTreeMap::new();
    let mut shaders = Vec::with_capacity(arch_ids.len());
    for arch_id in arch_ids {
        let slice = parse_nfat_v3_spirv_slice(&nfat_bytes, arch_id)
            .map_err(|e| format!("NFAT v3 slice arch_id={arch_id}: {e}"))?;
        let computed = *blake3::hash(slice.spirv_bytes).as_bytes();
        if computed != slice.claimed_blake3 {
            return Err(format!(
                "FAIL-CLOSED: NFAT v3 slice arch_id={arch_id} BLAKE3 mismatch"
            ));
        }
        shaders.push(ShaderSliceAttestation {
            arch_id,
            bytes: slice.spirv_bytes.len(),
            sha_b3_hex: blake3::Hash::from_bytes(computed).to_hex().to_string(),
        });
        spirv_by_arch.insert(arch_id, slice.spirv_bytes.to_vec());
    }

    // 5. Live AArch64 W^X RX Apple AMX v2 execution self-test via onix-darwin-core
    let (amx_wx_rx_executed, lut_err, xnor_err) = run_aarch64_amx_wx_self_test(&npkg_bytes)?;

    let npkg_v3_blake3 = blake3::hash(&npkg_bytes).to_hex().to_string();
    Ok(AdmittedNobleBundle {
        attestation: NobleAdmissionAttestation {
            noble_admitted: true,
            npkg_v3_bytes: npkg_bytes.len(),
            npkg_v3_blake3,
            nfat_v3_bytes: nfat_bytes.len(),
            nfat_v3_blake3: actual_nfat_hex,
            lms_pinned_nfat_match: true,
            lean4_replay_ms,
            lean4_replayed_symbols: view.replayed_symbol_count(),
            lean4_axioms_standard_only: standard_only,
            tamper_self_test_rejected: tamper_rejected,
            amx_wx_rx_executed,
            amx_wx_int4_lut_max_abs_err: lut_err,
            amx_wx_xnor_1bit_max_abs_err: xnor_err,
            shaders,
        },
        spirv_by_arch,
    })
}

#[cfg(target_arch = "aarch64")]
fn run_aarch64_amx_wx_self_test(npkg_bytes: &[u8]) -> Result<(bool, i64, i64), String> {
    use onix_darwin_core::noble_npkg_amx::NobleAdmittedAmxV2;

    // SAFETY: `npkg_bytes` just passed full Lean 4.35 NoStdLeanKernel + SP 800-208 LMS admission above.
    let amx = unsafe { NobleAdmittedAmxV2::seal_rx_from_admitted_npkg_v3(npkg_bytes) }
        .map_err(|e| format!("W^X RX seal AMX v2 failed: {e}"))?;

    #[repr(C, align(256))]
    struct Aligned<T>(T);

    // Test 1: INT8 x INT4-LUT -> INT32 (16x64, k_octs=4 -> K=32)
    const K_OCTS: usize = 4;
    let mut lut_buf = Aligned([0i8; 64]);
    for i in 0..16 {
        lut_buf.0[i] = (i as i8) - 8;
    }
    let mut a_panel = Aligned([0i8; K_OCTS * 128]);
    let mut b_panel = Aligned([0u8; K_OCTS * 256]);
    for k in 0..K_OCTS {
        for r in 0..16 {
            for j in 0..8 {
                a_panel.0[k * 128 + r * 8 + j] = (((k * 31 + r * 7 + j * 3) % 15) as i8) - 7;
            }
        }
        for c in 0..64 {
            for p in 0..4 {
                let lo = ((k * 13 + c * 5 + p * 2) % 16) as u8;
                let hi = ((k * 17 + c * 3 + p * 7 + 1) % 16) as u8;
                b_panel.0[k * 256 + c * 4 + p] = (lo & 0xF) | ((hi & 0xF) << 4);
            }
        }
    }
    let mut z_out = Aligned([0i32; 1024]);
    // SAFETY: Aligned 256B buffers matching kernel contract.
    unsafe {
        amx.call_int4_lut_i32_tile(
            a_panel.0.as_ptr(),
            b_panel.0.as_ptr(),
            lut_buf.0.as_ptr(),
            z_out.0.as_mut_ptr(),
            K_OCTS as u64,
        )
    }
    .map_err(|e| format!("AMX INT4-LUT call failed: {e}"))?;

    // Check against scalar reference matching hardware-verified AMX v2 MATINT INDEXED_LOAD layout:
    // - a_panel: k_oct * 128 + (k_sub/4)*64 + r*4 + (k_sub%4)
    // - b_panel: k_oct * 256 + k_sub*32 + (c >> 1) (low/high nibble)
    // - z_out:   (4 * r + (c & 3)) * 16 + (c >> 2)
    let mut lut_max_err = 0i64;
    for r in 0..16 {
        for c in 0..64 {
            let mut acc = 0i64;
            for k in 0..K_OCTS {
                for k_sub in 0..8 {
                    let a = i64::from(a_panel.0[k * 128 + (k_sub / 4) * 64 + r * 4 + (k_sub % 4)]);
                    let byte = b_panel.0[k * 256 + k_sub * 32 + (c >> 1)];
                    let nib = if (c & 1) == 0 { byte & 0xF } else { (byte >> 4) & 0xF };
                    let w = i64::from(lut_buf.0[nib as usize]);
                    acc += a * w;
                }
            }
            let got = i64::from(z_out.0[(4 * r + (c & 3)) * 16 + (c >> 2)]);
            lut_max_err = lut_max_err.max((got - acc).abs());
        }
    }

    // Test 2: XNOR 1-bit -> INT32 (32x32, k_quads=4 -> K_bits=256)
    const K_QUADS: usize = 4;
    let mut xa = Aligned([0u16; K_QUADS * 128]);
    let mut xb = Aligned([0u16; K_QUADS * 128]);
    for i in 0..xa.0.len() {
        xa.0[i] = ((i.wrapping_mul(0x9E37)) ^ 0xA55A) as u16;
        xb.0[i] = ((i.wrapping_mul(0x517C)) ^ 0x3C69) as u16;
    }
    let mut xz = Aligned([0i32; 1024]);
    // SAFETY: Aligned 256B buffers matching kernel contract.
    unsafe {
        amx.call_xnor_1bit_i32_tile(
            xa.0.as_ptr(),
            xb.0.as_ptr(),
            xz.0.as_mut_ptr(),
            K_QUADS as u64,
        )
    }
    .map_err(|e| format!("AMX XNOR-1bit call failed: {e}"))?;

    let mut xnor_max_err = 0i64;
    for r in 0..32 {
        for c in 0..32 {
            let mut pop = 0i64;
            for k in 0..K_QUADS {
                for q in 0..4 {
                    let av = xa.0[k * 128 + q * 32 + r];
                    let bv = xb.0[k * 128 + q * 32 + c];
                    pop += i64::from((!(av ^ bv)).count_ones());
                }
            }
            let got = i64::from(xz.0[(2 * r + (c & 1)) * 16 + (c >> 1)]);
            xnor_max_err = xnor_max_err.max((got - pop).abs());
        }
    }
    if lut_max_err != 0 || xnor_max_err != 0 {
        return Err(format!(
            "FAIL-CLOSED: AMX v2 W^X self-test non-zero error (lut={lut_max_err}, xnor={xnor_max_err})"
        ));
    }
    Ok((true, lut_max_err, xnor_max_err))
}

#[cfg(not(target_arch = "aarch64"))]
fn run_aarch64_amx_wx_self_test(_npkg_bytes: &[u8]) -> Result<(bool, i64, i64), String> {
    Ok((false, 0, 0))
}

/// Phase 4: Fail-closed live `.npkg` v3 verification & W^X RX Apple AMX v2 execution tool runtime.
///
/// Accepts either `None` (verify + execute the admitted bundle's `.npkg` v3) or `Some(bytes)`
/// (an untrusted candidate `.npkg` v3 supplied over HTTP). Runs full `#![no_std]` `NoStdLeanKernel`
/// CIC replay + SP 800-208 LMS verification before sealing W^X RX memory. Rejects any tampered or
/// unproven payload fail-closed (`Err`).
pub fn verify_and_exec_npkg_v3(
    bundle_dir: &Path,
    candidate_npkg: Option<&[u8]>,
    op: &str,
) -> Result<serde_json::Value, String> {
    let default_npkg;
    let npkg_bytes: &[u8] = if let Some(cand) = candidate_npkg {
        cand
    } else {
        default_npkg = std::fs::read(bundle_dir.join("noble_qwen3_m2_ultra.npkg"))
            .map_err(|e| format!("read .npkg v3: {e}"))?;
        &default_npkg
    };
    let base_ndjson = std::fs::read(bundle_dir.join("base_checkpoint.ndjson"))
        .map_err(|e| format!("read base_checkpoint.ndjson: {e}"))?;
    let pk_bytes = std::fs::read(bundle_dir.join("lms_pubkey.bin"))
        .map_err(|e| format!("read lms_pubkey.bin: {e}"))?;
    let sig_bytes = std::fs::read(bundle_dir.join("lms_sig.bin"))
        .map_err(|e| format!("read lms_sig.bin: {e}"))?;
    let lut_pin = read_32(&bundle_dir.join("lut_meaning_pin.bin"))?;
    let xnor_pin = read_32(&bundle_dir.join("xnor_meaning_pin.bin"))?;

    let limits = KernelCheckLimits {
        max_steps: 40_000_000,
        max_depth: 512,
        max_expr_nodes: 2_000_000,
        max_decls: 100_000,
    };
    let checkpoint = checkpoint_base_env(
        &base_ndjson,
        BaseCheckpointRoots::AllDeclsInDag,
        64 * 1024 * 1024,
        &limits,
    )
    .map_err(|e| format!("checkpoint Lean 4.35 base env: {e}"))?;
    let pk = LmsPublicKey::from_bytes(&pk_bytes).map_err(|e| format!("parse LMS pubkey: {e}"))?;
    let sig = LmsSignature::from_bytes(&sig_bytes).map_err(|e| format!("parse LMS sig: {e}"))?;

    let isa = NpkgCoreIsaProfile::Aarch64Neon.as_str().to_string();
    let mut stmts = BTreeMap::new();
    stmts.insert((isa.clone(), SYM_AMX_V2_INT4_LUT.to_string()), mk_amx_valid_stmt(AMX_V2_LUT_CODE_DEF));
    stmts.insert((isa.clone(), SYM_AMX_V2_XNOR_1BIT.to_string()), mk_amx_valid_stmt(AMX_V2_XNOR_CODE_DEF));
    let mut bindings = BTreeMap::new();
    bindings.insert(
        (isa.clone(), SYM_AMX_V2_INT4_LUT.to_string()),
        DeltaCodeBinding {
            code_def: AMX_V2_LUT_CODE_DEF.to_string(),
            code_layout: ByteListLayout::ChunkedListU8,
            meaning_closure_blake3: lut_pin,
        },
    );
    bindings.insert(
        (isa, SYM_AMX_V2_XNOR_1BIT.to_string()),
        DeltaCodeBinding {
            code_def: AMX_V2_XNOR_CODE_DEF.to_string(),
            code_layout: ByteListLayout::ChunkedListU8,
            meaning_closure_blake3: xnor_pin,
        },
    );
    let policy = NpkgV3AdmissionPolicy {
        base_checkpoint: &checkpoint,
        expected_symbol_spec_ids: None,
        expected_statements: &stmts,
        symbol_bindings: &bindings,
        limits,
    };
    let auth = NpkgV3Auth::PinnedLmsSignatureV3 {
        pubkey: &pk,
        signature: &sig,
        custody: ReleaseKeyCustodyProfile::ProductionRelease,
    };

    let t_verify = Instant::now();
    let admitted = verify_npkg_v3_and_admit(npkg_bytes, &auth, &policy)
        .map_err(|e| format!("REJECTED fail-closed by NoStdLeanKernel/LMS: {e}"))?;
    let verify_ms = t_verify.elapsed().as_secs_f64() * 1000.0;
    let view = admitted.view();
    if !(view.admitted() && view.spec_verified() && view.code_bound() && view.authenticated()) {
        return Err("REJECTED fail-closed: incomplete .npkg v3 admission flags".into());
    }

    let t_exec = Instant::now();
    let (executed, lut_err, xnor_err) = run_aarch64_amx_wx_self_test(npkg_bytes)?;
    let exec_ms = t_exec.elapsed().as_secs_f64() * 1000.0;

    Ok(serde_json::json!({
        "admitted": true,
        "op": op,
        "npkg_v3_bytes": npkg_bytes.len(),
        "npkg_v3_blake3": blake3::hash(npkg_bytes).to_hex().to_string(),
        "lean4_replay_ms": (verify_ms * 100.0).round() / 100.0,
        "replayed_symbols": view.replayed_symbol_count(),
        "wx_rx_executed": executed,
        "exec_ms": (exec_ms * 1000.0).round() / 1000.0,
        "amx_int4_lut_max_abs_err": lut_err,
        "amx_xnor_1bit_max_abs_err": xnor_err
    }))
}
