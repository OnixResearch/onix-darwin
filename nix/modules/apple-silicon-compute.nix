# SPDX-License-Identifier: Apache-2.0
# Declarative NixOS module for Apple Silicon compute acceleration past stock Asahi.
{ config, lib, pkgs, ... }:

let
  cfg = config.services.onix-apple-compute;
  computePkgs = import ../packages/apple-silicon-compute.nix {
    inherit pkgs;
    system = pkgs.stdenv.hostPlatform.system;
    onixDarwinLib = import ../lib.nix { inherit lib; };
  };
in
{
  options.services.onix-apple-compute = {
    enable = lib.mkEnableOption "OnixOS Apple Silicon compute acceleration (CoopMat / Borealis / ANE)";

    stage = lib.mkOption {
      type = lib.types.enum [ "stage1-coopmat" "stage2-aurora" ];
      default = "stage1-coopmat";
      description = ''
        stage1-coopmat: Private Honeykrisp VK_KHR_cooperative_matrix ICD (Mesa 26.3-devel 439dc032d7)
          compatible with stock linux-asahi 7.3.x (zero kernel reboot, desktop Mesa untouched).
        stage2-aurora: Full Borealis 27.0-devel ICD (CoopMat + FP8 + 4 GiB SSBO + UMA heap_memory_percent)
          paired with linux-aurora (drm/aurora) and omarchy-ane tooling.
      '';
    };

    kernelFlavor = lib.mkOption {
      type = lib.types.enum [ "linux-asahi" "linux-aurora" ];
      default = "linux-asahi";
      description = "Active Apple Silicon Linux kernel family (enforces kernel-ICD ABI match at eval time).";
    };

    heapMemoryPercent = lib.mkOption {
      type = lib.types.ints.between 25 92;
      default = 90;
      description = "Borealis drirc heap_memory_percent UMA GPU heap limit (Stage 2, e.g. 90 => ~170 GiB on 189 GiB M2 Ultra).";
    };

    enableAneTools = lib.mkOption {
      type = lib.types.bool;
      default = false;
      description = "Install open-source omarchy-ane overlays and udev/CLI tooling for Apple Neural Engine (/dev/accel/accel0).";
    };

    icdJsonPath = lib.mkOption {
      type = lib.types.str;
      readOnly = true;
      default =
        if cfg.stage == "stage1-coopmat" then
          "${computePkgs.omarchy-mlx-vulkan-icd}/share/vulkan/icd.d/omarchy_coopmat_icd.aarch64.json"
        else
          "${computePkgs.vulkan-aurora-borealis-icd}/share/vulkan/icd.d/aurora_borealis_icd.aarch64.json";
      description = "Resolved Vulkan ICD JSON path for MLX/compute services.";
    };
  };

  config = lib.mkIf cfg.enable {
    assertions = [
      {
        assertion = pkgs.stdenv.hostPlatform.system == "aarch64-linux";
        message = "services.onix-apple-compute requires an aarch64-linux Apple Silicon host.";
      }
      {
        assertion = !(cfg.stage == "stage2-aurora" && cfg.kernelFlavor == "linux-asahi");
        message = ''
          Invalid kernel-ICD ABI pairing: stage2-aurora (vulkan-aurora Borealis 27.0-devel)
          requires kernelFlavor = "linux-aurora" (drm/aurora). Stock linux-asahi 7.3.x rejects
          Borealis 27.0 vkQueueSubmit with EINVAL. Use stage = "stage1-coopmat" on linux-asahi.
        '';
      }
    ];

    environment.systemPackages =
      lib.optional (cfg.stage == "stage1-coopmat") computePkgs.omarchy-mlx-vulkan-icd
      ++ lib.optional (cfg.stage == "stage2-aurora") computePkgs.vulkan-aurora-borealis-icd
      ++ lib.optional cfg.enableAneTools computePkgs.omarchy-ane-tools;

    environment.etc."drirc.d/99-onix-borealis-uma.conf" = lib.mkIf (cfg.stage == "stage2-aurora") {
      text = ''
        <?xml version="1.0"?>
        <driconf>
          <device driver="hk">
            <application name="OnixOS Apple Silicon Compute" executable="python3.14">
              <option name="heap_memory_percent" value="${toString cfg.heapMemoryPercent}" />
            </application>
            <application name="OnixOS MLX Serve" executable="mac-pro-mlx-serve">
              <option name="heap_memory_percent" value="${toString cfg.heapMemoryPercent}" />
            </application>
          </device>
        </driconf>
      '';
    };
  };
}
