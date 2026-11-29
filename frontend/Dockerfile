# The Bank's React frontend: built with Node, served by nginx.
#   docker build -t paysys-frontend frontend/
# (compose.yaml does this.)
#
# Base images are pinned by digest, like the Rust services' (see ../Dockerfile for how
# to upgrade one).

# ---- Build stage ----
FROM node:24-bookworm-slim@sha256:873f586f3794f52281bd039bf02c048a0be08fde619338f9941bad1eb6b34530 AS build
WORKDIR /src
COPY package.json package-lock.json ./
RUN --mount=type=cache,id=paysys-npm,target=/root/.npm npm ci
COPY . .
RUN npm run build && npm test

# ---- Runtime: nginx, never root (user 101), only the built files ----
FROM nginxinc/nginx-unprivileged:1.31-alpine@sha256:b5047b9b76845eac124358373c6852377c52e4b05834a47647e955dd91cb8f1e
COPY nginx/site.conf nginx/security-headers.conf /etc/nginx/snippets/
COPY nginx/default.conf /etc/nginx/conf.d/default.conf
COPY --from=build /src/dist /usr/share/nginx/html
# Numeric, so Kubernetes' runAsNonRoot can check it without looking the name up.
USER 101:101
