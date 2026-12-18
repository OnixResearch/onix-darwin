// SPDX-License-Identifier: Apache-2.0

//! Snapshot storage layout, path/name validation, binary/XML plist container
//! discovery, CoW reflink copying, SHA-256 manifest hashing, and atomic swaps.

use std::collections::{BTreeMap, HashMap};
use std::env;
use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

use onix_darwin_core::time::{format_utc_iso8601, now_realtime_ns};
use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::diff::ManifestEntry;
use crate::error::SnapshotError;

pub const SCHEMA_VERSION: &str = "onix-ios-snapshot-v1";
pub const DEFAULT_DEVICE: &str = "onix-ipad";
pub const MCM_METADATA_PLIST: &str = ".com.apple.mobile_container_manager.metadata.plist";
pub const CHUNK_SIZE: usize = 65_536;
pub const CP_BATCH_SIZE: usize = 256;

pub const NAME_PATTERN: &str = r"^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$";
pub const DEVICE_SLUG_PATTERN: &str = r"^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$";
const VOLATILE_SUFFIXES: [&str; 4] = [".lock", ".pid", ".sock", ".socket"];

// POSIX file-type bitmasks in st_mode.
const POSIX_S_IFMT: u32 = 0o170_000;
const POSIX_S_IFSOCK: u32 = 0o140_000;
const POSIX_S_IFIFO: u32 = 0o010_000;
const POSIX_S_IFBLK: u32 = 0o060_000;
const POSIX_S_IFCHR: u32 = 0o020_000;

fn name_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(NAME_PATTERN).expect("valid snapshot name regex"))
}

fn device_slug_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(DEVICE_SLUG_PATTERN).expect("valid device slug regex"))
}

/// Snapshot metadata stored in `<data_root>/snapshots/<name>/meta.json`.
/// Fields are ordered alphabetically for deterministic sorted-key JSON output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotMeta {
    #[serde(default)]
    pub app: Option<String>,
    #[serde(default)]
    pub copy_method: String,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub device: String,
    #[serde(default)]
    pub file_count: usize,
    pub files_sha256: BTreeMap<String, ManifestEntry>,
    pub name: String,
    #[serde(default)]
    pub note: String,
    pub schema: String,
    #[serde(default)]
    pub scope: String,
    #[serde(default)]
    pub skipped_volatile: Vec<String>,
    #[serde(default)]
    pub total_bytes: u64,
}

/// Format current UTC time as `YYYY-MM-DDTHH:MM:SS.ffffffZ` (microsecond precision).
pub fn utc_now_iso() -> String {
    let ns = now_realtime_ns();
    let secs = (ns / 1_000_000_000) as i64;
    let micros = (ns % 1_000_000_000) / 1_000;
    let base = format_utc_iso8601(secs);
    let stem = base.strip_suffix('Z').unwrap_or(&base);
    format!("{stem}.{micros:06}Z")
}

/// Expand leading `~` or `~/` using `$HOME`.
pub fn expand_user(raw: &str) -> PathBuf {
    if raw == "~" {
        if let Some(home) = env::var_os("HOME")
            && !home.is_empty()
        {
            return PathBuf::from(home);
        }
    } else if let Some(rest) = raw.strip_prefix("~/")
        && let Some(home) = env::var_os("HOME")
        && !home.is_empty()
    {
        return PathBuf::from(home).join(rest);
    }
    PathBuf::from(raw)
}

/// Compute an absolute, lexically normalized path (like Python's `os.path.abspath`)
/// without requiring the path to exist or resolving symlinks.
pub fn abs_path(path: &Path) -> PathBuf {
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("/"))
            .join(path)
    };

    let mut out = PathBuf::new();
    for comp in joined.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(seg) => out.push(seg),
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from("/")
    } else {
        out
    }
}

pub fn default_data_root() -> PathBuf {
    if let Ok(env_data) = env::var("X86SIM_DATA") {
        let trimmed = env_data.trim();
        if !trimmed.is_empty() {
            return abs_path(&expand_user(trimmed));
        }
    }
    let xdg_base = match env::var("XDG_DATA_HOME") {
        Ok(val) if !val.trim().is_empty() => expand_user(val.trim()),
        _ => expand_user("~").join(".local").join("share"),
    };
    abs_path(&xdg_base.join("x86sim"))
}

pub fn resolve_data_root(explicit: Option<&str>) -> PathBuf {
    match explicit {
        Some(raw) if !raw.is_empty() => abs_path(&expand_user(raw)),
        _ => default_data_root(),
    }
}

pub fn snapshots_dir(data_root: &Path) -> PathBuf {
    data_root.join("snapshots")
}

pub fn validate_snapshot_name(name: &str) -> Result<String, SnapshotError> {
    let raw = name.trim();
    if raw.is_empty()
        || !name_regex().is_match(raw)
        || raw == "."
        || raw == ".."
        || raw.contains('/')
        || raw.contains('\\')
    {
        return Err(SnapshotError::with_code(
            format!("invalid snapshot name {name:?}: must match {NAME_PATTERN}"),
            2,
        ));
    }
    Ok(raw.to_string())
}

pub fn normalize_device_slug(device: &str) -> Result<String, SnapshotError> {
    let trimmed = device.trim();
    let raw = trimmed.strip_prefix("device-a64-").unwrap_or(trimmed);
    if raw.is_empty()
        || !device_slug_regex().is_match(raw)
        || raw.contains('/')
        || raw.contains('\\')
    {
        return Err(SnapshotError::with_code(
            format!("invalid device name {device:?}: must match {DEVICE_SLUG_PATTERN}"),
            2,
        ));
    }
    Ok(raw.to_string())
}

/// Resolve device directory supporting both `<data_root>/var/device-a64-<slug>`
/// (canonical x86sim layout) and `<data_root>/device-a64-<slug>` (flat layout).
pub fn resolve_device_dir(
    data_root: &Path,
    device: &str,
    must_exist: bool,
) -> Result<PathBuf, SnapshotError> {
    let slug = normalize_device_slug(device)?;
    let var_dir = data_root.join("var");
    let var_candidate = var_dir.join(format!("device-a64-{slug}"));
    let flat_candidate = data_root.join(format!("device-a64-{slug}"));

    if var_candidate.is_dir() {
        return Ok(var_candidate);
    }
    if flat_candidate.is_dir() {
        return Ok(flat_candidate);
    }

    if !must_exist {
        if var_dir.is_dir() {
            return Ok(var_candidate);
        }
        if let Ok(entries) = fs::read_dir(data_root) {
            for entry in entries.flatten() {
                if let Some(name) = entry.file_name().to_str()
                    && name.starts_with("device-a64-")
                    && entry.path().is_dir()
                {
                    return Ok(flat_candidate);
                }
            }
        }
        return Ok(var_candidate);
    }

    Err(SnapshotError::new(format!(
        "device '{slug}' not found (checked {} and {})",
        var_candidate.display(),
        flat_candidate.display()
    )))
}

/// Read `MCMMetadataIdentifier` from a container's binary or XML metadata plist.
pub fn read_container_bundle_id(container_dir: &Path) -> Option<String> {
    let plist_path = container_dir.join(MCM_METADATA_PLIST);
    if !plist_path.is_file() {
        return None;
    }
    let doc = plist::Value::from_file(&plist_path).ok()?;
    let dict = doc.as_dictionary()?;
    let ident = dict.get("MCMMetadataIdentifier")?.as_string()?.trim();
    if ident.is_empty() {
        None
    } else {
        Some(ident.to_string())
    }
}

/// Locate an app data container under `<dev_dir>/data/Containers/Data/Application/`
/// whose `.com.apple.mobile_container_manager.metadata.plist` matches `bundle_id`.
pub fn resolve_app_container(dev_dir: &Path, bundle_id: &str) -> Result<PathBuf, SnapshotError> {
    let apps_root = dev_dir
        .join("data")
        .join("Containers")
        .join("Data")
        .join("Application");
    if !apps_root.is_dir() {
        return Err(SnapshotError::new(format!(
            "app data containers directory not found: {}",
            apps_root.display()
        )));
    }

    let entries = read_sorted_dir_entries(&apps_root)?;
    let mut matches: Vec<(i128, PathBuf)> = Vec::new();

    for (_, cand) in entries {
        let Ok(sym_meta) = fs::symlink_metadata(&cand) else {
            continue;
        };
        if sym_meta.file_type().is_symlink() || !sym_meta.is_dir() {
            continue;
        }
        if read_container_bundle_id(&cand).as_deref() == Some(bundle_id) {
            let mtime_ns = fs::metadata(&cand).map(metadata_mtime_ns).unwrap_or(0);
            matches.push((mtime_ns, cand));
        }
    }

    if matches.is_empty() {
        return Err(SnapshotError::new(format!(
            "no app data container with MCMMetadataIdentifier == '{bundle_id}' under {}",
            apps_root.display()
        )));
    }

    // Prefer most recently modified container if multiple exist; deterministic by path.
    matches.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    Ok(matches.remove(0).1)
}

pub fn metadata_mtime_ns(meta: fs::Metadata) -> i128 {
    i128::from(meta.mtime()) * 1_000_000_000 + i128::from(meta.mtime_nsec())
}

/// Return true if an entry is a volatile runtime artifact that must be skipped
/// during snapshots and device clones (sockets, FIFOs, device nodes, `.lock`,
/// `.pid`, `.sock`, `.socket`, `simhid.sock`, `tmp/x86sim-*`).
pub fn is_volatile_entry(rel_posix: &str, name: &str, st_mode: u32) -> bool {
    let file_type = st_mode & POSIX_S_IFMT;
    if matches!(
        file_type,
        POSIX_S_IFSOCK | POSIX_S_IFIFO | POSIX_S_IFBLK | POSIX_S_IFCHR
    ) {
        return true;
    }

    let low = name.to_lowercase();
    if low == "simhid.sock" || VOLATILE_SUFFIXES.iter().any(|s| low.ends_with(s)) {
        return true;
    }

    let parts: Vec<&str> = rel_posix.split('/').filter(|p| !p.is_empty()).collect();
    parts
        .windows(2)
        .any(|w| w[0] == "tmp" && w[1].starts_with("x86sim-"))
}

fn relax_parent_perms(path: &Path) {
    if let Some(parent) = path.parent()
        && let Ok(meta) = fs::metadata(parent)
    {
        let _ = fs::set_permissions(parent, fs::Permissions::from_mode(meta.mode() | 0o700));
    }
}

/// Remove a directory tree or file, relaxing read-only permissions if needed.
pub fn rmtree_force(path: &Path) -> Result<(), SnapshotError> {
    let Ok(sym_meta) = fs::symlink_metadata(path) else {
        return Ok(());
    };

    if sym_meta.file_type().is_symlink() || !sym_meta.is_dir() {
        if let Err(err) = fs::remove_file(path) {
            if err.kind() == io::ErrorKind::PermissionDenied {
                relax_parent_perms(path);
                fs::remove_file(path)?;
            } else {
                return Err(err.into());
            }
        }
        return Ok(());
    }

    remove_dir_recursive(path)
}

fn remove_dir_recursive(dir: &Path) -> Result<(), SnapshotError> {
    // Ensure directory is readable/writable/searchable before listing or unlinking children.
    if let Ok(meta) = fs::symlink_metadata(dir)
        && (meta.mode() & 0o700) != 0o700
    {
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(meta.mode() | 0o700));
    }

    let entries = fs::read_dir(dir)?;
    for entry in entries {
        let entry = entry?;
        let child = entry.path();
        let meta = fs::symlink_metadata(&child)?;
        if !meta.file_type().is_symlink() && meta.is_dir() {
            remove_dir_recursive(&child)?;
        } else if let Err(err) = fs::remove_file(&child) {
            if err.kind() == io::ErrorKind::PermissionDenied {
                relax_parent_perms(&child);
                if !meta.file_type().is_symlink() {
                    let _ =
                        fs::set_permissions(&child, fs::Permissions::from_mode(meta.mode() | 0o600));
                }
                fs::remove_file(&child)?;
            } else {
                return Err(err.into());
            }
        }
    }

    if let Err(err) = fs::remove_dir(dir) {
        if err.kind() == io::ErrorKind::PermissionDenied {
            relax_parent_perms(dir);
            fs::remove_dir(dir)?;
        } else {
            return Err(err.into());
        }
    }
    Ok(())
}

pub fn read_sorted_dir_entries(dir: &Path) -> Result<Vec<(String, PathBuf)>, SnapshotError> {
    let mut out = Vec::new();
    let rd = fs::read_dir(dir).map_err(|exc| {
        SnapshotError::new(format!(
            "failed to list directory {}: {exc}",
            dir.display()
        ))
    })?;
    for entry in rd {
        let entry = entry.map_err(|exc| {
            SnapshotError::new(format!(
                "failed to list directory {}: {exc}",
                dir.display()
            ))
        })?;
        let name = entry.file_name().to_string_lossy().into_owned();
        out.push((name, entry.path()));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

fn scan_cleanliness(
    src_root: &Path,
    skip_volatile: bool,
) -> Result<(HashMap<String, bool>, Vec<String>), SnapshotError> {
    let mut clean_map: HashMap<String, bool> = HashMap::new();
    let mut skipped: Vec<String> = Vec::new();

    fn walk(
        cur_abs: &Path,
        cur_rel: &str,
        skip_volatile: bool,
        clean_map: &mut HashMap<String, bool>,
        skipped: &mut Vec<String>,
    ) -> Result<bool, SnapshotError> {
        let mut is_clean = true;
        let entries = read_sorted_dir_entries(cur_abs)?;

        for (name, child_abs) in entries {
            let child_rel = if cur_rel.is_empty() {
                name.clone()
            } else {
                format!("{cur_rel}/{name}")
            };
            let st = fs::symlink_metadata(&child_abs).map_err(|exc| {
                SnapshotError::new(format!("failed to stat {}: {exc}", child_abs.display()))
            })?;

            if skip_volatile && is_volatile_entry(&child_rel, &name, st.mode()) {
                skipped.push(child_rel);
                is_clean = false;
                continue;
            }

            let ft = st.file_type();
            if ft.is_dir() {
                let child_clean = walk(&child_abs, &child_rel, skip_volatile, clean_map, skipped)?;
                if !child_clean {
                    is_clean = false;
                }
            } else if !(ft.is_file() || ft.is_symlink()) {
                // Non-regular special file even if skip_volatile is false.
                skipped.push(child_rel);
                is_clean = false;
            }
        }

        clean_map.insert(cur_rel.to_string(), is_clean);
        Ok(is_clean)
    }

    walk(src_root, "", skip_volatile, &mut clean_map, &mut skipped)?;
    skipped.sort();
    Ok((clean_map, skipped))
}

fn find_on_path(bin: &str) -> Option<PathBuf> {
    let path_var = env::var_os("PATH")?;
    if path_var.is_empty() {
        return None;
    }
    for dir in env::split_paths(&path_var) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        let cand = dir.join(bin);
        if let Ok(meta) = fs::metadata(&cand)
            && meta.is_file()
            && (meta.mode() & 0o111) != 0
        {
            return Some(cand);
        }
    }
    None
}

fn run_cp_reflink(cp_bin: &Path, args: &[&Path]) -> bool {
    let mut cmd = Command::new(cp_bin);
    cmd.arg("-a").arg("--reflink=auto");
    for arg in args {
        cmd.arg(arg);
    }
    cmd.stdout(Stdio::null()).stderr(Stdio::null());
    match cmd.status() {
        Ok(status) => status.success(),
        Err(_) => false,
    }
}

fn run_cp_reflink_to_dir(cp_bin: &Path, dst_dir: &Path, sources: &[PathBuf]) -> bool {
    let mut cmd = Command::new(cp_bin);
    cmd.arg("-a")
        .arg("--reflink=auto")
        .arg("-t")
        .arg(dst_dir)
        .arg("--");
    for src in sources {
        cmd.arg(src);
    }
    cmd.stdout(Stdio::null()).stderr(Stdio::null());
    match cmd.status() {
        Ok(status) => status.success(),
        Err(_) => false,
    }
}

fn copy_stat(src: &Path, dst: &Path) {
    let Ok(meta) = fs::symlink_metadata(src) else {
        return;
    };
    if !meta.file_type().is_symlink() {
        let _ = fs::set_permissions(dst, fs::Permissions::from_mode(meta.mode() & 0o7777));
    }
    let Ok(c_dst) = CString::new(dst.as_os_str().as_bytes()) else {
        return;
    };
    let times = [
        libc::timespec {
            tv_sec: meta.atime(),
            tv_nsec: meta.atime_nsec(),
        },
        libc::timespec {
            tv_sec: meta.mtime(),
            tv_nsec: meta.mtime_nsec(),
        },
    ];
    // SAFETY: `c_dst` is a valid NUL-terminated path and `times` is a valid 2-element timespec array.
    unsafe {
        libc::utimensat(
            libc::AT_FDCWD,
            c_dst.as_ptr(),
            times.as_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        );
    }
}

fn copy_file_preserve(src: &Path, dst: &Path) -> io::Result<()> {
    let mut reader = File::open(src)?;
    let mut writer = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dst)?;
    let mut buf = [0u8; CHUNK_SIZE];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        writer.write_all(&buf[..n])?;
    }
    drop(writer);
    copy_stat(src, dst);
    Ok(())
}

/// Pure-Rust fallback tree copy preserving symlinks, permissions, and mtimes.
fn copy_tree_native(
    src_root: &Path,
    dst_root: &Path,
    skip_volatile: bool,
) -> Result<(), SnapshotError> {
    fn copy_dir(
        cur_src: &Path,
        cur_dst: &Path,
        cur_rel: &str,
        skip_volatile: bool,
    ) -> Result<(), SnapshotError> {
        fs::create_dir_all(cur_dst)?;
        let entries = read_sorted_dir_entries(cur_src)?;
        for (name, child_src) in entries {
            let child_dst = cur_dst.join(&name);
            let child_rel = if cur_rel.is_empty() {
                name.clone()
            } else {
                format!("{cur_rel}/{name}")
            };
            let st = fs::symlink_metadata(&child_src)?;

            if skip_volatile && is_volatile_entry(&child_rel, &name, st.mode()) {
                continue;
            }

            let ft = st.file_type();
            if ft.is_dir() {
                copy_dir(&child_src, &child_dst, &child_rel, skip_volatile)?;
            } else if ft.is_symlink() {
                let target = fs::read_link(&child_src)?;
                symlink(&target, &child_dst)?;
            } else if ft.is_file() {
                copy_file_preserve(&child_src, &child_dst)?;
            }
        }
        copy_stat(cur_src, cur_dst);
        Ok(())
    }

    copy_dir(src_root, dst_root, "", skip_volatile)
}

/// Copy `src_root` -> `dst_root` using `cp -a --reflink=auto` where possible,
/// skipping volatile runtime files/sockets/FIFOs and falling back cleanly to
/// pure-Rust copy if `cp` is unavailable or fails.
///
/// Returns `(copy_method, skipped_volatile_paths)`.
pub fn copy_tree_cow(
    src_root: &Path,
    dst_root: &Path,
    skip_volatile: bool,
) -> Result<(String, Vec<String>), SnapshotError> {
    let cp_bin = find_on_path("cp");
    copy_tree_cow_with_cp(src_root, dst_root, skip_volatile, cp_bin.as_deref())
}

pub fn copy_tree_cow_with_cp(
    src_root: &Path,
    dst_root: &Path,
    skip_volatile: bool,
    cp_bin: Option<&Path>,
) -> Result<(String, Vec<String>), SnapshotError> {
    if !src_root.is_dir() {
        return Err(SnapshotError::new(format!(
            "source directory does not exist: {}",
            src_root.display()
        )));
    }
    let src_real = fs::canonicalize(src_root)?;
    if fs::symlink_metadata(dst_root).is_ok() {
        return Err(SnapshotError::new(format!(
            "internal error: staging destination already exists: {}",
            dst_root.display()
        )));
    }

    let (clean_map, skipped) = scan_cleanliness(&src_real, skip_volatile)?;

    if let Some(cp) = cp_bin {
        let cp_result: Result<(), ()> = if clean_map.get("").copied().unwrap_or(false) {
            if run_cp_reflink(cp, &[Path::new("--"), &src_real, dst_root]) {
                Ok(())
            } else {
                Err(())
            }
        } else {
            copy_dirty_with_cp(cp, &src_real, dst_root, "", skip_volatile, &clean_map)
        };

        if cp_result.is_ok() {
            return Ok(("reflink".to_string(), skipped));
        }
        let _ = rmtree_force(dst_root);
    }

    copy_tree_native(&src_real, dst_root, skip_volatile)?;
    Ok(("rust".to_string(), skipped))
}

fn copy_dirty_with_cp(
    cp_bin: &Path,
    cur_src: &Path,
    cur_dst: &Path,
    cur_rel: &str,
    skip_volatile: bool,
    clean_map: &HashMap<String, bool>,
) -> Result<(), ()> {
    fs::create_dir_all(cur_dst).map_err(|_| ())?;
    let entries = read_sorted_dir_entries(cur_src).map_err(|_| ())?;

    let mut batch_paths: Vec<PathBuf> = Vec::new();
    let mut dirty_subdirs: Vec<(PathBuf, PathBuf, String)> = Vec::new();

    for (name, child_src) in entries {
        let child_dst = cur_dst.join(&name);
        let child_rel = if cur_rel.is_empty() {
            name.clone()
        } else {
            format!("{cur_rel}/{name}")
        };
        let st = fs::symlink_metadata(&child_src).map_err(|_| ())?;

        if skip_volatile && is_volatile_entry(&child_rel, &name, st.mode()) {
            continue;
        }

        let ft = st.file_type();
        if ft.is_dir() {
            if clean_map.get(&child_rel).copied().unwrap_or(false) {
                batch_paths.push(child_src);
            } else {
                dirty_subdirs.push((child_src, child_dst, child_rel));
            }
        } else if ft.is_file() || ft.is_symlink() {
            batch_paths.push(child_src);
        }
    }

    for chunk in batch_paths.chunks(CP_BATCH_SIZE) {
        if !run_cp_reflink_to_dir(cp_bin, cur_dst, chunk) {
            return Err(());
        }
    }

    for (child_src, child_dst, child_rel) in dirty_subdirs {
        copy_dirty_with_cp(
            cp_bin,
            &child_src,
            &child_dst,
            &child_rel,
            skip_volatile,
            clean_map,
        )?;
    }

    copy_stat(cur_src, cur_dst);
    Ok(())
}

// ---------- Manifest Hashing & Verification ----------

fn bytes_to_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

pub fn sha256_bytes(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    bytes_to_hex(&digest)
}

pub fn sha256_file(path: &Path) -> Result<(u64, String), SnapshotError> {
    let mut fh = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut total: u64 = 0;
    let mut buf = [0u8; CHUNK_SIZE];
    loop {
        let n = fh.read(&mut buf)?;
        if n == 0 {
            break;
        }
        total += n as u64;
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    Ok((total, bytes_to_hex(&digest)))
}

/// Build deterministic `files_sha256` manifest from a copied directory tree.
/// Returns `(files_sha256, file_count, total_bytes)`.
pub fn build_manifest(
    root_dir: &Path,
) -> Result<(BTreeMap<String, ManifestEntry>, usize, u64), SnapshotError> {
    let mut files: BTreeMap<String, ManifestEntry> = BTreeMap::new();
    let mut total_bytes: u64 = 0;

    fn walk(
        cur_abs: &Path,
        cur_rel: &str,
        files: &mut BTreeMap<String, ManifestEntry>,
        total_bytes: &mut u64,
    ) -> Result<(), SnapshotError> {
        let entries = read_sorted_dir_entries(cur_abs)?;
        for (name, child_abs) in entries {
            let child_rel = if cur_rel.is_empty() {
                name
            } else {
                format!("{cur_rel}/{name}")
            };
            let st = fs::symlink_metadata(&child_abs)?;
            let ft = st.file_type();
            if ft.is_dir() {
                walk(&child_abs, &child_rel, files, total_bytes)?;
            } else if ft.is_file() {
                let (size, digest) = sha256_file(&child_abs)?;
                files.insert(child_rel, ManifestEntry::regular_file(size, digest));
                *total_bytes += size;
            } else if ft.is_symlink() {
                let target = fs::read_link(&child_abs)?.to_string_lossy().into_owned();
                let preimage = format!("symlink:{target}");
                let digest = sha256_bytes(preimage.as_bytes());
                let size = target.len() as u64;
                files.insert(child_rel, ManifestEntry::symlink(target, size, digest));
            }
        }
        Ok(())
    }

    walk(root_dir, "", &mut files, &mut total_bytes)?;
    let count = files.len();
    Ok((files, count, total_bytes))
}

/// Verify `payload_dir` matches `expected_files` byte-for-byte before touching target.
pub fn verify_manifest(
    payload_dir: &Path,
    expected_files: &BTreeMap<String, ManifestEntry>,
) -> Result<(), SnapshotError> {
    if !payload_dir.is_dir() {
        return Err(SnapshotError::new(format!(
            "snapshot payload directory missing: {}",
            payload_dir.display()
        )));
    }
    let (actual_files, _, _) = build_manifest(payload_dir)?;

    let mut missing: Vec<&str> = Vec::new();
    let mut unexpected: Vec<&str> = Vec::new();
    let mut corrupted: Vec<&str> = Vec::new();

    for (rel, exp) in expected_files {
        match actual_files.get(rel) {
            None => missing.push(rel.as_str()),
            Some(act) => {
                if !exp.matches(act) {
                    corrupted.push(rel.as_str());
                }
            }
        }
    }

    for rel in actual_files.keys() {
        if !expected_files.contains_key(rel) {
            unexpected.push(rel.as_str());
        }
    }

    if !missing.is_empty() || !unexpected.is_empty() || !corrupted.is_empty() {
        let mut parts: Vec<String> = Vec::new();
        if !missing.is_empty() {
            parts.push(format!("missing={:?}", &missing[..missing.len().min(5)]));
        }
        if !unexpected.is_empty() {
            parts.push(format!(
                "unexpected={:?}",
                &unexpected[..unexpected.len().min(5)]
            ));
        }
        if !corrupted.is_empty() {
            parts.push(format!(
                "corrupted={:?}",
                &corrupted[..corrupted.len().min(5)]
            ));
        }
        return Err(SnapshotError::new(format!(
            "snapshot manifest integrity check failed ({})",
            parts.join(", ")
        )));
    }

    Ok(())
}

pub fn load_snapshot_meta(
    data_root: &Path,
    name: &str,
) -> Result<(PathBuf, SnapshotMeta), SnapshotError> {
    let snap_name = validate_snapshot_name(name)?;
    let snap_dir = snapshots_dir(data_root).join(&snap_name);
    let meta_path = snap_dir.join("meta.json");
    if !meta_path.is_file() {
        return Err(SnapshotError::new(format!(
            "snapshot not found: {snap_name} ({})",
            meta_path.display()
        )));
    }
    let raw_text = fs::read_to_string(&meta_path).map_err(|exc| {
        SnapshotError::new(format!(
            "failed to parse snapshot metadata {}: {exc}",
            meta_path.display()
        ))
    })?;
    let val: serde_json::Value = serde_json::from_str(&raw_text).map_err(|exc| {
        SnapshotError::new(format!(
            "failed to parse snapshot metadata {}: {exc}",
            meta_path.display()
        ))
    })?;

    let obj = val.as_object().ok_or_else(|| {
        SnapshotError::new(format!(
            "unsupported snapshot schema in {}: expected '{SCHEMA_VERSION}'",
            meta_path.display()
        ))
    })?;
    if obj.get("schema").and_then(serde_json::Value::as_str) != Some(SCHEMA_VERSION) {
        return Err(SnapshotError::new(format!(
            "unsupported snapshot schema in {}: expected '{SCHEMA_VERSION}'",
            meta_path.display()
        )));
    }
    if !obj
        .get("files_sha256")
        .is_some_and(serde_json::Value::is_object)
    {
        return Err(SnapshotError::new(format!(
            "corrupt snapshot metadata {}: missing files_sha256",
            meta_path.display()
        )));
    }

    let meta: SnapshotMeta = serde_json::from_value(val).map_err(|exc| {
        SnapshotError::new(format!(
            "corrupt snapshot metadata {}: {exc}",
            meta_path.display()
        ))
    })?;

    Ok((snap_dir, meta))
}

/// Atomically move `stage_dir` into `target_dir`. If `target_dir` exists, back it up
/// briefly and roll back if the swap fails.
pub fn atomic_swap_dir(stage_dir: &Path, target_dir: &Path) -> Result<(), SnapshotError> {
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

    let mut backup_dir: Option<PathBuf> = None;
    if fs::symlink_metadata(target_dir).is_ok() {
        let bak = parent.join(format!(".{base}.bak.{}", std::process::id()));
        rmtree_force(&bak)?;
        fs::rename(target_dir, &bak)?;
        backup_dir = Some(bak);
    }

    match fs::rename(stage_dir, target_dir) {
        Ok(()) => {
            if let Some(bak) = backup_dir
                && let Err(cleanup_err) = rmtree_force(&bak)
            {
                eprintln!(
                    "onix-ios-snapshot: warning: swapped {} but failed to remove backup {}: {}",
                    target_dir.display(),
                    bak.display(),
                    cleanup_err.message
                );
            }
            Ok(())
        }
        Err(err) => {
            if let Some(bak) = backup_dir
                && fs::symlink_metadata(&bak).is_ok()
                && fs::symlink_metadata(target_dir).is_err()
            {
                let _ = fs::rename(&bak, target_dir);
            }
            Err(err.into())
        }
    }
}
