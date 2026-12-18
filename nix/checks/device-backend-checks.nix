# SPDX-License-Identifier: Apache-2.0
# Pure-sandbox smoke checks for the unified `onix-darwin-ctl` DeviceBackend
# control plane, stdio MCP server, `onix-ios-launch --backend auto`, and
# strict license-firewall closure isolation across all 3 supported systems
# (`x86_64-linux`, `aarch64-linux`, `aarch64-darwin`).
{ pkgs, self, system, packages }:

let
  inherit (pkgs) lib;
  ctl = packages.onix-darwin-ctl;
  hasQemuVphone = packages ? qemu-vphone;
  hasX86sim = packages ? x86sim;
  hasIosWindow = packages ? onix-ios-window;

  # Discard string context so checking forbidden store paths never forces
  # building AGPL qemu-vphone or the 271 MiB x86sim AppImage inside this check.
  forbiddenQemuOut =
    if hasQemuVphone then builtins.unsafeDiscardStringContext packages.qemu-vphone.outPath else "";
  forbiddenX86simOut =
    if hasX86sim then builtins.unsafeDiscardStringContext packages.x86sim.outPath else "";
  iosLaunchPkgBin =
    if hasIosWindow then "${packages.onix-ios-window}/bin/onix-ios-launch" else "";
in
{
  device-backend-smoke = pkgs.runCommand "onix-darwin-device-backend-smoke"
    {
      nativeBuildInputs = [
        pkgs.bash
        pkgs.jq
        pkgs.python3
      ];
      exportReferencesGraph = [ "ctl-closure" ctl ];
    }
    ''
      set -euo pipefail

      echo "==> 1. Verify onix-darwin-ctl binary, Apache-2.0 metadata, and zero copyleft closure refs"
      test -x "${ctl}/bin/onix-darwin-ctl"
      test "${ctl.meta.license.spdxId}" = "Apache-2.0"
      "${ctl}/bin/onix-darwin-ctl" --version >/dev/null

      # Verify entire transitive Nix closure of onix-darwin-ctl has ZERO qemu-vphone or x86sim store paths
      if grep -qiE 'qemu-vphone|x86sim' ctl-closure; then
        echo "ERROR: License firewall breach — copyleft backend found in onix-darwin-ctl closure!" >&2
        grep -iE 'qemu-vphone|x86sim' ctl-closure >&2
        exit 1
      fi
      if [ -n "${forbiddenQemuOut}" ] && grep -rnF "${forbiddenQemuOut}" "${ctl}" >/dev/null 2>&1; then
        echo "ERROR: License firewall breach — qemu-vphone store path referenced inside onix-darwin-ctl!" >&2
        exit 1
      fi
      if [ -n "${forbiddenX86simOut}" ] && grep -rnF "${forbiddenX86simOut}" "${ctl}" >/dev/null 2>&1; then
        echo "ERROR: License firewall breach — x86sim store path referenced inside onix-darwin-ctl!" >&2
        exit 1
      fi

      echo "==> 2. Exercise all 4 DeviceBackend implementations + MCP server + onix-ios-launch --backend auto"
      python3 - \
        "${ctl}/bin/onix-darwin-ctl" \
        "${pkgs.python3}/bin/python3" \
        "${iosLaunchPkgBin}" <<"PYTEST"
import base64
import hashlib
import json
import mmap
import os
import socket
import stat
import struct
import subprocess
import sys
import tempfile
import threading
import time

ctl_bin, py_bin, pkg_launch = sys.argv[1:4]

PNG_SIG = b"\x89PNG\r\n\x1a\n"
SFBR_MAGIC = b"SFBR"
SFBR_HEADER_SIZE = 4096
SFBR_SLOT_DESC_STRUCT = struct.Struct("<QQIIII")
ONIX_HDR = struct.Struct("<4sHHIII")


def run_ctl(args, env=None):
    merged_env = os.environ.copy()
    if env:
        merged_env.update(env)
    proc = subprocess.run(
        [ctl_bin, *args],
        capture_output=True,
        text=True,
        env=merged_env,
        timeout=20,
        check=False,
    )
    assert proc.returncode == 0, f"onix-darwin-ctl {args} failed ({proc.returncode}):\nstdout={proc.stdout}\nstderr={proc.stderr}"
    return json.loads(proc.stdout)


def check_png(path, expected_w, expected_h):
    data = open(path, "rb").read()
    assert data[:8] == PNG_SIG, f"bad PNG signature in {path}: {data[:8]!r}"
    # IHDR chunk starts at offset 8: length(4) + "IHDR"(4) + width(4) + height(4)
    assert data[12:16] == b"IHDR", f"missing IHDR chunk in {path}"
    w, h = struct.unpack(">II", data[16:24])
    assert (w, h) == (expected_w, expected_h), f"PNG dims mismatch: got {(w, h)}, expected {(expected_w, expected_h)}"
    return data


def make_sfbr_ring(path, width=64, height=48, slots=3):
    stride = ((width * 4 + 63) // 64) * 64 + 64  # intentionally padded stride
    slot_bytes = stride * height
    total = SFBR_HEADER_SIZE + slots * slot_bytes
    fd = os.open(path, os.O_RDWR | os.O_CREAT | os.O_TRUNC, 0o600)
    os.ftruncate(fd, total)
    mm = mmap.mmap(fd, total, access=mmap.ACCESS_WRITE)
    try:
        mm[0:4] = SFBR_MAGIC
        struct.pack_into("<III", mm, 4, 3, slots, slot_bytes)
        struct.pack_into("<QIQQ", mm, 32, 0, 0, 0, 0)
        base = SFBR_HEADER_SIZE
        for y in range(height):
            row = bytes([(x * 3) & 0xFF, (y * 5) & 0xFF, 0xCC, 0xFF] for x in range(width)) if False else b"".join(
                bytes([(x * 3) & 0xFF, (y * 5) & 0xFF, 0xCC, 0xFF]) for x in range(width)
            )
            mm[base + y * stride : base + y * stride + width * 4] = row
        SFBR_SLOT_DESC_STRUCT.pack_into(mm, 64, 1, time.time_ns(), width, height, stride, 0)
        struct.pack_into("<I", mm, 40, 0)
        struct.pack_into("<Q", mm, 32, 1)
    finally:
        mm.close()
        os.close(fd)


class MockSimHidServer:
    def __init__(self, path):
        self.path = path
        self.lines = []
        self._stop = threading.Event()
        self._srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self._srv.bind(path)
        self._srv.listen(8)
        self._srv.settimeout(0.1)
        self._t = threading.Thread(target=self._run, daemon=True)
        self._t.start()

    def _run(self):
        while not self._stop.is_set():
            try:
                conn, _ = self._srv.accept()
            except socket.timeout:
                continue
            except OSError:
                break
            with conn:
                fp = conn.makefile("r", encoding="utf-8")
                for ln in fp:
                    ln = ln.strip()
                    if ln:
                        self.lines.append(ln)

    def close(self):
        self._stop.set()
        try:
            self._srv.close()
        except OSError:
            pass
        self._t.join(timeout=2.0)


def make_ppm_p6(w, h):
    hdr = f"P6\n# mock vphone\n{w} {h}\n255\n".encode("ascii")
    rgb = bytearray(w * h * 3)
    for y in range(h):
        for x in range(w):
            o = (y * w + x) * 3
            rgb[o] = (x * 4) & 0xFF
            rgb[o + 1] = (y * 4) & 0xFF
            rgb[o + 2] = 0x99
    return hdr + bytes(rgb)


class MockQmpServer:
    def __init__(self, path, width=80, height=60):
        self.path = path
        self.width = width
        self.height = height
        self.commands = []
        self._stop = threading.Event()
        self._srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self._srv.bind(path)
        self._srv.listen(8)
        self._srv.settimeout(0.1)
        self._t = threading.Thread(target=self._run, daemon=True)
        self._t.start()

    def _run(self):
        while not self._stop.is_set():
            try:
                conn, _ = self._srv.accept()
            except socket.timeout:
                continue
            except OSError:
                break
            threading.Thread(target=self._handle, args=(conn,), daemon=True).start()

    def _handle(self, conn):
        with conn:
            conn.sendall(b'{"QMP":{"version":{"qemu":{"major":10,"minor":2,"micro":2}},"capabilities":["oob"]}}\r\n')
            fp = conn.makefile("r", encoding="utf-8")
            for ln in fp:
                ln = ln.strip()
                if not ln:
                    continue
                req = json.loads(ln)
                self.commands.append(req)
                cmd = req.get("execute")
                args = req.get("arguments") or {}
                if cmd == "qmp_capabilities":
                    conn.sendall(b'{"return":{}}\r\n')
                elif cmd == "query-status":
                    conn.sendall(b'{"return":{"running":true,"singlestep":false,"status":"running"}}\r\n')
                elif cmd == "screendump":
                    with open(args["filename"], "wb") as f:
                        f.write(make_ppm_p6(self.width, self.height))
                    conn.sendall(b'{"return":{}}\r\n')
                elif cmd in ("input-send-event", "send-key"):
                    conn.sendall(b'{"return":{}}\r\n')
                else:
                    conn.sendall(json.dumps({"error": {"class": "CommandNotFound", "desc": str(cmd)}}).encode() + b"\r\n")

    def close(self):
        self._stop.set()
        try:
            self._srv.close()
        except OSError:
            pass
        self._t.join(timeout=2.0)


class MockVphonedServer:
    def __init__(self, path):
        self.path = path
        self.requests = []
        self._stop = threading.Event()
        self._srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self._srv.bind(path)
        self._srv.listen(8)
        self._srv.settimeout(0.1)
        self._t = threading.Thread(target=self._run, daemon=True)
        self._t.start()

    def _run(self):
        while not self._stop.is_set():
            try:
                conn, _ = self._srv.accept()
            except socket.timeout:
                continue
            except OSError:
                break
            with conn:
                raw = bytearray()
                while b"\r\n\r\n" not in raw:
                    ch = conn.recv(4096)
                    if not ch:
                        break
                    raw.extend(ch)
                if b"\r\n\r\n" not in raw:
                    continue
                head, rest = bytes(raw).split(b"\r\n\r\n", 1)
                cl = 0
                for ln in head.decode("iso-8859-1").split("\r\n")[1:]:
                    if ln.lower().startswith("content-length:"):
                        cl = int(ln.split(":", 1)[1].strip())
                body = bytearray(rest)
                while len(body) < cl:
                    ch = conn.recv(4096)
                    if not ch:
                        break
                    body.extend(ch)
                payload = json.loads(bytes(body[:cl]).decode("utf-8"))
                self.requests.append(payload)
                method = payload.get("method")
                if method == "apps.list":
                    result = {"apps": [{"bundle_id": "com.example.vphone", "name": "VPhoneApp"}]}
                elif method == "apps.launch":
                    result = {"launched": True, "pid": 4242, "bundle_id": payload["params"]["bundle_id"]}
                elif method == "device.info":
                    result = {"model": "vresearch101", "os": "iOS-synthetic"}
                else:
                    result = {"ok": True}
                resp_body = json.dumps({"id": payload.get("id", 1), "result": result}).encode("utf-8")
                resp = (
                    "HTTP/1.1 200 OK\r\n"
                    "Content-Type: application/json\r\n"
                    f"Content-Length: {len(resp_body)}\r\n"
                    "Connection: close\r\n\r\n"
                ).encode("ascii") + resp_body
                conn.sendall(resp)

    def close(self):
        self._stop.set()
        try:
            self._srv.close()
        except OSError:
            pass
        self._t.join(timeout=2.0)


class MockXnuControlServer:
    def __init__(self, path):
        self.path = path
        self.requests = []
        self._stop = threading.Event()
        self._srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self._srv.bind(path)
        self._srv.listen(8)
        self._srv.settimeout(0.1)
        self._t = threading.Thread(target=self._run, daemon=True)
        self._t.start()

    def _run(self):
        while not self._stop.is_set():
            try:
                conn, _ = self._srv.accept()
            except socket.timeout:
                continue
            except OSError:
                break
            with conn:
                line = conn.makefile("r", encoding="utf-8").readline().strip()
                if not line:
                    continue
                req = json.loads(line)
                self.requests.append(req)
                method = req.get("method")
                if method == "apps.list":
                    res = {"apps": [{"bundle_id": "org.puredarwin.demo", "name": "PureDarwinDemo"}]}
                elif method == "apps.launch":
                    res = {"launched": True, "bundle_id": req["params"]["bundle_id"]}
                else:
                    res = {"ok": True}
                conn.sendall((json.dumps({"id": req.get("id", 1), "result": res}) + "\n").encode("utf-8"))

    def close(self):
        self._stop.set()
        try:
            self._srv.close()
        except OSError:
            pass
        self._t.join(timeout=2.0)


with tempfile.TemporaryDirectory(prefix="onix-ctl-smoke-") as tmp:
    # --- Setup mock x86sim ---
    ring_path = os.path.join(tmp, "simfb.ring")
    hid_sock = os.path.join(tmp, "simhid.sock")
    make_sfbr_ring(ring_path, width=64, height=48)
    simhid_srv = MockSimHidServer(hid_sock)

    mock_agent_sim = os.path.join(tmp, "mock-agent-sim")
    with open(mock_agent_sim, "w", encoding="utf-8") as fh:
        fh.write(f"#!{py_bin}\n")
        fh.write("""import json, sys
args = sys.argv[1:]
if args[:2] == ["apps", "list"]:
    print(json.dumps([{"bundle_id": "com.example.simapp", "name": "SimApp"}]))
elif args[:2] == ["apps", "launch"]:
    print(json.dumps({"launched": True, "bundle_id": args[2]}))
else:
    sys.exit(2)
""")
    os.chmod(mock_agent_sim, 0o755)

    # --- Setup mock vphone ---
    qmp_sock = os.path.join(tmp, "qmp.sock")
    vphoned_sock = os.path.join(tmp, "vphoned.sock")
    qmp_srv = MockQmpServer(qmp_sock, width=80, height=60)
    vph_srv = MockVphonedServer(vphoned_sock)

    # --- Setup mock xnulinux ---
    xnu_fb = os.path.join(tmp, "xnu-fb")
    xnu_in = os.path.join(tmp, "xnu-input.evdev")
    xnu_ctl = os.path.join(tmp, "xnu-ctl.sock")
    with open(xnu_fb, "wb") as fh:
        fh.write(b"\x10\x40\xE0\xFF" * (48 * 32))
    with open(xnu_fb + ".meta.json", "w", encoding="utf-8") as fh:
        json.dump({"width": 48, "height": 32}, fh)
    xnu_srv = MockXnuControlServer(xnu_ctl)

    # --- Setup mock remote-mac onix-ios-window-host ---
    rmac_log = os.path.join(tmp, "rmac-inputs.ndjson")
    mock_rmac = os.path.join(tmp, "mock-ios-window-host")
    with open(mock_rmac, "w", encoding="utf-8") as fh:
        fh.write(f"#!{py_bin}\n")
        fh.write(f"""import json, struct, sys
log_path = {rmac_log!r}
sub = sys.argv[1] if len(sys.argv) > 1 else ""
if sub == "check-permissions":
    print(json.dumps({{
        "screen_recording_granted": True,
        "accessibility_granted": True,
        "gui_session_active": True,
        "iossupport_present": True,
        "protocol": "onix-ios-window-v1",
        "instructions": []
    }}))
elif sub == "list-apps":
    print(json.dumps([
        {{"bundle_id": "com.apple.clock", "name": "Clock", "is_ios_or_catalyst": True, "kind": "catalyst"}}
    ]))
elif sub == "launch":
    bid = sys.argv[sys.argv.index("--bundle-id") + 1]
    print(json.dumps({{"launched": True, "bundle_id": bid}}))
elif sub == "stream":
    raw_in = sys.stdin.read()
    with open(log_path, "a", encoding="utf-8") as lf:
        lf.write(raw_in)
    meta = json.dumps({{"event": "ready", "protocol": "onix-ios-window-v1"}}).encode("utf-8")
    hdr_m = struct.pack("<4sHHIII", b"ONIX", 1, 3, 0, 0, len(meta))
    w, h = 40, 30
    bgra = b"\\x22\\x88\\xEE\\xFF" * (w * h)
    hdr_f = struct.pack("<4sHHIII", b"ONIX", 1, 1, w, h, len(bgra))
    sys.stdout.buffer.write(hdr_m + meta + hdr_f + bgra)
    sys.stdout.buffer.flush()
else:
    sys.exit(2)
""")
    os.chmod(mock_rmac, 0o755)

    try:
        # 1. Unified discovery (`devices`) across all 4 live backends
        devs = run_ctl([
            "devices", "--json",
            "--ring", ring_path, "--hid-sock", hid_sock, "--agent-sim-bin", mock_agent_sim,
            "--qmp", qmp_sock, "--vphoned-unix", vphoned_sock,
            "--fb-dump", xnu_fb, "--control-sock", xnu_ctl,
            "--host-cmd", mock_rmac,
        ])
        assert devs["ok"] is True
        assert set(devs["ready_backends"]) == {"x86sim", "vphone", "xnulinux", "remote-mac"}, devs

        # 2. Deterministic selection (`select`)
        sel_pref = run_ctl([
            "select", "--backend", "auto", "--prefer", "vphone,x86sim", "--json",
            "--ring", ring_path, "--hid-sock", hid_sock,
            "--qmp", qmp_sock, "--vphoned-unix", vphoned_sock,
        ])
        assert sel_pref["ok"] is True and sel_pref["selected"] == "vphone", sel_pref

        sel_exp = run_ctl(["select", "--backend", "xnulinux", "--json", "--fb-dump", xnu_fb])
        assert sel_exp["ok"] is True and sel_exp["selected"] == "xnulinux" and sel_exp["ready"] is True

        # 3. Capabilities for all 4 backends
        for bname in ("x86sim", "vphone", "xnulinux", "remote-mac"):
            cap = run_ctl(["capabilities", "--backend", bname, "--json"])
            assert cap["ok"] is True and cap["capabilities"]["backend"] == bname
            assert cap["capabilities"]["screenshot"] is True

        # 4. x86sim end-to-end (SFBR screenshot + want_ns stamp + simhid tap/swipe/text/key + apps)
        x86_png = os.path.join(tmp, "x86sim.png")
        r = run_ctl(["screenshot", "--backend", "x86sim", "--ring", ring_path, "--out", x86_png, "--json"])
        assert r["ok"] is True and r["sfbr_seq"] == 1
        check_png(x86_png, 64, 48)
        with open(ring_path, "rb") as rf:
            want_ns = struct.unpack_from("<Q", rf.read(64), 48)[0]
        assert want_ns > 0, f"SFBR want_ns was not stamped: {want_ns}"

        run_ctl(["input", "tap", "--backend", "x86sim", "--hid-sock", hid_sock, "--x", "0.5", "--y", "0.5", "--json"])
        run_ctl(["input", "swipe", "--backend", "x86sim", "--hid-sock", hid_sock, "--x1", "0.2", "--y1", "0.8", "--x2", "0.2", "--y2", "0.2", "--steps", "3", "--json"])
        run_ctl(["input", "text", "--backend", "x86sim", "--hid-sock", hid_sock, "--text", "Hi", "--json"])
        run_ctl(["input", "key", "--backend", "x86sim", "--hid-sock", hid_sock, "--key", "home", "--json"])
        time.sleep(0.05)
        assert any(l.startswith("touch down 0.50000 0.50000") for l in simhid_srv.lines), simhid_srv.lines
        assert "button home down" in simhid_srv.lines and "button home up" in simhid_srv.lines, simhid_srv.lines
        assert "key down 225" in simhid_srv.lines, simhid_srv.lines

        apps_x86 = run_ctl(["apps", "list", "--backend", "x86sim", "--agent-sim-bin", mock_agent_sim, "--json"])
        assert apps_x86["count"] == 1 and apps_x86["apps"][0]["bundle_id"] == "com.example.simapp"
        launch_x86 = run_ctl(["apps", "launch", "--backend", "x86sim", "--agent-sim-bin", mock_agent_sim, "--bundle-id", "com.example.simapp", "--json"])
        assert launch_x86["ok"] is True and launch_x86["launched"] is True

        # 5. vphone end-to-end (QMP screendump PPM->PNG + QMP input + vphoned apps.list/launch)
        vp_png = os.path.join(tmp, "vphone.png")
        r = run_ctl(["screenshot", "--backend", "vphone", "--qmp", qmp_sock, "--out", vp_png, "--json"])
        assert r["ok"] is True
        check_png(vp_png, 80, 60)

        run_ctl(["input", "tap", "--backend", "vphone", "--qmp", qmp_sock, "--x", "0.25", "--y", "0.75", "--json"])
        run_ctl(["input", "swipe", "--backend", "vphone", "--qmp", qmp_sock, "--x1", "0.1", "--y1", "0.5", "--x2", "0.9", "--y2", "0.5", "--steps", "2", "--json"])
        run_ctl(["input", "text", "--backend", "vphone", "--qmp", qmp_sock, "--text", "Ok", "--json"])
        run_ctl(["input", "key", "--backend", "vphone", "--qmp", qmp_sock, "--key", "return", "--json"])
        qmp_execs = [c["execute"] for c in qmp_srv.commands]
        assert "screendump" in qmp_execs and "input-send-event" in qmp_execs and "send-key" in qmp_execs, qmp_execs

        apps_vp = run_ctl(["apps", "list", "--backend", "vphone", "--vphoned-unix", vphoned_sock, "--json"])
        assert apps_vp["count"] == 1 and apps_vp["apps"][0]["bundle_id"] == "com.example.vphone"
        launch_vp = run_ctl(["apps", "launch", "--backend", "vphone", "--vphoned-unix", vphoned_sock, "--bundle-id", "com.example.vphone", "--json"])
        assert launch_vp["ok"] is True and launch_vp["result"]["pid"] == 4242

        # 6. xnulinux end-to-end (fb_dump PNG + evdev input_in + control socket apps)
        xnu_png = os.path.join(tmp, "xnu.png")
        r = run_ctl(["screenshot", "--backend", "xnulinux", "--fb-dump", xnu_fb, "--out", xnu_png, "--json"])
        assert r["ok"] is True
        check_png(xnu_png, 48, 32)

        run_ctl(["input", "tap", "--backend", "xnulinux", "--input-in", xnu_in, "--x", "0.5", "--y", "0.5", "--json"])
        run_ctl(["input", "text", "--backend", "xnulinux", "--input-in", xnu_in, "--text", "a", "--json"])
        run_ctl(["input", "key", "--backend", "xnulinux", "--input-in", xnu_in, "--key", "enter", "--json"])
        ev_bytes = open(xnu_in, "rb").read()
        assert len(ev_bytes) > 0 and len(ev_bytes) % 8 == 0
        apps_xnu = run_ctl(["apps", "list", "--backend", "xnulinux", "--control-sock", xnu_ctl, "--json"])
        assert apps_xnu["count"] == 1 and apps_xnu["apps"][0]["bundle_id"] == "org.puredarwin.demo"
        launch_xnu = run_ctl(["apps", "launch", "--backend", "xnulinux", "--control-sock", xnu_ctl, "--bundle-id", "org.puredarwin.demo", "--json"])
        assert launch_xnu["ok"] is True

        # 7. remote-mac end-to-end (check-tcc + list-apps + launch + stream screenshot + input)
        tcc = run_ctl(["check-tcc", "--host-cmd", mock_rmac, "--json"])
        assert tcc["ok"] is True and tcc["tcc"]["screen_recording_granted"] is True
        apps_rm = run_ctl(["apps", "list", "--backend", "remote-mac", "--host-cmd", mock_rmac, "--ios-only", "--json"])
        assert apps_rm["count"] == 1 and apps_rm["apps"][0]["bundle_id"] == "com.apple.clock"
        launch_rm = run_ctl(["apps", "launch", "--backend", "remote-mac", "--host-cmd", mock_rmac, "--bundle-id", "com.apple.clock", "--json"])
        assert launch_rm["ok"] is True
        rm_png = os.path.join(tmp, "rmac.png")
        r = run_ctl(["screenshot", "--backend", "remote-mac", "--host-cmd", mock_rmac, "--bundle-id", "com.apple.clock", "--out", rm_png, "--json"])
        assert r["ok"] is True
        check_png(rm_png, 40, 30)
        run_ctl(["input", "tap", "--backend", "remote-mac", "--host-cmd", mock_rmac, "--x", "0.4", "--y", "0.6", "--json"])
        run_ctl(["input", "text", "--backend", "remote-mac", "--host-cmd", mock_rmac, "--text", "hi", "--json"])
        rmac_evs = [json.loads(ln) for ln in open(rmac_log, "r", encoding="utf-8") if ln.strip()]
        rmac_types = {e["type"] for e in rmac_evs}
        assert {"mouse_down", "mouse_up", "text", "quit"}.issubset(rmac_types), rmac_types

        # 8. Real MCP server (NDJSON framing) covering initialize, tools/list, and tools/call across backends + vault_inspect
        vault_dir = os.path.join(tmp, "vault")
        os.makedirs(os.path.join(vault_dir, "manifests"), exist_ok=True)
        os.makedirs(os.path.join(vault_dir, "ipsw"), exist_ok=True)
        asset_file = os.path.join(vault_dir, "ipsw", "placeholder.bin")
        open(asset_file, "wb").write(b"synthetic-byo-placeholder")
        asset_sha = hashlib.sha256(b"synthetic-byo-placeholder").hexdigest()
        good_manifest = os.path.join(vault_dir, "manifests", "good.json")
        with open(good_manifest, "w", encoding="utf-8") as fh:
            json.dump({
                "schema": "onix-apple-vault-manifest-v1",
                "vault_root": vault_dir,
                "assets": [{"kind": "ipsw", "path": "ipsw/placeholder.bin", "sha256": asset_sha}],
                "non_claims": ["synthetic smoke fixture only; zero proprietary Apple binaries"],
            }, fh)

        ndjson_reqs = [
            {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
                "protocolVersion": "2024-11-05", "capabilities": {}, "clientInfo": {"name": "smoke", "version": "0.1"}
            }},
            {"jsonrpc": "2.0", "method": "notifications/initialized"},
            {"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}},
            {"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {
                "name": "devices_list",
                "arguments": {"ring": ring_path, "qmp": qmp_sock, "fb_dump": xnu_fb, "host_cmd": mock_rmac},
            }},
            {"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {
                "name": "apps_list",
                "arguments": {"backend": "vphone", "vphoned_unix": vphoned_sock},
            }},
            {"jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": {
                "name": "device_screenshot",
                "arguments": {"backend": "x86sim", "ring": ring_path, "include_base64": True},
            }},
            {"jsonrpc": "2.0", "id": 6, "method": "tools/call", "params": {
                "name": "device_input",
                "arguments": {"backend": "xnulinux", "action": "tap", "x": 0.3, "y": 0.7, "input_in": xnu_in},
            }},
            {"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": {
                "name": "vault_inspect",
                "arguments": {"manifest": good_manifest},
            }},
        ]
        mcp_proc = subprocess.run(
            [ctl_bin, "mcp-serve"],
            input="".join(json.dumps(r) + "\n" for r in ndjson_reqs),
            capture_output=True,
            text=True,
            timeout=20,
            check=True,
        )
        resps = {r["id"]: r for r in (json.loads(l) for l in mcp_proc.stdout.splitlines() if l.strip()) if "id" in r}
        assert resps[1]["result"]["serverInfo"]["name"] == "onix-darwin-ctl"
        tool_names = [t["name"] for t in resps[2]["result"]["tools"]]
        expected_tools = [
            "devices_list", "backend_capabilities", "apps_list", "apps_launch",
            "device_screenshot", "device_input", "vault_inspect",
        ]
        assert tool_names == expected_tools, tool_names
        assert set(resps[3]["result"]["structuredContent"]["ready_backends"]) == {"x86sim", "vphone", "xnulinux", "remote-mac"}
        assert resps[4]["result"]["structuredContent"]["apps"][0]["bundle_id"] == "com.example.vphone"
        shot_b64 = resps[5]["result"]["structuredContent"]["base64"]
        assert base64.b64decode(shot_b64)[:8] == PNG_SIG
        assert resps[6]["result"]["structuredContent"]["ok"] is True
        assert resps[7]["result"]["structuredContent"]["ok"] is True and resps[7]["result"]["structuredContent"]["checked_hashes"] == 1

        # 9. Real MCP server (Content-Length framing)
        def frame_cl(obj):
            b = json.dumps(obj, separators=(",", ":")).encode("utf-8")
            return f"Content-Length: {len(b)}\r\n\r\n".encode("ascii") + b

        cl_input = (
            frame_cl({"jsonrpc": "2.0", "id": 10, "method": "initialize", "params": {"protocolVersion": "2024-11-05"}})
            + frame_cl({"jsonrpc": "2.0", "id": 11, "method": "tools/call", "params": {
                "name": "backend_capabilities",
                "arguments": {"backend": "remote-mac"},
            }})
        )
        cl_proc = subprocess.run(
            [ctl_bin, "mcp-serve"],
            input=cl_input,
            capture_output=True,
            timeout=20,
            check=True,
        )
        raw_out = cl_proc.stdout
        cl_resps = []
        pos = 0
        while pos < len(raw_out):
            sep = raw_out.find(b"\r\n\r\n", pos)
            assert sep > pos, f"Missing Content-Length separator in {raw_out[pos:]!r}"
            hdr = raw_out[pos:sep].decode("ascii")
            assert hdr.lower().startswith("content-length:"), hdr
            length = int(hdr.split(":", 1)[1].strip())
            body_start = sep + 4
            cl_resps.append(json.loads(raw_out[body_start : body_start + length].decode("utf-8")))
            pos = body_start + length
        assert len(cl_resps) == 2
        assert cl_resps[0]["id"] == 10 and cl_resps[1]["id"] == 11
        assert cl_resps[1]["result"]["structuredContent"]["capabilities"]["tcc_check"] is True

        # 10. onix-ios-launch --backend auto (with onix-darwin-ctl AND safe fallback)
        launchers = []
        if pkg_launch and os.path.isfile(pkg_launch):
            launchers.append((pkg_launch, []))

        for exe, prefix in launchers:
            env_ctl = os.environ.copy()
            env_ctl["ONIX_DARWIN_CTL_BIN"] = ctl_bin
            env_ctl["ONIX_VPHONE_QMP"] = qmp_sock
            env_ctl["ONIX_VPHONE_UNIX"] = vphoned_sock
            env_ctl["ONIX_DARWIN_BACKEND_ORDER"] = "vphone,x86sim,xnulinux,remote-mac"
            p_auto = subprocess.run(
                [exe, *prefix, "--backend", "auto", "--dry-run"],
                capture_output=True,
                text=True,
                env=env_ctl,
                timeout=15,
                check=True,
            )
            plan = json.loads(p_auto.stdout)
            assert plan["ok"] is True and plan["resolved_backend"] == "vphone" and plan["resolver"] == "onix-darwin-ctl", plan

            # Fallback test when onix-darwin-ctl is unavailable
            env_fb = os.environ.copy()
            env_fb["ONIX_DARWIN_CTL_BIN"] = "/nonexistent-ctl"
            p_fb = subprocess.run(
                [exe, *prefix, "--backend", "auto", "--host", "mock-mac", "--dry-run"],
                capture_output=True,
                text=True,
                env=env_fb,
                timeout=15,
                check=True,
            )
            plan_fb = json.loads(p_fb.stdout)
            assert plan_fb["ok"] is True and plan_fb["resolved_backend"] == "remote-mac" and plan_fb["resolver"] == "fallback", plan_fb

            p_fb_xnu = subprocess.run(
                [exe, *prefix, "--backend", "auto", "--socket", os.path.join(tmp, "xnu.sock"), "--dry-run"],
                capture_output=True,
                text=True,
                env=env_fb,
                timeout=15,
                check=True,
            )
            plan_xnu = json.loads(p_fb_xnu.stdout)
            assert plan_xnu["ok"] is True and plan_xnu["resolved_backend"] == "xnulinux" and plan_xnu["resolver"] == "fallback", plan_xnu

        print("device-backend-smoke: ALL 4 backends, MCP (NDJSON + Content-Length), auto-select, and license firewall PASSED!")
    finally:
        simhid_srv.close()
        qmp_srv.close()
        vph_srv.close()
        xnu_srv.close()
PYTEST

      echo "device-backend-smoke passed" > "$out"
    '';
}
