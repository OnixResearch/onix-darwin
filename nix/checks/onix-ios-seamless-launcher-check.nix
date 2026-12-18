# SPDX-License-Identifier: Apache-2.0
# Pure-sandbox checks for Seamless Wayland UX Pillars #1, #2, #3, #6:
# - `onix-ios-launch` seamless flag forwarding & exact `onix-ios-window-wl` argv
# - `onix-ios-launch install-desktop --seamless` (`StartupWMClass=dev.onixos.ios.<bid>`)
# - `onix-ios open Settings --seamless --dry-run` & `ONIX_IOS_SEAMLESS=1` / `--no-seamless`
# - Live mock `onix-ios open --seamless` forwarding + `onix-iosd` `set-frontmost` RPC
# - `onix-ios sync-desktop --seamless` (plus Wayland auto-default & `--no-seamless`)
#   with real PNG extraction into `~/.local/share/icons/hicolor/256x256/apps/`
# - `shellcheck` cleanliness on BOTH `onix-ios-launch` and `onix-ios`
# - Strict Apache-2.0 License Firewall on `aarch64-linux` `onix-ios` and `onix-ios-window`
{ pkgs, self, system, packages }:

let
  inherit (pkgs) lib;
  isLinux = pkgs.stdenv.hostPlatform.isLinux;
in
lib.optionalAttrs isLinux {
  onix-ios-seamless-launcher-check =
    let
      nativeOnixIos = packages.onix-ios;
      iosWindowPkg = packages.onix-ios-window;
      aarch64OnixIos = (import ../packages/onix-ios.nix {
        inherit pkgs;
        system = "aarch64-linux";
        iosWindow = packages.onix-ios-window;
        vphoneBridge = packages.onix-vphone-surface-bridge or null;
        x86sim = null;
        bridge = null;
        webKiosk = null;
        qemuSptm = null;
        snapshotTool = packages.onix-ios-snapshot or null;
        sceneMux = packages.onix-ios-scene-mux or null;
        darwinCtl = packages.onix-darwin-ctl or null;
        catalogTool = packages.onix-ios-catalog or null;
        displayCtl = packages.onix-ios-display-ctl or null;
        iosWindowWl = packages.onix-ios-window-wl or null;
        onixIosMcp = packages.onix-ios-mcp or null;
        hwBridge = packages.onix-ios-hw-bridge or null;
      }).onix-ios;
    in
    assert lib.assertMsg (aarch64OnixIos.meta.license == lib.licenses.asl20)
      "Expected aarch64-linux onix-ios (x86sim = null) license to be Apache-2.0";
    assert lib.assertMsg (iosWindowPkg.meta.license == lib.licenses.asl20)
      "Expected onix-ios-window (onix-ios-launch) license to be Apache-2.0";
    pkgs.runCommand "onix-darwin-onix-ios-seamless-launcher-check"
      {
        nativeBuildInputs = [
          pkgs.jq
          pkgs.python3
          pkgs.shellcheck
        ];
        exportReferencesGraph = [
          "aarch64-onix-ios-closure"
          aarch64OnixIos
          "ios-window-closure"
          iosWindowPkg
        ];
      }
      ''
        set -euo pipefail

        NATIVE_BIN="${nativeOnixIos}/bin/onix-ios"
        AARCH64_BIN="${aarch64OnixIos}/bin/onix-ios"
        LAUNCH_BIN="${iosWindowPkg}/bin/onix-ios-launch"

        test -x "$NATIVE_BIN"
        test -x "$AARCH64_BIN"
        test -x "$LAUNCH_BIN"

        # 1. Strict License Firewall: ZERO x86sim or qemu-vphone store refs on aarch64 onix-ios and onix-ios-window
        if grep -E 'x86sim|qemu-vphone' aarch64-onix-ios-closure; then
          echo "ERROR: aarch64-linux onix-ios closure unexpectedly references x86sim or qemu-vphone!" >&2
          exit 1
        fi
        if grep -E 'x86sim|qemu-vphone' ios-window-closure; then
          echo "ERROR: onix-ios-window closure unexpectedly references x86sim or qemu-vphone!" >&2
          exit 1
        fi

        # 2. Verify Rust onix-ios-launch and native & aarch64 onix-ios binaries
        "$LAUNCH_BIN" --help | grep -Fq "onix-ios-launch --backend auto"

        # Preserve canonical help banner
        "$NATIVE_BIN" --help | grep -Fq "Unified cross-architecture iOS launcher"
        "$AARCH64_BIN" --help | grep -Fq "Unified cross-architecture iOS launcher"

        tmp="$(mktemp -d)"
        trap 'rm -rf "$tmp"' EXIT

        export HOME="$tmp/home"
        export X86SIM_DATA="$tmp/data"
        export XDG_RUNTIME_DIR="$tmp/run"
        export XDG_DATA_HOME="$tmp/xdg-data"
        export XDG_CACHE_HOME="$tmp/xdg-cache"
        export WAYLAND_DISPLAY="wayland-1"
        export DISPLAY=""
        unset ONIX_IOS_SEAMLESS XDG_ACTIVATION_TOKEN ONIX_IOSD_SOCK || true
        mkdir -p "$HOME" "$X86SIM_DATA" "$XDG_RUNTIME_DIR" "$XDG_DATA_HOME" "$XDG_CACHE_HOME"

        # 3. onix-ios-launch seamless flag forwarding & exact forwarded argv in --dry-run
        "$LAUNCH_BIN" \
          --wayland-native \
          --seamless \
          --app-bundle-id com.apple.Preferences \
          --frontmost-file /tmp/fm \
          --icon-file /tmp/ic.ppm \
          --decoration ssd \
          --drop-dir /tmp/drop \
          --dry-run > "$tmp/launch-dry.json"

        jq -e '
          .ok == true
          and .wayland_native == true
          and .seamless == true
          and .window_client == "onix-ios-window-wl"
          and .app_bundle_id == "com.apple.Preferences"
          and .app_id == "dev.onixos.ios.com.apple.Preferences"
          and .frontmost_file == "/tmp/fm"
          and .icon_file == "/tmp/ic.ppm"
          and .decoration == "ssd"
          and .drop_dir == "/tmp/drop"
          and .trim_chrome == true
          and .auto_close_on_exit == true
          and .native_cursor_shape == true
          and .primary_selection == true
          and (.window_argv[0] == "onix-ios-window-wl")
          and (.window_argv | index("--app-id") != null and .[(index("--app-id") + 1)] == "dev.onixos.ios.com.apple.Preferences")
          and (.window_argv | index("--seamless") != null)
          and (.window_argv | index("--trim-chrome") != null)
          and (.window_argv | index("--app-bundle-id") != null and .[(index("--app-bundle-id") + 1)] == "com.apple.Preferences")
          and (.window_argv | index("--frontmost-file") != null and .[(index("--frontmost-file") + 1)] == "/tmp/fm")
          and (.window_argv | index("--icon-file") != null and .[(index("--icon-file") + 1)] == "/tmp/ic.ppm")
          and (.window_argv | index("--decoration") != null and .[(index("--decoration") + 1)] == "ssd")
          and (.window_argv | index("--drop-dir") != null and .[(index("--drop-dir") + 1)] == "/tmp/drop")
          and (.window_argv | index("--auto-close-on-exit") != null)
          and (.window_argv | index("--native-cursor-shape") != null)
          and (.window_argv | index("--primary-selection") != null)
        ' "$tmp/launch-dry.json" >/dev/null

        # 3b. Verify negative toggles, --curtain-bg, and --activation-token forwarding
        "$LAUNCH_BIN" \
          --backend x86sim \
          --sfbr-ring /tmp/simfb.ring \
          --seamless \
          --app-bundle-id com.apple.mobilesafari \
          --no-auto-close-on-exit \
          --decoration csd \
          --curtain-bg "#1e1e2e" \
          --activation-token "xdg-tok-999" \
          --no-native-cursor-shape \
          --no-primary-selection \
          --dry-run | jq -e '
          .ok == true
          and .app_id == "dev.onixos.ios.com.apple.mobilesafari"
          and .auto_close_on_exit == false
          and .decoration == "csd"
          and .curtain_bg == "1e1e2e"
          and .activation_token == "xdg-tok-999"
          and .native_cursor_shape == false
          and .primary_selection == false
          and (.window_argv | index("--no-auto-close-on-exit") != null)
          and (.window_argv | index("--decoration") != null and .[(index("--decoration") + 1)] == "csd")
          and (.window_argv | index("--curtain-bg") != null and .[(index("--curtain-bg") + 1)] == "1e1e2e")
          and (.window_argv | index("--activation-token") != null and .[(index("--activation-token") + 1)] == "xdg-tok-999")
          and (.window_argv | index("--no-native-cursor-shape") != null)
          and (.window_argv | index("--no-primary-selection") != null)
        ' >/dev/null

        # 3c. Invalid --decoration / --curtain-bg rejected with exit code 2
        set +e
        "$LAUNCH_BIN" --wayland-native --decoration bogus --dry-run >/dev/null 2>&1
        bad_dec_rc=$?
        "$LAUNCH_BIN" --wayland-native --curtain-bg nothex --dry-run >/dev/null 2>&1
        bad_bg_rc=$?
        set -e
        test "$bad_dec_rc" -eq 2
        test "$bad_bg_rc" -eq 2

        # 3d. onix-ios-launch install-desktop --seamless emits StartupWMClass=dev.onixos.ios.<bid> + --seamless
        launch_desk="$("$LAUNCH_BIN" install-desktop \
          --backend x86sim \
          --sfbr-ring /tmp/simfb.ring \
          --bundle-id com.apple.Preferences \
          --name "Settings" \
          --seamless \
          --output-dir "$tmp/launch-desktop")"
        test -f "$launch_desk"
        grep -qx 'StartupWMClass=dev.onixos.ios.com.apple.Preferences' "$launch_desk"
        grep -qx 'X-GNOME-UsesNotifications=true' "$launch_desk"
        grep '^Exec=' "$launch_desk" | grep -Fq -- '--seamless'

        # 4. onix-ios open Settings --seamless --dry-run on BOTH native and aarch64 variants
        for bin in "$NATIVE_BIN" "$AARCH64_BIN"; do
          XDG_ACTIVATION_TOKEN="act-tok-42" "$bin" open Settings --seamless --dry-run | jq -e \
            --arg fm "$XDG_RUNTIME_DIR/onix-ios-onix-ipad.frontmost" \
            --arg dd "$XDG_RUNTIME_DIR/onix-ios-inbox-onix-ipad-com.apple.Preferences" '
            .ok == true
            and .action == "dry-run"
            and .seamless == true
            and .wayland_native == true
            and .window_client == "onix-ios-window-wl"
            and .app == "com.apple.Preferences"
            and .app_id == "dev.onixos.ios.com.apple.Preferences"
            and .title == "Settings"
            and .trim_chrome == true
            and .auto_close_on_exit == true
            and .decoration == "ssd"
            and .native_cursor_shape == true
            and .primary_selection == true
            and .frontmost_file == $fm
            and .drop_dir == $dd
            and .activation_token == "act-tok-42"
          ' >/dev/null
        done

        # 4b. Seamless is ON by default for `open <App>`; ONIX_IOS_SEAMLESS=0 and --no-seamless disable it
        "$NATIVE_BIN" open Settings --dry-run | jq -e '
          .ok == true
          and .seamless == true
          and .wayland_native == true
          and .app_id == "dev.onixos.ios.com.apple.Preferences"
        ' >/dev/null

        ONIX_IOS_SEAMLESS=0 "$NATIVE_BIN" open Settings --dry-run | jq -e '
          .ok == true
          and .seamless == false
          and .wayland_native == false
          and .app_id == "com.apple.Preferences"
        ' >/dev/null

        ONIX_IOS_SEAMLESS=1 "$NATIVE_BIN" open Settings --no-seamless --dry-run | jq -e '
          .ok == true
          and .seamless == false
          and .wayland_native == false
          and .app_id == "com.apple.Preferences"
        ' >/dev/null

        # Bare device launch (no app) remains non-seamless Home Screen mode by default
        "$NATIVE_BIN" --dry-run | jq -e '
          .ok == true
          and .seamless == false
          and .app == null
        ' >/dev/null

        # 4c. Positional %u URI passed to `onix-ios open <bid> --seamless <uri>` maps cleanly to open_arg
        "$NATIVE_BIN" open com.apple.mobilesafari --seamless "https://onixos.dev" --dry-run | jq -e '
          .ok == true
          and .seamless == true
          and .app == "com.apple.mobilesafari"
          and .app_id == "dev.onixos.ios.com.apple.mobilesafari"
          and .open_arg == "https://onixos.dev"
          and .open_arg_kind == "url"
          and .live_reflow == true
          and (.display_reflow_shim | type == "string")
          and (.display_reflow_shim | endswith("libonix_display_reflow.dylib"))
          and .display_ctl_sock == null
        ' >/dev/null

        # 4d. Display 0 live reflow auto-attach gate: ONLY auto-attaches simfb-ctrl.sock
        # when BOTH simfb-ctrl.sock AND libonix_display_reflow.dylib marker are active;
        # --no-live-reflow cleanly disables it.
        python3 - "$XDG_RUNTIME_DIR" "$NATIVE_BIN" <<"PYREFLOW"
import json, os, socket, subprocess, sys
rt, native_bin = sys.argv[1:3]
sock_path = os.path.join(rt, "x86sim-a64-onix-ipad-simfb-ctrl.sock")
marker_path = os.path.join(rt, "onix-ios-onix-ipad.reflow-shim")
if os.path.exists(sock_path):
    os.unlink(sock_path)
if os.path.exists(marker_path):
    os.unlink(marker_path)
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.bind(sock_path)
try:
    # Socket present WITHOUT reflow shim marker -> MUST NOT auto-attach Display 0
    r1 = json.loads(subprocess.check_output(
        [native_bin, "open", "com.apple.Preferences", "--seamless", "--dry-run"], text=True
    ))
    assert r1["live_reflow"] is True and r1["display_ctl_sock"] is None, r1
    want_shim = r1["display_reflow_shim"]
    assert want_shim and want_shim.endswith("libonix_display_reflow.dylib"), r1

    # Stale reflow shim marker (older Nix store build) -> MUST NOT treat as current
    # (forces one-time simulator restart to load the updated reflow shim)
    open(marker_path, "w", encoding="utf-8").write("/nix/store/00000000000000000000000000000000-old/lib/libonix_display_reflow.dylib\n")
    r_stale = json.loads(subprocess.check_output(
        [native_bin, "open", "com.apple.Preferences", "--seamless", "--dry-run"], text=True
    ))
    assert r_stale["live_reflow"] is True and r_stale["display_ctl_sock"] is None, r_stale

    # Socket present WITH matching reflow shim marker -> auto-attaches Display 0 + min_display_scale="2"
    open(marker_path, "w", encoding="utf-8").write(want_shim + "\n")
    r2 = json.loads(subprocess.check_output(
        [native_bin, "open", "com.apple.Preferences", "--seamless", "--dry-run"], text=True
    ))
    assert r2["live_reflow"] is True and r2["display_ctl_sock"] == sock_path, r2
    assert r2["min_display_scale"] == "2", r2

    # --no-live-reflow cleanly disables auto-attach even with marker present
    r3 = json.loads(subprocess.check_output(
        [native_bin, "open", "com.apple.Preferences", "--seamless", "--no-live-reflow", "--dry-run"], text=True
    ))
    assert r3["live_reflow"] is False and r3["display_ctl_sock"] is None, r3
finally:
    s.close()
    for p in (sock_path, marker_path):
        if os.path.exists(p):
            os.unlink(p)
print("[PASS] Display 0 live reflow auto-attach gate + --no-live-reflow verified")
PYREFLOW

        # 5. onix-ios sync-desktop --seamless against synthetic .app bundle with real PNG icon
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

def write_png(path, w, h, rgba):
    ihdr = struct.pack(">IIBBBBB", w, h, 8, 6, 0, 0, 0)
    row = b"\x00" + (bytes(rgba) * w)
    idat = zlib.compress(row * h, 6)
    with open(path, "wb") as f:
        f.write(PNG_SIG + chunk(b"IHDR", ihdr) + chunk(b"IDAT", idat) + chunk(b"IEND", b""))

app_dir = os.path.join(tmp, "bundles", "Preferences.app")
os.makedirs(app_dir, exist_ok=True)
write_png(os.path.join(app_dir, "AppIcon60x60@2x.png"), 120, 120, (40, 120, 220, 255))

listapps = {
    "com.apple.Preferences": {
        "ApplicationType": "System",
        "CFBundleDisplayName": "Settings",
        "Path": app_dir,
    }
}
with open(os.path.join(tmp, "listapps-seamless.json"), "w", encoding="utf-8") as f:
    json.dump(listapps, f, indent=2)
PY

        "$NATIVE_BIN" sync-desktop \
          --seamless \
          --listapps-json "$tmp/listapps-seamless.json" \
          --output-dir "$tmp/seamless-apps" \
          --exec-bin /usr/local/bin/onix-ios > "$tmp/sync-seamless.json"

        jq -e \
          --arg hicolor "$XDG_DATA_HOME/icons/hicolor/256x256/apps" \
          --arg icon "$XDG_DATA_HOME/icons/hicolor/256x256/apps/onix-ios-com.apple.Preferences.png" '
          .ok == true
          and .action == "sync-desktop"
          and .seamless == true
          and .count == 1
          and .icon_dir == $hicolor
          and .apps[0].bundle_id == "com.apple.Preferences"
          and .apps[0].startup_wm_class == "dev.onixos.ios.com.apple.Preferences"
          and .apps[0].icon_extracted == true
          and .apps[0].icon == $icon
          and .apps[0].exec == "/usr/local/bin/onix-ios open com.apple.Preferences --seamless %u"
        ' "$tmp/sync-seamless.json" >/dev/null

        df="$tmp/seamless-apps/onix-ios-com.apple.Preferences.desktop"
        test -f "$df"
        test -f "$XDG_DATA_HOME/icons/hicolor/256x256/apps/onix-ios-com.apple.Preferences.png"
        grep -qx '\[Desktop Entry\]' "$df"
        grep -qx 'Type=Application' "$df"
        grep -qx 'Version=1.0' "$df"
        grep -qx 'Name=Settings' "$df"
        grep -qx 'Terminal=false' "$df"
        grep -qx 'StartupNotify=true' "$df"
        grep -qx 'StartupWMClass=dev.onixos.ios.com.apple.Preferences' "$df"
        grep -qx 'X-GNOME-UsesNotifications=true' "$df"
        grep -qx 'Exec=/usr/local/bin/onix-ios open com.apple.Preferences --seamless %u' "$df"
        grep -qx "Icon=$XDG_DATA_HOME/icons/hicolor/256x256/apps/onix-ios-com.apple.Preferences.png" "$df"

        # 5b. Default on Wayland (without legacy flags) enables seamless; --no-seamless disables it
        WAYLAND_DISPLAY="wayland-1" "$NATIVE_BIN" sync-desktop \
          --listapps-json "$tmp/listapps-seamless.json" \
          --output-dir "$tmp/wayland-default-apps" \
          --exec-bin /usr/local/bin/onix-ios | jq -e '
          .ok == true
          and .seamless == true
          and .apps[0].startup_wm_class == "dev.onixos.ios.com.apple.Preferences"
        ' >/dev/null

        WAYLAND_DISPLAY="wayland-1" "$NATIVE_BIN" sync-desktop \
          --no-seamless \
          --listapps-json "$tmp/listapps-seamless.json" \
          --output-dir "$tmp/noseamless-apps" \
          --exec-bin /usr/local/bin/onix-ios | jq -e '
          .ok == true
          and .seamless == false
          and .apps[0].startup_wm_class == "com.apple.Preferences"
          and (.apps[0].exec | contains("--app com.apple.Preferences"))
        ' >/dev/null

        # 6. Live mock forwarding test: onix-ios open Settings --seamless notifies onix-iosd set-frontmost
        #    and passes all seamless flags + converted PPM icon to onix-ios-launch!
        python3 - "$XDG_RUNTIME_DIR/onix-iosd.sock" "$tmp/daemon-fm.log" <<"PY" &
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
        conn.sendall((json.dumps({"ok": True}) + "\n").encode("utf-8"))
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

        mock_launch="$tmp/mock-launch"
        cat >"$mock_launch" <<EOF
#!${pkgs.bash}/bin/bash
set -euo pipefail
if [ "\''${1:-}" = "--help" ]; then
  exec "$LAUNCH_BIN" --help
fi
printf '%s\n' "\$@" > "$tmp/forwarded-launch-args.txt"
exit 0
EOF
        chmod +x "$mock_launch"

        ONIX_IOS_LAUNCH_BIN="$mock_launch" \
        XDG_ACTIVATION_TOKEN="live-tok-7" \
          "$AARCH64_BIN" open Settings --remote-host mock-mac --seamless

        wait "$daemon_pid"

        # Verify daemon received set-frontmost RPC and runtime frontmost file was written
        jq -e '.cmd == "set-frontmost" and .device == "onix-ipad" and .bundle_id == "com.apple.Preferences"' "$tmp/daemon-fm.log" >/dev/null
        test "$(cat "$XDG_RUNTIME_DIR/onix-ios-onix-ipad.frontmost")" = "com.apple.Preferences"

        # Verify forwarded seamless flags to onix-ios-launch
        grep -qx -- '--wayland-native' "$tmp/forwarded-launch-args.txt"
        grep -qx -- '--seamless' "$tmp/forwarded-launch-args.txt"
        grep -qx -- '--app-bundle-id' "$tmp/forwarded-launch-args.txt"
        grep -qx -- 'com.apple.Preferences' "$tmp/forwarded-launch-args.txt"
        grep -qx -- 'dev.onixos.ios.com.apple.Preferences' "$tmp/forwarded-launch-args.txt"
        grep -qx -- '--frontmost-file' "$tmp/forwarded-launch-args.txt"
        grep -qx -- "$XDG_RUNTIME_DIR/onix-ios-onix-ipad.frontmost" "$tmp/forwarded-launch-args.txt"
        grep -qx -- '--auto-close-on-exit' "$tmp/forwarded-launch-args.txt"
        grep -qx -- '--decoration' "$tmp/forwarded-launch-args.txt"
        grep -qx -- 'ssd' "$tmp/forwarded-launch-args.txt"
        grep -qx -- '--native-cursor-shape' "$tmp/forwarded-launch-args.txt"
        grep -qx -- '--primary-selection' "$tmp/forwarded-launch-args.txt"
        grep -qx -- '--drop-dir' "$tmp/forwarded-launch-args.txt"
        grep -qx -- '--icon-file' "$tmp/forwarded-launch-args.txt"
        grep -qx -- "$XDG_RUNTIME_DIR/onix-ios-icon-com.apple.Preferences.ppm" "$tmp/forwarded-launch-args.txt"
        grep -qx -- '--activation-token' "$tmp/forwarded-launch-args.txt"
        grep -qx -- 'live-tok-7' "$tmp/forwarded-launch-args.txt"
        test -f "$XDG_RUNTIME_DIR/onix-ios-icon-com.apple.Preferences.ppm"
        test -d "$XDG_RUNTIME_DIR/onix-ios-inbox-onix-ipad-com.apple.Preferences"

        echo "onix-ios-seamless-launcher-check passed (${system})" > "$out"
      '';
}
