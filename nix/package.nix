# The `sisyphus` binary. The launchd agent and its config come from ./module.nix.
{
  lib,
  rustPlatform,
  sqlite,
}:
rustPlatform.buildRustPackage {
  pname = "sisyphus";
  version = "0.1.0";
  src = lib.fileset.toSource {
    root = ../.;
    fileset = lib.fileset.unions [
      ../Cargo.toml
      ../Cargo.lock
      ../src
    ];
  };
  cargoLock.lockFile = ../Cargo.lock;
  # rusqlite links nixpkgs' SQLite here (its `bundled` copy is for `cargo build`).
  buildInputs = [ sqlite ];
  meta = {
    description = "TASKS.md -> plan -> implement -> verify -> commit, unattended";
    mainProgram = "sisyphus";
  };
}
