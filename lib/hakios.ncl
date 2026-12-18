# SPDX-License-Identifier: Apache-2.0
# HakiOS (`hakios-xnu-kernel` + `hakios-metal` + `hakios-apfs-tools`) contracts.
#
# Models either:
# - `'qemu_oss`: stock `qemu-system-aarch64 -M virt` running open-source XNU
#   12377 + HakiOS stand-ins (`MiniAMFI`, `MiniCrypto`, R/W APFS, UEFI loader);
# - `'snapdragon_ram_boot`: non-destructive RAM-only `fastboot boot` onto
#   Qualcomm Snapdragon Android phones (`renoir`, `nabu`, `macan`, `redwood`)
#   with optional `adreno_a6xx` Metal-to-PM4 acceleration.
#
# Hard license firewall & Zero-Apple-Binary invariants:
# - `xnu_opencore_vendored = true` is REJECTED (xnu-opencore has no OSI license
#   and must never be vendored, mirrored, or added as a flake input);
# - Apple SDK headers and BYO IPSW paths MUST live strictly outside `/nix/store/`
#   and contain zero secret markers;
# - non-empty `non_claims`.
let contracts = import "contracts.ncl" in
let _has = fun field record => std.is_record record && std.record.has_field field record in
let _is_public_ref = contracts._is_valid_public_ref in
let _is_sha256_hex = contracts._is_valid_sha256_hex in

let _is_int_in_range = fun min max value =>
  std.is_number value && value >= min && value <= max && value % 1 == 0
in

let _NonEmptyString = contracts.NonEmptyString in
let _PositiveInteger = contracts.PositiveInteger in

let _default_non_claims = [
  "hakios targets source-built open-source XNU 12377 stand-ins; configuration metadata does not prove physical phone boot or GPU stability",
  "xnu-opencore lacks an OSI license and is strictly excluded from vendoring and flake inputs",
  "Apple SDK headers and BYO IPSWs are operator-supplied outside the Nix store; onix-darwin never ships or caches them",
  "hakios-apfs-tools (MIT + APSL-2.0) runs as a separate CLI process from GPL apfs-fuse",
]
in

let _HakiosMode = [| 'qemu_oss, 'snapdragon_ram_boot |] in
let _HakiosMetalBackend = [| 'software, 'adreno_a6xx |] in

let _valid_modes = ['qemu_oss, 'snapdragon_ram_boot] in
let _valid_metal_backends = ['software, 'adreno_a6xx] in

let _HakiosByoArtifactsShape = {
  apple_sdk_ref
    | doc "Optional operator-local path to BYO Apple SDK headers outside /nix/store/ (required only for full XNU kernel builds)."
    | _NonEmptyString
    | optional,
  ipsw_ref
    | doc "Optional operator-local path or logical URI to a BYO Apple IPSW outside /nix/store/."
    | _NonEmptyString
    | optional,
  ipsw_sha256
    | doc "Optional 64-lowercase-hex SHA-256 digest of the operator-local IPSW."
    | _NonEmptyString
    | optional,
  rootfs_apfs_ref
    | doc "Optional operator-local path to a staged APFS rootfs image outside /nix/store/."
    | _NonEmptyString
    | optional,
}
in

let _HakiosConfigShape = {
  mode
    | doc "HakiOS execution target: 'qemu_oss (stock QEMU -M virt pure-OSS rail) or 'snapdragon_ram_boot (non-destructive fastboot RAM boot)."
    | _HakiosMode
    | default
    = 'qemu_oss,
  apfs_rw_enabled
    | doc "Enable HakiOS rootless transactional R/W APFS tooling (`hakios-mkapfs` + `hakios-apfs-tool`)."
    | Bool
    | default
    = true,
  metal_backend
    | doc "Metal rendering backend: 'software (CPU/ramfb) or 'adreno_a6xx (Snapdragon Adreno a6xx PM4 via hakios-metal)."
    | _HakiosMetalBackend
    | default
    = 'software,
  xnu_opencore_vendored
    | doc "HARD BLOCKED by license firewall: must remain false because xnu-opencore has no OSI license."
    | Bool
    | default
    = false,
  device_profile
    | doc "Snapdragon device DTS profile (e.g. \"renoir\", \"nabu\", \"macan\", \"redwood\"). Required when mode = 'snapdragon_ram_boot."
    | _NonEmptyString
    | optional,
  memory_mib
    | doc "Guest or target memory budget in MiB (512-32768)."
    | _PositiveInteger
    | default
    = 4096,
  cpus
    | doc "Guest vCPU count for 'qemu_oss or target CPU budget (1-16)."
    | _PositiveInteger
    | default
    = 4,
  byo_artifacts
    | doc "Optional operator-supplied BYO Apple SDK/IPSW/APFS paths outside /nix/store/."
    | _HakiosByoArtifactsShape
    | optional,
  non_claims
    | doc "Explicit non-claims bounding HakiOS licensing, BYO Apple assets, and hardware verification scope."
    | Array _NonEmptyString
    | default
    = _default_non_claims,
}
in

let _validate_hakios_config_fn = fun cfg =>
  if !std.is_record cfg then
    'Error { message = "hakios config must be a record" }
  else
    let mode = if _has "mode" cfg then cfg.mode else 'qemu_oss in
    let metal = if _has "metal_backend" cfg then cfg.metal_backend else 'software in
    let vendored_oc = if _has "xnu_opencore_vendored" cfg then cfg.xnu_opencore_vendored else false in
    let mem = if _has "memory_mib" cfg then cfg.memory_mib else 4096 in
    let cpus = if _has "cpus" cfg then cfg.cpus else 4 in
    let has_byo = _has "byo_artifacts" cfg in
    let non_claims = if _has "non_claims" cfg then cfg.non_claims else _default_non_claims in
    let errors =
      (if !(std.array.elem mode _valid_modes) then ["mode must be 'qemu_oss or 'snapdragon_ram_boot"] else [])
      @ (if !(std.array.elem metal _valid_metal_backends) then ["metal_backend must be 'software or 'adreno_a6xx"] else [])
      @ (if vendored_oc then ["xnu_opencore_vendored = true is blocked by license firewall: xnu-opencore lacks an OSI license and must never be vendored or added as a flake input"] else [])
      @ (if mode == 'qemu_oss && metal == 'adreno_a6xx then ["metal_backend = 'adreno_a6xx requires mode = 'snapdragon_ram_boot; use 'software for 'qemu_oss"] else [])
      @ (if mode == 'snapdragon_ram_boot && !(_has "device_profile" cfg && _is_public_ref cfg.device_profile) then ["mode = 'snapdragon_ram_boot requires a public device_profile (e.g. renoir, nabu, macan)"] else [])
      @ (if _has "device_profile" cfg && !(_is_public_ref cfg.device_profile) then ["device_profile must be a public non-empty string without /nix/store/ or secrets"] else [])
      @ (if !(_is_int_in_range 512 32768 mem) then ["memory_mib must be an integer between 512 and 32768"] else [])
      @ (if !(_is_int_in_range 1 16 cpus) then ["cpus must be an integer between 1 and 16"] else [])
      @ (
        if has_byo then
          let b = cfg.byo_artifacts in
          (if _has "apple_sdk_ref" b && !(_is_public_ref b.apple_sdk_ref) then ["byo_artifacts.apple_sdk_ref must be an operator-local ref outside /nix/store/ without secrets"] else [])
          @ (if _has "ipsw_ref" b && !(_is_public_ref b.ipsw_ref) then ["byo_artifacts.ipsw_ref must be an operator-local ref outside /nix/store/ without secrets"] else [])
          @ (if _has "ipsw_sha256" b && !(_is_sha256_hex b.ipsw_sha256) then ["byo_artifacts.ipsw_sha256 must be 64 lowercase hex characters"] else [])
          @ (if _has "rootfs_apfs_ref" b && !(_is_public_ref b.rootfs_apfs_ref) then ["byo_artifacts.rootfs_apfs_ref must be an operator-local ref outside /nix/store/ without secrets"] else [])
        else
          []
      )
      @ (
        if !std.is_array non_claims || std.array.length non_claims == 0 || !(std.array.all _is_public_ref non_claims) then
          ["non_claims must be a non-empty array of public strings without /nix/store/ or secrets"]
        else
          []
      )
    in
    if std.array.length errors > 0 then
      'Error { message = std.string.join "; " errors }
    else
      'Ok
in

let _validate_hakios_host_fn = fun machine =>
  if !(_has "hakios" machine) then
    'Ok
  else
    let sys = if _has "system" machine then machine.system else "" in
    let cls = if _has "class" machine then machine.class else 'nixos in
    let allowed_systems = ["x86_64-linux", "aarch64-linux"] in
    let allowed_classes = ['nixos, 'apple_silicon, 'onixos] in
    if !(std.array.elem sys allowed_systems) then
      'Error { message = "hakios requires a Linux host (x86_64-linux or aarch64-linux), got system '%{sys}'" }
    else if !(std.array.elem cls allowed_classes) then
      'Error { message = "hakios requires host class nixos, apple_silicon, or onixos, got '%{std.to_string cls}'" }
    else
      'Ok
in

{
  HakiosMode
    | doc "HakiOS target mode: 'qemu_oss or 'snapdragon_ram_boot."
    = _HakiosMode,

  HakiosMetalBackend
    | doc "Metal rendering backend for HakiOS: 'software or 'adreno_a6xx."
    = _HakiosMetalBackend,

  HakiosByoArtifacts
    | doc "Operator-supplied BYO Apple SDK/IPSW/APFS references outside /nix/store/."
    = _HakiosByoArtifactsShape,

  default_non_claims
    | doc "Default non-claims recorded on HakiOS target configurations."
    = _default_non_claims,

  HakiosConfig
    | doc m%"
      Validated HakiOS target configuration attached as `Machine.hakios` on a
      Linux host. Enforces license firewall blocking `xnu_opencore_vendored`,
      mode/Metal backend compatibility, zero `/nix/store/` Apple SDK/IPSW paths,
      and non-empty `non_claims`.
    "%
    =
      std.contract.custom (fun label value =>
        let checked = value | _HakiosConfigShape in
        _validate_hakios_config_fn checked
        |> match {
          'Ok => 'Ok checked,
          'Error e => label |> std.contract.label.with_message "HakiosConfig: %{e.message}" |> std.contract.blame,
        }
      ),

  _validate_hakios_config
    | doc "Raw validator for unit tests."
    | not_exported
    = _validate_hakios_config_fn,

  _validate_hakios_host
    | doc "Raw machine-level validator for unit tests."
    | not_exported
    = _validate_hakios_host_fn,

  HakiosRequiresLinuxHost
    | doc "Machine-level validator: Machine.hakios requires a Linux host (x86_64-linux or aarch64-linux)."
    = std.contract.from_validator _validate_hakios_host_fn,
}
