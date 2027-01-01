#!/usr/bin/env bash
# Move the cluster's Postgres to the major version postgres/Dockerfile now names, by
# dump and restore. A new major can't open the old one's data directory, so k8s/db.yaml
# gives each major its own PGDATA subfolder in the same volume: the old data stays
# untouched beside the new, as the fallback.
#
# Run it on the cluster's computer, in a checkout of the commit that changes the
# Dockerfile and db.yaml's PGDATA. It builds paysys-postgres itself (the services'
# images are unchanged by such a commit) and loads it into the cluster at step 4:
#
#   scripts/pg-major-upgrade.sh [overlay]     # default: k8s-lan
#   scripts/pg-major-upgrade.sh --check [overlay]
#
# --check changes nothing: it finds the credentials, counts, tries the new version's
# pg_dumpall (roles only, to /dev/null), and dry-runs step 4 on the server. Run it first.
#
# 1. Stops every app (scaled to 0), so nothing writes during the move.
# 2. Counts the rows of every table in every database, and the roles.
# 3. Dumps everything with the NEW version's pg_dumpall (the one Postgres recommends),
#    over TLS, into /data/paysys-backups (owner-only).
# 4. Applies only the database (its StatefulSet and config): Postgres restarts on the
#    new version, into an empty PGDATA, and creates the admin user and database.
# 5. Restores the dump, analyzes, and counts again. Any difference stops here, with the
#    apps still down and the way back printed.
# 6. Applies the whole overlay: the apps start again (replicas 1).
#
# Way back (old data untouched): check out the previous commit and `kubectl apply -k`.
set -euo pipefail
CHECK=false
if [ "${1:-}" = "--check" ]; then CHECK=true; shift; fi
OVERLAY=${1:-k8s-lan}
REPO="$(cd "$(dirname "$(readlink -f "${BASH_SOURCE[0]}")")/.." && pwd)"
cd "$REPO"
K="sudo k3s kubectl -n payment-system"
BACKUPS=/data/paysys-backups

NEW_IMAGE=paysys-postgres:latest
NEW_MAJOR=$(grep -oP '^FROM\s+postgres:\K[0-9]+' postgres/Dockerfile)
NEW_PGDATA=$(grep -A1 'name: PGDATA' k8s/db.yaml | grep -oP 'value:\s*\K\S+' | head -1)
# The running database's credentials: kustomize's secretGenerator adds a content hash to
# the name (db-credentials-<hash>). The prepare container is the one that has the
# superuser password; the running server does not.
SECRET=$($K get sts db -o jsonpath='{.spec.template.spec.initContainers[0].env[0].valueFrom.secretKeyRef.name}')
secret() { $K get secret "$SECRET" -o "jsonpath={.data.$1}" | base64 -d; }
PGUSER=$(secret POSTGRES_USER)
[ -n "$PGUSER" ] || { echo "no POSTGRES_USER in secret $SECRET" >&2; exit 2; }
# The password is piped into the client and exported there. It is not a process
# argument, so ps, the API server's exec audit, and the pod's command line do
# not show it. The running pod's environment still does not have it.
with_pw() {
  secret POSTGRES_PASSWORD | $K exec -i db-0 -- bash -c \
    'IFS= read -r PGPASSWORD || [ -n "${PGPASSWORD:-}" ]; export PGPASSWORD; exec "$0" "$@"' \
    "$@"
}
psql_db() { with_pw psql -U "$PGUSER" -v ON_ERROR_STOP=1 -tA "$@"; }
# The new version's pg_dumpall, over TLS to the running Postgres. The password goes
# through the environment, never the command line (`ps` shows that).
dumpall() {
  PGPASSWORD=$(secret POSTGRES_PASSWORD) sudo --preserve-env=PGPASSWORD docker run --rm \
    --network host -e PGPASSWORD -e PGSSLMODE=require "$NEW_IMAGE" \
    pg_dumpall -h "$($K get pod db-0 -o jsonpath='{.status.podIP}')" -U "$PGUSER" "$@"
}
# Just the database's StatefulSet and config, from the overlay.
db_manifests() {
  sudo k3s kubectl kustomize "$OVERLAY" | python3 -c '
import sys, yaml
docs = [d for d in yaml.safe_load_all(sys.stdin) if d and (
    (d["kind"] == "StatefulSet" and d["metadata"]["name"] == "db")
    or (d["kind"] == "ConfigMap" and d["metadata"]["name"].startswith("postgres-config")))]
assert len(docs) == 2, [d["kind"] for d in docs]
yaml.safe_dump_all(docs, sys.stdout)'
}

COUNT_SQL="SELECT table_schema || '.' || table_name || ' ' ||
  (xpath('/row/c/text()', query_to_xml(format('SELECT count(*) AS c FROM %I.%I',
    table_schema, table_name), false, true, '')))[1]::text
  FROM information_schema.tables
  WHERE table_type = 'BASE TABLE' AND table_schema NOT IN ('pg_catalog', 'information_schema')
  ORDER BY 1"
snapshot() {
  psql_db -d postgres -c "SELECT 'role ' || rolname FROM pg_roles WHERE rolname !~ '^pg_' ORDER BY 1"
  for db in $(psql_db -d postgres -c "SELECT datname FROM pg_database WHERE NOT datistemplate ORDER BY 1"); do
    psql_db -d "$db" -c "$COUNT_SQL" | sed "s/^/$db /"
  done
}

old=$(psql_db -d postgres -c "SHOW server_version")
echo "== from Postgres $old to $NEW_MAJOR (PGDATA $NEW_PGDATA)"
if [ "${old%%.*}" = "$NEW_MAJOR" ]; then
  echo "the cluster already runs Postgres $NEW_MAJOR: nothing to do" >&2
  exit 1
fi
# Built here, not yet loaded into the cluster (step 4 does that): until then a restart
# of db-0 would still use the old version's image.
sudo docker compose build -q db

if $CHECK; then
  echo "== check: credentials from $SECRET (user $PGUSER)"
  snap=$(snapshot)
  echo "   counts: $(grep -vc '^role ' <<<"$snap") tables, $(grep -c '^role ' <<<"$snap") roles"
  echo "   $NEW_IMAGE's pg_dumpall: $(dumpall --globals-only | grep -c '^CREATE ROLE') roles dumped"
  echo "   step 4, dry run on the server:"
  db_manifests | sudo k3s kubectl apply --dry-run=server -f - | sed 's/^/     /'
  echo "== check passed: nothing was changed"
  exit 0
fi

echo "== 1. stopping the apps"
APPS=$($K get deploy -o name)
$K scale $APPS --replicas=0 >/dev/null
$K wait --for=delete pod -l 'app.kubernetes.io/name notin (db)' --timeout=180s >/dev/null 2>&1 || true

echo "== 2. counting"
STAMP=$(date +%Y%m%d-%H%M%S)
mkdir -p "$BACKUPS" && chmod 700 "$BACKUPS"
BEFORE="$BACKUPS/$STAMP-counts-before.txt" AFTER="$BACKUPS/$STAMP-counts-after.txt"
DUMP="$BACKUPS/$STAMP-major-upgrade-from-${old%% *}.sql"
(umask 077; snapshot > "$BEFORE")
echo "   $(grep -vc '^role ' "$BEFORE") tables, $(grep -c '^role ' "$BEFORE") roles"

echo "== 3. dumping with $NEW_IMAGE's pg_dumpall"
(umask 077; dumpall > "$DUMP")
echo "   $DUMP ($(du -h "$DUMP" | cut -f1))"

echo "== 4. Postgres on the new version"
sudo docker save "$NEW_IMAGE" | sudo k3s ctr -n k8s.io images import - >/dev/null
db_manifests | sudo k3s kubectl apply -f -
$K rollout status sts/db --timeout=300s
for _ in $(seq 60); do
  psql_db -d postgres -c "SELECT 1" >/dev/null 2>&1 && break
  sleep 2
done
echo "   now $(psql_db -d postgres -c 'SHOW server_version')"

echo "== 5. restoring"
# The admin role and its database exist already (the image made them): those two
# "already exists" errors are expected; anything else stops the upgrade.
# The dump needs stdin, so the password cannot share it. Same handoff as the
# dump: the password is this process's environment, and docker is told the
# variable's name only.
db_ip=$($K get pod db-0 -o jsonpath='{.status.podIP}')
PGPASSWORD=$(secret POSTGRES_PASSWORD) sudo --preserve-env=PGPASSWORD docker run --rm -i \
  --network host -e PGPASSWORD -e PGSSLMODE=require "$NEW_IMAGE" \
  psql -h "$db_ip" -U "$PGUSER" -d postgres -q \
  < "$DUMP" > "$BACKUPS/$STAMP-restore.log" 2>&1
unexpected=$(grep -i 'error' "$BACKUPS/$STAMP-restore.log" | grep -v "already exists" || true)
with_pw vacuumdb -U "$PGUSER" --all --analyze-only --quiet
(umask 077; snapshot > "$AFTER")
if [ -n "$unexpected" ] || ! diff "$BEFORE" "$AFTER"; then
  echo "!! the restore doesn't match (above; $BACKUPS/$STAMP-restore.log). The apps stay down." >&2
  echo "!! Way back: check out the previous commit, then: sudo k3s kubectl apply -k $OVERLAY" >&2
  [ -n "$unexpected" ] && echo "$unexpected" >&2
  exit 1
fi
echo "   every table's rows and every role match"

echo "== 6. starting the apps"
sudo k3s kubectl apply -k "$OVERLAY" | grep -v unchanged || true
for d in $APPS; do $K rollout status "$d" --timeout=300s | tail -1; done
echo "== done: Postgres $(psql_db -d postgres -c 'SHOW server_version'), data in $NEW_PGDATA;"
echo "   the old data is still in the volume beside it, until you remove it"
