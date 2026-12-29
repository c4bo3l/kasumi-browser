# URL reputation runtime check

Applies to **Kasumi Browser v0.28.0** (story #65, epic #34, E06-REQ-01 through
E06-REQ-09, INV-2, INV-5, INV-11).

Checklist: `docs/verification/url-reputation-runtime-check.md`.

This checklist records the verification boundary for main-frame URL reputation
and malicious-navigation blocking. Automated helper, worker, TabManager,
storage, event, and native-chrome tests are **source-level evidence only**;
every live CEF / manual row below remains **Unrun / owner-required** because no
human-executed app navigation smoke was performed in the unattended build
environment. Do not record a row as PASS without a person running it on the
named platform and recording the observed result.

## Behavior summary

- Main-frame HTTP(S) navigations are deferred in CEF
  `ResourceRequestHandler::on_before_resource_load` by returning
  `ReturnValue::CONTINUE_ASYNC` and sending `BrowserEvent::ReputationCheckRequested`
  to the UI thread. Lookup/feed/network work runs only on the dedicated
  `kasumi-reputation` worker thread (E06-REQ-04, INV-2).
- Cached threat-feed entries are stored in SQLite `threat_feed_entries` as
  `host:<lowercase host>` or `urlhash:<sha256 hex>` keys with a source label,
  replaced atomically on updates, and reloaded at startup (E06-REQ-03).
- A local host-suffix or canonical URL-hash match cancels the deferred load and
  shows the native interstitial naming the blocked target, verdict source, and
  reason. History is not recorded; the tab keeps the blocked target URL and never
  visibly remains on `about:blank` (E06-REQ-01, E06-REQ-02, INV-5).
- Optional hashed-prefix lookup runs only when the user configures a Web Risk /
  Safe Browsing API key or a proxy endpoint. It sends only the first four
  SHA-256 bytes as base64url (no padding) plus fixed threat types; the user key
  is attached at request time through curl config on stdin, never argv or logs,
  and no shared key is embedded in shipped source/build/config (E06-REQ-05,
  E06-REQ-06, INV-11).
- Remote failures/timeouts keep the local verdict in force (local matches stay
  blocked; unmatched URLs stay allowed) and log only a host-only target plus a
  key-redacted short error (E06-REQ-07).
- Local feed updates/reloads scan `<data_dir>/threat-feeds/*.txt` on the worker
  with bounded per-file size; missing/empty/unreadable directories keep the
  prior snapshot and report a non-fatal toast. The next navigation sees the
  updated snapshot (E06-REQ-03, E06-REQ-09).
- Settings → General → Privacy exposes the optional key (password-masked),
  optional proxy endpoint, and a **Reload local threat feeds** button. The
  interstitial is a native modal overlay in the shared transparent overlay
  window (no WebUI/interstitial HTML page) with a **Back to safety** action
  that clears the per-tab block and returns to the previous page or home.

## Automated evidence inventory (source-level only)

These automated tests run on every host and are not runtime verification:

- `cargo test --lib --offline browser::reputation` — feed parsing (`host:`,
  hosts-file, `||host^`, full URLs, host-only URLs, `sha256:`/URL hashes),
  immutable snapshot host-suffix and URL-hash lookup, fixture malicious-domain
  interstitial verdict, feed update applying to the next navigation, named
  `kasumi-reputation` thread/off-thread wake test, hashed-prefix-only remote
  request, empty-key proxy lookup, remote failure/timeout keeping the local
  verdict, key-redacted host-only failure logs, curl config-on-stdin/argv
  non-leakage/max-time, response parsing, no embedded shared key, missing/empty
  directory keeping the prior snapshot with an error event, local reload
  persistence/oversized-file rejection, and unavailable-worker fail-closed.
- `cargo test --lib --offline browser::adblocker` — existing adblock tests plus
  main-frame HTTP(S)-only reputation deferral helper coverage and handler-seam
  tests for `CONTINUE_ASYNC` event fields/generation and channel-closed
  fail-closed `CANCEL`.
- `cargo test --lib --offline browser::hibernation` — TabManager integration
  tests for cached-feed block + native interstitial + blocked URL kept/never
  `about:blank` + no history write, allowed navigation normal history, close/
  hibernate/rehome/shutdown pending callback cancellation with late verdicts
  ignored, stale generation cancellation, timeout sweep fail-closed
  interstitial, unavailable worker fail-closed interstitial, feed update and
  Settings reload action applying to the next navigation, off-thread wake
  thread naming/UI pump responsiveness, and dismissing the interstitial returning
  home.
- `cargo test --lib --offline events::tests` — owned `ReputationVerdict`,
  `ReputationCheckRequested`, `ReputationVerdictReady`, `ThreatFeedReloaded`
  Debug/ordering/non-droppable coverage, callback test counter seam, and
  `ReloadThreatFeeds`/`DismissInterstitial` UI actions.
- `cargo test --lib --offline storage::db::tests` — `threat_feed_entries` schema
  table, atomic replace/rollback, and startup load round trip.
- `cargo test --lib --offline config::tests` — optional Web Risk key/proxy
  defaults, trim/bounds/NUL-free/absolute-http(s) normalization, secret
  redaction in Debug, legacy JSON defaults, and empty-key proxy configuration.
- `cargo test --lib --offline ui::chrome::tests` — native interstitial modal
  inclusion, field sanitization, opaque card/escape dismissal action, Settings
  privacy URL-reputation fields with password-masked key, and Reload local
  threat feeds action mapping/render coverage.
- `cargo test --all-targets --offline` — full Rust suite status (see
  `RELEASE_NOTES.md` for the recorded counts at v0.28.0).

## Manual live-CEF / hands-on checklist

Every row below is **Unrun / owner-required**. Record the date, platform, app
version, blocked target, verdict source/reason, interstitial action result,
feed file state, and observed thread/network behavior after a person actually
executes the row. Do not infer runtime results from the automated tests.

| Row | Requirement | Step | Expected observation | Result |
| --- | --- | --- | --- | --- |
| 1 | E06-REQ-01 | Create `<data_dir>/threat-feeds/fixture.txt` containing `malware.fixture.test` and navigate a main-frame tab to `https://malware.fixture.test/path`. | Navigation is blocked and the native interstitial names the blocked URL, cached threat source, and reason; no malicious content renders. | Unrun / owner-required |
| 2 | E06-REQ-02 / INV-5 | On a brand-new tab and a restored/live tab, navigate to the malicious fixture domain. | Native interstitial is visible instead of a visible `about:blank`; the tab's stored/omnibox URL remains the blocked target and is not restored/session-persisted as `about:blank`; no history row is added. | Unrun / owner-required |
| 3 | E06-REQ-03 / E06-REQ-09 | Use Settings → Reload local threat feeds after editing `<data_dir>/threat-feeds/*.txt`, then restart Kasumi and navigate to the new malicious host. | Success toast reports the loaded entry count; SQLite `threat_feed_entries` contains the entries; after restart the cached snapshot count matches and the next navigation blocks/interstitials. | Unrun / owner-required |
| 4 | E06-REQ-04 / INV-2 | During live navigation and a slow remote lookup, inspect threads/logs and interact with native chrome. | `ResourceRequestHandler::on_before_resource_load` returns `CONTINUE_ASYNC`; lookup/feed/SQLite/network work runs on the named `kasumi-reputation` thread; UI pump/frame ticks stay responsive and no CEF handler performs blocking work. | Unrun / owner-required |
| 5 | E06-REQ-05 / E06-REQ-06 / INV-11 | Configure a user-supplied Web Risk/Safe Browsing API key or proxy endpoint in Settings → General → Privacy, then navigate a test URL. | Lookup uses the configured endpoint; only `hashPrefix` (first 4 SHA-256 bytes base64url) and threat types are sent; the key is password-masked in Settings, absent from argv/logs, and no shipped shared key exists. An empty key with a proxy endpoint still performs hashed lookup. | Unrun / owner-required |
| 6 | E06-REQ-07 | Combine a local malicious fixture with a failing/timed-out remote endpoint, and an unmatched URL with a failing remote endpoint. | Local malicious target remains blocked with the interstitial; unmatched URL remains allowed (not interstitial/about:blank); failure/timeout is logged with host-only target, short error, and no API key. | Unrun / owner-required |
| 7 | E06-REQ-08 / Settings UI | After a fixture block, click **Back to safety** (and try Escape); also verify the Settings URL-reputation fields and reload button. | Interstitial clears and returns to the previous page or home; tab is usable; Settings key field is masked, proxy field accepts only absolute http(s), and the reload button refreshes local feeds. | Unrun / owner-required |
| 8 | Lifecycle edge | With a navigation pending on a slow check, close the tab, hibernate it, rehome it across buckets, or quit. | Pending CEF callback cancels exactly once; late verdicts are ignored; no interstitial appears for a closed/hibernated/rehomed tab; shutdown remains clean. | Unrun / owner-required |

## Evidence record

- **Current result:** all manual rows 1–8 are **Unrun / owner-required**.
- No PASS claim is recorded for live CEF main-frame interception, native
  interstitial presentation, real network hashed-prefix lookup, thread
  inspection, or Settings interaction in v0.28.0; only the automated
  source-level tests listed above ran in the unattended environment.
- Runtime smoke must be re-recorded after any change to CEF request handling,
  threat-feed storage/parsing, remote lookup transport, worker lifecycle,
  interstitial UI, or Settings privacy controls.
