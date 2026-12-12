# An example image for the repair Job of ONE repository (see docs/design.md, "An isolated
# runner"): that repository's CI toolchain (here Rust), git, the claude CLI and the lineworker
# binary that runs the stages (`lineworker repair-job <stage>`). Build one per repository, from
# its own CI image, and pin it by digest in [repository.repair.runner] image.
#
# No secret is baked in: the stages read the model's credential and the read token from files
# the Job mounts at run time. The Job runs it as 65532 with a read-only root file system; the
# working copy, the homes and the caches are emptyDirs.
#
# The base images and the claude CLI are pinned by version only, so that this example builds as
# written; musl-tools comes from the Debian mirror unpinned. For production, pin the base images
# by digest and the CLI by a lock file (see README.md, "Pin every input for production").
#
# Build from the repository's root:
#   docker build -f deploy/repair-job/Dockerfile -t shop-repair:1 .

# lineworker, built from this checkout as ./Dockerfile does. A deployment may copy the binary
# from the release image of the same version as its controller instead.
FROM docker.io/library/rust:1.100.1-bookworm AS lineworker
RUN apt-get update -qq \
    && apt-get install -y --no-install-recommends musl-tools \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src src
RUN target="$(uname -m)-unknown-linux-musl" \
    && rustup target add "$target" \
    && cargo build --release --locked --target "$target" \
    && cp "target/$target/release/lineworker" /lineworker

# The claude CLI, at the version lineworker's flags were checked against.
FROM docker.io/library/node:22.22-bookworm-slim AS claude
ARG CLAUDE_CODE_VERSION=2.1.322
RUN npm install --global --prefix /opt/claude --no-audit --no-fund \
        "@anthropic-ai/claude-code@${CLAUDE_CODE_VERSION}" \
    && npm cache clean --force

# The repository's toolchain: the image its CI uses (here Rust, with git).
FROM docker.io/library/rust:1.100.1-bookworm
COPY --from=claude /usr/local/bin/node /usr/local/bin/node
COPY --from=claude /opt/claude /opt/claude
COPY --from=lineworker /lineworker /usr/local/bin/lineworker
ENV PATH=/opt/claude/bin:$PATH \
    HOME=/scratch
LABEL org.opencontainers.image.title="lineworker repair job (example: Rust)" \
      org.opencontainers.image.licenses="MIT OR Apache-2.0"
USER 65532:65532
