#!/bin/sh
# Starts Postgres with TLS. ssl_groups (PostgreSQL 18) offers the hybrid post-quantum key
# exchange X25519MLKEM768 first, then the classical X25519 and P-256. The certificate and key (from `settlement-app certgen`) are
# mounted read-only at /certs. Postgres refuses a key anyone but its owner can read,
# and a mounted file's permissions can't be relied on (Windows bind mounts, Kubernetes
# Secrets), so copy both into a private folder of our own first, then hand over to the
# image's usual entrypoint.
#
# Normally runs as the postgres user (999) with a read-only root filesystem: /tmp and
# /var/run/postgresql must then be writable mounts. As root it works too (the files are
# handed to postgres, and the entrypoint drops to it).
set -eu
tls=$(mktemp -d /tmp/postgres-tls.XXXXXX) # mode 0700
install -m 644 /certs/db.crt "$tls/server.crt"
install -m 600 /certs/db.key "$tls/server.key"
install -m 644 "$(dirname "$0")/pg_hba.conf" "$tls/pg_hba.conf"
if [ "$(id -u)" = 0 ]; then
  chown -R postgres:postgres "$tls"
fi
exec docker-entrypoint.sh postgres \
  -c ssl=on \
  -c ssl_cert_file="$tls/server.crt" \
  -c ssl_key_file="$tls/server.key" \
  -c ssl_min_protocol_version=TLSv1.2 \
  -c ssl_groups=X25519MLKEM768:X25519:prime256v1 \
  -c hba_file="$tls/pg_hba.conf"
