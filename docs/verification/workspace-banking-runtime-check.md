# Workspace and Banking runtime verification

This checklist records the real-runtime evidence for workspace profile
persistence and the Banking workspace lifecycle. Unit tests cover policy and
state-machine logic; this document covers checks that require a live CEF
runtime or hands-on UI interaction.

## Automated seeded profile probe

Script: `scripts/verify-workspace-profiles.py`

What it does:

- Creates a fresh temporary data directory and seeds `kasumi_browser.db` with
  the schema, Shared workspace 1 (`Personal`), Isolated workspace 2 (preference
  override `isolated`), preferences, and session tabs.
- Launches the debug binary (`target/debug/kasumi-browser`) with the
  debug-only validated `KASUMI_DATA_DIR` override.
- Launch 1 has Shared workspace 1 active and asserts real persistent profile
  files are created under `<data_dir>/cache/shared`.
- Launch 2 relaunches with Isolated workspace 2 active and asserts
  `<data_dir>/cache/workspace-2` contains persistent profile files while the
  Shared profile files and a sentinel survive the relaunch.
- Launch 3 relaunches again and verifies both profile directories and their
  sentinels remain on disk.
- Asserts `cache/chrome_debug.log` has no `Cannot create profile at path`
  error and that no legacy `cache/workspaces` directory is created.

Run it from the repository root after building the debug binary:

```bash
cargo build --bin kasumi-browser --offline
python3 scripts/verify-workspace-profiles.py
```

### Recorded result (macOS development host)

- Date: 2026-12-24
- Host platform: `macOS-26.7.3-x86_64-i386-64bit-Mach-O` (development host,
  `target/debug/kasumi-browser`, debug build with `KASUMI_DATA_DIR` override)
- Probe result: **executed and passed**
  - Launch 1 (Shared active): `cache/shared` profile files: **112**
  - Launch 2 (Isolated active relaunch): `cache/workspace-2` profile files:
    **112**
  - Launch 3 (second relaunch, Shared active): **PASS** with Shared profile
    files **132**, Isolated profile files **114**, no `Cannot create profile`
    errors, legacy layout absent; both sentinels survived.
  - Profile file samples printed by the probe: `cache/shared/Affiliation
    Database`, `cache/shared/Affiliation Database-journal`,
    `cache/shared/ClientCertificates/LOCK`, `cache/shared/ClientCertificates/LOG`,
    `cache/shared/ClientCertificates/LOG.old`, `cache/workspace-2/Affiliation
    Database`, `cache/workspace-2/Affiliation Database-journal`,
    `cache/workspace-2/ClientCertificates/LOCK`, `cache/workspace-2/ClientCertificates/LOG`,
    and `cache/workspace-2/Code Cache/js/index`.
- Legacy layout (`cache/workspaces`): absent after all launches.
- CEF profile-path errors in `cache/chrome_debug.log` / launch logs: none
  observed.

### Platform disclosure

- **macOS:** probe executed on the development host. GUI-dependent manual
  checklist items below remain unrun unless explicitly marked.
- **Windows:** not executed in this environment; runtime profile layout and
  Banking UI/cleanup remain unverified on Windows.
- **Linux:** support is not available yet; every Linux launch exits through the
  deferred support-unavailable gate before CEF initializes. No Linux runtime
  claim is made.

## Manual Banking, credential lock-down, and cleanup checklist

These items are intentionally separated from the automated probe because they
require interactive UI/testing. Record each as run or unrun; do not claim an
unexecuted item as passed.

| # | Check | Expected | Status |
|---|---|---|---|
| 1 | Open **Banking** from the workspace dropdown or command palette. | Banking workspace appears with account-balance icon; it is not listed in Settings and not persisted across restart. | Unrun in this environment |
| 2 | Inspect `<data_dir>/cache/bank` while a Banking tab is live. | Dedicated `0700` profile directory exists with persistent profile files; Shared/Isolated profiles are untouched. | Unrun |
| 3 | Navigate a Banking tab to a sign-in page and check password/payment prompts. | `credentials_enable_service`, `autofill.profile_enabled`, and `autofill.credit_card_enabled` are false; password save and payment autofill/save prompts do not appear; optional autosignin/passkeys disabled when exposed. | Unrun |
| 4 | Verify app database isolation during Banking use. | Banking workspace/tabs/session/history/bookmarks/downloads/site-permission decisions are absent from `kasumi_browser.db`; Banking site-permission decisions stay in memory only. | Unrun (covered by fake-backed/unit tests, not live CEF) |
| 5 | Close the last Banking tab. | Asynchronous cleanup clears connections, HTTP cache, auth credentials, certificate exceptions, cookies, flushes the store, then removes `<data_dir>/cache/bank`; other workspace profile directories remain intact. | Unrun |
| 6 | Simulate exit with Banking cleanup pending (for example quit during cleanup or force a cleanup failure). | Bounded exit wait, one deduped native error toast, residue stays fail-closed, `<data_dir>/cache/.bank-cleanup-failure.txt` is written, and exit is nonzero. | Unrun (unit-tested with fake backend; live CEF callbacks unrun) |
| 7 | Relaunch after an exit cleanup failure, then try opening Banking. | Prior failure report surfaces once; stale `bank` residue is purged; a purge/symlink failure refuses Banking for that launch while normal/private spaces still work. | Unrun |
| 8 | Start with a legacy `<data_dir>/cache/workspaces` tree containing a floor and old report. | Floor and report move to `<data_dir>/cache/.workspace-id-high-water` and `.bank-cleanup-failure.txt`; legacy tree is removed; symlinks are quarantined and persistent/Banking spawns fail closed while private stays allowed. | Unrun live (covered by unit tests) |
| 9 | Open Shared and Isolated workspaces, set a cookie/localStorage value, quit and relaunch. | Shared and Isolated profiles persist separately with no cross-workspace cookie/storage leak; no CEF profile-path error is logged. | Partially covered by automated probe (profile file creation/persistence); interactive cookie isolation check unrun |

## Notes on scope

- The automated probe verifies profile creation, persistence across relaunch,
  and absence of CEF profile-path rejection. It does not exercise the Banking
  UI, credential preference readback, or CEF cleanup callbacks end to end;
  those remain manual/unverified items above.
- See `AGENTS.md` §2.4: whole-codebase `bmad-review` and `security-audit`
  reruns remain a maintainer/PO gate after user testing.
