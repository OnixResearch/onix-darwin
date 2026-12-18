# SPDX-License-Identifier: Apache-2.0
# HakiOS pure-OSS host tools and shared `onix-apple-vault` CLI.
#
# Strict license firewall:
# - `hakios-apfs-tools` packages MIT `mkapfs.py` and APSL-2.0 standalone `apfs-tool` / `apfs-wtest`
#   as separate binaries, never linked with GPL-2+ `apfs-fuse`.
# - `hakios-loader-efi` compiles the freestanding AArch64 PE32+ UEFI loader (APSL-2.0) with a
#   zero-Apple-binary placeholder identity.
# - `hakios-metal-tests` compiles the MIT fake-GPU Metal driver test suite (321 tests).
# - `onix-apple-vault` is pure-stdlib Python 3 (Apache-2.0) invoking `hakios-apfs-tools` and
#   `apfs-fuse` strictly via OS subprocess boundaries.
{ pkgs, system, onixDarwinLib }:

let
  inherit (pkgs) lib;
  rustBuilders = import ../rust.nix { inherit lib; };
  isLinux = pkgs.stdenv.hostPlatform.isLinux;
  apsl20 = lib.licenses.apsl20 or lib.licenses.apple-psl20;

  hakiosRev = "0ebf04e46a5d6838361a540b92967fbcba46596d";
  hakiosVersion = "0-unstable-2026-${builtins.substring 0 7 hakiosRev}";

  hakiosSrc = pkgs.fetchFromGitHub {
    owner = "oosexgang";
    repo = "hakios-xnu-kernel";
    rev = hakiosRev;
    hash = "sha256-USmnnNJqvCVeSB2KCeS36zHCtrzBPmj1r1hhBm6wGNg=";
  };

  apfsFuse = onixDarwinLib.resolveApfsFuse { inherit pkgs; };

  hakios-apfs-tools = pkgs.stdenv.mkDerivation {
    pname = "hakios-apfs-tools";
    version = hakiosVersion;
    src = hakiosSrc;

    nativeBuildInputs = [
      pkgs.bash
    ];

    buildInputs = [
      pkgs.openssl
      pkgs.python3
      pkgs.zlib
    ];

    dontConfigure = true;

    buildPhase = ''
      runHook preBuild
      mkdir -p build-out
      bash tools/apfs/build-tool.sh "$PWD/build-out/hakios-apfs-tool"
      APFS_SRC="$PWD/fs/apfs" bash tools/apfs/build-wtest.sh "$PWD/build-out/hakios-apfs-wtest"
      runHook postBuild
    '';

    installPhase = ''
      runHook preInstall
      mkdir -p "$out/bin"
      install -m 0755 tools/apfs/mkapfs.py "$out/bin/hakios-mkapfs"
      install -m 0755 build-out/hakios-apfs-tool "$out/bin/hakios-apfs-tool"
      install -m 0755 build-out/hakios-apfs-wtest "$out/bin/hakios-apfs-wtest"
      patchShebangs "$out/bin/hakios-mkapfs"
      runHook postInstall
    '';

    meta = {
      description = "HakiOS rootless APFS image builder (MIT) and standalone APFS reader/writer tools (APSL-2.0)";
      homepage = "https://github.com/oosexgang/hakios-xnu-kernel";
      license = [
        lib.licenses.mit
        apsl20
      ];
      platforms = lib.platforms.linux;
      mainProgram = "hakios-apfs-tool";
    };
  };

  hakios-loader-efi = pkgs.stdenvNoCC.mkDerivation {
    pname = "hakios-loader-efi";
    version = hakiosVersion;
    src = hakiosSrc;

    nativeBuildInputs = [
      pkgs.bash
      pkgs.coreutils
      pkgs.diffutils
      pkgs.gnugrep
      pkgs.llvmPackages_21.clang-unwrapped
      pkgs.llvmPackages_21.lld
      pkgs.python3
    ];

    dontConfigure = true;

    buildPhase = ''
      runHook preBuild
      patchShebangs tools arch/arm64/boot
      LOADER_CC="${pkgs.llvmPackages_21.clang-unwrapped}/bin/clang" \
      LOADER_LINK="${pkgs.llvmPackages_21.lld}/bin/lld-link" \
      IOS="/nonexistent-zero-apple-binaries" \
        bash arch/arm64/boot/build.sh
      runHook postBuild
    '';

    installPhase = ''
      runHook preInstall
      install -Dm0644 arch/arm64/boot/loader.efi "$out/share/hakios/loader.efi"
      runHook postInstall
    '';

    meta = {
      description = "Freestanding AArch64 PE32+ UEFI boot loader from HakiOS (placeholder zero-Apple-binary identity)";
      homepage = "https://github.com/oosexgang/hakios-xnu-kernel";
      license = apsl20;
      platforms = lib.platforms.linux;
    };
  };

  hakios-metal-tests = pkgs.llvmPackages_21.stdenv.mkDerivation {
    pname = "hakios-metal-tests";
    version = hakiosVersion;
    src = hakiosSrc;

    nativeBuildInputs = [
      pkgs.gnumake
      pkgs.llvmPackages_21.llvm
    ];

    dontConfigure = true;

    buildPhase = ''
      runHook preBuild
      make -C components/metal/plugin CXX="clang++" LLVM_AS="${pkgs.llvmPackages_21.llvm}/bin/llvm-as" out/host/tests
      runHook postBuild
    '';

    installPhase = ''
      runHook preInstall
      install -Dm0755 components/metal/plugin/out/host/tests "$out/bin/hakios-metal-tests"
      runHook postInstall
    '';

    meta = {
      description = "HakiOS Metal driver core fake-GPU test binary (321 C++17 tests)";
      homepage = "https://github.com/oosexgang/hakios-xnu-kernel";
      license = lib.licenses.mit;
      platforms = lib.platforms.linux;
      mainProgram = "hakios-metal-tests";
    };
  };

  onix-apple-vault = rustBuilders.mkOnixRustPackage {
    inherit pkgs;
    pname = "onix-apple-vault";
    crate = "onix-darwin-ctl";
    version = "0.1.0";
    cargoBuildFlags = [ "--bin" "onix-apple-vault" ];

    nativeBuildInputs = [
      pkgs.makeWrapper
    ];

    postInstall = ''
      wrapProgram "$out/bin/onix-apple-vault" \
        --prefix PATH : "${lib.makeBinPath [ hakios-apfs-tools apfsFuse ]}"
    '';

    meta = {
      description = "Onix Darwin BYO Apple asset vault verifier, IPA inspector, and rootless APFS subprocess CLI";
      license = lib.licenses.asl20;
      platforms = lib.platforms.linux;
      mainProgram = "onix-apple-vault";
    };
  };
in
lib.optionalAttrs isLinux {
  inherit
    hakios-apfs-tools
    hakios-loader-efi
    hakios-metal-tests
    onix-apple-vault
    ;
}
