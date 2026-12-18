// SPDX-License-Identifier: Apache-2.0
//! Common constants, domain error type, and pure filesystem/shell/string helpers.

use serde_json::Value;
use std::env;
use std::fmt;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub const VERSION: &str = "0.3.0";
pub const CATALOG_SCHEMA: &str = "onix-ios-catalog-v1";
pub const DEFAULT_DEVICE: &str = "onix-ipad";
pub const DEFAULT_IOS_VERSION: &str = "17.0";
pub const DEFAULT_TARGET_TRIPLE: &str = "arm64-apple-ios17.0-simulator";
pub const DIRECT_SURFACE_PROTOCOL: &str = "onix-direct-surface-v1";

#[derive(Debug, Clone)]
pub struct CatalogError {
    pub message: String,
    pub exit_code: i32,
    pub details: Option<Value>,
}

impl CatalogError {
    pub fn new(message: impl Into<String>, exit_code: i32) -> Self {
        Self {
            message: message.into(),
            exit_code,
            details: None,
        }
    }

    pub fn with_details(message: impl Into<String>, exit_code: i32, details: Value) -> Self {
        Self {
            message: message.into(),
            exit_code,
            details: Some(details),
        }
    }
}

impl fmt::Display for CatalogError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for CatalogError {}

/// Compute an absolute normalized path without requiring the target to exist
/// (mirrors Python `os.path.abspath`).
pub fn abs_path(path: impl AsRef<Path>) -> PathBuf {
    let p = path.as_ref();
    let joined = if p.is_absolute() {
        p.to_path_buf()
    } else {
        env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("/"))
            .join(p)
    };
    normalize_path(&joined)
}

/// Lexically normalize `.` and `..` components without touching the filesystem.
pub fn normalize_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(pre) => out.push(pre.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() && !path.is_absolute() {
                    out.push("..");
                }
            }
            Component::Normal(seg) => out.push(seg),
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}

/// Resolve user home directory from `HOME` environment variable.
pub fn home_dir() -> PathBuf {
    env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

/// Compute relative path string from `base` to `path` (assumes `path` is under `base`).
pub fn rel_path_str(path: &Path, base: &Path) -> String {
    if let Ok(rel) = path.strip_prefix(base) {
        let s = rel.to_string_lossy().into_owned();
        if s.is_empty() {
            ".".to_string()
        } else {
            s
        }
    } else {
        path.to_string_lossy().into_owned()
    }
}

/// POSIX shell quoting matching Python `shlex.quote`.
pub fn shell_quote(s: &str) -> String {
    if s.is_empty() {
        return "''".to_string();
    }
    let safe = s.bytes().all(|b| {
        b.is_ascii_alphanumeric()
            || matches!(b, b'_' | b'@' | b'%' | b'+' | b'=' | b':' | b',' | b'.' | b'/' | b'-')
    });
    if safe {
        s.to_string()
    } else {
        let escaped = s.replace('\'', "'\"'\"'");
        format!("'{escaped}'")
    }
}

/// Join command arguments with POSIX shell quoting for display.
pub fn shell_join(args: &[String]) -> String {
    args.iter()
        .map(|a| shell_quote(a))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Check if a file exists and has any executable bit set.
pub fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    match fs::metadata(path) {
        Ok(meta) => meta.is_file() && (meta.permissions().mode() & 0o111 != 0),
        Err(_) => false,
    }
}

/// Locate an executable on `PATH` (mirrors Python `shutil.which`).
pub fn which(name: &str) -> Option<String> {
    if name.is_empty() {
        return None;
    }
    let p = Path::new(name);
    if p.components().count() > 1 || p.is_absolute() {
        return if is_executable_file(p) {
            Some(name.to_string())
        } else {
            None
        };
    }
    let path_var = env::var_os("PATH")?;
    for dir in env::split_paths(&path_var) {
        let cand = dir.join(name);
        if is_executable_file(&cand) {
            return Some(cand.to_string_lossy().into_owned());
        }
    }
    None
}

/// Resolve an explicit binary override or search candidate executable names on `PATH`.
pub fn resolve_tool(explicit: Option<&str>, names: &[&str]) -> Option<String> {
    if let Some(exp) = explicit {
        let p = Path::new(exp);
        if is_executable_file(p) {
            return Some(abs_path(p).to_string_lossy().into_owned());
        }
        return which(exp);
    }
    for nm in names {
        if let Some(found) = which(nm) {
            return Some(found);
        }
    }
    None
}

pub fn resolve_onix_ios_bin(explicit: Option<&str>) -> String {
    if let Some(exp) = explicit.filter(|s| !s.is_empty()) {
        return exp.to_string();
    }
    if let Ok(env_bin) = env::var("ONIX_IOS_BIN")
        && !env_bin.is_empty()
    {
        return env_bin;
    }
    which("onix-ios").unwrap_or_else(|| "onix-ios".to_string())
}

pub fn resolve_snapshot_bin(explicit: Option<&str>) -> String {
    if let Some(exp) = explicit.filter(|s| !s.is_empty()) {
        return exp.to_string();
    }
    if let Ok(env_bin) = env::var("ONIX_IOS_SNAPSHOT_BIN")
        && !env_bin.is_empty()
    {
        return env_bin;
    }
    which("onix-ios-snapshot").unwrap_or_else(|| "onix-ios-snapshot".to_string())
}

/// Sanitize a raw name into a valid Swift identifier (mirrors `_sanitize_swift_ident`).
pub fn sanitize_swift_ident(raw: &str) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut cur = String::new();
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            cur.push(ch);
        } else if !cur.is_empty() {
            parts.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        parts.push(cur);
    }
    if parts.is_empty() {
        return "SwiftHelloiPad".to_string();
    }
    let mut ident = if parts.len() > 1 {
        let mut s = String::new();
        for p in parts {
            let mut chars = p.chars();
            if let Some(first) = chars.next() {
                s.push(first.to_ascii_uppercase());
                s.push_str(chars.as_str());
            }
        }
        s
    } else {
        parts.remove(0)
    };
    if ident.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        ident.insert_str(0, "App");
    }
    ident
}

/// Truncate a string to at most `width` display characters with `...` ellipsis.
pub fn clip(text: &str, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    let char_count = text.chars().count();
    if char_count <= width {
        return text.to_string();
    }
    if width <= 3 {
        return text.chars().take(width).collect();
    }
    let mut s: String = text.chars().take(width - 3).collect();
    s.push_str("...");
    s
}

/// Pad a string on the right with spaces to reach `width` characters.
pub fn ljust(text: &str, width: usize) -> String {
    let count = text.chars().count();
    if count >= width {
        text.to_string()
    } else {
        let mut s = String::with_capacity(text.len() + (width - count));
        s.push_str(text);
        for _ in 0..(width - count) {
            s.push(' ');
        }
        s
    }
}

/// Shell-style wildcard matching supporting `*`, `?`, and `[...]` character classes
/// (mirrors Python `fnmatch.fnmatchcase`).
pub fn wildcard_match(text: &str, pattern: &str) -> bool {
    let t: Vec<char> = text.chars().collect();
    let p: Vec<char> = pattern.chars().collect();
    wildcard_match_slice(&t, &p)
}

fn wildcard_match_slice(t: &[char], p: &[char]) -> bool {
    let (mut ti, mut pi) = (0usize, 0usize);
    let mut star_pi: Option<usize> = None;
    let mut star_ti: usize = 0;

    while ti < t.len() {
        if pi < p.len() && p[pi] == '*' {
            star_pi = Some(pi);
            star_ti = ti;
            pi += 1;
        } else if pi < p.len() && p[pi] == '?' {
            ti += 1;
            pi += 1;
        } else if pi < p.len() && p[pi] == '[' {
            if let Some((matched, next_pi)) = match_char_class(t[ti], p, pi) {
                if matched {
                    ti += 1;
                    pi = next_pi;
                    continue;
                }
            } else if t[ti] == '[' {
                ti += 1;
                pi += 1;
                continue;
            }
            if let Some(sp) = star_pi {
                star_ti += 1;
                ti = star_ti;
                pi = sp + 1;
            } else {
                return false;
            }
        } else if pi < p.len() && p[pi] == t[ti] {
            ti += 1;
            pi += 1;
        } else if let Some(sp) = star_pi {
            star_ti += 1;
            ti = star_ti;
            pi = sp + 1;
        } else {
            return false;
        }
    }

    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn match_char_class(ch: char, p: &[char], start: usize) -> Option<(bool, usize)> {
    let mut i = start + 1;
    if i >= p.len() {
        return None;
    }
    let negated = p[i] == '!' || p[i] == '^';
    if negated {
        i += 1;
    }
    if i < p.len() && p[i] == ']' {
        i += 1;
    }
    let mut end = i;
    while end < p.len() && p[end] != ']' {
        end += 1;
    }
    if end >= p.len() {
        return None;
    }
    let body_start = if negated { start + 2 } else { start + 1 };
    let body = &p[body_start..end];
    let mut matched = false;
    let mut k = 0;
    while k < body.len() {
        if k + 2 < body.len() && body[k + 1] == '-' {
            if ch >= body[k] && ch <= body[k + 2] {
                matched = true;
                break;
            }
            k += 3;
        } else {
            if ch == body[k] {
                matched = true;
                break;
            }
            k += 1;
        }
    }
    Some((if negated { !matched } else { matched }, end + 1))
}

/// Expand filesystem glob patterns containing `*`, `?`, or `[...]` in path segments.
pub fn glob_paths(pattern: &str) -> Vec<PathBuf> {
    let p = Path::new(pattern);
    let mut prefix = PathBuf::new();
    let mut rest: Vec<String> = Vec::new();
    let mut found_wild = false;

    for comp in p.components() {
        match comp {
            Component::RootDir => {
                if !found_wild {
                    prefix.push(comp.as_os_str());
                }
            }
            Component::Prefix(pre) => {
                if !found_wild {
                    prefix.push(pre.as_os_str());
                }
            }
            Component::CurDir => {
                if !found_wild && prefix.as_os_str().is_empty() {
                    prefix.push(".");
                }
            }
            Component::ParentDir => {
                if !found_wild {
                    prefix.push("..");
                } else {
                    rest.push("..".to_string());
                }
            }
            Component::Normal(seg) => {
                let s = seg.to_string_lossy().into_owned();
                if !found_wild && !s.contains('*') && !s.contains('?') && !s.contains('[') {
                    prefix.push(&s);
                } else {
                    found_wild = true;
                    rest.push(s);
                }
            }
        }
    }

    if !found_wild {
        return if prefix.exists() {
            vec![prefix]
        } else {
            Vec::new()
        };
    }

    let mut current = vec![if prefix.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        prefix
    }];

    for seg in rest {
        let mut next = Vec::new();
        let is_wild = seg.contains('*') || seg.contains('?') || seg.contains('[');
        for base in current {
            if !is_wild {
                let cand = base.join(&seg);
                if cand.exists() {
                    next.push(cand);
                }
            } else if let Ok(entries) = fs::read_dir(&base) {
                for entry in entries.flatten() {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    if name.starts_with('.') && !seg.starts_with('.') {
                        continue;
                    }
                    if wildcard_match(&name, &seg) {
                        next.push(entry.path());
                    }
                }
            }
        }
        current = next;
        if current.is_empty() {
            break;
        }
    }
    current.sort();
    current
}

/// RAII temporary directory automatically deleted on Drop.
pub struct TempDir {
    path: PathBuf,
}

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

impl TempDir {
    pub fn new(prefix: &str) -> Result<Self, CatalogError> {
        let base = env::temp_dir();
        let pid = std::process::id();
        for _ in 0..64 {
            let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let ts = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let cand = base.join(format!("{prefix}{pid}-{seq}-{ts}"));
            match fs::create_dir(&cand) {
                Ok(()) => return Ok(Self { path: cand }),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => {
                    return Err(CatalogError::new(
                        format!("Failed to create temporary directory: {e}"),
                        1,
                    ));
                }
            }
        }
        Err(CatalogError::new(
            "Failed to allocate unique temporary directory",
            1,
        ))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_sanitize_swift_ident() {
        assert_eq!(sanitize_swift_ident("DemoApp"), "DemoApp");
        assert_eq!(sanitize_swift_ident("hello-world app"), "HelloWorldApp");
        assert_eq!(sanitize_swift_ident("123demo"), "App123demo");
        assert_eq!(sanitize_swift_ident("---"), "SwiftHelloiPad");
    }

    #[test]
    fn test_wildcard_match() {
        assert!(wildcard_match("UTM-SE.ipa", "*UTM*.ipa"));
        assert!(!wildcard_match("Demo.dmg", "*UTM*.ipa"));
        assert!(wildcard_match("ios-17.4", "ios-*"));
        assert!(wildcard_match("a1b", "a[0-9]b"));
        assert!(!wildcard_match("axb", "a[0-9]b"));
    }

    #[test]
    fn test_shell_quote() {
        assert_eq!(shell_quote("simple-arg"), "simple-arg");
        assert_eq!(shell_quote("has space"), "'has space'");
        assert_eq!(shell_quote("it's"), "'it'\"'\"'s'");
        assert_eq!(shell_quote(""), "''");
    }

    #[test]
    fn test_clip_utf8() {
        assert_eq!(clip("hello", 10), "hello");
        assert_eq!(clip("abcdefghij", 7), "abcd...");
        assert_eq!(clip("─┌┐└┘", 4), "─...");
        assert_eq!(clip("abcdef", 3), "abc");
    }
}
