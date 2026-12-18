# SPDX-License-Identifier: Apache-2.0
# Curated Open-Source iPadOS/iOS App Catalog & GitHub Release Installer.
# Built in Rust (`crates/onix-ios-catalog`); ZERO Apple binaries; ZERO Nix store references to x86sim or qemu-vphone.
{ pkgs, system, onixDarwinLib ? null }:

let
  inherit (pkgs) lib;
  rustBuilders = import ../rust.nix { inherit lib; };
in
lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
  onix-ios-catalog = rustBuilders.mkOnixRustPackage {
    inherit pkgs;
    pname = "onix-ios-catalog";
    version = "0.3.0";

    nativeBuildInputs = [
      pkgs.makeWrapper
    ];

    postInstall = ''
      mkdir -p "$out/share/onix-ios-catalog"
      install -m 0644 ${../../tools/onix-ios-catalog/catalog.json} \
        "$out/share/onix-ios-catalog/catalog.json"
      wrapProgram "$out/bin/onix-ios-catalog" \
        --set-default ONIX_IOS_CATALOG_FILE "$out/share/onix-ios-catalog/catalog.json"
    '';

    passthru = {
      catalogSchema = "onix-ios-catalog-v1";
      catalogFile = "${../../tools/onix-ios-catalog/catalog.json}";
    };

    meta = {
      description = "Curated open-source iPadOS/iOS app catalog, Zero-Mac cross-compile builder, and Onix App Center TUI for OnixOS";
      homepage = "https://github.com/OnixResearch/onix-darwin";
      license = lib.licenses.asl20;
      platforms = lib.platforms.linux;
      mainProgram = "onix-ios-catalog";
    };
  };
}
