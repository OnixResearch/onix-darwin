# SPDX-License-Identifier: Apache-2.0
# Pure-sandbox checks for Leap #5:
#   - `onix-iosd` two-way share sheet / export outbox watcher (`scan-outbox`,
#     filtering dotfiles/.part/.tmp/inbound files, no duplicate notifications)
#   - `onix-iosd` window registry & SIGUSR1 click-to-focus (`register-window`,
#     `list-windows` dead PID pruning, `focus-window`, `unregister-window`)
#   - `onix-iosd` media-key RPC (`media play-pause|next|prev|volup|voldown|mute`)
#   - NixOS `services.onixIos.binfmt.enable`, `daemon.outboxWatch`, `hardware.*`,
#     and new `apps.<name>` flags (`hideHostCursor`, `gamepad`, `dynamicResize`)
#   - Home Manager `daemon.outboxWatch`, `hardware.*`, and new `apps.<name>` flags
{ pkgs, self, system, packages }:

let
  inherit (pkgs) lib;
in
lib.optionalAttrs (system == "x86_64-linux") {
  onix-ios-outbox-binfmt-check =
    let
      onixIosd = packages.onix-iosd;

      nixosEval = import (pkgs.path + "/nixos/lib/eval-config.nix") {
        inherit system;
        modules = [
          self.nixosModules.onix-ios
          ({ ... }: {
            system.stateVersion = "25.05";
            boot.loader.grub.enable = false;
            fileSystems."/" = {
              device = "none";
              fsType = "tmpfs";
            };
            services.onixIos = {
              enable = true;
              binfmt.enable = true;
              daemon = {
                enable = true;
                outboxWatch = true;
                device = "onix-ipad";
              };
              hardware = {
                gamepad.enable = true;
                mpris.enable = true;
                pipewireTagging = true;
              };
              apps = {
                safari = {
                  bundleId = "com.apple.mobilesafari";
                  name = "iPad Safari";
                  hideHostCursor = true;
                  gamepad = true;
                  dynamicResize = true;
                };
                sketch = {
                  bundleId = "com.example.Sketch";
                  name = "iPad Sketch";
                  hideHostCursor = false;
                  gamepad = false;
                  dynamicResize = false;
                };
              };
            };
          })
        ];
      };

      nixosNoOutboxEval = import (pkgs.path + "/nixos/lib/eval-config.nix") {
        inherit system;
        modules = [
          self.nixosModules.onix-ios
          ({ ... }: {
            system.stateVersion = "25.05";
            boot.loader.grub.enable = false;
            fileSystems."/" = {
              device = "none";
              fsType = "tmpfs";
            };
            services.onixIos = {
              enable = true;
              daemon = {
                enable = true;
                outboxWatch = false;
              };
            };
          })
        ];
      };

      hmStubModule = { lib, ... }: {
        options = {
          home.packages = lib.mkOption {
            type = lib.types.listOf lib.types.package;
            default = [ ];
          };
          systemd.user.services = lib.mkOption {
            type = lib.types.attrsOf (lib.types.attrsOf lib.types.anything);
            default = { };
          };
          xdg.desktopEntries = lib.mkOption {
            type = lib.types.attrsOf (lib.types.attrsOf lib.types.anything);
            default = { };
          };
          xdg.configFile = lib.mkOption {
            type = lib.types.attrsOf (lib.types.attrsOf lib.types.anything);
            default = { };
          };
        };
      };

      hmEval = lib.evalModules {
        specialArgs = { inherit pkgs; };
        modules = [
          hmStubModule
          self.homeManagerModules.onix-ios
          {
            services.onixIos = {
              enable = true;
              daemon = {
                enable = true;
                outboxWatch = true;
                device = "onix-ipad";
              };
              hardware = {
                gamepad.enable = true;
                mpris.enable = true;
                pipewireTagging = true;
              };
              apps = {
                safari = {
                  bundleId = "com.apple.mobilesafari";
                  name = "iPad Safari";
                  hideHostCursor = true;
                  gamepad = true;
                  dynamicResize = true;
                };
                sketch = {
                  bundleId = "com.example.Sketch";
                  name = "iPad Sketch";
                  hideHostCursor = false;
                  gamepad = false;
                  dynamicResize = false;
                };
              };
            };
          }
        ];
      };

      hmNoOutboxEval = lib.evalModules {
        specialArgs = { inherit pkgs; };
        modules = [
          hmStubModule
          self.homeManagerModules.onix-ios
          {
            services.onixIos = {
              enable = true;
              daemon = {
                enable = true;
                outboxWatch = false;
              };
            };
          }
        ];
      };

      nixosCfg = nixosEval.config;
      nixosFailedAssertions = lib.filter (a: !a.assertion) nixosCfg.assertions;
      nixosBinfmt = nixosCfg.boot.binfmt.registrations.onix-ios-ipa;
      nixosDaemon = nixosCfg.systemd.user.services.onix-iosd;
      nixosNoOutboxCfg = nixosNoOutboxEval.config;

      safariDesktopPkg = lib.findFirst
        (p: (p.name or "") == "onix-ios-safari" || (p.name or "") == "onix-ios-safari.desktop")
        null
        nixosCfg.environment.systemPackages;
      sketchDesktopPkg = lib.findFirst
        (p: (p.name or "") == "onix-ios-sketch" || (p.name or "") == "onix-ios-sketch.desktop")
        null
        nixosCfg.environment.systemPackages;

      hmCfg = hmEval.config;
      hmDaemon = hmCfg.systemd.user.services.onix-iosd;
      hmSafariEntry = hmCfg.xdg.desktopEntries."onix-ios-safari";
      hmSketchEntry = hmCfg.xdg.desktopEntries."onix-ios-sketch";

      evalAssertions = [
        {
          ok = nixosFailedAssertions == [ ];
          msg = "NixOS module assertions failed: ${builtins.toJSON (map (a: a.message) nixosFailedAssertions)}";
        }
        {
          ok = nixosBinfmt.recognitionType == "extension"
            && nixosBinfmt.magicOrExtension == "ipa";
          msg = "Expected boot.binfmt.registrations.onix-ios-ipa extension == 'ipa'";
        }
        {
          ok = !(nixosNoOutboxCfg.boot.binfmt.registrations ? onix-ios-ipa);
          msg = "Expected boot.binfmt.registrations.onix-ios-ipa to be omitted when binfmt.enable=false";
        }
        {
          ok = lib.hasInfix "--outbox-watch" nixosDaemon.serviceConfig.ExecStart;
          msg = "Expected NixOS onix-iosd ExecStart to include --outbox-watch: ${nixosDaemon.serviceConfig.ExecStart}";
        }
        {
          ok = lib.hasInfix "--no-outbox-watch" nixosNoOutboxCfg.systemd.user.services.onix-iosd.serviceConfig.ExecStart;
          msg = "Expected NixOS onix-iosd ExecStart to include --no-outbox-watch when daemon.outboxWatch=false";
        }
        {
          ok = nixosCfg.systemd.user.services ? onix-ios-mpris;
          msg = "Expected NixOS systemd.user.services.onix-ios-mpris when hardware.mpris.enable=true";
        }
        {
          ok = !(nixosNoOutboxCfg.systemd.user.services ? onix-ios-mpris);
          msg = "Expected NixOS systemd.user.services.onix-ios-mpris omitted when hardware.mpris.enable=false";
        }
        {
          ok = safariDesktopPkg != null && sketchDesktopPkg != null;
          msg = "Expected onix-ios-safari and onix-ios-sketch desktop packages in NixOS systemPackages";
        }
        {
          ok = lib.hasInfix "--outbox-watch" hmDaemon.Service.ExecStart;
          msg = "Expected Home Manager onix-iosd ExecStart to include --outbox-watch: ${hmDaemon.Service.ExecStart}";
        }
        {
          ok = lib.hasInfix "--no-outbox-watch" hmNoOutboxEval.config.systemd.user.services.onix-iosd.Service.ExecStart;
          msg = "Expected Home Manager onix-iosd ExecStart to include --no-outbox-watch when daemon.outboxWatch=false";
        }
        {
          ok = hmCfg.systemd.user.services ? onix-ios-mpris;
          msg = "Expected Home Manager systemd.user.services.onix-ios-mpris when hardware.mpris.enable=true";
        }
        {
          ok = lib.hasInfix "--hide-host-cursor" hmSafariEntry.exec
            && lib.hasInfix "--gamepad" hmSafariEntry.exec
            && lib.hasInfix "--dynamic-resize" hmSafariEntry.exec;
          msg = "Unexpected Home Manager safari Exec: ${hmSafariEntry.exec}";
        }
        {
          ok = lib.hasInfix "--show-host-cursor" hmSketchEntry.exec
            && lib.hasInfix "--no-gamepad" hmSketchEntry.exec
            && !(lib.hasInfix "--dynamic-resize" hmSketchEntry.exec);
          msg = "Unexpected Home Manager sketch Exec: ${hmSketchEntry.exec}";
        }
      ];

      failedEvalAssertions = lib.filter (a: !a.ok) evalAssertions;
    in
    assert lib.assertMsg (failedEvalAssertions == [ ]) (lib.concatMapStringsSep "\n" (a: a.msg) failedEvalAssertions);
    pkgs.runCommand "onix-darwin-onix-ios-outbox-binfmt-check"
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

        # 1. Verify NixOS binfmt interpreter script and generated .desktop entries
        test -x "${nixosBinfmt.interpreter}"
        grep -Fq 'onix-ios run-ipa "$@"' "${nixosBinfmt.interpreter}"

        safari_desktop="${safariDesktopPkg}/share/applications/onix-ios-safari.desktop"
        test -f "$safari_desktop"
        grep -Fq -- '--hide-host-cursor' "$safari_desktop"
        grep -Fq -- '--gamepad' "$safari_desktop"
        grep -Fq -- '--dynamic-resize' "$safari_desktop"

        sketch_desktop="${sketchDesktopPkg}/share/applications/onix-ios-sketch.desktop"
        test -f "$sketch_desktop"
        grep -Fq -- '--show-host-cursor' "$sketch_desktop"
        grep -Fq -- '--no-gamepad' "$sketch_desktop"
        if grep -Fq -- '--dynamic-resize' "$sketch_desktop"; then
          echo "Unexpected --dynamic-resize in sketch desktop file" >&2
          exit 1
        fi

        # 2. Pure-sandbox runtime verification of onix-iosd Leap #5 RPCs
        DAEMON_BIN="${onixIosd}/bin/onix-iosd"
        test -x "$DAEMON_BIN"

        tmp="$(mktemp -d)"
        daemon_pid=""
        simhid_pid=""
        child_pid=""
        cleanup() {
          local rc=$?
          if [ "$rc" -ne 0 ] && [ -d "$tmp" ]; then
            echo "=== daemon.log ===" >&2
            cat "$tmp/daemon.log" >&2 || true
            echo "=== notify.log ===" >&2
            cat "$tmp/notify.log" >&2 || true
            echo "=== simhid.log ===" >&2
            cat "$tmp/simhid.log" >&2 || true
          fi
          for pid in "$daemon_pid" "$simhid_pid" "$child_pid"; do
            if [ -n "$pid" ] && kill -0 "$pid" 2>/dev/null; then
              kill "$pid" 2>/dev/null || true
              wait "$pid" 2>/dev/null || true
            fi
          done
          chmod -R u+w "$tmp" 2>/dev/null || true
          rm -rf "$tmp"
        }
        trap cleanup EXIT

        export HOME="$tmp/home"
        export XDG_RUNTIME_DIR="$tmp/run"
        export XDG_DATA_HOME="$tmp/xdg-data"
        export X86SIM_DATA="$tmp/x86sim-data"
        SOCK="$XDG_RUNTIME_DIR/onix-iosd.sock"
        SHARED_DIR="$tmp/iPad-Files"
        DEV_DIR="$X86SIM_DATA/var/device-a64-onix-ipad"

        mkdir -p "$HOME" "$XDG_RUNTIME_DIR" "$XDG_DATA_HOME" "$SHARED_DIR" \
          "$DEV_DIR/data/Media/Downloads" \
          "$DEV_DIR/data/var/log" \
          "$tmp/mock-bin"

        # Seed a pre-existing file before daemon startup (must NOT trigger notification)
        printf 'old-file\n' > "$SHARED_DIR/preexisting.txt"

        # Mock notify-send logging exact args
        NOTIFY_LOG="$tmp/notify.log"
        touch "$NOTIFY_LOG"
        cat > "$tmp/mock-bin/mock-notify" <<EOF
#!${pkgs.bash}/bin/bash
set -euo pipefail
printf '%s\n' "\$*" >> "$NOTIFY_LOG"
EOF
        chmod +x "$tmp/mock-bin/mock-notify"

        # Mock simhid.sock server capturing every HID command line
        cat > "$tmp/mock-simhid.py" <<'PY'
import os, socket, sys

sock_path, log_path = sys.argv[1], sys.argv[2]
if os.path.exists(sock_path):
    os.unlink(sock_path)
srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
srv.bind(sock_path)
srv.listen(16)
while True:
    conn, _ = srv.accept()
    with conn:
        buf = b""
        while True:
            chunk = conn.recv(4096)
            if not chunk:
                break
            buf += chunk
        if buf:
            with open(log_path, "ab") as fh:
                fh.write(buf)
                fh.flush()
PY
        python3 "$tmp/mock-simhid.py" "$DEV_DIR/data/simhid.sock" "$tmp/simhid.log" &
        simhid_pid=$!
        for _ in $(seq 1 50); do
          [ -S "$DEV_DIR/data/simhid.sock" ] && break
          sleep 0.05
        done
        test -S "$DEV_DIR/data/simhid.sock"

        # Start onix-iosd serve with --outbox-watch (long interval so scan-outbox RPC is deterministic)
        "$DAEMON_BIN" serve \
          --socket "$SOCK" \
          --device onix-ipad \
          --shared-dir "$SHARED_DIR" \
          --outbox-watch \
          --outbox-interval 60 \
          --no-theme-sync \
          --no-clipboard-sync \
          --no-notifications \
          --notify-bin "$tmp/mock-bin/mock-notify" \
          >"$tmp/daemon.log" 2>&1 &
        daemon_pid=$!

        for _ in $(seq 1 50); do
          [ -S "$SOCK" ] && break
          sleep 0.05
        done
        test -S "$SOCK"

        # Verify status exposes outbox_watch feature
        "$DAEMON_BIN" client --socket "$SOCK" status | jq -e '
          .ok == true and .features.outbox_watch == true
        ' >/dev/null

        # 2a. Outbox watcher test:
        # Mark an inbound file from Linux, create dotfiles & .part/.tmp files, plus real export report.pdf
        "$DAEMON_BIN" client --socket "$SOCK" mark-inbound "$SHARED_DIR/inbound-from-linux.txt" | jq -e '
          .ok == true and .marked == true
        ' >/dev/null
        printf 'from-linux\n' > "$SHARED_DIR/inbound-from-linux.txt"
        printf 'hidden\n' > "$SHARED_DIR/.hidden-meta"
        printf 'partial\n' > "$SHARED_DIR/download.part"
        printf 'temp\n' > "$SHARED_DIR/scratch.tmp"
        printf 'PDF-DATA\n' > "$SHARED_DIR/report.pdf"

        "$DAEMON_BIN" client --socket "$SOCK" scan-outbox | jq -e '
          .ok == true
          and .new_count == 1
          and .notified == 1
          and (.new_files | length == 1)
          and .new_files[0].filename == "report.pdf"
          and .new_files[0].notified == true
        ' >/dev/null

        grep -Fq -- '--app-name iPad Files' "$NOTIFY_LOG"
        grep -Fq -- '--action=open=Open File' "$NOTIFY_LOG"
        grep -Fq -- '--action=copy=Copy Path' "$NOTIFY_LOG"
        grep -Fq -- 'Saved from iPad' "$NOTIFY_LOG"
        grep -Fq -- "report.pdf in $SHARED_DIR" "$NOTIFY_LOG"
        test "$(wc -l < "$NOTIFY_LOG")" -eq 1

        # Second scan-outbox MUST NOT duplicate notification
        "$DAEMON_BIN" client --socket "$SOCK" scan-outbox | jq -e '
          .ok == true and .new_count == 0 and .notified == 0 and .total_events == 1
        ' >/dev/null
        test "$(wc -l < "$NOTIFY_LOG")" -eq 1

        # Also verify $DEV_DIR/data/Media/Downloads is monitored
        printf 'PNG-DATA\n' > "$DEV_DIR/data/Media/Downloads/export.png"
        "$DAEMON_BIN" client --socket "$SOCK" scan-outbox | jq -e '
          .ok == true and .new_count == 1 and .new_files[0].filename == "export.png"
        ' >/dev/null
        grep -Fq -- "export.png in $DEV_DIR/data/Media/Downloads" "$NOTIFY_LOG"
        test "$(wc -l < "$NOTIFY_LOG")" -eq 2

        # 2b. Window registry + SIGUSR1 click-to-focus test
        cat > "$tmp/sigusr1-child.py" <<'PY'
import os, signal, sys, time

ready_path, flag_path = sys.argv[1], sys.argv[2]
got = {"hit": False}

def on_usr1(_signum, _frame):
    got["hit"] = True
    with open(flag_path, "w", encoding="utf-8") as fh:
        fh.write("SIGUSR1_RECEIVED\n")
        fh.flush()

signal.signal(signal.SIGUSR1, on_usr1)
with open(ready_path, "w", encoding="utf-8") as fh:
    fh.write(f"{os.getpid()}\n")
    fh.flush()

deadline = time.time() + 15.0
while not got["hit"] and time.time() < deadline:
    time.sleep(0.05)
time.sleep(0.2)
PY

        python3 "$tmp/sigusr1-child.py" "$tmp/child.ready" "$tmp/sigusr1.flag" &
        child_pid=$!
        for _ in $(seq 1 50); do
          [ -f "$tmp/child.ready" ] && break
          sleep 0.05
        done
        test -f "$tmp/child.ready"

        "$DAEMON_BIN" client --socket "$SOCK" register-window \
          --app com.apple.mobilesafari \
          --pid "$child_pid" \
          --device onix-ipad | jq -e --argjson pid "$child_pid" '
          .ok == true
          and .app == "com.apple.mobilesafari"
          and .pid == $pid
          and .device == "onix-ipad"
          and .registered == true
        ' >/dev/null

        "$DAEMON_BIN" client --socket "$SOCK" list-windows | jq -e --argjson pid "$child_pid" '
          .ok == true
          and .count == 1
          and (.windows | any(.app == "com.apple.mobilesafari" and .pid == $pid))
        ' >/dev/null

        "$DAEMON_BIN" client --socket "$SOCK" focus-window com.apple.mobilesafari | jq -e --argjson pid "$child_pid" '
          .ok == true
          and .app == "com.apple.mobilesafari"
          and .pid == $pid
          and .signaled == true
        ' >/dev/null

        for _ in $(seq 1 40); do
          [ -f "$tmp/sigusr1.flag" ] && break
          sleep 0.05
        done
        grep -Fxq "SIGUSR1_RECEIVED" "$tmp/sigusr1.flag"

        # Wait for child to finish, then verify list-windows prunes the dead PID automatically
        wait "$child_pid"
        child_pid=""
        "$DAEMON_BIN" client --socket "$SOCK" list-windows | jq -e '
          .ok == true and .count == 0 and .pruned == 1
        ' >/dev/null

        # Verify unregister-window works cleanly on a live PID (our own subshell)
        "$DAEMON_BIN" client --socket "$SOCK" register-window com.apple.mobilenotes "$$" | jq -e '
          .ok == true and .registered == true
        ' >/dev/null
        "$DAEMON_BIN" client --socket "$SOCK" unregister-window com.apple.mobilenotes | jq -e '
          .ok == true and .unregistered == true
        ' >/dev/null
        "$DAEMON_BIN" client --socket "$SOCK" list-windows | jq -e '
          .ok == true and .count == 0
        ' >/dev/null

        # 2c. Media-key RPC -> exact USB Consumer Page 12 & volume lines on simhid.sock
        "$DAEMON_BIN" client --socket "$SOCK" media play-pause | jq -e '
          .ok == true and .action == "play-pause" and .commands == ["key down 205 12", "key up 205 12"]
        ' >/dev/null
        "$DAEMON_BIN" client --socket "$SOCK" media next | jq -e '
          .ok == true and .action == "next" and .commands == ["key down 181 12", "key up 181 12"]
        ' >/dev/null
        "$DAEMON_BIN" client --socket "$SOCK" media prev | jq -e '
          .ok == true and .action == "prev" and .commands == ["key down 182 12", "key up 182 12"]
        ' >/dev/null
        "$DAEMON_BIN" client --socket "$SOCK" media volup | jq -e '
          .ok == true and .action == "volup" and .commands == ["button volup down", "button volup up"]
        ' >/dev/null
        "$DAEMON_BIN" client --socket "$SOCK" media voldown | jq -e '
          .ok == true and .action == "voldown" and .commands == ["button voldown down", "button voldown up"]
        ' >/dev/null
        "$DAEMON_BIN" client --socket "$SOCK" media mute | jq -e '
          .ok == true and .action == "mute" and .commands == ["key down 226 12", "key up 226 12"]
        ' >/dev/null

        for expected in \
          "key down 205 12" \
          "key up 205 12" \
          "key down 181 12" \
          "key up 181 12" \
          "key down 182 12" \
          "key up 182 12" \
          "button volup down" \
          "button volup up" \
          "button voldown down" \
          "button voldown up" \
          "key down 226 12" \
          "key up 226 12"
        do
          for _ in $(seq 1 30); do
            grep -Fxq "$expected" "$tmp/simhid.log" 2>/dev/null && break
            sleep 0.05
          done
          grep -Fxq "$expected" "$tmp/simhid.log"
        done

        # Raw NDJSON invalid media action rejected cleanly
        python3 - "$SOCK" <<'PY'
import json, socket, sys
with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
    s.connect(sys.argv[1])
    s.sendall(b'{"cmd":"media","action":"eject"}\n')
    s.shutdown(socket.SHUT_WR)
    resp = json.loads(s.recv(4096).decode().strip())
assert resp["ok"] is False, resp
PY

        # Graceful shutdown
        "$DAEMON_BIN" client --socket "$SOCK" shutdown | jq -e '.ok == true and .shutting_down == true' >/dev/null
        wait "$daemon_pid"
        daemon_pid=""

        echo "onix-ios-outbox-binfmt-check passed (outbox watcher, SIGUSR1 window registry, media RPC, NixOS binfmt/hardware/apps, HM daemon/hardware/apps verified)" > "$out"
      '';
}
