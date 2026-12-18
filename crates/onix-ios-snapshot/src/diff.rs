// SPDX-License-Identifier: Apache-2.0

//! Manifest comparison and diff calculation between two snapshots.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Single entry inside `files_sha256` of `onix-ios-snapshot-v1` `meta.json`.
/// Fields are ordered alphabetically so `serde_json` emits sorted keys.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestEntry {
    pub sha256: String,
    pub size: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(default, rename = "type", skip_serializing_if = "Option::is_none")]
    pub entry_type: Option<String>,
}

impl ManifestEntry {
    pub fn regular_file(size: u64, sha256: String) -> Self {
        Self {
            sha256,
            size,
            target: None,
            entry_type: None,
        }
    }

    pub fn symlink(target: String, size: u64, sha256: String) -> Self {
        Self {
            sha256,
            size,
            target: Some(target),
            entry_type: Some("symlink".to_string()),
        }
    }

    /// Compare all manifest integrity fields (sha256, size, type, target).
    pub fn matches(&self, other: &Self) -> bool {
        self.sha256 == other.sha256
            && self.size == other.size
            && self.entry_type == other.entry_type
            && self.target == other.target
    }
}

/// JSON payload returned by `onix-ios-snapshot diff`.
/// Fields are ordered alphabetically for deterministic sorted-key JSON output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiffResult {
    pub action: &'static str,
    pub added: Vec<String>,
    pub from: String,
    pub modified: Vec<String>,
    pub ok: bool,
    pub removed: Vec<String>,
    pub to: String,
    pub unchanged_count: usize,
}

/// Compute a deterministic manifest diff from snapshot `from_name` (`files_a`)
/// to snapshot `to_name` (`files_b`).
pub fn compute_diff(
    from_name: &str,
    files_a: &BTreeMap<String, ManifestEntry>,
    to_name: &str,
    files_b: &BTreeMap<String, ManifestEntry>,
) -> DiffResult {
    let mut added = Vec::new();
    let mut removed = Vec::new();
    let mut modified = Vec::new();
    let mut unchanged_count = 0usize;

    for (rel, ent_a) in files_a {
        match files_b.get(rel) {
            None => removed.push(rel.clone()),
            Some(ent_b) => {
                if ent_a.matches(ent_b) {
                    unchanged_count += 1;
                } else {
                    modified.push(rel.clone());
                }
            }
        }
    }

    for rel in files_b.keys() {
        if !files_a.contains_key(rel) {
            added.push(rel.clone());
        }
    }

    // BTreeMap iteration is already lexicographically sorted.
    DiffResult {
        action: "diff",
        added,
        from: from_name.to_string(),
        modified,
        ok: true,
        removed,
        to: to_name.to_string(),
        unchanged_count,
    }
}
