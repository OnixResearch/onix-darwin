# SPDX-License-Identifier: Apache-2.0
# NixOS module for x86Sim + agent-sim + onix-x86sim-surface-bridge (x86_64-linux only).
{ config, lib, pkgs, ... }:

let
  cfg = config.services.onixDarwin.x86sim;
  isX86_64 = pkgs.stdenv.hostPlatform.isx86_64;
  onixDarwinLib = import ../lib.nix { inherit lib; };
  x86simPackages =
    if isX86_64 && pkgs.stdenv.hostPlatform.isLinux then
      import ../packages/x86sim.nix {
        inherit pkgs onixDarwinLib;
        system = pkgs.stdenv.hostPlatform.system;
      }
    else
      { };
in
{
  options.services.onixDarwin.x86sim = {
    enable = lib.mkEnableOption "x86Sim Linux iOS simulator runtime support, agent-sim CLI/MCP, and Wayland surface bridge";

    udmabufGroup = lib.mkOption {
      type = lib.types.enum [ "render" "video" ];
      default = "render";
      description = "Linux group granted rw (0660) access to /dev/udmabuf for zero-copy simulator framebuffers.";
    };

    package = lib.mkOption {
      type = lib.types.nullOr lib.types.package;
      default = x86simPackages.x86sim or null;
      defaultText = lib.literalExpression "onix-darwin.packages.x86_64-linux.x86sim";
      description = "x86sim package to install on x86_64-linux hosts.";
    };

    agentSimPackage = lib.mkOption {
      type = lib.types.nullOr lib.types.package;
      default = x86simPackages.agent-sim or null;
      defaultText = lib.literalExpression "onix-darwin.packages.x86_64-linux.agent-sim";
      description = "Apache-2.0 agent-sim CLI/MCP package to install on x86_64-linux hosts.";
    };

    bridgePackage = lib.mkOption {
      type = lib.types.nullOr lib.types.package;
      default = x86simPackages.onix-x86sim-surface-bridge or null;
      defaultText = lib.literalExpression "onix-darwin.packages.x86_64-linux.onix-x86sim-surface-bridge";
      description = "Out-of-process onix-x86sim-surface-bridge package to install on x86_64-linux hosts.";
    };
  };

  config = lib.mkIf (cfg.enable && isX86_64) {
    # x86Sim system-mode Darling prefix lives under /opt/x86sim; ensure /opt exists on NixOS.
    systemd.tmpfiles.rules = [
      "d /opt 0755 root root -"
    ];

    # Allow render/video group (and active local sessions via uaccess) to allocate udmabuf fds.
    services.udev.extraRules = ''
      KERNEL=="udmabuf", GROUP="${cfg.udmabufGroup}", MODE="0660", TAG+="uaccess"
    '';

    environment.systemPackages = lib.filter (p: p != null) [
      cfg.package
      cfg.agentSimPackage
      cfg.bridgePackage
    ];
  };
}
