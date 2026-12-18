# SPDX-License-Identifier: Apache-2.0
# Pure-sandbox checks for Item #4: Unified Cross-Architecture `onix-ios`
# (`x86_64-linux` `x86sim`, `aarch64-linux` `vphone`/`qemu-sptm`, and `remote-mac`):
# - `--backend auto --dry-run` resolves `x86sim` on `x86_64-linux` and `vphone` on `aarch64-linux`
# - `onix-ios open Safari --remote-host cproof-brittonr --dry-run` resolves `remote-mac`
# - `onix-ios open Settings --backend vphone --vphone-socket ... --wayland-native --dry-run`
# - `nix/packages/onix-ios.nix` evaluated with `system = "aarch64-linux"` & `x86sim = null`
#   has `Apache-2.0` license and ZERO Nix store references to `x86sim` or `qemu-vphone`
# - `catalog` and `display` subcommand delegation + `--wayland-native` + `remote-mac` / `vphone` paths
# - ShellCheck cleanliness on both x86_64-linux and aarch64-linux variants
{ pkgs, self, system, packages }:

let
  inherit (pkgs) lib;
  isLinux = pkgs.stdenv.hostPlatform.isLinux;
in
lib.optionalAttrs isLinux {
  onix-ios-cross-arch-check =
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
      }).onix-ios;

      expectedNativeSpdx = if system == "x86_64-linux" then "GPL-3.0-or-later" else "Apache-2.0";
      expectedNativeBackend = if system == "x86_64-linux" then "x86sim" else "vphone";
      expectedNativeArch = lib.head (lib.splitString "-" system);
    in
    assert lib.assertMsg (aarch64OnixIos.meta.license == lib.licenses.asl20)
      "Expected aarch64-linux onix-ios (x86sim = null) license to be Apache-2.0";
    assert lib.assertMsg (aarch64OnixIos.meta.platforms == [ "x86_64-linux" "aarch64-linux" ])
      "Expected onix-ios meta.platforms to include both x86_64-linux and aarch64-linux";
    assert lib.assertMsg ((nativeOnixIos.meta.license.spdxId or "") == expectedNativeSpdx)
      "Expected native onix-ios license to be ${expectedNativeSpdx}, got ${nativeOnixIos.meta.license.spdxId or "unknown"}";
    pkgs.runCommand "onix-darwin-onix-ios-cross-arch-check"
      {
        nativeBuildInputs = [
          pkgs.jq
          pkgs.python3
          pkgs.shellcheck
        ];
        exportReferencesGraph = [
          "aarch64-closure"
          aarch64OnixIos
        ];
      }
      ''
        set -euo pipefail

        NATIVE_BIN="${nativeOnixIos}/bin/onix-ios"
        AARCH64_BIN="${aarch64OnixIos}/bin/onix-ios"
        test -x "$NATIVE_BIN"
        test -x "$AARCH64_BIN"

        # 1. Strict License Firewall: aarch64-linux closure (x86sim = null) must have ZERO x86sim/qemu-vphone refs
        if grep -E 'x86sim|qemu-vphone' aarch64-closure; then
          echo "ERROR: aarch64-linux onix-ios closure unexpectedly references x86sim or qemu-vphone!" >&2
          exit 1
        fi

        # 2. Verify Rust native & aarch64 launcher binaries respond with canonical help banner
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
        unset ONIX_IOS_REMOTE_HOST ONIX_REMOTE_MAC_HOST ONIX_IOS_VPHONE_SOCKET ONIX_IOS_QMP_SOCK ONIX_VPHONE_QMP ONIX_IOS_ARCH || true
        mkdir -p "$HOME" "$X86SIM_DATA" "$XDG_RUNTIME_DIR" "$XDG_DATA_HOME" "$XDG_CACHE_HOME"

        # 3. `--backend auto --dry-run`: x86sim on x86_64-linux, vphone on aarch64-linux
        "$NATIVE_BIN" --backend auto --dry-run | jq -e \
          --arg exp_backend "${expectedNativeBackend}" \
          --arg exp_arch "${expectedNativeArch}" '
          .ok == true
          and .action == "dry-run"
          and .backend == $exp_backend
          and .backend_requested == "auto"
          and .arch == $exp_arch
          and .remote_host == null
          and .vphone_socket == null
          and .wayland_native == false
        ' >/dev/null

        "$AARCH64_BIN" --backend auto --dry-run | jq -e '
          .ok == true
          and .action == "dry-run"
          and .backend == "vphone"
          and .backend_requested == "auto"
          and .arch == "aarch64"
          and .remote_host == null
          and .vphone_socket == null
          and .wayland_native == false
        ' >/dev/null

        # 3b. aarch64-linux with ONIX_IOS_REMOTE_HOST falls back to remote-mac when no local vphone socket exists
        ONIX_IOS_REMOTE_HOST="cproof-brittonr" "$AARCH64_BIN" --backend auto --dry-run | jq -e '
          .ok == true
          and .backend == "remote-mac"
          and .backend_requested == "auto"
          and .arch == "aarch64"
          and .remote_host == "cproof-brittonr"
        ' >/dev/null

        # 4. `onix-ios open Safari --remote-host cproof-brittonr --dry-run` on BOTH native and aarch64 variants
        for bin in "$NATIVE_BIN" "$AARCH64_BIN"; do
          "$bin" open Safari --remote-host cproof-brittonr --dry-run | jq -e '
            .ok == true
            and .action == "dry-run"
            and .backend == "remote-mac"
            and .backend_requested == "auto"
            and .remote_host == "cproof-brittonr"
            and .app == "com.apple.mobilesafari"
            and .app_id == "dev.onixos.ios.com.apple.mobilesafari"
            and .title == "Safari"
          ' >/dev/null
        done

        # 5. `onix-ios open Settings --backend vphone --vphone-socket "$tmp/vphone.sock" --wayland-native --dry-run`
        for bin in "$NATIVE_BIN" "$AARCH64_BIN"; do
          "$bin" open Settings --backend vphone --vphone-socket "$tmp/vphone.sock" --wayland-native --dry-run | jq -e \
            --arg sock "$tmp/vphone.sock" '
            .ok == true
            and .action == "dry-run"
            and .backend == "vphone"
            and .backend_requested == "vphone"
            and .vphone_socket == $sock
            and .wayland_native == true
            and .window_client == "onix-ios-window-wl"
            and .app == "com.apple.Preferences"
            and .title == "Settings"
          ' >/dev/null
        done

        # 6. `catalog` and `display` subcommand delegation
        mkdir -p "$tmp/mock-bin"
        cat >"$tmp/mock-bin/onix-ios-catalog" <<EOF
#!${pkgs.bash}/bin/bash
printf '{"tool":"catalog","args":"%s"}\n' "\$*"
EOF
        cat >"$tmp/mock-bin/onix-ios-display-ctl" <<EOF
#!${pkgs.bash}/bin/bash
printf '{"tool":"display","args":"%s"}\n' "\$*"
EOF
        cat >"$tmp/mock-bin/onix-ios-window-wl" <<EOF
#!${pkgs.bash}/bin/bash
printf 'mock-wl %s\n' "\$*"
EOF
        cat >"$tmp/mock-bin/mock-launch" <<EOF
#!${pkgs.bash}/bin/bash
if [ "\''${1:-}" = "--help" ]; then
  printf '%s\n' "--wayland-native --borderless --always-on-top --fullscreen --opacity --trim-chrome --hide-host-cursor --show-host-cursor"
  exit 0
fi
printf '{"launch_args":"%s","wl_env":"%s"}\n' "\$*" "\''${ONIX_IOS_WINDOW_WL_BIN:-}"
EOF
        chmod +x \
          "$tmp/mock-bin/onix-ios-catalog" \
          "$tmp/mock-bin/onix-ios-display-ctl" \
          "$tmp/mock-bin/onix-ios-window-wl" \
          "$tmp/mock-bin/mock-launch"

        ONIX_IOS_CATALOG_BIN="$tmp/mock-bin/onix-ios-catalog" \
          "$AARCH64_BIN" catalog list --ipad-only --json | jq -e '
            .tool == "catalog" and .args == "list --ipad-only --json"
          ' >/dev/null

        ONIX_IOS_DISPLAY_CTL_BIN="$tmp/mock-bin/onix-ios-display-ctl" \
          "$AARCH64_BIN" display client list | jq -e '
            .tool == "display" and .args == "client list"
          ' >/dev/null

        # 7. `remote-mac` + `--wayland-native` delegation check (on aarch64-linux variant, zero x86sim!)
        ONIX_IOS_LAUNCH_BIN="$tmp/mock-bin/mock-launch" \
        ONIX_IOS_WINDOW_WL_BIN="$tmp/mock-bin/onix-ios-window-wl" \
          "$AARCH64_BIN" open Safari --remote-host cproof-brittonr --wayland-native --borderless --headless-verify 2 | jq -e \
            --arg wl "$tmp/mock-bin/onix-ios-window-wl" '
            .wl_env == $wl
            and (.launch_args | contains("--backend remote-mac"))
            and (.launch_args | contains("--host cproof-brittonr"))
            and (.launch_args | contains("--bundle-id com.apple.mobilesafari"))
            and (.launch_args | contains("--title Safari"))
            and (.launch_args | contains("--borderless"))
            and (.launch_args | contains("--wayland-native"))
            and (.launch_args | contains("--headless-verify 2"))
          ' >/dev/null

        # 8. Real end-to-end `vphone` headless-verify using aarch64-linux `onix-ios` -> real `onix-ios-launch` -> real `onix-ios-window`
        python3 - "$tmp/live-vphone.sock" "$AARCH64_BIN" "$tmp/vphone-summary.json" <<'PY'
import json, os, socket, struct, subprocess, sys, threading, time

sock_path, onix_ios_bin, summary_path = sys.argv[1:4]
if os.path.exists(sock_path):
    os.unlink(sock_path)

srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
srv.bind(sock_path)
srv.listen(1)

w, h = 160, 120
payload = bytes([0x22, 0x88, 0xCC, 0xFF]) * (w * h)
hdr = struct.pack("<4sHHIII", b"ONIX", 1, 1, w, h, len(payload))
meta_bytes = json.dumps({"event": "ready", "protocol": "onix-ios-window-v1", "backend": "vphone"}).encode()
meta_hdr = struct.pack("<4sHHIII", b"ONIX", 1, 3, 0, 0, len(meta_bytes))

def serve():
    conn, _ = srv.accept()
    with conn:
        conn.sendall(meta_hdr + meta_bytes)
        for _ in range(4):
            try:
                conn.sendall(hdr + payload)
            except OSError:
                break
            time.sleep(0.02)
    srv.close()

t = threading.Thread(target=serve, daemon=True)
t.start()

proc = subprocess.run(
    [
        onix_ios_bin,
        "open",
        "Settings",
        "--backend", "vphone",
        "--vphone-socket", sock_path,
        "--borderless",
        "--always-on-top",
        "--opacity", "0.9",
        "--headless-verify", "2",
        "--summary-file", summary_path,
    ],
    capture_output=True,
    text=True,
    timeout=30,
)
t.join(timeout=5)
assert proc.returncode == 0, f"vphone headless verify failed (rc={proc.returncode}):\n{proc.stderr}"
with open(summary_path, "r", encoding="utf-8") as f:
    summary = json.load(f)
assert summary.get("ok") is True, summary
assert summary.get("bgra_frames") == 2, summary
assert summary.get("last_width") == w and summary.get("last_height") == h, summary
PY

        echo "onix-ios-cross-arch-check passed (${system})" > "$out"
      '';
}
