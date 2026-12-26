# syntax=docker/dockerfile:1

# ---- build stage -----------------------------------------------------------
# Base images are pinned by digest (exact image), not only by tag: a tag can be
# moved upstream, a digest cannot. Dependabot proposes digest updates as PRs.
FROM rust:1-bookworm@sha256:75d26c23c24cc6ea1cdabf0714a6bff8fd7bf3248716043fd7ae86dac7f41b94 AS builder

WORKDIR /src

# The same settings as scripts/repro-build.sh, so the binary in this image has
# the same bytes as the one anyone can rebuild from the source
# (docs/dev/REPRODUCIBLE_BUILDS.md, stage 2): no incremental builds, and the
# build folders rewritten to fixed names inside the binary. The paths are the
# official Rust image's CARGO_HOME and RUSTUP_HOME.
ENV CARGO_INCREMENTAL=0 \
    RUSTFLAGS="--remap-path-prefix=/src=/build --remap-path-prefix=/usr/local/cargo=/cargo --remap-path-prefix=/usr/local/rustup=/rustup"

# Build dependencies first so source edits do not invalidate the dep cache.
# The toolchain pin and lockfile are copied so image builds stay reproducible
# and match CI and scripts/repro-build.sh.
COPY rust-toolchain.toml Cargo.toml Cargo.lock ./
RUN mkdir -p src && \
    printf 'fn main() {}\n' > src/main.rs && \
    printf '' > src/lib.rs && \
    cargo build --release --locked && \
    rm -f target/release/ebp && \
    rm -rf src
# rm -f above: the stub binary is deleted after warming the dep cache, so if
# the real build below were ever skipped, NO binary exists and the smoke test
# (and the COPY --from) fails the build loudly instead of shipping a stub.

COPY src ./src
COPY migrations ./migrations
COPY assets ./assets

# FORCE the real build: cargo skips relinking when source mtimes are older
# than the cached stub binary — git clone/pull gives sources old mtimes and
# Docker COPY preserves them, so the stub survived every VPS rebuild for 22h
# (proven locally 2026-11-03; docs/KNOWN_ISSUES.md). Refreshing mtimes forces
# the crate recompile; dependency artifacts stay cached.
RUN find src -type f -exec touch {} + && cargo build --release --locked

# Smoke test: the dependency-cache step above builds a STUB binary (empty
# main) into target/release/ebp. If the real build ever silently doesn't
# replace it, the stub ships and the container exits 0 instantly with no
# logs — an undebuggable 22-hour restart loop (see docs/KNOWN_ISSUES.md).
# The real binary prints a USAGE block; the stub prints nothing.
RUN timeout 10 ./target/release/ebp --help 2>&1 | grep -qi usage

# ---- runtime stage ---------------------------------------------------------
FROM debian:bookworm-slim@sha256:8fc23199a66929a35c183c2592c022cd5a99f07fd512fc0e1b9cee4b7329fe2c AS runtime

RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates curl \
 && rm -rf /var/lib/apt/lists/* \
 && useradd --system --uid 10001 --create-home --home-dir /home/ebp ebp \
 && mkdir -p /data \
 && chown ebp:ebp /data

COPY --from=builder /src/target/release/ebp /usr/local/bin/ebp

USER ebp
WORKDIR /home/ebp

ENV EBP_BIND_ADDR=0.0.0.0:8080 \
    EBP_DATABASE_PATH=/data/ebp.sqlite3 \
    EBP_LOG_LEVEL=info,tower_http=info

VOLUME ["/data"]
EXPOSE 8080

HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
  CMD curl -fsS http://127.0.0.1:8080/api/v1/health || exit 1

ENTRYPOINT ["ebp"]
CMD ["serve"]

# ---- managed stage (single-container install: EBP + barkd) ------------------
# This is the DEFAULT (last) stage, so a plain `docker build .` and one-click
# hosts get the single-container install. (`--target runtime` builds EBP
# alone, for an externally run barkd.) EBP runs
# barkd itself (EBP_MANAGED_BARKD=true), so no token copying, .env editing or
# terminal commands are needed during setup. barkd is the SAME checksum-pinned
# release binary as docker/barkd.Dockerfile — keep the two pins identical.
FROM debian:bookworm-slim@sha256:8fc23199a66929a35c183c2592c022cd5a99f07fd512fc0e1b9cee4b7329fe2c AS managed
ARG TARGETARCH
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates curl \
 && rm -rf /var/lib/apt/lists/* \
 && case "$TARGETARCH" in \
      amd64) BARK_ARCH=x86_64; BARK_SHA=f9a7d2eebae3cfdd83c8b2d8bfafea7825c794ec322ca9406a91cf64af676102 ;; \
      arm64) BARK_ARCH=arm64; BARK_SHA=2083303bccaf842b0e30695ae8a2bdada179d87d3178533a6d48117078bce766 ;; \
      *) echo "unsupported arch: $TARGETARCH" && exit 1 ;; \
    esac \
 && curl -fsSL "https://gitlab.com/api/v4/projects/ark-bitcoin%2Fbark/packages/generic/release-assets/bark-0.9.3/barkd-0.9.3-linux-${BARK_ARCH}" \
      -o /usr/local/bin/barkd \
 && echo "${BARK_SHA}  /usr/local/bin/barkd" | sha256sum -c - \
 && chmod +x /usr/local/bin/barkd \
 && useradd --system --uid 10001 --create-home --home-dir /home/ebp ebp \
 && mkdir -p /data \
 && chown ebp:ebp /data
COPY --from=builder /src/target/release/ebp /usr/local/bin/ebp
USER ebp
WORKDIR /home/ebp
ENV EBP_BIND_ADDR=0.0.0.0:8080 \
    EBP_DATABASE_PATH=/data/ebp.sqlite3 \
    EBP_MANAGED_BARKD=true \
    EBP_LOG_LEVEL=info,tower_http=info
VOLUME ["/data"]
EXPOSE 8080
HEALTHCHECK --interval=30s --timeout=5s --start-period=20s --retries=3 \
  CMD curl -fsS http://127.0.0.1:8080/api/v1/health || exit 1
ENTRYPOINT ["ebp"]
CMD ["serve"]
