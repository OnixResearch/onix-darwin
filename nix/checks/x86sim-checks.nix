# SPDX-License-Identifier: Apache-2.0
# Pure-sandbox checks for x86sim, agent-sim, and onix-x86sim-surface-bridge (x86_64-linux).
{ pkgs, self, system, packages }:

let
  inherit (pkgs) lib;
in
lib.optionalAttrs (system == "x86_64-linux") {
  x86sim-bridge-smoke =
    let
      agentSim = packages.agent-sim;
      bridge = packages.onix-x86sim-surface-bridge;
      client = packages.onix-ios-window;
      x86simDrv = packages.x86sim;
      ossSimhid = packages.x86sim-oss-simhid;
      onixIos = packages.onix-ios;
    in
    pkgs.runCommand "onix-darwin-x86sim-bridge-smoke"
      {
        nativeBuildInputs = [
          pkgs.file
          pkgs.jq
          pkgs.python3
        ];
        # Realize the extracted AppImage AppRun to verify 2 consecutive userns/nonroot
        # invocations succeed from read-only /nix/store paths without permission errors.
        passthru = {
          inherit x86simDrv;
        };
      }
      ''
        set -euo pipefail

        # 1. Verify x86sim derivation evaluates cleanly with expected license & name
        test -n "${builtins.unsafeDiscardStringContext x86simDrv.drvPath}"
        test "${x86simDrv.meta.license.spdxId}" = "GPL-3.0-or-later"

        # 1b. Regression check (live-smoke bug): verify AppRun's userns/nonroot
        #     darling wrapper install succeeds across 2 consecutive invocations from
        #     read-only 0555 /nix/store paths (install -m 0755 vs cp preserving 0555).
        grep -q 'install -m 0755 "\$S/darling-\$mode.sh" "\$U/bin/darling"' "${x86simDrv.passthru.extracted}/AppRun"
        apprun_tmp="$(mktemp -d)"
        for _mode in userns nonroot; do
          rm -rf "$apprun_tmp/data" "$apprun_tmp/cache"
          X86SIM_DATA="$apprun_tmp/data" X86SIM_CACHE="$apprun_tmp/cache" X86SIM_DARLING_MODE="$_mode" \
            "${x86simDrv.passthru.extracted}/AppRun" version | grep -q "x86Sim 0.9.0"
          X86SIM_DATA="$apprun_tmp/data" X86SIM_CACHE="$apprun_tmp/cache" X86SIM_DARLING_MODE="$_mode" \
            "${x86simDrv.passthru.extracted}/AppRun" version | grep -q "x86Sim 0.9.0"
          test -w "$apprun_tmp/data/app/0.9.0/darling-$_mode/bin/darling"
        done

        # 1b2. Verify bundled pure-Linux patched SimFramebuffer syncs automatically and
        #      X86SIM_DISABLE_PATCHED_SIMFB=1 restores the stock binary cleanly.
        _patched_simfb="${x86simDrv.passthru.patchedSimfb}/host/simfb/arm64/SimFramebuffer.framework/SimFramebuffer"
        test -x "$_patched_simfb"
        file "$_patched_simfb" | grep -q "Mach-O 64-bit arm64"
        _synced_simfb="$apprun_tmp/data/app/0.9.0/host/simfb/arm64/SimFramebuffer.framework/SimFramebuffer"
        cmp -s "$_patched_simfb" "$_synced_simfb"
        test -f "$_synced_simfb.stock"
        ! cmp -s "$_patched_simfb" "$_synced_simfb.stock"
        X86SIM_DATA="$apprun_tmp/data" X86SIM_CACHE="$apprun_tmp/cache" X86SIM_DARLING_MODE=nonroot \
          X86SIM_DISABLE_PATCHED_SIMFB=1 "${x86simDrv.passthru.extracted}/AppRun" version | grep -q "x86Sim 0.9.0"
        cmp -s "$_synced_simfb.stock" "$_synced_simfb"
        rm -rf "$apprun_tmp"

        # 1c. Verify open-source GPL-3.0-or-later SimulatorHID.framework fallback (zero Apple binaries)
        test "${ossSimhid.meta.license.spdxId}" = "GPL-3.0-or-later"
        for _plat in iphoneos appletvos watchos xros; do
          _fw="${ossSimhid}/Platforms/$_plat/Library/Frameworks/SimulatorHID.framework"
          test -x "$_fw/SimulatorHID"
          test -f "$_fw/Info.plist"
          file "$_fw/SimulatorHID" | grep -q "Mach-O 64-bit arm64"
        done

        # 1d. Verify onix-ios single-command `nix run` launcher (--help, --dry-run, --status)
        test -x "${onixIos}/bin/onix-ios"
        "${onixIos}/bin/onix-ios" --help | grep -q "Unified cross-architecture iOS launcher"
        ios_tmp="$(mktemp -d)"
        WAYLAND_DISPLAY="" DISPLAY="" X86SIM_DATA="$ios_tmp/data" XDG_RUNTIME_DIR="$ios_tmp/run" \
          "${onixIos}/bin/onix-ios" --dry-run | jq -e '.ok == true and .action == "dry-run" and .mode == "serve" and .has_runtime == false and .hid_source == "oss-fallback-pending"' >/dev/null
        WAYLAND_DISPLAY="wayland-1" DISPLAY="" X86SIM_DATA="$ios_tmp/data" XDG_RUNTIME_DIR="$ios_tmp/run" \
          "${onixIos}/bin/onix-ios" --dry-run --device test-phone --fps 60 | jq -e '.ok == true and .mode == "wayland" and .device == "test-phone" and .fps == 60' >/dev/null
        mkdir -p "$ios_tmp/data/runtimes/ios-27.2-24B8117-arm64/RuntimeRoot" "$ios_tmp/data/var/device-a64-onix-ipad"
        mkdir -p "$ios_tmp/data/applesim/Platforms/iphoneos/Library/Frameworks/SimulatorHID.framework"
        cp "${ossSimhid}/Platforms/iphoneos/Library/Frameworks/SimulatorHID.framework/SimulatorHID" \
           "$ios_tmp/data/applesim/Platforms/iphoneos/Library/Frameworks/SimulatorHID.framework/SimulatorHID"
        X86SIM_DATA="$ios_tmp/data" XDG_RUNTIME_DIR="$ios_tmp/run" \
          "${onixIos}/bin/onix-ios" --status | jq -e '.ok == true and .action == "status" and .device == "onix-ipad" and .model == "iPad Pro 11-inch (M5)" and .has_runtime == true and .has_device == true and .hid_source == "oss-simhid-gpl3"' >/dev/null
        rm -rf "$ios_tmp"

        # 2. Verify agent-sim binary, license firewall (zero GPL patches/x86sim), --help, and all 28 MCP tools
        test -x "${agentSim}/bin/agent-sim"
        test ! -e "${agentSim}/patches"
        test ! -e "${agentSim}/share/agent-sim/patches"
        if find "${agentSim}" -iname '*x86sim*.patch' | grep -q .; then
          echo "ERROR: GPL x86sim patch found in agent-sim output!" >&2
          exit 1
        fi
        "${agentSim}/bin/agent-sim" --help >/dev/null

        python3 - "${agentSim}/bin/agent-sim" <<"PYMCP"
import json, subprocess, sys

bin_path = sys.argv[1]
proc = subprocess.Popen(
    [bin_path, "mcp"],
    stdin=subprocess.PIPE,
    stdout=subprocess.PIPE,
    stderr=subprocess.PIPE,
    text=True,
)
try:
    reqs = [
        {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": {"name": "onix-smoke", "version": "0.1.0"},
        }},
        {"jsonrpc": "2.0", "method": "notifications/initialized"},
        {"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}},
    ]
    payload = "".join(json.dumps(r) + "\n" for r in reqs)
    out, err = proc.communicate(payload, timeout=15)
    assert proc.returncode == 0, f"agent-sim mcp exited {proc.returncode}: {err}"
    responses = [json.loads(line) for line in out.splitlines() if line.strip()]
    by_id = {r["id"]: r for r in responses if "id" in r}
    assert 1 in by_id and "result" in by_id[1], f"bad initialize response: {responses}"
    assert 2 in by_id and "result" in by_id[2], f"bad tools/list response: {responses}"
    tools = by_id[2]["result"]["tools"]
    names = [t["name"] for t in tools]
    assert len(tools) == 28, f"expected 28 MCP tools, got {len(tools)}: {names}"
    print(f"agent-sim mcp verified: {len(tools)} tools")
finally:
    if proc.poll() is None:
        proc.kill()
PYMCP

        # 3. Verify onix-x86sim-surface-bridge end-to-end with real v3 3-slot SFBR ring,
        #    simhid.sock roundtrip, and onix-ios-window --headless-verify 5
        test -x "${bridge}/bin/onix-x86sim-surface-bridge"
        test -x "${client}/bin/onix-ios-window"

        tmp="$(mktemp -d)"
        trap 'rm -rf "$tmp"' EXIT

        python3 - "${bridge}/bin/onix-x86sim-surface-bridge" "${client}/bin/onix-ios-window" "$tmp" <<"PYBRIDGE"
import json, os, socket, struct, subprocess, sys, threading, time

bridge_bin, client_bin, tmp = sys.argv[1], sys.argv[2], sys.argv[3]
ring_path = os.path.join(tmp, "simfb.ring")
win_sock = os.path.join(tmp, "x86sim-win.sock")
hid_sock = os.path.join(tmp, "simhid.sock")
input_log = os.path.join(tmp, "input.ndjson")
summary_path = os.path.join(tmp, "summary.json")

# Mock simhid.sock server capturing line commands sent by the bridge
hid_lines = []
hid_ready = threading.Event()
hid_stop = threading.Event()

def hid_server():
    srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    srv.bind(hid_sock)
    srv.listen(4)
    srv.settimeout(0.2)
    hid_ready.set()
    try:
        while not hid_stop.is_set():
            try:
                conn, _ = srv.accept()
            except socket.timeout:
                continue
            except OSError:
                break
            with conn:
                fp = conn.makefile("r", encoding="utf-8")
                for line in fp:
                    line = line.strip()
                    if line:
                        hid_lines.append(line)
    finally:
        srv.close()

t_hid = threading.Thread(target=hid_server, daemon=True)
t_hid.start()
assert hid_ready.wait(5.0), "mock simhid.sock failed to start"

bridge = subprocess.Popen(
    [
        bridge_bin,
        "--socket", win_sock,
        "--once",
        "--synthetic-sfbr", ring_path,
        "--hid-sock", hid_sock,
        "--input-log", input_log,
        "--width", "160",
        "--height", "120",
        "--fps", "120",
        "--max-frames", "30",
        "--title", "x86Sim Smoke",
    ],
    stdout=subprocess.PIPE,
    stderr=subprocess.PIPE,
    text=True,
)

for _ in range(100):
    if os.path.exists(win_sock):
        break
    time.sleep(0.02)
assert os.path.exists(win_sock), "bridge did not create unix socket"

client_res = subprocess.run(
    [
        client_bin,
        "--socket", win_sock,
        "--headless-verify", "5",
        "--summary-file", summary_path,
    ],
    capture_output=True,
    text=True,
    timeout=15,
)
assert client_res.returncode == 0, f"onix-ios-window failed: {client_res.stderr}"

b_out, b_err = bridge.communicate(timeout=15)
assert bridge.returncode == 0, f"bridge failed ({bridge.returncode}): {b_err}"

hid_stop.set()
t_hid.join(timeout=2.0)

# Verify onix-ios-window summary JSON
summary = json.load(open(summary_path, "r", encoding="utf-8"))
assert summary["ok"] is True, f"bad summary: {summary}"
assert summary["header_bytes"] == 20
assert summary["bgra_frames"] == 5
assert summary["meta_frames"] >= 1
assert summary["last_width"] == 160
assert summary["last_height"] == 120
assert summary["last_title"] == "x86Sim Smoke"

# Verify real v3 3-slot SFBR ring file structure and want_ns stamp
with open(ring_path, "rb") as rf:
    hdr = rf.read(64)
magic = hdr[0:4]
version, slots, slot_bytes = struct.unpack_from("<III", hdr, 4)
seq, latest, want_ns, held = struct.unpack_from("<QIQQ", hdr, 32)
assert magic == b"SFBR", f"bad SFBR magic: {magic!r}"
assert version == 3, f"expected SFBR v3, got {version}"
assert slots == 3, f"expected 3 SFBR slots, got {slots}"
assert slot_bytes >= 160 * 120 * 4
assert seq >= 5, f"expected SFBR seq >= 5, got {seq}"
assert 0 <= latest < 3
assert want_ns > 0, f"reader did not stamp v3 want_ns (got {want_ns})"

# Verify mouse_move -> simhid.sock command & quit logged cleanly
assert any(line.startswith("touch move 0.50000 0.50000") for line in hid_lines), (
    f"expected touch move on simhid.sock, got: {hid_lines}"
)
logged = [json.loads(l) for l in open(input_log, "r", encoding="utf-8") if l.strip()]
logged_types = [e.get("type") for e in logged]
assert "mouse_move" in logged_types and "quit" in logged_types, (
    f"expected mouse_move and quit in input log, got: {logged_types}"
)
print(
    f"x86sim-bridge-smoke verified: bgra_frames={summary['bgra_frames']}, "
    f"sfbr_seq={seq}, want_ns={want_ns}, simhid_lines={hid_lines}"
)
PYBRIDGE

        echo "x86sim-bridge-smoke passed" > "$out"
      '';

  x86sim-source-check =
    let
      srcBundle = packages.x86sim-from-source;
      mtlvk = packages.x86sim-mtlvk;
      arm64jit = packages.x86sim-arm64jit;
      launcher = packages.x86sim-launcher;
      cliDaemons = packages.x86sim-cli-daemons;
      agentSim = packages.agent-sim;
    in
    pkgs.runCommand "onix-darwin-x86sim-source-check"
      {
        nativeBuildInputs = [
          pkgs.file
          pkgs.jq
        ];
      }
      ''
        set -euo pipefail

        # 1. Verify pure-source mtlvk binary (GPL-2+/LGPL-3+) + license notices
        test -x "${mtlvk}/bin/mtlvk"
        file "${mtlvk}/bin/.mtlvk-wrapped" | grep -q "ELF 64-bit.*x86-64"
        test -f "${mtlvk}/share/doc/x86sim-mtlvk/LICENSE"
        test -f "${mtlvk}/share/doc/x86sim-mtlvk/NOTICE"

        # 2. Verify pure-source arm64jit (libarm64jit.so + a64hugecopy)
        test -f "${arm64jit}/lib/libarm64jit.so"
        file "${arm64jit}/lib/libarm64jit.so" | grep -q "ELF 64-bit.*shared object.*x86-64"
        test -x "${arm64jit}/bin/a64hugecopy"
        file "${arm64jit}/bin/a64hugecopy" | grep -q "ELF 64-bit.*x86-64"
        test -f "${arm64jit}/share/doc/x86sim-arm64jit/dynarmic-LICENSE.txt"

        # 3. Verify all 8 pure-source Rust launcher binaries
        for b in x86sim-aot x86sim-mcp x86sim-dev x86sim-ax x86sim-serve x86sim-pool x86sim-devapp x86sim-account; do
          test -x "${launcher}/bin/$b"
          file "${launcher}/bin/$b" | grep -q "ELF 64-bit.*x86-64"
        done
        "${launcher}/bin/x86sim-aot" --help >/dev/null 2>&1 || true

        # 4. Verify pure-source CLI daemons (zero prebuilt Mach-O files)
        for d in x86sim-fmrelay x86sim-hostnet x86sim-mdnsd; do
          test -x "${cliDaemons}/bin/$d"
        done
        if find "${cliDaemons}" -type f -exec file {} + | grep -q "Mach-O"; then
          echo "ERROR: unexpected prebuilt Mach-O binary found in x86sim-cli-daemons" >&2
          exit 1
        fi

        # 5. Verify aggregate x86sim-from-source bundle & provenance JSON
        test -x "${srcBundle}/bin/mtlvk"
        test -f "${srcBundle}/lib/libarm64jit.so"
        test -x "${srcBundle}/bin/x86sim-mcp"
        test -f "${srcBundle}/share/x86sim/source-provenance.json"
        jq -e '
          .schema == "onix-x86sim-source-provenance-v1"
          and .upstream_tag == "v0.9.0"
          and .upstream_rev == "fbcf2e690e50da538c3b9b91f040323312a39983"
          and .zero_apple_binaries == true
          and (.built_from_source | length == 4)
        ' "${srcBundle}/share/x86sim/source-provenance.json" >/dev/null

        # 6. License firewall: Apache-2.0 agent-sim MUST NOT reference GPL x86sim-from-source
        ! grep -rq "${srcBundle}" "${agentSim}"

        echo "x86sim-source-check passed (mtlvk + libarm64jit.so + a64hugecopy + 8 launcher binaries + 3 host daemons built purely from source)" > "$out"
      '';
}
