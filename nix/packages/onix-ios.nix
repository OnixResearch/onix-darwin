# SPDX-License-Identifier: GPL-3.0-or-later OR Apache-2.0
# Thin Nix derivation packaging the modular Rust `crates/onix-ios` launcher.
#
# Strict License Firewall: composes `x86sim` (GPL-3.0-or-later, x86_64-linux only),
# `onix-x86sim-surface-bridge` (Apache-2.0), `onix-vphone-surface-bridge` (Apache-2.0),
# `onix-x86sim-web-kiosk` (Apache-2.0), `onix-ios-window` / `onix-ios-window-wl`
# (Apache-2.0), `onix-ios-catalog` (Apache-2.0), `onix-ios-display-ctl` (Apache-2.0),
# `onix-ios-mcp` (Apache-2.0), and `onix-ios-hw-bridge` (Apache-2.0) strictly as
# separate OS processes over SFBR shared-memory rings and Unix domain sockets —
# zero binary linkage across tiers. When `x86sim == null` (e.g. aarch64-linux),
# `onix-ios` carries ZERO GPL `x86sim` store references and is licensed `Apache-2.0`.
{ pkgs
, system
, x86sim ? null
, bridge ? null
, iosWindow ? null
, webKiosk ? null
, vphoneBridge ? null
, qemuSptm ? null
, snapshotTool ? null
, sceneMux ? null
, darwinCtl ? null
, catalogTool ? null
, displayCtl ? null
, iosWindowWl ? null
, onixIosMcp ? null
, hwBridge ? null
}:

let
  inherit (pkgs) lib;
  rustBuilders = import ../rust.nix { inherit lib; };
  buildArch = lib.head (lib.splitString "-" system);

  x86simBin = lib.optionalString (x86sim != null) "${x86sim}/bin/x86sim";
  bridgeBin = lib.optionalString (bridge != null) "${bridge}/bin/onix-x86sim-surface-bridge";
  launchBin = lib.optionalString (iosWindow != null) "${iosWindow}/bin/onix-ios-launch";
  windowBin = lib.optionalString (iosWindow != null) "${iosWindow}/bin/onix-ios-window";
  webKioskBin = lib.optionalString (webKiosk != null) "${webKiosk}/bin/onix-x86sim-web-kiosk";
  vphoneBridgeBin = lib.optionalString (vphoneBridge != null) "${vphoneBridge}/bin/onix-vphone-surface-bridge";
  qemuSptmBin = lib.optionalString (qemuSptm != null) "${qemuSptm}/bin/qemu-system-aarch64";
  snapshotToolBin = lib.optionalString (snapshotTool != null) "${snapshotTool}/bin/onix-ios-snapshot";
  sceneMuxBin = lib.optionalString (sceneMux != null) "${sceneMux}/bin/onix-ios-scene-mux";
  darwinCtlBin = lib.optionalString (darwinCtl != null) "${darwinCtl}/bin/onix-darwin-ctl";
  catalogToolBin = lib.optionalString (catalogTool != null) "${catalogTool}/bin/onix-ios-catalog";
  displayCtlBin = lib.optionalString (displayCtl != null) "${displayCtl}/bin/onix-ios-display-ctl";
  displayReflowShim = lib.optionalString (displayCtl != null) "${displayCtl}/lib/libonix_display_reflow.dylib";
  iosWindowWlBin = lib.optionalString (iosWindowWl != null) "${iosWindowWl}/bin/onix-ios-window-wl";
  onixIosMcpBin = lib.optionalString (onixIosMcp != null) "${onixIosMcp}/bin/onix-ios-mcp";
  hwBridgeBin = lib.optionalString (hwBridge != null) "${hwBridge}/bin/onix-ios-hw-bridge";
  pkgLicense = if x86sim != null then lib.licenses.gpl3Plus else lib.licenses.asl20;

  runtimeInputs = [
    pkgs.coreutils
    pkgs.git
    pkgs.gnugrep
    pkgs.nettools
    pkgs.wl-clipboard
  ];
  runtimePath = lib.makeBinPath runtimeInputs;

  onixIosUnwrapped = rustBuilders.mkOnixRustPackage {
    inherit pkgs;
    pname = "onix-ios-unwrapped";
    crate = "onix-ios";
    version = "0.2.0";
  };

  optEnv = name: val: lib.optionals (val != "") [ "--set-default" name val ];

  wrapperArgs =
    [
      "--prefix" "PATH" ":" runtimePath
      "--set-default" "ONIX_IOS_BUILD_ARCH" buildArch
      "--set-default" "ONIX_IOS_HOST_SYSTEM" system
    ]
    ++ optEnv "ONIX_IOS_X86SIM_BIN" x86simBin
    ++ optEnv "ONIX_IOS_BRIDGE_BIN" bridgeBin
    ++ optEnv "ONIX_IOS_LAUNCH_BIN" launchBin
    ++ optEnv "ONIX_IOS_WINDOW_BIN" windowBin
    ++ optEnv "ONIX_IOS_WEB_KIOSK_BIN" webKioskBin
    ++ optEnv "ONIX_IOS_VPHONE_BRIDGE_BIN" vphoneBridgeBin
    ++ optEnv "ONIX_IOS_QEMU_SPTM_BIN" qemuSptmBin
    ++ optEnv "ONIX_IOS_SNAPSHOT_BIN" snapshotToolBin
    ++ optEnv "ONIX_IOS_SCENE_MUX_BIN" sceneMuxBin
    ++ optEnv "ONIX_IOS_DARWIN_CTL_BIN" darwinCtlBin
    ++ optEnv "ONIX_IOS_CATALOG_BIN" catalogToolBin
    ++ optEnv "ONIX_IOS_DISPLAY_CTL_BIN" displayCtlBin
    ++ optEnv "ONIX_IOS_DISPLAY_REFLOW_SHIM" displayReflowShim
    ++ optEnv "ONIX_IOS_WINDOW_WL_BIN" iosWindowWlBin
    ++ optEnv "ONIX_IOS_MCP_BIN" onixIosMcpBin
    ++ optEnv "ONIX_IOS_HW_BRIDGE_BIN" hwBridgeBin;
in
lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
  onix-ios = pkgs.stdenvNoCC.mkDerivation {
    pname = "onix-ios";
    version = "0.2.0";
    dontUnpack = true;
    dontConfigure = true;
    dontBuild = true;

    nativeBuildInputs = [ pkgs.makeWrapper ];

    installPhase = ''
      runHook preInstall
      mkdir -p "$out/bin"
      makeWrapper "${onixIosUnwrapped}/bin/onix-ios" "$out/bin/onix-ios" \
        ${lib.escapeShellArgs wrapperArgs}
      runHook postInstall
    '';

    meta = {
      description = "Unified cross-architecture Linux launcher for iOS (x86_64-linux x86sim, aarch64-linux vphone/qemu-sptm, remote-mac, Waydroid-style Wayland + DMA-BUF windows)";
      homepage = "https://github.com/OnixResearch/onix-darwin";
      license = pkgLicense;
      platforms = [ "x86_64-linux" "aarch64-linux" ];
      mainProgram = "onix-ios";
    };
  };
}
