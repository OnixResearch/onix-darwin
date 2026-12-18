# SPDX-License-Identifier: Apache-2.0
# Pure-sandbox checks for Layer B.2 Milestone 3 Pure-Linux Zero-Mac arm64
# iOS Simulator cross-compilation (`build-shim --target ios-sim-arm64` +
# `build-demo` using runtime-discovered clang + ld64.lld + clean-room
# libSystem.B.tbd, ZERO Apple SDKs, ZERO Nix store references to x86sim,
# qemu-vphone, clang, or lld in onix-ios-direct-exec's runtime closure).
{ pkgs, self, system, packages }:

let
  inherit (pkgs) lib;
in
lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
  layer-b2-m3-arm64-crossbuild-check =
    let
      directExec =
        packages.onix-ios-direct-exec
          or (import ../packages/onix-ios-direct-exec.nix { inherit pkgs system; }).onix-ios-direct-exec;
      winClient = packages.onix-ios-window;
    in
    pkgs.runCommand "onix-darwin-layer-b2-m3-arm64-crossbuild-check"
      {
        nativeBuildInputs = [
          pkgs.file
          pkgs.jq
          pkgs.llvmPackages.clang-unwrapped
          pkgs.llvmPackages.lld
          pkgs.python3
          pkgs.stdenv.cc
        ];
        exportReferencesGraph = [
          "direct-exec-refs"
          directExec
        ];
      }
      ''
        set -euo pipefail

        # 1. License firewall, version, installed clean-room assets & strict closure audit
        test "${directExec.meta.license.spdxId}" = "Apache-2.0"
        test -x "${directExec}/bin/onix-ios-direct-exec"
        test -x "${directExec}/bin/onix-ios-direct-surface"
        test -f "${directExec}/lib/libonix_direct_surface_hosttest.so"
        test -f "${directExec}/share/onix-ios-direct-exec/interpose/libSystem.B.tbd"
        test -f "${directExec}/share/onix-ios-direct-exec/interpose/onix_direct_surface_shim.c"
        test -f "${directExec}/share/onix-ios-direct-exec/interpose/onix_direct_surface_shim.h"
        test -f "${directExec}/share/onix-ios-direct-exec/interpose/onix_direct_demo_app.c"

        "${directExec}/bin/onix-ios-direct-exec" --version | grep -q "0.4.0"

        python3 - "${directExec}" direct-exec-refs <<"PYFW"
import sys

out_path, graph_path = sys.argv[1:3]
lines = [l.strip() for l in open(graph_path, "r", encoding="utf-8") if l.strip().startswith("/nix/store/")]
assert len(lines) >= 1, "Empty closure graph"
for sp in lines:
    if sp == out_path:
        continue
    low = sp.lower()
    for forbidden in ("x86sim", "qemu-vphone", "vphone", "clang", "lld", "llvm"):
        assert forbidden not in low, (
            f"CLOSURE FIREWALL VIOLATION: onix-ios-direct-exec runtime closure references {forbidden!r}: {sp}"
        )
print(f"[PASS] Strict runtime closure firewall verified ({len(lines)} store paths; zero x86sim/qemu-vphone/clang/lld/llvm)")
PYFW

        tmp="$(mktemp -d)"
        trap 'rm -rf "$tmp"' EXIT

        # 2. Pure-Linux zero-Mac arm64-apple-ios17.0-simulator build-shim & build-demo
        python3 - \
          "${directExec}/bin/onix-ios-direct-exec" \
          "${directExec}/bin/onix-ios-direct-surface" \
          "${directExec}/lib/libonix_direct_surface_hosttest.so" \
          "${winClient}/bin/onix-ios-window" \
          "$tmp" <<"PYXBUILD"
import json
import os
import subprocess
import sys
import time

direct_exec_bin, surface_bin, host_so, win_bin, tmp = sys.argv[1:6]

shim_out = os.path.join(tmp, "libonix_direct_surface.dylib")
demo_out = os.path.join(tmp, "onix-direct-demo-app")

# Test 1: build-shim --target ios-sim-arm64 (real arm64 PLATFORM_IOSSIMULATOR=7 MH_DYLIB)
shim_res = json.loads(
    subprocess.check_output(
        [
            direct_exec_bin,
            "build-shim",
            "--target", "ios-sim-arm64",
            "--output", shim_out,
        ],
        text=True,
    )
)
assert shim_res["ok"] is True, shim_res
assert shim_res["schema"] == "onix-ios-direct-exec-build-shim-v1", shim_res
assert shim_res["dry_run"] is False, shim_res
assert shim_res["target"] == "ios-sim-arm64", shim_res
assert shim_res["zero_mac_tbd_mode"] is True, shim_res
assert shim_res["sysroot_mode"] == "zero-sdk-tbd", shim_res
assert os.path.isfile(shim_out), shim_out

insp = json.loads(
    subprocess.check_output([direct_exec_bin, "inspect-shim", shim_out], text=True)
)
assert insp["ok"] is True, insp
assert insp["schema"] == "onix-ios-direct-exec-inspect-shim-v1", insp
assert insp["milestone3_ready"] is True, insp
assert insp["filetype"] == "MH_DYLIB", insp
assert insp["arch"] == "arm64", insp
assert insp["platform"] == "IOSSIMULATOR", insp
assert insp["platform_id"] == 7, insp
assert insp["encrypted"] is False, insp
assert insp["cryptid"] == 0, insp
assert "/usr/lib/libSystem.B.dylib" in insp["macho"]["slices"][0]["dylibs"], insp["macho"]
print("[PASS] Test 1: Pure-Linux zero-Mac arm64 build-shim -> inspect-shim verified (MH_DYLIB, arm64, IOSSIMULATOR, unencrypted)")

# Test 2: build-demo --shim <dylib> -> plan verification (real arm64 PLATFORM_IOSSIMULATOR=7 MH_EXECUTE)
demo_dry = json.loads(
    subprocess.check_output(
        [
            direct_exec_bin,
            "build-demo",
            "--shim", shim_out,
            "--output", demo_out,
            "--dry-run",
        ],
        text=True,
    )
)
assert demo_dry["ok"] is True and demo_dry["dry_run"] is True and demo_dry["zero_mac_tbd_mode"] is True, demo_dry

demo_res = json.loads(
    subprocess.check_output(
        [
            direct_exec_bin,
            "build-demo",
            "--shim", shim_out,
            "--output", demo_out,
        ],
        text=True,
    )
)
assert demo_res["ok"] is True, demo_res
assert demo_res["schema"] == "onix-ios-direct-exec-build-demo-v1", demo_res
assert demo_res["dry_run"] is False, demo_res
assert demo_res["zero_mac_tbd_mode"] is True, demo_res
assert demo_res["filetype"] == "MH_EXECUTE", demo_res
assert demo_res["arch"] == "arm64", demo_res
assert demo_res["platform"] == "IOSSIMULATOR", demo_res
assert demo_res["encrypted"] is False, demo_res
assert os.path.isfile(demo_out), demo_out

plan_res = json.loads(
    subprocess.check_output([direct_exec_bin, "plan", demo_out], text=True)
)
assert plan_res["ok"] is True, plan_res
assert plan_res["schema"] == "onix-ios-direct-exec-plan-v1", plan_res
assert plan_res["zero_springboard"] is True, plan_res
assert plan_res["arch"] == "arm64", plan_res
assert plan_res["platform"] == "IOSSIMULATOR", plan_res
assert plan_res["filetype"] == "MH_EXECUTE", plan_res
assert plan_res["encrypted"] is False, plan_res
assert plan_res["tier"] == "milestone1_direct_exec", plan_res
demo_dylibs = plan_res["macho"]["slices"][0]["dylibs"]
assert "/usr/lib/libSystem.B.dylib" in demo_dylibs, demo_dylibs
assert "@rpath/libonix_direct_surface.dylib" in demo_dylibs, demo_dylibs
print("[PASS] Test 2: Pure-Linux zero-Mac arm64 build-demo -> plan verified (MH_EXECUTE, arm64, IOSSIMULATOR, unencrypted, linked to shim)")

# Test 3: Live Linux host-test build & E2E run of onix_direct_demo_app.c -> onix-ios-direct-surface -> onix-ios-window
host_demo = os.path.join(tmp, "onix-direct-demo-app-hosttest")
host_demo_res = json.loads(
    subprocess.check_output(
        [
            direct_exec_bin,
            "build-demo",
            "--target", "linux-hosttest",
            "--shim", host_so,
            "--output", host_demo,
        ],
        text=True,
    )
)
assert host_demo_res["ok"] is True and os.path.isfile(host_demo), host_demo_res


def wait_sock(path: str, timeout: float = 5.0) -> None:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if os.path.exists(path):
            return
        time.sleep(0.02)
    raise RuntimeError(f"socket did not appear within {timeout}s: {path}")


surf_sock = os.path.join(tmp, "demo-surf.sock")
win_sock = os.path.join(tmp, "demo-win.sock")
win_summary = os.path.join(tmp, "demo-win-summary.json")

srv = subprocess.Popen(
    [
        surface_bin,
        "--surface-sock", surf_sock,
        "--window-sock", win_sock,
        "--frame-mode", "bgra",
        "--title", "ONIX-DIRECT-DEMO",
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
            "--headless-verify", "3",
            "--summary-file", win_summary,
        ],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )

    demo_proc = subprocess.Popen(
        [
            host_demo,
            "--sock", surf_sock,
            "--width", "320",
            "--height", "240",
            "--frames", "12",
            "--fps", "120",
        ],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )

    d_out, d_err = demo_proc.communicate(timeout=15)
    w_out, w_err = win.communicate(timeout=15)
    s_out, s_err = srv.communicate(timeout=15)

    assert demo_proc.returncode == 0, f"demo failed: rc={demo_proc.returncode} out={d_out} err={d_err}"
    assert win.returncode == 0, f"window failed: rc={win.returncode} out={w_out} err={w_err}"
    assert srv.returncode == 0, f"surface failed: rc={srv.returncode} out={s_out} err={s_err}"
finally:
    if srv.poll() is None:
        srv.kill()

demo_doc = json.loads(d_out.strip().splitlines()[-1])
assert demo_doc["ok"] is True and demo_doc["frames"] >= 3, demo_doc
win_doc = json.loads(open(win_summary, "r", encoding="utf-8").read())
assert win_doc["ok"] is True and win_doc["bgra_frames"] == 3, win_doc
assert win_doc["last_width"] == 320 and win_doc["last_height"] == 240, win_doc
print("[PASS] Test 3: Live interactive onix_direct_demo_app.c -> onix-ios-direct-surface -> onix-ios-window E2E verified")
PYXBUILD

        echo "layer-b2-m3-arm64-crossbuild-check passed" > "$out"
      '';
}
