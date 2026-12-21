{
  description = "onix-darwin: Unified Linux/NixOS <-> Apple/Darwin/iOS interoperability flake";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
  };

  outputs = { self, nixpkgs }:
    let
      systems = [ "x86_64-linux" "aarch64-linux" "aarch64-darwin" ];
      forAllSystems = f: nixpkgs.lib.genAttrs systems (system: f system);
      onixDarwinLib = import ./nix/lib.nix { inherit (nixpkgs) lib; };
      optionalModule = path: if builtins.pathExists path then import path else ({ ... }: { });
    in
    {
      lib = onixDarwinLib;

      packages = forAllSystems (system:
        let
          pkgs = nixpkgs.legacyPackages.${system};
        in
        import ./nix/packages/default.nix {
          inherit pkgs system onixDarwinLib;
        }
      );

      apps = forAllSystems (system:
        let
          pkgs = nixpkgs.legacyPackages.${system};
          sysPkgs = self.packages.${system};
        in
        {
          default = {
            type = "app";
            program = pkgs.lib.getExe sysPkgs.default;
            meta = sysPkgs.default.meta;
          };
          onix-darwin-ctl = {
            type = "app";
            program = pkgs.lib.getExe sysPkgs.onix-darwin-ctl;
            meta = sysPkgs.onix-darwin-ctl.meta;
          };
        }
        // pkgs.lib.optionalAttrs (system == "x86_64-linux") {
          onix-iosd = {
            type = "app";
            program = pkgs.lib.getExe sysPkgs.onix-iosd;
            meta = sysPkgs.onix-iosd.meta;
          };
        }
        // pkgs.lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux (
          {
            onix-ios-scene-mux = {
              type = "app";
              program = pkgs.lib.getExe sysPkgs.onix-ios-scene-mux;
              meta = sysPkgs.onix-ios-scene-mux.meta;
            };
          }
          // pkgs.lib.optionalAttrs (sysPkgs ? onix-ios) {
            onix-ios = {
              type = "app";
              program = pkgs.lib.getExe sysPkgs.onix-ios;
              meta = sysPkgs.onix-ios.meta;
            };
          }
          // pkgs.lib.optionalAttrs (sysPkgs ? onix-ios-catalog) {
            onix-ios-catalog = {
              type = "app";
              program = pkgs.lib.getExe sysPkgs.onix-ios-catalog;
              meta = sysPkgs.onix-ios-catalog.meta;
            };
          }
          // pkgs.lib.optionalAttrs (sysPkgs ? onix-ios-display-ctl) {
            onix-ios-display-ctl = {
              type = "app";
              program = pkgs.lib.getExe sysPkgs.onix-ios-display-ctl;
              meta = sysPkgs.onix-ios-display-ctl.meta;
            };
          }
          // pkgs.lib.optionalAttrs (sysPkgs ? onix-ios-snapshot) {
            onix-ios-snapshot = {
              type = "app";
              program = pkgs.lib.getExe sysPkgs.onix-ios-snapshot;
              meta = sysPkgs.onix-ios-snapshot.meta;
            };
          }
          // pkgs.lib.optionalAttrs (sysPkgs ? onix-ios-hw-bridge) {
            onix-ios-hw-bridge = {
              type = "app";
              program = pkgs.lib.getExe sysPkgs.onix-ios-hw-bridge;
              meta = sysPkgs.onix-ios-hw-bridge.meta;
            };
          }
          // pkgs.lib.optionalAttrs (sysPkgs ? onix-ios-direct-exec) {
            onix-ios-direct-exec = {
              type = "app";
              program = pkgs.lib.getExe sysPkgs.onix-ios-direct-exec;
              meta = sysPkgs.onix-ios-direct-exec.meta;
            };
          }
          // pkgs.lib.optionalAttrs (sysPkgs ? onix-ios-mcp) {
            onix-ios-mcp = {
              type = "app";
              program = pkgs.lib.getExe sysPkgs.onix-ios-mcp;
              meta = sysPkgs.onix-ios-mcp.meta;
            };
          }
        )
      );

      checks = forAllSystems (system:
        let
          pkgs = nixpkgs.legacyPackages.${system};
        in
        import ./nix/checks/default.nix {
          inherit pkgs self system;
          packages = self.packages.${system};
        }
      );

      nixosModules = {
        x86sim = optionalModule ./nix/modules/x86sim.nix;
        vphone = optionalModule ./nix/modules/vphone.nix;
        apple-vault = optionalModule ./nix/modules/apple-vault.nix;
        apple-silicon-compute = optionalModule ./nix/modules/apple-silicon-compute.nix;
        onix-ios = optionalModule ./nix/modules/onix-ios.nix;
      };

      homeManagerModules = {
        onix-ios = optionalModule ./nix/modules/home-onix-ios.nix;
      };

      devShells = forAllSystems (system:
        let
          pkgs = nixpkgs.legacyPackages.${system};
        in
        {
          default = pkgs.mkShell {
            packages = [
              pkgs.python3
              pkgs.jq
              pkgs.nickel
              pkgs.rustc
              pkgs.cargo
              pkgs.clippy
              pkgs.rustfmt
              pkgs.pkg-config
            ] ++ pkgs.lib.optionals pkgs.stdenv.hostPlatform.isLinux [
              pkgs.wayland
              pkgs.libxkbcommon
              pkgs.SDL2
            ];
          };
        }
      );
    };
}
