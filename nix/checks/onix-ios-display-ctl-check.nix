# SPDX-License-Identifier: Apache-2.0
# Pure-sandbox checks for Item #3A: Simulator-Side simfb Multi-Display & Live
# Arbitrary Resize Patch + Host Control Daemon (`onix-ios-display-ctl`):
#   1. Apache-2.0 closure firewall (zero x86sim/qemu-vphone store refs)
#   2. Strict C11 compilation (`gcc -std=c11 -Wall -Wextra -Werror`) & self-tests
#      of `simfb_ctrl.c`
#   3. Live `onix-ios-display-ctl serve` + `--synthetic-sfbr` + `--hid-sock`:
#      - Atomic SFBR v3 ring recreate on `client resize` (new inode, 800x500)
#      - Verified live with both `onix-ios-window --sfbr-ring` and a persistent
#        auto-remapping SFBR v3 reader
#      - `orientation landscapeLeft` / `orientation portrait` emitted on `simhid.sock`
#      - Multi-display `client add` / `client list` / `client remove` lifecycle
#   4. Proxy mode (`--simfb-backend-sock`) forwarding to mock patched `simfb`
#   5. Closed-loop end-to-end `onix-x86sim-surface-bridge --dynamic-resize
#      --simfb-ctrl-sock` driving `onix-ios-display-ctl` -> atomic SFBR resize
#      -> bridge auto-remapping and streaming resized BGRA frames!
{ pkgs, self, system, packages }:

let
  inherit (pkgs) lib;
in
lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
  onix-ios-display-ctl-check =
    let
      displayCtl =
        packages.onix-ios-display-ctl
          or (import ../packages/onix-ios-display-ctl.nix { inherit pkgs system; }).onix-ios-display-ctl;
      iosWindow = packages.onix-ios-window or null;
      bridge = packages.onix-x86sim-surface-bridge or null;
    in
    pkgs.runCommand "onix-darwin-onix-ios-display-ctl-check"
      {
        nativeBuildInputs = [
          pkgs.gcc
          pkgs.gnupatch
          pkgs.jq
          pkgs.llvmPackages_20.clang-unwrapped
          pkgs.llvmPackages_20.lld
          pkgs.python3
        ];
        exportReferencesGraph = [
          "display-ctl-refs"
          displayCtl
        ];
      }
      ''
        set -euo pipefail

        # 1. Apache-2.0 closure firewall & installed layout checks
        test "${displayCtl.meta.license.spdxId}" = "Apache-2.0"
        test -x "${displayCtl}/bin/onix-ios-display-ctl"
        test -f "${displayCtl}/share/onix-ios-display-ctl/simfb_ctrl.h"
        test -f "${displayCtl}/share/onix-ios-display-ctl/simfb_ctrl.c"
        test -f "${displayCtl}/share/onix-ios-display-ctl/patches/simfb-multidisplay-resize.patch"
        test -f "${displayCtl}/share/onix-ios-display-ctl/simfb-sdk-stub/include/CoreFoundation/CoreFoundation.h"
        test -f "${displayCtl}/share/onix-ios-display-ctl/simfb-sdk-stub/tbd/CoreFoundation.tbd"
        test -f "${displayCtl}/share/onix-ios-display-ctl/simfb-sdk-stub/tbd/libSystem.B.tbd"

        grep -Fq "SPDX-License-Identifier: Apache-2.0" \
          "${displayCtl}/share/onix-ios-display-ctl/simfb_ctrl.c"
        grep -Fq "SPDX-License-Identifier: GPL-3.0-or-later" \
          "${displayCtl}/share/onix-ios-display-ctl/patches/simfb-multidisplay-resize.patch"
        grep -Fq "SIMFB_CTRL_SOCK" \
          "${displayCtl}/share/onix-ios-display-ctl/patches/simfb-multidisplay-resize.patch"
        grep -Fq "SFBConnectionSetDisplayUpdatedHandler" \
          "${displayCtl}/share/onix-ios-display-ctl/patches/simfb-multidisplay-resize.patch"
        grep -Fq "notify_display_disconnected" \
          "${displayCtl}/share/onix-ios-display-ctl/patches/simfb-multidisplay-resize.patch"

        python3 - "${displayCtl}" display-ctl-refs <<"PYFW"
import sys

out_path, graph_path = sys.argv[1:3]
lines = [l.strip() for l in open(graph_path, "r", encoding="utf-8") if l.strip().startswith("/nix/store/")]
for sp in lines:
    if sp == out_path:
        continue
    low = sp.lower()
    assert "x86sim" not in low, f"LICENSE FIREWALL VIOLATION: onix-ios-display-ctl closure references {sp}"
    assert "qemu-vphone" not in low and "vphone" not in low, (
        f"LICENSE FIREWALL VIOLATION: onix-ios-display-ctl closure references {sp}"
    )
    assert "clang" not in low and "llvm" not in low and "lld-" not in low, (
        f"CLOSURE BLOAT VIOLATION: onix-ios-display-ctl runtime closure references toolchain {sp}"
    )
print(f"[PASS] Apache-2.0 closure firewall & zero-LLVM closure verified for {out_path} ({len(lines)} store paths)")
PYFW

        tmp="$(mktemp -d)"
        trap 'rm -rf "$tmp"' EXIT

        # 2. Compile simfb_ctrl.c with strict C11 flags and run self-tests
        cp "${displayCtl}/share/onix-ios-display-ctl/simfb_ctrl.h" "$tmp/simfb_ctrl.h"
        cp "${displayCtl}/share/onix-ios-display-ctl/simfb_ctrl.c" "$tmp/simfb_ctrl.c"
        gcc -std=c11 -Wall -Wextra -Werror -c "$tmp/simfb_ctrl.c" -o "$tmp/simfb_ctrl.o"
        gcc -std=c11 -Wall -Wextra -Werror -DSIMFB_CTRL_SELFTEST "$tmp/simfb_ctrl.c" \
          -lm -lpthread -o "$tmp/simfb_ctrl_test"
        "$tmp/simfb_ctrl_test"

        # 3-5. Functional end-to-end daemon, SFBR atomic resize, multi-display, proxy, and bridge tests
        python3 - \
          "${displayCtl}/bin/onix-ios-display-ctl" \
          "${if iosWindow != null then "${iosWindow}/bin/onix-ios-window" else ""}" \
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

ctl_bin, win_bin, bridge_bin, tmp = sys.argv[1:5]

SFBR_MAGIC = b"SFBR"
SFBR_HEADER_SIZE = 4096
SFBR_OFF_VERSION = 4
SFBR_OFF_SLOTS = 8
SFBR_OFF_SLOT_BYTES = 12
SFBR_OFF_SEQ = 32
SFBR_OFF_LATEST = 40
SFBR_OFF_SLOT_DESCS = 64
SFBR_SLOT_DESC_SIZE = 32
SFBR_SLOT_DESC_STRUCT = struct.Struct("<QQIIII")


class PersistentSfbrReader:
    """Persistent SFBR v3 reader verifying automatic (dev, ino, size) remap on atomic resize."""

    def __init__(self, path: str):
        self.path = path
        self._fd = None
        self._mm = None
        self._fid = None
        self.remaps = 0

    def close(self):
        if self._mm is not None:
            self._mm.close()
            self._mm = None
        if self._fd is not None:
            os.close(self._fd)
            self._fd = None
        self._fid = None

    def read_latest(self):
        st = os.stat(self.path)
        fid = (st.st_dev, st.st_ino, st.st_size)
        if self._mm is None or fid != self._fid:
            self.close()
            fd = os.open(self.path, os.O_RDONLY)
            mm = mmap.mmap(fd, st.st_size, access=mmap.ACCESS_READ)
            assert mm[0:4] == SFBR_MAGIC
            self._fd = fd
            self._mm = mm
            self._fid = fid
            self.remaps += 1
        mm = self._mm
        ver, slots, slot_bytes = struct.unpack_from("<III", mm, SFBR_OFF_VERSION)
        assert ver == 3 and slots == 3 and slot_bytes > 0
        seq, latest = struct.unpack_from("<QI", mm, SFBR_OFF_SEQ)
        assert seq > 0 and latest < slots
        desc_off = SFBR_OFF_SLOT_DESCS + SFBR_SLOT_DESC_SIZE * latest
        sseq, _pub_ns, w, h, stride, _age = SFBR_SLOT_DESC_STRUCT.unpack_from(mm, desc_off)
        assert sseq == seq and w > 0 and h > 0 and stride >= w * 4
        return {"seq": seq, "width": w, "height": h, "stride": stride, "fid": fid, "remaps": self.remaps}


class MockLineServer:
    """Thread-safe AF_UNIX line collector (mock simhid.sock)."""

    def __init__(self, sock_path: str):
        self.sock_path = sock_path
        self.lines = []
        self._lock = threading.Lock()
        self._ready = threading.Event()
        self._stop = threading.Event()
        self._thread = threading.Thread(target=self._serve, daemon=True)
        self._thread.start()
        assert self._ready.wait(5.0)

    def _serve(self):
        if os.path.exists(self.sock_path):
            os.unlink(self.sock_path)
        srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        srv.bind(self.sock_path)
        srv.listen(16)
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
                threading.Thread(target=self._handle, args=(conn,), daemon=True).start()
        finally:
            srv.close()

    def _handle(self, conn):
        with conn:
            for line in conn.makefile("r", encoding="utf-8"):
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

    def snapshot(self):
        with self._lock:
            return list(self.lines)

    def close(self):
        self._stop.set()
        self._thread.join(timeout=2.0)


class MockSimfbBackend:
    """Mock patched simfb SIMFB_CTRL_SOCK server for proxy-mode verification."""

    def __init__(self, sock_path: str):
        self.sock_path = sock_path
        self.received = []
        self._lock = threading.Lock()
        self._ready = threading.Event()
        self._stop = threading.Event()
        self._thread = threading.Thread(target=self._serve, daemon=True)
        self._thread.start()
        assert self._ready.wait(5.0)

    def _serve(self):
        if os.path.exists(self.sock_path):
            os.unlink(self.sock_path)
        srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        srv.bind(self.sock_path)
        srv.listen(16)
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
                threading.Thread(target=self._handle, args=(conn,), daemon=True).start()
        finally:
            srv.close()

    def _handle(self, conn):
        with conn:
            for line in conn.makefile("r", encoding="utf-8"):
                line = line.strip()
                if not line:
                    continue
                req = json.loads(line)
                with self._lock:
                    self.received.append(req)
                reply = {"ok": True, "protocol": "onix-simfb-ctrl-v1", "cmd": req.get("cmd")}
                if req.get("cmd") in ("display-resize", "display-add"):
                    reply["display"] = {
                        "display_id": req.get("display_id", 0),
                        "width": req.get("width"),
                        "height": req.get("height"),
                        "scale": req.get("scale", 2.0),
                        "ring_path": req.get("ring_path", "/dev/shm/patched-simfb.ring"),
                    }
                conn.sendall((json.dumps(reply) + "\n").encode("utf-8"))

    def close(self):
        self._stop.set()
        self._thread.join(timeout=2.0)


def wait_for_file(path: str, timeout: float = 5.0):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if os.path.exists(path):
            return
        time.sleep(0.02)
    raise AssertionError(f"timed out waiting for {path}")


def run_client(ctrl_sock: str, *args, expect_ok: bool = True):
    res = subprocess.run(
        [ctl_bin, "client", "--ctrl-sock", ctrl_sock, *args],
        capture_output=True,
        text=True,
        timeout=10,
    )
    if expect_ok:
        assert res.returncode == 0, f"client {args} failed ({res.returncode}): {res.stdout} {res.stderr}"
    else:
        assert res.returncode != 0, f"client {args} unexpectedly succeeded: {res.stdout}"
    data = json.loads(res.stdout)
    assert data.get("protocol") == "onix-simfb-ctrl-v1", data
    assert data.get("ok") is expect_ok, data
    return data


def read_exact(fp, n: int):
    buf = bytearray()
    while len(buf) < n:
        chunk = fp.read(n - len(buf))
        if not chunk:
            return None
        buf.extend(chunk)
    return bytes(buf)


# =====================================================================
# Test A: Fallback mode with --synthetic-sfbr + --hid-sock +
#         onix-ios-window --sfbr-ring + persistent SfbrRingReader +
#         multi-display add / list / remove
# =====================================================================
ta = os.path.join(tmp, "test-a")
os.makedirs(ta, exist_ok=True)
ctrl_a = os.path.join(ta, "ctrl.sock")
ring_a = os.path.join(ta, "simfb.ring")
hid_a = os.path.join(ta, "hid.sock")
ready_a = os.path.join(ta, "ready.json")

hid_srv = MockLineServer(hid_a)
srv_a = subprocess.Popen(
    [
        ctl_bin, "serve",
        "--ctrl-sock", ctrl_a,
        "--synthetic-sfbr", ring_a,
        "--width", "400",
        "--height", "600",
        "--scale", "2.0",
        "--hid-sock", hid_a,
        "--fps", "60",
        "--ready-file", ready_a,
    ],
    stdout=subprocess.PIPE,
    stderr=subprocess.PIPE,
)

reader = PersistentSfbrReader(ring_a)
try:
    wait_for_file(ready_a)
    wait_for_file(ring_a)

    # Initial 400x600 portrait frame via persistent reader
    f0 = reader.read_latest()
    assert f0["width"] == 400 and f0["height"] == 600, f0
    fid0 = f0["fid"]

    # Verify real onix-ios-window --sfbr-ring decodes initial 400x600 ring
    if win_bin:
        sum0 = os.path.join(ta, "win-initial.json")
        w0 = subprocess.run(
            [win_bin, "--sfbr-ring", ring_a, "--headless-verify", "2", "--summary-file", sum0],
            capture_output=True, text=True, timeout=15,
        )
        assert w0.returncode == 0, f"onix-ios-window initial failed: {w0.stderr}"
        j0 = json.loads(open(sum0, "r", encoding="utf-8").read())
        assert j0["ok"] is True and j0["last_width"] == 400 and j0["last_height"] == 600, j0

    # Resize to 800x500 landscape -> atomic ring recreate + orientation landscapeLeft on simhid.sock
    r1 = run_client(ctrl_a, "resize", "--width", "800", "--height", "500", "--scale", "2.0")
    assert r1["mode"] == "fallback", r1
    assert r1["display"]["width"] == 800 and r1["display"]["height"] == 500, r1
    assert r1["fallback"]["synthetic_sfbr_resized"] is True, r1
    assert r1["fallback"]["hid_orientation"] == "landscapeLeft", r1
    assert hid_srv.wait_for_line("orientation landscapeLeft", timeout=2.0), hid_srv.snapshot()

    # Persistent reader MUST detect new (dev, ino, size) and auto-remap to 800x500 with monotonic seq!
    f1 = reader.read_latest()
    assert f1["width"] == 800 and f1["height"] == 500, f1
    assert f1["fid"] != fid0, f"expected new inode/size on atomic resize: {f1['fid']} vs {fid0}"
    assert f1["seq"] > f0["seq"], f"expected monotonic seq: {f1['seq']} <= {f0['seq']}"
    assert f1["remaps"] == 2, f1

    # Verify real onix-ios-window --sfbr-ring decodes the resized 800x500 ring cleanly!
    if win_bin:
        sum1 = os.path.join(ta, "win-resized.json")
        w1 = subprocess.run(
            [win_bin, "--sfbr-ring", ring_a, "--headless-verify", "3", "--summary-file", sum1],
            capture_output=True, text=True, timeout=15,
        )
        assert w1.returncode == 0, f"onix-ios-window resized failed: {w1.stderr}"
        j1 = json.loads(open(sum1, "r", encoding="utf-8").read())
        assert j1["ok"] is True and j1["last_width"] == 800 and j1["last_height"] == 500, j1

    # Resize back to portrait 500x900 -> emits orientation portrait
    r2 = run_client(ctrl_a, "resize", "--width", "500", "--height", "900")
    assert r2["fallback"]["hid_orientation"] == "portrait", r2
    assert hid_srv.wait_for_line("orientation portrait", timeout=2.0), hid_srv.snapshot()
    f2 = reader.read_latest()
    assert f2["width"] == 500 and f2["height"] == 900 and f2["remaps"] == 3, f2

    # Multi-display add / list / remove
    add1 = run_client(ctrl_a, "add", "--display-id", "1", "--width", "640", "--height", "480", "--scale", "2.0")
    d1 = add1["display"]
    assert d1["display_id"] == 1 and d1["type"] == 1 and d1["width"] == 640 and d1["height"] == 480, d1
    ext_ring = d1["ring_path"]
    assert ext_ring.endswith("simfb-1.ring") and os.path.exists(ext_ring), d1

    ext_reader = PersistentSfbrReader(ext_ring)
    try:
        fe = ext_reader.read_latest()
        assert fe["width"] == 640 and fe["height"] == 480, fe
    finally:
        ext_reader.close()

    lst = run_client(ctrl_a, "list")
    ids = [d["display_id"] for d in lst["displays"]]
    assert ids == [0, 1], lst

    # Removing primary display 0 must fail cleanly
    run_client(ctrl_a, "remove", "--display-id", "0", expect_ok=False)

    # Remove display 1 -> cleans up synthetic ring
    rem1 = run_client(ctrl_a, "remove", "--display-id", "1")
    assert rem1["display_id"] == 1, rem1
    assert not os.path.exists(ext_ring), f"expected {ext_ring} to be unlinked after remove"

    lst2 = run_client(ctrl_a, "list")
    assert [d["display_id"] for d in lst2["displays"]] == [0], lst2

    st_a = run_client(ctrl_a, "status")
    assert st_a["stats"]["resize_count"] == 2
    assert st_a["stats"]["add_count"] == 1
    assert st_a["stats"]["remove_count"] == 1
    assert st_a["stats"]["hid_orientations_sent"] == 2

    run_client(ctrl_a, "shutdown")
    assert srv_a.wait(timeout=5) == 0
finally:
    reader.close()
    hid_srv.close()
    if srv_a.poll() is None:
        srv_a.terminate()
        srv_a.wait(timeout=5)
print("[PASS] Test A: synthetic-sfbr atomic resize, onix-ios-window decode, simhid orientation, multi-display")


# =====================================================================
# Test B: Proxy mode (--simfb-backend-sock) forwarding to patched simfb
# =====================================================================
tb = os.path.join(tmp, "test-b")
os.makedirs(tb, exist_ok=True)
ctrl_b = os.path.join(tb, "ctrl.sock")
backend_b = os.path.join(tb, "simfb-backend.sock")
ready_b = os.path.join(tb, "ready.json")

backend_srv = MockSimfbBackend(backend_b)
srv_b = subprocess.Popen(
    [
        ctl_bin, "serve",
        "--ctrl-sock", ctrl_b,
        "--simfb-backend-sock", backend_b,
        "--width", "1179",
        "--height", "2556",
        "--ready-file", ready_b,
    ],
    stdout=subprocess.PIPE,
    stderr=subprocess.PIPE,
)
try:
    wait_for_file(ready_b)
    pr = run_client(ctrl_b, "resize", "--width", "1280", "--height", "800", "--scale", "2.0")
    assert pr["mode"] == "proxy", pr
    pa = run_client(ctrl_b, "add", "--display-id", "2", "--width", "1024", "--height", "768")
    assert pa["mode"] == "proxy" and pa["display"]["display_id"] == 2, pa
    pm = run_client(ctrl_b, "remove", "--display-id", "2")
    assert pm["mode"] == "proxy" and pm["display_id"] == 2, pm
    assert [c["cmd"] for c in backend_srv.received] == ["display-resize", "display-add", "display-remove"], backend_srv.received
    run_client(ctrl_b, "shutdown")
    assert srv_b.wait(timeout=5) == 0
finally:
    backend_srv.close()
    if srv_b.poll() is None:
        srv_b.terminate()
        srv_b.wait(timeout=5)
print("[PASS] Test B: --simfb-backend-sock proxy forwarding")


# =====================================================================
# Test C: Closed-loop end-to-end onix-x86sim-surface-bridge --dynamic-resize
#         --simfb-ctrl-sock -> onix-ios-display-ctl -> atomic SFBR resize ->
#         bridge auto-remaps ring & streams resized 720x480 BGRA frames!
# =====================================================================
if bridge_bin:
    tc = os.path.join(tmp, "test-c")
    os.makedirs(tc, exist_ok=True)
    ctrl_c = os.path.join(tc, "ctrl.sock")
    ring_c = os.path.join(tc, "e2e.ring")
    hid_c = os.path.join(tc, "hid.sock")
    ready_c = os.path.join(tc, "ready.json")

    hid_c_srv = MockLineServer(hid_c)
    srv_c = subprocess.Popen(
        [
            ctl_bin, "serve",
            "--ctrl-sock", ctrl_c,
            "--synthetic-sfbr", ring_c,
            "--width", "360",
            "--height", "640",
            "--scale", "2.0",
            "--hid-sock", hid_c,
            "--fps", "60",
            "--ready-file", ready_c,
        ],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )
    bridge_proc = None
    try:
        wait_for_file(ready_c)
        wait_for_file(ring_c)

        bridge_proc = subprocess.Popen(
            [
                bridge_bin,
                "--stdio",
                "--ring", ring_c,
                "--fps", "60",
                "--dynamic-resize",
                "--resize-debounce-ms", "40",
                "--simfb-ctrl-sock", ctrl_c,
            ],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )

        seen_sizes = []
        seen_lock = threading.Lock()
        got_initial = threading.Event()
        got_resized = threading.Event()

        def read_bridge():
            assert bridge_proc.stdout is not None
            while True:
                hdr = read_exact(bridge_proc.stdout, 20)
                if hdr is None:
                    break
                magic, ver, mtype, w, h, plen = struct.unpack("<4sHHIII", hdr)
                assert magic == b"ONIX" and ver == 1
                payload = read_exact(bridge_proc.stdout, plen)
                if payload is None:
                    break
                if mtype == 1:  # BGRA frame
                    with seen_lock:
                        seen_sizes.append((w, h))
                    if (w, h) == (360, 640):
                        got_initial.set()
                    elif (w, h) == (720, 480):
                        got_resized.set()

        rt = threading.Thread(target=read_bridge, daemon=True)
        rt.start()

        assert got_initial.wait(5.0), f"bridge never emitted initial 360x640 frame (saw {seen_sizes})"

        # Send resize event into bridge stdin -> debounced -> display-resize to onix-ios-display-ctl
        assert bridge_proc.stdin is not None
        bridge_proc.stdin.write((json.dumps({"type": "resize", "width": 720, "height": 480, "scale": 2.0}) + "\n").encode("utf-8"))
        bridge_proc.stdin.flush()

        # Bridge MUST auto-remap the atomically recreated ring and stream real 720x480 BGRA frames!
        assert got_resized.wait(5.0), f"bridge never streamed resized 720x480 frame (saw {seen_sizes[-10:]})"
        assert hid_c_srv.wait_for_line("orientation landscapeLeft", timeout=2.0), hid_c_srv.snapshot()

        bridge_proc.stdin.close()
        bridge_proc.wait(timeout=5)
        rt.join(timeout=2)

        st_c = run_client(ctrl_c, "status")
        assert st_c["stats"]["resize_count"] >= 1, st_c
        assert st_c["displays"][0]["width"] == 720 and st_c["displays"][0]["height"] == 480, st_c

        run_client(ctrl_c, "shutdown")
        assert srv_c.wait(timeout=5) == 0
    finally:
        if bridge_proc is not None and bridge_proc.poll() is None:
            bridge_proc.terminate()
            bridge_proc.wait(timeout=5)
        hid_c_srv.close()
        if srv_c.poll() is None:
            srv_c.terminate()
            srv_c.wait(timeout=5)
    print("[PASS] Test C: closed-loop onix-x86sim-surface-bridge --dynamic-resize -> onix-ios-display-ctl -> live 720x480 SFBR remap")
PYTEST

        # 6. Test D: Pure-Linux clean-room `onix-ios-display-ctl build-simfb`
        #    Exercises ALL simfb-sdk-stub headers + all 5 .tbd stubs via clang+ld64.lld,
        #    validates Mach-O 64-bit arm64 MH_DYLIB output, plus --install / --restore!
        python3 - "${displayCtl}/bin/onix-ios-display-ctl" "$tmp" <<"PYBUILD"
import json
import os
import struct
import subprocess
import sys

ctl_bin, tmp = sys.argv[1:3]

# Dry-run plan check
dry = subprocess.run(
    [ctl_bin, "build-simfb", "--dry-run", "--output", os.path.join(tmp, "SimFramebuffer.dry")],
    capture_output=True, text=True, check=True,
)
dry_j = json.loads(dry.stdout)
assert dry_j["ok"] is True and dry_j["schema"] == "onix-ios-display-ctl-build-simfb-v1", dry_j
assert dry_j["dry_run"] is True and dry_j["target_triple"] == "arm64-apple-ios17.0-simulator", dry_j
assert len(dry_j["stub_tbds"]) == 5, dry_j

# Clean-room synthetic simfb C fixture exercising all 5 system framework stubs + Blocks + POSIX
fixture_c = os.path.join(tmp, "synthetic_simfb.c")
with open(fixture_c, "w", encoding="utf-8") as f:
    f.write("""
#include <CoreFoundation/CoreFoundation.h>
#include <CoreGraphics/CoreGraphics.h>
#include <IOSurface/IOSurfaceRef.h>
#include <dispatch/dispatch.h>
#include <mach/mach_time.h>
#include <objc/runtime.h>
#include <objc/message.h>
#include <Block.h>
#include <pthread.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <stdatomic.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <math.h>
#include <fcntl.h>
#include <unistd.h>
#include <time.h>
#include <errno.h>

__attribute__((visibility("default")))
CGSize OnixSyntheticSimfbProbe(IOSurfaceRef surf, dispatch_queue_t q) {
    CFStringRef s = CFSTR("OnixProbe");
    CFRelease(CFRetain(s));
    Class c = objc_getClass("NSObject");
    (void)c;
    if (surf) {
        IOSurfaceLock(surf, kIOSurfaceLockReadOnly, NULL);
        CGSize sz = CGSizeMake((CGFloat)IOSurfaceGetWidth(surf), (CGFloat)IOSurfaceGetHeight(surf));
        IOSurfaceUnlock(surf, kIOSurfaceLockReadOnly, NULL);
        return sz;
    }
    dispatch_async(q ? q : dispatch_get_main_queue(), ^{ usleep(1000); });
    return CGSizeZero;
}
""")

# Fake x86sim install target to verify atomic --install backup + --restore
fake_stock = os.path.join(tmp, "SimFramebuffer.installed")
with open(fake_stock, "wb") as f:
    f.write(b"STOCK-MARKER-BYTES")

out_dylib = os.path.join(tmp, "SimFramebuffer.arm64")
res = subprocess.run(
    [
        ctl_bin, "build-simfb",
        "--simfb-c", fixture_c,
        "--no-patch",
        "--output", out_dylib,
        "--install",
        "--install-target", fake_stock,
    ],
    capture_output=True, text=True, check=True,
)
j = json.loads(res.stdout)
assert j["ok"] is True and j["zero_apple_sdk"] is True, j
assert j["size_bytes"] > 1024, j
assert j["macho"] == "Mach-O 64-bit arm64 MH_DYLIB", j
assert os.path.isfile(out_dylib), j
assert os.path.isfile(fake_stock + ".stock.bak"), j
assert open(fake_stock + ".stock.bak", "rb").read() == b"STOCK-MARKER-BYTES"
assert open(fake_stock, "rb").read(4) == struct.pack("<I", 0xFEEDFACF)

# Restore stock backup cleanly
rest = subprocess.run(
    [ctl_bin, "build-simfb", "--restore", "--install-target", fake_stock],
    capture_output=True, text=True, check=True,
)
rj = json.loads(rest.stdout)
assert rj["ok"] is True and rj["action"] == "restore", rj
assert open(fake_stock, "rb").read() == b"STOCK-MARKER-BYTES"
print(f"[PASS] Test D: build-simfb compiled real arm64 Mach-O dylib ({j['size_bytes']} B) + --install/--restore verified")
PYBUILD

        echo "onix-ios-display-ctl-check passed" > "$out"
      '';
}
