# Chrome settings and diagnostics runtime check

Applies to **Kasumi Browser v0.29.0** (story #53, epic #35, E07-REQ-01 through
E07-REQ-08, OKR-7, INV-8).

Checklist: `docs/verification/chrome-settings-runtime-check.md`.

This checklist records the verification boundary for Chromium `chrome://`
settings and diagnostics pages inside Kasumi. Automated helper, CEF
request/load handler-seam, TabManager, event, and native-chrome tests are
**source-level evidence only**; every live CEF / manual row below remains
**Unrun / owner-required** because no human-executed app navigation smoke was
performed in the unattended build environment. Do not record a row as PASS
without a person running it on the named platform and recording the observed
result.

## Behavior summary

- `src/browser/chrome_pages.rs` is the single CEF 158 allowlist and classifier
  for supported diagnostic pages: `chrome://version`, `chrome://gpu`,
  `chrome://net-internals`, `chrome://net-export`, `chrome://webrtc-internals`,
  `chrome://media-internals`, `chrome://histograms`, `chrome://tracing`,
  `chrome://accessibility`, `chrome://serviceworker-internals`,
  `chrome://indexeddb-internals`, `chrome://blob-internals`,
  `chrome://system`, `chrome://license`, and `chrome://webui-hosts`. Each page
  carries a native label and description.
- The module is pure and has no filesystem or Chrome-profile access. Kasumi
  never reads, discovers, or imports an installed Chrome/Chromium/Edge profile
  for these pages.
- Supported `chrome://` URLs resolve unchanged from the omnibox and open inside
  Kasumi in normal and private spaces (E07-REQ-01, E07-REQ-05). Every supported
  page appears in the command palette with its native label and description,
  filters by label/URL/description, and opens in the active tab or a new tab
  when none is active (E07-REQ-02, E07-REQ-03).
- CEF does not implement Chromium WebUI `chrome://settings` or
  `chrome://extensions`. Unsupported or malformed `chrome://` navigations
  (including in-page chrome links) are intercepted before any CEF spawn/load
  and show the shared native explanation interstitial naming the requested URL;
  `chrome://settings` points to Kasumi's native Settings instead of fabricated
  WebUI (E07-REQ-04). No history is recorded and dismissal returns to the
  previous page or home.
- Supported `chrome://` main-frame `on_load_error` failures emit
  `BrowserEvent::ChromePageLoadFailed` and show the native explanation with the
  requested URL and error detail, clearing pending navigation retries
  (E07-REQ-07). Stale browser generations are ignored.
- `chrome://` pages never enter history/title history updates, session restore
  accepts only supported `chrome://` URLs, and private tabs keep history and
  session state memory-only so restart restores nothing private (E07-REQ-05,
  INV-8).
- `docs/connection-safety-threat-model.md` records the trust boundary and
  evidence rules; this checklist remains the source for runtime status.

## Automated evidence inventory (source-level only)

These automated tests run on every host and are not runtime verification:

- `cargo test --lib --offline settings_access` — the consolidated
  settings-access suite (`settings_access_*`) covering:
  - `browser::chrome_pages` — allowlist contents, native labels/descriptions,
    supported/unsupported classification (including `chrome://settings`,
    `chrome://extensions`, unknown hosts, and malformed `chrome://`), explanation
    reason helpers naming the requested URL/error detail, and a source-level
    check that `chrome_pages.rs` has no filesystem/profile access (E07-REQ-06).
  - `browser::client` — main-frame supported-`chrome://` only
    `ChromePageLoadFailed` event emission with URL/error detail (E07-REQ-07).
  - `browser::adblocker` — request-handler seam canceling non-Banking
    main-frame unsupported `chrome://` with `ChromePageUnsupported` including
    generation, allowing supported `chrome://`, and keeping Banking policy
    first.
  - `browser::hibernation` — unsupported UI navigation/focus/spawn interception
    without CEF spawn, native explanation state, generation checks, supported
    load-failure explanation and retry clearing, history/title suppression,
    supported-only restore, private memory-only behavior, previous-page/home
    dismissal, and normal supported CEF spawn path (E07-REQ-01/04/05/07).
  - `ui::chrome` — palette listing of every supported page, label/URL/
    description filtering with unchanged normal palette on no match, palette
    selection active-tab vs new-tab actions, omnibox resolution preserving
    `chrome://` URLs, and interstitial copy per `InterstitialKind` preserving
    the malicious-site copy (E07-REQ-01/02/03/04/07).
- `cargo test --all-targets --offline` — full Rust suite including
  `chrome_settings_docs_and_roadmap_couple_to_release` and the existing
  connection-safety/URL-reputation coupling tests (see `RELEASE_NOTES.md` for
  recorded counts at v0.29.0).
- These are automated source-level tests only. They do not prove live CEF
  request handling, native overlay rendering, private restart behavior, or the
  absence of installed Chrome profile access at runtime; the manual rows below
  must be executed and recorded by the owner.

## Manual live-CEF / hands-on checklist

Every row below is **Unrun / owner-required**. Record the date, platform, app
version, requested URL/page, observed result, and any profile-access evidence
after a person actually executes the row. Do not infer runtime results from the
automated tests.

| Row | Requirement | Step | Expected observation | Result |
| --- | --- | --- | --- | --- |
| 1 | E07-REQ-01 / omnibox supported (normal) | In a normal-workspace tab, type `chrome://gpu/` in the omnibox and submit; also try `chrome://version/`. | Input resolves unchanged (not a search) and the page opens inside Kasumi without leaving the app or reading Chrome profiles. | Unrun / owner-required |
| 2 | E07-REQ-03 / palette listing and filtering | Open the command palette with an empty query, then filter with `gpu`, `net-internals`, `codecs`, and `chrome://gpu/`. | Every supported page appears with its native label/description; matching rows filter by label/URL/description; a non-matching query keeps the normal palette. | Unrun / owner-required |
| 3 | E07-REQ-02 / palette selection | From the palette, select `chrome://gpu/` with an active tab and with no active tab (or a fresh empty workspace). | Selection navigates the active tab in the first case and opens a new tab with the page in the second; the chosen row closes the palette. | Unrun / owner-required |
| 4 | E07-REQ-04 / unsupported `chrome://settings` | Navigate a normal tab to `chrome://settings` from the omnibox and from a palette navigation row; also click an in-page link to a `chrome://` page. | The native explanation interstitial names the requested URL and points to Kasumi's native Settings; no blank view, no unnecessary CEF spawn, no history entry; Back/Escape/click returns to the previous page or home. | Unrun / owner-required |
| 5 | E07-REQ-04 / unsupported `chrome://extensions` and unknown hosts | Navigate to `chrome://extensions`, `chrome://unknown-host/`, and a malformed `chrome://` input. | Each shows the native explanation naming the requested URL instead of a blank view; no extensions UI is fabricated and no Chrome profile is read. | Unrun / owner-required |
| 6 | E07-REQ-07 / forced supported load failure | Force a main-frame load failure for a supported `chrome://` page (for example via a deterministic test build/fixture or runtime fault injection) and inspect the tab. | Native load-failure explanation shows the requested URL and error detail; pending retry watchdogs are cleared; stale browser-generation failures are ignored; dismissal returns to the previous page or home. | Unrun / owner-required |
| 7 | E07-REQ-05 / private-space behavior and restart | Open `chrome://gpu/` in an Incognito/private tab, then try `chrome://settings` there; inspect SQLite and restart Kasumi. | Supported page opens inside Kasumi; unsupported page shows the explanation; no SQLite history/session rows are written; after restart nothing private is restored. | Unrun / owner-required |
| 8 | E07-REQ-06 / no Chrome profile access | With a seeded installed Chrome profile present on disk, repeat rows 1–7 while observing process file access/logs and checking that no import/discovery prompt or profile read occurs. | `chrome_pages.rs`/UI/TabManager never read or import the Chrome profile; no profile discovery is triggered; no Chrome data is copied into Kasumi. | Unrun / owner-required |
| 9 | E07-REQ-08 / native chrome behavior | Open/close the explanation with Escape, the card button, and outside click; resize the window; switch workspaces/tabs while it is shown. | Interstitial is modal and opaque above the CEF view, dismisses through the native action, returns to the previous page or home, and does not corrupt other tabs/workspaces. | Unrun / owner-required |

## Evidence record

- **Current result:** all manual rows 1–9 are **Unrun / owner-required**.
- No PASS claim is recorded for live CEF supported `chrome://` navigation,
  palette selection, unsupported-page interception, forced load-failure
  display, private restart, or installed Chrome profile non-access in v0.29.0;
  only the automated source-level tests listed above ran in the unattended
  environment.
- Runtime smoke must be re-recorded after any change to CEF request/load
  handling, the `chrome_pages.rs` allowlist/classifier, TabManager
  interstitial/history/restore logic, palette listing/actions, or the native
  interstitial UI.
- Epic [#35](https://github.com/c4bo3l/kasumi-browser/issues/35) completion gate
  is recorded (source-only whole-codebase 3-lens `bmad-review` plus
  source-only `security-audit`, with remediation and explicit deferred
  decisions); it does not substitute for the owner live checks above, which
  remain unrun/owner-required.
