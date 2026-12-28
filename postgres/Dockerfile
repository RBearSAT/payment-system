# Postgres, as Compose, Kubernetes and the regression run it: the official image plus
# Debian's security fixes, applied at build time like the services' and the frontend's
# images (../Dockerfile), so a rebuild is up to date even before upstream republishes
# the image. Built as paysys-postgres:latest by `docker compose build` (and so by
# paysys-deploy); the regression builds it too.
#
# Pinned by digest: the only place Postgres is pinned. Dependabot proposes new digests
# of the same major version weekly (.github/dependabot.yml). A new major can't open the
# cluster's data directory: see the README's "Upgrading Postgres".
#
# 18-trixie: Postgres 18 on Debian 13, the same release as the services' images.
FROM postgres:18-trixie@sha256:5bf055c7e002b432aea71501b03b09c53097f68e4456a87529efb48637fae579

# The image's gosu (a Go program, used only to drop from root at startup) carries Go
# standard-library findings that apt can't fix. Compose and Kubernetes start Postgres as
# its own user (999), so it never runs there; the scans skip it (scripts/scan-images.sh,
# .github/workflows/images.yml).
RUN apt-get update \
    && apt-get upgrade -y --no-install-recommends \
    && rm -rf /var/lib/apt/lists/*
