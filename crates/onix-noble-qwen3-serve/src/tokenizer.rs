// SPDX-License-Identifier: Apache-2.0

//! Pure-Rust HuggingFace ByteLevel BPE tokenizer + Qwen3 ChatML formatter for `tokenizer.json`.

use std::collections::HashMap;
use std::path::Path;

use serde_json::Value;

pub const IM_END_ID: u32 = 151_645;
pub const EOS_ID: u32 = 151_643;

struct TrieNode {
    children: Vec<(u8, usize)>,
    token_id: Option<u32>,
}

pub struct BpeTokenizer {
    vocab: HashMap<String, u32>,
    id_to_piece: Vec<String>,
    merges: HashMap<(String, String), usize>,
    special_tokens: Vec<(String, u32)>,
    byte_to_char: [char; 256],
    char_to_byte: HashMap<char, u8>,
    rwkv_trie: Option<Vec<TrieNode>>,
}

fn build_gpt2_byte_maps() -> ([char; 256], HashMap<char, u8>) {
    let mut bs: Vec<u8> = Vec::new();
    for b in b'!'..=b'~' {
        bs.push(b);
    }
    for b in 0xA1u8..=0xACu8 {
        bs.push(b);
    }
    for b in 0xAEu8..=0xFFu8 {
        bs.push(b);
    }
    let mut cs: Vec<u32> = bs.iter().map(|&b| u32::from(b)).collect();
    let mut n = 0u32;
    for b in 0..=255u8 {
        if !bs.contains(&b) {
            bs.push(b);
            cs.push(256 + n);
            n += 1;
        }
    }
    let mut b2c = ['\0'; 256];
    let mut c2b = HashMap::with_capacity(256);
    for (b, c_u32) in bs.into_iter().zip(cs) {
        let ch = char::from_u32(c_u32).unwrap_or('?');
        b2c[b as usize] = ch;
        c2b.insert(ch, b);
    }
    (b2c, c2b)
}

impl BpeTokenizer {
    pub fn from_file(path: &Path) -> Result<Self, String> {
        let raw = std::fs::read(path)
            .map_err(|e| format!("read {}: {e}", path.display()))?;
        Self::from_bytes(&raw)
    }

    pub fn from_bytes(raw: &[u8]) -> Result<Self, String> {
        let val: Value =
            serde_json::from_slice(raw).map_err(|e| format!("parse tokenizer.json: {e}"))?;

        let vocab_obj = val["model"]["vocab"]
            .as_object()
            .ok_or("missing model.vocab")?;
        let mut vocab = HashMap::with_capacity(vocab_obj.len() + 64);
        let mut max_id = 0usize;
        for (k, v) in vocab_obj {
            let id = v.as_u64().ok_or("non-integer vocab id")? as u32;
            max_id = max_id.max(id as usize);
            vocab.insert(k.clone(), id);
        }

        let mut special_tokens = Vec::new();
        if let Some(added) = val["added_tokens"].as_array() {
            for item in added {
                if let (Some(content), Some(id)) = (item["content"].as_str(), item["id"].as_u64()) {
                    let id_u32 = id as u32;
                    max_id = max_id.max(id_u32 as usize);
                    vocab.insert(content.to_string(), id_u32);
                    special_tokens.push((content.to_string(), id_u32));
                }
            }
        }
        // Longest special token first for greedy matching
        special_tokens.sort_by_key(|b| std::cmp::Reverse(b.0.len()));

        let mut id_to_piece = vec![String::new(); max_id + 1];
        for (k, &id) in &vocab {
            id_to_piece[id as usize] = k.clone();
        }

        let (byte_to_char, char_to_byte) = build_gpt2_byte_maps();
        let is_rwkv_trie = val["model"]["type"].as_str() == Some("RwkvTrie");

        let mut merges = HashMap::new();
        let rwkv_trie = if is_rwkv_trie {
            let mut nodes = vec![TrieNode {
                children: Vec::new(),
                token_id: None,
            }];
            for (piece, &id) in &vocab {
                if special_tokens.iter().any(|(_, sid)| *sid == id) {
                    continue;
                }
                let mut raw_bytes = Vec::with_capacity(piece.len());
                for ch in piece.chars() {
                    if let Some(&b) = char_to_byte.get(&ch) {
                        raw_bytes.push(b);
                    } else {
                        let mut tmp = [0u8; 4];
                        raw_bytes.extend_from_slice(ch.encode_utf8(&mut tmp).as_bytes());
                    }
                }
                if raw_bytes.is_empty() {
                    continue;
                }
                let mut cur = 0usize;
                for b in raw_bytes {
                    let next = match nodes[cur].children.binary_search_by_key(&b, |&(k, _)| k) {
                        Ok(idx) => nodes[cur].children[idx].1,
                        Err(pos) => {
                            let new_idx = nodes.len();
                            nodes.push(TrieNode {
                                children: Vec::new(),
                                token_id: None,
                            });
                            nodes[cur].children.insert(pos, (b, new_idx));
                            new_idx
                        }
                    };
                    cur = next;
                }
                nodes[cur].token_id = Some(id);
            }
            Some(nodes)
        } else {
            let merges_arr = val["model"]["merges"]
                .as_array()
                .ok_or("missing model.merges")?;
            merges.reserve(merges_arr.len());
            for (rank, m) in merges_arr.iter().enumerate() {
                if let Some(s) = m.as_str() {
                    if let Some((a, b)) = s.split_once(' ') {
                        merges.insert((a.to_string(), b.to_string()), rank);
                    }
                } else if let Some(pair) = m.as_array()
                    && pair.len() == 2
                    && let (Some(a), Some(b)) = (pair[0].as_str(), pair[1].as_str())
                {
                    merges.insert((a.to_string(), b.to_string()), rank);
                }
            }
            None
        };

        Ok(Self {
            vocab,
            id_to_piece,
            merges,
            special_tokens,
            byte_to_char,
            char_to_byte,
            rwkv_trie,
        })
    }

    pub fn stop_token_ids(&self, config_eos: &[u32]) -> Vec<u32> {
        let mut stops: Vec<u32> = config_eos.to_vec();
        for name in [
            "<|im_end|>",
            "<|endoftext|>",
            "<|eot_id|>",
            "<|end_of_text|>",
            "<｜end▁of▁sentence｜>",
            "<|EOT|>",
        ] {
            if let Some(&id) = self.vocab.get(name)
                && !stops.contains(&id)
            {
                stops.push(id);
            }
        }
        if stops.is_empty() {
            stops.push(IM_END_ID);
            stops.push(EOS_ID);
        }
        stops
    }

    pub fn format_chat(&self, messages: &[(String, String)], disable_thinking: bool) -> String {
        if self.rwkv_trie.is_some() {
            // Official RWKV-7 G1n chat template (prompt_style='bot')
            let mut parts: Vec<String> = Vec::new();
            for (role, content) in messages {
                let label = match role.as_str() {
                    "system" => "System",
                    "user" => "User",
                    "assistant" => "Bot",
                    _ => "User",
                };
                parts.push(format!("{label}✿{}✿", content.trim()));
            }
            if disable_thinking {
                parts.push("Bot✿<think></think>".to_string());
            } else {
                parts.push("Bot✿<think".to_string());
            }
            return parts.join("\n");
        }
        if self.vocab.contains_key("<｜begin▁of▁sentence｜>")
            && !self.vocab.contains_key("<|im_start|>")
        {
            // DeepSeek-V2 / DeepSeek-Coder-V2 chat template
            let mut out = String::from("<｜begin▁of▁sentence｜>");
            for (role, content) in messages {
                match role.as_str() {
                    "system" => {
                        out.push_str(content);
                        out.push_str("\n\n");
                    }
                    "user" => {
                        out.push_str("User: ");
                        out.push_str(content);
                        out.push_str("\n\n");
                    }
                    "assistant" => {
                        out.push_str("Assistant: ");
                        out.push_str(content);
                        out.push_str("<｜end▁of▁sentence｜>");
                    }
                    _ => {
                        out.push_str(content);
                        out.push_str("\n\n");
                    }
                }
            }
            out.push_str("Assistant:");
            return out;
        }
        if self.vocab.contains_key("<|start_header_id|>") && !self.vocab.contains_key("<|im_start|>") {
            // Llama-3 chat template
            let mut out = String::from("<|begin_of_text|>");
            for (role, content) in messages {
                out.push_str("<|start_header_id|>");
                out.push_str(role);
                out.push_str("<|end_header_id|>\n\n");
                out.push_str(content);
                out.push_str("<|eot_id|>");
            }
            out.push_str("<|start_header_id|>assistant<|end_header_id|>\n\n");
            return out;
        }
        let mut out = String::new();
        for (role, content) in messages {
            out.push_str("<|im_start|>");
            out.push_str(role);
            out.push('\n');
            out.push_str(content);
            out.push_str("<|im_end|>\n");
        }
        out.push_str("<|im_start|>assistant\n");
        if disable_thinking && self.vocab.contains_key("<think>") {
            if self.vocab.contains_key("<s>") && !self.vocab.contains_key("<|endoftext|>") {
                // Nemotron-3.5 chat template: `<|im_start|>assistant\n<think></think>`
                out.push_str("<think></think>");
            } else {
                out.push_str("<think>\n\n</think>\n\n");
            }
        }
        out
    }

    fn encode_rwkv_trie(&self, bytes: &[u8], out: &mut Vec<u32>) {
        let Some(nodes) = &self.rwkv_trie else {
            return;
        };
        let mut i = 0usize;
        while i < bytes.len() {
            let mut cur = 0usize;
            let mut best_id: Option<u32> = None;
            let mut best_end = i;
            let mut j = i;
            while j < bytes.len() {
                match nodes[cur].children.binary_search_by_key(&bytes[j], |&(k, _)| k) {
                    Ok(pos) => {
                        cur = nodes[cur].children[pos].1;
                        j += 1;
                        if let Some(tid) = nodes[cur].token_id {
                            best_id = Some(tid);
                            best_end = j;
                        }
                    }
                    Err(_) => break,
                }
            }
            if let Some(tid) = best_id {
                out.push(tid);
                i = best_end;
            } else {
                // Fallback to 1-byte token (RWKV vocab encodes single byte `b` as `b + 1`)
                out.push(u32::from(bytes[i]) + 1);
                i += 1;
            }
        }
    }

    pub fn encode(&self, text: &str) -> Vec<u32> {
        let mut out = Vec::new();
        let mut rest = text;
        while !rest.is_empty() {
            // Check special tokens at current position
            if let Some((tok, id)) = self
                .special_tokens
                .iter()
                .find(|(s, _)| rest.starts_with(s.as_str()))
            {
                out.push(*id);
                rest = &rest[tok.len()..];
                continue;
            }
            // Find next special token occurrence
            let next_special = self
                .special_tokens
                .iter()
                .filter_map(|(s, _)| rest.find(s.as_str()))
                .min()
                .unwrap_or(rest.len());
            let chunk = &rest[..next_special];
            if self.rwkv_trie.is_some() {
                self.encode_rwkv_trie(chunk.as_bytes(), &mut out);
            } else {
                self.encode_plain_chunk(chunk, &mut out);
            }
            rest = &rest[next_special..];
        }
        out
    }

    fn encode_plain_chunk(&self, chunk: &str, out: &mut Vec<u32>) {
        // Exact Qwen2/Qwen3/Llama-3 GPT-2 regex pre-tokenizer:
        // (?i:'s|'t|'re|'ve|'m|'ll|'d)|[^\r\n\p{L}\p{N}]?\p{L}+|\p{N}| ?[^\s\p{L}\p{N}]+[\r\n]*|\s*[\r\n]+|\s+(?!\S)|\s+
        let chars: Vec<(usize, char)> = chunk.char_indices().collect();
        let n = chars.len();
        let mut idx = 0usize;
        while idx < n {
            let start_byte = chars[idx].0;
            let c0 = chars[idx].1;

            // Branch 1: English contractions (?i:'s|'t|'re|'ve|'m|'ll|'d)
            if c0 == '\'' && idx + 1 < n {
                let c1 = chars[idx + 1].1.to_ascii_lowercase();
                if matches!(c1, 's' | 't' | 'm' | 'd') {
                    let end_byte = if idx + 2 < n { chars[idx + 2].0 } else { chunk.len() };
                    self.bpe_word(&chunk.as_bytes()[start_byte..end_byte], out);
                    idx += 2;
                    continue;
                }
                if idx + 2 < n {
                    let c2 = chars[idx + 2].1.to_ascii_lowercase();
                    if matches!((c1, c2), ('r', 'e') | ('v', 'e') | ('l', 'l')) {
                        let end_byte = if idx + 3 < n { chars[idx + 3].0 } else { chunk.len() };
                        self.bpe_word(&chunk.as_bytes()[start_byte..end_byte], out);
                        idx += 3;
                        continue;
                    }
                }
            }

            // Branch 2: [^\r\n\p{L}\p{N}]?\p{L}+
            if c0.is_alphabetic() {
                idx += 1;
                while idx < n && chars[idx].1.is_alphabetic() {
                    idx += 1;
                }
                let end_byte = if idx < n { chars[idx].0 } else { chunk.len() };
                self.bpe_word(&chunk.as_bytes()[start_byte..end_byte], out);
                continue;
            }
            if c0 != '\r'
                && c0 != '\n'
                && !c0.is_numeric()
                && idx + 1 < n
                && chars[idx + 1].1.is_alphabetic()
            {
                idx += 2;
                while idx < n && chars[idx].1.is_alphabetic() {
                    idx += 1;
                }
                let end_byte = if idx < n { chars[idx].0 } else { chunk.len() };
                self.bpe_word(&chunk.as_bytes()[start_byte..end_byte], out);
                continue;
            }

            // Branch 3: \p{N} (single digit, NEVER swallows a leading space!)
            if c0.is_numeric() {
                idx += 1;
                let end_byte = if idx < n { chars[idx].0 } else { chunk.len() };
                self.bpe_word(&chunk.as_bytes()[start_byte..end_byte], out);
                continue;
            }

            // Branch 4: ` ?[^\s\p{L}\p{N}]+[\r\n]*`
            let is_punct = |c: char| !c.is_whitespace() && !c.is_alphabetic() && !c.is_numeric();
            if is_punct(c0) || (c0 == ' ' && idx + 1 < n && is_punct(chars[idx + 1].1)) {
                if c0 == ' ' {
                    idx += 1;
                }
                while idx < n && is_punct(chars[idx].1) {
                    idx += 1;
                }
                while idx < n && matches!(chars[idx].1, '\r' | '\n') {
                    idx += 1;
                }
                let end_byte = if idx < n { chars[idx].0 } else { chunk.len() };
                self.bpe_word(&chunk.as_bytes()[start_byte..end_byte], out);
                continue;
            }

            // Branch 5 & 6 & 7: whitespace (`\s*[\r\n]+`, `\s+(?!\S)`, `\s+`)
            if c0.is_whitespace() {
                let mut ws_end = idx;
                let mut last_nl = None;
                while ws_end < n && chars[ws_end].1.is_whitespace() {
                    if matches!(chars[ws_end].1, '\r' | '\n') {
                        last_nl = Some(ws_end + 1);
                    }
                    ws_end += 1;
                }
                if let Some(nl_end) = last_nl {
                    idx = nl_end;
                } else if ws_end - idx > 1 && ws_end < n {
                    // `\s+(?!\S)`: leave one space to attach to the next token if possible
                    idx = ws_end - 1;
                } else {
                    idx = ws_end;
                }
                let end_byte = if idx < n { chars[idx].0 } else { chunk.len() };
                self.bpe_word(&chunk.as_bytes()[start_byte..end_byte], out);
                continue;
            }

            // Fallback single character
            idx += 1;
            let end_byte = if idx < n { chars[idx].0 } else { chunk.len() };
            self.bpe_word(&chunk.as_bytes()[start_byte..end_byte], out);
        }
    }

    fn bpe_word(&self, word_bytes: &[u8], out: &mut Vec<u32>) {
        if word_bytes.is_empty() {
            return;
        }
        let mut syms: Vec<String> = word_bytes
            .iter()
            .map(|&b| self.byte_to_char[b as usize].to_string())
            .collect();
        while syms.len() >= 2 {
            let mut best_rank = usize::MAX;
            let mut best_idx = None;
            for i in 0..syms.len() - 1 {
                if let Some(&rank) = self.merges.get(&(syms[i].clone(), syms[i + 1].clone()))
                    && rank < best_rank
                {
                    best_rank = rank;
                    best_idx = Some(i);
                }
            }
            let Some(idx) = best_idx else {
                break;
            };
            let merged = format!("{}{}", syms[idx], syms[idx + 1]);
            syms[idx] = merged;
            syms.remove(idx + 1);
        }
        for s in syms {
            if let Some(&id) = self.vocab.get(&s) {
                out.push(id);
            }
        }
    }

    pub fn decode_token(&self, id: u32) -> String {
        let Some(piece) = self.id_to_piece.get(id as usize) else {
            return String::new();
        };
        if self.special_tokens.iter().any(|(_, sid)| *sid == id) {
            return String::new();
        }
        let mut bytes = Vec::with_capacity(piece.len());
        for ch in piece.chars() {
            if let Some(&b) = self.char_to_byte.get(&ch) {
                bytes.push(b);
            } else {
                let mut tmp = [0u8; 4];
                bytes.extend_from_slice(ch.encode_utf8(&mut tmp).as_bytes());
            }
        }
        String::from_utf8_lossy(&bytes).into_owned()
    }

    pub fn decode(&self, ids: &[u32]) -> String {
        let mut bytes = Vec::new();
        for &id in ids {
            if self.special_tokens.iter().any(|(_, sid)| *sid == id) {
                continue;
            }
            if let Some(piece) = self.id_to_piece.get(id as usize) {
                for ch in piece.chars() {
                    if let Some(&b) = self.char_to_byte.get(&ch) {
                        bytes.push(b);
                    } else {
                        let mut tmp = [0u8; 4];
                        bytes.extend_from_slice(ch.encode_utf8(&mut tmp).as_bytes());
                    }
                }
            }
        }
        String::from_utf8_lossy(&bytes).into_owned()
    }
}
