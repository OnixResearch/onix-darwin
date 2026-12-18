# Headless Linux QEMU SPTM (`alpersamur3/qemu-sptm`, built on `jprx/qemu-sptm`
# and QEMU v11.1.0) packaging and Darwin/iOS VM runner helpers.
#
# Builds `qemu-system-aarch64` with TCG support for both `-M darwin` and
# `-M vresearch` (SPTM, TXM, SPRR/GXF GL0-GL2, Apple MIE/MTE, AIC v1-v3,
# AppleParavirtGPU stub), explicitly disabling Windows-only `reims_vgpu`.
#
# Upstream license: GPL-2.0-or-later (external runtime package; never vendored
# into Apache-2.0 Nickel/Nix library surfaces).
#
# r[impl apple-interop.darwin-vm-lowering]
{ lib }:

let
  pinnedQemuSptmRev = "7364c4ed02347e8332876caaca5fc43b6c903430";
  pinnedQemuSptmHash = "sha256-g9lJJEVY5tg81U3LXMJh8qsoI8asb2ED69ID6ofQce4=";
  pinnedKeycodemapdbRev = "f5772a62ec52591ff6870b7e8ef32482371f22c6";
  pinnedKeycodemapdbHash = "sha256-GbZ5mrUYLXMi0IX4IZzles0Oyc095ij2xAsiLNJwfKQ=";

  fetchPinnedQemuSptmSrc =
    pkgs:
    pkgs.fetchFromGitHub {
      owner = "alpersamur3";
      repo = "qemu-sptm";
      rev = pinnedQemuSptmRev;
      hash = pinnedQemuSptmHash;
    };

  fetchPinnedKeycodemapdb =
    pkgs:
    pkgs.fetchFromGitLab {
      owner = "qemu-project";
      repo = "keycodemapdb";
      rev = pinnedKeycodemapdbRev;
      hash = pinnedKeycodemapdbHash;
    };

  mkQemuSptm =
    { pkgs
    , src ? fetchPinnedQemuSptmSrc pkgs
    , keycodemapdbSrc ? fetchPinnedKeycodemapdb pkgs
    , version ? "11.1.0-sptm-${builtins.substring 0 7 pinnedQemuSptmRev}"
    ,
    }:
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
      pname = "qemu-sptm-headless";
      inherit version src;

      nativeBuildInputs = [
        pkgs.meson
        pkgs.ninja
        pkgs.pkg-config
        pkgs.flex
        pkgs.bison
        pkgs.perl
        pyEnv
      ];

      buildInputs = [
        pkgs.glib
        pkgs.zlib
        pkgs.pixman
        pkgs.dtc
        pkgs.libslirp
        pkgs.capstone
        pkgs.openssl
        pkgs.lzfse
      ];

      dontUseMesonConfigure = true;
      dontUseNinjaBuild = true;
      dontUseNinjaInstall = true;

      postUnpack = ''
        rm -rf "$sourceRoot/subprojects/keycodemapdb"
        cp -r ${keycodemapdbSrc} "$sourceRoot/subprojects/keycodemapdb"
        chmod -R u+w "$sourceRoot/subprojects/keycodemapdb"
      '';

      postPatch = ''
        patchShebangs scripts/ configure
        # Skip QEMU's optional fp-test subproject (berkeley-softfloat-3) in
        # offline Nix builds; qemu-system-aarch64 does not link it.
        substituteInPlace tests/meson.build \
          --replace-fail "subdir('fp')" "# subdir('fp') skipped in offline headless build"
      '';

      configurePhase = ''
        runHook preConfigure
        mkdir -p build
        cd build
        ../configure \
          --prefix="$out" \
          --target-list=aarch64-softmmu \
          --python="${pyEnv}/bin/python3" \
          --ninja="${pkgs.ninja}/bin/ninja" \
          --disable-download \
          --enable-tcg \
          --enable-slirp \
          --enable-fdt=system \
          --disable-gtk \
          --disable-sdl \
          --disable-vnc \
          --disable-spice \
          --disable-vte \
          --disable-curses \
          --disable-cocoa \
          --disable-opengl \
          --disable-virglrenderer \
          --disable-docs \
          --disable-guest-agent \
          --disable-user \
          --disable-linux-user \
          --disable-bsd-user \
          --disable-rust \
          --disable-werror
        runHook postConfigure
      '';

      buildPhase = ''
        runHook preBuild
        ninja -j "$NIX_BUILD_CORES" qemu-system-aarch64
        runHook postBuild
      '';

      installPhase = ''
        runHook preInstall
        mkdir -p "$out/bin" "$out/share/qemu-sptm"
        install -m 0755 qemu-system-aarch64 "$out/bin/qemu-system-aarch64"
        ln -s qemu-system-aarch64 "$out/bin/qemu-sptm-aarch64"
        if [ -d ../scripts/darwin ]; then
          cp -r ../scripts/darwin "$out/share/qemu-sptm/scripts-darwin"
        fi
        runHook postInstall
      '';

      passthru = {
        upstreamRev = pinnedQemuSptmRev;
        supportedMachines = [ "darwin" "vresearch" ];
      };

      meta = {
        description = "Headless Linux QEMU SPTM fork supporting Apple Silicon -M darwin and -M vresearch TCG emulation";
        homepage = "https://github.com/alpersamur3/qemu-sptm";
        license = lib.licenses.gpl2Plus;
        platforms = lib.platforms.linux;
        mainProgram = "qemu-system-aarch64";
      };
    };

  mkDarwinVmRunner =
    { pkgs
    , qemuSptm ? mkQemuSptm { inherit pkgs; }
    , apfsFuse ? null
    , darwinVmArtifacts
    , machineName
    ,
    }:
    let
      argv = darwinVmArtifacts.qemuArgs;
      escapedArgs = lib.concatMapStringsSep " " lib.escapeShellArg (builtins.tail argv);
      extraPath = lib.makeBinPath (
        [ qemuSptm pkgs.coreutils ]
        ++ lib.optionals (apfsFuse != null) [ apfsFuse ]
      );
    in
    pkgs.writeShellScriptBin "run-darwin-vm-${machineName}" ''
      set -euo pipefail
      export PATH="${extraPath}:$PATH"
      exec "${qemuSptm}/bin/qemu-system-aarch64" ${escapedArgs} "$@"
    '';

in
{
  inherit
    pinnedQemuSptmRev
    pinnedQemuSptmHash
    fetchPinnedQemuSptmSrc
    mkQemuSptm
    mkDarwinVmRunner
    ;
}
