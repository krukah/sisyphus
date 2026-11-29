# One copy of every dependency in flake.lock: an input that takes its own
# nixpkgs must `follows` ours, and no repo may be locked twice.
{ lib, runCommandLocal }:
lockfile:
let
  inherit (lib.importJSON lockfile) nodes;
  deps = removeAttrs nodes [ "root" ];

  # A followed input is a path (a list); an input with its own copy is a node name.
  ownNixpkgs = lib.attrNames (
    lib.filterAttrs (_: node: lib.isString (node.inputs.nixpkgs or [ ])) deps
  );

  duplicates = lib.filter (names: lib.length names > 1) (
    lib.attrValues (
      lib.mapAttrs (_: lib.map (dep: dep.name)) (
        lib.groupBy (dep: lib.toJSON dep.value.original) (lib.attrsToList deps)
      )
    )
  );
in
assert lib.assertMsg (ownNixpkgs == [ ])
  "flake.lock: give these inputs `inputs.nixpkgs.follows = \"nixpkgs\"`: ${lib.concatStringsSep ", " ownNixpkgs}";
assert lib.assertMsg (
  duplicates == [ ]
) "flake.lock: these nodes lock the same repo; make one follow the other: ${lib.toJSON duplicates}";
runCommandLocal "lockfile-check" { } "touch $out"
