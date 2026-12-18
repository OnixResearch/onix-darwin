{ pkgs, self, system, packages }:

let
  inherit (pkgs) lib;
  isLinux = pkgs.stdenv.hostPlatform.isLinux;
  isAarch64Darwin = system == "aarch64-darwin";
  firewallChecks = import ./firewall.nix { inherit pkgs self packages; };
  optionalImport = path:
    if builtins.pathExists path then import path { inherit pkgs self system packages; } else { };
in
firewallChecks
// {
  nickel-contracts = pkgs.runCommand "onix-darwin-nickel-contracts"
    {
      nativeBuildInputs = [ pkgs.nickel ];
    }
    ''
      set -euo pipefail
      for f in "${self}"/lib/*.ncl "${self}"/tests/contracts.ncl; do
        nickel typecheck "$f"
      done
      nickel eval "${self}/tests/contracts.ncl" | grep -q "tests = true"
      echo "nickel-contracts passed" > "$out"
    '';
}
// lib.optionalAttrs isLinux {
  ios-window-bridge-smoke =
    let
      client = packages.onix-ios-window;
      bridge = packages.onix-xnulinux-surface-bridge;
    in
    pkgs.runCommand "onix-darwin-ios-window-bridge-smoke"
      {
        nativeBuildInputs = [
          pkgs.file
          pkgs.jq
          pkgs.libjpeg.bin
          pkgs.python3
        ];
      }
      ''
        set -euo pipefail
        test -x "${client}/bin/onix-ios-window"
        test -x "${client}/bin/onix-ios-launch"
        test -x "${bridge}/bin/onix-xnulinux-surface-bridge"
        file "${client}/bin/onix-ios-window" | grep -q "ELF 64-bit"

        ONIX_IOS_WINDOW_BIN="${client}/bin/onix-ios-window" \
        ONIX_IOS_LAUNCH_BIN="${client}/bin/onix-ios-launch" \
          python3 "${self}/nix/ios-window-bridge/test-window-bridge.py"

        tmp="$(mktemp -d)"
        trap 'rm -rf "$tmp"' EXIT
        "${bridge}/bin/onix-xnulinux-surface-bridge" \
          --synthetic-fb --fb-dump "$tmp/xnu-fb" --width 320 --height 240 --crop 16,12,160,120 \
          --fps 120 --max-frames 20 --input-in "$tmp/in.evdev" \
          --socket "$tmp/xnu.sock" --once >"$tmp/bridge.log" 2>&1 &
        bridge_pid=$!
        for _ in $(seq 1 50); do
          [ -S "$tmp/xnu.sock" ] && break
          sleep 0.05
        done
        test -S "$tmp/xnu.sock"
        "${client}/bin/onix-ios-launch" \
          --backend xnulinux --socket "$tmp/xnu.sock" \
          --app-id com.example.smoke --headless-verify 5 \
          --summary-file "$tmp/summary.json"
        wait "$bridge_pid"
        jq -e '.ok == true and .header_bytes == 20 and .bgra_frames == 5 and .last_width == 160 and .last_height == 120' \
          "$tmp/summary.json" >/dev/null
        echo "ios-window-bridge-smoke passed" > "$out"
      '';
}
// lib.optionalAttrs isAarch64Darwin {
  ios-window-host-smoke =
    let
      host = packages.onix-ios-window-host;
    in
    pkgs.runCommand "onix-darwin-ios-window-host-smoke"
      {
        nativeBuildInputs = [
          pkgs.file
          pkgs.python3
        ];
      }
      ''
        set -euo pipefail
        test -x "${host}/bin/onix-ios-window-host"
        file "${host}/bin/onix-ios-window-host" | grep -q "Mach-O 64-bit"
        file "${host}/bin/onix-ios-window-host" | grep -q "arm64"
        python3 - "${host}/bin/onix-ios-window-host" <<"PYHOST"
import json, struct, subprocess, sys
bin_path = sys.argv[1]
def read_exact(s, n):
    b = bytearray()
    while len(b) < n:
        c = s.read(n - len(b))
        if not c: return None
        b.extend(c)
    return bytes(b)
for fmt, exp in (("jpeg", 2), ("bgra", 1)):
    p = subprocess.Popen([bin_path, "stream", "--synthetic-test", "--format", fmt, "--width", "160", "--height", "120", "--frames", "3", "--fps", "60"], stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    ready = frames = 0
    while True:
        h = read_exact(p.stdout, 20)
        if h is None: break
        m, v, t, w, ht, pl = struct.unpack("<4sHHIII", h)
        assert m == b"ONIX" and v == 1
        pay = read_exact(p.stdout, pl)
        if t == 3:
            meta = json.loads(pay.decode())
            if meta.get("event") == "ready":
                assert meta.get("protocol") == "onix-ios-window-v1"
                ready += 1
        elif t == exp:
            assert w == 160 and ht == 120
            frames += 1
    assert p.wait(timeout=15) == 0 and ready >= 1 and frames == 3
PYHOST
        echo "ios-window-host-smoke passed" > "$out"
      '';
}
// optionalImport ./device-backend-checks.nix
// optionalImport ./metal2vulkan-checks.nix
// optionalImport ./x86sim-checks.nix
// optionalImport ./x86sim-openurl-check.nix
// optionalImport ./x86sim-bridge-crop-check.nix
// optionalImport ./x86sim-input-ux-check.nix
// optionalImport ./x86sim-singleapp-check.nix
// optionalImport ./x86sim-desktop-ux-check.nix
// optionalImport ./x86sim-xdg-native-check.nix
// optionalImport ./vphone-checks.nix
// optionalImport ./hakios-checks.nix
// optionalImport ./ios-window-direct-sfbr-check.nix
// optionalImport ./ios-window-native-pointer-check.nix
// optionalImport ./onix-ios-module-check.nix
// optionalImport ./x86sim-native-pointer-bridge-check.nix
// optionalImport ./onix-iosd-check.nix
// optionalImport ./layer-b-scene-mux-check.nix
// optionalImport ./ios-window-power-ux-check.nix
// optionalImport ./onix-ios-snapshot-check.nix
// optionalImport ./x86sim-power-hud-check.nix
// optionalImport ./x86sim-power-launcher-check.nix
// optionalImport ./onix-ios-power-module-check.nix
// optionalImport ./ios-window-native-ux-check.nix
// optionalImport ./x86sim-dynamic-resize-check.nix
// optionalImport ./x86sim-app-first-check.nix
// optionalImport ./onix-ios-hw-bridge-check.nix
// optionalImport ./onix-ios-outbox-binfmt-check.nix
// optionalImport ./layer-b2-direct-exec-check.nix
// optionalImport ./onix-ios-catalog-check.nix
// optionalImport ./onix-ios-catalog-store-check.nix
// optionalImport ./onix-ios-display-ctl-check.nix
// optionalImport ./ios-window-wayland-dmabuf-check.nix
// optionalImport ./ios-window-live-resize-dmabuf-check.nix
// optionalImport ./layer-b2-m2-surface-check.nix
// optionalImport ./onix-ios-cross-arch-check.nix
// optionalImport ./layer-b2-m3-interpose-check.nix
// optionalImport ./ios-hw-audio-cam-check.nix
// optionalImport ./onix-ios-mcp-v2-check.nix
// optionalImport ./ios-window-wayland-seamless-check.nix
// optionalImport ./onix-iosd-seamless-check.nix
// optionalImport ./onix-ios-seamless-launcher-check.nix
// optionalImport ./onix-ios-seamless-modules-check.nix
// optionalImport ./onix-ios-display-reflow-check.nix
// optionalImport ./ios-window-wayland-compositor-e2e-check.nix
// optionalImport ./layer-b2-m3-arm64-crossbuild-check.nix
// optionalImport ./ios-window-wayland-asan-check.nix
// optionalImport ./onix-ios-audio-modular-check.nix
// optionalImport ./code-quality-ratchet-check.nix
// optionalImport ./onix-ios-catalog-arm64-build-check.nix
