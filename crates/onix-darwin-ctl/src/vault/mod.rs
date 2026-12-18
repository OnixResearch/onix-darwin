// SPDX-License-Identifier: Apache-2.0

//! BYO Apple asset vault core: directory layout, manifest verification,
//! Mach-O/IPA inspection, and rootless APFS subprocess wrappers.

pub mod cli;
pub mod macho;

use std::collections::BTreeMap;
use std::env;
use std::fs::{self, File};
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

pub const MANIFEST_SCHEMA: &str = "onix-apple-vault-manifest-v1";

pub const VAULT_SUBDIRS: [&str; 6] = [
    "ipsw",
    "simulators",
    "sdks",
    "vphone",
    "hakios",
    "manifests",
];

pub const SECRET_MARKERS: [&str; 6] = [
    "begin private key",
    "authorization: bearer",
    "password=",
    "secret=",
    "token=",
    "/run/secrets",
];

pub const VAULT_README: &str = r#"# Onix Darwin BYO Apple Asset Vault

This directory holds **operator-supplied (BYO)** Apple assets outside `/nix/store/`.

## Zero-Apple-Binaries Policy

- `onix-darwin` and `OnixOS` **never** ship, vendor, mirror, or cache proprietary Apple
  binaries (IPSWs, DMGs, IPAs, SDKs, kernelcaches, SPTM/TXM firmware, or trustcaches)
  in git repositories, Nix flake outputs, or `/nix/store/`.
- Every asset referenced by a manifest (`onix-apple-vault-manifest-v1`) MUST reside
  outside `/nix/store/` and carry a verified SHA-256 digest and non-empty `non_claims`.
- `onix-apple-vault` performs **zero** FairPlay decryption or DRM bypass.

## Directory Layout

- `ipsw/`       — Operator-supplied IPSW archives and extracted firmware components
- `simulators/` — Operator-supplied iOS/tvOS/watchOS/visionOS simulator runtimes
- `sdks/`       — Operator-supplied Apple platform SDKs (e.g. `iPhoneOS*.sdk`)
- `vphone/`     — Operator-supplied `vphone-linux` guest disks and boot artifacts
- `hakios/`     — Operator-supplied HakiOS target images and device trees
- `manifests/`  — Signed/verified `onix-apple-vault-manifest-v1` JSON manifests

## Permissions

Directories are created with mode `0700` to keep operator assets private.
"#;

#[must_use]
pub fn default_vault_dir() -> PathBuf {
    if let Ok(xdg) = env::var("XDG_DATA_HOME") {
        let trimmed = xdg.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed).join("onix-darwin").join("vault");
        }
    }
    let home = env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
    PathBuf::from(home)
        .join(".local")
        .join("share")
        .join("onix-darwin")
        .join("vault")
}

/// Lexically normalize a path similarly to Python `os.path.normpath`.
#[must_use]
pub fn lexical_normpath(path_str: &str) -> String {
    if path_str.is_empty() {
        return ".".to_string();
    }
    let is_abs = path_str.starts_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for seg in path_str.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            if let Some(last) = parts.last() {
                if *last != ".." {
                    parts.pop();
                } else if !is_abs {
                    parts.push("..");
                }
            } else if !is_abs {
                parts.push("..");
            }
        } else {
            parts.push(seg);
        }
    }
    if is_abs {
        format!("/{}", parts.join("/"))
    } else if parts.is_empty() {
        ".".to_string()
    } else {
        parts.join("/")
    }
}

#[must_use]
pub fn is_in_nix_store(path_str: &str) -> bool {
    let normalized = lexical_normpath(path_str);
    normalized == "/nix/store"
        || normalized.starts_with("/nix/store/")
        || path_str.contains("/nix/store/")
        || normalized.contains("/nix/store/")
}

#[must_use]
pub fn find_secret_marker(value: &str) -> Option<&'static str> {
    let lowered = value.to_ascii_lowercase();
    SECRET_MARKERS
        .into_iter()
        .find(|&marker| lowered.contains(marker))
}

#[must_use]
pub fn is_valid_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub fn sha256_bytes_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

pub fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file = File::open(path).map_err(|e| format!("failed to open {}: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1024 * 1024];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    Ok(out)
}

#[must_use]
pub fn format_octal_mode(mode: u32) -> String {
    format!("0o{:o}", mode & 0o7777)
}

#[must_use]
pub fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let Ok(cpath) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    unsafe { libc::access(cpath.as_ptr(), libc::X_OK) == 0 }
}

#[must_use]
pub fn which_tool(name: &str) -> Option<PathBuf> {
    if name.is_empty() {
        return None;
    }
    if name.contains('/') {
        let p = PathBuf::from(name);
        return if is_executable_file(&p) { Some(p) } else { None };
    }
    let path_var = env::var_os("PATH")?;
    for dir in env::split_paths(&path_var) {
        let cand = dir.join(name);
        if is_executable_file(&cand) {
            return Some(cand);
        }
    }
    None
}

/// Resolve path components and symlinks as far as possible, mirroring `os.path.realpath`.
fn resolve_realpath_best_effort(path: &Path) -> PathBuf {
    if let Ok(canon) = fs::canonicalize(path) {
        return canon;
    }
    // Walk up until an existing ancestor can be canonicalized, then re-append tail.
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    let mut cur = path;
    while let Some(name) = cur.file_name() {
        tail.push(name.to_os_string());
        match cur.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => {
                if let Ok(mut base) = fs::canonicalize(parent) {
                    for seg in tail.into_iter().rev() {
                        base.push(seg);
                    }
                    return base;
                }
                cur = parent;
            }
            _ => break,
        }
    }
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn scan_json_for_secret_markers(val: &Value, path: &str, errors: &mut Vec<String>) {
    match val {
        Value::String(s) => {
            if let Some(marker) = find_secret_marker(s) {
                let label = if path.is_empty() { "manifest" } else { path };
                errors.push(format!("{label} contains forbidden secret marker '{marker}'"));
            }
        }
        Value::Array(items) => {
            for (idx, item) in items.iter().enumerate() {
                let child = if path.is_empty() {
                    format!("[{idx}]")
                } else {
                    format!("{path}[{idx}]")
                };
                scan_json_for_secret_markers(item, &child, errors);
            }
        }
        Value::Object(map) => {
            for (k, v) in map {
                let child = if path.is_empty() {
                    k.clone()
                } else {
                    format!("{path}.{k}")
                };
                if let Some(marker) = find_secret_marker(k) {
                    errors.push(format!(
                        "{child} key contains forbidden secret marker '{marker}'"
                    ));
                }
                scan_json_for_secret_markers(v, &child, errors);
            }
        }
        _ => {}
    }
}

pub fn init_vault(vault_dir: &Path) -> Result<Value, String> {
    let vault_str = vault_dir.to_string_lossy().into_owned();
    let resolved = resolve_realpath_best_effort(vault_dir);
    let resolved_str = resolved.to_string_lossy().into_owned();
    if is_in_nix_store(&vault_str) || is_in_nix_store(&resolved_str) {
        return Err(format!(
            "Refusing to initialize vault inside /nix/store/: {vault_str} (resolved: {resolved_str})"
        ));
    }
    if let Some(marker) = find_secret_marker(&vault_str).or_else(|| find_secret_marker(&resolved_str))
    {
        return Err(format!(
            "Refusing vault path containing secret marker '{marker}': {vault_str}"
        ));
    }

    fs::create_dir_all(vault_dir)
        .map_err(|e| format!("Failed creating vault directory {vault_str}: {e}"))?;
    fs::set_permissions(vault_dir, fs::Permissions::from_mode(0o700))
        .map_err(|e| format!("Failed chmod 0700 on {vault_str}: {e}"))?;

    let mut created_dirs: Vec<String> = Vec::with_capacity(VAULT_SUBDIRS.len());
    for sub in VAULT_SUBDIRS {
        let sub_path = vault_dir.join(sub);
        fs::create_dir_all(&sub_path)
            .map_err(|e| format!("Failed creating {}: {e}", sub_path.display()))?;
        fs::set_permissions(&sub_path, fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("Failed chmod 0700 on {}: {e}", sub_path.display()))?;
        created_dirs.push(sub_path.to_string_lossy().into_owned());
    }

    let readme_path = vault_dir.join("README.md");
    fs::write(&readme_path, VAULT_README)
        .map_err(|e| format!("Failed writing {}: {e}", readme_path.display()))?;
    fs::set_permissions(&readme_path, fs::Permissions::from_mode(0o600))
        .map_err(|e| format!("Failed chmod 0600 on {}: {e}", readme_path.display()))?;

    let mode = fs::metadata(vault_dir)
        .map(|m| format_octal_mode(m.permissions().mode()))
        .unwrap_or_else(|_| "0o700".to_string());

    Ok(json!({
        "ok": true,
        "vault_dir": vault_str,
        "mode": mode,
        "subdirectories": created_dirs,
        "readme": readme_path.to_string_lossy(),
    }))
}

#[derive(Debug, Clone)]
pub struct ManifestVerifyResult {
    pub ok: bool,
    pub schema: Value,
    pub metadata_only: bool,
    pub asset_count: usize,
    pub checked_hashes: usize,
    pub errors: Vec<String>,
}

impl ManifestVerifyResult {
    #[must_use]
    pub fn to_json(&self) -> Value {
        json!({
            "ok": self.ok,
            "schema": self.schema,
            "metadata_only": self.metadata_only,
            "asset_count": self.asset_count,
            "checked_hashes": self.checked_hashes,
            "errors": self.errors,
        })
    }
}

#[must_use]
pub fn verify_manifest(manifest_path: &Path, metadata_only: bool) -> ManifestVerifyResult {
    let mut errors: Vec<String> = Vec::new();
    let mut checked_hashes: usize = 0;
    let mut asset_count: usize = 0;
    let mut schema: Value = Value::Null;

    if !manifest_path.is_file() {
        errors.push(format!(
            "Manifest file does not exist: {}",
            manifest_path.display()
        ));
        return ManifestVerifyResult {
            ok: false,
            schema,
            metadata_only,
            asset_count,
            checked_hashes,
            errors,
        };
    }

    let raw = match fs::read_to_string(manifest_path) {
        Ok(s) => s,
        Err(exc) => {
            errors.push(format!("Failed to parse manifest JSON: {exc}"));
            return ManifestVerifyResult {
                ok: false,
                schema,
                metadata_only,
                asset_count,
                checked_hashes,
                errors,
            };
        }
    };

    let data: Value = match serde_json::from_str(&raw) {
        Ok(v) => v,
        Err(exc) => {
            errors.push(format!("Failed to parse manifest JSON: {exc}"));
            return ManifestVerifyResult {
                ok: false,
                schema,
                metadata_only,
                asset_count,
                checked_hashes,
                errors,
            };
        }
    };

    let Some(obj) = data.as_object() else {
        errors.push("Manifest root must be a JSON object".to_string());
        return ManifestVerifyResult {
            ok: false,
            schema,
            metadata_only,
            asset_count,
            checked_hashes,
            errors,
        };
    };

    // Recursively scan the entire manifest JSON tree for forbidden secret markers.
    scan_json_for_secret_markers(&data, "", &mut errors);

    if let Some(s) = obj.get("schema") {
        schema = s.clone();
    }
    if schema.as_str() != Some(MANIFEST_SCHEMA) {
        errors.push(format!(
            "Invalid schema: expected '{MANIFEST_SCHEMA}', got {schema}"
        ));
    }

    let mut vault_root: Option<PathBuf> = None;
    if let Some(vr_val) = obj.get("vault_root")
        && !vr_val.is_null()
    {
        match vr_val.as_str() {
            Some(vr) if !vr.trim().is_empty() => {
                let vr_resolved = resolve_realpath_best_effort(Path::new(vr));
                let vr_resolved_str = vr_resolved.to_string_lossy();
                if is_in_nix_store(vr) || is_in_nix_store(&vr_resolved_str) {
                    errors.push(format!("vault_root must be outside /nix/store/: {vr}"));
                }
                vault_root = Some(PathBuf::from(vr));
            }
            _ => {
                errors.push("vault_root must be a non-empty string when provided".to_string());
            }
        }
    }

    match obj.get("non_claims").and_then(Value::as_array) {
        Some(non_claims) if !non_claims.is_empty() => {
            for (idx, item) in non_claims.iter().enumerate() {
                match item.as_str() {
                    Some(s) if !s.trim().is_empty() => {}
                    _ => {
                        errors.push(format!("non_claims[{idx}] must be a non-empty string"));
                    }
                }
            }
        }
        _ => {
            errors.push("non_claims must be a non-empty list of strings".to_string());
        }
    }

    match obj.get("assets").and_then(Value::as_array) {
        Some(assets) if !assets.is_empty() => {
            asset_count = assets.len();
            let has_explicit_root = vault_root.is_some();
            let base_dir = match vault_root {
                Some(ref vr) => vr.clone(),
                None => resolve_realpath_best_effort(manifest_path)
                    .parent()
                    .map(Path::to_path_buf)
                    .unwrap_or_else(|| PathBuf::from(".")),
            };
            let base_real = resolve_realpath_best_effort(&base_dir);

            for (idx, asset) in assets.iter().enumerate() {
                let prefix = format!("assets[{idx}]");
                let Some(asset_obj) = asset.as_object() else {
                    errors.push(format!("{prefix} must be a JSON object"));
                    continue;
                };

                let raw_path = match asset_obj.get("path").and_then(Value::as_str) {
                    Some(p) if !p.trim().is_empty() => {
                        if is_in_nix_store(p) {
                            errors.push(format!(
                                "{prefix}.path must be outside /nix/store/: {p}"
                            ));
                        }
                        Some(p)
                    }
                    _ => {
                        errors.push(format!("{prefix}.path must be a non-empty string"));
                        None
                    }
                };

                let expected_sha = match asset_obj.get("sha256").and_then(Value::as_str) {
                    Some(sha) if is_valid_sha256_hex(sha) => Some(sha),
                    _ => {
                        errors.push(format!(
                            "{prefix}.sha256 must be a 64-character lowercase hex digest"
                        ));
                        None
                    }
                };

                if let Some(rp) = raw_path {
                    let candidate = Path::new(rp);
                    let mut path_ok = !is_in_nix_store(rp);
                    if has_explicit_root && candidate.is_absolute() {
                        errors.push(format!(
                            "{prefix}.path must be relative to vault_root (got absolute path): {rp}"
                        ));
                        path_ok = false;
                    }
                    let joined = if candidate.is_absolute() {
                        candidate.to_path_buf()
                    } else {
                        base_dir.join(candidate)
                    };
                    let joined_norm = lexical_normpath(&joined.to_string_lossy());
                    let resolved = resolve_realpath_best_effort(&joined);
                    let resolved_str = resolved.to_string_lossy();
                    if is_in_nix_store(&joined_norm) || is_in_nix_store(&resolved_str) {
                        errors.push(format!(
                            "{prefix}.path resolves inside /nix/store/: {rp} -> {resolved_str}"
                        ));
                        path_ok = false;
                    }
                    if !resolved.starts_with(&base_real) {
                        errors.push(format!(
                            "{prefix}.path escapes vault_root ({}): {rp} -> {resolved_str}",
                            base_real.display()
                        ));
                        path_ok = false;
                    }

                    if !metadata_only && path_ok {
                        if !resolved.is_file() {
                            errors.push(format!(
                                "{prefix}.path does not exist or is not a regular file: {}",
                                joined.display()
                            ));
                        } else if let Some(exp_sha) = expected_sha {
                            match sha256_file(&resolved) {
                                Ok(actual_sha) => {
                                    checked_hashes += 1;
                                    if actual_sha != exp_sha {
                                        errors.push(format!(
                                            "{prefix}.sha256 mismatch for {}: expected {exp_sha}, got {actual_sha}",
                                            joined.display()
                                        ));
                                    }
                                }
                                Err(e) => {
                                    errors.push(format!("{prefix}.sha256 read error: {e}"));
                                }
                            }
                        }
                    }
                }
            }
        }
        _ => {
            errors.push("assets must be a non-empty list of asset objects".to_string());
        }
    }

    ManifestVerifyResult {
        ok: errors.is_empty(),
        schema,
        metadata_only,
        asset_count,
        checked_hashes,
        errors,
    }
}

#[must_use]
pub fn inspect_vault_dir(vault_dir: Option<&str>, vault_bin: Option<&str>) -> Value {
    let target = match vault_dir {
        Some(v) if !v.is_empty() => PathBuf::from(v),
        _ => default_vault_dir(),
    };
    let target_str = target.to_string_lossy().into_owned();
    let resolved = resolve_realpath_best_effort(&target);
    let resolved_str = resolved.to_string_lossy().into_owned();
    if is_in_nix_store(&target_str) || is_in_nix_store(&resolved_str) {
        return json!({
            "ok": false,
            "vault_dir": target_str,
            "error": format!("Refusing vault directory inside /nix/store/: {target_str} (resolved: {resolved_str})"),
        });
    }
    if let Some(marker) =
        find_secret_marker(&target_str).or_else(|| find_secret_marker(&resolved_str))
    {
        return json!({
            "ok": false,
            "vault_dir": target_str,
            "error": format!("Refusing vault directory containing secret marker '{marker}'"),
        });
    }

    let exists = target.is_dir();
    let mode: Value = if exists {
        fs::metadata(&target)
            .map(|m| Value::String(format_octal_mode(m.permissions().mode())))
            .unwrap_or(Value::Null)
    } else {
        Value::Null
    };

    let mut subdirs_map: Map<String, Value> = Map::new();
    let mut manifest_files: Vec<String> = Vec::new();
    let mut ordered_subs: BTreeMap<&str, Value> = BTreeMap::new();

    for sub in VAULT_SUBDIRS {
        let sp = target.join(sub);
        let sub_exists = sp.is_dir();
        let mut count: usize = 0;
        if sub_exists && let Ok(rd) = fs::read_dir(&sp) {
            let mut entries: Vec<String> = rd
                .filter_map(Result::ok)
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect();
            entries.sort();
            count = entries.len();
            if sub == "manifests" {
                for name in entries {
                    if name.ends_with(".json") {
                        manifest_files.push(sp.join(&name).to_string_lossy().into_owned());
                    }
                }
            }
        }
        ordered_subs.insert(
            sub,
            json!({
                "exists": sub_exists,
                "entry_count": count,
            }),
        );
    }
    for sub in VAULT_SUBDIRS {
        if let Some(v) = ordered_subs.remove(sub) {
            subdirs_map.insert(sub.to_string(), v);
        }
    }

    json!({
        "ok": true,
        "vault_dir": target_str,
        "exists": exists,
        "mode": mode,
        "onix_apple_vault_bin": vault_bin,
        "subdirectories": Value::Object(subdirs_map),
        "manifests": manifest_files,
        "policy": "zero-apple-binaries-in-nix-store; zero-fairplay-decryption",
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nix_store_detection_and_secret_markers() {
        assert!(is_in_nix_store("/nix/store"));
        assert!(is_in_nix_store("/nix/store/abc-foo/bar"));
        assert!(is_in_nix_store("/tmp/../nix/store/abc"));
        assert!(!is_in_nix_store("/var/lib/onix-vault"));

        assert_eq!(find_secret_marker("foo/password=123"), Some("password="));
        assert_eq!(
            find_secret_marker("-----BEGIN PRIVATE KEY-----"),
            Some("begin private key")
        );
        assert_eq!(find_secret_marker("/home/user/vault"), None);
    }

    #[test]
    fn sha256_validation_and_hashing() {
        let hex = sha256_bytes_hex(b"synthetic-byo-placeholder");
        assert!(is_valid_sha256_hex(&hex));
        assert!(!is_valid_sha256_hex(&hex.to_uppercase()));
        assert!(!is_valid_sha256_hex("deadbeef"));
    }

    #[test]
    fn init_and_verify_manifest_roundtrip() {
        let tmp = env::temp_dir().join(format!(
            "onix-vault-test-{}-{}",
            std::process::id(),
            onix_darwin_core::time::now_realtime_ns()
        ));
        let res = init_vault(&tmp).expect("init_vault");
        assert_eq!(res["ok"], Value::Bool(true));
        assert_eq!(res["mode"], Value::String("0o700".to_string()));
        assert!(tmp.join("README.md").is_file());

        let asset = tmp.join("ipsw/sample.bin");
        fs::write(&asset, b"hello-vault").expect("write asset");
        let sha = sha256_file(&asset).expect("sha");

        let manifest_path = tmp.join("manifests/good.json");
        let manifest = json!({
            "schema": MANIFEST_SCHEMA,
            "vault_root": tmp.to_string_lossy(),
            "assets": [{"kind": "ipsw", "path": "ipsw/sample.bin", "sha256": sha}],
            "non_claims": ["synthetic unit test"],
        });
        fs::write(&manifest_path, serde_json::to_string_pretty(&manifest).unwrap()).unwrap();

        let vr = verify_manifest(&manifest_path, false);
        assert!(vr.ok, "errors: {:?}", vr.errors);
        assert_eq!(vr.checked_hashes, 1);
        assert_eq!(vr.asset_count, 1);

        let vr_meta = verify_manifest(&manifest_path, true);
        assert!(vr_meta.ok);
        assert_eq!(vr_meta.checked_hashes, 0);

        let bad_manifest = tmp.join("manifests/bad.json");
        fs::write(
            &bad_manifest,
            serde_json::to_string(&json!({
                "schema": MANIFEST_SCHEMA,
                "assets": [{"path": "/nix/store/0000-bad/x", "sha256": sha}],
                "non_claims": ["test"],
            }))
            .unwrap(),
        )
        .unwrap();
        let vr_bad = verify_manifest(&bad_manifest, true);
        assert!(!vr_bad.ok);
        assert!(!vr_bad.errors.is_empty());

        let _ = fs::remove_dir_all(&tmp);
    }
}
