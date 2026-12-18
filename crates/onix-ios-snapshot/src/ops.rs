// SPDX-License-Identifier: Apache-2.0

//! Subcommand implementations (`save`, `restore`, `list`, `diff`, `clone`, `delete`)
//! and human-readable output rendering.

use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::diff::{DiffResult, compute_diff};
use crate::error::SnapshotError;
use crate::store::{
    DEFAULT_DEVICE, SCHEMA_VERSION, SnapshotMeta, abs_path, atomic_swap_dir, build_manifest,
    copy_tree_cow, expand_user, load_snapshot_meta, metadata_mtime_ns, normalize_device_slug,
    read_container_bundle_id, read_sorted_dir_entries, resolve_app_container, resolve_device_dir,
    rmtree_force, snapshots_dir, utc_now_iso, validate_snapshot_name, verify_manifest,
};

#[derive(Debug, Clone)]
pub struct SaveArgs {
    pub name: String,
    pub device: String,
    pub app_container: Option<String>,
    pub app: Option<String>,
    pub note: String,
    pub force: bool,
}

#[derive(Debug, Clone)]
pub struct RestoreArgs {
    pub name: String,
    pub device: Option<String>,
    pub app_container: Option<String>,
    pub app: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ListArgs {
    pub device: Option<String>,
    pub app: Option<String>,
}

#[derive(Debug, Clone)]
pub struct DiffArgs {
    pub snap_a: String,
    pub snap_b: String,
}

#[derive(Debug, Clone)]
pub struct CloneArgs {
    pub src_device: String,
    pub dst_device: String,
    pub force: bool,
}

#[derive(Debug, Clone)]
pub struct DeleteArgs {
    pub name: String,
}

/// JSON payload returned by `save` (fields sorted alphabetically).
#[derive(Debug, Clone, Serialize)]
pub struct SaveResult {
    pub action: &'static str,
    pub app: Option<String>,
    pub copy_method: String,
    pub created_at: String,
    pub device: String,
    pub file_count: usize,
    pub name: String,
    pub note: String,
    pub ok: bool,
    pub path: String,
    pub schema: &'static str,
    pub scope: String,
    pub skipped_volatile: Vec<String>,
    pub source: String,
    pub total_bytes: u64,
}

/// JSON payload returned by `restore` (fields sorted alphabetically).
#[derive(Debug, Clone, Serialize)]
pub struct RestoreResult {
    pub action: &'static str,
    pub app: Option<String>,
    pub copy_method: String,
    pub device: String,
    pub files_restored: usize,
    pub name: String,
    pub ok: bool,
    pub scope: String,
    pub target: String,
    pub total_bytes: u64,
}

/// Single snapshot entry in `list` output (fields sorted alphabetically).
#[derive(Debug, Clone, Serialize)]
pub struct SnapshotListItem {
    pub app: Option<String>,
    pub created_at: String,
    pub device: Option<String>,
    pub file_count: usize,
    pub name: String,
    pub note: String,
    pub path: String,
    pub scope: Option<String>,
    pub total_bytes: u64,
}

/// JSON payload returned by `list` (fields sorted alphabetically).
#[derive(Debug, Clone, Serialize)]
pub struct ListResult {
    pub action: &'static str,
    pub count: usize,
    pub ok: bool,
    pub schema: &'static str,
    pub snapshots: Vec<SnapshotListItem>,
    pub snapshots_root: String,
}

/// JSON payload returned by `clone` (fields sorted alphabetically).
#[derive(Debug, Clone, Serialize)]
pub struct CloneResult {
    pub action: &'static str,
    pub copy_method: String,
    pub dest_device: String,
    pub dest_path: String,
    pub files_cloned: usize,
    pub ok: bool,
    pub source_device: String,
    pub source_path: String,
    pub stripped_volatile: Vec<String>,
    pub total_bytes: u64,
}

/// JSON payload returned by `delete` (fields sorted alphabetically).
#[derive(Debug, Clone, Serialize)]
pub struct DeleteResult {
    pub action: &'static str,
    pub name: String,
    pub ok: bool,
    pub path: String,
}

/// Unified result returned by subcommand execution.
#[derive(Debug, Clone)]
pub enum CommandOutput {
    Save(SaveResult),
    Restore(RestoreResult),
    List(ListResult),
    Diff(DiffResult),
    Clone(CloneResult),
    Delete(DeleteResult),
}

impl CommandOutput {
    pub fn to_json_pretty(&self) -> Result<String, SnapshotError> {
        let rendered = match self {
            Self::Save(r) => serde_json::to_string_pretty(r),
            Self::Restore(r) => serde_json::to_string_pretty(r),
            Self::List(r) => serde_json::to_string_pretty(r),
            Self::Diff(r) => serde_json::to_string_pretty(r),
            Self::Clone(r) => serde_json::to_string_pretty(r),
            Self::Delete(r) => serde_json::to_string_pretty(r),
        }
        .map_err(|exc| SnapshotError::new(format!("JSON serialization failed: {exc}")))?;
        Ok(rendered)
    }
}

pub fn cmd_save(args: &SaveArgs, data_root: &Path) -> Result<SaveResult, SnapshotError> {
    let snap_name = validate_snapshot_name(&args.name)?;
    let dev_slug = normalize_device_slug(&args.device)?;
    let snaps_root = snapshots_dir(data_root);
    let snap_dir = snaps_root.join(&snap_name);

    if fs::symlink_metadata(&snap_dir).is_ok() && !args.force {
        return Err(SnapshotError::new(format!(
            "snapshot '{snap_name}' already exists at {} (pass --force to overwrite)",
            snap_dir.display()
        )));
    }

    let (source_dir, scope, app_id): (PathBuf, String, Option<String>) =
        if let Some(container) = args.app_container.as_deref().filter(|s| !s.is_empty()) {
            let src = abs_path(&expand_user(container));
            if !src.is_dir() {
                return Err(SnapshotError::new(format!(
                    "app container directory not found: {}",
                    src.display()
                )));
            }
            let app = args
                .app
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .or_else(|| read_container_bundle_id(&src));
            (src, "app".to_string(), app)
        } else if let Some(bundle_id) = args.app.as_deref().filter(|s| !s.is_empty()) {
            let dev_dir = resolve_device_dir(data_root, &dev_slug, true)?;
            let src = resolve_app_container(&dev_dir, bundle_id)?;
            (src, "app".to_string(), Some(bundle_id.to_string()))
        } else {
            let dev_dir = resolve_device_dir(data_root, &dev_slug, true)?;
            let src = dev_dir.join("data");
            if !src.is_dir() {
                return Err(SnapshotError::new(format!(
                    "device data directory not found: {}",
                    src.display()
                )));
            }
            (src, "device".to_string(), None)
        };

    fs::create_dir_all(&snaps_root)?;
    let stage_dir = snaps_root.join(format!(".{snap_name}.tmp.{}", std::process::id()));
    rmtree_force(&stage_dir)?;

    let staged = (|| -> Result<SaveResult, SnapshotError> {
        fs::create_dir_all(&stage_dir)?;
        let payload_dir = stage_dir.join("payload");
        let (copy_method, skipped_volatile) = copy_tree_cow(&source_dir, &payload_dir, true)?;
        let (files_sha256, file_count, total_bytes) = build_manifest(&payload_dir)?;
        let created_at = utc_now_iso();

        let meta = SnapshotMeta {
            app: app_id.clone(),
            copy_method: copy_method.clone(),
            created_at: created_at.clone(),
            device: dev_slug.clone(),
            file_count,
            files_sha256,
            name: snap_name.clone(),
            note: args.note.clone(),
            schema: SCHEMA_VERSION.to_string(),
            scope: scope.clone(),
            skipped_volatile: skipped_volatile.clone(),
            total_bytes,
        };

        let meta_path = stage_dir.join("meta.json");
        let mut serialized = serde_json::to_string_pretty(&meta)
            .map_err(|exc| SnapshotError::new(format!("failed to serialize meta.json: {exc}")))?;
        serialized.push('\n');
        fs::write(&meta_path, serialized)?;

        atomic_swap_dir(&stage_dir, &snap_dir)?;

        Ok(SaveResult {
            action: "save",
            app: app_id,
            copy_method,
            created_at,
            device: dev_slug,
            file_count,
            name: snap_name,
            note: args.note.clone(),
            ok: true,
            path: snap_dir.to_string_lossy().into_owned(),
            schema: SCHEMA_VERSION,
            scope,
            skipped_volatile,
            source: source_dir.to_string_lossy().into_owned(),
            total_bytes,
        })
    })();

    if staged.is_err() {
        let _ = rmtree_force(&stage_dir);
    }
    staged
}

pub fn cmd_restore(args: &RestoreArgs, data_root: &Path) -> Result<RestoreResult, SnapshotError> {
    let (snap_dir, meta) = load_snapshot_meta(data_root, &args.name)?;
    let snap_name = meta.name.clone();
    let scope = meta.scope.clone();
    let payload_dir = snap_dir.join("payload");

    // Always verify snapshot integrity BEFORE modifying target!
    verify_manifest(&payload_dir, &meta.files_sha256)?;

    let dev_raw = args
        .device
        .as_deref()
        .filter(|s| !s.is_empty())
        .or_else(|| (!meta.device.is_empty()).then_some(meta.device.as_str()))
        .unwrap_or(DEFAULT_DEVICE);
    let dev_slug = normalize_device_slug(dev_raw)?;
    let mut app_id = args
        .app
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| meta.app.clone().filter(|s| !s.is_empty()));

    let target_dir: PathBuf = match scope.as_str() {
        "app" => {
            if let Some(container) = args.app_container.as_deref().filter(|s| !s.is_empty()) {
                abs_path(&expand_user(container))
            } else if let Some(ref bundle_id) = app_id {
                let dev_dir = resolve_device_dir(data_root, &dev_slug, true)?;
                resolve_app_container(&dev_dir, bundle_id)?
            } else {
                return Err(SnapshotError::with_code(
                    format!(
                        "app snapshot '{snap_name}' has no recorded bundle ID; pass --app or --app-container"
                    ),
                    2,
                ));
            }
        }
        "device" => {
            if args.app_container.as_deref().is_some_and(|s| !s.is_empty())
                || args.app.as_deref().is_some_and(|s| !s.is_empty())
            {
                return Err(SnapshotError::with_code(
                    format!(
                        "snapshot '{snap_name}' has scope 'device' and cannot be restored into an app container"
                    ),
                    2,
                ));
            }
            let dev_dir = resolve_device_dir(data_root, &dev_slug, false)?;
            app_id = None;
            dev_dir.join("data")
        }
        other => {
            return Err(SnapshotError::new(format!(
                "unknown snapshot scope '{other}' in '{snap_name}'"
            )));
        }
    };

    let parent = target_dir.parent().ok_or_else(|| {
        SnapshotError::new(format!(
            "target path has no parent directory: {}",
            target_dir.display()
        ))
    })?;
    let base = target_dir
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| {
            SnapshotError::new(format!(
                "target path has invalid filename: {}",
                target_dir.display()
            ))
        })?;
    fs::create_dir_all(parent)?;

    let stage_dir = parent.join(format!(".{base}.restore.tmp.{}", std::process::id()));
    rmtree_force(&stage_dir)?;

    let staged = (|| -> Result<RestoreResult, SnapshotError> {
        let (copy_method, _) = copy_tree_cow(&payload_dir, &stage_dir, false)?;
        atomic_swap_dir(&stage_dir, &target_dir)?;

        let files_restored = if meta.file_count == 0 && !meta.files_sha256.is_empty() {
            meta.files_sha256.len()
        } else {
            meta.file_count
        };

        Ok(RestoreResult {
            action: "restore",
            app: app_id,
            copy_method,
            device: dev_slug,
            files_restored,
            name: snap_name,
            ok: true,
            scope,
            target: target_dir.to_string_lossy().into_owned(),
            total_bytes: meta.total_bytes,
        })
    })();

    if staged.is_err() {
        let _ = rmtree_force(&stage_dir);
    }
    staged
}

fn is_internal_staging_name(entry: &str) -> bool {
    for marker in [".tmp.", ".bak."] {
        if let Some((_, suffix)) = entry.rsplit_once(marker)
            && !suffix.is_empty()
            && suffix.bytes().all(|b| b.is_ascii_digit())
        {
            return true;
        }
    }
    false
}

pub fn cmd_list(args: &ListArgs, data_root: &Path) -> Result<ListResult, SnapshotError> {
    let snaps_root = snapshots_dir(data_root);
    let filter_device = match args.device.as_deref().filter(|s| !s.is_empty()) {
        Some(dev) => Some(normalize_device_slug(dev)?),
        None => None,
    };
    let filter_app = args.app.as_deref().filter(|s| !s.is_empty());

    let mut entries: Vec<((String, i128, String), SnapshotListItem)> = Vec::new();
    if snaps_root.is_dir() {
        for (entry, cand_dir) in read_sorted_dir_entries(&snaps_root)? {
            if entry.starts_with('.') {
                continue;
            }
            let meta_path = cand_dir.join("meta.json");
            if !cand_dir.is_dir() || !meta_path.is_file() {
                continue;
            }
            let Ok(text) = fs::read_to_string(&meta_path) else {
                continue;
            };
            let Ok(val) = serde_json::from_str::<serde_json::Value>(&text) else {
                continue;
            };
            let Some(obj) = val.as_object() else {
                continue;
            };
            if obj.get("schema").and_then(serde_json::Value::as_str) != Some(SCHEMA_VERSION) {
                continue;
            }
            let meta_name_opt = obj.get("name").and_then(serde_json::Value::as_str);
            if is_internal_staging_name(&entry) && meta_name_opt != Some(entry.as_str()) {
                continue;
            }

            let dev = obj
                .get("device")
                .and_then(serde_json::Value::as_str)
                .map(ToString::to_string);
            let app = obj
                .get("app")
                .and_then(serde_json::Value::as_str)
                .map(ToString::to_string);

            if let Some(ref fdev) = filter_device
                && dev.as_deref() != Some(fdev.as_str())
            {
                continue;
            }
            if let Some(fapp) = filter_app
                && app.as_deref() != Some(fapp)
            {
                continue;
            }

            let mtime_ns = fs::metadata(&meta_path).map(metadata_mtime_ns).unwrap_or(0);
            let created_at = obj
                .get("created_at")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("")
                .to_string();
            let name = obj
                .get("name")
                .and_then(serde_json::Value::as_str)
                .unwrap_or(&entry)
                .to_string();
            let scope = obj
                .get("scope")
                .and_then(serde_json::Value::as_str)
                .map(ToString::to_string);
            let total_bytes = obj
                .get("total_bytes")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0);
            let file_count = obj
                .get("file_count")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0) as usize;
            let note = obj
                .get("note")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("")
                .to_string();

            let item = SnapshotListItem {
                app,
                created_at: created_at.clone(),
                device: dev,
                file_count,
                name: name.clone(),
                note,
                path: cand_dir.to_string_lossy().into_owned(),
                scope,
                total_bytes,
            };
            entries.push(((created_at, mtime_ns, name), item));
        }
    }

    entries.sort_by(|a, b| b.0.cmp(&a.0));
    let snapshots: Vec<SnapshotListItem> = entries.into_iter().map(|(_, item)| item).collect();
    let count = snapshots.len();

    Ok(ListResult {
        action: "list",
        count,
        ok: true,
        schema: SCHEMA_VERSION,
        snapshots,
        snapshots_root: snaps_root.to_string_lossy().into_owned(),
    })
}

pub fn cmd_diff(args: &DiffArgs, data_root: &Path) -> Result<DiffResult, SnapshotError> {
    let (_, meta_a) = load_snapshot_meta(data_root, &args.snap_a)?;
    let (_, meta_b) = load_snapshot_meta(data_root, &args.snap_b)?;
    Ok(compute_diff(
        &meta_a.name,
        &meta_a.files_sha256,
        &meta_b.name,
        &meta_b.files_sha256,
    ))
}

pub fn cmd_clone(args: &CloneArgs, data_root: &Path) -> Result<CloneResult, SnapshotError> {
    let src_slug = normalize_device_slug(&args.src_device)?;
    let dst_slug = normalize_device_slug(&args.dst_device)?;
    if src_slug == dst_slug {
        return Err(SnapshotError::with_code(
            format!("source and destination device cannot be identical ('{src_slug}')"),
            2,
        ));
    }

    let src_dir = resolve_device_dir(data_root, &src_slug, true)?;
    let parent = src_dir.parent().ok_or_else(|| {
        SnapshotError::new(format!(
            "source device path has no parent directory: {}",
            src_dir.display()
        ))
    })?;
    let dst_dir = parent.join(format!("device-a64-{dst_slug}"));

    if fs::symlink_metadata(&dst_dir).is_ok() && !args.force {
        return Err(SnapshotError::new(format!(
            "destination device already exists: {} (pass --force to overwrite)",
            dst_dir.display()
        )));
    }

    let stage_dir = parent.join(format!(
        ".device-a64-{dst_slug}.clone.tmp.{}",
        std::process::id()
    ));
    rmtree_force(&stage_dir)?;

    let staged = (|| -> Result<CloneResult, SnapshotError> {
        let (copy_method, stripped_volatile) = copy_tree_cow(&src_dir, &stage_dir, true)?;
        let (_, files_cloned, total_bytes) = build_manifest(&stage_dir)?;
        atomic_swap_dir(&stage_dir, &dst_dir)?;

        Ok(CloneResult {
            action: "clone",
            copy_method,
            dest_device: dst_slug,
            dest_path: dst_dir.to_string_lossy().into_owned(),
            files_cloned,
            ok: true,
            source_device: src_slug,
            source_path: src_dir.to_string_lossy().into_owned(),
            stripped_volatile,
            total_bytes,
        })
    })();

    if staged.is_err() {
        let _ = rmtree_force(&stage_dir);
    }
    staged
}

pub fn cmd_delete(args: &DeleteArgs, data_root: &Path) -> Result<DeleteResult, SnapshotError> {
    let (snap_dir, meta) = load_snapshot_meta(data_root, &args.name)?;
    rmtree_force(&snap_dir)?;
    Ok(DeleteResult {
        action: "delete",
        name: meta.name,
        ok: true,
        path: snap_dir.to_string_lossy().into_owned(),
    })
}

// ---------- Human-Readable Formatting ----------

pub fn format_bytes(num: u64) -> String {
    let mut value = num as f64;
    for unit in ["B", "KiB", "MiB", "GiB", "TiB"] {
        if value < 1024.0 || unit == "TiB" {
            if unit == "B" {
                return format!("{num}B");
            }
            return format!("{value:.1}{unit}");
        }
        value /= 1024.0;
    }
    format!("{num}B")
}

pub fn render_human(output: &CommandOutput) -> String {
    match output {
        CommandOutput::Save(r) => {
            let target_desc = if r.scope == "app" {
                if let Some(ref app) = r.app {
                    format!("app={app}")
                } else {
                    format!("scope={} device={}", r.scope, r.device)
                }
            } else {
                format!("scope={} device={}", r.scope, r.device)
            };
            format!(
                "Saved snapshot '{}' ({}, {} files, {}, method={}) -> {}",
                r.name,
                target_desc,
                r.file_count,
                format_bytes(r.total_bytes),
                r.copy_method,
                r.path
            )
        }
        CommandOutput::Restore(r) => {
            format!(
                "Restored snapshot '{}' (scope={}, {} files) -> {}",
                r.name, r.scope, r.files_restored, r.target
            )
        }
        CommandOutput::List(r) => {
            if r.snapshots.is_empty() {
                return format!("No snapshots found under {}", r.snapshots_root);
            }
            let mut lines = Vec::with_capacity(r.snapshots.len() + 1);
            lines.push(format!(
                "{:<24} {:<7} {:<16} {:<28} {:>6} {:>9}  {:<27} NOTE",
                "NAME", "SCOPE", "DEVICE", "APP", "FILES", "SIZE", "CREATED_AT"
            ));
            for s in &r.snapshots {
                lines.push(format!(
                    "{:<24} {:<7} {:<16} {:<28} {:>6} {:>9}  {:<27} {}",
                    s.name,
                    s.scope.as_deref().unwrap_or(""),
                    s.device.as_deref().unwrap_or(""),
                    s.app.as_deref().unwrap_or("-"),
                    s.file_count,
                    format_bytes(s.total_bytes),
                    s.created_at,
                    s.note
                ));
            }
            lines.join("\n")
        }
        CommandOutput::Diff(r) => {
            let mut lines = Vec::with_capacity(1 + r.added.len() + r.removed.len() + r.modified.len());
            lines.push(format!(
                "Diff {} -> {}: +{} added, -{} removed, ~{} modified, {} unchanged",
                r.from,
                r.to,
                r.added.len(),
                r.removed.len(),
                r.modified.len(),
                r.unchanged_count
            ));
            for p in &r.added {
                lines.push(format!("  + {p}"));
            }
            for p in &r.removed {
                lines.push(format!("  - {p}"));
            }
            for p in &r.modified {
                lines.push(format!("  ~ {p}"));
            }
            lines.join("\n")
        }
        CommandOutput::Clone(r) => {
            format!(
                "Cloned device '{}' -> '{}' ({} files, {}, stripped {} volatile entries) -> {}",
                r.source_device,
                r.dest_device,
                r.files_cloned,
                format_bytes(r.total_bytes),
                r.stripped_volatile.len(),
                r.dest_path
            )
        }
        CommandOutput::Delete(r) => {
            format!("Deleted snapshot '{}' ({})", r.name, r.path)
        }
    }
}
