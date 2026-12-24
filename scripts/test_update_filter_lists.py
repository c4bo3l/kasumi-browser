#!/usr/bin/env python3
"""Unit tests for scripts/update-filter-lists.py (stdlib only)."""

from __future__ import annotations

import contextlib
import datetime
import importlib.util
import io
import os
import tempfile
import unittest
from pathlib import Path
from unittest import mock

SCRIPT_PATH = Path(__file__).resolve().with_name("update-filter-lists.py")
SPEC = importlib.util.spec_from_file_location("update_filter_lists", SCRIPT_PATH)
assert SPEC is not None and SPEC.loader is not None
updater = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(updater)

TODAY = datetime.date(2026, 12, 18)
EASYLIST_URL = "https://easylist.to/easylist/easylist.txt"
EASYPRIVACY_URL = "https://easylist.to/easylist/easyprivacy.txt"
VALID_EASYLIST = (
    "[Adblock Plus 2.0]\n"
    "! Title: EasyList\n"
    "! Checksum: test\n"
    "||ads.example^\n"
    "@@||allowed.example^\n"
)
VALID_EASYPRIVACY = (
    "[Adblock Plus 2.0]\n"
    "! Title: EasyPrivacy\n"
    "||tracker.example^\n"
    "##.sponsored\n"
)


def valid_downloader():
    mapping = {
        EASYLIST_URL: VALID_EASYLIST.encode("utf-8"),
        EASYPRIVACY_URL: VALID_EASYPRIVACY.encode("utf-8"),
    }

    def download(url: str) -> bytes:
        return mapping[url]

    return download


def readme_text(marker_date: datetime.date | None) -> str:
    marker = (
        f"Last updated: **{marker_date.isoformat()}**\n\n"
        if marker_date is not None
        else ""
    )
    return (
        "# Kasumi Browser\n"
        "\n"
        "Repository: [github.com/c4bo3l/kasumi-browser](https://github.com/c4bo3l/kasumi-browser) · "
        "[Roadmap](ROADMAP.md)\n"
        "\n"
        "Current version: **0.21.0**.\n"
        "\n"
        "## Adblock filter lists\n"
        "\n"
        f"{marker}"
        "Built-in fallback rules work out of the box.\n"
        "\n"
        "Runtime auto-update is future work.\n"
    )


def make_repo(
    root: Path,
    *,
    marker_date: datetime.date | None,
    create_filters: bool = False,
    old_filter_bytes: bytes = b"old-list\n",
) -> None:
    root.mkdir(parents=True, exist_ok=True)
    (root / "README.md").write_bytes(readme_text(marker_date).encode("utf-8"))
    (root / "ROADMAP.md").write_bytes(b"# Roadmap\n\nUser roadmap work in progress.\n")
    (root / "Cargo.toml").write_bytes(
        (
            "[package]\n"
            'name = "kasumi-browser"\n'
            'version = "0.21.0"\n'
            'edition = "2021"\n'
            "\n"
            "[dependencies]\n"
            'serde = "1"\n'
        ).encode("utf-8")
    )
    (root / "AGENTS.md").write_bytes(
        (
            "# Spec\n"
            "\n"
            "```toml\n"
            "[package]\n"
            'name = "kasumi-browser"\n'
            'version = "0.21.0"\n'
            "```\n"
        ).encode("utf-8")
    )
    (root / "RELEASE_NOTES.md").write_bytes(
        (
            "# Kasumi Browser Release Notes\n"
            "\n"
            "---\n"
            "\n"
            "## v0.21.0 — Unreleased\n"
            "\n"
            "- Existing notes.\n"
        ).encode("utf-8")
    )
    installer = root / "installer"
    installer.mkdir()
    (installer / "kasumi-browser.nsi").write_bytes(
        (
            "!ifndef APPVERSION\n"
            '  !define APPVERSION "0.21.0"\n'
            "!endif\n"
        ).encode("utf-8")
    )
    (root / "Cargo.lock").write_bytes(
        (
            "version = 4\n"
            "\n"
            "[[package]]\n"
            'name = "kasumi-browser"\n'
            'version = "0.21.0"\n'
            "dependencies = []\n"
        ).encode("utf-8")
    )
    if create_filters:
        filters = root / "assets" / "filters"
        filters.mkdir(parents=True)
        (filters / "easylist.txt").write_bytes(old_filter_bytes)
        (filters / "easyprivacy.txt").write_bytes(old_filter_bytes)


def snapshot(root: Path) -> dict[str, bytes]:
    return {
        str(path.relative_to(root)): path.read_bytes()
        for path in sorted(root.rglob("*"))
        if path.is_file()
    }


def snapshot_paths(root: Path) -> set[str]:
    return {str(path.relative_to(root)) for path in root.rglob("*")}


class FakeResponse:
    def __init__(
        self,
        body: bytes = b"",
        *,
        status: int = 200,
        url: str = EASYLIST_URL,
        headers: dict[str, str] | None = None,
        chunks: list[bytes] | None = None,
    ) -> None:
        self.body = body
        self.status = status
        self.url = url
        self.headers = headers or {}
        self.chunks = list(chunks) if chunks is not None else None
        self._offset = 0

    def __enter__(self) -> "FakeResponse":
        return self

    def __exit__(self, *args) -> bool:
        return False

    def geturl(self) -> str:
        return self.url

    def getcode(self) -> int:
        return self.status

    def read(self, size: int = -1) -> bytes:
        if self.chunks is not None:
            if not self.chunks:
                return b""
            return self.chunks.pop(0)
        if size is None or size < 0:
            data = self.body[self._offset :]
            self._offset = len(self.body)
            return data
        data = self.body[self._offset : self._offset + size]
        self._offset += len(data)
        return data


class MarkerTests(unittest.TestCase):
    def test_parse_marker_date(self) -> None:
        self.assertEqual(updater.parse_marker_date("Last updated: **2026-12-18**\n"), TODAY)
        self.assertIsNone(updater.parse_marker_date("no marker here\n"))
        self.assertIsNone(updater.parse_marker_date("Last updated: **not-a-date**\n"))
        self.assertIsNone(updater.parse_marker_date("Last updated: **2026-02-30**\n"))
        self.assertIsNone(updater.parse_marker_date("Last updated: **2026-1-1**\n"))

    def test_freshness_boundaries_and_anomalies(self) -> None:
        self.assertTrue(updater.is_readme_date_fresh(readme_text(TODAY), TODAY))
        self.assertTrue(
            updater.is_readme_date_fresh(readme_text(TODAY - datetime.timedelta(days=29)), TODAY)
        )
        self.assertFalse(
            updater.is_readme_date_fresh(readme_text(TODAY - datetime.timedelta(days=30)), TODAY)
        )
        self.assertFalse(updater.is_readme_date_fresh(readme_text(None), TODAY))
        self.assertFalse(updater.is_readme_date_fresh(readme_text(TODAY + datetime.timedelta(days=1)), TODAY))
        self.assertFalse(
            updater.is_readme_date_fresh("Last updated: **2026-99-99**\n", TODAY)
        )

    def test_update_marker_rewrites_only_marker_line(self) -> None:
        original = readme_text(datetime.date(2026, 1, 2))
        updated = updater.update_readme_marker(original, TODAY)
        self.assertEqual(updated, original.replace("2026-01-02", "2026-12-18"))
        self.assertEqual(original.count("Last updated: **2026-01-02**"), 1)

    def test_missing_marker_is_inserted_under_adblock_heading(self) -> None:
        original = readme_text(None)
        updated = updater.update_readme_marker(original, TODAY)
        self.assertIn(
            f"## Adblock filter lists\n\nLast updated: **{TODAY.isoformat()}**\n\nBuilt-in",
            updated,
        )
        self.assertEqual(updater.parse_marker_date(updated), TODAY)

    def test_unparseable_marker_is_replaced(self) -> None:
        original = "# Notes\n\nLast updated: **bad-date**\n\nOther text.\n"
        updated = updater.update_readme_marker(original, TODAY)
        self.assertEqual(updated, f"# Notes\n\nLast updated: **{TODAY.isoformat()}**\n\nOther text.\n")


class ValidationTests(unittest.TestCase):
    def test_valid_list(self) -> None:
        self.assertEqual(
            updater.validate_filter_list_bytes(VALID_EASYLIST.encode("utf-8"), "test"),
            VALID_EASYLIST,
        )

    def test_invalid_bodies_are_rejected(self) -> None:
        cases = {
            "empty": b"",
            "whitespace": b"  \n\r\n",
            "invalid utf8": b"||ads.example^\xff\n",
            "html": b"<html><body>error</body></html>",
            "doctype": b"  <!DOCTYPE html><html></html>",
            "header and comments only": b"[Adblock Plus 2.0]\n! Title: nope\n! comment\n\n",
        }
        for name, raw in cases.items():
            with self.subTest(name=name):
                with self.assertRaises(updater.UpdateError):
                    updater.validate_filter_list_bytes(raw, "test")

    def test_oversized_list_is_rejected(self) -> None:
        with mock.patch.object(updater, "MAX_FILTER_LIST_BYTES", 8):
            with self.assertRaises(updater.UpdateError):
                updater.validate_filter_list_bytes(b"123456789", "test")


class DownloadTests(unittest.TestCase):
    def test_refuses_non_https_url_without_network(self) -> None:
        with mock.patch.object(updater, "open_url") as open_url:
            with self.assertRaises(updater.UpdateError):
                updater.download_filter_list("http://easylist.to/easylist/easylist.txt")
            open_url.assert_not_called()

    def test_redirect_handler_refuses_non_https_target(self) -> None:
        handler = updater.HttpsOnlyRedirectHandler()
        with self.assertRaises(updater.UpdateError):
            handler.redirect_request(
                None,
                None,
                302,
                "Found",
                {},
                "http://easylist.to/easylist/easylist.txt",
            )

    def test_rejects_non_200_status(self) -> None:
        response = FakeResponse(b"||ads.example^\n", status=404)
        with mock.patch.object(updater, "open_url", return_value=response):
            with self.assertRaises(updater.UpdateError):
                updater.download_filter_list(EASYLIST_URL)

    def test_rejects_non_https_redirect(self) -> None:
        response = FakeResponse(
            b"||ads.example^\n",
            url="http://easylist.to/easylist/easylist.txt",
        )
        with mock.patch.object(updater, "open_url", return_value=response):
            with self.assertRaises(updater.UpdateError):
                updater.download_filter_list(EASYLIST_URL)

    def test_rejects_advertised_oversize_content_length(self) -> None:
        response = FakeResponse(
            b"||ads.example^\n",
            headers={"Content-Length": "9"},
        )
        with mock.patch.object(updater, "MAX_FILTER_LIST_BYTES", 8):
            with mock.patch.object(updater, "open_url", return_value=response):
                with self.assertRaises(updater.UpdateError):
                    updater.download_filter_list(EASYLIST_URL)

    def test_rejects_streamed_oversize_body(self) -> None:
        response = FakeResponse(
            status=200,
            chunks=[b"12345", b"67890"],
        )
        with mock.patch.object(updater, "MAX_FILTER_LIST_BYTES", 8):
            with mock.patch.object(updater, "open_url", return_value=response):
                with self.assertRaises(updater.UpdateError):
                    updater.download_filter_list(EASYLIST_URL)

    def test_rejects_empty_response_and_network_errors(self) -> None:
        with mock.patch.object(updater, "open_url", return_value=FakeResponse(b"")):
            with self.assertRaises(updater.UpdateError):
                updater.download_filter_list(EASYLIST_URL)
        with mock.patch.object(
            updater,
            "open_url",
            side_effect=updater.urllib.error.URLError("offline"),
        ):
            with self.assertRaises(updater.UpdateError):
                updater.download_filter_list(EASYLIST_URL)
        with mock.patch.object(
            updater,
            "open_url",
            side_effect=updater.http.client.HTTPException("malformed response"),
        ):
            with self.assertRaises(updater.UpdateError):
                updater.download_filter_list(EASYLIST_URL)
        with mock.patch.object(
            updater,
            "open_url",
            side_effect=updater.http.client.IncompleteRead(b"partial"),
        ):
            with self.assertRaises(updater.UpdateError):
                updater.download_filter_list(EASYLIST_URL)

    def test_returns_valid_bytes(self) -> None:
        response = FakeResponse(b"[Adblock Plus 2.0]\n||ads.example^\n")
        with mock.patch.object(updater, "open_url", return_value=response):
            data = updater.download_filter_list(EASYLIST_URL)
        self.assertEqual(data, b"[Adblock Plus 2.0]\n||ads.example^\n")


class UpdateFlowTests(unittest.TestCase):
    def test_fresh_date_skips_network_and_changes_nothing(self) -> None:
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            make_repo(root, marker_date=TODAY - datetime.timedelta(days=29))
            before = snapshot(root)
            paths_before = snapshot_paths(root)
            with mock.patch.object(
                updater, "download_filter_list", side_effect=AssertionError("network called")
            ):
                self.assertEqual(updater.run(root=root, today=TODAY), 0)
                self.assertEqual(updater.run(root=root, check=True, today=TODAY), 0)
            self.assertEqual(snapshot(root), before)
            self.assertEqual(snapshot_paths(root), paths_before)

    def test_cli_check_fresh_and_stale(self) -> None:
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            make_repo(root, marker_date=TODAY - datetime.timedelta(days=29))
            before = snapshot(root)
            with mock.patch.object(updater, "today_utc", return_value=TODAY):
                with mock.patch.object(
                    updater, "download_filter_list", side_effect=AssertionError("network called")
                ):
                    self.assertEqual(updater.main(["--root", str(root), "--check"]), 0)
            self.assertEqual(snapshot(root), before)

        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            make_repo(root, marker_date=TODAY - datetime.timedelta(days=30))
            before = snapshot(root)
            with mock.patch.object(updater, "today_utc", return_value=TODAY):
                with mock.patch.object(
                    updater, "download_filter_list", side_effect=AssertionError("network called")
                ):
                    self.assertEqual(updater.main(["--root", str(root), "--check"]), 1)
            self.assertEqual(snapshot(root), before)

    def test_anomalous_dates_are_treated_as_stale_by_check(self) -> None:
        cases = {
            "missing": readme_text(None),
            "unparseable": "Last updated: **oops**\n",
            "future": readme_text(TODAY + datetime.timedelta(days=2)),
        }
        for name, readme in cases.items():
            with self.subTest(name=name), tempfile.TemporaryDirectory() as temp:
                root = Path(temp)
                make_repo(root, marker_date=None)
                (root / "README.md").write_bytes(readme.encode("utf-8"))
                before = snapshot(root)
                with mock.patch.object(updater, "today_utc", return_value=TODAY):
                    with mock.patch.object(
                        updater, "download_filter_list", side_effect=AssertionError("network called")
                    ):
                        self.assertEqual(updater.main(["--root", str(root), "--check"]), 1)
                self.assertEqual(snapshot(root), before)

    def test_stale_update_refreshes_lists_readme_and_patch_version(self) -> None:
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            make_repo(
                root,
                marker_date=TODAY - datetime.timedelta(days=30),
                create_filters=True,
                old_filter_bytes=b"stale old list\n",
            )
            with mock.patch.object(updater, "download_filter_list", side_effect=valid_downloader()):
                self.assertEqual(updater.run(root=root, today=TODAY), 0)

            self.assertEqual(
                (root / "assets" / "filters" / "easylist.txt").read_bytes(),
                VALID_EASYLIST.encode("utf-8"),
            )
            self.assertEqual(
                (root / "assets" / "filters" / "easyprivacy.txt").read_bytes(),
                VALID_EASYPRIVACY.encode("utf-8"),
            )
            readme = (root / "README.md").read_text(encoding="utf-8")
            self.assertIn(f"Last updated: **{TODAY.isoformat()}**", readme)
            self.assertIn("Current version: **0.21.1**", readme)
            self.assertIn("[Roadmap](ROADMAP.md)", readme)
            self.assertNotIn("\n## Roadmap\n", readme)
            self.assertIn('version = "0.21.1"', (root / "Cargo.toml").read_text(encoding="utf-8"))
            self.assertIn('version = "0.21.1"', (root / "AGENTS.md").read_text(encoding="utf-8"))
            self.assertIn(
                '!define APPVERSION "0.21.1"',
                (root / "installer" / "kasumi-browser.nsi").read_text(encoding="utf-8"),
            )
            self.assertIn(
                'name = "kasumi-browser"\nversion = "0.21.1"',
                (root / "Cargo.lock").read_text(encoding="utf-8"),
            )
            notes = (root / "RELEASE_NOTES.md").read_text(encoding="utf-8")
            self.assertIn("## v0.21.1 — Unreleased", notes)
            self.assertIn("## v0.21.0 — Unreleased", notes)
            self.assertLess(notes.index("## v0.21.1"), notes.index("## v0.21.0"))
            self.assertEqual(
                (root / "ROADMAP.md").read_bytes(),
                b"# Roadmap\n\nUser roadmap work in progress.\n",
            )
            self.assertFalse(list(root.rglob("*.tmp")))

            after_update = snapshot(root)
            with mock.patch.object(updater, "today_utc", return_value=TODAY):
                with mock.patch.object(
                    updater, "download_filter_list", side_effect=AssertionError("network called")
                ):
                    self.assertEqual(updater.main(["--root", str(root)]), 0)
            self.assertEqual(snapshot(root), after_update)

    def test_stale_update_inserts_missing_marker_and_bumps_version(self) -> None:
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            make_repo(root, marker_date=None)
            with mock.patch.object(updater, "download_filter_list", side_effect=valid_downloader()):
                self.assertEqual(updater.run(root=root, today=TODAY), 0)
            readme = (root / "README.md").read_text(encoding="utf-8")
            self.assertIn(f"Last updated: **{TODAY.isoformat()}**", readme)
            self.assertIn("Current version: **0.21.1**", readme)
            self.assertTrue((root / "assets" / "filters" / "easylist.txt").is_file())

    def test_force_skip_version_bump_refreshes_lists_and_date_only(self) -> None:
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            make_repo(root, marker_date=TODAY - datetime.timedelta(days=5))
            version_files = [
                root / "Cargo.toml",
                root / "AGENTS.md",
                root / "RELEASE_NOTES.md",
                root / "installer" / "kasumi-browser.nsi",
                root / "Cargo.lock",
            ]
            versions_before = {path: path.read_bytes() for path in version_files}
            with mock.patch.object(updater, "download_filter_list", side_effect=valid_downloader()):
                self.assertEqual(
                    updater.run(root=root, force=True, skip_version_bump=True, today=TODAY),
                    0,
                )
            self.assertEqual(
                (root / "assets" / "filters" / "easylist.txt").read_bytes(),
                VALID_EASYLIST.encode("utf-8"),
            )
            self.assertEqual(
                (root / "assets" / "filters" / "easyprivacy.txt").read_bytes(),
                VALID_EASYPRIVACY.encode("utf-8"),
            )
            readme = (root / "README.md").read_text(encoding="utf-8")
            self.assertIn(f"Last updated: **{TODAY.isoformat()}**", readme)
            self.assertIn("Current version: **0.21.0**", readme)
            for path, content in versions_before.items():
                self.assertEqual(path.read_bytes(), content, str(path))

    def test_initial_vendoring_with_force_and_skip_version_bump(self) -> None:
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            make_repo(root, marker_date=None)
            versions = {
                path: path.read_bytes()
                for path in (
                    root / "Cargo.toml",
                    root / "AGENTS.md",
                    root / "RELEASE_NOTES.md",
                    root / "installer" / "kasumi-browser.nsi",
                    root / "Cargo.lock",
                )
            }
            with mock.patch.object(updater, "download_filter_list", side_effect=valid_downloader()):
                self.assertEqual(
                    updater.run(root=root, force=True, skip_version_bump=True, today=TODAY),
                    0,
                )
            filters = root / "assets" / "filters"
            self.assertEqual(
                (filters / "easylist.txt").read_bytes(), VALID_EASYLIST.encode("utf-8")
            )
            self.assertEqual(
                (filters / "easyprivacy.txt").read_bytes(), VALID_EASYPRIVACY.encode("utf-8")
            )
            readme = (root / "README.md").read_text(encoding="utf-8")
            self.assertIn(f"Last updated: **{TODAY.isoformat()}**", readme)
            for path, content in versions.items():
                self.assertEqual(path.read_bytes(), content, str(path))

    def test_bad_download_leaves_every_file_untouched(self) -> None:
        bad_bodies = {
            "empty": b"",
            "html": b"<html><body>blocked</body></html>",
            "doctype": b"<!DOCTYPE html><html></html>",
            "invalid utf8": b"||ads.example^\xff\n",
            "no rules": b"[Adblock Plus 2.0]\n! comment only\n\n",
        }
        for name, bad_body in bad_bodies.items():
            with self.subTest(name=name), tempfile.TemporaryDirectory() as temp:
                root = Path(temp)
                make_repo(
                    root,
                    marker_date=TODAY - datetime.timedelta(days=60),
                    create_filters=True,
                    old_filter_bytes=b"old list remains\n",
                )
                before = snapshot(root)
                paths_before = snapshot_paths(root)
                responses = iter([VALID_EASYLIST.encode("utf-8"), bad_body])

                def download(url: str) -> bytes:
                    return next(responses)

                stderr = io.StringIO()
                with mock.patch.object(updater, "today_utc", return_value=TODAY):
                    with mock.patch.object(updater, "download_filter_list", side_effect=download):
                        with contextlib.redirect_stderr(stderr):
                            code = updater.main(["--root", str(root)])
                self.assertNotEqual(code, 0)
                self.assertIn("error:", stderr.getvalue().lower())
                self.assertEqual(snapshot(root), before)
                self.assertEqual(snapshot_paths(root), paths_before)

    def test_first_download_error_leaves_new_repo_untouched(self) -> None:
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            make_repo(root, marker_date=TODAY - datetime.timedelta(days=60))
            before = snapshot(root)
            paths_before = snapshot_paths(root)
            stderr = io.StringIO()
            with mock.patch.object(updater, "today_utc", return_value=TODAY):
                with mock.patch.object(
                    updater,
                    "download_filter_list",
                    side_effect=updater.UpdateError("network down"),
                ):
                    with contextlib.redirect_stderr(stderr):
                        code = updater.main(["--root", str(root)])
            self.assertNotEqual(code, 0)
            self.assertIn("network down", stderr.getvalue())
            self.assertEqual(snapshot(root), before)
            self.assertEqual(snapshot_paths(root), paths_before)
            self.assertFalse((root / "assets").exists())

    def test_version_update_errors_abort_before_writing(self) -> None:
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            make_repo(root, marker_date=TODAY - datetime.timedelta(days=60))
            (root / "AGENTS.md").write_bytes(b"# Spec without canonical version\n")
            before = snapshot(root)
            paths_before = snapshot_paths(root)
            stderr = io.StringIO()
            with mock.patch.object(updater, "today_utc", return_value=TODAY):
                with mock.patch.object(
                    updater, "download_filter_list", side_effect=valid_downloader()
                ):
                    with contextlib.redirect_stderr(stderr):
                        code = updater.main(["--root", str(root)])
            self.assertNotEqual(code, 0)
            self.assertIn("error:", stderr.getvalue().lower())
            self.assertEqual(snapshot(root), before)
            self.assertEqual(snapshot_paths(root), paths_before)

    def test_lockfile_version_mismatch_aborts_before_writing(self) -> None:
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            make_repo(root, marker_date=TODAY - datetime.timedelta(days=60))
            lock = root / "Cargo.lock"
            lock.write_bytes(lock.read_bytes().replace(b'version = "0.21.0"', b'version = "9.9.9"'))
            before = snapshot(root)
            with mock.patch.object(updater, "download_filter_list", side_effect=valid_downloader()):
                with self.assertRaises(updater.UpdateError):
                    updater.run(root=root, today=TODAY)
            self.assertEqual(snapshot(root), before)

    def test_rename_failure_rolls_back_replaced_files(self) -> None:
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            make_repo(
                root,
                marker_date=TODAY - datetime.timedelta(days=60),
                create_filters=True,
                old_filter_bytes=b"old list remains\n",
            )
            before = snapshot(root)
            paths_before = snapshot_paths(root)
            real_replace = os.replace
            call_count = {"count": 0}

            def failing_replace(src, dst):
                call_count["count"] += 1
                if call_count["count"] == 2:
                    raise OSError("simulated rename failure")
                return real_replace(src, dst)

            with mock.patch.object(updater, "download_filter_list", side_effect=valid_downloader()):
                with mock.patch.object(updater.os, "replace", side_effect=failing_replace):
                    with self.assertRaises(OSError):
                        updater.run(root=root, today=TODAY)
            self.assertEqual(snapshot(root), before)
            self.assertEqual(snapshot_paths(root), paths_before)

    def test_rollback_failure_is_surfaced(self) -> None:
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            make_repo(
                root,
                marker_date=TODAY - datetime.timedelta(days=60),
                create_filters=True,
                old_filter_bytes=b"old list remains\n",
            )
            real_replace = os.replace
            call_count = {"count": 0}

            def failing_replace(src, dst):
                call_count["count"] += 1
                if call_count["count"] in (2, 3):
                    raise OSError(f"simulated failure {call_count['count']}")
                return real_replace(src, dst)

            with mock.patch.object(updater, "download_filter_list", side_effect=valid_downloader()):
                with mock.patch.object(updater.os, "replace", side_effect=failing_replace):
                    with self.assertRaises(updater.UpdateError) as context:
                        updater.run(root=root, today=TODAY)
            message = str(context.exception)
            self.assertIn("rollback failed", message)
            self.assertIn("could not restore", message)
            self.assertIn(str(root / "README.md"), message)
            self.assertFalse(list(root.rglob("*.tmp")))


class RepositoryTests(unittest.TestCase):
    def test_vendored_lists_and_readme_marker(self) -> None:
        repo = SCRIPT_PATH.parent.parent
        for filename, _ in updater.FILTER_LISTS:
            path = repo / "assets" / "filters" / filename
            self.assertTrue(path.is_file(), str(path))
            raw = path.read_bytes()
            self.assertGreater(len(raw), 0)
            updater.validate_filter_list_bytes(raw, str(path))
        readme = (repo / "README.md").read_text(encoding="utf-8")
        self.assertIsNotNone(updater.parse_marker_date(readme))

    def test_monthly_workflow_wires_schedule_and_pr(self) -> None:
        repo = SCRIPT_PATH.parent.parent
        workflow = (repo / ".github" / "workflows" / "filter-lists.yml").read_text(
            encoding="utf-8"
        )
        self.assertIn("cron: '0 6 1 * *'", workflow)
        self.assertIn("workflow_dispatch:", workflow)
        self.assertIn("contents: write", workflow)
        self.assertIn("pull-requests: write", workflow)
        self.assertIn("python3 scripts/update-filter-lists.py", workflow)
        self.assertIn("python3 scripts/verify-filter-list-provenance.py", workflow)
        self.assertIn(
            "python3 -m unittest discover -s scripts -p 'test_update_filter_lists.py' -v",
            workflow,
        )
        self.assertIn("peter-evans/create-pull-request@", workflow)
        self.assertIn("branch: chore/update-adblock-filter-lists", workflow)
        self.assertIn("base: main", workflow)
        self.assertIn("if: success()", workflow)
        for path in (
            "assets/filters/easylist.txt",
            "assets/filters/easyprivacy.txt",
            "README.md",
            "Cargo.toml",
            "Cargo.lock",
            "AGENTS.md",
            "RELEASE_NOTES.md",
            "installer/kasumi-browser.nsi",
        ):
            self.assertIn(path, workflow)

        # Validation must execute after the updater and before the PR
        # create/update step so a failure blocks PR creation/update.
        update_pos = workflow.index("python3 scripts/update-filter-lists.py")
        provenance_pos = workflow.index("scripts/verify-filter-list-provenance.py", update_pos)
        test_pos = workflow.index(
            "python3 -m unittest discover -s scripts -p 'test_update_filter_lists.py' -v",
            update_pos,
        )
        pr_pos = workflow.index("peter-evans/create-pull-request@", update_pos)
        self.assertLess(update_pos, provenance_pos)
        self.assertLess(update_pos, test_pos)
        self.assertLess(provenance_pos, pr_pos)
        self.assertLess(test_pos, pr_pos)


class HardeningTests(unittest.TestCase):
    def test_vendored_provenance_matches_files_and_verifier_script_passes(self) -> None:
        import hashlib
        import json
        import subprocess
        import sys

        repo = SCRIPT_PATH.parent.parent
        provenance = json.loads(
            (repo / "assets/filters/provenance.json").read_text(encoding="utf-8")
        )
        self.assertEqual(provenance.get("schema"), 1)
        by_name = {entry["file"]: entry for entry in provenance["lists"]}
        self.assertEqual(set(by_name), {"easylist.txt", "easyprivacy.txt"})
        for name, entry in by_name.items():
            raw = (repo / "assets/filters" / name).read_bytes()
            self.assertEqual(entry["sha256"], hashlib.sha256(raw).hexdigest())
            self.assertTrue(entry["url"].startswith("https://"))

        verifier = repo / "scripts" / "verify-filter-list-provenance.py"
        result = subprocess.run(
            [sys.executable, str(verifier)],
            cwd=repo,
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("Filter-list provenance verified", result.stdout)
        if os.name == "posix":
            self.assertTrue(os.access(verifier, os.X_OK), "provenance verifier must be executable")

    def test_provenance_verifier_refuses_mutated_filter_lists(self) -> None:
        import shutil
        import subprocess
        import sys

        repo = SCRIPT_PATH.parent.parent
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            scripts = root / "scripts"
            filters = root / "assets" / "filters"
            scripts.mkdir(parents=True)
            filters.mkdir(parents=True)
            verifier = scripts / "verify-filter-list-provenance.py"
            shutil.copy2(repo / "scripts" / "verify-filter-list-provenance.py", verifier)
            for source in (repo / "assets" / "filters").iterdir():
                if source.is_file() and not source.is_symlink():
                    shutil.copy2(source, filters / source.name)
            mutated = filters / "easylist.txt"
            mutated.write_bytes(mutated.read_bytes() + b"||mutated.example^\n")
            result = subprocess.run(
                [sys.executable, str(verifier)],
                cwd=root,
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("does not match provenance", result.stderr)

    def test_workflows_pin_actions_and_use_scoped_token(self) -> None:
        import re

        repo = SCRIPT_PATH.parent.parent
        for workflow in ("pr.yml", "filter-lists.yml"):
            text = (repo / ".github/workflows" / workflow).read_text(encoding="utf-8")
            for line in text.splitlines():
                if "uses:" in line:
                    self.assertRegex(line, r"@[0-9a-f]{40}\b")
        filters = (repo / ".github/workflows/filter-lists.yml").read_text(encoding="utf-8")
        self.assertNotIn("FILTER_UPDATE_TOKEN", filters)
        self.assertNotIn("secrets.PAT", filters)
        self.assertIn("persist-credentials: false", filters)
        self.assertIn("verify-filter-list-provenance.py", filters)
        pr = (repo / ".github/workflows/pr.yml").read_text(encoding="utf-8")
        self.assertIn("workflow_dispatch:", pr)
        self.assertIn("test_verify_cef_runtime.py", pr)
        self.assertIn(
            "group: pr-${{ github.event.pull_request.number || github.run_id }}",
            pr,
        )

    def test_monthly_workflow_documents_scoped_token_check_limitation(self) -> None:
        repo = SCRIPT_PATH.parent.parent
        filters = (repo / ".github/workflows/filter-lists.yml").read_text(encoding="utf-8")
        # Keep the scoped workflow token, never a PAT.
        self.assertIn("token: ${{ secrets.GITHUB_TOKEN }}", filters)
        self.assertNotIn("FILTER_UPDATE_TOKEN", filters)
        # Document that GITHUB_TOKEN-created PRs do not trigger pull_request
        # workflows and name the manual dispatch/merge path.
        self.assertIn("GitHub suppresses `pull_request` workflow runs", filters)
        self.assertIn("do not trigger", filters)
        self.assertIn("`workflow_dispatch`", filters)
        self.assertIn("dispatch/merge path", filters)
        self.assertIn("GITHUB_STEP_SUMMARY", filters)
        # The validation gate is ordered before the PR step and the PR step
        # only runs on success.
        validation_pos = filters.index("Validate filter lists before PR update")
        pr_pos = filters.index("Create or update pull request")
        self.assertLess(validation_pos, pr_pos)
        pr_block = filters[pr_pos:]
        self.assertIn("if: success()", pr_block.split("uses:", 1)[0])
        document_pos = filters.index("Document scoped-token check limitation")
        self.assertIn("if: success()", filters[document_pos : document_pos + 400])

    def test_cef_manifest_covers_all_staged_platforms(self) -> None:
        repo = SCRIPT_PATH.parent.parent
        lines = (repo / "assets/cef-runtime.sha256").read_text(encoding="utf-8").splitlines()
        platforms = {line.split("|", 1)[0] for line in lines if line and not line.startswith("#")}
        self.assertEqual(platforms, {"macos-x86_64", "windows-x86_64", "linux-x86_64"})
        self.assertTrue((repo / "scripts/verify-cef-runtime.py").is_file())

        macos_paths = {
            line.split("|", 2)[2]
            for line in lines
            if line.startswith("macos-x86_64|")
        }
        self.assertGreaterEqual(len(macos_paths), 233)
        for required in (
            "Chromium Embedded Framework",
            "Libraries/libcef_sandbox.dylib",
            "Libraries/vk_swiftshader_icd.json",
            "Resources/Info.plist",
            "Resources/icudtl.dat",
            "Resources/gpu_shader_cache.bin",
            "Resources/webui_code_cache.x86_64.pak",
            "Resources/en.lproj/locale.pak",
            "Resources/en_GB_FEMININE.lproj/locale.pak",
        ):
            self.assertIn(required, macos_paths)


if __name__ == "__main__":
    unittest.main()
