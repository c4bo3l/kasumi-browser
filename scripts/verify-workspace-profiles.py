#!/usr/bin/env python3
"""Seeded real-profile runtime probe for Kasumi workspace persistence.

Runs the debug binary with a clean temporary data directory (via the
debug-only validated KASUMI_DATA_DIR override), seeds Shared and Isolated
workspaces plus preferences/session rows, and verifies that CEF creates real
persistent profile files under `<data_dir>/cache/shared` and
`<data_dir>/cache/workspace-2` across relaunches with no CEF
"Cannot create profile" error.

The probe is only meaningful on a desktop host with a display (macOS dev
build today). Other platforms are reported as skipped/unverified rather than
claimed as passing.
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
import time
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
DEFAULT_BINARY = REPO_ROOT / "target" / "debug" / "kasumi-browser"
SENTINEL_NAME = "kasumi-probe-sentinel.txt"
SCHEMA_PATH = REPO_ROOT / "src" / "storage" / "schema.sql"


def print_platform_disclosure() -> None:
    print(
        "PLATFORM DISCLOSURE: this probe launches a GUI debug build with CEF and is "
        "currently supported/recorded only on macOS development hosts. Windows and "
        "Linux runtime profile verification remain unexecuted here; Linux support is "
        "not available yet (launch gate) and must be disclosed as unverified."
    )


def schema_sql() -> str:
    text = SCHEMA_PATH.read_text(encoding="utf-8")
    # Run only table/index DDL; PRAGMAs are harmless but sqlite3 executescript
    # accepts them too.
    return text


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


def launch_app(
    binary: Path,
    data_dir: Path,
    cache_root: Path,
    profile_dir: Path | None,
    label: str,
    timeout: float,
) -> list[Path]:
    stdout_log = data_dir / f"probe-{label}-stdout.log"
    stderr_log = data_dir / f"probe-{label}-stderr.log"
    env = os.environ.copy()
    env["KASUMI_DATA_DIR"] = str(data_dir)
    env["RUST_LOG"] = "info"
    ready_marker = "TabManager initialized successfully"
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
            while time.monotonic() < deadline:
                if process.poll() is not None:
                    raise SystemExit(
                        f"probe {label}: app exited early with status {process.returncode}; "
                        f"see {stdout_log} and {stderr_log}"
                    )
                if profile_dir is not None:
                    found = profile_files(profile_dir)
                    if found:
                        # Give CEF a short window to finish writing profile files.
                        time.sleep(1.5)
                        found = profile_files(profile_dir)
                        break
                else:
                    combined = ""
                    for log in (stdout_log, stderr_log):
                        if log.is_file():
                            combined += log.read_text(encoding="utf-8", errors="replace")
                    if ready_marker in combined:
                        time.sleep(1.0)
                        break
                time.sleep(0.25)
            if profile_dir is not None and not found:
                raise SystemExit(
                    f"probe {label}: no persistent profile files appeared under "
                    f"{profile_dir} within {timeout:.0f}s"
                )
            if profile_dir is None:
                combined = ""
                for log in (stdout_log, stderr_log):
                    if log.is_file():
                        combined += log.read_text(encoding="utf-8", errors="replace")
                if ready_marker not in combined:
                    raise SystemExit(
                        f"probe {label}: app did not report {ready_marker!r} within "
                        f"{timeout:.0f}s; see {stdout_log} and {stderr_log}"
                    )
        finally:
            terminate_process_group(process)
    errors = profile_error_lines(cache_root / "chrome_debug.log")
    for log in (stdout_log, stderr_log):
        errors.extend(profile_error_lines(log))
    if errors:
        raise SystemExit(
            f"probe {label}: CEF logged profile-path rejection: {errors[:3]}"
        )
    return found


def write_sentinel(profile_dir: Path, label: str) -> Path:
    sentinel = profile_dir / SENTINEL_NAME
    sentinel.write_text(f"kasumi profile probe {label}\n", encoding="utf-8")
    return sentinel


def assert_no_legacy_layout(cache_root: Path) -> None:
    legacy = cache_root / "workspaces"
    if legacy.exists() or legacy.is_symlink():
        raise SystemExit(f"probe: unexpected legacy profile directory {legacy}")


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
    temp_root = Path(tempfile.mkdtemp(prefix="kasumi-profile-probe-"))
    data_dir = temp_root / "data"
    data_dir.mkdir(mode=0o700, parents=True)
    cache_root = data_dir / "cache"
    page_path = data_dir / "probe.html"
    page_path.write_text(
        "<!doctype html><title>Kasumi profile probe</title><p>probe</p>",
        encoding="utf-8",
    )
    probe_urls = {
        1: page_path.as_uri() + "?workspace=1",
        2: page_path.as_uri() + "?workspace=2",
    }
    db_path = data_dir / "kasumi_browser.db"
    try:
        # Launch 1: active workspace 1 (Shared) creates cache/shared profile.
        seed_database(db_path, active_workspace=1, probe_urls=probe_urls)
        print("Launch 1: active Shared workspace (workspace 1)")
        shared_files = launch_app(
            binary, data_dir, cache_root, cache_root / "shared", "shared", timeout
        )
        print(f"  cache/shared profile files: {len(shared_files)}")
        shared_sentinel = write_sentinel(cache_root / "shared", "shared")
        assert_no_legacy_layout(cache_root)

        # Launch 2: active Isolated workspace 2 creates cache/workspace-2 while
        # the Shared profile files/sentinel survive the relaunch.
        seed_database(db_path, active_workspace=2, probe_urls=probe_urls)
        print("Launch 2: relaunch with active Isolated workspace (workspace 2)")
        isolated_files = launch_app(
            binary,
            data_dir,
            cache_root,
            cache_root / "workspace-2",
            "isolated",
            timeout,
        )
        print(f"  cache/workspace-2 profile files: {len(isolated_files)}")
        if not shared_sentinel.is_file():
            raise SystemExit("probe: Shared profile sentinel did not survive relaunch")
        if not profile_files(cache_root / "shared"):
            raise SystemExit("probe: Shared profile files disappeared after relaunch")
        isolated_sentinel = write_sentinel(cache_root / "workspace-2", "isolated")
        assert_no_legacy_layout(cache_root)

        # Launch 3: relaunch again; both profiles must remain non-empty and
        # keep their persisted sentinels.
        seed_database(db_path, active_workspace=1, probe_urls=probe_urls)
        print("Launch 3: second relaunch (Shared active) verifying persistence")
        launch_app(binary, data_dir, cache_root, None, "shared-relaunch", timeout)
        if not shared_sentinel.is_file() or not isolated_sentinel.is_file():
            raise SystemExit("probe: profile sentinels did not survive second relaunch")
        shared_after = profile_files(cache_root / "shared")
        isolated_after = profile_files(cache_root / "workspace-2")
        if not shared_after or not isolated_after:
            raise SystemExit("probe: a persistent profile directory became empty")
        log_path = cache_root / "chrome_debug.log"
        errors = profile_error_lines(log_path)
        if errors:
            raise SystemExit(f"probe: CEF profile errors remain in log: {errors[:3]}")
        assert_no_legacy_layout(cache_root)
        print(
            f"PASS: Shared profile files={len(shared_after)}, "
            f"Isolated profile files={len(isolated_after)}, "
            "no 'Cannot create profile' errors, legacy layout absent"
        )
        print("Profile file samples:")
        for sample in (shared_after[:5] + isolated_after[:5]):
            print(f"  {sample.relative_to(data_dir)}")
        return 0
    finally:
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
    args = parser.parse_args()
    print_platform_disclosure()
    if platform.system() != "Darwin":
        print(
            "SKIPPED: real-profile probe is not executed on this platform "
            f"({platform.system()}); results are unverified here."
        )
        return 0
    return run_probe(args.binary, args.launch_timeout, args.keep_data_dir)


if __name__ == "__main__":
    raise SystemExit(main())
