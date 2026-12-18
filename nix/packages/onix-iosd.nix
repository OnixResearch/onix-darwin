# SPDX-License-Identifier: GPL-3.0-or-later
# Native Linux desktop session daemon (`onix-iosd`) for iPadOS/iOS apps via x86Sim.
# Built in Rust (`crates/onix-iosd`, FCIS: pure `core.rs` + imperative shell).
{ pkgs
, system
, x86sim
, onixIos ? null
}:

let
  inherit (pkgs) lib;
  rustBuilders = import ../rust.nix { inherit lib; };
  runtimeInputs =
    [
      pkgs.coreutils
      pkgs.dbus
      pkgs.glib
      pkgs.libnotify
      pkgs.wl-clipboard
      x86sim
    ]
    ++ lib.optional (onixIos != null) onixIos;
  runtimePath = lib.makeBinPath runtimeInputs;
in
lib.optionalAttrs (system == "x86_64-linux") {
  onix-iosd = rustBuilders.mkOnixRustPackage {
    inherit pkgs;
    pname = "onix-iosd";
    version = "0.1.0";

    nativeBuildInputs = [
      pkgs.makeWrapper
    ];

    postInstall = ''
      wrapProgram "$out/bin/onix-iosd" \
        --prefix PATH : "${runtimePath}" \
        --set-default ONIX_IOSD_DEFAULT_X86SIM_BIN "${x86sim}/bin/x86sim" \
        --set-default SIMFB_RING_IDLE_MS "1000" \
        ${lib.optionalString (onixIos != null) ''--set-default ONIX_IOSD_DEFAULT_ONIX_IOS_BIN "${onixIos}/bin/onix-ios"''}
    '';

    meta = {
      description = "Native Linux desktop session daemon for x86Sim iPadOS/iOS apps (theme, contrast/accent, frontmost curtain, shared Linux dirs, notifications, xdg-activation, clipboard, CoW pool)";
      license = lib.licenses.gpl3Plus;
      platforms = [ "x86_64-linux" ];
      mainProgram = "onix-iosd";
    };
  };
}
