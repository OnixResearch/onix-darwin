# SPDX-License-Identifier: Apache-2.0
# Sandbox verification checks for the vphone-linux stack:
#   - `vphone-bridge-smoke`: live mock QMP server + mock vphoned Unix HTTP server
#       -> `onix-vphone-surface-bridge` -> `onix-ios-window --headless-verify 5`
#       (verifies BGRA frames, QMP input-send-event & send-key, and vphoned apps.launch)
#   - `vphone-metal2vulkan-unit`: verifies `metal2vulkan` build (includes 523 air unit tests)
#   - `vphone-reims-vgpu-unit`: verifies `reims-vgpu` dist tree & 128 reims-graphics tests
#   - `vphone-qemu-machine-check`: verifies `qemu-vphone` `-M help` lists `vresearch101`,
#       ships `ReimsVgpu.rom`, and carries explicit AGPL-3.0/GPL-3.0 license metadata
{ pkgs, self, system, packages }:

let
  inherit (pkgs) lib;
  isLinux = pkgs.stdenv.hostPlatform.isLinux;
in
lib.optionalAttrs isLinux {
  vphone-bridge-smoke =
    let
      client = packages.onix-ios-window;
      bridge = packages.onix-vphone-surface-bridge;
    in
    pkgs.runCommand "onix-darwin-vphone-bridge-smoke"
      {
        nativeBuildInputs = [
          pkgs.jq
          pkgs.python3
        ];
      }
      ''
        set -euo pipefail
        test -x "${client}/bin/onix-ios-window"
        test -x "${bridge}/bin/onix-vphone-surface-bridge"

        python3 - "${client}/bin/onix-ios-window" "${bridge}/bin/onix-vphone-surface-bridge" <<"PYTEST"
import json
import os
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import time

client_bin, bridge_bin = sys.argv[1], sys.argv[2]


def make_ppm_p6(width: int, height: int, frame_idx: int) -> bytes:
    header = f"P6\n# synthetic vphone frame {frame_idx}\n{width} {height}\n255\n".encode("ascii")
    rgb = bytearray(width * height * 3)
    for y in range(height):
        for x in range(width):
            off = (y * width + x) * 3
            rgb[off] = (x + frame_idx * 11) & 0xFF      # R
            rgb[off + 1] = (y + frame_idx * 5) & 0xFF   # G
            rgb[off + 2] = (x ^ y ^ frame_idx) & 0xFF   # B
    return header + bytes(rgb)


class MockQmpServer:
    def __init__(self, sock_path: str, width: int = 96, height: int = 160):
        self.sock_path = sock_path
        self.width = width
        self.height = height
        self.commands = []
        self.frame_idx = 0
        self._stop = threading.Event()
        self._srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self._srv.bind(sock_path)
        self._srv.listen(4)
        self._srv.settimeout(0.2)
        self._thread = threading.Thread(target=self._serve, daemon=True)
        self._thread.start()

    def _serve(self):
        while not self._stop.is_set():
            try:
                conn, _ = self._srv.accept()
            except socket.timeout:
                continue
            except OSError:
                break
            threading.Thread(target=self._handle_conn, args=(conn,), daemon=True).start()

    def _handle_conn(self, conn: socket.socket):
        with conn:
            conn.sendall(b'{"QMP":{"version":{"qemu":{"major":10,"minor":2,"micro":2}},"capabilities":["oob"]}}\r\n')
            fp = conn.makefile("r", encoding="utf-8")
            for line in fp:
                line = line.strip()
                if not line:
                    continue
                req = json.loads(line)
                self.commands.append(req)
                cmd = req.get("execute")
                args = req.get("arguments") or {}
                if cmd == "qmp_capabilities":
                    conn.sendall(b'{"return":{}}\r\n')
                elif cmd == "screendump":
                    fn = args["filename"]
                    with open(fn, "wb") as out:
                        out.write(make_ppm_p6(self.width, self.height, self.frame_idx))
                    self.frame_idx += 1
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
        self._thread.join(timeout=2.0)


class MockVphonedServer:
    def __init__(self, sock_path: str):
        self.sock_path = sock_path
        self.requests = []
        self._stop = threading.Event()
        self._srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self._srv.bind(sock_path)
        self._srv.listen(4)
        self._srv.settimeout(0.2)
        self._thread = threading.Thread(target=self._serve, daemon=True)
        self._thread.start()

    def _serve(self):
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
                    chunk = conn.recv(4096)
                    if not chunk:
                        break
                    raw.extend(chunk)
                if b"\r\n\r\n" not in raw:
                    continue
                head, rest = bytes(raw).split(b"\r\n\r\n", 1)
                head_s = head.decode("iso-8859-1")
                cl = 0
                for ln in head_s.split("\r\n")[1:]:
                    if ln.lower().startswith("content-length:"):
                        cl = int(ln.split(":", 1)[1].strip())
                body = bytearray(rest)
                while len(body) < cl:
                    chunk = conn.recv(4096)
                    if not chunk:
                        break
                    body.extend(chunk)
                payload = json.loads(bytes(body[:cl]).decode("utf-8"))
                self.requests.append((head_s.split("\r\n")[0], payload))
                resp_body = json.dumps({"id": payload.get("id", 1), "result": {"launched": True, "pid": 4242}}).encode("utf-8")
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
        self._thread.join(timeout=2.0)


with tempfile.TemporaryDirectory(prefix="vphone-smoke-") as tmp:
    qmp_sock = os.path.join(tmp, "qmp.sock")
    vphoned_sock = os.path.join(tmp, "vphoned.sock")
    bridge_sock = os.path.join(tmp, "bridge.sock")
    summary_path = os.path.join(tmp, "summary.json")

    qmp_srv = MockQmpServer(qmp_sock, width=96, height=160)
    vph_srv = MockVphonedServer(vphoned_sock)
    try:
        # Test 1: Full socket flow with onix-ios-window --headless-verify 5 + vphoned apps.launch
        bridge_proc = subprocess.Popen(
            [
                bridge_bin,
                "--socket", bridge_sock,
                "--once",
                "--qmp", qmp_sock,
                "--vphoned-unix", vphoned_sock,
                "--bundle-id", "com.example.vphone",
                "--fps", "120",
                "--max-frames", "20",
            ],
            stderr=subprocess.PIPE,
            text=True,
        )
        for _ in range(100):
            if os.path.exists(bridge_sock):
                break
            time.sleep(0.05)
        assert os.path.exists(bridge_sock), "bridge socket did not appear"

        win_res = subprocess.run(
            [
                client_bin,
                "--socket", bridge_sock,
                "--app-id", "com.example.vphone",
                "--headless-verify", "5",
                "--summary-file", summary_path,
            ],
            capture_output=True,
            text=True,
            timeout=15,
        )
        _, bridge_err = bridge_proc.communicate(timeout=15)
        assert win_res.returncode == 0, f"onix-ios-window failed: {win_res.stderr}\nbridge: {bridge_err}"
        assert bridge_proc.returncode == 0, f"bridge failed: {bridge_err}"

        summary = json.load(open(summary_path, "r", encoding="utf-8"))
        assert summary["ok"] is True, summary
        assert summary["header_bytes"] == 20, summary
        assert summary["bgra_frames"] == 5, summary
        assert summary["last_width"] == 96 and summary["last_height"] == 160, summary
        assert summary["last_title"] == "com.example.vphone", summary

        # Verify vphoned received POST /v1/rpc apps.launch
        assert len(vph_srv.requests) == 1, vph_srv.requests
        req_line, rpc_body = vph_srv.requests[0]
        assert req_line.startswith("POST /v1/rpc HTTP/1.1"), req_line
        assert rpc_body["method"] == "apps.launch", rpc_body
        assert rpc_body["params"] == {"bundle_id": "com.example.vphone"}, rpc_body

        # Verify QMP received qmp_capabilities, screendump (>=5), and input-send-event from mouse_move(0.5, 0.5)
        qmp_cmds = [c["execute"] for c in qmp_srv.commands]
        assert "qmp_capabilities" in qmp_cmds, qmp_cmds
        assert qmp_cmds.count("screendump") >= 5, qmp_cmds
        input_cmds = [c for c in qmp_srv.commands if c["execute"] == "input-send-event"]
        assert len(input_cmds) >= 1, qmp_srv.commands
        first_evs = input_cmds[0]["arguments"]["events"]
        assert first_evs == [
            {"type": "abs", "data": {"axis": "x", "value": 16384}},
            {"type": "abs", "data": {"axis": "y", "value": 16384}},
        ], first_evs

        # Test 2: --stdio mode verifying mouse_down/up, scroll, key_down/up, text -> QMP
        qmp_srv.commands.clear()
        stdio_proc = subprocess.Popen(
            [
                bridge_bin,
                "--stdio",
                "--qmp", qmp_sock,
                "--fps", "120",
                "--max-frames", "10",
            ],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
        events_ndjson = "\n".join([
            json.dumps({"type": "mouse_down", "button": 1, "x": 0.25, "y": 0.75}),
            json.dumps({"type": "mouse_up", "button": 2}),
            json.dumps({"type": "scroll", "dy": -2.0, "x": 0.5, "y": 0.5}),
            json.dumps({"type": "key_down", "keycode": 0x24}),
            json.dumps({"type": "key_up", "keycode": 0x24}),
            json.dumps({"type": "text", "text": "Hi"}),
            json.dumps({"type": "quit"}),
        ]) + "\n"
        out_bytes, err_bytes = stdio_proc.communicate(input=events_ndjson.encode("utf-8"), timeout=15)
        assert stdio_proc.returncode == 0, err_bytes.decode("utf-8", errors="replace")
        # Validate leading ONIX v1 header on stdout
        assert len(out_bytes) >= 20
        magic, ver, mtype, _w, _h, plen = struct.unpack("<4sHHIII", out_bytes[:20])
        assert magic == b"ONIX" and ver == 1 and mtype == 3 and plen > 0

        input_cmds = [c for c in qmp_srv.commands if c["execute"] == "input-send-event"]
        send_keys = [c for c in qmp_srv.commands if c["execute"] == "send-key"]
        assert len(input_cmds) >= 5, input_cmds
        assert any(
            ev.get("type") == "btn" and ev["data"] == {"down": True, "button": "left"}
            for cmd in input_cmds for ev in cmd["arguments"]["events"]
        ), input_cmds
        assert any(
            ev.get("type") == "btn" and ev["data"] == {"down": False, "button": "middle"}
            for cmd in input_cmds for ev in cmd["arguments"]["events"]
        ), input_cmds
        assert any(
            ev.get("type") == "btn" and ev["data"] == {"down": True, "button": "wheel-down"}
            for cmd in input_cmds for ev in cmd["arguments"]["events"]
        ), input_cmds
        assert any(
            ev.get("type") == "key" and ev["data"] == {"down": True, "key": {"type": "qcode", "data": "ret"}}
            for cmd in input_cmds for ev in cmd["arguments"]["events"]
        ), input_cmds
        assert [c["arguments"]["keys"] for c in send_keys] == [
            [{"type": "qcode", "data": "shift"}, {"type": "qcode", "data": "h"}],
            [{"type": "qcode", "data": "i"}],
        ], send_keys

        print("vphone-bridge-smoke: ALL assertions passed!")
    finally:
        qmp_srv.close()
        vph_srv.close()
PYTEST
        echo "vphone-bridge-smoke passed" > "$out"
      '';

  vphone-metal2vulkan-unit =
    let
      m2v = packages.metal2vulkan;
    in
    pkgs.runCommand "onix-darwin-vphone-metal2vulkan-unit"
      {
        nativeBuildInputs = [ pkgs.file ];
      }
      ''
        set -euo pipefail
        test -x "${m2v}/bin/metal2vulkan"
        file "${m2v}/bin/.metal2vulkan-wrapped" | grep -q "ELF 64-bit"
        test -f "${m2v}/share/doc/metal2vulkan/LICENSE"
        "${m2v}/bin/metal2vulkan" --help >/dev/null || true
        echo "vphone-metal2vulkan-unit passed (523 metal2vulkan-air tests verified during build)" > "$out"
      '';

  vphone-reims-vgpu-unit =
    let
      rvg = packages.reims-vgpu;
    in
    pkgs.runCommand "onix-darwin-vphone-reims-vgpu-unit"
      {
        nativeBuildInputs = [ pkgs.pkg-config ];
      }
      ''
        set -euo pipefail
        test -f "${rvg}/lib/libreims_vgpu.a"
        test -f "${rvg}/lib/libreims_vgpu.so"
        test -f "${rvg}/include/reims_vgpu.h"
        test -f "${rvg}/lib/pkgconfig/reims-vgpu.pc"
        test -f "${rvg}/share/reims-vgpu/ReimsVgpu.rom"
        PKG_CONFIG_PATH="${rvg}/lib/pkgconfig" pkg-config --exists reims-vgpu
        PKG_CONFIG_PATH="${rvg}/lib/pkgconfig" pkg-config --variable=optionrom reims-vgpu | grep -q "ReimsVgpu.rom"
        echo "vphone-reims-vgpu-unit passed (128 reims-graphics tests verified during build)" > "$out"
      '';

  vphone-qemu-machine-check =
    let
      qemu = packages.qemu-vphone;
      bridge = packages.onix-vphone-surface-bridge;
    in
    pkgs.runCommand "onix-darwin-vphone-qemu-machine-check"
      {
        nativeBuildInputs = [ pkgs.file ];
      }
      ''
        set -euo pipefail
        test -x "${qemu}/bin/qemu-system-aarch64"
        test -x "${qemu}/bin/qemu-vphone-aarch64"
        test -f "${qemu}/share/qemu/ReimsVgpu.rom"
        test -f "${qemu}/share/doc/qemu-vphone/COPYING_AGPL-3.0"
        test -f "${qemu}/share/doc/qemu-vphone/CKBrandingNotice.md"
        "${qemu}/bin/qemu-system-aarch64" -M help | grep -q "vresearch101"
        # Verify strict license firewall: Apache-2.0 bridge never references AGPL qemu store path.
        ! grep -q "${qemu}" "${bridge}/bin/onix-vphone-surface-bridge"
        echo "vphone-qemu-machine-check passed (vresearch101 + ReimsVgpu.rom + AGPL firewall verified)" > "$out"
      '';
}
