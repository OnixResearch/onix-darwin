// SPDX-License-Identifier: Apache-2.0

//! Runtime, Darling, surface/window binary, interpose source, compiler, and
//! Mach-O linker auto-discovery (pure runtime local discovery; zero Nix store
//! references to x86sim, qemu-vphone, clang, or lld).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::{PROBE_SCHEMA, abspath, abspath_expanded, is_executable, shlex_split};

pub const PROBE_FRAMEWORKS: &[&str] = &["Foundation", "UIKit", "Metal", "QuartzCore"];

#[derive(Debug, Clone)]
pub struct ShimSource {
    pub found: bool,
    pub source_dir: Option<String>,
    pub c_file: Option<String>,
    pub h_file: Option<String>,
    pub tbd_file: Option<String>,
    pub demo_c_file: Option<String>,
    pub searched: Vec<String>,
}

#[must_use]
pub fn default_data_root(data_root_arg: Option<&str>) -> String {
    if let Some(arg) = data_root_arg
        && !arg.is_empty()
    {
        return abspath_expanded(arg);
    }
    if let Ok(val) = std::env::var("X86SIM_DATA")
        && !val.is_empty()
    {
        return abspath_expanded(&val);
    }
    if let Ok(val) = std::env::var("X86SIM_ROOT")
        && !val.is_empty()
    {
        return abspath_expanded(&val);
    }
    let xdg_data = std::env::var("XDG_DATA_HOME")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            let home = std::env::var("HOME").unwrap_or_else(|_| "/".to_owned());
            PathBuf::from(home)
                .join(".local")
                .join("share")
                .to_string_lossy()
                .into_owned()
        });
    abspath(&PathBuf::from(xdg_data).join("x86sim").to_string_lossy())
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum SortToken {
    Text(String),
    Num(String),
}

#[must_use]
pub fn version_sort_key(path: &str) -> Vec<SortToken> {
    let base = Path::new(path)
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut key = Vec::new();
    let mut chars = base.chars().peekable();
    while let Some(&c) = chars.peek() {
        if c.is_ascii_digit() {
            let mut digits = String::new();
            while let Some(&d) = chars.peek() {
                if d.is_ascii_digit() {
                    digits.push(d);
                    chars.next();
                } else {
                    break;
                }
            }
            let num: u64 = digits.parse().unwrap_or(u64::MAX);
            key.push(SortToken::Num(format!("{num:012}")));
        } else {
            let mut txt = String::new();
            while let Some(&t) = chars.peek() {
                if !t.is_ascii_digit() {
                    txt.push(t);
                    chars.next();
                } else {
                    break;
                }
            }
            key.push(SortToken::Text(txt));
        }
    }
    key
}

fn read_dir_entries(dir: &Path) -> Vec<PathBuf> {
    let Ok(rd) = fs::read_dir(dir) else {
        return Vec::new();
    };
    rd.filter_map(|e| e.ok().map(|ent| ent.path())).collect()
}

#[must_use]
pub fn discover_runtime_root(
    runtime_arg: Option<&str>,
    data_root: Option<&str>,
) -> Option<String> {
    if let Some(arg) = runtime_arg
        && !arg.is_empty()
    {
        return Some(abspath_expanded(arg));
    }
    for key in ["X86SIM_RUNTIME", "A64_RUNTIME"] {
        if let Ok(val) = std::env::var(key)
            && !val.is_empty()
            && Path::new(&val).is_dir()
        {
            return Some(abspath_expanded(&val));
        }
    }

    let root = default_data_root(data_root);
    let runtimes_dir = Path::new(&root).join("runtimes");
    let mut candidates: Vec<PathBuf> = Vec::new();
    for entry in read_dir_entries(&runtimes_dir) {
        let Some(name) = entry.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if !name.starts_with("ios-") {
            continue;
        }
        let rt = entry.join("RuntimeRoot");
        if rt.is_dir() {
            candidates.push(rt);
        }
    }
    if candidates.is_empty() {
        return None;
    }

    candidates.sort_by(|a, b| {
        let rank = |p: &Path| {
            let parent = p
                .parent()
                .and_then(|pr| pr.file_name())
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            let is_arm64: u8 = if parent.to_ascii_lowercase().contains("arm64") {
                1
            } else {
                0
            };
            (is_arm64, version_sort_key(&parent))
        };
        rank(b).cmp(&rank(a))
    });

    Some(abspath(&candidates[0].to_string_lossy()))
}

#[must_use]
pub fn discover_darling_bin(
    darling_arg: Option<&str>,
    data_root: Option<&str>,
) -> Option<String> {
    if let Some(arg) = darling_arg
        && !arg.is_empty()
    {
        return Some(abspath_expanded(arg));
    }
    if let Ok(val) = std::env::var("X86SIM_DARLING")
        && !val.is_empty()
        && Path::new(&val).is_file()
    {
        return Some(abspath_expanded(&val));
    }

    let root = default_data_root(data_root);
    let app_dir = Path::new(&root).join("app");

    // 1. Prefer userns Darling wrapper under <data-root>/app/*/darling-userns/bin/darling
    let mut userns_candidates: Vec<(Vec<SortToken>, PathBuf)> = Vec::new();
    for entry in read_dir_entries(&app_dir) {
        let cand = entry.join("darling-userns").join("bin").join("darling");
        if cand.is_file() {
            userns_candidates.push((version_sort_key(&entry.to_string_lossy()), cand));
        }
    }
    if !userns_candidates.is_empty() {
        userns_candidates.sort_by(|a, b| b.0.cmp(&a.0));
        return Some(abspath(&userns_candidates[0].1.to_string_lossy()));
    }

    // 2. Fallback to <data-root>/darling-prefix/bin/darling
    let prefix_darling = Path::new(&root)
        .join("darling-prefix")
        .join("bin")
        .join("darling");
    if prefix_darling.is_file() {
        return Some(abspath(&prefix_darling.to_string_lossy()));
    }

    // 3. Fallback to <data-root>/app/*/darling/bin/darling
    let mut raw_candidates: Vec<(Vec<SortToken>, PathBuf)> = Vec::new();
    for entry in read_dir_entries(&app_dir) {
        let cand = entry.join("darling").join("bin").join("darling");
        if cand.is_file() {
            raw_candidates.push((version_sort_key(&entry.to_string_lossy()), cand));
        }
    }
    if !raw_candidates.is_empty() {
        raw_candidates.sort_by(|a, b| b.0.cmp(&a.0));
        return Some(abspath(&raw_candidates[0].1.to_string_lossy()));
    }

    None
}

#[must_use]
pub fn probe_runtime(
    runtime_arg: Option<&str>,
    data_root_arg: Option<&str>,
    darling_arg: Option<&str>,
) -> Value {
    let data_root = default_data_root(data_root_arg);
    let runtime_root = discover_runtime_root(runtime_arg, Some(&data_root));
    let darling_bin = discover_darling_bin(darling_arg, Some(&data_root));

    let mut missing: Vec<String> = Vec::new();
    let mut dyld_sim: Option<String> = None;
    let mut dyld_cache: Option<String> = None;
    let mut dyld_cache_files: Vec<String> = Vec::new();
    let mut frameworks: BTreeMap<String, bool> = PROBE_FRAMEWORKS
        .iter()
        .map(|&fw| (fw.to_owned(), false))
        .collect();

    if let Some(rt) = runtime_root.as_deref()
        && Path::new(rt).is_dir()
    {
        let cand_dyld_sim = Path::new(rt).join("usr").join("lib").join("dyld_sim");
        if cand_dyld_sim.is_file() {
            dyld_sim = Some(cand_dyld_sim.to_string_lossy().into_owned());
        } else {
            missing.push("usr/lib/dyld_sim".to_owned());
        }

        let cache_dir = Path::new(rt)
            .join("System")
            .join("Library")
            .join("Caches")
            .join("com.apple.dyld");
        let mut matched: Vec<String> = read_dir_entries(&cache_dir)
            .into_iter()
            .filter(|p| {
                p.is_file()
                    && p.file_name()
                        .and_then(|s| s.to_str())
                        .is_some_and(|n| n.starts_with("dyld_sim_shared_cache_arm64"))
            })
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        matched.sort();

        if !matched.is_empty() {
            let exact = cache_dir
                .join("dyld_sim_shared_cache_arm64")
                .to_string_lossy()
                .into_owned();
            dyld_cache = if matched.iter().any(|p| p == &exact) {
                Some(exact)
            } else {
                Some(matched[0].clone())
            };
            dyld_cache_files = matched;
        } else {
            missing.push("System/Library/Caches/com.apple.dyld/dyld_sim_shared_cache_arm64*".to_owned());
        }

        for &fw in PROBE_FRAMEWORKS {
            let fw_dir = Path::new(rt)
                .join("System")
                .join("Library")
                .join("Frameworks")
                .join(format!("{fw}.framework"));
            let present = fw_dir.exists();
            frameworks.insert(fw.to_owned(), present);
            if fw == "Foundation" && !present {
                missing.push("System/Library/Frameworks/Foundation.framework".to_owned());
            }
        }
    } else {
        missing.push("runtime_root".to_owned());
        missing.push("usr/lib/dyld_sim".to_owned());
        missing.push("System/Library/Caches/com.apple.dyld/dyld_sim_shared_cache_arm64*".to_owned());
        missing.push("System/Library/Frameworks/Foundation.framework".to_owned());
    }

    let darling_ready = darling_bin
        .as_deref()
        .is_some_and(|p| is_executable(Path::new(p)));
    if !darling_ready {
        missing.push("darling_bin".to_owned());
    }

    let foundation_ok = frameworks.get("Foundation").copied().unwrap_or(false);
    let milestone1_ready = runtime_root
        .as_deref()
        .is_some_and(|rt| Path::new(rt).is_dir())
        && dyld_sim.is_some()
        && dyld_cache.is_some()
        && foundation_ok
        && darling_ready;

    json!({
        "ok": milestone1_ready,
        "schema": PROBE_SCHEMA,
        "data_root": data_root,
        "runtime_root": runtime_root,
        "dyld_sim": dyld_sim,
        "dyld_cache": dyld_cache,
        "dyld_cache_files": dyld_cache_files,
        "frameworks": frameworks,
        "darling_bin": if darling_ready { darling_bin } else { None },
        "milestone1_ready": milestone1_ready,
        "missing": missing,
    })
}

#[must_use]
pub fn which_in_path(name: &str) -> Option<String> {
    if name.contains(std::path::MAIN_SEPARATOR) {
        let p = abspath(name);
        return if is_executable(Path::new(&p)) {
            Some(p)
        } else {
            None
        };
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let cand = dir.join(name);
        if is_executable(&cand) {
            return Some(abspath(&cand.to_string_lossy()));
        }
    }
    None
}

fn current_exe_dir() -> Option<PathBuf> {
    // Prefer argv[0] if it contains a path separator (preserves symlinked bin/ layout),
    // falling back to std::env::current_exe().
    if let Some(arg0) = std::env::args().next()
        && arg0.contains(std::path::MAIN_SEPARATOR)
    {
        let abs0 = abspath(&arg0);
        if let Some(parent) = Path::new(&abs0).parent() {
            return Some(parent.to_path_buf());
        }
    }
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
}

#[must_use]
pub fn discover_surface_bin(surface_bin_arg: Option<&str>) -> Option<String> {
    if let Some(arg) = surface_bin_arg
        && !arg.is_empty()
    {
        return Some(abspath_expanded(arg));
    }
    if let Some(dir) = current_exe_dir() {
        let sibling = dir.join("onix-ios-direct-surface");
        if is_executable(&sibling) {
            return Some(abspath(&sibling.to_string_lossy()));
        }
    }
    which_in_path("onix-ios-direct-surface")
}

#[must_use]
pub fn discover_window_bin(window_bin_arg: Option<&str>) -> Option<String> {
    if let Some(arg) = window_bin_arg
        && !arg.is_empty()
    {
        return Some(abspath_expanded(arg));
    }
    for name in ["onix-ios-window-wl", "onix-ios-window"] {
        if let Some(found) = which_in_path(name) {
            return Some(found);
        }
    }
    None
}

#[must_use]
pub fn discover_shim_source(source_dir_arg: Option<&str>) -> ShimSource {
    let mut candidates: Vec<String> = Vec::new();
    if let Some(arg) = source_dir_arg
        && !arg.is_empty()
    {
        candidates.push(abspath_expanded(arg));
    }
    if let Ok(env_dir) = std::env::var("ONIX_DIRECT_SURFACE_INTERPOSE_DIR")
        && !env_dir.is_empty()
    {
        candidates.push(abspath_expanded(&env_dir));
    }
    if let Some(exe_dir) = current_exe_dir() {
        // Installed Nix package layout: <out>/bin/onix-ios-direct-exec -> <out>/share/onix-ios-direct-exec/interpose
        let share_cand = exe_dir
            .join("..")
            .join("share")
            .join("onix-ios-direct-exec")
            .join("interpose");
        candidates.push(abspath(&share_cand.to_string_lossy()));
        // Repo/sibling layout
        candidates.push(abspath(&exe_dir.join("interpose").to_string_lossy()));
    }

    for cand in &candidates {
        let base = Path::new(cand);
        let c_file = base.join("onix_direct_surface_shim.c");
        let h_file = base.join("onix_direct_surface_shim.h");
        let tbd_file = base.join("libSystem.B.tbd");
        let demo_c_file = base.join("onix_direct_demo_app.c");
        if c_file.is_file() {
            return ShimSource {
                found: true,
                source_dir: Some(cand.clone()),
                c_file: Some(c_file.to_string_lossy().into_owned()),
                h_file: h_file
                    .is_file()
                    .then(|| h_file.to_string_lossy().into_owned()),
                tbd_file: tbd_file
                    .is_file()
                    .then(|| tbd_file.to_string_lossy().into_owned()),
                demo_c_file: demo_c_file
                    .is_file()
                    .then(|| demo_c_file.to_string_lossy().into_owned()),
                searched: candidates,
            };
        }
    }

    ShimSource {
        found: false,
        source_dir: None,
        c_file: None,
        h_file: None,
        tbd_file: None,
        demo_c_file: None,
        searched: candidates,
    }
}

#[must_use]
pub fn discover_shim_compiler(
    target: &str,
    compiler_arg: Option<&str>,
) -> (Option<Vec<String>>, String) {
    if let Some(arg) = compiler_arg
        && !arg.is_empty()
    {
        let mut parts = shlex_split(arg);
        if parts.is_empty() {
            return (None, "unknown".to_owned());
        }
        let exe = parts[0].clone();
        let resolved = if exe.contains(std::path::MAIN_SEPARATOR) {
            Some(abspath(&exe))
        } else {
            which_in_path(&exe)
        };
        let Some(res) = resolved else {
            let base = Path::new(&exe)
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or(exe);
            return (Some(parts), base);
        };
        let base = Path::new(&res)
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| res.clone());
        parts[0] = res;
        let kind = if base == "zig" && parts.get(1).is_some_and(|s| s == "cc") {
            "zig-cc".to_owned()
        } else {
            base
        };
        return (Some(parts), kind);
    }

    if target == "ios-sim-arm64" {
        if let Some(clang) = which_in_path("clang") {
            return (Some(vec![clang]), "clang".to_owned());
        }
        if let Some(zig) = which_in_path("zig") {
            return (Some(vec![zig, "cc".to_owned()]), "zig-cc".to_owned());
        }
        return (None, "missing".to_owned());
    }

    if let Ok(env_cc) = std::env::var("CC")
        && !env_cc.is_empty()
    {
        let mut parts = shlex_split(&env_cc);
        if !parts.is_empty() {
            let resolved = if parts[0].contains(std::path::MAIN_SEPARATOR) {
                Some(abspath(&parts[0]))
            } else {
                which_in_path(&parts[0])
            };
            if let Some(res) = resolved {
                let base = Path::new(&res)
                    .file_name()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_else(|| res.clone());
                parts[0] = res;
                return (Some(parts), base);
            }
        }
    }

    for name in ["cc", "gcc", "clang"] {
        if let Some(found) = which_in_path(name) {
            return (Some(vec![found]), name.to_owned());
        }
    }
    if let Some(zig) = which_in_path("zig") {
        return (Some(vec![zig, "cc".to_owned()]), "zig-cc".to_owned());
    }
    (None, "missing".to_owned())
}

#[must_use]
pub fn discover_macho_linker(linker_arg: Option<&str>) -> (Option<Vec<String>>, String) {
    if let Some(arg) = linker_arg
        && !arg.is_empty()
    {
        let mut parts = shlex_split(arg);
        if parts.is_empty() {
            return (None, "unknown".to_owned());
        }
        let exe = parts[0].clone();
        let resolved = if exe.contains(std::path::MAIN_SEPARATOR) {
            Some(abspath(&exe))
        } else {
            which_in_path(&exe)
        };
        let Some(res) = resolved else {
            let base = Path::new(&exe)
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or(exe);
            return (None, base);
        };
        let base = Path::new(&res)
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| res.clone());
        parts[0] = res;
        if base == "lld" && !parts.iter().any(|p| p == "-flavor") {
            parts.push("-flavor".to_owned());
            parts.push("darwin".to_owned());
            return (Some(parts), "lld-darwin".to_owned());
        }
        return (Some(parts), base);
    }

    if let Some(ld64) = which_in_path("ld64.lld") {
        return (Some(vec![ld64]), "ld64.lld".to_owned());
    }
    if let Some(lld) = which_in_path("lld") {
        return (
            Some(vec![lld, "-flavor".to_owned(), "darwin".to_owned()]),
            "lld-darwin".to_owned(),
        );
    }
    (None, "missing".to_owned())
}
