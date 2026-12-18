# SPDX-License-Identifier: Apache-2.0
# Shared Metal-to-Vulkan (`metal2vulkan`) host GPU capability contracts.
#
# Converges host Vulkan runtime requirements across `vphone` (`reims-vgpu`),
# `xnulinux` (`xnudrmd` / Venus), and `x86sim` (`mtlvk`) around a single
# pinned `metal2vulkan` capability descriptor (`GPL-2.0-or-later OR LGPL-3.0-or-later`,
# isolated out-of-process from Apache-2.0 and GPL-2.0-only binaries).
#
# Enforces:
# - `vulkan_min_version` is a valid Vulkan version string >= 1.2 (default `"1.3"`);
# - `require_astc_ldr` and `require_etc2` compressed texture requirements (default `true`);
# - `icd_profile` in `['radv, 'nvidia, 'lavapipe, 'moltenvk]`;
# - `consumer_stack` in `['vphone, 'xnulinux, 'x86sim, 'shared]`;
# - `icd_manifest_path` (when set) lives outside `/nix/store/` and contains zero secrets;
# - host compatibility: `'moltenvk` requires `aarch64-darwin`, while `'radv`, `'nvidia`,
#   and `'lavapipe` require a Linux host (`x86_64-linux` or `aarch64-linux`);
# - non-empty `non_claims`.
let contracts = import "contracts.ncl" in
let _has = fun field record => std.is_record record && std.record.has_field field record in
let _is_public_ref = contracts._is_valid_public_ref in
let _NonEmptyString = contracts.NonEmptyString in

let _vk_version_re = "^([1-9][0-9]*)\\.([0-9]+)(\\.[0-9]+)?$" in

let _is_valid_vulkan_version = fun val =>
  if !(std.is_string val) || !(std.string.is_match _vk_version_re val) then
    false
  else
    let parts = std.string.split "." val in
    let major = std.string.to_number (std.array.at 0 parts) in
    let minor = std.string.to_number (std.array.at 1 parts) in
    (major > 1) || (major == 1 && minor >= 2)
in

let _default_non_claims = [
  "metal2vulkan is dual-licensed GPL-2.0-or-later OR LGPL-3.0-or-later and crosses an out-of-process boundary from Apache-2.0 and GPL-2.0-only components",
  "declaring Vulkan capability requirements does not prove host GPU driver conformance without running metal2vulkan-probe on target hardware",
  "lavapipe software Vulkan enables headless CI and fallback execution but does not establish hardware GPU frame rates",
]
in

let _Metal2VulkanIcdProfile = [| 'radv, 'nvidia, 'lavapipe, 'moltenvk |] in
let _Metal2VulkanConsumer = [| 'vphone, 'xnulinux, 'x86sim, 'shared |] in

let _valid_icd_profiles = ['radv, 'nvidia, 'lavapipe, 'moltenvk] in
let _valid_consumers = ['vphone, 'xnulinux, 'x86sim, 'shared] in

let _Metal2VulkanConfigShape = {
  vulkan_min_version
    | doc "Minimum required host Vulkan API version (major.minor[.patch], >= 1.2; default \"1.3\")."
    | _NonEmptyString
    | default
    = "1.3",
  require_astc_ldr
    | doc "Require Vulkan textureCompressionASTC_LDR feature (required by Apple UIKit/Metal assets)."
    | Bool
    | default
    = true,
  require_etc2
    | doc "Require Vulkan textureCompressionETC2 feature (required by iOS/Metal texture pipelines)."
    | Bool
    | default
    = true,
  icd_profile
    | doc "Target host Vulkan ICD profile: 'radv (AMD Mesa), 'nvidia (Desktop/GB10), 'lavapipe (Mesa CPU), or 'moltenvk (macOS)."
    | _Metal2VulkanIcdProfile
    | default
    = 'radv,
  consumer_stack
    | doc "Stack consuming metal2vulkan: 'vphone, 'xnulinux, 'x86sim, or 'shared."
    | _Metal2VulkanConsumer
    | default
    = 'shared,
  icd_manifest_path
    | doc "Optional operator-local Vulkan ICD JSON manifest path outside /nix/store/."
    | _NonEmptyString
    | optional,
  non_claims
    | doc "Explicit non-claims bounding metal2vulkan licensing, hardware probing, and software fallback scope."
    | Array _NonEmptyString
    | default
    = _default_non_claims,
}
in

let _validate_metal2vulkan_config_fn = fun cfg =>
  if !std.is_record cfg then
    'Error { message = "metal2vulkan config must be a record" }
  else
    let vk_ver = if _has "vulkan_min_version" cfg then cfg.vulkan_min_version else "1.3" in
    let req_astc = if _has "require_astc_ldr" cfg then cfg.require_astc_ldr else true in
    let req_etc2 = if _has "require_etc2" cfg then cfg.require_etc2 else true in
    let icd = if _has "icd_profile" cfg then cfg.icd_profile else 'radv in
    let consumer = if _has "consumer_stack" cfg then cfg.consumer_stack else 'shared in
    let non_claims = if _has "non_claims" cfg then cfg.non_claims else _default_non_claims in
    let errors =
      (if !(_is_valid_vulkan_version vk_ver) then ["vulkan_min_version must be a valid Vulkan version >= 1.2 (e.g. \"1.3\"), got '%{std.to_string vk_ver}'"] else [])
      @ (if !(std.is_bool req_astc) then ["require_astc_ldr must be a boolean"] else [])
      @ (if !(std.is_bool req_etc2) then ["require_etc2 must be a boolean"] else [])
      @ (if !(std.array.elem icd _valid_icd_profiles) then ["icd_profile must be one of 'radv, 'nvidia, 'lavapipe, 'moltenvk"] else [])
      @ (if !(std.array.elem consumer _valid_consumers) then ["consumer_stack must be one of 'vphone, 'xnulinux, 'x86sim, 'shared"] else [])
      @ (if _has "icd_manifest_path" cfg && !(_is_public_ref cfg.icd_manifest_path) then ["icd_manifest_path must be a runtime path outside /nix/store/ without secrets"] else [])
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

let _validate_metal2vulkan_host_fn = fun machine =>
  if !(_has "metal2vulkan" machine) then
    'Ok
  else
    let sys = if _has "system" machine then machine.system else "" in
    let icd = if _has "icd_profile" machine.metal2vulkan then machine.metal2vulkan.icd_profile else 'radv in
    let linux_systems = ["x86_64-linux", "aarch64-linux"] in
    if icd == 'moltenvk && sys != "aarch64-darwin" then
      'Error { message = "metal2vulkan icd_profile = 'moltenvk requires an aarch64-darwin host, got system '%{sys}'" }
    else if icd != 'moltenvk && !(std.array.elem sys linux_systems) then
      'Error { message = "metal2vulkan icd_profile = '%{std.to_string icd} requires a Linux host (x86_64-linux or aarch64-linux), got system '%{sys}'" }
    else
      'Ok
in

{
  Metal2VulkanIcdProfile
    | doc "Host Vulkan ICD profile enum: 'radv, 'nvidia, 'lavapipe, or 'moltenvk."
    = _Metal2VulkanIcdProfile,

  Metal2VulkanConsumer
    | doc "Stack consuming metal2vulkan: 'vphone, 'xnulinux, 'x86sim, or 'shared."
    = _Metal2VulkanConsumer,

  default_non_claims
    | doc "Default non-claims recorded on metal2vulkan configurations."
    = _default_non_claims,

  Metal2VulkanConfig
    | doc m%"
      Validated shared `metal2vulkan` GPU capability and Vulkan ICD profile
      configuration converged across `vphone`, `xnulinux`, and `x86sim`.
    "%
    =
      std.contract.custom (fun label value =>
        let checked = value | _Metal2VulkanConfigShape in
        _validate_metal2vulkan_config_fn checked
        |> match {
          'Ok => 'Ok checked,
          'Error e => label |> std.contract.label.with_message "Metal2VulkanConfig: %{e.message}" |> std.contract.blame,
        }
      ),

  _is_valid_vulkan_version
    | doc "Raw Vulkan version predicate for unit tests."
    | not_exported
    = _is_valid_vulkan_version,

  _validate_metal2vulkan_config
    | doc "Raw validator for unit tests."
    | not_exported
    = _validate_metal2vulkan_config_fn,

  _validate_metal2vulkan_host
    | doc "Raw machine-level validator for unit tests."
    | not_exported
    = _validate_metal2vulkan_host_fn,

  Metal2VulkanRequiresCompatibleHost
    | doc "Machine-level validator: Machine.metal2vulkan ICD profile must match host platform."
    = std.contract.from_validator _validate_metal2vulkan_host_fn,
}
