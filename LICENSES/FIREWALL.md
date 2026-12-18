# License Firewall & Zero-Apple-Binary Policy

## Hard Rules

1. **Zero Proprietary Apple Binaries**: This repository, its Nix flake outputs, `/nix/store/` closures, and CI artifacts MUST NEVER contain or fetch Apple IPSWs, DMGs, IPAs, SDKs (`iPhoneOS*.sdk`, `MacOSX*.sdk`), `kernelcache*`, SPTM/TXM firmware, or trustcaches. All operator BYO Apple assets live strictly at runtime in `${XDG_DATA_HOME:-$HOME/.local/share}/onix-darwin/vault/` (or `/var/lib/onix-darwin/vault/`).
2. **Strict Copyleft / APSL Process Isolation**: Never statically or dynamically link incompatible licenses (`Apache-2.0`, `APSL-2.0`, `GPL-2.0-only`, `GPL-3.0-or-later`, `AGPL-3.0-or-later`) into one binary. Every cross-tier boundary MUST cross an OS process, Unix/vsock/QMP socket, shared-memory ring (`SFBR`), or kernel ABI boundary.
3. **Hard Block on Unlicensed Upstreams**: Repositories lacking an explicit OSI license (`vinitjogani/runway`, `oosexgang/xnu-opencore`) MUST NOT be vendored, mirrored, or added as flake inputs until upstream commits an OSI license.

## Component Matrix

| Component | Effective License | Isolation Boundary |
| --- | --- | --- |
| `onix-darwin` core (`lib/`, `nix/`, `bridges/`, `control/`) | `Apache-2.0` | Native core; IPC/CLI only to all copyleft/APSL backends |
| `Developing-Gamer/agent-sim` (`patches/x86sim/*.patch` stripped) | `Apache-2.0` | Rust workspace / CLI / MCP |
| `oosexgang/hakios-xnu-kernel` (`tools/`, `components/metal/plugin/`) | `MIT` | Separate CLI / fake-GPU test binary |
| `oosexgang/hakios-xnu-kernel` (`fs/apfs/`, `arch/arm64/boot/`) | `APSL-2.0` | Separate CLI (`apfs-tool`, `apfs-wtest`) & UEFI `loader.efi` — never linked with GPL |
| `AFK-surf/xnulinux` `xnu.ko` | `APSL-2.0` | Separate out-of-tree `.ko` calling only `fki_*` ABI |
| `AFK-surf/xnulinux` `fki.ko`, `xnudrmd`, `xnulinux-tools` | `GPL-2.0-only` | Separate `.ko` / daemon / CLI |
| `sgan81/apfs-fuse` | `GPL-2.0-or-later` | Separate FUSE CLI process |
| `alpersamur3/qemu-sptm` & `imxieyi/Kernarium` | `GPL-2.0-or-later` | Separate QEMU / macOS / iOS carrier binaries (zero AGPL) |
| `steelbrain/metal2vulkan` & `reims-vgpu` | `GPL-2.0-or-later OR LGPL-3.0-or-later` | Shared Vulkan translation across `vphone`, `xnulinux`, `x86sim` |
| `x86sim/x86sim` | `GPL-3.0-or-later` | Out-of-process behind `simfb` shm ring + `simhid.sock` + CLI |
| `YahiaAngelo/qemu-vphone` (`-M vresearch101`) | `AGPL-3.0-or-later / GPL-3.0` | Strictly out-of-process behind QMP / `AF_VSOCK` / display socket; AGPL Sec. 13 applies to any networked multi-user deployment |
| `vinitjogani/runway`, `oosexgang/xnu-opencore` | `UNLICENSED (BLOCKED)` | Excluded until upstream commits an OSI license |
