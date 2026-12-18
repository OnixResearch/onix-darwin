# SPDX-License-Identifier: Apache-2.0
# Pure-sandbox checks for Item #5: Semantic Accessibility-Tree MCP v2 (`onix-ios-mcp`),
# unified `onix-ios` CLI integration (`mcp --backend semantic`, `ax`, `store`, `audio`,
# `camera`, `fold`/`unfold`/`hinge`/`--duo`, `display-out`), and strict License Firewall.
{ pkgs, self, system, packages }:

let
  inherit (pkgs) lib;
  isLinux = pkgs.stdenv.hostPlatform.isLinux;
in
lib.optionalAttrs isLinux {
  onix-ios-mcp-v2-check =
    let
      mcpPkg = packages.onix-ios-mcp;
      onixIos = packages.onix-ios;
      aarch64OnixIos = (import ../packages/onix-ios.nix {
        inherit pkgs;
        system = "aarch64-linux";
        iosWindow = packages.onix-ios-window;
        vphoneBridge = packages.onix-vphone-surface-bridge or null;
        x86sim = null;
        bridge = null;
        webKiosk = null;
        qemuSptm = null;
        snapshotTool = packages.onix-ios-snapshot or null;
        sceneMux = packages.onix-ios-scene-mux or null;
        darwinCtl = packages.onix-darwin-ctl or null;
        catalogTool = packages.onix-ios-catalog or null;
        displayCtl = packages.onix-ios-display-ctl or null;
        iosWindowWl = packages.onix-ios-window-wl or null;
        onixIosMcp = mcpPkg;
        hwBridge = packages.onix-ios-hw-bridge or null;
      }).onix-ios;
    in
    assert lib.assertMsg (mcpPkg.meta.license == lib.licenses.asl20)
      "Expected onix-ios-mcp license to be Apache-2.0";
    assert lib.assertMsg (aarch64OnixIos.meta.license == lib.licenses.asl20)
      "Expected aarch64-linux onix-ios license to be Apache-2.0";
    pkgs.runCommand "onix-darwin-onix-ios-mcp-v2-check"
      {
        nativeBuildInputs = [
          pkgs.jq
          pkgs.python3
          pkgs.shellcheck
        ];
        exportReferencesGraph = [
          "mcp-closure"
          mcpPkg
          "aarch64-onix-ios-closure"
          aarch64OnixIos
        ];
      }
      ''
        set -euo pipefail

        MCP_BIN="${mcpPkg}/bin/onix-ios-mcp"
        IOS_BIN="${onixIos}/bin/onix-ios"
        AARCH64_IOS_BIN="${aarch64OnixIos}/bin/onix-ios"

        test -x "$MCP_BIN"
        test -x "$IOS_BIN"
        test -x "$AARCH64_IOS_BIN"

        # 1. Strict License Firewall: ZERO x86sim or qemu-vphone store refs on onix-ios-mcp
        #    and on aarch64-linux onix-ios!
        if grep -E 'x86sim|qemu-vphone' mcp-closure; then
          echo "ERROR: onix-ios-mcp closure unexpectedly references x86sim or qemu-vphone!" >&2
          exit 1
        fi
        if grep -E 'x86sim|qemu-vphone' aarch64-onix-ios-closure; then
          echo "ERROR: aarch64-linux onix-ios closure unexpectedly references x86sim or qemu-vphone!" >&2
          exit 1
        fi

        # 2. ShellCheck cleanly passes on both native and aarch64 onix-ios scripts
        shellcheck "$IOS_BIN"
        shellcheck "$AARCH64_IOS_BIN"

        # 3. Verify --version and --help on onix-ios-mcp and banner on onix-ios
        "$MCP_BIN" --version | grep -q "onix-ios-mcp 2.0.0"
        "$MCP_BIN" --help | grep -q "Semantic Accessibility-Tree MCP v2"
        "$IOS_BIN" --help | grep -q "Unified cross-architecture iOS launcher"

        tmp="$(mktemp -d)"
        trap 'rm -rf "$tmp"' EXIT

        export HOME="$tmp/home"
        export X86SIM_DATA="$tmp/data"
        export XDG_RUNTIME_DIR="$tmp/run"
        export XDG_DATA_HOME="$tmp/xdg-data"
        export XDG_CACHE_HOME="$tmp/xdg-cache"
        export WAYLAND_DISPLAY="wayland-1"
        export DISPLAY=""
        mkdir -p "$HOME" "$X86SIM_DATA" "$XDG_RUNTIME_DIR" "$XDG_DATA_HOME" "$XDG_CACHE_HOME"

        # 4. Run full end-to-end MCP JSON-RPC 2.0 stdio test suite (NDJSON + Content-Length)
        #    against live mock simhid.sock and stateful mock iPadOS Settings AX tree
        python3 - "$MCP_BIN" "$tmp" <<'PY'
import json
import os
import socket
import subprocess
import sys
import threading
import time

mcp_bin, tmp = sys.argv[1], sys.argv[2]
simhid_sock = os.path.join(tmp, "simhid.sock")
state_file = os.path.join(tmp, "ax_state.txt")
mock_ax = os.path.join(tmp, "mock-ax.py")

with open(state_file, "w", encoding="utf-8") as f:
    f.write("0")

# Mock AX emitter returning realistic iPadOS Settings tree; mutates on call >= 3
with open(mock_ax, "w", encoding="utf-8") as f:
    f.write(f"""#!{sys.executable}
import json, os

state_path = {state_file!r}
try:
    n = int(open(state_path, "r", encoding="utf-8").read().strip())
except Exception:
    n = 0
with open(state_path, "w", encoding="utf-8") as sf:
    sf.write(str(n + 1))

general_val = "Off" if n < 2 else "On"
children = [
    {{
        "role": "AXSearchField",
        "label": "Search",
        "identifier": "settings.search",
        "value": "",
        "frame": {{"x": 20, "y": 54, "w": 300, "h": 36}},
        "enabled": True,
        "focused": False,
    }},
    {{
        "role": "AXCell",
        "label": "Wi-Fi",
        "identifier": "settings.wifi",
        "value": "OnixLab-5G",
        "frame": {{"x": 20, "y": 110, "w": 300, "h": 44}},
        "enabled": True,
        "children": [
            {{
                "role": "AXStaticText",
                "label": "Wi-Fi",
                "frame": {{"x": 36, "y": 120, "w": 100, "h": 24}},
            }}
        ],
    }},
    {{
        "role": "AXCell",
        "label": "Bluetooth",
        "identifier": "settings.bluetooth",
        "value": "On",
        "frame": {{"x": 20, "y": 154, "w": 300, "h": 44}},
        "enabled": True,
    }},
    {{
        "role": "AXSwitch",
        "label": "General",
        "identifier": "settings.general.toggle",
        "value": general_val,
        "frame": {{"x": 260, "y": 210, "w": 52, "h": 32}},
        "enabled": True,
    }},
]
if n >= 2:
    children.append({{
        "role": "AXCell",
        "label": "Wi-Fi Networks",
        "identifier": "settings.wifi.networks",
        "value": "3 available",
        "frame": {{"x": 340, "y": 110, "w": 440, "h": 48}},
        "enabled": True,
    }})

tree = {{
    "role": "AXApplication",
    "label": "Settings",
    "bundle_id": "com.apple.Preferences",
    "frame": {{"x": 0, "y": 0, "w": 834, "h": 1100}},
    "children": children,
}}
print(json.dumps(tree))
""")
os.chmod(mock_ax, 0o755)

# Live AF_UNIX mock simhid.sock server
hid_lines = []
hid_ready = threading.Event()
hid_stop = threading.Event()

def serve_hid():
    if os.path.exists(simhid_sock):
        os.unlink(simhid_sock)
    srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    srv.bind(simhid_sock)
    srv.listen(16)
    srv.settimeout(0.1)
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
                    s = line.strip()
                    if s:
                        hid_lines.append(s)
    finally:
        srv.close()

t_hid = threading.Thread(target=serve_hid, daemon=True)
t_hid.start()
assert hid_ready.wait(5.0), "mock simhid.sock failed to start"

try:
    # A. NDJSON MCP session
    proc = subprocess.Popen(
        [mcp_bin, "serve", "--ax-cmd", mock_ax, "--simhid-sock", simhid_sock, "--device", "onix-ipad"],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )

    cap_plist = os.path.join(tmp, "mcp-capabilities.plist")
    requests = [
        {
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": {"name": "onix-check", "version": "1.0"},
            },
        },
        {"jsonrpc": "2.0", "method": "notifications/initialized"},
        {"jsonrpc": "2.0", "id": 2, "method": "ping", "params": {}},
        {"jsonrpc": "2.0", "id": 3, "method": "tools/list", "params": {}},
        {"jsonrpc": "2.0", "id": 4, "method": "resources/list", "params": {}},
        {"jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": {
            "name": "ios_read_tree",
            "arguments": {"interactive_only": True},
        }},
        {"jsonrpc": "2.0", "id": 6, "method": "tools/call", "params": {
            "name": "ios_find_elements",
            "arguments": {"label": "Wi-Fi", "interactive_only": True},
        }},
        {"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": {
            "name": "ios_click_element",
            "arguments": {"label": "Wi-Fi"},
        }},
        {"jsonrpc": "2.0", "id": 8, "method": "tools/call", "params": {
            "name": "ios_click_element",
            "arguments": {"label": "Bluetooth", "display_id": 2},
        }},
        {"jsonrpc": "2.0", "id": 9, "method": "tools/call", "params": {
            "name": "ios_type_into",
            "arguments": {"label": "Search", "text": "Wi", "submit": True},
        }},
        {"jsonrpc": "2.0", "id": 10, "method": "tools/call", "params": {
            "name": "ios_set_hinge",
            "arguments": {"pose": "unfold"},
        }},
        {"jsonrpc": "2.0", "id": 11, "method": "tools/call", "params": {
            "name": "ios_set_hinge",
            "arguments": {"pose": "angle", "degrees": 110, "duration_ms": 250},
        }},
        {"jsonrpc": "2.0", "id": 12, "method": "tools/call", "params": {
            "name": "ios_wait_for_element",
            "arguments": {"label": "Wi-Fi Networks", "state": "present", "timeout_ms": 2000, "interval_ms": 20},
        }},
        {"jsonrpc": "2.0", "id": 13, "method": "tools/call", "params": {
            "name": "ios_diff_tree",
            "arguments": {"from_snapshot_id": "snap-1"},
        }},
        {"jsonrpc": "2.0", "id": 14, "method": "tools/call", "params": {
            "name": "ios_status",
            "arguments": {},
        }},
        {"jsonrpc": "2.0", "id": 15, "method": "tools/call", "params": {
            "name": "ios_display_out",
            "arguments": {"action": "enable", "size": "2560x1440", "scale": 2, "display_id": 2, "capabilities_path": cap_plist},
        }},
        {"jsonrpc": "2.0", "id": 16, "method": "tools/call", "params": {
            "name": "ios_display_out",
            "arguments": {"action": "status", "display_id": 2, "capabilities_path": cap_plist},
        }},
        {"jsonrpc": "2.0", "id": 17, "method": "resources/read", "params": {
            "uri": "onix-ios://ax/tree",
        }},
        {"jsonrpc": "2.0", "id": 18, "method": "resources/read", "params": {
            "uri": "onix-ios://device/status",
        }},
    ]
    payload = "".join(json.dumps(r) + "\n" for r in requests)
    out, err = proc.communicate(payload, timeout=20)
    assert proc.returncode == 0, f"mcp serve failed ({proc.returncode}): {err}"

    resps = [json.loads(line) for line in out.splitlines() if line.strip()]
    by_id = {r["id"]: r for r in resps if "id" in r}
    assert len(resps) == 18, f"Expected 18 responses (notification ignored), got {len(resps)}"

    # Verify initialize
    init_res = by_id[1]["result"]
    assert init_res["protocolVersion"] == "2024-11-05", init_res
    assert init_res["serverInfo"]["name"] == "onix-ios-mcp", init_res

    # Verify ping
    assert by_id[2]["result"] == {}, by_id[2]

    # Verify all 13 tools (11 core + ios_set_hinge + ios_display_out)
    tools = by_id[3]["result"]["tools"]
    tool_names = {t["name"] for t in tools}
    expected_tools = {
        "ios_read_tree",
        "ios_find_elements",
        "ios_click_element",
        "ios_type_into",
        "ios_wait_for_element",
        "ios_diff_tree",
        "ios_launch_app",
        "ios_screenshot",
        "ios_snapshot",
        "ios_resize_display",
        "ios_status",
        "ios_set_hinge",
        "ios_display_out",
    }
    assert expected_tools.issubset(tool_names), f"Missing tools: {expected_tools - tool_names}"

    # Verify resources/list
    res_uris = {r["uri"] for r in by_id[4]["result"]["resources"]}
    assert res_uris == {"onix-ios://ax/tree", "onix-ios://device/status"}, res_uris

    def tool_json(req_id):
        res = by_id[req_id]["result"]
        assert res["isError"] is False, f"Tool call {req_id} returned error: {res}"
        return json.loads(res["content"][0]["text"])

    # Verify ios_read_tree
    tree_res = tool_json(5)
    assert tree_res["ok"] is True
    assert tree_res["snapshot_id"] == "snap-1"
    assert tree_res["interactive_only"] is True
    assert tree_res["returned_elements"] == 4, tree_res
    assert tree_res["total_elements"] == 6, tree_res
    assert all(el["interactive"] is True for el in tree_res["elements"])

    # Verify ios_find_elements(label="Wi-Fi")
    find_res = tool_json(6)
    assert find_res["count"] == 1, find_res
    wifi = find_res["matches"][0]
    assert wifi["label"] == "Wi-Fi"
    assert wifi["frame"]["cx"] == 170.0 and wifi["frame"]["cy"] == 132.0, wifi

    # Verify ios_click_element(label="Wi-Fi") -> exact center (170, 132)
    click_res = tool_json(7)
    assert click_res["coordinates"] == {"cx": 170.0, "cy": 132.0}, click_res
    assert click_res["commands_sent"] == ["pointer click 170 132"], click_res

    # Verify display_id=2 -> @2 pointer click 170 176
    click2_res = tool_json(8)
    assert click2_res["display_id"] == 2
    assert click2_res["commands_sent"] == ["@2 pointer click 170 176"], click2_res

    # Verify ios_type_into
    type_res = tool_json(9)
    assert type_res["characters_sent"] == 2
    assert type_res["submit"] is True

    # Verify ios_set_hinge
    hinge1 = tool_json(10)
    assert hinge1["commands_sent"] == ["unfold"], hinge1
    hinge2 = tool_json(11)
    assert hinge2["commands_sent"] == ["hinge 110 250"], hinge2

    # Verify mock simhid.sock actually received exact lines!
    time.sleep(0.05)
    assert "pointer click 170 132" in hid_lines, f"Missing Wi-Fi click in {hid_lines}"
    assert "@2 pointer click 170 176" in hid_lines, f"Missing @2 Bluetooth click in {hid_lines}"
    assert "pointer click 170 72" in hid_lines, f"Missing Search focus click in {hid_lines}"
    assert "key down 40" in hid_lines, f"Missing Return key event in {hid_lines}"
    assert "unfold" in hid_lines, f"Missing unfold command in {hid_lines}"
    assert "hinge 110 250" in hid_lines, f"Missing hinge 110 250 in {hid_lines}"

    # Verify ios_wait_for_element found Wi-Fi Networks after state transition
    wait_res = tool_json(12)
    assert wait_res["ok"] is True and wait_res["matched"] is True, wait_res
    assert wait_res["attempts"] >= 2, wait_res

    # Verify ios_diff_tree caught added Wi-Fi Networks + General value Off -> On
    diff_res = tool_json(13)
    assert diff_res["ok"] is True and diff_res["has_changes"] is True, diff_res
    assert any(e["label"] == "Wi-Fi Networks" for e in diff_res["added"]), diff_res
    assert any(c["label"] == "General" and c["before"] == "Off" and c["after"] == "On" for c in diff_res["changed_values"]), diff_res

    # Verify ios_status
    st_res = tool_json(14)
    assert st_res["ax_backend"]["available"] is True
    assert st_res["simhid"]["reachable"] is True
    assert st_res["frontmost_app"] == "Settings"

    # Verify ios_display_out enable & status
    dout_en = tool_json(15)
    assert dout_en["ok"] is True and dout_en["width"] == 2560 and dout_en["height"] == 1440
    dout_st = tool_json(16)
    assert dout_st["enabled"] is True and dout_st["display_config"]["screenID"] == 2

    # Verify resources/read onix-ios://ax/tree and onix-ios://device/status
    ax_res_data = json.loads(by_id[17]["result"]["contents"][0]["text"])
    assert ax_res_data["ok"] is True and len(ax_res_data["elements"]) >= 6, ax_res_data
    dev_res_data = json.loads(by_id[18]["result"]["contents"][0]["text"])
    assert dev_res_data["simhid"]["reachable"] is True

    # B. Content-Length framed LSP-style stdio auto-detection check!
    proc_cl = subprocess.Popen(
        [mcp_bin, "serve", "--ax-cmd", mock_ax, "--simhid-sock", simhid_sock],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )
    def frame(obj):
        raw = json.dumps(obj).encode("utf-8")
        return f"Content-Length: {len(raw)}\r\n\r\n".encode("ascii") + raw

    cl_in = frame({"jsonrpc": "2.0", "id": 101, "method": "initialize", "params": {}}) + frame(
        {"jsonrpc": "2.0", "id": 102, "method": "ping", "params": {}}
    )
    cl_out, cl_err = proc_cl.communicate(cl_in, timeout=15)
    assert proc_cl.returncode == 0, f"Content-Length session failed: {cl_err}"
    assert cl_out.startswith(b"Content-Length:"), f"Expected Content-Length framed output, got: {cl_out[:80]!r}"

    # Parse framed responses
    pos = 0
    cl_msgs = []
    while pos < len(cl_out):
        hdr_end = cl_out.index(b"\r\n\r\n", pos)
        hdr = cl_out[pos:hdr_end].decode("ascii")
        clen = int(hdr.split(":", 1)[1].strip())
        body_start = hdr_end + 4
        body_end = body_start + clen
        cl_msgs.append(json.loads(cl_out[body_start:body_end].decode("utf-8")))
        pos = body_end
    assert [m["id"] for m in cl_msgs] == [101, 102], cl_msgs
    assert cl_msgs[0]["result"]["protocolVersion"] == "2024-11-05"
    assert cl_msgs[1]["result"] == {}

    print("MCP v2 stdio NDJSON + Content-Length checks passed!")
finally:
    hid_stop.set()
    t_hid.join(timeout=2.0)
PY

        # 5. Test standalone CLI subcommands of onix-ios-mcp
        "$MCP_BIN" tree --ax-cmd "$tmp/mock-ax.py" --interactive-only | jq -e '.ok == true and .interactive_only == true and (.elements | length) >= 4' >/dev/null
        "$MCP_BIN" find --ax-cmd "$tmp/mock-ax.py" --label "Wi-Fi" | jq -e '.ok == true and .count >= 1' >/dev/null
        "$MCP_BIN" click --ax-cmd "$tmp/mock-ax.py" --label "Wi-Fi" --dry-run | jq -e '.ok == true and .dry_run == true and .commands_sent == ["pointer click 170 132"]' >/dev/null

        # 6. Test unified `onix-ios` wiring: mcp --backend semantic, aarch64 auto->semantic,
        #    ax, store, audio, camera, fold/unfold/hinge, --duo, display-out
        "$IOS_BIN" mcp --backend semantic --dry-run | jq -e '
          .ok == true
          and .action == "mcp"
          and .dry_run == true
          and .backend == "semantic"
          and .resolved_backend == "semantic"
          and .transport == "stdio"
          and .command[-1] == "serve"
        ' >/dev/null

        "$AARCH64_IOS_BIN" mcp --dry-run | jq -e '
          .ok == true
          and .action == "mcp"
          and .backend == "auto"
          and .resolved_backend == "semantic"
          and .command[-1] == "serve"
        ' >/dev/null

        "$IOS_BIN" ax --help | grep -q "Semantic Accessibility-Tree MCP v2"

        mkdir -p "$tmp/mock-dispatch"
        cat >"$tmp/mock-dispatch/mock-catalog" <<EOF
#!${pkgs.bash}/bin/bash
printf '{"tool":"catalog","args":"%s"}\n' "\$*"
EOF
        cat >"$tmp/mock-dispatch/mock-hw" <<EOF
#!${pkgs.bash}/bin/bash
printf '{"tool":"hw-bridge","args":"%s"}\n' "\$*"
EOF
        chmod +x "$tmp/mock-dispatch/mock-catalog" "$tmp/mock-dispatch/mock-hw"

        ONIX_IOS_CATALOG_BIN="$tmp/mock-dispatch/mock-catalog" \
          "$IOS_BIN" store --headless-dump | jq -e '.tool == "catalog" and .args == "store --headless-dump"' >/dev/null

        ONIX_IOS_HW_BRIDGE_BIN="$tmp/mock-dispatch/mock-hw" \
          "$IOS_BIN" audio --backend loopback | jq -e '.tool == "hw-bridge" and .args == "audio-bridge --backend loopback"' >/dev/null

        ONIX_IOS_HW_BRIDGE_BIN="$tmp/mock-dispatch/mock-hw" \
          "$IOS_BIN" camera --device test-pattern | jq -e '.tool == "hw-bridge" and .args == "camera-bridge --device test-pattern"' >/dev/null

        # 7. Test iPhone Duo fold/unfold/hinge and --duo --wayland-native
        "$IOS_BIN" fold --dry-run | jq -e '.ok == true and .action == "fold" and .command == "fold" and .degrees == 0' >/dev/null
        "$IOS_BIN" unfold --dry-run | jq -e '.ok == true and .action == "unfold" and .command == "unfold" and .degrees == 180' >/dev/null
        "$IOS_BIN" hinge 110 250 --dry-run | jq -e '.ok == true and .action == "hinge" and .command == "hinge 110 250" and .degrees == 110 and .duration_ms == 250' >/dev/null
        "$IOS_BIN" --duo --wayland-native --dry-run | jq -e '
          .ok == true
          and .device == "onix-duo"
          and .model == "iPhone Duo"
          and .wayland_native == true
          and .duo_auto_fold == true
        ' >/dev/null

        # 8. Test `onix-ios display-out` enable --dry-run, live enable -> status -> open --dry-run -> disable
        "$IOS_BIN" display-out enable --size 2560x1440 --scale 2 --mode external --display-id 2 --dry-run | jq -e '
          .ok == true
          and .action == "display-out"
          and .subcommand == "enable"
          and .dry_run == true
          and .display_id == 2
          and .width == 2560
          and .height == 1440
          and .simhid_prefix == "@2 "
        ' >/dev/null

        "$IOS_BIN" display-out enable --device test-ipad --size 2560x1440 --scale 2 --mode external --display-id 2 | jq -e '
          .ok == true and .dry_run == false and .display_config.screenID == 2 and .display_config.displayClass == "TVOut"
        ' >/dev/null

        "$IOS_BIN" display-out status --device test-ipad --display-id 2 | jq -e '
          .ok == true and .enabled == true and .display_config.width == 2560 and .display_config.height == 1440
        ' >/dev/null

        "$IOS_BIN" display-out open --device test-ipad --display-id 2 --wayland-native --dry-run | jq -e '
          .ok == true
          and .subcommand == "open"
          and .display_id == 2
          and .wayland_native == true
          and .window_client == "onix-ios-window-wl"
          and (.ring_path | endswith("-2.ring"))
        ' >/dev/null

        "$IOS_BIN" display-out disable --device test-ipad --display-id 2 | jq -e '
          .ok == true and .subcommand == "disable" and .removed == true
        ' >/dev/null

        "$IOS_BIN" display-out status --device test-ipad --display-id 2 | jq -e '
          .ok == true and .enabled == false
        ' >/dev/null

        echo "onix-ios-mcp-v2-check passed (${system})" > "$out"
      '';
}
