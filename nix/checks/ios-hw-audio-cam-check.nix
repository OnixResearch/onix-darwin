# SPDX-License-Identifier: Apache-2.0
# Pure-sandbox checks for onix-ios-hw-bridge v0.2.0 bidirectional PipeWire audio
# & zero-copy ONIXCAM1 camera ring bridge:
#   - Apache-2.0 closure firewall (exportReferencesGraph, zero x86sim/qemu-vphone store refs)
#   - Pure C11 onix-ios-cam-ring (--pattern colorbars & gradient, BGRA & YUYV, 64-byte ONIXCAM1 header,
#     advancing seq >= 5, exact width*height*4 BGRA payload, bit-for-bit FNV-1a 64-bit checksum)
#   - onix-ios-hw-bridge camera-bridge (--device test-pattern --frames 3 --json + live cam-ctl.sock NDJSON)
#   - onix-ios-hw-bridge audio-bridge (--backend loopback --test-frames 16 --json bidirectional PCM round-trip)
#   - onix-ios-hw-bridge audio-bridge (--dry-run --app Swiftfin PipeWire application.name & media.role props)
#   - onix-ios-hw-bridge audio-bridge (--tap-sock `<BII` CoreAudio tap protocol OPEN->DATA->MIC_DATA->MIC_OFF->CLOSE)
#   - onix-ios-hw-bridge audio-control (--volume/--mute/--unmute/--status --dry-run + bounds check)
#   - onix-ios-hw-bridge media-status (unified audio + V4L2 + ONIXCAM1 ring telemetry JSON)
{ pkgs, self, system, packages }:

let
  inherit (pkgs) lib;
in
lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
  ios-hw-audio-cam-check =
    let
      hwBridge =
        packages.onix-ios-hw-bridge
          or (import ../packages/onix-ios-hw-bridge.nix { inherit pkgs system; }).onix-ios-hw-bridge;
    in
    pkgs.runCommand "onix-darwin-ios-hw-audio-cam-check"
      {
        nativeBuildInputs = [
          pkgs.file
          pkgs.jq
          pkgs.python3
        ];
        exportReferencesGraph = [
          "hw-bridge-refs"
          hwBridge
        ];
      }
      ''
        set -euo pipefail

        # 1. Apache-2.0 license firewall & binary sanity
        test "${hwBridge.meta.license.spdxId}" = "Apache-2.0"
        test "${hwBridge.version}" = "0.2.0"
        test -x "${hwBridge}/bin/onix-ios-hw-bridge"
        test -x "${hwBridge}/bin/onix-ios-cam-ring"
        file "${hwBridge}/bin/onix-ios-cam-ring" | grep -q "ELF 64-bit"

        python3 - "${hwBridge}" hw-bridge-refs <<"PYFW"
import sys

pkg_out, graph_path = sys.argv[1:3]
lines = [
    line.strip()
    for line in open(graph_path, "r", encoding="utf-8")
    if line.strip().startswith("/nix/store/")
]
for sp in lines:
    if sp == pkg_out:
        continue
    low = sp.lower()
    assert "x86sim" not in low, f"LICENSE FIREWALL VIOLATION: closure references {sp}"
    assert "qemu-vphone" not in low and "vphone" not in low, (
        f"LICENSE FIREWALL VIOLATION: closure references {sp}"
    )
print(f"[PASS] Apache-2.0 closure firewall verified for {pkg_out} ({len(lines)} store paths)")
PYFW

        # 2. Pure-sandbox end-to-end audio & camera bridge verification suite
        tmp="$(mktemp -d)"
        trap 'rm -rf "$tmp"' EXIT

        python3 - "${hwBridge}/bin/onix-ios-hw-bridge" "${hwBridge}/bin/onix-ios-cam-ring" "$tmp" <<"PYTEST"
import json
import math
import os
import socket
import struct
import subprocess
import sys
import time
import zlib

bridge_bin, cam_ring_bin, tmp = sys.argv[1:4]

HDR_STRUCT = struct.Struct("<8sIIIII4sIIQQII")
assert HDR_STRUCT.size == 64

TAP_HDR = struct.Struct("<BII")
TAP_OPEN_PAY = struct.Struct("<II")


def fnv1a_64(data: bytes) -> int:
    h = 0xCBF29CE484222325
    for b in data:
        h ^= b
        h = (h * 0x100000001B3) & 0xFFFFFFFFFFFFFFFF
    return h


def run_cmd(argv: list[str], *, expect_rc: int | None = 0) -> subprocess.CompletedProcess[str]:
    proc = subprocess.run(
        argv,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        check=False,
        timeout=30,
    )
    if expect_rc is not None and proc.returncode != expect_rc:
        raise AssertionError(
            f"command returned {proc.returncode} (expected {expect_rc}): {argv}\n"
            f"STDOUT:\n{proc.stdout}\nSTDERR:\n{proc.stderr}"
        )
    return proc


def recv_exact(sock: socket.socket, n: int) -> bytes:
    buf = bytearray()
    while len(buf) < n:
        chunk = sock.recv(n - len(buf))
        if not chunk:
            raise EOFError(f"short socket read: got {len(buf)}/{n}")
        buf.extend(chunk)
    return bytes(buf)


def connect_unix(path: str, timeout: float = 5.0) -> socket.socket:
    s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    s.settimeout(timeout)
    prev = os.getcwd()
    try:
        os.chdir(os.path.dirname(path))
        s.connect(os.path.basename(path))
    finally:
        os.chdir(prev)
    return s


# ==============================================================================
# Test 1: Pure C11 onix-ios-cam-ring (--pattern colorbars BGRA + gradient YUYV)
# ==============================================================================
cb_ring = os.path.join(tmp, "colorbars.ring")
cb_summary = os.path.join(tmp, "colorbars-summary.json")
run_cmd([
    cam_ring_bin,
    "--pattern", "colorbars",
    "--width", "320",
    "--height", "240",
    "--fps", "120",
    "--frames", "5",
    "--ring", cb_ring,
    "--summary-file", cb_summary,
])

summary = json.load(open(cb_summary, "r", encoding="utf-8"))
assert summary["ok"] is True
assert summary["magic"] == "ONIXCAM1"
assert summary["frames_written"] == 5
assert summary["seq"] >= 5
assert summary["width"] == 320 and summary["height"] == 240
assert summary["stride"] == 320 * 4
assert summary["fourcc"] == "BGRA"
assert summary["frame_bytes"] == 320 * 240 * 4
assert summary["ring_path"] == cb_ring
assert summary["fps"] > 0.0
assert summary["pixel_checksum_u64"] != 0

raw_ring = open(cb_ring, "rb").read()
(
    magic, ver, hdr_sz, w, h, stride, fourcc,
    ring_slots, frame_bytes, seq, ts_ns, active_slot, flags
) = HDR_STRUCT.unpack_from(raw_ring, 0)
assert magic == b"ONIXCAM1", f"bad magic: {magic!r}"
assert ver == 1
assert hdr_sz == 64
assert (w, h, stride) == (320, 240, 320 * 4)
assert fourcc == b"BGRA"
assert ring_slots == 3
assert frame_bytes == 320 * 240 * 4
assert seq >= 5 and seq == 5
assert ts_ns > 0
assert active_slot == (seq - 1) % ring_slots
assert len(raw_ring) == 64 + ring_slots * frame_bytes

slot_off = 64 + active_slot * frame_bytes
active_payload = raw_ring[slot_off : slot_off + frame_bytes]
assert len(active_payload) == w * h * 4
py_fnv = fnv1a_64(active_payload)
assert py_fnv != 0
assert py_fnv == summary["pixel_checksum_u64"], (
    f"FNV-1a mismatch: py=0x{py_fnv:016x} vs c={summary['pixel_checksum_fnv1a64']}"
)
assert f"0x{py_fnv:016x}" == summary["pixel_checksum_fnv1a64"]
print(f"[PASS] onix-ios-cam-ring colorbars BGRA verified (seq={seq}, fnv1a64=0x{py_fnv:016x})")

# Also verify gradient pattern + YUYV format
gr_ring = os.path.join(tmp, "gradient-yuyv.ring")
gr_summary = os.path.join(tmp, "gradient-yuyv-summary.json")
run_cmd([
    cam_ring_bin,
    "--pattern", "gradient",
    "--fourcc", "YUYV",
    "--width", "160",
    "--height", "120",
    "--fps", "120",
    "--frames", "3",
    "--ring", gr_ring,
    "--summary-file", gr_summary,
])
gr_doc = json.load(open(gr_summary, "r", encoding="utf-8"))
gr_raw = open(gr_ring, "rb").read()
g_hdr = HDR_STRUCT.unpack_from(gr_raw, 0)
assert g_hdr[0] == b"ONIXCAM1" and g_hdr[6] == b"YUYV"
assert g_hdr[5] == 160 * 2 and g_hdr[8] == 160 * 120 * 2 and g_hdr[9] == 3
g_slot = g_hdr[11]
g_pay = gr_raw[64 + g_slot * g_hdr[8] : 64 + (g_slot + 1) * g_hdr[8]]
assert fnv1a_64(g_pay) == gr_doc["pixel_checksum_u64"] != 0
print(f"[PASS] onix-ios-cam-ring gradient YUYV verified (seq={g_hdr[9]}, fnv1a64={gr_doc['pixel_checksum_fnv1a64']})")

# ==============================================================================
# Test 2: camera-bridge (--device test-pattern --frames 3 --json + live cam-ctl.sock)
# ==============================================================================
bridge_ring = os.path.join(tmp, "bridge-cam.ring")
cb_proc = run_cmd([
    bridge_bin,
    "camera-bridge",
    "--device", "test-pattern",
    "--frames", "3",
    "--ring", bridge_ring,
    "--json",
])
cb_doc = json.loads(cb_proc.stdout)
assert cb_doc["ok"] is True
assert cb_doc["schema"] == "onix-ios-hw-camera-bridge-v1"
assert cb_doc["seq_advanced"] is True
assert cb_doc["final_seq"] >= 3
assert cb_doc["header"]["valid"] is True
assert cb_doc["header"]["magic"] == "ONIXCAM1"
assert cb_doc["header"]["fourcc"] == "BGRA"
assert cb_doc["payload"]["verified"] is True
assert cb_doc["payload"]["size_match"] is True
assert cb_doc["payload"]["payload_bytes"] == cb_doc["header"]["width"] * cb_doc["header"]["height"] * 4
assert cb_doc["payload"]["nonzero_pixels"] is True
print(f"[PASS] camera-bridge --device test-pattern --frames 3 verified (seq={cb_doc['final_seq']})")

# Live cam-ctl.sock NDJSON query + wait_frame + shutdown
live_ring = os.path.join(tmp, "live-cam.ring")
ctl_sock = os.path.join(tmp, "cam-ctl.sock")
live_proc = subprocess.Popen(
    [
        bridge_bin,
        "camera-bridge",
        "--device", "test-pattern",
        "--width", "160",
        "--height", "120",
        "--fps", "60",
        "--ring", live_ring,
        "--ctl-sock", ctl_sock,
    ],
    stdout=subprocess.PIPE,
    stderr=subprocess.PIPE,
    text=True,
)
try:
    ready = json.loads(live_proc.stdout.readline())
    assert ready["ok"] is True and ready["event"] == "ready"
    assert os.path.exists(ctl_sock)

    cs = connect_unix(ctl_sock)
    try:
        rfile = cs.makefile("r", encoding="utf-8")
        cs.sendall((json.dumps({"action": "header"}) + "\n").encode("utf-8"))
        h_resp = json.loads(rfile.readline())
        assert h_resp["ok"] is True and h_resp["header"]["magic"] == "ONIXCAM1"
        seq0 = h_resp["header"]["seq"]

        cs.sendall((json.dumps({"action": "wait_frame", "after_seq": seq0, "timeout_ms": 3000}) + "\n").encode("utf-8"))
        wf_resp = json.loads(rfile.readline())
        assert wf_resp["ok"] is True and wf_resp["event"] == "frame" and wf_resp["seq"] > seq0

        cs.sendall((json.dumps({"action": "shutdown"}) + "\n").encode("utf-8"))
        sh_resp = json.loads(rfile.readline())
        assert sh_resp["ok"] is True and sh_resp["shutting_down"] is True
    finally:
        cs.close()

    rc = live_proc.wait(timeout=10)
    assert rc == 0, f"live camera-bridge exited {rc}: {live_proc.stderr.read()}"
    assert not os.path.exists(ctl_sock)
    print(f"[PASS] camera-bridge live cam-ctl.sock verified (seq {seq0} -> {wf_resp['seq']})")
finally:
    if live_proc.poll() is None:
        live_proc.terminate()
        live_proc.wait(timeout=5)

# ==============================================================================
# Test 3: audio-bridge (--backend loopback --test-frames 16 --json)
# ==============================================================================
lb_proc = run_cmd([
    bridge_bin,
    "audio-bridge",
    "--backend", "loopback",
    "--test-frames", "16",
    "--json",
])
lb_doc = json.loads(lb_proc.stdout)
assert lb_doc["ok"] is True
assert lb_doc["schema"] == "onix-ios-hw-audio-bridge-v1"
assert lb_doc["backend"] == "loopback"
lb = lb_doc["loopback"]
assert lb["frames_sent"] == 16 and lb["frames_received"] == 16
assert lb["bytes_sent"] == lb["bytes_received"] == 16 * 960 * 2 * 2
assert lb["byte_exact"] is True
assert lb["crc32_match"] is True
assert lb["tx_crc32"] == lb["rx_crc32"]
assert lb["tx_rms"] > 0.1 and lb["rx_rms"] == lb["tx_rms"]
print(f"[PASS] audio-bridge loopback PCM round-trip verified ({lb['bytes_sent']} bytes, crc32={lb['tx_crc32']}, rms={lb['tx_rms']})")

# ==============================================================================
# Test 4: audio-bridge (--dry-run --app Swiftfin) PipeWire metadata verification
# ==============================================================================
dry_proc = run_cmd([
    bridge_bin,
    "audio-bridge",
    "--dry-run",
    "--app", "Swiftfin",
])
dry_doc = json.loads(dry_proc.stdout)
assert dry_doc["ok"] is True
assert dry_doc["dry_run"] is True
assert dry_doc["application_name"] == "Onix iOS (Swiftfin)"
assert dry_doc["media_role"] == "Multimedia"
assert dry_doc["format"]["rate"] == 48000
assert dry_doc["format"]["channels"] == 2
assert dry_doc["format"]["sample_format"] == "s16le"
assert 'application.name = "Onix iOS (Swiftfin)"' in dry_doc["pipewire_props"]
assert 'media.role = "Multimedia"' in dry_doc["pipewire_props"]
assert 'application.name="Onix iOS (Swiftfin)"' in dry_doc["pulse_prop"]
assert any("Onix iOS (Swiftfin)" in arg for arg in dry_doc["playback_cmd"])
assert any("Onix iOS (Swiftfin)" in arg for arg in dry_doc["capture_cmd"])
assert dry_doc["tap_protocol"]["header"] == "<BII"
assert dry_doc["tap_protocol"]["header_bytes"] == 9
print("[PASS] audio-bridge --dry-run --app Swiftfin PipeWire props verified")

# ==============================================================================
# Test 5: audio-bridge --tap-sock `<BII` CoreAudio tap protocol round-trip
#         (BOTH self-test AND external raw `<BII` client OPEN->DATA->MIC_DATA->MIC_OFF->CLOSE)
# ==============================================================================
tap_self_sock = os.path.join(tmp, "simaudio-tap-self.sock")
tap_self_proc = run_cmd([
    bridge_bin,
    "audio-bridge",
    "--backend", "loopback",
    "--tap-sock", tap_self_sock,
    "--test-frames", "8",
    "--json",
])
tap_self = json.loads(tap_self_proc.stdout)
assert tap_self["ok"] is True
tlb = tap_self["tap_loopback"]
assert tlb["protocol"] == "<BII" and tlb["header_bytes"] == 9
assert tlb["round_trip_ok"] is True
assert tlb["frames_sent"] == 8 and tlb["data_frames_received"] == 8 and tlb["mic_frames_received"] == 8
assert tlb["mic_byte_exact"] is True and tlb["mic_crc32_match"] is True
assert tlb["got_mic_off"] is True and tlb["closed"] is True
assert tlb["ops_phases"][0] == "OPEN"
assert "DATA" in tlb["ops_phases"] and "MIC_DATA" in tlb["ops_phases"]
assert tlb["ops_phases"][-2:] == ["MIC_OFF", "CLOSE"]
assert tlb["data_rms"] > 0.1 and tlb["mic_rms"] > 0.1
print(f"[PASS] audio-bridge --tap-sock self round-trip verified ({tlb['data_bytes']}B DATA -> {tlb['mic_bytes']}B MIC_DATA)")

# External raw `<BII` client against --serve-tap --once --mic-frames 4
tap_ext_sock = os.path.join(tmp, "simaudio-tap-ext.sock")
tap_srv = subprocess.Popen(
    [
        bridge_bin,
        "audio-bridge",
        "--backend", "loopback",
        "--tap-sock", tap_ext_sock,
        "--serve-tap",
        "--once",
        "--mic-frames", "4",
    ],
    stdout=subprocess.PIPE,
    stderr=subprocess.PIPE,
    text=True,
)
try:
    t_ready = json.loads(tap_srv.stdout.readline())
    assert t_ready["ok"] is True and t_ready["event"] == "ready"
    assert os.path.exists(tap_ext_sock)

    ts = connect_unix(tap_ext_sock)
    try:
        # 1. OPEN (op=1, stream_id=7, rate=48000, channels=2)
        open_pay = TAP_OPEN_PAY.pack(48000, 2)
        ts.sendall(TAP_HDR.pack(1, 7, len(open_pay)) + open_pay)

        # 2. DATA (op=2) -> expect MIC_DATA (op=4) with exact downmixed mono float32
        for idx in range(4):
            stereo_vals = []
            expected_mono = []
            for s in range(240):
                l = 0.4 * math.sin(2.0 * math.pi * 440.0 * (idx * 240 + s) / 48000.0)
                r = 0.2 * math.cos(2.0 * math.pi * 220.0 * (idx * 240 + s) / 48000.0)
                stereo_vals.extend((l, r))
                expected_mono.append((l + r) * 0.5)
            stereo_bytes = struct.pack(f"<{len(stereo_vals)}f", *stereo_vals)
            exp_mono_bytes = struct.pack(f"<{len(expected_mono)}f", *expected_mono)

            ts.sendall(TAP_HDR.pack(2, 7, len(stereo_bytes)) + stereo_bytes)
            r_op, r_sid, r_len = TAP_HDR.unpack(recv_exact(ts, 9))
            assert r_op == 4, f"expected MIC_DATA (4), got {r_op}"
            assert r_sid == 7
            r_pay = recv_exact(ts, r_len)
            assert len(r_pay) == len(exp_mono_bytes)
            got_floats = struct.unpack(f"<{len(expected_mono)}f", r_pay)
            for a, b in zip(got_floats, expected_mono):
                assert abs(a - b) < 1e-5

        # 3. MIC_OFF (op=5)
        mo_op, mo_sid, mo_len = TAP_HDR.unpack(recv_exact(ts, 9))
        assert mo_op == 5 and mo_len == 0

        # 4. CLOSE (op=3)
        ts.sendall(TAP_HDR.pack(3, 7, 0))
    finally:
        ts.close()

    rest_out, rest_err = tap_srv.communicate(timeout=10)
    assert tap_srv.returncode == 0, f"serve-tap exited {tap_srv.returncode}: {rest_err}"
    srv_summary = json.loads(rest_out)
    assert srv_summary["ok"] is True
    assert srv_summary["data_frames"] == 4 and srv_summary["mic_frames"] == 4
    assert srv_summary["last_session_ops"][0] == "OPEN"
    assert srv_summary["last_session_ops"][-2:] == ["MIC_OFF", "CLOSE"]
    print("[PASS] external `<BII` simaudio-tap.sock OPEN->DATA->MIC_DATA->MIC_OFF->CLOSE verified")
finally:
    if tap_srv.poll() is None:
        tap_srv.terminate()
        tap_srv.wait(timeout=5)

# ==============================================================================
# Test 6: audio-control (--volume/--mute/--unmute/--status --dry-run & validation)
# ==============================================================================
ac_vol = json.loads(run_cmd([bridge_bin, "audio-control", "--volume", "85", "--dry-run"]).stdout)
assert ac_vol["ok"] is True and ac_vol["dry_run"] is True
assert ac_vol["commands"][0][1:] == ["set-volume", "@DEFAULT_AUDIO_SINK@", "0.85", "-l", "1.5"]

ac_mute = json.loads(run_cmd([bridge_bin, "audio-control", "--mute", "--dry-run"]).stdout)
assert ac_mute["ok"] is True and ac_mute["commands"][0][1:] == ["set-mute", "@DEFAULT_AUDIO_SINK@", "1"]

ac_unmute = json.loads(run_cmd([bridge_bin, "audio-control", "--unmute", "--dry-run"]).stdout)
assert ac_unmute["ok"] is True and ac_unmute["commands"][0][1:] == ["set-mute", "@DEFAULT_AUDIO_SINK@", "0"]

ac_stat = json.loads(run_cmd([bridge_bin, "audio-control", "--status", "--dry-run"]).stdout)
assert ac_stat["ok"] is True and ac_stat["commands"][0][1:] == ["get-volume", "@DEFAULT_AUDIO_SINK@"]

run_cmd([bridge_bin, "audio-control", "--volume", "200", "--dry-run"], expect_rc=2)
run_cmd([bridge_bin, "audio-control", "--mute", "--unmute", "--dry-run"], expect_rc=2)
print("[PASS] audio-control (--volume/--mute/--unmute/--status --dry-run + bounds) verified")

# ==============================================================================
# Test 7: media-status unified JSON snapshot with ONIXCAM1 ring telemetry
# ==============================================================================
ms_doc = json.loads(run_cmd([bridge_bin, "media-status", "--ring", cb_ring]).stdout)
assert ms_doc["ok"] is True
assert ms_doc["schema"] == "onix-ios-hw-media-status-v1"
assert ms_doc["version"] == "0.2.0"
assert isinstance(ms_doc["audio"]["probe"], dict)
assert isinstance(ms_doc["camera"]["v4l2_devices"], list)
assert ms_doc["camera"]["cam_ring_bin"] is not None
rt = ms_doc["camera"]["ring_telemetry"]
assert rt["exists"] is True and rt["valid"] is True
assert rt["magic"] == "ONIXCAM1"
assert rt["width"] == 320 and rt["height"] == 240 and rt["seq"] == 5
print("[PASS] media-status unified JSON + ONIXCAM1 ring telemetry verified")

print("ALL ios-hw-audio-cam-check tests passed!")
PYTEST

        echo "ios-hw-audio-cam-check passed" > "$out"
      '';
}
