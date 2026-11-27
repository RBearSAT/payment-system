#!/bin/sh
# Starts Postgres with TLS. The certificate and key (from `settlement-app certgen`) are
# mounted read-only at /certs. Postgres refuses a key anyone but its owner can read,
# and a mounted file's permissions can't be relied on (Windows bind mounts, Kubernetes
# Secrets), so copy both somewhere Postgres owns first, then hand over to the image's
# usual entrypoint.
set -eu
tls=/var/lib/postgresql/tls
install -d -m 700 -o postgres -g postgres "$tls"
install -m 644 -o postgres -g postgres /certs/db.crt "$tls/server.crt"
install -m 600 -o postgres -g postgres /certs/db.key "$tls/server.key"
install -m 644 -o postgres -g postgres "$(dirname "$0")/pg_hba.conf" "$tls/pg_hba.conf"
exec docker-entrypoint.sh postgres \
  -c ssl=on \
  -c ssl_cert_file="$tls/server.crt" \
  -c ssl_key_file="$tls/server.key" \
  -c ssl_min_protocol_version=TLSv1.2 \
  -c hba_file="$tls/pg_hba.conf"
