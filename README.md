# sisyphus

An around-the-clock coding loop for local models: TASKS.md → plan → implement →
verify → commit, unattended, on a Mac with Ollama and OrbStack.

`sisyphus` is a launchd agent (nix-darwin module: `nix/module.nix`) that works
through the `TASKS.md` of every repo in `services.sisyphus.repos`, around the
clock, with [pi](https://pi.dev) and a local Ollama model (`qwen3-coder:30b` by default). Write tasks as `- [ ] …` lines on the
repo's base branch; sisyphus picks up new ones within five minutes.

For each task: check the base verifies → pi plans it into subtasks → for each
subtask, pi implements it, `sisyphus-verify` checks it (`cargo check`, `clippy -D
warnings`, `cargo test`; `lake build`), and it's committed. `sorry`, `axiom`, `#[allow]`,
`#[ignore]` and `todo!()` are allowed as stepping stones.
Each pi run is a fresh process with no session, so nothing rots: all a step
knows is the plan, the commits so far, and the last verifier error.

- **Sandboxed:** every step is a new OrbStack container that sees only the
  sisyphus's own clone of the repo (`~/.local/state/sisyphus/work/`). Your checkout's
  working tree is never touched, and nothing is pushed to GitHub.
- **Results:** finished tasks land on a `sisyphus` branch in your checkout, with
  the task ticked in its TASKS.md. Review with `git log main..sisyphus`, merge what
  you like.
- **Circuit breakers:** 3 failed attempts at a subtask (or plan) and the task
  is rolled back with `git reset --hard`, the wreckage kept on
  `sisyphus-failed/<id>`, an entry added to `~/.local/state/sisyphus/FAILED.md`, and
  sisyphus moves on. Steps time out (45 min implement, 40 min verify). Diffs
  that delete tests, change theorem statements, switch off the Lean kernel or
  touch TASKS.md/toolchain files are rejected before verifying.
  Four failed tasks in a row pause it for an hour, with a notification.
- **Crash-proof:** state is checkpointed in SQLite (`~/.local/state/sisyphus/sisyphus.db`)
  before each step; after a crash or reboot it resumes the subtask it was on.
  If Ollama or OrbStack is down it waits, without burning attempts.

```bash
sisyphus status
```

```bash
sisyphus retry 12
```

```bash
tail -f ~/Library/Logs/sisyphus.log
```

Knobs (attempts, timeouts, container CPU/memory, model) are options in
`nix/module.nix`.

## Using it

```nix
# flake.nix
inputs.sisyphus = {
  url = "github:krukah/sisyphus";
  inputs.nixpkgs.follows = "nixpkgs";
};

# a nix-darwin module
{
  imports = [ inputs.sisyphus.darwinModules.default ];
  services.sisyphus = {
    enable = true;
    user = "me";
    rustVersion = "1.100.1";
    repos = [ { path = "/Users/me/Code/project"; } ];
  };
}
```

Needs Ollama serving `model` on 127.0.0.1:11434 and OrbStack's `docker`.

## Hacking on it

`nix develop` for cargo, clippy and rust-analyzer. `nix fmt` formats and lints
(the same rules as [homestead](https://github.com/krukah/homestead)'s `lint/`);
`nix flake check` builds, runs the tests and checks formatting.

## Layout

```
flake.nix          package, darwinModules.default, checks
nix/package.nix    the binary
nix/module.nix     launchd agent + /etc/sisyphus/config.json
src/               the loop (Rust)
sandbox/           the container image every step runs in, and its verify gate
lint/              nix fmt / nix flake check
```
