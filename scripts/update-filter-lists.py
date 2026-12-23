#!/usr/bin/env python3
"""Refresh the vendored EasyList and EasyPrivacy filter lists.

The README carries a machine-readable freshness marker:

    Last updated: **YYYY-MM-DD**

Normal runs do nothing while that marker is under 30 days old. Once stale
(or missing, unparseable, or in the future), both lists are downloaded over
HTTPS, validated, and written atomically alongside the refreshed README date
and a patch version bump (unless --skip-version-bump is passed).
"""

from __future__ import annotations

import argparse
import datetime
import hashlib
import http.client
import json
import os
import re
import sys
import tempfile
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path
from typing import Iterable, Optional

SCRIPT_ROOT = Path(__file__).resolve().parent.parent

FILTER_LISTS = (
    ("easylist.txt", "https://easylist.to/easylist/easylist.txt"),
    ("easyprivacy.txt", "https://easylist.to/easylist/easyprivacy.txt"),
)
FILTER_PROVENANCE_FILENAME = "provenance.json"

MAX_FILTER_LIST_BYTES = 16 * 1024 * 1024
FRESHNESS_DAYS = 30
DOWNLOAD_TIMEOUT_SECONDS = 30
DOWNLOAD_USER_AGENT = "KasumiBrowserFilterListUpdater/1.0"
READ_CHUNK_BYTES = 64 * 1024

MARKER_LINE_RE = re.compile(r"(?m)^Last updated: \*\*([^\r\n]*)\*\*[ \t]*(\r?)$")
README_HEADING_RE = re.compile(r"(?m)^## Adblock filter lists[ \t]*(?:\r?\n|$)")
CARGO_VERSION_RE = re.compile(r'(?m)^version = "([^"]+)"')
CARGO_LOCK_PACKAGE_RE = re.compile(
    r'(\[\[package\]\][ \t]*\r?\nname = "kasumi-browser"[ \t]*\r?\nversion = ")([^"]+)(")'
)
RELEASE_NOTES_HEADING_RE = re.compile(r"(?m)^## v")


class UpdateError(Exception):
    """A user-facing validation or update failure."""


class HttpsOnlyRedirectHandler(urllib.request.HTTPRedirectHandler):
    """Refuse any redirect that targets a non-HTTPS URL before following it."""

    def redirect_request(self, req, fp, code, msg, headers, newurl):
        if urllib.parse.urlparse(newurl).scheme.lower() != "https":
            raise UpdateError(f"refusing redirect to non-HTTPS URL: {newurl}")
        return super().redirect_request(req, fp, code, msg, headers, newurl)


def open_url(request: urllib.request.Request):
    opener = urllib.request.build_opener(HttpsOnlyRedirectHandler())
    return opener.open(request, timeout=DOWNLOAD_TIMEOUT_SECONDS)


def today_utc() -> datetime.date:
    return datetime.datetime.now(datetime.timezone.utc).date()


def parse_marker_date(readme_text: str) -> Optional[datetime.date]:
    match = MARKER_LINE_RE.search(readme_text)
    if match is None:
        return None
    raw = match.group(1).strip()
    if re.fullmatch(r"\d{4}-\d{2}-\d{2}", raw) is None:
        return None
    try:
        return datetime.date.fromisoformat(raw)
    except ValueError:
        return None


def is_readme_date_fresh(
    readme_text: str, today: Optional[datetime.date] = None
) -> bool:
    current = today or today_utc()
    marker = parse_marker_date(readme_text)
    if marker is None or marker > current:
        return False
    return (current - marker).days < FRESHNESS_DAYS


def _line_ending(text: str) -> str:
    return "\r\n" if "\r\n" in text else "\n"


def update_readme_marker(readme_text: str, today: Optional[datetime.date] = None) -> str:
    current = today or today_utc()
    marker = f"Last updated: **{current.isoformat()}**"
    if MARKER_LINE_RE.search(readme_text) is not None:
        return MARKER_LINE_RE.sub(
            lambda match: f"{marker}{match.group(2)}",
            readme_text,
            count=1,
        )

    newline = _line_ending(readme_text)
    heading = README_HEADING_RE.search(readme_text)
    if heading is not None:
        insertion = f"{newline}{marker}{newline}"
        return readme_text[: heading.end()] + insertion + readme_text[heading.end() :]

    if not readme_text:
        return f"{marker}{newline}"
    updated = readme_text
    if not updated.endswith(("\n", "\r")):
        updated += newline
    if not updated.endswith(newline * 2):
        updated += newline
    return f"{updated}{marker}{newline}"


def looks_like_html(text: str) -> bool:
    head = text.lstrip("\ufeff \t\r\n")[:64].lower()
    return head.startswith("<!doctype") or head.startswith("<html")


def has_rule_line(text: str) -> bool:
    for line in text.splitlines():
        stripped = line.strip()
        if not stripped:
            continue
        if stripped.startswith("!"):
            continue
        if stripped.startswith("["):
            continue
        return True
    return False


def validate_filter_list_bytes(raw: bytes, label: str) -> str:
    if not raw:
        raise UpdateError(f"{label}: filter list is empty")
    if len(raw) > MAX_FILTER_LIST_BYTES:
        raise UpdateError(
            f"{label}: filter list exceeds {MAX_FILTER_LIST_BYTES} bytes"
        )
    try:
        text = raw.decode("utf-8")
    except UnicodeDecodeError as error:
        raise UpdateError(f"{label}: filter list is not valid UTF-8: {error}") from error
    if looks_like_html(text):
        raise UpdateError(f"{label}: refusing HTML response instead of a filter list")
    if not has_rule_line(text):
        raise UpdateError(f"{label}: filter list contains no rule lines")
    return text


def download_filter_list(url: str) -> bytes:
    parsed = urllib.parse.urlparse(url)
    if parsed.scheme.lower() != "https":
        raise UpdateError(f"refusing non-HTTPS filter list URL: {url}")

    request = urllib.request.Request(
        url,
        headers={
            "User-Agent": DOWNLOAD_USER_AGENT,
            "Accept": "text/plain,*/*;q=0.8",
        },
    )
    try:
        with open_url(request) as response:
            status = getattr(response, "status", None)
            if status is None and hasattr(response, "getcode"):
                status = response.getcode()
            if status != 200:
                raise UpdateError(f"{url}: unexpected HTTP status {status}")

            geturl = getattr(response, "geturl", None)
            final_url = geturl() if callable(geturl) else url
            if urllib.parse.urlparse(str(final_url)).scheme.lower() != "https":
                raise UpdateError(
                    f"{url}: refusing redirect to non-HTTPS URL {final_url}"
                )

            headers = getattr(response, "headers", None)
            if headers is not None:
                content_length = headers.get("Content-Length")
                if content_length is not None:
                    try:
                        advertised = int(content_length)
                    except (TypeError, ValueError):
                        advertised = None
                    if advertised is not None and advertised > MAX_FILTER_LIST_BYTES:
                        raise UpdateError(
                            f"{url}: filter list exceeds {MAX_FILTER_LIST_BYTES} bytes"
                        )

            chunks = []
            total = 0
            while True:
                chunk = response.read(READ_CHUNK_BYTES)
                if not chunk:
                    break
                total += len(chunk)
                if total > MAX_FILTER_LIST_BYTES:
                    raise UpdateError(
                        f"{url}: filter list exceeds {MAX_FILTER_LIST_BYTES} bytes"
                    )
                chunks.append(chunk)
    except UpdateError:
        raise
    except (urllib.error.URLError, http.client.HTTPException, OSError, ValueError) as error:
        raise UpdateError(f"{url}: download failed: {error}") from error

    raw = b"".join(chunks)
    if not raw:
        raise UpdateError(f"{url}: filter list is empty")
    return raw


def fetch_filter_lists() -> list[tuple[str, str]]:
    downloaded: list[tuple[str, str]] = []
    for filename, url in FILTER_LISTS:
        raw = download_filter_list(url)
        text = validate_filter_list_bytes(raw, url)
        downloaded.append((filename, text))
    return downloaded


def read_text(path: Path) -> str:
    try:
        raw = path.read_bytes()
    except FileNotFoundError as error:
        raise UpdateError(f"missing required file: {path}") from error
    except OSError as error:
        raise UpdateError(f"could not read {path}: {error}") from error
    try:
        return raw.decode("utf-8")
    except UnicodeDecodeError as error:
        raise UpdateError(f"{path} is not valid UTF-8: {error}") from error


def bump_patch(version: str) -> str:
    match = re.fullmatch(r"(\d+)\.(\d+)\.(\d+)", version)
    if match is None:
        raise UpdateError(f"Cargo.toml version is not a plain SemVer triple: {version!r}")
    major, minor, patch = (int(part) for part in match.groups())
    return f"{major}.{minor}.{patch + 1}"


def replace_once(text: str, needle: str, replacement: str, label: str) -> str:
    if needle not in text:
        raise UpdateError(f"{label}: expected to find {needle!r}")
    return text.replace(needle, replacement, 1)


def plan_updates(
    root: Path,
    lists: Iterable[tuple[str, str]],
    today: datetime.date,
    skip_version_bump: bool,
) -> dict[Path, bytes]:
    root = Path(root)
    readme_path = root / "README.md"
    readme_original = read_text(readme_path)
    readme_updated = update_readme_marker(readme_original, today)
    updates: dict[Path, bytes] = {readme_path: readme_updated.encode("utf-8")}

    filters_dir = root / "assets" / "filters"
    provenance_lists = []
    url_by_name = dict(FILTER_LISTS)
    for filename, content in lists:
        encoded = content.encode("utf-8")
        updates[filters_dir / filename] = encoded
        provenance_lists.append(
            {
                "file": filename,
                "url": url_by_name.get(filename, ""),
                "sha256": hashlib.sha256(encoded).hexdigest(),
                "bytes": len(encoded),
            }
        )
    provenance = {
        "schema": 1,
        "fetched_at": today.isoformat(),
        "lists": provenance_lists,
    }
    updates[filters_dir / FILTER_PROVENANCE_FILENAME] = (
        json.dumps(provenance, indent=2, sort_keys=True) + "\n"
    ).encode("utf-8")

    if skip_version_bump:
        return updates

    cargo_path = root / "Cargo.toml"
    cargo_text = read_text(cargo_path)
    version_match = CARGO_VERSION_RE.search(cargo_text)
    if version_match is None:
        raise UpdateError(f"{cargo_path}: no package version line found")
    old_version = version_match.group(1)
    new_version = bump_patch(old_version)

    cargo_updated = (
        cargo_text[: version_match.start()]
        + f'version = "{new_version}"'
        + cargo_text[version_match.end() :]
    )
    updates[cargo_path] = cargo_updated.encode("utf-8")

    agents_path = root / "AGENTS.md"
    agents_text = read_text(agents_path)
    updates[agents_path] = replace_once(
        agents_text,
        f'version = "{old_version}"',
        f'version = "{new_version}"',
        str(agents_path),
    ).encode("utf-8")

    readme_bumped = replace_once(
        readme_updated,
        f"Current version: **{old_version}**",
        f"Current version: **{new_version}**",
        str(readme_path),
    )
    updates[readme_path] = readme_bumped.encode("utf-8")

    installer_path = root / "installer" / "kasumi-browser.nsi"
    installer_text = read_text(installer_path)
    updates[installer_path] = replace_once(
        installer_text,
        f'!define APPVERSION "{old_version}"',
        f'!define APPVERSION "{new_version}"',
        str(installer_path),
    ).encode("utf-8")

    lock_path = root / "Cargo.lock"
    lock_text = read_text(lock_path)
    lock_match = CARGO_LOCK_PACKAGE_RE.search(lock_text)
    if lock_match is None:
        raise UpdateError(f"{lock_path}: no kasumi-browser package entry found")
    if lock_match.group(2) != old_version:
        raise UpdateError(
            f"{lock_path}: kasumi-browser version {lock_match.group(2)!r} "
            f"does not match Cargo.toml version {old_version!r}"
        )
    lock_updated = (
        lock_text[: lock_match.start(2)]
        + new_version
        + lock_text[lock_match.end(2) :]
    )
    updates[lock_path] = lock_updated.encode("utf-8")

    notes_path = root / "RELEASE_NOTES.md"
    notes_text = read_text(notes_path)
    notes_heading = RELEASE_NOTES_HEADING_RE.search(notes_text)
    if notes_heading is None:
        raise UpdateError(f"{notes_path}: no version section heading found")
    newline = _line_ending(notes_text)
    section_lines = [
        f"## v{new_version} — Unreleased",
        "",
        "### Changed",
        "",
        "- Refreshed the bundled EasyList and EasyPrivacy adblock filter lists "
        f"(Last updated: {today.isoformat()}).",
        f"- Bumped the package, bundle, canonical spec, docs, and installer "
        f"default version from `{old_version}` to `{new_version}`.",
        "",
        "---",
        "",
        "",
    ]
    section = newline.join(section_lines)
    notes_updated = (
        notes_text[: notes_heading.start()]
        + section
        + notes_text[notes_heading.start() :]
    )
    updates[notes_path] = notes_updated.encode("utf-8")
    return updates


def restore_target(target: Path, original: Optional[bytes]) -> None:
    if original is None:
        target.unlink(missing_ok=True)
        return

    fd, temp_name = tempfile.mkstemp(
        prefix=f".{target.name}.rollback.",
        suffix=".tmp",
        dir=str(target.parent),
    )
    temp_path = Path(temp_name)
    try:
        with os.fdopen(fd, "wb") as handle:
            handle.write(original)
            handle.flush()
            os.fsync(handle.fileno())
        mode = target.stat().st_mode & 0o777 if target.exists() else 0o644
        os.chmod(temp_path, mode)
        os.replace(temp_path, target)
    except BaseException:
        try:
            os.unlink(temp_name)
        except OSError:
            pass
        raise


def commit_updates(root: Path, updates: dict[Path, bytes]) -> None:
    """Write every target via unique temp files and rename, rolling back on error."""
    staged: list[tuple[Path, Path]] = []
    pending_temps: list[Path] = []
    created_dirs: list[Path] = []
    backups: dict[Path, Optional[bytes]] = {}
    replaced: list[Path] = []
    try:
        for target, data in updates.items():
            parent = target.parent
            missing: list[Path] = []
            probe = parent
            while not probe.exists():
                missing.append(probe)
                if probe.parent == probe:
                    break
                probe = probe.parent
            if missing:
                parent.mkdir(parents=True, exist_ok=True)
                created_dirs.extend(missing)

            fd, temp_name = tempfile.mkstemp(
                prefix=f".{target.name}.",
                suffix=".tmp",
                dir=str(parent),
            )
            temp_path = Path(temp_name)
            pending_temps.append(temp_path)
            try:
                with os.fdopen(fd, "wb") as handle:
                    handle.write(data)
                    handle.flush()
                    os.fsync(handle.fileno())
                mode = (
                    target.stat().st_mode & 0o777 if target.exists() else 0o644
                )
                os.chmod(temp_path, mode)
            except BaseException:
                try:
                    os.unlink(temp_name)
                except OSError:
                    pass
                if temp_path in pending_temps:
                    pending_temps.remove(temp_path)
                raise
            staged.append((target, temp_path))

        for target, _ in staged:
            if target.exists():
                backups[target] = target.read_bytes()
            else:
                backups[target] = None

        for target, temp_path in staged:
            os.replace(temp_path, target)
            if temp_path in pending_temps:
                pending_temps.remove(temp_path)
            replaced.append(target)
    except BaseException as primary_error:
        rollback_errors: list[str] = []
        for temp_path in pending_temps:
            try:
                temp_path.unlink()
            except FileNotFoundError:
                pass
            except OSError as error:
                rollback_errors.append(
                    f"could not remove temporary file {temp_path}: {error}"
                )
        for target in reversed(replaced):
            original = backups.get(target)
            try:
                restore_target(target, original)
            except BaseException as error:
                rollback_errors.append(f"could not restore {target}: {error}")
        for directory in created_dirs:
            try:
                directory.rmdir()
            except OSError:
                pass
        if rollback_errors:
            raise UpdateError(
                f"update failed ({type(primary_error).__name__}: {primary_error}); "
                f"rollback failed: {'; '.join(rollback_errors)}"
            ) from primary_error
        raise


def run(
    *,
    root: Path,
    check: bool = False,
    force: bool = False,
    skip_version_bump: bool = False,
    today: Optional[datetime.date] = None,
) -> int:
    root = Path(root)
    current = today or today_utc()
    readme_path = root / "README.md"
    readme_text = read_text(readme_path)
    fresh = is_readme_date_fresh(readme_text, current)
    marker = parse_marker_date(readme_text)

    if check:
        if fresh:
            print(f"Filter lists are fresh (Last updated: {marker.isoformat()}).")
            return 0
        if marker is None:
            print("Filter lists date is missing or invalid; update needed.")
        elif marker > current:
            print(
                f"Filter lists date {marker.isoformat()} is in the future; update needed."
            )
        else:
            print(
                f"Filter lists are stale (Last updated: {marker.isoformat()}); update needed."
            )
        return 1

    if fresh and not force:
        print(f"Filter lists are fresh (Last updated: {marker.isoformat()}); nothing to do.")
        return 0

    lists = fetch_filter_lists()
    updates = plan_updates(root, lists, current, skip_version_bump)
    commit_updates(root, updates)

    message = f"Updated EasyList and EasyPrivacy (Last updated: {current.isoformat()})"
    if not skip_version_bump:
        cargo_text = read_text(root / "Cargo.toml")
        version_match = CARGO_VERSION_RE.search(cargo_text)
        if version_match is not None:
            message += f"; version bumped to {version_match.group(1)}"
    print(message + ".")
    return 0


def parse_args(argv: Optional[list[str]] = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Refresh vendored Easylist/EasyPrivacy filter lists when the README date is stale."
    )
    parser.add_argument(
        "--root",
        type=Path,
        default=SCRIPT_ROOT,
        help="repository root containing README.md (default: repository root)",
    )
    parser.add_argument(
        "--check",
        action="store_true",
        help="only check freshness; exit 0 when fresh, 1 when stale, without network access",
    )
    parser.add_argument(
        "--force",
        action="store_true",
        help="refresh lists and README date even when the date is still fresh",
    )
    parser.add_argument(
        "--skip-version-bump",
        action="store_true",
        help="do not bump the patch version or update version/release-note files",
    )
    return parser.parse_args(argv)


def main(argv: Optional[list[str]] = None) -> int:
    args = parse_args(argv)
    try:
        return run(
            root=args.root,
            check=args.check,
            force=args.force,
            skip_version_bump=args.skip_version_bump,
        )
    except UpdateError as error:
        print(f"error: {error}", file=sys.stderr)
        return 1
    except (OSError, UnicodeDecodeError) as error:
        print(f"error: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
