{ pkgs, system, onixDarwinLib }:

let
  inherit (pkgs) lib;
  isLinux = pkgs.stdenv.hostPlatform.isLinux;
  isAarch64Linux = system == "aarch64-linux";
  isX86_64Linux = system == "x86_64-linux";
  isAarch64Darwin = system == "aarch64-darwin";

  sampleKernariumMachine = {
    class = "darwin";
    system = "aarch64-darwin";
    kernarium = {
      guest_kind = "linux_uml";
      guest_arch = "aarch64";
      guest_page_size_kib = 4;
      abi_fingerprint = onixDarwinLib.kernariumAbiFingerprint;
      distribution.method = "sideload_altstore";
      budget_plan = {
        memory_mib = 512;
        entitlements = [
          "com.apple.developer.kernel.increased-memory-limit"
          "com.apple.developer.kernel.extended-virtual-addressing"
        ];
      };
      non_claims = [
        "sample bundle verifies 4 KiB EROFS layout only; does not sign an IPA or prove Jetsam survival"
      ];
    };
  };

  optionalImport = path:
    if builtins.pathExists path then import path { inherit pkgs system onixDarwinLib; } else { };

  metal2vulkanPackages =
    if isLinux then
      import ./metal2vulkan.nix { inherit pkgs system onixDarwinLib; }
    else
      { };

  optionalImportWithM2v = path:
    if builtins.pathExists path then
      import path { inherit pkgs system onixDarwinLib metal2vulkanPackages; }
    else
      { };

  x86simPackages = optionalImportWithM2v ./x86sim.nix;
  x86simWebKioskPackages = optionalImport ./x86sim-web-kiosk.nix;
  x86simSnapshotPackages = optionalImport ./onix-ios-snapshot.nix;
  sceneMuxPackages = optionalImport ./onix-ios-scene-mux.nix;
  darwinCtlPackages = optionalImport ./darwin-ctl.nix;
  vphonePackages = optionalImportWithM2v ./vphone.nix;
  catalogPackages = optionalImport ./onix-ios-catalog.nix;
  displayCtlPackages = optionalImport ./onix-ios-display-ctl.nix;
  mcpPackages = optionalImport ./onix-ios-mcp.nix;
  hwBridgePackages = optionalImport ./onix-ios-hw-bridge.nix;
  iosWindow = onixDarwinLib.mkIosWindowClient { inherit pkgs; };
  iosWindowWlPackages =
    lib.optionalAttrs (isLinux && (onixDarwinLib ? mkIosWindowWaylandClient)) {
      onix-ios-window-wl = onixDarwinLib.mkIosWindowWaylandClient { inherit pkgs; };
    };
  onixIosFn = import ./onix-ios.nix;
  onixIosPackages =
    if isLinux then
      onixIosFn (
        lib.intersectAttrs (builtins.functionArgs onixIosFn) {
          inherit pkgs system iosWindow;
          x86sim = if isX86_64Linux then (x86simPackages.x86sim or null) else null;
          bridge = if isX86_64Linux then (x86simPackages.onix-x86sim-surface-bridge or null) else null;
          webKiosk = if isX86_64Linux then (x86simWebKioskPackages.onix-x86sim-web-kiosk or null) else null;
          vphoneBridge = vphonePackages.onix-vphone-surface-bridge or null;
          qemuSptm = null;
          snapshotTool = x86simSnapshotPackages.onix-ios-snapshot or null;
          sceneMux = sceneMuxPackages.onix-ios-scene-mux or null;
          darwinCtl = darwinCtlPackages.onix-darwin-ctl or null;
          catalogTool = catalogPackages.onix-ios-catalog or null;
          displayCtl = displayCtlPackages.onix-ios-display-ctl or null;
          iosWindowWl = iosWindowWlPackages.onix-ios-window-wl or null;
          onixIosMcp = mcpPackages.onix-ios-mcp or null;
          hwBridge = hwBridgePackages.onix-ios-hw-bridge or null;
        }
      )
    else
      { };
  onixIosdPackages =
    if isX86_64Linux then
      import ./onix-iosd.nix {
        inherit pkgs system;
        x86sim = x86simPackages.x86sim;
        onixIos = onixIosPackages.onix-ios;
      }
    else
      { };
in
{
  default = if isLinux then onixIosPackages.onix-ios else darwinCtlPackages.onix-darwin-ctl;
  kernarium-handoff = onixDarwinLib.mkKernariumHandoffVerifier { inherit pkgs; };
}
// lib.optionalAttrs isLinux {
  apfs-fuse = onixDarwinLib.resolveApfsFuse { inherit pkgs; };
  qemu-sptm = onixDarwinLib.mkQemuSptm { inherit pkgs; };
  xnulinux-drmd = onixDarwinLib.mkXnudrmd {
    inherit pkgs;
    metal2vulkan = metal2vulkanPackages.metal2vulkan;
  };
  xnulinux-tools = onixDarwinLib.mkXnulinuxTools { inherit pkgs; };
  kernarium-sample-bundle = onixDarwinLib.mkKernariumBundle {
    inherit pkgs;
    machineName = "iphone-onixos";
    machineDef = sampleKernariumMachine;
  };
  onix-ios-window = iosWindow;
  onix-xnulinux-surface-bridge = onixDarwinLib.mkXnulinuxSurfaceBridge { inherit pkgs; };
}
// metal2vulkanPackages
// lib.optionalAttrs isAarch64Linux {
  xnulinux-fki-ko = onixDarwinLib.mkXnulinuxFkiModule {
    inherit pkgs;
    kernel = pkgs.linuxPackages.kernel;
  };
  xnulinux-xnu-ko = onixDarwinLib.mkXnulinuxXnuModule {
    inherit pkgs;
    kernel = pkgs.linuxPackages.kernel;
    fkiModule = onixDarwinLib.mkXnulinuxFkiModule {
      inherit pkgs;
      kernel = pkgs.linuxPackages.kernel;
    };
  };
}
// lib.optionalAttrs isAarch64Darwin {
  kernarium-macos-runner = onixDarwinLib.mkKernariumMacosRunner { inherit pkgs; };
  kernarium-ios-dylib-runner = onixDarwinLib.mkKernariumIosDylibRunner { inherit pkgs; };
  onix-ios-window-host = onixDarwinLib.mkIosWindowHostMac { inherit pkgs; };
}
// darwinCtlPackages
// x86simPackages
// x86simWebKioskPackages
// x86simSnapshotPackages
// onixIosPackages
// onixIosdPackages
// sceneMuxPackages
// vphonePackages
// catalogPackages
// displayCtlPackages
// mcpPackages
// hwBridgePackages
// iosWindowWlPackages
// optionalImportWithM2v ./x86sim-source.nix
// optionalImport ./hakios.nix
// optionalImport ./onix-ios-direct-exec.nix
// optionalImport ./apple-silicon-compute.nix
