# Bidirectional Apple <-> OnixOS Interoperability

OnixOS supports structured, fail-closed bidirectional interoperability between **Linux / OnixOS** and **Apple XNU (macOS / iOS / PureDarwin)** without introducing new top-level `MachineClass` variants, shipping proprietary Apple binaries, or blurring security and licensing boundaries.

Instead of proliferating machine classes, interoperability attaches typed optional sub-records to existing machine classes (`'nixos`, `'apple_silicon`, `'onixos`, `'darwin`), lowers them through dedicated Nix assembly adapters into JSON-safe public manifests and runtime descriptors, and validates host prerequisites in pure Rust CLI preflight checks (`onix doctor`).

---

## 1. Upstream Repository Landscape (All Six Evaluated Projects)

Six upstream repositories were audited directly from source and classified into **supported interop tracks** vs. **reference-only non-targets**:

| Repository | Direction | Execution Boundary | OnixOS Track | Upstream License | Status in OnixOS |
| --- | --- | --- | --- | --- | --- |
| [`AFK-surf/xnulinux`](https://github.com/AFK-surf/xnulinux) | PureDarwin / macOS 27 on ARM64 Linux | In-kernel XNU (`xnu-12377.121.6`) at **EL1** via `fki.ko` + `xnu.ko` (no hypervisor) | `Machine.xnulinux` -> `xnulinuxArtifacts` | `fki.ko`/`xnudrmd` `GPL-2.0-only`, `xnu.ko`/XNU `APSL-2.0`, Darwin Venus `MIT`, Metal plugin `GPL-2.0-or-later` | **Supported** (PureDarwin CI-admissible; `apple_macos` BYO only) |
| [`jprx/qemu-sptm`](https://github.com/jprx/qemu-sptm) & [`alpersamur3/qemu-sptm`](https://github.com/alpersamur3/qemu-sptm) | iOS / watchOS / tvOS / visionOS / macOS / PureDarwin on Linux | Full-system ARM64 **TCG** emulating SPTM, TXM, SPRR/GXF (`GL0`–`GL2`), MIE/MTE, AIC v1–v3 | `Machine.darwin_vm` -> `darwinVmArtifacts` | `GPL-2.0-or-later` (QEMU v11.1.0 base) | **Supported** (non-physical TCG lab & PureDarwin boot-proof rail; Linux `pvg=reims` blocked) |
| [`sgan81/apfs-fuse`](https://github.com/sgan81/apfs-fuse) | Read-only APFS / UDIF DMG mounting on Linux | Userspace FUSE3/FUSE2 driver + `apfsutil`/`apfs-dump*` | `nix/apfs-fuse.nix` (`apfsToolingMetadata`, `mkApfsFuse`, `resolveApfsFuse`) | `GPL-2.0` (with Apple `lzfse` submodule) | **Supported** (host build/inspection tool) |
| [`imxieyi/Kernarium`](https://github.com/imxieyi/Kernarium) | Linux 6.18 LTS on iOS 26+ / macOS 27+ | Native ARM64 User-Mode Linux kernel (`libuml_emulator.a`) + userspace interpreter / optional JIT | `Machine.kernarium` (`guest_kind = 'linux_uml`) -> `kernariumPayloads` | `GPL-2.0-or-later` | **Supported** (payload manifest, Jetsam budget & Xcode/sideload handoff) |
| [`Andarium`](https://github.com/imxieyi/Kernarium/tree/main/Andarium) | Android 17 (LineageOS 24) on iOS 26+ | Kernarium runtime with 4 KiB Android kernel + LineageOS 24 rootfs | `Machine.kernarium` (`guest_kind = 'andarium_android`) -> `kernariumPayloads` | `GPL-2.0-or-later` + Android overlay `Apache-2.0` | **Supported** (sideloaded/local Xcode payload handoff; App Store rejected) |
| [`dipa-studio/ios-sweet`](https://github.com/dipa-studio/ios-sweet) | iOS 16.7.16 on Redmi Note 10 Pro (`sweet`, Qualcomm SM7150) | Bare-metal `fastboot boot` shim -> patched XNU (`xnu-8796`, 69 patches) | **None (Reference Only)** | `MIT` (shim/scripts), `APSL-2.0` (XNU patches) | **Explicit Non-Target** (hardware bring-up reference only) |

---

## 2. Five-Layer Architecture & Flake Output Families

```mermaid
flowchart TD
  Inv["Inventory (.ncl)\nlib/inventory.ncl + lib/{xnulinux,darwin-vm,kernarium}.ncl"]

  Inv --> XnuHost["aarch64-linux host\n(class: 'nixos | 'apple_silicon | 'onixos)\nMachine.xnulinux"]
  Inv --> VmHost["x86_64-linux / aarch64-linux host\n(class: 'nixos | 'apple_silicon | 'onixos)\nMachine.darwin_vm"]
  Inv --> AppleHost["aarch64-darwin host\n(class: 'darwin)\nMachine.kernarium"]

  XnuHost --> XnuLow["nix/xnulinux.nix\nflakeAssemblyAdapters.xnulinux\n-> xnulinuxArtifacts.<name>"]
  VmHost --> VmLow["nix/darwin-vm.nix + nix/apfs-fuse.nix\nflakeAssemblyAdapters.darwin-vm\n-> darwinVmArtifacts.<name>"]
  AppleHost --> KernLow["nix/kernarium.nix\nflakeAssemblyAdapters.kernarium\n-> kernariumPayloads.<name>"]

  Inv --> Doctor["Rust CLI Pure Domain\ncli/src/pure_domains/apple_interop.rs\n-> onix doctor preflight"]
```

- **Nickel contracts (`Apache-2.0`)**: `lib/xnulinux.ncl`, `lib/darwin-vm.ncl`, and `lib/kernarium.ncl`, attached to `Machine` and `MachineOverride` in `lib/inventory.ncl` and re-exported under `onix.xnulinux`, `onix.darwin_vm`, and `onix.kernarium` in `lib/onix.ncl`.
- **Nix lowering (`Apache-2.0`)**: `nix/apfs-fuse.nix`, `nix/xnulinux.nix`, `nix/darwin-vm.nix`, and `nix/kernarium.nix`, registered in `nix/lib.nix` under `flakeAssemblyAdapters` (`xnulinux`, `darwin-vm`, `kernarium`) and emitted by `mkFlake`:
  - `xnulinuxArtifacts.<machine>`: `{ manifest, kernelParams, hostConfigText, nixosModule, support }` (`schema = "onix-xnulinux-artifact-manifest-v1"`, optional `mkFlake` arg `xnulinuxSupport`)
  - `darwinVmArtifacts.<machine>`: `{ manifest, qemuArgs, bootProofTemplate, support }` (`schema = "onix-darwin-vm-artifact-manifest-v1"` and `"onixos-darwin-vm-boot-proof-v1"`, optional `mkFlake` arg `darwinVmSupport`)
  - `kernariumPayloads.<machine>`: `{ manifest, budgetPlan, handoffPlan, support }` (`schema = "onix-kernarium-payload-v1"`, optional `mkFlake` arg `kernariumSupport`)
- **Public manifest guard**: Every lowering module runs `assertPublicManifest` fail-closed, rejecting any derivation (`outPath` / `type = "derivation"`), `/nix/store/` string, or secret-like field name/value.
- **Rust CLI (`AGPL-3.0-or-later`)**: `cli/src/pure_domains/apple_interop.rs` mirrors every contract invariant 1:1 and feeds structured `AppleInteropPreflightReport` / `AppleInteropBlocker` diagnostics into `onix doctor` with zero ambient network or device side effects.

---

## 3. Inventory Examples

A complete four-machine validated inventory is shipped at `examples/bidirectional-apple-interop.ncl` (validate with `nickel eval examples/bidirectional-apple-interop.ncl >/dev/null`).

### 3.1 Multi-Track OSS / Sideload Inventory

```nickel
let onix = import "lib/onix.ncl" in
{
  machines = {
    spark-xnu = {
      name = "spark-xnu",
      system = "aarch64-linux",
      class = 'nixos,
      xnulinux = {
        mode = 'puredarwin,
        isolation_boundary = 'dedicated_physical,
        cpus = 4,
        memory_mib = 7900,
        vm16k = true,
        gpu = 'virgl_host,
        carveout = {
          base_addr = "0x200000000",
          size_mib = 8192,
          linux_mem_mib = 8192,
        },
      },
    },

    ios-lab = {
      name = "ios-lab",
      system = "x86_64-linux",
      class = 'nixos,
      darwin_vm = {
        machine = 'vresearch,
        guest_os = 'puredarwin,
        cpus = 2,
        memory_mib = 4096,
        sptm_enabled = true,
        pvg = 'off,
        headless = true,
        apfs_tooling = true,
      },
    },

    iphone-linux = {
      name = "iphone-linux",
      system = "aarch64-darwin",
      class = 'darwin,
      kernarium = {
        guest_kind = 'linux_uml,
        host_platform = 'ios_device,
        guest_arch = 'aarch64,
        execution_mode = 'jit_optional,
        memory_mib = 2048,
        cpus = 4,
        distribution = {
          method = 'sideload_altstore,
          increased_memory_limit = true,
        },
      },
    },

    ipad-android = {
      name = "ipad-android",
      system = "aarch64-darwin",
      class = 'darwin,
      kernarium = {
        guest_kind = 'andarium_android,
        host_platform = 'ios_device,
        guest_arch = 'aarch64,
        execution_mode = 'interpreter,
        memory_mib = 4096,
        cpus = 6,
        distribution = {
          method = 'sideload_sidestore,
          increased_memory_limit = true,
        },
      },
    },
  },
  instances = {},
} | onix.inventory.Inventory
```

### 3.2 Operator BYO Apple Modes (`apple_macos` and `ios`)

Proprietary Apple OSes require explicit operator-local references (never `/nix/store/` paths or secret strings) and 64-lowercase-hex SHA-256 kernelcache pins:

```nickel
# xnulinux BYO macOS 27 inside an outer VM (e.g. krunkit)
krun-mac-host = {
  name = "krun-mac-host",
  system = "aarch64-linux",
  class = 'nixos,
  xnulinux = {
    mode = 'apple_macos,
    isolation_boundary = 'dedicated_vm,
    cpus = 2,
    memory_mib = 7900,
    gpu = 'virtio_venus,
    apple_byo = {
      kit_version = "macos-27.2-26B123",
      kc_sha256 = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
      disk_ref = "file:///var/lib/xnulinux/mac.img",
      trustcache_ref = "file:///var/lib/xnulinux/trustcache-mac.bin",
    },
  },
}

# qemu-sptm BYO iOS research VM on Linux
ios-research-vm = {
  name = "ios-research-vm",
  system = "aarch64-linux",
  class = 'nixos,
  darwin_vm = {
    machine = 'vresearch,
    guest_os = 'ios,
    cpus = 4,
    memory_mib = 8192,
    sptm_enabled = true,
    pvg = 'stub,
    artifacts = {
      bootkc_ref = "file:///var/lib/darwin-vm/ios26/bootkc",
      bootkc_sha256 = "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789",
      dtree_ref = "file:///var/lib/darwin-vm/ios26/vresearch101ap.dtree",
      sptm_ref = "file:///var/lib/darwin-vm/ios26/sptm.im4p",
      txm_ref = "file:///var/lib/darwin-vm/ios26/txm.im4p",
      trustcache_ref = "file:///var/lib/darwin-vm/ios26/ramdisk.tc",
      root_disk_ref = "file:///var/lib/darwin-vm/ios26/root.img",
    },
  },
}
```

---

## 4. Track Deep-Dives

### 4.1 `xnulinux` (`AFK-surf/xnulinux`): EL1 Security & Host Preflight

`xnulinux` builds open-source XNU (`xnu-12377.121.6`) with a `LINUX64` machine layer and loads it directly into a stock ARM64 Linux kernel via two strictly license-separated kernel modules:
- **`fki.ko` (`GPL-2.0-only`)**: Foreign Kernel Interface v5 (`fki.h` carries `WITH Linux-syscall-note`) providing physically contiguous DRAM carve-outs, pinned Linux kthreads per hosted CPU, fault/exception forwarding, IPIs, byte channels (`/dev/xnu-chan0`, `/dev/xnu-chan1`), and hostcalls (`/dev/xnu-hostcall`).
- **`xnu.ko` (`APSL-2.0`, `MODULE_LICENSE("Proprietary")`)**: Loads and runs XNU without including Linux kernel headers beyond the module ABI, calling Linux solely via `fki_*`.

#### Mandatory EL1 Security Boundary
Because hosted XNU executes at **EL1 inside Linux** (no hardware hypervisor), **a compromised Darwin/macOS guest owns the host Linux kernel**. Linux users, namespaces, cgroups, and containers are **not** tenant boundaries.
- `isolation_boundary` is **mandatory** (no default) and admits only `'dedicated_vm` (e.g. `krunkit` or an OnixOS microVM with PAC passthrough) or `'dedicated_physical` (single-tenant ARM64 hardware such as DGX Spark GB10).
- Multi-tenant shared Linux hosts are rejected fail-closed.

#### Host Kernel & Hardware Preflight (`onix doctor` + `nix/xnulinux.nix`)
1. **Architecture & Class**: `system = "aarch64-linux"` and `class` in `'nixos | 'apple_silicon | 'onixos`.
2. **ARMv8.3 Pointer Authentication (`FEAT_PAuth`)**: Required by XNU (`paca`/`pacg` in `/proc/cpuinfo`).
3. **4 KiB Host Page Granule**: Host Linux must run 4 KiB pages (`getconf PAGESIZE == 4096`); `vm16k = true` (default) maps 16 KiB XNU VM pages over 4 KiB host pages (`PAGE_RATIO = 4`).
4. **Linux at EL1 (`kvm-arm.mode=nvhe`)**: On bare metal, `fki.ko` refuses VHE EL2. `nix/xnulinux.nix` emits `boot.kernelParams`:
   - `kvm-arm.mode=nvhe`
   - `nokaslr`
   - `mem=<carveout.linux_mem_mib>M`
   - `log_buf_len=4M`
5. **Non-Overlapping Static DRAM Carve-Out**: `carveout.base_addr` (`0x`-prefixed hex, default `"0x200000000"`), `carveout.size_mib` (`2048..65536`), and `memory_mib <= carveout.size_mib` (`1024..65536`).
6. **GPU Bridge (`gpu`)**:
   - `'off`: Mesa lavapipe CPU fallback.
   - `'virtio_venus`: `Metal -> metal2vulkan -> Mesa Venus (libxnudrm) -> XnuDrm -> FKI hostcall 830 -> xnudrmd -> virtio-gpu Venus` (e.g. inside `krunkit`).
   - `'virgl_host`: bare-metal host Vulkan via `xnudrmd_virgl.c` / `virglrenderer 1.2.0` Venus (proven on bare-metal NVIDIA DGX Spark GB10).
7. **Guest Modes & Weakened Security Disclosure**:
   - `'puredarwin` (default): 100% OSS (`kc-free.bin` + HFS+ disk, zero Apple binaries; uses interim unaudited `libcorecrypto`). `apple_byo` is forbidden.
   - `'apple_macos`: Operator-supplied `apple_byo` (`kit_version`, 64-hex `kc_sha256` matching `link.sh` / `kit.json`, local `disk_ref`, local `trustcache_ref`). Current `xnulinux` macOS mode unseals SSV (merging OS cryptex into System), passes `amfi_get_out_of_my_way=1`, relaxes SIP, and resets an ephemeral keystore every boot.

---

### 4.2 `qemu-sptm` (`jprx/qemu-sptm` & `alpersamur3/qemu-sptm`): `-M darwin` vs `-M vresearch`

`Machine.darwin_vm` targets full-system ARM64 **TCG** emulation on `x86_64-linux` or `aarch64-linux` hosts (`class` in `'nixos | 'apple_silicon | 'onixos`), lowering into `qemu-system-aarch64 -accel tcg` command lines and `onixos-darwin-vm-boot-proof-v1` non-physical proof templates.

| Aspect | `machine = 'darwin` (`jprx/qemu-sptm`) | `machine = 'vresearch` (`alpersamur3/qemu-sptm`) |
| --- | --- | --- |
| Platform model | Apple Silicon / iPhone SoC with 1 in-memory `AppleImage4.kext` ignition patch | Apple `VResearch1` / `vphone600ap` Private Cloud Compute research VM (EL1/GL1 SPTM, HVC PSCI, `vmapple` MMIO) |
| vCPUs | **Single-core only** (`cpus == 1` enforced fail-closed) | SMP `1..8` |
| `AppleParavirtGPU` (`pvg`) | **Unsupported** (`pvg == 'off` enforced fail-closed) | `'off` (`pvg=off`) or `'stub` (`pvg=on`, display-only FIFO stub) |
| `pvg = 'reims` (`reims-vgpu`) | Rejected | **Rejected on Linux hosts** (see blocker below) |
| SPTM / TXM | Optional (`sptm_enabled = true/false`) | Enabled by default (`sptm_ref` & `txm_ref` required when `artifacts` supplied and `sptm_enabled = true`) |

#### Why `pvg = 'reims` Is Blocked on Linux Hosts
In `alpersamur3/qemu-sptm`, `vresearch_pvg_reims.c` forwards `AppleParavirtGPU` and `iosurface-mapper` to `reims-vgpu` (Vulkan) using `qemu_win_ram_section()`—a **Windows pagefile section handle ABI** that also blocks teardown and migration. Until upstream implements Linux shared-memory support, OnixOS rejects `pvg = 'reims` across Nickel (`DarwinVmRequiresLinuxHost`), Nix (`validateDarwinVmHost`), and Rust CLI (`validate_darwin_vm`). Use `pvg = 'off` (headless default) or `pvg = 'stub` on Linux.

#### Non-Physical Proof Boundary (`onixos-darwin-vm-boot-proof-v1`)
`buildDarwinVmArtifacts` emits `bootProofTemplate` with:
- `support.row_id = "onixos-darwin-vm-boot-proof"`
- `support.scope = "darwin-tcg-vm-boot-proof"`
- `support.admitted = (guest_os == "puredarwin")` (only PureDarwin is CI-admissible; proprietary Apple OSes remain `admitted = false` opt-in local labs)
- `support.deploy_supported = false`, `support.activation_supported = false`, `support.physical_supported = false`

---

### 4.3 `apfs-fuse` (`sgan81/apfs-fuse`): Read-Only APFS / DMG Host Tooling

`nix/apfs-fuse.nix` provides `apfsToolingMetadata`, `mkApfsFuse` (CMake + `-DUSE_FUSE3=ON` + `zlib`/`bzip2`/`attr`/`openssl`), and `resolveApfsFuse` for Linux hosts (`GPL-2.0`, external Nix tool—never vendored into `lib/` or `nix/`).

- **Verified capabilities (`onix-apfs-tooling-v1`)**: Read-only access to APFS containers, multi-volume selection, snapshots, sealed volumes, GPT partition images, Fusion drives, FileVault software encryption, and direct UDIF DMG mounting.
- **Source-verified compression parity**: Although upstream's `README.md` still lists LZFSE under Limitations, `ApfsLib/Util.cpp`, `ApfsLib/DeviceDMG.cpp`, and `ApfsLib/Decmpfs.cpp` link Apple's `lzfse` submodule and implement **`DecompressLZVN`**, **`DecompressLZFSE`**, and **`DecompressLZBITMAP`**—enabling Linux-side IPSW/DMG extraction (`apfs-fuse`, `apfsutil`, `apfs-dump`, `apfs-dump-quick`).
- **Explicit limitations**: Read-only only; cannot decrypt Apple T2 or Apple Silicon hardware-encrypted internal SSDs; does not automatically resolve APFS firmlinks.

---

### 4.4 `Kernarium` & `Andarium` (`imxieyi/Kernarium`): Linux 6.18 & Android 17 on iOS / macOS

`Machine.kernarium` attaches to `class = 'darwin`, `system = "aarch64-darwin"` hosts to model:
- **`guest_kind = 'linux_uml`**: Native ARM64 User-Mode Linux 6.18 LTS kernel (`libuml_emulator.a`) running inside an iOS 26+ or macOS 27+ app process, giving real Linux kernel namespaces, cgroups, SELinux, loop/FUSE, and ext4/erofs/xfs with userspace executed via threaded interpreter or optional JIT (`'aarch64`, `'armv7l`, or `'x86_64` via macOS FEXCore JIT).
- **`guest_kind = 'andarium_android`**: LineageOS 24 / Android 17 atop Kernarium with a dedicated 4 KiB Android kernel (`guest_arch = 'aarch64` required).

#### Enforced Runtime & Memory Invariants
1. **Page geometry**: `guest_page_size_kib` MUST be `4` (Kernarium maps 4 KiB guest pages inside 16 KiB Apple host pages via a 128 TiB sparse software-MMU task range).
2. **Memory granularity & ceilings**:
   - `memory_mib` MUST be a multiple of **64 MiB** (`guest_memory_admitted` invariant).
   - **iOS devices / simulators (`'ios_device`, `'ios_simulator`)**: `512..9152 MiB` ceiling (inside a 14 GiB signed process envelope, single guest per process).
   - **macOS ARM64 (`'macos_arm64`)**: `512..65536 MiB`.
3. **vCPUs**: `1..8` (`application_vcpu_limit`).
4. **Jetsam GPU/RAM Budgeting**: `kernariumBudgetPlan` records `gpu_budget_floor_mib = 352`, reflecting Kernarium's active iOS memory-pressure reservation formula:
   $$B = \max(L - A - G - E - S,\; 352\text{ MiB})$$
   and emits requested iOS entitlements (`com.apple.developer.kernel.increased-memory-limit` and optional `com.apple.developer.kernel.extended-virtual-addressing`).
5. **Graphics**: Vulkan 1.4 via KosmicKrisp (-> Metal 4), OpenGL 4.6 / GLES 3.2 via Zink, and H.264/HEVC/VP9 via Apple VideoToolbox (`metal4_required = true` requires A14+ / Apple Silicon).
6. **ABI Fingerprint**: Optional 16-lowercase-hex `abi_fingerprint` pins the 64-bit SHA-256 prefix from Kernarium's `kernel/common/abi/identity.env` so OnixOS payloads match accepted prebuilt kernel bundles without invoking Kbuild inside Xcode.
7. **App Store Rejection & Sideloading**:
   - Apple removed Andarium from the App Store under **App Review Guidelines 2.5.2 and 1.1** ("allows users to replicate Android operating systems on iOS platforms").
   - OnixOS therefore **rejects `distribution.method = 'app_store` fail-closed**.
   - Valid methods are `'sideload_altstore`, `'sideload_sidestore`, `'xcode_local` (on iOS, free Apple IDs carry a 7-day signing expiry; optional JIT requires StikDebug attachment when `execution_mode = 'jit_optional`), and `'macos_native` / `'xcode_local` on `'macos_arm64`.
   - OnixOS emits payload manifests and handoff descriptors only—it never invokes Xcode signing or IPA packaging during core evaluation.

---

### 4.5 `ios-sweet` (`dipa-studio/ios-sweet`): Reference-Only Non-Target

`dipa-studio/ios-sweet` boots patched XNU `xnu-8796` (iOS 16.7.16, 69 patches) on a single Qualcomm SM7150 phone (Redmi Note 10 Pro, `sweet`) via a non-permanent `fastboot boot` shim and an HFS+ root flashed destructively into Android `userdata`.

It is **explicitly NOT an OnixOS target** (no Nickel contract, no Nix lowering, no CLI target) because:
- Single legacy SoC (`sweet`) with no GPU driver (CPU-copied framebuffer ~20–30 fps), no Wi-Fi/Bluetooth/cellular/audio/camera/SEP, 4–5 minute boot;
- Destructive `userdata` flashing, AMFI/sandbox disabled, proprietary iPhone X (`iPhone10,3`) IPSW required, and macOS CI runner required to compile XNU.

OnixOS references `ios-sweet` solely as a hardware bring-up study and as practical proof of `sgan81/apfs-fuse`'s Linux-side LZFSE/LZBITMAP extraction workflow (`tools/mkiosroot.sh`).

---

## 5. Flake Packages, Host Wiring, & Verification Rails

Linux (`x86_64-linux`, `aarch64-linux`) and Apple Silicon macOS (`aarch64-darwin`) hosts expose sandbox-built Nix packages, NixOS host wiring, and verification checks across all four interop tracks (zero proprietary Apple binaries):

| Flake Output | Target Systems | Backing Module | What It Builds / Verifies |
| --- | --- | --- | --- |
| `.#apfs-fuse` | Linux | `nix/apfs-fuse.nix` | Read-only FUSE3 `apfs-fuse` + `apfsutil` (`GPL-2.0`). Verified by `.#checks.<sys>.apple-interop-apfs-fuse-smoke`. |
| `.#qemu-sptm` | Linux | `nix/qemu-sptm.nix` | Headless Linux `qemu-system-aarch64` from pinned `alpersamur3/qemu-sptm` (`7364c4e`) with `-M darwin` and `-M vresearch` TCG emulation (`reims_vgpu` disabled). Verified by `.#checks.<sys>.apple-interop-qemu-sptm-smoke`. |
| `.#darwin-vm-puredarwin-runner` | Linux | `nix/darwin-vm.nix` | Non-physical PureDarwin TCG runner (`vresearch,pvg=off`, `-nographic`) wired to `.#qemu-sptm`. Verified by `.#checks.<sys>.apple-interop-darwin-vm-runner-smoke`. |
| `.#xnulinux-drmd` | Linux | `nix/xnulinux-packages.nix` | `xnudrmd` Linux DRM/Venus GPU bridge daemon compiled with `virglrenderer` (`GPL-2.0-only`, pinned `AFK-surf/xnulinux` `c50bbb9`). |
| `.#xnulinux-tools` | Linux | `nix/xnulinux-packages.nix` | Open-source kernel-collection linker, PureDarwin free-kc & HFS+ disk builders, and host boot wrappers (`xnulinux-kclink`, `xnulinux-im4p`, `xnulinux-link-kc`, `xnulinux-free-kc-{slots,genspec,kcc,template}`, `xnulinux-mk-puredarwin-disk`, `xnulinux-puredarwin-root`, `xnulinux-boot`, `xnulinux-console`, `xnulinux-serial-pty`, `GPL-2.0-only`). Verified by `.#checks.<sys>.apple-interop-xnulinux-packages-smoke`, ASan/UBSan loader + FKI ring-buffer tests (`.#checks.<sys>.apple-interop-xnulinux-loader-tests`), and 163 cross-platform PureDarwin/Mach-O Python tests (`.#checks.<all>.apple-interop-xnulinux-kclink-tests`). |
| `.#xnulinux-fki-ko`, `.#xnulinux-xnu-ko` | `aarch64-linux` | `nix/xnulinux-packages.nix` | Out-of-tree Kbuild kernel modules `fki.ko` (`GPL-2.0-only`) and `xnu.ko` (`APSL-2.0` / `MODULE_LICENSE("Proprietary")`). Verified by `.#checks.aarch64-linux.apple-interop-xnulinux-kmods-smoke` (`modinfo` license separation check). Wired into NixOS hosts by `xnulinuxNixosModule` (`boot.extraModulePackages`, `systemd.services.xnulinux-fki`, and `systemd.services.xnudrmd`). |
| `.#kernarium-sample-bundle` | Linux | `nix/kernarium-bundle.nix` | Reproducible 4 KiB-block EROFS Linux guest rootfs (`rootfs.erofs`) embedding static ARM64 BusyBox (`/bin/busybox` + `/sbin/init`), Kernarium `manifest.json` (`schema_version = 4`), and `onix-kernarium-payload.json` pinned to Kernarium ABI v29 (`3d09b8eeee7ea3c2`). Verified by `.#checks.<sys>.apple-interop-kernarium-bundle-smoke`. |
| `.#kernarium-handoff` | Linux & macOS | `nix/kernarium-bundle.nix` | Cross-platform `onix-kernarium-handoff` verifier and Xcode/sideload staging tool supporting both `--bundle` (Linux UML 4 KiB EROFS `manifest.json` schema v4 + SHA-256 + ABI v29 `3d09b8eeee7ea3c2` + entitlements) and `--andarium-release` (Andarium Android 17 `release-manifest.json` + `guest/partition-layout.json` schema v2 + 4 KiB alignment + `guest/system.img` SHA-256, matching `andariumLayoutPlan`). Verified natively on `aarch64-darwin` and Linux by `.#checks.<all>.apple-interop-kernarium-handoff-smoke`. |
| `.#kernarium-macos-runner` | `aarch64-darwin` | `nix/kernarium-bundle.nix` | Nix-sandboxed Apple Silicon macOS runner (`onix-kernarium-run`, `onix-kernarium-live`) with SLiRP user-mode NAT & `--forward` port forwarding. Verified by `.#checks.aarch64-darwin.apple-interop-kernarium-macos-runner-smoke`. |
| `.#kernarium-ios-dylib-runner` | `aarch64-darwin` | `nix/kernarium-bundle.nix`, `nix/kernarium-ios/*` | Zero-`vm_remap` iOS Mach-O carrier (`libvmlinux.dylib`, `libuml_emulator.dylib`, pure-Python CoreEntitlements DER-signed `onix-kernarium-ios-dylib`, `onix-pack-vmlinux-dylib`). Verified by `.#checks.aarch64-darwin.apple-interop-kernarium-ios-dylib-smoke`. |
| `.#onix-ios-window`, `.#onix-xnulinux-surface-bridge` | Linux | `nix/ios-window-bridge.nix`, `nix/ios-window-bridge/*` | Native Linux Wayland per-app window client (`onix-ios-window`), launcher (`onix-ios-launch` + `.desktop` generator), and `xnulinux` `XnuDisplay`/`XnuInput` surface bridge (`Apache-2.0`). Verified by `.#checks.<linux>.apple-interop-ios-window-bridge-smoke`. |
| `.#onix-ios-window-host` | `aarch64-darwin` | `nix/ios-window-bridge.nix`, `nix/ios-window-bridge/*` | Apple Silicon macOS `ScreenCaptureKit` single-window capture & `CGEvent` input daemon (`Apache-2.0`; compiled with `pkgs.swift` + `pkgs.apple-sdk`, zero Xcode). Verified by `.#checks.aarch64-darwin.apple-interop-ios-window-host-smoke`. |

### CLI Boot-Proof Rail (`onix check --onixos-darwin-vm-boot-proof`)
Operator and CI proof artifacts matching `onixos-darwin-vm-boot-proof-v1` are validated fail-closed by:

```bash
onix check --onixos-darwin-vm-boot-proof docs/examples/onixos-darwin-vm-boot-proof.json --json
```

- **Positive reference fixture**: `docs/examples/onixos-darwin-vm-boot-proof.json` (PureDarwin on `-M vresearch`, `pvg=off`, `support.admitted = true`, `deploy_supported = false`, `physical_supported = false`).
- **Negative fail-closed fixture**: `tests/fixtures/onixos-darwin-vm-boot-proof-invalid.json` (verifies rejection of `pvg = "reims"`, non-PureDarwin CI admission overclaim, `deploy_supported`/`physical_supported` overclaims, `/nix/store/` BYO paths, and empty `non_claims`).
- **Flake check rail**: `.#checks.<linux>.apple-interop-darwin-vm-boot-proof-rail` verifies both the positive receipt and fail-closed rejection of the negative fixture using `.#onix-cli`.

---

## 6. Apple EULA & BYO Binary Hygiene

1. **Zero Apple binaries in repo or caches**: OnixOS repositories, flakes, `/nix/store/`, binary caches, and CI artifacts MUST NEVER contain or fetch Apple IPSWs, kernelcaches, SPTM/TXM firmware, cryptexes, trustcaches, or macOS/iOS disk images.
2. **PureDarwin default**: Both `xnulinux` (`mode = 'puredarwin`) and `darwin_vm` (`guest_os = 'puredarwin`) default to 100% open-source PureDarwin and are the only CI-admitted guest modes.
3. **Fail-closed BYO boundary**: Any `/nix/store/` path or secret-like marker (`begin private key`, `authorization: bearer`, `password=`, `secret=`, `token=`, `/run/secrets`, `/run/credentials`) in `apple_byo`, `artifacts`, or `non_claims` is rejected across Nickel, Nix, and Rust CLI validators.

---

## 7. Licensing Separation

Per [docs/licensing.md](licensing.md), OnixOS maintains strict license separation between repository-owned surfaces and external runtime/build packages:

| Surface / Component | License | Ownership & Boundary |
| --- | --- | --- |
| `lib/{xnulinux,darwin-vm,kernarium,inventory,onix}.ncl` | `Apache-2.0` | Repository-owned Nickel contracts |
| `nix/{apfs-fuse,xnulinux,xnulinux-packages,darwin-vm,qemu-sptm,kernarium,kernarium-bundle,lib}.nix`, `nix/kernarium-ios/*` | `Apache-2.0` | Repository-owned Nix lowering, packaging wrappers & zero-`vm_remap` iOS carrier tooling |
| `examples/bidirectional-apple-interop.ncl`, `docs/examples/onixos-darwin-vm-boot-proof.json`, `tests/*.ncl` | `Apache-2.0` | Repository-owned examples & tests |
| `cli/src/pure_domains/apple_interop.rs`, `cli/src/cmd/{doctor,check}.rs` | `AGPL-3.0-or-later` | Repository-owned CLI (consumes Apache surfaces; never imported back into `lib/` or `nix/`) |
| `fki.ko` & `xnudrmd` (`xnulinux`) | `GPL-2.0-only` | External kernel/runtime artifact (`fki.h` `WITH Linux-syscall-note`) |
| `xnu.ko` & XNU (`xnulinux`) | `APSL-2.0` | External kernel/runtime artifact (`MODULE_LICENSE("Proprietary")`, FKI ABI only) |
| `libxnudrm` (Darwin Venus client) / `metal2vulkan` | `MIT` / `GPL-2.0-or-later` | External guest runtime artifacts |
| `qemu-sptm` (`jprx` / `alpersamur3`) | `GPL-2.0-or-later` | External QEMU derivation / runtime tool |
| `apfs-fuse` (`sgan81/apfs-fuse` + `lzfse`) | `GPL-2.0` | External Linux FUSE3 tool |
| `Kernarium` / `Andarium` Android overlay | `GPL-2.0-or-later` / `Apache-2.0` | External iOS/macOS runtime & overlay |
| `nix/ios-window-bridge.nix`, `nix/ios-window-bridge/*` | `Apache-2.0` | Repository-owned Wayland per-app window client, macOS `ScreenCaptureKit`/`CGEvent` host daemon, and `xnulinux` surface/evdev bridge |
| `SDL2` (`sdl2-compat`) / `libjpeg-turbo` | `Zlib` / `IJG + BSD-3-Clause` | External Linux nixpkgs runtime libraries linked by `onix-ios-window` |
| macOS system frameworks (`ScreenCaptureKit`, `CoreGraphics`, `AppKit`, `ApplicationServices`, `ImageIO`) | Apple macOS SDK / OS runtime | Dynamically linked on user-owned `aarch64-darwin` host only; never bundled or redistributed |

---

## 8. Explicit Non-Claims

Every interop manifest and contract enforces non-empty `non_claims` to keep metadata distinct from runtime, security, and legal proof:

- **No build, boot, deploy, or physical-readiness proof**: Validating a Nickel contract or generating a Nix manifest (`onix-xnulinux-artifact-manifest-v1`, `onix-darwin-vm-artifact-manifest-v1`, `onix-kernarium-payload-v1`) does not prove kernel-module compilation, host boot, GPU acceleration, physical Apple Silicon readiness, or production deployability.
- **No EL1 multi-tenant isolation (`xnulinux`)**: Hosted XNU executes at EL1 inside Linux; tenant isolation depends strictly on the outer VM or dedicated physical host. Current macOS mode also relaxes AMFI/SIP, unseals SSV, and uses an ephemeral keystore.
- **No hardware attestation or PAC enforcement (`qemu-sptm`)**: `qemu-sptm` runs pure software TCG emulation with PAC disabled and an in-memory `AppleImage4` ignition patch; `onixos-darwin-vm-boot-proof-v1` never authorizes production deployment or claims SEP/hardware attestation.
- **No write access or hardware SSD decryption (`apfs-fuse`)**: `apfs-fuse` is strictly read-only, does not decrypt T2/Apple Silicon hardware-encrypted SSDs, and does not resolve firmlinks.
- **No Apple signing, App Store eligibility, or Jetsam guarantee (`Kernarium`/`Andarium`)**: Payload manifests do not sign an IPA, satisfy Apple Developer provisioning, bypass Apple App Review Guidelines 2.5.2 & 1.1, or guarantee survival under iOS Jetsam memory pressure.
- **No macOS TCC bypass or FairPlay decryption (`onix-ios-window-v1`)**: The `remote-mac` backend strictly checks `CGPreflightScreenCaptureAccess()` and `AXIsProcessTrusted()` on the operator's Apple Silicon Mac and reports structured `META_JSON` instructions when macOS Screen Recording or Accessibility permissions are not granted; it never bypasses TCC, FairPlay DRM, or Apple signing. Local multi-window `xnulinux` isolation beyond single-framebuffer `--crop` depends on upstream `xnulinux` milestones (M1–M4 in §10).
---

## 9. Live Cross-OS Virtual Machine Proofs (Zero Proprietary Apple Binaries)

All four runtime tracks have been exercised end-to-end across real Linux ARM64 KVM hosts and Apple Silicon macOS hosts using exclusively open-source components:

| Proof | Host OS & Hardware | Guest OS / Runtime | Verified Evidence |
| --- | --- | --- | --- |
| **Linux 6.18.60 + SLiRP Networking on Apple Silicon XNU** (`.#packages.aarch64-darwin.kernarium-macos-runner`) | Apple Silicon M4 (`Darwin 25.5.0`, macOS 26.5.2, `aarch64-darwin`) | Linux `6.18.60-g5c106a82569c` ARM64 4 KiB UML + OnixOS 4 KiB EROFS (`.#kernarium-sample-bundle`) | Pure Nix-built `onix-kernarium-live` (`libuml_emulator.a` + `libuml_network_provider.a` + patched `libslirp-4.9.1`, ABI v29 `3d09b8eeee7ea3c2`) booted Linux 6.18.60 on Apple XNU in **0.078s**, registered `eth0` with user-mode NAT, obtained DHCP lease `10.0.2.15/24` via `udhcpc` (`dhcp_acks=1`), resolved live DNS via `10.0.2.3` (`dns_answered=4`), fetched `http://example.com/` over outbound TCP NAT (`tcp_established=1`), served `/etc/onixos-release` back to macOS over `--forward tcp:127.0.0.1:18080-10.0.2.15:8080`, and powered off cleanly (`rc=0 end_kind=1`, **1.355s** total). |
| **PureDarwin 26.5 ARM64 XNU on Linux** (`.#packages.aarch64-linux.qemu-sptm` + `OVMF.fd`) | `aarch64-linux` GB10 host (`Linux 6.17.0`) | Open-source PureDarwin 26.5 (`Darwin puredarwin 25.5.0`, `xnu-12377.121.6~1/DEBUG_ARM64_VIRT arm64`) | Booted UEFI AAVMF → `xnu-loader` → XNU 12377 → `com.apple.launchd` (PID 1) → `pd-console-login` → `/bin/zsh` inside OnixOS's `qemu-sptm` (`-M virt,gic-version=3 -cpu neoverse-n2`), executed `uname -a` and `sysctl -n kern.version`, and shut down cleanly via `halt -q` (`rc=0`, **76.5s**). |
| **`xnulinux` EL1 FKI + Hardware `FEAT_PAuth`** (`.#checks.aarch64-linux.vm-apple-interop-xnulinux-host`) | `aarch64-linux` GB10 host (KVM + hardware `paca`/`pacg`) | NixOS `6.18.20` ARM64 KVM VM (`kvm-arm.mode=nvhe`, `nokaslr`) | Loaded `fki.ko` (`GPL-2.0-only`), passed `fki-hcxlate` + `hctest.ko`/`fki-hcserve` hostcalls (up to 1 MiB), passed `ifacetest.ko` (`enter`, `clock`, `idle`, `cpus`, `mem`) executing live `fki_enter()` at EL1 with ARMv8.3 PAC key switching (`APIA 0x12:0x11`), verified `xnu.ko` (`APSL-2.0` / `Proprietary`) symbol binding (`FKI caps 0x000000000000000c`), and cleanly unloaded `fki.ko`. |
| **Kernarium EROFS + `qemu-sptm` QMP & Fail-Closed Gates** (`.#checks.aarch64-linux.vm-apple-interop-kernarium-rootfs` & `.#checks.aarch64-linux.vm-apple-interop-darwin-vm-qemu-sptm`) | `aarch64-linux` GB10 host (KVM & TCG) | Linux `6.18.20` KVM VM + `qemu-sptm` 11.1.0-sptm | Mounted `.#kernarium-sample-bundle` `rootfs.erofs` via kernel `erofs`, chrooted into BusyBox userland verifying ABI v29; proved `qemu-sptm` fail-closed gates (`-M vresearch,pvg=off` requires `-sptm`/`-txm`; `-M darwin` requires `-bootkc`) and live QMP machine registry (`vresearch` + `darwin` under TCG, `kvm.enabled = false`). |

### Reproducing the Live Cross-OS Boots

#### 1. Boot OnixOS Linux 6.18.60 on Apple Silicon macOS (Kernarium `libuml_emulator.a`)

```bash
# On an aarch64-linux host (or Linux builder), build the 4 KiB EROFS OnixOS guest bundle:
nix build .#packages.aarch64-linux.kernarium-sample-bundle -o result-bundle

# On an Apple Silicon macOS host (aarch64-darwin), build the Nix-packaged Kernarium runner
# (zero Xcode, zero CommandLineTools, zero proprietary Apple binaries):
nix build .#packages.aarch64-darwin.kernarium-macos-runner -o result-runner

# Boot Linux 6.18.60 + OnixOS EROFS live on Apple Silicon XNU with SLiRP networking
# (and optional inbound host->guest port forwarding):
./result-runner/bin/onix-kernarium-run \
  --forward tcp:127.0.0.1:18080-10.0.2.15:8080 \
  ./result-bundle/rootfs.erofs init=/bin/sh

# Inside the guest shell:
#   mount -t proc proc /proc && mount -t tmpfs tmpfs /tmp
#   udhcpc -i eth0 -q -s /etc/udhcpc.script
#   nslookup example.com && wget -qO- http://example.com/ | head -n 5
#   httpd -p 8080 -h /etc   # reachable on macOS at http://127.0.0.1:18080/onixos-release
```

> **Note**: Inside Nix's macOS build sandbox, `libuml_emulator.a` reports `sandbox_safe=0`, so `.#checks.aarch64-darwin.apple-interop-kernarium-macos-runner-smoke` verifies the compiled Mach-O binary, ELF ARM64 Linux 6.18.60 `vmlinux`, and CLI invocation inside the sandbox, while `onix-kernarium-run` boots the live Linux guest directly on the macOS host. Running inside iOS Simulator still requires `Xcode.app` (`simctl`), and sideloading onto a physical iOS 26+ device uses the `onix-kernarium-handoff` + AltStore/Xcode handoff workflow.

#### 2. Boot Open-Source PureDarwin 26.5 ARM64 XNU on Linux via `qemu-sptm`

```bash
# On Linux, build OnixOS's qemu-sptm and UEFI firmware (AAVMF):
QEMU="$(nix build .#qemu-sptm --no-link --print-out-paths)/bin/qemu-system-aarch64"
OVMF="$(nix build nixpkgs#OVMF.fd --no-link --print-out-paths)/FV"
cp "$OVMF/AAVMF_VARS.fd" ./AAVMF_VARS.fd && chmod u+w ./AAVMF_VARS.fd

# Supply an open-source PureDarwin arm64-virt disk image (e.g., puredarwin-arm64-virt-minimal.img
# built from github:PureDarwin/PureDarwin#image-arm64-virt-minimal):
"$QEMU" \
  -machine virt,gic-version=3 \
  -cpu neoverse-n2 -smp 4 -m 4096 -nic none \
  -boot order=c,strict=on \
  -drive if=pflash,format=raw,unit=0,readonly=on,file="$OVMF/AAVMF_CODE.fd" \
  -drive if=pflash,format=raw,unit=1,file=./AAVMF_VARS.fd \
  -drive if=none,id=system,file=./puredarwin-arm64-virt-minimal.img,format=raw,snapshot=on \
  -device virtio-blk-pci,drive=system,bootindex=1 \
  -device ramfb -display none -serial mon:stdio -no-reboot
```


#### 3. Zero-`vm_remap` iOS Mach-O Carrier (`packages.aarch64-darwin.kernarium-ios-dylib-runner`)

On iOS 26+ under SPTM/TXM, `vm_remap(..., VM_FLAGS_FIXED | VM_FLAGS_OVERWRITE)` strips execute permissions (`cur=1 max=3`, `mprotect(PROT_EXEC) -> EACCES`), TXM enforces a single executable `__TEXT` segment per Mach-O image, and AMFI rejects XML entitlements (slot 5) unless a matching CoreEntitlements DER blob (slot 7, `0xfade7172`) is embedded.

`mkKernariumIosDylibRunner` (`packages.aarch64-darwin.kernarium-ios-dylib-runner`) solves all three inside a pure `aarch64-darwin` Nix sandbox with zero Xcode, zero `vtool`, and zero proprietary Apple binaries:

- **`nix/kernarium-ios/pack-vmlinux-dylib.py`** (`$out/bin/onix-pack-vmlinux-dylib`): verifies zero W+X 16 KiB pages and zero `DT_RELA`/`DT_JMPREL` targets in `__TEXT`, then packs Linux 6.18.60 `vmlinux` into a 4-segment arm64 Mach-O dylib (`__TEXT` `R-X`, `__DATA` `RW-`, a `2.75 GiB` `filesize=0` `__KWINDOW` aperture directly above `vmlinux`, and `__LINKEDIT`) with a deterministic SHA-256 `LC_UUID`.
- **`nix/kernarium-ios/apply-kernarium-ios-patches.py`**: adds an in-place dylib ELF loader (relocating all 69,308 `DT_RELA` + 133 `DT_JMPREL` entries inside `dyld`-mapped `__DATA`, redirecting non-exec `.exit.text` pointers to a benign `ret` in `__TEXT`, and jumping into TXM-signed `__TEXT` with zero `vm_remap`) plus a unique-inode `pipe()` anonymous-backing fallback for read-only iOS ramdisks.
- **`nix/kernarium-ios/patch-macho-ios.py` & `nix/kernarium-ios/adhoc-sign-ios.py`**: rewrites `LC_BUILD_VERSION` to iOS 18.0 (`platform=2`), rewrites `Foundation` to `/System/Library/Frameworks/Foundation.framework/Foundation`, and emits an Apple-valid v20400 SHA-256 ad-hoc SuperBlob containing both XML (slot 5) and CoreEntitlements DER (slot 7) entitlements.

```bash
# Build the Nix-sandboxed zero-vm_remap carrier and run its TXM + DER entitlements smoke check:
nix build .#packages.aarch64-darwin.kernarium-ios-dylib-runner -o result-ios-carrier
nix build .#checks.aarch64-darwin.apple-interop-kernarium-ios-dylib-smoke

# Verify the zero-vm_remap carrier locally on Apple Silicon macOS (including read-only TMPDIR fallback):
TMPDIR=/nonexistent_readonly_sim ./result-ios-carrier/bin/onix-kernarium-ios-dylib-run   ./result-bundle/rootfs.erofs init=/bin/sh

# BYO iOS VM verification (operator-supplied iOS firmware kept strictly outside git and /nix/store/):
# Copy result-ios-carrier/share/kernarium-ios/bin/{libvmlinux.dylib,libuml_emulator.dylib,onix-kernarium-ios-dylib}
# into the BYO ramdisk's /bin/, add result-ios-carrier/share/kernarium-ios/cdhashes.txt to the BYO trustcache,
# and run inside qemu-sptm (-M darwin):
#   /bin/onix-kernarium-ios-dylib /var/root/rootfs.erofs ncpus=1 mem=256M ssl0=fd:0,fd:1 console=ttyS0 init=/bin/sh
```

**Verified live proofs**:
- **Apple Silicon macOS (`cproof-brittonr`, M4)**: `TMPDIR=/nonexistent_readonly_sim ./result-ios-carrier/bin/onix-kernarium-ios-dylib-run` booted Linux `6.18.60` + `NAME="OnixOS Kernarium Guest"` (ABI v29) and powered off cleanly (`rc=0`, `end_kind=1`, **1.08s**).
- **BYO Apple iOS 26.6.2 (`23G90`) VM (`aarch64-linux` GB10 host, `.#qemu-sptm -M darwin`, zero Apple firmware in repo or `/nix/store/`)**: the exact Nix-sandbox-built, DER-signed binaries passed AMFI + TXM trustcache, lifted Jetsam (`memorystatus_control(6, 6, 0): rc=0`), relocated 69,308 `RELA` + 133 `JMPREL` in-place with zero `vm_remap`, booted Linux `6.18.60` inside `Darwin 25.6.0` (`xnu-12377.162.14~4/RELEASE_ARM64_T8140`, `iPhone17,3`), mounted `/var/root/rootfs.erofs` (`NAME="OnixOS Kernarium Guest"`, `KERNARIUM_ABI_VERSION="29"`), and powered off cleanly (`rc=0`, `end_kind=1`, `NIX_IOS_EXIT=0`).
- **Repo-level gates & CLI verification**: `cairn validate --root .` (**PASS**, 34 changes, 0 issues), `cairn gate tasks enable-bidirectional-apple-interop --root .` (**PASS**), `cargo test --manifest-path cli/Cargo.toml apple_interop` (**24 passed, 0 failed**), live `onix check --onixos-darwin-vm-boot-proof` (positive receipt `sufficient: true`; invalid fixture fail-closed with 6 blockers), live `onix doctor examples/bidirectional-apple-interop.ncl` (4 targets, 0 blockers, all 18 capabilities), and `.#checks.aarch64-darwin.apple-interop-xnulinux-kclink-tests` (**163 tests OK**).


---

## 10. Individual iOS App Windows on Linux ("Waydroid-for-iOS" / `onix-ios-window-v1`)

To launch individual iOS / Mac Catalyst / PlayCover apps as separate native Wayland `xdg_toplevel` windows on a Linux/OnixOS desktop (`SDL_HINT_APP_ID=<bundle-id>` + Waydroid-style `.desktop` entries), OnixOS provides a unified wire protocol (`onix-ios-window-v1`) shared by two backends:

### Wire Protocol (`onix-ios-window-v1`)
- **Backend → Client**: 20-byte packed little-endian header (`magic="ONIX"`, `version=u16(1)`, `msg_type=u16`, `width=u32`, `height=u32`, `payload_len=u32`) + payload bytes:
  - `1 = FRAME_BGRA` (tight `width * height * 4` `[B,G,R,A]` bytes)
  - `2 = FRAME_JPEG` (JPEG-encoded frame)
  - `3 = META_JSON` (interleaved UTF-8 JSON status/title/error events; `width=height=0`)
  - `4 = FRAME_DMABUF_FD` (local `AF_UNIX` `SCM_RIGHTS` fd + optional JSON `{stride,format,offset,modifier}`)
- **Client → Backend**: newline-delimited JSON input events (`mouse_move`, `mouse_down`/`mouse_up` with `button: 1=left, 2=middle, 3=right`, `scroll`, `key_down`/`key_up` with macOS `kVK` keycodes and `mods: 1=shift,2=ctrl,4=alt,8=meta`, `text`, `resize`, `quit`).

### Approach 3 — Remote Apple Silicon Mac Backend (`--backend remote-mac`, Hardware Metal Today)
Runs unmodified Apple Silicon `iOSSupport` / Mac Catalyst / PlayCover `.app` bundles on an operator-owned macOS host and streams **only that single app window** (`SCContentFilter(desktopIndependentWindow:)`) over full-duplex SSH stdio into a native Linux Wayland window:

```bash
# 1. On the Apple Silicon macOS host (e.g. cproof-brittonr; zero Xcode required):
nix build .#packages.aarch64-darwin.onix-ios-window-host -o ~/.local/share/onix-ios-window-host
ln -sfn ~/.local/share/onix-ios-window-host/bin/onix-ios-window-host ~/.local/bin/onix-ios-window-host

# Check TCC Screen Recording / Accessibility permissions and list Catalyst/iOS apps:
onix-ios-window-host check-permissions
onix-ios-window-host list-apps

# 2. On the Linux Wayland desktop:
nix build .#packages.x86_64-linux.onix-ios-window -o result-ios-win

# Launch an individual iOS/Catalyst app as its own Wayland window:
./result-ios-win/bin/onix-ios-launch   --backend remote-mac --host cproof-brittonr   --bundle-id com.apple.clock

# Or install a Waydroid-style .desktop launcher entry (~/.local/share/applications/):
./result-ios-win/bin/onix-ios-launch install-desktop   --bundle-id com.apple.clock --name "Clock" --host cproof-brittonr
```

> **macOS Permissions**: `onix-ios-window-host` never bypasses TCC. Enable **System Settings → Privacy & Security → Screen & System Audio Recording** (and **Accessibility** for input injection) for the host SSH/terminal session once on macOS to stream live app pixels. `--synthetic-test` verifies the full SSH tunnel + JPEG/BGRA decoding + bidirectional `quit` before TCC is toggled on.

### Approach 1 — Local Linux `xnulinux` Backend (`--backend xnulinux`, Native EL1 XNU Roadmap)
`onix-xnulinux-surface-bridge` translates `xnulinux` `XnuDisplay` BGRA `fb_dump` frames (with optional `--crop X,Y,W,H` window extraction and automatic `0..32767` pointer remapping) and `XnuInput` 8-byte `<HHi` Linux evdev `input_in` events into the identical `onix-ios-window-v1` protocol over a local Unix socket (supporting `SCM_RIGHTS` `FRAME_DMABUF_FD`):

```bash
# On an ARM64 Linux host running xnulinux:
onix-xnulinux-surface-bridge   --fb-dump /var/tmp/xnu-fb --width 1280 --height 800   --input-in /var/tmp/xnu-input --socket /tmp/xnu-window.sock

# Attach the native Wayland window client:
onix-ios-launch --backend xnulinux --socket /tmp/xnu-window.sock --app-id org.onixos.darwin
```

**Live `aarch64-linux` (NVIDIA GB10, Vulkan `1.4.312`) verification & M1–M4 roadmap**:
- Verified `xnudrmd --virgl` + `virgl_render_server` + Venus capset (`max_size=160`, `vk_mesa_venus_proto=3`, `supports_blob_id_0=1`) live on `/dev/dri/renderD128`, plus end-to-end `onix-xnulinux-surface-bridge` ↔ `onix-ios-window` BGRA + crop-remapped `XnuInput` evdev + `SCM_RIGHTS` `FRAME_DMABUF_FD` roundtrips.
- **M1**: Boot BYO Darwin ARM64 under `xnulinux >= 6065357` (PR #158 Metal fixes + `dgx-spark` `vm16k=0` / `virglrenderer -Drender-server-worker=process`) with `fb_dump`/`input_in`.
- **M2**: Extend hosted `xnu-agentd` over `/dev/xnuchan*` with per-window `CGWindowListCopyWindowInfo` / `NSWorkspace` launch & bounds RPCs so Linux spawns one `--crop` / `ScreenCaptureKit` stream per Wayland window.
- **M3**: Adopt upstream `iosurface-in-place` (`VK_EXT_external_memory_host`) + `XNUDRM_EXPORT_DMABUF` so `IOSurface`s export zero-copy `FRAME_DMABUF_FD` (`msg_type=4`) directly to Wayland.
- **M4**: Move `XnuInput` from single-pointer polling to FKI v4 event-driven multi-touch / clipboard / dynamic resize over `/dev/xnuchan*`.
