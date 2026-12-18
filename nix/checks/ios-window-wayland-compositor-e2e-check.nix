# SPDX-License-Identifier: Apache-2.0
# Live Proof #1A: Real Headless Wayland Compositor E2E CI Check.
#
# Boots a real headless wlroots/sway Wayland compositor inside the Nix sandbox
# (WLR_BACKENDS=headless WLR_RENDERER=pixman WLR_LIBINPUT_NO_DEVICES=1) and
# launches `onix-ios-window-wl` connected to the REAL WAYLAND_DISPLAY (NOT
# --headless-verify!) with a live SFBR v3 BGRA ring, live `onix-ios-display-ctl`,
# `--frontmost-file`, and real PPM P6 `--icon-file`.
#
# Verifies end-to-end against real wlroots/sway:
#   1. Window maps with app_id == "dev.onixos.ios.com.apple.Preferences",
#      title == "Settings", SSD border ("normal") via zxdg-decoration-manager-v1.
#   2. Real compositor globals bind cleanly (wp-fractional-scale-v1, wp-viewporter,
#      zwp-text-input-v3, zxdg-decoration-manager-v1, xdg-activation-v1,
#      zwp-primary-selection-v1, wl_data_device) with zero Wayland protocol errors.
#   3. Curtain (SpringBoard) -> Live Retina BGRA SFBR frames transition with active
#      SFBR want_ns demand stamping and real wl_shm buffer commits.
#   4. Real compositor resize (`swaymsg resize set width 900 height 700`) ->
#      real xdg_toplevel.configure -> live `onix-ios-display-ctl` resize.
#   5. Real compositor fractional HiDPI scale (`swaymsg output HEADLESS-1 scale 1.5`)
#      -> real wp_fractional_scale_v1.preferred_scale -> scaled physical pixel
#      `onix-ios-display-ctl` resize.
#   6. Curtain re-entry + resize during curtain (regression test for
#      wp_viewport::error::out_of_buffer) + App-Only Auto-Close on Exit ->
#      clean unmap from `swaymsg -t get_tree` and exit code 0 within 3s.
#   7. Strict Apache-2.0 License Firewall & Zero-SDL2 closure check on
#      `onix-ios-window-wl` (sway-unwrapped is strictly a check-time runner).
{ pkgs, self, system, packages }:

let
  inherit (pkgs) lib;
in
lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
  ios-window-wayland-compositor-e2e-check =
    let
      wlClient = self.lib.mkIosWindowWaylandClient { inherit pkgs; };
      displayCtl =
        packages.onix-ios-display-ctl
          or (import ../packages/onix-ios-display-ctl.nix { inherit pkgs system; }).onix-ios-display-ctl;
      swayPkg = pkgs.sway-unwrapped;
      fontsConf = pkgs.makeFontsConf {
        fontDirectories = [ pkgs.dejavu_fonts ];
      };
    in
    pkgs.runCommand "onix-darwin-ios-window-wayland-compositor-e2e-check"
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

        # 1. Strict Apache-2.0 License Firewall & Zero-SDL2 on onix-ios-window-wl
        test "${wlClient.meta.license.spdxId}" = "Apache-2.0"
        test -x "${wlClient}/bin/onix-ios-window-wl"
        test -x "${displayCtl}/bin/onix-ios-display-ctl"
        test -x "${swayPkg}/bin/sway"
        test -x "${swayPkg}/bin/swaymsg"
        file "${wlClient}/bin/onix-ios-window-wl" | grep -q "ELF 64-bit"
        "${wlClient}/bin/onix-ios-window-wl" --help | grep -q -- "--stretch"
        "${wlClient}/bin/onix-ios-window-wl" --help | grep -q -- "--no-stretch"

        readelf_out="$(readelf -d "${wlClient}/bin/onix-ios-window-wl")"
        echo "$readelf_out" | grep -q "libwayland-client.so"
        echo "$readelf_out" | grep -q "libxkbcommon.so"
        if echo "$readelf_out" | grep -qi "SDL2"; then
          echo "ERROR: onix-ios-window-wl unexpectedly links SDL2!" >&2
          exit 1
        fi
        if echo "$readelf_out" | grep -qi "libX11"; then
          echo "ERROR: onix-ios-window-wl unexpectedly links libX11!" >&2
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
print(f"[PASS] Closure firewall & zero-SDL2 verified ({len(lines)} store paths)")
PYFW

        # 2. Real Headless Wayland Compositor E2E (sway-unwrapped + pixman)
        tmp="$(mktemp -d)"
        trap 'rm -rf "$tmp"' EXIT

        export FONTCONFIG_FILE="${fontsConf}"

        python3 - \
          "${swayPkg}/bin/sway" \
          "${swayPkg}/bin/swaymsg" \
          "${wlClient}/bin/onix-ios-window-wl" \
          "${displayCtl}/bin/onix-ios-display-ctl" \
          "$tmp" <<"PYE2E"
import json
import mmap
import os
import re
import socket
import struct
import subprocess
import sys
import threading
import time

sway_bin, swaymsg_bin, wl_bin, ctl_bin, tmp = sys.argv[1:6]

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


def make_bgra_frame(w: int, h: int, seed: int) -> bytes:
    # Fast distinct BGRA frame per sequence number (distinct across rows & frames)
    row = bytearray(w * 4)
    for x in range(w):
        row[x * 4 + 0] = (x * 3 + seed * 11) & 0xFF
        row[x * 4 + 1] = ((x ^ seed) * 5 + seed * 17) & 0xFF
        row[x * 4 + 2] = (x + seed * 29) & 0xFF
        row[x * 4 + 3] = 0xFF
    out = bytearray(w * h * 4)
    row_bytes = w * 4
    for y in range(h):
        # Vary first pixel of each row so every row is distinct too
        off = y * row_bytes
        out[off : off + row_bytes] = row
        out[off + 1] = (y * 7 + seed * 13) & 0xFF
    return bytes(out)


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


def find_nodes(node: dict, pred) -> list:
    res = []
    if pred(node):
        res.append(node)
    for key in ("nodes", "floating_nodes"):
        for ch in node.get(key, []):
            res.extend(find_nodes(ch, pred))
    return res


def sway_tree(env: dict) -> dict:
    out = subprocess.check_output([swaymsg_bin, "-t", "get_tree"], env=env, text=True, timeout=5)
    return json.loads(out)


def sway_cmd(env: dict, cmd: str) -> None:
    subprocess.check_call([swaymsg_bin, cmd], env=env, stdout=subprocess.DEVNULL, timeout=5)


def ctl_status(sock_path: str) -> dict:
    out = subprocess.check_output(
        [ctl_bin, "client", "--ctrl-sock", sock_path, "status"], text=True, timeout=5
    )
    return json.loads(out)


def wait_for(desc: str, pred, timeout: float = 5.0, interval: float = 0.04):
    deadline = time.monotonic() + timeout
    last_val = None
    while time.monotonic() < deadline:
        last_val = pred()
        if last_val:
            return last_val
        time.sleep(interval)
    raise AssertionError(f"timed out waiting for {desc} (last={last_val!r})")


rt_dir = os.path.join(tmp, "xdg-runtime")
os.makedirs(rt_dir, mode=0o700, exist_ok=True)
cfg_path = os.path.join(tmp, "sway.cfg")
with open(cfg_path, "w", encoding="utf-8") as f:
    f.write("xwayland disable\n")
    f.write("output HEADLESS-1 resolution 1600x1000\n")
    f.write("default_border normal\n")
    f.write('for_window [app_id="dev.onixos.ios.*"] floating enable\n')

env = os.environ.copy()
env.update({
    "HOME": tmp,
    "XDG_RUNTIME_DIR": rt_dir,
    "WLR_BACKENDS": "headless",
    "WLR_RENDERER": "pixman",
    "WLR_LIBINPUT_NO_DEVICES": "1",
    "WLR_NO_HARDWARE_CURSORS": "1",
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
pub_thread = None
hid_srv = None
hid_thread = None
vptr_sock = None

try:
    def find_sway_sockets():
        if sway.poll() is not None:
            raise AssertionError(f"sway exited prematurely with rc={sway.returncode}")
        wl_sock = None
        ipc_sock = None
        for fn in os.listdir(rt_dir):
            if fn.startswith("wayland-") and not fn.endswith(".lock"):
                wl_sock = fn
            if fn.startswith("sway-ipc.") and fn.endswith(".sock"):
                ipc_sock = os.path.join(rt_dir, fn)
        return (wl_sock, ipc_sock) if (wl_sock and ipc_sock) else None

    wl_sock, ipc_sock = wait_for("sway wayland + ipc sockets", find_sway_sockets, timeout=8.0)
    env["WAYLAND_DISPLAY"] = wl_sock
    env["SWAYSOCK"] = ipc_sock

    sway_ver = json.loads(
        subprocess.check_output([swaymsg_bin, "-t", "get_version"], env=env, text=True, timeout=5)
    )
    print(f"[PASS] Real headless compositor booted: {sway_ver['variant']} {sway_ver['human_readable']} on {wl_sock}")

    # Attach a real zwlr_virtual_pointer_v1 on seat0 so headless sway advertises
    # WL_SEAT_CAPABILITY_POINTER and delivers real wl_pointer enter/motion/button events.
    vptr_sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    vptr_sock.connect(os.path.join(rt_dir, wl_sock))

    def _wl_send(obj_id: int, op: int, payload: bytes = b"") -> None:
        vptr_sock.sendall(struct.pack("<II", obj_id, ((len(payload) + 8) << 16) | op) + payload)

    _wl_send(1, 1, struct.pack("<I", 2))  # wl_display.get_registry -> 2
    _wl_send(1, 0, struct.pack("<I", 3))  # wl_display.sync -> 3
    vpm_name = None
    _buf = b""
    while True:
        _buf += vptr_sock.recv(4096)
        _done = False
        while len(_buf) >= 8:
            _obj, _sz_op = struct.unpack_from("<II", _buf, 0)
            _sz, _op = _sz_op >> 16, _sz_op & 0xFFFF
            if len(_buf) < _sz:
                break
            _body = _buf[8:_sz]
            _buf = _buf[_sz:]
            if _obj == 2 and _op == 0:
                _name, _slen = struct.unpack_from("<II", _body, 0)
                if _body[8 : 8 + _slen - 1].decode("utf-8", errors="replace") == "zwlr_virtual_pointer_manager_v1":
                    vpm_name = _name
            elif _obj == 3 and _op == 0:
                _done = True
        if _done:
            break
    assert vpm_name is not None, "sway did not advertise zwlr_virtual_pointer_manager_v1"
    _iface = b"zwlr_virtual_pointer_manager_v1\0"
    _pad = (-len(_iface)) & 3
    _wl_send(2, 0, struct.pack("<II", vpm_name, len(_iface)) + _iface + (b"\0" * _pad) + struct.pack("<II", 1, 4))
    _wl_send(4, 0, struct.pack("<II", 0, 5))  # create_virtual_pointer(NULL, 5)
    _wl_send(1, 0, struct.pack("<I", 6))
    wait_for(
        "seat0 WL_SEAT_CAPABILITY_POINTER",
        lambda: any(
            (st.get("capabilities", 0) & 1) != 0
            for st in json.loads(subprocess.check_output([swaymsg_bin, "-t", "get_seats"], env=env, text=True, timeout=5))
        ),
        timeout=3.0,
    )

    # Start live SFBR v3 ring (Retina-scale 640x960 > initial 430x932 window)
    ring_path = os.path.join(tmp, "simfb.ring")
    fm_path = os.path.join(tmp, "frontmost")
    icon_path = os.path.join(tmp, "settings.ppm")
    ctl_sock = os.path.join(tmp, "display-ctl.sock")
    hid_sock = os.path.join(tmp, "simhid.sock")
    ready_file = os.path.join(tmp, "display-ctl-ready.json")

    hid_lines = []
    hid_lock = threading.Lock()
    hid_srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    hid_srv.bind(hid_sock)
    hid_srv.listen(4)
    hid_srv.settimeout(0.1)

    def hid_accept_loop():
        while not stop_pub.is_set():
            try:
                conn, _ = hid_srv.accept()
            except socket.timeout:
                continue
            except OSError:
                break
            conn.settimeout(0.1)
            buf = b""
            while not stop_pub.is_set():
                try:
                    chunk = conn.recv(4096)
                except socket.timeout:
                    continue
                except OSError:
                    break
                if not chunk:
                    break
                buf += chunk
                while b"\n" in buf:
                    line, buf = buf.split(b"\n", 1)
                    with hid_lock:
                        hid_lines.append(line.decode("utf-8", errors="replace").strip())
            conn.close()

    hid_thread = threading.Thread(target=hid_accept_loop, daemon=True)
    hid_thread.start()

    write_ppm_icon(icon_path, 32, 32)
    # Start on SpringBoard so App-Only Curtain maps first!
    atomic_write(fm_path, "com.apple.springboard\n")

    ring = SyntheticSfbrRing(ring_path, 640, 960, slots=3)
    ring.publish_next()

    def publisher():
        while not stop_pub.is_set():
            time.sleep(0.02)
            if not stop_pub.is_set():
                ring.publish_next()

    pub_thread = threading.Thread(target=publisher, daemon=True)
    pub_thread.start()

    # Start live onix-ios-display-ctl serve daemon
    ctl = subprocess.Popen(
        [
            ctl_bin,
            "serve",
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
    wait_for(
        "onix-ios-display-ctl ready",
        lambda: os.path.exists(ready_file) and os.path.exists(ctl_sock),
        timeout=5.0,
    )

    # Launch onix-ios-window-wl connected to REAL WAYLAND_DISPLAY (NO --headless-verify!)
    wl_proc = subprocess.Popen(
        [
            wl_bin,
            "--verbose",
            "--seamless",
            "--app-bundle-id", "com.apple.Preferences",
            "--title", "Settings",
            "--frontmost-file", fm_path,
            "--icon-file", icon_path,
            "--hid-sock", hid_sock,
            "--auto-orientation",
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

    def find_target():
        if wl_proc.poll() is not None:
            _o, _e = wl_proc.communicate(timeout=2)
            raise AssertionError(f"onix-ios-window-wl exited prematurely rc={wl_proc.returncode}: {_e}")
        nodes = find_nodes(sway_tree(env), lambda n: n.get("app_id") == TARGET_APP_ID)
        return nodes[0] if nodes else None

    mapped = wait_for("window mapped on sway", find_target, timeout=5.0)
    assert mapped["app_id"] == TARGET_APP_ID, mapped
    assert mapped["name"] == "Settings", mapped
    assert mapped["visible"] is True, mapped
    assert mapped["border"] == "normal", f"expected SSD border='normal', got {mapped['border']}"
    assert mapped["window_rect"]["width"] == 430 and mapped["window_rect"]["height"] == 932, mapped
    print(
        f"[PASS] Window mapped on real sway: app_id={mapped['app_id']} title={mapped['name']!r} "
        f"border={mapped['border']} window_rect={mapped['window_rect']['width']}x{mapped['window_rect']['height']}"
    )

    # Transition curtain -> live Retina BGRA SFBR frames
    atomic_write(fm_path, "com.apple.Preferences\n")
    want_ns = wait_for("SFBR want_ns demand stamp", lambda: ring.read_want_ns() > 0, timeout=3.0)
    time.sleep(0.15)
    assert wl_proc.poll() is None, "window exited while presenting live Retina BGRA frames"
    print(f"[PASS] Live Retina 640x960 BGRA wl_shm frames streaming on real compositor (seq={ring.seq}, want_ns={ring.read_want_ns()})")

    # Trigger REAL compositor resize via swaymsg -> xdg_toplevel.configure -> display-ctl
    sway_cmd(env, f'[app_id="{TARGET_APP_ID}"] resize set width 900 height 700')

    def check_resized():
        node = find_target()
        if node and node["rect"]["width"] == 900 and node["window_rect"]["width"] > 800:
            return node
        return None

    resized = wait_for("sway resize applied", check_resized, timeout=3.0)
    exp_w = resized["window_rect"]["width"]
    exp_h = resized["window_rect"]["height"]

    def check_ctl_resized():
        st = ctl_status(ctl_sock)
        d0 = st["displays"][0]
        # --seamless enables --trim-chrome, so display-ctl requests height expanded by
        # the top+bottom chrome trim so the visible cropped viewport matches exp_w x exp_h
        # with zero letterbox bars.
        if (
            st["stats"]["resize_count"] >= 1
            and d0["width"] == exp_w
            and exp_h <= d0["height"] <= exp_h + 120
        ):
            return st
        return None

    st1 = wait_for("onix-ios-display-ctl resize after swaymsg resize", check_ctl_resized, timeout=3.0)
    assert st1["displays"][0]["orientation"] == "landscapeLeft", st1
    print(
        f"[PASS] Real xdg_toplevel.configure resize -> display-ctl: "
        f"sway rect={resized['rect']['width']}x{resized['rect']['height']} -> "
        f"window_rect={exp_w}x{exp_h} -> display-ctl={st1['displays'][0]['width']}x{st1['displays'][0]['height']} "
        f"(resize_count={st1['stats']['resize_count']})"
    )

    # Inject a REAL Wayland pointer click into the top-left quadrant of the landscape window
    # to verify wl_surface_to_content_norm + UI-oriented simhid_remap_pointer_point (NO 270 deg double-rotation!)
    time.sleep(0.15)
    surf_x = resized["rect"]["x"] + resized["window_rect"]["x"]
    surf_y = resized["rect"]["y"] + resized["window_rect"]["y"]
    click_x = int(surf_x + exp_w * 0.20)
    click_y = int(surf_y + exp_h * 0.25)
    sway_cmd(env, f"seat - cursor set {click_x} {click_y}")
    time.sleep(0.05)
    sway_cmd(env, "seat - cursor press button1")
    time.sleep(0.05)
    sway_cmd(env, "seat - cursor release button1")
    ptr_hit = wait_for(
        "landscape pointer at + button events on simhid.sock",
        lambda: (
            any(l.startswith("pointer at ") for l in hid_lines)
            and "pointer button down" in hid_lines
            and "pointer button up" in hid_lines
        ),
        timeout=3.0,
    )
    assert ptr_hit
    ptr_lines = [l for l in hid_lines if l.startswith("pointer at ")]
    px, py = [float(tok) for tok in ptr_lines[-1].split()[2:4]]
    assert 0.05 <= px <= 0.35 and 0.10 <= py <= 0.40, (
        f"landscape pointer click landed in wrong quadrant (double-rotated?): ({px:.4f}, {py:.4f}) from {ptr_lines}"
    )
    print(f"[PASS] Real Wayland pointer click in landscape mode: ({px:.4f}, {py:.4f}) + button down/up (no 270 deg double-rotation)")

    # Trigger REAL fractional HiDPI scale change (wp-fractional-scale-v1 -> 1.5x)
    sway_cmd(env, "output HEADLESS-1 scale 1.5")
    exp_phys_w = round(exp_w * 1.5)
    exp_phys_h = round(exp_h * 1.5)

    def check_ctl_scaled():
        st = ctl_status(ctl_sock)
        d0 = st["displays"][0]
        if (
            st["stats"]["resize_count"] >= 2
            and abs(d0["scale"] - 1.5) < 1e-3
            and abs(d0["width"] - exp_phys_w) <= 2
            and exp_phys_h <= d0["height"] <= exp_phys_h + 160
        ):
            return st
        return None

    st2 = wait_for("onix-ios-display-ctl fractional 1.5x scale resize", check_ctl_scaled, timeout=3.0)
    print(
        f"[PASS] Real wp-fractional-scale-v1 (1.5x) -> display-ctl: "
        f"{st2['displays'][0]['width']}x{st2['displays'][0]['height']}@{st2['displays'][0]['scale']} "
        f"(resize_count={st2['stats']['resize_count']})"
    )

    # Resize back to portrait to verify dynamic auto-orientation round-trip (landscapeLeft -> portrait)
    sway_cmd(env, f'[app_id="{TARGET_APP_ID}"] resize set width 430 height 860')
    wait_for(
        "simhid orientation landscapeLeft + portrait",
        lambda: (
            "orientation landscapeLeft" in hid_lines
            and "orientation portrait" in hid_lines
        ),
        timeout=3.0,
    )
    time.sleep(0.12)
    print(f"[PASS] Dynamic --auto-orientation round-trip on real sway: hid={hid_lines}")

    # Test App-Only Curtain re-entry + resize during curtain (regression test for
    # wp_viewport::error::out_of_buffer) + Auto-Close on Exit within 3s!
    atomic_write(fm_path, "com.apple.springboard\n")
    time.sleep(0.12)
    # Trigger a real compositor resize while curtain buffer is active during the 500ms grace period
    if wl_proc.poll() is None:
        subprocess.run(
            [swaymsg_bin, f'[app_id="{TARGET_APP_ID}"] resize set width 720 height 600'],
            env=env,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            timeout=5,
        )

    t0 = time.monotonic()
    wl_out, wl_err = wl_proc.communicate(timeout=3.0)
    close_elapsed = time.monotonic() - t0
    assert wl_proc.returncode == 0, f"expected clean exit code 0, got rc={wl_proc.returncode}:\n{wl_err}"

    # Verify window is completely unmapped from the real compositor tree
    wait_for(
        "window unmapped from sway tree",
        lambda: len(find_nodes(sway_tree(env), lambda n: n.get("app_id") == TARGET_APP_ID)) == 0,
        timeout=2.0,
    )

    # Verify bound real compositor globals & zero protocol errors in client stderr
    for expected_token in (
        "decoration configured mode=ssd",
        "frac_scale=yes",
        "viewporter=yes",
        "text_input_v3=yes",
        "dnd=yes",
        "ssd=yes",
        "activation=yes",
        "primary_sel=yes",
        "fractional scale 1.5000 (180/120)",
        "target app exited to SpringBoard (>500ms); auto-closing window",
    ):
        assert expected_token in wl_err, f"missing expected log token {expected_token!r} in stderr:\n{wl_err}"
    for forbidden in ("protocol error", "out of buffer", "display error", "error 2:"):
        assert forbidden not in wl_err.lower(), f"unexpected Wayland error in client stderr:\n{wl_err}"

    # Verify zero-stretch aspect-fit canvas AND dynamic 270 deg landscape buffer rotation
    present_re = re.compile(
        r"present frame=(\d+)x(\d+) canvas=(\d+)x(\d+) win=(\d+)x(\d+) "
        r"content=\(([\d.]+),([\d.]+) ([\d.]+)x([\d.]+)\) stretch=no"
    )
    presents = [
        tuple(int(m.group(i)) for i in range(1, 7)) + tuple(float(m.group(i)) for i in range(7, 11))
        for m in present_re.finditer(wl_err)
    ]
    assert len(presents) >= 2, f"expected >=2 aspect-fit present transitions, got {presents}:\n{wl_err}"
    saw_portrait_frame = False
    saw_landscape_frame = False
    for fw, fh, cw, ch, ww, wh, cx0, cy0, cwn, chn in presents:
        canvas_aspect = cw / ch
        win_aspect = ww / wh
        ratio = max(canvas_aspect / win_aspect, win_aspect / canvas_aspect)
        assert ratio <= 1.02, f"stretched canvas! frame={fw}x{fh} canvas={cw}x{ch} win={ww}x{wh} ratio={ratio:.4f}"
        assert 0.0 <= cx0 < 1.0 and 0.0 <= cy0 < 1.0 and 0.0 < cwn <= 1.0 and 0.0 < chn <= 1.0
        if fh > fw:
            saw_portrait_frame = True
        if fw > fh:
            saw_landscape_frame = True
    assert saw_portrait_frame and saw_landscape_frame, (
        f"expected both portrait (fw<fh) and auto-rotated landscape (fw>fh) frames, got {presents}"
    )
    print(f"[PASS] Zero-stretch aspect-fit + dynamic 270 deg auto-rotation verified across {len(presents)} geometries")

    print(
        f"[PASS] App-Only Curtain + resize-during-curtain + Auto-Close cleanly unmapped and exited rc=0 "
        f"in {close_elapsed:.2f}s"
    )

    # Shut down display-ctl cleanly
    subprocess.check_call(
        [ctl_bin, "client", "--ctrl-sock", ctl_sock, "shutdown"],
        stdout=subprocess.DEVNULL,
        timeout=5,
    )
    assert ctl.wait(timeout=5) == 0

finally:
    stop_pub.set()
    if pub_thread is not None:
        pub_thread.join(timeout=2.0)
    if hid_srv is not None:
        try:
            hid_srv.close()
        except OSError:
            pass
    if hid_thread is not None:
        hid_thread.join(timeout=2.0)
    if vptr_sock is not None:
        try:
            vptr_sock.close()
        except OSError:
            pass
    if wl_proc is not None and wl_proc.poll() is None:
        wl_proc.terminate()
        try:
            wl_proc.wait(timeout=3)
        except subprocess.TimeoutExpired:
            wl_proc.kill()
            wl_proc.wait()
    if ctl is not None and ctl.poll() is None:
        ctl.terminate()
        try:
            ctl.wait(timeout=3)
        except subprocess.TimeoutExpired:
            ctl.kill()
            ctl.wait()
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
        raise AssertionError(f"Real sway compositor reported Wayland protocol error: {line}")

print("ALL REAL WAYLAND COMPOSITOR E2E CHECKS PASSED")
PYE2E

        echo "ios-window-wayland-compositor-e2e-check passed" > "$out"
      '';
}
