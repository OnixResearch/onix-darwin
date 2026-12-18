# SPDX-License-Identifier: Apache-2.0
# Semantic Accessibility-Tree MCP v2 Server & CLI (`onix-ios-mcp`).
# Built in Rust (`crates/onix-ios-mcp`); ZERO Apple binaries; ZERO Nix store references to x86sim or qemu-vphone.
{ pkgs, system, onixDarwinLib ? null }:

let
  inherit (pkgs) lib;
  rustBuilders = import ../rust.nix { inherit lib; };
in
lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
  onix-ios-mcp = rustBuilders.mkOnixRustPackage {
    inherit pkgs;
    pname = "onix-ios-mcp";
    version = "2.0.0";

    passthru = {
      mcpProtocolVersion = "2024-11-05";
      mcpServerVersion = "2.0.0";
      toolCount = 13;
    };

    meta = {
      description = "Semantic Accessibility-Tree MCP v2 server and CLI for OnixOS iOS/iPadOS (pure Apache-2.0, zero x86sim/Apple store refs)";
      homepage = "https://github.com/OnixResearch/onix-darwin";
      license = lib.licenses.asl20;
      platforms = lib.platforms.linux;
      mainProgram = "onix-ios-mcp";
    };
  };
}
