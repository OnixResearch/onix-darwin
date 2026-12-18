// SPDX-License-Identifier: Apache-2.0

//! Desktop entry installation (`install-desktop`), icon/MIME syncing (`sync-desktop`),
//! `.ipa` MIME handler registration (`install-mime-handlers`), and drag-and-drop
//! routing (`handle-drop`) for `onix-ios`.

use std::collections::HashSet;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use plist::Value as PlistValue;
use serde_json::{json, Value};

use crate::common::{
    desktop_quote, print_json, print_usage_stdout, require_arg, sanitize_desktop_id,
    sanitize_desktop_value, validate_crop, validate_input_mode, validate_opacity, validate_rotate,
    ExitError,
};
use crate::config::{
    find_in_path, resolve_data_root, resolve_self_bin, resolve_xdg_data_home, EnvConfig,
};
use crate::png_icon::decode_or_convert_png;

pub(crate) const CURATED_SYSTEM_APPS: &[&str] = &[
    "com.apple.Preferences",
    "com.apple.mobilesafari",
    "com.apple.DocumentsApp",
    "com.apple.Maps",
    "com.apple.mobileslideshow",
    "com.apple.mobilecal",
    "com.apple.mobilenotes",
    "com.apple.reminders",
    "com.apple.MobileAddressBook",
    "com.apple.shortcuts",
    "com.apple.mobiletimer",
    "com.apple.Passbook",
    "com.apple.Health",
    "com.apple.Fitness",
    "com.apple.freeform",
    "com.apple.journal",
];

fn uti_to_mime(uti: &str) -> Option<&'static str> {
    match uti {
        "public.pdf" | "com.adobe.pdf" => Some("application/pdf"),
        "public.png" => Some("image/png"),
        "public.jpeg" | "public.jpg" => Some("image/jpeg"),
        "public.heic" => Some("image/heic"),
        "public.heif" => Some("image/heif"),
        "com.compuserve.gif" | "public.gif" => Some("image/gif"),
        "org.webmproject.webp" | "public.webp" => Some("image/webp"),
        "public.svg-image" => Some("image/svg+xml"),
        "public.tiff" => Some("image/tiff"),
        "com.microsoft.bmp" => Some("image/bmp"),
        "public.plain-text" | "public.utf8-plain-text" | "public.text" => Some("text/plain"),
        "public.html" => Some("text/html"),
        "public.xhtml" => Some("application/xhtml+xml"),
        "public.xml" => Some("application/xml"),
        "public.json" => Some("application/json"),
        "public.yaml" => Some("application/yaml"),
        "public.comma-separated-values-text" => Some("text/csv"),
        "public.rtf" => Some("application/rtf"),
        "net.daringfireball.markdown" | "public.markdown" => Some("text/markdown"),
        "public.mp4" | "public.mpeg-4" | "public.movie" => Some("video/mp4"),
        "com.apple.quicktime-movie" => Some("video/quicktime"),
        "public.mp3" => Some("audio/mpeg"),
        "public.mpeg-4-audio" => Some("audio/mp4"),
        "com.microsoft.waveform-audio" => Some("audio/wav"),
        "public.zip-archive" | "com.pkware.zip-archive" => Some("application/zip"),
        "public.tar-archive" => Some("application/x-tar"),
        "org.gnu.gnu-zip-archive" => Some("application/gzip"),
        "org.idpf.epub-container" => Some("application/epub+zip"),
        "public.vcard" => Some("text/vcard"),
        "com.apple.ical.ics" | "public.calendar-event" => Some("text/calendar"),
        _ => None,
    }
}

fn ext_to_mime(ext: &str) -> Option<&'static str> {
    match ext {
        "pdf" => Some("application/pdf"),
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "heic" => Some("image/heic"),
        "heif" => Some("image/heif"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        "svg" => Some("image/svg+xml"),
        "tif" | "tiff" => Some("image/tiff"),
        "bmp" => Some("image/bmp"),
        "txt" | "text" | "log" => Some("text/plain"),
        "html" | "htm" => Some("text/html"),
        "xml" => Some("application/xml"),
        "json" => Some("application/json"),
        "yaml" | "yml" => Some("application/yaml"),
        "csv" => Some("text/csv"),
        "rtf" => Some("application/rtf"),
        "md" | "markdown" => Some("text/markdown"),
        "mp4" | "m4v" => Some("video/mp4"),
        "mov" => Some("video/quicktime"),
        "mp3" => Some("audio/mpeg"),
        "m4a" => Some("audio/mp4"),
        "wav" => Some("audio/wav"),
        "zip" => Some("application/zip"),
        "tar" => Some("application/x-tar"),
        "gz" => Some("application/gzip"),
        "epub" => Some("application/epub+zip"),
        "vcf" => Some("text/vcard"),
        "ics" => Some("text/calendar"),
        _ => None,
    }
}

pub(crate) fn dview_to_linux(path: &str) -> String {
    for prefix in ["/private/Volumes/SystemRoot", "/Volumes/SystemRoot"] {
        if let Some(rest) = path.strip_prefix(prefix)
            && rest.starts_with('/')
        {
            return rest.to_string();
        }
    }
    path.to_string()
}

fn is_valid_scheme(sc: &str) -> bool {
    let mut b = sc.bytes();
    let Some(first) = b.next() else {
        return false;
    };
    first.is_ascii_lowercase()
        && b.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'+' | b'.' | b'-'))
}

fn is_valid_mime(mt: &str) -> bool {
    let Some((left, right)) = mt.split_once('/') else {
        return false;
    };
    if left.is_empty() || right.is_empty() || right.contains('/') {
        return false;
    }
    let ok = |s: &str| {
        s.bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'.' | b'+' | b'-'))
    };
    ok(left) && ok(right)
}

fn plist_string_list(val: Option<&PlistValue>) -> Vec<String> {
    match val {
        Some(PlistValue::String(s)) => vec![s.clone()],
        Some(PlistValue::Array(arr)) => arr
            .iter()
            .filter_map(PlistValue::as_string)
            .map(ToString::to_string)
            .collect(),
        _ => Vec::new(),
    }
}

pub fn extract_plist_icon_prefixes(pl: &plist::Dictionary) -> Vec<String> {
    let mut prefixes = Vec::new();
    let mut push_prefix = |raw: &str| {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return;
        }
        let stem = trimmed
            .strip_suffix(".png")
            .or_else(|| trimmed.strip_suffix(".PNG"))
            .unwrap_or(trimmed);
        if !stem.is_empty() && !prefixes.iter().any(|p| p == stem) {
            prefixes.push(stem.to_string());
        }
    };
    for key in ["CFBundleIcons", "CFBundleIcons~ipad"] {
        if let Some(ic) = pl.get(key).and_then(PlistValue::as_dictionary)
            && let Some(prim) = ic
                .get("CFBundlePrimaryIcon")
                .and_then(PlistValue::as_dictionary)
        {
            for s in plist_string_list(prim.get("CFBundleIconFiles")) {
                push_prefix(&s);
            }
            if let Some(name) = prim.get("CFBundleIconName").and_then(PlistValue::as_string) {
                push_prefix(name);
            }
        }
    }
    for key in ["CFBundleIconFiles", "CFBundleIconFiles~ipad"] {
        for s in plist_string_list(pl.get(key)) {
            push_prefix(&s);
        }
    }
    for key in ["CFBundleIconFile", "CFBundleIconFile~ipad"] {
        if let Some(name) = pl.get(key).and_then(PlistValue::as_string) {
            push_prefix(name);
        }
    }
    prefixes
}

pub fn extract_plist_handlers(bundle_path: &str) -> (Vec<String>, Vec<String>) {
    if bundle_path.is_empty() {
        return (Vec::new(), Vec::new());
    }
    let dir = Path::new(bundle_path);
    if !dir.is_dir() {
        return (Vec::new(), Vec::new());
    }
    let info_plist = dir.join("Info.plist");
    if !info_plist.is_file() {
        return (Vec::new(), Vec::new());
    }
    let Ok(PlistValue::Dictionary(pl)) = PlistValue::from_file(&info_plist) else {
        return (Vec::new(), Vec::new());
    };

    let mut url_schemes = Vec::new();
    let mut seen_schemes = HashSet::new();
    if let Some(url_types) = pl.get("CFBundleURLTypes").and_then(PlistValue::as_array) {
        for entry in url_types {
            let Some(dict) = entry.as_dictionary() else {
                continue;
            };
            for raw_sc in plist_string_list(dict.get("CFBundleURLSchemes")) {
                let sc = raw_sc.trim().to_ascii_lowercase();
                if is_valid_scheme(&sc) && seen_schemes.insert(sc.clone()) {
                    url_schemes.push(sc);
                }
            }
        }
    }

    let mut doc_mimes = Vec::new();
    let mut seen_mimes = HashSet::new();
    let mut add_mime = |raw: &str| {
        let mt = raw.trim().to_ascii_lowercase();
        if is_valid_mime(&mt) && seen_mimes.insert(mt.clone()) {
            doc_mimes.push(mt);
        }
    };

    if let Some(doc_types) = pl
        .get("CFBundleDocumentTypes")
        .and_then(PlistValue::as_array)
    {
        for entry in doc_types {
            let Some(dict) = entry.as_dictionary() else {
                continue;
            };
            for raw_uti in plist_string_list(dict.get("LSItemContentTypes")) {
                if let Some(mapped) = uti_to_mime(&raw_uti.trim().to_ascii_lowercase()) {
                    add_mime(mapped);
                }
            }
            for raw_ext in plist_string_list(dict.get("CFBundleTypeExtensions")) {
                let ext = raw_ext.trim().trim_start_matches('.').to_ascii_lowercase();
                if !ext.is_empty()
                    && let Some(mapped) = ext_to_mime(&ext)
                {
                    add_mime(mapped);
                }
            }
            for raw_mime in plist_string_list(dict.get("CFBundleTypeMIMETypes")) {
                add_mime(&raw_mime);
            }
        }
    }

    let mut mime_types = Vec::new();
    let mut seen_all = HashSet::new();
    for sc in &url_schemes {
        let m = format!("x-scheme-handler/{sc}");
        if seen_all.insert(m.clone()) {
            mime_types.push(m);
        }
    }
    for mt in doc_mimes {
        if seen_all.insert(mt.clone()) {
            mime_types.push(mt);
        }
    }
    (url_schemes, mime_types)
}

pub(crate) struct BestIcon {
    pub width: u32,
    pub height: u32,
    pub was_cgbi: bool,
    pub std_bytes: Vec<u8>,
}

fn collect_png_candidates(
    dir: &Path,
    depth: usize,
    prefixes_low: &[String],
    primary: &mut Vec<PathBuf>,
    fallback: &mut Vec<PathBuf>,
) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        if path.is_dir() {
            if depth < 2 {
                collect_png_candidates(&path, depth + 1, prefixes_low, primary, fallback);
            }
        } else if path.is_file() {
            let Some(fname) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let low = fname.to_ascii_lowercase();
            if !low.ends_with(".png") {
                continue;
            }
            if low.starts_with("appicon") || prefixes_low.iter().any(|p| low.starts_with(p)) {
                primary.push(path);
            } else if low.contains("icon") {
                fallback.push(path);
            }
        }
    }
}

pub(crate) fn find_best_icon(bundle_path: &str) -> Option<BestIcon> {
    if bundle_path.is_empty() {
        return None;
    }
    let dir = Path::new(bundle_path);
    if !dir.is_dir() {
        return None;
    }
    let mut plist_prefixes = Vec::new();
    let info_plist = dir.join("Info.plist");
    if info_plist.is_file()
        && let Ok(PlistValue::Dictionary(pl)) = PlistValue::from_file(&info_plist)
    {
        plist_prefixes = extract_plist_icon_prefixes(&pl);
    }
    let prefixes_low: Vec<String> = plist_prefixes
        .iter()
        .map(|p| p.to_ascii_lowercase())
        .collect();

    let mut primary = Vec::new();
    let mut fallback = Vec::new();
    collect_png_candidates(dir, 0, &prefixes_low, &mut primary, &mut fallback);
    let mut candidates = if !primary.is_empty() {
        primary
    } else {
        fallback
    };
    candidates.sort();

    let mut best: Option<((u64, u32, String), BestIcon)> = None;
    for path in candidates {
        let Ok(data) = fs::read(&path) else {
            continue;
        };
        let Some(parsed) = decode_or_convert_png(&data) else {
            continue;
        };
        let bname = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let score = (
            u64::from(parsed.width) * u64::from(parsed.height),
            parsed.width.max(parsed.height),
            bname,
        );
        let better = match &best {
            None => true,
            Some((bscore, _)) => score > *bscore,
        };
        if better {
            best = Some((
                score,
                BestIcon {
                    width: parsed.width,
                    height: parsed.height,
                    was_cgbi: parsed.converted_cgbi,
                    std_bytes: parsed.std_bytes,
                },
            ));
        }
    }
    best.map(|(_, ic)| ic)
}

pub fn cmd_install_desktop(cfg: &EnvConfig, args: &[String]) -> Result<(), ExitError> {
    let mut app = String::new();
    let mut name = String::new();
    let mut icon = "application-x-executable".to_string();
    let mut device = String::new();
    let mut profile = String::new();
    let mut isolated = false;
    let mut borderless = false;
    let mut always_on_top = false;
    let mut fullscreen = false;
    let mut opacity: Option<(f64, String)> = None;
    let mut trim_chrome = false;
    let mut crop = String::new();
    let mut landscape = false;
    let mut rotate = String::new();
    let mut input_mode = String::new();
    let mut hide_host_cursor_flag = String::new();
    let mut gamepad_flag = String::new();
    let mut dynamic_resize = false;
    let mut splash_flag = String::new();
    let mut auto_orientation = false;
    let mut shared_dir = String::new();
    let mut kiosk_flag = String::new();
    let mut url = String::new();
    let mut mime_types_raw = String::new();
    let mut terminate_on_exit = false;
    let mut seamless = false;
    let mut output_dir = format!("{}/applications", resolve_xdg_data_home());
    let mut exec_bin = resolve_self_bin(&cfg.self_arg0);

    let mut i = 0;
    while i < args.len() {
        let rem = args.len() - i;
        match args[i].as_str() {
            "--app" | "--bundle-id" => {
                require_arg(&args[i], rem)?;
                app = args[i + 1].clone();
                i += 2;
            }
            "--name" => {
                require_arg(&args[i], rem)?;
                name = args[i + 1].clone();
                i += 2;
            }
            "--icon" => {
                require_arg(&args[i], rem)?;
                icon = args[i + 1].clone();
                i += 2;
            }
            "--device" => {
                require_arg(&args[i], rem)?;
                device = args[i + 1].clone();
                i += 2;
            }
            "--profile" => {
                require_arg(&args[i], rem)?;
                if args[i + 1].is_empty() {
                    return Err(ExitError::new(
                        2,
                        "onix-ios install-desktop: --profile cannot be empty",
                    ));
                }
                profile = args[i + 1].clone();
                i += 2;
            }
            "--isolated" => {
                isolated = true;
                i += 1;
            }
            "--borderless" => {
                borderless = true;
                i += 1;
            }
            "--always-on-top" => {
                always_on_top = true;
                i += 1;
            }
            "--fullscreen" => {
                fullscreen = true;
                i += 1;
            }
            "--opacity" => {
                require_arg(&args[i], rem)?;
                opacity = Some(validate_opacity(&args[i + 1])?);
                i += 2;
            }
            "--trim-chrome" => {
                trim_chrome = true;
                i += 1;
            }
            "--crop" => {
                require_arg(&args[i], rem)?;
                validate_crop(&args[i + 1])?;
                crop = args[i + 1].clone();
                i += 2;
            }
            "--landscape" => {
                landscape = true;
                i += 1;
            }
            "--rotate" => {
                require_arg(&args[i], rem)?;
                let r = validate_rotate(&args[i + 1])?;
                rotate = r.to_string();
                i += 2;
            }
            "--input-mode" => {
                require_arg(&args[i], rem)?;
                validate_input_mode(&args[i + 1])?;
                input_mode = args[i + 1].clone();
                i += 2;
            }
            "--hide-host-cursor" => {
                hide_host_cursor_flag = "--hide-host-cursor".to_string();
                i += 1;
            }
            "--show-host-cursor" => {
                hide_host_cursor_flag = "--show-host-cursor".to_string();
                i += 1;
            }
            "--gamepad" => {
                gamepad_flag = "--gamepad".to_string();
                i += 1;
            }
            "--no-gamepad" => {
                gamepad_flag = "--no-gamepad".to_string();
                i += 1;
            }
            "--dynamic-resize" => {
                dynamic_resize = true;
                i += 1;
            }
            "--no-dynamic-resize" => {
                dynamic_resize = false;
                i += 1;
            }
            "--splash" => {
                splash_flag = "--splash".to_string();
                i += 1;
            }
            "--no-splash" => {
                splash_flag = "--no-splash".to_string();
                i += 1;
            }
            "--auto-orientation" => {
                auto_orientation = true;
                i += 1;
            }
            "--no-auto-orientation" => {
                auto_orientation = false;
                i += 1;
            }
            "--shared-dir" => {
                require_arg(&args[i], rem)?;
                shared_dir = args[i + 1].clone();
                i += 2;
            }
            "--kiosk" => {
                kiosk_flag = "--kiosk".to_string();
                i += 1;
            }
            "--kiosk=close" => {
                kiosk_flag = "--kiosk=close".to_string();
                i += 1;
            }
            "--kiosk=refocus" => {
                kiosk_flag = "--kiosk=refocus".to_string();
                i += 1;
            }
            other if other.starts_with("--kiosk=") => {
                return Err(ExitError::new(
                    2,
                    format!(
                        "onix-ios install-desktop: invalid --kiosk mode '{other}' (expected close or refocus)"
                    ),
                ));
            }
            "--url" => {
                require_arg(&args[i], rem)?;
                url = args[i + 1].clone();
                i += 2;
            }
            "--mime-types" => {
                require_arg(&args[i], rem)?;
                mime_types_raw = args[i + 1].clone();
                i += 2;
            }
            "--terminate-on-exit" => {
                terminate_on_exit = true;
                i += 1;
            }
            "--seamless" => {
                seamless = true;
                i += 1;
            }
            "--no-seamless" => {
                seamless = false;
                i += 1;
            }
            "--output-dir" => {
                require_arg(&args[i], rem)?;
                output_dir = args[i + 1].clone();
                i += 2;
            }
            "--exec-bin" => {
                require_arg(&args[i], rem)?;
                exec_bin = args[i + 1].clone();
                i += 2;
            }
            "-h" | "--help" => {
                print_usage_stdout();
                return Ok(());
            }
            other => {
                return Err(ExitError::new(
                    2,
                    format!("onix-ios install-desktop: unknown option: {other}"),
                ));
            }
        }
    }

    if app.is_empty() || name.is_empty() {
        return Err(ExitError::new(
            2,
            "onix-ios install-desktop: --app and --name are required",
        ));
    }

    exec_bin = resolve_self_bin(&exec_bin);
    let mut exec_args = vec![
        exec_bin,
        "--app".to_string(),
        app.clone(),
        "--title".to_string(),
        name.clone(),
    ];
    if !device.is_empty() {
        exec_args.push("--device".to_string());
        exec_args.push(device);
    }
    if !profile.is_empty() {
        exec_args.push("--profile".to_string());
        exec_args.push(profile.clone());
    }
    if isolated {
        exec_args.push("--isolated".to_string());
    }
    if borderless {
        exec_args.push("--borderless".to_string());
    }
    if always_on_top {
        exec_args.push("--always-on-top".to_string());
    }
    if fullscreen {
        exec_args.push("--fullscreen".to_string());
    }
    if let Some((_, ref op_s)) = opacity {
        exec_args.push("--opacity".to_string());
        exec_args.push(op_s.clone());
    }
    if trim_chrome {
        exec_args.push("--trim-chrome".to_string());
    }
    if !crop.is_empty() {
        exec_args.push("--crop".to_string());
        exec_args.push(crop);
    }
    if landscape {
        exec_args.push("--landscape".to_string());
    }
    if !rotate.is_empty() {
        exec_args.push("--rotate".to_string());
        exec_args.push(rotate);
    }
    if !input_mode.is_empty() {
        exec_args.push("--input-mode".to_string());
        exec_args.push(input_mode);
    }
    if !hide_host_cursor_flag.is_empty() {
        exec_args.push(hide_host_cursor_flag);
    }
    if !gamepad_flag.is_empty() {
        exec_args.push(gamepad_flag);
    }
    if dynamic_resize {
        exec_args.push("--dynamic-resize".to_string());
    }
    if !splash_flag.is_empty() {
        exec_args.push(splash_flag);
    }
    if auto_orientation {
        exec_args.push("--auto-orientation".to_string());
    }
    if !shared_dir.is_empty() {
        exec_args.push("--shared-dir".to_string());
        exec_args.push(shared_dir);
    }
    if !kiosk_flag.is_empty() {
        exec_args.push(kiosk_flag);
    }
    if !url.is_empty() {
        exec_args.push("--url".to_string());
        exec_args.push(url);
    }
    if terminate_on_exit {
        exec_args.push("--terminate-on-exit".to_string());
    }
    if seamless {
        exec_args.push("--seamless".to_string());
    }

    let mut exec_cmd = exec_args
        .iter()
        .map(|p| desktop_quote(p))
        .collect::<Vec<_>>()
        .join(" ");

    let mut mime_list = Vec::new();
    if !mime_types_raw.is_empty() {
        let mut seen = HashSet::new();
        for tok in mime_types_raw.split([',', ';']) {
            let t = tok.trim();
            if !t.is_empty() && seen.insert(t.to_string()) {
                mime_list.push(t.to_string());
            }
        }
    }
    let mime_line = if mime_list.is_empty() {
        String::new()
    } else {
        exec_cmd.push_str(" --open-arg %u");
        format!("{};", mime_list.join(";"))
    };

    fs::create_dir_all(&output_dir)
        .map_err(|e| ExitError::new(1, format!("onix-ios install-desktop: mkdir: {e}")))?;
    let safe_id = sanitize_desktop_id(&app);
    let desktop_file = if profile.is_empty() {
        format!("{output_dir}/onix-ios-{safe_id}.desktop")
    } else {
        let safe_prof = sanitize_desktop_id(&profile);
        format!("{output_dir}/onix-ios-{safe_id}-{safe_prof}.desktop")
    };

    let startup_wm_class = if seamless {
        format!("dev.onixos.ios.{app}")
    } else {
        app.clone()
    };

    let safe_name = sanitize_desktop_value(&name);
    let safe_app = sanitize_desktop_value(&app);
    let safe_icon = sanitize_desktop_value(&icon);
    let safe_wm_class = sanitize_desktop_value(&startup_wm_class);
    let safe_mime_line = sanitize_desktop_value(&mime_line);

    let mut content = format!(
        "[Desktop Entry]\nType=Application\nVersion=1.0\nName={safe_name}\nComment=iOS App ({safe_app}) via onix-ios\nExec={exec_cmd}\nIcon={safe_icon}\nTerminal=false\nCategories=Utility;Mobile;\nStartupNotify=true\nStartupWMClass={safe_wm_class}\n"
    );
    if seamless {
        content.push_str("X-GNOME-UsesNotifications=true\n");
    }
    if !safe_mime_line.is_empty() {
        content.push_str(&format!("MimeType={safe_mime_line}\n"));
    }
    fs::write(&desktop_file, content)
        .map_err(|e| ExitError::new(1, format!("onix-ios install-desktop: write: {e}")))?;
    let _ = fs::set_permissions(&desktop_file, fs::Permissions::from_mode(0o644));

    let out = json!({
        "ok": true,
        "action": "install-desktop",
        "desktop_file": desktop_file,
        "app": app,
        "name": name,
        "profile": if profile.is_empty() { Value::Null } else { Value::String(profile) },
        "seamless": seamless,
        "startup_wm_class": startup_wm_class,
        "borderless": borderless,
        "always_on_top": always_on_top,
        "fullscreen": fullscreen,
        "opacity": opacity.map(|(v, _)| json!(v)).unwrap_or(Value::Null),
        "exec": exec_cmd,
        "mime_types": mime_list,
    });
    print_json(&out);
    Ok(())
}

pub fn cmd_install_mime_handlers(cfg: &EnvConfig, args: &[String]) -> Result<(), ExitError> {
    let xdg_data = resolve_xdg_data_home();
    let mut output_dir = format!("{xdg_data}/applications");
    let mut mime_dir = format!("{xdg_data}/mime");
    let mut device = String::new();
    let mut exec_bin = resolve_self_bin(&cfg.self_arg0);

    let mut i = 0;
    while i < args.len() {
        let rem = args.len() - i;
        match args[i].as_str() {
            "--output-dir" => {
                require_arg(&args[i], rem)?;
                output_dir = args[i + 1].clone();
                i += 2;
            }
            "--mime-dir" => {
                require_arg(&args[i], rem)?;
                mime_dir = args[i + 1].clone();
                i += 2;
            }
            "--device" => {
                require_arg(&args[i], rem)?;
                device = args[i + 1].clone();
                i += 2;
            }
            "--exec-bin" => {
                require_arg(&args[i], rem)?;
                exec_bin = args[i + 1].clone();
                i += 2;
            }
            "-h" | "--help" => {
                print_usage_stdout();
                return Ok(());
            }
            other => {
                return Err(ExitError::new(
                    2,
                    format!("onix-ios install-mime-handlers: unknown option: {other}"),
                ));
            }
        }
    }

    exec_bin = resolve_self_bin(&exec_bin);
    fs::create_dir_all(format!("{mime_dir}/packages"))
        .map_err(|e| ExitError::new(1, format!("onix-ios install-mime-handlers: mkdir: {e}")))?;
    fs::create_dir_all(&output_dir)
        .map_err(|e| ExitError::new(1, format!("onix-ios install-mime-handlers: mkdir: {e}")))?;

    let mime_xml = format!("{mime_dir}/packages/onix-ios-ipa.xml");
    let xml_body = r#"<?xml version="1.0" encoding="UTF-8"?>
<mime-info xmlns="http://www.freedesktop.org/standards/shared-mime-info">
  <mime-type type="application/x-ios-app">
    <comment>iOS Application Archive</comment>
    <sub-class-of type="application/zip"/>
    <glob pattern="*.ipa"/>
  </mime-type>
</mime-info>
"#;
    fs::write(&mime_xml, xml_body)
        .map_err(|e| ExitError::new(1, format!("onix-ios install-mime-handlers: write xml: {e}")))?;
    let _ = fs::set_permissions(&mime_xml, fs::Permissions::from_mode(0o644));

    let mut exec_args = vec![exec_bin, "run-ipa".to_string()];
    if !device.is_empty() {
        exec_args.push("--device".to_string());
        exec_args.push(device);
    }
    let exec_cmd = format!(
        "{} %f",
        exec_args
            .iter()
            .map(|p| desktop_quote(p))
            .collect::<Vec<_>>()
            .join(" ")
    );

    let desktop_file = format!("{output_dir}/onix-ios-ipa-handler.desktop");
    let desktop_body = format!(
        "[Desktop Entry]\nType=Application\nVersion=1.0\nName=Run iOS App (onix-ios)\nComment=Install and launch .ipa application archives in onix-ios simulator\nExec={exec_cmd}\nIcon=application-x-executable\nTerminal=false\nNoDisplay=true\nCategories=Utility;Mobile;\nMimeType=application/x-ios-app;\n"
    );
    fs::write(&desktop_file, desktop_body)
        .map_err(|e| ExitError::new(1, format!("onix-ios install-mime-handlers: write desktop: {e}")))?;
    let _ = fs::set_permissions(&desktop_file, fs::Permissions::from_mode(0o644));

    if find_in_path("update-mime-database").is_some() {
        let _ = Command::new("update-mime-database")
            .arg(&mime_dir)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    if find_in_path("update-desktop-database").is_some() {
        let _ = Command::new("update-desktop-database")
            .arg(&output_dir)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }

    let out = json!({
        "ok": true,
        "action": "install-mime-handlers",
        "mime_xml": mime_xml,
        "desktop_file": desktop_file,
        "mime_type": "application/x-ios-app",
        "exec": exec_cmd,
    });
    print_json(&out);
    Ok(())
}

pub fn cmd_handle_drop(cfg: &EnvConfig, args: &[String]) -> Result<(), ExitError> {
    let mut device = "onix-ipad".to_string();
    let mut app = String::new();
    let mut dry_run = false;
    let mut file = String::new();

    let mut i = 0;
    while i < args.len() {
        let rem = args.len() - i;
        match args[i].as_str() {
            "--device" => {
                require_arg(&args[i], rem)?;
                device = args[i + 1].clone();
                i += 2;
            }
            "--app" | "--bundle-id" => {
                require_arg(&args[i], rem)?;
                app = args[i + 1].clone();
                i += 2;
            }
            "--dry-run" => {
                dry_run = true;
                i += 1;
            }
            "--" => {
                i += 1;
                if i < args.len() {
                    file = args[i].clone();
                    i += 1;
                }
            }
            "-h" | "--help" => {
                print_usage_stdout();
                return Ok(());
            }
            other if other.starts_with('-') => {
                return Err(ExitError::new(
                    2,
                    format!("onix-ios handle-drop: unknown option: {other}"),
                ));
            }
            other => {
                if file.is_empty() {
                    file = other.to_string();
                    i += 1;
                } else {
                    return Err(ExitError::new(
                        2,
                        format!("onix-ios handle-drop: unexpected extra argument: {other}"),
                    ));
                }
            }
        }
    }

    if file.is_empty() {
        return Err(ExitError::new(
            2,
            "onix-ios handle-drop: <FILE> is required",
        ));
    }
    if !dry_run && !Path::new(&file).is_file() {
        return Err(ExitError::new(
            1,
            format!("onix-ios handle-drop: file not found: {file}"),
        ));
    }

    let data_root = resolve_data_root();
    let dev_slug = device.strip_prefix("device-a64-").unwrap_or(&device).to_string();
    let dev_dir = format!("{data_root}/var/device-a64-{dev_slug}");

    let base = Path::new(&file)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| file.clone());
    let ext = base
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();

    let x86sim_bin = cfg.x86sim_cmd_bin();
    if matches!(
        ext.as_str(),
        "png" | "jpg" | "jpeg" | "heic" | "gif" | "webp" | "mp4" | "mov"
    ) {
        if !dry_run {
            let output = Command::new(&x86sim_bin)
                .args(["x86sim", "--phone", &dev_slug, "addmedia", &file])
                .output()
                .map_err(|e| ExitError::new(1, format!("onix-ios handle-drop: addmedia: {e}")))?;
            if !output.stdout.is_empty() {
                eprint!("{}", String::from_utf8_lossy(&output.stdout));
            }
            if !output.stderr.is_empty() {
                eprint!("{}", String::from_utf8_lossy(&output.stderr));
            }
            if !output.status.success() {
                return Err(ExitError::silent(output.status.code().unwrap_or(1)));
            }
        }
        let out = json!({
            "ok": true,
            "action": "handle-drop",
            "dry_run": dry_run,
            "route": "media",
            "device": dev_slug,
            "app": if app.is_empty() { Value::Null } else { Value::String(app) },
            "file": file,
            "dest_dir": Value::Null,
            "dest_file": Value::Null,
        });
        print_json(&out);
        return Ok(());
    }

    let mut container = String::new();
    if !app.is_empty()
        && let Ok(out) = Command::new(&x86sim_bin)
            .args([
                "x86sim",
                "--phone",
                &dev_slug,
                "get_app_container",
                &app,
                "data",
            ])
            .output()
        && out.status.success()
    {
        let text = String::from_utf8_lossy(&out.stdout).replace('\r', "");
        container = text.lines().last().unwrap_or("").trim().to_string();
    }

    let (dest_dir, route) = if !container.is_empty() && (dry_run || Path::new(&container).is_dir()) {
        (format!("{container}/Documents"), "app-documents")
    } else {
        (format!("{dev_dir}/data/Media/Downloads"), "downloads-fallback")
    };
    let dest_file = format!("{dest_dir}/{base}");

    if !dry_run {
        fs::create_dir_all(&dest_dir)
            .map_err(|e| ExitError::new(1, format!("onix-ios handle-drop: mkdir: {e}")))?;
        fs::copy(&file, &dest_file)
            .map_err(|e| ExitError::new(1, format!("onix-ios handle-drop: copy: {e}")))?;
    }

    let out = json!({
        "ok": true,
        "action": "handle-drop",
        "dry_run": dry_run,
        "route": route,
        "device": dev_slug,
        "app": if app.is_empty() { Value::Null } else { Value::String(app) },
        "file": file,
        "dest_dir": dest_dir,
        "dest_file": dest_file,
    });
    print_json(&out);
    Ok(())
}
