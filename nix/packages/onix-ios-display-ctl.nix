# SPDX-License-Identifier: Apache-2.0
# Host-side Dynamic Display & Multi-Display Control Plane (onix-simfb-ctrl-v1)
# built in Rust (`crates/onix-ios-display-ctl`), plus Darwin arm64 clean-room
# `libonix_display_reflow.dylib` and standalone C11 protocol/stub assets.
# ZERO Nix store references to x86sim, qemu-vphone, clang, or llvm at runtime.
{ pkgs, system, onixDarwinLib ? null }:

let
  inherit (pkgs) lib;
  rustBuilders = import ../rust.nix { inherit lib; };
in
lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
  onix-ios-display-ctl = rustBuilders.mkOnixRustPackage {
    inherit pkgs;
    pname = "onix-ios-display-ctl";
    version = "0.3.0";

    nativeBuildInputs = [
      pkgs.llvmPackages_20.clang-unwrapped
      pkgs.llvmPackages_20.lld
    ];

    postInstall = ''
      clang \
        --target=arm64-apple-ios17.0-simulator \
        -fPIC \
        -O2 \
        -fno-stack-protector \
        -Wall -Wextra -Werror \
        -nostdinc \
        -I${../../tools/onix-ios-display-ctl/simfb-sdk-stub/include} \
        -c ${../../tools/onix-ios-display-ctl/reflow-shim/onix_display_reflow.c} \
        -o onix_display_reflow.o

      ld64.lld \
        -arch arm64 \
        -platform_version ios-simulator 17.0 17.0 \
        -dylib \
        -adhoc_codesign \
        -install_name @rpath/libonix_display_reflow.dylib \
        onix_display_reflow.o \
        ${../../tools/onix-ios-display-ctl/simfb-sdk-stub/tbd/libSystem.B.tbd} \
        ${../../tools/onix-ios-display-ctl/simfb-sdk-stub/tbd/libobjc.A.tbd} \
        -o libonix_display_reflow.dylib

      mkdir -p "$out/lib" "$out/share/onix-ios-display-ctl/patches" "$out/share/onix-ios-display-ctl/reflow-shim"
      install -m 0755 libonix_display_reflow.dylib \
        "$out/lib/libonix_display_reflow.dylib"
      install -m 0644 ${../../tools/onix-ios-display-ctl/reflow-shim/onix_display_reflow.c} \
        "$out/share/onix-ios-display-ctl/reflow-shim/onix_display_reflow.c"
      install -m 0644 ${../../tools/onix-ios-display-ctl/simfb_ctrl.h} \
        "$out/share/onix-ios-display-ctl/simfb_ctrl.h"
      install -m 0644 ${../../tools/onix-ios-display-ctl/simfb_ctrl.c} \
        "$out/share/onix-ios-display-ctl/simfb_ctrl.c"
      install -m 0644 ${../../tools/onix-ios-display-ctl/patches/simfb-multidisplay-resize.patch} \
        "$out/share/onix-ios-display-ctl/patches/simfb-multidisplay-resize.patch"
      cp -r ${../../tools/onix-ios-display-ctl/simfb-sdk-stub} \
        "$out/share/onix-ios-display-ctl/simfb-sdk-stub"
      chmod -R u+w "$out/share/onix-ios-display-ctl/simfb-sdk-stub"
    '';

    passthru = {
      protocol = "onix-simfb-ctrl-v1";
      buildSimfbSchema = "onix-ios-display-ctl-build-simfb-v1";
      maxDisplays = 8;
    };

    meta = {
      description = "Host-side dynamic display & multi-display control plane for OnixOS iPadOS/iOS simulator windows";
      homepage = "https://github.com/OnixResearch/onix-darwin";
      license = lib.licenses.asl20;
      platforms = lib.platforms.linux;
      mainProgram = "onix-ios-display-ctl";
    };
  };
}
