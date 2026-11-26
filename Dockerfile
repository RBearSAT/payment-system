# One Dockerfile for every service; pick which with the SERVICE build argument:
#   docker build --build-arg SERVICE=broker -t paysys-broker .
# (compose.yaml does this for all of them.)

# ---- Build stage: full Rust toolchain ----
FROM rust:1.97-bookworm AS build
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
FROM debian:bookworm-slim
# /outbox is the Settlement app's outbox; a fresh volume mounted there takes this ownership.
RUN useradd --system --uid 10001 app \
    && mkdir /outbox && chown app /outbox && chmod 700 /outbox
COPY --from=build /usr/local/bin/service /usr/local/bin/service
USER app
CMD ["service"]
