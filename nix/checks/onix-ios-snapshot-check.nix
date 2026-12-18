# SPDX-License-Identifier: Apache-2.0
# Pure-sandbox checks for onix-ios-snapshot:
#   - Apache-2.0 closure firewall (zero x86sim/qemu-vphone store refs)
#   - App-scoped binary-plist (bplist00) MCMMetadataIdentifier resolution, save, diff, atomic restore
#   - Manifest integrity tamper detection before touching live target
#   - Device-scoped save/restore + CoW device clone (stripping sockets/.lock/.pid/simhid.sock/tmp/x86sim-*)
#   - Both canonical ($DATA_ROOT/var/device-a64-*) and flat ($DATA_ROOT/device-a64-*) layouts
#   - list/filter/newest-first ordering, delete, --force semantics, and pure-Python copy fallback
{ pkgs, self, system, packages }:

let
  inherit (pkgs) lib;
in
lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
  onix-ios-snapshot-check =
    let
      snapshotPkg =
        packages.onix-ios-snapshot
          or (import ../packages/onix-ios-snapshot.nix { inherit pkgs system; }).onix-ios-snapshot;
    in
    pkgs.runCommand "onix-darwin-onix-ios-snapshot-check"
      {
        nativeBuildInputs = [
          pkgs.jq
          pkgs.python3
        ];
        exportReferencesGraph = [
          "snapshot-refs"
          snapshotPkg
        ];
      }
      ''
        set -euo pipefail

        # 1. Apache-2.0 closure firewall & binary sanity
        test "${snapshotPkg.meta.license.spdxId}" = "Apache-2.0"
        test -x "${snapshotPkg}/bin/onix-ios-snapshot"

        python3 - "${snapshotPkg}" snapshot-refs <<"PYFW"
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

        python3 - "${snapshotPkg}/bin/onix-ios-snapshot" "$tmp" "${snapshotPkg}/bin/.onix-ios-snapshot-wrapped" <<"PYTEST"
import json
import os
import plistlib
import socket
import subprocess
import sys
import time

snap_bin, tmp, raw_script = sys.argv[1:4]


def run_cli(args, *, expect_ok=True, env_override=None):
    env = os.environ.copy()
    if env_override:
        env.update(env_override)
    proc = subprocess.run(
        [snap_bin, *args],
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


def bind_unix_socket(sock_path):
    s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    prev = os.getcwd()
    try:
        os.chdir(os.path.dirname(sock_path))
        s.bind(os.path.basename(sock_path))
    finally:
        os.chdir(prev)
    return s


# ---------------------------------------------------------------------------
# Test A: Realistic flat mock device layout: <data_root>/device-a64-onix-ipad/data/
# ---------------------------------------------------------------------------
data_root = os.path.join(tmp, "x86sim-flat")
dev_dir = os.path.join(data_root, "device-a64-onix-ipad")
data_dir = os.path.join(dev_dir, "data")
app_uuid = "11111111-2222-3333-4444-555555555555"
app_container = os.path.join(data_dir, "Containers", "Data", "Application", app_uuid)
docs_dir = os.path.join(app_container, "Documents")
prefs_dir = os.path.join(app_container, "Library", "Preferences")
dev_tmp_dir = os.path.join(dev_dir, "tmp")
data_tmp_dir = os.path.join(data_dir, "tmp")

for d in (docs_dir, prefs_dir, dev_tmp_dir, data_tmp_dir, os.path.join(data_dir, "Library")):
    os.makedirs(d, exist_ok=True)

# Write binary bplist00 MCM metadata plist
mcm_plist = os.path.join(app_container, ".com.apple.mobile_container_manager.metadata.plist")
with open(mcm_plist, "wb") as fh:
    plistlib.dump(
        {
            "MCMMetadataIdentifier": "com.example.Notes",
            "MCMMetadataUUID": app_uuid,
            "MCMMetadataContentClass": 2,
        },
        fh,
        fmt=plistlib.FMT_BINARY,
    )
with open(mcm_plist, "rb") as fh:
    assert fh.read(8) == b"bplist00", "expected binary bplist00 fixture"

note_path = os.path.join(docs_dir, "note.txt")
prefs_path = os.path.join(prefs_dir, "prefs.plist")
symlink_path = os.path.join(docs_dir, "latest.txt")
dev_state_path = os.path.join(data_dir, "Library", "device-state.txt")

with open(note_path, "wb") as fh:
    fh.write(b"Initial note v1\n")
with open(prefs_path, "wb") as fh:
    plistlib.dump({"theme": "dark", "fontSize": 14}, fh, fmt=plistlib.FMT_BINARY)
os.symlink("note.txt", symlink_path)
with open(dev_state_path, "wb") as fh:
    fh.write(b"device-state-v1\n")

# Create volatile runtime files & live AF_UNIX sockets that MUST be skipped cleanly!
app_sock_path = os.path.join(app_container, "runtime.sock")
simhid_sock_path = os.path.join(data_dir, "simhid.sock")
app_sock = bind_unix_socket(app_sock_path)
simhid_sock = bind_unix_socket(simhid_sock_path)

with open(os.path.join(dev_dir, "boot.lock"), "w", encoding="utf-8") as fh:
    fh.write("locked\n")
with open(os.path.join(dev_dir, "sim.pid"), "w", encoding="utf-8") as fh:
    fh.write("12345\n")
with open(os.path.join(dev_tmp_dir, "x86sim-openurl.log"), "w", encoding="utf-8") as fh:
    fh.write("openurl: ready\n")
with open(os.path.join(data_tmp_dir, "x86sim-session.tmp"), "w", encoding="utf-8") as fh:
    fh.write("ephemeral\n")

try:
    # 1. App-scoped save snap1 (global --data-root BEFORE subcommand, as onix-ios delegates!)
    r_save1 = run_json(
        [
            "--data-root",
            data_root,
            "save",
            "snap1",
            "--app",
            "com.example.Notes",
            "--note",
            "baseline notes",
            "--json",
        ]
    )
    assert r_save1["action"] == "save"
    assert r_save1["schema"] == "onix-ios-snapshot-v1"
    assert r_save1["scope"] == "app"
    assert r_save1["device"] == "onix-ipad"
    assert r_save1["app"] == "com.example.Notes"
    assert r_save1["note"] == "baseline notes"
    assert "runtime.sock" in r_save1["skipped_volatile"]

    meta1_path = os.path.join(data_root, "snapshots", "snap1", "meta.json")
    assert os.path.isfile(meta1_path)
    meta1 = json.load(open(meta1_path, "r", encoding="utf-8"))
    assert meta1["schema"] == "onix-ios-snapshot-v1"
    assert "Documents/note.txt" in meta1["files_sha256"]
    assert "Library/Preferences/prefs.plist" in meta1["files_sha256"]
    assert "Documents/latest.txt" in meta1["files_sha256"]
    assert "runtime.sock" not in meta1["files_sha256"]
    assert not os.path.lexists(
        os.path.join(data_root, "snapshots", "snap1", "payload", "runtime.sock")
    )

    # Duplicate save without --force must fail cleanly
    r_dup = run_json(
        ["save", "snap1", "--data-root", data_root, "--app", "com.example.Notes", "--json"],
        expect_ok=False,
    )
    assert "already exists" in r_dup["error"]

    # 2. Mutate Documents/note.txt + add Documents/extra.txt -> save snap2
    time.sleep(0.01)
    with open(note_path, "wb") as fh:
        fh.write(b"Mutated note v2 with extra lines\n")
    extra_path = os.path.join(docs_dir, "extra.txt")
    with open(extra_path, "wb") as fh:
        fh.write(b"brand new file\n")

    r_save2 = run_json(
        [
            "save",
            "snap2",
            "--data-root",
            data_root,
            "--app",
            "com.example.Notes",
            "--note",
            "after edits",
            "--json",
        ]
    )
    assert r_save2["file_count"] == r_save1["file_count"] + 1

    # 3. diff snap1 snap2 -> exact added & modified!
    r_diff = run_json(["diff", "snap1", "snap2", "--data-root", data_root, "--json"])
    assert r_diff["action"] == "diff"
    assert r_diff["from"] == "snap1"
    assert r_diff["to"] == "snap2"
    assert r_diff["added"] == ["Documents/extra.txt"], f"unexpected added: {r_diff}"
    assert r_diff["removed"] == [], f"unexpected removed: {r_diff}"
    assert r_diff["modified"] == ["Documents/note.txt"], f"unexpected modified: {r_diff}"
    assert r_diff["unchanged_count"] == 3, f"expected 3 unchanged (mcm, prefs, symlink): {r_diff}"

    # 4. Tamper with snap2 payload -> restore MUST fail integrity check & NOT touch live app!
    snap2_note = os.path.join(data_root, "snapshots", "snap2", "payload", "Documents", "note.txt")
    with open(snap2_note, "ab") as fh:
        fh.write(b"CORRUPTED")
    r_corrupt = run_json(
        ["restore", "snap2", "--data-root", data_root, "--app", "com.example.Notes", "--json"],
        expect_ok=False,
    )
    assert "integrity" in r_corrupt["error"].lower()
    assert open(note_path, "rb").read() == b"Mutated note v2 with extra lines\n"

    # Overwrite snap2 cleanly using --force
    r_force = run_json(
        [
            "save",
            "snap2",
            "--force",
            "--data-root",
            data_root,
            "--app",
            "com.example.Notes",
            "--json",
        ]
    )
    assert r_force["ok"] is True

    # 5. restore snap1 --app com.example.Notes -> byte-for-byte rollback & extra.txt removed!
    app_sock.close()
    r_rest = run_json(
        [
            "restore",
            "snap1",
            "--data-root",
            data_root,
            "--app",
            "com.example.Notes",
            "--json",
        ]
    )
    assert r_rest["action"] == "restore"
    assert r_rest["name"] == "snap1"
    assert r_rest["scope"] == "app"
    assert r_rest["target"] == app_container
    assert r_rest["files_restored"] == r_save1["file_count"]
    assert open(note_path, "rb").read() == b"Initial note v1\n"
    assert not os.path.exists(extra_path), "extra.txt must be removed on rollback to snap1"
    assert os.path.islink(symlink_path) and os.readlink(symlink_path) == "note.txt"

    # 6. Direct --app-container snapshot
    r_direct = run_json(
        [
            "save",
            "snap-direct",
            "--data-root",
            data_root,
            "--app-container",
            app_container,
            "--json",
        ]
    )
    assert r_direct["scope"] == "app"
    assert r_direct["app"] == "com.example.Notes"

    # 7. Device-scoped save dev1 + mutate + restore dev1
    time.sleep(0.01)
    r_dev1 = run_json(
        [
            "save",
            "dev1",
            "--data-root",
            data_root,
            "--device",
            "onix-ipad",
            "--note",
            "full device state",
            "--json",
        ]
    )
    assert r_dev1["scope"] == "device"
    assert r_dev1["app"] is None
    assert "simhid.sock" in r_dev1["skipped_volatile"]
    assert "tmp/x86sim-session.tmp" in r_dev1["skipped_volatile"]

    with open(dev_state_path, "wb") as fh:
        fh.write(b"device-state-mutated\n")
    simhid_sock.close()
    r_dev_rest = run_json(["restore", "dev1", "--data-root", data_root, "--json"])
    assert r_dev_rest["scope"] == "device"
    assert open(dev_state_path, "rb").read() == b"device-state-v1\n"

    # Recreate live sockets to verify clone strips them cleanly too
    simhid_sock = bind_unix_socket(simhid_sock_path)
    app_sock = bind_unix_socket(app_sock_path)

    # 8. Device clone: onix-ipad -> profile-work (verifying stale sockets/locks/pids/tmp stripped)
    r_clone = run_json(
        ["clone", "onix-ipad", "profile-work", "--data-root", data_root, "--json"]
    )
    assert r_clone["action"] == "clone"
    assert r_clone["source_device"] == "onix-ipad"
    assert r_clone["dest_device"] == "profile-work"
    cloned_dir = os.path.join(data_root, "device-a64-profile-work")
    assert r_clone["dest_path"] == cloned_dir
    assert os.path.isdir(cloned_dir)
    # Cloned data intact
    assert (
        open(
            os.path.join(
                cloned_dir,
                "data",
                "Containers",
                "Data",
                "Application",
                app_uuid,
                "Documents",
                "note.txt",
            ),
            "rb",
        ).read()
        == b"Initial note v1\n"
    )
    # Volatile runtime files MUST be stripped from clone
    assert not os.path.lexists(os.path.join(cloned_dir, "boot.lock"))
    assert not os.path.lexists(os.path.join(cloned_dir, "sim.pid"))
    assert not os.path.lexists(os.path.join(cloned_dir, "data", "simhid.sock"))
    assert not os.path.lexists(os.path.join(cloned_dir, "tmp", "x86sim-openurl.log"))
    assert not os.path.lexists(os.path.join(cloned_dir, "data", "tmp", "x86sim-session.tmp"))
    assert not os.path.lexists(
        os.path.join(
            cloned_dir,
            "data",
            "Containers",
            "Data",
            "Application",
            app_uuid,
            "runtime.sock",
        )
    )
    assert "boot.lock" in r_clone["stripped_volatile"]
    assert "sim.pid" in r_clone["stripped_volatile"]
    assert "data/simhid.sock" in r_clone["stripped_volatile"]
    assert "tmp/x86sim-openurl.log" in r_clone["stripped_volatile"]

    # Duplicate clone without --force fails, with --force succeeds
    run_json(
        ["clone", "onix-ipad", "profile-work", "--data-root", data_root, "--json"],
        expect_ok=False,
    )
    r_clone_force = run_json(
        ["clone", "onix-ipad", "profile-work", "--force", "--data-root", data_root, "--json"]
    )
    assert r_clone_force["ok"] is True

    # 9. list --json (newest-first + filtering) & delete
    r_list = run_json(["list", "--data-root", data_root, "--json"])
    assert r_list["action"] == "list"
    names = [s["name"] for s in r_list["snapshots"]]
    assert set(names) == {"snap1", "snap2", "snap-direct", "dev1"}
    # dev1 was saved last -> must appear first (newest-first)
    assert names[0] == "dev1", f"expected newest-first ordering, got {names}"

    r_list_app = run_json(
        ["list", "--data-root", data_root, "--app", "com.example.Notes", "--json"]
    )
    assert set(s["name"] for s in r_list_app["snapshots"]) == {"snap1", "snap2", "snap-direct"}

    r_del = run_json(["delete", "snap-direct", "--data-root", data_root, "--json"])
    assert r_del["action"] == "delete"
    assert r_del["name"] == "snap-direct"
    assert not os.path.exists(os.path.join(data_root, "snapshots", "snap-direct"))

    r_list_after = run_json(["list", "--data-root", data_root, "--json"])
    assert "snap-direct" not in [s["name"] for s in r_list_after["snapshots"]]

    # Human-readable list / diff output sanity (no crashes)
    h_list = run_cli(["list", "--data-root", data_root])
    assert "dev1" in h_list.stdout and "snap1" in h_list.stdout
    h_diff = run_cli(["diff", "snap1", "snap2", "--data-root", data_root])
    assert "+ Documents/extra.txt" in h_diff.stdout
finally:
    app_sock.close()
    simhid_sock.close()

# ---------------------------------------------------------------------------
# Test B: Canonical x86sim layout ($X86SIM_DATA/var/device-a64-<dev>) + X86SIM_DATA env
# ---------------------------------------------------------------------------
var_root = os.path.join(tmp, "x86sim-var")
var_dev = os.path.join(var_root, "var", "device-a64-onix-ipad")
os.makedirs(os.path.join(var_dev, "data", "Documents"), exist_ok=True)
with open(os.path.join(var_dev, "data", "Documents", "hello.txt"), "wb") as fh:
    fh.write(b"canonical var layout\n")

r_var_save = run_json(["save", "var-snap", "--json"], env_override={"X86SIM_DATA": var_root})
assert r_var_save["scope"] == "device"
assert r_var_save["file_count"] == 1

r_var_clone = run_json(
    ["clone", "onix-ipad", "profile-gaming", "--json"],
    env_override={"X86SIM_DATA": var_root},
)
assert r_var_clone["dest_path"] == os.path.join(var_root, "var", "device-a64-profile-gaming")
assert (
    open(
        os.path.join(
            var_root, "var", "device-a64-profile-gaming", "data", "Documents", "hello.txt"
        ),
        "rb",
    ).read()
    == b"canonical var layout\n"
)

# ---------------------------------------------------------------------------
# Test C: Pure-Rust copy fallback when `cp` is not on PATH
# ---------------------------------------------------------------------------
py_fallback = subprocess.run(
    [raw_script, "save", "rust-fallback", "--data-root", var_root, "--json"],
    stdout=subprocess.PIPE,
    stderr=subprocess.PIPE,
    text=True,
    env={"PATH": ""},
    check=False,
)
assert py_fallback.returncode == 0, f"rust fallback failed: {py_fallback.stderr}"
r_py = json.loads(py_fallback.stdout)
assert r_py["ok"] is True and r_py["copy_method"] == "rust" and r_py["file_count"] == 1

print("[PASS] All onix-ios-snapshot functional checks passed!")
PYTEST

        echo "onix-ios-snapshot-check passed" > "$out"
      '';
}
