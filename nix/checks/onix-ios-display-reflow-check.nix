# SPDX-License-Identifier: Apache-2.0
# Pure-sandbox checks for Pillar #3 (Zero-Letterbox Responsive Reflow + iPad
# Stage Manager External Display Out in `simfb` & `onix-ios-display-ctl`) and
# Seamless Wayland UX documentation (`docs/wayland-seamless-ux.md`):
#   1. Apache-2.0 closure firewall on `onix-ios-display-ctl` (zero x86sim/vphone refs)
#   2. Live `onix-ios-display-ctl reflow` across fractional scales (1.25, 1.5, 2.0):
#      - Exact even-aligned physical dimensions clamped to 320..7680
#      - Integer UIKit backing scale mapping (1, 2, 3)
#      - UIKit horizontal/vertical size-class transitions (compact <-> regular at 675pt)
#      - Live atomic SFBR v3 ring inode/dimension remap
#   3. All 5 built-in presets (`--list-presets --json` + live `half-split` & `ultrawide-stage`)
#   4. `simfb-multidisplay-resize.patch` validation:
#      - Contains `SIMFB_EXTERNAL_DISPLAY`, `d->type = 1`, `tvOut`/`external`, well-formed hunks
#      - Applies cleanly with GNU `patch --dry-run -p1 --fuzz=0` against pinned x86sim v0.9.0
#        when `x86sim-cli-daemons` source is present on x86_64-linux
#   5. `docs/wayland-seamless-ux.md` coverage of all 7 Seamless Wayland UX pillars
{ pkgs, self, system, packages }:

let
  inherit (pkgs) lib;
in
lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
  onix-ios-display-reflow-check =
    let
      displayCtl =
        packages.onix-ios-display-ctl
          or (import ../packages/onix-ios-display-ctl.nix { inherit pkgs system; }).onix-ios-display-ctl;
      x86simSimfb =
        if packages ? x86sim-cli-daemons && packages.x86sim-cli-daemons ? src then
          "${packages.x86sim-cli-daemons.src}/host/simfb/simfb.c"
        else
          "";
    in
    pkgs.runCommand "onix-darwin-onix-ios-display-reflow-check"
      {
        nativeBuildInputs = [
          pkgs.gnupatch
          pkgs.jq
          pkgs.python3
        ];
        exportReferencesGraph = [
          "display-ctl-refs"
          displayCtl
        ];
      }
      ''
        set -euo pipefail

        # 1. Apache-2.0 closure firewall for onix-ios-display-ctl (both x86_64-linux & aarch64-linux)
        test "${displayCtl.meta.license.spdxId}" = "Apache-2.0"
        test -x "${displayCtl}/bin/onix-ios-display-ctl"
        test -f "${displayCtl}/lib/libonix_display_reflow.dylib"
        test -f "${displayCtl}/share/onix-ios-display-ctl/reflow-shim/onix_display_reflow.c"
        "${displayCtl}/bin/onix-ios-display-ctl" --version | grep -Fq "0.3.0"

        python3 - "${displayCtl}" display-ctl-refs <<"PYFW"
import struct, sys

out_path, graph_path = sys.argv[1:3]
lines = [l.strip() for l in open(graph_path, "r", encoding="utf-8") if l.strip().startswith("/nix/store/")]
for sp in lines:
    if sp == out_path:
        continue
    low = sp.lower()
    assert "x86sim" not in low, f"LICENSE FIREWALL VIOLATION: onix-ios-display-ctl closure references {sp}"
    assert "qemu-vphone" not in low and "vphone" not in low, (
        f"LICENSE FIREWALL VIOLATION: onix-ios-display-ctl closure references {sp}"
    )
    assert "clang" not in low and "llvm" not in low and "lld-" not in low, (
        f"RUNTIME COMPILER LEAK: onix-ios-display-ctl closure references {sp}"
    )

# Verify libonix_display_reflow.dylib is a valid Mach-O 64-bit arm64 MH_DYLIB (zero Apple SDK)
dylib = f"{out_path}/lib/libonix_display_reflow.dylib"
raw = open(dylib, "rb").read()
magic, cputype, _sub, filetype = struct.unpack_from("<IIII", raw, 0)
assert magic == 0xFEEDFACF, f"unexpected Mach-O magic {magic:#x}"
assert cputype == 0x0100000C, f"unexpected CPU type {cputype:#x} (expected arm64)"
assert filetype == 6, f"unexpected filetype {filetype} (expected MH_DYLIB=6)"
for tok in (
    b"SBAppSwitcherDefaults",
    b"_bindAndRegisterDefaults",
    b"chamoisWindowingEnabled",
    b"medusaMultitaskingEnabled",
    b"ONIX_DISPLAY_REFLOW_WINDOWED_APPS",
    b"_BKDisplayInfo",
    b"BKCADisplayMonitor",
    b"reevaluateActiveDisplaysWithReason:",
):
    assert tok in raw, f"expected reflow shim hook token {tok!r} in {dylib}"
print(f"[PASS] Apache-2.0 closure firewall + arm64 Mach-O reflow shim verified for {out_path} ({len(lines)} store paths)")
PYFW

        # 2 & 3. Functional reflow + preset + SFBR atomic remap tests against live daemon
        tmp="$(mktemp -d)"
        trap 'rm -rf "$tmp"' EXIT

        python3 - \
          "${displayCtl}/bin/onix-ios-display-ctl" \
          "${displayCtl}/share/onix-ios-display-ctl/patches/simfb-multidisplay-resize.patch" \
          "${self}/docs/wayland-seamless-ux.md" \
          "${x86simSimfb}" \
          "$tmp" <<"PYTEST"
import json
import mmap
import os
import re
import shutil
import struct
import subprocess
import sys
import time

ctl_bin, patch_path, doc_path, x86sim_simfb, tmp = sys.argv[1:6]

SFBR_MAGIC = b"SFBR"
SFBR_OFF_VERSION = 4
SFBR_OFF_SEQ = 32
SFBR_OFF_SLOT_DESCS = 64
SFBR_SLOT_DESC_SIZE = 32
SFBR_SLOT_DESC_STRUCT = struct.Struct("<QQIIII")


def wait_for_file(path: str, timeout: float = 5.0):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if os.path.exists(path):
            return
        time.sleep(0.02)
    raise AssertionError(f"timed out waiting for {path}")


def read_sfbr_dims(path: str):
    st = os.stat(path)
    fd = os.open(path, os.O_RDONLY)
    try:
        mm = mmap.mmap(fd, st.st_size, access=mmap.ACCESS_READ)
        try:
            assert mm[0:4] == SFBR_MAGIC
            ver, slots, slot_bytes = struct.unpack_from("<III", mm, SFBR_OFF_VERSION)
            assert ver == 3 and slots == 3 and slot_bytes > 0
            seq, latest = struct.unpack_from("<QI", mm, SFBR_OFF_SEQ)
            desc_off = SFBR_OFF_SLOT_DESCS + SFBR_SLOT_DESC_SIZE * latest
            sseq, _pub_ns, w, h, stride, _age = SFBR_SLOT_DESC_STRUCT.unpack_from(mm, desc_off)
            assert sseq == seq and stride >= w * 4
            return {"width": w, "height": h, "seq": seq, "ino": st.st_ino, "size": st.st_size}
        finally:
            mm.close()
    finally:
        os.close(fd)


def run_ctl(*args, expect_ok: bool = True):
    res = subprocess.run([ctl_bin, *args], capture_output=True, text=True, timeout=15)
    if expect_ok:
        assert res.returncode == 0, f"cmd {args} failed ({res.returncode}): {res.stdout} {res.stderr}"
    else:
        assert res.returncode != 0, f"cmd {args} unexpectedly succeeded: {res.stdout}"
    return json.loads(res.stdout)


# =====================================================================
# A. Verify --list-presets --json (both `preset --list-presets` & top-level)
# =====================================================================
expected_presets = {
    "compact-tile": ("430x932@3", 1290, 2796, 3, "compact", "regular"),
    "half-split": ("960x1040@2", 1920, 2080, 2, "regular", "regular"),
    "ipad-regular": ("1194x834@2", 2388, 1668, 2, "regular", "regular"),
    "ultrawide-stage": ("2560x1080@2", 5120, 2160, 2, "regular", "regular"),
    "4k-external": ("3840x2160@2", 7680, 4320, 2, "regular", "regular"),
}

for cmd_args in (["preset", "--list-presets", "--json"], ["--list-presets", "--json"]):
    pl = run_ctl(*cmd_args)
    assert pl["ok"] is True and pl["protocol"] == "onix-simfb-ctrl-v1", pl
    presets = pl["presets"]
    assert set(presets.keys()) == set(expected_presets.keys()), presets.keys()
    for name, (spec, pw, ph, sc, hcls, vcls) in expected_presets.items():
        p = presets[name]
        assert p["spec"] == spec, p
        assert p["physical_width"] == pw and p["physical_height"] == ph, p
        assert p["physical_width"] % 2 == 0 and p["physical_height"] % 2 == 0, p
        assert p["uikit_scale"] == sc, p
        assert p["horizontal_size_class"] == hcls and p["vertical_size_class"] == vcls, p
        assert p["zero_letterbox"] is True and p["even_aligned"] is True, p
print("[PASS] All 5 reflow presets verified via --list-presets --json")


# =====================================================================
# B. Live daemon with --synthetic-sfbr: fractional scales & size-class transitions
# =====================================================================
tb = os.path.join(tmp, "reflow-sfbr")
os.makedirs(tb, exist_ok=True)
sock_b = os.path.join(tb, "ctrl.sock")
ring_b = os.path.join(tb, "simfb.ring")
ready_b = os.path.join(tb, "ready.json")

srv_b = subprocess.Popen(
    [
        ctl_bin, "serve",
        "--ctrl-sock", sock_b,
        "--synthetic-sfbr", ring_b,
        "--width", "400",
        "--height", "600",
        "--scale", "2.0",
        "--fps", "30",
        "--ready-file", ready_b,
    ],
    stdout=subprocess.PIPE,
    stderr=subprocess.PIPE,
)
try:
    wait_for_file(ready_b)
    wait_for_file(ring_b)
    d0 = read_sfbr_dims(ring_b)
    assert d0["width"] == 400 and d0["height"] == 600, d0

    # 1. Fractional scale 1.25 -> odd logical dims snap to exact even physical dims, uikit_scale=1, compact
    r1 = run_ctl("reflow", "--sock", sock_b, "--display", "0", "--logical-size", "431x933", "--scale", "1.25")
    assert r1["ok"] is True and r1["cmd"] == "display-reflow", r1
    rf1 = r1["reflow"]
    assert rf1["physical_width"] == 540 and rf1["physical_height"] == 1166, rf1
    assert rf1["physical_width"] % 2 == 0 and rf1["physical_height"] % 2 == 0, rf1
    assert rf1["uikit_scale"] == 1, rf1
    assert rf1["horizontal_size_class"] == "compact" and rf1["vertical_size_class"] == "regular", rf1
    assert rf1["zero_letterbox"] is True and rf1["letterbox_pixels"] == {"horizontal": 0, "vertical": 0}, rf1
    d1 = read_sfbr_dims(ring_b)
    assert d1["width"] == 540 and d1["height"] == 1166 and d1["ino"] != d0["ino"] and d1["seq"] > d0["seq"], d1

    # 2. Breakpoint transition across 675pt at fractional scale 1.5 (uikit_scale=2):
    #    674x900@1.5 -> 1012x1350 (compact) -> 675x901@1.5 -> 1012x1352 (regular)
    r2a = run_ctl("reflow", "--sock", sock_b, "--display", "0", "--logical-size", "674x900", "--scale", "1.5")
    assert r2a["reflow"]["physical_width"] == 1012 and r2a["reflow"]["physical_height"] == 1350, r2a
    assert r2a["reflow"]["uikit_scale"] == 2 and r2a["reflow"]["horizontal_size_class"] == "compact", r2a
    d2a = read_sfbr_dims(ring_b)
    assert d2a["width"] == 1012 and d2a["height"] == 1350 and (d2a["ino"], d2a["size"]) != (d1["ino"], d1["size"]), d2a

    r2b = run_ctl("reflow", "--sock", sock_b, "--display", "0", "--logical-size", "675x901", "--scale", "1.5")
    assert r2b["reflow"]["physical_width"] == 1012 and r2b["reflow"]["physical_height"] == 1352, r2b
    assert r2b["reflow"]["uikit_scale"] == 2 and r2b["reflow"]["horizontal_size_class"] == "regular", r2b
    d2 = read_sfbr_dims(ring_b)
    assert d2["width"] == 1012 and d2["height"] == 1352 and (d2["ino"], d2["size"]) != (d2a["ino"], d2a["size"]), d2

    # 3. Fractional scale 2.0 + vertical compact check (landscape phone-height)
    r3 = run_ctl("reflow", "--sock", sock_b, "--display", "0", "--logical-size", "844x390", "--scale", "2.0")
    assert r3["reflow"]["physical_width"] == 1688 and r3["reflow"]["physical_height"] == 780, r3
    assert r3["reflow"]["uikit_scale"] == 2, r3
    assert r3["reflow"]["horizontal_size_class"] == "regular" and r3["reflow"]["vertical_size_class"] == "compact", r3

    # 4. Apply `half-split` preset live against synthetic SFBR daemon (960x1040@2 -> 1920x2080)
    p1 = run_ctl("preset", "half-split", "--sock", sock_b, "--display", "0")
    assert p1["ok"] is True and p1["preset"] == "half-split", p1
    assert p1["display"]["width"] == 1920 and p1["display"]["height"] == 2080, p1
    assert p1["reflow"]["horizontal_size_class"] == "regular" and p1["reflow"]["uikit_scale"] == 2, p1
    d3 = read_sfbr_dims(ring_b)
    assert d3["width"] == 1920 and d3["height"] == 2080 and (d3["ino"], d3["size"]) != (d2["ino"], d2["size"]), d3

    # 5. Bounds clamping check (min 320, max 7680)
    rc_lo = run_ctl("reflow", "--sock", sock_b, "--display", "0", "--logical-size", "100x120", "--scale", "1.0")
    assert rc_lo["reflow"]["physical_width"] == 320 and rc_lo["reflow"]["physical_height"] == 320, rc_lo
    assert rc_lo["reflow"]["clamped"] is True, rc_lo

    run_ctl("client", "--ctrl-sock", sock_b, "shutdown")
    assert srv_b.wait(timeout=5) == 0
finally:
    if srv_b.poll() is None:
        srv_b.terminate()
        srv_b.wait(timeout=5)
print("[PASS] Live reflow fractional scales (1.25/1.5/2.0), compact<->regular transitions, SFBR remap, and half-split preset")


# =====================================================================
# C. Large Stage Manager presets (`ultrawide-stage`, `4k-external`) & secondary display
# =====================================================================
tc = os.path.join(tmp, "reflow-stage")
os.makedirs(tc, exist_ok=True)
sock_c = os.path.join(tc, "ctrl.sock")
ready_c = os.path.join(tc, "ready.json")

srv_c = subprocess.Popen(
    [
        ctl_bin, "serve",
        "--ctrl-sock", sock_c,
        "--width", "1194",
        "--height", "834",
        "--scale", "2.0",
        "--ready-file", ready_c,
    ],
    stdout=subprocess.PIPE,
    stderr=subprocess.PIPE,
)
try:
    wait_for_file(ready_c)

    # Add external Stage Manager display (display_id 1) and apply `ultrawide-stage`
    add_ext = run_ctl("client", "--ctrl-sock", sock_c, "add", "--display-id", "1", "--width", "2560", "--height", "1440", "--scale", "2.0")
    assert add_ext["display"]["type"] == 1, add_ext

    puw = run_ctl("preset", "ultrawide-stage", "--sock", sock_c, "--display", "1")
    assert puw["ok"] is True and puw["preset"] == "ultrawide-stage", puw
    assert puw["display"]["display_id"] == 1 and puw["display"]["width"] == 5120 and puw["display"]["height"] == 2160, puw
    assert puw["reflow"]["uikit_scale"] == 2 and puw["reflow"]["horizontal_size_class"] == "regular", puw

    p4k = run_ctl("preset", "4k-external", "--sock", sock_c, "--display", "1")
    assert p4k["ok"] is True and p4k["display"]["width"] == 7680 and p4k["display"]["height"] == 4320, p4k

    # Max clamp check (5000x5000@2 -> 7680x7680)
    rc_hi = run_ctl("reflow", "--sock", sock_c, "--display", "1", "--logical-size", "5000x5000", "--scale", "2.0")
    assert rc_hi["reflow"]["physical_width"] == 7680 and rc_hi["reflow"]["physical_height"] == 7680, rc_hi
    assert rc_hi["reflow"]["clamped"] is True, rc_hi

    st_c = run_ctl("client", "--ctrl-sock", sock_c, "status")
    assert st_c["stats"]["reflow_count"] == 3, st_c

    run_ctl("client", "--ctrl-sock", sock_c, "shutdown")
    assert srv_c.wait(timeout=5) == 0
finally:
    if srv_c.poll() is None:
        srv_c.terminate()
        srv_c.wait(timeout=5)
print("[PASS] Stage Manager external display presets (ultrawide-stage, 4k-external) and upper clamp verified")


# =====================================================================
# D. Verify simfb-multidisplay-resize.patch structure + live GNU patch dry-run
# =====================================================================
patch_txt = open(patch_path, "r", encoding="utf-8").read()
for needle in (
    "SPDX-License-Identifier: GPL-3.0-or-later",
    "--- a/host/simfb/simfb.c",
    "+++ b/host/simfb/simfb.c",
    "#define MAX_DISPLAYS 8",
    "SIMFB_EXTERNAL_DISPLAY",
    "d->type = 1;",
    '"tvOut"',
    '"external"',
    "SIMFB_CTRL_SOCK",
    "SFBConnectionSetDisplayUpdatedHandler",
):
    assert needle in patch_txt, f"simfb patch missing required marker: {needle}"

# Validate unified diff hunk line counts on ALL architectures
hunk_re = re.compile(r"^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@")
lines = patch_txt.splitlines()
idx = 0
hunk_count = 0
while idx < len(lines):
    m = hunk_re.match(lines[idx])
    if m:
        hunk_count += 1
        old_exp = int(m.group(2)) if m.group(2) is not None else 1
        new_exp = int(m.group(4)) if m.group(4) is not None else 1
        old_seen = new_seen = 0
        idx += 1
        while idx < len(lines) and not lines[idx].startswith(("@@ ", "--- ", "+++ ")):
            ln = lines[idx]
            if ln.startswith("-"):
                old_seen += 1
            elif ln.startswith("+"):
                new_seen += 1
            elif ln.startswith(" ") or ln == "":
                old_seen += 1
                new_seen += 1
            elif ln.startswith("\\"):
                pass
            else:
                raise AssertionError(f"unexpected line inside diff hunk {hunk_count}: {ln!r}")
            idx += 1
        assert old_seen == old_exp and new_seen == new_exp, (
            f"hunk {hunk_count} line count mismatch: expected -{old_exp}/+{new_exp}, got -{old_seen}/+{new_seen}"
        )
    else:
        idx += 1
assert hunk_count >= 5, f"expected >= 5 hunks in simfb patch, got {hunk_count}"

if x86sim_simfb and os.path.isfile(x86sim_simfb):
    pdir = os.path.join(tmp, "x86sim-patch-test")
    os.makedirs(os.path.join(pdir, "host/simfb"), exist_ok=True)
    dst_simfb = os.path.join(pdir, "host/simfb/simfb.c")
    shutil.copy2(x86sim_simfb, dst_simfb)
    os.chmod(dst_simfb, 0o644)
    with open(patch_path, "rb") as pfp:
        pres = subprocess.run(
            ["patch", "--dry-run", "-p1", "--fuzz=0", "-d", pdir],
            stdin=pfp,
            capture_output=True,
            text=True,
            timeout=15,
        )
    assert pres.returncode == 0, f"GNU patch --dry-run --fuzz=0 failed:\n{pres.stdout}\n{pres.stderr}"
    assert "Hunk #" not in pres.stdout and "offset" not in pres.stdout.lower(), (
        f"expected zero-fuzz zero-offset apply, got:\n{pres.stdout}"
    )
    print(f"[PASS] simfb-multidisplay-resize.patch verified ({hunk_count} hunks, zero-fuzz GNU patch --dry-run against x86sim v0.9.0)")
else:
    print(f"[PASS] simfb-multidisplay-resize.patch verified ({hunk_count} hunks, structure + markers validated)")


# =====================================================================
# E. Verify docs/wayland-seamless-ux.md covers all 7 Seamless Wayland pillars
# =====================================================================
assert os.path.isfile(doc_path), f"missing {doc_path}"
doc_txt = open(doc_path, "r", encoding="utf-8").read()
for marker in (
    "Pillar 1",
    "Pillar 2",
    "Pillar 3",
    "Pillar 4",
    "Pillar 5",
    "Pillar 6",
    "Pillar 7",
    "xdg-toplevel-icon-v1",
    "zxdg-decoration-manager-v1",
    "xdg-activation-v1",
    "wp-cursor-shape-v1",
    "zwp-primary-selection-v1",
    "zwp-pointer-gestures-v1",
    "onix-ios-display-ctl reflow",
    "SIMFB_EXTERNAL_DISPLAY",
    "display-out",
    "--duo-auto-fold",
    "axis_value120",
    "Ctrl+Q",
    "wl_data_device",
    "~/Downloads",
    "~/Documents",
    "~/Pictures",
    "onix-iosd",
    ".desktop",
    "wl_surface.frame",
    "XDG_TOPLEVEL_STATE_SUSPENDED",
    "Hyprland",
    "Niri",
    "Sway",
    "nix run 'github:OnixResearch/onix-darwin",
):
    assert marker in doc_txt, f"docs/wayland-seamless-ux.md missing expected content: {marker}"
print("[PASS] docs/wayland-seamless-ux.md verified across all 7 pillars and compositor snippets")
PYTEST

        echo "onix-ios-display-reflow-check passed" > "$out"
      '';
}
