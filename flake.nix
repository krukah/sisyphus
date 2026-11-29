{
  description = "sisyphus: an around-the-clock coding loop for local models";

  inputs = {
    nixpkgs.url = "https://channels.nixos.org/nixpkgs-unstable/nixexprs.tar.xz";
    lint = {
      url = "github:krukah/lint";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    {
      self,
      nixpkgs,
      lint,
    }:
    let
      inherit (nixpkgs) lib;
      # The agent runs on macOS; Linux builds the binary and runs the checks in CI.
      systems = [
        "aarch64-darwin"
        "x86_64-linux"
        "aarch64-linux"
      ];
      # Deprecated package aliases don't evaluate, so every package has one name.
      forAllSystems =
        f:
        lib.genAttrs systems (
          system:
          f (
            import nixpkgs {
              inherit system;
              config.allowAliases = false;
            }
          )
        );
    in
    {
      packages = forAllSystems (pkgs: {
        default = pkgs.callPackage ./nix/package.nix { };
      });

      # `imports = [ sisyphus.darwinModules.default ];`, then `services.sisyphus`.
      darwinModules.default = import ./nix/module.nix { inherit self; };

      devShells = forAllSystems (pkgs: {
        default = pkgs.mkShell {
          inputsFrom = [ self.packages.${pkgs.stdenv.hostPlatform.system}.default ];
          packages = [
            pkgs.clippy
            pkgs.nixd
            pkgs.rust-analyzer
            (lint.lib.treefmt { inherit pkgs; })
          ];
        };
      });

      # `nix fmt`: format, then lint (github:krukah/lint).
      formatter = forAllSystems (pkgs: lint.lib.treefmt { inherit pkgs; });

      checks = forAllSystems (pkgs: {
        # The build runs `cargo test`.
        package = self.packages.${pkgs.stdenv.hostPlatform.system}.default;
        # The tree is already exactly what `nix fmt` would make it, lints included.
        fmt = (lint.lib.treefmt { inherit pkgs; }).check self;
        lockfile = lint.lib.lockfile {
          inherit pkgs;
          lockfile = ./flake.lock;
        };
      });
    };
}
