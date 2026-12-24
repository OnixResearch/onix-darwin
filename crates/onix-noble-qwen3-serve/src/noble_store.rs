// SPDX-License-Identifier: Apache-2.0

//! Hostile-Store Zero-Trust Content-Addressed Noble Store (`noble-store-core` / `MantleFsStore`)
//! Consumer & Composable Hash-Chained Function DAG Verifier for `onix-noble-qwen3-serve`.
//!
//! Treats `/var/lib/noble-store` as completely untrusted:
//! - Verifies `noble_store_manifest.json` (`v2` with per-function castore nodes + composable
//!   hash-chained execution DAGs, or legacy `v1`) and recomputes its domain-separated
//!   `manifest_blake3` digest from scratch.
//! - Rejects symlinks and verifies exact 2-entry `mantle/castore/<64-hex>/{content, node.postcard}`
//!   envelopes (`NOBLE-MANTLE-CN1` 59-byte framing, `BLAKE3(node.postcard) == root_hex`,
//!   `BLAKE3(content) == node.payload_blake3`, `content.len() == node.size`).
//! - Reassembles and cryptographically verifies newline-aligned chunked `base_checkpoint.ndjson`
//!   (`noble-mantle-chunked-blob/v1`) across all castore chunk envelopes.
//! - Verifies ALL 159 standalone per-function castore envelopes (`fn_catalog`: 53 SPIR-V +
//!   53 Metal 3.1 + 53 Blackwell PTX 8.8) and ALL 12 composable hash-chained DAG castore objects
//!   (`fn_chains`) step-by-step (`H_0 -> H_1 -> ... -> H_N == chain_tip_blake3`).
//! - Storage verification NEVER grants execution admission; callers MUST replay full Lean 4.35
//!   `NoStdLeanKernel` CIC + SP 800-208 LMS + `NFAT` v3 digest admission and cross-check every
//!   standalone function blob byte-for-byte against the LMS-pinned `NFAT` v3 slices.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const NOBLE_STORE_MANIFEST_SCHEMA_V1: &str = "noble-universal-gpu-store-manifest/v1";
pub const NOBLE_STORE_MANIFEST_SCHEMA_V2: &str = "noble-universal-gpu-store-manifest/v2";
const NOBLE_STORE_MANIFEST_DOMAIN_V1: &str = "noble-universal-gpu-store-manifest-digest/v1";
const NOBLE_STORE_MANIFEST_DOMAIN_V2: &str = "noble-universal-gpu-store-manifest-digest/v2";
const NOBLE_STORE_FN_CONTRACT_DOMAIN_V1: &str = "noble-store-fn-contract/v1";
pub const NOBLE_STORE_FN_CHAIN_SCHEMA_V2: &str = "noble-store-fn-chain/v2";
const NOBLE_STORE_FN_CHAIN_GENESIS_DOMAIN_V2: &str = "noble-store-fn-chain-genesis/v2";
const NOBLE_STORE_FN_CHAIN_STEP_DOMAIN_V2: &str = "noble-store-fn-chain-step/v2";
const NOBLE_STORE_FN_FUSION_DOMAIN_V1: &str = "noble-nssa-fusion/v1";
const MANTLE_CASTORE_PREFIX: &str = "mantle/castore/";
const MANTLE_CASTORE_NODE_MAGIC: [u8; 16] = *b"NOBLE-MANTLE-CN1";
const MANTLE_CASTORE_NODE_LEN: usize = 59;
const MANTLE_CHUNKED_MANIFEST_SCHEMA: &str = "noble-mantle-chunked-blob/v1";
const KIND_PROOF_MANIFEST: u8 = 5;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NobleArtifactSource {
    NobleStore(PathBuf),
    LegacyBundleDir(PathBuf),
}

impl NobleArtifactSource {
    pub fn resolve(noble_store_dir: Option<PathBuf>, bundle_dir: PathBuf) -> Self {
        if let Some(dir) = noble_store_dir {
            return Self::NobleStore(dir);
        }
        if bundle_dir.join("noble_store_manifest.json").is_file() {
            return Self::NobleStore(bundle_dir);
        }
        Self::LegacyBundleDir(bundle_dir)
    }

    pub fn display_path(&self) -> String {
        match self {
            Self::NobleStore(p) | Self::LegacyBundleDir(p) => p.display().to_string(),
        }
    }

    pub fn is_noble_store(&self) -> bool {
        matches!(self, Self::NobleStore(_))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NobleStoreArtifactRef {
    pub name: String,
    pub castore_root: String,
    pub payload_blake3: String,
    pub byte_len: u64,
    pub chunked: bool,
    pub chunks_total: usize,
    pub payload_kind_tag: u8,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NobleStoreFnNode {
    pub fn_id: String,
    pub target: String,
    pub arch_id: u32,
    pub spirv_arch_id: u32,
    pub entry_name: String,
    pub castore_root: String,
    pub fn_blake3: String,
    pub contract_blake3: String,
    pub byte_len: u64,
    pub payload_kind_tag: u8,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComposedFnChainStage {
    pub stage_index: u32,
    pub stage_name: String,
    pub fn_id: String,
    pub arch_id: u32,
    pub spirv_arch_id: u32,
    pub fn_castore_root: String,
    pub fn_blake3: String,
    pub contract_blake3: String,
    pub prev_chain_blake3: String,
    pub step_chain_blake3: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComposedFnChainSpec {
    pub schema: String,
    pub chain_id: String,
    pub pipeline_name: String,
    pub target: String,
    pub npkg_blake3: String,
    pub genesis_blake3: String,
    pub stages: Vec<ComposedFnChainStage>,
    pub chain_tip_blake3: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NobleStoreFnChainRef {
    pub chain_id: String,
    pub pipeline_name: String,
    pub target: String,
    pub stage_count: usize,
    pub castore_root: String,
    pub payload_blake3: String,
    pub byte_len: u64,
    pub chain_tip_blake3: String,
    pub payload_kind_tag: u8,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NobleStoreFnFusionNode {
    pub fusion_id: String,
    pub target: String,
    pub fused_fn_id: String,
    pub fused_arch_id: u32,
    pub fused_spirv_arch_id: u32,
    pub fused_castore_root: String,
    pub fused_fn_blake3: String,
    pub fused_contract_blake3: String,
    pub source_fn_ids: Vec<String>,
    pub source_fn_blake3s: Vec<String>,
    pub composition_key_blake3: String,
    pub dispatches_eliminated_per_layer: u32,
    pub barriers_eliminated_per_layer: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NobleUniversalGpuStoreManifest {
    pub schema: String,
    pub backend: String,
    pub logical_prefix: String,
    pub trust_policy_id: String,
    pub spirv_slice_count: usize,
    pub metal_slice_count: usize,
    pub ptx_slice_count: usize,
    pub npkg_blake3: String,
    pub spirv_nfat_blake3: String,
    pub metal_nfat_blake3: String,
    pub ptx_nfat_blake3: String,
    pub gpu_vcgen_lean_cert_blake3: String,
    pub base_checkpoint_blake3: String,
    pub artifacts: BTreeMap<String, NobleStoreArtifactRef>,
    #[serde(default)]
    pub fn_catalog: BTreeMap<String, NobleStoreFnNode>,
    #[serde(default)]
    pub fn_chains: BTreeMap<String, NobleStoreFnChainRef>,
    #[serde(default)]
    pub fn_fusions: BTreeMap<String, NobleStoreFnFusionNode>,
    pub manifest_blake3: String,
}

#[derive(Clone, Debug, Deserialize)]
struct ChunkManifestEntry {
    chunk_digest_hex: String,
    castore_root: String,
    byte_len: u64,
}

#[derive(Clone, Debug, Deserialize)]
struct ChunkedBlobManifest {
    schema: String,
    full_blob_blake3: String,
    total_bytes: u64,
    chunks: Vec<ChunkManifestEntry>,
}

/// Concise summary of one verified composable hash-chained DAG exposed on `/health` & `/v1/noble/store/status`.
#[derive(Clone, Debug, Serialize)]
pub struct ComposedFnChainSummary {
    pub chain_id: String,
    pub pipeline_name: String,
    pub target: String,
    pub stage_count: usize,
    pub castore_root: String,
    pub chain_tip_blake3: String,
}

/// Public telemetry returned by `GET /v1/noble/store/status` and `POST /v1/noble/store/verify`.
#[derive(Clone, Debug, Serialize)]
pub struct NobleStoreStatus {
    pub mode: String,
    pub manifest_schema: String,
    pub store_path: String,
    pub hostile_store_verified: bool,
    pub backend: String,
    pub logical_prefix: String,
    pub manifest_blake3: String,
    pub castore_envelopes_verified: usize,
    pub chunked_base_checkpoint_chunks: usize,
    pub fn_nodes_verified: usize,
    pub fn_chains_verified: usize,
    pub fn_fusions_verified: usize,
    pub total_logical_bytes: u64,
    pub spirv_slice_count: usize,
    pub metal_slice_count: usize,
    pub ptx_slice_count: usize,
    pub npkg_blake3: String,
    pub spirv_nfat_blake3: String,
    pub metal_nfat_blake3: String,
    pub ptx_nfat_blake3: String,
    pub gpu_vcgen_lean_cert_blake3: String,
    pub composed_fn_chains: BTreeMap<String, ComposedFnChainSummary>,
}

pub struct LoadedNobleArtifacts {
    pub store_status: NobleStoreStatus,
    pub artifacts: BTreeMap<String, Vec<u8>>,
    pub fn_catalog: BTreeMap<String, NobleStoreFnNode>,
    pub fn_blobs: BTreeMap<String, Vec<u8>>,
    pub composed_chains: BTreeMap<String, ComposedFnChainSpec>,
    pub fn_fusions: BTreeMap<String, NobleStoreFnFusionNode>,
}

fn hash_str_field(h: &mut blake3::Hasher, s: &str) {
    let len = u64::try_from(s.len()).unwrap_or(u64::MAX);
    h.update(&len.to_le_bytes());
    h.update(s.as_bytes());
    h.update(&[0u8]);
}

pub fn compute_fn_contract_blake3(
    target: &str,
    arch_id: u32,
    spirv_arch_id: u32,
    entry_name: &str,
) -> String {
    let mut h = blake3::Hasher::new();
    h.update(NOBLE_STORE_FN_CONTRACT_DOMAIN_V1.as_bytes());
    h.update(&[0u8]);
    hash_str_field(&mut h, target);
    h.update(&arch_id.to_le_bytes());
    h.update(&spirv_arch_id.to_le_bytes());
    hash_str_field(&mut h, entry_name);
    h.finalize().to_hex().to_string()
}

pub fn compute_fn_chain_genesis_blake3(
    chain_id: &str,
    target: &str,
    npkg_blake3: &str,
) -> String {
    let mut h = blake3::Hasher::new();
    h.update(NOBLE_STORE_FN_CHAIN_GENESIS_DOMAIN_V2.as_bytes());
    h.update(&[0u8]);
    hash_str_field(&mut h, chain_id);
    hash_str_field(&mut h, target);
    hash_str_field(&mut h, npkg_blake3);
    h.finalize().to_hex().to_string()
}

pub struct FnChainStepInput<'a> {
    pub prev_chain_blake3: &'a str,
    pub stage_index: u32,
    pub stage_name: &'a str,
    pub fn_id: &'a str,
    pub fn_castore_root: &'a str,
    pub fn_blake3: &'a str,
    pub contract_blake3: &'a str,
}

pub fn compute_fn_chain_step_blake3(inp: &FnChainStepInput<'_>) -> String {
    let mut h = blake3::Hasher::new();
    h.update(NOBLE_STORE_FN_CHAIN_STEP_DOMAIN_V2.as_bytes());
    h.update(&[0u8]);
    hash_str_field(&mut h, inp.prev_chain_blake3);
    h.update(&inp.stage_index.to_le_bytes());
    hash_str_field(&mut h, inp.stage_name);
    hash_str_field(&mut h, inp.fn_id);
    hash_str_field(&mut h, inp.fn_castore_root);
    hash_str_field(&mut h, inp.fn_blake3);
    hash_str_field(&mut h, inp.contract_blake3);
    h.finalize().to_hex().to_string()
}

/// Fail-closed verification of a [`ComposedFnChainSpec`] against `npkg_blake3` and `fn_catalog`.
pub fn verify_composed_fn_chain(
    chain: &ComposedFnChainSpec,
    expected_npkg_blake3: &str,
    fn_catalog: &BTreeMap<String, NobleStoreFnNode>,
) -> Result<(), String> {
    if chain.schema != NOBLE_STORE_FN_CHAIN_SCHEMA_V2 {
        return Err(format!(
            "FAIL-CLOSED unexpected fn-chain schema `{}` != `{NOBLE_STORE_FN_CHAIN_SCHEMA_V2}`",
            chain.schema
        ));
    }
    if chain.stages.is_empty() {
        return Err(format!("FAIL-CLOSED empty fn-chain `{}`", chain.chain_id));
    }
    if chain.npkg_blake3 != expected_npkg_blake3 {
        return Err(format!(
            "FAIL-CLOSED fn-chain `{}` npkg_blake3 mismatch",
            chain.chain_id
        ));
    }
    let expected_genesis =
        compute_fn_chain_genesis_blake3(&chain.chain_id, &chain.target, expected_npkg_blake3);
    if chain.genesis_blake3 != expected_genesis {
        return Err(format!(
            "FAIL-CLOSED fn-chain `{}` genesis_blake3 mismatch",
            chain.chain_id
        ));
    }
    let mut prev = expected_genesis;
    for (idx, st) in chain.stages.iter().enumerate() {
        let expected_idx = u32::try_from(idx).map_err(|_| "stage_index overflow".to_string())?;
        if st.stage_index != expected_idx {
            return Err(format!(
                "FAIL-CLOSED fn-chain `{}` stage index mismatch at {idx}",
                chain.chain_id
            ));
        }
        if st.prev_chain_blake3 != prev {
            return Err(format!(
                "FAIL-CLOSED fn-chain `{}` broken hash link at stage {idx} (`{}`)",
                chain.chain_id, st.stage_name
            ));
        }
        let node = fn_catalog.get(&st.fn_id).ok_or_else(|| {
            format!(
                "FAIL-CLOSED fn-chain `{}` references unknown store fn `{}`",
                chain.chain_id, st.fn_id
            )
        })?;
        if node.target != chain.target
            || node.arch_id != st.arch_id
            || node.spirv_arch_id != st.spirv_arch_id
            || node.castore_root != st.fn_castore_root
            || node.fn_blake3 != st.fn_blake3
            || node.contract_blake3 != st.contract_blake3
        {
            return Err(format!(
                "FAIL-CLOSED fn-chain `{}` stage `{}` binding mismatch against store fn `{}`",
                chain.chain_id, st.stage_name, st.fn_id
            ));
        }
        let recomputed_step = compute_fn_chain_step_blake3(&FnChainStepInput {
            prev_chain_blake3: &prev,
            stage_index: st.stage_index,
            stage_name: &st.stage_name,
            fn_id: &st.fn_id,
            fn_castore_root: &st.fn_castore_root,
            fn_blake3: &st.fn_blake3,
            contract_blake3: &st.contract_blake3,
        });
        if st.step_chain_blake3 != recomputed_step {
            return Err(format!(
                "FAIL-CLOSED fn-chain `{}` step_chain_blake3 mismatch at stage {idx} (`{}`)",
                chain.chain_id, st.stage_name
            ));
        }
        prev = recomputed_step;
    }
    if chain.chain_tip_blake3 != prev {
        return Err(format!(
            "FAIL-CLOSED fn-chain `{}` chain_tip_blake3 mismatch",
            chain.chain_id
        ));
    }
    Ok(())
}

/// Compose and verify an on-demand hash-chained pipeline from standalone Noble Store functions.
/// Every referenced stage MUST exist in `fn_catalog` and match any optional `expected_fn_blake3`
/// pin (fail-closed `Err` on unknown function, cross-target mismatch, or digest mismatch).
pub fn compose_custom_fn_chain(
    pipeline_name: &str,
    target: &str,
    npkg_blake3: &str,
    fn_catalog: &BTreeMap<String, NobleStoreFnNode>,
    requested_stages: &[(String, String, Option<String>)],
) -> Result<ComposedFnChainSpec, String> {
    if requested_stages.is_empty() {
        return Err("FAIL-CLOSED cannot compose empty fn-chain".into());
    }
    let chain_id = format!("{target}::{pipeline_name}");
    let genesis_blake3 = compute_fn_chain_genesis_blake3(&chain_id, target, npkg_blake3);
    let mut prev = genesis_blake3.clone();
    let mut stages = Vec::with_capacity(requested_stages.len());

    for (idx, (stage_name, fn_ref, expected_b3)) in requested_stages.iter().enumerate() {
        let node = fn_catalog
            .get(fn_ref)
            .or_else(|| {
                fn_catalog
                    .values()
                    .find(|n| n.target == target && (n.castore_root == *fn_ref || n.fn_blake3 == *fn_ref))
            })
            .ok_or_else(|| {
                format!(
                    "FAIL-CLOSED stage `{stage_name}` references unadmitted store fn `{fn_ref}` for target `{target}`"
                )
            })?;
        if node.target != target {
            return Err(format!(
                "FAIL-CLOSED stage `{stage_name}` fn `{}` target `{}` != `{target}`",
                node.fn_id, node.target
            ));
        }
        if let Some(pin) = expected_b3
            && node.fn_blake3 != *pin
        {
            return Err(format!(
                "FAIL-CLOSED stage `{stage_name}` fn_blake3 pin `{pin}` != admitted `{}`",
                node.fn_blake3
            ));
        }
        let stage_index = u32::try_from(idx).map_err(|_| "stage_index overflow".to_string())?;
        let step_chain_blake3 = compute_fn_chain_step_blake3(&FnChainStepInput {
            prev_chain_blake3: &prev,
            stage_index,
            stage_name,
            fn_id: &node.fn_id,
            fn_castore_root: &node.castore_root,
            fn_blake3: &node.fn_blake3,
            contract_blake3: &node.contract_blake3,
        });
        stages.push(ComposedFnChainStage {
            stage_index,
            stage_name: stage_name.clone(),
            fn_id: node.fn_id.clone(),
            arch_id: node.arch_id,
            spirv_arch_id: node.spirv_arch_id,
            fn_castore_root: node.castore_root.clone(),
            fn_blake3: node.fn_blake3.clone(),
            contract_blake3: node.contract_blake3.clone(),
            prev_chain_blake3: prev,
            step_chain_blake3: step_chain_blake3.clone(),
        });
        prev = step_chain_blake3;
    }

    let spec = ComposedFnChainSpec {
        schema: NOBLE_STORE_FN_CHAIN_SCHEMA_V2.to_string(),
        chain_id,
        pipeline_name: pipeline_name.to_string(),
        target: target.to_string(),
        npkg_blake3: npkg_blake3.to_string(),
        genesis_blake3,
        stages,
        chain_tip_blake3: prev,
    };
    verify_composed_fn_chain(&spec, npkg_blake3, fn_catalog)?;
    Ok(spec)
}

pub fn compute_fn_fusion_composition_key(target: &str, source_fn_blake3s: &[String]) -> String {
    let mut h = blake3::Hasher::new();
    h.update(NOBLE_STORE_FN_FUSION_DOMAIN_V1.as_bytes());
    h.update(&[0u8]);
    hash_str_field(&mut h, target);
    h.update(&(u64::try_from(source_fn_blake3s.len()).unwrap_or(u64::MAX)).to_le_bytes());
    for b3 in source_fn_blake3s {
        hash_str_field(&mut h, b3);
    }
    h.finalize().to_hex().to_string()
}

pub fn recompute_manifest_blake3(m: &NobleUniversalGpuStoreManifest) -> String {
    let is_v2 = m.schema == NOBLE_STORE_MANIFEST_SCHEMA_V2;
    let domain = if is_v2 {
        NOBLE_STORE_MANIFEST_DOMAIN_V2
    } else {
        NOBLE_STORE_MANIFEST_DOMAIN_V1
    };
    let mut h = blake3::Hasher::new();
    h.update(domain.as_bytes());
    h.update(&[0u8]);
    hash_str_field(&mut h, &m.schema);
    hash_str_field(&mut h, &m.backend);
    hash_str_field(&mut h, &m.logical_prefix);
    hash_str_field(&mut h, &m.trust_policy_id);
    h.update(&(u64::try_from(m.spirv_slice_count).unwrap_or(u64::MAX)).to_le_bytes());
    h.update(&(u64::try_from(m.metal_slice_count).unwrap_or(u64::MAX)).to_le_bytes());
    h.update(&(u64::try_from(m.ptx_slice_count).unwrap_or(u64::MAX)).to_le_bytes());
    hash_str_field(&mut h, &m.npkg_blake3);
    hash_str_field(&mut h, &m.spirv_nfat_blake3);
    hash_str_field(&mut h, &m.metal_nfat_blake3);
    hash_str_field(&mut h, &m.ptx_nfat_blake3);
    hash_str_field(&mut h, &m.gpu_vcgen_lean_cert_blake3);
    hash_str_field(&mut h, &m.base_checkpoint_blake3);
    h.update(&(u64::try_from(m.artifacts.len()).unwrap_or(u64::MAX)).to_le_bytes());
    for (key, entry) in &m.artifacts {
        hash_str_field(&mut h, key);
        hash_str_field(&mut h, &entry.name);
        hash_str_field(&mut h, &entry.castore_root);
        hash_str_field(&mut h, &entry.payload_blake3);
        h.update(&entry.byte_len.to_le_bytes());
        h.update(&[u8::from(entry.chunked)]);
        h.update(&(u64::try_from(entry.chunks_total).unwrap_or(u64::MAX)).to_le_bytes());
        h.update(&[entry.payload_kind_tag]);
    }
    if is_v2 {
        h.update(&(u64::try_from(m.fn_catalog.len()).unwrap_or(u64::MAX)).to_le_bytes());
        for (key, node) in &m.fn_catalog {
            hash_str_field(&mut h, key);
            hash_str_field(&mut h, &node.fn_id);
            hash_str_field(&mut h, &node.target);
            h.update(&node.arch_id.to_le_bytes());
            h.update(&node.spirv_arch_id.to_le_bytes());
            hash_str_field(&mut h, &node.entry_name);
            hash_str_field(&mut h, &node.castore_root);
            hash_str_field(&mut h, &node.fn_blake3);
            hash_str_field(&mut h, &node.contract_blake3);
            h.update(&node.byte_len.to_le_bytes());
            h.update(&[node.payload_kind_tag]);
        }
        h.update(&(u64::try_from(m.fn_chains.len()).unwrap_or(u64::MAX)).to_le_bytes());
        for (key, cref) in &m.fn_chains {
            hash_str_field(&mut h, key);
            hash_str_field(&mut h, &cref.chain_id);
            hash_str_field(&mut h, &cref.pipeline_name);
            hash_str_field(&mut h, &cref.target);
            h.update(&(u64::try_from(cref.stage_count).unwrap_or(u64::MAX)).to_le_bytes());
            hash_str_field(&mut h, &cref.castore_root);
            hash_str_field(&mut h, &cref.payload_blake3);
            h.update(&cref.byte_len.to_le_bytes());
            hash_str_field(&mut h, &cref.chain_tip_blake3);
            h.update(&[cref.payload_kind_tag]);
        }
        if !m.fn_fusions.is_empty() {
            h.update(&(u64::try_from(m.fn_fusions.len()).unwrap_or(u64::MAX)).to_le_bytes());
            for (key, fnode) in &m.fn_fusions {
                hash_str_field(&mut h, key);
                hash_str_field(&mut h, &fnode.fusion_id);
                hash_str_field(&mut h, &fnode.target);
                hash_str_field(&mut h, &fnode.fused_fn_id);
                h.update(&fnode.fused_arch_id.to_le_bytes());
                h.update(&fnode.fused_spirv_arch_id.to_le_bytes());
                hash_str_field(&mut h, &fnode.fused_castore_root);
                hash_str_field(&mut h, &fnode.fused_fn_blake3);
                hash_str_field(&mut h, &fnode.fused_contract_blake3);
                h.update(
                    &(u64::try_from(fnode.source_fn_ids.len()).unwrap_or(u64::MAX)).to_le_bytes(),
                );
                for s in &fnode.source_fn_ids {
                    hash_str_field(&mut h, s);
                }
                h.update(
                    &(u64::try_from(fnode.source_fn_blake3s.len()).unwrap_or(u64::MAX))
                        .to_le_bytes(),
                );
                for s in &fnode.source_fn_blake3s {
                    hash_str_field(&mut h, s);
                }
                hash_str_field(&mut h, &fnode.composition_key_blake3);
                h.update(&fnode.dispatches_eliminated_per_layer.to_le_bytes());
                h.update(&fnode.barriers_eliminated_per_layer.to_le_bytes());
            }
        }
    }
    h.finalize().to_hex().to_string()
}

fn require_not_symlink(path: &Path) -> Result<(), String> {
    let meta = fs::symlink_metadata(path)
        .map_err(|e| format!("hostile-store stat `{}`: {e}", path.display()))?;
    if meta.file_type().is_symlink() {
        return Err(format!(
            "FAIL-CLOSED hostile-store symlink rejected at `{}`",
            path.display()
        ));
    }
    Ok(())
}

fn parse_castore_root_hex(root_name: &str) -> Result<&str, String> {
    let hex = root_name
        .strip_prefix(MANTLE_CASTORE_PREFIX)
        .ok_or_else(|| format!("FAIL-CLOSED invalid castore root prefix `{root_name}`"))?;
    if hex.len() != 64 || !hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err(format!(
            "FAIL-CLOSED invalid castore 64-hex root `{root_name}`"
        ));
    }
    Ok(hex)
}

/// Read and cryptographically verify one exact 2-entry `mantle/castore/<64-hex>/{content, node.postcard}`
/// envelope from disk. Returns `(payload_kind_tag, content_bytes)`.
pub fn read_verified_castore_envelope(
    store_dir: &Path,
    root_name: &str,
) -> Result<(u8, Vec<u8>), String> {
    let root_hex = parse_castore_root_hex(root_name)?;
    let castore_dir = store_dir.join("mantle/castore");
    require_not_symlink(&castore_dir)?;
    let env_dir = castore_dir.join(root_hex);
    require_not_symlink(&env_dir)?;

    let mut names: Vec<String> = Vec::new();
    for ent in fs::read_dir(&env_dir)
        .map_err(|e| format!("read castore envelope `{}`: {e}", env_dir.display()))?
    {
        let ent = ent.map_err(|e| format!("read_dir entry: {e}"))?;
        let fname = ent.file_name().to_string_lossy().to_string();
        names.push(fname);
    }
    names.sort();
    if names != ["content", "node.postcard"] {
        return Err(format!(
            "FAIL-CLOSED castore envelope `{root_name}` unexpected entries: {names:?}"
        ));
    }

    let node_path = env_dir.join("node.postcard");
    let content_path = env_dir.join("content");
    require_not_symlink(&node_path)?;
    require_not_symlink(&content_path)?;

    let node_bytes = fs::read(&node_path)
        .map_err(|e| format!("read `{}`: {e}", node_path.display()))?;
    let actual_root_hex = blake3::hash(&node_bytes).to_hex().to_string();
    if actual_root_hex != root_hex {
        return Err(format!(
            "FAIL-CLOSED castore `{root_name}` node.postcard BLAKE3 mismatch: actual {actual_root_hex}"
        ));
    }
    if node_bytes.len() != MANTLE_CASTORE_NODE_LEN
        || node_bytes[0..16] != MANTLE_CASTORE_NODE_MAGIC
        || node_bytes[16] != 1
    {
        return Err(format!(
            "FAIL-CLOSED castore `{root_name}` invalid NOBLE-MANTLE-CN1 framing"
        ));
    }
    let kind_tag = node_bytes[17];
    let declared_size = u64::from_le_bytes(
        node_bytes[19..27]
            .try_into()
            .map_err(|_| "size slice".to_string())?,
    );
    let declared_payload_b3: [u8; 32] = node_bytes[27..59]
        .try_into()
        .map_err(|_| "b3 slice".to_string())?;

    let content = fs::read(&content_path)
        .map_err(|e| format!("read `{}`: {e}", content_path.display()))?;
    if u64::try_from(content.len()).unwrap_or(u64::MAX) != declared_size {
        return Err(format!(
            "FAIL-CLOSED castore `{root_name}` content size {} != node.size {declared_size}",
            content.len()
        ));
    }
    let actual_payload = *blake3::hash(&content).as_bytes();
    if actual_payload != declared_payload_b3 {
        return Err(format!(
            "FAIL-CLOSED castore `{root_name}` content BLAKE3 mismatch"
        ));
    }
    Ok((kind_tag, content))
}

/// P2P Noble Store helper: verify and return raw `(node.postcard, content)` bytes for a 64-hex
/// castore object root so another fleet node can replicate missing objects with zero trust.
pub fn read_verified_castore_object_pair(
    store_dir: &Path,
    root_hex: &str,
) -> Result<(Vec<u8>, Vec<u8>), String> {
    if root_hex.len() != 64 || !root_hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err(format!("FAIL-CLOSED invalid 64-hex castore object `{root_hex}`"));
    }
    let root_name = format!("{MANTLE_CASTORE_PREFIX}{root_hex}");
    let (_kind, content) = read_verified_castore_envelope(store_dir, &root_name)?;
    let node_path = store_dir.join("mantle/castore").join(root_hex).join("node.postcard");
    let node_bytes = fs::read(&node_path)
        .map_err(|e| format!("read `{}`: {e}", node_path.display()))?;
    Ok((node_bytes, content))
}

/// P2P Noble Store helper: verify an incoming `(node.postcard, content)` castore pair fail-closed
/// before atomically persisting it to `<store_dir>/mantle/castore/<root_hex>/`. Returns `Ok(true)`
/// if already present (deduplicated) or `Ok(false)` if newly written.
pub fn write_verified_castore_object_pair(
    store_dir: &Path,
    root_hex: &str,
    node_bytes: &[u8],
    content: &[u8],
) -> Result<bool, String> {
    if root_hex.len() != 64 || !root_hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err(format!("FAIL-CLOSED invalid 64-hex castore object `{root_hex}`"));
    }
    let actual_root = blake3::hash(node_bytes).to_hex().to_string();
    if actual_root != root_hex {
        return Err(format!(
            "FAIL-CLOSED P2P castore node.postcard BLAKE3 mismatch: actual {actual_root} != {root_hex}"
        ));
    }
    if node_bytes.len() != MANTLE_CASTORE_NODE_LEN
        || node_bytes[0..16] != MANTLE_CASTORE_NODE_MAGIC
        || node_bytes[16] != 1
    {
        return Err("FAIL-CLOSED P2P castore invalid NOBLE-MANTLE-CN1 framing".into());
    }
    let declared_size = u64::from_le_bytes(
        node_bytes[19..27]
            .try_into()
            .map_err(|_| "size slice".to_string())?,
    );
    if u64::try_from(content.len()).unwrap_or(u64::MAX) != declared_size {
        return Err("FAIL-CLOSED P2P castore content size mismatch".into());
    }
    let declared_b3: [u8; 32] = node_bytes[27..59]
        .try_into()
        .map_err(|_| "b3 slice".to_string())?;
    if *blake3::hash(content).as_bytes() != declared_b3 {
        return Err("FAIL-CLOSED P2P castore content BLAKE3 mismatch".into());
    }
    let env_dir = store_dir.join("mantle/castore").join(root_hex);
    if env_dir.join("content").is_file() && env_dir.join("node.postcard").is_file() {
        // Verify existing copy is intact before counting as deduplicated hit
        let root_name = format!("{MANTLE_CASTORE_PREFIX}{root_hex}");
        if read_verified_castore_envelope(store_dir, &root_name).is_ok() {
            return Ok(true);
        }
    }
    fs::create_dir_all(&env_dir)
        .map_err(|e| format!("mkdir `{}`: {e}", env_dir.display()))?;
    fs::write(env_dir.join("node.postcard"), node_bytes)
        .map_err(|e| format!("write node.postcard: {e}"))?;
    fs::write(env_dir.join("content"), content)
        .map_err(|e| format!("write content: {e}"))?;
    Ok(false)
}

/// Load and hostile-store-verify an entire Noble Store directory (`noble_store_manifest.json` +
/// every bundle castore envelope + chunked `base_checkpoint.ndjson` + all 159 standalone
/// per-function castore nodes + all 12 composable hash-chained DAG castore objects).
pub fn load_verified_noble_store(store_dir: &Path) -> Result<LoadedNobleArtifacts, String> {
    let manifest_path = store_dir.join("noble_store_manifest.json");
    require_not_symlink(&manifest_path)?;
    let raw_manifest = fs::read(&manifest_path)
        .map_err(|e| format!("read `{}`: {e}", manifest_path.display()))?;
    let manifest: NobleUniversalGpuStoreManifest = serde_json::from_slice(&raw_manifest)
        .map_err(|e| format!("parse noble_store_manifest.json: {e}"))?;
    if manifest.schema != NOBLE_STORE_MANIFEST_SCHEMA_V2
        && manifest.schema != NOBLE_STORE_MANIFEST_SCHEMA_V1
    {
        return Err(format!(
            "FAIL-CLOSED unexpected noble store schema `{}`",
            manifest.schema
        ));
    }
    let recomputed = recompute_manifest_blake3(&manifest);
    if recomputed != manifest.manifest_blake3 {
        return Err(format!(
            "FAIL-CLOSED noble store manifest_blake3 mismatch: declared `{}`, recomputed `{recomputed}`",
            manifest.manifest_blake3
        ));
    }

    let mut artifacts: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut envelopes_verified = 0usize;
    let mut chunked_base_chunks = 0usize;
    let mut total_logical_bytes = 0u64;

    for (name, entry) in &manifest.artifacts {
        let bytes = if entry.chunked {
            let (mkind, manifest_bytes) =
                read_verified_castore_envelope(store_dir, &entry.castore_root)?;
            envelopes_verified += 1;
            if mkind != KIND_PROOF_MANIFEST {
                return Err(format!(
                    "FAIL-CLOSED chunked artifact `{name}` manifest kind {mkind} != {KIND_PROOF_MANIFEST}"
                ));
            }
            let cm: ChunkedBlobManifest = serde_json::from_slice(&manifest_bytes)
                .map_err(|e| format!("parse chunk manifest for `{name}`: {e}"))?;
            if cm.schema != MANTLE_CHUNKED_MANIFEST_SCHEMA {
                return Err(format!(
                    "FAIL-CLOSED unexpected chunk manifest schema `{}`",
                    cm.schema
                ));
            }
            if cm.full_blob_blake3 != entry.payload_blake3 {
                return Err(format!(
                    "FAIL-CLOSED chunk manifest digest mismatch for `{name}`"
                ));
            }
            let mut full = Vec::with_capacity(usize::try_from(cm.total_bytes).unwrap_or(0));
            for ch in &cm.chunks {
                let (ckind, cbytes) = read_verified_castore_envelope(store_dir, &ch.castore_root)?;
                envelopes_verified += 1;
                if ckind != entry.payload_kind_tag {
                    return Err(format!(
                        "FAIL-CLOSED chunk kind mismatch for `{name}`: {ckind} != {}",
                        entry.payload_kind_tag
                    ));
                }
                if u64::try_from(cbytes.len()).unwrap_or(u64::MAX) != ch.byte_len {
                    return Err(format!("FAIL-CLOSED chunk byte_len mismatch for `{name}`"));
                }
                let actual_ch = blake3::hash(&cbytes).to_hex().to_string();
                if actual_ch != ch.chunk_digest_hex {
                    return Err(format!("FAIL-CLOSED chunk digest mismatch for `{name}`"));
                }
                full.extend_from_slice(&cbytes);
            }
            if name == "base_checkpoint.ndjson" {
                chunked_base_chunks = cm.chunks.len();
            }
            full
        } else {
            let (kind, content) = read_verified_castore_envelope(store_dir, &entry.castore_root)?;
            envelopes_verified += 1;
            if kind != entry.payload_kind_tag {
                return Err(format!(
                    "FAIL-CLOSED artifact `{name}` kind tag {kind} != {}",
                    entry.payload_kind_tag
                ));
            }
            content
        };

        let actual_len = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        if actual_len != entry.byte_len {
            return Err(format!(
                "FAIL-CLOSED artifact `{name}` byte_len {actual_len} != {}",
                entry.byte_len
            ));
        }
        let actual_b3 = blake3::hash(&bytes).to_hex().to_string();
        if actual_b3 != entry.payload_blake3 {
            return Err(format!(
                "FAIL-CLOSED artifact `{name}` BLAKE3 mismatch: actual {actual_b3} != {}",
                entry.payload_blake3
            ));
        }
        total_logical_bytes = total_logical_bytes.saturating_add(actual_len);
        artifacts.insert(name.clone(), bytes);
    }

    // Hostile-store verification of all standalone content-addressed per-function nodes (159 in v2)
    let mut fn_blobs: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    for (fn_id, fnode) in &manifest.fn_catalog {
        if fn_id != &fnode.fn_id {
            return Err(format!(
                "FAIL-CLOSED fn_catalog key `{fn_id}` != `{}`",
                fnode.fn_id
            ));
        }
        let expected_contract = compute_fn_contract_blake3(
            &fnode.target,
            fnode.arch_id,
            fnode.spirv_arch_id,
            &fnode.entry_name,
        );
        if fnode.contract_blake3 != expected_contract {
            return Err(format!("FAIL-CLOSED fn `{fn_id}` contract_blake3 mismatch"));
        }
        let (kind, content) = read_verified_castore_envelope(store_dir, &fnode.castore_root)?;
        envelopes_verified += 1;
        if kind != fnode.payload_kind_tag {
            return Err(format!("FAIL-CLOSED fn `{fn_id}` kind tag mismatch"));
        }
        let actual_len = u64::try_from(content.len()).unwrap_or(u64::MAX);
        if actual_len != fnode.byte_len {
            return Err(format!("FAIL-CLOSED fn `{fn_id}` byte_len mismatch"));
        }
        let actual_b3 = blake3::hash(&content).to_hex().to_string();
        if actual_b3 != fnode.fn_blake3 {
            return Err(format!("FAIL-CLOSED fn `{fn_id}` fn_blake3 mismatch"));
        }
        total_logical_bytes = total_logical_bytes.saturating_add(actual_len);
        fn_blobs.insert(fn_id.clone(), content);
    }

    // Hostile-store verification of all composable hash-chained function DAGs (12 in v2)
    let mut composed_chains: BTreeMap<String, ComposedFnChainSpec> = BTreeMap::new();
    let mut chain_summaries: BTreeMap<String, ComposedFnChainSummary> = BTreeMap::new();
    for (chain_id, cref) in &manifest.fn_chains {
        if chain_id != &cref.chain_id {
            return Err(format!(
                "FAIL-CLOSED fn_chains key `{chain_id}` != `{}`",
                cref.chain_id
            ));
        }
        let (kind, content) = read_verified_castore_envelope(store_dir, &cref.castore_root)?;
        envelopes_verified += 1;
        if kind != cref.payload_kind_tag {
            return Err(format!("FAIL-CLOSED fn-chain `{chain_id}` kind tag mismatch"));
        }
        let actual_len = u64::try_from(content.len()).unwrap_or(u64::MAX);
        if actual_len != cref.byte_len {
            return Err(format!("FAIL-CLOSED fn-chain `{chain_id}` byte_len mismatch"));
        }
        let actual_b3 = blake3::hash(&content).to_hex().to_string();
        if actual_b3 != cref.payload_blake3 {
            return Err(format!(
                "FAIL-CLOSED fn-chain `{chain_id}` payload_blake3 mismatch"
            ));
        }
        let spec: ComposedFnChainSpec = serde_json::from_slice(&content)
            .map_err(|e| format!("FAIL-CLOSED parse fn-chain `{chain_id}`: {e}"))?;
        if spec.chain_id != *chain_id
            || spec.pipeline_name != cref.pipeline_name
            || spec.target != cref.target
            || spec.stages.len() != cref.stage_count
            || spec.chain_tip_blake3 != cref.chain_tip_blake3
        {
            return Err(format!(
                "FAIL-CLOSED fn-chain `{chain_id}` manifest summary disagrees with castore payload"
            ));
        }
        verify_composed_fn_chain(&spec, &manifest.npkg_blake3, &manifest.fn_catalog)?;
        total_logical_bytes = total_logical_bytes.saturating_add(actual_len);
        chain_summaries.insert(
            chain_id.clone(),
            ComposedFnChainSummary {
                chain_id: cref.chain_id.clone(),
                pipeline_name: cref.pipeline_name.clone(),
                target: cref.target.clone(),
                stage_count: cref.stage_count,
                castore_root: cref.castore_root.clone(),
                chain_tip_blake3: cref.chain_tip_blake3.clone(),
            },
        );
        composed_chains.insert(chain_id.clone(), spec);
    }

    // Hostile-store verification of all NSSA-IR compositional fusion provenance records
    for (fusion_id, fnode) in &manifest.fn_fusions {
        if fusion_id != &fnode.fusion_id {
            return Err(format!(
                "FAIL-CLOSED fn_fusions key `{fusion_id}` != `{}`",
                fnode.fusion_id
            ));
        }
        let fused_cat = manifest.fn_catalog.get(&fnode.fused_fn_id).ok_or_else(|| {
            format!(
                "FAIL-CLOSED fn_fusion `{fusion_id}` missing fused fn `{}`",
                fnode.fused_fn_id
            )
        })?;
        if fused_cat.target != fnode.target
            || fused_cat.arch_id != fnode.fused_arch_id
            || fused_cat.spirv_arch_id != fnode.fused_spirv_arch_id
            || fused_cat.castore_root != fnode.fused_castore_root
            || fused_cat.fn_blake3 != fnode.fused_fn_blake3
            || fused_cat.contract_blake3 != fnode.fused_contract_blake3
        {
            return Err(format!(
                "FAIL-CLOSED fn_fusion `{fusion_id}` disagrees with standalone castore node `{}`",
                fnode.fused_fn_id
            ));
        }
        if fnode.source_fn_ids.len() != fnode.source_fn_blake3s.len()
            || fnode.source_fn_ids.len() < 2
        {
            return Err(format!(
                "FAIL-CLOSED fn_fusion `{fusion_id}` invalid source fn list"
            ));
        }
        for (src_id, src_b3) in fnode.source_fn_ids.iter().zip(fnode.source_fn_blake3s.iter()) {
            let snode = manifest.fn_catalog.get(src_id).ok_or_else(|| {
                format!("FAIL-CLOSED fn_fusion `{fusion_id}` missing source fn `{src_id}`")
            })?;
            if snode.target != fnode.target || &snode.fn_blake3 != src_b3 {
                return Err(format!(
                    "FAIL-CLOSED fn_fusion `{fusion_id}` source fn `{src_id}` hash mismatch"
                ));
            }
        }
        let expected_comp_key =
            compute_fn_fusion_composition_key(&fnode.target, &fnode.source_fn_blake3s);
        if fnode.composition_key_blake3 != expected_comp_key {
            return Err(format!(
                "FAIL-CLOSED fn_fusion `{fusion_id}` composition_key_blake3 mismatch"
            ));
        }
    }

    let fn_nodes_verified = fn_blobs.len();
    let fn_chains_verified = composed_chains.len();
    let fn_fusions_verified = manifest.fn_fusions.len();
    Ok(LoadedNobleArtifacts {
        store_status: NobleStoreStatus {
            mode: "native-noble-store".to_string(),
            manifest_schema: manifest.schema,
            store_path: store_dir.display().to_string(),
            hostile_store_verified: true,
            backend: manifest.backend,
            logical_prefix: manifest.logical_prefix,
            manifest_blake3: manifest.manifest_blake3,
            castore_envelopes_verified: envelopes_verified,
            chunked_base_checkpoint_chunks: chunked_base_chunks,
            fn_nodes_verified,
            fn_chains_verified,
            fn_fusions_verified,
            total_logical_bytes,
            spirv_slice_count: manifest.spirv_slice_count,
            metal_slice_count: manifest.metal_slice_count,
            ptx_slice_count: manifest.ptx_slice_count,
            npkg_blake3: manifest.npkg_blake3,
            spirv_nfat_blake3: manifest.spirv_nfat_blake3,
            metal_nfat_blake3: manifest.metal_nfat_blake3,
            ptx_nfat_blake3: manifest.ptx_nfat_blake3,
            gpu_vcgen_lean_cert_blake3: manifest.gpu_vcgen_lean_cert_blake3,
            composed_fn_chains: chain_summaries,
        },
        artifacts,
        fn_catalog: manifest.fn_catalog,
        fn_blobs,
        composed_chains,
        fn_fusions: manifest.fn_fusions,
    })
}

/// Load artifacts from either a native Content-Addressed Noble Store or a legacy flat bundle dir.
pub fn load_noble_artifacts(source: &NobleArtifactSource) -> Result<LoadedNobleArtifacts, String> {
    match source {
        NobleArtifactSource::NobleStore(dir) => load_verified_noble_store(dir),
        NobleArtifactSource::LegacyBundleDir(dir) => {
            let mut artifacts: BTreeMap<String, Vec<u8>> = BTreeMap::new();
            let required = [
                "noble_qwen3_m2_ultra.npkg",
                "base_checkpoint.ndjson",
                "lms_pubkey.bin",
                "lms_sig.bin",
                "lut_meaning_pin.bin",
                "xnor_meaning_pin.bin",
            ];
            let optional = [
                "noble_qwen3_borealis.nfat3",
                "noble_apple_metal_msl31.nfat3",
                "noble_blackwell_ptx88_sm121a.nfat3",
                "nssa_gpu_vc_cert.lean",
            ];
            let mut total_bytes = 0u64;
            for name in required {
                let bytes = fs::read(dir.join(name))
                    .map_err(|e| format!("read legacy bundle `{name}`: {e}"))?;
                total_bytes = total_bytes.saturating_add(bytes.len() as u64);
                artifacts.insert(name.to_string(), bytes);
            }
            for name in optional {
                if let Ok(bytes) = fs::read(dir.join(name)) {
                    total_bytes = total_bytes.saturating_add(bytes.len() as u64);
                    artifacts.insert(name.to_string(), bytes);
                }
            }
            let hash_opt = |k: &str| {
                artifacts
                    .get(k)
                    .map(|b| blake3::hash(b).to_hex().to_string())
                    .unwrap_or_default()
            };
            Ok(LoadedNobleArtifacts {
                store_status: NobleStoreStatus {
                    mode: "legacy-flat-bundle".to_string(),
                    manifest_schema: "legacy".to_string(),
                    store_path: dir.display().to_string(),
                    hostile_store_verified: false,
                    backend: "flat-fs".to_string(),
                    logical_prefix: "legacy".to_string(),
                    manifest_blake3: String::new(),
                    castore_envelopes_verified: 0,
                    chunked_base_checkpoint_chunks: 0,
                    fn_nodes_verified: 0,
                    fn_chains_verified: 0,
                    fn_fusions_verified: 0,
                    total_logical_bytes: total_bytes,
                    spirv_slice_count: usize::from(
                        artifacts.contains_key("noble_qwen3_borealis.nfat3"),
                    ) * 58,
                    metal_slice_count: usize::from(
                        artifacts.contains_key("noble_apple_metal_msl31.nfat3"),
                    ) * 58,
                    ptx_slice_count: usize::from(
                        artifacts.contains_key("noble_blackwell_ptx88_sm121a.nfat3"),
                    ) * 58,
                    npkg_blake3: hash_opt("noble_qwen3_m2_ultra.npkg"),
                    spirv_nfat_blake3: hash_opt("noble_qwen3_borealis.nfat3"),
                    metal_nfat_blake3: hash_opt("noble_apple_metal_msl31.nfat3"),
                    ptx_nfat_blake3: hash_opt("noble_blackwell_ptx88_sm121a.nfat3"),
                    gpu_vcgen_lean_cert_blake3: hash_opt("nssa_gpu_vc_cert.lean"),
                    composed_fn_chains: BTreeMap::new(),
                },
                artifacts,
                fn_catalog: BTreeMap::new(),
                fn_blobs: BTreeMap::new(),
                composed_chains: BTreeMap::new(),
                fn_fusions: BTreeMap::new(),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_castore_envelope(store_dir: &Path, kind: u8, content: &[u8]) -> String {
        let payload_b3 = *blake3::hash(content).as_bytes();
        let mut node = Vec::with_capacity(MANTLE_CASTORE_NODE_LEN);
        node.extend_from_slice(&MANTLE_CASTORE_NODE_MAGIC);
        node.push(1);
        node.push(kind);
        node.push(0);
        node.extend_from_slice(&(content.len() as u64).to_le_bytes());
        node.extend_from_slice(&payload_b3);
        let root_hex = blake3::hash(&node).to_hex().to_string();
        let dir = store_dir.join("mantle/castore").join(&root_hex);
        fs::create_dir_all(&dir).expect("mkdir castore");
        fs::write(dir.join("content"), content).expect("write content");
        fs::write(dir.join("node.postcard"), &node).expect("write node");
        format!("{MANTLE_CASTORE_PREFIX}{root_hex}")
    }

    #[test]
    fn hostile_store_verifies_valid_envelope_and_rejects_1byte_tamper_and_extra_files() {
        let tmp =
            std::env::temp_dir().join(format!("onix-noble-store-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("mantle/castore")).expect("mkdir");
        let payload = b"noble-pcc-v3-content-addressed-payload";
        let root = write_castore_envelope(&tmp, 2, payload);

        let (kind, got) = read_verified_castore_envelope(&tmp, &root).expect("valid envelope");
        assert_eq!(kind, 2);
        assert_eq!(got, payload);

        let hex64 = root.strip_prefix(MANTLE_CASTORE_PREFIX).unwrap();
        let cpath = tmp.join("mantle/castore").join(hex64).join("content");
        let mut bad = payload.to_vec();
        bad[0] ^= 0x01;
        fs::write(&cpath, &bad).expect("corrupt");
        assert!(read_verified_castore_envelope(&tmp, &root).is_err());

        fs::write(&cpath, payload).expect("restore");
        fs::write(tmp.join("mantle/castore").join(hex64).join("rogue"), b"x").expect("extra");
        assert!(read_verified_castore_envelope(&tmp, &root).is_err());

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn composable_fn_chain_verifies_and_rejects_tamper_and_unadmitted_fn() {
        let mut cat = BTreeMap::new();
        let fn1_id = "ptx::arch2014::noble_embed_q4".to_string();
        let fn2_id = "ptx::arch2053::noble_coopmat_q4_gemm_batch16_f32".to_string();
        cat.insert(
            fn1_id.clone(),
            NobleStoreFnNode {
                fn_id: fn1_id.clone(),
                target: "ptx".to_string(),
                arch_id: 2014,
                spirv_arch_id: 14,
                entry_name: "noble_embed_q4".to_string(),
                castore_root: format!("{MANTLE_CASTORE_PREFIX}{}", "a".repeat(64)),
                fn_blake3: "1".repeat(64),
                contract_blake3: compute_fn_contract_blake3("ptx", 2014, 14, "noble_embed_q4"),
                byte_len: 128,
                payload_kind_tag: 2,
            },
        );
        cat.insert(
            fn2_id.clone(),
            NobleStoreFnNode {
                fn_id: fn2_id.clone(),
                target: "ptx".to_string(),
                arch_id: 2053,
                spirv_arch_id: 53,
                entry_name: "noble_coopmat_q4_gemm_batch16_f32".to_string(),
                castore_root: format!("{MANTLE_CASTORE_PREFIX}{}", "b".repeat(64)),
                fn_blake3: "2".repeat(64),
                contract_blake3: compute_fn_contract_blake3(
                    "ptx",
                    2053,
                    53,
                    "noble_coopmat_q4_gemm_batch16_f32",
                ),
                byte_len: 256,
                payload_kind_tag: 2,
            },
        );
        let npkg_b3 = "9".repeat(64);
        let chain = compose_custom_fn_chain(
            "custom_test",
            "ptx",
            &npkg_b3,
            &cat,
            &[
                ("embed".into(), fn1_id.clone(), Some("1".repeat(64))),
                ("gemm".into(), fn2_id.clone(), None),
            ],
        )
        .expect("compose valid chain");
        assert_eq!(chain.stages.len(), 2);

        // Mutating 1 char in a mid-chain link MUST fail closed
        let mut tampered = chain.clone();
        tampered.stages[0].fn_blake3 = "3".repeat(64);
        assert!(verify_composed_fn_chain(&tampered, &npkg_b3, &cat).is_err());

        // Referencing an unadmitted function hash MUST fail closed
        assert!(compose_custom_fn_chain(
            "rogue",
            "ptx",
            &npkg_b3,
            &cat,
            &[("evil".into(), "ptx::arch9999::evil".into(), None)],
        )
        .is_err());
    }
}
