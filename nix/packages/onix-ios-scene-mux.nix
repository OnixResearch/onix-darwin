# SPDX-License-Identifier: Apache-2.0
# Layer B multi-window scene multiplexer & Mach-O/Info.plist readiness analyzer.
# Built in Rust (`crates/onix-ios-scene-mux`); ZERO Nix store references to x86sim or qemu-vphone.
{ pkgs, system, onixDarwinLib ? null }:

let
  inherit (pkgs) lib;
  rustBuilders = import ../rust.nix { inherit lib; };
in
lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
  onix-ios-scene-mux = rustBuilders.mkOnixRustPackage {
    inherit pkgs;
    pname = "onix-ios-scene-mux";
    version = "0.1.0";

    passthru = {
      scenesSchema = "onix-ios-scenes-v1";
      inspectSchema = "onix-ios-app-inspect-v1";
    };

    meta = {
      description = "Layer B iPadOS multi-window scene multiplexer and direct Mach-O readiness analyzer";
      homepage = "https://github.com/OnixResearch/onix-darwin";
      license = lib.licenses.asl20;
      platforms = lib.platforms.linux;
      mainProgram = "onix-ios-scene-mux";
    };
  };
}
