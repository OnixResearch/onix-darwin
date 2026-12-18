// SPDX-License-Identifier: Apache-2.0

//! MCP v2 tool and resource JSON schemas (`tools/list` and `resources/list`).

use serde_json::{Value, json};

pub const VERSION: &str = "2.0.0";
pub const MCP_PROTOCOL_VERSION: &str = "2024-11-05";
pub const SERVER_NAME: &str = "onix-ios-mcp";

/// Full specification of all 13 semantic MCP tools.
pub fn tools_spec() -> Value {
    json!([
        {
            "name": "ios_read_tree",
            "description": "Query the live iOS Accessibility tree, normalize nested AX nodes into flat deterministic IDs (e1, e2, ...) with role, label, identifier, value, frame (x,y,w,h,cx,cy), enabled, focused, interactive, and depth, and cache the snapshot for subsequent click/diff operations.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "interactive_only": {
                        "type": "boolean",
                        "description": "Return only interactive elements (buttons, cells, switches, fields) for low token usage.",
                        "default": false
                    },
                    "max_depth": {
                        "type": "integer",
                        "minimum": 0,
                        "description": "Maximum tree depth to include in the returned list."
                    },
                    "refresh": {
                        "type": "boolean",
                        "description": "Force a fresh AX query (default: true).",
                        "default": true
                    },
                    "device": {
                        "type": "string",
                        "description": "Optional target iOS device slug."
                    }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "ios_find_elements",
            "description": "Filter the normalized iOS Accessibility tree by role, label, label_contains, identifier, value_contains, and interactive_only.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "role": {"type": "string", "description": "Exact role match (e.g. AXButton, AXCell, Button)."},
                    "label": {"type": "string", "description": "Exact accessibility label match."},
                    "label_contains": {"type": "string", "description": "Substring match against label."},
                    "identifier": {"type": "string", "description": "Exact accessibility identifier match."},
                    "value_contains": {"type": "string", "description": "Substring match against value."},
                    "interactive_only": {"type": "boolean", "default": false},
                    "max_depth": {"type": "integer", "minimum": 0},
                    "case_sensitive": {"type": "boolean", "default": false},
                    "limit": {"type": "integer", "minimum": 1},
                    "refresh": {"type": "boolean", "default": false},
                    "device": {"type": "string"}
                },
                "additionalProperties": false
            }
        },
        {
            "name": "ios_click_element",
            "description": "Resolve an element by element_id (e.g. 'e4') or semantic selector (label, label_contains, identifier, role), compute its center (cx, cy), and send a native pointer click (or touch fallback) to simhid.sock.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "element_id": {"type": "string", "description": "Deterministic element ID such as 'e4'."},
                    "label": {"type": "string"},
                    "label_contains": {"type": "string"},
                    "identifier": {"type": "string"},
                    "role": {"type": "string"},
                    "value_contains": {"type": "string"},
                    "mode": {
                        "type": "string",
                        "enum": ["pointer", "touch"],
                        "default": "pointer"
                    },
                    "display_id": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 4,
                        "description": "Target display screenID (values > 1 prefix simhid commands with @<display_id>)."
                    },
                    "refresh": {"type": "boolean", "default": false},
                    "dry_run": {"type": "boolean", "default": false},
                    "device": {"type": "string"}
                },
                "additionalProperties": false
            }
        },
        {
            "name": "ios_type_into",
            "description": "Click/focus a semantic AX element (if specified) and send keyboard text events over simhid.sock (or x86sim type helper).",
            "inputSchema": {
                "type": "object",
                "required": ["text"],
                "properties": {
                    "text": {"type": "string", "description": "Text to type."},
                    "element_id": {"type": "string"},
                    "label": {"type": "string"},
                    "label_contains": {"type": "string"},
                    "identifier": {"type": "string"},
                    "role": {"type": "string"},
                    "value_contains": {"type": "string"},
                    "mode": {"type": "string", "enum": ["pointer", "touch"], "default": "pointer"},
                    "display_id": {"type": "integer", "minimum": 1, "maximum": 4},
                    "clear_first": {"type": "boolean", "default": false},
                    "submit": {"type": "boolean", "default": false},
                    "refresh": {"type": "boolean", "default": false},
                    "dry_run": {"type": "boolean", "default": false},
                    "device": {"type": "string"}
                },
                "additionalProperties": false
            }
        },
        {
            "name": "ios_wait_for_element",
            "description": "Poll the live iOS AX tree at interval_ms up to timeout_ms until a matching element becomes present or absent.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "role": {"type": "string"},
                    "label": {"type": "string"},
                    "label_contains": {"type": "string"},
                    "identifier": {"type": "string"},
                    "value_contains": {"type": "string"},
                    "interactive_only": {"type": "boolean", "default": false},
                    "case_sensitive": {"type": "boolean", "default": false},
                    "state": {
                        "type": "string",
                        "enum": ["present", "absent"],
                        "default": "present"
                    },
                    "timeout_ms": {"type": "integer", "minimum": 0, "default": 5000},
                    "interval_ms": {"type": "integer", "minimum": 10, "default": 200},
                    "device": {"type": "string"}
                },
                "additionalProperties": false
            }
        },
        {
            "name": "ios_diff_tree",
            "description": "Compute a deterministic structural diff between two AX snapshots (added, removed, changed_values, changed_frames, summary).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "from_snapshot_id": {"type": "string"},
                    "to_snapshot_id": {"type": "string"},
                    "refresh": {
                        "type": "boolean",
                        "description": "Read a fresh snapshot as the 'after' state before diffing."
                    },
                    "before_elements": {"type": "array", "items": {"type": "object"}},
                    "after_elements": {"type": "array", "items": {"type": "object"}},
                    "device": {"type": "string"}
                },
                "additionalProperties": false
            }
        },
        {
            "name": "ios_launch_app",
            "description": "Launch an iOS/iPadOS app by bundle ID or human name via onix-ios.",
            "inputSchema": {
                "type": "object",
                "required": ["app"],
                "properties": {
                    "app": {"type": "string", "description": "Bundle ID (com.apple.Preferences) or name (Settings)."},
                    "device": {"type": "string"},
                    "wayland_native": {"type": "boolean", "default": false},
                    "dry_run": {"type": "boolean", "default": false}
                },
                "additionalProperties": false
            }
        },
        {
            "name": "ios_screenshot",
            "description": "Capture a PNG screenshot of the iOS display (returns path, dimensions, and optional base64).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "output_path": {"type": "string"},
                    "device": {"type": "string"},
                    "include_base64": {"type": "boolean", "default": false},
                    "trim_chrome": {"type": "boolean", "default": false},
                    "dry_run": {"type": "boolean", "default": false}
                },
                "additionalProperties": false
            }
        },
        {
            "name": "ios_snapshot",
            "description": "Save, restore, list, diff, or delete CoW device/app snapshots via onix-ios-snapshot.",
            "inputSchema": {
                "type": "object",
                "required": ["action"],
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["save", "restore", "list", "diff", "delete"]
                    },
                    "name": {"type": "string"},
                    "snap_b": {"type": "string"},
                    "device": {"type": "string"},
                    "app": {"type": "string"},
                    "note": {"type": "string"},
                    "force": {"type": "boolean", "default": false},
                    "dry_run": {"type": "boolean", "default": false}
                },
                "additionalProperties": false
            }
        },
        {
            "name": "ios_resize_display",
            "description": "Send a dynamic virtual display resize request via onix-ios-display-ctl.",
            "inputSchema": {
                "type": "object",
                "required": ["width", "height"],
                "properties": {
                    "width": {"type": "integer", "minimum": 1},
                    "height": {"type": "integer", "minimum": 1},
                    "scale": {"type": "number", "minimum": 0.5, "maximum": 4.0},
                    "display_id": {"type": "integer", "minimum": 0, "default": 0},
                    "ctrl_sock": {"type": "string"},
                    "dry_run": {"type": "boolean", "default": false}
                },
                "additionalProperties": false
            }
        },
        {
            "name": "ios_status",
            "description": "Report device state, active frontmost app, AX backend readiness, and simhid.sock reachability.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "device": {"type": "string"},
                    "probe_ax": {"type": "boolean", "default": false}
                },
                "additionalProperties": false
            }
        },
        {
            "name": "ios_set_hinge",
            "description": "Control iPhone Duo hinge posture (`fold`, `unfold`, or `angle` with `degrees` 0..180 and optional `duration_ms`) over simhid.sock.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "pose": {
                        "type": "string",
                        "enum": ["fold", "unfold", "angle"],
                        "description": "Hinge posture: fold (0 deg), unfold (180 deg), or arbitrary angle."
                    },
                    "degrees": {
                        "type": "number",
                        "minimum": 0,
                        "maximum": 180,
                        "description": "Target hinge angle in degrees (required when pose='angle')."
                    },
                    "duration_ms": {
                        "type": "integer",
                        "minimum": 0,
                        "description": "Optional animation duration in milliseconds for angle transitions."
                    },
                    "device": {"type": "string"},
                    "dry_run": {"type": "boolean", "default": false}
                },
                "additionalProperties": false
            }
        },
        {
            "name": "ios_display_out",
            "description": "Enable, disable, open, or inspect iPad/multi-display Display Out (`screenID` 2..4) by updating capabilities.plist and routing secondary SFBR ring windows.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["enable", "disable", "open", "status"],
                        "default": "status"
                    },
                    "size": {
                        "type": "string",
                        "default": "2560x1440",
                        "description": "External display resolution WxH (e.g. '2560x1440')."
                    },
                    "scale": {"type": "number", "minimum": 0.5, "maximum": 4.0, "default": 2.0},
                    "mode": {
                        "type": "string",
                        "enum": ["external", "integrated"],
                        "default": "external"
                    },
                    "display_id": {"type": "integer", "minimum": 2, "maximum": 4, "default": 2},
                    "wayland_native": {"type": "boolean", "default": false},
                    "capabilities_path": {"type": "string"},
                    "device": {"type": "string"},
                    "dry_run": {"type": "boolean", "default": false}
                },
                "additionalProperties": false
            }
        }
    ])
}

/// Specification of all 2 MCP resources.
pub fn resources_spec() -> Value {
    json!([
        {
            "uri": "onix-ios://ax/tree",
            "name": "iOS Accessibility Tree",
            "description": "Current normalized semantic iOS Accessibility tree JSON snapshot",
            "mimeType": "application/json"
        },
        {
            "uri": "onix-ios://device/status",
            "name": "iOS Device Status",
            "description": "Live iOS device state, frontmost app, AX backend readiness, and simhid.sock reachability",
            "mimeType": "application/json"
        }
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tools_spec_has_all_13_tools() {
        let spec = tools_spec();
        let arr = spec.as_array().expect("tools array");
        assert_eq!(arr.len(), 13);
        let names: Vec<&str> = arr
            .iter()
            .filter_map(|t| t.get("name").and_then(Value::as_str))
            .collect();
        for expected in [
            "ios_read_tree",
            "ios_find_elements",
            "ios_click_element",
            "ios_type_into",
            "ios_wait_for_element",
            "ios_diff_tree",
            "ios_launch_app",
            "ios_screenshot",
            "ios_snapshot",
            "ios_resize_display",
            "ios_status",
            "ios_set_hinge",
            "ios_display_out",
        ] {
            assert!(names.contains(&expected), "missing tool {expected}");
        }
    }

    #[test]
    fn resources_spec_has_both_uris() {
        let spec = resources_spec();
        let arr = spec.as_array().expect("resources array");
        assert_eq!(arr.len(), 2);
        assert_eq!(arr[0]["uri"], "onix-ios://ax/tree");
        assert_eq!(arr[1]["uri"], "onix-ios://device/status");
    }
}
