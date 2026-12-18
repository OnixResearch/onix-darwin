# SPDX-License-Identifier: Apache-2.0
# Pure-sandbox checks for onix-ios-window tiling-WM / PiP window flags,
# pure-C11 PNG screenshot writer, action hooks, live telemetry, and
# onix-ios-launch flag forwarding (x86_64-linux).
{ pkgs, self, system, packages }:

let
  inherit (pkgs) lib;
in
lib.optionalAttrs (system == "x86_64-linux") {
  ios-window-power-ux-check =
    let
      client = packages.onix-ios-window;
    in
    pkgs.runCommand "onix-darwin-ios-window-power-ux-check"
      {
        nativeBuildInputs = [
          pkgs.jq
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

        # 2. Functional Power UX verification in pure sandbox
        tmp="$(mktemp -d)"
        trap 'rm -rf "$tmp"' EXIT

        python3 - "${client}/bin/onix-ios-window" "${client}/bin/onix-ios-launch" "$tmp" <<"PYTEST"
import json
import mmap
import os
import stat
import struct
import subprocess
import sys
import threading
import time
import zlib

win_bin, launch_bin, tmp = sys.argv[1:4]

SFBR_MAGIC = b"SFBR"
SFBR_HEADER_SIZE = 4096
SFBR_VERSION = 3
SFBR_OFF_VERSION = 4
SFBR_OFF_SEQ = 32
SFBR_OFF_LATEST = 40
SFBR_OFF_SLOT_DESCS = 64
SFBR_SLOT_DESC_SIZE = 32
SFBR_SLOT_DESC_STRUCT = struct.Struct("<QQIIII")
PNG_SIG = b"\x89PNG\r\n\x1a\n"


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


def crop_rotate_ref(bgra: bytes, sw: int, sh: int, cx: int, cy: int, cw: int, ch: int, rot: int) -> bytes:
    if rot in (0, 180):
        ow, oh = cw, ch
    elif rot in (90, 270):
        ow, oh = ch, cw
    else:
        raise ValueError(rot)
    out = bytearray(ow * oh * 4)
    for sy in range(ch):
        for sx in range(cw):
            s_off = ((cy + sy) * sw + (cx + sx)) * 4
            if rot == 0:
                dx, dy = sx, sy
            elif rot == 90:
                dx, dy = (ch - 1) - sy, sx
            elif rot == 180:
                dx, dy = (cw - 1) - sx, (ch - 1) - sy
            else:
                dx, dy = sy, (cw - 1) - sx
            d_off = (dy * ow + dx) * 4
            out[d_off : d_off + 4] = bgra[s_off : s_off + 4]
    return bytes(out)


def verify_png(path: str, exp_w: int, exp_h: int, exp_bgra: bytes = None) -> None:
    raw = open(path, "rb").read()
    assert raw[:8] == PNG_SIG, f"invalid PNG magic in {path}: {raw[:8]!r}"
    pos = 8
    ihdr_seen = False
    iend_seen = False
    idat_parts = []
    while pos < len(raw):
        assert pos + 12 <= len(raw), f"truncated PNG chunk at offset {pos}"
        clen, ctype = struct.unpack(">I4s", raw[pos : pos + 8])
        pos += 8
        assert pos + clen + 4 <= len(raw), f"truncated PNG chunk body for {ctype!r}"
        cdata = raw[pos : pos + clen]
        pos += clen
        (crc_got,) = struct.unpack(">I", raw[pos : pos + 4])
        pos += 4
        crc_exp = zlib.crc32(ctype + cdata) & 0xFFFFFFFF
        assert crc_got == crc_exp, (
            f"PNG CRC mismatch on {ctype!r}: got 0x{crc_got:08x}, expected 0x{crc_exp:08x}"
        )
        if ctype == b"IHDR":
            assert clen == 13
            w, h, bit_depth, color_type, comp, filt, interlace = struct.unpack(">IIBBBBB", cdata)
            assert w == exp_w and h == exp_h, f"IHDR dims {w}x{h} != expected {exp_w}x{exp_h}"
            assert bit_depth == 8 and color_type == 6, (bit_depth, color_type)
            assert comp == 0 and filt == 0 and interlace == 0, (comp, filt, interlace)
            ihdr_seen = True
        elif ctype == b"IDAT":
            idat_parts.append(cdata)
        elif ctype == b"IEND":
            assert clen == 0
            iend_seen = True
            break

    assert ihdr_seen and iend_seen and pos == len(raw), (ihdr_seen, iend_seen, pos, len(raw))
    decomp = zlib.decompress(b"".join(idat_parts))
    row_stride = 1 + exp_w * 4
    exp_len = exp_h * row_stride
    assert len(decomp) == exp_len, f"decompressed scanline len {len(decomp)} != {exp_len}"

    for y in range(exp_h):
        assert decomp[y * row_stride] == 0, f"unexpected filter byte on row {y}"

    if exp_bgra is not None:
        for y in range(exp_h):
            row_off = y * row_stride + 1
            for x in range(exp_w):
                poff = (y * exp_w + x) * 4
                b, g, r, a = exp_bgra[poff : poff + 4]
                got = decomp[row_off + x * 4 : row_off + x * 4 + 4]
                assert got == bytes((r, g, b, a)), (
                    f"pixel mismatch at ({x},{y}): got {list(got)}, expected {[r, g, b, a]}"
                )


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


def wait_for_file(path: str, timeout: float = 5.0) -> str:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if os.path.exists(path):
            txt = open(path, "r", encoding="utf-8").read().strip()
            if txt:
                return txt
        time.sleep(0.02)
    raise AssertionError(f"timed out waiting for hook output at {path}")


# Helper script for --on-screenshot-cmd (no /usr/bin/env in Nix sandbox; use python3 directly)
hook_script = os.path.join(tmp, "shot_hook.py")
with open(hook_script, "w", encoding="utf-8") as f:
    f.write(
        "import sys\n"
        "marker, shot_path = sys.argv[1], sys.argv[2]\n"
        "with open(marker, 'w', encoding='utf-8') as out:\n"
        "    out.write(shot_path + '\\n')\n"
    )
os.chmod(hook_script, stat.S_IRWXU)

# Test 1: Direct SFBR + --borderless --always-on-top --opacity 0.92 + crop/rotate90 + --save-screenshot + --on-screenshot-cmd
sub1 = os.path.join(tmp, "power-sfbr")
os.makedirs(sub1, exist_ok=True)
ring1 = SyntheticSfbrRing(os.path.join(sub1, "simfb.ring"), 200, 200, slots=3)
shot1 = os.path.join(sub1, "shot.png")
marker1 = os.path.join(sub1, "hook_arg.txt")
summary1_path = os.path.join(sub1, "summary.json")

stop1 = threading.Event()
ring1.publish_next()

def pub1():
    while not stop1.is_set():
        time.sleep(0.015)
        if not stop1.is_set():
            ring1.publish_next()

t1 = threading.Thread(target=pub1, daemon=True)
t1.start()
try:
    res1 = subprocess.run(
        [
            win_bin,
            "--sfbr-ring", ring1.path,
            "--crop", "20,40,120,80",
            "--rotate", "90",
            "--borderless",
            "--always-on-top",
            "--opacity", "0.92",
            "--save-screenshot", shot1,
            "--on-screenshot-cmd", f"{sys.executable} {hook_script} {marker1}",
            "--headless-verify", "3",
            "--summary-file", summary1_path,
        ],
        capture_output=True,
        text=True,
        timeout=15,
    )
    assert res1.returncode == 0, res1.stderr
finally:
    stop1.set()
    t1.join(timeout=2.0)
    ring1.close()

s1 = json.load(open(summary1_path, "r", encoding="utf-8"))
assert s1["ok"] is True, s1
assert s1["frames_decoded"] == 3, s1
assert s1["last_width"] == 80 and s1["last_height"] == 120, s1
assert s1["borderless"] is True, s1
assert s1["always_on_top"] is True, s1
assert s1["fullscreen"] is False, s1
assert abs(s1["opacity"] - 0.92) < 1e-6, s1
assert s1["screenshot_saved"] is True, s1
assert s1["effective_fps"] > 0, s1
assert s1["avg_frame_ms"] >= 0, s1

exp_bgra1 = crop_rotate_ref(make_bgra_frame(200, 200, s1["last_seq"]), 200, 200, 20, 40, 120, 80, 90)
verify_png(shot1, 80, 120, exp_bgra1)
hook_got1 = wait_for_file(marker1)
assert hook_got1 == shot1, f"hook got {hook_got1!r}, expected {shot1!r}"
print(f"[PASS] Test 1 (SFBR power flags + cropped/rotated PNG + hook): fps={s1['effective_fps']}, avg_ms={s1['avg_frame_ms']}")

# Test 2: Multi-block stored DEFLATE PNG (> 65535 raw scanline bytes: 200x120 -> 96120 bytes) + --fullscreen
sub2 = os.path.join(tmp, "multiblock-png")
os.makedirs(sub2, exist_ok=True)
ring2 = SyntheticSfbrRing(os.path.join(sub2, "simfb.ring"), 200, 120, slots=2)
shot2 = os.path.join(sub2, "large.png")
summary2_path = os.path.join(sub2, "summary.json")
ring2.publish_next()
try:
    res2 = subprocess.run(
        [
            win_bin,
            "--sfbr-ring", ring2.path,
            "--fullscreen",
            "--save-screenshot", shot2,
            "--headless-verify", "1",
            "--summary-file", summary2_path,
        ],
        capture_output=True,
        text=True,
        timeout=15,
    )
    assert res2.returncode == 0, res2.stderr
finally:
    ring2.close()

s2 = json.load(open(summary2_path, "r", encoding="utf-8"))
assert s2["ok"] is True and s2["fullscreen"] is True and s2["borderless"] is False, s2
assert s2["always_on_top"] is False and abs(s2["opacity"] - 1.0) < 1e-6, s2
assert s2["screenshot_saved"] is True and s2["effective_fps"] > 0, s2
verify_png(shot2, 200, 120, make_bgra_frame(200, 120, 1))
print("[PASS] Test 2 (Multi-block stored-DEFLATE 200x120 PNG + --fullscreen)")

# Test 3: Invalid --opacity rejection in both onix-ios-window and onix-ios-launch
for bad_op in ("0", "0.0", "-0.1", "1.5", "1.01", "notanumber"):
    r_win = subprocess.run([win_bin, "--opacity", bad_op], capture_output=True, text=True)
    assert r_win.returncode != 0, f"onix-ios-window accepted invalid --opacity {bad_op}"
    r_launch = subprocess.run(
        [launch_bin, "--backend", "x86sim", "--sfbr-ring", "/dev/shm/x86sim-fb", "--opacity", bad_op, "--dry-run"],
        capture_output=True,
        text=True,
    )
    assert r_launch.returncode != 0, f"onix-ios-launch accepted invalid --opacity {bad_op}"
    r_desk = subprocess.run(
        [launch_bin, "install-desktop", "--bundle-id", "com.example.app", "--name", "App", "--opacity", bad_op],
        capture_output=True,
        text=True,
    )
    assert r_desk.returncode != 0, f"install-desktop accepted invalid --opacity {bad_op}"
print("[PASS] Test 3 (Invalid --opacity rejected cleanly across window, launch, install-desktop)")

# Test 4: onix-ios-launch --backend x86sim --sfbr-ring ... --borderless --opacity 0.9 --headless-verify 2
sub4 = os.path.join(tmp, "launch-power")
os.makedirs(sub4, exist_ok=True)
ring4 = SyntheticSfbrRing(os.path.join(sub4, "simfb.ring"), 160, 120, slots=3)
summary4_path = os.path.join(sub4, "summary.json")
stop4 = threading.Event()
ring4.publish_next()

def pub4():
    while not stop4.is_set():
        time.sleep(0.015)
        if not stop4.is_set():
            ring4.publish_next()

t4 = threading.Thread(target=pub4, daemon=True)
t4.start()
try:
    res4 = subprocess.run(
        [
            launch_bin,
            "--backend", "x86sim",
            "--sfbr-ring", ring4.path,
            "--borderless",
            "--opacity", "0.9",
            "--headless-verify", "2",
            "--summary-file", summary4_path,
        ],
        capture_output=True,
        text=True,
        timeout=15,
    )
    assert res4.returncode == 0, res4.stderr
finally:
    stop4.set()
    t4.join(timeout=2.0)
    ring4.close()

s4 = json.load(open(summary4_path, "r", encoding="utf-8"))
assert s4["ok"] is True and s4["frames_decoded"] == 2, s4
assert s4["borderless"] is True and abs(s4["opacity"] - 0.9) < 1e-6, s4
assert s4["screenshot_saved"] is False and s4["effective_fps"] > 0, s4
print("[PASS] Test 4 (onix-ios-launch --backend x86sim --sfbr-ring --borderless --opacity 0.9 --headless-verify 2)")

# Test 5: onix-ios-launch --dry-run & install-desktop forward all 7 new flags
dry = subprocess.check_output(
    [
        launch_bin,
        "--backend", "x86sim",
        "--sfbr-ring", "/dev/shm/x86sim-fb",
        "--borderless",
        "--always-on-top",
        "--fullscreen",
        "--opacity", "0.88",
        "--on-screenshot-cmd", "wl-copy",
        "--on-palette-cmd", "rofi -dmenu",
        "--save-screenshot", "/tmp/shot.png",
        "--dry-run",
    ],
    text=True,
)
dry_j = json.loads(dry)
assert dry_j["ok"] is True
assert dry_j["borderless"] is True and dry_j["always_on_top"] is True and dry_j["fullscreen"] is True
assert abs(dry_j["opacity"] - 0.88) < 1e-6
assert dry_j["on_screenshot_cmd"] == "wl-copy"
assert dry_j["on_palette_cmd"] == "rofi -dmenu"
assert dry_j["save_screenshot"] == "/tmp/shot.png"

desk_dir = os.path.join(tmp, "desktop")
desk_path = subprocess.check_output(
    [
        launch_bin, "install-desktop",
        "--backend", "x86sim",
        "--sfbr-ring", "/dev/shm/x86sim-fb",
        "--bundle-id", "com.apple.mobilesafari",
        "--name", "Safari (iPadOS)",
        "--borderless",
        "--always-on-top",
        "--fullscreen",
        "--opacity", "0.92",
        "--on-screenshot-cmd", "wl-copy",
        "--on-palette-cmd", "rofi -dmenu",
        "--save-screenshot", "/tmp/shot.png",
        "--output-dir", desk_dir,
    ],
    text=True,
).strip()
desk_txt = open(desk_path, "r", encoding="utf-8").read()
for expected_tok in (
    "--borderless",
    "--always-on-top",
    "--fullscreen",
    "--opacity 0.92",
    "--on-screenshot-cmd wl-copy",
    "--on-palette-cmd rofi\\ -dmenu",
    "--save-screenshot /tmp/shot.png",
):
    assert expected_tok in desk_txt, f"missing {expected_tok!r} in:\n{desk_txt}"
print("[PASS] Test 5 (onix-ios-launch --dry-run and install-desktop forward all 7 power UX flags)")

# Test 6: stdio/socket --headless-verify telemetry + PNG screenshot + hook
sub6 = os.path.join(tmp, "stdio-power")
os.makedirs(sub6, exist_ok=True)
shot6 = os.path.join(sub6, "stdio.png")
marker6 = os.path.join(sub6, "hook_arg.txt")
bgra6 = make_bgra_frame(40, 30, 7)
hdr6 = struct.pack("<4sHHIII", b"ONIX", 1, 1, 40, 30, len(bgra6))
res6 = subprocess.run(
    [
        win_bin,
        "--borderless",
        "--always-on-top",
        "--opacity", "0.85",
        "--save-screenshot", shot6,
        "--on-screenshot-cmd", f"{sys.executable} {hook_script} {marker6}",
        "--headless-verify", "1",
    ],
    input=hdr6 + bgra6,
    capture_output=True,
    check=True,
)
s6 = json.loads(res6.stderr.decode())
assert s6["ok"] is True
assert s6["borderless"] is True and s6["always_on_top"] is True and s6["fullscreen"] is False
assert abs(s6["opacity"] - 0.85) < 1e-6
assert s6["screenshot_saved"] is True and s6["effective_fps"] > 0 and s6["avg_frame_ms"] >= 0
verify_png(shot6, 40, 30, bgra6)
assert wait_for_file(marker6) == shot6
print("[PASS] Test 6 (stdio/socket --headless-verify telemetry + PNG + hook)")
PYTEST

        echo "ios-window-power-ux-check passed" > "$out"
      '';
}
