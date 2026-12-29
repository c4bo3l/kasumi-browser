# AGENTS.md — Master Engineering Spec & Strict Agent Rules for Kasumi Browser

> **AGENT DIRECTIVE:** This file is your single source of truth. Before writing or modifying any code, read every rule, architectural boundary, and phase requirement in this document. Do not deviate from the crate choices, threading model, or memory constraints defined below.

---

## 1. Project Identity & Core Constraints

You are building **Kasumi Browser**, a daily-driver desktop web browser written in **Rust** powered by the **Chromium Embedded Framework (CEF)** (`tauri-apps/cef-rs`).

Every single commit must honor three non-negotiable engineering goals:
1. **Ultra-Low Memory Footprint:**
   - **ZERO WebUI:** Never render browser chrome (tabs, URL bar, bookmarks, settings) using HTML/CSS/JS or a secondary CEF view. All browser UI MUST be drawn natively in Rust (`winit` + `wgpu` + `egui`) to keep shell RAM under `20 MB`.
   - **Aggressive Tab Hibernation:** Background tabs MUST be closed at the CEF `BrowserHost` level (`host.close_browser(1)`) after an idle timeout (or immediately under RAM pressure), freeing 100% of their Blink/V8 OS process memory while keeping metadata in Rust + SQLite.
   - **Process Consolidation:** Enforce `--process-per-site` and `--renderer-process-limit` via CEF CLI switches.
   - **Network-Level Ad/Tracker Blocking:** Block ad and tracker requests inside CEF's `ResourceRequestHandler` using `adblock` (`adblock-rust`) *before* Blink/V8 downloads or compiles scripts.
2. **Daily-Driver Reliability & Compatibility:**
   - Full support for modern web apps (YouTube, Google Docs, Figma, WebGL, WASM, WebRTC).
   - Crash-safe session persistence, history, and bookmarks stored in **SQLite (WAL mode)**.
   - Complete keyboard-first ergonomics (`Ctrl/Cmd+T`, `W`, `R`, `Shift+R`, `L`, `Shift+T`, `Shift+C` (copy URL), `F`, `F5` (Windows/Linux), `F12`, `Alt+H`, `Ctrl/Cmd+K`).
3. **Maximum Execution Speed:**
   - Use `mimalloc` as the `#[global_allocator]`.
   - Use **Native Child Window Embedding** (`raw-window-handle` + platform child view), NOT Off-Screen Rendering (OSR), to preserve zero-copy GPU compositing and hardware video decoding.

---

## 2. Strict AI Agent Guardrails (DO NOT VIOLATE)

### 2.1 Rust + CEF FFI & Lifecycle Rules
1. **`mimalloc` First:** `#[global_allocator] static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;` MUST live in the library crate root `src/lib.rs` (shared by the thin `src/main.rs` binary and the Windows client DLL).
2. **macOS Dynamic Library Loader:** On `#[cfg(target_os = "macos")]`, `cef::library_loader::LibraryLoader` MUST load the CEF framework at the very start of `main()` before `cef::args::Args` or `cef::execute_process()` is called. **Helper sandbox exception:** helper subprocesses (`--type=<value>`) MUST initialize `libcef_sandbox.dylib` through a fallible dlopen/dlsym wrapper before loading the CEF framework, keep the sandbox context alive through `cef::execute_process()`, and destroy it before exiting. The main process skips helper sandbox initialization, preflights the sandbox dylib before `cef::initialize()`, and loads the framework before `cef::execute_process()`. Any missing sandbox artifact or failed initialization logs an error and exits nonzero before the UI loop; never fall back to `no_sandbox = 1` or add sandbox-disabling switches.
3. **Subprocess Fork Trap:** Chromium spawns renderer, GPU, and utility subprocesses by re-executing the main binary with `--type=...`. `cef::execute_process()` MUST run before initializing `winit`, `tokio`, `wgpu`, or `rusqlite`. If `exit_code >= 0`, call `std::process::exit(exit_code)` immediately.
4. **Never Block Chromium Threads:** CEF executes callbacks on `TID_UI`, `TID_IO`, and `TID_FILE`.
   - **FORBIDDEN:** Synchronous disk I/O, SQLite queries, or `std::sync::Mutex` locks that contend across threads inside any CEF handler (`Client`, `LifeSpanHandler`, `LoadHandler`, `RequestHandler`, `ResourceRequestHandler`).
   - **REQUIRED:** Send events from CEF callbacks to the main Rust thread using lock-free `crossbeam_channel::Sender<BrowserEvent>`. Send database writes to a background worker using `tokio::sync::mpsc::UnboundedSender<DbCommand>`.
5. **No `Arc<Mutex<Browser>>` Shared Across FFI:** Store `cef::Browser` handles exclusively on the main UI thread inside `TabManager`. Control them via messages/commands, never shared locks.
6. **Clean Shutdown Sequence:** Close all active `BrowserHost` instances and flush SQLite WAL before exiting the winit loop. On macOS, disable the main-thread CEF pump timer, call `cef::shutdown()` from `about_to_wait` while winit's run-loop observers are still alive, and ignore reentrant `about_to_wait` ticks raised by CEF's NSApp pump. `on_before_close` may be delivered during `cef::shutdown()`; never call CEF message-loop work or shutdown from a `window_event` handler.
7. **Windows Bootstrap DLL Entry:** The packaged Windows client builds as `kasumi-browser.dll` exporting `RunWinMain` (from `src/windows_entry.rs`); CEF's `bootstrap.exe` is staged as `kasumi-browser.exe` beside it. Forward the bootstrap-provided `sandbox_info` into both `cef::execute_process()` and `cef::initialize()`, keep `browser_subprocess_path` unset on Windows, and fail closed with a logged error and nonzero exit before the UI loop when sandbox information or artifacts are missing. Never launch the direct binary or retry unsandboxed.
8. **Linux Launch Gate, Sandbox Groundwork & X11 Backend:** On `#[cfg(target_os = "linux")]`, Linux support is not available yet. The browser main process MUST call `linux_sandbox::linux_support_gate()` after logging initialization and before the Linux sandbox preflight or `cef::initialize()`, log and persist a clear support-unavailable error naming the deferred Linux release, and exit nonzero before the UI loop; never bypass the gate or run unsandboxed. The deferred sandbox groundwork MUST stay compiled and tested for a future release: preflight sandbox readiness before `cef::initialize()` (after `cef::execute_process()`). Accept unprivileged user namespaces only on positive sysctl evidence (`user.max_user_namespaces > 0` or `kernel.unprivileged_userns_clone == 1`) with no blocker (`user.max_user_namespaces == 0`, `kernel.unprivileged_userns_clone == 0`, `kernel.apparmor_restrict_unprivileged_userns == 1`; missing/unreadable evidence is blocked). Otherwise require a regular, non-symlink `chrome-sandbox` beside the executable owned `root:root` (uid 0 and gid 0) with mode `4755`; wrong ownership or mode makes the helper unusable. If neither path is usable, log and persist a remediation error naming the helper path and blocked sysctl with `sudo chown root:root <path> && sudo chmod 4755 <path>` / enable-userns guidance, then exit nonzero before the UI loop; never retry unsandboxed. Force winit's X11 backend with `EventLoopBuilderExtX11::with_x11()` before building the event loop on Linux so Wayland sessions use XWayland (Xlib/Xcb raw handles, child views below the top HUD and right of the rail, transparent overlays above the child view); a missing `DISPLAY` event-loop build error must log and exit nonzero. `scripts/stage-linux.sh` MUST stage `chrome-sandbox` beside `kasumi-browser` as `root:root` mode `4755` and verify it with `stat` (`0:0 4755`), failing closed on missing artifacts, sudo failure, or metadata mismatch.

### 2.2 Code Quality & Rust Best Practices
- **No `.unwrap()` or `.expect()` in runtime/FFI paths:** Handle missing `Option`s or FFI errors gracefully with `tracing::warn!` / `tracing::error!`.
- **No blocking the `winit` event loop:** Pump CEF on the platform UI thread. Linux uses `cef::do_message_loop_work()` (with `external_message_pump: 1`) on `Event::AboutToWait`; macOS uses a main-thread CFRunLoop timer; Windows uses CEF's multi-threaded message loop because pumping from winit re-enters Win32 dispatch and stalls browser creation. Never spawn a separate OS thread to pump CEF UI work.
- **Keep dependencies lean:** Do not add heavy async web frameworks, ORMs, or redundant crates beyond what is specified in `Cargo.toml`.

### 2.3 Versioning Discipline (MANDATORY)
- **A version bump is released when a pull request is merged into `main`.** Do not make direct version-only commits to `main`; land changes through a pull request instead.
- Every PR that changes shipped source, docs, packaging, or CI behavior MUST include the version bump in its branch so CI validates the exact release state. The version becomes official at merge time; do not bump again after the merge.
- Update `version` in `Cargo.toml`, the `semver::Version` passed to `BundleInfo` in `src/bin/bundle.rs`, the canonical `Cargo.toml` snippet in this file, `README.md`, `RELEASE_NOTES.md`, and let `cargo check` refresh `Cargo.lock`.
- Use SemVer: patch for fixes, minor for backward-compatible features, major for breaking changes.
- The PR title and merge commit MUST mention the new version (for example, `v0.1.1: fix macOS CEF layout`).
- Documentation changes that are part of the same PR are included in the same version bump.
- Every PR MUST pass `.github/workflows/pr.yml` before merge, including the unit tests.

### 2.4 Epic Completion Gate (MANDATORY)
- When an epic finishes, run both the `bmad-review` and `security-audit` skills against the whole code base before marking the epic done.
- Review the entire code base, not only the epic diff.
- Resolve every blocking or high-severity finding, or record an explicit accepted decision in the epic's Notes or retrospective.
- Do not mark an epic done in the tracker or roadmap until both reviews run and their outcomes are recorded.

### 2.5 Ticket Branch and Commit Gate (MANDATORY)
- Work on each ticket on a new branch created from the current integration branch; keep one ticket per branch.
- Ticket work includes fixing all findings reported by the `bmad-review` and `security-audit` skills for that ticket.
- After implementation and/or fixing review findings, do not commit or push anything until the user tests the result and explicitly tells you to commit.
- Once the user approves the tested result, commit the ticket work on its branch and follow the versioning and PR rules in sections 2.3 and 2.4.

### 2.6 Process Guardrails (MANDATORY)
- **Settle semantics before approval and write them back:** Requirements negotiated during planning or mid-build (for example Shared-default opt-in workspace isolation or Banking last-tab close semantics) MUST be written back into the owning epic/story/requirement text in the same batch, with an ADR for any reversed assumption.
- **Scope HITL-discovered fixes:** A fix discovered during user testing MUST land on its own ticket/branch or be recorded explicitly in the plan-change log; never commit unrelated incidental fixes silently on another ticket.
- **Name the evidence level:** Before closing an isolation, persistence, security, or cleanup gate, state the required evidence level for the specific claim and record it. Real-CEF/runtime probes or recorded manual checklist results are required for runtime behavior claims; synthetic, fake-backed, or source-string tests alone MUST NOT be recorded as runtime verification. Unrun checks stay explicitly unrun/owner-required.
- **Rerun the whole-codebase gate after remediation:** After remediation commits, rerun the whole-codebase `bmad-review` + `security-audit` gate and record source-only versus runtime-validated outcomes; never fabricate validation for items the environment cannot observe.

---

## 3. Canonical `Cargo.toml`

Use these exact crate versions and release profile settings:

```toml
[package]
name = "kasumi-browser"
version = "0.26.11"
edition = "2021"

[lib]
name = "kasumi_browser_client"
crate-type = ["cdylib", "rlib"]

[dependencies]
# CEF safe bindings (v158.x; auto-fetches matching CEF binary if CEF_PATH is unset)
cef = "158.1.1"

# Low-fragmentation global allocator
mimalloc = { version = "0.1", default-features = false }

# Native windowing & GPU-accelerated Rust browser chrome
winit = "0.30"
raw-window-handle = "0.6"
egui = { version = "0.38", features = ["default_fonts"] }
egui-wgpu = "0.38"
egui-winit = "0.38"
# Material Symbols icon font, pinned to the egui 0.38-compatible release.
egui_material_icons = "0.10"
wgpu = "30"

# System RAM pressure monitoring for aggressive tab hibernation
sysinfo = "0.40"

# Brave's native Rust ad & tracker blocking engine (v0.14.x)
adblock = { version = "0.14", default-features = false, features = ["embedded-domain-resolver"] }

# Async storage worker & crash-safe SQLite persistence
tokio = { version = "1", features = ["rt-multi-thread", "sync", "time", "fs"] }
rusqlite = { version = "0.44", features = ["bundled"] }
serde = { version = "1", features = ["derive"] }
serde_json = "1"
url = "2"

# Lock-free FFI -> UI event bridge & structured logging
crossbeam-channel = "0.5"
tracing = "0.1"
tracing-subscriber = "0.3"

# Blocking executor for wgpu adapter/device requests
pollster = "1"

# Platform-specific child window positioning (HWND / NSView / X11)
[target.'cfg(windows)'.dependencies]
windows-sys = { version = "0.101", features = ["Win32_Foundation", "Win32_Graphics_Gdi", "Win32_UI_WindowsAndMessaging"] }

[target.'cfg(target_os = "macos")'.dependencies]
objc2 = "0.6"
# NSEvent's local monitor lets shell shortcuts work even when the CEF child
# view has keyboard focus; NSMenu/NSMenuItem build the native File menu;
# block2 is required by the Objective-C block API.
objc2-app-kit = { version = "0.3", default-features = false, features = ["NSView", "NSWindow", "NSEvent", "NSMenu", "NSMenuItem", "NSResponder", "NSApplication", "block2"] }
objc2-foundation = { version = "0.3", features = ["NSGeometry"] }
block2 = "0.6"

[target.'cfg(target_os = "linux")'.dependencies]
x11rb = "0.14"

# Windows 10 WARP keeps reading CPU descriptors after CopyDescriptors; this
# vendored patch gives every DX12 bind group its own CPU descriptor heap.
[patch.crates-io]
wgpu-hal = { path = "vendor/wgpu-hal" }

[profile.release]
lto = "thin"
codegen-units = 1
strip = true
```

---

## 4. Repository Architecture

```text
kasumi-browser/
├── AGENTS.md                     # This specification & rulebook
├── Cargo.toml
├── assets/
│   └── filters/                  # EasyList / EasyPrivacy filter files (or fallback starter rules)
├── vendor/
│   └── wgpu-hal/                 # Patched DX12 bind-group descriptor ownership for Windows 10 WARP
└── src/
    ├── lib.rs                    # MiMalloc, runtime run(), CEF execute_process(), initialize(), winit loop, shutdown()
    ├── linux_sandbox.rs          # Linux launch gate plus deferred userns/helper sandbox readiness preflight and remediation
    ├── main.rs                   # Thin binary entry calling kasumi_browser_client::run(null)
    ├── windows_entry.rs          # Windows-only RunWinMain export forwarding bootstrap sandbox_info
    ├── config.rs                 # Constants & user config (RAM thresholds, idle timeouts, search URL)
    ├── events.rs                 # BrowserEvent (CEF -> UI) & UiAction (UI -> TabManager) enums
    ├── app/
    │   ├── mod.rs                # KasumiBrowserApp (cef::App implementation)
    │   └── flags.rs              # Memory-saving & de-bloated Chromium CLI switches
    ├── browser/
    │   ├── mod.rs
    │   ├── client.rs             # TabClient (LifeSpanHandler, LoadHandler, DisplayHandler, RequestHandler)
    │   ├── adblocker.rs          # Arc<adblock::Engine> wrapper & ResourceRequestHandler
    │   ├── notifications.rs      # Web Notification API renderer shim & native bridge
    │   ├── workspace_context.rs  # Workspace request-context buckets, cache dirs & isolation helpers
    │   └── hibernation.rs        # TabManager, TabState machine, sysinfo RAM watchdog
    ├── storage/
    │   ├── mod.rs
    │   ├── schema.sql            # SQLite WAL schema (history, bookmarks, session_tabs)
    │   └── db.rs                 # Background Tokio/SQLite worker & fast omnibox prefix search
    └── ui/
        ├── mod.rs
        ├── platform_view.rs      # Cross-platform child window show/hide/resize (Windows/macOS/Linux)
        └── chrome.rs             # egui + wgpu top bar (tabs, nav buttons, omnibox, RAM & adblock badges)
```

---

## 5. Detailed Subsystem Specifications

### 5.1 Chromium Memory & Bloat Switches (`src/app/flags.rs`)
In `App::on_before_command_line_processing`, verify `process_type` is empty/`None` (main browser process only), then inject:
- **Sandbox (INV-1):** `apply_sandbox_settings` sets `Settings.no_sandbox = 0` on every platform. Never add `no-sandbox`, `disable-gpu-sandbox`, or `in-process-gpu` switches, and never retry unsandboxed. Linux support is not available yet: `linux_sandbox::linux_support_gate()` stops every Linux browser-main launch after logging setup with a logged and persisted support-unavailable error before `cef::initialize()`; never bypass the gate. The deferred Linux groundwork runs the `linux_sandbox` preflight before `cef::initialize` and forces winit's X11/XWayland backend; packaged Linux staging enforces a `root:root` mode-`4755` `chrome-sandbox` beside `kasumi-browser`.
- **PQC & connection safety (INV-7, INV-9, INV-10):** keep Chromium's hybrid post-quantum TLS key exchange enabled in every shipped build; never ship switches, values, or features that disable it (such as `post-quantum`, `mlkem`, `kyber`, or `ssl-version-max`). Native chrome shows HTTPS and TLS connection status and names displayed or ran insecure mixed content in the connection tooltip when CEF reports it. Banking connection policy lives in `src/browser/hibernation/banking.rs` with the CEF request handler as a thin adapter; Banking blocked/upgraded navigation logs contain only tab id, scheme, host, and reason, other Banking URL logs omit path/query/fragment/port/userinfo, and Banking certificate-error toasts are one-per-navigation and shown only in the active Banking workspace (no subresource top-level toast). Banking cancels plain-HTTP main-frame GET navigations and reloads HTTPS (stripping only `:80`), blocks non-GET plain-HTTP navigations, missing requests/URLs, unapproved or malformed schemes, and `view-source:` over HTTP, caps consecutive upgrades at three per tab with an error toast reset only on a committed HTTPS `AddressChange`, recovers missing browser/frame upgrades with an HTTPS spawn, normalizes Banking spawn URLs to HTTPS before context acquisition/pending-check/tab URL/CEF creation with invalid spawns failing closed without requeue loops, and cancels certificate errors before credentials can load; normal-workspace navigation and certificate handling stay unchanged.
- **Process Consolidation:**
  - `process-per-site` (shares 1 V8/Blink renderer process across tabs from the same domain)
  - `renderer-process-limit=6` (hard cap on concurrent renderer processes)
- **Telemetry & Service Removal:**
  - `disable-background-networking`
  - `disable-component-update`
  - `disable-domain-reliability`
  - `disable-sync`
  - `disable-speech-api`
  - `disable-breakpad`
  - `disable-features=Translate,OptimizationHints,MediaRouter,CalculateNativeWinOcclusion`
- **Cache Tuning:**
  - `blink-settings=decodedImageCacheLimitMB=32`

### 5.2 Tab Lifecycle & Hibernation State Machine (`src/browser/hibernation.rs`)
Every tab is tracked in `TabManager` with:
```rust
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TabState {
    Active,
    Background { since: std::time::Instant },
    Hibernated,
}

pub struct Tab {
    pub id: u64,
    pub url: String,
    pub title: String,
    pub is_loading: bool,
    pub can_go_back: bool,
    pub can_go_forward: bool,
    pub blocked_requests: u32,
    pub state: TabState,
    pub browser: Option<cef::Browser>,
}
```
- **Watchdog Rules (`tick()` called every 1s, RAM polled every 5s via `sysinfo::System`):**
  - Default idle timeout: `600` seconds (`10` minutes).
  - High memory pressure threshold: `ram_used / ram_total >= 0.80` -> shrink idle timeout to `30` seconds.
  - Critical memory pressure threshold: `ram_used / ram_total >= 0.90` -> hibernate ALL `Background` tabs immediately regardless of idle duration.
  - **Hibernation Execution:**
    1. Never hibernate `active_tab_id`.
    2. Queue session snapshot to SQLite (`DbCommand::SaveSession`).
    3. Take `tab.browser.take()`, call `host.close_browser(1)`, set `tab.state = TabState::Hibernated`, and reset `tab.blocked_requests = 0`.
  - **Waking Execution (`focus_tab(id)`):**
    1. Hide old active tab's native child window and set its state to `TabState::Background { since: Instant::now() }`.
    2. If target tab is `TabState::Hibernated`, transition to `TabState::Active` and call `browser_host_create_browser` with `tab.url` and parent window handle.
    3. If target tab already has a live `cef::Browser`, show and resize its native child window.

### 5.3 Network-Level Adblocker (`src/browser/adblocker.rs`)
- **Note on `adblock` v0.14 thread safety:** `adblock::Engine` is `Send + Sync` when the `single-thread` cargo feature is NOT enabled (which is configured in `Cargo.toml` above). Wrap it in `Arc<adblock::Engine>` so CEF's `TID_IO` thread can query it concurrently without locks.
- Load filter rules from `assets/filters/easylist.txt` and `assets/filters/easyprivacy.txt` if present on disk; otherwise initialize with a built-in starter filter set covering major ad/tracker networks (`doubleclick.net`, `googlesyndication.com`, `google-analytics.com`, `facebook.com/tr`, `adnxs.com`, `criteo.com`, `taboola.com`, `outbrain.com`, etc.) so blocking works out-of-the-box on first run.
- Inside `ResourceRequestHandler::on_before_resource_load`:
  1. Extract `url`, `first_party_url` (from `frame.url()`), and map `cef::ResourceType` to `adblock::request::Request`'s resource type string (`"script"`, `"image"`, `"stylesheet"`, `"xmlhttprequest"`, `"sub_frame"`, `"media"`, `"font"`, `"other"`).
  2. Call `engine.check_network_request(&req)`.
  3. If `result.matched == true`: emit `BrowserEvent::RequestBlocked { tab_id }` over the crossbeam channel and return `cef::ReturnValue::CANCEL`.

### 5.4 Native UI Chrome & Child Viewport (`src/ui/`)
- **Layout Geometry (logical points / DIPs):**
  - Default rail: expanded at `RAIL_WIDTH_EXPANDED = 208.0` px, full window height, with the sidebar toggle in its top header aligned to `TOP_HUD_HEIGHT = 44.0` px.
  - Collapsed rail: `RAIL_WIDTH_COLLAPSED = 44.0` px favicon-only strip with clickable tab icons, active-tab indicator, and the sidebar toggle at the top.
  - Command palette: `COMMAND_PALETTE_WIDTH = 560.0` px, top offset `72.0` px.
  - Top HUD: `TOP_HUD_HEIGHT = 44.0` px spanning the content area right of the rail.
  - Docked DevTools HUD: `DEVTOOLS_DEFAULT_HEIGHT = 320.0` px panel (including `DEVTOOLS_HEADER_HEIGHT = 32.0` px header), minimum `DEVTOOLS_MIN_HEIGHT = 140.0` px, with close, pop-out, and drag resize controls; pop-out reopens DevTools at 960x720.
  - CEF Child Viewport Rect: `x = rail_width`, `y = TOP_HUD_HEIGHT`, `width = logical_window_width - rail_width`, `height = logical_window_height - TOP_HUD_HEIGHT - (devtools_open ? devtools_height : 0)`.
  - Settings dialog: native modal card centered in the shared transparent overlay window; the page stays visible behind it and preferences/workspace edits autosave.
  - macOS `NSView` frames use these logical values directly. CEF `WindowInfo.bounds` on Windows and Linux is in physical pixels, as are the Windows `HWND` and X11 APIs, so convert the logical rect with `scale_factor`.
  - While the command palette or workspace dropdown is open, show it in a transparent, always-on-top native overlay window so the page stays visible behind it; primary clicks outside the card dismiss the overlay and the browser keeps running. Rail/top HUD tooltips use a separate transparent, click-through native overlay so they render above the page beside the hovered control without blocking page input.
  - Rail and HUD icons use the Material Symbols icon font pinned to the egui 0.38-compatible release.
- **UI Elements in `egui`:**
  - **Vertical Workspace Rail:** Collapsible left rail containing only the sidebar toggle at its top and pinned/regular tabs (title, loading/hibernated badge, middle-click close, plus a hover-only × button on the row right in expanded mode and top-right in collapsed mode), with New tab after the last tab in both modes. Rail tooltips are visible in both modes, use high-contrast text, and render above the page beside the hovered row via a click-through overlay.
  - **Top HUD:** Workspace dropdown with inline normalized creation and Incognito entry, back/forward/reload controls disabled when unavailable, framed URL field with bookmark/copy actions, blocked-ads shield icon (tooltip `"{n} ads blocked"`, no numeric badge), RAM status icon (value in tooltip), and Hibernate/Downloads/Settings buttons. Workspace creation and editing show each Material workspace icon beside its label and paint colour swatches natively (with a check mark on the selection).
  - **Workspace-coloured theme:** the active workspace colour tints the entire native chrome palette; there is no live OS theme awareness. OS light/dark is read once at startup only to choose the default light or dark palette polarity.
  - **Docked DevTools HUD:** Bottom panel with resize handle, close, and pop-out; macOS docks CEF's Chrome-style DevTools NSWindow as a child window below the reserved header while the page shrinks above the panel (other platforms open DevTools in its own window).
  - **Settings dialog:** Centered modal card in the shared transparent overlay with General, Workspaces, and Import / Export tabs, Done/Escape/outside-click dismissal; preferences (including the workspace storage default and per-workspace storage overrides) emit `ApplyPreferences` immediately and workspace edits emit `UpdateWorkspace` on blur/Enter/leave or immediately for icon/accent, with no Save button. Workspace storage policy is Shared by default; each normal workspace may Follow default, Shared, or Isolated, and changes apply only to browsers spawned afterward (live tabs keep their current CEF request context). Private spaces always stay ephemeral.
  - **Workspace request-context profile paths:** CEF's profile root (`CefSettings.root_cache_path`/`cache_path`) and every persistent workspace profile derive from one `<data_dir>/cache` helper; Shared, Isolated, and Banking profiles are explicit direct children `cache/shared`, `cache/workspace-<id>`, and `cache/bank`, with helper files dot-prefixed (`.workspace-id-high-water`, `.bank-cleanup-failure.txt`). Legacy `<data_dir>/cache/workspaces` residue is migrated/quarantined before `cef::initialize`; migration or startup hygiene failures log and fail closed, refusing persistent/Banking spawns while keeping private contexts allowed.
  - **Banking workspace type:** a reserved built-in `bank` workspace (not a storage-mode option for normal workspaces) opened from the workspace dropdown or command palette with an account-balance glyph/badge, never persisted in the app SQLite database (Banking workspaces, session tabs, history, bookmarks, downloads, and site-permission decisions are app-database memory-only; its dedicated Chromium profile is removed on close/exit), excluded from Settings, and removed when its last tab closes or Kasumi exits. It uses a dedicated root-bound `0700` isolated request context profile at `<data_dir>/cache/bank`; `on_request_context_initialized` on CEF's UI thread applies credential lock-down (`credentials_enable_service`, `autofill.profile_enabled`, `autofill.credit_card_enabled` required false; `credentials_enable_autosignin` and `credentials_enable_passkeys` best-effort false) and spawns wait until that succeeds (missing/failed required prefs log, toast once, refuse spawn, and stay retryable). Closing the last Banking tab or exiting asynchronously clears connections, HTTP cache, HTTP auth credentials, certificate exceptions, cookies, and flushes the store via CEF callbacks before releasing the context and removing the `bank` cache directory; failures log, show one deduped native error toast, retry with backoff, stay fail-closed, and exit failures persist a next-launch report and exit nonzero. Startup purges stale `bank` residue before any Banking spawn and fails closed on purge/symlink errors; every teardown path waits bounded for pending Banking cleanup and no other workspace's data is cleared. Banking connection gating fails closed before credentials load: main-frame plain-HTTP GET navigations are cancelled and reloaded over HTTPS (stripping only `:80`); non-GET plain-HTTP navigations, missing requests/URLs, unapproved or malformed schemes, and `view-source:` over HTTP are blocked with a Banking error toast; approved Banking internal schemes are exact ASCII-case-insensitive `about:blank`, parseable `chrome-devtools:`/`devtools:`, and `view-source:` over an independently parsed HTTPS URL; consecutive upgrades cap at three per tab with a deduped Banking error toast and reset only on a committed HTTPS `AddressChange`; missing browser/main-frame upgrades release unusable handles/tracking and queue an HTTPS spawn that counts toward the same cap; Banking spawn URLs are normalized to HTTPS before Bank-context acquisition, pending-check/tab-URL updates, and CEF creation, while invalid Banking spawns drop their queued entry/pending check and fail closed with a log and deduped Banking error toast (no requeue loop). Normal-workspace navigations and certificate handling stay unchanged.
  - **Floating Command Palette:** `Cmd/Ctrl+K` or `Cmd/Ctrl+L` opens a centered command bar in a transparent overlay window with tab search, address/search resolution, keyboard selection (`↑`/`↓`, `Enter`, `Esc`), quick actions, immediate input focus, and click-outside dismissal.
  - **Website Notifications:** The Web Notification API permission prompt uses the shared native modal surface. Notifications render in a small always-on-top clickable window so activating a card focuses the source tab and dispatches `click`, while dismissal dispatches `close`. Incognito decisions stay in memory; normal-space decisions persist in `site_permissions`.
  - **Omnibox Resolution:**
    - If input parses via `url::Url::parse` -> navigate directly.
    - Else if input has no spaces and contains `.` (e.g., `github.com/rust-lang`) -> prepend `https://` and navigate.
    - Else -> URL-encode query and navigate to `https://duckduckgo.com/?q={query}`.

### 5.5 SQLite Persistence (`src/storage/schema.sql` & `db.rs`)
Initialize SQLite on a dedicated background thread with:
```sql
PRAGMA journal_mode = WAL;
PRAGMA synchronous = NORMAL;
PRAGMA temp_store = MEMORY;
PRAGMA mmap_size = 67108864;

CREATE TABLE IF NOT EXISTS history (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    url TEXT NOT NULL UNIQUE,
    title TEXT NOT NULL DEFAULT '',
    visit_count INTEGER NOT NULL DEFAULT 1,
    last_visited INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_history_last_visited ON history(last_visited DESC);

CREATE TABLE IF NOT EXISTS bookmarks (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    url TEXT NOT NULL UNIQUE,
    title TEXT NOT NULL DEFAULT '',
    folder TEXT NOT NULL DEFAULT 'Toolbar',
    created_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS session_tabs (
    tab_index INTEGER PRIMARY KEY,
    url TEXT NOT NULL,
    title TEXT NOT NULL DEFAULT '',
    is_active INTEGER NOT NULL DEFAULT 0,
    is_hibernated INTEGER NOT NULL DEFAULT 0
);
```

---

## 6. Phased Execution Plan (Follow Sequentially)

Complete one phase at a time. Run `cargo check` after every phase and resolve all compiler warnings/errors before moving to the next phase.

- **Phase 1: Core Skeleton, `mimalloc`, & CEF Subprocess Entry**
  - Create `Cargo.toml`, `src/config.rs`, `src/events.rs`, `src/app/flags.rs`, `src/app/mod.rs`, and `src/main.rs`.
  - Ensure `cef::execute_process()` runs first and `cef::initialize()` succeeds with the platform message-loop settings: external pump on macOS/Linux, CEF multi-threaded message loop on Windows.
- **Phase 2: `winit` + `wgpu` + `egui` Shell & Native Child Window Embedding**
  - Implement `src/ui/platform_view.rs` (`show_view`, `hide_view`, `resize_view` for Windows `HWND`, macOS `NSView`, and Linux `X11`).
  - Implement `src/ui/chrome.rs` rendering the tab bar and omnibox in the top `76px`, and embed the active CEF browser below `y = 76px`.
- **Phase 3: `TabClient` Handlers & Tab Hibernation Engine**
  - Implement `LifeSpanHandler`, `LoadHandler`, and `DisplayHandler` in `src/browser/client.rs`.
  - Implement `TabManager` and the `sysinfo` RAM watchdog in `src/browser/hibernation.rs`.
  - Wire tab creation, switching, closing, hibernation (`Alt+H`), and waking on click.
- **Phase 4: `adblock-rust` Request Interception**
  - Implement `src/browser/adblocker.rs` and attach `RequestHandler` -> `ResourceRequestHandler` to `TabClient`.
  - Display live blocked request count per tab in the omnibox shield badge.
- **Phase 5: Async SQLite Persistence & Keyboard Shortcuts**
  - Implement `src/storage/schema.sql` and `src/storage/db.rs`.
  - Record visited URLs on navigation commit, restore open tabs on startup (spawning only the active tab live and loading all other restored tabs directly into `TabState::Hibernated` to guarantee instant, low-RAM startup!), and wire keyboard shortcuts (`Ctrl/Cmd+T`, `W`, `L`, `Shift+T`, `F12`, `Alt+H`).
- **Phase 6: Build Verification & Packaging**
  - Run `cargo build --release` and fix any platform-specific build/linker issues.
  - Document exact launch instructions in `README.md` (including `bundle-cef-app` for macOS).
  - Document release code-signing and notarization steps for macOS and Authenticode signing for Windows.
- **Phase 7: Documentation, Versioning & Publishing**
  - Keep `README.md` current with completed work, release signing steps, and future development items.
  - Bump the version for every batch of changes and publish the verified source to the public GitHub repository.