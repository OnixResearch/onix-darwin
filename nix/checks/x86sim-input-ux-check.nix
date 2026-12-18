# SPDX-License-Identifier: Apache-2.0
# Pure-sandbox checks for x86Sim surface bridge & web kiosk Tier 1 & Tier 2 input/display UX:
#   - Display rotation (--rotate 0|90|180|270, --landscape) + inverse-rotated touch coordinates
#   - Linux Ctrl -> iOS Cmd mapping (--ctrl-as-cmd default ON vs --no-ctrl-as-cmd)
#   - Idle GPU throttling via visibility events (pauses/resumes SFBR want_ns stamping)
#   - Smooth multi-step scroll & two-finger pinch-to-zoom (touch2)
#   - Safe Wayland/web file-drop hook (--on-drop-cmd) with spaces & metacharacters
#   - Web kiosk --landscape, live POST /rotate, and POST /upload + --on-drop-cmd
#   - Apache-2.0 license firewall (zero store refs to x86sim/qemu-vphone)
{ pkgs, self, system, packages }:

let
  inherit (pkgs) lib;
in
lib.optionalAttrs (system == "x86_64-linux") {
  x86sim-input-ux-check =
    let
      bridge = packages.onix-x86sim-surface-bridge;
      webKiosk = packages.onix-x86sim-web-kiosk;
      client = packages.onix-ios-window;
    in
    pkgs.runCommand "onix-darwin-x86sim-input-ux-check"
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

        # 1. License firewall: both packages MUST remain Apache-2.0 with ZERO Nix store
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
print(f"[PASS] License firewall verified for {bridge_out} and {kiosk_out}")
PYFW

        # 2. Functional & mathematical end-to-end tests in pure sandbox
        tmp="$(mktemp -d)"
        trap 'rm -rf "$tmp"' EXIT

        python3 - \
          "${bridge}/bin/onix-x86sim-surface-bridge" \
          "${webKiosk}/bin/onix-x86sim-web-kiosk" \
          "${client}/bin/onix-ios-window" \
          "$tmp" <<"PYTEST"
import json
import os
import socket
import struct
import subprocess
import sys
import threading
import time
import urllib.error
import urllib.parse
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

    def wait_for_pred(self, pred, timeout: float = 3.0) -> bool:
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            with self._lock:
                if pred(list(self.lines)):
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


def read_exact(fp, n):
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
    assert (bit_depth, color_type, comp, filt, interlace) == (8, 2, 0, 0, 0)
    raw = zlib.decompress(b"".join(idat_parts))
    assert len(raw) == h * (1 + w * 3)
    return (w, h)


# =====================================================================
# Test 1: Binary CLI sanity (--help) on Rust bridge & kiosk
# (rotate_bgra pixel-exact 0/90/180/270 & 4x90 identity is verified in
#  Rust cargo test during package build and end-to-end below in Test 2.)
# =====================================================================
for label, exe in (("bridge", bridge_bin), ("kiosk", kiosk_bin)):
    hp = subprocess.run([exe, "--help"], capture_output=True, text=True, check=True)
    assert "--rotate" in hp.stdout and "--landscape" in hp.stdout, f"{label} --help missing rotation flags"
print("[PASS] Test 1: Rust bridge & kiosk CLI rotation flags verified")


# =====================================================================
# Test 2: --rotate 0|90|180|270 & --landscape on 200x300 SFBR + exact
#         inverse-rotated touch coordinates on mock simhid.sock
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
            "--max-frames", "2",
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
                # Wait briefly so stdin events finish before quit
                time.sleep(0.05)
                proc.stdin.write(b'{"type":"quit"}\n')
                proc.stdin.flush()

    proc.stdin.close()
    err = proc.stderr.read().decode("utf-8", errors="replace") if proc.stderr else ""
    assert proc.wait(timeout=15) == 0, f"{name} failed: {err}"
    time.sleep(0.05)
    lines = hid.snapshot()
    hid.close()
    return metas, frames, lines


# Test all 4 rotation angles with asymmetric touch point (0.2, 0.3) on 200x300
angle_cases = [
    (0,   200, 300, "touch down 0.20000 0.30000 none"),
    (90,  300, 200, "touch down 0.30000 0.80000 none"),
    (180, 200, 300, "touch down 0.80000 0.70000 none"),
    (270, 300, 200, "touch down 0.70000 0.20000 none"),
]
for deg, exp_w, exp_h, exp_cmd in angle_cases:
    metas, frames, lines = run_stdio_events(
        f"rot-{deg}",
        ["--rotate", str(deg)],
        200,
        300,
        [{"type": "mouse_down", "button": 1, "x": 0.2, "y": 0.3}],
    )
    by_ev = {m["event"]: m for m in metas}
    for ev_name in ("ready", "geometry", "closed"):
        assert ev_name in by_ev, f"rot-{deg}: missing {ev_name}: {metas}"
        assert by_ev[ev_name]["rotate"] == deg, f"rot-{deg}: bad rotate in {ev_name}: {by_ev[ev_name]}"
        assert by_ev[ev_name]["output_width"] == exp_w
        assert by_ev[ev_name]["output_height"] == exp_h
    assert frames and frames[0] == (exp_w, exp_h, exp_w * exp_h * 4), f"rot-{deg}: bad frame {frames}"
    assert exp_cmd in lines, f"rot-{deg}: expected {exp_cmd!r}, got {lines}"

# Test combined --crop 20,40,100,200 + --rotate 90 on 200x300
# Window (0.25, 0.60) -> inv_rot90 -> cropped (0.60, 0.75)
# -> inv_crop: full_x = (20 + 0.60*100)/200 = 0.40000, full_y = (40 + 0.75*200)/300 = 190/300 = 0.63333
metas_cr, frames_cr, lines_cr = run_stdio_events(
    "crop-rot90",
    ["--crop", "20,40,100,200", "--rotate", "90"],
    200,
    300,
    [{"type": "mouse_down", "button": 1, "x": 0.25, "y": 0.60}],
)
assert frames_cr and frames_cr[0] == (200, 100, 200 * 100 * 4), f"crop-rot90: bad frame {frames_cr}"
assert "touch down 0.40000 0.63333 none" in lines_cr, f"crop-rot90: got {lines_cr}"

# Test --landscape on portrait 200x300 -> auto 90 deg -> 300x200
metas_ls, frames_ls, lines_ls = run_stdio_events(
    "landscape-portrait",
    ["--landscape"],
    200,
    300,
    [{"type": "mouse_down", "button": 1, "x": 0.2, "y": 0.3}],
)
assert frames_ls and frames_ls[0] == (300, 200, 300 * 200 * 4)
assert {m["event"]: m for m in metas_ls}["geometry"]["rotate"] == 90
assert "touch down 0.30000 0.80000 none" in lines_ls

# Test --landscape + --trim-chrome on 200x300 (tablet trim -> 200x286 -> rotated 286x200)
metas_lt, frames_lt, _ = run_stdio_events(
    "landscape-trim",
    ["--landscape", "--trim-chrome"],
    200,
    300,
    [],
)
assert frames_lt and frames_lt[0] == (286, 200, 286 * 200 * 4), f"landscape-trim: {frames_lt}"
assert {m["event"]: m for m in metas_lt}["geometry"]["rotate"] == 90

# Test --landscape on already-landscape 300x200 -> stays 0 deg (300x200)
metas_ls2, frames_ls2, _ = run_stdio_events("landscape-noop", ["--landscape"], 300, 200, [])
assert frames_ls2 and frames_ls2[0] == (300, 200, 300 * 200 * 4)
assert {m["event"]: m for m in metas_ls2}["geometry"]["rotate"] == 0

# Test explicit --rotate 180 overrides --landscape
metas_ov, frames_ov, _ = run_stdio_events("landscape-override", ["--landscape", "--rotate", "180"], 200, 300, [])
assert frames_ov and frames_ov[0] == (200, 300, 200 * 300 * 4)
assert {m["event"]: m for m in metas_ov}["geometry"]["rotate"] == 180
print("[PASS] Test 2: --rotate 0/90/180/270, --landscape, --crop+--rotate, and inverse touch coords")


# =====================================================================
# Test 3: --ctrl-as-cmd (default ON) vs --no-ctrl-as-cmd
# =====================================================================
ctrl_events = [
    {"type": "key_down", "keycode": 0x3B},
    {"type": "key_up",   "keycode": 0x3B},
    {"type": "key_down", "keycode": 0x3E},
    {"type": "key_up",   "keycode": 0x3E},
]
_, _, lines_cmd = run_stdio_events("ctrl-default", [], 160, 120, ctrl_events)
assert "key down 227" in lines_cmd and "key up 227" in lines_cmd, f"expected LeftCmd 227: {lines_cmd}"
assert "key down 231" in lines_cmd and "key up 231" in lines_cmd, f"expected RightCmd 231: {lines_cmd}"
assert "key down 224" not in lines_cmd

_, _, lines_nocmd = run_stdio_events("ctrl-disabled", ["--no-ctrl-as-cmd"], 160, 120, ctrl_events)
assert "key down 224" in lines_nocmd and "key up 224" in lines_nocmd, f"expected LeftCtrl 224: {lines_nocmd}"
assert "key down 228" in lines_nocmd and "key up 228" in lines_nocmd, f"expected RightCtrl 228: {lines_nocmd}"
assert "key down 227" not in lines_nocmd
print("[PASS] Test 3: --ctrl-as-cmd (227/231) vs --no-ctrl-as-cmd (224/228)")


# =====================================================================
# Test 4: visibility: false pauses want_ns stamping, visibility: true resumes
# =====================================================================
vis_dir = os.path.join(tmp, "visibility")
os.makedirs(vis_dir, exist_ok=True)
vis_ring = os.path.join(vis_dir, "simfb.ring")
vis_proc = subprocess.Popen(
    [
        bridge_bin,
        "--stdio",
        "--synthetic-sfbr", vis_ring,
        "--width", "120",
        "--height", "120",
        "--fps", "60",
    ],
    stdin=subprocess.PIPE,
    stdout=subprocess.PIPE,
    stderr=subprocess.PIPE,
)
assert vis_proc.stdin is not None and vis_proc.stdout is not None

def read_want_ns(path: str) -> int:
    with open(path, "rb") as rf:
        rf.seek(48)
        return struct.unpack("<Q", rf.read(8))[0]

def write_want_ns(path: str, val: int) -> None:
    fd = os.open(path, os.O_WRONLY)
    try:
        os.pwrite(fd, struct.pack("<Q", val), 48)
    finally:
        os.close(fd)

# Drain frames in background so stdout pipe never blocks
first_frame_ev = threading.Event()
def drain_stdout():
    while True:
        hdr = read_exact(vis_proc.stdout, 20)
        if hdr is None:
            break
        _, _, mtype, _, _, plen = struct.unpack("<4sHHIII", hdr)
        if read_exact(vis_proc.stdout, plen) is None:
            break
        if mtype == 1:
            first_frame_ev.set()

t_drain = threading.Thread(target=drain_stdout, daemon=True)
t_drain.start()
assert first_frame_ev.wait(5.0), "visibility test: never received first frame"
assert read_want_ns(vis_ring) > 0, "visibility test: initial want_ns not stamped"

# Hide window -> pause want_ns stamping
vis_proc.stdin.write(b'{"type":"visibility","visible":false}\n')
vis_proc.stdin.flush()
time.sleep(0.08)  # allow input_reader to process visibility=false and main loop to park
write_want_ns(vis_ring, 0)
time.sleep(0.45)  # longer than SFBR_WANT_RENEW_SEC (0.25s)
assert read_want_ns(vis_ring) == 0, (
    f"visibility=false failed to pause want_ns stamping (got {read_want_ns(vis_ring)})"
)

# Show window -> immediately resume want_ns stamping
vis_proc.stdin.write(b'{"type":"visibility","visible":true}\n')
vis_proc.stdin.flush()
resumed = False
for _ in range(50):
    if read_want_ns(vis_ring) > 0:
        resumed = True
        break
    time.sleep(0.02)
assert resumed, "visibility=true failed to resume want_ns stamping"

vis_proc.stdin.write(b'{"type":"quit"}\n')
vis_proc.stdin.flush()
vis_proc.stdin.close()
assert vis_proc.wait(timeout=10) == 0
t_drain.join(timeout=2.0)
print("[PASS] Test 4: visibility=false pauses SFBR want_ns, visibility=true resumes immediately")


# =====================================================================
# Test 5: Smooth multi-step scroll (>= 4 touch move steps along rotated/cropped path)
#         + two-finger pinch (touch2)
# =====================================================================
# Crop (20,40,100,200) on 200x300, rotate 90 -> output 200x100.
# Scroll at (0.5, 0.5) with dx=0.0, dy=1.0:
#   start: (0.5, 0.5) -> inv_rot90 (0.5, 0.5) -> full (70/200=0.35000, 140/300=0.46667)
#   end:   (0.5, 0.58) -> inv_rot90 (0.58, 0.5) -> full (78/200=0.39000, 140/300=0.46667)
_, _, scroll_lines = run_stdio_events(
    "scroll-pinch",
    ["--crop", "20,40,100,200", "--rotate", "90"],
    200,
    300,
    [
        {"type": "scroll", "x": 0.5, "y": 0.5, "dx": 0.0, "dy": 1.0},
        {"type": "pinch", "x": 0.5, "y": 0.5, "scale": 1.5},
        {"type": "pinch", "x": 0.5, "y": 0.5, "scale": 0.0},  # edge case must not crash
    ],
)
assert "touch down 0.35000 0.46667 none" in scroll_lines, f"missing scroll down: {scroll_lines}"
move_lines = [l for l in scroll_lines if l.startswith("touch move ")]
assert len(move_lines) >= 4, f"expected >= 4 interpolated touch move steps, got {move_lines}"
assert "touch move 0.39000 0.46667" in move_lines, f"missing rotated/cropped scroll endpoint: {move_lines}"
assert "touch up 0.39000 0.46667" in scroll_lines, f"missing scroll up: {scroll_lines}"
# Verify monotonic x progression along rotated trajectory
xs = [float(l.split()[2]) for l in move_lines]
assert xs == sorted(xs) and xs[0] > 0.35 and abs(xs[-1] - 0.39) < 1e-4, f"non-monotonic scroll moves: {xs}"
touch2_moves = [l for l in scroll_lines if l.startswith("touch2 move ")]
assert any(l.startswith("touch2 down ") for l in scroll_lines), f"missing touch2 down: {scroll_lines}"
assert len(touch2_moves) >= 4, f"expected >= 4 touch2 move steps for pinch: {scroll_lines}"
assert any(l.startswith("touch2 up ") for l in scroll_lines), f"missing touch2 up: {scroll_lines}"
print(f"[PASS] Test 5: smooth scroll ({len(move_lines)} move steps) & pinch ({len(touch2_moves)} touch2 moves)")


# =====================================================================
# Test 6: drop_file triggers --on-drop-cmd safely (spaces & shell metacharacters)
# =====================================================================
drop_dir = os.path.join(tmp, "drop-test")
os.makedirs(drop_dir, exist_ok=True)
hook_script = os.path.join(drop_dir, "drop_hook.py")
hook_out = os.path.join(drop_dir, "hook_out.json")
pwn_marker = os.path.join(drop_dir, "pwned")
with open(hook_script, "w", encoding="utf-8") as hf:
    hf.write(
        "import json, os, sys\n"
        f"tmp_out = {hook_out!r} + '.tmp'\n"
        "with open(tmp_out, 'w', encoding='utf-8') as f:\n"
        "    json.dump(sys.argv[1:], f)\n"
        f"os.replace(tmp_out, {hook_out!r})\n"
    )

tricky_file = os.path.join(drop_dir, "my photo (1); touch pwned.png")
with open(tricky_file, "wb") as tf:
    tf.write(b"png-bytes")

run_stdio_events(
    "drop-cmd",
    ["--on-drop-cmd", f"{sys.executable} {hook_script} --tag wayland-drop"],
    160,
    120,
    [{"type": "drop_file", "path": tricky_file}],
)
for _ in range(100):
    if os.path.exists(hook_out):
        break
    time.sleep(0.02)
assert os.path.exists(hook_out), "--on-drop-cmd hook never ran on drop_file"
hook_argv = json.load(open(hook_out, "r", encoding="utf-8"))
assert hook_argv == ["--tag", "wayland-drop", tricky_file], f"unexpected hook argv: {hook_argv}"
assert not os.path.exists(pwn_marker) and not os.path.exists("pwned.png"), "SHELL INJECTION OCCURRED via drop_file path!"
print(f"[PASS] Test 6: drop_file safely invoked --on-drop-cmd with argv={hook_argv}")


# =====================================================================
# Test 7: onix-x86sim-web-kiosk --landscape, POST /rotate, Ctrl->Cmd,
#         and POST /upload + --on-drop-cmd end-to-end
# =====================================================================
kiosk_dir = os.path.join(tmp, "web-kiosk-ux")
upload_dir = os.path.join(kiosk_dir, "uploads")
os.makedirs(upload_dir, exist_ok=True)
kiosk_ring = os.path.join(kiosk_dir, "simfb.ring")
kiosk_hid_sock = os.path.join(kiosk_dir, "simhid.sock")
kiosk_hid = MockSimHid(kiosk_hid_sock)
kiosk_hook_out = os.path.join(kiosk_dir, "kiosk_drop.json")
kiosk_hook_script = os.path.join(kiosk_dir, "kiosk_hook.py")
with open(kiosk_hook_script, "w", encoding="utf-8") as hf:
    hf.write(
        "import json, sys\n"
        f"with open({kiosk_hook_out!r}, 'a', encoding='utf-8') as f:\n"
        "    f.write(json.dumps(sys.argv[1:]) + '\\n')\n"
    )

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
        "--height", "300",
        "--landscape",
        "--upload-dir", upload_dir,
        "--on-drop-cmd", f"{sys.executable} {kiosk_hook_script} --from-web",
        "--fps", "30",
        "--title", "iPad Pro Kiosk",
        "--app-id", "com.apple.Safari",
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

    # 7a. Initial --landscape state on 200x300 SFBR -> 300x200 rotated 90 deg
    assert health["rotate"] == 90, f"expected rotate=90, got {health}"
    assert health["landscape"] is True
    assert health["ctrl_as_cmd"] is True
    assert (health["output_width"], health["output_height"]) == (300, 200)

    # 7b. HTML5 viewer contains Rotate button, Ctrl->Cmd indicator, /rotate, /upload, ControlLeft
    with urllib.request.urlopen(f"{base_url}/", timeout=5) as resp:
        page = resp.read().decode("utf-8")
    for needle in ("btn-rotate", "pill-ctrl", "Ctrl→Cmd", "/rotate", "/upload", "ControlLeft"):
        assert needle in page, f"kiosk HTML missing {needle!r}"

    # 7c. /frame.png is 300x200
    with urllib.request.urlopen(f"{base_url}/frame.png", timeout=5) as resp:
        pw, ph = parse_and_validate_png(resp.read())
    assert (pw, ph) == (300, 200), f"expected 300x200 PNG, got {pw}x{ph}"

    # 7d. POST /input touch at (0.2, 0.3) in 90 deg -> (0.30000, 0.80000), plus Ctrl->Cmd 0x3B -> 227
    req = urllib.request.Request(
        f"{base_url}/input",
        data=json.dumps([
            {"type": "mouse_down", "button": 1, "x": 0.2, "y": 0.3},
            {"type": "key_down", "keycode": 0x3B},
            {"type": "key_up", "keycode": 0x3B},
        ]).encode("utf-8"),
        headers={"Content-Type": "application/json"},
        method="POST",
    )
    with urllib.request.urlopen(req, timeout=5) as resp:
        assert json.loads(resp.read().decode("utf-8")) == {"ok": True, "commands_sent": 3}
    assert kiosk_hid.wait_for("touch down 0.30000 0.80000 none"), f"got {kiosk_hid.snapshot()}"
    assert kiosk_hid.wait_for("key down 227"), f"got {kiosk_hid.snapshot()}"
    assert kiosk_hid.wait_for("key up 227"), f"got {kiosk_hid.snapshot()}"

    # 7e. Live POST /rotate {"rotate": 0} -> 200x300 PNG & unrotated touch
    req_rot0 = urllib.request.Request(
        f"{base_url}/rotate",
        data=json.dumps({"rotate": 0}).encode("utf-8"),
        headers={"Content-Type": "application/json"},
        method="POST",
    )
    with urllib.request.urlopen(req_rot0, timeout=5) as resp:
        r0 = json.loads(resp.read().decode("utf-8"))
    assert r0 == {"ok": True, "rotate": 0, "output_width": 200, "output_height": 300}, f"bad /rotate: {r0}"

    with urllib.request.urlopen(f"{base_url}/frame.png", timeout=5) as resp:
        pw0, ph0 = parse_and_validate_png(resp.read())
    assert (pw0, ph0) == (200, 300), f"expected 200x300 PNG after rotate 0, got {pw0}x{ph0}"

    kiosk_hid.clear()
    req_in0 = urllib.request.Request(
        f"{base_url}/input",
        data=json.dumps({"type": "mouse_down", "button": 1, "x": 0.2, "y": 0.3}).encode("utf-8"),
        headers={"Content-Type": "application/json"},
        method="POST",
    )
    with urllib.request.urlopen(req_in0, timeout=5) as resp:
        assert resp.status == 200
    assert kiosk_hid.wait_for("touch down 0.20000 0.30000 none"), f"got {kiosk_hid.snapshot()}"

    # 7f. Live POST /rotate toggle back to 90 deg & reject invalid angle 45
    req_tog = urllib.request.Request(
        f"{base_url}/rotate",
        data=json.dumps({"toggle": True}).encode("utf-8"),
        headers={"Content-Type": "application/json"},
        method="POST",
    )
    with urllib.request.urlopen(req_tog, timeout=5) as resp:
        rt = json.loads(resp.read().decode("utf-8"))
    assert rt == {"ok": True, "rotate": 90, "output_width": 300, "output_height": 200}, f"bad toggle: {rt}"

    req_bad = urllib.request.Request(
        f"{base_url}/rotate",
        data=json.dumps({"rotate": 45}).encode("utf-8"),
        headers={"Content-Type": "application/json"},
        method="POST",
    )
    got_400 = False
    try:
        urllib.request.urlopen(req_bad, timeout=5)
    except urllib.error.HTTPError as exc:
        got_400 = exc.code == 400
    assert got_400, "expected HTTP 400 for invalid rotation angle 45"

    # 7g. POST /upload with spaces + traversal sanitization + --on-drop-cmd
    upload_payload = b"hello from browser drag-and-drop!"
    req_up = urllib.request.Request(
        f"{base_url}/upload",
        data=upload_payload,
        headers={
            "X-Filename": urllib.parse.quote("../../notes with spaces (1).txt"),
            "Content-Type": "text/plain",
        },
        method="POST",
    )
    with urllib.request.urlopen(req_up, timeout=5) as resp:
        assert resp.status == 200
        up_res = json.loads(resp.read().decode("utf-8"))
    assert up_res["ok"] is True
    saved_path = up_res["path"]
    assert os.path.dirname(saved_path) == os.path.realpath(upload_dir), f"escaped upload_dir: {saved_path}"
    assert os.path.basename(saved_path) == "notes with spaces (1).txt", f"bad filename: {saved_path}"
    assert open(saved_path, "rb").read() == upload_payload

    for _ in range(100):
        if os.path.exists(kiosk_hook_out):
            break
        time.sleep(0.02)
    assert os.path.exists(kiosk_hook_out), "kiosk --on-drop-cmd never ran on POST /upload"
    kiosk_hook_lines = [json.loads(l) for l in open(kiosk_hook_out, "r", encoding="utf-8") if l.strip()]
    assert ["--from-web", saved_path] in kiosk_hook_lines, f"unexpected kiosk hook lines: {kiosk_hook_lines}"
    print(f"[PASS] Test 7: web kiosk --landscape, POST /rotate, Ctrl->Cmd, POST /upload + --on-drop-cmd")
finally:
    kiosk.terminate()
    try:
        kiosk.wait(timeout=5)
    except subprocess.TimeoutExpired:
        kiosk.kill()
        kiosk.wait(timeout=5)
    kiosk_hid.close()
PYTEST

        echo "x86sim-input-ux-check passed" > "$out"
      '';
}
