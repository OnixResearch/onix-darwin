# SPDX-License-Identifier: Apache-2.0
# BYO Apple Runtime / IPSW / SDK Vault Manifest contracts (`onix-apple-vault-manifest-v1`).
#
# Enforces the OnixOS / onix-darwin Zero-Apple-Binary invariant:
# - schema version MUST be `"onix-apple-vault-manifest-v1"`;
# - every asset path and vault root MUST live strictly outside `/nix/store/`;
# - zero secret markers (`begin private key`, `authorization: bearer`, etc.);
# - valid asset kinds: `'ipsw`, `'simulator_runtime`, `'sdk`, `'ipa`, `'trustcache`;
# - every asset MUST carry a 64-lowercase-hex SHA-256 digest;
# - explicit non-empty `non_claims` array bounding provenance and licensing.
let contracts = import "contracts.ncl" in
let _has = fun field record => std.is_record record && std.record.has_field field record in
let _is_public_ref = contracts._is_valid_public_ref in
let _is_sha256_hex = contracts._is_valid_sha256_hex in
let _NonEmptyString = contracts.NonEmptyString in

let _default_non_claims = [
  "onix-apple-vault manifests describe operator-supplied BYO Apple assets outside the Nix store",
  "onix-darwin never ships, fetches, caches, or redistributes Apple IPSWs, simulator runtimes, SDKs, IPAs, or trustcaches",
  "manifest validation verifies metadata hygiene and digests only; it does not grant Apple software licensing or FairPlay decryption",
]
in

let _AppleVaultAssetKind = [| 'ipsw, 'simulator_runtime, 'sdk, 'ipa, 'trustcache |] in
let _valid_asset_kinds = ['ipsw, 'simulator_runtime, 'sdk, 'ipa, 'trustcache] in

let _AppleVaultAssetShape = {
  id
    | doc "Logical operator-chosen identifier for this BYO Apple asset (e.g. ios-27.2-iphone12-ipsw)."
    | _NonEmptyString,
  kind
    | doc "BYO Apple asset category: 'ipsw, 'simulator_runtime, 'sdk, 'ipa, or 'trustcache."
    | _AppleVaultAssetKind,
  path
    | doc "Operator-local filesystem path or vault-relative path to the asset (never a /nix/store/ path)."
    | _NonEmptyString,
  sha256
    | doc "Expected 64-lowercase-hex SHA-256 digest of the operator-local asset."
    | _NonEmptyString,
  os_version
    | doc "Optional Apple OS or SDK version label (e.g. 27.2, 16.5)."
    | _NonEmptyString
    | optional,
  build_id
    | doc "Optional Apple build identifier (e.g. 24B119)."
    | _NonEmptyString
    | optional,
  notes
    | doc "Optional non-sensitive operator notes about provenance or target device."
    | _NonEmptyString
    | optional,
}
in

let _AppleVaultManifestShape = {
  schema
    | doc "Manifest schema identifier. Must be \"onix-apple-vault-manifest-v1\"."
    | _NonEmptyString
    | default
    = "onix-apple-vault-manifest-v1",
  vault_root
    | doc "Optional operator-local vault directory outside /nix/store/ (e.g. /var/lib/onix-darwin/vault)."
    | _NonEmptyString
    | optional,
  assets
    | doc "Operator-supplied BYO Apple asset entries verified by onix-apple-vault."
    | Array _AppleVaultAssetShape
    | default
    = [],
  non_claims
    | doc "Explicit non-claims separating BYO vault metadata from Apple redistribution or licensing claims."
    | Array _NonEmptyString
    | default
    = _default_non_claims,
}
in

let _validate_asset_fn = fun asset =>
  if !std.is_record asset then
    ["vault asset entry must be a record"]
  else
    let id_errs =
      if !(_has "id" asset && _is_public_ref asset.id) then
        ["asset.id must be a public non-empty string without /nix/store/ or secrets"]
      else
        []
    in
    let kind_errs =
      if !(_has "kind" asset && std.array.elem asset.kind _valid_asset_kinds) then
        ["asset.kind must be one of 'ipsw, 'simulator_runtime, 'sdk, 'ipa, 'trustcache"]
      else
        []
    in
    let path_errs =
      if !(_has "path" asset && _is_public_ref asset.path) then
        ["asset.path must be an operator-local path outside /nix/store/ without secrets"]
      else
        []
    in
    let sha_errs =
      if !(_has "sha256" asset && _is_sha256_hex asset.sha256) then
        ["asset.sha256 must be 64 lowercase hex characters"]
      else
        []
    in
    let opt_errs =
      (if _has "os_version" asset && !(_is_public_ref asset.os_version) then ["asset.os_version must be a public string without /nix/store/ or secrets"] else [])
      @ (if _has "build_id" asset && !(_is_public_ref asset.build_id) then ["asset.build_id must be a public string without /nix/store/ or secrets"] else [])
      @ (if _has "notes" asset && !(_is_public_ref asset.notes) then ["asset.notes must be a public string without /nix/store/ or secrets"] else [])
    in
    id_errs @ kind_errs @ path_errs @ sha_errs @ opt_errs
in

let _validate_apple_vault_manifest_fn = fun manifest =>
  if !std.is_record manifest then
    'Error { message = "apple-vault manifest must be a record" }
  else
    let schema = if _has "schema" manifest then manifest.schema else "" in
    let assets = if _has "assets" manifest then manifest.assets else [] in
    let non_claims = if _has "non_claims" manifest then manifest.non_claims else _default_non_claims in
    let asset_errors =
      if !std.is_array assets then
        ["assets must be an array"]
      else
        std.array.flat_map _validate_asset_fn assets
    in
    let errors =
      (if schema != "onix-apple-vault-manifest-v1" then ["schema must be \"onix-apple-vault-manifest-v1\", got '%{std.to_string schema}'"] else [])
      @ (if _has "vault_root" manifest && !(_is_public_ref manifest.vault_root) then ["vault_root must be an operator-local path outside /nix/store/ without secrets"] else [])
      @ asset_errors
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

{
  AppleVaultAssetKind
    | doc "Valid BYO Apple asset kinds: 'ipsw, 'simulator_runtime, 'sdk, 'ipa, or 'trustcache."
    = _AppleVaultAssetKind,

  AppleVaultAsset
    | doc "Single BYO Apple asset record inside an onix-apple-vault manifest."
    = _AppleVaultAssetShape,

  default_non_claims
    | doc "Default non-claims recorded on onix-apple-vault manifests."
    = _default_non_claims,

  AppleVaultManifest
    | doc m%"
      Validated `onix-apple-vault-manifest-v1` contract enforcing zero
      `/nix/store/` paths, zero secret markers, valid asset kinds, 64-hex
      SHA-256 digests, and non-empty `non_claims`.
    "%
    =
      std.contract.custom (fun label value =>
        let checked = value | _AppleVaultManifestShape in
        _validate_apple_vault_manifest_fn checked
        |> match {
          'Ok => 'Ok checked,
          'Error e => label |> std.contract.label.with_message "AppleVaultManifest: %{e.message}" |> std.contract.blame,
        }
      ),

  _validate_apple_vault_manifest
    | doc "Raw manifest validator for unit tests."
    | not_exported
    = _validate_apple_vault_manifest_fn,
}
