{ lib }:

let
  apfsFuseMod = import ./apfs-fuse.nix { inherit lib; };
  qemuSptmMod = import ./qemu-sptm.nix { inherit lib; };
  xnulinuxMod = import ./xnulinux.nix { inherit lib; };
  xnulinuxPackagesMod = import ./xnulinux-packages.nix { inherit lib; };
  darwinVmMod = import ./darwin-vm.nix { inherit lib; };
  kernariumMod = import ./kernarium.nix { inherit lib; };
  kernariumBundleMod = import ./kernarium-bundle.nix { inherit lib; };
  iosWindowBridgeMod = import ./ios-window-bridge.nix { inherit lib; };
in
apfsFuseMod
// qemuSptmMod
// xnulinuxMod
// xnulinuxPackagesMod
// darwinVmMod
// kernariumMod
// kernariumBundleMod
// iosWindowBridgeMod
