# Kernarium / Andarium (OnixOS Linux 6.18 UML & Android 17 on iOS/macOS) Nix
# payload descriptor and budget-plan helpers.
#
# Lowers `Machine.kernarium` on `class = "darwin"`, `system = "aarch64-darwin"`
# machines into a public payload manifest (`onix-kernarium-payload-v1`),
# Jetsam GPU/RAM budget plan, and sideload/Xcode signing handoff descriptor.
#
# r[impl apple-interop.kernarium-lowering]
{ lib }:

let
  manifestSchema = "onix-kernarium-payload-v1";
  iosDeviceCeilingMiB = 9152;
  macosCeilingMiB = 65536;
  gpuBudgetFloorMiB = 352;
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
      (lib.optional (hasSecretMarker value) "${path}: secret-like string is not allowed in kernarium manifest")
      ++ (lib.optional (hasStorePathMarker value) "${path}: store-path string is not public kernarium manifest metadata")
    else if builtins.isAttrs value then
      (lib.optional (value ? outPath || ((value.type or null) == "derivation")) "${path}: derivations are not public kernarium manifest metadata")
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
      throw "onix: kernarium machine '${machineName}' returned non-public manifest metadata:\n${lib.concatStringsSep "\n" errors}";

  normalizeKernariumConfig =
    raw:
    let
      gfx = raw.graphics or { };
      dist = raw.distribution or { };
    in
    {
      guest_kind = raw.guest_kind or "linux_uml";
      host_platform = raw.host_platform or "ios_device";
      guest_arch = raw.guest_arch or "aarch64";
      guest_page_size_kib = raw.guest_page_size_kib or 4;
      execution_mode = raw.execution_mode or "interpreter";
      memory_mib = raw.memory_mib or 2048;
      cpus = raw.cpus or 4;
      abi_fingerprint = raw.abi_fingerprint or null;
      graphics = {
        vulkan_kosmickrisp = gfx.vulkan_kosmickrisp or true;
        opengl_zink = gfx.opengl_zink or true;
        videotoolbox = gfx.videotoolbox or true;
        metal4_required = gfx.metal4_required or true;
      };
      distribution = {
        method = dist.method or "sideload_altstore";
        increased_memory_limit = dist.increased_memory_limit or true;
        extended_virtual_addressing = dist.extended_virtual_addressing or false;
      };
      support_bundle = raw.support_bundle or null;
      non_claims = raw.non_claims or [
        "kernarium payload metadata does not sign an IPA, satisfy Apple Developer provisioning, or prove iOS Jetsam survival"
        "userspace executes via interpreter unless optional JIT is attached (e.g. StikDebug on iOS)"
        "App Store distribution is prohibited by Apple App Review Guidelines 2.5.2 and 1.1; sideloading or local Xcode signing is required"
      ];
    };

  validateKernariumHost =
    { machineName
    , machineDef
    ,
    }:
    let
      system = machineDef.system or "";
      cls = machineDef.class or "nixos";
      cfg = normalizeKernariumConfig (machineDef.kernarium or { });
      maxMem = if cfg.host_platform == "macos_arm64" then macosCeilingMiB else iosDeviceCeilingMiB;
      add = cond: msg: if cond then [ ] else [ msg ];
      errors =
        add (cls == "darwin") "kernarium requires class = 'darwin', got '${cls}'"
        ++ add (system == "aarch64-darwin") "kernarium requires system = \"aarch64-darwin\", got '${system}'"
        ++ add (builtins.elem cfg.guest_kind [ "linux_uml" "andarium_android" ]) "unsupported kernarium guest_kind '${toString cfg.guest_kind}'"
        ++ add (builtins.elem cfg.host_platform [ "ios_device" "ios_simulator" "macos_arm64" ]) "unsupported kernarium host_platform '${toString cfg.host_platform}'"
        ++ add (builtins.elem cfg.guest_arch [ "aarch64" "armv7l" "x86_64" ]) "unsupported kernarium guest_arch '${toString cfg.guest_arch}'"
        ++ add (cfg.guest_page_size_kib == 4) "kernarium guest_page_size_kib must be 4"
        ++ add (builtins.isInt cfg.cpus && cfg.cpus >= 1 && cfg.cpus <= 8) "kernarium cpus must be 1..8"
        ++ add (builtins.isInt cfg.memory_mib && cfg.memory_mib >= 512 && cfg.memory_mib <= maxMem) "kernarium memory_mib must be 512..${toString maxMem}"
        ++ add (builtins.isInt cfg.memory_mib && (cfg.memory_mib - (cfg.memory_mib / 64) * 64) == 0) "kernarium memory_mib must be a multiple of 64 MiB"
        ++ add (cfg.guest_kind != "andarium_android" || cfg.guest_arch == "aarch64") "andarium_android requires guest_arch = 'aarch64'"
        ++ add (cfg.distribution.method != "app_store") "kernarium distribution.method = 'app_store' is rejected (Apple Guidelines 2.5.2 and 1.1)"
        ++ add (cfg.host_platform != "macos_arm64" || builtins.elem cfg.distribution.method [ "macos_native" "xcode_local" ]) "macos_arm64 requires distribution.method macos_native or xcode_local"
        ++ add (cfg.host_platform != "ios_device" || cfg.distribution.method != "macos_native") "ios_device cannot use distribution.method = 'macos_native'"
        ++ add (cfg.abi_fingerprint == null || isLowerHex 16 cfg.abi_fingerprint) "kernarium abi_fingerprint must be 16 lowercase hex characters"
        ++ add (builtins.isList cfg.non_claims && cfg.non_claims != [ ]) "kernarium non_claims must be non-empty";
    in
    if errors == [ ] then
      cfg
    else
      throw "onix: kernarium validation failed for '${machineName}': ${lib.concatStringsSep "; " errors}";

  kernariumBudgetPlan =
    { config }:
    let
      ceiling = if config.host_platform == "macos_arm64" then macosCeilingMiB else iosDeviceCeilingMiB;
      entitlements =
        lib.optionals (config.host_platform != "macos_arm64" && config.distribution.increased_memory_limit) [
          "com.apple.developer.kernel.increased-memory-limit"
        ]
        ++ lib.optionals (config.host_platform != "macos_arm64" && config.distribution.extended_virtual_addressing) [
          "com.apple.developer.kernel.extended-virtual-addressing"
        ];
    in
    {
      guest_memory_mib = config.memory_mib;
      host_ceiling_mib = ceiling;
      gpu_budget_floor_mib = gpuBudgetFloorMiB;
      host_page_size_kib = 16;
      guest_page_size_kib = 4;
      single_guest_per_process = true;
      entitlements = entitlements;
    };

  andariumLayoutPlan =
    { config }:
    if config.guest_kind != "andarium_android" then
      null
    else
      {
        layout_schema_version = 2;
        sector_size = 512;
        alignment_bytes = 4096;
        product_family = "lineage-24";
        android_major = 17;
        required_files = [
          "release-manifest.json"
          "boot/kernel-command-line.txt"
          "guest/partition-layout.json"
          "guest/system.img"
        ];
        required_system_partitions = [
          "init_boot"
          "recovery"
          "system"
        ];
        required_data_partitions = [
          "misc"
          "metadata"
          "userdata"
        ];
        staging_modes = [
          "accepted"
          "unsigned-proof"
        ];
        unsigned_proof_release_refusal = true;
      };

  buildKernariumPayload =
    { machineName
    , machineDef
    , kernariumSupport ? { }
    ,
    }:
    let
      cfg = validateKernariumHost { inherit machineName machineDef; };
      support =
        if cfg.support_bundle != null then
          if builtins.hasAttr cfg.support_bundle kernariumSupport then
            kernariumSupport.${cfg.support_bundle}
          else
            throw "onix: kernarium machine '${machineName}' requested missing kernariumSupport bundle '${cfg.support_bundle}'"
        else
          null;
      budgetPlan = kernariumBudgetPlan { config = cfg; };
      layoutPlan = andariumLayoutPlan { config = cfg; };
      handoffPlan = {
        app_target = if cfg.guest_kind == "andarium_android" then "Andarium" else "Kernarium";
        minimum_host_os = if cfg.host_platform == "macos_arm64" then "macOS 27.0" else "iOS 26.0";
        distribution_method = cfg.distribution.method;
        kernel_line = if cfg.guest_kind == "andarium_android" then "linux-6.18-android-4k" else "linux-6.18-mainline-4k";
        rootfs_profile = if cfg.guest_kind == "andarium_android" then "lineage-24-android-17" else "onixos-linux-${cfg.guest_arch}-4k";
        andarium_layout_plan = layoutPlan;
        jit_attach_note =
          if cfg.execution_mode == "jit_optional" && cfg.host_platform == "ios_device" then
            "Attach StikDebug universal script for optional JIT; falls back to interpreter otherwise"
          else
            "No external debugger required";
      };
      manifest = assertPublicManifest machineName {
        schema = manifestSchema;
        machine = machineName;
        synthetic_target = "${machineName}-kernarium";
        host_system = machineDef.system;
        host_class = machineDef.class or "darwin";
        guest_kind = cfg.guest_kind;
        host_platform = cfg.host_platform;
        guest_arch = cfg.guest_arch;
        guest_page_size_kib = cfg.guest_page_size_kib;
        execution_mode = cfg.execution_mode;
        memory_mib = cfg.memory_mib;
        cpus = cfg.cpus;
        abi_fingerprint = cfg.abi_fingerprint;
        graphics = cfg.graphics;
        distribution = cfg.distribution;
        budget_plan = budgetPlan;
        handoff_plan = handoffPlan;
        upstream = {
          project = "https://github.com/imxieyi/Kernarium";
          runtime_license = "GPL-2.0-or-later";
          android_overlay_license = "Apache-2.0";
        };
        non_claims = cfg.non_claims;
      };
    in
    {
      inherit manifest budgetPlan handoffPlan layoutPlan support;
    };

in
{
  inherit
    normalizeKernariumConfig
    validateKernariumHost
    kernariumBudgetPlan
    andariumLayoutPlan
    buildKernariumPayload
    ;
}
