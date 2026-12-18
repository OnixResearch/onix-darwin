# SPDX-License-Identifier: Apache-2.0
# Pure-sandbox checks for onix-ios-window single-cursor (--hide-host-cursor /
# --show-host-cursor), instant LaunchScreen splash (--splash-icon / --splash-text),
# native SDL2 GameController (--gamepad / --no-gamepad), SIGUSR1 raise handler,
# and onix-ios-launch flag forwarding (x86_64-linux).
{ pkgs, self, system, packages }:

let
  inherit (pkgs) lib;
in
lib.optionalAttrs (system == "x86_64-linux") {
  ios-window-native-ux-check =
    let
      client = packages.onix-ios-window;
    in
    pkgs.runCommand "onix-darwin-ios-window-native-ux-check"
      {
        nativeBuildInputs = [
          pkgs.jq
          pkgs.libjpeg.bin
          pkgs.python3
        ];
        exportReferencesGraph = [
          "client-refs"
          client
        ];
      }
      ''
        set -euo pipefail

        # 1. License firewall: onix-ios-window MUST be Apache-2.0 with ZERO Nix store
        #    references to x86sim or qemu-vphone anywhere in its closure.
        test "${client.meta.license.spdxId}" = "Apache-2.0"
        test -x "${client}/bin/onix-ios-window"
        test -x "${client}/bin/onix-ios-launch"

        python3 - "${client}" client-refs <<"PYFW"
import sys

client_out, graph_path = sys.argv[1:3]
lines = [l.strip() for l in open(graph_path, "r", encoding="utf-8") if l.strip().startswith("/nix/store/")]
for sp in lines:
    if sp == client_out:
        continue
    low = sp.lower()
    assert "x86sim" not in low, f"LICENSE FIREWALL VIOLATION: onix-ios-window closure references {sp}"
    assert "qemu-vphone" not in low and "vphone" not in low, (
        f"LICENSE FIREWALL VIOLATION: onix-ios-window closure references {sp}"
    )
print(f"license-firewall closure check passed for {client_out} ({len(lines)} store paths)")
PYFW

        # 2. Functional Native UX checks in pure sandbox
        tmp="$(mktemp -d)"
        trap 'rm -rf "$tmp"' EXIT

        python3 - "${client}/bin/onix-ios-window" "${client}/bin/onix-ios-launch" "${pkgs.libjpeg.bin}/bin/cjpeg" "$tmp" <<"PYTEST"
import json
import mmap
import os
import signal
import struct
import subprocess
import sys
import threading
import time

win_bin, launch_bin, cjpeg_bin, tmp = sys.argv[1:5]

SFBR_MAGIC = b"SFBR"
SFBR_HEADER_SIZE = 4096
SFBR_VERSION = 3
SFBR_OFF_VERSION = 4
SFBR_OFF_SEQ = 32
SFBR_OFF_LATEST = 40
SFBR_OFF_SLOT_DESCS = 64
SFBR_SLOT_DESC_SIZE = 32
SFBR_SLOT_DESC_STRUCT = struct.Struct("<QQIIII")


def make_bgra_frame(w: int, h: int, seq: int) -> bytes:
    out = bytearray(w * h * 4)
    for y in range(h):
        for x in range(w):
            off = (y * w + x) * 4
            out[off + 0] = (x * 3 + seq * 11) & 0xFF
            out[off + 1] = (y * 5 + seq * 17) & 0xFF
            out[off + 2] = ((x ^ y) + seq * 7) & 0xFF
            out[off + 3] = 0xFF
    return bytes(out)


def write_ppm_p6(path: str, w: int, h: int) -> None:
    hdr = f"P6\n# synthetic splash icon\n{w} {h}\n255\n".encode("ascii")
    rgb = bytearray(w * h * 3)
    for y in range(h):
        for x in range(w):
            off = (y * w + x) * 3
            rgb[off + 0] = (x * 8) & 0xFF
            rgb[off + 1] = (y * 8) & 0xFF
            rgb[off + 2] = 0xE0
    with open(path, "wb") as f:
        f.write(hdr + bytes(rgb))


def write_pam_p7(path: str, w: int, h: int) -> None:
    hdr = (
        f"P7\nWIDTH {w}\nHEIGHT {h}\nDEPTH 4\nMAXVAL 255\nTUPLTYPE RGB_ALPHA\nENDHDR\n"
    ).encode("ascii")
    rgba = bytearray(w * h * 4)
    for i in range(w * h):
        rgba[i * 4 + 0] = 0x20
        rgba[i * 4 + 1] = 0x84
        rgba[i * 4 + 2] = 0xFF
        rgba[i * 4 + 3] = 0xFF
    with open(path, "wb") as f:
        f.write(hdr + bytes(rgba))


def write_onixrgba(path: str, w: int, h: int) -> None:
    hdr = b"ONIXRGBA" + struct.pack("<II", w, h)
    rgba = bytes([0x10, 0x90, 0xFF, 0xFF]) * (w * h)
    with open(path, "wb") as f:
        f.write(hdr + rgba)


def write_jpeg_icon(path: str, ppm_path: str) -> None:
    res = subprocess.run(
        [cjpeg_bin, "-quality", "85", ppm_path],
        capture_output=True,
        check=True,
    )
    with open(path, "wb") as f:
        f.write(res.stdout)


class SyntheticSfbrRing:
    def __init__(self, path: str, width: int, height: int, slots: int = 3):
        self.path = path
        self.width = width
        self.height = height
        self.slots = slots
        self.stride = ((width * 4 + 63) // 64) * 64 + 64
        self.slot_bytes = self.stride * height
        self.total_size = SFBR_HEADER_SIZE + slots * self.slot_bytes
        self.seq = 0

        self._fd = os.open(path, os.O_RDWR | os.O_CREAT | os.O_TRUNC, 0o600)
        os.ftruncate(self._fd, self.total_size)
        self._mm = mmap.mmap(self._fd, self.total_size, access=mmap.ACCESS_WRITE)
        self._mm[0:4] = SFBR_MAGIC
        struct.pack_into("<III", self._mm, SFBR_OFF_VERSION, SFBR_VERSION, slots, self.slot_bytes)
        struct.pack_into("<QIQQ", self._mm, SFBR_OFF_SEQ, 0, 0, 0, 0)

    def publish_next(self) -> int:
        next_seq = self.seq + 1
        slot_idx = (next_seq - 1) % self.slots
        tight = make_bgra_frame(self.width, self.height, next_seq)
        base = SFBR_HEADER_SIZE + slot_idx * self.slot_bytes
        tight_stride = self.width * 4
        for y in range(self.height):
            s_off = y * tight_stride
            d_off = base + y * self.stride
            self._mm[d_off : d_off + tight_stride] = tight[s_off : s_off + tight_stride]
        desc_off = SFBR_OFF_SLOT_DESCS + SFBR_SLOT_DESC_SIZE * slot_idx
        SFBR_SLOT_DESC_STRUCT.pack_into(
            self._mm, desc_off, next_seq, time.time_ns(), self.width, self.height, self.stride, 0
        )
        struct.pack_into("<I", self._mm, SFBR_OFF_LATEST, slot_idx)
        struct.pack_into("<Q", self._mm, SFBR_OFF_SEQ, next_seq)
        self.seq = next_seq
        return next_seq

    def close(self) -> None:
        self._mm.close()
        os.close(self._fd)


def run_sfbr_case(name: str, w: int, h: int, extra_args: list, frames: int = 2, use_launch: bool = False):
    sub = os.path.join(tmp, name)
    os.makedirs(sub, exist_ok=True)
    ring = SyntheticSfbrRing(os.path.join(sub, "simfb.ring"), w, h, slots=3)
    summary_path = os.path.join(sub, "summary.json")
    stop_ev = threading.Event()
    ring.publish_next()

    def pub():
        while not stop_ev.is_set():
            time.sleep(0.015)
            if not stop_ev.is_set():
                ring.publish_next()

    th = threading.Thread(target=pub, daemon=True)
    th.start()
    try:
        if use_launch:
            cmd = [
                launch_bin,
                "--backend", "x86sim",
                "--sfbr-ring", ring.path,
                "--headless-verify", str(frames),
                "--summary-file", summary_path,
            ] + extra_args
        else:
            cmd = [
                win_bin,
                "--sfbr-ring", ring.path,
                "--headless-verify", str(frames),
                "--summary-file", summary_path,
            ] + extra_args
        res = subprocess.run(cmd, capture_output=True, text=True, timeout=15)
        assert res.returncode == 0, f"{name}: failed ({res.returncode}): {res.stderr}"
        return json.load(open(summary_path, "r", encoding="utf-8"))
    finally:
        stop_ev.set()
        th.join(timeout=2.0)
        ring.close()


ppm_icon = os.path.join(tmp, "icon.ppm")
pam_icon = os.path.join(tmp, "icon.pam")
rgba_icon = os.path.join(tmp, "icon.onixrgba")
jpg_icon = os.path.join(tmp, "icon.jpg")
write_ppm_p6(ppm_icon, 32, 32)
write_pam_p7(pam_icon, 24, 24)
write_onixrgba(rgba_icon, 24, 24)
write_jpeg_icon(jpg_icon, ppm_icon)

# Test 1: Pointer + --hide-host-cursor + --gamepad + --splash-icon (PPM P6) + --splash-text
s1 = run_sfbr_case(
    "pointer-splash-gamepad",
    200,
    300,
    [
        "--input-mode", "pointer",
        "--hide-host-cursor",
        "--gamepad",
        "--splash-icon", ppm_icon,
        "--splash-text", "Opening Safari...",
    ],
    frames=2,
)
assert s1["ok"] is True, s1
assert s1["frames_decoded"] == 2, s1
assert s1["hide_host_cursor"] is True, s1
assert s1["gamepad_enabled"] is True, s1
assert s1["splash_configured"] is True, s1
assert s1["splash_icon_loaded"] is True, s1
assert s1["sigusr1_raise_supported"] is True, s1
print("[PASS] Test 1 (SFBR pointer + --hide-host-cursor + --gamepad + PPM P6 splash + telemetry)")

# Test 2: --input-mode touch defaults hide_host_cursor=false; --show-host-cursor overrides pointer mode
s2_touch = run_sfbr_case("touch-default", 200, 300, ["--input-mode", "touch"], frames=2)
assert s2_touch["ok"] is True, s2_touch
assert s2_touch["input_mode"] == "touch", s2_touch
assert s2_touch["hide_host_cursor"] is False, s2_touch
assert s2_touch["gamepad_enabled"] is True, s2_touch  # default ON in --sfbr-ring mode
assert s2_touch["splash_configured"] is False, s2_touch
assert s2_touch["sigusr1_raise_supported"] is True, s2_touch

s2_override = run_sfbr_case(
    "pointer-show-cursor-no-gamepad",
    200,
    300,
    ["--input-mode", "pointer", "--show-host-cursor", "--no-gamepad"],
    frames=2,
)
assert s2_override["ok"] is True, s2_override
assert s2_override["input_mode"] == "pointer", s2_override
assert s2_override["hide_host_cursor"] is False, s2_override
assert s2_override["gamepad_enabled"] is False, s2_override
assert s2_override["sigusr1_raise_supported"] is True, s2_override

s2_touch_force = run_sfbr_case(
    "touch-force-hide-cursor",
    200,
    400,
    ["--input-mode", "touch", "--hide-host-cursor"],
    frames=1,
)
assert s2_touch_force["ok"] is True and s2_touch_force["hide_host_cursor"] is True, s2_touch_force
print("[PASS] Test 2 (touch defaults hide_host_cursor=false; --show-host-cursor / --no-gamepad overrides)")

# Test 3: Auto mode cursor default (tablet -> true, phone -> false) + PAM P7, ONIXRGBA, and JPEG splash icons
s3_tablet = run_sfbr_case("auto-tablet-pam", 200, 300, ["--input-mode", "auto", "--splash-icon", pam_icon], frames=1)
assert s3_tablet["ok"] is True and s3_tablet["input_mode"] == "pointer", s3_tablet
assert s3_tablet["hide_host_cursor"] is True and s3_tablet["splash_icon_loaded"] is True, s3_tablet

s3_phone = run_sfbr_case("auto-phone-rgba", 200, 400, ["--input-mode", "auto", "--splash-icon", rgba_icon], frames=1)
assert s3_phone["ok"] is True and s3_phone["input_mode"] == "touch", s3_phone
assert s3_phone["hide_host_cursor"] is False and s3_phone["splash_icon_loaded"] is True, s3_phone

s3_jpg = run_sfbr_case("splash-jpeg", 200, 300, ["--splash-icon", jpg_icon], frames=1)
assert s3_jpg["ok"] is True and s3_jpg["splash_configured"] is True and s3_jpg["splash_icon_loaded"] is True, s3_jpg
print("[PASS] Test 3 (auto mode cursor defaults + PAM P7, ONIXRGBA, and JPEG splash icon loaders)")

# Test 4: SIGUSR1 is safely caught (does not kill process) while waiting for SFBR frame 2
sub4 = os.path.join(tmp, "sigusr1-live")
os.makedirs(sub4, exist_ok=True)
ring4 = SyntheticSfbrRing(os.path.join(sub4, "simfb.ring"), 160, 120, slots=3)
summary4 = os.path.join(sub4, "summary.json")
ring4.publish_next()
proc4 = subprocess.Popen(
    [win_bin, "--sfbr-ring", ring4.path, "--headless-verify", "2", "--summary-file", summary4],
    stdout=subprocess.PIPE,
    stderr=subprocess.PIPE,
    text=True,
)
try:
    time.sleep(0.15)
    assert proc4.poll() is None, "process exited prematurely before frame 2"
    proc4.send_signal(signal.SIGUSR1)
    time.sleep(0.08)
    assert proc4.poll() is None, "SIGUSR1 terminated process instead of being handled cleanly"
    ring4.publish_next()
    _, err4 = proc4.communicate(timeout=10)
    assert proc4.returncode == 0, f"SIGUSR1 test failed rc={proc4.returncode}: {err4}"
finally:
    ring4.close()
s4 = json.load(open(summary4, "r", encoding="utf-8"))
assert s4["ok"] is True and s4["frames_decoded"] == 2 and s4["sigusr1_raise_supported"] is True, s4
print("[PASS] Test 4 (SIGUSR1 caught cleanly without terminating client)")

# Test 5: onix-ios-launch --dry-run, install-desktop, and live forwarding
dry1 = json.loads(
    subprocess.check_output(
        [
            launch_bin,
            "--backend", "x86sim",
            "--sfbr-ring", "/dev/shm/x86sim-fb",
            "--hide-host-cursor",
            "--gamepad",
            "--splash-icon", ppm_icon,
            "--splash-text", "Opening Safari...",
            "--dry-run",
        ],
        text=True,
    )
)
assert dry1["ok"] is True, dry1
assert dry1["hide_host_cursor"] is True, dry1
assert dry1["gamepad"] is True, dry1
assert dry1["splash_icon"] == ppm_icon, dry1
assert dry1["splash_text"] == "Opening Safari...", dry1

dry2 = json.loads(
    subprocess.check_output(
        [
            launch_bin,
            "--backend", "x86sim",
            "--sfbr-ring", "/dev/shm/x86sim-fb",
            "--show-host-cursor",
            "--no-gamepad",
            "--dry-run",
        ],
        text=True,
    )
)
assert dry2["ok"] is True, dry2
assert dry2["hide_host_cursor"] is False, dry2
assert dry2["gamepad"] is False, dry2

desk_dir = os.path.join(tmp, "desktop")
desk_path = subprocess.check_output(
    [
        launch_bin, "install-desktop",
        "--backend", "x86sim",
        "--sfbr-ring", "/dev/shm/x86sim-fb",
        "--bundle-id", "com.apple.mobilesafari",
        "--name", "Safari (iPadOS)",
        "--hide-host-cursor",
        "--gamepad",
        "--splash-icon", ppm_icon,
        "--splash-text", "Opening Safari...",
        "--output-dir", desk_dir,
    ],
    text=True,
).strip()
desk_txt = open(desk_path, "r", encoding="utf-8").read()
for tok in ("--hide-host-cursor", "--gamepad", "--splash-icon", "--splash-text", "Opening\\ Safari..."):
    assert tok in desk_txt, f"missing {tok!r} in:\n{desk_txt}"

s5_launch = run_sfbr_case(
    "launch-forward-native-ux",
    200,
    300,
    [
        "--input-mode", "pointer",
        "--hide-host-cursor",
        "--gamepad",
        "--splash-icon", ppm_icon,
        "--splash-text", "Opening Safari...",
    ],
    frames=2,
    use_launch=True,
)
assert s5_launch["ok"] is True, s5_launch
assert s5_launch["hide_host_cursor"] is True, s5_launch
assert s5_launch["gamepad_enabled"] is True, s5_launch
assert s5_launch["splash_configured"] is True and s5_launch["splash_icon_loaded"] is True, s5_launch
assert s5_launch["sigusr1_raise_supported"] is True, s5_launch
print("[PASS] Test 5 (onix-ios-launch --dry-run, install-desktop, and live SFBR forwarding)")

# Test 6: stdio/socket --headless-verify telemetry defaults & explicit flags
bgra6 = make_bgra_frame(32, 24, 1)
hdr6 = struct.pack("<4sHHIII", b"ONIX", 1, 1, 32, 24, len(bgra6))
res6a = subprocess.run(
    [win_bin, "--input-mode", "pointer", "--splash-text", "Starting...", "--headless-verify", "1"],
    input=hdr6 + bgra6,
    capture_output=True,
    check=True,
)
s6a = json.loads(res6a.stderr.decode())
assert s6a["ok"] is True, s6a
assert s6a["hide_host_cursor"] is True, s6a
assert s6a["gamepad_enabled"] is False, s6a  # default OFF in non-SFBR mode unless --gamepad passed
assert s6a["splash_configured"] is True and s6a["splash_icon_loaded"] is False, s6a
assert s6a["sigusr1_raise_supported"] is True, s6a

res6b = subprocess.run(
    [win_bin, "--input-mode", "pointer", "--show-host-cursor", "--gamepad", "--splash-icon", ppm_icon, "--headless-verify", "1"],
    input=hdr6 + bgra6,
    capture_output=True,
    check=True,
)
s6b = json.loads(res6b.stderr.decode())
assert s6b["ok"] is True, s6b
assert s6b["hide_host_cursor"] is False, s6b
assert s6b["gamepad_enabled"] is True, s6b
assert s6b["splash_configured"] is True and s6b["splash_icon_loaded"] is True, s6b
assert s6b["sigusr1_raise_supported"] is True, s6b
print("[PASS] Test 6 (stdio/socket --headless-verify telemetry + flag overrides)")
PYTEST

        echo "ios-window-native-ux-check passed" > "$out"
      '';
}
