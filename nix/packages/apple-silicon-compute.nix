# SPDX-License-Identifier: Apache-2.0
# Declarative open-source Apple Silicon compute Vulkan ICDs & ANE tools (aarch64-linux).
# Zero proprietary Apple binaries: MIT / BSD-3-Clause / GPL-2.0 open-source drivers only.
{ pkgs, system, onixDarwinLib }:

let
  inherit (pkgs) lib;
  isAarch64Linux = system == "aarch64-linux";

  omarchyRepo = "https://pkgs.omarchy.org/edge/aarch64";

  # Stage 1 (zero-reboot on linux-asahi 7.3.x): private Honeykrisp VK_KHR_cooperative_matrix ICD
  # Verified on Apple M2 Ultra (G14D B1): 7.26x BF16 GEMM (2.09 -> 15.17 TFLOPS), 3.04x FP16 (5.43 -> 16.50 TFLOPS).
  omarchyMlxVulkanIcd = pkgs.stdenvNoCC.mkDerivation {
    pname = "omarchy-mlx-vulkan-icd";
    version = "0.7.40-5";
    src = pkgs.fetchurl {
      url = "${omarchyRepo}/omarchy-mlx-vulkan-0.7.40-5-aarch64.pkg.tar.zst";
      sha256 = "a1ed1771880d4568c3af124a77157ebb2e89265e40e85460eb0d56476b113562";
    };
    nativeBuildInputs = [
      pkgs.zstd
      pkgs.autoPatchelfHook
    ];
    buildInputs = [
      pkgs.stdenv.cc.cc.lib
      pkgs.expat
      pkgs.libdrm
      pkgs.elfutils
      pkgs.llvmPackages_21.libllvm.lib
      pkgs.spirv-tools.lib
      pkgs.systemdLibs
      pkgs.zlib
      pkgs.zstd
    ];
    dontUnpack = true;
    installPhase = ''
      runHook preInstall
      mkdir -p work "$out/lib" "$out/share/vulkan/icd.d"
      tar --zstd -xf "$src" -C work
      install -m0755 work/usr/lib/omarchy-mlx/vulkan/libvulkan_asahi.so "$out/lib/libvulkan_asahi.so"
      install -m0444 work/usr/lib/omarchy-mlx/vulkan/mesa-git-sha "$out/lib/mesa-git-sha"
      ln -s ${pkgs.spirv-tools.lib}/lib/libSPIRV-Tools-shared.so "$out/lib/libSPIRV-Tools.so"
      cat > "$out/share/vulkan/icd.d/omarchy_coopmat_icd.aarch64.json" <<EOF
      {
        "ICD": {
          "api_version": "1.4.362",
          "library_arch": "64",
          "library_path": "$out/lib/libvulkan_asahi.so"
        },
        "file_format_version": "1.0.1"
      }
      EOF
      runHook postInstall
    '';
    preFixup = ''
      addAutoPatchelfSearchPath "$out/lib"
    '';
    meta = {
      description = "Private Honeykrisp VK_KHR_cooperative_matrix ICD (Mesa 26.3-devel 439dc032d7) for linux-asahi";
      license = lib.licenses.mit;
      platforms = [ "aarch64-linux" ];
    };
  };

  # Stage 2 (requires linux-aurora / drm/aurora): Borealis 27.0-devel ICD with
  # VK_KHR_cooperative_matrix, VK_EXT_shader_float8, VK_NV_cooperative_matrix2,
  # 4 GiB maxStorageBufferRange (UINT32_MAX) on G14D, and UMA heap_memory_percent support.
  vulkanAuroraBorealisIcd = pkgs.stdenvNoCC.mkDerivation {
    pname = "vulkan-aurora-borealis-icd";
    version = "27.0.0-devel-d3ab9bb2a0";
    src = pkgs.fetchurl {
      url = "${omarchyRepo}/vulkan-aurora-1%3A27.0.0_devel.20261220.243657.d3ab9bb2a08-3-aarch64.pkg.tar.zst";
      sha256 = "6515134dc43a7976983a8b16355f7aeebb80068f96975eeeeda98e6324ca3cbc";
    };
    nativeBuildInputs = [
      pkgs.zstd
      pkgs.autoPatchelfHook
    ];
    buildInputs = [
      pkgs.stdenv.cc.cc.lib
      pkgs.expat
      pkgs.libdrm
      pkgs.libdisplay-info
      pkgs.xorg.libX11
      pkgs.xorg.libxcb
      pkgs.xorg.libxshmfence
      pkgs.xorg.xcbutilkeysyms
      pkgs.systemdLibs
      pkgs.wayland
      pkgs.zlib
      pkgs.zstd
    ];
    dontUnpack = true;
    installPhase = ''
      runHook preInstall
      mkdir -p work "$out/lib" "$out/share/vulkan/icd.d" "$out/share/drirc.d"
      tar --zstd -xf "$src" -C work
      install -m0755 work/usr/lib/libvulkan_aurora.so "$out/lib/libvulkan_aurora.so"
      cat > "$out/share/vulkan/icd.d/aurora_borealis_icd.aarch64.json" <<EOF
      {
        "ICD": {
          "api_version": "1.4.370",
          "library_arch": "64",
          "library_path": "$out/lib/libvulkan_aurora.so"
        },
        "file_format_version": "1.0.1"
      }
      EOF
      cat > "$out/share/drirc.d/99-onix-borealis-uma-90.conf" <<'EOF'
      <?xml version="1.0"?>
      <driconf>
        <device driver="hk">
          <application name="OnixOS Apple Silicon Compute" executable="python3.14">
            <option name="heap_memory_percent" value="90" />
          </application>
          <application name="OnixOS MLX Serve" executable="mac-pro-mlx-serve">
            <option name="heap_memory_percent" value="90" />
          </application>
        </device>
      </driconf>
      EOF
      runHook postInstall
    '';
    meta = {
      description = "Aurora Borealis 27.0-devel Vulkan ICD (CoopMat + FP8 + 4 GiB SSBO + UMA heap_memory_percent)";
      license = lib.licenses.mit;
      platforms = [ "aarch64-linux" ];
    };
  };

  # Open-source Apple Neural Engine tooling & overlays (omarchy-ane 0.5.14, M1/M2/M2 Ultra t6022).
  omarchyAneTools = pkgs.stdenvNoCC.mkDerivation {
    pname = "omarchy-ane-tools";
    version = "0.5.14-1";
    src = pkgs.fetchurl {
      url = "${omarchyRepo}/omarchy-ane-0.5.14-1-aarch64.pkg.tar.zst";
      sha256 = "0a5414923e8aa820b273f3d89497c5d9d235d075ec8d01a1540464f9ea5d8481";
    };
    nativeBuildInputs = [ pkgs.zstd ];
    dontUnpack = true;
    installPhase = ''
      runHook preInstall
      mkdir -p "$out"
      tar --zstd -xf "$src" -C "$out" --exclude='.PKGINFO' --exclude='.MTREE' --exclude='.BUILDINFO' --exclude='.INSTALL'
      runHook postInstall
    '';
    meta = {
      description = "Open-source Apple Neural Engine tools and device-tree overlays for M1/M2 Linux";
      license = lib.licenses.mit;
      platforms = [ "aarch64-linux" ];
    };
  };
in
lib.optionalAttrs isAarch64Linux {
  omarchy-mlx-vulkan-icd = omarchyMlxVulkanIcd;
  vulkan-aurora-borealis-icd = vulkanAuroraBorealisIcd;
  omarchy-ane-tools = omarchyAneTools;
}
