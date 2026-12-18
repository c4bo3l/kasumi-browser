# Kasumi Browser Roadmap

This is the live status board for planned and in-flight work. Detailed shipped history lives in [RELEASE_NOTES.md](RELEASE_NOTES.md); active work items are tracked on the [GitHub issues board](https://github.com/c4bo3l/kasumi-browser/issues) under the milestone [Harden Kasumi for banking-grade use and add Chromium settings and external-app handoff](https://github.com/c4bo3l/kasumi-browser/milestone/1).

Last updated: **2026-12-18** · Current release line: **0.21.0 (unreleased, in progress)**

**Next after current work:** Story [#27 Kasumi runs sandboxed on Linux](https://github.com/c4bo3l/kasumi-browser/issues/27) under Epic [#24 Sandboxed CEF engine](https://github.com/c4bo3l/kasumi-browser/issues/24), then the remaining P0 trust foundation.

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
| Daily-driver foundation | through v0.18.x | Native chrome and workspaces, vertical tab rail, pinned tabs, incognito, tab hibernation, native downloads/history/bookmarks/settings/find/printing/notifications, WebRTC permissions and display capture, browser data import and portable export, adblock. | [RELEASE_NOTES.md](RELEASE_NOTES.md) |

## In progress

### v0.21.0 — Native chrome and Settings redesign

Status: **In progress** on branch `feat/edge-style-hud-settings-page` (not yet merged).

- Edge-style top HUD with workspace dropdown and inline workspace creation, back/forward/reload, framed URL field with bookmark/copy actions, blocked-ads shield, RAM tooltip, and Hibernate/Downloads/Settings buttons.
- Workspace icon/colour pickers and workspace-coloured native chrome theme; OS light/dark read only at startup.
- Docked DevTools bottom HUD with resize, close, and pop-out controls; macOS CEF DevTools window docked beneath the header.
- Reworked Settings modal with General, Workspaces, and Import / Export tabs and autosaving edits.
- Remaining before done: manual `make dev` verification of the new chrome, DevTools docking, and Settings modal; PR review and merge.

## Pending

### P0 — Trust foundation

| Status | Priority | Item | What done looks like | Tracking |
| --- | --- | --- | --- | --- |
| Pending | P0 | Finish the CEF sandbox rollout | Linux `chrome-sandbox` (`root:root`, mode `4755`) or user-namespace layout; HITL page/WebGL/video and helper process inspection on Windows and Linux. | Epic [#24](https://github.com/c4bo3l/kasumi-browser/issues/24) · Linux story [#27](https://github.com/c4bo3l/kasumi-browser/issues/27) (next) · Windows HITL smoke pending |
| Pending | P0 | Per-workspace profile isolation and banking workspace | Each persistent workspace gets its own CEF request context (cookies, cache, storage); private spaces stay memory-only; dedicated banking workspace clears session data on exit and disables autofill, password, and payment saving. | Epic [#30](https://github.com/c4bo3l/kasumi-browser/issues/30) |
| Pending | P0 | Connection safety and PQC verification | Keep Chromium's hybrid post-quantum key exchange (X25519MLKEM768) enabled, verify negotiation on a supporting endpoint, surface HTTPS/TLS status, and enforce HTTPS-First plus certificate-error cancellation in the banking workspace. | Epic [#31](https://github.com/c4bo3l/kasumi-browser/issues/31) (after #30) |
| Pending | P0 | Cross-platform verification | Hands-on verify Windows and Linux chrome, overlays, downloads, permissions, find, printing, and browser import. | Epic [#32](https://github.com/c4bo3l/kasumi-browser/issues/32) |

### P1 — Protection and requested integrations

| Status | Priority | Item | What done looks like | Tracking |
| --- | --- | --- | --- | --- |
| Pending | P1 | Download quarantine and scanning | Completed downloads wait in quarantine for an async verdict, with scanning and blocked states in the downloads UI; uses macOS `com.apple.quarantine`, Windows Mark-of-the-Web or Defender, and optional local `clamd` on Linux. | Epic [#33](https://github.com/c4bo3l/kasumi-browser/issues/33) |
| Pending | P1 | URL reputation and malicious-domain blocking | Gate main-frame navigations with locally cached threat feeds; optional Safe Browsing or Web Risk hashed-prefix lookup via user-supplied key or proxy; show an interstitial on a match. | Epic [#34](https://github.com/c4bo3l/kasumi-browser/issues/34) |
| Pending | P1 | Chrome settings access | Open Chromium `chrome://` settings and diagnostics pages inside Kasumi from the omnibox and command palette; unsupported internal pages show a native explanation. | Epic [#35](https://github.com/c4bo3l/kasumi-browser/issues/35) |
| Pending | P1 | External app handoff | Native confirmation naming the target before launching the OS handler for protocols such as `whatsapp:` and `msteams:`; never remember an allow; block unsafe schemes. | Epic [#36](https://github.com/c4bo3l/kasumi-browser/issues/36) |
| Pending | P1 | Clear-data controls and malware-filtering DNS | Per-workspace clear-data and clear-on-exit controls; optional filtered DNS-over-HTTPS setting where Chromium supports it. | Epic [#37](https://github.com/c4bo3l/kasumi-browser/issues/37) |
| Pending | P1 | Release CI and signed artifact publishing | Release tags build macOS, Windows, and Linux artifacts in CI; artifacts are signed and verified, and releases publish checksums and signatures. | Epic [#44](https://github.com/c4bo3l/kasumi-browser/issues/44) |
| Pending | P1 | Signed auto-update | Update metadata and artifacts verified before install. | Epic [#38](https://github.com/c4bo3l/kasumi-browser/issues/38) (waits on #44) |

### P2 — Daily-driver polish

| Status | Priority | Item | What done looks like | Tracking |
| --- | --- | --- | --- | --- |
| **Pending — must-have** | P2 | **Split view** | View two tabs side by side in one workspace: open or move tabs between panes, resize the divider, clearly show pane focus, and restore single-pane without losing the other tab. Full behaviour, shortcuts, and persistence rules settled in a ticket before implementation. | Epic [#43](https://github.com/c4bo3l/kasumi-browser/issues/43) (not yet refined) |
| Planned | P2 | Picture-in-picture | Picture-in-picture for video sites using Chromium's native PiP path where CEF supports it. | Epic [#39](https://github.com/c4bo3l/kasumi-browser/issues/39) |
| Planned | P2 | Lock-down verification and security docs | Confirm disabled Chromium autofill, password, and extension surfaces; document the threat model, limitations, and manual checks. | Epic [#40](https://github.com/c4bo3l/kasumi-browser/issues/40) |
| Planned | P2 | Automated cross-platform integration tests | Repeatable end-to-end smoke flows run on macOS, Windows, and Linux in CI beyond unit checks. | Epic [#45](https://github.com/c4bo3l/kasumi-browser/issues/45) |
| Planned | P2 | Internationalization and localization | Native interface strings load from locale resources with English fallback, locale selection persists, and additional locales ship with layout checks. | Epic [#46](https://github.com/c4bo3l/kasumi-browser/issues/46) |

### P3 — Larger bets

| Status | Priority | Item | What done looks like | Tracking |
| --- | --- | --- | --- | --- |
| Parked | P3 | Local AI | Optional on-device assistant capability as a separate opt-in effort without raising baseline memory. | Epic [#41](https://github.com/c4bo3l/kasumi-browser/issues/41) |
| Parked | P3 | Extension support | Extension support as a separate effort; extensions stay disabled in the banking workspace. | Epic [#42](https://github.com/c4bo3l/kasumi-browser/issues/42) |

## Backlog and future considerations

All items from the former future-development list are now either shipped (browser data import), folded into the priority tables above, or ticketed as epics in the GitHub tracker. New ideas enter the roadmap as issues under a priority row before scheduling.

## Maintaining this file

- Update this file whenever a story starts, lands, changes priority, or is parked.
- When an epic finishes, run `bmad-review` and `security-audit` against the whole code base before marking the epic done, and record both outcomes in the epic (see AGENTS.md section 2.4).
- Keep shipped release detail in [RELEASE_NOTES.md](RELEASE_NOTES.md) and ticket detail in the GitHub tracker; this file is the roadmap view, not a second specification.
- Current version is bumped in release PRs and becomes official at merge, per [AGENTS.md](AGENTS.md).
