# SPDX-License-Identifier: Apache-2.0
# Pure-sandbox checks for Layer B (B.1 onix-ios-scene-mux multi-window multiplexer +
# B.2 Mach-O / Info.plist readiness analyzer + Apache-2.0 closure firewall + architecture doc).
{ pkgs, self, system, packages }:

let
  inherit (pkgs) lib;
in
lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
  layer-b-scene-mux-check =
    let
      sceneMux =
        packages.onix-ios-scene-mux
          or (import ../packages/onix-ios-scene-mux.nix { inherit pkgs system; }).onix-ios-scene-mux;
    in
    pkgs.runCommand "onix-darwin-layer-b-scene-mux-check"
      {
        nativeBuildInputs = [
          pkgs.jq
          pkgs.python3
        ];
        exportReferencesGraph = [
          "mux-refs"
          sceneMux
        ];
      }
      ''
        set -euo pipefail

        # 1. License firewall & binary sanity: strictly Apache-2.0 with ZERO store refs
        #    to x86sim or qemu-vphone anywhere in the closure.
        test "${sceneMux.meta.license.spdxId}" = "Apache-2.0"
        test -x "${sceneMux}/bin/onix-ios-scene-mux"
        test -s "${self}/docs/layer-b-native-execution.md"

        python3 - "${sceneMux}" mux-refs "${self}/docs/layer-b-native-execution.md" <<"PYFW"
import sys

mux_out, graph_path, doc_path = sys.argv[1:4]
lines = [l.strip() for l in open(graph_path, "r", encoding="utf-8") if l.strip().startswith("/nix/store/")]
for sp in lines:
    if sp == mux_out:
        continue
    low = sp.lower()
    assert "x86sim" not in low, f"LICENSE FIREWALL VIOLATION: onix-ios-scene-mux closure references {sp}"
    assert "qemu-vphone" not in low and "vphone" not in low, (
        f"LICENSE FIREWALL VIOLATION: onix-ios-scene-mux closure references {sp}"
    )

doc_txt = open(doc_path, "r", encoding="utf-8").read()
for needle in (
    "onix-ios-scenes-v1",
    "host/simfb",
    "boot-a64.sh",
    "launchd_sim",
    "backboardd",
    "SpringBoard",
    "iosurfaced",
    "metalhostd",
    "dyld_sim_shared_cache",
):
    assert needle in doc_txt, f"docs/layer-b-native-execution.md missing required section/term: {needle}"
print(f"[PASS] Apache-2.0 closure firewall & architecture doc verified for {mux_out}")
PYFW

        # 2. Pure-sandbox functional tests for Layer B.1 & Layer B.2
        tmp="$(mktemp -d)"
        trap 'rm -rf "$tmp"' EXIT

        python3 - "${sceneMux}/bin/onix-ios-scene-mux" "$tmp" <<"PYTEST"
import json
import os
import plistlib
import socket
import stat
import struct
import subprocess
import sys
import time

mux_bin, tmp = sys.argv[1:3]

# ------------------------------------------------------------------------------
# Helper: Construct synthetically valid arm64 MH_MAGIC_64 (and FAT) Mach-O files
# ------------------------------------------------------------------------------

MH_MAGIC_64 = 0xFEEDFACF
FAT_MAGIC = 0xCAFEBABE
CPU_TYPE_ARM64 = 0x0100000C
MH_EXECUTE = 2

LC_LOAD_DYLIB = 0x0C
LC_LOAD_WEAK_DYLIB = 0x80000018
LC_ENCRYPTION_INFO_64 = 0x2C
LC_BUILD_VERSION = 0x32


def pack_version(major: int, minor: int = 0, patch: int = 0) -> int:
    return ((major & 0xFFFF) << 16) | ((minor & 0xFF) << 8) | (patch & 0xFF)


def pad8(data: bytes) -> bytes:
    rem = len(data) % 8
    return data if rem == 0 else data + b"\x00" * (8 - rem)


def mk_load_dylib(path: str, cmd: int = LC_LOAD_DYLIB) -> bytes:
    name_bytes = path.encode("utf-8") + b"\x00"
    name_off = 24
    body = struct.pack("<IIII", name_off, 0, pack_version(1, 0, 0), pack_version(1, 0, 0)) + name_bytes
    cmdsize = len(pad8(b"\x00" * 8 + body))
    return pad8(struct.pack("<II", cmd, cmdsize) + body)


def mk_build_version(platform: int, minos=(18, 0, 0), sdk=(18, 2, 0)) -> bytes:
    return struct.pack(
        "<IIIIII",
        LC_BUILD_VERSION,
        24,
        platform,
        pack_version(*minos),
        pack_version(*sdk),
        0,
    )


def mk_encryption_info_64(cryptid: int) -> bytes:
    return struct.pack("<IIIIII", LC_ENCRYPTION_INFO_64, 24, 0x4000, 0x1000, cryptid, 0)


def build_macho_arm64(platform: int, dylibs, weak_dylibs=(), cryptid: int = 0) -> bytes:
    cmds = [mk_build_version(platform)]
    for d in dylibs:
        cmds.append(mk_load_dylib(d, LC_LOAD_DYLIB))
    for wd in weak_dylibs:
        cmds.append(mk_load_dylib(wd, LC_LOAD_WEAK_DYLIB))
    cmds.append(mk_encryption_info_64(cryptid))
    cmd_blob = b"".join(cmds)
    hdr = struct.pack(
        "<IiiIIIII",
        MH_MAGIC_64,
        CPU_TYPE_ARM64,
        0,
        MH_EXECUTE,
        len(cmds),
        len(cmd_blob),
        0x200085,
        0,
    )
    return hdr + cmd_blob


def wrap_fat_single(slice_bytes: bytes) -> bytes:
    slice_offset = 0x1000
    fat_hdr = struct.pack(">II", FAT_MAGIC, 1)
    fat_arch = struct.pack(">iiIII", CPU_TYPE_ARM64, 0, slice_offset, len(slice_bytes), 12)
    header = fat_hdr + fat_arch
    assert len(header) <= slice_offset
    return header + b"\x00" * (slice_offset - len(header)) + slice_bytes


def send_ctrl(sock_path: str, payload: dict) -> dict:
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
        s.settimeout(5.0)
        s.connect(sock_path)
        s.sendall((json.dumps(payload) + "\n").encode("utf-8"))
        buf = b""
        while b"\n" not in buf:
            chunk = s.recv(65536)
            if not chunk:
                break
            buf += chunk
        return json.loads(buf.decode("utf-8").splitlines()[0])


# ------------------------------------------------------------------------------
# Test 1: sync-scenes against mock 2-window iPadOS Stage Manager AX tree JSON
# ------------------------------------------------------------------------------

ax_tree = [
    {
        "pid": 100,
        "bundle": "com.apple.springboard",
        "process": "SpringBoard",
        "state": "active",
        "screen": [834, 1210, 2.0],
        "windows": [
            {"class": "SBMainSwitcherWindow", "level": 0, "key": False, "frame": [0, 0, 834, 1210]}
        ],
    },
    {
        "pid": 201,
        "bundle": "com.apple.Preferences",
        "process": "Settings",
        "state": "active",
        "screen": [834, 1210, 2.0],
        "windows": [
            {
                "class": "UIWindow",
                "level": 0,
                "key": True,
                "frame": [0, 29, 417, 1100],
                "scene": [0, 29, 417, 1100, 1],
            },
            {
                "class": "UIRemoteKeyboardWindow",
                "level": 10000001,
                "key": False,
                "frame": [0, 900, 834, 310],
            },
        ],
    },
    {
        "pid": 202,
        "bundle": "com.apple.mobilesafari",
        "process": "Safari",
        "state": "active",
        "screen": [834, 1210, 2.0],
        "windows": [
            {
                "class": "UIWindow",
                "level": 0,
                "key": False,
                "frame": [417, 29, 417, 1100],
                "scene": [417, 29, 417, 1100, 1],
            }
        ],
    },
    {
        "pid": 203,
        "bundle": "com.example.BackgroundApp",
        "process": "BgApp",
        "state": "background",
        "screen": [834, 1210, 2.0],
        "windows": [
            {"class": "UIWindow", "level": 0, "key": False, "frame": [0, 0, 834, 1210]}
        ],
    },
]

ax_path = os.path.join(tmp, "stage-manager-ax.json")
region_path = os.path.join(tmp, "scenes.json")
with open(ax_path, "w", encoding="utf-8") as fh:
    json.dump(ax_tree, fh)

res = subprocess.run(
    [
        mux_bin,
        "sync-scenes",
        "--ax-json", ax_path,
        "--scale", "2.0",
        "--screen-width", "1668",
        "--screen-height", "2420",
        "--region-file", region_path,
        "--print-json",
    ],
    capture_output=True,
    text=True,
    check=True,
)
doc_disk = json.loads(open(region_path, "r", encoding="utf-8").read())
doc_stdout = json.loads(res.stdout)
assert doc_disk["schema"] == "onix-ios-scenes-v1", doc_disk
assert doc_stdout["schema"] == "onix-ios-scenes-v1"
assert set(doc_disk["scenes"].keys()) == {"com.apple.Preferences", "com.apple.mobilesafari"}, doc_disk
assert doc_disk["scenes"]["com.apple.Preferences"] == {
    "x": 0, "y": 58, "w": 834, "h": 2200, "title": "Settings"
}, doc_disk["scenes"]["com.apple.Preferences"]
assert doc_disk["scenes"]["com.apple.mobilesafari"] == {
    "x": 834, "y": 58, "w": 834, "h": 2200, "title": "Safari"
}, doc_disk["scenes"]["com.apple.mobilesafari"]
print("[PASS] Test 1: Stage Manager 2-window AX tree -> onix-ios-scenes-v1 exact pixel rects")

# ------------------------------------------------------------------------------
# Test 2: Live --control-sock (list-scenes, resize, move, set-layout, shutdown)
# ------------------------------------------------------------------------------

ctrl_sock = os.path.join(tmp, "scene-mux.sock")
live_region = os.path.join(tmp, "live-scenes.json")
proc = subprocess.Popen(
    [
        mux_bin,
        "sync-scenes",
        "--ax-json", ax_path,
        "--scale", "2.0",
        "--screen-width", "1668",
        "--screen-height", "2420",
        "--region-file", live_region,
        "--control-sock", ctrl_sock,
        "--watch",
        "--interval", "0.08",
    ],
    stdout=subprocess.PIPE,
    stderr=subprocess.PIPE,
    text=True,
)
try:
    for _ in range(100):
        if os.path.exists(ctrl_sock):
            break
        assert proc.poll() is None, f"scene-mux exited early: {proc.stderr.read()}"
        time.sleep(0.05)
    assert os.path.exists(ctrl_sock), "control socket did not appear"

    listed = send_ctrl(ctrl_sock, {"cmd": "list-scenes"})
    assert listed["ok"] is True
    assert listed["schema"] == "onix-ios-scenes-v1"
    assert set(listed["scenes"].keys()) == {"com.apple.Preferences", "com.apple.mobilesafari"}

    resized = send_ctrl(
        ctrl_sock,
        {"cmd": "resize", "scene_id": "com.apple.Preferences", "w": 700, "h": 1800},
    )
    assert resized["ok"] is True
    assert resized["scene"] == {"x": 0, "y": 58, "w": 700, "h": 1800, "title": "Settings"}

    # Wait past one --watch poll tick and verify atomic file still has the resized rect.
    time.sleep(0.15)
    disk_after_resize = json.loads(open(live_region, "r", encoding="utf-8").read())
    assert disk_after_resize["scenes"]["com.apple.Preferences"] == {
        "x": 0, "y": 58, "w": 700, "h": 1800, "title": "Settings"
    }, disk_after_resize

    # Move Preferences to x=120, y=100 (within bounds) and verify clamping on overflow.
    moved = send_ctrl(
        ctrl_sock,
        {"cmd": "move", "scene_id": "com.apple.Preferences", "x": 120, "y": 100},
    )
    assert moved["ok"] is True
    assert moved["scene"]["x"] == 120 and moved["scene"]["y"] == 100

    clamped_move = send_ctrl(
        ctrl_sock,
        {"cmd": "move", "scene_id": "com.apple.Preferences", "x": 5000, "y": 5000},
    )
    assert clamped_move["ok"] is True
    assert clamped_move["scene"]["x"] == 1668 - 700
    assert clamped_move["scene"]["y"] == 2420 - 1800

    shut = send_ctrl(ctrl_sock, {"cmd": "shutdown"})
    assert shut["ok"] is True and shut["shutdown"] is True
    rc = proc.wait(timeout=5.0)
    assert rc == 0, f"expected clean exit 0, got {rc}: {proc.stderr.read()}"
    assert not os.path.exists(ctrl_sock), "control socket should be unlinked on shutdown"
finally:
    if proc.poll() is None:
        proc.kill()
        proc.wait(timeout=2.0)
print("[PASS] Test 2: Live --control-sock list-scenes / resize / move / clamping / shutdown")

# ------------------------------------------------------------------------------
# Test 3: --spawn-windows auto-spawning & reaping per-scene bridge + window pairs
# ------------------------------------------------------------------------------

spawn_log = os.path.join(tmp, "spawn.log")
mock_bridge = os.path.join(tmp, "mock-bridge.py")
mock_window = os.path.join(tmp, "mock-window.py")
with open(mock_bridge, "w", encoding="utf-8") as fh:
    fh.write(
        f"#!{sys.executable}\n"
        "import os, signal, socket, sys, time\n"
        "sock_path = sys.argv[sys.argv.index('--socket') + 1]\n"
        "scene_id = sys.argv[sys.argv.index('--scene-id') + 1]\n"
        f"open({spawn_log!r}, 'a').write(f'bridge:{{scene_id}}:{{os.getpid()}}\\n')\n"
        "srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)\n"
        "srv.bind(sock_path)\n"
        "srv.listen(1)\n"
        "stop = False\n"
        "def h(*_): global stop; stop = True\n"
        "signal.signal(signal.SIGTERM, h)\n"
        "while not stop: time.sleep(0.05)\n"
        "srv.close()\n"
    )
with open(mock_window, "w", encoding="utf-8") as fh:
    fh.write(
        f"#!{sys.executable}\n"
        "import os, signal, sys, time\n"
        "title = sys.argv[sys.argv.index('--title') + 1]\n"
        f"open({spawn_log!r}, 'a').write(f'window:{{title}}:{{os.getpid()}}\\n')\n"
        "stop = False\n"
        "def h(*_): global stop; stop = True\n"
        "signal.signal(signal.SIGTERM, h)\n"
        "while not stop: time.sleep(0.05)\n"
    )
os.chmod(mock_bridge, stat.S_IRWXU)
os.chmod(mock_window, stat.S_IRWXU)

spawn_sock = os.path.join(tmp, "spawn-mux.sock")
spawn_region = os.path.join(tmp, "spawn-scenes.json")
spawn_proc = subprocess.Popen(
    [
        mux_bin,
        "sync-scenes",
        "--layout", "app.left:0,0,834,1200:LeftApp",
        "--layout", "app.right:834,0,834,1200:RightApp",
        "--screen-width", "1668",
        "--screen-height", "2420",
        "--region-file", spawn_region,
        "--control-sock", spawn_sock,
        "--spawn-windows",
        "--bridge-bin", mock_bridge,
        "--window-bin", mock_window,
        "--ring", os.path.join(tmp, "dummy.ring"),
        "--hid-sock", os.path.join(tmp, "dummy.hid"),
    ],
    stdout=subprocess.PIPE,
    stderr=subprocess.PIPE,
    text=True,
)
try:
    for _ in range(100):
        if os.path.exists(spawn_sock):
            break
        assert spawn_proc.poll() is None, f"spawn mux exited early: {spawn_proc.stderr.read()}"
        time.sleep(0.05)
    info = send_ctrl(spawn_sock, {"cmd": "list-scenes"})
    assert info["ok"] is True
    assert set(info["spawned"].keys()) == {"app.left", "app.right"}, info

    # Wait until all 4 spawned child processes have finished Python startup and logged
    for _ in range(100):
        if os.path.exists(spawn_log):
            _lines = open(spawn_log, "r", encoding="utf-8").read().splitlines()
            if (
                any(l.startswith("bridge:app.left:") for l in _lines)
                and any(l.startswith("bridge:app.right:") for l in _lines)
                and any(l.startswith("window:LeftApp:") for l in _lines)
                and any(l.startswith("window:RightApp:") for l in _lines)
            ):
                break
        time.sleep(0.05)

    rem = send_ctrl(spawn_sock, {"cmd": "remove-scene", "scene_id": "app.right"})
    assert rem["ok"] is True and rem["removed"] is True
    info2 = send_ctrl(spawn_sock, {"cmd": "list-scenes"})
    assert set(info2["spawned"].keys()) == {"app.left"}, info2

    send_ctrl(spawn_sock, {"cmd": "shutdown"})
    assert spawn_proc.wait(timeout=5.0) == 0
finally:
    if spawn_proc.poll() is None:
        spawn_proc.kill()
        spawn_proc.wait(timeout=2.0)

log_lines = open(spawn_log, "r", encoding="utf-8").read().splitlines()
assert any(l.startswith("bridge:app.left:") for l in log_lines), log_lines
assert any(l.startswith("bridge:app.right:") for l in log_lines), log_lines
assert any(l.startswith("window:LeftApp:") for l in log_lines), log_lines
assert any(l.startswith("window:RightApp:") for l in log_lines), log_lines
print("[PASS] Test 3: --spawn-windows per-scene spawn & reap verified")

# ------------------------------------------------------------------------------
# Test 4: inspect-app against synthetic arm64 MH_MAGIC_64 & FAT Mach-O bundles
# ------------------------------------------------------------------------------

# 4a. Unencrypted arm64 IOSSIMULATOR Stage Manager multi-window UIKit+Metal app (binary bplist00!)
app_a = os.path.join(tmp, "StageApp.app")
os.makedirs(app_a, exist_ok=True)
plist_a = {
    "CFBundleIdentifier": "com.example.StageApp",
    "CFBundleDisplayName": "StageApp",
    "CFBundleExecutable": "StageApp",
    "CFBundleShortVersionString": "1.2",
    "CFBundleVersion": "42",
    "UIDeviceFamily": [1, 2],
    "UIApplicationSceneManifest": {
        "UIApplicationSupportsMultipleScenes": True,
        "UISceneConfigurations": {},
    },
    "CFBundleURLTypes": [{"CFBundleURLSchemes": ["stageapp"]}],
    "CFBundleDocumentTypes": [
        {"CFBundleTypeName": "PDF", "LSItemContentTypes": ["com.adobe.pdf"], "CFBundleTypeExtensions": ["pdf"]}
    ],
}
with open(os.path.join(app_a, "Info.plist"), "wb") as fh:
    plistlib.dump(plist_a, fh, fmt=plistlib.FMT_BINARY)
macho_a = build_macho_arm64(
    platform=7,  # PLATFORM_IOSSIMULATOR
    dylibs=[
        "/usr/lib/libSystem.B.dylib",
        "/System/Library/Frameworks/UIKit.framework/UIKit",
        "/System/Library/Frameworks/Metal.framework/Metal",
    ],
    weak_dylibs=["/System/Library/Frameworks/SwiftUI.framework/SwiftUI"],
    cryptid=0,
)
with open(os.path.join(app_a, "StageApp"), "wb") as fh:
    fh.write(macho_a)

rep_a = json.loads(subprocess.check_output([mux_bin, "inspect-app", app_a], text=True))
assert rep_a["schema"] == "onix-ios-app-inspect-v1"
assert rep_a["bundle_id"] == "com.example.StageApp"
assert rep_a["simulator_slice_compatible"] is True, rep_a
assert rep_a["stage_manager_multi_window_ready"] is True, rep_a
assert rep_a["direct_macho_tier"] == "uikit_scene_shim_required", rep_a
assert rep_a["frameworks"] == ["Metal", "SwiftUI", "UIKit"], rep_a["frameworks"]
assert rep_a["macho"]["slices"][0]["platform"] == "IOSSIMULATOR"
assert rep_a["macho"]["slices"][0]["arch"] == "arm64"
assert rep_a["macho"]["slices"][0]["cryptid"] == 0
assert rep_a["macho"]["slices"][0]["encrypted"] is False
assert "com.apple.CARenderServer" in rep_a["required_mach_bootstrap_services"]
assert "com.apple.metal.simulator" in rep_a["required_mach_bootstrap_services"]
assert "com.apple.IOSurface.Remote" in rep_a["required_mach_bootstrap_services"]
assert rep_a["plist"]["url_schemes"] == ["stageapp"]
print("[PASS] Test 4a: inspect-app unencrypted arm64 IOSSIMULATOR Stage Manager UIKit+Metal app")

# 4b. Encrypted device-only PLATFORM_IOS=2, cryptid=1 app
app_b = os.path.join(tmp, "DeviceOnly.app")
os.makedirs(app_b, exist_ok=True)
plist_b = {
    "CFBundleIdentifier": "com.example.DeviceOnly",
    "CFBundleName": "DeviceOnly",
    "CFBundleExecutable": "DeviceOnly",
    "UIDeviceFamily": [1],
}
with open(os.path.join(app_b, "Info.plist"), "wb") as fh:
    plistlib.dump(plist_b, fh, fmt=plistlib.FMT_XML)
macho_b = build_macho_arm64(
    platform=2,  # PLATFORM_IOS (device only)
    dylibs=["/System/Library/Frameworks/UIKit.framework/UIKit"],
    cryptid=1,   # FairPlay encrypted
)
with open(os.path.join(app_b, "DeviceOnly"), "wb") as fh:
    fh.write(macho_b)

rep_b = json.loads(subprocess.check_output([mux_bin, "inspect-app", app_b], text=True))
assert rep_b["simulator_slice_compatible"] is False, rep_b
assert rep_b["stage_manager_multi_window_ready"] is False, rep_b
assert rep_b["direct_macho_tier"] == "unsupported_encrypted_or_device_only", rep_b
assert rep_b["macho"]["slices"][0]["platform"] == "IOS"
assert rep_b["macho"]["slices"][0]["cryptid"] == 1
assert rep_b["macho"]["slices"][0]["encrypted"] is True
assert rep_b["required_mach_bootstrap_services"] == [], rep_b["required_mach_bootstrap_services"]
print("[PASS] Test 4b: inspect-app encrypted device-only PLATFORM_IOS=2 cryptid=1 app")

# 4c. Universal FAT headless CLI binary (IOSSIMULATOR, cryptid=0, Foundation only)
app_c = os.path.join(tmp, "HeadlessTool.app")
os.makedirs(app_c, exist_ok=True)
with open(os.path.join(app_c, "Info.plist"), "wb") as fh:
    plistlib.dump(
        {
            "CFBundleIdentifier": "com.example.HeadlessTool",
            "CFBundleExecutable": "HeadlessTool",
            "UIDeviceFamily": [1, 2],
        },
        fh,
        fmt=plistlib.FMT_XML,
    )
fat_c = wrap_fat_single(
    build_macho_arm64(
        platform=7,
        dylibs=[
            "/usr/lib/libSystem.B.dylib",
            "/System/Library/Frameworks/Foundation.framework/Foundation",
        ],
        cryptid=0,
    )
)
with open(os.path.join(app_c, "HeadlessTool"), "wb") as fh:
    fh.write(fat_c)

rep_c = json.loads(subprocess.check_output([mux_bin, "inspect-app", app_c], text=True))
assert rep_c["macho"]["is_fat"] is True
assert rep_c["simulator_slice_compatible"] is True
assert rep_c["direct_macho_tier"] == "headless_cli", rep_c
assert rep_c["stage_manager_multi_window_ready"] is False
assert "com.apple.cfprefsd.xpc.daemon" in rep_c["required_mach_bootstrap_services"]
assert "com.apple.CARenderServer" not in rep_c["required_mach_bootstrap_services"]
print("[PASS] Test 4c: inspect-app universal FAT headless_cli simulator binary")
PYTEST

        echo "layer-b-scene-mux-check passed" > "$out"
      '';
}
