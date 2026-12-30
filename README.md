# Kasumi Browser

A low-memory, daily-driver desktop browser written in Rust and powered by CEF (`tauri-apps/cef-rs`). All browser chrome is native (`winit` + `wgpu` + `egui`); pages render in native child views with no WebUI, OSR, or second renderer.

Repository: [github.com/c4bo3l/kasumi-browser](https://github.com/c4bo3l/kasumi-browser) · [Roadmap](ROADMAP.md) · [Release notes](RELEASE_NOTES.md) · [PR checks](https://github.com/c4bo3l/kasumi-browser/actions/workflows/pr.yml)

Current version: **0.29.0**. Version bumps land in release PRs and become official at merge, as required by [AGENTS.md](AGENTS.md).

> **Platform availability:** Kasumi currently supports **macOS and Windows**. **Linux support is not available yet** and is deferred to a future release; Linux builds exit nonzero with a clear support-unavailable error before CEF initializes or any UI loop starts.

---

## Design

- **Zero WebUI:** tabs, rail, omnibox, settings, downloads, and overlays are drawn natively.
- **Native page embedding:** `NSView` / `HWND` / `X11` child views preserve zero-copy compositing and hardware video decoding.
- **Low RAM:** CEF processes are consolidated, background tabs are fully closed after idle or under memory pressure, and restored tabs start hibernated.
- **Private by design:** Incognito uses an ephemeral CEF request context and never writes history, sessions, bookmarks, downloads, or site permissions to SQLite.
- **Network-level blocking:** `adblock-rust` cancels ad and tracker requests before Blink compiles or downloads them.
- **Crash-safe storage:** SQLite WAL stores history, bookmarks, downloads, workspaces, preferences, and session metadata.

## Features

### Browsing and native chrome

- **Zero WebUI:** tabs, rail, omnibox, settings, command palette, menus, tooltips, downloads bubble, find bar, and notifications are all drawn natively with `winit`, `wgpu`, and `egui`. Pages render in native child views with no OSR or second renderer.
- **Native tabs:** create, switch, close, duplicate, reopen, and undo close; middle-click closes a tab, middle-clicking a link opens a live background tab, and Ctrl/Cmd+click opens a foreground tab. Tabs show favicons, animated loading spinners, active indicators, and hover close buttons.
- **Pinned tabs:** pin/unpin from the tab context menu, command palette, or rail badge. Pinned tabs stay at the top of each workspace and survive session restore and undo-close.
- **Tab context menu:** new tab, duplicate, copy URL, reload, close, close other tabs, close tabs below, reopen closed tab, move to workspace, and DevTools, with keyboard navigation and click-outside dismissal.
- **Navigation:** back/forward, reload/stop, an omnibox that follows the committed URL, URL or search resolution through Google (default), DuckDuckGo, or Bing, `view-source:` tab reuse, and copy URL with a native confirmation.
- **Collapsible vertical workspace rail:** full-height rail with the sidebar toggle in its top header, pinned section, vertically scrollable tabs, and New tab after the last tab in both expanded and icon-only modes; other controls live in the top HUD.
- **Top HUD:** native strip above the page with a workspace dropdown and inline workspace creation (with visual icon and colour pickers), back/forward/reload controls, a framed URL field with bookmark and copy actions, a blocked-ads shield icon (count in tooltip), a RAM status icon whose tooltip shows live usage, and Hibernate/Downloads/Settings buttons.
- **Native overlays:** the command palette, workspace dropdown, bookmark and history managers, tab menus, tooltips, find bar, and notification cards render above the CEF child view in transparent native windows. Toast notifications are click-through and do not steal page input.
- **Native chrome surface recovery (source-level; Windows runtime unrun/owner-required):** recoverable wgpu surface acquisition skips now follow a typed skip policy: `Lost` recreates the surface with `Instance::create_surface()` before configuring it, `Outdated` reconfigures the existing surface, `Timeout` retries without reconfiguring, `Occluded` waits for platform exposure, and `Validation` warns and skips. Retryable skips schedule a bounded exponential backoff deadline (short initial delay doubling to a capped maximum, reset on a successful frame) that is folded into the Windows `WaitUntil` wake deadline and redraw scheduling so idle chrome HUD/rail repaints without unrelated input or a tight spin; every skip and recovery logs at debug-or-higher once per state transition, and non-Windows overlay surfaces map retryable skips to `Retry`. Windows additionally requests a one-second idle keepalive chrome presentation so DWM/DXGI content loss or a stale idle swapchain present repairs itself without input. This source-level handling targets the [Windows blank-chrome report](https://github.com/c4bo3l/kasumi-browser/issues/102). A vendored `vendor/wgpu-hal` patch also makes each DX12 bind group own its CPU descriptor heap, working around the Windows 10 WARP `CopyDescriptors` descriptor-reuse bug where creating the tooltip overlay could leave the main chrome reading the tooltip's screen-size uniform and font atlas. The WARP tooltip/sidebar regression (checklist row 8) is recorded PASS from the owner-executed Windows 10 WARP run on 2026-12-28; the remaining Windows 10 / 2 GB VM runtime verification (post-blank-chrome recovery, `RUST_LOG=debug` diagnostics with `Occluded`, and RAM-pressure hibernation paint/click) remains unrun/owner-required in [docs/verification/windows-native-chrome-runtime-check.md](docs/verification/windows-native-chrome-runtime-check.md), and the remaining source-level handling is not a verified Windows runtime fix until those rows are recorded.
- **Workspace-coloured UI:** the active workspace colour tints the whole native chrome palette and never touches page content. OS light/dark is only used once at startup to pick the default palette polarity (no live OS theme tracking).
- **Bottom DevTools HUD:** `F12`, the rail, the tab menu, and the command palette open Chromium DevTools in a closable, detachable, resizable bottom panel; on macOS CEF's Chrome-style DevTools window is docked as a child window beneath the HUD while the page shrinks above it, and popping out reopens it in a 960x720 window (other platforms open DevTools in its own window).
- **Chromium `chrome://` diagnostic pages:** CEF 158-supported pages (`chrome://version`, `chrome://gpu`, `chrome://net-internals`, `chrome://net-export`, `chrome://webrtc-internals`, `chrome://media-internals`, `chrome://histograms`, `chrome://tracing`, `chrome://accessibility`, `chrome://serviceworker-internals`, `chrome://indexeddb-internals`, `chrome://blob-internals`, `chrome://system`, `chrome://license`, `chrome://webui-hosts`) open inside Kasumi from the omnibox or from command palette rows with native labels and descriptions. CEF does not implement Chromium WebUI pages such as `chrome://settings` and `chrome://extensions`; unsupported or malformed `chrome://` navigations and supported-page main-frame load failures show the native explanation interstitial naming the requested URL (and error detail for load failures) with a return to the previous page or home instead of a blank view, without unnecessary CEF spawns or history writes. Private tabs keep `chrome://` work memory-only, and no installed Chrome profile is read, discovered, or imported for these pages. Automated tests are source-level evidence only; live CEF checks remain unrun/owner-required in [docs/verification/chrome-settings-runtime-check.md](docs/verification/chrome-settings-runtime-check.md).
- **Native printing:** `Cmd/Ctrl+P` and the command palette print the active tab. macOS and Windows use CEF's platform dialog; Linux print-panel/CUPS groundwork remains in the tree behind the deferred Linux launch gate.

### Find in page

- `Cmd/Ctrl+F` opens a native find bar with match count, previous/next navigation, and close.
- Native CEF find remains authoritative for substring match counts and ordinals; a bounded renderer bridge supplies rich snippet results.
- Snippet results show surrounding text with bold/coloured matches, heading breadcrumbs, hover previews, and click-to-jump navigation.
- Regex, whole-word, and multi-term modes, with inline invalid-regex feedback and per-term colour highlighting.
- `This tab` and `All tabs` scopes, grouped cross-tab results with favicon/title/count metadata, and wake-and-search replay for hibernated tabs.
- Copy matching lines, sentences, or hrefs, and optionally filter results by their source text.

### Workspaces, commands, and settings

- **Workspace storage isolation:** Settings → General chooses the default workspace storage mode (**Shared** by default, or **Isolated**), and each workspace in Settings → Workspaces can Follow default, Shared, or Isolated. Shared workspaces reuse one persistent CEF request context profile at `<data_dir>/cache/shared`; each Isolated workspace lazily gets its own persistent context and private `0700` cache directory at `<data_dir>/cache/workspace-<id>`, isolating cookies, cache, and storage between Isolated workspaces. Every workspace profile is a direct child of CEF's `<data_dir>/cache` profile root; legacy `<data_dir>/cache/workspaces` residue is migrated/quarantined before CEF initializes (a migration/purge failure fails closed for persistent and Banking spawns while private contexts stay available). Changes apply only to browsers spawned or woken afterward; live tabs keep their current context. Deleting a workspace drops its isolated context and cache directory, and workspace ids are retired monotonically so they are never reused for a new workspace. Incognito spaces always use an ephemeral in-memory context and never write storage to disk. The built-in **Banking** workspace type opened from the workspace dropdown or command palette always uses its own root-bound `0700` isolated context at `<data_dir>/cache/bank`, is never listed in Settings or persisted, and is cleared when its last tab closes or Kasumi exits.
- **Banking workspace:** a reserved ephemeral workspace type (never a storage-mode option for normal workspaces) with an account-balance icon in the workspace menu and command palette. It loads tabs in a dedicated on-disk isolated CEF request context, applies credential lock-down on `on_request_context_initialized` (`credentials_enable_service`, `autofill.profile_enabled`, and `autofill.credit_card_enabled` required false; `credentials_enable_autosignin` and `credentials_enable_passkeys` best-effort false) so password and payment save prompts stay disabled, and never writes its workspace, tabs, session, history, bookmarks, downloads, or site permissions to SQLite (site-permission decisions are held only in memory in the app database sense; Chromium content-setting sync may live in the dedicated on-disk Banking profile only until close/exit cleanup removes it). Closing the last Banking tab or exiting triggers asynchronous cookie/cache/auth/certificate/connection/flush clearing; the context and `bank` cache directory are removed only after callbacks complete and browsers release them. Cleanup failures log, show one deduped native error toast, retry with backoff while running, leave residue fail-closed, and persist a next-launch report with a nonzero exit when exit cleanup fails. Startup purge removes stale `bank` residue before any Banking spawn and refuses symlinks; a purge failure reports and disables Banking for that launch.
- **Workspaces:** each workspace owns its pinned and regular tabs, selected tab, and default flag. Switch workspaces from the top HUD dropdown with inline creation, choose a default startup space, and create, rename, or delete spaces. Deleting a workspace moves its tabs (re-homing live browsers when the destination storage bucket differs) and archives its bookmark folder.
- **Command palette:** `Cmd/Ctrl+K` searches tabs, bookmarks, and native actions, including portable exports, and resolves addresses or searches; `Cmd/Ctrl+L` opens it seeded with the active URL. It offers explicit open/search in this tab or a new tab, workspace labels, Material Symbols icons, keyboard selection, immediate focus, and click-outside dismissal.
- **Native Settings dialog:** a centered modal Settings card in the shared transparent overlay with General, Workspaces, and Import / Export tabs. Preferences (including the workspace storage default and per-workspace Follow default/Shared/Isolated overrides) and workspace appearance/name edits autosave without a Save button; Done, Escape, or clicking outside dismisses the dialog.
- **macOS app menu:** New Tab, New Incognito Window, Close Tab, Downloads, Bookmarks, History, Print, Settings, and Quit. Bookmarks and History mirror their native keyboard shortcuts.

### Privacy, performance, and web platform

- **Incognito:** a reserved private workspace with a lazily created ephemeral CEF request context (`persist_session_cookies = 0`, empty cache path) that is unaffected by Shared/Isolated workspace settings and dropped once private tabs and transfers finish. Private tabs never write history, session, bookmarks, downloads, or site permissions to SQLite, and camera/microphone decisions stay in memory only.
- **Banking:** a reserved built-in temporary workspace with its own isolated on-disk context at `<data_dir>/cache/bank`, credential save/autofill lock-down, and no Banking workspaces, session tabs, history, bookmarks, downloads, or site-permission decisions written to the app SQLite database (app-database memory-only; its dedicated Chromium profile remains on disk only until close/exit cleanup removes it), plus asynchronous clear-on-close/exit with startup residue purge and failure reporting; normal workspaces cannot opt into Banking behavior.
- **Aggressive tab hibernation:** idle tabs are fully closed at the CEF `BrowserHost` level, with a configurable timeout, shortened timeout under high RAM pressure, and immediate hibernation of background tabs under critical pressure. Restored sessions reopen only the active tab live.
- **Connection safety:** the native URL bar shows an HTTPS lock with a tooltip naming the displayed TLS 1.3 or TLS 1.2 version (other versions show generic TLS) and certificate validity, or a not-secure indicator on plain HTTP; when CEF reports insecure mixed content on an HTTPS page, the tooltip also names displayed or ran insecure content while valid HTTPS and HTTP tooltip text stays unchanged. Lock/certificate state clears to Unknown whenever main-frame navigation starts or fails, a tab hibernates/wakes, spawns, or rehomes across storage buckets; status updates are coalesced per tab with browser-generation precedence and ordered sender sequences so stale generations cannot overwrite the current page's status. The Banking workspace cancels plain-HTTP main-frame GET navigations and reloads HTTPS (stripping only `:80`), blocks non-GET plain-HTTP navigations, missing/empty requests, unapproved or malformed schemes, and `view-source:` over HTTP with a native error toast, caps consecutive upgrades at three per tab until a committed HTTPS `AddressChange` resets the count, recovers missing browser/main-frame upgrades with a cleaned-up HTTPS spawn, and normalizes Banking spawn URLs to HTTPS before context acquisition/CEF creation (invalid Banking spawns fail closed without requeue loops). It also cancels certificate errors before credentials can load; normal-workspace navigation and certificate handling stay unchanged. Banking certificate-error toasts are deduplicated to at most one per navigation and shown only while that Banking workspace is active; subresource certificate errors never produce a top-level Banking toast. Banking blocked and upgraded navigation logs contain only tab id, scheme, host, and reason; other Banking URL log sites omit path, query, fragment, port, and userinfo. Banking connection policy lives in `src/browser/hibernation/banking.rs` with the CEF request handler as a thin adapter. Approved Banking internal schemes are exact `about:blank`, parseable `chrome-devtools:`/`devtools:`, and `view-source:` over independently parsed HTTPS. The Banking connection gate covers main-frame navigations only: subframe navigations and subresources are not gated by it, Chromium's normal mixed-content handling applies, and native chrome names displayed or ran insecure mixed content in the connection tooltip. Chromium's hybrid post-quantum key exchange (X25519MLKEM768) stays enabled by default, with launch-switch guards against disabling it. These behaviors are covered by helper/source-level tests and, for manual checklist rows 1–13, an owner-executed macOS v0.26.8 live runtime check recorded in the [connection-safety runtime checklist](docs/verification/connection-safety-runtime-check.md); the v0.26.11 policy-extraction, Banking log-redaction, certificate-toast scoping, and mixed-content tooltip changes are helper/source-level evidence only, and live CEF verification of those changes, a browser CEF/Chromium PQC handshake, and Windows/Linux probes remain explicitly unrun/owner-required until executed and recorded there (the checklist also records the macOS host OpenSSL probe and local fixtures). Trust boundaries, PQC evidence scope, Banking gate and probe limits, log exposure, and unrun owner-required checks are recorded in the [connection-safety threat model](docs/connection-safety-threat-model.md).
- **URL reputation and malicious-navigation blocking:** main-frame HTTP(S) navigations are deferred asynchronously in CEF (`CONTINUE_ASYNC`) and evaluated on the dedicated `kasumi-reputation` worker thread (no SQLite/feed/network work on CEF UI/IO threads). Cached threat-feed entries (`host:` suffix or canonical URL hash) persist in SQLite `threat_feed_entries` and reload at startup; local `<data_dir>/threat-feeds/*.txt` feeds can be reloaded from Settings → General → Privacy alongside optional user-supplied Safe Browsing/Web Risk API key (password-masked) and proxy endpoint fields. A matched navigation is canceled into a native malicious-navigation interstitial naming the blocked URL/source/reason with a **Back to safety** action instead of leaving a visible `about:blank`, and blocked navigations never record history. Optional hashed-prefix lookup sends only the first four SHA-256 bytes as base64url plus fixed threat types; user keys are stored locally, attached only through curl config on stdin, never logged, and no shared API key is embedded. Remote failures/timeouts keep the local verdict (local matches stay blocked; unmatched URLs stay allowed). Automated worker/TabManager/UI/DB/event tests are source-level evidence only; live CEF interception, interstitial display, real hashed-prefix lookup, thread inspection, and Settings interaction remain unrun/owner-required in [docs/verification/url-reputation-runtime-check.md](docs/verification/url-reputation-runtime-check.md).
- **Network-level blocking:** `adblock-rust` cancels ad and tracker subresource requests before Blink downloads or compiles them. Built-in starter rules work out of the box; optional EasyList/EasyPrivacy files can be added locally.
- **Process consolidation:** Chromium switches enforce process-per-site and a renderer-process cap, with background networking and telemetry services disabled.
- **WebRTC permissions:** native camera, microphone, and desktop audio/video prompts with per-origin decisions remembered for normal spaces. `getDisplayMedia` opens Kasumi's own display/window picker and passes the exact selected source to Chromium, with a video-only retry when macOS denies system audio.
- **Web Notification API:** a renderer shim with remembered per-site permission prompts and clickable native notification cards. Activating a card focuses the source tab and dispatches `click`; closing dispatches `close`. Incognito decisions stay in memory.

### Storage, downloads, and bookmarks

- **Crash-safe SQLite WAL storage:** history, bookmarks, downloads, pinned tabs, workspaces, preferences, site permissions, and session snapshots, flushed cleanly on shutdown.
- **Browser data import:** detect local Chrome/Chromium, Edge, Firefox, and Safari profiles, then import bookmarks and history with normalized URLs, preserved titles/folders/visit counts, deduplication, progress, and cooperative cancel. Passwords are never imported. Discovery and parsing run off the UI and CEF threads; imported rows refresh the native managers immediately after commit.
- **Portable data export:** save bookmarks as a Netscape bookmark HTML file that Chrome, Edge, Firefox, and Safari can import, or save all history as CSV with Unix and ISO-8601 UTC timestamps. Exports are written to the configured download folder by a background worker and confirmed with a native toast; they are unavailable in private spaces.
- **Native history manager:** `Cmd/Ctrl+Y` opens a searchable list of visited pages with titles, URLs, visit counts, relative timestamps, reopen and delete controls, and a two-click guard around Clear all history. The bounded snapshot loads on the SQLite worker and renders in pages so large histories do not slow the UI.
- **Native download manager:** WAL-backed history plus active progress, speed, ETA, path, connection count, pause/resume/cancel, retry, remove-info, clear-finished, open-file, and show-in-folder controls. The rail button shows an active count badge.
- **Segmented downloads:** HTTP(S) transfers use up to eight balanced `Range` requests through CEF into a `.kasumi.part` file, with resumable byte ranges and generation guards so late callbacks cannot corrupt a file. Non-range transfers fall back to a single native request.
- **Quarantine and scan verdicts:** completed transfers stage under `<data_dir>/quarantine` (`temp_path`) and the row shows **Scanning** while the intended final destination stays absent. The dedicated `kasumi-download-scan` thread evaluates `DownloadScanPolicy` (bounded timeout and `max_scan_bytes`, fail-closed timeout/large-file verdicts, platform hook) off CEF UI/IO threads; clean/allow verdicts apply the platform hook and atomically move the file to the final destination (Completed + completion toast), while infected, timeout-blocked, oversized-blocked, unavailable/failed, or hook-failure outcomes leave the file quarantined and mark the row **Blocked** with a blocked toast (no open/reveal controls). macOS writes the `com.apple.quarantine` xattr via `xattr`; Windows writes Mark-of-the-Web (`Zone.Identifier`) or runs Defender `MpCmdRun.exe -Scan -ScanType 3 -File <path>`; Linux can use an optional local `clamd` `zINSTREAM` endpoint (unconfigured/unreachable/malformed responses block). Shutdown never finalizes scanning files and startup normalizes stale `scanning` rows to `blocked`. Finalize-move races demote to Interrupted/Failed as before. Automated helper/worker/TabManager/UI/DB tests are source-level only; per-platform manual smoke (clean/infected/oversized/timeout, final-destination withholding, Scanning/Blocked UI, macOS xattr, Windows MOTW/Defender, Linux clamd) remains unrun/owner-required in [docs/verification/download-quarantine-runtime-check.md](docs/verification/download-quarantine-runtime-check.md).
- **Download notifications:** transparent native toasts announce completed, blocked, or failed transfers without blocking page input.
- **Bookmark manager:** search by title, URL, or folder; edit titles and URLs; move between workspace-named folders; delete bookmarks; and toggle the current page with the rail/palette star. Bookmarks remain globally visible across workspaces.

### Packaging and developer workflow

- **Native app icons** for macOS, Windows, and Linux, with the bundled macOS app resolving the icon in Finder and the Dock.
- **Sandboxed CEF engine:** CEF's sandbox is enabled on every target (`Settings.no_sandbox = 0`) with no sandbox-disabling switches. On macOS, helper processes initialize `libcef_sandbox.dylib` before loading the CEF framework, and the bundle is signed inside-out with per-role entitlements and strict verification. On Windows, the client builds as `kasumi-browser.dll` exporting `RunWinMain`; CEF's `bootstrap.exe` is staged as `kasumi-browser.exe`, forwards the bootstrap `sandbox_info` into both `cef::execute_process` and `cef::initialize`, and leaves `browser_subprocess_path` unset. Linux support is not available yet: Linux launches fail closed before `cef::initialize` with an explicit support-unavailable error and never run unsandboxed, while Linux sandbox groundwork remains compiled and tested for a future release. That groundwork preflights sandbox readiness before `cef::initialize`: it accepts unprivileged user namespaces only on positive sysctl evidence with no blockers (`user.max_user_namespaces`, `kernel.unprivileged_userns_clone`, `kernel.apparmor_restrict_unprivileged_userns`), otherwise requires a regular, non-symlinked `chrome-sandbox` beside `kasumi-browser` owned `root:root` with mode `4755`; a wrong-owner/mode or missing helper with blocked user namespaces logs remediation and exits nonzero before the UI loop. `scripts/stage-linux.sh` verifies and stages the pinned CEF runtime and locales, allowlisted regular filter files, and the root-owned mode-4755 helper, and winit's Linux event-loop path is forced to X11/XWayland so native child views and transparent overlays will match CEF's X11 embedding when Linux support is enabled. Missing sandbox artifacts or null sandbox information log an error and exit nonzero before the UI loop with no unsandboxed fallback.
- **macOS bundle support** with camera, microphone, screen-recording, and system-audio usage descriptions, ad-hoc inside-out signing with per-helper entitlements for local TCC prompts, and Developer ID/notarisation guidance for releases.
- **Windows cross-build** from macOS via `make build-windows`, plus Authenticode signing instructions.
- **Local launchers:** `./scripts/dev.sh` / `make dev` and `scripts\dev.bat`, with clean-cache, release, watch, and custom log-level options.
- **Cross-platform PR CI** checks formatting, binaries, libraries, and unit tests on macOS 15 Intel, Windows, and Linux.

## Shortcuts

| Shortcut | Action |
| :--- | :--- |
| `Ctrl/Cmd + T` / `W` | New tab / close tab |
| `F5` (Windows/Linux) / `Ctrl/Cmd + R` | Reload active page |
| `Shift/Ctrl + F5` (Windows/Linux) / `Ctrl/Cmd + Shift + R` | Hard reload (ignore cache) |
| `Ctrl/Cmd + K` / `L` | Command palette / palette with active URL |
| `Ctrl/Cmd + F` | Find in page |
| `Ctrl/Cmd + P` | Print active page |
| `Ctrl/Cmd + ,` | Settings |
| `Ctrl/Cmd + J` | Downloads |
| `Ctrl/Cmd + Y` | History manager |
| `Ctrl/Cmd + Shift + T` / `Z` | Reopen closed tab / undo close |
| `Ctrl/Cmd + Shift + N` | Incognito space or new private tab |
| `Ctrl/Cmd + Shift + C` | Copy active page URL |
| `Ctrl/Cmd + Shift + B` | Bookmark manager |
| `Alt + H` | Hibernate all background tabs |
| `F12` | DevTools |
| `Ctrl/Cmd + Q` | Graceful quit |
| `↑` / `↓`, `Enter`, `Esc` | Navigate and activate overlays |

---

## Architecture

```text
src/
├── main.rs                 # mimalloc, CEF subprocess trap, winit loop, shutdown
├── config.rs               # Preferences, thresholds, geometry constants
├── events.rs               # BrowserEvent / UiAction cross-thread bridges
├── workspace.rs            # Neutral ContextBucket / BankClearStep shared types
├── app/                    # cef::App implementation and Chromium flags
├── browser/
│   ├── client.rs           # CEF handlers (lifecycle, load, input, permissions, downloads)
│   ├── adblocker.rs        # adblock-rust request interception
│   ├── chrome_pages.rs     # CEF-supported chrome:// allowlist/classifier
│   ├── find.rs             # rich find shim, snippets, and result parser
│   ├── notifications.rs    # Web Notification API shim and native bridge
│   ├── download_scan.rs    # Download quarantine policy, platform hooks, scan worker
│   ├── reputation.rs       # Cached threat feeds, reputation worker, hashed-prefix lookup
│   ├── workspace_context.rs# Workspace profile layout, migration, credential policy
│   └── hibernation.rs      # TabManager, RAM watchdog
│       └── hibernation/    # banking.rs lifecycle/state, workspace_state.rs policy/methods
├── storage/                # SQLite WAL schema and async worker
└── ui/
    ├── chrome.rs           # egui rail, palette, overlays, HUDs, prompts
    └── platform_view.rs    # Native child-view show/hide/resize
```

See [AGENTS.md](AGENTS.md) for the full engineering specification.

---

## Build and run

Requires stable Rust. `cef-rs` fetches matching CEF binaries automatically unless `CEF_PATH` is set. To use a local CEF distribution, copy `.cargo/config.toml.example` to `.cargo/config.toml` and set `CEF_PATH`.

```bash
./scripts/dev.sh              # build + run (make dev is equivalent)
./scripts/dev.sh --clean      # clear runtime and CEF caches first
./scripts/dev.sh --release    # optimized run
./scripts/dev.sh --watch      # restart on source changes
cargo run --bin kasumi-browser
cargo build --release         # maximum-speed release profile (fat LTO, 1 codegen unit, panic=abort, symbols stripped)
make clean                    # removes build output, target/cache, and target/cef_cache
```

On Windows use `scripts\dev.bat` (`dev.bat --clean` also removes both `target\cache` and `target\cef_cache`). `dev.bat` builds the shared library and stages CEF's `bootstrap.exe` as `target\<profile>\kasumi-browser.exe` beside `kasumi-browser.dll`, then launches the bootstrap so development runs sandboxed instead of launching the direct binary with null sandbox information.

On macOS with the sandbox enabled, unbundled development launches (`scripts/dev.sh`, `make dev`, `cargo run`) automatically stage the CEF framework into `target/<profile>/devcef/` (an APFS clone reused until the source framework changes) so sandboxed helpers can load it from the executable directory; bundled builds use the framework inside the `.app`.

On Linux, support is not available yet: `cargo run` / `make dev` and staged launches exit nonzero before the UI loop with a clear support-unavailable error. The Linux sandbox preflight, staging, and X11/XWayland groundwork stays in the tree and in CI for a future release: `cargo run` / `make dev` uses the CEF runtime copied into `target/<profile>/` (including `chrome-sandbox`), and `make linux-sandbox-helper` (`make linux-sandbox-helper LINUX_PROFILE=release` for release builds) can `chown root:root` and `chmod 4755` the copied `target/<profile>/chrome-sandbox` for future userns-blocked host testing. When enabled, the groundwork logs remediation (including `sudo chown root:root <path> && sudo chmod 4755 <path>` and how to enable user namespaces) if neither sandbox path is usable and exits nonzero before the UI loop; it never falls back to an unsandboxed launch. Linux's winit path is forced to the X11 backend: under Wayland sessions it runs through XWayland, requiring `DISPLAY`; a missing `DISPLAY` fails event-loop creation with a logged error and nonzero exit. Under XWayland the forced X11 raw window handle (Xlib/Xcb) embeds CEF child views below the top HUD and right of the rail with physical-pixel scaling, and native overlays render in separate transparent top-level windows above the child view.

### Runtime data and cache paths

- **Development builds** whose executable is inside the repository's `target/` directory store SQLite data in `target/kasumi_browser.db` and the CEF cache in `target/cache`.
- **Installed/copied builds**, even when run on a machine that still has the repository checkout, use a per-user data directory:
  - Windows: `%LOCALAPPDATA%\KasumiBrowser` (falling back to `%APPDATA%\KasumiBrowser`)
  - macOS: `~/Library/Application Support/KasumiBrowser`
  - Linux: `$XDG_DATA_HOME/KasumiBrowser` or `~/.local/share/KasumiBrowser`
- The CEF profile root lives in `<data dir>/cache`; persistent workspace contexts are direct children `<data dir>/cache/shared`, `<data dir>/cache/workspace-<id>`, and `<data dir>/cache/bank` with dot-prefixed helper files (`.workspace-id-high-water`, `.bank-cleanup-failure.txt`). The download quarantine is the owner-only sibling `<data dir>/quarantine` (`0700`/owner DACL, symlink-rejecting), and the app SQLite database stays at `<data dir>/kasumi_browser.db`. Legacy `<data dir>/cache/workspaces` trees are migrated/quarantined before `cef::initialize`. Debug builds honor a validated absolute `KASUMI_DATA_DIR` override used by `scripts/verify-workspace-profiles.py`. If the platform environment variables are missing, the app falls back to `KasumiBrowser` inside the system temporary directory.
- Fatal startup errors are written to stderr/tracing and, best effort, appended to `<data dir>/startup-fatal.log` so installed builds without a console still record fail-closed startup errors. Set `KASUMI_LOG_FILE=<absolute path>` (with `RUST_LOG=debug` for verbose diagnostics) to append tracing logs to a file from GUI-subsystem Windows release launches; helper processes re-launched by CEF inherit the variable.

### Windows cross-build from macOS

Requires `cargo-xwin` and LLVM tools (`clang-cl`, `lld-link`, `llvm-lib`) on `PATH`. Override the Makefile's `LLVM_BIN` if they live elsewhere.

```bash
make build-windows
```

This writes the thin `kasumi-browser.exe` binary and the shared client `kasumi_browser_client.dll` into `target/x86_64-pc-windows-msvc/release`, copies the DLL to `kasumi-browser.dll` (Cargo library names cannot contain hyphens), and builds both with the MSVC static C runtime (`+crt-static`), so the installer does not need a separately installed VCRUNTIME. CEF's sandbox is enabled on every target (`Settings.no_sandbox = 0`, no sandbox-disabling switches, and `browser_subprocess_path` unset on Windows). The packaged layout uses CEF's `bootstrap.exe` staged as `kasumi-browser.exe`: the bootstrap loads the sibling `kasumi-browser.dll`, calls its exported `RunWinMain`, and forwards the bootstrap-created `sandbox_info` into both `cef::execute_process` and `cef::initialize`. CEF's bootstrap has an embedded manifest, so no external `.exe.manifest` is required. Startup fails closed: a null `sandbox_info`, missing DLL/bootstrap artifact, or CEF initialization failure logs an error and exits nonzero before the UI loop with no unsandboxed retry or fallback. Staging is done by `bash scripts/stage-windows.sh <release_dir> <staging_dir>`, which requires the release directory's `bootstrap.exe` (copied there by `cef-dll-sys` alongside the matching CEF runtime) and `kasumi-browser.dll`, copies that bootstrap as `kasumi-browser.exe` with the DLL and CEF runtime/assets, and fails if the release bootstrap or staged DLL is missing. Staging also uses Python 3 and `scripts/embed-windows-icon.py` to replace the bootstrap's embedded CEF icon group (ID 32512) with classic DIB icon images from Kasumi's `.ico` (16–48 px, keeping the rebuilt resource section in place); runtime sets the window and taskbar icons from that resource, and the installer shortcuts use the bundled `.ico`. Windows transparent overlays (command palette, Settings, tooltips, notifications) render to an offscreen wgpu texture and present through a per-pixel-alpha layered Win32 window (`UpdateLayeredWindow`) because wgpu's DX12 window surface only supports opaque composition; the page remains visible behind the scrim instead of turning black.

### Windows installer (NSIS)

A ready-to-run Windows installer can be produced on macOS, Linux, or Windows with [NSIS](https://nsis.sourceforge.io/) (`makensis`). Install it with `sudo port install nsis` or `brew install makensis` on macOS, `sudo apt-get install nsis` on Debian/Ubuntu, or `choco install nsis` on Windows. The Makefile defaults to `MAKENSIS ?= makensis`; override it if needed (`make windows-installer MAKENSIS=/path/to/makensis`).

```bash
make build-windows-installer   # build, stage, and compile in one step
# or split the steps to sign the executable before packaging:
make windows-staging           # cross-build and populate target/windows-staging/
make windows-installer         # compile from the existing staging directory
# debug-console installer for logging (outputs target/kasumi-browser-<version>-debug-setup.exe):
make build-windows-debug-installer
# equivalent override form:
make build-windows-installer DEBUG=1   # or WINDOWS_PROFILE=debug
```

`windows-staging` builds `WINDOWS_PROFILE` (`release` by default, `debug` when requested via `WINDOWS_PROFILE=debug` or `DEBUG=1`; `WINDOWS_PROFILE_DIR` is `target/<target>/<profile>`) and invokes `scripts/stage-windows.sh` to stage that profile's CEF-matching `bootstrap.exe` as `kasumi-browser.exe` (with Kasumi's icon embedded), `kasumi-browser.dll`, CEF runtime DLLs/data, locales, icon, and allowlisted regular `assets/filters` files. Release staging uses `target/windows-staging/`; debug staging uses `target/windows-debug-staging/`. `windows-installer` requires both staged `kasumi-browser.exe` and `kasumi-browser.dll`, passes the installer version (`<version>` for release, `<version>-debug` for debug) to `installer/kasumi-browser.nsi` (`-DAPPVERSION=...`), and writes `target/kasumi-browser-<version>[-debug]-setup.exe`. Debug builds use the console subsystem and accept `KASUMI_LOG_FILE` for tracing output; the debug installer is intended for diagnostics and should not be published as the release installer.

The NSIS installer is Unicode, uses the 64-bit registry view, creates all-users Start Menu and Desktop shortcuts, registers a 64-bit Add/Remove Programs entry with quoted `InstallLocation`, `UninstallString`, and `QuietUninstallString` values, and includes an uninstaller. Both install and uninstall refuse to proceed while `kasumi-browser.exe` is running. The uninstaller verifies that program files were removed before deleting shortcuts or registry entries, and asks whether to also remove the current user's data directory (`%LOCALAPPDATA%\KasumiBrowser`). If uninstalling as another administrator, the user-data prompt refers to that administrator profile; end users should run the uninstaller from their own account. Uninstaller removal writes the reparse-point-safe PowerShell script into the installer's private `$PLUGINSDIR` (avoiding nested command-line quoting), switches the working directory to `$PLUGINSDIR` so `$INSTDIR` is not locked, retries transiently locked removals, and reports the PowerShell exit code if removal still fails.

### Linux staging groundwork (support not available yet)

Linux support is not available yet; launching the staged build exits nonzero before CEF initializes with the support-unavailable error. The staging and CI layout below is kept verified as future-release groundwork:

```bash
make linux-staging
# or split the steps:
cargo build --release
bash scripts/stage-linux.sh target/release target/linux-staging
make linux-tarball   # re-runs staging and creates the tarball
```

`make linux-staging` builds the release binary, runs `scripts/stage-linux.sh`, which verifies CEF runtime SHA-256 hashes against `assets/cef-runtime.sha256`, copies only the explicit Linux CEF runtime list (`kasumi-browser`, `libcef.so`, `chrome-sandbox`, `icudtl.dat`, `v8_context_snapshot.bin`, `chrome_100_percent.pak`, `chrome_200_percent.pak`, `resources.pak`, `locales`, and required manifest-pinned `libvk_swiftshader.so`, `libvulkan.so.1`, `vk_swiftshader_icd.json`; all verified against the pinned manifest) plus allowlisted regular `assets/filters` files (rejecting symlinks) into `target/linux-staging/`, then automatically packs the staged directory into `target/kasumi-browser-<version>-linux-<arch>.tar.gz` (with `root:root` numeric ownership stored in the archive so extracting as root preserves `chrome-sandbox`; `make linux-tarball` is an alias for the same staging-and-tarball step). The Linux build script emits `-Wl,-rpath,$ORIGIN` so the executable resolves its adjacent `libcef.so` in both staged and direct dev launches (CI verifies the staged binary's `RPATH`/`RUNPATH` with `readelf -d`). The staging script fails closed when any required release/CEF artifact (including `chrome-sandbox`) or locale directory is missing, sets the staged `chrome-sandbox` owner to `root:root` and mode `4755` via root or passwordless `sudo`, and verifies the result with `stat -c '%u:%g %a'` expecting `0:0 4755` (nonzero exit on `sudo` failure or metadata mismatch). `target/linux-staging/kasumi-browser` and the tarball are built and verified in CI, but launching them currently exits nonzero with the support-unavailable error because Linux support is deferred to a future release. The helper-userns/dev commands (`make linux-sandbox-helper [LINUX_PROFILE=debug|release]`, `make dev`, X11/XWayland and `DISPLAY` behavior) document and test the future sandbox layout; Linux runs winit through X11/XWayland even in Wayland sessions. Staging is run on Linux; on userns-blocked development hosts `make linux-sandbox-helper` sets the same ownership/mode on `target/<profile>/chrome-sandbox` and verifies it with `stat`. Extracting the tarball as a non-root user leaves files owned by that user; restore `chrome-sandbox` to `root:root` mode `4755` during installation or rely on user namespaces once Linux support is enabled.

App artwork lives in `assets/icons/source/`; platform-ready outputs are in `assets/icons/mac/`, `assets/icons/windows/`, and `assets/icons/linux/`.

### macOS app bundle

```bash
cargo install bundle-cef-app
cargo build --release
bundle-cef-app \
  --bundle-path target/release/KasumiBrowser.app \
  --binary-path target/release/kasumi-browser \
  --framework-path "$CEF_PATH/Chromium Embedded Framework.framework"
open target/release/KasumiBrowser.app
```

`cargo run --release --bin bundle` is the in-repo alternative; it writes `target/bundle/kasumi-browser.app`, includes the app icon from `assets/icons/mac/kasumi-browser.icns`, copies only allowlisted regular `assets/filters` files (rejecting symlinks) into `Contents/MacOS/assets/filters` when present, verifies the bundled CEF framework runtime files against `assets/cef-runtime.sha256`, sets both `CFBundleIconFile` and `CFBundleIconName`, and adds camera, microphone, screen-recording, and system-audio usage descriptions to `Info.plist`. It then signs inside-out without `--deep` (framework `Libraries` Mach-O files, framework bundle, five helpers with role entitlements, main app) and verifies the app and every helper with `codesign --verify --deep --strict`. Startup fails closed: if the framework or `libcef_sandbox.dylib` is missing/corrupt or `cef_sandbox_initialize` fails, Kasumi logs an error and exits 1 before the UI loop.

For WebRTC tests on macOS, launch the bundled app rather than the bare `target/release/kasumi-browser` binary from a terminal. macOS attributes TCC camera, microphone, screen, and system-audio permissions to the responsible app bundle; running the bare binary can make macOS prompt the terminal or IDE instead. Kasumi's Allow/Deny prompt records the origin decision, releases the CEF media request, and syncs Chromium's own camera/microphone content settings. `getDisplayMedia` opens Kasumi's native source picker because CEF Alloy cannot present Chrome's screen picker inside an embedded native child view on macOS. The chosen display or window is resolved through Chromium's legacy mandatory desktop-capture constraints, which carry the exact `DesktopMediaID` into CEF's media request. If macOS denies system-audio capture, Kasumi retries the share video-only so the selected display or window still works.

**Bundled app vs `make dev`:** `make dev` runs under Terminal, which may already have camera, microphone, and screen-recording approval. The Finder-launched bundle is a separate macOS app and needs its own approvals. If the bundle cannot use the camera/microphone or share the screen, open **System Settings → Privacy & Security → Screen & System Audio Recording**, **Camera**, and **Microphone**, enable **KasumiBrowser**, then quit and reopen `target/bundle/kasumi-browser.app`. While the screen-recording approval dialog is pending, camera/microphone capture can fail; finish the approval and restart the app before testing Meet again. If the screen-recording request was previously denied, reset the bundle entry and relaunch to get a fresh prompt:

```bash
tccutil reset ScreenCapture com.kasumi.browser
open target/bundle/kasumi-browser.app
```

---

## Release signing

Sign after building and bundling. Never commit certificates or credentials.

`make bundle` signs the generated app inside-out and applies entitlements even for the default ad-hoc identity, so macOS reliably shows Camera, Microphone, and Screen Recording TCC prompts during local testing. Ad-hoc signatures change on every rebuild, so re-grant permissions after replacing the bundle. For a stable release identity, set `CODESIGN_IDENTITY`:

```bash
CODESIGN_IDENTITY="Developer ID Application: Your Name (TEAMID)" make bundle
```

That path adds hardened runtime (`--options runtime`) and a secure timestamp to every signing step. The bundle is signed in this order, aborting on the first error:

1. Mach-O files in `Chromium Embedded Framework.framework/Libraries` (JSON Vulkan ICD files are skipped), with no entitlements.
2. The `Chromium Embedded Framework.framework` bundle, with no entitlements.
3. The five helper apps with per-role entitlements:
   - `Helper (Renderer)` and `Helper (GPU)`: `assets/macos/KasumiHelperAllowJit.entitlements` (`com.apple.security.cs.allow-jit` only).
   - `Helper`, `Helper (Alerts)`, and `Helper (Plugin)`: `assets/macos/KasumiHelper.entitlements` (empty dictionary).
4. The main app with `assets/macos/KasumiBrowser.entitlements` (camera and audio-input only).

No step uses `--deep` for signing. After signing, the bundle build verifies the main app and every helper with `codesign --verify --deep --strict`.

```bash
APP="target/bundle/kasumi-browser.app"
codesign --verify --deep --strict "$APP"
for helper in "$APP"/Contents/Frameworks/kasumi-browser\ Helper*.app; do
  codesign --verify --deep --strict "$helper"
done
codesign -d --entitlements :- "$APP"
codesign -d --entitlements :- "$APP/Contents/Frameworks/kasumi-browser Helper (Renderer).app"
codesign -d --entitlements :- "$APP/Contents/Frameworks/kasumi-browser Helper.app"
```

If ad-hoc helper launch fails on a local machine with an entitlement/launch error, use a locally trusted self-signed certificate as `CODESIGN_IDENTITY`; never add sandbox-disabling switches or unsandboxed fallbacks.

**macOS notarization:** install a Developer ID Application certificate and store notarization credentials with `xcrun notarytool store-credentials`. Build the already inside-out signed bundle with `CODESIGN_IDENTITY`, then notarize and staple the outer app:

```bash
CODESIGN_IDENTITY="Developer ID Application: Your Name (TEAMID)" make bundle
APP="target/bundle/kasumi-browser.app"
codesign --verify --deep --strict "$APP"
ditto -c -k --keepParent "$APP" KasumiBrowser.zip
xcrun notarytool submit KasumiBrowser.zip --keychain-profile "kasumi-notarization" --wait
xcrun stapler staple "$APP"
spctl --assess --type execute --verbose=4 "$APP"
```

**Remaining sandbox platform HITL smokes:** Windows sandbox support is implemented with startup fail-closed checks, and its manual HITL page/WebGL/video and helper-inspection smoke remains to be recorded. Windows stages CEF 158's bootstrap executable as `kasumi-browser.exe` beside `kasumi-browser.dll` and forwards `sandbox_info`. Linux support is not available yet: Linux launches fail closed with a support-unavailable error before CEF initializes, while the Linux `chrome-sandbox` (`root:root`, mode `4755`) staging, user-namespace/helper preflight, and X11/XWayland groundwork remains tested in CI for a future release. Neither platform adds a sandbox-disabling fallback; missing or unusable sandbox artifacts fail closed with a logged error.

**Windows:** sign both staged payload binaries with the same Authenticode certificate before building the installer, then sign the installer itself with that same certificate:

```powershell
$version = (Select-String -Path Cargo.toml -Pattern '^version = "([^"]+)"').Matches[0].Groups[1].Value
make windows-staging
signtool sign /f $PFX /p $env:PFX_PASSWORD /fd SHA256 `
  /tr http://timestamp.digicert.com /td SHA256 target\windows-staging\kasumi-browser.exe
signtool sign /f $PFX /p $env:PFX_PASSWORD /fd SHA256 `
  /tr http://timestamp.digicert.com /td SHA256 target\windows-staging\kasumi-browser.dll
signtool verify /pa /v target\windows-staging\kasumi-browser.exe
signtool verify /pa /v target\windows-staging\kasumi-browser.dll
make windows-installer
signtool sign /f $PFX /p $env:PFX_PASSWORD /fd SHA256 `
  /tr http://timestamp.digicert.com /td SHA256 "target\kasumi-browser-$version-setup.exe"
signtool verify /pa /v "target\kasumi-browser-$version-setup.exe"
```

**Linux:** publish checksums and GPG signatures rather than a single platform signing format.

---

## Verification

```bash
cargo fmt --all -- --check
cargo test --all-targets
cargo test --lib settings_access   # source-level chrome:// settings-access suite
python3 scripts/verify-workspace-profiles.py   # seeded macOS dev probe: Shared + two Isolated profiles, cookie/localStorage + HTTP disk-cache isolation across 6 launches (see docs/verification/workspace-banking-runtime-check.md)
python3 scripts/verify-connection-safety.py --endpoint cloudflare.com:443 --cert-error-endpoint self-signed.badssl.com:443   # PQC X25519MLKEM768 + certificate-error endpoint smoke
python3 scripts/verify-connection-safety.py --endpoint cloudflare.com:443 --groups X25519   # expected failure: records negotiated group X25519
python3 -m unittest discover -s scripts -p 'test_verify_cef_runtime.py' -v
python3 -m unittest discover -s scripts -p 'test_verify_connection_safety.py' -v
cargo build --release
make bundle
codesign --verify --deep --strict target/bundle/kasumi-browser.app
# Windows cross-build and staging (from macOS/Linux/Windows):
make build-windows
make windows-staging
# Linux staging (on Linux; optional LINUX_PROFILE=release for the dev helper):
make linux-staging   # stages target/linux-staging and target/kasumi-browser-<version>-linux-<arch>.tar.gz
make linux-sandbox-helper
```

Connection-safety trust boundaries, PQC evidence scope, probe limits, log exposure, and the consolidated list of unrun owner-required checks are recorded in the [connection-safety threat model](docs/connection-safety-threat-model.md); per-platform executed results and manual checklist rows remain in the [connection-safety runtime checklist](docs/verification/connection-safety-runtime-check.md).

For the macOS sandbox HITL smoke, open the signed bundle and verify a page, a WebGL demo, and a video render; inspect helpers with `ps -axo pid,command | grep -E 'Helper|type='` to confirm they run sandboxed without `--no-sandbox`, `--disable-gpu-sandbox`, or `--in-process-gpu`. Removing or corrupting `libcef_sandbox.dylib` in a copied bundle must log an error and exit nonzero before the UI loop.

For the Windows sandbox HITL smoke, install the packaged build and verify a page, a WebGL demo, and a video render; inspect helper command lines (for example with Task Manager or `wmic process`/PowerShell `Get-CimInstance Win32_Process`) to confirm they contain none of `--no-sandbox`, `--disable-gpu-sandbox`, or `--in-process-gpu`, and confirm `kasumi-browser.exe` is the CEF bootstrap loading `kasumi-browser.dll`. Removing or renaming `kasumi-browser.dll` and launching must log an error and exit nonzero before the UI loop with no unsandboxed retry. Local cross-build export verification: `llvm-readobj --coff-exports target/x86_64-pc-windows-msvc/release/kasumi-browser.dll | grep RunWinMain`.

Once Linux support is enabled in a future release, the Linux sandbox HITL smoke will run `make linux-staging` on a Linux machine, confirm `stat -c '%u:%g %a' target/linux-staging/chrome-sandbox` prints `0:0 4755` and that `target/linux-staging/kasumi-browser`, `libcef.so`, the paks, and `locales` exist, then launch `target/linux-staging/kasumi-browser` and verify a page, a WebGL demo, and a video render. Today any Linux launch exits nonzero before CEF/UI with the support-unavailable error. Future smoke inspection: helpers with `ps -eo pid,args | grep kasumi` (or `/proc/<pid>/cmdline`) must contain none of `--no-sandbox`, `--disable-gpu-sandbox`, or `--in-process-gpu`. Negative checks: stage `chrome-sandbox` with wrong owner or mode (for example `chmod 0755` or chown a non-root owner) on a host with user namespaces blocked and launch; Kasumi must log remediation and exit nonzero before the UI loop (on a userns-permitting host the namespace path remains valid). Removing or renaming `libcef.so` or `chrome-sandbox`, or blocking user namespaces (`kernel.unprivileged_userns_clone=0`/`user.max_user_namespaces=0`/AppArmor restriction), must likewise fail closed with no unsandboxed retry. In a Wayland session with XWayland `DISPLAY` set, launch the staged build and verify the CEF child view uses X11/XWayland, resize the window to confirm the page sits below the top HUD and right of the rail, and open the command palette, Settings, and tooltips to confirm native overlays render above the page. On a host where user namespaces are permitted, verify launch without a SUID helper; on a userns-blocked host verify `make linux-sandbox-helper` then `make dev` works.

CI runs the same checks, including a single `cargo test --all-targets` build, on macOS 15 Intel, Windows, and Linux. The Windows leg runs its tests in release mode for `x86_64-pc-windows-msvc` with the static CRT (`RUSTFLAGS: "-C target-feature=+crt-static"`), then builds the release from the same target directory and flags, copies `kasumi_browser_client.dll` to `kasumi-browser.dll`, runs `scripts/stage-windows.sh`, checks the staged bootstrap `kasumi-browser.exe` and `kasumi-browser.dll`, inspects the DLL for the `RunWinMain` export when a COFF export tool is available, verifies the DLL has no `VCRUNTIME` dependency, compiles the NSIS installer with `makensis`, and asserts the setup executable exists. The Linux leg runs its tests, then runs `make linux-staging`, checks that the staged `kasumi-browser`, `libcef.so`, `chrome-sandbox`, and `locales` exist, asserts `readelf -d` shows a `$ORIGIN` `RPATH`/`RUNPATH` on the staged binary, asserts `stat -c '%u:%g %a'` reports `0:0 4755` for `chrome-sandbox`, and checks the generated `target/kasumi-browser-<version>-linux-<arch>.tar.gz` contains `chrome-sandbox` with the setuid mode `rwsr-xr-x`. A version-consistency step fails CI if `Cargo.toml`, `AGENTS.md`, `README.md`, `RELEASE_NOTES.md`, or the NSIS default version drift.

## Known issues

Windows native child-view, tooltip, download, bookmark, history-manager, media-permission, website-notification, find-in-page, printing, and browser-import flows still need hands-on verification. Download quarantine/scan platform manual smoke (clean/infected/oversized/timeout, final-destination withholding, Scanning/Blocked UI, macOS xattr, Windows MOTW/Defender, Linux clamd) remains explicitly unrun/owner-required in [docs/verification/download-quarantine-runtime-check.md](docs/verification/download-quarantine-runtime-check.md); automated scan tests are source-level evidence only. URL reputation live CEF/manual checks (main-frame `CONTINUE_ASYNC` interception, native interstitial instead of visible `about:blank`, feed reload/persistence, optional real hashed-prefix lookup, `kasumi-reputation` thread/UI pump observation, and Settings privacy controls) remain explicitly unrun/owner-required in [docs/verification/url-reputation-runtime-check.md](docs/verification/url-reputation-runtime-check.md); automated reputation tests are source-level evidence only. The Windows 10 WARP DX12 tooltip/sidebar regression (checklist row 8) is recorded PASS from the owner-executed 2026-12-28 run with the vendored `vendor/wgpu-hal` patch. The remaining native chrome surface recovery and the included Windows uninstaller hardening (post-blank-chrome recovery, `RUST_LOG=debug` `Occluded` diagnostics, RAM-pressure hibernation paint/click, and clean uninstall/failure-retry behavior) remain explicitly unrun/owner-required in [docs/verification/windows-native-chrome-runtime-check.md](docs/verification/windows-native-chrome-runtime-check.md); the remaining v0.26.10 surface recovery is source-level handling only, not a verified Windows runtime fix. **Linux support is not available yet** and is deferred to a future release; existing Linux launch paths and Linux verification flows (including Linux printing with real CUPS destinations via the CEF `PrintHandler`, native print panel, and `lp`/`lpstat` spooling) remain blocked behind the launch gate. Chrome settings and diagnostics runtime checks (supported `chrome://` pages from the omnibox/palette in normal and private tabs, unsupported `chrome://settings`/`chrome://extensions` explanation and in-page link interception, forced supported-page load failure, private restart, and no installed Chrome profile access) remain explicitly unrun/owner-required in [docs/verification/chrome-settings-runtime-check.md](docs/verification/chrome-settings-runtime-check.md); automated settings-access tests are source-level evidence only. Browser import needs confirmation against real Chrome, Edge, Firefox, and Safari profiles; Safari history is intentionally unsupported. Workspace/Banking owner-required runtime items (interactive Banking checklist 1–8, private-space restart row 10, Windows runtime profile checks, and live CEF handler-callback wiring) remain explicitly unrun/owner-required in [docs/verification/workspace-banking-runtime-check.md](docs/verification/workspace-banking-runtime-check.md); the v0.24.4 macOS seeded real-CEF probe passes Shared + two Isolated profiles across 6 launches for cookie/localStorage and HTTP disk-cache persistence/isolation. Connection-safety manual runtime checklist rows 1–13 passed in an owner-executed macOS v0.26.8 check on 2026-12-27; the browser CEF/Chromium PQC handshake observation, certificate-error/Windows/Linux probe coverage beyond the recorded macOS host OpenSSL probe, Windows runtime checks, and Linux (unavailable) remain explicitly unrun/owner-required in [docs/verification/connection-safety-runtime-check.md](docs/verification/connection-safety-runtime-check.md); the v0.26.11 policy, Banking log-redaction, certificate-toast, and mixed-content tooltip changes are also helper/source-level tests only, with live CEF verification unrun/owner-required. Helper/source-level tests remain source-level evidence only, and the executed macOS host OpenSSL endpoint probe passes X25519MLKEM768 negotiation and the certificate-error endpoint check at the host OpenSSL layer (not browser runtime verification). Trust boundaries, evidence scope, probe limits, logging exposure, and unrun checks are consolidated in [docs/connection-safety-threat-model.md](docs/connection-safety-threat-model.md).

## Adblock filter lists

Last updated: **2026-12-18**

EasyList and EasyPrivacy are vendored under `assets/filters/` (`easylist.txt` and `easyprivacy.txt`) so builds include current rules out of the box. The built-in fallback rules also remain active when no filter files are present.

Filters are compiled on startup. Development builds (`cargo run`/`make dev`) read the repository's `assets/filters/` directory (with a debug-only manifest fallback), while release builds load `assets/filters/` relative to the executable only: `assets/filters` beside `kasumi-browser.exe` on Windows, `assets/filters` beside `kasumi-browser` on Linux, and `Contents/MacOS/assets/filters` inside `KasumiBrowser.app` on macOS. `make windows-staging`, `make linux-staging`, and `make bundle` copy only the allowlisted regular `easylist.txt` and `easyprivacy.txt` files (rejecting symlinks and non-regular files); copy filter files there manually for other packaging layouts. Runtime loading verifies each file's SHA-256 against the pinned build manifest derived from the checked-in assets, falling back to the built-in starter rules on a mismatch. If no filter files are present, the built-in starter rules remain active.

A monthly GitHub Actions workflow (`.github/workflows/filter-lists.yml`, also runnable via `workflow_dispatch`) checks the `Last updated` date above. When the lists are 30 or more days old, `scripts/update-filter-lists.py` downloads and validates both HTTPS filter lists, records their source URLs and SHA-256 digests in `assets/filters/provenance.json`, refreshes the date, bumps the patch version as required by [AGENTS.md](AGENTS.md), and opens or updates a pull request from `chore/update-adblock-filter-lists` against `main` using the scoped workflow `GITHUB_TOKEN` (workflow actions are pinned to immutable commit SHAs). Any failed download or validation leaves every file unchanged.

Run the updater locally with:

```bash
python3 scripts/update-filter-lists.py --force --skip-version-bump  # refresh lists/date only
python3 scripts/update-filter-lists.py --check                     # exit 0 when fresh
python3 -m unittest discover -s scripts -p 'test_update_filter_lists.py'
```

Runtime in-app filter-list auto-update is future work and is not implemented yet; until then, refresh the vendored lists through the monthly PR flow or the local script above.
