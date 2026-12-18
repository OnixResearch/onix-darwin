// SPDX-License-Identifier: Apache-2.0
//! URL fetching and asset downloading (`file://`, pure-Rust `http://` over `TcpStream`,
//! and `https://` via `curl` subprocess fallback).

use crate::error::{CatalogError, TempDir, VERSION};
use std::collections::HashMap;
use std::env;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

const MAX_REDIRECTS: usize = 10;
const MAX_HTTP_BODY_BYTES: usize = 512 * 1024 * 1024;
const CONNECT_TIMEOUT_SECS: u64 = 15;

fn validate_no_crlf(val: &str, label: &str) -> Result<(), CatalogError> {
    if val.contains('\r') || val.contains('\n') || val.contains('\0') {
        return Err(CatalogError::new(
            format!("Refusing {label} containing CR/LF/NUL control characters"),
            1,
        ));
    }
    Ok(())
}

fn validate_headers(headers: &[(String, String)]) -> Result<(), CatalogError> {
    for (k, v) in headers {
        validate_no_crlf(k, "HTTP header name")?;
        validate_no_crlf(v, "HTTP header value")?;
        if k.trim().is_empty() || k.contains(':') {
            return Err(CatalogError::new(
                format!("Invalid HTTP header name: {k:?}"),
                1,
            ));
        }
    }
    Ok(())
}

#[must_use]
pub fn is_github_host(host: &str) -> bool {
    let h = host.trim().to_ascii_lowercase();
    h == "github.com" || h.ends_with(".github.com")
}

fn escape_curl_config_value(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            other => out.push(other),
        }
    }
    out
}

fn build_curl_header_config(headers: &[(String, String)]) -> Result<String, CatalogError> {
    validate_headers(headers)?;
    let mut cfg = String::new();
    for (k, v) in headers {
        let escaped = escape_curl_config_value(&format!("{k}: {v}"));
        cfg.push_str(&format!("header = \"{escaped}\"\n"));
    }
    Ok(cfg)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedUrl {
    pub scheme: String,
    pub host: String,
    pub port: Option<u16>,
    pub netloc: String,
    pub path: String,
    pub query: Option<String>,
}

impl ParsedUrl {
    pub fn parse(raw: &str) -> Result<Self, CatalogError> {
        validate_no_crlf(raw, "URL")?;
        let trimmed = raw.trim();
        let Some((scheme_raw, rest)) = trimmed.split_once("://") else {
            return Err(CatalogError::new(
                format!("Invalid URL (missing scheme): {raw}"),
                1,
            ));
        };
        let scheme = scheme_raw.to_ascii_lowercase();
        if scheme == "file" {
            let path = if let Some(stripped) = rest.strip_prefix("localhost/") {
                format!("/{stripped}")
            } else {
                rest.to_string()
            };
            return Ok(Self {
                scheme,
                host: String::new(),
                port: None,
                netloc: String::new(),
                path,
                query: None,
            });
        }

        // Strip fragment if present
        let before_frag = rest.split('#').next().unwrap_or(rest);
        let (authority, path_and_query) = match before_frag.find(['/', '?']) {
            Some(idx) => {
                let (a, pq) = before_frag.split_at(idx);
                if pq.starts_with('?') {
                    (a, format!("/{pq}"))
                } else {
                    (a, pq.to_string())
                }
            }
            None => (before_frag, "/".to_string()),
        };

        let (path, query) = match path_and_query.split_once('?') {
            Some((p, q)) => (p.to_string(), Some(q.to_string())),
            None => (path_and_query, None),
        };

        // Strip optional userinfo@
        let hostport = authority.rsplit('@').next().unwrap_or(authority);
        let (host, port) = if hostport.starts_with('[') {
            // IPv6 literal [::1]:port
            if let Some(close) = hostport.find(']') {
                let h = hostport[1..close].to_string();
                let after = &hostport[close + 1..];
                let p = if let Some(port_str) = after.strip_prefix(':') {
                    Some(port_str.parse::<u16>().map_err(|_| {
                        CatalogError::new(format!("Invalid port in URL '{raw}'"), 1)
                    })?)
                } else {
                    None
                };
                (h, p)
            } else {
                return Err(CatalogError::new(
                    format!("Malformed IPv6 host in URL '{raw}'"),
                    1,
                ));
            }
        } else if let Some((h, port_str)) = hostport.rsplit_once(':') {
            let p = port_str
                .parse::<u16>()
                .map_err(|_| CatalogError::new(format!("Invalid port in URL '{raw}'"), 1))?;
            (h.to_string(), Some(p))
        } else {
            (hostport.to_string(), None)
        };

        if host.is_empty() {
            return Err(CatalogError::new(
                format!("Missing host in URL '{raw}'"),
                1,
            ));
        }

        Ok(Self {
            scheme,
            host,
            port,
            netloc: hostport.to_string(),
            path,
            query,
        })
    }

    pub fn path_and_query(&self) -> String {
        match &self.query {
            Some(q) => format!("{}?{q}", self.path),
            None => self.path.clone(),
        }
    }

    pub fn host_header(&self) -> String {
        let is_ipv6 = self.host.contains(':');
        let h = if is_ipv6 {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        match self.port {
            Some(p) if !((self.scheme == "http" && p == 80) || (self.scheme == "https" && p == 443)) => {
                format!("{h}:{p}")
            }
            _ => h,
        }
    }

    pub fn effective_port(&self) -> u16 {
        self.port
            .unwrap_or(if self.scheme == "https" { 443 } else { 80 })
    }

    pub fn origin_key(&self) -> (String, String, u16) {
        (
            self.scheme.clone(),
            self.host.to_ascii_lowercase(),
            self.effective_port(),
        )
    }

    pub fn socket_addr(&self) -> String {
        let port = self.effective_port();
        if self.host.contains(':') {
            format!("[{}]:{port}", self.host)
        } else {
            format!("{}:{port}", self.host)
        }
    }

    pub fn resolve_redirect(&self, location: &str) -> String {
        let loc = location.trim();
        if loc.starts_with("http://") || loc.starts_with("https://") || loc.starts_with("file://") {
            return loc.to_string();
        }
        if loc.starts_with("//") {
            return format!("{}:{loc}", self.scheme);
        }
        if loc.starts_with('/') {
            return format!("{}://{}{loc}", self.scheme, self.host_header());
        }
        let base_dir = match self.path.rfind('/') {
            Some(idx) => &self.path[..=idx],
            None => "/",
        };
        format!("{}://{}{base_dir}{loc}", self.scheme, self.host_header())
    }
}

/// Percent-encode a path segment matching Python `urllib.parse.quote(s, safe='')`.
pub fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Percent-decode a URL path/segment matching Python `urllib.parse.unquote`.
pub fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    ::onix_darwin_core::vein_shared::hex_val(b)
}

#[derive(Debug)]
pub struct HttpResponse {
    pub status: u16,
    pub reason: String,
    pub headers: HashMap<String, String>,
    pub body: Vec<u8>,
}

fn fetch_http_once(
    parsed: &ParsedUrl,
    headers: &[(String, String)],
    timeout_secs: u64,
) -> Result<HttpResponse, CatalogError> {
    validate_headers(headers)?;
    let addr = parsed.socket_addr();
    let connect_timeout = Duration::from_secs(timeout_secs.clamp(1, CONNECT_TIMEOUT_SECS));
    let resolved: Vec<_> = addr
        .to_socket_addrs()
        .map_err(|e| CatalogError::new(format!("DNS resolution for '{addr}' failed: {e}"), 1))?
        .collect();
    if resolved.is_empty() {
        return Err(CatalogError::new(
            format!("No socket addresses resolved for '{addr}'"),
            1,
        ));
    }
    let mut last_err = None;
    let mut connected = None;
    for sa in resolved {
        match TcpStream::connect_timeout(&sa, connect_timeout) {
            Ok(s) => {
                connected = Some(s);
                break;
            }
            Err(e) => last_err = Some(e),
        }
    }
    let mut stream = connected.ok_or_else(|| {
        CatalogError::new(
            format!(
                "HTTP connection to '{addr}' failed: {}",
                last_err.map_or_else(|| "connection failed".to_string(), |e| e.to_string())
            ),
            1,
        )
    })?;
    let timeout = Some(Duration::from_secs(timeout_secs));
    let _ = stream.set_read_timeout(timeout);
    let _ = stream.set_write_timeout(timeout);

    let mut req = format!(
        "GET {} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n",
        parsed.path_and_query(),
        parsed.host_header()
    );
    let has_ua = headers
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("user-agent"));
    if !has_ua {
        req.push_str(&format!("User-Agent: onix-ios-catalog/{VERSION}\r\n"));
    }
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");

    stream
        .write_all(req.as_bytes())
        .map_err(|e| CatalogError::new(format!("Failed to write HTTP request: {e}"), 1))?;
    stream
        .flush()
        .map_err(|e| CatalogError::new(format!("Failed to flush HTTP request: {e}"), 1))?;

    let mut reader = BufReader::new(stream);
    let mut status_line = String::new();
    let n = reader
        .read_line(&mut status_line)
        .map_err(|e| CatalogError::new(format!("Failed to read HTTP status line: {e}"), 1))?;
    if n == 0 {
        return Err(CatalogError::new("Empty HTTP response from server", 1));
    }
    let status_trimmed = status_line.trim_end_matches(['\r', '\n']);
    let mut parts = status_trimmed.splitn(3, ' ');
    let _http_ver = parts.next().unwrap_or("");
    let status_code: u16 = parts
        .next()
        .ok_or_else(|| CatalogError::new(format!("Malformed HTTP status line: {status_trimmed}"), 1))?
        .parse()
        .map_err(|_| CatalogError::new(format!("Invalid HTTP status code: {status_trimmed}"), 1))?;
    let reason = parts.next().unwrap_or("").to_string();

    let mut resp_headers: HashMap<String, String> = HashMap::new();
    loop {
        let mut line = String::new();
        let read = reader
            .read_line(&mut line)
            .map_err(|e| CatalogError::new(format!("Failed to read HTTP header: {e}"), 1))?;
        if read == 0 {
            break;
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            resp_headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }

    let is_chunked = resp_headers
        .get("transfer-encoding")
        .is_some_and(|v| v.to_ascii_lowercase().contains("chunked"));

    let mut body = Vec::new();
    if is_chunked {
        read_chunked_body(&mut reader, &mut body)?;
    } else if let Some(cl_str) = resp_headers.get("content-length") {
        let expected: usize = cl_str.trim().parse().map_err(|_| {
            CatalogError::new(format!("Invalid Content-Length header: {cl_str}"), 1)
        })?;
        if expected > MAX_HTTP_BODY_BYTES {
            return Err(CatalogError::new(
                format!(
                    "HTTP Content-Length {expected} exceeds maximum allowed size ({MAX_HTTP_BODY_BYTES} bytes)"
                ),
                1,
            ));
        }
        body.resize(expected, 0);
        reader.read_exact(&mut body).map_err(|e| {
            CatalogError::new(format!("Truncated HTTP response body: {e}"), 1)
        })?;
    } else {
        reader
            .take((MAX_HTTP_BODY_BYTES as u64) + 1)
            .read_to_end(&mut body)
            .map_err(|e| CatalogError::new(format!("Failed reading HTTP response body: {e}"), 1))?;
        if body.len() > MAX_HTTP_BODY_BYTES {
            return Err(CatalogError::new(
                format!(
                    "HTTP response body exceeds maximum allowed size ({MAX_HTTP_BODY_BYTES} bytes)"
                ),
                1,
            ));
        }
    }

    Ok(HttpResponse {
        status: status_code,
        reason,
        headers: resp_headers,
        body,
    })
}

fn read_chunked_body<R: BufRead>(reader: &mut R, out: &mut Vec<u8>) -> Result<(), CatalogError> {
    loop {
        let mut size_line = String::new();
        let n = reader
            .read_line(&mut size_line)
            .map_err(|e| CatalogError::new(format!("Failed reading HTTP chunk size: {e}"), 1))?;
        if n == 0 {
            return Err(CatalogError::new(
                "Truncated HTTP chunked body: unexpected EOF before 0-length terminator",
                1,
            ));
        }
        if !size_line.ends_with("\r\n") {
            return Err(CatalogError::new(
                "Malformed HTTP chunk size line: missing CRLF terminator",
                1,
            ));
        }
        let hex_part = size_line
            .trim_end_matches("\r\n")
            .split(';')
            .next()
            .unwrap_or("")
            .trim();
        let chunk_len = usize::from_str_radix(hex_part, 16).map_err(|_| {
            CatalogError::new(format!("Invalid HTTP chunk size '{hex_part}'"), 1)
        })?;
        if chunk_len == 0 {
            // Drain trailing headers until blank CRLF line
            loop {
                let mut trailer = String::new();
                let tn = reader.read_line(&mut trailer).map_err(|e| {
                    CatalogError::new(format!("Failed reading HTTP chunk trailer: {e}"), 1)
                })?;
                if tn == 0 {
                    return Err(CatalogError::new(
                        "Truncated HTTP chunked body: missing terminating CRLF after 0 chunk",
                        1,
                    ));
                }
                if !trailer.ends_with("\r\n") {
                    return Err(CatalogError::new(
                        "Malformed HTTP chunk trailer: missing CRLF",
                        1,
                    ));
                }
                if trailer == "\r\n" {
                    return Ok(());
                }
            }
        }
        let start = out.len();
        let new_len = start.checked_add(chunk_len).ok_or_else(|| {
            CatalogError::new("HTTP chunked response size overflow", 1)
        })?;
        if new_len > MAX_HTTP_BODY_BYTES {
            return Err(CatalogError::new(
                format!(
                    "HTTP chunked response body exceeds maximum allowed size ({MAX_HTTP_BODY_BYTES} bytes)"
                ),
                1,
            ));
        }
        out.resize(new_len, 0);
        reader
            .read_exact(&mut out[start..new_len])
            .map_err(|e| CatalogError::new(format!("Truncated HTTP chunk: {e}"), 1))?;
        // Consume and verify CRLF after chunk data
        let mut crlf = [0u8; 2];
        reader
            .read_exact(&mut crlf)
            .map_err(|e| CatalogError::new(format!("Missing CRLF after HTTP chunk: {e}"), 1))?;
        if crlf != *b"\r\n" {
            return Err(CatalogError::new(
                "Malformed HTTP chunk: expected CRLF after chunk payload",
                1,
            ));
        }
    }
}

fn fetch_https_via_curl(
    url: &str,
    headers: &[(String, String)],
    timeout_secs: u64,
) -> Result<HttpResponse, CatalogError> {
    validate_no_crlf(url, "URL")?;
    let curl_cfg = build_curl_header_config(headers)?;
    let tmp = TempDir::new("onix-ios-curl-")?;
    let body_path = tmp.path().join("body.bin");
    let mut cmd = Command::new("curl");
    cmd.args([
        "-sSL",
        "--proto",
        "=http,https",
        "--proto-redir",
        "=http,https",
        "--max-time",
        &timeout_secs.to_string(),
        "--config",
        "-",
    ]);
    cmd.arg("-o")
        .arg(&body_path)
        .arg("-w")
        .arg("%{http_code}")
        .arg("--")
        .arg(url)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd.spawn().map_err(|e| {
        CatalogError::new(format!("Failed to execute curl for '{url}': {e}"), 1)
    })?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(curl_cfg.as_bytes()).map_err(|e| {
            CatalogError::new(format!("Failed passing curl config for '{url}': {e}"), 1)
        })?;
    }
    let output = child.wait_with_output().map_err(|e| {
        CatalogError::new(format!("Failed waiting for curl for '{url}': {e}"), 1)
    })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(CatalogError::new(
            format!("curl failed for '{url}': {stderr}"),
            1,
        ));
    }
    let status_str = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let status: u16 = status_str.parse().unwrap_or(0);
    let body = fs::read(&body_path).map_err(|e| {
        CatalogError::new(format!("Failed reading curl output for '{url}': {e}"), 1)
    })?;
    Ok(HttpResponse {
        status,
        reason: String::new(),
        headers: HashMap::new(),
        body,
    })
}

/// Perform an HTTP/HTTPS GET request following redirects and returning the final `HttpResponse`.
pub fn fetch_url(
    url: &str,
    headers: &[(String, String)],
    timeout_secs: u64,
) -> Result<HttpResponse, CatalogError> {
    validate_headers(headers)?;
    let initial = ParsedUrl::parse(url)?;
    let started_as_http = matches!(initial.scheme.as_str(), "http" | "https");
    let mut current_url = url.to_string();
    let mut active_headers: Vec<(String, String)> = headers.to_vec();

    for hop in 0..=MAX_REDIRECTS {
        let parsed = ParsedUrl::parse(&current_url)?;
        if hop > 0 && started_as_http && !matches!(parsed.scheme.as_str(), "http" | "https") {
            return Err(CatalogError::new(
                format!(
                    "Refusing redirect from HTTP(S) to disallowed scheme '{}': {current_url}",
                    parsed.scheme
                ),
                1,
            ));
        }
        match parsed.scheme.as_str() {
            "https" => return fetch_https_via_curl(&current_url, &active_headers, timeout_secs),
            "http" => {
                let resp = fetch_http_once(&parsed, &active_headers, timeout_secs)?;
                if matches!(resp.status, 301 | 302 | 303 | 307 | 308)
                    && let Some(loc) = resp.headers.get("location")
                {
                    let next_url = parsed.resolve_redirect(loc);
                    let next_parsed = ParsedUrl::parse(&next_url)?;
                    if !matches!(next_parsed.scheme.as_str(), "http" | "https") {
                        return Err(CatalogError::new(
                            format!(
                                "Refusing redirect from HTTP to disallowed scheme '{}': {next_url}",
                                next_parsed.scheme
                            ),
                            1,
                        ));
                    }
                    if next_parsed.origin_key() != parsed.origin_key() {
                        active_headers.retain(|(k, _)| !k.eq_ignore_ascii_case("authorization"));
                    }
                    current_url = next_url;
                    continue;
                }
                return Ok(resp);
            }
            "file" => {
                let file_path = percent_decode(&parsed.path);
                let body = fs::read(&file_path).map_err(|e| {
                    CatalogError::new(format!("Local file '{file_path}' not readable: {e}"), 1)
                })?;
                return Ok(HttpResponse {
                    status: 200,
                    reason: "OK".to_string(),
                    headers: HashMap::new(),
                    body,
                });
            }
            other => {
                return Err(CatalogError::new(
                    format!("Unsupported URL scheme: {other}"),
                    1,
                ));
            }
        }
    }
    Err(CatalogError::new(
        format!("Too many HTTP redirects while fetching '{url}'"),
        1,
    ))
}

/// Download a release asset (`file://`, `http://`, or `https://`) to `dest_path`.
pub fn download_asset(url: &str, dest_path: &Path) -> Result<PathBuf, CatalogError> {
    let parsed = ParsedUrl::parse(url)?;
    if parsed.scheme == "file" {
        let src_str = percent_decode(&parsed.path);
        let src = Path::new(&src_str);
        if !src.is_file() {
            return Err(CatalogError::new(
                format!("Local release asset file not found: {src_str}"),
                1,
            ));
        }
        fs::copy(src, dest_path).map_err(|e| {
            CatalogError::new(
                format!("Failed to copy local release asset '{src_str}': {e}"),
                1,
            )
        })?;
        return Ok(dest_path.to_path_buf());
    }

    if parsed.scheme != "http" && parsed.scheme != "https" {
        return Err(CatalogError::new(
            format!("Unsupported asset URL scheme: {}", parsed.scheme),
            1,
        ));
    }

    let mut headers = vec![("User-Agent".to_string(), format!("onix-ios-catalog/{VERSION}"))];
    let token = env::var("GITHUB_TOKEN")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| env::var("GH_TOKEN").ok().filter(|s| !s.is_empty()));
    if let Some(tok) = token
        && is_github_host(&parsed.host)
    {
        headers.push(("Authorization".to_string(), format!("Bearer {tok}")));
    }

    if parsed.scheme == "https" {
        let curl_cfg = build_curl_header_config(&headers)?;
        let mut cmd = Command::new("curl");
        cmd.args([
            "-fsSL",
            "--proto",
            "=http,https",
            "--proto-redir",
            "=http,https",
            "--max-time",
            "120",
            "--config",
            "-",
        ]);
        cmd.arg("-o")
            .arg(dest_path)
            .arg("--")
            .arg(url)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().map_err(|e| {
            CatalogError::new(format!("Failed to download asset '{url}': {e}"), 1)
        })?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(curl_cfg.as_bytes()).map_err(|e| {
                CatalogError::new(format!("Failed passing curl config for '{url}': {e}"), 1)
            })?;
        }
        let output = child.wait_with_output().map_err(|e| {
            CatalogError::new(format!("Failed to download asset '{url}': {e}"), 1)
        })?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            return Err(CatalogError::new(
                format!("Failed to download asset '{url}': {stderr}"),
                1,
            ));
        }
        return Ok(dest_path.to_path_buf());
    }

    let resp = fetch_url(url, &headers, 120).map_err(|e| {
        CatalogError::new(format!("Failed to download asset '{url}': {}", e.message), 1)
    })?;
    if !(200..300).contains(&resp.status) {
        return Err(CatalogError::new(
            format!(
                "Failed to download asset '{url}': HTTP {} {}",
                resp.status, resp.reason
            ),
            1,
        ));
    }
    fs::write(dest_path, &resp.body).map_err(|e| {
        CatalogError::new(
            format!(
                "Failed to write downloaded asset '{}': {e}",
                dest_path.display()
            ),
            1,
        )
    })?;
    Ok(dest_path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::thread;

    #[test]
    fn test_percent_roundtrip() {
        assert_eq!(percent_encode("v1.0.0+beta/1"), "v1.0.0%2Bbeta%2F1");
        assert_eq!(percent_decode("v1.0.0%2Bbeta%2F1"), "v1.0.0+beta/1");
    }

    #[test]
    fn test_http_client_content_length_and_redirect() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
        let port = listener.local_addr().expect("local addr").port();

        let handle = thread::spawn(move || {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().expect("accept");
                let mut buf = [0u8; 1024];
                let n = stream.read(&mut buf).expect("read req");
                let req = String::from_utf8_lossy(&buf[..n]);
                if req.starts_with("GET /redirect ") {
                    let resp = "HTTP/1.1 302 Found\r\nLocation: /final\r\nContent-Length: 0\r\n\r\n";
                    stream.write_all(resp.as_bytes()).expect("write redirect");
                } else {
                    let body = b"hello-chunked-world";
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{}\r\n0\r\n\r\n",
                        body.len(),
                        std::str::from_utf8(body).expect("utf8")
                    );
                    stream.write_all(resp.as_bytes()).expect("write chunked");
                }
            }
        });

        let url = format!("http://127.0.0.1:{port}/redirect");
        let resp = fetch_url(&url, &[], 5).expect("fetch_url");
        assert_eq!(resp.status, 200);
        assert_eq!(resp.body, b"hello-chunked-world");
        handle.join().expect("server thread");
    }

    #[test]
    fn test_file_download() {
        let tmp = TempDir::new("onix-http-test-").expect("tmp");
        let src = tmp.path().join("asset.bin");
        let dst = tmp.path().join("copy.bin");
        fs::write(&src, b"payload-bytes").expect("write src");
        let url = format!("file://{}", src.display());
        download_asset(&url, &dst).expect("download file");
        assert_eq!(fs::read(&dst).expect("read dst"), b"payload-bytes");
    }

    #[test]
    fn test_http_ssrf_token_leak_crlf_and_chunked_guards() {
        // 1. Exact GitHub host match (must NOT match evilgithub.com).
        assert!(is_github_host("github.com"));
        assert!(is_github_host("api.github.com"));
        assert!(!is_github_host("objects.githubusercontent.com"));
        assert!(!is_github_host("evilgithub.com"));
        assert!(!is_github_host("not-github.com"));

        // 2. Reject CRLF in URL and headers.
        assert!(ParsedUrl::parse("http://127.0.0.1/a\r\nEvil: 1").is_err());
        assert!(
            fetch_url(
                "http://127.0.0.1:1/",
                &[("X-Test".to_string(), "ok\r\nInjected: 1".to_string())],
                1,
            )
            .is_err()
        );

        // 3. Block http:// -> file:// redirect.
        let l1 = TcpListener::bind("127.0.0.1:0").expect("bind");
        let p1 = l1.local_addr().unwrap().port();
        let h1 = thread::spawn(move || {
            let (mut s, _) = l1.accept().unwrap();
            let mut buf = [0u8; 1024];
            let _ = s.read(&mut buf);
            let _ = s.write_all(b"HTTP/1.1 302 Found\r\nLocation: file:///etc/passwd\r\nContent-Length: 0\r\n\r\n");
        });
        let err = fetch_url(&format!("http://127.0.0.1:{p1}/"), &[], 5)
            .expect_err("must block http->file redirect");
        assert!(err.message.to_ascii_lowercase().contains("disallowed scheme"));
        h1.join().unwrap();

        // 4. Strip Authorization on cross-origin redirect (different port = different origin).
        let l_dest = TcpListener::bind("127.0.0.1:0").expect("bind dest");
        let p_dest = l_dest.local_addr().unwrap().port();
        let l_src = TcpListener::bind("127.0.0.1:0").expect("bind src");
        let p_src = l_src.local_addr().unwrap().port();

        let h_src = thread::spawn(move || {
            let (mut s, _) = l_src.accept().unwrap();
            let mut buf = [0u8; 2048];
            let n = s.read(&mut buf).unwrap();
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let resp = format!(
                "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{p_dest}/target\r\nContent-Length: 0\r\n\r\n"
            );
            let _ = s.write_all(resp.as_bytes());
            req
        });
        let h_dest = thread::spawn(move || {
            let (mut s, _) = l_dest.accept().unwrap();
            let mut buf = [0u8; 2048];
            let n = s.read(&mut buf).unwrap();
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
            req
        });
        let resp = fetch_url(
            &format!("http://127.0.0.1:{p_src}/start"),
            &[("Authorization".to_string(), "Bearer top-secret".to_string())],
            5,
        )
        .expect("redirect ok");
        assert_eq!(resp.body, b"ok");
        let src_req = h_src.join().unwrap();
        let dest_req = h_dest.join().unwrap();
        assert!(src_req.contains("Authorization: Bearer top-secret"));
        assert!(!dest_req.to_ascii_lowercase().contains("authorization:"));

        // 5. Reject truncated chunked response without 0 terminator and bad CRLF.
        let mut out = Vec::new();
        let mut r_trunc = std::io::Cursor::new(b"4\r\nabcd\r\n".as_slice());
        assert!(read_chunked_body(&mut r_trunc, &mut out).is_err());

        let mut out2 = Vec::new();
        let mut r_bad_crlf = std::io::Cursor::new(b"4\r\nabcdXX0\r\n\r\n".as_slice());
        assert!(read_chunked_body(&mut r_bad_crlf, &mut out2).is_err());
    }
}
