// SPDX-License-Identifier: GPL-3.0-or-later

//! Pure deterministic Functional Core for `onix-iosd`.
//!
//! Invariant: ZERO unsafe code, ZERO filesystem, socket, subprocess, environment,
//! threading, signal, or wall-clock access. Every domain policy, parser, validator,
//! classifier, and state-transition planner takes explicit inputs and returns typed values.

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, HashSet};
use std::sync::OnceLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

pub const DEFAULT_DEVICE: &str = "onix-ipad";
pub const DEFAULT_MODEL: &str = "iPad Pro 11-inch (M5)";
pub const DEFAULT_PRESET: &str = "lean";
pub const DEFAULT_RING_IDLE_MS: u64 = 1000;
pub const DEFAULT_LINUX_DIRS: &[&str] = &["Downloads", "Documents", "Pictures"];

pub const SPRINGBOARD_BUNDLE_IDS: &[&str] = &[
    "",
    "com.apple.springboard",
    "com.apple.lockscreen",
    "com.apple.loginwindow",
    "springboard",
];

pub const PNG_SIG: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
pub const OUTBOX_IGNORED_SUFFIXES: &[&str] = &[".part", ".tmp", ".crdownload", ".download", "~"];

pub const VALID_PRESETS: &[&str] = &["full", "lean", "minimal"];
pub const VALID_BIOMETRIC_ACTIONS: &[&str] = &["match", "nomatch", "enroll", "unenroll"];
pub const VALID_THEMES: &[&str] = &["dark", "light", "auto"];
pub const VALID_CONTRASTS: &[&str] = &["normal", "high", "auto"];
pub const MEDIA_HID_ACTIONS: &[&str] = &["play-pause", "next", "prev", "volup", "voldown", "mute"];

pub const OUTBOX_EVENTS_MAX: usize = 256;
pub const CLIPBOARD_SEEN_IMAGES_MAX: usize = 256;
pub const OUTBOX_URL_TXT_MAX_BYTES: usize = 4096;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CurtainState {
    pub bundle_id: String,
    pub is_springboard: bool,
    pub curtain_active: bool,
    pub state: &'static str,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ThemeRequest {
    pub theme: String,
    pub contrast: Option<String>,
    pub accent_rgb: Option<Value>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PortalSettings {
    pub theme: Option<String>,
    pub theme_raw: String,
    pub contrast: String,
    pub contrast_available: bool,
    pub accent_rgb: Option<[f64; 3]>,
    pub portal_available: bool,
}

impl Default for PortalSettings {
    fn default() -> Self {
        Self {
            theme: None,
            theme_raw: String::new(),
            contrast: "normal".to_string(),
            contrast_available: false,
            accent_rgb: None,
            portal_available: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ThemeTransitionPlan {
    pub fallback: bool,
    pub changed: bool,
    pub theme: String,
    pub contrast: String,
    pub accent_rgb: Option<[f64; 3]>,
    pub theme_changed: bool,
    pub contrast_changed: bool,
    pub contrast_should_apply: bool,
    pub accent_changed: bool,
    pub portal_available: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboxClassification {
    pub ignored: bool,
    pub reason: Option<&'static str>,
    pub kind: &'static str,
    pub target: Option<String>,
}

impl OutboxClassification {
    fn ignored(reason: &'static str) -> Self {
        Self {
            ignored: true,
            reason: Some(reason),
            kind: "ignored",
            target: None,
        }
    }

    fn entry(kind: &'static str, target: String) -> Self {
        Self {
            ignored: false,
            reason: None,
            kind,
            target: Some(target),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PoolSlot {
    pub device: String,
    pub device_dir: String,
    pub state: String,
    pub pooled: bool,
    pub isolated: bool,
    pub app: Option<String>,
    pub preset: String,
    pub reflinked: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub acquired_at: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub released_at: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PoolAllocationAction {
    ReusePrimary,
    ReusePooled,
    CloneIsolated,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PoolAllocationPlan {
    pub action: PoolAllocationAction,
    pub device: String,
    pub device_dir: Option<String>,
    pub isolated: bool,
    pub pooled: bool,
    pub reused: bool,
    pub preset: Option<String>,
    pub app: Option<String>,
}

macro_rules! static_regex {
    ($name:ident, $pat:expr) => {
        fn $name() -> &'static Regex {
            static RE: OnceLock<Regex> = OnceLock::new();
            RE.get_or_init(|| Regex::new($pat).expect("valid static regex"))
        }
    };
}

static_regex!(bundle_id_re, r"^[A-Za-z0-9_-]+(?:\.[A-Za-z0-9_-]+)+$");
static_regex!(url_line_re, r"^https?://\S+$");
static_regex!(webloc_url_re, r"<string>\s*(https?://[^<\s]+)\s*</string>");
static_regex!(uint32_re, r"uint32\s+(\d+)");
static_regex!(scheme_digit_re, r"\b([012])\b");
static_regex!(contrast_digit_re, r"\b([01])\b");
static_regex!(non_slug_re, r"[^a-z0-9]+");
static_regex!(non_icon_re, r"[^A-Za-z0-9._-]+");

fn accent_tuple_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        let fp = r"[-+]?(?:\d+\.?\d*|\.\d+)(?:[eE][-+]?\d+)?";
        let pat = format!(
            r"[\(\[]\s*(?:double\s+)?({fp})\s*,\s*(?:double\s+)?({fp})\s*,\s*(?:double\s+)?({fp})\s*[\)\]]"
        );
        Regex::new(&pat).expect("valid accent_tuple regex")
    })
}

pub fn preset_features(preset: &str) -> Option<Value> {
    match preset {
        "full" => Some(json!({ "features": {} })),
        "lean" => Some(json!({
            "features": { "wallpaper": false, "spotlight": false, "siri": false, "widgets": false }
        })),
        "minimal" => Some(json!({
            "features": {
                "wallpaper": false, "spotlight": false, "siri": false, "widgets": false,
                "maps": false, "photos": false, "files": false, "location": false,
            }
        })),
        _ => None,
    }
}

pub fn media_hid_commands(action: &str) -> Option<&'static [&'static str]> {
    match action {
        "play-pause" => Some(&["key down 205 12", "key up 205 12"]),
        "next" => Some(&["key down 181 12", "key up 181 12"]),
        "prev" => Some(&["key down 182 12", "key up 182 12"]),
        "volup" => Some(&["button volup down", "button volup up"]),
        "voldown" => Some(&["button voldown down", "button voldown up"]),
        "mute" => Some(&["key down 226 12", "key up 226 12"]),
        _ => None,
    }
}

/// Return true if a Linux `/proc/<pid>/stat` payload reports zombie state (`'Z'`).
pub fn parse_proc_stat_is_zombie(stat_txt: &str) -> bool {
    let Some(rparen) = stat_txt.rfind(')') else {
        return false;
    };
    let start = rparen.saturating_add(2);
    start <= stat_txt.len()
        && stat_txt[start..]
            .split_whitespace()
            .next()
            .is_some_and(|tok| tok == "Z")
}

/// Parse an explicit `SIMFB_RING_IDLE_MS` string value with a non-negative fallback.
pub fn parse_ring_idle_ms(raw: Option<&str>) -> u64 {
    let text = raw.unwrap_or("").trim();
    if text.is_empty() {
        return DEFAULT_RING_IDLE_MS;
    }
    text.parse::<i64>()
        .map_or(DEFAULT_RING_IDLE_MS, |v| v.max(0) as u64)
}

/// Strip any leading `device-a64-` prefix and fall back to `DEFAULT_DEVICE`.
pub fn normalize_dev_slug(name: &str) -> String {
    let raw = name.trim();
    let stripped = raw.strip_prefix("device-a64-").unwrap_or(raw);
    if stripped.is_empty()
        || stripped == "."
        || stripped.contains('/')
        || stripped.contains('\\')
        || stripped.contains("..")
        || stripped.contains('\0')
    {
        DEFAULT_DEVICE.to_string()
    } else {
        stripped.to_string()
    }
}

/// Convert a bundle ID or app name into a bounded lowercase CoW device slug.
pub fn sanitize_app_slug(app: &str) -> String {
    let lower = app.to_lowercase();
    let replaced = non_slug_re().replace_all(&lower, "-");
    let trimmed = replaced.trim_matches('-');
    let bounded = if trimmed.len() > 48 {
        trimmed[..48].trim_end_matches('-')
    } else {
        trimmed
    };
    if bounded.is_empty() {
        "isolated".to_string()
    } else {
        bounded.to_string()
    }
}

/// Sanitize a bundle ID for safe filename lookup in icon and token paths.
pub fn sanitize_icon_id(app: &str) -> String {
    non_icon_re().replace_all(app.trim(), "_").into_owned()
}

/// Return canonical Wayland `app_id` (`dev.onixos.ios.<bundle>`) for an app.
pub fn default_app_id_for(app: &str) -> String {
    let raw = app.trim();
    if raw.is_empty() {
        "dev.onixos.ios.unknown".to_string()
    } else if raw.starts_with("dev.onixos.ios.") {
        raw.to_string()
    } else {
        format!("dev.onixos.ios.{raw}")
    }
}

/// Return true if `bundle_id` matches reverse-DNS bundle identifier syntax.
pub fn is_valid_bundle_id(bundle_id: &str) -> bool {
    bundle_id_re().is_match(bundle_id.trim())
}

/// Return true if `bundle_id` represents SpringBoard / lockscreen / empty focus.
pub fn is_springboard_bundle(bundle_id: Option<&str>) -> bool {
    let clean = bundle_id.unwrap_or("").trim().to_lowercase();
    SPRINGBOARD_BUNDLE_IDS.contains(&clean.as_str())
}

/// Classify the App-Only Curtain state from the active frontmost bundle ID.
pub fn classify_curtain_state(bundle_id: Option<&str>) -> CurtainState {
    let clean_bid = bundle_id.unwrap_or("").trim().to_string();
    let is_sb = is_springboard_bundle(Some(&clean_bid));
    CurtainState {
        bundle_id: clean_bid,
        is_springboard: is_sb,
        curtain_active: is_sb,
        state: if is_sb { "curtain" } else { "app" },
    }
}

/// Parse comma-separated Linux folder specs into deduplicated names.
pub fn parse_linux_dirs_str(raw: Option<&str>) -> Vec<String> {
    match raw {
        None => DEFAULT_LINUX_DIRS.iter().map(|s| (*s).to_string()).collect(),
        Some(text) => dedup_dir_parts(text.split(',')),
    }
}

/// Parse a JSON string or array of Linux folder specs into deduplicated names.
pub fn parse_linux_dirs_value(raw: Option<&Value>) -> Vec<String> {
    let default_dirs = || DEFAULT_LINUX_DIRS.iter().map(|s| (*s).to_string()).collect();
    let Some(val) = raw else {
        return default_dirs();
    };
    if let Some(s) = val.as_str() {
        return dedup_dir_parts(s.split(','));
    }
    if let Some(arr) = val.as_array() {
        let owned: Vec<String> = arr.iter().map(value_to_string_loose).collect();
        return dedup_dir_parts(owned.iter().map(String::as_str));
    }
    default_dirs()
}

fn dedup_dir_parts<'a>(parts: impl Iterator<Item = &'a str>) -> Vec<String> {
    let mut items = Vec::new();
    let mut seen = HashSet::new();
    for part in parts {
        let entry = part.trim();
        if !entry.is_empty() && seen.insert(entry.to_string()) {
            items.push(entry.to_string());
        }
    }
    items
}

fn value_to_string_loose(val: &Value) -> String {
    match val {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        other => other.to_string(),
    }
}

/// Parse `xdg-desktop-portal` `color-scheme` output into `"dark"`, `"light"`, or `None`.
pub fn parse_portal_color_scheme(output: &str) -> Option<String> {
    let text = output.trim().to_lowercase();
    if text.is_empty() {
        return None;
    }
    if text == "dark" || text == "light" {
        return Some(text);
    }
    let cap = uint32_re()
        .captures(&text)
        .or_else(|| scheme_digit_re().captures(&text))?;
    match cap.get(1)?.as_str().parse::<u32>().ok()? {
        1 => Some("dark".to_string()),
        0 | 2 => Some("light".to_string()),
        _ => None,
    }
}

/// Parse `xdg-desktop-portal` `contrast` output into `"high"`, `"normal"`, or `None`.
pub fn parse_portal_contrast(output: &str) -> Option<String> {
    let text = output.trim().to_lowercase();
    if text.is_empty() {
        return None;
    }
    if matches!(text.as_str(), "high" | "high-contrast" | "high_contrast") {
        return Some("high".to_string());
    }
    if matches!(text.as_str(), "normal" | "default" | "no-preference") {
        return Some("normal".to_string());
    }
    let cap = uint32_re()
        .captures(&text)
        .or_else(|| contrast_digit_re().captures(&text))?;
    match cap.get(1)?.as_str().parse::<u32>().ok()? {
        1 => Some("high".to_string()),
        0 => Some("normal".to_string()),
        _ => None,
    }
}

fn round4(v: f64) -> f64 {
    let r = (v * 10_000.0).round() / 10_000.0;
    if r == 0.0 { 0.0 } else { r }
}

fn json_value_as_f64(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse::<f64>().ok(),
        _ => None,
    }
}

/// Parse `xdg-desktop-portal` `accent-color` RGB triple into rounded `[r, g, b]` in `[0, 1]`.
pub fn parse_portal_accent_color(output: &str) -> Option<[f64; 3]> {
    let text = output.trim();
    if text.is_empty() {
        return None;
    }
    let (r, g, b) = if let Some(cap) = accent_tuple_re().captures(text) {
        (
            cap.get(1)?.as_str().parse::<f64>().ok()?,
            cap.get(2)?.as_str().parse::<f64>().ok()?,
            cap.get(3)?.as_str().parse::<f64>().ok()?,
        )
    } else if let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(text) {
        if arr.len() != 3 || arr.iter().any(Value::is_boolean) {
            return None;
        }
        (
            json_value_as_f64(&arr[0])?,
            json_value_as_f64(&arr[1])?,
            json_value_as_f64(&arr[2])?,
        )
    } else {
        return None;
    };
    if !(r.is_finite() && g.is_finite() && b.is_finite()) {
        return None;
    }
    if !((0.0..=1.0).contains(&r) && (0.0..=1.0).contains(&g) && (0.0..=1.0).contains(&b)) {
        return None;
    }
    Some([round4(r), round4(g), round4(b)])
}

/// POSIX shell-like tokenization matching Python's `shlex.split`.
pub fn shlex_split(input: &str) -> Option<Vec<String>> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut has_token = false;
    let mut chars = input.chars().peekable();
    let mut in_single = false;
    let mut in_double = false;

    while let Some(ch) = chars.next() {
        if in_single {
            if ch == '\'' {
                in_single = false;
            } else {
                current.push(ch);
            }
        } else if in_double {
            if ch == '"' {
                in_double = false;
            } else if ch == '\\' {
                let &next = chars.peek()?;
                if matches!(next, '"' | '\\' | '$' | '`' | '\n') {
                    chars.next();
                    current.push(next);
                } else {
                    current.push(ch);
                }
            } else {
                current.push(ch);
            }
        } else {
            match ch {
                '\'' => {
                    in_single = true;
                    has_token = true;
                }
                '"' => {
                    in_double = true;
                    has_token = true;
                }
                '\\' => {
                    current.push(chars.next()?);
                    has_token = true;
                }
                c if c.is_whitespace() => {
                    if has_token {
                        tokens.push(std::mem::take(&mut current));
                        has_token = false;
                    }
                }
                c => {
                    current.push(c);
                    has_token = true;
                }
            }
        }
    }

    if in_single || in_double {
        return None;
    }
    if has_token {
        tokens.push(current);
    }
    Some(tokens)
}

/// Construct the argv list to read an `org.freedesktop.appearance` key.
pub fn build_portal_cmd_for_key(
    portal_cmd: Option<&str>,
    gdbus_bin: &str,
    key: &str,
) -> Option<Vec<String>> {
    let Some(custom) = portal_cmd else {
        return Some(
            [
                gdbus_bin,
                "call",
                "--session",
                "--dest",
                "org.freedesktop.portal.Desktop",
                "--object-path",
                "/org/freedesktop/portal/desktop",
                "--method",
                "org.freedesktop.portal.Settings.Read",
                "org.freedesktop.appearance",
                key,
            ]
            .into_iter()
            .map(ToString::to_string)
            .collect(),
        );
    };
    let tokens = shlex_split(custom)?;
    if tokens.is_empty() {
        return None;
    }
    if key == "color-scheme" {
        return Some(tokens);
    }
    if tokens.iter().any(|t| t == "color-scheme") {
        return Some(
            tokens
                .into_iter()
                .map(|t| if t == "color-scheme" { key.to_string() } else { t })
                .collect(),
        );
    }
    None
}

/// Validate and normalize a `sync-theme` request's theme, contrast, and accent fields.
pub fn normalize_theme_request(req: &Map<String, Value>) -> Result<ThemeRequest, String> {
    let raw_theme = match req.get("theme") {
        None | Some(Value::Null) => "auto".to_string(),
        Some(Value::String(s)) if s.is_empty() => "auto".to_string(),
        Some(v) => value_to_string_loose(v),
    };
    let requested = raw_theme.trim().to_lowercase();
    if !VALID_THEMES.contains(&requested.as_str()) {
        return Err(format!(
            "invalid theme '{requested}' (expected dark|light|auto)"
        ));
    }

    let norm_contrast = match req.get("contrast") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let mut c = value_to_string_loose(v).trim().to_lowercase();
            if c == "high-contrast" || c == "high_contrast" {
                c = "high".to_string();
            }
            if !VALID_CONTRASTS.contains(&c.as_str()) {
                return Err(format!(
                    "invalid contrast '{c}' (expected normal|high|auto)"
                ));
            }
            Some(c)
        }
    };

    Ok(ThemeRequest {
        theme: requested,
        contrast: norm_contrast,
        accent_rgb: req.get("accent_rgb").filter(|v| !v.is_null()).cloned(),
    })
}

/// Compute the desired appearance transition from request, prior state, and portal data.
pub fn plan_theme_transition(
    requested_theme: &str,
    requested_contrast: Option<&str>,
    requested_accent: Option<&Value>,
    prev_theme: Option<&str>,
    prev_contrast: &str,
    prev_accent: Option<[f64; 3]>,
    portal_info: &PortalSettings,
) -> ThemeTransitionPlan {
    let desired_theme = if requested_theme == "auto" {
        match &portal_info.theme {
            Some(t) => t.clone(),
            None => {
                return ThemeTransitionPlan {
                    fallback: true,
                    changed: false,
                    theme: prev_theme.unwrap_or("light").to_string(),
                    contrast: prev_contrast.to_string(),
                    accent_rgb: prev_accent,
                    theme_changed: false,
                    contrast_changed: false,
                    contrast_should_apply: false,
                    accent_changed: false,
                    portal_available: false,
                };
            }
        }
    } else {
        requested_theme.to_string()
    };

    let (desired_contrast, contrast_should_apply) = match requested_contrast {
        Some("normal") => ("normal".to_string(), true),
        Some("high") => ("high".to_string(), true),
        _ if portal_info.contrast_available => (portal_info.contrast.clone(), true),
        _ => (prev_contrast.to_string(), false),
    };

    let desired_accent = if let Some(Value::Array(arr)) = requested_accent
        && arr.len() == 3
    {
        serde_json::to_string(arr)
            .ok()
            .and_then(|s| parse_portal_accent_color(&s))
    } else if let Some(portal_accent) = portal_info.accent_rgb {
        Some(portal_accent)
    } else {
        prev_accent
    };

    let theme_changed = prev_theme != Some(desired_theme.as_str());
    let contrast_changed = desired_contrast != prev_contrast;
    let accent_changed = desired_accent != prev_accent;

    ThemeTransitionPlan {
        fallback: false,
        changed: theme_changed || contrast_changed || accent_changed,
        theme: desired_theme,
        contrast: desired_contrast,
        accent_rgb: desired_accent,
        theme_changed,
        contrast_changed,
        contrast_should_apply,
        accent_changed,
        portal_available: portal_info.portal_available,
    }
}

fn non_empty_value_str(v: Option<&Value>) -> Option<String> {
    let val = v?;
    if val.is_null() || val == &Value::Bool(false) {
        return None;
    }
    let s = value_to_string_loose(val);
    if s.is_empty() { None } else { Some(s) }
}

fn some_non_null_value_str(v: Option<&Value>) -> Option<String> {
    v.filter(|val| !val.is_null()).map(value_to_string_loose)
}

/// Extract `(app, title, body)` from an APNs or JSONL notification dictionary.
pub fn extract_alert_fields(
    payload: &Value,
    fallback_app: &str,
) -> Option<(String, String, String)> {
    let obj = payload.as_object()?;
    let app = non_empty_value_str(obj.get("app"))
        .or_else(|| non_empty_value_str(obj.get("bundle")))
        .or_else(|| non_empty_value_str(obj.get("bundle_id")))
        .or_else(|| non_empty_value_str(obj.get("Simulator Target Bundle")))
        .unwrap_or_else(|| fallback_app.to_string());

    let mut title = non_empty_value_str(obj.get("title"));
    let mut body = some_non_null_value_str(obj.get("body"))
        .or_else(|| some_non_null_value_str(obj.get("message")));

    if let Some(aps) = obj.get("aps").and_then(Value::as_object)
        && let Some(alert) = aps.get("alert")
    {
        if let Some(alert_obj) = alert.as_object() {
            if title.is_none() {
                title = non_empty_value_str(alert_obj.get("title"))
                    .or_else(|| non_empty_value_str(alert_obj.get("subtitle")));
            }
            if body.is_none() {
                body = some_non_null_value_str(alert_obj.get("body"));
            }
        } else if let Some(alert_str) = alert.as_str() {
            if title.is_none() {
                title = Some(app.clone());
            }
            if body.is_none() {
                body = Some(alert_str.to_string());
            }
        }
    }

    let has_title = title.as_deref().is_some_and(|s| !s.is_empty());
    let has_body = body.as_deref().is_some_and(|s| !s.is_empty());
    if !has_title && !has_body {
        return None;
    }

    let final_title = title
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| app.clone());
    Some((app, final_title, body.unwrap_or_default()))
}

/// Parse a tailed notification log line (`"jsonl"` or `"openurl"`) into `(app, title, body)`.
pub fn parse_log_notification_line(kind: &str, line: &str) -> Option<(String, String, String)> {
    let clean = line.trim();
    if clean.is_empty() {
        return None;
    }
    if kind == "jsonl" {
        let obj: Value = serde_json::from_str(clean).ok()?;
        return extract_alert_fields(&obj, "onix-ios");
    }
    if !clean.contains("push") {
        return None;
    }
    let brace = clean.find('{')?;
    let obj: Value = serde_json::from_str(&clean[brace..]).ok()?;
    let map = obj.as_object()?;
    if map.get("cmd").and_then(Value::as_str) == Some("push")
        && let Some(payload) = map.get("payload")
        && payload.is_object()
    {
        let bundle = non_empty_value_str(map.get("bundle"))
            .or_else(|| {
                payload
                    .as_object()
                    .and_then(|p| non_empty_value_str(p.get("Simulator Target Bundle")))
            })
            .unwrap_or_else(|| "onix-ios".to_string());
        return extract_alert_fields(payload, &bundle);
    }
    if map.contains_key("aps") {
        return extract_alert_fields(&obj, "onix-ios");
    }
    None
}

/// Extract a validated frontmost bundle ID from an `x86sim-openurl.log` line.
pub fn parse_openurl_frontmost_line(line: &str) -> Option<String> {
    let brace = line.find('{')?;
    let obj: Value = serde_json::from_str(&line[brace..]).ok()?;
    let map = obj.as_object()?;
    if !matches!(
        map.get("cmd").and_then(Value::as_str)?,
        "launch" | "open" | "frontmost"
    ) {
        return None;
    }
    let bid = non_empty_value_str(map.get("bundle"))
        .or_else(|| non_empty_value_str(map.get("bundle_id")))?;
    let trimmed = bid.trim();
    (!trimmed.is_empty() && is_valid_bundle_id(trimmed)).then(|| trimmed.to_string())
}

/// Parse `notify-send` stdout for click-to-focus action selection and optional token.
pub fn parse_focus_action_output(out: &str) -> (bool, Option<String>) {
    let lines: Vec<&str> = out
        .lines()
        .map(str::trim)
        .filter(|ln| !ln.is_empty())
        .collect();
    let Some(&first_raw) = lines.first() else {
        return (false, None);
    };
    let first = first_raw.to_lowercase();
    if first == "focus" {
        return (true, lines.get(1).map(|s| (*s).to_string()));
    }
    if first.starts_with("focus:") {
        let token = first_raw
            .split_once(':')
            .map(|(_, rhs)| rhs.trim())
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        return (true, token);
    }
    (false, None)
}

/// Return true when `notify-send` failed because it does not support `--action`.
pub fn should_retry_notify_without_actions(err: &str) -> bool {
    let low = err.to_lowercase();
    low.contains("unknown option")
        || low.contains("unrecognized option")
        || low.contains("invalid option")
        || low.contains("--action")
}

fn basename(path_or_name: &str) -> &str {
    path_or_name.rsplit('/').next().unwrap_or("")
}

/// Return true if an outbox entry name is hidden or has a temp/partial suffix.
pub fn is_ignored_outbox_filename(filename: &str) -> bool {
    let base = basename(filename);
    if base.is_empty() || base.starts_with('.') {
        return true;
    }
    let low = base.to_lowercase();
    OUTBOX_IGNORED_SUFFIXES.iter().any(|sfx| low.ends_with(sfx))
}

/// Classify a Share Sheet outbox file into `ignored`, `url`, `webloc`, `url_text`, or `file`.
pub fn classify_outbox_entry(
    filename: &str,
    content_preview: Option<&[u8]>,
    file_size: Option<usize>,
) -> OutboxClassification {
    let base = basename(filename);
    if base.is_empty() || base.starts_with('.') {
        return OutboxClassification::ignored("hidden");
    }
    let low = base.to_lowercase();
    if OUTBOX_IGNORED_SUFFIXES.iter().any(|sfx| low.ends_with(sfx)) {
        return OutboxClassification::ignored("temp_suffix");
    }

    if low.ends_with(".url") {
        if let Some(raw_bytes) = content_preview {
            let text = String::from_utf8_lossy(raw_bytes);
            for raw_line in text.lines() {
                let line = raw_line.trim();
                if line.len() >= 4 && line[..4].eq_ignore_ascii_case("url=") {
                    let url = line[4..].trim();
                    if !url.is_empty() {
                        return OutboxClassification::entry("url", url.to_string());
                    }
                }
                if url_line_re().is_match(line) {
                    return OutboxClassification::entry("url", line.to_string());
                }
            }
        }
    } else if low.ends_with(".webloc") {
        if let Some(raw_bytes) = content_preview {
            if let Ok(plist::Value::Dictionary(dict)) = plist::from_bytes::<plist::Value>(raw_bytes)
                && let Some(plist::Value::String(url)) = dict.get("URL")
            {
                let trimmed = url.trim();
                if !trimmed.is_empty() {
                    return OutboxClassification::entry("webloc", trimmed.to_string());
                }
            }
            let text = String::from_utf8_lossy(raw_bytes);
            let slice: String = text.chars().take(16_384).collect();
            if let Some(cap) = webloc_url_re().captures(&slice)
                && let Some(m) = cap.get(1)
            {
                return OutboxClassification::entry("webloc", m.as_str().trim().to_string());
            }
        }
    } else if low.ends_with(".txt")
        && let Some(raw_bytes) = content_preview
    {
        let eff_size = file_size.unwrap_or(raw_bytes.len());
        if eff_size > 0 && eff_size <= OUTBOX_URL_TXT_MAX_BYTES {
            let text = String::from_utf8_lossy(raw_bytes);
            let trimmed = text.trim();
            if url_line_re().is_match(trimmed) {
                return OutboxClassification::entry("url_text", trimmed.to_string());
            }
        }
    }

    OutboxClassification::entry("file", filename.to_string())
}

/// Decide whether `acquire` reuses the primary device, claims an idle pooled slot, or clones.
pub fn compute_pool_allocation(
    primary_device: &str,
    primary_device_dir: &str,
    pool_slots: &BTreeMap<String, PoolSlot>,
    app: &str,
    isolated: bool,
) -> PoolAllocationPlan {
    let clean_app = {
        let t = app.trim();
        (!t.is_empty()).then(|| t.to_string())
    };
    if !isolated {
        return PoolAllocationPlan {
            action: PoolAllocationAction::ReusePrimary,
            device: primary_device.to_string(),
            device_dir: Some(primary_device_dir.to_string()),
            isolated: false,
            pooled: false,
            reused: true,
            preset: None,
            app: clean_app,
        };
    }
    for (slot_dev, info) in pool_slots {
        if info.pooled && info.state == "idle" {
            return PoolAllocationPlan {
                action: PoolAllocationAction::ReusePooled,
                device: slot_dev.clone(),
                device_dir: Some(info.device_dir.clone()),
                isolated: true,
                pooled: true,
                reused: true,
                preset: Some(info.preset.clone()),
                app: clean_app,
            };
        }
    }
    let slug = sanitize_app_slug(clean_app.as_deref().unwrap_or("app"));
    PoolAllocationPlan {
        action: PoolAllocationAction::CloneIsolated,
        device: format!("app-{slug}"),
        device_dir: None,
        isolated: true,
        pooled: false,
        reused: false,
        preset: Some("minimal".to_string()),
        app: clean_app,
    }
}

/// Validate GPS latitude/longitude inputs and return `(lat, lon, "lat,lon")` or an error.
pub fn validate_location_coords(
    raw_lat: Option<&Value>,
    raw_lon: Option<&Value>,
) -> Result<(f64, f64, String), String> {
    let (Some(lat_val), Some(lon_val)) = (raw_lat, raw_lon) else {
        return Err("location requires numeric 'lat' and 'lon' (or 'clear': true)".to_string());
    };
    if lat_val.is_null() || lon_val.is_null() || lat_val.is_boolean() || lon_val.is_boolean() {
        return Err("location requires numeric 'lat' and 'lon' (or 'clear': true)".to_string());
    }
    let lat = json_value_as_f64(lat_val)
        .ok_or_else(|| format!("invalid location coordinates lat={lat_val}, lon={lon_val}"))?;
    let lon = json_value_as_f64(lon_val)
        .ok_or_else(|| format!("invalid location coordinates lat={lat_val}, lon={lon_val}"))?;
    validate_location_coords_f64(lat, lon)
}

/// Validate raw `f64` latitude/longitude inputs.
pub fn validate_location_coords_f64(lat: f64, lon: f64) -> Result<(f64, f64, String), String> {
    if !(lat.is_finite()
        && lon.is_finite()
        && (-90.0..=90.0).contains(&lat)
        && (-180.0..=180.0).contains(&lon))
    {
        return Err(format!("coordinates out of range: lat={lat}, lon={lon}"));
    }
    Ok((lat, lon, format!("{lat},{lon}")))
}

/// Validate simulated APNs push arguments and build the JSON payload object.
pub fn validate_push_payload(
    app: Option<&str>,
    title: Option<&str>,
    body: Option<&str>,
    badge: Option<&Value>,
) -> Result<Value, String> {
    let clean_app = app.unwrap_or("").trim();
    let clean_title = title.unwrap_or("").trim();
    let clean_body = body.unwrap_or("");
    if clean_app.is_empty() {
        return Err("push requires non-empty 'app' bundle identifier".to_string());
    }
    if clean_title.is_empty() && clean_body.is_empty() {
        return Err("push requires non-empty 'title' or 'body'".to_string());
    }

    let mut alert = Map::new();
    if !clean_title.is_empty() {
        alert.insert("title".to_string(), json!(clean_title));
    }
    if !clean_body.is_empty() {
        alert.insert("body".to_string(), json!(clean_body));
    }
    let mut aps = Map::new();
    aps.insert("alert".to_string(), Value::Object(alert));

    if let Some(badge_val) = badge
        && !badge_val.is_null()
    {
        if badge_val.is_boolean() {
            return Err(format!("invalid push badge: {badge_val}"));
        }
        let parsed = match badge_val {
            Value::Number(n) => n.as_i64(),
            Value::String(s) => s.trim().parse::<i64>().ok(),
            _ => None,
        };
        let Some(b) = parsed else {
            return Err(format!("invalid push badge: {badge_val}"));
        };
        aps.insert("badge".to_string(), json!(b));
    }

    Ok(json!({
        "Simulator Target Bundle": clean_app,
        "aps": Value::Object(aps),
    }))
}

/// Validate a Face ID biometric action and return `(action, simhid_cmd)`.
pub fn validate_biometric_action(action: Option<&str>) -> Result<(String, String), String> {
    let clean = action.unwrap_or("").trim().to_lowercase();
    if !VALID_BIOMETRIC_ACTIONS.contains(&clean.as_str()) {
        return Err(format!(
            "invalid biometric action '{clean}' (expected match|nomatch|enroll|unenroll)"
        ));
    }
    Ok((clean.clone(), format!("biometric {clean} face")))
}

/// Resolve a media key action into its USB Consumer Page 0x0c / volume HID sequence.
pub fn resolve_media_hid_commands(action: Option<&str>) -> Result<(String, Vec<String>), String> {
    let clean = action.unwrap_or("").trim().to_lowercase();
    let Some(commands) = media_hid_commands(&clean) else {
        let valid = MEDIA_HID_ACTIONS.join("|");
        return Err(format!("invalid media action '{clean}' (expected {valid})"));
    };
    Ok((clean, commands.iter().map(|s| (*s).to_string()).collect()))
}

/// Classify a `var/device-a64-*` directory name into `("profile" | "pool", slug)`.
pub fn classify_device_dir_entry(entry_name: &str) -> Option<(&'static str, String)> {
    if entry_name.starts_with("device-a64-profile-") {
        Some((
            "profile",
            entry_name.trim_start_matches("device-a64-").to_string(),
        ))
    } else if entry_name.starts_with("device-a64-pool-")
        || entry_name.starts_with("device-a64-app-")
    {
        Some((
            "pool",
            entry_name.trim_start_matches("device-a64-").to_string(),
        ))
    } else {
        None
    }
}

/// Return at most the last `max_len` items of a slice.
pub fn trim_bounded_tail<T: Clone>(items: &[T], max_len: usize) -> Vec<T> {
    if max_len == 0 {
        Vec::new()
    } else if items.len() <= max_len {
        items.to_vec()
    } else {
        items[items.len() - max_len..].to_vec()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_constants_and_presets() {
        assert_eq!(VALID_PRESETS, &["full", "lean", "minimal"]);
        assert_eq!(preset_features("minimal").unwrap()["features"]["maps"], json!(false));
        assert!(preset_features("full").is_some() && preset_features("lean").is_some());
        assert_eq!(MEDIA_HID_ACTIONS, &["play-pause", "next", "prev", "volup", "voldown", "mute"]);
        for a in MEDIA_HID_ACTIONS {
            assert!(media_hid_commands(a).is_some());
        }
        assert!(OUTBOX_IGNORED_SUFFIXES.contains(&".part") && OUTBOX_IGNORED_SUFFIXES.contains(&".tmp"));
        assert!(SPRINGBOARD_BUNDLE_IDS.contains(&"com.apple.springboard"));
    }

    #[test]
    fn test_normalizers_and_sanitizers() {
        assert_eq!(normalize_dev_slug("device-a64-onix-ipad"), "onix-ipad");
        assert_eq!(normalize_dev_slug("  custom-dev  "), "custom-dev");
        assert_eq!(normalize_dev_slug(""), DEFAULT_DEVICE);
        assert_eq!(normalize_dev_slug("../escape"), DEFAULT_DEVICE);
        assert_eq!(normalize_dev_slug("foo/bar"), DEFAULT_DEVICE);
        assert_eq!(normalize_dev_slug(".."), DEFAULT_DEVICE);
        assert_eq!(normalize_dev_slug("."), DEFAULT_DEVICE);
        assert_eq!(sanitize_app_slug("com.example.Notes"), "com-example-notes");
        assert_eq!(sanitize_app_slug("!!!"), "isolated");
        assert_eq!(sanitize_app_slug(&"a".repeat(80)).len(), 48);
        assert_eq!(sanitize_icon_id("com.example/My App"), "com.example_My_App");
        assert_eq!(default_app_id_for("com.apple.Notes"), "dev.onixos.ios.com.apple.Notes");
        assert_eq!(default_app_id_for("dev.onixos.ios.foo"), "dev.onixos.ios.foo");
        assert_eq!(default_app_id_for(""), "dev.onixos.ios.unknown");
        assert_eq!(parse_ring_idle_ms(Some("250")), 250);
        assert_eq!(parse_ring_idle_ms(Some("-5")), 0);
        assert_eq!(parse_ring_idle_ms(Some("not-a-number")), DEFAULT_RING_IDLE_MS);
        assert_eq!(
            parse_linux_dirs_str(Some("Downloads, Documents, Downloads, Pictures")),
            vec!["Downloads", "Documents", "Pictures"]
        );
        assert_eq!(parse_linux_dirs_str(None), vec!["Downloads", "Documents", "Pictures"]);
        assert_eq!(parse_linux_dirs_value(None), vec!["Downloads", "Documents", "Pictures"]);
    }

    #[test]
    fn test_portal_parsers_and_theme_planner() {
        assert_eq!(parse_portal_color_scheme("(<<uint32 1>>,)").as_deref(), Some("dark"));
        assert_eq!(parse_portal_color_scheme("(<<uint32 2>>,)").as_deref(), Some("light"));
        assert_eq!(parse_portal_color_scheme("(<<uint32 0>>,)").as_deref(), Some("light"));
        assert_eq!(parse_portal_color_scheme("dark").as_deref(), Some("dark"));
        assert_eq!(parse_portal_color_scheme("garbage"), None);
        assert_eq!(parse_portal_contrast("(<<uint32 1>>,)").as_deref(), Some("high"));
        assert_eq!(parse_portal_contrast("(<<uint32 0>>,)").as_deref(), Some("normal"));
        assert_eq!(parse_portal_contrast("high-contrast").as_deref(), Some("high"));
        assert_eq!(parse_portal_contrast(""), None);
        assert_eq!(parse_portal_accent_color("(<<(0.2, 0.5, 0.9)>>,)"), Some([0.2, 0.5, 0.9]));
        assert_eq!(parse_portal_accent_color("[0.12345, 0.5, 1.0]"), Some([0.1235, 0.5, 1.0]));
        assert_eq!(parse_portal_accent_color("(1.5, 0.2, 0.3)"), None);
        assert_eq!(parse_portal_accent_color("[true, 0.2, 0.3]"), None);
        assert_eq!(
            build_portal_cmd_for_key(None, "gdbus", "contrast").unwrap().last().map(String::as_str),
            Some("contrast")
        );
        assert_eq!(
            build_portal_cmd_for_key(Some("my-portal color-scheme"), "gdbus", "contrast"),
            Some(vec!["my-portal".to_string(), "contrast".to_string()])
        );
        assert_eq!(build_portal_cmd_for_key(Some("my-portal-only"), "gdbus", "contrast"), None);

        let norm_ok = normalize_theme_request(json!({"theme": "auto", "contrast": "high-contrast"}).as_object().unwrap()).unwrap();
        assert_eq!((norm_ok.theme.as_str(), norm_ok.contrast.as_deref(), norm_ok.accent_rgb), ("auto", Some("high"), None));
        assert!(normalize_theme_request(json!({"theme": "neon"}).as_object().unwrap()).is_err());
        assert!(normalize_theme_request(json!({"theme": "dark", "contrast": "ultra"}).as_object().unwrap()).is_err());

        let plan_fb = plan_theme_transition("auto", None, None, None, "normal", None, &PortalSettings::default());
        assert!(plan_fb.fallback && plan_fb.theme == "light" && !plan_fb.changed);

        let portal_ok = PortalSettings {
            theme: Some("dark".to_string()),
            theme_raw: "(<<uint32 1>>,)".to_string(),
            contrast: "high".to_string(),
            contrast_available: true,
            accent_rgb: Some([0.2, 0.5, 0.9]),
            portal_available: true,
        };
        let plan_chg = plan_theme_transition("auto", None, None, Some("light"), "normal", None, &portal_ok);
        assert!(!plan_chg.fallback && plan_chg.changed && plan_chg.theme == "dark");
        assert_eq!(plan_chg.contrast, "high");
        assert_eq!(plan_chg.accent_rgb, Some([0.2, 0.5, 0.9]));
    }

    #[test]
    fn test_alerts_notifications_frontmost_and_curtain() {
        assert_eq!(
            extract_alert_fields(&json!({"app": "com.example.App", "title": "Hi", "body": "Body"}), "onix-ios"),
            Some(("com.example.App".to_string(), "Hi".to_string(), "Body".to_string()))
        );
        assert_eq!(
            extract_alert_fields(&json!({"Simulator Target Bundle": "com.apple.Mail", "aps": {"alert": {"title": "New", "body": "Msg"}}}), "onix-ios"),
            Some(("com.apple.Mail".to_string(), "New".to_string(), "Msg".to_string()))
        );
        assert_eq!(
            extract_alert_fields(&json!({"aps": {"alert": "Plain alert"}}), "com.test.App"),
            Some(("com.test.App".to_string(), "com.test.App".to_string(), "Plain alert".to_string()))
        );
        assert_eq!(extract_alert_fields(&json!({"app": "com.test.App"}), "onix-ios"), None);
        assert_eq!(
            parse_log_notification_line("openurl", r#"req 1 {"cmd":"push","bundle":"com.apple.Preferences","payload":{"aps":{"alert":{"title":"T","body":"B"}}}}"#),
            Some(("com.apple.Preferences".to_string(), "T".to_string(), "B".to_string()))
        );
        assert_eq!(
            parse_openurl_frontmost_line(r#"evt {"cmd":"launch","bundle":"com.apple.mobilenotes"}"#).as_deref(),
            Some("com.apple.mobilenotes")
        );
        assert_eq!(parse_openurl_frontmost_line(r#"evt {"cmd":"launch","bundle":"not-a-bundle"}"#), None);
        assert_eq!(parse_focus_action_output("focus\ntok-123\n"), (true, Some("tok-123".to_string())));
        assert_eq!(parse_focus_action_output("focus:tok-456"), (true, Some("tok-456".to_string())));
        assert_eq!(parse_focus_action_output("dismiss"), (false, None));
        assert!(should_retry_notify_without_actions("notify-send: unrecognized option '--action'"));
        assert!(!should_retry_notify_without_actions("dbus timeout"));

        let sb = classify_curtain_state(Some("com.apple.springboard"));
        assert!(sb.is_springboard && sb.curtain_active && sb.state == "curtain");
        let empty = classify_curtain_state(Some(""));
        assert!(empty.is_springboard && empty.curtain_active);
        let app = classify_curtain_state(Some("com.apple.mobilenotes"));
        assert!(!app.is_springboard && !app.curtain_active && app.state == "app");
    }

    #[test]
    fn test_outbox_classification() {
        assert!(classify_outbox_entry("download.part", Some(b"https://example.com"), None).ignored);
        assert!(classify_outbox_entry("scratch.tmp", Some(b"hello"), None).ignored);
        assert!(classify_outbox_entry(".hidden", Some(b"hello"), None).ignored);
        assert_eq!(
            classify_outbox_entry("bookmark.url", Some(b"[InternetShortcut]\nURL=https://nixos.org\n"), None),
            OutboxClassification::entry("url", "https://nixos.org".to_string())
        );

        let mut dict = plist::Dictionary::new();
        dict.insert("URL".to_string(), plist::Value::String("https://onix.computer".to_string()));
        let mut webloc_bytes = Vec::new();
        plist::Value::Dictionary(dict).to_writer_xml(&mut webloc_bytes).unwrap();
        assert_eq!(
            classify_outbox_entry("site.webloc", Some(&webloc_bytes), None),
            OutboxClassification::entry("webloc", "https://onix.computer".to_string())
        );
        assert_eq!(
            classify_outbox_entry("fallback.webloc", Some(b"<plist><string>https://example.org/a</string></plist>"), None),
            OutboxClassification::entry("webloc", "https://example.org/a".to_string())
        );
        assert_eq!(
            classify_outbox_entry("link.txt", Some(b"https://example.com/path\n"), None),
            OutboxClassification::entry("url_text", "https://example.com/path".to_string())
        );
        assert_eq!(classify_outbox_entry("link.txt", Some(b"https://example.com/path"), Some(5000)).kind, "file");
        assert_eq!(classify_outbox_entry("notes.txt", Some(b"hello world\nsecond line"), None).kind, "file");
        assert_eq!(
            classify_outbox_entry("/tmp/photo.png", Some(b"\x89PNG"), None),
            OutboxClassification::entry("file", "/tmp/photo.png".to_string())
        );
    }

    #[test]
    fn test_pool_allocation() {
        let mut pool_slots = BTreeMap::new();
        for (dev, dir, state) in [("pool-onix-ipad-1", "/d/p1", "in_use"), ("pool-onix-ipad-2", "/d/p2", "idle")] {
            pool_slots.insert(
                dev.to_string(),
                PoolSlot {
                    device: dev.to_string(),
                    device_dir: dir.to_string(),
                    state: state.to_string(),
                    pooled: true,
                    isolated: true,
                    app: None,
                    preset: "minimal".to_string(),
                    reflinked: true,
                    acquired_at: None,
                    released_at: None,
                },
            );
        }
        let primary = compute_pool_allocation("onix-ipad", "/d/primary", &pool_slots, "com.apple.Notes", false);
        assert_eq!((primary.action, primary.device.as_str()), (PoolAllocationAction::ReusePrimary, "onix-ipad"));
        let pooled = compute_pool_allocation("onix-ipad", "/d/primary", &pool_slots, "com.apple.Notes", true);
        assert_eq!((pooled.action, pooled.device.as_str()), (PoolAllocationAction::ReusePooled, "pool-onix-ipad-2"));
        let clone = compute_pool_allocation("onix-ipad", "/d/primary", &BTreeMap::new(), "com.example.Notes", true);
        assert_eq!((clone.action, clone.device.as_str()), (PoolAllocationAction::CloneIsolated, "app-com-example-notes"));
    }

    #[test]
    fn test_location_push_biometric_media_proc_and_device_dir() {
        let coords = validate_location_coords(Some(&json!(37.7749)), Some(&json!(-122.4194))).unwrap();
        assert_eq!(coords, (37.7749, -122.4194, "37.7749,-122.4194".to_string()));
        assert!(validate_location_coords(Some(&json!(91.0)), Some(&json!(0.0))).is_err());
        assert!(validate_location_coords(Some(&json!(0.0)), Some(&json!(181.0))).is_err());
        assert!(validate_location_coords_f64(f64::NAN, 0.0).is_err());
        assert!(validate_location_coords(Some(&json!(true)), Some(&json!(0.0))).is_err());
        assert!(validate_location_coords(Some(&json!("abc")), Some(&json!(0.0))).is_err());

        let push_p = validate_push_payload(Some("com.apple.Notes"), Some("Title"), Some("Body"), Some(&json!(3))).unwrap();
        assert_eq!(push_p, json!({"Simulator Target Bundle": "com.apple.Notes", "aps": {"alert": {"title": "Title", "body": "Body"}, "badge": 3}}));
        assert!(validate_push_payload(Some(""), Some("T"), Some("B"), None).is_err());
        assert!(validate_push_payload(Some("com.apple.Notes"), Some(""), Some(""), None).is_err());
        assert!(validate_push_payload(Some("com.apple.Notes"), Some("T"), Some(""), Some(&json!("nope"))).is_err());
        assert!(validate_push_payload(Some("com.apple.Notes"), Some("T"), Some(""), Some(&json!(true))).is_err());

        assert_eq!(validate_biometric_action(Some("match")), Ok(("match".to_string(), "biometric match face".to_string())));
        assert!(validate_biometric_action(Some("invalid")).is_err());
        assert_eq!(resolve_media_hid_commands(Some("play-pause")).unwrap().1, vec!["key down 205 12", "key up 205 12"]);
        assert!(resolve_media_hid_commands(Some("bogus")).is_err());
        assert!(parse_proc_stat_is_zombie("1234 (foo bar) Z 1 2 3"));
        assert!(!parse_proc_stat_is_zombie("1234 (foo bar) S 1 2 3"));
        assert_eq!(classify_device_dir_entry("device-a64-profile-work"), Some(("profile", "profile-work".to_string())));
        assert_eq!(classify_device_dir_entry("device-a64-pool-ipad-1"), Some(("pool", "pool-ipad-1".to_string())));
        assert_eq!(classify_device_dir_entry("device-a64-onix-ipad"), None);
        assert_eq!(trim_bounded_tail(&[1, 2, 3, 4], 2), vec![3, 4]);
    }
}
