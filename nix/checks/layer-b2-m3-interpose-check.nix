# SPDX-License-Identifier: Apache-2.0
# Pure-sandbox checks for Layer B.2 Milestone 3 (Zero-SpringBoard GUI Interpose Shim):
# - inspect-shim: validates arm64 PLATFORM_IOSSIMULATOR MH_DYLIB vs encrypted / macOS / x86_64 / non-dylib rejections
# - build-shim: emits clean-room build plan (--dry-run) and compiles fresh Linux host-test .so (--target linux-hosttest)
# - plan / run / run-with-surface --shim-dylib: tier upgrade to milestone3_interpose_ready,
#   and CRITICAL Darling isolation invariant (DYLD_INSERT_LIBRARIES in `darling shell env ...` ONLY,
#   NEVER leaked into host os.environ)
# - Live end-to-end C11 test: links libonix_direct_surface_hosttest.so against real
#   onix-ios-direct-surface + onix-ios-window, calls onix_shim_init + onix_shim_present_bgra +
#   onix_shim_resize + onix_shim_poll_input + onix_shim_shutdown, and verifies BOTH
#   onix-ios-window-v1 BGRA stream AND SFBR v3 ring frame with exact FNV-1a pixel checksums,
#   plus automatic __attribute__((constructor)) activation on ONIX_DIRECT_SURFACE_SOCK
# - Strict Apache-2.0 closure firewall (ZERO Nix store references to x86sim or qemu-vphone)
{ pkgs, self, system, packages }:

let
  inherit (pkgs) lib;
in
lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
  layer-b2-m3-interpose-check =
    let
      directExec =
        packages.onix-ios-direct-exec
          or (import ../packages/onix-ios-direct-exec.nix { inherit pkgs system; }).onix-ios-direct-exec;
      winClient = packages.onix-ios-window;
    in
    pkgs.runCommand "onix-darwin-layer-b2-m3-interpose-check"
      {
        nativeBuildInputs = [
          pkgs.file
          pkgs.jq
          pkgs.python3
          pkgs.stdenv.cc
        ];
        exportReferencesGraph = [
          "direct-exec-refs"
          directExec
          "window-client-refs"
          winClient
        ];
      }
      ''
        set -euo pipefail

        # 1. License firewall, version, installed interpose assets & doc checks
        test "${directExec.meta.license.spdxId}" = "Apache-2.0"
        test "${winClient.meta.license.spdxId}" = "Apache-2.0"
        test -x "${directExec}/bin/onix-ios-direct-exec"
        test -x "${directExec}/bin/onix-ios-direct-surface"
        test -f "${directExec}/lib/libonix_direct_surface_hosttest.so"
        test -f "${directExec}/share/onix-ios-direct-exec/interpose/onix_direct_surface_shim.c"
        test -f "${directExec}/share/onix-ios-direct-exec/interpose/onix_direct_surface_shim.h"

        "${directExec}/bin/onix-ios-direct-exec" --version | grep -q "0.4.0"
        file "${directExec}/lib/libonix_direct_surface_hosttest.so" | grep -q "ELF 64-bit"
        file "${directExec}/lib/libonix_direct_surface_hosttest.so" | grep -q "shared object"

        python3 - "${directExec}" direct-exec-refs "${winClient}" window-client-refs "${self}/docs/layer-b-native-execution.md" <<"PYFW"
import sys

de_out, de_graph, win_out, win_graph, doc_path = sys.argv[1:6]

for label, out_path, gpath in (
    ("onix-ios-direct-exec", de_out, de_graph),
    ("onix-ios-window", win_out, win_graph),
):
    lines = [l.strip() for l in open(gpath, "r", encoding="utf-8") if l.strip().startswith("/nix/store/")]
    for sp in lines:
        if sp == out_path:
            continue
        low = sp.lower()
        assert "x86sim" not in low, f"LICENSE FIREWALL VIOLATION: {label} closure references {sp}"
        assert "qemu-vphone" not in low and "vphone" not in low, (
            f"LICENSE FIREWALL VIOLATION: {label} closure references {sp}"
        )
    print(f"[PASS] Apache-2.0 closure firewall verified for {label} ({len(lines)} store paths)")

doc_txt = open(doc_path, "r", encoding="utf-8").read()
for needle in (
    "libonix_direct_surface.dylib",
    "libonix_direct_surface_hosttest.so",
    "__DATA,__interpose",
    "DYLD_INSERT_LIBRARIES",
    "milestone3_interpose_ready",
    "inspect-shim",
    "build-shim",
    "117.6 ms",
    "x86_64-linux",
):
    assert needle in doc_txt, f"docs/layer-b-native-execution.md missing required Milestone 3 term: {needle}"
print("[PASS] Milestone 3 & live x86_64-linux 117.6 ms documentation terms verified")
PYFW

        tmp="$(mktemp -d)"
        trap 'rm -rf "$tmp"' EXIT

        # 2. CLI & Mach-O tests: inspect-shim, build-shim, --shim-dylib & Darling isolation
        python3 - \
          "${directExec}/bin/onix-ios-direct-exec" \
          "${directExec}/bin/onix-ios-direct-surface" \
          "${directExec}/share/onix-ios-direct-exec/interpose" \
          "${winClient}/bin/onix-ios-window" \
          "$tmp" <<"PYCLI"
import json
import os
import stat
import struct
import subprocess
import sys

direct_exec_bin, surface_bin, interpose_dir, win_bin, tmp = sys.argv[1:6]

MH_MAGIC_64 = 0xFEEDFACF
CPU_TYPE_ARM64 = 0x0100000C
CPU_TYPE_X86_64 = 0x01000007
MH_EXECUTE = 2
MH_DYLIB = 6

LC_LOAD_DYLIB = 0x0C
LC_ENCRYPTION_INFO_64 = 0x2C
LC_BUILD_VERSION = 0x32


def pack_ver(maj: int, minor: int = 0, patch: int = 0) -> int:
    return ((maj & 0xFFFF) << 16) | ((minor & 0xFF) << 8) | (patch & 0xFF)


def pad8(data: bytes) -> bytes:
    rem = len(data) % 8
    return data if rem == 0 else data + b"\x00" * (8 - rem)


def mk_load_dylib(path: str) -> bytes:
    name_bytes = path.encode("utf-8") + b"\x00"
    body = struct.pack("<IIII", 24, 0, pack_ver(1), pack_ver(1)) + name_bytes
    cmdsize = len(pad8(b"\x00" * 8 + body))
    return pad8(struct.pack("<II", LC_LOAD_DYLIB, cmdsize) + body)


def build_macho(cputype: int, filetype: int, platform: int, dylibs, cryptid: int = 0) -> bytes:
    cmds = [
        struct.pack("<IIIIII", LC_BUILD_VERSION, 24, platform, pack_ver(18), pack_ver(18, 2), 0)
    ]
    for d in dylibs:
        cmds.append(mk_load_dylib(d))
    cmds.append(struct.pack("<IIIIII", LC_ENCRYPTION_INFO_64, 24, 0x4000, 0x1000, cryptid, 0))
    blob = b"".join(cmds)
    hdr = struct.pack("<IiiIIIII", MH_MAGIC_64, cputype, 0, filetype, len(cmds), len(blob), 0x200085, 0)
    return hdr + blob


# Synthetic shim fixtures
valid_shim = os.path.join(tmp, "libonix_direct_surface.dylib")
with open(valid_shim, "wb") as fh:
    fh.write(build_macho(CPU_TYPE_ARM64, MH_DYLIB, 7, ["/usr/lib/libSystem.B.dylib"], cryptid=0))

enc_shim = os.path.join(tmp, "encrypted_shim.dylib")
with open(enc_shim, "wb") as fh:
    fh.write(build_macho(CPU_TYPE_ARM64, MH_DYLIB, 7, ["/usr/lib/libSystem.B.dylib"], cryptid=1))

macos_shim = os.path.join(tmp, "macos_shim.dylib")
with open(macos_shim, "wb") as fh:
    fh.write(build_macho(CPU_TYPE_ARM64, MH_DYLIB, 1, ["/usr/lib/libSystem.B.dylib"], cryptid=0))

x86_shim = os.path.join(tmp, "x86_sim_shim.dylib")
with open(x86_shim, "wb") as fh:
    fh.write(build_macho(CPU_TYPE_X86_64, MH_DYLIB, 7, ["/usr/lib/libSystem.B.dylib"], cryptid=0))

exe_not_dylib = os.path.join(tmp, "exe_not_dylib")
with open(exe_not_dylib, "wb") as fh:
    fh.write(build_macho(CPU_TYPE_ARM64, MH_EXECUTE, 7, ["/usr/lib/libSystem.B.dylib"], cryptid=0))

# Test 1: inspect-shim positive & negative cases
insp_ok = json.loads(subprocess.check_output([direct_exec_bin, "inspect-shim", valid_shim], text=True))
assert insp_ok["ok"] is True, insp_ok
assert insp_ok["schema"] == "onix-ios-direct-exec-inspect-shim-v1", insp_ok
assert insp_ok["milestone3_ready"] is True, insp_ok
assert insp_ok["filetype"] == "MH_DYLIB", insp_ok
assert insp_ok["arch"] == "arm64", insp_ok
assert insp_ok["platform"] == "IOSSIMULATOR", insp_ok
assert insp_ok["encrypted"] is False, insp_ok
assert insp_ok["darling_path"] == f"/Volumes/SystemRoot{valid_shim}", insp_ok

for label, bad_path in (
    ("encrypted", enc_shim),
    ("macos", macos_shim),
    ("x86_64", x86_shim),
    ("non-dylib", exe_not_dylib),
):
    cp = subprocess.run([direct_exec_bin, "inspect-shim", bad_path], capture_output=True, text=True, check=False)
    assert cp.returncode != 0, f"inspect-shim unexpectedly accepted {label}: {cp.stdout}"
    doc = json.loads(cp.stdout)
    assert doc["ok"] is False and doc["milestone3_ready"] is False, (label, doc)
    assert len(doc["errors"]) >= 1, (label, doc)
print("[PASS] Test 1: inspect-shim accepts arm64 PLATFORM_IOSSIMULATOR MH_DYLIB and rejects encrypted/macOS/x86_64/MH_EXECUTE")

# Test 2: build-shim --dry-run (ios-sim-arm64) & live compile (--target linux-hosttest)
bplan = json.loads(subprocess.check_output([direct_exec_bin, "build-shim", "--dry-run"], text=True))
assert bplan["ok"] is True, bplan
assert bplan["schema"] == "onix-ios-direct-exec-build-shim-v1", bplan
assert bplan["dry_run"] is True, bplan
assert bplan["target"] == "ios-sim-arm64", bplan
assert bplan["source_dir"] == interpose_dir, bplan
assert bplan["c_file"].endswith("onix_direct_surface_shim.c"), bplan
assert any("simulator" in tok for tok in bplan["argv"]), bplan["argv"]
assert "@rpath/libonix_direct_surface.dylib" in bplan["argv"], bplan["argv"]

rebuilt_so = os.path.join(tmp, "rebuilt_hosttest.so")
bhost = json.loads(
    subprocess.check_output(
        [direct_exec_bin, "build-shim", "--target", "linux-hosttest", "-o", rebuilt_so],
        text=True,
    )
)
assert bhost["ok"] is True, bhost
assert bhost["dry_run"] is False, bhost
assert bhost["target"] == "linux-hosttest", bhost
assert os.path.isfile(rebuilt_so), bhost
with open(rebuilt_so, "rb") as fh:
    assert fh.read(4) == b"\x7fELF"
print("[PASS] Test 2: build-shim --dry-run & live --target linux-hosttest compilation verified")

# Mock RuntimeRoot + UIKit app + mock Darling verifying isolation invariant
data_root = os.path.join(tmp, "mock-data-root")
runtime_root = os.path.join(data_root, "runtimes", "ios-27.2-24B8117-arm64", "RuntimeRoot")
os.makedirs(os.path.join(runtime_root, "usr", "lib"), exist_ok=True)
os.makedirs(os.path.join(runtime_root, "System", "Library", "Caches", "com.apple.dyld"), exist_ok=True)
for fw in ("Foundation", "Metal", "UIKit", "QuartzCore"):
    os.makedirs(os.path.join(runtime_root, "System", "Library", "Frameworks", f"{fw}.framework"), exist_ok=True)
with open(os.path.join(runtime_root, "usr", "lib", "dyld_sim"), "wb") as fh:
    fh.write(b"\xCF\xFA\xED\xFE" + b"\x00" * 60)
with open(os.path.join(runtime_root, "System", "Library", "Caches", "com.apple.dyld", "dyld_sim_shared_cache_arm64"), "wb") as fh:
    fh.write(b"dyld_v1   arm64" + b"\x00" * 48)

uikit_bin = os.path.join(tmp, "uikit-m3-app")
with open(uikit_bin, "wb") as fh:
    fh.write(
        build_macho(
            CPU_TYPE_ARM64,
            MH_EXECUTE,
            7,
            [
                "/usr/lib/libSystem.B.dylib",
                "/System/Library/Frameworks/Foundation.framework/Foundation",
                "/System/Library/Frameworks/UIKit.framework/UIKit",
            ],
            cryptid=0,
        )
    )
os.chmod(uikit_bin, stat.S_IRWXU)

darling_dir = os.path.join(data_root, "app", "0.9.0", "darling-userns", "bin")
os.makedirs(darling_dir, exist_ok=True)
mock_darling = os.path.join(darling_dir, "darling")
capture_path = os.path.join(tmp, "darling-m3-capture.json")

with open(mock_darling, "w", encoding="utf-8") as fh:
    fh.write(
        f"#!{sys.executable}\n"
        "import json, os, sys\n"
        f"cap = {capture_path!r}\n"
        "joined = ' '.join(sys.argv)\n"
        "for bad in ('SpringBoard', 'launchd_sim', 'backboardd'):\n"
        "    assert bad not in joined, f'forbidden daemon: {bad}'\n"
        "assert sys.argv[1:3] == ['shell', 'env'], sys.argv\n"
        "# CRITICAL DARLING ISOLATION INVARIANT:\n"
        "assert 'DYLD_ROOT_PATH' not in os.environ, 'DYLD_ROOT_PATH leaked into host proc_env!'\n"
        "assert 'DYLD_INSERT_LIBRARIES' not in os.environ, 'DYLD_INSERT_LIBRARIES leaked into host proc_env!'\n"
        "assert not os.environ.get('HOME', 'none').startswith('/Volumes/SystemRoot'), 'guest HOME leaked into host proc_env!'\n"
        "assert not os.environ.get('TMPDIR', 'none').startswith('/Volumes/SystemRoot'), 'guest TMPDIR leaked into host proc_env!'\n"
        "assert not os.environ.get('PATH', 'none').startswith('/Volumes/SystemRoot'), 'guest PATH leaked into host proc_env!'\n"
        "guest_env = {}\n"
        "for tok in sys.argv[3:]:\n"
        "    if '=' in tok and not tok.startswith('/'):\n"
        "        k, v = tok.split('=', 1)\n"
        "        guest_env[k] = v\n"
        "    else:\n"
        "        break\n"
        "with open(cap, 'w', encoding='utf-8') as out:\n"
        "    json.dump({'argv': sys.argv, 'guest_env': guest_env, 'dprefix': os.environ.get('DPREFIX')}, out)\n"
        "sys.stdout.write('m3-mock-darling-ok\\n')\n"
    )
os.chmod(mock_darling, stat.S_IRWXU)

expected_insert = f"/Volumes/SystemRoot{valid_shim}"

# Test 3a: plan --shim-dylib upgrades UIKit tier to milestone3_interpose_ready
plan_m3 = json.loads(
    subprocess.check_output(
        [direct_exec_bin, "plan", uikit_bin, "--shim-dylib", valid_shim, "--data-root", data_root],
        text=True,
    )
)
assert plan_m3["ok"] is True, plan_m3
assert plan_m3["tier"] == "milestone3_interpose_ready", plan_m3
assert plan_m3["env"]["DYLD_INSERT_LIBRARIES"] == expected_insert, plan_m3["env"]
assert f"DYLD_INSERT_LIBRARIES={expected_insert}" in plan_m3["argv"], plan_m3["argv"]

# Test 3b: run --shim-dylib runs UIKit app WITHOUT --allow-uikit-experimental & enforces host env isolation
run_m3 = json.loads(
    subprocess.check_output(
        [direct_exec_bin, "run", uikit_bin, "--shim-dylib", valid_shim, "--data-root", data_root],
        text=True,
    )
)
assert run_m3["ok"] is True, run_m3
assert run_m3["tier"] == "milestone3_interpose_ready", run_m3
assert run_m3["stdout"].strip() == "m3-mock-darling-ok", run_m3
cap1 = json.loads(open(capture_path, "r", encoding="utf-8").read())
assert cap1["guest_env"]["DYLD_INSERT_LIBRARIES"] == expected_insert, cap1

# Test 3c: run-with-surface --shim-dylib --dry-run
rws_m3_dry = json.loads(
    subprocess.check_output(
        [
            direct_exec_bin,
            "run-with-surface",
            uikit_bin,
            "--shim-dylib", valid_shim,
            "--window-bin", win_bin,
            "--width", "430",
            "--height", "932",
            "--data-root", data_root,
            "--dry-run",
        ],
        text=True,
    )
)
assert rws_m3_dry["ok"] is True, rws_m3_dry
assert rws_m3_dry["milestone"] == 3, rws_m3_dry
assert rws_m3_dry["tier"] == "milestone3_interpose_ready", rws_m3_dry
assert rws_m3_dry["env"]["DYLD_INSERT_LIBRARIES"] == expected_insert, rws_m3_dry["env"]
assert f"DYLD_INSERT_LIBRARIES={expected_insert}" in rws_m3_dry["argv"], rws_m3_dry["argv"]

# Test 3d: run-with-surface --shim-dylib live mock Darling + real onix-ios-direct-surface
# (also poison parent env with DYLD_INSERT_LIBRARIES to verify scrubbing!)
poison_env = os.environ.copy()
poison_env["DYLD_INSERT_LIBRARIES"] = "/should/be/scrubbed.dylib"
poison_env["DYLD_ROOT_PATH"] = "/should/be/scrubbed/root"
rws_m3_live = json.loads(
    subprocess.check_output(
        [
            direct_exec_bin,
            "run-with-surface",
            uikit_bin,
            "--shim-dylib", valid_shim,
            "--surface-bin", surface_bin,
            "--width", "320",
            "--height", "240",
            "--data-root", data_root,
        ],
        text=True,
        env=poison_env,
    )
)
assert rws_m3_live["ok"] is True, rws_m3_live
assert rws_m3_live["milestone"] == 3, rws_m3_live
assert rws_m3_live["tier"] == "milestone3_interpose_ready", rws_m3_live
assert rws_m3_live["stdout"].strip() == "m3-mock-darling-ok", rws_m3_live
cap2 = json.loads(open(capture_path, "r", encoding="utf-8").read())
assert cap2["guest_env"]["DYLD_INSERT_LIBRARIES"] == expected_insert, cap2
assert cap2["guest_env"]["ONIX_DIRECT_SURFACE_SOCK"].startswith("/Volumes/SystemRoot/"), cap2
assert cap2["guest_env"]["ONIX_DIRECT_SURFACE_W"] == "320", cap2
assert cap2["guest_env"]["ONIX_DIRECT_SURFACE_H"] == "240", cap2

# Test 3e: run-with-surface rejects encrypted / macOS shim dylibs cleanly
for bad_shim in (enc_shim, macos_shim):
    bad_cp = subprocess.run(
        [
            direct_exec_bin,
            "run-with-surface",
            uikit_bin,
            "--shim-dylib", bad_shim,
            "--data-root", data_root,
            "--dry-run",
        ],
        capture_output=True,
        text=True,
        check=False,
    )
    assert bad_cp.returncode != 0, bad_cp
    assert json.loads(bad_cp.stdout)["ok"] is False, bad_cp.stdout

print("[PASS] Test 3: --shim-dylib tier upgrade (milestone3_interpose_ready) & Darling host-env isolation verified")
PYCLI

        # 3. Live end-to-end C11 test loading libonix_direct_surface_hosttest.so
        #    against real onix-ios-direct-surface & onix-ios-window
        cat > "$tmp/shim_e2e_test.c" <<'CE2E'
#include "onix_direct_surface_shim.h"

#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

static void paint_frame(uint8_t *buf, uint32_t w, uint32_t h, uint32_t seq) {
    for (uint32_t y = 0; y < h; y++) {
        uint8_t *row = buf + (size_t)y * (size_t)w * 4u;
        for (uint32_t x = 0; x < w; x++) {
            size_t off = (size_t)x * 4u;
            row[off + 0] = (uint8_t)((x * 7u + seq * 19u) & 0xFFu);
            row[off + 1] = (uint8_t)((y * 11u + seq * 31u) & 0xFFu);
            row[off + 2] = (uint8_t)(((x ^ y) + seq * 23u) & 0xFFu);
            row[off + 3] = 0xFFu;
        }
    }
}

int main(int argc, char **argv) {
    if (argc < 2) {
        fprintf(stderr, "usage: shim_e2e_test <surface_sock> [--auto-ctor]\n");
        return 2;
    }
    const char *sock = argv[1];
    int auto_ctor = (argc >= 3 && strcmp(argv[2], "--auto-ctor") == 0);

    if (auto_ctor) {
        onix_shim_stats_t st;
        if (onix_shim_get_stats(&st) != ONIX_SHIM_OK || !st.connected ||
            st.width != 128 || st.height != 96) {
            fprintf(stderr, "auto-ctor stats failed: conn=%u %ux%u\n", st.connected, st.width, st.height);
            return 10;
        }
        uint8_t *buf = malloc(128u * 96u * 4u);
        if (!buf) return 11;
        paint_frame(buf, 128, 96, 1);
        if (onix_shim_present_bgra(buf, 128, 96, 0) != ONIX_SHIM_OK) {
            fprintf(stderr, "auto-ctor present failed\n");
            free(buf);
            return 12;
        }
        free(buf);
        return 0;
    }

    if (onix_shim_init(sock, 160, 120) != ONIX_SHIM_OK) {
        fprintf(stderr, "onix_shim_init failed\n");
        return 3;
    }

    uint8_t *buf1 = malloc(160u * 120u * 4u);
    uint8_t *buf2 = malloc(240u * 180u * 4u);
    if (!buf1 || !buf2) return 4;

    for (uint32_t seq = 1; seq <= 3; seq++) {
        paint_frame(buf1, 160, 120, seq);
        if (onix_shim_present_bgra(buf1, 160, 120, 160u * 4u) != ONIX_SHIM_OK) {
            fprintf(stderr, "onix_shim_present_bgra(%u) failed\n", seq);
            return 5;
        }
    }

    if (onix_shim_resize(240, 180) != ONIX_SHIM_OK) {
        fprintf(stderr, "onix_shim_resize(240, 180) failed\n");
        return 6;
    }

    for (uint32_t seq = 4; seq <= 5; seq++) {
        paint_frame(buf2, 240, 180, seq);
        if (onix_shim_present_bgra(buf2, 240, 180, 240u * 4u) != ONIX_SHIM_OK) {
            fprintf(stderr, "onix_shim_present_bgra(%u) failed\n", seq);
            return 7;
        }
    }

    int saw_pointer = 0;
    int saw_quit = 0;
    for (int i = 0; i < 40 && !(saw_pointer && saw_quit); i++) {
        onix_input_event_t ev;
        int prc = onix_shim_poll_input(&ev, 100);
        if (prc == 1) {
            if (ev.kind == ONIX_INPUT_POINTER && ev.phase == ONIX_INPUT_PHASE_MOVE &&
                ev.x > 0.49 && ev.x < 0.51 && ev.y > 0.49 && ev.y < 0.51) {
                saw_pointer = 1;
            }
            if (ev.kind == ONIX_INPUT_QUIT) {
                saw_quit = 1;
            }
        }
    }

    onix_shim_stats_t stats;
    if (onix_shim_get_stats(&stats) != ONIX_SHIM_OK) {
        fprintf(stderr, "onix_shim_get_stats failed\n");
        return 8;
    }
    if (stats.abi_version != ONIX_SHIM_ABI_VERSION ||
        stats.frames_committed != 5 ||
        stats.resizes_completed != 1 ||
        stats.width != 240 || stats.height != 180 ||
        !saw_pointer || !saw_quit) {
        fprintf(stderr,
                "stats/input mismatch: frames=%llu resizes=%llu %ux%u ptr=%d quit=%d rx=%llu\n",
                (unsigned long long)stats.frames_committed,
                (unsigned long long)stats.resizes_completed,
                stats.width, stats.height, saw_pointer, saw_quit,
                (unsigned long long)stats.input_events_received);
        return 9;
    }

    if (onix_shim_shutdown() != ONIX_SHIM_OK) {
        fprintf(stderr, "onix_shim_shutdown failed\n");
        return 10;
    }

    free(buf1);
    free(buf2);
    printf("{\"ok\":true,\"frames\":%llu,\"resizes\":%llu,\"saw_pointer\":true,\"saw_quit\":true}\n",
           (unsigned long long)stats.frames_committed,
           (unsigned long long)stats.resizes_completed);
    return 0;
}
CE2E

        "$CC" -std=c11 -Wall -Wextra -Werror -O2 \
          -I"${directExec}/share/onix-ios-direct-exec/interpose" \
          -L"${directExec}/lib" -Wl,-rpath,"${directExec}/lib" \
          -o "$tmp/shim_e2e_test" "$tmp/shim_e2e_test.c" \
          -lonix_direct_surface_hosttest

        python3 - \
          "${directExec}/bin/onix-ios-direct-surface" \
          "${winClient}/bin/onix-ios-window" \
          "$tmp/shim_e2e_test" \
          "$tmp" <<"PYE2E"
import json
import os
import struct
import subprocess
import sys
import time

surface_bin, win_bin, e2e_bin, tmp = sys.argv[1:5]


def wait_sock(path: str, timeout: float = 5.0) -> None:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if os.path.exists(path):
            return
        time.sleep(0.02)
    raise RuntimeError(f"socket did not appear within {timeout}s: {path}")


def fnv1a_64(data: bytes) -> int:
    h = 14695981039346656037
    mask = (1 << 64) - 1
    for b in data:
        h ^= b
        h = (h * 1099511628211) & mask
    return h


def expected_frame(w: int, h: int, seq: int) -> bytes:
    buf = bytearray(w * h * 4)
    for y in range(h):
        row_off = y * w * 4
        for x in range(w):
            off = row_off + x * 4
            buf[off + 0] = (x * 7 + seq * 19) & 0xFF
            buf[off + 1] = (y * 11 + seq * 31) & 0xFF
            buf[off + 2] = ((x ^ y) + seq * 23) & 0xFF
            buf[off + 3] = 0xFF
    return bytes(buf)


# Test 4a: Explicit C11 API (init + present_bgra + resize + poll_input + shutdown)
surf_sock = os.path.join(tmp, "m3-surf.sock")
win_sock = os.path.join(tmp, "m3-win.sock")
sfbr_ring = os.path.join(tmp, "m3-direct.sfbr")
win_summary = os.path.join(tmp, "m3-win-summary.json")
sfbr_summary = os.path.join(tmp, "m3-sfbr-summary.json")

srv = subprocess.Popen(
    [
        surface_bin,
        "--surface-sock", surf_sock,
        "--window-sock", win_sock,
        "--sfbr-ring", sfbr_ring,
        "--frame-mode", "bgra",
        "--title", "B2-M3-INTERPOSE",
        "--wait-window",
        "--once",
    ],
    stdout=subprocess.PIPE,
    stderr=subprocess.PIPE,
    text=True,
)
try:
    wait_sock(surf_sock)
    wait_sock(win_sock)

    win = subprocess.Popen(
        [
            win_bin,
            "--socket", win_sock,
            "--headless-verify", "5",
            "--summary-file", win_summary,
        ],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )

    cli = subprocess.Popen(
        [e2e_bin, surf_sock],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )

    cli_out, cli_err = cli.communicate(timeout=20)
    win_out, win_err = win.communicate(timeout=20)
    srv_out, srv_err = srv.communicate(timeout=20)

    assert cli.returncode == 0, f"C11 shim_e2e_test failed: rc={cli.returncode} out={cli_out} err={cli_err}"
    assert win.returncode == 0, f"onix-ios-window failed: rc={win.returncode} out={win_out} err={win_err}"
    assert srv.returncode == 0, f"onix-ios-direct-surface failed: rc={srv.returncode} out={srv_out} err={srv_err}"
finally:
    if srv.poll() is None:
        srv.kill()

cli_doc = json.loads(cli_out)
assert cli_doc["ok"] is True and cli_doc["frames"] == 5 and cli_doc["resizes"] == 1, cli_doc
assert cli_doc["saw_pointer"] is True and cli_doc["saw_quit"] is True, cli_doc

# Exact FNV-1a pixel checksum verification for onix-ios-window-v1 BGRA stream
exp_xor = 0
for seq in (1, 2, 3):
    exp_xor ^= fnv1a_64(expected_frame(160, 120, seq))
frame5 = expected_frame(240, 180, 5)
exp_xor ^= fnv1a_64(expected_frame(240, 180, 4))
exp_xor ^= fnv1a_64(frame5)

win_doc = json.loads(open(win_summary, "r", encoding="utf-8").read())
assert win_doc["ok"] is True, win_doc
assert win_doc["protocol"] == "onix-ios-window-v1", win_doc
assert win_doc["frames_decoded"] == 5, win_doc
assert win_doc["bgra_frames"] == 5, win_doc
assert win_doc["last_width"] == 240 and win_doc["last_height"] == 180, win_doc
assert win_doc["last_title"] == "B2-M3-INTERPOSE", win_doc
assert win_doc["pixel_checksum"] == f"0x{exp_xor:016x}", (
    f"BGRA checksum mismatch: got {win_doc['pixel_checksum']}, expected 0x{exp_xor:016x}"
)

# Exact FNV-1a pixel checksum verification for SFBR v3 ring frame
with open(sfbr_ring, "rb") as rf:
    hdr = rf.read(64)
assert hdr[0:4] == b"SFBR", hdr[:4]
ver, slots, slot_bytes = struct.unpack_from("<III", hdr, 4)
assert ver == 3 and slots == 3 and slot_bytes >= 240 * 180 * 4, (ver, slots, slot_bytes)

subprocess.run(
    [
        win_bin,
        "--sfbr-ring", sfbr_ring,
        "--headless-verify", "1",
        "--summary-file", sfbr_summary,
    ],
    check=True,
    capture_output=True,
    text=True,
    timeout=15,
)
sfbr_doc = json.loads(open(sfbr_summary, "r", encoding="utf-8").read())
assert sfbr_doc["ok"] is True, sfbr_doc
assert sfbr_doc["protocol"] == "sfbr-direct-v3", sfbr_doc
assert sfbr_doc["last_width"] == 240 and sfbr_doc["last_height"] == 180, sfbr_doc
assert sfbr_doc["pixel_checksum"] == f"0x{fnv1a_64(frame5):016x}", sfbr_doc
print("[PASS] Test 4a: Live C11 libonix_direct_surface_hosttest.so -> onix-ios-direct-surface -> BGRA & SFBR v3 exact FNV-1a + input queue")

# Test 4b: Automatic __attribute__((constructor)) activation via ONIX_DIRECT_SURFACE_SOCK
ctor_surf_sock = os.path.join(tmp, "m3-ctor-surf.sock")
ctor_win_sock = os.path.join(tmp, "m3-ctor-win.sock")
ctor_summary = os.path.join(tmp, "m3-ctor-summary.json")

srv2 = subprocess.Popen(
    [
        surface_bin,
        "--surface-sock", ctor_surf_sock,
        "--window-sock", ctor_win_sock,
        "--frame-mode", "bgra",
        "--title", "B2-M3-CTOR",
        "--wait-window",
        "--once",
    ],
    stdout=subprocess.PIPE,
    stderr=subprocess.PIPE,
    text=True,
)
try:
    wait_sock(ctor_surf_sock)
    wait_sock(ctor_win_sock)

    win2 = subprocess.Popen(
        [
            win_bin,
            "--socket", ctor_win_sock,
            "--headless-verify", "1",
            "--summary-file", ctor_summary,
        ],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )

    ctor_env = os.environ.copy()
    ctor_env["ONIX_DIRECT_SURFACE_SOCK"] = ctor_surf_sock
    ctor_env["ONIX_DIRECT_SURFACE_W"] = "128"
    ctor_env["ONIX_DIRECT_SURFACE_H"] = "96"

    cli2 = subprocess.Popen(
        [e2e_bin, ctor_surf_sock, "--auto-ctor"],
        env=ctor_env,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )

    c2_out, c2_err = cli2.communicate(timeout=20)
    w2_out, w2_err = win2.communicate(timeout=20)
    s2_out, s2_err = srv2.communicate(timeout=20)

    assert cli2.returncode == 0, f"auto-ctor failed: rc={cli2.returncode} out={c2_out} err={c2_err}"
    assert win2.returncode == 0, f"auto-ctor window failed: rc={win2.returncode} err={w2_err}"
    assert srv2.returncode == 0, f"auto-ctor surface failed: rc={srv2.returncode} err={s2_err}"
finally:
    if srv2.poll() is None:
        srv2.kill()

ctor_doc = json.loads(open(ctor_summary, "r", encoding="utf-8").read())
assert ctor_doc["ok"] is True and ctor_doc["frames_decoded"] == 1, ctor_doc
assert ctor_doc["last_width"] == 128 and ctor_doc["last_height"] == 96, ctor_doc
assert ctor_doc["pixel_checksum"] == f"0x{fnv1a_64(expected_frame(128, 96, 1)):016x}", ctor_doc
print("[PASS] Test 4b: Automatic __attribute__((constructor)) activation via ONIX_DIRECT_SURFACE_SOCK verified")
PYE2E

        echo "layer-b2-m3-interpose-check passed" > "$out"
      '';
}
