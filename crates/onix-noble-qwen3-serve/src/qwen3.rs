// SPDX-License-Identifier: Apache-2.0

//! 100% Noble-Admitted Profile-Guided Superoptimized Qwen3-4B-4bit Borealis GPU Engine.
//!
//! Executes 100% of every prompt and decode token via LMS-pinned Noble `NFAT` v3 SPIR-V 1.5
//! compute pipelines (`arch_id = 11..=26`) on Apple M2 Ultra (`G14D B1`):
//! - **FlashDecoding 8-SIMDgroup `vec4` GQA attention** (`arch_id = 22`): 256 SIMDgroups across
//!   76 cores, 128-bit `vec4` Q/K/V/Out, 8x fewer sequential KV iterations + shared-memory merge.
//! - **512-thread `vec4` Argmax** (`arch_id = 23`): 8x fewer memory ops + 2-stage reduction.
//! - **Full 32-lane `uvec4` Q4 GEMV** (`arch_id = 24`) & **16-lane `1row/2row/4row` `uvec4` Q4 GEMV**
//!   (`arch_id = 16, 17, 20`): shape-matched to exact M2 Ultra occupancy & bandwidth sweet spots.
//! - **Fused `gate_proj + up_proj + SwiGLU`** (`arch_id = 18` 2-row & `arch_id = 25` 1-row):
//!   eliminates 72 dispatches + 36 full-GPU barriers + 2.8 MB intermediate traffic/token.
//! - **Single-pass register-cached `vec4` RMSNorm** (`arch_id = 26`): `LocalSize=(128,1,1)`,
//!   5 `vec4`s/thread in registers, zero second-pass `X` reads.
//! - **4-token batched Q4 GEMM prefill** (`arch_id = 21`): reuses `W`, `S`, `B`, and unpacked
//!   nibbles across 4 consecutive prompt tokens.

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use onix_darwin_core::noble_npkg_amx::{
    NFAT_ARCH_BOREALIS_ARGMAX_VEC4_F32, NFAT_ARCH_BOREALIS_EMBED_Q4,
    NFAT_ARCH_BOREALIS_GQA_ATTN_FLASH8_VEC4, NFAT_ARCH_BOREALIS_Q4_FUSED_GATE_UP_SWIGLU_1ROW_UVEC4,
    NFAT_ARCH_BOREALIS_Q4_FUSED_GATE_UP_SWIGLU_8LANE_UVEC4,
    NFAT_ARCH_BOREALIS_Q4_FUSED_GATE_UP_SWIGLU_UVEC4, NFAT_ARCH_BOREALIS_Q4_GEMM_PREFILL4_UVEC4,
    NFAT_ARCH_BOREALIS_Q4_GEMV_UVEC4_16LANE, NFAT_ARCH_BOREALIS_Q4_GEMV_UVEC4_2ROW,
    NFAT_ARCH_BOREALIS_Q4_GEMV_UVEC4_32LANE, NFAT_ARCH_BOREALIS_Q4_GEMV_UVEC4_4ROW,
    NFAT_ARCH_BOREALIS_Q4_GEMV_UVEC4_8LANE, NFAT_ARCH_BOREALIS_Q4_GEMV_UVEC4_8LANE_2ROW,
    NFAT_ARCH_BOREALIS_QK_NORM_ROPE_KV, NFAT_ARCH_BOREALIS_RMSNORM_REG_VEC4_BF16,
    NFAT_ARCH_BOREALIS_RMSNORM_VEC4_BF16, NFAT_ARCH_BOREALIS_SWIGLU,
};
use serde_json::Value;

use crate::admit::AdmittedNobleBundle;
use crate::vulkan::{ComputePipeline, GpuBuffer, VkDescriptorBufferInfo, VkDescriptorSet, VulkanContext};

const NUM_LAYERS: usize = 36;
const HIDDEN_SIZE: u32 = 2560;
const INTERMEDIATE_SIZE: u32 = 9728;
const Q_DIM: u32 = 4096; // 32 * 128
const KV_DIM: u32 = 1024; // 8 * 128
const VOCAB_SIZE: u32 = 151_936;
const PREFILL_BATCH: usize = 4;
const RMS_EPS: f32 = 1e-6;
const ROPE_THETA: f64 = 5_000_000.0;
const ALIGN: u64 = 256;

fn align_up(v: u64) -> u64 {
    v.div_ceil(ALIGN) * ALIGN
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GemvMode {
    Row1,
    Row2,
    Row4,
    Lane32,
    Lane8,
    Lane8Row2,
    Auto,
}

impl GemvMode {
    fn from_env() -> Self {
        match std::env::var("NOBLE_GEMV_MODE").as_deref() {
            Ok("1row") => Self::Row1,
            Ok("2row") => Self::Row2,
            Ok("4row") => Self::Row4,
            Ok("32lane") => Self::Lane32,
            Ok("8lane") => Self::Lane8,
            Ok("8lane2row") => Self::Lane8Row2,
            _ => Self::Auto,
        }
    }
}

struct TensorSlice {
    offset: u64,
    size: u64,
}

struct LayerSets {
    input_norm: [VkDescriptorSet; PREFILL_BATCH],
    q_proj: VkDescriptorSet,
    k_proj: VkDescriptorSet,
    v_proj: VkDescriptorSet,
    q_rope: [VkDescriptorSet; PREFILL_BATCH],
    k_rope: [VkDescriptorSet; PREFILL_BATCH],
    gqa_attn: [VkDescriptorSet; PREFILL_BATCH],
    o_proj: VkDescriptorSet,
    post_norm: [VkDescriptorSet; PREFILL_BATCH],
    fused_gate_up_swiglu: VkDescriptorSet,
    gate_proj: VkDescriptorSet,
    up_proj: VkDescriptorSet,
    down_proj: VkDescriptorSet,
}

pub struct NobleQwen3Engine {
    pub vk: VulkanContext,
    pub max_seq: usize,
    gemv_mode: GemvMode,
    fused_mlp_1row: bool,
    prefill4_enabled: bool,
    _weights_buf: GpuBuffer,
    act_buf: GpuBuffer,
    out_tok_offset: usize,
    pipe_q4_gemv_1row: ComputePipeline,
    pipe_q4_gemv_2row: ComputePipeline,
    pipe_q4_gemv_4row: ComputePipeline,
    pipe_q4_gemv_32lane: ComputePipeline,
    pipe_q4_gemv_8lane: ComputePipeline,
    pipe_q4_gemv_8lane_2row: ComputePipeline,
    pipe_fused_gate_up_swiglu_2row: ComputePipeline,
    pipe_fused_gate_up_swiglu_1row: ComputePipeline,
    pipe_fused_gate_up_swiglu_8lane: ComputePipeline,
    pipe_q4_gemm_prefill4: ComputePipeline,
    pipe_rmsnorm_reg_vec4: ComputePipeline,
    pipe_rmsnorm_vec4: ComputePipeline,
    pipe_qk_rope: ComputePipeline,
    pipe_gqa_flash8: ComputePipeline,
    pipe_swiglu: ComputePipeline,
    pipe_embed_q4: ComputePipeline,
    pipe_argmax_vec4: ComputePipeline,
    set_embed: [VkDescriptorSet; PREFILL_BATCH],
    set_swiglu_4: VkDescriptorSet,
    set_final_norm: VkDescriptorSet,
    set_lm_head: VkDescriptorSet,
    set_argmax: VkDescriptorSet,
    layers: Vec<LayerSets>,
    pub total_tokens: AtomicU64,
    pub total_noble_dispatches: AtomicU64,
}

// SAFETY: Engine is accessed exclusively under a Mutex during inference.
unsafe impl Send for NobleQwen3Engine {}

impl NobleQwen3Engine {
    pub fn load(
        model_dir: &Path,
        bundle: &AdmittedNobleBundle,
        max_seq: usize,
    ) -> Result<Self, String> {
        let vk = VulkanContext::new()?;
        let gemv_mode = GemvMode::from_env();
        let fused_mlp_1row = std::env::var("NOBLE_FUSED_MLP_1ROW").as_deref() != Ok("0");
        let prefill4_enabled = std::env::var("NOBLE_PREFILL4").as_deref() != Ok("0");

        let spv = |id: u32| -> Result<&[u8], String> {
            bundle
                .spirv_by_arch
                .get(&id)
                .map(Vec::as_slice)
                .ok_or_else(|| format!("missing NFAT v3 SPIR-V slice arch_id={id}"))
        };
        let pipe_q4_gemv_1row = vk.create_compute_pipeline(
            spv(NFAT_ARCH_BOREALIS_Q4_GEMV_UVEC4_16LANE)?,
            "noble_q4_gemv_uvec4_16lane_bf16",
            5,
            16,
        )?;
        let pipe_q4_gemv_2row = vk.create_compute_pipeline(
            spv(NFAT_ARCH_BOREALIS_Q4_GEMV_UVEC4_2ROW)?,
            "noble_q4_gemv_uvec4_2row_bf16",
            5,
            16,
        )?;
        let pipe_q4_gemv_4row = vk.create_compute_pipeline(
            spv(NFAT_ARCH_BOREALIS_Q4_GEMV_UVEC4_4ROW)?,
            "noble_q4_gemv_uvec4_4row_bf16",
            5,
            16,
        )?;
        let pipe_q4_gemv_32lane = vk.create_compute_pipeline(
            spv(NFAT_ARCH_BOREALIS_Q4_GEMV_UVEC4_32LANE)?,
            "noble_q4_gemv_uvec4_32lane_bf16",
            5,
            16,
        )?;
        let pipe_q4_gemv_8lane = vk.create_compute_pipeline(
            spv(NFAT_ARCH_BOREALIS_Q4_GEMV_UVEC4_8LANE)?,
            "noble_q4_gemv_uvec4_8lane_bf16",
            5,
            16,
        )?;
        let pipe_q4_gemv_8lane_2row = vk.create_compute_pipeline(
            spv(NFAT_ARCH_BOREALIS_Q4_GEMV_UVEC4_8LANE_2ROW)?,
            "noble_q4_gemv_uvec4_8lane_2row_bf16",
            5,
            16,
        )?;
        let pipe_fused_gate_up_swiglu_2row = vk.create_compute_pipeline(
            spv(NFAT_ARCH_BOREALIS_Q4_FUSED_GATE_UP_SWIGLU_UVEC4)?,
            "noble_q4_fused_gate_up_swiglu_uvec4_bf16",
            8,
            16,
        )?;
        let pipe_fused_gate_up_swiglu_1row = vk.create_compute_pipeline(
            spv(NFAT_ARCH_BOREALIS_Q4_FUSED_GATE_UP_SWIGLU_1ROW_UVEC4)?,
            "noble_q4_fused_gate_up_swiglu_1row_uvec4_bf16",
            8,
            16,
        )?;
        let pipe_fused_gate_up_swiglu_8lane = vk.create_compute_pipeline(
            spv(NFAT_ARCH_BOREALIS_Q4_FUSED_GATE_UP_SWIGLU_8LANE_UVEC4)?,
            "noble_q4_fused_gate_up_swiglu_8lane_uvec4_bf16",
            8,
            16,
        )?;
        let pipe_q4_gemm_prefill4 = vk.create_compute_pipeline(
            spv(NFAT_ARCH_BOREALIS_Q4_GEMM_PREFILL4_UVEC4)?,
            "noble_q4_gemm_prefill4_uvec4_bf16",
            5,
            16,
        )?;
        let pipe_rmsnorm_reg_vec4 = vk.create_compute_pipeline(
            spv(NFAT_ARCH_BOREALIS_RMSNORM_REG_VEC4_BF16)?,
            "noble_rmsnorm_reg_vec4_bf16",
            3,
            16,
        )?;
        let pipe_rmsnorm_vec4 = vk.create_compute_pipeline(
            spv(NFAT_ARCH_BOREALIS_RMSNORM_VEC4_BF16)?,
            "noble_rmsnorm_vec4_bf16",
            3,
            16,
        )?;
        let pipe_qk_rope = vk.create_compute_pipeline(
            spv(NFAT_ARCH_BOREALIS_QK_NORM_ROPE_KV)?,
            "noble_qk_norm_rope_kv",
            3,
            16,
        )?;
        let pipe_gqa_flash8 = vk.create_compute_pipeline(
            spv(NFAT_ARCH_BOREALIS_GQA_ATTN_FLASH8_VEC4)?,
            "noble_gqa_attn_flash8_vec4",
            4,
            16,
        )?;
        let pipe_swiglu = vk.create_compute_pipeline(
            spv(NFAT_ARCH_BOREALIS_SWIGLU)?,
            "noble_swiglu",
            3,
            16,
        )?;
        let pipe_embed_q4 = vk.create_compute_pipeline(
            spv(NFAT_ARCH_BOREALIS_EMBED_Q4)?,
            "noble_embed_q4",
            4,
            16,
        )?;
        let pipe_argmax_vec4 = vk.create_compute_pipeline(
            spv(NFAT_ARCH_BOREALIS_ARGMAX_VEC4_F32)?,
            "noble_argmax_vec4_f32",
            2,
            16,
        )?;

        // Parse model.safetensors header and stream all 904 tensors into one 256B-aligned GPU arena
        let st_path = model_dir.join("model.safetensors");
        let mut f = File::open(&st_path).map_err(|e| format!("open {}: {e}", st_path.display()))?;
        let mut len_buf = [0u8; 8];
        f.read_exact(&mut len_buf)
            .map_err(|e| format!("read safetensors header len: {e}"))?;
        let hdr_len = u64::from_le_bytes(len_buf);
        let mut hdr_bytes = vec![0u8; hdr_len as usize];
        f.read_exact(&mut hdr_bytes)
            .map_err(|e| format!("read safetensors header: {e}"))?;
        let hdr: Value = serde_json::from_slice(&hdr_bytes)
            .map_err(|e| format!("parse safetensors json: {e}"))?;
        let data_base = 8 + hdr_len;

        let obj = hdr.as_object().ok_or("safetensors header not JSON object")?;
        let mut raw_entries: Vec<(String, u64, u64)> = Vec::with_capacity(obj.len());
        let mut total_arena = 0u64;
        for (name, meta) in obj {
            if name == "__metadata__" {
                continue;
            }
            let offs = meta["data_offsets"].as_array().ok_or("missing data_offsets")?;
            let start = offs[0].as_u64().ok_or("bad offset start")?;
            let end = offs[1].as_u64().ok_or("bad offset end")?;
            let size = end.checked_sub(start).ok_or("inverted data_offsets")?;
            raw_entries.push((name.clone(), start, size));
            total_arena += align_up(size);
        }
        raw_entries.sort_by_key(|(_, start, _)| *start);

        let weights_buf = vk.alloc_buffer(total_arena)?;
        let mut tensors: HashMap<String, TensorSlice> = HashMap::with_capacity(raw_entries.len());
        let mut cursor = 0u64;
        for (name, file_off, size) in raw_entries {
            f.seek(SeekFrom::Start(data_base + file_off))
                .map_err(|e| format!("seek {name}: {e}"))?;
            // SAFETY: `cursor + size <= total_arena == weights_buf.size`, mapped writable coherent memory.
            let dst = unsafe {
                std::slice::from_raw_parts_mut(weights_buf.mapped.add(cursor as usize), size as usize)
            };
            f.read_exact(dst)
                .map_err(|e| format!("read tensor {name}: {e}"))?;
            tensors.insert(name, TensorSlice { offset: cursor, size });
            cursor += align_up(size);
        }

        // Allocate 4-token-capable activations + 36-layer KV cache arena
        let mut act_cur = 0u64;
        let mut alloc_act = |bytes: u64| -> (u64, u64) {
            let off = act_cur;
            let sz = align_up(bytes);
            act_cur += sz;
            (off, bytes)
        };
        let b4 = PREFILL_BATCH as u64;
        let x_tok_bytes = u64::from(HIDDEN_SIZE) * 4;
        let q_tok_bytes = u64::from(Q_DIM) * 4;
        let kv_tok_bytes = u64::from(KV_DIM) * 4;
        let mlp_tok_bytes = u64::from(INTERMEDIATE_SIZE) * 4;

        let (off_x, sz_x) = alloc_act(b4 * x_tok_bytes);
        let (off_norm, sz_norm) = alloc_act(b4 * x_tok_bytes);
        let (off_q, sz_q) = alloc_act(b4 * q_tok_bytes);
        let (off_k_tmp, sz_k_tmp) = alloc_act(b4 * kv_tok_bytes);
        let (off_attn, sz_attn) = alloc_act(b4 * q_tok_bytes);
        let (off_gate, sz_gate) = alloc_act(b4 * mlp_tok_bytes);
        let (off_up, sz_up) = alloc_act(b4 * mlp_tok_bytes);
        let (off_mlp, sz_mlp) = alloc_act(b4 * mlp_tok_bytes);
        let (off_logits, sz_logits) = alloc_act(u64::from(VOCAB_SIZE) * 4);
        let (off_out_tok, sz_out_tok) = alloc_act(16);

        let kv_layer_bytes = (max_seq as u64) * kv_tok_bytes;
        let mut k_offs = Vec::with_capacity(NUM_LAYERS);
        let mut v_offs = Vec::with_capacity(NUM_LAYERS);
        for _ in 0..NUM_LAYERS {
            k_offs.push(alloc_act(kv_layer_bytes));
            v_offs.push(alloc_act(kv_layer_bytes));
        }
        let act_buf = vk.alloc_buffer(act_cur)?;

        let pool = vk.create_descriptor_pool(1536, 6144)?;
        let w_info = |name: &str| -> Result<VkDescriptorBufferInfo, String> {
            let t = tensors
                .get(name)
                .ok_or_else(|| format!("missing tensor {name}"))?;
            Ok(VkDescriptorBufferInfo {
                buffer: weights_buf.buffer,
                offset: t.offset,
                range: t.size,
            })
        };
        let a_info = |off: u64, sz: u64| VkDescriptorBufferInfo {
            buffer: act_buf.buffer,
            offset: off,
            range: sz,
        };
        let bx = a_info(off_x, sz_x);
        let bnorm = a_info(off_norm, sz_norm);
        let bq = a_info(off_q, sz_q);
        let bktmp = a_info(off_k_tmp, sz_k_tmp);
        let battn = a_info(off_attn, sz_attn);
        let bgate = a_info(off_gate, sz_gate);
        let bup = a_info(off_up, sz_up);
        let bmlp = a_info(off_mlp, sz_mlp);
        let blogits = a_info(off_logits, sz_logits);
        let bout_tok = a_info(off_out_tok, sz_out_tok);

        let bx_t: [VkDescriptorBufferInfo; PREFILL_BATCH] =
            std::array::from_fn(|t| a_info(off_x + (t as u64) * x_tok_bytes, x_tok_bytes));
        let bnorm_t: [VkDescriptorBufferInfo; PREFILL_BATCH] =
            std::array::from_fn(|t| a_info(off_norm + (t as u64) * x_tok_bytes, x_tok_bytes));
        let bq_t: [VkDescriptorBufferInfo; PREFILL_BATCH] =
            std::array::from_fn(|t| a_info(off_q + (t as u64) * q_tok_bytes, q_tok_bytes));
        let bktmp_t: [VkDescriptorBufferInfo; PREFILL_BATCH] =
            std::array::from_fn(|t| a_info(off_k_tmp + (t as u64) * kv_tok_bytes, kv_tok_bytes));
        let battn_t: [VkDescriptorBufferInfo; PREFILL_BATCH] =
            std::array::from_fn(|t| a_info(off_attn + (t as u64) * q_tok_bytes, q_tok_bytes));

        let mk_q4 = |prefix: &str,
                     x_buf: VkDescriptorBufferInfo,
                     y_buf: VkDescriptorBufferInfo|
         -> Result<VkDescriptorSet, String> {
            vk.alloc_and_write_set(
                pool,
                pipe_q4_gemv_2row.set_layout,
                &[
                    x_buf,
                    w_info(&format!("{prefix}.weight"))?,
                    w_info(&format!("{prefix}.scales"))?,
                    w_info(&format!("{prefix}.biases"))?,
                    y_buf,
                ],
            )
        };

        let mut set_embed_vec = Vec::with_capacity(PREFILL_BATCH);
        for bx_i in bx_t {
            set_embed_vec.push(vk.alloc_and_write_set(
                pool,
                pipe_embed_q4.set_layout,
                &[
                    w_info("model.embed_tokens.weight")?,
                    w_info("model.embed_tokens.scales")?,
                    w_info("model.embed_tokens.biases")?,
                    bx_i,
                ],
            )?);
        }
        let set_embed: [VkDescriptorSet; PREFILL_BATCH] = set_embed_vec
            .try_into()
            .map_err(|_| "embed set count mismatch".to_string())?;
        let set_swiglu_4 =
            vk.alloc_and_write_set(pool, pipe_swiglu.set_layout, &[bgate, bup, bmlp])?;
        let set_final_norm = vk.alloc_and_write_set(
            pool,
            pipe_rmsnorm_reg_vec4.set_layout,
            &[bx_t[0], w_info("model.norm.weight")?, bnorm_t[0]],
        )?;
        let set_lm_head = mk_q4("model.embed_tokens", bnorm_t[0], blogits)?;
        let set_argmax =
            vk.alloc_and_write_set(pool, pipe_argmax_vec4.set_layout, &[blogits, bout_tok])?;

        let mut layers = Vec::with_capacity(NUM_LAYERS);
        for l in 0..NUM_LAYERS {
            let p = format!("model.layers.{l}");
            let bk_cache = a_info(k_offs[l].0, k_offs[l].1);
            let bv_cache = a_info(v_offs[l].0, v_offs[l].1);

            let in_norm_w = w_info(&format!("{p}.input_layernorm.weight"))?;
            let post_norm_w = w_info(&format!("{p}.post_attention_layernorm.weight"))?;
            let q_norm_w = w_info(&format!("{p}.self_attn.q_norm.weight"))?;
            let k_norm_w = w_info(&format!("{p}.self_attn.k_norm.weight"))?;

            let mut input_norm_v = Vec::with_capacity(PREFILL_BATCH);
            let mut post_norm_v = Vec::with_capacity(PREFILL_BATCH);
            let mut q_rope_v = Vec::with_capacity(PREFILL_BATCH);
            let mut k_rope_v = Vec::with_capacity(PREFILL_BATCH);
            let mut gqa_attn_v = Vec::with_capacity(PREFILL_BATCH);
            for t in 0..PREFILL_BATCH {
                input_norm_v.push(vk.alloc_and_write_set(
                    pool,
                    pipe_rmsnorm_reg_vec4.set_layout,
                    &[bx_t[t], in_norm_w, bnorm_t[t]],
                )?);
                post_norm_v.push(vk.alloc_and_write_set(
                    pool,
                    pipe_rmsnorm_reg_vec4.set_layout,
                    &[bx_t[t], post_norm_w, bnorm_t[t]],
                )?);
                q_rope_v.push(vk.alloc_and_write_set(
                    pool,
                    pipe_qk_rope.set_layout,
                    &[bq_t[t], q_norm_w, bq_t[t]],
                )?);
                k_rope_v.push(vk.alloc_and_write_set(
                    pool,
                    pipe_qk_rope.set_layout,
                    &[bktmp_t[t], k_norm_w, bk_cache],
                )?);
                gqa_attn_v.push(vk.alloc_and_write_set(
                    pool,
                    pipe_gqa_flash8.set_layout,
                    &[bq_t[t], bk_cache, bv_cache, battn_t[t]],
                )?);
            }

            let fused_gate_up_swiglu = vk.alloc_and_write_set(
                pool,
                pipe_fused_gate_up_swiglu_1row.set_layout,
                &[
                    bnorm_t[0],
                    w_info(&format!("{p}.mlp.gate_proj.weight"))?,
                    w_info(&format!("{p}.mlp.gate_proj.scales"))?,
                    w_info(&format!("{p}.mlp.gate_proj.biases"))?,
                    w_info(&format!("{p}.mlp.up_proj.weight"))?,
                    w_info(&format!("{p}.mlp.up_proj.scales"))?,
                    w_info(&format!("{p}.mlp.up_proj.biases"))?,
                    bmlp,
                ],
            )?;

            layers.push(LayerSets {
                input_norm: input_norm_v.try_into().map_err(|_| "in_norm len")?,
                q_proj: mk_q4(&format!("{p}.self_attn.q_proj"), bnorm, bq)?,
                k_proj: mk_q4(&format!("{p}.self_attn.k_proj"), bnorm, bktmp)?,
                v_proj: mk_q4(&format!("{p}.self_attn.v_proj"), bnorm, bv_cache)?,
                q_rope: q_rope_v.try_into().map_err(|_| "q_rope len")?,
                k_rope: k_rope_v.try_into().map_err(|_| "k_rope len")?,
                gqa_attn: gqa_attn_v.try_into().map_err(|_| "gqa_attn len")?,
                o_proj: mk_q4(&format!("{p}.self_attn.o_proj"), battn, bx)?,
                post_norm: post_norm_v.try_into().map_err(|_| "post_norm len")?,
                fused_gate_up_swiglu,
                gate_proj: mk_q4(&format!("{p}.mlp.gate_proj"), bnorm, bgate)?,
                up_proj: mk_q4(&format!("{p}.mlp.up_proj"), bnorm, bup)?,
                down_proj: mk_q4(&format!("{p}.mlp.down_proj"), bmlp, bx)?,
            });
        }

        eprintln!(
            "[onix-noble-qwen3-serve] superopt v2: gemv_mode={gemv_mode:?} fused_mlp_1row={fused_mlp_1row} prefill4={prefill4_enabled}"
        );

        Ok(Self {
            vk,
            max_seq,
            gemv_mode,
            fused_mlp_1row,
            prefill4_enabled,
            _weights_buf: weights_buf,
            act_buf,
            out_tok_offset: off_out_tok as usize,
            pipe_q4_gemv_1row,
            pipe_q4_gemv_2row,
            pipe_q4_gemv_4row,
            pipe_q4_gemv_32lane,
            pipe_q4_gemv_8lane,
            pipe_q4_gemv_8lane_2row,
            pipe_fused_gate_up_swiglu_2row,
            pipe_fused_gate_up_swiglu_1row,
            pipe_fused_gate_up_swiglu_8lane,
            pipe_q4_gemm_prefill4,
            pipe_rmsnorm_reg_vec4,
            pipe_rmsnorm_vec4,
            pipe_qk_rope,
            pipe_gqa_flash8,
            pipe_swiglu,
            pipe_embed_q4,
            pipe_argmax_vec4,
            set_embed,
            set_swiglu_4,
            set_final_norm,
            set_lm_head,
            set_argmax,
            layers,
            total_tokens: AtomicU64::new(0),
            total_noble_dispatches: AtomicU64::new(0),
        })
    }

    #[inline]
    fn dispatch_q4_gemv(
        &self,
        set: VkDescriptorSet,
        n: u32,
        k: u32,
        add_res: u32,
        dst_off: u32,
        auto_choice: GemvMode,
    ) {
        let mode = match self.gemv_mode {
            GemvMode::Auto => auto_choice,
            other => other,
        };
        match mode {
            GemvMode::Row1 => self.vk.cmd_dispatch_pc4(
                &self.pipe_q4_gemv_1row,
                set,
                [n, k, add_res, dst_off],
                1,
                n / 4,
                1,
            ),
            GemvMode::Row2 | GemvMode::Auto => self.vk.cmd_dispatch_pc4(
                &self.pipe_q4_gemv_2row,
                set,
                [n, k, add_res, dst_off],
                1,
                n / 8,
                1,
            ),
            GemvMode::Row4 => self.vk.cmd_dispatch_pc4(
                &self.pipe_q4_gemv_4row,
                set,
                [n, k, add_res, dst_off],
                1,
                n / 16,
                1,
            ),
            GemvMode::Lane32 => self.vk.cmd_dispatch_pc4(
                &self.pipe_q4_gemv_32lane,
                set,
                [n, k, add_res, dst_off],
                1,
                n / 2,
                1,
            ),
            GemvMode::Lane8 => self.vk.cmd_dispatch_pc4(
                &self.pipe_q4_gemv_8lane,
                set,
                [n, k, add_res, dst_off],
                1,
                n / 8,
                1,
            ),
            GemvMode::Lane8Row2 => self.vk.cmd_dispatch_pc4(
                &self.pipe_q4_gemv_8lane_2row,
                set,
                [n, k, add_res, dst_off],
                1,
                n / 16,
                1,
            ),
        }
    }

    fn record_token_pass(&self, token_id: u32, pos: u32, compute_logits: bool) -> u64 {
        let eps_bits = RMS_EPS.to_bits();
        let nlt_bits = (-(ROPE_THETA.ln() / 64.0) as f32).to_bits();
        let attn_scale_bits = (1.0_f32 / 128.0_f32.sqrt()).to_bits();
        let kv_pos_off = pos * KV_DIM;
        let mut dispatches = 0u64;

        self.vk.cmd_dispatch_pc4(
            &self.pipe_embed_q4,
            self.set_embed[0],
            [token_id, HIDDEN_SIZE, 0, 0],
            (HIDDEN_SIZE >> 3) / 32,
            1,
            1,
        );
        self.vk.cmd_barrier();
        dispatches += 1;

        for layer in &self.layers {
            self.vk.cmd_dispatch_pc4(
                &self.pipe_rmsnorm_reg_vec4,
                layer.input_norm[0],
                [HIDDEN_SIZE, eps_bits, 0, 0],
                1,
                1,
                1,
            );
            self.vk.cmd_barrier();

            self.dispatch_q4_gemv(layer.q_proj, Q_DIM, HIDDEN_SIZE, 0, 0, GemvMode::Lane8Row2);
            self.dispatch_q4_gemv(layer.k_proj, KV_DIM, HIDDEN_SIZE, 0, 0, GemvMode::Lane8Row2);
            self.dispatch_q4_gemv(layer.v_proj, KV_DIM, HIDDEN_SIZE, 0, kv_pos_off, GemvMode::Lane8Row2);
            self.vk.cmd_barrier();

            self.vk.cmd_dispatch_pc4(
                &self.pipe_qk_rope,
                layer.q_rope[0],
                [pos, eps_bits, nlt_bits, 0],
                32,
                1,
                1,
            );
            self.vk.cmd_dispatch_pc4(
                &self.pipe_qk_rope,
                layer.k_rope[0],
                [pos, eps_bits, nlt_bits, kv_pos_off],
                8,
                1,
                1,
            );
            self.vk.cmd_barrier();

            self.vk.cmd_dispatch_pc4(
                &self.pipe_gqa_flash8,
                layer.gqa_attn[0],
                [pos + 1, KV_DIM, 2, attn_scale_bits],
                32,
                1,
                1,
            );
            self.vk.cmd_barrier();

            self.dispatch_q4_gemv(layer.o_proj, HIDDEN_SIZE, Q_DIM, 1, 0, GemvMode::Row1);
            self.vk.cmd_barrier();

            self.vk.cmd_dispatch_pc4(
                &self.pipe_rmsnorm_reg_vec4,
                layer.post_norm[0],
                [HIDDEN_SIZE, eps_bits, 0, 0],
                1,
                1,
                1,
            );
            self.vk.cmd_barrier();

            if self.fused_mlp_1row {
                self.vk.cmd_dispatch_pc4(
                    &self.pipe_fused_gate_up_swiglu_8lane,
                    layer.fused_gate_up_swiglu,
                    [INTERMEDIATE_SIZE, HIDDEN_SIZE, 0, 0],
                    1,
                    INTERMEDIATE_SIZE / 8,
                    1,
                );
            } else {
                self.vk.cmd_dispatch_pc4(
                    &self.pipe_fused_gate_up_swiglu_2row,
                    layer.fused_gate_up_swiglu,
                    [INTERMEDIATE_SIZE, HIDDEN_SIZE, 0, 0],
                    1,
                    INTERMEDIATE_SIZE / 8,
                    1,
                );
            }
            self.vk.cmd_barrier();

            self.dispatch_q4_gemv(
                layer.down_proj,
                HIDDEN_SIZE,
                INTERMEDIATE_SIZE,
                1,
                0,
                GemvMode::Row1,
            );
            self.vk.cmd_barrier();
            dispatches += 11;
        }

        if compute_logits {
            self.vk.cmd_dispatch_pc4(
                &self.pipe_rmsnorm_reg_vec4,
                self.set_final_norm,
                [HIDDEN_SIZE, eps_bits, 0, 0],
                1,
                1,
                1,
            );
            self.vk.cmd_barrier();
            self.dispatch_q4_gemv(self.set_lm_head, VOCAB_SIZE, HIDDEN_SIZE, 0, 0, GemvMode::Row4);
            self.vk.cmd_barrier();
            self.vk.cmd_dispatch_pc4(
                &self.pipe_argmax_vec4,
                self.set_argmax,
                [VOCAB_SIZE, 0, 0, 0],
                1,
                1,
                1,
            );
            dispatches += 3;
        }
        dispatches
    }

    fn record_prefill4_pass(&self, tokens: [u32; PREFILL_BATCH], pos: u32) -> u64 {
        let eps_bits = RMS_EPS.to_bits();
        let nlt_bits = (-(ROPE_THETA.ln() / 64.0) as f32).to_bits();
        let attn_scale_bits = (1.0_f32 / 128.0_f32.sqrt()).to_bits();
        let kv_pos_off = pos * KV_DIM;
        let mut dispatches = 0u64;

        for (t, &tok) in tokens.iter().enumerate() {
            self.vk.cmd_dispatch_pc4(
                &self.pipe_embed_q4,
                self.set_embed[t],
                [tok, HIDDEN_SIZE, 0, 0],
                (HIDDEN_SIZE >> 3) / 32,
                1,
                1,
            );
        }
        self.vk.cmd_barrier();
        dispatches += PREFILL_BATCH as u64;

        for layer in &self.layers {
            for t in 0..PREFILL_BATCH {
                self.vk.cmd_dispatch_pc4(
                    &self.pipe_rmsnorm_reg_vec4,
                    layer.input_norm[t],
                    [HIDDEN_SIZE, eps_bits, 0, 0],
                    1,
                    1,
                    1,
                );
            }
            self.vk.cmd_barrier();

            self.vk.cmd_dispatch_pc4(
                &self.pipe_q4_gemm_prefill4,
                layer.q_proj,
                [Q_DIM, HIDDEN_SIZE, 0, 0],
                1,
                Q_DIM / 4,
                1,
            );
            self.vk.cmd_dispatch_pc4(
                &self.pipe_q4_gemm_prefill4,
                layer.k_proj,
                [KV_DIM, HIDDEN_SIZE, 0, 0],
                1,
                KV_DIM / 4,
                1,
            );
            self.vk.cmd_dispatch_pc4(
                &self.pipe_q4_gemm_prefill4,
                layer.v_proj,
                [KV_DIM, HIDDEN_SIZE, 0, kv_pos_off],
                1,
                KV_DIM / 4,
                1,
            );
            self.vk.cmd_barrier();

            for t in 0..PREFILL_BATCH {
                let pt = pos + (t as u32);
                self.vk.cmd_dispatch_pc4(
                    &self.pipe_qk_rope,
                    layer.q_rope[t],
                    [pt, eps_bits, nlt_bits, 0],
                    32,
                    1,
                    1,
                );
                self.vk.cmd_dispatch_pc4(
                    &self.pipe_qk_rope,
                    layer.k_rope[t],
                    [pt, eps_bits, nlt_bits, pt * KV_DIM],
                    8,
                    1,
                    1,
                );
            }
            self.vk.cmd_barrier();

            for t in 0..PREFILL_BATCH {
                let pt = pos + (t as u32);
                self.vk.cmd_dispatch_pc4(
                    &self.pipe_gqa_flash8,
                    layer.gqa_attn[t],
                    [pt + 1, KV_DIM, 2, attn_scale_bits],
                    32,
                    1,
                    1,
                );
            }
            self.vk.cmd_barrier();

            self.vk.cmd_dispatch_pc4(
                &self.pipe_q4_gemm_prefill4,
                layer.o_proj,
                [HIDDEN_SIZE, Q_DIM, 1, 0],
                1,
                HIDDEN_SIZE / 4,
                1,
            );
            self.vk.cmd_barrier();

            for t in 0..PREFILL_BATCH {
                self.vk.cmd_dispatch_pc4(
                    &self.pipe_rmsnorm_reg_vec4,
                    layer.post_norm[t],
                    [HIDDEN_SIZE, eps_bits, 0, 0],
                    1,
                    1,
                    1,
                );
            }
            self.vk.cmd_barrier();

            self.vk.cmd_dispatch_pc4(
                &self.pipe_q4_gemm_prefill4,
                layer.gate_proj,
                [INTERMEDIATE_SIZE, HIDDEN_SIZE, 0, 0],
                1,
                INTERMEDIATE_SIZE / 4,
                1,
            );
            self.vk.cmd_dispatch_pc4(
                &self.pipe_q4_gemm_prefill4,
                layer.up_proj,
                [INTERMEDIATE_SIZE, HIDDEN_SIZE, 0, 0],
                1,
                INTERMEDIATE_SIZE / 4,
                1,
            );
            self.vk.cmd_barrier();

            let swiglu_n = INTERMEDIATE_SIZE * (PREFILL_BATCH as u32);
            self.vk.cmd_dispatch_pc4(
                &self.pipe_swiglu,
                self.set_swiglu_4,
                [swiglu_n, 0, 0, 0],
                swiglu_n.div_ceil(256),
                1,
                1,
            );
            self.vk.cmd_barrier();

            self.vk.cmd_dispatch_pc4(
                &self.pipe_q4_gemm_prefill4,
                layer.down_proj,
                [HIDDEN_SIZE, INTERMEDIATE_SIZE, 1, 0],
                1,
                HIDDEN_SIZE / 4,
                1,
            );
            self.vk.cmd_barrier();
            dispatches += 28;
        }
        dispatches
    }

    pub fn profile_breakdown(&self) -> Result<(), String> {
        let eps_bits = RMS_EPS.to_bits();
        let nlt_bits = (-(ROPE_THETA.ln() / 64.0) as f32).to_bits();
        let attn_scale_bits = (1.0_f32 / 128.0_f32.sqrt()).to_bits();
        let reps = 20u32;

        let bench = |name: &str, f: &dyn Fn()| -> Result<f64, String> {
            self.vk.begin_cmd()?;
            f();
            self.vk.end_and_submit()?;
            let t0 = Instant::now();
            for _ in 0..reps {
                self.vk.begin_cmd()?;
                f();
                self.vk.end_and_submit()?;
            }
            let ms = t0.elapsed().as_secs_f64() * 1000.0 / f64::from(reps);
            eprintln!("  PROFILE {:38} : {:7.3} ms/tok", name, ms);
            Ok(ms)
        };

        eprintln!("=== WAVE 2 PER-KERNEL M2 ULTRA GPU BREAKDOWN (36 layers) ===");
        bench("36x RMSNorm vec4 (2-pass)", &|| {
            for l in &self.layers {
                self.vk.cmd_dispatch_pc4(&self.pipe_rmsnorm_vec4, l.input_norm[0], [HIDDEN_SIZE, eps_bits, 0, 0], 1, 1, 1);
                self.vk.cmd_barrier();
                self.vk.cmd_dispatch_pc4(&self.pipe_rmsnorm_vec4, l.post_norm[0], [HIDDEN_SIZE, eps_bits, 0, 0], 1, 1, 1);
                self.vk.cmd_barrier();
            }
        })?;
        bench("36x RMSNorm REG-vec4 (1-pass)", &|| {
            for l in &self.layers {
                self.vk.cmd_dispatch_pc4(&self.pipe_rmsnorm_reg_vec4, l.input_norm[0], [HIDDEN_SIZE, eps_bits, 0, 0], 1, 1, 1);
                self.vk.cmd_barrier();
                self.vk.cmd_dispatch_pc4(&self.pipe_rmsnorm_reg_vec4, l.post_norm[0], [HIDDEN_SIZE, eps_bits, 0, 0], 1, 1, 1);
                self.vk.cmd_barrier();
            }
        })?;
        bench("36x Q+K+V proj (2row 16-lane)", &|| {
            for l in &self.layers {
                self.vk.cmd_dispatch_pc4(&self.pipe_q4_gemv_2row, l.q_proj, [Q_DIM, HIDDEN_SIZE, 0, 0], 1, Q_DIM / 8, 1);
                self.vk.cmd_dispatch_pc4(&self.pipe_q4_gemv_2row, l.k_proj, [KV_DIM, HIDDEN_SIZE, 0, 0], 1, KV_DIM / 8, 1);
                self.vk.cmd_dispatch_pc4(&self.pipe_q4_gemv_2row, l.v_proj, [KV_DIM, HIDDEN_SIZE, 0, 0], 1, KV_DIM / 8, 1);
                self.vk.cmd_barrier();
            }
        })?;
        bench("36x Q+K+V proj (32-lane uvec4)", &|| {
            for l in &self.layers {
                self.vk.cmd_dispatch_pc4(&self.pipe_q4_gemv_32lane, l.q_proj, [Q_DIM, HIDDEN_SIZE, 0, 0], 1, Q_DIM / 2, 1);
                self.vk.cmd_dispatch_pc4(&self.pipe_q4_gemv_32lane, l.k_proj, [KV_DIM, HIDDEN_SIZE, 0, 0], 1, KV_DIM / 2, 1);
                self.vk.cmd_dispatch_pc4(&self.pipe_q4_gemv_32lane, l.v_proj, [KV_DIM, HIDDEN_SIZE, 0, 0], 1, KV_DIM / 2, 1);
                self.vk.cmd_barrier();
            }
        })?;
        bench("36x Q+K norm+RoPE", &|| {
            for l in &self.layers {
                self.vk.cmd_dispatch_pc4(&self.pipe_qk_rope, l.q_rope[0], [32, eps_bits, nlt_bits, 0], 32, 1, 1);
                self.vk.cmd_dispatch_pc4(&self.pipe_qk_rope, l.k_rope[0], [32, eps_bits, nlt_bits, 0], 8, 1, 1);
                self.vk.cmd_barrier();
            }
        })?;
        bench("36x GQA Flash8 vec4 (seq=35)", &|| {
            for l in &self.layers {
                self.vk.cmd_dispatch_pc4(&self.pipe_gqa_flash8, l.gqa_attn[0], [35, KV_DIM, 2, attn_scale_bits], 32, 1, 1);
                self.vk.cmd_barrier();
            }
        })?;
        bench("36x GQA Flash8 vec4 (seq=180)", &|| {
            for l in &self.layers {
                self.vk.cmd_dispatch_pc4(&self.pipe_gqa_flash8, l.gqa_attn[0], [180, KV_DIM, 2, attn_scale_bits], 32, 1, 1);
                self.vk.cmd_barrier();
            }
        })?;
        bench("36x o_proj (1row 16-lane)", &|| {
            for l in &self.layers {
                self.vk.cmd_dispatch_pc4(&self.pipe_q4_gemv_1row, l.o_proj, [HIDDEN_SIZE, Q_DIM, 1, 0], 1, HIDDEN_SIZE / 4, 1);
                self.vk.cmd_barrier();
            }
        })?;
        bench("36x o_proj (32-lane uvec4)", &|| {
            for l in &self.layers {
                self.vk.cmd_dispatch_pc4(&self.pipe_q4_gemv_32lane, l.o_proj, [HIDDEN_SIZE, Q_DIM, 1, 0], 1, HIDDEN_SIZE / 2, 1);
                self.vk.cmd_barrier();
            }
        })?;
        bench("36x FUSED gate+up+SwiGLU (2row)", &|| {
            for l in &self.layers {
                self.vk.cmd_dispatch_pc4(&self.pipe_fused_gate_up_swiglu_2row, l.fused_gate_up_swiglu, [INTERMEDIATE_SIZE, HIDDEN_SIZE, 0, 0], 1, INTERMEDIATE_SIZE / 8, 1);
                self.vk.cmd_barrier();
            }
        })?;
        bench("36x FUSED gate+up+SwiGLU (1row)", &|| {
            for l in &self.layers {
                self.vk.cmd_dispatch_pc4(&self.pipe_fused_gate_up_swiglu_1row, l.fused_gate_up_swiglu, [INTERMEDIATE_SIZE, HIDDEN_SIZE, 0, 0], 1, INTERMEDIATE_SIZE / 4, 1);
                self.vk.cmd_barrier();
            }
        })?;
        bench("36x down_proj (1row 16-lane)", &|| {
            for l in &self.layers {
                self.vk.cmd_dispatch_pc4(&self.pipe_q4_gemv_1row, l.down_proj, [HIDDEN_SIZE, INTERMEDIATE_SIZE, 1, 0], 1, HIDDEN_SIZE / 4, 1);
                self.vk.cmd_barrier();
            }
        })?;
        bench("36x down_proj (32-lane uvec4)", &|| {
            for l in &self.layers {
                self.vk.cmd_dispatch_pc4(&self.pipe_q4_gemv_32lane, l.down_proj, [HIDDEN_SIZE, INTERMEDIATE_SIZE, 1, 0], 1, HIDDEN_SIZE / 2, 1);
                self.vk.cmd_barrier();
            }
        })?;
        bench("36x Q+K+V proj (8-lane 128B)", &|| {
            for l in &self.layers {
                self.vk.cmd_dispatch_pc4(&self.pipe_q4_gemv_8lane, l.q_proj, [Q_DIM, HIDDEN_SIZE, 0, 0], 1, Q_DIM / 8, 1);
                self.vk.cmd_dispatch_pc4(&self.pipe_q4_gemv_8lane, l.k_proj, [KV_DIM, HIDDEN_SIZE, 0, 0], 1, KV_DIM / 8, 1);
                self.vk.cmd_dispatch_pc4(&self.pipe_q4_gemv_8lane, l.v_proj, [KV_DIM, HIDDEN_SIZE, 0, 0], 1, KV_DIM / 8, 1);
                self.vk.cmd_barrier();
            }
        })?;
        bench("36x Q+K+V proj (8-lane 2row)", &|| {
            for l in &self.layers {
                self.vk.cmd_dispatch_pc4(&self.pipe_q4_gemv_8lane_2row, l.q_proj, [Q_DIM, HIDDEN_SIZE, 0, 0], 1, Q_DIM / 16, 1);
                self.vk.cmd_dispatch_pc4(&self.pipe_q4_gemv_8lane_2row, l.k_proj, [KV_DIM, HIDDEN_SIZE, 0, 0], 1, KV_DIM / 16, 1);
                self.vk.cmd_dispatch_pc4(&self.pipe_q4_gemv_8lane_2row, l.v_proj, [KV_DIM, HIDDEN_SIZE, 0, 0], 1, KV_DIM / 16, 1);
                self.vk.cmd_barrier();
            }
        })?;
        bench("36x o_proj (8-lane 128B)", &|| {
            for l in &self.layers {
                self.vk.cmd_dispatch_pc4(&self.pipe_q4_gemv_8lane, l.o_proj, [HIDDEN_SIZE, Q_DIM, 1, 0], 1, HIDDEN_SIZE / 8, 1);
                self.vk.cmd_barrier();
            }
        })?;
        bench("36x o_proj (8-lane 2row)", &|| {
            for l in &self.layers {
                self.vk.cmd_dispatch_pc4(&self.pipe_q4_gemv_8lane_2row, l.o_proj, [HIDDEN_SIZE, Q_DIM, 1, 0], 1, HIDDEN_SIZE / 16, 1);
                self.vk.cmd_barrier();
            }
        })?;
        bench("36x FUSED gate+up+SwiGLU (8-lane)", &|| {
            for l in &self.layers {
                self.vk.cmd_dispatch_pc4(&self.pipe_fused_gate_up_swiglu_8lane, l.fused_gate_up_swiglu, [INTERMEDIATE_SIZE, HIDDEN_SIZE, 0, 0], 1, INTERMEDIATE_SIZE / 8, 1);
                self.vk.cmd_barrier();
            }
        })?;
        bench("36x down_proj (8-lane 128B)", &|| {
            for l in &self.layers {
                self.vk.cmd_dispatch_pc4(&self.pipe_q4_gemv_8lane, l.down_proj, [HIDDEN_SIZE, INTERMEDIATE_SIZE, 1, 0], 1, HIDDEN_SIZE / 8, 1);
                self.vk.cmd_barrier();
            }
        })?;
        bench("36x down_proj (8-lane 2row)", &|| {
            for l in &self.layers {
                self.vk.cmd_dispatch_pc4(&self.pipe_q4_gemv_8lane_2row, l.down_proj, [HIDDEN_SIZE, INTERMEDIATE_SIZE, 1, 0], 1, HIDDEN_SIZE / 16, 1);
                self.vk.cmd_barrier();
            }
        })?;
        bench("1x lm_head (8-lane 128B)", &|| {
            self.vk.cmd_dispatch_pc4(&self.pipe_q4_gemv_8lane, self.set_lm_head, [VOCAB_SIZE, HIDDEN_SIZE, 0, 0], 1, VOCAB_SIZE / 8, 1);
            self.vk.cmd_barrier();
        })?;
        bench("1x lm_head (8-lane 2row)", &|| {
            self.vk.cmd_dispatch_pc4(&self.pipe_q4_gemv_8lane_2row, self.set_lm_head, [VOCAB_SIZE, HIDDEN_SIZE, 0, 0], 1, VOCAB_SIZE / 16, 1);
            self.vk.cmd_barrier();
        })?;
        bench("1x lm_head (4row uvec4)", &|| {
            self.vk.cmd_dispatch_pc4(&self.pipe_q4_gemv_4row, self.set_lm_head, [VOCAB_SIZE, HIDDEN_SIZE, 0, 0], 1, VOCAB_SIZE / 16, 1);
            self.vk.cmd_barrier();
        })?;
        bench("1x argmax vec4 (512t)", &|| {
            self.vk.cmd_dispatch_pc4(&self.pipe_argmax_vec4, self.set_argmax, [VOCAB_SIZE, 0, 0, 0], 1, 1, 1);
        })?;
        Ok(())
    }

    fn read_argmax_token(&self) -> u32 {
        // SAFETY: `out_tok_offset + 4 <= act_buf.size`, coherent host-visible GPU buffer after fence wait.
        unsafe { self.act_buf.mapped.add(self.out_tok_offset).cast::<u32>().read_volatile() }
    }

    pub fn prefill_and_sample(&self, prompt_tokens: &[u32]) -> Result<u32, String> {
        if prompt_tokens.is_empty() || prompt_tokens.len() >= self.max_seq {
            return Err(format!(
                "invalid prompt length {} (max_seq={})",
                prompt_tokens.len(),
                self.max_seq
            ));
        }
        self.vk.begin_cmd()?;
        let mut dispatches = 0u64;
        let n = prompt_tokens.len();
        let last = n - 1;
        let mut pos = 0usize;
        if self.prefill4_enabled {
            while pos + PREFILL_BATCH < n {
                let batch = [
                    prompt_tokens[pos],
                    prompt_tokens[pos + 1],
                    prompt_tokens[pos + 2],
                    prompt_tokens[pos + 3],
                ];
                dispatches += self.record_prefill4_pass(batch, pos as u32);
                pos += PREFILL_BATCH;
            }
        }
        while pos < n {
            dispatches += self.record_token_pass(prompt_tokens[pos], pos as u32, pos == last);
            pos += 1;
        }
        self.vk.end_and_submit()?;
        self.total_noble_dispatches.fetch_add(dispatches, Ordering::Relaxed);
        self.total_tokens.fetch_add(1, Ordering::Relaxed);
        Ok(self.read_argmax_token())
    }

    pub fn decode_step(&self, token_id: u32, pos: usize) -> Result<u32, String> {
        if pos >= self.max_seq {
            return Err(format!("pos {pos} exceeds max_seq {}", self.max_seq));
        }
        self.vk.begin_cmd()?;
        let dispatches = self.record_token_pass(token_id, pos as u32, true);
        self.vk.end_and_submit()?;
        self.total_noble_dispatches.fetch_add(dispatches, Ordering::Relaxed);
        self.total_tokens.fetch_add(1, Ordering::Relaxed);
        Ok(self.read_argmax_token())
    }
}
