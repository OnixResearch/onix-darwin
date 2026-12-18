# SPDX-License-Identifier: Apache-2.0
# Native Linux hardware pass-through bridge for OnixOS iOS/iPadOS (v0.2.0):
#   - Linux evdev gamepads -> simhid.sock
#   - MPRIS2 media-key bridge -> simhid.sock USB Consumer Control Page 0x0c & volume buttons
#   - Bidirectional PipeWire audio bridge (`pw-cat`/`pw-play`/`pw-record`/`pacat`), `<BII` CoreAudio tap socket, `wpctl` control
#   - Zero-copy V4L2/synthetic `ONIXCAM1` camera ring producer (`onix-ios-cam-ring`) + `camera-bridge`
#   - PipeWire/PulseAudio stream tagging, WirePlumber rules, and unified `media-status` / `probe-hardware`
# Built in Rust (`crates/onix-ios-hw-bridge`); ZERO Nix store references to x86sim or qemu-vphone.
{ pkgs, system, onixDarwinLib ? null }:

let
  inherit (pkgs) lib;
  rustBuilders = import ../rust.nix { inherit lib; };
in
lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
  onix-ios-hw-bridge = rustBuilders.mkOnixRustPackage {
    inherit pkgs;
    pname = "onix-ios-hw-bridge";
    version = "0.2.0";

    passthru = {
      gamepadSchema = "onix-ios-hw-gamepad-v1";
      mprisSchema = "onix-ios-hw-mpris-v1";
      pipewireEnvSchema = "onix-ios-hw-pipewire-env-v1";
      probeSchema = "onix-ios-hw-probe-v1";
      camRingSchema = "onix-ios-cam-ring-v1";
      audioBridgeSchema = "onix-ios-hw-audio-bridge-v1";
      audioControlSchema = "onix-ios-hw-audio-control-v1";
      cameraBridgeSchema = "onix-ios-hw-camera-bridge-v1";
      mediaStatusSchema = "onix-ios-hw-media-status-v1";
    };

    meta = {
      description = "Native Linux evdev gamepad, MPRIS2, bidirectional PipeWire audio, and zero-copy V4L2/ONIXCAM1 camera bridge for OnixOS iOS/iPadOS";
      homepage = "https://github.com/OnixResearch/onix-darwin";
      license = lib.licenses.asl20;
      platforms = lib.platforms.linux;
      mainProgram = "onix-ios-hw-bridge";
    };
  };
}
