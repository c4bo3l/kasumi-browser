#!/usr/bin/env python3
"""Verify CEF runtime files against the repository-pinned SHA-256 manifest.

Each platform has a scoped layout and CEF-owned file set derived only from the
manifest entries for that platform:

* macos-x86_64: framework-relative paths below Chromium Embedded Framework.framework
* windows-x86_64: paths relative to the release root (root files + locales/)
* linux-x86_64: CEF distribution paths (Release/..., Resources/...) or their
  explicit flattened release layout (libcef.so, icudtl.dat, locales/...)

The verifier lstat's every path component inside the supplied root, rejects
symlinks, rejects unlisted/extras inside CEF-owned directories, rejects legacy
flattened fallback aliases when they are ambiguous, and ignores signing-created
framework metadata (_CodeSignature, .DS_Store).
"""

from __future__ import annotations

import argparse
import hashlib
import os
import stat
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
MANIFEST = ROOT / "assets" / "cef-runtime.sha256"
PLATFORMS = ("macos-x86_64", "windows-x86_64", "linux-x86_64")
MACOS_FRAMEWORK = "Chromium Embedded Framework.framework"
SIGNING_IGNORED_DIRS = {"_CodeSignature"}
SIGNING_IGNORED_FILES = {".DS_Store"}


class VerifyError(Exception):
    """A manifest, layout, or integrity verification failure."""


def _fail(message: str) -> None:
    raise VerifyError(message)


def _lexists(path: Path) -> bool:
    return os.path.lexists(os.fspath(path))


def _same_path(left: Path, right: Path) -> bool:
    return os.path.normpath(os.fspath(left)) == os.path.normpath(os.fspath(right))


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def normalize_relative(rel: str) -> tuple[str, ...]:
    if not rel or rel.startswith("/") or "\\" in rel:
        _fail(f"invalid CEF manifest path {rel!r}")
    parts = tuple(rel.split("/"))
    if any(part in ("", ".", "..") for part in parts):
        _fail(f"un-normalized or escaping CEF manifest path {rel!r}")
    return parts


def load_manifest(platform: str) -> list[tuple[tuple[str, ...], str]]:
    try:
        lines = MANIFEST.read_text(encoding="utf-8").splitlines()
    except OSError as error:
        _fail(f"cannot read CEF manifest {MANIFEST}: {error}")
    seen: set[tuple[str, tuple[str, ...]]] = set()
    entries: list[tuple[tuple[str, ...], str]] = []
    for line_number, line in enumerate(lines, start=1):
        stripped = line.strip()
        if not stripped or stripped.startswith("#"):
            continue
        fields = stripped.split("|")
        if len(fields) != 3:
            _fail(f"malformed CEF manifest entry at line {line_number}")
        entry_platform, digest, rel = fields
        if entry_platform not in PLATFORMS:
            _fail(
                f"unknown CEF manifest platform {entry_platform!r} at line {line_number}"
            )
        if len(digest) != 64 or any(
            char not in "0123456789abcdefABCDEF" for char in digest
        ):
            _fail(f"invalid SHA-256 digest for {rel!r} at line {line_number}")
        parts = normalize_relative(rel)
        key = (entry_platform, parts)
        if key in seen:
            _fail(f"duplicate CEF manifest entry for {entry_platform}:{rel}")
        seen.add(key)
        if entry_platform == platform:
            entries.append((parts, digest.lower()))
    if not entries:
        _fail(f"no pinned CEF runtime entries for {platform}")
    return entries


def validate_root(root: Path) -> None:
    try:
        metadata = os.lstat(root)
    except OSError as error:
        _fail(f"CEF runtime root is not accessible: {root}: {error}")
    if stat.S_ISLNK(metadata.st_mode):
        _fail(f"refusing symlinked CEF runtime root: {root}")
    if not stat.S_ISDIR(metadata.st_mode):
        _fail(f"CEF runtime root is not a directory: {root}")


def validate_chain(root: Path, parts: tuple[str, ...], *, want_dir: bool) -> Path:
    current = root
    for index, part in enumerate(parts):
        current = current / part
        try:
            metadata = os.lstat(current)
        except OSError as error:
            if want_dir:
                _fail(f"missing CEF runtime directory {current}: {error}")
            _fail(f"missing CEF runtime file {'/'.join(parts)} at {current}: {error}")
        if stat.S_ISLNK(metadata.st_mode):
            _fail(f"refusing symlink in CEF runtime path {current}")
        is_last = index == len(parts) - 1
        if (want_dir and is_last) or not is_last:
            if not stat.S_ISDIR(metadata.st_mode):
                _fail(f"CEF runtime ancestor is not a directory: {current}")
        elif not stat.S_ISREG(metadata.st_mode):
            _fail(f"refusing non-regular CEF runtime file: {current}")
    if want_dir and not parts:
        validate_root(root)
    return current


def collect_tree(
    base: Path,
    prefix: tuple[str, ...],
    *,
    ignore_signing_metadata: bool,
) -> tuple[set[tuple[str, ...]], set[tuple[str, ...]], list[tuple[tuple[str, ...], Path]]]:
    files: set[tuple[str, ...]] = set()
    dirs: set[tuple[str, ...]] = set()
    ordered_files: list[tuple[tuple[str, ...], Path]] = []

    def visit(directory: Path, rel_parts: tuple[str, ...]) -> None:
        try:
            entries = sorted(os.scandir(directory), key=lambda entry: entry.name)
        except OSError as error:
            _fail(f"cannot read CEF runtime directory {directory}: {error}")
        for entry in entries:
            name = entry.name
            full = directory / name
            try:
                metadata = os.lstat(full)
            except OSError as error:
                _fail(f"cannot lstat CEF runtime entry {full}: {error}")
            if stat.S_ISLNK(metadata.st_mode):
                _fail(f"refusing symlink in CEF runtime tree: {full}")
            rel = rel_parts + (name,)
            if stat.S_ISDIR(metadata.st_mode):
                if (
                    ignore_signing_metadata
                    and len(rel_parts) == 0
                    and name in SIGNING_IGNORED_DIRS
                ):
                    continue
                dirs.add(rel)
                visit(full, rel)
            elif stat.S_ISREG(metadata.st_mode):
                if ignore_signing_metadata and name in SIGNING_IGNORED_FILES:
                    continue
                files.add(rel)
                ordered_files.append((rel, full))
            else:
                _fail(f"refusing non-regular CEF runtime entry: {full}")

    visit(base, prefix)
    return files, dirs, ordered_files


def expected_parent_dirs(
    expected_paths: set[tuple[str, ...]], owned_parts: tuple[str, ...]
) -> set[tuple[str, ...]]:
    dirs: set[tuple[str, ...]] = set()
    for parts in expected_paths:
        if parts[: len(owned_parts)] != owned_parts:
            continue
        for depth in range(len(owned_parts) + 1, len(parts)):
            dirs.add(parts[:depth])
    return dirs


def validate_owned_tree(
    root: Path,
    owned_parts: tuple[str, ...],
    expected_files: set[tuple[str, ...]],
    *,
    ignore_signing_metadata: bool,
) -> None:
    base = validate_chain(root, owned_parts, want_dir=True)
    actual_files, actual_dirs, _ = collect_tree(
        base, owned_parts, ignore_signing_metadata=ignore_signing_metadata
    )
    expected_dirs = expected_parent_dirs(expected_files, owned_parts)
    extra_files = sorted(actual_files - expected_files)
    if extra_files:
        _fail(
            "unlisted CEF runtime file in owned set: "
            + "/".join(extra_files[0])
        )
    missing_files = sorted(expected_files - actual_files)
    if missing_files:
        _fail(
            "missing pinned CEF runtime file in owned set: "
            + "/".join(missing_files[0])
        )
    unexpected_dirs = sorted(actual_dirs - expected_dirs)
    if unexpected_dirs:
        _fail(
            "unexpected directory in CEF-owned runtime set: "
            + "/".join(unexpected_dirs[0])
        )


def legacy_candidate_paths(root: Path, parts: tuple[str, ...]) -> list[Path]:
    rel = "/".join(parts)
    name = parts[-1] if parts else rel
    candidates = [root / rel, root / name]
    if "locales" in parts:
        candidates.append(root / "locales" / name)
    candidates.append(root / MACOS_FRAMEWORK / rel)
    return candidates


def reject_ambiguous_fallbacks(
    supplied_root: Path,
    expected_paths: dict[tuple[str, ...], Path],
) -> None:
    for parts, resolved in expected_paths.items():
        for candidate in legacy_candidate_paths(supplied_root, parts):
            if _same_path(candidate, resolved):
                continue
            if _lexists(candidate):
                _fail(
                    "ambiguous flattened CEF runtime candidate "
                    f"{candidate} for manifest path {'/'.join(parts)}"
                )


def resolve_macos_framework_root(root: Path) -> Path:
    direct_markers = (
        root / "Chromium Embedded Framework",
        root / "Libraries",
        root / "Resources",
    )
    direct = any(_lexists(path) for path in direct_markers)
    nested = _lexists(root / MACOS_FRAMEWORK)
    if direct and nested:
        _fail(f"ambiguous macOS CEF framework layout under {root}")
    if nested:
        framework_root = root / MACOS_FRAMEWORK
        metadata = os.lstat(framework_root)
        if stat.S_ISLNK(metadata.st_mode) or not stat.S_ISDIR(metadata.st_mode):
            _fail(f"refusing symlinked or non-directory CEF framework: {framework_root}")
        return framework_root
    if direct:
        return root
    _fail(f"missing Chromium Embedded Framework.framework under {root}")
    raise AssertionError("unreachable")


def resolve_windows_paths(
    root: Path, entries: list[tuple[tuple[str, ...], str]]
) -> dict[tuple[str, ...], Path]:
    expected = {parts: root.joinpath(*parts) for parts, _ in entries}
    locale_files = {
        parts for parts, _ in entries if len(parts) > 1 and parts[0] == "locales"
    }
    if locale_files:
        validate_owned_tree(root, ("locales",), locale_files, ignore_signing_metadata=False)
    for parts in expected:
        validate_chain(root, parts, want_dir=False)
    reject_ambiguous_fallbacks(root, expected)
    return expected


def resolve_linux_paths(
    root: Path, entries: list[tuple[tuple[str, ...], str]]
) -> dict[tuple[str, ...], Path]:
    flat_map: dict[tuple[str, ...], tuple[str, ...]] = {}
    for parts, _ in entries:
        if len(parts) >= 2 and parts[0] == "Release":
            flat_parts = parts[1:]
        elif len(parts) >= 3 and parts[0] == "Resources" and parts[1] == "locales":
            flat_parts = ("locales",) + parts[2:]
        elif len(parts) >= 2 and parts[0] == "Resources":
            flat_parts = parts[1:]
        else:
            _fail(f"unsupported Linux CEF manifest path {'/'.join(parts)}")
        if flat_parts in flat_map.values():
            _fail(f"duplicate flattened Linux CEF path {'/'.join(flat_parts)}")
        flat_map[parts] = flat_parts

    distribution_dirs = [
        name for name in ("Release", "Resources") if _lexists(root / name)
    ]
    flat_markers: list[Path] = []
    if _lexists(root / "locales"):
        flat_markers.append(root / "locales")
    for flat_parts in flat_map.values():
        if len(flat_parts) == 1 and _lexists(root / flat_parts[0]):
            flat_markers.append(root / flat_parts[0])
    if distribution_dirs and flat_markers:
        _fail(f"ambiguous flattened and distribution Linux CEF layout under {root}")

    if distribution_dirs:
        expected = {parts: root.joinpath(*parts) for parts, _ in entries}
        for owned_name in ("Release", "Resources"):
            owned_parts = (owned_name,)
            owned_files = {
                parts
                for parts, _ in entries
                if parts[0] == owned_name and len(parts) > 1
            }
            if owned_files:
                validate_owned_tree(
                    root, owned_parts, owned_files, ignore_signing_metadata=False
                )
        for parts in expected:
            validate_chain(root, parts, want_dir=False)
    else:
        expected = {
            parts: root.joinpath(*flat_parts) for parts, flat_parts in flat_map.items()
        }
        locale_files = {
            flat_parts
            for flat_parts in flat_map.values()
            if len(flat_parts) > 1 and flat_parts[0] == "locales"
        }
        if locale_files:
            validate_owned_tree(
                root, ("locales",), locale_files, ignore_signing_metadata=False
            )
        for flat_parts in flat_map.values():
            validate_chain(root, flat_parts, want_dir=False)
    reject_ambiguous_fallbacks(root, expected)
    return expected


def resolve_expected_paths(
    root: Path,
    platform: str,
    entries: list[tuple[tuple[str, ...], str]],
) -> dict[tuple[str, ...], Path]:
    validate_root(root)
    if platform == "macos-x86_64":
        framework_root = resolve_macos_framework_root(root)
        expected_parts = {parts for parts, _ in entries}
        validate_owned_tree(
            framework_root,
            (),
            expected_parts,
            ignore_signing_metadata=True,
        )
        resolved = {
            parts: framework_root.joinpath(*parts) for parts in expected_parts
        }
        for parts in resolved:
            validate_chain(framework_root, parts, want_dir=False)
        reject_ambiguous_fallbacks(root, resolved)
        return resolved
    if platform == "windows-x86_64":
        return resolve_windows_paths(root, entries)
    if platform == "linux-x86_64":
        return resolve_linux_paths(root, entries)
    _fail(f"unsupported platform {platform}")
    raise AssertionError("unreachable")


def verify_platform(
    root: Path,
    platform: str,
    *,
    staging: bool = False,
    staged_bootstrap_sha256: str | None = None,
) -> int:
    entries = load_manifest(platform)
    verified_count = len(entries)
    if staged_bootstrap_sha256 is not None and not staging:
        _fail("--staged-bootstrap-sha256 requires --staging")
    if staging:
        if platform != "windows-x86_64":
            _fail("--staging is only supported for windows-x86_64")
        if staged_bootstrap_sha256 is None:
            _fail(
                "--staging requires --staged-bootstrap-sha256 with the expected "
                "64-hex SHA-256 of the deterministic icon-patched bootstrap"
            )
        expected_bootstrap = staged_bootstrap_sha256.strip().lower()
        if len(expected_bootstrap) != 64 or any(
            char not in "0123456789abcdef" for char in expected_bootstrap
        ):
            _fail("--staged-bootstrap-sha256 must be a 64-character hex SHA-256 digest")
        # Windows staging renames CEF's bootstrap.exe to kasumi-browser.exe and
        # embeds Kasumi's icon into it, so its digest differs from the pinned
        # bootstrap. Require the staged executable to match the deterministic
        # icon-patched digest derived from the pre-verified release bootstrap,
        # then re-hash every remaining pinned CEF runtime/locale file.
        staged_bootstrap = root / "kasumi-browser.exe"
        try:
            bootstrap_metadata = os.lstat(staged_bootstrap)
        except OSError as error:
            _fail(f"missing staged Windows bootstrap executable {staged_bootstrap}: {error}")
        if stat.S_ISLNK(bootstrap_metadata.st_mode) or not stat.S_ISREG(
            bootstrap_metadata.st_mode
        ):
            _fail(f"refusing symlink or non-regular staged bootstrap: {staged_bootstrap}")
        if bootstrap_metadata.st_size == 0:
            _fail(f"empty staged Windows bootstrap executable {staged_bootstrap}")
        actual_bootstrap = sha256_file(staged_bootstrap).lower()
        if actual_bootstrap != expected_bootstrap:
            _fail(
                f"staged Windows bootstrap {staged_bootstrap} SHA-256 "
                f"{actual_bootstrap} does not match expected icon-patched digest "
                f"{expected_bootstrap}"
            )
        entries = [
            (parts, digest)
            for parts, digest in entries
            if parts != ("bootstrap.exe",)
        ]
        verified_count = len(entries)
    expected = resolve_expected_paths(root, platform, entries)
    for parts, expected_digest in entries:
        path = expected[parts]
        metadata = os.lstat(path)
        if stat.S_ISLNK(metadata.st_mode) or not stat.S_ISREG(metadata.st_mode):
            _fail(f"refusing symlink or non-regular CEF runtime file {path}")
        if metadata.st_size == 0:
            _fail(f"empty CEF runtime file {path}")
        actual = sha256_file(path)
        if actual.lower() != expected_digest:
            _fail(
                f"CEF runtime file {'/'.join(parts)} SHA-256 {actual} "
                f"does not match pinned {expected_digest}"
            )
    return verified_count


def generate_manifest(platform: str, root: Path) -> list[str]:
    if platform != "macos-x86_64":
        _fail("--generate currently supports macos-x86_64 framework trees only")
    validate_root(root)
    framework_root = resolve_macos_framework_root(root)
    _, _, ordered_files = collect_tree(
        framework_root, (), ignore_signing_metadata=True
    )
    lines: list[str] = []
    for rel_parts, path in sorted(ordered_files):
        digest = sha256_file(path)
        lines.append(f"{platform}|{digest}|{'/'.join(rel_parts)}")
    if not lines:
        _fail(f"no CEF framework files found under {framework_root}")
    return lines


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--platform",
        required=True,
        choices=list(PLATFORMS),
    )
    parser.add_argument("--root", required=True, type=Path)
    parser.add_argument(
        "--generate",
        action="store_true",
        help="print sorted manifest entries for the supplied CEF framework tree",
    )
    parser.add_argument(
        "--staging",
        action="store_true",
        help="verify a staged Windows layout with a renamed/icon-patched bootstrap",
    )
    parser.add_argument(
        "--staged-bootstrap-sha256",
        default=None,
        help=(
            "expected 64-hex SHA-256 of the deterministic icon-patched "
            "kasumi-browser.exe (required with --staging)"
        ),
    )
    args = parser.parse_args(argv)

    try:
        if args.generate:
            for line in generate_manifest(args.platform, args.root):
                print(line)
            return 0
        count = verify_platform(
            args.root,
            args.platform,
            staging=args.staging,
            staged_bootstrap_sha256=args.staged_bootstrap_sha256,
        )
    except VerifyError as error:
        print(f"error: {error}", file=sys.stderr)
        return 1
    except OSError as error:
        print(f"error: CEF runtime verification failed: {error}", file=sys.stderr)
        return 1
    print(f"Verified {count} pinned CEF runtime file(s) for {args.platform}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
