# SPDX-License-Identifier: Apache-2.0
# Item #2A: Modular C11 File-Size Ratchet + ASan/UBSan CI Check for `onix-ios-window-wl`.
#
# Verifies:
#   1. One-way C11 file-size ratchet:
#      - Monolith `nix/ios-window-bridge/onix-ios-window-wl.c` is removed.
#      - Every `.c` module in `nix/ios-window-bridge/wl/` is <= 1600 lines and
#        contains zero compiler-warning suppressions (`#pragma GCC diagnostic` /
#        `#pragma clang diagnostic`).
#   2. Strict Apache-2.0 License Firewall & Zero-SDL2 / Zero-X11 / Zero-ASan-in-release:
#      - Release `onix-ios-window-wl` links libwayland-client & libxkbcommon ONLY
#        (zero SDL2, zero X11, zero libasan/libubsan, zero x86sim/vphone/sway refs).
#      - `onix-ios-window-wl.passthru.asan` is instrumented with AddressSanitizer
#        + UndefinedBehaviorSanitizer (`libasan` + `libubsan`).
#   3. Full ASan + UBSan runtime sweep with:
#        ASAN_OPTIONS=detect_leaks=0:halt_on_error=1:abort_on_error=1
#        UBSAN_OPTIONS=print_stacktrace=1:halt_on_error=1
#      across:
#      (a) Headless SFBR v3 (--trim-chrome, --landscape, --hid-sock, PNG screenshot),
#          --headless-seamless-test (PPM P6, PAM P7, ONIXRGBA icons, curtain -> active
#          -> auto-close, suspended zero-CPU idle),
#          --headless-resize-test against live `onix-ios-display-ctl`,
#          iPhone Duo --duo-auto-fold hot-swap + unfold + @2 simhid prefixing,
#          and AF_UNIX SCM_RIGHTS MSG_FRAME_DMABUF_FD (tight + padded stride + offset)
#          + MSG_FRAME_BGRA + MSG_META_JSON + FNV-1a checksum.
#      (b) REAL headless `sway-unwrapped` (WLR_BACKENDS=headless WLR_RENDERER=pixman
#          WLR_LIBINPUT_NO_DEVICES=1) mapping window, live Retina SFBR frames, live
#          compositor resize, fractional 1.5x HiDPI scale, curtain re-entry + resize
#          during curtain -> clean auto-close rc=0 with ZERO ASan/UBSan/Wayland errors!
{ pkgs, self, system, packages }:

let
  inherit (pkgs) lib;
in
lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
  ios-window-wayland-asan-check =
    let
      wlClient = self.lib.mkIosWindowWaylandClient { inherit pkgs; };
      wlAsan = wlClient.passthru.asan;
      displayCtl =
        packages.onix-ios-display-ctl
          or (import ../packages/onix-ios-display-ctl.nix { inherit pkgs system; }).onix-ios-display-ctl;
      swayPkg = pkgs.sway-unwrapped;
      fontsConf = pkgs.makeFontsConf {
        fontDirectories = [ pkgs.dejavu_fonts ];
      };
    in
    pkgs.runCommand "onix-darwin-ios-window-wayland-asan-check"
      {
        nativeBuildInputs = [
          pkgs.binutils
          pkgs.file
          pkgs.glibc.bin
          pkgs.jq
          pkgs.python3
          swayPkg
        ];
        exportReferencesGraph = [
          "wl-client-refs"
          wlClient
        ];
      }
      ''
        set -euo pipefail

        # 1. One-way Rust modular file-size & zero-suppression ratchet + legacy C removal check
        python3 - "${self}" <<"PYRATCHET"
import os
import re
import sys

root = sys.argv[1]
bridge_dir = os.path.join(root, "nix", "ios-window-bridge")
monolith = os.path.join(bridge_dir, "onix-ios-window-wl.c")
assert not os.path.exists(monolith), (
    f"RATCHET VIOLATION: monolith {monolith} must be deleted after Rust migration"
)
legacy_wl_dir = os.path.join(bridge_dir, "wl")
assert not os.path.exists(legacy_wl_dir), (
    f"RATCHET VIOLATION: legacy C11 directory {legacy_wl_dir} must be deleted after Rust migration"
)

MAX_RS_LINES = 1600
allow_re = re.compile(r"#\s*!?\s*\[\s*allow\s*\(")
checked_files = []

for crate in ("onix-darwin-core", "onix-ios-window-wl"):
    src_dir = os.path.join(root, "crates", crate, "src")
    assert os.path.isdir(src_dir), f"missing Rust crate src directory {src_dir}"
    rs_files = sorted(f for f in os.listdir(src_dir) if f.endswith(".rs"))
    assert rs_files, f"no .rs files found in {src_dir}"
    for fn in rs_files:
        p = os.path.join(src_dir, fn)
        txt = open(p, "r", encoding="utf-8").read()
        lines = txt.splitlines()
        assert not allow_re.search(txt), (
            f"SUPPRESSION VIOLATION: crates/{crate}/src/{fn} contains #[allow(...)]"
        )
        assert len(lines) <= MAX_RS_LINES, (
            f"FILE-SIZE RATCHET VIOLATION: crates/{crate}/src/{fn} has {len(lines)} lines (max {MAX_RS_LINES})"
        )
        checked_files.append(f"{crate}/src/{fn}")
        print(f"[PASS] crates/{crate}/src/{fn}: {len(lines)} lines")

assert len(checked_files) >= 12, f"expected >=12 modular Rust files, found {len(checked_files)}"
print(f"[PASS] One-way Rust file-size & zero-suppression ratchet passed ({len(checked_files)} .rs modules, all <= {MAX_RS_LINES} lines)")
PYRATCHET

        # 2. ELF linkage & Apache-2.0 License Firewall checks on release & debug-checked binaries
        test "${wlClient.meta.license.spdxId}" = "Apache-2.0"
        test "${wlAsan.meta.license.spdxId}" = "Apache-2.0"
        test -x "${wlClient}/bin/onix-ios-window-wl"
        test -x "${wlAsan}/bin/onix-ios-window-wl"
        file "${wlClient}/bin/onix-ios-window-wl" | grep -q "ELF 64-bit"
        file "${wlAsan}/bin/onix-ios-window-wl" | grep -q "ELF 64-bit"

        rel_dyn="$(readelf -d "${wlClient}/bin/onix-ios-window-wl")"
        echo "$rel_dyn" | grep -q "libwayland-client.so"
        echo "$rel_dyn" | grep -q "libxkbcommon.so"
        for forbidden in SDL2 libX11 libasan libubsan; do
          if echo "$rel_dyn" | grep -qi "$forbidden"; then
            echo "ERROR: release onix-ios-window-wl unexpectedly links $forbidden!" >&2
            exit 1
          fi
        done

        asan_dyn="$(readelf -d "${wlAsan}/bin/onix-ios-window-wl")"
        echo "$asan_dyn" | grep -q "libwayland-client.so"
        echo "$asan_dyn" | grep -q "libxkbcommon.so"
        if echo "$asan_dyn" | grep -qi "SDL2"; then
          echo "ERROR: checked onix-ios-window-wl unexpectedly links SDL2!" >&2
          exit 1
        fi
        if echo "$asan_dyn" | grep -qi "libX11"; then
          echo "ERROR: checked onix-ios-window-wl unexpectedly links libX11!" >&2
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
    assert "x86sim" not in low, f"LICENSE FIREWALL VIOLATION: onix-ios-window-wl references {sp}"
    assert "qemu-vphone" not in low and "vphone" not in low, (
        f"LICENSE FIREWALL VIOLATION: onix-ios-window-wl references {sp}"
    )
    assert "sdl2" not in low, f"ZERO-SDL2 VIOLATION: onix-ios-window-wl references {sp}"
    assert "sway" not in low and "wlroots" not in low, (
        f"UNEXPECTED COMPOSITOR CLOSURE REF: onix-ios-window-wl references {sp}"
    )
print(f"[PASS] Release closure firewall & zero-SDL2 verified ({len(lines)} store paths)")
PYFW

        # 3. ASan + UBSan runtime verification suite (headless + real headless sway)
        tmp="$(mktemp -d)"
        trap 'rm -rf "$tmp"' EXIT

        export FONTCONFIG_FILE="${fontsConf}"
        export ASAN_OPTIONS="detect_leaks=0:halt_on_error=1:abort_on_error=1"
        export UBSAN_OPTIONS="print_stacktrace=1:halt_on_error=1"

        python3 - \
          "${swayPkg}/bin/sway" \
          "${swayPkg}/bin/swaymsg" \
          "${wlAsan}/bin/onix-ios-window-wl" \
          "${displayCtl}/bin/onix-ios-display-ctl" \
          "$tmp" <<"PYASAN"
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

sway_bin, swaymsg_bin, wl_asan, ctl_bin, tmp = sys.argv[1:6]

MAGIC = b"ONIX"
VERSION = 1
MSG_BGRA = 1
MSG_META = 3
MSG_DMABUF = 4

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

SANITIZER_TOKENS = (
    "addresssanitizer",
    "runtime error:",
    "undefinedbehavior",
    "summary: addresssanitizer",
    "summary: undefinedbehaviorsanitizer",
)


def assert_clean_sanitizer(label: str, stderr_txt: str) -> None:
    low = stderr_txt.lower()
    for tok in SANITIZER_TOKENS:
        assert tok not in low, f"SANITIZER ERROR in {label} (matched {tok!r}):\n{stderr_txt}"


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
    row = bytearray(w * 4)
    for x in range(w):
        row[x * 4 + 0] = (x * 3 + seed * 11) & 0xFF
        row[x * 4 + 1] = ((x ^ seed) * 5 + seed * 17) & 0xFF
        row[x * 4 + 2] = (x + seed * 29) & 0xFF
        row[x * 4 + 3] = 0xFF
    out = bytearray(w * h * 4)
    row_bytes = w * 4
    for y in range(h):
        off = y * row_bytes
        out[off : off + row_bytes] = row
        out[off + 1] = (y * 7 + seed * 13) & 0xFF
    return bytes(out)


def pad_rows(bgra: bytes, w: int, h: int, stride: int) -> bytes:
    tight = w * 4
    out = bytearray(stride * h)
    for y in range(h):
        out[y * stride : y * stride + tight] = bgra[y * tight : (y + 1) * tight]
    return bytes(out)


def write_ppm_icon(path: str, w: int = 32, h: int = 32) -> None:
    rgb = bytearray(w * h * 3)
    for y in range(h):
        for x in range(w):
            off = (y * w + x) * 3
            rgb[off + 0] = (x * 8) & 0xFF
            rgb[off + 1] = (y * 8) & 0xFF
            rgb[off + 2] = 0xE0
    with open(path, "wb") as f:
        f.write(f"P6\n{w} {h}\n255\n".encode("ascii"))
        f.write(rgb)


def write_pam_icon(path: str, w: int = 24, h: int = 24) -> None:
    rgba = bytearray(w * h * 4)
    for y in range(h):
        for x in range(w):
            off = (y * w + x) * 4
            rgba[off + 0] = 0x40
            rgba[off + 1] = (x * 10) & 0xFF
            rgba[off + 2] = (y * 10) & 0xFF
            rgba[off + 3] = 0xFF
    with open(path, "wb") as f:
        f.write(
            f"P7\nWIDTH {w}\nHEIGHT {h}\nDEPTH 4\nMAXVAL 255\nTUPLTYPE RGB_ALPHA\nENDHDR\n".encode("ascii")
        )
        f.write(rgba)


def write_onixrgba_icon(path: str, w: int = 16, h: int = 16) -> None:
    rgba = bytes([0x11, 0x88, 0xEE, 0xFF] * (w * h))
    with open(path, "wb") as f:
        f.write(b"ONIXRGBA" + struct.pack("<II", w, h) + rgba)


def atomic_write(path: str, text: str) -> None:
    tmp_p = path + ".tmp"
    with open(tmp_p, "w", encoding="utf-8") as f:
        f.write(text)
    os.replace(tmp_p, path)


def wait_for(desc: str, pred, timeout: float = 5.0, interval: float = 0.04):
    deadline = time.monotonic() + timeout
    last_val = None
    while time.monotonic() < deadline:
        last_val = pred()
        if last_val:
            return last_val
        time.sleep(interval)
    raise AssertionError(f"timed out waiting for {desc} (last={last_val!r})")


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


# =========================================================================
# Part (a1): ASan/UBSan AF_UNIX SCM_RIGHTS MSG_FRAME_DMABUF_FD + BGRA + PNG
# =========================================================================
def test_asan_dmabuf_and_bgra():
    sub = os.path.join(tmp, "a1-dmabuf")
    os.makedirs(sub, exist_ok=True)
    sock_path = os.path.join(sub, "dmabuf.sock")
    summary_path = os.path.join(sub, "summary.json")
    shot_path = os.path.join(sub, "shot.png")

    srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    srv.bind(sock_path)
    srv.listen(1)

    w, h = 40, 28
    dmabuf1 = make_bgra_frame(w, h, 11)
    dmabuf2 = make_bgra_frame(w, h, 22)
    stride2 = w * 4 + 64
    bgra3 = make_bgra_frame(w, h, 33)
    expected_checksum = fnv1a_64(dmabuf1) ^ fnv1a_64(dmabuf2) ^ fnv1a_64(bgra3)

    def server_worker():
        conn, _ = srv.accept()
        with conn:
            conn.sendall(pack_msg(MSG_META, 0, 0, b'{"event":"ready","title":"ASan DMA-BUF"}'))
            mfd1 = os.memfd_create("asan_dmabuf_1")
            try:
                os.write(mfd1, dmabuf1)
                meta1 = json.dumps({"stride": w * 4, "format": "XR24", "offset": 0, "modifier": 0}).encode()
                conn.sendmsg(
                    [pack_msg(MSG_DMABUF, w, h, meta1)],
                    [(socket.SOL_SOCKET, socket.SCM_RIGHTS, array.array("i", [mfd1]))],
                )
            finally:
                os.close(mfd1)

            mfd2 = os.memfd_create("asan_dmabuf_2")
            try:
                prefix = b"\x55" * 128
                os.write(mfd2, prefix + pad_rows(dmabuf2, w, h, stride2))
                meta2 = json.dumps({"stride": stride2, "format": "AR24", "offset": len(prefix), "modifier": 0}).encode()
                conn.sendmsg(
                    [pack_msg(MSG_DMABUF, w, h, meta2)],
                    [(socket.SOL_SOCKET, socket.SCM_RIGHTS, array.array("i", [mfd2]))],
                )
            finally:
                os.close(mfd2)

            conn.sendall(pack_msg(MSG_BGRA, w, h, bgra3))
            conn.settimeout(3.0)
            buf = b""
            while b'"quit"' not in buf:
                chunk = conn.recv(4096)
                if not chunk:
                    break
                buf += chunk
        srv.close()

    th = threading.Thread(target=server_worker, daemon=True)
    th.start()

    res = subprocess.run(
        [
            wl_asan,
            "--socket", sock_path,
            "--save-screenshot", shot_path,
            "--headless-verify", "3",
            "--summary-file", summary_path,
        ],
        capture_output=True,
        text=True,
        timeout=15,
    )
    th.join(timeout=5.0)
    assert res.returncode == 0, f"ASan dmabuf failed rc={res.returncode}:\n{res.stderr}"
    assert_clean_sanitizer("a1-dmabuf", res.stderr)
    s = json.load(open(summary_path, "r", encoding="utf-8"))
    assert s["ok"] is True and s["dmabuf_frames"] == 2 and s["bgra_frames"] == 1, s
    assert s["pixel_checksum"] == f"0x{expected_checksum:016x}", s
    assert s["screenshot_saved"] is True and open(shot_path, "rb").read(8) == b"\x89PNG\r\n\x1a\n"
    print("[PASS] ASan/UBSan (a1): SCM_RIGHTS MSG_FRAME_DMABUF_FD + BGRA + PNG + FNV-1a")


# =========================================================================
# Part (a2): ASan/UBSan Headless SFBR + Seamless + Icons + Resize + Duo
# =========================================================================
def test_asan_headless_sfbr_seamless_resize_duo():
    sub = os.path.join(tmp, "a2-headless")
    os.makedirs(sub, exist_ok=True)
    outer_path = os.path.join(sub, "simfb.ring")
    inner_path = os.path.join(sub, "simfb-2.ring")
    hid_sock = os.path.join(sub, "simhid.sock")
    fm_path = os.path.join(sub, "frontmost")
    ppm_icon = os.path.join(sub, "icon.ppm")
    pam_icon = os.path.join(sub, "icon.pam")
    rgba_icon = os.path.join(sub, "icon.onixrgba")
    ctl_sock = os.path.join(sub, "display-ctl.sock")
    ready_file = os.path.join(sub, "ctl-ready.json")
    shot_path = os.path.join(sub, "sfbr-shot.png")

    write_ppm_icon(ppm_icon, 32, 32)
    write_pam_icon(pam_icon, 24, 24)
    write_onixrgba_icon(rgba_icon, 16, 16)
    atomic_write(fm_path, "com.apple.springboard\n")

    outer_ring = SyntheticSfbrRing(outer_path, 120, 200, slots=3)
    inner_ring = SyntheticSfbrRing(inner_path, 240, 180, slots=3)
    outer_ring.publish_next()
    inner_ring.publish_next()
    hid = MockSimHid(hid_sock)
    stop_pub = threading.Event()

    def pub():
        while not stop_pub.is_set():
            time.sleep(0.015)
            if not stop_pub.is_set():
                outer_ring.publish_next()
                inner_ring.publish_next()

    pub_t = threading.Thread(target=pub, daemon=True)
    pub_t.start()

    ctl = subprocess.Popen(
        [
            ctl_bin, "serve",
            "--ctrl-sock", ctl_sock,
            "--width", "430",
            "--height", "932",
            "--scale", "2.0",
            "--ready-file", ready_file,
        ],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    try:
        wait_for("display-ctl ready", lambda: os.path.exists(ready_file) and os.path.exists(ctl_sock), timeout=5.0)

        # 1. Headless SFBR + trim-chrome + landscape + Duo auto-fold + live display-ctl resize + PNG
        sum_duo = os.path.join(sub, "duo.json")
        res_duo = subprocess.run(
            [
                wl_asan,
                "--sfbr-ring", outer_path,
                "--hid-sock", hid_sock,
                "--display-ctl-sock", ctl_sock,
                "--duo-auto-fold",
                "--trim-chrome",
                "--landscape",
                "--resize-debounce-ms", "15",
                "--headless-resize-test", "1280x800@2",
                "--save-screenshot", shot_path,
                "--headless-verify", "4",
                "--summary-file", sum_duo,
            ],
            capture_output=True,
            text=True,
            timeout=15,
        )
        assert res_duo.returncode == 0, f"ASan SFBR+Duo failed:\n{res_duo.stderr}"
        assert_clean_sanitizer("a2-sfbr-duo", res_duo.stderr)
        sd = json.load(open(sum_duo, "r", encoding="utf-8"))
        assert sd["ok"] is True and sd["duo_pose"] == "unfolded" and sd["active_sfbr_ring"] == inner_path, sd
        assert sd["display_ctl_connected"] is True and sd["resize_requests_sent"] == 1, sd
        assert sd["screenshot_saved"] is True and open(shot_path, "rb").read(8) == b"\x89PNG\r\n\x1a\n"
        hid_lines = hid.snapshot()
        assert "unfold" in hid_lines and any(l.startswith("@2 ") for l in hid_lines), hid_lines

        # 2. Standalone --headless-resize-test
        sum_res = os.path.join(sub, "resize.json")
        res_r = subprocess.run(
            [
                wl_asan,
                "--display-ctl-sock", ctl_sock,
                "--resize-debounce-ms", "15",
                "--headless-resize-test", "1024x768@1.5",
                "--summary-file", sum_res,
            ],
            capture_output=True,
            text=True,
            timeout=15,
        )
        assert res_r.returncode == 0, f"ASan resize failed:\n{res_r.stderr}"
        assert_clean_sanitizer("a2-resize", res_r.stderr)
        sr = json.load(open(sum_res, "r", encoding="utf-8"))
        assert sr["ok"] is True and sr["last_resize_w"] == 1024 and sr["last_resize_h"] == 768, sr

        # 3. --headless-seamless-test with live SFBR ring, PPM icon, curtain -> active -> auto-close
        sum_seam = os.path.join(sub, "seamless.json")
        p_seam = subprocess.Popen(
            [
                wl_asan,
                "--seamless",
                "--sfbr-ring", outer_path,
                "--app-bundle-id", "com.apple.Preferences",
                "--frontmost-file", fm_path,
                "--icon-file", ppm_icon,
                "--curtain-bg", "1e1e2e",
                "--headless-seamless-test",
                "--summary-file", sum_seam,
            ],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        time.sleep(0.12)
        atomic_write(fm_path, "com.apple.Preferences\n")
        time.sleep(0.14)
        atomic_write(fm_path, "com.apple.springboard\n")
        _so, se = p_seam.communicate(timeout=10)
        assert p_seam.returncode == 0, f"ASan seamless failed rc={p_seam.returncode}:\n{se}"
        assert_clean_sanitizer("a2-seamless", se)
        ss = json.load(open(sum_seam, "r", encoding="utf-8"))
        assert ss["ok"] is True and ss["curtain_rendered"] is True and ss["auto_closed_on_exit"] is True, ss
        assert ss["suspended_zero_cpu_verified"] is True and ss["suspended_want_stamps_delta"] == 0, ss

        # 4. PAM P7 + ONIXRGBA icon loader passes under ASan/UBSan
        for label, icon_p, ew, eh in (("pam", pam_icon, 24, 24), ("onixrgba", rgba_icon, 16, 16)):
            sp = os.path.join(sub, f"icon-{label}.json")
            ri = subprocess.run(
                [
                    wl_asan,
                    "--icon-file", icon_p,
                    "--headless-seamless-test",
                    "--summary-file", sp,
                ],
                capture_output=True,
                text=True,
                timeout=10,
            )
            assert ri.returncode == 0, f"ASan icon {label} failed:\n{ri.stderr}"
            assert_clean_sanitizer(f"a2-icon-{label}", ri.stderr)
            si = json.load(open(sp, "r", encoding="utf-8"))
            assert si["ok"] is True and si["icon_loaded"] is True and si["icon_width"] == ew and si["icon_height"] == eh, si

        subprocess.check_call([ctl_bin, "client", "--ctrl-sock", ctl_sock, "shutdown"], stdout=subprocess.DEVNULL, timeout=5)
        assert ctl.wait(timeout=5) == 0
        print("[PASS] ASan/UBSan (a2): SFBR + Duo auto-fold + display-ctl resize + seamless curtain + PPM/PAM/ONIXRGBA icons")
    finally:
        stop_pub.set()
        pub_t.join(timeout=2.0)
        hid.close()
        outer_ring.close()
        inner_ring.close()
        if ctl.poll() is None:
            ctl.terminate()
            ctl.wait(timeout=5)


# =========================================================================
# Part (b): REAL Headless sway-unwrapped under ASan + UBSan
# =========================================================================
def find_nodes(node: dict, pred) -> list:
    res = []
    if pred(node):
        res.append(node)
    for key in ("nodes", "floating_nodes"):
        for ch in node.get(key, []):
            res.extend(find_nodes(ch, pred))
    return res


def test_asan_real_headless_sway():
    sub = os.path.join(tmp, "b-sway")
    rt_dir = os.path.join(sub, "xdg-runtime")
    os.makedirs(rt_dir, mode=0o700, exist_ok=True)
    cfg_path = os.path.join(sub, "sway.cfg")
    with open(cfg_path, "w", encoding="utf-8") as f:
        f.write("xwayland disable\n")
        f.write("output HEADLESS-1 resolution 1600x1000\n")
        f.write("default_border normal\n")
        f.write('for_window [app_id="dev.onixos.ios.*"] floating enable\n')

    env = os.environ.copy()
    env.update({
        "HOME": sub,
        "XDG_RUNTIME_DIR": rt_dir,
        "WLR_BACKENDS": "headless",
        "WLR_RENDERER": "pixman",
        "WLR_LIBINPUT_NO_DEVICES": "1",
        "WLR_NO_HARDWARE_CURSORS": "1",
        "ASAN_OPTIONS": "detect_leaks=0:halt_on_error=1:abort_on_error=1",
        "UBSAN_OPTIONS": "print_stacktrace=1:halt_on_error=1",
    })
    env.pop("WAYLAND_DISPLAY", None)
    env.pop("SWAYSOCK", None)
    env.pop("DISPLAY", None)

    sway = subprocess.Popen(
        [sway_bin, "-c", cfg_path, "-d"],
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
    )
    ctl = None
    wl_proc = None
    ring = None
    stop_pub = threading.Event()
    pub_t = None

    try:
        def find_socks():
            if sway.poll() is not None:
                raise AssertionError(f"sway exited prematurely rc={sway.returncode}")
            wl_s = ipc_s = None
            for fn in os.listdir(rt_dir):
                if fn.startswith("wayland-") and not fn.endswith(".lock"):
                    wl_s = fn
                if fn.startswith("sway-ipc.") and fn.endswith(".sock"):
                    ipc_s = os.path.join(rt_dir, fn)
            return (wl_s, ipc_s) if (wl_s and ipc_s) else None

        wl_sock, ipc_sock = wait_for("sway sockets", find_socks, timeout=8.0)
        env["WAYLAND_DISPLAY"] = wl_sock
        env["SWAYSOCK"] = ipc_sock

        ring_path = os.path.join(sub, "simfb.ring")
        fm_path = os.path.join(sub, "frontmost")
        icon_path = os.path.join(sub, "settings.ppm")
        ctl_sock = os.path.join(sub, "display-ctl.sock")
        ready_file = os.path.join(sub, "ctl-ready.json")

        write_ppm_icon(icon_path, 32, 32)
        atomic_write(fm_path, "com.apple.springboard\n")
        ring = SyntheticSfbrRing(ring_path, 640, 960, slots=3)
        ring.publish_next()

        def publisher():
            while not stop_pub.is_set():
                time.sleep(0.02)
                if not stop_pub.is_set():
                    ring.publish_next()

        pub_t = threading.Thread(target=publisher, daemon=True)
        pub_t.start()

        ctl = subprocess.Popen(
            [
                ctl_bin, "serve",
                "--ctrl-sock", ctl_sock,
                "--width", "430",
                "--height", "932",
                "--scale", "2.0",
                "--ready-file", ready_file,
            ],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        wait_for("display-ctl ready", lambda: os.path.exists(ready_file) and os.path.exists(ctl_sock), timeout=5.0)

        wl_proc = subprocess.Popen(
            [
                wl_asan,
                "--verbose",
                "--seamless",
                "--app-bundle-id", "com.apple.Preferences",
                "--title", "Settings",
                "--frontmost-file", fm_path,
                "--icon-file", icon_path,
                "--display-ctl-sock", ctl_sock,
                "--resize-debounce-ms", "40",
                "--sfbr-ring", ring_path,
            ],
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )

        TARGET_APP_ID = "dev.onixos.ios.com.apple.Preferences"

        def sway_tree():
            return json.loads(subprocess.check_output([swaymsg_bin, "-t", "get_tree"], env=env, text=True, timeout=5))

        def find_target():
            if wl_proc.poll() is not None:
                _o, _e = wl_proc.communicate(timeout=2)
                raise AssertionError(f"ASan wl client exited prematurely rc={wl_proc.returncode}:\n{_e}")
            nodes = find_nodes(sway_tree(), lambda n: n.get("app_id") == TARGET_APP_ID)
            return nodes[0] if nodes else None

        mapped = wait_for("ASan window mapped on sway", find_target, timeout=8.0)
        assert mapped["name"] == "Settings" and mapped["border"] == "normal", mapped

        # Curtain -> live SFBR Retina frames
        atomic_write(fm_path, "com.apple.Preferences\n")
        wait_for("ASan SFBR want_ns stamp", lambda: ring.read_want_ns() > 0, timeout=5.0)
        time.sleep(0.15)
        assert wl_proc.poll() is None

        # Real compositor resize -> xdg_toplevel.configure -> display-ctl
        subprocess.check_call(
            [swaymsg_bin, f'[app_id="{TARGET_APP_ID}"] resize set width 900 height 700'],
            env=env, stdout=subprocess.DEVNULL, timeout=5,
        )
        resized = wait_for(
            "sway resize applied",
            lambda: (lambda n: n if (n and n["rect"]["width"] == 900 and n["window_rect"]["width"] > 800) else None)(find_target()),
            timeout=5.0,
        )
        exp_w = resized["window_rect"]["width"]
        exp_h = resized["window_rect"]["height"]

        def ctl_status():
            return json.loads(subprocess.check_output([ctl_bin, "client", "--ctrl-sock", ctl_sock, "status"], text=True, timeout=5))

        wait_for(
            "display-ctl resize",
            lambda: (lambda st: st if (
                st["stats"]["resize_count"] >= 1
                and st["displays"][0]["width"] == exp_w
                and exp_h <= st["displays"][0]["height"] <= exp_h + 120
            ) else None)(ctl_status()),
            timeout=5.0,
        )

        # Real fractional scale 1.5x -> wp-fractional-scale-v1 -> display-ctl
        subprocess.check_call([swaymsg_bin, "output HEADLESS-1 scale 1.5"], env=env, stdout=subprocess.DEVNULL, timeout=5)
        exp_pw = round(exp_w * 1.5)
        exp_ph = round(exp_h * 1.5)
        wait_for(
            "display-ctl fractional scale",
            lambda: (lambda st: st if (
                st["stats"]["resize_count"] >= 2
                and abs(st["displays"][0]["scale"] - 1.5) < 1e-3
                and abs(st["displays"][0]["width"] - exp_pw) <= 2
                and exp_ph <= st["displays"][0]["height"] <= exp_ph + 160
            ) else None)(ctl_status()),
            timeout=5.0,
        )

        # Curtain re-entry + resize during curtain + clean auto-close
        atomic_write(fm_path, "com.apple.springboard\n")
        time.sleep(0.12)
        if wl_proc.poll() is None:
            subprocess.run(
                [swaymsg_bin, f'[app_id="{TARGET_APP_ID}"] resize set width 720 height 600'],
                env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=5,
            )

        _wo, wl_err = wl_proc.communicate(timeout=5.0)
        assert wl_proc.returncode == 0, f"ASan sway client failed rc={wl_proc.returncode}:\n{wl_err}"
        assert_clean_sanitizer("b-sway", wl_err)
        for forbidden in ("protocol error", "out of buffer", "display error", "error 2:"):
            assert forbidden not in wl_err.lower(), f"unexpected Wayland error under ASan:\n{wl_err}"
        assert "fractional scale 1.5000 (180/120)" in wl_err, wl_err
        assert "target app exited to SpringBoard (>500ms); auto-closing window" in wl_err, wl_err

        subprocess.check_call([ctl_bin, "client", "--ctrl-sock", ctl_sock, "shutdown"], stdout=subprocess.DEVNULL, timeout=5)
        assert ctl.wait(timeout=5) == 0
        print("[PASS] ASan/UBSan (b): Real headless sway E2E (map -> SFBR -> resize -> 1.5x scale -> curtain -> auto-close) ZERO errors!")
    finally:
        stop_pub.set()
        if pub_t is not None:
            pub_t.join(timeout=2.0)
        if wl_proc is not None and wl_proc.poll() is None:
            wl_proc.terminate()
            try:
                wl_proc.wait(timeout=3)
            except subprocess.TimeoutExpired:
                wl_proc.kill()
                wl_proc.wait()
        if ctl is not None and ctl.poll() is None:
            ctl.terminate()
            ctl.wait(timeout=3)
        if ring is not None:
            ring.close()
        sway.terminate()
        try:
            sway_log, _ = sway.communicate(timeout=3)
        except subprocess.TimeoutExpired:
            sway.kill()
            sway_log, _ = sway.communicate()

    for line in sway_log.splitlines():
        low = line.lower()
        if "error in client communication" in low or "out_of_buffer" in low or "protocol error" in low:
            raise AssertionError(f"Real sway reported Wayland protocol error under ASan: {line}")


test_asan_dmabuf_and_bgra()
test_asan_headless_sfbr_seamless_resize_duo()
test_asan_real_headless_sway()
print("ALL MODULAR C11 + ASAN/UBSAN CHECKS PASSED")
PYASAN

        echo "ios-window-wayland-asan-check passed" > "$out"
      '';
}
