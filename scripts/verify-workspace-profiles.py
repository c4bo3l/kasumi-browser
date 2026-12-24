#!/usr/bin/env python3
"""Seeded real-profile runtime probe for Kasumi workspace persistence.

Runs a debug binary with a clean temporary data directory (via the debug-only
validated KASUMI_DATA_DIR override), serves a loopback HTTP probe page, seeds
Shared and Isolated workspaces plus preferences/session rows, and verifies that
CEF creates real persistent profile files under `<data_dir>/cache/shared` and
`<data_dir>/cache/workspace-2`, that cookies/localStorage round-trip through
each profile and persist across relaunches without crossing between Isolated
workspaces, and that no CEF "Cannot create profile" error is logged.

The probe is only meaningful on a desktop host with a display (macOS dev
build today). Non-macOS hosts fail nonzero unless explicitly opted in; Linux
support is not available yet and is gated at launch.
"""

from __future__ import annotations

import argparse
import json
import os
import platform
import shutil
import signal
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import parse_qs, urlparse

REPO_ROOT = Path(__file__).resolve().parent.parent
DEFAULT_BINARY = REPO_ROOT / "target" / "debug" / "kasumi-browser"
SENTINEL_NAME = "kasumi-probe-sentinel.txt"
SCHEMA_PATH = REPO_ROOT / "src" / "storage" / "schema.sql"
DEBUG_OVERRIDE_MARKER = "Using debug-only KASUMI_DATA_DIR override"
READY_MARKER = "TabManager initialized successfully"
PROBE_COOKIE = "kasumi_probe"
SHARED_TOKEN = "shared-token"
ISOLATED_TOKEN = "isolated-token"


def print_platform_disclosure() -> None:
    print(
        "PLATFORM DISCLOSURE: this probe launches a GUI debug build with CEF and is "
        "currently supported/recorded only on macOS development hosts. Windows and "
        "Linux runtime profile verification remain unexecuted here; Linux support is "
        "not available yet (launch gate) and must be disclosed as unverified."
    )


def schema_sql() -> str:
    return SCHEMA_PATH.read_text(encoding="utf-8")


def seed_database(
    db_path: Path,
    *,
    active_workspace: int,
    probe_urls: dict[int, str],
) -> None:
    if db_path.exists():
        for suffix in ("", "-wal", "-shm"):
            path = Path(str(db_path) + suffix)
            if path.exists():
                path.unlink()
    conn = sqlite3.connect(str(db_path))
    try:
        conn.executescript(schema_sql())
        conn.execute("DELETE FROM workspaces")
        conn.execute("DELETE FROM session_tabs")
        conn.execute("DELETE FROM preferences")
        workspaces = [
            (1, "Personal", "work", "blue", 1, 1 if active_workspace == 1 else 0, 0),
            (2, "Isolated", "code", "green", 0, 1 if active_workspace == 2 else 0, 1),
        ]
        conn.executemany(
            "INSERT INTO workspaces (id, name, icon, color, is_default, is_active, sort_index) "
            "VALUES (?, ?, ?, ?, ?, ?, ?)",
            workspaces,
        )
        preferences = {
            "rail_expanded": True,
            "adblock_enabled": False,
            "idle_timeout_minutes": 10,
            "search_engine": "google",
            "workspace_startup": "last_active",
            "workspace_storage_default": "shared",
            "workspace_storage_overrides": {"2": "isolated"},
            "download_directory": "",
            "ask_where_to_save": False,
        }
        conn.execute(
            "INSERT INTO preferences (key, value) VALUES (?, ?)",
            ("browser_preferences", json.dumps(preferences)),
        )
        tab_index = 0
        for workspace_id in (1, 2):
            active = workspace_id == active_workspace
            conn.execute(
                "INSERT INTO session_tabs "
                "(tab_index, workspace_id, url, title, is_active, is_hibernated, is_pinned) "
                "VALUES (?, ?, ?, ?, ?, ?, 0)",
                (
                    tab_index,
                    workspace_id,
                    probe_urls[workspace_id],
                    f"Probe workspace {workspace_id}",
                    1 if active else 0,
                    0 if active else 1,
                ),
            )
            tab_index += 1
        conn.commit()
    finally:
        conn.close()


PROBE_HTML = """<!doctype html>
<meta charset="utf-8">
<title>Kasumi profile probe</title>
<script>
(function () {
  var params = new URLSearchParams(location.search);
  var ws = params.get("ws") || "unknown";
  var token = params.get("token") || "";
  var before = {
    cookie: document.cookie || "",
    storage: localStorage.getItem("kasumi_probe") || ""
  };
  if (!before.storage) {
    localStorage.setItem("kasumi_probe", token);
  }
  if (!/(?:^|;\\s*)kasumi_probe=/.test(before.cookie)) {
    document.cookie = "kasumi_probe=" + token + "; max-age=31536000; path=/; SameSite=Lax";
  }
  var after = {
    cookie: document.cookie || "",
    storage: localStorage.getItem("kasumi_probe") || ""
  };
  var url = "/record?ws=" + encodeURIComponent(ws) +
    "&before_cookie=" + encodeURIComponent(before.cookie) +
    "&before_storage=" + encodeURIComponent(before.storage) +
    "&after_cookie=" + encodeURIComponent(after.cookie) +
    "&after_storage=" + encodeURIComponent(after.storage);
  fetch(url, { cache: "no-store" }).catch(function () {});
})();
</script>
<p>Kasumi profile probe</p>
"""


class ProbeServer:
    def __init__(self) -> None:
        self._lock = threading.Lock()
        self.records: list[dict[str, str]] = []
        outer = self

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, format: str, *args: object) -> None:  # noqa: A002
                return

            def do_GET(self) -> None:  # noqa: N802
                parsed = urlparse(self.path)
                if parsed.path == "/probe":
                    body = PROBE_HTML.encode("utf-8")
                    self.send_response(200)
                    self.send_header("Content-Type", "text/html; charset=utf-8")
                    self.send_header("Cache-Control", "no-store")
                    self.send_header("Content-Length", str(len(body)))
                    self.end_headers()
                    self.wfile.write(body)
                    return
                if parsed.path == "/record":
                    query = parse_qs(parsed.query, keep_blank_values=True)
                    record = {
                        key: values[0] if values else ""
                        for key, values in query.items()
                    }
                    with outer._lock:
                        outer.records.append(record)
                    self.send_response(204)
                    self.send_header("Cache-Control", "no-store")
                    self.end_headers()
                    return
                self.send_response(404)
                self.end_headers()

        self._server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.port = self._server.server_address[1]
        self._thread = threading.Thread(
            target=self._server.serve_forever,
            name="kasumi-probe-server",
            daemon=True,
        )
        self._thread.start()

    def probe_url(self, ws: str, token: str) -> str:
        return f"http://127.0.0.1:{self.port}/probe?ws={ws}&token={token}"

    def clear_records(self) -> None:
        with self._lock:
            self.records.clear()

    def wait_for_record(
        self, ws: str, timeout: float, process: subprocess.Popen[bytes] | None = None
    ) -> dict[str, str]:
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if process is not None and process.poll() is not None:
                raise SystemExit(
                    f"probe: app exited with status {process.returncode} before reporting "
                    f"the {ws} loopback cookie/localStorage probe"
                )
            with self._lock:
                for record in self.records:
                    if record.get("ws") == ws:
                        return dict(record)
            time.sleep(0.1)
        raise SystemExit(
            f"probe: timed out after {timeout:.0f}s waiting for the {ws} loopback "
            "cookie/localStorage probe record"
        )

    def close(self) -> None:
        self._server.shutdown()
        self._server.server_close()
        self._thread.join(timeout=5)


def profile_files(directory: Path, exclude_sentinel: bool = True) -> list[Path]:
    if not directory.is_dir():
        return []
    files: list[Path] = []
    for root, _dirs, names in os.walk(directory):
        for name in names:
            if exclude_sentinel and name == SENTINEL_NAME:
                continue
            path = Path(root) / name
            if path.is_file() and not path.is_symlink():
                files.append(path)
    return sorted(files)


def profile_error_lines(log_path: Path) -> list[str]:
    if not log_path.is_file():
        return []
    matches: list[str] = []
    for line in log_path.read_text(encoding="utf-8", errors="replace").splitlines():
        lower = line.lower()
        if "cannot create profile" in lower or "cannot create profile at path" in lower:
            matches.append(line.strip())
    return matches


def terminate_process_group(process: subprocess.Popen[bytes]) -> None:
    if process.poll() is not None:
        return
    try:
        os.killpg(process.pid, signal.SIGTERM)
    except ProcessLookupError:
        return
    deadline = time.monotonic() + 6.0
    while time.monotonic() < deadline:
        if process.poll() is not None:
            break
        time.sleep(0.1)
    if process.poll() is None:
        try:
            os.killpg(process.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        try:
            process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            pass


def combined_logs(stdout_log: Path, stderr_log: Path) -> str:
    combined = ""
    for log in (stdout_log, stderr_log):
        if log.is_file():
            combined += log.read_text(encoding="utf-8", errors="replace")
    return combined


def launch_app(
    binary: Path,
    data_dir: Path,
    cache_root: Path,
    profile_dir: Path,
    label: str,
    timeout: float,
    server: ProbeServer,
    expected_ws: str,
) -> tuple[list[Path], dict[str, str]]:
    stdout_log = data_dir / f"probe-{label}-stdout.log"
    stderr_log = data_dir / f"probe-{label}-stderr.log"
    exit_request = data_dir / "probe-exit-request"
    if exit_request.exists():
        exit_request.unlink()
    env = os.environ.copy()
    env["KASUMI_DATA_DIR"] = str(data_dir)
    env["KASUMI_PROBE_EXIT_FILE"] = str(exit_request)
    env["RUST_LOG"] = "info"
    with stdout_log.open("wb") as out, stderr_log.open("wb") as err:
        process = subprocess.Popen(
            [str(binary)],
            cwd=str(REPO_ROOT),
            env=env,
            stdout=out,
            stderr=err,
            start_new_session=True,
        )
        try:
            deadline = time.monotonic() + timeout
            found: list[Path] = []
            record: dict[str, str] | None = None
            while time.monotonic() < deadline:
                if process.poll() is not None:
                    raise SystemExit(
                        f"probe {label}: app exited early with status {process.returncode}; "
                        f"see {stdout_log} and {stderr_log}"
                    )
                combined = combined_logs(stdout_log, stderr_log)
                if DEBUG_OVERRIDE_MARKER in combined:
                    found = profile_files(profile_dir)
                    with server._lock:
                        for candidate in server.records:
                            if candidate.get("ws") == expected_ws:
                                record = dict(candidate)
                                break
                    if found and record is not None and READY_MARKER in combined:
                        break
                time.sleep(0.25)
            if process.poll() is not None:
                raise SystemExit(
                    f"probe {label}: app exited with status {process.returncode} before "
                    f"completing the profile probe; see {stdout_log} and {stderr_log}"
                )
            combined = combined_logs(stdout_log, stderr_log)
            if DEBUG_OVERRIDE_MARKER not in combined:
                raise SystemExit(
                    f"probe {label}: app did not report the debug-only KASUMI_DATA_DIR "
                    f"override marker; a debug build is required. Logs: {stdout_log}, "
                    f"{stderr_log}"
                )
            if READY_MARKER not in combined:
                raise SystemExit(
                    f"probe {label}: app did not report {READY_MARKER!r} within "
                    f"{timeout:.0f}s; see {stdout_log} and {stderr_log}"
                )
            if not found:
                raise SystemExit(
                    f"probe {label}: no persistent profile files appeared under "
                    f"{profile_dir} within {timeout:.0f}s"
                )
            if record is None:
                record = server.wait_for_record(expected_ws, 0.5, process)
            # Ask the debug-only probe hook for the normal graceful shutdown so
            # CEF flushes cookies/localStorage before the relaunch. A crash or
            # nonzero exit after profile writes is reported as a failure.
            if process.poll() is not None:
                raise SystemExit(
                    f"probe {label}: app exited with status {process.returncode} after "
                    f"profile/cookie writes; see {stdout_log} and {stderr_log}"
                )
            exit_request.write_text("exit\n", encoding="utf-8")
            exit_deadline = time.monotonic() + 20.0
            while time.monotonic() < exit_deadline:
                if process.poll() is not None:
                    break
                time.sleep(0.1)
            if process.poll() is None:
                raise SystemExit(
                    f"probe {label}: app did not exit gracefully within 20s after the "
                    f"probe exit request; see {stdout_log} and {stderr_log}"
                )
            if process.returncode != 0:
                raise SystemExit(
                    f"probe {label}: app exited with status {process.returncode} after "
                    f"profile/cookie writes; see {stdout_log} and {stderr_log}"
                )
            if exit_request.exists():
                exit_request.unlink()
        finally:
            terminate_process_group(process)
    errors = profile_error_lines(cache_root / "chrome_debug.log")
    for log in (stdout_log, stderr_log):
        errors.extend(profile_error_lines(log))
    if errors:
        raise SystemExit(
            f"probe {label}: CEF logged profile-path rejection: {errors[:3]}"
        )
    return found, record


def write_sentinel(profile_dir: Path, label: str) -> Path:
    sentinel = profile_dir / SENTINEL_NAME
    sentinel.write_text(f"kasumi profile probe {label}\n", encoding="utf-8")
    return sentinel


def assert_no_legacy_layout(cache_root: Path) -> None:
    legacy = cache_root / "workspaces"
    if legacy.exists() or legacy.is_symlink():
        raise SystemExit(f"probe: unexpected legacy profile directory {legacy}")


def assert_absent(path: Path, reason: str) -> None:
    if path.exists() or path.is_symlink():
        raise SystemExit(f"probe: {reason}: {path}")


def assert_record_contains(record: dict[str, str], field: str, needle: str) -> None:
    if needle not in record.get(field, ""):
        raise SystemExit(
            f"probe: expected {needle!r} in probe record {field}: {record.get(field, '')!r}"
        )


def assert_record_equals(record: dict[str, str], field: str, expected: str) -> None:
    if record.get(field, "") != expected:
        raise SystemExit(
            f"probe: expected {field}={expected!r}, got {record.get(field, '')!r}"
        )


def assert_cookie_absent(record: dict[str, str], field: str, cookie_name: str) -> None:
    cookie = record.get(field, "")
    if cookie_name in cookie:
        raise SystemExit(
            f"probe: cookie {cookie_name!r} leaked into a fresh workspace profile "
            f"({field}={cookie!r})"
        )


def run_probe(binary: Path, timeout: float, keep_data_dir: bool) -> int:
    print(f"Kasumi workspace profile runtime probe ({platform.platform()})")
    print(f"Binary: {binary}")
    if not binary.is_file():
        print(
            f"ERROR: debug binary not found at {binary}; run "
            "`cargo build --bin kasumi-browser` first",
            file=sys.stderr,
        )
        return 1
    binary_bytes = binary.read_bytes()
    if DEBUG_OVERRIDE_MARKER.encode("utf-8") not in binary_bytes:
        print(
            f"ERROR: {binary} does not contain the debug-only KASUMI_DATA_DIR override "
            "marker; refusing to run with a release or non-debug binary because it "
            "would ignore the seeded temporary data directory.",
            file=sys.stderr,
        )
        return 1
    temp_root = Path(tempfile.mkdtemp(prefix="kasumi-profile-probe-"))
    data_dir = temp_root / "data"
    data_dir.mkdir(mode=0o700, parents=True)
    cache_root = data_dir / "cache"
    db_path = data_dir / "kasumi_browser.db"
    server = ProbeServer()
    probe_urls = {
        1: server.probe_url("shared", SHARED_TOKEN),
        2: server.probe_url("isolated", ISOLATED_TOKEN),
    }
    try:
        # Launch 1: active workspace 1 (Shared) creates cache/shared profile and
        # must not create the Isolated workspace's profile directory.
        seed_database(db_path, active_workspace=1, probe_urls=probe_urls)
        server.clear_records()
        print("Launch 1: active Shared workspace (workspace 1)")
        shared_files, shared_record = launch_app(
            binary,
            data_dir,
            cache_root,
            cache_root / "shared",
            "shared",
            timeout,
            server,
            "shared",
        )
        print(f"  cache/shared profile files: {len(shared_files)}")
        assert_cookie_absent(shared_record, "before_cookie", PROBE_COOKIE)
        assert_record_equals(shared_record, "before_storage", "")
        assert_record_contains(shared_record, "after_cookie", f"{PROBE_COOKIE}={SHARED_TOKEN}")
        assert_record_equals(shared_record, "after_storage", SHARED_TOKEN)
        assert_absent(
            cache_root / "workspace-2",
            "Shared-only launch must not create the Isolated profile directory",
        )
        shared_sentinel = write_sentinel(cache_root / "shared", "shared")
        assert_no_legacy_layout(cache_root)

        # Launch 2: active Isolated workspace 2 creates cache/workspace-2 while
        # the Shared profile files/sentinel survive and Shared cookie/storage
        # does not leak into the fresh Isolated profile.
        seed_database(db_path, active_workspace=2, probe_urls=probe_urls)
        server.clear_records()
        print("Launch 2: relaunch with active Isolated workspace (workspace 2)")
        isolated_files, isolated_record = launch_app(
            binary,
            data_dir,
            cache_root,
            cache_root / "workspace-2",
            "isolated",
            timeout,
            server,
            "isolated",
        )
        print(f"  cache/workspace-2 profile files: {len(isolated_files)}")
        assert_cookie_absent(isolated_record, "before_cookie", PROBE_COOKIE)
        assert_record_equals(isolated_record, "before_storage", "")
        assert_record_contains(
            isolated_record, "after_cookie", f"{PROBE_COOKIE}={ISOLATED_TOKEN}"
        )
        assert_record_equals(isolated_record, "after_storage", ISOLATED_TOKEN)
        if not shared_sentinel.is_file():
            raise SystemExit("probe: Shared profile sentinel did not survive relaunch")
        if not profile_files(cache_root / "shared"):
            raise SystemExit("probe: Shared profile files disappeared after relaunch")
        isolated_sentinel = write_sentinel(cache_root / "workspace-2", "isolated")
        assert_no_legacy_layout(cache_root)

        # Launch 3: Shared active again must reuse the persisted Shared profile
        # (cookie + localStorage) and not observe Isolated's values.
        seed_database(db_path, active_workspace=1, probe_urls=probe_urls)
        server.clear_records()
        print("Launch 3: relaunch (Shared active) verifying cookie/localStorage persistence")
        _, shared_reuse = launch_app(
            binary,
            data_dir,
            cache_root,
            cache_root / "shared",
            "shared-relaunch",
            timeout,
            server,
            "shared",
        )
        assert_record_contains(shared_reuse, "before_cookie", f"{PROBE_COOKIE}={SHARED_TOKEN}")
        assert_record_equals(shared_reuse, "before_storage", SHARED_TOKEN)
        assert_record_contains(shared_reuse, "after_cookie", f"{PROBE_COOKIE}={SHARED_TOKEN}")
        assert_record_equals(shared_reuse, "after_storage", SHARED_TOKEN)
        assert_cookie_absent(shared_reuse, "before_cookie", ISOLATED_TOKEN)
        if not shared_sentinel.is_file() or not isolated_sentinel.is_file():
            raise SystemExit("probe: profile sentinels did not survive relaunch")
        shared_after = profile_files(cache_root / "shared")
        isolated_after = profile_files(cache_root / "workspace-2")
        if not shared_after or not isolated_after:
            raise SystemExit("probe: a persistent profile directory became empty")
        assert_no_legacy_layout(cache_root)

        # Launch 4: Isolated active again must reuse its own persisted token
        # without picking up Shared's cookie/localStorage.
        seed_database(db_path, active_workspace=2, probe_urls=probe_urls)
        server.clear_records()
        print("Launch 4: relaunch (Isolated active) verifying isolated persistence")
        _, isolated_reuse = launch_app(
            binary,
            data_dir,
            cache_root,
            cache_root / "workspace-2",
            "isolated-relaunch",
            timeout,
            server,
            "isolated",
        )
        assert_record_contains(
            isolated_reuse, "before_cookie", f"{PROBE_COOKIE}={ISOLATED_TOKEN}"
        )
        assert_record_equals(isolated_reuse, "before_storage", ISOLATED_TOKEN)
        assert_cookie_absent(isolated_reuse, "before_cookie", SHARED_TOKEN)
        if not shared_sentinel.is_file() or not isolated_sentinel.is_file():
            raise SystemExit("probe: profile sentinels did not survive second relaunch")
        shared_final = profile_files(cache_root / "shared")
        isolated_final = profile_files(cache_root / "workspace-2")
        if not shared_final or not isolated_final:
            raise SystemExit("probe: a persistent profile directory became empty")
        log_path = cache_root / "chrome_debug.log"
        errors = profile_error_lines(log_path)
        if errors:
            raise SystemExit(f"probe: CEF profile errors remain in log: {errors[:3]}")
        assert_no_legacy_layout(cache_root)
        print(
            f"PASS: Shared profile files={len(shared_final)}, "
            f"Isolated profile files={len(isolated_final)}, "
            f"cookie/localStorage round-trip and isolation verified across 4 launches, "
            "no 'Cannot create profile' errors, legacy layout absent"
        )
        print("Profile file samples:")
        for sample in (shared_final[:5] + isolated_final[:5]):
            print(f"  {sample.relative_to(data_dir)}")
        return 0
    finally:
        server.close()
        if keep_data_dir:
            print(f"Kept probe data dir: {data_dir}")
        else:
            shutil.rmtree(temp_root, ignore_errors=True)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--binary",
        type=Path,
        default=DEFAULT_BINARY,
        help="debug kasumi-browser binary to launch",
    )
    parser.add_argument(
        "--launch-timeout",
        type=float,
        default=45.0,
        help="seconds to wait for each launch to create profile files",
    )
    parser.add_argument(
        "--keep-data-dir",
        action="store_true",
        help="keep the temporary data directory for inspection",
    )
    parser.add_argument(
        "--allow-non-macos",
        action="store_true",
        help="explicit opt-in to attempt the probe on a non-macOS host (unverified)",
    )
    args = parser.parse_args()
    print_platform_disclosure()
    if platform.system() != "Darwin" and not args.allow_non_macos:
        print(
            "ERROR: real-profile probe is not supported/recorded on this platform "
            f"({platform.system()}); pass --allow-non-macos to attempt it explicitly. "
            "Results are unverified here.",
            file=sys.stderr,
        )
        return 1
    return run_probe(args.binary, args.launch_timeout, args.keep_data_dir)


if __name__ == "__main__":
    raise SystemExit(main())
