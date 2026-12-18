# SPDX-License-Identifier: Apache-2.0
# Minimal shared Nickel contract primitives for onix-darwin.
#
# Provides `NonEmptyString`, `PositiveInteger`, `Sha256Hex`, and `PublicRef`
# (zero `/nix/store/` paths and zero secret markers) so every `lib/*.ncl`
# contract evaluates cleanly standalone inside `onix-darwin` without requiring
# external `-I` include paths.
let _sha256_hex_re = "^[0-9a-f]{64}$" in
let _secret_markers = ["begin private key", "authorization: bearer", "password=", "secret=", "token=", "/run/secrets"] in

let _contains_secret_fn = fun value =>
  if !std.is_string value then
    false
  else
    let lowered = std.string.lowercase value in
    std.array.any (fun marker => std.string.contains marker lowered) _secret_markers
in

let _is_valid_non_empty_string_fn = fun val =>
  std.is_string val && std.string.length val > 0
in

let _is_valid_positive_integer_fn = fun val =>
  std.is_number val && val >= 1 && val % 1 == 0
in

let _is_valid_sha256_hex_fn = fun val =>
  std.is_string val && std.string.is_match _sha256_hex_re val
in

let _is_valid_public_ref_fn = fun val =>
  _is_valid_non_empty_string_fn val
  && !(_contains_secret_fn val)
  && !(std.string.contains "/nix/store/" val)
in

{
  _contains_secret
    | doc "Raw predicate checking whether a string contains common secret markers."
    | not_exported
    = _contains_secret_fn,

  _is_valid_non_empty_string
    | doc "Raw predicate for NonEmptyString."
    | not_exported
    = _is_valid_non_empty_string_fn,

  _is_valid_positive_integer
    | doc "Raw predicate for PositiveInteger."
    | not_exported
    = _is_valid_positive_integer_fn,

  _is_valid_sha256_hex
    | doc "Raw predicate for Sha256Hex."
    | not_exported
    = _is_valid_sha256_hex_fn,

  _is_valid_public_ref
    | doc "Raw predicate for PublicRef (non-empty, no /nix/store/, no secret markers)."
    | not_exported
    = _is_valid_public_ref_fn,

  NonEmptyString
    | doc "A string with at least one character."
    =
      std.contract.custom (fun label value =>
        if _is_valid_non_empty_string_fn value then
          'Ok value
        else
          label
          |> std.contract.label.with_message "expected a non-empty string"
          |> std.contract.blame
      ),

  PositiveInteger
    | doc "A positive integer (>= 1, no fractional part)."
    =
      std.contract.custom (fun label value =>
        if _is_valid_positive_integer_fn value then
          'Ok value
        else
          label
          |> std.contract.label.with_message "expected a positive integer, got `%{std.to_string value}`"
          |> std.contract.label.with_notes [
            "Must be a whole number >= 1.",
          ]
          |> std.contract.blame
      ),

  Sha256Hex
    | doc "A 64-character lowercase hexadecimal SHA-256 digest."
    =
      std.contract.custom (fun label value =>
        if _is_valid_sha256_hex_fn value then
          'Ok value
        else
          label
          |> std.contract.label.with_message "expected a 64-lowercase-hex SHA-256 digest"
          |> std.contract.blame
      ),

  PublicRef
    | doc "A non-empty public string containing neither /nix/store/ paths nor secret markers."
    =
      std.contract.custom (fun label value =>
        if _is_valid_public_ref_fn value then
          'Ok value
        else
          label
          |> std.contract.label.with_message "expected a public reference outside /nix/store/ without secrets"
          |> std.contract.blame
      ),
}
