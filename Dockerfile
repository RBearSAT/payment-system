# One Dockerfile for every service; pick which with the SERVICE build argument:
#   docker build --build-arg SERVICE=broker -t paysys-broker .
# (compose.yaml does this for all of them.)

# Base images are pinned by digest, so a rebuild uses exactly the images that were
# tested. To upgrade: pull the new tag, take its digest
# (docker image inspect --format '{{index .RepoDigests 0}}' rust:1.97-bookworm) and
# change it here.

# ---- Build stage: full Rust toolchain ----
FROM rust:1.100-bookworm@sha256:75d26c23c24cc6ea1cdabf0714a6bff8fd7bf3248716043fd7ae86dac7f41b94 AS build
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

# ---- Runtime stage: small image with just the binary ----
FROM debian:bookworm-slim@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e
# The services never run as root. /outbox is the Settlement app's outbox and /state the
# mock correspondent's; a fresh volume mounted on either takes this ownership.
RUN groupadd --system --gid 10001 app \
    && useradd --system --uid 10001 --gid 10001 --no-create-home --shell /usr/sbin/nologin app \
    && mkdir /outbox /state && chown 10001:10001 /outbox /state && chmod 700 /outbox /state
COPY --from=build /usr/local/bin/service /usr/local/bin/service
# Numeric, so Kubernetes' runAsNonRoot can check it without looking the name up.
USER 10001:10001
CMD ["service"]
