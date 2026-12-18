# QEMU SPTM / Darwin VM (qemu-sptm) contracts.
#
# Models a non-physical QEMU TCG Apple Silicon / VResearch1 emulation target
# (`jprx/qemu-sptm` `-M darwin` or `alpersamur3/qemu-sptm` `-M vresearch`)
# hosted on x86_64-linux or aarch64-linux for running iOS, watchOS, tvOS,
# visionOS, macOS, or PureDarwin workloads and verification proofs.
#
# Note: `pvg = 'reims` (`vresearch_pvg_reims.c`) depends on the Windows pagefile
# section ABI (`qemu_win_ram_section()`) and is rejected on Linux hosts until
# Linux shared-memory support is implemented.
#
# r[impl apple-interop.darwin-vm-contract]
let contracts = import "contracts.ncl" in

let _sha256_hex_re = "^[0-9a-f]{64}$" in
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

let _is_int_in_range = fun min max value =>
  std.is_number value && value >= min && value <= max && value % 1 == 0
in

let _default_non_claims = [
  "qemu-sptm runs pure software TCG emulation; no physical Apple Silicon hardware or SEP attestation claim",
  "PAC is disabled in qemu-sptm TCG and AppleImage4 ignition deadlock is patched in memory",
  "Apple IPSW firmware, SPTM, TXM, kernelcaches, and root disks are operator-supplied; OnixOS never ships or caches Apple binaries",
  "darwin_vm verification proofs do not authorize production deployment or physical readiness",
]
in

let _DarwinVmMachine = [| 'darwin, 'vresearch |] in
let _DarwinVmGuestOs = [| 'puredarwin, 'ios, 'macos, 'watchos, 'tvos, 'visionos |] in
let _DarwinVmPvgMode = [| 'off, 'stub, 'reims |] in

let _DarwinVmArtifactsShape = {
  bootkc_ref
    | doc "Logical or operator-local ref to the XNU boot kernelcache."
    | contracts.NonEmptyString,
  bootkc_sha256
    | doc "Expected 64-lowercase-hex SHA-256 of the boot kernelcache."
    | contracts.NonEmptyString,
  dtree_ref
    | doc "Logical or operator-local ref to the dt_fixup-processed Apple Device Tree."
    | contracts.NonEmptyString,
  sptm_ref
    | doc "Logical or operator-local ref to the SPTM firmware image (required when sptm_enabled = true)."
    | contracts.NonEmptyString
    | optional,
  txm_ref
    | doc "Logical or operator-local ref to the TXM firmware image (required when sptm_enabled = true)."
    | contracts.NonEmptyString
    | optional,
  trustcache_ref
    | doc "Logical or operator-local ref to the trustcache image."
    | contracts.NonEmptyString
    | optional,
  ramdisk_ref
    | doc "Logical or operator-local ref to the APFS/HFS+ ramdisk image."
    | contracts.NonEmptyString
    | optional,
  root_disk_ref
    | doc "Logical or operator-local ref to the persistent guest root disk image."
    | contracts.NonEmptyString
    | optional,
}
in

let _DarwinVmConfigShape = {
  machine
    | doc "QEMU machine model: 'darwin (jprx/qemu-sptm single-core SoC) or 'vresearch (alpersamur3 VResearch1 EL1/GL1)."
    | _DarwinVmMachine
    | default
    = 'vresearch,
  guest_os
    | doc "Target guest OS family emulated by qemu-sptm."
    | _DarwinVmGuestOs
    | default
    = 'puredarwin,
  memory_mib
    | doc "Guest VM memory in MiB (1024-32768)."
    | contracts.PositiveInteger
    | default
    = 4096,
  cpus
    | doc "Guest vCPU count (1-8; must be 1 for machine = 'darwin)."
    | contracts.PositiveInteger
    | default
    = 2,
  sptm_enabled
    | doc "Enable Apple SPTM + TXM boot path (required for modern iOS/macOS research VMs)."
    | Bool
    | default
    = true,
  pvg
    | doc "AppleParavirtGPU mode on -M vresearch: 'off, 'stub (display-only FIFO stub), or 'reims (Vulkan via reims-vgpu; Windows section ABI only today)."
    | _DarwinVmPvgMode
    | default
    = 'off,
  headless
    | doc "Run QEMU headless (-nographic -serial mon:stdio) for automated verification rails."
    | Bool
    | default
    = true,
  apfs_tooling
    | doc "Include apfs-fuse host tooling in the image-staging/inspection plan."
    | Bool
    | default
    = true,
  boot_args
    | doc "Optional XNU boot-args string passed to -args."
    | contracts.NonEmptyString
    | optional,
  artifacts
    | doc "Operator-supplied kernelcache/firmware/disk refs. Required for Apple OSes ('ios, 'macos, 'watchos, 'tvos, 'visionos)."
    | _DarwinVmArtifactsShape
    | optional,
  support_bundle
    | doc "Optional support-bundle key resolved from mkFlake.darwinVmSupport."
    | contracts.NonEmptyString
    | optional,
  non_claims
    | doc "Explicit non-claims bounding TCG verification scope."
    | Array contracts.NonEmptyString
    | default
    = _default_non_claims,
}
in

let _validate_darwin_vm_config_fn = fun cfg =>
  if !std.is_record cfg then
    'Error { message = "darwin_vm config must be a record" }
  else
    let mach = if _has "machine" cfg then cfg.machine else 'vresearch in
    let guest = if _has "guest_os" cfg then cfg.guest_os else 'puredarwin in
    let mem = if _has "memory_mib" cfg then cfg.memory_mib else 4096 in
    let cpus = if _has "cpus" cfg then cfg.cpus else 2 in
    let sptm = if _has "sptm_enabled" cfg then cfg.sptm_enabled else true in
    let pvg = if _has "pvg" cfg then cfg.pvg else 'off in
    let has_arts = _has "artifacts" cfg in
    let non_claims = if _has "non_claims" cfg then cfg.non_claims else _default_non_claims in
    let errors =
      (if !(_is_int_in_range 1024 32768 mem) then ["memory_mib must be an integer between 1024 and 32768"] else [])
      @ (if !(_is_int_in_range 1 8 cpus) then ["cpus must be an integer between 1 and 8"] else [])
      @ (if mach == 'darwin && cpus != 1 then ["machine = 'darwin (jprx/qemu-sptm) is single-core only; set cpus = 1"] else [])
      @ (if mach == 'darwin && pvg != 'off then ["pvg is only supported on machine = 'vresearch, got pvg = '%{std.to_string pvg}'"] else [])
      @ (if guest != 'puredarwin && !has_arts then ["guest_os = '%{std.to_string guest}' requires operator-supplied artifacts"] else [])
      @ (
        if has_arts then
          let a = cfg.artifacts in
          (if !(_is_public_ref a.bootkc_ref) then ["artifacts.bootkc_ref must be a public ref without /nix/store or secrets"] else [])
          @ (if !(_is_sha256_hex a.bootkc_sha256) then ["artifacts.bootkc_sha256 must be 64 lowercase hex characters"] else [])
          @ (if !(_is_public_ref a.dtree_ref) then ["artifacts.dtree_ref must be a public ref without /nix/store or secrets"] else [])
          @ (if sptm && !(_has "sptm_ref" a && _is_public_ref a.sptm_ref) then ["sptm_enabled = true requires a valid artifacts.sptm_ref"] else [])
          @ (if sptm && !(_has "txm_ref" a && _is_public_ref a.txm_ref) then ["sptm_enabled = true requires a valid artifacts.txm_ref"] else [])
          @ (if !(_has "ramdisk_ref" a) && !(_has "root_disk_ref" a) then ["artifacts must specify at least one of ramdisk_ref or root_disk_ref"] else [])
          @ (if _has "ramdisk_ref" a && !(_is_public_ref a.ramdisk_ref) then ["artifacts.ramdisk_ref must be a public ref without /nix/store or secrets"] else [])
          @ (if _has "root_disk_ref" a && !(_is_public_ref a.root_disk_ref) then ["artifacts.root_disk_ref must be a public ref without /nix/store or secrets"] else [])
          @ (if _has "trustcache_ref" a && !(_is_public_ref a.trustcache_ref) then ["artifacts.trustcache_ref must be a public ref without /nix/store or secrets"] else [])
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

let _validate_darwin_vm_host_fn = fun machine =>
  if !(_has "darwin_vm" machine) then
    'Ok
  else
    let sys = if _has "system" machine then machine.system else "" in
    let cls = if _has "class" machine then machine.class else 'nixos in
    let pvg = if _has "pvg" machine.darwin_vm then machine.darwin_vm.pvg else 'off in
    let allowed_systems = ["x86_64-linux", "aarch64-linux"] in
    let allowed_classes = ['nixos, 'apple_silicon, 'onixos] in
    if !(std.array.elem sys allowed_systems) then
      'Error { message = "darwin_vm requires a Linux host (x86_64-linux or aarch64-linux), got system '%{sys}'" }
    else if !(std.array.elem cls allowed_classes) then
      'Error { message = "darwin_vm requires host class nixos, apple_silicon, or onixos, got '%{std.to_string cls}'" }
    else if pvg == 'reims then
      'Error { message = "darwin_vm pvg = 'reims is unsupported on Linux hosts (vresearch_pvg_reims uses Windows qemu_win_ram_section); use pvg = 'off or 'stub" }
    else
      'Ok
in

{
  DarwinVmMachine
    | doc "Supported qemu-sptm machine models: 'darwin or 'vresearch."
    = _DarwinVmMachine,

  DarwinVmGuestOs
    | doc "Guest OS family emulated under qemu-sptm."
    = _DarwinVmGuestOs,

  DarwinVmPvgMode
    | doc "AppleParavirtGPU backend selection for -M vresearch."
    = _DarwinVmPvgMode,

  DarwinVmArtifacts
    | doc "Operator-supplied kernelcache, device tree, SPTM/TXM, and disk references."
    = _DarwinVmArtifactsShape,

  default_non_claims
    | doc "Default non-claims recorded on darwin_vm configurations."
    = _default_non_claims,

  DarwinVmConfig
    | doc m%"
      Validated qemu-sptm Apple OS emulation configuration attached as
      `Machine.darwin_vm` on a Linux host. Supports headless non-physical
      PureDarwin CI proofs and BYO-artifact iOS/macOS/watchOS/tvOS/visionOS
      verification labs.
    "%
    =
      std.contract.custom (fun label value =>
        let checked = value | _DarwinVmConfigShape in
        _validate_darwin_vm_config_fn checked
        |> match {
          'Ok => 'Ok checked,
          'Error e => label |> std.contract.label.with_message "DarwinVmConfig: %{e.message}" |> std.contract.blame,
        }
      ),

  _validate_darwin_vm_config
    | doc "Raw validator for unit tests."
    | not_exported
    = _validate_darwin_vm_config_fn,

  _validate_darwin_vm_host
    | doc "Raw machine-level validator for unit tests."
    | not_exported
    = _validate_darwin_vm_host_fn,

  DarwinVmRequiresLinuxHost
    | doc "Machine-level validator: Machine.darwin_vm requires a Linux host and rejects Windows-only pvg = 'reims."
    = std.contract.from_validator _validate_darwin_vm_host_fn,
}
