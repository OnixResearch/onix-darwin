# SPDX-License-Identifier: Apache-2.0
# Sandbox convergence checks for the shared `metal2vulkan` GPU translation layer
# across `vphone`, `xnulinux`, and `x86sim` (x86_64-linux & aarch64-linux).
{ pkgs, self, system, packages }:

let
  inherit (pkgs) lib;
  isLinux = pkgs.stdenv.hostPlatform.isLinux;
  isX86_64Linux = system == "x86_64-linux";
in
lib.optionalAttrs isLinux {
  metal2vulkan-convergence =
    let
      m2v = packages.metal2vulkan;
      probe = packages.metal2vulkan-probe;
      envWrap = packages.metal2vulkan-env;
      reims = packages.reims-vgpu;
      qemu = packages.qemu-vphone;
      drmd = packages.xnulinux-drmd;

      m2vDrv = builtins.unsafeDiscardStringContext m2v.drvPath;
      reimsM2vDrv = builtins.unsafeDiscardStringContext reims.passthru.metal2vulkan.drvPath;
      qemuM2vDrv = builtins.unsafeDiscardStringContext qemu.passthru.metal2vulkan.drvPath;
      drmdM2vDrv = builtins.unsafeDiscardStringContext drmd.passthru.metal2vulkan.drvPath;
      x86simM2vDrv =
        if isX86_64Linux then
          builtins.unsafeDiscardStringContext packages.x86sim.passthru.metal2vulkan.drvPath
        else
          m2vDrv;
      x86simSourceM2vDrv =
        if isX86_64Linux && (packages ? x86sim-from-source) then
          builtins.unsafeDiscardStringContext packages.x86sim-from-source.passthru.metal2vulkan.drvPath
        else
          m2vDrv;
    in
    pkgs.runCommand "onix-darwin-metal2vulkan-convergence"
      {
        nativeBuildInputs = [
          pkgs.file
          pkgs.jq
          pkgs.nickel
          pkgs.python3
        ];
      }
      ''
        set -euo pipefail

        # 1. Single-source metal2vulkan drvPath convergence across vphone, xnulinux, and x86sim
        test "${m2vDrv}" = "${reimsM2vDrv}"
        test "${m2vDrv}" = "${qemuM2vDrv}"
        test "${m2vDrv}" = "${drmdM2vDrv}"
        test "${m2vDrv}" = "${x86simM2vDrv}"
        test "${m2vDrv}" = "${x86simSourceM2vDrv}"
        test "${m2v.passthru.upstreamRev}" = "6adfad109541dcfe2a103569eabdfb34bc7c4cf0"

        # 2. Verify metal2vulkan CLI binary, license notices, and capabilities descriptor
        #    (building packages.metal2vulkan runs the full metal2vulkan-air unit test suite).
        test -x "${m2v}/bin/metal2vulkan"
        file "${m2v}/bin/.metal2vulkan-wrapped" | grep -q "ELF 64-bit"
        test -f "${m2v}/share/doc/metal2vulkan/LICENSE"
        test -f "${m2v}/share/metal2vulkan/capabilities.json"
        jq -e '
          .schema == "onix-metal2vulkan-capabilities-v1"
          and .upstream_rev == "6adfad109541dcfe2a103569eabdfb34bc7c4cf0"
          and .vulkan_min_version == "1.3"
          and .require_astc_ldr == true
          and .require_etc2 == true
          and (.consumers == ["vphone", "xnulinux", "x86sim"])
        ' "${m2v}/share/metal2vulkan/capabilities.json" >/dev/null

        # 3. Verify Apache-2.0 metal2vulkan-probe and metal2vulkan-env against synthetic ICD
        #    manifests for RADV, NVIDIA GB10, and Mesa Lavapipe, plus Nickel contract parity.
        test -x "${probe}/bin/metal2vulkan-probe"
        test -x "${envWrap}/bin/metal2vulkan-env"

        tmp="$(mktemp -d)"
        trap 'rm -rf "$tmp"' EXIT
        mkdir -p "$tmp/icds"
        echo '{"file_format_version":"1.0.0","ICD":{"library_path":"libvulkan_radeon.so","api_version":"1.3.280"}}' > "$tmp/icds/radeon_icd.x86_64.json"
        echo '{"file_format_version":"1.0.0","ICD":{"library_path":"libGLX_nvidia.so.0","api_version":"1.3.280"}}' > "$tmp/icds/nvidia_icd.aarch64.json"
        echo '{"file_format_version":"1.0.0","ICD":{"library_path":"libvulkan_lvp.so","api_version":"1.3.280"}}' > "$tmp/icds/lvp_icd.x86_64.json"

        for prof in radv nvidia lavapipe; do
          "${probe}/bin/metal2vulkan-probe" \
            --icd-dir "$tmp/icds" \
            --icd-profile "$prof" \
            --consumer vphone \
            --json > "$tmp/probe-$prof.json"

          jq -e --arg p "$prof" '
            .icd_profile == $p
            and .vulkan_min_version == "1.3"
            and .require_astc_ldr == true
            and .require_etc2 == true
            and .consumer_stack == "vphone"
            and (.selected_icd | type == "string" and length > 0)
          ' "$tmp/probe-$prof.json" >/dev/null

          # Validate emitted probe fields directly against lib/metal2vulkan.ncl Metal2VulkanConfig!
          python3 - "$tmp/probe-$prof.json" "${self}/lib/metal2vulkan.ncl" "$tmp/check-$prof.ncl" <<"PYNCL"
import json, sys
data = json.load(open(sys.argv[1], "r", encoding="utf-8"))
m2v_ncl = sys.argv[2]
out_ncl = sys.argv[3]
cfg = f"""
let m2v = import "{m2v_ncl}" in
let cfg = {{
  vulkan_min_version = {json.dumps(data["vulkan_min_version"])},
  require_astc_ldr = {"true" if data["require_astc_ldr"] else "false"},
  require_etc2 = {"true" if data["require_etc2"] else "false"},
  icd_profile = '{data["icd_profile"]},
  consumer_stack = '{data["consumer_stack"]},
  icd_manifest_path = {json.dumps(data["selected_icd"])},
}} | m2v.Metal2VulkanConfig in
cfg.icd_profile == '{data["icd_profile"]}
"""
with open(out_ncl, "w", encoding="utf-8") as f:
    f.write(cfg)
PYNCL
          nickel eval "$tmp/check-$prof.ncl" | grep -qx "true"
        done

        # Verify metal2vulkan-env selects Mesa Lavapipe ICD cleanly in sandbox
        vk_out="$("${envWrap}/bin/metal2vulkan-env" --icd-profile lavapipe -- sh -c 'printf "%s|%s\n" "$VK_DRIVER_FILES" "$ONIX_METAL2VULKAN_ICD"')"
        echo "$vk_out" | grep -q "lvp_icd.*|lavapipe"

        # 4. Strict license firewall: Apache-2.0 probe/env and GPL-2.0-only xnudrmd binary
        #    MUST NOT contain any store reference to GPL-2+/LGPL-3+ metal2vulkan.
        ! grep -rq "${m2v}" "${probe}"
        ! grep -rq "${m2v}" "${envWrap}"
        ! grep -q "${m2v}" "${drmd}/bin/xnudrmd"

        echo "metal2vulkan-convergence passed (single-source rev ${m2v.passthru.upstreamRev}, vphone+xnulinux+x86sim converged, ICD profiles + Nickel contract + license firewall verified)" > "$out"
      '';
}
