# SPDX-License-Identifier: Apache-2.0
# Pure-sandbox checks for x86Sim surface bridge crop/chrome-trim + inverse touch remapping
# and frameless Apache-2.0 web kiosk streamer (x86_64-linux).
{ pkgs, self, system, packages }:

let
  inherit (pkgs) lib;
in
lib.optionalAttrs (system == "x86_64-linux") {
  x86sim-bridge-crop-check =
    let
      bridge = packages.onix-x86sim-surface-bridge;
      webKiosk = packages.onix-x86sim-web-kiosk;
      client = packages.onix-ios-window;
    in
    pkgs.runCommand "onix-darwin-x86sim-bridge-crop-check"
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

        # 1. License firewall: both packages MUST be Apache-2.0 with ZERO Nix store
        #    references to x86sim or qemu-vphone anywhere in their closures.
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
print(f"license-firewall closure check passed for {bridge_out} and {kiosk_out}")
PYFW

        # 2. Functional end-to-end verification in pure sandbox
        tmp="$(mktemp -d)"
        trap 'rm -rf "$tmp"' EXIT

        python3 - "${bridge}/bin/onix-x86sim-surface-bridge" "${webKiosk}/bin/onix-x86sim-web-kiosk" "${client}/bin/onix-ios-window" "$tmp" <<"PYTEST"
import http.client
import json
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
        crc_exp = (zlib.crc32(cdata, zlib.crc32(ctype)) & 0xFFFFFFFF)
        assert crc_got == crc_exp, f"CRC mismatch on chunk {ctype!r}"
        pos += 12 + length
        if ctype == b"IHDR":
            ihdr = struct.unpack(">IIBBBBB", cdata)
        elif ctype == b"IDAT":
            idat_parts.append(cdata)
        elif ctype == b"IEND":
            seen_iend = True
            break
    assert ihdr is not None and seen_iend, "missing IHDR or IEND"
    w, h, bit_depth, color_type, comp, filt, interlace = ihdr
    assert (bit_depth, color_type, comp, filt, interlace) == (8, 2, 0, 0, 0), f"unexpected IHDR: {ihdr}"
    raw = zlib.decompress(b"".join(idat_parts))
    assert len(raw) == h * (1 + w * 3), f"bad decompressed scanline length {len(raw)} for {w}x{h}"
    return (w, h)


def run_bridge_headless(name: str, extra_args: list, src_w: int, src_h: int):
    sub = os.path.join(tmp, name)
    os.makedirs(sub, exist_ok=True)
    ring_path = os.path.join(sub, "simfb.ring")
    win_sock = os.path.join(sub, "win.sock")
    hid_sock = os.path.join(sub, "simhid.sock")
    summary_path = os.path.join(sub, "summary.json")

    hid = MockSimHid(hid_sock)
    bridge = subprocess.Popen(
        [
            bridge_bin,
            "--socket", win_sock,
            "--once",
            "--synthetic-sfbr", ring_path,
            "--hid-sock", hid_sock,
            "--width", str(src_w),
            "--height", str(src_h),
            "--fps", "120",
            "--max-frames", "30",
            "--title", f"Bridge {name}",
        ] + extra_args,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    for _ in range(100):
        if os.path.exists(win_sock):
            break
        time.sleep(0.02)
    assert os.path.exists(win_sock), f"{name}: bridge socket missing"

    client_res = subprocess.run(
        [
            client_bin,
            "--socket", win_sock,
            "--headless-verify", "5",
            "--summary-file", summary_path,
        ],
        capture_output=True,
        text=True,
        timeout=15,
    )
    assert client_res.returncode == 0, f"{name}: onix-ios-window failed: {client_res.stderr}"
    _out, err = bridge.communicate(timeout=15)
    assert bridge.returncode == 0, f"{name}: bridge failed ({bridge.returncode}): {err}"
    time.sleep(0.05)
    lines = hid.snapshot()
    hid.close()
    summary = json.load(open(summary_path, "r", encoding="utf-8"))
    return summary, lines


# Test A: Explicit --crop 20,40,120,80 on 200x200 synthetic SFBR
summary_a, hid_a = run_bridge_headless("crop-explicit", ["--crop", "20,40,120,80"], 200, 200)
assert summary_a["ok"] is True
assert summary_a["bgra_frames"] == 5
assert summary_a["meta_frames"] >= 2, f"expected ready+geometry META_JSON, got {summary_a}"
assert summary_a["last_width"] == 120, f"expected cropped width 120, got {summary_a}"
assert summary_a["last_height"] == 80, f"expected cropped height 80, got {summary_a}"
# (20 + 0.5*120)/200 = 0.40000, (40 + 0.5*80)/200 = 0.40000
assert "touch move 0.40000 0.40000" in hid_a, f"expected inverse-remapped touch move 0.40000 0.40000, got: {hid_a}"
print(f"[PASS] Test A (--crop 20,40,120,80): dims={summary_a['last_width']}x{summary_a['last_height']}, hid={hid_a}")


# Test B: Verify META_JSON ready/geometry/closed fields + scroll scaling via --stdio
stdio_dir = os.path.join(tmp, "stdio-meta")
os.makedirs(stdio_dir, exist_ok=True)
stdio_ring = os.path.join(stdio_dir, "simfb.ring")
stdio_hid_sock = os.path.join(stdio_dir, "simhid.sock")
stdio_hid = MockSimHid(stdio_hid_sock)
proc = subprocess.Popen(
    [
        bridge_bin,
        "--stdio",
        "--synthetic-sfbr", stdio_ring,
        "--hid-sock", stdio_hid_sock,
        "--width", "200",
        "--height", "200",
        "--crop", "20,40,120,80",
        "--fps", "120",
        "--max-frames", "2",
    ],
    stdin=subprocess.PIPE,
    stdout=subprocess.PIPE,
    stderr=subprocess.PIPE,
)
assert proc.stdin is not None and proc.stdout is not None
# Send scroll (dx=1.0, dy=-1.0) at (0.5, 0.5) -> origin (0.4, 0.4), scaled delta (0.08*0.6=0.048, -0.08*0.4=-0.032) -> (0.44800, 0.36800)
proc.stdin.write((json.dumps({"type": "scroll", "x": 0.5, "y": 0.5, "dx": 1.0, "dy": -1.0}) + "\n").encode())
proc.stdin.flush()

metas = []
frames = []
def read_exact(fp, n):
    buf = bytearray()
    while len(buf) < n:
        chunk = fp.read(n - len(buf))
        if not chunk:
            return None
        buf.extend(chunk)
    return bytes(buf)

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
            proc.stdin.write(b'{"type":"quit"}\n')
            proc.stdin.flush()

proc.stdin.close()
assert proc.wait(timeout=15) == 0
by_ev = {m["event"]: m for m in metas}
for ev_name in ("ready", "geometry", "closed"):
    assert ev_name in by_ev, f"missing {ev_name} META_JSON: {metas}"
    m = by_ev[ev_name]
    assert m["crop"] == {"x": 20, "y": 40, "w": 120, "h": 80}, f"bad crop in {ev_name}: {m}"
    assert m["trim_chrome"] is False
    assert m["source_width"] == 200 and m["source_height"] == 200
    assert m["output_width"] == 120 and m["output_height"] == 80
assert frames and frames[0] == (120, 80, 120 * 80 * 4)
assert stdio_hid.wait_for("touch down 0.40000 0.40000 none"), f"missing scroll down: {stdio_hid.snapshot()}"
assert stdio_hid.wait_for("touch move 0.44800 0.36800"), f"missing scaled scroll move: {stdio_hid.snapshot()}"
assert stdio_hid.wait_for("touch up 0.44800 0.36800"), f"missing scaled scroll up: {stdio_hid.snapshot()}"
stdio_hid.close()
print("[PASS] Test B (META_JSON ready/geometry/closed + scaled scroll)")


# Test C: Portrait iPhone --trim-chrome on 200x400 (aspect 2.0 >= 1.8 -> top=round(400*0.063)=25, bottom=round(400*0.035)=14 -> 200x361)
summary_c, hid_c = run_bridge_headless("trim-chrome", ["--trim-chrome"], 200, 400)
assert summary_c["ok"] is True
assert summary_c["last_width"] == 200, f"expected width 200, got {summary_c}"
assert summary_c["last_height"] == 361, f"expected trimmed height 361, got {summary_c}"
# full_x = (0 + 0.5*200)/200 = 0.50000, full_y = (25 + 0.5*361)/400 = 205.5/400 = 0.51375
assert "touch move 0.50000 0.51375" in hid_c, f"expected touch move 0.50000 0.51375, got: {hid_c}"
print(f"[PASS] Test C (--trim-chrome iPhone 200x400): dims={summary_c['last_width']}x{summary_c['last_height']}, hid={hid_c}")

# Test C2: Portrait iPad/tablet --trim-chrome on 200x300 (aspect 1.5 < 1.8 -> top=round(300*0.024)=7, bottom=round(300*0.022)=7 -> 200x286)
summary_c2, hid_c2 = run_bridge_headless("trim-chrome-tablet", ["--trim-chrome"], 200, 300)
assert summary_c2["ok"] is True
assert summary_c2["last_width"] == 200, f"expected width 200, got {summary_c2}"
assert summary_c2["last_height"] == 286, f"expected tablet trimmed height 286, got {summary_c2}"
# full_y = (7 + 0.5*286)/300 = 150/300 = 0.50000
assert "touch move 0.50000 0.50000" in hid_c2, f"expected touch move 0.50000 0.50000, got: {hid_c2}"
print(f"[PASS] Test C2 (--trim-chrome iPad 200x300): dims={summary_c2['last_width']}x{summary_c2['last_height']}, hid={hid_c2}")


# Test D: --trim-chrome with explicit --trim-top-pct 10 --trim-bottom-pct 5 (top=40, bottom=20 -> 200x340)
summary_d, hid_d = run_bridge_headless(
    "trim-chrome-pct",
    ["--trim-chrome", "--trim-top-pct", "10", "--trim-bottom-pct", "5"],
    200,
    400,
)
assert summary_d["ok"] is True
assert summary_d["last_width"] == 200
assert summary_d["last_height"] == 340
# full_y = (40 + 0.5*340)/400 = 210/400 = 0.52500
assert "touch move 0.50000 0.52500" in hid_d, f"expected touch move 0.50000 0.52500, got: {hid_d}"
print(f"[PASS] Test D (--trim-top-pct/bottom-pct): dims={summary_d['last_width']}x{summary_d['last_height']}, hid={hid_d}")


# Test E: onix-x86sim-web-kiosk end-to-end (/, /health, /frame.png, /stream, POST /input)
kiosk_dir = os.path.join(tmp, "web-kiosk")
os.makedirs(kiosk_dir, exist_ok=True)
kiosk_ring = os.path.join(kiosk_dir, "simfb.ring")
kiosk_hid_sock = os.path.join(kiosk_dir, "simhid.sock")
kiosk_hid = MockSimHid(kiosk_hid_sock)

# Pick a free ephemeral port on 127.0.0.1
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
        "--width", "200",
        "--height", "200",
        "--crop", "20,40,120,80",
        "--fps", "30",
        "--title", "Settings Kiosk",
        "--app-id", "com.apple.Preferences",
    ],
    stdout=subprocess.PIPE,
    stderr=subprocess.PIPE,
    text=True,
)

base_url = f"http://127.0.0.1:{port}"
try:
    # Wait for HTTP server readiness
    health = None
    for _ in range(100):
        try:
            with urllib.request.urlopen(f"{base_url}/health", timeout=2) as resp:
                assert resp.status == 200
                health = json.loads(resp.read().decode("utf-8"))
                break
        except Exception:
            time.sleep(0.05)
    assert health is not None, "web kiosk failed to start"

    # 1. GET /health
    assert health["ok"] is True
    assert health["title"] == "Settings Kiosk"
    assert health["app_id"] == "com.apple.Preferences"
    assert health["ring"] == kiosk_ring
    assert health["hid_sock"] == kiosk_hid_sock
    assert health["source_width"] == 200
    assert health["source_height"] == 200
    assert health["crop"] == {"x": 20, "y": 40, "w": 120, "h": 80}
    assert health["output_width"] == 120
    assert health["output_height"] == 80
    assert health["seq"] >= 1
    assert "frames_served" in health and "input_events" in health

    # 2. GET /
    with urllib.request.urlopen(f"{base_url}/", timeout=5) as resp:
        assert resp.status == 200
        ctype = resp.headers.get("Content-Type", "")
        assert "text/html" in ctype, f"unexpected Content-Type: {ctype}"
        page = resp.read().decode("utf-8")
        assert "Settings Kiosk" in page
        assert "com.apple.Preferences" in page
        assert "/stream" in page and "/input" in page

    # 3. GET /frame.png
    with urllib.request.urlopen(f"{base_url}/frame.png", timeout=5) as resp:
        assert resp.status == 200
        assert resp.headers.get("Content-Type", "").startswith("image/png")
        png_bytes = resp.read()
    pw, ph = parse_and_validate_png(png_bytes)
    assert (pw, ph) == (120, 80), f"expected 120x80 PNG, got {pw}x{ph}"

    # 4. GET /stream (read 2 multipart PNG frames)
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=5)
    conn.request("GET", "/stream")
    sresp = conn.getresponse()
    assert sresp.status == 200
    assert "multipart/x-mixed-replace" in sresp.getheader("Content-Type", "")
    stream_frames = 0
    while stream_frames < 2:
        line = sresp.fp.readline()
        assert line, "unexpected EOF on /stream"
        if line.strip() != b"--frame":
            continue
        clen = None
        while True:
            hline = sresp.fp.readline()
            if hline in (b"\r\n", b"\n", b""):
                break
            if hline.lower().startswith(b"content-length:"):
                clen = int(hline.split(b":", 1)[1].strip())
        assert clen is not None and clen > 0
        body = sresp.fp.read(clen)
        sw, sh = parse_and_validate_png(body)
        assert (sw, sh) == (120, 80)
        stream_frames += 1
    conn.close()

    # 5. POST /input (single object) -> exact inverse-remapped touch down 0.40000 0.40000 none
    req = urllib.request.Request(
        f"{base_url}/input",
        data=json.dumps({"type": "mouse_down", "button": 1, "x": 0.5, "y": 0.5}).encode("utf-8"),
        headers={"Content-Type": "application/json"},
        method="POST",
    )
    with urllib.request.urlopen(req, timeout=5) as resp:
        assert resp.status == 200
        ires = json.loads(resp.read().decode("utf-8"))
        assert ires == {"ok": True, "commands_sent": 1}, f"bad POST /input response: {ires}"
    assert kiosk_hid.wait_for("touch down 0.40000 0.40000 none"), (
        f"expected touch down 0.40000 0.40000 none, got: {kiosk_hid.snapshot()}"
    )

    # 6. POST /input (JSON array batch) -> mouse_move + mouse_up + text
    batch = [
        {"type": "mouse_move", "x": 1.0, "y": 0.0},
        {"type": "mouse_up", "button": 1, "x": 1.0, "y": 0.0},
        {"type": "text", "text": "a"},
    ]
    req2 = urllib.request.Request(
        f"{base_url}/input",
        data=json.dumps(batch).encode("utf-8"),
        headers={"Content-Type": "application/json"},
        method="POST",
    )
    with urllib.request.urlopen(req2, timeout=5) as resp:
        assert resp.status == 200
        ires2 = json.loads(resp.read().decode("utf-8"))
        # mouse_move(1) + mouse_up(1) + key down(1) + key up(1) = 4
        assert ires2 == {"ok": True, "commands_sent": 4}, f"bad batch POST /input response: {ires2}"
    # x=1.0 -> (20+120)/200 = 0.70000, y=0.0 -> (40+0)/200 = 0.20000
    assert kiosk_hid.wait_for("touch move 0.70000 0.20000"), f"missing remapped move: {kiosk_hid.snapshot()}"
    assert kiosk_hid.wait_for("touch up 0.70000 0.20000"), f"missing remapped up: {kiosk_hid.snapshot()}"
    assert kiosk_hid.wait_for("key down 4"), f"missing key down a: {kiosk_hid.snapshot()}"
    assert kiosk_hid.wait_for("key up 4"), f"missing key up a: {kiosk_hid.snapshot()}"

    # 7. GET /health counters updated
    with urllib.request.urlopen(f"{base_url}/health", timeout=5) as resp:
        health2 = json.loads(resp.read().decode("utf-8"))
    assert health2["frames_served"] >= 3, f"expected frames_served >= 3, got {health2}"
    assert health2["input_events"] == 4, f"expected input_events == 4, got {health2}"
    print(f"[PASS] Test E (web kiosk): png={pw}x{ph}, stream_frames={stream_frames}, hid={kiosk_hid.snapshot()}")
finally:
    kiosk.terminate()
    try:
        kiosk.wait(timeout=5)
    except subprocess.TimeoutExpired:
        kiosk.kill()
        kiosk.wait(timeout=5)
    kiosk_hid.close()
PYTEST

        echo "x86sim-bridge-crop-check passed" > "$out"
      '';
}
