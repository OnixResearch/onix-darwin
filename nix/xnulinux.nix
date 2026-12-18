# Linux-hosted XNU (`xnulinux`) Nix lowering, validation, and manifest helpers.
#
# Lowers `Machine.xnulinux` on `aarch64-linux` hosts into:
# - fail-closed host & isolation validation (EL1 XNU requires dedicated VM or
#   dedicated physical machine; never shared multi-tenant Linux),
# - deterministic host boot parameters (`kvm-arm.mode=nvhe`, `nokaslr`, `mem=`),
# - deterministic `/etc/xnulinux.conf` and systemd service NixOS module, and
# - a public JSON-safe manifest separating GPL-2.0-only (`fki.ko`, `xnudrmd`)
#   and APSL-2.0 (`xnu.ko`, XNU) runtime domains.
#
# r[impl apple-interop.xnulinux-lowering]
{ lib }:

let
  manifestSchema = "onix-xnulinux-artifact-manifest-v1";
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
  isHexAddr = value: nonEmptyString value && builtins.match "0x[0-9a-fA-F]+" value != null;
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
      (lib.optional (hasSecretMarker value) "${path}: secret-like string is not allowed in xnulinux manifest")
      ++ (lib.optional (hasStorePathMarker value) "${path}: store-path string is not public xnulinux manifest metadata")
    else if builtins.isAttrs value then
      (lib.optional (value ? outPath || ((value.type or null) == "derivation")) "${path}: derivations are not public xnulinux manifest metadata")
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
      throw "onix: xnulinux machine '${machineName}' returned non-public manifest metadata:\n${lib.concatStringsSep "\n" errors}";

  normalizeXnulinuxConfig =
    raw:
    let
      carve = raw.carveout or { };
    in
    {
      mode = raw.mode or "puredarwin";
      isolation_boundary = raw.isolation_boundary or null;
      cpus = raw.cpus or 2;
      memory_mib = raw.memory_mib or 7900;
      vm16k = raw.vm16k or true;
      carveout = {
        base_addr = carve.base_addr or "0x200000000";
        size_mib = carve.size_mib or 8192;
        linux_mem_mib = carve.linux_mem_mib or 8192;
      };
      gpu = raw.gpu or "off";
      apple_byo = raw.apple_byo or null;
      support_bundle = raw.support_bundle or null;
      non_claims = raw.non_claims or [
        "xnulinux runs XNU at EL1 inside Linux; tenant boundary is the outer VM or dedicated host"
        "configuration metadata does not prove kernel-module build, boot, or GPU acceleration"
        "apple_macos mode requires operator-supplied Apple binaries; OnixOS never ships or caches Apple IPSWs or kernelcaches"
        "current xnulinux macOS mode relaxes AMFI/SIP and uses an ephemeral keystore"
      ];
    };

  validateXnulinuxHost =
    { machineName
    , machineDef
    ,
    }:
    let
      system = machineDef.system or "";
      cls = machineDef.class or "nixos";
      cfg = normalizeXnulinuxConfig (machineDef.xnulinux or { });
      add = cond: msg: if cond then [ ] else [ msg ];
      byo = cfg.apple_byo;
      errors =
        add (system == "aarch64-linux") "xnulinux requires system = \"aarch64-linux\", got '${system}'"
        ++ add (builtins.elem cls [ "nixos" "apple_silicon" "onixos" ]) "xnulinux requires host class nixos, apple_silicon, or onixos, got '${cls}'"
        ++ add (builtins.elem cfg.mode [ "puredarwin" "apple_macos" ]) "unsupported xnulinux mode '${toString cfg.mode}'"
        ++ add (builtins.elem cfg.isolation_boundary [ "dedicated_vm" "dedicated_physical" ]) "xnulinux requires isolation_boundary dedicated_vm or dedicated_physical (EL1 host boundary)"
        ++ add (builtins.isInt cfg.cpus && cfg.cpus >= 1 && cfg.cpus <= 16) "xnulinux cpus must be an integer 1..16"
        ++ add (builtins.isInt cfg.memory_mib && cfg.memory_mib >= 1024 && cfg.memory_mib <= 65536) "xnulinux memory_mib must be 1024..65536"
        ++ add (isHexAddr cfg.carveout.base_addr) "xnulinux carveout.base_addr must be 0x-prefixed hex"
        ++ add (builtins.isInt cfg.carveout.size_mib && cfg.carveout.size_mib >= 2048) "xnulinux carveout.size_mib must be >= 2048"
        ++ add (cfg.memory_mib <= cfg.carveout.size_mib) "xnulinux memory_mib (${toString cfg.memory_mib}) exceeds carveout.size_mib (${toString cfg.carveout.size_mib})"
        ++ add (builtins.elem cfg.gpu [ "off" "virtio_venus" "virgl_host" ]) "unsupported xnulinux gpu backend '${toString cfg.gpu}'"
        ++ add (cfg.mode != "apple_macos" || byo != null) "xnulinux mode = 'apple_macos' requires apple_byo"
        ++ add (cfg.mode != "puredarwin" || byo == null) "xnulinux mode = 'puredarwin' must not set apple_byo"
        ++ (
          if byo != null then
            add (nonEmptyString (byo.kit_version or null) && !hasStorePathMarker byo.kit_version && !hasSecretMarker byo.kit_version) "apple_byo.kit_version must be public"
            ++ add (isLowerHex 64 (byo.kc_sha256 or null)) "apple_byo.kc_sha256 must be 64 lowercase hex"
            ++ add (nonEmptyString (byo.disk_ref or null) && !hasStorePathMarker byo.disk_ref && !hasSecretMarker byo.disk_ref) "apple_byo.disk_ref must be an operator-local ref without /nix/store or secrets"
            ++ add (nonEmptyString (byo.trustcache_ref or null) && !hasStorePathMarker byo.trustcache_ref && !hasSecretMarker byo.trustcache_ref) "apple_byo.trustcache_ref must be an operator-local ref without /nix/store or secrets"
          else
            [ ]
        )
        ++ add (builtins.isList cfg.non_claims && cfg.non_claims != [ ]) "xnulinux non_claims must be non-empty";
    in
    if errors == [ ] then
      cfg
    else
      throw "onix: xnulinux validation failed for '${machineName}': ${lib.concatStringsSep "; " errors}";

  xnulinuxKernelParams =
    { config }:
    [
      "kvm-arm.mode=nvhe"
      "nokaslr"
      "mem=${toString config.carveout.linux_mem_mib}M"
      "log_buf_len=4M"
    ];

  xnulinuxHostConfigText =
    { config }:
    let
      image = if config.mode == "apple_macos" then "xnu/kc-apple.bin" else "xnu/kc-free.bin";
      trustcache = if config.mode == "apple_macos" then config.apple_byo.trustcache_ref else "";
      disk = if config.mode == "apple_macos" then config.apple_byo.disk_ref else "/var/lib/xnulinux/pd.img";
      macConf = if config.mode == "apple_macos" then "/var/lib/xnulinux/mac.conf" else "/var/lib/xnulinux/pd.conf";
      gpuMode = if config.gpu == "off" then "off" else "auto";
      vm16kFlag = if config.vm16k then "1" else "0";
    in
    lib.concatStringsSep "\n" [
      "# Managed by OnixOS xnulinux lowering"
      "MODE=${config.mode}"
      "ISOLATION_BOUNDARY=${config.isolation_boundary}"
      "IMAGE=${image}"
      "TRUSTCACHE=${trustcache}"
      "MAC_CONF=${macConf}"
      "DISK=${disk}"
      "GPU=${gpuMode}"
      "GPU_BACKEND=${config.gpu}"
      "CPUS=${toString config.cpus}"
      "RAM_MB=${toString config.memory_mib}"
      "VM16K=${vm16kFlag}"
      "CARVE_BASE=${config.carveout.base_addr}"
      "CARVE_MB=${toString config.carveout.size_mib}"
    ] + "\n";

  xnulinuxNixosModule =
    { machineName
    , machineDef
    , supportBundle ? null
    , apfsFuse ? null
    ,
    }:
    let
      cfg = validateXnulinuxHost { inherit machineName machineDef; };
      hasFki = supportBundle != null && (supportBundle.fkiModule or null) != null;
      hasXnu = supportBundle != null && (supportBundle.xnuModule or null) != null;
      hasDrmd = supportBundle != null && (supportBundle.drmd or null) != null;
      hasTools = supportBundle != null && (supportBundle.tools or null) != null;
      extraMods =
        lib.optionals hasFki [ supportBundle.fkiModule ]
        ++ lib.optionals hasXnu [ supportBundle.xnuModule ];
      extraPkgs =
        lib.optionals hasTools [ supportBundle.tools ]
        ++ lib.optionals hasDrmd [ supportBundle.drmd ]
        ++ lib.optionals (apfsFuse != null) [ apfsFuse ];
      wantsUnits =
        [ "network-online.target" ]
        ++ lib.optionals hasFki [ "xnulinux-fki.service" ]
        ++ lib.optionals (cfg.gpu != "off" && hasDrmd) [ "xnudrmd.service" ];
    in
    {
      boot.kernelParams = xnulinuxKernelParams { config = cfg; };
      environment.etc."xnulinux.conf".text = xnulinuxHostConfigText { config = cfg; };
      systemd.services =
        {
          xnulinux = {
            description = "OnixOS xnulinux hosted XNU runtime (${cfg.mode})";
            after = wantsUnits;
            wants = wantsUnits;
            serviceConfig = {
              Type = "simple";
              EnvironmentFile = "/etc/xnulinux.conf";
              ExecStart =
                if hasTools then
                  "${supportBundle.tools}/share/xnulinux/scripts/xnulinux-boot.sh"
                else
                  "/opt/xnulinux/scripts/xnulinux-boot.sh";
              Restart = "on-failure";
              RestartSec = "5s";
            };
          };
        }
        // lib.optionalAttrs hasFki {
          xnulinux-fki = {
            description = "Load xnulinux FKI GPL-2.0-only kernel module with static DRAM carve-out";
            before = [ "xnulinux.service" ];
            serviceConfig = {
              Type = "oneshot";
              RemainAfterExit = true;
              ExecStart = "/run/current-system/sw/bin/modprobe fki carve_base=${cfg.carveout.base_addr} carve_mb=${toString cfg.carveout.size_mib}";
            };
          };
        }
        // lib.optionalAttrs (cfg.gpu != "off" && hasDrmd) {
          xnudrmd = {
            description = "OnixOS xnulinux Linux DRM/Venus GPU bridge daemon (${cfg.gpu})";
            before = [ "xnulinux.service" ];
            serviceConfig = {
              Type = "simple";
              ExecStart = "${supportBundle.drmd}/bin/xnudrmd";
              Restart = "on-failure";
              RestartSec = "2s";
            };
          };
        };
    }
    // lib.optionalAttrs (extraMods != [ ]) {
      boot.extraModulePackages = extraMods;
    }
    // lib.optionalAttrs (extraPkgs != [ ]) {
      environment.systemPackages = extraPkgs;
    };

  buildXnulinuxArtifacts =
    { machineName
    , machineDef
    , xnulinuxSupport ? { }
    ,
    }:
    let
      cfg = validateXnulinuxHost { inherit machineName machineDef; };
      support =
        if cfg.support_bundle != null then
          if builtins.hasAttr cfg.support_bundle xnulinuxSupport then
            xnulinuxSupport.${cfg.support_bundle}
          else
            throw "onix: xnulinux machine '${machineName}' requested missing xnulinuxSupport bundle '${cfg.support_bundle}'"
        else
          null;
      manifest = assertPublicManifest machineName {
        schema = manifestSchema;
        machine = machineName;
        synthetic_target = "${machineName}-xnu";
        host_system = machineDef.system;
        host_class = machineDef.class or "nixos";
        guest_kernel = "darwin_xnu";
        mode = cfg.mode;
        isolation_boundary = cfg.isolation_boundary;
        cpus = cfg.cpus;
        memory_mib = cfg.memory_mib;
        vm16k = cfg.vm16k;
        carveout = cfg.carveout;
        gpu = cfg.gpu;
        apple_byo = cfg.apple_byo;
        kernel_params = xnulinuxKernelParams { config = cfg; };
        license_boundary = {
          fki_ko = "GPL-2.0-only";
          xnu_ko = "APSL-2.0";
          xnudrmd = "GPL-2.0-only";
          darwin_venus_client = "MIT";
          metal_plugin = "GPL-2.0-or-later";
          onix_contracts_and_lowering = "Apache-2.0";
        };
        preflight_requirements = [
          "host_arch == aarch64-linux"
          "cpu_feature == FEAT_PAuth (PAC)"
          "host_page_size == 4096"
          "host_exception_level == EL1 (kvm-arm.mode=nvhe on bare metal)"
          "isolation_boundary in {dedicated_vm, dedicated_physical}"
          "static DRAM carve-out non-overlapping IORESOURCE_SYSTEM_RAM"
        ];
        non_claims = cfg.non_claims;
      };
    in
    {
      inherit manifest support;
      kernelParams = xnulinuxKernelParams { config = cfg; };
      hostConfigText = xnulinuxHostConfigText { config = cfg; };
      nixosModule = xnulinuxNixosModule { inherit machineName machineDef; supportBundle = support; };
    };

in
{
  inherit
    normalizeXnulinuxConfig
    validateXnulinuxHost
    xnulinuxKernelParams
    xnulinuxHostConfigText
    xnulinuxNixosModule
    buildXnulinuxArtifacts
    ;
}
