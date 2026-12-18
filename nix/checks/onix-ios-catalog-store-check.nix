# SPDX-License-Identifier: Apache-2.0
# Pure-sandbox checks for onix-ios-catalog v0.2.0:
#   - Apache-2.0 closure firewall (zero x86sim/qemu-vphone store refs)
#   - Onix App Center TUI (`store --headless-dump` and `store --headless-dump --json`)
#     including categories, apps, keybindings, filters, and [INSTALLED] badge scanning
#   - Zero-Mac cross-compile builder (`build-local`):
#     * scaffold-demo -> build-local --dry-run --json (arm64-apple-ios17.0-simulator,
#       Info.plist, detected sources, X86SIM_DATA RuntimeRoot auto-discovery, --remote-mac fallback)
#     * pure-Python --emit-macho-stub XML & binary Info.plist + PNG icon packaging
#     * mock clang + ld64.lld toolchain producing valid arm64 PLATFORM_IOSSIMULATOR .app bundle
#       + Mach-O validation (and rejection of encrypted / device-only / non-arm64 binaries)
#     * --watch --watch-once --on-rebuild trigger, real mtime-change rebuild trigger,
#       and default `onix-ios --install-app <bundle> --open <bundle_id>` watch hook
{ pkgs, self, system, packages }:

let
  inherit (pkgs) lib;
in
lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
  onix-ios-catalog-store-check =
    let
      catalogPkg =
        packages.onix-ios-catalog
          or (import ../packages/onix-ios-catalog.nix { inherit pkgs system; }).onix-ios-catalog;
    in
    pkgs.runCommand "onix-darwin-onix-ios-catalog-store-check"
      {
        nativeBuildInputs = [
          pkgs.jq
          pkgs.python3
        ];
        exportReferencesGraph = [
          "catalog-store-refs"
          catalogPkg
        ];
      }
      ''
        set -euo pipefail

        # 1. Apache-2.0 closure firewall & version check
        test "${catalogPkg.meta.license.spdxId}" = "Apache-2.0"
        test -x "${catalogPkg}/bin/onix-ios-catalog"
        "${catalogPkg}/bin/onix-ios-catalog" --version | grep -q "0.3.0"

        python3 - "${catalogPkg}" catalog-store-refs <<"PYFW"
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
print(f"[PASS] Apache-2.0 closure firewall verified for v0.2.0 ({len(lines)} store paths, zero x86sim/qemu-vphone)")
PYFW

        # 2. Pure-sandbox functional tests for store TUI & Zero-Mac build-local
        tmp="$(mktemp -d)"
        trap 'rm -rf "$tmp"' EXIT

        python3 - "${catalogPkg}/bin/onix-ios-catalog" "$tmp" <<"PYTEST"
import json
import os
import plistlib
import stat
import struct
import subprocess
import sys
import threading
import time

cat_bin, tmp = sys.argv[1:3]


def run_cli(args, *, expect_ok=True, env_override=None):
    env = os.environ.copy()
    env.pop("X86SIM_DATA", None)
    env.pop("ONIX_IOS_SDK", None)
    env.pop("ONIX_IOS_INSTALLED_DIR", None)
    if env_override:
        env.update(env_override)
    proc = subprocess.run(
        [cat_bin, *args],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        env=env,
        check=False,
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


def run_json(args, *, expect_ok=True, env_override=None):
    proc = run_cli(args, expect_ok=expect_ok, env_override=env_override)
    try:
        doc = json.loads(proc.stdout)
    except Exception as exc:
        raise AssertionError(
            f"invalid JSON output for {args}: {exc}\nSTDOUT:\n{proc.stdout}\nSTDERR:\n{proc.stderr}"
        ) from exc
    assert doc.get("ok") is expect_ok, f"unexpected ok={doc.get('ok')} for {args}: {doc}"
    return doc


# ==============================================================================
# Part A: Onix App Center TUI (`store --headless-dump` & `--json`)
# ==============================================================================
installed_root = os.path.join(tmp, "mock-installed")
for bundle_dir_name, bundle_id, app_name, ver in (
    ("NetNewsWire.app", "com.ranchero.NetNewsWire.iOS", "NetNewsWire", "6.1.4"),
    ("SwiftHelloiPad.app", "dev.onixos.swifthelloipad", "SwiftHelloiPad", "0.2.0"),
):
    app_dir = os.path.join(installed_root, "Containers", "Bundle", "Application", bundle_dir_name)
    os.makedirs(app_dir, exist_ok=True)
    with open(os.path.join(app_dir, "Info.plist"), "wb") as fh:
        plistlib.dump(
            {
                "CFBundleIdentifier": bundle_id,
                "CFBundleName": app_name,
                "CFBundleShortVersionString": ver,
            },
            fh,
            fmt=plistlib.FMT_XML,
        )

dump_proc = run_cli(
    [
        "store",
        "--headless-dump",
        "--installed-dir",
        installed_root,
        "--select",
        "netnewswire",
    ]
)
dump_out = dump_proc.stdout
assert "Onix App Center" in dump_out
assert "v0.3.0" in dump_out
assert "[INSTALLED]" in dump_out
assert "NetNewsWire" in dump_out
assert "Swift Hello iPad" in dump_out
assert "DEVELOPER" in dump_out
assert "NEWS" in dump_out
assert "[MIT]" in dump_out
assert "[iPad+SM]" in dump_out
assert "[i] Install" in dump_out
assert "[r] Launch" in dump_out
assert "--wayland-native" in dump_out
assert "[s] Snapshot" in dump_out
assert "onix-ios-snapshot save" in dump_out
assert "[n] Scaffold" in dump_out
assert "[b] Build Local" in dump_out
assert "[/] Search" in dump_out
assert "[q] Quit" in dump_out

dump_json = run_json(
    [
        "store",
        "--headless-dump",
        "--json",
        "--installed-dir",
        installed_root,
        "--select",
        "netnewswire",
    ]
)
assert dump_json["version"] == "0.3.0"
assert dump_json["action"] == "store"
assert dump_json["mode"] == "headless-dump"
assert dump_json["counts"]["total"] >= 15
assert dump_json["counts"]["filtered"] == dump_json["counts"]["total"]
assert dump_json["counts"]["installed_total"] == 2
assert dump_json["counts"]["installed_filtered"] == 2
assert "com.ranchero.NetNewsWire.iOS" in dump_json["installed_bundle_ids"]
assert "dev.onixos.swifthelloipad" in dump_json["installed_bundle_ids"]
assert dump_json["selected_app"]["id"] == "netnewswire"
assert dump_json["selected_app"]["installed"] is True
assert dump_json["selected_app"]["badges"]["installed"] == "[INSTALLED]"
assert "onix-ios open com.ranchero.NetNewsWire.iOS --wayland-native" in dump_json["selected_app"]["actions"]["launch"]
assert "onix-ios-snapshot save" in dump_json["selected_app"]["actions"]["snapshot"]
assert "build-local" in dump_json["selected_app"]["actions"]["build_local"]
kb_keys = {k["key"] for k in dump_json["keybindings"]}
assert {"i", "r", "s", "n", "b", "/", "Tab", "q"}.issubset(kb_keys)
assert "Onix App Center" in dump_json["rendered_dashboard"]

# Category + iPad-only + search filters in store
dev_json = run_json(["store", "--headless-dump", "--json", "--category", "developer", "--ipad-only"])
assert dev_json["counts"]["filtered"] >= 2
assert all(a["category"] == "developer" and a["ipad_native"] for a in dev_json["apps"])

search_json = run_json(["store", "--headless-dump", "--json", "--search", "rss"])
assert search_json["counts"]["filtered"] >= 1
assert search_json["apps"][0]["id"] == "netnewswire"
print("[PASS] Onix App Center TUI (--headless-dump, --json, categories, search, keybindings, [INSTALLED] badges)")

# ==============================================================================
# Part B: scaffold-demo -> build-local --dry-run --json + remote-mac + RuntimeRoot
# ==============================================================================
demo_dir = os.path.join(tmp, "ZeroMacDemo")
scaf = run_json(["scaffold-demo", demo_dir, "--json"])
assert scaf["name"] == "ZeroMacDemo"

dry_plan = run_json(
    [
        "build-local",
        demo_dir,
        "--dry-run",
        "--json",
        "--remote-mac",
        "mac-builder.local",
    ]
)
assert dry_plan["action"] == "build-local"
assert dry_plan["dry_run"] is True
assert dry_plan["target_triple"] == "arm64-apple-ios17.0-simulator"
assert dry_plan["project"]["name"] == "ZeroMacDemo"
assert dry_plan["project"]["bundle_id"] == "dev.onixos.zeromacdemo"
assert dry_plan["project"]["language"] == "swift"
assert dry_plan["project"]["info_plist"].endswith("Info.plist")
assert any(s.endswith("ZeroMacDemo.swift") for s in dry_plan["project"]["sources"]["swift"])
assert dry_plan["info_plist_preview"]["CFBundleIdentifier"] == "dev.onixos.zeromacdemo"
assert dry_plan["info_plist_preview"]["DTPlatformName"] == "iphonesimulator"
assert dry_plan["remote_mac_fallback"]["configured"] is True
assert dry_plan["remote_mac_fallback"]["host"] == "mac-builder.local"
assert "xcodebuild" in dry_plan["remote_mac_fallback"]["xcodebuild_command"]
assert "-sdk iphonesimulator" in dry_plan["remote_mac_fallback"]["xcodebuild_command"]
assert "-arch arm64" in dry_plan["remote_mac_fallback"]["xcodebuild_command"]
assert dry_plan["remote_mac_fallback"]["ssh_command"][0] == "ssh"
assert dry_plan["remote_mac_fallback"]["ssh_command"][1] == "mac-builder.local"

# Verify $X86SIM_DATA/runtimes/ios-*/RuntimeRoot auto-discovery
mock_x86sim_data = os.path.join(tmp, "x86sim-data")
mock_runtime_root = os.path.join(mock_x86sim_data, "runtimes", "ios-17.4", "RuntimeRoot")
os.makedirs(os.path.join(mock_runtime_root, "System", "Library", "Frameworks"), exist_ok=True)
os.makedirs(os.path.join(mock_runtime_root, "usr", "lib"), exist_ok=True)

sdk_plan = run_json(
    ["build-local", demo_dir, "--dry-run", "--json"],
    env_override={"X86SIM_DATA": mock_x86sim_data},
)
assert sdk_plan["sdk"]["found"] is True
assert sdk_plan["sdk"]["source"] == "x86sim_data"
assert sdk_plan["sdk"]["path"] == mock_runtime_root
assert sdk_plan["sdk"]["has_frameworks"] is True

# Pure-Python --emit-macho-stub with binary Info.plist + PNG icon
fake_png = os.path.join(demo_dir, "AppIcon.png")
with open(fake_png, "wb") as fh:
    fh.write(b"\x89PNG\r\n\x1a\n" + b"\x00" * 32)

stub_out = os.path.join(tmp, "stub-build")
stub_res = run_json(
    [
        "build-local",
        demo_dir,
        "--out",
        stub_out,
        "--emit-macho-stub",
        "--plist-format",
        "binary",
        "--json",
    ]
)
assert stub_res["strategy"] == "macho-stub"
assert stub_res["validation"]["platform"] == "IOSSIMULATOR"
assert stub_res["validation"]["platform_id"] == 7
assert stub_res["validation"]["cryptid"] == 0
assert stub_res["validation"]["cpu_type_arm64"] is True
assert "arm64" in stub_res["validation"]["arches"]
assert os.path.isfile(stub_res["executable_path"])
assert os.path.isfile(stub_res["icon_path"])
with open(stub_res["info_plist_path"], "rb") as fh:
    raw_bplist = fh.read()
assert raw_bplist.startswith(b"bplist00"), "expected binary Info.plist"
parsed_pl = plistlib.loads(raw_bplist)
assert parsed_pl["CFBundleIdentifier"] == "dev.onixos.zeromacdemo"
assert parsed_pl["CFBundleIconFile"] == "AppIcon.png"
print("[PASS] scaffold-demo -> build-local --dry-run, X86SIM_DATA RuntimeRoot discovery, remote-mac fallback, & --emit-macho-stub")

# ==============================================================================
# Part C: Mock clang + ld64.lld cross-compile, Mach-O validation, & --watch
# ==============================================================================
c_proj = os.path.join(tmp, "TinyCApp")
os.makedirs(os.path.join(c_proj, "Sources"), exist_ok=True)
with open(os.path.join(c_proj, "Sources", "main.c"), "w", encoding="utf-8") as fh:
    fh.write("int main(void) { return 0; }\n")
with open(os.path.join(c_proj, "Info.plist"), "wb") as fh:
    plistlib.dump(
        {
            "CFBundleIdentifier": "dev.onixos.tinycapp",
            "CFBundleExecutable": "TinyCApp",
            "CFBundleName": "TinyCApp",
            "MinimumOSVersion": "17.0",
        },
        fh,
        fmt=plistlib.FMT_XML,
    )

mock_bin_dir = os.path.join(tmp, "mock-toolchain")
os.makedirs(mock_bin_dir, exist_ok=True)
toolchain_log = os.path.join(tmp, "toolchain.log")

mock_clang = os.path.join(mock_bin_dir, "clang")
with open(mock_clang, "w", encoding="utf-8") as fh:
    fh.write(
        f"#!{sys.executable}\n"
        "import json, sys\n"
        "args = sys.argv[1:]\n"
        f"with open({toolchain_log!r}, 'a', encoding='utf-8') as log:\n"
        "    log.write(json.dumps({'tool': 'clang', 'args': args}) + '\\n')\n"
        "out_idx = args.index('-o') + 1\n"
        "with open(args[out_idx], 'wb') as out:\n"
        "    out.write(b'MOCK_ARM64_OBJ')\n"
    )
os.chmod(mock_clang, os.stat(mock_clang).st_mode | stat.S_IXUSR)

mock_lld = os.path.join(mock_bin_dir, "ld64.lld")
with open(mock_lld, "w", encoding="utf-8") as fh:
    fh.write(
        f"#!{sys.executable}\n"
        "import json, os, struct, sys\n"
        "args = sys.argv[1:]\n"
        f"with open({toolchain_log!r}, 'a', encoding='utf-8') as log:\n"
        "    log.write(json.dumps({'tool': 'ld64.lld', 'args': args}) + '\\n')\n"
        "out_idx = args.index('-o') + 1\n"
        "mode = os.environ.get('MOCK_LLD_MODE', 'valid')\n"
        "cpu = 0x01000007 if mode == 'x86_64' else 0x0100000C\n"
        "plat = 2 if mode == 'device' else 7\n"
        "cryptid = 1 if mode == 'encrypted' else 0\n"
        "lc_build = struct.pack('<IIIIII', 0x32, 24, plat, 0x00110000, 0x00110000, 0)\n"
        "lc_enc = struct.pack('<IIIIII', 0x2C, 24, 0x4000, 0x1000, cryptid, 0)\n"
        "cmds = lc_build + lc_enc\n"
        "hdr = struct.pack('<IiiIIIII', 0xFEEDFACF, cpu, 0, 2, 2, len(cmds), 0, 0)\n"
        "with open(args[out_idx], 'wb') as out:\n"
        "    out.write(hdr + cmds)\n"
    )
os.chmod(mock_lld, os.stat(mock_lld).st_mode | stat.S_IXUSR)

# 1) Valid mock clang + ld64.lld build + --watch --watch-once --on-rebuild
rebuild_log = os.path.join(tmp, "rebuild-hook.log")
on_rebuild_cmd = (
    f"{sys.executable} -c "
    f"\"import json, os; open({rebuild_log!r}, 'a').write(json.dumps({{'bundle': os.environ['ONIX_APP_BUNDLE'], 'bundle_id': os.environ['ONIX_BUNDLE_ID'], 'count': os.environ['ONIX_REBUILD_COUNT']}}) + '\\n')\""
)

build_out = os.path.join(tmp, "c-build-out")
c_res = run_json(
    [
        "build-local",
        c_proj,
        "--out",
        build_out,
        "--toolchain",
        "clang",
        "--clang-bin",
        mock_clang,
        "--lld-bin",
        mock_lld,
        "--watch",
        "--watch-once",
        "--on-rebuild",
        on_rebuild_cmd,
        "--json",
    ],
    env_override={"X86SIM_DATA": mock_x86sim_data},
)
assert c_res["strategy"] == "local-clang-lld"
assert c_res["target_triple"] == "arm64-apple-ios17.0-simulator"
assert c_res["validation"]["platform"] == "IOSSIMULATOR"
assert c_res["validation"]["platform_id"] == 7
assert c_res["validation"]["cryptid"] == 0
assert c_res["validation"]["arches"] == ["arm64"]
assert c_res["watch"]["enabled"] is True
assert c_res["watch"]["once"] is True
assert c_res["watch"]["rebuild_count"] == 1
assert len(c_res["watch"]["hook_runs"]) == 1
assert c_res["watch"]["hook_runs"][0]["returncode"] == 0

tool_calls = [json.loads(line) for line in open(toolchain_log, "r", encoding="utf-8") if line.strip()]
assert len(tool_calls) == 2
assert tool_calls[0]["tool"] == "clang"
assert "arm64-apple-ios17.0-simulator" in tool_calls[0]["args"]
assert "-isysroot" in tool_calls[0]["args"] and mock_runtime_root in tool_calls[0]["args"]
assert tool_calls[1]["tool"] == "ld64.lld"
assert "-arch" in tool_calls[1]["args"] and "arm64" in tool_calls[1]["args"]
assert "ios-simulator" in tool_calls[1]["args"]

hook_entries = [json.loads(line) for line in open(rebuild_log, "r", encoding="utf-8") if line.strip()]
assert len(hook_entries) == 1
assert hook_entries[0]["bundle"] == c_res["output_bundle"]
assert hook_entries[0]["bundle_id"] == "dev.onixos.tinycapp"
assert hook_entries[0]["count"] == "1"

# 2) Real mtime-change polling trigger (--watch --watch-once --watch-wait-change)
before_tool_calls = len(tool_calls)
stop_touch = threading.Event()
def _touch_source_after_initial_build():
    deadline = time.monotonic() + 10.0
    while not stop_touch.is_set() and time.monotonic() < deadline:
        try:
            cur_lines = sum(1 for ln in open(toolchain_log, "r", encoding="utf-8") if ln.strip())
        except OSError:
            cur_lines = 0
        if cur_lines >= before_tool_calls + 2:
            break
        time.sleep(0.05)
    time.sleep(0.08)
    src_path = os.path.join(c_proj, "Sources", "main.c")
    with open(src_path, "a", encoding="utf-8") as fh:
        fh.write("/* hot-reload touch */\n")

t = threading.Thread(target=_touch_source_after_initial_build, daemon=True)
t.start()
watch_change_res = run_json(
    [
        "build-local",
        c_proj,
        "--out",
        build_out,
        "--toolchain",
        "clang",
        "--clang-bin",
        mock_clang,
        "--lld-bin",
        mock_lld,
        "--watch",
        "--watch-once",
        "--watch-wait-change",
        "--watch-interval",
        "0.04",
        "--watch-timeout",
        "15.0",
        "--on-rebuild",
        on_rebuild_cmd,
        "--json",
    ],
    env_override={"X86SIM_DATA": mock_x86sim_data},
)
stop_touch.set()
t.join(timeout=5.0)
assert watch_change_res["watch"]["rebuild_count"] == 2
assert "Sources/main.c" in watch_change_res["watch"]["changed_files"]
assert len(watch_change_res["watch"]["hook_runs"]) == 1

# 3) Default watch deploy invokes `onix-ios --install-app <bundle> --open <bundle_id>`
mock_onix_log = os.path.join(tmp, "mock-onix-watch.log")
mock_onix = os.path.join(tmp, "mock-onix-ios")
with open(mock_onix, "w", encoding="utf-8") as fh:
    fh.write(
        f"#!{sys.executable}\n"
        "import json, sys\n"
        f"open({mock_onix_log!r}, 'a', encoding='utf-8').write(json.dumps(sys.argv[1:]) + '\\n')\n"
    )
os.chmod(mock_onix, os.stat(mock_onix).st_mode | stat.S_IXUSR)

default_watch_res = run_json(
    [
        "build-local",
        c_proj,
        "--out",
        build_out,
        "--toolchain",
        "clang",
        "--clang-bin",
        mock_clang,
        "--lld-bin",
        mock_lld,
        "--onix-ios-bin",
        mock_onix,
        "--watch",
        "--watch-once",
        "--json",
    ],
    env_override={"X86SIM_DATA": mock_x86sim_data},
)
onix_calls = [json.loads(line) for line in open(mock_onix_log, "r", encoding="utf-8") if line.strip()]
assert len(onix_calls) == 1
assert onix_calls[0] == [
    "--install-app",
    default_watch_res["output_bundle"],
    "--open",
    "dev.onixos.tinycapp",
]

# 4) Reject invalid Mach-O outputs (encrypted, device-only, x86_64-only)
for bad_mode, expected_substr in (
    ("encrypted", "encrypted"),
    ("device", "simulator"),
    ("x86_64", "arm64"),
):
    bad_res = run_json(
        [
            "build-local",
            c_proj,
            "--out",
            os.path.join(tmp, f"bad-{bad_mode}"),
            "--toolchain",
            "clang",
            "--clang-bin",
            mock_clang,
            "--lld-bin",
            mock_lld,
            "--json",
        ],
        expect_ok=False,
        env_override={"X86SIM_DATA": mock_x86sim_data, "MOCK_LLD_MODE": bad_mode},
    )
    assert expected_substr in bad_res["error"].lower(), f"unexpected error for {bad_mode}: {bad_res}"

print("[PASS] Mock clang/lld arm64 simulator cross-compile, Mach-O validation gate, and --watch hot-reload verified")
PYTEST

        echo "onix-ios-catalog-store-check passed" > "$out"
      '';
}
