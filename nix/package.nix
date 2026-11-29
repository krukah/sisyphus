# The `sisyphus` binary, with what it needs from Nix baked in: the sandbox's
# build context (../sandbox, as a store path), the pi and Rust versions the
# image installs, and an image tag that changes whenever any of those do, so
# a new build rebuilds the image (and starts fresh toolchain volumes) by itself.
{
  lib,
  rustPlatform,
  makeWrapper,
  sqlite,
  git,
  pi-coding-agent,
  rustc,
}:
let
  sandbox = builtins.path {
    path = ../sandbox;
    name = "sisyphus-sandbox";
  };
  versions = {
    pi = pi-coding-agent.version;
    # Each repo's rust-toolchain.toml still wins; this is the default toolchain.
    rust = rustc.version;
  };
  tag = "sisyphus:${lib.substring 0 12 (lib.hashString "sha256" "${sandbox}${lib.toJSON versions}")}";
in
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
  nativeBuildInputs = [ makeWrapper ];
  # rusqlite links nixpkgs' SQLite here (its `bundled` copy is for `cargo build`).
  buildInputs = [ sqlite ];
  # Read by src/config.rs with option_env!.
  env = {
    SISYPHUS_SANDBOX = "${sandbox}";
    SISYPHUS_IMAGE_TAG = tag;
    SISYPHUS_PI_VERSION = versions.pi;
    SISYPHUS_RUST_VERSION = versions.rust;
  };
  # git from Nix. docker is OrbStack's, found on PATH (/usr/local/bin).
  postInstall = ''
    wrapProgram $out/bin/sisyphus --prefix PATH : ${lib.makeBinPath [ git ]}
  '';
  passthru = { inherit sandbox tag versions; };
  meta = {
    description = "TASKS.md -> plan -> implement -> verify -> commit, unattended";
    mainProgram = "sisyphus";
    platforms = lib.platforms.darwin ++ lib.platforms.linux;
  };
}
