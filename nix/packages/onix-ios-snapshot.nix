# SPDX-License-Identifier: Apache-2.0
# Instant CoW per-device & per-app state snapshots, diffing, cloning, and rollback.
# Built in Rust (`crates/onix-ios-snapshot`) + GNU coreutils (`cp --reflink=auto`);
# ZERO Nix store references to x86sim or qemu-vphone.
{ pkgs, system, onixDarwinLib ? null }:

let
  inherit (pkgs) lib;
  rustBuilders = import ../rust.nix { inherit lib; };
in
lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
  onix-ios-snapshot = rustBuilders.mkOnixRustPackage {
    inherit pkgs;
    pname = "onix-ios-snapshot";
    version = "0.1.0";

    nativeBuildInputs = [
      pkgs.makeWrapper
    ];

    postInstall = ''
      wrapProgram "$out/bin/onix-ios-snapshot" \
        --prefix PATH : "${lib.makeBinPath [ pkgs.coreutils ]}"
    '';

    passthru = {
      snapshotSchema = "onix-ios-snapshot-v1";
    };

    meta = {
      description = "Instant CoW per-device and per-app state snapshots, diffing, cloning, and rollback for OnixOS iOS/iPadOS";
      homepage = "https://github.com/OnixResearch/onix-darwin";
      license = lib.licenses.asl20;
      platforms = lib.platforms.linux;
      mainProgram = "onix-ios-snapshot";
    };
  };
}
