{
  description = "sisyphus: an around-the-clock coding loop for local models";

  inputs.nixpkgs.url = "https://channels.nixos.org/nixpkgs-unstable/nixexprs.tar.xz";

  outputs =
    { self, nixpkgs }:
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
            (pkgs.callPackage ./lint { })
          ];
        };
      });

      # `nix fmt`: format, then lint (lint/default.nix).
      formatter = forAllSystems (pkgs: pkgs.callPackage ./lint { });

      checks = forAllSystems (pkgs: {
        # The build runs `cargo test`.
        package = self.packages.${pkgs.stdenv.hostPlatform.system}.default;
        # The tree is already exactly what `nix fmt` would make it, lints included.
        fmt = (pkgs.callPackage ./lint { }).check self;
        lockfile = pkgs.callPackage ./lint/lockfile.nix { } ./flake.lock;
      });
    };
}
