# SPDX-License-Identifier: Apache-2.0
# NixOS module managing the host-side operator BYO Apple asset vault.
#
# Hard invariant: Apple IPSWs, DMGs, IPAs, SDKs, kernelcaches, and trustcaches
# MUST live strictly outside `/nix/store/`.
{ config, lib, pkgs, ... }:

let
  cfg = config.services.onixDarwin.appleVault;

  isInNixStore = path:
    lib.hasPrefix "/nix/store" path
    || lib.hasInfix "/nix/store/" path;

  vaultSubdirs = [
    "ipsw"
    "simulators"
    "sdks"
    "vphone"
    "hakios"
    "manifests"
  ];
in
{
  options.services.onixDarwin.appleVault = {
    enable = lib.mkEnableOption "Onix Darwin BYO Apple asset vault directory management";

    vaultPath = lib.mkOption {
      type = lib.types.str;
      default = "/var/lib/onix-darwin/vault";
      description = ''
        Host directory storing operator-supplied (BYO) Apple assets and manifests.
        Must be an absolute path strictly outside `/nix/store/`.
      '';
    };

    user = lib.mkOption {
      type = lib.types.str;
      default = "root";
      description = "Owner user for the BYO Apple asset vault directories.";
    };

    group = lib.mkOption {
      type = lib.types.str;
      default = "onix-apple-vault";
      description = "Owner group for the BYO Apple asset vault directories.";
    };

    createGroup = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = "Whether to declare `users.groups.<group>` automatically.";
    };

    mode = lib.mkOption {
      type = lib.types.str;
      default = "0750";
      description = "Directory permission mode applied via systemd-tmpfiles.";
    };

    manifestPath = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = ''
        Optional host path to an `onix-apple-vault-manifest-v1` JSON file.
        When set, must reside strictly outside `/nix/store/`.
      '';
    };

    package = lib.mkOption {
      type = lib.types.nullOr lib.types.package;
      default = null;
      description = "Optional `onix-apple-vault` CLI package to install in `environment.systemPackages`.";
    };
  };

  config = lib.mkIf cfg.enable {
    assertions = [
      {
        assertion = lib.hasPrefix "/" cfg.vaultPath;
        message = "services.onixDarwin.appleVault.vaultPath must be an absolute path (got: ${cfg.vaultPath}).";
      }
      {
        assertion = !(isInNixStore cfg.vaultPath);
        message = "services.onixDarwin.appleVault.vaultPath must NOT reference /nix/store/ (zero-Apple-binaries policy; got: ${cfg.vaultPath}).";
      }
      {
        assertion = cfg.manifestPath == null || !(isInNixStore cfg.manifestPath);
        message = "services.onixDarwin.appleVault.manifestPath must NOT reference /nix/store/ (got: ${toString cfg.manifestPath}).";
      }
    ];

    users.groups = lib.mkIf cfg.createGroup {
      ${cfg.group} = { };
    };

    systemd.tmpfiles.rules =
      [
        "d ${cfg.vaultPath} ${cfg.mode} ${cfg.user} ${cfg.group} -"
      ]
      ++ map (sub: "d ${cfg.vaultPath}/${sub} ${cfg.mode} ${cfg.user} ${cfg.group} -") vaultSubdirs;

    environment.systemPackages = lib.optional (cfg.package != null) cfg.package;
  };
}
