#!/usr/bin/env bash
# Scan the payment system's container images for known vulnerabilities with Trivy.
#
# Run it from a WSL terminal (or any Linux shell that can reach the Docker engine
# holding the images):
#
#   paysys-scan                            # in Ubuntu: ~/bin/paysys-scan links here
#   ./scripts/scan-images.sh               # every paysys-* image, plus Postgres
#   ./scripts/scan-images.sh --all         # include findings with no fix yet
#   ./scripts/scan-images.sh --severity CRITICAL,HIGH,MEDIUM
#   ./scripts/scan-images.sh paysys-bank   # just the images you name
#
# What it scans:
# - the images the cluster runs: paysys-*:latest, built locally (docker compose build)
#   and run with imagePullPolicy: Never, so these are exactly what's deployed;
# - Postgres, at the digest pinned in k8s/db.yaml.
#
# Trivy runs as a container (pinned by digest, the same one CI uses in
# .github/workflows/images.yml) against the Docker engine's socket, so nothing is
# installed in WSL. Its vulnerability database is cached in the trivy-cache volume.
#
# Results: a table per image on screen, a summary at the end, and the full reports
# (JSON and table) in ./trivy-reports/<date-time>/ under the directory you ran it from,
# or --out DIR.
#
# Exit status: 1 if one of our images (paysys-*) has a finding at the chosen severity
# (fixable ones only, unless --all); Postgres is reported but never fails, as in CI,
# since its fixes come with a new digest from Dependabot. 2 on a usage or setup error.

set -euo pipefail

TRIVY_IMAGE="aquasec/trivy:0.69.3@sha256:bcc376de8d77cfe086a917230e818dc9f8528e3c852f7b1aff648949b6258d1c"
RANCHER_DOCKER="/mnt/c/Program Files/Rancher Desktop/resources/resources/linux/bin/docker"
REPO="$(cd "$(dirname "$(readlink -f "${BASH_SOURCE[0]}")")/.." && pwd)"

severity="HIGH,CRITICAL"
ignore_unfixed="--ignore-unfixed"
out=""
named=()

usage() { sed -n '2,30p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'; }

while [ $# -gt 0 ]; do
  case "$1" in
    --all) ignore_unfixed="" ;;
    --severity) severity="${2:?--severity needs a list, e.g. HIGH,CRITICAL}"; shift ;;
    --out) out="${2:?--out needs a directory}"; shift ;;
    -h|--help) usage; exit 0 ;;
    -*) echo "unknown option: $1 (try --help)" >&2; exit 2 ;;
    *) named+=("$1") ;;
  esac
  shift
done

# A Docker CLI that reaches the engine: one on PATH that works, else the Linux CLI that
# Rancher Desktop ships (WSL integration gives the socket but not always the CLI).
docker_cli=""
if command -v docker >/dev/null 2>&1 && docker version >/dev/null 2>&1; then
  docker_cli="docker"
elif [ -x "$RANCHER_DOCKER" ] && "$RANCHER_DOCKER" version >/dev/null 2>&1; then
  docker_cli="$RANCHER_DOCKER"
else
  cat >&2 <<EOF
No Docker CLI here can reach the Docker engine.
- Rancher Desktop must be running, with WSL integration on for this distro
  (Preferences > WSL > Integrations), so that /var/run/docker.sock exists here.
- The CLI is looked for on PATH, then at: $RANCHER_DOCKER
EOF
  exit 2
fi
d() { "$docker_cli" "$@"; }

# What to scan.
ours=()
theirs=()
if [ ${#named[@]} -gt 0 ]; then
  # Named images: ours if they're paysys-*, otherwise reported only.
  for n in "${named[@]}"; do
    case "$n" in *:*|*@*) ;; *) n="$n:latest" ;; esac
    case "$n" in paysys-*) ours+=("$n") ;; *) theirs+=("$n") ;; esac
  done
else
  mapfile -t ours < <(d images --format '{{.Repository}}:{{.Tag}}' | grep -E '^paysys-[a-z-]+:latest$' | sort -u)
  if [ ${#ours[@]} -eq 0 ]; then
    echo "No paysys-*:latest images found. Build them first: docker compose build" >&2
    exit 2
  fi
fi
if [ ${#named[@]} -eq 0 ]; then
  pg="$(grep -oE 'postgres:[^ "]+@sha256:[0-9a-f]{64}' "$REPO/k8s/db.yaml" | head -1 || true)"
  if [ -n "$pg" ]; then theirs+=("$pg"); else echo "warning: no Postgres pin found in k8s/db.yaml" >&2; fi
fi

stamp="$(date +%Y%m%d-%H%M%S)"
out="${out:-$PWD/trivy-reports/$stamp}"
mkdir -p "$out"

echo "Trivy:    $TRIVY_IMAGE"
echo "Docker:   $docker_cli"
echo "Severity: $severity${ignore_unfixed:+ (fixable only; --all to include unfixed)}"
echo "Reports:  $out"
echo

d volume create trivy-cache >/dev/null
# Fetch the vulnerability database once, so every scan below uses the same one.
echo "Updating the vulnerability database..."
d run --rm -v trivy-cache:/root/.cache "$TRIVY_IMAGE" image --download-db-only --quiet

summary=()
failed=0
scan() {  # scan IMAGE ROLE(ours|theirs)
  local image="$1" role="$2" file crit high other total
  file="$(echo "$image" | sed 's|[/:@]|_|g' | cut -c1-80)"
  echo "=== $image"
  # Reports travel through stdout and stdin, not a bind mount: the engine may run in
  # another WSL distro (Rancher Desktop's) that can't see this one's files.
  if ! d run --rm -v /var/run/docker.sock:/var/run/docker.sock -v trivy-cache:/root/.cache \
      "$TRIVY_IMAGE" image --quiet --skip-db-update --scanners vuln \
      --severity "$severity" $ignore_unfixed --format json "$image" > "$out/$file.json"; then
    echo "  scan failed" >&2
    summary+=("$(printf '%-48s %s' "$image" "SCAN FAILED")")
    [ "$role" = ours ] && failed=1
    return
  fi
  d run --rm -i --entrypoint sh "$TRIVY_IMAGE" -c \
    'cat > /tmp/r.json && trivy convert --quiet --format table /tmp/r.json' \
    < "$out/$file.json" > "$out/$file.txt" 2>/dev/null || true
  if [ -s "$out/$file.txt" ]; then cat "$out/$file.txt"; fi
  crit=$(grep -c '"Severity": "CRITICAL"' "$out/$file.json" || true)
  high=$(grep -c '"Severity": "HIGH"' "$out/$file.json" || true)
  total=$(grep -c '"VulnerabilityID":' "$out/$file.json" || true)
  other=$((total - crit - high))
  if [ "$total" -eq 0 ]; then echo "  clean"; fi
  echo
  local note="" shown
  [ "$role" = theirs ] && note=" (reported only)"
  # A pinned digest is long: show its first 12 hex digits in the summary.
  shown="$(echo "$image" | sed -E 's/(@sha256:[0-9a-f]{12})[0-9a-f]+/\1.../')"
  summary+=("$(printf '%-48s %8s %6s %6s%s' "$shown" "$crit" "$high" "$other" "$note")")
  if [ "$role" = ours ] && [ "$total" -gt 0 ]; then failed=1; fi
}

for i in ${ours[@]+"${ours[@]}"}; do scan "$i" ours; done
for i in ${theirs[@]+"${theirs[@]}"}; do scan "$i" theirs; done

echo "=== Summary"
printf '%-48s %8s %6s %6s\n' "IMAGE" "CRITICAL" "HIGH" "OTHER"
printf '%s\n' "${summary[@]}"
echo
echo "Full reports: $out"
if [ "$failed" -ne 0 ]; then
  echo "Our images have findings: rebuild (docker compose build) and redeploy to pick up fixes."
fi
exit "$failed"
