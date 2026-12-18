#!/usr/bin/env python3
"""
Local self-test for onix-ios-window and onix-ios-launch:
  1. BGRA + META_JSON -> --headless-verify 5 (stdio) + NDJSON mouse_move/quit verification
  2. Real JPEG (encoded via cjpeg) + META_JSON -> --headless-verify 3 (stdio)
  3. Negative tests: bad magic + corrupt JPEG -> non-zero exit & ok=false JSON
  4. AF_UNIX socket + SCM_RIGHTS FRAME_DMABUF_FD + BGRA + bidirectional NDJSON
  5. onix-ios-launch install-desktop -> validates generated .desktop entry
"""
import array
import json
import os
import socket
import struct
import subprocess
import sys
import tempfile
import threading

DIR = os.path.dirname(os.path.abspath(__file__))
WIN_BIN = os.environ.get("ONIX_IOS_WINDOW_BIN", os.path.join(DIR, "onix-ios-window"))
LAUNCH_BIN = os.environ.get("ONIX_IOS_LAUNCH_BIN", os.path.join(DIR, "onix-ios-launch"))

MAGIC = b"ONIX"
VERSION = 1
MSG_BGRA = 1
MSG_JPEG = 2
MSG_META = 3
MSG_DMABUF = 4


def pack_msg(msg_type: int, w: int, h: int, payload: bytes) -> bytes:
    hdr = struct.pack("<4sHHIII", MAGIC, VERSION, msg_type, w, h, len(payload))
    assert len(hdr) == 20
    return hdr + payload


def make_bgra_frame(w: int, h: int, seed: int) -> bytes:
    buf = bytearray(w * h * 4)
    for y in range(h):
        for x in range(w):
            off = (y * w + x) * 4
            buf[off + 0] = (x + seed * 17) & 0xFF
            buf[off + 1] = (y + seed * 31) & 0xFF
            buf[off + 2] = ((x ^ y) + seed * 7) & 0xFF
            buf[off + 3] = 255
    return bytes(buf)


def make_jpeg_frame(w: int, h: int, seed: int, cjpeg_bin: str) -> bytes:
    ppm_hdr = f"P6\n{w} {h}\n255\n".encode("ascii")
    rgb = bytearray(w * h * 3)
    for y in range(h):
        for x in range(w):
            off = (y * w + x) * 3
            rgb[off + 0] = (x * 4 + seed * 23) & 0xFF
            rgb[off + 1] = (y * 4 + seed * 13) & 0xFF
            rgb[off + 2] = ((x + y) * 2 + seed * 5) & 0xFF
    res = subprocess.run(
        [cjpeg_bin, "-quality", "85"],
        input=ppm_hdr + bytes(rgb),
        capture_output=True,
        check=True,
    )
    return res.stdout


def test_bgra_stdio():
    meta = json.dumps({"event": "ready", "title": "Clock", "bundle_id": "com.apple.clock"}).encode()
    stream = bytearray()
    stream += pack_msg(MSG_META, 0, 0, meta)
    for i in range(5):
        stream += pack_msg(MSG_BGRA, 32, 24, make_bgra_frame(32, 24, i))
        if i == 2:
            stream += pack_msg(MSG_META, 0, 0, b'{"event":"heartbeat","seq":2}')

    proc = subprocess.run(
        [WIN_BIN, "--headless-verify", "5"],
        input=bytes(stream),
        capture_output=True,
        check=True,
    )
    summary = json.loads(proc.stderr.decode())
    assert summary["ok"] is True, summary
    assert summary["header_bytes"] == 20
    assert summary["frames_decoded"] == 5
    assert summary["bgra_frames"] == 5
    assert summary["meta_frames"] == 2
    assert summary["last_width"] == 32 and summary["last_height"] == 24
    assert summary["last_title"] == "Clock"

    events = [json.loads(line) for line in proc.stdout.decode().strip().splitlines()]
    assert events == [
        {"type": "mouse_move", "x": 0.5, "y": 0.5},
        {"type": "quit"},
    ], events
    print("[PASS] test_bgra_stdio:", json.dumps(summary))


def test_jpeg_stdio(cjpeg_bin: str):
    meta = json.dumps({"event": "ready", "title": "Weather"}).encode()
    stream = bytearray()
    stream += pack_msg(MSG_META, 0, 0, meta)
    for i in range(3):
        jpg = make_jpeg_frame(64, 48, i, cjpeg_bin)
        stream += pack_msg(MSG_JPEG, 64, 48, jpg)

    proc = subprocess.run(
        [WIN_BIN, "--headless-verify", "3"],
        input=bytes(stream),
        capture_output=True,
        check=True,
    )
    summary = json.loads(proc.stderr.decode())
    assert summary["ok"] is True, summary
    assert summary["jpeg_frames"] == 3
    assert summary["meta_frames"] == 1
    assert summary["last_width"] == 64 and summary["last_height"] == 48
    assert summary["last_title"] == "Weather"
    print("[PASS] test_jpeg_stdio:", json.dumps(summary))


def test_negative_cases():
    # Bad magic
    p1 = subprocess.run(
        [WIN_BIN, "--headless-verify", "1"],
        input=b"NOPE" + b"\x00" * 16,
        capture_output=True,
    )
    assert p1.returncode != 0
    s1 = json.loads(p1.stderr.decode())
    assert s1["ok"] is False and "invalid magic" in s1["error"]

    # Corrupt JPEG
    p2 = subprocess.run(
        [WIN_BIN, "--headless-verify", "1"],
        input=pack_msg(MSG_JPEG, 16, 16, b"not-a-valid-jpeg-stream"),
        capture_output=True,
    )
    assert p2.returncode != 0
    s2 = json.loads(p2.stderr.decode())
    assert s2["ok"] is False and "libjpeg" in s2["error"]
    print("[PASS] test_negative_cases: bad_magic + corrupt_jpeg rejected cleanly")


def test_unix_socket_dmabuf_and_bidir():
    with tempfile.TemporaryDirectory() as td:
        sock_path = os.path.join(td, "xnudrmd.sock")
        srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        srv.bind(sock_path)
        srv.listen(1)

        received_events = []

        def server_worker():
            conn, _ = srv.accept()
            with conn:
                # 1. META_JSON
                conn.sendall(pack_msg(MSG_META, 0, 0, b'{"event":"ready","title":"XnuLinux Surface"}'))
                # 2. FRAME_DMABUF_FD via SCM_RIGHTS (memfd)
                mfd = os.memfd_create("fake_dmabuf")
                try:
                    os.write(mfd, make_bgra_frame(16, 16, 42))
                    meta = b'{"stride":64,"format":"XR24","offset":0,"modifier":0}'
                    frame = pack_msg(MSG_DMABUF, 16, 16, meta)
                    conn.sendmsg(
                        [frame],
                        [(socket.SOL_SOCKET, socket.SCM_RIGHTS, array.array("i", [mfd]))],
                    )
                finally:
                    os.close(mfd)
                # 3. FRAME_BGRA
                conn.sendall(pack_msg(MSG_BGRA, 16, 16, make_bgra_frame(16, 16, 99)))
                # Read client NDJSON events until EOF/quit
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

        proc = subprocess.run(
            [LAUNCH_BIN, "--backend", "xnulinux", "--socket", sock_path, "--headless-verify", "2"],
            capture_output=True,
            check=True,
        )
        th.join(timeout=5.0)
        summary = json.loads(proc.stderr.decode())
        assert summary["ok"] is True, summary
        assert summary["dmabuf_frames"] == 1
        assert summary["bgra_frames"] == 1
        assert summary["meta_frames"] == 1
        assert summary["last_title"] == "XnuLinux Surface"
        assert received_events == [
            {"type": "mouse_move", "x": 0.5, "y": 0.5},
            {"type": "quit"},
        ], received_events
        print("[PASS] test_unix_socket_dmabuf_and_bidir:", json.dumps(summary), "events:", received_events)


def test_install_desktop():
    with tempfile.TemporaryDirectory() as td:
        out = subprocess.check_output(
            [
                LAUNCH_BIN,
                "install-desktop",
                "--bundle-id", "com.apple.clock",
                "--name", "Clock (iOS)",
                "--host", "cproof-brittonr",
                "--output-dir", td,
            ],
            text=True,
        ).strip()
        assert out == os.path.join(td, "onix-ios-com.apple.clock.desktop"), out
        content = open(out).read()
        assert "Name=Clock (iOS)" in content
        assert "StartupWMClass=com.apple.clock" in content
        assert "--backend remote-mac --host cproof-brittonr --bundle-id com.apple.clock" in content
        print("[PASS] test_install_desktop:", out)


def main():
    cjpeg = sys.argv[1] if len(sys.argv) > 1 else "cjpeg"
    test_bgra_stdio()
    test_jpeg_stdio(cjpeg)
    test_negative_cases()
    test_unix_socket_dmabuf_and_bidir()
    test_install_desktop()
    print("ALL LOCAL TESTS PASSED")


if __name__ == "__main__":
    main()
