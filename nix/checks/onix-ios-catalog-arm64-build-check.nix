# SPDX-License-Identifier: Apache-2.0
# Pure-sandbox Zero-Mac arm64-apple-ios17.0-simulator cross-compile check for onix-ios-catalog v0.3.0:
#   - Verifies Apache-2.0 closure firewall: onix-ios-catalog itself has ZERO Nix store references
#     to x86sim, qemu-vphone, clang, or lld (compilers live ONLY in check nativeBuildInputs).
#   - Runs `onix-ios-catalog scaffold-c-gui` to generate a zero-SDK pure-C onix-direct-surface-v1 app.
#   - Runs `onix-ios-catalog build-local --toolchain clang` (and auto) with ZERO Apple SDK on PATH
#     to compile & link a real arm64 PLATFORM_IOSSIMULATOR=7 cryptid==0 Mach-O executable via
#     automatically synthesized clean-room libSystem.B.tbd + clang + ld64.lld.
#   - Independently parses the produced Mach-O binary & Info.plist to confirm CPU_TYPE_ARM64,
#     LC_BUILD_VERSION PLATFORM_IOSSIMULATOR=7, LC_MAIN, /usr/lib/libSystem.B.dylib, and cryptid==0.
{ pkgs, self, system, packages }:

let
  inherit (pkgs) lib;
in
lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
  onix-ios-catalog-arm64-build-check =
    let
      catalogPkg =
        packages.onix-ios-catalog
          or (import ../packages/onix-ios-catalog.nix { inherit pkgs system; }).onix-ios-catalog;
    in
    pkgs.runCommand "onix-darwin-onix-ios-catalog-arm64-build-check"
      {
        nativeBuildInputs = [
          pkgs.file
          pkgs.jq
          pkgs.llvmPackages.clang-unwrapped
          pkgs.llvmPackages.lld
          pkgs.python3
        ];
        exportReferencesGraph = [
          "catalog-arm64-refs"
          catalogPkg
        ];
      }
      ''
        set -euo pipefail

        # 1. Apache-2.0 license, version 0.3.0, --help surface, & strict runtime closure firewall
        test "${catalogPkg.meta.license.spdxId}" = "Apache-2.0"
        test -x "${catalogPkg}/bin/onix-ios-catalog"
        "${catalogPkg}/bin/onix-ios-catalog" --version | grep -q "0.3.0"
        "${catalogPkg}/bin/onix-ios-catalog" --help | grep -q "scaffold-c-gui"

        python3 - "${catalogPkg}" catalog-arm64-refs <<"PYFW"
import os
import sys

pkg_out, graph_path = sys.argv[1:3]
lines = [
    line.strip()
    for line in open(graph_path, "r", encoding="utf-8")
    if line.strip().startswith("/nix/store/")
]
assert lines, "empty exportReferencesGraph for onix-ios-catalog"

forbidden_tokens = ("x86sim", "qemu-vphone", "vphone", "clang", "lld")
for sp in lines:
    if sp == pkg_out:
        continue
    # Inspect the derivation name portion after /nix/store/<32-char-hash>-
    base = os.path.basename(sp)
    drv_name = base[33:].lower() if len(base) > 33 and base[32] == "-" else base.lower()
    for tok in forbidden_tokens:
        assert tok not in drv_name, (
            f"LICENSE/CLOSURE FIREWALL VIOLATION: onix-ios-catalog runtime closure references {sp} (matched {tok!r})"
        )
print(
    f"[PASS] Runtime closure firewall verified for {pkg_out} "
    f"({len(lines)} store paths; ZERO x86sim/qemu-vphone/clang/lld refs)"
)
PYFW

        # 2. Pure-sandbox Zero-Mac scaffold-c-gui + real arm64-apple-ios17.0-simulator build-local
        tmp="$(mktemp -d)"
        trap 'rm -rf "$tmp"' EXIT

        python3 - "${catalogPkg}/bin/onix-ios-catalog" "$tmp" <<"PYTEST"
import json
import os
import plistlib
import struct
import subprocess
import sys

cat_bin, tmp = sys.argv[1:3]


def run_json(args):
    env = os.environ.copy()
    env.pop("X86SIM_DATA", None)
    env.pop("ONIX_IOS_SDK", None)
    proc = subprocess.run(
        [cat_bin, *args],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        env=env,
        check=False,
    )
    if proc.returncode != 0:
        raise AssertionError(
            f"command failed ({proc.returncode}): {args}\nSTDOUT:\n{proc.stdout}\nSTDERR:\n{proc.stderr}"
        )
    doc = json.loads(proc.stdout)
    assert doc.get("ok") is True, f"expected ok=true for {args}, got: {doc}"
    return doc


def verify_real_arm64_sim_macho(path: str):
    assert os.path.isfile(path), f"Mach-O binary missing: {path}"
    assert os.access(path, os.X_OK), f"Mach-O binary not executable: {path}"
    data = open(path, "rb").read()
    assert len(data) >= 4096, f"Mach-O binary unexpectedly small ({len(data)} bytes): {path}"

    MH_MAGIC_64 = 0xFEEDFACF
    CPU_TYPE_ARM64 = 0x0100000C
    MH_EXECUTE = 2
    LC_LOAD_DYLIB = 0x0000000C
    LC_ENCRYPTION_INFO = 0x00000021
    LC_ENCRYPTION_INFO_64 = 0x0000002C
    LC_BUILD_VERSION = 0x00000032
    LC_MAIN = 0x80000028
    PLATFORM_IOSSIMULATOR = 7

    magic, cputype, _cpusub, filetype, ncmds, sizeofcmds, _flags, _res = struct.unpack_from("<IiiIIIII", data, 0)
    assert magic == MH_MAGIC_64, f"bad Mach-O magic: 0x{magic:08x}"
    assert (cputype & 0xFFFFFFFF) == CPU_TYPE_ARM64, f"expected CPU_TYPE_ARM64, got 0x{cputype & 0xFFFFFFFF:08x}"
    assert filetype == MH_EXECUTE, f"expected MH_EXECUTE (2), got {filetype}"

    off = 32
    end = 32 + sizeofcmds
    saw_build_ver = False
    saw_main = False
    dylibs = []
    cryptid = 0

    for _ in range(ncmds):
        assert off + 8 <= end, "truncated Mach-O load commands"
        cmd, cmdsize = struct.unpack_from("<II", data, off)
        assert cmdsize >= 8 and off + cmdsize <= len(data)
        if cmd == LC_BUILD_VERSION:
            platform, minos, sdk, _ntools = struct.unpack_from("<IIII", data, off + 8)
            assert platform == PLATFORM_IOSSIMULATOR, f"expected PLATFORM_IOSSIMULATOR=7, got {platform}"
            assert minos == 0x00110000, f"expected minos 17.0.0 (0x00110000), got 0x{minos:08x}"
            assert sdk == 0x00110000, f"expected sdk 17.0.0 (0x00110000), got 0x{sdk:08x}"
            saw_build_ver = True
        elif cmd == LC_MAIN:
            entryoff, _stacksize = struct.unpack_from("<QQ", data, off + 8)
            assert entryoff > 0, "LC_MAIN entryoff must be > 0"
            saw_main = True
        elif cmd == LC_LOAD_DYLIB:
            name_off = struct.unpack_from("<I", data, off + 8)[0]
            raw_name = data[off + name_off : off + cmdsize].split(b"\x00", 1)[0]
            dylibs.append(raw_name.decode("utf-8", errors="replace"))
        elif cmd in (LC_ENCRYPTION_INFO, LC_ENCRYPTION_INFO_64):
            _coff, _csize, cid = struct.unpack_from("<III", data, off + 8)
            cryptid = cid
        off += cmdsize

    assert saw_build_ver, "missing LC_BUILD_VERSION load command"
    assert saw_main, "missing LC_MAIN load command"
    assert cryptid == 0, f"expected cryptid==0, got {cryptid}"
    assert "/usr/lib/libSystem.B.dylib" in dylibs, f"expected /usr/lib/libSystem.B.dylib in {dylibs}"
    return {"size": len(data), "dylibs": dylibs, "cryptid": cryptid}


# 2a. Scaffold pure-C zero-SDK onix-direct-surface-v1 GUI app
proj_dir = os.path.join(tmp, "OnixDirectCard")
scaf = run_json(["scaffold-c-gui", proj_dir, "--name", "OnixDirectCard", "--json"])
assert scaf["action"] == "scaffold-c-gui"
assert scaf["version"] == "0.3.0"
assert scaf["name"] == "OnixDirectCard"
assert scaf["bundle_id"] == "dev.onixos.onixdirectcard"
assert scaf["target_triple"] == "arm64-apple-ios17.0-simulator"
assert scaf["surface_protocol"] == "onix-direct-surface-v1"
assert scaf["default_width"] == 640 and scaf["default_height"] == 480

c_src_path = os.path.join(proj_dir, "Sources", "OnixDirectCard.c")
plist_src_path = os.path.join(proj_dir, "Info.plist")
readme_path = os.path.join(proj_dir, "README.md")
assert os.path.isfile(c_src_path)
assert os.path.isfile(plist_src_path)
assert os.path.isfile(readme_path)

c_src_txt = open(c_src_path, "r", encoding="utf-8").read()
assert "#include" not in c_src_txt, "scaffold-c-gui template must have zero #include headers"
for needle in (
    "ONIX_DIRECT_SURFACE_SOCK",
    "CREATE_SURFACE",
    "COMMIT_SURFACE",
    "RESIZE_SURFACE",
    "DESTROY_SURFACE",
    "INPUT_EVENT",
    "DARWIN_SCM_RIGHTS",
    "recvmsg",
    "mmap",
):
    assert needle in c_src_txt, f"scaffold-c-gui template missing {needle}"
print("[PASS] scaffold-c-gui generated zero-SDK pure-C onix-direct-surface-v1 project")

# 2b. Dry-run build-local verifies zero_mac_tbd_mode planning without an Apple SDK
dry_plan = run_json(["build-local", proj_dir, "--toolchain", "clang", "--dry-run", "--json"])
assert dry_plan["ready"] is True, dry_plan
assert dry_plan["zero_mac_tbd_mode"] is True, dry_plan
assert dry_plan["strategy"] == "local-clang-lld-zero-mac", dry_plan
assert dry_plan["sdk"]["found"] is False, dry_plan
assert any("libSystem.B.tbd" in " ".join(cmd) for cmd in dry_plan["commands"]), dry_plan["commands"]
print("[PASS] build-local --dry-run confirmed zero_mac_tbd_mode plan")

# 2c. Real compile+link with --toolchain clang and ZERO Apple SDK
out_dir = os.path.join(tmp, "out")
res = run_json(["build-local", proj_dir, "--toolchain", "clang", "--out", out_dir, "--json"])
assert res["ok"] is True
assert res["version"] == "0.3.0"
assert res["zero_mac_tbd_mode"] is True
assert res["strategy"] == "local-clang-lld-zero-mac"
assert res["target_triple"] == "arm64-apple-ios17.0-simulator"
assert res["sdk"]["found"] is False
assert res["validation"]["cpu_type_arm64"] is True
assert res["validation"]["platform"] == "IOSSIMULATOR"
assert res["validation"]["platform_id"] == 7
assert res["validation"]["cryptid"] == 0
assert res["validation"]["arches"] == ["arm64"]

bundle_dir = os.path.join(out_dir, "OnixDirectCard.app")
exec_path = os.path.join(bundle_dir, "OnixDirectCard")
plist_path = os.path.join(bundle_dir, "Info.plist")
assert res["output_bundle"] == bundle_dir
assert res["executable_path"] == exec_path
assert os.path.isfile(plist_path)

with open(plist_path, "rb") as fh:
    pl = plistlib.load(fh)
assert pl["CFBundleExecutable"] == "OnixDirectCard"
assert pl["CFBundleIdentifier"] == "dev.onixos.onixdirectcard"
assert pl["DTPlatformName"] == "iphonesimulator"
assert pl["MinimumOSVersion"] == "17.0"

macho_info = verify_real_arm64_sim_macho(exec_path)
print(
    f"[PASS] build-local --toolchain clang compiled real arm64 PLATFORM_IOSSIMULATOR=7 Mach-O "
    f"({macho_info['size']} bytes, cryptid=0, dylibs={macho_info['dylibs']})"
)

# 2d. Also verify --toolchain auto (default) activates zero_mac_tbd_mode cleanly
auto_out = os.path.join(tmp, "out-auto")
auto_res = run_json(["build-local", proj_dir, "--out", auto_out, "--json"])
assert auto_res["ok"] is True
assert auto_res["zero_mac_tbd_mode"] is True
assert auto_res["strategy"] == "local-clang-lld-zero-mac"
verify_real_arm64_sim_macho(os.path.join(auto_out, "OnixDirectCard.app", "OnixDirectCard"))
print("[PASS] build-local --toolchain auto activated zero_mac_tbd_mode and produced valid arm64 simulator Mach-O")
PYTEST

        file "$tmp/out/OnixDirectCard.app/OnixDirectCard" | grep -q "Mach-O 64-bit arm64 executable"
        echo "onix-ios-catalog-arm64-build-check passed" > "$out"
      '';
}
