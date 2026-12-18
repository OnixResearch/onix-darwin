# SPDX-License-Identifier: Apache-2.0
# Pure-sandbox evaluation & build checks for `nixosModules.onix-ios` and `homeManagerModules.onix-ios`.
{ pkgs, self, system, packages }:

let
  inherit (pkgs) lib;
in
lib.optionalAttrs (system == "x86_64-linux") {
  onix-ios-module-check =
    let
      nixosEval = import (pkgs.path + "/nixos/lib/eval-config.nix") {
        inherit system;
        modules = [
          self.nixosModules.onix-ios
          ({ ... }: {
            system.stateVersion = "25.05";
            boot.loader.grub.enable = false;
            fileSystems."/" = {
              device = "none";
              fsType = "tmpfs";
            };
            services.onixIos = {
              enable = true;
              warmDaemon.autoStart = true;
              apps.settings = {
                bundleId = "com.apple.Preferences";
                name = "iPad Settings";
                trimChrome = true;
                kiosk = "close";
                landscape = true;
              };
              webKiosk = {
                enable = true;
                app = "com.apple.Preferences";
                port = 8091;
              };
            };
          })
        ];
      };

      nixosDefaultAutoStartEval = import (pkgs.path + "/nixos/lib/eval-config.nix") {
        inherit system;
        modules = [
          self.nixosModules.onix-ios
          ({ ... }: {
            system.stateVersion = "25.05";
            boot.loader.grub.enable = false;
            fileSystems."/" = {
              device = "none";
              fsType = "tmpfs";
            };
            services.onixIos.enable = true;
          })
        ];
      };

      hmStubModule = { lib, ... }: {
        options = {
          home.packages = lib.mkOption {
            type = lib.types.listOf lib.types.package;
            default = [ ];
          };
          systemd.user.services = lib.mkOption {
            type = lib.types.attrsOf (lib.types.attrsOf lib.types.anything);
            default = { };
          };
          xdg.desktopEntries = lib.mkOption {
            type = lib.types.attrsOf (lib.types.attrsOf lib.types.anything);
            default = { };
          };
        };
      };

      hmEval = lib.evalModules {
        specialArgs = { inherit pkgs; };
        modules = [
          hmStubModule
          self.homeManagerModules.onix-ios
          {
            services.onixIos = {
              enable = true;
              warmDaemon.autoStart = true;
              apps.settings = {
                bundleId = "com.apple.Preferences";
                name = "iPad Settings";
                trimChrome = true;
                kiosk = "close";
                landscape = true;
              };
              webKiosk = {
                enable = true;
                app = "com.apple.Preferences";
                port = 8091;
              };
            };
          }
        ];
      };

      hmDefaultAutoStartEval = lib.evalModules {
        specialArgs = { inherit pkgs; };
        modules = [
          hmStubModule
          self.homeManagerModules.onix-ios
          {
            services.onixIos.enable = true;
          }
        ];
      };

      nixosCfg = nixosEval.config;
      nixosWarm = nixosCfg.systemd.user.services.onix-ios-warm;
      nixosKiosk = nixosCfg.systemd.user.services.onix-ios-web-kiosk;
      nixosFailedAssertions = lib.filter (a: !a.assertion) nixosCfg.assertions;

      desktopPkg = lib.findFirst
        (p: (p.name or "") == "onix-ios-settings" || (p.name or "") == "onix-ios-settings.desktop")
        null
        nixosCfg.environment.systemPackages;

      hmCfg = hmEval.config;
      hmSettingsEntry = hmCfg.xdg.desktopEntries."onix-ios-settings";
      hmWarm = hmCfg.systemd.user.services.onix-ios-warm;
      hmKiosk = hmCfg.systemd.user.services.onix-ios-web-kiosk;

      evalAssertions = [
        {
          ok = nixosFailedAssertions == [ ];
          msg = "NixOS module assertions failed: ${builtins.toJSON (map (a: a.message) nixosFailedAssertions)}";
        }
        {
          ok = nixosWarm.serviceConfig.LimitNOFILE == 65536;
          msg = "Expected NixOS onix-ios-warm LimitNOFILE == 65536";
        }
        {
          ok = nixosWarm.serviceConfig.Type == "oneshot" && nixosWarm.serviceConfig.RemainAfterExit == true;
          msg = "Expected NixOS onix-ios-warm Type=oneshot and RemainAfterExit=true";
        }
        {
          ok = builtins.elem "graphical-session.target" nixosWarm.wantedBy;
          msg = "Expected NixOS onix-ios-warm wantedBy graphical-session.target when autoStart=true";
        }
        {
          ok = nixosDefaultAutoStartEval.config.systemd.user.services.onix-ios-warm.wantedBy == [ ];
          msg = "Expected NixOS onix-ios-warm wantedBy == [] when autoStart=false (default)";
        }
        {
          ok = lib.hasInfix "--device onix-ipad --stop" nixosWarm.serviceConfig.ExecStop;
          msg = "Expected NixOS onix-ios-warm ExecStop to stop onix-ipad";
        }
        {
          ok = nixosKiosk.serviceConfig.LimitNOFILE == 65536;
          msg = "Expected NixOS onix-ios-web-kiosk LimitNOFILE == 65536";
        }
        {
          ok = lib.hasInfix "--serve-kiosk 8091" nixosKiosk.serviceConfig.ExecStart
            && lib.hasInfix "--serve-host 127.0.0.1" nixosKiosk.serviceConfig.ExecStart
            && lib.hasInfix "--app com.apple.Preferences" nixosKiosk.serviceConfig.ExecStart
            && lib.hasInfix "--trim-chrome" nixosKiosk.serviceConfig.ExecStart;
          msg = "Unexpected NixOS onix-ios-web-kiosk ExecStart: ${nixosKiosk.serviceConfig.ExecStart}";
        }
        {
          ok = builtins.elem "d /opt 0755 root root -" nixosCfg.systemd.tmpfiles.rules;
          msg = "Expected /opt systemd.tmpfiles.rules entry";
        }
        {
          ok = lib.hasInfix ''KERNEL=="udmabuf", GROUP="render", MODE="0660", TAG+="uaccess"'' nixosCfg.services.udev.extraRules;
          msg = "Expected /dev/udmabuf udev rule with render group";
        }
        {
          ok = desktopPkg != null;
          msg = "Expected generated onix-ios-settings desktop package in environment.systemPackages";
        }
        {
          ok = builtins.any (p: (p.pname or p.name or "") == "wl-clipboard" || lib.hasPrefix "wl-clipboard" (p.name or "")) nixosCfg.environment.systemPackages;
          msg = "Expected wl-clipboard in NixOS environment.systemPackages";
        }
        {
          ok = hmSettingsEntry.name == "iPad Settings"
            && hmSettingsEntry.settings.StartupWMClass == "com.apple.Preferences"
            && lib.hasInfix "--app com.apple.Preferences" hmSettingsEntry.exec
            && lib.hasInfix "--trim-chrome" hmSettingsEntry.exec
            && lib.hasInfix "--kiosk=close" hmSettingsEntry.exec
            && lib.hasInfix "--landscape" hmSettingsEntry.exec;
          msg = "Unexpected Home Manager xdg.desktopEntries.onix-ios-settings: ${builtins.toJSON hmSettingsEntry}";
        }
        {
          ok = hmWarm.Service.LimitNOFILE == 65536
            && hmWarm.Service.Type == "oneshot"
            && hmWarm.Service.RemainAfterExit == true
            && builtins.elem "graphical-session.target" hmWarm.Install.WantedBy
            && lib.hasInfix "--device onix-ipad --stop" hmWarm.Service.ExecStop;
          msg = "Unexpected Home Manager systemd.user.services.onix-ios-warm";
        }
        {
          ok = !(hmDefaultAutoStartEval.config.systemd.user.services.onix-ios-warm ? Install);
          msg = "Expected Home Manager onix-ios-warm to omit Install when autoStart=false (default)";
        }
        {
          ok = hmKiosk.Service.LimitNOFILE == 65536
            && lib.hasInfix "--serve-kiosk 8091" hmKiosk.Service.ExecStart
            && lib.hasInfix "--serve-host 127.0.0.1" hmKiosk.Service.ExecStart
            && lib.hasInfix "--app com.apple.Preferences" hmKiosk.Service.ExecStart;
          msg = "Unexpected Home Manager systemd.user.services.onix-ios-web-kiosk";
        }
        {
          ok = builtins.any (p: (p.pname or p.name or "") == "wl-clipboard" || lib.hasPrefix "wl-clipboard" (p.name or "")) hmCfg.home.packages;
          msg = "Expected wl-clipboard in Home Manager home.packages";
        }
      ];

      failedEvalAssertions = lib.filter (a: !a.ok) evalAssertions;
    in
    assert lib.assertMsg (failedEvalAssertions == [ ]) (lib.concatMapStringsSep "\n" (a: a.msg) failedEvalAssertions);
    pkgs.runCommand "onix-darwin-onix-ios-module-check"
      {
        nativeBuildInputs = [ pkgs.bash ];
      }
      ''
        set -euo pipefail

        # 1. Verify generated NixOS desktop entry file contents
        desktop_file="${desktopPkg}/share/applications/onix-ios-settings.desktop"
        test -f "$desktop_file"
        grep -Fxq 'Name=iPad Settings' "$desktop_file"
        grep -Fxq 'StartupWMClass=com.apple.Preferences' "$desktop_file"
        grep -Eq '^Exec=.*onix-ios .*--app com\.apple\.Preferences' "$desktop_file"
        grep -Eq '^Exec=.*--trim-chrome' "$desktop_file"
        grep -Eq '^Exec=.*--kiosk=close' "$desktop_file"
        grep -Eq '^Exec=.*--landscape' "$desktop_file"

        # 2. Verify warm start script handles missing runtime gracefully (exits 0 + helpful message)
        tmp="$(mktemp -d)"
        trap 'rm -rf "$tmp"' EXIT
        warm_script="${nixosWarm.serviceConfig.ExecStart}"
        test -x "$warm_script"
        warm_log="$(X86SIM_DATA="$tmp/empty-data" HOME="$tmp/home" "$warm_script" 2>&1)"
        printf '%s\n' "$warm_log" | grep -q "onix-ios"
        printf '%s\n' "$warm_log" | grep -q "no iOS runtime installed"

        # 3. Verify Home Manager warm start script is also executable and safe without runtime
        hm_warm_script="${hmWarm.Service.ExecStart}"
        test -x "$hm_warm_script"
        hm_warm_log="$(X86SIM_DATA="$tmp/empty-data" HOME="$tmp/home" "$hm_warm_script" 2>&1)"
        printf '%s\n' "$hm_warm_log" | grep -q "onix-ios"

        echo "onix-ios-module-check passed (NixOS + Home Manager modules, warm daemon, web kiosk, and .desktop entries verified)" > "$out"
      '';
}
