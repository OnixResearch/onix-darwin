// SPDX-License-Identifier: Apache-2.0

//! Stdio JSON-RPC 2.0 MCP server for `onix-darwin-ctl`.
//!
//! Supports BOTH standard stdio framing formats transparently per message:
//!   - Newline-delimited JSON-RPC 2.0 (NDJSON)
//!   - LSP-style `Content-Length: <N>\r\n\r\n<body>` framing
//!
//! Exposes 7 unified tools across all 4 backends (`x86sim`, `vphone`, `xnulinux`, `remote-mac`):
//!   1. `devices_list`
//!   2. `backend_capabilities`
//!   3. `apps_list`
//!   4. `apps_launch`
//!   5. `device_screenshot`
//!   6. `device_input`
//!   7. `vault_inspect`

use std::fs;
use std::io::{self, BufRead, BufReader, Write};

use serde_json::{Map, Value, json};

use crate::VERSION;
use crate::ctl::registry::{build_backend, discover_devices, select_backend};
use crate::ctl::vault_bridge::inspect_vault;
use crate::ctl::{
    BACKEND_NAMES, BackendError, BackendOptions, DeviceBackend, base64_encode,
    make_unique_temp_file,
};

pub const SUPPORTED_PROTOCOL_VERSION: &str = "2024-11-05";
const MAX_CONTENT_LENGTH: usize = 16 * 1024 * 1024;
const MAX_HEADER_LINES: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Framing {
    Ndjson,
    ContentLength,
}

fn endpoint_option_properties() -> Map<String, Value> {
    let mut m = Map::new();
    let entries: [(&str, Value); 18] = [
        (
            "ring",
            json!({"type": "string", "description": "x86sim SFBR v3 shared-memory ring path"}),
        ),
        (
            "hid_sock",
            json!({"type": "string", "description": "x86sim simhid.sock Unix socket path"}),
        ),
        (
            "agent_sim_bin",
            json!({"type": "string", "description": "Override path to agent-sim CLI"}),
        ),
        (
            "x86sim_bin",
            json!({"type": "string", "description": "Override path to x86sim CLI"}),
        ),
        (
            "qmp",
            json!({"type": "string", "description": "vphone QEMU QMP Unix socket path"}),
        ),
        (
            "vphoned_vsock",
            json!({"type": "string", "description": "vphone vphoned AF_VSOCK spec (CID:PORT)"}),
        ),
        (
            "vphoned_unix",
            json!({"type": "string", "description": "vphone vphoned Unix socket path"}),
        ),
        (
            "vphoned_uds_hybrid",
            json!({"type": "boolean", "description": "Use Firecracker CONNECT 1339 UDS hybrid handshake"}),
        ),
        (
            "fb_dump",
            json!({"type": "string", "description": "xnulinux raw BGRA fb_dump path"}),
        ),
        (
            "fb_width",
            json!({"type": "integer", "description": "xnulinux framebuffer width"}),
        ),
        (
            "fb_height",
            json!({"type": "integer", "description": "xnulinux framebuffer height"}),
        ),
        (
            "input_in",
            json!({"type": "string", "description": "xnulinux 8-byte evdev input_in path"}),
        ),
        (
            "control_sock",
            json!({"type": "string", "description": "xnulinux Unix control socket path"}),
        ),
        (
            "surface_sock",
            json!({"type": "string", "description": "xnulinux surface bridge Unix socket path"}),
        ),
        (
            "host",
            json!({"type": "string", "description": "remote-mac SSH host"}),
        ),
        (
            "host_bin",
            json!({"type": "string", "description": "remote-mac onix-ios-window-host binary path"}),
        ),
        (
            "host_cmd",
            json!({"type": "string", "description": "remote-mac local command override"}),
        ),
        (
            "synthetic_test",
            json!({"type": "boolean", "description": "remote-mac synthetic test stream flag"}),
        ),
    ];
    for (k, v) in entries {
        m.insert(k.to_string(), v);
    }
    m
}

fn backend_enum() -> Value {
    let mut choices = vec![Value::String("auto".to_string())];
    for &b in &BACKEND_NAMES {
        choices.push(Value::String(b.to_string()));
    }
    Value::Array(choices)
}

fn with_endpoint_props(extra: Vec<(&str, Value)>) -> Value {
    let mut props = Map::new();
    for (k, v) in extra {
        props.insert(k.to_string(), v);
    }
    for (k, v) in endpoint_option_properties() {
        props.insert(k, v);
    }
    Value::Object(props)
}

#[must_use]
pub fn tools_list() -> Vec<Value> {
    let backend_prop = json!({
        "type": "string",
        "enum": backend_enum(),
        "default": "auto",
    });

    vec![
        json!({
            "name": "devices_list",
            "description": "Auto-discover available Apple/Darwin backends (x86sim, vphone, xnulinux, remote-mac) with readiness and capability matrix.",
            "inputSchema": {
                "type": "object",
                "properties": with_endpoint_props(vec![]),
                "additionalProperties": false,
            },
        }),
        json!({
            "name": "backend_capabilities",
            "description": "Query static and runtime capabilities for a specific backend or `auto`-selected backend.",
            "inputSchema": {
                "type": "object",
                "properties": with_endpoint_props(vec![
                    ("backend", json!({
                        "type": "string",
                        "enum": backend_enum(),
                        "default": "auto",
                        "description": "Target backend name or 'auto'.",
                    })),
                ]),
                "additionalProperties": false,
            },
        }),
        json!({
            "name": "apps_list",
            "description": "List installed apps on a backend (`x86sim`, `vphone`, `xnulinux`, `remote-mac`, or `auto`).",
            "inputSchema": {
                "type": "object",
                "properties": with_endpoint_props(vec![
                    ("backend", backend_prop.clone()),
                    ("ios_only", json!({
                        "type": "boolean",
                        "default": false,
                        "description": "Filter to iOS/Catalyst apps where supported.",
                    })),
                ]),
                "additionalProperties": false,
            },
        }),
        json!({
            "name": "apps_launch",
            "description": "Launch an app by bundle ID on a backend (`x86sim`, `vphone`, `xnulinux`, `remote-mac`, or `auto`).",
            "inputSchema": {
                "type": "object",
                "properties": with_endpoint_props(vec![
                    ("backend", backend_prop.clone()),
                    ("bundle_id", json!({
                        "type": "string",
                        "description": "Target app bundle identifier (e.g. com.example.app).",
                    })),
                    ("app_path", json!({
                        "type": "string",
                        "description": "Optional .app bundle path.",
                    })),
                    ("args", json!({
                        "type": "array",
                        "items": {"type": "string"},
                        "description": "Optional launch arguments.",
                    })),
                ]),
                "required": ["bundle_id"],
                "additionalProperties": false,
            },
        }),
        json!({
            "name": "device_screenshot",
            "description": "Capture a screenshot from any backend (`x86sim`, `vphone`, `xnulinux`, `remote-mac`, or `auto`) as PNG/BGRA/PPM/JPEG.",
            "inputSchema": {
                "type": "object",
                "properties": with_endpoint_props(vec![
                    ("backend", backend_prop.clone()),
                    ("out_path", json!({
                        "type": "string",
                        "description": "Optional output file path (temporary file used if omitted).",
                    })),
                    ("format", json!({
                        "type": "string",
                        "enum": ["png", "bgra", "ppm", "jpeg"],
                        "description": "Output format (defaults to png or inferred from out_path).",
                    })),
                    ("include_base64", json!({
                        "type": "boolean",
                        "default": false,
                        "description": "Include base64-encoded image bytes in the result payload.",
                    })),
                    ("bundle_id", json!({
                        "type": "string",
                        "description": "Optional target bundle_id for remote-mac stream capture.",
                    })),
                    ("window_id", json!({
                        "type": "string",
                        "description": "Optional target window_id for remote-mac stream capture.",
                    })),
                ]),
                "additionalProperties": false,
            },
        }),
        json!({
            "name": "device_input",
            "description": "Inject tap, swipe, text, or key input into any backend (`x86sim`, `vphone`, `xnulinux`, `remote-mac`, or `auto`).",
            "inputSchema": {
                "type": "object",
                "properties": with_endpoint_props(vec![
                    ("backend", backend_prop),
                    ("action", json!({
                        "type": "string",
                        "enum": ["tap", "swipe", "text", "key"],
                        "description": "Input action kind.",
                    })),
                    ("x", json!({"type": "number", "description": "Normalized X coordinate (0..1) for tap."})),
                    ("y", json!({"type": "number", "description": "Normalized Y coordinate (0..1) for tap."})),
                    ("button", json!({"type": "integer", "default": 1, "description": "Button number (1=left, 2=middle/home, 3=right/lock)."})),
                    ("x1", json!({"type": "number", "description": "Start normalized X (0..1) for swipe."})),
                    ("y1", json!({"type": "number", "description": "Start normalized Y (0..1) for swipe."})),
                    ("x2", json!({"type": "number", "description": "End normalized X (0..1) for swipe."})),
                    ("y2", json!({"type": "number", "description": "End normalized Y (0..1) for swipe."})),
                    ("duration_ms", json!({"type": "integer", "default": 200})),
                    ("steps", json!({"type": "integer", "default": 8})),
                    ("text", json!({"type": "string", "description": "Text string for action='text'."})),
                    ("key", json!({"type": "string", "description": "Logical/hardware key name for action='key'."})),
                    ("key_action", json!({"type": "string", "enum": ["press", "down", "up"], "default": "press"})),
                    ("bundle_id", json!({"type": "string", "description": "Optional target bundle_id for remote-mac."})),
                ]),
                "required": ["action"],
                "additionalProperties": false,
            },
        }),
        json!({
            "name": "vault_inspect",
            "description": "Inspect the operator BYO Apple asset vault directory, verify an `onix-apple-vault-manifest-v1` manifest, or inspect `.ipa` Mach-O headers (zero FairPlay decryption).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "vault_dir": {"type": "string", "description": "Operator-local vault directory outside /nix/store/."},
                    "manifest": {"type": "string", "description": "Path to onix-apple-vault-manifest-v1 JSON file to verify."},
                    "ipa": {"type": "string", "description": "Path to .ipa archive to inspect (zero decryption)."},
                    "metadata_only": {"type": "boolean", "default": false, "description": "Verify manifest metadata/syntax without hashing asset files on disk."},
                },
                "additionalProperties": false,
            },
        }),
    ]
}

fn resolve_backend_instance(
    args: &Map<String, Value>,
) -> Result<Box<dyn DeviceBackend>, BackendError> {
    let opts = BackendOptions::from_json_map(args);
    let req = args
        .get("backend")
        .and_then(Value::as_str)
        .unwrap_or("auto")
        .trim()
        .to_ascii_lowercase();
    if req == "auto" {
        let sel = select_backend("auto", &opts, None, false)?;
        let Some(chosen) = sel.get("selected").and_then(Value::as_str) else {
            let reason = sel
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("No backend available");
            return Err(BackendError::new("auto", reason, "no_backend_selected"));
        };
        return build_backend(chosen, &opts);
    }
    build_backend(&req, &opts)
}

#[derive(Debug)]
pub enum ToolDispatchError {
    UnknownTool(String),
    Backend(BackendError),
}

pub fn dispatch_tool(name: &str, arguments: &Map<String, Value>) -> Result<Value, ToolDispatchError> {
    let opts = BackendOptions::from_json_map(arguments);

    match name {
        "devices_list" => Ok(discover_devices(&opts)),
        "backend_capabilities" => {
            let backend = resolve_backend_instance(arguments).map_err(ToolDispatchError::Backend)?;
            Ok(json!({
                "ok": true,
                "backend": backend.name(),
                "capabilities": backend.capabilities(),
                "probe": backend.probe(),
            }))
        }
        "apps_list" => {
            let backend = resolve_backend_instance(arguments).map_err(ToolDispatchError::Backend)?;
            let ios_only = arguments
                .get("ios_only")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            backend.list_apps(ios_only).map_err(ToolDispatchError::Backend)
        }
        "apps_launch" => {
            let backend_name = arguments
                .get("backend")
                .and_then(Value::as_str)
                .unwrap_or("auto");
            let Some(bundle_id) = arguments
                .get("bundle_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return Err(ToolDispatchError::Backend(BackendError::new(
                    backend_name,
                    "bundle_id must be a non-empty string",
                    "invalid_params",
                )));
            };
            let app_path = arguments.get("app_path").and_then(Value::as_str);
            let extra_args: Option<Vec<String>> = arguments
                .get("args")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                });
            let backend = resolve_backend_instance(arguments).map_err(ToolDispatchError::Backend)?;
            backend
                .launch_app(bundle_id, app_path, extra_args.as_deref())
                .map_err(ToolDispatchError::Backend)
        }
        "device_screenshot" => {
            let backend = resolve_backend_instance(arguments).map_err(ToolDispatchError::Backend)?;
            let fmt_owned = match arguments.get("format").and_then(Value::as_str) {
                Some(raw) => {
                    let norm = raw.trim().to_ascii_lowercase();
                    if !matches!(norm.as_str(), "png" | "bgra" | "ppm" | "jpeg") {
                        return Err(ToolDispatchError::Backend(BackendError::new(
                            backend.name(),
                            format!(
                                "Unsupported screenshot format '{raw}' (expected png, bgra, ppm, or jpeg)"
                            ),
                            "invalid_params",
                        )));
                    }
                    Some(norm)
                }
                None => None,
            };
            let fmt = fmt_owned.as_deref();
            let include_b64 = arguments
                .get("include_base64")
                .and_then(Value::as_bool)
                .unwrap_or(false);

            let (out_path, is_tmp, cleanup_tmp) = match arguments
                .get("out_path")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                Some(p) => (p.to_string(), false, false),
                None => {
                    let ext = format!(".{}", fmt.unwrap_or("png"));
                    let tmp = make_unique_temp_file("onix-ctl-shot-", &ext).map_err(|e| {
                        ToolDispatchError::Backend(BackendError::new(
                            backend.name(),
                            e,
                            "io_error",
                        ))
                    })?;
                    // Only remove the generated temp file when the caller requested inline base64;
                    // when include_base64 is false, the caller relies on `res["path"]`.
                    (tmp.to_string_lossy().into_owned(), true, include_b64)
                }
            };

            let mut res = match backend.screenshot(&out_path, fmt) {
                Ok(r) => r,
                Err(e) => {
                    if is_tmp {
                        let _ = fs::remove_file(&out_path);
                    }
                    return Err(ToolDispatchError::Backend(e));
                }
            };
            if include_b64 {
                let bytes = match fs::read(&out_path) {
                    Ok(b) => b,
                    Err(e) => {
                        if cleanup_tmp {
                            let _ = fs::remove_file(&out_path);
                        }
                        return Err(ToolDispatchError::Backend(BackendError::new(
                            backend.name(),
                            format!("Failed reading screenshot bytes: {e}"),
                            "io_error",
                        )));
                    }
                };
                if let Some(obj) = res.as_object_mut() {
                    obj.insert("base64".to_string(), json!(base64_encode(&bytes)));
                }
            }
            if cleanup_tmp {
                let _ = fs::remove_file(&out_path);
            }
            Ok(res)
        }
        "device_input" => {
            let action = arguments
                .get("action")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            let backend = resolve_backend_instance(arguments).map_err(ToolDispatchError::Backend)?;
            match action.as_str() {
                "tap" => {
                    let (Some(x), Some(y)) = (
                        arguments.get("x").and_then(Value::as_f64),
                        arguments.get("y").and_then(Value::as_f64),
                    ) else {
                        return Err(ToolDispatchError::Backend(BackendError::new(
                            backend.name(),
                            "tap requires numeric 'x' and 'y'",
                            "invalid_params",
                        )));
                    };
                    let button = arguments
                        .get("button")
                        .and_then(Value::as_i64)
                        .and_then(|v| i32::try_from(v).ok())
                        .unwrap_or(1);
                    backend
                        .input_tap(x, y, button)
                        .map_err(ToolDispatchError::Backend)
                }
                "swipe" => {
                    let mut coords = [0.0f64; 4];
                    for (idx, k) in ["x1", "y1", "x2", "y2"].iter().enumerate() {
                        match arguments.get(*k).and_then(Value::as_f64) {
                            Some(v) => coords[idx] = v,
                            None => {
                                return Err(ToolDispatchError::Backend(BackendError::new(
                                    backend.name(),
                                    format!("swipe requires numeric '{k}'"),
                                    "invalid_params",
                                )));
                            }
                        }
                    }
                    let duration_ms = arguments
                        .get("duration_ms")
                        .and_then(Value::as_i64)
                        .and_then(|v| i32::try_from(v).ok())
                        .unwrap_or(200);
                    let steps = arguments
                        .get("steps")
                        .and_then(Value::as_i64)
                        .and_then(|v| i32::try_from(v).ok())
                        .unwrap_or(8);
                    backend
                        .input_swipe(
                            coords[0],
                            coords[1],
                            coords[2],
                            coords[3],
                            duration_ms,
                            steps,
                        )
                        .map_err(ToolDispatchError::Backend)
                }
                "text" => {
                    let Some(text) = arguments
                        .get("text")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    else {
                        return Err(ToolDispatchError::Backend(BackendError::new(
                            backend.name(),
                            "text action requires non-empty 'text'",
                            "invalid_params",
                        )));
                    };
                    backend.input_text(text).map_err(ToolDispatchError::Backend)
                }
                "key" => {
                    let Some(key) = arguments
                        .get("key")
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                    else {
                        return Err(ToolDispatchError::Backend(BackendError::new(
                            backend.name(),
                            "key action requires non-empty 'key'",
                            "invalid_params",
                        )));
                    };
                    let key_action = arguments
                        .get("key_action")
                        .and_then(Value::as_str)
                        .unwrap_or("press");
                    backend
                        .input_key(key, key_action)
                        .map_err(ToolDispatchError::Backend)
                }
                other => Err(ToolDispatchError::Backend(BackendError::new(
                    backend.name(),
                    format!("Unknown input action '{other}' (expected tap, swipe, text, or key)"),
                    "invalid_params",
                ))),
            }
        }
        "vault_inspect" => {
            let vault_dir = arguments.get("vault_dir").and_then(Value::as_str);
            let manifest = arguments.get("manifest").and_then(Value::as_str);
            let ipa = arguments.get("ipa").and_then(Value::as_str);
            let metadata_only = arguments
                .get("metadata_only")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            Ok(inspect_vault(vault_dir, manifest, ipa, metadata_only))
        }
        other => Err(ToolDispatchError::UnknownTool(other.to_string())),
    }
}

fn jsonrpc_error(req_id: Value, code: i32, message: impl Into<String>) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": req_id,
        "error": {
            "code": code,
            "message": message.into(),
        },
    })
}

/// Handle one parsed JSON-RPC 2.0 request/notification. Returns `None` for notifications.
#[must_use]
pub fn handle_rpc_message(msg: &Map<String, Value>) -> Option<Value> {
    let is_notification = !msg.contains_key("id");
    let req_id = msg.get("id").cloned().unwrap_or(Value::Null);
    let reply = handle_rpc_message_inner(msg, req_id, is_notification);
    if is_notification { None } else { reply }
}

fn handle_rpc_message_inner(
    msg: &Map<String, Value>,
    req_id: Value,
    is_notification: bool,
) -> Option<Value> {
    let Some(method) = msg.get("method").and_then(Value::as_str) else {
        if is_notification {
            return None;
        }
        return Some(jsonrpc_error(
            req_id,
            -32600,
            "Invalid Request: missing string method",
        ));
    };

    let empty_map = Map::new();
    let params: &Map<String, Value> = match msg.get("params") {
        None | Some(Value::Null) => &empty_map,
        Some(Value::Object(m)) => m,
        Some(_) => {
            if is_notification {
                return None;
            }
            return Some(jsonrpc_error(
                req_id,
                -32602,
                "Invalid params: expected JSON object",
            ));
        }
    };

    if method == "notifications/initialized" || method.starts_with("notifications/") {
        return None;
    }

    match method {
        "initialize" => {
            let proto = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or(SUPPORTED_PROTOCOL_VERSION);
            Some(json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "protocolVersion": proto,
                    "capabilities": {
                        "tools": {"listChanged": false},
                    },
                    "serverInfo": {
                        "name": "onix-darwin-ctl",
                        "version": VERSION,
                    },
                },
            }))
        }
        "ping" => Some(json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {},
        })),
        "tools/list" => Some(json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "tools": tools_list(),
            },
        })),
        "tools/call" => {
            let Some(tool_name) = params
                .get("name")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            else {
                return Some(jsonrpc_error(
                    req_id,
                    -32602,
                    "tools/call requires string 'name'",
                ));
            };
            let tool_args: &Map<String, Value> = match params.get("arguments") {
                None | Some(Value::Null) => &empty_map,
                Some(Value::Object(m)) => m,
                Some(_) => {
                    return Some(jsonrpc_error(
                        req_id,
                        -32602,
                        "tools/call 'arguments' must be an object",
                    ));
                }
            };

            let (result, is_err) = match dispatch_tool(tool_name, tool_args) {
                Ok(res) => {
                    let ok = res.get("ok").and_then(Value::as_bool).unwrap_or(true);
                    (res, !ok)
                }
                Err(ToolDispatchError::UnknownTool(t)) => {
                    return Some(jsonrpc_error(req_id, -32602, format!("Unknown tool: {t}")));
                }
                Err(ToolDispatchError::Backend(exc)) => (exc.to_json(), true),
            };

            let text = serde_json::to_string(&result).unwrap_or_else(|_| "{}".to_string());
            Some(json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "content": [
                        {
                            "type": "text",
                            "text": text,
                        }
                    ],
                    "structuredContent": result,
                    "isError": is_err,
                },
            }))
        }
        other => {
            if is_notification {
                None
            } else {
                Some(jsonrpc_error(
                    req_id,
                    -32601,
                    format!("Method not found: {other}"),
                ))
            }
        }
    }
}

fn read_line_bytes<R: BufRead>(reader: &mut R) -> io::Result<Option<Vec<u8>>> {
    let mut line = Vec::new();
    let n = reader.read_until(b'\n', &mut line)?;
    if n == 0 {
        Ok(None)
    } else {
        Ok(Some(line))
    }
}

fn trim_ascii_whitespace(mut slice: &[u8]) -> &[u8] {
    while let Some((&first, rest)) = slice.split_first() {
        if first.is_ascii_whitespace() {
            slice = rest;
        } else {
            break;
        }
    }
    while let Some((&last, rest)) = slice.split_last() {
        if last.is_ascii_whitespace() {
            slice = rest;
        } else {
            break;
        }
    }
    slice
}

pub fn read_mcp_message<R: BufRead>(reader: &mut R) -> io::Result<Option<(Framing, Vec<u8>)>> {
    loop {
        let Some(line) = read_line_bytes(reader)? else {
            return Ok(None);
        };
        let stripped = trim_ascii_whitespace(&line);
        if stripped.is_empty() {
            continue;
        }

        let is_header = (stripped.len() >= 15
            && stripped[..15].eq_ignore_ascii_case(b"content-length:"))
            || (stripped.len() >= 13 && stripped[..13].eq_ignore_ascii_case(b"content-type:"));

        if is_header {
            let mut content_length: Option<usize> = None;
            let mut cur = stripped.to_vec();
            let mut header_count = 0usize;
            while !cur.is_empty() {
                header_count += 1;
                if header_count > MAX_HEADER_LINES {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "too many MCP framing headers",
                    ));
                }
                if let Some(colon) = cur.iter().position(|&b| b == b':') {
                    let k = String::from_utf8_lossy(&cur[..colon])
                        .trim()
                        .to_ascii_lowercase();
                    let v = String::from_utf8_lossy(&cur[colon + 1..])
                        .trim()
                        .to_string();
                    if k == "content-length" {
                        let parsed = v.parse::<usize>().map_err(|_| {
                            io::Error::new(
                                io::ErrorKind::InvalidData,
                                format!("invalid Content-Length header: {v:?}"),
                            )
                        })?;
                        if parsed > MAX_CONTENT_LENGTH {
                            return Err(io::Error::new(
                                io::ErrorKind::InvalidData,
                                format!(
                                    "Content-Length {parsed} exceeds maximum allowed size ({MAX_CONTENT_LENGTH} bytes)"
                                ),
                            ));
                        }
                        content_length = Some(parsed);
                    }
                }
                let Some(nxt) = read_line_bytes(reader)? else {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "unexpected EOF while reading MCP headers",
                    ));
                };
                cur = trim_ascii_whitespace(&nxt).to_vec();
            }

            let Some(length) = content_length else {
                return Ok(Some((Framing::ContentLength, Vec::new())));
            };
            let mut body = vec![0u8; length];
            let mut read_total = 0usize;
            while read_total < length {
                let n = reader.read(&mut body[read_total..])?;
                if n == 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        format!(
                            "truncated Content-Length body: expected {length} bytes, got {read_total}"
                        ),
                    ));
                }
                read_total += n;
            }
            return Ok(Some((Framing::ContentLength, body)));
        }

        return Ok(Some((Framing::Ndjson, stripped.to_vec())));
    }
}

pub fn write_mcp_message<W: Write>(
    writer: &mut W,
    framing: Framing,
    obj: &Value,
) -> io::Result<()> {
    let body = serde_json::to_vec(obj).map_err(io::Error::other)?;
    match framing {
        Framing::ContentLength => {
            let header = format!("Content-Length: {}\r\n\r\n", body.len());
            writer.write_all(header.as_bytes())?;
            writer.write_all(&body)?;
        }
        Framing::Ndjson => {
            writer.write_all(&body)?;
            writer.write_all(b"\n")?;
        }
    }
    writer.flush()
}

pub fn serve_io<R: BufRead, W: Write>(reader: &mut R, writer: &mut W) -> io::Result<i32> {
    while let Some((framing, raw)) = read_mcp_message(reader)? {
        let parsed: Value = match serde_json::from_slice(&raw) {
            Ok(v) => v,
            Err(exc) => {
                let err = jsonrpc_error(Value::Null, -32700, format!("Parse error: {exc}"));
                write_mcp_message(writer, framing, &err)?;
                continue;
            }
        };
        let Some(obj) = parsed.as_object() else {
            let err = jsonrpc_error(
                Value::Null,
                -32600,
                "Invalid Request: expected JSON object",
            );
            write_mcp_message(writer, framing, &err)?;
            continue;
        };
        if let Some(reply) = handle_rpc_message(obj) {
            write_mcp_message(writer, framing, &reply)?;
        }
    }
    Ok(0)
}

pub fn serve_stdio() -> i32 {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = BufReader::new(stdin.lock());
    let mut writer = stdout.lock();
    match serve_io(&mut reader, &mut writer) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("onix-darwin-ctl mcp-serve I/O error: {e}");
            1
        }
    }
}
