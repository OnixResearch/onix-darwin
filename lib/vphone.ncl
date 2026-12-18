# SPDX-License-Identifier: Apache-2.0
# vphone-linux (`qemu-vphone` + `reims-vgpu`) contracts.
#
# Models a Linux host (`x86_64-linux` or `aarch64-linux`) running full iOS
# guest VMs via `YahiaAngelo/qemu-vphone` (`-M vresearch101`, AGPL-3.0-or-later
# / GPL-3.0) paired with `reims-vgpu` + `metal2vulkan` (GPL-2+ OR LGPL-3+).
#
# License firewall & security invariants:
# - `agpl_isolation_mode` MUST be `'out_of_process_ipc` (never linked into
#   Apache-2.0 binaries; all control crosses QMP / AF_VSOCK / display socket);
# - `network_exposed = true` REQUIRES a public HTTP(S) `agpl_source_offer_url`
#   to satisfy AGPL-3.0 Section 13 corresponding-source obligations;
# - BYO Apple IPSW/disk/SEP/NVRAM refs MUST live strictly outside `/nix/store/`
#   and contain zero secret markers;
# - non-empty `non_claims`.
let contracts = import "contracts.ncl" in
let _http_url_re = "^https?://[^\\s/$.?#].[^\\s]*$" in

let _has = fun field record => std.is_record record && std.record.has_field field record in
let _is_public_ref = contracts._is_valid_public_ref in
let _is_sha256_hex = contracts._is_valid_sha256_hex in

let _is_public_http_url = fun value =>
  _is_public_ref value && std.string.is_match _http_url_re value
in

let _is_int_in_range = fun min max value =>
  std.is_number value && value >= min && value <= max && value % 1 == 0
in

let _NonEmptyString = contracts.NonEmptyString in
let _PositiveInteger = contracts.PositiveInteger in

let _default_non_claims = [
  "qemu-vphone is AGPL-3.0-or-later / GPL-3.0 and runs strictly out-of-process behind QMP, AF_VSOCK, and display sockets",
  "BYO Apple IPSWs, root disks, SEP images, and NVRAM state are operator-supplied outside the Nix store; onix-darwin never ships or caches them",
  "vphone-linux virtualization does not establish physical Apple Silicon hardware or production SEP attestation",
]
in

let _VphoneAccel = [| 'tcg, 'kvm |] in
let _VphoneVgpuMode = [| 'reims_window, 'onix_window_bridge |] in
let _VphoneAgplIsolationMode = [| 'out_of_process_ipc, 'in_process |] in

let _valid_accels = ['tcg, 'kvm] in
let _valid_vgpu_modes = ['reims_window, 'onix_window_bridge] in

let _VphoneByoArtifactsShape = {
  ipsw_ref
    | doc "Operator-local path or logical URI to the BYO Apple IPSW (never a /nix/store/ path)."
    | _NonEmptyString,
  ipsw_sha256
    | doc "Optional 64-lowercase-hex SHA-256 digest of the operator-local IPSW."
    | _NonEmptyString
    | optional,
  disk_ref
    | doc "Optional operator-local path to the guest iOS disk image (never /nix/store/)."
    | _NonEmptyString
    | optional,
  sep_storage_ref
    | doc "Optional operator-local path to emulated SEP storage state (never /nix/store/)."
    | _NonEmptyString
    | optional,
  nvram_ref
    | doc "Optional operator-local path to guest NVRAM state (never /nix/store/)."
    | _NonEmptyString
    | optional,
}
in

let _VphoneConfigShape = {
  accel
    | doc "QEMU execution accelerator: 'tcg (portable software emulation) or 'kvm (ARM64 Linux KVM, e.g. Apple Silicon linux-aurora-kvm)."
    | _VphoneAccel
    | default
    = 'tcg,
  vgpu_mode
    | doc "vGPU presentation path: 'reims_window (direct SDL3/Vulkan swapchain) or 'onix_window_bridge (out-of-process onix-ios-window-v1)."
    | _VphoneVgpuMode
    | default
    = 'onix_window_bridge,
  agpl_isolation_mode
    | doc "License firewall isolation mode for AGPL-3.0 qemu-vphone. Must be 'out_of_process_ipc ('in_process is rejected)."
    | _VphoneAgplIsolationMode
    | default
    = 'out_of_process_ipc,
  network_exposed
    | doc "Whether this vphone-linux instance is exposed to remote/networked users (triggers AGPL-3.0 Sec. 13 source offer requirement)."
    | Bool
    | default
    = false,
  agpl_source_offer_url
    | doc "Public HTTP(S) URL serving Corresponding Source for qemu-vphone. Mandatory when network_exposed = true."
    | _NonEmptyString
    | optional,
  memory_mib
    | doc "Guest VM memory in MiB (2048-32768)."
    | _PositiveInteger
    | default
    = 4096,
  cpus
    | doc "Guest vCPU count (1-16)."
    | _PositiveInteger
    | default
    = 4,
  vsock_cid
    | doc "AF_VSOCK Context ID (>= 3) used for vphoned control traffic."
    | _PositiveInteger
    | default
    = 3,
  vphoned_port
    | doc "AF_VSOCK port for vphoned JSON-RPC control daemon (default 1339)."
    | _PositiveInteger
    | default
    = 1339,
  qmp_socket_path
    | doc "Optional runtime QMP Unix socket path (never /nix/store/)."
    | _NonEmptyString
    | optional,
  byo_artifacts
    | doc "Optional operator-supplied BYO IPSW and VM disk/SEP/NVRAM paths outside /nix/store/."
    | _VphoneByoArtifactsShape
    | optional,
  non_claims
    | doc "Explicit non-claims bounding vphone-linux AGPL isolation, BYO binaries, and emulation scope."
    | Array _NonEmptyString
    | default
    = _default_non_claims,
}
in

let _validate_vphone_config_fn = fun cfg =>
  if !std.is_record cfg then
    'Error { message = "vphone config must be a record" }
  else
    let accel = if _has "accel" cfg then cfg.accel else 'tcg in
    let vgpu = if _has "vgpu_mode" cfg then cfg.vgpu_mode else 'onix_window_bridge in
    let agpl_mode = if _has "agpl_isolation_mode" cfg then cfg.agpl_isolation_mode else 'out_of_process_ipc in
    let net_exposed = if _has "network_exposed" cfg then cfg.network_exposed else false in
    let has_offer = _has "agpl_source_offer_url" cfg in
    let mem = if _has "memory_mib" cfg then cfg.memory_mib else 4096 in
    let cpus = if _has "cpus" cfg then cfg.cpus else 4 in
    let cid = if _has "vsock_cid" cfg then cfg.vsock_cid else 3 in
    let vport = if _has "vphoned_port" cfg then cfg.vphoned_port else 1339 in
    let has_byo = _has "byo_artifacts" cfg in
    let non_claims = if _has "non_claims" cfg then cfg.non_claims else _default_non_claims in
    let errors =
      (if !(std.array.elem accel _valid_accels) then ["accel must be 'tcg or 'kvm"] else [])
      @ (if !(std.array.elem vgpu _valid_vgpu_modes) then ["vgpu_mode must be 'reims_window or 'onix_window_bridge"] else [])
      @ (if agpl_mode != 'out_of_process_ipc then ["agpl_isolation_mode must be 'out_of_process_ipc (license firewall forbids in-process linking of AGPL-3.0 qemu-vphone), got '%{std.to_string agpl_mode}'"] else [])
      @ (if net_exposed && !has_offer then ["network_exposed = true requires agpl_source_offer_url (AGPL-3.0 Section 13 corresponding source obligation)"] else [])
      @ (if has_offer && !(_is_public_http_url cfg.agpl_source_offer_url) then ["agpl_source_offer_url must be a public http(s):// URL without /nix/store/ or secrets"] else [])
      @ (if !(_is_int_in_range 2048 32768 mem) then ["memory_mib must be an integer between 2048 and 32768"] else [])
      @ (if !(_is_int_in_range 1 16 cpus) then ["cpus must be an integer between 1 and 16"] else [])
      @ (if !(std.is_number cid && cid >= 3 && cid % 1 == 0) then ["vsock_cid must be an integer >= 3 (CIDs 0-2 are reserved)"] else [])
      @ (if !(_is_int_in_range 1 65535 vport) then ["vphoned_port must be an integer between 1 and 65535"] else [])
      @ (if _has "qmp_socket_path" cfg && !(_is_public_ref cfg.qmp_socket_path) then ["qmp_socket_path must be a runtime path outside /nix/store/ without secrets"] else [])
      @ (
        if has_byo then
          let b = cfg.byo_artifacts in
          (if !(_has "ipsw_ref" b && _is_public_ref b.ipsw_ref) then ["byo_artifacts.ipsw_ref must be an operator-local ref outside /nix/store/ without secrets"] else [])
          @ (if _has "ipsw_sha256" b && !(_is_sha256_hex b.ipsw_sha256) then ["byo_artifacts.ipsw_sha256 must be 64 lowercase hex characters"] else [])
          @ (if _has "disk_ref" b && !(_is_public_ref b.disk_ref) then ["byo_artifacts.disk_ref must be an operator-local ref outside /nix/store/ without secrets"] else [])
          @ (if _has "sep_storage_ref" b && !(_is_public_ref b.sep_storage_ref) then ["byo_artifacts.sep_storage_ref must be an operator-local ref outside /nix/store/ without secrets"] else [])
          @ (if _has "nvram_ref" b && !(_is_public_ref b.nvram_ref) then ["byo_artifacts.nvram_ref must be an operator-local ref outside /nix/store/ without secrets"] else [])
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

let _validate_vphone_host_fn = fun machine =>
  if !(_has "vphone" machine) then
    'Ok
  else
    let sys = if _has "system" machine then machine.system else "" in
    let cls = if _has "class" machine then machine.class else 'nixos in
    let accel = if _has "accel" machine.vphone then machine.vphone.accel else 'tcg in
    let allowed_systems = ["x86_64-linux", "aarch64-linux"] in
    let allowed_classes = ['nixos, 'apple_silicon, 'onixos] in
    if !(std.array.elem sys allowed_systems) then
      'Error { message = "vphone requires a Linux host (x86_64-linux or aarch64-linux), got system '%{sys}'" }
    else if !(std.array.elem cls allowed_classes) then
      'Error { message = "vphone requires host class nixos, apple_silicon, or onixos, got '%{std.to_string cls}'" }
    else if accel == 'kvm && sys != "aarch64-linux" then
      'Error { message = "vphone accel = 'kvm requires an aarch64-linux host, got system '%{sys}'" }
    else
      'Ok
in

{
  VphoneAccel
    | doc "Execution accelerator for qemu-vphone: 'tcg or 'kvm."
    = _VphoneAccel,

  VphoneVgpuMode
    | doc "Presentation path for vphone-linux vGPU frames: 'reims_window or 'onix_window_bridge."
    = _VphoneVgpuMode,

  VphoneAgplIsolationMode
    | doc "License isolation mode for AGPL-3.0 qemu-vphone ('in_process is rejected by validator)."
    = _VphoneAgplIsolationMode,

  VphoneByoArtifacts
    | doc "Operator-supplied BYO IPSW, disk, SEP, and NVRAM references outside /nix/store/."
    = _VphoneByoArtifactsShape,

  default_non_claims
    | doc "Default non-claims recorded on vphone-linux configurations."
    = _default_non_claims,

  VphoneConfig
    | doc m%"
      Validated vphone-linux configuration attached as `Machine.vphone` on a
      Linux host. Enforces strict AGPL-3.0 out-of-process IPC isolation,
      Section 13 source-offer URL when network-exposed, zero `/nix/store/` BYO
      IPSW paths, and non-empty `non_claims`.
    "%
    =
      std.contract.custom (fun label value =>
        let checked = value | _VphoneConfigShape in
        _validate_vphone_config_fn checked
        |> match {
          'Ok => 'Ok checked,
          'Error e => label |> std.contract.label.with_message "VphoneConfig: %{e.message}" |> std.contract.blame,
        }
      ),

  _validate_vphone_config
    | doc "Raw validator for unit tests."
    | not_exported
    = _validate_vphone_config_fn,

  _validate_vphone_host
    | doc "Raw machine-level validator for unit tests."
    | not_exported
    = _validate_vphone_host_fn,

  VphoneRequiresLinuxHost
    | doc "Machine-level validator: Machine.vphone requires a Linux host (and aarch64-linux when accel = 'kvm)."
    = std.contract.from_validator _validate_vphone_host_fn,
}
