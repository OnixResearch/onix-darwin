# SPDX-License-Identifier: Apache-2.0
# Pure-sandbox checks for onix-ios-window-wl (pure native Wayland + GPU DMA-BUF
# + Fractional HiDPI + Text-Input v3 client, zero SDL2) across x86_64-linux &
# aarch64-linux.
{ pkgs, self, system, packages }:

let
  inherit (pkgs) lib;
in
lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
  ios-window-wayland-dmabuf-check =
    let
      wlClient = self.lib.mkIosWindowWaylandClient { inherit pkgs; };
      launchPkg = packages.onix-ios-window;
    in
    pkgs.runCommand "onix-darwin-ios-window-wayland-dmabuf-check"
      {
        nativeBuildInputs = [
          pkgs.binutils
          pkgs.file
          pkgs.glibc.bin
          pkgs.jq
          pkgs.python3
        ];
        exportReferencesGraph = [
          "wl-client-refs"
          wlClient
        ];
      }
      ''
        set -euo pipefail

        # 1. Apache-2.0 license + closure firewall (zero x86sim/vphone, zero SDL2)
        test "${wlClient.meta.license.spdxId}" = "Apache-2.0"
        test -x "${wlClient}/bin/onix-ios-window-wl"
        file "${wlClient}/bin/onix-ios-window-wl" | grep -q "ELF 64-bit"

        # 2. ELF dynamic linkage check: MUST link libwayland-client & libxkbcommon,
        #    MUST NOT link libSDL2
        readelf_out="$(readelf -d "${wlClient}/bin/onix-ios-window-wl")"
        echo "$readelf_out" | grep -q "libwayland-client.so"
        echo "$readelf_out" | grep -q "libxkbcommon.so"
        if echo "$readelf_out" | grep -qi "SDL2"; then
          echo "ERROR: onix-ios-window-wl unexpectedly links SDL2!" >&2
          exit 1
        fi
        ldd_out="$(ldd "${wlClient}/bin/onix-ios-window-wl")"
        echo "$ldd_out" | grep -q "libwayland-client.so"
        echo "$ldd_out" | grep -q "libxkbcommon.so"
        if echo "$ldd_out" | grep -qi "SDL2"; then
          echo "ERROR: onix-ios-window-wl ldd closure contains SDL2!" >&2
          exit 1
        fi

        python3 - "${wlClient}" wl-client-refs <<"PYFW"
import sys

client_out, graph_path = sys.argv[1:3]
lines = [l.strip() for l in open(graph_path, "r", encoding="utf-8") if l.strip().startswith("/nix/store/")]
for sp in lines:
    if sp == client_out:
        continue
    low = sp.lower()
    assert "x86sim" not in low, f"LICENSE FIREWALL VIOLATION: onix-ios-window-wl closure references {sp}"
    assert "qemu-vphone" not in low and "vphone" not in low, (
        f"LICENSE FIREWALL VIOLATION: onix-ios-window-wl closure references {sp}"
    )
    assert "sdl2" not in low, f"ZERO-SDL2 VIOLATION: onix-ios-window-wl closure references {sp}"
print(f"[PASS] Closure firewall & zero-SDL2 check passed ({len(lines)} store paths)")
PYFW

        # 3. Functional headless verification:
        #    - AF_UNIX --socket with META_JSON + real SCM_RIGHTS MSG_FRAME_DMABUF_FD
        #      (memfd_create tight + padded stride) + MSG_FRAME_BGRA + exact FNV-1a checksum
        #    - Direct --sfbr-ring v3 3-slot padded-stride ring + mock simhid.sock
        #    - onix-ios-launch --wayland-native forwarding (--dry-run, install-desktop, live SFBR)
        tmp="$(mktemp -d)"
        trap 'rm -rf "$tmp"' EXIT

        python3 - "${wlClient}/bin/onix-ios-window-wl" "${launchPkg}/bin/onix-ios-launch" "$tmp" <<"PYTEST"
import array
import json
import mmap
import os
import socket
import struct
import subprocess
import sys
import threading
import time

wl_bin, launch_bin, tmp = sys.argv[1:4]

MAGIC = b"ONIX"
VERSION = 1
MSG_BGRA = 1
MSG_META = 3
MSG_DMABUF = 4

EXPECTED_PROTOCOLS = [
    "xdg-shell",
    "wp-fractional-scale-v1",
    "wp-viewporter",
    "zwp-linux-dmabuf-v1",
    "zwp-text-input-v3",
]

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


def pack_msg(msg_type: int, w: int, h: int, payload: bytes) -> bytes:
    return struct.pack("<4sHHIII", MAGIC, VERSION, msg_type, w, h, len(payload)) + payload


def make_bgra_frame(w: int, h: int, seed: int) -> bytes:
    buf = bytearray(w * h * 4)
    for y in range(h):
        for x in range(w):
            off = (y * w + x) * 4
            buf[off + 0] = (x * 3 + seed * 11) & 0xFF
            buf[off + 1] = (y * 5 + seed * 17) & 0xFF
            buf[off + 2] = ((x ^ y) + seed * 7) & 0xFF
            buf[off + 3] = 0xFF
    return bytes(buf)


def pad_rows(bgra: bytes, w: int, h: int, stride: int) -> bytes:
    tight = w * 4
    assert stride >= tight
    out = bytearray(stride * h)
    for y in range(h):
        out[y * stride : y * stride + tight] = bgra[y * tight : (y + 1) * tight]
    return bytes(out)


def test_socket_dmabuf_and_bgra():
    sock_path = os.path.join(tmp, "dmabuf.sock")
    summary_path = os.path.join(tmp, "dmabuf-summary.json")
    shot_path = os.path.join(tmp, "dmabuf-shot.png")

    srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    srv.bind(sock_path)
    srv.listen(1)

    w, h = 32, 24
    dmabuf1_pixels = make_bgra_frame(w, h, 42)
    dmabuf2_pixels = make_bgra_frame(w, h, 77)
    dmabuf2_stride = w * 4 + 64
    bgra_pixels = make_bgra_frame(w, h, 99)
    expected_checksum = fnv1a_64(dmabuf1_pixels) ^ fnv1a_64(dmabuf2_pixels) ^ fnv1a_64(bgra_pixels)

    received_events = []

    def server_worker():
        conn, _ = srv.accept()
        with conn:
            conn.sendall(pack_msg(MSG_META, 0, 0, b'{"event":"ready","title":"Wayland DMA-BUF Surface"}'))

            # Frame 1: tight-stride SCM_RIGHTS memfd DMA-BUF
            mfd1 = os.memfd_create("fake_dmabuf_tight")
            try:
                os.write(mfd1, dmabuf1_pixels)
                meta1 = json.dumps({"stride": w * 4, "format": "XR24", "offset": 0, "modifier": 0}).encode()
                conn.sendmsg(
                    [pack_msg(MSG_DMABUF, w, h, meta1)],
                    [(socket.SOL_SOCKET, socket.SCM_RIGHTS, array.array("i", [mfd1]))],
                )
            finally:
                os.close(mfd1)

            # Frame 2: padded-stride SCM_RIGHTS memfd DMA-BUF with non-zero offset
            mfd2 = os.memfd_create("fake_dmabuf_padded")
            try:
                prefix = b"\xAA" * 128
                os.write(mfd2, prefix + pad_rows(dmabuf2_pixels, w, h, dmabuf2_stride))
                meta2 = json.dumps({
                    "stride": dmabuf2_stride,
                    "format": "AR24",
                    "offset": len(prefix),
                    "modifier": 0,
                }).encode()
                conn.sendmsg(
                    [pack_msg(MSG_DMABUF, w, h, meta2)],
                    [(socket.SOL_SOCKET, socket.SCM_RIGHTS, array.array("i", [mfd2]))],
                )
            finally:
                os.close(mfd2)

            # Frame 3: wire MSG_FRAME_BGRA
            conn.sendall(pack_msg(MSG_BGRA, w, h, bgra_pixels))

            conn.settimeout(3.0)
            buf = b""
            while True:
                chunk = conn.recv(4096)
                if not chunk:
                    break
                buf += chunk
                if b'"quit"' in buf:
                    break
            for line in buf.decode().strip().splitlines():
                received_events.append(json.loads(line))
        srv.close()

    th = threading.Thread(target=server_worker, daemon=True)
    th.start()

    res = subprocess.run(
        [
            wl_bin,
            "--socket", sock_path,
            "--app-id", "com.example.wayland.dmabuf",
            "--hide-host-cursor",
            "--save-screenshot", shot_path,
            "--headless-verify", "3",
            "--summary-file", summary_path,
        ],
        capture_output=True,
        text=True,
        timeout=15,
    )
    th.join(timeout=5.0)
    assert res.returncode == 0, f"dmabuf verify failed: {res.stderr}"

    s = json.load(open(summary_path, "r", encoding="utf-8"))
    assert s["ok"] is True, s
    assert s["client"] == "onix-ios-window-wl", s
    assert s["zero_sdl2"] is True, s
    assert all(p in s["protocols_compiled"] for p in EXPECTED_PROTOCOLS), s
    assert s["dmabuf_frames"] == 2, s
    assert s["bgra_frames"] == 1, s
    assert s["meta_frames"] == 1, s
    assert s["last_width"] == w and s["last_height"] == h, s
    assert s["last_title"] == "Wayland DMA-BUF Surface", s
    assert s["hide_host_cursor"] is True, s
    assert s["screenshot_saved"] is True and os.path.isfile(shot_path), s
    assert open(shot_path, "rb").read(8) == b"\x89PNG\r\n\x1a\n"
    expected_hex = f"0x{expected_checksum:016x}"
    assert s["pixel_checksum"] == expected_hex, f"checksum mismatch: got {s['pixel_checksum']}, expected {expected_hex}"
    assert received_events == [
        {"type": "mouse_move", "x": 0.5, "y": 0.5},
        {"type": "quit"},
    ], received_events
    print(f"[PASS] Test 1 (--socket BGRA + 2x SCM_RIGHTS DMA-BUF): checksum={expected_hex}, protocols={s['protocols_compiled']}")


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


def test_direct_sfbr_and_launch():
    sub = os.path.join(tmp, "sfbr-direct")
    os.makedirs(sub, exist_ok=True)
    ring_path = os.path.join(sub, "simfb.ring")
    hid_sock = os.path.join(sub, "simhid.sock")
    summary_path = os.path.join(sub, "sfbr-summary.json")

    ring = SyntheticSfbrRing(ring_path, 200, 300, slots=3)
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
        env = os.environ.copy()
        env["ONIX_IOS_WINDOW_WL_BIN"] = wl_bin
        res = subprocess.run(
            [
                launch_bin,
                "--backend", "x86sim",
                "--wayland-native",
                "--sfbr-ring", ring_path,
                "--hid-sock", hid_sock,
                "--trim-chrome",
                "--landscape",
                "--bundle-id", "com.apple.Preferences",
                "--headless-verify", "5",
                "--summary-file", summary_path,
            ],
            env=env,
            capture_output=True,
            text=True,
            timeout=15,
        )
        assert res.returncode == 0, f"SFBR launch --wayland-native failed: {res.stderr}"
        time.sleep(0.05)
        want_ns = ring.read_want_ns()
        hid_lines = hid.snapshot()
        s = json.load(open(summary_path, "r", encoding="utf-8"))
        assert s["ok"] is True, s
        assert s["client"] == "onix-ios-window-wl", s
        assert s["zero_sdl2"] is True, s
        assert all(p in s["protocols_compiled"] for p in EXPECTED_PROTOCOLS), s
        assert s["mode"] == "direct-sfbr", s
        assert s["bgra_frames"] == 5 and s["frames_decoded"] == 5, s
        assert s["last_width"] == 286 and s["last_height"] == 200 and s["rotate"] == 90, s
        assert s["want_stamps"] >= 1 and want_ns > 0, (s, want_ns)
        assert s["hide_host_cursor"] is True, s
        assert "hwkb connect" in hid_lines and "trackpad on" in hid_lines, hid_lines
        assert "pointer at 0.50000 0.50000" in hid_lines, hid_lines
        print(f"[PASS] Test 2 (direct SFBR v3 + simhid via onix-ios-launch --wayland-native): 286x200, want_ns={want_ns}")
    finally:
        stop_ev.set()
        pub_t.join(timeout=2.0)
        hid.close()
        ring.close()

    # Test 3: onix-ios-launch --wayland-native --dry-run and install-desktop
    dry = subprocess.check_output(
        [
            launch_bin,
            "--backend", "x86sim",
            "--wayland-native",
            "--sfbr-ring", "/dev/shm/x86sim-fb",
            "--dry-run",
        ],
        text=True,
    )
    dry_j = json.loads(dry)
    assert dry_j["ok"] is True and dry_j["wayland_native"] is True
    assert dry_j["window_client"] == "onix-ios-window-wl"

    desk_dir = os.path.join(tmp, "desktop")
    desk_path = subprocess.check_output(
        [
            launch_bin,
            "install-desktop",
            "--backend", "x86sim",
            "--sfbr-ring", "/dev/shm/x86sim-fb",
            "--bundle-id", "com.apple.calculator",
            "--name", "Calculator (Wayland)",
            "--wayland-native",
            "--output-dir", desk_dir,
        ],
        text=True,
    ).strip()
    desk_txt = open(desk_path, "r", encoding="utf-8").read()
    assert "--wayland-native" in desk_txt, desk_txt
    print("[PASS] Test 3 (onix-ios-launch --wayland-native --dry-run & install-desktop)")


test_socket_dmabuf_and_bgra()
test_direct_sfbr_and_launch()
print("ALL WAYLAND DMA-BUF CHECKS PASSED")
PYTEST

        echo "ios-window-wayland-dmabuf-check passed" > "$out"
      '';
}
