// SPDX-License-Identifier: Apache-2.0
#![forbid(unsafe_code)]

//! Wave 1–3 100× Acceleration Pure-Core Primitives for `onix-noble-qwen3-serve`:
//!
//! - **Wave 1C — `RadixKvCache`**: 16-token-block BLAKE3-indexed in-RAM + optional NVMe
//!   `Q4-KV` prefix cache for instant multi-turn TTFT (`5.33x` smaller KV snapshots).
//! - **Wave 2 — `SuffixDraftPredictor`**: Zero-GPU-submit (`<0.02 ms`) longest-suffix draft
//!   predictor feeding single-pass `arch_id=43+45` speculative verification with exact greedy parity.
//! - **Wave 3 — `requantize_q4_to_q2_bf16`**: Deterministic MLX 4-bit (`36 B/64w`) to Noble 2-bit
//!   (`20 B/64w`, `1.80x` compression) expert requantizer for `arch_id = 46, 47`.

use std::collections::HashMap;
use std::path::PathBuf;

/// Prefix-cache granularity in tokens (aligned to fast `prefill4` multiples).
pub const RADIX_BLOCK_TOKENS: usize = 16;

/// Zero-GPU-submit suffix-match draft predictor (`max_draft <= 3`, verifying up to 4 tokens/pass).
pub fn propose_suffix_draft(history: &[u32], max_draft: usize) -> Vec<u32> {
    let cap = max_draft.min(3);
    if cap == 0 || history.len() < 4 {
        return Vec::new();
    }
    let n = history.len();
    for needle_len in (2..=6).rev() {
        if n <= needle_len + 1 {
            continue;
        }
        let needle = &history[n - needle_len..n];
        // Search backwards from the most recent prior occurrence for freshest code/chat patterns.
        let max_start = n - needle_len - 1;
        for start in (0..=max_start).rev() {
            if &history[start..start + needle_len] == needle {
                let avail = (n - 1).saturating_sub(start + needle_len);
                let take = avail.min(cap);
                if take > 0 {
                    return history[start + needle_len..start + needle_len + take].to_vec();
                }
            }
        }
    }
    Vec::new()
}

/// Hash a token prefix `tokens[..len]` with BLAKE3 for `RadixKvCache` lookup.
pub fn hash_token_prefix(tokens: &[u32]) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new();
    hasher.update(&(tokens.len() as u64).to_le_bytes());
    for &t in tokens {
        hasher.update(&t.to_le_bytes());
    }
    *hasher.finalize().as_bytes()
}

/// Per-layer serialized `Q4-KV` snapshot slice (`kq, km, vq, vm`) for `prefix_len` tokens.
#[derive(Clone)]
pub struct CachedLayerQ4Kv {
    pub kq: Vec<u8>,
    pub km: Vec<u8>,
    pub vq: Vec<u8>,
    pub vm: Vec<u8>,
}

/// Complete multi-layer `Q4-KV` prefix snapshot for `prefix_len` tokens.
#[derive(Clone)]
pub struct RadixKvEntry {
    pub prefix_len: usize,
    pub layers: Vec<CachedLayerQ4Kv>,
}

/// Longest-prefix-match in-RAM (+ optional NVMe disk) `Q4-KV` cache.
pub struct RadixKvCache {
    max_entries: usize,
    disk_dir: Option<PathBuf>,
    entries: HashMap<[u8; 32], RadixKvEntry>,
    lru_order: Vec<[u8; 32]>,
    pub total_hits: u64,
    pub total_hit_tokens: u64,
}

impl RadixKvCache {
    pub fn new(max_entries: usize, disk_dir: Option<PathBuf>) -> Self {
        if let Some(ref d) = disk_dir {
            let _ = std::fs::create_dir_all(d);
        }
        Self {
            max_entries: max_entries.max(1),
            disk_dir,
            entries: HashMap::new(),
            lru_order: Vec::new(),
            total_hits: 0,
            total_hit_tokens: 0,
        }
    }

    /// Find the longest cached prefix strictly shorter than `prompt_tokens.len()`
    /// (leaving at least 1 token so final logits are always freshly evaluated).
    pub fn find_longest_prefix(&mut self, prompt_tokens: &[u32]) -> Option<RadixKvEntry> {
        let max_len = prompt_tokens.len().saturating_sub(1);
        let max_aligned = (max_len / RADIX_BLOCK_TOKENS) * RADIX_BLOCK_TOKENS;
        if max_aligned < RADIX_BLOCK_TOKENS {
            return None;
        }
        let mut len = max_aligned;
        while len >= RADIX_BLOCK_TOKENS {
            let key = hash_token_prefix(&prompt_tokens[..len]);
            if let Some(entry) = self.entries.get(&key).cloned() {
                self.total_hits += 1;
                self.total_hit_tokens += entry.prefix_len as u64;
                return Some(entry);
            }
            if let Some(entry) = self.load_from_disk(&key, len) {
                self.total_hits += 1;
                self.total_hit_tokens += entry.prefix_len as u64;
                self.insert_ram(key, entry.clone());
                return Some(entry);
            }
            len = len.saturating_sub(RADIX_BLOCK_TOKENS);
        }
        None
    }

    pub fn insert_prefix(&mut self, prompt_tokens: &[u32], entry: RadixKvEntry) {
        if entry.prefix_len < RADIX_BLOCK_TOKENS || entry.prefix_len > prompt_tokens.len() {
            return;
        }
        let key = hash_token_prefix(&prompt_tokens[..entry.prefix_len]);
        self.save_to_disk(&key, &entry);
        self.insert_ram(key, entry);
    }

    fn insert_ram(&mut self, key: [u8; 32], entry: RadixKvEntry) {
        if !self.entries.contains_key(&key) {
            if self.lru_order.len() >= self.max_entries
                && let Some(evict) = self.lru_order.first().copied()
            {
                self.lru_order.remove(0);
                self.entries.remove(&evict);
            }
            self.lru_order.push(key);
        }
        self.entries.insert(key, entry);
    }

    fn disk_path(&self, key: &[u8; 32]) -> Option<PathBuf> {
        let dir = self.disk_dir.as_ref()?;
        let hex = blake3::Hash::from_bytes(*key).to_hex();
        Some(dir.join(format!("q4kv_{}.bin", &hex[..24])))
    }

    fn save_to_disk(&self, key: &[u8; 32], entry: &RadixKvEntry) {
        let Some(path) = self.disk_path(key) else {
            return;
        };
        if path.exists() {
            return;
        }
        let mut blob = Vec::new();
        blob.extend_from_slice(b"NQ4K");
        blob.extend_from_slice(&(entry.prefix_len as u32).to_le_bytes());
        blob.extend_from_slice(&(entry.layers.len() as u32).to_le_bytes());
        for l in &entry.layers {
            blob.extend_from_slice(&(l.kq.len() as u32).to_le_bytes());
            blob.extend_from_slice(&(l.km.len() as u32).to_le_bytes());
            blob.extend_from_slice(&l.kq);
            blob.extend_from_slice(&l.km);
            blob.extend_from_slice(&l.vq);
            blob.extend_from_slice(&l.vm);
        }
        let tmp = path.with_extension("tmp");
        if std::fs::write(&tmp, &blob).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        }
    }

    fn load_from_disk(&self, key: &[u8; 32], expected_len: usize) -> Option<RadixKvEntry> {
        let path = self.disk_path(key)?;
        let blob = std::fs::read(&path).ok()?;
        if blob.len() < 12 || &blob[0..4] != b"NQ4K" {
            return None;
        }
        let plen = u32::from_le_bytes([blob[4], blob[5], blob[6], blob[7]]) as usize;
        let n_layers = u32::from_le_bytes([blob[8], blob[9], blob[10], blob[11]]) as usize;
        if plen != expected_len {
            return None;
        }
        let mut cur = 12usize;
        let mut layers = Vec::with_capacity(n_layers);
        for _ in 0..n_layers {
            if cur + 8 > blob.len() {
                return None;
            }
            let q_len = u32::from_le_bytes([blob[cur], blob[cur + 1], blob[cur + 2], blob[cur + 3]]) as usize;
            let m_len = u32::from_le_bytes([blob[cur + 4], blob[cur + 5], blob[cur + 6], blob[cur + 7]]) as usize;
            cur += 8;
            let need = q_len.checked_mul(2)?.checked_add(m_len.checked_mul(2)?)?;
            if cur + need > blob.len() {
                return None;
            }
            let kq = blob[cur..cur + q_len].to_vec();
            cur += q_len;
            let km = blob[cur..cur + m_len].to_vec();
            cur += m_len;
            let vq = blob[cur..cur + q_len].to_vec();
            cur += q_len;
            let vm = blob[cur..cur + m_len].to_vec();
            cur += m_len;
            layers.push(CachedLayerQ4Kv { kq, km, vq, vm });
        }
        Some(RadixKvEntry { prefix_len: plen, layers })
    }

    pub fn entry_count(&self) -> usize {
        self.entries.len()
    }
}

#[inline]
fn bf16_to_f32(bits: u16) -> f32 {
    f32::from_bits(u32::from(bits) << 16)
}

#[inline]
fn f32_to_bf16(v: f32) -> u16 {
    let bits = v.to_bits();
    let round = bits.wrapping_add(0x7FFF + ((bits >> 16) & 1));
    (round >> 16) as u16
}

pub struct RequantizedQ2Tensor {
    pub weights: Vec<u8>,
    pub scales: Vec<u8>,
    pub biases: Vec<u8>,
}

/// Wave 3: Deterministically requantize an MLX 4-bit affine tensor (`group_size = 64`, `BF16`
/// scales/biases: `8 u32` = `32 B` weights per 64-group) into Noble 2-bit MLX affine
/// (`4 u32` = `16 B` weights per 64-group = `1.80x` total memory/BW reduction including scales/biases)
/// for `arch_id = 46` & `arch_id = 47`.
pub fn requantize_q4_to_q2_bf16(
    w_q4_bytes: &[u8],
    s_bf16_bytes: &[u8],
    b_bf16_bytes: &[u8],
) -> Result<RequantizedQ2Tensor, String> {
    if !w_q4_bytes.len().is_multiple_of(32) {
        return Err(format!("Q4 weight bytes {} not multiple of 32 (64 weights/group)", w_q4_bytes.len()));
    }
    let num_groups = w_q4_bytes.len() / 32;
    if s_bf16_bytes.len() != num_groups * 2 || b_bf16_bytes.len() != num_groups * 2 {
        return Err(format!(
            "Q4 scale/bias byte mismatch for {num_groups} groups (s={}, b={})",
            s_bf16_bytes.len(),
            b_bf16_bytes.len()
        ));
    }
    let mut w_q2 = vec![0u8; num_groups * 16];
    let mut s_q2 = vec![0u8; num_groups * 2];
    let mut b_q2 = vec![0u8; num_groups * 2];

    let process_chunk = |g_start: usize,
                         g_count: usize,
                         w_out: &mut [u8],
                         s_out: &mut [u8],
                         b_out: &mut [u8]| {
        let mut vals = [0.0f32; 64];
        for local_g in 0..g_count {
            let g = g_start + local_g;
            let s4 = bf16_to_f32(u16::from_le_bytes([s_bf16_bytes[g * 2], s_bf16_bytes[g * 2 + 1]]));
            let b4 = bf16_to_f32(u16::from_le_bytes([b_bf16_bytes[g * 2], b_bf16_bytes[g * 2 + 1]]));
            let mut gmin = f32::INFINITY;
            let mut gmax = f32::NEG_INFINITY;
            let base4 = g * 32;
            for byte_i in 0..32usize {
                let byte = w_q4_bytes[base4 + byte_i];
                let v0 = f32::from(byte & 0x0F) * s4 + b4;
                let v1 = f32::from(byte >> 4) * s4 + b4;
                vals[byte_i * 2] = v0;
                vals[byte_i * 2 + 1] = v1;
                gmin = gmin.min(v0).min(v1);
                gmax = gmax.max(v0).max(v1);
            }
            let span = gmax - gmin;
            let scale = if span > 1e-12 { span / 3.0 } else { 0.0 };
            let inv_scale = if scale > 0.0 { 1.0 / scale } else { 0.0 };
            let s2_u16 = f32_to_bf16(scale);
            let b2_u16 = f32_to_bf16(gmin);
            s_out[local_g * 2..local_g * 2 + 2].copy_from_slice(&s2_u16.to_le_bytes());
            b_out[local_g * 2..local_g * 2 + 2].copy_from_slice(&b2_u16.to_le_bytes());

            let base2 = local_g * 16;
            for out_b in 0..16usize {
                let mut packed = 0u8;
                for sub in 0..4usize {
                    let v = vals[out_b * 4 + sub];
                    let q = if inv_scale > 0.0 {
                        ((v - gmin) * inv_scale).round().clamp(0.0, 3.0) as u8
                    } else {
                        0u8
                    };
                    packed |= (q & 3) << (sub * 2);
                }
                w_out[base2 + out_b] = packed;
            }
        }
    };

    let n_threads = if num_groups >= 4096 {
        std::thread::available_parallelism().map(|n| n.get()).unwrap_or(8).min(16)
    } else {
        1
    };
    if n_threads <= 1 {
        process_chunk(0, num_groups, &mut w_q2, &mut s_q2, &mut b_q2);
    } else {
        let chunk_groups = num_groups.div_ceil(n_threads);
        std::thread::scope(|scope| {
            let mut w_rest = w_q2.as_mut_slice();
            let mut s_rest = s_q2.as_mut_slice();
            let mut b_rest = b_q2.as_mut_slice();
            let mut g_off = 0usize;
            while g_off < num_groups {
                let cnt = chunk_groups.min(num_groups - g_off);
                let (w_head, w_tail) = w_rest.split_at_mut(cnt * 16);
                let (s_head, s_tail) = s_rest.split_at_mut(cnt * 2);
                let (b_head, b_tail) = b_rest.split_at_mut(cnt * 2);
                w_rest = w_tail;
                s_rest = s_tail;
                b_rest = b_tail;
                let start = g_off;
                scope.spawn(move || process_chunk(start, cnt, w_head, s_head, b_head));
                g_off += cnt;
            }
        });
    }
    Ok(RequantizedQ2Tensor { weights: w_q2, scales: s_q2, biases: b_q2 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suffix_draft_predicts_repeated_code_patterns_with_zero_gpu_cost() {
        let hist = vec![10, 20, 30, 40, 50, 60, 99, 10, 20, 30];
        assert_eq!(propose_suffix_draft(&hist, 3), vec![40, 50, 60]);
        let unique = vec![1, 2, 3, 4, 5, 6];
        assert!(propose_suffix_draft(&unique, 3).is_empty());
    }

    #[test]
    fn radix_kv_cache_matches_longest_aligned_prefix_and_roundtrips_disk() {
        let tmp = std::env::temp_dir().join(format!("noble_radix_kv_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let prompt1: Vec<u32> = (100..140).collect();
        let entry = RadixKvEntry {
            prefix_len: 32,
            layers: vec![CachedLayerQ4Kv {
                kq: vec![1, 2, 3, 4],
                km: vec![5, 6, 7, 8],
                vq: vec![9, 10, 11, 12],
                vm: vec![13, 14, 15, 16],
            }],
        };
        {
            let mut cache = RadixKvCache::new(4, Some(tmp.clone()));
            cache.insert_prefix(&prompt1, entry.clone());
            let mut prompt2 = prompt1[..32].to_vec();
            prompt2.extend_from_slice(&[999, 1000, 1001]);
            let hit = cache.find_longest_prefix(&prompt2).expect("RAM prefix hit");
            assert_eq!(hit.prefix_len, 32);
            assert_eq!(hit.layers[0].kq, vec![1, 2, 3, 4]);
        }
        // Cold reload from NVMe disk
        {
            let mut cache = RadixKvCache::new(4, Some(tmp.clone()));
            let mut prompt3 = prompt1[..32].to_vec();
            prompt3.push(777);
            let hit = cache.find_longest_prefix(&prompt3).expect("NVMe disk prefix hit");
            assert_eq!(hit.prefix_len, 32);
            assert_eq!(hit.layers[0].vm, vec![13, 14, 15, 16]);
        }
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn requantize_q4_to_q2_preserves_endpoints_and_halves_weight_bytes() {
        let w4 = vec![0xF0u8; 32]; // alternating 0 and 15 nibbles
        let s4 = f32_to_bf16(0.125).to_le_bytes().to_vec();
        let b4 = f32_to_bf16(-1.0).to_le_bytes().to_vec();
        let q2 = requantize_q4_to_q2_bf16(&w4, &s4, &b4).expect("requantize");
        assert_eq!(q2.weights.len(), 16);
        assert_eq!(q2.scales.len(), 2);
        assert_eq!(q2.biases.len(), 2);
        // Every 4 elements = [0, 3, 0, 3] => 0b11_00_11_00 = 0xCC
        assert!(q2.weights.iter().all(|&b| b == 0xCC));
    }
}
