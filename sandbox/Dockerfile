# The sandbox sisyphus works in (nix/module.nix).
#
# `sisyphus` builds and tags this itself (sisyphus:<hash of this directory
# and the build args>), so editing it or bumping a pinned toolchain rebuilds it
# on the next run. Every step is a fresh `docker run --rm` with only the
# repo's sisyphus clone mounted at /work: no home directory, keys or credentials.
# The model isn't in here (containers can't reach the GPU); pi reaches Ollama
# on the Mac through host.docker.internal.
FROM node:24-bookworm-slim

# Passed by nix/module.nix (rustVersion, piVersion), so the sandbox matches the host.
ARG RUST_VERSION
ARG PI_VERSION

RUN apt-get update \
 && apt-get install -y --no-install-recommends \
      ca-certificates curl git build-essential pkg-config libssl-dev \
      ripgrep fd-find \
 && ln -s /usr/bin/fdfind /usr/local/bin/fd \
 && rm -rf /var/lib/apt/lists/*

RUN npm install -g "@earendil-works/pi-coding-agent@${PI_VERSION}" && npm cache clean --force

# rustup and elan live in volumes at run time (seeded from here), so toolchains
# a project pins in rust-toolchain.toml / lean-toolchain download once.
ENV RUSTUP_HOME=/opt/rustup \
    CARGO_HOME=/opt/cargo \
    ELAN_HOME=/opt/elan \
    PATH=/opt/cargo/bin:/opt/elan/bin:$PATH
RUN mkdir -p /opt/rustup /opt/cargo /opt/elan /cache/cargo /home/node/.pi/agent /work \
 && chown -R node:node /opt /cache /home/node /work

USER node
RUN curl -sSf https://sh.rustup.rs | sh -s -- -y --no-modify-path --profile minimal \
      --default-toolchain "${RUST_VERSION}" -c clippy,rustfmt
RUN curl -sSf https://raw.githubusercontent.com/leanprover/elan/master/elan-init.sh \
      | sh -s -- -y --no-modify-path --default-toolchain none

COPY --chmod=755 verify.sh /usr/local/bin/sisyphus-verify
COPY --chmod=755 check.sh /usr/local/bin/sisyphus-check
COPY events.js edit.ts /usr/local/lib/sisyphus/

# The crate registry and git checkouts, shared by every run (a volume).
# The VM is aarch64 Linux on Apple silicon, which has fp16, but rustc's
# aarch64-linux default doesn't enable it, so inline asm that needs it (gemm-f16,
# under candle) fails with "instruction requires: fullfp16". macOS enables it.
ENV CARGO_HOME=/cache/cargo \
    CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS="-C target-feature=+fp16" \
    CARGO_TERM_COLOR=never \
    NO_COLOR=1
WORKDIR /work
