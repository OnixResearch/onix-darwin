// SPDX-License-Identifier: Apache-2.0
//! Onix App Center (`store` subcommand): installed-bundle scanner, state builder,
//! headless UTF-8 dashboard renderer, JSON state dumper, and interactive ANSI TUI.

use crate::catalog::{load_catalog, search_apps};
use crate::error::{
    CATALOG_SCHEMA, CatalogError, VERSION, abs_path, clip, glob_paths, home_dir, ljust,
    rel_path_str, resolve_onix_ios_bin, resolve_snapshot_bin, shell_join,
};
use crate::macho::{plist_str, read_plist_dict};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

pub fn store_keybindings() -> Value {
    json!([
        {"key": "i", "label": "Install", "action": "install", "command": "install-github / install"},
        {"key": "r", "label": "Launch", "action": "launch", "command": "onix-ios open <bundle_id> --wayland-native"},
        {"key": "s", "label": "Snapshot", "action": "snapshot", "command": "onix-ios-snapshot save"},
        {"key": "n", "label": "Scaffold Demo", "action": "scaffold", "command": "scaffold-demo"},
        {"key": "b", "label": "Build Local", "action": "build_local", "command": "build-local"},
        {"key": "/", "label": "Search", "action": "search", "command": "live filter"},
        {"key": "Tab", "label": "Category", "action": "category", "command": "cycle category tabs"},
        {"key": "f", "label": "iPad Filter", "action": "ipad_filter", "command": "toggle --ipad-only"},
        {"key": "q", "label": "Quit", "action": "quit", "command": "exit Onix App Center"},
    ])
}

#[derive(Debug, Clone)]
pub struct InstalledBundle {
    pub bundle_id: String,
    pub bundle_name: String,
    pub bundle_version: String,
    pub app_bundle: String,
}

impl InstalledBundle {
    pub fn to_json(&self) -> Value {
        json!({
            "bundle_id": self.bundle_id,
            "bundle_name": self.bundle_name,
            "bundle_version": self.bundle_version,
            "app_bundle": self.app_bundle,
        })
    }
}

fn record_installed_bundle(app_dir: &Path, installed: &mut BTreeMap<String, InstalledBundle>) {
    let plist_path = app_dir.join("Info.plist");
    let Ok(pl) = read_plist_dict(&plist_path) else {
        return;
    };
    let bid = plist_str(&pl, "CFBundleIdentifier").trim().to_string();
    if bid.is_empty() {
        return;
    }
    let key = bid.to_ascii_lowercase();
    if installed.contains_key(&key) {
        return;
    }
    let bundle_name = {
        let disp = plist_str(&pl, "CFBundleDisplayName");
        if !disp.is_empty() {
            disp
        } else {
            let nm = plist_str(&pl, "CFBundleName");
            if !nm.is_empty() {
                nm
            } else {
                app_dir
                    .file_name()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default()
            }
        }
    };
    let bundle_version = {
        let short = plist_str(&pl, "CFBundleShortVersionString");
        if !short.is_empty() {
            short
        } else {
            plist_str(&pl, "CFBundleVersion")
        }
    };
    installed.insert(
        key,
        InstalledBundle {
            bundle_id: bid,
            bundle_name,
            bundle_version,
            app_bundle: app_dir.to_string_lossy().into_owned(),
        },
    );
}

fn walk_installed_bundles(
    root: &Path,
    cur: &Path,
    installed: &mut BTreeMap<String, InstalledBundle>,
) {
    let rel_depth = if cur == root {
        0
    } else {
        rel_path_str(cur, root).split('/').count()
    };
    if rel_depth > 5 {
        return;
    }
    let Ok(rd) = fs::read_dir(cur) else {
        return;
    };
    let mut dirs: Vec<(String, PathBuf)> = rd
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            if p.is_dir() {
                Some((e.file_name().to_string_lossy().into_owned(), p))
            } else {
                None
            }
        })
        .collect();
    dirs.sort_by(|a, b| a.0.cmp(&b.0));

    for (name, path) in dirs {
        if name.ends_with(".app") {
            if path.join("Info.plist").is_file() {
                record_installed_bundle(&path, installed);
            }
            continue;
        }
        walk_installed_bundles(root, &path, installed);
    }
}

pub fn scan_installed_bundles(
    installed_dirs: Option<&[String]>,
) -> (Vec<String>, BTreeMap<String, InstalledBundle>) {
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Some(dirs) = installed_dirs
        && !dirs.is_empty()
    {
        for d in dirs {
            if !d.is_empty() {
                roots.push(abs_path(d));
            }
        }
    } else {
        if let Ok(env_dir) = env::var("ONIX_IOS_INSTALLED_DIR")
            && !env_dir.is_empty()
        {
            roots.push(abs_path(env_dir));
        }
        if let Ok(x86sim_data) = env::var("X86SIM_DATA")
            && !x86sim_data.is_empty()
        {
            let base = PathBuf::from(&x86sim_data);
            roots.extend(glob_paths(
                &base
                    .join("devices")
                    .join("*")
                    .join("data")
                    .join("Containers")
                    .join("Bundle")
                    .join("Application")
                    .to_string_lossy(),
            ));
            roots.extend(glob_paths(
                &base
                    .join("devices")
                    .join("*")
                    .join("data")
                    .join("Applications")
                    .to_string_lossy(),
            ));
        }
        let xdg_data = env::var("XDG_DATA_HOME")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home_dir().join(".local").join("share"));
        roots.extend(glob_paths(
            &xdg_data
                .join("x86sim")
                .join("devices")
                .join("*")
                .join("data")
                .join("Containers")
                .join("Bundle")
                .join("Application")
                .to_string_lossy(),
        ));
        roots.push(xdg_data.join("onix-darwin").join("apps"));
    }

    let mut scanned_roots: Vec<String> = Vec::new();
    let mut installed: BTreeMap<String, InstalledBundle> = BTreeMap::new();

    for root in roots {
        if !root.is_dir() {
            continue;
        }
        scanned_roots.push(root.to_string_lossy().into_owned());
        if root.to_string_lossy().ends_with(".app") && root.join("Info.plist").is_file() {
            record_installed_bundle(&root, &mut installed);
            continue;
        }
        walk_installed_bundles(&root, &root, &mut installed);
    }

    (scanned_roots, installed)
}

pub struct StoreStateParams<'a> {
    pub category: Option<&'a str>,
    pub ipad_only: bool,
    pub search_query: &'a str,
    pub selected_id: Option<&'a str>,
    pub device: &'a str,
    pub onix_ios_bin: &'a str,
    pub snapshot_bin: &'a str,
    pub scanned_dirs: &'a [String],
}

pub fn build_store_state(
    all_apps: &[Value],
    installed_map: &BTreeMap<String, InstalledBundle>,
    params: &StoreStateParams<'_>,
) -> Value {
    let active_cat_raw = params.category.unwrap_or("all").trim().to_ascii_lowercase();
    let active_cat = if active_cat_raw.is_empty() {
        "all".to_string()
    } else {
        active_cat_raw
    };

    let mut cat_counts: BTreeMap<String, usize> = BTreeMap::new();
    for app in all_apps {
        let c = app["category"].as_str().unwrap_or("").to_ascii_lowercase();
        *cat_counts.entry(c).or_insert(0) += 1;
    }

    let mut categories: Vec<Value> = vec![json!({
        "name": "all",
        "count": all_apps.len(),
        "active": active_cat == "all",
    })];
    for (c, count) in cat_counts {
        categories.push(json!({
            "name": c,
            "count": count,
            "active": active_cat == c,
        }));
    }

    let mut filtered: Vec<Value> = all_apps.to_vec();
    if active_cat != "all" {
        filtered.retain(|a| {
            a["category"]
                .as_str()
                .is_some_and(|c| c.to_ascii_lowercase() == active_cat)
        });
    }
    if params.ipad_only {
        filtered.retain(|a| a["ipad_native"].as_bool() == Some(true));
    }
    if !params.search_query.trim().is_empty() {
        filtered = search_apps(&filtered, params.search_query);
    }

    let installed_total = all_apps
        .iter()
        .filter(|a| {
            let bid = a["bundle_id"].as_str().unwrap_or("").to_ascii_lowercase();
            installed_map.contains_key(&bid)
        })
        .count();

    let mut enriched_apps: Vec<Value> = Vec::with_capacity(filtered.len());
    for app in filtered {
        let app_id = app["id"].as_str().unwrap_or("").to_string();
        let bundle_id = app["bundle_id"].as_str().unwrap_or("").to_string();
        let license = app["license"].as_str().unwrap_or("").to_string();
        let method = app["build_method"].as_str().unwrap_or("").to_string();
        let repo = app["repo"].as_str().unwrap_or("").to_string();
        let scheme = app["scheme"].as_str().unwrap_or("").to_string();
        let ipad_native = app["ipad_native"].as_bool().unwrap_or(false);
        let stage_manager = app["stage_manager"].as_bool().unwrap_or(false);

        let inst_info = installed_map.get(&bundle_id.to_ascii_lowercase());
        let is_inst = inst_info.is_some();
        let ipad_badge = if ipad_native && stage_manager {
            "[iPad+SM]"
        } else if ipad_native {
            "[iPad]"
        } else {
            "[iPhone]"
        };
        let install_cmd = if method == "release-zip" {
            format!(
                "onix-ios-catalog install-github {repo} --device {} --build-fallback",
                params.device
            )
        } else {
            format!("onix-ios-catalog install {app_id} --device {}", params.device)
        };
        let launch_cmd = format!("{} open {bundle_id} --wayland-native", params.onix_ios_bin);
        let snapshot_cmd = format!("{} save --name {app_id}", params.snapshot_bin);
        let scaffold_cmd = format!("onix-ios-catalog scaffold-demo ./{scheme}");
        let build_local_cmd = format!("onix-ios-catalog build-local ./{scheme} --dry-run");

        let mut obj = app.as_object().cloned().unwrap_or_default();
        obj.insert("installed".to_string(), Value::Bool(is_inst));
        obj.insert(
            "installed_path".to_string(),
            inst_info
                .map(|i| Value::String(i.app_bundle.clone()))
                .unwrap_or(Value::Null),
        );
        obj.insert(
            "installed_version".to_string(),
            inst_info
                .map(|i| Value::String(i.bundle_version.clone()))
                .unwrap_or(Value::Null),
        );
        obj.insert(
            "badges".to_string(),
            json!({
                "installed": if is_inst { "[INSTALLED]" } else { "" },
                "license": format!("[{license}]"),
                "ipad": ipad_badge,
                "method": format!("[{method}]"),
            }),
        );
        obj.insert(
            "actions".to_string(),
            json!({
                "install": install_cmd,
                "launch": launch_cmd,
                "snapshot": snapshot_cmd,
                "scaffold": scaffold_cmd,
                "build_local": build_local_cmd,
            }),
        );
        enriched_apps.push(Value::Object(obj));
    }

    let mut selected_index = 0usize;
    if let Some(sel_id) = params.selected_id
        && !enriched_apps.is_empty()
    {
        let needle = sel_id.trim().to_ascii_lowercase();
        for (idx, item) in enriched_apps.iter().enumerate() {
            let id_match = item["id"]
                .as_str()
                .is_some_and(|s| s.to_ascii_lowercase() == needle);
            let bid_match = item["bundle_id"]
                .as_str()
                .is_some_and(|s| s.to_ascii_lowercase() == needle);
            if id_match || bid_match {
                selected_index = idx;
                break;
            }
        }
    }

    let selected_app = enriched_apps.get(selected_index).cloned();
    let installed_filtered = enriched_apps
        .iter()
        .filter(|a| a["installed"].as_bool() == Some(true))
        .count();

    let mut installed_bundle_ids: Vec<String> = installed_map
        .values()
        .map(|v| v.bundle_id.clone())
        .collect();
    installed_bundle_ids.sort();

    let mut installed_apps_map = Map::new();
    for v in installed_map.values() {
        installed_apps_map.insert(v.bundle_id.clone(), v.to_json());
    }

    json!({
        "ok": true,
        "schema": CATALOG_SCHEMA,
        "version": VERSION,
        "action": "store",
        "title": "Onix App Center",
        "filters": {
            "category": active_cat,
            "ipad_only": params.ipad_only,
            "search": params.search_query,
            "scanned_installed_dirs": params.scanned_dirs,
        },
        "categories": categories,
        "counts": {
            "total": all_apps.len(),
            "filtered": enriched_apps.len(),
            "installed_total": installed_total,
            "installed_filtered": installed_filtered,
        },
        "installed_bundle_ids": installed_bundle_ids,
        "installed_apps": installed_apps_map,
        "selected_index": if selected_app.is_some() { selected_index as i64 } else { -1 },
        "selected_app": selected_app.unwrap_or(Value::Null),
        "apps": enriched_apps,
        "keybindings": store_keybindings(),
    })
}

pub fn render_store_dashboard(state: &Value, width: usize) -> String {
    let w = width.max(72);
    let inner = w - 4;
    let top = format!("┌{}┐", "─".repeat(w - 2));
    let sep = format!("├{}┤", "─".repeat(w - 2));
    let bot = format!("└{}┘", "─".repeat(w - 2));

    let box_line = |text: &str| -> String { format!("│ {} │", ljust(&clip(text, inner), inner)) };

    let counts = &state["counts"];
    let flt = &state["filters"];
    let search_disp = flt["search"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or("(none)");

    let mut lines: Vec<String> = vec![
        top,
        box_line(&format!(
            "Onix App Center  v{VERSION}  |  Open-Source iPadOS/iOS App Store  (Apache-2.0)"
        )),
        box_line(&format!(
            "Showing: {}/{} apps  |  Installed: {}  |  Category: {}  |  iPad-Only: {}  |  Search: {}",
            counts["filtered"].as_u64().unwrap_or(0),
            counts["total"].as_u64().unwrap_or(0),
            counts["installed_total"].as_u64().unwrap_or(0),
            flt["category"].as_str().unwrap_or("all"),
            if flt["ipad_only"].as_bool().unwrap_or(false) {
                "yes"
            } else {
                "no"
            },
            search_disp
        )),
        sep.clone(),
    ];

    // Category filter tabs
    let mut tab_tokens: Vec<String> = Vec::new();
    if let Some(cats) = state["categories"].as_array() {
        for cat in cats {
            let label = format!(
                "{} ({})",
                cat["name"].as_str().unwrap_or("").to_ascii_uppercase(),
                cat["count"].as_u64().unwrap_or(0)
            );
            if cat["active"].as_bool().unwrap_or(false) {
                tab_tokens.push(format!("[{label}]"));
            } else {
                tab_tokens.push(format!(" {label} "));
            }
        }
    }

    let mut tab_line = "Categories: ".to_string();
    for tok in tab_tokens {
        if tab_line.chars().count() + tok.chars().count() + 1 > inner {
            lines.push(box_line(tab_line.trim_end()));
            tab_line = format!("            {tok} ");
        } else {
            tab_line.push_str(&tok);
            tab_line.push(' ');
        }
    }
    if !tab_line.trim().is_empty() {
        lines.push(box_line(tab_line.trim_end()));
    }
    lines.push(sep.clone());

    // App list header & rows
    lines.push(box_line(&format!(
        "  {} {} {} {} {} {}",
        ljust("STATUS", 12),
        ljust("NAME", 18),
        ljust("CATEGORY", 14),
        ljust("LICENSE", 16),
        ljust("SUPPORT", 10),
        ljust("METHOD", 14),
    )));

    let apps = state["apps"].as_array();
    let sel_idx = state["selected_index"].as_i64().unwrap_or(-1);
    if apps.is_none_or(Vec::is_empty) {
        lines.push(box_line(
            "  (No apps match current category/search/iPad filters)",
        ));
    } else if let Some(apps) = apps {
        for (idx, app) in apps.iter().enumerate() {
            let marker = if idx as i64 == sel_idx { ">" } else { " " };
            let status = if app["installed"].as_bool().unwrap_or(false) {
                "[INSTALLED]"
            } else {
                "[available]"
            };
            let badges = &app["badges"];
            let row = format!(
                "{marker} {} {} {} {} {} {}",
                ljust(status, 12),
                ljust(&clip(app["name"].as_str().unwrap_or(""), 18), 18),
                ljust(&clip(app["category"].as_str().unwrap_or(""), 14), 14),
                ljust(&clip(badges["license"].as_str().unwrap_or(""), 16), 16),
                ljust(&clip(badges["ipad"].as_str().unwrap_or(""), 10), 10),
                ljust(&clip(app["build_method"].as_str().unwrap_or(""), 14), 14),
            );
            lines.push(box_line(&row));
        }
    }

    // Detail pane
    lines.push(sep.clone());
    let sel = &state["selected_app"];
    if sel.is_object() {
        let is_inst = sel["installed"].as_bool().unwrap_or(false);
        let status_str = if is_inst {
            format!(
                "[INSTALLED] ({})",
                sel["installed_path"].as_str().unwrap_or("")
            )
        } else {
            "Not Installed".to_string()
        };
        let detail_hdr = format!(
            "DETAIL: {} ({})  {}  {}  {}",
            sel["name"].as_str().unwrap_or(""),
            sel["id"].as_str().unwrap_or(""),
            sel["badges"]["license"].as_str().unwrap_or(""),
            sel["badges"]["ipad"].as_str().unwrap_or(""),
            if is_inst { "[INSTALLED]" } else { "" },
        );
        lines.push(box_line(detail_hdr.trim_end()));
        lines.push(box_line(&format!(
            "  Bundle ID:     {}  |  Status: {status_str}",
            sel["bundle_id"].as_str().unwrap_or("")
        )));
        lines.push(box_line(&format!(
            "  Category:      {}  |  Build: {} (scheme: {})  |  Stage Manager: {}",
            sel["category"].as_str().unwrap_or(""),
            sel["build_method"].as_str().unwrap_or(""),
            sel["scheme"].as_str().unwrap_or(""),
            if sel["stage_manager"].as_bool().unwrap_or(false) {
                "yes"
            } else {
                "no"
            }
        )));
        lines.push(box_line(&format!(
            "  Repository:    {}",
            sel["repo"].as_str().unwrap_or("")
        )));
        let tags = sel["tags"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default();
        lines.push(box_line(&format!("  Tags:          {tags}")));
        lines.push(box_line(&format!(
            "  Summary:       {}",
            sel["summary"].as_str().unwrap_or("")
        )));
        let acts = &sel["actions"];
        lines.push(box_line(&format!(
            "  [i] Install:   {}",
            acts["install"].as_str().unwrap_or("")
        )));
        lines.push(box_line(&format!(
            "  [r] Launch:    {}",
            acts["launch"].as_str().unwrap_or("")
        )));
        lines.push(box_line(&format!(
            "  [s] Snapshot:  {}",
            acts["snapshot"].as_str().unwrap_or("")
        )));
        lines.push(box_line(&format!(
            "  [n] Scaffold:  {}",
            acts["scaffold"].as_str().unwrap_or("")
        )));
        lines.push(box_line(&format!(
            "  [b] BuildLoc:  {}",
            acts["build_local"].as_str().unwrap_or("")
        )));
    } else {
        lines.push(box_line("DETAIL: No app selected."));
    }

    lines.push(sep);
    lines.push(box_line(
        "[i] Install  [r] Launch (--wayland-native)  [s] Snapshot  [n] Scaffold  [b] Build Local",
    ));
    lines.push(box_line(
        "[/] Search   [Tab] Category Tab   [f] Toggle iPad-Only   [j/k] Navigate   [q] Quit",
    ));
    lines.push(bot);
    lines.join("\n")
}

// ---------- Interactive ANSI TUI (Raw Termios) ----------

struct RawTerminalGuard {
    orig: libc::termios,
    active: bool,
}

impl RawTerminalGuard {
    fn enter() -> Result<Self, CatalogError> {
        let mut orig = unsafe { std::mem::zeroed::<libc::termios>() };
        if unsafe { libc::tcgetattr(libc::STDIN_FILENO, &mut orig) } != 0 {
            return Err(CatalogError::new(
                "Terminal tcgetattr failed; re-run with --headless-dump or --json.",
                1,
            ));
        }
        let mut raw = orig;
        raw.c_lflag &= !(libc::ICANON | libc::ECHO);
        raw.c_cc[libc::VMIN] = 1;
        raw.c_cc[libc::VTIME] = 0;
        if unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &raw) } != 0 {
            return Err(CatalogError::new("Failed enabling raw terminal mode.", 1));
        }
        let mut out = io::stdout();
        let _ = write!(out, "\x1b[?1049h\x1b[?25l");
        let _ = out.flush();
        Ok(Self { orig, active: true })
    }

    fn suspend(&mut self) {
        if self.active {
            let _ = unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &self.orig) };
            let mut out = io::stdout();
            let _ = write!(out, "\x1b[?25h\x1b[?1049l");
            let _ = out.flush();
            self.active = false;
        }
    }

    fn resume(&mut self) {
        if !self.active {
            let mut raw = self.orig;
            raw.c_lflag &= !(libc::ICANON | libc::ECHO);
            raw.c_cc[libc::VMIN] = 1;
            raw.c_cc[libc::VTIME] = 0;
            let _ = unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &raw) };
            let mut out = io::stdout();
            let _ = write!(out, "\x1b[?1049h\x1b[?25l");
            let _ = out.flush();
            self.active = true;
        }
    }
}

impl Drop for RawTerminalGuard {
    fn drop(&mut self) {
        self.suspend();
    }
}

fn terminal_size() -> (usize, usize) {
    let mut ws = unsafe { std::mem::zeroed::<libc::winsize>() };
    let rc = unsafe { libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &mut ws) };
    if rc == 0 && ws.ws_row > 0 && ws.ws_col > 0 {
        (ws.ws_row as usize, ws.ws_col as usize)
    } else {
        (24, 108)
    }
}

enum KeyEvent {
    Char(char),
    Enter,
    Esc,
    Backspace,
    Tab,
    BackTab,
    Up,
    Down,
    Left,
    Right,
    Eof,
}

fn read_key() -> KeyEvent {
    let mut stdin = io::stdin();
    let mut b = [0u8; 1];
    if stdin.read(&mut b).unwrap_or(0) == 0 {
        return KeyEvent::Eof;
    }
    match b[0] {
        b'\r' | b'\n' => KeyEvent::Enter,
        b'\t' => KeyEvent::Tab,
        127 | 8 => KeyEvent::Backspace,
        27 => {
            let mut seq = [0u8; 2];
            if stdin.read(&mut seq[0..1]).unwrap_or(0) == 1
                && seq[0] == b'['
                && stdin.read(&mut seq[1..2]).unwrap_or(0) == 1
            {
                return match seq[1] {
                    b'A' => KeyEvent::Up,
                    b'B' => KeyEvent::Down,
                    b'C' => KeyEvent::Right,
                    b'D' => KeyEvent::Left,
                    b'Z' => KeyEvent::BackTab,
                    _ => KeyEvent::Esc,
                };
            }
            KeyEvent::Esc
        }
        c if (32..=126).contains(&c) => KeyEvent::Char(c as char),
        _ => KeyEvent::Esc,
    }
}

fn run_store_action_external(guard: &mut RawTerminalGuard, cmd: &[String], label: &str) {
    guard.suspend();
    println!("\n=== Onix App Center: {label} ===");
    println!("$ {}\n", shell_join(cmd));
    match Command::new(&cmd[0]).args(&cmd[1..]).status() {
        Ok(st) => println!("\n--- Exit code: {} ---", st.code().unwrap_or(1)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            println!("\n--- Command not found: {} ---", cmd[0]);
        }
        Err(e) => println!("\n--- Action error: {e} ---"),
    }
    print!("Press Enter to return to Onix App Center...");
    let _ = io::stdout().flush();
    let mut buf = String::new();
    let _ = io::stdin().read_line(&mut buf);
    guard.resume();
}

pub struct StoreArgs {
    pub catalog: Option<String>,
    pub category: Option<String>,
    pub ipad_only: bool,
    pub search: Option<String>,
    pub select: Option<String>,
    pub installed_dir: Option<Vec<String>>,
    pub headless_dump: bool,
    pub json: bool,
    pub device: String,
    pub onix_ios_bin: Option<String>,
    pub snapshot_bin: Option<String>,
    pub width: usize,
}

fn run_store_interactive(
    all_apps: &[Value],
    args: &StoreArgs,
    onix_ios_bin: &str,
    snapshot_bin: &str,
) -> Result<i32, CatalogError> {
    let self_bin = env::current_exe()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| "onix-ios-catalog".to_string());

    let mut cat_set: BTreeSet<String> = BTreeSet::new();
    for app in all_apps {
        if let Some(c) = app["category"].as_str() {
            cat_set.insert(c.to_ascii_lowercase());
        }
    }
    let mut cat_list = vec!["all".to_string()];
    cat_list.extend(cat_set);

    let initial_cat = args
        .category
        .as_deref()
        .unwrap_or("all")
        .trim()
        .to_ascii_lowercase();
    let mut cat_idx = cat_list
        .iter()
        .position(|c| c == &initial_cat)
        .unwrap_or(0);
    let mut ipad_only = args.ipad_only;
    let mut search_query = args.search.clone().unwrap_or_default();
    let mut selected_idx = 0usize;
    let mut search_mode = false;
    let mut status_msg = "Use j/k or arrows to navigate, / to search, Tab for categories, i/r/s/n/b for actions, q to quit.".to_string();

    let mut guard = RawTerminalGuard::enter()?;

    loop {
        let (scanned_dirs, installed_map) =
            scan_installed_bundles(args.installed_dir.as_deref());
        let state = build_store_state(
            all_apps,
            &installed_map,
            &StoreStateParams {
                category: Some(&cat_list[cat_idx]),
                ipad_only,
                search_query: &search_query,
                selected_id: None,
                device: &args.device,
                onix_ios_bin,
                snapshot_bin,
                scanned_dirs: &scanned_dirs,
            },
        );
        let apps = state["apps"].as_array().cloned().unwrap_or_default();
        if apps.is_empty() {
            selected_idx = 0;
        } else if selected_idx >= apps.len() {
            selected_idx = apps.len() - 1;
        }
        let sel_app = apps.get(selected_idx);

        let (max_y, max_x) = terminal_size();
        let cols = max_x.max(40);
        let mut buf = String::from("\x1b[2J\x1b[H");

        let header = format!(
            " Onix App Center v{VERSION} | {}/{} apps | Installed: {} | iPad-Only: {} ",
            state["counts"]["filtered"].as_u64().unwrap_or(0),
            state["counts"]["total"].as_u64().unwrap_or(0),
            state["counts"]["installed_total"].as_u64().unwrap_or(0),
            if ipad_only { "ON" } else { "OFF" }
        );
        buf.push_str(&format!(
            "\x1b[1;30;46m{}\x1b[0m\r\n",
            ljust(&clip(&header, cols), cols)
        ));

        // Categories row
        let mut cat_line = String::from(" ");
        if let Some(cats) = state["categories"].as_array() {
            for (idx_c, cat) in cats.iter().enumerate() {
                let name = cat["name"].as_str().unwrap_or("");
                let cnt = cat["count"].as_u64().unwrap_or(0);
                let lbl = if idx_c == cat_idx {
                    format!("\x1b[1;33m[{name}:{cnt}]\x1b[0m ")
                } else {
                    format!(" {name}:{cnt}  ")
                };
                cat_line.push_str(&lbl);
            }
        }
        buf.push_str(&cat_line);
        buf.push_str("\r\n");

        // Search bar
        let cursor_mark = if search_mode { "_" } else { "" };
        let search_line = format!(" Search (/): {search_query}{cursor_mark}");
        if search_mode {
            buf.push_str(&format!("\x1b[1;36m{}\x1b[0m\r\n", clip(&search_line, cols)));
        } else {
            buf.push_str(&format!("{}\r\n", clip(&search_line, cols)));
        }
        buf.push_str(&format!("{}\r\n", "─".repeat(cols)));

        let detail_h = 9usize;
        let list_start = 4usize;
        let list_end = max_y.saturating_sub(detail_h + 3).max(list_start + 1);
        let visible_rows = (list_end - list_start).max(1);
        let scroll_top = if selected_idx >= visible_rows {
            selected_idx - visible_rows + 1
        } else {
            0
        };

        if apps.is_empty() {
            buf.push_str("  No matching open-source apps.\r\n");
            for _ in 1..visible_rows {
                buf.push_str("\r\n");
            }
        } else {
            for row_i in 0..visible_rows {
                let idx_a = scroll_top + row_i;
                if let Some(a) = apps.get(idx_a) {
                    let is_sel = idx_a == selected_idx;
                    let is_inst = a["installed"].as_bool().unwrap_or(false);
                    let badge = if is_inst { "[INSTALLED]" } else { "           " };
                    let row = format!(
                        "{} {badge} {} {} {} {} {}",
                        if is_sel { ">" } else { " " },
                        ljust(&clip(a["name"].as_str().unwrap_or(""), 18), 18),
                        ljust(&clip(a["category"].as_str().unwrap_or(""), 13), 13),
                        ljust(&clip(a["badges"]["license"].as_str().unwrap_or(""), 15), 15),
                        ljust(&clip(a["badges"]["ipad"].as_str().unwrap_or(""), 10), 10),
                        a["build_method"].as_str().unwrap_or(""),
                    );
                    if is_sel {
                        buf.push_str(&format!(
                            "\x1b[1;30;47m{}\x1b[0m\r\n",
                            ljust(&clip(&row, cols), cols)
                        ));
                    } else {
                        buf.push_str(&format!("{}\r\n", clip(&row, cols)));
                    }
                } else {
                    buf.push_str("\r\n");
                }
            }
        }

        buf.push_str(&format!("{}\r\n", "─".repeat(cols)));
        if let Some(sel) = sel_app {
            let line1 = format!(
                " {} ({})  {}  {}",
                sel["name"].as_str().unwrap_or(""),
                sel["id"].as_str().unwrap_or(""),
                sel["badges"]["license"].as_str().unwrap_or(""),
                sel["badges"]["ipad"].as_str().unwrap_or(""),
            );
            buf.push_str(&format!("\x1b[1;36m{}\x1b[0m\r\n", clip(&line1, cols)));
            buf.push_str(&format!(
                "{}\r\n",
                clip(
                    &format!(
                        " Bundle: {}  |  Repo: {}",
                        sel["bundle_id"].as_str().unwrap_or(""),
                        sel["repo"].as_str().unwrap_or("")
                    ),
                    cols
                )
            ));
            buf.push_str(&format!(
                "{}\r\n",
                clip(
                    &format!(" Summary: {}", sel["summary"].as_str().unwrap_or("")),
                    cols
                )
            ));
            buf.push_str(&format!(
                "{}\r\n",
                clip(
                    &format!(" [i] Install: {}", sel["actions"]["install"].as_str().unwrap_or("")),
                    cols
                )
            ));
            buf.push_str(&format!(
                "{}\r\n",
                clip(
                    &format!(" [r] Launch:  {}", sel["actions"]["launch"].as_str().unwrap_or("")),
                    cols
                )
            ));
            buf.push_str(&format!(
                "{}\r\n",
                clip(
                    &format!(
                        " [s] Snap:    {}  |  [b] Build: {}",
                        sel["actions"]["snapshot"].as_str().unwrap_or(""),
                        sel["actions"]["build_local"].as_str().unwrap_or("")
                    ),
                    cols
                )
            ));
        } else {
            buf.push_str(" No app selected.\r\n");
        }

        buf.push_str(&format!(" {}\r\n", clip(&status_msg, cols.saturating_sub(2))));
        let footer = " [i] Install  [r] Launch  [s] Snapshot  [n] Scaffold  [b] Build Local  [/] Search  [Tab] Category  [f] iPad  [q] Quit ";
        buf.push_str(&format!(
            "\x1b[1;30;46m{}\x1b[0m",
            ljust(&clip(footer, cols), cols)
        ));

        let mut out = io::stdout();
        let _ = out.write_all(buf.as_bytes());
        let _ = out.flush();

        let key = read_key();
        if search_mode {
            match key {
                KeyEvent::Enter => {
                    search_mode = false;
                    selected_idx = 0;
                    status_msg = if search_query.is_empty() {
                        "Search filter cleared.".to_string()
                    } else {
                        format!("Search filter applied: '{search_query}'")
                    };
                }
                KeyEvent::Esc => {
                    search_mode = false;
                    search_query.clear();
                    selected_idx = 0;
                    status_msg = "Search cancelled.".to_string();
                }
                KeyEvent::Backspace => {
                    search_query.pop();
                    selected_idx = 0;
                }
                KeyEvent::Char(c) => {
                    search_query.push(c);
                    selected_idx = 0;
                }
                KeyEvent::Eof => break,
                _ => {}
            }
            continue;
        }

        match key {
            KeyEvent::Char('q') | KeyEvent::Char('Q') | KeyEvent::Eof => break,
            KeyEvent::Down | KeyEvent::Char('j') => {
                if !apps.is_empty() {
                    selected_idx = (selected_idx + 1) % apps.len();
                }
            }
            KeyEvent::Up | KeyEvent::Char('k') => {
                if !apps.is_empty() {
                    selected_idx = (selected_idx + apps.len() - 1) % apps.len();
                }
            }
            KeyEvent::Right | KeyEvent::Tab => {
                cat_idx = (cat_idx + 1) % cat_list.len();
                selected_idx = 0;
                status_msg = format!("Category: {}", cat_list[cat_idx]);
            }
            KeyEvent::Left | KeyEvent::BackTab => {
                cat_idx = (cat_idx + cat_list.len() - 1) % cat_list.len();
                selected_idx = 0;
                status_msg = format!("Category: {}", cat_list[cat_idx]);
            }
            KeyEvent::Char('/') => {
                search_mode = true;
                status_msg = "Type search query (Enter to apply, Esc to clear)...".to_string();
            }
            KeyEvent::Char('f') => {
                ipad_only = !ipad_only;
                selected_idx = 0;
                status_msg = format!("iPad-only filter: {}", if ipad_only { "ON" } else { "OFF" });
            }
            KeyEvent::Char('i') => {
                if let Some(sel) = sel_app {
                    let cmd = if sel["build_method"].as_str() == Some("release-zip") {
                        vec![
                            self_bin.clone(),
                            "install-github".to_string(),
                            sel["repo"].as_str().unwrap_or("").to_string(),
                            "--device".to_string(),
                            args.device.clone(),
                            "--build-fallback".to_string(),
                        ]
                    } else {
                        vec![
                            self_bin.clone(),
                            "install".to_string(),
                            sel["id"].as_str().unwrap_or("").to_string(),
                            "--device".to_string(),
                            args.device.clone(),
                        ]
                    };
                    run_store_action_external(
                        &mut guard,
                        &cmd,
                        &format!("Install {}", sel["name"].as_str().unwrap_or("")),
                    );
                    status_msg = format!("Install finished for {}", sel["id"].as_str().unwrap_or(""));
                }
            }
            KeyEvent::Char('r') => {
                if let Some(sel) = sel_app {
                    let bid = sel["bundle_id"].as_str().unwrap_or("");
                    let cmd = vec![
                        onix_ios_bin.to_string(),
                        "open".to_string(),
                        bid.to_string(),
                        "--wayland-native".to_string(),
                    ];
                    run_store_action_external(
                        &mut guard,
                        &cmd,
                        &format!("Launch {}", sel["name"].as_str().unwrap_or("")),
                    );
                    status_msg = format!("Launched {bid}");
                }
            }
            KeyEvent::Char('s') => {
                let snap_name = sel_app
                    .and_then(|s| s["id"].as_str())
                    .unwrap_or("app-center");
                let cmd = vec![
                    snapshot_bin.to_string(),
                    "save".to_string(),
                    "--name".to_string(),
                    snap_name.to_string(),
                ];
                run_store_action_external(&mut guard, &cmd, &format!("Snapshot {snap_name}"));
                status_msg = format!("Snapshot requested ({snap_name})");
            }
            KeyEvent::Char('n') => {
                let demo_out = abs_path("./SwiftHelloiPad").to_string_lossy().into_owned();
                let cmd = vec![
                    self_bin.clone(),
                    "scaffold-demo".to_string(),
                    demo_out.clone(),
                    "--force".to_string(),
                ];
                run_store_action_external(&mut guard, &cmd, "Scaffold SwiftUI Demo");
                status_msg = format!("Scaffolded demo in {demo_out}");
            }
            KeyEvent::Char('b') => {
                let proj_dir = if let Some(sel) = sel_app {
                    abs_path(format!("./{}", sel["scheme"].as_str().unwrap_or("SwiftHelloiPad")))
                } else {
                    abs_path("./SwiftHelloiPad")
                }
                .to_string_lossy()
                .into_owned();
                let cmd = vec![self_bin.clone(), "build-local".to_string(), proj_dir.clone()];
                run_store_action_external(&mut guard, &cmd, &format!("Build Local ({proj_dir})"));
                status_msg = format!("Local build finished for {proj_dir}");
            }
            _ => {}
        }
    }

    Ok(0)
}

pub fn cmd_store(args: &StoreArgs) -> Result<i32, CatalogError> {
    let (_path, doc) = load_catalog(args.catalog.as_deref())?;
    let all_apps = doc["apps"].as_array().cloned().unwrap_or_default();
    let onix_ios_bin = resolve_onix_ios_bin(args.onix_ios_bin.as_deref());
    let snapshot_bin = resolve_snapshot_bin(args.snapshot_bin.as_deref());

    let tty = unsafe {
        libc::isatty(libc::STDIN_FILENO) != 0 && libc::isatty(libc::STDOUT_FILENO) != 0
    };
    let is_headless = args.headless_dump || args.json || !tty;

    if is_headless {
        let (scanned_dirs, installed_map) =
            scan_installed_bundles(args.installed_dir.as_deref());
        let mut state = build_store_state(
            &all_apps,
            &installed_map,
            &StoreStateParams {
                category: args.category.as_deref(),
                ipad_only: args.ipad_only,
                search_query: args.search.as_deref().unwrap_or(""),
                selected_id: args.select.as_deref(),
                device: &args.device,
                onix_ios_bin: &onix_ios_bin,
                snapshot_bin: &snapshot_bin,
                scanned_dirs: &scanned_dirs,
            },
        );
        let dashboard = render_store_dashboard(&state, args.width);
        if args.json {
            if let Some(obj) = state.as_object_mut() {
                obj.insert(
                    "mode".to_string(),
                    Value::String(
                        if args.headless_dump {
                            "headless-dump"
                        } else {
                            "json"
                        }
                        .to_string(),
                    ),
                );
                obj.insert("rendered_dashboard".to_string(), Value::String(dashboard));
            }
            println!(
                "{}",
                serde_json::to_string_pretty(&state).expect("serialize json")
            );
        } else {
            println!("{dashboard}");
        }
        return Ok(0);
    }

    run_store_interactive(&all_apps, args, &onix_ios_bin, &snapshot_bin)
}
