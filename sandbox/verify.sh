#!/bin/sh
# The gate every subtask has to pass, run in the sandbox in /work. Exit 0 means
# the repo builds, is lint-clean, passes its tests and (Lean) its proofs check.
# Stops at the first failing step; within a step, --keep-going reports every
# crate's errors, so a fix doesn't just uncover the next crate's.
# Prints SISYPHUS_SORRY=<n> for Lean: recorded for `sisyphus status`, not a gate.
set -eu

step() { echo "== $*"; }

if [ -f Cargo.toml ]; then
  step cargo check
  cargo check --all-targets --keep-going --quiet
  step cargo clippy
  cargo clippy --all-targets --keep-going --quiet -- -D warnings
  step cargo test
  cargo test --quiet
fi

if [ -f lakefile.lean ] || [ -f lakefile.toml ]; then
  # Mathlib from source takes hours; fetch its prebuilt oleans first.
  if grep -q '"name": *"mathlib"' lake-manifest.json 2>/dev/null; then
    step lake exe cache get
    lake exe cache get >/dev/null 2>&1 || echo "(cache get failed; building from source)"
  fi
  step lake build
  # Lake replays warnings for up-to-date modules, so this counts every sorry.
  if out="$(lake build 2>&1)"; then ok=1; else ok=0; fi
  # Print it whole, minus the per-module progress lines and sorry warnings:
  # with many modules those used to push the actual error out of the log.
  sorry="declaration uses [\`']sorry[\`']"
  printf '%s\n' "$out" | grep -vE "$sorry|^(✔|⚠) \[" || true
  echo "SISYPHUS_SORRY=$(printf '%s\n' "$out" | grep -cE "$sorry" || true)"
  [ "$ok" = 1 ] || exit 1
fi

if [ ! -f Cargo.toml ] && [ ! -f lakefile.lean ] && [ ! -f lakefile.toml ]; then
  echo "no Cargo.toml or lakefile at the repo root: nothing to verify" >&2
  exit 1
fi
echo "== ok"
