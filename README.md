# Kasumi Browser

A low-memory, daily-driver desktop browser written in Rust and powered by CEF (`tauri-apps/cef-rs`). All browser chrome is native (`winit` + `wgpu` + `egui`); pages render in native child views with no WebUI, OSR, or second renderer.

Repository: [github.com/c4bo3l/kasumi-browser](https://github.com/c4bo3l/kasumi-browser) · [Release notes](RELEASE_NOTES.md) · [PR checks](https://github.com/c4bo3l/kasumi-browser/actions/workflows/pr.yml)

Current version: **0.21.0**. Version bumps land in release PRs and become official at merge, as required by [AGENTS.md](AGENTS.md).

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
- **Workspace-coloured UI:** the active workspace colour tints the whole native chrome palette and never touches page content. OS light/dark is only used once at startup to pick the default palette polarity (no live OS theme tracking).
- **Bottom DevTools HUD:** `F12`, the rail, the tab menu, and the command palette open Chromium DevTools in a closable, detachable, resizable bottom panel; on macOS CEF's Chrome-style DevTools window is docked as a child window beneath the HUD while the page shrinks above it, and popping out reopens it in a 960x720 window (other platforms open DevTools in its own window).
- **Native printing:** `Cmd/Ctrl+P` and the command palette print the active tab. macOS and Windows use CEF's platform dialog; Linux uses Kasumi's native print panel and spools CEF's PDF through CUPS.

### Find in page

- `Cmd/Ctrl+F` opens a native find bar with match count, previous/next navigation, and close.
- Native CEF find remains authoritative for substring match counts and ordinals; a bounded renderer bridge supplies rich snippet results.
- Snippet results show surrounding text with bold/coloured matches, heading breadcrumbs, hover previews, and click-to-jump navigation.
- Regex, whole-word, and multi-term modes, with inline invalid-regex feedback and per-term colour highlighting.
- `This tab` and `All tabs` scopes, grouped cross-tab results with favicon/title/count metadata, and wake-and-search replay for hibernated tabs.
- Copy matching lines, sentences, or hrefs, and optionally filter results by their source text.

### Workspaces, commands, and settings

- **Workspaces:** each workspace owns its pinned and regular tabs, selected tab, and default flag. Switch workspaces from the top HUD dropdown with inline creation, choose a default startup space, and create, rename, or delete spaces. Deleting a workspace moves its tabs and archives its bookmark folder.
- **Command palette:** `Cmd/Ctrl+K` searches tabs, bookmarks, and native actions, including portable exports, and resolves addresses or searches; `Cmd/Ctrl+L` opens it seeded with the active URL. It offers explicit open/search in this tab or a new tab, workspace labels, Material Symbols icons, keyboard selection, immediate focus, and click-outside dismissal.
- **Native Settings dialog:** a centered modal Settings card in the shared transparent overlay with General, Workspaces, and Import / Export tabs. Preferences and workspace appearance/name edits autosave without a Save button; Done, Escape, or clicking outside dismisses the dialog.
- **macOS app menu:** New Tab, New Incognito Window, Close Tab, Downloads, Bookmarks, History, Print, Settings, and Quit. Bookmarks and History mirror their native keyboard shortcuts.

### Privacy, performance, and web platform

- **Incognito:** a reserved private workspace with a lazily created ephemeral CEF request context. Private tabs never write history, session, bookmarks, downloads, or site permissions to SQLite.
- **Aggressive tab hibernation:** idle tabs are fully closed at the CEF `BrowserHost` level, with a configurable timeout, shortened timeout under high RAM pressure, and immediate hibernation of background tabs under critical pressure. Restored sessions reopen only the active tab live.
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
- **Download notifications:** transparent native toasts announce completed or failed transfers without blocking page input.
- **Bookmark manager:** search by title, URL, or folder; edit titles and URLs; move between workspace-named folders; delete bookmarks; and toggle the current page with the rail/palette star. Bookmarks remain globally visible across workspaces.

### Packaging and developer workflow

- **Native app icons** for macOS, Windows, and Linux, with the bundled macOS app resolving the icon in Finder and the Dock.
- **Sandboxed CEF engine:** CEF's sandbox is enabled on every target (`Settings.no_sandbox = 0`) with no sandbox-disabling switches. On macOS, helper processes initialize `libcef_sandbox.dylib` before loading the CEF framework, and the bundle is signed inside-out with per-role entitlements and strict verification. On Windows, the client builds as `kasumi-browser.dll` exporting `RunWinMain`; CEF's `bootstrap.exe` is staged as `kasumi-browser.exe`, forwards the bootstrap `sandbox_info` into both `cef::execute_process` and `cef::initialize`, and leaves `browser_subprocess_path` unset. Missing sandbox artifacts or null sandbox information log an error and exit nonzero before the UI loop with no unsandboxed fallback. The Linux `chrome-sandbox` layout remains a follow-up.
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
├── app/                    # cef::App implementation and Chromium flags
├── browser/
│   ├── client.rs           # CEF handlers (lifecycle, load, input, permissions, downloads)
│   ├── adblocker.rs        # adblock-rust request interception
│   ├── find.rs             # rich find shim, snippets, and result parser
│   ├── notifications.rs    # Web Notification API shim and native bridge
│   └── hibernation.rs      # TabManager, workspace state, RAM watchdog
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

### Runtime data and cache paths

- **Development builds** whose executable is inside the repository's `target/` directory store SQLite data in `target/kasumi_browser.db` and the CEF cache in `target/cache`.
- **Installed/copied builds**, even when run on a machine that still has the repository checkout, use a per-user data directory:
  - Windows: `%LOCALAPPDATA%\KasumiBrowser` (falling back to `%APPDATA%\KasumiBrowser`)
  - macOS: `~/Library/Application Support/KasumiBrowser`
  - Linux: `$XDG_DATA_HOME/KasumiBrowser` or `~/.local/share/KasumiBrowser`
- The CEF cache lives in `<data dir>/cache`. If the platform environment variables are missing, the app falls back to `KasumiBrowser` inside the system temporary directory.
- Fatal startup errors are written to stderr/tracing and, best effort, appended to `<data dir>/startup-fatal.log` so installed builds without a console still record fail-closed startup errors.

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
```

`windows-staging` invokes `scripts/stage-windows.sh` to stage the release directory's CEF-matching `bootstrap.exe` as `kasumi-browser.exe` (with Kasumi's icon embedded), `kasumi-browser.dll`, CEF runtime DLLs/data, locales, icon, and optional `assets/filters` (when present) into `target/windows-staging/`; staging fails closed when the release bootstrap, client DLL, Python 3, or a required CEF artifact is missing. `windows-installer` requires both staged `kasumi-browser.exe` and `kasumi-browser.dll`, passes the version from `Cargo.toml` (`-DAPPVERSION=...`) to `installer/kasumi-browser.nsi`, and writes `target/kasumi-browser-<version>-setup.exe`. The NSIS script recursively copies the staging payload unchanged, so the installer includes the bootstrap executable and client DLL as-is, and its shortcuts and Add/Remove Programs entry use the bundled Kasumi `.ico`.

The NSIS installer is Unicode, uses the 64-bit registry view, creates all-users Start Menu and Desktop shortcuts, registers a 64-bit Add/Remove Programs entry with quoted `InstallLocation`, `UninstallString`, and `QuietUninstallString` values, and includes an uninstaller. Both install and uninstall refuse to proceed while `kasumi-browser.exe` is running. The uninstaller verifies that program files were removed before deleting shortcuts or registry entries, and asks whether to also remove the current user's data directory (`%LOCALAPPDATA%\KasumiBrowser`). If uninstalling as another administrator, the user-data prompt refers to that administrator profile; end users should run the uninstaller from their own account.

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

`cargo run --release --bin bundle` is the in-repo alternative; it writes `target/bundle/kasumi-browser.app`, includes the app icon from `assets/icons/mac/kasumi-browser.icns`, copies optional `assets/filters/*.txt` into `Contents/MacOS/assets/filters` when present, sets both `CFBundleIconFile` and `CFBundleIconName`, and adds camera, microphone, screen-recording, and system-audio usage descriptions to `Info.plist`. It then signs inside-out without `--deep` (framework `Libraries` Mach-O files, framework bundle, five helpers with role entitlements, main app) and verifies the app and every helper with `codesign --verify --deep --strict`. Startup fails closed: if the framework or `libcef_sandbox.dylib` is missing/corrupt or `cef_sandbox_initialize` fails, Kasumi logs an error and exits 1 before the UI loop.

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

**Remaining sandbox platform work:** Windows sandbox support is implemented with CEF 158's bootstrap executable staged as `kasumi-browser.exe` beside `kasumi-browser.dll`, with startup fail-closed checks; its manual HITL page/WebGL/video and helper-inspection smoke remains to be recorded. Linux needs `chrome-sandbox` beside the binary with owner `root` and mode `4755` (or host support for unprivileged user namespaces). Neither platform adds a sandbox-disabling fallback; missing sandbox artifacts fail closed with a logged error.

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
cargo check --bins
cargo check --lib
cargo test --bins
cargo test --lib
cargo build --release
make bundle
codesign --verify --deep --strict target/bundle/kasumi-browser.app
# Windows cross-build and staging (from macOS/Linux/Windows):
make build-windows
make windows-staging
```

For the macOS sandbox HITL smoke, open the signed bundle and verify a page, a WebGL demo, and a video render; inspect helpers with `ps -axo pid,command | grep -E 'Helper|type='` to confirm they run sandboxed without `--no-sandbox`, `--disable-gpu-sandbox`, or `--in-process-gpu`. Removing or corrupting `libcef_sandbox.dylib` in a copied bundle must log an error and exit nonzero before the UI loop.

For the Windows sandbox HITL smoke, install the packaged build and verify a page, a WebGL demo, and a video render; inspect helper command lines (for example with Task Manager or `wmic process`/PowerShell `Get-CimInstance Win32_Process`) to confirm they contain none of `--no-sandbox`, `--disable-gpu-sandbox`, or `--in-process-gpu`, and confirm `kasumi-browser.exe` is the CEF bootstrap loading `kasumi-browser.dll`. Removing or renaming `kasumi-browser.dll` and launching must log an error and exit nonzero before the UI loop with no unsandboxed retry. Local cross-build export verification: `llvm-readobj --coff-exports target/x86_64-pc-windows-msvc/release/kasumi-browser.dll | grep RunWinMain`.

CI runs the same checks (including `cargo check --lib` and `cargo test --lib`) on macOS 15 Intel, Windows, and Linux, plus a Windows installer job that builds with the static CRT, copies `kasumi_browser_client.dll` to `kasumi-browser.dll`, runs `scripts/stage-windows.sh`, checks the staged bootstrap `kasumi-browser.exe` and `kasumi-browser.dll`, inspects the DLL for the `RunWinMain` export when a COFF export tool is available, verifies the DLL has no `VCRUNTIME` dependency, compiles the NSIS installer with `makensis`, and asserts the setup executable exists. A version-consistency step fails CI if `Cargo.toml`, `AGENTS.md`, `README.md`, `RELEASE_NOTES.md`, or the NSIS default version drift.

## Known issues

Windows and Linux native child-view, tooltip, download, bookmark, history-manager, media-permission, website-notification, find-in-page, printing, and browser-import flows still need hands-on verification. Linux printing also needs a desktop check with real CUPS destinations; it is implemented with a CEF `PrintHandler`, Kasumi's native print panel, and `lp`/`lpstat` spooling. Browser import needs confirmation against real Chrome, Edge, Firefox, and Safari profiles; Safari history is intentionally unsupported.

## Roadmap

Prioritized by dependency and user risk. P0 unblocks the security guarantees, P1 completes the daily-driver protections and requested integrations, and P2/P3 are follow-ups. See [RELEASE_NOTES.md](RELEASE_NOTES.md) for completed work and [Future development](RELEASE_NOTES.md#future-development) for deferred items.

### P0 — Trust foundation

1. **Finish the CEF sandbox rollout.** macOS is implemented: `Settings.no_sandbox = 0`, no sandbox-disabling switches, helper `libcef_sandbox.dylib` init before framework load, per-role entitlements, inside-out signing, and strict verification. Windows is implemented: `Settings.no_sandbox = 0`, the client builds as `kasumi-browser.dll` exporting `RunWinMain`, CEF's `bootstrap.exe` is staged as `kasumi-browser.exe`, the bootstrap `sandbox_info` reaches both CEF entry points, and `browser_subprocess_path` stays unset. Remaining work is the Linux `chrome-sandbox` or user-namespace layout, followed by HITL page/WebGL/video and process-inspection smoke checks per release (Windows HITL pending).
2. **Per-workspace profile isolation and a banking workspace.** Give each persistent workspace its own CEF request context (cookies, cache, storage), keep private spaces memory-only, and add a dedicated banking workspace that clears session data on exit and disables autofill, password, and payment saving.
3. **Connection safety and PQC verification.** Keep Chromium's default hybrid post-quantum TLS key exchange (X25519MLKEM768) enabled, verify negotiation on a supporting endpoint, surface HTTPS/TLS status, and enforce HTTPS-First plus certificate-error cancellation in the banking workspace. Chromium already handles mixed-content blocking and Certificate Transparency; no custom TLS stack is used for page loads.
4. **Cross-platform verification.** Hands-on verify Windows and Linux chrome, overlays, downloads, permissions, find, printing, and browser import.

### P1 — Protection and requested integrations

5. **Download quarantine and scanning.** Hold completed downloads in quarantine until an async worker returns a verdict, with scanning and blocked states in the downloads UI. Use macOS `com.apple.quarantine`, Windows Mark-of-the-Web or Defender, and optional local `clamd` on Linux.
6. **URL reputation and malicious-domain blocking.** Gate main-frame navigations with locally cached threat feeds (for example URLhaus, PhishTank, and malware host lists) as the default. Optional Google Safe Browsing or Web Risk hashed-prefix lookups use a user-supplied key or proxy, never an embedded shared key. Show an interstitial on a match instead of cancelling to `about:blank`.
7. **Chrome settings access.** Open Chromium `chrome://` settings and diagnostics pages inside Kasumi from the omnibox and command palette. Unsupported internal pages show a native explanation instead of a blank view.
8. **External app handoff.** When a page requests an external protocol such as `whatsapp:` or `msteams:`, show a native confirmation naming the target before launching the OS handler on every request. Never remember an allow, and block unsafe schemes.
9. **Clear-data controls and malware-filtering DNS.** Add per-workspace clear-data and clear-on-exit controls, plus an optional filtered DNS-over-HTTPS resolver setting where Chromium supports it (otherwise documented as OS or router configuration).
10. **Signed auto-update.** Update metadata and artifacts verified before install.

### P2 — Daily-driver polish

11. **Picture-in-picture** for video sites.
12. **Lock-down verification and security docs.** Confirm disabled Chromium autofill, password, and extension surfaces, and document the threat model, limitations, and manual checks.

### P3 — Larger bets

13. **Local AI** and **extension support** as separate efforts; extensions stay disabled in the banking workspace.

## Adblock filter lists

Built-in fallback rules work out of the box. For full coverage:

```bash
mkdir -p assets/filters
curl -Lo assets/filters/easylist.txt https://easylist.to/easylist/easylist.txt
curl -Lo assets/filters/easyprivacy.txt https://easylist.to/easylist/easyprivacy.txt
```

Filters are compiled on startup. Development builds (`cargo run`/`make dev`) read the repository's `assets/filters/` directory (with a debug-only manifest fallback), while release builds load `assets/filters/` relative to the executable only: `assets/filters` beside `kasumi-browser.exe` on Windows, and `Contents/MacOS/assets/filters` inside `KasumiBrowser.app` on macOS. `make windows-staging` and `make bundle` copy `assets/filters/*.txt` into those locations when the directory exists; copy filter files there manually for other packaging layouts. If no filter files are present, the built-in starter rules remain active.
