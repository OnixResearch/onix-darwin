# SPDX-License-Identifier: Apache-2.0
# Barrel export for all onix-darwin Nickel configuration contracts.
{
  apple_vault
    | doc "BYO Apple runtime, IPSW, SDK, IPA, and trustcache vault manifest contracts (`onix-apple-vault-manifest-v1`)."
    = import "apple-vault.ncl",

  device_backend
    | doc "Unified DeviceBackend control plane & MCP server contracts (`onix-darwin-ctl`)."
    = import "device-backend.ncl",

  x86sim
    | doc "x86Sim + agent-sim deployment contracts (`x86_64-linux`)."
    = import "x86sim.ncl",

  vphone
    | doc "vphone-linux (`qemu-vphone` + `reims-vgpu`) contracts with AGPL-3.0 isolation enforcement."
    = import "vphone.ncl",

  hakios
    | doc "HakiOS (`hakios-xnu-kernel` QEMU OSS + Snapdragon RAM-boot) contracts."
    = import "hakios.ncl",

  xnulinux
    | doc "Linux-hosted XNU (`fki.ko` + `xnu.ko`) contracts."
    = import "xnulinux.ncl",

  darwin_vm
    | doc "QEMU SPTM / Darwin VM (`qemu-sptm`) contracts."
    = import "darwin-vm.ncl",

  kernarium
    | doc "Kernarium / Andarium (Linux & Android on iOS/macOS) contracts."
    = import "kernarium.ncl",

  metal2vulkan
    | doc "Shared Metal-to-Vulkan (`metal2vulkan`) Vulkan capability and ICD profile contracts across vphone, xnulinux, and x86sim."
    = import "metal2vulkan.ncl",
}
