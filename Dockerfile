# lineworker: one static binary in an empty image. musl, so there is no libc to ship; the TLS
# roots are compiled in (webpki-roots), so no CA bundle is needed.
# Build from this directory:  docker build -t lineworker .
# A release publishes the image from the binaries it has already built and tested
# (deploy/Dockerfile.release), not from this file.
FROM docker.io/library/rust:1.100.1-bookworm AS build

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

FROM scratch
COPY --from=build /lineworker /lineworker
USER 65534:65534
ENTRYPOINT ["/lineworker"]
