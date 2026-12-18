# x86Sim Upstream Source Audit & Pure-Source Nix Packaging

## Executive Summary

An audit of upstream [`x86sim/x86sim`](https://github.com/x86sim/x86sim) at release tag **`v0.9.0`** (`fbcf2e690e50da538c3b9b91f040323312a39983`) and [`Developing-Gamer/agent-sim`](https://github.com/Developing-Gamer/agent-sim) (`9d008cffec2bf52d53fe29aff131636d3b8c2b16`) establishes that:

1. **Upstream `x86sim/x86sim` is 100% open source** (`GPL-3.0-or-later`, with `linux/mtlvk` and `external/metal2vulkan` dual-licensed `GPL-2.0-or-later OR LGPL-3.0-or-later`, `external/dynarmic` `0BSD`, `astcenc` `Apache-2.0`, and `lzfse` `BSD-3-Clause`). There are **no closed-source proprietary components** in the x86Sim codebase, and the upstream AppImage explicitly excludes all Apple simulator runtimes, Xcode SDKs, and macOS host data (`NOTICE`, `build/release/appimage.sh`).
2. **All pure-Linux x86Sim components now build from source inside the Nix sandbox** (`nix/packages/x86sim-source.nix` -> `packages.x86_64-linux.x86sim-from-source`), with **zero Apple SDKs** and **zero prebuilt binaries**:
   - `x86sim-mtlvk`: Linux Metal-to-Vulkan renderer (`bin/mtlvk`)
   - `x86sim-arm64jit`: Dynarmic-based ARM64 JIT/AOT translator (`lib/libarm64jit.so` + `bin/a64hugecopy`)
   - `x86sim-launcher`: 8 Rust host/control binaries (`x86sim-aot`, `x86sim-mcp`, `x86sim-dev`, `x86sim-ax`, `x86sim-serve`, `x86sim-pool`, `x86sim-devapp`, `x86sim-account`)
   - `x86sim-cli-daemons`: Host CLI scripts and Python daemons (`x86sim-fmrelay`, `x86sim-hostnet`, `x86sim-mdnsd`)
3. **Why the wrapped v0.9.0 AppImage (`packages.x86_64-linux.x86sim`) remains intact alongside `x86sim-from-source`**:
   - **Simulator-side Mach-O shims (`host/*/arm64*`)**: All 70 source files (`simfb.c`, `indigohid.c`, `simshim.c`, `metalhostd`, `iosurfaced`, `simaudio`, `simhost`, etc.) are open source under `host/`, and upstream commits 97 compiled Mach-O shims built from those sources. Rebuilding those Mach-O shims from scratch (`make sdks && make mac` via `build/sdk/macos-sdk.py`, `build/sdk/sim-sdk.py`, and `build/mac-build-arm64-shims.sh`) requires downloading Apple's `MacOSX.sdk` from Apple's CDN and deriving `iPhoneSimulator.sdk` from a BYO Apple runtime. Under `onix-darwin`'s Zero-Apple-Binary Policy (`LICENSES/FIREWALL.md`), Nix derivations MUST NEVER fetch Apple SDKs.
   - **Darling fork (`external/darling@b61a7eef`) + `host/arm64host`**: Upstream's Darling fork spans ~500 nested submodules, compiles with a hard-coded `/opt/x86sim/darling` install prefix (`darling` execs `$PREFIX/bin/darlingserver`, `darlingserver` overlays `$PREFIX/libexec/darling`), and installs `bin/darling` setuid-root in system mode. Keeping the wrapped v0.9.0 AppImage preserves immediate out-of-the-box full simulator execution while `x86sim-from-source` provides pure-source Nix derivations for every Linux host binary.

---

## Component-by-Component Provenance Matrix (`x86sim/x86sim` v0.9.0)

| Component | Upstream Path / Submodule | License | Nix Source Build | Notes |
| --- | --- | --- | --- | --- |
| `mtlvk` | `linux/mtlvk/` + `external/metal2vulkan@633ffbad` | `GPL-2.0-or-later OR LGPL-3.0-or-later` | `packages.x86_64-linux.x86sim-mtlvk` | Pure Rust + `metal2vulkan-runtime` on Vulkan (`VKMTL` protocol); zero git deps in `Cargo.lock` |
| `arm64jit` | `linux/arm64jit/` + `external/dynarmic@53ad953b` + `third_party/{astcenc,lzfse}` | `GPL-3.0-or-later` (`0BSD`, `Apache-2.0`, `BSD-3-Clause`) | `packages.x86_64-linux.x86sim-arm64jit` | C++20/C/ASM CMake/Ninja build producing `libarm64jit.so` and `a64hugecopy` |
| `launcher` | `tools/launcher/` (`x86sim-core` + `x86sim-hubapi`) | `GPL-3.0-or-later` | `packages.x86_64-linux.x86sim-launcher` | Pure Rust workspace building all 8 binaries (`x86sim-{aot,mcp,dev,ax,serve,pool,devapp,account}`); static libopus & openh264 from source |
| `cli` & host daemons | `cli/`, `linux/{fmrelay,hostnet,mdnsd}`, `tools/{debug,runtime,devicetypes,devicemodels}` | `GPL-3.0-or-later` | `packages.x86_64-linux.x86sim-cli-daemons` | Bash + Python host tooling; syntax-verified at build time; zero `host/` Mach-O files copied |
| `darling` + `arm64host` | `external/darling@b61a7eef` + `host/arm64host/` | `GPL-3.0` (mixed `APSL-2.0`/`BSD`/`MIT` upstream subcomponents) | Delegated to wrapped `x86sim` v0.9.0 AppImage | ~500 submodules; fixed `/opt/x86sim/darling` prefix + setuid-root system mode |
| Simulator Mach-O shims | `host/{simfb,indigohid,simshim,metalhostd,iosurfaced,simaudio,simhost,...}` | `GPL-3.0-or-later` (70 source files) | Delegated to wrapped `x86sim` v0.9.0 AppImage | Rebuild requires Apple `MacOSX.sdk` + `iPhoneSimulator.sdk` (`make sdks`), blocked by `LICENSES/FIREWALL.md` |
| Third-party AppImage tools | `ipsw` (`MIT`), `7zz` (`LGPL-2.1+unRAR`), `rcodesign` (`MPL-2.0`), `dnspython` (`ISC`), `WebInspectorUI` (`BSD-2/MIT`), `lavapipe` (`MIT`) | Per-tool OSI licenses | NixOS provides `pkgs.mesa` Lavapipe via `metal2vulkan-env` | Full runtime bundle preserved in wrapped `x86sim` v0.9.0 AppImage |

---

## `metal2vulkan` Fork Lineage & Convergence Notes

Both `vphone` (`reims-vgpu`) and `x86sim` (`linux/mtlvk`) build on the `steelbrain/metal2vulkan` (`GPL-2.0-or-later OR LGPL-3.0-or-later`) codebase:

- **Canonical shared `onix-darwin` `metal2vulkan`**: `nix/packages/metal2vulkan.nix` pins `YahiaAngelo/metal2vulkan@6adfad109541dcfe2a103569eabdfb34bc7c4cf0` (verified with the full `metal2vulkan-air` unit test suite and required by `YahiaAngelo/reims-vgpu@3b74486d`), and provides the shared Apache-2.0 `metal2vulkan-probe`, `metal2vulkan-env`, `vulkanIcdProbeShell`, and `lib/metal2vulkan.ncl` capability contract converged across `vphone`, `xnulinux`, and `x86sim`.
- **`x86sim/x86sim` v0.9.0 submodule `external/metal2vulkan`**: Pins `x86sim/metal2vulkan@633ffbad4ec5a3c7e9156a8b911c5cdd4d9d3569` (9 days newer on the `x86sim` branch), which introduces a `Result`-returning `RenderCommandEncoder::set_viewport` API and viewport depth-range clamping outside `[0, 1]` used directly by `linux/mtlvk/src/conn.rs`. Accordingly, `x86sim-mtlvk` compiles against its pinned `x86sim/metal2vulkan@633ffbad` crate while sharing `onix-darwin`'s unified `metal2vulkan-env`, `metal2vulkan-probe`, `vulkanIcdProbeShell`, and `passthru.metal2vulkan` convergence layer.

---

## `Developing-Gamer/agent-sim` Audit (`patches/x86sim/`)

Inspection of `Developing-Gamer/agent-sim` confirms that its legacy `patches/x86sim/` directory (`GPL-3.0-or-later`) contained three patches targeting `x86sim <= v0.8.0`:

1. `0001-guest-stacks-of-new-threads.patch` — superseded in `x86sim` v0.8.1 (`linux/arm64jit/handlers.cpp` `g_stacks` rewrite)
2. `0002-keep-the-fault-handler-after-guest-sigaction.patch` — merged in `x86sim` commit `6433b48` (included in v0.8.1+)
3. `0003-release-unused-reservation-tails.patch` — merged in `x86sim` v0.7.0+

Because `onix-darwin` targets `x86sim` **v0.9.0** (which already incorporates all three fixes upstream), stripping `patches/x86sim` and `scripts/patch-x86sim.sh` from Apache-2.0 `agent-sim` in `nix/packages/x86sim.nix` both preserves strict license isolation (`Apache-2.0` vs `GPL-3.0-or-later`) and retains 100% behavioral parity with upstream `agent-sim`.
