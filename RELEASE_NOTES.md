# Kasumi Browser Release Notes

All notable changes to Kasumi Browser are documented here. The project follows SemVer, and every batch of changes bumps the version as required by [AGENTS.md](AGENTS.md).

---

## v0.29.0 — Unreleased

### Added

- Chromium `chrome://` settings and diagnostics page handling (story [#53](https://github.com/c4bo3l/kasumi-browser/issues/53), epic [#35](https://github.com/c4bo3l/kasumi-browser/issues/35), E07-REQ-01 through E07-REQ-08, OKR-7, INV-8): a new pure `src/browser/chrome_pages.rs` module owns the static CEF 158 allowlist (`chrome://version`, `chrome://gpu`, `chrome://net-internals`, `chrome://net-export`, `chrome://webrtc-internals`, `chrome://media-internals`, `chrome://histograms`, `chrome://tracing`, `chrome://accessibility`, `chrome://serviceworker-internals`, `chrome://indexeddb-internals`, `chrome://blob-internals`, `chrome://system`, `chrome://license`, `chrome://webui-hosts`) with native labels and descriptions, `ChromePage`, URL classification helpers, and native explanation reason helpers. The module has no filesystem or browser-profile access and never reads or imports an installed Chrome profile.
- Native command palette rows for every supported `chrome://` page in both the empty-query list and filtered results (matching label, URL, or description), with `CommandAction::OpenChromePage { url }` navigating the active tab or opening a new tab when none is active. Omnibox entry leaves `chrome://` URLs unchanged.
- Native explanation interstitials reusing the existing shared interstitial with `InterstitialKind { MaliciousSite, UnsupportedChromePage, ChromePageLoadFailed }`: unsupported or malformed `chrome://` URLs (`chrome://settings`, `chrome://extensions`, unknown hosts, in-page chrome links) are intercepted before CEF spawn/load and explained natively while naming the requested URL, with `chrome://settings` pointing to Kasumi's native Settings instead of fabricated WebUI; supported-page main-frame load failures emit `BrowserEvent::ChromePageLoadFailed` with URL/error detail and clear pending retries. Dismissal returns to the previous page or home, and the existing malicious-site interstitial copy is preserved.
- Generation-checked `BrowserEvent::ChromePageUnsupported` and `ChromePageLoadFailed` handling in `TabManager`, UI navigation/focus/spawn interception at `UiAction::Navigate`, `focus_tab`, and `drain_browser_spawns` before any CEF spawn, history/title suppression for `chrome://` pages, supported-`chrome://`-only session restore (`sanitize_restored_url`), and memory-only private-space behavior.

### Changed

- `TabRequestHandler` now carries its browser `generation` and `decide_before_browse` keeps Banking policy first before canceling non-Banking main-frame unsupported `chrome://` navigations; supported `chrome://` URLs pass through to CEF. `TabLoadHandler::on_load_error` emits load-failure events only for main-frame supported `chrome://` pages via a pure testable helper.
- Added `docs/verification/chrome-settings-runtime-check.md` with the automated source-level evidence inventory and manual live-CEF rows (supported pages from omnibox/palette in normal and private tabs, unsupported `chrome://settings`/`chrome://extensions` explanation and in-page link, forced load failure, private restart, no Chrome profile access) all explicitly **Unrun / owner-required**; updated README, ROADMAP (Latest/Done story #53, removed Pending row, Epic #35 completion gate recorded after whole-codebase 3-lens `bmad-review` and source-only `security-audit` remediation with explicit deferred decisions), the connection-safety threat model and runtime checklist, and bumped package, canonical `AGENTS.md` snippet, README, release notes, installer default, lockfile, threat-model applies-to version, and connection-safety checklist note from `0.28.1` to `0.29.0`. Added `chrome_settings_docs_and_roadmap_couple_to_release` coupling test and `settings_access_*` source-level tests. Completion-gate remediation hardened Banking chrome navigation/popup/palette blocking, supported/unsupported popup routing, bounded view-source/chrome URL handling, Banking-safe dismissal/no-reload rules, pending chrome target lifecycle, bookmark UI/normalization, and per-kind interstitial rendering.
- Linux support is not available yet: launches remain blocked behind the fail-closed support-unavailable gate before CEF initializes; the deferred `chrome-sandbox` (`root:root` mode `4755`), X11/XWayland groundwork, and staging documentation remain unchanged.

### Verification

- `cargo fmt --all -- --check` — clean.
- `cargo test --lib --offline settings_access` — **53 passed, 0 failed** source-level suite covering allowlist/classification/explanation helpers/no-profile module purity, bounded view-source handling, CEF request-handler/load-handler/popup seams, Banking isolation, TabManager interception/history/restore/private/generation/load-failure/pending-target behavior, dismissal rules, palette listing/filtering/actions, omnibox resolution, bookmark normalization/UI, and interstitial copy/outside-click per kind.
- `cargo test --all-targets --offline` — **828 lib tests and 40 bundle tests passed, 0 failed**, including `chrome_settings_docs_and_roadmap_couple_to_release`.
- Manual live-CEF checks remain explicitly unrun/owner-required in [docs/verification/chrome-settings-runtime-check.md](docs/verification/chrome-settings-runtime-check.md); automated settings-access tests are source-level evidence only and no PASS claim is recorded for live runtime behavior. Epic [#35](https://github.com/c4bo3l/kasumi-browser/issues/35) completion gate is recorded with no blocking/high findings remaining and explicit deferred medium/low/needs-validation decisions; live checks remain unrun/owner-required.

---

## v0.28.1 — Unreleased

### Changed

- Added the planned P2 **Tor-routed private workspace** roadmap row (epic [#107](https://github.com/c4bo3l/kasumi-browser/issues/107), stories [#108](https://github.com/c4bo3l/kasumi-browser/issues/108)/[#109](https://github.com/c4bo3l/kasumi-browser/issues/109)): an ephemeral Tor workspace using an embedded Tor SOCKS5 proxy with `.onion` access, a fail-closed kill switch, connecting/circuit-ready status with queued navigations, non-proxied WebRTC UDP/geolocation/display-capture/persistent-storage/Service-Worker restrictions, memory-only data, New Identity, and explicit Tor-routed (not Tor-Browser-grade anonymity) labelling.
- Bumped package, canonical `AGENTS.md` snippet, README, release notes, installer default, lockfile, threat-model applies-to version, and connection-safety checklist note from `0.28.0` to `0.28.1`. Documentation-only change; no runtime behavior changed.
- Linux support is not available yet: launches remain blocked behind the fail-closed support-unavailable gate before CEF initializes; the deferred `chrome-sandbox` (`root:root` mode `4755`), X11/XWayland groundwork, and staging documentation remain unchanged.

### Verification

- `cargo test --all-targets --offline` — version/documentation coupling tests refreshed for v0.28.1.
- Manual runtime checks remain unchanged and explicitly unrun/owner-required in [docs/verification/url-reputation-runtime-check.md](docs/verification/url-reputation-runtime-check.md).

---

## v0.28.0 — Unreleased

### Added

- Main-frame URL reputation and malicious-navigation blocking (story [#65](https://github.com/c4bo3l/kasumi-browser/issues/65), epic [#34](https://github.com/c4bo3l/kasumi-browser/issues/34)): main-frame HTTP(S) resource loads now defer asynchronously in CEF `ResourceRequestHandler::on_before_resource_load` (`ReturnValue::CONTINUE_ASYNC`) and emit `BrowserEvent::ReputationCheckRequested` to the UI thread; the dedicated `kasumi-reputation` worker owns an immutable `ReputationSnapshot` and performs all feed parsing, SQLite queueing, local directory scanning, and optional remote lookup off CEF UI/IO threads. Cached threat-feed entries (`host:<lowercase host>` or `urlhash:<sha256 hex>` with source label) live in SQLite `threat_feed_entries`, are replaced atomically on update, and reload at startup before the UI loop.
- Native malicious-navigation interstitial in the shared overlay: opaque full-screen backdrop and centered card naming the sanitized/truncated blocked URL, verdict source, and reason with **Back to safety** (`UiAction::DismissInterstitial`), modal inclusion in `has_modal_overlay`, priority above other overlays/toasts, and no WebUI/interstitial HTML page. A matched navigation cancels the deferred CEF load and keeps the tab URL on the blocked target (never a visible `about:blank`), does not record history, and clears/returns to the previous page or home on dismissal.
- Optional user-supplied Safe Browsing/Web Risk hashed-prefix lookup: Settings → General → Privacy exposes a password-masked API key, an optional absolute http/https proxy endpoint, and a **Reload local threat feeds** button (`UiAction::ReloadThreatFeeds`). The worker sends only the first four SHA-256 bytes as base64url (no padding) plus repeated `threatTypes` query parameters (`MALWARE`, `UNWANTED_SOFTWARE`, `SOCIAL_ENGINEERING`); the user key is attached only in curl config on stdin (`--max-time` and `--max-filesize` bound transport, stdout/stderr reads are bounded), never argv or logs, and no shared API key is embedded in shipped source/build/config (INV-11). Empty key with a proxy endpoint still performs lookup. Raw Settings text drafts preserve partial proxy/key typing while valid values autosave; `BrowserPreferences`/`ChromeState` `Debug` output redacts the key.
- Local feed reload scans `<data_dir>/threat-feeds/*.txt` on the worker with a bounded per-file size; missing, empty, oversized, or unreadable directories keep the prior snapshot and report a non-fatal native toast. Supported formats include host lists, hosts-file `0.0.0.0 host` lines, `||host^`, `host:`/`sha256:` entries, and full URLs (host-only URLs become host entries; path/query URLs become canonical URL hashes). Feed updates wait for confirmed SQLite persistence before swapping the snapshot or showing a success toast (keep prior snapshot + error toast on save failure), and apply to the next navigation lookup.
- Lifecycle hardening: pending reputation callbacks are canceled exactly once on tab close/hibernate/rehome/workspace-delete/shutdown, late verdicts are ignored, stale browser generations are discarded, a timeout sweep cancels stuck pending checks fail-closed, blocked initial-navigation watchdogs are cleared and an existing interstitial is retained across replacement checks, missing-callback/channel-failure paths emit a fail-closed event so the native interstitial shows instead of blank, and an unavailable/closed worker cancels into a fail-closed native interstitial instead of hanging or panicking. Reputation shutdown is non-blocking from the UI loop, cancels in-flight curl promptly, lets queued feed updates persist before WAL flush, and polls completion from the shutdown tick loop. Dismissing **Back to safety** restores/navigates to the remembered pre-block page URL/title (falling back to home only when unavailable). Remote failures/timeouts preserve the local verdict (local matches stay blocked; unmatched URLs stay allowed) and log only a host-only target plus a key-redacted short error. No `.unwrap()`/`.expect()` in runtime paths, no new crate dependencies, and adblock subresource blocking/normal unmatched navigation stay unchanged.

### Changed

- Bumped package, canonical `AGENTS.md` snippet, README, release notes, installer default, lockfile, threat-model applies-to version, and connection-safety checklist evidence note from `0.27.0` to `0.28.0`.
- Synced `ROADMAP.md` to move URL reputation and malicious-domain blocking from Pending P1 to In progress / Story #65 with source-level evidence and unrun/owner-required live CEF runtime items (preserving the user's separate P2 Tor-workspace roadmap row).
- Review remediation patched all 10 quick-review findings: blocked-initial watchdog/interstitial retention, workspace-delete pending callback/interstitial/generation cleanup, previous-page return target, raw Settings draft preservation, redacted `BrowserPreferences`/`ChromeState` Debug, non-blocking interruptible reputation shutdown with queued persistence ordering, repeated Web Risk `threatTypes` parameters, bounded remote stdout/stderr reads, fail-closed missing-callback interstitial event, and confirmed SQLite feed-save acknowledgements before success toasts.
- Completion-gate remediation hardened the source-only whole-codebase review/security findings: API keys require HTTPS endpoints (keyless proxy-only configuration may use loopback HTTP), non-HTTPS/invalid proxies fail closed to local feeds, the curl subprocess uses a fixed platform path instead of `PATH`, Private and Banking workspaces skip remote hash-prefix lookup while retaining local-feed blocking, path/option-specific `||` adblock feed lines are not widened into host blocks, initial-navigation retries skip tabs with pending reputation checks, omnibox navigation preserves the displayed previous page as the Back-to-safety return target, an existing interstitial is retained until explicit dismissal (page-initiated allowed navigations are canceled while it is shown), timeout sweeps ignore stale/hibernated tabs, Stop cancels pending checks, and bounded shutdown elapsed time limits reputation-worker waits; `BrowserPreferences` Debug redacts proxy configuration values.
- Added [docs/verification/url-reputation-runtime-check.md](docs/verification/url-reputation-runtime-check.md) with an automated source-level evidence inventory and manual live-CEF/Settings/interstitial/feed-reload/hashed-prefix/thread-inspection rows all explicitly **Unrun / owner-required**; linked the new scope and runtime checklist from [docs/connection-safety-threat-model.md](docs/connection-safety-threat-model.md) and [docs/verification/connection-safety-runtime-check.md](docs/verification/connection-safety-runtime-check.md).
- Linux support is not available yet: launches remain blocked behind the fail-closed support-unavailable gate before CEF initializes; the deferred `chrome-sandbox` (`root:root` mode `4755`), X11/XWayland groundwork, and staging documentation remain unchanged.

### Verification

- `cargo fmt --all -- --check` — clean.
- `cargo test --lib --offline browser::reputation` — 20 passed, 0 failed (feed parsing, snapshot lookup/isolation, fixture malicious-domain interstitial verdict, update-next-navigation, hashed-prefix-only remote request with repeated threatTypes, empty-key proxy lookup, remote failure/timeout local verdict, key-redacted logs, bounded remote reads, interruptible curl, non-blocking shutdown with queued persistence, confirmed SQLite save failure rollback, no embedded key, named worker thread/off-thread, missing/empty directory keep-prior, local reload persistence/bounds, unavailable worker fail-closed).
- `cargo test --lib --offline browser::adblocker` — 27 passed, 0 failed (existing adblock plus main-frame HTTP(S) reputation deferral helper and handler-seam `CONTINUE_ASYNC`/fail-closed `CANCEL`/missing-callback interstitial event tests).
- `cargo test --lib --offline browser::hibernation` — 223 passed, 0 failed (existing tests plus TabManager block/interstitial/never-about:blank/no-history, allowed navigation, close/hibernate/rehome/workspace-delete/shutdown pending callback cancellation, stale-generation and timeout fail-closed paths, blocked-initial watchdog/interstitial retention, previous-page dismissal return, non-blocking shutdown, feed update/reload-next-navigation, worker-thread off-thread wake, unavailable worker, fail-closed event, dismiss action).
- `cargo test --lib --offline events::tests` — 28 passed, 0 failed (reputation events/verdict/callback/Debug/non-droppable/ordering and UI action coverage).
- `cargo test --lib --offline storage::db::tests` — 33 passed, 0 failed (`threat_feed_entries` schema table, atomic replace/rollback, load round trip, confirmed save ack success/failure/worker round trip).
- `cargo test --lib --offline config::tests` — 24 passed, 0 failed (Web Risk preference defaults/normalization/bounds/validators/secret-safe Debug/legacy JSON/proxy-only).
- `cargo test --lib --offline ui::chrome::tests` — 153 passed, 0 failed (interstitial modal/sanitize/opaque card/Escape dismissal, Settings privacy fields/password mask/partial-proxy draft preservation/reload action mapping/render, redacted ChromeState Debug).
- `cargo check --all-targets --offline` — passed with no warnings.
- `cargo test --all-targets --offline` — 775 lib tests and 39 bundle tests passed, 0 failed (64 new lib tests plus 1 new docs/roadmap coupling bundle test).
- Version consistency check from `.github/workflows/pr.yml` at `0.28.0` — passed (`Cargo.toml`, `AGENTS.md`, `README.md`, `RELEASE_NOTES.md`, installer default, `Cargo.lock`, and release-line docs all match).
- Manual live-CEF/runtime checks (main-frame interception, native interstitial visible instead of `about:blank`, feed reload/startup persistence, optional real hashed-prefix lookup, `kasumi-reputation` thread/UI pump observation, Settings interaction) remain explicitly unrun/owner-required in [docs/verification/url-reputation-runtime-check.md](docs/verification/url-reputation-runtime-check.md); automated tests are source-level evidence only and no PASS claim is recorded for live runtime behavior.

---

## v0.27.0 — Unreleased

### Added

- Download quarantine and asynchronous scan verdicts (epic #33, story [#58](https://github.com/c4bo3l/kasumi-browser/issues/58)): completed transfers now stage under the owner-only sibling directory `<data_dir>/quarantine` and show the new **Scanning** download state while the intended final destination stays absent. `DownloadScanPolicy` carries the scan deadline, maximum scan bytes, timeout/large-file verdicts (fail-closed Block by default), and platform mode; the dedicated `kasumi-download-scan` worker evaluates each job off CEF UI/IO threads, applies the configured verdict, and emits owned `BrowserEvent::DownloadScanCompleted { download_id, generation, outcome }` events guarded by generation ids.
- Platform hooks selected by policy: macOS writes `com.apple.quarantine` via `/usr/bin/xattr -w com.apple.quarantine <payload> <file>` with a valid flags/timestamp/agent/UUID payload; Windows writes Mark-of-the-Web `[ZoneTransfer]\r\nZoneId=3\r\n` to `<file>:Zone.Identifier` or invokes Defender `MpCmdRun.exe -Scan -ScanType 3 -File <path>` and maps exit code `0`/`2`/other to clean/infected/failure; Linux submits files with `zINSTREAM` over a configured local `clamd` TCP/Unix endpoint and parses `OK`/`FOUND`/errors (unconfigured, unreachable, or malformed responses fail closed).
- New `Scanning` and `Blocked` download states, `DownloadNotificationKind::Blocked`, blocked native toast text, `Scanning`/`Blocked` labels/colors, in-flight summary/badge treatment for Scanning, failed summary treatment for Blocked, no progress bar for Scanning/Blocked, and no Open file/Show in folder controls for Blocked (Retry remains available).

### Changed

- Auto-save CEF destinations are redirected to a quarantine file in the `DownloadBefore` UI continuation while the intended final destination stays recorded as `full_path` and the quarantine location is mirrored in `temp_path`; Save-As captures the dialog-chosen path as the final destination. Parallel segmented transfers write their part file and finalize inside quarantine, and only the scan worker performs the quarantine-to-final move (`finalize_staged_file` reusing hard-link no-overwrite and explicit Save-As replace semantics, with a sibling-staged copy fallback when the quarantine and destination are on different volumes). Non-segmentable Save-As completions move the CEF-written file into quarantine through the worker (`source_at_final`) before scanning so a blocked file never remains at its final destination.
- Clean verdicts apply the platform hook and move the file to its final destination (Completed + completion toast); infected, timeout-blocked, oversized-blocked, backend-failure, worker-spawn-failure, hook-failure, and metadata-error verdicts keep the file quarantined and mark the row Blocked + blocked toast (never Completed); final-destination race/finalize failures demote to Interrupted + Failed as before. Shutdown stops the scan worker before any final move, marks in-memory scanning rows Blocked, and startup normalizes stale `scanning` rows to `blocked` (and clear-finished includes `blocked`). Private/Banking SQLite privacy, segmented HTTP pause/resume/cancel/retry, and Banking cleanup are preserved.
- Review remediation: Save-As source-at-final transfers now stay InProgress until the worker confirms the quarantine move (`DownloadScanQuarantined`) before entering Scanning, and move/cancel failures remove leftover final/quarantine paths fail-closed; blocked CEF completions clean written paths off-thread; cross-volume finalization re-applies the platform hook to the staged destination before publish; quarantine root preflight and Banking/quarantine file cleanup run before the UI loop or on the background worker rather than the UI thread; Banking cleanup cancels in-flight scans with per-job tokens and removes quarantined/final paths for every Banking row state; shutdown polls/joins the coordinator and gates finalization so no scan finalizes after shutdown; rejected quarantine paths are never passed to CEF; per-download Save-As mode is captured at `DownloadBefore`; Windows cross-device replacement checks the error before deleting an existing destination; clamd uses the configured policy timeout; and failed cross-volume source opens clean up staging temp files.
- Linux support is not available yet: launches remain blocked behind the fail-closed support-unavailable gate before CEF initializes; the deferred `chrome-sandbox` (`root:root` mode `4755`), X11/XWayland groundwork, and staging documentation remain unchanged.
- Updated `README.md` and added [docs/verification/download-quarantine-runtime-check.md](docs/verification/download-quarantine-runtime-check.md) with an automated source-level evidence inventory and per-platform manual smoke rows (clean/infected/oversized/timeout, final-destination withholding, Scanning/Blocked UI, macOS xattr, Windows MOTW/Defender, Linux `clamd`) all explicitly **unrun/owner-required**; synced `ROADMAP.md` to move Download quarantine and scanning to In progress with story #58 evidence; bumped package, canonical `AGENTS.md` snippet, README, release notes, installer default, lockfile, threat-model applies-to version, and connection-safety checklist evidence note from `0.26.11` to `0.27.0`.

### Verification

- `cargo fmt --all -- --check` — clean.
- `cargo test --lib --offline browser::download_scan` — 21 passed, 0 failed (policy/verdict/platform/worker/protocol fixture tests, including a macOS filesystem read-back check of the written `com.apple.quarantine` xattr, source-at-final cancellation cleanup, and shutdown move-into-quarantine/no-finalize coverage).
- `cargo test --lib --offline browser::hibernation` — 208 passed, 0 failed (existing tests plus new quarantine/scan integration, CEF interception, Save-As source-at-final, captured Save-As mode, shutdown, worker-spawn-failure, unusable-quarantine-directory, and stale-seed tests).
- `cargo test --lib --offline events::tests` — 26 passed, 0 failed.
- `cargo test --lib --offline storage::db::tests` — 29 passed, 0 failed.
- `cargo test --lib --offline ui::chrome::tests` — 147 passed, 0 failed.
- `cargo check --all-targets --offline` — passed with no warnings.
- `cargo test --lib --offline browser::parallel_download` — 20 passed, 0 failed (includes the cross-volume finalize hook-preservation/no-overwrite/replace tests).
- `cargo test --all-targets --offline` — 711 lib tests and 38 bundle tests passed, 0 failed (21 new `browser::download_scan` tests, 10 new `browser::hibernation` tests, extended events/storage/chrome coverage, and new cross-volume finalize helper tests).
- Version consistency check from `.github/workflows/pr.yml` at `0.27.0` — passed (`Cargo.toml`, `AGENTS.md`, `README.md`, `RELEASE_NOTES.md`, installer default, `Cargo.lock`, and release-line docs all match).
- Manual platform smoke (E05-REQ-13) remains explicitly unrun/owner-required in [docs/verification/download-quarantine-runtime-check.md](docs/verification/download-quarantine-runtime-check.md); automated tests are source-level evidence only and no PASS claim is recorded for macOS xattr, Windows MOTW/Defender, or Linux `clamd` app runtime behavior.

## v0.26.11 — Unreleased

### Changed

- Moved Banking connection policy (navigation classifier, plain-HTTP upgrade, frame-main fallback, outcome/event mapping, certificate-error reason/event, three-attempt cap, pending-watchdog retarget, and Banking spawn/upgrade normalization) into the owning `src/browser/hibernation/banking.rs` module; `TabRequestHandler` in `src/browser/adblocker.rs` is now a thin CEF adapter while Banking upgrade, block, and certificate-error decisions and cancel codes stay unchanged.
- Redacted Banking URLs from logs: blocked and upgraded Banking navigation logs now contain only tab id, scheme, host, and reason (`Banking connection blocked for tab ...: scheme=... host=... reason=...` / `Banking upgraded plain-HTTP navigation for tab ...: scheme=... host=... reason=plain-HTTP-to-HTTPS`); all other Banking URL trace sites (spawn normalization/queue/spawn, recovery, initial-navigation retry, committed navigation, closed-tab reopen, load-end/load-error/favicon logs, favicon loaded, adblock debug URL) omit path, query, fragment, port, and userinfo, and malformed/empty URLs log at most a safe scheme token and empty host. Normal-workspace logs keep their existing URL text.
- Scoped and deduplicated Banking certificate-error toasts: at most one Banking error toast is shown per Banking navigation (the per-navigation marker resets on a new navigation/commit), and certificate-error toasts appear only while the originating Banking workspace is active; subresource certificate errors never produce a top-level Banking toast (CEF hard-denies non-main-frame certificate errors before `on_certificate_error`, and the handler seam also rejects non-main-frame events). Non-certificate Banking block toasts keep their existing behavior.
- Surfaced CEF mixed-content status: `ConnectionSecurity::Https` now carries `MixedContent::{None, Displayed, Ran}` mapped from `Sslstatus::content_status()`, the active tab re-reads its visible SSL content status once per watchdog tick so late-reported mixed content refreshes without another navigation, and the connection tooltip appends `· displayed insecure content` or `· ran insecure content` when reported; valid HTTPS (`HTTPS · TLS 1.3/1.2 · certificate valid|error`) and plain HTTP (`Not secure · HTTP`) tooltip text is unchanged.
- Split the 8,952-line `src/browser/hibernation/tests.rs` along existing module boundaries into `hibernation/tests.rs` (core), `hibernation/banking/tests.rs`, and `hibernation/workspace_state/tests.rs`, with shared fixtures in `hibernation/test_support.rs`; all 186 pre-split test names and 1,151 assertion macros are preserved, and new tests cover redacted logs, certificate-toast scoping/deduplication, subresource certificate-error silence, mixed-content mapping/tooltip, and handler seams.
- Updated `README.md`, `docs/connection-safety-threat-model.md`, and `docs/verification/connection-safety-runtime-check.md` to state the Banking redaction, toast scoping, mixed-content tooltip, and Banking policy ownership; extended release-coupling tests to pin the v0.26.11 documentation and roadmap row. These new behaviors are source-level/helper-test evidence only; live CEF verification of the new tooltip, toast, and log behavior remains unrun/owner-required.
- Bumped the package, canonical spec, README, release notes, installer default, lockfile, threat-model applies-to version, and connection-safety checklist evidence note from `0.26.10` to `0.26.11`; synced `ROADMAP.md` with story #93 and the source-level/unrun evidence level.
- Linux support is not available yet: launches remain blocked behind the fail-closed support-unavailable gate before CEF initializes; the deferred `chrome-sandbox` (`root:root` mode `4755`), X11/XWayland groundwork, and staging documentation remain unchanged.

### Verification

- `cargo fmt --all -- --check` — clean.
- `cargo test --all-targets --offline` — 676 lib tests and 37 bundle tests passed, 0 failed (665 pre-existing lib tests plus 11 new tests for Banking log redaction, certificate-toast scoping/deduplication, subresource certificate-error silence, mixed-content mapping/tooltip/periodic refresh, handler log helpers, and event-pump logging; 7 Banking policy tests moved from adblocker to the Banking module without loss).
- `cargo test --lib --offline browser::hibernation::banking` — 53 passed, 0 failed.
- `cargo test --lib --offline browser::adblocker` — 22 passed, 0 failed; `cargo test --lib --offline connection_security` — 6 passed, 0 failed.
- `python3 -m unittest discover -s scripts -p 'test_verify_connection_safety.py' -v` — 27 passed.
- Version consistency check from `.github/workflows/pr.yml` at `0.26.11` — passed.
- Hibernation test-split parity audit — all 186 pre-split test names preserved and 1,151 pre-existing assertion macros retained across the split files plus shared support module; new requirement tests added separately (the hibernation module now runs 199 tests: the 186 pre-split tests, 7 Banking policy tests moved from adblocker, 5 new Banking tests, and 1 core connection-refresh test).
- Live CEF verification of the new mixed-content tooltip, certificate-toast scoping, and Banking log redaction remains unrun/owner-required; these tests are helper/source-level evidence only.

---

## v0.26.10 — Unreleased

### Changed

- Added source-level handling for the Windows native chrome blank-out report ([#102](https://github.com/c4bo3l/kasumi-browser/issues/102)): recoverable wgpu surface skips now follow a typed skip policy — `Lost` recreates the surface with `Instance::create_surface()` before configuring it (a recreation failure logs a warning and still schedules a bounded retry), `Outdated` reconfigures the existing surface, `Timeout` retries without reconfiguring, `Occluded` waits for platform exposure, and `Validation` logs a warning and skips. Retryable skips schedule a bounded exponential backoff deadline (initial 50 ms, doubling to a 1 s cap, reset on a successful frame) exposed through `ChromeRenderer::take_due_surface_retry` / `next_surface_retry_deadline` and folded into `next_loop_deadline` and the Windows `WaitUntil` redraw scheduling so idle chrome repaints without unrelated input and without spinning at full speed. Windows also schedules a one-second idle keepalive chrome presentation through the same `WaitUntil` deadline so DWM/DXGI content loss or a stale idle swapchain present repairs itself without input even when no surface-skip status is reported. Every skip and recovery logs at debug-or-higher (`Lost`/`Outdated`/`Timeout`/`Occluded` at debug, `Validation` at warn) once per state transition to avoid per-frame flooding, and non-Windows overlay surfaces map retryable skips to `OverlayPaintOutcome::Retry`.
- Added a vendored `vendor/wgpu-hal` DX12 backend patch (via `[patch.crates-io] wgpu-hal = { path = "vendor/wgpu-hal" }`) so every bind group owns a private CPU descriptor heap instead of reusing and overwriting one scratch heap per bind-group layout. This works around the known Windows 10 WARP bug where `CopyDescriptors` keeps reading reusable CPU descriptors (wgpu#1002): creating the tooltip overlay could overwrite the main chrome's uniform and texture descriptors, making the native rail/HUD draw with the tooltip's screen-size uniform and font atlas (the reported giant/blank icon). The earlier ineffective uniform-refresh probe was removed from `src/ui/chrome.rs`. Native chrome frame diagnostics remain in place for runtime verification. The WARP tooltip/sidebar regression is recorded **PASS** from the owner-executed Windows 10 WARP run on 2026-12-28 (checklist row 8); the remaining surface-recovery and uninstaller rows remain source-level/unrun/owner-required and are **not verified fixed** until executed.
- Added [docs/verification/windows-native-chrome-runtime-check.md](docs/verification/windows-native-chrome-runtime-check.md), a Windows 10 / 2 GB VM manual checklist covering the ~1-minute blank-chrome reproduction, post-blank-chrome recovery, `RUST_LOG=debug` surface-state diagnostics including `Occluded`, bounded retry behavior, `Lost`/`Outdated` recovery, RAM-pressure hibernation keeping native chrome painted and clickable, and the Windows 10 WARP DX12 tooltip/sidebar chrome-scaling regression. Row 8 is **PASS** from the owner-executed 2026-12-28 Windows 10 WARP debug-installer run (15 tooltip shows, 10 rail toggles, favicon upload, main chrome stayed `screen_in_points=1440x702.5`, zero suspicious/oversized warnings, clean exit; owner confirmed fixed); rows 1–7 remain **unrun/owner-required**, so the remaining surface-recovery and uninstaller behavior is source-level handling only and **not verified fixed** until those rows are executed. Automated tests are source-level evidence only and do not satisfy unrun Windows runtime rows.
- Added source-level tests for the surface skip policy mapping, overlay retry outcome mapping, surface recovery branch behavior (`Lost` recreate-then-configure and `Outdated` reconfigure), bounded backoff/deadline behavior, captured-subscriber diagnostics at debug-or-higher for every skip state (including `Occluded`) with transition suppression and recovery, `about_to_wait` wake wiring and `next_loop_deadline` surface-retry/keepalive scheduling/due-retry redraw folding, and critical RAM-pressure hibernation reporting a visible change; added docs coupling assertions for the new checklist and evidence wording.
- Bumped the package, canonical spec, README, release notes, installer default, lockfile, threat-model applies-to version, and connection-safety checklist evidence note from `0.26.9` to `0.26.10`; synced ROADMAP with the source-level Windows surface-recovery status and its unrun/owner-required runtime checklist.
- Hardened the NSIS uninstaller and rollback removal path (included in this branch per owner direction): the reparse-point-safe PowerShell script is written to the installer's private `$PLUGINSDIR` and invoked with `-File` instead of an inline quoted `-Command` string, the working directory switches to `$PLUGINSDIR` before removing `$INSTDIR`, transiently locked removals retry up to five times over 400 ms, and failure reporting includes the PowerShell exit code. Windows installer/uninstall runtime checks remain unrun/owner-required in the runtime checklist.
- Silenced the macOS-bundle helper dead-code warnings seen in Windows release builds (`src/bin/bundle.rs` non-macOS `cfg_attr` annotations); `make windows-staging` and `make windows-installer` now complete without warnings and produce the fresh keepalive build. Added `KASUMI_LOG_FILE` tracing-to-file diagnostics for GUI release launches (documented in README); on elevated Windows launches CEF exits the launcher with `CEF_RESULT_CODE_NORMAL_EXIT_AUTO_DE_ELEVATED` (exit code 38) after relaunching non-elevated, so use `KASUMI_LOG_FILE` or a non-elevated launch to capture child logs. Added Windows debug-profile build/installer Make targets (`WINDOWS_PROFILE=debug`/`DEBUG=1` or `make build-windows-debug-installer`) producing `target/windows-debug-staging`, `target/kasumi-browser-<version>-debug-setup.exe`, and console-subsystem debug binaries for direct log capture.

### Verification

- `cargo fmt --all -- --check` — clean.
- `cargo check --all-targets --offline` — passed (refreshed `Cargo.lock` for `0.26.10`).
- `makensis -DAPPVERSION=0.26.10 -DSTAGING_DIR="$PWD/target/windows-staging" installer/kasumi-browser.nsi` — installer script compiled successfully (packaging syntax only; Windows install/uninstall runtime remains unrun/owner-required).
- `make build-windows-debug-installer` — debug cross-build with the vendored `wgpu-hal` DX12 patch, staging (`target/windows-debug-staging`), and `target/kasumi-browser-0.26.10-debug-setup.exe` completed with `0` compiler warnings; `make build-windows-installer` (release) also produced a clean `target/kasumi-browser-0.26.10-setup.exe` (`0` warnings).
- `cargo test --lib ui::chrome --offline` — 143 passed, 0 failed (includes the new surface policy, surface recovery branch, overlay outcome mapping, retry backoff/deadline, and captured-subscriber diagnostics tests).
- `cargo test --lib loop_deadline --offline` — 2 passed, 0 failed.
- `cargo test --lib due_surface_retry_sets_redraw_needed_for_windows_wait_until --offline` — 1 passed, 0 failed.
- `cargo test --lib about_to_wait --offline` — 2 passed, 0 failed.
- `cargo test --lib windows_wait_deadline --offline` — 1 passed, 0 failed.
- `cargo test --lib critical_ram_pressure_hibernates_background_tabs_and_reports_change --offline` — 1 passed, 0 failed.
- `cargo test --bin bundle --offline` — 37 passed, 0 failed (includes the new Windows native chrome runtime-checklist coupling test and version/doc coupling).
- `cargo test --all-targets --offline` — 665 lib tests and 37 bundle tests passed, 0 failed on the final patched tree (includes the surface-recovery, wake-wiring, and idle keepalive scheduling regression tests; the bundle test set includes the updated Windows native chrome runtime-checklist coupling test).
- Windows 10 WARP runtime check row 8 in [docs/verification/windows-native-chrome-runtime-check.md](docs/verification/windows-native-chrome-runtime-check.md) — **PASS (owner-executed 2026-12-28)**: v0.26.10 debug installer on `Microsoft Basic Render Driver` (Dx12 WARP), `target/kasumi-debug.log` showed 15 tooltip overlay shows, 10 rail expansion toggles and a 16x16 favicon upload with all post-tooltip chrome frames at `surface texture=2880x1405`, `screen_in_points=1440x702.5`, `view=(1440.0x702.5)`, zero `suspicious tessellated`/`Oversized` warnings, clean exit, and owner confirmation that the giant/blank chrome issue is fixed. Rows 1–7 (idle blank-chrome reproduction/recovery, skip diagnostics, bounded retry, `Lost`/`Outdated` recovery, RAM-pressure hibernation, and the included Windows uninstaller hardening) remain **unrun/owner-required** because no Windows host/VM automation was available on this macOS development host; the remaining surface-recovery handling and uninstaller fix are source-level only and not verified fixed until those rows are recorded.
- Linux support is not available yet: launches remain blocked behind the fail-closed support-unavailable gate before CEF initializes; the deferred `chrome-sandbox` (`root:root` mode `4755`), X11/XWayland groundwork, and staging documentation remain unchanged.

---

## v0.26.9 — Unreleased

### Added

- Recorded the owner-executed macOS v0.26.8 connection-safety manual runtime check (2026-12-27) for checklist rows 1–13 as PASS in `docs/verification/connection-safety-runtime-check.md`, with README, threat-model, and release-coupling wording updated to keep helper/source-level tests distinct from owner runtime evidence while browser CEF/Chromium PQC handshake and Windows/Linux probes remain unrun/owner-required.

### Changed

- Synced the completion-gate documentation, version (`0.26.8` to `0.26.9`), installer default, lockfile, and ROADMAP for epic #31 closure; recorded owner closure confirmation (2026-12-27) after reviewing the whole-codebase gate outcomes and closed epic #31 and stories #91/#92.

### Verification

- `cargo fmt --all -- --check` — clean.
- `cargo test --all-targets --offline` — 651 lib tests and 36 bundle tests passed, 0 failed.
- `python3 -m unittest discover -s scripts -p 'test_verify_connection_safety.py'` — 27 tests passed.
- `python3 scripts/verify-filter-list-provenance.py` — passed.
- Whole-codebase `bmad-review` (adversarial, edge-case-hunter, verification-gap lenses) and source-only `security-audit` outcomes recorded in the epic #31 completion-gate record: no blocking or high-severity findings; non-blocking findings and unrun runtime/owner checks remain explicit.
- Live CEF/native-UI rows 1–13 were owner-executed on macOS v0.26.8; browser PQC handshake and Windows/Linux runtime checks remain unrun/owner-required. Owner closure confirmation was recorded 2026-12-27; non-blocking follow-ups remain accepted open items, and the Windows blank-chrome bug found during testing is tracked separately as [#102](https://github.com/c4bo3l/kasumi-browser/issues/102).
- Linux support is not available yet: launches remain blocked behind the fail-closed support-unavailable gate before CEF initializes; the deferred `chrome-sandbox` (`root:root` mode `4755`), X11/XWayland groundwork, and staging documentation remain unchanged.

---

## v0.26.8 — Unreleased

### Changed

- Download manager row ETA text now uses the same text color as the transfer speed and engine text, matching the rest of the row instead of the dimmer hint color.
- Bumped `docs/connection-safety-threat-model.md` applies-to version, package, canonical spec, docs, installer default, and lockfile version from `0.26.7` to `0.26.8`; synced ROADMAP with the download manager ETA contrast fix.

### Verification

- `cargo fmt --all -- --check`
- `cargo test --lib download_eta --offline`
- `cargo test --all-targets --offline`
- UI-only color change; no browser, CEF, navigation, TLS, persistence, log output, or requirement behavior changed. Live CEF, browser PQC, native UI, and Windows/Linux connection-safety runtime checks remain unrun/owner-required in `docs/verification/connection-safety-runtime-check.md`.
- Linux support is not available yet: launches remain blocked behind the fail-closed support-unavailable gate before CEF initializes; the deferred `chrome-sandbox` (`root:root` mode `4755`), X11/XWayland groundwork, and staging documentation remain unchanged.

---

## v0.26.7 — Unreleased

### Added

- Added a `connection_safety_docs_evidence_level_matches_release` coupling test asserting that checklist rows 1–13 label helper/source-level tests only and mark live CEF verification unrun (owner-required), that README/RELEASE_NOTES/ROADMAP share one evidence vocabulary, TLS 1.3/1.2 tooltip limit, main-frame/subframe Banking scope, and [connection-safety threat model](docs/connection-safety-threat-model.md) link, and that the package version stays current. These are source-string coupling checks only, not runtime verification.

### Changed

- Reconciled connection-safety documentation wording across the [connection-safety runtime checklist](docs/verification/connection-safety-runtime-check.md), `README.md`, `RELEASE_NOTES.md`, and `ROADMAP.md` to one evidence vocabulary: helper/source-level tests only, executed macOS host OpenSSL probe/local fixtures, and live CEF/native-UI runtime checks unrun/owner-required.
- Narrowed README and v0.25.0 release-note TLS claims to the displayed TLS 1.3 or TLS 1.2 states (other versions show generic TLS), stated the main-frame-only Banking connection gate with subframe/mixed-content handling everywhere, and linked the [connection-safety threat model](docs/connection-safety-threat-model.md) from each public connection-safety document.
- Bumped `docs/connection-safety-threat-model.md` applies-to version, package, canonical spec, docs, installer default, and lockfile version from `0.26.6` to `0.26.7`; synced ROADMAP with story #90 and corrected prior story-plan coverage claims.

### Verification

- `cargo fmt --all -- --check`
- `cargo test --bin bundle connection_safety --offline`
- `cargo test --all-targets --offline`
- `python3 -m unittest discover -s scripts -p 'test_verify_connection_safety.py' -v` (27 tests pass; unchanged probe sanity)
- Documentation/release-coupling change only; no browser, CEF, navigation, TLS, log output, redaction, test-outcome, or requirement behavior changed. Helper/source-level tests and executed macOS host OpenSSL evidence are not browser runtime verification; live CEF/native-UI Banking and URL-bar checks, browser CEF/Chromium PQC handshake, and Windows/Linux probes remain unrun/owner-required in `docs/verification/connection-safety-runtime-check.md`.
- Linux support is not available yet: launches remain blocked behind the fail-closed support-unavailable gate before CEF initializes; the deferred `chrome-sandbox` (`root:root` mode `4755`), X11/XWayland groundwork, and staging documentation remain unchanged.

---

## v0.26.6 — Unreleased

### Added

- Added the [connection-safety threat model](docs/connection-safety-threat-model.md), consolidating trust boundaries (browser/CEF TLS stack, host OpenSSL probe, Banking profile, OS trust store), PQC evidence scope, Banking connection gate scope, probe limits, logging exposure, unrun owner-required checks, evidence rules, and a security review record with security-owner sign-off explicitly pending/owner-required.
- Linked the threat model from `README.md` and `docs/verification/connection-safety-runtime-check.md`, and appended a v0.26.6 evidence note keeping live CEF, browser PQC, native UI, and Windows/Linux runtime checks explicitly unrun/owner-required.
- Added release-coupling test assertions pinning the threat-model links, required sections and markers, and version/roadmap consistency.

### Changed

- Bumped the package, canonical spec, docs, installer default, and lockfile version from `0.26.5` to `0.26.6`.
- Synced ROADMAP with story #89.

### Verification

- `cargo fmt --all -- --check`
- `cargo test --bin bundle connection_safety --offline`
- `cargo test --all-targets --offline`
- `python3 -m unittest discover -s scripts -p 'test_verify_connection_safety.py' -v`
- Documentation/release-coupling change only; no browser, CEF, navigation, TLS, log output, or redaction behavior changed. This is source-level documentation evidence only, not browser runtime verification; live CEF/browser PQC, native UI, and Windows/Linux checks remain unrun/owner-required in `docs/verification/connection-safety-runtime-check.md`.
- Linux support is not available yet: launches remain blocked behind the fail-closed support-unavailable gate before CEF initializes; the deferred `chrome-sandbox` (`root:root` mode `4755`), X11/XWayland groundwork, and staging documentation remain unchanged.

---

## v0.26.5 — Unreleased

### Changed

- PQC launch-switch guard now runs on the actual browser command-line construction path: `build_browser_command_line` inspects every configured switch and value before CEF applies accepted entries, logs `tracing::error!` naming the switch/value and offending match for any PQC-disabling entry, omits rejected entries, and keeps safe siblings.
- Expanded case-insensitive PQC guard coverage to tokens `postquantum`, `post-quantum`, `post_quantum`, `mlkem`, `ml_kem`, and `kyber`, and to switches `ssl-version-max`, `disable-post-quantum-key-exchange`, and `disable-post-quantum`; `pqc_disabling_entries` keeps its flattened offending-entry output for existing callers.
- Recorded the narrowed PQC evidence level in `docs/decisions/adr-pqc-evidence-level.md`: host OpenSSL 3.6.5 endpoint probe plus deterministic local OpenSSL fixtures only, with browser CEF/Chromium `X25519MLKEM768` handshake verification explicitly unrun/owner-required and owner sign-off pending (HITL ticket #88).
- Linked the ADR from `docs/verification/connection-safety-runtime-check.md` and marked browser-side PQC verification unrun/owner-required with the acceptance consequence.
- Bumped the package, canonical spec, docs, installer default, and lockfile version from `0.26.4` to `0.26.5`.
- Synced ROADMAP with story #88.

### Verification

- `cargo fmt --all -- --check`
- `cargo test --lib app::flags --offline`
- `cargo test --all-targets --offline`
- Construction-path guard tests are source-level evidence only; live CEF/browser PQC checks remain unrun/owner-required in `docs/verification/connection-safety-runtime-check.md`. Trust boundaries, probe limits, logging exposure, and unrun checks are recorded in the [connection-safety threat model](docs/connection-safety-threat-model.md).
- Linux support is not available yet: launches remain blocked behind the fail-closed support-unavailable gate before CEF initializes; the deferred `chrome-sandbox` (`root:root` mode `4755`), X11/XWayland groundwork, and staging documentation remain unchanged.

---

## v0.26.4 — Unreleased

### Added

- Added regression tests for the Banking request and certificate handler seams: Bank main-frame plain-HTTP GET returns cancel code `1` with `BankingHttpsUpgrade`, a missing frame is treated as the main frame and fails closed, a missing request returns cancel code `1` with `BankingConnectionBlocked`, certificate errors return code `0` and emit `BankingConnectionBlocked` only for Banking tabs, and missing-input CEF callbacks fail closed.
- Added a `create_tab_client` context-bucket wiring test asserting the handler `is_bank` flag is true for Bank and false for Shared, Isolated, and Private buckets, retaining the existing connection-security mapping and missing-browser status-reset tests.
- Added real top HUD render tests for connection-security hover tooltips: HTTPS TLS 1.3 valid (`HTTPS · TLS 1.3 · certificate valid`), plain HTTP (`Not secure · HTTP`), and Unknown (`Connection security unknown`).
- Added a test-only Banking upgrade frame seam with recorded frame loads to pin pending-navigation watchdog HTTPS retargeting and Banking-only HTTPS frame loads without changing production navigation behavior.

### Changed

- Bumped the package, canonical spec, docs, installer default, and lockfile version from `0.26.3` to `0.26.4`.
- Synced ROADMAP with story #87 and appended v0.26.4 source-level evidence to the connection-safety runtime checklist while live CEF checks remain unrun/owner-required.

### Verification

- `cargo fmt --all -- --check`
- `cargo test --lib browser::adblocker --offline`
- `cargo test --lib browser::client --offline`
- `cargo test --lib browser::hibernation --offline`
- `cargo test --lib ui::chrome --offline`
- `cargo test --all-targets --offline`
- Live CEF checks remain unrun/owner-required in `docs/verification/connection-safety-runtime-check.md`; unit/render tests are source-level evidence only. Trust boundaries, probe limits, logging exposure, and unrun checks are recorded in the [connection-safety threat model](docs/connection-safety-threat-model.md).
- Linux support is not available yet: launches remain blocked behind the fail-closed support-unavailable gate before CEF initializes; the deferred `chrome-sandbox` (`root:root` mode `4755`), X11/XWayland groundwork, and staging documentation remain unchanged.

---

## v0.26.3 — Unreleased

### Fixed

- Fixed the connection-safety probe so PQC PASS requires certificate and hostname/IP verification (`-verify_return_error` with `-verify_hostname`/`-verify_ip`); untrusted, expired, or hostname-mismatched endpoints now fail nonzero and record the observed certificate error instead of reporting PQC PASS.
- Fixed endpoint parsing for bracketed IPv6 and IP-literal endpoints: `[::1]` connects to `[::1]:443`, explicit ports are preserved, unbracketed multi-colon IPv6 fails closed as malformed, and IP literals omit SNI unless `--servername` is supplied.
- Added `--cert-error-expect` case-insensitive matching for certificate-error probes, `--timeout` with child kill/reap for stalled `s_client` processes, unchanged CLI forwarding of `--groups`/`--servername`, and top-level record fields `result`, `endpoints`, `protocol`, `negotiated_group`, and `certificate_error` alongside the existing nested `pqc`/`cert_error` detail.
- Added deterministic offline tests using local `openssl req`/`s_server` fixtures for trusted PQC PASS, untrusted and hostname-mismatch FAIL, negative X25519 record, certificate-error expected/unexpected matching, timeout/early-close diagnostics, parser/command construction, and CLI forwarding.

### Changed

- Bumped the package, canonical spec, docs, installer default, and lockfile version from `0.26.2` to `0.26.3`.
- Synced ROADMAP with story #86 and updated the connection-safety runtime checklist with the hardened probe options, deterministic local fixture evidence, and 27-test count while live CEF checks remain unrun/owner-required.

### Verification

- `python3 -m unittest discover -s scripts -p 'test_verify_connection_safety.py' -v` (27 tests pass offline)
- `cargo fmt --all -- --check`
- `cargo test --all-targets --offline`
- The probe and deterministic local fixture evidence observe host `OpenSSL 3.6.5` on macOS only, not CEF/Chromium; live CEF/browser PQC checks and live UI checks remain unrun/owner-required in `docs/verification/connection-safety-runtime-check.md`, and local OpenSSL fixture tests are not claimed as live CEF runtime verification. Trust boundaries, probe limits, logging exposure, and unrun checks are recorded in the [connection-safety threat model](docs/connection-safety-threat-model.md).
- Linux support is not available yet: launches remain blocked behind the fail-closed support-unavailable gate before CEF initializes; the deferred `chrome-sandbox` (`root:root` mode `4755`), X11/XWayland groundwork, and staging documentation remain unchanged.

---

## v0.26.2 — Unreleased

### Fixed

- Fixed stale connection lock/certificate state surviving lifecycle transitions: status resets to Unknown on main-frame navigation start, main-frame load errors, non-HTTP/failed load end, hibernate, wake/focus spawn, browser spawn, and workspace rehome across storage buckets; shared-bucket moves keep the live status. (Helper/source-level tests only; live CEF URL-bar verification unrun/owner-required.)
- Fixed connection status event races: `ConnectionStatusChange` now carries browser `generation` and sender `sequence`, coalesces the latest status per tab in the shared bounded page-update union with generation-first then sequence precedence, drains in merged address/title/status sequence order, and caps channel-fallback overflow at the backlog bound. `TabManager` tracks the installed browser generation and accepted status sequences, discarding stale generations, older sequences, and pending-spawn/installed mismatches. (Helper/source-level tests only; live CEF URL-bar verification unrun/owner-required.)
- Extracted the pure `connection_security_for_entry` mapping helper (HTTPS + TLS version/cert validity, HTTP, unknown/unparseable/non-HTTP/missing SSL -> Unknown) with main-frame load-start/load-error resets treating a missing frame as main. (Helper/source-level tests only; live CEF URL-bar verification unrun/owner-required.)

### Changed

- Bumped the package, canonical spec, docs, installer default, and lockfile version from `0.26.1` to `0.26.2`.
- Synced ROADMAP with story #85 and updated the connection-safety runtime checklist with navigation-start/failure and hibernation/wake status rows marked automated source-level pass while live CEF checks remain unrun/owner-required.

### Verification

- `cargo fmt --all -- --check`
- `cargo test --lib events`
- `cargo test --lib browser::client`
- `cargo test --lib browser::hibernation`
- `cargo test --all-targets --offline`
- Live CEF URL-bar checks (HTTPS, HTTP, failed navigation, hibernated/woken tab, stale lock across navigation/rehome) remain unrun/owner-required in `docs/verification/connection-safety-runtime-check.md`; unit tests are source-level evidence only. Trust boundaries, probe limits, logging exposure, and unrun checks are recorded in the [connection-safety threat model](docs/connection-safety-threat-model.md).
- Linux support is not available yet: launches remain blocked behind the fail-closed support-unavailable gate before CEF initializes; the deferred `chrome-sandbox` (`root:root` mode `4755`), X11/XWayland groundwork, and staging documentation remain unchanged.

---

## v0.26.1 — Unreleased

### Fixed

- Fixed the Banking connection gate to fail closed: plain-HTTP main-frame GET navigations are cancelled and upgraded to HTTPS (stripping only `:80`), while non-GET plain-HTTP navigations, missing requests/empty URLs, unapproved or malformed schemes, and `view-source:` over HTTP are blocked with a Banking error toast before credentials can load. Normal-workspace navigation and certificate handling are unchanged. (Helper/source-level tests only; live CEF Banking verification unrun/owner-required.)
- Fixed Banking upgrade state: consecutive upgrades are capped at three per tab; the fourth is ignored with a Banking error toast and no URL/watchdog/tab mutation, and the count resets only on a committed HTTPS `AddressChange` for a live Banking tab. Non-Banking upgrade events are ignored before any mutation. (Helper/source-level tests only; live CEF Banking verification unrun/owner-required.)
- Fixed missing Banking browser/main-frame recovery: unusable handles, Bank tracking, DevTools/tokens/spawn generation, and stale watchdogs are released, hibernated tabs transition to Background (or Active when active), and an HTTPS replacement spawn is queued while counting toward the same cap. (Helper/source-level tests only; live CEF Banking verification unrun/owner-required.)
- Fixed Banking browser spawns so plain-HTTP targets normalize to HTTPS before context acquisition, pending-check/tab-URL updates, and CEF creation; invalid Banking spawns drop the queued entry/pending check and fail closed with a log and one deduped Banking error toast instead of requeueing. (Helper/source-level tests only; live CEF Banking verification unrun/owner-required.)

### Changed

- Bumped the package, canonical spec, docs, installer default, and lockfile version from `0.26.0` to `0.26.1`.
- Synced ROADMAP with the v0.26.0 per-tab ad-block toggle (#81/PR #83), this v0.26.1 Banking connection-gate ticket (#84), and the connection-safety runtime checklist with new POST/view-source/cap/spawn/normal-tab rows marked unrun/owner-required.

### Verification

- `cargo fmt --all -- --check`
- `cargo test --lib browser::adblocker`
- `cargo test --lib browser::hibernation`
- `cargo test --all-targets --offline`
- Live CEF Banking runtime checks (plain HTTP upgrade, HTTP POST block, `view-source:http://` block, upgrade-cap toast, spawn normalization, invalid-certificate cancellation, and unchanged normal-tab navigation) remain unrun/owner-required in `docs/verification/connection-safety-runtime-check.md`; unit tests are source-level evidence only. Trust boundaries, probe limits, logging exposure, and unrun checks are recorded in the [connection-safety threat model](docs/connection-safety-threat-model.md).
- Linux support is not available yet: launches remain blocked behind the fail-closed support-unavailable gate before CEF initializes; the deferred `chrome-sandbox` (`root:root` mode `4755`), X11/XWayland groundwork, and staging documentation remain unchanged.

---

## v0.26.0 — Unreleased

### Added

- Added a per-tab ad-blocking toggle from the top HUD shield icon: clicking the shield flips only the active tab's runtime switch (default on for new, restored, and duplicated tabs) and shows a distinct disabled shield colour with the tooltip `Ad blocking off for this tab` while off. The global Ad blocking preference, Settings controls, filter loading/matching, and enabled-tab shield styling/tooltip stay unchanged.

### Changed

- The adblock request handler now enforces `global && tab` per tab: a disabled tab continues matching requests without cancelling or counting them while sibling tabs stay enforced, stale queued blocked-request events are ignored after a toggle, shield clicks while the global preference is off are no-ops that leave per-tab state untouched, and the per-tab choice survives reloads, navigations, and hibernation wake without being persisted to SQLite.
- Bumped the package, canonical spec, docs, installer default, and lockfile version from `0.25.0` to `0.26.0`.

### Verification

- `cargo test --lib browser::adblocker`
- `cargo test --lib browser::hibernation`
- `cargo test --lib ui::chrome`
- `cargo test --lib`
- `cargo check --all-targets`
- Live-CEF/runtime checks (real request cancellation in a launched app, real shield click/tooltip rendering, and hibernation wake) are unrun/owner-required and are not claimed as passed; the unit/render tests are source-level evidence only.
- Linux support is not available yet: launches remain blocked behind the fail-closed support-unavailable gate before CEF initializes; the deferred `chrome-sandbox` (`root:root` mode `4755`), X11/XWayland groundwork, and staging documentation remain unchanged.

---

## v0.25.0 — Unreleased

### Added

- Added native HTTPS/TLS status to the top HUD URL bar: HTTPS pages show a lock icon with a tooltip naming the displayed TLS 1.3 or TLS 1.2 version (other versions show generic TLS) and certificate validity, while plain HTTP shows a lock-open icon and `Not secure · HTTP`.
- Added Banking connection gating: main-frame plain-HTTP navigations are cancelled and upgraded to HTTPS before credentials can load, and Banking certificate errors cancel navigation with a native error toast; normal-workspace certificate handling stays unchanged. The Banking connection gate covers main-frame navigations only: subframe navigations and subresources are not gated by it, Chromium's normal mixed-content handling applies, and native chrome does not surface mixed-content state.
- Added `scripts/verify-connection-safety.py` and its unit tests for endpoint PQC X25519MLKEM768 verification (failing and recording any other negotiated group), the negative endpoint path, and certificate-error endpoint probing, wired into PR CI; these observe host OpenSSL only, not CEF/Chromium.
- Added `docs/verification/connection-safety-runtime-check.md` with run instructions, the recorded macOS endpoint results, platform disclosure (Windows/Linux unrun), and the manual Banking connection checklist.

### Changed

- Guarded Kasumi's launch switches, values, and features against any PQC-disabling token or switch (post-quantum, MLKEM, Kyber, `ssl-version-max`), keeping Chromium's hybrid post-quantum key exchange enabled by default; coverage is helper/source-level tests only, and the browser CEF/Chromium PQC handshake remains unrun/owner-required.
- Bumped the package, canonical spec, docs, installer default, and lockfile version from `0.24.4` to `0.25.0`.

### Verification

- `cargo fmt --all -- --check`
- `cargo test --all-targets --offline`
- `python3 -m unittest discover -s scripts -p 'test_verify_connection_safety.py' -v`
- `python3 scripts/verify-connection-safety.py --endpoint cloudflare.com:443 --cert-error-endpoint self-signed.badssl.com:443` (macOS: PASS, X25519MLKEM768, self-signed certificate error)
- `python3 scripts/verify-connection-safety.py --endpoint cloudflare.com:443 --groups X25519` (expected failure, recorded negotiated group X25519)
- Evidence level matches the [connection-safety runtime checklist](docs/verification/connection-safety-runtime-check.md): at v0.25.0, helper/source-level tests plus the executed macOS host OpenSSL endpoint probe only (the recorded 8-test suite); the deterministic local OpenSSL fixture suite was added in v0.26.3. Host OpenSSL evidence observes only the host OpenSSL stack and does not verify CEF/Chromium behavior; live CEF/native-UI Banking and URL-bar checks, browser CEF/Chromium PQC handshake, and Windows/Linux probes remain unrun/owner-required. Trust boundaries, probe limits, logging exposure, and unrun checks are recorded in the [connection-safety threat model](docs/connection-safety-threat-model.md).
- Linux support is not available yet: launches remain blocked behind the fail-closed support-unavailable gate before CEF initializes; the deferred `chrome-sandbox` (`root:root` mode `4755`), X11/XWayland groundwork, and staging documentation remain unchanged.

---

## v0.24.4 — Unreleased

### Fixed

- Fixed coalesced page-update ordering under backlog: `TabManager::pump_events` now merges coalesced address/title updates before every batch sort even when `pending_ordered_events` is at or above the 2048-event pump cap, so an older coalesced address update can no longer apply after a newer channel permission event and wipe newer page-scoped state. Added a 4095-pending-event regression test.
- Fixed Windows staged-bootstrap integrity: `scripts/verify-cef-runtime.py --staging` now requires `--staged-bootstrap-sha256` (64-hex SHA-256) and rejects missing/malformed/mismatched digests, symlinks, and empty files; `scripts/stage-windows.sh` derives the expected digest by applying the deterministic icon patcher to a temporary copy of the pre-verified release bootstrap, removes the temp copy, and passes the digest to the post-copy verifier. Arbitrary non-empty `kasumi-browser.exe` bytes and staged-bootstrap tampering now fail closed before signing/packaging.
- Made probe process cleanup platform-safe: `scripts/verify-workspace-profiles.py` uses `terminate()`/`kill()`/`wait()` on Windows instead of Unix-only `os.killpg` (with a fake-process/mocked-clock test), and only sets `start_new_session` on POSIX hosts.
- Extended the seeded macOS real-CEF probe to Shared + two Isolated workspaces across six launches, adding loopback cookie/localStorage and HTTP disk-cache persistence/isolation checks (`/cache-probe.js`, per-launch server hit counts 1/1/1/0/0/0, final Shared/Isolated 2/Isolated 3 profile files 159/159/159, no profile errors, legacy tree absent). The probe passes Chromium's `--use-mock-keychain` on macOS so unattended/dark-wake hosts can exercise real profile cookie persistence; OS-keychain integration is not exercised by the probe.
- Made quarantine-removal failure testing deterministic via a testable migration seam that injects `PermissionDenied`, asserting `LegacyLayout` names the preserved quarantine directory, quarantined contents remain intact, the legacy path is gone, and no unrelated cleanup residue remains.
- Recorded narrowed handler-wiring coverage honestly (seam tests vs live CEF `BrowserCreated`/DevTools callback wiring still unverified/owner-required) and added the private-space restart checklist row 10 as explicitly Unrun/owner-required (V-L3/V-L4).

### Changed

- Updated `docs/verification/workspace-banking-runtime-check.md` with actual v0.24.4 probe counts/outcomes, two-Isolated/HTTP-cache probe evidence, the private restart checklist row, narrowed handler-wiring coverage, and remaining Windows/Linux/audit limits.
- Recorded the v0.24.4 source-only whole-codebase `bmad-review`/`security-audit` gate outcome and unresolved owner-required items in the epic reconciliation/retrospective, marked epic #30 done in ROADMAP/epic/tracker notes without overclaiming unrun runtime checks, and pointed next work at epic #31.
- Bumped the package, canonical spec, docs, installer default, and lockfile version from `0.24.3` to `0.24.4`.

### Verification

- `cargo fmt --all -- --check`
- `cargo test --all-targets --offline`
- `python3 -m unittest discover -s scripts -p 'test_verify_cef_runtime.py' -v`
- `python3 -m unittest discover -s scripts -p 'test_verify_workspace_profiles.py' -v`
- `python3 scripts/test_update_filter_lists.py`
- `python3 scripts/verify-filter-list-provenance.py`
- `bash -n scripts/stage-linux.sh scripts/stage-windows.sh`
- `cargo build --bin kasumi-browser --offline`
- `python3 scripts/verify-workspace-profiles.py` (macOS debug build; PASS across 6 launches: Shared + two Isolated profiles, cookie/localStorage + HTTP disk-cache persistence/isolation, no profile errors)
- Linux support is not available yet: launches remain blocked behind the fail-closed support-unavailable gate before CEF initializes; the deferred `chrome-sandbox` (`root:root` mode `4755`), X11/XWayland groundwork, and staging documentation remain unchanged. Windows runtime/profile verification and interactive Banking/private runtime checklist items remain unrun/owner-required and are not claimed as passed.

---

## v0.24.3 — Unreleased

### Fixed

- Fixed coalesced page-event ordering: address/title updates and channel events now merge into one sender-sequence-ordered UI stream (per-kind applied watermarks), coalesced inserts never overwrite a newer sequence with an older concurrent one, and the coalescing cap bounds the distinct-tab union across address and title slots.
- Fixed legacy Banking failure-report migration when both legacy report names exist: the first is moved to `.bank-cleanup-failure.txt`, the duplicate is removed without overwrite or Windows failure, and a corrupt/symlink report or floor still fails migration closed.
- Fixed Windows staging integrity: staged CEF runtime and locale files are re-verified after copying with a staging-aware verifier (renamed/icon-patched bootstrap plus out-of-manifest client DLL allowed), and locale enumeration `find` failures propagate and fail staging closed.
- Fixed mid-session workspace cache hygiene failures: once the fail-closed hygiene state is set, even an already-`Ready` Banking context refuses new Banking browser spawns while private contexts remain allowed.
- Fixed probe truthfulness: `scripts/verify-workspace-profiles.py` now fails nonzero on unsupported platforms unless explicitly opted in, rejects non-debug binaries, asserts a Shared-only launch creates no Isolated profile, fails on post-file process crashes, and drives a loopback HTTP cookie/localStorage round-trip proving persistence and Shared/Isolated isolation across relaunches.

### Changed

- Wired `scripts/test_verify_cef_runtime.py` into PR CI and strengthened it to compare the checked-in macOS manifest digests and regeneration against the pinned framework tree and to reject mutated digests.
- Added production-path tests/seams for `close_all_browsers` bucket tracking, `BrowserCreated` captured-bucket install/reject/requeue bookkeeping, partial segment-start failure cancellation, Bank create expiry/display authorization retention, internal console bridge-token handling/rotation, and Node-executed find/notification bridge-token shims.
- Extracted neutral `ContextBucket`/`BankClearStep` types into `src/workspace.rs` (removing the `events -> browser` dependency) and extracted Banking lifecycle/state methods into `src/browser/hibernation/banking.rs` and workspace-context/workspace lifecycle methods into `src/browser/hibernation/workspace_state.rs`.
- Added AGENTS.md §2.6 process guardrails (semantics write-back, scoped HITL fixes, explicit evidence levels, post-remediation whole-codebase gate rerun) and reconciled epic/story/ticket wording for Shared-default opt-in isolation, Banking last-tab close semantics, app-database memory-only Banking wording, and direct-child profile paths.
- Bumped the package, canonical spec, docs, and installer default version from `0.24.2` to `0.24.3`.

### Verification

- `cargo fmt --all -- --check`
- `cargo test --all-targets --offline`
- `python3 -m unittest discover -s scripts -p 'test_verify_cef_runtime.py' -v`
- `python3 scripts/test_update_filter_lists.py`
- `python3 scripts/verify-workspace-profiles.py` (macOS debug build; cookie/localStorage isolation across Shared/Isolated relaunches)
- Linux support is not available yet: launches remain blocked behind the fail-closed support-unavailable gate before CEF initializes; the deferred `chrome-sandbox` (`root:root` mode `4755`), X11/XWayland groundwork, and staging documentation remain unchanged. Windows runtime/profile verification remains unexecuted/disclosed.

---

## v0.24.2 — Unreleased

### Fixed

- Fixed workspace profile persistence: Shared, Isolated, and Banking CEF request-context profiles are now direct children of the single `<data_dir>/cache` profile root (`cache/shared`, `cache/workspace-<id>`, `cache/bank`) derived from one helper, so CEF creates persistent profiles instead of rejecting nested paths and falling back to off-the-record profiles.
- Added pre-CEF legacy `<data_dir>/cache/workspaces` migration/quarantine: the workspace-id floor and Banking failure report move to dot-prefixed files in `<data_dir>/cache` (`.workspace-id-high-water`, `.bank-cleanup-failure.txt`), legacy trees are removed safely, and migration/hygiene failures fail closed for persistent and Banking spawns while private contexts remain available.
- Hardened cache/id privacy edges: atomic fail-closed workspace-id floor writes, isolated-only orphan cache purge, captured originating download buckets, owned-root symlink-chain validation, and general directory creation that permits OS parent symlinks like `/tmp` while rejecting leaf symlinks.
- Fixed lifecycle regressions: shutdown captures close buckets before clearing tracking, stale/id-less close tracking is acknowledged and expires boundedly, Banking in-use includes pending closes, `BrowserCreated` installs the captured spawn bucket and requeues active tabs on rejection, and all pending creations expire boundedly.
- Fixed browser hardening regressions: address/title updates are never dropped or rate-limited and coalesce per tab with UTF-8-safe truncation; rich find tokens are JavaScript-safe integers with per-load bridge tokens validated across find, notification, and display shims with scheme-aware `file://` source identity; `FirstPartyUrl` uses bounded lock-free deferred reclamation; failed segment resume/start cancels already-started requests; dead `DownloadStarted` event removed.
- Completed CEF runtime integrity hardening: macOS manifest generated from the pinned framework tree, strict no-extra/symlink/ambiguous-path verification before bundling and per-file staging, SHA-256 known-answer vectors and build rerun dependency, filter-hash accept/reject tests, provenance verifier execution in tests, and pre-PR validation in the monthly filter-list workflow with the scoped-token check limitation documented.

### Changed

- Added the seeded real-profile runtime probe (`scripts/verify-workspace-profiles.py`) and manual Banking/credential/cleanup verification checklist (`docs/verification/workspace-banking-runtime-check.md`).
- Added regression tests for the hardening gaps (bridge ack/expiry/cooldown/cleanup, Banking tracking/exit/cache failure, event backlog/coalescing, popup/view-source validation, SaveSession flush, sanitizer/log limits).
- Linux support is not available yet: launches remain blocked behind the fail-closed support-unavailable gate before CEF initializes or any UI loop starts, while the deferred Linux sandbox groundwork (`chrome-sandbox` `root:root` mode `4755`), XWayland/X11 backend behavior, and manual smoke documentation remain passing.
- Updated README/AGENTS paths and wording to the direct-child profile layout and concrete app-database memory-only Banking wording.
- Bumped the package, canonical spec, docs, and installer default version from `0.24.1` to `0.24.2`.

---

## v0.24.1 — Unreleased

### Fixed

- Fixed workspace/Banking lifecycle races: stale `BrowserCreated` generations and mismatched contexts are closed instead of installed; deleted workspace ids are retired monotonically and stale cleanup tombstones never remove a re-created isolated workspace; download cleanup is scoped to the affected bucket; private sessions detach their old context while active private downloads keep it; Isolated→Shared preference changes schedule old cache cleanup; stale overrides are pruned.
- Fixed Banking lifecycle hardening: cleanup defers until pending context initialization completes, tracks in-flight DevTools creation, expires orphaned tracking, ignores stale per-attempt cleanup callbacks, purges cache after init failure, preserves bounded shutdown waits, and ignores cross-bucket/id-less untrack operations.
- Fixed download and navigation boundaries: implicit destination selection runs on the UI thread with collision/symlink checks, segmented start failures fail closed and remove stale runtimes, popup/OpenUrlFromTab routes reject internal and script schemes, and completed-download clearing preserves ephemeral rows.
- Hardened native bridges and overlays: console control messages require the main-frame origin, find results use per-tab owner/request auth with non-writable globals, display pickers mint authorization only after renderer acknowledgement with short single-use grants and enumeration cooldown, and notification/tooltip overlays respect active-app focus guards.
- Hardened cache/report/log paths against symlink ancestors and TOCTOU with bounded private I/O and Windows owner-only DACLs; startup purges orphaned isolated workspace caches; SQLite worker init failures now fail startup; narrow-window toast geometry no longer clips.
- Hardened supply chain and packaging: pinned all workflow actions and switched the filter-list workflow to the scoped `GITHUB_TOKEN`, added `assets/filters/provenance.json` and runtime filter-list SHA-256 verification, added `assets/cef-runtime.sha256` verification before staging/signing, restricted filter staging to allowlisted regular files, and made the elevated Windows uninstaller refuse reparse-point trees.
- Kept the deferred Linux launch gate and sandbox groundwork fail-closed: Linux remains not available yet, `scripts/stage-linux.sh` still stages the `root:root` mode-`4755` `chrome-sandbox` helper and forces X11/XWayland at runtime for the future release.

### Changed

- Bumped the package, canonical spec, docs, and installer default version from `0.24.0` to `0.24.1`.
- Clarified README wording that Banking app-database records are memory-only while its dedicated Chromium profile is removed on close/exit.

---

## v0.24.0 — Unreleased

### Added

- Added the built-in reserved **Banking** workspace type, opened as **Banking** with an account-balance glyph from the workspace dropdown and command palette. It uses a dedicated on-disk isolated CEF request context rooted at `<data_dir>/cache/workspaces/bank` (`0700`, root-bound), never appears in Settings, cannot be selected as a storage-mode option for normal workspaces or defaulted/edited/deleted, and is removed when its last tab closes or Kasumi exits.
- Added Banking credential lock-down on `on_request_context_initialized` on CEF's UI thread: required `credentials_enable_service`, `autofill.profile_enabled`, and `autofill.credit_card_enabled` set to false (missing/failed required prefs log, refuse spawn, queue one toast, and leave the tab retryable), plus best-effort `credentials_enable_autosignin` and `credentials_enable_passkeys` when exposed.
- Added callback-driven asynchronous Banking cleanup of connections, HTTP cache, HTTP auth credentials, certificate exceptions, cookies, and cookie store flush before dropping the context and removing the `bank` cache directory; failures log, show one deduped native error toast, retry with exponential backoff, and keep residue fail-closed. Exit waits a bounded time for cleanup, persists a next-launch failure report, and exits nonzero on failure; startup purges stale `bank` residue before any Banking spawn and fails closed on purge/symlink errors.
- Added unit/cleanup tests with an injected fake clear backend covering async success, callback and schedule failures, retry/backoff, exit reporting, startup purge/symlink refusal, non-bank workspace preservation, policy isolation, and credential preferences.

### Security

- Banking workspaces, tabs, session, history, bookmarks, downloads, and site permissions are memory-only and excluded from every SQLite persistence path; normal Shared/Isolated workspace rules stay unchanged and only the `bank` type receives forced isolation, clear-on-close/exit, and credential lock-down.
- Banking spawns wait for context initialization/lock-down success and fail closed without exposing an unguarded browser; Banking cleanup and cache removal are scoped strictly to the Bank bucket so other workspaces' data is never cleared.

### Changed

- Updated Settings copy to clarify that normal workspace storage policies are Shared/Isolated, while Incognito is ephemeral and Banking is always isolated and cleared on close/exit; Settings workspace lists exclude reserved ephemeral spaces.
- Bumped the package, canonical spec, docs, and installer default version from `0.23.1` to `0.24.0`.

### Verification

- `cargo fmt --all -- --check`
- `cargo test --lib banking`
- `cargo test --all-targets --offline`
- Linux support is not available yet; the deferred Linux launch gate, `chrome-sandbox` `root:root` mode `4755` preflight, XWayland/X11 groundwork, and staging documentation invariants remain passing.

---

## v0.23.1 — Unreleased

### Changed

- Updated outdated Cargo dependencies: `adblock` `0.13.7` → `0.14.0`, `tokio` `1.54.2` → `1.55.0`, plus compatible lockfile updates for transitive crates (`libc`, `rustix`, `smallvec`, `cc`, `plist`, `psl`, `fearless_simd`, `kurbo`, `fs-err`, `sqlite-wasm-rs`, `android-activity`).
- `wgpu` remains at `30.0.2` because `egui-wgpu` `0.38.1` requires `wgpu ^30.0`.
- Bumped the package, canonical spec, docs, and installer default version from `0.23.0` to `0.23.1`.

### Verification

- `cargo check --all-targets`
- `cargo test --all-targets` (Linux support is not available yet; the deferred Linux launch gate, `chrome-sandbox` `root:root` mode `4755` preflight, X11/XWayland groundwork, and staging documentation invariants remain passing.)
- `python3 scripts/update-filter-lists.py` (filter lists already fresh as of 2026-12-18)

---

## v0.23.0 — Unreleased

### Added

- Configurable workspace storage policy: Settings → General selects the default **Shared** (shipped default) or **Isolated** mode, and Settings → Workspaces lets each workspace Follow default, Shared, or Isolated. Overrides persist in the existing preferences JSON document without SQLite schema changes.
- New `src/browser/workspace_context.rs` resolves request-context buckets and cache directories: Shared workspaces reuse one persistent context under `<data_dir>/cache/workspaces/shared`, Isolated workspaces lazily get private `0700` directories under `<data_dir>/cache/workspaces/workspace-<id>` with reused per-workspace contexts, and private spaces always use the ephemeral in-memory context.
- Workspace moves and deletions re-home live browsers when the destination storage bucket differs; deletion drops the isolated context, removes its cache directory, and keeps workspace ids from being reused while a cache directory exists.
- Settings UI and unit/isolation tests for workspace storage defaults, overrides, shared reuse, unique isolated cache directories, ephemeral private behavior, creation failure/retry, workspace-id non-reuse, move/delete re-homing, and zero cross-workspace cookie/cache/storage leaks.

### Security

- Every browser spawn now requires an explicit request context selected by the tab's workspace effective storage mode (or the ephemeral private bucket). Context or cache-directory creation failures log an error and fail closed; spawns and native downloads never fall back to CEF's persistent global context.
- Downloads and media content-setting synchronization use the live browser's actual request context (or the private ephemeral context) and fail closed when no live context is available.
- Restored site-permission content settings are applied to each non-private persistent workspace context when created instead of the CEF global context; private permissions remain memory-only.

### Changed

- Workspace storage preference changes apply only to browsers spawned or woken afterward; existing live tabs keep their current request context.
- Anchored transient toast notifications inside the browser content area below the top HUD and right of the rail, and aligned the web-notification window to the same top inset so notifications no longer cover chrome controls.
- Bumped the package, canonical spec, docs, and installer default version from `0.22.1` to `0.23.0`.

### Verification

- `cargo fmt --all -- --check`
- `cargo test --lib workspace_context` (isolation suite passes with zero leaks)
- `cargo test --all-targets`
- Linux support is not available yet and the deferred Linux launch gate, `chrome-sandbox` `root:root` mode `4755` preflight, X11/XWayland groundwork, and staging documentation invariants remain passing.

---

## v0.22.1 — Unreleased

### Security

- Fail closed whenever an incognito CEF request context is unavailable instead of passing `None` to CEF's persistent global context; keep the private context alive until queued private download events drain.
- Hardened storage and import boundaries: private `0600` SQLite database/sidecar permissions, exclusive `0600` export file creation that refuses symlink overwrites and existing files, bounded untrusted profile file copies/reads, absolute `/usr/bin/plutil --` invocation, validated absolute profile environment paths, and symlink rejection when creating private directories.
- Moved the adblocker's top-level document URL read off CEF UI objects on the IO-thread `ResourceRequestHandler` via a UI-maintained per-tab URL snapshot.
- Rejected `javascript:`/`vbscript:` omnibox and bookmark URLs, sanitized/bounded rich-find and toast text, validated overlay favicon dimensions/byte lengths, and made the notification shim marker non-preemptible.
- Fixed native menu Objective-C method signatures/type encodings, macOS background pointer polling focus theft, forced CEF teardown/exit status on event-loop errors, and symlink-safe Linux helper ownership setup.

### Fixed

- Fixed Settings workspace editor corruption after create/delete, display picker double-click selection and origin display, HUD copy-URL source, private bookmark folder filtering, active download "Remove info" availability, command-palette/workspace-menu scrolling, expanded-rail tooltips, and stale favicon texture refresh.
- Fixed tab lifecycle and ordering issues: second-workspace pinning, active browserless navigation/queued spawn replacement, background/blank-frame navigation retries, stale browser-close handling, print callback cancel/drain on shutdown, reopen-closed fallback workspace, and empty display-picker rejection.
- Fixed download finalization path reservation, failed HEAD probe total handling, pre-validation download event emission, and coalesced document-title history updates without incrementing visit counts.
- Propagated SQLite session/workspace save errors with rollback, removed runtime SQLite worker `.expect()` panics, refreshed bundle target paths and plist key validation, and corrected Windows resource compiler invocation from `OUT_DIR`.
- Bumped the package, bundle, canonical spec, docs, and installer default version from `0.22.0` to `0.22.1`.

### Verification

- `cargo fmt --all -- --check`
- `cargo check --lib --bins --tests --offline`
- `cargo test --all-targets --offline` (435 lib tests, 21 bundle tests); Linux support is not available yet and the deferred Linux launch gate, `chrome-sandbox` `root:root` mode `4755` preflight, X11/XWayland groundwork, and staging documentation invariants remain passing.

---

## v0.22.0 — Unreleased

### Security

- Linux support is not available yet: the browser main process now hits a fail-closed launch gate (`linux_sandbox::linux_support_gate()`) after `cef::execute_process` and logging setup, logs and persists a clear support-unavailable error, and exits nonzero before `cef::initialize` or the UI loop. Kasumi currently supports macOS and Windows; Linux support is deferred to a future release.
- Retained the deferred Linux CEF sandbox groundwork behind that gate for a future release. `src/linux_sandbox.rs` evaluates sandbox readiness from unprivileged user-namespace sysctl evidence (`user.max_user_namespaces`, `kernel.unprivileged_userns_clone`, `kernel.apparmor_restrict_unprivileged_userns`) or a regular, non-symlink `chrome-sandbox` beside the executable owned `root:root` with mode `4755`, failing closed with remediation; `src/lib.rs` keeps the preflight ordering, forced winit X11/XWayland backend, and `DISPLAY` fail-closed handling; `scripts/stage-linux.sh` plus `make linux-staging`, `make linux-tarball`, and `make linux-sandbox-helper` stage and verify the `chrome-sandbox` (`0:0 4755`) and `target/kasumi-browser-<version>-linux-<arch>.tar.gz` layout, with Linux still tested and staged in PR CI as future-release groundwork.
- Linux builds keep `-Wl,-rpath,$ORIGIN` from `build.rs` so the deferred staged/dev executable can resolve its adjacent `libcef.so` once enabled; the Linux preflight also rejects a `chrome-sandbox` helper whose group is not root (`gid != 0`), enforcing full `root:root` ownership alongside uid 0 and mode 4755.

### Changed

- Added Linux launch-gate tests and source-order invariants asserting the gate runs after `cef::execute_process` and before the deferred Linux sandbox preflight and `cef::initialize`, alongside the existing sandbox readiness matrix, staging/CI packaging, X11/XWayland geometry/overlay, and documentation invariants.
- Updated `Makefile` (`linux-staging`, `linux-tarball`, `linux-sandbox-helper`, help/`.PHONY`), `.github/workflows/pr.yml`, and `src/bin/bundle/tests.rs` with Linux staging, CI metadata, and documentation invariants.
- Updated `AGENTS.md` and `README.md` to state that Linux support is not available yet while documenting the deferred Linux sandbox preflight, `chrome-sandbox` staging, userns/SUID helper paths, X11/XWayland behavior, and future HITL smoke/negative checks.
- Bumped the package, bundle, canonical spec, docs, and installer default version from `0.21.1` to `0.22.0`.

### Verification

- `cargo fmt --all -- --check`
- `cargo check --bins` and `cargo check --lib`
- `cargo test --all-targets` (also `cargo test --bins` and `cargo test --lib`)
- `bash -n scripts/stage-linux.sh`
- `python3 -m unittest discover -s scripts -p 'test_update_filter_lists.py' -v`
- `ruby -e "require 'yaml'; YAML.load_file('.github/workflows/pr.yml')"`
- Manual Linux smoke is not applicable while Linux support is unavailable; Linux launch exits nonzero with the support-unavailable error before CEF/UI. Windows HITL helper inspection remains pending from the previous sandbox story.

---

## v0.21.1 — Unreleased

### Changed

- Consolidated PR checks to a single `cargo test --all-targets` build per platform on macOS 15 Intel, Windows, and Linux, replacing the separate `cargo check --bins`, `cargo check --lib`, `cargo test --bins`, and `cargo test --lib` steps while still building the library, binaries, and test harnesses.
- Folded the separate Windows installer job into the Windows matrix leg: the Windows leg runs tests in release mode for `x86_64-pc-windows-msvc` with the static CRT (`RUSTFLAGS: "-C target-feature=+crt-static"`), then builds, stages, and compiles the NSIS installer from the same target directory and flags.
- Removed the duplicate `windows-installer-cef-*` CEF cache key; every platform now uses the shared per-OS `.cef` cache key.
- Bumped the package, bundle, canonical spec, docs, and installer default version from `0.21.0` to `0.21.1`.

### Verification

- `cargo fmt --all -- --check`
- `cargo test --all-targets`
- `python3 -m unittest discover -s scripts -p 'test_update_filter_lists.py' -v`
- `ruby -e "require 'yaml'; YAML.load_file('.github/workflows/pr.yml')"`
- Re-ran the `pr.yml` version-consistency grep block with version `0.21.1`.

---

## v0.21.0 — Unreleased

### Added

- **Default search:** fresh profiles and new tabs now default to Google (`https://www.google.com` / `https://www.google.com/search?q=`); DuckDuckGo and Bing remain selectable.
- **Edge-style top HUD:** native strip right of the rail and above the page (`TOP_HUD_HEIGHT = 44`) with a workspace dropdown and inline workspace creation overlay, back/forward/reload controls, a framed URL field with bookmark/copy actions, a blocked-ads shield icon (no numeric badge; tooltip always `"{n} ads blocked"`), a RAM status icon with usage shown only in its tooltip, and Hibernate/Downloads/Settings buttons. The sidebar is now tabs-only.
- **Workspace pickers and theme:** workspace creation/editing shows each Material workspace icon beside its label, paints colour swatches natively with a selection check, and tints the entire chrome palette with the active workspace colour. Live OS theme tracking is removed; OS light/dark is read once at startup only to select the default palette polarity. The downloads bubble no longer shows an overall progress bar.
- **Top rail sidebar toggle and tab ordering:** the sidebar toggle lives in the rail header aligned with the top HUD in both rail modes, New tab appears after the last tab in both expanded and collapsed modes (first when a workspace is empty), and Incognito is offered from the workspace dropdown.
- **Docked DevTools bottom HUD:** `F12`, the rail, tab menu, and command palette open Chromium DevTools in a bottom panel with a resize handle, close button, and pop-out button (`960x720` separate window). On macOS CEF's Chrome-style DevTools NSWindow is docked as a child window beneath the header while the page shrinks above it (other platforms open DevTools in its own window). Page and DevTools rects are recomputed from one layout helper across tab switches, resizes, DPI changes, and rail toggles.
- **Settings dialog:** Settings renders as a centered modal card in the shared transparent overlay window with General, Workspaces, and Import / Export tabs, dismissed by Done, Escape, or outside click. Workspace name/icon/accent edits autosave without a Save button, and closing flushes any pending name once.

### Changed

- Retired the bottom page HUD (`PageHudRenderer`, `PAGE_HUD_*`) in favor of the top HUD and the DevTools-only bottom HUD; `ContentRect::from_window` now accepts saturating left/top/bottom insets.
- Settings no longer claims the shared transparent overlay window; the workspace dropdown joins the shared overlay so it can render above the page.
- Release profile stays on the canonical `lto = "thin"`, `codegen-units = 1`, `strip = true` settings from `AGENTS.md`.
- Bumped the package, bundle, canonical spec, docs, and installer default version from `0.20.0` to `0.21.0`.

### Verification

- `cargo fmt --all -- --check`
- `cargo check --bins` and `cargo check --lib`
- `cargo test --bins` and `cargo test --lib`
- Manual `make dev` verification of top HUD controls, workspace dropdown/inline create, ads badge, RAM readout, sidebar toggle, New tab ordering, docked DevTools open/close/pop-out/resize, and full-page autosaving Settings remains for the user.

---

## v0.20.0 — Unreleased

### Security

- Enabled the CEF sandbox on Windows through CEF 158's bootstrap/client DLL layout. The shared browser code now builds as `kasumi-browser.dll` (from the `kasumi_browser_client` crate library) and exports `RunWinMain` in `src/windows_entry.rs`; CEF's `bootstrap.exe` is staged as `kasumi-browser.exe` beside it. The client forwards the bootstrap-provided `sandbox_info` into both `cef::execute_process()` and `cef::initialize()`, keeps `Settings.no_sandbox = 0`, omits `browser_subprocess_path` via `apply_windows_settings`, and preserves the Windows multi-threaded CEF message loop. A null `sandbox_info` (for example from directly launching the thin binary) or CEF initialization failure logs an error and exits nonzero before the UI loop with no unsandboxed retry or fallback; fatal startup errors are also persisted best-effort to `<data dir>/startup-fatal.log` in addition to stderr/tracing so installed `windows_subsystem` launches still record the failure.
- Added the shared `scripts/stage-windows.sh` staging gate: it requires the release directory's CEF-matching `bootstrap.exe` (copied by `cef-dll-sys` with the runtime files) and the release `kasumi-browser.dll`, copies that bootstrap as `kasumi-browser.exe` with the client DLL, CEF runtime DLLs/data, locales, icon, and optional filters, and fails closed when the release bootstrap, staged client DLL, or required artifacts are missing. `make build-windows`/CI copy `kasumi_browser_client.dll` to `kasumi-browser.dll` before staging, `make windows-installer` requires both staged exe and DLL, and the Windows CI installer job checks the staged bootstrap/DLL, inspects `RunWinMain` when a COFF export tool is available, and verifies the DLL has no `VCRUNTIME` dependency. CEF's bootstrap has an embedded manifest, so no external `.exe.manifest` is staged.

### Fixed

- Windows overlays (command palette, Settings, find bar, menus, and permission prompts) now become active when the Kasumi process owns the foreground window even while the native CEF child view holds keyboard focus, fixing `Ctrl/Cmd+K`, `Ctrl/Cmd+L`, and `Ctrl/Cmd+,` (plus rail/card entries) not opening on Windows.
- Windows transparent overlays now render into an offscreen wgpu texture and present via a per-pixel-alpha layered window (`UpdateLayeredWindow`) instead of the opaque DX12 swapchain surface, so the page stays visible behind the scrim instead of turning black; tooltip and website-notification overlays share the same target.
- The staged `kasumi-browser.exe` bootstrap now has its embedded CEF icon group (ID 32512) replaced with classic 32bpp DIB icon images (16–48 px) from Kasumi's `.ico` via `scripts/embed-windows-icon.py` (Python 3, cross-platform, fail-closed), the main window sets both its window and taskbar icons from that embedded resource, and installer shortcuts plus Add/Remove Programs point at the bundled Kasumi `.ico`; the Windows command palette overlay is skipped from the taskbar.

### Changed

- Moved the crate body to `src/lib.rs` with the `mimalloc` global allocator in the library root, added the `[lib]` target (`cdylib`/`rlib`), and kept a thin `src/main.rs` calling `kasumi_browser_client::run(null)`; `scripts/dev.bat` now builds the library and stages the bootstrap/DLL layout in `target\<profile>` so Windows development never launches the null-sandbox binary.
- Added `apply_windows_settings` and unit tests covering null/non-null Windows `sandbox_info` validation, sandbox-info forwarding in both CEF entry points, `RunWinMain` export source invariants, Windows settings (`no_sandbox = 0`, cleared `browser_subprocess_path`, multi-threaded message loop), Windows staging/Makefile/CI/installer/dev-script packaging invariants, and the absence of an external manifest requirement.
- Updated `Makefile` and PR CI to run `cargo check --lib` and `cargo test --lib` alongside the binary checks/tests.
- Bumped the package, bundle, canonical spec, docs, and installer default version from `0.19.0` to `0.20.0`, and documented Windows bootstrap/DLL staging, fail-closed behavior, signing both staged binaries with the same Authenticode certificate, and remaining Linux sandbox work.

### Verification

- `cargo fmt --all -- --check`
- `cargo check --bins` and `cargo check --lib`
- `cargo test --bins` and `cargo test --lib`
- `make build-windows` and `make windows-staging` (with `llvm-readobj --coff-exports` checking `RunWinMain`)
- Manual HITL Windows smoke (page, WebGL, video, helper process inspection, and missing-DLL fail-closed launch) remains to be recorded.

### Deferred

- Linux `chrome-sandbox`/user-namespace layout remains a separate follow-up story and fails closed until staged.

---

## v0.19.0 — Unreleased

### Security

- Re-enabled CEF's sandbox on macOS and set `Settings.no_sandbox = 0` on every target through `apply_sandbox_settings`; removed the `no-sandbox`, `disable-gpu-sandbox`, and `in-process-gpu` switches and added unit tests that fail if they return. There is no unsandboxed retry or fallback path.
- macOS helper subprocesses (`--type=<value>`) now resolve `libcef_sandbox.dylib` from the app bundle (or the development CEF framework) and initialize the sandbox through a fallible `dlopen`/`dlsym` wrapper before loading the CEF framework. The context stays alive through `cef::execute_process()` and is destroyed explicitly before exit. Main processes skip helper initialization, keep framework-first startup with the helper-aware framework resolver, and preflight the sandbox dylib before `cef::initialize()`. Missing or corrupt artifacts log an error and exit 1 before the UI loop. Unbundled development launches stage the framework into `target/<profile>/devcef/` (APFS clone, reused until the source changes) so sandboxed dev helpers load it from the executable directory instead of the blocked repository `.cef` path; bundled builds keep using the in-bundle framework.
- macOS bundle signing is now inside-out without `--deep`: framework `Libraries` Mach-O files (skipping the JSON Vulkan ICD) → framework bundle → five helper apps with per-role entitlements → main app. `KasumiHelperAllowJit.entitlements` grants `com.apple.security.cs.allow-jit` only to the Renderer and GPU helpers; `KasumiHelper.entitlements` is an empty dictionary for the generic, Alerts, and Plugin helpers; the main app keeps camera and audio-input entitlements. Entitlements always apply (ad-hoc by default), `CODESIGN_IDENTITY` adds hardened runtime and timestamps, any signing error aborts, and the app plus every helper are verified with `codesign --verify --deep --strict`.

### Changed

- Bumped the package, bundle, canonical spec, docs, and installer default version from `0.18.2` to `0.19.0`.
- Recorded the macOS helper sandbox-before-framework exception in `AGENTS.md` section 2.1.2 and documented sandbox, signing, entitlement, verification, and remaining Windows/Linux work in `README.md`.
- Added unit tests for forbidden switches, `no_sandbox = 0`, helper argument detection, macOS sandbox dylib path resolution (bundled, dev, and fail-closed cases), dev framework staging, occlusion-update neutralization, signing order, codesign arguments, entitlement mapping, and verification targets.

### Fixed

- Fixed the macOS close crash (`EXC_BAD_ACCESS` from `WebContentsOcclusionCheckerMac performOcclusionStateUpdates` via `__NSFireDelayedPerform`): pending occlusion-update delayed performs are cancelled and the checker callback is neutralized around `cef::shutdown()` so AppKit teardown cannot invoke Chromium's destroyed content client.

### Verification

- `cargo fmt --all -- --check`
- `cargo check --bins`
- `cargo test --bins`
- `make bundle` (inside-out signing and strict verification)
- Manual HITL macOS smoke (page, WebGL, video, and helper process inspection) remains to be recorded.

### Deferred

- Windows sandbox bootstrap executable/client DLL staging and Linux `chrome-sandbox`/user-namespace layout remain separate follow-up stories; both fail closed until staged.

---

## v0.18.2 — Unreleased

### Security

- Bind notification permission prompts, persisted `site_permissions`, and native notification origins to the trusted browser main-frame origin captured when the renderer request is emitted, never a page-supplied console payload or a later mutable tab URL; settle invalid/empty origins as denied/default instead of hanging the page promise.
- Authorize desktop capture only after the user selects a source in the native display picker and the shim script was delivered to a live frame; bind the authorization to the tab origin with expiry and a small request budget covering the macOS audio-to-video fallback, clear it on navigation/close/hibernation, deny desktop media requests without a matching authorization, restrict picker requests to the active tab (one at a time, bounded token), reject legacy `chromeMediaSource` constraints in the page `getUserMedia` wrapper, and make the shim installation guard non-preemptible by page-created window properties.
- Neutralize spreadsheet formula prefixes in exported history CSV and add regression coverage.
- Create browser-import SQLite snapshots in a unique private per-import 0700 directory with exclusive 0600 files, copy WAL/SHM sidecars, propagate sidecar copy failures instead of silently dropping WAL data, and always clean up.
- Validate persisted `download_directory` and environment home/XDG locations as absolute paths, ignore relative values, and replace predictable shared-temp fallbacks with unique random private `0700` directories that refuse pre-existing or symlinked paths. Database/runtime/import directory creation applies `0700` only to newly created Kasumi leaf directories and never chmods existing shared parents such as `/tmp`.
- Sanitize server-provided download names (Windows reserved device/stream names, ADS colons, trailing dots/spaces, control/bidi/format characters, shell metacharacters, and length) on every platform; open Windows downloads through the full `explorer.exe` path with a single argv element instead of `cmd /C start`.
- Validate HTTP `Content-Range` segment start/end/total and byte counts, use per-download temporary `.kasumi.part` paths, exclude a retrying download from its own collision check, detect destination collisions case-insensitively, replace explicit Save-As targets only after overwrite confirmation, finalize implicit downloads atomically without clobbering, track writer byte-range coverage/disjointness/short writes, and mark Completed/notify only after the writer acknowledges finalization (failed finalize becomes Interrupted plus a Failed notification).
- Drop stale open-tab/view-source events instead of falling back to the active workspace; keep closed private tab ids private for the session; clear only private finished downloads in incognito; tombstone removed downloads and cancel callbacks.
- Reject deletion targets that would migrate normal tabs into the private workspace; validate `focus_tab` before hiding the current view; close late-created CEF browsers for closed/hibernated tabs or during shutdown, preserve `Option` browser identity, match `BrowserClosed` by concrete browser id, purge queued browser spawns on close/hibernate/shutdown, and ignore page events during teardown while shutdown waits for in-flight creations.
- Guard shutdown from new UI actions/shortcuts and browser events, inspect the SQLite WAL checkpoint busy/result and propagate acknowledgement failures, and close in-flight browser creations during teardown.
- Use the top-level document URL and real HTTP method in the adblocker; load optional filter lists in release builds only from the executable directory (manifest path is debug-only) via a single bounded file handle, and route internal-view `on_open_urlfrom_tab` requests consistently through the tab manager.
- Sanitize restored session URLs to `http`/`https`/`file`/`about:blank`/`view-source` web documents; validate restore/site-permission origins; do not write a Chromium BLOCK content setting for transient media prompt dismissal.
- Keep reliable unbounded CEF-to-UI event delivery for lifecycle and download bytes, rate-limit per-tab console ingress, cap pending notification/display/media prompt queues and web-notification entries, cap display-media/notification token lengths, and remove the mismatched-request find-result active-ordinal mutation.
- Fix wgpu texture leaks on failed surface acquisition in all five renderers, validate favicon bitmap dimensions/buffer length and bound them, and apply a shared native-chrome sanitizer for control, bidi, and format characters at title/ingestion and truncation boundaries across tab, workspace, bookmark, history, and notification surfaces.
- Make the legacy bookmarks migration transactional, escape `LIKE` wildcards in history prefix search, make `build.rs` fall back to the next resource compiler on spawn errors as well as failed exits, and add installer ordering/rollback/error guards so uninstaller/shortcut/registry failures abort cleanly.

### Changed

- Bumped the package, bundle, canonical spec, docs, and installer default version from `0.18.1` to `0.18.2`.
- Replaced the README roadmap with a prioritized plan for CEF sandbox enablement, workspace and banking isolation, PQC verification, download quarantine and scanning, URL reputation blocking, Chromium `chrome://` settings access, external-app handoff, clear-data and DNS controls, signed auto-update, picture-in-picture, local AI, and extension support.
- Restored non-macOS compilation of the runtime data directory cache by importing `OnceLock` on every platform.
- Pass the Windows installer staging directory to NSIS as a Windows-native path so the installer job packages staged files correctly.
- Moved inline unit-test modules into per-module `tests.rs` files while keeping them compiled inside their parent modules so private helpers remain testable.
- Upgraded CEF bindings to `158.1.1` (matching CEF 158.0.7 binaries), the egui stack to 0.38, `egui_material_icons` to 0.10, `rusqlite` to 0.44, and `windows-sys` to 0.101. `wgpu` remains on 30 because `egui-wgpu` 0.38.1 depends on `wgpu` 30.
- Resolve the macOS development CEF framework through `cef::sys::get_cef_dir()` and versioned `.cef` layouts instead of a hardcoded flat path, so CEF upgrades pick the matching framework automatically.

---

## v0.18.1 — Unreleased

### Added

- `F5` (Windows/Linux) and `Cmd/Ctrl+R` reload the active tab. `Ctrl/Shift+F5` and `Cmd/Ctrl+Shift+R` perform a hard reload that bypasses the cache. Shortcuts are captured consistently from the native macOS event monitor, the winit window, and CEF's pre-key event path, including the UTF-16 character fallback used by native child views. macOS leaves `F5` to the system brightness keys.
- Windows NSIS installer targets (`make windows-staging`, `make windows-installer`, and `make build-windows-installer`) stage the cross-built release into `target/windows-staging/` and produce `target/kasumi-browser-<version>-setup.exe` with all-users shortcuts, a 64-bit Add/Remove Programs entry with quoted uninstall commands, and an uninstaller.
- Windows cross-builds now use the static MSVC C runtime (`+crt-static`), so the packaged executable does not depend on `VCRUNTIME140.dll`.
- PR CI adds a Windows installer job that builds, stages, runs `makensis`, asserts the setup executable exists, and verifies the executable has no `VCRUNTIME` dependency, plus a version-consistency check across `Cargo.toml`, `AGENTS.md`, `README.md`, `RELEASE_NOTES.md`, and the NSIS default version.
- Unit tests cover runtime path resolution (dev target, copied install, per-OS env, temp fallback), `BrowserEventSender` wake behavior, hibernation tick/pump change reporting, logical CEF bounds at high DPI, repaint deadlines, loop wait deadlines, and version consistency.

### Changed

- Bumped the package, bundle, About-menu version, canonical spec, docs, and lockfile from `0.17.0` to `0.18.1`.
- macOS bundle version is derived from `CARGO_PKG_VERSION` instead of being hardcoded.
- Windows CEF returns to `external_message_pump = 1` with `multi_threaded_message_loop = 0` on the main UI thread; CEF is pumped after tab spawns/watchdog work on Windows and Linux, and CEF/worker events wake the event loop immediately through a `BrowserEventSender` proxy.
- Windows chrome redraw is event-driven: idle loops wait until the next egui repaint or watchdog deadline instead of redrawing at 60 Hz, while shutdown waits use a 16 ms control-flow deadline. `ChromeRenderer` reports its next repaint deadline and ignores very long idle delays.
- CEF `WindowInfo.bounds` uses logical `ContentRect` values on every platform, avoiding double DPI scaling on Windows/Linux; platform view conversion happens once in the native window API. Windows child-view positioning is synchronous on the main thread and checks `SetParent`/`SetWindowPos` results.
- Runtime data/cache resolution uses the repository `target/` directory only when the running executable is actually inside it; installed builds use per-user directories even on machines with a repo checkout, with per-OS env fallbacks and a temp-dir fallback when env vars are missing. The CEF cache lives under `<data dir>/cache`.
- `make clean`, `scripts/dev.sh --clean`, and `scripts/dev.bat --clean` remove both `target/cache` and legacy `target/cef_cache`. The Makefile honors `MAKENSIS ?= makensis`, extracts the version from `Cargo.toml`, and passes it to NSIS as `APPVERSION`.
- NSIS installer is Unicode, uses `SetRegView 64` and `SetShellVarContext all`, refuses to install or uninstall while `kasumi-browser.exe` is running, verifies program-file deletion before removing shortcuts/registry entries, and offers optional per-user data removal under `%LOCALAPPDATA%\KasumiBrowser`.
- Windows sandbox remains disabled through CEF `Settings.no_sandbox = 1` because the sandbox bootstrap/library is not staged; comments and the flags test now state that accurately rather than implying Windows sandbox is enabled.
- README documents NSIS prerequisites, split staging/installer targets, runtime data/cache paths, installer behavior, and the sign-staged-exe-then-installer order.

### Fixed

- Startup wgpu/chrome/window initialization failure now runs the platform-appropriate CEF teardown path and exits with status 1 instead of exiting successfully.
- Windows wgpu initialization tries native DX12 (then WARP) before falling back to ANGLE/GL instead of selecting CEF's bundled Vulkan DLLs; adapter/device creation happens after the main window surface exists.
- Windows builds are marked with the GUI `windows_subsystem` attribute in release builds so no console window is attached.
- The installer `UninstallString`, `QuietUninstallString`, and `InstallLocation` registry values are quoted, handling install paths with spaces; the uninstaller keeps shortcuts/registry intact when program deletion fails so it can be retried.
- macOS/Linux behavior for CEF pumping and per-frame chrome redraw is preserved.
- Windows CEF now uses CEF's multi-threaded message loop; the previous external-pump path re-entered winit's Win32 dispatch and never created the browser. Child-view show/resize/hide calls are asynchronous across the CEF UI thread, and CEF `WindowInfo.bounds` uses physical pixels so HiDPI displays no longer under-size the child view over the rail.
- Software wgpu adapters (WARP, SwiftShader, llvmpipe, Microsoft Basic Render Driver) throttle chrome animation repaints to 10 fps, preventing a spinning loader from consuming a full CPU core in a VM.
- Added startup/CEF lifecycle diagnostics for Windows troubleshooting.

### Known issue

- The Windows command palette (`Cmd/Ctrl+K` or `Cmd/Ctrl+L`) does not open yet; the transparent overlay activation path remains under investigation.

### Verification

- `cargo fmt --all -- --check`
- `cargo check --bins`
- `cargo test --bins` — 280 browser tests plus 8 bundle tests
- `makensis -DAPPVERSION=<version> -DSTAGING_DIR=<temporary fixture> installer/kasumi-browser.nsi` — compiled cleanly

---

## v0.17.0 — 2026-11-27

### Added

- Portable bookmark and history export from the Import / Export page and command palette. Bookmarks are written as Netscape bookmark HTML for Chrome, Edge, Firefox, and Safari import; history is written as CSV with Unix epoch and ISO-8601 UTC timestamps because browsers do not share a history import format.
- Export files are written to the configured download folder by a background worker, with SQLite reads off the UI and CEF threads and a native success/failure toast. Private spaces refuse exports.
- Regression tests for bookmark HTML nesting and escaping, CSV quoting and UTC conversion, requested-file selection, palette export actions, and command dispatch.

### Changed

- The Settings Import page is now Import / Export and includes export format guidance.
- Bumped the package, bundle, About-menu version, canonical spec, docs, and lockfile from `0.16.0` to `0.17.0`.

### Verification

- `cargo fmt --all -- --check`
- `cargo check --bins`
- `cargo test --bins` — 263 browser tests plus 4 bundle tests
- `cargo build --release`

---

## v0.16.0 — 2026-11-27

### Added

- Native history manager on the shared transparent overlay. `Cmd/Ctrl+Y`, the macOS app menu, and the command palette open a searchable, bounded snapshot of visited pages with titles, URLs, visit counts, relative timestamps, reopen, delete, and a two-click guard around Clear all history. Large snapshots are rendered in pages with a Show more control.
- Bookmarks and History entries in the macOS app menu, matching the existing bookmark-manager and history keyboard shortcuts.
- Background SQLite worker commands for loading, deleting, and clearing history, plus fresh bookmark/history snapshots after a successful browser import. Replies are awaited off-thread so winit and CEF never block on SQLite.
- Regression tests for Material Symbols palette icons, history filtering and timestamps, history shortcut mapping across winit/NSEvent/CEF, history state mirroring, and the new SQLite commands.

### Fixed

- Command-palette icons now use registered Material Symbols private-use glyphs with an explicit font size and chrome colour instead of ad-hoc Unicode characters that could render blank.
- Imported bookmarks and history now appear in their native managers immediately after the import transaction commits, without requiring an app restart.
- The macOS About-menu version is derived from the package version instead of being hardcoded.

### Changed

- History snapshots now load on the SQLite worker during startup instead of blocking window resume, and the recent-row query follows the existing `last_visited` index without a secondary sort.
- History search returns row indices instead of cloning the full snapshot, and only one page of rows is laid out per frame.
- Bumped the package, bundle, About-menu version, canonical spec, docs, and lockfile from `0.15.0` to `0.16.0`.
- Browser import remains password-free; Safari history remains unsupported.
- Manual Windows/Linux verification still needs to cover the new history manager alongside the existing outstanding flows.

### Verification

- `cargo fmt --all -- --check`
- `cargo check --bins`
- `cargo test --bins` — 259 browser tests plus 4 bundle tests
- `cargo build --release`

---

## v0.15.0 — 2026-11-27

### Added

- Native browser data import from locally installed Chrome/Chromium, Edge, Firefox, and Safari profiles. The Import page in Settings discovers profiles off-thread and lets the user choose bookmarks, history, or both.
- Parsers read Chromium JSON bookmarks and SQLite history, Firefox `places.sqlite`, and Safari `Bookmarks.plist` via `plutil`. Only HTTP(S) URLs are imported, with normalized URLs, preserved titles/folders/visit counts, bounded field lengths, and per-batch deduplication.
- Import progress is surfaced in the native Import page, with a Cancel action that cooperatively stops parsing and rolls back the SQLite transaction before commit.
- A command-palette entry and `SettingsTab::Import` page provide a keyboard-first path to browser import.

### Changed

- Bumped the package, bundle, About-menu version, canonical spec, docs, and lockfile from `0.14.0` to `0.15.0`.
- Imported bookmarks are placed in an `Imported Browser` or `Imported Firefox` / `Imported Safari` folder in the active normal workspace. Duplicate URLs are updated in place; private spaces reject imports.
- Browser import never touches passwords or credential vaults; Safari history remains unsupported.

### Verification

- `cargo fmt --all -- --check`
- `cargo check --bins`
- `cargo test --bins` — 250 browser tests plus 4 bundle tests
- `cargo build --release`
- Cross-platform PR checks on macOS 15 Intel, Windows, and Linux

---

## v0.14.0 — 2026-11-27

### Added

- Native printing through CEF's platform print path. `Cmd/Ctrl+P` works from the main window, the macOS app menu, the native command palette, and the CEF web view while the page has keyboard focus.
- A command-palette action for printing the active page, with the same shortcut label shown in the palette and app menu.
- Linux printing through a CEF `PrintHandler`: Kasumi supplies a native Rust/egui print panel with printer, paper, copies, orientation, colour, and selection controls, then spools CEF's print-ready PDF with `lp`. CUPS destinations are discovered off the UI thread with `lpstat`.
- Native success/error toasts for Linux print-job outcomes.

### Changed

- Bumped the package, bundle, About-menu version, canonical spec, docs, and lockfile from `0.12.0` to `0.14.0`.
- macOS and Windows keep CEF's default platform print dialog; only Linux attaches Kasumi's `PrintHandler`.
- Removed the Linux print handler from the roadmap now that the native dialog and CUPS spooler path are implemented.

### Verification

- `cargo fmt --all -- --check`
- `cargo check --bins`
- `cargo test --bins`
- `cargo build --release`
- `cargo check --target x86_64-unknown-linux-gnu --bins`

---

## v0.12.0 — 2026-11-27

### Added

- Native find in page (`Cmd/Ctrl+F`) with a floating find bar, match count, previous/next navigation, and close control.
- Rich snippet results with bounded context, bold and per-term colour highlighting, heading breadcrumbs, hover previews, and click-to-jump navigation.
- Regex, whole-word, and multi-term find modes, inline invalid-regex feedback, and an optional source-text filter.
- `This tab` and `All tabs` scopes with grouped cross-tab results, favicon/title/count metadata, and wake-and-search replay for hibernated tabs.
- Copy actions for matching lines, sentences, and hrefs. Native CEF find remains authoritative for substring counts and ordinals while the bounded renderer bridge supplies snippets.

### Changed

- Bumped the package, bundle, About-menu version, canonical spec, docs, and lockfile from `0.11.0` to `0.12.0`.
- Rewrote the README feature list to cover all shipped functionality and removed DPI/pixel-size details that are not useful to users.
- The shared native overlay re-syncs its size and position to the main window on every modal update, so overlays follow display and DPI changes and repeated `Cmd/Ctrl+F` reopening.
- Find-bar tooltips use shadowless styling so the card does not leave a shadow after the snippet drawer closes.

### Fixed

- The find bar stays inside the browser window on secondary displays and small viewports, and repeated `Cmd/Ctrl+F` re-shows, repositions, and refocuses it instead of redrawing a hidden or stranded overlay.
- The overlay stays above the browser while Kasumi is active but no longer floats above other apps or steals their keyboard focus.
- Hibernated tabs found by `All tabs` replay the query on wake without restarting the whole sweep, and delayed native find results no longer overwrite advanced rich-query state.

### Verification

- `cargo fmt --all -- --check`
- `cargo check --bins`
- `cargo test --bins` — 229 browser tests plus 4 bundle tests
- `cargo build --release`
- Interactive macOS verification confirmed find results, cross-tab grouping, display-drag recovery, repeated `Cmd/Ctrl+F`, and normal layering behind other apps.

---

## v0.11.0 — 2026-11-27

### Added

- Native Web Notification API support. A renderer shim replaces `window.Notification` so pages can request permission, construct notifications, call `notification.close()`, and register `click`, `show`, `close`, and `error` handlers without depending on CEF's missing Alloy notification presenter.
- A native permission prompt for website notifications, using the same modal surface as WebRTC prompts. Normal-space decisions are stored in `site_permissions` and restored on startup; Incognito decisions stay in memory and are dropped with the private workspace. Escape or click-outside dismissal leaves the page in the askable `default` state.
- Clickable native notification cards in a small always-on-top window. Activating a card focuses the originating tab and dispatches the page's `click` handler; the close button dispatches `close`. Notifications queue behind modal chrome and respect `requireInteraction`.
- Notification ids and payloads are capped and validated before reaching native chrome, and notifications are only displayed for tabs whose origin has a saved grant.

### Changed

- Bumped the package, bundle, About-menu version, canonical spec, docs, and lockfile from `0.10.0` to `0.11.0`.
- Added find in page (`Cmd/Ctrl+F`) to the future-development roadmap.

### Fixed

- The notification card's Material Symbols close glyph now renders correctly in its standalone native window.
- Notification cards keep their logical size when the browser is moved between displays with different scale factors.

### Verification

- `cargo fmt --all -- --check`
- `cargo check --bins`
- `cargo test --bins` — 224 browser tests plus 4 bundle tests
- `cargo build --release`

---

## v0.10.0 — 2026-11-26

### Added

- Native WebRTC media-access prompts bridge CEF camera, microphone, and desktop audio/video capture requests into the egui chrome. Allow/Deny decisions resolve each CEF callback exactly once on the main UI thread.
- Normal-space permission decisions are remembered in SQLite WAL by origin. Incognito requests never reach SQLite; their decisions stay in memory until the private workspace closes.
- `getDisplayMedia` opens a native Kasumi display/window picker. CoreGraphics enumerates connected displays and on-screen application windows, and the selection is passed to Chromium through legacy mandatory desktop-capture constraints carrying the exact `DesktopMediaID`, so second displays and individual apps can be shared from an Alloy embedded browser.
- Added the native Kasumi app icon set. The macOS bundle uses `assets/icons/mac/kasumi-browser.icns`, the Windows executable embeds `assets/icons/windows/kasumi-browser.ico`, and Linux-ready PNG/SVG assets are included.

### Changed

- Bumped the package, bundle, About-menu version, canonical spec, docs, and lockfile from `0.9.0` to `0.10.0`.
- Condensed `README.md` into a concise overview while keeping build, signing, verification, roadmap, and filter-list instructions.
- Added `make build-windows`, which cross-compiles with `cargo xwin build --release --target x86_64-pc-windows-msvc`, using a Windows-specific CEF path and local LLVM tools.

### Fixed

- “Close other tabs” now preserves pinned tabs and disables itself when there are no unpinned tabs to close.
- Camera/microphone grants use the correct CEF callback: embedded browsers stay on Alloy style, Chrome-style permission prompts are mapped from CEF's permission-type bitmask (including camera pan/tilt/zoom), and one Allow/Deny resolves the prompt together with the matching media-access callback so the camera is actually granted.
- Chrome-runtime permission prompt callbacks now use CEF's guarded `DISMISS` result instead of `ACCEPT`/`DENY`. Chromium's `Accept`/`Deny` paths consume every request callback unconditionally and trapped when Google Meet's prompt outlived its request. Kasumi grants the live WebRTC request through the media-access callback and writes the camera/microphone content settings separately, so future requests are auto-approved without creating another fragile one-shot prompt callback.
- Pending permission callbacks are dropped during committed navigation, browser close, hibernation, tab close, and shutdown instead of being invoked against torn-down Chromium state. This addresses the bundled macOS force-close after choosing **Use mic and camera** in Google Meet without leaving the camera blocked.
- `getDisplayMedia` now enables CEF's screen-capture path and uses Kasumi's own native screen/window picker, including a second display or a specific window, instead of falling back to Chromium's first-screen-only `TYPE_SCREEN, -1` source. Chrome style cannot be used with a native parent on macOS, so the picker is implemented in the Rust shell. Standard `getDisplayMedia` drops content-capture device IDs in Chromium 156; the page-facing shim therefore resolves the chosen source with Chromium's legacy `getUserMedia` mandatory desktop-capture constraints.
- Screen sharing retries video-only when macOS denies system-audio capture. Sites that request display audio now still receive the selected display or window instead of having the entire `getDisplayMedia` promise fail with `NotAllowedError: Permission denied by system`.
- Meet requests microphone and camera as separate concurrent `getUserMedia` calls. Chromium's capture service rejects video when audio is already starting, which left Meet stuck on **Camera is starting**. Remembered microphone grants now wait 150 ms so a simultaneous camera request can start first, and the renderer shim serializes later audio/video requests. Meet prejoin now receives live microphone and camera tracks.
- The native display/window picker uses Material Symbols screen and window glyphs instead of emoji, so source rows no longer show missing-glyph boxes.
- Saved camera/microphone decisions are restored into Chromium's content settings at startup as well as when a new request is auto-resolved. Sites such as Google Meet now see the persisted decision instead of treating the origin as still in the "ask" state.
- The macOS bundle now carries `NSScreenCaptureUsageDescription` and `NSAudioCaptureUsageDescription` in the main app and every CEF helper app, so Chromium can request screen and system-audio capture from the process macOS holds responsible. It also declares `CFBundleIconName` alongside `CFBundleIconFile` so Finder and the Dock resolve the bundled `.icns` artwork instead of falling back to a generic icon.
- Documented the macOS TCC difference between `make dev` and the Finder-launched bundle. Terminal may already hold camera, microphone, and screen-recording approval, while `target/bundle/kasumi-browser.app` needs its own **Screen & System Audio Recording**, **Camera**, and **Microphone** approvals before Meet can use them. Quitting and reopening the bundle after granting access is required.
- `make bundle` now ad-hoc signs the app by default. Unsigned bundles no longer reliably produced Camera/Microphone TCC prompts, so the app could fail with `NotReadableError` despite the usage descriptions. `CODESIGN_IDENTITY` selects a Developer ID Application identity and adds hardened-runtime camera/audio entitlements from `assets/macos/KasumiBrowser.entitlements`. Ad-hoc signatures change on rebuild, so TCC approval must be repeated after replacing a development bundle.

### Verification

- `cargo fmt --all -- --check`
- `cargo check --bins`
- `cargo test --bins` — 211 browser tests plus 4 bundle tests
- `cargo build --release`
- Windows `cargo xwin check --target x86_64-pc-windows-msvc` and `make build-windows`
- `make bundle` with `CFBundleIconName`, `CFBundleIconFile`, and matching source/bundled `.icns` hashes
- Bundled-app CDP probe on a never-seen HTTP origin showed the native camera/microphone prompt, accepted Allow, and returned live camera and microphone tracks
- Bundled-app CDP probes on fresh HTTP origins showed the display/window picker, accepted the native screen-recording prompt, and returned live streams for the second display (`screen:1489838273:0`, 3440×1440) and an individual app window (`window:1354:0`, 1720×1440), with matching `deviceId` settings
- A display-audio request was confirmed to fail at the macOS system-audio layer; the video-only retry returned a live selected-display stream
- Finder-launched bundle reproduced the TCC screen-recording prompt; all main and helper `Info.plist` files carry screen/audio usage keys, and bundled `getUserMedia` returned live camera/microphone tracks after a clean relaunch
- Finder-launched Meet room `https://meet.google.com/goo-rkhj-xze` now returns live microphone and FaceTime camera tracks for Meet's concurrent prejoin requests
- Native display picker source rows render Material Symbols screen/window icons without missing-glyph boxes
- Ad-hoc signed bundle presented the macOS microphone prompt; after Allow, bundled `getUserMedia({audio:true, video:true})` returned live built-in microphone and FaceTime camera tracks

---

## v0.9.0 — 2026-11-25

### Added

- Native Incognito mode, opened with `Cmd/Ctrl+Shift+N`, the macOS **Kasumi Browser → New Incognito Window** menu item, the rail incognito buttons, or the command palette. It uses one reserved private workspace and a lazily created CEF `RequestContext` with an empty cache path and no session-cookie persistence.
- Private tabs show a clear incognito icon and tooltip, and command-palette bookmarks and rail move actions are unavailable while incognito is active. Closing the last private tab removes the private workspace and drops the CEF request context, returning to the normal space that was active beforehand.

### Changed

- Reduced both bottom page HUD strips from 32 DIPs to 24 DIPs, with 18×18 icon buttons, a 2 DIP icon inset, 2 DIP vertical margin, and 9 pt numeric labels.
- Bumped the package, bundle, About-menu version, canonical spec, docs, and lockfile from `0.8.1` to `0.9.0`.

### Fixed

- Long rail and page-HUD tooltip labels now wrap inside a text-sized card that grows vertically. The card width follows the longest laid-out row up to a bounded maximum, so incognito, workspace, and URL tooltips stay readable instead of running outside the translucent overlay.

### Privacy

- Private navigations and titles never emit `history` writes, and private tabs/workspaces are filtered from session and workspace snapshots.
- Private bookmarks and downloads never reach SQLite. Private download IDs stay in memory so late CEF callbacks cannot leak rows after the source tab closes, and retrying a private CEF download reopens its URL inside incognito.
- Middle-click links, foreground popups, duplicates, reopened tabs, and view-source navigations inherit the source workspace, so a private page cannot escape into a persisted browser context.
- Session restore defensively ignores private rows from a stale or corrupt database instead of folding them into a normal workspace.

### Verification

- `cargo fmt --all -- --check`
- `cargo check --bins`
- `cargo test --bin kasumi-browser` — 188 tests
- `cargo build --release`

---

## v0.8.1 — 2026-11-25

### Added

- `Cmd/Ctrl+Shift+C` copies the active page URL and shows the native **Copied** confirmation. The shortcut works from the native shell and from the CEF web view, so it behaves the same whether the rail or the page has keyboard focus, and plain `Cmd/Ctrl+C` still copies the page's text selection.

### Fixed

- macOS bottom-HUD and rail tooltips now keep working after the CEF page takes keyboard focus. AppKit stops delivering `mouseMoved:` to the winit view at that point; the shell now installs a local `NSEvent` mouse monitor and polls the pointer position as a fallback, feeding `CursorMoved` back into egui.
- Tooltips no longer hide themselves on the spurious `CursorLeft` event emitted when the click-through tooltip window is ordered front, and the browser window is re-focused after showing so page keyboard input is preserved.
- The chrome, command palette, tooltip, and page HUD renderers now treat wgpu's `Occluded` (and `Timeout`) surface status as a normal frame skip instead of a warning. Previously a minimized or covered window logged `wgpu surface error: Occluded` on every redraw, at display refresh rate, while it was hidden. `Outdated` and `Lost` surfaces now reconfigure themselves immediately rather than waiting for a resize, so display changes and wake-from-sleep no longer leave a chrome surface blank.

### Changed

- Updated the dependency set to current releases: `egui`/`egui-wgpu`/`egui-winit` 0.37, `egui_material_icons` 0.9, `wgpu` 30, `rusqlite` 0.43, `sysinfo` 0.40, `objc2` 0.6, `objc2-app-kit`/`objc2-foundation` 0.3, `block2` 0.6, `windows-sys` 0.61, `x11rb` 0.14, and `pollster` 1.
- Bumped the package, bundle, About-menu version, canonical spec, docs, and lockfile from `0.8.0` to `0.8.1`.

### Verification

- `cargo fmt --all -- --check`
- `cargo check --bins`
- `cargo test --bin kasumi-browser` — 178 tests
- `cargo build --release`

---

## v0.8.0 — 2026-11-25

### Added

- Native bookmark manager improvements in a dedicated `Cmd/Ctrl+Shift+B` dialog: search by title, URL, or folder; select a row to edit its title and URL; move it between workspace-named folder options; and delete individual bookmarks with icon-only actions. Open it from the shortcut, the command palette's **Open bookmark manager** command, or the rail **Settings** button. Edits are keyed by the original `(workspace_id, url)` pair and persisted through the SQLite worker, so in-memory bookmarks added with a temporary id can still be saved safely.
- Toggle the current page's bookmark from the expanded rail address field or the command palette. An outlined star means the page is not bookmarked; clicking saves it and shows **Bookmark saved**. A filled accent star means it is bookmarked; clicking removes it and shows **Bookmark removed**.
- Transparent click-through native notifications for terminal download outcomes. Completed transfers show **Download complete** with the file name; interrupted transfers show **Download failed**. The notification appears above the CEF child view without stealing focus or blocking page input, and dismisses automatically.
- A native **Copied** confirmation after copying the URL from the rail address field.
- Verification coverage for bookmark search/normalization, bookmark manager layout, duplicate bookmark move rejection, command-palette bookmark actions, bookmark toggle/un-bookmark state, outlined-star geometry, terminal download notification transitions, and native toast mapping/queueing.

### Changed

- Widened the expanded rail from 180 px to 208 px so vertical tabs and the framed address field have more comfortable room.
- The expanded rail now places **New tab** immediately below pinned tabs. Command and DevTools moved to a bottom-left page HUD above the CEF view; blocked-request count and RAM usage moved to a bottom-right page HUD.
- Right-clicking an unpinned tab offers **Move tab to** another workspace; pinned tabs are excluded.
- The rail address field now has compact bookmark and copy actions, and long URLs still scroll inside the field instead of stretching the frame. The bookmark action uses a native outlined star when unbookmarked and the filled Material star when saved.
- Bumped the project, macOS bundle, About-menu version, docs, canonical spec, and lockfile from `0.7.0` to `0.8.0`.
- Updated CEF to `156.7.0+156.0.31`, `adblock` to `0.13.6`, and `url` to `2.5.9`; the egui/wgpu/rusqlite/sysinfo major versions remain pinned until a dedicated migration.

### Fixed

- Moving a bookmark onto a URL that already exists in the target workspace is rejected before changing in-memory state, preventing SQLite uniqueness failures from silently diverging from the UI.
- Terminal downloads first observed already complete or interrupted now emit a native notification instead of being missed.
- Toasts raised while Settings, the command palette, a tab menu, or the downloads bubble is open wait until the modal closes, then start their four-second timer. Multiple outcomes are shown in order instead of overwriting each other.
- Toast-only overlays stay click-through and leave keyboard focus on the browser; opening a modal from that state now correctly transfers focus to the overlay, and closing it returns focus to the browser.
- A navigation that turns into a download now cancels the blank-frame retry for that tab, preventing duplicate transfers and the second “save as” dialog from being canceled.

### Known Issues

- **macOS bottom HUD and rail tooltips** may still fail to appear, particularly after the CEF page has keyboard focus. The HUD sets the tooltip state, the native overlay is created at always-on-top level with an inactive window, and winit now has an `NSTrackingArea`; the remaining macOS event-routing/window-ordering problem is not resolved in this release.

### Verification

- `cargo fmt --all -- --check`
- `cargo check --bins`
- `cargo test --bin kasumi-browser` — 174 tests
- `cargo build --release`
- PR CI checks formatting, binaries, and unit tests on macOS 15 Intel, Windows, and Linux; interactive macOS verification is required before merge.

---

## v0.7.0 — 2026-11-24

### Added

- Native download manager with a WAL-backed history, active progress, speed, file path, pause/resume/cancel, retry, remove-info, clear-finished, open-file, and show-in-folder controls. Downloads run through CEF's existing browser process and native child views, with no save prompt, OSR view, or second renderer.
- Parallel segmented HTTP(S) downloads. After CEF resolves the destination, Kasumi cancels the CEF copy and fetches up to eight balanced `Range` segments through CEF `URLRequest`s, writing to a `.kasumi.part` file on a background Rust thread and renaming it on completion. Pause cancels active requests; resume continues from each segment's last byte; retry starts a fresh generation so late callbacks cannot corrupt the file. Each download row shows the active connection count, and non-HTTP or non-range-capable transfers still work as a single native request.
- An Arc/Edge-style native downloads bubble replaces the former Settings page. Its header aggregates active/done/failed transfers and overall progress. Active rows show a progress bar with icon-only pause/resume and cancel buttons at its right edge; finished rows drop the bar and swap those icons for open-file and show-in-folder. Each row also shows speed, path, connection count, retry, and remove-info controls. The rail Downloads button carries an active-transfer count badge (or a quiet history dot), so download activity is visible in both rail modes. Open the bubble from the rail button, `Cmd/Ctrl+J`, the macOS **Kasumi Browser** app menu, or the command palette; a new transfer reveals it automatically. Stale downloads are marked interrupted after a restart so Retry is always available instead of dead controls. Downloads now always use the configured folder (default: the platform Downloads directory) rather than CEF's temporary directory, so long transfers cannot lose their part file to temp cleanup. The General settings page exposes a custom download folder and an **Ask where to save each file** toggle, and failed part-file finalizations are demoted to Interrupted instead of showing a Completed row for a missing file.
- Rail and menu refinements: the collapse/expand control now sits at the bottom of the tab manager with a clearer sidebar glyph, the expanded rail has an editable/copyable address field, macOS shell actions live directly in the **Kasumi Browser** app menu rather than a separate File menu, and the app-menu title is `Kasumi Browser` for unbundled binaries. Rail tooltips are now compact and translucent so the page stays visible through the native overlay. The rail now restores its collapsed/expanded state on launch, collapsed workspace icons are centered with even spacing, and the expanded URL field stays inside the rail with side margins, and long URLs scroll within the field instead of stretching the frame.
- Session restore now has a configurable startup mode in **Settings → General → Startup**: **Last used space** (default) reopens the workspace active at shutdown, while **Default space** always opens the workspace selected in Workspaces.
- Added a `npm run dev`-style launcher: `./scripts/dev.sh` / `make dev` (and `scripts\dev.bat` on Windows) with options for a clean CEF cache, release mode, `cargo-watch` auto-restart, and a custom `RUST_LOG` level.
- Incognito mode research notes in the README future-development roadmap.
- Version bumped from `0.6.0` to `0.7.0` across the package, lockfile, canonical spec, bundle metadata, About menu, and docs.

### Fixed

- Downloads now pass CEF a full target path including the suggested filename and preserve that name when the native segmented engine takes over, so files keep their extension instead of being saved as an extensionless `download`.
- Removed the crashing private `NSProcessInfo.setName:` call; modern macOS now probes `setProcessName:` with a safe fallback.
- The download-folder field is disabled while **Ask where to save each file** is enabled, and download-row action icons are smaller with no filled background.
- Added ETA text to individual download rows and to the aggregate downloads-bubble header.

### Verification

- `cargo fmt --all -- --check`
- `cargo check --bins`
- `cargo test --bin kasumi-browser` — 155 tests
- `cargo build --release`
- PR CI checks formatting, binaries, and unit tests on macOS 15 Intel, Windows, and Linux; interactive macOS verification is required before merge.

---

## v0.6.0 — 2026-11-24

### Added

- Native Workspaces. Each workspace owns its pinned and regular tabs, remembers the tab selected in it, and can be switched from a dedicated strip in both rail modes. Workspace metadata and per-workspace session tabs persist in SQLite, and startup still spawns only the active tab while restoring every other tab as hibernated.
- The native Settings dialog is split into **General**, **Workspaces**, and **Bookmarks** pages. The Workspaces page lists every workspace with Default/Active badges and edits the selected workspace with Material Symbols icon buttons. Creation uses a dedicated mode opened by **New workspace** or the rail `+`; its form replaces the list/editor instead of appearing beside an existing workspace, **Back** returns without creating, and a successful create returns to the list with the new workspace selected. Switching, default selection, and deletion remain explicit actions. The accent tints only native chrome accents — rail, command palette, tab borders, loading indicator, and tooltips — so CEF page colours are untouched.
- Any workspace can be selected as the default workspace. The default controls which workspace opens at startup; switching workspaces during the current session still takes effect immediately. Deleting the default workspace promotes another workspace instead of leaving the browser without a startup space.
- Workspace-named bookmark folders. Saving a bookmark uses the active workspace name; every bookmark remains globally visible and can be opened from any other workspace. The Bookmarks Settings page lists folders and includes an **Open** action for each saved page.
- SQLite schema and migrations for `workspaces`, workspace-aware `session_tabs`, and workspace-scoped bookmarks. Legacy databases gain a default `Personal` workspace, legacy `Toolbar` bookmarks are moved into it, and session/bookmark reads tolerate older column layouts. A persisted `is_default` flag is backfilled from the previous active workspace.
- Unit tests for workspace tab/pin/bookmark ownership, workspace-aware insertion order, unique workspace names, accent tinting, workspace persistence, stale-workspace normalization, default-workspace startup/selection/deletion and empty-workspace restore, separate edit/create drafts, dedicated create-mode state, collapsed workspace switching and tooltips, collapsed status-badge sizing, Settings page selection, bookmark folder isolation, `Cmd/Ctrl+Q` routing, legacy database migration, and closing the last tab in a workspace.

### Changed

- The collapsed and expanded rails now show a workspace switcher above the tab list; tabs are filtered to the active workspace, and pinned tabs remain at the top of each workspace group. Collapsed mode uses larger 34×34 icon buttons, accent borders, a current-space dot, and name tooltips so spaces can be changed without expanding the rail. Its RAM and ad-block status icons now use dedicated 20 px badge rows with value tooltips instead of the expanded rail's 15 px icon size. The redundant `KASUMI` rail title was removed.
- The rail's **New workspace** button opens directly in Workspaces create mode; the regular Settings button and `Cmd/Ctrl+,` still open General first. Settings actions use Material-style filled/tonal/outlined icon buttons, and editing uses an explicit **Save changes** action.
- Command-palette tab results now show their workspace name alongside the URL.
- Closing the active tab keeps the user in the same workspace when other tabs remain, and opens a fresh tab there instead of jumping to another workspace when it was the workspace's last tab.
- Bookmark folder renames are scoped by workspace id, so archived folders from deleted workspaces are never accidentally renamed with an unrelated active workspace.
- Bumped the project, macOS bundle, About-menu version, docs, and lockfile from `0.5.2` to `0.6.0`.
- Expanded **Future Development** with out-of-the-box picture-in-picture research: prefer Chromium's native PiP in CEF, avoid an OSR/second-renderer fallback, and route native overlay lifecycle through the existing UI action and platform-view paths.

### Fixed

- Deleting a workspace no longer discards its bookmarks; its folder is archived as `Archived {name}` and its tabs move to the first remaining workspace.
- Duplicate workspace names are rejected by appending `2`, `3`, and so on, keeping bookmark folder names unambiguous.
- Closing the last tab in one workspace no longer silently switches to a different workspace.
- Restoring a session no longer overrides the chosen default workspace with another workspace's saved tab when the default has no saved tabs.
- Editing a workspace name no longer renames that workspace when **Create workspace** is clicked. Creation now has its own mode and draft, so changing `Personal` to `asd` and creating a workspace leaves `Personal` intact and creates only the new workspace from the create form.
- `Cmd+Q` now closes the app gracefully. The macOS app menu includes **Quit Kasumi Browser**, the native event monitor maps `Cmd+Q`, and the main keyboard handler maps `Ctrl/Cmd+Q` to the same deferred CEF/SQLite shutdown path as the window close button.
- Existing databases created by the first Workspaces build now migrate before the default-workspace row is written, so startup no longer fails with `table workspaces has no column named is_default`. The previously active workspace is promoted to default.
- Collapsed-rail RAM and ad-block icons no longer stay at the expanded rail's 15 px size. Both status badges now reserve a 24 px collapsed row with a 20 px glyph and show their current value in a tooltip.

### Verification

- `cargo fmt --all -- --check`
- `cargo check --bins`
- `cargo test --bin kasumi-browser` — 124 tests
- `cargo build --release`
- PR CI checks formatting, binaries, and unit tests on macOS 15 Intel, Windows, and Linux; interactive macOS verification is required before merge.

---

## v0.5.2 — 2026-11-24

### Changed

- Expanded **Future Development** with Google Meet/WebRTC research notes: CEF-to-egui permission callback bridge, media-access and site-permission prompts, screen-share source selection, macOS camera/microphone entitlements, and persisted permission decisions.
- Added tiny local AI research notes covering sub-0.4B on-device model candidates (`LFM2.5-230M`, `Gemma-3-270M-it`, `SmolLM2-360M-Instruct`), `Q8_0` quantization, grammar-constrained output, and a 2048-token context cap.
- Documented a proposed CEF/Chromium engine update process: scheduled crates.io check, review PR with coordinated version bump, full three-platform CI plus runtime smoke test, and delivery through signed GitHub Releases rather than runtime binary swaps.
- Gated the macOS-only `KasumiEvent` variants behind `cfg(target_os = "macos")` so Windows and Linux no longer emit dead-code warnings.
- Bumped the project, macOS bundle, About-menu version, docs, and lockfile from `0.5.1` to `0.5.2`.

### Verification

- `cargo fmt --all -- --check`
- `cargo check --bins`
- `cargo test --bin kasumi-browser` — 103 tests
- `cargo build --release`
- PR CI checks formatting, binaries, and unit tests on macOS 15 Intel, Windows, and Linux.
- No user-visible behavior changed in this release.

---

## v0.5.1 — 2026-11-23

### Fixed

- DevTools can be brought forward again after a window resize: F12 and the DevTools rail action now call `show_dev_tools` even when a DevTools browser already exists, letting CEF focus the existing window instead of returning early.
- Middle-clicking a link no longer navigates the current tab. CEF's open-from-tab disposition is mapped to a Kasumi tab: middle-click opens a live background tab, while Ctrl/Cmd+click and popup-style dispositions open a foreground tab.
- Background tabs opened this way hide their native child view until selected and participate in normal hibernation/session persistence. Browser creation now uses CEF's cross-platform `set_as_child` helper so the same path compiles on macOS, Windows, and Linux; macOS uses CEF's `hidden` flag, Windows clears `WS_VISIBLE`, and Linux unmaps the X11 child on creation. CEF window handles now convert between pointer and XID forms through one shared helper.
- Bumped the project, macOS bundle, About-menu version, docs, and lockfile from `0.5.0` to `0.5.1`.

### Verification

- `cargo fmt --all -- --check`
- `cargo check --bins`
- `cargo test --bin kasumi-browser` — 103 tests
- `cargo build --release`
- PR CI checks formatting, binaries, and unit tests on macOS 15 Intel, Windows, and Linux.

---

## v0.5.0 — 2026-11-23

### Added

- Persistent pinned tabs: pin or unpin from the rail context menu, command palette, or clickable rail pin badge. Pinned tabs occupy a compact section at the top of both rail modes and are stored in SQLite session snapshots, including a migration for databases created by older releases.
- Closed-tab undo preserves pin state, and new tabs, duplicates, and restored sessions keep pinned tabs ahead of regular tabs.
- Bumped the project, macOS bundle, About-menu version, docs, and lockfile from `0.4.1` to `0.5.0`.

### Verification

- `cargo fmt --all -- --check`
- `cargo check --bins`
- `cargo test --bin kasumi-browser` — 96 tests
- `cargo build --release`

---

## v0.4.1 — 2026-11-23

### Changed

- Consolidated the README’s “will be added later” items into **Future Development** and identified pinned tabs as the next feature because they deliver immediate value and provide the foundation for per-workspace pinned lists.
- Bumped the project, macOS bundle, About-menu version, docs, and lockfile from `0.4.0` to `0.4.1`.

### Verification

- `cargo fmt --all -- --check`
- `cargo check --bins`
- `cargo test --bin kasumi-browser`
- No runtime behavior changed in this documentation release.

---

## v0.4.0 — 2026-11-23

### Added

- Native Settings overlay opened with `Cmd/Ctrl+,`, the bottom rail **Settings** button, the macOS **File → Settings…** menu, or the command palette. It renders in the existing transparent, always-on-top native overlay so the CEF page remains visible behind it.
- Persisted preferences in SQLite WAL: theme preference (`System`/`Light`/`Dark`), rail startup state, search provider, ad-block enabled state, and normal-pressure hibernation idle timeout.
- Theme override layered over the live OS theme: `System` tracks `ThemeChanged` events, while `Light`/`Dark` stay fixed until changed in Settings.
- Configurable omnibox search provider with DuckDuckGo, Google, and Bing choices. The command palette and omnibox both use the selected provider for non-URL text, and fresh tabs now open that provider's homepage.
- The command palette now offers explicit **Search in this tab** and **Search in a new tab** choices for queries (and **Open in this tab** / **Open in a new tab** for addresses), listed ahead of matching tabs.
- Loading tabs show an animated native spinner in the favicon slot, replacing the static favicon until navigation completes; the duplicate row loading dot was removed.
- Settings entry points in the bottom action block of the expanded/collapsed rail, the macOS native **File → Settings…** menu, command palette quick action, CEF web-view shortcut forwarding, and the main-window keyboard handler. The web view also recognizes `Cmd/Ctrl+.` as an alias and falls back to CEF's UTF-16 character fields when `windows_key_code` is not populated for `Cmd+,`.
- On macOS, a local NSEvent monitor now captures shell shortcuts before AppKit/CEF can consume them, so `Cmd+,`, `Cmd+.`, and the other browser shortcuts work even while a web page has keyboard focus. The CEF-forwarded Settings request is also consumed by the main event loop instead of being left set.

### Changed

- The shared overlay now dispatches Settings, tab menu, and command palette input with clear priority; opening one closes the others.
- Changing the ad-block preference flips a shared atomic read by CEF request handlers, so blocking starts or stops without recreating browsers.
- Changing the hibernation timeout updates the live watchdog; high RAM pressure still shortens the timeout and critical pressure still hibernates all background tabs immediately.
- The rail startup preference is applied only when it changes: editing an unrelated setting no longer overrides a rail the user collapsed manually.
- Rail tooltip cards are wider and taller with more padding and larger text, and the Settings card has a roomier layout.
- The Settings card is now centered in the main browser window instead of pinned near the top, and the shared overlay follows the main window when it is moved to another display.
- Bumped the project and macOS bundle version from `0.3.0` to `0.4.0`.

### Fixed

- New tabs now use the selected search provider's homepage; choosing Google or Bing no longer leaves DuckDuckGo as the new-tab landing page.
- The command palette now selects its seeded active URL on the frame after the input gains focus, so typed searches replace the old URL instead of appending to a DuckDuckGo address.
- The Settings overlay is repositioned after it becomes visible and on main-window moves, so it opens on the same display as the browser rather than the primary display.
- Shutdown now finalizes CEF teardown once instead of re-logging readiness and rescheduling the one-shot observer on every reentrant tick; the app still exits cleanly with the SQLite WAL flushed.

### Verification

- `cargo fmt --all -- --check`
- `cargo check --bins`
- `cargo test --bin kasumi-browser` — 91 tests, including preference defaults/normalization/JSON round-trip, SQLite preference save/load fallback, theme override resolution, search-provider URL mapping and homepages, explicit this-tab/new-tab palette actions, loading-spinner rotation geometry, Settings overlay exclusivity, web-view settings shortcut forwarding with UTF-16 fallback, macOS native shortcut classification, secondary-display overlay positioning, deferred palette text selection, tooltip geometry, and pressure-aware custom idle timeouts.
- `cargo build --release`
- Manual macOS verification confirmed by the user: Settings opens centered on the current display, Google is used for new tabs and command-box searches, explicit this-tab/new-tab palette actions work, loading tabs show the favicon spinner, page-focus shortcuts work, the bottom-rail and File-menu Settings entry points work, tooltips are readable, preferences persist, and the browser quits cleanly.

---

## v0.3.0 — 2026-11-23

### Added

- Native tab context menu on rail rows in both expanded and favicon-only modes. It offers New tab, Duplicate tab, Copy URL, Reload tab, Close tab, Close other tabs, Close tabs below this tab, Reopen closed tab, and DevTools.
- The context menu renders in the existing transparent, always-on-top overlay above the CEF page. It does not dim the page, supports `↑`/`↓`/`Enter`/`Esc`, and dismisses on a primary click outside the card.
- `Cmd/Ctrl+Z` now undoes the last tab close, matching `Cmd/Ctrl+Shift+T`. Repeated presses restore earlier closed tabs in reverse-close order.
- The native rail, command palette, context menus, and tooltips now follow the OS light/dark appearance. Theme changes apply live without a restart, and the startup frame uses the current system theme.

### Changed

- Closed tabs now retain their title and original rail index, so restored tabs return to their previous position instead of always opening at the end.
- Duplicate tab now inserts the copy immediately to the right of the original tab.
- The command-palette overlay renderer is shared with the tab menu; opening one now explicitly closes the other.
- The tab context-menu command is now labeled "Close tabs below this tab" instead of the ambiguous "Close tabs to right".
- `F12` opens Chromium DevTools in its own window.
- Bumped the project and macOS bundle version from `0.2.0` to `0.3.0`.

### Fixed

- Context-menu row highlighting now uses the exact clickable row rect. Nested egui child widgets were registering their own hover areas and stealing pointer hover from the row, which made highlights appear only near the top edge.
- New and restored tabs now load reliably. CEF browser creation is queued from `focus_tab` and drained from `about_to_wait` instead of running inside a winit window-event callback, where macOS CEF's external pump could intermittently drop the initial navigation.
- If a browser still has an empty or `about:blank` main frame after creation, the tab's target URL is reissued with escalating delays (750 ms, 1.5 s, 3 s). A committed navigation cancels the retries, so healthy pages are not loaded twice.
- Fallback favicon downloads no longer start in `OnAfterCreated`. They wait until a real URL commits, avoiding a Chromium loader race that could intermittently leave new tabs blank.
- Rail tooltips now clear when the pointer leaves the rail or enters the CEF child view, so they no longer remain visible after the cursor moves away.
- Tooltips are limited to the collapsed rail, where they label icon-only buttons. Expanded rail buttons now all render visible text labels, including the collapse control.
- Fixed repeated `Cmd/Ctrl+T` (and the other shell shortcuts) after a web view gains focus. CEF now forwards `Cmd/Ctrl+T`, `Cmd/Ctrl+W`, `Cmd/Ctrl+K`/`Cmd/Ctrl+L`, `Cmd/Ctrl+Shift+T`, `Cmd/Ctrl+Z`, and `F12` to the native tab manager instead of trapping them in the child view.
- Fixed a macOS shutdown abort (`tried to handle event while another event is currently being handled`): `cef::shutdown()` now runs from a one-shot CFRunLoop observer after the winit event handler returns, while winit's run-loop observers remain alive.
- The ad blocker no longer cancels main-frame navigations; only subresources are filtered, preventing filter rules from breaking a page load.
- Reverted the experimental DevTools docking work; CEF 156/macOS native-parent docking proved unstable, and DevTools now consistently opens in a separate window.

### Verification

- `cargo fmt --all -- --check`
- `cargo check --bins`
- `cargo test --bin kasumi-browser` — 74 tests, including context-menu geometry/actions/enabled states, closed-tab metadata and restore-index clamping, initial-navigation recovery, tooltip pointer-exit handling, collapsed-only tooltip behavior, web-view shortcut forwarding, main-frame adblock exemption, `Cmd/Ctrl+Z` shortcut modifier rules, light/dark palette contrast, and palette/menu mutual exclusion.
- `cargo build --release`
- Manual runtime verification confirmed on macOS: `F12` opens Chromium DevTools in a separate window; dark and light system appearances switch the native chrome live; normal tab switching, resize, and quit behaved as expected.

---

## v0.2.0 — 2026-11-23

### Added

- Collapsible vertical workspace rail: starts expanded at 180 px with tabs, Command, New tab, Hibernate, shield, and RAM controls; `«` collapses it to a 44 px favicon-only rail with clickable tab switching and an active-tab indicator.
- Floating `Cmd/Ctrl+K` command palette with tab search, address/search resolution, keyboard selection (`↑`/`↓`, `Enter`, `Esc`), and quick actions. `Cmd/Ctrl+L` now opens the same palette seeded with the active URL.
- CEF now forwards `Cmd/Ctrl+K` from the web view to the native chrome, so the palette opens even when page content has keyboard focus.
- Rail controls use the Material Symbols icon font (pinned to the egui 0.30-compatible release), replacing hand-drawn glyphs with crisp, consistent icons.
- Rail tooltips now appear vertically centered beside the hovered row in both expanded and collapsed modes, use high-contrast text on a dark frame, and render in a transparent click-through overlay above the CEF page instead of inside the rail.
- Each tab row now reveals a hover-only × close button: right side when expanded, top-right when collapsed. The loading/hibernated marker shifts left so the two never overlap.
- The command palette now renders in a transparent, always-on-top native overlay window: the page stays visible behind it, input is focused immediately, and any primary click outside the palette card closes it. A focus request raised during the opening frame is carried into the overlay's next frame instead of being discarded.
- The collapse control is pinned to the outer edge of the expanded rail.
- Cross-platform parent-view extraction for macOS `NSView`, Windows `HWND`, and X11/XCB windows; show/hide/resize use one platform-agnostic interface.

### Changed

- CEF content now starts at `x = rail_width`, `y = 0` and fills the full window height, replacing the previous fixed 76 px top chrome.
- The command palette uses a separate transparent winit window instead of covering the native CEF child view, so page content remains visible behind the dimmed overlay on macOS, Windows, and Linux.
- Command palette labels now render inside their highlight rectangles, and mouse hover no longer overrides the keyboard selection.
- Bumped the project and macOS bundle version from `0.1.9` to `0.2.0`.
- Removed the obsolete `BUGFIX_TASKS.md` handoff; its completed items remain documented in the v0.1.9 and v0.2.0 release notes.

### Fixed

- Eliminated the `egui_wgpu::renderer: Detected a linear (sRGBA aware) framebuffer` warning by preferring `Rgba8Unorm`/`Bgra8Unorm` surface formats for the chrome, palette overlay, and tooltip overlay. Surface creation errors are now logged instead of panicking.
- Tooltip overlays are now anchored to the main window's content origin rather than its frame origin, and the visible card fills its overlay window so it is vertically centered on the hovered tab row on macOS and HiDPI displays. The command palette uses the same content-origin mapping.

### Verification

- `cargo fmt --all -- --check`
- `cargo check --bins`
- `cargo test --bin kasumi-browser` — 56 tests, including default rail visibility, rail widths, over-page tooltip metrics/anchoring in both modes, overlay content-origin scaling, hover close-button geometry, palette focus-request carry-over, click-outside dismissal, command palette candidates/keyboard selection/row fill, CEF Cmd/Ctrl+K forwarding, rail-relative content rectangles, and non-sRGB surface-format fallback behavior.
- `cargo build --release`
- Manual runtime verification completed on macOS: expanded/collapsed rail, command palette overlay and click-outside dismissal, hover close buttons, vertically centered tooltips, and clean shutdown confirmed by the user.

---

## v0.1.9 — 2026-11-23

### Fixed

- Tooltips are now anchored inside the native chrome region so they are no longer hidden behind the CEF page view.
- Middle-clicking anywhere on a tab now closes it.
- Closing a tab now completes the CEF browser teardown, so media such as YouTube audio stops immediately instead of continuing in the background.
- Favicons now prefer conventional `favicon.ico` URLs, fall back to `<origin>/favicon.ico` when CEF reports no icon links, and reject later decorative icon candidates that do not match the site tab icon.

### Changed

- Bumped the project and macOS bundle version from `0.1.8` to `0.1.9`.

### Verification

- `cargo fmt --all -- --check`
- `cargo check --bins`
- `cargo test --bin kasumi-browser` — 36 tests, including omnibox edge cases, tooltip anchoring, CEF/switch invariants, adblock request mapping and blocking, favicon validation, hibernation thresholds, shortcut modifiers, and SQLite session/history/bookmark behavior.
- `cargo build --release`
- Manual macOS run confirmed that closing a YouTube tab stops audio immediately.

---

## v0.1.8 — 2026-11-23

### Fixed

- Tooltips now appear immediately by removing egui's default hover delay.
- `Cmd/Ctrl+L` now works even when the omnibox already has keyboard focus, and selects the full URL.
- Favicon selection now accepts only the first successful icon per navigation, preventing later `apple-touch-icon`/large PNG candidates from overwriting the site's real tab icon.

### Changed

- Bumped the project and macOS bundle version from `0.1.7` to `0.1.8`.

### Verification

- `cargo fmt --all -- --check`
- `cargo check --bins`
- `cargo test --bin kasumi-browser`
- Manual macOS run pending after this verification batch.

---

## v0.1.7 — 2026-11-23

### Fixed

- The omnibox now follows the active tab's committed URL after link clicks, Back/Forward, and tab switches. It stops overwriting text while focused, and Cmd/Ctrl+L focuses and selects the whole URL.
- Back and Forward controls are drawn as native arrow shapes instead of relying on font glyphs, with dimmed-but-visible disabled states.
- Tooltips now cover tabs, close buttons, new tab, Back, Forward, Reload/Stop, the shield badge, Hibernate All, RAM readout, and the omnibox.
- F12 now opens DevTools when the web view has focus via a CEF `KeyboardHandler`; the winit shortcut remains as a fallback, and repeated presses no longer spawn duplicate windows.
- Right-click → View Page Source now opens a visible `view-source:` tab and reuses an existing source tab if present.

### Added

- End-to-end favicon pipeline: CEF favicon URL callbacks now trigger main-thread image downloads, decode to RGBA, and render in the tab strip with a neutral fallback.
- Modernized the tab strip with rounded surfaces, active accent line, hover states, and favicon slots while keeping the 38 px tab-strip / 76 px chrome geometry.
- Added an omnibox unit test for `view-source:` URLs.

### Changed

- Bumped the project and macOS bundle version from `0.1.6` to `0.1.7`.

### Verification

- `cargo fmt --all -- --check`
- `cargo check --bins`
- `cargo test --bin kasumi-browser`

---

## v0.1.6 — 2026-11-23

### Added

- Added `.github/workflows/pr.yml` for pull requests targeting `main`. It checks formatting, runs `cargo check --bins`, and runs the unit tests with `cargo test --bin kasumi-browser` on the supported `macos-15-intel` runner.
- Added Cargo and CEF caches to the PR workflow to keep CI runs fast.

### Changed

- Change the versioning policy so a version bump is released when a PR is merged into `main`; PRs include the bump so CI validates the exact release state.
- Bumped the project and macOS bundle version from `0.1.5` to `0.1.6`.

### Notes

- All future changes should land through pull requests and pass the PR workflow before merge.

---

## v0.1.5 — 2026-11-23

### Added

- Added the missing Back/Forward icon rendering bug to `BUGFIX_TASKS.md`, including likely font-glyph/disabled-state causes and a native `egui::Painter` / `ColorImage` fix path.
- Updated the handoff implementation order and manual verification checklist to cover visible navigation icons.

### Changed

- Bumped the project and macOS bundle version from `0.1.4` to `0.1.5`.

### Notes

- This is a documentation-only batch. The runtime fixes are still deferred to the next versioned batch.

---

## v0.1.4 — 2026-11-23

### Added

- Added `BUGFIX_TASKS.md` as the handoff for reported chrome/navigation issues: unclear toolbar buttons, tab styling, tooltips, stale omnibox URL, F12 DevTools, view-source, and missing favicons.
- Documented current findings, likely root causes, exact files to inspect, implementation leads, and acceptance criteria for each bug.
- Linked the bugfix handoff from `README.md` and the future-development list.

### Changed

- Bumped the project and macOS bundle version from `0.1.3` to `0.1.4`.

### Notes

- This is a documentation-only batch. The runtime fixes are intentionally left for the next versioned batch.

---

## v0.1.3 — 2026-11-23

### Added

- Added `RELEASE_NOTES.md` as the canonical record of shipped changes.
- Linked the release notes from `README.md`.

### Changed

- Bumped the project and macOS bundle version from `0.1.2` to `0.1.3`.

---

## v0.1.2 — 2026-11-23

Initial public source release: [github.com/c4bo3l/kasumi-browser](https://github.com/c4bo3l/kasumi-browser).

### Added

- Renamed the product from LiteBrowser to **Kasumi Browser** across source, package, binary, CEF helper, bundle ID, database path, and documentation.
- Implemented the Rust/CEF core shell with the `mimalloc` global allocator and the CEF subprocess fork trap.
- Added unbundled macOS CEF support by setting `browser_subprocess_path` when not running from a `.app` bundle.
- Built native browser chrome with `winit`, `wgpu`, and `egui`: horizontal tab strip, navigation buttons, omnibox, ad-block shield badge, RAM readout, and hibernate-all button.
- Embedded CEF as a native OS child view (`NSView` on macOS, `HWND` on Windows, `X11` on Linux), never using OSR.
- Implemented tab creation, switching, closing, reopening, hibernation, and waking with metadata preserved in Rust.
- Added the `sysinfo` RAM watchdog with normal, pressure, and critical hibernation thresholds.
- Integrated `adblock-rust` request interception with built-in starter rules and optional EasyList/EasyPrivacy filter files.
- Added SQLite WAL persistence for history, bookmarks, and session tabs, restoring only the active tab live at startup for low-RAM startup.
- Wired keyboard shortcuts: `Ctrl/Cmd+T`, `Ctrl/Cmd+W`, `Ctrl/Cmd+L`, `Ctrl/Cmd+Shift+T`, `Alt+H`, and `F12`.
- Added macOS `.app` bundling support and release packaging instructions.
- Documented macOS Developer ID signing/notarization, Windows Authenticode signing, and Linux checksum/GPG signing.
- Added `.gitignore` to exclude build artifacts, local CEF files, machine-specific Cargo config, logs, and OS/editor files.
- Added `.cargo/config.toml.example` as a safe local CEF/Xcode configuration template.
- Added mandatory version-bump rules to `AGENTS.md`.
- Added `Future Development` and `#will be added later` sections to `README.md`.
- Published the verified source to the public GitHub repository.

### Fixed

- Fixed the macOS CEF/winit reentrancy crash by pumping CEF from a main-thread `CFRunLoop` timer instead of `window_event` handlers and ignoring reentrant `about_to_wait` ticks.
- Fixed macOS shutdown ordering so browsers and the SQLite WAL are flushed in `about_to_wait`, the pump timer is disabled, and `cef::shutdown()` runs while winit run-loop observers still exist.
- Changed `LifeSpanHandler::do_close` to return `1` so CEF actually destroys browsers and emits `on_before_close`.
- Fixed Retina layout by making `ContentRect` logical/DIP-based, respecting the flipped winit `NSView` on macOS, and converting to physical pixels for Windows/X11 APIs.
- Fixed false-positive `.app` bundle detection and the missing unbundled CEF subprocess path.
- Fixed the `CFRunLoopTimerCreate` FFI signature by including the required `CFIndex order` argument.
- Removed temporary high-volume shutdown/layout tracing from normal log output.

### Verification

- `cargo fmt --check` passed.
- `cargo check --bins` passed.
- `cargo test --bin kasumi-browser` passed.
- Repeated interactive macOS runs confirmed startup, page load, correct CEF viewport geometry, and clean shutdown with exit code `0`.

---

## Future development

Roadmap priorities, status, and tracking now live in [ROADMAP.md](ROADMAP.md). Items previously listed here are shipped (browser import) or folded into the roadmap and GitHub tracker: cross-platform validation, automated cross-platform integration tests, release CI and signed artifact publishing, signed auto-update, picture-in-picture, local AI, extension support, and internationalization/localization.
