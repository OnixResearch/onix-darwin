# Unified "Waydroid-for-iOS" per-window presentation & input bridge (`onix-ios-window-v1`).
#
# Provides three Apache-2.0 components sharing one locked 20-byte LE binary frame +
# NDJSON input wire protocol:
#   - `mkIosWindowClient` (`onix-ios-window` + `onix-ios-launch`, Linux): native
#     Wayland per-app `xdg_toplevel` presenter (`SDL_HINT_APP_ID=<bundle-id>`) with
#     BGRA, JPEG, `META_JSON`, and `AF_UNIX` `SCM_RIGHTS` `FRAME_DMABUF_FD` support,
#     plus Waydroid-style `.desktop` app launcher generation.
#   - `mkIosWindowHostMac` (`onix-ios-window-host`, `aarch64-darwin`): macOS M4
#     ScreenCaptureKit single-window capture & CGEvent input daemon (zero Xcode;
#     compiles inside Nix sandbox with `pkgs.swift` + `pkgs.apple-sdk`; strictly
#     respects macOS TCC permissions).
#   - `mkXnulinuxSurfaceBridge` (`onix-xnulinux-surface-bridge`, Linux): bridges
#     `xnulinux` `XnuDisplay` BGRA `fb_dump` + `XnuInput` 8-byte evdev `input_in`
#     (plus `SCM_RIGHTS` dmabuf transport) directly to `onix-ios-window`.
#
# Zero proprietary Apple binaries are fetched, packaged, or redistributed.
{ lib }:

let
  rustBuilders = import ./rust.nix { inherit lib; };
  iosWindowProtocolVersion = "onix-ios-window-v1";

  mkIosWindowClient =
    { pkgs
    , version ? "0.1.0"
    ,
    }:
    assert lib.assertMsg pkgs.stdenv.hostPlatform.isLinux
      "onix: mkIosWindowClient requires a Linux host";
    let
      runtimePath = lib.makeBinPath [
        pkgs.openssh
        pkgs.coreutils
        pkgs.bash
      ];
      launchPkg = rustBuilders.mkOnixRustPackage {
        inherit pkgs version;
        pname = "onix-ios-launch";
        crate = "onix-ios-launch";
      };
      windowPkg = rustBuilders.mkOnixRustPackage {
        inherit pkgs version;
        pname = "onix-ios-window-bin";
        crate = "onix-ios-window";
        nativeBuildInputs = [
          pkgs.pkg-config
        ];
        buildInputs = [
          pkgs.SDL2
        ];
      };
    in
    pkgs.stdenvNoCC.mkDerivation {
      pname = "onix-ios-window";
      inherit version;
      dontUnpack = true;
      dontConfigure = true;
      dontBuild = true;

      nativeBuildInputs = [
        pkgs.makeWrapper
      ];

      installPhase = ''
        runHook preInstall
        mkdir -p "$out/bin"
        install -m 0755 ${windowPkg}/bin/onix-ios-window "$out/bin/onix-ios-window"
        install -m 0755 ${launchPkg}/bin/onix-ios-launch "$out/bin/onix-ios-launch"
        # Preserve argv[0] as $out/bin/onix-ios-launch for install-desktop Exec= lines
        # while ensuring openssh/coreutils/onix-ios-window are always on PATH.
        wrapProgram "$out/bin/onix-ios-launch" \
          --prefix PATH : "${runtimePath}:$out/bin"
        runHook postInstall
      '';

      passthru = {
        protocol = iosWindowProtocolVersion;
      };

      meta = {
        description = "Native Linux Wayland per-app window client and launcher for iOS apps (onix-ios-window-v1)";
        license = lib.licenses.asl20;
        platforms = lib.platforms.linux;
        mainProgram = "onix-ios-launch";
      };
    };

  mkIosWindowWaylandClient =
    { pkgs
    , version ? "0.1.0"
    ,
    }:
    assert lib.assertMsg pkgs.stdenv.hostPlatform.isLinux
      "onix: mkIosWindowWaylandClient requires a Linux host";
    let
      waylandProtocolsList = [
        "xdg-shell"
        "wp-fractional-scale-v1"
        "wp-viewporter"
        "zwp-linux-dmabuf-v1"
        "zwp-text-input-v3"
        "xdg-toplevel-icon-v1"
        "zxdg-decoration-manager-v1"
        "wp-cursor-shape-v1"
        "xdg-activation-v1"
        "zwp-primary-selection-v1"
        "zwp-pointer-gestures-v1"
      ];

      mkWlVariant =
        { pnameSuffix ? ""
        , buildType ? "release"
        , extraPassthru ? { }
        ,
        }:
        rustBuilders.mkOnixRustPackage {
          inherit pkgs version buildType;
          pname = "onix-ios-window-wl${pnameSuffix}";
          crate = "onix-ios-window-wl";

          nativeBuildInputs = [
            pkgs.pkg-config
          ];

          buildInputs = [
            pkgs.wayland
            pkgs.libxkbcommon
          ];

          passthru = {
            protocol = iosWindowProtocolVersion;
            waylandProtocols = waylandProtocolsList;
          } // extraPassthru;

          meta = {
            description = "Pure native Rust Wayland GPU DMA-BUF per-app window client for iOS apps (zero SDL2, onix-ios-window-v1)";
            license = lib.licenses.asl20;
            platforms = lib.platforms.linux;
            mainProgram = "onix-ios-window-wl";
          };
        };

      checkedDrv = mkWlVariant {
        pnameSuffix = "-checked";
        buildType = "debug";
      };
    in
    mkWlVariant {
      extraPassthru = {
        checked = checkedDrv;
        asan = checkedDrv;
      };
    };

  mkXnulinuxSurfaceBridge =
    { pkgs
    , version ? "0.1.0"
    ,
    }:
    assert lib.assertMsg pkgs.stdenv.hostPlatform.isLinux
      "onix: mkXnulinuxSurfaceBridge requires a Linux host";
    rustBuilders.mkOnixRustPackage {
      inherit pkgs version;
      pname = "onix-xnulinux-surface-bridge";
      crate = "onix-surface-bridges";
      cargoBuildFlags = [ "--bin" "onix-xnulinux-surface-bridge" ];

      passthru = {
        protocol = iosWindowProtocolVersion;
      };

      meta = {
        description = "xnulinux XnuDisplay BGRA framebuffer and XnuInput evdev bridge for onix-ios-window-v1";
        license = lib.licenses.asl20;
        platforms = lib.platforms.linux;
        mainProgram = "onix-xnulinux-surface-bridge";
      };
    };

  mkIosWindowHostMac =
    { pkgs
    , version ? "0.1.0"
    ,
    }:
    assert lib.assertMsg (pkgs.stdenv.hostPlatform.isDarwin && pkgs.stdenv.hostPlatform.isAarch64)
      "onix: mkIosWindowHostMac requires an aarch64-darwin host";
    pkgs.stdenv.mkDerivation {
      pname = "onix-ios-window-host";
      inherit version;
      dontUnpack = true;

      nativeBuildInputs = [
        pkgs.swift
      ];

      buildPhase = ''
        runHook preBuild
        export HOME="$TMPDIR"
        mkdir -p "$TMPDIR/swift-module-cache"
        swiftc -O -parse-as-library \
          -target arm64-apple-macosx14.0 \
          -module-cache-path "$TMPDIR/swift-module-cache" \
          -framework Foundation \
          -framework AppKit \
          -framework CoreGraphics \
          -framework ScreenCaptureKit \
          -framework CoreMedia \
          -framework CoreVideo \
          -framework ImageIO \
          -framework UniformTypeIdentifiers \
          -framework ApplicationServices \
          ${./ios-window-bridge/onix-ios-window-host.swift} \
          -o onix-ios-window-host
        runHook postBuild
      '';

      installPhase = ''
        runHook preInstall
        mkdir -p "$out/bin"
        install -m 0755 onix-ios-window-host "$out/bin/onix-ios-window-host"
        runHook postInstall
      '';

      passthru = {
        protocol = iosWindowProtocolVersion;
      };

      meta = {
        description = "macOS Apple Silicon per-window ScreenCaptureKit and CGEvent daemon for onix-ios-window-v1";
        license = lib.licenses.asl20;
        platforms = [ "aarch64-darwin" ];
        mainProgram = "onix-ios-window-host";
      };
    };
in
{
  inherit
    iosWindowProtocolVersion
    mkIosWindowClient
    mkIosWindowWaylandClient
    mkXnulinuxSurfaceBridge
    mkIosWindowHostMac
    ;
}
