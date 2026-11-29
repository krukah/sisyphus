# The repo's one formatter and linter. `nix fmt` rewrites what it can and fails
# on what it can't; `nix flake check` runs the same thing read-only.
#
#   1. deadnix      delete unused bindings and lambda arguments
#   2. statix       rewrite anti-patterns, then fail on any it couldn't fix
#   3. nixfmt       the official (RFC 166) layout
#   4. keep-sorted  sort the lines between keep-sorted markers
#   5. ast-grep     fail on the constructs in ./rules.nix
#   6. shfmt, shellcheck, actionlint for the shell scripts and workflows
#   7. rustfmt for the crate
{
  lib,
  actionlint,
  ast-grep,
  deadnix,
  keep-sorted,
  nixfmt,
  rustfmt,
  ripgrep,
  shellcheck,
  shfmt,
  statix,
  treefmt,
  writeShellApplication,
  writeText,
  writeTextDir,
}:
let
  # ast-grep reads YAML, and JSON is YAML.
  ruleFiles = lib.mapAttrsToList (
    id: rule:
    writeTextDir "rules/${id}.yml" (
      lib.toJSON (
        rule
        // {
          inherit id;
          language = "nix";
          severity = "error";
        }
      )
    )
  ) (import ./rules.nix { inherit lib; });

  sgconfig = writeText "sgconfig.yml" (
    lib.toJSON { ruleDirs = map (dir: "${dir}/rules") ruleFiles; }
  );

  # repeated_keys only fires at three or more `a.x = …; a.y = …;`, so it doesn't
  # pick one spelling; it just moves the line between them.
  statixConfig = writeText "statix.toml" ''
    disabled = [ "repeated_keys" ]
  '';

  statix-fix = writeShellApplication {
    name = "statix-fix";
    runtimeInputs = [ statix ];
    text = ''
      status=0
      for f in "$@"; do
        statix fix --config ${statixConfig} "$f"
        statix check --config ${statixConfig} "$f" || status=1
      done
      exit "$status"
    '';
  };

  nix-bans = writeShellApplication {
    name = "nix-bans";
    runtimeInputs = [
      ast-grep
      ripgrep
    ];
    text = ''
      status=0
      ast-grep scan --config ${sgconfig} "$@" || status=1
      # A priority override is an exception to the module system's merge, so it
      # carries its reason on the same line.
      if rg --line-number --with-filename '\bmk(Force|Override)\b' "$@" \
        | rg --invert-match '#'; then
        echo "nix-bans: lib.mkForce and friends need a trailing '# why' comment" >&2
        status=1
      fi
      exit "$status"
    '';
  };
in
treefmt.withConfig {
  name = "homestead-fmt";
  settings = {
    on-unmatched = "debug";
    excludes = [ "*.lock" ];

    formatter = {
      deadnix = {
        command = lib.getExe deadnix;
        options = [ "--edit" ];
        includes = [ "*.nix" ];
        priority = 1;
      };
      statix = {
        command = lib.getExe statix-fix;
        includes = [ "*.nix" ];
        priority = 2;
      };
      nixfmt = {
        command = lib.getExe nixfmt;
        options = [ "--strict" ];
        includes = [ "*.nix" ];
        priority = 3;
      };
      keep-sorted = {
        command = lib.getExe keep-sorted;
        includes = [
          "*.nix"
          "*.sh"
          "*.yml"
          "*.yaml"
        ];
        priority = 4;
      };
      nix-bans = {
        command = lib.getExe nix-bans;
        includes = [ "*.nix" ];
        priority = 5;
      };

      shfmt = {
        command = lib.getExe shfmt;
        options = [
          "--write"
          "--indent"
          "2"
          "--case-indent"
        ];
        includes = [ "*.sh" ];
        priority = 1;
      };
      shellcheck = {
        command = lib.getExe shellcheck;
        includes = [ "*.sh" ];
        priority = 2;
      };

      rustfmt = {
        command = lib.getExe rustfmt;
        options = [
          "--edition"
          "2024"
        ];
        includes = [ "*.rs" ];
      };

      actionlint = {
        command = lib.getExe actionlint;
        includes = [ ".github/workflows/*.yml" ];
      };
    };
  };
}
