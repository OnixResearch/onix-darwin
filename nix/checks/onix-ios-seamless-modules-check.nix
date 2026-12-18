# SPDX-License-Identifier: Apache-2.0
# Pure-sandbox evaluation & build checks for seamless Wayland NixOS and Home Manager
# modules (`services.onix-ios.seamlessWayland` / `programs.onix-ios.seamlessWayland`):
#   - Zero-config native Wayland compositor rules (Hyprland, Niri, Sway) matching `dev.onixos.ios.*`
#   - Pre-warmed idle-throttled `onix-iosd.service` (`SIMFB_RING_IDLE_MS=1000`, `ONIX_IOS_SEAMLESS=1`,
#     `Nice=10`, `IOSchedulingClass=best-effort`, `PartOf`, non-blocking `ExecStartPost`, `linuxDirs`)
#   - WirePlumber per-app audio rules (`51-onix-ios-seamless.conf` matching `Onix iOS (*)`)
#   - Declarative `.desktop` entries with `StartupWMClass=dev.onixos.ios.<bundleId>` + `--seamless`
#   - NixOS system session defaults, `xdg.portal` readiness assertions/warnings, and `binfmt_misc` `--seamless`
{ pkgs, self, system, packages }:

let
  inherit (pkgs) lib;
in
lib.optionalAttrs (system == "x86_64-linux") {
  onix-ios-seamless-modules-check =
    let
      hmStubModule = { lib, ... }: {
        options = {
          home.packages = lib.mkOption {
            type = lib.types.listOf lib.types.package;
            default = [ ];
          };
          home.sessionVariables = lib.mkOption {
            type = lib.types.attrsOf lib.types.str;
            default = { };
          };
          systemd.user.services = lib.mkOption {
            type = lib.types.attrsOf (lib.types.attrsOf lib.types.anything);
            default = { };
          };
          xdg.desktopEntries = lib.mkOption {
            type = lib.types.attrsOf (lib.types.attrsOf lib.types.anything);
            default = { };
          };
          xdg.configFile = lib.mkOption {
            type = lib.types.attrsOf (lib.types.attrsOf lib.types.anything);
            default = { };
          };
        };
      };

      # 1. Home Manager evaluation via `programs.onix-ios.seamlessWayland` alias
      hmSeamlessEval = lib.evalModules {
        specialArgs = { inherit pkgs; };
        modules = [
          hmStubModule
          self.homeManagerModules.onix-ios
          {
            programs.onix-ios.seamlessWayland = {
              enable = true;
              compositors = {
                hyprland = {
                  floatApps = [ "com.apple.calculator" ];
                  appWorkspaces = {
                    "com.apple.mobilenotes" = "4";
                  };
                };
                niri.floatApps = [ "com.apple.calculator" ];
                sway.floatApps = [ "com.apple.calculator" ];
              };
            };
            services.onixIos.apps = {
              safari = {
                bundleId = "com.apple.mobilesafari";
                name = "iPad Safari";
                workspace = "2";
              };
              settings = {
                bundleId = "com.apple.Preferences";
                name = "iPad Settings";
              };
            };
          }
        ];
      };

      # 2. Home Manager noborder / custom idle ms variant
      hmNoBorderEval = lib.evalModules {
        specialArgs = { inherit pkgs; };
        modules = [
          hmStubModule
          self.homeManagerModules.onix-ios
          {
            programs.onix-ios.seamlessWayland = {
              enable = true;
              ringIdleMs = 750;
              autoOpenOutbox = true;
              compositors = {
                hyprland.borderSize = 0;
                sway.borderPixels = 0;
              };
            };
          }
        ];
      };

      # 3. NixOS evaluation via `services.onix-ios.seamlessWayland` alias (happy path with portal backend)
      nixosSeamlessEval = import (pkgs.path + "/nixos/lib/eval-config.nix") {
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
            xdg.portal.extraPortals = [ pkgs.xdg-desktop-portal-gtk ];
            services.onix-ios.seamlessWayland = {
              enable = true;
              compositors.hyprland.appWorkspaces = {
                "com.apple.mobilenotes" = "5";
              };
            };
            services.onixIos = {
              binfmt.enable = true;
              apps.safari = {
                bundleId = "com.apple.mobilesafari";
                name = "iPad Safari";
                workspace = "2";
              };
            };
          })
        ];
      };

      # 4. NixOS evaluation with portal disabled + requireEnable = true (assertion & warning verification)
      nixosPortalMissingEval = import (pkgs.path + "/nixos/lib/eval-config.nix") {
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
            xdg.portal.enable = false;
            services.onix-ios.seamlessWayland = {
              enable = true;
              portal.requireEnable = true;
            };
          })
        ];
      };

      # 5. NixOS evaluation with portal enabled but empty extraPortals (recommendation warning verification)
      nixosPortalNoBackendsEval = import (pkgs.path + "/nixos/lib/eval-config.nix") {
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
            services.onix-ios.seamlessWayland.enable = true;
          })
        ];
      };

      hmCfg = hmSeamlessEval.config;
      hmHypr = hmCfg.xdg.configFile."hypr/onix-ios-seamless.conf".text;
      hmNiri = hmCfg.xdg.configFile."niri/onix-ios-seamless.kdl".text;
      hmSway = hmCfg.xdg.configFile."sway/onix-ios-seamless.conf".text;
      hmWp = hmCfg.xdg.configFile."wireplumber/wireplumber.conf.d/51-onix-ios-seamless.conf".text;
      hmDaemon = hmCfg.systemd.user.services.onix-iosd;
      hmSafari = hmCfg.xdg.desktopEntries."onix-ios-safari";
      hmSettings = hmCfg.xdg.desktopEntries."onix-ios-settings";

      hmNoBorderCfg = hmNoBorderEval.config;
      hmNoBorderHypr = hmNoBorderCfg.xdg.configFile."hypr/onix-ios-seamless.conf".text;
      hmNoBorderSway = hmNoBorderCfg.xdg.configFile."sway/onix-ios-seamless.conf".text;
      hmNoBorderDaemon = hmNoBorderCfg.systemd.user.services.onix-iosd;

      nixosCfg = nixosSeamlessEval.config;
      nixosFailedAssertions = lib.filter (a: !a.assertion) nixosCfg.assertions;
      nixosPortalWarnings = lib.filter (w: lib.hasInfix "seamlessWayland" w) nixosCfg.warnings;
      nixosBinfmt = nixosCfg.boot.binfmt.registrations.onix-ios-ipa;
      nixosDaemon = nixosCfg.systemd.user.services.onix-iosd;
      nixosEtcHypr = nixosCfg.environment.etc."onix-ios/hyprland-seamless.conf";
      nixosEtcNiri = nixosCfg.environment.etc."onix-ios/niri-seamless.kdl";
      nixosEtcSway = nixosCfg.environment.etc."onix-ios/sway-seamless.conf";
      nixosEtcWp = nixosCfg.environment.etc."wireplumber/wireplumber.conf.d/51-onix-ios-seamless.conf";

      safariDesktopPkg = lib.findFirst
        (p: (p.name or "") == "onix-ios-safari" || (p.name or "") == "onix-ios-safari.desktop")
        null
        nixosCfg.environment.systemPackages;

      portalMissingFailedAssertions = lib.filter (a: !a.assertion) nixosPortalMissingEval.config.assertions;
      portalMissingWarnings = lib.filter (w: lib.hasInfix "xdg.portal.enable is false" w) nixosPortalMissingEval.config.warnings;
      portalNoBackendsWarnings = lib.filter (w: lib.hasInfix "xdg.portal.extraPortals is empty" w) nixosPortalNoBackendsEval.config.warnings;

      evalAssertions = [
        # Home Manager alias & auto-enable checks
        {
          ok = hmCfg.services.onixIos.enable == true
            && hmCfg.services.onixIos.seamlessWayland.enable == true
            && hmCfg.programs.onix-ios.seamlessWayland.enable == true
            && hmCfg.services.onixIos.daemon.enable == true;
          msg = "Expected programs.onix-ios.seamlessWayland.enable = true to alias cleanly and enable onixIos + daemon by default";
        }
        # Hyprland seamless rules (native tiling, clean 1px border, idleinhibit, focusonactivate, opt-in float & workspaces)
        {
          ok = lib.hasInfix ''windowrulev2 = tile, class:^(dev\.onixos\.ios\..*)$'' hmHypr
            && lib.hasInfix ''windowrulev2 = bordersize 1, class:^(dev\.onixos\.ios\..*)$'' hmHypr
            && lib.hasInfix ''windowrulev2 = idleinhibit fullscreen, class:^(dev\.onixos\.ios\..*)$'' hmHypr
            && lib.hasInfix ''windowrulev2 = focusonactivate on, class:^(dev\.onixos\.ios\..*)$'' hmHypr
            && !(lib.hasInfix ''windowrulev2 = float, class:^(dev\.onixos\.ios\..*)$'' hmHypr)
            && lib.hasInfix ''windowrulev2 = workspace 2, class:^(dev\.onixos\.ios\.com\.apple\.mobilesafari)$'' hmHypr
            && lib.hasInfix ''windowrulev2 = workspace 4, class:^(dev\.onixos\.ios\.com\.apple\.mobilenotes)$'' hmHypr
            && lib.hasInfix ''windowrulev2 = float, class:^(dev\.onixos\.ios\.com\.apple\.calculator)$'' hmHypr;
          msg = "Home Manager Hyprland seamless rules mismatch:\n${hmHypr}";
        }
        {
          ok = lib.hasInfix ''windowrulev2 = noborder, class:^(dev\.onixos\.ios\..*)$'' hmNoBorderHypr
            && lib.hasInfix ''for_window [app_id="^dev\.onixos\.ios\."] border none, inhibit_idle fullscreen'' hmNoBorderSway
            && lib.hasInfix "--ring-idle-ms 750" hmNoBorderDaemon.Service.ExecStart
            && lib.hasInfix "--auto-open-outbox" hmNoBorderDaemon.Service.ExecStart;
          msg = "Expected borderSize=0 -> noborder, borderPixels=0 -> border none, custom ringIdleMs, and --auto-open-outbox";
        }
        # Niri seamless rules
        {
          ok = lib.hasInfix ''match app-id=r#"^dev\.onixos\.ios\."#'' hmNiri
            && lib.hasInfix "clip-to-geometry true" hmNiri
            && lib.hasInfix "draw-border-with-background false" hmNiri
            && lib.hasInfix "default-column-width {" hmNiri
            && lib.hasInfix "proportion 0.5" hmNiri
            && lib.hasInfix ''open-on-workspace "2"'' hmNiri
            && lib.hasInfix ''match app-id=r#"^dev\.onixos\.ios\.com\.apple\.calculator$"#'' hmNiri;
          msg = "Home Manager Niri seamless rules mismatch:\n${hmNiri}";
        }
        # Sway seamless rules
        {
          ok = lib.hasInfix "focus_on_window_activation smart" hmSway
            && lib.hasInfix ''for_window [app_id="^dev\.onixos\.ios\."] border pixel 1, inhibit_idle fullscreen'' hmSway
            && !(lib.hasInfix ''for_window [app_id="^dev\.onixos\.ios\."] floating enable'' hmSway)
            && lib.hasInfix ''for_window [app_id="^dev\.onixos\.ios\.com\.apple\.calculator$"] floating enable'' hmSway
            && lib.hasInfix ''for_window [app_id="^dev\.onixos\.ios\.com\.apple\.mobilesafari$"] move container to workspace 2'' hmSway;
          msg = "Home Manager Sway seamless rules mismatch:\n${hmSway}";
        }
        # WirePlumber seamless audio rules
        {
          ok = lib.hasInfix "stream.rules" hmWp
            && lib.hasInfix ''application.name = "Onix iOS (*)"'' hmWp
            && lib.hasInfix ''media.role = "Multimedia"'' hmWp
            && lib.hasInfix ''node.latency = "256/48000"'' hmWp
            && lib.hasInfix ''pulse.min.quantum = "256/48000"'' hmWp;
          msg = "Home Manager WirePlumber seamless rules mismatch:\n${hmWp}";
        }
        # Home Manager onix-iosd.service seamless tuning
        {
          ok = builtins.elem "graphical-session.target" hmDaemon.Unit.PartOf
            && builtins.elem "graphical-session.target" hmDaemon.Install.WantedBy
            && hmDaemon.Service.Nice == 10
            && hmDaemon.Service.IOSchedulingClass == "best-effort"
            && builtins.elem "SIMFB_RING_IDLE_MS=1000" hmDaemon.Service.Environment
            && builtins.elem "ONIX_IOS_SEAMLESS=1" hmDaemon.Service.Environment
            && builtins.elem "ONIX_IOS_LINUX_DIRS=Downloads,Documents,Pictures" hmDaemon.Service.Environment
            && lib.hasInfix "--ring-idle-ms 1000" hmDaemon.Service.ExecStart
            && lib.hasInfix "--linux-dirs Downloads,Documents,Pictures" hmDaemon.Service.ExecStart
            && lib.hasPrefix "-" hmDaemon.Service.ExecStartPost
            && lib.hasInfix "sync-desktop --seamless" hmDaemon.Service.ExecStartPost
            && lib.hasInfix "&" hmDaemon.Service.ExecStartPost;
          msg = "Unexpected Home Manager seamless onix-iosd.service: ${builtins.toJSON hmDaemon}";
        }
        # Home Manager sessionVariables & declarative .desktop entries
        {
          ok = hmCfg.home.sessionVariables.ONIX_IOS_SEAMLESS == "1"
            && hmCfg.home.sessionVariables.SIMFB_RING_IDLE_MS == "1000"
            && hmSafari.settings.StartupWMClass == "dev.onixos.ios.com.apple.mobilesafari"
            && hmSafari.settings.X-GNOME-UsesNotifications == "true"
            && lib.hasInfix "--seamless" hmSafari.exec
            && hmSettings.settings.StartupWMClass == "dev.onixos.ios.com.apple.Preferences"
            && lib.hasInfix "--seamless" hmSettings.exec;
          msg = "Unexpected Home Manager seamless sessionVariables or desktopEntries";
        }
        # NixOS alias, sessionVariables, portal readiness, daemon, and desktop pkg
        {
          ok = nixosFailedAssertions == [ ]
            && nixosPortalWarnings == [ ]
            && nixosCfg.services.onixIos.seamlessWayland.enable == true
            && nixosCfg.services.onix-ios.seamlessWayland.enable == true
            && nixosCfg.environment.sessionVariables.ONIX_IOS_SEAMLESS == "1"
            && nixosCfg.environment.sessionVariables.SIMFB_RING_IDLE_MS == "1000"
            && nixosCfg.environment.sessionVariables.ONIX_IOS_LINUX_DIRS == "Downloads,Documents,Pictures"
            && nixosCfg.xdg.portal.enable == true
            && nixosCfg.xdg.portal.xdgOpenUsePortal == true;
          msg = "NixOS seamless evaluation failed: assertions=${builtins.toJSON (map (a: a.message) nixosFailedAssertions)} warnings=${builtins.toJSON nixosPortalWarnings}";
        }
        {
          ok = nixosDaemon.environment.ONIX_IOS_SEAMLESS == "1"
            && nixosDaemon.environment.SIMFB_RING_IDLE_MS == "1000"
            && nixosDaemon.serviceConfig.Nice == 10
            && nixosDaemon.serviceConfig.IOSchedulingClass == "best-effort"
            && builtins.elem "graphical-session.target" nixosDaemon.partOf
            && lib.hasInfix "--ring-idle-ms 1000" nixosDaemon.serviceConfig.ExecStart
            && lib.hasInfix "--linux-dirs Downloads,Documents,Pictures" nixosDaemon.serviceConfig.ExecStart
            && lib.hasInfix "sync-desktop --seamless" nixosDaemon.serviceConfig.ExecStartPost;
          msg = "Unexpected NixOS seamless systemd.user.services.onix-iosd";
        }
        {
          ok = safariDesktopPkg != null;
          msg = "Expected NixOS seamless onix-ios-safari desktop package in environment.systemPackages";
        }
        {
          ok = builtins.length portalMissingFailedAssertions == 1
            && lib.hasInfix "xdg.portal.enable = true" (builtins.head portalMissingFailedAssertions).message
            && builtins.length portalMissingWarnings == 1
            && builtins.length portalNoBackendsWarnings == 1;
          msg = "Expected NixOS portal readiness assertion and recommendation warnings to fire cleanly";
        }
      ];

      failedEvalAssertions = lib.filter (a: !a.ok) evalAssertions;
    in
    assert lib.assertMsg (failedEvalAssertions == [ ]) (lib.concatMapStringsSep "\n" (a: a.msg) failedEvalAssertions);
    pkgs.runCommand "onix-darwin-onix-ios-seamless-modules-check"
      {
        nativeBuildInputs = [
          pkgs.bash
          pkgs.coreutils
          pkgs.gnugrep
        ];
      }
      ''
        set -euo pipefail

        # 1. Verify NixOS generated /etc seamless compositor & WirePlumber files on disk
        test -f "${nixosEtcHypr.source}"
        test -f "${nixosEtcNiri.source}"
        test -f "${nixosEtcSway.source}"
        test -f "${nixosEtcWp.source}"

        grep -Fq 'windowrulev2 = tile, class:^(dev\.onixos\.ios\..*)$' "${nixosEtcHypr.source}"
        grep -Fq 'windowrulev2 = bordersize 1, class:^(dev\.onixos\.ios\..*)$' "${nixosEtcHypr.source}"
        grep -Fq 'windowrulev2 = idleinhibit fullscreen, class:^(dev\.onixos\.ios\..*)$' "${nixosEtcHypr.source}"
        grep -Fq 'windowrulev2 = focusonactivate on, class:^(dev\.onixos\.ios\..*)$' "${nixosEtcHypr.source}"
        grep -Fq 'windowrulev2 = workspace 5, class:^(dev\.onixos\.ios\.com\.apple\.mobilenotes)$' "${nixosEtcHypr.source}"

        grep -Fq 'match app-id=r#"^dev\.onixos\.ios\."#' "${nixosEtcNiri.source}"
        grep -Fq 'clip-to-geometry true' "${nixosEtcNiri.source}"
        grep -Fq 'draw-border-with-background false' "${nixosEtcNiri.source}"
        grep -Fq 'proportion 0.5' "${nixosEtcNiri.source}"

        grep -Fq 'focus_on_window_activation smart' "${nixosEtcSway.source}"
        grep -Fq 'for_window [app_id="^dev\.onixos\.ios\."] border pixel 1, inhibit_idle fullscreen' "${nixosEtcSway.source}"

        grep -Fq 'application.name = "Onix iOS (*)"' "${nixosEtcWp.source}"
        grep -Fq 'media.role = "Multimedia"' "${nixosEtcWp.source}"
        grep -Fq 'node.latency = "256/48000"' "${nixosEtcWp.source}"

        # 2. Verify NixOS generated seamless .desktop entry
        safari_desktop="${safariDesktopPkg}/share/applications/onix-ios-safari.desktop"
        test -f "$safari_desktop"
        grep -Fxq 'StartupWMClass=dev.onixos.ios.com.apple.mobilesafari' "$safari_desktop"
        grep -Fxq 'X-GNOME-UsesNotifications=true' "$safari_desktop"
        grep -Eq '^Exec=.*onix-ios .*--seamless' "$safari_desktop"

        # 3. Verify NixOS binfmt_misc .ipa interpreter passes --seamless and seamless env defaults
        test -x "${nixosBinfmt.interpreter}"
        grep -Fq 'export ONIX_IOS_SEAMLESS=1' "${nixosBinfmt.interpreter}"
        grep -Fq 'export SIMFB_RING_IDLE_MS=1000' "${nixosBinfmt.interpreter}"
        grep -Fq 'onix-ios run-ipa --seamless "$@"' "${nixosBinfmt.interpreter}"

        echo "onix-ios-seamless-modules-check passed (NixOS + Home Manager seamless Wayland rules, WirePlumber, onix-iosd, .desktop, portal, and binfmt verified)" > "$out"
      '';
}
