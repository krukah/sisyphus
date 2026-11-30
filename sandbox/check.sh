#!/bin/sh
# Fast feedback on one file while working: `sisyphus-check <file>`.
#   Lean: elaborate just that file (errors and unsolved goals, in seconds).
#   Rust: clippy -D warnings and the tests of the crate the file is in.
# `sisyphus-verify` is still the gate; this is for the inner loop.
set -eu
[ $# -ge 1 ] || {
  echo "usage: sisyphus-check <file.lean | file or dir in a crate>" >&2
  exit 2
}
f=$1
case "$f" in
  *.lean) exec lake env lean "$f" ;;
esac
d=$f
[ -d "$d" ] || d=$(dirname "$d")
while [ "$d" != "." ] && [ "$d" != "/" ] && [ ! -f "$d/Cargo.toml" ]; do d=$(dirname "$d"); done
pkg=""
[ -f "$d/Cargo.toml" ] && pkg=$(sed -n '/^\[package\]/,/^\[/s/^name *= *"\(.*\)".*/\1/p' "$d/Cargo.toml" | head -n 1)
if [ -n "$pkg" ]; then
  cargo clippy -p "$pkg" --all-targets --quiet -- -D warnings
  cargo test -p "$pkg" --quiet
else
  cargo clippy --all-targets --keep-going --quiet -- -D warnings
  cargo test --quiet
fi
