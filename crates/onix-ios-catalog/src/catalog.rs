// SPDX-License-Identifier: Apache-2.0
//! Catalog loading, SPDX/license firewall validation, fuzzy search, table formatting,
//! and `list` / `search` / `info` subcommands.

use crate::error::{CATALOG_SCHEMA, CatalogError, abs_path, clip, ljust, normalize_path};
use regex::Regex;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::env;
use std::fs;
use std::path::PathBuf;
use std::sync::OnceLock;

pub const VALID_BUILD_METHODS: &[&str] = &["release-zip", "swift-spm", "xcode-project"];

pub const VALID_SPDX_LICENSES: &[&str] = &[
    "0BSD",
    "AGPL-3.0-only",
    "AGPL-3.0-or-later",
    "Apache-2.0",
    "BSD-2-Clause",
    "BSD-3-Clause",
    "GPL-2.0-only",
    "GPL-2.0-or-later",
    "GPL-3.0-only",
    "GPL-3.0-or-later",
    "ISC",
    "LGPL-2.1-only",
    "LGPL-2.1-or-later",
    "LGPL-3.0-only",
    "LGPL-3.0-or-later",
    "MIT",
    "MPL-2.0",
    "Unlicense",
    "Zlib",
];

/// Unlicensed repositories blocked by LICENSES/FIREWALL.md `(owner, repo)` lowercase.
pub const BLOCKED_REPOS: &[(&str, &str)] = &[
    ("vinitjogani", "runway"),
    ("oosexgang", "xnu-opencore"),
];

pub fn is_blocked_repo(owner: &str, repo: &str) -> bool {
    let o = owner.to_ascii_lowercase();
    let r = repo.to_ascii_lowercase();
    BLOCKED_REPOS.iter().any(|(bo, br)| *bo == o && *br == r)
}

pub fn extract_github_owner_repo(url_or_slug: &str) -> Option<(String, String)> {
    static RE_URL: OnceLock<Regex> = OnceLock::new();
    static RE_SLUG: OnceLock<Regex> = OnceLock::new();

    let re_url = RE_URL.get_or_init(|| {
        Regex::new(r"(?i)^https?://github\.com/([^/\s]+)/([^/\s@#?]+)").expect("valid url regex")
    });
    let re_slug = RE_SLUG.get_or_init(|| {
        Regex::new(r"^([A-Za-z0-9_.-]+)/([A-Za-z0-9_.-]+)(?:@.*)?$").expect("valid slug regex")
    });

    let s = url_or_slug.trim();
    if let Some(caps) = re_url.captures(s) {
        let owner = caps[1].to_string();
        let mut repo = caps[2].to_string();
        if let Some(stripped) = repo.strip_suffix(".git") {
            repo = stripped.to_string();
        }
        return Some((owner, repo));
    }
    if let Some(caps) = re_slug.captures(s) {
        let owner = caps[1].to_string();
        let mut repo = caps[2].to_string();
        if let Some(stripped) = repo.strip_suffix(".git") {
            repo = stripped.to_string();
        }
        return Some((owner, repo));
    }
    None
}

pub fn resolve_catalog_path(explicit: Option<&str>) -> Result<PathBuf, CatalogError> {
    if let Some(exp) = explicit.filter(|s| !s.is_empty()) {
        return Ok(abs_path(exp));
    }
    if let Ok(env_path) = env::var("ONIX_IOS_CATALOG_FILE")
        && !env_path.is_empty()
    {
        let p = PathBuf::from(&env_path);
        if p.is_file() {
            return Ok(abs_path(p));
        }
    }

    let exe_dir = env::current_exe()
        .ok()
        .and_then(|p| fs::canonicalize(&p).ok().or(Some(p)))
        .and_then(|p| p.parent().map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("."));

    let candidates = vec![
        exe_dir.join("catalog.json"),
        normalize_path(&exe_dir.join("..").join("share").join("onix-ios-catalog").join("catalog.json")),
    ];

    for cand in &candidates {
        if cand.is_file() {
            return Ok(cand.clone());
        }
    }

    let joined = candidates
        .iter()
        .map(|p| p.display().to_string())
        .collect::<Vec<_>>()
        .join(", ");
    Err(CatalogError::new(
        format!(
            "catalog.json not found (checked: {joined}; set ONIX_IOS_CATALOG_FILE or --catalog)"
        ),
        2,
    ))
}

pub fn validate_catalog_doc(doc: Value) -> Result<Value, CatalogError> {
    let Some(obj) = doc.as_object() else {
        return Err(CatalogError::new(
            "Invalid catalog: top-level JSON must be an object",
            2,
        ));
    };

    let schema = obj.get("schema").and_then(Value::as_str);
    if schema != Some(CATALOG_SCHEMA) {
        return Err(CatalogError::new(
            format!(
                "Invalid catalog schema: expected '{CATALOG_SCHEMA}', got {:?}",
                obj.get("schema")
            ),
            2,
        ));
    }

    let Some(apps) = obj.get("apps").and_then(Value::as_array) else {
        return Err(CatalogError::new(
            "Invalid catalog: 'apps' must be a JSON array",
            2,
        ));
    };

    let required_str_fields = [
        "id",
        "name",
        "bundle_id",
        "repo",
        "license",
        "category",
        "summary",
        "build_method",
        "scheme",
    ];
    let mut seen_ids: HashSet<String> = HashSet::new();

    for (idx, app) in apps.iter().enumerate() {
        let Some(app_obj) = app.as_object() else {
            return Err(CatalogError::new(
                format!("Invalid catalog entry at index {idx}: must be an object"),
                2,
            ));
        };
        let hint_id = app_obj
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("?");
        for field in required_str_fields {
            let valid = app_obj
                .get(field)
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty());
            if !valid {
                return Err(CatalogError::new(
                    format!(
                        "Invalid catalog entry at index {idx} ({hint_id}): missing/empty '{field}'"
                    ),
                    2,
                ));
            }
        }

        let app_id = app_obj["id"].as_str().unwrap_or("");
        if !seen_ids.insert(app_id.to_string()) {
            return Err(CatalogError::new(
                format!("Duplicate catalog app id: '{app_id}'"),
                2,
            ));
        }

        let build_method = app_obj["build_method"].as_str().unwrap_or("");
        if !VALID_BUILD_METHODS.contains(&build_method) {
            return Err(CatalogError::new(
                format!(
                    "Invalid build_method '{build_method}' for '{app_id}' (expected one of {VALID_BUILD_METHODS:?})"
                ),
                2,
            ));
        }

        let license = app_obj["license"].as_str().unwrap_or("");
        if !VALID_SPDX_LICENSES.contains(&license) {
            return Err(CatalogError::new(
                format!("Unapproved or invalid SPDX license '{license}' for '{app_id}'"),
                2,
            ));
        }

        for bfield in ["ipad_native", "stage_manager"] {
            if !app_obj.get(bfield).is_some_and(Value::is_boolean) {
                return Err(CatalogError::new(
                    format!("Field '{bfield}' must be boolean for '{app_id}'"),
                    2,
                ));
            }
        }

        let tags_ok = app_obj.get("tags").and_then(Value::as_array).is_some_and(|arr| {
            arr.iter()
                .all(|t| t.as_str().is_some_and(|s| !s.trim().is_empty()))
        });
        if !tags_ok {
            return Err(CatalogError::new(
                format!("Field 'tags' must be a list of non-empty strings for '{app_id}'"),
                2,
            ));
        }

        let repo = app_obj["repo"].as_str().unwrap_or("");
        if let Some((owner, repo_name)) = extract_github_owner_repo(repo)
            && is_blocked_repo(&owner, &repo_name)
        {
            return Err(CatalogError::new(
                format!(
                    "License firewall violation: catalog entry '{app_id}' references blocked repo {owner}/{repo_name}"
                ),
                2,
            ));
        }
    }

    Ok(doc)
}

pub fn load_catalog(explicit_path: Option<&str>) -> Result<(PathBuf, Value), CatalogError> {
    let path = resolve_catalog_path(explicit_path)?;
    let raw = fs::read_to_string(&path).map_err(|e| {
        CatalogError::new(
            format!("Failed to load catalog '{}': {e}", path.display()),
            2,
        )
    })?;
    let doc: Value = serde_json::from_str(&raw).map_err(|e| {
        CatalogError::new(
            format!("Failed to load catalog '{}': {e}", path.display()),
            2,
        )
    })?;
    let validated = validate_catalog_doc(doc)?;
    Ok((path, validated))
}

pub fn find_catalog_app(doc: &Value, app_id: &str) -> Result<Value, CatalogError> {
    let needle = app_id.trim().to_ascii_lowercase();
    if let Some(apps) = doc.get("apps").and_then(Value::as_array) {
        for app in apps {
            let id_match = app
                .get("id")
                .and_then(Value::as_str)
                .is_some_and(|s| s.to_ascii_lowercase() == needle);
            let bid_match = app
                .get("bundle_id")
                .and_then(Value::as_str)
                .is_some_and(|s| s.to_ascii_lowercase() == needle);
            if id_match || bid_match {
                return Ok(app.clone());
            }
        }
    }
    Err(CatalogError::new(
        format!("App '{app_id}' not found in catalog."),
        2,
    ))
}

/// Exact Ratcliff/Obershelp similarity ratio matching Python `difflib.SequenceMatcher(None, a, b).ratio()`.
pub fn sequence_matcher_ratio(a: &str, b: &str) -> f64 {
    let a_chars: Vec<char> = a.chars().collect();
    let b_chars: Vec<char> = b.chars().collect();
    let total = a_chars.len() + b_chars.len();
    if total == 0 {
        return 1.0;
    }
    let matched = matching_chars(&a_chars, &b_chars);
    (2.0 * matched as f64) / (total as f64)
}

fn matching_chars(a: &[char], b: &[char]) -> usize {
    if a.is_empty() || b.is_empty() {
        return 0;
    }
    let (mut best_i, mut best_j, mut best_size) = (0usize, 0usize, 0usize);
    let mut prev = vec![0usize; b.len() + 1];
    let mut curr = vec![0usize; b.len() + 1];

    for (i, &ac) in a.iter().enumerate() {
        curr.fill(0);
        for (j, &bc) in b.iter().enumerate() {
            if ac == bc {
                let len = prev[j] + 1;
                curr[j + 1] = len;
                if len > best_size {
                    best_size = len;
                    best_i = i + 1 - len;
                    best_j = j + 1 - len;
                }
            }
        }
        std::mem::swap(&mut prev, &mut curr);
    }

    if best_size == 0 {
        return 0;
    }
    best_size
        + matching_chars(&a[..best_i], &b[..best_j])
        + matching_chars(&a[best_i + best_size..], &b[best_j + best_size..])
}

pub fn search_apps(apps: &[Value], query: &str) -> Vec<Value> {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return apps.to_vec();
    }

    static RE_SPLIT: OnceLock<Regex> = OnceLock::new();
    let re_split =
        RE_SPLIT.get_or_init(|| Regex::new(r"[\s\-_/]+").expect("valid token split regex"));
    let tokens: Vec<&str> = re_split.split(&q).filter(|t| !t.is_empty()).collect();

    let mut scored: Vec<(f64, String, Value)> = Vec::new();
    for app in apps {
        let app_id = app["id"].as_str().unwrap_or("").to_ascii_lowercase();
        let name = app["name"].as_str().unwrap_or("").to_ascii_lowercase();
        let cat = app["category"].as_str().unwrap_or("").to_ascii_lowercase();
        let bundle = app["bundle_id"].as_str().unwrap_or("").to_ascii_lowercase();
        let summary = app["summary"].as_str().unwrap_or("").to_ascii_lowercase();
        let repo = app["repo"].as_str().unwrap_or("").to_ascii_lowercase();
        let tags: Vec<String> = app
            .get("tags")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_ascii_lowercase)
                    .collect()
            })
            .unwrap_or_default();

        let mut hay_parts = vec![
            app_id.as_str(),
            name.as_str(),
            cat.as_str(),
            bundle.as_str(),
            summary.as_str(),
            repo.as_str(),
        ];
        for t in &tags {
            hay_parts.push(t.as_str());
        }
        let haystack = hay_parts.join(" ");

        let mut score = 0.0f64;
        if q == app_id {
            score += 200.0;
        } else if q == name || tags.iter().any(|t| t == &q) {
            score += 150.0;
        } else if app_id.contains(&q) || name.contains(&q) {
            score += 110.0;
        } else if cat.contains(&q) || tags.iter().any(|t| t.contains(&q)) {
            score += 90.0;
        } else if bundle.contains(&q) || summary.contains(&q) || repo.contains(&q) {
            score += 65.0;
        }

        let mut token_hits = 0usize;
        for tok in &tokens {
            if *tok == app_id || tags.iter().any(|t| t == tok) {
                score += 45.0;
                token_hits += 1;
            } else if haystack.contains(tok) {
                score += 25.0;
                token_hits += 1;
            } else {
                let mut best_ratio = 0.0f64;
                for w in [app_id.as_str(), name.as_str(), cat.as_str()]
                    .into_iter()
                    .chain(tags.iter().map(String::as_str))
                {
                    let r = sequence_matcher_ratio(tok, w);
                    if r > best_ratio {
                        best_ratio = r;
                    }
                }
                if best_ratio >= 0.72 {
                    score += best_ratio * 22.0;
                    token_hits += 1;
                }
            }
        }

        if score > 0.0 && token_hits > 0 {
            scored.push((score, app_id, app.clone()));
        }
    }

    scored.sort_by(|a, b| {
        b.0.partial_cmp(&a.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.1.cmp(&b.1))
    });
    scored.into_iter().map(|(_, _, app)| app).collect()
}

pub fn format_app_table(apps: &[Value]) -> String {
    if apps.is_empty() {
        return "No matching open-source apps found.".to_string();
    }
    let headers = [
        "ID", "NAME", "CATEGORY", "LICENSE", "METHOD", "IPAD", "STAGE", "SUMMARY",
    ];
    let mut rows: Vec<[String; 8]> = Vec::with_capacity(apps.len());
    for app in apps {
        let raw_summary = app["summary"].as_str().unwrap_or("");
        let summary = if raw_summary.chars().count() > 58 {
            clip(raw_summary, 58)
        } else {
            raw_summary.to_string()
        };
        rows.push([
            app["id"].as_str().unwrap_or("").to_string(),
            app["name"].as_str().unwrap_or("").to_string(),
            app["category"].as_str().unwrap_or("").to_string(),
            app["license"].as_str().unwrap_or("").to_string(),
            app["build_method"].as_str().unwrap_or("").to_string(),
            if app["ipad_native"].as_bool().unwrap_or(false) {
                "yes".to_string()
            } else {
                "no".to_string()
            },
            if app["stage_manager"].as_bool().unwrap_or(false) {
                "yes".to_string()
            } else {
                "no".to_string()
            },
            summary,
        ]);
    }

    let mut widths = [0usize; 8];
    for (i, h) in headers.iter().enumerate() {
        widths[i] = h.chars().count();
        for r in &rows {
            widths[i] = widths[i].max(r[i].chars().count());
        }
    }

    let mut lines = Vec::with_capacity(rows.len() + 3);
    lines.push(
        headers
            .iter()
            .enumerate()
            .map(|(i, h)| ljust(h, widths[i]))
            .collect::<Vec<_>>()
            .join("  "),
    );
    lines.push(
        widths
            .iter()
            .map(|&w| "-".repeat(w))
            .collect::<Vec<_>>()
            .join("  "),
    );
    for r in &rows {
        lines.push(
            r.iter()
                .enumerate()
                .map(|(i, cell)| ljust(cell, widths[i]))
                .collect::<Vec<_>>()
                .join("  "),
        );
    }
    lines.push(format!("\nTotal: {} app(s)", apps.len()));
    lines.join("\n")
}

pub fn build_onix_build_app_cmd(
    onix_ios_bin: &str,
    source: &str,
    device: &str,
    scheme: Option<&str>,
    run: bool,
) -> Vec<String> {
    let mut cmd = vec![
        onix_ios_bin.to_string(),
        "build-app".to_string(),
        source.to_string(),
        "--device".to_string(),
        device.to_string(),
    ];
    if let Some(s) = scheme.filter(|s| !s.is_empty()) {
        cmd.push("--scheme".to_string());
        cmd.push(s.to_string());
    }
    cmd.push("--install".to_string());
    if run {
        cmd.push("--run".to_string());
    }
    cmd
}

pub fn build_onix_install_cmd(
    onix_ios_bin: &str,
    app_path: &str,
    device: &str,
    bundle_id: Option<&str>,
    run: bool,
) -> Vec<String> {
    let mut cmd = vec![
        onix_ios_bin.to_string(),
        "--device".to_string(),
        device.to_string(),
        "--install".to_string(),
        app_path.to_string(),
    ];
    if run
        && let Some(bid) = bundle_id.filter(|s| !s.is_empty())
    {
        cmd.push("--app".to_string());
        cmd.push(bid.to_string());
        cmd.push("--trim-chrome".to_string());
    }
    cmd
}

pub fn app_commands_summary(app: &Value, device: &str) -> Value {
    let app_id = app["id"].as_str().unwrap_or("");
    let scheme = app["scheme"].as_str().unwrap_or("");
    let repo = app["repo"].as_str().unwrap_or("");
    let is_builtin = app
        .get("builtin_template")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    if is_builtin {
        let demo_dir = format!("./{scheme}");
        return json!({
            "install": format!("onix-ios-catalog install {app_id} --device {device} --run"),
            "build": format!("onix-ios-catalog scaffold-demo {demo_dir} && onix-ios build-app {demo_dir} --device {device} --scheme {scheme} --install --run"),
            "scaffold": format!("onix-ios-catalog scaffold-demo {demo_dir}"),
        });
    }

    let build_cmd = if scheme.contains(' ') {
        format!("onix-ios build-app {repo} --device {device} --scheme '{scheme}' --install --run")
    } else {
        format!("onix-ios build-app {repo} --device {device} --scheme {scheme} --install --run")
    };
    let gh_cmd =
        format!("onix-ios-catalog install-github {repo} --device {device} --build-fallback --run");
    json!({
        "install": format!("onix-ios-catalog install {app_id} --device {device} --run"),
        "build": build_cmd,
        "install_github": gh_cmd,
    })
}

pub fn cmd_list(
    catalog: Option<&str>,
    category: Option<&str>,
    ipad_only: bool,
    json_out: bool,
) -> Result<i32, CatalogError> {
    let (_path, doc) = load_catalog(catalog)?;
    let mut apps: Vec<Value> = doc["apps"].as_array().cloned().unwrap_or_default();

    if let Some(cat) = category {
        let cat_low = cat.trim().to_ascii_lowercase();
        apps.retain(|a| {
            a["category"]
                .as_str()
                .is_some_and(|c| c.to_ascii_lowercase() == cat_low)
        });
    }
    if ipad_only {
        apps.retain(|a| a["ipad_native"].as_bool() == Some(true));
    }

    if json_out {
        let payload = json!({
            "ok": true,
            "schema": CATALOG_SCHEMA,
            "action": "list",
            "count": apps.len(),
            "filters": {
                "category": category,
                "ipad_only": ipad_only,
            },
            "apps": apps,
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&payload).expect("serialize json")
        );
    } else {
        println!("{}", format_app_table(&apps));
    }
    Ok(0)
}

pub fn cmd_search(
    catalog: Option<&str>,
    query: &str,
    category: Option<&str>,
    ipad_only: bool,
    json_out: bool,
) -> Result<i32, CatalogError> {
    let (_path, doc) = load_catalog(catalog)?;
    let mut apps: Vec<Value> = doc["apps"].as_array().cloned().unwrap_or_default();

    if let Some(cat) = category {
        let cat_low = cat.trim().to_ascii_lowercase();
        apps.retain(|a| {
            a["category"]
                .as_str()
                .is_some_and(|c| c.to_ascii_lowercase() == cat_low)
        });
    }
    if ipad_only {
        apps.retain(|a| a["ipad_native"].as_bool() == Some(true));
    }

    let matched = search_apps(&apps, query);
    if json_out {
        let payload = json!({
            "ok": true,
            "schema": CATALOG_SCHEMA,
            "action": "search",
            "query": query,
            "count": matched.len(),
            "apps": matched,
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&payload).expect("serialize json")
        );
    } else {
        println!("{}", format_app_table(&matched));
    }
    Ok(0)
}

pub fn cmd_info(
    catalog: Option<&str>,
    app_id: &str,
    device: &str,
    json_out: bool,
) -> Result<i32, CatalogError> {
    let (_path, doc) = load_catalog(catalog)?;
    let app = find_catalog_app(&doc, app_id)?;
    let cmds = app_commands_summary(&app, device);

    if json_out {
        let payload = json!({
            "ok": true,
            "schema": CATALOG_SCHEMA,
            "action": "info",
            "app": app,
            "commands": cmds,
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&payload).expect("serialize json")
        );
    } else {
        let tags = app["tags"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default();
        let mut lines = vec![
            format!(
                "Name:          {} ({})",
                app["name"].as_str().unwrap_or(""),
                app["id"].as_str().unwrap_or("")
            ),
            format!("Bundle ID:     {}", app["bundle_id"].as_str().unwrap_or("")),
            format!("Repository:    {}", app["repo"].as_str().unwrap_or("")),
            format!("License:       {}", app["license"].as_str().unwrap_or("")),
            format!("Category:      {}", app["category"].as_str().unwrap_or("")),
            format!(
                "Build Method:  {}",
                app["build_method"].as_str().unwrap_or("")
            ),
            format!("Scheme:        {}", app["scheme"].as_str().unwrap_or("")),
            format!(
                "iPad Native:   {}",
                if app["ipad_native"].as_bool().unwrap_or(false) {
                    "yes"
                } else {
                    "no"
                }
            ),
            format!(
                "Stage Manager: {}",
                if app["stage_manager"].as_bool().unwrap_or(false) {
                    "yes"
                } else {
                    "no"
                }
            ),
            format!("Tags:          {tags}"),
            format!("Summary:       {}", app["summary"].as_str().unwrap_or("")),
            String::new(),
            format!("Install:       {}", cmds["install"].as_str().unwrap_or("")),
            format!("Build:         {}", cmds["build"].as_str().unwrap_or("")),
        ];
        if let Some(gh) = cmds.get("install_github").and_then(Value::as_str) {
            lines.push(format!("GitHub:        {gh}"));
        }
        if let Some(scaf) = cmds.get("scaffold").and_then(Value::as_str) {
            lines.push(format!("Scaffold:      {scaf}"));
        }
        println!("{}", lines.join("\n"));
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_sequence_matcher_ratio_fuzzy_jellyfin() {
        let ratio = sequence_matcher_ratio("jellyfn", "jellyfin");
        assert!(ratio > 0.9, "expected >0.9, got {ratio}");
        assert!((sequence_matcher_ratio("abc", "abc") - 1.0).abs() < 1e-9);
        assert!((sequence_matcher_ratio("abc", "xyz") - 0.0).abs() < 1e-9);
    }

    #[test]
    fn test_extract_github_owner_repo() {
        assert_eq!(
            extract_github_owner_repo("https://github.com/Ranchero-Software/NetNewsWire.git"),
            Some(("Ranchero-Software".to_string(), "NetNewsWire".to_string()))
        );
        assert_eq!(
            extract_github_owner_repo("owner/demo@v1.2.3"),
            Some(("owner".to_string(), "demo".to_string()))
        );
    }

    #[test]
    fn test_validate_catalog_firewall_and_spdx() {
        let base_app = json!({
            "id": "demo",
            "name": "Demo",
            "bundle_id": "dev.onixos.demo",
            "repo": "https://github.com/owner/demo",
            "license": "MIT",
            "category": "developer",
            "summary": "A demo app",
            "build_method": "swift-spm",
            "scheme": "Demo",
            "ipad_native": true,
            "stage_manager": true,
            "tags": ["demo"]
        });

        let ok_doc = json!({"schema": CATALOG_SCHEMA, "apps": [base_app]});
        assert!(validate_catalog_doc(ok_doc).is_ok());

        let bad_spdx = json!({
            "schema": CATALOG_SCHEMA,
            "apps": [{
                "id": "prop", "name": "Prop", "bundle_id": "x.y",
                "repo": "https://github.com/a/b", "license": "Proprietary",
                "category": "dev", "summary": "s", "build_method": "swift-spm",
                "scheme": "S", "ipad_native": true, "stage_manager": false, "tags": ["a"]
            }]
        });
        assert!(validate_catalog_doc(bad_spdx).is_err());

        let blocked_url = format!(
            "https://github.com/{}/{}",
            BLOCKED_REPOS[0].0, BLOCKED_REPOS[0].1
        );
        let blocked_doc = json!({
            "schema": CATALOG_SCHEMA,
            "apps": [{
                "id": "bad", "name": "Bad", "bundle_id": "x.z",
                "repo": blocked_url, "license": "MIT",
                "category": "dev", "summary": "s", "build_method": "swift-spm",
                "scheme": "S", "ipad_native": true, "stage_manager": false, "tags": ["a"]
            }]
        });
        let err = validate_catalog_doc(blocked_doc).expect_err("blocked repo");
        assert!(err.message.to_ascii_lowercase().contains("firewall"));
    }
}
