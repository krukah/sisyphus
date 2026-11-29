# Constructs this repo bans, as ast-grep rules over Nix's syntax tree. Each one
# removes a second way of writing something that already has a preferred form.
# Node kinds come from tree-sitter-nix; see them with
#   ast-grep run -l nix -p '<some nix>' --debug-query=cst
{ lib }:
let
  # Every builtin that lib re-exports under the same name. `lib.foo` is the one
  # spelling; `builtins.foo` is banned wherever it would mean the same thing.
  # The type check drops namesakes that aren't the same thing: `lib.path` is a
  # library of path functions, not `builtins.path`.
  shadowed = lib.filter (name: lib.typeOf lib.${name} == lib.typeOf builtins.${name}) (
    lib.intersectLists (lib.attrNames builtins) (lib.attrNames lib)
  );
  emptyList = {
    kind = "list_expression";
    regex = "^\\[\\s*\\]$";
  };
  emptyAttrs = {
    kind = "attrset_expression";
    regex = "^\\{\\s*\\}$";
  };
in
{
  no-with = {
    message = "No `with`: write `pkgs.foo`, `lib.types.str`, … so every name has one visible source.";
    rule.kind = "with_expression";
  };

  no-rec = {
    message = "No `rec { }`: bind shared values in a `let`, or use `finalAttrs:` in a derivation.";
    rule.kind = "rec_attrset_expression";
  };

  no-search-path = {
    message = "No `<nixpkgs>`-style lookup paths: they read NIX_PATH and break purity. Use a flake input.";
    rule.kind = "spath_expression";
  };

  no-pkgs-lib = {
    message = "Take `lib` as an argument instead of reaching through `pkgs.lib`.";
    rule = {
      kind = "select_expression";
      regex = "^pkgs\\.lib(\\.|$)";
    };
  };

  lib-over-builtins = {
    message = "Use `lib.<name>`: lib re-exports this builtin, and lib is the one namespace.";
    rule = {
      kind = "select_expression";
      regex = "^builtins\\.(${lib.concatStringsSep "|" shadowed})$";
    };
  };

  no-inherit-builtins = {
    message = "No `inherit (builtins)`: use `lib.<name>` at the call site.";
    rule = {
      kind = "inherit_from";
      has = {
        field = "expression";
        regex = "^builtins$";
      };
    };
  };

  no-impure-builtins = {
    message = "Impure or unpinned builtin: use a flake input, or pass the value in explicitly.";
    rule = {
      kind = "select_expression";
      regex = "^builtins\\.(currentSystem|currentTime|getEnv|storePath|fetch[A-Za-z]*)$";
    };
  };

  use-get-exe = {
    message = "Use `lib.getExe pkg` (or `lib.getExe' pkg \"name\"`) instead of \"\${pkg}/bin/name\".";
    rule = {
      kind = "string_fragment";
      regex = "^/bin/";
      follows = {
        kind = "interpolation";
        stopBy = "neighbor";
      };
    };
  };

  use-optionals = {
    message = "Use `lib.optionals cond [ … ]` (lists) or `lib.optionalAttrs` / `lib.mkIf` (attrsets) instead of an `if` with an empty branch.";
    rule = {
      kind = "if_expression";
      any = map (has: { inherit has; }) (
        lib.concatMap
          (field: [
            (emptyList // { inherit field; })
            (emptyAttrs // { inherit field; })
          ])
          [
            "consequence"
            "alternative"
          ]
      );
    };
  };

  no-string-plus = {
    message = "Build strings by interpolation (\"\${a}b\") or `lib.concatStrings`, not `+`.";
    rule = {
      kind = "binary_expression";
      all = [
        {
          has = {
            field = "operator";
            regex = "^\\+$";
          };
        }
        {
          has.any = [
            { kind = "string_expression"; }
            { kind = "indented_string_expression"; }
          ];
        }
      ];
    };
  };
}
