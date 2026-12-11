# One Dockerfile for every service; pick which with the SERVICE build argument:
#   docker build --build-arg SERVICE=broker -t paysys-broker .
# (compose.yaml does this for all of them.)

# Base images are pinned by digest, so a rebuild uses exactly the images that were
# tested. To upgrade: pull the new tag, take its digest
# (docker image inspect --format '{{index .RepoDigests 0}}' rust:1.100-trixie) and
# change it here. Dependabot proposes new ones weekly. Both stages are on the same Debian
# release (13, trixie), so a binary never needs a newer glibc than the one it runs with.

# ---- Build stage: full Rust toolchain ----
FROM rust:1.100-trixie@sha256:df62ac7989cb1de3fe91497ed50fdb5148534baafcb75bdabef0a5f7b965f7a2 AS build
ARG SERVICE
WORKDIR /src
COPY . .
# The cache mounts keep downloaded crates and compiled dependencies between builds,
# so changing one service doesn't recompile everything. sharing=locked makes parallel
# builds (compose builds all four at once) take turns instead of corrupting the cache.
# target/ lives in the cache, so copy the binary out in the same step.
RUN --mount=type=cache,id=paysys-cargo-registry,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,id=paysys-cargo-target,target=/src/target,sharing=locked \
    cargo build --release --locked -p "${SERVICE}" \
    && cp "target/release/${SERVICE}" /usr/local/bin/service

# ---- Runtime base: Debian, its security fixes, and the user the services run as ----
# Debian's fixes land before the image is rebuilt with them, so a build applies them
# itself: a rebuild is up to date even when the pinned digest isn't. CI's weekly image
# scan (.github/workflows/images.yml) scans this stage.
FROM debian:trixie-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0 AS base
# The services never run as root. /outbox is the Settlement app's outbox and /state the
# mock correspondent's; a fresh volume mounted on either takes this ownership.
RUN apt-get update \
    && apt-get upgrade -y --no-install-recommends \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --system --gid 10001 app \
    && useradd --system --uid 10001 --gid 10001 --no-create-home --shell /usr/sbin/nologin app \
    && mkdir /outbox /state && chown 10001:10001 /outbox /state && chmod 700 /outbox /state

# ---- Runtime stage: the base, with just the binary ----
FROM base
COPY --from=build /usr/local/bin/service /usr/local/bin/service
# Numeric, so Kubernetes' runAsNonRoot can check it without looking the name up.
USER 10001:10001
CMD ["service"]
