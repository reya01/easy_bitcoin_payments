# syntax=docker/dockerfile:1
#
# barkd sidecar for Easy Bitcoin Payments, pinned to Second's PREBUILT
# barkd 0.9.1 release binary (GitLab release assets). 0.9.1 is checked by CI
# against our contract and provenance-verified against Second's Docker Hub
# image (`barkd-provenance.yml`). Compiling Bark from source inside a small VPS
# build is slow and memory-hungry; the release binary avoids that.
#
# The downloaded binary is checksum-pinned below (from Second's official
# bark-0.9.1 SHA256SUMS on GitLab, cross-checked against secondark/bark:0.9.1
# by barkd-provenance.yml). Before trusting this
# image with mainnet funds: re-verify these hashes against the SHA256SUMS
# published on the GitLab release page
# (https://gitlab.com/ark-bitcoin/bark/-/releases) — the pins only guarantee
# the asset we downloaded once, not GitLab's own integrity.

FROM debian:bookworm-slim@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e
ARG TARGETARCH
# GitLab release-asset arch names differ from Docker's TARGETARCH values.
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates curl \
 && rm -rf /var/lib/apt/lists/* \
 && case "$TARGETARCH" in \
      amd64) BARK_ARCH=x86_64; BARK_SHA=e3430865c1407214e9ec502631a5afbf0822a93b4df1b63ebb1c79026f767726 ;; \
      arm64) BARK_ARCH=arm64; BARK_SHA=48ce525f0105a3577d907bbccab3812fa5dbba721eb254fbcc82be0f1b1c9241 ;; \
      *) echo "unsupported arch: $TARGETARCH" && exit 1 ;; \
    esac \
 && curl -fsSL "https://gitlab.com/api/v4/projects/ark-bitcoin%2Fbark/packages/generic/release-assets/bark-0.9.1/barkd-0.9.1-linux-${BARK_ARCH}" \
      -o /usr/local/bin/barkd \
 && echo "${BARK_SHA}  /usr/local/bin/barkd" | sha256sum -c - \
 && chmod +x /usr/local/bin/barkd \
 && useradd --system --uid 10002 --create-home --home-dir /home/barkd barkd \
 && mkdir -p /data \
 && chown barkd:barkd /data
USER barkd
VOLUME ["/data"]
EXPOSE 3000
ENTRYPOINT ["barkd"]
