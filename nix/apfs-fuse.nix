# APFS FUSE host tooling (`sgan81/apfs-fuse`) packaging and metadata helpers.
#
# Provides read-only Linux APFS/DMG mounting and inspection (`apfs-fuse`,
# `apfsutil`, `apfs-dump`, `apfs-dump-quick`) with LZVN, LZFSE, and LZBITMAP
# decompression for Darwin/iOS IPSW extraction and forensics on Linux hosts.
#
# Upstream license: GPL-2.0 (external package/tool; never vendored into Apache
# Nickel/Nix library surfaces).
#
# r[impl apple-interop.apfs-fuse-tooling]
{ lib }:

let
  apfsToolingMetadata = {
    schema = "onix-apfs-tooling-v1";
    tool = "apfs-fuse";
    upstream = "https://github.com/sgan81/apfs-fuse";
    upstream_license = "GPL-2.0";
    access_mode = "read-only";
    supported_features = [
      "apfs-containers"
      "multi-volume"
      "snapshots"
      "sealed-volumes"
      "gpt-images"
      "fusion-drives"
      "filevault-software-encryption"
      "udif-dmg"
      "lzvn"
      "lzfse"
      "lzbitmap"
    ];
    non_claims = [
      "read-only FUSE driver; does not write or modify APFS volumes"
      "does not decrypt Apple T2 or Apple Silicon hardware-encrypted internal SSDs"
      "firmlinks are not resolved automatically"
    ];
  };

  mkApfsFuse =
    { pkgs
    , src
    , version ? "0-unstable"
    ,
    }:
    pkgs.stdenv.mkDerivation {
      pname = "apfs-fuse";
      inherit version src;

      nativeBuildInputs = [
        pkgs.cmake
        pkgs.pkg-config
      ];

      buildInputs = [
        pkgs.fuse3
        pkgs.zlib
        pkgs.bzip2
        pkgs.attr
        pkgs.openssl
      ];

      cmakeFlags = [
        "-DUSE_FUSE3=ON"
      ];

      installPhase = ''
        runHook preInstall
        mkdir -p "$out/bin"
        for bin in apfs-fuse apfsutil apfs-dump apfs-dump-quick; do
          if [ -x "$bin" ]; then
            install -m 0755 "$bin" "$out/bin/$bin"
          fi
        done
        runHook postInstall
      '';

      meta = {
        description = "Read-only FUSE driver for Apple File System (APFS) with LZVN/LZFSE/LZBITMAP support";
        homepage = "https://github.com/sgan81/apfs-fuse";
        license = lib.licenses.gpl2Only;
        platforms = lib.platforms.linux;
        mainProgram = "apfs-fuse";
      };
    };

  resolveApfsFuse =
    { pkgs
    , src ? null
    , version ? "0-unstable"
    ,
    }:
    if src != null then
      mkApfsFuse { inherit pkgs src version; }
    else if pkgs ? apfs-fuse then
      pkgs.apfs-fuse
    else
      throw "onix: apfs-fuse requested, but pkgs.apfs-fuse is unavailable and no explicit source was supplied";

in
{
  inherit
    apfsToolingMetadata
    mkApfsFuse
    resolveApfsFuse
    ;
}
