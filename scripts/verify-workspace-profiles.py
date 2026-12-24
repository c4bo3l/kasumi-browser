#!/usr/bin/env python3
"""Seeded real-profile runtime probe for Kasumi workspace persistence.

Runs a debug binary with a clean temporary data directory (via the debug-only
validated KASUMI_DATA_DIR override), serves a loopback HTTP probe page, seeds
Shared and two Isolated workspaces plus preferences/session rows, and verifies
that CEF creates real persistent profile files under `<data_dir>/cache/shared`,
`<data_dir>/cache/workspace-2`, and `<data_dir>/cache/workspace-3`, that
cookies/localStorage round-trip through each profile and persist across
relaunches without crossing between Isolated profiles or Shared, that a
cacheable `/cache-probe.js` script is fetched once per fresh profile and served
from that profile's own disk cache after relaunch, and that no CEF
"Cannot create profile" error is logged.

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
ISOLATED_2_TOKEN = "isolated-2-token"
ISOLATED_3_TOKEN = "isolated-3-token"
CACHE_SCRIPT_PATH = "/cache-probe.js"
CACHE_PROBE_VALUE = "cache-probe-v1"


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
            (3, "Isolated 3", "work", "blue", 0, 1 if active_workspace == 3 else 0, 2),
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
            "workspace_storage_overrides": {"2": "isolated", "3": "isolated"},
            "download_directory": "",
            "ask_where_to_save": False,
        }
        conn.execute(
            "INSERT INTO preferences (key, value) VALUES (?, ?)",
            ("browser_preferences", json.dumps(preferences)),
        )
        tab_index = 0
        for workspace_id in (1, 2, 3):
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
<script src="/cache-probe.js"></script>
<script>
(function () {
  var params = new URLSearchParams(location.search);
  var ws = params.get("ws") || "unknown";
  var token = params.get("token") || "";
  var cacheLoaded = window.__kasumiCacheProbe === "cache-probe-v1" ? "1" : "0";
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
    "&cache_loaded=" + encodeURIComponent(cacheLoaded) +
    "&before_cookie=" + encodeURIComponent(before.cookie) +
    "&before_storage=" + encodeURIComponent(before.storage) +
    "&after_cookie=" + encodeURIComponent(after.cookie) +
    "&after_storage=" + encodeURIComponent(after.storage);
  fetch(url, { cache: "no-store" }).catch(function () {});
})();
</script>
<p>Kasumi profile probe</p>
"""

CACHE_PROBE_JS = (
    'window.__kasumiCacheProbe = "cache-probe-v1";\n'
)


class ProbeServer:
    def __init__(self) -> None:
        self._lock = threading.Lock()
        self.records: list[dict[str, str]] = []
        self.cache_hits = 0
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
                if parsed.path == CACHE_SCRIPT_PATH:
                    with outer._lock:
                        outer.cache_hits += 1
                    body = CACHE_PROBE_JS.encode("utf-8")
                    self.send_response(200)
                    self.send_header("Content-Type", "application/javascript; charset=utf-8")
                    # A year-fresh immutable response forces Chromium to store
                    # the script in the requesting profile's disk cache so a
                    # relaunch in that same profile must not hit the server.
                    self.send_header("Cache-Control", "public, max-age=31536000, immutable")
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

    def cache_hit_count(self) -> int:
        with self._lock:
            return self.cache_hits

    def clear_records(self) -> None:
        with self._lock:
            self.records.clear()
            self.cache_hits = 0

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


def _taskkill_process_tree(pid: int) -> bool:
    """Terminate a Windows process tree, including CEF renderer helpers."""
    try:
        result = subprocess.run(
            ["taskkill", "/PID", str(pid), "/T", "/F"],
            capture_output=True,
            text=True,
            timeout=10,
            check=False,
        )
    except (OSError, subprocess.TimeoutExpired) as error:
        print(
            f"probe: warning: taskkill could not terminate process tree {pid}: {error}",
            file=sys.stderr,
        )
        return False
    if result.returncode != 0:
        message = (result.stderr or result.stdout or "").strip()
        lowered = message.lower()
        if "not found" not in lowered and "no running instance" not in lowered:
            print(
                f"probe: warning: taskkill failed for process tree {pid}: "
                f"{message or result.returncode}",
                file=sys.stderr,
            )
        return False
    return True


def terminate_process_group(process: subprocess.Popen[bytes]) -> None:
    if os.name == "nt":
        # Windows has no process groups exposed through os.killpg. Always ask
        # taskkill for the whole tree (/T) so CEF child processes cannot
        # outlive the direct browser process, even when that parent already
        # exited, then fall back to terminate/kill and reap the direct handle.
        taskkilled = _taskkill_process_tree(process.pid)
        if process.poll() is None:
            try:
                process.terminate()
            except OSError as error:
                print(
                    f"probe: warning: could not terminate process {process.pid}: {error}",
                    file=sys.stderr,
                )
            deadline = time.monotonic() + 6.0
            while time.monotonic() < deadline:
                if process.poll() is not None:
                    break
                time.sleep(0.1)
            if process.poll() is None:
                try:
                    process.kill()
                except OSError as error:
                    print(
                        f"probe: warning: could not kill process {process.pid}: {error}",
                        file=sys.stderr,
                    )
        try:
            process.wait(timeout=5)
        except (OSError, subprocess.TimeoutExpired) as error:
            if process.poll() is None:
                print(
                    f"probe: warning: could not reap process {process.pid}: {error}",
                    file=sys.stderr,
                )
        if process.poll() is None:
            raise SystemExit(
                f"probe: failed to terminate process {process.pid} during cleanup "
                f"(taskkill succeeded={taskkilled})"
            )
        return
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
) -> tuple[list[Path], dict[str, str], int]:
    stdout_log = data_dir / f"probe-{label}-stdout.log"
    stderr_log = data_dir / f"probe-{label}-stderr.log"
    exit_request = data_dir / "probe-exit-request"
    if exit_request.exists():
        exit_request.unlink()
    env = os.environ.copy()
    env["KASUMI_DATA_DIR"] = str(data_dir)
    env["KASUMI_PROBE_EXIT_FILE"] = str(exit_request)
    env["RUST_LOG"] = "info"
    popen_kwargs: dict[str, object] = {}
    if os.name != "nt":
        popen_kwargs["start_new_session"] = True
    launch_args = [str(binary)]
    if platform.system() == "Darwin":
        # The probe verifies real CEF profile/cookie persistence, not OS
        # keychain integration. On unattended macOS hosts (CI or dark wake) the
        # keychain is unavailable and Chromium refuses to persist encrypted
        # cookies, so use Chromium's mock keychain backend in the probe only;
        # production launches keep the OS keychain.
        launch_args.append("--use-mock-keychain")
    with stdout_log.open("wb") as out, stderr_log.open("wb") as err:
        process = subprocess.Popen(
            launch_args,
            cwd=str(REPO_ROOT),
            env=env,
            stdout=out,
            stderr=err,
            **popen_kwargs,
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
    return found, record, server.cache_hit_count()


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


def assert_cache_outcome(
    label: str, record: dict[str, str], hits: int, expected_hits: int
) -> None:
    assert_record_equals(record, "cache_loaded", "1")
    if hits != expected_hits:
        raise SystemExit(
            f"probe {label}: expected {CACHE_SCRIPT_PATH} server hits={expected_hits} "
            f"for this profile launch, got {hits}"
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
        2: server.probe_url("isolated-2", ISOLATED_2_TOKEN),
        3: server.probe_url("isolated-3", ISOLATED_3_TOKEN),
    }
    shared_dir = cache_root / "shared"
    isolated2_dir = cache_root / "workspace-2"
    isolated3_dir = cache_root / "workspace-3"
    try:
        # Launch 1: active workspace 1 (Shared) creates cache/shared profile and
        # must not create either Isolated workspace's profile directory.
        seed_database(db_path, active_workspace=1, probe_urls=probe_urls)
        server.clear_records()
        print("Launch 1: active Shared workspace (workspace 1)")
        shared_files, shared_record, shared_hits = launch_app(
            binary,
            data_dir,
            cache_root,
            shared_dir,
            "shared",
            timeout,
            server,
            "shared",
        )
        print(
            f"  cache/shared profile files: {len(shared_files)}, "
            f"{CACHE_SCRIPT_PATH} server hits: {shared_hits}"
        )
        assert_cookie_absent(shared_record, "before_cookie", PROBE_COOKIE)
        assert_record_equals(shared_record, "before_storage", "")
        assert_record_contains(shared_record, "after_cookie", f"{PROBE_COOKIE}={SHARED_TOKEN}")
        assert_record_equals(shared_record, "after_storage", SHARED_TOKEN)
        assert_cache_outcome("shared", shared_record, shared_hits, 1)
        assert_absent(
            isolated2_dir,
            "Shared-only launch must not create the Isolated profile directory",
        )
        assert_absent(
            isolated3_dir,
            "Shared-only launch must not create the second Isolated profile directory",
        )
        shared_sentinel = write_sentinel(shared_dir, "shared")
        assert_no_legacy_layout(cache_root)

        # Launch 2: active Isolated workspace 2 creates cache/workspace-2 while
        # the Shared profile files/sentinel survive, workspace 3 is not created,
        # and no Shared cookie/storage/cache leaks into the fresh Isolated 2
        # profile.
        seed_database(db_path, active_workspace=2, probe_urls=probe_urls)
        server.clear_records()
        print("Launch 2: active Isolated workspace (workspace 2)")
        isolated2_files, isolated2_record, isolated2_hits = launch_app(
            binary,
            data_dir,
            cache_root,
            isolated2_dir,
            "isolated-2",
            timeout,
            server,
            "isolated-2",
        )
        print(
            f"  cache/workspace-2 profile files: {len(isolated2_files)}, "
            f"{CACHE_SCRIPT_PATH} server hits: {isolated2_hits}"
        )
        assert_cookie_absent(isolated2_record, "before_cookie", PROBE_COOKIE)
        assert_record_equals(isolated2_record, "before_storage", "")
        assert_record_contains(
            isolated2_record, "after_cookie", f"{PROBE_COOKIE}={ISOLATED_2_TOKEN}"
        )
        assert_record_equals(isolated2_record, "after_storage", ISOLATED_2_TOKEN)
        assert_cache_outcome("isolated-2", isolated2_record, isolated2_hits, 1)
        assert_absent(
            isolated3_dir,
            "Isolated workspace 2 launch must not create the other Isolated profile",
        )
        if not shared_sentinel.is_file():
            raise SystemExit("probe: Shared profile sentinel did not survive relaunch")
        if not profile_files(shared_dir):
            raise SystemExit("probe: Shared profile files disappeared after relaunch")
        isolated2_sentinel = write_sentinel(isolated2_dir, "isolated-2")
        assert_no_legacy_layout(cache_root)

        # Launch 3: active Isolated workspace 3 creates cache/workspace-3 and
        # sees none of the Shared or Isolated 2 cookies/localStorage; both other
        # profiles survive.
        seed_database(db_path, active_workspace=3, probe_urls=probe_urls)
        server.clear_records()
        print("Launch 3: active Isolated workspace (workspace 3)")
        isolated3_files, isolated3_record, isolated3_hits = launch_app(
            binary,
            data_dir,
            cache_root,
            isolated3_dir,
            "isolated-3",
            timeout,
            server,
            "isolated-3",
        )
        print(
            f"  cache/workspace-3 profile files: {len(isolated3_files)}, "
            f"{CACHE_SCRIPT_PATH} server hits: {isolated3_hits}"
        )
        assert_cookie_absent(isolated3_record, "before_cookie", PROBE_COOKIE)
        assert_record_equals(isolated3_record, "before_storage", "")
        assert_record_contains(
            isolated3_record, "after_cookie", f"{PROBE_COOKIE}={ISOLATED_3_TOKEN}"
        )
        assert_record_equals(isolated3_record, "after_storage", ISOLATED_3_TOKEN)
        assert_cache_outcome("isolated-3", isolated3_record, isolated3_hits, 1)
        if (
            not shared_sentinel.is_file()
            or not isolated2_sentinel.is_file()
            or not profile_files(shared_dir)
            or not profile_files(isolated2_dir)
        ):
            raise SystemExit("probe: existing profiles did not survive the Isolated 3 launch")
        isolated3_sentinel = write_sentinel(isolated3_dir, "isolated-3")
        assert_no_legacy_layout(cache_root)

        # Launch 4: Shared active again must reuse its own persisted cookie,
        # localStorage, and HTTP disk cache and not observe either Isolated
        # profile's values.
        seed_database(db_path, active_workspace=1, probe_urls=probe_urls)
        server.clear_records()
        print("Launch 4: relaunch (Shared active) verifying persistence and disk cache")
        _, shared_reuse, shared_reuse_hits = launch_app(
            binary,
            data_dir,
            cache_root,
            shared_dir,
            "shared-relaunch",
            timeout,
            server,
            "shared",
        )
        print(f"  {CACHE_SCRIPT_PATH} server hits on Shared relaunch: {shared_reuse_hits}")
        assert_record_contains(shared_reuse, "before_cookie", f"{PROBE_COOKIE}={SHARED_TOKEN}")
        assert_record_equals(shared_reuse, "before_storage", SHARED_TOKEN)
        assert_record_contains(shared_reuse, "after_cookie", f"{PROBE_COOKIE}={SHARED_TOKEN}")
        assert_record_equals(shared_reuse, "after_storage", SHARED_TOKEN)
        assert_cookie_absent(shared_reuse, "before_cookie", ISOLATED_2_TOKEN)
        assert_cookie_absent(shared_reuse, "before_cookie", ISOLATED_3_TOKEN)
        assert_cache_outcome("shared-relaunch", shared_reuse, shared_reuse_hits, 0)
        if (
            not shared_sentinel.is_file()
            or not isolated2_sentinel.is_file()
            or not isolated3_sentinel.is_file()
        ):
            raise SystemExit("probe: profile sentinels did not survive Shared relaunch")
        if not all(
            profile_files(path) for path in (shared_dir, isolated2_dir, isolated3_dir)
        ):
            raise SystemExit("probe: a persistent profile directory became empty")
        assert_no_legacy_layout(cache_root)

        # Launch 5: Isolated 2 active again must reuse its own cookie,
        # localStorage, and HTTP disk cache without picking up Shared or
        # Isolated 3 values.
        seed_database(db_path, active_workspace=2, probe_urls=probe_urls)
        server.clear_records()
        print("Launch 5: relaunch (Isolated 2 active) verifying isolated persistence")
        _, isolated2_reuse, isolated2_reuse_hits = launch_app(
            binary,
            data_dir,
            cache_root,
            isolated2_dir,
            "isolated-2-relaunch",
            timeout,
            server,
            "isolated-2",
        )
        print(f"  {CACHE_SCRIPT_PATH} server hits on Isolated 2 relaunch: {isolated2_reuse_hits}")
        assert_record_contains(
            isolated2_reuse, "before_cookie", f"{PROBE_COOKIE}={ISOLATED_2_TOKEN}"
        )
        assert_record_equals(isolated2_reuse, "before_storage", ISOLATED_2_TOKEN)
        assert_record_contains(
            isolated2_reuse, "after_cookie", f"{PROBE_COOKIE}={ISOLATED_2_TOKEN}"
        )
        assert_record_equals(isolated2_reuse, "after_storage", ISOLATED_2_TOKEN)
        assert_cookie_absent(isolated2_reuse, "before_cookie", SHARED_TOKEN)
        assert_cookie_absent(isolated2_reuse, "before_cookie", ISOLATED_3_TOKEN)
        assert_cache_outcome("isolated-2-relaunch", isolated2_reuse, isolated2_reuse_hits, 0)
        if (
            not shared_sentinel.is_file()
            or not isolated2_sentinel.is_file()
            or not isolated3_sentinel.is_file()
        ):
            raise SystemExit("probe: profile sentinels did not survive Isolated 2 relaunch")
        if not all(
            profile_files(path) for path in (shared_dir, isolated2_dir, isolated3_dir)
        ):
            raise SystemExit("probe: a persistent profile directory became empty")
        assert_no_legacy_layout(cache_root)

        # Launch 6: Isolated 3 active again must reuse its own persisted cookie,
        # localStorage, and HTTP disk cache without picking up Shared or
        # Isolated 2 values.
        seed_database(db_path, active_workspace=3, probe_urls=probe_urls)
        server.clear_records()
        print("Launch 6: relaunch (Isolated 3 active) verifying isolated persistence")
        _, isolated3_reuse, isolated3_reuse_hits = launch_app(
            binary,
            data_dir,
            cache_root,
            isolated3_dir,
            "isolated-3-relaunch",
            timeout,
            server,
            "isolated-3",
        )
        print(f"  {CACHE_SCRIPT_PATH} server hits on Isolated 3 relaunch: {isolated3_reuse_hits}")
        assert_record_contains(
            isolated3_reuse, "before_cookie", f"{PROBE_COOKIE}={ISOLATED_3_TOKEN}"
        )
        assert_record_equals(isolated3_reuse, "before_storage", ISOLATED_3_TOKEN)
        assert_record_contains(
            isolated3_reuse, "after_cookie", f"{PROBE_COOKIE}={ISOLATED_3_TOKEN}"
        )
        assert_record_equals(isolated3_reuse, "after_storage", ISOLATED_3_TOKEN)
        assert_cookie_absent(isolated3_reuse, "before_cookie", SHARED_TOKEN)
        assert_cookie_absent(isolated3_reuse, "before_cookie", ISOLATED_2_TOKEN)
        assert_cache_outcome("isolated-3-relaunch", isolated3_reuse, isolated3_reuse_hits, 0)
        if (
            not shared_sentinel.is_file()
            or not isolated2_sentinel.is_file()
            or not isolated3_sentinel.is_file()
        ):
            raise SystemExit("probe: profile sentinels did not survive Isolated 3 relaunch")
        shared_final = profile_files(shared_dir)
        isolated2_final = profile_files(isolated2_dir)
        isolated3_final = profile_files(isolated3_dir)
        if not shared_final or not isolated2_final or not isolated3_final:
            raise SystemExit("probe: a persistent profile directory became empty")
        log_path = cache_root / "chrome_debug.log"
        errors = profile_error_lines(log_path)
        if errors:
            raise SystemExit(f"probe: CEF profile errors remain in log: {errors[:3]}")
        assert_no_legacy_layout(cache_root)
        print(
            f"PASS: Shared profile files={len(shared_final)}, "
            f"Isolated 2 profile files={len(isolated2_final)}, "
            f"Isolated 3 profile files={len(isolated3_final)}, "
            "cookie/localStorage/HTTP-cache persistence and two-Isolated isolation "
            "verified across 6 launches, no 'Cannot create profile' errors, "
            "legacy layout absent"
        )
        print("Profile file samples:")
        for sample in (shared_final[:5] + isolated2_final[:5] + isolated3_final[:5]):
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
