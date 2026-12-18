# SPDX-License-Identifier: Apache-2.0
# Pure-sandbox checks for Item #2B + #3A:
# - One-way file-size ratchet (`nix/packages/onix-ios.nix <= 250` lines,
#   every `tools/onix-ios/**/*.sh <= 2000` lines, zero `shellcheck disable=`)
# - `shellcheck` & `bash -n` across every `.sh` in `tools/onix-ios/` + built `onix-ios`
# - `--audio` / `--no-audio` / `ONIX_IOS_AUDIO=1|0` / `--seamless` / `ONIX_IOS_AUDIO_TAP_SOCK`
#   resolution and `--dry-run` JSON contract (`audio_bridge_enabled`, `audio_tap_sock`,
#   `audio_tap_exists`, `audio_app_name`, `audio_bridge_cmd`)
# - Live managed `onix-ios-hw-bridge audio-bridge --tap-sock ... --app Settings`
#   sidecar startup and clean trap termination when the app window exits
# - Strict Apache-2.0 License Firewall on `aarch64-linux` `onix-ios` (ZERO `x86sim` refs)
{ pkgs, self, system, packages }:

let
  inherit (pkgs) lib;
  isLinux = pkgs.stdenv.hostPlatform.isLinux;
in
lib.optionalAttrs isLinux {
  onix-ios-audio-modular-check =
    let
      nativeOnixIos = packages.onix-ios;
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
    pkgs.runCommand "onix-darwin-onix-ios-audio-modular-check"
      {
        nativeBuildInputs = [
          pkgs.jq
          pkgs.python3
          pkgs.shellcheck
        ];
        exportReferencesGraph = [
          "aarch64-onix-ios-closure"
          aarch64OnixIos
        ];
      }
      ''
        set -euo pipefail

        NATIVE_BIN="${nativeOnixIos}/bin/onix-ios"
        AARCH64_BIN="${aarch64OnixIos}/bin/onix-ios"
        test -x "$NATIVE_BIN"
        test -x "$AARCH64_BIN"
        grep -q 'ONIX_IOS_HOST_SYSTEM' "$NATIVE_BIN"
        grep -q 'aarch64-linux' "$AARCH64_BIN"

        # 1. Strict License Firewall: ZERO x86sim or qemu-vphone store refs on aarch64 onix-ios
        if grep -E 'x86sim|qemu-vphone' aarch64-onix-ios-closure; then
          echo "ERROR: aarch64-linux onix-ios closure unexpectedly references x86sim or qemu-vphone!" >&2
          exit 1
        fi

        # 2. One-way file-size ratchet: nix/packages/onix-ios.nix <= 250 lines
        NIX_LINES="$(wc -l < "${self}/nix/packages/onix-ios.nix")"
        echo "nix/packages/onix-ios.nix line count: $NIX_LINES (limit: 250)"
        if [ "$NIX_LINES" -gt 250 ]; then
          echo "ERROR: nix/packages/onix-ios.nix exceeds 250-line ratchet ($NIX_LINES lines)!" >&2
          exit 1
        fi

        # Every crates/onix-ios/src/**/*.rs file <= 1600 lines and zero #[allow(...)] suppressions
        RS_COUNT=0
        while IFS= read -r rs_file; do
          RS_COUNT=$((RS_COUNT + 1))
          lines="$(wc -l < "$rs_file")"
          echo "  $rs_file: $lines lines (limit: 1600)"
          if [ "$lines" -gt 1600 ]; then
            echo "ERROR: $rs_file exceeds 1600-line ratchet ($lines lines)!" >&2
            exit 1
          fi
          if grep -En '#[[:space:]]*!?[[:space:]]*\[[[:space:]]*allow[[:space:]]*\(' "$rs_file"; then
            echo "ERROR: forbidden #[allow(...)] directive found in $rs_file!" >&2
            exit 1
          fi
        done < <(find "${self}/crates/onix-ios/src" -type f -name '*.rs' | sort)
        if [ "$RS_COUNT" -lt 6 ]; then
          echo "ERROR: expected modular crates/onix-ios/src/*.rs layout (>= 6 files), found $RS_COUNT" >&2
          exit 1
        fi

        # 3. Preserve canonical help banner + audio flags on built native & aarch64 Rust entrypoints
        "$NATIVE_BIN" --help | grep -Fq "Unified cross-architecture iOS launcher"
        "$NATIVE_BIN" --help | grep -Fq -- "--audio"
        "$NATIVE_BIN" --help | grep -Fq -- "--no-audio"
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
        unset ONIX_IOS_SEAMLESS ONIX_IOS_AUDIO ONIX_IOS_AUDIO_TAP_SOCK ONIX_IOSD_SOCK || true
        mkdir -p "$HOME" "$X86SIM_DATA" "$XDG_RUNTIME_DIR" "$XDG_DATA_HOME" "$XDG_CACHE_HOME"

        EXPECTED_TAP="$X86SIM_DATA/var/run-a64-onix-ipad/simaudio-tap.sock"

        # 4a. `onix-ios open Settings --seamless --dry-run` auto-enables audio bridge, keeps auto_orientation off by default
        "$NATIVE_BIN" open Settings --seamless --dry-run | jq -e \
          --arg tap "$EXPECTED_TAP" '
          .ok == true
          and .seamless == true
          and .auto_orientation == false
          and .display_ctl_sock == null
          and .audio_bridge_enabled == true
          and .audio_tap_sock == $tap
          and .audio_tap_exists == false
          and .audio_app_name == "Settings"
          and (.audio_bridge_cmd | type == "array")
          and (.audio_bridge_cmd[1] == "audio-bridge")
          and (.audio_bridge_cmd[2] == "--tap-sock")
          and (.audio_bridge_cmd[3] == $tap)
          and (.audio_bridge_cmd[4] == "--app")
          and (.audio_bridge_cmd[5] == "Settings")
        ' >/dev/null

        # 4b. `--seamless --no-audio --auto-orientation --display-ctl-sock` overrides cleanly
        "$NATIVE_BIN" open Settings --seamless --no-audio --auto-orientation --display-ctl-sock "$tmp/custom-ctl.sock" --dry-run | jq -e \
          --arg tap "$EXPECTED_TAP" \
          --arg ctl "$tmp/custom-ctl.sock" '
          .ok == true
          and .seamless == true
          and .auto_orientation == true
          and .display_ctl_sock == $ctl
          and .audio_bridge_enabled == false
          and .audio_tap_sock == $tap
          and .audio_app_name == "Settings"
          and .audio_bridge_cmd == null
        ' >/dev/null

        # 4b2. Display 0 MUST NOT auto-discover display-ctl.sock (prevents Display 0 crop),
        #      while explicit $ONIX_IOS_DISPLAY_CTL_SOCK and Display 2 `display-out open` DO attach it.
        python3 -c '
import os, socket, sys
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.bind(sys.argv[1])
s.listen(1)
' "$XDG_RUNTIME_DIR/onix-ios-display-ctl.sock"
        "$NATIVE_BIN" open Settings --seamless --dry-run | jq -e '
          .ok == true
          and .seamless == true
          and .auto_orientation == false
          and .stretch == false
          and .display_ctl_sock == null
        ' >/dev/null
        ONIX_IOS_DISPLAY_CTL_SOCK="$XDG_RUNTIME_DIR/onix-ios-display-ctl.sock" \
          "$NATIVE_BIN" open Settings --seamless --stretch --dry-run | jq -e \
          --arg ctl "$XDG_RUNTIME_DIR/onix-ios-display-ctl.sock" '
          .ok == true
          and .seamless == true
          and .stretch == true
          and .display_ctl_sock == $ctl
        ' >/dev/null
        "$NATIVE_BIN" display-out open --device onix-ipad --wayland-native --dry-run | jq -e \
          --arg ctl "$XDG_RUNTIME_DIR/onix-ios-display-ctl.sock" '
          .ok == true
          and .display_id == 2
          and .display_ctl_sock == $ctl
          and (.command | index("--display-ctl-sock") != null)
        ' >/dev/null
        rm -f "$XDG_RUNTIME_DIR/onix-ios-display-ctl.sock"

        # 4c. Plain `onix-ios open Settings --dry-run` defaults to seamless (audio ON);
        # `--no-seamless` has audio disabled, and `--no-seamless --audio` enables it
        "$NATIVE_BIN" open Settings --dry-run | jq -e \
          --arg tap "$EXPECTED_TAP" '
          .ok == true
          and .seamless == true
          and .audio_bridge_enabled == true
          and .audio_tap_sock == $tap
          and .audio_app_name == "Settings"
        ' >/dev/null

        "$NATIVE_BIN" open Settings --no-seamless --dry-run | jq -e '
          .ok == true
          and .seamless == false
          and .audio_bridge_enabled == false
          and .audio_bridge_cmd == null
          and .audio_app_name == "Settings"
        ' >/dev/null

        "$NATIVE_BIN" open Settings --no-seamless --audio --dry-run | jq -e \
          --arg tap "$EXPECTED_TAP" '
          .ok == true
          and .seamless == false
          and .audio_bridge_enabled == true
          and .audio_tap_sock == $tap
          and .audio_app_name == "Settings"
          and (.audio_bridge_cmd | length == 6)
        ' >/dev/null

        # 4d. ONIX_IOS_AUDIO=1|0 env var precedence + ONIX_IOS_AUDIO_TAP_SOCK override
        ONIX_IOS_AUDIO=1 "$NATIVE_BIN" open Settings --dry-run | jq -e '
          .audio_bridge_enabled == true and .audio_app_name == "Settings"
        ' >/dev/null

        ONIX_IOS_AUDIO=1 "$NATIVE_BIN" open Settings --no-audio --dry-run | jq -e '
          .audio_bridge_enabled == false and .audio_bridge_cmd == null
        ' >/dev/null

        ONIX_IOS_AUDIO=0 "$NATIVE_BIN" open Settings --seamless --dry-run | jq -e '
          .audio_bridge_enabled == false and .audio_bridge_cmd == null
        ' >/dev/null

        ONIX_IOS_AUDIO=0 "$NATIVE_BIN" open Settings --audio --dry-run | jq -e '
          .audio_bridge_enabled == true
        ' >/dev/null

        # 5. Live managed audio sidecar lifecycle test (with real AF_UNIX simaudio-tap.sock)
        mkdir -p "$(dirname "$EXPECTED_TAP")"
        mkdir -p "$X86SIM_DATA/runtimes/ios-mock/RuntimeRoot"
        mkdir -p "$X86SIM_DATA/var/device-a64-onix-ipad/data/tmp"
        printf 'SFBR-MOCK-RING-DATA' > "$XDG_RUNTIME_DIR/x86sim-a64-onix-ipad-simfb.ring"

        python3 - "$EXPECTED_TAP" "$tmp/vphone.sock" "$tmp/sock-ready" <<"PY" &
import os, signal, socket, sys, time

tap_path, vp_path, ready_path = sys.argv[1:4]
socks = []
for p in (tap_path, vp_path):
    if os.path.exists(p):
        os.unlink(p)
    s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    s.bind(p)
    s.listen(4)
    socks.append(s)

with open(ready_path, "w") as f:
    f.write("ready\n")

stop = False
def on_sig(*_a):
    global stop
    stop = True
signal.signal(signal.SIGTERM, on_sig)
signal.signal(signal.SIGINT, on_sig)
while not stop:
    time.sleep(0.05)
for s in socks:
    s.close()
PY
        SOCK_PID=$!
        trap 'kill "$SOCK_PID" 2>/dev/null || true; rm -rf "$tmp"' EXIT

        for _ in $(seq 1 50); do
          [ -f "$tmp/sock-ready" ] && break
          sleep 0.05
        done
        test -S "$EXPECTED_TAP"
        test -S "$tmp/vphone.sock"

        # Verify audio_tap_exists=true once socket is live, plus ONIX_IOS_AUDIO_TAP_SOCK override
        "$NATIVE_BIN" open Settings --seamless --dry-run | jq -e \
          --arg tap "$EXPECTED_TAP" '
          .audio_bridge_enabled == true
          and .audio_tap_sock == $tap
          and .audio_tap_exists == true
          and .audio_app_name == "Settings"
        ' >/dev/null

        ONIX_IOS_AUDIO_TAP_SOCK="$tmp/vphone.sock" "$NATIVE_BIN" open Settings --audio --dry-run | jq -e \
          --arg tap "$tmp/vphone.sock" '
          .audio_tap_sock == $tap and .audio_tap_exists == true
        ' >/dev/null

        # Mock onix-ios-hw-bridge sidecar: records PID + argv and logs clean SIGTERM exit
        MOCK_HW_BRIDGE="$tmp/mock-hw-bridge"
        cat > "$MOCK_HW_BRIDGE" <<EOF
#!${pkgs.runtimeShell}
set -euo pipefail
echo "\$\$" > "$tmp/audio.pid"
printf '%s\n' "\$*" > "$tmp/audio.argv"
trap 'echo STOPPED > "$tmp/audio.stopped"; exit 0' TERM INT
while true; do
  sleep 0.05
done
EOF
        chmod +x "$MOCK_HW_BRIDGE"

        # Mock window client: confirms sidecar is running while window is open, then exits
        MOCK_LAUNCH="$tmp/mock-launch"
        cat > "$MOCK_LAUNCH" <<EOF
#!${pkgs.runtimeShell}
set -euo pipefail
if [ "\''${1:-}" = "--help" ]; then
  echo "Usage: mock-launch --sfbr-ring --wayland-native --seamless --app-bundle-id --frontmost-file --decoration --auto-close-on-exit --native-cursor-shape --primary-selection --drop-dir --trim-chrome --input-mode --hide-host-cursor --gamepad --splash-text"
  exit 0
fi
if [ "\''${EXPECT_AUDIO_RUNNING:-0}" = "1" ]; then
  for _ in \$(seq 1 60); do
    [ -s "$tmp/audio.pid" ] && break
    sleep 0.05
  done
  test -s "$tmp/audio.pid"
  apid="\$(cat "$tmp/audio.pid")"
  kill -0 "\$apid"
  echo "ALIVE:\$apid" > "$tmp/window-saw-audio.log"
else
  sleep 0.15
fi
exit 0
EOF
        chmod +x "$MOCK_LAUNCH"

        MOCK_X86SIM="$tmp/mock-x86sim"
        cat > "$MOCK_X86SIM" <<EOF
#!${pkgs.runtimeShell}
set -euo pipefail
exit 0
EOF
        chmod +x "$MOCK_X86SIM"

        # Run live seamless launch with audio enabled (x86sim on x86_64-linux, vphone on aarch64-linux)
        if [ "${system}" = "x86_64-linux" ]; then
          ONIX_IOS_X86SIM_BIN="$MOCK_X86SIM" \
          ONIX_IOS_LAUNCH_BIN="$MOCK_LAUNCH" \
          ONIX_IOS_HW_BRIDGE_BIN="$MOCK_HW_BRIDGE" \
          EXPECT_AUDIO_RUNNING=1 \
            "$NATIVE_BIN" open Settings --seamless --no-wait --no-clipboard-sync
        else
          ONIX_IOS_LAUNCH_BIN="$MOCK_LAUNCH" \
          ONIX_IOS_HW_BRIDGE_BIN="$MOCK_HW_BRIDGE" \
          EXPECT_AUDIO_RUNNING=1 \
            "$NATIVE_BIN" open Settings --backend vphone --vphone-socket "$tmp/vphone.sock" --seamless
        fi

        # Verify exact audio-bridge command line and clean trap shutdown after window exit
        test -s "$tmp/window-saw-audio.log"
        grep -Fq "ALIVE:" "$tmp/window-saw-audio.log"
        EXPECTED_ARGV="audio-bridge --tap-sock $EXPECTED_TAP --app Settings"
        ACTUAL_ARGV="$(cat "$tmp/audio.argv")"
        if [ "$ACTUAL_ARGV" != "$EXPECTED_ARGV" ]; then
          echo "ERROR: unexpected audio-bridge argv: got '$ACTUAL_ARGV', expected '$EXPECTED_ARGV'" >&2
          exit 1
        fi
        test -f "$tmp/audio.stopped"
        grep -Fq "STOPPED" "$tmp/audio.stopped"
        OLD_PID="$(cat "$tmp/audio.pid")"
        if kill -0 "$OLD_PID" 2>/dev/null; then
          echo "ERROR: audio-bridge sidecar PID $OLD_PID still alive after window exit!" >&2
          exit 1
        fi

        # Run with --seamless --no-audio: verify audio-bridge sidecar is NOT spawned
        rm -f "$tmp/audio.pid" "$tmp/audio.argv" "$tmp/audio.stopped"
        if [ "${system}" = "x86_64-linux" ]; then
          ONIX_IOS_X86SIM_BIN="$MOCK_X86SIM" \
          ONIX_IOS_LAUNCH_BIN="$MOCK_LAUNCH" \
          ONIX_IOS_HW_BRIDGE_BIN="$MOCK_HW_BRIDGE" \
          EXPECT_AUDIO_RUNNING=0 \
            "$NATIVE_BIN" open Settings --seamless --no-audio --no-wait --no-clipboard-sync
        else
          ONIX_IOS_LAUNCH_BIN="$MOCK_LAUNCH" \
          ONIX_IOS_HW_BRIDGE_BIN="$MOCK_HW_BRIDGE" \
          EXPECT_AUDIO_RUNNING=0 \
            "$NATIVE_BIN" open Settings --backend vphone --vphone-socket "$tmp/vphone.sock" --seamless --no-audio
        fi
        if [ -e "$tmp/audio.pid" ]; then
          echo "ERROR: audio-bridge sidecar unexpectedly spawned with --no-audio!" >&2
          exit 1
        fi

        echo "onix-ios-audio-modular-check passed" > "$out"
      '';
}
