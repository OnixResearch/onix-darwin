# Layer B: Native Multi-Window iPadOS Execution Architecture

> **License Firewall & Provenance Boundary**
>
> All OnixOS Layer B host tooling (`tools/onix-ios-scene-mux`, `tools/onix-ios-direct-exec`,
> `bridges/x86sim-surface-bridge`, `nix/ios-window-bridge`) is strictly **Apache-2.0**, pure Python 3 stdlib / C11, with **zero**
> Nix store references to `x86sim` (`GPL-3.0-or-later`) or `qemu-vphone` (`AGPL-3.0-or-later`) and
> **zero** proprietary Apple binaries anywhere in git or `/nix/store/`. All interaction with a
> user-provisioned `x86sim` runtime occurs strictly out-of-process over documented IPC boundaries
> (`SFBR` v3 shared-memory ring, `simhid.sock` line protocol, `simax` NDJSON sockets, and atomic
> `onix-ios-scenes-v1` region JSON files).

---

## Overview

Layer A makes a single iPadOS/iOS simulator container feel native on a Linux Wayland desktop
(pointer/trackpad, hardware keyboard, orientation sync, XDG `.desktop` / MIME handlers, clipboard,
theme sync, shared Linux files). **Layer B** addresses the next structural gap: running multiple
iPadOS apps as independent native Linux windows from a **single** booted container (Layer B.1) and,
longer-term, launching individual unencrypted simulator-slice Mach-O binaries directly without
booting `SpringBoard` (Layer B.2).

| Sub-layer | Scope | Status | Host Binary / License |
| :--- | :--- | :--- | :--- |
| **Layer B.1** | Single-container iPadOS Stage Manager / Split-View scene multiplexer (`onix-ios-scenes-v1` → N × `onix-x86sim-surface-bridge` → N × `onix-ios-window`) | **Implemented** | `onix-ios-scene-mux` (`Apache-2.0`) |
| **Layer B.1+** | Multi-`IOSurface` / `FBSDisplayConfiguration` external displays in `host/simfb` | **Designed** (patch spec below) | Upstream `x86sim` (`GPL-3.0-or-later`) |
| **Layer B.2** | Direct no-`SpringBoard` arm64 iOS Simulator Mach-O execution (`onix-ios-direct-exec` Milestone 1) + minimal `CARenderServer`/`IOSurface` host surface shim (`onix-ios-direct-surface` Milestone 2) + clean-room GUI interpose shim (`libonix_direct_surface.dylib` Milestone 3) | **Milestones 1, 2 & 3 implemented** | `onix-ios-direct-exec` v0.3.0, `onix-ios-direct-surface`, `libonix_direct_surface_hosttest.so`, `onix-ios-scene-mux` (`Apache-2.0`) |

---

## Layer B.1 (Implemented): Single-Container Stage Manager Scene Multiplexing

### End-to-End Pipeline

Rather than booting a separate ~2–4 GB Darling/arm64jit container per iPadOS app, Layer B.1 boots
**one** warm iPadOS container (with Stage Manager or Split View) and splits its single `SFBR` v3
framebuffer ring and `simhid.sock` input stream into independent native Wayland windows:

```text
  +----------------------------------------------------------------------+
  | Single Booted iPadOS Container (x86sim 0.9.0 / Darling + arm64jit)   |
  |                                                                      |
  |  [App A UIWindowScene]   [App B UIWindowScene]                       |
  |         |    ^                  |    ^                               |
  |         v    | (libsimax)       v    | (libsimax)                    |
  |   CARenderServer (backboardd)  /run/user/<uid>/x86sim-ax-<UDID>-*.sock
  |         |                                       |                    |
  |   host/simfb (SFBR v3 shm ring)          simax info/snapshot JSON    |
  +---------|---------------------------------------|--------------------+
            | (mmap read-only + want_ns)            | (poll / --ax-cmd)
            |                                       v
            |                       +-------------------------------+
            |                       | onix-ios-scene-mux sync-scenes|
            |                       |  - points * scale -> px clamp |
            |                       |  - AF_UNIX --control-sock     |
            |                       |  - --spawn-windows lifecycle  |
            |                       +---------------+---------------+
            |                                       | atomic os.replace()
            |                                       v
            |                       [ onix-ios-scenes-v1 region.json ]
            |                          /                        \
            |                         / (mtime watch ~100ms)     \
            v                        v                            v
  +-------------------------------+    +-------------------------------+
  | onix-x86sim-surface-bridge    |    | onix-x86sim-surface-bridge    |
  | --scene-id com.apple.Pref...  |    | --scene-id com.apple.safari   |
  | (crops rect + inverse input)  |    | (crops rect + inverse input)  |
  +---------------+---------------+    +---------------+---------------+
                  | onix-ios-window-v1                 | onix-ios-window-v1
                  v                                    v
        [ onix-ios-window #1 ]               [ onix-ios-window #2 ]
          Wayland toplevel                     Wayland toplevel
```

### Grounded Inspection of `x86sim 0.9.0` `host/simax/simax.m`

Inspection of `x86sim 0.9.0` (`host/simax/simax.m`, lines 1–2022) shows how live iPadOS window
geometry is exposed without polling inside the guest:

1. **Per-process Unix sockets** (`simax.m:4-9`): `libsimshim` loads `libsimax.dylib` into every
   process with `UIKitCore` loaded (apps, `SpringBoard`, view services; system daemons do not load
   it). Each process listens on `/run/user/<uid>/x86sim-ax-<SIMULATOR_UDID>-<pid>.sock` and serves
   newline-delimited JSON requests (`{"op": "info"}` is cheap and performs no view-tree walk).
2. **Stage Manager / Split-View coordinates** (`simax.m:827-868`, `977-1035`):
   - `scene_frame(UIWindow*, long*)` reads `window.windowScene._FBSScene.settings.frame` and
     `interfaceOrientation`, returning `"scene": [x, y, w, h, orientation]`.
   - `window_origin(UIWindow*)` converts the scene origin into the current interface orientation
     (handling portrait, landscape-left `io == 4`, and landscape-right `io == 3`).
   - `info()` emits per-process JSON containing `pid`, `bundle`, `process`, `state` (`active` /
     `inactive` / `background`), `screen: [w_pts, h_pts, scale]`, and `windows: [{class, level,
     key, frame: [x, y, w, h], scene: [x, y, w, h, io], orient}]`.
3. **Host Extraction (`onix-ios-scene-mux sync-scenes`)**:
   - Filters out background/suspended processes and system overlay bundles (`com.apple.springboard`,
     `com.apple.InputUI`, `com.apple.backboardd`, `com.apple.PosterBoard`, `com.apple.Spotlight`,
     keyboard/status windows with `level > 10`) unless `--include-system` is set.
   - Multiplies logical point edges `(x, y, x+w, y+h)` by `--scale` (default `2.0`, or `auto` from
     `screen[2]`), clamps safely into `[0, screen_width] x [0, screen_height]` so adjacent split-view
     tiles remain gapless, and atomically writes (`mkstemp` + `fsync` + `os.replace`) the
     `onix-ios-scenes-v1` JSON consumed by `onix-x86sim-surface-bridge --region-file <JSON> --scene-id <ID>`:

```json
{
  "schema": "onix-ios-scenes-v1",
  "screen": { "width": 1668, "height": 2420, "scale": 2.0 },
  "updated_at": 1733186400.123,
  "scenes": {
    "com.apple.Preferences": { "x": 0, "y": 58, "w": 834, "h": 2200, "title": "Settings" },
    "com.apple.mobilesafari": { "x": 834, "y": 58, "w": 834, "h": 2200, "title": "Safari" }
  }
}
```

4. **Live Control Socket (`--control-sock <PATH>`) & Window Spawner (`--spawn-windows`)**:
   - The `AF_UNIX` NDJSON control socket accepts `list-scenes`, `resize`, `move`, `set-layout`,
     `remove-scene`, `sync`, and `shutdown`, allowing Linux desktop resize events or window-manager
     scripts to update a scene rect atomically in real time.
   - With `--spawn-windows --bridge-bin <PATH> --window-bin <PATH> --ring <PATH> [--hid-sock <PATH>]`,
     `onix-ios-scene-mux` automatically spawns and reaps a dedicated
     `(onix-x86sim-surface-bridge, onix-ios-window)` process pair per active `scene_id` as Stage
     Manager scenes appear or close.

---

## Layer B.1+: Next-Step Patch to `host/simfb` for Native Multi-`IOSurface` External Displays

Cropping a single shared Stage Manager framebuffer works today with zero modifications to `x86sim`,
but has two inherent limits: windows can overlap/occlude inside the single iPad canvas, and the
total canvas area is bounded by one display's dimensions.

Inspection of `x86sim 0.9.0` `host/simfb/SimFramebuffer.h` and `host/simfb/simfb.c` reveals that
**`simfb` already contains most of the multi-display plumbing** (built for dual-screen devices like
iPhone Duo):

- `simfb.c:94-126`: Defines `MAX_DISPLAYS 4` and `struct disp disps[MAX_DISPLAYS]`, where each
  display `disps[i]` already has its own `id`, `w`, `h`, `type`, `uid`, `ring_path`
  (`<ring>-<id>.ring`), `struct ring_hdr* ring`, `present[PRESENT_QUEUE]`, and `vsync` state.
- `simfb.c:148-173`, `219-247`: `integrated_displays()` reads `$SIMULATOR_CAPABILITIES` and creates
  one `SFBDisplayRef` per integrated panel at `init_types()`, handing them all to QuartzCore in
  `SFBConnectionCopyDisplays()` (`simfb.c:281-286`).
- `SimFramebuffer.h:50-87`: `-[CAWindowServer _detectSimDisplays]` supports `type = 1`
  (external display, `0x400`, creating an external `CADisplay` / `FBSDisplayConfiguration` /
  `UIScreen`) AND registers `SFBConnectionSetDisplayUpdatedHandler` (plus `FrontBoard`/`backboardd`
  listen to `SFBConnectionSetDisplayConnectedHandler` / `DisconnectedHandler`).
- `simfb.c:297-302`: Currently, dynamic display APIs are empty stubs:
  ```c
  EXPORT void SFBConnectionSetDisplayConnectedHandler(...) {}
  EXPORT void SFBConnectionSetDisplayDisconnectedHandler(...) {}
  EXPORT void SFBConnectionSetDisplayUpdatedHandler(...) {}
  EXPORT SFBDisplayRef SFBConnectionCreateDisplay(...) { return NULL; }
  EXPORT bool SFBConnectionUpdateDisplay(...) { return false; }
  EXPORT bool SFBConnectionRemoveDisplay(...) { return false; }
  ```

### Concrete Patch Plan for `host/simfb/simfb.c` (GPL-3.0-or-later upstream)

1. **Expand Display Table & Store Handlers**:
   - Bump `MAX_DISPLAYS` from `4` to `16` and guard `disps[]` / `ndisps` with a dedicated
     `pthread_mutex_t disp_lock`.
   - In `SFBConnectionSetDisplay{Connected,Disconnected,Updated}Handler`, `Block_copy` the handler
     block and retain its `dispatch_queue_t` on the `SFBConnection` struct.
2. **Add Host Control Socket (`$SIMFB_CTRL_SOCK`) Inside `simfb.c`**:
   - Start a lightweight accept thread (similar to `simax.m`) listening on
     `/Volumes/SystemRoot/run/user/<uid>/x86sim-simfb-<UDID>.ctrl.sock`.
   - Accept commands:
     - `add <w> <h> <scale> [uid]` → allocates a free `disps[slot]` with `type = 1` (external
       display), `uid = CFSTR("x86Sim-ext-<id>")`, `ring_path = <ring>-<id>.ring`, invokes
       `connected_handler(d->ref)` on its dispatch queue, and returns `{id, uid, ring_path}`.
     - `resize <id> <w> <h>` → updates `d->w`/`d->h`, reopens ring with new slot dimensions on next
       `SwapSubmit`, and invokes `updated_handler(d->ref, changeFlags)` so `CAWindowServer` calls
       `update_display_modes()` (`SimFramebuffer.h:83-86`) and recreates the swapchain at the exact
       Wayland window dimensions.
     - `remove <id>` → invokes `disconnected_handler(d->ref)`, unmaps the display's ring, and frees
       the slot.
3. **Display-Targeted Input (`host/indigohid`)**:
   - Extend `simhid.sock` with optional `display <id>` context (mapping to `IndigoHID` display ID /
     `FBSDisplayIdentity`) so pointer/touch events from Wayland window `N` route directly to
     external display `N` with zero coordinate cropping.
4. **Result**: Each Linux Wayland window maps 1:1 to a real iPadOS `UIScreen` / `UIWindowScene`
   backed by its own `IOSurface` swapchain and `SFBR` ring — zero occlusion, arbitrary Linux window
   resizing, and full Stage Manager external-display app layout.

---

## Layer B.2: Direct Single-App Mach-O Execution Architecture & Roadmap

### Readiness Analyzer (Implemented: `onix-ios-scene-mux inspect-app`)

Before attempting direct single-app execution (or Stage Manager multi-window hosting), operators need
to know whether a `.app` bundle actually contains an unencrypted `PLATFORM_IOSSIMULATOR` slice,
which Apple frameworks it links, and which Mach bootstrap services it requires.

`onix-ios-scene-mux inspect-app <PATH.app>` implements a pure Python stdlib Mach-O (`MH_MAGIC_64` /
`MH_MAGIC` / `FAT_MAGIC` / `FAT_MAGIC_64`) and `Info.plist` (XML + binary `bplist00`) parser:

- **Load Commands Parsed**:
  - `LC_BUILD_VERSION` (`0x32`): platform (`IOSSIMULATOR=7`, `IOS=2`, `MACOS=1`, `MACCATALYST=6`,
    `TVOSSIMULATOR=8`, `WATCHOSSIMULATOR=9`, `VISIONOSSIMULATOR=12`), `minos`, `sdk`.
  - `LC_LOAD_DYLIB` (`0x0C`), `LC_LOAD_WEAK_DYLIB` (`0x80000018`), `LC_REEXPORT_DYLIB`,
    `LC_LAZY_LOAD_DYLIB`, `LC_LOAD_UPWARD_DYLIB`: linked framework and dylib dependency set.
  - `LC_ENCRYPTION_INFO_64` (`0x2C`) / `LC_ENCRYPTION_INFO` (`0x21`): strictly read-only check of
    `cryptid == 0` vs FairPlay encrypted (`cryptid != 0`; never bypassed).
- **`Info.plist` Fields Parsed**:
  - `CFBundleIdentifier`, `CFBundleExecutable`, `UIDeviceFamily` (`1`=iPhone, `2`=iPad),
    `UIApplicationSceneManifest.UIApplicationSupportsMultipleScenes`, `UIRequiresFullScreen`,
    `CFBundleURLTypes`, `CFBundleDocumentTypes`.
- **Execution Tier Classification (`direct_macho_tier`)**:
  - `headless_cli`: unencrypted `PLATFORM_IOSSIMULATOR` slice with no UI/scene frameworks — can run
    directly under `arm64host`/Darling without `SpringBoard` or `backboardd`.
  - `uikit_scene_shim_required`: unencrypted `PLATFORM_IOSSIMULATOR` slice linking `UIKit`,
    `SwiftUI`, `WebKit`, `QuartzCore`, `FrontBoardServices`, etc. — requires Layer B.1 Stage
    Manager or the Layer B.2 `FBSWorkspace`/`UIKit`-to-Wayland host shim.
  - `unsupported_encrypted_or_device_only`: encrypted (`cryptid != 0`) or lacking a
    `PLATFORM_IOSSIMULATOR` slice (e.g. App Store `PLATFORM_IOS=2` device binary) — cannot execute
    under the simulator runtime.

---

### Exact Daemon Dependency Graph from `x86sim 0.9.0` (`boot-a64.sh` & Host Daemons)

Direct inspection of `cli/libexec/arm64/boot-a64.sh` (lines 228–620, 1130–1220),
`cli/libexec/arm64/features-def.json`, `host/simhost/simhost.c`, `host/iosurfaced/iosurfaced.m`,
and `host/metalhostd/metalhostd.m` reveals the exact boot topology and memory cost of every daemon
under Darling + `libarm64jit.so` (where each arm64 guest daemon costs ~15–450 MB RSS under JIT):

```text
  Linux Host
  ├── linux/mtlvk (native Rust Vulkan server, AF_UNIX vkmtl_proto.h + SCM_RIGHTS memfd)
  ├── linux/mdnsd/mdnsresponder.py (/var/run/mDNSResponder)
  ├── cli/libexec/simaudio.py (PipeWire PCM bridge)
  └── darlingserver (Mach IPC / memfd / syscall emulation scope)
        └── host/simhost (TASK_BOOTSTRAP_PORT; answers MIG 708 service port, sends MIG 700 on tvOS/watchOS)
              └── sbin/launchd_sim (launchd_bootstrap.plist)
                    ├── [TIER 0: Mandatory Bootstrap & IPC]
                    │     ├── cfprefsd (user + system)       -- CFPreferences / NSUserDefaults
                    │     ├── notifyd                        -- Darwin notifications
                    │     ├── mobilegestalt.xpc              -- device capabilities / display scale
                    │     ├── logd + logd_helper (~15 MB ea) -- os_log / OSLogStore
                    │     ├── configd_sim / distnoted        -- network config / distributed notes
                    │     └── host/iosurfaced                -- com.apple.IOSurface.Remote (MAP_SHARED memfd)
                    │
                    ├── [TIER 1: GPU & Rendering (required for Metal/CA)]
                    │     ├── host/metalhostd                -- com.apple.metal.simulator -> vkmtl.m -> mtlvk
                    │     └── backboardd                     -- CARenderServer + dlopen(SimFramebuffer.framework)
                    │           └── host/indigohid           -- IndigoHIDRegistrationPort <-> simhid.sock
                    │
                    ├── [TIER 2: App Lifecycle & UI Services]
                    │     ├── runningboardd                  -- process assertions & suspension
                    │     ├── lsd + containermanagerd        -- LaunchServices & app data containers
                    │     ├── fontservicesd + iconservices   -- CoreText system fonts
                    │     ├── pasteboard.pasted              -- UIPasteboard
                    │     ├── tccd + securityd + trustd      -- privacy/keychain/TLS
                    │     │     └── (note: boot-a64.sh:239 — omitting cloudd+diagnosticd+nsurlsessiond
                    │     │          causes securityd to spin 1.9 cores retrying Mach lookups!)
                    │     └── SpringBoard                    -- Home screen, Lock screen, FBSScene host
                    │
                    └── [TIER 3: Optional / Skippable Heavy Daemons (features-def.json)]
                          ├── chronod / WidgetRenderer       -- ~750 MB PSS (widgets; OFF by default)
                          ├── usernotificationsd             -- ~400-450 MB RSS (dropped in A64_JOBS=slim)
                          ├── PosterBoard / MercuryPoster    -- ~207 MB PSS (live wallpaper; OFF by default)
                          ├── financed + passd               -- ~194 MB PSS (Wallet)
                          ├── assetsd                        -- ~151 MB PSS (Photos)
                          ├── Spotlight + searchd + cdmd     -- ~142 MB PSS (Search)
                          ├── geod + navd + mapssyncd        -- ~116 MB PSS (Maps)
                          ├── locationd                      --  ~94 MB PSS (CoreLocation)
                          ├── campo + assistantd + speech    --  ~60 MB PSS (Siri)
                          └── InputUI                        --  ~55 MB PSS (on-screen keyboard)
```

#### Daemon Classification Matrix for Layer B.2 Direct Execution

| Daemon / Component | Mach Service(s) | Required for `headless_cli`? | Required for Direct UIKit App (No SpringBoard)? | Notes from `x86sim 0.9.0` Inspection |
| :--- | :--- | :--- | :--- | :--- |
| `darlingserver` + `arm64host` + `libarm64jit.so` | Kernel/Mach emulation | **Yes** | **Yes** | Runs arm64 `dyld_sim` + shared cache under x86_64 Darling (`arm64host.c:1-44`). |
| `simhost` + `launchd_sim` | `TASK_BOOTSTRAP_PORT` (MIG 708/700) | Minimal proxy suffices | **Yes** (or B.2 mini-bootstrap) | `simhost.c` allocates domain port and passes receive right on MIG 708. |
| `cfprefsd`, `notifyd`, `mobilegestalt.xpc`, `logd` | `com.apple.cfprefsd.*`, `notifyd`, `mobilegestalt.xpc` | **Yes** | **Yes** | Queried by `CoreFoundation` / `Foundation` / `libSystem` during process init. |
| `host/iosurfaced` | `com.apple.IOSurface.Remote` | Only if GPU/IOSurface | **Yes** | Hands out `MAP_SHARED\|MAP_ANON` pages as `xpc_shmem` (memfd); 256-byte row alignment for zero-copy RADV Vulkan (`iosurfaced.m:122-126`). |
| `host/metalhostd` + `linux/mtlvk` | `com.apple.metal.simulator` | Only if `Metal` linked | **Yes** (for Metal/CA GPU) | Rebinds `MTLCreateSystemDefaultDevice` to `VKMTLDevice` (`metalhostd.m:98-110`); streams `VKMTL_*` + `SCM_RIGHTS` memfds over `AF_UNIX` (`vkmtl_proto.h`). |
| `backboardd` (`CARenderServer` + `simfb` + `indigohid`) | `com.apple.CARenderServer`, `IndigoHIDRegistrationPort` | **No** | **Phase 1: Yes**; **Phase 2: Replaceable** | Hosts `CAWindowServer` (`dlopen(SIMULATOR_FRAMEBUFFER_FRAMEWORK)`) and HID delivery. |
| `runningboardd`, `lsd`, `containermanagerd`, `fontservicesd` | `com.apple.runningboard`, `lsd`, `fontservicesd` | **No** | **Yes** (or thin stubs) | Required by `UIKit` launch, bundle lookups, and CoreText fonts. |
| `SpringBoard` | `com.apple.frontboard.systemappservices` | **No** | **Skippable** (replaced by B.2 scene host shim) | Owns home screen, dock, app switcher, and `FBSScene` lifecycle; biggest win to eliminate! |
| `PosterBoard`, `Spotlight`, `chronod`, `usernotificationsd`, `InputUI`, `campo`, `locationd`, `assetsd`, `financed` | Various | **No** | **No** | Saves **>1.8 GB PSS** immediately (measured in `features-def.json`). |

---

### Dyld Shared Cache & ARM64 Execution Mechanics Under Darling

From `host/arm64host/arm64host.c` and `cli/libexec/arm64/boot-a64.sh` (lines 1212–1328):

1. **Intercept & Load (`arm64host.c:1-44`)**:
   - When Darling's Mach-O loader (`mldr`) encounters an arm64-only Mach-O binary on `x86_64-linux`,
     it launches the native x86_64 macOS binary `arm64host` with `X86SIM_A64_EXE` (target arm64
     executable), `X86SIM_A64_JIT` (Linux path to `libarm64jit.so`), renamed `X86SIM_A64_DYLD_*`
     variables, and `elf_calls=` in the `apple[]` auxiliary vector.
   - `arm64host` starts with native x86_64 `libSystem`, thread-specific data (TSD), and
     `darlingserver` connection, calls `ec->dlopen(jit)` and jumps into `a64_host_main()`, passing
     a 5-function `darwin_api` table (`dlopen`, `dlsym`, `dladdr`, `__error`).
2. **Dyld Shared Cache Mapping (`boot-a64.sh:1214-1224, 1328`)**:
   - Inside `libarm64jit.so`, `dynarmic` executes the runtime's arm64 `dyld_sim`, which maps
     `$X86SIM_RUNTIME/System/Library/Caches/com.apple.dyld/dyld_sim_shared_cache_arm64*` into the
     process address space while thunking `libsystem_kernel`, `libsystem_platform`, and
     `libsystem_pthread` to the host Darling x86_64 libraries.
   - Non-cache Mach-O binaries use deterministic fixed-address placement (`placement-<BUILD>.txt`) so
     the AOT JIT cache (`$X86SIM_SCRATCH/jitcache/*.map`) can be shared across processes and boots
     without recompiling `UIKitCore`/`SwiftUI` per app.
   - Direct Linux syscalls from arm64 code (such as `simfb.c:460-485` calling `futex(FUTEX_WAKE)` and
     `madvise(MADV_REMOVE)`) execute through `svc #0xfffe` with the x86_64 syscall number in `x8`.
3. **Implication for Layer B.2**:
   - Because `dyld_sim_shared_cache_arm64*` and the AOT JIT cache are already shared mmap regions in
     Linux page cache, launching a direct single-app process under `arm64host` avoids duplicating
     shared framework code pages — the memory overhead of a standalone app is dominated solely by
     its own dirty heap + the daemons that had to be booted alongside it.

---

### Concrete Milestone Plan for a Zero-`SpringBoard` `UIKit`-to-Wayland Host Shim

#### Milestone 1 (Completed): Layer B.1 Multiplexer & Layer B.2 Static Analyzer
- Ship `onix-ios-scene-mux sync-scenes` (atomic `onix-ios-scenes-v1` region file, live `AF_UNIX`
  control socket, `--spawn-windows` per-scene bridge/window manager) and `onix-ios-scene-mux
  inspect-app` (Mach-O 64-bit/FAT + `Info.plist` readiness classifier).
- Validated in pure Nix sandbox (`layer-b-scene-mux-check`) with zero Apple binaries and strict
  `Apache-2.0` closure firewall.

#### Milestone 2: Direct `headless_cli` Execution (Zero `SpringBoard`, Zero `backboardd`)
- Target apps classified by `inspect-app` as `direct_macho_tier == "headless_cli"` (e.g., Swift/ObjC
  CLI tools, Metal compute benchmarks, XCTest logic runners).
- Boot a minimal Darling prefix containing only `simhost`, `launchd_sim` with a 5-job bootstrap
  plist (`cfprefsd`, `notifyd`, `mobilegestalt.xpc`, `logd`, plus `iosurfaced`+`metalhostd` when
  `Metal` is in `frameworks`), and `exec` the target Mach-O directly via `arm64host`.
- **Target metrics**: <150 MB RSS, <1 s cold start, zero framebuffer overhead.

#### Milestone 3: Multi-Display `simfb` External Display Patch (Layer B.1+)
- Apply the `host/simfb/simfb.c` dynamic external-display patch (`SFBConnectionSetDisplayConnectedHandler`,
  `$SIMFB_CTRL_SOCK`, per-display `SFBR` rings) + per-display `indigohid` routing.
- Keep `backboardd` + lean `SpringBoard` (`A64_JOBS=slim`) so every `UIKit` / `SwiftUI` / `WebKit`
  API works with 100% Apple compatibility while each Linux Wayland window receives a dedicated
  unoccluded `UIScreen` and dynamic resize via `SFBConnectionSetDisplayUpdatedHandler`.

#### Milestone 4: Zero-`SpringBoard` `FBSWorkspace` / `UIKit`-to-Wayland Host Shim
- Replace `SpringBoard` with a minimal Mach/XPC host daemon (`onix-fbs-shim`) listening on
  `com.apple.frontboard.systemappservices` and `com.apple.frontboard.workspace`:
  1. **Scene Handshake**: When a directly-spawned UIKit app checks in via `BSServiceConnection`,
     `onix-fbs-shim` sends a `FBSScene` creation action containing the Linux Wayland window's
     current logical bounds, display scale, interface style (light/dark from `onix-iosd`), and
     orientation — immediately driving `UIApplicationDelegate` / `UISceneDelegate` to `foregroundActive`
     with no lock screen or home screen shell.
  2. **Surface Presentation**:
     - *Stage 4a (Reuse `backboardd`/`CARenderServer`)*: `backboardd` composites the app's
       `CALayer` context into a dedicated external `simfb` `SFBR` ring (or direct `IOSurface` memfd
       exported via `iosurfaced` → `vkmtl` / Wayland `wl_shm` or `zwp_linux_dmabuf_v1`).
     - *Stage 4b (Resize & Lifecycle)*: Wayland `xdg_toplevel.configure` events send
       `FBSSceneSettingsDiff` updates (`frame`, `safeAreaInsets`, `interfaceOrientation`,
       `isOccluded`) directly to the app's scene, giving native pixel-accurate live window resizing
       and zero-copy `IOSurface` presentation without `SpringBoard` ever starting.
  3. **Input Routing**: Forward Wayland pointer, keyboard, IME (`simax` `insertText:` / `hwkb`),
     and drag-and-drop directly to the app's scene context via `indigohid` / `BKSHIDEventDelivery`.

---

### Milestone 1 Implementation (`onix-ios-direct-exec`)

`tools/onix-ios-direct-exec/onix-ios-direct-exec.py` (packaged as `onix-ios-direct-exec`, strictly
`Apache-2.0`, pure Python 3 stdlib, zero Nix store references to `x86sim`/`qemu-vphone`, zero Apple
binaries) implements **Layer B.2 Milestone 1**: executing unencrypted arm64 `PLATFORM_IOSSIMULATOR`
Mach-O binaries directly under a user-provisioned Darling/arm64jit runtime **without** booting
`launchd_sim`, `SpringBoard`, or `backboardd`.

#### Usage

```bash
# 1. Probe auto-discovered $X86SIM_DATA/runtimes/ios-*/RuntimeRoot & Darling binary
onix-ios-direct-exec probe-runtime

# 2. Validate Mach-O headers (PLATFORM_IOSSIMULATOR=7, cryptid==0) & inspect launch plan
onix-ios-direct-exec plan /path/to/MyTool.app -- --help

# 3. Execute directly with an isolated temp Darling prefix (zero SpringBoard)
onix-ios-direct-exec run /path/to/MyTool.app --timeout 30 -- --help
# Or stream stdout/stderr directly:
onix-ios-direct-exec run /path/to/MyTool.app --passthrough -- --help
```

#### Grounded Zero-SpringBoard Environment

Verified directly against `cli/libexec/arm64/boot-a64.sh`, `host/arm64host/arm64host.c`,
`tests/arm64/run.sh`, and `cli/libexec/mksimdevice.py`, `onix-ios-direct-exec` constructs an
isolated Darling prefix (`DPREFIX`, `X86SIM_DPREFIX`, `X86SIM_PRIVATE_SHM=1`) and invokes
`<darling> shell env ... /Volumes/SystemRoot<exe> [args...]` with:

- `DYLD_ROOT_PATH`, `SIMULATOR_ROOT`, `SIMULATOR_RUNTIME_ROOT`, `IPHONE_SIMULATOR_ROOT` →
  `/Volumes/SystemRoot<RuntimeRoot>`
- `DYLD_SHARED_REGION=use` (the iOS simulator `dyld_sim` requires the shared cache; `avoid` is
  unsupported)
- `DYLD_FALLBACK_FRAMEWORK_PATH=/Volumes/SystemRoot<RuntimeRoot>/System/Library/Frameworks` and
  `DYLD_FALLBACK_LIBRARY_PATH=/Volumes/SystemRoot<RuntimeRoot>/usr/lib`
- `SIMULATOR_UDID`, `SIMULATOR_ARCHS=arm64`, isolated `HOME`/`CFFIXED_USER_HOME`/`TMPDIR` under the
  temporary prefix, and `LIBC_FATAL_STDERR_=1`

Darling's Mach-O loader (`mldr`) intercepts the arm64-only Mach-O, invokes `arm64host` →
`libarm64jit.so` → `dyld_sim` + `dyld_sim_shared_cache_arm64*`, and runs the binary directly.

#### Tested Runtime Probe & Live Milestone 1 Execution (`x86_64-linux`, `117.6 ms`)

- Against a live user-provisioned runtime (`~/.local/share/x86sim/runtimes/ios-27.2-24B8117-arm64/RuntimeRoot`
  + `app/0.9.0/darling-userns/bin/darling`), `onix-ios-direct-exec probe-runtime` auto-discovers
  `usr/lib/dyld_sim`, all `dyld_sim_shared_cache_arm64*` files, `Foundation`/`UIKit`/`Metal`/`QuartzCore`
  frameworks, and `darling`, returning `schema: "onix-ios-direct-exec-probe-v1"` with
  `milestone1_ready: true`.
- **Live-verified on `x86_64-linux`** (commit `cfafe5e`): `onix-ios-direct-exec smoke-runtime-binary`
  executed `RuntimeRoot/bin/df` directly under Darling + `arm64jit` + `dyld_sim` with
  `zero_springboard: true`, `returncode: 0`, and **`dyld_sim` prepare in `117.6 ms`** — without
  booting `launchd_sim`, `SpringBoard`, or `backboardd`.
- **Critical Darling Isolation Invariant** (live-verified on `x86_64-linux`):
  1. Keep simulator `HOME`/`TMPDIR` **outside** `DPREFIX` at `<prefix>.simhome` so Darling
     initializes a clean prefix instead of refusing a pre-populated directory.
  2. **NEVER** pass guest `DYLD_ROOT_PATH`, `DYLD_INSERT_LIBRARIES`, `PATH`, `HOME`, or `TMPDIR` in
     host `proc_env`. Pass them **exclusively** via `darling shell env KEY=VAL ... <arm64-binary>`
     so Darling's x86_64 `/usr/bin/env` does not attempt to load arm64 `dyld_sim` or arm64 interpose
     dylibs and abort.
- Encrypted (`LC_ENCRYPTION_INFO_64` `cryptid != 0`) or device-only (`PLATFORM_IOS=2`) binaries are
  cleanly refused (`ok: false`, non-zero exit, `tier: "unsupported_encrypted_or_device_only"`);
  FairPlay encryption is never bypassed.
- Binaries linking `UIKit`/`SwiftUI`/scene frameworks are classified as
  `tier: "milestone2_scene_shim_required"` and gated in `run` behind `--allow-uikit-experimental`
  (or upgraded to `tier: "milestone3_interpose_ready"` when paired with a validated `--shim-dylib`).

#### Bridge to Milestone 2 (`CARenderServer` / `IOSurface` Wayland Host Shim)

Milestone 2 builds directly on `onix-ios-direct-exec`'s validated environment and isolated prefix
builder and ships the host-side minimal `CARenderServer` / `IOSurface` registry and compositor
(`onix-ios-direct-surface`), integrated via `onix-ios-direct-exec run-with-surface`, plus a
1-command live Milestone 1 verification harness (`onix-ios-direct-exec smoke-runtime-binary`).

---

### Milestone 2 Implementation (`onix-ios-direct-surface` & `run-with-surface` & `smoke-runtime-binary`)

`tools/onix-ios-direct-exec/onix-ios-direct-surface.c` (compiled cleanly with
`gcc -std=c11 -Wall -Wextra -Werror -pthread -O2`, POSIX/libc only, strictly `Apache-2.0`, zero Nix
store references to `x86sim`/`qemu-vphone`, zero Apple binaries) is installed alongside
`onix-ios-direct-exec` inside `packages.onix-ios-direct-exec`.

#### Zero-SpringBoard Direct Surface Pipeline

```text
  +----------------------------------------------------------------------+
  | Direct-Exec arm64 Mach-O / CARenderServer / Metal Offscreen Client   |
  | (NO SpringBoard, NO launchd_sim, NO backboardd)                      |
  |   env: ONIX_DIRECT_SURFACE_SOCK, ONIX_DIRECT_SURFACE_W/H             |
  +----------------------------+-----------------------------------------+
                               | AF_UNIX SOCK_STREAM (onix-direct-surface-v1)
                               |   CREATE_SURFACE / RESIZE_SURFACE -> SCM_RIGHTS memfd
                               |   COMMIT_SURFACE (lock-free zero-copy; no pixels on socket)
                               |   <-- async INPUT_EVENT NDJSON relay
                               v
  +----------------------------------------------------------------------+
  | onix-ios-direct-surface (Pure C11, Apache-2.0)                       |
  |   - IOSurface Registry (memfd_create + MAP_SHARED BGRA8888 backing)  |
  |   - Dynamic RESIZE_SURFACE reallocation                              |
  |   - Dual Publisher:                                                  |
  |       (a) --window-sock: onix-ios-window-v1                          |
  |             MSG_FRAME_BGRA (tight pixels) OR                         |
  |             MSG_FRAME_DMABUF_FD (zero-copy SCM_RIGHTS memfd forward) |
  |       (b) --sfbr-ring: SFBR v3 3-slot shared-memory ring             |
  +-------------------+-------------------------------+------------------+
                      | onix-ios-window-v1            | SFBR v3 shm ring
                      v                               v
        [ onix-ios-window / onix-ios-window-wl ]  [ Any SFBR v3 consumer ]
          Dedicated native Wayland toplevel
```

#### Surface Submission Protocol (`onix-direct-surface-v1`)

Clients connect to `--surface-sock <PATH>` (`AF_UNIX` `SOCK_STREAM`) and exchange newline-delimited
JSON messages paired with `SCM_RIGHTS` file descriptors for zero-copy shared-memory backing stores:

| Operation | Direction | Payload & `SCM_RIGHTS` Semantics |
| :--- | :--- | :--- |
| `CREATE_SURFACE` | Client → Server | `{"op":"CREATE_SURFACE","width":W,"height":H,"format":"BGRA8888"}` → Server allocates a `memfd` (`MFD_CLOEXEC`, fallback unlinked shm file), registers `surface_id`, and replies with `{"ok":true,"op":"CREATE_SURFACE","surface_id":ID,"width":W,"height":H,"stride":S,"bytes":N,"format":"BGRA8888"}` carrying the backing `memfd` over `SCM_RIGHTS`. |
| `COMMIT_SURFACE` | Client → Server | `{"op":"COMMIT_SURFACE","surface_id":ID,"seq":SEQ,"damage":[x,y,w,h]}` → Lock-free zero-copy commit after the client paints directly into its `mmap`'d `memfd`; server publishes directly to `--window-sock` (`MSG_FRAME_BGRA` or zero-copy `MSG_FRAME_DMABUF_FD` `SCM_RIGHTS` forwarding) and/or `--sfbr-ring` (SFBR v3 3-slot ring). |
| `RESIZE_SURFACE` | Client → Server | `{"op":"RESIZE_SURFACE","surface_id":ID,"width":W,"height":H}` → Server allocates a fresh `memfd` for the new dimensions, atomically swaps the registry slot (and atomically replaces the SFBR ring if capacity grows), and returns the new `memfd` over `SCM_RIGHTS`. |
| `DESTROY_SURFACE` | Client → Server | `{"op":"DESTROY_SURFACE","surface_id":ID}` → Unmaps and closes the surface backing store and frees the slot. |
| `INPUT_EVENT` | Server → Client | `{"op":"INPUT_EVENT","event":{...}}` → Asynchronous NDJSON relay of Wayland window input events (`mouse_move`, `mouse_down`, `key_down`, `resize`, `quit`, etc.) from `onix-ios-window` back to the direct-exec client. |

#### Usage (`run-with-surface`, `--self-test-client`, & `smoke-runtime-binary`)

```bash
# 1. Dry-run Milestone 2 direct-surface launch plan (inspect surface/window argv & env)
onix-ios-direct-exec run-with-surface /path/to/MyApp.app \
  --width 834 --height 1194 --frame-mode dmabuf --dry-run

# 2. Launch a zero-SpringBoard graphical Mach-O wired to a dedicated Wayland window
onix-ios-direct-exec run-with-surface /path/to/MyApp.app \
  --window-bin "$(which onix-ios-window)" --width 834 --height 1194

# 3. Run the built-in zero-copy SCM_RIGHTS self-test client end-to-end against onix-ios-window
onix-ios-direct-surface --surface-sock /tmp/surf.sock --window-sock /tmp/win.sock \
  --sfbr-ring /tmp/direct.sfbr --wait-window --once &
onix-ios-window --socket /tmp/win.sock --headless-verify 5 &
onix-ios-direct-surface --self-test-client --surface-sock /tmp/surf.sock \
  --width 160 --height 120 --frames 5 --resize-at 4 --resize-width 240 --resize-height 180

# 4. Live Milestone 1 verification on a host with a user-provisioned RuntimeRoot
#    (auto-discovers a tiny CLI Mach-O like usr/bin/true, bin/echo, or usr/bin/uname;
#     never bundles any Apple binary!)
onix-ios-direct-exec smoke-runtime-binary --dry-run
onix-ios-direct-exec smoke-runtime-binary --runtime ~/.local/share/x86sim/runtimes/ios-*/RuntimeRoot
```

Pure-sandbox verification is enforced by `nix/checks/layer-b2-m2-surface-check.nix`, covering
`MSG_FRAME_BGRA` + exact FNV-1a pixel verification, zero-copy `MSG_FRAME_DMABUF_FD` `SCM_RIGHTS`
forwarding, `SFBR` v3 3-slot ring output, dynamic mid-stream `RESIZE_SURFACE`, bidirectional input
NDJSON relay (`mouse_move` + `quit`), `run-with-surface --dry-run`, `smoke-runtime-binary`, and the
`Apache-2.0` closure firewall.

---

### Milestone 3 Implementation (Clean-Room GUI Interpose Shim & `onix-ios-direct-exec` v0.3.0)

Milestone 3 bridges graphical arm64 iOS Simulator processes directly into `onix-ios-direct-surface`
without booting `SpringBoard` or `backboardd` via a strictly clean-room `Apache-2.0` C11 interpose
shim (`tools/onix-ios-direct-exec/interpose/onix_direct_surface_shim.c` + `.h`) and
`onix-ios-direct-exec` v0.3.0.

#### Clean-Room Interpose Architecture (Zero Apple SDK Headers)

```text
  +----------------------------------------------------------------------+
  | arm64 iOS Simulator App under Darling + arm64jit (Zero SpringBoard)  |
  |   darling shell env                                                  |
  |     DYLD_ROOT_PATH=/Volumes/SystemRoot<RuntimeRoot>                  |
  |     DYLD_INSERT_LIBRARIES=/Volumes/SystemRoot<libonix_direct_surface>|
  |     ONIX_DIRECT_SURFACE_SOCK=/Volumes/SystemRoot<surface.sock>       |
  |     ONIX_DIRECT_SURFACE_W=W  ONIX_DIRECT_SURFACE_H=H                 |
  |                                                                      |
  |   [libonix_direct_surface.dylib] (clean-room C11, Apache-2.0)        |
  |     - __attribute__((constructor)) auto-connects on env presence     |
  |     - __DATA,__interpose: IOSurfaceCreate / Lock / Unlock /          |
  |         CARenderServerFlush                                          |
  |     - dlsym(RTLD_DEFAULT, ...): objc_getClass / class_getInstance-   |
  |         Method / method_exchangeImplementations (CATransaction flush |
  |         & CAMetalDrawable present) — ZERO Apple SDK headers!         |
  |     - Thread-safe input ring queue (POINTER / KEY / TOUCH / RESIZE / |
  |         QUIT) for UIEvent injection                                  |
  +----------------------------+-----------------------------------------+
                               | AF_UNIX SOCK_STREAM (onix-direct-surface-v1)
                               |   CREATE_SURFACE / RESIZE_SURFACE + SCM_RIGHTS memfd
                               |   COMMIT_SURFACE (BGRA8888 zero-copy shared memfd)
                               |   <-- async INPUT_EVENT NDJSON
                               v
  +----------------------------------------------------------------------+
  | onix-ios-direct-surface -> onix-ios-window-v1 & SFBR v3 shm ring     |
  +----------------------------------------------------------------------+
```

- **Dual-Target Single Source**:
  - Under `#ifdef __APPLE__`: compiles with zero Apple SDK headers into an arm64
    `PLATFORM_IOSSIMULATOR` Mach-O `MH_DYLIB` (`libonix_direct_surface.dylib`) using Mach-O
    `__attribute__((section("__DATA,__interpose")))` + `dlsym(RTLD_DEFAULT, ...)` ObjC runtime
    swizzling + `IOSurface` / `CARenderServer` flush hooks.
  - Under `#else` (Linux): compiles cleanly with `-std=c11 -Wall -Wextra -Werror -fPIC -shared`
    into `$out/lib/libonix_direct_surface_hosttest.so`, exercising the exact same C11 ABI and
    `onix-direct-surface-v1` wire protocol against real `onix-ios-direct-surface` in pure Linux
    Nix sandbox checks.
  - Clean-room source (`onix_direct_surface_shim.c` and `.h`) is installed into
    `$out/share/onix-ios-direct-exec/interpose/` for user-local `build-shim` compilation.

- **Public C11 ABI (`onix_direct_surface_shim.h`)**:
  - `onix_shim_init(sock_path, width, height)` — connects to `ONIX_DIRECT_SURFACE_SOCK`, negotiates
    `CREATE_SURFACE` + `SCM_RIGHTS` memfd backing store, and activates hooks.
  - `onix_shim_present_bgra(bgra_pixels, width, height, src_stride)` — copies BGRA pixels into the
    shared memfd (auto-resizing if geometry changed) and sends `COMMIT_SURFACE`.
  - `onix_shim_resize(new_width, new_height)` — issues `RESIZE_SURFACE` and swaps the `SCM_RIGHTS`
    memfd mapping atomically.
  - `onix_shim_poll_input(out_event, timeout_ms)` — pops decoded `POINTER`/`KEY`/`TOUCH`/`RESIZE`/`QUIT`
    events from the thread-safe ring queue.
  - `onix_shim_shutdown()` & `onix_shim_get_stats(out_stats)` — clean `DESTROY_SURFACE` teardown
    and telemetry.

#### `onix-ios-direct-exec` v0.3.0 Subcommands & `--shim-dylib`

```bash
# 1. Inspect the build plan (or compile locally using clang / zig cc + local SDK or RuntimeRoot)
onix-ios-direct-exec build-shim --dry-run
onix-ios-direct-exec build-shim --target ios-sim-arm64 -o ./libonix_direct_surface.dylib
# Or compile the Linux host self-test shared library directly:
onix-ios-direct-exec build-shim --target linux-hosttest -o ./libonix_direct_surface_hosttest.so

# 2. Validate a compiled shim dylib (strictly requires unencrypted arm64 PLATFORM_IOSSIMULATOR MH_DYLIB)
onix-ios-direct-exec inspect-shim ./libonix_direct_surface.dylib

# 3. Launch a UIKit/SwiftUI simulator app with Milestone 3 interpose (upgrades tier to
#    milestone3_interpose_ready without --allow-uikit-experimental; injects
#    DYLD_INSERT_LIBRARIES exclusively via guest `darling shell env ...`, NEVER host proc_env)
onix-ios-direct-exec run-with-surface /path/to/MyApp.app \
  --shim-dylib ./libonix_direct_surface.dylib \
  --window-bin "$(which onix-ios-window)" --width 834 --height 1194
```

Pure-sandbox verification is enforced by `nix/checks/layer-b2-m3-interpose-check.nix`, covering
`inspect-shim` (valid arm64 simulator `MH_DYLIB` vs encrypted/macOS/x86_64/non-dylib rejections),
`build-shim --dry-run` and live `--target linux-hosttest` compilation, `plan` / `run` /
`run-with-surface --shim-dylib` tier upgrade (`milestone3_interpose_ready`) and host-env isolation
(`DYLD_INSERT_LIBRARIES` exclusively inside `darling shell env ...`, never in host `os.environ`),
live end-to-end C11 `libonix_direct_surface_hosttest.so` → `onix-ios-direct-surface` →
`onix-ios-window-v1` BGRA + `SFBR` v3 ring exact FNV-1a pixel verification + `onix_shim_poll_input`
input relay + `LD_PRELOAD` constructor auto-activation, and the `Apache-2.0` closure firewall.
