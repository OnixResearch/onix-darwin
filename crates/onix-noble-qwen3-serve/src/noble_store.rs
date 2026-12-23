// SPDX-License-Identifier: Apache-2.0

//! Hostile-Store Zero-Trust Content-Addressed Noble Store (`noble-store-core` / `MantleFsStore`)
//! Consumer for `onix-noble-qwen3-serve`.
//!
//! Treats `/var/lib/noble-store` as completely untrusted:
//! - Verifies `noble_store_manifest.json` schema and recomputes its domain-separated
//!   `manifest_blake3` digest from scratch.
//! - Rejects symlinks and verifies exact 2-entry `mantle/castore/<64-hex>/{content, node.postcard}`
//!   envelopes (`NOBLE-MANTLE-CN1` 59-byte framing, `BLAKE3(node.postcard) == root_hex`,
//!   `BLAKE3(content) == node.payload_blake3`, `content.len() == node.size`).
//! - Reassembles and cryptographically verifies newline-aligned chunked `base_checkpoint.ndjson`
//!   (`noble-mantle-chunked-blob/v1`) across all castore chunk envelopes.
//! - Storage verification NEVER grants execution admission; callers MUST replay full Lean 4.35
//!   `NoStdLeanKernel` CIC + SP 800-208 LMS + `NFAT` v3 digest admission on the verified bytes.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const NOBLE_STORE_MANIFEST_SCHEMA_V1: &str = "noble-universal-gpu-store-manifest/v1";
const NOBLE_STORE_MANIFEST_DOMAIN: &str = "noble-universal-gpu-store-manifest-digest/v1";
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

/// Public telemetry returned by `GET /v1/noble/store/status` and `POST /v1/noble/store/verify`.
#[derive(Clone, Debug, Serialize)]
pub struct NobleStoreStatus {
    pub mode: String,
    pub store_path: String,
    pub hostile_store_verified: bool,
    pub backend: String,
    pub logical_prefix: String,
    pub manifest_blake3: String,
    pub castore_envelopes_verified: usize,
    pub chunked_base_checkpoint_chunks: usize,
    pub total_logical_bytes: u64,
    pub spirv_slice_count: usize,
    pub metal_slice_count: usize,
    pub ptx_slice_count: usize,
    pub npkg_blake3: String,
    pub spirv_nfat_blake3: String,
    pub metal_nfat_blake3: String,
    pub ptx_nfat_blake3: String,
    pub gpu_vcgen_lean_cert_blake3: String,
}

pub struct LoadedNobleArtifacts {
    pub store_status: NobleStoreStatus,
    pub artifacts: BTreeMap<String, Vec<u8>>,
}

fn hash_str_field(h: &mut blake3::Hasher, s: &str) {
    let len = u64::try_from(s.len()).unwrap_or(u64::MAX);
    h.update(&len.to_le_bytes());
    h.update(s.as_bytes());
    h.update(&[0u8]);
}

pub fn recompute_manifest_blake3(m: &NobleUniversalGpuStoreManifest) -> String {
    let mut h = blake3::Hasher::new();
    h.update(NOBLE_STORE_MANIFEST_DOMAIN.as_bytes());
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
    let hex = root_name.strip_prefix(MANTLE_CASTORE_PREFIX).ok_or_else(|| {
        format!("FAIL-CLOSED invalid castore root prefix `{root_name}`")
    })?;
    if hex.len() != 64 || !hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err(format!("FAIL-CLOSED invalid castore 64-hex root `{root_name}`"));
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

    // Enforce exact 2-entry envelope (content + node.postcard only, zero extra files)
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

/// Load and hostile-store-verify an entire Noble Store directory (`noble_store_manifest.json` +
/// every castore envelope + chunked `base_checkpoint.ndjson`).
pub fn load_verified_noble_store(store_dir: &Path) -> Result<LoadedNobleArtifacts, String> {
    let manifest_path = store_dir.join("noble_store_manifest.json");
    require_not_symlink(&manifest_path)?;
    let raw_manifest = fs::read(&manifest_path)
        .map_err(|e| format!("read `{}`: {e}", manifest_path.display()))?;
    let manifest: NobleUniversalGpuStoreManifest = serde_json::from_slice(&raw_manifest)
        .map_err(|e| format!("parse noble_store_manifest.json: {e}"))?;
    if manifest.schema != NOBLE_STORE_MANIFEST_SCHEMA_V1 {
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

    Ok(LoadedNobleArtifacts {
        store_status: NobleStoreStatus {
            mode: "native-noble-store".to_string(),
            store_path: store_dir.display().to_string(),
            hostile_store_verified: true,
            backend: manifest.backend,
            logical_prefix: manifest.logical_prefix,
            manifest_blake3: manifest.manifest_blake3,
            castore_envelopes_verified: envelopes_verified,
            chunked_base_checkpoint_chunks: chunked_base_chunks,
            total_logical_bytes,
            spirv_slice_count: manifest.spirv_slice_count,
            metal_slice_count: manifest.metal_slice_count,
            ptx_slice_count: manifest.ptx_slice_count,
            npkg_blake3: manifest.npkg_blake3,
            spirv_nfat_blake3: manifest.spirv_nfat_blake3,
            metal_nfat_blake3: manifest.metal_nfat_blake3,
            ptx_nfat_blake3: manifest.ptx_nfat_blake3,
            gpu_vcgen_lean_cert_blake3: manifest.gpu_vcgen_lean_cert_blake3,
        },
        artifacts,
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
                    store_path: dir.display().to_string(),
                    hostile_store_verified: false,
                    backend: "flat-fs".to_string(),
                    logical_prefix: "legacy".to_string(),
                    manifest_blake3: String::new(),
                    castore_envelopes_verified: 0,
                    chunked_base_checkpoint_chunks: 0,
                    total_logical_bytes: total_bytes,
                    spirv_slice_count: usize::from(artifacts.contains_key("noble_qwen3_borealis.nfat3")) * 53,
                    metal_slice_count: usize::from(artifacts.contains_key("noble_apple_metal_msl31.nfat3")) * 53,
                    ptx_slice_count: usize::from(artifacts.contains_key("noble_blackwell_ptx88_sm121a.nfat3")) * 53,
                    npkg_blake3: hash_opt("noble_qwen3_m2_ultra.npkg"),
                    spirv_nfat_blake3: hash_opt("noble_qwen3_borealis.nfat3"),
                    metal_nfat_blake3: hash_opt("noble_apple_metal_msl31.nfat3"),
                    ptx_nfat_blake3: hash_opt("noble_blackwell_ptx88_sm121a.nfat3"),
                    gpu_vcgen_lean_cert_blake3: hash_opt("nssa_gpu_vc_cert.lean"),
                },
                artifacts,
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
        let tmp = std::env::temp_dir().join(format!("onix-noble-store-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("mantle/castore")).expect("mkdir");
        let payload = b"noble-pcc-v3-content-addressed-payload";
        let root = write_castore_envelope(&tmp, 2, payload);

        let (kind, got) = read_verified_castore_envelope(&tmp, &root).expect("valid envelope");
        assert_eq!(kind, 2);
        assert_eq!(got, payload);

        // 1-byte content tamper MUST fail closed
        let hex64 = root.strip_prefix(MANTLE_CASTORE_PREFIX).unwrap();
        let cpath = tmp.join("mantle/castore").join(hex64).join("content");
        let mut bad = payload.to_vec();
        bad[0] ^= 0x01;
        fs::write(&cpath, &bad).expect("corrupt");
        assert!(read_verified_castore_envelope(&tmp, &root).is_err());

        // Restore content and inject an extra file -> MUST fail closed
        fs::write(&cpath, payload).expect("restore");
        fs::write(tmp.join("mantle/castore").join(hex64).join("rogue"), b"x").expect("extra");
        assert!(read_verified_castore_envelope(&tmp, &root).is_err());

        let _ = fs::remove_dir_all(&tmp);
    }
}
