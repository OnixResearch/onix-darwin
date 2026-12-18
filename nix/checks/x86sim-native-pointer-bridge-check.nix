# SPDX-License-Identifier: Apache-2.0
# Pure-sandbox checks for native iPadOS pointer/trackpad/HWKB, live orientation,
# and Layer B.1 dynamic multi-window scene region splitting (--region-file / --scene-id)
# in onix-x86sim-surface-bridge and onix-x86sim-web-kiosk (x86_64-linux).
{ pkgs, self, system, packages }:

let
  inherit (pkgs) lib;
in
lib.optionalAttrs (system == "x86_64-linux") {
  x86sim-native-pointer-bridge-check =
    let
      bridge = packages.onix-x86sim-surface-bridge;
      webKiosk = packages.onix-x86sim-web-kiosk;
      client = packages.onix-ios-window;
    in
    pkgs.runCommand "onix-darwin-x86sim-native-pointer-bridge-check"
      {
        nativeBuildInputs = [
          pkgs.jq
          pkgs.python3
        ];
        exportReferencesGraph = [
          "bridge-refs"
          bridge
          "kiosk-refs"
          webKiosk
        ];
      }
      ''
        set -euo pipefail

        # 1. Apache-2.0 closure firewall: zero Nix store refs to x86sim or qemu-vphone
        test "${bridge.meta.license.spdxId}" = "Apache-2.0"
        test "${webKiosk.meta.license.spdxId}" = "Apache-2.0"
        test -x "${bridge}/bin/onix-x86sim-surface-bridge"
        test -x "${webKiosk}/bin/onix-x86sim-web-kiosk"

        python3 - "${bridge}" "${webKiosk}" bridge-refs kiosk-refs <<"PYFW"
import sys

bridge_out, kiosk_out, bridge_graph, kiosk_graph = sys.argv[1:5]
allowed_self = {bridge_out, kiosk_out}

for label, graph_path in (("onix-x86sim-surface-bridge", bridge_graph), ("onix-x86sim-web-kiosk", kiosk_graph)):
    lines = [l.strip() for l in open(graph_path, "r", encoding="utf-8") if l.strip().startswith("/nix/store/")]
    for sp in lines:
        if sp in allowed_self:
            continue
        low = sp.lower()
        assert "x86sim" not in low, f"LICENSE FIREWALL VIOLATION: {label} closure references {sp}"
        assert "qemu-vphone" not in low and "vphone" not in low, (
            f"LICENSE FIREWALL VIOLATION: {label} closure references {sp}"
        )
print(f"[PASS] License firewall verified for {bridge_out} and {kiosk_out}")
PYFW

        # 2. Functional end-to-end tests in pure sandbox
        tmp="$(mktemp -d)"
        trap 'rm -rf "$tmp"' EXIT

        python3 - \
          "${bridge}/bin/onix-x86sim-surface-bridge" \
          "${webKiosk}/bin/onix-x86sim-web-kiosk" \
          "${client}/bin/onix-ios-window" \
          "$tmp" <<"PYTEST"
import json
import mmap
import os
import socket
import struct
import subprocess
import sys
import threading
import time
import urllib.request
import zlib

bridge_bin, kiosk_bin, client_bin, tmp = sys.argv[1:5]


class _BridgeMod:
    @staticmethod
    def make_synthetic_bgra(width: int, height: int, frame_idx: int) -> bytes:
        shift = (frame_idx * 11) & 0xFF
        row = bytearray(width * 4)
        for x in range(width):
            b = (x + shift) & 0xFF
            g = ((x * 3) ^ shift) & 0xFF
            r = (255 - b) & 0xFF
            off = x * 4
            row[off] = b
            row[off + 1] = g
            row[off + 2] = r
            row[off + 3] = 0xFF
        out = bytearray(width * height * 4)
        stride = width * 4
        bar = (frame_idx * 7) % max(1, height)
        bar_row = b"\x20\xE0\xFF\xFF" * width
        for y in range(height):
            out[y * stride : (y + 1) * stride] = bar_row if abs(y - bar) < 3 else row
        return bytes(out)

    class SyntheticSfbrWriter:
        def __init__(self, path: str, width: int, height: int, slots: int = 3):
            self.path = path
            self.width = max(1, int(width))
            self.height = max(1, int(height))
            self.slots = max(1, int(slots))
            self.stride = ((self.width * 4 + 63) // 64) * 64 + 64
            self.slot_bytes = self.stride * self.height
            self.total_size = 4096 + self.slots * self.slot_bytes
            self.seq = 0
            os.makedirs(os.path.dirname(os.path.abspath(self.path)), exist_ok=True)
            self._fd = os.open(self.path, os.O_RDWR | os.O_CREAT | os.O_TRUNC, 0o600)
            os.ftruncate(self._fd, self.total_size)
            self._mm = mmap.mmap(self._fd, self.total_size, access=mmap.ACCESS_WRITE)
            self._mm[0:4] = b"SFBR"
            struct.pack_into("<III", self._mm, 4, 3, self.slots, self.slot_bytes)
            struct.pack_into("<QIQQ", self._mm, 32, 0, 0, 0, 0)

        def publish_next(self) -> int:
            next_seq = self.seq + 1
            slot_idx = (next_seq - 1) % self.slots
            tight = _BridgeMod.make_synthetic_bgra(self.width, self.height, next_seq)
            base = 4096 + slot_idx * self.slot_bytes
            tight_stride = self.width * 4
            for y in range(self.height):
                self._mm[base + y * self.stride : base + y * self.stride + tight_stride] = (
                    tight[y * tight_stride : (y + 1) * tight_stride]
                )
            struct.pack_into(
                "<QQIIII", self._mm, 64 + 32 * slot_idx,
                next_seq, time.time_ns(), self.width, self.height, self.stride, 0,
            )
            struct.pack_into("<I", self._mm, 40, slot_idx)
            struct.pack_into("<Q", self._mm, 32, next_seq)
            self.seq = next_seq
            return next_seq

        def close(self) -> None:
            if getattr(self, "_mm", None) is not None:
                self._mm.close()
                self._mm = None
            if getattr(self, "_fd", None) is not None:
                os.close(self._fd)
                self._fd = None


bridge_mod = _BridgeMod()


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
        srv.listen(16)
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
                t = threading.Thread(target=self._handle_conn, args=(conn,), daemon=True)
                t.start()
        finally:
            srv.close()

    def _handle_conn(self, conn: socket.socket) -> None:
        with conn:
            fp = conn.makefile("r", encoding="utf-8")
            for line in fp:
                line = line.strip()
                if line:
                    with self._lock:
                        self.lines.append(line)

    def wait_for(self, expected: str, timeout: float = 3.0) -> bool:
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            with self._lock:
                if expected in self.lines:
                    return True
            time.sleep(0.02)
        return False

    def snapshot(self):
        with self._lock:
            return list(self.lines)

    def clear(self):
        with self._lock:
            self.lines.clear()

    def close(self) -> None:
        self._stop.set()
        self._thread.join(timeout=2.0)


def read_exact(fp, n: int):
    buf = bytearray()
    while len(buf) < n:
        chunk = fp.read(n - len(buf))
        if not chunk:
            return None
        buf.extend(chunk)
    return bytes(buf)


def parse_and_validate_png(data: bytes):
    assert data.startswith(b"\x89PNG\r\n\x1a\n"), "bad PNG signature"
    pos = 8
    ihdr = None
    idat_parts = []
    seen_iend = False
    while pos < len(data):
        length = struct.unpack_from(">I", data, pos)[0]
        ctype = data[pos + 4 : pos + 8]
        cdata = data[pos + 8 : pos + 8 + length]
        crc_got = struct.unpack_from(">I", data, pos + 8 + length)[0]
        crc_exp = zlib.crc32(cdata, zlib.crc32(ctype)) & 0xFFFFFFFF
        assert crc_got == crc_exp, f"CRC mismatch on chunk {ctype!r}"
        pos += 12 + length
        if ctype == b"IHDR":
            ihdr = struct.unpack(">IIBBBBB", cdata)
        elif ctype == b"IDAT":
            idat_parts.append(cdata)
        elif ctype == b"IEND":
            seen_iend = True
            break
    assert ihdr is not None and seen_iend
    w, h, bit_depth, color_type, comp, filt, interlace = ihdr
    assert (bit_depth, color_type, comp, filt, interlace) == (8, 2, 0, 0, 0)
    raw = zlib.decompress(b"".join(idat_parts))
    assert len(raw) == h * (1 + w * 3)
    return (w, h)


def atomic_write_json(path: str, obj: dict) -> None:
    tmp_path = f"{path}.tmp.{os.getpid()}.{time.monotonic_ns()}"
    with open(tmp_path, "w", encoding="utf-8") as fp:
        json.dump(obj, fp)
    os.replace(tmp_path, path)


# =====================================================================
# Test 1: --input-mode pointer --hwkb: init, hover (buttons=0),
#         left click, right click (Ctrl+click), smooth scroll, orientation
# =====================================================================
def run_stdio_events(name: str, extra_args: list, src_w: int, src_h: int, events: list):
    sub = os.path.join(tmp, name)
    os.makedirs(sub, exist_ok=True)
    ring_path = os.path.join(sub, "simfb.ring")
    hid_sock = os.path.join(sub, "simhid.sock")
    hid = MockSimHid(hid_sock)
    proc = subprocess.Popen(
        [
            bridge_bin,
            "--stdio",
            "--synthetic-sfbr", ring_path,
            "--hid-sock", hid_sock,
            "--width", str(src_w),
            "--height", str(src_h),
            "--fps", "120",
            "--max-frames", "4",
        ] + extra_args,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )
    assert proc.stdin is not None and proc.stdout is not None
    for ev in events:
        proc.stdin.write((json.dumps(ev) + "\n").encode("utf-8"))
    proc.stdin.flush()

    metas = []
    frames = []
    while True:
        hdr = read_exact(proc.stdout, 20)
        if hdr is None:
            break
        magic, ver, mtype, w, h, plen = struct.unpack("<4sHHIII", hdr)
        assert magic == b"ONIX" and ver == 1
        payload = read_exact(proc.stdout, plen)
        assert payload is not None
        if mtype == 3:
            metas.append(json.loads(payload.decode("utf-8")))
        elif mtype == 1:
            frames.append((w, h, len(payload)))
            if len(frames) == 1:
                time.sleep(0.08)
                proc.stdin.write(b'{"type":"quit"}\n')
                proc.stdin.flush()

    proc.stdin.close()
    err = proc.stderr.read().decode("utf-8", errors="replace") if proc.stderr else ""
    assert proc.wait(timeout=15) == 0, f"{name} failed: {err}"
    time.sleep(0.05)
    lines = hid.snapshot()
    hid.close()
    return metas, frames, lines


ptr_events = [
    {"type": "mouse_move", "x": 0.25, "y": 0.40, "buttons": 0},
    {"type": "mouse_down", "button": 1, "x": 0.30, "y": 0.50},
    {"type": "mouse_up", "button": 1, "x": 0.30, "y": 0.50},
    {"type": "mouse_down", "button": 3, "x": 0.60, "y": 0.70},
    {"type": "mouse_up", "button": 3, "x": 0.60, "y": 0.70},
    {"type": "scroll", "x": 0.50, "y": 0.50, "dx": 0.0, "dy": -1.5},
    {"type": "orientation", "orientation": "landscape"},
    {"type": "orientation", "orientation": "portrait"},
    {"type": "orientation", "toggle": True},
]
metas_ptr, frames_ptr, lines_ptr = run_stdio_events(
    "pointer-hwkb",
    ["--input-mode", "pointer", "--hwkb"],
    300,
    200,
    ptr_events,
)
by_ev_ptr = {m["event"]: m for m in metas_ptr}
assert by_ev_ptr["ready"]["input_mode"] == "pointer"
assert by_ev_ptr["ready"]["hwkb"] is True
assert by_ev_ptr["closed"]["input_mode"] == "pointer"
assert by_ev_ptr["closed"]["hwkb"] is True

expected_subseq = [
    "hwkb connect",
    "trackpad on",
    "pointer at 0.25000 0.40000",
    "pointer at 0.30000 0.50000",
    "pointer button down",
    "pointer at 0.30000 0.50000",
    "pointer button up",
    "key down 224",
    "pointer at 0.60000 0.70000",
    "pointer button down",
    "pointer at 0.60000 0.70000",
    "pointer button up",
    "key up 224",
    "wheel notch -0.0000 1.5000 0.50000 0.50000",
    "orientation landscapeLeft",
    "orientation portrait",
    "orientation landscapeLeft",
]
# Verify exact ordering of all pointer/hwkb/scroll/orientation commands
pos = 0
for exp in expected_subseq:
    found = False
    while pos < len(lines_ptr):
        got = lines_ptr[pos]
        pos += 1
        # Allow "-0.0000" or "0.0000" formatting for zero float
        if got == exp or (exp.startswith("wheel notch ") and got == exp.replace("-0.0000", "0.0000")):
            found = True
            break
    assert found, f"missing expected simhid command {exp!r} in order; got: {lines_ptr}"
assert not any(l.startswith("touch ") for l in lines_ptr), f"unexpected touch cmd in pointer mode: {lines_ptr}"
assert "button lock down" not in lines_ptr, f"right click must not send button lock in pointer mode: {lines_ptr}"
print(f"[PASS] Test 1: --input-mode pointer --hwkb hover, left/right click, wheel notch, orientation ({len(lines_ptr)} cmds)")

# Test 1b: --input-mode pointer --no-hwkb omits hwkb connect but keeps trackpad on
_, _, lines_nohwkb = run_stdio_events(
    "pointer-nohwkb",
    ["--input-mode", "pointer", "--no-hwkb"],
    200,
    200,
    [{"type": "mouse_move", "x": 0.5, "y": 0.5, "buttons": 0}],
)
assert "trackpad on" in lines_nohwkb and "hwkb connect" not in lines_nohwkb, f"got: {lines_nohwkb}"
assert "pointer at 0.50000 0.50000" in lines_nohwkb
print("[PASS] Test 1b: --input-mode pointer --no-hwkb sends trackpad on without hwkb connect")


# =====================================================================
# Test 2: Layer B.1 live multi-window scene splitting!
#   ONE synthetic 400x300 SFBR ring + ONE shared scenes.json with 2 scenes
#   (app-left: 0,0,200,300 and app-right: 200,0,200,300)
#   -> TWO concurrent onix-x86sim-surface-bridge + onix-ios-window --headless-verify 5
#   clients receiving exact 200x300 frames AND sending touches that inverse-map
#   to x=0.25 (left center) vs x=0.75 (right center) on the SAME shared simhid.sock!
# =====================================================================
multi_dir = os.path.join(tmp, "layer-b1-multi")
os.makedirs(multi_dir, exist_ok=True)
shared_ring = os.path.join(multi_dir, "shared-simfb.ring")
shared_hid_sock = os.path.join(multi_dir, "shared-simhid.sock")
scenes_json = os.path.join(multi_dir, "scenes.json")
left_sock = os.path.join(multi_dir, "win-left.sock")
right_sock = os.path.join(multi_dir, "win-right.sock")
left_summary_path = os.path.join(multi_dir, "summary-left.json")
right_summary_path = os.path.join(multi_dir, "summary-right.json")

atomic_write_json(
    scenes_json,
    {
        "schema": "onix-ios-scenes-v1",
        "scenes": {
            "app-left": {"x": 0, "y": 0, "w": 200, "h": 300, "title": "Left App"},
            "app-right": {"x": 200, "y": 0, "w": 200, "h": 300, "title": "Right App"},
        },
    },
)

shared_hid = MockSimHid(shared_hid_sock)
writer = bridge_mod.SyntheticSfbrWriter(shared_ring, 400, 300, slots=3)
writer.publish_next()
writer_stop = threading.Event()


def pump_shared_ring():
    while not writer_stop.is_set():
        if writer_stop.wait(1.0 / 60.0):
            break
        writer.publish_next()


pump_thread = threading.Thread(target=pump_shared_ring, daemon=True)
pump_thread.start()

bridge_left = subprocess.Popen(
    [
        bridge_bin,
        "--socket", left_sock,
        "--once",
        "--ring", shared_ring,
        "--hid-sock", shared_hid_sock,
        "--region-file", scenes_json,
        "--scene-id", "app-left",
        "--fps", "120",
        "--max-frames", "40",
        "--title", "Left Scene",
    ],
    stdout=subprocess.PIPE,
    stderr=subprocess.PIPE,
    text=True,
)
bridge_right = subprocess.Popen(
    [
        bridge_bin,
        "--socket", right_sock,
        "--once",
        "--ring", shared_ring,
        "--hid-sock", shared_hid_sock,
        "--region-file", scenes_json,
        "--scene-id", "app-right",
        "--fps", "120",
        "--max-frames", "40",
        "--title", "Right Scene",
    ],
    stdout=subprocess.PIPE,
    stderr=subprocess.PIPE,
    text=True,
)

for sock_p in (left_sock, right_sock):
    for _ in range(100):
        if os.path.exists(sock_p):
            break
        time.sleep(0.02)
    assert os.path.exists(sock_p), f"bridge socket missing: {sock_p}"

# Launch BOTH onix-ios-window clients concurrently!
client_left = subprocess.Popen(
    [
        client_bin,
        "--socket", left_sock,
        "--headless-verify", "5",
        "--summary-file", left_summary_path,
    ],
    stdout=subprocess.PIPE,
    stderr=subprocess.PIPE,
    text=True,
)
client_right = subprocess.Popen(
    [
        client_bin,
        "--socket", right_sock,
        "--headless-verify", "5",
        "--summary-file", right_summary_path,
    ],
    stdout=subprocess.PIPE,
    stderr=subprocess.PIPE,
    text=True,
)

cl_out, cl_err = client_left.communicate(timeout=15)
cr_out, cr_err = client_right.communicate(timeout=15)
assert client_left.returncode == 0, f"left window failed: {cl_err}"
assert client_right.returncode == 0, f"right window failed: {cr_err}"

bl_out, bl_err = bridge_left.communicate(timeout=15)
br_out, br_err = bridge_right.communicate(timeout=15)
assert bridge_left.returncode == 0, f"left bridge failed: {bl_err}"
assert bridge_right.returncode == 0, f"right bridge failed: {br_err}"

writer_stop.set()
pump_thread.join(timeout=2.0)
writer.close()

time.sleep(0.05)
shared_hid_lines = shared_hid.snapshot()
shared_hid.close()

sum_l = json.load(open(left_summary_path, "r", encoding="utf-8"))
sum_r = json.load(open(right_summary_path, "r", encoding="utf-8"))
assert sum_l["ok"] is True and sum_l["bgra_frames"] == 5 and (sum_l["last_width"], sum_l["last_height"]) == (200, 300), sum_l
assert sum_r["ok"] is True and sum_r["bgra_frames"] == 5 and (sum_r["last_width"], sum_r["last_height"]) == (200, 300), sum_r
# Left window (0..200) center 0.5 -> (0 + 0.5*200)/400 = 0.25000, y = 0.50000
# Right window (200..400) center 0.5 -> (200 + 0.5*200)/400 = 0.75000, y = 0.50000
assert "touch move 0.25000 0.50000" in shared_hid_lines, f"missing left-window inverse touch: {shared_hid_lines}"
assert "touch move 0.75000 0.50000" in shared_hid_lines, f"missing right-window inverse touch: {shared_hid_lines}"
print(
    f"[PASS] Test 2 (Layer B.1 multi-window split): 2 concurrent 200x300 windows from 1 400x300 SFBR ring; "
    f"shared simhid={shared_hid_lines}"
)


# =====================================================================
# Test 3: Live dynamic resize of scenes.json mid-session + malformed JSON resilience
# =====================================================================
dyn_dir = os.path.join(tmp, "layer-b1-dynamic")
os.makedirs(dyn_dir, exist_ok=True)
dyn_ring = os.path.join(dyn_dir, "simfb.ring")
dyn_hid_sock = os.path.join(dyn_dir, "simhid.sock")
dyn_scenes = os.path.join(dyn_dir, "scenes.json")

atomic_write_json(
    dyn_scenes,
    {
        "schema": "onix-ios-scenes-v1",
        "scenes": {
            "com.apple.Preferences": {"x": 0, "y": 0, "w": 200, "h": 300, "title": "Settings"},
        },
    },
)

dyn_hid = MockSimHid(dyn_hid_sock)
dyn_writer = bridge_mod.SyntheticSfbrWriter(dyn_ring, 400, 300, slots=3)
dyn_writer.publish_next()

dyn_proc = subprocess.Popen(
    [
        bridge_bin,
        "--stdio",
        "--ring", dyn_ring,
        "--hid-sock", dyn_hid_sock,
        "--region-file", dyn_scenes,
        "--scene-id", "com.apple.Preferences",
        "--input-mode", "pointer",
        "--fps", "60",
    ],
    stdin=subprocess.PIPE,
    stdout=subprocess.PIPE,
    stderr=subprocess.PIPE,
)
assert dyn_proc.stdin is not None and dyn_proc.stdout is not None

seen_metas = []
seen_frames = []
got_initial = threading.Event()
got_resized = threading.Event()


def read_dyn_stream():
    while True:
        hdr = read_exact(dyn_proc.stdout, 20)
        if hdr is None:
            break
        magic, ver, mtype, w, h, plen = struct.unpack("<4sHHIII", hdr)
        assert magic == b"ONIX" and ver == 1
        payload = read_exact(dyn_proc.stdout, plen)
        if payload is None:
            break
        if mtype == 3:
            m = json.loads(payload.decode("utf-8"))
            seen_metas.append(m)
            if m.get("event") == "geometry" and (m.get("output_width"), m.get("output_height")) == (200, 300):
                got_initial.set()
            if m.get("event") == "geometry" and (m.get("output_width"), m.get("output_height")) == (160, 240):
                got_resized.set()
        elif mtype == 1:
            seen_frames.append((w, h, len(payload)))


t_dyn = threading.Thread(target=read_dyn_stream, daemon=True)
t_dyn.start()

assert got_initial.wait(5.0), f"never received initial 200x300 geometry: {seen_metas}"

# 3a. Write malformed/partial JSON -> bridge MUST NOT crash and MUST retain previous 200x300 rect
with open(dyn_scenes, "w", encoding="utf-8") as mf:
    mf.write('{"schema": "onix-ios-scenes-v1", "scenes": {"com.apple.Preferences": {"x": ')
time.sleep(0.18)
dyn_proc.stdin.write(b'{"type":"mouse_move","x":0.5,"y":0.5,"buttons":0}\n')
dyn_proc.stdin.flush()
assert dyn_hid.wait_for("pointer at 0.25000 0.50000"), f"malformed JSON broke previous rect: {dyn_hid.snapshot()}"

# 3b. Atomically update scenes.json to new position & size: x=120, y=30, w=160, h=240
#     Notice: dyn_writer does NOT even publish a new SFBR seq — bridge MUST still re-emit!
atomic_write_json(
    dyn_scenes,
    {
        "schema": "onix-ios-scenes-v1",
        "scenes": {
            "com.apple.Preferences": {"x": 120, "y": 30, "w": 160, "h": 240, "title": "Settings Resized"},
        },
    },
)
assert got_resized.wait(5.0), f"never received resized 160x240 geometry: {seen_metas}"
# Wait briefly for the resized BGRA frame right after geometry META_JSON
deadline = time.monotonic() + 3.0
while time.monotonic() < deadline and not any((w, h) == (160, 240) for (w, h, _) in seen_frames):
    time.sleep(0.02)
assert any((w, h, plen) == (160, 240, 160 * 240 * 4) for (w, h, plen) in seen_frames), (
    f"missing resized 160x240 BGRA frame: {seen_frames}"
)

# 3c. Verify SimHidSink inverse transform updated live!
#     Center (0.5, 0.5) in (120, 30, 160, 240) on 400x300 -> ((120+80)/400=0.50000, (30+120)/300=0.50000)
#     Corner (0.25, 0.25) -> ((120+40)/400=0.40000, (30+60)/300=0.30000)
dyn_proc.stdin.write(b'{"type":"mouse_move","x":0.25,"y":0.25,"buttons":0}\n')
dyn_proc.stdin.flush()
assert dyn_hid.wait_for("pointer at 0.40000 0.30000"), f"live resize transform not updated: {dyn_hid.snapshot()}"

dyn_proc.stdin.write(b'{"type":"quit"}\n')
dyn_proc.stdin.flush()
dyn_proc.stdin.close()
assert dyn_proc.wait(timeout=10) == 0
t_dyn.join(timeout=2.0)
dyn_writer.close()
dyn_hid.close()

geom_events = [m for m in seen_metas if m.get("event") == "geometry"]
assert len(geom_events) >= 2
assert geom_events[0]["scene_id"] == "com.apple.Preferences"
assert geom_events[0]["crop"] == {"x": 0, "y": 0, "w": 200, "h": 300}
assert geom_events[-1]["scene_id"] == "com.apple.Preferences"
assert geom_events[-1]["crop"] == {"x": 120, "y": 30, "w": 160, "h": 240}
assert geom_events[-1]["output_width"] == 160 and geom_events[-1]["output_height"] == 240
print("[PASS] Test 3: live dynamic scenes.json resize + malformed JSON resilience + live SimHidSink update")


# =====================================================================
# Test 4: onix-x86sim-web-kiosk with --input-mode pointer --hwkb
#         --region-file --scene-id (hover, right-click, Ctrl+Shift+R, live resize)
# =====================================================================
kiosk_dir = os.path.join(tmp, "kiosk-pointer-scene")
os.makedirs(kiosk_dir, exist_ok=True)
kiosk_ring = os.path.join(kiosk_dir, "simfb.ring")
kiosk_hid_sock = os.path.join(kiosk_dir, "simhid.sock")
kiosk_scenes = os.path.join(kiosk_dir, "scenes.json")
atomic_write_json(
    kiosk_scenes,
    {
        "schema": "onix-ios-scenes-v1",
        "scenes": {
            "com.apple.mobilesafari": {"x": 200, "y": 0, "w": 200, "h": 300, "title": "Safari"},
        },
    },
)

kiosk_hid = MockSimHid(kiosk_hid_sock)
with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as probe:
    probe.bind(("127.0.0.1", 0))
    port = probe.getsockname()[1]

kiosk = subprocess.Popen(
    [
        kiosk_bin,
        "--host", "127.0.0.1",
        "--port", str(port),
        "--synthetic-sfbr", kiosk_ring,
        "--hid-sock", kiosk_hid_sock,
        "--width", "400",
        "--height", "300",
        "--input-mode", "pointer",
        "--hwkb",
        "--region-file", kiosk_scenes,
        "--scene-id", "com.apple.mobilesafari",
        "--fps", "30",
        "--title", "Safari Scene",
        "--app-id", "com.apple.mobilesafari",
    ],
    stdout=subprocess.PIPE,
    stderr=subprocess.PIPE,
    text=True,
)
base_url = f"http://127.0.0.1:{port}"
try:
    health = None
    for _ in range(100):
        try:
            with urllib.request.urlopen(f"{base_url}/health", timeout=2) as resp:
                health = json.loads(resp.read().decode("utf-8"))
                break
        except Exception:
            time.sleep(0.05)
    assert health is not None, "web kiosk failed to start"
    assert health["input_mode"] == "pointer"
    assert health["hwkb"] is True
    assert health["scene_id"] == "com.apple.mobilesafari"
    assert health["crop"] == {"x": 200, "y": 0, "w": 200, "h": 300}
    assert (health["output_width"], health["output_height"]) == (200, 300)

    # Verify HTML5 UI includes Ctrl+Shift+R orientation toggle, hover pointermove, contextmenu forwarding
    with urllib.request.urlopen(f"{base_url}/", timeout=5) as resp:
        html_doc = resp.read().decode("utf-8")
    for needle in ('"orientation"', 'e.code === "KeyR"', 'inputMode !== "pointer"', 'contextmenu', 'pill-mode'):
        assert needle in html_doc, f"web kiosk HTML missing {needle!r}"

    # Verify initial PNG is 200x300
    with urllib.request.urlopen(f"{base_url}/frame.png", timeout=5) as resp:
        assert parse_and_validate_png(resp.read()) == (200, 300)

    # Verify init commands arrived
    assert kiosk_hid.wait_for("hwkb connect"), kiosk_hid.snapshot()
    assert kiosk_hid.wait_for("trackpad on"), kiosk_hid.snapshot()

    # POST /input hover + right-click + orientation toggle
    req = urllib.request.Request(
        f"{base_url}/input",
        data=json.dumps([
            {"type": "mouse_move", "x": 0.5, "y": 0.5, "buttons": 0},
            {"type": "mouse_down", "button": 3, "x": 0.5, "y": 0.5},
            {"type": "mouse_up", "button": 3, "x": 0.5, "y": 0.5},
            {"type": "orientation", "toggle": True},
        ]).encode("utf-8"),
        headers={"Content-Type": "application/json"},
        method="POST",
    )
    with urllib.request.urlopen(req, timeout=5) as resp:
        res = json.loads(resp.read().decode("utf-8"))
    assert res["ok"] is True and res["commands_sent"] == 8, f"unexpected kiosk /input response: {res}"
    assert kiosk_hid.wait_for("pointer at 0.75000 0.50000"), kiosk_hid.snapshot()
    assert kiosk_hid.wait_for("key down 224"), kiosk_hid.snapshot()
    assert kiosk_hid.wait_for("key up 224"), kiosk_hid.snapshot()
    assert kiosk_hid.wait_for("orientation landscapeLeft"), kiosk_hid.snapshot()

    # Live dynamic resize of scenes.json updates web kiosk /frame.png and /health!
    atomic_write_json(
        kiosk_scenes,
        {
            "schema": "onix-ios-scenes-v1",
            "scenes": {
                "com.apple.mobilesafari": {"x": 100, "y": 50, "w": 240, "h": 200, "title": "Safari Wide"},
            },
        },
    )
    resized_ok = False
    for _ in range(60):
        with urllib.request.urlopen(f"{base_url}/health", timeout=2) as resp:
            h2 = json.loads(resp.read().decode("utf-8"))
        if (h2.get("output_width"), h2.get("output_height")) == (240, 200):
            resized_ok = True
            break
        time.sleep(0.05)
    assert resized_ok, f"web kiosk failed to resize from scenes.json: {h2}"
    with urllib.request.urlopen(f"{base_url}/frame.png", timeout=5) as resp:
        assert parse_and_validate_png(resp.read()) == (240, 200)
    print("[PASS] Test 4: onix-x86sim-web-kiosk pointer+hwkb+orientation+live scenes.json resize")
finally:
    kiosk.terminate()
    try:
        kiosk.wait(timeout=5)
    except subprocess.TimeoutExpired:
        kiosk.kill()
        kiosk.wait(timeout=5)
    kiosk_hid.close()
PYTEST

        echo "x86sim-native-pointer-bridge-check passed" > "$out"
      '';
}
