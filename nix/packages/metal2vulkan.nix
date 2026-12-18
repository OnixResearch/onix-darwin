# SPDX-License-Identifier: Apache-2.0
# Canonical shared `metal2vulkan` GPU translation layer for onix-darwin.
#
# Converges `metal2vulkan` as a single-source GPU translation & Vulkan ICD
# environment layer shared across:
#   - `vphone`   (`reims-vgpu` + `qemu-vphone`, x86_64-linux & aarch64-linux)
#   - `xnulinux` (`xnudrmd` / Venus host Vulkan metadata, aarch64-linux & x86_64-linux)
#   - `x86sim`   (`x86sim` + `x86sim-mtlvk`, x86_64-linux)
#
# Strict License Firewall (`LICENSES/FIREWALL.md`):
#   - `metal2vulkan`:       GPL-2.0-or-later OR LGPL-3.0-or-later (YahiaAngelo/metal2vulkan)
#   - `metal2vulkan-probe`: Apache-2.0 standalone Vulkan ICD & capability probe (zero GPL linkage)
#   - `metal2vulkan-env`:   Apache-2.0 standalone ICD wrapper CLI (zero GPL linkage)
#
# Zero proprietary Apple binaries are fetched or stored.
{ pkgs, system, onixDarwinLib }:

let
  inherit (pkgs) lib;
  isLinux = pkgs.stdenv.hostPlatform.isLinux;
  isAarch64 = pkgs.stdenv.hostPlatform.isAarch64;
  linuxArch = pkgs.stdenv.hostPlatform.linuxArch;
  mesaLavapipeDir = "${pkgs.mesa}/share/vulkan/icd.d";

  pinnedMetal2VulkanRev = "6adfad109541dcfe2a103569eabdfb34bc7c4cf0";
  pinnedMetal2VulkanHash = "sha256-07uYQdRbw0MnQSrIOBzQ9B8k/k3fxn00bxd+2TqJo4Q=";
  cargoLockFile = ./metal2vulkan-Cargo.lock;

  metal2vulkanSrc = pkgs.fetchFromGitHub {
    owner = "YahiaAngelo";
    repo = "metal2vulkan";
    rev = pinnedMetal2VulkanRev;
    hash = pinnedMetal2VulkanHash;
  };

  # Strip nightly-only Cargo config keys ([unstable], profile-rustflags, -Zthreads=0,
  # -Zuse-sync-unwind, rustc-wrapper) while preserving stable flags such as
  # aarch64 +lse,+rcpc and Cargo vendor config appended by cargoSetupHook.
  stripNightlyCargoConfig = pkgs.writeText "strip-nightly-cargo-config.py" ''
    import re, sys

    path = sys.argv[1]
    keep_aarch64_features = len(sys.argv) > 2 and sys.argv[2] == "aarch64"

    with open(path, "r", encoding="utf-8") as f:
        text = f.read()

    # Remove sections [unstable], [profile.dev], [profile.release], [build] (rustc-wrapper)
    lines = text.splitlines(keepends=True)
    out = []
    skip_section = False
    for line in lines:
        m = re.match(r"^\s*\[([^\]]+)\]\s*$", line)
        if m:
            sec = m.group(1).strip()
            skip_section = sec in ("unstable", "profile.dev", "profile.release", "build")
        if not skip_section:
            out.append(line)

    result = "".join(out)
    if keep_aarch64_features and "[target.aarch64-unknown-linux-gnu]" not in result:
        result += '\n[target.aarch64-unknown-linux-gnu]\nrustflags = ["-C", "target-feature=+lse,+rcpc"]\n'

    with open(path, "w", encoding="utf-8") as f:
        f.write(result)
  '';

  # Canonical capability descriptor matching `lib/metal2vulkan.ncl` (`Metal2VulkanConfig`).
  capabilities = {
    schema = "onix-metal2vulkan-capabilities-v1";
    upstream_repo = "https://github.com/YahiaAngelo/metal2vulkan";
    upstream_rev = pinnedMetal2VulkanRev;
    license = "GPL-2.0-or-later OR LGPL-3.0-or-later";
    vulkan_min_version = "1.3";
    require_astc_ldr = true;
    require_etc2 = true;
    supported_icd_profiles = [ "radv" "nvidia" "lavapipe" "moltenvk" ];
    consumers = [ "vphone" "xnulinux" "x86sim" ];
  };

  capabilitiesJson = pkgs.writeText "metal2vulkan-capabilities.json" (builtins.toJSON capabilities);

  # Pure POSIX shell snippet for runtime Vulkan ICD selection across RADV,
  # NVIDIA (x86_64 + GB10 aarch64), Intel ANV, and Mesa Lavapipe.
  # Respects explicit VK_DRIVER_FILES / VK_ICD_FILENAMES and optional
  # ONIX_METAL2VULKAN_ICD={auto,radv,nvidia,lavapipe}.
  mkVulkanIcdProbeShell =
    { allowLavapipeFallback ? true }:
    ''
      if [ -z "''${VK_DRIVER_FILES:-}" ] && [ -z "''${VK_ICD_FILENAMES:-}" ]; then
        _m2v_profile="''${ONIX_METAL2VULKAN_ICD:-auto}"
        _m2v_candidates=""
        case "$_m2v_profile" in
          nvidia)
            _m2v_candidates="/run/opengl-driver/share/vulkan/icd.d/nvidia_icd.json /run/opengl-driver/share/vulkan/icd.d/nvidia_icd.x86_64.json /run/opengl-driver/share/vulkan/icd.d/nvidia_icd.aarch64.json /etc/vulkan/icd.d/nvidia_icd.json /usr/share/vulkan/icd.d/nvidia_icd.json"
            ;;
          radv)
            _m2v_candidates="/run/opengl-driver/share/vulkan/icd.d/radeon_icd.x86_64.json /run/opengl-driver/share/vulkan/icd.d/radeon_icd.aarch64.json /run/opengl-driver/share/vulkan/icd.d/radeon_icd.json /usr/share/vulkan/icd.d/radeon_icd.x86_64.json /usr/share/vulkan/icd.d/radeon_icd.aarch64.json"
            ;;
          lavapipe)
            _m2v_candidates="${mesaLavapipeDir}/lvp_icd.${linuxArch}.json ${mesaLavapipeDir}/lvp_icd.x86_64.json ${mesaLavapipeDir}/lvp_icd.aarch64.json /run/opengl-driver/share/vulkan/icd.d/lvp_icd.${linuxArch}.json /usr/share/vulkan/icd.d/lvp_icd.${linuxArch}.json"
            ;;
          *)
            _m2v_candidates="/run/opengl-driver/share/vulkan/icd.d/nvidia_icd.json /run/opengl-driver/share/vulkan/icd.d/nvidia_icd.x86_64.json /run/opengl-driver/share/vulkan/icd.d/nvidia_icd.aarch64.json /run/opengl-driver/share/vulkan/icd.d/radeon_icd.x86_64.json /run/opengl-driver/share/vulkan/icd.d/radeon_icd.aarch64.json /run/opengl-driver/share/vulkan/icd.d/intel_icd.x86_64.json"
            ${lib.optionalString allowLavapipeFallback ''
            _m2v_candidates="$_m2v_candidates ${mesaLavapipeDir}/lvp_icd.${linuxArch}.json ${mesaLavapipeDir}/lvp_icd.x86_64.json ${mesaLavapipeDir}/lvp_icd.aarch64.json"
            ''}
            ;;
        esac
        for _icd in $_m2v_candidates; do
          if [ -f "$_icd" ]; then
            export VK_DRIVER_FILES="$_icd"
            export VK_ICD_FILENAMES="$_icd"
            break
          fi
        done
      fi
    '';

  vulkanIcdProbeShell = mkVulkanIcdProbeShell { allowLavapipeFallback = true; };

  # Standalone Apache-2.0 Vulkan capability & ICD probe (zero GPL linkage).
  metal2vulkan-probe = pkgs.stdenvNoCC.mkDerivation {
    pname = "metal2vulkan-probe";
    version = "0.1.0";
    dontUnpack = true;
    dontBuild = true;

    nativeBuildInputs = [ pkgs.makeWrapper ];

    installPhase = ''
      runHook preInstall
      mkdir -p "$out/bin" "$out/share/metal2vulkan"
      cp ${capabilitiesJson} "$out/share/metal2vulkan/capabilities.json"

      cat > "$out/bin/metal2vulkan-probe" <<'PYEOF'
#!${pkgs.python3}/bin/python3
# SPDX-License-Identifier: Apache-2.0
"""Vulkan ICD discovery and metal2vulkan host capability descriptor probe.

Emits JSON compatible with `lib/metal2vulkan.ncl` (`Metal2VulkanConfig`) and
supports RADV, NVIDIA (x86_64 + GB10 aarch64), Mesa Lavapipe, and MoltenVK.
"""
import argparse
import glob
import json
import os
import platform
import shutil
import subprocess
import sys

DEFAULT_CAPABILITIES_PATH = "@CAPABILITIES_JSON@"
MESA_LAVAPIPE_DIR = "@MESA_LAVAPIPE_DIR@"
VULKAN_LOADER_LIB = "@VULKAN_LOADER_LIB@"

PROFILE_PATTERNS = {
    "nvidia": ("nvidia_icd*.json",),
    "radv": ("radeon_icd*.json",),
    "lavapipe": ("lvp_icd*.json",),
    "moltenvk": ("MoltenVK_icd*.json", "moltenvk_icd*.json"),
}

DEFAULT_ICD_DIRS = [
    "/run/opengl-driver/share/vulkan/icd.d",
    "/etc/vulkan/icd.d",
    "/usr/share/vulkan/icd.d",
    MESA_LAVAPIPE_DIR,
]


def classify_icd(path: str) -> str:
    base = os.path.basename(path).lower()
    if "nvidia" in base:
        return "nvidia"
    if "radeon" in base or "radv" in base:
        return "radv"
    if "lvp" in base or "lavapipe" in base:
        return "lavapipe"
    if "moltenvk" in base:
        return "moltenvk"
    return "unknown"


def discover_icds(search_dirs):
    found = []
    seen = set()
    for d in search_dirs:
        if not d or not os.path.isdir(d):
            continue
        for p in sorted(glob.glob(os.path.join(d, "*.json"))):
            rp = os.path.realpath(p)
            if rp in seen:
                continue
            seen.add(rp)
            found.append({
                "path": p,
                "profile": classify_icd(p),
            })
    return found


def select_icd(detected, requested_profile: str):
    if requested_profile != "auto":
        for entry in detected:
            if entry["profile"] == requested_profile:
                return entry
        return None
    for pref in ("nvidia", "radv", "moltenvk", "lavapipe"):
        for entry in detected:
            if entry["profile"] == pref:
                return entry
    return detected[0] if detected else None


def probe_vulkaninfo(icd_path):
    vkinfo = shutil.which("vulkaninfo")
    if not vkinfo:
        return {"available": False, "summary": None}
    env = os.environ.copy()
    if icd_path:
        env["VK_DRIVER_FILES"] = icd_path
        env["VK_ICD_FILENAMES"] = icd_path
    try:
        res = subprocess.run(
            [vkinfo, "--summary"],
            env=env,
            capture_output=True,
            text=True,
            timeout=10,
        )
        return {
            "available": True,
            "returncode": res.returncode,
            "summary": (res.stdout or res.stderr).strip()[:4096],
        }
    except Exception as exc:
        return {"available": True, "error": str(exc)}


def main() -> int:
    parser = argparse.ArgumentParser(
        prog="metal2vulkan-probe",
        description="Inspect host Vulkan ICDs and emit metal2vulkan capability descriptors.",
    )
    parser.add_argument(
        "--icd-profile",
        choices=["auto", "radv", "nvidia", "lavapipe", "moltenvk"],
        default=os.environ.get("ONIX_METAL2VULKAN_ICD", "auto"),
        help="Target ICD profile to select (default: auto or $ONIX_METAL2VULKAN_ICD).",
    )
    parser.add_argument(
        "--consumer",
        choices=["shared", "vphone", "xnulinux", "x86sim"],
        default="shared",
        help="Consumer stack label for the emitted descriptor.",
    )
    parser.add_argument(
        "--icd-dir",
        action="append",
        default=[],
        help="Override Vulkan ICD search directory (may be specified multiple times).",
    )
    parser.add_argument(
        "--probe-vulkaninfo",
        action="store_true",
        help="Run vulkaninfo --summary against the selected ICD when vulkaninfo is on PATH.",
    )
    parser.add_argument(
        "--print-env",
        action="store_true",
        help="Emit POSIX sh export lines for VK_DRIVER_FILES, VK_ICD_FILENAMES, and LD_LIBRARY_PATH.",
    )
    parser.add_argument(
        "--json",
        action="store_true",
        help="Emit JSON capability descriptor (default when --print-env is not set).",
    )
    args = parser.parse_args()

    with open(DEFAULT_CAPABILITIES_PATH, "r", encoding="utf-8") as f:
        caps = json.load(f)

    search_dirs = args.icd_dir if args.icd_dir else DEFAULT_ICD_DIRS
    detected = discover_icds(search_dirs)
    selected = select_icd(detected, args.icd_profile)
    effective_profile = (
        selected["profile"]
        if selected and selected["profile"] in ("radv", "nvidia", "lavapipe", "moltenvk")
        else (args.icd_profile if args.icd_profile != "auto" else "lavapipe")
    )

    if args.print_env:
        if selected:
            print(f'export VK_DRIVER_FILES="{selected["path"]}"')
            print(f'export VK_ICD_FILENAMES="{selected["path"]}"')
        print(f'export ONIX_METAL2VULKAN_ICD="{effective_profile}"')
        print(f'export LD_LIBRARY_PATH="{VULKAN_LOADER_LIB}''${{LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}}"')
        return 0

    payload = {
        "schema": caps["schema"],
        "upstream_repo": caps["upstream_repo"],
        "upstream_rev": caps["upstream_rev"],
        "license": caps["license"],
        "vulkan_min_version": caps["vulkan_min_version"],
        "require_astc_ldr": caps["require_astc_ldr"],
        "require_etc2": caps["require_etc2"],
        "icd_profile": effective_profile,
        "consumer_stack": args.consumer,
        "consumers": caps["consumers"],
        "host_arch": platform.machine(),
        "host_system": platform.system().lower(),
        "selected_icd": selected["path"] if selected else None,
        "detected_icds": detected,
        "vulkan_loader_lib": VULKAN_LOADER_LIB,
    }
    if args.probe_vulkaninfo:
        payload["vulkaninfo"] = probe_vulkaninfo(selected["path"] if selected else None)

    print(json.dumps(payload, indent=2, sort_keys=True))
    return 0


if __name__ == "__main__":
    sys.exit(main())
PYEOF

      substituteInPlace "$out/bin/metal2vulkan-probe" \
        --replace-fail "@CAPABILITIES_JSON@" "$out/share/metal2vulkan/capabilities.json" \
        --replace-fail "@MESA_LAVAPIPE_DIR@" "${mesaLavapipeDir}" \
        --replace-fail "@VULKAN_LOADER_LIB@" "${pkgs.vulkan-loader}/lib"
      chmod 0755 "$out/bin/metal2vulkan-probe"
      runHook postInstall
    '';

    passthru = {
      inherit capabilities capabilitiesJson;
    };

    meta = {
      description = "Apache-2.0 Vulkan ICD and capability descriptor probe for shared metal2vulkan convergence";
      license = lib.licenses.asl20;
      platforms = lib.platforms.linux;
      mainProgram = "metal2vulkan-probe";
    };
  };

  # Standalone Apache-2.0 Vulkan ICD environment wrapper CLI (zero GPL linkage).
  metal2vulkan-env = pkgs.stdenvNoCC.mkDerivation {
    pname = "metal2vulkan-env";
    version = "0.1.0";
    dontUnpack = true;
    dontBuild = true;

    installPhase = ''
      runHook preInstall
      mkdir -p "$out/bin"
      cat > "$out/bin/metal2vulkan-env" <<'SHEOF'
#!${pkgs.bash}/bin/bash
# SPDX-License-Identifier: Apache-2.0
# Shared metal2vulkan Vulkan ICD wrapper for vphone, xnulinux, and x86sim.
set -euo pipefail

profile="''${ONIX_METAL2VULKAN_ICD:-auto}"
while [ $# -gt 0 ]; do
  case "$1" in
    --icd-profile)
      profile="$2"
      shift 2
      ;;
    --icd-profile=*)
      profile="''${1#*=}"
      shift
      ;;
    --print-env)
      exec "${metal2vulkan-probe}/bin/metal2vulkan-probe" --icd-profile "$profile" --print-env
      ;;
    --help|-h)
      cat <<USAGE
Usage: metal2vulkan-env [--icd-profile auto|radv|nvidia|lavapipe] [--print-env] -- <command> [args...]
USAGE
      exit 0
      ;;
    --)
      shift
      break
      ;;
    *)
      break
      ;;
  esac
done

export ONIX_METAL2VULKAN_ICD="$profile"
export LD_LIBRARY_PATH="${pkgs.vulkan-loader}/lib''${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
${vulkanIcdProbeShell}

if [ $# -eq 0 ]; then
  echo "VK_DRIVER_FILES=''${VK_DRIVER_FILES:-}"
  echo "VK_ICD_FILENAMES=''${VK_ICD_FILENAMES:-}"
  echo "ONIX_METAL2VULKAN_ICD=''${ONIX_METAL2VULKAN_ICD:-}"
  exit 0
fi

exec "$@"
SHEOF
      chmod 0755 "$out/bin/metal2vulkan-env"
      runHook postInstall
    '';

    passthru = {
      inherit capabilities vulkanIcdProbeShell;
      probe = metal2vulkan-probe;
    };

    meta = {
      description = "Apache-2.0 Vulkan ICD wrapper CLI (RADV / NVIDIA GB10 / Lavapipe) for shared metal2vulkan stacks";
      license = lib.licenses.asl20;
      platforms = lib.platforms.linux;
      mainProgram = "metal2vulkan-env";
    };
  };

  metal2vulkan = pkgs.rustPlatform.buildRustPackage {
    pname = "metal2vulkan";
    version = "0.2.0-vphone-${builtins.substring 0 7 pinnedMetal2VulkanRev}";
    src = metal2vulkanSrc;

    cargoLock = {
      lockFile = cargoLockFile;
    };

    nativeBuildInputs = [
      pkgs.makeWrapper
      pkgs.python3
    ];

    postPatch = ''
      cp ${cargoLockFile} Cargo.lock
      if [ -f .cargo/config.toml ]; then
        python3 ${stripNightlyCargoConfig} .cargo/config.toml ${lib.optionalString isAarch64 "aarch64"}
      fi
    '';

    cargoBuildFlags = [
      "-p"
      "metal2vulkan-air"
      "-p"
      "metal2vulkan"
      "-p"
      "metal2vulkan-runtime"
      "--features"
      "metal2vulkan/cli"
    ];

    doCheck = true;
    cargoTestFlags = [
      "-p"
      "metal2vulkan-air"
      "--lib"
    ];
    # `canon::tests::a_specialization_computes_the_entry_dominator_tree_once`
    # inspects a process-global dominator-tree counter, so run tests serially.
    checkFlags = [
      "--test-threads=1"
    ];

    postInstall = ''
      mkdir -p "$out/share/doc/metal2vulkan" "$out/share/metal2vulkan"
      cp LICENSE "$out/share/doc/metal2vulkan/"
      if [ -d LICENSES ]; then
        cp -r LICENSES "$out/share/doc/metal2vulkan/"
      fi
      cp ${capabilitiesJson} "$out/share/metal2vulkan/capabilities.json"
      if [ -x "$out/bin/metal2vulkan" ]; then
        wrapProgram "$out/bin/metal2vulkan" \
          --prefix LD_LIBRARY_PATH : "${pkgs.vulkan-loader}/lib" \
          --run ${lib.escapeShellArg vulkanIcdProbeShell}
      fi
    '';

    passthru = {
      upstreamRev = pinnedMetal2VulkanRev;
      upstreamHash = pinnedMetal2VulkanHash;
      inherit
        metal2vulkanSrc
        cargoLockFile
        stripNightlyCargoConfig
        vulkanIcdProbeShell
        mkVulkanIcdProbeShell
        capabilities
        capabilitiesJson
        ;
      probe = metal2vulkan-probe;
      env = metal2vulkan-env;
      consumers = [ "vphone" "xnulinux" "x86sim" ];
    };

    meta = {
      description = "Shared Metal AIR to Vulkan SPIR-V translator and runtime converged across vphone, xnulinux, and x86sim";
      homepage = "https://github.com/YahiaAngelo/metal2vulkan";
      license = with lib.licenses; [ gpl2Plus lgpl3Plus ];
      platforms = lib.platforms.linux;
      mainProgram = "metal2vulkan";
    };
  };
in
lib.optionalAttrs isLinux {
  inherit
    metal2vulkan
    metal2vulkan-probe
    metal2vulkan-env
    ;
}
