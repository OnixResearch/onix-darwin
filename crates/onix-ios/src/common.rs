// SPDX-License-Identifier: Apache-2.0

//! Common validators, path/IPC helpers, app name resolution, and CLI usage text for `onix-ios`.

use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::symlink;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::Command;
use std::thread;
use std::time::Duration;

use serde_json::{json, Map, Value};

use crate::config::{
    env_nonempty, is_socket_or_symlink, is_unix_socket, resolve_data_root, resolve_tool_bin,
    resolve_xdg_cache_home, EnvConfig,
};

#[derive(Debug, Clone)]
pub struct ExitError {
    pub code: i32,
    pub message: String,
}

impl ExitError {
    #[must_use]
    pub fn new(code: i32, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    #[must_use]
    pub fn silent(code: i32) -> Self {
        Self {
            code,
            message: String::new(),
        }
    }
}

pub fn require_arg(opt: &str, remaining: usize) -> Result<(), ExitError> {
    if remaining < 2 {
        return Err(ExitError::new(
            2,
            format!("onix-ios: option {opt} requires an argument"),
        ));
    }
    Ok(())
}

pub fn validate_crop(val: &str) -> Result<(), ExitError> {
    let parts: Vec<&str> = val.split(',').collect();
    if parts.len() != 4 || parts.iter().any(|p| p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit())) {
        return Err(ExitError::new(
            2,
            format!("onix-ios: invalid --crop value '{val}' (expected X,Y,W,H integers)"),
        ));
    }
    let cw: u64 = parts[2].parse().unwrap_or(0);
    let ch: u64 = parts[3].parse().unwrap_or(0);
    if cw == 0 || ch == 0 {
        return Err(ExitError::new(
            2,
            format!("onix-ios: invalid --crop dimensions '{val}' (W and H must be > 0)"),
        ));
    }
    Ok(())
}

pub fn validate_uint(opt: &str, val: &str) -> Result<u64, ExitError> {
    if val.is_empty() || !val.bytes().all(|b| b.is_ascii_digit()) {
        return Err(ExitError::new(
            2,
            format!("onix-ios: invalid {opt} value '{val}' (expected non-negative integer)"),
        ));
    }
    val.parse::<u64>().map_err(|_| {
        ExitError::new(
            2,
            format!("onix-ios: invalid {opt} value '{val}' (expected non-negative integer)"),
        )
    })
}

pub fn validate_rotate(val: &str) -> Result<u32, ExitError> {
    match val {
        "0" => Ok(0),
        "90" => Ok(90),
        "180" => Ok(180),
        "270" => Ok(270),
        _ => Err(ExitError::new(
            2,
            format!("onix-ios: invalid --rotate value '{val}' (expected 0, 90, 180, or 270)"),
        )),
    }
}

pub fn validate_preset(val: &str) -> Result<(), ExitError> {
    match val {
        "full" | "lean" | "minimal" => Ok(()),
        _ => Err(ExitError::new(
            2,
            format!("onix-ios: invalid --preset value '{val}' (expected full, lean, or minimal)"),
        )),
    }
}

pub fn validate_input_mode(val: &str) -> Result<(), ExitError> {
    match val {
        "auto" | "pointer" | "touch" => Ok(()),
        _ => Err(ExitError::new(
            2,
            format!(
                "onix-ios: invalid --input-mode value '{val}' (expected auto, pointer, or touch)"
            ),
        )),
    }
}

pub fn validate_backend(val: &str) -> Result<(), ExitError> {
    match val {
        "auto" | "x86sim" | "vphone" | "remote-mac" => Ok(()),
        _ => Err(ExitError::new(
            2,
            format!(
                "onix-ios: invalid --backend value '{val}' (expected auto, x86sim, vphone, or remote-mac)"
            ),
        )),
    }
}

pub fn validate_decoration(val: &str) -> Result<(), ExitError> {
    match val {
        "ssd" | "csd" | "auto" => Ok(()),
        _ => Err(ExitError::new(
            2,
            format!("onix-ios: invalid --decoration value '{val}' (expected ssd, csd, or auto)"),
        )),
    }
}

pub fn validate_curtain_bg(raw: &str) -> Result<String, ExitError> {
    let val = raw.strip_prefix('#').unwrap_or(raw);
    if val.len() != 6 || !val.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(ExitError::new(
            2,
            format!("onix-ios: invalid --curtain-bg value '{raw}' (expected RRGGBB hex)"),
        ));
    }
    Ok(val.to_string())
}

pub fn validate_opacity(raw: &str) -> Result<(f64, String), ExitError> {
    let trimmed = raw.trim();
    let v: f64 = trimmed.parse().map_err(|_| {
        ExitError::new(
            2,
            format!("onix-ios: invalid --opacity value '{raw}' (expected number in (0, 1])"),
        )
    })?;
    if !v.is_finite() || v <= 0.0 || v > 1.0 {
        return Err(ExitError::new(
            2,
            format!("onix-ios: invalid --opacity value '{raw}' (expected number in (0, 1])"),
        ));
    }
    let norm = serde_json::to_string(&v).unwrap_or_else(|_| trimmed.to_string());
    Ok((v, norm))
}

pub fn write_frontmost_atomic(target_path: &str, bundle_id: &str) {
    if target_path.is_empty() {
        return;
    }
    let target = Path::new(target_path);
    if let Some(parent) = target.parent()
        && fs::create_dir_all(parent).is_err()
    {
        return;
    }
    let tmp = format!("{target_path}.tmp.{}", std::process::id());
    if fs::write(&tmp, format!("{bundle_id}\n")).is_err() {
        let _ = fs::remove_file(&tmp);
        return;
    }
    if fs::rename(&tmp, target).is_err() {
        let _ = fs::remove_file(&tmp);
    }
}

pub fn notify_seamless_frontmost(
    daemon_sock: &str,
    dev_slug: &str,
    bundle_id: &str,
    fm_file: &str,
) {
    if bundle_id.is_empty() {
        return;
    }
    if !fm_file.is_empty() {
        write_frontmost_atomic(fm_file, bundle_id);
    }
    if !daemon_sock.is_empty() && is_unix_socket(Path::new(daemon_sock)) {
        let req = json!({
            "cmd": "set-frontmost",
            "device": dev_slug,
            "bundle_id": bundle_id,
        })
        .to_string();
        let _ = daemon_rpc(daemon_sock, &req);
    }
}

pub fn send_simhid_lines(sock_path: &str, lines: &[&str]) -> Result<(), String> {
    let resolved = fs::canonicalize(sock_path).unwrap_or_else(|_| Path::new(sock_path).to_path_buf());
    let mut stream = UnixStream::connect(&resolved)
        .map_err(|e| format!("failed to connect to simhid socket {}: {e}", resolved.display()))?;
    let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));
    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
    for line in lines {
        if let Some(ms_str) = line.strip_prefix("SLEEP_MS:") {
            let ms: f64 = ms_str.trim().parse().unwrap_or(0.0);
            if ms > 0.0 {
                thread::sleep(Duration::from_secs_f64(ms / 1000.0));
            }
        } else {
            stream
                .write_all(format!("{line}\n").as_bytes())
                .map_err(|e| format!("failed to write simhid command: {e}"))?;
        }
    }
    Ok(())
}

fn hex_val(b: u8) -> Option<u8> {
    ::onix_darwin_core::vein_shared::hex_val(b)
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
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

fn has_uri_scheme(raw: &str) -> Option<&str> {
    let colon = raw.find(':')?;
    let scheme = &raw[..colon];
    let mut bytes = scheme.bytes();
    let first = bytes.next()?;
    if !first.is_ascii_alphabetic() {
        return None;
    }
    if bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'.' | b'-')) {
        Some(scheme)
    } else {
        None
    }
}

/// Classify an `--open-arg` into `("file", path)` or `("url", uri)`.
#[must_use]
pub fn classify_open_arg(raw: &str) -> (String, String) {
    if raw.is_empty() {
        return (String::new(), String::new());
    }
    if let Some(scheme) = has_uri_scheme(raw) {
        if scheme.eq_ignore_ascii_case("file") {
            let after_scheme = &raw[scheme.len() + 1..];
            // Strip query and fragment like urllib.parse.urlsplit
            let no_frag = after_scheme.split('#').next().unwrap_or(after_scheme);
            let no_query = no_frag.split('?').next().unwrap_or(no_frag);
            let (netloc, raw_path) = if let Some(rest) = no_query.strip_prefix("//") {
                match rest.find('/') {
                    Some(idx) => (&rest[..idx], &rest[idx..]),
                    None => (rest, ""),
                }
            } else {
                ("", no_query)
            };
            let decoded_path = percent_decode(raw_path);
            let final_path = if !netloc.is_empty() && !netloc.eq_ignore_ascii_case("localhost") {
                format!("//{netloc}{decoded_path}")
            } else {
                decoded_path
            };
            ("file".to_string(), final_path)
        } else {
            ("url".to_string(), raw.to_string())
        }
    } else {
        ("file".to_string(), raw.to_string())
    }
}

pub fn safe_symlink_dir(target: &Path, link_path: &Path) {
    if let Some(parent) = link_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    match fs::symlink_metadata(link_path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            let cur = fs::read_link(link_path).ok();
            if cur.as_deref() != Some(target) {
                let _ = fs::remove_file(link_path);
                let _ = symlink(target, link_path);
            }
        }
        Err(_) => {
            let _ = symlink(target, link_path);
        }
        Ok(_) => {
            eprintln!(
                "onix-ios: preserving existing non-symlink at {}",
                link_path.display()
            );
        }
    }
}

pub fn ensure_shared_dir_links(shared: &str, dev_dir: &str) {
    if shared.is_empty() {
        return;
    }
    let shared_path = Path::new(shared);
    let _ = fs::create_dir_all(shared_path);
    safe_symlink_dir(
        shared_path,
        &Path::new(dev_dir).join("data/Media/Downloads/Linux-Files"),
    );
    let app_group_dir = Path::new(dev_dir).join("data/Containers/Shared/AppGroup");
    if let Ok(entries) = fs::read_dir(&app_group_dir) {
        for entry in entries.flatten() {
            let fp_dir = entry.path().join("File Provider Storage");
            if fp_dir.is_dir() {
                safe_symlink_dir(shared_path, &fp_dir.join("Linux-Files"));
            }
        }
    }
}

pub fn daemon_rpc(sock_path: &str, payload: &str) -> Result<String, String> {
    if !is_unix_socket(Path::new(sock_path)) {
        return Err("not a unix socket".to_string());
    }
    let mut stream = UnixStream::connect(sock_path).map_err(|e| e.to_string())?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(1500)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(1500)));
    stream
        .write_all(format!("{payload}\n").as_bytes())
        .map_err(|e| e.to_string())?;

    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if chunk[..n].contains(&b'\n') {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    let first = buf.split(|&b| b == b'\n').next().unwrap_or(&[]);
    let line = String::from_utf8_lossy(first).trim().to_string();
    if line.is_empty() {
        Err("empty daemon response".to_string())
    } else {
        Ok(line)
    }
}

/// Run a child command capturing both stdout and stderr, forwarding all child output to
/// stderr so our stdout remains clean for structured JSON responses.
pub fn run_child_to_stderr(mut cmd: Command, err_prefix: &str) -> Result<(), ExitError> {
    let output = cmd
        .output()
        .map_err(|e| ExitError::new(1, format!("{err_prefix}: {e}")))?;
    if !output.stdout.is_empty() {
        let _ = std::io::stderr().write_all(&output.stdout);
    }
    if !output.stderr.is_empty() {
        let _ = std::io::stderr().write_all(&output.stderr);
    }
    if !output.status.success() {
        return Err(ExitError::silent(output.status.code().unwrap_or(1)));
    }
    Ok(())
}

#[must_use]
pub fn sanitize_desktop_value(raw: &str) -> String {
    raw.chars().filter(|&c| c != '\r' && c != '\n').collect()
}

#[must_use]
pub fn sanitize_desktop_id(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn slugify_device(raw: &str, fallback: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in raw.chars() {
        let low = ch.to_ascii_lowercase();
        if low.is_ascii_lowercase() || low.is_ascii_digit() {
            out.push(low);
            prev_dash = false;
        } else if !prev_dash {
            out.push('-');
            prev_dash = true;
        }
    }
    let trimmed = out.trim_matches('-');
    let capped: String = trimmed.chars().take(48).collect();
    let final_slug = capped.trim_end_matches('-');
    if final_slug.is_empty() {
        fallback.to_string()
    } else {
        final_slug.to_string()
    }
}

#[must_use]
pub fn derive_isolated_device(raw: &str) -> String {
    format!("app-{}", slugify_device(raw, "ios"))
}

#[must_use]
pub fn derive_profile_device(raw: &str) -> String {
    format!("profile-{}", slugify_device(raw, "default"))
}

#[must_use]
pub fn desktop_quote(arg: &str) -> String {
    let clean = sanitize_desktop_value(arg);
    if !clean.is_empty()
        && clean.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(b, b'_' | b'.' | b'/' | b':' | b'=' | b',' | b'@' | b'+' | b'-')
        })
    {
        return clean;
    }
    let mut esc = String::with_capacity(clean.len() + 2);
    esc.push('"');
    for ch in clean.chars() {
        match ch {
            '\\' => esc.push_str("\\\\"),
            '"' => esc.push_str("\\\""),
            '$' => esc.push_str("\\$"),
            '`' => esc.push_str("\\`"),
            '%' => esc.push_str("%%"),
            other => esc.push(other),
        }
    }
    esc.push('"');
    esc
}

#[must_use]
pub fn shell_quote(arg: &str) -> String {
    if !arg.is_empty()
        && arg.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(b, b'_' | b'.' | b'/' | b':' | b'=' | b',' | b'@' | b'+' | b'-')
        })
    {
        return arg.to_string();
    }
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('\'');
    for ch in arg.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

#[must_use]
pub fn sfbr_ring_seq(ring: &Path) -> u64 {
    let Ok(mut f) = fs::File::open(ring) else {
        return 0;
    };
    let mut hdr = [0u8; 40];
    if f.read_exact(&mut hdr).is_err() {
        return 0;
    }
    if &hdr[0..4] != b"SFBR" {
        return 0;
    }
    u64::from_le_bytes([
        hdr[32], hdr[33], hdr[34], hdr[35], hdr[36], hdr[37], hdr[38], hdr[39],
    ])
}

#[must_use]
pub fn resolve_simhid_sock_for_device(data_root: &str, dev_slug: &str) -> String {
    if let Some(override_sock) = env_nonempty("ONIX_IOS_SIMHID_SOCK") {
        return override_sock;
    }
    let cands = [
        format!("{data_root}/var/device-a64-{dev_slug}/data/simhid.sock"),
        format!("{data_root}/devices/{dev_slug}/simhid.sock"),
        format!("{data_root}/var/device-a64-{dev_slug}/simhid.sock"),
    ];
    for cand in &cands {
        if is_socket_or_symlink(Path::new(cand)) {
            return cand.clone();
        }
    }
    cands[0].clone()
}

#[must_use]
pub fn format_local_timestamp() -> String {
    let now = unsafe { libc::time(std::ptr::null_mut()) };
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe {
        libc::localtime_r(&now, &mut tm);
    }
    format!(
        "{:04}{:02}{:02}-{:02}{:02}{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    )
}

#[derive(Debug, Clone)]
pub struct ResolvedApp {
    pub query: String,
    pub bundle_id: String,
    pub name: String,
    pub source: String,
}

impl ResolvedApp {
    #[must_use]
    pub fn to_json_value(&self) -> Value {
        json!({
            "ok": true,
            "query": self.query,
            "bundle_id": self.bundle_id,
            "name": self.name,
            "source": self.source,
        })
    }
}

const BUILTIN_APPS: &[(&str, &str, &str)] = &[
    ("settings", "com.apple.Preferences", "Settings"),
    ("preferences", "com.apple.Preferences", "Settings"),
    ("safari", "com.apple.mobilesafari", "Safari"),
    ("browser", "com.apple.mobilesafari", "Safari"),
    ("maps", "com.apple.Maps", "Maps"),
    ("files", "com.apple.DocumentsApp", "Files"),
    ("photos", "com.apple.mobileslideshow", "Photos"),
    ("calendar", "com.apple.mobilecal", "Calendar"),
    ("contacts", "com.apple.MobileAddressBook", "Contacts"),
    ("reminders", "com.apple.reminders", "Reminders"),
    ("news", "com.apple.news", "News"),
    ("health", "com.apple.Health", "Health"),
    ("wallet", "com.apple.Passbook", "Wallet"),
    ("messages", "com.apple.MobileSMS", "Messages"),
    ("shortcuts", "com.apple.shortcuts", "Shortcuts"),
    ("watch", "com.apple.Bridge", "Watch"),
    ("camera", "com.apple.camera", "Camera"),
    ("clock", "com.apple.mobiletimer", "Clock"),
    ("notes", "com.apple.mobilenotes", "Notes"),
];

fn is_reverse_dns_bundle_id(q: &str) -> bool {
    let mut parts = q.split('.');
    let mut count = 0usize;
    for part in &mut parts {
        if part.is_empty()
            || !part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            return false;
        }
        count += 1;
    }
    count >= 2
}

type ListAppsResult = Result<Option<(Map<String, Value>, String)>, ExitError>;
type AppMatchScore = (u8, u8, usize, String);

fn load_listapps_data(
    cfg: &EnvConfig,
    listapps_file: &str,
    dev_slug: &str,
    allow_live: bool,
) -> ListAppsResult {
    if !listapps_file.is_empty() {
        let raw = fs::read_to_string(listapps_file).map_err(|e| {
            ExitError::new(
                1,
                format!("onix-ios: failed to read --listapps-json {listapps_file}: {e}"),
            )
        })?;
        let val: Value = serde_json::from_str(&raw).map_err(|e| {
            ExitError::new(
                1,
                format!("onix-ios: failed to read --listapps-json {listapps_file}: {e}"),
            )
        })?;
        let Some(obj) = val.as_object() else {
            return Err(ExitError::new(
                1,
                "onix-ios: --listapps-json must contain a JSON object keyed by bundle ID",
            ));
        };
        return Ok(Some((obj.clone(), "listapps".to_string())));
    }

    let cache_dir = format!("{}/onix-ios", resolve_xdg_cache_home());
    let cache_path = format!("{cache_dir}/listapps-{dev_slug}.json");
    if Path::new(&cache_path).is_file()
        && let Ok(raw) = fs::read_to_string(&cache_path)
        && let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(&raw)
    {
        return Ok(Some((obj, "listapps-cache".to_string())));
    }

    if allow_live && let Some(x86sim_bin) = resolve_tool_bin(&cfg.x86sim_bin, "x86sim") {
        let data_root = resolve_data_root();
        let dev_dir = format!("{data_root}/var/device-a64-{dev_slug}");
        if Path::new(&dev_dir).is_dir()
            && let Ok(out) = Command::new(&x86sim_bin)
                .args(["x86sim", "--phone", dev_slug, "listapps", "--json"])
                .output()
            && out.status.success()
        {
            let stdout = String::from_utf8_lossy(&out.stdout);
            if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(stdout.trim()) {
                let _ = fs::create_dir_all(&cache_dir);
                let tmp = format!("{cache_path}.tmp.{}", std::process::id());
                if let Ok(serialized) = serde_json::to_string(&obj)
                    && fs::write(&tmp, serialized).is_ok()
                {
                    let _ = fs::rename(&tmp, &cache_path);
                }
                return Ok(Some((obj, "listapps".to_string())));
            }
        }
    }
    Ok(None)
}

pub fn resolve_app_name(
    cfg: &EnvConfig,
    query: &str,
    listapps_file: &str,
    dev_slug: &str,
) -> Result<ResolvedApp, ExitError> {
    let q = query.trim();
    if q.is_empty() {
        return Err(ExitError::new(2, "onix-ios: empty app query"));
    }
    let q_low = q.to_ascii_lowercase();

    let mut builtin_by_bundle: HashMap<String, (&str, &str)> = HashMap::new();
    for &(_alias, bid, title) in BUILTIN_APPS {
        builtin_by_bundle
            .entry(bid.to_ascii_lowercase())
            .or_insert((bid, title));
    }

    // 1. Reverse-DNS bundle ID passthrough (*.*)
    if is_reverse_dns_bundle_id(q) {
        let mut friendly: Option<String> = None;
        if !listapps_file.is_empty()
            && let Some((apps_data, _)) = load_listapps_data(cfg, listapps_file, dev_slug, false)?
        {
            let info = apps_data.get(q).and_then(Value::as_object).or_else(|| {
                apps_data
                    .iter()
                    .find(|(k, v)| k.eq_ignore_ascii_case(q) && v.is_object())
                    .and_then(|(_, v)| v.as_object())
            });
            if let Some(info) = info {
                let disp = info
                    .get("CFBundleDisplayName")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim();
                let bname = info
                    .get("CFBundleName")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim();
                if !disp.is_empty() {
                    friendly = Some(disp.to_string());
                } else if !bname.is_empty() {
                    friendly = Some(bname.to_string());
                }
            }
        }
        if friendly.is_none()
            && let Some(&(_, title)) = builtin_by_bundle.get(&q_low)
        {
            friendly = Some(title.to_string());
        }
        return Ok(ResolvedApp {
            query: q.to_string(),
            bundle_id: q.to_string(),
            name: friendly.unwrap_or_else(|| q.to_string()),
            source: "bundle-id".to_string(),
        });
    }

    // 2. Built-in well-known iPadOS/iOS app names (case-insensitive)
    for &(alias, bid, title) in BUILTIN_APPS {
        if alias == q_low {
            return Ok(ResolvedApp {
                query: q.to_string(),
                bundle_id: bid.to_string(),
                name: title.to_string(),
                source: "builtin".to_string(),
            });
        }
    }

    // 3. Dynamic lookup against listapps JSON (explicit file, cache, or live simulator)
    if let Some((apps_data, src)) = load_listapps_data(cfg, listapps_file, dev_slug, true)? {
        let mut best: Option<(AppMatchScore, String, String)> = None;
        for (bid, val) in &apps_data {
            let Some(info) = val.as_object() else {
                continue;
            };
            let disp = info
                .get("CFBundleDisplayName")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            let bname = info
                .get("CFBundleName")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            let title = if !disp.is_empty() {
                disp
            } else if !bname.is_empty() {
                bname
            } else {
                bid.as_str()
            };
            let app_type = info
                .get("ApplicationType")
                .and_then(Value::as_str)
                .unwrap_or("");
            let is_user: u8 = if app_type == "User" {
                0
            } else if app_type == "Hidden" {
                2
            } else {
                1
            };

            let disp_low = disp.to_ascii_lowercase();
            let bname_low = bname.to_ascii_lowercase();
            let bid_low = bid.to_ascii_lowercase();

            let rank = if disp_low == q_low || bname_low == q_low {
                Some(0u8)
            } else if bid_low == q_low {
                Some(1u8)
            } else if disp_low.contains(&q_low) || bname_low.contains(&q_low) {
                Some(2u8)
            } else if bid_low.contains(&q_low) {
                Some(3u8)
            } else {
                None
            };
            let Some(rank) = rank else {
                continue;
            };
            let score = (rank, is_user, title.len(), bid_low);
            let better = match &best {
                None => true,
                Some((best_score, _, _)) => score < *best_score,
            };
            if better {
                best = Some((score, bid.clone(), title.to_string()));
            }
        }
        if let Some((_, bid, title)) = best {
            return Ok(ResolvedApp {
                query: q.to_string(),
                bundle_id: bid,
                name: title,
                source: src,
            });
        }
    }

    Err(ExitError::new(
        1,
        format!(
            "onix-ios: could not resolve app '{q}' (pass a reverse-DNS bundle ID, a well-known name like Safari/Settings/Maps, or --listapps-json)"
        ),
    ))
}

#[must_use]
pub fn usage_text() -> &'static str {
    r#"Usage:
  onix-ios [OPTIONS]
  onix-ios open <APP_NAME_OR_BUNDLE_ID> [OPTIONS]
  onix-ios resolve-app <QUERY> [--listapps-json <FILE>] [--device <NAME>]
  onix-ios run-ipa <PATH.ipa> [OPTIONS]
  onix-ios install-desktop --app <BUNDLE_ID> --name <NAME> [OPTIONS]
  onix-ios sync-desktop [OPTIONS]
  onix-ios install-mime-handlers [OPTIONS]
  onix-ios handle-drop [--device <NAME>] [--app <BUNDLE_ID>] [--dry-run] <FILE>
  onix-ios handle-screenshot [--clipboard] [--output-dir <DIR>] [--dry-run] <PNG_PATH>
  onix-ios build-app <SOURCE_DIR_OR_GIT_URL> [OPTIONS]
  onix-ios snapshot <save|restore|list|diff|clone|delete> [ARGS...]
  onix-ios inspect <PATH.app>
  onix-ios faceid [match|fail|enroll|unenroll] [--device <DEV>] [--dry-run]
  onix-ios location (<LAT> <LON> | clear) [--device <DEV>] [--dry-run]
  onix-ios theme <dark|light> [--device <DEV>] [--dry-run]
  onix-ios push <BUNDLE_ID> --title <T> --body <B> [--badge <N>] [--device <DEV>] [--dry-run]
  onix-ios screenshot [--device <DEV>] [--output <PATH>] [--clipboard] [--trim-chrome] [--crop <X,Y,W,H>] [--rotate <DEG>] [--dry-run]
  onix-ios palette [--device <DEV>] [--app <BUNDLE_ID>] [--list-actions] [--choose <ACTION>] [--dry-run]
  onix-ios mcp [--device <DEV>] [--backend semantic|auto|x86sim|darwin-ctl] [--dry-run]
  onix-ios ax <tree|find|click|type|wait|diff|status|hinge|display-out> [ARGS...]
  onix-ios store [ARGS...]
  onix-ios audio [ARGS...]
  onix-ios camera [ARGS...]
  onix-ios fold [--device <DEV>] [--profile <NAME>] [--dry-run]
  onix-ios unfold [--device <DEV>] [--profile <NAME>] [--dry-run]
  onix-ios hinge <DEG> [MS] [--device <DEV>] [--profile <NAME>] [--dry-run]
  onix-ios display-out <enable|disable|open|status> [OPTIONS]
  onix-ios catalog <list|search|info|install|install-github|scaffold-demo> [ARGS...]
  onix-ios display <serve|client|...> [ARGS...]

Unified cross-architecture iOS launcher on NixOS/Linux (`x86_64-linux` via `x86sim`,
`aarch64-linux` via `vphone`/`qemu-sptm`, and `remote-mac` via SSH). On x86_64-linux
with `x86sim`, automatically raises ulimit -n to 65536, seeds open-source
SimulatorHID.framework when no BYO Xcode.xip applesim exists, fetches the public
iOS 27.2 runtime if missing, creates & boots the device, and opens a native Wayland
window (direct zero-copy SFBR, pure Wayland+DMA-BUF `onix-ios-window-wl`, or
Python surface bridge / browser stream).

Options:
  --backend <auto|x86sim|vphone|remote-mac>
                             Backend selection (default: auto)
  --remote-host <HOST>       SSH host for remote-mac backend (e.g. cproof-brittonr; implies --backend remote-mac)
  --vphone-socket <PATH>     Local vphone onix-ios-window-v1 Unix socket path
  --qmp-sock <PATH>          QEMU QMP Unix socket path for vphone backend (auto-starts onix-vphone-surface-bridge)
  --vphoned-vsock <CID:PORT> Optional vphoned AF_VSOCK address (e.g. 3:1339) for vphone app launch
  --vphoned-unix <PATH>      Optional vphoned Unix socket path for vphone app launch
  --wayland                  Force native Wayland window (onix-ios-window)
  --wayland-native           Prefer pure Wayland + DMA-BUF client (onix-ios-window-wl, zero SDL2)
  --no-wayland-native        Use default SDL2 Wayland window client (onix-ios-window)
  --seamless                 Enable seamless Wayland app mode (default for app launches like 'open <App>'; implies --wayland-native, --audio, app_id=dev.onixos.ios.<bid>, --trim-chrome, --decoration ssd, --auto-close-on-exit, --native-cursor-shape, --primary-selection, --frontmost-file, --drop-dir; env: ONIX_IOS_SEAMLESS=1|0)
  --no-seamless              Disable seamless Wayland app mode (overrides default and ONIX_IOS_SEAMLESS=1)
  --display-ctl-sock <PATH>  Unix socket for live onix-ios-display-ctl / SIMFB_CTRL_SOCK arbitrary resize (explicit, $ONIX_IOS_DISPLAY_CTL_SOCK, or auto-attached for Display 0 when patched SimFramebuffer + libonix_display_reflow.dylib are active)
  --live-reflow              Inject libonix_display_reflow.dylib via X86SIM_INSERT and auto-attach Display 0 simfb-ctrl.sock for zero-restart arbitrary-WxH UIKit reflow (default: ON when shim is available; env: ONIX_IOS_LIVE_REFLOW=1|0)
  --no-live-reflow           Disable libonix_display_reflow.dylib injection & Display 0 live reflow
  --min-display-scale <F>    Minimum backing scale sent to display-ctl (default: 2 when Display 0 live reflow auto-attaches)
  --audio                    Auto-attach PipeWire CoreAudio tap bridge (simaudio-tap.sock via onix-ios-hw-bridge; default ON in --seamless; env: ONIX_IOS_AUDIO=1|0, ONIX_IOS_AUDIO_TAP_SOCK)
  --no-audio                 Disable PipeWire CoreAudio tap bridge auto-attach (overrides --seamless / ONIX_IOS_AUDIO=1)
  --decoration <ssd|csd|auto>
                             Wayland decoration preference (default in --seamless: ssd)
  --curtain-bg <RRGGBB>      Hex RGB backdrop color for App-Only Curtain (default: 1e1e2e)
  --frontmost-file <PATH>    Override frontmost app bundle ID file path
  --icon-file <PATH>         Override Wayland toplevel icon file (.png, .ppm, or .pam)
  --drop-dir <DIR>           Override Wayland drag-and-drop staging inbox directory
  --activation-token <TOKEN> Override Wayland xdg-activation-v1 focus token (default: $XDG_ACTIVATION_TOKEN)
  --auto-close-on-exit       Auto-close Wayland window when target app exits to SpringBoard
  --no-auto-close-on-exit    Disable auto-close on exit
  --native-cursor-shape      Use wp-cursor-shape-v1 native Linux cursor shapes
  --no-native-cursor-shape   Disable wp-cursor-shape-v1 native Linux cursor shapes
  --primary-selection        Enable zwp-primary-selection-v1 middle-click paste
  --no-primary-selection     Disable zwp-primary-selection-v1 middle-click paste
  --serve [PORT]             Stream interactive iOS UI in browser (default port: 8080)
  --serve-kiosk [PORT]       Stream cropped frameless single-app UI in browser (default port: 8085)
  --serve-host <ADDR>        Bind address for --serve / --serve-kiosk (default: 0.0.0.0)
  --device <NAME>            Device name (default: onix-ipad)
  --profile <NAME>           Named isolated profile (derives device profile-<name> and title suffix "[<NAME>]")
  --isolated                 Derive isolated per-app device slug (app-<sanitized-bundle-id>)
  --borderless               Open Wayland window without titlebar/decorations (tiling WM / PiP)
  --always-on-top            Keep Wayland window floating above other windows
  --fullscreen               Start Wayland window in borderless fullscreen
  --opacity <0.1..1.0>       Set Wayland window opacity in (0, 1]
  --model <MODEL>            Device model when creating (default: "iPad Pro 11-inch (M5)")
  --ipad                     Use default iPad preset (onix-ipad, "iPad Pro 11-inch (M5)", 834x1100)
  --iphone                   Use iPhone preset (onix-iphone, "iPhone 17 Pro", 430x932)
  --duo                      Use iPhone Duo foldable preset (onix-duo, "iPhone Duo"; auto-enables --duo-auto-fold with --wayland-native)
  --duo-auto-fold            Enable automatic fold/unfold + dual SFBR ring hot-swap on resize
  --no-duo-auto-fold         Disable automatic Duo fold/unfold on resize
  --landscape                Landscape orientation (swaps default window WxH, rotates portrait frames)
  --stretch                  Stretch frame to fill Wayland window (disables default aspect-preserving fit)
  --no-stretch               Preserve aspect ratio with backdrop padding & exact pointer/touch remap (default)
  --rotate <0|90|180|270>    Explicit clockwise display rotation in degrees (overrides --landscape)
  --direct-sfbr              Zero-copy C SFBR ring inside onix-ios-window (default when supported)
  --via-bridge               Force out-of-process Python surface bridge instead of direct SFBR
  --input-mode <auto|pointer|touch>
                             Input mode: auto (pointer on iPad, touch on iPhone), pointer, or touch
  --hide-host-cursor         Hide Linux host cursor inside pointer-mode window (default ON in pointer mode)
  --show-host-cursor         Keep Linux host cursor visible inside window
  --gamepad                  Enable native SDL2 gamepad forwarding to simhid.sock (default: ON)
  --no-gamepad               Disable native gamepad forwarding
  --dynamic-resize           Enable arbitrary dynamic window resize forwarding
  --no-dynamic-resize        Disable arbitrary dynamic window resize forwarding (default)
  --splash                   Show instant LaunchScreen splash before frame 1 (default ON with --app on Wayland)
  --no-splash                Disable instant LaunchScreen splash
  --splash-icon <PATH>       Override LaunchScreen splash icon (.png or .ppm)
  --splash-text <TEXT>       Override LaunchScreen splash caption (default: "Opening <Title>...")
  --hwkb                     Attach hardware keyboard over simhid.sock (default ON in pointer mode)
  --no-hwkb                  Do not attach hardware keyboard (show software keyboard)
  --auto-orientation         Sync iOS orientation dynamically when Wayland window is resized
  --no-auto-orientation      Disable dynamic resize orientation sync (default)
  --shared-dir <DIR>         Expose Linux host folder into iPadOS Files/Downloads as Linux-Files
  --no-shared-dir            Disable automatic $HOME/iPad-Files host folder symlink
  --open-arg [URI_OR_PATH]   Open URL scheme (via openurl) or file:// / local path (via handle-drop)
  --region-file <JSON>       Multi-window scene region JSON (uses surface-bridge / web-kiosk)
  --scene-id <ID>            Scene identifier inside --region-file (defaults to --app if set)
  --ctrl-as-cmd              Map Linux Ctrl to iOS Cmd (default: ON)
  --no-ctrl-as-cmd           Keep Linux Ctrl mapped to iOS Ctrl
  --clipboard-sync           Enable bidirectional Wayland <-> iOS clipboard sync (default ON on Wayland)
  --no-clipboard-sync        Disable bidirectional clipboard sync
  --preset <full|lean|minimal>
                             Apply x86sim device feature preset before booting
  --runtime <BUILD>          Runtime build to fetch if none installed (default: 24B8117)
  --app <BUNDLE_ID>          Launch a single iOS app and bind Wayland app_id (alias: --bundle-id)
  --bundle-id <BUNDLE_ID>    Alias for --app
  --app-id <ID>              Override Wayland xdg_toplevel app_id
  --app-wait <SECS>          Max seconds to wait for --app to become frontmost (default: 20)
  --url <URL>                Open deep-link URL inside the simulator after boot
  --install <PATH>           Install .app/.ipa/archive into the target device
  --uninstall <BUNDLE_ID>    Uninstall bundle ID from the target device and exit
  --list-apps                List installed apps on the target device and exit
  --json                     Emit JSON output for --list-apps
  --trim-chrome              Trim iOS status bar and home indicator chrome
  --crop <X,Y,W,H>           Explicit source pixel crop rectangle (positive W, H)
  --kiosk[=close|refocus]    Single-app kiosk mode (requires --app; default: close)
  --terminate-on-exit        Terminate --app inside the simulator when the window exits
  --fps <N>                  Wayland / kiosk bridge FPS (default: 60)
  --width <PX>               Initial Wayland window width (default: 834, or 1100 in --landscape)
  --height <PX>              Initial Wayland window height (default: 1100, or 834 in --landscape)
  --title <TEXT>             Window / page title (defaults to --app or "iOS (<device>)")
  --wait <SECS>              Max seconds to wait for device readiness (default: 90)
  --wait-home-visual         Use legacy visual `x86sim wait home` check instead of fast openurl+ring readiness
  --no-wait                  Do not wait for readiness or app foreground before attaching
  --stop                     Stop the running device and exit
  --stop-on-exit             Stop the simulator when the window/server closes
  --status                   Print JSON status of runtime, device, ring, HID, and app state
  --dry-run                  Print resolved JSON execution plan without booting
  --headless-verify <N>      Headless Wayland bridge verify (decode N frames)
  --summary-file <PATH>      Summary JSON path for --headless-verify
  -h, --help                 Show this help

install-desktop options:
  --app <BUNDLE_ID>          iOS bundle ID (required; alias: --bundle-id)
  --name <NAME>              Desktop launcher display name (required)
  --icon <ICON>              Desktop icon name or path (default: application-x-executable)
  --device <NAME>            Explicit simulator device name
  --profile <NAME>           Include --profile <NAME> in Exec= (isolated profile launcher)
  --isolated                 Include --isolated in Exec=
  --borderless               Include --borderless in Exec=
  --always-on-top            Include --always-on-top in Exec=
  --fullscreen               Include --fullscreen in Exec=
  --opacity <0.1..1.0>       Include --opacity <F> in Exec=
  --trim-chrome              Include --trim-chrome in Exec=
  --crop <X,Y,W,H>           Include --crop <X,Y,W,H> in Exec=
  --landscape                Include --landscape in Exec=
  --rotate <0|90|180|270>    Include --rotate <DEG> in Exec=
  --input-mode <auto|pointer|touch>
                             Include --input-mode <MODE> in Exec=
  --auto-orientation         Include --auto-orientation in Exec=
  --shared-dir <DIR>         Include --shared-dir <DIR> in Exec=
  --kiosk[=close|refocus]    Include --kiosk / --kiosk=<mode> in Exec=
  --url <URL>                Include --url <URL> in Exec=
  --mime-types <LIST>        Comma/semicolon-separated MIME types / x-scheme-handler/* (adds MimeType= and --open-arg %u)
  --terminate-on-exit        Include --terminate-on-exit in Exec=
  --seamless                 Emit seamless Wayland .desktop (StartupWMClass=dev.onixos.ios.<bid>, --seamless in Exec=)
  --no-seamless              Emit legacy .desktop format
  --output-dir <DIR>         Output directory (default: ${XDG_DATA_HOME:-$HOME/.local/share}/applications)
  --exec-bin <PATH>          Path to onix-ios written into Exec=

sync-desktop options:
  --device <NAME>            Simulator device name (default: onix-ipad)
  --output-dir <DIR>         Desktop entry directory (default: ${XDG_DATA_HOME:-$HOME/.local/share}/applications)
  --icon-dir <DIR>           Extracted PNG icon directory (default: ~/.local/share/icons/hicolor/256x256/apps in --seamless, else ~/.local/share/icons/onix-ios)
  --seamless                 Generate seamless Wayland .desktop entries (StartupWMClass=dev.onixos.ios.<bid>, Exec=... open <bid> --seamless %u, X-GNOME-UsesNotifications=true; default on Wayland when no legacy flags are passed)
  --no-seamless              Generate legacy .desktop entries even on Wayland
  --apps <ID1,ID2,...>       Comma-separated bundle IDs to sync
  --include-system           Include all non-hidden system apps (default: user + curated Apple apps)
  --trim-chrome              Include --trim-chrome in generated Exec=
  --crop <X,Y,W,H>           Include --crop <X,Y,W,H> in generated Exec=
  --kiosk[=close|refocus]    Include --kiosk / --kiosk=<mode> in generated Exec=
  --landscape                Include --landscape in generated Exec=
  --input-mode <auto|pointer|touch>
                             Include --input-mode <MODE> in generated Exec=
  --auto-orientation         Include --auto-orientation in generated Exec=
  --shared-dir <DIR>         Include --shared-dir <DIR> in generated Exec=
  --isolated                 Include --isolated in generated Exec=
  --terminate-on-exit        Include --terminate-on-exit in generated Exec=
  --listapps-json <FILE>     Read listapps JSON from file instead of querying a live simulator
  --exec-bin <PATH>          Path to onix-ios written into Exec=
  --dry-run                  Print JSON plan without writing icons or .desktop files

install-mime-handlers options:
  --output-dir <DIR>         Desktop entry directory (default: ${XDG_DATA_HOME:-$HOME/.local/share}/applications)
  --mime-dir <DIR>           XDG MIME directory (default: ${XDG_DATA_HOME:-$HOME/.local/share}/mime)
  --device <NAME>            Optional simulator device name for .ipa install Exec=
  --exec-bin <PATH>          Path to onix-ios written into Exec=

handle-drop options:
  --device <NAME>            Target simulator device (default: onix-ipad)
  --app <BUNDLE_ID>          Target app bundle ID for non-media document drops
  --dry-run                  Print JSON drop routing plan without modifying simulator
  <FILE>                     File path dropped onto the iOS window

build-app options:
  <SOURCE_DIR_OR_GIT_URL>    Local Swift/iOS project directory or Git URL
  --device <NAME>            Target simulator device (default: onix-ipad)
  --scheme <NAME>            Xcode/Swift Build scheme (sets XCODE_SCHEME)
  --configuration <debug|release>
                             Build configuration (default: debug)
  --install / --no-install   Install built .app into target device (default: ON)
  --run                      Launch built app with --trim-chrome after install
  --landscape                Pass --landscape when launching with --run
  --dry-run                  Print JSON build plan without cloning or compiling
"#
}

#[cfg(test)]
thread_local! {
    static TEST_STDOUT: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub fn with_captured_stdout<R>(f: impl FnOnce() -> R) -> (R, String) {
    TEST_STDOUT.with(|cell| {
        *cell.borrow_mut() = Some(String::new());
    });
    let res = f();
    let captured = TEST_STDOUT.with(|cell| cell.borrow_mut().take().unwrap_or_default());
    (res, captured)
}

pub fn print_out(text: &str) {
    #[cfg(test)]
    {
        let captured = TEST_STDOUT.with(|cell| {
            if let Some(ref mut buf) = *cell.borrow_mut() {
                buf.push_str(text);
                true
            } else {
                false
            }
        });
        if captured {
            return;
        }
    }
    print!("{text}");
}

pub fn print_json(val: &Value) {
    let mut s = serde_json::to_string_pretty(val).unwrap_or_default();
    s.push('\n');
    print_out(&s);
}

pub fn print_usage_stdout() {
    print_out(usage_text());
}

pub fn print_usage_stderr() {
    eprint!("{}", usage_text());
}
