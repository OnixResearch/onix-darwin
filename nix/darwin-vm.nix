# QEMU SPTM / Darwin VM (`qemu-sptm`) Nix lowering and proof-plan helpers.
#
# Lowers `Machine.darwin_vm` on Linux hosts (`x86_64-linux` or `aarch64-linux`)
# into deterministic `qemu-system-aarch64` command arguments (`-M darwin` or
# `-M vresearch`), public manifests, and non-physical TCG boot-proof templates.
#
# Fails closed on Windows-only `pvg = "reims"` (`vresearch_pvg_reims.c` depends
# on `qemu_win_ram_section()`) and enforces BYO-artifact hygiene for Apple OSes.
#
# r[impl apple-interop.darwin-vm-lowering]
{ lib }:

let
  manifestSchema = "onix-darwin-vm-artifact-manifest-v1";
  bootProofSchema = "onixos-darwin-vm-boot-proof-v1";
  storePathPrefix = "/nix/store/";
  secretMarkers = [
    "secret"
    "token"
    "password"
    "private"
    "key_material"
    "/run/secrets"
    "/run/credentials"
  ];

  nonEmptyString = value: builtins.isString value && value != "";
  isLowerHex = len: value: nonEmptyString value && builtins.match "[0-9a-f]{${toString len}}" value != null;
  hasSecretMarker =
    value:
    let
      lowered = lib.toLower (toString value);
    in
    lib.any (marker: lib.hasInfix marker lowered) secretMarkers;
  hasStorePathMarker = value: lib.hasInfix storePathPrefix (toString value);

  manifestErrors =
    path: value:
    if builtins.isString value then
      (lib.optional (hasSecretMarker value) "${path}: secret-like string is not allowed in darwin_vm manifest")
      ++ (lib.optional (hasStorePathMarker value) "${path}: store-path string is not public darwin_vm manifest metadata")
    else if builtins.isAttrs value then
      (lib.optional (value ? outPath || ((value.type or null) == "derivation")) "${path}: derivations are not public darwin_vm manifest metadata")
      ++ (lib.concatMap (
        field:
        (lib.optional (hasSecretMarker field) "${if path == "" then field else "${path}.${field}"}: secret-like field name is not allowed")
        ++ manifestErrors (if path == "" then field else "${path}.${field}") value.${field}
      ) (builtins.attrNames value))
    else if builtins.isList value then
      lib.concatMap (item: manifestErrors path item) value
    else
      [ ];

  assertPublicManifest =
    machineName: manifest:
    let
      errors = manifestErrors "manifest" manifest;
    in
    if errors == [ ] then
      manifest
    else
      throw "onix: darwin_vm machine '${machineName}' returned non-public manifest metadata:\n${lib.concatStringsSep "\n" errors}";

  normalizeDarwinVmConfig =
    raw:
    {
      machine = raw.machine or "vresearch";
      guest_os = raw.guest_os or "puredarwin";
      memory_mib = raw.memory_mib or 4096;
      cpus = raw.cpus or 2;
      sptm_enabled = raw.sptm_enabled or true;
      pvg = raw.pvg or "off";
      headless = raw.headless or true;
      apfs_tooling = raw.apfs_tooling or true;
      boot_args = raw.boot_args or "rd=md0 serial=3 -v -noprogress wdt=-1";
      artifacts = raw.artifacts or null;
      support_bundle = raw.support_bundle or null;
      non_claims = raw.non_claims or [
        "qemu-sptm runs pure software TCG emulation; no physical Apple Silicon hardware or SEP attestation claim"
        "PAC is disabled in qemu-sptm TCG and AppleImage4 ignition deadlock is patched in memory"
        "Apple IPSW firmware, SPTM, TXM, kernelcaches, and root disks are operator-supplied; OnixOS never ships or caches Apple binaries"
        "darwin_vm verification proofs do not authorize production deployment or physical readiness"
      ];
    };

  validateDarwinVmHost =
    { machineName
    , machineDef
    ,
    }:
    let
      system = machineDef.system or "";
      cls = machineDef.class or "nixos";
      cfg = normalizeDarwinVmConfig (machineDef.darwin_vm or { });
      add = cond: msg: if cond then [ ] else [ msg ];
      arts = cfg.artifacts;
      isPublicRef = v: nonEmptyString v && !hasStorePathMarker v && !hasSecretMarker v;
      errors =
        add (builtins.elem system [ "x86_64-linux" "aarch64-linux" ]) "darwin_vm requires a Linux host, got '${system}'"
        ++ add (builtins.elem cls [ "nixos" "apple_silicon" "onixos" ]) "darwin_vm requires host class nixos, apple_silicon, or onixos, got '${cls}'"
        ++ add (builtins.elem cfg.machine [ "darwin" "vresearch" ]) "unsupported darwin_vm machine '${toString cfg.machine}'"
        ++ add (builtins.elem cfg.guest_os [ "puredarwin" "ios" "macos" "watchos" "tvos" "visionos" ]) "unsupported darwin_vm guest_os '${toString cfg.guest_os}'"
        ++ add (builtins.elem cfg.pvg [ "off" "stub" "reims" ]) "unsupported darwin_vm pvg '${toString cfg.pvg}'"
        ++ add (cfg.pvg != "reims") "darwin_vm pvg = 'reims' is unsupported on Linux hosts (Windows qemu_win_ram_section ABI)"
        ++ add (cfg.machine != "darwin" || cfg.cpus == 1) "darwin_vm machine = 'darwin' is single-core only; set cpus = 1"
        ++ add (cfg.machine != "darwin" || cfg.pvg == "off") "darwin_vm pvg is only supported on machine = 'vresearch'"
        ++ add (builtins.isInt cfg.memory_mib && cfg.memory_mib >= 1024 && cfg.memory_mib <= 32768) "darwin_vm memory_mib must be 1024..32768"
        ++ add (builtins.isInt cfg.cpus && cfg.cpus >= 1 && cfg.cpus <= 8) "darwin_vm cpus must be 1..8"
        ++ add (cfg.guest_os == "puredarwin" || arts != null) "darwin_vm guest_os = '${cfg.guest_os}' requires operator-supplied artifacts"
        ++ (
          if arts != null then
            add (isPublicRef (arts.bootkc_ref or null)) "artifacts.bootkc_ref must be a public ref"
            ++ add (isLowerHex 64 (arts.bootkc_sha256 or null)) "artifacts.bootkc_sha256 must be 64 lowercase hex"
            ++ add (isPublicRef (arts.dtree_ref or null)) "artifacts.dtree_ref must be a public ref"
            ++ add (!cfg.sptm_enabled || isPublicRef (arts.sptm_ref or null)) "sptm_enabled requires artifacts.sptm_ref"
            ++ add (!cfg.sptm_enabled || isPublicRef (arts.txm_ref or null)) "sptm_enabled requires artifacts.txm_ref"
            ++ add ((arts ? ramdisk_ref && arts.ramdisk_ref != null) || (arts ? root_disk_ref && arts.root_disk_ref != null)) "artifacts requires ramdisk_ref or root_disk_ref"
          else
            [ ]
        )
        ++ add (builtins.isList cfg.non_claims && cfg.non_claims != [ ]) "darwin_vm non_claims must be non-empty";
    in
    if errors == [ ] then
      cfg
    else
      throw "onix: darwin_vm validation failed for '${machineName}': ${lib.concatStringsSep "; " errors}";

  darwinVmQemuArgs =
    { config }:
    let
      machineArg =
        if config.machine == "vresearch" then
          let
            pvgOpt = if config.pvg == "stub" then ",pvg=on" else ",pvg=off";
          in
          "vresearch${pvgOpt}"
        else
          "darwin";
      arts = config.artifacts;
      artifactArgs =
        if arts == null then
          [ ]
        else
          [ "-bootkc" arts.bootkc_ref "-dtree" arts.dtree_ref ]
          ++ lib.optionals (config.sptm_enabled && (arts.sptm_ref or null) != null) [ "-sptm" arts.sptm_ref ]
          ++ lib.optionals (config.sptm_enabled && (arts.txm_ref or null) != null) [ "-txm" arts.txm_ref ]
          ++ lib.optionals ((arts.trustcache_ref or null) != null) [ "-tc" arts.trustcache_ref ]
          ++ lib.optionals ((arts.ramdisk_ref or null) != null) [ "-ramdisk" arts.ramdisk_ref ]
          ++ lib.optionals ((arts.root_disk_ref or null) != null) [ "-drive" "file=${arts.root_disk_ref},if=virtio,format=raw" ];
    in
    [
      "qemu-system-aarch64"
      "-accel"
      "tcg"
      "-M"
      machineArg
      "-m"
      "${toString config.memory_mib}M"
      "-smp"
      (toString config.cpus)
      "-args"
      config.boot_args
    ]
    ++ lib.optionals config.headless [ "-nographic" "-serial" "mon:stdio" ]
    ++ artifactArgs;

  buildDarwinVmArtifacts =
    { machineName
    , machineDef
    , darwinVmSupport ? { }
    ,
    }:
    let
      cfg = validateDarwinVmHost { inherit machineName machineDef; };
      support =
        if cfg.support_bundle != null then
          if builtins.hasAttr cfg.support_bundle darwinVmSupport then
            darwinVmSupport.${cfg.support_bundle}
          else
            throw "onix: darwin_vm machine '${machineName}' requested missing darwinVmSupport bundle '${cfg.support_bundle}'"
        else
          null;
      qemuArgs = darwinVmQemuArgs { config = cfg; };
      manifest = assertPublicManifest machineName {
        schema = manifestSchema;
        machine = machineName;
        synthetic_target = "${machineName}-darwin-vm";
        host_system = machineDef.system;
        host_class = machineDef.class or "nixos";
        guest_kernel = "darwin_xnu";
        qemu_machine = cfg.machine;
        guest_os = cfg.guest_os;
        memory_mib = cfg.memory_mib;
        cpus = cfg.cpus;
        sptm_enabled = cfg.sptm_enabled;
        pvg = cfg.pvg;
        headless = cfg.headless;
        apfs_tooling = cfg.apfs_tooling;
        qemu_argv = qemuArgs;
        artifacts = cfg.artifacts;
        upstream_projects = {
          darwin_machine = "https://github.com/jprx/qemu-sptm";
          vresearch_machine = "https://github.com/alpersamur3/qemu-sptm";
          apfs_tooling = "https://github.com/sgan81/apfs-fuse";
        };
        non_claims = cfg.non_claims;
      };
      bootProofTemplate = assertPublicManifest machineName {
        schema = bootProofSchema;
        machine = machineName;
        guest_os = cfg.guest_os;
        qemu_machine = cfg.machine;
        support = {
          row_id = "onixos-darwin-vm-boot-proof";
          scope = "darwin-tcg-vm-boot-proof";
          admitted = cfg.guest_os == "puredarwin";
          deploy_supported = false;
          activation_supported = false;
          physical_supported = false;
        };
        qemu_argv = qemuArgs;
        non_claims = cfg.non_claims;
      };
      bootProofTemplateJson = builtins.toJSON bootProofTemplate;
      bootProofCheckCommand = "onix check --onixos-darwin-vm-boot-proof <path> --json";
      runnerPackage =
        if support != null && (support ? mkRunner) then
          support.mkRunner {
            name = "run-darwin-vm-${machineName}";
            qemuArgs = qemuArgs;
          }
        else
          null;
    in
    {
      inherit
        manifest
        qemuArgs
        bootProofTemplate
        bootProofTemplateJson
        bootProofCheckCommand
        runnerPackage
        support
        ;
    };

in
{
  inherit
    normalizeDarwinVmConfig
    validateDarwinVmHost
    darwinVmQemuArgs
    buildDarwinVmArtifacts
    ;
}
