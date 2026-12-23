#!/usr/bin/env python3
"""Verify CEF runtime files against the repository-pinned SHA-256 manifest."""

from __future__ import annotations

import argparse
import hashlib
import os
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
MANIFEST = ROOT / "assets" / "cef-runtime.sha256"


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def candidate_paths(root: Path, rel: str) -> list[Path]:
    parts = Path(rel).parts
    name = parts[-1] if parts else rel
    candidates = [root / rel, root / name]
    # Stage/release directories flatten CEF's Release/Resources folders and
    # keep locales under locales/.
    if "locales" in parts:
        candidates.append(root / "locales" / name)
    # A bundled macOS framework root uses framework-relative paths directly;
    # a CEF distribution root prefixes Chromium Embedded Framework.framework.
    candidates.append(root / "Chromium Embedded Framework.framework" / rel)
    return candidates


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--platform",
        required=True,
        choices=["macos-x86_64", "windows-x86_64", "linux-x86_64"],
    )
    parser.add_argument("--root", required=True, type=Path)
    args = parser.parse_args()

    root: Path = args.root
    if root.is_symlink() or not root.is_dir():
        print(f"error: runtime root is not a real directory: {root}", file=sys.stderr)
        return 1
    try:
        lines = MANIFEST.read_text(encoding="utf-8").splitlines()
    except OSError as error:
        print(f"error: cannot read CEF manifest {MANIFEST}: {error}", file=sys.stderr)
        return 1
    expected: list[tuple[str, str]] = []
    for line in lines:
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        fields = line.split("|")
        if len(fields) != 3:
            print("error: malformed CEF manifest entry", file=sys.stderr)
            return 1
        platform, digest, rel = fields
        if platform == args.platform:
            expected.append((digest.lower(), rel))
    if not expected:
        print(
            f"error: no pinned CEF runtime entries for {args.platform}",
            file=sys.stderr,
        )
        return 1
    for expected_digest, rel in expected:
        resolved = None
        for candidate in candidate_paths(root, rel):
            if candidate.exists() or candidate.is_symlink():
                resolved = candidate
                break
        if resolved is None:
            print(f"error: missing CEF runtime file {rel} under {root}", file=sys.stderr)
            return 1
        metadata = os.lstat(resolved)
        if resolved.is_symlink() or not resolved.is_file():
            print(
                f"error: refusing symlink or non-regular CEF runtime file {resolved}",
                file=sys.stderr,
            )
            return 1
        if metadata.st_size == 0:
            print(f"error: empty CEF runtime file {resolved}", file=sys.stderr)
            return 1
        actual = sha256_file(resolved)
        if actual != expected_digest:
            print(
                f"error: CEF runtime file {rel} SHA-256 {actual} does not match pinned {expected_digest}",
                file=sys.stderr,
            )
            return 1
    print(f"Verified {len(expected)} pinned CEF runtime file(s) for {args.platform}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
