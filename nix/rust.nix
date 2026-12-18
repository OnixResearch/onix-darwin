# SPDX-License-Identifier: Apache-2.0
# Shared Rust workspace builder for Apache-2.0 host-side components of `onix-darwin`.
#
# Uses `lib.fileset` so unrelated edits outside `Cargo.toml`, `Cargo.lock`, and
# `crates/` never invalidate Rust builds, and `cargoLock.lockFile` for reproducible
# pure-Nix flake builds across `x86_64-linux`, `aarch64-linux`, and `aarch64-darwin`.
{ lib }:

let
  rustWorkspaceSrc = lib.fileset.toSource {
    root = ./..;
    fileset = lib.fileset.unions [
      ../Cargo.toml
      ../Cargo.lock
      ../crates
    ];
  };

  mkOnixRustPackage =
    { pkgs
    , pname
    , crate ? pname
    , version ? "0.1.0"
    , buildType ? "release"
    , nativeBuildInputs ? [ ]
    , buildInputs ? [ ]
    , cargoBuildFlags ? [ ]
    , cargoTestFlags ? [ ]
    , doCheck ? true
    , postInstall ? ""
    , passthru ? { }
    , meta ? { }
    ,
    }:
    pkgs.rustPlatform.buildRustPackage {
      inherit pname version buildType nativeBuildInputs buildInputs doCheck postInstall passthru meta;
      src = rustWorkspaceSrc;
      cargoLock = {
        lockFile = ../Cargo.lock;
      };
      cargoBuildFlags = [ "-p" crate ] ++ cargoBuildFlags;
      cargoTestFlags = [ "-p" crate "-p" "onix-darwin-core" ] ++ cargoTestFlags;
    };
in
{
  inherit rustWorkspaceSrc mkOnixRustPackage;
}
