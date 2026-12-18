# SPDX-License-Identifier: Apache-2.0
# Pure-source Nix derivations for the open-source Linux components of
# `x86sim/x86sim` v0.9.0 (`fbcf2e690e50da538c3b9b91f040323312a39983`).
#
# Full provenance audit: `docs/x86sim-source-audit.md`.
#
# Summary of what builds purely from source in the Nix sandbox (zero Apple SDKs,
# zero prebuilt binaries):
#   - `x86sim-mtlvk`      (GPL-2.0-or-later OR LGPL-3.0-or-later): Rust VKMTL -> Vulkan renderer
#   - `x86sim-arm64jit`   (GPL-3.0-or-later; 0BSD dynarmic, Apache-2.0 astcenc, BSD-3 lzfse):
#                         C++20/C/ASM `libarm64jit.so` + `a64hugecopy`
#   - `x86sim-launcher`   (GPL-3.0-or-later): 8 Rust host/control binaries (`x86sim-aot`,
#                         `x86sim-mcp`, `x86sim-dev`, `x86sim-ax`, `x86sim-serve`,
#                         `x86sim-pool`, `x86sim-devapp`, `x86sim-account`)
#   - `x86sim-cli-daemons`(GPL-3.0-or-later): pure-source `cli/`, `fmrelay`, `hostnet`, `mdnsd`
#   - `x86sim-from-source`(GPL-3.0-or-later): unified pure-source Linux component bundle
#
# What remains in the wrapped `x86sim` v0.9.0 AppImage (`nix/packages/x86sim.nix`):
#   - `external/darling` (~500 nested submodules, fixed `/opt/x86sim/darling` prefix,
#     setuid root system mode) + `host/arm64host`
#   - `host/*/arm64*` simulator-side Mach-O shims (open-source C/Obj-C in `host/`,
#     but from-scratch rebuild requires Apple `MacOSX.sdk` + `iPhoneSimulator.sdk`
#     which `LICENSES/FIREWALL.md` forbids fetching in Nix derivations).
{ pkgs
, system
, onixDarwinLib
, metal2vulkanPackages ? import ./metal2vulkan.nix { inherit pkgs system onixDarwinLib; }
}:

let
  inherit (pkgs) lib;
  isX86_64Linux = system == "x86_64-linux";

  metal2vulkan = metal2vulkanPackages.metal2vulkan;
  metal2vulkanEnv = metal2vulkanPackages.metal2vulkan-env;
  metal2vulkanProbe = metal2vulkanPackages.metal2vulkan-probe;
  vulkanIcdProbeShell = metal2vulkan.passthru.vulkanIcdProbeShell;

  pinnedX86simTag = "v0.9.0";
  pinnedX86simRev = "fbcf2e690e50da538c3b9b91f040323312a39983";
  pinnedX86simHash = "sha256-N3gaZGGpihrrMCa+T0lTvjSw5etzuxNCL0zHsi91CVo=";

  # Upstream x86sim v0.9.0 submodule `external/metal2vulkan` (x86sim/metal2vulkan@633ffbad).
  # Note: x86sim's `linux/mtlvk` links the x86sim branch of metal2vulkan (which adds
  # viewport depth-range clamping and Result-returning set_viewport on top of steelbrain's
  # metal2vulkan lineage shared with YahiaAngelo/metal2vulkan@6adfad10).
  pinnedX86simMetal2VulkanRev = "633ffbad4ec5a3c7e9156a8b911c5cdd4d9d3569";
  pinnedX86simMetal2VulkanHash = "sha256-7GxvG8hEIHNq3fHfEmeP89tBLKj8IIBNxQx9GXatzIU=";

  # Upstream x86sim v0.9.0 submodule `external/dynarmic` (with its 9 HTTPS submodules).
  pinnedDynarmicRev = "53ad953b0c2dea2f4429dcc21097d7490fdcbf6d";
  pinnedDynarmicHash = "sha256-n69K5fO2/dWGH5U29GBMQfsTZqMoAPmxfMqJjNMNgAI=";

  x86simSrc = pkgs.fetchFromGitHub {
    owner = "x86sim";
    repo = "x86sim";
    rev = pinnedX86simRev;
    hash = pinnedX86simHash;
  };

  x86simMetal2VulkanSrc = pkgs.fetchFromGitHub {
    owner = "x86sim";
    repo = "metal2vulkan";
    rev = pinnedX86simMetal2VulkanRev;
    hash = pinnedX86simMetal2VulkanHash;
  };

  x86simDynarmicSrc = pkgs.fetchFromGitHub {
    owner = "x86sim";
    repo = "dynarmic";
    rev = pinnedDynarmicRev;
    fetchSubmodules = true;
    hash = pinnedDynarmicHash;
  };

  # 1. Pure-source `x86sim-mtlvk` (GPL-2.0-or-later OR LGPL-3.0-or-later)
  x86sim-mtlvk = pkgs.rustPlatform.buildRustPackage {
    pname = "x86sim-mtlvk";
    version = "0.9.0-src-${builtins.substring 0 7 pinnedX86simRev}";
    src = x86simSrc;

    # Keep full unpacked tree so `../../external/metal2vulkan/crates/...` resolves verbatim.
    buildAndTestSubdir = "linux/mtlvk";

    cargoLock = {
      lockFile = "${x86simSrc}/linux/mtlvk/Cargo.lock";
    };

    nativeBuildInputs = [
      pkgs.makeWrapper
      pkgs.python3
    ];

    postUnpack = ''
      rm -rf "$sourceRoot/external/metal2vulkan"
      cp -r ${x86simMetal2VulkanSrc} "$sourceRoot/external/metal2vulkan"
      chmod -R u+w "$sourceRoot/external/metal2vulkan"
      rm -f "$sourceRoot/external/metal2vulkan/.cargo/config.toml"
      # cargoSetupHook expects Cargo.lock at sourceRoot if cargoRoot is unset;
      # set cargoRoot = "linux/mtlvk" via postPatch copy or cargoRoot below.
    '';

    cargoRoot = "linux/mtlvk";

    doCheck = false;

    postInstall = ''
      mkdir -p "$out/share/doc/x86sim-mtlvk"
      cp LICENSE NOTICE "$out/share/doc/x86sim-mtlvk/"
      if [ -f external/metal2vulkan/LICENSE ]; then
        cp external/metal2vulkan/LICENSE "$out/share/doc/x86sim-mtlvk/metal2vulkan-LICENSE"
      fi
      if [ -x "$out/bin/mtlvk" ]; then
        wrapProgram "$out/bin/mtlvk" \
          --prefix LD_LIBRARY_PATH : "${pkgs.vulkan-loader}/lib" \
          --run ${lib.escapeShellArg vulkanIcdProbeShell}
      fi
    '';

    passthru = {
      upstreamRev = pinnedX86simRev;
      x86simMetal2VulkanRev = pinnedX86simMetal2VulkanRev;
      inherit metal2vulkan metal2vulkanEnv metal2vulkanProbe;
    };

    meta = {
      description = "Pure-source x86Sim Linux Metal-to-Vulkan renderer (VKMTL -> metal2vulkan-runtime)";
      homepage = "https://github.com/x86sim/x86sim";
      license = with lib.licenses; [ gpl2Plus lgpl3Plus ];
      platforms = [ "x86_64-linux" ];
      mainProgram = "mtlvk";
    };
  };

  # 2. Pure-source `x86sim-arm64jit` (GPL-3.0-or-later; dynarmic 0BSD, astcenc Apache-2.0, lzfse BSD-3)
  x86sim-arm64jit = pkgs.llvmPackages.stdenv.mkDerivation {
    pname = "x86sim-arm64jit";
    version = "0.9.0-src-${builtins.substring 0 7 pinnedX86simRev}";
    src = x86simSrc;

    nativeBuildInputs = [
      pkgs.cmake
      pkgs.ninja
      pkgs.llvmPackages.lld
    ];

    buildInputs = [
      pkgs.boost
    ];

    postUnpack = ''
      rm -rf "$sourceRoot/external/dynarmic"
      cp -r ${x86simDynarmicSrc} "$sourceRoot/external/dynarmic"
      chmod -R u+w "$sourceRoot/external/dynarmic"
    '';

    postPatch = ''
      # On NixOS, link dynamically against Nix-managed libstdc++/libgcc_s (RPATH)
      # rather than static libstdc++.a which is not provided in standard Nix stdenv.
      substituteInPlace linux/arm64jit/CMakeLists.txt \
        --replace-fail "-static-libstdc++ -static-libgcc -Wl,--no-undefined" "-Wl,--no-undefined"
    '';

    cmakeDir = "../linux/arm64jit";
    cmakeFlags = [
      "-DCMAKE_BUILD_TYPE=Release"
      "-DX86SIM_JIT_LTO=OFF"
      "-DDYNARMIC_USE_PRECOMPILED_HEADERS=OFF"
    ];

    ninjaFlags = [ "arm64jit" "a64hugecopy" ];

    installPhase = ''
      runHook preInstall
      mkdir -p "$out/lib" "$out/bin" "$out/share/doc/x86sim-arm64jit"
      install -m 0755 libarm64jit.so "$out/lib/libarm64jit.so"
      install -m 0755 a64hugecopy "$out/bin/a64hugecopy"
      cp ../LICENSE ../NOTICE "$out/share/doc/x86sim-arm64jit/"
      cp ../external/dynarmic/LICENSE.txt "$out/share/doc/x86sim-arm64jit/dynarmic-LICENSE.txt"
      if [ -f ../linux/arm64jit/third_party/astcenc/LICENSE.txt ]; then
        cp ../linux/arm64jit/third_party/astcenc/LICENSE.txt "$out/share/doc/x86sim-arm64jit/astcenc-LICENSE.txt"
      fi
      if [ -f ../linux/arm64jit/third_party/lzfse/LICENSE ]; then
        cp ../linux/arm64jit/third_party/lzfse/LICENSE "$out/share/doc/x86sim-arm64jit/lzfse-LICENSE"
      fi
      runHook postInstall
    '';

    passthru = {
      upstreamRev = pinnedX86simRev;
      dynarmicRev = pinnedDynarmicRev;
    };

    meta = {
      description = "Pure-source x86Sim ARM64 JIT/AOT translator (libarm64jit.so + a64hugecopy over dynarmic)";
      homepage = "https://github.com/x86sim/x86sim";
      license = lib.licenses.gpl3Plus;
      platforms = [ "x86_64-linux" ];
    };
  };

  # 3. Pure-source `x86sim-launcher` (GPL-3.0-or-later): 8 Rust host/control binaries
  x86sim-launcher = pkgs.rustPlatform.buildRustPackage {
    pname = "x86sim-launcher";
    version = "0.9.0-src-${builtins.substring 0 7 pinnedX86simRev}";
    src = x86simSrc;

    cargoRoot = "tools/launcher";
    buildAndTestSubdir = "tools/launcher";

    cargoLock = {
      lockFile = "${x86simSrc}/tools/launcher/Cargo.lock";
    };

    dontUseCmakeConfigure = true;

    nativeBuildInputs = [
      pkgs.cmake
      pkgs.nasm
      pkgs.pkg-config
    ];

    buildInputs = [
      pkgs.libopus
    ];

    postPatch = ''
      # Link Nix-managed libopus via pkg-config rather than audiopus_sys's bundled
      # CMake static build (which installs into lib64 on NixOS while build.rs searches lib).
      substituteInPlace tools/launcher/core/Cargo.toml \
        --replace-fail 'audiopus_sys = { version = "0.2", features = ["static"] }' \
                       'audiopus_sys = { version = "0.2", features = ["dynamic"] }'
      rm -f tools/launcher/.cargo/config.toml
    '';

    doCheck = false;

    postInstall = ''
      mkdir -p "$out/share/doc/x86sim-launcher"
      cp LICENSE NOTICE "$out/share/doc/x86sim-launcher/"
    '';

    passthru = {
      upstreamRev = pinnedX86simRev;
      binaries = [
        "x86sim-aot"
        "x86sim-mcp"
        "x86sim-dev"
        "x86sim-ax"
        "x86sim-serve"
        "x86sim-pool"
        "x86sim-devapp"
        "x86sim-account"
      ];
    };

    meta = {
      description = "Pure-source x86Sim Rust launcher and control binaries (aot, mcp, ax, dev, serve, pool, devapp, account)";
      homepage = "https://github.com/x86sim/x86sim";
      license = lib.licenses.gpl3Plus;
      platforms = [ "x86_64-linux" ];
      mainProgram = "x86sim-mcp";
    };
  };

  # 4. Pure-source `x86sim-cli-daemons` (GPL-3.0-or-later): CLI scripts + Python daemons
  #    (zero prebuilt Mach-O files from `host/` are copied).
  x86sim-cli-daemons = pkgs.stdenvNoCC.mkDerivation {
    pname = "x86sim-cli-daemons";
    version = "0.9.0-src-${builtins.substring 0 7 pinnedX86simRev}";
    src = x86simSrc;

    nativeBuildInputs = [
      pkgs.bash
      pkgs.makeWrapper
      pkgs.python3
    ];

    dontBuild = true;

    installPhase = ''
      runHook preInstall
      mkdir -p "$out/bin" "$out/share/x86sim-src/linux" "$out/share/x86sim-src/tools" "$out/share/doc/x86sim-cli-daemons"
      cp -r cli "$out/share/x86sim-src/"
      cp -r linux/fmrelay linux/hostnet linux/mdnsd "$out/share/x86sim-src/linux/"
      cp -r tools/debug tools/runtime tools/devicetypes tools/devicemodels "$out/share/x86sim-src/tools/"
      cp LICENSE NOTICE "$out/share/doc/x86sim-cli-daemons/"

      # Build-time syntax verification for pure-source shell & Python daemons
      bash -n "$out/share/x86sim-src/cli/x86sim"
      bash -n "$out/share/x86sim-src/cli/lib/config.sh"
      python3 -m py_compile \
        "$out/share/x86sim-src/linux/fmrelay/fmrelay.py" \
        "$out/share/x86sim-src/linux/hostnet/hostnet.py" \
        "$out/share/x86sim-src/linux/mdnsd/mdnsresponder.py"

      makeWrapper "${pkgs.python3}/bin/python3" "$out/bin/x86sim-fmrelay" \
        --add-flags "$out/share/x86sim-src/linux/fmrelay/fmrelay.py"
      makeWrapper "${pkgs.python3}/bin/python3" "$out/bin/x86sim-hostnet" \
        --add-flags "$out/share/x86sim-src/linux/hostnet/hostnet.py"
      makeWrapper "${pkgs.python3}/bin/python3" "$out/bin/x86sim-mdnsd" \
        --add-flags "$out/share/x86sim-src/linux/mdnsd/mdnsresponder.py"
      runHook postInstall
    '';

    passthru = {
      upstreamRev = pinnedX86simRev;
    };

    meta = {
      description = "Pure-source x86Sim Linux CLI scripts and Python host daemons (fmrelay, hostnet, mdnsd)";
      homepage = "https://github.com/x86sim/x86sim";
      license = lib.licenses.gpl3Plus;
      platforms = [ "x86_64-linux" ];
    };
  };

  provenanceJson = pkgs.writeText "x86sim-source-provenance.json" (builtins.toJSON {
    schema = "onix-x86sim-source-provenance-v1";
    upstream_repo = "https://github.com/x86sim/x86sim";
    upstream_tag = pinnedX86simTag;
    upstream_rev = pinnedX86simRev;
    license = "GPL-3.0-or-later";
    built_from_source = [
      { name = "x86sim-mtlvk"; license = "GPL-2.0-or-later OR LGPL-3.0-or-later"; artifacts = [ "bin/mtlvk" ]; }
      { name = "x86sim-arm64jit"; license = "GPL-3.0-or-later"; artifacts = [ "lib/libarm64jit.so" "bin/a64hugecopy" ]; }
      { name = "x86sim-launcher"; license = "GPL-3.0-or-later"; artifacts = x86sim-launcher.passthru.binaries; }
      { name = "x86sim-cli-daemons"; license = "GPL-3.0-or-later"; artifacts = [ "bin/x86sim-fmrelay" "bin/x86sim-hostnet" "bin/x86sim-mdnsd" ]; }
    ];
    delegated_to_wrapped_appimage = [
      {
        component = "external/darling + host/arm64host";
        reason = "500+ nested Darling submodules with fixed /opt/x86sim/darling prefix and setuid system-mode installer";
      }
      {
        component = "host/*/arm64* Mach-O simulator shims (70 OSS source files, 97 Mach-O binaries)";
        reason = "From-scratch rebuild (`make sdks && make mac`) requires Apple MacOSX.sdk + iPhoneSimulator.sdk, forbidden in Nix derivations by LICENSES/FIREWALL.md";
      }
    ];
    shared_metal2vulkan_rev = metal2vulkan.passthru.upstreamRev;
    x86sim_metal2vulkan_submodule_rev = pinnedX86simMetal2VulkanRev;
    zero_apple_binaries = true;
  });

  # 5. Aggregate `x86sim-from-source` package
  x86sim-from-source = pkgs.symlinkJoin {
    name = "x86sim-from-source-0.9.0-${builtins.substring 0 7 pinnedX86simRev}";
    paths = [
      x86sim-mtlvk
      x86sim-arm64jit
      x86sim-launcher
      x86sim-cli-daemons
    ];

    postBuild = ''
      mkdir -p "$out/share/x86sim"
      cp ${provenanceJson} "$out/share/x86sim/source-provenance.json"
    '';

    passthru = {
      upstreamTag = pinnedX86simTag;
      upstreamRev = pinnedX86simRev;
      inherit
        metal2vulkan
        metal2vulkanEnv
        metal2vulkanProbe
        x86sim-mtlvk
        x86sim-arm64jit
        x86sim-launcher
        x86sim-cli-daemons
        provenanceJson
        ;
    };

    meta = {
      description = "Pure-source Linux components of x86Sim v0.9.0 (mtlvk, libarm64jit.so, 8 launcher binaries, host daemons; zero Apple SDKs or prebuilt binaries)";
      homepage = "https://github.com/x86sim/x86sim";
      license = lib.licenses.gpl3Plus;
      platforms = [ "x86_64-linux" ];
    };
  };
in
lib.optionalAttrs isX86_64Linux {
  inherit
    x86sim-mtlvk
    x86sim-arm64jit
    x86sim-launcher
    x86sim-cli-daemons
    x86sim-from-source
    ;
}
