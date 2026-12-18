# SPDX-License-Identifier: Apache-2.0
# Unified Apache-2.0 DeviceBackend control plane & MCP server (`onix-darwin-ctl`).
#
# Available on all 3 supported systems: x86_64-linux, aarch64-linux, aarch64-darwin.
#
# Strict License Firewall:
#   - Pure Rust (`Apache-2.0`).
#   - ZERO Nix store references to `qemu-vphone` (`AGPL-3.0-or-later`) or
#     `x86sim` (`GPL-3.0-or-later`). All communication with copyleft backends
#     happens strictly out-of-process over IPC sockets, SFBR shm, or runtime PATH.
{ pkgs, system, onixDarwinLib }:

let
  inherit (pkgs) lib;
  rustBuilders = import ../rust.nix { inherit lib; };
in
{
  onix-darwin-ctl = rustBuilders.mkOnixRustPackage {
    inherit pkgs;
    pname = "onix-darwin-ctl";
    crate = "onix-darwin-ctl";
    version = "0.1.0";
    cargoBuildFlags = [ "--bin" "onix-darwin-ctl" ];

    nativeBuildInputs = [
      pkgs.makeWrapper
    ];

    postInstall = ''
      wrapProgram "$out/bin/onix-darwin-ctl" \
        --suffix PATH : "${lib.makeBinPath [ pkgs.openssh ]}"
    '';

    passthru = {
      protocol = onixDarwinLib.iosWindowProtocolVersion;
      backends = [ "x86sim" "vphone" "xnulinux" "remote-mac" ];
    };

    meta = {
      description = "Unified Apache-2.0 DeviceBackend control plane and stdio MCP server for onix-darwin";
      license = lib.licenses.asl20;
      platforms = lib.platforms.linux ++ lib.platforms.darwin;
      mainProgram = "onix-darwin-ctl";
    };
  };
}
