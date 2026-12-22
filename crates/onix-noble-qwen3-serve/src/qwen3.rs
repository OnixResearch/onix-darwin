// SPDX-License-Identifier: Apache-2.0

//! 100% Noble-Admitted Model-Generic Transformer Borealis GPU Engine.
//!
//! Dynamically parses HuggingFace `config.json` + single-file or multi-shard
//! `model.safetensors[.index.json]` and selects optimal LMS-pinned Noble `NFAT` v3
//! SPIR-V 1.5 compute pipelines (`arch_id = 6..=34`) on Apple M2 Ultra (`G14D B1`):
//! - **Dynamic architecture geometry**: `num_hidden_layers`, `hidden_size`, `intermediate_size`,
//!   `num_attention_heads`, `num_key_value_heads`, `head_dim ∈ {64, 128}`, `vocab_size`,
//!   `rms_norm_eps`, `rope_theta`, tied OR untied `lm_head`, optional per-head QK-norm.
//! - **Compiler-emitted & superoptimized kernels**:
//!   - RMSNorm: 1-pass reg-cached `2560` (`arch_id=26`), compiler-emitted 1-pass reg-cached `4096`
//!     (`arch_id=34`), or universal dynamic `vec4` (`arch_id=19`).
//!   - RoPE + KV write: fused QK-norm + RoPE (`arch_id=11`) or compiler-emitted RoPE without
//!     QK-norm (`arch_id=32`, Llama-3/Qwen2.5/Mistral).
//!   - GQA FlashDecoding 8-SIMDgroup: `head_dim=128` (`arch_id=22`) or compiler-emitted `head_dim=64`
//!     (`arch_id=33`).
//!   - Borealis cost-model Q4 GEMV & Fused Gate+Up+SwiGLU schedule selection across `8-lane`,
//!     `8-lane 2-row`, `16-lane 1/2/4-row`, and `32-lane` `uvec4` kernels.
//!   - 4-token batched Q4 GEMM prefill (`arch_id=21`) when dimensions are 512-aligned.

use std::collections::{BTreeSet, HashMap};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use onix_darwin_core::noble_npkg_amx::{
    NFAT_ARCH_BOREALIS_ARGMAX_VEC4_F32, NFAT_ARCH_BOREALIS_EMBED_Q4,
    NFAT_ARCH_BOREALIS_GQA_ATTN_FLASH8_D64, NFAT_ARCH_BOREALIS_GQA_ATTN_FLASH8_VEC4,
    NFAT_ARCH_BOREALIS_Q4_FUSED_GATE_UP_SWIGLU_1ROW_UVEC4,
    NFAT_ARCH_BOREALIS_Q4_FUSED_GATE_UP_SWIGLU_8LANE_UVEC4,
    NFAT_ARCH_BOREALIS_Q4_FUSED_GATE_UP_SWIGLU_UVEC4, NFAT_ARCH_BOREALIS_Q4_GEMM_PREFILL4_UVEC4,
    NFAT_ARCH_BOREALIS_Q4_GEMV_UVEC4_16LANE, NFAT_ARCH_BOREALIS_Q4_GEMV_UVEC4_2ROW,
    NFAT_ARCH_BOREALIS_Q4_GEMV_UVEC4_32LANE, NFAT_ARCH_BOREALIS_Q4_GEMV_UVEC4_4ROW,
    NFAT_ARCH_BOREALIS_Q4_GEMV_UVEC4_8LANE, NFAT_ARCH_BOREALIS_Q4_GEMV_UVEC4_8LANE_2ROW,
    NFAT_ARCH_BOREALIS_QK_NORM_ROPE_KV, NFAT_ARCH_BOREALIS_RMSNORM_REG_VEC4_4096_BF16,
    NFAT_ARCH_BOREALIS_RMSNORM_REG_VEC4_BF16, NFAT_ARCH_BOREALIS_RMSNORM_VEC4_BF16,
    NFAT_ARCH_BOREALIS_ROPE_KV_NONORM_D128, NFAT_ARCH_BOREALIS_SWIGLU,
};
use serde::Serialize;
use serde_json::Value;

use crate::admit::AdmittedNobleBundle;
use crate::vulkan::{ComputePipeline, GpuBuffer, VkDescriptorBufferInfo, VkDescriptorSet, VulkanContext};

const PREFILL_BATCH: usize = 4;
const ALIGN: u64 = 256;

fn align_up(v: u64) -> u64 {
    v.div_ceil(ALIGN) * ALIGN
}

/// Model architecture & quantization geometry parsed dynamically from HuggingFace `config.json`.
#[derive(Clone, Debug, Serialize)]
pub struct ModelConfig {
    pub model_type: String,
    pub num_hidden_layers: usize,
    pub hidden_size: u32,
    pub intermediate_size: u32,
    pub num_attention_heads: u32,
    pub num_key_value_heads: u32,
    pub head_dim: u32,
    pub q_dim: u32,
    pub kv_dim: u32,
    pub gqa_ratio_shift: u32,
    pub vocab_size: u32,
    pub rms_norm_eps: f32,
    pub rope_theta: f64,
    pub tie_word_embeddings: bool,
    pub untied_lm_head_active: bool,
    pub has_qk_norm: bool,
    pub quant_group_size: u32,
    pub quant_bits: u32,
    pub eos_token_ids: Vec<u32>,
    pub shard_count: usize,
    pub tensor_count: usize,
    pub weights_arena_bytes: u64,
    pub selected_rmsnorm_arch_id: u32,
    pub selected_rope_arch_id: u32,
    pub selected_gqa_arch_id: u32,
    pub selected_fused_mlp_arch_id: u32,
}

impl ModelConfig {
    pub fn from_model_dir(model_dir: &Path) -> Result<Self, String> {
        let cfg_path = model_dir.join("config.json");
        let raw = std::fs::read_to_string(&cfg_path)
            .map_err(|e| format!("read {}: {e}", cfg_path.display()))?;
        let val: Value =
            serde_json::from_str(&raw).map_err(|e| format!("parse config.json: {e}"))?;

        let req_u32 = |key: &str| -> Result<u32, String> {
            val[key]
                .as_u64()
                .and_then(|v| u32::try_from(v).ok())
                .ok_or_else(|| format!("config.json missing/invalid u32 `{key}`"))
        };

        let model_type = val["model_type"]
            .as_str()
            .unwrap_or("qwen3")
            .to_string();
        let num_hidden_layers = req_u32("num_hidden_layers")? as usize;
        let hidden_size = req_u32("hidden_size")?;
        let intermediate_size = req_u32("intermediate_size")?;
        let num_attention_heads = req_u32("num_attention_heads")?;
        let num_key_value_heads = val["num_key_value_heads"]
            .as_u64()
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(num_attention_heads);
        let head_dim = val["head_dim"]
            .as_u64()
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(hidden_size / num_attention_heads.max(1));
        let vocab_size = req_u32("vocab_size")?;
        let rms_norm_eps = val["rms_norm_eps"].as_f64().unwrap_or(1e-6) as f32;
        let rope_theta = val["rope_theta"].as_f64().unwrap_or(1_000_000.0);
        let tie_word_embeddings = val["tie_word_embeddings"].as_bool().unwrap_or(false);

        let q_obj = if val["quantization"].is_object() {
            &val["quantization"]
        } else {
            &val["quantization_config"]
        };
        let quant_group_size = q_obj["group_size"].as_u64().unwrap_or(64) as u32;
        let quant_bits = q_obj["bits"].as_u64().unwrap_or(4) as u32;

        if quant_bits != 4 || quant_group_size != 64 {
            return Err(format!(
                "unsupported quantization bits={quant_bits} group_size={quant_group_size} (NFAT v3 runtime supports MLX 4-bit group_size=64)"
            ));
        }
        if !matches!(head_dim, 64 | 128) {
            return Err(format!("unsupported head_dim={head_dim} (expected 64 or 128)"));
        }
        if num_key_value_heads == 0 || !num_attention_heads.is_multiple_of(num_key_value_heads) {
            return Err(format!(
                "invalid GQA head counts: num_attention_heads={num_attention_heads}, num_key_value_heads={num_key_value_heads}"
            ));
        }
        let gqa_ratio = num_attention_heads / num_key_value_heads;
        if !gqa_ratio.is_power_of_two() {
            return Err(format!(
                "unsupported non-power-of-two GQA ratio {gqa_ratio} ({num_attention_heads}/{num_key_value_heads})"
            ));
        }

        let mut eos_token_ids = Vec::new();
        if let Some(id) = val["eos_token_id"].as_u64() {
            eos_token_ids.push(id as u32);
        } else if let Some(arr) = val["eos_token_id"].as_array() {
            for item in arr {
                if let Some(id) = item.as_u64() {
                    eos_token_ids.push(id as u32);
                }
            }
        }

        let selected_rmsnorm_arch_id = match hidden_size {
            2560 => NFAT_ARCH_BOREALIS_RMSNORM_REG_VEC4_BF16,
            4096 => NFAT_ARCH_BOREALIS_RMSNORM_REG_VEC4_4096_BF16,
            _ => NFAT_ARCH_BOREALIS_RMSNORM_VEC4_BF16,
        };
        let selected_gqa_arch_id = if head_dim == 64 {
            NFAT_ARCH_BOREALIS_GQA_ATTN_FLASH8_D64
        } else {
            NFAT_ARCH_BOREALIS_GQA_ATTN_FLASH8_VEC4
        };
        let selected_fused_mlp_arch_id = if hidden_size.is_multiple_of(256)
            && intermediate_size.is_multiple_of(8)
        {
            NFAT_ARCH_BOREALIS_Q4_FUSED_GATE_UP_SWIGLU_8LANE_UVEC4
        } else if hidden_size.is_multiple_of(512) && intermediate_size.is_multiple_of(4) {
            NFAT_ARCH_BOREALIS_Q4_FUSED_GATE_UP_SWIGLU_1ROW_UVEC4
        } else {
            NFAT_ARCH_BOREALIS_Q4_FUSED_GATE_UP_SWIGLU_8LANE_UVEC4
        };

        Ok(Self {
            model_type,
            num_hidden_layers,
            hidden_size,
            intermediate_size,
            num_attention_heads,
            num_key_value_heads,
            head_dim,
            q_dim: num_attention_heads * head_dim,
            kv_dim: num_key_value_heads * head_dim,
            gqa_ratio_shift: gqa_ratio.trailing_zeros(),
            vocab_size,
            rms_norm_eps,
            rope_theta,
            tie_word_embeddings,
            untied_lm_head_active: false,
            has_qk_norm: false,
            quant_group_size,
            quant_bits,
            eos_token_ids,
            shard_count: 1,
            tensor_count: 0,
            weights_arena_bytes: 0,
            selected_rmsnorm_arch_id,
            selected_rope_arch_id: NFAT_ARCH_BOREALIS_QK_NORM_ROPE_KV,
            selected_gqa_arch_id,
            selected_fused_mlp_arch_id,
        })
    }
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

/// Empirical Apple M2 Ultra (`G14D B1`) Borealis cost-model schedule selector.
/// Mirrors `noble_lower::tensor_spirv_compiler::select_gemv_schedule`.
fn select_auto_gemv_mode(n: u32, k: u32) -> GemvMode {
    if n >= 32_768 && n.is_multiple_of(16) && k.is_multiple_of(512) {
        return GemvMode::Row4;
    }
    if k <= 2560 && n >= 1024 && k.is_multiple_of(256) && n.is_multiple_of(16) {
        return GemvMode::Lane8Row2;
    }
    if k.is_multiple_of(512) && n.is_multiple_of(4) {
        return GemvMode::Row1;
    }
    GemvMode::Lane8
}

struct TensorSlice {
    offset: u64,
    size: u64,
}

fn discover_safetensor_shards(model_dir: &Path) -> Result<Vec<String>, String> {
    let idx_path = model_dir.join("model.safetensors.index.json");
    if idx_path.is_file() {
        let raw = std::fs::read_to_string(&idx_path)
            .map_err(|e| format!("read {}: {e}", idx_path.display()))?;
        let val: Value = serde_json::from_str(&raw)
            .map_err(|e| format!("parse model.safetensors.index.json: {e}"))?;
        let wm = val["weight_map"]
            .as_object()
            .ok_or("model.safetensors.index.json missing weight_map")?;
        let mut shards = BTreeSet::new();
        for v in wm.values() {
            if let Some(s) = v.as_str() {
                shards.insert(s.to_string());
            }
        }
        if shards.is_empty() {
            return Err("model.safetensors.index.json has empty weight_map".into());
        }
        Ok(shards.into_iter().collect())
    } else {
        Ok(vec!["model.safetensors".to_string()])
    }
}

fn load_safetensors_into_gpu(
    vk: &VulkanContext,
    model_dir: &Path,
) -> Result<(GpuBuffer, HashMap<String, TensorSlice>, usize, u64), String> {
    let shard_names = discover_safetensor_shards(model_dir)?;
    let shard_count = shard_names.len();

    let mut shard_files: Vec<File> = Vec::with_capacity(shard_count);
    let mut raw_entries: Vec<(usize, String, u64, u64)> = Vec::new();
    let mut total_arena = 0u64;

    for (s_idx, shard_name) in shard_names.iter().enumerate() {
        let path = model_dir.join(shard_name);
        let mut f = File::open(&path).map_err(|e| format!("open {}: {e}", path.display()))?;
        let mut len_buf = [0u8; 8];
        f.read_exact(&mut len_buf)
            .map_err(|e| format!("read safetensors header len ({shard_name}): {e}"))?;
        let hdr_len = u64::from_le_bytes(len_buf);
        let mut hdr_bytes = vec![0u8; hdr_len as usize];
        f.read_exact(&mut hdr_bytes)
            .map_err(|e| format!("read safetensors header ({shard_name}): {e}"))?;
        let hdr: Value = serde_json::from_slice(&hdr_bytes)
            .map_err(|e| format!("parse safetensors json ({shard_name}): {e}"))?;
        let data_base = 8 + hdr_len;

        let obj = hdr.as_object().ok_or("safetensors header not JSON object")?;
        let mut shard_entries: Vec<(String, u64, u64)> = Vec::with_capacity(obj.len());
        for (name, meta) in obj {
            if name == "__metadata__" {
                continue;
            }
            let offs = meta["data_offsets"]
                .as_array()
                .ok_or("missing data_offsets")?;
            let start = offs[0].as_u64().ok_or("bad offset start")?;
            let end = offs[1].as_u64().ok_or("bad offset end")?;
            let size = end.checked_sub(start).ok_or("inverted data_offsets")?;
            shard_entries.push((name.clone(), data_base + start, size));
            total_arena += align_up(size);
        }
        shard_entries.sort_by_key(|(_, abs_off, _)| *abs_off);
        for (name, abs_off, size) in shard_entries {
            raw_entries.push((s_idx, name, abs_off, size));
        }
        shard_files.push(f);
    }

    let weights_buf = vk.alloc_buffer(total_arena)?;
    let mut tensors: HashMap<String, TensorSlice> = HashMap::with_capacity(raw_entries.len());
    let mut cursor = 0u64;
    for (s_idx, name, abs_off, size) in raw_entries {
        let f = &mut shard_files[s_idx];
        f.seek(SeekFrom::Start(abs_off))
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
    Ok((weights_buf, tensors, shard_count, total_arena))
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
    pub config: ModelConfig,
    pub max_seq: usize,
    gemv_mode: GemvMode,
    fused_mlp_override: Option<u32>,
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
    pipe_rmsnorm_reg_vec4_2560: ComputePipeline,
    pipe_rmsnorm_reg_vec4_4096: ComputePipeline,
    pipe_rmsnorm_vec4: ComputePipeline,
    pipe_qk_rope: ComputePipeline,
    pipe_rope_nonorm: ComputePipeline,
    pipe_gqa_flash8_d128: ComputePipeline,
    pipe_gqa_flash8_d64: ComputePipeline,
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
        let mut config = ModelConfig::from_model_dir(model_dir)?;
        let vk = VulkanContext::new()?;
        let gemv_mode = GemvMode::from_env();
        let fused_mlp_override = match std::env::var("NOBLE_FUSED_MLP_MODE").as_deref() {
            Ok("8lane") => Some(NFAT_ARCH_BOREALIS_Q4_FUSED_GATE_UP_SWIGLU_8LANE_UVEC4),
            Ok("1row") => Some(NFAT_ARCH_BOREALIS_Q4_FUSED_GATE_UP_SWIGLU_1ROW_UVEC4),
            Ok("2row") => Some(NFAT_ARCH_BOREALIS_Q4_FUSED_GATE_UP_SWIGLU_UVEC4),
            _ => None,
        };
        let prefill4_cap = config.hidden_size.is_multiple_of(512)
            && config.q_dim.is_multiple_of(512)
            && config.intermediate_size.is_multiple_of(512);
        let prefill4_enabled =
            prefill4_cap && std::env::var("NOBLE_PREFILL4").as_deref() != Ok("0");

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
        let pipe_rmsnorm_reg_vec4_2560 = vk.create_compute_pipeline(
            spv(NFAT_ARCH_BOREALIS_RMSNORM_REG_VEC4_BF16)?,
            "noble_rmsnorm_reg_vec4_bf16",
            3,
            16,
        )?;
        let pipe_rmsnorm_reg_vec4_4096 = vk.create_compute_pipeline(
            spv(NFAT_ARCH_BOREALIS_RMSNORM_REG_VEC4_4096_BF16)?,
            "noble_rmsnorm_reg_vec4_4096_bf16",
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
        let pipe_rope_nonorm = vk.create_compute_pipeline(
            spv(NFAT_ARCH_BOREALIS_ROPE_KV_NONORM_D128)?,
            "noble_rope_kv_nonorm_d128",
            3,
            16,
        )?;
        let pipe_gqa_flash8_d128 = vk.create_compute_pipeline(
            spv(NFAT_ARCH_BOREALIS_GQA_ATTN_FLASH8_VEC4)?,
            "noble_gqa_attn_flash8_vec4",
            4,
            16,
        )?;
        let pipe_gqa_flash8_d64 = vk.create_compute_pipeline(
            spv(NFAT_ARCH_BOREALIS_GQA_ATTN_FLASH8_D64)?,
            "noble_gqa_attn_flash8_d64",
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

        let (weights_buf, tensors, shard_count, total_arena) =
            load_safetensors_into_gpu(&vk, model_dir)?;
        config.shard_count = shard_count;
        config.tensor_count = tensors.len();
        config.weights_arena_bytes = total_arena;
        config.has_qk_norm = tensors.contains_key("model.layers.0.self_attn.q_norm.weight")
            && tensors.contains_key("model.layers.0.self_attn.k_norm.weight");
        config.selected_rope_arch_id = if config.has_qk_norm {
            NFAT_ARCH_BOREALIS_QK_NORM_ROPE_KV
        } else {
            NFAT_ARCH_BOREALIS_ROPE_KV_NONORM_D128
        };
        config.untied_lm_head_active =
            !config.tie_word_embeddings && tensors.contains_key("lm_head.weight");

        // Allocate 4-token-capable activations + N-layer KV cache arena
        let mut act_cur = 0u64;
        let mut alloc_act = |bytes: u64| -> (u64, u64) {
            let off = act_cur;
            let sz = align_up(bytes);
            act_cur += sz;
            (off, bytes)
        };
        let b4 = PREFILL_BATCH as u64;
        let x_tok_bytes = u64::from(config.hidden_size) * 4;
        let q_tok_bytes = u64::from(config.q_dim) * 4;
        let kv_tok_bytes = u64::from(config.kv_dim) * 4;
        let mlp_tok_bytes = u64::from(config.intermediate_size) * 4;

        let (off_x, sz_x) = alloc_act(b4 * x_tok_bytes);
        let (off_norm, sz_norm) = alloc_act(b4 * x_tok_bytes);
        let (off_q, sz_q) = alloc_act(b4 * q_tok_bytes);
        let (off_k_tmp, sz_k_tmp) = alloc_act(b4 * kv_tok_bytes);
        let (off_attn, sz_attn) = alloc_act(b4 * q_tok_bytes);
        let (off_gate, sz_gate) = alloc_act(b4 * mlp_tok_bytes);
        let (off_up, sz_up) = alloc_act(b4 * mlp_tok_bytes);
        let (off_mlp, sz_mlp) = alloc_act(b4 * mlp_tok_bytes);
        let (off_logits, sz_logits) = alloc_act(u64::from(config.vocab_size) * 4);
        let (off_out_tok, sz_out_tok) = alloc_act(16);

        let kv_layer_bytes = (max_seq as u64) * kv_tok_bytes;
        let mut k_offs = Vec::with_capacity(config.num_hidden_layers);
        let mut v_offs = Vec::with_capacity(config.num_hidden_layers);
        for _ in 0..config.num_hidden_layers {
            k_offs.push(alloc_act(kv_layer_bytes));
            v_offs.push(alloc_act(kv_layer_bytes));
        }
        let act_buf = vk.alloc_buffer(act_cur)?;

        let max_sets = ((config.num_hidden_layers * 32) + 256) as u32;
        let pool = vk.create_descriptor_pool(max_sets, max_sets * 6)?;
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
            pipe_rmsnorm_vec4.set_layout,
            &[bx_t[0], w_info("model.norm.weight")?, bnorm_t[0]],
        )?;
        let lm_head_prefix = if config.untied_lm_head_active {
            "lm_head"
        } else {
            "model.embed_tokens"
        };
        let set_lm_head = mk_q4(lm_head_prefix, bnorm_t[0], blogits)?;
        let set_argmax =
            vk.alloc_and_write_set(pool, pipe_argmax_vec4.set_layout, &[blogits, bout_tok])?;

        let mut layers = Vec::with_capacity(config.num_hidden_layers);
        for l in 0..config.num_hidden_layers {
            let p = format!("model.layers.{l}");
            let bk_cache = a_info(k_offs[l].0, k_offs[l].1);
            let bv_cache = a_info(v_offs[l].0, v_offs[l].1);

            let in_norm_w = w_info(&format!("{p}.input_layernorm.weight"))?;
            let post_norm_w = w_info(&format!("{p}.post_attention_layernorm.weight"))?;
            let (q_norm_w, k_norm_w) = if config.has_qk_norm {
                (
                    w_info(&format!("{p}.self_attn.q_norm.weight"))?,
                    w_info(&format!("{p}.self_attn.k_norm.weight"))?,
                )
            } else {
                // Unused binding slot 1 when `noble_rope_kv_nonorm_d128` (`arch_id=32`) is active
                (in_norm_w, in_norm_w)
            };

            let mut input_norm_v = Vec::with_capacity(PREFILL_BATCH);
            let mut post_norm_v = Vec::with_capacity(PREFILL_BATCH);
            let mut q_rope_v = Vec::with_capacity(PREFILL_BATCH);
            let mut k_rope_v = Vec::with_capacity(PREFILL_BATCH);
            let mut gqa_attn_v = Vec::with_capacity(PREFILL_BATCH);
            for t in 0..PREFILL_BATCH {
                input_norm_v.push(vk.alloc_and_write_set(
                    pool,
                    pipe_rmsnorm_vec4.set_layout,
                    &[bx_t[t], in_norm_w, bnorm_t[t]],
                )?);
                post_norm_v.push(vk.alloc_and_write_set(
                    pool,
                    pipe_rmsnorm_vec4.set_layout,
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
                    pipe_gqa_flash8_d128.set_layout,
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
            "[onix-noble-qwen3-serve] generic model loaded: type={} layers={} hidden={} inter={} heads={}/{} head_dim={} vocab={} theta={} untied_lm_head={} qk_norm={} shards={} tensors={} weights={:.2}GB rmsnorm=arch{} rope=arch{} gqa=arch{} fused_mlp=arch{} prefill4={}",
            config.model_type,
            config.num_hidden_layers,
            config.hidden_size,
            config.intermediate_size,
            config.num_attention_heads,
            config.num_key_value_heads,
            config.head_dim,
            config.vocab_size,
            config.rope_theta,
            config.untied_lm_head_active,
            config.has_qk_norm,
            config.shard_count,
            config.tensor_count,
            (config.weights_arena_bytes as f64) / (1024.0 * 1024.0 * 1024.0),
            config.selected_rmsnorm_arch_id,
            config.selected_rope_arch_id,
            config.selected_gqa_arch_id,
            config.selected_fused_mlp_arch_id,
            prefill4_enabled,
        );

        Ok(Self {
            vk,
            config,
            max_seq,
            gemv_mode,
            fused_mlp_override,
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
            pipe_rmsnorm_reg_vec4_2560,
            pipe_rmsnorm_reg_vec4_4096,
            pipe_rmsnorm_vec4,
            pipe_qk_rope,
            pipe_rope_nonorm,
            pipe_gqa_flash8_d128,
            pipe_gqa_flash8_d64,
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
    fn rmsnorm_pipe(&self) -> &ComputePipeline {
        match self.config.selected_rmsnorm_arch_id {
            NFAT_ARCH_BOREALIS_RMSNORM_REG_VEC4_BF16 => &self.pipe_rmsnorm_reg_vec4_2560,
            NFAT_ARCH_BOREALIS_RMSNORM_REG_VEC4_4096_BF16 => &self.pipe_rmsnorm_reg_vec4_4096,
            _ => &self.pipe_rmsnorm_vec4,
        }
    }

    #[inline]
    fn rope_pipe(&self) -> &ComputePipeline {
        if self.config.has_qk_norm {
            &self.pipe_qk_rope
        } else {
            &self.pipe_rope_nonorm
        }
    }

    #[inline]
    fn gqa_pipe(&self) -> &ComputePipeline {
        if self.config.head_dim == 64 {
            &self.pipe_gqa_flash8_d64
        } else {
            &self.pipe_gqa_flash8_d128
        }
    }

    #[inline]
    fn dispatch_q4_gemv(
        &self,
        set: VkDescriptorSet,
        n: u32,
        k: u32,
        add_res: u32,
        dst_off: u32,
    ) {
        let mode = match self.gemv_mode {
            GemvMode::Auto => select_auto_gemv_mode(n, k),
            other => other,
        };
        match mode {
            GemvMode::Row1 => self.vk.cmd_dispatch_pc4(
                &self.pipe_q4_gemv_1row,
                set,
                [n, k, add_res, dst_off],
                1,
                n.div_ceil(4),
                1,
            ),
            GemvMode::Row2 | GemvMode::Auto => self.vk.cmd_dispatch_pc4(
                &self.pipe_q4_gemv_2row,
                set,
                [n, k, add_res, dst_off],
                1,
                n.div_ceil(8),
                1,
            ),
            GemvMode::Row4 => self.vk.cmd_dispatch_pc4(
                &self.pipe_q4_gemv_4row,
                set,
                [n, k, add_res, dst_off],
                1,
                n.div_ceil(16),
                1,
            ),
            GemvMode::Lane32 => self.vk.cmd_dispatch_pc4(
                &self.pipe_q4_gemv_32lane,
                set,
                [n, k, add_res, dst_off],
                1,
                n.div_ceil(2),
                1,
            ),
            GemvMode::Lane8 => self.vk.cmd_dispatch_pc4(
                &self.pipe_q4_gemv_8lane,
                set,
                [n, k, add_res, dst_off],
                1,
                n.div_ceil(8),
                1,
            ),
            GemvMode::Lane8Row2 => self.vk.cmd_dispatch_pc4(
                &self.pipe_q4_gemv_8lane_2row,
                set,
                [n, k, add_res, dst_off],
                1,
                n.div_ceil(16),
                1,
            ),
        }
    }

    #[inline]
    fn dispatch_fused_mlp(&self, set: VkDescriptorSet) {
        let arch = self
            .fused_mlp_override
            .unwrap_or(self.config.selected_fused_mlp_arch_id);
        let inter = self.config.intermediate_size;
        let hidden = self.config.hidden_size;
        match arch {
            NFAT_ARCH_BOREALIS_Q4_FUSED_GATE_UP_SWIGLU_1ROW_UVEC4 => self.vk.cmd_dispatch_pc4(
                &self.pipe_fused_gate_up_swiglu_1row,
                set,
                [inter, hidden, 0, 0],
                1,
                inter.div_ceil(4),
                1,
            ),
            NFAT_ARCH_BOREALIS_Q4_FUSED_GATE_UP_SWIGLU_UVEC4 => self.vk.cmd_dispatch_pc4(
                &self.pipe_fused_gate_up_swiglu_2row,
                set,
                [inter, hidden, 0, 0],
                1,
                inter.div_ceil(8),
                1,
            ),
            _ => self.vk.cmd_dispatch_pc4(
                &self.pipe_fused_gate_up_swiglu_8lane,
                set,
                [inter, hidden, 0, 0],
                1,
                inter.div_ceil(8),
                1,
            ),
        }
    }

    fn record_token_pass(&self, token_id: u32, pos: u32, compute_logits: bool) -> u64 {
        let cfg = &self.config;
        let eps_bits = cfg.rms_norm_eps.to_bits();
        let half_dim = f64::from(cfg.head_dim) / 2.0;
        let nlt_bits = (-(cfg.rope_theta.ln() / half_dim) as f32).to_bits();
        let attn_scale_bits = (1.0_f32 / (cfg.head_dim as f32).sqrt()).to_bits();
        let kv_pos_off = pos * cfg.kv_dim;
        let rms_pipe = self.rmsnorm_pipe();
        let rope_pipe = self.rope_pipe();
        let gqa_pipe = self.gqa_pipe();
        let mut dispatches = 0u64;

        self.vk.cmd_dispatch_pc4(
            &self.pipe_embed_q4,
            self.set_embed[0],
            [token_id, cfg.hidden_size, 0, 0],
            (cfg.hidden_size >> 3).div_ceil(32),
            1,
            1,
        );
        self.vk.cmd_barrier();
        dispatches += 1;

        for layer in &self.layers {
            self.vk.cmd_dispatch_pc4(
                rms_pipe,
                layer.input_norm[0],
                [cfg.hidden_size, eps_bits, 0, 0],
                1,
                1,
                1,
            );
            self.vk.cmd_barrier();

            self.dispatch_q4_gemv(layer.q_proj, cfg.q_dim, cfg.hidden_size, 0, 0);
            self.dispatch_q4_gemv(layer.k_proj, cfg.kv_dim, cfg.hidden_size, 0, 0);
            self.dispatch_q4_gemv(layer.v_proj, cfg.kv_dim, cfg.hidden_size, 0, kv_pos_off);
            self.vk.cmd_barrier();

            self.vk.cmd_dispatch_pc4(
                rope_pipe,
                layer.q_rope[0],
                [pos, eps_bits, nlt_bits, 0],
                cfg.num_attention_heads,
                1,
                1,
            );
            self.vk.cmd_dispatch_pc4(
                rope_pipe,
                layer.k_rope[0],
                [pos, eps_bits, nlt_bits, kv_pos_off],
                cfg.num_key_value_heads,
                1,
                1,
            );
            self.vk.cmd_barrier();

            self.vk.cmd_dispatch_pc4(
                gqa_pipe,
                layer.gqa_attn[0],
                [pos + 1, cfg.kv_dim, cfg.gqa_ratio_shift, attn_scale_bits],
                cfg.num_attention_heads,
                1,
                1,
            );
            self.vk.cmd_barrier();

            self.dispatch_q4_gemv(layer.o_proj, cfg.hidden_size, cfg.q_dim, 1, 0);
            self.vk.cmd_barrier();

            self.vk.cmd_dispatch_pc4(
                rms_pipe,
                layer.post_norm[0],
                [cfg.hidden_size, eps_bits, 0, 0],
                1,
                1,
                1,
            );
            self.vk.cmd_barrier();

            self.dispatch_fused_mlp(layer.fused_gate_up_swiglu);
            self.vk.cmd_barrier();

            self.dispatch_q4_gemv(layer.down_proj, cfg.hidden_size, cfg.intermediate_size, 1, 0);
            self.vk.cmd_barrier();
            dispatches += 11;
        }

        if compute_logits {
            self.vk.cmd_dispatch_pc4(
                rms_pipe,
                self.set_final_norm,
                [cfg.hidden_size, eps_bits, 0, 0],
                1,
                1,
                1,
            );
            self.vk.cmd_barrier();
            self.dispatch_q4_gemv(self.set_lm_head, cfg.vocab_size, cfg.hidden_size, 0, 0);
            self.vk.cmd_barrier();
            self.vk.cmd_dispatch_pc4(
                &self.pipe_argmax_vec4,
                self.set_argmax,
                [cfg.vocab_size, 0, 0, 0],
                1,
                1,
                1,
            );
            dispatches += 3;
        }
        dispatches
    }

    fn record_prefill4_pass(&self, tokens: [u32; PREFILL_BATCH], pos: u32) -> u64 {
        let cfg = &self.config;
        let eps_bits = cfg.rms_norm_eps.to_bits();
        let half_dim = f64::from(cfg.head_dim) / 2.0;
        let nlt_bits = (-(cfg.rope_theta.ln() / half_dim) as f32).to_bits();
        let attn_scale_bits = (1.0_f32 / (cfg.head_dim as f32).sqrt()).to_bits();
        let kv_pos_off = pos * cfg.kv_dim;
        let rms_pipe = self.rmsnorm_pipe();
        let rope_pipe = self.rope_pipe();
        let gqa_pipe = self.gqa_pipe();
        let mut dispatches = 0u64;

        for (t, &tok) in tokens.iter().enumerate() {
            self.vk.cmd_dispatch_pc4(
                &self.pipe_embed_q4,
                self.set_embed[t],
                [tok, cfg.hidden_size, 0, 0],
                (cfg.hidden_size >> 3).div_ceil(32),
                1,
                1,
            );
        }
        self.vk.cmd_barrier();
        dispatches += PREFILL_BATCH as u64;

        for layer in &self.layers {
            for t in 0..PREFILL_BATCH {
                self.vk.cmd_dispatch_pc4(
                    rms_pipe,
                    layer.input_norm[t],
                    [cfg.hidden_size, eps_bits, 0, 0],
                    1,
                    1,
                    1,
                );
            }
            self.vk.cmd_barrier();

            self.vk.cmd_dispatch_pc4(
                &self.pipe_q4_gemm_prefill4,
                layer.q_proj,
                [cfg.q_dim, cfg.hidden_size, 0, 0],
                1,
                cfg.q_dim.div_ceil(4),
                1,
            );
            self.vk.cmd_dispatch_pc4(
                &self.pipe_q4_gemm_prefill4,
                layer.k_proj,
                [cfg.kv_dim, cfg.hidden_size, 0, 0],
                1,
                cfg.kv_dim.div_ceil(4),
                1,
            );
            self.vk.cmd_dispatch_pc4(
                &self.pipe_q4_gemm_prefill4,
                layer.v_proj,
                [cfg.kv_dim, cfg.hidden_size, 0, kv_pos_off],
                1,
                cfg.kv_dim.div_ceil(4),
                1,
            );
            self.vk.cmd_barrier();

            for t in 0..PREFILL_BATCH {
                let pt = pos + (t as u32);
                self.vk.cmd_dispatch_pc4(
                    rope_pipe,
                    layer.q_rope[t],
                    [pt, eps_bits, nlt_bits, 0],
                    cfg.num_attention_heads,
                    1,
                    1,
                );
                self.vk.cmd_dispatch_pc4(
                    rope_pipe,
                    layer.k_rope[t],
                    [pt, eps_bits, nlt_bits, pt * cfg.kv_dim],
                    cfg.num_key_value_heads,
                    1,
                    1,
                );
            }
            self.vk.cmd_barrier();

            for t in 0..PREFILL_BATCH {
                let pt = pos + (t as u32);
                self.vk.cmd_dispatch_pc4(
                    gqa_pipe,
                    layer.gqa_attn[t],
                    [pt + 1, cfg.kv_dim, cfg.gqa_ratio_shift, attn_scale_bits],
                    cfg.num_attention_heads,
                    1,
                    1,
                );
            }
            self.vk.cmd_barrier();

            self.vk.cmd_dispatch_pc4(
                &self.pipe_q4_gemm_prefill4,
                layer.o_proj,
                [cfg.hidden_size, cfg.q_dim, 1, 0],
                1,
                cfg.hidden_size.div_ceil(4),
                1,
            );
            self.vk.cmd_barrier();

            for t in 0..PREFILL_BATCH {
                self.vk.cmd_dispatch_pc4(
                    rms_pipe,
                    layer.post_norm[t],
                    [cfg.hidden_size, eps_bits, 0, 0],
                    1,
                    1,
                    1,
                );
            }
            self.vk.cmd_barrier();

            self.vk.cmd_dispatch_pc4(
                &self.pipe_q4_gemm_prefill4,
                layer.gate_proj,
                [cfg.intermediate_size, cfg.hidden_size, 0, 0],
                1,
                cfg.intermediate_size.div_ceil(4),
                1,
            );
            self.vk.cmd_dispatch_pc4(
                &self.pipe_q4_gemm_prefill4,
                layer.up_proj,
                [cfg.intermediate_size, cfg.hidden_size, 0, 0],
                1,
                cfg.intermediate_size.div_ceil(4),
                1,
            );
            self.vk.cmd_barrier();

            let swiglu_n = cfg.intermediate_size * (PREFILL_BATCH as u32);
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
                [cfg.hidden_size, cfg.intermediate_size, 1, 0],
                1,
                cfg.hidden_size.div_ceil(4),
                1,
            );
            self.vk.cmd_barrier();
            dispatches += 28;
        }
        dispatches
    }

    pub fn profile_breakdown(&self) -> Result<(), String> {
        let cfg = &self.config;
        let eps_bits = cfg.rms_norm_eps.to_bits();
        let half_dim = f64::from(cfg.head_dim) / 2.0;
        let nlt_bits = (-(cfg.rope_theta.ln() / half_dim) as f32).to_bits();
        let attn_scale_bits = (1.0_f32 / (cfg.head_dim as f32).sqrt()).to_bits();
        let rms_pipe = self.rmsnorm_pipe();
        let rope_pipe = self.rope_pipe();
        let gqa_pipe = self.gqa_pipe();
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
            eprintln!("  PROFILE {:40} : {:7.3} ms/tok", name, ms);
            Ok(ms)
        };

        eprintln!(
            "=== GENERIC NOBLE M2 ULTRA GPU BREAKDOWN ({}L, H={}, I={}, untied={}) ===",
            cfg.num_hidden_layers, cfg.hidden_size, cfg.intermediate_size, cfg.untied_lm_head_active
        );
        bench("RMSNorm (selected)", &|| {
            for l in &self.layers {
                self.vk.cmd_dispatch_pc4(rms_pipe, l.input_norm[0], [cfg.hidden_size, eps_bits, 0, 0], 1, 1, 1);
                self.vk.cmd_barrier();
                self.vk.cmd_dispatch_pc4(rms_pipe, l.post_norm[0], [cfg.hidden_size, eps_bits, 0, 0], 1, 1, 1);
                self.vk.cmd_barrier();
            }
        })?;
        bench("Q+K+V proj (auto cost-model)", &|| {
            for l in &self.layers {
                self.dispatch_q4_gemv(l.q_proj, cfg.q_dim, cfg.hidden_size, 0, 0);
                self.dispatch_q4_gemv(l.k_proj, cfg.kv_dim, cfg.hidden_size, 0, 0);
                self.dispatch_q4_gemv(l.v_proj, cfg.kv_dim, cfg.hidden_size, 0, 0);
                self.vk.cmd_barrier();
            }
        })?;
        bench("Q+K RoPE (+QK-norm if present)", &|| {
            for l in &self.layers {
                self.vk.cmd_dispatch_pc4(rope_pipe, l.q_rope[0], [32, eps_bits, nlt_bits, 0], cfg.num_attention_heads, 1, 1);
                self.vk.cmd_dispatch_pc4(rope_pipe, l.k_rope[0], [32, eps_bits, nlt_bits, 0], cfg.num_key_value_heads, 1, 1);
                self.vk.cmd_barrier();
            }
        })?;
        bench("GQA Flash8 (seq=35)", &|| {
            for l in &self.layers {
                self.vk.cmd_dispatch_pc4(gqa_pipe, l.gqa_attn[0], [35, cfg.kv_dim, cfg.gqa_ratio_shift, attn_scale_bits], cfg.num_attention_heads, 1, 1);
                self.vk.cmd_barrier();
            }
        })?;
        bench("o_proj (auto cost-model)", &|| {
            for l in &self.layers {
                self.dispatch_q4_gemv(l.o_proj, cfg.hidden_size, cfg.q_dim, 1, 0);
                self.vk.cmd_barrier();
            }
        })?;
        bench("FUSED gate+up+SwiGLU (auto)", &|| {
            for l in &self.layers {
                self.dispatch_fused_mlp(l.fused_gate_up_swiglu);
                self.vk.cmd_barrier();
            }
        })?;
        bench("FUSED gate+up+SwiGLU (8-lane)", &|| {
            for l in &self.layers {
                self.vk.cmd_dispatch_pc4(&self.pipe_fused_gate_up_swiglu_8lane, l.fused_gate_up_swiglu, [cfg.intermediate_size, cfg.hidden_size, 0, 0], 1, cfg.intermediate_size.div_ceil(8), 1);
                self.vk.cmd_barrier();
            }
        })?;
        bench("FUSED gate+up+SwiGLU (16-lane 1row)", &|| {
            for l in &self.layers {
                self.vk.cmd_dispatch_pc4(&self.pipe_fused_gate_up_swiglu_1row, l.fused_gate_up_swiglu, [cfg.intermediate_size, cfg.hidden_size, 0, 0], 1, cfg.intermediate_size.div_ceil(4), 1);
                self.vk.cmd_barrier();
            }
        })?;
        bench("down_proj (auto cost-model)", &|| {
            for l in &self.layers {
                self.dispatch_q4_gemv(l.down_proj, cfg.hidden_size, cfg.intermediate_size, 1, 0);
                self.vk.cmd_barrier();
            }
        })?;
        bench("1x lm_head (auto cost-model)", &|| {
            self.dispatch_q4_gemv(self.set_lm_head, cfg.vocab_size, cfg.hidden_size, 0, 0);
            self.vk.cmd_barrier();
        })?;
        bench("1x argmax vec4 (512t)", &|| {
            self.vk.cmd_dispatch_pc4(&self.pipe_argmax_vec4, self.set_argmax, [cfg.vocab_size, 0, 0, 0], 1, 1, 1);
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
