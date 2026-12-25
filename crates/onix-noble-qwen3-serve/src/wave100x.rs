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

/// Zero-GPU-submit suffix-match draft predictor (`max_draft <= 7`, verifying up to 8 tokens/pass).
pub fn propose_suffix_draft(history: &[u32], max_draft: usize) -> Vec<u32> {
    let cap = max_draft.min(7);
    if cap == 0 || history.len() < 4 {
        return Vec::new();
    }
    let n = history.len();
    for needle_len in (2..=8).rev() {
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

/// Optional 1-layer EAGLE-3 FP32 KV + last target aux_cap snapshot for exact prefix-cache reuse.
#[derive(Clone)]
pub struct CachedEagle3Kv {
    pub k_cache: Vec<u8>,
    pub v_cache: Vec<u8>,
    pub last_aux: Vec<u8>,
}

/// Complete multi-layer `Q4-KV` prefix snapshot for `prefix_len` tokens.
#[derive(Clone)]
pub struct RadixKvEntry {
    pub prefix_len: usize,
    pub tokens: Vec<u32>,
    pub layers: Vec<CachedLayerQ4Kv>,
    pub eagle3_kv: Option<CachedEagle3Kv>,
}

/// Longest-prefix-match in-RAM + Noble Store Castore (`NOBLE-MANTLE-CN1` verified) `Q4-KV` cache.
pub struct RadixKvCache {
    max_entries: usize,
    disk_dir: Option<PathBuf>,
    entries: HashMap<[u8; 32], RadixKvEntry>,
    lru_order: Vec<[u8; 32]>,
    pub total_hits: u64,
    pub total_hit_tokens: u64,
    pub castore_verified_hits: u64,
    pub castore_tamper_rejections: u64,
}

const KV_CASTORE_MAGIC: [u8; 16] = *b"NOBLE-MANTLE-CN1";
const KV_CASTORE_NODE_LEN: usize = 59;
const KV_CASTORE_KIND: u8 = 2;

impl RadixKvCache {
    pub fn new(max_entries: usize, disk_dir: Option<PathBuf>) -> Self {
        if let Some(ref d) = disk_dir {
            let _ = std::fs::create_dir_all(d.join("mantle/castore"));
            let _ = std::fs::create_dir_all(d.join("noble-index/by-key"));
        }
        Self {
            max_entries: max_entries.max(1),
            disk_dir,
            entries: HashMap::new(),
            lru_order: Vec::new(),
            total_hits: 0,
            total_hit_tokens: 0,
            castore_verified_hits: 0,
            castore_tamper_rejections: 0,
        }
    }

    /// Wave 31: Find the longest cached prefix at ANY token boundary strictly shorter than
    /// `prompt_tokens.len()` (leaving at least 1 token so final logits are always freshly evaluated).
    /// Returns `(entry, lcp_len)` where `lcp_len <= entry.prefix_len` is the exact shared prefix length.
    pub fn find_longest_prefix(&mut self, prompt_tokens: &[u32]) -> Option<(RadixKvEntry, usize)> {
        let max_len = prompt_tokens.len().saturating_sub(1);
        if max_len < RADIX_BLOCK_TOKENS {
            return None;
        }
        // 1. RAM true token-boundary LCP scan (O(entries * lcp) ~ <2 us for 32 entries):
        //    hits shared system prompts + multi-turn prefixes at ANY token boundary!
        let mut best_ram: Option<([u8; 32], usize, bool)> = None;
        for (key, entry) in &self.entries {
            let lcp = if !entry.tokens.is_empty() {
                entry
                    .tokens
                    .iter()
                    .zip(prompt_tokens.iter())
                    .take_while(|(a, b)| a == b)
                    .count()
                    .min(entry.prefix_len)
                    .min(max_len)
            } else if entry.prefix_len <= max_len
                && hash_token_prefix(&prompt_tokens[..entry.prefix_len]) == *key
            {
                entry.prefix_len
            } else {
                0
            };
            if lcp >= RADIX_BLOCK_TOKENS {
                let has_e3 = entry.eagle3_kv.is_some();
                let better = match best_ram {
                    None => true,
                    Some((_, prev_lcp, prev_e3)) => {
                        lcp > prev_lcp || (lcp == prev_lcp && has_e3 && !prev_e3)
                    }
                };
                if better {
                    best_ram = Some((*key, lcp, has_e3));
                }
            }
        }
        let best_ram_lcp = best_ram.map(|(_, l, _)| l).unwrap_or(0);

        // 2. Check Noble Store Castore on disk for any exact longer prefix (exact max_len or 32-tok blocks)
        let mut disk_candidates: Vec<usize> = Vec::new();
        if max_len > best_ram_lcp {
            disk_candidates.push(max_len);
        }
        let mut bl = (max_len / RADIX_BLOCK_TOKENS) * RADIX_BLOCK_TOKENS;
        while bl > best_ram_lcp && bl >= RADIX_BLOCK_TOKENS {
            if bl != max_len {
                disk_candidates.push(bl);
            }
            bl = bl.saturating_sub(RADIX_BLOCK_TOKENS);
        }
        for len in disk_candidates {
            let key = hash_token_prefix(&prompt_tokens[..len]);
            if let Some(mut entry) = self.load_from_disk(&key, len) {
                if entry.tokens.is_empty() {
                    entry.tokens = prompt_tokens[..len].to_vec();
                }
                let lcp = entry
                    .tokens
                    .iter()
                    .zip(prompt_tokens.iter())
                    .take_while(|(a, b)| a == b)
                    .count()
                    .min(entry.prefix_len)
                    .min(max_len);
                if lcp >= RADIX_BLOCK_TOKENS {
                    self.total_hits += 1;
                    self.total_hit_tokens += lcp as u64;
                    self.castore_verified_hits += 1;
                    self.insert_ram(key, entry.clone());
                    return Some((entry, lcp));
                }
            }
        }

        if let Some((key, lcp, _)) = best_ram
            && let Some(entry) = self.entries.get(&key).cloned()
        {
            self.total_hits += 1;
            self.total_hit_tokens += lcp as u64;
            return Some((entry, lcp));
        }
        None
    }

    pub fn insert_prefix(&mut self, prompt_tokens: &[u32], mut entry: RadixKvEntry) {
        if entry.prefix_len < RADIX_BLOCK_TOKENS || entry.prefix_len > prompt_tokens.len() {
            return;
        }
        if entry.tokens.len() != entry.prefix_len {
            entry.tokens = prompt_tokens[..entry.prefix_len].to_vec();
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

    fn key_index_path(&self, key: &[u8; 32]) -> Option<PathBuf> {
        let dir = self.disk_dir.as_ref()?;
        let hex = blake3::Hash::from_bytes(*key).to_hex();
        Some(dir.join("noble-index/by-key").join(format!("kv_{}.json", &hex[..32])))
    }

    fn save_to_disk(&self, key: &[u8; 32], entry: &RadixKvEntry) {
        let (Some(dir), Some(idx_path)) = (self.disk_dir.as_ref(), self.key_index_path(key)) else {
            return;
        };
        if idx_path.exists() && entry.eagle3_kv.is_none() {
            return;
        }
        let mut blob = Vec::new();
        blob.extend_from_slice(b"NQ4L");
        blob.extend_from_slice(&(entry.prefix_len as u32).to_le_bytes());
        blob.extend_from_slice(&(entry.layers.len() as u32).to_le_bytes());
        for l in &entry.layers {
            blob.extend_from_slice(&(l.kq.len() as u32).to_le_bytes());
            blob.extend_from_slice(&(l.km.len() as u32).to_le_bytes());
            blob.extend_from_slice(&(l.vq.len() as u32).to_le_bytes());
            blob.extend_from_slice(&(l.vm.len() as u32).to_le_bytes());
            blob.extend_from_slice(&l.kq);
            blob.extend_from_slice(&l.km);
            blob.extend_from_slice(&l.vq);
            blob.extend_from_slice(&l.vm);
        }
        if let Some(ref e3) = entry.eagle3_kv {
            blob.extend_from_slice(b"E3KV");
            blob.extend_from_slice(&(e3.k_cache.len() as u32).to_le_bytes());
            blob.extend_from_slice(&(e3.v_cache.len() as u32).to_le_bytes());
            blob.extend_from_slice(&(e3.last_aux.len() as u32).to_le_bytes());
            blob.extend_from_slice(&e3.k_cache);
            blob.extend_from_slice(&e3.v_cache);
            blob.extend_from_slice(&e3.last_aux);
        }
        if !entry.tokens.is_empty() {
            blob.extend_from_slice(b"TOKS");
            blob.extend_from_slice(&(entry.tokens.len() as u32).to_le_bytes());
            for &t in &entry.tokens {
                blob.extend_from_slice(&t.to_le_bytes());
            }
        }
        let payload_b3 = *blake3::hash(&blob).as_bytes();
        let mut node = Vec::with_capacity(KV_CASTORE_NODE_LEN);
        node.extend_from_slice(&KV_CASTORE_MAGIC);
        node.push(1);
        node.push(KV_CASTORE_KIND);
        node.push(0);
        node.extend_from_slice(&(blob.len() as u64).to_le_bytes());
        node.extend_from_slice(&payload_b3);
        let root_hex = blake3::hash(&node).to_hex().to_string();
        let env_dir = dir.join("mantle/castore").join(&root_hex);
        if std::fs::create_dir_all(&env_dir).is_err() {
            return;
        }
        let node_tmp = env_dir.join("node.postcard.tmp");
        let content_tmp = env_dir.join("content.tmp");
        if std::fs::write(&node_tmp, &node).is_ok()
            && std::fs::rename(&node_tmp, env_dir.join("node.postcard")).is_ok()
            && std::fs::write(&content_tmp, &blob).is_ok()
            && std::fs::rename(&content_tmp, env_dir.join("content")).is_ok()
        {
            let prefix_hex = blake3::Hash::from_bytes(*key).to_hex().to_string();
            let payload_hex = blake3::Hash::from_bytes(payload_b3).to_hex().to_string();
            let idx_json = format!(
                "{{\"schema\":\"noble-kv-castore-key/v1\",\"prefix_blake3\":\"{prefix_hex}\",\"castore_root\":\"mantle/castore/{root_hex}\",\"payload_blake3\":\"{payload_hex}\",\"byte_len\":{}}}",
                blob.len()
            );
            let idx_tmp = idx_path.with_extension("json.tmp");
            if std::fs::write(&idx_tmp, idx_json.as_bytes()).is_ok() {
                let _ = std::fs::rename(&idx_tmp, &idx_path);
            }
        }
    }

    fn load_from_disk(&mut self, key: &[u8; 32], expected_len: usize) -> Option<RadixKvEntry> {
        let dir = self.disk_dir.as_ref()?;
        let idx_path = self.key_index_path(key)?;
        let idx_meta = std::fs::symlink_metadata(&idx_path).ok()?;
        if idx_meta.file_type().is_symlink() || idx_meta.len() > 4096 {
            self.castore_tamper_rejections += 1;
            return None;
        }
        let idx_raw = std::fs::read(&idx_path).ok()?;
        let idx_val: serde_json::Value = serde_json::from_slice(&idx_raw).ok()?;
        let root_name = idx_val["castore_root"].as_str()?;
        let expected_b3_hex = idx_val["payload_blake3"].as_str()?;
        let root_hex = root_name.strip_prefix("mantle/castore/")?;
        if root_hex.len() != 64 || !root_hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            self.castore_tamper_rejections += 1;
            return None;
        }
        let env_dir = dir.join("mantle/castore").join(root_hex);
        if std::fs::symlink_metadata(&env_dir)
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(true)
        {
            self.castore_tamper_rejections += 1;
            return None;
        }
        let mut ent_count = 0usize;
        let mut saw_node = false;
        let mut saw_content = false;
        for ent in std::fs::read_dir(&env_dir).ok()? {
            let ent = ent.ok()?;
            if std::fs::symlink_metadata(ent.path())
                .map(|m| m.file_type().is_symlink())
                .unwrap_or(true)
            {
                self.castore_tamper_rejections += 1;
                return None;
            }
            ent_count += 1;
            match ent.file_name().to_str() {
                Some("node.postcard") => saw_node = true,
                Some("content") => saw_content = true,
                _ => {
                    self.castore_tamper_rejections += 1;
                    return None;
                }
            }
        }
        if ent_count != 2 || !saw_node || !saw_content {
            self.castore_tamper_rejections += 1;
            return None;
        }
        let node_path = env_dir.join("node.postcard");
        if std::fs::symlink_metadata(&node_path)
            .map(|m| m.len() != KV_CASTORE_NODE_LEN as u64)
            .unwrap_or(true)
        {
            self.castore_tamper_rejections += 1;
            return None;
        }
        let node_bytes = std::fs::read(&node_path).ok()?;
        if node_bytes.len() != KV_CASTORE_NODE_LEN
            || node_bytes[0..16] != KV_CASTORE_MAGIC
            || node_bytes[16] != 1
            || node_bytes[17] != KV_CASTORE_KIND
            || blake3::hash(&node_bytes).to_hex().as_str() != root_hex
        {
            self.castore_tamper_rejections += 1;
            return None;
        }
        let declared_size = u64::from_le_bytes(node_bytes[19..27].try_into().ok()?);
        let declared_b3: [u8; 32] = node_bytes[27..59].try_into().ok()?;
        let blob = std::fs::read(env_dir.join("content")).ok()?;
        if (blob.len() as u64) != declared_size
            || *blake3::hash(&blob).as_bytes() != declared_b3
            || blake3::Hash::from_bytes(declared_b3).to_hex().as_str() != expected_b3_hex
        {
            self.castore_tamper_rejections += 1;
            return None;
        }
        if blob.len() < 12 {
            return None;
        }
        let is_v2 = &blob[0..4] == b"NQ4L";
        if !is_v2 && &blob[0..4] != b"NQ4K" {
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
            let (kq_len, km_len, vq_len, vm_len) = if is_v2 {
                if cur + 16 > blob.len() {
                    return None;
                }
                let a = u32::from_le_bytes([blob[cur], blob[cur + 1], blob[cur + 2], blob[cur + 3]]) as usize;
                let b = u32::from_le_bytes([blob[cur + 4], blob[cur + 5], blob[cur + 6], blob[cur + 7]]) as usize;
                let c = u32::from_le_bytes([blob[cur + 8], blob[cur + 9], blob[cur + 10], blob[cur + 11]]) as usize;
                let d = u32::from_le_bytes([blob[cur + 12], blob[cur + 13], blob[cur + 14], blob[cur + 15]]) as usize;
                cur += 16;
                (a, b, c, d)
            } else {
                if cur + 8 > blob.len() {
                    return None;
                }
                let q_len = u32::from_le_bytes([blob[cur], blob[cur + 1], blob[cur + 2], blob[cur + 3]]) as usize;
                let m_len = u32::from_le_bytes([blob[cur + 4], blob[cur + 5], blob[cur + 6], blob[cur + 7]]) as usize;
                cur += 8;
                (q_len, m_len, q_len, m_len)
            };
            let need = kq_len.checked_add(km_len)?.checked_add(vq_len)?.checked_add(vm_len)?;
            if cur + need > blob.len() {
                return None;
            }
            let kq = blob[cur..cur + kq_len].to_vec();
            cur += kq_len;
            let km = blob[cur..cur + km_len].to_vec();
            cur += km_len;
            let vq = blob[cur..cur + vq_len].to_vec();
            cur += vq_len;
            let vm = blob[cur..cur + vm_len].to_vec();
            cur += vm_len;
            layers.push(CachedLayerQ4Kv { kq, km, vq, vm });
        }
        let mut eagle3_kv = None;
        if cur + 16 <= blob.len() && &blob[cur..cur + 4] == b"E3KV" {
            cur += 4;
            let k_len = u32::from_le_bytes([blob[cur], blob[cur + 1], blob[cur + 2], blob[cur + 3]]) as usize;
            let v_len = u32::from_le_bytes([blob[cur + 4], blob[cur + 5], blob[cur + 6], blob[cur + 7]]) as usize;
            let a_len = u32::from_le_bytes([blob[cur + 8], blob[cur + 9], blob[cur + 10], blob[cur + 11]]) as usize;
            cur += 12;
            if let Some(need) = k_len.checked_add(v_len).and_then(|s| s.checked_add(a_len))
                && cur + need <= blob.len()
            {
                let k_cache = blob[cur..cur + k_len].to_vec();
                cur += k_len;
                let v_cache = blob[cur..cur + v_len].to_vec();
                cur += v_len;
                let last_aux = blob[cur..cur + a_len].to_vec();
                cur += a_len;
                eagle3_kv = Some(CachedEagle3Kv { k_cache, v_cache, last_aux });
            }
        }
        let mut tokens = Vec::new();
        if cur + 8 <= blob.len() && &blob[cur..cur + 4] == b"TOKS" {
            cur += 4;
            let n_toks = u32::from_le_bytes([blob[cur], blob[cur + 1], blob[cur + 2], blob[cur + 3]]) as usize;
            cur += 4;
            if let Some(t_bytes) = n_toks.checked_mul(4)
                && cur + t_bytes <= blob.len()
            {
                tokens.reserve(n_toks);
                for ch in blob[cur..cur + t_bytes].chunks_exact(4) {
                    tokens.push(u32::from_le_bytes([ch[0], ch[1], ch[2], ch[3]]));
                }
            }
        }
        Some(RadixKvEntry { prefix_len: plen, tokens, layers, eagle3_kv })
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

/// Wave 9: Dequantize DeepSeek MLA `kv_b_proj` (`[H * 256, 512]` MLX Q4 group_size=64 BF16)
/// ONCE at load time into two contiguous BF16 weight absorption matrices:
/// - `w_uk_t`: `[H, 512, 128]` BF16 (`W_UK_T[h, c, d] = W_UK[h, d, c]`) for `arch_id = 55`
/// - `w_uv`:   `[H, 128, 512]` BF16 (`W_UV[h, d, c]`) for `arch_id = 57`
///
/// Enables true 8.89x-compressed lossless latent KV cache (`[max_seq, 576]` FP32) with zero
/// `kv_b_proj` materialization during decode or batched prefill/speculative verification.
pub struct AbsorbedMlaWeights {
    pub w_uk_t_bf16: Vec<u8>,
    pub w_uv_bf16: Vec<u8>,
}

pub fn dequantize_mla_kv_b_proj_to_bf16(
    w_q4_bytes: &[u8],
    s_bf16_bytes: &[u8],
    b_bf16_bytes: &[u8],
    num_heads: usize,
) -> Result<AbsorbedMlaWeights, String> {
    const D_NOPE: usize = 128;
    const D_V: usize = 128;
    const D_C: usize = 512;
    const GROUPS_PER_ROW: usize = D_C / 64; // 8 groups of 64
    const W_ROW_BYTES: usize = GROUPS_PER_ROW * 32; // 256 bytes/row
    const S_ROW_BYTES: usize = GROUPS_PER_ROW * 2; // 16 bytes/row
    let total_rows = num_heads * (D_NOPE + D_V);
    if w_q4_bytes.len() != total_rows * W_ROW_BYTES
        || s_bf16_bytes.len() != total_rows * S_ROW_BYTES
        || b_bf16_bytes.len() != total_rows * S_ROW_BYTES
    {
        return Err(format!(
            "kv_b_proj Q4 byte size mismatch for H={num_heads}: w={} s={} b={}",
            w_q4_bytes.len(),
            s_bf16_bytes.len(),
            b_bf16_bytes.len()
        ));
    }

    let mut w_uk_t_bf16 = vec![0u8; num_heads * D_C * D_NOPE * 2];
    let mut w_uv_bf16 = vec![0u8; num_heads * D_V * D_C * 2];

    for h in 0..num_heads {
        // 1. W_UK rows [h*256 .. h*256 + 128] -> transposed W_UK_T[h, c, d]
        for d in 0..D_NOPE {
            let row = h * (D_NOPE + D_V) + d;
            let w_base = row * W_ROW_BYTES;
            let s_base = row * S_ROW_BYTES;
            for g in 0..GROUPS_PER_ROW {
                let s = bf16_to_f32(u16::from_le_bytes([
                    s_bf16_bytes[s_base + g * 2],
                    s_bf16_bytes[s_base + g * 2 + 1],
                ]));
                let b = bf16_to_f32(u16::from_le_bytes([
                    b_bf16_bytes[s_base + g * 2],
                    b_bf16_bytes[s_base + g * 2 + 1],
                ]));
                let gw = w_base + g * 32;
                for bi in 0..32usize {
                    let byte = w_q4_bytes[gw + bi];
                    let c0 = g * 64 + bi * 2;
                    let c1 = c0 + 1;
                    let v0 = f32_to_bf16(f32::from(byte & 0x0F) * s + b).to_le_bytes();
                    let v1 = f32_to_bf16(f32::from(byte >> 4) * s + b).to_le_bytes();
                    let dst0 = ((h * D_C + c0) * D_NOPE + d) * 2;
                    let dst1 = ((h * D_C + c1) * D_NOPE + d) * 2;
                    w_uk_t_bf16[dst0] = v0[0];
                    w_uk_t_bf16[dst0 + 1] = v0[1];
                    w_uk_t_bf16[dst1] = v1[0];
                    w_uk_t_bf16[dst1 + 1] = v1[1];
                }
            }
        }
        // 2. W_UV rows [h*256 + 128 .. h*256 + 256] -> direct W_UV[h, d, c]
        for d in 0..D_V {
            let row = h * (D_NOPE + D_V) + D_NOPE + d;
            let w_base = row * W_ROW_BYTES;
            let s_base = row * S_ROW_BYTES;
            let dst_row = (h * D_V + d) * D_C * 2;
            for g in 0..GROUPS_PER_ROW {
                let s = bf16_to_f32(u16::from_le_bytes([
                    s_bf16_bytes[s_base + g * 2],
                    s_bf16_bytes[s_base + g * 2 + 1],
                ]));
                let b = bf16_to_f32(u16::from_le_bytes([
                    b_bf16_bytes[s_base + g * 2],
                    b_bf16_bytes[s_base + g * 2 + 1],
                ]));
                let gw = w_base + g * 32;
                for bi in 0..32usize {
                    let byte = w_q4_bytes[gw + bi];
                    let c0 = g * 64 + bi * 2;
                    let v0 = f32_to_bf16(f32::from(byte & 0x0F) * s + b).to_le_bytes();
                    let v1 = f32_to_bf16(f32::from(byte >> 4) * s + b).to_le_bytes();
                    let dst0 = dst_row + c0 * 2;
                    w_uv_bf16[dst0] = v0[0];
                    w_uv_bf16[dst0 + 1] = v0[1];
                    w_uv_bf16[dst0 + 2] = v1[0];
                    w_uv_bf16[dst0 + 3] = v1[1];
                }
            }
        }
    }

    Ok(AbsorbedMlaWeights { w_uk_t_bf16, w_uv_bf16 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suffix_draft_predicts_repeated_code_patterns_with_zero_gpu_cost() {
        let hist = vec![10, 20, 30, 40, 50, 60, 70, 80, 90, 100, 99, 10, 20, 30];
        assert_eq!(propose_suffix_draft(&hist, 3), vec![40, 50, 60]);
        assert_eq!(propose_suffix_draft(&hist, 7), vec![40, 50, 60, 70, 80, 90, 100]);
        let unique = vec![1, 2, 3, 4, 5, 6];
        assert!(propose_suffix_draft(&unique, 7).is_empty());
    }

    #[test]
    fn mla_kv_b_proj_absorption_preserves_bilinear_transpose_identity() {
        let num_heads = 2usize;
        let total_rows = num_heads * 256;
        let mut w4 = vec![0u8; total_rows * 256];
        let mut s4 = vec![0u8; total_rows * 16];
        let mut b4 = vec![0u8; total_rows * 16];
        for (i, b) in w4.iter_mut().enumerate() {
            *b = ((i * 37 + 11) & 0xFF) as u8;
        }
        let s_bits = f32_to_bf16(0.0625).to_le_bytes();
        let b_bits = f32_to_bf16(-0.5).to_le_bytes();
        for g in 0..(total_rows * 8) {
            s4[g * 2..g * 2 + 2].copy_from_slice(&s_bits);
            b4[g * 2..g * 2 + 2].copy_from_slice(&b_bits);
        }
        let abs = dequantize_mla_kv_b_proj_to_bf16(&w4, &s4, &b4, num_heads).expect("absorb");
        assert_eq!(abs.w_uk_t_bf16.len(), num_heads * 512 * 128 * 2);
        assert_eq!(abs.w_uv_bf16.len(), num_heads * 128 * 512 * 2);

        // Verify dot(q_nope @ W_UK, c_kv) == dot(q_nope, W_UK @ c_kv) on head 1
        let q: Vec<f32> = (0..128).map(|i| ((i as f32) - 64.0) * 0.01).collect();
        let c: Vec<f32> = (0..512).map(|i| ((i as f32) - 256.0) * 0.005).collect();
        let h = 1usize;
        let mut lhs = 0.0f32;
        for (ci, &c_val) in c.iter().enumerate() {
            let mut qa = 0.0f32;
            for (d, &q_val) in q.iter().enumerate() {
                let off = ((h * 512 + ci) * 128 + d) * 2;
                let w = bf16_to_f32(u16::from_le_bytes([abs.w_uk_t_bf16[off], abs.w_uk_t_bf16[off + 1]]));
                qa += q_val * w;
            }
            lhs += qa * c_val;
        }
        let mut rhs = 0.0f32;
        for (d, &q_val) in q.iter().enumerate() {
            let row = h * 256 + d;
            let mut kn = 0.0f32;
            for g in 0..8 {
                for bi in 0..32 {
                    let byte = w4[row * 256 + g * 32 + bi];
                    let w0 = f32::from(byte & 0x0F) * 0.0625 - 0.5;
                    let w1 = f32::from(byte >> 4) * 0.0625 - 0.5;
                    kn += w0 * c[g * 64 + bi * 2] + w1 * c[g * 64 + bi * 2 + 1];
                }
            }
            rhs += q_val * kn;
        }
        assert!((lhs - rhs).abs() < 1e-4, "bilinear mismatch: lhs={lhs} rhs={rhs}");
    }

    #[test]
    fn radix_kv_cache_matches_longest_aligned_prefix_and_roundtrips_disk() {
        let tmp = std::env::temp_dir().join(format!("noble_radix_kv_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let prompt1: Vec<u32> = (100..140).collect();
        let entry = RadixKvEntry {
            prefix_len: 32,
            tokens: prompt1[..32].to_vec(),
            layers: vec![CachedLayerQ4Kv {
                kq: vec![1, 2, 3, 4],
                km: vec![5, 6, 7, 8],
                vq: vec![9, 10, 11, 12],
                vm: vec![13, 14, 15, 16],
            }],
            eagle3_kv: None,
        };
        {
            let mut cache = RadixKvCache::new(4, Some(tmp.clone()));
            cache.insert_prefix(&prompt1, entry.clone());
            let mut prompt2 = prompt1[..32].to_vec();
            prompt2.extend_from_slice(&[999, 1000, 1001]);
            let (hit, lcp) = cache.find_longest_prefix(&prompt2).expect("RAM prefix hit");
            assert_eq!(lcp, 32);
            assert_eq!(hit.prefix_len, 32);
            assert_eq!(hit.layers[0].kq, vec![1, 2, 3, 4]);
        }
        // Cold reload from Noble Store Castore (`NOBLE-MANTLE-CN1` verified)
        {
            let mut cache = RadixKvCache::new(4, Some(tmp.clone()));
            let mut prompt3 = prompt1[..32].to_vec();
            prompt3.push(777);
            let (hit, lcp) = cache.find_longest_prefix(&prompt3).expect("NVMe castore prefix hit");
            assert_eq!(lcp, 32);
            assert_eq!(hit.prefix_len, 32);
            assert_eq!(hit.tokens, prompt1[..32]);
            assert_eq!(hit.layers[0].vm, vec![13, 14, 15, 16]);
            assert_eq!(cache.castore_verified_hits, 1);
            assert_eq!(cache.castore_tamper_rejections, 0);
        }
        // Wave 31: Mid-block shared system prompt (50 tokens) + Question A vs Question B -> exact 50-tok LCP hit!
        {
            let mut cache = RadixKvCache::new(4, None);
            let mut prompt_a: Vec<u32> = (1000..1050).collect();
            prompt_a.extend_from_slice(&(2000..2030).collect::<Vec<u32>>()); // 80 tokens
            let entry_a = RadixKvEntry {
                prefix_len: 80,
                tokens: prompt_a.clone(),
                layers: vec![CachedLayerQ4Kv {
                    kq: vec![7u8; 80],
                    km: vec![8u8; 80],
                    vq: vec![9u8; 80],
                    vm: vec![10u8; 80],
                }],
                eagle3_kv: None,
            };
            cache.insert_prefix(&prompt_a, entry_a);
            let mut prompt_b: Vec<u32> = (1000..1050).collect(); // exact 50-tok shared prefix (NOT multiple of 32!)
            prompt_b.extend_from_slice(&(3000..3025).collect::<Vec<u32>>());
            let (hit_b, lcp_b) = cache.find_longest_prefix(&prompt_b).expect("Wave 31 mid-block LCP hit");
            assert_eq!(lcp_b, 50);
            assert_eq!(hit_b.prefix_len, 80);
        }
        // Negative control 1: rogue extra file inside KV castore dir MUST fail closed
        {
            let castore_root = tmp.join("mantle/castore");
            let mut rogue_path = None;
            for ent in std::fs::read_dir(&castore_root).expect("read castore") {
                let dir = ent.expect("ent").path();
                if dir.is_dir() {
                    let rp = dir.join("rogue.extra");
                    std::fs::write(&rp, b"evil").expect("write rogue");
                    rogue_path = Some(rp);
                }
            }
            let rp = rogue_path.expect("rogue path");
            let mut cache = RadixKvCache::new(4, Some(tmp.clone()));
            let mut prompt_rogue = prompt1[..32].to_vec();
            prompt_rogue.push(887);
            assert!(
                cache.find_longest_prefix(&prompt_rogue).is_none(),
                "rogue extra file in KV castore dir MUST fail closed"
            );
            assert_eq!(cache.castore_tamper_rejections, 1);
            std::fs::remove_file(&rp).expect("cleanup rogue");
        }
        // Negative control 2: 1-byte tamper of KV castore blob MUST fail closed (cache miss, rejection counted)
        {
            let castore_root = tmp.join("mantle/castore");
            let mut tampered = false;
            for ent in std::fs::read_dir(&castore_root).expect("read castore") {
                let p = ent.expect("ent").path().join("content");
                if p.is_file() {
                    let mut b = std::fs::read(&p).expect("read kv content");
                    b[0] ^= 0x01;
                    std::fs::write(&p, &b).expect("corrupt kv content");
                    tampered = true;
                }
            }
            assert!(tampered, "expected castore content file");
            let mut cache = RadixKvCache::new(4, Some(tmp.clone()));
            let mut prompt4 = prompt1[..32].to_vec();
            prompt4.push(888);
            assert!(
                cache.find_longest_prefix(&prompt4).is_none(),
                "1-byte tampered KV castore blob MUST be rejected fail-closed"
            );
            assert_eq!(cache.castore_tamper_rejections, 1);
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
