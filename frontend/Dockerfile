# The Bank's React frontend: built with Node, served by nginx.
#   docker build -t paysys-frontend frontend/
# (compose.yaml does this.)
#
# Base images are pinned by digest, like the Rust services' (see ../Dockerfile for how
# to upgrade one).

# ---- Build stage ----
FROM node:26-trixie-slim@sha256:0266f6c9d930c7e62881a56f737231ea23fc02b0e96703da0784a09032f71389 AS build
WORKDIR /src
COPY package.json package-lock.json ./
RUN --mount=type=cache,id=paysys-npm,target=/root/.npm npm ci
COPY . .
RUN npm run build && npm test

# ---- Runtime base: nginx with Alpine's security fixes ----
# Alpine's fixes land before the image is rebuilt with them, so a build applies them
# itself. CI's weekly image scan (.github/workflows/images.yml) scans this stage.
FROM nginxinc/nginx-unprivileged:1.31-alpine@sha256:b5047b9b76845eac124358373c6852377c52e4b05834a47647e955dd91cb8f1e AS base
USER root
RUN apk upgrade --no-cache
USER 101:101

# ---- Runtime: nginx, never root (user 101), only the built files ----
FROM base
COPY nginx/site.conf nginx/security-headers.conf /etc/nginx/snippets/
COPY nginx/default.conf /etc/nginx/conf.d/default.conf
COPY --from=build /src/dist /usr/share/nginx/html
# Numeric, so Kubernetes' runAsNonRoot can check it without looking the name up.
USER 101:101
