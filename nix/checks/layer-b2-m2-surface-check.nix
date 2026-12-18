# SPDX-License-Identifier: Apache-2.0
# Pure-sandbox checks for Layer B.2 Milestone 2:
# - onix-ios-direct-surface (C11, POSIX/libc only, SCM_RIGHTS memfd IOSurface
#   registry, mid-stream RESIZE_SURFACE, MSG_FRAME_BGRA + MSG_FRAME_DMABUF_FD
#   forwarding to onix-ios-window --headless-verify 5, SFBR v3 3-slot shm ring,
#   and bidirectional NDJSON input relay)
# - onix-ios-direct-exec run-with-surface --dry-run & smoke-runtime-binary
# - Apache-2.0 closure firewall (zero x86sim / qemu-vphone store refs)
{ pkgs, self, system, packages }:

let
  inherit (pkgs) lib;
in
lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
  layer-b2-m2-surface-check =
    let
      directExec =
        packages.onix-ios-direct-exec
          or (import ../packages/onix-ios-direct-exec.nix { inherit pkgs system; }).onix-ios-direct-exec;
      winClient = packages.onix-ios-window;
    in
    pkgs.runCommand "onix-darwin-layer-b2-m2-surface-check"
      {
        nativeBuildInputs = [
          pkgs.file
          pkgs.jq
          pkgs.python3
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

        # 1. License firewall & binary sanity: strictly Apache-2.0, ZERO store refs
        #    to x86sim or qemu-vphone anywhere in closure.
        test "${directExec.meta.license.spdxId}" = "Apache-2.0"
        test "${winClient.meta.license.spdxId}" = "Apache-2.0"
        test -x "${directExec}/bin/onix-ios-direct-exec"
        test -x "${directExec}/bin/onix-ios-direct-surface"
        test -x "${winClient}/bin/onix-ios-window"
        file "${directExec}/bin/onix-ios-direct-surface" | grep -q "ELF 64-bit"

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
    "onix-ios-direct-surface",
    "CREATE_SURFACE",
    "COMMIT_SURFACE",
    "RESIZE_SURFACE",
    "DESTROY_SURFACE",
    "SCM_RIGHTS",
    "run-with-surface",
    "smoke-runtime-binary",
):
    assert needle in doc_txt, f"docs/layer-b-native-execution.md missing required Milestone 2 term: {needle}"
print("[PASS] Milestone 2 documentation terms verified")
PYFW

        # 2. Functional end-to-end tests in pure sandbox
        tmp="$(mktemp -d)"
        trap 'rm -rf "$tmp"' EXIT

        python3 - \
          "${directExec}/bin/onix-ios-direct-surface" \
          "${directExec}/bin/onix-ios-direct-exec" \
          "${winClient}/bin/onix-ios-window" \
          "$tmp" <<"PYTEST"
import json
import os
import stat
import struct
import subprocess
import sys
import time

surface_bin, direct_exec_bin, win_bin, tmp = sys.argv[1:5]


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


def expected_self_test_frame(w: int, h: int, seq: int) -> bytes:
    buf = bytearray(w * h * 4)
    for y in range(h):
        row_off = y * w * 4
        for x in range(w):
            off = row_off + x * 4
            buf[off + 0] = (x * 3 + seq * 17) & 0xFF
            buf[off + 1] = (y * 5 + seq * 29) & 0xFF
            buf[off + 2] = ((x ^ y) + seq * 13) & 0xFF
            buf[off + 3] = 0xFF
    return bytes(buf)


# ==============================================================================
# Test 1: MSG_FRAME_BGRA + SFBR v3 3-slot ring + dynamic resize + input relay
# ==============================================================================

surf_sock_1 = os.path.join(tmp, "surf-bgra.sock")
win_sock_1 = os.path.join(tmp, "win-bgra.sock")
sfbr_ring_1 = os.path.join(tmp, "direct-bgra.sfbr")
input_log_1 = os.path.join(tmp, "input-bgra.ndjson")
win_summary_1 = os.path.join(tmp, "win-bgra-summary.json")
client_report_1 = os.path.join(tmp, "client-bgra-report.json")
sfbr_summary_1 = os.path.join(tmp, "sfbr-summary.json")

srv1 = subprocess.Popen(
    [
        surface_bin,
        "--surface-sock", surf_sock_1,
        "--window-sock", win_sock_1,
        "--sfbr-ring", sfbr_ring_1,
        "--frame-mode", "bgra",
        "--title", "B2-M2-BGRA",
        "--wait-window",
        "--once",
        "--input-log", input_log_1,
    ],
    stdout=subprocess.PIPE,
    stderr=subprocess.PIPE,
    text=True,
)
try:
    wait_sock(surf_sock_1)
    wait_sock(win_sock_1)

    win1 = subprocess.Popen(
        [
            win_bin,
            "--socket", win_sock_1,
            "--headless-verify", "5",
            "--summary-file", win_summary_1,
        ],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )

    cli1 = subprocess.Popen(
        [
            surface_bin,
            "--self-test-client",
            "--surface-sock", surf_sock_1,
            "--width", "160",
            "--height", "120",
            "--frames", "5",
            "--resize-at", "4",
            "--resize-width", "240",
            "--resize-height", "180",
            "--frame-delay-ms", "25",
            "--wait-input-ms", "2000",
            "--client-report", client_report_1,
        ],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )

    cli1_out, cli1_err = cli1.communicate(timeout=20)
    win1_out, win1_err = win1.communicate(timeout=20)
    srv1_out, srv1_err = srv1.communicate(timeout=20)

    assert cli1.returncode == 0, f"self-test-client failed: rc={cli1.returncode} out={cli1_out} err={cli1_err}"
    assert win1.returncode == 0, f"onix-ios-window failed: rc={win1.returncode} out={win1_out} err={win1_err}"
    assert srv1.returncode == 0, f"onix-ios-direct-surface failed: rc={srv1.returncode} out={srv1_out} err={srv1_err}"
finally:
    if srv1.poll() is None:
        srv1.kill()

# Verify exact FNV-1a pixel checksum across 3 frames of 160x120 + 2 frames of 240x180
exp_xor = 0
for seq in (1, 2, 3):
    exp_xor ^= fnv1a_64(expected_self_test_frame(160, 120, seq))
frame5_bytes = expected_self_test_frame(240, 180, 5)
exp_xor ^= fnv1a_64(expected_self_test_frame(240, 180, 4))
exp_xor ^= fnv1a_64(frame5_bytes)
assert exp_xor != 0

win_doc_1 = json.loads(open(win_summary_1, "r", encoding="utf-8").read())
assert win_doc_1["ok"] is True, win_doc_1
assert win_doc_1["protocol"] == "onix-ios-window-v1", win_doc_1
assert win_doc_1["header_bytes"] == 20, win_doc_1
assert win_doc_1["frames_decoded"] == 5, win_doc_1
assert win_doc_1["bgra_frames"] == 5, win_doc_1
assert win_doc_1["meta_frames"] >= 1, win_doc_1
assert win_doc_1["last_width"] == 240, win_doc_1
assert win_doc_1["last_height"] == 180, win_doc_1
assert win_doc_1["last_title"] == "B2-M2-BGRA", win_doc_1
assert win_doc_1["pixel_checksum"] == f"0x{exp_xor:016x}", (
    f"checksum mismatch: got {win_doc_1['pixel_checksum']}, expected 0x{exp_xor:016x}"
)

cli_doc_1 = json.loads(open(client_report_1, "r", encoding="utf-8").read())
assert cli_doc_1["ok"] is True, cli_doc_1
assert cli_doc_1["protocol"] == "onix-direct-surface-v1", cli_doc_1
assert cli_doc_1["frames_committed"] == 5, cli_doc_1
assert cli_doc_1["initial_width"] == 160 and cli_doc_1["initial_height"] == 120, cli_doc_1
assert cli_doc_1["final_width"] == 240 and cli_doc_1["final_height"] == 180, cli_doc_1
assert cli_doc_1["resized"] is True, cli_doc_1
assert cli_doc_1["scm_rights_fds_received"] == 2, cli_doc_1
assert cli_doc_1["input_events_received"] >= 2, cli_doc_1
assert cli_doc_1["saw_mouse_move"] is True, cli_doc_1
assert cli_doc_1["saw_quit"] is True, cli_doc_1

input_lines = [l.strip() for l in open(input_log_1, "r", encoding="utf-8") if l.strip()]
assert any('"mouse_move"' in l for l in input_lines), input_lines
assert any('"quit"' in l for l in input_lines), input_lines

# Verify SFBR v3 3-slot shared-memory ring published by onix-ios-direct-surface
with open(sfbr_ring_1, "rb") as rf:
    hdr = rf.read(64)
assert hdr[0:4] == b"SFBR", hdr[:4]
sfbr_ver, sfbr_slots, sfbr_slot_bytes = struct.unpack_from("<III", hdr, 4)
sfbr_seq, sfbr_latest = struct.unpack_from("<QI", hdr, 32)
assert sfbr_ver == 3 and sfbr_slots == 3 and sfbr_slot_bytes >= 240 * 180 * 4, (
    sfbr_ver, sfbr_slots, sfbr_slot_bytes
)
assert sfbr_seq >= 1 and sfbr_latest < 3, (sfbr_seq, sfbr_latest)

sfbr_cp = subprocess.run(
    [
        win_bin,
        "--sfbr-ring", sfbr_ring_1,
        "--headless-verify", "1",
        "--summary-file", sfbr_summary_1,
    ],
    capture_output=True,
    text=True,
    check=True,
    timeout=15,
)
sfbr_doc = json.loads(open(sfbr_summary_1, "r", encoding="utf-8").read())
assert sfbr_doc["ok"] is True, sfbr_doc
assert sfbr_doc["protocol"] == "sfbr-direct-v3", sfbr_doc
assert sfbr_doc["last_width"] == 240 and sfbr_doc["last_height"] == 180, sfbr_doc
assert sfbr_doc["pixel_checksum"] == f"0x{fnv1a_64(frame5_bytes):016x}", sfbr_doc
print("[PASS] Test 1: MSG_FRAME_BGRA + SFBR v3 ring + mid-stream resize + exact FNV-1a + input NDJSON relay")

# ==============================================================================
# Test 2: Zero-copy MSG_FRAME_DMABUF_FD SCM_RIGHTS forwarding + mid-stream resize
# ==============================================================================

surf_sock_2 = os.path.join(tmp, "surf-dmabuf.sock")
win_sock_2 = os.path.join(tmp, "win-dmabuf.sock")
win_summary_2 = os.path.join(tmp, "win-dmabuf-summary.json")
client_report_2 = os.path.join(tmp, "client-dmabuf-report.json")

srv2 = subprocess.Popen(
    [
        surface_bin,
        "--surface-sock", surf_sock_2,
        "--window-sock", win_sock_2,
        "--frame-mode", "dmabuf",
        "--title", "B2-M2-DMABUF",
        "--wait-window",
        "--once",
    ],
    stdout=subprocess.PIPE,
    stderr=subprocess.PIPE,
    text=True,
)
try:
    wait_sock(surf_sock_2)
    wait_sock(win_sock_2)

    win2 = subprocess.Popen(
        [
            win_bin,
            "--socket", win_sock_2,
            "--headless-verify", "5",
            "--summary-file", win_summary_2,
        ],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )

    cli2 = subprocess.Popen(
        [
            surface_bin,
            "--self-test-client",
            "--surface-sock", surf_sock_2,
            "--width", "160",
            "--height", "120",
            "--frames", "5",
            "--resize-at", "4",
            "--resize-width", "240",
            "--resize-height", "180",
            "--frame-delay-ms", "25",
            "--wait-input-ms", "2000",
            "--client-report", client_report_2,
        ],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )

    cli2_out, cli2_err = cli2.communicate(timeout=20)
    win2_out, win2_err = win2.communicate(timeout=20)
    srv2_out, srv2_err = srv2.communicate(timeout=20)

    assert cli2.returncode == 0, f"dmabuf self-test-client failed: {cli2_err}"
    assert win2.returncode == 0, f"dmabuf onix-ios-window failed: {win2_err}"
    assert srv2.returncode == 0, f"dmabuf server failed: {srv2_err}"
finally:
    if srv2.poll() is None:
        srv2.kill()

win_doc_2 = json.loads(open(win_summary_2, "r", encoding="utf-8").read())
assert win_doc_2["ok"] is True, win_doc_2
assert win_doc_2["frames_decoded"] == 5, win_doc_2
assert win_doc_2["dmabuf_frames"] == 5, win_doc_2
assert win_doc_2["last_width"] == 240 and win_doc_2["last_height"] == 180, win_doc_2
assert win_doc_2["pixel_checksum"] != "0x0000000000000000", win_doc_2

cli_doc_2 = json.loads(open(client_report_2, "r", encoding="utf-8").read())
assert cli_doc_2["ok"] is True, cli_doc_2
assert cli_doc_2["scm_rights_fds_received"] == 2, cli_doc_2
assert cli_doc_2["saw_mouse_move"] is True and cli_doc_2["saw_quit"] is True, cli_doc_2
print("[PASS] Test 2: Zero-copy MSG_FRAME_DMABUF_FD SCM_RIGHTS forwarding + mid-stream resize + input relay")

# ==============================================================================
# Test 3: onix-ios-direct-exec run-with-surface --dry-run & smoke-runtime-binary
# ==============================================================================

MH_MAGIC_64 = 0xFEEDFACF
CPU_TYPE_ARM64 = 0x0100000C
MH_EXECUTE = 2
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


def build_macho_arm64(platform: int, dylibs, cryptid: int = 0) -> bytes:
    cmds = [
        struct.pack("<IIIIII", LC_BUILD_VERSION, 24, platform, pack_ver(18), pack_ver(18, 2), 0)
    ]
    for d in dylibs:
        cmds.append(mk_load_dylib(d))
    cmds.append(struct.pack("<IIIIII", LC_ENCRYPTION_INFO_64, 24, 0x4000, 0x1000, cryptid, 0))
    blob = b"".join(cmds)
    hdr = struct.pack("<IiiIIIII", MH_MAGIC_64, CPU_TYPE_ARM64, 0, MH_EXECUTE, len(cmds), len(blob), 0x200085, 0)
    return hdr + blob


data_root = os.path.join(tmp, "mock-data-root")
runtime_root = os.path.join(data_root, "runtimes", "ios-27.2-24B8117-arm64", "RuntimeRoot")
os.makedirs(os.path.join(runtime_root, "usr", "lib"), exist_ok=True)
os.makedirs(os.path.join(runtime_root, "usr", "bin"), exist_ok=True)
os.makedirs(os.path.join(runtime_root, "System", "Library", "Caches", "com.apple.dyld"), exist_ok=True)
for fw in ("Foundation", "Metal", "UIKit", "QuartzCore"):
    os.makedirs(os.path.join(runtime_root, "System", "Library", "Frameworks", f"{fw}.framework"), exist_ok=True)

with open(os.path.join(runtime_root, "usr", "lib", "dyld_sim"), "wb") as fh:
    fh.write(b"\xCF\xFA\xED\xFE" + b"\x00" * 60)
with open(os.path.join(runtime_root, "System", "Library", "Caches", "com.apple.dyld", "dyld_sim_shared_cache_arm64"), "wb") as fh:
    fh.write(b"dyld_v1   arm64" + b"\x00" * 48)

# Synthetic usr/bin/true inside mock RuntimeRoot
mock_true = os.path.join(runtime_root, "usr", "bin", "true")
with open(mock_true, "wb") as fh:
    fh.write(build_macho_arm64(7, ["/usr/lib/libSystem.B.dylib"], cryptid=0))
os.chmod(mock_true, stat.S_IRWXU)

# Synthetic UIKit app + encrypted negative fixture
uikit_bin = os.path.join(tmp, "uikit-direct-app")
with open(uikit_bin, "wb") as fh:
    fh.write(
        build_macho_arm64(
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

enc_bin = os.path.join(tmp, "encrypted-device-bin")
with open(enc_bin, "wb") as fh:
    fh.write(build_macho_arm64(2, ["/usr/lib/libSystem.B.dylib"], cryptid=1))

darling_dir = os.path.join(data_root, "app", "0.9.0", "darling-userns", "bin")
os.makedirs(darling_dir, exist_ok=True)
mock_darling = os.path.join(darling_dir, "darling")
with open(mock_darling, "w", encoding="utf-8") as fh:
    fh.write(
        f"#!{sys.executable}\n"
        "import sys\n"
        "joined = ' '.join(sys.argv)\n"
        "for bad in ('SpringBoard', 'launchd_sim', 'backboardd'):\n"
        "    assert bad not in joined, bad\n"
        "sys.stdout.write('smoke-true-ok\\n')\n"
    )
os.chmod(mock_darling, stat.S_IRWXU)

# 3a. run-with-surface --dry-run
rws_dry = json.loads(
    subprocess.check_output(
        [
            direct_exec_bin,
            "run-with-surface",
            uikit_bin,
            "--window-bin", win_bin,
            "--width", "640",
            "--height", "480",
            "--frame-mode", "dmabuf",
            "--data-root", data_root,
            "--dry-run",
        ],
        text=True,
    )
)
assert rws_dry["ok"] is True, rws_dry
assert rws_dry["schema"] == "onix-ios-direct-exec-surface-run-v1", rws_dry
assert rws_dry["milestone"] == 2, rws_dry
assert rws_dry["dry_run"] is True, rws_dry
assert rws_dry["zero_springboard"] is True, rws_dry
assert rws_dry["width"] == 640 and rws_dry["height"] == 480, rws_dry
assert rws_dry["frame_mode"] == "dmabuf", rws_dry
assert rws_dry["env"]["ONIX_DIRECT_SURFACE_W"] == "640", rws_dry["env"]
assert rws_dry["env"]["ONIX_DIRECT_SURFACE_H"] == "480", rws_dry["env"]
assert rws_dry["env"]["ONIX_DIRECT_SURFACE_SOCK"].startswith("/Volumes/SystemRoot/"), rws_dry["env"]
assert rws_dry["surface_argv"][0] == surface_bin, rws_dry["surface_argv"]
assert rws_dry["window_argv"][0] == win_bin, rws_dry["window_argv"]
assert any(a.startswith("ONIX_DIRECT_SURFACE_SOCK=") for a in rws_dry["argv"]), rws_dry["argv"]
assert all(b not in " ".join(rws_dry["argv"]) for b in ("SpringBoard", "launchd_sim", "backboardd"))

# 3b. run-with-surface cleanly refuses encrypted device-only binaries
rws_enc = subprocess.run(
    [direct_exec_bin, "run-with-surface", enc_bin, "--dry-run", "--data-root", data_root],
    capture_output=True,
    text=True,
    check=False,
)
assert rws_enc.returncode != 0
assert json.loads(rws_enc.stdout)["ok"] is False

# 3c. smoke-runtime-binary --dry-run
smoke_dry = json.loads(
    subprocess.check_output(
        [
            direct_exec_bin,
            "smoke-runtime-binary",
            "--runtime", runtime_root,
            "--darling-bin", mock_darling,
            "--dry-run",
        ],
        text=True,
    )
)
assert smoke_dry["ok"] is True, smoke_dry
assert smoke_dry["schema"] == "onix-ios-direct-exec-smoke-v1", smoke_dry
assert smoke_dry["dry_run"] is True, smoke_dry
assert smoke_dry["zero_springboard"] is True, smoke_dry
assert smoke_dry["relative_path"] == "usr/bin/true", smoke_dry
assert smoke_dry["selected_binary"] == mock_true, smoke_dry

# 3d. smoke-runtime-binary live against mock darling
smoke_live = json.loads(
    subprocess.check_output(
        [
            direct_exec_bin,
            "smoke-runtime-binary",
            "--runtime", runtime_root,
            "--darling-bin", mock_darling,
        ],
        text=True,
    )
)
assert smoke_live["ok"] is True, smoke_live
assert smoke_live["dry_run"] is False, smoke_live
assert smoke_live["zero_springboard"] is True, smoke_live
assert smoke_live["returncode"] == 0, smoke_live
assert smoke_live["stdout"].strip() == "smoke-true-ok", smoke_live
print("[PASS] Test 3: run-with-surface --dry-run & smoke-runtime-binary verified")
PYTEST

        echo "layer-b2-m2-surface-check passed" > "$out"
      '';
}
