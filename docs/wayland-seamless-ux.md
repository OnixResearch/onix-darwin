<!-- SPDX-License-Identifier: Apache-2.0 -->

# Seamless Wayland UX for iPadOS & iOS Apps on OnixOS

`onix-darwin` presents iPadOS and iOS apps as indistinguishable, first-class Linux Wayland windows—zero SDL2, zero X11, zero SpringBoard chrome leaks, and zero proprietary Apple binaries in any Nix derivation or `/nix/store` closure.

All seven seamless Wayland pillars are implemented strictly across OS process, `AF_UNIX` NDJSON, shared-memory (`SFBR` v3), and kernel boundaries to preserve the `LICENSES/FIREWALL.md` separation between pure `Apache-2.0` host tooling (`onix-ios-window-wl`, `onix-ios-display-ctl`, `onix-ios-launch`, `onix-iosd`) and out-of-process copyleft simulator runtimes (`x86sim` `GPL-3.0-or-later`, `qemu-vphone` `AGPL-3.0`).

---

## Architecture Overview

```text
+-----------------------------------------------------------------------------+
| Linux Wayland Compositor (Hyprland / Niri / Sway / GNOME / KDE)             |
|   app_id: dev.onixos.ios.<bundle_id>  |  11 native Wayland protocols        |
+----------------------------------+------------------------------------------+
                                   | wl_surface / DMA-BUF / wl_data_device
                                   v
+-----------------------------------------------------------------------------+
| onix-ios-window-wl (Apache-2.0, pure C11, zero SDL2, zero X11)              |
|   - App-Only Curtain & --auto-close-on-exit (--frontmost-file)              |
|   - wl_surface.frame VSync + XDG_TOPLEVEL_STATE_SUSPENDED zero-CPU idle     |
|   - axis_value120 scroll, 2-finger pinch, BTN_SIDE/EXTRA back, Ctrl+Q       |
|   - In-process wl_data_device clipboard + zwp-primary-selection-v1 + DnD    |
+-------+-------------------------+-----------------------------+-------------+
        | SFBR v3 mmap (zero-copy)| AF_UNIX NDJSON              | AF_UNIX
        | (<ring> / <ring>-2.ring)| (onix-simfb-ctrl-v1)        | (simhid.sock)
        v                         v                             v
+-----------------------+ +-----------------------+   +-----------------------+
| onix-iosd (user unit) | | onix-ios-display-ctl  |   | Out-of-process        |
| - Pre-warmed idle     | | - display-reflow RPC  |   | Simulator Runtime     |
|   SIMFB_RING_IDLE_MS  | | - UIKit size classes  |   | (x86sim GPL-3.0 /     |
| - .frontmost tracker  | | - 5 Wayland presets   |   |  vphone AGPL-3.0 /    |
| - ~/Downloads,Docs,Pic| | - SIMFB_CTRL_SOCK     |   |  remote-mac SSH)      |
| - Portal theme/accent | |   proxy & fallback    |   | + simfb Stage Manager |
| - xdg-activation focus| |                       |   |   patch (d->type = 1) |
+-----------------------+ +-----------------------+   +-----------------------+
```

---

## The 7 Seamless Wayland UX Pillars

### Pillar 1 — App-Only Curtain & Auto-Close

Users launch an iOS/iPadOS app—never a simulator home screen.

- **Atomic frontmost tracker (`onix-iosd`)**: Maintains `$XDG_RUNTIME_DIR/onix-ios-<dev_slug>.frontmost` (single line containing the active bundle ID, e.g., `com.apple.Preferences` or `com.apple.springboard`) updated via lightweight polling and instant event-driven `set-frontmost` / `frontmost` RPCs.
- **Native desktop curtain (`onix-ios-window-wl`)**: When `--app-bundle-id <BID>` and `--frontmost-file <PATH>` are set, any frame arriving while SpringBoard, Lock Screen, or an empty bundle ID is frontmost is suppressed behind a clean desktop-themed curtain (`--curtain-bg <RRGGBB>`, default `1e1e2e`) with a centered app icon.
- **Auto-close on app exit (`--auto-close-on-exit`)**: Once `--app-bundle-id` has been observed frontmost, transitioning back to `com.apple.springboard` (or empty) for >500 ms cleanly closes the Wayland window instead of stranding the user on the iPad Home Screen.
- **One-flag preset (`--seamless` / `ONIX_IOS_SEAMLESS=1`)**: Enables `--wayland-native`, `--trim-chrome`, `--decoration ssd`, `--auto-close-on-exit`, `--native-cursor-shape`, `--primary-selection`, `--app-bundle-id`, `--frontmost-file`, `--drop-dir`, `--icon-file`, and `--activation-token` automatically.

### Pillar 2 — 11-Protocol Wayland Shell Identity

`onix-ios-window-wl` compiles and binds 11 standard Wayland protocols directly via `wayland-scanner` (zero SDL2, zero X11, pure `Apache-2.0`, builds identically on `x86_64-linux` and `aarch64-linux`):

| # | Protocol | Role in Seamless UX |
| --- | --- | --- |
| 1 | `xdg-shell` | Native toplevel lifecycle, resize configure, fullscreen/tiled states |
| 2 | `wp-fractional-scale-v1` | Exact HiDPI fractional scale reporting (`1.25x`, `1.5x`, `2.0x`) |
| 3 | `wp-viewporter` | Crisp zero-blur scaling and simulator chrome trimming (`--trim-chrome`) |
| 4 | `zwp-linux-dmabuf-v1` | Zero-copy GPU framebuffer import |
| 5 | `zwp-text-input-v3` | Native Wayland IME, CJK, and dead-key text composition |
| 6 | `xdg-toplevel-icon-v1` | Attaches real app icons (`--icon-file` PPM/PAM/ONIXRGBA) to docks, bars, and Alt-Tab |
| 7 | `zxdg-decoration-manager-v1` | Requests Server-Side Decorations (`--decoration ssd`, default) for clean 1px tiling borders with zero double titlebar |
| 8 | `wp-cursor-shape-v1` | Sets native Linux cursor shapes (`DEFAULT`, `TEXT`, `POINTER`) via `--native-cursor-shape` |
| 9 | `xdg-activation-v1` | Focus-stealing-safe activation via `--activation-token` / `$XDG_ACTIVATION_TOKEN` and `SIGUSR1` notification clicks |
| 10 | `zwp-primary-selection-v1` | Native Linux middle-click primary selection paste (`--primary-selection`) |
| 11 | `zwp-pointer-gestures-v1` | 2-finger trackpad pinch-to-zoom & gesture forwarding |

Every app window advertises a deterministic per-app Wayland `app_id` of `dev.onixos.ios.<bundle_id>`, matching `StartupWMClass=dev.onixos.ios.<bundle_id>` in generated `.desktop` launchers so taskbars, docks, and compositor window rules group each app individually.

### Pillar 3 — Zero-Letterbox Responsive Reflow & Stage Manager External Display

Instead of letterboxing a fixed phone rectangle inside a tiled Wayland slot, `onix-ios-display-ctl` (v0.2.0) and the out-of-process `simfb` patch reflow UIKit natively to match the compositor tile:

- **Responsive reflow (`onix-ios-display-ctl reflow` / `display-reflow` RPC)**:
  - Computes exact even-aligned physical dimensions (`w = even(round(lw * scale))`, `h = even(round(lh * scale))`), clamped to UIKit bounds `320..7680`.
  - Maps fractional Wayland scales (`1.25 -> 1`, `1.5 -> 2`, `2.0 -> 2`, `2.5 -> 3`) to integer UIKit backing scales (`1`, `2`, `3`).
  - Classifies UIKit horizontal and vertical size classes (`logical_w >= 675` → `regular` iPad split-view; `< 675` → `compact` phone column; `logical_h >= 500` → `regular` vertical vs `< 500` → `compact`).
  - Applies an atomic `SFBR` v3 ring resize (new inode with monotonic sequence numbers) so `onix-ios-window-wl` and `onix-x86sim-surface-bridge` remap live with zero letterboxing.
- **Built-in reflow presets (`onix-ios-display-ctl preset <NAME>` & `--list-presets --json`)**:

| Preset | Logical Spec | Physical Pixels | UIKit Scale | Size Classes (`H / V`) | Target Layout |
| --- | --- | --- | --- | --- | --- |
| `compact-tile` | `430x932@3` | `1290x2796` | `3x` | `compact / regular` | Phone column tile |
| `half-split` | `960x1040@2` | `1920x2080` | `2x` | `regular / regular` | Half-screen tiling split |
| `ipad-regular` | `1194x834@2` | `2388x1668` | `2x` | `regular / regular` | 11" iPad landscape workspace |
| `ultrawide-stage` | `2560x1080@2` | `5120x2160` | `2x` | `regular / regular` | Ultrawide Stage Manager canvas |
| `4k-external` | `3840x2160@2` | `7680x4320` | `2x` | `regular / regular` | 4K UHD Stage Manager monitor |

- **iPadOS Stage Manager external display (`simfb-multidisplay-resize.patch`)**:
  - Expands `MAX_DISPLAYS` `4 -> 8`, wires `SFBConnectionSetDisplay{Connected,Disconnected,Updated}Handler`, and adds `SIMFB_CTRL_SOCK` (`onix-simfb-ctrl-v1`).
  - Updates `integrated_displays()` and `init_types()` in `host/simfb/simfb.c` so `SIMFB_EXTERNAL_DISPLAY=1` (with optional `SIMFB_EXTERNAL_WIDTH`/`SIMFB_EXTERNAL_HEIGHT`/`SIMFB_EXTERNAL_SCALE`, defaulting to `2560x1440@2x`) or enabled `capabilities.plist` entries with `"displayType": "tvOut"` / `"external"` (or `onix-ios display-out enable`'s `"Displays"` array) instantiate a secondary external `CADisplay` with `d->type = 1` (`isExternal = YES`) on Display 2 (`<ring>-2.ring`).
  - Paired with `onix-ios display-out <enable|open|status|disable>` (which routes pointer/keyboard events to Display 2 with the `@2 ` `simhid.sock` prefix), this unlocks true iPadOS Stage Manager freeform multi-windowing on a dedicated Wayland monitor.
- **iPhone Duo foldable form-factor**: `onix-ios fold`, `onix-ios unfold`, `onix-ios hinge <DEG> [MS]`, and `--duo --duo-auto-fold` dynamically toggle between compact outer cover screen and wide inner display.

### Pillar 4 — Native Desktop Pointer, Smooth Scroll, Gestures & Muscle Memory

- **High-resolution smooth scroll**: `wl_pointer.axis_value120` translates fractional wheel and touchpad deltas directly into fluid UIKit scrolling without stepped jumps.
- **Trackpad pinch gestures**: `zwp-pointer-gestures-v1` (`pinch_begin`, `pinch_update`, `pinch_end`) maps 2-finger pinch gestures directly into `simhid` zoom/scroll events.
- **Mouse Back/Forward buttons**: `BTN_SIDE` (`275`) and `BTN_EXTRA` (`276`) trigger native iOS edge-swipe Back and Forward navigation.
- **Desktop keybindings**: `Ctrl+Q` cleanly closes the app window, while `Super` (`MOD4` / logo) compositor chords are **never** swallowed so Hyprland, Niri, and Sway workspace/tiling shortcuts work unconditionally.

### Pillar 5 — Clipboard, Primary Selection, Drag-and-Drop & Linux File Bridge

- **In-process Wayland clipboard & primary selection**: `onix-ios-window-wl` handles `wl_data_device` copy/paste and `zwp-primary-selection-v1` middle-click paste in-process without shelling out to external helpers.
- **Wayland Drag-and-Drop (`--drop-dir <DIR>`)**: Accepts `text/uri-list`, `text/plain`, and `image/png` drops directly onto an iOS app window, staging payloads into `--drop-dir` and emitting NDJSON `dnd_drop` events into the app inbox.
- **Invisible Linux File Provider bridge (`onix-iosd`)**: `sync-shared-dir` (`--linux-dirs Downloads,Documents,Pictures`) creates non-destructive symlinks exposing `~/Downloads`, `~/Documents`, and `~/Pictures` (alongside `~/iPad-Files`) directly inside the iPadOS Files app without ever clobbering existing directories.
- **Share Sheet outbox routing**: `--auto-open-outbox` / `outbox-route` RPC hands `.url`, `.webloc`, `.txt`, and exported files from the iPadOS Share Sheet straight to Linux `xdg-open`.
- **Portal appearance & PipeWire audio**: `onix-iosd` syncs `org.freedesktop.portal.Settings` (`color-scheme`, `contrast`, `accent-color`) and Home Manager configures WirePlumber per-app PipeWire audio rules (`Onix iOS (*)`, `media.role = "Multimedia"`).

### Pillar 6 — Invisible Pre-Warmed `onix-iosd` & Native `.desktop` Launchers

- **Pre-warmed background daemon**: `onix-iosd.service` runs under `graphical-session.target` with `Nice=10`, `IOSchedulingClass=best-effort`, `ONIX_IOS_SEAMLESS=1`, and `SIMFB_RING_IDLE_MS=1000`, keeping the simulator booted and ready with ~0% idle load.
- **Native desktop launchers (`onix-ios sync-desktop --seamless`)**: Exports `.desktop` files to `~/.local/share/applications/` with real extracted PNG icons in `~/.local/share/icons/hicolor/`, `StartupWMClass=dev.onixos.ios.<bundle_id>`, `X-GNOME-UsesNotifications=true`, and `Exec=... open <bundle_id> --seamless %u`—working out of the box in Fuzzel, Rofi, Wofi, GNOME Overview, and KDE Plasma.
- **Notification click-to-focus**: `onix-iosd` stores registered `app_id` and PIDs, writing `$XDG_RUNTIME_DIR/onix-ios-<app>.activation-token` and signalling `SIGUSR1` to `onix-ios-window-wl` so clicking a desktop notification raises the exact Wayland window via `xdg-activation-v1`.
- **Declarative NixOS & Home Manager modules**: Enable everything declaratively with `services.onix-ios.seamlessWayland.enable = true` (including `--seamless` `binfmt_misc` `.ipa` launching) and `programs.onix-ios.seamlessWayland.enable = true`.

### Pillar 7 — `wl_surface.frame` Compositor VSync & `XDG_TOPLEVEL_STATE_SUSPENDED` Zero-CPU Idle

- **Compositor-paced VSync**: `onix-ios-window-wl` paces live frame commits strictly to Wayland `wl_surface.frame` callbacks rather than busy-wait timers, eliminating tearing and redundant copies.
- **Zero-CPU suspended idle**: When the compositor marks a surface with `XDG_TOPLEVEL_STATE_SUSPENDED` (minimized, occluded, or on an inactive workspace), `onix-ios-window-wl` stops bumping the `SFBR` v3 `want_ns` heartbeat. `simfb` detects the idle ring after `SIMFB_RING_IDLE_MS` (default `1000 ms`), trims unused ring slots, and drops idle GPU/CPU consumption to ~0%, resuming immediately on the first unsuspended frame.

---

## Quick-Start Commands (`nix run`)

```bash
# 1. Launch an iOS/iPadOS app seamlessly on Wayland (zero SDL2, app-only curtain, SSD)
nix run 'github:OnixResearch/onix-darwin#onix-ios' -- \
  open Safari --seamless

# 2. Sync native .desktop launchers & icons for Fuzzel / Rofi / Wofi / GNOME / KDE
nix run 'github:OnixResearch/onix-darwin#onix-ios' -- \
  sync-desktop --seamless

# 3. List built-in zero-letterbox Wayland / Stage Manager reflow presets (JSON)
nix run 'github:OnixResearch/onix-darwin#onix-ios-display-ctl' -- \
  preset --list-presets --json --pretty

# 4. Reflow a running display to an arbitrary Wayland tile (even-aligned, fractional scale)
nix run 'github:OnixResearch/onix-darwin#onix-ios-display-ctl' -- \
  reflow --sock "$XDG_RUNTIME_DIR/onix-ios-display.sock" \
  --display 0 --logical-size 960x1040 --scale 1.5 --pretty

# 5. Apply a named reflow preset (compact-tile | half-split | ipad-regular | ultrawide-stage | 4k-external)
nix run 'github:OnixResearch/onix-darwin#onix-ios-display-ctl' -- \
  preset ultrawide-stage --sock "$XDG_RUNTIME_DIR/onix-ios-display.sock" --display 0

# 6. Enable & open iPadOS Stage Manager secondary external monitor (Display 2 -> <ring>-2.ring)
nix run 'github:OnixResearch/onix-darwin#onix-ios' -- \
  display-out enable --device onix-ipad --size 2560x1440 --scale 2
nix run 'github:OnixResearch/onix-darwin#onix-ios' -- \
  display-out open --device onix-ipad --wayland-native

# 7. iPhone Duo foldable hinge control & auto-fold
nix run 'github:OnixResearch/onix-darwin#onix-ios' -- \
  open Settings --duo --duo-auto-fold --seamless
nix run 'github:OnixResearch/onix-darwin#onix-ios' -- unfold
nix run 'github:OnixResearch/onix-darwin#onix-ios' -- fold
```

---

## Declarative NixOS & Home Manager Configuration

```nix
# NixOS host configuration
services.onix-ios = {
  enable = true;
  seamlessWayland.enable = true;
};

# Home Manager user configuration (writes Hyprland/Niri/Sway + WirePlumber + onix-iosd.service)
programs.onix-ios = {
  enable = true;
  seamlessWayland.enable = true;
};
```

---

## Wayland Compositor Snippets

If you manage your compositor config manually instead of using `programs.onix-ios.seamlessWayland.enable = true`, paste the matching snippet below.

### Hyprland (`~/.config/hypr/onix-ios-seamless.conf`)

```ini
# Source from hyprland.conf: source = ~/.config/hypr/onix-ios-seamless.conf
# Native dynamic tiling for all OnixOS iOS/iPadOS app windows (no forced float)
windowrulev2 = tile, class:^(dev\.onixos\.ios\..*)$
windowrulev2 = bordersize 1, class:^(dev\.onixos\.ios\..*)$
windowrulev2 = idleinhibit fullscreen, class:^(dev\.onixos\.ios\..*)$
windowrulev2 = focusonactivate on, class:^(dev\.onixos\.ios\..*)$
```

### Niri (`~/.config/niri/onix-ios-seamless.kdl`)

```kdl
// Include in ~/.config/niri/config.kdl
window-rule {
    match app-id=r#"^dev\.onixos\.ios\."#
    clip-to-geometry true
    draw-border-with-background false
    default-column-width { proportion 0.5; }
}
```

### Sway (`~/.config/sway/onix-ios-seamless.conf`)

```sway
# Include from ~/.config/sway/config: include ~/.config/sway/onix-ios-seamless.conf
for_window [app_id="^dev\.onixos\.ios\."] border pixel 1, inhibit_idle fullscreen
focus_on_window_activation smart
```

---

## License Firewall Summary

- `onix-ios-window-wl`, `onix-ios-display-ctl`, `onix-ios-launch`, and `docs/wayland-seamless-ux.md` are `Apache-2.0` with **zero** `/nix/store` references to `x86sim` (`GPL-3.0-or-later`) or `qemu-vphone` (`AGPL-3.0`).
- `tools/onix-ios-display-ctl/patches/simfb-multidisplay-resize.patch` is explicitly `GPL-3.0-or-later` and targets upstream `x86sim` (`host/simfb/simfb.c`) strictly out-of-process behind `SIMFB_CTRL_SOCK` and `SFBR` v3 rings.
- Zero proprietary Apple binaries, IPSWs, DMGs, or SDKs exist anywhere in the flake or its build closures.
