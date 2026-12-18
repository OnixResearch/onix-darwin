# SPDX-License-Identifier: Apache-2.0
# Pure-sandbox checks for Item #1:
#   - Live Wayland configure -> onix-ios-display-ctl dynamic resize (--display-ctl-sock,
#     --display-id, --resize-debounce-ms, --headless-resize-test, $ONIX_IOS_DISPLAY_CTL_SOCK)
#   - True zero-copy DMA-BUF pipeline: onix-x86sim-surface-bridge --frame-mode dmabuf /
#     --dmabuf-mode -> SCM_RIGHTS MSG_FRAME_DMABUF_FD -> onix-ios-window-wl exact FNV-1a
#     pixel checksum match + onix-ios-launch --dmabuf wiring
#   - iPhone Duo (--duo-auto-fold, --sfbr-ring-inner / auto-derived -2.ring hot-swap,
#     simhid.sock unfold command + @2 input prefixing)
#   - iPad External Display Out (--display-id 2 auto-deriving -2.ring + @2 simhid prefixing)
#   - Strict Apache-2.0 License Firewall (ZERO Nix store refs to x86sim or qemu-vphone
#     on both onix-ios-window-wl and onix-x86sim-surface-bridge, ZERO SDL2 on wl client)
{ pkgs, self, system, packages }:

let
  inherit (pkgs) lib;
in
lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
  ios-window-live-resize-dmabuf-check =
    let
      wlClient = self.lib.mkIosWindowWaylandClient { inherit pkgs; };
      launchPkg = packages.onix-ios-window;
      displayCtl =
        packages.onix-ios-display-ctl
          or (import ../packages/onix-ios-display-ctl.nix { inherit pkgs system; }).onix-ios-display-ctl;
      bridge = packages.onix-x86sim-surface-bridge or null;
    in
    pkgs.runCommand "onix-darwin-ios-window-live-resize-dmabuf-check"
      {
        nativeBuildInputs = [
          pkgs.binutils
          pkgs.file
          pkgs.glibc.bin
          pkgs.jq
          pkgs.python3
        ];
        exportReferencesGraph =
          [
            "wl-client-refs"
            wlClient
          ]
          ++ lib.optionals (bridge != null) [
            "bridge-refs"
            bridge
          ];
      }
      ''
        set -euo pipefail

        # 1. Strict License Firewall & zero-SDL2 check on onix-ios-window-wl + onix-x86sim-surface-bridge
        test "${wlClient.meta.license.spdxId}" = "Apache-2.0"
        test -x "${wlClient}/bin/onix-ios-window-wl"
        file "${wlClient}/bin/onix-ios-window-wl" | grep -q "ELF 64-bit"

        readelf_out="$(readelf -d "${wlClient}/bin/onix-ios-window-wl")"
        echo "$readelf_out" | grep -q "libwayland-client.so"
        echo "$readelf_out" | grep -q "libxkbcommon.so"
        if echo "$readelf_out" | grep -qi "SDL2"; then
          echo "ERROR: onix-ios-window-wl unexpectedly links SDL2!" >&2
          exit 1
        fi

        help_out="$("${wlClient}/bin/onix-ios-window-wl" --help)"
        echo "$help_out" | grep -q -- "--display-ctl-sock"
        echo "$help_out" | grep -q -- "--display-id"
        echo "$help_out" | grep -q -- "--resize-debounce-ms"
        echo "$help_out" | grep -q -- "--headless-resize-test"
        echo "$help_out" | grep -q -- "--sfbr-ring-inner"
        echo "$help_out" | grep -q -- "--duo-auto-fold"

        ${lib.optionalString (bridge != null) ''
        test "${bridge.meta.license.spdxId}" = "Apache-2.0"
        test -x "${bridge}/bin/onix-x86sim-surface-bridge"
        bridge_help="$("${bridge}/bin/onix-x86sim-surface-bridge" --help)"
        echo "$bridge_help" | grep -q -- "--frame-mode"
        echo "$bridge_help" | grep -q -- "--dmabuf-mode"
        ''}

        python3 - \
          "${wlClient}" \
          wl-client-refs \
          "${if bridge != null then "${bridge}" else ""}" \
          "${if bridge != null then "bridge-refs" else ""}" <<"PYFW"
import sys

wl_out, wl_graph, br_out, br_graph = sys.argv[1:5]

def check_graph(label, self_out, graph_path, forbid_sdl2):
    lines = [l.strip() for l in open(graph_path, "r", encoding="utf-8") if l.strip().startswith("/nix/store/")]
    for sp in lines:
        if sp == self_out:
            continue
        low = sp.lower()
        assert "x86sim" not in low, f"LICENSE FIREWALL VIOLATION: {label} closure references {sp}"
        assert "qemu-vphone" not in low and "vphone" not in low, (
            f"LICENSE FIREWALL VIOLATION: {label} closure references {sp}"
        )
        if forbid_sdl2:
            assert "sdl2" not in low, f"ZERO-SDL2 VIOLATION: {label} closure references {sp}"
    print(f"[PASS] License firewall passed for {label} ({len(lines)} store paths)")

check_graph("onix-ios-window-wl", wl_out, wl_graph, forbid_sdl2=True)
if br_out and br_graph:
    check_graph("onix-x86sim-surface-bridge", br_out, br_graph, forbid_sdl2=False)
PYFW

        # 2. End-to-end functional checks
        tmp="$(mktemp -d)"
        trap 'rm -rf "$tmp"' EXIT

        python3 - \
          "${wlClient}/bin/onix-ios-window-wl" \
          "${launchPkg}/bin/onix-ios-launch" \
          "${displayCtl}/bin/onix-ios-display-ctl" \
          "${if bridge != null then "${bridge}/bin/onix-x86sim-surface-bridge" else ""}" \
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

wl_bin, launch_bin, ctl_bin, bridge_bin, tmp = sys.argv[1:6]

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


def make_bgra_frame(w: int, h: int, seed: int) -> bytes:
    buf = bytearray(w * h * 4)
    for y in range(h):
        for x in range(w):
            off = (y * w + x) * 4
            buf[off + 0] = (x * 5 + seed * 13) & 0xFF
            buf[off + 1] = (y * 7 + seed * 19) & 0xFF
            buf[off + 2] = ((x ^ y) + seed * 29) & 0xFF
            buf[off + 3] = 0xFF
    return bytes(buf)


def wait_for_file(path: str, timeout: float = 5.0) -> None:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if os.path.exists(path):
            return
        time.sleep(0.02)
    raise AssertionError(f"timed out waiting for {path}")


class SyntheticSfbrRing:
    def __init__(self, path: str, width: int, height: int, slots: int = 3, seed_offset: int = 0):
        self.path = path
        self.width = width
        self.height = height
        self.slots = slots
        self.seed_offset = seed_offset
        self.stride = ((width * 4 + 63) // 64) * 64 + 64
        self.slot_bytes = self.stride * height
        self.total_size = SFBR_HEADER_SIZE + slots * self.slot_bytes
        self.seq = 0
        self.frame_hashes = {}

        os.makedirs(os.path.dirname(os.path.abspath(path)), exist_ok=True)
        self._fd = os.open(path, os.O_RDWR | os.O_CREAT | os.O_TRUNC, 0o600)
        os.ftruncate(self._fd, self.total_size)
        self._mm = mmap.mmap(self._fd, self.total_size, access=mmap.ACCESS_WRITE)
        self._mm[0:4] = SFBR_MAGIC
        struct.pack_into("<III", self._mm, SFBR_OFF_VERSION, SFBR_VERSION, slots, self.slot_bytes)
        struct.pack_into("<QIQQ", self._mm, SFBR_OFF_SEQ, 0, 0, 0, 0)

    def publish_next(self) -> tuple:
        next_seq = self.seq + 1
        slot_idx = (next_seq - 1) % self.slots
        tight = make_bgra_frame(self.width, self.height, next_seq + self.seed_offset)
        fhash = fnv1a_64(tight)
        self.frame_hashes[next_seq] = fhash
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
        return (next_seq, fhash)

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
        assert self._ready.wait(5.0)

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


def ctl_client(sock_path: str, *args) -> dict:
    out = subprocess.check_output([ctl_bin, "client", "--ctrl-sock", sock_path, *args], text=True, timeout=10)
    return json.loads(out)


# =====================================================================
# Test 1: Live --headless-resize-test 1280x800@2 -> onix-ios-display-ctl
# =====================================================================
def test_live_display_ctl_resize():
    sub = os.path.join(tmp, "t1-resize")
    os.makedirs(sub, exist_ok=True)
    ctrl_sock = os.path.join(sub, "display-ctl.sock")
    ready_file = os.path.join(sub, "ready.json")
    summary_path = os.path.join(sub, "resize-summary.json")
    summary_env_path = os.path.join(sub, "resize-env-summary.json")

    srv = subprocess.Popen(
        [
            ctl_bin, "serve",
            "--ctrl-sock", ctrl_sock,
            "--width", "430",
            "--height", "932",
            "--scale", "2.0",
            "--ready-file", ready_file,
        ],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )
    try:
        wait_for_file(ready_file)
        wait_for_file(ctrl_sock)

        res = subprocess.run(
            [
                wl_bin,
                "--display-ctl-sock", ctrl_sock,
                "--display-id", "0",
                "--resize-debounce-ms", "25",
                "--headless-resize-test", "1280x800@2",
                "--summary-file", summary_path,
            ],
            capture_output=True,
            text=True,
            timeout=15,
        )
        assert res.returncode == 0, f"headless resize test failed: {res.stderr}"
        s = json.load(open(summary_path, "r", encoding="utf-8"))
        assert s["ok"] is True, s
        assert s["display_ctl_connected"] is True, s
        assert s["display_ctl_sock"] == ctrl_sock, s
        assert s["display_id"] == 0, s
        assert s["resize_requests_sent"] == 1, s
        assert s["last_resize_w"] == 1280 and s["last_resize_h"] == 800, s
        assert s["dmabuf_zero_copy_supported"] is True, s
        assert s["dmabuf_frames"] == 0, s

        st = ctl_client(ctrl_sock, "status")
        assert st["ok"] is True, st
        assert st["stats"]["resize_count"] == 1, st
        assert st["displays"][0]["width"] == 1280, st
        assert st["displays"][0]["height"] == 800, st
        assert st["displays"][0]["scale"] == 2.0, st

        # Also verify $ONIX_IOS_DISPLAY_CTL_SOCK env var default
        env = os.environ.copy()
        env["ONIX_IOS_DISPLAY_CTL_SOCK"] = ctrl_sock
        res2 = subprocess.run(
            [
                wl_bin,
                "--resize-debounce-ms", "15",
                "--headless-resize-test", "1024x768@1.5",
                "--summary-file", summary_env_path,
            ],
            env=env,
            capture_output=True,
            text=True,
            timeout=15,
        )
        assert res2.returncode == 0, f"env headless resize test failed: {res2.stderr}"
        s2 = json.load(open(summary_env_path, "r", encoding="utf-8"))
        assert s2["ok"] is True and s2["display_ctl_connected"] is True, s2
        assert s2["last_resize_w"] == 1024 and s2["last_resize_h"] == 768, s2

        st2 = ctl_client(ctrl_sock, "status")
        assert st2["stats"]["resize_count"] == 2, st2
        assert st2["displays"][0]["width"] == 1024 and st2["displays"][0]["height"] == 768, st2
        assert abs(st2["displays"][0]["scale"] - 1.5) < 1e-6, st2

        ctl_client(ctrl_sock, "shutdown")
        assert srv.wait(timeout=5) == 0
    finally:
        if srv.poll() is None:
            srv.terminate()
            srv.wait(timeout=5)
    print("[PASS] Test 1: --headless-resize-test 1280x800@2 + $ONIX_IOS_DISPLAY_CTL_SOCK -> live onix-ios-display-ctl")


# =====================================================================
# Test 2: onix-x86sim-surface-bridge --frame-mode dmabuf -> onix-ios-window-wl
#         exact SCM_RIGHTS MSG_FRAME_DMABUF_FD pixel checksum match +
#         onix-ios-launch --dmabuf forwarding
# =====================================================================
def test_bridge_dmabuf_pipeline():
    if not bridge_bin:
        print("[SKIP] Test 2: onix-x86sim-surface-bridge not built on this arch")
        return

    sub = os.path.join(tmp, "t2-dmabuf")
    os.makedirs(sub, exist_ok=True)

    # 2a: Exact 1-frame pixel checksum match (100% deterministic, zero race)
    ring1_path = os.path.join(sub, "exact.ring")
    sock1_path = os.path.join(sub, "exact.sock")
    sum1_path = os.path.join(sub, "exact-summary.json")
    shot1_path = os.path.join(sub, "exact-shot.png")

    ring1 = SyntheticSfbrRing(ring1_path, 64, 48, slots=3, seed_offset=41)
    _seq1, expected_hash1 = ring1.publish_next()

    br1 = subprocess.Popen(
        [
            bridge_bin,
            "--socket", sock1_path,
            "--once",
            "--ring", ring1_path,
            "--frame-mode", "dmabuf",
            "--fps", "120",
            "--max-frames", "1",
            "--title", "DMA-BUF Exact",
        ],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    try:
        wait_for_file(sock1_path)
        res1 = subprocess.run(
            [
                wl_bin,
                "--socket", sock1_path,
                "--save-screenshot", shot1_path,
                "--headless-verify", "1",
                "--summary-file", sum1_path,
            ],
            capture_output=True,
            text=True,
            timeout=15,
        )
        assert res1.returncode == 0, f"dmabuf 1-frame verify failed: {res1.stderr}"
        _bo1, be1 = br1.communicate(timeout=10)
        assert br1.returncode == 0, f"bridge failed: {be1}"

        s1 = json.load(open(sum1_path, "r", encoding="utf-8"))
        expected_hex1 = f"0x{expected_hash1:016x}"
        assert s1["ok"] is True, s1
        assert s1["dmabuf_frames"] == 1 and s1["bgra_frames"] == 0, s1
        assert s1["dmabuf_zero_copy_supported"] is True, s1
        assert s1["last_width"] == 64 and s1["last_height"] == 48, s1
        assert s1["last_title"] == "DMA-BUF Exact", s1
        assert s1["pixel_checksum"] == expected_hex1, (
            f"SCM_RIGHTS DMA-BUF pixel checksum mismatch: got {s1['pixel_checksum']}, expected {expected_hex1}"
        )
        assert s1["screenshot_saved"] is True and open(shot1_path, "rb").read(8) == b"\x89PNG\r\n\x1a\n"
    finally:
        if br1.poll() is None:
            br1.terminate()
            br1.wait(timeout=5)
        ring1.close()

    # 2b: Multi-frame --dmabuf through onix-ios-launch --wayland-native --dmabuf
    ring2_path = os.path.join(sub, "launch-dmabuf.ring")
    sum2_path = os.path.join(sub, "launch-dmabuf-summary.json")
    ring2 = SyntheticSfbrRing(ring2_path, 80, 60, slots=3, seed_offset=99)
    ring2.publish_next()
    stop_pub = threading.Event()

    def pub2():
        while not stop_pub.is_set():
            time.sleep(0.015)
            if not stop_pub.is_set():
                ring2.publish_next()

    pt2 = threading.Thread(target=pub2, daemon=True)
    pt2.start()
    try:
        env = os.environ.copy()
        env["ONIX_IOS_WINDOW_WL_BIN"] = wl_bin
        env["ONIX_X86SIM_BRIDGE_BIN"] = bridge_bin
        res2 = subprocess.run(
            [
                launch_bin,
                "--backend", "x86sim",
                "--wayland-native",
                "--dmabuf",
                "--sfbr-ring", ring2_path,
                "--display-ctl-sock", "/tmp/unused-ctl.sock",
                "--display-id", "0",
                "--bundle-id", "com.example.dmabuf",
                "--headless-verify", "3",
                "--summary-file", sum2_path,
            ],
            env=env,
            capture_output=True,
            text=True,
            timeout=15,
        )
        assert res2.returncode == 0, f"onix-ios-launch --dmabuf failed: {res2.stderr}"
        s2 = json.load(open(sum2_path, "r", encoding="utf-8"))
        assert s2["ok"] is True, s2
        assert s2["dmabuf_frames"] == 3 and s2["bgra_frames"] == 0, s2
        assert s2["last_width"] == 80 and s2["last_height"] == 60, s2
        assert s2["display_ctl_sock"] == "/tmp/unused-ctl.sock", s2
        assert s2["display_id"] == 0, s2
        assert s2["dmabuf_zero_copy_supported"] is True, s2
    finally:
        stop_pub.set()
        pt2.join(timeout=2.0)
        ring2.close()

    print(f"[PASS] Test 2: bridge --frame-mode dmabuf -> onix-ios-window-wl exact checksum={expected_hex1} + onix-ios-launch --dmabuf (3 frames)")


# =====================================================================
# Test 3: iPhone Duo --duo-auto-fold + dual SFBR hot-swap + unfold + @2
# =====================================================================
def test_iphone_duo_auto_fold_and_multidisplay():
    sub = os.path.join(tmp, "t3-duo")
    os.makedirs(sub, exist_ok=True)
    outer_path = os.path.join(sub, "simfb.ring")
    inner_path = os.path.join(sub, "simfb-2.ring")
    hid_sock = os.path.join(sub, "simhid.sock")
    sum_duo = os.path.join(sub, "duo-summary.json")
    sum_ext = os.path.join(sub, "ext-summary.json")

    outer_ring = SyntheticSfbrRing(outer_path, 100, 200, slots=3, seed_offset=10)
    inner_ring = SyntheticSfbrRing(inner_path, 240, 180, slots=3, seed_offset=200)
    outer_ring.publish_next()
    inner_ring.publish_next()
    hid = MockSimHid(hid_sock)
    stop_pub = threading.Event()

    def pub_both():
        while not stop_pub.is_set():
            time.sleep(0.015)
            if not stop_pub.is_set():
                outer_ring.publish_next()
                inner_ring.publish_next()

    pt = threading.Thread(target=pub_both, daemon=True)
    pt.start()
    try:
        # 3a: Duo auto-fold: starts folded on outer 100x200 -> resizes to 1280x800@2 ->
        #     sends `unfold`, hot-swaps to auto-derived simfb-2.ring (240x180), routes @2 input!
        res = subprocess.run(
            [
                wl_bin,
                "--sfbr-ring", outer_path,
                "--hid-sock", hid_sock,
                "--duo-auto-fold",
                "--resize-debounce-ms", "15",
                "--headless-resize-test", "1280x800@2",
                "--headless-verify", "4",
                "--summary-file", sum_duo,
            ],
            capture_output=True,
            text=True,
            timeout=15,
        )
        assert res.returncode == 0, f"duo auto-fold failed: {res.stderr}"
        time.sleep(0.05)
        s = json.load(open(sum_duo, "r", encoding="utf-8"))
        lines = hid.snapshot()
        assert s["ok"] is True, s
        assert s["duo_auto_fold"] is True, s
        assert s["duo_pose"] == "unfolded", s
        assert s["duo_hinge_commands_sent"] == 1, s
        assert s["active_sfbr_ring"] == inner_path, s
        assert s["last_width"] == 240 and s["last_height"] == 180, s
        assert "unfold" in lines, f"expected 'unfold' on simhid.sock, got {lines}"
        assert any(l.startswith("@2 ") for l in lines), f"expected '@2 ' prefixed simhid input after unfold, got {lines}"
        print(f"[PASS] Test 3a (iPhone Duo auto-fold + hot-swap + unfold + @2): lines={lines}")

        # 3b: iPad External Display Out (--display-id 2 auto-derives simfb-2.ring + @2 simhid prefix)
        hid2_sock = os.path.join(sub, "simhid-ext.sock")
        hid2 = MockSimHid(hid2_sock)
        try:
            res_ext = subprocess.run(
                [
                    wl_bin,
                    "--sfbr-ring", outer_path,
                    "--display-id", "2",
                    "--hid-sock", hid2_sock,
                    "--headless-verify", "2",
                    "--summary-file", sum_ext,
                ],
                capture_output=True,
                text=True,
                timeout=15,
            )
            assert res_ext.returncode == 0, f"display-id 2 verify failed: {res_ext.stderr}"
            time.sleep(0.05)
            se = json.load(open(sum_ext, "r", encoding="utf-8"))
            lines2 = hid2.snapshot()
            assert se["ok"] is True, se
            assert se["display_id"] == 2, se
            assert se["active_sfbr_ring"] == inner_path, se
            assert se["last_width"] == 240 and se["last_height"] == 180, se
            assert any(l.startswith("@2 pointer at 0.50000 0.50000") for l in lines2), (
                f"expected '@2 pointer at 0.50000 0.50000' on simhid.sock, got {lines2}"
            )
            print(f"[PASS] Test 3b (iPad External Display Out --display-id 2 + @2 routing): lines={lines2}")
        finally:
            hid2.close()
    finally:
        stop_pub.set()
        pt.join(timeout=2.0)
        hid.close()
        outer_ring.close()
        inner_ring.close()


# =====================================================================
# Test 4: onix-ios-launch --dry-run & install-desktop new flags
# =====================================================================
def test_launch_cli_wiring():
    dry = subprocess.check_output(
        [
            launch_bin,
            "--backend", "x86sim",
            "--wayland-native",
            "--sfbr-ring", "/dev/shm/simfb.ring",
            "--sfbr-ring-inner", "/dev/shm/simfb-2.ring",
            "--duo-auto-fold",
            "--display-ctl-sock", "/run/user/1000/display-ctl.sock",
            "--display-id", "2",
            "--dmabuf",
            "--dry-run",
        ],
        text=True,
    )
    dj = json.loads(dry)
    assert dj["ok"] is True, dj
    assert dj["wayland_native"] is True, dj
    assert dj["display_ctl_sock"] == "/run/user/1000/display-ctl.sock", dj
    assert dj["display_id"] == 2, dj
    assert dj["dmabuf"] is True, dj
    assert dj["duo_auto_fold"] is True, dj
    assert dj["sfbr_ring_inner"] == "/dev/shm/simfb-2.ring", dj

    desk_dir = os.path.join(tmp, "desktop")
    desk_path = subprocess.check_output(
        [
            launch_bin,
            "install-desktop",
            "--backend", "x86sim",
            "--sfbr-ring", "/dev/shm/simfb.ring",
            "--sfbr-ring-inner", "/dev/shm/simfb-2.ring",
            "--duo-auto-fold",
            "--display-ctl-sock", "/run/user/1000/display-ctl.sock",
            "--display-id", "2",
            "--dmabuf",
            "--wayland-native",
            "--bundle-id", "com.apple.duo.test",
            "--name", "Duo Test",
            "--output-dir", desk_dir,
        ],
        text=True,
    ).strip()
    desk_txt = open(desk_path, "r", encoding="utf-8").read()
    for flag in ("--display-ctl-sock", "--display-id", "--dmabuf", "--duo-auto-fold", "--sfbr-ring-inner"):
        assert flag in desk_txt, f"missing {flag} in desktop file:\n{desk_txt}"
    print("[PASS] Test 4: onix-ios-launch --dry-run & install-desktop wiring")


test_live_display_ctl_resize()
test_bridge_dmabuf_pipeline()
test_iphone_duo_auto_fold_and_multidisplay()
test_launch_cli_wiring()
print("ALL LIVE RESIZE + DMABUF + DUO + MULTIDISPLAY CHECKS PASSED")
PYTEST

        echo "ios-window-live-resize-dmabuf-check passed" > "$out"
      '';
}
