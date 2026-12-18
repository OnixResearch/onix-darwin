# SPDX-License-Identifier: Apache-2.0
# Pure-sandbox checks for onix-ios-window native macOS/iPadOS pointer, trackpad,
# hardware keyboard, auto-orientation sync, and onix-ios-launch flag forwarding
# (x86_64-linux).
{ pkgs, self, system, packages }:

let
  inherit (pkgs) lib;
in
lib.optionalAttrs (system == "x86_64-linux") {
  ios-window-native-pointer-check =
    let
      client = packages.onix-ios-window;
    in
    pkgs.runCommand "onix-darwin-ios-window-native-pointer-check"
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

        # 2. Functional native pointer, hwkb, auto-selection, and orientation sync verification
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


def make_bgra_frame(w: int, h: int, seq: int) -> bytes:
    out = bytearray(w * h * 4)
    for y in range(h):
        for x in range(w):
            off = (y * w + x) * 4
            out[off + 0] = (x + seq * 7) & 0xFF
            out[off + 1] = (y + seq * 13) & 0xFF
            out[off + 2] = ((x ^ y) + seq * 5) & 0xFF
            out[off + 3] = 0xFF
    return bytes(out)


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


def run_case(name: str, w: int, h: int, extra_args: list, frames: int = 3, use_launch: bool = False):
    sub = os.path.join(tmp, name)
    os.makedirs(sub, exist_ok=True)
    ring_path = os.path.join(sub, "simfb.ring")
    hid_sock = os.path.join(sub, "simhid.sock")
    summary_path = os.path.join(sub, "summary.json")

    ring = SyntheticSfbrRing(ring_path, w, h, slots=3)
    hid = MockSimHid(hid_sock)
    stop_ev = threading.Event()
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
        lines = hid.snapshot()
        summary = json.load(open(summary_path, "r", encoding="utf-8"))
        return summary, lines
    finally:
        stop_ev.set()
        pub_t.join(timeout=2.0)
        hid.close()
        ring.close()


# Test 1: Explicit --input-mode pointer --hwkb with crop+rotate emits exact verified init + pointer/hover commands
s1, hid1 = run_case(
    "explicit-pointer-hwkb",
    200,
    300,
    ["--input-mode", "pointer", "--hwkb", "--crop", "20,30,120,180", "--rotate", "90"],
    frames=3,
)
assert s1["ok"] is True
assert s1["input_mode"] == "pointer", s1
assert s1["input_mode_requested"] == "pointer", s1
assert s1["hwkb"] is True, s1
assert s1["auto_orientation"] is False, s1
assert hid1 == [
    "hwkb connect",
    "trackpad on",
    "pointer at 0.40000 0.40000",
    "pointer at 0.16000 0.55000",
], f"unexpected pointer+hwkb hid lines: {hid1}"
assert not any(l.startswith("touch ") for l in hid1), hid1
print(f"[PASS] Test 1 (--input-mode pointer --hwkb + crop/rot90): {hid1}")

# Test 2: Explicit --input-mode touch --no-hwkb preserves pure touch mode even on tablet aspect
s2, hid2 = run_case(
    "explicit-touch-no-hwkb",
    200,
    300,
    ["--input-mode", "touch", "--no-hwkb"],
    frames=3,
)
assert s2["ok"] is True
assert s2["input_mode"] == "touch", s2
assert s2["input_mode_requested"] == "touch", s2
assert s2["hwkb"] is False, s2
assert s2["auto_orientation"] is False, s2
assert hid2 == ["touch move 0.50000 0.50000"], f"unexpected touch hid lines: {hid2}"
print(f"[PASS] Test 2 (--input-mode touch --no-hwkb): {hid2}")

# Test 3: --input-mode auto selects pointer (+hwkb ON by default) on tablet 200x300
s3, hid3 = run_case("auto-tablet-200x300", 200, 300, ["--input-mode", "auto"], frames=3)
assert s3["ok"] is True
assert s3["input_mode"] == "pointer", s3
assert s3["input_mode_requested"] == "auto", s3
assert s3["hwkb"] is True, s3
assert "hwkb connect" in hid3, hid3
assert "trackpad on" in hid3, hid3
assert "pointer at 0.50000 0.50000" in hid3, hid3
print(f"[PASS] Test 3 (--input-mode auto tablet 200x300 -> pointer, hwkb=true): {hid3}")

# Test 4: --input-mode auto selects touch (+hwkb OFF by default) on phone 200x400
s4, hid4 = run_case("auto-phone-200x400", 200, 400, ["--input-mode", "auto"], frames=3)
assert s4["ok"] is True
assert s4["input_mode"] == "touch", s4
assert s4["input_mode_requested"] == "auto", s4
assert s4["hwkb"] is False, s4
assert hid4 == ["touch move 0.50000 0.50000"], f"unexpected auto phone hid lines: {hid4}"
print(f"[PASS] Test 4 (--input-mode auto phone 200x400 -> touch, hwkb=false): {hid4}")

# Test 5: --input-mode auto selects pointer on landscape 300x200
s5, hid5 = run_case("auto-landscape-300x200", 300, 200, ["--input-mode", "auto"], frames=2)
assert s5["ok"] is True
assert s5["input_mode"] == "pointer", s5
assert s5["hwkb"] is True, s5
assert "hwkb connect" in hid5 and "trackpad on" in hid5 and "pointer at 0.50000 0.50000" in hid5, hid5
print(f"[PASS] Test 5 (--input-mode auto landscape 300x200 -> pointer): {hid5}")

# Test 6: --auto-orientation emits verified camelCase simhid orientation commands
s6a, hid6a = run_case(
    "auto-orient-landscape",
    200,
    300,
    ["--input-mode", "pointer", "--hwkb", "--auto-orientation", "--width", "800", "--height", "600"],
    frames=2,
)
assert s6a["ok"] is True and s6a["auto_orientation"] is True, s6a
assert "orientation landscapeLeft" in hid6a, f"expected camelCase orientation landscapeLeft, got: {hid6a}"

s6b, hid6b = run_case(
    "auto-orient-portrait",
    300,
    200,
    ["--input-mode", "pointer", "--no-hwkb", "--auto-orientation", "--width", "430", "--height", "932"],
    frames=2,
)
assert s6b["ok"] is True and s6b["auto_orientation"] is True and s6b["hwkb"] is False, s6b
assert "hwkb connect" not in hid6b, hid6b
assert "trackpad on" in hid6b, hid6b
assert "orientation portrait" in hid6b, f"expected orientation portrait, got: {hid6b}"

s6c, hid6c = run_case(
    "no-auto-orient",
    200,
    300,
    ["--input-mode", "pointer", "--no-auto-orientation", "--width", "800", "--height", "600"],
    frames=2,
)
assert s6c["ok"] is True and s6c["auto_orientation"] is False, s6c
assert not any(l.startswith("orientation ") for l in hid6c), hid6c
print(f"[PASS] Test 6 (--auto-orientation / --no-auto-orientation): land={hid6a}, port={hid6b}")

# Test 7: onix-ios-launch forwards --input-mode, --hwkb/--no-hwkb, --auto-orientation/--no-auto-orientation
s7, hid7 = run_case(
    "launch-forward-pointer",
    200,
    300,
    ["--input-mode", "pointer", "--hwkb", "--auto-orientation", "--width", "800", "--height", "600"],
    frames=3,
    use_launch=True,
)
assert s7["ok"] is True
assert s7["input_mode"] == "pointer" and s7["hwkb"] is True and s7["auto_orientation"] is True, s7
assert "hwkb connect" in hid7 and "trackpad on" in hid7 and "pointer at 0.50000 0.50000" in hid7, hid7
assert "orientation landscapeLeft" in hid7, hid7

dry = subprocess.check_output(
    [
        launch_bin, "--backend", "x86sim", "--sfbr-ring", "/dev/shm/x86sim-fb",
        "--input-mode", "touch", "--no-hwkb", "--no-auto-orientation", "--dry-run",
    ],
    text=True,
)
dry_j = json.loads(dry)
assert dry_j["ok"] is True
assert dry_j["input_mode"] == "touch" and dry_j["hwkb"] is False and dry_j["auto_orientation"] is False, dry_j

desk_dir = os.path.join(tmp, "desktop")
desk_path = subprocess.check_output(
    [
        launch_bin, "install-desktop",
        "--backend", "x86sim",
        "--sfbr-ring", "/dev/shm/x86sim-fb",
        "--hid-sock", "/tmp/simhid.sock",
        "--bundle-id", "com.apple.Pages",
        "--name", "Pages (iPadOS)",
        "--input-mode", "pointer",
        "--hwkb",
        "--auto-orientation",
        "--output-dir", desk_dir,
    ],
    text=True,
).strip()
desk_txt = open(desk_path, "r", encoding="utf-8").read()
assert "--input-mode pointer" in desk_txt and "--hwkb" in desk_txt and "--auto-orientation" in desk_txt, desk_txt

# Negative CLI check for invalid --input-mode
bad_win = subprocess.run([win_bin, "--input-mode", "bogus"], capture_output=True, text=True)
assert bad_win.returncode != 0
bad_launch = subprocess.run([launch_bin, "--backend", "x86sim", "--input-mode", "bogus"], capture_output=True, text=True)
assert bad_launch.returncode != 0
print("[PASS] Test 7 (onix-ios-launch forwarding, --dry-run, install-desktop, invalid-arg rejection)")

# Test 8: stdio/socket --headless-verify summary JSON reports input_mode, hwkb, auto_orientation
bgra = make_bgra_frame(32, 24, 1)
hdr = struct.pack("<4sHHIII", b"ONIX", 1, 1, 32, 24, len(bgra))
stdio_res = subprocess.run(
    [win_bin, "--input-mode", "pointer", "--hwkb", "--auto-orientation", "--headless-verify", "1"],
    input=hdr + bgra,
    capture_output=True,
    check=True,
)
stdio_sum = json.loads(stdio_res.stderr.decode())
assert stdio_sum["ok"] is True
assert stdio_sum["input_mode"] == "pointer"
assert stdio_sum["hwkb"] is True
assert stdio_sum["auto_orientation"] is True
print("[PASS] Test 8 (stdio --headless-verify summary JSON fields)")
PYTEST

        echo "ios-window-native-pointer-check passed" > "$out"
      '';
}
