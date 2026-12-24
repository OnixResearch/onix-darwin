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

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Instant;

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
const KIND_ARTIFACT_BYTES: u8 = 2;
const KIND_PROOF_MANIFEST: u8 = 5;
pub const NOBLE_INDEX_CONTRACT_SCHEMA_V1: &str = "noble-index-contract/v1";
pub const NOBLE_INDEX_BY_KEY_SCHEMA_V1: &str = "noble-index-by-key/v1";
pub const NOBLE_INDEX_RECIPE_SCHEMA_V1: &str = "noble-index-recipe/v1";
pub const NOBLE_INDEX_SLOT_SCHEMA_V1: &str = "noble-index-slot/v1";
pub const NOBLE_MANTLE_OUTPUT_SCHEMA_V1: &str = "noble-mantle-output/v1";
pub const UNIVERSAL_GPU_SLOT_ID: &str = "universal-gpu-v3";
pub const NOBLE_MODEL_MANIFEST_SCHEMA_V1: &str = "noble-model-manifest/v1";
pub const NOBLE_MODEL_SLOT_SCHEMA_V1: &str = "noble-model-slot/v1";

/// Mandatory Native Content-Addressed Noble Store root directory.
///
/// Legacy unverified flat bundle directories are forbidden by construction: every startup and
/// verification entry point MUST pass hostile-store `mantle/castore` envelope verification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NobleStoreDir(PathBuf);

impl NobleStoreDir {
    pub fn new(dir: PathBuf) -> Self {
        Self(dir)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    pub fn display_path(&self) -> String {
        self.0.display().to_string()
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
    pub index_contracts_verified: usize,
    pub index_by_key_verified: usize,
    pub index_recipes_verified: usize,
    pub index_slots_verified: usize,
    pub index_outputs_verified: usize,
    pub model_slots_verified: usize,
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

    let node_meta = fs::symlink_metadata(&node_path)
        .map_err(|e| format!("stat `{}`: {e}", node_path.display()))?;
    if node_meta.len() != MANTLE_CASTORE_NODE_LEN as u64 {
        return Err(format!(
            "FAIL-CLOSED castore `{root_name}` node.postcard size {} != {MANTLE_CASTORE_NODE_LEN}",
            node_meta.len()
        ));
    }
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
    if declared_size > MAX_HTTP_CASTORE_OBJECT_BYTES {
        return Err(format!(
            "PAYLOAD_TOO_LARGE: castore `{root_name}` declared_size={declared_size} exceeds limit {MAX_HTTP_CASTORE_OBJECT_BYTES}"
        ));
    }
    let content_meta = fs::symlink_metadata(&content_path)
        .map_err(|e| format!("stat `{}`: {e}", content_path.display()))?;
    if content_meta.len() > MAX_HTTP_CASTORE_OBJECT_BYTES {
        return Err(format!(
            "PAYLOAD_TOO_LARGE: castore `{root_name}` file size {} exceeds limit {MAX_HTTP_CASTORE_OBJECT_BYTES}",
            content_meta.len()
        ));
    }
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

/// Maximum castore object payload size served over HTTP JSON (`/v1/noble/store/objects/<root>`),
/// preventing OOM DoS if a client requests a multi-GiB model weight shard envelope.
pub const MAX_HTTP_CASTORE_OBJECT_BYTES: u64 = 32 * 1024 * 1024;

/// P2P Noble Store helper: verify `node.postcard` and enforce `max_bytes` BEFORE reading
/// `content`, returning `(node.postcard, content)` for a 64-hex castore object root.
pub fn read_verified_castore_object_pair_bounded(
    store_dir: &Path,
    root_hex: &str,
    max_bytes: u64,
) -> Result<(Vec<u8>, Vec<u8>), String> {
    if root_hex.len() != 64 || !root_hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err(format!("FAIL-CLOSED invalid 64-hex castore object `{root_hex}`"));
    }
    let root_name = format!("{MANTLE_CASTORE_PREFIX}{root_hex}");
    let env_dir = store_dir.join("mantle/castore").join(root_hex);
    require_not_symlink(&env_dir)?;
    let mut entries = BTreeSet::new();
    for ent in fs::read_dir(&env_dir)
        .map_err(|e| format!("FAIL-CLOSED read_dir `{}`: {e}", env_dir.display()))?
    {
        let ent = ent.map_err(|e| format!("read_dir entry: {e}"))?;
        let fname = ent.file_name().to_string_lossy().into_owned();
        if !entries.insert(fname) {
            return Err(format!("FAIL-CLOSED duplicate entry in `{root_name}`"));
        }
    }
    if entries.len() != 2 || !entries.contains("content") || !entries.contains("node.postcard") {
        return Err(format!(
            "FAIL-CLOSED castore `{root_name}` must contain exactly {{content, node.postcard}}"
        ));
    }
    let node_path = env_dir.join("node.postcard");
    let content_path = env_dir.join("content");
    require_not_symlink(&node_path)?;
    require_not_symlink(&content_path)?;

    let node_meta = fs::symlink_metadata(&node_path)
        .map_err(|e| format!("stat `{}`: {e}", node_path.display()))?;
    if node_meta.len() != MANTLE_CASTORE_NODE_LEN as u64 {
        return Err(format!(
            "FAIL-CLOSED castore `{root_name}` node.postcard size {} != {MANTLE_CASTORE_NODE_LEN}",
            node_meta.len()
        ));
    }
    let node_bytes = fs::read(&node_path)
        .map_err(|e| format!("read `{}`: {e}", node_path.display()))?;
    if blake3::hash(&node_bytes).to_hex().as_str() != root_hex {
        return Err(format!(
            "FAIL-CLOSED castore `{root_name}` node.postcard BLAKE3 mismatch"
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
    let declared_size = u64::from_le_bytes(
        node_bytes[19..27]
            .try_into()
            .map_err(|_| "size slice".to_string())?,
    );
    if declared_size > max_bytes {
        return Err(format!(
            "PAYLOAD_TOO_LARGE: castore `{root_name}` declared_size={declared_size} exceeds HTTP limit {max_bytes}"
        ));
    }
    let disk_meta = fs::symlink_metadata(&content_path)
        .map_err(|e| format!("stat `{}`: {e}", content_path.display()))?;
    if disk_meta.len() > max_bytes {
        return Err(format!(
            "PAYLOAD_TOO_LARGE: castore `{root_name}` file size {} exceeds HTTP limit {max_bytes}",
            disk_meta.len()
        ));
    }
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
    if *blake3::hash(&content).as_bytes() != declared_payload_b3 {
        return Err(format!(
            "FAIL-CLOSED castore `{root_name}` content BLAKE3 mismatch"
        ));
    }
    Ok((node_bytes, content))
}

/// P2P Noble Store helper: verify and return raw `(node.postcard, content)` bytes for a 64-hex
/// castore object root, bounded by [`MAX_HTTP_CASTORE_OBJECT_BYTES`] (`32 MiB`).
pub fn read_verified_castore_object_pair(
    store_dir: &Path,
    root_hex: &str,
) -> Result<(Vec<u8>, Vec<u8>), String> {
    read_verified_castore_object_pair_bounded(store_dir, root_hex, MAX_HTTP_CASTORE_OBJECT_BYTES)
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
    let index_counts = verify_noble_index_entries(store_dir, &manifest)?;
    let model_slots = list_verified_model_slots(store_dir)?;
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
            index_contracts_verified: index_counts.contracts,
            index_by_key_verified: index_counts.by_key,
            index_recipes_verified: index_counts.recipes,
            index_slots_verified: index_counts.slots,
            index_outputs_verified: index_counts.outputs,
            model_slots_verified: model_slots.len(),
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

/// Load and hostile-store verify all artifacts from a Native Content-Addressed Noble Store.
pub fn load_noble_artifacts(store_dir: &NobleStoreDir) -> Result<LoadedNobleArtifacts, String> {
    load_verified_noble_store(store_dir.path())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NobleIndexContractRecord {
    pub schema: String,
    pub contract_blake3: String,
    pub fn_id: String,
    pub target: String,
    pub arch_id: u32,
    pub spirv_arch_id: u32,
    pub entry_name: String,
    pub castore_root: String,
    pub fn_blake3: String,
    pub byte_len: u64,
    pub record_blake3: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NobleIndexByKeyRecord {
    pub schema: String,
    pub key: String,
    pub fn_id: String,
    pub contract_blake3: String,
    pub castore_root: String,
    pub fn_blake3: String,
    pub record_blake3: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NobleIndexRecipeRecord {
    pub schema: String,
    pub recipe_id: String,
    pub manifest_blake3: String,
    pub npkg_blake3: String,
    pub spirv_nfat_blake3: String,
    pub metal_nfat_blake3: String,
    pub ptx_nfat_blake3: String,
    pub gpu_vcgen_lean_cert_blake3: String,
    pub fn_nodes_total: usize,
    pub fn_chains_total: usize,
    pub fn_fusions_total: usize,
    pub recipe_blake3: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NobleIndexSlotRecord {
    pub schema: String,
    pub slot_id: String,
    pub manifest_blake3: String,
    pub recipe_blake3: String,
    pub npkg_blake3: String,
    pub spirv_nfat_blake3: String,
    pub metal_nfat_blake3: String,
    pub ptx_nfat_blake3: String,
    pub slot_blake3: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NobleMantleOutputRecord {
    pub schema: String,
    pub output_id: String,
    pub manifest_blake3: String,
    pub recipe_blake3: String,
    pub slot_blake3: String,
    pub total_logical_bytes: u64,
    pub output_blake3: String,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct NobleIndexCounts {
    pub contracts: usize,
    pub by_key: usize,
    pub recipes: usize,
    pub slots: usize,
    pub outputs: usize,
}

fn write_atomic_json(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("mkdir `{}`: {e}", parent.display()))?;
    }
    let tmp = path.with_extension(format!("json.tmp.{}", std::process::id()));
    fs::write(&tmp, bytes).map_err(|e| format!("write `{}`: {e}", tmp.display()))?;
    fs::rename(&tmp, path)
        .map_err(|e| format!("rename `{}` -> `{}`: {e}", tmp.display(), path.display()))
}

fn compute_index_contract_blake3(r: &NobleIndexContractRecord) -> String {
    let mut h = blake3::Hasher::new();
    hash_str_field(&mut h, NOBLE_INDEX_CONTRACT_SCHEMA_V1);
    hash_str_field(&mut h, &r.contract_blake3);
    hash_str_field(&mut h, &r.fn_id);
    hash_str_field(&mut h, &r.target);
    h.update(&r.arch_id.to_le_bytes());
    h.update(&r.spirv_arch_id.to_le_bytes());
    hash_str_field(&mut h, &r.entry_name);
    hash_str_field(&mut h, &r.castore_root);
    hash_str_field(&mut h, &r.fn_blake3);
    h.update(&r.byte_len.to_le_bytes());
    h.finalize().to_hex().to_string()
}

fn compute_index_by_key_blake3(r: &NobleIndexByKeyRecord) -> String {
    let mut h = blake3::Hasher::new();
    hash_str_field(&mut h, NOBLE_INDEX_BY_KEY_SCHEMA_V1);
    hash_str_field(&mut h, &r.key);
    hash_str_field(&mut h, &r.fn_id);
    hash_str_field(&mut h, &r.contract_blake3);
    hash_str_field(&mut h, &r.castore_root);
    hash_str_field(&mut h, &r.fn_blake3);
    h.finalize().to_hex().to_string()
}

fn compute_index_recipe_blake3(r: &NobleIndexRecipeRecord) -> String {
    let mut h = blake3::Hasher::new();
    hash_str_field(&mut h, NOBLE_INDEX_RECIPE_SCHEMA_V1);
    hash_str_field(&mut h, &r.recipe_id);
    hash_str_field(&mut h, &r.manifest_blake3);
    hash_str_field(&mut h, &r.npkg_blake3);
    hash_str_field(&mut h, &r.spirv_nfat_blake3);
    hash_str_field(&mut h, &r.metal_nfat_blake3);
    hash_str_field(&mut h, &r.ptx_nfat_blake3);
    hash_str_field(&mut h, &r.gpu_vcgen_lean_cert_blake3);
    h.update(&(r.fn_nodes_total as u64).to_le_bytes());
    h.update(&(r.fn_chains_total as u64).to_le_bytes());
    h.update(&(r.fn_fusions_total as u64).to_le_bytes());
    h.finalize().to_hex().to_string()
}

fn compute_index_slot_blake3(r: &NobleIndexSlotRecord) -> String {
    let mut h = blake3::Hasher::new();
    hash_str_field(&mut h, NOBLE_INDEX_SLOT_SCHEMA_V1);
    hash_str_field(&mut h, &r.slot_id);
    hash_str_field(&mut h, &r.manifest_blake3);
    hash_str_field(&mut h, &r.recipe_blake3);
    hash_str_field(&mut h, &r.npkg_blake3);
    hash_str_field(&mut h, &r.spirv_nfat_blake3);
    hash_str_field(&mut h, &r.metal_nfat_blake3);
    hash_str_field(&mut h, &r.ptx_nfat_blake3);
    h.finalize().to_hex().to_string()
}

fn compute_mantle_output_blake3(r: &NobleMantleOutputRecord) -> String {
    let mut h = blake3::Hasher::new();
    hash_str_field(&mut h, NOBLE_MANTLE_OUTPUT_SCHEMA_V1);
    hash_str_field(&mut h, &r.output_id);
    hash_str_field(&mut h, &r.manifest_blake3);
    hash_str_field(&mut h, &r.recipe_blake3);
    hash_str_field(&mut h, &r.slot_blake3);
    h.update(&r.total_logical_bytes.to_le_bytes());
    h.finalize().to_hex().to_string()
}

/// Populate `noble-index/{contracts,by-key,recipes,slots,active-meta}` + `mantle/outputs/`
/// from an already-verified `NobleUniversalGpuStoreManifest` (used by P2P `sync-store`).
pub fn publish_noble_index_entries(
    store_dir: &Path,
    manifest: &NobleUniversalGpuStoreManifest,
    total_logical_bytes: u64,
) -> Result<(), String> {
    let contracts_dir = store_dir.join("noble-index/contracts");
    let by_key_dir = store_dir.join("noble-index/by-key");
    let recipes_dir = store_dir.join("noble-index/recipes");
    let slots_dir = store_dir.join("noble-index/slots");
    let active_meta_dir = store_dir.join("noble-index/active-meta");
    let outputs_dir = store_dir.join("mantle/outputs");

    for fnode in manifest.fn_catalog.values() {
        let mut crecord = NobleIndexContractRecord {
            schema: NOBLE_INDEX_CONTRACT_SCHEMA_V1.to_string(),
            contract_blake3: fnode.contract_blake3.clone(),
            fn_id: fnode.fn_id.clone(),
            target: fnode.target.clone(),
            arch_id: fnode.arch_id,
            spirv_arch_id: fnode.spirv_arch_id,
            entry_name: fnode.entry_name.clone(),
            castore_root: fnode.castore_root.clone(),
            fn_blake3: fnode.fn_blake3.clone(),
            byte_len: fnode.byte_len,
            record_blake3: String::new(),
        };
        crecord.record_blake3 = compute_index_contract_blake3(&crecord);
        let cbytes = serde_json::to_vec_pretty(&crecord)
            .map_err(|e| format!("serialize contract: {e}"))?;
        write_atomic_json(
            &contracts_dir.join(format!("{}.json", crecord.contract_blake3)),
            &cbytes,
        )?;

        let key = format!("fn::{}::arch{}", fnode.target, fnode.arch_id);
        let mut krecord = NobleIndexByKeyRecord {
            schema: NOBLE_INDEX_BY_KEY_SCHEMA_V1.to_string(),
            key,
            fn_id: fnode.fn_id.clone(),
            contract_blake3: fnode.contract_blake3.clone(),
            castore_root: fnode.castore_root.clone(),
            fn_blake3: fnode.fn_blake3.clone(),
            record_blake3: String::new(),
        };
        krecord.record_blake3 = compute_index_by_key_blake3(&krecord);
        let kbytes = serde_json::to_vec_pretty(&krecord)
            .map_err(|e| format!("serialize by-key: {e}"))?;
        write_atomic_json(
            &by_key_dir.join(format!("fn__{}__arch{}.json", fnode.target, fnode.arch_id)),
            &kbytes,
        )?;
    }

    let mut recipe = NobleIndexRecipeRecord {
        schema: NOBLE_INDEX_RECIPE_SCHEMA_V1.to_string(),
        recipe_id: UNIVERSAL_GPU_SLOT_ID.to_string(),
        manifest_blake3: manifest.manifest_blake3.clone(),
        npkg_blake3: manifest.npkg_blake3.clone(),
        spirv_nfat_blake3: manifest.spirv_nfat_blake3.clone(),
        metal_nfat_blake3: manifest.metal_nfat_blake3.clone(),
        ptx_nfat_blake3: manifest.ptx_nfat_blake3.clone(),
        gpu_vcgen_lean_cert_blake3: manifest.gpu_vcgen_lean_cert_blake3.clone(),
        fn_nodes_total: manifest.fn_catalog.len(),
        fn_chains_total: manifest.fn_chains.len(),
        fn_fusions_total: manifest.fn_fusions.len(),
        recipe_blake3: String::new(),
    };
    recipe.recipe_blake3 = compute_index_recipe_blake3(&recipe);
    let rbytes =
        serde_json::to_vec_pretty(&recipe).map_err(|e| format!("serialize recipe: {e}"))?;
    write_atomic_json(&recipes_dir.join(format!("{UNIVERSAL_GPU_SLOT_ID}.json")), &rbytes)?;

    let mut slot = NobleIndexSlotRecord {
        schema: NOBLE_INDEX_SLOT_SCHEMA_V1.to_string(),
        slot_id: UNIVERSAL_GPU_SLOT_ID.to_string(),
        manifest_blake3: manifest.manifest_blake3.clone(),
        recipe_blake3: recipe.recipe_blake3.clone(),
        npkg_blake3: manifest.npkg_blake3.clone(),
        spirv_nfat_blake3: manifest.spirv_nfat_blake3.clone(),
        metal_nfat_blake3: manifest.metal_nfat_blake3.clone(),
        ptx_nfat_blake3: manifest.ptx_nfat_blake3.clone(),
        slot_blake3: String::new(),
    };
    slot.slot_blake3 = compute_index_slot_blake3(&slot);
    let sbytes = serde_json::to_vec_pretty(&slot).map_err(|e| format!("serialize slot: {e}"))?;
    write_atomic_json(&slots_dir.join(format!("{UNIVERSAL_GPU_SLOT_ID}.json")), &sbytes)?;
    write_atomic_json(&active_meta_dir.join(format!("{UNIVERSAL_GPU_SLOT_ID}.json")), &sbytes)?;

    let mut output = NobleMantleOutputRecord {
        schema: NOBLE_MANTLE_OUTPUT_SCHEMA_V1.to_string(),
        output_id: UNIVERSAL_GPU_SLOT_ID.to_string(),
        manifest_blake3: manifest.manifest_blake3.clone(),
        recipe_blake3: recipe.recipe_blake3,
        slot_blake3: slot.slot_blake3,
        total_logical_bytes,
        output_blake3: String::new(),
    };
    output.output_blake3 = compute_mantle_output_blake3(&output);
    let obytes =
        serde_json::to_vec_pretty(&output).map_err(|e| format!("serialize output: {e}"))?;
    write_atomic_json(&outputs_dir.join(format!("{UNIVERSAL_GPU_SLOT_ID}.json")), &obytes)?;
    Ok(())
}

pub fn verify_noble_index_entries(
    store_dir: &Path,
    manifest: &NobleUniversalGpuStoreManifest,
) -> Result<NobleIndexCounts, String> {
    let slot_path = store_dir.join(format!("noble-index/slots/{UNIVERSAL_GPU_SLOT_ID}.json"));
    if !slot_path.exists() {
        return Err(format!(
            "FAIL-CLOSED missing required noble-index slot `{}`",
            slot_path.display()
        ));
    }
    require_not_symlink(&slot_path)?;
    let contracts_dir = store_dir.join("noble-index/contracts");
    let by_key_dir = store_dir.join("noble-index/by-key");
    let recipe_path = store_dir.join(format!("noble-index/recipes/{UNIVERSAL_GPU_SLOT_ID}.json"));
    let active_meta_path =
        store_dir.join(format!("noble-index/active-meta/{UNIVERSAL_GPU_SLOT_ID}.json"));
    let output_path = store_dir.join(format!("mantle/outputs/{UNIVERSAL_GPU_SLOT_ID}.json"));

    let mut counts = NobleIndexCounts::default();
    let mut expected_contract_files = BTreeSet::new();
    let mut expected_by_key_files = BTreeSet::new();
    for fnode in manifest.fn_catalog.values() {
        let cname = format!("{}.json", fnode.contract_blake3);
        expected_contract_files.insert(cname.clone());
        let cpath = contracts_dir.join(&cname);
        require_not_symlink(&cpath)?;
        let craw = fs::read(&cpath)
            .map_err(|e| format!("FAIL-CLOSED read contract `{}`: {e}", cpath.display()))?;
        let crecord: NobleIndexContractRecord = serde_json::from_slice(&craw)
            .map_err(|e| format!("FAIL-CLOSED parse contract: {e}"))?;
        if crecord.schema != NOBLE_INDEX_CONTRACT_SCHEMA_V1
            || crecord.record_blake3 != compute_index_contract_blake3(&crecord)
            || crecord.fn_id != fnode.fn_id
            || crecord.castore_root != fnode.castore_root
            || crecord.fn_blake3 != fnode.fn_blake3
            || crecord.contract_blake3 != fnode.contract_blake3
        {
            return Err(format!(
                "FAIL-CLOSED noble-index contract `{}` digest/binding mismatch",
                fnode.contract_blake3
            ));
        }
        counts.contracts += 1;

        let kname = format!("fn__{}__arch{}.json", fnode.target, fnode.arch_id);
        expected_by_key_files.insert(kname.clone());
        let kpath = by_key_dir.join(&kname);
        require_not_symlink(&kpath)?;
        let kraw = fs::read(&kpath)
            .map_err(|e| format!("FAIL-CLOSED read by-key `{}`: {e}", kpath.display()))?;
        let krecord: NobleIndexByKeyRecord = serde_json::from_slice(&kraw)
            .map_err(|e| format!("FAIL-CLOSED parse by-key: {e}"))?;
        let expected_key = format!("fn::{}::arch{}", fnode.target, fnode.arch_id);
        if krecord.schema != NOBLE_INDEX_BY_KEY_SCHEMA_V1
            || krecord.record_blake3 != compute_index_by_key_blake3(&krecord)
            || krecord.key != expected_key
            || krecord.fn_id != fnode.fn_id
            || krecord.castore_root != fnode.castore_root
            || krecord.fn_blake3 != fnode.fn_blake3
            || krecord.contract_blake3 != fnode.contract_blake3
        {
            return Err(format!(
                "FAIL-CLOSED noble-index by-key `{expected_key}` digest/binding mismatch"
            ));
        }
        counts.by_key += 1;
    }

    // Fail closed if any rogue/unexpected extra file or symlink was planted in contracts/ or by-key/
    for (dir_label, dir_path, expected) in [
        ("noble-index/contracts", &contracts_dir, &expected_contract_files),
        ("noble-index/by-key", &by_key_dir, &expected_by_key_files),
    ] {
        require_not_symlink(dir_path)?;
        let mut actual = BTreeSet::new();
        for ent in fs::read_dir(dir_path)
            .map_err(|e| format!("FAIL-CLOSED read_dir `{}`: {e}", dir_path.display()))?
        {
            let ent = ent.map_err(|e| format!("read_dir entry: {e}"))?;
            require_not_symlink(&ent.path())?;
            let fname = ent.file_name().to_string_lossy().into_owned();
            if !expected.contains(&fname) {
                return Err(format!(
                    "FAIL-CLOSED unexpected rogue entry `{fname}` in `{dir_label}`"
                ));
            }
            actual.insert(fname);
        }
        if actual.len() != expected.len() {
            return Err(format!(
                "FAIL-CLOSED `{dir_label}` entry count {} != expected {}",
                actual.len(),
                expected.len()
            ));
        }
    }

    require_not_symlink(&recipe_path)?;
    let rraw = fs::read(&recipe_path)
        .map_err(|e| format!("FAIL-CLOSED read recipe `{}`: {e}", recipe_path.display()))?;
    let recipe: NobleIndexRecipeRecord = serde_json::from_slice(&rraw)
        .map_err(|e| format!("FAIL-CLOSED parse recipe: {e}"))?;
    if recipe.schema != NOBLE_INDEX_RECIPE_SCHEMA_V1
        || recipe.recipe_blake3 != compute_index_recipe_blake3(&recipe)
        || recipe.manifest_blake3 != manifest.manifest_blake3
        || recipe.npkg_blake3 != manifest.npkg_blake3
        || recipe.spirv_nfat_blake3 != manifest.spirv_nfat_blake3
        || recipe.metal_nfat_blake3 != manifest.metal_nfat_blake3
        || recipe.ptx_nfat_blake3 != manifest.ptx_nfat_blake3
        || recipe.fn_nodes_total != manifest.fn_catalog.len()
    {
        return Err("FAIL-CLOSED noble-index recipe digest/binding mismatch".to_string());
    }
    counts.recipes = 1;

    let mut verified_slot_b3 = String::new();
    for (label, path) in [("slot", &slot_path), ("active-meta", &active_meta_path)] {
        require_not_symlink(path)?;
        let sraw = fs::read(path)
            .map_err(|e| format!("FAIL-CLOSED read {label} `{}`: {e}", path.display()))?;
        let slot: NobleIndexSlotRecord = serde_json::from_slice(&sraw)
            .map_err(|e| format!("FAIL-CLOSED parse {label}: {e}"))?;
        if slot.schema != NOBLE_INDEX_SLOT_SCHEMA_V1
            || slot.slot_blake3 != compute_index_slot_blake3(&slot)
            || slot.manifest_blake3 != manifest.manifest_blake3
            || slot.recipe_blake3 != recipe.recipe_blake3
            || slot.npkg_blake3 != manifest.npkg_blake3
        {
            return Err(format!("FAIL-CLOSED noble-index {label} digest/binding mismatch"));
        }
        verified_slot_b3 = slot.slot_blake3;
    }
    counts.slots = 1;

    require_not_symlink(&output_path)?;
    let oraw = fs::read(&output_path)
        .map_err(|e| format!("FAIL-CLOSED read output `{}`: {e}", output_path.display()))?;
    let output: NobleMantleOutputRecord = serde_json::from_slice(&oraw)
        .map_err(|e| format!("FAIL-CLOSED parse output: {e}"))?;
    if output.schema != NOBLE_MANTLE_OUTPUT_SCHEMA_V1
        || output.output_blake3 != compute_mantle_output_blake3(&output)
        || output.manifest_blake3 != manifest.manifest_blake3
        || output.recipe_blake3 != recipe.recipe_blake3
        || output.slot_blake3 != verified_slot_b3
    {
        return Err("FAIL-CLOSED mantle/outputs digest/binding mismatch".to_string());
    }
    counts.outputs = 1;

    // Enforce zero rogue/unexpected files or symlinks across recipes/, outputs/, slots/, active-meta/
    let singleton_name = format!("{UNIVERSAL_GPU_SLOT_ID}.json");
    for (dir_label, dir_path) in [
        ("noble-index/recipes", store_dir.join("noble-index/recipes")),
        ("mantle/outputs", store_dir.join("mantle/outputs")),
    ] {
        require_not_symlink(&dir_path)?;
        let mut seen = BTreeSet::new();
        for ent in fs::read_dir(&dir_path)
            .map_err(|e| format!("FAIL-CLOSED read_dir `{}`: {e}", dir_path.display()))?
        {
            let ent = ent.map_err(|e| format!("read_dir entry: {e}"))?;
            require_not_symlink(&ent.path())?;
            let fname = ent.file_name().to_string_lossy().into_owned();
            if fname != singleton_name {
                return Err(format!(
                    "FAIL-CLOSED unexpected rogue entry `{fname}` in `{dir_label}`"
                ));
            }
            seen.insert(fname);
        }
        if seen.len() != 1 {
            return Err(format!("FAIL-CLOSED `{dir_label}` missing `{singleton_name}`"));
        }
    }
    for (dir_label, dir_path) in [
        ("noble-index/slots", store_dir.join("noble-index/slots")),
        ("noble-index/active-meta", store_dir.join("noble-index/active-meta")),
    ] {
        require_not_symlink(&dir_path)?;
        for ent in fs::read_dir(&dir_path)
            .map_err(|e| format!("FAIL-CLOSED read_dir `{}`: {e}", dir_path.display()))?
        {
            let ent = ent.map_err(|e| format!("read_dir entry: {e}"))?;
            require_not_symlink(&ent.path())?;
            let fname = ent.file_name().to_string_lossy().into_owned();
            if fname == singleton_name {
                continue;
            }
            if !(fname.starts_with("model__") && fname.ends_with(".json")) {
                return Err(format!(
                    "FAIL-CLOSED unexpected rogue entry `{fname}` in `{dir_label}`"
                ));
            }
            let raw = fs::read(ent.path())
                .map_err(|e| format!("FAIL-CLOSED read `{dir_label}/{fname}`: {e}"))?;
            let mslot: NobleModelSlotV1 = serde_json::from_slice(&raw)
                .map_err(|e| format!("FAIL-CLOSED parse `{dir_label}/{fname}`: {e}"))?;
            if mslot.schema != NOBLE_MODEL_SLOT_SCHEMA_V1
                || mslot.slot_blake3 != compute_model_slot_blake3(&mslot)
            {
                return Err(format!(
                    "FAIL-CLOSED invalid model slot digest `{dir_label}/{fname}`"
                ));
            }
        }
    }
    Ok(counts)
}

/// Build a canonical 59-byte `NOBLE-MANTLE-CN1` castore node header + its 64-hex BLAKE3 root.
pub fn build_castore_node_bytes(
    kind_tag: u8,
    byte_len: u64,
    payload_b3: &[u8; 32],
) -> (Vec<u8>, String) {
    let mut node = Vec::with_capacity(MANTLE_CASTORE_NODE_LEN);
    node.extend_from_slice(&MANTLE_CASTORE_NODE_MAGIC);
    node.push(1);
    node.push(kind_tag);
    node.push(0);
    node.extend_from_slice(&byte_len.to_le_bytes());
    node.extend_from_slice(payload_b3);
    let root_hex = blake3::hash(&node).to_hex().to_string();
    (node, root_hex)
}

/// Atomically persist an in-memory payload as a verified `NOBLE-MANTLE-CN1` castore envelope,
/// returning `("mantle/castore/<64-hex>", payload_blake3_hex)`.
pub fn write_castore_envelope_bytes(
    store_dir: &Path,
    kind_tag: u8,
    content: &[u8],
) -> Result<(String, String), String> {
    let payload_b3 = *blake3::hash(content).as_bytes();
    let payload_hex = blake3::Hash::from_bytes(payload_b3).to_hex().to_string();
    let (node_bytes, root_hex) =
        build_castore_node_bytes(kind_tag, content.len() as u64, &payload_b3);
    let _ = write_verified_castore_object_pair(store_dir, &root_hex, &node_bytes, content)?;
    Ok((format!("{MANTLE_CASTORE_PREFIX}{root_hex}"), payload_hex))
}

fn stream_file_blake3(path: &Path) -> Result<(u64, [u8; 32]), String> {
    let mut f = File::open(path).map_err(|e| format!("open `{}`: {e}", path.display()))?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; 4 * 1024 * 1024];
    let mut total = 0u64;
    loop {
        let n = f
            .read(&mut buf)
            .map_err(|e| format!("read `{}`: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total = total.saturating_add(n as u64);
    }
    Ok((total, *hasher.finalize().as_bytes()))
}

/// Verify a `mantle/castore/<64-hex>` envelope via streaming BLAKE3 (for multi-GiB model shards
/// without buffering the entire file in RAM). Returns the verified path to `content`.
pub fn verify_castore_envelope_streaming(
    store_dir: &Path,
    root_name: &str,
    expected_kind: u8,
    expected_byte_len: u64,
    expected_payload_b3_hex: &str,
) -> Result<PathBuf, String> {
    let root_hex = root_name
        .strip_prefix(MANTLE_CASTORE_PREFIX)
        .ok_or_else(|| format!("FAIL-CLOSED invalid castore root `{root_name}`"))?;
    if root_hex.len() != 64 || !root_hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err(format!("FAIL-CLOSED invalid 64-hex castore root `{root_name}`"));
    }
    let env_dir = store_dir.join("mantle/castore").join(root_hex);
    require_not_symlink(&env_dir)?;
    let mut entries = BTreeSet::new();
    for ent in fs::read_dir(&env_dir)
        .map_err(|e| format!("FAIL-CLOSED read_dir `{}`: {e}", env_dir.display()))?
    {
        let ent = ent.map_err(|e| format!("read_dir entry: {e}"))?;
        let fname = ent.file_name().to_string_lossy().into_owned();
        if !entries.insert(fname) {
            return Err(format!("FAIL-CLOSED duplicate entry in `{root_name}`"));
        }
    }
    if entries.len() != 2 || !entries.contains("content") || !entries.contains("node.postcard") {
        return Err(format!(
            "FAIL-CLOSED castore `{root_name}` must contain exactly {{content, node.postcard}}"
        ));
    }
    let node_path = env_dir.join("node.postcard");
    let content_path = env_dir.join("content");
    require_not_symlink(&node_path)?;
    require_not_symlink(&content_path)?;

    let node_meta = fs::symlink_metadata(&node_path)
        .map_err(|e| format!("FAIL-CLOSED stat `{}`: {e}", node_path.display()))?;
    if node_meta.len() != MANTLE_CASTORE_NODE_LEN as u64 {
        return Err(format!(
            "FAIL-CLOSED castore `{root_name}` node.postcard size {} != {MANTLE_CASTORE_NODE_LEN}",
            node_meta.len()
        ));
    }
    let node_bytes = fs::read(&node_path)
        .map_err(|e| format!("FAIL-CLOSED read `{}`: {e}", node_path.display()))?;
    if blake3::hash(&node_bytes).to_hex().as_str() != root_hex {
        return Err(format!(
            "FAIL-CLOSED castore `{root_name}` node.postcard BLAKE3 mismatch"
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
    if kind_tag != expected_kind {
        return Err(format!(
            "FAIL-CLOSED castore `{root_name}` kind {kind_tag} != {expected_kind}"
        ));
    }
    let declared_size = u64::from_le_bytes(
        node_bytes[19..27]
            .try_into()
            .map_err(|_| "size slice".to_string())?,
    );
    if declared_size != expected_byte_len {
        return Err(format!(
            "FAIL-CLOSED castore `{root_name}` node.size {declared_size} != manifest {expected_byte_len}"
        ));
    }
    let declared_payload_b3: [u8; 32] = node_bytes[27..59]
        .try_into()
        .map_err(|_| "b3 slice".to_string())?;
    let declared_hex = blake3::Hash::from_bytes(declared_payload_b3).to_hex().to_string();
    if declared_hex != expected_payload_b3_hex {
        return Err(format!(
            "FAIL-CLOSED castore `{root_name}` node payload BLAKE3 != manifest"
        ));
    }

    let (actual_len, actual_b3) = stream_file_blake3(&content_path)?;
    if actual_len != declared_size {
        return Err(format!(
            "FAIL-CLOSED castore `{root_name}` content size {actual_len} != {declared_size}"
        ));
    }
    if actual_b3 != declared_payload_b3 {
        return Err(format!(
            "FAIL-CLOSED castore `{root_name}` content BLAKE3 mismatch (tampered weight shard!)"
        ));
    }
    Ok(content_path)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NobleModelFileRef {
    pub name: String,
    pub castore_root: String,
    pub payload_blake3: String,
    pub byte_len: u64,
    pub payload_kind_tag: u8,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NobleModelManifestV1 {
    pub schema: String,
    pub model_id: String,
    pub config: NobleModelFileRef,
    pub tokenizer: NobleModelFileRef,
    pub safetensors_index: Option<NobleModelFileRef>,
    pub shards: BTreeMap<String, NobleModelFileRef>,
    pub total_bytes: u64,
    pub manifest_blake3: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NobleModelSlotV1 {
    pub schema: String,
    pub slot_id: String,
    pub model_id: String,
    pub manifest_castore_root: String,
    pub manifest_blake3: String,
    pub shard_count: usize,
    pub total_bytes: u64,
    pub slot_blake3: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct NobleModelStoreStatus {
    pub weights_store_verified: bool,
    pub model_id: String,
    pub slot_id: String,
    pub manifest_castore_root: String,
    pub manifest_blake3: String,
    pub shards_verified: usize,
    pub total_bytes_verified: u64,
    pub verify_ms: f64,
}

pub struct VerifiedNobleModelSource {
    pub status: NobleModelStoreStatus,
    pub config_bytes: Vec<u8>,
    pub tokenizer_bytes: Vec<u8>,
    pub shard_paths: Vec<(String, PathBuf)>,
}

pub fn model_slot_id(model_id: &str) -> String {
    let mut slug = String::with_capacity(model_id.len() + 8);
    slug.push_str("model__");
    for ch in model_id.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '.' || ch == '_' {
            slug.push(ch);
        } else {
            slug.push_str("__");
        }
    }
    slug
}

fn hash_model_file_ref(h: &mut blake3::Hasher, r: &NobleModelFileRef) {
    hash_str_field(h, &r.name);
    hash_str_field(h, &r.castore_root);
    hash_str_field(h, &r.payload_blake3);
    h.update(&r.byte_len.to_le_bytes());
    h.update(&[r.payload_kind_tag]);
}

fn compute_model_manifest_blake3(m: &NobleModelManifestV1) -> String {
    let mut h = blake3::Hasher::new();
    hash_str_field(&mut h, NOBLE_MODEL_MANIFEST_SCHEMA_V1);
    hash_str_field(&mut h, &m.model_id);
    hash_model_file_ref(&mut h, &m.config);
    hash_model_file_ref(&mut h, &m.tokenizer);
    match &m.safetensors_index {
        Some(idx) => {
            h.update(&[1u8]);
            hash_model_file_ref(&mut h, idx);
        }
        None => {
            h.update(&[0u8]);
        }
    }
    h.update(&(m.shards.len() as u64).to_le_bytes());
    for (k, v) in &m.shards {
        hash_str_field(&mut h, k);
        hash_model_file_ref(&mut h, v);
    }
    h.update(&m.total_bytes.to_le_bytes());
    h.finalize().to_hex().to_string()
}

fn compute_model_slot_blake3(s: &NobleModelSlotV1) -> String {
    let mut h = blake3::Hasher::new();
    hash_str_field(&mut h, NOBLE_MODEL_SLOT_SCHEMA_V1);
    hash_str_field(&mut h, &s.slot_id);
    hash_str_field(&mut h, &s.model_id);
    hash_str_field(&mut h, &s.manifest_castore_root);
    hash_str_field(&mut h, &s.manifest_blake3);
    h.update(&(s.shard_count as u64).to_le_bytes());
    h.update(&s.total_bytes.to_le_bytes());
    h.finalize().to_hex().to_string()
}

fn ingest_large_file_to_castore(
    store_dir: &Path,
    name: &str,
    src_path: &Path,
    hardlink: bool,
) -> Result<NobleModelFileRef, String> {
    let (byte_len, payload_b3) = stream_file_blake3(src_path)?;
    let payload_hex = blake3::Hash::from_bytes(payload_b3).to_hex().to_string();
    let (node_bytes, root_hex) = build_castore_node_bytes(KIND_ARTIFACT_BYTES, byte_len, &payload_b3);
    let env_dir = store_dir.join("mantle/castore").join(&root_hex);
    let node_path = env_dir.join("node.postcard");
    let content_path = env_dir.join("content");

    if !(node_path.is_file() && content_path.is_file()) {
        fs::create_dir_all(&env_dir)
            .map_err(|e| format!("mkdir `{}`: {e}", env_dir.display()))?;
        let tmp_node = env_dir.join(format!("node.postcard.tmp.{}", std::process::id()));
        fs::write(&tmp_node, &node_bytes)
            .map_err(|e| format!("write `{}`: {e}", tmp_node.display()))?;
        fs::rename(&tmp_node, &node_path)
            .map_err(|e| format!("rename node.postcard: {e}"))?;

        let allow_hardlink = hardlink && !src_path.starts_with("/nix/store");
        let tmp_content = env_dir.join(format!("content.tmp.{}", std::process::id()));
        let _ = fs::remove_file(&tmp_content);
        let linked = if allow_hardlink {
            fs::hard_link(src_path, &tmp_content).is_ok()
        } else {
            false
        };
        if !linked {
            fs::copy(src_path, &tmp_content)
                .map_err(|e| format!("copy `{}` -> castore: {e}", src_path.display()))?;
        }
        fs::rename(&tmp_content, &content_path)
            .map_err(|e| format!("rename castore content: {e}"))?;
    }

    Ok(NobleModelFileRef {
        name: name.to_string(),
        castore_root: format!("{MANTLE_CASTORE_PREFIX}{root_hex}"),
        payload_blake3: payload_hex,
        byte_len,
        payload_kind_tag: KIND_ARTIFACT_BYTES,
    })
}

/// Ingest a complete model directory (`config.json`, `tokenizer.json`, optional
/// `model.safetensors.index.json`, and all safetensors shards) into `MantleFsStore`
/// `mantle/castore/` envelopes + self-authenticating `noble-model-manifest/v1` +
/// atomic `noble-index/slots/model__*.json` slot pointer.
pub fn ingest_model_into_noble_store(
    store_dir: &Path,
    model_id: &str,
    model_dir: &Path,
    hardlink: bool,
) -> Result<NobleModelSlotV1, String> {
    let config_bytes = fs::read(model_dir.join("config.json"))
        .map_err(|e| format!("read config.json in `{}`: {e}", model_dir.display()))?;
    let tokenizer_bytes = fs::read(model_dir.join("tokenizer.json"))
        .map_err(|e| format!("read tokenizer.json in `{}`: {e}", model_dir.display()))?;

    let (cfg_root, cfg_b3) =
        write_castore_envelope_bytes(store_dir, KIND_ARTIFACT_BYTES, &config_bytes)?;
    let config_ref = NobleModelFileRef {
        name: "config.json".to_string(),
        castore_root: cfg_root,
        payload_blake3: cfg_b3,
        byte_len: config_bytes.len() as u64,
        payload_kind_tag: KIND_ARTIFACT_BYTES,
    };
    let (tok_root, tok_b3) =
        write_castore_envelope_bytes(store_dir, KIND_ARTIFACT_BYTES, &tokenizer_bytes)?;
    let tokenizer_ref = NobleModelFileRef {
        name: "tokenizer.json".to_string(),
        castore_root: tok_root,
        payload_blake3: tok_b3,
        byte_len: tokenizer_bytes.len() as u64,
        payload_kind_tag: KIND_ARTIFACT_BYTES,
    };

    let idx_path = model_dir.join("model.safetensors.index.json");
    let (safetensors_index, shard_names): (Option<NobleModelFileRef>, Vec<String>) =
        if idx_path.is_file() {
            let idx_bytes = fs::read(&idx_path)
                .map_err(|e| format!("read `{}`: {e}", idx_path.display()))?;
            let val: serde_json::Value = serde_json::from_slice(&idx_bytes)
                .map_err(|e| format!("parse model.safetensors.index.json: {e}"))?;
            let wm = val["weight_map"]
                .as_object()
                .ok_or("model.safetensors.index.json missing weight_map")?;
            let mut set = BTreeSet::new();
            for v in wm.values() {
                if let Some(s) = v.as_str() {
                    set.insert(s.to_string());
                }
            }
            if set.is_empty() {
                return Err("model.safetensors.index.json has empty weight_map".into());
            }
            let (idx_root, idx_b3) =
                write_castore_envelope_bytes(store_dir, KIND_ARTIFACT_BYTES, &idx_bytes)?;
            let idx_ref = NobleModelFileRef {
                name: "model.safetensors.index.json".to_string(),
                castore_root: idx_root,
                payload_blake3: idx_b3,
                byte_len: idx_bytes.len() as u64,
                payload_kind_tag: KIND_ARTIFACT_BYTES,
            };
            (Some(idx_ref), set.into_iter().collect())
        } else {
            (None, vec!["model.safetensors".to_string()])
        };

    // Hash and ingest shards in parallel across threads (saturates M2 Ultra NVMe + NEON).
    let shard_results: Vec<Result<NobleModelFileRef, String>> = std::thread::scope(|s| {
        let handles: Vec<_> = shard_names
            .iter()
            .map(|sname| {
                let spath = model_dir.join(sname);
                s.spawn(move || ingest_large_file_to_castore(store_dir, sname, &spath, hardlink))
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().map_err(|_| "shard ingest thread panicked".to_string())?)
            .collect()
    });

    let mut shards = BTreeMap::new();
    let mut total_bytes = config_ref.byte_len + tokenizer_ref.byte_len;
    if let Some(ref idx) = safetensors_index {
        total_bytes = total_bytes.saturating_add(idx.byte_len);
    }
    for res in shard_results {
        let sref = res?;
        total_bytes = total_bytes.saturating_add(sref.byte_len);
        shards.insert(sref.name.clone(), sref);
    }

    let mut manifest = NobleModelManifestV1 {
        schema: NOBLE_MODEL_MANIFEST_SCHEMA_V1.to_string(),
        model_id: model_id.to_string(),
        config: config_ref,
        tokenizer: tokenizer_ref,
        safetensors_index,
        shards,
        total_bytes,
        manifest_blake3: String::new(),
    };
    manifest.manifest_blake3 = compute_model_manifest_blake3(&manifest);
    let manifest_bytes = serde_json::to_vec_pretty(&manifest)
        .map_err(|e| format!("serialize model manifest: {e}"))?;
    let (manifest_root, _mb3) =
        write_castore_envelope_bytes(store_dir, KIND_PROOF_MANIFEST, &manifest_bytes)?;

    let slot_id = model_slot_id(model_id);
    let mut slot = NobleModelSlotV1 {
        schema: NOBLE_MODEL_SLOT_SCHEMA_V1.to_string(),
        slot_id: slot_id.clone(),
        model_id: model_id.to_string(),
        manifest_castore_root: manifest_root,
        manifest_blake3: manifest.manifest_blake3,
        shard_count: manifest.shards.len(),
        total_bytes: manifest.total_bytes,
        slot_blake3: String::new(),
    };
    slot.slot_blake3 = compute_model_slot_blake3(&slot);
    let slot_bytes =
        serde_json::to_vec_pretty(&slot).map_err(|e| format!("serialize model slot: {e}"))?;
    write_atomic_json(
        &store_dir.join(format!("noble-index/slots/{slot_id}.json")),
        &slot_bytes,
    )?;
    write_atomic_json(
        &store_dir.join(format!("noble-index/active-meta/{slot_id}.json")),
        &slot_bytes,
    )?;
    Ok(slot)
}

/// List and verify all `model__*.json` atomic slot pointers present in `noble-index/slots/`.
pub fn list_verified_model_slots(store_dir: &Path) -> Result<Vec<NobleModelSlotV1>, String> {
    let slots_dir = store_dir.join("noble-index/slots");
    if !slots_dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    let mut names = Vec::new();
    for ent in fs::read_dir(&slots_dir)
        .map_err(|e| format!("read_dir `{}`: {e}", slots_dir.display()))?
    {
        let ent = ent.map_err(|e| format!("read_dir entry: {e}"))?;
        let fname = ent.file_name().to_string_lossy().into_owned();
        if fname.starts_with("model__") && fname.ends_with(".json") {
            names.push(fname);
        }
    }
    names.sort();
    for fname in names {
        let spath = slots_dir.join(&fname);
        require_not_symlink(&spath)?;
        let raw = fs::read(&spath)
            .map_err(|e| format!("FAIL-CLOSED read model slot `{}`: {e}", spath.display()))?;
        let slot: NobleModelSlotV1 = serde_json::from_slice(&raw)
            .map_err(|e| format!("FAIL-CLOSED parse model slot `{fname}`: {e}"))?;
        if slot.schema != NOBLE_MODEL_SLOT_SCHEMA_V1
            || slot.slot_blake3 != compute_model_slot_blake3(&slot)
        {
            return Err(format!(
                "FAIL-CLOSED model slot `{fname}` slot_blake3 mismatch"
            ));
        }
        out.push(slot);
    }
    Ok(out)
}

/// Resolve and hostile-store-verify an entire model (`config.json`, `tokenizer.json`,
/// optional `model.safetensors.index.json`, and EVERY byte of EVERY safetensors shard in
/// parallel) directly from `/var/lib/noble-store/noble-index/slots/model__*.json`.
pub fn resolve_verified_model_slot(
    store_dir: &Path,
    model_id: &str,
) -> Result<VerifiedNobleModelSource, String> {
    let t0 = Instant::now();
    let slot_id = model_slot_id(model_id);
    let slot_path = store_dir.join(format!("noble-index/slots/{slot_id}.json"));
    require_not_symlink(&slot_path)?;
    let raw_slot = fs::read(&slot_path)
        .map_err(|e| format!("FAIL-CLOSED read model slot `{}`: {e}", slot_path.display()))?;
    let slot: NobleModelSlotV1 = serde_json::from_slice(&raw_slot)
        .map_err(|e| format!("FAIL-CLOSED parse model slot `{slot_id}`: {e}"))?;
    if slot.schema != NOBLE_MODEL_SLOT_SCHEMA_V1
        || slot.slot_id != slot_id
        || slot.model_id != model_id
        || slot.slot_blake3 != compute_model_slot_blake3(&slot)
    {
        return Err(format!("FAIL-CLOSED model slot `{slot_id}` digest/binding mismatch"));
    }

    let (mkind, mbytes) = read_verified_castore_envelope(store_dir, &slot.manifest_castore_root)?;
    if mkind != KIND_PROOF_MANIFEST {
        return Err(format!("FAIL-CLOSED model manifest kind {mkind} != {KIND_PROOF_MANIFEST}"));
    }
    let manifest: NobleModelManifestV1 = serde_json::from_slice(&mbytes)
        .map_err(|e| format!("FAIL-CLOSED parse model manifest: {e}"))?;
    if manifest.schema != NOBLE_MODEL_MANIFEST_SCHEMA_V1
        || manifest.model_id != model_id
        || manifest.manifest_blake3 != compute_model_manifest_blake3(&manifest)
        || manifest.manifest_blake3 != slot.manifest_blake3
        || manifest.shards.len() != slot.shard_count
        || manifest.total_bytes != slot.total_bytes
    {
        return Err(format!(
            "FAIL-CLOSED model manifest `{model_id}` digest/slot binding mismatch"
        ));
    }

    let verify_small = |fref: &NobleModelFileRef| -> Result<Vec<u8>, String> {
        let (k, bytes) = read_verified_castore_envelope(store_dir, &fref.castore_root)?;
        if k != fref.payload_kind_tag
            || (bytes.len() as u64) != fref.byte_len
            || blake3::hash(&bytes).to_hex().as_str() != fref.payload_blake3
        {
            return Err(format!(
                "FAIL-CLOSED model file `{}` castore/manifest mismatch",
                fref.name
            ));
        }
        Ok(bytes)
    };
    let config_bytes = verify_small(&manifest.config)?;
    let tokenizer_bytes = verify_small(&manifest.tokenizer)?;
    if let Some(ref idx_ref) = manifest.safetensors_index {
        let _ = verify_small(idx_ref)?;
    }

    let shard_refs: Vec<NobleModelFileRef> = manifest.shards.values().cloned().collect();
    let verified_shards: Vec<Result<(String, PathBuf), String>> = std::thread::scope(|s| {
        let handles: Vec<_> = shard_refs
            .iter()
            .map(|sref| {
                s.spawn(move || {
                    let path = verify_castore_envelope_streaming(
                        store_dir,
                        &sref.castore_root,
                        sref.payload_kind_tag,
                        sref.byte_len,
                        &sref.payload_blake3,
                    )?;
                    Ok((sref.name.clone(), path))
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().map_err(|_| "shard verify thread panicked".to_string())?)
            .collect()
    });

    let mut shard_paths = Vec::with_capacity(verified_shards.len());
    for res in verified_shards {
        shard_paths.push(res?);
    }

    let verify_ms = (t0.elapsed().as_secs_f64() * 1000.0 * 100.0).round() / 100.0;
    Ok(VerifiedNobleModelSource {
        status: NobleModelStoreStatus {
            weights_store_verified: true,
            model_id: model_id.to_string(),
            slot_id,
            manifest_castore_root: slot.manifest_castore_root,
            manifest_blake3: manifest.manifest_blake3,
            shards_verified: shard_paths.len(),
            total_bytes_verified: manifest.total_bytes,
            verify_ms,
        },
        config_bytes,
        tokenizer_bytes,
        shard_paths,
    })
}

/// Extract all child chunk castore roots referenced by any chunked artifact in `manifest`
/// (used by P2P `sync-from` / `sync-store` so chunked `base_checkpoint.ndjson` replicates completely).
pub fn extract_chunked_manifest_child_roots(
    store_dir: &Path,
    manifest: &NobleUniversalGpuStoreManifest,
) -> Result<Vec<String>, String> {
    let mut child_roots = Vec::new();
    for entry in manifest.artifacts.values() {
        if entry.chunked {
            let (_k, mbytes) = read_verified_castore_envelope(store_dir, &entry.castore_root)?;
            let cm: ChunkedBlobManifest = serde_json::from_slice(&mbytes)
                .map_err(|e| format!("parse chunk manifest `{}`: {e}", entry.name))?;
            for ch in cm.chunks {
                child_roots.push(ch.castore_root);
            }
        }
    }
    Ok(child_roots)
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

    #[test]
    fn model_weights_noble_store_ingest_verify_and_1byte_tamper_fail_closed() {
        let tmp = std::env::temp_dir().join(format!(
            "onix-noble-model-store-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp);
        let src_dir = tmp.join("src-model");
        let store_dir = tmp.join("noble-store");
        fs::create_dir_all(&src_dir).expect("mkdir src");
        fs::create_dir_all(store_dir.join("mantle/castore")).expect("mkdir castore");

        fs::write(src_dir.join("config.json"), br#"{"model_type":"qwen3"}"#).expect("cfg");
        fs::write(src_dir.join("tokenizer.json"), br#"{"model":{"vocab":{}}}"#).expect("tok");
        fs::write(
            src_dir.join("model.safetensors"),
            b"fake-safetensors-weight-shard-payload-for-hostile-store-test",
        )
        .expect("shard");

        let slot = ingest_model_into_noble_store(&store_dir, "noble/test-model", &src_dir, false)
            .expect("ingest model");
        assert_eq!(slot.shard_count, 1);
        assert_eq!(list_verified_model_slots(&store_dir).expect("list").len(), 1);

        let verified =
            resolve_verified_model_slot(&store_dir, "noble/test-model").expect("verify model");
        assert!(verified.status.weights_store_verified);
        assert_eq!(verified.shard_paths.len(), 1);

        // Negative control 1: 1-byte tamper in safetensors shard inside mantle/castore MUST fail closed
        let shard_content = &verified.shard_paths[0].1;
        let orig = fs::read(shard_content).expect("read shard");
        let mut tampered = orig.clone();
        tampered[7] ^= 0x01;
        fs::write(shard_content, &tampered).expect("corrupt shard");
        assert!(
            resolve_verified_model_slot(&store_dir, "noble/test-model").is_err(),
            "1-byte weight tamper MUST fail closed"
        );
        fs::write(shard_content, &orig).expect("restore shard");
        assert!(resolve_verified_model_slot(&store_dir, "noble/test-model").is_ok());

        // Negative control 2: 1-byte tamper in noble-index/slots/model__*.json MUST fail closed
        let slot_path = store_dir.join(format!("noble-index/slots/{}.json", slot.slot_id));
        let orig_slot = fs::read(&slot_path).expect("read slot");
        let mut bad_slot = orig_slot.clone();
        bad_slot[4] ^= 0x01;
        fs::write(&slot_path, &bad_slot).expect("corrupt slot");
        assert!(
            resolve_verified_model_slot(&store_dir, "noble/test-model").is_err(),
            "1-byte model slot tamper MUST fail closed"
        );

        // Negative control 3: HTTP castore object read MUST fail with PAYLOAD_TOO_LARGE when > max_bytes
        let shard_root_hex = verified.shard_paths[0]
            .1
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|s| s.to_str())
            .expect("shard root hex");
        let err = read_verified_castore_object_pair_bounded(&store_dir, shard_root_hex, 16)
            .expect_err("oversize castore object must fail closed before fs::read");
        assert!(
            err.starts_with("PAYLOAD_TOO_LARGE:"),
            "expected PAYLOAD_TOO_LARGE, got `{err}`"
        );
        assert!(
            read_verified_castore_object_pair_bounded(&store_dir, shard_root_hex, 1024).is_ok(),
            "within-limit castore object must pass"
        );

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn noble_index_rejects_rogue_files_in_all_6_dirs_and_oversize_node_postcard() {
        let tmp = std::env::temp_dir().join(format!(
            "onix-noble-index-rogue-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("mantle/castore")).expect("mkdir castore");

        let fn_bytes = b"dummy-kernel-payload";
        let (fn_root, fn_b3) =
            write_castore_envelope_bytes(&tmp, KIND_ARTIFACT_BYTES, fn_bytes).expect("write fn");
        let fn_id = "spirv::arch14::noble_embed_q4".to_string();
        let mut fn_catalog = BTreeMap::new();
        fn_catalog.insert(
            fn_id.clone(),
            NobleStoreFnNode {
                fn_id: fn_id.clone(),
                target: "spirv".to_string(),
                arch_id: 14,
                spirv_arch_id: 14,
                entry_name: "noble_embed_q4".to_string(),
                castore_root: fn_root.clone(),
                fn_blake3: fn_b3,
                contract_blake3: compute_fn_contract_blake3("spirv", 14, 14, "noble_embed_q4"),
                byte_len: fn_bytes.len() as u64,
                payload_kind_tag: KIND_ARTIFACT_BYTES,
            },
        );
        let mut manifest = NobleUniversalGpuStoreManifest {
            schema: NOBLE_STORE_MANIFEST_SCHEMA_V2.to_string(),
            backend: "snix".to_string(),
            logical_prefix: "/noble/universal-gpu/v3".to_string(),
            trust_policy_id: "noble-hostile-store-reverify-v1".to_string(),
            spirv_slice_count: 1,
            metal_slice_count: 0,
            ptx_slice_count: 0,
            npkg_blake3: "1".repeat(64),
            spirv_nfat_blake3: "2".repeat(64),
            metal_nfat_blake3: "3".repeat(64),
            ptx_nfat_blake3: "4".repeat(64),
            gpu_vcgen_lean_cert_blake3: "5".repeat(64),
            base_checkpoint_blake3: "6".repeat(64),
            artifacts: BTreeMap::new(),
            fn_catalog,
            fn_chains: BTreeMap::new(),
            fn_fusions: BTreeMap::new(),
            manifest_blake3: String::new(),
        };
        manifest.manifest_blake3 = recompute_manifest_blake3(&manifest);
        publish_noble_index_entries(&tmp, &manifest, fn_bytes.len() as u64).expect("publish");
        verify_noble_index_entries(&tmp, &manifest).expect("clean index must pass");

        // Plant a rogue file in each of the 6 verified directories and assert FAIL-CLOSED!
        for rel_dir in [
            "noble-index/contracts",
            "noble-index/by-key",
            "noble-index/recipes",
            "noble-index/slots",
            "noble-index/active-meta",
            "mantle/outputs",
        ] {
            let rogue = tmp.join(rel_dir).join("rogue_injected.json");
            fs::write(&rogue, b"{}").expect("plant rogue");
            assert!(
                verify_noble_index_entries(&tmp, &manifest).is_err(),
                "rogue file in `{rel_dir}` MUST fail closed"
            );
            fs::remove_file(&rogue).expect("remove rogue");
        }
        verify_noble_index_entries(&tmp, &manifest).expect("restored index must pass");

        // Oversize node.postcard (60 bytes instead of 59) MUST be rejected before fs::read
        let root_hex = fn_root.strip_prefix(MANTLE_CASTORE_PREFIX).expect("prefix");
        let node_path = tmp.join("mantle/castore").join(root_hex).join("node.postcard");
        let orig_node = fs::read(&node_path).expect("read node");
        let mut oversized = orig_node.clone();
        oversized.push(0xAA);
        fs::write(&node_path, &oversized).expect("write oversized node");
        assert!(read_verified_castore_envelope(&tmp, &fn_root).is_err());
        assert!(read_verified_castore_object_pair_bounded(&tmp, root_hex, 1024).is_err());
        assert!(verify_castore_envelope_streaming(
            &tmp,
            &fn_root,
            KIND_ARTIFACT_BYTES,
            fn_bytes.len() as u64,
            &blake3::hash(fn_bytes).to_hex()
        )
        .is_err());
        fs::write(&node_path, &orig_node).expect("restore node");

        let _ = fs::remove_dir_all(&tmp);
    }
}
