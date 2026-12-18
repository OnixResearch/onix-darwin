# SPDX-License-Identifier: Apache-2.0
# NixOS module for the AGPL-firewalled `vphone-linux` stack (`qemu-vphone` +
# `reims-vgpu` + `onix-vphone-surface-bridge`).
#
# Configures `vhost_vsock`, KVM/vsock/udmabuf host access, NixOS Vulkan ICD
# discovery, and an explicit AGPL-3.0 Section 13 compliance check whenever a
# deployment exposes `qemu-vphone` over a network.
{ config, lib, pkgs, ... }:

let
  cfg = config.services.onixDarwin.vphone;
in
{
  options.services.onixDarwin.vphone = {
    enable = lib.mkEnableOption "vphone-linux (qemu-vphone + reims-vgpu + onix-vphone-surface-bridge) host integration";

    enableVhostVsock = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = "Load the Linux `vhost_vsock` kernel module so `vphoned` (AF_VSOCK port 1339) works natively.";
    };

    enableKvm = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = "Grant the configured group access to `/dev/kvm`, `/dev/vhost-vsock`, and `/dev/udmabuf`.";
    };

    deviceGroup = lib.mkOption {
      type = lib.types.str;
      default = "kvm";
      description = "Host group granted read/write access to `/dev/kvm` and `/dev/vhost-vsock`.";
    };

    vulkanIcdPath = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = "/run/opengl-driver/share/vulkan/icd.d/nvidia_icd.json";
      description = ''
        Optional default Vulkan ICD manifest path exported via `VK_DRIVER_FILES`
        when present on disk so `reims-vgpu` and `qemu-vphone` task processes
        resolve the host GPU driver cleanly on NixOS.
      '';
    };

    extraPackages = lib.mkOption {
      type = lib.types.listOf lib.types.package;
      default = [ ];
      description = ''
        vphone packages (e.g. `onix-darwin.packages.<system>.qemu-vphone`,
        `reims-vgpu`, `metal2vulkan`, `onix-vphone-surface-bridge`) to add to
        `environment.systemPackages`.
      '';
    };

    networkExposed = lib.mkOption {
      type = lib.types.bool;
      default = false;
      description = ''
        Set to true if `qemu-vphone` (`AGPL-3.0-or-later / GPL-3.0`) is exposed
        to remote/network users (for example over remote display/SSH/MCP).
        Triggers AGPL-3.0 Section 13 corresponding source-offer obligations and
        requires setting `agplSourceOfferUrl`.
      '';
    };

    agplSourceOfferUrl = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      example = "https://github.com/YahiaAngelo/qemu-vphone";
      description = ''
        Public URL where remote users can obtain the Corresponding Source for
        `qemu-vphone` as required by AGPL-3.0 Section 13 when `networkExposed = true`.
      '';
    };
  };

  config = lib.mkIf cfg.enable {
    assertions = [
      {
        assertion = pkgs.stdenv.hostPlatform.isLinux;
        message = "services.onixDarwin.vphone is only supported on Linux hosts.";
      }
      {
        assertion =
          (!cfg.networkExposed)
          || (cfg.agplSourceOfferUrl != null
              && (lib.hasPrefix "https://" cfg.agplSourceOfferUrl
                  || lib.hasPrefix "http://" cfg.agplSourceOfferUrl));
        message = ''
          services.onixDarwin.vphone: `networkExposed = true` exposes AGPL-3.0-or-later
          `qemu-vphone` over a network. You MUST set `services.onixDarwin.vphone.agplSourceOfferUrl`
          to an https:// (or http://) URL fulfilling AGPL-3.0 Section 13 source-offer obligations.
        '';
      }
    ];

    boot.kernelModules = lib.mkIf cfg.enableVhostVsock [ "vhost_vsock" ];

    services.udev.extraRules = lib.mkIf cfg.enableKvm ''
      KERNEL=="kvm", GROUP="${cfg.deviceGroup}", MODE="0660"
      KERNEL=="vhost-vsock", GROUP="${cfg.deviceGroup}", MODE="0660"
      KERNEL=="udmabuf", GROUP="render", MODE="0660"
    '';

    environment.extraInit = lib.mkIf (cfg.vulkanIcdPath != null) ''
      if [ -z "''${VK_DRIVER_FILES:-}" ] && [ -f "${cfg.vulkanIcdPath}" ]; then
        export VK_DRIVER_FILES="${cfg.vulkanIcdPath}"
      fi
    '';

    environment.systemPackages = cfg.extraPackages;
  };
}
