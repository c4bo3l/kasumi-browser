#!/usr/bin/env python3
"""Fast unit tests for scripts/verify-workspace-profiles.py guards.

These do not launch CEF/GUI; they verify the non-macOS nonzero policy, the
explicit opt-in path, and the debug-binary guard that prevents seeding a real
user data directory with a release binary.
"""

from __future__ import annotations

import contextlib
import importlib.util
import io
import platform
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

SCRIPT_PATH = Path(__file__).resolve().parent / "verify-workspace-profiles.py"


def load_probe_module():
    spec = importlib.util.spec_from_file_location("verify_workspace_profiles", SCRIPT_PATH)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class ProbeGuardTests(unittest.TestCase):
    def setUp(self) -> None:
        self.probe = load_probe_module()

    def test_non_macos_fails_nonzero_unless_explicitly_opted_in(self) -> None:
        stdout = io.StringIO()
        stderr = io.StringIO()
        with mock.patch.object(self.probe.platform, "system", return_value="Linux"), mock.patch.object(
            sys, "argv", [str(SCRIPT_PATH)]
        ), contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
            code = self.probe.main()
        self.assertEqual(code, 1)
        self.assertIn("ERROR", stderr.getvalue())
        self.assertIn("--allow-non-macos", stderr.getvalue())

        # Explicit opt-in proceeds to the probe (mocked here so no GUI runs).
        with mock.patch.object(self.probe.platform, "system", return_value="Linux"), mock.patch.object(
            sys, "argv", [str(SCRIPT_PATH), "--allow-non-macos"]
        ), mock.patch.object(self.probe, "run_probe", return_value=42) as run_probe, contextlib.redirect_stdout(
            io.StringIO()
        ):
            code = self.probe.main()
        self.assertEqual(code, 42)
        run_probe.assert_called_once()

    def test_release_or_non_debug_binary_is_rejected_before_launch(self) -> None:
        with tempfile.TemporaryDirectory() as temp:
            fake = Path(temp) / "kasumi-browser"
            fake.write_bytes(b"release binary without debug probe marker")
            stderr = io.StringIO()
            with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(stderr):
                code = self.probe.run_probe(fake, 1.0, False)
            self.assertEqual(code, 1)
            self.assertIn("debug-only KASUMI_DATA_DIR override marker", stderr.getvalue())

    def test_probe_source_enforces_negative_profile_and_cookie_isolation_checks(self) -> None:
        text = SCRIPT_PATH.read_text(encoding="utf-8")
        for needle in [
            "cache/workspace-2",
            "Shared-only launch must not create the Isolated profile directory",
            "cookie/localStorage",
            "before_storage",
            "after_storage",
            "process.returncode != 0",
            "KASUMI_PROBE_EXIT_FILE",
            "debug build is required",
        ]:
            self.assertIn(needle, text)

    def test_probe_documents_macos_only_platform_disclosure(self) -> None:
        self.assertIn("PLATFORM DISCLOSURE", SCRIPT_PATH.read_text(encoding="utf-8"))


if __name__ == "__main__":
    unittest.main()
