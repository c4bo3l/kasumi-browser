# Kasumi Browser Roadmap

This is the live status board for planned and in-flight work. Detailed shipped history lives in [RELEASE_NOTES.md](RELEASE_NOTES.md); active work items are tracked on the [GitHub issues board](https://github.com/c4bo3l/kasumi-browser/issues) under the milestone [Harden Kasumi for banking-grade use and add Chromium settings and external-app handoff](https://github.com/c4bo3l/kasumi-browser/milestone/1).

Last updated: **2026-12-26** · Current release line: **0.26.1**

**In progress:** None. **Latest:** Story [#84 Banking connection gate blocks bypasses and preserves requests](https://github.com/c4bo3l/kasumi-browser/issues/84) ships in v0.26.1: the Banking main-frame gate fails closed for non-GET plain HTTP, missing request/URL, unapproved/malformed schemes, and `view-source:` over HTTP; plain-HTTP GET upgrades cap at three per tab with a Banking error toast reset only on a committed HTTPS `AddressChange`; missing browser/frame upgrades recover with cleanup and an HTTPS spawn; and Banking spawn URLs normalize to HTTPS before context/pending-check/CEF creation with invalid spawns failing closed without requeue loops, while normal tabs stay unchanged. Automated unit suites pass; live CEF Banking checks (plain HTTP upgrade, HTTP POST, `view-source:http://`, upgrade cap, spawn normalization, invalid certificate, and unchanged normal tab) remain explicitly unrun/owner-required in the [connection-safety checklist](docs/verification/connection-safety-runtime-check.md). v0.26.0 shipped story [#81 per-tab ad-block toggle](https://github.com/c4bo3l/kasumi-browser/issues/81) (PR [#83](https://github.com/c4bo3l/kasumi-browser/pull/83)). Epic [#30 Isolated workspaces and banking profile](https://github.com/c4bo3l/kasumi-browser/issues/30) is **done** at v0.24.4: stories [#66](https://github.com/c4bo3l/kasumi-browser/issues/66) and [#67](https://github.com/c4bo3l/kasumi-browser/issues/67) are built, automated suites pass, and the macOS real-CEF probe passes Shared + two Isolated profiles across 6 launches for cookie/localStorage and HTTP disk-cache persistence/isolation. Residual owner-required runtime checks (interactive Banking checklist 1–8, private-space restart row 10, Windows runtime profile checks, live CEF callback wiring) remain explicitly recorded as unrun in the [verification checklist](docs/verification/workspace-banking-runtime-check.md) and epic record. Epic [#31 Connection safety and PQC verification](https://github.com/c4bo3l/kasumi-browser/issues/31) shipped story [#56](https://github.com/c4bo3l/kasumi-browser/issues/56) in v0.25.0 (PR [#82](https://github.com/c4bo3l/kasumi-browser/pull/82)); residual owner-required runtime checks remain explicitly unrun in the [connection-safety checklist](docs/verification/connection-safety-runtime-check.md). **Next up:** Epic [#32 Cross-platform verification](https://github.com/c4bo3l/kasumi-browser/issues/32), then the remaining P0 trust foundation.

## Status legend

- **Done** — implemented, verified, and shipped or explicitly accepted.
- **In progress** — implemented or underway on a branch; awaiting manual verification, review, or merge.
- **Pending** — committed next work, not started yet.
- **Planned** — accepted follow-up, not yet scheduled.
- **Parked** — larger bet or deferred idea.

## Done

| Item | Shipped | Summary | Evidence |
| --- | --- | --- | --- |
| CEF sandbox on macOS | v0.19.0 | Sandbox enabled (`Settings.no_sandbox = 0`), no sandbox-disabling switches, helper `libcef_sandbox.dylib` init before framework load, per-role entitlements, inside-out signing, and strict codesign verification. | Story [#25](https://github.com/c4bo3l/kasumi-browser/issues/25) done · PR #28 |
| CEF sandbox on Windows | v0.20.0 | Client builds as `kasumi-browser.dll` exporting `RunWinMain`; CEF `bootstrap.exe` staged as `kasumi-browser.exe`; bootstrap `sandbox_info` forwarded to both CEF entry points; `browser_subprocess_path` unset; Windows overlays and fail-closed startup fixed. | Story [#26](https://github.com/c4bo3l/kasumi-browser/issues/26) done · PR #29 |
| Security audit hardening | v0.18.2 | Security hardening pass across FFI/event paths, persistence, downloads, import/export, adblock paths, and installer safeguards. | PR #23 |
| Native chrome and Settings redesign | v0.21.0 | Edge-style top HUD, workspace pickers and workspace-coloured theme, docked DevTools bottom HUD, and autosaving Settings modal. | PR #47 (merged) |
| PR CI compile deduplication | v0.21.1 | Single `cargo test --all-targets` build per platform, Windows installer folded into the Windows matrix leg, shared per-OS CEF cache key. | PR #50 (merged) |
| Linux support unavailable and sandbox groundwork | v0.22.0 | Linux support is not available yet: launches fail closed with a logged and persisted support-unavailable error before CEF/UI. Deferred Linux sandbox preflight, `chrome-sandbox` (`root:root`, mode `4755`) staging, X11/XWayland groundwork, docs, and CI checks remain in the tree for a future release. | Story [#27](https://github.com/c4bo3l/kasumi-browser/issues/27) deferred · PR #71 |
| Daily-driver foundation | through v0.18.x | Native chrome and workspaces, vertical tab rail, pinned tabs, incognito, tab hibernation, native downloads/history/bookmarks/settings/find/printing/notifications, WebRTC permissions and display capture, browser data import and portable export, adblock. | [RELEASE_NOTES.md](RELEASE_NOTES.md) |
| Per-workspace profile isolation and banking workspace | v0.24.4 | Shared-default workspace storage with opt-in Isolated direct-child profiles (`cache/shared`, `cache/workspace-<id>`), ephemeral memory-only private spaces, and a reserved Banking workspace (`cache/bank`) that blocks credential saving and clears its dedicated profile on last-tab close or exit. Both stories built; automated suites pass; macOS real-CEF probe passes Shared + two Isolated profiles across 6 launches for cookie/localStorage and HTTP disk-cache persistence/isolation; v0.24.4 source-only whole-codebase review/security-audit gate recorded. Residual owner-required runtime items (interactive Banking checklist 1–8, private-space restart row 10, Windows runtime profile checks, live CEF callback wiring, audit runtime observations) remain explicitly unrun in the [verification checklist](docs/verification/workspace-banking-runtime-check.md) and epic record. | Epic [#30](https://github.com/c4bo3l/kasumi-browser/issues/30) done · Stories [#66](https://github.com/c4bo3l/kasumi-browser/issues/66), [#67](https://github.com/c4bo3l/kasumi-browser/issues/67) done |
| Connection safety and PQC verification | v0.25.0 | Native URL-bar HTTPS/TLS status with lock/lock-open icon and TLS-version tooltip; Banking upgrades/blocks plain-HTTP main-frame navigations and cancels certificate errors with a native toast; Chromium's hybrid post-quantum key exchange (X25519MLKEM768) stays enabled with launch-switch guards; OpenSSL endpoint probe and macOS evidence recorded. Residual owner-required runtime checks (live Banking HTTP upgrade/certificate-error UI, live URL-bar inspection, Windows/Linux probes) remain explicitly unrun in the [connection-safety checklist](docs/verification/connection-safety-runtime-check.md). | Story [#56](https://github.com/c4bo3l/kasumi-browser/issues/56) done · PR [#82](https://github.com/c4bo3l/kasumi-browser/pull/82) |
| Per-tab ad-block toggle | v0.26.0 | Clicking the top HUD shield toggles ad blocking for only the active tab with a distinct disabled icon/tooltip, keeps the per-tab choice across reload/navigation/hibernation wake, and respects the global ad-block switch; the choice stays tab-scoped and runtime-only. Automated unit suites pass; live click/hibernation UI check remains unrun/owner-required. | Story [#81](https://github.com/c4bo3l/kasumi-browser/issues/81) done · PR [#83](https://github.com/c4bo3l/kasumi-browser/pull/83) |
| Banking connection gate blocks bypasses and preserves requests | v0.26.1 | Banking main-frame gate fails closed for non-GET plain HTTP, missing request/URL, unapproved/malformed schemes, and `view-source:` over HTTP with a Banking toast; plain-HTTP GET upgrades cap at three per tab with a Banking error toast reset only on a committed HTTPS `AddressChange`; missing browser/frame upgrades recover with cleanup and an HTTPS spawn; Banking spawn URLs normalize to HTTPS before context/pending-check/CEF creation and invalid spawns fail closed without requeue loops; non-Banking events/tabs stay unchanged. Automated unit suites pass; live CEF Banking checks (plain HTTP upgrade, HTTP POST, `view-source:http://`, upgrade cap, spawn normalization, invalid certificate, normal tab) remain unrun/owner-required in the [connection-safety checklist](docs/verification/connection-safety-runtime-check.md). | Story [#84](https://github.com/c4bo3l/kasumi-browser/issues/84) done · PR pending |

## In progress

No active epics. **Next up:** Epic [#32 Cross-platform verification](https://github.com/c4bo3l/kasumi-browser/issues/32).

## Pending

### P0 — Trust foundation

| Status | Priority | Item | What done looks like | Tracking |
| --- | --- | --- | --- | --- |
| Pending | P0 | Finish the CEF sandbox rollout (Windows HITL) | Windows HITL page/WebGL/video and helper process inspection; Linux support is deferred behind the v0.22.0 fail-closed launch gate (not available yet) until manually tested. | Epic [#24](https://github.com/c4bo3l/kasumi-browser/issues/24) · Windows HITL smoke pending · Linux story [#27](https://github.com/c4bo3l/kasumi-browser/issues/27) deferred |
| Pending | P0 | Cross-platform verification | Hands-on verify Windows chrome, overlays, downloads, permissions, find, printing, and browser import; Linux verification waits until Linux support is available again. | Epic [#32](https://github.com/c4bo3l/kasumi-browser/issues/32) · Story [#57](https://github.com/c4bo3l/kasumi-browser/issues/57) |

### P1 — Protection and requested integrations

| Status | Priority | Item | What done looks like | Tracking |
| --- | --- | --- | --- | --- |
| Pending | P1 | Download quarantine and scanning | Completed downloads wait in quarantine for an async verdict, with scanning and blocked states in the downloads UI; uses macOS `com.apple.quarantine`, Windows Mark-of-the-Web or Defender, and optional local `clamd` on Linux. | Epic [#33](https://github.com/c4bo3l/kasumi-browser/issues/33) · Story [#58](https://github.com/c4bo3l/kasumi-browser/issues/58) |
| Pending | P1 | URL reputation and malicious-domain blocking | Gate main-frame navigations with locally cached threat feeds; optional Safe Browsing or Web Risk hashed-prefix lookup via user-supplied key or proxy; show an interstitial on a match. | Epic [#34](https://github.com/c4bo3l/kasumi-browser/issues/34) · Story [#65](https://github.com/c4bo3l/kasumi-browser/issues/65) |
| Pending | P1 | Chrome settings access | Open Chromium `chrome://` settings and diagnostics pages inside Kasumi from the omnibox and command palette; unsupported internal pages show a native explanation. | Epic [#35](https://github.com/c4bo3l/kasumi-browser/issues/35) · Story [#53](https://github.com/c4bo3l/kasumi-browser/issues/53) |
| Pending | P1 | External app handoff | Native confirmation naming the target before launching the OS handler for protocols such as `whatsapp:` and `msteams:`; never remember an allow; block unsafe schemes. | Epic [#36](https://github.com/c4bo3l/kasumi-browser/issues/36) · Story [#60](https://github.com/c4bo3l/kasumi-browser/issues/60) |
| Pending | P1 | Clear-data controls and malware-filtering DNS | Per-workspace clear-data and clear-on-exit controls; optional filtered DNS-over-HTTPS setting where Chromium supports it. | Epic [#37](https://github.com/c4bo3l/kasumi-browser/issues/37) · Stories [#54](https://github.com/c4bo3l/kasumi-browser/issues/54), [#55](https://github.com/c4bo3l/kasumi-browser/issues/55) (after #30) |
| Pending | P1 | Release CI and signed artifact publishing | Release tags build macOS, Windows, and Linux artifacts in CI; artifacts are signed and verified, and releases publish checksums and signatures. | Epic [#44](https://github.com/c4bo3l/kasumi-browser/issues/44) · Story [#69](https://github.com/c4bo3l/kasumi-browser/issues/69) |
| Pending | P1 | Signed auto-update | Update metadata and artifacts verified before install. | Epic [#38](https://github.com/c4bo3l/kasumi-browser/issues/38) · Story [#64](https://github.com/c4bo3l/kasumi-browser/issues/64) (waits on #44) |
| Pending | P1 | Do Not Track enabled by default | Send Do Not Track signals by default, persist an autosaving native Settings toggle, apply changes to subsequent requests across normal, private, and Banking workspaces without restart, and fall back to enabled with a logged error when the saved value is unreadable. | Story [#80](https://github.com/c4bo3l/kasumi-browser/issues/80) |

### P2 — Daily-driver polish

| Status | Priority | Item | What done looks like | Tracking |
| --- | --- | --- | --- | --- |
| **Pending — must-have** | P2 | **Split view** | View two tabs side by side in one workspace: open or move tabs between panes, resize the divider, clearly show pane focus, and restore single-pane without losing the other tab. Split arrangements persist across workspace switches, session restore, and hibernation. | Epic [#43](https://github.com/c4bo3l/kasumi-browser/issues/43) · Story [#70](https://github.com/c4bo3l/kasumi-browser/issues/70) |
| Planned | P2 | Picture-in-picture | Picture-in-picture for video sites using Chromium's native PiP path where CEF supports it. | Epic [#39](https://github.com/c4bo3l/kasumi-browser/issues/39) · Story [#63](https://github.com/c4bo3l/kasumi-browser/issues/63) |
| Planned | P2 | Lock-down verification and security docs | Confirm disabled Chromium autofill, password, and extension surfaces; document the threat model, limitations, and manual checks. | Epic [#40](https://github.com/c4bo3l/kasumi-browser/issues/40) · Story [#62](https://github.com/c4bo3l/kasumi-browser/issues/62) |
| Planned | P2 | Automated cross-platform integration tests | Repeatable end-to-end smoke flows run on macOS, Windows, and Linux in CI beyond unit checks. | Epic [#45](https://github.com/c4bo3l/kasumi-browser/issues/45) · Story [#48](https://github.com/c4bo3l/kasumi-browser/issues/48) |
| Pending | P2 | Scripted real-app UI smoke mode | Debug-only UI test mode loads a deterministic fixture, runs scripted real-window actions against local pages, records logs/screenshots, and runs in PR CI on macOS, Windows, and Linux. | Story [#48](https://github.com/c4bo3l/kasumi-browser/issues/48) under Epic [#45](https://github.com/c4bo3l/kasumi-browser/issues/45) |
| Pending | P2 | Headless native-chrome interaction tests | Headless egui chrome tests drive controls by accessible label and assert actions, state, and geometry in PR CI without a window, GPU surface, or CEF browser. | Story [#49](https://github.com/c4bo3l/kasumi-browser/issues/49) |
| Pending | P2 | Adblock engine warm-start cache | Warm starts load a validated blocking-engine snapshot instead of reparsing filter lists, rebuilding on filter/version change or corrupt snapshots. | Story [#51](https://github.com/c4bo3l/kasumi-browser/issues/51) |
| Pending | P2 | Background-tab keep-awake guardrails | Background tabs playing audio or holding active capture skip automatic hibernation, plus a persisted site allowlist in Settings and the tab menu; critical pressure and manual Hibernate all still hibernate them. | Story [#52](https://github.com/c4bo3l/kasumi-browser/issues/52) |
| Planned | P2 | Internationalization and localization | Native interface strings load from locale resources with English fallback, locale selection persists, and additional locales ship with layout checks. | Epic [#46](https://github.com/c4bo3l/kasumi-browser/issues/46) · Story [#68](https://github.com/c4bo3l/kasumi-browser/issues/68) |

### P3 — Larger bets

| Status | Priority | Item | What done looks like | Tracking |
| --- | --- | --- | --- | --- |
| Parked | P3 | Local AI | Optional on-device assistant capability as a separate opt-in effort without raising baseline memory. | Epic [#41](https://github.com/c4bo3l/kasumi-browser/issues/41) · Story [#61](https://github.com/c4bo3l/kasumi-browser/issues/61) |
| Parked | P3 | Extension support | Extension support as a separate effort; extensions stay disabled in the banking workspace. | Epic [#42](https://github.com/c4bo3l/kasumi-browser/issues/42) · Story [#59](https://github.com/c4bo3l/kasumi-browser/issues/59) |

## Backlog and future considerations

### Linux support — deferred, not available yet

Linux support is not available in the current release. Launching any Linux build logs and persists a support-unavailable error and exits nonzero before `cef::initialize` or the UI loop starts. The Linux CEF sandbox preflight, `chrome-sandbox` (`root:root`, mode `4755`) staging and tarball, forced X11/XWayland embedding/overlays, and CI checks remain in the tree as tested groundwork for a future release. Re-enable Linux support only after manual Linux HITL verification (page/WebGL/video rendering, helper process inspection, wrong-owner/mode and missing-artifact remediation launches, Wayland/XWayland geometry and overlays) can be recorded; tracked under Epic [#24](https://github.com/c4bo3l/kasumi-browser/issues/24) · Story [#27](https://github.com/c4bo3l/kasumi-browser/issues/27) deferred.

All items from the former future-development list are now either shipped (browser data import), folded into the priority tables above, or ticketed as epics in the GitHub tracker. All epics now carry refined story breakdowns; standalone backlog stories (#49, #51, #52) sit in P2 until promoted to epics. New ideas enter the roadmap as issues under a priority row before scheduling.

## Maintaining this file

- Update this file whenever a story starts, lands, changes priority, or is parked.
- When an epic finishes, run `bmad-review` and `security-audit` against the whole code base before marking the epic done, and record both outcomes in the epic (see AGENTS.md section 2.4).
- Keep shipped release detail in [RELEASE_NOTES.md](RELEASE_NOTES.md) and ticket detail in the GitHub tracker; this file is the roadmap view, not a second specification.
- Current version is bumped in release PRs and becomes official at merge, per [AGENTS.md](AGENTS.md).
