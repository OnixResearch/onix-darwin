# SPDX-License-Identifier: Apache-2.0
# Frameless single-app web kiosk streamer for x86Sim SFBR/simhid (strictly out-of-process).
# Zero Nix store references to x86sim or qemu-vphone; native Rust binary.
{ pkgs, system, onixDarwinLib }:

let
  inherit (pkgs) lib;
  rustBuilders = import ../rust.nix { inherit lib; };
in
lib.optionalAttrs (system == "x86_64-linux") {
  onix-x86sim-web-kiosk = rustBuilders.mkOnixRustPackage {
    inherit pkgs;
    pname = "onix-x86sim-web-kiosk";
    crate = "onix-x86sim-bridge";
    version = "0.1.0";
    cargoBuildFlags = [ "--bin" "onix-x86sim-web-kiosk" ];

    passthru = {
      protocol = onixDarwinLib.iosWindowProtocolVersion;
    };

    meta = {
      description = "Out-of-process frameless single-app web kiosk streamer for x86Sim SFBR/simhid";
      homepage = "https://github.com/OnixResearch/onix-darwin";
      license = lib.licenses.asl20;
      platforms = [ "x86_64-linux" ];
      mainProgram = "onix-x86sim-web-kiosk";
    };
  };
}
