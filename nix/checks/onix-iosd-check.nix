# SPDX-License-Identifier: Apache-2.0
# Pure-sandbox checks for `onix-iosd` desktop session daemon and updated
# `nixosModules.onix-ios` / `homeManagerModules.onix-ios` daemon & app options.
{ pkgs, self, system, packages }:

let
  inherit (pkgs) lib;
in
lib.optionalAttrs (system == "x86_64-linux") {
  onix-iosd-check =
    let
      onixIosd = packages.onix-iosd;

      nixosDaemonEval = import (pkgs.path + "/nixos/lib/eval-config.nix") {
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
                autoStart = true;
                device = "onix-ipad";
                model = "iPad Pro 11-inch (M5)";
                preset = "lean";
                sharedDir = "/tmp/ipad-files";
                themeSync = true;
                clipboardSync = true;
                notifications = true;
                poolSize = 1;
              };
              apps.notes = {
                bundleId = "com.apple.mobilenotes";
                name = "iPad Notes";
                inputMode = "pointer";
                autoOrientation = true;
              };
            };
          })
        ];
      };

      nixosDaemonDefaultAutoStartEval = import (pkgs.path + "/nixos/lib/eval-config.nix") {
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
              daemon.enable = true;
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
        };
      };

      hmDaemonEval = lib.evalModules {
        specialArgs = { inherit pkgs; };
        modules = [
          hmStubModule
          self.homeManagerModules.onix-ios
          {
            services.onixIos = {
              enable = true;
              daemon = {
                enable = true;
                autoStart = true;
                device = "onix-ipad";
                model = "iPad Pro 11-inch (M5)";
                preset = "lean";
                sharedDir = "/tmp/ipad-files";
                themeSync = true;
                clipboardSync = true;
                notifications = true;
                poolSize = 1;
              };
              apps.notes = {
                bundleId = "com.apple.mobilenotes";
                name = "iPad Notes";
                inputMode = "pointer";
                autoOrientation = true;
              };
            };
          }
        ];
      };

      hmDaemonDefaultAutoStartEval = lib.evalModules {
        specialArgs = { inherit pkgs; };
        modules = [
          hmStubModule
          self.homeManagerModules.onix-ios
          {
            services.onixIos = {
              enable = true;
              daemon.enable = true;
            };
          }
        ];
      };

      nixosCfg = nixosDaemonEval.config;
      nixosDaemon = nixosCfg.systemd.user.services.onix-iosd;
      nixosFailedAssertions = lib.filter (a: !a.assertion) nixosCfg.assertions;
      notesDesktopPkg = lib.findFirst
        (p: (p.name or "") == "onix-ios-notes" || (p.name or "") == "onix-ios-notes.desktop")
        null
        nixosCfg.environment.systemPackages;

      hmCfg = hmDaemonEval.config;
      hmDaemon = hmCfg.systemd.user.services.onix-iosd;
      hmNotesEntry = hmCfg.xdg.desktopEntries."onix-ios-notes";

      evalAssertions = [
        {
          ok = nixosFailedAssertions == [ ];
          msg = "NixOS daemon module assertions failed: ${builtins.toJSON (map (a: a.message) nixosFailedAssertions)}";
        }
        {
          ok = onixIosd.meta.license.spdxId == "GPL-3.0-or-later";
          msg = "Expected onix-iosd license to be GPL-3.0-or-later";
        }
        {
          ok = nixosDaemon.serviceConfig.LimitNOFILE == 65536;
          msg = "Expected NixOS systemd.user.services.onix-iosd LimitNOFILE == 65536";
        }
        {
          ok = builtins.elem "graphical-session.target" nixosDaemon.wantedBy;
          msg = "Expected NixOS onix-iosd wantedBy graphical-session.target when autoStart=true";
        }
        {
          ok = nixosDaemonDefaultAutoStartEval.config.systemd.user.services.onix-iosd.wantedBy == [ ];
          msg = "Expected NixOS onix-iosd wantedBy == [] when autoStart=false (default)";
        }
        {
          ok = lib.hasInfix "onix-iosd serve" nixosDaemon.serviceConfig.ExecStart
            && lib.hasInfix "--device onix-ipad" nixosDaemon.serviceConfig.ExecStart
            && lib.hasInfix "--preset lean" nixosDaemon.serviceConfig.ExecStart
            && lib.hasInfix "--pool-size 1" nixosDaemon.serviceConfig.ExecStart
            && lib.hasInfix "--shared-dir /tmp/ipad-files" nixosDaemon.serviceConfig.ExecStart
            && lib.hasInfix "--theme-sync" nixosDaemon.serviceConfig.ExecStart
            && lib.hasInfix "--clipboard-sync" nixosDaemon.serviceConfig.ExecStart
            && lib.hasInfix "--notifications" nixosDaemon.serviceConfig.ExecStart;
          msg = "Unexpected NixOS onix-iosd ExecStart: ${nixosDaemon.serviceConfig.ExecStart}";
        }
        {
          ok = builtins.any (p: (p.pname or p.name or "") == "onix-iosd") nixosCfg.environment.systemPackages;
          msg = "Expected onix-iosd in NixOS environment.systemPackages when daemon.enable=true";
        }
        {
          ok = notesDesktopPkg != null;
          msg = "Expected generated onix-ios-notes desktop package in NixOS systemPackages";
        }
        {
          ok = hmDaemon.Service.LimitNOFILE == 65536
            && builtins.elem "graphical-session.target" hmDaemon.Install.WantedBy
            && lib.hasInfix "onix-iosd serve" hmDaemon.Service.ExecStart
            && lib.hasInfix "--device onix-ipad" hmDaemon.Service.ExecStart
            && lib.hasInfix "--pool-size 1" hmDaemon.Service.ExecStart
            && lib.hasInfix "--shared-dir /tmp/ipad-files" hmDaemon.Service.ExecStart;
          msg = "Unexpected Home Manager systemd.user.services.onix-iosd";
        }
        {
          ok = !(hmDaemonDefaultAutoStartEval.config.systemd.user.services.onix-iosd ? Install);
          msg = "Expected Home Manager onix-iosd to omit Install when autoStart=false (default)";
        }
        {
          ok = builtins.any (p: (p.pname or p.name or "") == "onix-iosd") hmCfg.home.packages;
          msg = "Expected onix-iosd in Home Manager home.packages when daemon.enable=true";
        }
        {
          ok = hmNotesEntry.settings.StartupWMClass == "com.apple.mobilenotes"
            && lib.hasInfix "--input-mode pointer" hmNotesEntry.exec
            && lib.hasInfix "--auto-orientation" hmNotesEntry.exec;
          msg = "Unexpected Home Manager onix-ios-notes Exec: ${hmNotesEntry.exec}";
        }
      ];

      failedEvalAssertions = lib.filter (a: !a.ok) evalAssertions;
    in
    assert lib.assertMsg (failedEvalAssertions == [ ]) (lib.concatMapStringsSep "\n" (a: a.msg) failedEvalAssertions);
    pkgs.runCommand "onix-darwin-onix-iosd-check"
      {
        nativeBuildInputs = [
          pkgs.bash
          pkgs.coreutils
          pkgs.jq
          pkgs.python3
        ];
      }
      ''
        set -euo pipefail

        DAEMON_BIN="${onixIosd}/bin/onix-iosd"
        test -x "$DAEMON_BIN"
        "$DAEMON_BIN" --help >/dev/null
        "$DAEMON_BIN" serve --help >/dev/null
        "$DAEMON_BIN" client --help >/dev/null

        # Verify NixOS generated desktop entry carries inputMode & autoOrientation flags
        notes_desktop="${notesDesktopPkg}/share/applications/onix-ios-notes.desktop"
        test -f "$notes_desktop"
        grep -Fxq 'StartupWMClass=com.apple.mobilenotes' "$notes_desktop"
        grep -Eq '^Exec=.*--input-mode pointer' "$notes_desktop"
        grep -Eq '^Exec=.*--auto-orientation' "$notes_desktop"

        tmp="$(mktemp -d)"
        daemon_pid=""
        cleanup() {
          local rc=$?
          if [ "$rc" -ne 0 ] && [ -d "$tmp" ]; then
            echo "=== daemon.log ===" >&2
            cat "$tmp/daemon.log" >&2 || true
            echo "=== x86sim.log ===" >&2
            cat "$tmp/x86sim.log" >&2 || true
            echo "=== notify.log ===" >&2
            cat "$tmp/notify.log" >&2 || true
          fi
          if [ -n "$daemon_pid" ] && kill -0 "$daemon_pid" 2>/dev/null; then
            kill "$daemon_pid" 2>/dev/null || true
            wait "$daemon_pid" 2>/dev/null || true
          fi
          rm -rf "$tmp"
        }
        trap cleanup EXIT

        export HOME="$tmp/home"
        export XDG_RUNTIME_DIR="$tmp/run"
        export XDG_DATA_HOME="$tmp/xdg-data"
        export X86SIM_DATA="$tmp/x86sim-data"
        export WAYLAND_DISPLAY="wayland-sandbox-test"
        SHARED_DIR="$tmp/iPad-Files"
        SOCK="$XDG_RUNTIME_DIR/onix-iosd.sock"
        DEV_DIR="$X86SIM_DATA/var/device-a64-onix-ipad"

        mkdir -p "$HOME" "$XDG_RUNTIME_DIR" "$XDG_DATA_HOME/icons/hicolor/256x256/apps" \
          "$DEV_DIR/data/Media/Downloads" \
          "$DEV_DIR/data/Containers/Shared/AppGroup/TEST-FP-UUID/File Provider Storage" \
          "$DEV_DIR/data/Containers/Shared/AppGroup/REAL-DIR-UUID/File Provider Storage/Linux-Files" \
          "$DEV_DIR/data/Library/Preferences" \
          "$DEV_DIR/data/var/log" \
          "$tmp/mock-bin"

        # Seed sentinel files in base device & non-symlink real dir guard
        printf 'sentinel-pref\n' > "$DEV_DIR/data/Library/Preferences/sentinel.plist"
        printf 'do-not-overwrite\n' > "$DEV_DIR/data/Containers/Shared/AppGroup/REAL-DIR-UUID/File Provider Storage/Linux-Files/keep.txt"

        # Seed extracted app icon for com.apple.Preferences
        ICON_PATH="$XDG_DATA_HOME/icons/hicolor/256x256/apps/onix-ios-com.apple.Preferences.png"
        python3 -c 'import sys; open(sys.argv[1], "wb").write(b"\x89PNG\r\n\x1a\nMOCKICON")' "$ICON_PATH"

        # Seed mock portal value (1 = dark)
        printf '(<<uint32 1>>,)\n' > "$tmp/portal-value"

        X86SIM_LOG="$tmp/x86sim.log"
        NOTIFY_LOG="$tmp/notify.log"
        touch "$X86SIM_LOG" "$NOTIFY_LOG"

        cat > "$tmp/mock-bin/mock-x86sim" <<EOF
#!${pkgs.bash}/bin/bash
set -euo pipefail
printf '%s\n' "\$*" >> "$X86SIM_LOG"
case "\$*" in
  *" pbpaste")
    cat "$tmp/ios-clip.txt" 2>/dev/null || true
    ;;
  *" pbcopy")
    cat > "$tmp/ios-clip.txt"
    ;;
  *" addmedia "*)
    printf 'addmedia_ok\n' >> "$tmp/addmedia.log"
    ;;
esac
EOF
        chmod +x "$tmp/mock-bin/mock-x86sim"

        cat > "$tmp/mock-bin/mock-notify" <<EOF
#!${pkgs.bash}/bin/bash
set -euo pipefail
printf '%s\n' "\$*" >> "$NOTIFY_LOG"
EOF
        chmod +x "$tmp/mock-bin/mock-notify"

        cat > "$tmp/mock-bin/mock-portal" <<EOF
#!${pkgs.bash}/bin/bash
set -euo pipefail
cat "$tmp/portal-value"
EOF
        chmod +x "$tmp/mock-bin/mock-portal"

        # Mock wl-paste / wl-copy for deterministic clipboard loop verification
        printf 'initial-text' > "$tmp/wl-clip.txt"
        printf 'initial-text' > "$tmp/ios-clip.txt"
        printf 'text/plain;charset=utf-8\n' > "$tmp/wl-types.txt"

        cat > "$tmp/mock-bin/wl-paste" <<EOF
#!${pkgs.bash}/bin/bash
set -euo pipefail
case "\$*" in
  *"--list-types"*)
    cat "$tmp/wl-types.txt"
    ;;
  *"image/png"*)
    cat "$tmp/wl-clip.png"
    ;;
  *)
    cat "$tmp/wl-clip.txt"
    ;;
esac
EOF
        chmod +x "$tmp/mock-bin/wl-paste"

        cat > "$tmp/mock-bin/wl-copy" <<EOF
#!${pkgs.bash}/bin/bash
set -euo pipefail
cat > "$tmp/wl-clip.txt"
EOF
        chmod +x "$tmp/mock-bin/wl-copy"

        # Start onix-iosd serve with mocked tools
        "$DAEMON_BIN" serve \
          --socket "$SOCK" \
          --device onix-ipad \
          --model "iPad Pro 11-inch (M5)" \
          --preset lean \
          --shared-dir "$SHARED_DIR" \
          --pool-size 0 \
          --theme-sync \
          --clipboard-sync \
          --notifications \
          --theme-interval 60 \
          --clipboard-interval 0.2 \
          --notify-interval 0.15 \
          --x86sim-bin "$tmp/mock-bin/mock-x86sim" \
          --notify-bin "$tmp/mock-bin/mock-notify" \
          --portal-cmd "$tmp/mock-bin/mock-portal" \
          --wl-paste-bin "$tmp/mock-bin/wl-paste" \
          --wl-copy-bin "$tmp/mock-bin/wl-copy" \
          >"$tmp/daemon.log" 2>&1 &
        daemon_pid=$!

        for _ in $(seq 1 50); do
          [ -S "$SOCK" ] && break
          sleep 0.05
        done
        test -S "$SOCK"

        # 1. status
        "$DAEMON_BIN" client --socket "$SOCK" status | jq -e \
          --arg sd "$SHARED_DIR" '
          .ok == true
          and .running == true
          and .device == "onix-ipad"
          and .model == "iPad Pro 11-inch (M5)"
          and .preset == "lean"
          and .shared_dir == $sd
          and (.pool | type == "object")
          and (.stats | type == "object")
        ' >/dev/null

        # 2. sync-theme: portal=1 -> dark (changed=true), repeat -> changed=false, portal=2 -> light (changed=true)
        "$DAEMON_BIN" client --socket "$SOCK" sync-theme | jq -e '
          .ok == true and .theme == "dark" and .changed == true and .applied == true
        ' >/dev/null
        grep -Fxq "x86sim --phone onix-ipad ui appearance dark" "$X86SIM_LOG"

        "$DAEMON_BIN" client --socket "$SOCK" sync-theme | jq -e '
          .ok == true and .theme == "dark" and .changed == false and .applied == false
        ' >/dev/null
        dark_calls="$(grep -Fxc "x86sim --phone onix-ipad ui appearance dark" "$X86SIM_LOG")"
        test "$dark_calls" -eq 1

        printf '(<<uint32 2>>,)\n' > "$tmp/portal-value"
        "$DAEMON_BIN" client --socket "$SOCK" sync-theme | jq -e '
          .ok == true and .theme == "light" and .previous_theme == "dark" and .changed == true and .applied == true
        ' >/dev/null
        grep -Fxq "x86sim --phone onix-ipad ui appearance light" "$X86SIM_LOG"

        # 3. sync-shared-dir: creates symlinks in Downloads & File Provider Storage, preserves real directory
        "$DAEMON_BIN" client --socket "$SOCK" sync-shared-dir | jq -e \
          --arg sd "$SHARED_DIR" '
          .ok == true
          and .shared_dir == $sd
          and .count == 3
          and (.links | any(.status == "created"))
          and (.links | any(.status == "skipped_existing_non_symlink"))
        ' >/dev/null
        test -d "$SHARED_DIR"
        test -L "$DEV_DIR/data/Media/Downloads/Linux-Files"
        test "$(readlink "$DEV_DIR/data/Media/Downloads/Linux-Files")" = "$SHARED_DIR"
        test -L "$DEV_DIR/data/Containers/Shared/AppGroup/TEST-FP-UUID/File Provider Storage/Linux-Files"
        test "$(readlink "$DEV_DIR/data/Containers/Shared/AppGroup/TEST-FP-UUID/File Provider Storage/Linux-Files")" = "$SHARED_DIR"
        test ! -L "$DEV_DIR/data/Containers/Shared/AppGroup/REAL-DIR-UUID/File Provider Storage/Linux-Files"
        grep -Fxq "do-not-overwrite" "$DEV_DIR/data/Containers/Shared/AppGroup/REAL-DIR-UUID/File Provider Storage/Linux-Files/keep.txt"

        # 4. acquire (non-isolated -> primary) & acquire (isolated -> CoW clone + minimal preset) & release
        "$DAEMON_BIN" client --socket "$SOCK" acquire --app com.example.Notes | jq -e '
          .ok == true and .device == "onix-ipad" and .isolated == false and .reflinked == false
        ' >/dev/null

        "$DAEMON_BIN" client --socket "$SOCK" acquire --app com.example.Notes --isolated | jq -e '
          .ok == true and .device == "app-com-example-notes" and .isolated == true and .reflinked == true and .preset == "minimal"
        ' >/dev/null
        CLONE_DIR="$X86SIM_DATA/var/device-a64-app-com-example-notes"
        test -d "$CLONE_DIR"
        grep -Fxq "sentinel-pref" "$CLONE_DIR/data/Library/Preferences/sentinel.plist"
        jq -e '.features.maps == false and .features.siri == false' "$CLONE_DIR/features.json" >/dev/null

        "$DAEMON_BIN" client --socket "$SOCK" release app-com-example-notes | jq -e '
          .ok == true and .device == "app-com-example-notes" and .state == "idle" and .released == true
        ' >/dev/null

        # 5. notify RPC with extracted icon + background tailing of x86sim-notifications.jsonl & x86sim-openurl.log
        "$DAEMON_BIN" client --socket "$SOCK" notify \
          --app com.apple.Preferences \
          --title "Settings Updated" \
          --body "Appearance synced" | jq -e \
          --arg icon "$ICON_PATH" '
          .ok == true and .dispatched == true and .icon == $icon
        ' >/dev/null
        grep -Fq -- "--app-name com.apple.Preferences --icon $ICON_PATH Settings Updated Appearance synced" "$NOTIFY_LOG"

        printf '{"app":"com.apple.Preferences","title":"Background Push","body":"From JSONL"}\n' >> "$DEV_DIR/data/var/log/x86sim-notifications.jsonl"
        printf 'req 1 {"cmd":"push","bundle":"com.apple.Preferences","payload":{"aps":{"alert":{"title":"OpenURL Push","body":"From openurl"}}}}\n' >> "$DEV_DIR/data/var/log/x86sim-openurl.log"

        for _ in $(seq 1 40); do
          if grep -Fq "Background Push From JSONL" "$NOTIFY_LOG" && grep -Fq "OpenURL Push From openurl" "$NOTIFY_LOG"; then
            break
          fi
          sleep 0.05
        done
        grep -Fq "Background Push From JSONL" "$NOTIFY_LOG"
        grep -Fq "OpenURL Push From openurl" "$NOTIFY_LOG"

        # 6. Rich clipboard loop: text sync + image/png SHA-256 deduped addmedia
        printf 'hello-from-wayland' > "$tmp/wl-clip.txt"
        python3 -c 'import sys; open(sys.argv[1], "wb").write(b"\x89PNG\r\n\x1a\nCLIPIMAGE12345")' "$tmp/wl-clip.png"
        printf 'text/plain;charset=utf-8\nimage/png\n' > "$tmp/wl-types.txt"

        for _ in $(seq 1 40); do
          if [ "$(cat "$tmp/ios-clip.txt")" = "hello-from-wayland" ] && [ -f "$tmp/addmedia.log" ]; then
            break
          fi
          sleep 0.05
        done
        test "$(cat "$tmp/ios-clip.txt")" = "hello-from-wayland"
        sleep 0.5
        # Verify same image was sent ONLY ONCE (SHA-256 deduplicated)
        test "$(wc -l < "$tmp/addmedia.log")" -eq 1

        # 7. Graceful shutdown
        "$DAEMON_BIN" client --socket "$SOCK" shutdown | jq -e '.ok == true and .shutting_down == true' >/dev/null
        wait "$daemon_pid"
        daemon_pid=""
        test ! -e "$SOCK"

        echo "onix-iosd-check passed (daemon RPC, theme sync, shared dir, CoW acquire/release, notifications, clipboard, NixOS+HM modules verified)" > "$out"
      '';
}
