// SPDX-License-Identifier: Apache-2.0

//! Native Apple Metal 3.1 Universal Transformer Backend & Pure-Core ABI Contracts for
//! 100% Cryptographically Admitted Noble `.npkg` v3 + `NFAT` v3 MSL 3.1 Kernels.
//!
//! - **Pure-core layer (all targets):** defines the exact 29-slice Apple Metal 3.1 kernel
//!   contract table (`arch_id = 1011..=1058`: 28 compiled from `.nssa.gpu` + 1 native
//!   `simdgroup_matrix` `16x16x32` Q4 GEMM `arch_id = 1053`), push-constant ABI
//!   (`[[buffer(storage_buffers)]]`), and threadgroup dispatch geometry.
//! - **Native macOS Metal 3.1 host layer (`#[cfg(target_os = "macos")]`):** zero-dependency
//!   Objective-C runtime (`libobjc.A.dylib` + `Metal.framework`) host driver implementing
//!   `MTLDevice`, zero-copy unified memory `MTLBuffer` (`MTLResourceStorageModeShared`),
//!   runtime compilation of admitted `NFAT` v3 MSL slices (`newLibraryWithSource:options:error:`),
//!   single-command-encoder `memoryBarrierWithScope:MTLBarrierScopeBuffers` dispatch, and
//!   `dispatchThreadgroups:threadsPerThreadgroup:`.

use onix_darwin_core::noble_npkg_amx::{metal_arch_id, NFAT_ARCH_METAL_OFFSET};
use serde::Serialize;

/// Pure-core ABI contract for one cryptographically admitted Apple Metal 3.1 `NFAT` v3 slice.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct MetalKernelContract {
    /// Metal `NFAT` v3 architecture ID (`1000 + spirv_arch_id`).
    pub metal_arch_id: u32,
    /// Paired Borealis SPIR-V `arch_id` (`< 1000`).
    pub spirv_arch_id: u32,
    /// Metal `kernel void <entry_name>(...)` symbol name.
    pub entry_name: &'static str,
    /// Number of `device` storage buffers (`[[buffer(0)]] .. [[buffer(N-1)]]`).
    /// Push constants (`[u32; 4]`, 16 bytes) are bound at `[[buffer(N)]]`.
    pub storage_buffers: usize,
    /// Hardware `threadsPerThreadgroup` geometry `[lx, ly, lz]`.
    pub local_size: [u32; 3],
}

/// Complete 63-slice Universal Apple Metal 3.1 Transformer Contract Table (`arch_id = 1006..=1068`).
/// Covers 100% (`59/59` `.nssa.gpu` compute + `4/4` hardware `simdgroup_matrix` GEMMs `1006..=1008, 1053`)
/// of Dense (`Qwen3`/`Llama`), Sparse MoE (`Qwen3-Coder-30B`, Q4 & Q2, plus 1-dispatch Batched MoE
/// `1062..=1063` & Wave 18 Roofline `1064..=1068`), BitNet 1.58-bit, Batch16, Absorbed DeepSeek MLA,
/// Fused K-Norm+RoPE+Q4 (`1059`), On-GPU Heavy-Hitter Landmark Promotion (`1060`), and True
/// Attention-Score Heavy-Hitter Eviction (`1061`).
pub const METAL_UNIVERSAL_SLICE_CONTRACTS: [MetalKernelContract; 81] = [
    MetalKernelContract { metal_arch_id: metal_arch_id(6), spirv_arch_id: 6, entry_name: "noble_coopmat_fp16_f32_gemm", storage_buffers: 3, local_size: [32, 4, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(7), spirv_arch_id: 7, entry_name: "noble_coopmat_32x32_fp16_f32_gemm", storage_buffers: 3, local_size: [32, 4, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(8), spirv_arch_id: 8, entry_name: "noble_coopmat_q4_f32_gemm", storage_buffers: 3, local_size: [32, 4, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(9), spirv_arch_id: 9, entry_name: "noble_q4_gemv_bf16", storage_buffers: 5, local_size: [32, 4, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(10), spirv_arch_id: 10, entry_name: "noble_rmsnorm_bf16", storage_buffers: 3, local_size: [256, 1, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(11), spirv_arch_id: 11, entry_name: "noble_qk_norm_rope_kv", storage_buffers: 3, local_size: [32, 1, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(12), spirv_arch_id: 12, entry_name: "noble_gqa_attn_decode", storage_buffers: 4, local_size: [32, 1, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(13), spirv_arch_id: 13, entry_name: "noble_swiglu", storage_buffers: 3, local_size: [256, 1, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(14), spirv_arch_id: 14, entry_name: "noble_embed_q4", storage_buffers: 4, local_size: [32, 1, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(15), spirv_arch_id: 15, entry_name: "noble_argmax_f32", storage_buffers: 2, local_size: [256, 1, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(16), spirv_arch_id: 16, entry_name: "noble_q4_gemv_uvec4_16lane_bf16", storage_buffers: 5, local_size: [32, 2, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(17), spirv_arch_id: 17, entry_name: "noble_q4_gemv_uvec4_2row_bf16", storage_buffers: 5, local_size: [32, 2, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(18), spirv_arch_id: 18, entry_name: "noble_q4_fused_gate_up_swiglu_uvec4_bf16", storage_buffers: 8, local_size: [32, 2, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(19), spirv_arch_id: 19, entry_name: "noble_rmsnorm_vec4_bf16", storage_buffers: 3, local_size: [256, 1, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(20), spirv_arch_id: 20, entry_name: "noble_q4_gemv_uvec4_4row_bf16", storage_buffers: 5, local_size: [32, 2, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(21), spirv_arch_id: 21, entry_name: "noble_q4_gemm_prefill4_uvec4_bf16", storage_buffers: 5, local_size: [32, 2, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(22), spirv_arch_id: 22, entry_name: "noble_gqa_attn_flash8_vec4", storage_buffers: 4, local_size: [32, 8, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(23), spirv_arch_id: 23, entry_name: "noble_argmax_vec4_f32", storage_buffers: 2, local_size: [512, 1, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(24), spirv_arch_id: 24, entry_name: "noble_q4_gemv_uvec4_32lane_bf16", storage_buffers: 5, local_size: [32, 2, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(25), spirv_arch_id: 25, entry_name: "noble_q4_fused_gate_up_swiglu_1row_uvec4_bf16", storage_buffers: 8, local_size: [32, 2, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(26), spirv_arch_id: 26, entry_name: "noble_rmsnorm_reg_vec4_bf16", storage_buffers: 3, local_size: [128, 1, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(27), spirv_arch_id: 27, entry_name: "noble_q4_gemv_uvec4_8lane_bf16", storage_buffers: 5, local_size: [32, 2, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(28), spirv_arch_id: 28, entry_name: "noble_q4_fused_gate_up_swiglu_8lane_uvec4_bf16", storage_buffers: 8, local_size: [32, 2, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(29), spirv_arch_id: 29, entry_name: "noble_q4_gemv_uvec4_8lane_2row_bf16", storage_buffers: 5, local_size: [32, 2, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(30), spirv_arch_id: 30, entry_name: "noble_moe_q4_gemv_uvec4_bf16", storage_buffers: 7, local_size: [32, 2, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(31), spirv_arch_id: 31, entry_name: "noble_moe_topk_router_f32", storage_buffers: 3, local_size: [128, 1, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(32), spirv_arch_id: 32, entry_name: "noble_rope_kv_nonorm_d128", storage_buffers: 3, local_size: [32, 1, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(33), spirv_arch_id: 33, entry_name: "noble_gqa_attn_flash8_d64", storage_buffers: 4, local_size: [32, 8, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(34), spirv_arch_id: 34, entry_name: "noble_rmsnorm_reg_vec4_4096_bf16", storage_buffers: 3, local_size: [128, 1, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(35), spirv_arch_id: 35, entry_name: "noble_q2_gemv_uvec4_bf16", storage_buffers: 5, local_size: [32, 2, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(36), spirv_arch_id: 36, entry_name: "noble_ternary158_gemv_uvec4_bf16", storage_buffers: 4, local_size: [32, 2, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(37), spirv_arch_id: 37, entry_name: "noble_kv_quant_q4_write", storage_buffers: 3, local_size: [32, 1, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(38), spirv_arch_id: 38, entry_name: "noble_gqa_attn_flash8_q4kv_d128", storage_buffers: 6, local_size: [32, 8, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(39), spirv_arch_id: 39, entry_name: "noble_spec_verify_argmax_batch4_f32", storage_buffers: 2, local_size: [32, 16, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(40), spirv_arch_id: 40, entry_name: "noble_q8_gemv_bf16", storage_buffers: 5, local_size: [32, 2, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(41), spirv_arch_id: 41, entry_name: "noble_moe_fused_gate_up_swiglu_q4_uvec4_bf16", storage_buffers: 9, local_size: [32, 2, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(42), spirv_arch_id: 42, entry_name: "noble_moe_fused_down_reduce_q4_uvec4_bf16", storage_buffers: 7, local_size: [32, 2, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(43), spirv_arch_id: 43, entry_name: "noble_q4_gemm_batch_uvec4_bf16", storage_buffers: 5, local_size: [32, 2, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(44), spirv_arch_id: 44, entry_name: "noble_rmsnorm_batch_vec4_bf16", storage_buffers: 3, local_size: [256, 1, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(45), spirv_arch_id: 45, entry_name: "noble_gqa_attn_flash8_q4kv_batch_d128", storage_buffers: 7, local_size: [32, 8, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(46), spirv_arch_id: 46, entry_name: "noble_moe_fused_gate_up_swiglu_q2_uvec4_bf16", storage_buffers: 9, local_size: [32, 2, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(47), spirv_arch_id: 47, entry_name: "noble_moe_fused_down_reduce_q2_uvec4_bf16", storage_buffers: 7, local_size: [32, 2, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(48), spirv_arch_id: 48, entry_name: "noble_q4_gemm_batch16_uvec4_bf16", storage_buffers: 5, local_size: [32, 2, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(49), spirv_arch_id: 49, entry_name: "noble_bf16_gemv_vec4", storage_buffers: 3, local_size: [32, 2, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(50), spirv_arch_id: 50, entry_name: "noble_mla_qk_rope_d192_kv_pack", storage_buffers: 6, local_size: [128, 1, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(51), spirv_arch_id: 51, entry_name: "noble_mla_attn_flash8_d192_v128", storage_buffers: 4, local_size: [32, 8, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(52), spirv_arch_id: 52, entry_name: "noble_mla_attn_flash8_q4kv_batch_d192_v128", storage_buffers: 7, local_size: [32, 8, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(53), spirv_arch_id: 53, entry_name: "noble_coopmat_q4_gemm_batch16_f32", storage_buffers: 5, local_size: [32, 8, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(54), spirv_arch_id: 54, entry_name: "noble_mla_kv_norm_rope_latent_write", storage_buffers: 5, local_size: [128, 1, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(55), spirv_arch_id: 55, entry_name: "noble_mla_q_absorb_rope_d576", storage_buffers: 5, local_size: [32, 2, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(56), spirv_arch_id: 56, entry_name: "noble_mla_latent_attn_flash8_d576", storage_buffers: 4, local_size: [32, 8, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(57), spirv_arch_id: 57, entry_name: "noble_mla_v_absorb_bf16", storage_buffers: 3, local_size: [32, 2, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(58), spirv_arch_id: 58, entry_name: "noble_residual_rmsnorm_vec4_bf16", storage_buffers: 4, local_size: [256, 1, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(59), spirv_arch_id: 59, entry_name: "noble_k_norm_rope_q4_write_fused", storage_buffers: 4, local_size: [32, 1, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(60), spirv_arch_id: 60, entry_name: "noble_kv_q4_promote_slot", storage_buffers: 4, local_size: [32, 1, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(61), spirv_arch_id: 61, entry_name: "noble_gqa_attn_flash8_q4kv_score_d128", storage_buffers: 7, local_size: [32, 8, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(62), spirv_arch_id: 62, entry_name: "noble_moe_batched_gate_up_swiglu_q4_uvec4_bf16", storage_buffers: 9, local_size: [32, 2, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(63), spirv_arch_id: 63, entry_name: "noble_moe_batched_down_reduce_q4_uvec4_bf16", storage_buffers: 7, local_size: [32, 2, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(64), spirv_arch_id: 64, entry_name: "noble_rmsnorm_reg_vec4_2048_bf16", storage_buffers: 3, local_size: [128, 1, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(65), spirv_arch_id: 65, entry_name: "noble_moe_fused_gate_up_swiglu_q4_2row_uvec4_bf16", storage_buffers: 9, local_size: [32, 2, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(66), spirv_arch_id: 66, entry_name: "noble_moe_fused_down_reduce_q4_16lane_uvec4_bf16", storage_buffers: 7, local_size: [32, 2, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(67), spirv_arch_id: 67, entry_name: "noble_mla_v_absorb_2row_bf16", storage_buffers: 3, local_size: [32, 2, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(68), spirv_arch_id: 68, entry_name: "noble_q4_fused_gate_up_swiglu_8lane_2row_uvec4_bf16", storage_buffers: 8, local_size: [32, 2, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(69), spirv_arch_id: 69, entry_name: "noble_coopmat_q4_gemm_b16_64x16_f32", storage_buffers: 5, local_size: [32, 4, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(70), spirv_arch_id: 70, entry_name: "noble_gqa_attn_4h_q4kv_batch_d128", storage_buffers: 7, local_size: [32, 1, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(71), spirv_arch_id: 71, entry_name: "noble_flash2_gqa_4h_8t_q4kv_prefill_d128", storage_buffers: 7, local_size: [32, 8, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(72), spirv_arch_id: 72, entry_name: "noble_bf16_gemm_batch_vec4", storage_buffers: 3, local_size: [32, 2, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(73), spirv_arch_id: 73, entry_name: "noble_q8_gemm_batch_bf16", storage_buffers: 5, local_size: [32, 2, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(74), spirv_arch_id: 74, entry_name: "noble_batch_qk_norm_rope_meta_d128", storage_buffers: 4, local_size: [32, 1, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(75), spirv_arch_id: 75, entry_name: "noble_batch_k_norm_rope_q4_write_meta_d128", storage_buffers: 5, local_size: [32, 1, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(76), spirv_arch_id: 76, entry_name: "noble_batch_v_quant_q4_write_meta", storage_buffers: 4, local_size: [32, 1, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(77), spirv_arch_id: 77, entry_name: "noble_relu2_f32", storage_buffers: 2, local_size: [256, 1, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(78), spirv_arch_id: 78, entry_name: "noble_layernorm_batch_vec4_bf16", storage_buffers: 4, local_size: [256, 1, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(79), spirv_arch_id: 79, entry_name: "noble_mamba2_conv1d_silu_batch", storage_buffers: 5, local_size: [64, 1, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(80), spirv_arch_id: 80, entry_name: "noble_mamba2_ssd_gated_rmsnorm_batch", storage_buffers: 6, local_size: [256, 1, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(81), spirv_arch_id: 81, entry_name: "noble_moe_sigmoid_bias_topk_router_f32", storage_buffers: 4, local_size: [128, 1, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(82), spirv_arch_id: 82, entry_name: "noble_moe_batched_relu2_fc1_q4_uvec4_bf16", storage_buffers: 6, local_size: [32, 2, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(83), spirv_arch_id: 83, entry_name: "noble_rwkv7_token_shift_lerp_batch", storage_buffers: 4, local_size: [256, 1, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(84), spirv_arch_id: 84, entry_name: "noble_rwkv7_wkv7_delta_gnorm_batch", storage_buffers: 4, local_size: [64, 1, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(85), spirv_arch_id: 85, entry_name: "noble_rwkv7_layernorm_token_shift_batch", storage_buffers: 6, local_size: [256, 1, 1] },
    MetalKernelContract { metal_arch_id: metal_arch_id(86), spirv_arch_id: 86, entry_name: "noble_bf16_gemm_batch16_vec4", storage_buffers: 3, local_size: [32, 2, 1] },
];

/// Look up the Metal 3.1 kernel contract for a given `metal_arch_id` (`1011..=1058`).
pub fn lookup_metal_contract(metal_id: u32) -> Option<&'static MetalKernelContract> {
    if metal_id < NFAT_ARCH_METAL_OFFSET {
        return None;
    }
    METAL_UNIVERSAL_SLICE_CONTRACTS
        .iter()
        .find(|c| c.metal_arch_id == metal_id)
}

/// Native macOS Apple Metal 3.1 zero-dependency host backend (`MTLDevice`, zero-copy
/// `MTLResourceStorageModeShared` buffers, runtime MSL library compilation from admitted
/// `NFAT` v3 slices, and `MTLComputeCommandEncoder` dispatch).
#[cfg(target_os = "macos")]
#[allow(dead_code)]
pub mod macos_host {
    use std::collections::BTreeMap;
    use std::ffi::{c_char, c_void, CStr, CString};

    use super::{lookup_metal_contract, MetalKernelContract};

    const MTL_RESOURCE_STORAGE_MODE_SHARED: usize = 0;
    const MTL_BARRIER_SCOPE_BUFFERS: usize = 1;

    #[repr(C)]
    #[derive(Clone, Copy, Debug)]
    pub struct MtlSize {
        pub width: usize,
        pub height: usize,
        pub depth: usize,
    }

    type ObjcId = *mut c_void;
    type ObjcSel = *mut c_void;

    unsafe extern "C" {
        fn dlopen(filename: *const c_char, flag: i32) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
        fn objc_getClass(name: *const c_char) -> ObjcId;
        fn sel_registerName(name: *const c_char) -> ObjcSel;
        fn objc_msgSend();
    }

    fn sel(name: &str) -> ObjcSel {
        let c = CString::new(name).expect("valid selector");
        // SAFETY: `sel_registerName` accepts a NUL-terminated ASCII selector string.
        unsafe { sel_registerName(c.as_ptr()) }
    }

    unsafe fn nsstring(s: &str) -> Result<ObjcId, String> {
        let cls = unsafe { objc_getClass(c"NSString".as_ptr()) };
        if cls.is_null() {
            return Err("NSString class unavailable".into());
        }
        let c = CString::new(s).map_err(|_| "MSL contains NUL byte".to_string())?;
        let f: unsafe extern "C" fn(ObjcId, ObjcSel, *const c_char) -> ObjcId =
            unsafe { std::mem::transmute(objc_msgSend as *const ()) };
        let obj = unsafe { f(cls, sel("stringWithUTF8String:"), c.as_ptr()) };
        if obj.is_null() {
            return Err("NSString stringWithUTF8String returned nil".into());
        }
        Ok(obj)
    }

    unsafe fn release_objc(obj: ObjcId) {
        if !obj.is_null() {
            let f: unsafe extern "C" fn(ObjcId, ObjcSel) =
                unsafe { std::mem::transmute(objc_msgSend as *const ()) };
            unsafe { f(obj, sel("release")) };
        }
    }

    /// Zero-copy Apple Silicon unified-memory `MTLBuffer` (`MTLResourceStorageModeShared`).
    pub struct MetalBuffer {
        raw: ObjcId,
        len_bytes: usize,
    }

    impl MetalBuffer {
        pub fn contents_mut(&self) -> *mut u8 {
            let f: unsafe extern "C" fn(ObjcId, ObjcSel) -> *mut u8 =
                unsafe { std::mem::transmute(objc_msgSend as *const ()) };
            unsafe { f(self.raw, sel("contents")) }
        }

        pub fn len_bytes(&self) -> usize {
            self.len_bytes
        }
    }

    impl Drop for MetalBuffer {
        fn drop(&mut self) {
            unsafe { release_objc(self.raw) };
        }
    }

    /// Compiled `MTLComputePipelineState` bound to one admitted Noble Metal 3.1 slice.
    pub struct MetalPipeline {
        raw: ObjcId,
        pub contract: MetalKernelContract,
    }

    impl Drop for MetalPipeline {
        fn drop(&mut self) {
            unsafe { release_objc(self.raw) };
        }
    }

    /// Native Apple Metal 3.1 compute device, queue, and admitted pipeline cache.
    pub struct MetalContext {
        device: ObjcId,
        queue: ObjcId,
        pub device_name: String,
        pipelines: BTreeMap<u32, MetalPipeline>,
    }

    impl MetalContext {
        /// Open the system default Apple Silicon `MTLDevice` and compile all admitted
        /// `NFAT` v3 Metal 3.1 MSL slices via `newLibraryWithSource:options:error:`.
        pub fn new_from_admitted_msl(
            msl_by_arch: &BTreeMap<u32, String>,
        ) -> Result<Self, String> {
            let framework = unsafe {
                dlopen(
                    c"/System/Library/Frameworks/Metal.framework/Metal".as_ptr(),
                    2, // RTLD_NOW
                )
            };
            if framework.is_null() {
                return Err("Metal.framework not available".into());
            }
            let sym = unsafe { dlsym(framework, c"MTLCreateSystemDefaultDevice".as_ptr()) };
            if sym.is_null() {
                return Err("MTLCreateSystemDefaultDevice symbol missing".into());
            }
            let create_dev: unsafe extern "C" fn() -> ObjcId =
                unsafe { std::mem::transmute(sym) };
            let device = unsafe { create_dev() };
            if device.is_null() {
                return Err("MTLCreateSystemDefaultDevice returned nil".into());
            }

            let msg_id: unsafe extern "C" fn(ObjcId, ObjcSel) -> ObjcId =
                unsafe { std::mem::transmute(objc_msgSend as *const ()) };
            let name_ns = unsafe { msg_id(device, sel("name")) };
            let msg_utf8: unsafe extern "C" fn(ObjcId, ObjcSel) -> *const c_char =
                unsafe { std::mem::transmute(objc_msgSend as *const ()) };
            let device_name = if !name_ns.is_null() {
                let ptr = unsafe { msg_utf8(name_ns, sel("UTF8String")) };
                if !ptr.is_null() {
                    unsafe { CStr::from_ptr(ptr) }.to_string_lossy().into_owned()
                } else {
                    "Apple Silicon Metal GPU".to_string()
                }
            } else {
                "Apple Silicon Metal GPU".to_string()
            };

            let queue = unsafe { msg_id(device, sel("newCommandQueue")) };
            if queue.is_null() {
                unsafe { release_objc(device) };
                return Err("MTLDevice newCommandQueue returned nil".into());
            }

            let mut ctx = Self {
                device,
                queue,
                device_name,
                pipelines: BTreeMap::new(),
            };
            for (&arch_id, msl_src) in msl_by_arch {
                let contract = *lookup_metal_contract(arch_id)
                    .ok_or_else(|| format!("unknown Metal arch_id={arch_id}"))?;
                ctx.compile_slice(contract, msl_src)?;
            }
            Ok(ctx)
        }

        fn compile_slice(
            &mut self,
            contract: MetalKernelContract,
            msl_src: &str,
        ) -> Result<(), String> {
            let ns_src = unsafe { nsstring(msl_src)? };
            let mut err_obj: ObjcId = std::ptr::null_mut();
            let new_lib: unsafe extern "C" fn(
                ObjcId,
                ObjcSel,
                ObjcId,
                ObjcId,
                *mut ObjcId,
            ) -> ObjcId = unsafe { std::mem::transmute(objc_msgSend as *const ()) };
            let lib = unsafe {
                new_lib(
                    self.device,
                    sel("newLibraryWithSource:options:error:"),
                    ns_src,
                    std::ptr::null_mut(),
                    &mut err_obj,
                )
            };
            if lib.is_null() {
                return Err(format!(
                    "Metal newLibraryWithSource failed for `{}` (arch_id={})",
                    contract.entry_name, contract.metal_arch_id
                ));
            }
            let ns_fn = unsafe { nsstring(contract.entry_name)? };
            let new_fn: unsafe extern "C" fn(ObjcId, ObjcSel, ObjcId) -> ObjcId =
                unsafe { std::mem::transmute(objc_msgSend as *const ()) };
            let func = unsafe { new_fn(lib, sel("newFunctionWithName:"), ns_fn) };
            unsafe { release_objc(lib) };
            if func.is_null() {
                return Err(format!(
                    "Metal newFunctionWithName:`{}` returned nil",
                    contract.entry_name
                ));
            }
            let mut pipe_err: ObjcId = std::ptr::null_mut();
            let new_pipe: unsafe extern "C" fn(
                ObjcId,
                ObjcSel,
                ObjcId,
                *mut ObjcId,
            ) -> ObjcId = unsafe { std::mem::transmute(objc_msgSend as *const ()) };
            let pipe = unsafe {
                new_pipe(
                    self.device,
                    sel("newComputePipelineStateWithFunction:error:"),
                    func,
                    &mut pipe_err,
                )
            };
            unsafe { release_objc(func) };
            if pipe.is_null() {
                return Err(format!(
                    "Metal newComputePipelineStateWithFunction failed for `{}`",
                    contract.entry_name
                ));
            }
            self.pipelines
                .insert(contract.metal_arch_id, MetalPipeline { raw: pipe, contract });
            Ok(())
        }

        /// Allocate a zero-copy unified-memory buffer (`MTLResourceStorageModeShared`).
        pub fn alloc_shared(&self, len_bytes: usize) -> Result<MetalBuffer, String> {
            let alloc_len = len_bytes.max(16);
            let new_buf: unsafe extern "C" fn(ObjcId, ObjcSel, usize, usize) -> ObjcId =
                unsafe { std::mem::transmute(objc_msgSend as *const ()) };
            let raw = unsafe {
                new_buf(
                    self.device,
                    sel("newBufferWithLength:options:"),
                    alloc_len,
                    MTL_RESOURCE_STORAGE_MODE_SHARED,
                )
            };
            if raw.is_null() {
                return Err(format!("MTLDevice newBufferWithLength({alloc_len}) failed"));
            }
            Ok(MetalBuffer { raw, len_bytes: alloc_len })
        }

        /// Dispatch one admitted Metal 3.1 kernel synchronously (for parity / smoke verification).
        pub fn dispatch_sync(
            &self,
            metal_arch_id: u32,
            grid: [u32; 3],
            buffers: &[&MetalBuffer],
            push_constants: [u32; 4],
        ) -> Result<(), String> {
            let pipe = self
                .pipelines
                .get(&metal_arch_id)
                .ok_or_else(|| format!("Metal pipeline arch_id={metal_arch_id} not loaded"))?;
            if buffers.len() != pipe.contract.storage_buffers {
                return Err(format!(
                    "Metal dispatch `{}` expected {} buffers, got {}",
                    pipe.contract.entry_name,
                    pipe.contract.storage_buffers,
                    buffers.len()
                ));
            }
            let msg_id: unsafe extern "C" fn(ObjcId, ObjcSel) -> ObjcId =
                unsafe { std::mem::transmute(objc_msgSend as *const ()) };
            let msg_void: unsafe extern "C" fn(ObjcId, ObjcSel) =
                unsafe { std::mem::transmute(objc_msgSend as *const ()) };
            let cmd = unsafe { msg_id(self.queue, sel("commandBuffer")) };
            if cmd.is_null() {
                return Err("MTLCommandQueue commandBuffer returned nil".into());
            }
            let enc = unsafe { msg_id(cmd, sel("computeCommandEncoder")) };
            if enc.is_null() {
                return Err("MTLCommandBuffer computeCommandEncoder returned nil".into());
            }
            let set_pipe: unsafe extern "C" fn(ObjcId, ObjcSel, ObjcId) =
                unsafe { std::mem::transmute(objc_msgSend as *const ()) };
            let set_buf: unsafe extern "C" fn(ObjcId, ObjcSel, ObjcId, usize, usize) =
                unsafe { std::mem::transmute(objc_msgSend as *const ()) };
            let set_bytes: unsafe extern "C" fn(ObjcId, ObjcSel, *const c_void, usize, usize) =
                unsafe { std::mem::transmute(objc_msgSend as *const ()) };
            let barrier: unsafe extern "C" fn(ObjcId, ObjcSel, usize) =
                unsafe { std::mem::transmute(objc_msgSend as *const ()) };
            let dispatch: unsafe extern "C" fn(ObjcId, ObjcSel, MtlSize, MtlSize) =
                unsafe { std::mem::transmute(objc_msgSend as *const ()) };

            unsafe {
                set_pipe(enc, sel("setComputePipelineState:"), pipe.raw);
                for (idx, b) in buffers.iter().enumerate() {
                    set_buf(enc, sel("setBuffer:offset:atIndex:"), b.raw, 0, idx);
                }
                set_bytes(
                    enc,
                    sel("setBytes:length:atIndex:"),
                    push_constants.as_ptr().cast::<c_void>(),
                    16,
                    pipe.contract.storage_buffers,
                );
                dispatch(
                    enc,
                    sel("dispatchThreadgroups:threadsPerThreadgroup:"),
                    MtlSize {
                        width: grid[0] as usize,
                        height: grid[1] as usize,
                        depth: grid[2] as usize,
                    },
                    MtlSize {
                        width: pipe.contract.local_size[0] as usize,
                        height: pipe.contract.local_size[1] as usize,
                        depth: pipe.contract.local_size[2] as usize,
                    },
                );
                barrier(enc, sel("memoryBarrierWithScope:"), MTL_BARRIER_SCOPE_BUFFERS);
                msg_void(enc, sel("endEncoding"));
                msg_void(cmd, sel("commit"));
                msg_void(cmd, sel("waitUntilCompleted"));
            }
            Ok(())
        }

        /// Begin a single-CommandBuffer / single-ComputeCommandEncoder batch matching Vulkan's
        /// 1-submit/token architecture (all dispatches for an entire token share ONE encoder with
        /// zero-overhead `MTLBarrierScopeBuffers` between dependent kernels).
        pub fn begin_batch(&self) -> Result<MetalCommandBatch<'_>, String> {
            let msg_id: unsafe extern "C" fn(ObjcId, ObjcSel) -> ObjcId =
                unsafe { std::mem::transmute(objc_msgSend as *const ()) };
            let cmd = unsafe { msg_id(self.queue, sel("commandBuffer")) };
            if cmd.is_null() {
                return Err("MTLCommandQueue commandBuffer returned nil".into());
            }
            let enc = unsafe { msg_id(cmd, sel("computeCommandEncoder")) };
            if enc.is_null() {
                return Err("MTLCommandBuffer computeCommandEncoder returned nil".into());
            }
            Ok(MetalCommandBatch {
                ctx: self,
                cmd,
                enc,
                dispatches: 0,
            })
        }
    }

    /// 1-CommandBuffer / 1-ComputeCommandEncoder batch for full-token zero-bubble Metal execution.
    pub struct MetalCommandBatch<'a> {
        ctx: &'a MetalContext,
        cmd: ObjcId,
        enc: ObjcId,
        pub dispatches: usize,
    }

    impl MetalCommandBatch<'_> {
        pub fn encode_dispatch(
            &mut self,
            metal_arch_id: u32,
            grid: [u32; 3],
            buffers: &[&MetalBuffer],
            push_constants: [u32; 4],
            emit_barrier: bool,
        ) -> Result<(), String> {
            let pipe = self
                .ctx
                .pipelines
                .get(&metal_arch_id)
                .ok_or_else(|| format!("Metal pipeline arch_id={metal_arch_id} not loaded"))?;
            if buffers.len() != pipe.contract.storage_buffers {
                return Err(format!(
                    "Metal batch dispatch `{}` expected {} buffers, got {}",
                    pipe.contract.entry_name,
                    pipe.contract.storage_buffers,
                    buffers.len()
                ));
            }
            let set_pipe: unsafe extern "C" fn(ObjcId, ObjcSel, ObjcId) =
                unsafe { std::mem::transmute(objc_msgSend as *const ()) };
            let set_buf: unsafe extern "C" fn(ObjcId, ObjcSel, ObjcId, usize, usize) =
                unsafe { std::mem::transmute(objc_msgSend as *const ()) };
            let set_bytes: unsafe extern "C" fn(ObjcId, ObjcSel, *const c_void, usize, usize) =
                unsafe { std::mem::transmute(objc_msgSend as *const ()) };
            let barrier: unsafe extern "C" fn(ObjcId, ObjcSel, usize) =
                unsafe { std::mem::transmute(objc_msgSend as *const ()) };
            let dispatch: unsafe extern "C" fn(ObjcId, ObjcSel, MtlSize, MtlSize) =
                unsafe { std::mem::transmute(objc_msgSend as *const ()) };
            unsafe {
                set_pipe(self.enc, sel("setComputePipelineState:"), pipe.raw);
                for (idx, b) in buffers.iter().enumerate() {
                    set_buf(self.enc, sel("setBuffer:offset:atIndex:"), b.raw, 0, idx);
                }
                set_bytes(
                    self.enc,
                    sel("setBytes:length:atIndex:"),
                    push_constants.as_ptr().cast::<c_void>(),
                    16,
                    pipe.contract.storage_buffers,
                );
                dispatch(
                    self.enc,
                    sel("dispatchThreadgroups:threadsPerThreadgroup:"),
                    MtlSize {
                        width: grid[0] as usize,
                        height: grid[1] as usize,
                        depth: grid[2] as usize,
                    },
                    MtlSize {
                        width: pipe.contract.local_size[0] as usize,
                        height: pipe.contract.local_size[1] as usize,
                        depth: pipe.contract.local_size[2] as usize,
                    },
                );
                if emit_barrier {
                    barrier(self.enc, sel("memoryBarrierWithScope:"), MTL_BARRIER_SCOPE_BUFFERS);
                }
            }
            self.dispatches += 1;
            Ok(())
        }

        pub fn commit_and_wait(self) -> usize {
            let msg_void: unsafe extern "C" fn(ObjcId, ObjcSel) =
                unsafe { std::mem::transmute(objc_msgSend as *const ()) };
            unsafe {
                msg_void(self.enc, sel("endEncoding"));
                msg_void(self.cmd, sel("commit"));
                msg_void(self.cmd, sel("waitUntilCompleted"));
            }
            self.dispatches
        }
    }

    impl Drop for MetalContext {
        fn drop(&mut self) {
            self.pipelines.clear();
            unsafe {
                release_objc(self.queue);
                release_objc(self.device);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metal_universal_81_slice_contract_invariants() {
        assert_eq!(METAL_UNIVERSAL_SLICE_CONTRACTS.len(), 81);
        let mut prev_id = 0u32;
        for c in METAL_UNIVERSAL_SLICE_CONTRACTS {
            assert!(c.metal_arch_id >= NFAT_ARCH_METAL_OFFSET);
            assert_eq!(c.metal_arch_id, metal_arch_id(c.spirv_arch_id));
            assert!(c.metal_arch_id > prev_id, "Metal contract IDs must be strictly sorted");
            prev_id = c.metal_arch_id;
            assert!(!c.entry_name.is_empty());
            assert!(c.storage_buffers >= 2);
            assert!(c.local_size[0] > 0 && c.local_size[1] > 0 && c.local_size[2] > 0);
            assert_eq!(lookup_metal_contract(c.metal_arch_id), Some(&c));
        }
        assert!(lookup_metal_contract(53).is_none());
        assert_eq!(
            lookup_metal_contract(1053).map(|c| c.entry_name),
            Some("noble_coopmat_q4_gemm_batch16_f32")
        );
    }
}
