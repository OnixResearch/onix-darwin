# SPDX-License-Identifier: Apache-2.0
# Pure-sandbox checks for Leap #2: Dynamic Window Resizing + Gamepad Bridge across
# onix-x86sim-surface-bridge, onix-x86sim-web-kiosk, and onix-ios-scene-mux,
# plus Apache-2.0 closure firewall verification (zero x86sim/qemu-vphone store refs).
{ pkgs, self, system, packages }:

let
  inherit (pkgs) lib;
in
lib.optionalAttrs (system == "x86_64-linux") {
  x86sim-dynamic-resize-check =
    let
      bridge = packages.onix-x86sim-surface-bridge;
      webKiosk = packages.onix-x86sim-web-kiosk;
      sceneMux =
        packages.onix-ios-scene-mux
          or (import ../packages/onix-ios-scene-mux.nix { inherit pkgs system; }).onix-ios-scene-mux;
    in
    pkgs.runCommand "onix-darwin-x86sim-dynamic-resize-check"
      {
        nativeBuildInputs = [
          pkgs.python3
        ];
        exportReferencesGraph = [
          "bridge-refs"
          bridge
          "kiosk-refs"
          webKiosk
          "mux-refs"
          sceneMux
        ];
      }
      ''
        set -euo pipefail

        # 1. Apache-2.0 closure firewall: zero Nix store refs to x86sim or qemu-vphone
        test "${bridge.meta.license.spdxId}" = "Apache-2.0"
        test "${webKiosk.meta.license.spdxId}" = "Apache-2.0"
        test "${sceneMux.meta.license.spdxId}" = "Apache-2.0"
        test -x "${bridge}/bin/onix-x86sim-surface-bridge"
        test -x "${webKiosk}/bin/onix-x86sim-web-kiosk"
        test -x "${sceneMux}/bin/onix-ios-scene-mux"

        python3 - "${bridge}" "${webKiosk}" "${sceneMux}" bridge-refs kiosk-refs mux-refs <<"PYFW"
import sys

bridge_out, kiosk_out, mux_out, bridge_graph, kiosk_graph, mux_graph = sys.argv[1:7]
allowed_self = {bridge_out, kiosk_out, mux_out}

for label, graph_path in (
    ("onix-x86sim-surface-bridge", bridge_graph),
    ("onix-x86sim-web-kiosk", kiosk_graph),
    ("onix-ios-scene-mux", mux_graph),
):
    lines = [l.strip() for l in open(graph_path, "r", encoding="utf-8") if l.strip().startswith("/nix/store/")]
    for sp in lines:
        if sp in allowed_self:
            continue
        low = sp.lower()
        assert "x86sim" not in low, f"LICENSE FIREWALL VIOLATION: {label} closure references {sp}"
        assert "qemu-vphone" not in low and "vphone" not in low, (
            f"LICENSE FIREWALL VIOLATION: {label} closure references {sp}"
        )
print(f"[PASS] Apache-2.0 closure firewall verified for {bridge_out}, {kiosk_out}, and {mux_out}")
PYFW

        # 2. End-to-end pure-sandbox functional tests
        tmp="$(mktemp -d)"
        trap 'rm -rf "$tmp"' EXIT

        python3 - \
          "${bridge}/bin/onix-x86sim-surface-bridge" \
          "${webKiosk}/bin/onix-x86sim-web-kiosk" \
          "${sceneMux}/bin/onix-ios-scene-mux" \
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
import urllib.request

bridge_bin, kiosk_bin, mux_bin, tmp = sys.argv[1:5]


class MockLineServer:
    """Thread-safe AF_UNIX line collector (used for mock simhid.sock and mock simfb-ctrl-sock)."""

    def __init__(self, sock_path: str):
        self.sock_path = sock_path
        self.lines = []
        self._lock = threading.Lock()
        self._ready = threading.Event()
        self._stop = threading.Event()
        self._thread = threading.Thread(target=self._serve, daemon=True)
        self._thread.start()
        assert self._ready.wait(5.0), f"mock server failed to bind {sock_path}"

    def _serve(self) -> None:
        if os.path.exists(self.sock_path):
            os.unlink(self.sock_path)
        srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        srv.bind(self.sock_path)
        srv.listen(32)
        srv.settimeout(0.05)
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
            if os.path.exists(self.sock_path):
                try:
                    os.unlink(self.sock_path)
                except OSError:
                    pass

    def _handle_conn(self, conn: socket.socket) -> None:
        with conn:
            fp = conn.makefile("r", encoding="utf-8", errors="replace")
            for line in fp:
                line = line.strip()
                if line:
                    with self._lock:
                        self.lines.append(line)

    def wait_for_line(self, expected: str, timeout: float = 4.0) -> bool:
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            with self._lock:
                if expected in self.lines:
                    return True
            time.sleep(0.02)
        return False

    def wait_for_count(self, n: int, timeout: float = 4.0) -> bool:
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            with self._lock:
                if len(self.lines) >= n:
                    return True
            time.sleep(0.02)
        return False

    def snapshot(self):
        with self._lock:
            return list(self.lines)

    def json_snapshot(self):
        return [json.loads(line) for line in self.snapshot()]

    def close(self) -> None:
        self._stop.set()
        self._thread.join(timeout=2.0)


def send_ctrl(sock_path: str, payload: dict) -> dict:
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
        s.settimeout(5.0)
        s.connect(sock_path)
        s.sendall((json.dumps(payload) + "\n").encode("utf-8"))
        buf = b""
        while b"\n" not in buf:
            chunk = s.recv(65536)
            if not chunk:
                break
            buf += chunk
        return json.loads(buf.decode("utf-8").splitlines()[0])


def read_exact(fp, n: int):
    buf = bytearray()
    while len(buf) < n:
        chunk = fp.read(n - len(buf))
        if not chunk:
            return None
        buf.extend(chunk)
    return bytes(buf)


def wait_for_file(path: str, timeout: float = 5.0) -> None:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if os.path.exists(path):
            return
        time.sleep(0.02)
    raise AssertionError(f"timed out waiting for {path}")


def pick_free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return int(s.getsockname()[1])


def http_req(url: str, method: str = "GET", body=None):
    data = None
    headers = {}
    if body is not None:
        data = json.dumps(body).encode("utf-8")
        headers["Content-Type"] = "application/json"
    req = urllib.request.Request(url, data=data, headers=headers, method=method)
    with urllib.request.urlopen(req, timeout=5.0) as resp:
        return resp.status, resp.read()


def rects_overlap(a: dict, b: dict) -> bool:
    return (
        a["x"] < b["x"] + b["w"]
        and b["x"] < a["x"] + a["w"]
        and a["y"] < b["y"] + b["h"]
        and b["y"] < a["y"] + a["h"]
    )


# =====================================================================
# Test 1: Bridge debounced dynamic resize -> mock --simfb-ctrl-sock +
#         real onix-ios-scene-mux --control-sock (live scenes.json!) +
#         --auto-orientation portrait <-> landscape + Gamepad lines
# =====================================================================
t1_dir = os.path.join(tmp, "t1-bridge")
os.makedirs(t1_dir, exist_ok=True)
t1_region = os.path.join(t1_dir, "scenes.json")
t1_scene_sock = os.path.join(t1_dir, "scene-mux.sock")
t1_simfb_sock = os.path.join(t1_dir, "simfb-ctrl.sock")
t1_hid_sock = os.path.join(t1_dir, "simhid.sock")
t1_ring = os.path.join(t1_dir, "simfb.ring")

simfb_srv = MockLineServer(t1_simfb_sock)
hid_srv = MockLineServer(t1_hid_sock)

mux_proc = subprocess.Popen(
    [
        mux_bin,
        "sync-scenes",
        "--layout", "com.apple.Preferences:0,0,834,1200:Settings",
        "--layout", "com.apple.mobilesafari:834,0,834,1200:Safari",
        "--screen-width", "1668",
        "--screen-height", "2420",
        "--region-file", t1_region,
        "--control-sock", t1_scene_sock,
    ],
    stdout=subprocess.PIPE,
    stderr=subprocess.PIPE,
    text=True,
)
try:
    wait_for_file(t1_scene_sock)
    wait_for_file(t1_region)

    bridge_proc = subprocess.Popen(
        [
            bridge_bin,
            "--stdio",
            "--synthetic-sfbr", t1_ring,
            "--hid-sock", t1_hid_sock,
            "--width", "390",
            "--height", "844",
            "--fps", "60",
            "--region-file", t1_region,
            "--scene-id", "com.apple.Preferences",
            "--dynamic-resize",
            "--simfb-ctrl-sock", t1_simfb_sock,
            "--scene-ctrl-sock", t1_scene_sock,
            "--resize-debounce-ms", "120",
            "--auto-orientation",
        ],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )

    meta_box = {"ready": None, "closed": None}

    def drain_bridge_stdout():
        assert bridge_proc.stdout is not None
        while True:
            hdr = read_exact(bridge_proc.stdout, 20)
            if hdr is None:
                break
            magic, ver, mtype, _w, _h, plen = struct.unpack("<4sHHIII", hdr)
            assert magic == b"ONIX" and ver == 1
            payload = read_exact(bridge_proc.stdout, plen)
            if payload is None:
                break
            if mtype == 3:
                obj = json.loads(payload.decode("utf-8"))
                if obj.get("event") == "ready":
                    meta_box["ready"] = obj
                elif obj.get("event") == "closed":
                    meta_box["closed"] = obj

    drain_t = threading.Thread(target=drain_bridge_stdout, daemon=True)
    drain_t.start()

    try:
        assert bridge_proc.stdin is not None
        # Wait for ready metadata
        deadline = time.monotonic() + 5.0
        while meta_box["ready"] is None and time.monotonic() < deadline:
            time.sleep(0.02)
        ready_meta = meta_box["ready"]
        assert ready_meta is not None, "bridge never emitted ready meta"
        assert ready_meta["dynamic_resize"] is True
        assert ready_meta["auto_orientation"] is True

        # Rapid drag burst of 5 resize events within ~40ms (debounce = 120ms) -> must coalesce to 1!
        for rw, rh in ((900, 700), (950, 720), (1000, 750), (1050, 780), (1100, 800)):
            ev = {"type": "resize", "width": rw, "height": rh, "scale": 2.0}
            bridge_proc.stdin.write((json.dumps(ev) + "\n").encode("utf-8"))
            bridge_proc.stdin.flush()
            time.sleep(0.01)

        assert simfb_srv.wait_for_count(1, timeout=3.0), f"simfb never got resize: {simfb_srv.snapshot()}"
        time.sleep(0.20)  # Ensure no extra delayed events fire from the burst
        simfb_cmds_1 = simfb_srv.json_snapshot()
        assert len(simfb_cmds_1) == 1, f"expected 1 debounced simfb command, got {simfb_cmds_1}"
        assert simfb_cmds_1[0] == {"cmd": "display-resize", "width": 1100, "height": 800, "scale": 2.0}, simfb_cmds_1

        # Verify real onix-ios-scene-mux updated scenes.json atomically and reflowed non-overlapping rects!
        disk_scenes_1 = json.loads(open(t1_region, "r", encoding="utf-8").read())
        pref_1 = disk_scenes_1["scenes"]["com.apple.Preferences"]
        saf_1 = disk_scenes_1["scenes"]["com.apple.mobilesafari"]
        assert pref_1["w"] == 1100 and pref_1["h"] == 800, pref_1
        assert not rects_overlap(pref_1, saf_1), f"scenes overlapped after reflow: {pref_1} vs {saf_1}"
        assert saf_1["x"] == 1100 and saf_1["w"] == 568, saf_1

        # Verify --auto-orientation emitted landscapeLeft (1100 > 800)
        assert hid_srv.wait_for_line("orientation landscapeLeft", timeout=2.0), hid_srv.snapshot()

        # Square resize (800x800) should NOT flip orientation; portrait resize (600x1000) MUST emit orientation portrait!
        bridge_proc.stdin.write((json.dumps({"type": "resize", "width": 600, "height": 1000, "scale": 2.0}) + "\n").encode("utf-8"))
        bridge_proc.stdin.flush()
        assert simfb_srv.wait_for_count(2, timeout=3.0), simfb_srv.snapshot()
        simfb_cmds_2 = simfb_srv.json_snapshot()
        assert simfb_cmds_2[1] == {"cmd": "display-resize", "width": 600, "height": 1000, "scale": 2.0}, simfb_cmds_2
        assert hid_srv.wait_for_line("orientation portrait", timeout=2.0), hid_srv.snapshot()

        # Verify scenes.json updated live to 600x1000
        disk_scenes_2 = json.loads(open(t1_region, "r", encoding="utf-8").read())
        assert disk_scenes_2["scenes"]["com.apple.Preferences"]["w"] == 600
        assert disk_scenes_2["scenes"]["com.apple.Preferences"]["h"] == 1000

        # Gamepad events (buttons, analog sticks, 16-float state vector, and rejected injection)
        gp_events = [
            {"type": "gamepad", "button": "a", "state": "down"},
            {"type": "gamepad", "button": "a", "state": "up"},
            {"type": "gamepad", "stick": "left", "x": 0.75, "y": -0.5},
            {"type": "gamepad", "button": "r2", "state": "down"},
            {"type": "gamepad", "stick": "right", "x": -1.5, "y": 2.0},
            {"type": "gamepad", "state": [0, 1, 0, 0, 0.5, -0.5, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0]},
            {"type": "gamepad", "button": "a; rm -rf /", "state": "down"},
        ]
        for gev in gp_events:
            bridge_proc.stdin.write((json.dumps(gev) + "\n").encode("utf-8"))
        bridge_proc.stdin.write((json.dumps({"type": "quit"}) + "\n").encode("utf-8"))
        bridge_proc.stdin.flush()

        rc = bridge_proc.wait(timeout=5.0)
        assert rc == 0, f"bridge exited with {rc}: {bridge_proc.stderr.read().decode()}"
        drain_t.join(timeout=3.0)

        hid_lines = hid_srv.snapshot()
        assert "orientation landscapeLeft" in hid_lines, hid_lines
        assert "orientation portrait" in hid_lines, hid_lines
        assert "gamepad a down" in hid_lines, hid_lines
        assert "gamepad a up" in hid_lines, hid_lines
        assert "gamepad stick left 0.7500 -0.5000" in hid_lines, hid_lines
        assert "gamepad r2 down" in hid_lines, hid_lines
        assert "gamepad stick right -1.0000 1.0000" in hid_lines, hid_lines
        expected_state = (
            "gamepad state 0.0000 1.0000 0.0000 0.0000 0.5000 -0.5000 "
            "0.0000 0.0000 0.0000 0.0000 0.0000 0.0000 1.0000 0.0000 0.0000 0.0000"
        )
        assert expected_state in hid_lines, hid_lines
        assert not any("rm -rf" in l for l in hid_lines), f"invalid gamepad button leaked: {hid_lines}"
        closed_meta = meta_box["closed"]
        assert closed_meta is not None
        assert closed_meta["resize_events_received"] == 6, closed_meta
        assert closed_meta["resize_events_dispatched"] == 2, closed_meta
        assert closed_meta["gamepad_events_handled"] == 6, closed_meta
    finally:
        if bridge_proc.poll() is None:
            bridge_proc.kill()
            bridge_proc.wait(timeout=2.0)

    send_ctrl(t1_scene_sock, {"cmd": "shutdown"})
    assert mux_proc.wait(timeout=5.0) == 0
finally:
    if mux_proc.poll() is None:
        mux_proc.kill()
        mux_proc.wait(timeout=2.0)
    simfb_srv.close()
    hid_srv.close()
print("[PASS] Test 1: Bridge debounced resize + simfb/scene-mux forwarding + auto-orientation + gamepad")


# =====================================================================
# Test 2: onix-ios-scene-mux resize-display + WindowResizeCoordinator
#         (--simfb-ctrl-sock, --hid-sock, --auto-orientation, corner-drag)
# =====================================================================
t2_dir = os.path.join(tmp, "t2-mux")
os.makedirs(t2_dir, exist_ok=True)
t2_region = os.path.join(t2_dir, "scenes.json")
t2_ctrl_sock = os.path.join(t2_dir, "mux.sock")
t2_simfb_sock = os.path.join(t2_dir, "simfb.sock")
t2_hid_sock = os.path.join(t2_dir, "simhid.sock")

t2_simfb = MockLineServer(t2_simfb_sock)
t2_hid = MockLineServer(t2_hid_sock)
t2_mux = subprocess.Popen(
    [
        mux_bin,
        "sync-scenes",
        "--layout", "app.left:0,0,800,1200:Left",
        "--layout", "app.right:800,0,800,1200:Right",
        "--screen-width", "1600",
        "--screen-height", "2400",
        "--region-file", t2_region,
        "--control-sock", t2_ctrl_sock,
        "--simfb-ctrl-sock", t2_simfb_sock,
        "--hid-sock", t2_hid_sock,
        "--auto-orientation",
    ],
    stdout=subprocess.PIPE,
    stderr=subprocess.PIPE,
    text=True,
)
try:
    wait_for_file(t2_ctrl_sock)

    rd_land = send_ctrl(t2_ctrl_sock, {"cmd": "resize-display", "width": 2000, "height": 1200, "scale": 2.0})
    assert rd_land["ok"] is True, rd_land
    assert rd_land["screen"] == {"width": 2000, "height": 1200, "scale": 2.0}, rd_land
    assert rd_land["simfb_forwarded"] is True, rd_land
    assert rd_land["orientation_sent"] == "landscapeLeft", rd_land
    assert rd_land["scenes"]["app.left"]["w"] == 1000
    assert rd_land["scenes"]["app.right"]["x"] == 1000
    assert rd_land["scenes"]["app.right"]["w"] == 1000
    assert not rects_overlap(rd_land["scenes"]["app.left"], rd_land["scenes"]["app.right"])

    disk_t2 = json.loads(open(t2_region, "r", encoding="utf-8").read())
    assert disk_t2["screen"] == {"width": 2000, "height": 1200, "scale": 2.0}
    assert t2_simfb.wait_for_count(1, timeout=2.0)
    assert t2_simfb.json_snapshot()[0] == {"cmd": "display-resize", "width": 2000, "height": 1200, "scale": 2.0}
    assert t2_hid.wait_for_line("orientation landscapeLeft", timeout=2.0)

    # Flip back to portrait display -> emits orientation portrait
    rd_port = send_ctrl(t2_ctrl_sock, {"cmd": "resize-display", "width": 1000, "height": 1600, "scale": 2.0})
    assert rd_port["ok"] is True and rd_port["orientation_sent"] == "portrait", rd_port
    assert t2_hid.wait_for_line("orientation portrait", timeout=2.0)

    # Overlapping scene resize with Stage Manager corner-drag helper -> non-overlapping split + touch drag!
    rs = send_ctrl(
        t2_ctrl_sock,
        {"cmd": "resize", "scene_id": "app.left", "w": 700, "h": 1200, "stage_manager_drag": True},
    )
    assert rs["ok"] is True and rs["reflowed"] is True and rs["corner_drag_sent"] is True, rs
    assert rs["scenes"]["app.left"]["w"] == 700
    assert rs["scenes"]["app.right"]["x"] == 700 and rs["scenes"]["app.right"]["w"] == 300
    assert not rects_overlap(rs["scenes"]["app.left"], rs["scenes"]["app.right"])
    assert t2_hid.wait_for_count(4, timeout=2.0)
    hid_t2_lines = t2_hid.snapshot()
    assert any(l.startswith("touch down ") for l in hid_t2_lines), hid_t2_lines
    assert any(l.startswith("touch move ") for l in hid_t2_lines), hid_t2_lines
    assert any(l.startswith("touch up ") for l in hid_t2_lines), hid_t2_lines

    send_ctrl(t2_ctrl_sock, {"cmd": "shutdown"})
    assert t2_mux.wait(timeout=5.0) == 0
finally:
    if t2_mux.poll() is None:
        t2_mux.kill()
        t2_mux.wait(timeout=2.0)
    t2_simfb.close()
    t2_hid.close()
print("[PASS] Test 2: onix-ios-scene-mux resize-display + WindowResizeCoordinator reflow & Stage Manager drag")


# =====================================================================
# Test 3: Web Kiosk POST /resize + Gamepad POST /input + GET / HTML
# =====================================================================
t3_dir = os.path.join(tmp, "t3-kiosk")
os.makedirs(t3_dir, exist_ok=True)
t3_region = os.path.join(t3_dir, "scenes.json")
t3_scene_sock = os.path.join(t3_dir, "scene.sock")
t3_simfb_sock = os.path.join(t3_dir, "simfb.sock")
t3_hid_sock = os.path.join(t3_dir, "simhid.sock")
t3_ring = os.path.join(t3_dir, "simfb.ring")
kiosk_port = pick_free_port()
base_url = f"http://127.0.0.1:{kiosk_port}"

t3_simfb = MockLineServer(t3_simfb_sock)
t3_hid = MockLineServer(t3_hid_sock)
t3_mux = subprocess.Popen(
    [
        mux_bin,
        "sync-scenes",
        "--layout", "com.apple.mobilesafari:0,0,834,1200:Safari",
        "--layout", "com.apple.Notes:834,0,834,1200:Notes",
        "--screen-width", "1668",
        "--screen-height", "2420",
        "--region-file", t3_region,
        "--control-sock", t3_scene_sock,
    ],
    stdout=subprocess.PIPE,
    stderr=subprocess.PIPE,
    text=True,
)
kiosk_proc = None
try:
    wait_for_file(t3_scene_sock)
    kiosk_proc = subprocess.Popen(
        [
            kiosk_bin,
            "--host", "127.0.0.1",
            "--port", str(kiosk_port),
            "--synthetic-sfbr", t3_ring,
            "--hid-sock", t3_hid_sock,
            "--region-file", t3_region,
            "--scene-id", "com.apple.mobilesafari",
            "--dynamic-resize",
            "--simfb-ctrl-sock", t3_simfb_sock,
            "--scene-ctrl-sock", t3_scene_sock,
            "--resize-debounce-ms", "80",
            "--auto-orientation",
            "--title", "Safari Kiosk",
            "--app-id", "com.apple.mobilesafari",
        ],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )

    # Wait for HTTP server ready
    deadline = time.monotonic() + 5.0
    while time.monotonic() < deadline:
        try:
            st, _ = http_req(f"{base_url}/health")
            if st == 200:
                break
        except Exception:
            time.sleep(0.05)

    # 3a. GET / HTML includes HTML5 Gamepad API polling + badge + ResizeObserver + /resize
    st_html, html_bytes = http_req(f"{base_url}/")
    assert st_html == 200
    html_text = html_bytes.decode("utf-8")
    assert "getGamepads" in html_text, "GET / HTML missing getGamepads"
    assert "ResizeObserver" in html_text, "GET / HTML missing ResizeObserver"
    assert '"/resize"' in html_text, "GET / HTML missing /resize endpoint call"
    assert "pill-gamepad" in html_text, "GET / HTML missing gamepad indicator badge"
    assert "hud-btn-dynresize" in html_text, "GET / HTML missing Mission Control dynamic resize toggle"

    # 3b. POST /resize debouncing + forwarding to simfb-ctrl-sock + scene-mux + auto-orientation
    st_r1, body_r1 = http_req(f"{base_url}/resize", method="POST", body={"width": 1000, "height": 700, "scale": 2.0})
    assert st_r1 == 200 and json.loads(body_r1.decode())["ok"] is True
    st_r2, body_r2 = http_req(f"{base_url}/resize", method="POST", body={"width": 1280, "height": 720, "scale": 2.0})
    r2_obj = json.loads(body_r2.decode())
    assert st_r2 == 200 and r2_obj["ok"] is True and r2_obj["width"] == 1280 and r2_obj["height"] == 720

    assert t3_simfb.wait_for_count(1, timeout=3.0), t3_simfb.snapshot()
    time.sleep(0.15)
    t3_simfb_cmds = t3_simfb.json_snapshot()
    assert len(t3_simfb_cmds) == 1, f"expected 1 debounced kiosk resize, got {t3_simfb_cmds}"
    assert t3_simfb_cmds[0] == {"cmd": "display-resize", "width": 1280, "height": 720, "scale": 2.0}
    assert t3_hid.wait_for_line("orientation landscapeLeft", timeout=2.0), t3_hid.snapshot()

    disk_t3 = json.loads(open(t3_region, "r", encoding="utf-8").read())
    assert disk_t3["scenes"]["com.apple.mobilesafari"]["w"] == 1280
    assert disk_t3["scenes"]["com.apple.mobilesafari"]["h"] == 720
    assert not rects_overlap(
        disk_t3["scenes"]["com.apple.mobilesafari"],
        disk_t3["scenes"]["com.apple.Notes"],
    )

    # 3c. POST /input gamepad button + analog stick forwarding
    st_gp, body_gp = http_req(
        f"{base_url}/input",
        method="POST",
        body=[
            {"type": "gamepad", "button": "a", "state": "down"},
            {"type": "gamepad", "stick": "left", "x": 0.75, "y": -0.5},
            {"type": "gamepad", "button": "r2", "state": "down"},
        ],
    )
    gp_resp = json.loads(body_gp.decode())
    assert st_gp == 200 and gp_resp["ok"] is True and gp_resp["commands_sent"] == 3, gp_resp
    assert t3_hid.wait_for_line("gamepad a down", timeout=2.0)
    assert t3_hid.wait_for_line("gamepad stick left 0.7500 -0.5000", timeout=2.0)
    assert t3_hid.wait_for_line("gamepad r2 down", timeout=2.0)

    # 3d. POST /resize rejects invalid dimensions cleanly with HTTP 400
    try:
        http_req(f"{base_url}/resize", method="POST", body={"width": -10, "height": 0})
        raise AssertionError("expected HTTP 400 for invalid /resize body")
    except urllib.error.HTTPError as exc:
        assert exc.code == 400

    # 3e. GET /health reports telemetry
    st_h, body_h = http_req(f"{base_url}/health")
    assert st_h == 200
    health = json.loads(body_h.decode())
    assert health["dynamic_resize"] is True
    assert health["gamepad_events_handled"] == 3, health
    assert health["resize_events_dispatched"] == 1, health
    assert health["last_resize"] == {"width": 1280, "height": 720, "scale": 2.0}, health

    send_ctrl(t3_scene_sock, {"cmd": "shutdown"})
    assert t3_mux.wait(timeout=5.0) == 0
finally:
    if kiosk_proc is not None and kiosk_proc.poll() is None:
        kiosk_proc.terminate()
        try:
            kiosk_proc.wait(timeout=3.0)
        except subprocess.TimeoutExpired:
            kiosk_proc.kill()
            kiosk_proc.wait(timeout=2.0)
    if t3_mux.poll() is None:
        t3_mux.kill()
        t3_mux.wait(timeout=2.0)
    t3_simfb.close()
    t3_hid.close()
print("[PASS] Test 3: Web Kiosk POST /resize + Gamepad POST /input + HTML5 getGamepads/ResizeObserver")
PYTEST

        echo "x86sim-dynamic-resize-check passed" > "$out"
      '';
}
