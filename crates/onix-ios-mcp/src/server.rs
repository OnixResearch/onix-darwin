// SPDX-License-Identifier: Apache-2.0

//! MCP JSON-RPC 2.0 stdio transport auto-detecting both NDJSON and
//! LSP-style `Content-Length` framing.

use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Write};

use serde_json::{Map, Value, json};

use crate::engine::OnixIosMcpEngine;
use crate::schema::{MCP_PROTOCOL_VERSION, SERVER_NAME, VERSION, resources_spec, tools_spec};

const MAX_CONTENT_LENGTH: usize = 16 * 1024 * 1024;
const MAX_HEADER_LINES: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Framing {
    Ndjson,
    ContentLength,
}

pub struct McpStdioServer {
    pub engine: OnixIosMcpEngine,
}

fn trim_ascii_bytes(mut s: &[u8]) -> &[u8] {
    while let Some(&first) = s.first() {
        if first.is_ascii_whitespace() {
            s = &s[1..];
        } else {
            break;
        }
    }
    while let Some(&last) = s.last() {
        if last.is_ascii_whitespace() {
            s = &s[..s.len() - 1];
        } else {
            break;
        }
    }
    s
}

fn starts_with_ignore_ascii_case(haystack: &[u8], prefix: &[u8]) -> bool {
    haystack.len() >= prefix.len() && haystack[..prefix.len()].eq_ignore_ascii_case(prefix)
}

impl McpStdioServer {
    pub fn new(engine: OnixIosMcpEngine) -> Self {
        Self { engine }
    }

    /// Read one JSON-RPC payload from a buffered binary stream.
    /// Returns `Ok(None)` on EOF, or `Ok(Some((raw_bytes, framing)))`.
    pub fn read_message<R: BufRead>(&self, reader: &mut R) -> io::Result<Option<(Vec<u8>, Framing)>> {
        let mut line = Vec::new();
        loop {
            line.clear();
            let n = reader.read_until(b'\n', &mut line)?;
            if n == 0 {
                return Ok(None);
            }
            let stripped = trim_ascii_bytes(&line);
            if stripped.is_empty() {
                continue;
            }

            let is_header = starts_with_ignore_ascii_case(stripped, b"content-length:")
                || starts_with_ignore_ascii_case(stripped, b"content-type:");

            if is_header {
                let mut headers: HashMap<String, String> = HashMap::new();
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
                    if let Some(pos) = cur.iter().position(|&b| b == b':') {
                        let k = String::from_utf8_lossy(&cur[..pos])
                            .trim()
                            .to_ascii_lowercase();
                        let v = String::from_utf8_lossy(&cur[pos + 1..]).trim().to_string();
                        headers.insert(k, v);
                    }
                    line.clear();
                    let next_n = reader.read_until(b'\n', &mut line)?;
                    if next_n == 0 {
                        return Err(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "unexpected EOF while reading MCP headers",
                        ));
                    }
                    cur = trim_ascii_bytes(&line).to_vec();
                }

                let Some(cl_str) = headers.get("content-length") else {
                    return Ok(Some((Vec::new(), Framing::ContentLength)));
                };
                let Ok(length) = cl_str.parse::<usize>() else {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("invalid Content-Length header: {cl_str:?}"),
                    ));
                };
                if length > MAX_CONTENT_LENGTH {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!(
                            "Content-Length {length} exceeds maximum allowed size ({MAX_CONTENT_LENGTH} bytes)"
                        ),
                    ));
                }

                let mut body = vec![0u8; length];
                let mut filled = 0usize;
                while filled < length {
                    let read_n = reader.read(&mut body[filled..])?;
                    if read_n == 0 {
                        return Err(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            format!(
                                "truncated Content-Length body: expected {length} bytes, got {filled}"
                            ),
                        ));
                    }
                    filled += read_n;
                }
                return Ok(Some((body, Framing::ContentLength)));
            }

            return Ok(Some((stripped.to_vec(), Framing::Ndjson)));
        }
    }

    pub fn write_message<W: Write>(
        &self,
        writer: &mut W,
        message: &Value,
        framing: Framing,
    ) -> io::Result<()> {
        let encoded = serde_json::to_vec(message)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        match framing {
            Framing::ContentLength => {
                write!(writer, "Content-Length: {}\r\n\r\n", encoded.len())?;
                writer.write_all(&encoded)?;
            }
            Framing::Ndjson => {
                writer.write_all(&encoded)?;
                writer.write_all(b"\n")?;
            }
        }
        writer.flush()
    }

    fn error_response(req_id: Value, code: i64, message: &str, data: Option<Value>) -> Value {
        let mut err = Map::new();
        err.insert("code".to_string(), json!(code));
        err.insert("message".to_string(), Value::String(message.to_string()));
        if let Some(d) = data {
            err.insert("data".to_string(), d);
        }
        json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "error": Value::Object(err),
        })
    }

    pub fn handle_request(&mut self, req: &Value) -> Option<Value> {
        let Some(obj) = req.as_object() else {
            return Some(Self::error_response(
                Value::Null,
                -32600,
                "Invalid Request: expected JSON object",
                None,
            ));
        };

        let is_notification = !obj.contains_key("id");
        let req_id = obj.get("id").cloned().unwrap_or(Value::Null);
        let resp = self.dispatch_jsonrpc(obj, req_id, is_notification);
        if is_notification { None } else { resp }
    }

    fn dispatch_jsonrpc(
        &mut self,
        obj: &Map<String, Value>,
        req_id: Value,
        is_notification: bool,
    ) -> Option<Value> {
        let method = obj.get("method").and_then(Value::as_str);

        let empty_map = Map::new();
        let params: &Map<String, Value> = match obj.get("params") {
            None | Some(Value::Null) => &empty_map,
            Some(Value::Object(m)) => m,
            Some(_) => {
                if is_notification {
                    return None;
                }
                return Some(Self::error_response(
                    req_id,
                    -32602,
                    "Invalid params: expected object",
                    None,
                ));
            }
        };

        if let Some(m) = method
            && (m == "notifications/initialized" || m.starts_with("notifications/"))
        {
            return None;
        }

        match method {
            Some("initialize") => Some(json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "protocolVersion": MCP_PROTOCOL_VERSION,
                    "capabilities": {
                        "tools": { "listChanged": false },
                        "resources": { "subscribe": false, "listChanged": false },
                    },
                    "serverInfo": {
                        "name": SERVER_NAME,
                        "version": VERSION,
                    },
                },
            })),

            Some("ping") => Some(json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {},
            })),

            Some("tools/list") => Some(json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "tools": tools_spec(),
                },
            })),

            Some("tools/call") => {
                let tool_name = params.get("name").and_then(Value::as_str);
                let arg_empty = Map::new();
                let arguments: &Map<String, Value> = match params.get("arguments") {
                    None | Some(Value::Null) => &arg_empty,
                    Some(Value::Object(m)) => m,
                    Some(_) => {
                        return Some(Self::error_response(
                            req_id,
                            -32602,
                            "Tool arguments must be a JSON object",
                            None,
                        ));
                    }
                };

                let Some(tname) = tool_name else {
                    return Some(Self::error_response(
                        req_id,
                        -32602,
                        "Unknown tool: None",
                        None,
                    ));
                };

                let Some(outcome) = self.engine.dispatch_tool(tname, arguments) else {
                    return Some(Self::error_response(
                        req_id,
                        -32602,
                        &format!("Unknown tool: {tname}"),
                        None,
                    ));
                };

                match outcome {
                    Ok(result_obj) => {
                        let text = serde_json::to_string(&result_obj).unwrap_or_default();
                        let mut content = vec![json!({
                            "type": "text",
                            "text": text,
                        })];
                        if tname == "ios_screenshot"
                            && let Some(b64) = result_obj.get("base64").and_then(Value::as_str)
                            && !b64.is_empty()
                        {
                            content.push(json!({
                                "type": "image",
                                "data": b64,
                                "mimeType": "image/png",
                            }));
                        }
                        Some(json!({
                            "jsonrpc": "2.0",
                            "id": req_id,
                            "result": {
                                "content": content,
                                "isError": false,
                            },
                        }))
                    }
                    Err(msg) => {
                        let err_payload = json!({
                            "ok": false,
                            "tool": tname,
                            "error": msg,
                        });
                        Some(json!({
                            "jsonrpc": "2.0",
                            "id": req_id,
                            "result": {
                                "content": [
                                    {
                                        "type": "text",
                                        "text": serde_json::to_string(&err_payload).unwrap_or_default(),
                                    }
                                ],
                                "isError": true,
                            },
                        }))
                    }
                }
            }

            Some("resources/list") => Some(json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "resources": resources_spec(),
                },
            })),

            Some("resources/read") => {
                let uri = params.get("uri").and_then(Value::as_str).unwrap_or("");
                if uri == "onix-ios://ax/tree" {
                    let res = if let Some(snap) = self.engine.latest_snapshot() {
                        json!({
                            "ok": true,
                            "snapshot_id": snap.snapshot_id,
                            "device": snap.device,
                            "app": snap.meta.get("app").cloned().unwrap_or(Value::Null),
                            "bundle_id": snap.meta.get("bundle_id").cloned().unwrap_or(Value::Null),
                            "timestamp": snap.timestamp,
                            "total_elements": snap.elements.len(),
                            "returned_elements": snap.elements.len(),
                            "elements": snap.elements,
                        })
                    } else {
                        let mut args = Map::new();
                        args.insert("refresh".to_string(), Value::Bool(true));
                        match self.engine.tool_read_tree(&args) {
                            Ok(v) => v,
                            Err(exc) => json!({
                                "ok": false,
                                "device": self.engine.device,
                                "elements": [],
                                "error": exc,
                            }),
                        }
                    };
                    return Some(json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "result": {
                            "contents": [
                                {
                                    "uri": "onix-ios://ax/tree",
                                    "mimeType": "application/json",
                                    "text": serde_json::to_string(&res).unwrap_or_default(),
                                }
                            ],
                        },
                    }));
                }

                if uri == "onix-ios://device/status" {
                    let status_obj = self
                        .engine
                        .tool_status(&Map::new())
                        .unwrap_or_else(|e| json!({ "ok": false, "error": e }));
                    return Some(json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "result": {
                            "contents": [
                                {
                                    "uri": "onix-ios://device/status",
                                    "mimeType": "application/json",
                                    "text": serde_json::to_string(&status_obj).unwrap_or_default(),
                                }
                            ],
                        },
                    }));
                }

                let uri_display = params
                    .get("uri")
                    .map(|v| match v {
                        Value::String(s) => s.clone(),
                        other => other.to_string(),
                    })
                    .unwrap_or_else(|| "None".to_string());
                Some(Self::error_response(
                    req_id,
                    -32002,
                    &format!("Resource not found: {uri_display}"),
                    None,
                ))
            }

            _ => {
                if is_notification {
                    return None;
                }
                let method_disp = obj
                    .get("method")
                    .map(|v| match v {
                        Value::String(s) => s.clone(),
                        other => other.to_string(),
                    })
                    .unwrap_or_else(|| "None".to_string());
                Some(Self::error_response(
                    req_id,
                    -32601,
                    &format!("Method not found: {method_disp}"),
                    None,
                ))
            }
        }
    }

    pub fn serve_streams<R: BufRead, W: Write>(
        &mut self,
        reader: &mut R,
        writer: &mut W,
    ) -> io::Result<i32> {
        loop {
            let Some((raw_bytes, framing)) = self.read_message(reader)? else {
                return Ok(0);
            };
            if raw_bytes.is_empty() {
                let err = Self::error_response(
                    Value::Null,
                    -32700,
                    "Parse error: empty message body",
                    None,
                );
                self.write_message(writer, &err, framing)?;
                continue;
            }
            let req: Value = match serde_json::from_slice(&raw_bytes) {
                Ok(v) => v,
                Err(exc) => {
                    let err = Self::error_response(
                        Value::Null,
                        -32700,
                        &format!("Parse error: {exc}"),
                        None,
                    );
                    self.write_message(writer, &err, framing)?;
                    continue;
                }
            };
            if let Some(resp) = self.handle_request(&req) {
                self.write_message(writer, &resp, framing)?;
            }
        }
    }

    pub fn serve_stdio(&mut self) -> i32 {
        let stdin = io::stdin();
        let stdout = io::stdout();
        let mut reader = BufReader::new(stdin.lock());
        let mut writer = stdout.lock();
        self.serve_streams(&mut reader, &mut writer).unwrap_or(1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::EngineConfig;
    use std::io::Cursor;

    #[test]
    fn ndjson_session_initialize_ping_tools_resources() {
        let engine = OnixIosMcpEngine::new(EngineConfig::default());
        let mut server = McpStdioServer::new(engine);

        let input = concat!(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#, "\n",
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#, "\n",
            r#"{"jsonrpc":"2.0","id":2,"method":"ping","params":{}}"#, "\n",
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/list","params":{}}"#, "\n",
            r#"{"jsonrpc":"2.0","id":4,"method":"resources/list","params":{}}"#, "\n",
        );
        let mut reader = Cursor::new(input.as_bytes());
        let mut output = Vec::new();
        let rc = server.serve_streams(&mut reader, &mut output).expect("serve");
        assert_eq!(rc, 0);

        let text = String::from_utf8(output).expect("utf8");
        let lines: Vec<Value> = text
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str(l).expect("json"))
            .collect();
        assert_eq!(lines.len(), 4);
        assert_eq!(lines[0]["result"]["protocolVersion"], "2024-11-05");
        assert_eq!(lines[0]["result"]["serverInfo"]["name"], "onix-ios-mcp");
        assert_eq!(lines[0]["result"]["serverInfo"]["version"], "2.0.0");
        assert_eq!(lines[1]["result"], json!({}));
        assert_eq!(lines[2]["result"]["tools"].as_array().expect("tools").len(), 13);
        assert_eq!(lines[3]["result"]["resources"].as_array().expect("res").len(), 2);
    }

    #[test]
    fn content_length_framing_roundtrip() {
        let engine = OnixIosMcpEngine::new(EngineConfig::default());
        let mut server = McpStdioServer::new(engine);

        let msg1 = r#"{"jsonrpc":"2.0","id":101,"method":"initialize","params":{}}"#;
        let msg2 = r#"{"jsonrpc":"2.0","id":102,"method":"ping","params":{}}"#;
        let framed = format!(
            "Content-Length: {}\r\n\r\n{}Content-Length: {}\r\n\r\n{}",
            msg1.len(),
            msg1,
            msg2.len(),
            msg2
        );

        let mut reader = Cursor::new(framed.into_bytes());
        let mut out = Vec::new();
        let rc = server.serve_streams(&mut reader, &mut out).expect("serve");
        assert_eq!(rc, 0);
        assert!(out.starts_with(b"Content-Length:"));

        let mut parse_reader = Cursor::new(out);
        let (b1, f1) = server
            .read_message(&mut parse_reader)
            .expect("read1")
            .expect("msg1");
        let (b2, f2) = server
            .read_message(&mut parse_reader)
            .expect("read2")
            .expect("msg2");
        assert_eq!(f1, Framing::ContentLength);
        assert_eq!(f2, Framing::ContentLength);
        let v1: Value = serde_json::from_slice(&b1).expect("v1");
        let v2: Value = serde_json::from_slice(&b2).expect("v2");
        assert_eq!(v1["id"], 101);
        assert_eq!(v1["result"]["protocolVersion"], "2024-11-05");
        assert_eq!(v2["id"], 102);
        assert_eq!(v2["result"], json!({}));
    }

    #[test]
    fn unknown_method_and_parse_error_codes() {
        let engine = OnixIosMcpEngine::new(EngineConfig::default());
        let mut server = McpStdioServer::new(engine);

        let input = concat!(
            "{bad json\n",
            r#"{"jsonrpc":"2.0","id":7,"method":"nope/method","params":{}}"#, "\n",
            r#"{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"no_such_tool"}}"#, "\n",
            r#"{"jsonrpc":"2.0","id":9,"method":"resources/read","params":{"uri":"onix-ios://missing"}}"#, "\n",
        );
        let mut reader = Cursor::new(input.as_bytes());
        let mut out = Vec::new();
        server.serve_streams(&mut reader, &mut out).expect("serve");
        let lines: Vec<Value> = String::from_utf8(out)
            .expect("utf8")
            .lines()
            .map(|l| serde_json::from_str(l).expect("json"))
            .collect();
        assert_eq!(lines[0]["error"]["code"], -32700);
        assert_eq!(lines[1]["error"]["code"], -32601);
        assert_eq!(lines[2]["error"]["code"], -32602);
        assert_eq!(lines[3]["error"]["code"], -32002);
    }

    #[test]
    fn framing_rejects_oversized_content_length_and_truncated_body() {
        let engine = OnixIosMcpEngine::new(EngineConfig::default());
        let server = McpStdioServer::new(engine);

        let huge = format!("Content-Length: {}\r\n\r\n", MAX_CONTENT_LENGTH + 1);
        let mut r = Cursor::new(huge.into_bytes());
        let err = server.read_message(&mut r).expect_err("reject huge cl");
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);

        let trunc = b"Content-Length: 50\r\n\r\n{\"jsonrpc\":\"2.0\"}";
        let mut r2 = Cursor::new(&trunc[..]);
        let err2 = server.read_message(&mut r2).expect_err("reject truncated body");
        assert_eq!(err2.kind(), io::ErrorKind::UnexpectedEof);

        // Arbitrary non-JSON line with ':' must NOT enter LSP header mode.
        let bogus = b"foo: bar\n{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n";
        let mut r3 = Cursor::new(&bogus[..]);
        let (raw, framing) = server
            .read_message(&mut r3)
            .expect("read")
            .expect("some");
        assert_eq!(framing, Framing::Ndjson);
        assert_eq!(raw, b"foo: bar");
    }

    #[test]
    fn notifications_without_id_suppress_responses() {
        let engine = OnixIosMcpEngine::new(EngineConfig::default());
        let mut server = McpStdioServer::new(engine);
        assert!(
            server
                .handle_request(&json!({"jsonrpc": "2.0", "method": "ping"}))
                .is_none()
        );
        assert!(
            server
                .handle_request(&json!({"jsonrpc": "2.0", "method": "tools/list"}))
                .is_none()
        );
        assert!(
            server
                .handle_request(&json!({"jsonrpc": "2.0", "method": "tools/call", "params": {"name": "no_such_tool"}}))
                .is_none()
        );
    }
}
