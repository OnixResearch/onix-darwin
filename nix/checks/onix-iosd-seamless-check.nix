# SPDX-License-Identifier: Apache-2.0
# Pure-sandbox checks for Seamless Wayland UX Pillars #1, #5, #6 inside `onix-iosd`:
#   - Live frontmost app tracker + atomic `.frontmost` file + App-Only Curtain RPCs
#   - Pre-warmed idle throttling (`SIMFB_RING_IDLE_MS=1000`, `idle_throttle_ms`, `warm_ready`)
#   - Invisible Linux File Bridge (`~/Downloads`, `~/Documents`, `~/Pictures`) without clobbering real dirs
#   - Share Sheet outbox -> `xdg-open` routing (`outbox-route` + `--auto-open-outbox` for `.url`/`.webloc`/files)
#   - Full `org.freedesktop.portal.Settings` sync (`color-scheme` + `contrast` + `accent-color` + absent-portal fallback)
#   - Wayland `xdg-activation-v1` token handoff + `SIGUSR1` focus (`register-window`, `focus-window`, `notify`)
{ pkgs, self, system, packages }:

let
  inherit (pkgs) lib;
in
lib.optionalAttrs (system == "x86_64-linux") {
  onix-iosd-seamless-check =
    let
      onixIosd = packages.onix-iosd;
    in
    pkgs.runCommand "onix-darwin-onix-iosd-seamless-check"
      {
        nativeBuildInputs = [
          pkgs.bash
          pkgs.coreutils
          pkgs.gnugrep
          pkgs.jq
          pkgs.python3
        ];
      }
      ''
        set -euo pipefail

        DAEMON_BIN="${onixIosd}/bin/onix-iosd"
        test -x "$DAEMON_BIN"
        "$DAEMON_BIN" serve --help | grep -Fq -- '--ring-idle-ms'
        "$DAEMON_BIN" serve --help | grep -Fq -- '--linux-dirs'
        "$DAEMON_BIN" serve --help | grep -Fq -- '--auto-open-outbox'
        "$DAEMON_BIN" client frontmost --help >/dev/null
        "$DAEMON_BIN" client set-frontmost --help >/dev/null
        "$DAEMON_BIN" client outbox-route --help >/dev/null

        tmp="$(mktemp -d)"
        daemon_pid=""
        child_pid=""
        cleanup() {
          local rc=$?
          if [ "$rc" -ne 0 ] && [ -d "$tmp" ]; then
            echo "=== daemon.log ===" >&2
            cat "$tmp/daemon.log" >&2 || true
            echo "=== x86sim.log ===" >&2
            cat "$tmp/x86sim.log" >&2 || true
            echo "=== xdg-open.log ===" >&2
            cat "$tmp/xdg-open.log" >&2 || true
            echo "=== notify.log ===" >&2
            cat "$tmp/notify.log" >&2 || true
          fi
          for pid in "$daemon_pid" "$child_pid"; do
            if [ -n "$pid" ] && kill -0 "$pid" 2>/dev/null; then
              kill "$pid" 2>/dev/null || true
              wait "$pid" 2>/dev/null || true
            fi
          done
          rm -rf "$tmp"
        }
        trap cleanup EXIT

        export HOME="$tmp/home"
        export XDG_RUNTIME_DIR="$tmp/run"
        export XDG_DATA_HOME="$tmp/xdg-data"
        export X86SIM_DATA="$tmp/x86sim-data"
        unset SIMFB_RING_IDLE_MS
        unset XDG_ACTIVATION_TOKEN

        SHARED_DIR="$tmp/iPad-Files"
        SOCK="$XDG_RUNTIME_DIR/onix-iosd.sock"
        DEV_DIR="$X86SIM_DATA/var/device-a64-onix-ipad"
        FP_MAIN="$DEV_DIR/data/Containers/Shared/AppGroup/MAIN-FP-UUID/File Provider Storage"
        FP_GUARD="$DEV_DIR/data/Containers/Shared/AppGroup/GUARD-FP-UUID/File Provider Storage"

        mkdir -p \
          "$HOME/Downloads" \
          "$HOME/Documents" \
          "$HOME/Pictures" \
          "$XDG_RUNTIME_DIR" \
          "$XDG_DATA_HOME" \
          "$SHARED_DIR" \
          "$DEV_DIR/data/Media/Downloads" \
          "$DEV_DIR/data/var/log" \
          "$FP_MAIN" \
          "$FP_GUARD/Documents" \
          "$tmp/mock-bin"

        # Real directory guard inside File Provider Storage: must NEVER be clobbered by symlink
        printf 'preserve-real-documents\n' > "$FP_GUARD/Documents/real-note.txt"

        X86SIM_LOG="$tmp/x86sim.log"
        XDG_OPEN_LOG="$tmp/xdg-open.log"
        NOTIFY_LOG="$tmp/notify.log"
        touch "$X86SIM_LOG" "$XDG_OPEN_LOG" "$NOTIFY_LOG"

        # Seed mock gdbus portal responses: dark + high-contrast + accent RGB
        printf '(<<uint32 1>>,)\n' > "$tmp/portal-color-scheme"
        printf '(<<uint32 1>>,)\n' > "$tmp/portal-contrast"
        printf '(<<(0.2, 0.5, 0.9)>>,)\n' > "$tmp/portal-accent-color"
        printf '0\n' > "$tmp/portal-fail"

        cat > "$tmp/mock-bin/mock-x86sim" <<EOF
#!${pkgs.bash}/bin/bash
set -euo pipefail
printf 'SIMFB_RING_IDLE_MS=%s %s\n' "\''${SIMFB_RING_IDLE_MS:-unset}" "\$*" >> "$X86SIM_LOG"
EOF
        chmod +x "$tmp/mock-bin/mock-x86sim"

        cat > "$tmp/mock-bin/mock-gdbus" <<EOF
#!${pkgs.bash}/bin/bash
set -euo pipefail
if [ "\$(cat "$tmp/portal-fail")" = "1" ]; then
  echo "Error: org.freedesktop.portal.Desktop not available" >&2
  exit 1
fi
key=""
for arg in "\$@"; do
  key="\$arg"
done
case "\$key" in
  color-scheme) cat "$tmp/portal-color-scheme" ;;
  contrast)     cat "$tmp/portal-contrast" ;;
  accent-color) cat "$tmp/portal-accent-color" ;;
  *) echo "unknown key: \$key" >&2; exit 1 ;;
esac
EOF
        chmod +x "$tmp/mock-bin/mock-gdbus"

        cat > "$tmp/mock-bin/mock-xdg-open" <<EOF
#!${pkgs.bash}/bin/bash
set -euo pipefail
printf '%s\n' "\$*" >> "$XDG_OPEN_LOG"
EOF
        chmod +x "$tmp/mock-bin/mock-xdg-open"

        cat > "$tmp/mock-bin/mock-notify" <<EOF
#!${pkgs.bash}/bin/bash
set -euo pipefail
printf '%s\n' "\$*" >> "$NOTIFY_LOG"
if [ -f "$tmp/notify-reply" ]; then
  cat "$tmp/notify-reply"
fi
EOF
        chmod +x "$tmp/mock-bin/mock-notify"

        # Start live onix-iosd daemon
        "$DAEMON_BIN" serve \
          --socket "$SOCK" \
          --device onix-ipad \
          --shared-dir "$SHARED_DIR" \
          --auto-open-outbox \
          --no-clipboard-sync \
          --theme-interval 60 \
          --outbox-interval 60 \
          --notify-interval 60 \
          --frontmost-interval 60 \
          --x86sim-bin "$tmp/mock-bin/mock-x86sim" \
          --gdbus-bin "$tmp/mock-bin/mock-gdbus" \
          --xdg-open-bin "$tmp/mock-bin/mock-xdg-open" \
          --notify-bin "$tmp/mock-bin/mock-notify" \
          >"$tmp/daemon.log" 2>&1 &
        daemon_pid=$!

        for _ in $(seq 1 50); do
          [ -S "$SOCK" ] && break
          sleep 0.05
        done
        test -S "$SOCK"

        EXPECTED_FM_FILE="$XDG_RUNTIME_DIR/onix-ios-onix-ipad.frontmost"

        # 1. status reports idle_throttle_ms == 1000, frontmost_file, warm_ready, linux_dirs
        "$DAEMON_BIN" client --socket "$SOCK" status | jq -e \
          --arg fm "$EXPECTED_FM_FILE" '
          .ok == true
          and .idle_throttle_ms == 1000
          and (.warm_ready | type == "boolean")
          and .frontmost_file == $fm
          and .linux_dirs == ["Downloads", "Documents", "Pictures"]
          and .auto_open_outbox == true
        ' >/dev/null
        test -f "$EXPECTED_FM_FILE"

        # 2. Frontmost App Tracker & Curtain State
        "$DAEMON_BIN" client --socket "$SOCK" set-frontmost com.apple.Preferences | jq -e \
          --arg fm "$EXPECTED_FM_FILE" '
          .ok == true
          and .device == "onix-ipad"
          and .bundle_id == "com.apple.Preferences"
          and .is_springboard == false
          and .curtain_active == false
          and .frontmost_file == $fm
          and (.updated_at | type == "number")
        ' >/dev/null
        test "$(cat "$EXPECTED_FM_FILE")" = "com.apple.Preferences"

        "$DAEMON_BIN" client --socket "$SOCK" frontmost | jq -e \
          --arg fm "$EXPECTED_FM_FILE" '
          .ok == true
          and .device == "onix-ipad"
          and .bundle_id == "com.apple.Preferences"
          and .is_springboard == false
          and .curtain_active == false
          and .frontmost_file == $fm
        ' >/dev/null

        "$DAEMON_BIN" client --socket "$SOCK" set-frontmost com.apple.springboard | jq -e '
          .ok == true
          and .bundle_id == "com.apple.springboard"
          and .is_springboard == true
          and .curtain_active == true
        ' >/dev/null
        test "$(cat "$EXPECTED_FM_FILE")" = "com.apple.springboard"

        "$DAEMON_BIN" client --socket "$SOCK" frontmost | jq -e '
          .ok == true
          and .bundle_id == "com.apple.springboard"
          and .is_springboard == true
          and .curtain_active == true
        ' >/dev/null

        # 3. Invisible Linux File Bridge (~/Downloads, ~/Documents, ~/Pictures) + real dir guard
        "$DAEMON_BIN" client --socket "$SOCK" sync-shared-dir | jq -e '
          .ok == true
          and .linux_dirs == ["Downloads", "Documents", "Pictures"]
          and (.linux_dir_links | any(.name == "Downloads" and .status == "created"))
          and (.linux_dir_links | any(.name == "Documents" and .status == "created"))
          and (.linux_dir_links | any(.name == "Pictures" and .status == "created"))
          and (.linux_dir_links | any(.name == "Documents" and .status == "skipped_existing_non_symlink"))
        ' >/dev/null

        test -L "$FP_MAIN/Downloads" && test "$(readlink "$FP_MAIN/Downloads")" = "$HOME/Downloads"
        test -L "$FP_MAIN/Documents" && test "$(readlink "$FP_MAIN/Documents")" = "$HOME/Documents"
        test -L "$FP_MAIN/Pictures"  && test "$(readlink "$FP_MAIN/Pictures")"  = "$HOME/Pictures"
        test -L "$FP_MAIN/Linux-Files" && test "$(readlink "$FP_MAIN/Linux-Files")" = "$SHARED_DIR"
        test ! -L "$FP_GUARD/Documents"
        grep -Fxq "preserve-real-documents" "$FP_GUARD/Documents/real-note.txt"

        # 4. Enhanced Portal Settings Sync: color-scheme + contrast + accent-color + fallback
        "$DAEMON_BIN" client --socket "$SOCK" sync-theme | jq -e '
          .ok == true
          and .theme == "dark"
          and .contrast == "high"
          and .accent_rgb == [0.2, 0.5, 0.9]
          and .changed == true
          and .applied == true
          and .portal_available == true
        ' >/dev/null

        # Verify SIMFB_RING_IDLE_MS=1000 was injected into x86sim subprocess env
        grep -Fxq "SIMFB_RING_IDLE_MS=1000 x86sim --phone onix-ipad ui appearance dark" "$X86SIM_LOG"
        grep -Fxq "SIMFB_RING_IDLE_MS=1000 x86sim --phone onix-ipad ui increase_contrast enabled" "$X86SIM_LOG"

        # Repeat with unchanged portal -> changed == false
        "$DAEMON_BIN" client --socket "$SOCK" sync-theme | jq -e '
          .ok == true
          and .theme == "dark"
          and .contrast == "high"
          and .accent_rgb == [0.2, 0.5, 0.9]
          and .changed == false
        ' >/dev/null

        # Switch to light + normal contrast + new accent
        printf '(<<uint32 2>>,)\n' > "$tmp/portal-color-scheme"
        printf '(<<uint32 0>>,)\n' > "$tmp/portal-contrast"
        printf '(<<(0.8, 0.25, 0.1)>>,)\n' > "$tmp/portal-accent-color"
        "$DAEMON_BIN" client --socket "$SOCK" sync-theme | jq -e '
          .ok == true
          and .theme == "light"
          and .contrast == "normal"
          and .accent_rgb == [0.8, 0.25, 0.1]
          and .changed == true
        ' >/dev/null

        # Portal-absent fallback returns ok == true cleanly without crashing
        printf '1\n' > "$tmp/portal-fail"
        "$DAEMON_BIN" client --socket "$SOCK" sync-theme | jq -e '
          .ok == true
          and .theme == "light"
          and .contrast == "normal"
          and .portal_available == false
          and .fallback == true
          and .changed == false
        ' >/dev/null
        printf '0\n' > "$tmp/portal-fail"

        # 5. Wayland xdg-activation-v1 window focus + token file + SIGUSR1 + notification click
        cat > "$tmp/sigusr1-wl-child.py" <<'PY'
import os, signal, sys, time

ready_path, count_path, token_file, seen_tok_path = sys.argv[1:5]
count = 0

def on_usr1(_signum, _frame):
    global count
    count += 1
    with open(count_path, "w", encoding="utf-8") as fh:
        fh.write(f"{count}\n")
        fh.flush()
    if os.path.isfile(token_file):
        tok = open(token_file, "r", encoding="utf-8").read().strip()
        with open(seen_tok_path, "w", encoding="utf-8") as fh:
            fh.write(f"{tok}\n")
            fh.flush()

signal.signal(signal.SIGUSR1, on_usr1)
with open(ready_path, "w", encoding="utf-8") as fh:
    fh.write(f"{os.getpid()}\n")
    fh.flush()

deadline = time.time() + 20.0
while count < 2 and time.time() < deadline:
    time.sleep(0.05)
time.sleep(0.2)
PY

        TOKEN_FILE="$XDG_RUNTIME_DIR/onix-ios-com.apple.Preferences.activation-token"
        python3 "$tmp/sigusr1-wl-child.py" "$tmp/wl.ready" "$tmp/wl.count" "$TOKEN_FILE" "$tmp/wl.seen-token" &
        child_pid=$!
        for _ in $(seq 1 50); do
          [ -f "$tmp/wl.ready" ] && break
          sleep 0.05
        done
        test -f "$tmp/wl.ready"

        "$DAEMON_BIN" client --socket "$SOCK" register-window \
          --app com.apple.Preferences \
          --app-id dev.onixos.ios.com.apple.Preferences \
          --pid "$child_pid" \
          --device onix-ipad \
          --frontmost-file "$EXPECTED_FM_FILE" | jq -e \
          --argjson pid "$child_pid" \
          --arg tf "$TOKEN_FILE" \
          --arg fm "$EXPECTED_FM_FILE" '
          .ok == true
          and .app == "com.apple.Preferences"
          and .app_id == "dev.onixos.ios.com.apple.Preferences"
          and .pid == $pid
          and .activation_token_file == $tf
          and .frontmost_file == $fm
          and .registered == true
        ' >/dev/null

        "$DAEMON_BIN" client --socket "$SOCK" focus-window \
          --app com.apple.Preferences \
          --activation-token "wl-act-token-12345" | jq -e \
          --arg tf "$TOKEN_FILE" '
          .ok == true
          and .app == "com.apple.Preferences"
          and .app_id == "dev.onixos.ios.com.apple.Preferences"
          and .signaled == true
          and .activation_method == "xdg-activation"
          and .activation_token == "wl-act-token-12345"
          and .activation_token_file == $tf
          and .token_written == true
        ' >/dev/null

        for _ in $(seq 1 40); do
          [ -f "$tmp/wl.seen-token" ] && grep -Fxq "wl-act-token-12345" "$tmp/wl.seen-token" && break
          sleep 0.05
        done
        test "$(cat "$TOKEN_FILE")" = "wl-act-token-12345"
        grep -Fxq "wl-act-token-12345" "$tmp/wl.seen-token"

        # Notification click returning "focus" triggers xdg-activation token handoff + 2nd SIGUSR1
        printf 'focus\nwl-notify-token-99999\n' > "$tmp/notify-reply"
        "$DAEMON_BIN" client --socket "$SOCK" notify \
          --app com.apple.Preferences \
          --title "Settings Alert" \
          --body "Click to focus" | jq -e \
          --arg tf "$TOKEN_FILE" '
          .ok == true
          and .app_id == "dev.onixos.ios.com.apple.Preferences"
          and .focus_action == true
          and .activation.ok == true
          and .activation.activation_method == "xdg-activation"
          and .activation.activation_token == "wl-notify-token-99999"
          and .activation.activation_token_file == $tf
        ' >/dev/null
        rm -f "$tmp/notify-reply"

        for _ in $(seq 1 40); do
          [ -f "$tmp/wl.seen-token" ] && grep -Fxq "wl-notify-token-99999" "$tmp/wl.seen-token" && break
          sleep 0.05
        done
        grep -Fxq "wl-notify-token-99999" "$tmp/wl.seen-token"
        wait "$child_pid"
        child_pid=""

        # 6. Share Sheet outbox -> xdg-open routing (.url, .webloc, and auto-open exported file)
        cat > "$tmp/share.url" <<'EOF'
[InternetShortcut]
URL=https://onixos.dev/seamless-wayland
EOF
        "$DAEMON_BIN" client --socket "$SOCK" outbox-route "$tmp/share.url" | jq -e '
          .ok == true
          and .routed == true
          and .kind == "url"
          and .target == "https://onixos.dev/seamless-wayland"
        ' >/dev/null
        grep -Fxq "https://onixos.dev/seamless-wayland" "$XDG_OPEN_LOG"

        cat > "$tmp/share.webloc" <<'EOF'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict><key>URL</key><string>https://example.org/ipad-share</string></dict></plist>
EOF
        "$DAEMON_BIN" client --socket "$SOCK" outbox-route "$tmp/share.webloc" | jq -e '
          .ok == true
          and .routed == true
          and .kind == "webloc"
          and .target == "https://example.org/ipad-share"
        ' >/dev/null
        grep -Fxq "https://example.org/ipad-share" "$XDG_OPEN_LOG"

        printf 'EXPORTED-PDF\n' > "$SHARED_DIR/handout.pdf"
        "$DAEMON_BIN" client --socket "$SOCK" scan-outbox | jq -e \
          --arg p "$SHARED_DIR/handout.pdf" '
          .ok == true
          and .new_count == 1
          and .routed == 1
          and .new_files[0].routed == true
          and .new_files[0].route_target == $p
        ' >/dev/null
        grep -Fxq "$SHARED_DIR/handout.pdf" "$XDG_OPEN_LOG"

        # Graceful shutdown
        "$DAEMON_BIN" client --socket "$SOCK" shutdown | jq -e '.ok == true and .shutting_down == true' >/dev/null
        wait "$daemon_pid"
        daemon_pid=""
        test ! -e "$SOCK"

        echo "onix-iosd-seamless-check passed (frontmost curtain, SIMFB_RING_IDLE_MS=1000, Linux user dirs bridge, portal dark+contrast+accent+fallback, xdg-activation+SIGUSR1, outbox xdg-open routing verified)" > "$out"
      '';
}
