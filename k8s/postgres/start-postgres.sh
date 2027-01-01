#!/bin/sh
# Starts Postgres with TLS. ssl_groups (PostgreSQL 18) offers the hybrid post-quantum key
# exchange X25519MLKEM768 first, then the classical X25519 and P-256. The certificate and key (from `settlement-app certgen`) are
# mounted read-only at /certs. Postgres refuses a key anyone but its owner can read,
# and a mounted file's permissions can't be relied on (Windows bind mounts, Kubernetes
# Secrets), so copy both into a private folder of our own first.
#
# Two modes, because the running server must not be given the superuser password:
#   prepare — has POSTGRES_PASSWORD. Initializes an empty data directory, creates or
#             updates the healthcheck role, and stops. Run this to completion before serve.
#   serve   — does not use POSTGRES_PASSWORD. Starts the server and keeps running.
# Local connections require a password (pg_hba.conf). The image's first start, inside
# prepare, connects locally with PGPASSWORD taken from POSTGRES_PASSWORD.
#
# Normally runs as the postgres user (999) with a read-only root filesystem: /tmp and
# /var/run/postgresql must then be writable mounts. As root it works too (prepare's
# entrypoint drops to postgres; serve uses gosu).
set -eu
: "${PGDATA:=/var/lib/postgresql/data}"

mode=${1:-}
if [ "$mode" != prepare ] && [ "$mode" != serve ]; then
  echo "usage: start-postgres.sh prepare|serve" >&2
  exit 1
fi

if [ -z "${HEALTHCHECK_PASSWORD:-}" ]; then
  echo "HEALTHCHECK_PASSWORD is required" >&2
  exit 1
fi
# A newline would not survive the health check's shell quoting.
case "$HEALTHCHECK_PASSWORD" in
  *'
'*)
    echo "HEALTHCHECK_PASSWORD must be one line" >&2
    exit 1
    ;;
esac
if [ "${#HEALTHCHECK_PASSWORD}" -lt 16 ]; then
  echo "HEALTHCHECK_PASSWORD must be at least 16 characters" >&2
  exit 1
fi

if [ "$mode" = prepare ]; then
  if [ -z "${POSTGRES_PASSWORD:-}" ] || [ -z "${POSTGRES_USER:-}" ]; then
    echo "POSTGRES_USER and POSTGRES_PASSWORD are required to prepare the database" >&2
    exit 1
  fi
  if [ "$HEALTHCHECK_PASSWORD" = "$POSTGRES_PASSWORD" ]; then
    echo "HEALTHCHECK_PASSWORD must not be the database superuser password" >&2
    exit 1
  fi
elif [ ! -s "$PGDATA/PG_VERSION" ]; then
  echo "Postgres has no data directory yet; prepare must run first" >&2
  exit 1
fi

tls=$(mktemp -d /tmp/postgres-tls.XXXXXX) # mode 0700
install -m 644 /certs/db.crt "$tls/server.crt"
install -m 600 /certs/db.key "$tls/server.key"
install -m 644 "$(dirname "$0")/pg_hba.conf" "$tls/pg_hba.conf"
if [ "$(id -u)" = 0 ]; then
  chown -R postgres:postgres "$tls"
fi

set -- \
  -c ssl=on \
  -c ssl_cert_file="$tls/server.crt" \
  -c ssl_key_file="$tls/server.key" \
  -c ssl_min_protocol_version=TLSv1.2 \
  -c ssl_groups=X25519MLKEM768:X25519:prime256v1 \
  -c hba_file="$tls/pg_hba.conf"

if [ "$mode" = serve ]; then
  # The superuser password is not used here. Drop it if a caller passed it anyway, so
  # the server process does not keep it. A shell still sees whatever the container
  # spec itself lists; serve is not given the password.
  unset POSTGRES_PASSWORD || true
  if [ "$(id -u)" = 0 ]; then
    exec gosu postgres postgres "$@"
  fi
  exec postgres "$@"
fi

# prepare: the entrypoint replaces itself with postgres, so this pid becomes the server.
docker-entrypoint.sh postgres "$@" &
child=$!
trap 'kill -INT "$child" 2>/dev/null || true; wait "$child" 2>/dev/null || true; exit 1' TERM INT

# The password is hex on the way into SQL, then decoded there, so it is never quoted by
# the shell and never put on a command line. Errors from this are not printed: they can
# repeat the statement.
setup_health() {
  pwhex=$(printf '%s' "$HEALTHCHECK_PASSWORD" | od -An -tx1 | tr -d ' \n')
  case "$pwhex" in
    *[!0-9a-f]* | "") return 1 ;;
  esac
  PGPASSWORD="$POSTGRES_PASSWORD" psql -U "$POSTGRES_USER" -d postgres -v ON_ERROR_STOP=1 -q >/dev/null 2>&1 <<SQL
DO \$\$
DECLARE
  pw text := convert_from(decode('${pwhex}', 'hex'), 'UTF8');
  stmt text;
BEGIN
  IF EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'healthcheck') THEN
    stmt := format(
      'ALTER ROLE healthcheck WITH LOGIN PASSWORD %L NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION NOBYPASSRLS NOINHERIT CONNECTION LIMIT 5',
      pw);
  ELSE
    stmt := format(
      'CREATE ROLE healthcheck WITH LOGIN PASSWORD %L NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION NOBYPASSRLS NOINHERIT CONNECTION LIMIT 5',
      pw);
  END IF;
  EXECUTE stmt;
END
\$\$;
GRANT CONNECT ON DATABASE postgres TO healthcheck;
SQL
}

i=0
while true; do
  if ! kill -0 "$child" 2>/dev/null; then
    echo "Postgres exited before the health check could sign in" >&2
    wait "$child" 2>/dev/null || true
    exit 1
  fi
  # Wait until the entrypoint has become postgres. During a first start it runs a
  # temporary server of its own; the role has to be set on the server that stays.
  comm=$(tr -d '\n' < "/proc/$child/comm" 2>/dev/null || true)
  if [ "$comm" = "postgres" ] && setup_health \
    && PGPASSWORD="$HEALTHCHECK_PASSWORD" psql -U healthcheck -d postgres --no-password -tAc 'SELECT 1' 2>/dev/null | grep -qx 1
  then
    break
  fi
  i=$((i + 1))
  if [ "$i" -gt 180 ]; then
    echo "Postgres did not accept the health check" >&2
    kill -INT "$child" 2>/dev/null || true
    wait "$child" 2>/dev/null || true
    exit 1
  fi
  sleep 1
done

trap - TERM INT
kill -INT "$child" 2>/dev/null || true
wait "$child" 2>/dev/null || true
if [ -f "$PGDATA/postmaster.pid" ]; then
  echo "Postgres did not stop after prepare" >&2
  exit 1
fi
