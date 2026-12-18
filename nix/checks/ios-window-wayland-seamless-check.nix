# SPDX-License-Identifier: Apache-2.0
# Pure-sandbox checks for Seamless Wayland UX inside onix-ios-window-wl
# (Pillars #1, #2, #4, #5, #7):
#   - All 11 real Wayland protocols compiled & verified (passthru.waylandProtocols +
#     runtime JSON protocols_compiled)
#   - App-Only Curtain & Auto-Close on Exit (--seamless, --app-bundle-id,
#     --frontmost-file, --curtain-bg, --auto-close-on-exit, --headless-seamless-test)
#   - Native Shell Identity: --icon-file (PPM P6, PAM P7, ONIXRGBA), --decoration ssd,
#     --activation-token / $XDG_ACTIVATION_TOKEN, --drop-dir, dev.onixos.ios.<BID> app_id
#   - Suspended Zero-CPU idle (want_ns freeze while XDG_TOPLEVEL_STATE_SUSPENDED)
#   - Strict Apache-2.0 License Firewall & Zero-SDL2 on BOTH x86_64-linux & aarch64-linux
{ pkgs, self, system, packages }:

let
  inherit (pkgs) lib;
  expectedProtocols = [
    "xdg-shell"
    "wp-fractional-scale-v1"
    "wp-viewporter"
    "zwp-linux-dmabuf-v1"
    "zwp-text-input-v3"
    "xdg-toplevel-icon-v1"
    "zxdg-decoration-manager-v1"
    "wp-cursor-shape-v1"
    "xdg-activation-v1"
    "zwp-primary-selection-v1"
    "zwp-pointer-gestures-v1"
  ];
in
lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
  ios-window-wayland-seamless-check =
    let
      wlClient = self.lib.mkIosWindowWaylandClient { inherit pkgs; };
    in
    assert lib.assertMsg (wlClient.passthru.waylandProtocols == expectedProtocols)
      "onix: onix-ios-window-wl passthru.waylandProtocols mismatch";
    pkgs.runCommand "onix-darwin-ios-window-wayland-seamless-check"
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

        # 1. Strict Apache-2.0 license + ELF + Zero-SDL2 + Zero x86sim/qemu-vphone firewall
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

        ldd_out="$(ldd "${wlClient}/bin/onix-ios-window-wl")"
        echo "$ldd_out" | grep -q "libwayland-client.so"
        echo "$ldd_out" | grep -q "libxkbcommon.so"
        if echo "$ldd_out" | grep -qi "SDL2"; then
          echo "ERROR: onix-ios-window-wl ldd closure contains SDL2!" >&2
          exit 1
        fi

        # Verify --help advertises all seamless CLI flags
        help_out="$("${wlClient}/bin/onix-ios-window-wl" --help)"
        for flag in \
          --app-bundle-id \
          --frontmost-file \
          --curtain-bg \
          --auto-close-on-exit \
          --no-auto-close-on-exit \
          --icon-file \
          --decoration \
          --activation-token \
          --native-cursor-shape \
          --no-native-cursor-shape \
          --drop-dir \
          --primary-selection \
          --no-primary-selection \
          --seamless \
          --headless-seamless-test; do
          echo "$help_out" | grep -q -- "$flag" || {
            echo "ERROR: --help missing flag $flag" >&2
            exit 1
          }
        done

        # Verify Nix store closure firewall (zero x86sim, zero qemu-vphone, zero SDL2)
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
print(f"[PASS] Closure firewall & zero-SDL2 check passed ({len(lines)} store paths)")
PYFW

        # 2. Functional seamless state machine, icon loader, suspended zero-CPU, and 11-protocol tests
        tmp="$(mktemp -d)"
        trap 'rm -rf "$tmp"' EXIT

        python3 - "${wlClient}/bin/onix-ios-window-wl" "$tmp" <<"PYTEST"
import json
import mmap
import os
import struct
import subprocess
import sys
import threading
import time

wl_bin, tmp = sys.argv[1:3]

ALL_11_PROTOCOLS = [
    "xdg-shell",
    "wp-fractional-scale-v1",
    "wp-viewporter",
    "zwp-linux-dmabuf-v1",
    "zwp-text-input-v3",
    "xdg-toplevel-icon-v1",
    "zxdg-decoration-manager-v1",
    "wp-cursor-shape-v1",
    "xdg-activation-v1",
    "zwp-primary-selection-v1",
    "zwp-pointer-gestures-v1",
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


def atomic_write(path: str, text: str) -> None:
    tmp_p = path + ".tmp"
    with open(tmp_p, "w", encoding="utf-8") as f:
        f.write(text)
    os.replace(tmp_p, path)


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


# =========================================================================
# Test 1: Full App-Only Curtain -> Active App -> Auto-Close + Zero-CPU Idle
#         + PPM icon + SSD decoration + activation token + drop-dir + 11 protos
# =========================================================================
def test_curtain_active_autoclose_sfbr():
    sub = os.path.join(tmp, "t1-curtain")
    os.makedirs(sub, exist_ok=True)
    ring_path = os.path.join(sub, "simfb.ring")
    fm_path = os.path.join(sub, "frontmost")
    icon_path = os.path.join(sub, "app.ppm")
    drop_dir = os.path.join(sub, "drops")
    summary_path = os.path.join(sub, "summary.json")

    write_ppm_icon(icon_path, 32, 32)
    atomic_write(fm_path, "com.apple.springboard\n")

    ring = SyntheticSfbrRing(ring_path, 128, 128, slots=3)
    ring.publish_next()
    stop_ev = threading.Event()

    def publisher():
        while not stop_ev.is_set():
            time.sleep(0.015)
            if not stop_ev.is_set():
                ring.publish_next()

    pub_t = threading.Thread(target=publisher, daemon=True)
    pub_t.start()

    try:
        proc = subprocess.Popen(
            [
                wl_bin,
                "--seamless",
                "--sfbr-ring", ring_path,
                "--app-bundle-id", "com.apple.Preferences",
                "--frontmost-file", fm_path,
                "--curtain-bg", "1e1e2e",
                "--icon-file", icon_path,
                "--decoration", "ssd",
                "--activation-token", "tok-wayland-activate-123",
                "--drop-dir", drop_dir,
                "--headless-seamless-test",
                "--summary-file", summary_path,
            ],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )

        # Phase 1: SpringBoard frontmost -> curtain suppresses frames
        time.sleep(0.14)
        assert proc.poll() is None, "window exited prematurely while on SpringBoard curtain"

        # Phase 2: Target app becomes frontmost -> live frames rendered + suspended pause verified
        atomic_write(fm_path, "com.apple.Preferences\n")
        time.sleep(0.16)
        assert proc.poll() is None, "window exited prematurely while target app was active"

        # Phase 3: Target app exits back to SpringBoard -> auto-close triggers after >500ms grace
        atomic_write(fm_path, "com.apple.springboard\n")
        _out, err = proc.communicate(timeout=10)
        assert proc.returncode == 0, f"headless seamless test failed (rc={proc.returncode}): {err}"

        s = json.load(open(summary_path, "r", encoding="utf-8"))
        assert s["ok"] is True, s
        assert s["client"] == "onix-ios-window-wl", s
        assert s["zero_sdl2"] is True, s
        assert s["protocols_compiled"] == ALL_11_PROTOCOLS, s
        for cap in (
            "toplevel_icon_supported",
            "ssd_decoration_supported",
            "cursor_shape_supported",
            "xdg_activation_supported",
            "primary_selection_supported",
            "pointer_gestures_supported",
            "axis_value120_supported",
            "vsync_frame_pacing_supported",
            "suspended_zero_cpu_supported",
            "suspended_zero_cpu_verified",
        ):
            assert s[cap] is True, f"capability {cap} not true: {s}"

        assert s["suspended_want_stamps_delta"] == 0, s
        assert s["want_stamps"] >= 2 and ring.read_want_ns() > 0, s
        assert s["app_curtain_mode"] is True, s
        assert s["curtain_rendered"] is True, s
        assert s["curtain_bg"] == "1e1e2e", s
        assert s["curtain_frames_suppressed"] >= 2, s
        assert s["live_frames_rendered"] >= 1, s
        assert s["auto_close_on_exit"] is True, s
        assert s["auto_closed_on_exit"] is True, s
        assert s["decoration_mode"] == "ssd", s
        assert s["seamless"] is True, s
        assert s["native_cursor_shape"] is True, s
        assert s["primary_selection"] is True, s
        assert s["activation_token_configured"] is True, s
        assert s["icon_loaded"] is True and s["icon_width"] == 32 and s["icon_height"] == 32, s
        assert s["app_bundle_id"] == "com.apple.Preferences", s
        assert s["app_id"] == "dev.onixos.ios.com.apple.Preferences", s
        assert s["dnd_drop_dir"] == drop_dir, s
        print(
            f"[PASS] Test 1 (curtain->active->auto-close + zero-CPU suspended + 11 protocols): "
            f"suppressed={s['curtain_frames_suppressed']}, live={s['live_frames_rendered']}, "
            f"app_id={s['app_id']}"
        )
    finally:
        stop_ev.set()
        pub_t.join(timeout=2.0)
        ring.close()


# =========================================================================
# Test 2: PAM P7 & ONIXRGBA icon loaders, --app-id override, $XDG_ACTIVATION_TOKEN,
#         --decoration csd/auto, --curtain-bg #24273a, --no-primary-selection
# =========================================================================
def test_icon_formats_and_flag_overrides():
    sub = os.path.join(tmp, "t2-icons")
    os.makedirs(sub, exist_ok=True)
    pam_path = os.path.join(sub, "icon.pam")
    rgba_path = os.path.join(sub, "icon.onixrgba")
    sum_pam = os.path.join(sub, "pam.json")
    sum_rgba = os.path.join(sub, "rgba.json")

    write_pam_icon(pam_path, 24, 24)
    write_onixrgba_icon(rgba_path, 16, 16)

    env = os.environ.copy()
    env["XDG_ACTIVATION_TOKEN"] = "env-xdg-token-999"
    res1 = subprocess.run(
        [
            wl_bin,
            "--app-bundle-id", "com.apple.mobilenotes",
            "--icon-file", pam_path,
            "--curtain-bg", "#24273a",
            "--decoration", "csd",
            "--no-primary-selection",
            "--no-native-cursor-shape",
            "--headless-seamless-test",
            "--summary-file", sum_pam,
        ],
        env=env,
        capture_output=True,
        text=True,
        timeout=10,
    )
    assert res1.returncode == 0, res1.stderr
    s1 = json.load(open(sum_pam, "r", encoding="utf-8"))
    assert s1["ok"] is True, s1
    assert s1["icon_loaded"] is True and s1["icon_width"] == 24 and s1["icon_height"] == 24, s1
    assert s1["app_id"] == "dev.onixos.ios.com.apple.mobilenotes", s1
    assert s1["curtain_bg"] == "24273a", s1
    assert s1["decoration_mode"] == "csd", s1
    assert s1["activation_token_configured"] is True, s1
    assert s1["primary_selection"] is False and s1["native_cursor_shape"] is False, s1

    # Explicit --app-id overrides default dev.onixos.ios.<BID>, and --splash-icon fallback works
    res2 = subprocess.run(
        [
            wl_bin,
            "--app-bundle-id", "com.apple.Preferences",
            "--app-id", "custom.override.appid",
            "--splash-icon", rgba_path,
            "--decoration", "auto",
            "--headless-seamless-test",
            "--summary-file", sum_rgba,
        ],
        capture_output=True,
        text=True,
        timeout=10,
    )
    assert res2.returncode == 0, res2.stderr
    s2 = json.load(open(sum_rgba, "r", encoding="utf-8"))
    assert s2["ok"] is True, s2
    assert s2["icon_loaded"] is True and s2["icon_width"] == 16 and s2["icon_height"] == 16, s2
    assert s2["app_id"] == "custom.override.appid", s2
    assert s2["decoration_mode"] == "auto", s2
    assert s2["protocols_compiled"] == ALL_11_PROTOCOLS, s2
    print("[PASS] Test 2 (PAM P7 + ONIXRGBA icons, --app-id override, $XDG_ACTIVATION_TOKEN, decoration modes)")


test_curtain_active_autoclose_sfbr()
test_icon_formats_and_flag_overrides()
print("ALL SEAMLESS WAYLAND CHECKS PASSED")
PYTEST

        echo "ios-window-wayland-seamless-check passed" > "$out"
      '';
}
