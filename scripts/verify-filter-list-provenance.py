#!/usr/bin/env python3
"""Verify vendored filter lists against the reviewed provenance manifest."""

from __future__ import annotations

import hashlib
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
FILTERS = ROOT / "assets" / "filters"
PROVENANCE = FILTERS / "provenance.json"
ALLOWED = {"easylist.txt", "easyprivacy.txt"}


def main() -> int:
    try:
        data = json.loads(PROVENANCE.read_text(encoding="utf-8"))
    except (OSError, ValueError) as error:
        print(f"error: cannot read {PROVENANCE}: {error}", file=sys.stderr)
        return 1
    if data.get("schema") != 1 or not isinstance(data.get("lists"), list):
        print("error: invalid filter-list provenance schema", file=sys.stderr)
        return 1
    entries = {}
    for entry in data["lists"]:
        name = entry.get("file")
        digest = entry.get("sha256")
        if name not in ALLOWED or name in entries:
            print(f"error: unexpected or duplicate provenance entry {name!r}", file=sys.stderr)
            return 1
        if not isinstance(digest, str) or len(digest) != 64:
            print(f"error: invalid SHA-256 for {name}", file=sys.stderr)
            return 1
        entries[name] = digest.lower()
    if set(entries) != ALLOWED:
        print("error: provenance must list exactly easylist.txt and easyprivacy.txt", file=sys.stderr)
        return 1
    for path in sorted(FILTERS.iterdir()):
        if path.is_symlink() or not path.is_file():
            print(f"error: refusing non-regular filter asset {path}", file=sys.stderr)
            return 1
        if path.suffix == ".txt" and path.name not in ALLOWED:
            print(f"error: non-allowlisted filter asset {path.name}", file=sys.stderr)
            return 1
    for name, expected in entries.items():
        raw = (FILTERS / name).read_bytes()
        actual = hashlib.sha256(raw).hexdigest()
        if actual != expected:
            print(
                f"error: {name} SHA-256 {actual} does not match provenance {expected}",
                file=sys.stderr,
            )
            return 1
    print("Filter-list provenance verified")
    return 0


if __name__ == "__main__":
    sys.exit(main())
