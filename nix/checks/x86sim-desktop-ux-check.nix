# SPDX-License-Identifier: Apache-2.0
# Pure-sandbox checks for onix-ios Tier 1/2/3 desktop UX features:
# - --landscape / --rotate dimension swapping & JSON plan fields
# - --direct-sfbr / --via-bridge / --ctrl-as-cmd / --clipboard-sync / --preset
# - sync-desktop with real standard PNG + Apple CgBI PNG -> standard RGBA PNG conversion
# - handle-drop media vs app Documents container vs Downloads fallback routing
# - build-app --dry-run execution plan JSON
{ pkgs, self, system, packages }:

let
  inherit (pkgs) lib;
in
lib.optionalAttrs (system == "x86_64-linux") {
  x86sim-desktop-ux-check =
    let
      onixIos = packages.onix-ios;
    in
    pkgs.runCommand "onix-darwin-x86sim-desktop-ux-check"
      {
        nativeBuildInputs = [
          pkgs.jq
          pkgs.python3
        ];
      }
      ''
        set -euo pipefail

        BIN="${onixIos}/bin/onix-ios"
        test -x "$BIN"

        tmp="$(mktemp -d)"
        trap 'rm -rf "$tmp"' EXIT

        export X86SIM_DATA="$tmp/data"
        export XDG_RUNTIME_DIR="$tmp/run"
        export XDG_CACHE_HOME="$tmp/cache"
        export WAYLAND_DISPLAY="wayland-1"
        export DISPLAY=""
        mkdir -p "$X86SIM_DATA" "$XDG_RUNTIME_DIR" "$XDG_CACHE_HOME"

        # 1. --landscape --dry-run swaps iPad defaults to 1100x834
        "$BIN" --landscape --dry-run | jq -e '
          .ok == true
          and .action == "dry-run"
          and .device == "onix-ipad"
          and .landscape == true
          and .rotate == 90
          and .width == 1100
          and .height == 834
          and .direct_sfbr == true
          and .ctrl_as_cmd == true
          and .clipboard_sync == true
          and .preset == null
        ' >/dev/null

        # 1b. --iphone --landscape --dry-run (and reversed order) swaps iPhone defaults to 932x430
        "$BIN" --iphone --landscape --dry-run | jq -e '
          .ok == true
          and .device == "onix-iphone"
          and .model == "iPhone 17 Pro"
          and .landscape == true
          and .rotate == 90
          and .width == 932
          and .height == 430
        ' >/dev/null

        "$BIN" --landscape --iphone --dry-run | jq -e '
          .ok == true
          and .device == "onix-iphone"
          and .landscape == true
          and .width == 932
          and .height == 430
        ' >/dev/null

        # 1c. Explicit --width / --height override is preserved even with --landscape
        "$BIN" --landscape --width 1280 --height 720 --dry-run | jq -e '
          .ok == true
          and .landscape == true
          and .width == 1280
          and .height == 720
        ' >/dev/null

        # 2. --rotate 90 --preset lean --no-clipboard-sync --via-bridge --dry-run JSON fields
        "$BIN" --rotate 90 --preset lean --no-clipboard-sync --via-bridge --dry-run | jq -e '
          .ok == true
          and .action == "dry-run"
          and .landscape == false
          and .rotate == 90
          and .preset == "lean"
          and .clipboard_sync == false
          and .direct_sfbr == false
          and .ctrl_as_cmd == true
          and .width == 1100
          and .height == 834
        ' >/dev/null

        # 2b. --no-ctrl-as-cmd --rotate 180 --preset minimal --direct-sfbr --wait-home-visual
        "$BIN" --no-ctrl-as-cmd --rotate 180 --preset minimal --direct-sfbr --wait-home-visual --dry-run | jq -e '
          .ok == true
          and .ctrl_as_cmd == false
          and .rotate == 180
          and .preset == "minimal"
          and .direct_sfbr == true
          and .wait_home_visual == true
          and .width == 834
          and .height == 1100
        ' >/dev/null

        # 2c. Invalid --rotate and --preset exit with code 2
        set +e
        "$BIN" --rotate 45 --dry-run >/dev/null 2>&1
        bad_rot_rc=$?
        "$BIN" --preset bogus --dry-run >/dev/null 2>&1
        bad_preset_rc=$?
        set -e
        if [ "$bad_rot_rc" -ne 2 ] || [ "$bad_preset_rc" -ne 2 ]; then
          echo "ERROR: expected exit code 2 for invalid --rotate/--preset (got $bad_rot_rc, $bad_preset_rc)" >&2
          exit 1
        fi

        # 3. sync-desktop against mock .app bundles containing BOTH standard PNG and Apple CgBI PNG icons
        python3 - "$tmp" <<"PY"
import json, os, struct, sys, zlib

tmp = sys.argv[1]
PNG_SIG = b"\x89PNG\r\n\x1a\n"


def chunk(ctype, data):
    return (
        struct.pack(">I", len(data))
        + ctype
        + data
        + struct.pack(">I", zlib.crc32(ctype + data) & 0xFFFFFFFF)
    )


def write_standard_png(path, w, h, rgba):
    ihdr = struct.pack(">IIBBBBB", w, h, 8, 6, 0, 0, 0)
    row = b"\x00" + (bytes(rgba) * w)
    idat = zlib.compress(row * h, 6)
    with open(path, "wb") as f:
        f.write(PNG_SIG + chunk(b"IHDR", ihdr) + chunk(b"IDAT", idat) + chunk(b"IEND", b""))


def write_cgbi_png(path, w, h, bgra_premul):
    # Real Apple CgBI PNG: CgBI first chunk, IHDR, raw-deflate (-15) IDAT with Sub filter (type 1)
    cgbi = b"\x50\x00\x20\x06"
    ihdr = struct.pack(">IIBBBBB", w, h, 8, 6, 0, 0, 0)
    raw_row = bytes(bgra_premul) * w
    # Apply PNG Sub filter (ftype=1) to verify our decoder unfilters BEFORE swapping BGRA -> RGBA!
    bpp = 4
    filt_row = bytearray([1])
    for i in range(len(raw_row)):
        left = raw_row[i - bpp] if i >= bpp else 0
        filt_row.append((raw_row[i] - left) & 0xFF)
    comp = zlib.compressobj(level=6, method=zlib.DEFLATED, wbits=-15)
    raw_deflate = comp.compress(bytes(filt_row) * h) + comp.flush()
    with open(path, "wb") as f:
        f.write(
            PNG_SIG
            + chunk(b"CgBI", cgbi)
            + chunk(b"IHDR", ihdr)
            + chunk(b"IDAT", raw_deflate)
            + chunk(b"IEND", b"")
        )


std_app = os.path.join(tmp, "bundles", "StandardApp.app")
cgbi_app = os.path.join(tmp, "bundles", "Preferences.app")
hidden_sys = os.path.join(tmp, "bundles", "InternalDaemon.app")
os.makedirs(std_app, exist_ok=True)
os.makedirs(cgbi_app, exist_ok=True)
os.makedirs(hidden_sys, exist_ok=True)

# Standard app: low-res 20x20 + high-res 120x120 (sync-desktop MUST pick 120x120)
write_standard_png(os.path.join(std_app, "AppIcon20x20.png"), 20, 20, (10, 20, 30, 255))
write_standard_png(os.path.join(std_app, "AppIcon60x60@2x.png"), 120, 120, (200, 100, 50, 255))

# Curated Apple app with CgBI-crushed PNGs: 32x32 + 64x64
# Premultiplied BGRA (b=16, g=64, r=128, a=128) -> un-premultiplied RGBA (r=255, g=128, b=32, a=128)
write_cgbi_png(os.path.join(cgbi_app, "AppIcon32x32.png"), 32, 32, (16, 64, 128, 128))
write_cgbi_png(os.path.join(cgbi_app, "AppIcon64x64.png"), 64, 64, (16, 64, 128, 128))

listapps = {
    "com.example.StandardApp": {
        "ApplicationType": "User",
        "CFBundleDisplayName": "Standard Demo",
        "Path": std_app,
    },
    "com.apple.Preferences": {
        "ApplicationType": "System",
        "CFBundleDisplayName": "Settings",
        "Path": "/Volumes/SystemRoot" + cgbi_app,
    },
    "com.apple.InternalDaemon": {
        "ApplicationType": "System",
        "CFBundleName": "InternalDaemon",
        "Path": hidden_sys,
    },
}
with open(os.path.join(tmp, "listapps.json"), "w", encoding="utf-8") as f:
    json.dump(listapps, f, indent=2)
PY

        "$BIN" sync-desktop \
          --listapps-json "$tmp/listapps.json" \
          --output-dir "$tmp/apps" \
          --icon-dir "$tmp/icons" \
          --trim-chrome \
          --kiosk \
          --landscape \
          --exec-bin /usr/local/bin/onix-ios >"$tmp/sync.json"

        jq -e '
          .ok == true
          and .action == "sync-desktop"
          and .dry_run == false
          and .count == 2
          and ([.apps[].bundle_id] | sort == ["com.apple.Preferences", "com.example.StandardApp"])
          and ((.apps[] | select(.bundle_id == "com.example.StandardApp")) |
                .icon_extracted == true and .icon_converted_cgbi == false and .icon_width == 120 and .icon_height == 120)
          and ((.apps[] | select(.bundle_id == "com.apple.Preferences")) |
                .icon_extracted == true and .icon_converted_cgbi == true and .icon_width == 64 and .icon_height == 64)
        ' "$tmp/sync.json" >/dev/null

        # Verify BOTH icons are valid standard PNGs (IHDR first, no CgBI, decompressible) and CgBI pixel conversion is exact!
        python3 - "$tmp/icons" <<"PY"
import os, struct, sys, zlib

icon_dir = sys.argv[1]
PNG_SIG = b"\x89PNG\r\n\x1a\n"


def parse_std_png(path):
    with open(path, "rb") as f:
        data = f.read()
    assert data[:8] == PNG_SIG, f"{path}: bad PNG signature"
    pos = 8
    chunks = []
    while pos + 12 <= len(data):
        ln = struct.unpack_from(">I", data, pos)[0]
        ct = data[pos + 4 : pos + 8]
        cd = data[pos + 8 : pos + 8 + ln]
        crc_got = struct.unpack_from(">I", data, pos + 8 + ln)[0]
        crc_exp = zlib.crc32(ct + cd) & 0xFFFFFFFF
        assert crc_got == crc_exp, f"{path}: bad CRC in {ct}"
        chunks.append((ct, cd))
        pos += 12 + ln
        if ct == b"IEND":
            break
    assert chunks[0][0] == b"IHDR", f"{path}: first chunk must be IHDR, got {chunks[0][0]}"
    assert not any(ct == b"CgBI" for ct, _ in chunks), f"{path}: CgBI chunk still present"
    w, h, bd, ct_num, _, _, _ = struct.unpack(">IIBBBBB", chunks[0][1])
    idat = b"".join(cd for ct, cd in chunks if ct == b"IDAT")
    raw = zlib.decompress(idat)
    return w, h, bd, ct_num, raw


w1, h1, _, _, raw1 = parse_std_png(os.path.join(icon_dir, "onix-ios-com.example.StandardApp.png"))
assert (w1, h1) == (120, 120), f"expected 120x120, got {w1}x{h1}"
assert raw1[:5] == bytes([0, 200, 100, 50, 255])

w2, h2, _, _, raw2 = parse_std_png(os.path.join(icon_dir, "onix-ios-com.apple.Preferences.png"))
assert (w2, h2) == (64, 64), f"expected 64x64, got {w2}x{h2}"
# Verify exact un-premultiplied BGRA(16,64,128,128) -> RGBA(255,128,32,128) across multiple pixels!
assert raw2[0] == 0
assert tuple(raw2[1:5]) == (255, 128, 32, 128), f"pixel 0 mismatch: {tuple(raw2[1:5])}"
assert tuple(raw2[5:9]) == (255, 128, 32, 128), f"pixel 1 mismatch: {tuple(raw2[5:9])}"
PY

        # Verify generated .desktop files have Icon=, StartupWMClass=, and Exec= flags
        for pair in \
          "com.example.StandardApp:Standard Demo" \
          "com.apple.Preferences:Settings"; do
          bid="''${pair%%:*}"
          name="''${pair#*:}"
          df="$tmp/apps/onix-ios-''${bid}.desktop"
          test -f "$df"
          grep -qx "Name=''${name}" "$df"
          grep -qx "Icon=$tmp/icons/onix-ios-''${bid}.png" "$df"
          grep -qx "StartupWMClass=''${bid}" "$df"
          exec_line="$(grep '^Exec=' "$df")"
          printf '%s\n' "$exec_line" | grep -q -- "--app ''${bid}"
          printf '%s\n' "$exec_line" | grep -q -- "--trim-chrome"
          printf '%s\n' "$exec_line" | grep -q -- "--kiosk"
          printf '%s\n' "$exec_line" | grep -q -- "--landscape"
        done

        # 4. handle-drop mock & dry-run routing tests (.png -> addmedia vs .pdf -> app Documents / Downloads fallback)
        mock_x86sim="$tmp/mock-x86sim"
        mock_log="$tmp/mock-x86sim.log"
        mock_container="$tmp/container-notes"
        mkdir -p "$mock_container"
        cat >"$mock_x86sim" <<EOF
#!${pkgs.bash}/bin/bash
set -euo pipefail
printf '%s\n' "\$*" >> "$mock_log"
if [[ "\$*" == *"get_app_container com.example.Notes data"* ]]; then
  printf '%s\n' "$mock_container"
  exit 0
fi
if [[ "\$*" == *"addmedia"* ]]; then
  echo "x86sim addmedia: added 1"
  exit 0
fi
exit 1
EOF
        chmod +x "$mock_x86sim"

        printf 'fake-png-bytes' > "$tmp/sample photo.png"
        printf 'fake-pdf-bytes' > "$tmp/Quarterly Report.pdf"

        # 4a. Dry-run .png -> media
        "$BIN" handle-drop --device onix-ipad --dry-run "$tmp/sample photo.png" | jq -e '
          .ok == true
          and .action == "handle-drop"
          and .dry_run == true
          and .route == "media"
          and .device == "onix-ipad"
        ' >/dev/null

        # 4b. Live mock .png -> calls addmedia
        ONIX_IOS_X86SIM_BIN="$mock_x86sim" "$BIN" handle-drop --device onix-ipad "$tmp/sample photo.png" | jq -e '
          .ok == true
          and .dry_run == false
          and .route == "media"
        ' >/dev/null
        grep -q -- "x86sim --phone onix-ipad addmedia $tmp/sample photo.png" "$mock_log"

        # 4c. Live mock .pdf with --app com.example.Notes -> copies into container/Documents/
        ONIX_IOS_X86SIM_BIN="$mock_x86sim" "$BIN" handle-drop --device onix-ipad --app com.example.Notes "$tmp/Quarterly Report.pdf" | jq -e \
          --arg df "$mock_container/Documents/Quarterly Report.pdf" '
          .ok == true
          and .route == "app-documents"
          and .dest_file == $df
        ' >/dev/null
        test -f "$mock_container/Documents/Quarterly Report.pdf"
        cmp -s "$tmp/Quarterly Report.pdf" "$mock_container/Documents/Quarterly Report.pdf"

        # 4d. Live mock .pdf without app -> falls back to $DEV_DIR/data/Media/Downloads/
        ONIX_IOS_X86SIM_BIN="$mock_x86sim" "$BIN" handle-drop --device onix-ipad "$tmp/Quarterly Report.pdf" | jq -e \
          --arg df "$X86SIM_DATA/var/device-a64-onix-ipad/data/Media/Downloads/Quarterly Report.pdf" '
          .ok == true
          and .route == "downloads-fallback"
          and .dest_file == $df
        ' >/dev/null
        test -f "$X86SIM_DATA/var/device-a64-onix-ipad/data/Media/Downloads/Quarterly Report.pdf"

        # 5. build-app --dry-run emits valid JSON plan without cloning or compiling
        "$BIN" build-app https://example.com/demo-ios-app.git --dry-run | jq -e '
          .ok == true
          and .action == "build-app"
          and .dry_run == true
          and .source == "https://example.com/demo-ios-app.git"
          and .source_type == "git"
          and .device == "onix-ipad"
          and .configuration == "debug"
          and .install == true
          and .run == false
          and (.build_command | index("dev") != null and index("build") != null)
        ' >/dev/null

        "$BIN" build-app https://example.com/demo-ios-app.git --scheme DemoApp --configuration release --run --landscape --dry-run | jq -e '
          .ok == true
          and .scheme == "DemoApp"
          and .configuration == "release"
          and .install == true
          and .run == true
          and .landscape == true
          and (.build_command | index("--release") != null)
        ' >/dev/null

        echo "x86sim-desktop-ux-check passed" > "$out"
      '';
}
