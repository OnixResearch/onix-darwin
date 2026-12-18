// SPDX-License-Identifier: Apache-2.0

//! HTML5 frameless single-app kiosk viewport renderer, filename sanitizers,
//! and URL percent-decoding helpers for `onix-x86sim-web-kiosk`.

use crate::input::BridgeInputMode;

#[must_use]
pub fn html_escape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            _ => out.push(ch),
        }
    }
    out
}

fn hex_val(b: u8) -> Option<u8> {
    ::onix_darwin_core::vein_shared::hex_val(b)
}

/// Percent-decode a string (matching Python `urllib.parse.unquote`, keeping `+` literal).
#[must_use]
pub fn percent_decode(raw: &str) -> String {
    percent_decode_impl(raw, false)
}

/// Percent-decode a query component (matching Python `urllib.parse.unquote_plus`).
#[must_use]
pub fn percent_decode_plus(raw: &str) -> String {
    percent_decode_impl(raw, true)
}

fn percent_decode_impl(raw: &str, plus_as_space: bool) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        if plus_as_space && bytes[i] == b'+' {
            out.push(b' ');
        } else {
            out.push(bytes[i]);
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Build a safe attachment filename for `GET /frame.png?download=1`.
#[must_use]
pub fn screenshot_download_filename(app_id: &str, title: &str) -> String {
    let raw = if !app_id.trim().is_empty() {
        app_id.trim()
    } else if !title.trim().is_empty() {
        title.trim()
    } else {
        "onix-ios"
    };

    let mut slug = String::with_capacity(raw.len());
    let mut prev_dash = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-') {
            if ch == '-' {
                if !prev_dash {
                    slug.push('-');
                    prev_dash = true;
                }
            } else {
                slug.push(ch);
                prev_dash = false;
            }
        } else if !prev_dash {
            slug.push('-');
            prev_dash = true;
        }
    }
    let trimmed = slug.trim_matches(['.', '-']);
    let mut clean = if trimmed.is_empty() {
        "onix-ios".to_string()
    } else {
        trimmed.to_string()
    };
    if clean.len() > 96 {
        let cut = clean[..96].trim_end_matches(['.', '-']);
        clean = if cut.is_empty() {
            "onix-ios".to_string()
        } else {
            cut.to_string()
        };
    }
    format!("{clean}-screenshot.png")
}

/// Sanitize a client-supplied upload filename so it cannot escape the upload directory.
#[must_use]
pub fn sanitize_upload_filename(raw_name: Option<&str>) -> String {
    let Some(raw) = raw_name.filter(|s| !s.is_empty()) else {
        return "upload.bin".to_string();
    };
    let decoded = percent_decode(raw).replace('\\', "/");
    let base = decoded.rsplit('/').next().unwrap_or("");
    let cleaned: String = base
        .chars()
        .filter(|&c| {
            let cp = c as u32;
            cp >= 0x20 && cp != 0x7F
        })
        .collect();
    let trimmed = cleaned.trim().trim_start_matches('.');
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        return "upload.bin".to_string();
    }
    let mut result = trimmed.to_string();
    if result.len() > 200 {
        let (stem, ext) = split_ext(&result);
        let max_stem = 200usize.saturating_sub(ext.len()).max(1);
        let stem_cut: String = stem.chars().take(max_stem).collect();
        let combined = format!("{stem_cut}{ext}");
        result = combined.chars().take(200).collect();
    }
    result
}

/// Split filename into `(stem, ext)` matching Python's `os.path.splitext`.
#[must_use]
pub fn split_ext(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(idx) if idx > 0 => (&name[..idx], &name[idx..]),
        _ => (name, ""),
    }
}

#[must_use]
pub fn render_kiosk_html(
    title: &str,
    app_id: &str,
    ctrl_as_cmd: bool,
    input_mode: BridgeInputMode,
    hwkb: bool,
    dynamic_resize: bool,
    resize_debounce_ms: f64,
) -> Vec<u8> {
    let safe_title = html_escape(if title.is_empty() { "Onix iOS App" } else { title });
    let safe_app_id = html_escape(app_id);
    let app_badge = if safe_app_id.is_empty() {
        String::new()
    } else {
        format!(r#"<span class="pill-app">{safe_app_id}</span>"#)
    };
    let ctrl_label = if ctrl_as_cmd { "Ctrl→Cmd" } else { "Ctrl" };
    let ctrl_badge_cls = if ctrl_as_cmd {
        "pill-badge active"
    } else {
        "pill-badge"
    };
    let safe_input_mode = input_mode.as_str();
    let mode_label = if input_mode == BridgeInputMode::Pointer {
        "Pointer"
    } else {
        "Touch"
    };
    let mode_badge_cls = if input_mode == BridgeInputMode::Pointer {
        "pill-badge active"
    } else {
        "pill-badge"
    };
    let hwkb_js = if hwkb { "true" } else { "false" };
    let dyn_resize_js = if dynamic_resize { "true" } else { "false" };
    let dyn_resize_label = if dynamic_resize { "ON" } else { "OFF" };
    let dyn_debounce_ms = resize_debounce_ms.max(0.0).round_ties_even() as i64;

    let doc = KIOSK_HTML_TEMPLATE
        .replace("__SAFE_TITLE__", &safe_title)
        .replace("__APP_BADGE__", &app_badge)
        .replace("__MODE_BADGE_CLS__", mode_badge_cls)
        .replace("__MODE_LABEL__", mode_label)
        .replace("__CTRL_BADGE_CLS__", ctrl_badge_cls)
        .replace("__CTRL_LABEL__", ctrl_label)
        .replace("__DYN_RESIZE_LABEL__", dyn_resize_label)
        .replace("__SAFE_INPUT_MODE__", safe_input_mode)
        .replace("__HWKB_JS__", hwkb_js)
        .replace("__DYN_RESIZE_JS__", dyn_resize_js)
        .replace("__DYN_DEBOUNCE_MS__", &dyn_debounce_ms.to_string());
    doc.into_bytes()
}

const KIOSK_HTML_TEMPLATE: &str = r###"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width,initial-scale=1,maximum-scale=1,user-scalable=no">
  <title>__SAFE_TITLE__</title>
  <style>
    *, *::before, *::after { box-sizing: border-box; }
    html, body {
      margin: 0;
      padding: 0;
      width: 100%;
      height: 100%;
      overflow: hidden;
      background: #000000;
      color: #e5e7eb;
      font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif;
      user-select: none;
      -webkit-user-select: none;
    }
    #viewport {
      position: fixed;
      inset: 0;
      display: flex;
      align-items: center;
      justify-content: center;
      background: #000000;
      overflow: hidden;
    }
    #viewport.drag-active::after {
      content: "Drop file to upload";
      position: fixed;
      inset: 16px;
      border: 2px dashed rgba(96, 165, 250, 0.85);
      border-radius: 16px;
      background: rgba(15, 23, 42, 0.55);
      color: #f8fafc;
      font-size: 16px;
      font-weight: 600;
      display: flex;
      align-items: center;
      justify-content: center;
      pointer-events: none;
      z-index: 30;
    }
    #screen {
      display: block;
      max-width: 100vw;
      max-height: 100vh;
      width: auto;
      height: auto;
      touch-action: none;
      -webkit-user-drag: none;
      user-select: none;
      cursor: default;
      background: #000000;
    }
    #hover-zone {
      position: fixed;
      top: 0;
      left: 0;
      right: 0;
      height: 48px;
      display: flex;
      align-items: flex-start;
      justify-content: center;
      padding-top: 8px;
      z-index: 20;
      pointer-events: auto;
    }
    #status-pill {
      display: inline-flex;
      align-items: center;
      gap: 8px;
      padding: 5px 12px;
      border-radius: 999px;
      background: rgba(15, 18, 24, 0.86);
      border: 1px solid rgba(255, 255, 255, 0.16);
      backdrop-filter: blur(10px);
      -webkit-backdrop-filter: blur(10px);
      font-size: 12px;
      line-height: 1;
      letter-spacing: 0.01em;
      color: #f3f4f6;
      opacity: 0;
      transform: translateY(-6px);
      transition: opacity 150ms ease, transform 150ms ease;
      pointer-events: none;
    }
    #hover-zone:hover #status-pill,
    #status-pill:focus-within {
      opacity: 1;
      transform: translateY(0);
      pointer-events: auto;
    }
    .pill-dot {
      width: 7px;
      height: 7px;
      border-radius: 50%;
      background: #22c55e;
      box-shadow: 0 0 8px rgba(34, 197, 94, 0.7);
      flex: 0 0 auto;
    }
    .pill-dot.waiting {
      background: #f59e0b;
      box-shadow: 0 0 8px rgba(245, 158, 11, 0.7);
    }
    .pill-title { font-weight: 600; }
    .pill-app {
      color: #9ca3af;
      font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
      font-size: 11px;
    }
    .pill-meta {
      color: #9ca3af;
      font-variant-numeric: tabular-nums;
      font-size: 11px;
    }
    .pill-badge {
      padding: 2px 6px;
      border-radius: 999px;
      background: rgba(255, 255, 255, 0.08);
      border: 1px solid rgba(255, 255, 255, 0.14);
      color: #d1d5db;
      font-size: 10px;
      font-weight: 600;
      letter-spacing: 0.02em;
    }
    .pill-badge.active {
      background: rgba(59, 130, 246, 0.22);
      border-color: rgba(96, 165, 250, 0.45);
      color: #bfdbfe;
    }
    .pill-btn {
      appearance: none;
      border: 1px solid rgba(255, 255, 255, 0.18);
      background: rgba(255, 255, 255, 0.10);
      color: #f9fafb;
      border-radius: 999px;
      padding: 3px 8px;
      font-size: 11px;
      font-weight: 600;
      line-height: 1.1;
      cursor: pointer;
      transition: background 120ms ease, border-color 120ms ease;
    }
    .pill-btn:hover {
      background: rgba(255, 255, 255, 0.20);
      border-color: rgba(255, 255, 255, 0.32);
    }
    .pill-btn:active {
      background: rgba(255, 255, 255, 0.28);
    }
    /* Mission Control translucent glass Command Palette HUD (hidden by default; zero permanent chrome) */
    #hud-backdrop {
      position: fixed;
      inset: 0;
      display: flex;
      align-items: center;
      justify-content: center;
      padding: 20px;
      background: rgba(4, 7, 14, 0.48);
      backdrop-filter: blur(8px);
      -webkit-backdrop-filter: blur(8px);
      z-index: 40;
      opacity: 0;
      visibility: hidden;
      pointer-events: none;
      transition: opacity 150ms ease, visibility 150ms ease;
    }
    #hud-backdrop.open {
      opacity: 1;
      visibility: visible;
      pointer-events: auto;
    }
    #hud-palette {
      width: min(560px, 94vw);
      border-radius: 16px;
      background: rgba(16, 20, 30, 0.86);
      border: 1px solid rgba(255, 255, 255, 0.16);
      box-shadow: 0 24px 64px rgba(0, 0, 0, 0.65), inset 0 1px 0 rgba(255, 255, 255, 0.08);
      backdrop-filter: blur(22px) saturate(160%);
      -webkit-backdrop-filter: blur(22px) saturate(160%);
      padding: 16px 18px 14px;
      color: #f3f4f6;
      transform: translateY(-8px) scale(0.98);
      transition: transform 150ms ease;
    }
    #hud-backdrop.open #hud-palette {
      transform: translateY(0) scale(1);
    }
    .hud-header {
      display: flex;
      align-items: center;
      justify-content: space-between;
      gap: 10px;
      margin-bottom: 12px;
      padding-bottom: 10px;
      border-bottom: 1px solid rgba(255, 255, 255, 0.10);
    }
    .hud-heading {
      display: inline-flex;
      align-items: center;
      gap: 8px;
      font-size: 13px;
      font-weight: 700;
      letter-spacing: 0.02em;
    }
    .hud-kbd {
      padding: 2px 6px;
      border-radius: 6px;
      background: rgba(255, 255, 255, 0.10);
      border: 1px solid rgba(255, 255, 255, 0.16);
      color: #cbd5e1;
      font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
      font-size: 10px;
      font-weight: 600;
    }
    .hud-grid {
      display: grid;
      grid-template-columns: repeat(auto-fill, minmax(122px, 1fr));
      gap: 8px;
      margin-bottom: 12px;
    }
    .hud-cmd {
      appearance: none;
      display: flex;
      flex-direction: column;
      align-items: flex-start;
      gap: 4px;
      padding: 9px 11px;
      border-radius: 10px;
      background: rgba(255, 255, 255, 0.07);
      border: 1px solid rgba(255, 255, 255, 0.12);
      color: #f8fafc;
      font-size: 12px;
      font-weight: 600;
      text-align: left;
      cursor: pointer;
      transition: background 120ms ease, border-color 120ms ease, transform 90ms ease;
    }
    .hud-cmd:hover {
      background: rgba(59, 130, 246, 0.22);
      border-color: rgba(96, 165, 250, 0.50);
    }
    .hud-cmd:active {
      transform: scale(0.98);
    }
    .hud-cmd-sub {
      font-size: 10px;
      font-weight: 500;
      color: #94a3b8;
      font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
    }
    .hud-paste-row {
      display: flex;
      gap: 8px;
      margin-bottom: 12px;
    }
    #hud-paste-input {
      flex: 1 1 auto;
      min-width: 0;
      padding: 8px 11px;
      border-radius: 10px;
      border: 1px solid rgba(255, 255, 255, 0.16);
      background: rgba(0, 0, 0, 0.35);
      color: #f8fafc;
      font-size: 12px;
      outline: none;
      user-select: text;
      -webkit-user-select: text;
    }
    #hud-paste-input:focus {
      border-color: rgba(96, 165, 250, 0.70);
      background: rgba(0, 0, 0, 0.52);
    }
    .hud-telemetry {
      display: flex;
      flex-wrap: wrap;
      align-items: center;
      justify-content: space-between;
      gap: 8px 12px;
      padding-top: 10px;
      border-top: 1px solid rgba(255, 255, 255, 0.10);
      font-size: 11px;
      color: #94a3b8;
      font-variant-numeric: tabular-nums;
      font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
    }
    .hud-telemetry strong {
      color: #e2e8f0;
      font-weight: 600;
    }
  </style>
</head>
<body>
  <div id="hover-zone">
    <div id="status-pill">
      <span id="pill-dot" class="pill-dot waiting"></span>
      <span class="pill-title">__SAFE_TITLE__</span>
      __APP_BADGE__
      <span id="pill-meta" class="pill-meta">connecting...</span>
      <span id="pill-mode" class="__MODE_BADGE_CLS__" title="Input mode (pointer/touch)">__MODE_LABEL__</span>
      <span id="pill-ctrl" class="__CTRL_BADGE_CLS__" title="Linux Ctrl mapped to iOS Cmd">__CTRL_LABEL__</span>
      <span id="pill-gamepad" class="pill-badge" style="display:none" title="Connected Gamepad">&#127918; Gamepad</span>
      <button id="btn-rotate" class="pill-btn" type="button" title="Toggle Portrait / Landscape (Shift+Click: +90 deg; Ctrl+Shift+R: device orientation)">&#8635; 0&deg;</button>
      <button id="btn-palette" class="pill-btn" type="button" title="Mission Control Command Palette (Ctrl+Shift+P)">&#8984;</button>
    </div>
  </div>
  <div id="hud-backdrop" aria-hidden="true">
    <section id="hud-palette" role="dialog" aria-label="Mission Control Command Palette">
      <div class="hud-header">
        <span class="hud-heading">&#8984; Mission Control <span class="hud-kbd">Ctrl+Shift+P</span></span>
        <button id="hud-close" class="pill-btn" type="button" title="Close (Esc)">Esc</button>
      </div>
      <div class="hud-grid">
        <button class="hud-cmd" type="button" data-hud-cmd="screenshot">
          <span>Screenshot</span>
          <span class="hud-cmd-sub">Ctrl+Shift+S</span>
        </button>
        <button class="hud-cmd" type="button" data-action="biometric_match">
          <span>Face ID Match</span>
          <span class="hud-cmd-sub">Ctrl+Shift+B</span>
        </button>
        <button class="hud-cmd" type="button" data-action="biometric_nomatch">
          <span>Face ID Fail</span>
          <span class="hud-cmd-sub">biometric_nomatch</span>
        </button>
        <button class="hud-cmd" type="button" data-action="appswitcher">
          <span>App Switcher</span>
          <span class="hud-cmd-sub">appswitcher</span>
        </button>
        <button class="hud-cmd" type="button" data-action="home">
          <span>Home</span>
          <span class="hud-cmd-sub">Ctrl+Shift+H</span>
        </button>
        <button class="hud-cmd" type="button" data-action="shake">
          <span>Shake</span>
          <span class="hud-cmd-sub">shake</span>
        </button>
        <button class="hud-cmd" type="button" data-action="lock">
          <span>Lock</span>
          <span class="hud-cmd-sub">button lock</span>
        </button>
        <button class="hud-cmd" type="button" data-hud-cmd="rotate">
          <span>Rotate</span>
          <span class="hud-cmd-sub">Ctrl+Shift+R</span>
        </button>
        <button id="hud-btn-dynresize" class="hud-cmd" type="button" data-hud-cmd="toggle_dynamic_resize">
          <span>Dynamic Resize</span>
          <span id="hud-dynresize-sub" class="hud-cmd-sub">__DYN_RESIZE_LABEL__</span>
        </button>
      </div>
      <form id="hud-paste-form" class="hud-paste-row">
        <input id="hud-paste-input" type="text" autocomplete="off" spellcheck="false" placeholder="Paste Text to iPad and press Enter...">
        <button class="pill-btn" type="submit">Send Text</button>
      </form>
      <div id="hud-telemetry" class="hud-telemetry">
        <span>FPS <strong id="hud-tel-fps">--</strong></span>
        <span>Size <strong id="hud-tel-res">--</strong></span>
        <span>Mode <strong id="hud-tel-mode">__SAFE_INPUT_MODE__</strong></span>
        <span>Seq <strong id="hud-tel-seq">0</strong></span>
        <span>PNG Cache <strong id="hud-tel-cache">0 hits / 0 enc</strong></span>
      </div>
    </section>
  </div>
  <main id="viewport">
    <img id="screen" src="/stream" alt="__SAFE_TITLE__" draggable="false">
  </main>
  <script>
    (function () {
      "use strict";
      const viewportEl = document.getElementById("viewport");
      const screenEl = document.getElementById("screen");
      const dotEl = document.getElementById("pill-dot");
      const metaEl = document.getElementById("pill-meta");
      const modeEl = document.getElementById("pill-mode");
      const ctrlEl = document.getElementById("pill-ctrl");
      const gamepadEl = document.getElementById("pill-gamepad");
      const rotateBtn = document.getElementById("btn-rotate");
      const paletteBtn = document.getElementById("btn-palette");
      const hudBackdrop = document.getElementById("hud-backdrop");
      const hudCloseBtn = document.getElementById("hud-close");
      const hudDynResizeSub = document.getElementById("hud-dynresize-sub");
      const hudPasteForm = document.getElementById("hud-paste-form");
      const hudPasteInput = document.getElementById("hud-paste-input");
      const hudTelFps = document.getElementById("hud-tel-fps");
      const hudTelRes = document.getElementById("hud-tel-res");
      const hudTelMode = document.getElementById("hud-tel-mode");
      const hudTelSeq = document.getElementById("hud-tel-seq");
      const hudTelCache = document.getElementById("hud-tel-cache");
      let inputMode = "__SAFE_INPUT_MODE__";
      let hwkbEnabled = __HWKB_JS__;
      let dynamicResizeEnabled = __DYN_RESIZE_JS__;
      const resizeDebounceMs = __DYN_DEBOUNCE_MS__;
      let paletteOpen = false;
      let lastHealthSeq = null;
      let lastHealthTs = 0;

      const SPECIAL_KEY_TO_KVK = {
        Enter: 0x24,
        Backspace: 0x33,
        Tab: 0x30,
        Escape: 0x35,
        Delete: 0x75,
        Home: 0x73,
        End: 0x77,
        PageUp: 0x74,
        PageDown: 0x79,
        ArrowLeft: 0x7B,
        ArrowRight: 0x7C,
        ArrowDown: 0x7D,
        ArrowUp: 0x7E
      };

      const MODIFIER_CODE_TO_KVK = {
        ControlLeft: 0x3B,
        ControlRight: 0x3E,
        MetaLeft: 0x37,
        MetaRight: 0x36,
        ShiftLeft: 0x38,
        ShiftRight: 0x3C,
        AltLeft: 0x3A,
        AltRight: 0x3D
      };

      const CODE_TO_KVK = {
        KeyA: 0x00, KeyS: 0x01, KeyD: 0x02, KeyF: 0x03, KeyH: 0x04, KeyG: 0x05,
        KeyZ: 0x06, KeyX: 0x07, KeyC: 0x08, KeyV: 0x09, KeyB: 0x0B, KeyQ: 0x0C,
        KeyW: 0x0D, KeyE: 0x0E, KeyR: 0x0F, KeyY: 0x10, KeyT: 0x11,
        Digit1: 0x12, Digit2: 0x13, Digit3: 0x14, Digit4: 0x15, Digit6: 0x16,
        Digit5: 0x17, Equal: 0x18, Digit9: 0x19, Digit7: 0x1A, Minus: 0x1B,
        Digit8: 0x1C, Digit0: 0x1D, BracketRight: 0x1E, KeyO: 0x1F, KeyU: 0x20,
        BracketLeft: 0x21, KeyI: 0x22, KeyP: 0x23, Enter: 0x24, KeyL: 0x25,
        KeyJ: 0x26, Quote: 0x27, KeyK: 0x28, Semicolon: 0x29, Backslash: 0x2A,
        Comma: 0x2B, Slash: 0x2C, KeyN: 0x2D, KeyM: 0x2E, Period: 0x2F,
        Tab: 0x30, Space: 0x31, Backquote: 0x32, Backspace: 0x33, Escape: 0x35
      };

      let pending = [];
      let flushTimer = null;
      let statusOverrideUntil = 0;

      function flushInput() {
        flushTimer = null;
        if (pending.length === 0) return;
        const batch = pending;
        pending = [];
        const body = batch.length === 1 ? JSON.stringify(batch[0]) : JSON.stringify(batch);
        fetch("/input", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: body,
          keepalive: true
        }).catch(function () {});
      }

      function sendEvent(ev, immediate) {
        pending.push(ev);
        if (immediate) {
          if (flushTimer !== null) {
            clearTimeout(flushTimer);
            flushTimer = null;
          }
          flushInput();
        } else if (flushTimer === null) {
          flushTimer = setTimeout(flushInput, 12);
        }
      }

      function normCoords(e) {
        const rect = screenEl.getBoundingClientRect();
        if (rect.width <= 0 || rect.height <= 0) {
          return { x: 0.5, y: 0.5 };
        }
        const x = Math.max(0, Math.min(1, (e.clientX - rect.left) / rect.width));
        const y = Math.max(0, Math.min(1, (e.clientY - rect.top) / rect.height));
        return { x: x, y: y };
      }

      function mapButton(btn) {
        if (btn === 1) return 2;
        if (btn === 2) return 3;
        return 1;
      }

      let pointerActive = false;
      let activeButton = 1;
      let lastMoveAt = 0;
      let lastRightPointerDownAt = 0;

      screenEl.addEventListener("contextmenu", function (e) {
        e.preventDefault();
        // Forward synthetic / touchpad two-finger contextmenu when no right pointerdown fired.
        if (performance.now() - lastRightPointerDownAt > 250) {
          const pt = normCoords(e);
          sendEvent({ type: "mouse_down", button: 3, x: pt.x, y: pt.y }, false);
          sendEvent({ type: "mouse_up", button: 3, x: pt.x, y: pt.y }, true);
        }
      });

      screenEl.addEventListener("pointerdown", function (e) {
        e.preventDefault();
        try { screenEl.setPointerCapture(e.pointerId); } catch (_) {}
        pointerActive = true;
        activeButton = mapButton(e.button);
        if (activeButton === 3) {
          lastRightPointerDownAt = performance.now();
        }
        const pt = normCoords(e);
        sendEvent({ type: "mouse_down", button: activeButton, x: pt.x, y: pt.y }, true);
      });

      screenEl.addEventListener("pointermove", function (e) {
        if (!pointerActive && inputMode !== "pointer") return;
        const now = performance.now();
        if (now - lastMoveAt < 12) return;
        lastMoveAt = now;
        const pt = normCoords(e);
        sendEvent({ type: "mouse_move", x: pt.x, y: pt.y, buttons: e.buttons || 0 }, false);
      });

      function finishPointer(e) {
        if (!pointerActive) return;
        pointerActive = false;
        try { screenEl.releasePointerCapture(e.pointerId); } catch (_) {}
        const pt = normCoords(e);
        sendEvent({ type: "mouse_up", button: activeButton, x: pt.x, y: pt.y }, true);
      }

      screenEl.addEventListener("pointerup", finishPointer);
      screenEl.addEventListener("pointercancel", finishPointer);

      screenEl.addEventListener("wheel", function (e) {
        e.preventDefault();
        const pt = normCoords(e);
        const modeScale = e.deltaMode === 1 ? 16 : (e.deltaMode === 2 ? 400 : 1);
        const rawX = (e.deltaX || 0) * modeScale;
        const rawY = (e.deltaY || 0) * modeScale;
        if (e.ctrlKey) {
          const scale = Math.max(0.25, Math.min(4.0, Math.exp(-rawY / 200)));
          if (Math.abs(scale - 1.0) >= 0.005) {
            sendEvent({ type: "pinch", x: pt.x, y: pt.y, scale: scale }, true);
          }
          return;
        }
        const dx = -Math.sign(rawX) * Math.min(3, Math.abs(rawX) / 40);
        const dy = -Math.sign(rawY) * Math.min(3, Math.abs(rawY) / 40);
        if (dx !== 0 || dy !== 0) {
          sendEvent({ type: "scroll", x: pt.x, y: pt.y, dx: dx, dy: dy }, true);
        }
      }, { passive: false });

      function flashStatus(msg) {
        metaEl.textContent = msg;
        statusOverrideUntil = Date.now() + 2500;
      }

      function setPaletteOpen(open) {
        paletteOpen = !!open;
        hudBackdrop.classList.toggle("open", paletteOpen);
        hudBackdrop.setAttribute("aria-hidden", paletteOpen ? "false" : "true");
        if (paletteOpen) {
          pollHealth();
        } else if (document.activeElement === hudPasteInput) {
          hudPasteInput.blur();
        }
      }

      function downloadScreenshot() {
        const a = document.createElement("a");
        a.href = "/frame.png?download=1&t=" + Date.now();
        a.download = "";
        document.body.appendChild(a);
        a.click();
        a.remove();
        flashStatus("screenshot downloaded");
      }

      async function triggerAction(action, label) {
        try {
          const res = await fetch("/action", {
            method: "POST",
            headers: { "Content-Type": "application/json" },
            body: JSON.stringify({ action: action })
          });
          if (res.ok) {
            flashStatus((label || action) + " sent");
            pollHealth();
          }
        } catch (_) {}
      }

      async function triggerRotate(body) {
        try {
          const res = await fetch("/rotate", {
            method: "POST",
            headers: { "Content-Type": "application/json" },
            body: JSON.stringify(body || { toggle: true })
          });
          if (res.ok) {
            const data = await res.json();
            if (typeof data.rotate === "number") {
              rotateBtn.innerHTML = "&#8635; " + data.rotate + "&deg;";
            }
            pollHealth();
          }
        } catch (_) {}
      }

      function isEditableTarget(target) {
        if (!target || !target.tagName) return false;
        const tag = target.tagName.toUpperCase();
        return tag === "INPUT" || tag === "TEXTAREA" || !!target.isContentEditable;
      }

      window.addEventListener("keydown", function (e) {
        if (e.ctrlKey && e.shiftKey) {
          if (e.code === "KeyP") {
            e.preventDefault();
            if (!e.repeat) setPaletteOpen(!paletteOpen);
            return;
          }
          if (e.code === "KeyB") {
            e.preventDefault();
            if (!e.repeat) triggerAction("biometric_match", "Face ID Match");
            return;
          }
          if (e.code === "KeyH") {
            e.preventDefault();
            if (!e.repeat) triggerAction("home", "Home");
            return;
          }
          if (e.code === "KeyS") {
            e.preventDefault();
            if (!e.repeat) downloadScreenshot();
            return;
          }
          if (e.code === "KeyR") {
            e.preventDefault();
            if (!e.repeat) {
              sendEvent({ type: "orientation", toggle: true }, true);
            }
            return;
          }
        }
        if (paletteOpen && e.key === "Escape") {
          e.preventDefault();
          setPaletteOpen(false);
          return;
        }
        if (paletteOpen || isEditableTarget(e.target)) {
          return;
        }
        const modKvk = MODIFIER_CODE_TO_KVK[e.code];
        if (modKvk !== undefined) {
          if (!e.repeat) {
            sendEvent({ type: "key_down", keycode: modKvk }, true);
          }
          return;
        }
        if (e.ctrlKey || e.metaKey) {
          if (e.ctrlKey && e.shiftKey && e.code === "KeyI") return;
          const comboKvk = CODE_TO_KVK[e.code] !== undefined ? CODE_TO_KVK[e.code] : SPECIAL_KEY_TO_KVK[e.key];
          if (comboKvk !== undefined) {
            e.preventDefault();
            sendEvent({ type: "key_down", keycode: comboKvk }, true);
          }
          return;
        }
        const kvk = SPECIAL_KEY_TO_KVK[e.key];
        if (kvk !== undefined) {
          e.preventDefault();
          sendEvent({ type: "key_down", keycode: kvk }, true);
        } else if (e.key && e.key.length === 1 && !e.altKey) {
          e.preventDefault();
          sendEvent({ type: "text", text: e.key }, true);
        }
      });

      window.addEventListener("keyup", function (e) {
        if (e.ctrlKey && e.shiftKey && (e.code === "KeyR" || e.code === "KeyP" || e.code === "KeyB" || e.code === "KeyH" || e.code === "KeyS")) {
          e.preventDefault();
          return;
        }
        if (paletteOpen || isEditableTarget(e.target)) {
          return;
        }
        const modKvk = MODIFIER_CODE_TO_KVK[e.code];
        if (modKvk !== undefined) {
          sendEvent({ type: "key_up", keycode: modKvk }, true);
          return;
        }
        if (e.ctrlKey || e.metaKey) {
          const comboKvk = CODE_TO_KVK[e.code] !== undefined ? CODE_TO_KVK[e.code] : SPECIAL_KEY_TO_KVK[e.key];
          if (comboKvk !== undefined) {
            e.preventDefault();
            sendEvent({ type: "key_up", keycode: comboKvk }, true);
          }
          return;
        }
        const kvk = SPECIAL_KEY_TO_KVK[e.key];
        if (kvk !== undefined) {
          e.preventDefault();
          sendEvent({ type: "key_up", keycode: kvk }, true);
        }
      });

      // Live rotation button in hover pill
      rotateBtn.addEventListener("click", function (e) {
        e.preventDefault();
        e.stopPropagation();
        triggerRotate(e.shiftKey ? { step: 90 } : { toggle: true });
      });

      // Mission Control Command Palette HUD controls
      paletteBtn.addEventListener("click", function (e) {
        e.preventDefault();
        e.stopPropagation();
        setPaletteOpen(!paletteOpen);
      });
      hudCloseBtn.addEventListener("click", function (e) {
        e.preventDefault();
        setPaletteOpen(false);
      });
      hudBackdrop.addEventListener("click", function (e) {
        if (e.target === hudBackdrop) {
          setPaletteOpen(false);
        }
      });
      hudBackdrop.querySelectorAll("[data-action]").forEach(function (btn) {
        btn.addEventListener("click", function () {
          const action = btn.getAttribute("data-action");
          const label = btn.querySelector("span") ? btn.querySelector("span").textContent : action;
          triggerAction(action, label);
          setPaletteOpen(false);
        });
      });
      hudBackdrop.querySelectorAll("[data-hud-cmd]").forEach(function (btn) {
        btn.addEventListener("click", function () {
          const cmd = btn.getAttribute("data-hud-cmd");
          if (cmd === "screenshot") {
            downloadScreenshot();
            setPaletteOpen(false);
          } else if (cmd === "rotate") {
            triggerRotate({ toggle: true });
          } else if (cmd === "toggle_dynamic_resize") {
            dynamicResizeEnabled = !dynamicResizeEnabled;
            if (hudDynResizeSub) {
              hudDynResizeSub.textContent = dynamicResizeEnabled ? "ON" : "OFF";
            }
            flashStatus("dynamic resize " + (dynamicResizeEnabled ? "ON" : "OFF"));
            if (dynamicResizeEnabled) {
              scheduleViewportResize(true);
            }
          }
        });
      });
      hudPasteForm.addEventListener("submit", function (e) {
        e.preventDefault();
        const txt = hudPasteInput.value;
        if (!txt) return;
        sendEvent({ type: "text", text: txt }, true);
        hudPasteInput.value = "";
        flashStatus("sent " + txt.length + " chars");
        setPaletteOpen(false);
      });

      // HTML5 drag-and-drop file upload on viewport
      let dragDepth = 0;
      viewportEl.addEventListener("dragenter", function (e) {
        e.preventDefault();
        dragDepth += 1;
        viewportEl.classList.add("drag-active");
      });
      viewportEl.addEventListener("dragover", function (e) {
        e.preventDefault();
        if (e.dataTransfer) e.dataTransfer.dropEffect = "copy";
      });
      viewportEl.addEventListener("dragleave", function (e) {
        e.preventDefault();
        dragDepth = Math.max(0, dragDepth - 1);
        if (dragDepth === 0) viewportEl.classList.remove("drag-active");
      });
      viewportEl.addEventListener("drop", async function (e) {
        e.preventDefault();
        dragDepth = 0;
        viewportEl.classList.remove("drag-active");
        const files = e.dataTransfer && e.dataTransfer.files;
        if (!files || files.length === 0) return;
        for (let i = 0; i < files.length; i++) {
          const file = files[i];
          try {
            const res = await fetch("/upload", {
              method: "POST",
              headers: {
                "X-Filename": encodeURIComponent(file.name || "upload.bin"),
                "Content-Type": file.type || "application/octet-stream"
              },
              body: file
            });
            if (res.ok) {
              const info = await res.json();
              metaEl.textContent = "uploaded " + (info.filename || file.name);
              statusOverrideUntil = Date.now() + 3000;
            }
          } catch (_) {}
        }
      });

      async function pollHealth() {
        try {
          const res = await fetch("/health", { cache: "no-store" });
          if (!res.ok) throw new Error("status " + res.status);
          const h = await res.json();
          if (typeof h.rotate === "number") {
            rotateBtn.innerHTML = "&#8635; " + h.rotate + "&deg;";
          }
          if (typeof h.ctrl_as_cmd === "boolean") {
            ctrlEl.textContent = h.ctrl_as_cmd ? "Ctrl\u2192Cmd" : "Ctrl";
            ctrlEl.classList.toggle("active", h.ctrl_as_cmd);
          }
          if (typeof h.input_mode === "string") {
            inputMode = h.input_mode;
            if (modeEl) {
              modeEl.textContent = h.input_mode === "pointer" ? "Pointer" : "Touch";
              modeEl.classList.toggle("active", h.input_mode === "pointer");
            }
          }
          if (typeof h.hwkb === "boolean") {
            hwkbEnabled = h.hwkb;
          }
          const nowTs = performance.now();
          let liveFps = typeof h.fps === "number" ? h.fps : 0;
          if (typeof h.seq === "number" && lastHealthSeq !== null && lastHealthTs > 0) {
            const dtSec = (nowTs - lastHealthTs) / 1000.0;
            if (dtSec > 0.1) {
              liveFps = Math.max(0, (h.seq - lastHealthSeq) / dtSec);
            }
          }
          if (typeof h.seq === "number") {
            lastHealthSeq = h.seq;
            lastHealthTs = nowTs;
          }
          if (hudTelFps) hudTelFps.textContent = liveFps.toFixed(1);
          if (hudTelRes) {
            hudTelRes.textContent = (h.output_width && h.output_height)
              ? (h.output_width + " \u00d7 " + h.output_height)
              : "--";
          }
          if (hudTelMode && typeof h.input_mode === "string") hudTelMode.textContent = h.input_mode;
          if (hudTelSeq) hudTelSeq.textContent = String(h.seq || 0);
          if (hudTelCache) {
            hudTelCache.textContent = (h.png_cache_hits || 0) + " hits / " + (h.png_encodes || 0) + " enc";
          }
          if (Date.now() < statusOverrideUntil) return;
          if (h.ok && h.output_width && h.output_height) {
            dotEl.classList.remove("waiting");
            metaEl.textContent = h.output_width + "x" + h.output_height + " · seq " + (h.seq || 0);
          } else {
            dotEl.classList.add("waiting");
            metaEl.textContent = "waiting for frame...";
          }
        } catch (_) {
          dotEl.classList.add("waiting");
          metaEl.textContent = "reconnecting...";
        }
      }

      // Dynamic viewport resize via ResizeObserver -> POST /resize (debounced)
      let resizeTimer = null;
      let lastSentResizeKey = "";

      function postViewportResize(width, height) {
        const w = Math.max(1, Math.round(width));
        const h = Math.max(1, Math.round(height));
        const scale = (typeof window.devicePixelRatio === "number" && window.devicePixelRatio > 0)
          ? window.devicePixelRatio
          : 1.0;
        const key = w + "x" + h + "@" + scale.toFixed(2);
        if (key === lastSentResizeKey) return;
        lastSentResizeKey = key;
        fetch("/resize", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ width: w, height: h, scale: scale })
        }).catch(function () {});
      }

      function scheduleViewportResize(immediate) {
        if (!dynamicResizeEnabled) return;
        const rect = viewportEl.getBoundingClientRect();
        const w = Math.round(rect.width || window.innerWidth || 0);
        const h = Math.round(rect.height || window.innerHeight || 0);
        if (w <= 0 || h <= 0) return;
        if (resizeTimer !== null) {
          clearTimeout(resizeTimer);
          resizeTimer = null;
        }
        if (immediate) {
          lastSentResizeKey = "";
          postViewportResize(w, h);
        } else {
          const delay = Math.max(50, resizeDebounceMs);
          resizeTimer = setTimeout(function () {
            resizeTimer = null;
            postViewportResize(w, h);
          }, delay);
        }
      }

      if (typeof ResizeObserver !== "undefined") {
        const ro = new ResizeObserver(function () {
          scheduleViewportResize(false);
        });
        ro.observe(viewportEl);
      } else {
        window.addEventListener("resize", function () {
          scheduleViewportResize(false);
        });
      }

      // HTML5 Gamepad API polling loop -> POST /input ({type:"gamepad",...})
      const GAMEPAD_BUTTON_MAP = {
        0: "a",
        1: "b",
        2: "x",
        3: "y",
        4: "l1",
        5: "r1",
        6: "l2",
        7: "r2",
        12: "up",
        13: "down",
        14: "left",
        15: "right"
      };
      const GAMEPAD_DEADZONE = 0.08;
      const GAMEPAD_AXIS_EPS = 0.02;
      const gamepadState = {};
      let gamepadRafId = null;

      function applyDeadzone(v) {
        const n = typeof v === "number" && isFinite(v) ? Math.max(-1, Math.min(1, v)) : 0;
        return Math.abs(n) < GAMEPAD_DEADZONE ? 0 : n;
      }

      function updateGamepadBadge(pads) {
        if (!gamepadEl) return;
        if (pads.length > 0) {
          gamepadEl.style.display = "inline-flex";
          gamepadEl.classList.add("active");
          gamepadEl.textContent = pads.length === 1 ? "\uD83C\uDFAE Gamepad" : ("\uD83C\uDFAE Gamepad \u00d7" + pads.length);
          gamepadEl.title = pads.map(function (p) { return p.id || ("Gamepad " + p.index); }).join(", ");
        } else {
          gamepadEl.style.display = "none";
          gamepadEl.classList.remove("active");
        }
      }

      function pollGamepadsFrame() {
        gamepadRafId = null;
        if (!navigator || typeof navigator.getGamepads !== "function") return;
        const rawPads = navigator.getGamepads() || [];
        const activePads = [];
        for (let i = 0; i < rawPads.length; i++) {
          const gp = rawPads[i];
          if (gp && gp.connected) {
            activePads.push(gp);
          }
        }
        updateGamepadBadge(activePads);

        const activeIndices = {};
        for (let p = 0; p < activePads.length; p++) {
          const gp = activePads[p];
          const idx = gp.index;
          activeIndices[idx] = true;
          let prev = gamepadState[idx];
          if (!prev) {
            prev = { buttons: {}, left: [0, 0], right: [0, 0] };
            gamepadState[idx] = prev;
          }
          const btns = gp.buttons || [];
          for (const bIdxStr in GAMEPAD_BUTTON_MAP) {
            const bIdx = Number(bIdxStr);
            const name = GAMEPAD_BUTTON_MAP[bIdxStr];
            const bObj = btns[bIdx];
            const pressed = !!(bObj && (bObj.pressed || bObj.value > 0.5));
            if (!!prev.buttons[name] !== pressed) {
              prev.buttons[name] = pressed;
              sendEvent({ type: "gamepad", button: name, state: pressed ? "down" : "up" }, true);
            }
          }
          const axes = gp.axes || [];
          if (axes.length >= 2) {
            const lx = applyDeadzone(axes[0]);
            const ly = applyDeadzone(axes[1]);
            if (Math.abs(lx - prev.left[0]) >= GAMEPAD_AXIS_EPS || Math.abs(ly - prev.left[1]) >= GAMEPAD_AXIS_EPS) {
              prev.left = [lx, ly];
              sendEvent({ type: "gamepad", stick: "left", x: lx, y: ly }, false);
            }
          }
          if (axes.length >= 4) {
            const rx = applyDeadzone(axes[2]);
            const ry = applyDeadzone(axes[3]);
            if (Math.abs(rx - prev.right[0]) >= GAMEPAD_AXIS_EPS || Math.abs(ry - prev.right[1]) >= GAMEPAD_AXIS_EPS) {
              prev.right = [rx, ry];
              sendEvent({ type: "gamepad", stick: "right", x: rx, y: ry }, false);
            }
          }
        }
        for (const k in gamepadState) {
          if (!activeIndices[k]) {
            delete gamepadState[k];
          }
        }
        if (activePads.length > 0) {
          gamepadRafId = requestAnimationFrame(pollGamepadsFrame);
        }
      }

      function startGamepadPolling() {
        if (gamepadRafId === null) {
          gamepadRafId = requestAnimationFrame(pollGamepadsFrame);
        }
      }

      window.addEventListener("gamepadconnected", function (e) {
        flashStatus("gamepad connected");
        startGamepadPolling();
      });
      window.addEventListener("gamepaddisconnected", function () {
        flashStatus("gamepad disconnected");
        pollGamepadsFrame();
      });
      if (navigator && typeof navigator.getGamepads === "function") {
        pollGamepadsFrame();
      }

      pollHealth();
      setInterval(pollHealth, 2500);
    })();
  </script>
</body>
</html>
"###;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_upload_and_screenshot_filenames() {
        assert_eq!(
            sanitize_upload_filename(Some("../../notes%20with%20spaces%20%281%29.txt")),
            "notes with spaces (1).txt"
        );
        assert_eq!(sanitize_upload_filename(Some("..")), "upload.bin");
        assert_eq!(sanitize_upload_filename(Some(".hidden")), "hidden");
        assert_eq!(sanitize_upload_filename(None), "upload.bin");
        assert_eq!(
            screenshot_download_filename("com.example.PowerHud", "Power HUD App"),
            "com.example.PowerHud-screenshot.png"
        );
    }

    #[test]
    fn render_html_contains_expected_markers() {
        let html = String::from_utf8(render_kiosk_html(
            "Settings <Kiosk>",
            "com.apple.Preferences",
            true,
            BridgeInputMode::Pointer,
            true,
            true,
            80.0,
        ))
        .expect("utf8");
        assert!(html.contains("Settings &lt;Kiosk&gt;"));
        assert!(html.contains("com.apple.Preferences"));
        assert!(html.contains("Mission Control"));
        assert!(html.contains("Ctrl+Shift+P"));
        assert!(html.contains("Ctrl→Cmd"));
        assert!(html.contains("getGamepads"));
        assert!(html.contains("ResizeObserver"));
        assert!(html.contains(r#""/resize""#));
        assert!(html.contains("pill-gamepad"));
        assert!(html.contains("hud-btn-dynresize"));
        assert!(html.contains("png_cache_hits"));
        assert!(html.contains("/frame.png?download=1"));
    }
}
