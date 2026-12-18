# SPDX-License-Identifier: Apache-2.0
# Pure-sandbox checks for onix-ios single-app Waydroid-style launcher, kiosk flags,
# isolated per-app devices, serve-kiosk resolution, and install-desktop generation.
{ pkgs, self, system, packages }:

let
  inherit (pkgs) lib;
in
lib.optionalAttrs (system == "x86_64-linux") {
  x86sim-singleapp-check =
    let
      onixIos = packages.onix-ios;
    in
    pkgs.runCommand "onix-darwin-x86sim-singleapp-check"
      {
        nativeBuildInputs = [
          pkgs.jq
        ];
      }
      ''
        set -euo pipefail

        BIN="${onixIos}/bin/onix-ios"
        test -x "$BIN"

        tmp="$(mktemp -d)"
        trap 'rm -rf "$tmp"' EXIT

        export X86SIM_DATA="$tmp/data"
        export XDG_RUNTIME_DIR="$tmp/run"
        export WAYLAND_DISPLAY="wayland-1"
        export DISPLAY=""
        mkdir -p "$X86SIM_DATA" "$XDG_RUNTIME_DIR"

        # 1. Single-app --app + --trim-chrome + --kiosk dry-run resolution (defaults to iPad Pro 11-inch (M5) + seamless)
        "$BIN" --app com.apple.Preferences --trim-chrome --kiosk --dry-run | jq -e '
          .ok == true
          and .action == "dry-run"
          and .seamless == true
          and .app == "com.apple.Preferences"
          and .app_id == "dev.onixos.ios.com.apple.Preferences"
          and .title == "com.apple.Preferences"
          and .trim_chrome == true
          and .kiosk == "close"
          and .device == "onix-ipad"
          and .model == "iPad Pro 11-inch (M5)"
          and .width == 834
          and .height == 1100
          and .isolated == false
          and .terminate_on_exit == false
          and .mode == "wayland"
          and (.frontmost_file | endswith("/onix-ios-onix-ipad.frontmost"))
          and .frontmost == null
        ' >/dev/null

        # 1b. --iphone preset switches cleanly to iPhone 17 Pro / onix-iphone / 430x932
        "$BIN" --iphone --app com.apple.Preferences --dry-run | jq -e '
          .ok == true
          and .device == "onix-iphone"
          and .model == "iPhone 17 Pro"
          and .width == 430
          and .height == 932
        ' >/dev/null

        # 2. --isolated derives per-app device slug when --device is omitted
        "$BIN" --app com.apple.Preferences --isolated --dry-run | jq -e '
          .ok == true
          and .app == "com.apple.Preferences"
          and .isolated == true
          and .device == "app-com-apple-preferences"
          and (.frontmost_file | endswith("/onix-ios-app-com-apple-preferences.frontmost"))
        ' >/dev/null

        # 3. Explicit --device overrides --isolated slug derivation
        "$BIN" --app com.apple.Preferences --isolated --device custom-dev --dry-run | jq -e '
          .ok == true
          and .app == "com.apple.Preferences"
          and .isolated == true
          and .device == "custom-dev"
        ' >/dev/null

        # 4. --crop + --serve-kiosk <PORT> resolution
        "$BIN" --app com.apple.Preferences --crop 0,140,1206,2390 --serve-kiosk 8099 --dry-run | jq -e '
          .ok == true
          and .mode == "serve-kiosk"
          and .crop == "0,140,1206,2390"
          and .kiosk_url == "http://0.0.0.0:8099"
          and .app == "com.apple.Preferences"
          and .app_id == "com.apple.Preferences"
        ' >/dev/null

        # 4b. --serve-kiosk default port 8085 + --bundle-id alias + --kiosk=refocus + --url + --terminate-on-exit
        "$BIN" --bundle-id com.apple.Preferences --kiosk=refocus --terminate-on-exit --url "prefs:root=WIFI" --serve-kiosk --dry-run | jq -e '
          .ok == true
          and .mode == "serve-kiosk"
          and .kiosk_url == "http://0.0.0.0:8085"
          and .app == "com.apple.Preferences"
          and .app_id == "com.apple.Preferences"
          and .kiosk == "refocus"
          and .terminate_on_exit == true
          and .url == "prefs:root=WIFI"
        ' >/dev/null

        # 4c. Lifecycle dry-run fields (--install, --uninstall, --list-apps) and frontmost status read
        mkdir -p "$X86SIM_DATA/var/device-a64-onix-ipad/data/tmp"
        printf 'com.apple.Preferences\npid 42 1 4 1\n' > "$X86SIM_DATA/var/device-a64-onix-ipad/data/tmp/x86sim-frontmost"
        "$BIN" --install "$tmp/Demo.ipa" --uninstall com.example.Old --list-apps --status | jq -e '
          .ok == true
          and .action == "status"
          and .install_path != null
          and .uninstall_app == "com.example.Old"
          and .list_apps == true
          and .frontmost == "com.apple.Preferences"
        ' >/dev/null

        # 5. --kiosk without --app MUST fail with exit code 2
        set +e
        "$BIN" --kiosk --dry-run >"$tmp/kiosk-err.out" 2>"$tmp/kiosk-err.err"
        kiosk_rc=$?
        set -e
        if [ "$kiosk_rc" -ne 2 ]; then
          echo "ERROR: expected exit code 2 for --kiosk without --app, got $kiosk_rc" >&2
          exit 1
        fi
        grep -q -- "--kiosk requires --app" "$tmp/kiosk-err.err"

        # 5b. Invalid --crop MUST fail with exit code 2
        set +e
        "$BIN" --crop 0,0,0,100 --dry-run >/dev/null 2>&1
        crop_zero_rc=$?
        "$BIN" --crop bad --dry-run >/dev/null 2>&1
        crop_bad_rc=$?
        set -e
        if [ "$crop_zero_rc" -ne 2 ] || [ "$crop_bad_rc" -ne 2 ]; then
          echo "ERROR: expected exit code 2 for invalid --crop (got $crop_zero_rc, $crop_bad_rc)" >&2
          exit 1
        fi

        # 6. install-desktop generates valid .desktop file + JSON summary
        desktop_dir="$tmp/applications"
        "$BIN" install-desktop \
          --app com.apple.Preferences \
          --name "iOS Settings" \
          --trim-chrome \
          --kiosk \
          --isolated \
          --output-dir "$desktop_dir" | jq -e --arg df "$desktop_dir/onix-ios-com.apple.Preferences.desktop" '
          .ok == true
          and .action == "install-desktop"
          and .desktop_file == $df
          and .app == "com.apple.Preferences"
          and .name == "iOS Settings"
          and (.exec | contains("--app com.apple.Preferences"))
          and (.exec | contains("--trim-chrome"))
          and (.exec | contains("--kiosk"))
          and (.exec | contains("--isolated"))
        ' >/dev/null

        desktop_file="$desktop_dir/onix-ios-com.apple.Preferences.desktop"
        test -f "$desktop_file"
        grep -qx 'Type=Application' "$desktop_file"
        grep -qx 'Name=iOS Settings' "$desktop_file"
        grep -qx 'Comment=iOS App (com.apple.Preferences) via onix-ios' "$desktop_file"
        grep -qx 'Icon=application-x-executable' "$desktop_file"
        grep -qx 'Terminal=false' "$desktop_file"
        grep -qx 'Categories=Utility;Mobile;' "$desktop_file"
        grep -qx 'StartupWMClass=com.apple.Preferences' "$desktop_file"
        exec_line="$(grep '^Exec=' "$desktop_file")"
        printf '%s\n' "$exec_line" | grep -q -- '--app com.apple.Preferences'
        printf '%s\n' "$exec_line" | grep -q -- '--trim-chrome'
        printf '%s\n' "$exec_line" | grep -q -- '--kiosk'
        printf '%s\n' "$exec_line" | grep -q -- '--isolated'

        # 6b. install-desktop with all optional flags (--bundle-id, --device, --crop, --kiosk=refocus, --url, --icon, --exec-bin)
        "$BIN" install-desktop \
          --bundle-id com.example.DemoApp \
          --name "Demo App" \
          --icon demo-icon \
          --device dev-demo \
          --crop 0,140,1206,2390 \
          --kiosk=refocus \
          --url "demo://home" \
          --exec-bin /usr/local/bin/onix-ios \
          --output-dir "$desktop_dir" | jq -e '
          .ok == true
          and .app == "com.example.DemoApp"
          and .name == "Demo App"
          and (.exec | contains("--device dev-demo"))
          and (.exec | contains("--crop 0,140,1206,2390"))
          and (.exec | contains("--kiosk=refocus"))
          and (.exec | contains("--url demo://home"))
        ' >/dev/null
        grep -qx 'Icon=demo-icon' "$desktop_dir/onix-ios-com.example.DemoApp.desktop"
        grep -qx 'StartupWMClass=com.example.DemoApp' "$desktop_dir/onix-ios-com.example.DemoApp.desktop"

        # 6c. install-desktop missing required flags exits 2
        set +e
        "$BIN" install-desktop --app com.apple.Preferences --output-dir "$desktop_dir" >/dev/null 2>&1
        missing_name_rc=$?
        set -e
        if [ "$missing_name_rc" -ne 2 ]; then
          echo "ERROR: expected exit code 2 for install-desktop without --name, got $missing_name_rc" >&2
          exit 1
        fi

        # 7. Verify onix-x86sim-web-kiosk is wired into onix-ios for --serve-kiosk
        test -x "${packages.onix-x86sim-web-kiosk}/bin/onix-x86sim-web-kiosk"
        grep -q "${packages.onix-x86sim-web-kiosk}/bin/onix-x86sim-web-kiosk" "$BIN"

        echo "x86sim-singleapp-check passed" > "$out"
      '';
}
