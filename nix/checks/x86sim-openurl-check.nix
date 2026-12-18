# SPDX-License-Identifier: Apache-2.0
# Pure-sandbox check for open-source GPL-3.0-or-later host/openurl fallback (x86sim@f0a4d22c).
{ pkgs, self, system, packages }:

let
  inherit (pkgs) lib;
in
lib.optionalAttrs (system == "x86_64-linux") {
  x86sim-openurl-check =
    let
      x86simDrv = packages.x86sim;
      ossOpenurl = packages.x86sim-oss-openurl;
      agentSim = packages.agent-sim;
      bridge = packages.onix-x86sim-surface-bridge;
      extracted = x86simDrv.passthru.extracted;
    in
    pkgs.runCommand "onix-darwin-x86sim-openurl-check"
      {
        nativeBuildInputs = [
          pkgs.file
          pkgs.diffutils
        ];
      }
      ''
        set -euo pipefail

        # 1. Verify x86sim-oss-openurl metadata, passthru wiring, and Mach-O 64-bit arm64 binaries
        test "${ossOpenurl.meta.license.spdxId}" = "GPL-3.0-or-later"
        test "${x86simDrv.passthru.ossOpenurl}" = "${ossOpenurl}"
        sh -n "${extracted}/AppRun"

        for _arch in arm64 arm64-tvos arm64-watchos arm64-xros; do
          _oss="${ossOpenurl}/host/openurl/$_arch/openurl"
          _bridge="${extracted}/usr/share/x86sim/payload/host/openurl/$_arch/openurl.bridge"
          test -x "$_oss"
          test -x "$_bridge"
          file "$_oss" | grep -q "Mach-O 64-bit arm64"
          file "$_bridge" | grep -q "Mach-O 64-bit arm64"
          # OSS openurl must NOT depend on Apple's CoreSimulatorBridge; v0.9.0 bridge binary does
          ! grep -aq "CoreSimulatorBridge" "$_oss"
          grep -aq "CoreSimulatorBridge" "$_bridge"
          ! cmp -s "$_oss" "$_bridge"
        done

        # 2. Running AppRun version WITHOUT applesim/stamp.json installs OSS openurl
        #    (bytes match x86sim-oss-openurl, writable, works cleanly across 2 invocations)
        tmp="$(mktemp -d)"
        trap 'rm -rf "$tmp"' EXIT

        X86SIM_DATA="$tmp/data" X86SIM_CACHE="$tmp/cache" X86SIM_DARLING_MODE="nonroot" \
          "${extracted}/AppRun" version | grep -q "x86Sim 0.9.0"

        for _arch in arm64 arm64-tvos arm64-watchos arm64-xros; do
          _installed="$tmp/data/app/0.9.0/host/openurl/$_arch/openurl"
          _bak="$tmp/data/app/0.9.0/host/openurl/$_arch/openurl.bridge"
          test -x "$_installed"
          test -w "$_installed"
          test -x "$_bak"
          cmp -s "$_installed" "${ossOpenurl}/host/openurl/$_arch/openurl"
          cmp -s "$_bak" "${extracted}/usr/share/x86sim/payload/host/openurl/$_arch/openurl.bridge"
        done

        # Second consecutive invocation stays idempotent and writable
        X86SIM_DATA="$tmp/data" X86SIM_CACHE="$tmp/cache" X86SIM_DARLING_MODE="nonroot" \
          "${extracted}/AppRun" version | grep -q "x86Sim 0.9.0"
        test -w "$tmp/data/app/0.9.0/host/openurl/arm64/openurl"
        cmp -s "$tmp/data/app/0.9.0/host/openurl/arm64/openurl" "${ossOpenurl}/host/openurl/arm64/openurl"

        # 3. Creating $X86SIM_DATA/applesim/stamp.json restores v0.9.0 openurl.bridge
        mkdir -p "$tmp/data/applesim"
        printf '{"source":"test"}\n' > "$tmp/data/applesim/stamp.json"
        X86SIM_DATA="$tmp/data" X86SIM_CACHE="$tmp/cache" X86SIM_DARLING_MODE="nonroot" \
          "${extracted}/AppRun" version | grep -q "x86Sim 0.9.0"

        for _arch in arm64 arm64-tvos arm64-watchos arm64-xros; do
          _installed="$tmp/data/app/0.9.0/host/openurl/$_arch/openurl"
          test -x "$_installed"
          test -w "$_installed"
          cmp -s "$_installed" "${extracted}/usr/share/x86sim/payload/host/openurl/$_arch/openurl.bridge"
          ! cmp -s "$_installed" "${ossOpenurl}/host/openurl/$_arch/openurl"
        done

        # 4. Removing stamp.json restores OSS openurl again
        rm -f "$tmp/data/applesim/stamp.json"
        X86SIM_DATA="$tmp/data" X86SIM_CACHE="$tmp/cache" X86SIM_DARLING_MODE="nonroot" \
          "${extracted}/AppRun" version | grep -q "x86Sim 0.9.0"
        cmp -s "$tmp/data/app/0.9.0/host/openurl/arm64/openurl" "${ossOpenurl}/host/openurl/arm64/openurl"

        # 5. X86SIM_DISABLE_OSS_OPENURL=1 keeps/restores openurl.bridge (both existing and fresh data dir)
        X86SIM_DISABLE_OSS_OPENURL=1 X86SIM_DATA="$tmp/data" X86SIM_CACHE="$tmp/cache" X86SIM_DARLING_MODE="nonroot" \
          "${extracted}/AppRun" version | grep -q "x86Sim 0.9.0"
        cmp -s "$tmp/data/app/0.9.0/host/openurl/arm64/openurl" \
          "${extracted}/usr/share/x86sim/payload/host/openurl/arm64/openurl.bridge"

        X86SIM_DISABLE_OSS_OPENURL=1 X86SIM_DATA="$tmp/data-disabled" X86SIM_CACHE="$tmp/cache-disabled" X86SIM_DARLING_MODE="nonroot" \
          "${extracted}/AppRun" version | grep -q "x86Sim 0.9.0"
        cmp -s "$tmp/data-disabled/app/0.9.0/host/openurl/arm64/openurl" \
          "${extracted}/usr/share/x86sim/payload/host/openurl/arm64/openurl.bridge"

        # 6. Upgrade path: pre-existing staged $APP missing openurl.bridge seeds backup and installs OSS openurl
        rm -f "$tmp/data/app/0.9.0/host/openurl/arm64/openurl.bridge"
        X86SIM_DATA="$tmp/data" X86SIM_CACHE="$tmp/cache" X86SIM_DARLING_MODE="nonroot" \
          "${extracted}/AppRun" version | grep -q "x86Sim 0.9.0"
        test -x "$tmp/data/app/0.9.0/host/openurl/arm64/openurl.bridge"
        cmp -s "$tmp/data/app/0.9.0/host/openurl/arm64/openurl" "${ossOpenurl}/host/openurl/arm64/openurl"

        # 7. License firewall: Apache-2.0 components must NOT reference GPL x86sim-oss-openurl
        ! grep -rq "${ossOpenurl}" "${agentSim}"
        ! grep -rq "${ossOpenurl}" "${bridge}"

        echo "x86sim-openurl-check passed (4 archs, OSS fallback + stamp.json restore + disable toggle + license firewall)" > "$out"
      '';
}
