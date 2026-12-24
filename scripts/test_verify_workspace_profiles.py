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
import subprocess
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
            "cache/workspace-3",
            "Shared-only launch must not create the Isolated profile directory",
            "isolated-2",
            "isolated-3",
            "cookie/localStorage",
            "before_storage",
            "after_storage",
            "cache-probe.js",
            "cache_loaded",
            "public, max-age=31536000, immutable",
            'os.name == "nt"',
            "process.terminate()",
            "process.kill()",
            "process.wait(timeout=5)",
            "process.returncode != 0",
            "KASUMI_PROBE_EXIT_FILE",
            "debug build is required",
        ]:
            self.assertIn(needle, text)

    def test_probe_documents_macos_only_platform_disclosure(self) -> None:
        self.assertIn("PLATFORM DISCLOSURE", SCRIPT_PATH.read_text(encoding="utf-8"))

    def test_runtime_check_docs_record_private_row_and_narrowed_coverage(self) -> None:
        docs = (
            SCRIPT_PATH.parent.parent
            / "docs"
            / "verification"
            / "workspace-banking-runtime-check.md"
        ).read_text(encoding="utf-8")
        for needle in [
            "| 10 |",
            "Private",
            "Unrun",
            "owner-required",
            "cache-probe.js",
            "two Isolated",
            "handler-wiring",
        ]:
            self.assertIn(needle, docs)


class ProbeWindowsCleanupTests(unittest.TestCase):
    class FakeProcess:
        def __init__(self, *, exit_on_terminate: bool) -> None:
            self.pid = 4242
            self.returncode: int | None = None
            self.exit_on_terminate = exit_on_terminate
            self.terminated = 0
            self.killed = 0
            self.waited = 0

        def poll(self) -> int | None:
            return self.returncode

        def terminate(self) -> None:
            self.terminated += 1
            if self.exit_on_terminate:
                self.returncode = 0

        def kill(self) -> None:
            self.killed += 1
            self.returncode = -9

        def wait(self, timeout: float | None = None) -> int:
            self.waited += 1
            return 0 if self.returncode is None else self.returncode

    def setUp(self) -> None:
        self.probe = load_probe_module()

    def test_windows_cleanup_uses_taskkill_tree_and_waits_without_killpg(self) -> None:
        process = self.FakeProcess(exit_on_terminate=True)
        with mock.patch.object(self.probe.os, "name", "nt"), mock.patch.object(
            self.probe.os,
            "killpg",
            side_effect=AssertionError("os.killpg must not be called on Windows"),
            create=True,
        ) as killpg, mock.patch.object(
            self.probe.subprocess,
            "run",
            return_value=subprocess.CompletedProcess([], 0, "", ""),
        ) as run, mock.patch.object(
            self.probe.time, "monotonic", return_value=0.0
        ), mock.patch.object(self.probe.time, "sleep"):
            self.probe.terminate_process_group(process)
        killpg.assert_not_called()
        self.assertEqual(
            run.call_args.args[0],
            ["taskkill", "/PID", "4242", "/T", "/F"],
        )
        self.assertEqual(process.terminated, 1)
        self.assertEqual(process.killed, 0)
        self.assertEqual(process.waited, 1)

    def test_windows_cleanup_taskkills_tree_even_after_parent_exit(self) -> None:
        process = self.FakeProcess(exit_on_terminate=True)
        process.returncode = 0
        with mock.patch.object(self.probe.os, "name", "nt"), mock.patch.object(
            self.probe.os,
            "killpg",
            side_effect=AssertionError("os.killpg must not be called on Windows"),
            create=True,
        ) as killpg, mock.patch.object(
            self.probe.subprocess,
            "run",
            return_value=subprocess.CompletedProcess([], 0, "", ""),
        ) as run, mock.patch.object(self.probe.time, "monotonic", return_value=0.0):
            self.probe.terminate_process_group(process)
        killpg.assert_not_called()
        self.assertEqual(
            run.call_args.args[0],
            ["taskkill", "/PID", "4242", "/T", "/F"],
        )
        self.assertEqual(process.terminated, 0)
        self.assertEqual(process.waited, 1)

    def test_windows_cleanup_kills_and_waits_for_stuck_process_without_killpg(self) -> None:
        process = self.FakeProcess(exit_on_terminate=False)
        clock = iter([0.0, 0.0, 100.0])
        with mock.patch.object(self.probe.os, "name", "nt"), mock.patch.object(
            self.probe.os,
            "killpg",
            side_effect=AssertionError("os.killpg must not be called on Windows"),
            create=True,
        ) as killpg, mock.patch.object(
            self.probe.subprocess,
            "run",
            return_value=subprocess.CompletedProcess([], 0, "", ""),
        ), mock.patch.object(
            self.probe.time, "monotonic", side_effect=lambda: next(clock)
        ), mock.patch.object(self.probe.time, "sleep") as sleep:
            self.probe.terminate_process_group(process)
        killpg.assert_not_called()
        self.assertEqual(process.terminated, 1)
        self.assertEqual(process.killed, 1)
        self.assertEqual(process.waited, 1)
        sleep.assert_called_once()

    def test_windows_cleanup_fails_when_process_cannot_be_reaped(self) -> None:
        process = self.FakeProcess(exit_on_terminate=False)
        with mock.patch.object(self.probe.os, "name", "nt"), mock.patch.object(
            self.probe.subprocess,
            "run",
            return_value=subprocess.CompletedProcess([], 1, "", "not found"),
        ), mock.patch.object(
            self.probe.time, "monotonic", side_effect=[0.0, 7.0]
        ), mock.patch.object(self.probe.time, "sleep"), mock.patch.object(
            process, "kill", side_effect=OSError("denied")
        ):
            with self.assertRaises(SystemExit) as raised:
                self.probe.terminate_process_group(process)
        self.assertIn("failed to terminate process 4242", str(raised.exception))


if __name__ == "__main__":
    unittest.main()
