# SPDX-License-Identifier: Apache-2.0
# Pure-sandbox checks for onix-ios-window direct zero-copy SFBR v3 ring mode,
# direct simhid.sock inverse-crop/rotation input remapping, and onix-ios-launch
# direct x86sim forwarding (x86_64-linux).
{ pkgs, self, system, packages }:

let
  inherit (pkgs) lib;
in
lib.optionalAttrs (system == "x86_64-linux") {
  ios-window-direct-sfbr-check =
    let
      client = packages.onix-ios-window;
    in
    pkgs.runCommand "onix-darwin-ios-window-direct-sfbr-check"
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

        # 2. Functional direct SFBR v3 + simhid.sock verification in pure sandbox
        tmp="$(mktemp -d)"
        trap 'rm -rf "$tmp"' EXIT

        python3 - "${client}/bin/onix-ios-window" "${client}/bin/onix-ios-launch" "$tmp" <<"PYTEST"
import json
import mmap
import os
import socket
import struct
import subprocess
import sys
import threading
import time

win_bin, launch_bin, tmp = sys.argv[1:4]

SFBR_MAGIC = b"SFBR"
SFBR_HEADER_SIZE = 4096
SFBR_VERSION = 3
SFBR_OFF_VERSION = 4
SFBR_OFF_SEQ = 32
SFBR_OFF_LATEST = 40
SFBR_OFF_WANT_NS = 48
SFBR_OFF_SLOT_DESCS = 64
SFBR_SLOT_DESC_SIZE = 32
SFBR_SLOT_DESC_STRUCT = struct.Struct("<QQIIII")


def fnv1a_64(data: bytes) -> int:
    h = 14695981039346656037
    mask = (1 << 64) - 1
    for b in data:
        h ^= b
        h = (h * 1099511628211) & mask
    return h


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
    if rot == 0:
        ow, oh = cw, ch
    elif rot in (90, 270):
        ow, oh = ch, cw
    elif rot == 180:
        ow, oh = cw, ch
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


class SyntheticSfbrRing:
    """Real v3 3-slot SFBR ring with padded row stride (> width * 4)."""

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

    def read_want_ns(self) -> int:
        return struct.unpack_from("<Q", self._mm, SFBR_OFF_WANT_NS)[0]

    def close(self) -> None:
        self._mm.close()
        os.close(self._fd)


class MockSimHid:
    def __init__(self, sock_path: str):
        self.sock_path = sock_path
        self.lines = []
        self._lock = threading.Lock()
        self._ready = threading.Event()
        self._stop = threading.Event()
        self._thread = threading.Thread(target=self._serve, daemon=True)
        self._thread.start()
        assert self._ready.wait(5.0), f"mock simhid failed to bind {sock_path}"

    def _serve(self) -> None:
        if os.path.exists(self.sock_path):
            os.unlink(self.sock_path)
        srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        srv.bind(self.sock_path)
        srv.listen(8)
        srv.settimeout(0.1)
        self._ready.set()
        try:
            while not self._stop.is_set():
                try:
                    conn, _ = srv.accept()
                except socket.timeout:
                    continue
                except OSError:
                    break
                threading.Thread(target=self._handle, args=(conn,), daemon=True).start()
        finally:
            srv.close()

    def _handle(self, conn: socket.socket) -> None:
        with conn:
            for line in conn.makefile("r", encoding="utf-8"):
                line = line.strip()
                if line:
                    with self._lock:
                        self.lines.append(line)

    def snapshot(self):
        with self._lock:
            return list(self.lines)

    def close(self) -> None:
        self._stop.set()
        self._thread.join(timeout=2.0)


def run_direct_case(name: str, w: int, h: int, extra_args: list, frames: int = 5, use_launch: bool = False):
    sub = os.path.join(tmp, name)
    os.makedirs(sub, exist_ok=True)
    ring_path = os.path.join(sub, "simfb.ring")
    hid_sock = os.path.join(sub, "simhid.sock")
    summary_path = os.path.join(sub, "summary.json")

    ring = SyntheticSfbrRing(ring_path, w, h, slots=3)
    hid = MockSimHid(hid_sock)
    stop_ev = threading.Event()

    # Seed frame 1 immediately, then stream frames in background
    ring.publish_next()

    def publisher():
        while not stop_ev.is_set():
            time.sleep(0.015)
            if not stop_ev.is_set():
                ring.publish_next()

    pub_t = threading.Thread(target=publisher, daemon=True)
    pub_t.start()
    try:
        if use_launch:
            cmd = [
                launch_bin,
                "--backend", "x86sim",
                "--sfbr-ring", ring_path,
                "--hid-sock", hid_sock,
                "--headless-verify", str(frames),
                "--summary-file", summary_path,
            ] + extra_args
        else:
            cmd = [
                win_bin,
                "--sfbr-ring", ring_path,
                "--hid-sock", hid_sock,
                "--headless-verify", str(frames),
                "--summary-file", summary_path,
            ] + extra_args

        res = subprocess.run(cmd, capture_output=True, text=True, timeout=15)
        assert res.returncode == 0, f"{name}: failed ({res.returncode}): {res.stderr}"
        time.sleep(0.05)
        want_ns = ring.read_want_ns()
        lines = hid.snapshot()
        summary = json.load(open(summary_path, "r", encoding="utf-8"))
        return summary, want_ns, lines
    finally:
        stop_ev.set()
        pub_t.join(timeout=2.0)
        hid.close()
        ring.close()


# Test 1: Explicit --crop 20,40,120,80 on 200x200
s1, want1, hid1 = run_direct_case("crop-explicit", 200, 200, ["--crop", "20,40,120,80"], frames=5)
assert s1["ok"] is True and s1["mode"] == "direct-sfbr"
assert s1["frames_decoded"] == 5 and s1["bgra_frames"] == 5
assert s1["last_width"] == 120 and s1["last_height"] == 80
assert s1["crop"] == {"x": 20, "y": 40, "w": 120, "h": 80}
assert s1["want_stamps"] >= 1 and want1 > 0
assert s1["ctrl_as_cmd"] is True and s1["ctrl_left_hid"] == 227 and s1["ctrl_right_hid"] == 231
assert "touch move 0.40000 0.40000" in hid1, f"expected touch move 0.40000 0.40000, got: {hid1}"
print(f"[PASS] Test 1 (direct SFBR --crop 20,40,120,80): dims={s1['last_width']}x{s1['last_height']}, want_ns={want1}, hid={hid1}")

# Test 1b: --no-ctrl-as-cmd preserves USB HID Control (224/228)
s1b, _, _ = run_direct_case("no-ctrl-as-cmd", 64, 64, ["--no-ctrl-as-cmd"], frames=2)
assert s1b["ok"] is True and s1b["ctrl_as_cmd"] is False
assert s1b["ctrl_left_hid"] == 224 and s1b["ctrl_right_hid"] == 228
print("[PASS] Test 1b (--no-ctrl-as-cmd -> HID 224/228)")

# Test 2: Tablet portrait --trim-chrome on 200x300 -> 200x286, touch move 0.50000 0.50000
s2, want2, hid2 = run_direct_case("trim-tablet", 200, 300, ["--trim-chrome"], frames=5)
assert s2["ok"] is True
assert s2["last_width"] == 200 and s2["last_height"] == 286
assert s2["crop"] == {"x": 0, "y": 7, "w": 200, "h": 286}
assert want2 > 0
assert "touch move 0.50000 0.50000" in hid2, f"expected touch move 0.50000 0.50000, got: {hid2}"
print(f"[PASS] Test 2 (tablet --trim-chrome 200x300 -> 200x286): hid={hid2}")

# Test 3: Phone portrait --trim-chrome on 200x400 -> 200x361, touch move 0.50000 0.51375
s3, want3, hid3 = run_direct_case("trim-phone", 200, 400, ["--trim-chrome"], frames=5)
assert s3["ok"] is True
assert s3["last_width"] == 200 and s3["last_height"] == 361
assert want3 > 0
assert "touch move 0.50000 0.51375" in hid3, f"expected touch move 0.50000 0.51375, got: {hid3}"
print(f"[PASS] Test 3 (phone --trim-chrome 200x400 -> 200x361): hid={hid3}")

# Test 4: --trim-chrome with explicit --trim-top-pct 10 --trim-bottom-pct 5 -> 200x340
s4, _, hid4 = run_direct_case(
    "trim-custom", 200, 400, ["--trim-chrome", "--trim-top-pct", "10", "--trim-bottom-pct", "5"], frames=3
)
assert s4["ok"] is True and s4["last_width"] == 200 and s4["last_height"] == 340
assert "touch move 0.50000 0.52500" in hid4, f"expected touch move 0.50000 0.52500, got: {hid4}"
print(f"[PASS] Test 4 (--trim-top-pct/bottom-pct -> 200x340): hid={hid4}")

# Test 5a: --rotate 90 on cropped 120x80 (from 200x200) -> 80x120 + pixel-exact checksum + inverse-rotated coords
# Single deterministic frame to verify pixel-exact FNV-1a rotation checksum
sub5 = os.path.join(tmp, "rotate90-exact")
os.makedirs(sub5, exist_ok=True)
ring5 = SyntheticSfbrRing(os.path.join(sub5, "simfb.ring"), 200, 200, slots=3)
hid5 = MockSimHid(os.path.join(sub5, "simhid.sock"))
ring5.publish_next()
sum5_path = os.path.join(sub5, "summary.json")
res5 = subprocess.run(
    [
        win_bin,
        "--sfbr-ring", ring5.path,
        "--hid-sock", hid5.sock_path,
        "--crop", "20,40,120,80",
        "--rotate", "90",
        "--headless-verify", "1",
        "--summary-file", sum5_path,
    ],
    capture_output=True, text=True, timeout=15,
)
assert res5.returncode == 0, res5.stderr
time.sleep(0.05)
s5a = json.load(open(sum5_path, "r", encoding="utf-8"))
hid5_lines = hid5.snapshot()
want5 = ring5.read_want_ns()
hid5.close()
ring5.close()

expected_rot_pixels = crop_rotate_ref(make_bgra_frame(200, 200, 1), 200, 200, 20, 40, 120, 80, 90)
expected_hash = f"0x{fnv1a_64(expected_rot_pixels):016x}"
assert s5a["ok"] is True
assert s5a["last_width"] == 80 and s5a["last_height"] == 120 and s5a["rotate"] == 90
assert s5a["pixel_checksum"] == expected_hash, f"pixel checksum mismatch: got {s5a['pixel_checksum']}, expected {expected_hash}"
assert want5 > 0
# (0.5, 0.5) -> (0.40000, 0.40000); (0.25, 0.10) -> rot90^-1 = (0.10, 0.75) -> ((20+12)/200=0.16000, (40+60)/200=0.50000)
assert "touch move 0.40000 0.40000" in hid5_lines, hid5_lines
assert "touch move 0.16000 0.50000" in hid5_lines, hid5_lines
print(f"[PASS] Test 5a (--crop 20,40,120,80 --rotate 90): 80x120, pixel_checksum={expected_hash}, hid={hid5_lines}")

# Test 5b: --landscape on 200x300 -> 300x200 (rotate=90), off-center (0.25, 0.10) -> (0.10000, 0.75000)
s5b, _, hid5b = run_direct_case("landscape-200x300", 200, 300, ["--landscape"], frames=3)
assert s5b["last_width"] == 300 and s5b["last_height"] == 200 and s5b["rotate"] == 90
assert "touch move 0.50000 0.50000" in hid5b and "touch move 0.10000 0.75000" in hid5b, hid5b
print(f"[PASS] Test 5b (--landscape on 200x300 -> 300x200): hid={hid5b}")

# Test 5c: --rotate 180 and --rotate 270 on 200x300
s5c, _, hid5c = run_direct_case("rotate180", 200, 300, ["--rotate", "180"], frames=2)
assert s5c["last_width"] == 200 and s5c["last_height"] == 300 and s5c["rotate"] == 180
assert "touch move 0.75000 0.90000" in hid5c, hid5c

s5d, _, hid5d = run_direct_case("rotate270", 200, 300, ["--rotate", "270"], frames=2)
assert s5d["last_width"] == 300 and s5d["last_height"] == 200 and s5d["rotate"] == 270
assert "touch move 0.90000 0.25000" in hid5d, hid5d
print("[PASS] Test 5c (--rotate 180 & 270 inverse touch verified)")

# Test 6: onix-ios-launch --backend x86sim --sfbr-ring ... --trim-chrome --landscape --headless-verify 3
s6, want6, hid6 = run_direct_case(
    "launch-direct",
    200,
    300,
    ["--trim-chrome", "--landscape", "--bundle-id", "com.apple.Preferences", "--fps", "60"],
    frames=3,
    use_launch=True,
)
assert s6["ok"] is True and s6["frames_decoded"] == 3
assert s6["last_width"] == 286 and s6["last_height"] == 200 and s6["rotate"] == 90
assert s6["last_title"] == "com.apple.Preferences"
assert want6 > 0
assert "touch move 0.50000 0.50000" in hid6, hid6
print(f"[PASS] Test 6 (onix-ios-launch --backend x86sim --sfbr-ring): 286x200, want_ns={want6}")

# Test 6b: onix-ios-launch --backend auto --sfbr-ring ... --dry-run + install-desktop
dry = subprocess.check_output(
    [
        launch_bin, "--backend", "auto", "--sfbr-ring", "/dev/shm/x86sim-fb",
        "--hid-sock", "/tmp/simhid.sock", "--trim-chrome", "--landscape", "--dry-run",
    ],
    text=True,
)
dry_j = json.loads(dry)
assert dry_j["ok"] is True and dry_j["resolved_backend"] == "x86sim"
assert dry_j["sfbr_ring"] == "/dev/shm/x86sim-fb" and dry_j["trim_chrome"] is True and dry_j["landscape"] is True

desk_dir = os.path.join(tmp, "desktop")
desk_path = subprocess.check_output(
    [
        launch_bin, "install-desktop",
        "--backend", "x86sim",
        "--sfbr-ring", "/dev/shm/x86sim-fb",
        "--hid-sock", "/tmp/simhid.sock",
        "--bundle-id", "com.apple.Preferences",
        "--name", "iPad Settings",
        "--trim-chrome",
        "--landscape",
        "--output-dir", desk_dir,
    ],
    text=True,
).strip()
desk_txt = open(desk_path, "r", encoding="utf-8").read()
assert "--backend x86sim --sfbr-ring /dev/shm/x86sim-fb" in desk_txt
assert "--trim-chrome" in desk_txt and "--landscape" in desk_txt
assert "StartupWMClass=com.apple.Preferences" in desk_txt
print("[PASS] Test 6b (onix-ios-launch --backend auto --dry-run & install-desktop direct SFBR)")
PYTEST

        echo "ios-window-direct-sfbr-check passed" > "$out"
      '';
}
