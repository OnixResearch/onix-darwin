# SPDX-License-Identifier: Apache-2.0
# Pure-sandbox checks for x86Sim power actions, screenshot/palette hooks,
# zero-CPU cached PNG streaming, downloadable screenshots, and the Mission Control
# Ctrl+Shift+P Command Palette HUD in onix-x86sim-surface-bridge and onix-x86sim-web-kiosk.
{ pkgs, self, system, packages }:

let
  inherit (pkgs) lib;
in
lib.optionalAttrs (system == "x86_64-linux") {
  x86sim-power-hud-check =
    let
      bridge = packages.onix-x86sim-surface-bridge;
      webKiosk = packages.onix-x86sim-web-kiosk;
    in
    pkgs.runCommand "onix-darwin-x86sim-power-hud-check"
      {
        nativeBuildInputs = [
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
          "${pkgs.python3}/bin/python3" \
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
import urllib.error
import urllib.request
import zlib

bridge_bin, kiosk_bin, python_bin, tmp = sys.argv[1:5]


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


def wait_file_lines(path: str, min_lines: int, timeout: float = 5.0):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if os.path.isfile(path):
            with open(path, "r", encoding="utf-8") as fp:
                lines = [l.rstrip("\n") for l in fp if l.rstrip("\n")]
            if len(lines) >= min_lines:
                return lines
        time.sleep(0.02)
    raise AssertionError(f"timed out waiting for {min_lines} lines in {path}")


# =====================================================================
# Test 1: Rust bridge & kiosk CLI flags (--on-screenshot-cmd / --on-palette-cmd)
# (Shared bgra_to_png unit test runs in Rust cargo test and end-to-end below.)
# =====================================================================
def _make_png(w: int, h: int) -> bytes:
    def _chunk(tag: bytes, data: bytes) -> bytes:
        return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag + data) & 0xFFFFFFFF)
    ihdr = struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0)
    raw = b"".join(b"\x00" + (b"\x10\x20\x30" * w) for _ in range(h))
    return b"\x89PNG\r\n\x1a\n" + _chunk(b"IHDR", ihdr) + _chunk(b"IDAT", zlib.compress(raw)) + _chunk(b"IEND", b"")

png_direct = _make_png(16, 12)
assert parse_and_validate_png(png_direct) == (16, 12)
hp = subprocess.run([bridge_bin, "--help"], capture_output=True, text=True, check=True)
assert "--on-screenshot-cmd" in hp.stdout and "--on-palette-cmd" in hp.stdout
print("[PASS] Test 1: Rust surface-bridge screenshot & palette CLI flags verified")


# =====================================================================
# Test 2: Bridge {"type":"action", ...} events + --on-screenshot-cmd
#         + --on-palette-cmd (including shell-injection safety)
# =====================================================================
bridge_dir = os.path.join(tmp, "bridge-actions")
os.makedirs(bridge_dir, exist_ok=True)
bridge_ring = os.path.join(bridge_dir, "simfb.ring")
bridge_hid_sock = os.path.join(bridge_dir, "simhid.sock")
shot_log = os.path.join(bridge_dir, "shots.log")
palette_log = os.path.join(bridge_dir, "palette.log")

shot_hook = os.path.join(bridge_dir, "shot_hook.py")
with open(shot_hook, "w", encoding="utf-8") as fp:
    fp.write(
        "import sys\n"
        "log_path, img_path = sys.argv[1], sys.argv[2]\n"
        "with open(log_path, 'a', encoding='utf-8') as f:\n"
        "    f.write(img_path + '\\n')\n"
    )

palette_hook = os.path.join(bridge_dir, "palette_hook.py")
with open(palette_hook, "w", encoding="utf-8") as fp:
    fp.write(
        "import sys\n"
        "with open(sys.argv[1], 'a', encoding='utf-8') as f:\n"
        "    f.write('palette-opened\\n')\n"
    )

explicit_shot = os.path.join(bridge_dir, "shot with spaces; touch pwned.png")
with open(explicit_shot, "wb") as fp:
    fp.write(png_direct)

hid = MockSimHid(bridge_hid_sock)
proc = subprocess.Popen(
    [
        bridge_bin,
        "--stdio",
        "--synthetic-sfbr", bridge_ring,
        "--hid-sock", bridge_hid_sock,
        "--width", "200",
        "--height", "160",
        "--crop", "10,20,100,80",
        "--rotate", "90",
        "--fps", "120",
        "--max-frames", "4",
        "--on-screenshot-cmd", f"{python_bin} {shot_hook} {shot_log}",
        "--on-palette-cmd", f"{python_bin} {palette_hook} {palette_log}",
    ],
    stdin=subprocess.PIPE,
    stdout=subprocess.PIPE,
    stderr=subprocess.PIPE,
)
assert proc.stdin is not None and proc.stdout is not None

action_events = [
    {"type": "action", "action": "biometric_match"},
    {"type": "action", "action": "biometric_nomatch"},
    {"type": "action", "action": "appswitcher"},
    {"type": "action", "action": "home"},
    {"type": "action", "action": "lock"},
    {"type": "action", "action": "shake"},
    {"type": "action", "action": "screenshot"},
    {"type": "action", "action": "screenshot", "path": explicit_shot},
    {"type": "action", "action": "palette"},
]
for ev in action_events:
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
            time.sleep(0.1)
            proc.stdin.write(b'{"type":"quit"}\n')
            proc.stdin.flush()

proc.stdin.close()
err = proc.stderr.read().decode("utf-8", errors="replace") if proc.stderr else ""
assert proc.wait(timeout=15) == 0, f"bridge action test failed: {err}"
time.sleep(0.05)

lines = hid.snapshot()
hid.close()

expected_hid = [
    "biometric match face",
    "biometric nomatch face",
    "appswitcher",
    "button home down",
    "button home up",
    "button lock down",
    "button lock up",
    "shake",
]
assert lines == expected_hid, f"unexpected simhid lines:\n  got:  {lines}\n  want: {expected_hid}"

shot_paths = wait_file_lines(shot_log, 2)
assert explicit_shot in shot_paths, f"explicit screenshot path missing from {shot_paths!r}"
generated_candidates = [p for p in shot_paths if p != explicit_shot]
assert len(generated_candidates) == 1, f"expected 1 generated screenshot, got {shot_paths!r}"
generated_png_path = generated_candidates[0]
assert os.path.isfile(generated_png_path), f"generated screenshot missing: {generated_png_path}"
with open(generated_png_path, "rb") as fp:
    gen_dims = parse_and_validate_png(fp.read())
# Crop 100x80 rotated 90 deg -> 80x100 PNG
assert gen_dims == (80, 100), f"expected cropped+rotated 80x100 screenshot PNG, got {gen_dims}"
os.unlink(generated_png_path)
assert not os.path.exists("pwned.png") and not os.path.exists(os.path.join(bridge_dir, "pwned.png")), (
    "SHELL INJECTION VULNERABILITY in --on-screenshot-cmd!"
)

palette_lines = wait_file_lines(palette_log, 1)
assert palette_lines == ["palette-opened"], f"unexpected palette hook output: {palette_lines}"

closed_meta = [m for m in metas if m.get("event") == "closed"]
assert closed_meta and closed_meta[-1]["action_events_handled"] == 9
assert closed_meta[-1]["screenshot_events_handled"] == 2
assert closed_meta[-1]["palette_events_handled"] == 1
print("[PASS] Test 2: bridge action events, cropped+rotated screenshot PNG hook, and palette hook verified")


# =====================================================================
# Test 3: onix-x86sim-web-kiosk POST /action, GET /frame.png?download=1,
#         zero-CPU cached PNG encoding on frozen synthetic ring,
#         and Mission Control Ctrl+Shift+P Command Palette HUD
# =====================================================================
kiosk_dir = os.path.join(tmp, "kiosk-power-hud")
os.makedirs(kiosk_dir, exist_ok=True)
frozen_ring = os.path.join(kiosk_dir, "frozen-simfb.ring")
kiosk_hid_sock = os.path.join(kiosk_dir, "simhid.sock")

# Create a frozen synthetic SFBR ring with exactly 1 frame (no auto-ticking writer!)
writer = bridge_mod.SyntheticSfbrWriter(frozen_ring, 240, 180, slots=3)
writer.publish_next()
kiosk_hid = MockSimHid(kiosk_hid_sock)

with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as probe:
    probe.bind(("127.0.0.1", 0))
    port = probe.getsockname()[1]

kiosk = subprocess.Popen(
    [
        kiosk_bin,
        "--host", "127.0.0.1",
        "--port", str(port),
        "--ring", frozen_ring,
        "--hid-sock", kiosk_hid_sock,
        "--crop", "20,10,160,120",
        "--fps", "30",
        "--title", "Power HUD App",
        "--app-id", "com.example.PowerHud",
    ],
    stdout=subprocess.PIPE,
    stderr=subprocess.PIPE,
    text=True,
)
base_url = f"http://127.0.0.1:{port}"

try:
    # Wait for kiosk readiness
    h0 = None
    for _ in range(100):
        try:
            with urllib.request.urlopen(f"{base_url}/health", timeout=2) as resp:
                assert resp.status == 200
                h0 = json.loads(resp.read().decode("utf-8"))
                break
        except Exception:
            time.sleep(0.05)
    assert h0 is not None, "web kiosk failed to start"
    assert h0["seq"] == 1
    assert h0["output_width"] == 160 and h0["output_height"] == 120
    # Zero-CPU lazy encoding: no PNG encodes yet before any /frame.png or /stream client
    assert h0["png_encodes"] == 0, f"expected 0 initial png_encodes, got {h0}"
    assert h0["png_cache_hits"] == 0, f"expected 0 initial png_cache_hits, got {h0}"

    # 3a. GET / contains Mission Control Command Palette HUD
    with urllib.request.urlopen(f"{base_url}/", timeout=5) as resp:
        assert resp.status == 200
        page = resp.read().decode("utf-8")
    for needle in (
        "Mission Control",
        "Ctrl+Shift+P",
        "/action",
        "/frame.png?download=1",
        "biometric_match",
        "biometric_nomatch",
        "appswitcher",
        "shake",
        "Ctrl+Shift+B",
        "Ctrl+Shift+H",
        "Ctrl+Shift+S",
        "hud-paste-input",
        "png_cache_hits",
        "btn-palette",
    ):
        assert needle in page, f"kiosk HTML missing {needle!r}"

    # 3b. POST /action -> exact simhid.sock lines
    for act, exp_cmds in (
        ("biometric_match", 1),
        ("appswitcher", 1),
        ("shake", 1),
        ("biometric_nomatch", 1),
        ("home", 2),
        ("lock", 2),
    ):
        req = urllib.request.Request(
            f"{base_url}/action",
            data=json.dumps({"action": act}).encode("utf-8"),
            headers={"Content-Type": "application/json"},
            method="POST",
        )
        with urllib.request.urlopen(req, timeout=5) as resp:
            assert resp.status == 200
            ares = json.loads(resp.read().decode("utf-8"))
            assert ares == {"ok": True, "action": act, "commands_sent": exp_cmds}, f"bad /action resp: {ares}"

    assert kiosk_hid.wait_for("button lock up"), f"missing simhid lines: {kiosk_hid.snapshot()}"
    got_hid = kiosk_hid.snapshot()
    want_hid = [
        "biometric match face",
        "appswitcher",
        "shake",
        "biometric nomatch face",
        "button home down",
        "button home up",
        "button lock down",
        "button lock up",
    ]
    assert got_hid == want_hid, f"kiosk POST /action simhid mismatch:\n  got:  {got_hid}\n  want: {want_hid}"

    # Invalid action returns HTTP 400
    bad_req = urllib.request.Request(
        f"{base_url}/action",
        data=json.dumps({"action": "self_destruct"}).encode("utf-8"),
        headers={"Content-Type": "application/json"},
        method="POST",
    )
    try:
        urllib.request.urlopen(bad_req, timeout=5)
        raise AssertionError("expected HTTP 400 for unsupported /action")
    except urllib.error.HTTPError as exc:
        assert exc.code == 400

    # 3c. GET /frame.png?download=1 -> Content-Disposition: attachment + valid PNG
    with urllib.request.urlopen(f"{base_url}/frame.png?download=1", timeout=5) as resp:
        assert resp.status == 200
        assert resp.headers.get("Content-Type", "").startswith("image/png")
        cdisp = resp.headers.get("Content-Disposition", "")
        assert cdisp.startswith("attachment;"), f"expected Content-Disposition attachment, got {cdisp!r}"
        assert 'filename="com.example.PowerHud-screenshot.png"' in cdisp, f"unexpected filename in {cdisp!r}"
        png1 = resp.read()
    assert parse_and_validate_png(png1) == (160, 120)

    # 3d. Repeated GET /frame.png on frozen synthetic ring increments png_cache_hits
    #     while png_encodes stays constant!
    with urllib.request.urlopen(f"{base_url}/health", timeout=5) as resp:
        h1 = json.loads(resp.read().decode("utf-8"))
    assert h1["png_encodes"] == 1, f"expected png_encodes == 1 after first frame, got {h1}"
    assert h1["png_cache_hits"] == 0, f"expected png_cache_hits == 0 after first frame, got {h1}"

    for _ in range(4):
        with urllib.request.urlopen(f"{base_url}/frame.png", timeout=5) as resp:
            assert resp.status == 200
            assert resp.headers.get("Content-Disposition") is None
            png_cached = resp.read()
            assert png_cached == png1, "cached PNG bytes diverged on frozen ring"

    with urllib.request.urlopen(f"{base_url}/health", timeout=5) as resp:
        h2 = json.loads(resp.read().decode("utf-8"))
    assert h2["png_encodes"] == 1, f"expected png_encodes constant at 1, got {h2}"
    assert h2["png_cache_hits"] == 4, f"expected png_cache_hits == 4, got {h2}"

    # Rotate 90 deg -> new cache key encodes once, second fetch hits cache; rotate back -> cache hit!
    rot90_req = urllib.request.Request(
        f"{base_url}/rotate",
        data=json.dumps({"rotate": 90}).encode("utf-8"),
        headers={"Content-Type": "application/json"},
        method="POST",
    )
    with urllib.request.urlopen(rot90_req, timeout=5) as resp:
        assert resp.status == 200
    with urllib.request.urlopen(f"{base_url}/frame.png", timeout=5) as resp:
        assert parse_and_validate_png(resp.read()) == (120, 160)
    with urllib.request.urlopen(f"{base_url}/frame.png", timeout=5) as resp:
        assert parse_and_validate_png(resp.read()) == (120, 160)
    with urllib.request.urlopen(f"{base_url}/health", timeout=5) as resp:
        h3 = json.loads(resp.read().decode("utf-8"))
    assert h3["png_encodes"] == 2 and h3["png_cache_hits"] == 5, f"unexpected post-rotate cache telemetry: {h3}"

    rot0_req = urllib.request.Request(
        f"{base_url}/rotate",
        data=json.dumps({"rotate": 0}).encode("utf-8"),
        headers={"Content-Type": "application/json"},
        method="POST",
    )
    with urllib.request.urlopen(rot0_req, timeout=5) as resp:
        assert resp.status == 200
    with urllib.request.urlopen(f"{base_url}/frame.png", timeout=5) as resp:
        assert parse_and_validate_png(resp.read()) == (160, 120)
    with urllib.request.urlopen(f"{base_url}/health", timeout=5) as resp:
        h4 = json.loads(resp.read().decode("utf-8"))
    assert h4["png_encodes"] == 2 and h4["png_cache_hits"] == 6, f"expected cache hit returning to 0 deg: {h4}"

    # Publish seq=2 on ring -> cache invalidates stale seq, encodes seq=2 once, then hits cache
    writer.publish_next()
    for _ in range(100):
        with urllib.request.urlopen(f"{base_url}/health", timeout=2) as resp:
            h_seq2 = json.loads(resp.read().decode("utf-8"))
            if h_seq2["seq"] == 2:
                break
        time.sleep(0.02)
    assert h_seq2["seq"] == 2
    with urllib.request.urlopen(f"{base_url}/frame.png", timeout=5) as resp:
        png_seq2 = resp.read()
        assert parse_and_validate_png(png_seq2) == (160, 120)
    with urllib.request.urlopen(f"{base_url}/frame.png", timeout=5) as resp:
        assert resp.read() == png_seq2
    with urllib.request.urlopen(f"{base_url}/health", timeout=5) as resp:
        h5 = json.loads(resp.read().decode("utf-8"))
    assert h5["png_encodes"] == 3 and h5["png_cache_hits"] == 7, f"unexpected seq=2 cache telemetry: {h5}"

    print(
        f"[PASS] Test 3: web kiosk POST /action, /frame.png?download=1, zero-CPU PNG cache "
        f"(encodes={h5['png_encodes']}, hits={h5['png_cache_hits']}), and Mission Control HUD verified"
    )
finally:
    kiosk.terminate()
    try:
        kiosk.wait(timeout=5)
    except subprocess.TimeoutExpired:
        kiosk.kill()
        kiosk.wait(timeout=5)
    kiosk_hid.close()
    writer.close()
PYTEST

        echo "x86sim-power-hud-check passed" > "$out"
      '';
}
