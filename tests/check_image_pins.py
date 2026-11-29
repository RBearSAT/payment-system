#!/usr/bin/env python3
"""Every image this repo runs is pinned by digest, and each image is pinned the same way
everywhere it appears.

Postgres appears five times (compose.yaml, k8s/db.yaml, the wait-for-db init containers
in k8s/broker.yaml and k8s/identity.yaml, and the regression test, which reads
k8s/db.yaml). Dependabot updates them together in one pull request (the `postgres`
group in .github/dependabot.yml); this fails CI if they ever disagree, so the database
the tests use is always the one that's deployed.

    python3 tests/check_image_pins.py
"""

import pathlib
import re
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
FILES = [ROOT / "compose.yaml", *sorted((ROOT / "k8s").glob("*.yaml"))]
# `image: name:tag@sha256:...` in YAML; ours (paysys-*) are built locally, not pulled.
IMAGE = re.compile(r"^\s*-?\s*image:\s*[\"']?([^\s\"'#]+)", re.M)
PINNED = re.compile(r"^[^@\s]+:[^@\s]+@sha256:[0-9a-f]{64}$")


def main() -> int:
    seen: dict[str, dict[str, list[str]]] = {}
    problems = []
    for path in FILES:
        text = path.read_text(encoding="utf-8")
        for m in IMAGE.finditer(text):
            ref = m.group(1)
            if ref.startswith("paysys-"):
                continue
            where = f"{path.relative_to(ROOT).as_posix()}:{text.count(chr(10), 0, m.start()) + 1}"
            if not PINNED.match(ref):
                problems.append(f"{where}: {ref} isn't pinned as name:tag@sha256:<digest>")
                continue
            name = ref.split(":", 1)[0]
            seen.setdefault(name, {}).setdefault(ref, []).append(where)
    for name, refs in sorted(seen.items()):
        if len(refs) > 1:
            listed = "; ".join(f"{ref} at {', '.join(w)}" for ref, w in refs.items())
            problems.append(f"{name} is pinned differently in different places: {listed}")
    for p in problems:
        print(f"::error::{p}")
    if not problems:
        for name, refs in sorted(seen.items()):
            (ref, where), = refs.items()
            print(f"{ref}: {len(where)} place(s)")
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main())
