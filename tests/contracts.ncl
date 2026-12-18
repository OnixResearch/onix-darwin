# SPDX-License-Identifier: Apache-2.0
# Pure Nickel contract test suite for onix-darwin.
# Run with: `nickel eval tests/contracts.ncl`
#
# Tests positive acceptance (via contract application `| Contract`) and negative
# rejection (via raw `_validate_*` / `_is_valid_*` predicates, since contract
# blame is uncatchable inside `nickel eval`) across all contracts exported by
# `lib/darwin.ncl` and `lib/contracts.ncl`.
let contracts = import "../lib/contracts.ncl" in
let darwin = import "../lib/darwin.ncl" in

let av = darwin.apple_vault in
let db = darwin.device_backend in
let x86 = darwin.x86sim in
let vp = darwin.vphone in
let hk = darwin.hakios in
let xnu = darwin.xnulinux in
let dvm = darwin.darwin_vm in
let kern = darwin.kernarium in
let m2v = darwin.metal2vulkan in

let valid_sha = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef" in

let is_ok = fun res =>
  res
  |> match {
    'Ok => true,
    'Error _ => false,
  }
in

let is_err_containing = fun needle res =>
  res
  |> match {
    'Ok => false,
    'Error e => std.string.contains needle e.message,
  }
in

{
  tests =
    [
      # =====================================================================
      # 1. Shared primitives (`lib/contracts.ncl`)
      # =====================================================================
      (("hello" | contracts.NonEmptyString) == "hello"),
      (contracts._is_valid_non_empty_string "" == false),
      (contracts._is_valid_non_empty_string 42 == false),

      ((1 | contracts.PositiveInteger) == 1),
      ((4096 | contracts.PositiveInteger) == 4096),
      (contracts._is_valid_positive_integer 0 == false),
      (contracts._is_valid_positive_integer (-5) == false),
      (contracts._is_valid_positive_integer 2.5 == false),

      ((valid_sha | contracts.Sha256Hex) == valid_sha),
      (contracts._is_valid_sha256_hex "deadbeef" == false),
      (contracts._is_valid_sha256_hex "0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF" == false),

      (("/var/lib/onix-darwin/vault/ios.ipsw" | contracts.PublicRef) == "/var/lib/onix-darwin/vault/ios.ipsw"),
      (contracts._is_valid_public_ref "/nix/store/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-ios.ipsw" == false),
      (contracts._is_valid_public_ref "Authorization: Bearer secret-token" == false),
      (contracts._is_valid_public_ref "/run/secrets/apple-key" == false),
      (contracts._is_valid_public_ref "password=hunter2" == false),

      # =====================================================================
      # 2. Barrel export (`lib/darwin.ncl`)
      # =====================================================================
      (std.record.has_field "apple_vault" darwin),
      (std.record.has_field "device_backend" darwin),
      (std.record.has_field "x86sim" darwin),
      (std.record.has_field "vphone" darwin),
      (std.record.has_field "hakios" darwin),
      (std.record.has_field "xnulinux" darwin),
      (std.record.has_field "darwin_vm" darwin),
      (std.record.has_field "kernarium" darwin),
      (std.record.has_field "metal2vulkan" darwin),

      # =====================================================================
      # 3. `lib/apple-vault.ncl` (`onix-apple-vault-manifest-v1`)
      # =====================================================================
      # Positive: default empty manifest
      (
        let m = {} | av.AppleVaultManifest in
        m.schema == "onix-apple-vault-manifest-v1"
        && std.array.length m.assets == 0
        && std.array.length m.non_claims > 0
      ),
      # Positive: full manifest exercising all 5 valid asset kinds
      (
        let m =
          {
            schema = "onix-apple-vault-manifest-v1",
            vault_root = "/var/lib/onix-darwin/vault",
            assets = [
              { id = "ios-ipsw", kind = 'ipsw, path = "ipsw/iPhone12,1_27.2.ipsw", sha256 = valid_sha, os_version = "27.2", build_id = "24B119" },
              { id = "ios-sim", kind = 'simulator_runtime, path = "simulators/iOS_27.2.simruntime", sha256 = valid_sha },
              { id = "ios-sdk", kind = 'sdk, path = "sdks/iPhoneOS16.5.sdk", sha256 = valid_sha },
              { id = "sample-app", kind = 'ipa, path = "ipas/DemoApp.ipa", sha256 = valid_sha, notes = "unsigned local build" },
              { id = "preboot-tc", kind = 'trustcache, path = "vphone/static.trustcache", sha256 = valid_sha },
            ],
          } | av.AppleVaultManifest
        in
        std.array.length m.assets == 5
      ),
      # Negative: wrong schema version
      (
        av._validate_apple_vault_manifest { schema = "onix-apple-vault-manifest-v2", assets = [] }
        |> is_err_containing "onix-apple-vault-manifest-v1"
      ),
      # Negative: /nix/store/ path in asset
      (
        av._validate_apple_vault_manifest {
          schema = "onix-apple-vault-manifest-v1",
          assets = [
            { id = "bad-ipsw", kind = 'ipsw, path = "/nix/store/00000000000000000000000000000000-ios.ipsw", sha256 = valid_sha },
          ],
        }
        |> is_err_containing "/nix/store/"
      ),
      # Negative: /nix/store/ in vault_root
      (
        av._validate_apple_vault_manifest {
          schema = "onix-apple-vault-manifest-v1",
          vault_root = "/nix/store/forbidden-vault",
          assets = [],
        }
        |> is_err_containing "vault_root"
      ),
      # Negative: secret marker in asset path or notes
      (
        av._validate_apple_vault_manifest {
          schema = "onix-apple-vault-manifest-v1",
          assets = [
            { id = "bad-secret", kind = 'ipa, path = "/run/secrets/app.ipa", sha256 = valid_sha },
          ],
        }
        |> is_err_containing "asset.path"
      ),
      (
        av._validate_apple_vault_manifest {
          schema = "onix-apple-vault-manifest-v1",
          assets = [
            { id = "bad-note", kind = 'ipa, path = "ipas/app.ipa", sha256 = valid_sha, notes = "token=abc123" },
          ],
        }
        |> is_err_containing "asset.notes"
      ),
      # Negative: invalid asset kind
      (
        av._validate_apple_vault_manifest {
          schema = "onix-apple-vault-manifest-v1",
          assets = [
            { id = "bad-kind", kind = 'dmg, path = "ipsw/foo.dmg", sha256 = valid_sha },
          ],
        }
        |> is_err_containing "asset.kind"
      ),
      # Negative: invalid sha256
      (
        av._validate_apple_vault_manifest {
          schema = "onix-apple-vault-manifest-v1",
          assets = [
            { id = "bad-sha", kind = 'sdk, path = "sdks/iPhoneOS.sdk", sha256 = "not-a-sha256" },
          ],
        }
        |> is_err_containing "asset.sha256"
      ),
      # Negative: empty non_claims
      (
        av._validate_apple_vault_manifest {
          schema = "onix-apple-vault-manifest-v1",
          assets = [],
          non_claims = [],
        }
        |> is_err_containing "non_claims"
      ),

      # =====================================================================
      # 4. `lib/x86sim.ncl` (`x86Sim` + `agent-sim`)
      # =====================================================================
      # Positive: defaults
      (
        let cfg = {} | x86.X86simConfig in
        cfg.arch == 'x86_64
        && cfg.runtime_family == 'ios
        && cfg.fidelity == 'default
        && cfg.wayland_bridge.enabled == true
        && cfg.wayland_bridge.protocol == "onix-ios-window-v1"
        && cfg.agent_sim.gpl_patches_stripped == true
        && std.array.length cfg.non_claims > 0
      ),
      # Positive: explicit fidelity & runtime families + operator-local runtime paths
      (
        let c1 =
          {
            arch = 'x86_64,
            runtime_family = 'visionos,
            fidelity = 'high,
            gpu_backend = 'vulkan,
            runtime_root = "/var/lib/onix-darwin/vault/simulators/visionOS_27.2",
            device_set_path = "/var/lib/onix-darwin/x86sim/devices",
            wayland_bridge = {
              enabled = true,
              socket_path = "/run/user/1000/onix-x86sim.sock",
              simfb_ring_path = "/dev/shm/x86sim-fb",
              simhid_socket_path = "/run/user/1000/simhid.sock",
            },
          } | x86.X86simConfig
        in
        let c2 = { runtime_family = 'watchos, fidelity = 'compact, gpu_backend = 'lavapipe } | x86.X86simConfig in
        c1.fidelity == 'high && c2.fidelity == 'compact
      ),
      # Negative: arch != 'x86_64
      (
        x86._validate_x86sim_config { arch = 'aarch64 }
        |> is_err_containing "'x86_64"
      ),
      # Negative: /nix/store/ in runtime_root
      (
        x86._validate_x86sim_config {
          arch = 'x86_64,
          runtime_root = "/nix/store/00000000000000000000000000000000-iOS.simruntime",
        }
        |> is_err_containing "runtime_root"
      ),
      # Negative: /nix/store/ in wayland_bridge.simfb_ring_path
      (
        x86._validate_x86sim_config {
          wayland_bridge = {
            enabled = true,
            simfb_ring_path = "/nix/store/forbidden-ring",
          },
        }
        |> is_err_containing "simfb_ring_path"
      ),
      # Negative: wrong wayland_bridge protocol
      (
        x86._validate_x86sim_config {
          wayland_bridge = {
            enabled = true,
            protocol = "raw-vnc-v0",
          },
        }
        |> is_err_containing "onix-ios-window-v1"
      ),
      # Negative: GPL patches not stripped from Apache-2.0 agent-sim
      (
        x86._validate_x86sim_config {
          agent_sim = { gpl_patches_stripped = false },
        }
        |> is_err_containing "gpl_patches_stripped"
      ),
      # Negative: empty non_claims
      (
        x86._validate_x86sim_config { non_claims = [] }
        |> is_err_containing "non_claims"
      ),
      # Host validator: accepts x86_64-linux nixos, rejects aarch64-linux and aarch64-darwin
      (is_ok (x86._validate_x86sim_host { system = "x86_64-linux", class = 'nixos, x86sim = {} })),
      (
        x86._validate_x86sim_host { system = "aarch64-linux", class = 'nixos, x86sim = {} }
        |> is_err_containing "x86_64-linux"
      ),
      (
        x86._validate_x86sim_host { system = "aarch64-darwin", class = 'darwin, x86sim = {} }
        |> is_err_containing "x86_64-linux"
      ),

      # =====================================================================
      # 5. `lib/vphone.ncl` (`vphone-linux`)
      # =====================================================================
      # Positive: default TCG + onix_window_bridge
      (
        let cfg = {} | vp.VphoneConfig in
        cfg.accel == 'tcg
        && cfg.vgpu_mode == 'onix_window_bridge
        && cfg.agpl_isolation_mode == 'out_of_process_ipc
        && cfg.network_exposed == false
        && std.array.length cfg.non_claims > 0
      ),
      # Positive: KVM + reims_window + network_exposed with AGPL source offer URL + BYO IPSW
      (
        let cfg =
          {
            accel = 'kvm,
            vgpu_mode = 'reims_window,
            agpl_isolation_mode = 'out_of_process_ipc,
            network_exposed = true,
            agpl_source_offer_url = "https://source.example.org/onix-darwin/qemu-vphone-src.tar.zst",
            memory_mib = 8192,
            cpus = 6,
            vsock_cid = 42,
            byo_artifacts = {
              ipsw_ref = "/var/lib/onix-darwin/vault/ipsw/iPhone14,2_27.2.ipsw",
              ipsw_sha256 = valid_sha,
              disk_ref = "/var/lib/onix-darwin/vault/vphone/disk.img",
            },
          } | vp.VphoneConfig
        in
        cfg.accel == 'kvm && cfg.network_exposed == true
      ),
      # Negative: agpl_isolation_mode != 'out_of_process_ipc
      (
        vp._validate_vphone_config { agpl_isolation_mode = 'in_process }
        |> is_err_containing "out_of_process_ipc"
      ),
      # Negative: network_exposed = true without agpl_source_offer_url
      (
        vp._validate_vphone_config { network_exposed = true }
        |> is_err_containing "agpl_source_offer_url"
      ),
      # Negative: network_exposed = true with non-HTTP agpl_source_offer_url
      (
        vp._validate_vphone_config {
          network_exposed = true,
          agpl_source_offer_url = "file:///tmp/source.tar.gz",
        }
        |> is_err_containing "http(s)://"
      ),
      # Negative: /nix/store/ in BYO IPSW path
      (
        vp._validate_vphone_config {
          byo_artifacts = {
            ipsw_ref = "/nix/store/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-iphone.ipsw",
          },
        }
        |> is_err_containing "ipsw_ref"
      ),
      # Negative: reserved vsock_cid < 3
      (
        vp._validate_vphone_config { vsock_cid = 2 }
        |> is_err_containing "vsock_cid"
      ),
      # Negative: empty non_claims
      (
        vp._validate_vphone_config { non_claims = [] }
        |> is_err_containing "non_claims"
      ),
      # Host validator: TCG allowed on x86_64-linux, KVM requires aarch64-linux
      (is_ok (vp._validate_vphone_host { system = "x86_64-linux", class = 'nixos, vphone = { accel = 'tcg } })),
      (is_ok (vp._validate_vphone_host { system = "aarch64-linux", class = 'apple_silicon, vphone = { accel = 'kvm } })),
      (
        vp._validate_vphone_host { system = "x86_64-linux", class = 'nixos, vphone = { accel = 'kvm } }
        |> is_err_containing "aarch64-linux"
      ),
      (
        vp._validate_vphone_host { system = "aarch64-darwin", class = 'darwin, vphone = { accel = 'tcg } }
        |> is_err_containing "Linux host"
      ),

      # =====================================================================
      # 6. `lib/hakios.ncl` (HakiOS QEMU OSS + Snapdragon RAM boot)
      # =====================================================================
      # Positive: default qemu_oss
      (
        let cfg = {} | hk.HakiosConfig in
        cfg.mode == 'qemu_oss
        && cfg.apfs_rw_enabled == true
        && cfg.metal_backend == 'software
        && cfg.xnu_opencore_vendored == false
        && std.array.length cfg.non_claims > 0
      ),
      # Positive: snapdragon_ram_boot with adreno_a6xx and BYO SDK/IPSW outside /nix/store/
      (
        let cfg =
          {
            mode = 'snapdragon_ram_boot,
            apfs_rw_enabled = true,
            metal_backend = 'adreno_a6xx,
            xnu_opencore_vendored = false,
            device_profile = "renoir",
            byo_artifacts = {
              apple_sdk_ref = "/var/lib/onix-darwin/vault/sdks/iPhoneOS16.5.sdk",
              ipsw_ref = "/var/lib/onix-darwin/vault/ipsw/iPhone12,1_27.2.ipsw",
              ipsw_sha256 = valid_sha,
              rootfs_apfs_ref = "/var/lib/onix-darwin/vault/hakios/root.apfs",
            },
          } | hk.HakiosConfig
        in
        cfg.mode == 'snapdragon_ram_boot && cfg.metal_backend == 'adreno_a6xx
      ),
      # Negative: HARD BLOCK on xnu_opencore_vendored = true
      (
        hk._validate_hakios_config { xnu_opencore_vendored = true }
        |> is_err_containing "xnu_opencore_vendored"
      ),
      # Negative: adreno_a6xx rejected on qemu_oss
      (
        hk._validate_hakios_config { mode = 'qemu_oss, metal_backend = 'adreno_a6xx }
        |> is_err_containing "adreno_a6xx"
      ),
      # Negative: snapdragon_ram_boot requires device_profile
      (
        hk._validate_hakios_config { mode = 'snapdragon_ram_boot }
        |> is_err_containing "device_profile"
      ),
      # Negative: /nix/store/ in BYO Apple SDK path
      (
        hk._validate_hakios_config {
          byo_artifacts = {
            apple_sdk_ref = "/nix/store/00000000000000000000000000000000-iPhoneOS16.5.sdk",
          },
        }
        |> is_err_containing "apple_sdk_ref"
      ),
      # Negative: /nix/store/ in BYO IPSW path
      (
        hk._validate_hakios_config {
          byo_artifacts = {
            ipsw_ref = "/nix/store/00000000000000000000000000000000-ios.ipsw",
          },
        }
        |> is_err_containing "ipsw_ref"
      ),
      # Negative: empty non_claims
      (
        hk._validate_hakios_config { non_claims = [] }
        |> is_err_containing "non_claims"
      ),
      # Host validator: accepts Linux, rejects Darwin
      (is_ok (hk._validate_hakios_host { system = "aarch64-linux", class = 'nixos, hakios = {} })),
      (
        hk._validate_hakios_host { system = "aarch64-darwin", class = 'darwin, hakios = {} }
        |> is_err_containing "Linux host"
      ),

      # =====================================================================
      # 7. Existing contracts via `lib/darwin.ncl` barrel (`xnulinux`, `darwin_vm`, `kernarium`)
      # =====================================================================
      (
        let cfg = { isolation_boundary = 'dedicated_vm } | xnu.XnulinuxConfig in
        cfg.mode == 'puredarwin
      ),
      (
        xnu._validate_xnulinux_config { isolation_boundary = 'dedicated_vm, mode = 'apple_macos }
        |> is_err_containing "apple_byo"
      ),
      (
        let cfg = { machine = 'vresearch, guest_os = 'puredarwin } | dvm.DarwinVmConfig in
        cfg.machine == 'vresearch
      ),
      (
        dvm._validate_darwin_vm_host { system = "x86_64-linux", class = 'nixos, darwin_vm = { pvg = 'reims } }
        |> is_err_containing "reims"
      ),
      (
        let cfg = { guest_kind = 'linux_uml, host_platform = 'ios_device } | kern.KernariumConfig in
        cfg.guest_page_size_kib == 4
      ),
      (
        kern._validate_kernarium_config { distribution = { method = 'app_store } }
        |> is_err_containing "app_store"
      ),

      # =====================================================================
      # 8. `lib/device-backend.ncl` (Unified DeviceBackend control plane & MCP)
      # =====================================================================
      # Positive: defaults
      (
        let cfg = {} | db.DeviceBackendConfig in
        cfg.selection_mode == 'auto
        && cfg.isolation_boundary == 'out_of_process_ipc
        && cfg.protocol == "onix-ios-window-v1"
        && cfg.mcp.enabled == true
        && cfg.mcp.framing == 'auto
        && std.array.length cfg.mcp.tools == 7
        && std.array.length cfg.priority_order == 4
        && std.array.length cfg.non_claims > 0
      ),
      # Positive: explicit selection + all 4 runtime endpoints (zero /nix/store/)
      (
        let cfg =
          {
            selection_mode = 'explicit,
            preferred_backend = 'vphone,
            priority_order = ['vphone, 'x86sim, 'xnulinux, 'remote_mac],
            isolation_boundary = 'out_of_process_ipc,
            mcp = { enabled = true, framing = 'content_length },
            endpoints = {
              x86sim = {
                simfb_ring_path = "/dev/shm/x86sim-fb",
                simhid_socket_path = "/run/user/1000/simhid.sock",
                agent_sim_bin = "agent-sim",
              },
              vphone = {
                qmp_socket_path = "/run/onix-vphone/qmp.sock",
                vphoned_vsock = "3:1339",
              },
              xnulinux = {
                fb_dump_path = "/var/tmp/xnu-fb",
                input_in_path = "/var/tmp/xnu-input",
                control_socket_path = "/run/onix-xnulinux/ctl.sock",
                fb_width = 1280,
                fb_height = 800,
              },
              remote_mac = {
                host = "mac-studio",
                respect_tcc = true,
              },
            },
          } | db.DeviceBackendConfig
        in
        cfg.preferred_backend == 'vphone && cfg.endpoints.remote_mac.respect_tcc == true
      ),
      # Negative: license firewall rejects 'in_process linking
      (
        db._validate_device_backend_config { isolation_boundary = 'in_process }
        |> is_err_containing "in_process"
      ),
      # Negative: explicit selection requires preferred_backend
      (
        db._validate_device_backend_config { selection_mode = 'explicit }
        |> is_err_containing "preferred_backend"
      ),
      # Negative: duplicate backends in priority_order
      (
        db._validate_device_backend_config { priority_order = ['x86sim, 'vphone, 'x86sim] }
        |> is_err_containing "duplicate"
      ),
      # Negative: wrong protocol
      (
        db._validate_device_backend_config { protocol = "raw-vnc" }
        |> is_err_containing "onix-ios-window-v1"
      ),
      # Negative: remote_mac.respect_tcc = false rejected (never bypass macOS TCC)
      (
        db._validate_device_backend_config {
          endpoints = {
            remote_mac = { host = "mac-studio", respect_tcc = false },
          },
        }
        |> is_err_containing "respect_tcc"
      ),
      # Negative: /nix/store/ path in vphone qmp_socket_path or x86sim simfb_ring_path
      (
        db._validate_device_backend_config {
          endpoints = {
            vphone = { qmp_socket_path = "/nix/store/00000000000000000000000000000000-qemu-vphone/qmp.sock" },
          },
        }
        |> is_err_containing "qmp_socket_path"
      ),
      (
        db._validate_device_backend_config {
          endpoints = {
            x86sim = { x86sim_bin = "/nix/store/00000000000000000000000000000000-x86sim/bin/x86sim" },
          },
        }
        |> is_err_containing "x86sim_bin"
      ),
      # Negative: empty non_claims
      (
        db._validate_device_backend_config { non_claims = [] }
        |> is_err_containing "non_claims"
      ),
      # Host compat validator: x86sim explicit requires x86_64-linux; remote_mac works on all 3 systems
      (is_ok (db._validate_device_backend_host { system = "x86_64-linux", device_backend = { selection_mode = 'explicit, preferred_backend = 'x86sim } })),
      (is_ok (db._validate_device_backend_host { system = "aarch64-darwin", device_backend = { selection_mode = 'explicit, preferred_backend = 'remote_mac } })),
      (
        db._validate_device_backend_host { system = "aarch64-linux", device_backend = { selection_mode = 'explicit, preferred_backend = 'x86sim } }
        |> is_err_containing "x86_64-linux"
      ),
      (
        db._validate_device_backend_host { system = "aarch64-darwin", device_backend = { selection_mode = 'explicit, preferred_backend = 'vphone } }
        |> is_err_containing "Linux host"
      ),

      # =====================================================================
      # 9. `lib/metal2vulkan.ncl` (Shared GPU convergence layer)
      # =====================================================================
      (
        let cfg = {} | m2v.Metal2VulkanConfig in
        cfg.vulkan_min_version == "1.3"
        && cfg.require_astc_ldr == true
        && cfg.require_etc2 == true
        && cfg.icd_profile == 'radv
        && cfg.consumer_stack == 'shared
        && std.array.length cfg.non_claims > 0
      ),
      (
        let c1 = { vulkan_min_version = "1.3.280", icd_profile = 'nvidia, consumer_stack = 'vphone, icd_manifest_path = "/run/opengl-driver/share/vulkan/icd.d/nvidia_icd.aarch64.json" } | m2v.Metal2VulkanConfig in
        let c2 = { vulkan_min_version = "1.2", icd_profile = 'lavapipe, consumer_stack = 'x86sim, require_astc_ldr = false } | m2v.Metal2VulkanConfig in
        let c3 = { icd_profile = 'moltenvk, consumer_stack = 'xnulinux } | m2v.Metal2VulkanConfig in
        c1.icd_profile == 'nvidia && c2.icd_profile == 'lavapipe && c3.icd_profile == 'moltenvk
      ),
      (
        m2v._validate_metal2vulkan_config { vulkan_min_version = "1.1" }
        |> is_err_containing "vulkan_min_version"
      ),
      (
        m2v._validate_metal2vulkan_config { icd_manifest_path = "/nix/store/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-icd.json" }
        |> is_err_containing "icd_manifest_path"
      ),
      (
        m2v._validate_metal2vulkan_config { non_claims = [] }
        |> is_err_containing "non_claims"
      ),
      (is_ok (m2v._validate_metal2vulkan_host { system = "x86_64-linux", metal2vulkan = { icd_profile = 'radv } })),
      (is_ok (m2v._validate_metal2vulkan_host { system = "aarch64-linux", metal2vulkan = { icd_profile = 'nvidia } })),
      (is_ok (m2v._validate_metal2vulkan_host { system = "aarch64-darwin", metal2vulkan = { icd_profile = 'moltenvk } })),
      (
        m2v._validate_metal2vulkan_host { system = "x86_64-linux", metal2vulkan = { icd_profile = 'moltenvk } }
        |> is_err_containing "aarch64-darwin"
      ),
      (
        m2v._validate_metal2vulkan_host { system = "aarch64-darwin", metal2vulkan = { icd_profile = 'radv } }
        |> is_err_containing "Linux host"
      ),
    ]
    |> std.test.assert_all,
}
