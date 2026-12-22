// SPDX-License-Identifier: Apache-2.0

//! 100% Noble-Admitted Qwen3-4B-4bit Borealis GPU Transformer Engine.
//!
//! Loads `model.safetensors` directly into Borealis unified device memory (zero Python, zero MLX,
//! zero llama.cpp) and executes 100% of every prompt and decode token via the 7 LMS-pinned
//! Noble `NFAT` v3 SPIR-V 1.5 compute pipelines (`arch_id = 9..=15`) in 1 single `vkQueueSubmit`
//! per step.

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use onix_darwin_core::noble_npkg_amx::{
    NFAT_ARCH_BOREALIS_ARGMAX_F32, NFAT_ARCH_BOREALIS_EMBED_Q4, NFAT_ARCH_BOREALIS_GQA_ATTN_DECODE,
    NFAT_ARCH_BOREALIS_Q4_GEMV_BF16, NFAT_ARCH_BOREALIS_QK_NORM_ROPE_KV,
    NFAT_ARCH_BOREALIS_RMSNORM_BF16, NFAT_ARCH_BOREALIS_SWIGLU,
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
const RMS_EPS: f32 = 1e-6;
const ROPE_THETA: f64 = 5_000_000.0;
const ALIGN: u64 = 256;

fn align_up(v: u64) -> u64 {
    v.div_ceil(ALIGN) * ALIGN
}

struct TensorSlice {
    offset: u64,
    size: u64,
}

struct LayerSets {
    input_norm: VkDescriptorSet,
    q_proj: VkDescriptorSet,
    k_proj: VkDescriptorSet,
    v_proj: VkDescriptorSet,
    q_rope: VkDescriptorSet,
    k_rope: VkDescriptorSet,
    gqa_attn: VkDescriptorSet,
    o_proj: VkDescriptorSet,
    post_norm: VkDescriptorSet,
    gate_proj: VkDescriptorSet,
    up_proj: VkDescriptorSet,
    down_proj: VkDescriptorSet,
}

pub struct NobleQwen3Engine {
    pub vk: VulkanContext,
    pub max_seq: usize,
    _weights_buf: GpuBuffer,
    act_buf: GpuBuffer,
    out_tok_offset: usize,
    pipe_q4_gemv: ComputePipeline,
    pipe_rmsnorm: ComputePipeline,
    pipe_qk_rope: ComputePipeline,
    pipe_gqa_attn: ComputePipeline,
    pipe_swiglu: ComputePipeline,
    pipe_embed_q4: ComputePipeline,
    pipe_argmax: ComputePipeline,
    set_embed: VkDescriptorSet,
    set_swiglu: VkDescriptorSet,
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

        // 1. Compile all 7 Qwen3 compute pipelines directly from LMS-pinned NFAT v3 SPIR-V bytes
        let spv = |id: u32| -> Result<&[u8], String> {
            bundle
                .spirv_by_arch
                .get(&id)
                .map(Vec::as_slice)
                .ok_or_else(|| format!("missing NFAT v3 SPIR-V slice arch_id={id}"))
        };
        let pipe_q4_gemv = vk.create_compute_pipeline(spv(NFAT_ARCH_BOREALIS_Q4_GEMV_BF16)?, "noble_q4_gemv_bf16", 5, 16)?;
        let pipe_rmsnorm = vk.create_compute_pipeline(spv(NFAT_ARCH_BOREALIS_RMSNORM_BF16)?, "noble_rmsnorm_bf16", 3, 16)?;
        let pipe_qk_rope = vk.create_compute_pipeline(spv(NFAT_ARCH_BOREALIS_QK_NORM_ROPE_KV)?, "noble_qk_norm_rope_kv", 3, 16)?;
        let pipe_gqa_attn = vk.create_compute_pipeline(spv(NFAT_ARCH_BOREALIS_GQA_ATTN_DECODE)?, "noble_gqa_attn_decode", 4, 16)?;
        let pipe_swiglu = vk.create_compute_pipeline(spv(NFAT_ARCH_BOREALIS_SWIGLU)?, "noble_swiglu", 3, 16)?;
        let pipe_embed_q4 = vk.create_compute_pipeline(spv(NFAT_ARCH_BOREALIS_EMBED_Q4)?, "noble_embed_q4", 4, 16)?;
        let pipe_argmax = vk.create_compute_pipeline(spv(NFAT_ARCH_BOREALIS_ARGMAX_F32)?, "noble_argmax_f32", 2, 16)?;

        // 2. Parse model.safetensors header and stream all 904 tensors into one 256B-aligned GPU arena
        let st_path = model_dir.join("model.safetensors");
        let mut f = File::open(&st_path).map_err(|e| format!("open {}: {e}", st_path.display()))?;
        let mut len_buf = [0u8; 8];
        f.read_exact(&mut len_buf).map_err(|e| format!("read safetensors header len: {e}"))?;
        let hdr_len = u64::from_le_bytes(len_buf);
        let mut hdr_bytes = vec![0u8; hdr_len as usize];
        f.read_exact(&mut hdr_bytes).map_err(|e| format!("read safetensors header: {e}"))?;
        let hdr: Value = serde_json::from_slice(&hdr_bytes).map_err(|e| format!("parse safetensors json: {e}"))?;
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
            let dst = unsafe { std::slice::from_raw_parts_mut(weights_buf.mapped.add(cursor as usize), size as usize) };
            f.read_exact(dst).map_err(|e| format!("read tensor {name}: {e}"))?;
            tensors.insert(name, TensorSlice { offset: cursor, size });
            cursor += align_up(size);
        }

        // 3. Allocate activations + 36-layer KV cache arena
        let mut act_cur = 0u64;
        let mut alloc_act = |bytes: u64| -> (u64, u64) {
            let off = act_cur;
            let sz = align_up(bytes);
            act_cur += sz;
            (off, bytes)
        };
        let (off_x, sz_x) = alloc_act(u64::from(HIDDEN_SIZE) * 4);
        let (off_norm, sz_norm) = alloc_act(u64::from(HIDDEN_SIZE) * 4);
        let (off_q, sz_q) = alloc_act(u64::from(Q_DIM) * 4);
        let (off_k_tmp, sz_k_tmp) = alloc_act(u64::from(KV_DIM) * 4);
        let (off_attn, sz_attn) = alloc_act(u64::from(Q_DIM) * 4);
        let (off_gate, sz_gate) = alloc_act(u64::from(INTERMEDIATE_SIZE) * 4);
        let (off_up, sz_up) = alloc_act(u64::from(INTERMEDIATE_SIZE) * 4);
        let (off_mlp, sz_mlp) = alloc_act(u64::from(INTERMEDIATE_SIZE) * 4);
        let (off_logits, sz_logits) = alloc_act(u64::from(VOCAB_SIZE) * 4);
        let (off_out_tok, sz_out_tok) = alloc_act(16);

        let kv_layer_bytes = (max_seq as u64) * u64::from(KV_DIM) * 4;
        let mut k_offs = Vec::with_capacity(NUM_LAYERS);
        let mut v_offs = Vec::with_capacity(NUM_LAYERS);
        for _ in 0..NUM_LAYERS {
            k_offs.push(alloc_act(kv_layer_bytes));
            v_offs.push(alloc_act(kv_layer_bytes));
        }
        let act_buf = vk.alloc_buffer(act_cur)?;

        // 4. Pre-bake ALL descriptor sets ONCE at startup
        let pool = vk.create_descriptor_pool(512, 2048)?;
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

        let mk_q4 = |prefix: &str, x_buf: VkDescriptorBufferInfo, y_buf: VkDescriptorBufferInfo| -> Result<VkDescriptorSet, String> {
            vk.alloc_and_write_set(
                pool,
                pipe_q4_gemv.set_layout,
                &[
                    x_buf,
                    w_info(&format!("{prefix}.weight"))?,
                    w_info(&format!("{prefix}.scales"))?,
                    w_info(&format!("{prefix}.biases"))?,
                    y_buf,
                ],
            )
        };

        let set_embed = vk.alloc_and_write_set(
            pool,
            pipe_embed_q4.set_layout,
            &[
                w_info("model.embed_tokens.weight")?,
                w_info("model.embed_tokens.scales")?,
                w_info("model.embed_tokens.biases")?,
                bx,
            ],
        )?;
        let set_swiglu = vk.alloc_and_write_set(pool, pipe_swiglu.set_layout, &[bgate, bup, bmlp])?;
        let set_final_norm = vk.alloc_and_write_set(
            pool,
            pipe_rmsnorm.set_layout,
            &[bx, w_info("model.norm.weight")?, bnorm],
        )?;
        let set_lm_head = mk_q4("model.embed_tokens", bnorm, blogits)?;
        let set_argmax = vk.alloc_and_write_set(pool, pipe_argmax.set_layout, &[blogits, bout_tok])?;

        let mut layers = Vec::with_capacity(NUM_LAYERS);
        for l in 0..NUM_LAYERS {
            let p = format!("model.layers.{l}");
            let bk_cache = a_info(k_offs[l].0, k_offs[l].1);
            let bv_cache = a_info(v_offs[l].0, v_offs[l].1);
            layers.push(LayerSets {
                input_norm: vk.alloc_and_write_set(
                    pool,
                    pipe_rmsnorm.set_layout,
                    &[bx, w_info(&format!("{p}.input_layernorm.weight"))?, bnorm],
                )?,
                q_proj: mk_q4(&format!("{p}.self_attn.q_proj"), bnorm, bq)?,
                k_proj: mk_q4(&format!("{p}.self_attn.k_proj"), bnorm, bktmp)?,
                v_proj: mk_q4(&format!("{p}.self_attn.v_proj"), bnorm, bv_cache)?,
                q_rope: vk.alloc_and_write_set(
                    pool,
                    pipe_qk_rope.set_layout,
                    &[bq, w_info(&format!("{p}.self_attn.q_norm.weight"))?, bq],
                )?,
                k_rope: vk.alloc_and_write_set(
                    pool,
                    pipe_qk_rope.set_layout,
                    &[bktmp, w_info(&format!("{p}.self_attn.k_norm.weight"))?, bk_cache],
                )?,
                gqa_attn: vk.alloc_and_write_set(
                    pool,
                    pipe_gqa_attn.set_layout,
                    &[bq, bk_cache, bv_cache, battn],
                )?,
                o_proj: mk_q4(&format!("{p}.self_attn.o_proj"), battn, bx)?,
                post_norm: vk.alloc_and_write_set(
                    pool,
                    pipe_rmsnorm.set_layout,
                    &[bx, w_info(&format!("{p}.post_attention_layernorm.weight"))?, bnorm],
                )?,
                gate_proj: mk_q4(&format!("{p}.mlp.gate_proj"), bnorm, bgate)?,
                up_proj: mk_q4(&format!("{p}.mlp.up_proj"), bnorm, bup)?,
                down_proj: mk_q4(&format!("{p}.mlp.down_proj"), bmlp, bx)?,
            });
        }

        Ok(Self {
            vk,
            max_seq,
            _weights_buf: weights_buf,
            act_buf,
            out_tok_offset: off_out_tok as usize,
            pipe_q4_gemv,
            pipe_rmsnorm,
            pipe_qk_rope,
            pipe_gqa_attn,
            pipe_swiglu,
            pipe_embed_q4,
            pipe_argmax,
            set_embed,
            set_swiglu,
            set_final_norm,
            set_lm_head,
            set_argmax,
            layers,
            total_tokens: AtomicU64::new(0),
            total_noble_dispatches: AtomicU64::new(0),
        })
    }

    fn record_token_pass(&self, token_id: u32, pos: u32, compute_logits: bool) -> u64 {
        let eps_bits = RMS_EPS.to_bits();
        let nlt_bits = (-(ROPE_THETA.ln() / 64.0) as f32).to_bits();
        let attn_scale_bits = (1.0_f32 / 128.0_f32.sqrt()).to_bits();
        let kv_pos_off = pos * KV_DIM;
        let mut dispatches = 0u64;

        // 1. Q4 embedding lookup
        self.vk.cmd_dispatch_pc4(&self.pipe_embed_q4, self.set_embed, [token_id, HIDDEN_SIZE, 0, 0], (HIDDEN_SIZE >> 3) / 32, 1, 1);
        self.vk.cmd_barrier();
        dispatches += 1;

        // 2. All 36 Qwen3 transformer blocks — 100% Noble NFAT v3 SPIR-V 1.5 shaders
        for layer in &self.layers {
            self.vk.cmd_dispatch_pc4(&self.pipe_rmsnorm, layer.input_norm, [HIDDEN_SIZE, eps_bits, 0, 0], 1, 1, 1);
            self.vk.cmd_barrier();

            self.vk.cmd_dispatch_pc4(&self.pipe_q4_gemv, layer.q_proj, [Q_DIM, HIDDEN_SIZE, 0, 0], 1, Q_DIM / 4, 1);
            self.vk.cmd_dispatch_pc4(&self.pipe_q4_gemv, layer.k_proj, [KV_DIM, HIDDEN_SIZE, 0, 0], 1, KV_DIM / 4, 1);
            self.vk.cmd_dispatch_pc4(&self.pipe_q4_gemv, layer.v_proj, [KV_DIM, HIDDEN_SIZE, 0, kv_pos_off], 1, KV_DIM / 4, 1);
            self.vk.cmd_barrier();

            self.vk.cmd_dispatch_pc4(&self.pipe_qk_rope, layer.q_rope, [pos, eps_bits, nlt_bits, 0], 32, 1, 1);
            self.vk.cmd_dispatch_pc4(&self.pipe_qk_rope, layer.k_rope, [pos, eps_bits, nlt_bits, kv_pos_off], 8, 1, 1);
            self.vk.cmd_barrier();

            self.vk.cmd_dispatch_pc4(&self.pipe_gqa_attn, layer.gqa_attn, [pos + 1, KV_DIM, 2, attn_scale_bits], 32, 1, 1);
            self.vk.cmd_barrier();

            self.vk.cmd_dispatch_pc4(&self.pipe_q4_gemv, layer.o_proj, [HIDDEN_SIZE, Q_DIM, 1, 0], 1, HIDDEN_SIZE / 4, 1);
            self.vk.cmd_barrier();

            self.vk.cmd_dispatch_pc4(&self.pipe_rmsnorm, layer.post_norm, [HIDDEN_SIZE, eps_bits, 0, 0], 1, 1, 1);
            self.vk.cmd_barrier();

            self.vk.cmd_dispatch_pc4(&self.pipe_q4_gemv, layer.gate_proj, [INTERMEDIATE_SIZE, HIDDEN_SIZE, 0, 0], 1, INTERMEDIATE_SIZE / 4, 1);
            self.vk.cmd_dispatch_pc4(&self.pipe_q4_gemv, layer.up_proj, [INTERMEDIATE_SIZE, HIDDEN_SIZE, 0, 0], 1, INTERMEDIATE_SIZE / 4, 1);
            self.vk.cmd_barrier();

            self.vk.cmd_dispatch_pc4(&self.pipe_swiglu, self.set_swiglu, [INTERMEDIATE_SIZE, 0, 0, 0], INTERMEDIATE_SIZE.div_ceil(256), 1, 1);
            self.vk.cmd_barrier();

            self.vk.cmd_dispatch_pc4(&self.pipe_q4_gemv, layer.down_proj, [HIDDEN_SIZE, INTERMEDIATE_SIZE, 1, 0], 1, HIDDEN_SIZE / 4, 1);
            self.vk.cmd_barrier();
            dispatches += 13;
        }

        if compute_logits {
            self.vk.cmd_dispatch_pc4(&self.pipe_rmsnorm, self.set_final_norm, [HIDDEN_SIZE, eps_bits, 0, 0], 1, 1, 1);
            self.vk.cmd_barrier();
            self.vk.cmd_dispatch_pc4(&self.pipe_q4_gemv, self.set_lm_head, [VOCAB_SIZE, HIDDEN_SIZE, 0, 0], 1, VOCAB_SIZE / 4, 1);
            self.vk.cmd_barrier();
            self.vk.cmd_dispatch_pc4(&self.pipe_argmax, self.set_argmax, [VOCAB_SIZE, 0, 0, 0], 1, 1, 1);
            self.vk.cmd_barrier();
            dispatches += 3;
        }
        dispatches
    }

    fn read_argmax_token(&self) -> u32 {
        // SAFETY: `out_tok_offset + 4 <= act_buf.size`, coherent host-visible GPU buffer after fence wait.
        unsafe { self.act_buf.mapped.add(self.out_tok_offset).cast::<u32>().read_volatile() }
    }

    /// Execute entire prompt in ONE single `vkQueueSubmit`, returning the first greedy token ID.
    pub fn prefill_and_sample(&self, prompt_tokens: &[u32]) -> Result<u32, String> {
        if prompt_tokens.is_empty() || prompt_tokens.len() >= self.max_seq {
            return Err(format!("invalid prompt length {} (max_seq={})", prompt_tokens.len(), self.max_seq));
        }
        self.vk.begin_cmd()?;
        let mut dispatches = 0u64;
        let last = prompt_tokens.len() - 1;
        for (pos, &tok) in prompt_tokens.iter().enumerate() {
            dispatches += self.record_token_pass(tok, pos as u32, pos == last);
        }
        self.vk.end_and_submit()?;
        self.total_noble_dispatches.fetch_add(dispatches, Ordering::Relaxed);
        self.total_tokens.fetch_add(1, Ordering::Relaxed);
        Ok(self.read_argmax_token())
    }

    /// Execute one decode token in ONE single `vkQueueSubmit` (472 Noble shader dispatches).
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
