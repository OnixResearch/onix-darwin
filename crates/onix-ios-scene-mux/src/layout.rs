// SPDX-License-Identifier: Apache-2.0

//! Layer B.1 scene geometry, accessibility tree extraction, layout spec parsing,
//! atomic `onix-ios-scenes-v1` JSON writing, and AX command loading.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use onix_darwin_core::time::now_realtime_ns;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const SCENES_SCHEMA: &str = "onix-ios-scenes-v1";

pub const DEFAULT_SCREEN_WIDTH: i64 = 1668;
pub const DEFAULT_SCREEN_HEIGHT: i64 = 2420;
pub const DEFAULT_SCALE: f64 = 2.0;
pub const DEFAULT_INTERVAL: f64 = 0.25;
pub const DEFAULT_MIN_SIZE: i64 = 32;

const SYSTEM_OVERLAY_BUNDLES: &[&str] = &[
    "com.apple.springboard",
    "com.apple.SpringBoard",
    "com.apple.backboardd",
    "com.apple.InputUI",
    "com.apple.PosterBoard",
    "com.apple.Spotlight",
    "com.apple.PineBoard",
    "com.apple.Carousel",
    "com.apple.SurfBoard",
    "com.apple.TVSystemUIService",
    "com.apple.PointerUI.pointeruid",
    "com.apple.DragUI.druid",
    "com.apple.sharinguiservice",
    "com.apple.LocalAuthenticationUIService",
];

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SceneRect {
    pub h: i64,
    pub title: String,
    pub w: i64,
    pub x: i64,
    pub y: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScreenInfo {
    pub height: i64,
    pub scale: f64,
    pub width: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RegionDoc {
    pub scenes: BTreeMap<String, SceneRect>,
    pub schema: String,
    pub screen: ScreenInfo,
    pub updated_at: f64,
}

pub type SceneMap = BTreeMap<String, SceneRect>;

#[must_use]
pub fn sanitize_slug(text: &str) -> String {
    let mut out = String::with_capacity(text.len().min(64));
    let mut prev_dash = false;
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() || ch == '.' || ch == '_' || ch == '-' {
            out.push(ch);
            prev_dash = false;
        } else if !prev_dash {
            out.push('-');
            prev_dash = true;
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        "scene".to_string()
    } else {
        trimmed.chars().take(64).collect()
    }
}

#[must_use]
pub fn default_title(scene_id: &str) -> String {
    let base = scene_id.split('#').next().unwrap_or(scene_id);
    if let Some((_, last)) = base.rsplit_once('.') {
        last.to_string()
    } else {
        base.to_string()
    }
}

#[must_use]
pub fn clamp01(val: f64) -> f64 {
    val.clamp(0.0, 1.0)
}

#[must_use]
pub fn rects_overlap(a: &SceneRect, b: &SceneRect) -> bool {
    a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h
}

#[must_use]
pub fn any_scenes_overlap(scenes: &SceneMap) -> bool {
    let items: Vec<&SceneRect> = scenes.values().collect();
    for i in 0..items.len() {
        for j in (i + 1)..items.len() {
            if rects_overlap(items[i], items[j]) {
                return true;
            }
        }
    }
    false
}

/// Scale a logical `(x, y, w, h)` rect to pixels and clamp safely to screen bounds.
#[must_use]
pub fn clamp_rect(
    rect: (f64, f64, f64, f64),
    screen: (i64, i64),
    scale: f64,
    min_size: i64,
) -> Option<(i64, i64, i64, i64)> {
    let (x, y, w, h) = rect;
    let (screen_width, screen_height) = screen;
    if !x.is_finite() || !y.is_finite() || !w.is_finite() || !h.is_finite() || !scale.is_finite() {
        return None;
    }
    if w <= 0.0 || h <= 0.0 || scale <= 0.0 {
        return None;
    }
    if screen_width <= 0 || screen_height <= 0 {
        return None;
    }

    let px0 = (x * scale).round_ties_even() as i64;
    let py0 = (y * scale).round_ties_even() as i64;
    let px1 = ((x + w) * scale).round_ties_even() as i64;
    let py1 = ((y + h) * scale).round_ties_even() as i64;

    // Clamp edges independently so adjacent split-view tiles stay gapless.
    let px0 = px0.clamp(0, screen_width);
    let py0 = py0.clamp(0, screen_height);
    let px1 = px1.clamp(0, screen_width);
    let py1 = py1.clamp(0, screen_height);

    let pw = px1 - px0;
    let ph = py1 - py0;
    if pw < min_size || ph < min_size {
        return None;
    }
    Some((px0, py0, pw, ph))
}

fn value_as_f64(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse::<f64>().ok(),
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        _ => None,
    }
}

fn value_as_nonempty_str(v: Option<&Value>) -> Option<String> {
    let val = v?;
    match val {
        Value::Null => None,
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        }
        Value::Bool(false) => None,
        Value::Bool(true) => Some("True".to_string()),
        Value::Number(n) => {
            if n.as_i64() == Some(0) || n.as_f64() == Some(0.0) {
                None
            } else {
                Some(n.to_string())
            }
        }
        _ => None,
    }
}

/// Parse frame/bounds/scene from `[x,y,w,h,...]` or `{x,y,w/width,h/height}` or `{origin,size}`.
#[must_use]
pub fn extract_rect_tuple(raw: &Value) -> Option<(f64, f64, f64, f64)> {
    if let Some(arr) = raw.as_array()
        && arr.len() >= 4
    {
        let x = value_as_f64(&arr[0])?;
        let y = value_as_f64(&arr[1])?;
        let w = value_as_f64(&arr[2])?;
        let h = value_as_f64(&arr[3])?;
        return Some((x, y, w, h));
    }
    if let Some(obj) = raw.as_object() {
        if let (Some(origin), Some(size)) = (
            obj.get("origin").and_then(Value::as_object),
            obj.get("size").and_then(Value::as_object),
        ) {
            let x = origin.get("x").map_or(Some(0.0), value_as_f64)?;
            let y = origin.get("y").map_or(Some(0.0), value_as_f64)?;
            let w = size
                .get("width")
                .or_else(|| size.get("w"))
                .map_or(Some(0.0), value_as_f64)?;
            let h = size
                .get("height")
                .or_else(|| size.get("h"))
                .map_or(Some(0.0), value_as_f64)?;
            return Some((x, y, w, h));
        }
        let w_val = obj.get("w").or_else(|| obj.get("width"));
        let h_val = obj.get("h").or_else(|| obj.get("height"));
        if let (Some(wv), Some(hv)) = (w_val, h_val)
            && !wv.is_null()
            && !hv.is_null()
        {
            let x = obj.get("x").map_or(Some(0.0), value_as_f64)?;
            let y = obj.get("y").map_or(Some(0.0), value_as_f64)?;
            let w = value_as_f64(wv)?;
            let h = value_as_f64(hv)?;
            return Some((x, y, w, h));
        }
    }
    None
}

/// Parse `id:x,y,w,h` or `id:x,y,w,h:title` into `(scene_id, SceneRect)`.
pub fn parse_layout_spec(
    spec: &str,
    screen_width: i64,
    screen_height: i64,
    scale: f64,
) -> Result<(String, SceneRect), String> {
    let mut parts = spec.splitn(3, ':');
    let first = parts.next().unwrap_or("");
    let second = parts.next().ok_or_else(|| {
        format!("invalid --layout spec {spec:?}; expected id:x,y,w,h[:title]")
    })?;
    let third = parts.next();

    let scene_id = first.trim();
    if scene_id.is_empty() {
        return Err(format!("empty scene_id in --layout spec {spec:?}"));
    }

    let coords: Vec<&str> = second.split(',').collect();
    if coords.len() != 4 {
        return Err(format!(
            "invalid coordinates in --layout spec {spec:?}; expected x,y,w,h"
        ));
    }

    let x = coords[0]
        .trim()
        .parse::<f64>()
        .map_err(|_| format!("non-numeric coordinates in --layout spec {spec:?}"))?;
    let y = coords[1]
        .trim()
        .parse::<f64>()
        .map_err(|_| format!("non-numeric coordinates in --layout spec {spec:?}"))?;
    let w = coords[2]
        .trim()
        .parse::<f64>()
        .map_err(|_| format!("non-numeric coordinates in --layout spec {spec:?}"))?;
    let h = coords[3]
        .trim()
        .parse::<f64>()
        .map_err(|_| format!("non-numeric coordinates in --layout spec {spec:?}"))?;

    let (rx, ry, rw, rh) = clamp_rect((x, y, w, h), (screen_width, screen_height), scale, 1)
        .ok_or_else(|| {
            format!("--layout rect {spec:?} is empty or outside {screen_width}x{screen_height}")
        })?;

    let title = third
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| default_title(scene_id));

    Ok((
        scene_id.to_string(),
        SceneRect {
            x: rx,
            y: ry,
            w: rw,
            h: rh,
            title,
        },
    ))
}

/// Extract `(screen_width_px, screen_height_px, scale)` from AX JSON if present.
#[must_use]
pub fn detect_screen_from_ax(data: &Value) -> (Option<i64>, Option<i64>, Option<f64>) {
    let mut candidates: Vec<&Value> = Vec::new();
    if let Some(obj) = data.as_object() {
        if let Some(scr) = obj.get("screen") {
            candidates.push(scr);
        }
        for key in ["apps", "processes", "applications", "windows", "scenes"] {
            if let Some(arr) = obj.get(key).and_then(Value::as_array) {
                for item in arr {
                    if let Some(scr) = item.as_object().and_then(|m| m.get("screen")) {
                        candidates.push(scr);
                    }
                }
            }
        }
    } else if let Some(arr) = data.as_array() {
        for item in arr {
            if let Some(scr) = item.as_object().and_then(|m| m.get("screen")) {
                candidates.push(scr);
            }
        }
    }

    for scr in candidates {
        if let Some(arr) = scr.as_array()
            && arr.len() >= 2
            && let (Some(sw), Some(sh)) = (value_as_f64(&arr[0]), value_as_f64(&arr[1]))
        {
            let sc = arr
                .get(2)
                .and_then(value_as_f64)
                .filter(|v| v.is_finite() && *v > 0.0);
            if sw > 0.0 && sh > 0.0 {
                let mult = sc.unwrap_or(1.0);
                return (
                    Some((sw * mult).round_ties_even() as i64),
                    Some((sh * mult).round_ties_even() as i64),
                    sc,
                );
            }
        } else if let Some(obj) = scr.as_object() {
            let sc = obj
                .get("scale")
                .and_then(value_as_f64)
                .filter(|v| v.is_finite() && *v > 0.0);
            if let (Some(pw), Some(ph)) = (
                obj.get("pixel_width").and_then(value_as_f64),
                obj.get("pixel_height").and_then(value_as_f64),
            ) {
                return (Some(pw as i64), Some(ph as i64), sc);
            }
            let sw = obj
                .get("width")
                .or_else(|| obj.get("w"))
                .and_then(value_as_f64)
                .unwrap_or(0.0);
            let sh = obj
                .get("height")
                .or_else(|| obj.get("h"))
                .and_then(value_as_f64)
                .unwrap_or(0.0);
            if sw > 0.0 && sh > 0.0 {
                let mult = sc.unwrap_or(1.0);
                return (
                    Some((sw * mult).round_ties_even() as i64),
                    Some((sh * mult).round_ties_even() as i64),
                    sc,
                );
            }
        }
    }
    (None, None, None)
}

#[must_use]
pub fn is_system_bundle(bundle: &str) -> bool {
    if SYSTEM_OVERLAY_BUNDLES.contains(&bundle) {
        return true;
    }
    matches!(
        bundle.to_ascii_lowercase().as_str(),
        "springboard" | "backboardd" | "inputui" | "posterboard" | "spotlight"
    )
}

fn window_visible(win: &serde_json::Map<String, Value>) -> bool {
    if win.get("hidden").and_then(Value::as_bool) == Some(true) {
        return false;
    }
    if win.get("visible").and_then(Value::as_bool) == Some(false) {
        return false;
    }
    if let Some(alpha) = win.get("alpha").and_then(value_as_f64)
        && alpha < 0.01
    {
        return false;
    }
    true
}

fn extract_from_process_record(
    proc_obj: &serde_json::Map<String, Value>,
    scale: f64,
    screen_width: i64,
    screen_height: i64,
    include_system: bool,
    min_size: i64,
) -> Vec<(String, SceneRect)> {
    let bundle = [
        "bundle",
        "bundle_id",
        "bundleIdentifier",
        "scene_id",
        "id",
        "process",
    ]
    .iter()
    .find_map(|k| value_as_nonempty_str(proc_obj.get(*k)))
    .unwrap_or_default();

    if bundle.is_empty() {
        return Vec::new();
    }
    if !include_system && is_system_bundle(&bundle) {
        return Vec::new();
    }

    let state = proc_obj
        .get("state")
        .and_then(Value::as_str)
        .unwrap_or("active")
        .to_ascii_lowercase();
    if matches!(
        state.as_str(),
        "background" | "suspended" | "none" | "terminated"
    ) {
        return Vec::new();
    }

    let proc_title = ["title", "name", "display_name", "process"]
        .iter()
        .find_map(|k| value_as_nonempty_str(proc_obj.get(*k)))
        .unwrap_or_else(|| default_title(&bundle));

    let mut proc_scale = scale;
    if scale <= 0.0
        && let Some(arr) = proc_obj.get("screen").and_then(Value::as_array)
        && arr.len() >= 3
    {
        proc_scale = value_as_f64(&arr[2]).unwrap_or(DEFAULT_SCALE);
    }

    let Some(windows) = proc_obj.get("windows").and_then(Value::as_array) else {
        let raw_rect = if proc_obj.contains_key("frame") {
            proc_obj.get("frame")
        } else {
            proc_obj.get("scene").or_else(|| proc_obj.get("bounds"))
        };
        let Some(rt) = raw_rect.and_then(extract_rect_tuple) else {
            return Vec::new();
        };
        if !window_visible(proc_obj) {
            return Vec::new();
        }
        let Some((x, y, w, h)) = clamp_rect(
            rt,
            (screen_width, screen_height),
            proc_scale,
            min_size,
        ) else {
            return Vec::new();
        };
        return vec![(
            bundle,
            SceneRect {
                x,
                y,
                w,
                h,
                title: proc_title,
            },
        )];
    };

    let mut extracted = Vec::new();
    let mut seen_rects: HashSet<(i64, i64, i64, i64)> = HashSet::new();

    for win_val in windows {
        let Some(win) = win_val.as_object() else {
            continue;
        };
        if !window_visible(win) {
            continue;
        }
        if !include_system {
            let cls_name = win.get("class").and_then(Value::as_str).unwrap_or("");
            if [
                "UIRemoteKeyboardWindow",
                "UITextEffectsWindow",
                "UIStatusBarWindow",
                "_UIContextMenu",
            ]
            .iter()
            .any(|skip| cls_name.contains(skip))
            {
                continue;
            }
            if let Some(level) = win.get("level").and_then(value_as_f64)
                && level > 10.0
            {
                continue;
            }
        }

        let raw_rect = win
            .get("frame")
            .filter(|v| !v.is_null())
            .or_else(|| win.get("scene").filter(|v| !v.is_null()))
            .or_else(|| win.get("bounds").filter(|v| !v.is_null()));
        let Some(rt) = raw_rect.and_then(extract_rect_tuple) else {
            continue;
        };
        let Some(clamped) = clamp_rect(
            rt,
            (screen_width, screen_height),
            proc_scale,
            min_size,
        ) else {
            continue;
        };
        if !seen_rects.insert(clamped) {
            continue;
        }
        let w_title = ["title", "name"]
            .iter()
            .find_map(|k| value_as_nonempty_str(win.get(*k)))
            .unwrap_or_else(|| proc_title.clone());
        let w_scene_id = value_as_nonempty_str(win.get("scene_id")).unwrap_or_default();
        let key = if w_scene_id.is_empty() {
            bundle.clone()
        } else {
            w_scene_id
        };
        extracted.push((
            key,
            SceneRect {
                x: clamped.0,
                y: clamped.1,
                w: clamped.2,
                h: clamped.3,
                title: w_title,
            },
        ));
    }

    extracted
}

fn walk_ax_tree(
    node: &Value,
    scale: f64,
    screen_width: i64,
    screen_height: i64,
    include_system: bool,
    min_size: i64,
    raw_pairs: &mut Vec<(String, SceneRect)>,
) {
    let Some(obj) = node.as_object() else {
        return;
    };
    let role = obj
        .get("role")
        .or_else(|| obj.get("type"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();
    if matches!(role.as_str(), "window" | "application" | "scene")
        && (obj.contains_key("frame") || obj.contains_key("bounds") || obj.contains_key("scene"))
    {
        raw_pairs.extend(extract_from_process_record(
            obj,
            scale,
            screen_width,
            screen_height,
            include_system,
            min_size,
        ));
    }
    for child_key in ["children", "elements", "windows"] {
        if let Some(children) = obj.get(child_key).and_then(Value::as_array) {
            for ch in children {
                walk_ax_tree(
                    ch,
                    scale,
                    screen_width,
                    screen_height,
                    include_system,
                    min_size,
                    raw_pairs,
                );
            }
        }
    }
}

/// Extract visible Stage Manager / Split-View app scene rects from x86sim / simax AX JSON.
#[must_use]
pub fn extract_scenes_from_ax(
    data: &Value,
    scale: f64,
    screen_width: i64,
    screen_height: i64,
    include_system: bool,
    min_size: i64,
) -> SceneMap {
    if let Some(obj) = data.as_object()
        && obj.get("schema").and_then(Value::as_str) == Some(SCENES_SCHEMA)
        && let Some(scenes_obj) = obj.get("scenes").and_then(Value::as_object)
    {
        let mut out = SceneMap::new();
        for (sid, sinfo) in scenes_obj {
            let Some(smap) = sinfo.as_object() else {
                continue;
            };
            let Some(rt) = extract_rect_tuple(sinfo) else {
                continue;
            };
            let Some((x, y, w, h)) =
                clamp_rect(rt, (screen_width, screen_height), 1.0, 1)
            else {
                continue;
            };
            let title = value_as_nonempty_str(smap.get("title"))
                .unwrap_or_else(|| default_title(sid));
            out.insert(sid.clone(), SceneRect { x, y, w, h, title });
        }
        return out;
    }

    let mut raw_pairs: Vec<(String, SceneRect)> = Vec::new();

    if let Some(arr) = data.as_array() {
        for item in arr {
            if let Some(obj) = item.as_object() {
                raw_pairs.extend(extract_from_process_record(
                    obj,
                    scale,
                    screen_width,
                    screen_height,
                    include_system,
                    min_size,
                ));
            }
        }
    } else if let Some(obj) = data.as_object() {
        let mut handled = false;
        for container_key in ["apps", "processes", "applications"] {
            if let Some(arr) = obj.get(container_key).and_then(Value::as_array) {
                handled = true;
                for item in arr {
                    if let Some(item_obj) = item.as_object() {
                        raw_pairs.extend(extract_from_process_record(
                            item_obj,
                            scale,
                            screen_width,
                            screen_height,
                            include_system,
                            min_size,
                        ));
                    }
                }
            }
        }
        if !handled
            && (obj.contains_key("bundle")
                || obj.contains_key("bundle_id")
                || obj.contains_key("bundleIdentifier"))
        {
            handled = true;
            raw_pairs.extend(extract_from_process_record(
                obj,
                scale,
                screen_width,
                screen_height,
                include_system,
                min_size,
            ));
        }
        if !handled {
            for win_key in ["windows", "scenes"] {
                if let Some(val) = obj.get(win_key) {
                    if let Some(arr) = val.as_array() {
                        handled = true;
                        for item in arr {
                            if let Some(item_obj) = item.as_object() {
                                raw_pairs.extend(extract_from_process_record(
                                    item_obj,
                                    scale,
                                    screen_width,
                                    screen_height,
                                    include_system,
                                    min_size,
                                ));
                            }
                        }
                    } else if let Some(map) = val.as_object() {
                        handled = true;
                        for (sid, item) in map {
                            if let Some(item_obj) = item.as_object() {
                                let mut rec = item_obj.clone();
                                rec.entry("bundle".to_string())
                                    .or_insert_with(|| Value::String(sid.clone()));
                                raw_pairs.extend(extract_from_process_record(
                                    &rec,
                                    scale,
                                    screen_width,
                                    screen_height,
                                    include_system,
                                    min_size,
                                ));
                            }
                        }
                    }
                }
            }
        }
        if !handled {
            walk_ax_tree(
                data,
                scale,
                screen_width,
                screen_height,
                include_system,
                min_size,
                &mut raw_pairs,
            );
        }
    }

    // Disambiguate multiple windows of the same bundle (`bundle`, `bundle#2`, ...)
    let mut scenes = SceneMap::new();
    let mut counts: HashMap<String, usize> = HashMap::new();
    for (base_id, rect_info) in raw_pairs {
        let idx = {
            let entry = counts.entry(base_id.clone()).or_insert(0);
            *entry += 1;
            *entry
        };
        let scene_id = if idx == 1 {
            base_id
        } else {
            format!("{base_id}#{idx}")
        };
        scenes.insert(scene_id, rect_info);
    }
    scenes
}

#[must_use]
pub fn build_region_doc(
    scenes: SceneMap,
    screen_width: i64,
    screen_height: i64,
    scale: f64,
) -> RegionDoc {
    let millis = now_realtime_ns() / 1_000_000;
    let updated_at = (millis as f64) / 1000.0;
    RegionDoc {
        schema: SCENES_SCHEMA.to_string(),
        screen: ScreenInfo {
            width: screen_width,
            height: screen_height,
            scale,
        },
        updated_at,
        scenes,
    }
}

pub fn abs_path(path: &Path) -> io::Result<PathBuf> {
    if path.is_absolute() {
        Ok(path.to_path_buf())
    } else {
        Ok(std::env::current_dir()?.join(path))
    }
}

/// Atomically write JSON region file so concurrent surface-bridge readers never see partial writes.
pub fn write_region_file_atomic(path: &Path, doc: &RegionDoc) -> Result<(), String> {
    let full_path = abs_path(path).map_err(|e| format!("resolve path {}: {e}", path.display()))?;
    let parent = full_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)
        .map_err(|e| format!("create parent dir {}: {e}", parent.display()))?;

    let mut payload = serde_json::to_string_pretty(doc)
        .map_err(|e| format!("serialize region doc: {e}"))?;
    payload.push('\n');

    let pid = std::process::id();
    let mut tmp_path = None;
    let mut file_handle = None;
    for _ in 0..64 {
        let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let candidate = parent.join(format!(".onix-scenes-{pid}-{seq}.tmp"));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(fh) => {
                tmp_path = Some(candidate);
                file_handle = Some(fh);
                break;
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("create temp file {}: {e}", candidate.display())),
        }
    }

    let tmp_path = tmp_path.ok_or_else(|| "failed to allocate unique temp file".to_string())?;
    let mut fh = file_handle.ok_or_else(|| "failed to open temp file".to_string())?;

    let res = (|| -> Result<(), String> {
        fh.write_all(payload.as_bytes())
            .map_err(|e| format!("write {}: {e}", tmp_path.display()))?;
        fh.flush()
            .map_err(|e| format!("flush {}: {e}", tmp_path.display()))?;
        fh.sync_all()
            .map_err(|e| format!("fsync {}: {e}", tmp_path.display()))?;
        drop(fh);
        fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o644))
            .map_err(|e| format!("chmod {}: {e}", tmp_path.display()))?;
        fs::rename(&tmp_path, &full_path)
            .map_err(|e| format!("rename to {}: {e}", full_path.display()))?;
        Ok(())
    })();

    if res.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    res
}

/// POSIX-style shell word splitting (matching Python's `shlex.split` for `--ax-cmd`).
pub fn shlex_split(input: &str) -> Result<Vec<String>, String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_token = false;
    let mut chars = input.chars().peekable();

    while let Some(ch) = chars.next() {
        match ch {
            c if c.is_whitespace() => {
                if in_token {
                    tokens.push(std::mem::take(&mut current));
                    in_token = false;
                }
            }
            '\'' => {
                in_token = true;
                let mut closed = false;
                for c in chars.by_ref() {
                    if c == '\'' {
                        closed = true;
                        break;
                    }
                    current.push(c);
                }
                if !closed {
                    return Err("unterminated single quote in --ax-cmd".to_string());
                }
            }
            '"' => {
                in_token = true;
                let mut closed = false;
                while let Some(c) = chars.next() {
                    match c {
                        '"' => {
                            closed = true;
                            break;
                        }
                        '\\' => {
                            if let Some(&next) = chars.peek() {
                                if matches!(next, '"' | '\\' | '$' | '`' | '\n') {
                                    chars.next();
                                    if next != '\n' {
                                        current.push(next);
                                    }
                                } else {
                                    current.push('\\');
                                }
                            } else {
                                return Err("unterminated escape in --ax-cmd".to_string());
                            }
                        }
                        other => current.push(other),
                    }
                }
                if !closed {
                    return Err("unterminated double quote in --ax-cmd".to_string());
                }
            }
            '\\' => {
                in_token = true;
                if let Some(next) = chars.next() {
                    if next != '\n' {
                        current.push(next);
                    }
                } else {
                    return Err("trailing backslash in --ax-cmd".to_string());
                }
            }
            other => {
                in_token = true;
                current.push(other);
            }
        }
    }
    if in_token {
        tokens.push(current);
    }
    Ok(tokens)
}

pub fn load_ax_source(
    ax_json: Option<&str>,
    ax_cmd: Option<&str>,
    timeout: Duration,
) -> Result<Option<Value>, String> {
    if let Some(path) = ax_json {
        let raw = if path == "-" {
            let mut buf = String::new();
            io::stdin()
                .read_to_string(&mut buf)
                .map_err(|e| format!("read stdin: {e}"))?;
            buf
        } else {
            fs::read_to_string(path).map_err(|e| format!("read {path}: {e}"))?
        };
        let parsed: Value =
            serde_json::from_str(&raw).map_err(|e| format!("parse AX JSON {path}: {e}"))?;
        return Ok(Some(parsed));
    }

    if let Some(cmd_str) = ax_cmd {
        let argv = shlex_split(cmd_str)?;
        if argv.is_empty() {
            return Err("--ax-cmd is empty".to_string());
        }
        let mut child = Command::new(&argv[0])
            .args(&argv[1..])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("spawn --ax-cmd {:?}: {e}", argv[0]))?;

        let mut stdout_pipe = child.stdout.take();
        let mut stderr_pipe = child.stderr.take();
        let stdout_thread = std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(ref mut pipe) = stdout_pipe {
                let _ = pipe.read_to_end(&mut buf);
            }
            buf
        });
        let stderr_thread = std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(ref mut pipe) = stderr_pipe {
                let _ = pipe.read_to_end(&mut buf);
            }
            buf
        });

        let deadline = Instant::now() + timeout;
        let status = loop {
            match child.try_wait() {
                Ok(Some(st)) => break st,
                Ok(None) => {
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        let _ = stdout_thread.join();
                        let _ = stderr_thread.join();
                        return Err(format!(
                            "--ax-cmd timed out after {:.1}s",
                            timeout.as_secs_f64()
                        ));
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(e) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("wait --ax-cmd: {e}"));
                }
            }
        };

        let stdout_bytes = stdout_thread.join().unwrap_or_default();
        let stderr_bytes = stderr_thread.join().unwrap_or_default();

        if !status.success() {
            let code = status.code().unwrap_or(-1);
            let err_str = String::from_utf8_lossy(&stderr_bytes);
            let snippet: String = err_str.trim().chars().take(400).collect();
            return Err(format!("--ax-cmd exited with {code}: {snippet}"));
        }
        let parsed: Value = serde_json::from_slice(&stdout_bytes)
            .map_err(|e| format!("parse --ax-cmd stdout JSON: {e}"))?;
        return Ok(Some(parsed));
    }

    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_sanitize_slug_and_default_title() {
        assert_eq!(sanitize_slug("com.apple.Preferences"), "com.apple.Preferences");
        assert_eq!(sanitize_slug("my app / #2!"), "my-app-2");
        assert_eq!(sanitize_slug("!!!"), "scene");
        assert_eq!(default_title("com.apple.Preferences"), "Preferences");
        assert_eq!(default_title("com.apple.Preferences#2"), "Preferences");
        assert_eq!(default_title("Safari"), "Safari");
    }

    #[test]
    fn test_clamp_rect_gapless_and_bounds() {
        let left = clamp_rect((0.0, 29.0, 417.0, 1100.0), (1668, 2420), 2.0, 32);
        let right = clamp_rect((417.0, 29.0, 417.0, 1100.0), (1668, 2420), 2.0, 32);
        assert_eq!(left, Some((0, 58, 834, 2200)));
        assert_eq!(right, Some((834, 58, 834, 2200)));

        // Out of bounds clipped cleanly
        let clipped = clamp_rect((-50.0, 100.0, 200.0, 300.0), (500, 500), 1.0, 10);
        assert_eq!(clipped, Some((0, 100, 150, 300)));

        // Too small rejected
        assert_eq!(clamp_rect((0.0, 0.0, 10.0, 100.0), (500, 500), 1.0, 32), None);
        assert_eq!(clamp_rect((0.0, 0.0, 0.0, 100.0), (500, 500), 1.0, 1), None);
    }

    #[test]
    fn test_parse_layout_spec() {
        let (sid, rect) =
            parse_layout_spec("app.left:0,0,834,1200:LeftApp", 1668, 2420, 1.0).unwrap();
        assert_eq!(sid, "app.left");
        assert_eq!(
            rect,
            SceneRect {
                x: 0,
                y: 0,
                w: 834,
                h: 1200,
                title: "LeftApp".to_string(),
            }
        );

        let (sid2, rect2) =
            parse_layout_spec("com.example.Notes:10,20,400,600", 1668, 2420, 2.0).unwrap();
        assert_eq!(sid2, "com.example.Notes");
        assert_eq!(rect2.x, 20);
        assert_eq!(rect2.y, 40);
        assert_eq!(rect2.w, 800);
        assert_eq!(rect2.h, 1200);
        assert_eq!(rect2.title, "Notes");

        assert!(parse_layout_spec("bad-spec", 1668, 2420, 1.0).is_err());
        assert!(parse_layout_spec(":0,0,10,10", 1668, 2420, 1.0).is_err());
        assert!(parse_layout_spec("a:1,2,3", 1668, 2420, 1.0).is_err());
    }

    #[test]
    fn test_extract_scenes_stage_manager_ax() {
        let ax = json!([
            {
                "pid": 100,
                "bundle": "com.apple.springboard",
                "process": "SpringBoard",
                "state": "active",
                "screen": [834, 1210, 2.0],
                "windows": [{"class": "SBMainSwitcherWindow", "level": 0, "frame": [0, 0, 834, 1210]}]
            },
            {
                "pid": 201,
                "bundle": "com.apple.Preferences",
                "process": "Settings",
                "state": "active",
                "screen": [834, 1210, 2.0],
                "windows": [
                    {"class": "UIWindow", "level": 0, "frame": [0, 29, 417, 1100]},
                    {"class": "UIRemoteKeyboardWindow", "level": 10000001, "frame": [0, 900, 834, 310]}
                ]
            },
            {
                "pid": 202,
                "bundle": "com.apple.mobilesafari",
                "process": "Safari",
                "state": "active",
                "windows": [
                    {"class": "UIWindow", "level": 0, "frame": [417, 29, 417, 1100]},
                    {"class": "UIWindow", "level": 0, "frame": [417, 29, 417, 1100]}
                ]
            },
            {
                "pid": 203,
                "bundle": "com.example.Bg",
                "state": "background",
                "windows": [{"class": "UIWindow", "level": 0, "frame": [0, 0, 834, 1210]}]
            }
        ]);

        assert_eq!(detect_screen_from_ax(&ax), (Some(1668), Some(2420), Some(2.0)));

        let scenes = extract_scenes_from_ax(&ax, 2.0, 1668, 2420, false, 32);
        assert_eq!(scenes.len(), 2);
        assert_eq!(
            scenes.get("com.apple.Preferences"),
            Some(&SceneRect {
                x: 0,
                y: 58,
                w: 834,
                h: 2200,
                title: "Settings".to_string(),
            })
        );
        assert_eq!(
            scenes.get("com.apple.mobilesafari"),
            Some(&SceneRect {
                x: 834,
                y: 58,
                w: 834,
                h: 2200,
                title: "Safari".to_string(),
            })
        );
    }

    #[test]
    fn test_multi_window_disambiguation_and_recursive_ax() {
        let ax = json!({
            "role": "root",
            "children": [
                {"role": "window", "bundle": "com.example.App", "title": "Win1", "frame": {"origin": {"x": 0, "y": 0}, "size": {"width": 400, "height": 600}}},
                {"role": "window", "bundle": "com.example.App", "title": "Win2", "frame": {"x": 400, "y": 0, "w": 400, "h": 600}}
            ]
        });
        let scenes = extract_scenes_from_ax(&ax, 1.0, 1600, 1200, false, 32);
        assert!(scenes.contains_key("com.example.App"));
        assert!(scenes.contains_key("com.example.App#2"));
        assert_eq!(scenes["com.example.App"].w, 400);
        assert_eq!(scenes["com.example.App#2"].x, 400);
    }

    #[test]
    fn test_shlex_split() {
        assert_eq!(
            shlex_split("simax info --format 'json pretty' \"hello world\"").unwrap(),
            vec!["simax", "info", "--format", "json pretty", "hello world"]
        );
        assert!(shlex_split("unterminated 'quote").is_err());
    }
}
