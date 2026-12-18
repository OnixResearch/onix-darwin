// SPDX-License-Identifier: Apache-2.0

//! BYO Apple asset vault inspection bridge for `onix-darwin-ctl`.
//!
//! Delegates to `onix-apple-vault` on PATH when available, with an in-process
//! fail-closed fallback (zero proprietary Apple binaries, zero `/nix/store/`
//! asset paths, zero FairPlay decryption or DRM bypass).

use std::path::Path;
use std::process::Command;

use serde_json::{Value, json};

use crate::ctl::which_bin;
use crate::vault::macho::inspect_ipa;
use crate::vault::{inspect_vault_dir, verify_manifest};

#[must_use]
pub fn inspect_vault(
    vault_dir: Option<&str>,
    manifest: Option<&str>,
    ipa: Option<&str>,
    metadata_only: bool,
) -> Value {
    let vault_bin = which_bin("onix-apple-vault");

    if let Some(manifest_path) = manifest.filter(|s| !s.is_empty()) {
        if let Some(ref bin) = vault_bin {
            let mut cmd = Command::new(bin);
            cmd.args(["verify-manifest", manifest_path, "--json"]);
            if metadata_only {
                cmd.arg("--metadata-only");
            }
            if let Ok(out) = cmd.output() {
                let raw = String::from_utf8_lossy(&out.stdout);
                if !raw.trim().is_empty()
                    && let Ok(mut parsed) = serde_json::from_str::<Value>(&raw)
                    && let Some(obj) = parsed.as_object_mut()
                {
                    obj.insert("driver".to_string(), json!("onix-apple-vault"));
                    return parsed;
                }
            }
        }
        let mut res = verify_manifest(Path::new(manifest_path), metadata_only).to_json();
        if let Some(obj) = res.as_object_mut() {
            obj.insert("driver".to_string(), json!("builtin-fallback"));
        }
        return res;
    }

    if let Some(ipa_path) = ipa.filter(|s| !s.is_empty()) {
        if let Some(ref bin) = vault_bin
            && let Ok(out) = Command::new(bin)
                .args(["inspect-ipa", ipa_path, "--json"])
                .output()
        {
            let raw = String::from_utf8_lossy(&out.stdout);
            if !raw.trim().is_empty()
                && let Ok(mut parsed) = serde_json::from_str::<Value>(&raw)
                && let Some(obj) = parsed.as_object_mut()
            {
                obj.insert("driver".to_string(), json!("onix-apple-vault"));
                return parsed;
            }
        }
        let mut res = match inspect_ipa(Path::new(ipa_path)) {
            Ok(v) => v,
            Err(e) => json!({"ok": false, "error": e}),
        };
        if let Some(obj) = res.as_object_mut() {
            obj.insert("driver".to_string(), json!("builtin-fallback"));
        }
        return res;
    }

    inspect_vault_dir(vault_dir, vault_bin.as_deref())
}
