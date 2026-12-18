# SPDX-License-Identifier: Apache-2.0
# Pure-sandbox checks for onix-ios Layer A.1-A.4 + Layer B.1 native XDG launcher features:
# - --input-mode (auto/pointer/touch), --hwkb/--no-hwkb, --auto-orientation/--no-auto-orientation
# - --shared-dir / --no-shared-dir (auto $HOME/iPad-Files + safe non-destructive symlinks)
# - --region-file & --scene-id multi-window scene client resolution (auto bridge mode)
# - --open-arg URL scheme vs file:// (percent-decoded) vs empty %u dry-run classification
# - sync-desktop parsing binary bplist00 Info.plist (CFBundleURLTypes + CFBundleDocumentTypes)
#   -> MimeType= + --open-arg %u + JSON url_schemes/mime_types
# - install-desktop --mime-types
# - install-mime-handlers -> valid Freedesktop shared-mime-info XML (*.ipa) + .desktop handler
# - optional onix-iosd.sock acquire probe with graceful fallback
{ pkgs, self, system, packages }:

let
  inherit (pkgs) lib;
in
lib.optionalAttrs (system == "x86_64-linux") {
  x86sim-xdg-native-check =
    let
      onixIos = packages.onix-ios;
    in
    pkgs.runCommand "onix-darwin-x86sim-xdg-native-check"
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

        export HOME="$tmp/home"
        export X86SIM_DATA="$tmp/data"
        export XDG_RUNTIME_DIR="$tmp/run"
        export XDG_DATA_HOME="$tmp/xdg-data"
        export WAYLAND_DISPLAY="wayland-1"
        export DISPLAY=""
        mkdir -p "$HOME" "$X86SIM_DATA" "$XDG_RUNTIME_DIR" "$XDG_DATA_HOME"

        # 1. --input-mode pointer --auto-orientation --shared-dir --region-file --scene-id --dry-run JSON resolution
        mkdir -p "$tmp/shared-linux"
        printf '{"schema":"onix-ios-scenes-v1","scenes":{}}\n' > "$tmp/scenes.json"
        "$BIN" \
          --app com.apple.Preferences \
          --input-mode pointer \
          --auto-orientation \
          --shared-dir "$tmp/shared-linux" \
          --region-file "$tmp/scenes.json" \
          --scene-id com.apple.Preferences \
          --dry-run | jq -e \
          --arg sd "$tmp/shared-linux" \
          --arg rf "$tmp/scenes.json" '
          .ok == true
          and .action == "dry-run"
          and .input_mode == "pointer"
          and .hwkb == true
          and .auto_orientation == true
          and .shared_dir == $sd
          and .region_file == $rf
          and .scene_id == "com.apple.Preferences"
          and .direct_sfbr == false
          and .open_arg == null
          and (.win_sock | contains("com.apple.Preferences"))
        ' >/dev/null

        # 1b. --input-mode auto resolves to pointer+hwkb on iPad and touch+no-hwkb on iPhone
        "$BIN" --ipad --dry-run | jq -e '
          .ok == true
          and .input_mode == "pointer"
          and .hwkb == true
          and .auto_orientation == false
          and .direct_sfbr == true
        ' >/dev/null

        "$BIN" --iphone --dry-run | jq -e '
          .ok == true
          and .input_mode == "touch"
          and .hwkb == false
          and .auto_orientation == false
        ' >/dev/null

        "$BIN" --ipad --no-hwkb --no-auto-orientation --dry-run | jq -e '
          .ok == true
          and .input_mode == "pointer"
          and .hwkb == false
          and .auto_orientation == false
        ' >/dev/null

        # 1c. Automatic $HOME/iPad-Files detection and --no-shared-dir override
        mkdir -p "$HOME/iPad-Files"
        "$BIN" --dry-run | jq -e --arg sd "$HOME/iPad-Files" '
          .ok == true and .shared_dir == $sd
        ' >/dev/null
        "$BIN" --no-shared-dir --dry-run | jq -e '
          .ok == true and .shared_dir == null
        ' >/dev/null
        rmdir "$HOME/iPad-Files"

        # 1d. Invalid --input-mode or --scene-id without --region-file exits with code 2
        set +e
        "$BIN" --input-mode invalid --dry-run >/dev/null 2>&1
        bad_im_rc=$?
        "$BIN" --scene-id orphan-scene --dry-run >/dev/null 2>&1
        bad_sc_rc=$?
        set -e
        if [ "$bad_im_rc" -ne 2 ] || [ "$bad_sc_rc" -ne 2 ]; then
          echo "ERROR: expected exit code 2 for invalid --input-mode/--scene-id (got $bad_im_rc, $bad_sc_rc)" >&2
          exit 1
        fi

        # 2. --open-arg classification: URL scheme vs file:// (percent-decoded) vs empty %u
        "$BIN" --app com.apple.Maps --open-arg "maps://?q=Seattle" --dry-run | jq -e '
          .ok == true
          and .open_arg == "maps://?q=Seattle"
          and .open_arg_kind == "url"
          and .open_arg_target == "maps://?q=Seattle"
        ' >/dev/null

        "$BIN" --app com.example.Reader --open-arg "file:///tmp/test%20doc.pdf" --dry-run | jq -e '
          .ok == true
          and .open_arg == "file:///tmp/test%20doc.pdf"
          and .open_arg_kind == "file"
          and .open_arg_target == "/tmp/test doc.pdf"
        ' >/dev/null

        # Bare --open-arg (when XDG %u expands to zero args) must succeed cleanly
        "$BIN" --app com.example.Reader --open-arg --dry-run | jq -e '
          .ok == true and .open_arg == null and .open_arg_kind == null
        ' >/dev/null
        "$BIN" --app com.example.Reader --dry-run --open-arg | jq -e '
          .ok == true and .open_arg == null and .open_arg_kind == null
        ' >/dev/null

        # 3. sync-desktop against mock .app with BINARY bplist00 Info.plist
        python3 - "$tmp" <<"PY"
import json, os, plistlib, sys

tmp = sys.argv[1]
app_dir = os.path.join(tmp, "bundles", "DemoReader.app")
os.makedirs(app_dir, exist_ok=True)

plist_data = {
    "CFBundleIdentifier": "com.example.DemoReader",
    "CFBundleDisplayName": "Demo Reader",
    "CFBundleURLTypes": [
        {
            "CFBundleURLName": "com.example.DemoReader.urls",
            "CFBundleURLSchemes": ["myapp", "maps"],
        }
    ],
    "CFBundleDocumentTypes": [
        {
            "CFBundleTypeName": "PDF Document",
            "LSItemContentTypes": ["public.pdf"],
        },
        {
            "CFBundleTypeName": "Plain Text",
            "LSItemContentTypes": ["public.plain-text"],
        },
    ],
}
plist_path = os.path.join(app_dir, "Info.plist")
with open(plist_path, "wb") as f:
    plistlib.dump(plist_data, f, fmt=plistlib.FMT_BINARY)

with open(plist_path, "rb") as f:
    magic = f.read(8)
assert magic == b"bplist00", f"expected binary bplist00 header, got {magic!r}"

listapps = {
    "com.example.DemoReader": {
        "ApplicationType": "User",
        "CFBundleDisplayName": "Demo Reader",
        "Path": "/Volumes/SystemRoot" + app_dir,
    }
}
with open(os.path.join(tmp, "listapps-bplist.json"), "w", encoding="utf-8") as f:
    json.dump(listapps, f, indent=2)
PY

        "$BIN" sync-desktop \
          --listapps-json "$tmp/listapps-bplist.json" \
          --output-dir "$tmp/apps" \
          --icon-dir "$tmp/icons" \
          --input-mode pointer \
          --auto-orientation \
          --exec-bin /usr/local/bin/onix-ios >"$tmp/sync-bplist.json"

        jq -e '
          .ok == true
          and .action == "sync-desktop"
          and .count == 1
          and .apps[0].bundle_id == "com.example.DemoReader"
          and .apps[0].url_schemes == ["myapp", "maps"]
          and .apps[0].mime_types == ["x-scheme-handler/myapp", "x-scheme-handler/maps", "application/pdf", "text/plain"]
          and (.apps[0].exec | contains("--open-arg %u"))
          and (.apps[0].exec | contains("--input-mode pointer"))
          and (.apps[0].exec | contains("--auto-orientation"))
        ' "$tmp/sync-bplist.json" >/dev/null

        df="$tmp/apps/onix-ios-com.example.DemoReader.desktop"
        test -f "$df"
        grep -qx 'MimeType=x-scheme-handler/myapp;x-scheme-handler/maps;application/pdf;text/plain;' "$df"
        grep '^Exec=' "$df" | grep -Fq -- '--open-arg %u'

        # 3b. install-desktop --mime-types emits MimeType= and --open-arg %u
        "$BIN" install-desktop \
          --app com.example.Custom \
          --name "Custom App" \
          --mime-types "x-scheme-handler/custom,application/pdf" \
          --exec-bin /usr/local/bin/onix-ios \
          --output-dir "$tmp/apps" | jq -e '
          .ok == true
          and .action == "install-desktop"
          and .mime_types == ["x-scheme-handler/custom", "application/pdf"]
          and (.exec | contains("--open-arg %u"))
        ' >/dev/null
        grep -qx 'MimeType=x-scheme-handler/custom;application/pdf;' "$tmp/apps/onix-ios-com.example.Custom.desktop"
        grep '^Exec=' "$tmp/apps/onix-ios-com.example.Custom.desktop" | grep -Fq -- '--open-arg %u'

        # 4. install-mime-handlers -> valid shared-mime-info XML (*.ipa) + .desktop handler
        "$BIN" install-mime-handlers \
          --output-dir "$tmp/mime-apps" \
          --mime-dir "$tmp/mime" \
          --exec-bin /usr/local/bin/onix-ios >"$tmp/mime-handlers.json"

        jq -e \
          --arg xml "$tmp/mime/packages/onix-ios-ipa.xml" \
          --arg df "$tmp/mime-apps/onix-ios-ipa-handler.desktop" '
          .ok == true
          and .action == "install-mime-handlers"
          and .mime_xml == $xml
          and .desktop_file == $df
          and .mime_type == "application/x-ios-app"
          and (.exec | contains("run-ipa %f"))
        ' "$tmp/mime-handlers.json" >/dev/null

        test -f "$tmp/mime/packages/onix-ios-ipa.xml"
        test -f "$tmp/mime-apps/onix-ios-ipa-handler.desktop"
        grep -qx 'MimeType=application/x-ios-app;' "$tmp/mime-apps/onix-ios-ipa-handler.desktop"
        grep '^Exec=' "$tmp/mime-apps/onix-ios-ipa-handler.desktop" | grep -Fq -- '/usr/local/bin/onix-ios run-ipa %f'

        python3 - "$tmp/mime/packages/onix-ios-ipa.xml" <<"PY"
import sys, xml.etree.ElementTree as ET

tree = ET.parse(sys.argv[1])
root = tree.getroot()
ns = {"m": "http://www.freedesktop.org/standards/shared-mime-info"}
mt = root.find("m:mime-type", ns)
assert mt is not None and mt.attrib.get("type") == "application/x-ios-app"
glob = mt.find("m:glob", ns)
assert glob is not None and glob.attrib.get("pattern") == "*.ipa"
PY

        # 5. Live mock test: shared-dir safe symlinks + onix-iosd.sock acquire probe
        dev_dir="$X86SIM_DATA/var/device-a64-pooled-0"
        mkdir -p "$X86SIM_DATA/runtimes/ios-mock/RuntimeRoot"
        mkdir -p "$dev_dir/data/Media/Downloads"
        mkdir -p "$dev_dir/data/Containers/Shared/AppGroup/GROUP-1/File Provider Storage"
        mkdir -p "$dev_dir/data/Containers/Shared/AppGroup/GROUP-2/File Provider Storage/Linux-Files"
        printf 'keep-me\n' > "$dev_dir/data/Containers/Shared/AppGroup/GROUP-2/File Provider Storage/Linux-Files/sentinel.txt"

        mock_x86sim="$tmp/mock-x86sim"
        cat >"$mock_x86sim" <<EOF
#!${pkgs.bash}/bin/bash
set -euo pipefail
case "\$*" in
  *" ps"*) exit 0 ;;
  *" listapps"*) echo '{}' ; exit 0 ;;
  *) exit 0 ;;
esac
EOF
        chmod +x "$mock_x86sim"

        # Start mock onix-iosd Unix socket server answering one acquire request
        python3 - "$XDG_RUNTIME_DIR/onix-iosd.sock" "$tmp/daemon-log.txt" <<"PY" &
import json, os, socket, sys

sock_path, log_path = sys.argv[1], sys.argv[2]
if os.path.exists(sock_path):
    os.unlink(sock_path)
srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
srv.bind(sock_path)
srv.listen(4)
srv.settimeout(10.0)
try:
    conn, _ = srv.accept()
    with conn:
        data = conn.recv(4096).decode("utf-8").strip()
        with open(log_path, "w", encoding="utf-8") as lf:
            lf.write(data + "\n")
        req = json.loads(data)
        assert req["cmd"] == "acquire" and req["isolated"] is True
        resp = {"ok": True, "device": "pooled-0", "isolated": True, "reflinked": True}
        conn.sendall((json.dumps(resp) + "\n").encode("utf-8"))
finally:
    srv.close()
    if os.path.exists(sock_path):
        os.unlink(sock_path)
PY
        daemon_pid=$!
        for _ in $(seq 1 50); do
          [ -S "$XDG_RUNTIME_DIR/onix-iosd.sock" ] && break
          sleep 0.05
        done
        test -S "$XDG_RUNTIME_DIR/onix-iosd.sock"

        ONIX_IOS_X86SIM_BIN="$mock_x86sim" "$BIN" \
          --app com.example.DemoReader \
          --isolated \
          --shared-dir "$tmp/shared-linux" \
          --no-wait \
          --list-apps --json >/dev/null
        wait "$daemon_pid"

        # Verify daemon received acquire JSON
        jq -e '.cmd == "acquire" and .app == "com.example.DemoReader" and .isolated == true' "$tmp/daemon-log.txt" >/dev/null

        # Verify shared-dir symlinks created safely AND existing real directory preserved untouched!
        test -L "$dev_dir/data/Media/Downloads/Linux-Files"
        test "$(readlink "$dev_dir/data/Media/Downloads/Linux-Files")" = "$tmp/shared-linux"
        test -L "$dev_dir/data/Containers/Shared/AppGroup/GROUP-1/File Provider Storage/Linux-Files"
        test "$(readlink "$dev_dir/data/Containers/Shared/AppGroup/GROUP-1/File Provider Storage/Linux-Files")" = "$tmp/shared-linux"
        test ! -L "$dev_dir/data/Containers/Shared/AppGroup/GROUP-2/File Provider Storage/Linux-Files"
        test -f "$dev_dir/data/Containers/Shared/AppGroup/GROUP-2/File Provider Storage/Linux-Files/sentinel.txt"

        echo "x86sim-xdg-native-check passed" > "$out"
      '';
}
