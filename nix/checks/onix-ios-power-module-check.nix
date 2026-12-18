# SPDX-License-Identifier: Apache-2.0
# Pure-sandbox checks for declarative multi-profiles, Hyprland/Sway/Niri compositor
# rules, power app flags in NixOS + Home Manager modules, and new `onix-iosd` power
# RPCs (`biometric`, `location`, `push`, `profiles`).
{ pkgs, self, system, packages }:

let
  inherit (pkgs) lib;
in
lib.optionalAttrs (system == "x86_64-linux") {
  onix-ios-power-module-check =
    let
      onixIosd = packages.onix-iosd;

      nixosPowerEval = import (pkgs.path + "/nixos/lib/eval-config.nix") {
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
              profiles = {
                work = {
                  model = "iPad Pro 11-inch (M5)";
                  preset = "lean";
                  sharedDir = "/tmp/work-ipad";
                  theme = "dark";
                };
                personal = {
                  model = "iPad Air 11-inch (M3)";
                  preset = "full";
                  theme = "auto";
                };
              };
              apps = {
                safari = {
                  bundleId = "com.apple.mobilesafari";
                  name = "iPad Safari";
                  profile = "work";
                  borderless = true;
                  alwaysOnTop = true;
                  opacity = 0.92;
                  floating = true;
                  workspace = "3";
                  preset = "lean";
                };
                notes = {
                  bundleId = "com.apple.mobilenotes";
                  name = "iPad Notes";
                  fullscreen = true;
                };
              };
              compositorRules = {
                enable = true;
                hyprland.enable = true;
                sway.enable = true;
                niri.enable = true;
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

      hmPowerEval = lib.evalModules {
        specialArgs = { inherit pkgs; };
        modules = [
          hmStubModule
          self.homeManagerModules.onix-ios
          {
            services.onixIos = {
              enable = true;
              profiles = {
                work = {
                  model = "iPad Pro 11-inch (M5)";
                  preset = "lean";
                  sharedDir = "/tmp/work-ipad";
                  theme = "dark";
                };
                personal = { };
              };
              apps = {
                safari = {
                  bundleId = "com.apple.mobilesafari";
                  name = "iPad Safari";
                  profile = "work";
                  borderless = true;
                  alwaysOnTop = true;
                  opacity = 0.92;
                  floating = true;
                  workspace = "3";
                  preset = "lean";
                };
                notes = {
                  bundleId = "com.apple.mobilenotes";
                  name = "iPad Notes";
                  fullscreen = true;
                };
              };
              compositorRules = {
                enable = true;
                hyprland.enable = true;
                sway.enable = true;
                niri.enable = true;
              };
            };
          }
        ];
      };

      nixosCfg = nixosPowerEval.config;
      nixosFailedAssertions = lib.filter (a: !a.assertion) nixosCfg.assertions;
      nixosRules = nixosCfg.services.onixIos.generatedCompositorRules;
      nixosEtcHypr = nixosCfg.environment.etc."onix-ios/hyprland-rules.conf";
      nixosEtcSway = nixosCfg.environment.etc."onix-ios/sway-rules.conf";
      nixosEtcNiri = nixosCfg.environment.etc."onix-ios/niri-rules.kdl";

      safariDesktopPkg = lib.findFirst
        (p: (p.name or "") == "onix-ios-safari" || (p.name or "") == "onix-ios-safari.desktop")
        null
        nixosCfg.environment.systemPackages;
      notesDesktopPkg = lib.findFirst
        (p: (p.name or "") == "onix-ios-notes" || (p.name or "") == "onix-ios-notes.desktop")
        null
        nixosCfg.environment.systemPackages;

      hmCfg = hmPowerEval.config;
      hmRules = hmCfg.services.onixIos.generatedCompositorRules;
      hmSafariEntry = hmCfg.xdg.desktopEntries."onix-ios-safari";
      hmNotesEntry = hmCfg.xdg.desktopEntries."onix-ios-notes";

      checkRules = rules: label: [
        {
          ok = lib.hasInfix "windowrulev2 = float, class:^com\\.apple\\..*" rules.hyprland
            && lib.hasInfix "windowrulev2 = float, class:^com\\.apple\\.mobilesafari$" rules.hyprland
            && lib.hasInfix "windowrulev2 = pin, class:^com\\.apple\\.mobilesafari$" rules.hyprland
            && lib.hasInfix "windowrulev2 = opacity 0.92 0.92, class:^com\\.apple\\.mobilesafari$" rules.hyprland
            && lib.hasInfix "windowrulev2 = noborder, class:^com\\.apple\\.mobilesafari$" rules.hyprland
            && lib.hasInfix "windowrulev2 = workspace 3, class:^com\\.apple\\.mobilesafari$" rules.hyprland
            && lib.hasInfix "windowrulev2 = fullscreen, class:^com\\.apple\\.mobilenotes$" rules.hyprland;
          msg = "${label} Hyprland rules mismatch:\n${rules.hyprland}";
        }
        {
          ok = lib.hasInfix ''for_window [app_id="^com\.apple\..*"] floating enable'' rules.sway
            && lib.hasInfix ''for_window [app_id="^com\.apple\.mobilesafari$"] floating enable'' rules.sway
            && lib.hasInfix ''for_window [app_id="^com\.apple\.mobilesafari$"] sticky enable'' rules.sway
            && lib.hasInfix ''for_window [app_id="^com\.apple\.mobilesafari$"] opacity 0.92'' rules.sway
            && lib.hasInfix ''for_window [app_id="^com\.apple\.mobilesafari$"] border none'' rules.sway
            && lib.hasInfix ''for_window [app_id="^com\.apple\.mobilesafari$"] move container to workspace 3'' rules.sway
            && lib.hasInfix ''for_window [app_id="^com\.apple\.mobilenotes$"] fullscreen enable'' rules.sway;
          msg = "${label} Sway rules mismatch:\n${rules.sway}";
        }
        {
          ok = lib.hasInfix ''window-rule {'' rules.niri
            && lib.hasInfix ''match app-id="^com\\.apple\\..*"'' rules.niri
            && lib.hasInfix ''match app-id="^com\\.apple\\.mobilesafari$"'' rules.niri
            && lib.hasInfix ''open-floating true'' rules.niri
            && lib.hasInfix ''opacity 0.92'' rules.niri
            && lib.hasInfix ''open-on-workspace "3"'' rules.niri
            && lib.hasInfix ''match app-id="^com\\.apple\\.mobilenotes$"'' rules.niri
            && lib.hasInfix ''open-fullscreen true'' rules.niri;
          msg = "${label} Niri rules mismatch:\n${rules.niri}";
        }
      ];

      evalAssertions =
        [
          {
            ok = nixosFailedAssertions == [ ];
            msg = "NixOS power module assertions failed: ${builtins.toJSON (map (a: a.message) nixosFailedAssertions)}";
          }
          {
            ok = nixosCfg.services.onixIos.profiles.work.theme == "dark"
              && nixosCfg.services.onixIos.profiles.work.sharedDir == "/tmp/work-ipad"
              && nixosCfg.services.onixIos.profiles.personal.preset == "full"
              && hmCfg.services.onixIos.profiles.personal.model == "iPad Pro 11-inch (M5)"
              && hmCfg.services.onixIos.profiles.personal.preset == "lean"
              && hmCfg.services.onixIos.profiles.personal.theme == "auto";
            msg = "Declarative services.onixIos.profiles defaults/overrides mismatch";
          }
          {
            ok = safariDesktopPkg != null && notesDesktopPkg != null;
            msg = "Expected onix-ios-safari and onix-ios-notes desktop packages in NixOS systemPackages";
          }
          {
            ok = nixosEtcHypr.text == nixosRules.hyprland
              && nixosEtcSway.text == nixosRules.sway
              && nixosEtcNiri.text == nixosRules.niri;
            msg = "Expected NixOS environment.etc onix-ios compositor rule files to match generatedCompositorRules";
          }
          {
            ok = hmCfg.xdg.configFile."hypr/onix-ios-rules.conf".text == hmRules.hyprland
              && hmCfg.xdg.configFile."sway/onix-ios-rules.conf".text == hmRules.sway
              && hmCfg.xdg.configFile."niri/onix-ios-rules.kdl".text == hmRules.niri;
            msg = "Expected Home Manager xdg.configFile compositor rules to match generatedCompositorRules";
          }
          {
            ok = hmSafariEntry.settings.StartupWMClass == "com.apple.mobilesafari"
              && lib.hasInfix "--profile work --borderless --always-on-top --opacity 0.92" hmSafariEntry.exec
              && lib.hasInfix "--preset lean" hmSafariEntry.exec;
            msg = "Unexpected Home Manager onix-ios-safari Exec: ${hmSafariEntry.exec}";
          }
          {
            ok = hmNotesEntry.settings.StartupWMClass == "com.apple.mobilenotes"
              && lib.hasInfix "--fullscreen" hmNotesEntry.exec;
            msg = "Unexpected Home Manager onix-ios-notes Exec: ${hmNotesEntry.exec}";
          }
        ]
        ++ checkRules nixosRules "NixOS"
        ++ checkRules hmRules "Home Manager";

      failedEvalAssertions = lib.filter (a: !a.ok) evalAssertions;
    in
    assert lib.assertMsg (failedEvalAssertions == [ ]) (lib.concatMapStringsSep "\n" (a: a.msg) failedEvalAssertions);
    pkgs.runCommand "onix-darwin-onix-ios-power-module-check"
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

        # 1. Verify NixOS /etc/onix-ios/*.conf & .kdl generated derivations exist and contain exact rules
        test -f "${nixosEtcHypr.source}"
        test -f "${nixosEtcSway.source}"
        test -f "${nixosEtcNiri.source}"
        grep -Fq 'windowrulev2 = pin, class:^com\.apple\.mobilesafari$' "${nixosEtcHypr.source}"
        grep -Fq 'windowrulev2 = opacity 0.92 0.92, class:^com\.apple\.mobilesafari$' "${nixosEtcHypr.source}"
        grep -Fq 'windowrulev2 = workspace 3, class:^com\.apple\.mobilesafari$' "${nixosEtcHypr.source}"
        grep -Fq 'windowrulev2 = float, class:^com\.apple\.mobilesafari$' "${nixosEtcHypr.source}"
        grep -Fq 'for_window [app_id="^com\.apple\.mobilesafari$"] sticky enable' "${nixosEtcSway.source}"
        grep -Fq 'for_window [app_id="^com\.apple\.mobilesafari$"] opacity 0.92' "${nixosEtcSway.source}"
        grep -Fq 'for_window [app_id="^com\.apple\.mobilesafari$"] move container to workspace 3' "${nixosEtcSway.source}"
        grep -Fq 'match app-id="^com\\.apple\\.mobilesafari$"' "${nixosEtcNiri.source}"
        grep -Fq 'open-on-workspace "3"' "${nixosEtcNiri.source}"

        # 2. Verify NixOS generated .desktop Exec= contains exact power flags
        safari_desktop="${safariDesktopPkg}/share/applications/onix-ios-safari.desktop"
        test -f "$safari_desktop"
        grep -Fxq 'StartupWMClass=com.apple.mobilesafari' "$safari_desktop"
        grep -Fq -- '--profile work --borderless --always-on-top --opacity 0.92' "$safari_desktop"
        grep -Fq -- '--preset lean' "$safari_desktop"

        notes_desktop="${notesDesktopPkg}/share/applications/onix-ios-notes.desktop"
        test -f "$notes_desktop"
        grep -Fq -- '--fullscreen' "$notes_desktop"

        # 3. Verify new onix-iosd power RPCs (biometric, location, push, profiles) in pure sandbox
        DAEMON_BIN="${onixIosd}/bin/onix-iosd"
        test -x "$DAEMON_BIN"

        tmp="$(mktemp -d)"
        daemon_pid=""
        simhid_primary_pid=""
        simhid_work_pid=""
        cleanup() {
          local rc=$?
          if [ "$rc" -ne 0 ] && [ -d "$tmp" ]; then
            echo "=== daemon.log ===" >&2
            cat "$tmp/daemon.log" >&2 || true
            echo "=== x86sim.log ===" >&2
            cat "$tmp/x86sim.log" >&2 || true
            echo "=== simhid-primary.log ===" >&2
            cat "$tmp/simhid-primary.log" >&2 || true
            echo "=== simhid-work.log ===" >&2
            cat "$tmp/simhid-work.log" >&2 || true
          fi
          for pid in "$daemon_pid" "$simhid_primary_pid" "$simhid_work_pid"; do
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
        SOCK="$XDG_RUNTIME_DIR/onix-iosd.sock"

        PRIMARY_DIR="$X86SIM_DATA/var/device-a64-onix-ipad"
        WORK_DIR="$X86SIM_DATA/var/device-a64-profile-work"
        PERSONAL_DIR="$X86SIM_DATA/var/device-a64-profile-personal"

        mkdir -p "$HOME" "$XDG_RUNTIME_DIR" "$XDG_DATA_HOME" "$tmp/mock-bin" \
          "$PRIMARY_DIR/data/var/log" \
          "$WORK_DIR/data/var/log" \
          "$PERSONAL_DIR/data/var/log"

        # Helper: mock simhid.sock server capturing every line sent to it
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

        python3 "$tmp/mock-simhid.py" "$PRIMARY_DIR/data/simhid.sock" "$tmp/simhid-primary.log" &
        simhid_primary_pid=$!
        python3 "$tmp/mock-simhid.py" "$WORK_DIR/data/simhid.sock" "$tmp/simhid-work.log" &
        simhid_work_pid=$!

        for _ in $(seq 1 50); do
          [ -S "$PRIMARY_DIR/data/simhid.sock" ] && [ -S "$WORK_DIR/data/simhid.sock" ] && break
          sleep 0.05
        done
        test -S "$PRIMARY_DIR/data/simhid.sock"
        test -S "$WORK_DIR/data/simhid.sock"

        X86SIM_LOG="$tmp/x86sim.log"
        PUSH_PAYLOAD_FILE="$tmp/push-payload.json"
        touch "$X86SIM_LOG"

        cat > "$tmp/mock-bin/mock-x86sim" <<EOF
#!${pkgs.bash}/bin/bash
set -euo pipefail
printf '%s\n' "\$*" >> "$X86SIM_LOG"
case "\$*" in
  *" push "*)
    cat > "$PUSH_PAYLOAD_FILE"
    ;;
  *" --phone onix-ipad ps"|*" --phone profile-work ps")
    exit 0
    ;;
  *" ps")
    exit 1
    ;;
esac
EOF
        chmod +x "$tmp/mock-bin/mock-x86sim"

        # Start onix-iosd serve with pool-size 1 so active pool device is also tested
        "$DAEMON_BIN" serve \
          --socket "$SOCK" \
          --device onix-ipad \
          --pool-size 1 \
          --no-theme-sync \
          --no-clipboard-sync \
          --no-notifications \
          --x86sim-bin "$tmp/mock-bin/mock-x86sim" \
          >"$tmp/daemon.log" 2>&1 &
        daemon_pid=$!

        for _ in $(seq 1 50); do
          [ -S "$SOCK" ] && break
          sleep 0.05
        done
        test -S "$SOCK"

        # 3a. biometric RPC (CLI + raw NDJSON, all 4 actions + invalid rejection)
        "$DAEMON_BIN" client --socket "$SOCK" biometric match --device profile-work | jq -e '
          .ok == true
          and .device == "profile-work"
          and .action == "match"
          and .sensor == "face"
          and .command == "biometric match face"
        ' >/dev/null
        for _ in $(seq 1 30); do
          grep -Fxq "biometric match face" "$tmp/simhid-work.log" 2>/dev/null && break
          sleep 0.05
        done
        grep -Fxq "biometric match face" "$tmp/simhid-work.log"

        for act in nomatch enroll unenroll; do
          "$DAEMON_BIN" client --socket "$SOCK" biometric "$act" | jq -e --arg a "$act" '
            .ok == true and .device == "onix-ipad" and .action == $a and .command == ("biometric " + $a + " face")
          ' >/dev/null
        done
        for _ in $(seq 1 30); do
          if grep -Fxq "biometric nomatch face" "$tmp/simhid-primary.log" 2>/dev/null \
            && grep -Fxq "biometric enroll face" "$tmp/simhid-primary.log" 2>/dev/null \
            && grep -Fxq "biometric unenroll face" "$tmp/simhid-primary.log" 2>/dev/null; then
            break
          fi
          sleep 0.05
        done
        grep -Fxq "biometric nomatch face" "$tmp/simhid-primary.log"
        grep -Fxq "biometric enroll face" "$tmp/simhid-primary.log"
        grep -Fxq "biometric unenroll face" "$tmp/simhid-primary.log"

        # Raw NDJSON invalid biometric action fails cleanly
        python3 - "$SOCK" <<'PY'
import json, socket, sys
with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
    s.connect(sys.argv[1])
    s.sendall(b'{"cmd":"biometric","action":"bogus"}\n')
    s.shutdown(socket.SHUT_WR)
    resp = json.loads(s.recv(4096).decode().strip())
assert resp["ok"] is False, resp
PY

        # 3b. location RPC (set lat/lon, clear, and out-of-range rejection)
        "$DAEMON_BIN" client --socket "$SOCK" location 37.7749 -122.4194 --device profile-work | jq -e '
          .ok == true
          and .device == "profile-work"
          and .cleared == false
          and .lat == 37.7749
          and .lon == -122.4194
          and .coordinates == "37.7749,-122.4194"
        ' >/dev/null
        grep -Fxq "x86sim --phone profile-work location set 37.7749,-122.4194" "$X86SIM_LOG"

        "$DAEMON_BIN" client --socket "$SOCK" location --clear --device profile-work | jq -e '
          .ok == true and .device == "profile-work" and .cleared == true
        ' >/dev/null
        grep -Fxq "x86sim --phone profile-work location clear" "$X86SIM_LOG"

        python3 - "$SOCK" <<'PY'
import json, socket, sys
with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
    s.connect(sys.argv[1])
    s.sendall(b'{"cmd":"location","lat":999,"lon":0}\n')
    s.shutdown(socket.SHUT_WR)
    resp = json.loads(s.recv(4096).decode().strip())
assert resp["ok"] is False, resp
PY

        # 3c. push RPC (delivers APNs JSON payload via x86sim push)
        "$DAEMON_BIN" client --socket "$SOCK" push \
          --app com.example.App \
          --title "Build Green" \
          --body "All power RPCs verified" \
          --device profile-work | jq -e '
          .ok == true
          and .device == "profile-work"
          and .app == "com.example.App"
          and .delivered == true
          and .payload."Simulator Target Bundle" == "com.example.App"
          and .payload.aps.alert.title == "Build Green"
          and .payload.aps.alert.body == "All power RPCs verified"
        ' >/dev/null
        grep -Fxq "x86sim --phone profile-work push com.example.App -" "$X86SIM_LOG"
        jq -e '
          ."Simulator Target Bundle" == "com.example.App"
          and .aps.alert.title == "Build Green"
          and .aps.alert.body == "All power RPCs verified"
        ' "$PUSH_PAYLOAD_FILE" >/dev/null

        # 3d. profiles RPC (lists device-a64-profile-* + active pool devices with running status)
        "$DAEMON_BIN" client --socket "$SOCK" profiles | jq -e '
          .ok == true
          and (.profiles | length == 2)
          and (.profiles | any(.device == "profile-work" and .profile == "work" and .running == true))
          and (.profiles | any(.device == "profile-personal" and .profile == "personal" and .running == false))
          and (.pool_devices | any(.device == "pool-onix-ipad-1" and .pooled == true))
        ' >/dev/null

        # 3e. Graceful shutdown
        "$DAEMON_BIN" client --socket "$SOCK" shutdown | jq -e '.ok == true and .shutting_down == true' >/dev/null
        wait "$daemon_pid"
        daemon_pid=""

        echo "onix-ios-power-module-check passed (NixOS + HM profiles, compositor rules, desktop flags, and biometric/location/push/profiles RPCs verified)" > "$out"
      '';
}
