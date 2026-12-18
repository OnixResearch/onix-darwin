# onix-darwin

Unified, zero-proprietary-Apple-binary interoperability Nix flake for running iOS, iPadOS, and Darwin apps seamlessly on Linux Wayland desktops (and running OnixOS Linux on Apple Silicon).

## Quickstart (Seamless Wayland iOS/iPadOS App)

```bash
# Open an iPadOS/iOS app as a native Wayland window (seamless by default: zero SDL2/X11, PipeWire audio, live zero-restart arbitrary-WxH UIKit reflow; pass --no-seamless to opt out)
nix run 'github:OnixResearch/onix-darwin#onix-ios' -- open Settings

# Opt-in dynamic portrait <-> landscape rotation on window resize (or press Ctrl+Shift+R anytime)
nix run 'github:OnixResearch/onix-darwin#onix-ios' -- open Settings --auto-orientation

# Sync installed iOS/iPadOS apps into native Linux .desktop launcher entries
nix run 'github:OnixResearch/onix-darwin#onix-ios' -- sync-apps
```

> **Zero Apple Binaries**: This repository and its `/nix/store` closures contain **zero** Apple IPSWs, DMGs, IPAs, SDKs, or simulator runtimes. Any operator BYO Apple assets stay strictly at runtime outside `/nix/store`.

## Unified Architecture

- **Pure Native Wayland Window Client (`onix-ios-window-wl`, `Apache-2.0`)**: Zero SDL2, zero X11 — direct `SFBR` v3 zero-copy shared-memory rings and `zwp_linux_dmabuf_v1` GPU-to-GPU frames, `wp-fractional-scale-v1` HiDPI, `wp-viewporter` zero-stretch aspect-fit with exact pointer/touch remapping, `zwp-text-input-v3` IME, `wl_data_device` clipboard/DnD, `zxdg-decoration-manager-v1` SSD, `xdg-toplevel-icon-v1`, App-Only Curtain (hiding SpringBoard), and `XDG_TOPLEVEL_STATE_SUSPENDED` zero-CPU idle.
- **Seamless Launcher, Daemon & Tooling (`Apache-2.0`)**:
  - `onix-ios` & `onix-iosd` — unified per-app launcher, `.desktop` generator, PipeWire audio bridge, and idle lifecycle daemon.
  - `onix-ios-display-ctl` — out-of-process display reflow controller & clean-room pure-Linux `build-simfb` toolchain.
  - `onix-ios-catalog` — pure-Linux zero-Mac arm64 iOS Simulator `.app` builder (`scaffold-c-gui` / `build-app`).
  - `onix-ios-direct-exec` — Layer B direct arm64 Mach-O execution under Darling + `arm64jit` + `dyld_sim` (zero SpringBoard).
  - `onix-ios-mcp` & `agent-sim` — unified CLI/MCP automation and `onix-apple-vault` BYO asset verifier.
- **Pluggable Execution Backends (strictly isolated out-of-process)**:
  - `x86sim` (`GPL-3.0-or-later`, `x86_64-linux`): iOS/iPadOS/tvOS/watchOS/visionOS arm64 simulator runtime on Linux (no Mac, no Apple ID).
  - `vphone` (`AGPL-3.0-or-later / GPL-3.0`, `x86_64-linux` & `aarch64-linux`): QEMU `-M vresearch101` + `reims-vgpu` + `metal2vulkan` full GPU-accelerated iOS VM on Linux Vulkan.
  - `xnulinux` (`GPL-2.0-only` `fki.ko`/`xnudrmd` + `APSL-2.0` `xnu.ko`, `aarch64-linux`): native EL1 hosted XNU alongside Linux.
  - `hakios` (`MIT` + `APSL-2.0`, `aarch64-linux`): open-source XNU 12377, rootless R/W APFS tools, `loader.efi`, and Adreno `hakios-metal`.
  - `qemu-sptm` (`GPL-2.0-or-later`, Linux): lightweight non-AGPL PureDarwin / SPTM kernel CI.
  - `remote-mac` (`Apache-2.0`, `aarch64-darwin`): single-window `ScreenCaptureKit` + `CGEvent` streaming from an Apple Silicon Mac.
  - `kernarium` (`GPL-2.0-or-later`, `aarch64-darwin` + Linux): reverse Linux 6.18 + 4 KiB EROFS execution on macOS and iOS (zero-`vm_remap` `libvmlinux.dylib` + DER entitlements).

## Declarative NixOS & Home Manager Modules

```nix
# NixOS
services.onix-ios = {
  enable = true;
  seamlessWayland.enable = true;
};

# Home Manager (Hyprland / Niri / Sway rules + WirePlumber + onix-iosd.service)
programs.onix-ios = {
  enable = true;
  seamlessWayland.enable = true;
};
```

## Documentation & Licensing

- [docs/wayland-seamless-ux.md](docs/wayland-seamless-ux.md) — Seamless Wayland architecture, compositor snippets (Hyprland, Niri, Sway), and display reflow guide
- [docs/layer-b-native-execution.md](docs/layer-b-native-execution.md) — Layer B direct arm64 Mach-O execution on Linux
- [docs/bidirectional-apple-interop.md](docs/bidirectional-apple-interop.md) — Full cross-OS architecture (`x86sim`, `vphone`, `xnulinux`, `hakios`, `kernarium`)
- [LICENSES/FIREWALL.md](LICENSES/FIREWALL.md) — Strict License Firewall & zero-Apple-binary invariants (core is `Apache-2.0`; standalone upstream `simfb` patch is `GPL-3.0-or-later`)
