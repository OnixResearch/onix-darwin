# Kernarium / Andarium (Linux & Android on iOS/macOS) contracts.
#
# Models an Apple ARM64 host (iOS 26+ device, iOS Simulator, or macOS 27+)
# hosting an OnixOS Linux 6.18 User-Mode Linux guest (`'linux_uml`) or an
# Android 17 / LineageOS 24 guest (`'andarium_android`) via the Kernarium
# runtime (`imxieyi/Kernarium`).
#
# Enforces Kernarium's verified runtime invariants:
# - 4 KiB guest pages inside 16 KiB Apple host pages;
# - 64 MiB guest memory steps, 512..9152 MiB ceiling on iOS devices (14 GiB
#   signed envelope), up to 65536 MiB on macOS;
# - 1..8 vCPUs (`application_vcpu_limit`);
# - explicit rejection of App Store distribution (Apple Guidelines 2.5.2 & 1.1).
#
# r[impl apple-interop.kernarium-contract]
let contracts = import "contracts.ncl" in

let _abi_fp_re = "^[0-9a-f]{16}$" in
let _secret_markers = ["begin private key", "authorization: bearer", "password=", "secret=", "token=", "/run/secrets"] in

let _has = fun field record => std.is_record record && std.record.has_field field record in

let _contains_secret = fun value =>
  if !std.is_string value then
    false
  else
    let lowered = std.string.lowercase value in
    std.array.any (fun marker => std.string.contains marker lowered) _secret_markers
in

let _is_public_str = fun value =>
  std.is_string value
  && std.string.length value > 0
  && !(_contains_secret value)
  && !(std.string.contains "/nix/store/" value)
in

let _is_int_in_range = fun min max value =>
  std.is_number value && value >= min && value <= max && value % 1 == 0
in

let _default_non_claims = [
  "kernarium payload metadata does not sign an IPA, satisfy Apple Developer provisioning, or prove iOS Jetsam survival",
  "userspace executes via interpreter unless optional JIT is attached (e.g. StikDebug on iOS)",
  "App Store distribution is prohibited by Apple App Review Guidelines 2.5.2 and 1.1; sideloading or local Xcode signing is required",
]
in

let _KernariumGuestKind = [| 'linux_uml, 'andarium_android |] in
let _KernariumHostPlatform = [| 'ios_device, 'ios_simulator, 'macos_arm64 |] in
let _KernariumGuestArch = [| 'aarch64, 'armv7l, 'x86_64 |] in
let _KernariumExecutionMode = [| 'interpreter, 'jit_optional |] in
let _KernariumDistributionMethod = [| 'sideload_altstore, 'sideload_sidestore, 'xcode_local, 'macos_native, 'app_store |] in

let _KernariumGraphicsShape = {
  vulkan_kosmickrisp
    | doc "Enable Vulkan 1.4 via KosmicKrisp (Vulkan-to-Metal translation)."
    | Bool
    | default
    = true,
  opengl_zink
    | doc "Enable OpenGL 4.6 / GLES 3.2 via Zink over KosmicKrisp."
    | Bool
    | default
    = true,
  videotoolbox
    | doc "Enable hardware H.264/HEVC/VP9 decode & encode via Apple VideoToolbox."
    | Bool
    | default
    = true,
  metal4_required
    | doc "Require Metal 4 GPU family (A14+ / Apple Silicon) on physical hosts."
    | Bool
    | default
    = true,
}
in

let _KernariumDistributionShape = {
  method
    | doc "Delivery mechanism: sideload_altstore, sideload_sidestore, xcode_local, or macos_native ('app_store is rejected)."
    | _KernariumDistributionMethod
    | default
    = 'sideload_altstore,
  increased_memory_limit
    | doc "Request com.apple.developer.kernel.increased-memory-limit entitlement on iOS."
    | Bool
    | default
    = true,
  extended_virtual_addressing
    | doc "Request optional com.apple.developer.kernel.extended-virtual-addressing entitlement."
    | Bool
    | default
    = false,
}
in

let _KernariumConfigShape = {
  guest_kind
    | doc "Guest runtime profile: 'linux_uml (OnixOS/Linux 6.18 UML) or 'andarium_android (Android 17 / LineageOS 24)."
    | _KernariumGuestKind
    | default
    = 'linux_uml,
  host_platform
    | doc "Apple host target: 'ios_device (iOS 26+), 'ios_simulator, or 'macos_arm64 (macOS 27+)."
    | _KernariumHostPlatform
    | default
    = 'ios_device,
  guest_arch
    | doc "Guest userspace ISA: 'aarch64, 'armv7l, or 'x86_64 ('andarium_android requires 'aarch64)."
    | _KernariumGuestArch
    | default
    = 'aarch64,
  guest_page_size_kib
    | doc "Guest page size in KiB. Must be 4 (Kernarium maps 4 KiB guest pages inside 16 KiB Apple host pages)."
    | contracts.PositiveInteger
    | default
    = 4,
  execution_mode
    | doc "Userspace execution mode: 'interpreter (no JIT needed) or 'jit_optional (StikDebug / macOS JIT)."
    | _KernariumExecutionMode
    | default
    = 'interpreter,
  memory_mib
    | doc "Guest RAM ceiling in MiB: multiple of 64, 512..9152 on iOS device/simulator, 512..65536 on macOS."
    | contracts.PositiveInteger
    | default
    = 2048,
  cpus
    | doc "Guest vCPU count (1-8, bounded by Kernarium application_vcpu_limit)."
    | contracts.PositiveInteger
    | default
    = 4,
  abi_fingerprint
    | doc "Optional 16-lowercase-hex SHA-256 fingerprint pinning Kernarium's kernel/common/abi/identity.env."
    | contracts.NonEmptyString
    | optional,
  graphics
    | doc "Graphics and video acceleration configuration."
    | _KernariumGraphicsShape
    | default
    = {},
  distribution
    | doc "Apple signing and sideloading distribution metadata."
    | _KernariumDistributionShape
    | default
    = {},
  support_bundle
    | doc "Optional support-bundle key resolved from mkFlake.kernariumSupport."
    | contracts.NonEmptyString
    | optional,
  non_claims
    | doc "Explicit non-claims separating payload generation from Apple signing and Jetsam proof."
    | Array contracts.NonEmptyString
    | default
    = _default_non_claims,
}
in

let _validate_kernarium_config_fn = fun cfg =>
  if !std.is_record cfg then
    'Error { message = "kernarium config must be a record" }
  else
    let kind = if _has "guest_kind" cfg then cfg.guest_kind else 'linux_uml in
    let plat = if _has "host_platform" cfg then cfg.host_platform else 'ios_device in
    let arch = if _has "guest_arch" cfg then cfg.guest_arch else 'aarch64 in
    let page_kib = if _has "guest_page_size_kib" cfg then cfg.guest_page_size_kib else 4 in
    let mem = if _has "memory_mib" cfg then cfg.memory_mib else 2048 in
    let cpus = if _has "cpus" cfg then cfg.cpus else 4 in
    let dist = if _has "distribution" cfg then cfg.distribution else {} in
    let method = if _has "method" dist then dist.method else 'sideload_altstore in
    let max_mem = if plat == 'macos_arm64 then 65536 else 9152 in
    let non_claims = if _has "non_claims" cfg then cfg.non_claims else _default_non_claims in
    let errors =
      (if page_kib != 4 then ["guest_page_size_kib must be 4 (Kernarium maps 4 KiB guest pages inside 16 KiB Apple host pages)"] else [])
      @ (if !(_is_int_in_range 1 8 cpus) then ["cpus must be an integer between 1 and 8"] else [])
      @ (if !(_is_int_in_range 512 max_mem mem) then ["memory_mib must be an integer between 512 and %{std.to_string max_mem} for host_platform = '%{std.to_string plat}'"] else [])
      @ (if std.is_number mem && mem % 64 != 0 then ["memory_mib (%{std.to_string mem}) must be a multiple of 64 MiB (Kernarium guest_memory_admitted invariant)"] else [])
      @ (if kind == 'andarium_android && arch != 'aarch64 then ["guest_kind = 'andarium_android requires guest_arch = 'aarch64"] else [])
      @ (if method == 'app_store then ["distribution.method = 'app_store is rejected: Apple App Review Guidelines 2.5.2 and 1.1 prohibit full OS replication; use sideload_altstore, sideload_sidestore, xcode_local, or macos_native"] else [])
      @ (if plat == 'macos_arm64 && !(std.array.elem method ['macos_native, 'xcode_local]) then ["host_platform = 'macos_arm64 requires distribution.method macos_native or xcode_local"] else [])
      @ (if plat == 'ios_device && method == 'macos_native then ["host_platform = 'ios_device cannot use distribution.method = 'macos_native"] else [])
      @ (if _has "abi_fingerprint" cfg && !(std.is_string cfg.abi_fingerprint && std.string.is_match _abi_fp_re cfg.abi_fingerprint) then ["abi_fingerprint must be 16 lowercase hex characters (64-bit SHA-256 prefix from kernel/common/abi/identity.env)"] else [])
      @ (
        if !std.is_array non_claims || std.array.length non_claims == 0 || !(std.array.all _is_public_str non_claims) then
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

let _validate_kernarium_host_fn = fun machine =>
  if !(_has "kernarium" machine) then
    'Ok
  else
    let sys = if _has "system" machine then machine.system else "" in
    let cls = if _has "class" machine then machine.class else 'nixos in
    if cls != 'darwin then
      'Error { message = "kernarium sub-record requires class = 'darwin, got '%{std.to_string cls}'" }
    else if sys != "aarch64-darwin" then
      'Error { message = "kernarium requires an Apple ARM64 host (system = \"aarch64-darwin\"), got '%{sys}'" }
    else
      'Ok
in

{
  KernariumGuestKind
    | doc "Kernarium guest kind: 'linux_uml or 'andarium_android."
    = _KernariumGuestKind,

  KernariumHostPlatform
    | doc "Apple host target platform for Kernarium."
    = _KernariumHostPlatform,

  KernariumGuestArch
    | doc "Guest userspace architecture emulated by Kernarium."
    = _KernariumGuestArch,

  KernariumExecutionMode
    | doc "Userspace execution mode: 'interpreter or 'jit_optional."
    = _KernariumExecutionMode,

  KernariumDistributionMethod
    | doc "Apple app delivery/signing method ('app_store is rejected by validator)."
    = _KernariumDistributionMethod,

  KernariumGraphics
    | doc "Graphics and hardware video acceleration configuration."
    = _KernariumGraphicsShape,

  KernariumDistribution
    | doc "Signing, entitlements, and sideloading metadata."
    = _KernariumDistributionShape,

  default_non_claims
    | doc "Default non-claims recorded on kernarium payload configurations."
    = _default_non_claims,

  KernariumConfig
    | doc m%"
      Validated Kernarium / Andarium configuration attached as `Machine.kernarium`
      on an `aarch64-darwin` machine. Enforces 4 KiB guest pages, 64 MiB memory
      granularity, iOS 9,152 MiB ceiling, and non-App-Store distribution rules.
    "%
    =
      std.contract.custom (fun label value =>
        let checked = value | _KernariumConfigShape in
        _validate_kernarium_config_fn checked
        |> match {
          'Ok => 'Ok checked,
          'Error e => label |> std.contract.label.with_message "KernariumConfig: %{e.message}" |> std.contract.blame,
        }
      ),

  _validate_kernarium_config
    | doc "Raw validator for unit tests."
    | not_exported
    = _validate_kernarium_config_fn,

  _validate_kernarium_host
    | doc "Raw machine-level validator for unit tests."
    | not_exported
    = _validate_kernarium_host_fn,

  KernariumRequiresDarwinClass
    | doc "Machine-level validator: Machine.kernarium requires class = 'darwin and system = \"aarch64-darwin\"."
    = std.contract.from_validator _validate_kernarium_host_fn,
}
