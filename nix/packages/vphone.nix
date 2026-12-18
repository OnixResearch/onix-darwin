# vphone-linux stack packaging for onix-darwin (Linux: aarch64-linux & x86_64-linux).
#
# Strict license firewall:
#   - `metal2vulkan` (YahiaAngelo/metal2vulkan): GPL-2.0-or-later OR LGPL-3.0-or-later
#   - `reims-vgpu`   (YahiaAngelo/reims-vgpu):   GPL-2.0-or-later OR LGPL-3.0-or-later
#   - `qemu-vphone`  (YahiaAngelo/qemu-vphone):  AGPL-3.0-or-later / GPL-3.0
#       -> strictly out-of-process behind QMP / AF_VSOCK / display socket!
#   - `onix-vphone-surface-bridge`:              Apache-2.0 (zero AGPL/GPL linkage)
#
# Zero proprietary Apple binaries (IPSWs, ROMs, kernelcaches, SDKs) are fetched or stored.
{ pkgs
, system
, onixDarwinLib
, metal2vulkanPackages ? import ./metal2vulkan.nix { inherit pkgs system onixDarwinLib; }
}:

let
  inherit (pkgs) lib;
  rustBuilders = import ../rust.nix { inherit lib; };
  isLinux = pkgs.stdenv.hostPlatform.isLinux;
  isAarch64 = pkgs.stdenv.hostPlatform.isAarch64;

  metal2vulkan = metal2vulkanPackages.metal2vulkan;
  metal2vulkanSrc = metal2vulkan.passthru.metal2vulkanSrc;
  stripNightlyCargoConfig = metal2vulkan.passthru.stripNightlyCargoConfig;
  vulkanIcdProbeShell = metal2vulkan.passthru.vulkanIcdProbeShell;

  pinnedReimsVgpuRev = "3b74486dd6dd876625ac8985e7bb866b682f223a";
  pinnedReimsVgpuHash = "sha256-4VO3/PxXOAdkLv6930ozAAtfWLkhkcsnmY6nbsj+SaM=";

  pinnedQemuVphoneRev = "be35519d2e04bef43d378d251748f8ae108775f5";
  pinnedQemuVphoneHash = "sha256-9W3nVi9GnUrAa3wJY8cQBPszdFiccXk9cJrZi8WdA/I=";

  pinnedMlibRev = "d0fd65a8695218ffabf2aa543ce51ca3af69536f";
  pinnedMlibHash = "sha256-p1lJO8He/K1aaWXZ/FunFbLH+pvceEte7RZNSW12+uo=";

  pinnedKeycodemapdbRev = "f5772a62ec52591ff6870b7e8ef32482371f22c6";
  pinnedKeycodemapdbHash = "sha256-GbZ5mrUYLXMi0IX4IZzles0Oyc095ij2xAsiLNJwfKQ=";

  reimsVgpuSrc = pkgs.fetchFromGitHub {
    owner = "YahiaAngelo";
    repo = "reims-vgpu";
    rev = pinnedReimsVgpuRev;
    hash = pinnedReimsVgpuHash;
  };

  qemuVphoneSrc = pkgs.fetchFromGitHub {
    owner = "YahiaAngelo";
    repo = "qemu-vphone";
    rev = pinnedQemuVphoneRev;
    hash = pinnedQemuVphoneHash;
  };

  mlibSrc = pkgs.fetchFromGitHub {
    owner = "P-p-H-d";
    repo = "mlib";
    rev = pinnedMlibRev;
    hash = pinnedMlibHash;
  };

  keycodemapdbSrc = pkgs.fetchFromGitLab {
    owner = "qemu-project";
    repo = "keycodemapdb";
    rev = pinnedKeycodemapdbRev;
    hash = pinnedKeycodemapdbHash;
  };

  reims-vgpu = pkgs.rustPlatform.buildRustPackage {
    pname = "reims-vgpu";
    version = "0.1.0-vphone-${builtins.substring 0 7 pinnedReimsVgpuRev}";
    src = reimsVgpuSrc;

    cargoLock = {
      lockFile = "${reimsVgpuSrc}/Cargo.lock";
    };

    dontUseCmakeConfigure = true;

    nativeBuildInputs = [
      pkgs.cmake
      pkgs.gnumake
      pkgs.llvmPackages.clang-unwrapped
      pkgs.llvmPackages.lld
      pkgs.patchelf
      pkgs.pkg-config
      pkgs.python3
      pkgs.wayland-scanner
    ];

    buildInputs = [
      pkgs.dbus
      pkgs.libGL
      pkgs.libdecor
      pkgs.libdrm
      pkgs.libgbm
      pkgs.libx11
      pkgs.libxcb
      pkgs.libxcursor
      pkgs.libxext
      pkgs.libxfixes
      pkgs.libxi
      pkgs.libxkbcommon
      pkgs.libxrandr
      pkgs.libxrender
      pkgs.libxscrnsaver
      pkgs.libxtst
      pkgs.vulkan-headers
      pkgs.vulkan-loader
      pkgs.wayland
      pkgs.wayland-protocols
    ];

    # Place YahiaAngelo/metal2vulkan at ../metal2vulkan so reims-vgpu's
    # [patch."https://github.com/steelbrain/metal2vulkan"] path resolves verbatim.
    postUnpack = ''
      cp -r ${metal2vulkanSrc} metal2vulkan
      chmod -R u+w metal2vulkan
      rm -f metal2vulkan/.cargo/config.toml
    '';

    postPatch = ''
      python3 ${stripNightlyCargoConfig} .cargo/config.toml ${lib.optionalString isAarch64 "aarch64"}
      # Build firmware option ROMs with freestanding unwrapped clang + lld.
      substituteInPlace firmware/Makefile \
        --replace-fail "CC    = clang" "CC    = ${pkgs.llvmPackages.clang-unwrapped}/bin/clang" \
        --replace-fail "LD    = lld-link" "LD    = ${pkgs.llvmPackages.lld}/bin/lld-link" \
        --replace-fail "ROMLD = ld.lld" "ROMLD = ${pkgs.llvmPackages.lld}/bin/ld.lld"
    '';

    buildPhase = ''
      runHook preBuild
      unset JEMALLOC_OVERRIDE X86_64_UNKNOWN_LINUX_GNU_JEMALLOC_OVERRIDE
      export CARGO_NET_OFFLINE=true
      export CARGO_BUILD_JOBS="$NIX_BUILD_CORES"
      cargo xtask dist --out "$PWD/dist-out"
      runHook postBuild
    '';

    doCheck = true;
    checkPhase = ''
      runHook preCheck
      unset JEMALLOC_OVERRIDE X86_64_UNKNOWN_LINUX_GNU_JEMALLOC_OVERRIDE
      export CARGO_NET_OFFLINE=true
      cargo test --locked -p reims-graphics --lib
      runHook postCheck
    '';

    installPhase = ''
      runHook preInstall
      mkdir -p "$out"
      cp -a "$PWD/dist-out/." "$out/"
      if [ -f "$out/lib/libreims_vgpu.so" ]; then
        patchelf --add-rpath "${pkgs.vulkan-loader}/lib" "$out/lib/libreims_vgpu.so"
      fi
      # Ensure static pkg-config consumers also resolve libvulkan.so.1 on NixOS.
      if [ -f "$out/lib/pkgconfig/reims-vgpu.pc" ]; then
        sed -i "s|^Libs.private:|Libs.private: -Wl,-rpath,${pkgs.vulkan-loader}/lib|" \
          "$out/lib/pkgconfig/reims-vgpu.pc"
      fi
      runHook postInstall
    '';

    passthru = {
      upstreamRev = pinnedReimsVgpuRev;
      inherit metal2vulkan;
    };

    meta = {
      description = "Host paravirtualized Apple GPU (ReimsVGPU) over Metal-to-Vulkan for Linux";
      homepage = "https://github.com/YahiaAngelo/reims-vgpu";
      license = with lib.licenses; [ gpl2Plus lgpl3Plus ];
      platforms = lib.platforms.linux;
    };
  };

  qemu-vphone =
    let
      pyEnv = pkgs.python3.withPackages (ps: [
        ps.distlib
        ps.meson
        ps.pycotap
        ps.qemu-qmp
        ps.setuptools
        ps.wheel
        ps.pip
      ]);
    in
    pkgs.stdenv.mkDerivation {
      pname = "qemu-vphone";
      version = "0.1.0-qemu10.2.2-${builtins.substring 0 7 pinnedQemuVphoneRev}";
      src = qemuVphoneSrc;

      nativeBuildInputs = [
        pkgs.bison
        pkgs.flex
        pkgs.makeWrapper
        pkgs.meson
        pkgs.ninja
        pkgs.perl
        pkgs.pkg-config
        pyEnv
      ];

      buildInputs = [
        pkgs.capstone
        pkgs.dtc
        pkgs.glib
        pkgs.gnutls
        pkgs.libpng
        pkgs.libslirp
        pkgs.libssh
        pkgs.libtasn1
        pkgs.lzfse
        pkgs.nettle
        pkgs.openssl
        pkgs.pixman
        pkgs.vulkan-loader
        pkgs.zlib
        pkgs.zstd
        reims-vgpu
      ];

      dontUseMesonConfigure = true;
      dontUseNinjaBuild = true;
      dontUseNinjaInstall = true;

      postUnpack = ''
        rm -rf "$sourceRoot/subprojects/keycodemapdb"
        cp -r ${keycodemapdbSrc} "$sourceRoot/subprojects/keycodemapdb"
        chmod -R u+w "$sourceRoot/subprojects/keycodemapdb"

        rm -rf "$sourceRoot/util/mlib"
        cp -r ${mlibSrc} "$sourceRoot/util/mlib"
        chmod -R u+w "$sourceRoot/util/mlib"
      '';

      postPatch = ''
        patchShebangs scripts/ configure
        if [ -f tests/meson.build ] && grep -q "subdir('fp')" tests/meson.build; then
          substituteInPlace tests/meson.build \
            --replace-fail "subdir('fp')" "# subdir('fp') skipped in offline build"
        fi
      '';

      configurePhase = ''
        runHook preConfigure
        export PKG_CONFIG_PATH="${reims-vgpu}/lib/pkgconfig''${PKG_CONFIG_PATH:+:$PKG_CONFIG_PATH}"
        mkdir -p build
        cd build
        ../configure \
          --prefix="$out" \
          --target-list=aarch64-softmmu \
          --python="${pyEnv}/bin/python3" \
          --ninja="${pkgs.ninja}/bin/ninja" \
          --disable-download \
          --enable-tcg \
          --enable-kvm \
          --enable-pvg \
          --enable-lzfse \
          --enable-slirp \
          --enable-libssh \
          --enable-zstd \
          --enable-nettle \
          --enable-gnutls \
          --enable-fdt=system \
          --disable-gtk \
          --disable-sdl \
          --disable-spice \
          --disable-vte \
          --disable-curses \
          --disable-cocoa \
          --disable-opengl \
          --disable-virglrenderer \
          --disable-guest-agent \
          --disable-werror \
          --disable-qom-cast-debug
        runHook postConfigure
      '';

      buildPhase = ''
        runHook preBuild
        ninja -j "$NIX_BUILD_CORES" qemu-system-aarch64
        runHook postBuild
      '';

      installPhase = ''
        runHook preInstall
        mkdir -p "$out/bin" "$out/share/qemu" "$out/share/doc/qemu-vphone"
        install -m 0755 qemu-system-aarch64 "$out/bin/qemu-system-aarch64"
        ln -s qemu-system-aarch64 "$out/bin/qemu-vphone-aarch64"

        if [ -f "${reims-vgpu}/share/reims-vgpu/ReimsVgpu.rom" ]; then
          install -m 0644 "${reims-vgpu}/share/reims-vgpu/ReimsVgpu.rom" "$out/share/qemu/ReimsVgpu.rom"
        fi

        # Preserve upstream license and branding compliance notices.
        for f in LICENSE COPYING COPYING_AGPL-3.0 COPYING_GPL-3.0 ui/icons/CKBrandingNotice.md; do
          if [ -f "../$f" ]; then
            install -m 0644 "../$f" "$out/share/doc/qemu-vphone/$(basename "$f")"
          fi
        done

        wrapProgram "$out/bin/qemu-system-aarch64" \
          --prefix LD_LIBRARY_PATH : "${pkgs.vulkan-loader}/lib" \
          --run ${lib.escapeShellArg vulkanIcdProbeShell}
        runHook postInstall
      '';

      passthru = {
        upstreamRev = pinnedQemuVphoneRev;
        supportedMachines = [ "vresearch101" ];
        inherit reims-vgpu metal2vulkan;
        agplIsolationMode = "out_of_process_ipc";
      };

      meta = {
        description = "AGPL-firewalled QEMU vphone fork (-M vresearch101) with ReimsVGPU paravirtualized Apple GPU";
        homepage = "https://github.com/YahiaAngelo/qemu-vphone";
        license = [ lib.licenses.agpl3Plus lib.licenses.gpl3Plus ];
        platforms = lib.platforms.linux;
        mainProgram = "qemu-system-aarch64";
      };
    };

  onix-vphone-surface-bridge = rustBuilders.mkOnixRustPackage {
    inherit pkgs;
    pname = "onix-vphone-surface-bridge";
    crate = "onix-surface-bridges";
    version = "0.1.0";
    cargoBuildFlags = [ "--bin" "onix-vphone-surface-bridge" ];

    passthru = {
      protocol = onixDarwinLib.iosWindowProtocolVersion;
    };

    meta = {
      description = "License-firewalled Apache-2.0 QEMU QMP and vphoned surface/input bridge for onix-ios-window-v1";
      license = lib.licenses.asl20;
      platforms = lib.platforms.linux;
      mainProgram = "onix-vphone-surface-bridge";
    };
  };
in
lib.optionalAttrs isLinux {
  inherit
    reims-vgpu
    qemu-vphone
    onix-vphone-surface-bridge
    ;
}
