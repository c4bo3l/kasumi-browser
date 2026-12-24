# Workspace and Banking runtime verification

This checklist records the real-runtime evidence for workspace profile
persistence and the Banking workspace lifecycle. Unit tests cover policy and
state-machine logic; this document covers checks that require a live CEF
runtime or hands-on UI interaction.

## Automated seeded profile probe

Script: `scripts/verify-workspace-profiles.py`

What it does:

- Requires a debug build (refuses release/non-debug binaries: the probe checks
  the binary contains the debug-only `KASUMI_DATA_DIR` override marker and each
  launch logs that marker) and exits nonzero on non-macOS hosts unless
  `--allow-non-macos` is explicitly passed.
- Creates a fresh temporary data directory and seeds `kasumi_browser.db` with
  the schema, Shared workspace 1 (`Personal`), Isolated workspace 2 (preference
  override `isolated`), preferences, and session tabs pointing at a loopback
  HTTP probe server (`127.0.0.1`, ephemeral port).
- Launches the debug binary (`target/debug/kasumi-browser`) with the
  debug-only validated `KASUMI_DATA_DIR` override and a debug-only exit-request
  file hook (`KASUMI_PROBE_EXIT_FILE`; compiled out of release builds) so each
  run performs the normal graceful shutdown and flushes CEF profile storage.
- Launch 1 has Shared workspace 1 active and asserts real persistent profile
  files are created under `<data_dir>/cache/shared`, that `cache/workspace-2`
  does not exist (a Shared-only launch must not create the Isolated profile),
  and that the loopback page sets/reads `cookie` and `localStorage`.
- Launch 2 relaunches with Isolated workspace 2 active and asserts
  `<data_dir>/cache/workspace-2` contains persistent profile files while the
  Shared profile files and sentinel survive; the loopback page starts with
  empty cookie/localStorage (no Shared crossover) and sets Isolated values.
- Launch 3 relaunches with Shared active and verifies the Shared profile reuses
  its persisted cookie and localStorage value (and does not observe Isolated's
  values); Launch 4 relaunches with Isolated active and verifies Isolated reuses
  its own persisted cookie/localStorage without Shared crossover.
- Asserts `cache/chrome_debug.log` has no `Cannot create profile at path`
  error, that no launch crashes after writing profile/cookie state (graceful
  exit status 0 is required), and that no legacy `cache/workspaces` directory is
  created.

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
  - Launch 1 (Shared active): `cache/shared` profile files: **133**; the
    loopback probe confirmed Shared cookie/localStorage set and no
    `cache/workspace-2` directory was created.
  - Launch 2 (Isolated active relaunch): `cache/workspace-2` profile files:
    **134**; the loopback page observed empty cookie/localStorage before writing
    Isolated values (no Shared crossover), and Shared files/sentinel survived.
  - Launch 3 (Shared active relaunch): the loopback page observed the persisted
    Shared cookie/localStorage value before and after, without Isolated's value;
    both profile directories remained non-empty and both sentinels survived.
  - Launch 4 (Isolated active relaunch): the loopback page observed the
    persisted Isolated cookie/localStorage value without Shared's value; final
    profile files: Shared **158**, Isolated **158**; no `Cannot create profile`
    errors; legacy `cache/workspaces` absent.
  - Profile file samples printed by the probe: `cache/shared/Account Web Data`,
    `cache/shared/Affiliation Database`, `cache/shared/BookmarkMergedSurfaceOrdering`,
    `cache/workspace-2/Account Web Data`, `cache/workspace-2/Affiliation Database`,
    `cache/workspace-2/BookmarkMergedSurfaceOrdering`.
- Legacy layout (`cache/workspaces`): absent after all launches.
- CEF profile-path errors in `cache/chrome_debug.log` / launch logs: none
  observed.

### Platform disclosure

- **macOS:** probe executed on the development host. GUI-dependent manual
  Banking/credential/cleanup checklist items below remain unrun unless
  explicitly marked.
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
| 1 | Open **Banking** from the workspace dropdown or command palette. | Banking workspace appears with account-balance icon; it is not listed in Settings and not persisted across restart. | Unrun in this environment (owner-required / interactive required) |
| 2 | Inspect `<data_dir>/cache/bank` while a Banking tab is live. | Dedicated `0700` profile directory exists with persistent profile files; Shared/Isolated profiles are untouched. | Unrun (owner-required / interactive required) |
| 3 | Navigate a Banking tab to a sign-in page and check password/payment prompts. | `credentials_enable_service`, `autofill.profile_enabled`, and `autofill.credit_card_enabled` are false; password save and payment autofill/save prompts do not appear; optional autosignin/passkeys disabled when exposed. | Unrun (owner-required / interactive required; credential policy is unit-tested with fake sink only) |
| 4 | Verify app database isolation during Banking use. | Banking workspace/tabs/session/history/bookmarks/downloads/site-permission decisions are absent from `kasumi_browser.db`; Banking site-permission decisions stay in memory only. | Unrun live (covered by fake-backed/unit tests, not live CEF) |
| 5 | Close the last Banking tab. | Asynchronous cleanup clears connections, HTTP cache, auth credentials, certificate exceptions, cookies, flushes the store, then removes `<data_dir>/cache/bank`; other workspace profile directories remain intact. | Unrun (owner-required / interactive required; fake-backed unit tests only) |
| 6 | Simulate exit with Banking cleanup pending (for example quit during cleanup or force a cleanup failure). | Bounded exit wait, one deduped native error toast, residue stays fail-closed, `<data_dir>/cache/.bank-cleanup-failure.txt` is written, and exit is nonzero. | Unrun (unit-tested with fake backend; live CEF callbacks unrun) |
| 7 | Relaunch after an exit cleanup failure, then try opening Banking. | Prior failure report surfaces once; stale `bank` residue is purged; a purge/symlink failure refuses Banking for that launch while normal/private spaces still work. | Unrun (owner-required / interactive required; unit-tested only) |
| 8 | Start with a legacy `<data_dir>/cache/workspaces` tree containing a floor and old report. | Floor and report move to `<data_dir>/cache/.workspace-id-high-water` and `.bank-cleanup-failure.txt`; legacy tree is removed; symlinks are quarantined and persistent/Banking spawns fail closed while private stays allowed. | Unrun live (covered by unit tests) |
| 9 | Open Shared and Isolated workspaces, set a cookie/localStorage value, quit and relaunch. | Shared and Isolated profiles persist separately with no cross-workspace cookie/storage leak; no CEF profile-path error is logged. | Automated real-CEF loopback probe passed on macOS (4 launches, cookie/localStorage persistence and isolation); interactive UI click-through still unrun |

## Notes on scope

- The automated probe verifies real CEF profile creation, persistence across
  relaunch, absence of CEF profile-path rejection, and loopback cookie +
  localStorage persistence/isolation across Shared and Isolated profiles. It
  does not exercise the Banking UI, credential preference readback, or CEF
  cleanup callbacks end to end; those remain manual/unverified items above.
- Windows runtime remains unexecuted and Linux remains blocked behind the
  support-unavailable launch gate.
- See `AGENTS.md` §2.4: whole-codebase `bmad-review` and `security-audit`
  reruns remain a maintainer/PO gate after user testing.
