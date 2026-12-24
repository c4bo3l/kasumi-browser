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
  the schema, Shared workspace 1 (`Personal`), Isolated workspace 2 and
  Isolated workspace 3 (preference overrides `isolated`), preferences, and one
  session tab per workspace pointing at the same loopback HTTP probe server
  (`127.0.0.1`, ephemeral port).
- Launches the debug binary (`target/debug/kasumi-browser`) with the
  debug-only validated `KASUMI_DATA_DIR` override and a debug-only exit-request
  file hook (`KASUMI_PROBE_EXIT_FILE`; compiled out of release builds) so each
  run performs the normal graceful shutdown and flushes CEF profile storage.
  On macOS the probe passes Chromium's `--use-mock-keychain` switch so cookie
  persistence is deterministic on unattended/dark-wake hosts; this exercises
  real CEF cookie/profile storage while OS-keychain integration is not
  exercised by the probe, and production launches keep the OS keychain.
- Launch 1 has Shared workspace 1 active and asserts real persistent profile
  files are created under `<data_dir>/cache/shared`, that neither
  `cache/workspace-2` nor `cache/workspace-3` exists (a Shared-only launch must
  not create an Isolated profile), and that the loopback page sets/reads
  `cookie` and `localStorage`.
- Launch 2 activates Isolated workspace 2 and asserts
  `<data_dir>/cache/workspace-2` contains persistent profile files while the
  Shared profile files and sentinel survive and `cache/workspace-3` is not
  created; the loopback page starts with empty cookie/localStorage (no Shared
  crossover) and sets Isolated 2 values.
- Launch 3 activates Isolated workspace 3 and asserts
  `<data_dir>/cache/workspace-3` contains persistent profile files while Shared
  and Isolated 2 survive; the loopback page starts with empty cookie/storage
  (no Shared or Isolated 2 crossover) and sets Isolated 3 values.
- Each profile page synchronously loads `/cache-probe.js`, which the loopback
  server serves with `Cache-Control: public, max-age=31536000, immutable` and
  counts per launch. The first visit in each fresh profile must hit the server
  once; after relaunch the same profile must serve the script from its own disk
  cache with zero server hits while the page reports `cache_loaded=1`.
- Launches 4, 5, and 6 relaunch Shared, Isolated 2, and Isolated 3
  respectively: each reuses only its own persisted cookie/localStorage token
  (no other profile's token is present), loads `/cache-probe.js` from its own
  disk cache with zero server hits, and keeps every profile directory and
  sentinel intact.
- Asserts `cache/chrome_debug.log` has no `Cannot create profile at path`
  error, that no launch crashes after writing profile/cookie state (graceful
  exit status 0 is required), and that no legacy `cache/workspaces` directory is
  created.

Run it from the repository root after building the debug binary:

```bash
cargo build --bin kasumi-browser --offline
python3 scripts/verify-workspace-profiles.py
```

### Recorded result (macOS development host, v0.24.4)

- Date: 2026-12-24
- Host platform: `macOS-26.7.3-x86_64-i386-64bit-Mach-O` (development host,
  `target/debug/kasumi-browser`, debug build with `KASUMI_DATA_DIR` override)
- Probe result: **executed and passed** (6 launches, Shared + two Isolated
  profiles)
  - Launch 1 (Shared active): `cache/shared` profile files: **134**;
    `/cache-probe.js` server hits: **1**; loopback probe confirmed Shared
    cookie/localStorage set and neither `cache/workspace-2` nor
    `cache/workspace-3` was created.
  - Launch 2 (Isolated 2 active): `cache/workspace-2` profile files: **134**;
    `/cache-probe.js` server hits: **1**; the page observed empty
    cookie/localStorage before writing Isolated 2 values (no Shared crossover);
    Shared files/sentinel survived and `cache/workspace-3` was not created.
  - Launch 3 (Isolated 3 active): `cache/workspace-3` profile files: **119** in
    the v0.24.4 verification rerun (**134** in the earlier recorded run; profile
    file counts vary slightly between runs); `/cache-probe.js` server hits:
    **1**; the page observed empty cookie/localStorage before writing Isolated
    3 values (no Shared or Isolated 2 crossover); Shared and Isolated 2
    files/sentinels survived.
  - Launch 4 (Shared relaunch): `/cache-probe.js` server hits: **0**
    (own disk cache); loopback page observed the persisted Shared
    cookie/localStorage value without Isolated tokens.
  - Launch 5 (Isolated 2 relaunch): `/cache-probe.js` server hits: **0**;
    loopback page observed the persisted Isolated 2 cookie/localStorage value
    without Shared or Isolated 3 tokens.
  - Launch 6 (Isolated 3 relaunch): `/cache-probe.js` server hits: **0**;
    loopback page observed the persisted Isolated 3 cookie/localStorage value
    without Shared or Isolated 2 tokens; final profile files: Shared **159**,
    Isolated 2 **159**, Isolated 3 **159**; no `Cannot create profile`
    errors; legacy `cache/workspaces` absent.
  - Profile file samples printed by the probe: `cache/shared/Account Web Data`,
    `cache/shared/Affiliation Database`, `cache/shared/BookmarkMergedSurfaceOrdering`,
    `cache/workspace-2/Account Web Data`, `cache/workspace-2/Affiliation Database`,
    `cache/workspace-2/BookmarkMergedSurfaceOrdering`,
    `cache/workspace-3/Account Web Data`, `cache/workspace-3/Affiliation Database`,
    `cache/workspace-3/BookmarkMergedSurfaceOrdering`.
- Legacy layout (`cache/workspaces`): absent after all launches.
- CEF profile-path errors in `cache/chrome_debug.log` / launch logs: none
  observed.
- Evidence note: this run used the probe's macOS `--use-mock-keychain` switch
  because the host was in dark wake and could not access the login keychain;
  real CEF profile directories, cookie/localStorage persistence, two-Isolated
  isolation, and HTTP disk-cache isolation/persistence were verified. OS
  keychain cookie-encryption behavior was not exercised by the probe.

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
| 9 | Open Shared and two Isolated workspaces, set a cookie/localStorage value, load a cacheable script, quit and relaunch each profile. | Shared and both Isolated profiles persist separately with no cross-workspace cookie/storage/cache leak; each profile reuses its own HTTP disk cache; no CEF profile-path error is logged. | Automated real-CEF loopback probe passed on macOS (6 launches, Shared + two Isolated workspaces, cookie/localStorage and `/cache-probe.js` HTTP-cache persistence/isolation); interactive UI click-through still unrun |
| 10 | Open a private-space tab, set cookies/localStorage, grant a permission decision, quit, and restart. | Private-space cookies, storage, cache, and permission decisions are discarded and nothing persists after restart; no private profile directory remains under `<data_dir>/cache`. | Unrun (owner-required / interactive required; private ephemeral isolation is covered by automated unit tests only) |

## Narrowed handler-wiring coverage (V-L4)

The previous record described several production-path tests more broadly than
the seams they exercise. The accurate handler-wiring coverage is:

- **Seam tests, not live CEF callback wiring:** `BrowserCreated` captured-bucket
  install/reject/requeue bookkeeping calls `bookkeep_browser_created` /
  `reject_created_browser` directly rather than delivering a live CEF
  `BrowserCreated` callback; DevTools create/display retention tests call the
  tracked seam helpers without a live CEF DevTools callback, and
  `close_all_browsers` tests have no live browser/DevTools handles to attach
  buckets in the real close loop.
- **Fake-backed segment and bridge seams:** partial segment-start cancellation
  exercises extracted schedule helpers with injected start failures rather than
  driving production `start_segment_requests`/`resume_segment_requests` failure
  paths; internal console bridge-token handling/rotation tests call the
  extracted handlers rather than `on_console_message`/`on_load_end` wiring; the
  find/notification token shims run under Node with per-load bridge tokens.
- **Live CEF `BrowserCreated`/DevTools callback wiring remains unverified /
  owner-required.** Those production call sites are reviewed in source only and
  are not claimed as runtime-validated by this checklist.

## Notes on scope

- The automated probe verifies real CEF profile creation, persistence across
  relaunch, absence of CEF profile-path rejection, two-Isolated workspace
  isolation, and loopback cookie + localStorage + HTTP disk-cache
  persistence/isolation across Shared and two Isolated profiles. It does not
  exercise the Banking UI, credential preference readback, OS keychain
  integration, or CEF cleanup callbacks end to end; those remain
  manual/unverified items above.
- Windows runtime remains unexecuted and Linux remains blocked behind the
  support-unavailable launch gate.
- `bmad-review` and `security-audit` whole-codebase outcomes for v0.24.4 are
  recorded as source-only in the epic reconciliation, with unrun
  runtime/owner/audit checks kept explicit in this checklist and the epic
  record.
