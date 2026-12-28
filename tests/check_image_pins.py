#!/usr/bin/env python3
"""Every image this repo runs is pinned by digest, and each image is pinned the same way
everywhere it appears.

- `image:` in compose.yaml and k8s/*.yaml: pulled images must be pinned. Ours (paysys-*)
  are built here, including Postgres (paysys-postgres, from postgres/Dockerfile), which
  Compose, Kubernetes and the regression all build from the same file.
- `FROM` in the Dockerfiles: every base image must be pinned too (Dependabot proposes
  new digests weekly).

    python3 tests/check_image_pins.py
"""

import pathlib
import re
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
FILES = [ROOT / "compose.yaml", *sorted((ROOT / "k8s").glob("*.yaml"))]
DOCKERFILES = [ROOT / "Dockerfile", ROOT / "frontend" / "Dockerfile", ROOT / "postgres" / "Dockerfile"]
# `FROM image [AS stage]`; a FROM naming an earlier stage isn't an image.
FROM = re.compile(r"^FROM\s+(?:--platform=\S+\s+)?(\S+)(?:\s+AS\s+(\S+))?", re.M | re.I)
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
    for path in DOCKERFILES:
        text = path.read_text(encoding="utf-8")
        stages = set()
        for m in FROM.finditer(text):
            ref, stage = m.group(1), m.group(2)
            if stage:
                stages.add(stage.lower())
            if ref.lower() in stages:
                continue
            where = f"{path.relative_to(ROOT).as_posix()}:{text.count(chr(10), 0, m.start()) + 1}"
            if not PINNED.match(ref):
                problems.append(f"{where}: FROM {ref} isn't pinned as name:tag@sha256:<digest>")
                continue
            seen.setdefault(ref.split(":", 1)[0], {}).setdefault(ref, []).append(where)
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
