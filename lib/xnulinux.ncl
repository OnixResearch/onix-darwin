# Linux-hosted XNU (xnulinux) contracts.
#
# Models an ARM64 Linux host running Apple's open-source XNU kernel directly at
# EL1 via `fki.ko` (GPL-2.0-only) and `xnu.ko` (APSL-2.0), supporting either:
# - `'puredarwin` (100% open-source `kc-free.bin` + HFS+ disk, CI-admissible), or
# - `'apple_macos` (operator-supplied BYO IPSW/disk + SHA-256 pinned kit).
#
# Security boundary: hosted XNU executes at EL1 inside Linux, so a compromised
# guest owns the host Linux kernel. Therefore `isolation_boundary` MUST be
# `'dedicated_vm` or `'dedicated_physical`; multi-tenant hosts are rejected.
#
# r[impl apple-interop.xnulinux-contract]
let contracts = import "contracts.ncl" in

let _sha256_hex_re = "^[0-9a-f]{64}$" in
let _hex_addr_re = "^0x[0-9a-fA-F]+$" in
let _secret_markers = ["begin private key", "authorization: bearer", "password=", "secret=", "token=", "/run/secrets"] in

let _has = fun field record => std.is_record record && std.record.has_field field record in

let _contains_secret = fun value =>
  if !std.is_string value then
    false
  else
    let lowered = std.string.lowercase value in
    std.array.any (fun marker => std.string.contains marker lowered) _secret_markers
in

let _is_public_ref = fun value =>
  std.is_string value
  && std.string.length value > 0
  && !(_contains_secret value)
  && !(std.string.contains "/nix/store/" value)
in

let _is_sha256_hex = fun value =>
  std.is_string value && std.string.is_match _sha256_hex_re value
in

let _is_hex_addr = fun value =>
  std.is_string value && std.string.is_match _hex_addr_re value
in

let _is_int_in_range = fun min max value =>
  std.is_number value && value >= min && value <= max && value % 1 == 0
in

let _default_non_claims = [
  "xnulinux runs XNU at EL1 inside Linux; tenant boundary is the outer VM or dedicated host",
  "configuration metadata does not prove kernel-module build, boot, or GPU acceleration",
  "apple_macos mode requires operator-supplied Apple binaries; OnixOS never ships or caches Apple IPSWs or kernelcaches",
  "current xnulinux macOS mode relaxes AMFI/SIP and uses an ephemeral keystore",
]
in

let _XnulinuxMode = [| 'puredarwin, 'apple_macos |] in
let _XnulinuxIsolationBoundary = [| 'dedicated_vm, 'dedicated_physical |] in
let _XnulinuxGpuBackend = [| 'off, 'virtio_venus, 'virgl_host |] in

let _XnulinuxCarveoutShape = {
  base_addr
    | doc "Physical base address for the FKI DRAM carve-out (hex string, e.g. 0x200000000)."
    | contracts.NonEmptyString
    | default
    = "0x200000000",
  size_mib
    | doc "Carved-out physical DRAM size in MiB (2048-65536) excluded from Linux via mem=."
    | contracts.PositiveInteger
    | default
    = 8192,
  linux_mem_mib
    | doc "RAM ceiling passed to the host Linux kernel via mem= in MiB (2048-262144)."
    | contracts.PositiveInteger
    | default
    = 8192,
}
in

let _XnulinuxAppleByoShape = {
  kit_version
    | doc "Pinned xnulinux kernel-kit identifier matching the macOS build (e.g. macos-27.2-26B123)."
    | contracts.NonEmptyString,
  kc_sha256
    | doc "Expected 64-lowercase-hex SHA-256 of Apple's kernelcache.release.vma2 verified by link.sh."
    | contracts.NonEmptyString,
  disk_ref
    | doc "Operator-local path or logical URI to the macOS APFS disk image (never a /nix/store path)."
    | contracts.NonEmptyString,
  trustcache_ref
    | doc "Operator-local path or logical URI to the Preboot static trustcache (never a /nix/store path)."
    | contracts.NonEmptyString,
}
in

let _XnulinuxConfigShape = {
  mode
    | doc "Hosted XNU mode: 'puredarwin (100% OSS default) or 'apple_macos (operator BYO Apple disk + kernelcache)."
    | _XnulinuxMode
    | default
    = 'puredarwin,
  isolation_boundary
    | doc "Mandatory host isolation boundary because xnu.ko executes at EL1 inside Linux: 'dedicated_vm or 'dedicated_physical."
    | _XnulinuxIsolationBoundary,
  cpus
    | doc "Hosted XNU vCPU count pinned to Linux kthreads (1-16)."
    | contracts.PositiveInteger
    | default
    = 2,
  memory_mib
    | doc "RAM handed to XNU inside the FKI carve-out in MiB (1024-65536; must be <= carveout.size_mib)."
    | contracts.PositiveInteger
    | default
    = 7900,
  vm16k
    | doc "Enable XNU 16 KiB VM pages over the 4 KiB Linux host granule (PAGE_RATIO=4)."
    | Bool
    | default
    = true,
  carveout
    | doc "Static FKI physical memory carve-out parameters for the host Linux boot command line."
    | _XnulinuxCarveoutShape
    | default
    = {},
  gpu
    | doc "Hosted GPU bridge backend: 'off (Mesa lavapipe CPU), 'virtio_venus (krunkit virtio-gpu), or 'virgl_host (bare-metal virglrenderer)."
    | _XnulinuxGpuBackend
    | default
    = 'off,
  apple_byo
    | doc "Operator-supplied Apple macOS artifact references. Required iff mode = 'apple_macos; forbidden for 'puredarwin."
    | _XnulinuxAppleByoShape
    | optional,
  support_bundle
    | doc "Optional support-bundle key resolved from mkFlake.xnulinuxSupport."
    | contracts.NonEmptyString
    | optional,
  non_claims
    | doc "Explicit non-claims separating xnulinux configuration intent from runtime, security, or Apple licensing proof."
    | Array contracts.NonEmptyString
    | default
    = _default_non_claims,
}
in

let _validate_xnulinux_config_fn = fun cfg =>
  if !std.is_record cfg then
    'Error { message = "xnulinux config must be a record" }
  else
    let mode = if _has "mode" cfg then cfg.mode else 'puredarwin in
    let cpus = if _has "cpus" cfg then cfg.cpus else 2 in
    let mem = if _has "memory_mib" cfg then cfg.memory_mib else 7900 in
    let carve = if _has "carveout" cfg then cfg.carveout else {} in
    let base_addr = if _has "base_addr" carve then carve.base_addr else "0x200000000" in
    let carve_size = if _has "size_mib" carve then carve.size_mib else 8192 in
    let linux_mem = if _has "linux_mem_mib" carve then carve.linux_mem_mib else 8192 in
    let has_byo = _has "apple_byo" cfg in
    let non_claims = if _has "non_claims" cfg then cfg.non_claims else _default_non_claims in
    let errors =
      (if !(_is_int_in_range 1 16 cpus) then ["cpus must be an integer between 1 and 16"] else [])
      @ (if !(_is_int_in_range 1024 65536 mem) then ["memory_mib must be an integer between 1024 and 65536"] else [])
      @ (if !(_is_hex_addr base_addr) then ["carveout.base_addr must be a 0x-prefixed hex address"] else [])
      @ (if !(_is_int_in_range 2048 65536 carve_size) then ["carveout.size_mib must be an integer between 2048 and 65536"] else [])
      @ (if !(_is_int_in_range 2048 262144 linux_mem) then ["carveout.linux_mem_mib must be an integer between 2048 and 262144"] else [])
      @ (if std.is_number mem && std.is_number carve_size && mem > carve_size then ["memory_mib (%{std.to_string mem}) exceeds carveout.size_mib (%{std.to_string carve_size})"] else [])
      @ (if mode == 'apple_macos && !has_byo then ["mode = 'apple_macos requires an apple_byo artifact contract"] else [])
      @ (if mode == 'puredarwin && has_byo then ["mode = 'puredarwin must not declare apple_byo"] else [])
      @ (
        if has_byo then
          let byo = cfg.apple_byo in
          (if !(_is_public_ref byo.kit_version) then ["apple_byo.kit_version must be a public non-empty string without /nix/store or secrets"] else [])
          @ (if !(_is_sha256_hex byo.kc_sha256) then ["apple_byo.kc_sha256 must be 64 lowercase hex characters"] else [])
          @ (if !(_is_public_ref byo.disk_ref) then ["apple_byo.disk_ref must be an operator-local ref without /nix/store or secrets"] else [])
          @ (if !(_is_public_ref byo.trustcache_ref) then ["apple_byo.trustcache_ref must be an operator-local ref without /nix/store or secrets"] else [])
        else
          []
      )
      @ (
        if !std.is_array non_claims || std.array.length non_claims == 0 || !(std.array.all _is_public_ref non_claims) then
          ["non_claims must be a non-empty array of public strings"]
        else
          []
      )
    in
    if std.array.length errors > 0 then
      'Error { message = std.string.join "; " errors }
    else
      'Ok
in

let _validate_xnulinux_host_fn = fun machine =>
  if !(_has "xnulinux" machine) then
    'Ok
  else
    let sys = if _has "system" machine then machine.system else "" in
    let cls = if _has "class" machine then machine.class else 'nixos in
    let allowed_classes = ['nixos, 'apple_silicon, 'onixos] in
    if sys != "aarch64-linux" then
      'Error { message = "xnulinux requires an aarch64-linux host with FEAT_PAuth, got system '%{sys}'" }
    else if !(std.array.elem cls allowed_classes) then
      'Error { message = "xnulinux requires host class nixos, apple_silicon, or onixos, got '%{std.to_string cls}'" }
    else
      'Ok
in

{
  XnulinuxMode
    | doc "Hosted XNU guest mode: 'puredarwin (OSS default) or 'apple_macos (operator BYO)."
    = _XnulinuxMode,

  XnulinuxIsolationBoundary
    | doc "Required host isolation boundary for EL1 XNU hosting."
    = _XnulinuxIsolationBoundary,

  XnulinuxGpuBackend
    | doc "GPU bridge backend for xnulinux: 'off, 'virtio_venus, or 'virgl_host."
    = _XnulinuxGpuBackend,

  XnulinuxCarveout
    | doc "Static physical DRAM carve-out configuration for fki.ko."
    = _XnulinuxCarveoutShape,

  XnulinuxAppleByo
    | doc "Operator-supplied Apple macOS artifact references for mode = 'apple_macos."
    = _XnulinuxAppleByoShape,

  default_non_claims
    | doc "Default non-claims recorded on xnulinux configurations."
    = _default_non_claims,

  XnulinuxConfig
    | doc m%"
      Validated Linux-hosted XNU configuration attached as `Machine.xnulinux`
      on an `aarch64-linux` host. Enforces isolation boundary, memory carve-out
      bounds, and strict PureDarwin vs BYO Apple macOS separation.
    "%
    =
      std.contract.custom (fun label value =>
        let checked = value | _XnulinuxConfigShape in
        _validate_xnulinux_config_fn checked
        |> match {
          'Ok => 'Ok checked,
          'Error e => label |> std.contract.label.with_message "XnulinuxConfig: %{e.message}" |> std.contract.blame,
        }
      ),

  _validate_xnulinux_config
    | doc "Raw validator for unit tests."
    | not_exported
    = _validate_xnulinux_config_fn,

  _validate_xnulinux_host
    | doc "Raw machine-level validator for unit tests."
    | not_exported
    = _validate_xnulinux_host_fn,

  XnulinuxRequiresArm64Linux
    | doc "Machine-level validator: Machine.xnulinux requires an aarch64-linux nixos/apple_silicon/onixos host."
    = std.contract.from_validator _validate_xnulinux_host_fn,
}
