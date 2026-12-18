// SPDX-License-Identifier: Apache-2.0
//! GitHub release parsing, asset selection, safe zip/tar extraction, and
//! `install-github` / `install` subcommands.

use crate::catalog::{
    build_onix_build_app_cmd, build_onix_install_cmd, find_catalog_app, is_blocked_repo,
    load_catalog,
};
use crate::error::{
    CATALOG_SCHEMA, CatalogError, TempDir, VERSION, home_dir, normalize_path, resolve_onix_ios_bin,
    wildcard_match,
};
use crate::http::{download_asset, fetch_url, percent_decode, percent_encode};
use crate::macho::validate_simulator_app_bundle;
use crate::scaffold::scaffold_demo_project;
use flate2::read::GzDecoder;
use regex::Regex;
use serde_json::{Value, json};
use std::env;
use std::fs::{self, File};
use std::io::{self, Read};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

pub fn parse_github_spec(spec: &str) -> Result<Value, CatalogError> {
    static RE_REL: OnceLock<Regex> = OnceLock::new();
    static RE_URL: OnceLock<Regex> = OnceLock::new();
    static RE_SLUG: OnceLock<Regex> = OnceLock::new();

    let re_rel = RE_REL.get_or_init(|| {
        Regex::new(r"(?i)^https?://github\.com/([^/\s]+)/([^/\s]+)/releases/tag/([^/\s?#]+)(?:[/?#].*)?$")
            .expect("valid release regex")
    });
    let re_url = RE_URL.get_or_init(|| {
        Regex::new(r"(?i)^https?://github\.com/([^/\s]+)/([^/\s@#?]+?)(?:\.git)?(?:@([^\s?#]+))?(?:[/?#].*)?$")
            .expect("valid url regex")
    });
    let re_slug = RE_SLUG.get_or_init(|| {
        Regex::new(r"^([A-Za-z0-9_.-]+)/([A-Za-z0-9_.-]+?)(?:\.git)?(?:@([^\s]+))?$")
            .expect("valid slug regex")
    });

    let raw = spec.trim();
    let (owner, repo, tag): (String, String, Option<String>) =
        if let Some(caps) = re_rel.captures(raw) {
            (
                caps[1].to_string(),
                caps[2].to_string(),
                Some(percent_decode(&caps[3])),
            )
        } else if let Some(caps) = re_url.captures(raw) {
            (
                caps[1].to_string(),
                caps[2].to_string(),
                caps.get(3).map(|m| m.as_str().to_string()),
            )
        } else if let Some(caps) = re_slug.captures(raw) {
            (
                caps[1].to_string(),
                caps[2].to_string(),
                caps.get(3).map(|m| m.as_str().to_string()),
            )
        } else {
            return Err(CatalogError::new(
                format!(
                    "Invalid GitHub target '{spec}'. Expected OWNER/REPO[@TAG] or https://github.com/OWNER/REPO"
                ),
                2,
            ));
        };

    if is_blocked_repo(&owner, &repo) {
        return Err(CatalogError::new(
            format!(
                "Refusing unlicensed blocked repository '{owner}/{repo}' (see LICENSES/FIREWALL.md)."
            ),
            2,
        ));
    }

    let repo_url = format!("https://github.com/{owner}/{repo}");
    let api_url = match &tag {
        Some(t) => format!(
            "https://api.github.com/repos/{owner}/{repo}/releases/tags/{}",
            percent_encode(t)
        ),
        None => format!("https://api.github.com/repos/{owner}/{repo}/releases/latest"),
    };

    Ok(json!({
        "spec": raw,
        "owner": owner,
        "repo": repo,
        "tag": tag,
        "repo_url": repo_url,
        "api_url": api_url,
    }))
}

pub fn load_release_metadata(
    target: &Value,
    release_json_path: Option<&str>,
) -> Result<Value, CatalogError> {
    if let Some(path) = release_json_path {
        let raw = fs::read_to_string(path).map_err(|e| {
            CatalogError::new(format!("Failed to read --release-json '{path}': {e}"), 2)
        })?;
        let data: Value = serde_json::from_str(&raw).map_err(|e| {
            CatalogError::new(format!("Failed to read --release-json '{path}': {e}"), 2)
        })?;
        if let Some(arr) = data.as_array() {
            if let Some(tag) = target["tag"].as_str() {
                for item in arr {
                    if item.is_object() && item.get("tag_name").and_then(Value::as_str) == Some(tag) {
                        return Ok(item.clone());
                    }
                }
                return Err(CatalogError::new(
                    format!("Tag '{tag}' not found in release JSON '{path}'"),
                    1,
                ));
            }
            for item in arr {
                if item.is_object()
                    && !item.get("draft").and_then(Value::as_bool).unwrap_or(false)
                {
                    return Ok(item.clone());
                }
            }
            return Err(CatalogError::new(
                format!("No usable release found in '{path}'"),
                1,
            ));
        }
        if !data.is_object() {
            return Err(CatalogError::new(
                format!("Invalid release JSON in '{path}': expected object or array"),
                2,
            ));
        }
        return Ok(data);
    }

    let api_url = target["api_url"].as_str().unwrap_or("");
    let mut headers = vec![
        (
            "Accept".to_string(),
            "application/vnd.github+json".to_string(),
        ),
        ("User-Agent".to_string(), format!("onix-ios-catalog/{VERSION}")),
    ];
    let token = env::var("GITHUB_TOKEN")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| env::var("GH_TOKEN").ok().filter(|s| !s.is_empty()));
    if let Some(tok) = token {
        headers.push(("Authorization".to_string(), format!("Bearer {tok}")));
    }

    let resp = fetch_url(api_url, &headers, 30).map_err(|e| {
        CatalogError::new(
            format!("Failed to query GitHub Releases API ({api_url}): {}", e.message),
            1,
        )
    })?;

    if resp.status == 404 {
        return Ok(json!({
            "tag_name": target["tag"],
            "assets": [],
            "_http_status": 404,
        }));
    }
    if !(200..300).contains(&resp.status) {
        return Err(CatalogError::new(
            format!(
                "GitHub Releases API returned HTTP {} for {}: {}",
                resp.status, api_url, resp.reason
            ),
            1,
        ));
    }
    serde_json::from_slice(&resp.body).map_err(|e| {
        CatalogError::new(
            format!("Failed to parse GitHub Releases API response ({api_url}): {e}"),
            1,
        )
    })
}

fn supported_asset_kind(name_lower: &str) -> Option<&'static str> {
    if name_lower.ends_with(".app.zip") {
        Some("app-zip")
    } else if name_lower.ends_with(".app.tar.gz") || name_lower.ends_with(".app.tgz") {
        Some("app-tar-gz")
    } else if name_lower.ends_with(".ipa") {
        Some("ipa")
    } else if name_lower.ends_with(".zip") {
        Some("zip")
    } else if name_lower.ends_with(".tar.gz") || name_lower.ends_with(".tgz") {
        Some("tar-gz")
    } else {
        None
    }
}

pub fn score_release_asset(asset: &Value, asset_pattern: Option<&str>) -> (i32, String) {
    let name = asset.get("name").and_then(Value::as_str).unwrap_or("");
    let low = name.to_ascii_lowercase();
    let Some(kind) = supported_asset_kind(&low) else {
        return (-1000, "unsupported_extension".to_string());
    };

    const DISQUALIFIERS: &[&str] = &[
        "macos",
        "darwin-amd64",
        "darwin-arm64",
        "osx",
        "linux",
        "windows",
        "win32",
        "win64",
        "android",
        "tvos",
        "watchos",
        "visionos",
        "dsym",
        "symbols",
        "source",
        "checksum",
    ];
    const SIM_TOKENS: &[&str] = &[
        "simulator",
        "iphonesimulator",
        "iossimulator",
        "sim-arm64",
        "sim_arm64",
        "-sim.",
        "_sim.",
    ];
    const IOS_TOKENS: &[&str] = &["ios", "ipad", "ipados", "iphone"];

    let is_sim = SIM_TOKENS.iter().any(|tok| low.contains(tok));
    let is_ios = IOS_TOKENS.iter().any(|tok| low.contains(tok));

    if let Some(pat) = asset_pattern {
        let matched = wildcard_match(name, pat) || wildcard_match(&low, &pat.to_ascii_lowercase());
        if !matched {
            return (-900, "pattern_mismatch".to_string());
        }
    }

    if DISQUALIFIERS.iter().any(|bad| low.contains(bad)) && !is_sim {
        return (-500, "non_ios_platform_asset".to_string());
    }

    let mut score = 0i32;
    let mut reasons: Vec<&str> = Vec::new();

    if is_sim {
        score += 120;
        reasons.push("simulator_name");
    }
    match kind {
        "app-zip" => {
            score += 60;
            reasons.push("app_zip");
        }
        "app-tar-gz" => {
            score += 55;
            reasons.push("app_tar_gz");
        }
        "ipa" => {
            score += 45;
            reasons.push("ipa");
        }
        "zip" | "tar-gz" => {
            if is_sim || is_ios {
                score += 20;
                reasons.push("archive_ios");
            } else if asset_pattern.is_some() {
                score += 15;
                reasons.push("archive_pattern");
            } else {
                return (-200, "generic_non_ios_archive".to_string());
            }
        }
        _ => {}
    }

    if is_ios {
        score += 20;
        reasons.push("ios_name");
    }
    if low.contains("arm64") || low.contains("universal") {
        score += 10;
        reasons.push("arm64");
    }
    if low.contains("device") && !is_sim {
        score -= 25;
        reasons.push("device_hint_penalty");
    }
    if asset_pattern.is_some() {
        score += 30;
        reasons.push("asset_pattern_match");
    }

    (score, reasons.join("+"))
}

pub fn select_release_asset(
    release: &Value,
    asset_pattern: Option<&str>,
) -> (Option<Value>, Vec<Value>) {
    let raw_assets = release
        .get("assets")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut evaluated: Vec<Value> = Vec::new();
    let mut best_score = 0i32;
    let mut best_asset: Option<Value> = None;

    for asset in raw_assets {
        if !asset.is_object() {
            continue;
        }
        let name = asset
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let url = asset
            .get("browser_download_url")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let (score, reason) = score_release_asset(&asset, asset_pattern);
        evaluated.push(json!({
            "name": name,
            "size": asset.get("size").cloned().unwrap_or(Value::Null),
            "download_url": url,
            "score": score,
            "reason": reason,
        }));
        if score > 0 && !url.is_empty() {
            let replace = match &best_asset {
                None => true,
                Some(prev) => {
                    let prev_name = prev
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_ascii_lowercase();
                    score > best_score || (score == best_score && name.to_ascii_lowercase() < prev_name)
                }
            };
            if replace {
                best_score = score;
                best_asset = Some(asset);
            }
        }
    }

    (best_asset, evaluated)
}

fn ensure_within_dir(dest_real: &Path, candidate: &Path, label: &str) -> Result<PathBuf, CatalogError> {
    let norm = normalize_path(candidate);
    if norm != dest_real && !norm.starts_with(dest_real) {
        return Err(CatalogError::new(format!("Refusing unsafe {label}"), 1));
    }
    Ok(norm)
}

pub fn safe_extract_zip(archive_path: &Path, dest_dir: &Path) -> Result<(), CatalogError> {
    let dest_real = fs::canonicalize(dest_dir).map_err(|e| {
        CatalogError::new(
            format!("Failed to resolve extract dir '{}': {e}", dest_dir.display()),
            1,
        )
    })?;
    let file = File::open(archive_path).map_err(|e| {
        CatalogError::new(
            format!("Failed to open zip archive '{}': {e}", archive_path.display()),
            1,
        )
    })?;
    let mut archive = zip::ZipArchive::new(file).map_err(|e| {
        CatalogError::new(
            format!("Failed to parse zip archive '{}': {e}", archive_path.display()),
            1,
        )
    })?;

    // Validate all paths before extracting anything
    for i in 0..archive.len() {
        let entry = archive.by_index(i).map_err(|e| {
            CatalogError::new(format!("Failed reading zip entry {i}: {e}"), 1)
        })?;
        let name = entry.name();
        if Path::new(name).is_absolute() {
            return Err(CatalogError::new(
                format!("Refusing unsafe zip member path: {name}"),
                1,
            ));
        }
        ensure_within_dir(&dest_real, &dest_real.join(name), &format!("zip member path: {name}"))?;
    }

    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).map_err(|e| {
            CatalogError::new(format!("Failed reading zip entry {i}: {e}"), 1)
        })?;
        let name = entry.name().to_string();
        let target = normalize_path(&dest_real.join(&name));
        if entry.is_dir() || name.ends_with('/') {
            fs::create_dir_all(&target).map_err(|e| {
                CatalogError::new(format!("Failed creating directory '{}': {e}", target.display()), 1)
            })?;
        } else {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent).map_err(|e| {
                    CatalogError::new(
                        format!("Failed creating directory '{}': {e}", parent.display()),
                        1,
                    )
                })?;
            }
            let mut out = File::create(&target).map_err(|e| {
                CatalogError::new(format!("Failed creating file '{}': {e}", target.display()), 1)
            })?;
            io::copy(&mut entry, &mut out).map_err(|e| {
                CatalogError::new(format!("Failed extracting '{name}': {e}"), 1)
            })?;
            if let Some(mode) = entry.unix_mode() {
                let perms = fs::Permissions::from_mode(mode & 0o777);
                let _ = fs::set_permissions(&target, perms);
            }
        }
    }
    Ok(())
}

fn ensure_ancestors_within_disk(
    dest_real: &Path,
    target: &Path,
    label: &str,
) -> Result<(), CatalogError> {
    let norm = ensure_within_dir(dest_real, target, label)?;
    let rel = norm
        .strip_prefix(dest_real)
        .map_err(|_| CatalogError::new(format!("Refusing unsafe {label}"), 1))?;
    let mut cur = dest_real.to_path_buf();
    let comps: Vec<_> = rel.components().collect();
    for (i, comp) in comps.iter().enumerate() {
        cur.push(comp.as_os_str());
        let is_last = i + 1 == comps.len();
        if let Ok(meta) = fs::symlink_metadata(&cur) {
            if meta.file_type().is_symlink() {
                if !is_last {
                    let resolved = fs::canonicalize(&cur).map_err(|_| {
                        CatalogError::new(
                            format!(
                                "Refusing unsafe {label}: traverses dangling or escaping symlink '{}'",
                                cur.display()
                            ),
                            1,
                        )
                    })?;
                    if resolved != dest_real && !resolved.starts_with(dest_real) {
                        return Err(CatalogError::new(
                            format!("Refusing unsafe {label}: parent symlink escapes extract dir"),
                            1,
                        ));
                    }
                } else if let Ok(resolved) = fs::canonicalize(&cur)
                    && resolved != dest_real
                    && !resolved.starts_with(dest_real)
                {
                    return Err(CatalogError::new(
                        format!("Refusing unsafe {label}: existing symlink escapes extract dir"),
                        1,
                    ));
                }
            } else if !is_last {
                let resolved = fs::canonicalize(&cur).map_err(|e| {
                    CatalogError::new(
                        format!("Failed resolving parent '{}': {e}", cur.display()),
                        1,
                    )
                })?;
                if resolved != dest_real && !resolved.starts_with(dest_real) {
                    return Err(CatalogError::new(
                        format!("Refusing unsafe {label}: parent escapes extract dir"),
                        1,
                    ));
                }
            }
        }
    }
    Ok(())
}

fn extract_tar_reader<R: Read>(reader: R, dest_real: &Path) -> Result<(), CatalogError> {
    let mut archive = tar::Archive::new(reader);
    let entries = archive.entries().map_err(|e| {
        CatalogError::new(format!("Failed reading tar archive entries: {e}"), 1)
    })?;
    for entry_res in entries {
        let mut entry = entry_res.map_err(|e| {
            CatalogError::new(format!("Failed reading tar entry: {e}"), 1)
        })?;
        let path_cow = entry.path().map_err(|e| {
            CatalogError::new(format!("Invalid tar entry path: {e}"), 1)
        })?;
        let rel_path = path_cow.into_owned();
        if rel_path.is_absolute() {
            return Err(CatalogError::new(
                format!("Refusing unsafe tar member path: {}", rel_path.display()),
                1,
            ));
        }
        let label = format!("tar member path: {}", rel_path.display());
        let target = ensure_within_dir(dest_real, &dest_real.join(&rel_path), &label)?;
        ensure_ancestors_within_disk(dest_real, &target, &label)?;

        // Create parent dirs (after ancestor check) and canonicalize the real parent on disk
        // so chained symlinks (e.g. `a/b -> ..` then `a/b/c -> ..`) cannot escape `dest_real`.
        let real_target = if target == dest_real {
            dest_real.to_path_buf()
        } else {
            let parent = target.parent().unwrap_or(dest_real);
            fs::create_dir_all(parent).map_err(|e| {
                CatalogError::new(
                    format!("Failed creating directory '{}': {e}", parent.display()),
                    1,
                )
            })?;
            let parent_real = fs::canonicalize(parent).map_err(|e| {
                CatalogError::new(
                    format!("Failed canonicalizing parent '{}': {e}", parent.display()),
                    1,
                )
            })?;
            if parent_real != dest_real && !parent_real.starts_with(dest_real) {
                return Err(CatalogError::new(
                    format!(
                        "Refusing unsafe tar member path (escaped parent): {}",
                        rel_path.display()
                    ),
                    1,
                ));
            }
            let fname = target.file_name().ok_or_else(|| {
                CatalogError::new(
                    format!("Refusing unsafe tar member path: {}", rel_path.display()),
                    1,
                )
            })?;
            parent_real.join(fname)
        };

        let entry_type = entry.header().entry_type();
        if entry_type.is_symlink() {
            let link = entry
                .link_name()
                .map_err(|e| CatalogError::new(format!("Invalid tar symlink target: {e}"), 1))?
                .ok_or_else(|| {
                    CatalogError::new(
                        format!("Refusing tar symlink without target: {}", rel_path.display()),
                        1,
                    )
                })?;
            if link.is_absolute() {
                return Err(CatalogError::new(
                    format!(
                        "Refusing unsafe absolute tar symlink: {} -> {}",
                        rel_path.display(),
                        link.display()
                    ),
                    1,
                ));
            }
            let real_parent = real_target.parent().unwrap_or(dest_real);
            let resolved = real_parent.join(link.as_ref());
            let sym_label = format!(
                "tar symlink: {} -> {}",
                rel_path.display(),
                resolved.display()
            );
            ensure_ancestors_within_disk(dest_real, &resolved, &sym_label)?;
        } else if entry_type.is_hard_link() {
            let link = entry
                .link_name()
                .map_err(|e| CatalogError::new(format!("Invalid tar hardlink target: {e}"), 1))?
                .ok_or_else(|| {
                    CatalogError::new(
                        format!(
                            "Refusing tar hardlink without target: {}",
                            rel_path.display()
                        ),
                        1,
                    )
                })?;
            if link.is_absolute() {
                return Err(CatalogError::new(
                    format!(
                        "Refusing unsafe absolute tar hardlink: {} -> {}",
                        rel_path.display(),
                        link.display()
                    ),
                    1,
                ));
            }
            // Tar hardlink targets are always relative to the archive root (`dest_real`),
            // NOT `target.parent()`.
            let resolved = dest_real.join(link.as_ref());
            let hl_label = format!(
                "tar hardlink: {} -> {}",
                rel_path.display(),
                resolved.display()
            );
            ensure_ancestors_within_disk(dest_real, &resolved, &hl_label)?;
        }

        if real_target == dest_real && entry_type.is_dir() {
            continue;
        }
        entry.unpack(&real_target).map_err(|e| {
            CatalogError::new(
                format!("Failed extracting tar entry '{}': {e}", rel_path.display()),
                1,
            )
        })?;
    }
    Ok(())
}

pub fn safe_extract_tar(archive_path: &Path, dest_dir: &Path) -> Result<(), CatalogError> {
    let dest_real = fs::canonicalize(dest_dir).map_err(|e| {
        CatalogError::new(
            format!("Failed to resolve extract dir '{}': {e}", dest_dir.display()),
            1,
        )
    })?;
    let mut probe = File::open(archive_path).map_err(|e| {
        CatalogError::new(
            format!("Failed to open tar archive '{}': {e}", archive_path.display()),
            1,
        )
    })?;
    let mut magic = [0u8; 2];
    let n = probe.read(&mut magic).unwrap_or(0);
    drop(probe);

    let file = File::open(archive_path).map_err(|e| {
        CatalogError::new(
            format!("Failed to reopen tar archive '{}': {e}", archive_path.display()),
            1,
        )
    })?;
    if n == 2 && magic == [0x1f, 0x8b] {
        extract_tar_reader(GzDecoder::new(file), &dest_real)
    } else {
        extract_tar_reader(file, &dest_real)
    }
}

pub fn find_app_bundle(extract_dir: &Path) -> Result<PathBuf, CatalogError> {
    let payload_dir = extract_dir.join("Payload");
    if payload_dir.is_dir()
        && let Ok(entries) = fs::read_dir(&payload_dir)
    {
        let mut names: Vec<String> = entries
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        for entry in names {
            let cand = payload_dir.join(&entry);
            if entry.ends_with(".app") && cand.is_dir() && cand.join("Info.plist").is_file() {
                return Ok(cand);
            }
        }
    }

    let mut matches: Vec<PathBuf> = Vec::new();
    walk_find_apps(extract_dir, &mut matches);
    if let Some(first) = matches.into_iter().next() {
        return Ok(first);
    }
    Err(CatalogError::new(
        format!(
            "No .app bundle with Info.plist found after extracting archive in {}",
            extract_dir.display()
        ),
        1,
    ))
}

fn walk_find_apps(dir: &Path, matches: &mut Vec<PathBuf>) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    let mut subdirs: Vec<(String, PathBuf)> = rd
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            // Use symlink_metadata so symlinks (including cyclic `loop -> .`) are never recursed into.
            if fs::symlink_metadata(&p).is_ok_and(|m| m.file_type().is_dir()) {
                Some((e.file_name().to_string_lossy().into_owned(), p))
            } else {
                None
            }
        })
        .collect();
    subdirs.sort_by(|a, b| a.0.cmp(&b.0));

    for (name, path) in subdirs {
        if name == "__MACOSX" {
            continue;
        }
        if name.ends_with(".app")
            && fs::symlink_metadata(path.join("Info.plist")).is_ok_and(|m| m.file_type().is_file())
        {
            matches.push(path);
            continue;
        }
        walk_find_apps(&path, matches);
    }
}

pub fn extract_app_from_archive(
    archive_path: &Path,
    extract_dir: &Path,
) -> Result<PathBuf, CatalogError> {
    let low = archive_path.to_string_lossy().to_ascii_lowercase();
    if low.ends_with(".ipa") || low.ends_with(".zip") {
        safe_extract_zip(archive_path, extract_dir)?;
    } else if low.ends_with(".tar.gz") || low.ends_with(".tgz") {
        safe_extract_tar(archive_path, extract_dir)?;
    } else {
        return Err(CatalogError::new(
            format!("Unsupported archive format: {}", archive_path.display()),
            1,
        ));
    }
    find_app_bundle(extract_dir)
}

pub struct InstallGithubOpts<'a> {
    pub target_spec: &'a str,
    pub asset_pattern: Option<&'a str>,
    pub onix_ios_bin: &'a str,
    pub device: &'a str,
    pub scheme: Option<&'a str>,
    pub build_fallback: bool,
    pub run: bool,
    pub dry_run: bool,
    pub release_json: Option<&'a str>,
    pub json_output: bool,
    pub catalog_id: Option<&'a str>,
}

pub fn execute_install_github(opts: &InstallGithubOpts<'_>) -> Result<i32, CatalogError> {
    let target = parse_github_spec(opts.target_spec)?;
    let release = load_release_metadata(&target, opts.release_json)?;
    let (selected_asset, evaluated) = select_release_asset(&release, opts.asset_pattern);
    let release_tag = release
        .get("tag_name")
        .filter(|v| !v.is_null())
        .cloned()
        .unwrap_or_else(|| target["tag"].clone());

    if let Some(asset) = selected_asset {
        let asset_name = asset["name"].as_str().unwrap_or("").to_string();
        let download_url = asset["browser_download_url"]
            .as_str()
            .unwrap_or("")
            .to_string();
        if opts.dry_run {
            let plan = json!({
                "ok": true,
                "schema": CATALOG_SCHEMA,
                "action": "install-github",
                "dry_run": true,
                "strategy": "release-asset",
                "catalog_id": opts.catalog_id,
                "target": target,
                "release_tag": release_tag,
                "selected_asset": {
                    "name": asset_name,
                    "size": asset.get("size").cloned().unwrap_or(Value::Null),
                    "download_url": download_url,
                },
                "evaluated_assets": evaluated,
                "device": opts.device,
                "run": opts.run,
                "install_command_template": build_onix_install_cmd(
                    opts.onix_ios_bin,
                    "<EXTRACTED_APP_BUNDLE>",
                    opts.device,
                    if opts.run { Some("<BUNDLE_ID>") } else { None },
                    opts.run,
                ),
            });
            println!(
                "{}",
                serde_json::to_string_pretty(&plan).expect("serialize json")
            );
            return Ok(0);
        }

        let tmp = TempDir::new("onix-ios-catalog-")?;
        let archive_path = tmp.path().join(&asset_name);
        let extract_dir = tmp.path().join("extracted");
        fs::create_dir_all(&extract_dir).map_err(|e| {
            CatalogError::new(format!("Failed to create extract directory: {e}"), 1)
        })?;
        download_asset(&download_url, &archive_path)?;
        let app_bundle = extract_app_from_archive(&archive_path, &extract_dir)?;
        let validation = validate_simulator_app_bundle(&app_bundle)?;

        let bid_opt = validation["bundle_id"].as_str().filter(|s| !s.is_empty());
        let install_cmd = build_onix_install_cmd(
            opts.onix_ios_bin,
            &app_bundle.to_string_lossy(),
            opts.device,
            bid_opt,
            opts.run,
        );
        let status = Command::new(&install_cmd[0])
            .args(&install_cmd[1..])
            .status()
            .map_err(|e| {
                CatalogError::new(
                    format!("Failed to run '{}': {e}", install_cmd.join(" ")),
                    1,
                )
            })?;
        let code = status.code().unwrap_or(1);
        if !status.success() {
            return Err(CatalogError::new(
                format!(
                    "onix-ios install failed with exit code {code}: {}",
                    install_cmd.join(" ")
                ),
                code,
            ));
        }

        let result = json!({
            "ok": true,
            "schema": CATALOG_SCHEMA,
            "action": "install-github",
            "dry_run": false,
            "strategy": "release-asset",
            "catalog_id": opts.catalog_id,
            "target": target,
            "release_tag": release_tag,
            "selected_asset": {
                "name": asset_name,
                "download_url": download_url,
            },
            "validation": {
                "bundle_id": validation["bundle_id"],
                "bundle_name": validation["bundle_name"],
                "bundle_version": validation["bundle_version"],
                "platform": validation["platform"],
                "cryptid": validation["cryptid"],
                "arches": validation["arches"],
            },
            "device": opts.device,
            "run": opts.run,
            "command": install_cmd,
        });
        if opts.json_output {
            println!(
                "{}",
                serde_json::to_string_pretty(&result).expect("serialize json")
            );
        } else {
            println!(
                "Installed {} ({}) from {} onto {}.",
                validation["bundle_name"].as_str().unwrap_or(""),
                validation["bundle_id"].as_str().unwrap_or(""),
                asset_name,
                opts.device
            );
        }
        return Ok(0);
    }

    if opts.build_fallback {
        let build_cmd = build_onix_build_app_cmd(
            opts.onix_ios_bin,
            target["repo_url"].as_str().unwrap_or(""),
            opts.device,
            opts.scheme,
            opts.run,
        );
        if opts.dry_run {
            let plan = json!({
                "ok": true,
                "schema": CATALOG_SCHEMA,
                "action": "install-github",
                "dry_run": true,
                "strategy": "build-fallback",
                "fallback_reason": "no_compatible_simulator_asset",
                "catalog_id": opts.catalog_id,
                "target": target,
                "release_tag": release_tag,
                "selected_asset": Value::Null,
                "evaluated_assets": evaluated,
                "device": opts.device,
                "scheme": opts.scheme,
                "run": opts.run,
                "command": build_cmd,
            });
            println!(
                "{}",
                serde_json::to_string_pretty(&plan).expect("serialize json")
            );
            return Ok(0);
        }

        let status = Command::new(&build_cmd[0])
            .args(&build_cmd[1..])
            .status()
            .map_err(|e| {
                CatalogError::new(
                    format!("Failed to run '{}': {e}", build_cmd.join(" ")),
                    1,
                )
            })?;
        let code = status.code().unwrap_or(1);
        if !status.success() {
            return Err(CatalogError::new(
                format!("onix-ios build-app fallback failed with exit code {code}"),
                code,
            ));
        }

        let result = json!({
            "ok": true,
            "schema": CATALOG_SCHEMA,
            "action": "install-github",
            "dry_run": false,
            "strategy": "build-fallback",
            "catalog_id": opts.catalog_id,
            "target": target,
            "device": opts.device,
            "scheme": opts.scheme,
            "run": opts.run,
            "command": build_cmd,
        });
        if opts.json_output {
            println!(
                "{}",
                serde_json::to_string_pretty(&result).expect("serialize json")
            );
        }
        return Ok(0);
    }

    Err(CatalogError::with_details(
        format!(
            "No compatible unencrypted simulator .app.zip/.ipa release asset found for {}/{} \
             (evaluated {} asset(s)). Re-run with --build-fallback to build from source via `onix-ios build-app`.",
            target["owner"].as_str().unwrap_or(""),
            target["repo"].as_str().unwrap_or(""),
            evaluated.len()
        ),
        1,
        json!({"evaluated_assets": evaluated}),
    ))
}

pub struct InstallGithubArgs {
    pub target: String,
    pub asset_pattern: Option<String>,
    pub onix_ios_bin: Option<String>,
    pub device: String,
    pub scheme: Option<String>,
    pub build_fallback: bool,
    pub run: bool,
    pub dry_run: bool,
    pub release_json: Option<String>,
    pub json: bool,
}

pub fn cmd_install_github(args: &InstallGithubArgs) -> Result<i32, CatalogError> {
    let onix_ios_bin = resolve_onix_ios_bin(args.onix_ios_bin.as_deref());
    execute_install_github(&InstallGithubOpts {
        target_spec: &args.target,
        asset_pattern: args.asset_pattern.as_deref(),
        onix_ios_bin: &onix_ios_bin,
        device: &args.device,
        scheme: args.scheme.as_deref(),
        build_fallback: args.build_fallback,
        run: args.run,
        dry_run: args.dry_run,
        release_json: args.release_json.as_deref(),
        json_output: args.json || args.dry_run,
        catalog_id: None,
    })
}

pub struct InstallArgs {
    pub catalog: Option<String>,
    pub catalog_id: String,
    pub device: String,
    pub onix_ios_bin: Option<String>,
    pub asset_pattern: Option<String>,
    pub release_json: Option<String>,
    pub build_fallback: bool,
    pub run: bool,
    pub dry_run: bool,
    pub json: bool,
}

pub fn cmd_install(args: &InstallArgs) -> Result<i32, CatalogError> {
    let (_path, doc) = load_catalog(args.catalog.as_deref())?;
    let app = find_catalog_app(&doc, &args.catalog_id)?;
    let onix_ios_bin = resolve_onix_ios_bin(args.onix_ios_bin.as_deref());
    let device = &args.device;
    let run = args.run;
    let dry_run = args.dry_run;
    let app_id = app["id"].as_str().unwrap_or("");
    let app_scheme = app["scheme"].as_str().unwrap_or("");
    let app_repo = app["repo"].as_str().unwrap_or("");
    let app_bundle_id = app["bundle_id"].as_str().unwrap_or("");
    let app_method = app["build_method"].as_str().unwrap_or("");
    let is_builtin = app
        .get("builtin_template")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    if is_builtin {
        let cache_root = env::var("XDG_CACHE_HOME")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home_dir().join(".cache"));
        let demo_dir = cache_root
            .join("onix-ios-catalog")
            .join("demos")
            .join(app_scheme);
        let demo_dir_str = demo_dir.to_string_lossy().into_owned();
        let build_cmd =
            build_onix_build_app_cmd(&onix_ios_bin, &demo_dir_str, device, Some(app_scheme), run);
        if dry_run {
            let payload = json!({
                "ok": true,
                "schema": CATALOG_SCHEMA,
                "action": "install",
                "dry_run": true,
                "strategy": "builtin-scaffold-build",
                "catalog_id": app_id,
                "app": app,
                "scaffold_dir": demo_dir_str,
                "device": device,
                "run": run,
                "command": build_cmd,
            });
            println!(
                "{}",
                serde_json::to_string_pretty(&payload).expect("serialize json")
            );
            return Ok(0);
        }

        scaffold_demo_project(&demo_dir_str, Some(app_scheme), Some(app_bundle_id), true)?;
        let status = Command::new(&build_cmd[0])
            .args(&build_cmd[1..])
            .status()
            .map_err(|e| {
                CatalogError::new(
                    format!("Failed to run '{}': {e}", build_cmd.join(" ")),
                    1,
                )
            })?;
        let code = status.code().unwrap_or(1);
        if !status.success() {
            return Err(CatalogError::new(
                format!("onix-ios build-app failed with exit code {code}"),
                code,
            ));
        }
        if args.json {
            let payload = json!({
                "ok": true,
                "schema": CATALOG_SCHEMA,
                "action": "install",
                "dry_run": false,
                "strategy": "builtin-scaffold-build",
                "catalog_id": app_id,
                "scaffold_dir": demo_dir_str,
                "command": build_cmd,
            });
            println!(
                "{}",
                serde_json::to_string_pretty(&payload).expect("serialize json")
            );
        }
        return Ok(0);
    }

    if app_method == "release-zip" || args.release_json.is_some() {
        let effective_pattern = args
            .asset_pattern
            .as_deref()
            .or_else(|| app.get("asset_pattern").and_then(Value::as_str));
        if dry_run && args.release_json.is_none() {
            let target = parse_github_spec(app_repo)?;
            let build_cmd =
                build_onix_build_app_cmd(&onix_ios_bin, app_repo, device, Some(app_scheme), run);
            let payload = json!({
                "ok": true,
                "schema": CATALOG_SCHEMA,
                "action": "install",
                "dry_run": true,
                "strategy": "release-zip-with-build-fallback",
                "catalog_id": app_id,
                "app": app,
                "target": target,
                "asset_pattern": effective_pattern,
                "fallback_command": build_cmd,
                "device": device,
                "run": run,
            });
            println!(
                "{}",
                serde_json::to_string_pretty(&payload).expect("serialize json")
            );
            return Ok(0);
        }

        return execute_install_github(&InstallGithubOpts {
            target_spec: app_repo,
            asset_pattern: effective_pattern,
            onix_ios_bin: &onix_ios_bin,
            device,
            scheme: Some(app_scheme),
            build_fallback: true,
            run,
            dry_run,
            release_json: args.release_json.as_deref(),
            json_output: args.json || dry_run,
            catalog_id: Some(app_id),
        });
    }

    let _allow_fallback = args.build_fallback;
    let build_cmd =
        build_onix_build_app_cmd(&onix_ios_bin, app_repo, device, Some(app_scheme), run);
    if dry_run {
        let payload = json!({
            "ok": true,
            "schema": CATALOG_SCHEMA,
            "action": "install",
            "dry_run": true,
            "strategy": "build-app",
            "catalog_id": app_id,
            "app": app,
            "device": device,
            "scheme": app_scheme,
            "run": run,
            "command": build_cmd,
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&payload).expect("serialize json")
        );
        return Ok(0);
    }

    let status = Command::new(&build_cmd[0])
        .args(&build_cmd[1..])
        .status()
        .map_err(|e| {
            CatalogError::new(
                format!("Failed to run '{}': {e}", build_cmd.join(" ")),
                1,
            )
        })?;
    let code = status.code().unwrap_or(1);
    if !status.success() {
        return Err(CatalogError::new(
            format!("onix-ios build-app failed with exit code {code}"),
            code,
        ));
    }
    if args.json {
        let payload = json!({
            "ok": true,
            "schema": CATALOG_SCHEMA,
            "action": "install",
            "dry_run": false,
            "strategy": "build-app",
            "catalog_id": app_id,
            "command": build_cmd,
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&payload).expect("serialize json")
        );
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn test_parse_github_spec_variants_and_firewall() {
        let s1 = parse_github_spec("owner/demo@v1.2.3").expect("slug");
        assert_eq!(s1["owner"], "owner");
        assert_eq!(s1["repo"], "demo");
        assert_eq!(s1["tag"], "v1.2.3");
        assert_eq!(
            s1["api_url"],
            "https://api.github.com/repos/owner/demo/releases/tags/v1.2.3"
        );

        let s2 = parse_github_spec("https://github.com/owner/demo/releases/tag/v2.0%2B1")
            .expect("release url");
        assert_eq!(s2["tag"], "v2.0+1");

        let blocked = parse_github_spec("vinitjogani/runway").expect_err("blocked");
        assert!(blocked.message.to_ascii_lowercase().contains("blocked"));
    }

    #[test]
    fn test_select_release_asset_prefers_simulator_zip() {
        let rel = json!({
            "tag_name": "v1.0",
            "assets": [
                {"name": "App-macOS.dmg", "browser_download_url": "https://example.invalid/a.dmg"},
                {"name": "App-iOS-Device.ipa", "browser_download_url": "https://example.invalid/d.ipa"},
                {"name": "App-iOS-Simulator.app.zip", "browser_download_url": "https://example.invalid/s.zip"}
            ]
        });
        let (best, evals) = select_release_asset(&rel, None);
        assert_eq!(evals.len(), 3);
        assert_eq!(best.expect("best")["name"], "App-iOS-Simulator.app.zip");
    }

    #[test]
    fn test_safe_extract_zip_rejects_traversal() {
        let tmp = TempDir::new("onix-zip-trav-").expect("tmp");
        let zip_path = tmp.path().join("evil.zip");
        {
            let file = File::create(&zip_path).expect("create");
            let mut zw = zip::ZipWriter::new(file);
            let opts = zip::write::SimpleFileOptions::default();
            zw.start_file("../escape.txt", opts).expect("start");
            zw.write_all(b"evil").expect("write");
            zw.finish().expect("finish");
        }
        let dest = tmp.path().join("out");
        fs::create_dir_all(&dest).expect("mkdir");
        let err = safe_extract_zip(&zip_path, &dest).expect_err("must reject traversal");
        assert!(err.message.contains("unsafe zip member"));
    }

    #[test]
    fn test_safe_extract_tar_blocks_chained_symlink_escape_and_bad_hardlink() {
        let tmp = TempDir::new("onix-tar-sec-").expect("tmp");

        // 1. Chained symlink escape: `a/b -> ..` (resolves to dest_real), then `a/b/esc -> ..`
        //    (would resolve to dest_real/.. if parent wasn't canonicalized on disk!).
        let tar1 = tmp.path().join("chained.tar");
        {
            let file = File::create(&tar1).expect("create tar1");
            let mut b = tar::Builder::new(file);
            let mut h1 = tar::Header::new_gnu();
            h1.set_entry_type(tar::EntryType::Symlink);
            h1.set_size(0);
            h1.set_mode(0o777);
            h1.set_cksum();
            b.append_link(&mut h1, "a/b", "..").expect("link 1");

            let mut h2 = tar::Header::new_gnu();
            h2.set_entry_type(tar::EntryType::Symlink);
            h2.set_size(0);
            h2.set_mode(0o777);
            h2.set_cksum();
            b.append_link(&mut h2, "a/b/esc", "..").expect("link 2");
            b.finish().expect("finish");
        }
        let dest1 = tmp.path().join("out1");
        fs::create_dir_all(&dest1).expect("mkdir");
        assert!(safe_extract_tar(&tar1, &dest1).is_err());

        // 2. Hardlink escaping dest_real via `../outside` (must resolve relative to dest_real,
        //    not `a/b/`!).
        let tar2 = tmp.path().join("hardlink.tar");
        {
            let file = File::create(&tar2).expect("create tar2");
            let mut b = tar::Builder::new(file);
            let mut h = tar::Header::new_gnu();
            h.set_entry_type(tar::EntryType::Link);
            h.set_size(0);
            h.set_mode(0o644);
            h.set_cksum();
            b.append_link(&mut h, "a/b/c", "../outside.txt")
                .expect("hardlink");
            b.finish().expect("finish");
        }
        let dest2 = tmp.path().join("out2");
        fs::create_dir_all(&dest2).expect("mkdir");
        assert!(safe_extract_tar(&tar2, &dest2).is_err());

        // 3. walk_find_apps must not stack-overflow on cyclic directory symlinks.
        let loop_dir = tmp.path().join("loopdir");
        fs::create_dir_all(&loop_dir).expect("mkdir");
        std::os::unix::fs::symlink(".", loop_dir.join("self_loop")).expect("symlink");
        let mut found = Vec::new();
        walk_find_apps(&loop_dir, &mut found);
        assert!(found.is_empty());
    }
}

