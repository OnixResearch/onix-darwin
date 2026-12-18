// SPDX-License-Identifier: Apache-2.0

//! Semantic iOS Accessibility tree normalization, filtering, and structural diffing.

use std::collections::HashMap;

use serde_json::{Map, Value, json};

/// Roles that are inherently interactive on iOS / iPadOS Accessibility trees.
pub const INTERACTIVE_ROLE_KEYWORDS: &[&str] = &[
    "button",
    "cell",
    "switch",
    "toggle",
    "textfield",
    "searchfield",
    "securetextfield",
    "textview",
    "slider",
    "link",
    "tab",
    "menuitem",
    "checkbox",
    "radio",
    "segmentedcontrol",
    "stepper",
    "picker",
    "combobox",
    "disclosure",
    "popup",
    "row",
    "icon",
    "keyboardkey",
    "key",
];

pub const INTERACTIVE_ACTION_KEYWORDS: &[&str] = &[
    "press",
    "tap",
    "click",
    "activate",
    "increment",
    "decrement",
    "confirm",
    "showmenu",
];

pub const INTERACTIVE_TRAIT_KEYWORDS: &[&str] = &[
    "button",
    "link",
    "adjustable",
    "searchfield",
    "keyboardkey",
    "selected",
    "tab",
];

#[derive(Debug, Clone)]
pub struct TreeSnapshot {
    pub snapshot_id: String,
    pub timestamp: f64,
    pub device: String,
    pub elements: Vec<Value>,
    pub meta: Map<String, Value>,
}

#[derive(Debug, Default, Clone)]
pub struct FilterCriteria<'a> {
    pub role: Option<&'a str>,
    pub label: Option<&'a str>,
    pub label_contains: Option<&'a str>,
    pub identifier: Option<&'a str>,
    pub value_contains: Option<&'a str>,
    pub interactive_only: bool,
    pub max_depth: Option<i64>,
    pub case_sensitive: bool,
    pub limit: Option<usize>,
}

pub fn value_to_float(val: Option<&Value>, default: f64) -> f64 {
    let Some(v) = val else {
        return default;
    };
    match v {
        Value::Number(n) => n.as_f64().unwrap_or(default),
        Value::String(s) => s.trim().parse::<f64>().unwrap_or(default),
        Value::Bool(b) => {
            if *b {
                1.0
            } else {
                0.0
            }
        }
        _ => default,
    }
}

pub fn value_to_str(val: Option<&Value>) -> String {
    let Some(v) = val else {
        return String::new();
    };
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Bool(b) => {
            if *b {
                "True".to_string()
            } else {
                "False".to_string()
            }
        }
        Value::Number(n) => n.to_string(),
        other => other.to_string(),
    }
}

fn value_truthy(val: &Value) -> bool {
    match val {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(m) => !m.is_empty(),
    }
}

fn round2(val: f64) -> f64 {
    let r = (val * 100.0).round() / 100.0;
    if r == 0.0 { 0.0 } else { r }
}

pub fn extract_frame(node: &Map<String, Value>) -> Map<String, Value> {
    let raw_frame = node
        .get("frame")
        .filter(|v| !v.is_null())
        .or_else(|| node.get("AXFrame").filter(|v| !v.is_null()))
        .or_else(|| node.get("rect").filter(|v| !v.is_null()))
        .or_else(|| node.get("bounds").filter(|v| !v.is_null()));

    let (x, y, w, h) = match raw_frame {
        Some(Value::Object(rf)) => {
            if rf.contains_key("origin") || rf.contains_key("size") {
                let origin = rf.get("origin").and_then(Value::as_object);
                let size = rf.get("size").and_then(Value::as_object);
                let x = origin.map_or(0.0, |o| value_to_float(o.get("x"), 0.0));
                let y = origin.map_or(0.0, |o| value_to_float(o.get("y"), 0.0));
                let w = size.map_or(0.0, |s| {
                    value_to_float(s.get("width").or_else(|| s.get("w")), 0.0)
                });
                let h = size.map_or(0.0, |s| {
                    value_to_float(s.get("height").or_else(|| s.get("h")), 0.0)
                });
                (x, y, w, h)
            } else {
                let x = value_to_float(rf.get("x"), 0.0);
                let y = value_to_float(rf.get("y"), 0.0);
                let w = value_to_float(rf.get("w").or_else(|| rf.get("width")), 0.0);
                let h = value_to_float(rf.get("h").or_else(|| rf.get("height")), 0.0);
                (x, y, w, h)
            }
        }
        Some(Value::Array(arr)) if arr.len() >= 4 => (
            value_to_float(arr.first(), 0.0),
            value_to_float(arr.get(1), 0.0),
            value_to_float(arr.get(2), 0.0),
            value_to_float(arr.get(3), 0.0),
        ),
        _ => (
            value_to_float(node.get("x"), 0.0),
            value_to_float(node.get("y"), 0.0),
            value_to_float(node.get("w").or_else(|| node.get("width")), 0.0),
            value_to_float(node.get("h").or_else(|| node.get("height")), 0.0),
        ),
    };

    let cx = round2(x + (w / 2.0));
    let cy = round2(y + (h / 2.0));
    let mut out = Map::new();
    out.insert("x".to_string(), json!(round2(x)));
    out.insert("y".to_string(), json!(round2(y)));
    out.insert("w".to_string(), json!(round2(w)));
    out.insert("h".to_string(), json!(round2(h)));
    out.insert("cx".to_string(), json!(cx));
    out.insert("cy".to_string(), json!(cy));
    out
}

fn infer_interactive(node: &Map<String, Value>, role: &str, enabled: bool) -> bool {
    if let Some(Value::Bool(b)) = node.get("interactive") {
        return *b;
    }

    let role_low = role.to_lowercase();
    if INTERACTIVE_ROLE_KEYWORDS
        .iter()
        .any(|kw| role_low.contains(kw))
    {
        return enabled;
    }

    let actions = node
        .get("actions")
        .filter(|v| !v.is_null() && value_truthy(v))
        .or_else(|| node.get("AXActions"));
    if let Some(Value::Array(acts)) = actions {
        for act in acts {
            let act_s = value_to_str(Some(act)).to_lowercase();
            if INTERACTIVE_ACTION_KEYWORDS
                .iter()
                .any(|kw| act_s.contains(kw))
            {
                return enabled;
            }
        }
    }

    let traits = node
        .get("traits")
        .filter(|v| !v.is_null() && value_truthy(v))
        .or_else(|| node.get("AXTraits"));
    match traits {
        Some(Value::String(s)) => {
            let tr_s = s.to_lowercase();
            if INTERACTIVE_TRAIT_KEYWORDS
                .iter()
                .any(|kw| tr_s.contains(kw))
            {
                return enabled;
            }
        }
        Some(Value::Array(list)) => {
            for tr in list {
                let tr_s = value_to_str(Some(tr)).to_lowercase();
                if INTERACTIVE_TRAIT_KEYWORDS
                    .iter()
                    .any(|kw| tr_s.contains(kw))
                {
                    return enabled;
                }
            }
        }
        _ => {}
    }

    false
}

fn extract_children(node: &Map<String, Value>) -> Vec<&Map<String, Value>> {
    for key in ["children", "AXChildren", "elements", "subviews", "nodes"] {
        if let Some(Value::Array(arr)) = node.get(key) {
            return arr.iter().filter_map(Value::as_object).collect();
        }
    }
    Vec::new()
}

/// Normalize a nested iOS Accessibility JSON payload into a flat list of
/// deterministic elements (`e1`, `e2`, ...) plus root app metadata.
pub fn normalize_ax_tree(raw_data: &Value) -> (Vec<Value>, Map<String, Value>) {
    let mut roots: Vec<&Map<String, Value>> = Vec::new();
    let mut meta: Map<String, Value> = Map::new();

    match raw_data {
        Value::Array(items) => {
            roots.extend(items.iter().filter_map(Value::as_object));
        }
        Value::Object(obj) => {
            if let Some(app) = obj.get("app")
                && (app.is_string() || app.is_object())
            {
                meta.insert("app".to_string(), app.clone());
            }
            if let Some(bid) = obj.get("bundle_id").and_then(Value::as_str) {
                meta.insert("bundle_id".to_string(), Value::String(bid.to_string()));
            }
            if let Some(bid) = obj.get("bundleId").and_then(Value::as_str) {
                meta.insert("bundle_id".to_string(), Value::String(bid.to_string()));
            }

            let has_node_keys = ["role", "AXRole", "type", "label", "AXLabel"]
                .iter()
                .any(|k| obj.contains_key(*k));

            if let Some(Value::Object(tree)) = obj.get("tree") {
                roots.push(tree);
            } else if let Some(Value::Array(tree)) = obj.get("tree") {
                roots.extend(tree.iter().filter_map(Value::as_object));
            } else if let Some(Value::Object(root)) = obj.get("root") {
                roots.push(root);
            } else if let Some(Value::Array(elems)) = obj.get("elements")
                && !has_node_keys
            {
                roots.extend(elems.iter().filter_map(Value::as_object));
            } else if let Some(Value::Array(nodes)) = obj.get("nodes")
                && !has_node_keys
            {
                roots.extend(nodes.iter().filter_map(Value::as_object));
            } else {
                roots.push(obj);
            }
        }
        _ => {}
    }

    let mut elements: Vec<Value> = Vec::new();
    let mut counter: usize = 0;

    fn walk(
        node: &Map<String, Value>,
        depth: usize,
        parent_id: Option<&str>,
        counter: &mut usize,
        elements: &mut Vec<Value>,
        meta: &mut Map<String, Value>,
    ) {
        *counter += 1;
        let elem_id = format!("e{}", *counter);

        let role = ["role", "AXRole", "type", "elementType", "class"]
            .iter()
            .map(|k| value_to_str(node.get(*k)))
            .find(|s| !s.is_empty())
            .unwrap_or_else(|| "AXUnknown".to_string());

        let label = ["label", "AXLabel", "title", "AXTitle", "name", "text"]
            .iter()
            .filter_map(|k| node.get(*k))
            .filter(|v| !v.is_null())
            .map(|v| value_to_str(Some(v)))
            .find(|s| !s.is_empty())
            .unwrap_or_default();

        let identifier = [
            "identifier",
            "AXUniqueId",
            "AXIdentifier",
            "accessibilityIdentifier",
        ]
        .iter()
        .filter_map(|k| node.get(*k))
        .filter(|v| !v.is_null())
        .map(|v| value_to_str(Some(v)))
        .find(|s| !s.is_empty())
        .unwrap_or_default();

        let value = if let Some(v) = node.get("value") {
            v.clone()
        } else if let Some(v) = node.get("AXValue") {
            v.clone()
        } else {
            Value::Null
        };

        let enabled_raw = node
            .get("enabled")
            .or_else(|| node.get("AXEnabled"))
            .or_else(|| node.get("isEnabled"));
        let enabled = match enabled_raw {
            None | Some(Value::Null) => true,
            Some(v) => value_truthy(v),
        };

        let focused_raw = node
            .get("focused")
            .or_else(|| node.get("AXFocused"))
            .or_else(|| node.get("isFocused"));
        let focused = match focused_raw {
            None | Some(Value::Null) => false,
            Some(v) => value_truthy(v),
        };

        let frame = extract_frame(node);
        let interactive = infer_interactive(node, &role, enabled);

        let mut elem = Map::new();
        elem.insert("id".to_string(), Value::String(elem_id.clone()));
        elem.insert("role".to_string(), Value::String(role));
        elem.insert("label".to_string(), Value::String(label.clone()));
        elem.insert("identifier".to_string(), Value::String(identifier));
        elem.insert("value".to_string(), value);
        elem.insert("frame".to_string(), Value::Object(frame));
        elem.insert("enabled".to_string(), Value::Bool(enabled));
        elem.insert("focused".to_string(), Value::Bool(focused));
        elem.insert("interactive".to_string(), Value::Bool(interactive));
        elem.insert("depth".to_string(), json!(depth));
        if let Some(pid) = parent_id {
            elem.insert("parent_id".to_string(), Value::String(pid.to_string()));
        }

        elements.push(Value::Object(elem));

        if depth == 0 {
            if !meta.contains_key("app") && !label.is_empty() {
                meta.insert("app".to_string(), Value::String(label));
            }
            if !meta.contains_key("bundle_id") {
                let bid = node
                    .get("bundle_id")
                    .or_else(|| node.get("bundleId"))
                    .or_else(|| node.get("AXBundleIdentifier"))
                    .and_then(Value::as_str);
                if let Some(b) = bid
                    && !b.is_empty()
                {
                    meta.insert("bundle_id".to_string(), Value::String(b.to_string()));
                }
            }
        }

        for child in extract_children(node) {
            walk(child, depth + 1, Some(&elem_id), counter, elements, meta);
        }
    }

    for r in roots {
        walk(r, 0, None, &mut counter, &mut elements, &mut meta);
    }

    (elements, meta)
}

/// Filter normalized AX elements by semantic criteria.
pub fn filter_elements(elements: &[Value], criteria: &FilterCriteria<'_>) -> Vec<Value> {
    let norm = |s: &str| -> String {
        if criteria.case_sensitive {
            s.to_string()
        } else {
            s.to_lowercase()
        }
    };

    let role_q = criteria.role.map(norm);
    let label_q = criteria.label.map(norm);
    let label_sub_q = criteria.label_contains.map(norm);
    let ident_q = criteria.identifier.map(norm);
    let val_sub_q = criteria.value_contains.map(norm);

    let mut out: Vec<Value> = Vec::new();
    for elem in elements {
        let Some(obj) = elem.as_object() else {
            continue;
        };
        if criteria.interactive_only && !obj.get("interactive").and_then(Value::as_bool).unwrap_or(false) {
            continue;
        }
        if let Some(max_d) = criteria.max_depth {
            let depth = obj.get("depth").and_then(Value::as_i64).unwrap_or(0);
            if depth > max_d {
                continue;
            }
        }
        if let Some(ref rq) = role_q {
            let el_role = norm(&value_to_str(obj.get("role")));
            let ax_prefixed = if criteria.case_sensitive {
                format!("AX{rq}")
            } else {
                format!("ax{rq}")
            };
            if &el_role != rq && el_role != ax_prefixed {
                continue;
            }
        }
        if let Some(ref lq) = label_q
            && &norm(&value_to_str(obj.get("label"))) != lq
        {
            continue;
        }
        if let Some(ref lsq) = label_sub_q
            && !norm(&value_to_str(obj.get("label"))).contains(lsq.as_str())
        {
            continue;
        }
        if let Some(ref iq) = ident_q
            && &norm(&value_to_str(obj.get("identifier"))) != iq
        {
            continue;
        }
        if let Some(ref vsq) = val_sub_q {
            let v = obj.get("value");
            if v.is_none() || v.is_some_and(Value::is_null) {
                continue;
            }
            if !norm(&value_to_str(v)).contains(vsq.as_str()) {
                continue;
            }
        }

        out.push(elem.clone());
        if let Some(lim) = criteria.limit
            && lim > 0
            && out.len() >= lim
        {
            break;
        }
    }
    out
}

/// Ordered key map preserving insertion order for deterministic structural diffing.
struct OrderedKeyMap<'a> {
    entries: Vec<(String, &'a Value)>,
    index: HashMap<String, usize>,
}

impl<'a> OrderedKeyMap<'a> {
    fn from_elements(elements: &'a [Value]) -> Self {
        let mut counts: HashMap<String, usize> = HashMap::new();
        let mut entries: Vec<(String, &'a Value)> = Vec::with_capacity(elements.len());
        let mut index: HashMap<String, usize> = HashMap::with_capacity(elements.len());

        for elem in elements {
            let ident = value_to_str(elem.get("identifier"));
            let ident_t = ident.trim();
            let role = value_to_str(elem.get("role"));
            let role_t = role.trim();
            let label = value_to_str(elem.get("label"));
            let label_t = label.trim();
            let depth = elem.get("depth").and_then(Value::as_i64).unwrap_or(0);

            let base = if !ident_t.is_empty() {
                format!("id:{ident_t}|{role_t}")
            } else if !label_t.is_empty() {
                format!("rl:{role_t}|{label_t}")
            } else {
                format!("anon:{role_t}|d{depth}")
            };

            let occ = counts.get(&base).copied().unwrap_or(0);
            counts.insert(base.clone(), occ + 1);
            let key = if occ == 0 {
                base
            } else {
                format!("{base}#{occ}")
            };

            let idx = entries.len();
            entries.push((key.clone(), elem));
            index.insert(key, idx);
        }

        Self { entries, index }
    }

    fn get(&self, key: &str) -> Option<&'a Value> {
        self.index.get(key).map(|&i| self.entries[i].1)
    }

    fn contains_key(&self, key: &str) -> bool {
        self.index.contains_key(key)
    }
}

/// Compute a deterministic structural diff between two normalized AX snapshots.
pub fn diff_ax_elements(before: &[Value], after: &[Value]) -> Map<String, Value> {
    let map_a = OrderedKeyMap::from_elements(before);
    let map_b = OrderedKeyMap::from_elements(after);

    let mut added: Vec<Value> = Vec::new();
    let mut removed: Vec<Value> = Vec::new();
    let mut changed_values: Vec<Value> = Vec::new();
    let mut changed_frames: Vec<Value> = Vec::new();
    let mut unchanged_count: usize = 0;

    for (k, elem_b) in &map_b.entries {
        if !map_a.contains_key(k) {
            added.push((*elem_b).clone());
        }
    }

    for (k, elem_a) in &map_a.entries {
        let Some(elem_b) = map_b.get(k) else {
            removed.push((*elem_a).clone());
            continue;
        };

        let mut mutated = false;

        let mut val_diffs = Map::new();
        for field_name in ["value", "enabled", "focused", "label"] {
            let va = elem_a.get(field_name).unwrap_or(&Value::Null);
            let vb = elem_b.get(field_name).unwrap_or(&Value::Null);
            if va != vb {
                val_diffs.insert(
                    field_name.to_string(),
                    json!({ "before": va, "after": vb }),
                );
            }
        }

        if !val_diffs.is_empty() {
            mutated = true;
            changed_values.push(json!({
                "key": k,
                "id_before": elem_a.get("id").cloned().unwrap_or(Value::Null),
                "id_after": elem_b.get("id").cloned().unwrap_or(Value::Null),
                "role": elem_b.get("role").cloned().unwrap_or(Value::Null),
                "label": elem_b.get("label").cloned().unwrap_or(Value::Null),
                "identifier": elem_b.get("identifier").cloned().unwrap_or(Value::Null),
                "before": elem_a.get("value").cloned().unwrap_or(Value::Null),
                "after": elem_b.get("value").cloned().unwrap_or(Value::Null),
                "changes": Value::Object(val_diffs),
            }));
        }

        let empty_map = Map::new();
        let fa = elem_a
            .get("frame")
            .and_then(Value::as_object)
            .unwrap_or(&empty_map);
        let fb = elem_b
            .get("frame")
            .and_then(Value::as_object)
            .unwrap_or(&empty_map);
        let frame_changed = ["x", "y", "w", "h"]
            .iter()
            .any(|fk| fa.get(*fk) != fb.get(*fk));

        if frame_changed {
            mutated = true;
            changed_frames.push(json!({
                "key": k,
                "id_before": elem_a.get("id").cloned().unwrap_or(Value::Null),
                "id_after": elem_b.get("id").cloned().unwrap_or(Value::Null),
                "role": elem_b.get("role").cloned().unwrap_or(Value::Null),
                "label": elem_b.get("label").cloned().unwrap_or(Value::Null),
                "identifier": elem_b.get("identifier").cloned().unwrap_or(Value::Null),
                "before": Value::Object(fa.clone()),
                "after": Value::Object(fb.clone()),
            }));
        }

        if !mutated {
            unchanged_count += 1;
        }
    }

    let has_changes = !added.is_empty()
        || !removed.is_empty()
        || !changed_values.is_empty()
        || !changed_frames.is_empty();
    let summary = format!(
        "+{} added, -{} removed, {} value changed, {} frames changed",
        added.len(),
        removed.len(),
        changed_values.len(),
        changed_frames.len()
    );

    let mut out = Map::new();
    out.insert("added".to_string(), Value::Array(added.clone()));
    out.insert("removed".to_string(), Value::Array(removed.clone()));
    out.insert(
        "changed_values".to_string(),
        Value::Array(changed_values.clone()),
    );
    out.insert(
        "changed_frames".to_string(),
        Value::Array(changed_frames.clone()),
    );
    out.insert("summary".to_string(), Value::String(summary));
    out.insert(
        "counts".to_string(),
        json!({
            "added": added.len(),
            "removed": removed.len(),
            "changed_values": changed_values.len(),
            "changed_frames": changed_frames.len(),
            "unchanged": unchanged_count,
            "before_total": before.len(),
            "after_total": after.len(),
        }),
    );
    out.insert("has_changes".to_string(), Value::Bool(has_changes));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_settings_tree(step: usize) -> Value {
        let general_val = if step < 2 { "Off" } else { "On" };
        let mut children = vec![
            json!({
                "role": "AXSearchField",
                "label": "Search",
                "identifier": "settings.search",
                "value": "",
                "frame": {"x": 20, "y": 54, "w": 300, "h": 36},
                "enabled": true,
                "focused": false,
            }),
            json!({
                "role": "AXCell",
                "label": "Wi-Fi",
                "identifier": "settings.wifi",
                "value": "OnixLab-5G",
                "frame": {"x": 20, "y": 110, "w": 300, "h": 44},
                "enabled": true,
                "children": [
                    {
                        "role": "AXStaticText",
                        "label": "Wi-Fi",
                        "frame": {"x": 36, "y": 120, "w": 100, "h": 24},
                    }
                ],
            }),
            json!({
                "role": "AXCell",
                "label": "Bluetooth",
                "identifier": "settings.bluetooth",
                "value": "On",
                "frame": {"x": 20, "y": 154, "w": 300, "h": 44},
                "enabled": true,
            }),
            json!({
                "role": "AXSwitch",
                "label": "General",
                "identifier": "settings.general.toggle",
                "value": general_val,
                "frame": {"x": 260, "y": 210, "w": 52, "h": 32},
                "enabled": true,
            }),
        ];
        if step >= 2 {
            children.push(json!({
                "role": "AXCell",
                "label": "Wi-Fi Networks",
                "identifier": "settings.wifi.networks",
                "value": "3 available",
                "frame": {"x": 340, "y": 110, "w": 440, "h": 48},
                "enabled": true,
            }));
        }
        json!({
            "role": "AXApplication",
            "label": "Settings",
            "bundle_id": "com.apple.Preferences",
            "frame": {"x": 0, "y": 0, "w": 834, "h": 1100},
            "children": children,
        })
    }

    #[test]
    fn normalize_and_filter_settings_tree() {
        let raw = sample_settings_tree(0);
        let (elems, meta) = normalize_ax_tree(&raw);
        assert_eq!(elems.len(), 6);
        assert_eq!(meta.get("app"), Some(&json!("Settings")));
        assert_eq!(meta.get("bundle_id"), Some(&json!("com.apple.Preferences")));
        assert_eq!(elems[0]["id"], "e1");
        assert!(elems[0].get("parent_id").is_none());
        assert_eq!(elems[1]["parent_id"], "e1");

        let interactive = filter_elements(
            &elems,
            &FilterCriteria {
                interactive_only: true,
                ..Default::default()
            },
        );
        assert_eq!(interactive.len(), 4);

        let wifi = filter_elements(
            &elems,
            &FilterCriteria {
                label: Some("Wi-Fi"),
                interactive_only: true,
                ..Default::default()
            },
        );
        assert_eq!(wifi.len(), 1);
        assert_eq!(wifi[0]["frame"]["cx"], json!(170.0));
        assert_eq!(wifi[0]["frame"]["cy"], json!(132.0));

        // Short role matching: "Cell" matches "AXCell"
        let cells = filter_elements(
            &elems,
            &FilterCriteria {
                role: Some("Cell"),
                ..Default::default()
            },
        );
        assert_eq!(cells.len(), 2);
    }

    #[test]
    fn diff_detects_added_and_value_change() {
        let (before, _) = normalize_ax_tree(&sample_settings_tree(0));
        let (after, _) = normalize_ax_tree(&sample_settings_tree(2));
        let diff = diff_ax_elements(&before, &after);
        assert_eq!(diff.get("has_changes"), Some(&json!(true)));
        let added = diff["added"].as_array().expect("added array");
        assert_eq!(added.len(), 1);
        assert_eq!(added[0]["label"], "Wi-Fi Networks");

        let changed = diff["changed_values"].as_array().expect("changed_values");
        assert_eq!(changed.len(), 1);
        assert_eq!(changed[0]["label"], "General");
        assert_eq!(changed[0]["before"], "Off");
        assert_eq!(changed[0]["after"], "On");
    }

    #[test]
    fn extract_frame_variants() {
        let nested = json!({"AXFrame": {"origin": {"x": 10, "y": 20}, "size": {"width": 100, "height": 50}}});
        let f1 = extract_frame(nested.as_object().expect("obj"));
        assert_eq!(f1["cx"], json!(60.0));
        assert_eq!(f1["cy"], json!(45.0));

        let arr = json!({"bounds": [5, 15, 30, 10]});
        let f2 = extract_frame(arr.as_object().expect("obj"));
        assert_eq!(f2["cx"], json!(20.0));
        assert_eq!(f2["cy"], json!(20.0));
    }
}
