# x86_64-linux iOS Simulator stack:
#   - agent-sim (Apache-2.0): Rust CLI/MCP control plane (GPL-3.0 patches/x86sim stripped)
#   - x86sim (GPL-3.0-or-later): x86Sim v0.9.0 AppImage wrapped via appimageTools.wrapType2
#   - onix-x86sim-surface-bridge (Apache-2.0): out-of-process SFBR/simhid <-> onix-ios-window-v1 bridge
#
# Zero proprietary Apple runtimes, IPSWs, DMGs, or SDKs are downloaded or bundled.
#
# Source provenance audit: see `docs/x86sim-source-audit.md` and `nix/packages/x86sim-source.nix`.
# Upstream `x86sim/x86sim` v0.9.0 is 100% open source (GPL-3.0-or-later, with `linux/mtlvk`
# dual-licensed GPL-2.0-or-later OR LGPL-3.0-or-later). All pure-Linux components
# (`x86sim-mtlvk`, `x86sim-arm64jit`, `x86sim-launcher`, `x86sim-cli-daemons`) are built
# directly from source in `nix/packages/x86sim-source.nix` (`x86sim-from-source`), while
# this wrapped v0.9.0 AppImage remains the full runtime carrying `/opt/x86sim/darling` and
# simulator-side Mach-O shims whose from-scratch rebuild requires Apple SDKs forbidden by
# `LICENSES/FIREWALL.md`.
{ pkgs
, system
, onixDarwinLib
, metal2vulkanPackages ? import ./metal2vulkan.nix { inherit pkgs system onixDarwinLib; }
}:

let
  inherit (pkgs) lib;
  rustBuilders = import ../rust.nix { inherit lib; };
  metal2vulkan = metal2vulkanPackages.metal2vulkan;
  metal2vulkanEnv = metal2vulkanPackages.metal2vulkan-env;
  metal2vulkanProbe = metal2vulkanPackages.metal2vulkan-probe;

  x86simOssSimhid =
    let
      rev = "f0a4d22c4b12ce073f4c3b2d93978d8afed0010f";
      rawBase = "https://raw.githubusercontent.com/x86sim/x86sim/${rev}/host/simhid";
      infoPlist = pkgs.fetchurl {
        url = "${rawBase}/arm64/SimulatorHID.framework/Info.plist";
        hash = "sha256-KWDcqHnrfTHQlaiABM2LE0Ucr6etk4JY4cotTCepSQo=";
      };
      simhidIos = pkgs.fetchurl {
        url = "${rawBase}/arm64/SimulatorHID.framework/SimulatorHID";
        hash = "sha256-XTX/YGk6X+oGvFSXjZnBxdFebrphlFSFqbdXWU/tHyw=";
      };
      simhidTvos = pkgs.fetchurl {
        url = "${rawBase}/arm64-tvos/SimulatorHID.framework/SimulatorHID";
        hash = "sha256-eiyc6MRtPzehCsbv/cmgEpPBZkDHUfLqDtWFIT+DiuI=";
      };
      simhidWatchos = pkgs.fetchurl {
        url = "${rawBase}/arm64-watchos/SimulatorHID.framework/SimulatorHID";
        hash = "sha256-LbnaGrYY9ONt4oPI9vHUE7We8AULM3dSvJrr0A2bmZI=";
      };
      simhidXros = pkgs.fetchurl {
        url = "${rawBase}/arm64-xros/SimulatorHID.framework/SimulatorHID";
        hash = "sha256-Y1dgpLMzupFZxCpfVkCC7CVVXIjNMIF/B60eEDFULHs=";
      };
    in
    pkgs.stdenvNoCC.mkDerivation {
      pname = "x86sim-oss-simhid";
      version = "0.8.1-f0a4d22";
      dontUnpack = true;
      dontBuild = true;

      installPhase = ''
        runHook preInstall
        for pair in \
          "iphoneos:${simhidIos}" \
          "appletvos:${simhidTvos}" \
          "watchos:${simhidWatchos}" \
          "xros:${simhidXros}"; do
          plat="''${pair%%:*}"
          bin="''${pair#*:}"
          dst="$out/Platforms/$plat/Library/Frameworks/SimulatorHID.framework"
          mkdir -p "$dst"
          install -m 0755 "$bin" "$dst/SimulatorHID"
          install -m 0644 "${infoPlist}" "$dst/Info.plist"
        done
        runHook postInstall
      '';

      meta = {
        description = "Open-source GPL-3.0-or-later SimulatorHID.framework fallback from x86sim@f0a4d22c (zero Apple binaries)";
        homepage = "https://github.com/x86sim/x86sim";
        license = lib.licenses.gpl3Plus;
        platforms = [ "x86_64-linux" ];
      };
    };

  x86simOssOpenurl =
    let
      rev = "f0a4d22c4b12ce073f4c3b2d93978d8afed0010f";
      rawBase = "https://raw.githubusercontent.com/x86sim/x86sim/${rev}/host/openurl";
      openurlIos = pkgs.fetchurl {
        url = "${rawBase}/arm64/openurl";
        hash = "sha256-6E3HtTXajr4rUfAjW6SRJXbOSGNJHOME6g9NuWvWtko=";
      };
      openurlTvos = pkgs.fetchurl {
        url = "${rawBase}/arm64-tvos/openurl";
        hash = "sha256-s5rv0X8peX76067JhWSZhldBeL6mttW4KfTZ5WdWNF4=";
      };
      openurlWatchos = pkgs.fetchurl {
        url = "${rawBase}/arm64-watchos/openurl";
        hash = "sha256-9Nirg3sjpbv6c9Bho/ZnSpp2OI7onY3vZn9Gp219Gdg=";
      };
      openurlXros = pkgs.fetchurl {
        url = "${rawBase}/arm64-xros/openurl";
        hash = "sha256-YeiyYuRjs+7DDx4b/Q0MhW3fQX8zxHX7pvWWccDTB6M=";
      };
    in
    pkgs.stdenvNoCC.mkDerivation {
      pname = "x86sim-oss-openurl";
      version = "0.8.1-f0a4d22";
      dontUnpack = true;
      dontBuild = true;

      installPhase = ''
        runHook preInstall
        for pair in \
          "arm64:${openurlIos}" \
          "arm64-tvos:${openurlTvos}" \
          "arm64-watchos:${openurlWatchos}" \
          "arm64-xros:${openurlXros}"; do
          arch="''${pair%%:*}"
          bin="''${pair#*:}"
          dst="$out/host/openurl/$arch"
          mkdir -p "$dst"
          install -m 0755 "$bin" "$dst/openurl"
        done
        runHook postInstall
      '';

      meta = {
        description = "Open-source GPL-3.0-or-later host/openurl fallback from x86sim@f0a4d22c (zero Apple binaries)";
        homepage = "https://github.com/x86sim/x86sim";
        license = lib.licenses.gpl3Plus;
        platforms = [ "x86_64-linux" ];
      };
    };

  x86simPatchedSimfb =
    let
      simfbUpstreamRev = "fbcf2e690e50da538c3b9b91f040323312a39983";
      simfbSrc = pkgs.fetchurl {
        url = "https://raw.githubusercontent.com/x86sim/x86sim/${simfbUpstreamRev}/host/simfb/simfb.c";
        hash = "sha256-lZcYWcSWCccr+e4B6Y+IvRSgaVsOLYSzPdEUgjoJNQg=";
      };
      stubInclude = ../../tools/onix-ios-display-ctl/simfb-sdk-stub/include;
      stubTbd = ../../tools/onix-ios-display-ctl/simfb-sdk-stub/tbd;
      simfbPatch = ../../tools/onix-ios-display-ctl/patches/simfb-multidisplay-resize.patch;
    in
    pkgs.stdenvNoCC.mkDerivation {
      pname = "x86sim-patched-simfb";
      version = "0.9.0-reflow";
      dontUnpack = true;

      nativeBuildInputs = [
        pkgs.gnupatch
        pkgs.llvmPackages_20.clang-unwrapped
        pkgs.llvmPackages_20.lld
      ];

      buildPhase = ''
        runHook preBuild
        mkdir -p host/simfb
        install -m 0644 "${simfbSrc}" host/simfb/simfb.c
        patch -p1 --fuzz=0 < "${simfbPatch}"

        clang \
          --target=arm64-apple-ios17.0-simulator \
          -fblocks \
          -fPIC \
          -O2 \
          -Wall \
          -Wno-four-char-constants \
          -DWIDTH0=1206 \
          -DHEIGHT0=2622 \
          -nostdinc \
          -I"${stubInclude}" \
          -c host/simfb/simfb.c \
          -o simfb.o

        ld64.lld \
          -arch arm64 \
          -platform_version ios-simulator 17.0 17.0 \
          -dylib \
          -adhoc_codesign \
          -install_name /System/Library/PrivateFrameworks/SimFramebuffer.framework/SimFramebuffer \
          simfb.o \
          "${stubTbd}/CoreFoundation.tbd" \
          "${stubTbd}/CoreGraphics.tbd" \
          "${stubTbd}/IOSurface.tbd" \
          "${stubTbd}/libobjc.A.tbd" \
          "${stubTbd}/libSystem.B.tbd" \
          -o SimFramebuffer
        runHook postBuild
      '';

      installPhase = ''
        runHook preInstall
        mkdir -p "$out/host/simfb/arm64/SimFramebuffer.framework"
        install -m 0755 SimFramebuffer "$out/host/simfb/arm64/SimFramebuffer.framework/SimFramebuffer"
        runHook postInstall
      '';

      meta = {
        description = "Pure-Linux patched GPL-3.0-or-later SimFramebuffer.framework (onix-simfb-ctrl-v1 live resize; zero Apple SDK)";
        homepage = "https://github.com/x86sim/x86sim";
        license = lib.licenses.gpl3Plus;
        platforms = [ "x86_64-linux" ];
      };
    };
in
lib.optionalAttrs (system == "x86_64-linux") {
  agent-sim = pkgs.rustPlatform.buildRustPackage {
    pname = "agent-sim";
    version = "0.1.0";

    src = pkgs.fetchFromGitHub {
      owner = "Developing-Gamer";
      repo = "agent-sim";
      rev = "9d008cffec2bf52d53fe29aff131636d3b8c2b16";
      hash = "sha256-hG+WIo5I08w1h2w5s7xC03f2NO4j+SzKjjKEaxIDAt4=";
    };

    cargoHash = "sha256-5CNxQgMkRRv5QRa1fjbHYEkijMErJvbGnBshBwTKjjc=";

    nativeBuildInputs = [
      pkgs.makeWrapper
      pkgs.nasm
    ];

    postPatch = ''
      # License firewall: strip GPL-3.0-or-later x86Sim patches from Apache-2.0 agent-sim
      rm -rf patches/x86sim
      rmdir patches 2>/dev/null || true
    '';

    postInstall = ''
      mkdir -p "$out/share/agent-sim"
      cp -r scripts hooks "$out/share/agent-sim/"
      rm -f "$out/share/agent-sim/scripts/patch-x86sim.sh"

      wrapProgram "$out/bin/agent-sim" \
        --prefix PATH : "${lib.makeBinPath [ pkgs.python3 pkgs.ffmpeg ]}" \
        --set-default AGENT_SIM_SCRIPTS "$out/share/agent-sim/scripts" \
        --run '
          if [ -z "''${VK_ICD_FILENAMES:-}" ] && [ -d /run/opengl-driver/share/vulkan/icd.d ]; then
            _onix_icds=""
            for _f in /run/opengl-driver/share/vulkan/icd.d/*.json; do
              if [ -f "$_f" ]; then
                _onix_icds="''${_onix_icds:+''${_onix_icds}:}''${_f}"
              fi
            done
            if [ -n "$_onix_icds" ]; then
              export VK_ICD_FILENAMES="$_onix_icds"
            fi
          fi
        '
    '';

    passthru = {
      metal2vulkanCapabilities = metal2vulkan.passthru.capabilities;
      inherit metal2vulkanEnv metal2vulkanProbe;
    };

    meta = {
      description = "Apache-2.0 CLI and MCP control plane for Linux x86Sim iOS simulators (GPL patches stripped)";
      homepage = "https://github.com/Developing-Gamer/agent-sim";
      license = lib.licenses.asl20;
      platforms = [ "x86_64-linux" ];
      mainProgram = "agent-sim";
    };
  };

  x86sim-oss-simhid = x86simOssSimhid;
  x86sim-oss-openurl = x86simOssOpenurl;

  x86sim =
    let
      x86simSrc = pkgs.fetchurl {
        url = "https://github.com/x86sim/x86sim/releases/download/v0.9.0/x86sim-0.9.0-x86_64.AppImage";
        hash = "sha256-R80qgSMloB7xL5oKL00c1ke+YKCDseXhnx2MCPWxq6A=";
      };
      x86simExtracted = pkgs.appimageTools.extract {
        pname = "x86sim";
        version = "0.9.0";
        src = x86simSrc;
        postExtract = ''
          # Preserve v0.9.0 CoreSimulatorBridge-backed openurl binaries so AppRun can
          # transparently switch between the open-source f0a4d22c openurl (zero Apple ID)
          # and the v0.9.0 bridge-backed openurl (when BYO Xcode.xip stamp.json is present).
          for _arch_dir in "$out/usr/share/x86sim/payload/host/openurl"/*; do
            if [ -f "$_arch_dir/openurl" ]; then
              install -m 0755 "$_arch_dir/openurl" "$_arch_dir/openurl.bridge"
            fi
          done
          _simfb_fw="$out/usr/share/x86sim/payload/host/simfb/arm64/SimFramebuffer.framework"
          if [ -f "$_simfb_fw/SimFramebuffer" ]; then
            install -m 0755 "$_simfb_fw/SimFramebuffer" "$_simfb_fw/SimFramebuffer.stock"
          fi

          # Nix store paths are 0555 (read-only); AppRun's `cp -a` preserves 0555 on
          # $APP.tmp and $APP/darling.tmp, breaking subsequent copies and writes into them.
          substituteInPlace "$out/AppRun" \
            --replace-fail 'cp -a "$S/payload/." "$APP.tmp/"' \
              'cp -a "$S/payload/." "$APP.tmp/" && chmod -R u+w "$APP.tmp"' \
            --replace-fail 'touch "$APP.tmp/.complete"' \
              'chmod -R u+w "$APP.tmp" && touch "$APP.tmp/.complete"' \
            --replace-fail 'cp -a "$S/darling" "$APP/darling.tmp"' \
              'cp -a "$S/darling" "$APP/darling.tmp" && chmod -R u+w "$APP/darling.tmp"' \
            --replace-fail 'cp "$S/darling-$mode.sh" "$U/bin/darling"' \
              'install -m 0755 "$S/darling-$mode.sh" "$U/bin/darling"' \
            --replace-fail 'export X86SIM_ROOT="$DATA" X86SIM_SCRATCH="$CACHE" X86SIM_APP="$APP" X86SIM_VERSION="$VER"' \
              '# Zero-Apple-ID fallback: select open-source GPL-3.0-or-later host/openurl (x86sim@f0a4d22c)
# when no BYO Xcode.xip stamp.json is present; restore v0.9.0 openurl.bridge when stamp.json
# exists or X86SIM_DISABLE_OSS_OPENURL=1.
_onix_applesim="''${X86SIM_APPLESIM:-$DATA/applesim}"
for _arch_dir in "$APP/host/openurl"/*; do
	[ -d "$_arch_dir" ] || continue
	_arch=$(basename "$_arch_dir")
	_oss_bin="${x86simOssOpenurl}/host/openurl/$_arch/openurl"
	[ -f "$_oss_bin" ] || continue
	if [ ! -f "$_arch_dir/openurl.bridge" ] && [ -f "$S/payload/host/openurl/$_arch/openurl.bridge" ]; then
		install -m 0755 "$S/payload/host/openurl/$_arch/openurl.bridge" "$_arch_dir/openurl.bridge"
	fi
	if [ "''${X86SIM_DISABLE_OSS_OPENURL:-0}" != "1" ] && [ ! -f "$_onix_applesim/stamp.json" ]; then
		if ! cmp -s "$_oss_bin" "$_arch_dir/openurl" 2>/dev/null; then
			install -m 0755 "$_oss_bin" "$_arch_dir/openurl.tmp.$$" && mv -f "$_arch_dir/openurl.tmp.$$" "$_arch_dir/openurl"
		fi
	elif [ -f "$_arch_dir/openurl.bridge" ]; then
		if ! cmp -s "$_arch_dir/openurl.bridge" "$_arch_dir/openurl" 2>/dev/null; then
			install -m 0755 "$_arch_dir/openurl.bridge" "$_arch_dir/openurl.tmp.$$" && mv -f "$_arch_dir/openurl.tmp.$$" "$_arch_dir/openurl"
		fi
	fi
done
# Sync pure-Linux patched SimFramebuffer (onix-simfb-ctrl-v1 live resize) automatically;
# set X86SIM_DISABLE_PATCHED_SIMFB=1 to restore the stock v0.9.0 SimFramebuffer binary.
_simfb_dir="$APP/host/simfb/arm64/SimFramebuffer.framework"
_simfb_patched="${x86simPatchedSimfb}/host/simfb/arm64/SimFramebuffer.framework/SimFramebuffer"
if [ -d "$_simfb_dir" ] && [ -f "$_simfb_patched" ]; then
	if [ ! -f "$_simfb_dir/SimFramebuffer.stock" ] && [ -f "$S/payload/host/simfb/arm64/SimFramebuffer.framework/SimFramebuffer.stock" ]; then
		install -m 0755 "$S/payload/host/simfb/arm64/SimFramebuffer.framework/SimFramebuffer.stock" "$_simfb_dir/SimFramebuffer.stock"
	fi
	if [ "''${X86SIM_DISABLE_PATCHED_SIMFB:-0}" != "1" ]; then
		if ! cmp -s "$_simfb_patched" "$_simfb_dir/SimFramebuffer" 2>/dev/null; then
			install -m 0755 "$_simfb_patched" "$_simfb_dir/SimFramebuffer.tmp.$$" && mv -f "$_simfb_dir/SimFramebuffer.tmp.$$" "$_simfb_dir/SimFramebuffer"
		fi
	elif [ -f "$_simfb_dir/SimFramebuffer.stock" ]; then
		if ! cmp -s "$_simfb_dir/SimFramebuffer.stock" "$_simfb_dir/SimFramebuffer" 2>/dev/null; then
			install -m 0755 "$_simfb_dir/SimFramebuffer.stock" "$_simfb_dir/SimFramebuffer.tmp.$$" && mv -f "$_simfb_dir/SimFramebuffer.tmp.$$" "$_simfb_dir/SimFramebuffer"
		fi
	fi
fi
export X86SIM_ROOT="$DATA" X86SIM_SCRATCH="$CACHE" X86SIM_APP="$APP" X86SIM_VERSION="$VER"'
        '';
      };
    in
    pkgs.appimageTools.wrapAppImage {
      pname = "x86sim";
      version = "0.9.0";
      src = x86simExtracted;

      profile = ''
        # Ensure soft open-file limit is >= 65536 (clamped to hard limit) so launchd_sim
        # never hits EMFILE while spawning ~80 iOS daemons on NixOS.
        _onix_hard_nofile="$(ulimit -Hn 2>/dev/null || echo 65536)"
        if [ "$_onix_hard_nofile" = "unlimited" ] || [ "$_onix_hard_nofile" -ge 65536 ] 2>/dev/null; then
          ulimit -Sn 65536 2>/dev/null || true
        elif [ -n "$_onix_hard_nofile" ]; then
          ulimit -Sn "$_onix_hard_nofile" 2>/dev/null || true
        fi

        # Zero-Apple-ID fallback: seed open-source GPL-3.0-or-later SimulatorHID.framework
        # (from x86sim@f0a4d22c) when neither a BYO Xcode.xip stamp.json nor an existing
        # SimulatorHID binary is present. Intentionally omits stamp.json so boot-a64.sh
        # lets open-source SimHIDSystem inside backboardd own simhid.sock directly.
        if [ "''${X86SIM_DISABLE_OSS_SIMHID:-0}" != "1" ] && [ -n "''${HOME:-}" ]; then
          _onix_data_root="''${X86SIM_DATA:-''${XDG_DATA_HOME:-$HOME/.local/share}/x86sim}"
          _onix_applesim="''${X86SIM_APPLESIM:-$_onix_data_root/applesim}"
          if [ ! -f "$_onix_applesim/stamp.json" ]; then
            for _plat in iphoneos appletvos watchos xros; do
              _dst="$_onix_applesim/Platforms/$_plat/Library/Frameworks/SimulatorHID.framework"
              if [ ! -f "$_dst/SimulatorHID" ]; then
                mkdir -p "$_dst" 2>/dev/null || continue
                install -m 0755 "${x86simOssSimhid}/Platforms/$_plat/Library/Frameworks/SimulatorHID.framework/SimulatorHID" "$_dst/SimulatorHID" 2>/dev/null || true
                install -m 0644 "${x86simOssSimhid}/Platforms/$_plat/Library/Frameworks/SimulatorHID.framework/Info.plist" "$_dst/Info.plist" 2>/dev/null || true
              fi
            done
          fi
        fi
      '';

      extraPkgs = p: [
        p.vulkan-loader
        p.libGL
        p.mesa
        p.zlib
        p.openssl
        p.libxcrypt-legacy
        p.fuse
        p.fuse3
        p.python3
        p.curl
        p.cacert
        p.libdrm
        p.libxkbcommon
        p.wayland
        p.dbus
        p.expat
        p.fontconfig
        p.freetype
        p.alsa-lib
        p.libpulseaudio
        p.systemdLibs
        p.libx11
        p.libxext
        p.libxrender
      ];

      passthru = {
        inherit metal2vulkan metal2vulkanEnv metal2vulkanProbe;
        ossSimhid = x86simOssSimhid;
        ossOpenurl = x86simOssOpenurl;
        patchedSimfb = x86simPatchedSimfb;
        extracted = x86simExtracted;
        provenance = {
          packaging = "appimage-wrapped";
          upstreamRepo = "https://github.com/x86sim/x86sim";
          upstreamTag = "v0.9.0";
          upstreamRev = "fbcf2e690e50da538c3b9b91f040323312a39983";
          sourceAuditDoc = "docs/x86sim-source-audit.md";
          pureSourceCompanion = "x86sim-from-source";
        };
      };

      meta = {
        description = "x86Sim iOS simulator runner on x86_64 Linux (BYO runtime required at runtime; zero Apple assets bundled)";
        homepage = "https://github.com/x86sim/x86sim";
        license = lib.licenses.gpl3Plus;
        platforms = [ "x86_64-linux" ];
        mainProgram = "x86sim";
      };
    };

  onix-x86sim-surface-bridge = rustBuilders.mkOnixRustPackage {
    inherit pkgs;
    pname = "onix-x86sim-surface-bridge";
    crate = "onix-x86sim-bridge";
    version = "0.2.0";
    cargoBuildFlags = [ "--bin" "onix-x86sim-surface-bridge" ];

    passthru = {
      protocol = onixDarwinLib.iosWindowProtocolVersion;
      dmabufMode = true;
    };

    meta = {
      description = "Out-of-process x86Sim SFBR/simhid <-> onix-ios-window-v1 surface bridge";
      license = lib.licenses.asl20;
      platforms = [ "x86_64-linux" ];
      mainProgram = "onix-x86sim-surface-bridge";
    };
  };
}
