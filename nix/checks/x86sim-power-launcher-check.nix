# SPDX-License-Identifier: Apache-2.0
# Pure-sandbox checks for onix-ios "Better Than macOS" power CLI:
# - Multi-profile isolation (--profile work -> device profile-work, title suffix "[work]")
# - Tiling WM & floating PiP window flags (--borderless, --always-on-top, --fullscreen, --opacity)
# - Invalid --opacity rejection (exit code 2)
# - Instant simulator superpowers: faceid (dry-run + live AF_UNIX mock simhid.sock),
#   location (lat/lon + clear), theme (dark/light), push (APNs JSON payload),
#   screenshot (dry-run + live synthetic SFBR ring -> validated RGBA PNG),
#   handle-screenshot (copies PNG to --output-dir), mcp (x86sim + darwin-ctl),
#   palette (--list-actions 11-action JSON array + --choose faceid-match --dry-run),
#   snapshot & inspect subcommand delegation
# - install-desktop emitting --profile/--borderless/--always-on-top/--opacity into Exec=
{ pkgs, self, system, packages }:

let
  inherit (pkgs) lib;
in
lib.optionalAttrs (system == "x86_64-linux") {
  x86sim-power-launcher-check =
    let
      onixIos = packages.onix-ios;
    in
    pkgs.runCommand "onix-darwin-x86sim-power-launcher-check"
      {
        nativeBuildInputs = [
          pkgs.jq
          pkgs.python3
        ];
      }
      ''
        set -euo pipefail

        BIN="${onixIos}/bin/onix-ios"
        test -x "$BIN"

        tmp="$(mktemp -d)"
        trap 'rm -rf "$tmp"' EXIT

        export HOME="$tmp/home"
        export X86SIM_DATA="$tmp/data"
        export XDG_RUNTIME_DIR="$tmp/run"
        export XDG_DATA_HOME="$tmp/xdg-data"
        export XDG_PICTURES_DIR="$tmp/pictures"
        export WAYLAND_DISPLAY=""
        export DISPLAY=""
        mkdir -p "$HOME" "$X86SIM_DATA" "$XDG_RUNTIME_DIR" "$XDG_DATA_HOME" "$XDG_PICTURES_DIR"

        # 1. --profile + tiling WM / PiP flags + --dry-run / --status JSON
        "$BIN" \
          --profile work \
          --app com.apple.mobilesafari \
          --borderless \
          --always-on-top \
          --opacity 0.92 \
          --dry-run | jq -e '
          .ok == true
          and .action == "dry-run"
          and .profile == "work"
          and .device == "profile-work"
          and .title == "com.apple.mobilesafari [work]"
          and .borderless == true
          and .always_on_top == true
          and .fullscreen == false
          and .opacity == 0.92
        ' >/dev/null

        "$BIN" \
          --profile "Work Dev!" \
          --title "Safari" \
          --fullscreen \
          --status | jq -e '
          .ok == true
          and .action == "status"
          and .profile == "Work Dev!"
          and .device == "profile-work-dev"
          and .title == "Safari [Work Dev!]"
          and .fullscreen == true
          and .borderless == false
          and .always_on_top == false
          and .opacity == null
        ' >/dev/null

        # 2. Invalid --opacity values must exit with code 2
        for bad_op in 0 1.5 -0.2 abc; do
          set +e
          "$BIN" --opacity "$bad_op" --dry-run >/dev/null 2>&1
          rc=$?
          set -e
          if [ "$rc" -ne 2 ]; then
            echo "ERROR: expected exit code 2 for --opacity $bad_op, got $rc" >&2
            exit 1
          fi
        done

        # 3. faceid --dry-run (match/fail/enroll/unenroll) + live mock simhid.sock
        "$BIN" faceid match --dry-run | jq -e '
          .ok == true
          and .action == "faceid"
          and .dry_run == true
          and .mode == "match"
          and .hid_verb == "match"
          and .device == "onix-ipad"
          and .command == "biometric match face"
        ' >/dev/null

        "$BIN" faceid fail --device test-pad --dry-run | jq -e '
          .ok == true
          and .action == "faceid"
          and .dry_run == true
          and .mode == "fail"
          and .hid_verb == "nomatch"
          and .device == "test-pad"
          and .command == "biometric nomatch face"
        ' >/dev/null

        "$BIN" faceid enroll --dry-run | jq -e '.ok == true and .command == "biometric enroll face"' >/dev/null
        "$BIN" faceid unenroll --dry-run | jq -e '.ok == true and .command == "biometric unenroll face"' >/dev/null

        mkdir -p "$X86SIM_DATA/var/device-a64-onix-ipad/data"
        simhid_sock="$X86SIM_DATA/var/device-a64-onix-ipad/data/simhid.sock"
        python3 - "$simhid_sock" "$tmp/simhid.log" <<"PY" &
import os, socket, sys

sock_path, log_path = sys.argv[1], sys.argv[2]
if os.path.exists(sock_path):
    os.unlink(sock_path)
srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
srv.bind(sock_path)
srv.listen(4)
srv.settimeout(10.0)
try:
    conn, _ = srv.accept()
    with conn:
        data = conn.recv(4096).decode("utf-8")
        with open(log_path, "w", encoding="utf-8") as f:
            f.write(data)
finally:
    srv.close()
    if os.path.exists(sock_path):
        os.unlink(sock_path)
PY
        hid_pid=$!
        for _ in $(seq 1 50); do
          [ -S "$simhid_sock" ] && break
          sleep 0.05
        done
        test -S "$simhid_sock"
        "$BIN" faceid match | jq -e '.ok == true and .dry_run == false and .command == "biometric match face"' >/dev/null
        wait "$hid_pid"
        test "$(cat "$tmp/simhid.log")" = "biometric match face"

        # 4. location set (with negative longitude!) & clear --dry-run + invalid coords exit 2
        "$BIN" location 37.7749 -122.4194 --dry-run | jq -e '
          .ok == true
          and .action == "location"
          and .dry_run == true
          and .mode == "set"
          and .device == "onix-ipad"
          and .lat == 37.7749
          and .lon == -122.4194
          and (.command[-3:] == ["location", "set", "37.7749,-122.4194"])
        ' >/dev/null

        "$BIN" location clear --dry-run | jq -e '
          .ok == true
          and .action == "location"
          and .dry_run == true
          and .mode == "clear"
          and .lat == null
          and .lon == null
          and (.command[-2:] == ["location", "clear"])
        ' >/dev/null

        set +e
        "$BIN" location 95.0 0.0 --dry-run >/dev/null 2>&1
        bad_loc_rc=$?
        set -e
        test "$bad_loc_rc" -eq 2

        # 5. theme dark / light --dry-run + invalid theme exit 2
        "$BIN" theme dark --dry-run | jq -e '
          .ok == true
          and .action == "theme"
          and .dry_run == true
          and .theme == "dark"
          and (.command[-3:] == ["ui", "appearance", "dark"])
        ' >/dev/null

        "$BIN" theme light --device work-pad --dry-run | jq -e '
          .ok == true
          and .theme == "light"
          and .device == "work-pad"
          and (.command[-3:] == ["ui", "appearance", "light"])
        ' >/dev/null

        set +e
        "$BIN" theme sepia --dry-run >/dev/null 2>&1
        bad_theme_rc=$?
        set -e
        test "$bad_theme_rc" -eq 2

        # 6. push APNs JSON payload --dry-run
        "$BIN" push com.example.App --title Hi --body Test --dry-run | jq -e '
          .ok == true
          and .action == "push"
          and .dry_run == true
          and .bundle_id == "com.example.App"
          and .payload["Simulator Target Bundle"] == "com.example.App"
          and .payload.aps.alert.title == "Hi"
          and .payload.aps.alert.body == "Test"
          and (.command[-3:] == ["push", "com.example.App", "-"])
        ' >/dev/null

        "$BIN" push com.example.App --title Hi --body Test --badge 5 --dry-run | jq -e '
          .ok == true and .payload.aps.badge == 5
        ' >/dev/null

        # 7. screenshot --dry-run AND live capture from a synthetic SFBR v3 ring -> valid RGBA PNG
        "$BIN" screenshot --clipboard --trim-chrome --dry-run | jq -e '
          .ok == true
          and .action == "screenshot"
          and .dry_run == true
          and .clipboard == true
          and .trim_chrome == true
          and .rotate == 0
        ' >/dev/null

        python3 - "$tmp/synth.ring" <<"PY"
import mmap, os, struct, sys, time

path = sys.argv[1]
w, h = 100, 200
stride = ((w * 4 + 63) // 64) * 64 + 64
slot_bytes = stride * h
total = 4096 + 3 * slot_bytes
fd = os.open(path, os.O_RDWR | os.O_CREAT | os.O_TRUNC, 0o600)
os.ftruncate(fd, total)
mm = mmap.mmap(fd, total, access=mmap.ACCESS_WRITE)
mm[0:4] = b"SFBR"
struct.pack_into("<III", mm, 4, 3, 3, slot_bytes)
base = 4096
row = b"\x10\x80\xF0\xFF" * w
for y in range(h):
    off = base + y * stride
    mm[off : off + w * 4] = row
struct.pack_into("<QQIIII", mm, 64, 7, time.time_ns(), w, h, stride, 0)
struct.pack_into("<I", mm, 40, 0)
struct.pack_into("<Q", mm, 32, 7)
mm.close()
os.close(fd)
PY

        "$BIN" screenshot \
          --ring "$tmp/synth.ring" \
          --crop 10,20,40,80 \
          --rotate 90 \
          --output "$tmp/captured.png" | jq -e '
          .ok == true
          and .action == "screenshot"
          and .dry_run == false
          and .width == 80
          and .height == 40
          and .seq == 7
          and .rotate == 90
        ' >/dev/null

        python3 - "$tmp/captured.png" <<"PY"
import struct, sys, zlib

data = open(sys.argv[1], "rb").read()
assert data[:8] == b"\x89PNG\r\n\x1a\n", "missing PNG signature"
pos = 8
chunks = {}
while pos < len(data):
    length = struct.unpack_from(">I", data, pos)[0]
    ctype = data[pos + 4 : pos + 8]
    cdata = data[pos + 8 : pos + 8 + length]
    crc_stored = struct.unpack_from(">I", data, pos + 8 + length)[0]
    crc_calc = zlib.crc32(ctype + cdata) & 0xFFFFFFFF
    assert crc_stored == crc_calc, f"CRC mismatch on chunk {ctype!r}"
    chunks.setdefault(ctype, []).append(cdata)
    pos += 12 + length
    if ctype == b"IEND":
        break
ihdr = chunks[b"IHDR"][0]
w, h, depth, ctype_png, comp, filt, interlace = struct.unpack(">IIBBBBB", ihdr)
assert (w, h, depth, ctype_png) == (80, 40, 8, 6), (w, h, depth, ctype_png)
raw = zlib.decompress(b"".join(chunks[b"IDAT"]))
assert len(raw) == h * (1 + w * 4), len(raw)
# Verify BGRA (0x10, 0x80, 0xF0, 0xFF) was swizzled to RGBA (0xF0, 0x80, 0x10, 0xFF)
assert raw[1:5] == b"\xF0\x80\x10\xFF", raw[1:5]
PY

        # 8. mcp --dry-run (auto/x86sim & darwin-ctl)
        "$BIN" mcp --dry-run | jq -e '
          .ok == true
          and .action == "mcp"
          and .dry_run == true
          and .transport == "stdio"
          and .resolved_backend == "x86sim"
          and .command[-1] == "mcp"
        ' >/dev/null

        "$BIN" mcp --backend darwin-ctl --dry-run | jq -e '
          .ok == true
          and .action == "mcp"
          and .resolved_backend == "darwin-ctl"
          and .command[-1] == "mcp-serve"
        ' >/dev/null

        # 9. palette --list-actions (JSON array of all 11 actions) & --choose faceid-match --dry-run
        "$BIN" palette --list-actions | jq -e '
          type == "array"
          and length == 11
          and (map(.id) == [
            "theme-dark",
            "theme-light",
            "rotate-toggle",
            "faceid-match",
            "faceid-fail",
            "appswitcher",
            "home",
            "screenshot-clipboard",
            "snapshot-save",
            "open-shared-dir",
            "quit-app"
          ])
        ' >/dev/null

        "$BIN" palette --choose faceid-match --dry-run | jq -e '
          .ok == true
          and .action == "palette"
          and .dry_run == true
          and .chosen == "faceid-match"
          and .simhid_command == "biometric match face"
          and (.command | index("faceid") != null)
        ' >/dev/null

        set +e
        "$BIN" palette --choose nonexistent-action --dry-run >/dev/null 2>&1
        bad_pal_rc=$?
        set -e
        test "$bad_pal_rc" -eq 2

        # 10. handle-screenshot copies PNG to --output-dir
        "$BIN" handle-screenshot --output-dir "$tmp/shots" "$tmp/captured.png" > "$tmp/hs.json"
        jq -e --arg dir "$tmp/shots" '
          .ok == true
          and .action == "handle-screenshot"
          and .dry_run == false
          and .output_dir == $dir
        ' "$tmp/hs.json" >/dev/null
        saved_shot="$(jq -r '.output' "$tmp/hs.json")"
        test -f "$saved_shot"
        cmp -s "$tmp/captured.png" "$saved_shot"

        # 11. install-desktop --profile work --borderless --always-on-top --opacity 0.95
        "$BIN" install-desktop \
          --app com.apple.mobilesafari \
          --name "Safari Work" \
          --profile work \
          --borderless \
          --always-on-top \
          --opacity 0.95 \
          --exec-bin /usr/local/bin/onix-ios \
          --output-dir "$tmp/apps" > "$tmp/desktop.json"

        jq -e '
          .ok == true
          and .action == "install-desktop"
          and .profile == "work"
          and .borderless == true
          and .always_on_top == true
          and .opacity == 0.95
          and (.exec | contains("--profile work"))
          and (.exec | contains("--borderless"))
          and (.exec | contains("--always-on-top"))
          and (.exec | contains("--opacity 0.95"))
        ' "$tmp/desktop.json" >/dev/null

        df="$(jq -r '.desktop_file' "$tmp/desktop.json")"
        test -f "$df"
        grep '^Exec=' "$df" | grep -Fq -- '--profile work'
        grep '^Exec=' "$df" | grep -Fq -- '--borderless'
        grep '^Exec=' "$df" | grep -Fq -- '--always-on-top'
        grep '^Exec=' "$df" | grep -Fq -- '--opacity 0.95'

        # 12. snapshot & inspect subcommand delegation
        mock_snap="$tmp/mock-snap"
        cat >"$mock_snap" <<EOF
#!${pkgs.bash}/bin/bash
printf '%s\n' "\$*"
EOF
        chmod +x "$mock_snap"
        snap_out="$(ONIX_IOS_SNAPSHOT_BIN="$mock_snap" "$BIN" snapshot list --json)"
        printf '%s\n' "$snap_out" | grep -Fq -- "list --data-root $X86SIM_DATA --json"

        mock_mux="$tmp/mock-mux"
        cat >"$mock_mux" <<EOF
#!${pkgs.bash}/bin/bash
printf '%s\n' "\$*"
EOF
        chmod +x "$mock_mux"
        mux_out="$(ONIX_IOS_SCENE_MUX_BIN="$mock_mux" "$BIN" inspect /tmp/Demo.app)"
        test "$mux_out" = "inspect-app /tmp/Demo.app"

        echo "x86sim-power-launcher-check passed" > "$out"
      '';
}
