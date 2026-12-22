"""The security headers are the same in the three places that set them.

The Rust services, the frontend's nginx, and Traefik (whose values replace the other two's
in Kubernetes). Run from anywhere: python3 tests/check_security_headers.py
"""

import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
# Each file, and what a header and its value look like there.
PLACES = {
    "crates/common/src/server.rs": r'header\(\s*([A-Z_]+),\s*"([^"]*)",?\s*\)',
    "frontend/nginx/security-headers.conf": r'(?m)^add_header (\S+) "([^"]*)" always;',
    "k8s/traefik-headers.yaml": r'(?m)^      ([A-Za-z-]+): "([^"]+)"$',
}


def headers(path: str, pattern: str) -> dict[str, str]:
    text = (ROOT / path).read_text(encoding="utf-8")
    return {n.lower().replace("_", "-"): v for n, v in re.findall(pattern, text)}


found = {path: headers(path, pattern) for path, pattern in PLACES.items()}
expected = found["crates/common/src/server.rs"]
bad = len(expected) < 5 or any(h != expected for h in found.values())
for path, h in found.items():
    print(f"{path}: {len(h)} headers")
    for name in sorted(expected.keys() | h.keys()):
        if h.get(name) != expected.get(name):
            print(f"  {name}: {h.get(name)!r}, but the services send {expected.get(name)!r}")
print("DIFFERENT" if bad else "the same everywhere")
sys.exit(bad)
