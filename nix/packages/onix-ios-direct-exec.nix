# SPDX-License-Identifier: Apache-2.0
# Layer B.2 Milestones 1, 2 & 3: Zero-SpringBoard arm64 iOS Simulator Mach-O
# Runner (onix-ios-direct-exec), Minimal CARenderServer / IOSurface Host Shim
# (onix-ios-direct-surface), and Clean-Room GUI Interpose Shim source + Linux
# host self-test library (libonix_direct_surface_hosttest.so).
# Host binaries built in Rust (`crates/onix-ios-direct-exec`); Darwin arm64
# injected interpose shim stays pure C11. ZERO Nix store references to x86sim
# or qemu-vphone, ZERO Apple SDKs or proprietary Apple binaries.
{ pkgs, system, onixDarwinLib ? null }:

let
  inherit (pkgs) lib;
  rustBuilders = import ../rust.nix { inherit lib; };
in
lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
  onix-ios-direct-exec = rustBuilders.mkOnixRustPackage {
    inherit pkgs;
    pname = "onix-ios-direct-exec";
    version = "0.4.0";

    postInstall = ''
      "$CC" -std=c11 -Wall -Wextra -Werror -fPIC -shared -pthread -O2 \
        -I${../../tools/onix-ios-direct-exec/interpose} \
        -o libonix_direct_surface_hosttest.so \
        ${../../tools/onix-ios-direct-exec/interpose/onix_direct_surface_shim.c}

      mkdir -p "$out/lib" "$out/share/onix-ios-direct-exec/interpose"
      install -m 0755 ./libonix_direct_surface_hosttest.so \
        "$out/lib/libonix_direct_surface_hosttest.so"
      install -m 0644 ${../../tools/onix-ios-direct-exec/interpose/onix_direct_surface_shim.c} \
        "$out/share/onix-ios-direct-exec/interpose/onix_direct_surface_shim.c"
      install -m 0644 ${../../tools/onix-ios-direct-exec/interpose/onix_direct_surface_shim.h} \
        "$out/share/onix-ios-direct-exec/interpose/onix_direct_surface_shim.h"
      install -m 0644 ${../../tools/onix-ios-direct-exec/interpose/libSystem.B.tbd} \
        "$out/share/onix-ios-direct-exec/interpose/libSystem.B.tbd"
      install -m 0644 ${../../tools/onix-ios-direct-exec/interpose/onix_direct_demo_app.c} \
        "$out/share/onix-ios-direct-exec/interpose/onix_direct_demo_app.c"
    '';

    passthru = {
      probeSchema = "onix-ios-direct-exec-probe-v1";
      planSchema = "onix-ios-direct-exec-plan-v1";
      runSchema = "onix-ios-direct-exec-run-v1";
      surfaceRunSchema = "onix-ios-direct-exec-surface-run-v1";
      smokeSchema = "onix-ios-direct-exec-smoke-v1";
      inspectShimSchema = "onix-ios-direct-exec-inspect-shim-v1";
      buildShimSchema = "onix-ios-direct-exec-build-shim-v1";
      buildDemoSchema = "onix-ios-direct-exec-build-demo-v1";
      surfaceProtocol = "onix-direct-surface-v1";
      hostTestShimLib = "lib/libonix_direct_surface_hosttest.so";
      interposeSourceDir = "share/onix-ios-direct-exec/interpose";
    };

    meta = {
      description = "Layer B.2 Milestones 1-3 zero-SpringBoard arm64 iOS Simulator Mach-O runner, CARenderServer/IOSurface host shim, and clean-room GUI interpose shim";
      homepage = "https://github.com/OnixResearch/onix-darwin";
      license = lib.licenses.asl20;
      platforms = lib.platforms.linux;
      mainProgram = "onix-ios-direct-exec";
    };
  };
}
