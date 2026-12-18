# SPDX-License-Identifier: Apache-2.0
# Pure-sandbox checks for onix-ios Leap #3 (App-First Launch Feel):
# - Fuzzy human app name resolution (`onix-ios resolve-app` & `onix-ios open`)
# - One-command `.ipa` direct execution (`onix-ios run-ipa` with binary bplist00 Info.plist)
# - `install-mime-handlers` emitting `Exec=<bin> run-ipa %f`
# - Instant LaunchScreen splash wiring (PNG -> PPM P6 conversion + `--splash-icon` / `--splash-text`)
# - PipeWire / PulseAudio app-tagged `PULSE_PROP` & `PIPEWIRE_PROPS` (preserving user overrides)
# - Leap #1/#2/#4 flag forwarding (`--hide-host-cursor`/`--show-host-cursor`, `--gamepad`/`--no-gamepad`,
#   `--dynamic-resize`/`--no-dynamic-resize`, `--splash`/`--no-splash`)
# - ShellCheck cleanliness
{ pkgs, self, system, packages }:

let
  inherit (pkgs) lib;
in
lib.optionalAttrs (system == "x86_64-linux") {
  x86sim-app-first-check =
    let
      onixIos = packages.onix-ios;
    in
    pkgs.runCommand "onix-darwin-x86sim-app-first-check"
      {
        nativeBuildInputs = [
          pkgs.jq
          pkgs.python3
          pkgs.shellcheck
        ];
      }
      ''
        set -euo pipefail

        BIN="${onixIos}/bin/onix-ios"
        test -x "$BIN"

        # Verify ShellCheck passes cleanly on the generated launcher script
        shellcheck "$BIN"

        tmp="$(mktemp -d)"
        trap 'rm -rf "$tmp"' EXIT

        export HOME="$tmp/home"
        export X86SIM_DATA="$tmp/data"
        export XDG_RUNTIME_DIR="$tmp/run"
        export XDG_DATA_HOME="$tmp/xdg-data"
        export XDG_CACHE_HOME="$tmp/xdg-cache"
        export WAYLAND_DISPLAY="wayland-1"
        export DISPLAY=""
        unset PULSE_PROP PIPEWIRE_PROPS || true
        mkdir -p "$HOME" "$X86SIM_DATA" "$XDG_RUNTIME_DIR" "$XDG_DATA_HOME" "$XDG_CACHE_HOME"

        # 1. Fuzzy human app name resolution (`resolve-app`)
        "$BIN" resolve-app Safari | jq -e '
          .ok == true
          and .query == "Safari"
          and .bundle_id == "com.apple.mobilesafari"
          and .name == "Safari"
          and .source == "builtin"
        ' >/dev/null

        "$BIN" resolve-app settings | jq -e '
          .ok == true
          and .query == "settings"
          and .bundle_id == "com.apple.Preferences"
          and .name == "Settings"
          and .source == "builtin"
        ' >/dev/null

        "$BIN" resolve-app browser | jq -e '.ok == true and .bundle_id == "com.apple.mobilesafari"' >/dev/null
        "$BIN" resolve-app Maps | jq -e '.ok == true and .bundle_id == "com.apple.Maps"' >/dev/null
        "$BIN" resolve-app files | jq -e '.ok == true and .bundle_id == "com.apple.DocumentsApp"' >/dev/null
        "$BIN" resolve-app notes | jq -e '.ok == true and .bundle_id == "com.apple.mobilenotes"' >/dev/null
        "$BIN" resolve-app com.example.DirectApp | jq -e '
          .ok == true
          and .bundle_id == "com.example.DirectApp"
          and .source == "bundle-id"
        ' >/dev/null

        cat >"$tmp/listapps.json" <<'JSON'
{
  "com.example.Custom": {
    "ApplicationType": "User",
    "CFBundleDisplayName": "My Custom App",
    "CFBundleName": "Custom"
  },
  "com.example.SketchBook": {
    "ApplicationType": "User",
    "CFBundleName": "SketchBook Pro"
  }
}
JSON

        "$BIN" resolve-app "My Custom App" --listapps-json "$tmp/listapps.json" | jq -e '
          .ok == true
          and .query == "My Custom App"
          and .bundle_id == "com.example.Custom"
          and .name == "My Custom App"
          and .source == "listapps"
        ' >/dev/null

        "$BIN" resolve-app --listapps-json "$tmp/listapps.json" sketchbook | jq -e '
          .ok == true
          and .bundle_id == "com.example.SketchBook"
          and .name == "SketchBook Pro"
        ' >/dev/null

        # Unresolvable name must fail cleanly with non-zero exit
        set +e
        "$BIN" resolve-app "DefinitelyNotAnAppXYZ" --listapps-json "$tmp/listapps.json" >/dev/null 2>&1
        unres_rc=$?
        set -e
        test "$unres_rc" -ne 0

        # 2. `onix-ios open Safari --dry-run` defaults to seamless + Leap #1/#2/#3/#4 fields + PipeWire tagging
        "$BIN" open Safari --dry-run | jq -e '
          .ok == true
          and .action == "dry-run"
          and .seamless == true
          and .app == "com.apple.mobilesafari"
          and .app_id == "dev.onixos.ios.com.apple.mobilesafari"
          and .title == "Safari"
          and .trim_chrome == true
          and .input_mode == "pointer"
          and .kiosk == "close"
          and .splash == true
          and .splash_text == "Opening Safari..."
          and .hide_host_cursor == true
          and .gamepad == true
          and .dynamic_resize == false
          and (.pulse_prop | contains("Safari (iPad)"))
          and (.pulse_prop | contains("application.icon_name=onix-ios-com.apple.mobilesafari"))
          and (.pulse_prop | contains("media.role=production"))
          and (.pipewire_props | contains("Safari (iPad)"))
        ' >/dev/null

        # 2a. `--no-seamless` opts back into classic non-seamless app launch
        "$BIN" open Safari --no-seamless --dry-run | jq -e '
          .ok == true
          and .seamless == false
          and .app == "com.apple.mobilesafari"
          and .app_id == "com.apple.mobilesafari"
        ' >/dev/null

        # 2b. `open` with --listapps-json and explicit flag overrides
        "$BIN" open "My Custom App" --listapps-json "$tmp/listapps.json" \
          --show-host-cursor --no-gamepad --no-splash --dynamic-resize --dry-run | jq -e '
          .ok == true
          and .app == "com.example.Custom"
          and .title == "My Custom App"
          and .hide_host_cursor == false
          and .gamepad == false
          and .splash == false
          and .dynamic_resize == true
          and (.pulse_prop | contains("My Custom App (iPad)"))
        ' >/dev/null

        # 2c. Touch mode defaults hide_host_cursor=false; user PULSE_PROP override is preserved
        PULSE_PROP="application.name=UserCustomAudio" "$BIN" --iphone --status | jq -e '
          .ok == true
          and .action == "status"
          and .input_mode == "touch"
          and .hide_host_cursor == false
          and .gamepad == true
          and .dynamic_resize == false
          and .splash == false
          and .pulse_prop == "application.name=UserCustomAudio"
        ' >/dev/null

        # 3. Synthetic `.ipa` with binary bplist00 Info.plist + icon -> `onix-ios run-ipa --dry-run`
        python3 - "$tmp/TestApp.ipa" <<"PY"
import plistlib, struct, sys, zipfile, zlib

ipa_path = sys.argv[1]

def make_png(w, h, r, g, b, a):
    def chunk(ct, data):
        return struct.pack(">I", len(data)) + ct + data + struct.pack(">I", zlib.crc32(ct + data) & 0xFFFFFFFF)
    ihdr = struct.pack(">IIBBBBB", w, h, 8, 6, 0, 0, 0)
    raw = bytearray()
    row = bytes([r, g, b, a]) * w
    for _ in range(h):
        raw.append(0)
        raw.extend(row)
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", ihdr) + chunk(b"IDAT", zlib.compress(bytes(raw), 6)) + chunk(b"IEND", b"")

plist_bytes = plistlib.dumps(
    {
        "CFBundleIdentifier": "com.example.TestApp",
        "CFBundleDisplayName": "Test App",
        "CFBundleName": "TestApp",
        "CFBundleIcons": {
            "CFBundlePrimaryIcon": {
                "CFBundleIconFiles": ["AppIcon60x60"]
            }
        },
    },
    fmt=plistlib.FMT_BINARY,
)
assert plist_bytes[:8] == b"bplist00"

with zipfile.ZipFile(ipa_path, "w", compression=zipfile.ZIP_DEFLATED) as zf:
    zf.writestr("Payload/TestApp.app/Info.plist", plist_bytes)
    zf.writestr("Payload/TestApp.app/AppIcon60x60@2x.png", make_png(8, 8, 20, 140, 240, 255))
PY

        "$BIN" run-ipa "$tmp/TestApp.ipa" --dry-run | jq -e \
          --arg ipa "$tmp/TestApp.ipa" '
          .ok == true
          and .action == "run-ipa"
          and .dry_run == true
          and .ipa_path == $ipa
          and .bundle_id == "com.example.TestApp"
          and .name == "Test App"
          and .device == "onix-ipad"
          and .icon_entry == "Payload/TestApp.app/AppIcon60x60@2x.png"
        ' >/dev/null

        # 4. `install-mime-handlers` now points Exec= at `run-ipa %f`
        "$BIN" install-mime-handlers \
          --output-dir "$tmp/mime-apps" \
          --mime-dir "$tmp/mime" \
          --exec-bin /usr/local/bin/onix-ios >"$tmp/mime-handlers.json"

        jq -e '
          .ok == true
          and .action == "install-mime-handlers"
          and .mime_type == "application/x-ios-app"
          and (.exec | contains("run-ipa %f"))
        ' "$tmp/mime-handlers.json" >/dev/null

        grep '^Exec=' "$tmp/mime-apps/onix-ios-ipa-handler.desktop" | grep -Fq -- '/usr/local/bin/onix-ios run-ipa %f'

        # 5. Live mock launch: PNG -> PPM P6 splash icon conversion + flag & PULSE_PROP forwarding
        mkdir -p "$XDG_DATA_HOME/icons/hicolor/256x256/apps"
        mkdir -p "$X86SIM_DATA/runtimes/ios-mock/RuntimeRoot"
        mkdir -p "$X86SIM_DATA/var/device-a64-onix-ipad/data/tmp"
        printf 'SFBR-MOCK-RING-DATA' > "$XDG_RUNTIME_DIR/x86sim-a64-onix-ipad-simfb.ring"

        python3 - "$XDG_DATA_HOME/icons/hicolor/256x256/apps/onix-ios-com.apple.mobilesafari.png" <<"PY"
import struct, sys, zlib

def chunk(ct, data):
    return struct.pack(">I", len(data)) + ct + data + struct.pack(">I", zlib.crc32(ct + data) & 0xFFFFFFFF)

w, h = 4, 4
ihdr = struct.pack(">IIBBBBB", w, h, 8, 6, 0, 0, 0)
raw = bytearray()
for _ in range(h):
    raw.append(0)
    raw.extend(bytes([10, 120, 250, 255]) * w)
png = b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", ihdr) + chunk(b"IDAT", zlib.compress(bytes(raw), 6)) + chunk(b"IEND", b"")
with open(sys.argv[1], "wb") as f:
    f.write(png)
PY

        mock_x86sim="$tmp/mock-x86sim"
        cat >"$mock_x86sim" <<EOF
#!${pkgs.bash}/bin/bash
set -euo pipefail
printf 'x86sim:%s|PULSE=%s\n' "\$*" "\''${PULSE_PROP:-}" >> "$tmp/x86sim.log"
case "\$*" in
  *" ps"*) exit 0 ;;
  *" launch "*) echo "com.apple.mobilesafari: 4242"; exit 0 ;;
  *) exit 0 ;;
esac
EOF
        chmod +x "$mock_x86sim"

        mock_launch="$tmp/mock-launch"
        cat >"$mock_launch" <<EOF
#!${pkgs.bash}/bin/bash
set -euo pipefail
if [ "\''${1:-}" = "--help" ]; then
  cat <<'HELP'
Usage: onix-ios-launch [OPTIONS]
  --sfbr-ring <PATH>
  --input-mode <MODE>
  --hwkb
  --no-hwkb
  --auto-orientation
  --no-auto-orientation
  --hide-host-cursor
  --show-host-cursor
  --gamepad
  --no-gamepad
  --splash-icon <PATH>
  --splash-text <TEXT>
HELP
  exit 0
fi
printf '%s\n' "\$@" > "$tmp/launch-args.txt"
printf '%s\n' "\''${PULSE_PROP:-}" > "$tmp/launch-pulse.txt"
printf '%s\n' "\''${PIPEWIRE_PROPS:-}" > "$tmp/launch-pw.txt"
exit 0
EOF
        chmod +x "$mock_launch"

        ONIX_IOS_X86SIM_BIN="$mock_x86sim" \
        ONIX_IOS_LAUNCH_BIN="$mock_launch" \
          "$BIN" open Safari --no-wait --no-clipboard-sync --headless-verify 1

        ppm_path="$XDG_RUNTIME_DIR/onix-ios-splash-com.apple.mobilesafari.ppm"
        test -f "$ppm_path"
        python3 - "$ppm_path" <<"PY"
import sys
data = open(sys.argv[1], "rb").read()
assert data.startswith(b"P6\n4 4\n255\n"), data[:24]
pixels = data[len(b"P6\n4 4\n255\n"):]
assert len(pixels) == 4 * 4 * 3, len(pixels)
assert pixels[:3] == bytes([10, 120, 250]), pixels[:3]
PY

        grep -qx -- '--hide-host-cursor' "$tmp/launch-args.txt"
        grep -qx -- '--gamepad' "$tmp/launch-args.txt"
        grep -qx -- '--splash-icon' "$tmp/launch-args.txt"
        grep -qx -- "$ppm_path" "$tmp/launch-args.txt"
        grep -qx -- '--splash-text' "$tmp/launch-args.txt"
        grep -qx -- 'Opening Safari...' "$tmp/launch-args.txt"
        grep -Fq -- 'Safari (iPad)' "$tmp/launch-pulse.txt"
        grep -Fq -- 'onix-ios-com.apple.mobilesafari' "$tmp/launch-pulse.txt"
        grep -Fq -- 'Safari (iPad)' "$tmp/launch-pw.txt"
        grep -Fq -- 'Safari (iPad)' "$tmp/x86sim.log"

        echo "x86sim-app-first-check passed" > "$out"
      '';
}
