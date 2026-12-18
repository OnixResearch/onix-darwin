# SPDX-License-Identifier: Apache-2.0
# Pure-sandbox checks for Layer B.2 Milestone 1 (onix-ios-direct-exec):
# zero-SpringBoard headless arm64 iOS Simulator Mach-O validation, runtime probe,
# planning, direct execution via mock Darling, and Apache-2.0 closure firewall.
{ pkgs, self, system, packages }:

let
  inherit (pkgs) lib;
in
lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
  layer-b2-direct-exec-check =
    let
      directExec =
        packages.onix-ios-direct-exec
          or (import ../packages/onix-ios-direct-exec.nix { inherit pkgs system; }).onix-ios-direct-exec;
    in
    pkgs.runCommand "onix-darwin-layer-b2-direct-exec-check"
      {
        nativeBuildInputs = [
          pkgs.jq
          pkgs.python3
        ];
        exportReferencesGraph = [
          "direct-exec-refs"
          directExec
        ];
      }
      ''
        set -euo pipefail

        # 1. License firewall & binary sanity: strictly Apache-2.0 with ZERO store refs
        #    to x86sim or qemu-vphone anywhere in the closure.
        test "${directExec.meta.license.spdxId}" = "Apache-2.0"
        test -x "${directExec}/bin/onix-ios-direct-exec"
        test -s "${self}/docs/layer-b-native-execution.md"

        python3 - "${directExec}" direct-exec-refs "${self}/docs/layer-b-native-execution.md" <<"PYFW"
import sys

out_path, graph_path, doc_path = sys.argv[1:4]
lines = [l.strip() for l in open(graph_path, "r", encoding="utf-8") if l.strip().startswith("/nix/store/")]
for sp in lines:
    if sp == out_path:
        continue
    low = sp.lower()
    assert "x86sim" not in low, f"LICENSE FIREWALL VIOLATION: onix-ios-direct-exec closure references {sp}"
    assert "qemu-vphone" not in low and "vphone" not in low, (
        f"LICENSE FIREWALL VIOLATION: onix-ios-direct-exec closure references {sp}"
    )

doc_txt = open(doc_path, "r", encoding="utf-8").read()
for needle in (
    "onix-ios-direct-exec",
    "probe-runtime",
    "DYLD_ROOT_PATH",
    "SIMULATOR_ROOT",
    "SIMULATOR_RUNTIME_ROOT",
    "CARenderServer",
):
    assert needle in doc_txt, f"docs/layer-b-native-execution.md missing required Milestone 1 term: {needle}"
print(f"[PASS] Apache-2.0 closure firewall & Milestone 1 doc verified for {out_path}")
PYFW

        # 2. Pure-sandbox functional tests for probe-runtime, plan, and run
        tmp="$(mktemp -d)"
        trap 'rm -rf "$tmp"' EXIT

        python3 - "${directExec}/bin/onix-ios-direct-exec" "$tmp" <<"PYTEST"
import json
import os
import plistlib
import stat
import struct
import subprocess
import sys

bin_path, tmp = sys.argv[1:3]

# ------------------------------------------------------------------------------
# Helper: Construct synthetically valid arm64 MH_MAGIC_64 (and FAT) Mach-O files
# ------------------------------------------------------------------------------

MH_MAGIC_64 = 0xFEEDFACF
FAT_MAGIC = 0xCAFEBABE
CPU_TYPE_ARM64 = 0x0100000C
MH_EXECUTE = 2

LC_LOAD_DYLIB = 0x0C
LC_LOAD_WEAK_DYLIB = 0x80000018
LC_ENCRYPTION_INFO_64 = 0x2C
LC_BUILD_VERSION = 0x32


def pack_version(major: int, minor: int = 0, patch: int = 0) -> int:
    return ((major & 0xFFFF) << 16) | ((minor & 0xFF) << 8) | (patch & 0xFF)


def pad8(data: bytes) -> bytes:
    rem = len(data) % 8
    return data if rem == 0 else data + b"\x00" * (8 - rem)


def mk_load_dylib(path: str, cmd: int = LC_LOAD_DYLIB) -> bytes:
    name_bytes = path.encode("utf-8") + b"\x00"
    name_off = 24
    body = struct.pack("<IIII", name_off, 0, pack_version(1, 0, 0), pack_version(1, 0, 0)) + name_bytes
    cmdsize = len(pad8(b"\x00" * 8 + body))
    return pad8(struct.pack("<II", cmd, cmdsize) + body)


def mk_build_version(platform: int, minos=(18, 0, 0), sdk=(18, 2, 0)) -> bytes:
    return struct.pack(
        "<IIIIII",
        LC_BUILD_VERSION,
        24,
        platform,
        pack_version(*minos),
        pack_version(*sdk),
        0,
    )


def mk_encryption_info_64(cryptid: int) -> bytes:
    return struct.pack("<IIIIII", LC_ENCRYPTION_INFO_64, 24, 0x4000, 0x1000, cryptid, 0)


def build_macho_arm64(platform: int, dylibs, weak_dylibs=(), cryptid: int = 0) -> bytes:
    cmds = [mk_build_version(platform)]
    for d in dylibs:
        cmds.append(mk_load_dylib(d, LC_LOAD_DYLIB))
    for wd in weak_dylibs:
        cmds.append(mk_load_dylib(wd, LC_LOAD_WEAK_DYLIB))
    cmds.append(mk_encryption_info_64(cryptid))
    cmd_blob = b"".join(cmds)
    hdr = struct.pack(
        "<IiiIIIII",
        MH_MAGIC_64,
        CPU_TYPE_ARM64,
        0,
        MH_EXECUTE,
        len(cmds),
        len(cmd_blob),
        0x200085,
        0,
    )
    return hdr + cmd_blob


def wrap_fat_single(slice_bytes: bytes) -> bytes:
    slice_offset = 0x1000
    fat_hdr = struct.pack(">II", FAT_MAGIC, 1)
    fat_arch = struct.pack(">iiIII", CPU_TYPE_ARM64, 0, slice_offset, len(slice_bytes), 12)
    header = fat_hdr + fat_arch
    assert len(header) <= slice_offset
    return header + b"\x00" * (slice_offset - len(header)) + slice_bytes


# ------------------------------------------------------------------------------
# Build realistic mock RuntimeRoot & mock darling binary in $tmp
# ------------------------------------------------------------------------------

data_root = os.path.join(tmp, "mock-data-root")
runtime_root = os.path.join(data_root, "runtimes", "ios-27.2-24B8117-arm64", "RuntimeRoot")
os.makedirs(os.path.join(runtime_root, "usr", "lib"), exist_ok=True)
os.makedirs(os.path.join(runtime_root, "System", "Library", "Caches", "com.apple.dyld"), exist_ok=True)
for fw in ("Foundation", "Metal", "UIKit", "QuartzCore"):
    os.makedirs(os.path.join(runtime_root, "System", "Library", "Frameworks", f"{fw}.framework"), exist_ok=True)

dyld_sim_path = os.path.join(runtime_root, "usr", "lib", "dyld_sim")
with open(dyld_sim_path, "wb") as fh:
    fh.write(b"\xCF\xFA\xED\xFE" + b"\x00" * 60)

dyld_cache_path = os.path.join(
    runtime_root, "System", "Library", "Caches", "com.apple.dyld", "dyld_sim_shared_cache_arm64"
)
with open(dyld_cache_path, "wb") as fh:
    fh.write(b"dyld_v1   arm64" + b"\x00" * 48)

darling_dir = os.path.join(data_root, "app", "0.9.0", "darling-userns", "bin")
os.makedirs(darling_dir, exist_ok=True)
mock_darling = os.path.join(darling_dir, "darling")
capture_path = os.path.join(tmp, "darling-capture.json")

with open(mock_darling, "w", encoding="utf-8") as fh:
    fh.write(
        f"#!{sys.executable}\n"
        "import json, os, sys\n"
        f"cap = {capture_path!r}\n"
        "joined = ' '.join(sys.argv)\n"
        "for forbidden in ('SpringBoard', 'launchd_sim', 'backboardd'):\n"
        "    assert forbidden not in joined, f'forbidden daemon in darling argv: {forbidden}'\n"
        "assert sys.argv[1:3] == ['shell', 'env'], sys.argv\n"
        "assert 'DYLD_ROOT_PATH' not in os.environ, 'DYLD_ROOT_PATH must not leak into host Darling env'\n"
        "guest_env = {}\n"
        "for tok in sys.argv[3:]:\n"
        "    if '=' in tok and not tok.startswith('/'):\n"
        "        k, v = tok.split('=', 1)\n"
        "        guest_env[k] = v\n"
        "    else:\n"
        "        break\n"
        "env_subset = {\n"
        "    k: os.environ.get(k) if k in ('DPREFIX', 'X86SIM_DPREFIX', 'X86SIM_PRIVATE_SHM') else guest_env.get(k)\n"
        "    for k in (\n"
        "        'DPREFIX', 'X86SIM_DPREFIX', 'X86SIM_PRIVATE_SHM',\n"
        "        'DYLD_ROOT_PATH', 'DYLD_SHARED_REGION', 'SIMULATOR_ROOT',\n"
        "        'SIMULATOR_RUNTIME_ROOT', 'IPHONE_SIMULATOR_ROOT',\n"
        "        'DYLD_FALLBACK_FRAMEWORK_PATH', 'SIMULATOR_UDID',\n"
        "    )\n"
        "}\n"
        "with open(cap, 'w', encoding='utf-8') as out:\n"
        "    json.dump({'argv': sys.argv, 'env': env_subset}, out)\n"
        "sys.stdout.write('hello-from-direct-macho\\n')\n"
        "sys.stdout.flush()\n"
    )
os.chmod(mock_darling, stat.S_IRWXU)

# ------------------------------------------------------------------------------
# Construct synthetic Mach-O binaries & .app bundle
# ------------------------------------------------------------------------------

# 1. Headless arm64 IOSSIMULATOR binary (cryptid=0, Foundation only)
headless_bin = os.path.join(tmp, "headless-sim-tool")
with open(headless_bin, "wb") as fh:
    fh.write(
        build_macho_arm64(
            platform=7,  # PLATFORM_IOSSIMULATOR
            dylibs=[
                "/usr/lib/libSystem.B.dylib",
                "/System/Library/Frameworks/Foundation.framework/Foundation",
            ],
            cryptid=0,
        )
    )
os.chmod(headless_bin, stat.S_IRWXU)

# 2. Universal FAT .app bundle (headless Foundation + Metal compute)
headless_app = os.path.join(tmp, "HeadlessCompute.app")
os.makedirs(headless_app, exist_ok=True)
with open(os.path.join(headless_app, "Info.plist"), "wb") as fh:
    plistlib.dump(
        {
            "CFBundleIdentifier": "com.example.HeadlessCompute",
            "CFBundleDisplayName": "HeadlessCompute",
            "CFBundleExecutable": "HeadlessCompute",
            "CFBundleVersion": "1",
        },
        fh,
        fmt=plistlib.FMT_BINARY,
    )
with open(os.path.join(headless_app, "HeadlessCompute"), "wb") as fh:
    fh.write(
        wrap_fat_single(
            build_macho_arm64(
                platform=7,
                dylibs=[
                    "/usr/lib/libSystem.B.dylib",
                    "/System/Library/Frameworks/Foundation.framework/Foundation",
                    "/System/Library/Frameworks/Metal.framework/Metal",
                ],
                cryptid=0,
            )
        )
    )

# 3. Encrypted device-only negative test binary (PLATFORM_IOS=2, cryptid=1)
encrypted_device_bin = os.path.join(tmp, "encrypted-device-only")
with open(encrypted_device_bin, "wb") as fh:
    fh.write(
        build_macho_arm64(
            platform=2,  # PLATFORM_IOS (device only)
            dylibs=["/System/Library/Frameworks/Foundation.framework/Foundation"],
            cryptid=1,
        )
    )

# 4. UIKit arm64 IOSSIMULATOR app (requires Milestone 2 scene shim)
uikit_bin = os.path.join(tmp, "uikit-sim-app")
with open(uikit_bin, "wb") as fh:
    fh.write(
        build_macho_arm64(
            platform=7,
            dylibs=[
                "/usr/lib/libSystem.B.dylib",
                "/System/Library/Frameworks/Foundation.framework/Foundation",
                "/System/Library/Frameworks/UIKit.framework/UIKit",
            ],
            cryptid=0,
        )
    )

# ------------------------------------------------------------------------------
# Test 1: probe-runtime (auto-discovery via --data-root & explicit flags)
# ------------------------------------------------------------------------------

probe_auto = json.loads(
    subprocess.check_output([bin_path, "probe-runtime", "--data-root", data_root], text=True)
)
assert probe_auto["ok"] is True, probe_auto
assert probe_auto["schema"] == "onix-ios-direct-exec-probe-v1", probe_auto
assert probe_auto["milestone1_ready"] is True, probe_auto
assert probe_auto["runtime_root"] == runtime_root, probe_auto
assert probe_auto["dyld_sim"] == dyld_sim_path, probe_auto
assert probe_auto["dyld_cache"] == dyld_cache_path, probe_auto
assert probe_auto["darling_bin"] == mock_darling, probe_auto
assert probe_auto["frameworks"] == {
    "Foundation": True,
    "Metal": True,
    "QuartzCore": True,
    "UIKit": True,
}, probe_auto
assert probe_auto["missing"] == [], probe_auto

probe_explicit = json.loads(
    subprocess.check_output(
        [bin_path, "probe-runtime", "--runtime", runtime_root, "--darling-bin", mock_darling],
        text=True,
    )
)
assert probe_explicit["milestone1_ready"] is True, probe_explicit
print("[PASS] Test 1: probe-runtime auto-discovery & explicit flags -> milestone1_ready == true")

# ------------------------------------------------------------------------------
# Test 2: plan on headless simulator binary & FAT .app bundle
# ------------------------------------------------------------------------------

expected_darling_rt = f"/Volumes/SystemRoot{runtime_root}"

plan_headless = json.loads(
    subprocess.check_output(
        [
            bin_path,
            "plan",
            headless_bin,
            "--runtime", runtime_root,
            "--darling-bin", mock_darling,
            "--udid", "11111111-2222-3333-4444-555555555555",
            "--",
            "--flag",
            "value",
        ],
        text=True,
    )
)
assert plan_headless["ok"] is True, plan_headless
assert plan_headless["schema"] == "onix-ios-direct-exec-plan-v1", plan_headless
assert plan_headless["zero_springboard"] is True, plan_headless
assert plan_headless["tier"] == "milestone1_direct_exec", plan_headless
assert plan_headless["env"]["DYLD_ROOT_PATH"] == expected_darling_rt, plan_headless["env"]
assert plan_headless["env"]["SIMULATOR_ROOT"] == expected_darling_rt, plan_headless["env"]
assert plan_headless["env"]["SIMULATOR_RUNTIME_ROOT"] == expected_darling_rt, plan_headless["env"]
assert plan_headless["env"]["DYLD_SHARED_REGION"] == "use", plan_headless["env"]
assert plan_headless["env"]["DYLD_FALLBACK_FRAMEWORK_PATH"] == f"{expected_darling_rt}/System/Library/Frameworks"
assert plan_headless["env"]["SIMULATOR_UDID"] == "11111111-2222-3333-4444-555555555555"
assert plan_headless["argv"][0] == mock_darling
assert plan_headless["argv"][-3:] == [f"/Volumes/SystemRoot{headless_bin}", "--flag", "value"]
assert all(d not in " ".join(plan_headless["argv"]) for d in ("SpringBoard", "launchd_sim", "backboardd"))

plan_app = json.loads(
    subprocess.check_output(
        [bin_path, "plan", headless_app, "--data-root", data_root],
        text=True,
    )
)
assert plan_app["ok"] is True and plan_app["tier"] == "milestone1_direct_exec", plan_app
assert plan_app["bundle_id"] == "com.example.HeadlessCompute", plan_app
assert plan_app["executable"] == os.path.join(headless_app, "HeadlessCompute"), plan_app
assert plan_app["macho"]["is_fat"] is True
assert set(plan_app["frameworks"]) == {"Foundation", "Metal"}, plan_app["frameworks"]
print("[PASS] Test 2: plan on headless arm64 Mach-O & FAT .app -> milestone1_direct_exec + exact env")

# ------------------------------------------------------------------------------
# Test 3: plan & run cleanly reject encrypted device-only binary
# ------------------------------------------------------------------------------

rej_plan = subprocess.run(
    [bin_path, "plan", encrypted_device_bin, "--data-root", data_root],
    capture_output=True,
    text=True,
    check=False,
)
assert rej_plan.returncode != 0, f"expected non-zero exit for encrypted device-only binary: {rej_plan}"
rej_doc = json.loads(rej_plan.stdout)
assert rej_doc["ok"] is False, rej_doc
assert rej_doc["tier"] == "unsupported_encrypted_or_device_only", rej_doc
assert len(rej_doc["errors"]) >= 2, rej_doc["errors"]

rej_run = subprocess.run(
    [bin_path, "run", encrypted_device_bin, "--data-root", data_root],
    capture_output=True,
    text=True,
    check=False,
)
assert rej_run.returncode != 0
rej_run_doc = json.loads(rej_run.stdout)
assert rej_run_doc["ok"] is False and rej_run_doc["tier"] == "unsupported_encrypted_or_device_only"
print("[PASS] Test 3: encrypted device-only binary cleanly rejected (ok == false, non-zero exit)")

# ------------------------------------------------------------------------------
# Test 4: UIKit binary classified as Milestone 2 and gated in run
# ------------------------------------------------------------------------------

uikit_plan = json.loads(
    subprocess.check_output([bin_path, "plan", uikit_bin, "--data-root", data_root], text=True)
)
assert uikit_plan["ok"] is True
assert uikit_plan["tier"] == "milestone2_scene_shim_required", uikit_plan
assert "UIKit" in uikit_plan["ui_frameworks"]

uikit_run_refused = subprocess.run(
    [bin_path, "run", uikit_bin, "--data-root", data_root],
    capture_output=True,
    text=True,
    check=False,
)
assert uikit_run_refused.returncode != 0
assert json.loads(uikit_run_refused.stdout)["ok"] is False
print("[PASS] Test 4: UIKit binary classified as milestone2_scene_shim_required and gated in run")

# ------------------------------------------------------------------------------
# Test 5: run --dry-run and real run via mock darling
# ------------------------------------------------------------------------------

dry_doc = json.loads(
    subprocess.check_output(
        [bin_path, "run", headless_bin, "--dry-run", "--data-root", data_root],
        text=True,
    )
)
assert dry_doc["ok"] is True and dry_doc["dry_run"] is True and dry_doc["zero_springboard"] is True

run_res = subprocess.run(
    [
        bin_path,
        "run",
        headless_bin,
        "--runtime", runtime_root,
        "--darling-bin", mock_darling,
        "--timeout", "30",
        "--",
        "arg-one",
        "arg-two",
    ],
    capture_output=True,
    text=True,
    check=True,
)
run_doc = json.loads(run_res.stdout)
assert run_doc["ok"] is True, run_doc
assert run_doc["schema"] == "onix-ios-direct-exec-run-v1", run_doc
assert run_doc["dry_run"] is False
assert run_doc["zero_springboard"] is True
assert run_doc["returncode"] == 0
assert run_doc["timed_out"] is False
assert isinstance(run_doc["elapsed_ms"], int) and run_doc["elapsed_ms"] >= 0
assert run_doc["stdout"].strip() == "hello-from-direct-macho", run_doc

# Verify mock darling received the exact zero-SpringBoard environment & forwarded args
captured = json.loads(open(capture_path, "r", encoding="utf-8").read())
assert captured["env"]["DYLD_ROOT_PATH"] == expected_darling_rt, captured
assert captured["env"]["SIMULATOR_ROOT"] == expected_darling_rt, captured
assert captured["env"]["SIMULATOR_RUNTIME_ROOT"] == expected_darling_rt, captured
assert captured["env"]["DYLD_SHARED_REGION"] == "use", captured
assert captured["env"]["DYLD_FALLBACK_FRAMEWORK_PATH"] == f"{expected_darling_rt}/System/Library/Frameworks"
assert captured["env"]["X86SIM_PRIVATE_SHM"] == "1"
assert captured["env"]["DPREFIX"] == run_doc["prefix"]
assert captured["argv"][-3:] == [f"/Volumes/SystemRoot{headless_bin}", "arg-one", "arg-two"]
# Isolated temp prefix was cleaned up after run
assert not os.path.exists(run_doc["prefix"]), f"temp prefix was not cleaned up: {run_doc['prefix']}"
print("[PASS] Test 5: direct run via mock darling verified (zero SpringBoard, env, stdout, elapsed_ms, cleanup)")
PYTEST

        echo "layer-b2-direct-exec-check passed" > "$out"
      '';
}
