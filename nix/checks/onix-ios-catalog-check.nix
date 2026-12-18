# SPDX-License-Identifier: Apache-2.0
# Pure-sandbox checks for onix-ios-catalog:
#   - Apache-2.0 closure firewall (zero x86sim/qemu-vphone store refs)
#   - catalog.json schema audit (>= 12 open-source apps, valid SPDX licenses, zero blocked repos)
#   - list / list --ipad-only / search / info CLI verification
#   - install-github simulator .app.zip & .ipa selection, --build-fallback, and blocked-repo refusal
#   - Live pure-sandbox Mach-O validation: accepts PLATFORM_IOSSIMULATOR + cryptid==0,
#     refuses FairPlay-encrypted (cryptid!=0) and device-only (PLATFORM_IOS=2) binaries
#   - scaffold-demo SwiftUI iPad project generation (Package.swift, Info.plist, Sources/DemoApp.swift)
{ pkgs, self, system, packages }:

let
  inherit (pkgs) lib;
in
lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
  onix-ios-catalog-check =
    let
      catalogPkg =
        packages.onix-ios-catalog
          or (import ../packages/onix-ios-catalog.nix { inherit pkgs system; }).onix-ios-catalog;
    in
    pkgs.runCommand "onix-darwin-onix-ios-catalog-check"
      {
        nativeBuildInputs = [
          pkgs.jq
          pkgs.python3
        ];
        exportReferencesGraph = [
          "catalog-refs"
          catalogPkg
        ];
      }
      ''
        set -euo pipefail

        # 1. Apache-2.0 closure firewall & package layout sanity
        test "${catalogPkg.meta.license.spdxId}" = "Apache-2.0"
        test -x "${catalogPkg}/bin/onix-ios-catalog"
        test -f "${catalogPkg}/share/onix-ios-catalog/catalog.json"

        python3 - "${catalogPkg}" catalog-refs <<"PYFW"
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

        # 2. Pure-sandbox functional test suite
        tmp="$(mktemp -d)"
        trap 'rm -rf "$tmp"' EXIT

        python3 - "${catalogPkg}/bin/onix-ios-catalog" "${catalogPkg}/share/onix-ios-catalog/catalog.json" "$tmp" <<"PYTEST"
import json
import os
import plistlib
import stat
import struct
import subprocess
import sys
import zipfile

cat_bin, cat_json_path, tmp = sys.argv[1:4]


def run_cli(args, *, expect_ok=True, env_override=None):
    env = os.environ.copy()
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


def build_synthetic_macho(platform_id: int, cryptid: int = 0) -> bytes:
    """Construct a minimal valid 64-bit arm64 Mach-O binary with LC_BUILD_VERSION + optional LC_ENCRYPTION_INFO_64."""
    MH_MAGIC_64 = 0xFEEDFACF
    CPU_TYPE_ARM64 = 0x0100000C
    MH_EXECUTE = 2
    LC_BUILD_VERSION = 0x00000032
    LC_ENCRYPTION_INFO_64 = 0x0000002C

    lc_build = struct.pack("<IIIIII", LC_BUILD_VERSION, 24, platform_id, 0x00110000, 0x00110000, 0)
    cmds = lc_build
    ncmds = 1
    if cryptid is not None:
        lc_enc = struct.pack("<IIIIII", LC_ENCRYPTION_INFO_64, 24, 0x4000, 0x1000, cryptid, 0)
        cmds += lc_enc
        ncmds += 1

    header = struct.pack("<IiiIIIII", MH_MAGIC_64, CPU_TYPE_ARM64, 0, MH_EXECUTE, ncmds, len(cmds), 0, 0)
    return header + cmds


def create_mock_app_archive(dest_path: str, *, app_name: str, bundle_id: str, platform_id: int, cryptid: int, as_ipa: bool):
    macho = build_synthetic_macho(platform_id=platform_id, cryptid=cryptid)
    plist_bytes = plistlib.dumps(
        {
            "CFBundleIdentifier": bundle_id,
            "CFBundleExecutable": app_name,
            "CFBundleName": app_name,
            "CFBundleShortVersionString": "1.2.3",
        },
        fmt=plistlib.FMT_XML,
    )
    prefix = f"Payload/{app_name}.app" if as_ipa else f"{app_name}.app"
    with zipfile.ZipFile(dest_path, "w") as zf:
        zf.writestr(f"{prefix}/Info.plist", plist_bytes)
        zf.writestr(f"{prefix}/{app_name}", macho)


# --- 2a. Direct catalog.json schema audit ---
with open(cat_json_path, "r", encoding="utf-8") as fh:
    catalog_doc = json.load(fh)

assert catalog_doc["schema"] == "onix-ios-catalog-v1"
assert catalog_doc["license"] == "Apache-2.0"
apps = catalog_doc["apps"]
assert len(apps) >= 12, f"Expected >= 12 apps in catalog, got {len(apps)}"

allowed_spdx = {
    "MIT", "Apache-2.0", "BSD-2-Clause", "BSD-3-Clause", "ISC", "MPL-2.0",
    "GPL-2.0-only", "GPL-2.0-or-later", "GPL-3.0-only", "GPL-3.0-or-later",
    "LGPL-2.1-only", "LGPL-2.1-or-later", "LGPL-3.0-only", "LGPL-3.0-or-later",
    "AGPL-3.0-only", "AGPL-3.0-or-later", "Zlib", "Unlicense", "0BSD",
}
valid_methods = {"swift-spm", "xcode-project", "release-zip"}
blocked = {("vinitjogani", "runway"), ("oosexgang", "xnu-opencore")}

seen_ids = set()
seen_bundles = set()
for app in apps:
    assert app["id"] not in seen_ids, f"duplicate id: {app['id']}"
    seen_ids.add(app["id"])
    assert app["bundle_id"] not in seen_bundles, f"duplicate bundle_id: {app['bundle_id']}"
    seen_bundles.add(app["bundle_id"])
    assert app["license"] in allowed_spdx, f"unexpected license: {app['license']}"
    assert app["build_method"] in valid_methods, f"unexpected build_method: {app['build_method']}"
    assert isinstance(app["ipad_native"], bool)
    assert isinstance(app["stage_manager"], bool)
    assert isinstance(app["tags"], list) and len(app["tags"]) >= 1
    repo_low = app["repo"].lower()
    for owner, repo in blocked:
        assert f"/{owner}/{repo}" not in repo_low, f"blocked repo in catalog: {app['repo']}"

assert "netnewswire" in seen_ids
assert "swift-hello-ipad" in seen_ids
print(f"[PASS] catalog.json schema & SPDX audit ({len(apps)} open-source apps)")

# --- 2b. list, search, info CLI tests ---
list_all = run_json(["list", "--json"])
assert list_all["count"] == len(apps)
assert len(list_all["apps"]) == len(apps)

list_table = run_cli(["list"])
assert "netnewswire" in list_table.stdout
assert "swift-hello-ipad" in list_table.stdout

list_ipad = run_json(["list", "--ipad-only", "--json"])
assert list_ipad["count"] >= 11
assert list_ipad["count"] < list_all["count"], "expected at least one non-iPad-native entry to test filtering"
assert all(a["ipad_native"] is True for a in list_ipad["apps"])

list_dev = run_json(["list", "--category", "developer", "--json"])
assert list_dev["count"] >= 2
assert all(a["category"] == "developer" for a in list_dev["apps"])

search_rss = run_json(["search", "rss", "--json"])
assert search_rss["count"] >= 1
assert search_rss["apps"][0]["id"] == "netnewswire"

search_fuzzy = run_json(["search", "jellyfn", "--json"])
assert any(a["id"] == "swiftfin" for a in search_fuzzy["apps"])

info_nnw = run_json(["info", "netnewswire", "--json"])
assert info_nnw["app"]["id"] == "netnewswire"
assert info_nnw["app"]["license"] == "MIT"
assert "NetNewsWire-iOS" in info_nnw["commands"]["build"]
assert "onix-ios-catalog install netnewswire" in info_nnw["commands"]["install"]

info_missing = run_json(["info", "does-not-exist", "--json"], expect_ok=False)
assert "not found" in info_missing["error"].lower()
print("[PASS] list, list --ipad-only, search, and info verified")

# --- 2c. install-github --dry-run asset selection & build fallback ---
mock_sim_release = os.path.join(tmp, "release-sim.json")
with open(mock_sim_release, "w", encoding="utf-8") as fh:
    json.dump(
        {
            "tag_name": "v2.0.0",
            "assets": [
                {"name": "Demo-macOS.dmg", "size": 5000, "browser_download_url": "https://example.invalid/Demo-macOS.dmg"},
                {"name": "Demo-iOS-Device.ipa", "size": 4000, "browser_download_url": "https://example.invalid/Demo-iOS-Device.ipa"},
                {"name": "Demo-iOS-Simulator.app.zip", "size": 4200, "browser_download_url": "https://example.invalid/Demo-iOS-Simulator.app.zip"},
                {"name": "SHA256SUMS.txt", "size": 120, "browser_download_url": "https://example.invalid/SHA256SUMS.txt"},
            ],
        },
        fh,
    )

plan_sim = run_json(["install-github", "owner/demo", "--release-json", mock_sim_release, "--dry-run"])
assert plan_sim["strategy"] == "release-asset"
assert plan_sim["selected_asset"]["name"] == "Demo-iOS-Simulator.app.zip"
assert plan_sim["release_tag"] == "v2.0.0"

mock_ipa_release = os.path.join(tmp, "release-ipa.json")
with open(mock_ipa_release, "w", encoding="utf-8") as fh:
    json.dump(
        {
            "tag_name": "v2.1.0",
            "assets": [
                {"name": "Demo-linux-x86_64.tar.gz", "size": 3000, "browser_download_url": "https://example.invalid/linux.tar.gz"},
                {"name": "Demo-iOS.ipa", "size": 3800, "browser_download_url": "https://example.invalid/Demo-iOS.ipa"},
            ],
        },
        fh,
    )

plan_ipa = run_json(["install-github", "owner/demo@v2.1.0", "--release-json", mock_ipa_release, "--dry-run"])
assert plan_ipa["strategy"] == "release-asset"
assert plan_ipa["selected_asset"]["name"] == "Demo-iOS.ipa"

mock_empty_release = os.path.join(tmp, "release-no-sim.json")
with open(mock_empty_release, "w", encoding="utf-8") as fh:
    json.dump(
        {
            "tag_name": "v3.0.0",
            "assets": [
                {"name": "Demo-macOS-arm64.dmg", "size": 6000, "browser_download_url": "https://example.invalid/Demo.dmg"},
                {"name": "Demo-linux-x86_64.tar.gz", "size": 6000, "browser_download_url": "https://example.invalid/Demo-linux.tar.gz"},
            ],
        },
        fh,
    )

err_no_fallback = run_json(["install-github", "owner/demo", "--release-json", mock_empty_release, "--dry-run"], expect_ok=False)
assert "build-fallback" in err_no_fallback["error"]

plan_fallback = run_json(
    [
        "install-github",
        "owner/demo",
        "--release-json",
        mock_empty_release,
        "--scheme",
        "DemoScheme",
        "--build-fallback",
        "--run",
        "--dry-run",
    ]
)
assert plan_fallback["strategy"] == "build-fallback"
assert plan_fallback["fallback_reason"] == "no_compatible_simulator_asset"
assert "build-app" in plan_fallback["command"]
assert "https://github.com/owner/demo" in plan_fallback["command"]
assert "--scheme" in plan_fallback["command"] and "DemoScheme" in plan_fallback["command"]
assert "--install" in plan_fallback["command"]
assert "--run" in plan_fallback["command"]

# Blocked unlicensed repo refusal
blocked_err = run_json(["install-github", "vinitjogani/" + "runway", "--dry-run"], expect_ok=False)
assert "blocked" in blocked_err["error"].lower()
print("[PASS] install-github asset selection, build-fallback, and blocked-repo refusal verified")

# --- 2d. Live pure-sandbox Mach-O validation & mock onix-ios installation ---
mock_onix_log = os.path.join(tmp, "mock-onix-ios.log")
mock_onix_bin = os.path.join(tmp, "mock-onix-ios")
with open(mock_onix_bin, "w", encoding="utf-8") as fh:
    fh.write(
        f"#!{sys.executable}\n"
        "import json, os, sys\n"
        f"with open({mock_onix_log!r}, 'a', encoding='utf-8') as out:\n"
        "    out.write(json.dumps(sys.argv[1:]) + '\\n')\n"
    )
os.chmod(mock_onix_bin, os.stat(mock_onix_bin).st_mode | stat.S_IXUSR)

valid_zip = os.path.join(tmp, "GoodSim.app.zip")
create_mock_app_archive(valid_zip, app_name="GoodSim", bundle_id="dev.onixos.goodsim", platform_id=7, cryptid=0, as_ipa=False)
valid_rel = os.path.join(tmp, "rel-valid.json")
with open(valid_rel, "w", encoding="utf-8") as fh:
    json.dump(
        {"tag_name": "v1.0.0", "assets": [{"name": "GoodSim-Simulator.app.zip", "browser_download_url": f"file://{valid_zip}"}]},
        fh,
    )

res_valid = run_json(
    [
        "install-github",
        "owner/goodsim",
        "--release-json",
        valid_rel,
        "--onix-ios-bin",
        mock_onix_bin,
        "--device",
        "onix-ipad",
        "--run",
        "--json",
    ]
)
assert res_valid["validation"]["platform"] == "IOSSIMULATOR"
assert res_valid["validation"]["cryptid"] == 0
assert res_valid["validation"]["bundle_id"] == "dev.onixos.goodsim"
with open(mock_onix_log, "r", encoding="utf-8") as fh:
    logged_calls = [json.loads(line) for line in fh if line.strip()]
assert len(logged_calls) == 1
assert "--install" in logged_calls[0]
assert "--app" in logged_calls[0] and "dev.onixos.goodsim" in logged_calls[0]
assert "--trim-chrome" in logged_calls[0]

# Also verify valid unencrypted simulator .ipa (Payload/GoodIpa.app)
valid_ipa = os.path.join(tmp, "GoodIpa-simulator.ipa")
create_mock_app_archive(valid_ipa, app_name="GoodIpa", bundle_id="dev.onixos.goodipa", platform_id=7, cryptid=0, as_ipa=True)
valid_ipa_rel = os.path.join(tmp, "rel-valid-ipa.json")
with open(valid_ipa_rel, "w", encoding="utf-8") as fh:
    json.dump(
        {"tag_name": "v1.0.1", "assets": [{"name": "GoodIpa-simulator.ipa", "browser_download_url": f"file://{valid_ipa}"}]},
        fh,
    )
res_ipa = run_json(
    [
        "install-github",
        "owner/goodipa",
        "--release-json",
        valid_ipa_rel,
        "--onix-ios-bin",
        mock_onix_bin,
        "--json",
    ]
)
assert res_ipa["validation"]["bundle_id"] == "dev.onixos.goodipa"

# Refuse FairPlay-encrypted binary (cryptid == 1)
enc_zip = os.path.join(tmp, "Encrypted.app.zip")
create_mock_app_archive(enc_zip, app_name="Encrypted", bundle_id="dev.onixos.enc", platform_id=7, cryptid=1, as_ipa=False)
enc_rel = os.path.join(tmp, "rel-enc.json")
with open(enc_rel, "w", encoding="utf-8") as fh:
    json.dump(
        {"tag_name": "v1.0.0", "assets": [{"name": "Encrypted-Simulator.app.zip", "browser_download_url": f"file://{enc_zip}"}]},
        fh,
    )
before_count = len(open(mock_onix_log, "r", encoding="utf-8").readlines())
err_enc = run_json(
    ["install-github", "owner/enc", "--release-json", enc_rel, "--onix-ios-bin", mock_onix_bin, "--json"],
    expect_ok=False,
)
assert "encrypted" in err_enc["error"].lower() or "cryptid" in err_enc["error"].lower()
assert len(open(mock_onix_log, "r", encoding="utf-8").readlines()) == before_count

# Refuse device-only binary (PLATFORM_IOS = 2)
dev_ipa = os.path.join(tmp, "DeviceOnly.ipa")
create_mock_app_archive(dev_ipa, app_name="DeviceOnly", bundle_id="dev.onixos.devonly", platform_id=2, cryptid=0, as_ipa=True)
dev_rel = os.path.join(tmp, "rel-devonly.json")
with open(dev_rel, "w", encoding="utf-8") as fh:
    json.dump(
        {"tag_name": "v1.0.0", "assets": [{"name": "DeviceOnly-iOS.ipa", "browser_download_url": f"file://{dev_ipa}"}]},
        fh,
    )
err_dev = run_json(
    ["install-github", "owner/devonly", "--release-json", dev_rel, "--onix-ios-bin", mock_onix_bin, "--json"],
    expect_ok=False,
)
assert "platform_iossimulator" in err_dev["error"].lower() or "simulator" in err_dev["error"].lower()
assert len(open(mock_onix_log, "r", encoding="utf-8").readlines()) == before_count
print("[PASS] Mach-O PLATFORM_IOSSIMULATOR + cryptid==0 validation & FairPlay/device-only refusal verified")

# --- 2e. install <CATALOG_ID> --dry-run ---
inst_nnw = run_json(["install", "netnewswire", "--device", "onix-ipad", "--run", "--dry-run"])
assert inst_nnw["strategy"] == "build-app"
assert "NetNewsWire-iOS" in inst_nnw["command"]
assert "--run" in inst_nnw["command"]

inst_demo = run_json(["install", "swift-hello-ipad", "--dry-run"])
assert inst_demo["strategy"] == "builtin-scaffold-build"
assert "build-app" in inst_demo["command"]

inst_utm = run_json(["install", "utm", "--dry-run"])
assert inst_utm["strategy"] == "release-zip-with-build-fallback"
print("[PASS] install <CATALOG_ID> routing verified for source, builtin-template, and release-zip")

# --- 2f. scaffold-demo verification ---
demo_dir = os.path.join(tmp, "DemoApp")
scaf = run_json(["scaffold-demo", demo_dir, "--json"])
assert scaf["name"] == "DemoApp"
assert scaf["bundle_id"] == "dev.onixos.demoapp"

pkg_swift = os.path.join(demo_dir, "Package.swift")
info_plist = os.path.join(demo_dir, "Info.plist")
app_swift = os.path.join(demo_dir, "Sources", "DemoApp.swift")

assert os.path.isfile(pkg_swift), "missing Package.swift"
assert os.path.isfile(info_plist), "missing Info.plist"
assert os.path.isfile(app_swift), "missing Sources/DemoApp.swift"

pkg_txt = open(pkg_swift, "r", encoding="utf-8").read()
assert "swift-tools-version" in pkg_txt
assert '.executableTarget(' in pkg_txt
assert 'name: "DemoApp"' in pkg_txt

with open(info_plist, "rb") as fh:
    pl = plistlib.load(fh)
assert pl["CFBundleIdentifier"] == "dev.onixos.demoapp"
assert pl["CFBundleExecutable"] == "DemoApp"
assert pl["UIDeviceFamily"] == [1, 2]
assert pl["UIApplicationSceneManifest"]["UIApplicationSupportsMultipleScenes"] is True

swift_txt = open(app_swift, "r", encoding="utf-8").read()
assert "import SwiftUI" in swift_txt
assert "@main" in swift_txt
assert "struct DemoAppApp: App" in swift_txt
assert "NavigationSplitView" in swift_txt
print("[PASS] scaffold-demo generated valid Package.swift, Info.plist, and Sources/DemoApp.swift")
PYTEST

        echo "onix-ios-catalog-check passed" > "$out"
      '';
}
