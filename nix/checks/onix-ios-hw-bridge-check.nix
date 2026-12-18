# SPDX-License-Identifier: Apache-2.0
# Pure-sandbox checks for onix-ios-hw-bridge:
#   - Apache-2.0 closure firewall (exportReferencesGraph, zero x86sim/qemu-vphone store refs)
#   - gamepad --synthetic-events with BOTH JSONL and raw packed binary struct input_event (<llHHi)
#   - gamepad --evdev with raw packed binary struct input_event (<llHHi)
#   - gamepad --list-devices (both real sandbox and synthetic sysfs/devfs fixtures)
#   - mpris daemon + mpris-send client (PlayPause, Play, Pause, Next, Previous, VolumeUp,
#     VolumeDown, Mute, Metadata, Status, Shutdown) -> verified USB Consumer Page 12 & volup/voldown
#   - pipewire-env (json + shell formats, WirePlumber rule snippet)
#   - probe-hardware (default sandbox + synthetic PipeWire/PulseAudio, V4L2, evdev fixtures)
{ pkgs, self, system, packages }:

let
  inherit (pkgs) lib;
in
lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
  onix-ios-hw-bridge-check =
    let
      hwBridge =
        packages.onix-ios-hw-bridge
          or (import ../packages/onix-ios-hw-bridge.nix { inherit pkgs system; }).onix-ios-hw-bridge;
    in
    pkgs.runCommand "onix-darwin-onix-ios-hw-bridge-check"
      {
        nativeBuildInputs = [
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

        # 1. Apache-2.0 closure firewall & binary sanity
        test "${hwBridge.meta.license.spdxId}" = "Apache-2.0"
        test -x "${hwBridge}/bin/onix-ios-hw-bridge"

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

        # 2. Pure-sandbox end-to-end functional suite
        tmp="$(mktemp -d)"
        trap 'rm -rf "$tmp"' EXIT

        python3 - "${hwBridge}/bin/onix-ios-hw-bridge" "$tmp" <<"PYTEST"
import json
import os
import socket
import struct
import subprocess
import sys
import threading
import time

bin_path, tmp = sys.argv[1:3]


class MockSimHidServer:
    """AF_UNIX mock simhid.sock server capturing all line commands across connections."""

    def __init__(self, sock_path: str) -> None:
        self.sock_path = sock_path
        self.lines: list[str] = []
        self._lock = threading.Lock()
        self._stop = threading.Event()
        self._sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        prev = os.getcwd()
        try:
            os.chdir(os.path.dirname(sock_path))
            self._sock.bind(os.path.basename(sock_path))
        finally:
            os.chdir(prev)
        self._sock.listen(16)
        self._sock.settimeout(0.1)
        self._thread = threading.Thread(target=self._run, daemon=True)
        self._thread.start()

    def _run(self) -> None:
        while not self._stop.is_set():
            try:
                conn, _ = self._sock.accept()
            except socket.timeout:
                continue
            except OSError:
                break
            try:
                rfile = conn.makefile("r", encoding="utf-8")
                for raw in rfile:
                    line = raw.strip()
                    if line:
                        with self._lock:
                            self.lines.append(line)
            except OSError:
                pass
            finally:
                try:
                    conn.close()
                except OSError:
                    pass

    def snapshot(self) -> list[str]:
        with self._lock:
            return list(self.lines)

    def clear(self) -> None:
        with self._lock:
            self.lines.clear()

    def wait_for_count(self, count: int, timeout: float = 5.0) -> list[str]:
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            snap = self.snapshot()
            if len(snap) >= count:
                return snap
            time.sleep(0.02)
        return self.snapshot()

    def close(self) -> None:
        self._stop.set()
        try:
            self._sock.close()
        except OSError:
            pass
        self._thread.join(timeout=2.0)


def run_cli(args: list[str], *, expect_ok: bool = True, env_override: dict[str, str] | None = None):
    env = os.environ.copy()
    if env_override:
        env.update(env_override)
    proc = subprocess.run(
        [bin_path, *args],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        env=env,
        check=False,
        timeout=15,
    )
    if expect_ok and proc.returncode != 0:
        raise AssertionError(
            f"command failed ({proc.returncode}): {args}\nSTDOUT:\n{proc.stdout}\nSTDERR:\n{proc.stderr}"
        )
    if not expect_ok and proc.returncode == 0:
        raise AssertionError(
            f"command unexpectedly succeeded: {args}\nSTDOUT:\n{proc.stdout}\nSTDERR:\n{proc.stderr}"
        )
    return proc


# ==============================================================================
# Test 1: gamepad --synthetic-events (JSONL)
# ==============================================================================
simhid_sock = os.path.join(tmp, "simhid.sock")
simhid = MockSimHidServer(simhid_sock)

try:
    jsonl_path = os.path.join(tmp, "gamepad-events.jsonl")
    jsonl_events = [
        # All mapped EV_KEY face/shoulder/trigger/dpad buttons + ignored key repeat (value=2)
        {"type": 1, "code": 304, "value": 1},  # BTN_SOUTH -> a down
        {"type": 1, "code": 304, "value": 2},  # repeat -> ignored
        {"type": 1, "code": 304, "value": 0},  # BTN_SOUTH -> a up
        {"type": 1, "code": 305, "value": 1},  # BTN_EAST -> b down
        {"type": 1, "code": 305, "value": 0},  # BTN_EAST -> b up
        {"type": 1, "code": 307, "value": 1},  # BTN_NORTH -> x down
        {"type": 1, "code": 308, "value": 1},  # BTN_WEST -> y down
        {"type": 1, "code": 310, "value": 1},  # BTN_TL -> l1 down
        {"type": 1, "code": 311, "value": 1},  # BTN_TR -> r1 down
        {"type": 1, "code": 312, "value": 1},  # BTN_TL2 -> l2 down
        {"type": 1, "code": 313, "value": 1},  # BTN_TR2 -> r2 down
        {"type": 1, "code": 544, "value": 1},  # BTN_DPAD_UP -> up down
        {"type": 1, "code": 545, "value": 1},  # BTN_DPAD_DOWN -> down down
        {"type": 1, "code": 546, "value": 1},  # BTN_DPAD_LEFT -> left down
        {"type": 1, "code": 547, "value": 1},  # BTN_DPAD_RIGHT -> right down
        # Deadzone jitter inside 0.15 (4915 of 32767) -> MUST be suppressed
        {"type": 3, "code": 0, "value": 3000},
        {"type": 3, "code": 1, "value": -2500},
        {"type": 0, "code": 0, "value": 0},
        # Active left stick -> 0.5000 -1.0000
        {"type": 3, "code": 0, "value": 16384},
        {"type": 3, "code": 1, "value": -32767},
        {"type": 0, "code": 0, "value": 0},
        # Return left stick into deadzone -> emits 0.0000 0.0000 once
        {"type": 3, "code": 0, "value": 1000},
        {"type": 3, "code": 1, "value": -1000},
        {"type": 0, "code": 0, "value": 0},
        # Further deadzone jitter -> suppressed
        {"type": 3, "code": 0, "value": -2000},
        {"type": 3, "code": 1, "value": 1500},
        {"type": 0, "code": 0, "value": 0},
        # Right stick -> -0.5000 1.0000
        {"type": 3, "code": 3, "value": -16384},
        {"type": 3, "code": 4, "value": 32767},
        {"type": 0, "code": 0, "value": 0},
        # Hat D-pad X (-1 -> +1 -> 0) and Y (-1 -> 0 -> +1 -> 0)
        {"type": 3, "code": 16, "value": -1},
        {"type": 3, "code": 16, "value": 1},
        {"type": 3, "code": 16, "value": 0},
        {"type": 3, "code": 17, "value": -1},
        {"type": 3, "code": 17, "value": 0},
        {"type": 3, "code": 17, "value": 1},
        {"type": 3, "code": 17, "value": 0},
        # Analog triggers ABS_Z (2) -> l2, ABS_RZ (5) -> r2 (noise suppressed)
        {"type": 3, "code": 2, "value": 10},   # below threshold -> suppressed
        {"type": 3, "code": 2, "value": 200},  # l2 down
        {"type": 3, "code": 2, "value": 255},  # already down -> suppressed
        {"type": 3, "code": 2, "value": 0},    # l2 up
        {"type": 3, "code": 5, "value": 255},  # r2 down
        {"type": 3, "code": 5, "value": 0},    # r2 up
    ]
    with open(jsonl_path, "w", encoding="utf-8") as fp:
        for ev in jsonl_events:
            fp.write(json.dumps(ev) + "\n")

    proc = run_cli([
        "gamepad",
        "--hid-sock", simhid_sock,
        "--synthetic-events", jsonl_path,
        "--deadzone", "0.15",
        "--axis-max", "32767",
        "--json",
    ])
    summary = json.loads(proc.stdout)
    assert summary["ok"] is True

    expected_jsonl = [
        "gamepad a down",
        "gamepad a up",
        "gamepad b down",
        "gamepad b up",
        "gamepad x down",
        "gamepad y down",
        "gamepad l1 down",
        "gamepad r1 down",
        "gamepad l2 down",
        "gamepad r2 down",
        "gamepad up down",
        "gamepad down down",
        "gamepad left down",
        "gamepad right down",
        "gamepad stick left 0.5000 -1.0000",
        "gamepad stick left 0.0000 0.0000",
        "gamepad stick right -0.5000 1.0000",
        "gamepad left down",
        "gamepad left up",
        "gamepad right down",
        "gamepad right up",
        "gamepad up down",
        "gamepad up up",
        "gamepad down down",
        "gamepad down up",
        "gamepad l2 down",
        "gamepad l2 up",
        "gamepad r2 down",
        "gamepad r2 up",
    ]
    got = simhid.wait_for_count(len(expected_jsonl))
    assert got == expected_jsonl, f"JSONL gamepad mismatch:\nGOT: {got}\nEXP: {expected_jsonl}"
    assert summary["commands_sent"] == len(expected_jsonl)
    print(f"[PASS] gamepad --synthetic-events (JSONL) verified ({len(got)} simhid commands)")

    # ==========================================================================
    # Test 2: gamepad with RAW packed binary `struct.pack("<llHHi", ...)` evdev
    #         verified via BOTH --synthetic-events AND --evdev!
    # ==========================================================================
    bin_path_evdev = os.path.join(tmp, "raw-evdev.bin")
    raw_records = [
        (100, 1000, 1, 304, 1),       # BTN_SOUTH down -> gamepad a down
        (100, 2000, 1, 304, 0),       # BTN_SOUTH up -> gamepad a up
        (100, 3000, 3, 0, 2000),      # deadzone noise -> suppressed
        (100, 3001, 3, 1, -2000),     # deadzone noise -> suppressed
        (100, 3002, 0, 0, 0),         # SYN_REPORT
        (100, 4000, 3, 0, 16384),     # ABS_X -> 0.5000
        (100, 4001, 3, 1, -32767),    # ABS_Y -> -1.0000
        (100, 4002, 0, 0, 0),         # SYN_REPORT -> gamepad stick left 0.5000 -1.0000
        (100, 5000, 3, 16, -1),       # ABS_HAT0X -1 -> gamepad left down
        (100, 5001, 3, 16, 0),        # ABS_HAT0X 0 -> gamepad left up
        (100, 6000, 3, 2, 255),       # ABS_Z -> gamepad l2 down
        (100, 6001, 3, 2, 0),         # ABS_Z -> gamepad l2 up
        (100, 7000, 3, 5, 255),       # ABS_RZ -> gamepad r2 down
        (100, 7001, 3, 5, 0),         # ABS_RZ -> gamepad r2 up
    ]
    with open(bin_path_evdev, "wb") as fp:
        for rec in raw_records:
            fp.write(struct.pack("<llHHi", *rec))

    expected_bin = [
        "gamepad a down",
        "gamepad a up",
        "gamepad stick left 0.5000 -1.0000",
        "gamepad left down",
        "gamepad left up",
        "gamepad l2 down",
        "gamepad l2 up",
        "gamepad r2 down",
        "gamepad r2 up",
    ]

    for flag in ("--synthetic-events", "--evdev"):
        simhid.clear()
        proc = run_cli([
            "gamepad",
            "--hid-sock", simhid_sock,
            flag, bin_path_evdev,
            "--deadzone", "0.15",
            "--axis-max", "32767",
            "--json",
        ])
        doc = json.loads(proc.stdout)
        assert doc["ok"] is True
        got = simhid.wait_for_count(len(expected_bin))
        assert got == expected_bin, f"raw binary {flag} mismatch:\nGOT: {got}\nEXP: {expected_bin}"
        print(f"[PASS] gamepad {flag} (raw <llHHi binary) verified ({len(got)} simhid commands)")

    # ==========================================================================
    # Test 3: gamepad --list-devices (real sandbox + synthetic dev/sys fixtures)
    # ==========================================================================
    list_default = json.loads(run_cli(["gamepad", "--list-devices"]).stdout)
    assert list_default["ok"] is True
    assert isinstance(list_default["devices"], list)
    assert isinstance(list_default["gamepads"], list)

    mock_dev = os.path.join(tmp, "mock-dev")
    mock_sys = os.path.join(tmp, "mock-sys")
    os.makedirs(os.path.join(mock_dev, "input"), exist_ok=True)
    open(os.path.join(mock_dev, "input", "event0"), "wb").close()
    open(os.path.join(mock_dev, "input", "event2"), "wb").close()
    open(os.path.join(mock_dev, "video0"), "wb").close()

    # event0: ordinary keyboard (no BTN_GAMEPAD bit)
    ev0_sys = os.path.join(mock_sys, "class", "input", "event0", "device")
    os.makedirs(os.path.join(ev0_sys, "capabilities"), exist_ok=True)
    open(os.path.join(ev0_sys, "name"), "w").write("AT Translated Set 2 keyboard\n")
    open(os.path.join(ev0_sys, "capabilities", "key"), "w").write("120013 0 0 0 0\n")

    # event2: Xbox controller with BTN_GAMEPAD (bit 304) set in 64-bit word -5 (bit 48)
    ev2_sys = os.path.join(mock_sys, "class", "input", "event2", "device")
    os.makedirs(os.path.join(ev2_sys, "capabilities"), exist_ok=True)
    os.makedirs(os.path.join(ev2_sys, "id"), exist_ok=True)
    open(os.path.join(ev2_sys, "name"), "w").write("Xbox Wireless Controller\n")
    open(os.path.join(ev2_sys, "id", "vendor"), "w").write("045e\n")
    open(os.path.join(ev2_sys, "id", "product"), "w").write("0b13\n")
    bits_per_word = struct.calcsize("L") * 8
    word_idx = 304 // bits_per_word
    bit_in_word = 304 % bits_per_word
    cap_words = ["0"] * (word_idx + 1)
    cap_words[0] = f"{1 << bit_in_word:x}"
    open(os.path.join(ev2_sys, "capabilities", "key"), "w").write(" ".join(cap_words) + "\n")

    # video0 sysfs name
    vid0_sys = os.path.join(mock_sys, "class", "video4linux", "video0")
    os.makedirs(vid0_sys, exist_ok=True)
    open(os.path.join(vid0_sys, "name"), "w").write("Onix Virtual V4L2 Camera\n")

    list_mock = json.loads(run_cli([
        "gamepad", "--list-devices", "--dev-dir", mock_dev, "--sys-dir", mock_sys
    ]).stdout)
    assert list_mock["ok"] is True
    assert len(list_mock["devices"]) == 2
    assert len(list_mock["gamepads"]) == 1
    assert list_mock["gamepads"][0]["name"] == "Xbox Wireless Controller"
    assert list_mock["gamepads"][0]["event"] == "event2"
    print("[PASS] gamepad --list-devices verified (keyboard vs gamepad classification)")

    # ==========================================================================
    # Test 4: mpris daemon + mpris-send client -> USB Consumer Page 12 & volume
    # ==========================================================================
    simhid.clear()
    mpris_sock = os.path.join(tmp, "mpris.sock")
    mpris_proc = subprocess.Popen(
        [
            bin_path,
            "mpris",
            "--hid-sock", simhid_sock,
            "--control-sock", mpris_sock,
            "--app-name", "Safari",
            "--bus-name", "org.mpris.MediaPlayer2.onix_ios_test",
            "--no-dbus",
        ],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    try:
        ready_line = mpris_proc.stdout.readline()
        ready_doc = json.loads(ready_line)
        assert ready_doc["ok"] is True and ready_doc["event"] == "ready"
        assert os.path.exists(mpris_sock)

        # Metadata update
        meta_resp = json.loads(run_cli([
            "mpris-send", "--control-sock", mpris_sock,
            "--title", "Demo Track", "--artist", "Onix", "--album", "Sandbox",
            "Metadata",
        ]).stdout)
        assert meta_resp["ok"] is True
        assert meta_resp["metadata"]["xesam:title"] == "Demo Track"
        assert meta_resp["metadata"]["xesam:artist"] == ["Onix"]

        # Send all media & volume actions
        actions = [
            "PlayPause",
            "Play",
            "Pause",
            "Next",
            "Previous",
            "VolumeUp",
            "VolumeDown",
            "Mute",
        ]
        for act in actions:
            resp = json.loads(run_cli(["mpris-send", "--control-sock", mpris_sock, act]).stdout)
            assert resp["ok"] is True, f"mpris-send {act} failed: {resp}"
            assert resp["action"] == act

        expected_mpris_hid = [
            "key down 205 12", "key up 205 12",      # PlayPause
            "key down 205 12", "key up 205 12",      # Play
            "key down 205 12", "key up 205 12",      # Pause
            "key down 181 12", "key up 181 12",      # Next
            "key down 182 12", "key up 182 12",      # Previous
            "button volup down", "button volup up",  # VolumeUp
            "button voldown down", "button voldown up",  # VolumeDown
            "key down 226 12", "key up 226 12",      # Mute
        ]
        got_mpris = simhid.wait_for_count(len(expected_mpris_hid))
        assert got_mpris == expected_mpris_hid, (
            f"MPRIS simhid mismatch:\nGOT: {got_mpris}\nEXP: {expected_mpris_hid}"
        )

        # Status check
        status_resp = json.loads(run_cli(["mpris-send", "--control-sock", mpris_sock, "Status"]).stdout)
        assert status_resp["ok"] is True
        assert status_resp["app_name"] == "Safari"
        assert status_resp["bus_name"] == "org.mpris.MediaPlayer2.onix_ios_test"
        assert status_resp["playback_status"] == "Paused"
        assert status_resp["muted"] is True
        assert status_resp["commands_sent"] == len(expected_mpris_hid)

        # Shutdown
        shut_resp = json.loads(run_cli(["mpris-send", "--control-sock", mpris_sock, "Shutdown"]).stdout)
        assert shut_resp["ok"] is True and shut_resp["shutting_down"] is True
        rc = mpris_proc.wait(timeout=5)
        assert rc == 0, f"mpris daemon exited with {rc}, stderr={mpris_proc.stderr.read()}"
        assert not os.path.exists(mpris_sock), "mpris control socket was not cleaned up on shutdown"
        print(f"[PASS] mpris daemon + mpris-send verified ({len(got_mpris)} simhid commands)")
    finally:
        if mpris_proc.poll() is None:
            mpris_proc.terminate()
            mpris_proc.wait(timeout=5)

    # ==========================================================================
    # Test 5: pipewire-env (json + shell formats)
    # ==========================================================================
    pw_json = json.loads(run_cli([
        "pipewire-env",
        "--app", "com.apple.mobilesafari",
        "--name", "Safari",
        "--format", "json",
    ]).stdout)
    assert pw_json["ok"] is True
    assert pw_json["application_name"] == "Safari (iPad)"
    assert pw_json["application_icon_name"] == "onix-ios-com.apple.mobilesafari"
    assert pw_json["media_role"] == "production"
    assert 'application.name="Safari (iPad)"' in pw_json["PULSE_PROP"]
    assert 'application.icon_name="onix-ios-com.apple.mobilesafari"' in pw_json["PULSE_PROP"]
    assert 'media.role="production"' in pw_json["PULSE_PROP"]
    assert 'application.name = "Safari (iPad)"' in pw_json["PIPEWIRE_PROPS"]
    assert 'application.icon_name = "onix-ios-com.apple.mobilesafari"' in pw_json["PIPEWIRE_PROPS"]
    assert 'media.role = "production"' in pw_json["PIPEWIRE_PROPS"]
    assert "stream.rules" in pw_json["wireplumber_rule"]
    assert "onix-ios-com.apple.mobilesafari" in pw_json["wireplumber_rule"]

    pw_shell = run_cli([
        "pipewire-env",
        "--app", "com.apple.mobilesafari",
        "--name", "Safari",
        "--format", "shell",
    ]).stdout
    eval_out = subprocess.check_output(
        ["sh", "-eu", "-c", pw_shell + '\nprintf "%s\\n%s\\n" "$PULSE_PROP" "$PIPEWIRE_PROPS"'],
        text=True,
    ).splitlines()
    assert eval_out == [pw_json["PULSE_PROP"], pw_json["PIPEWIRE_PROPS"]]
    print("[PASS] pipewire-env (json + shell + WirePlumber rule) verified")

    # ==========================================================================
    # Test 6: probe-hardware (default sandbox + synthetic PipeWire/Pulse/V4L2/evdev)
    # ==========================================================================
    probe_default = json.loads(run_cli(["probe-hardware"]).stdout)
    assert probe_default["ok"] is True
    assert isinstance(probe_default["audio"], dict)
    assert isinstance(probe_default["cameras"], list)
    assert isinstance(probe_default["gamepads"], list)

    mock_rt = os.path.join(tmp, "mock-rt")
    os.makedirs(os.path.join(mock_rt, "pulse"), exist_ok=True)
    pw_s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    pa_s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    try:
        prev = os.getcwd()
        try:
            os.chdir(mock_rt)
            pw_s.bind("pipewire-0")
            os.chdir(os.path.join(mock_rt, "pulse"))
            pa_s.bind("native")
        finally:
            os.chdir(prev)

        probe_mock = json.loads(run_cli([
            "probe-hardware",
            "--runtime-dir", mock_rt,
            "--dev-dir", mock_dev,
            "--sys-dir", mock_sys,
        ]).stdout)
        assert probe_mock["ok"] is True
        assert probe_mock["audio"]["pipewire_available"] is True
        assert probe_mock["audio"]["pulse_available"] is True
        assert probe_mock["audio"]["backend"] == "pipewire"
        assert len(probe_mock["cameras"]) == 1
        assert probe_mock["cameras"][0]["name"] == "Onix Virtual V4L2 Camera"
        assert len(probe_mock["gamepads"]) == 1
        assert probe_mock["gamepads"][0]["name"] == "Xbox Wireless Controller"
        print("[PASS] probe-hardware (sandbox + synthetic audio/camera/gamepad) verified")
    finally:
        pw_s.close()
        pa_s.close()
finally:
    simhid.close()

print("ALL onix-ios-hw-bridge checks passed!")
PYTEST

        echo "onix-ios-hw-bridge-check passed" > "$out"
      '';
}
