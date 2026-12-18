# SPDX-License-Identifier: Apache-2.0
# Declarative NixOS module for `onix-ios` (x86_64-linux):
#   - Installs `onix-ios`, `onix-x86sim-web-kiosk`, optional `wl-clipboard`, and
#     declarative `.desktop` app launchers with `StartupWMClass = bundleId`.
#   - Configures `/opt` tmpfiles and `/dev/udmabuf` udev access.
#   - Provides a warm background `systemd.user.services.onix-ios-warm` daemon
#     and an optional frameless `systemd.user.services.onix-ios-web-kiosk` service.
{ config, lib, pkgs, ... }:

let
  cfg = config.services.onixIos;
  seamlessCfg = cfg.seamlessWayland;
  isX86_64Linux = pkgs.stdenv.hostPlatform.isx86_64 && pkgs.stdenv.hostPlatform.isLinux;
  onixDarwinLib = import ../lib.nix { inherit lib; };

  seamlessAliasLeafPaths = [
    [ "enable" ]
    [ "ringIdleMs" ]
    [ "linuxDirs" ]
    [ "autoSyncDesktop" ]
    [ "autoOpenOutbox" ]
    [ "portal" "enable" ]
    [ "portal" "requireEnable" ]
    [ "compositors" "hyprland" "enable" ]
    [ "compositors" "hyprland" "borderSize" ]
    [ "compositors" "hyprland" "floatApps" ]
    [ "compositors" "hyprland" "appWorkspaces" ]
    [ "compositors" "niri" "enable" ]
    [ "compositors" "niri" "defaultColumnProportion" ]
    [ "compositors" "niri" "floatApps" ]
    [ "compositors" "niri" "appWorkspaces" ]
    [ "compositors" "sway" "enable" ]
    [ "compositors" "sway" "borderPixels" ]
    [ "compositors" "sway" "floatApps" ]
    [ "compositors" "sway" "appWorkspaces" ]
    [ "wireplumber" "enable" ]
    [ "wireplumber" "mediaRole" ]
    [ "wireplumber" "quantum" ]
    [ "wireplumber" "sampleRate" ]
  ];
  onixPackages =
    if isX86_64Linux then
      import ../packages/default.nix {
        inherit pkgs onixDarwinLib;
        system = pkgs.stdenv.hostPlatform.system;
      }
    else
      { };

  # Freedesktop Desktop Entry Exec= argument quoting (matching onix-ios desktop_quote).
  quoteDesktopArg = arg:
    if builtins.match "[A-Za-z0-9_./:=,@+-]+" arg != null then
      arg
    else
      let
        escaped = lib.replaceStrings
          [ "\\" "\"" "$" "`" "%" ]
          [ "\\\\" "\\\"" "\\$" "\\`" "%%" ]
          arg;
      in
      "\"${escaped}\"";

  # Systemd ExecStart/ExecStop argument quoting.
  quoteSystemdArg = arg:
    if builtins.match "[A-Za-z0-9_./:=,@+-]+" arg != null then
      arg
    else
      let
        escaped = lib.replaceStrings
          [ "\\" "\"" "%" ]
          [ "\\\\" "\\\"" "%%" ]
          arg;
      in
      "\"${escaped}\"";

  appSubmodule = lib.types.submodule {
    options = {
      bundleId = lib.mkOption {
        type = lib.types.str;
        example = "com.apple.Preferences";
        description = "iOS/iPadOS bundle identifier launched by this desktop entry and bound as StartupWMClass.";
      };

      name = lib.mkOption {
        type = lib.types.str;
        example = "iPad Settings";
        description = "Human-readable desktop launcher display name.";
      };

      icon = lib.mkOption {
        type = lib.types.str;
        default = "application-x-executable";
        description = "Freedesktop icon name or absolute path to an icon file.";
      };

      device = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        description = "Explicit simulator device name (null uses the default or warm daemon device unless isolated).";
      };

      profile = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        example = "work";
        description = "Named iPadOS/iOS profile to launch this app in (--profile <name>, maps to device-a64-profile-<name>).";
      };

      borderless = lib.mkOption {
        type = lib.types.bool;
        default = false;
        description = "Launch the app window without compositor window decorations (--borderless).";
      };

      alwaysOnTop = lib.mkOption {
        type = lib.types.bool;
        default = false;
        description = "Keep the app window floating above other windows (--always-on-top, plus pin/sticky compositor rule).";
      };

      fullscreen = lib.mkOption {
        type = lib.types.bool;
        default = false;
        description = "Launch the app window in fullscreen mode (--fullscreen).";
      };

      opacity = lib.mkOption {
        type = lib.types.nullOr lib.types.float;
        default = null;
        example = 0.92;
        description = "Optional window opacity in (0.0, 1.0] passed via --opacity <f> and emitted in compositor rules.";
      };

      preset = lib.mkOption {
        type = lib.types.nullOr (lib.types.enum [ "full" "lean" "minimal" ]);
        default = null;
        description = "Optional x86Sim daemon feature preset override passed via --preset <p>.";
      };

      floating = lib.mkOption {
        type = lib.types.bool;
        default = false;
        description = "Mark this app window as floating in generated Hyprland, Sway, and Niri compositor rules.";
      };

      workspace = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        example = "3";
        description = "Optional target workspace name or number in generated compositor window rules.";
      };

      isolated = lib.mkOption {
        type = lib.types.bool;
        default = false;
        description = "Run this app in its own isolated simulator device slug (app-<sanitized-bundle-id>).";
      };

      trimChrome = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = "Trim iOS/iPadOS status bar and home indicator chrome (--trim-chrome).";
      };

      landscape = lib.mkOption {
        type = lib.types.bool;
        default = false;
        description = "Launch the app window in landscape orientation (--landscape).";
      };

      inputMode = lib.mkOption {
        type = lib.types.enum [ "auto" "pointer" "touch" ];
        default = "auto";
        description = "Input handling mode passed to onix-ios (`auto`, `pointer`, or `touch`).";
      };

      autoOrientation = lib.mkOption {
        type = lib.types.bool;
        default = false;
        description = "Automatically sync iOS orientation when the Linux window crosses portrait/landscape aspect (--auto-orientation).";
      };

      crop = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        example = "0,48,1668,2300";
        description = "Optional explicit source pixel crop rectangle X,Y,W,H (--crop).";
      };

      kiosk = lib.mkOption {
        type = lib.types.nullOr (lib.types.enum [ "close" "refocus" ]);
        default = "close";
        description = "Single-app kiosk behavior when leaving the app (close, refocus, or null to disable).";
      };

      url = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        description = "Optional deep-link URL to open inside the simulator after launching the app (--url).";
      };

      terminateOnExit = lib.mkOption {
        type = lib.types.bool;
        default = false;
        description = "Terminate the iOS app inside the simulator when the Linux window closes (--terminate-on-exit).";
      };

      hideHostCursor = lib.mkOption {
        type = lib.types.nullOr lib.types.bool;
        default = null;
        description = "Whether to hide the Linux host cursor inside the app window (`true` -> `--hide-host-cursor`, `false` -> `--show-host-cursor`, `null` -> mode default).";
      };

      gamepad = lib.mkOption {
        type = lib.types.nullOr lib.types.bool;
        default = null;
        description = "Whether to enable SDL2 gamepad forwarding (`true` -> `--gamepad`, `false` -> `--no-gamepad`, `null` -> default).";
      };

      dynamicResize = lib.mkOption {
        type = lib.types.bool;
        default = false;
        description = "Enable arbitrary dynamic window resizing forwarding (`--dynamic-resize`).";
      };

      categories = lib.mkOption {
        type = lib.types.listOf lib.types.str;
        default = [ "Utility" "X-Mobile" ];
        description = "Freedesktop desktop menu categories (unregistered categories must start with X-).";
      };
    };
  };

  profileSubmodule = lib.types.submodule {
    options = {
      model = lib.mkOption {
        type = lib.types.str;
        default = "iPad Pro 11-inch (M5)";
        description = "Simulator device model used for this named profile.";
      };

      preset = lib.mkOption {
        type = lib.types.enum [ "full" "lean" "minimal" ];
        default = "lean";
        description = "x86Sim daemon feature preset applied to this named profile (`full`, `lean`, or `minimal`).";
      };

      sharedDir = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        description = "Optional Linux host folder exposed inside this profile's Downloads and File Provider Storage.";
      };

      theme = lib.mkOption {
        type = lib.types.enum [ "auto" "dark" "light" ];
        default = "auto";
        description = "Preferred iOS appearance theme for this named profile (`auto`, `dark`, or `light`).";
      };
    };
  };

  escapeRegex = lib.escape [ "." "+" "*" "?" "^" "$" "(" ")" "[" "]" "{" "}" "|" "\\" ];
  escapeKdl = lib.replaceStrings [ "\\" "\"" ] [ "\\\\" "\\\"" ];

  mkHyprlandAppRules = slug: app:
    let
      re = escapeRegex app.bundleId;
      cls = "class:^${re}$";
      lines =
        lib.optional app.floating "windowrulev2 = float, ${cls}"
        ++ lib.optional app.alwaysOnTop "windowrulev2 = pin, ${cls}"
        ++ lib.optional (app.opacity != null) "windowrulev2 = opacity ${builtins.toJSON app.opacity} ${builtins.toJSON app.opacity}, ${cls}"
        ++ lib.optional app.borderless "windowrulev2 = noborder, ${cls}"
        ++ lib.optional app.fullscreen "windowrulev2 = fullscreen, ${cls}"
        ++ lib.optional (app.workspace != null) "windowrulev2 = workspace ${app.workspace}, ${cls}";
    in
    lib.optionals (lines != [ ]) (
      [ "# App: ${slug} (${app.name} - ${app.bundleId})" ] ++ lines
    );

  generatedHyprlandRules =
    let
      appRuleLines = lib.concatLists (lib.mapAttrsToList mkHyprlandAppRules cfg.apps);
      header = [
        "# Generated by onix-ios (Hyprland window rules)"
        "# Default rule for onix-ios iPadOS/iOS apps"
        "windowrulev2 = float, class:^com\\.apple\\..*"
      ];
    in
    lib.concatStringsSep "\n" (header ++ appRuleLines) + "\n";

  mkSwayAppRules = slug: app:
    let
      re = escapeRegex app.bundleId;
      sel = "[app_id=\"^${re}$\"]";
      lines =
        lib.optional app.floating "for_window ${sel} floating enable"
        ++ lib.optional app.alwaysOnTop "for_window ${sel} sticky enable"
        ++ lib.optional (app.opacity != null) "for_window ${sel} opacity ${builtins.toJSON app.opacity}"
        ++ lib.optional app.borderless "for_window ${sel} border none"
        ++ lib.optional app.fullscreen "for_window ${sel} fullscreen enable"
        ++ lib.optional (app.workspace != null) "for_window ${sel} move container to workspace ${app.workspace}";
    in
    lib.optionals (lines != [ ]) (
      [ "# App: ${slug} (${app.name} - ${app.bundleId})" ] ++ lines
    );

  generatedSwayRules =
    let
      appRuleLines = lib.concatLists (lib.mapAttrsToList mkSwayAppRules cfg.apps);
      header = [
        "# Generated by onix-ios (Sway window rules)"
        "# Default rule for onix-ios iPadOS/iOS apps"
        "for_window [app_id=\"^com\\.apple\\..*\"] floating enable"
      ];
    in
    lib.concatStringsSep "\n" (header ++ appRuleLines) + "\n";

  mkNiriAppRules = slug: app:
    let
      appIdRe = escapeKdl "^${escapeRegex app.bundleId}$";
      props =
        lib.optional (app.floating || app.alwaysOnTop) "    open-floating true"
        ++ lib.optional app.alwaysOnTop "    // alwaysOnTop requested (pin/sticky)"
        ++ lib.optional (app.opacity != null) "    opacity ${builtins.toJSON app.opacity}"
        ++ lib.optionals app.borderless [
          "    border {"
          "        off"
          "    }"
        ]
        ++ lib.optional app.fullscreen "    open-fullscreen true"
        ++ lib.optional (app.workspace != null) "    open-on-workspace \"${escapeKdl app.workspace}\"";
    in
    lib.optionals (props != [ ]) (
      [
        "// App: ${slug} (${app.name} - ${app.bundleId})"
        "window-rule {"
        "    match app-id=\"${appIdRe}\""
      ]
      ++ props
      ++ [ "}" ]
    );

  generatedNiriRules =
    let
      appRuleLines = lib.concatLists (lib.mapAttrsToList mkNiriAppRules cfg.apps);
      header = [
        "// Generated by onix-ios (Niri window rules)"
        "// Default rule for onix-ios iPadOS/iOS apps"
        "window-rule {"
        "    match app-id=\"^com\\\\.apple\\\\..*\""
        "    open-floating true"
        "}"
      ];
    in
    lib.concatStringsSep "\n" (header ++ appRuleLines) + "\n";

  appsByBundleId = lib.listToAttrs (
    lib.mapAttrsToList (slug: app: lib.nameValuePair app.bundleId (app // { inherit slug; })) cfg.apps
  );

  seamlessAppIds = extraFloat: extraWorkspaces:
    lib.unique (
      (lib.mapAttrsToList (_: app: app.bundleId) cfg.apps)
      ++ extraFloat
      ++ (builtins.attrNames extraWorkspaces)
    );

  mkSeamlessHyprlandAppRules = bundleId:
    let
      app = appsByBundleId.${bundleId} or null;
      isFloat = (app != null && app.floating) || builtins.elem bundleId seamlessCfg.compositors.hyprland.floatApps;
      ws = seamlessCfg.compositors.hyprland.appWorkspaces.${bundleId} or (if app != null then app.workspace else null);
      isPin = app != null && app.alwaysOnTop;
      opacity = if app != null then app.opacity else null;
      isBorderless = app != null && app.borderless;
      isFullscreen = app != null && app.fullscreen;
      cls = "class:^(dev\\.onixos\\.ios\\.${escapeRegex bundleId})$";
      lines =
        lib.optional isFloat "windowrulev2 = float, ${cls}"
        ++ lib.optional isPin "windowrulev2 = pin, ${cls}"
        ++ lib.optional (opacity != null) "windowrulev2 = opacity ${builtins.toJSON opacity} ${builtins.toJSON opacity}, ${cls}"
        ++ lib.optional isBorderless "windowrulev2 = noborder, ${cls}"
        ++ lib.optional isFullscreen "windowrulev2 = fullscreen, ${cls}"
        ++ lib.optional (ws != null) "windowrulev2 = workspace ${ws}, ${cls}";
      label = if app != null then "${app.slug} (${app.name} - ${bundleId})" else bundleId;
    in
    lib.optionals (lines != [ ]) (
      [ "# App: ${label}" ] ++ lines
    );

  generatedSeamlessHyprlandRules =
    let
      borderRule =
        if seamlessCfg.compositors.hyprland.borderSize == 0 then
          "windowrulev2 = noborder, class:^(dev\\.onixos\\.ios\\..*)$"
        else
          "windowrulev2 = bordersize ${toString seamlessCfg.compositors.hyprland.borderSize}, class:^(dev\\.onixos\\.ios\\..*)$";
      header = [
        "# Generated by onix-ios (Hyprland seamless Wayland window rules)"
        "# Native dynamic tiling for per-app Wayland surfaces (dev.onixos.ios.<bundleId>)."
        "# Source in hyprland.conf: source = /etc/onix-ios/hyprland-seamless.conf"
        "windowrulev2 = tile, class:^(dev\\.onixos\\.ios\\..*)$"
        borderRule
        "windowrulev2 = idleinhibit fullscreen, class:^(dev\\.onixos\\.ios\\..*)$"
        "windowrulev2 = focusonactivate on, class:^(dev\\.onixos\\.ios\\..*)$"
      ];
      appRuleLines = lib.concatLists (
        map mkSeamlessHyprlandAppRules (
          seamlessAppIds seamlessCfg.compositors.hyprland.floatApps seamlessCfg.compositors.hyprland.appWorkspaces
        )
      );
    in
    lib.concatStringsSep "\n" (header ++ appRuleLines) + "\n";

  mkSeamlessNiriAppRules = bundleId:
    let
      app = appsByBundleId.${bundleId} or null;
      isFloat = (app != null && (app.floating || app.alwaysOnTop)) || builtins.elem bundleId seamlessCfg.compositors.niri.floatApps;
      ws = seamlessCfg.compositors.niri.appWorkspaces.${bundleId} or (if app != null then app.workspace else null);
      opacity = if app != null then app.opacity else null;
      isBorderless = app != null && app.borderless;
      isFullscreen = app != null && app.fullscreen;
      props =
        lib.optional isFloat "    open-floating true"
        ++ lib.optional (opacity != null) "    opacity ${builtins.toJSON opacity}"
        ++ lib.optionals isBorderless [
          "    border {"
          "        off"
          "    }"
        ]
        ++ lib.optional isFullscreen "    open-fullscreen true"
        ++ lib.optional (ws != null) "    open-on-workspace \"${escapeKdl ws}\"";
      label = if app != null then "${app.slug} (${app.name} - ${bundleId})" else bundleId;
    in
    lib.optionals (props != [ ]) (
      [
        "// App: ${label}"
        "window-rule {"
        "    match app-id=r#\"^dev\\.onixos\\.ios\\.${escapeRegex bundleId}$\"#"
      ]
      ++ props
      ++ [ "}" ]
    );

  generatedSeamlessNiriRules =
    let
      header = [
        "// Generated by onix-ios (Niri seamless Wayland window rules)"
        "// Include in config.kdl: include \"/etc/onix-ios/niri-seamless.kdl\""
        "window-rule {"
        "    match app-id=r#\"^dev\\.onixos\\.ios\\.\"#"
        "    clip-to-geometry true"
        "    draw-border-with-background false"
        "    default-column-width {"
        "        proportion ${builtins.toJSON seamlessCfg.compositors.niri.defaultColumnProportion}"
        "    }"
        "}"
      ];
      appRuleLines = lib.concatLists (
        map mkSeamlessNiriAppRules (
          seamlessAppIds seamlessCfg.compositors.niri.floatApps seamlessCfg.compositors.niri.appWorkspaces
        )
      );
    in
    lib.concatStringsSep "\n" (header ++ appRuleLines) + "\n";

  mkSeamlessSwayAppRules = bundleId:
    let
      app = appsByBundleId.${bundleId} or null;
      isFloat = (app != null && app.floating) || builtins.elem bundleId seamlessCfg.compositors.sway.floatApps;
      ws = seamlessCfg.compositors.sway.appWorkspaces.${bundleId} or (if app != null then app.workspace else null);
      isPin = app != null && app.alwaysOnTop;
      opacity = if app != null then app.opacity else null;
      isBorderless = app != null && app.borderless;
      isFullscreen = app != null && app.fullscreen;
      sel = "[app_id=\"^dev\\.onixos\\.ios\\.${escapeRegex bundleId}$\"]";
      lines =
        lib.optional isFloat "for_window ${sel} floating enable"
        ++ lib.optional isPin "for_window ${sel} sticky enable"
        ++ lib.optional (opacity != null) "for_window ${sel} opacity ${builtins.toJSON opacity}"
        ++ lib.optional isBorderless "for_window ${sel} border none"
        ++ lib.optional isFullscreen "for_window ${sel} fullscreen enable"
        ++ lib.optional (ws != null) "for_window ${sel} move container to workspace ${ws}";
      label = if app != null then "${app.slug} (${app.name} - ${bundleId})" else bundleId;
    in
    lib.optionals (lines != [ ]) (
      [ "# App: ${label}" ] ++ lines
    );

  generatedSeamlessSwayRules =
    let
      borderDirective =
        if seamlessCfg.compositors.sway.borderPixels == 0 then
          "border none"
        else
          "border pixel ${toString seamlessCfg.compositors.sway.borderPixels}";
      header = [
        "# Generated by onix-ios (Sway seamless Wayland window rules)"
        "# Include in sway config: include /etc/onix-ios/sway-seamless.conf"
        "focus_on_window_activation smart"
        "for_window [app_id=\"^dev\\.onixos\\.ios\\.\"] ${borderDirective}, inhibit_idle fullscreen"
      ];
      appRuleLines = lib.concatLists (
        map mkSeamlessSwayAppRules (
          seamlessAppIds seamlessCfg.compositors.sway.floatApps seamlessCfg.compositors.sway.appWorkspaces
        )
      );
    in
    lib.concatStringsSep "\n" (header ++ appRuleLines) + "\n";

  generatedSeamlessWireplumberConfig =
    let
      quantumStr = "${toString seamlessCfg.wireplumber.quantum}/${toString seamlessCfg.wireplumber.sampleRate}";
    in
    ''
      # Generated by onix-ios (WirePlumber SPA-JSON per-app audio rules for seamless iOS streams)
      stream.rules = [
        {
          matches = [
            {
              application.name = "Onix iOS (*)"
            }
            {
              node.description = "Onix iOS (*)"
            }
            {
              application.id = "dev.onixos.ios.*"
            }
          ]
          actions = {
            update-props = {
              media.role = "${escapeKdl seamlessCfg.wireplumber.mediaRole}"
              node.latency = "${quantumStr}"
              pulse.min.quantum = "${quantumStr}"
              node.pause-on-idle = true
            }
          }
        }
      ]
    '';

  mkAppExec = app:
    let
      effectiveDevice =
        if app.device != null then
          app.device
        else if app.profile != null then
          null
        else if (!app.isolated) && cfg.daemon.enable && cfg.daemon.device != "onix-ipad" then
          cfg.daemon.device
        else if (!app.isolated) && cfg.warmDaemon.enable && cfg.warmDaemon.device != "onix-ipad" then
          cfg.warmDaemon.device
        else
          null;
      args =
        [
          "${cfg.package}/bin/onix-ios"
          "--app"
          app.bundleId
          "--title"
          app.name
        ]
        ++ lib.optional seamlessCfg.enable "--seamless"
        ++ lib.optionals (effectiveDevice != null) [ "--device" effectiveDevice ]
        ++ lib.optionals (app.profile != null) [ "--profile" app.profile ]
        ++ lib.optional app.borderless "--borderless"
        ++ lib.optional app.alwaysOnTop "--always-on-top"
        ++ lib.optional app.fullscreen "--fullscreen"
        ++ lib.optionals (app.opacity != null) [ "--opacity" (builtins.toJSON app.opacity) ]
        ++ lib.optionals (app.preset != null) [ "--preset" app.preset ]
        ++ lib.optional app.isolated "--isolated"
        ++ lib.optional app.trimChrome "--trim-chrome"
        ++ lib.optional app.landscape "--landscape"
        ++ lib.optionals (app.inputMode != "auto") [ "--input-mode" app.inputMode ]
        ++ lib.optional app.autoOrientation "--auto-orientation"
        ++ lib.optionals (app.crop != null) [ "--crop" app.crop ]
        ++ lib.optional (app.kiosk != null) "--kiosk=${app.kiosk}"
        ++ lib.optionals (app.url != null) [ "--url" app.url ]
        ++ lib.optional app.terminateOnExit "--terminate-on-exit"
        ++ lib.optional (app.hideHostCursor == true) "--hide-host-cursor"
        ++ lib.optional (app.hideHostCursor == false) "--show-host-cursor"
        ++ lib.optional (app.gamepad == true) "--gamepad"
        ++ lib.optional (app.gamepad == false) "--no-gamepad"
        ++ lib.optional app.dynamicResize "--dynamic-resize";
    in
    lib.concatMapStringsSep " " quoteDesktopArg args;

  mkDesktopPackage = slug: app:
    pkgs.makeDesktopItem (
      {
        name = "onix-ios-${slug}";
        desktopName = app.name;
        comment = "iOS App (${app.bundleId}) via onix-ios";
        exec = mkAppExec app;
        icon = app.icon;
        terminal = false;
        categories = app.categories;
        startupNotify = true;
        startupWMClass =
          if seamlessCfg.enable then
            "dev.onixos.ios.${app.bundleId}"
          else
            app.bundleId;
      }
      // lib.optionalAttrs seamlessCfg.enable {
        extraConfig = {
          X-GNOME-UsesNotifications = "true";
        };
      }
    );

  x86simBin =
    if (onixPackages.x86sim or null) != null then
      "${onixPackages.x86sim}/bin/x86sim"
    else
      "";

  warmStartScript = pkgs.writeShellScript "onix-ios-warm-start" ''
    set -euo pipefail
    export PATH="${lib.makeBinPath [ pkgs.coreutils ]}:$PATH"

    DATA_ROOT="''${X86SIM_DATA:-''${XDG_DATA_HOME:-$HOME/.local/share}/x86sim}"
    DEVICE=${lib.escapeShellArg cfg.warmDaemon.device}
    MODEL=${lib.escapeShellArg cfg.warmDaemon.model}
    RUNTIME_BUILD=${lib.escapeShellArg cfg.warmDaemon.runtimeBuild}
    PRESET=${lib.escapeShellArg cfg.warmDaemon.preset}
    DEV_SLUG="''${DEVICE#device-a64-}"
    DEV_DIR="$DATA_ROOT/var/device-a64-$DEV_SLUG"

    HAS_RUNTIME=0
    for rt in "$DATA_ROOT"/runtimes/ios-*; do
      if [ -d "$rt" ] && [ -e "$rt/RuntimeRoot" ]; then
        HAS_RUNTIME=1
        break
      fi
    done

    if [ "$HAS_RUNTIME" -eq 0 ]; then
      echo "onix-ios-warm: no iOS runtime installed under $DATA_ROOT/runtimes yet; run '${cfg.package}/bin/onix-ios --runtime $RUNTIME_BUILD' once to fetch the public runtime, then restart onix-ios-warm." >&2
      exit 0
    fi

    HARD_NOFILE="$(ulimit -Hn 2>/dev/null || echo 65536)"
    if [ "$HARD_NOFILE" = "unlimited" ] || [ "$HARD_NOFILE" -ge 65536 ] 2>/dev/null; then
      ulimit -Sn 65536 2>/dev/null || true
    elif [ -n "$HARD_NOFILE" ]; then
      ulimit -Sn "$HARD_NOFILE" 2>/dev/null || true
    fi

    X86SIM_BIN=${lib.escapeShellArg x86simBin}
    if [ -z "$X86SIM_BIN" ] || [ ! -x "$X86SIM_BIN" ]; then
      X86SIM_BIN="$(command -v x86sim 2>/dev/null || true)"
    fi
    if [ -z "$X86SIM_BIN" ] || [ ! -x "$X86SIM_BIN" ]; then
      echo "onix-ios-warm: x86sim binary not found; cannot start warm device '$DEV_SLUG'." >&2
      exit 1
    fi

    if [ ! -d "$DEV_DIR" ]; then
      echo "onix-ios-warm: creating device '$DEV_SLUG' ($MODEL)..." >&2
      "$X86SIM_BIN" x86sim device create --model "$MODEL" "$DEV_SLUG" >&2
    fi

    if [ -d "$DEV_DIR" ]; then
      case "$PRESET" in
        full)
          PRESET_JSON='{"features":{}}'
          ;;
        lean)
          PRESET_JSON='{"features":{"wallpaper":false,"spotlight":false,"siri":false,"widgets":false}}'
          ;;
        minimal)
          PRESET_JSON='{"features":{"wallpaper":false,"spotlight":false,"siri":false,"widgets":false,"maps":false,"photos":false,"files":false,"location":false}}'
          ;;
        *)
          PRESET_JSON=""
          ;;
      esac
      if [ -n "$PRESET_JSON" ]; then
        printf '%s\n' "$PRESET_JSON" > "$DEV_DIR/features.json.tmp.$$"
        mv -f "$DEV_DIR/features.json.tmp.$$" "$DEV_DIR/features.json"
      fi
    fi

    if ! "$X86SIM_BIN" x86sim --phone "$DEV_SLUG" ps >/dev/null 2>&1; then
      echo "onix-ios-warm: starting warm device '$DEV_SLUG' (model: $MODEL, preset: $PRESET)..." >&2
      "$X86SIM_BIN" x86sim start "$DEV_SLUG" >&2
    else
      echo "onix-ios-warm: device '$DEV_SLUG' is already running." >&2
    fi
  '';

  mkDaemonExec =
    let
      args =
        [
          "${cfg.daemon.package}/bin/onix-iosd"
          "serve"
          "--device"
          cfg.daemon.device
          "--model"
          cfg.daemon.model
          "--preset"
          cfg.daemon.preset
          "--pool-size"
          (toString cfg.daemon.poolSize)
        ]
        ++ lib.optionals (cfg.daemon.sharedDir != null && cfg.daemon.sharedDir != "") [
          "--shared-dir"
          cfg.daemon.sharedDir
        ]
        ++ lib.optionals seamlessCfg.enable [
          "--ring-idle-ms"
          (toString seamlessCfg.ringIdleMs)
        ]
        ++ lib.optionals (seamlessCfg.enable && seamlessCfg.linuxDirs != [ ]) [
          "--linux-dirs"
          (lib.concatStringsSep "," seamlessCfg.linuxDirs)
        ]
        ++ lib.optional (seamlessCfg.enable && seamlessCfg.autoOpenOutbox) "--auto-open-outbox"
        ++ [ (if cfg.daemon.themeSync then "--theme-sync" else "--no-theme-sync") ]
        ++ [ (if cfg.daemon.clipboardSync then "--clipboard-sync" else "--no-clipboard-sync") ]
        ++ [ (if cfg.daemon.notifications then "--notifications" else "--no-notifications") ]
        ++ [ (if cfg.daemon.outboxWatch then "--outbox-watch" else "--no-outbox-watch") ];
    in
    lib.concatMapStringsSep " " quoteSystemdArg args;

  binfmtIpaInterpreter = pkgs.writeShellScript "onix-ios-ipa-binfmt" (
    if seamlessCfg.enable then ''
      export ONIX_IOS_SEAMLESS=1
      export SIMFB_RING_IDLE_MS=${lib.escapeShellArg (toString seamlessCfg.ringIdleMs)}
      exec ${cfg.package}/bin/onix-ios run-ipa --seamless "$@"
    '' else ''
      exec ${cfg.package}/bin/onix-ios run-ipa "$@"
    ''
  );

  mprisDevice =
    if cfg.daemon.enable then
      cfg.daemon.device
    else
      cfg.warmDaemon.device;

  mprisStartScript = pkgs.writeShellScript "onix-ios-mpris-start" ''
    set -euo pipefail
    DATA_ROOT="''${X86SIM_DATA:-''${XDG_DATA_HOME:-$HOME/.local/share}/x86sim}"
    DEVICE=${lib.escapeShellArg mprisDevice}
    DEV_SLUG="''${DEVICE#device-a64-}"
    HID_SOCK="$DATA_ROOT/var/device-a64-$DEV_SLUG/data/simhid.sock"
    HW_BRIDGE_BIN=${lib.escapeShellArg (if cfg.hardware.package != null then "${cfg.hardware.package}/bin/onix-ios-hw-bridge" else "")}
    if [ -z "$HW_BRIDGE_BIN" ] || [ ! -x "$HW_BRIDGE_BIN" ]; then
      HW_BRIDGE_BIN="$(command -v onix-ios-hw-bridge 2>/dev/null || true)"
    fi
    if [ -z "$HW_BRIDGE_BIN" ] || [ ! -x "$HW_BRIDGE_BIN" ]; then
      echo "onix-ios-mpris: onix-ios-hw-bridge binary not found." >&2
      exit 1
    fi
    exec "$HW_BRIDGE_BIN" mpris --hid-sock "$HID_SOCK" --app-name "iPad"
  '';

  mkWebKioskExec =
    let
      args =
        [
          "${cfg.package}/bin/onix-ios"
          "--serve-kiosk"
          (toString cfg.webKiosk.port)
          "--serve-host"
          cfg.webKiosk.host
        ]
        ++ lib.optionals (cfg.warmDaemon.enable && cfg.warmDaemon.device != "onix-ipad") [
          "--device"
          cfg.warmDaemon.device
        ]
        ++ lib.optionals (cfg.webKiosk.app != null) [ "--app" cfg.webKiosk.app ]
        ++ lib.optional cfg.webKiosk.trimChrome "--trim-chrome"
        ++ lib.optional cfg.webKiosk.landscape "--landscape";
    in
    lib.concatMapStringsSep " " quoteSystemdArg args;
in
{
  imports = map
    (leaf:
      lib.mkAliasOptionModule
        ([ "services" "onix-ios" "seamlessWayland" ] ++ leaf)
        ([ "services" "onixIos" "seamlessWayland" ] ++ leaf)
    )
    seamlessAliasLeafPaths;

  options.services.onixIos = {
    enable = lib.mkEnableOption "onix-ios declarative iPadOS/iOS desktop integration, warm simulator daemon, and app launchers";

    package = lib.mkOption {
      type = lib.types.nullOr lib.types.package;
      default = onixPackages.onix-ios or null;
      defaultText = lib.literalExpression "onix-darwin.packages.x86_64-linux.onix-ios";
      description = "onix-ios launcher package to install on x86_64-linux hosts.";
    };

    webKioskPackage = lib.mkOption {
      type = lib.types.nullOr lib.types.package;
      default = onixPackages.onix-x86sim-web-kiosk or null;
      defaultText = lib.literalExpression "onix-darwin.packages.x86_64-linux.onix-x86sim-web-kiosk";
      description = "Apache-2.0 onix-x86sim-web-kiosk package to install on x86_64-linux hosts.";
    };

    enableClipboard = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = "Install wl-clipboard for bidirectional Wayland <-> iOS clipboard sync.";
    };

    udmabufGroup = lib.mkOption {
      type = lib.types.enum [ "render" "video" ];
      default = "render";
      description = "Linux group granted rw (0660) access to /dev/udmabuf for zero-copy simulator framebuffers.";
    };

    warmDaemon = {
      enable = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = "Define the systemd user service `onix-ios-warm` to keep a warm background simulator device ready.";
      };

      device = lib.mkOption {
        type = lib.types.str;
        default = "onix-ipad";
        description = "Simulator device name managed by the warm daemon.";
      };

      model = lib.mkOption {
        type = lib.types.str;
        default = "iPad Pro 11-inch (M5)";
        description = "Simulator device model used when creating the warm device.";
      };

      runtimeBuild = lib.mkOption {
        type = lib.types.str;
        default = "24B8117";
        description = "Default public iOS simulator runtime build referenced when no runtime is installed yet.";
      };

      preset = lib.mkOption {
        type = lib.types.enum [ "full" "lean" "minimal" ];
        default = "lean";
        description = "x86Sim daemon feature preset applied to the warm device (`full`, `lean`, or `minimal`).";
      };

      autoStart = lib.mkOption {
        type = lib.types.bool;
        default = false;
        description = "Whether to attach `onix-ios-warm` to `graphical-session.target` automatically at login.";
      };
    };

    daemon = {
      enable = lib.mkOption {
        type = lib.types.bool;
        default = false;
        description = "Define the systemd user service `onix-iosd` for the native Linux desktop session daemon.";
      };

      autoStart = lib.mkOption {
        type = lib.types.bool;
        default = false;
        description = "Whether to attach `onix-iosd` to `graphical-session.target` automatically at login.";
      };

      package = lib.mkOption {
        type = lib.types.nullOr lib.types.package;
        default = onixPackages.onix-iosd or null;
        defaultText = lib.literalExpression "onix-darwin.packages.x86_64-linux.onix-iosd";
        description = "onix-iosd desktop session daemon package to install and run.";
      };

      device = lib.mkOption {
        type = lib.types.str;
        default = "onix-ipad";
        description = "Primary warm simulator device name managed by `onix-iosd`.";
      };

      model = lib.mkOption {
        type = lib.types.str;
        default = "iPad Pro 11-inch (M5)";
        description = "Simulator device model used by `onix-iosd`.";
      };

      preset = lib.mkOption {
        type = lib.types.enum [ "full" "lean" "minimal" ];
        default = "lean";
        description = "x86Sim daemon feature preset applied to the primary device (`full`, `lean`, or `minimal`).";
      };

      sharedDir = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = "~/iPad-Files";
        description = "Linux host folder exposed inside iPadOS Downloads and File Provider Storage.";
      };

      themeSync = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = "Sync desktop portal dark/light color-scheme to iOS appearance automatically.";
      };

      clipboardSync = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = "Enable rich SHA-256-deduped Wayland <-> iOS clipboard sync inside `onix-iosd`.";
      };

      notifications = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = "Enable native Linux desktop notifications bridge inside `onix-iosd`.";
      };

      outboxWatch = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = "Monitor the shared folder and iPadOS Downloads for newly exported files and dispatch actionable desktop notifications.";
      };

      poolSize = lib.mkOption {
        type = lib.types.ints.unsigned;
        default = 0;
        description = "Number of pre-warmed CoW reflink isolated simulator slots maintained by `onix-iosd`.";
      };
    };

    binfmt = {
      enable = lib.mkOption {
        type = lib.types.bool;
        default = false;
        description = "Register `boot.binfmt.registrations.onix-ios-ipa` so `.ipa` files can be directly executed on NixOS via `onix-ios run-ipa`.";
      };
    };

    hardware = {
      package = lib.mkOption {
        type = lib.types.nullOr lib.types.package;
        default = onixPackages.onix-ios-hw-bridge or null;
        defaultText = lib.literalExpression "onix-darwin.packages.x86_64-linux.onix-ios-hw-bridge";
        description = "Optional `onix-ios-hw-bridge` package providing evdev gamepad, MPRIS2 media keys, and PipeWire tagging helpers.";
      };

      gamepad = {
        enable = lib.mkOption {
          type = lib.types.bool;
          default = false;
          description = "Enable native Linux evdev gamepad bridge integration (`onix-ios-hw-bridge`).";
        };
      };

      mpris = {
        enable = lib.mkOption {
          type = lib.types.bool;
          default = false;
          description = "Define the `systemd.user.services.onix-ios-mpris` service bridging MPRIS2 media keys to iPadOS.";
        };
      };

      pipewireTagging = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = "Enable PipeWire/PulseAudio per-app audio stream tagging helpers.";
      };
    };

    profiles = lib.mkOption {
      type = lib.types.attrsOf profileSubmodule;
      default = { };
      example = lib.literalExpression ''
        {
          work = {
            model = "iPad Pro 11-inch (M5)";
            preset = "lean";
            sharedDir = "~/Work-iPad-Files";
            theme = "dark";
          };
        }
      '';
      description = "Declarative named iPadOS/iOS simulator profiles (mapped to `device-a64-profile-<name>`).";
    };

    compositorRules = {
      enable = lib.mkOption {
        type = lib.types.bool;
        default = cfg.enable;
        defaultText = lib.literalExpression "config.services.onixIos.enable";
        description = "Generate Hyprland, Sway, and Niri compositor window rules under /etc/onix-ios/.";
      };

      hyprland.enable = lib.mkOption {
        type = lib.types.bool;
        default = false;
        description = "Mark Hyprland compositor rules as actively enabled for this host.";
      };

      sway.enable = lib.mkOption {
        type = lib.types.bool;
        default = false;
        description = "Mark Sway compositor rules as actively enabled for this host.";
      };

      niri.enable = lib.mkOption {
        type = lib.types.bool;
        default = false;
        description = "Mark Niri compositor rules as actively enabled for this host.";
      };
    };

    generatedCompositorRules = lib.mkOption {
      type = lib.types.attrsOf lib.types.str;
      readOnly = true;
      default = {
        hyprland = generatedHyprlandRules;
        sway = generatedSwayRules;
        niri = generatedNiriRules;
      };
      description = "Read-only generated window rules for Hyprland, Sway, and Niri.";
    };

    seamlessWayland = {
      enable = lib.mkEnableOption "seamless Wayland UX integration (ONIX_IOS_SEAMLESS=1 & SIMFB_RING_IDLE_MS system defaults, xdg.portal readiness, seamless binfmt .ipa launcher, compositor/WirePlumber rules, and idle-throttled onix-iosd)";

      ringIdleMs = lib.mkOption {
        type = lib.types.ints.unsigned;
        default = 1000;
        description = "Idle throttle interval in milliseconds (`SIMFB_RING_IDLE_MS`) before background simulator framebuffers drop ring pages (~0% idle CPU/GPU).";
      };

      linuxDirs = lib.mkOption {
        type = lib.types.listOf lib.types.str;
        default = [ "Downloads" "Documents" "Pictures" ];
        description = "Standard Linux home directories bridged non-destructively into iPadOS File Provider Storage via `onix-iosd --linux-dirs`.";
      };

      autoSyncDesktop = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = "Run a non-blocking `onix-ios sync-desktop --seamless` in `onix-iosd.service` `ExecStartPost` to keep desktop launchers and extracted icons fresh.";
      };

      autoOpenOutbox = lib.mkOption {
        type = lib.types.bool;
        default = false;
        description = "Automatically hand off iOS Share Sheet outbox files to Linux desktop apps via `onix-iosd --auto-open-outbox`.";
      };

      portal = {
        enable = lib.mkOption {
          type = lib.types.bool;
          default = true;
          description = "Enable `xdg.portal` by default (`mkDefault`) and emit readiness checks/recommendations for portal color-scheme/contrast sync and Share Sheet file handoff.";
        };

        requireEnable = lib.mkOption {
          type = lib.types.bool;
          default = false;
          description = "Promote a disabled `xdg.portal.enable` from a NixOS warning into a hard evaluation assertion when `seamlessWayland.enable` is true.";
        };
      };

      compositors = {
        hyprland = {
          enable = lib.mkOption {
            type = lib.types.bool;
            default = true;
            description = "Generate `/etc/onix-ios/hyprland-seamless.conf` with native tiling Hyprland `windowrulev2` rules for `dev.onixos.ios.*`.";
          };

          borderSize = lib.mkOption {
            type = lib.types.ints.unsigned;
            default = 1;
            description = "Clean border size in pixels for tiled `dev.onixos.ios.*` windows in Hyprland (0 emits `noborder`).";
          };

          floatApps = lib.mkOption {
            type = lib.types.listOf lib.types.str;
            default = [ ];
            example = [ "com.apple.calculator" ];
            description = "Optional list of iOS bundle IDs that explicitly opt into floating mode in Hyprland seamless rules.";
          };

          appWorkspaces = lib.mkOption {
            type = lib.types.attrsOf lib.types.str;
            default = { };
            example = { "com.apple.mobilesafari" = "2"; };
            description = "Optional map of iOS bundle IDs to target Hyprland workspace names or numbers.";
          };
        };

        niri = {
          enable = lib.mkOption {
            type = lib.types.bool;
            default = true;
            description = "Generate `/etc/onix-ios/niri-seamless.kdl` with native Niri `window-rule` blocks for `dev.onixos.ios.*`.";
          };

          defaultColumnProportion = lib.mkOption {
            type = lib.types.float;
            default = 0.5;
            description = "Default Niri column width proportion for `dev.onixos.ios.*` windows.";
          };

          floatApps = lib.mkOption {
            type = lib.types.listOf lib.types.str;
            default = [ ];
            description = "Optional list of iOS bundle IDs that explicitly opt into `open-floating true` in Niri seamless rules.";
          };

          appWorkspaces = lib.mkOption {
            type = lib.types.attrsOf lib.types.str;
            default = { };
            description = "Optional map of iOS bundle IDs to target Niri workspace names.";
          };
        };

        sway = {
          enable = lib.mkOption {
            type = lib.types.bool;
            default = true;
            description = "Generate `/etc/onix-ios/sway-seamless.conf` with native Sway `for_window` rules for `dev.onixos.ios.*`.";
          };

          borderPixels = lib.mkOption {
            type = lib.types.ints.unsigned;
            default = 1;
            description = "Border pixel width emitted in Sway `for_window` seamless rules (0 emits `border none`).";
          };

          floatApps = lib.mkOption {
            type = lib.types.listOf lib.types.str;
            default = [ ];
            description = "Optional list of iOS bundle IDs that explicitly opt into `floating enable` in Sway seamless rules.";
          };

          appWorkspaces = lib.mkOption {
            type = lib.types.attrsOf lib.types.str;
            default = { };
            description = "Optional map of iOS bundle IDs to target Sway workspace names or numbers.";
          };
        };
      };

      wireplumber = {
        enable = lib.mkOption {
          type = lib.types.bool;
          default = true;
          description = "Generate `/etc/wireplumber/wireplumber.conf.d/51-onix-ios-seamless.conf` with per-app PipeWire audio rules for `Onix iOS (*)` streams.";
        };

        mediaRole = lib.mkOption {
          type = lib.types.str;
          default = "Multimedia";
          description = "PipeWire `media.role` assigned to matched `Onix iOS (*)` audio streams.";
        };

        quantum = lib.mkOption {
          type = lib.types.ints.positive;
          default = 256;
          description = "Low-latency PipeWire `node.latency` quantum (samples at `sampleRate`) for `Onix iOS (*)` streams.";
        };

        sampleRate = lib.mkOption {
          type = lib.types.ints.positive;
          default = 48000;
          description = "PipeWire sample rate denominator paired with `quantum` in `node.latency`.";
        };
      };
    };

    generatedSeamlessRules = lib.mkOption {
      type = lib.types.attrsOf lib.types.str;
      readOnly = true;
      default = {
        hyprland = generatedSeamlessHyprlandRules;
        niri = generatedSeamlessNiriRules;
        sway = generatedSeamlessSwayRules;
        wireplumber = generatedSeamlessWireplumberConfig;
      };
      description = "Read-only generated seamless Wayland compositor and WirePlumber rule files for `dev.onixos.ios.*`.";
    };

    apps = lib.mkOption {
      type = lib.types.attrsOf appSubmodule;
      default = { };
      example = lib.literalExpression ''
        {
          settings = {
            bundleId = "com.apple.Preferences";
            name = "iPad Settings";
            trimChrome = true;
            kiosk = "close";
            landscape = true;
          };
        }
      '';
      description = "Declarative iOS/iPadOS desktop launchers installed into `environment.systemPackages`.";
    };

    webKiosk = {
      enable = lib.mkOption {
        type = lib.types.bool;
        default = false;
        description = "Enable the `onix-ios-web-kiosk` systemd user service streaming a frameless single-app UI.";
      };

      app = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        example = "com.apple.Preferences";
        description = "Optional iOS bundle identifier to launch in the web kiosk stream.";
      };

      host = lib.mkOption {
        type = lib.types.str;
        default = "127.0.0.1";
        description = "Listen address passed to `--serve-host`.";
      };

      port = lib.mkOption {
        type = lib.types.port;
        default = 8085;
        description = "TCP listen port passed to `--serve-kiosk`.";
      };

      trimChrome = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = "Pass `--trim-chrome` to the web kiosk streamer.";
      };

      landscape = lib.mkOption {
        type = lib.types.bool;
        default = false;
        description = "Pass `--landscape` to the web kiosk streamer.";
      };
    };
  };

  config = lib.mkMerge [
    (lib.mkIf (seamlessCfg.enable && isX86_64Linux) {
      services.onixIos.enable = lib.mkDefault true;
      services.onixIos.daemon.enable = lib.mkDefault true;
      services.onixIos.daemon.autoStart = lib.mkDefault true;
    })
    (lib.mkIf (cfg.enable && isX86_64Linux) {
      assertions = [
        {
          assertion = cfg.package != null;
          message = "services.onixIos.package must be non-null when services.onixIos.enable is true on x86_64-linux.";
        }
        {
          assertion = (!cfg.daemon.enable) || (cfg.daemon.package != null);
          message = "services.onixIos.daemon.package must be non-null when services.onixIos.daemon.enable is true on x86_64-linux.";
        }
        {
          assertion = (!seamlessCfg.enable) || (!seamlessCfg.portal.requireEnable) || config.xdg.portal.enable;
          message = "services.onix-ios.seamlessWayland requires xdg.portal.enable = true for portal color-scheme/contrast sync and Share Sheet file handoff.";
        }
      ]
      ++ lib.mapAttrsToList
        (slug: app: {
          assertion = app.opacity == null || (app.opacity > 0.0 && app.opacity <= 1.0);
          message = "services.onixIos.apps.${slug}.opacity must be in (0.0, 1.0].";
        })
        cfg.apps;

      warnings =
        lib.optionals (seamlessCfg.enable && seamlessCfg.portal.enable && !config.xdg.portal.enable) [
          "services.onix-ios.seamlessWayland is enabled, but xdg.portal.enable is false; enable xdg.portal (e.g. xdg-desktop-portal-gtk plus xdg-desktop-portal-hyprland or xdg-desktop-portal-wlr) for seamless dark/light theme sync and file handoff."
        ]
        ++ lib.optionals (seamlessCfg.enable && seamlessCfg.portal.enable && config.xdg.portal.enable && config.xdg.portal.extraPortals == [ ] && !(config.xdg.portal.wlr.enable or false)) [
          "services.onix-ios.seamlessWayland: xdg.portal.enable is true, but xdg.portal.extraPortals is empty; recommended backends include pkgs.xdg-desktop-portal-gtk plus your compositor portal (e.g. xdg-desktop-portal-hyprland or xdg-desktop-portal-wlr)."
        ];

      xdg.portal = lib.mkIf (seamlessCfg.enable && seamlessCfg.portal.enable) {
        enable = lib.mkDefault true;
        xdgOpenUsePortal = lib.mkDefault true;
      };

      environment.sessionVariables = lib.mkIf seamlessCfg.enable (
        {
          ONIX_IOS_SEAMLESS = "1";
          SIMFB_RING_IDLE_MS = toString seamlessCfg.ringIdleMs;
        }
        // lib.optionalAttrs (seamlessCfg.linuxDirs != [ ]) {
          ONIX_IOS_LINUX_DIRS = lib.concatStringsSep "," seamlessCfg.linuxDirs;
        }
      );

      environment.etc =
        lib.optionalAttrs cfg.compositorRules.enable {
          "onix-ios/hyprland-rules.conf".text = generatedHyprlandRules;
          "onix-ios/sway-rules.conf".text = generatedSwayRules;
          "onix-ios/niri-rules.kdl".text = generatedNiriRules;
        }
        // lib.optionalAttrs (seamlessCfg.enable && seamlessCfg.compositors.hyprland.enable) {
          "onix-ios/hyprland-seamless.conf".text = generatedSeamlessHyprlandRules;
        }
        // lib.optionalAttrs (seamlessCfg.enable && seamlessCfg.compositors.niri.enable) {
          "onix-ios/niri-seamless.kdl".text = generatedSeamlessNiriRules;
        }
        // lib.optionalAttrs (seamlessCfg.enable && seamlessCfg.compositors.sway.enable) {
          "onix-ios/sway-seamless.conf".text = generatedSeamlessSwayRules;
        }
        // lib.optionalAttrs (seamlessCfg.enable && seamlessCfg.wireplumber.enable) {
          "wireplumber/wireplumber.conf.d/51-onix-ios-seamless.conf".text = generatedSeamlessWireplumberConfig;
        };

      # x86Sim system-mode Darling prefix lives under /opt/x86sim; ensure /opt exists on NixOS.
      systemd.tmpfiles.rules = [
        "d /opt 0755 root root -"
      ];

      # Allow render/video group (and active local sessions via uaccess) to allocate udmabuf fds.
      services.udev.extraRules = ''
        KERNEL=="udmabuf", GROUP="${cfg.udmabufGroup}", MODE="0660", TAG+="uaccess"
      '';

      boot.binfmt.registrations = lib.mkIf (cfg.binfmt.enable && cfg.package != null) {
        onix-ios-ipa = {
          recognitionType = "extension";
          magicOrExtension = "ipa";
          interpreter = "${binfmtIpaInterpreter}";
        };
      };

      environment.systemPackages =
        lib.filter (p: p != null) (
          [
            cfg.package
            cfg.webKioskPackage
          ]
          ++ lib.optional cfg.daemon.enable cfg.daemon.package
          ++ lib.optional (cfg.hardware.gamepad.enable || cfg.hardware.mpris.enable || cfg.hardware.pipewireTagging) cfg.hardware.package
        )
        ++ lib.optional cfg.enableClipboard pkgs.wl-clipboard
        ++ lib.optionals (cfg.package != null) (lib.mapAttrsToList mkDesktopPackage cfg.apps);

      systemd.user.services =
        lib.optionalAttrs (cfg.package != null && cfg.warmDaemon.enable) {
          onix-ios-warm = {
            description = "Warm background onix-ios iPadOS/iOS simulator (${cfg.warmDaemon.device})";
            after = [ "graphical-session.target" ];
            partOf = [ "graphical-session.target" ];
            wantedBy = lib.optional cfg.warmDaemon.autoStart "graphical-session.target";
            serviceConfig = {
              Type = "oneshot";
              RemainAfterExit = true;
              LimitNOFILE = 65536;
              ExecStart = "${warmStartScript}";
              ExecStop = "${cfg.package}/bin/onix-ios --device ${quoteSystemdArg cfg.warmDaemon.device} --stop";
            };
          };
        }
        // lib.optionalAttrs (cfg.daemon.enable && cfg.daemon.package != null) {
          onix-iosd = {
            description = "onix-ios native Linux desktop session daemon (${cfg.daemon.device})";
            after = [ "graphical-session.target" ];
            partOf = [ "graphical-session.target" ];
            wantedBy = lib.optional cfg.daemon.autoStart "graphical-session.target";
            environment = lib.mkIf seamlessCfg.enable (
              {
                ONIX_IOS_SEAMLESS = "1";
                SIMFB_RING_IDLE_MS = toString seamlessCfg.ringIdleMs;
              }
              // lib.optionalAttrs (seamlessCfg.linuxDirs != [ ]) {
                ONIX_IOS_LINUX_DIRS = lib.concatStringsSep "," seamlessCfg.linuxDirs;
              }
            );
            serviceConfig = {
              Type = "simple";
              ExecStart = mkDaemonExec;
              ExecStop = "${cfg.daemon.package}/bin/onix-iosd client shutdown";
              Restart = "on-failure";
              RestartSec = 5;
              LimitNOFILE = 65536;
            }
            // lib.optionalAttrs seamlessCfg.enable (
              {
                Nice = 10;
                IOSchedulingClass = "best-effort";
              }
              // lib.optionalAttrs (seamlessCfg.autoSyncDesktop && cfg.package != null) {
                ExecStartPost = "-${pkgs.bash}/bin/bash -c '${cfg.package}/bin/onix-ios sync-desktop --seamless >/dev/null 2>&1 &'";
              }
            );
          };
        }
        // lib.optionalAttrs cfg.hardware.mpris.enable {
          onix-ios-mpris = {
            description = "onix-ios MPRIS2 media key bridge (${mprisDevice})";
            after = [ "graphical-session.target" ] ++ lib.optional cfg.daemon.enable "onix-iosd.service";
            partOf = [ "graphical-session.target" ];
            wantedBy = [ "graphical-session.target" ];
            serviceConfig = {
              Type = "simple";
              ExecStart = "${mprisStartScript}";
              Restart = "on-failure";
              RestartSec = 5;
            };
          };
        }
        // lib.optionalAttrs (cfg.package != null && cfg.webKiosk.enable) {
          onix-ios-web-kiosk = {
            description = "Frameless onix-ios web kiosk streamer (${cfg.webKiosk.host}:${toString cfg.webKiosk.port})";
            after = [ "graphical-session.target" ] ++ lib.optional cfg.warmDaemon.enable "onix-ios-warm.service";
            wants = lib.optional cfg.warmDaemon.enable "onix-ios-warm.service";
            wantedBy = [ "graphical-session.target" ];
            serviceConfig = {
              Type = "simple";
              ExecStart = mkWebKioskExec;
              Restart = "on-failure";
              RestartSec = 5;
              LimitNOFILE = 65536;
            };
          };
        };
    })
  ];
}
