// SPDX-License-Identifier: Apache-2.0

//! Pure-core protocol constants, presets, geometry reflow math, validation,
//! and display state data structures for `onix-ios-display-ctl`.

use std::sync::OnceLock;

use regex::Regex;
use serde::Serialize;
use serde_json::{Map, Value, json};

pub const VERSION: &str = "0.3.0";
pub const PROTOCOL_VERSION: &str = "onix-simfb-ctrl-v1";
pub const MAX_DISPLAYS: u32 = 8;
pub const MIN_DIM: u32 = 16;
pub const MAX_DIM: u32 = 16_384;
pub const MIN_SCALE: f64 = 0.5;
pub const MAX_SCALE: f64 = 4.0;

// Zero-letterbox UIKit reflow bounds and size-class breakpoints
pub const REFLOW_MIN_DIM: u32 = 320;
pub const REFLOW_MAX_DIM: u32 = 7_680;
pub const UIKIT_REGULAR_WIDTH_PT: f64 = 675.0;
pub const UIKIT_REGULAR_HEIGHT_PT: f64 = 500.0;

#[derive(Debug, Clone, Copy)]
pub struct ReflowPresetSpec {
    pub name: &'static str,
    pub logical_width: f64,
    pub logical_height: f64,
    pub scale: f64,
    pub spec: &'static str,
    pub description: &'static str,
}

pub const REFLOW_PRESETS: &[ReflowPresetSpec] = &[
    ReflowPresetSpec {
        name: "compact-tile",
        logical_width: 430.0,
        logical_height: 932.0,
        scale: 3.0,
        spec: "430x932@3",
        description: "Compact phone column tile (iPhone Pro Max logical geometry)",
    },
    ReflowPresetSpec {
        name: "half-split",
        logical_width: 960.0,
        logical_height: 1040.0,
        scale: 2.0,
        spec: "960x1040@2",
        description: "Half-screen tiling split triggering UIKit regular horizontal layout",
    },
    ReflowPresetSpec {
        name: "ipad-regular",
        logical_width: 1194.0,
        logical_height: 834.0,
        scale: 2.0,
        spec: "1194x834@2",
        description: "Standard 11-inch iPad landscape regular workspace",
    },
    ReflowPresetSpec {
        name: "ultrawide-stage",
        logical_width: 2560.0,
        logical_height: 1080.0,
        scale: 2.0,
        spec: "2560x1080@2",
        description: "Ultrawide iPadOS Stage Manager external display canvas",
    },
    ReflowPresetSpec {
        name: "4k-external",
        logical_width: 3840.0,
        logical_height: 2160.0,
        scale: 2.0,
        spec: "3840x2160@2",
        description: "4K UHD Stage Manager external display output",
    },
];

#[must_use]
pub fn find_preset(name: &str) -> Option<&'static ReflowPresetSpec> {
    REFLOW_PRESETS.iter().find(|p| p.name == name)
}

#[must_use]
pub fn preset_names_csv() -> String {
    REFLOW_PRESETS
        .iter()
        .map(|p| p.name)
        .collect::<Vec<_>>()
        .join(", ")
}

#[must_use]
pub fn orientation_for_dims(width: u32, height: u32) -> Option<&'static str> {
    if width > height {
        Some("landscapeLeft")
    } else if height > width {
        Some("portrait")
    } else {
        None
    }
}

#[must_use]
pub fn derive_ring_path(base_ring: &str, display_id: u32) -> String {
    if display_id == 0 {
        return base_ring.to_string();
    }
    if let Some(stem) = base_ring.strip_suffix(".ring")
        && !stem.is_empty()
    {
        return format!("{stem}-{display_id}.ring");
    }
    format!("{base_ring}-{display_id}")
}

/// Round using IEEE 754 round-half-to-even (matches Python's `round()`).
#[must_use]
pub fn round_ties_even_i64(val: f64) -> i64 {
    val.round_ties_even() as i64
}

#[must_use]
pub fn round_decimals(val: f64, decimals: u32) -> f64 {
    let factor = 10_f64.powi(decimals as i32);
    (val * factor).round_ties_even() / factor
}

#[must_use]
pub fn json_logical_dim(val: f64) -> Value {
    let rounded = val.round_ties_even();
    if (val - rounded).abs() < 1e-6 {
        json!(rounded as i64)
    } else {
        json!(round_decimals(val, 3))
    }
}

pub fn validate_dim_f64(fv: f64, name: &str) -> Result<u32, String> {
    if !fv.is_finite() {
        return Err(format!("{name} must be finite"));
    }
    let iv = round_ties_even_i64(fv);
    if iv < i64::from(MIN_DIM) || iv > i64::from(MAX_DIM) {
        return Err(format!(
            "{name} must be in [{MIN_DIM}, {MAX_DIM}] (got {iv})"
        ));
    }
    Ok(iv as u32)
}

pub fn validate_dim_value(val: Option<&Value>, name: &str) -> Result<u32, String> {
    let Some(v) = val else {
        return Err(format!("{name} must be an integer"));
    };
    let Some(fv) = v.as_f64() else {
        return Err(format!("{name} must be an integer"));
    };
    validate_dim_f64(fv, name)
}

pub fn validate_scale_f64(fv: f64) -> Result<f64, String> {
    if !fv.is_finite() || !(MIN_SCALE..=MAX_SCALE).contains(&fv) {
        return Err(format!(
            "scale must be in [{MIN_SCALE}, {MAX_SCALE}] (got {fv})"
        ));
    }
    Ok(fv)
}

pub fn validate_scale_value(val: Option<&Value>) -> Result<f64, String> {
    let Some(v) = val else {
        return Err("scale must be a number".to_string());
    };
    let Some(fv) = v.as_f64() else {
        return Err("scale must be a number".to_string());
    };
    validate_scale_f64(fv)
}

pub fn validate_display_id_i64(val: i64, allow_zero: bool) -> Result<u32, String> {
    let lo: i64 = if allow_zero { 0 } else { 1 };
    let hi = i64::from(MAX_DISPLAYS) - 1;
    if val < lo || val > hi {
        return Err(format!("display_id must be in [{lo}, {hi}] (got {val})"));
    }
    Ok(val as u32)
}

pub fn validate_display_id_value(val: &Value, allow_zero: bool) -> Result<u32, String> {
    let Some(iv) = val.as_i64() else {
        return Err("display_id must be an integer".to_string());
    };
    validate_display_id_i64(iv, allow_zero)
}

pub fn parse_logical_size(spec: &str) -> Result<(f64, f64), String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"^\s*([0-9]+(?:\.[0-9]+)?)\s*[xX]\s*([0-9]+(?:\.[0-9]+)?)\s*$")
            .expect("valid logical size regex")
    });
    let Some(caps) = re.captures(spec) else {
        return Err(format!(
            "invalid logical_size '{spec}' (expected WxH, e.g. 960x1040)"
        ));
    };
    let lw: f64 = caps[1]
        .parse()
        .map_err(|_| format!("invalid logical_size '{spec}' (expected WxH, e.g. 960x1040)"))?;
    let lh: f64 = caps[2]
        .parse()
        .map_err(|_| format!("invalid logical_size '{spec}' (expected WxH, e.g. 960x1040)"))?;
    if !lw.is_finite() || !lh.is_finite() || lw <= 0.0 || lh <= 0.0 {
        return Err(format!(
            "logical_size dimensions must be positive (got '{spec}')"
        ));
    }
    Ok((lw, lh))
}

/// Round a scaled pixel dimension (round-half-to-even), clamp to `[lo, hi]`,
/// and snap to an even integer.
pub fn align_even_clamped(val: f64, lo: u32, hi: u32) -> Result<u32, String> {
    if !val.is_finite() {
        return Err(format!("dimension must be finite (got {val})"));
    }
    let mut iv = round_ties_even_i64(val).clamp(i64::from(lo), i64::from(hi)) as u32;
    if !iv.is_multiple_of(2) {
        iv = if iv < hi { iv + 1 } else { iv - 1 };
    }
    Ok(iv)
}

/// Map a fractional Wayland scale to the nearest integer UIKit backing scale (1, 2, or 3).
pub fn uikit_backing_scale(scale: f64) -> Result<u32, String> {
    let fv = validate_scale_f64(scale)?;
    let mapped = (fv + 0.5).floor() as i64;
    Ok(mapped.clamp(1, 3) as u32)
}

#[derive(Debug, Clone)]
pub struct ReflowGeometry {
    pub logical_width: Value,
    pub logical_height: Value,
    pub physical_width: u32,
    pub physical_height: u32,
    pub requested_scale: f64,
    pub uikit_scale: u32,
    pub horizontal_size_class: &'static str,
    pub vertical_size_class: &'static str,
    pub uikit_idiom: &'static str,
    pub orientation: Option<&'static str>,
    pub aspect_ratio: f64,
    pub even_aligned: bool,
    pub clamped: bool,
}

impl ReflowGeometry {
    #[must_use]
    pub fn to_json(&self) -> Value {
        json!({
            "logical_width": self.logical_width,
            "logical_height": self.logical_height,
            "physical_width": self.physical_width,
            "physical_height": self.physical_height,
            "requested_scale": self.requested_scale,
            "uikit_scale": self.uikit_scale,
            "horizontal_size_class": self.horizontal_size_class,
            "vertical_size_class": self.vertical_size_class,
            "uikit_idiom": self.uikit_idiom,
            "orientation": self.orientation,
            "aspect_ratio": self.aspect_ratio,
            "even_aligned": self.even_aligned,
            "clamped": self.clamped,
            "zero_letterbox": true,
            "letterbox_pixels": {
                "horizontal": 0,
                "vertical": 0,
            },
        })
    }
}

pub fn compute_reflow_geometry(
    logical_w: f64,
    logical_h: f64,
    scale: f64,
) -> Result<ReflowGeometry, String> {
    if !logical_w.is_finite() || !logical_h.is_finite() || logical_w <= 0.0 || logical_h <= 0.0 {
        return Err(format!(
            "logical dimensions must be positive finite numbers (got {logical_w}x{logical_h})"
        ));
    }
    let req_scale = validate_scale_f64(scale)?;
    let backing_scale = uikit_backing_scale(req_scale)?;
    let phys_w = align_even_clamped(logical_w * req_scale, REFLOW_MIN_DIM, REFLOW_MAX_DIM)?;
    let phys_h = align_even_clamped(logical_h * req_scale, REFLOW_MIN_DIM, REFLOW_MAX_DIM)?;

    let horiz_class = if logical_w >= UIKIT_REGULAR_WIDTH_PT {
        "regular"
    } else {
        "compact"
    };
    let vert_class = if logical_h >= UIKIT_REGULAR_HEIGHT_PT {
        "regular"
    } else {
        "compact"
    };
    let uikit_idiom = if logical_w >= 1400.0 && horiz_class == "regular" {
        "stage-manager"
    } else if horiz_class == "regular" {
        "ipad-regular"
    } else {
        "compact-phone"
    };

    let raw_w = round_ties_even_i64(logical_w * req_scale);
    let raw_h = round_ties_even_i64(logical_h * req_scale);
    let clamped = raw_w < i64::from(REFLOW_MIN_DIM)
        || raw_w > i64::from(REFLOW_MAX_DIM)
        || raw_h < i64::from(REFLOW_MIN_DIM)
        || raw_h > i64::from(REFLOW_MAX_DIM);

    Ok(ReflowGeometry {
        logical_width: json_logical_dim(logical_w),
        logical_height: json_logical_dim(logical_h),
        physical_width: phys_w,
        physical_height: phys_h,
        requested_scale: round_decimals(req_scale, 4),
        uikit_scale: backing_scale,
        horizontal_size_class: horiz_class,
        vertical_size_class: vert_class,
        uikit_idiom,
        orientation: orientation_for_dims(phys_w, phys_h),
        aspect_ratio: round_decimals(f64::from(phys_w) / f64::from(phys_h), 4),
        even_aligned: phys_w.is_multiple_of(2) && phys_h.is_multiple_of(2),
        clamped,
    })
}

#[must_use]
pub fn preset_entries_json() -> Vec<Value> {
    let mut entries = Vec::with_capacity(REFLOW_PRESETS.len());
    for cfg in REFLOW_PRESETS {
        let geom = compute_reflow_geometry(cfg.logical_width, cfg.logical_height, cfg.scale)
            .expect("built-in reflow preset is always valid");
        let mut obj = Map::new();
        obj.insert("name".to_string(), json!(cfg.name));
        obj.insert("spec".to_string(), json!(cfg.spec));
        obj.insert("description".to_string(), json!(cfg.description));
        if let Value::Object(geom_map) = geom.to_json() {
            for (k, v) in geom_map {
                obj.insert(k, v);
            }
        }
        entries.push(Value::Object(obj));
    }
    entries
}

#[derive(Debug, Clone)]
pub struct DisplayEntry {
    pub display_id: u32,
    pub sfb_id: u32,
    pub display_type: u32,
    pub width: u32,
    pub height: u32,
    pub scale: f64,
    pub generation: u64,
    pub uid: String,
    pub name: String,
    pub ring_path: String,
    pub orientation: Option<&'static str>,
    pub logical_width: Option<Value>,
    pub logical_height: Option<Value>,
    pub requested_scale: Option<f64>,
    pub uikit_scale: Option<u32>,
    pub size_classes: Option<(&'static str, &'static str)>,
    pub zero_letterbox: bool,
    pub preset: Option<String>,
}

impl DisplayEntry {
    #[must_use]
    pub fn primary(width: u32, height: u32, scale: f64, ring_path: String) -> Self {
        Self {
            display_id: 0,
            sfb_id: 1,
            display_type: 0,
            width,
            height,
            scale,
            generation: 1,
            uid: "x86Sim-main-display".to_string(),
            name: "LCD".to_string(),
            ring_path,
            orientation: orientation_for_dims(width, height),
            logical_width: None,
            logical_height: None,
            requested_scale: None,
            uikit_scale: None,
            size_classes: None,
            zero_letterbox: false,
            preset: None,
        }
    }

    #[must_use]
    pub fn external(display_id: u32, width: u32, height: u32, scale: f64, ring_path: String) -> Self {
        Self {
            display_id,
            sfb_id: display_id + 1,
            display_type: 1,
            width,
            height,
            scale,
            generation: 1,
            uid: format!("x86Sim-ext-display-{display_id}"),
            name: format!("External-{display_id}"),
            ring_path,
            orientation: orientation_for_dims(width, height),
            logical_width: None,
            logical_height: None,
            requested_scale: None,
            uikit_scale: None,
            size_classes: None,
            zero_letterbox: false,
            preset: None,
        }
    }

    #[must_use]
    pub fn to_json(&self, synthetic_ring: Option<Value>) -> Value {
        let mut obj = Map::new();
        obj.insert("display_id".to_string(), json!(self.display_id));
        obj.insert("sfb_id".to_string(), json!(self.sfb_id));
        obj.insert("type".to_string(), json!(self.display_type));
        obj.insert("width".to_string(), json!(self.width));
        obj.insert("height".to_string(), json!(self.height));
        obj.insert("scale".to_string(), json!(self.scale));
        obj.insert("generation".to_string(), json!(self.generation));
        obj.insert("uid".to_string(), json!(self.uid));
        obj.insert("name".to_string(), json!(self.name));
        obj.insert("ring_path".to_string(), json!(self.ring_path));
        obj.insert("orientation".to_string(), json!(self.orientation));
        if let Some(ref lw) = self.logical_width {
            obj.insert("logical_width".to_string(), lw.clone());
        }
        if let Some(ref lh) = self.logical_height {
            obj.insert("logical_height".to_string(), lh.clone());
        }
        if let Some(rs) = self.requested_scale {
            obj.insert("requested_scale".to_string(), json!(rs));
        }
        if let Some(us) = self.uikit_scale {
            obj.insert("uikit_scale".to_string(), json!(us));
        }
        if let Some((hcls, vcls)) = self.size_classes {
            obj.insert(
                "size_classes".to_string(),
                json!({ "horizontal": hcls, "vertical": vcls }),
            );
        }
        if self.zero_letterbox {
            obj.insert("zero_letterbox".to_string(), json!(true));
        }
        if let Some(ref preset) = self.preset {
            obj.insert("preset".to_string(), json!(preset));
        }
        if let Some(ring_stat) = synthetic_ring {
            obj.insert("synthetic_ring".to_string(), ring_stat);
        }
        Value::Object(obj)
    }
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct DaemonStats {
    pub total_requests: u64,
    pub resize_count: u64,
    pub reflow_count: u64,
    pub add_count: u64,
    pub remove_count: u64,
    pub proxy_forwards: u64,
    pub fallback_applies: u64,
    pub hid_orientations_sent: u64,
    pub scene_updates_sent: u64,
    pub synthetic_ring_resizes: u64,
}

pub fn print_json(value: &Value, pretty: bool) {
    let text = if pretty {
        serde_json::to_string_pretty(value).unwrap_or_else(|_| "{}".to_string())
    } else {
        serde_json::to_string(value).unwrap_or_else(|_| "{}".to_string())
    };
    println!("{text}");
}
