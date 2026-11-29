# sisyphus

An around-the-clock coding loop for local models: TASKS.md → plan → implement →
verify → commit, unattended, on a Mac with Ollama and OrbStack.

Sisyphus works through the `TASKS.md` of every repo you list, with
[pi](https://pi.dev) and a local Ollama model (`qwen3-coder:30b` by default).
Write tasks as `- [ ] …` lines and commit them on the repo's base branch;
sisyphus picks up new ones within five minutes.

For each task, sisyphus:
1. Checks that the base verifies. If it doesn't, fixing it becomes the first subtask.
2. Has pi plan the task into subtasks. The planner sees the files the task names.
3. For each subtask, has pi implement it, then runs `sisyphus-verify` (`cargo check`,
   `clippy -D warnings`, `cargo test`; `lake build`). Only a pass is committed.

`sorry`, `axiom`, `#[allow]`, `#[ignore]` and `todo!()` are allowed as stepping
stones. Each pi run is a fresh process with no session: all a step knows is the
plan, the commits so far, and its earlier errors.

- **Sandboxed:** every step runs in a new OrbStack container that sees only
  sisyphus's own clone of the repo (`~/.local/state/sisyphus/work/`), with its git
  dir kept outside the container. Your checkout's working tree is never touched,
  and nothing is pushed to GitHub.
- **Results:** finished tasks land on a `sisyphus` branch in your checkout, with
  the task ticked in its TASKS.md. Review with `git log main..sisyphus`, merge what
  you like.
- **Circuit breakers:**
  - After 3 failed attempts at a subtask (or plan), the task is rolled back with
    `git reset --hard`. The wreckage is kept on `sisyphus-failed/<id>`, an entry
    goes in `~/.local/state/sisyphus/FAILED.md`, and sisyphus moves on.
  - Steps time out.
  - Diffs that delete tests, change theorem statements, switch off the Lean kernel,
    or touch TASKS.md or toolchain files are rejected before verifying.
  - After four failed tasks in a row it pauses for an hour, with a notification.
- **Crash-proof:** state is checkpointed in SQLite before each step. After a crash
  or reboot, it resumes the subtask it was on. If Ollama or OrbStack is down, it
  waits without burning attempts.

## Running it

Needs Nix, OrbStack (`docker`) and Ollama serving the model on 127.0.0.1:11434.

List the repos, then install the launchd agent. It runs `sisyphus run` at login
and restarts it if it dies:

```bash
mkdir -p ~/.config/sisyphus && echo '[{"path": "/Users/me/Code/project"}]' > ~/.config/sisyphus/repos.json
```

```bash
nix run github:krukah/sisyphus -- install
```

`install` adds a GC root for the build it ran from, so the agent keeps working
after a garbage collection. To upgrade, run it again, and
`nix run github:krukah/sisyphus -- uninstall` removes the agent. The first run
builds the sandbox image, which takes a few minutes.

```bash
nix run github:krukah/sisyphus -- status
```

```bash
tail -f ~/Library/Logs/sisyphus.log
```

```bash
nix run github:krukah/sisyphus -- retry 12
```

(Or `nix profile install github:krukah/sisyphus` once, then plain `sisyphus …`.)

### Repos: `~/.config/sisyphus/repos.json`

A JSON array of repos: `path` is required. `base` (the branch to start from and
read TASKS.md on) defaults to `main`, and `name` defaults to the folder name.
Sisyphus re-reads the file every round, so edits apply without a restart.

```json
[
  { "path": "/Users/me/Code/project" },
  { "path": "/Users/me/Code/proofs", "base": "master" }
]
```

### Settings: `~/.config/sisyphus/config.json`

Optional, and every key is optional. These are the defaults:

```json
{
  "model": "ollama/qwen3-coder:30b",
  "contextWindow": 65536,
  "ollama": "127.0.0.1:11434",
  "maxAttempts": 3,
  "maxSubtasks": 8,
  "breakerFailures": 4,
  "breakerPauseMinutes": 60,
  "idleMinutes": 5,
  "timeoutMinutes": { "plan": 5, "implement": 45, "verify": 40 },
  "container": { "cpus": "8", "memory": "12g" },
  "repos": []
}
```

`contextWindow`: every 32k costs about 3 GB of KV cache on the GPU. An unknown
key is an error, so a typo doesn't fail silently. Set `$SISYPHUS_CONFIG_DIR` and
`$SISYPHUS_STATE_DIR` to use directories other than `~/.config/sisyphus` and
`~/.local/state/sisyphus`.

What Nix builds is baked into the binary: the sandbox's Dockerfile and scripts,
the image tag, and the pi and default Rust versions the image installs. A repo's
`rust-toolchain.toml` and `lean-toolchain` still choose its own toolchains.

## Hacking on it

`nix develop` gives you cargo, clippy and rust-analyzer. `nix fmt` formats and
lints ([krukah/lint](https://github.com/krukah/lint)), and `nix flake check`
builds, runs the tests and checks formatting. A plain `cargo build` uses
`./sandbox` and the image tag `sisyphus:dev`.

## Layout

```
flake.nix          package (nix run), checks
nix/package.nix    the binary, with the sandbox and versions baked in
src/               the loop (Rust); launchd.rs is install/uninstall
sandbox/           the container image every step runs in: verify gate,
                   sisyphus-check, and the pi log filter
```
