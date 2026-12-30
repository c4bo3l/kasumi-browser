//! Tab lifecycle state machine and RAM-pressure-based hibernation engine.
//!
//! Enforces:
//! - Default idle timeout: 600s (10 min).
//! - High RAM pressure (>= 80%): 30s idle timeout.
//! - Critical RAM pressure (>= 90%): hibernate ALL background tabs immediately.
//! - Never hibernate the active tab.

#![allow(dead_code)]

pub(crate) mod banking;
#[cfg(test)]
pub(crate) mod test_support;
mod workspace_state;

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use cef::rc::Rc;
use cef::{
    wrap_completion_callback, wrap_delete_cookies_callback, CefString, CompletionCallback,
    ContentSettingTypes, ContentSettingValues, CookieManager, DeleteCookiesCallback,
    ImplBeforeDownloadCallback, ImplBrowser, ImplBrowserHost, ImplCompletionCallback,
    ImplCookieManager, ImplDeleteCookiesCallback, ImplDownloadItemCallback, ImplFrame,
    ImplPrintDialogCallback, ImplPrintJobCallback, ImplRequestContext, ImplUrlrequest,
    RequestContextHandler, WrapCompletionCallback, WrapDeleteCookiesCallback,
};
use crossbeam_channel::{Receiver, Sender};
use sysinfo::{ProcessesToUpdate, System};

use self::banking::{
    is_https_navigation_url, normalize_banking_https_target, normalize_banking_spawn_url,
    retarget_pending_http_target, MAX_BANKING_HTTPS_UPGRADE_ATTEMPTS,
};
use crate::browser::chrome_pages;
use crate::browser::download_scan::{
    self, DownloadScanOutcome, DownloadScanPolicy, DownloadScanWorker, ScanJob,
};
use crate::browser::favicon::create_favicon_download_callback;
use crate::browser::find;
use crate::browser::parallel_download::{
    self, part_path_for_id, safe_file_name, DownloadWriter, SegmentRange,
};
use crate::browser::reputation::{self, ReputationWorker, ThreatFeedEntry};
use crate::browser::workspace_context::{
    bank_clear_retry_delay, BankCleanupCoordinator, BankClearBackend, BankClearStep, ContextBucket,
    ContextCache, ContextSpec,
};
use crate::browser::{adblocker, client, display_capture, print, workspace_context};
use crate::config::{
    default_download_directory, BrowserPreferences, Workspace, WorkspaceColor, WorkspaceIcon,
    WorkspaceStartupBehavior, WorkspaceStorageMode, DEVTOOLS_DEFAULT_HEIGHT,
    PARALLEL_DOWNLOAD_SEGMENTS, RAM_CHECK_INTERVAL, RAM_CRITICAL_PRESSURE_THRESHOLD,
    RAM_HIGH_PRESSURE_THRESHOLD, TAB_IDLE_TIMEOUT_PRESSURE, TAB_WATCHDOG_TICK_INTERVAL,
};
use crate::events::{
    normalize_permission_origin, sanitize_chrome_text, BrowserEvent, BrowserEventSender,
    BrowserShortcut, ConnectionSecurity, DownloadEngine, DownloadInfo, DownloadNotification,
    DownloadNotificationKind, DownloadState, FindOptions, FindSnippet, MediaAccessPermissions,
    MediaPermissionCallback, ParallelDownloadEvent, PrintOptions, QueuedBrowserEvent,
    ReputationCheckCallback, ReputationVerdict, UiAction, WebNotification,
};

/// Sanitize and bound page-controlled console payload text before it is
/// stored in native chrome state or rendered.
fn sanitize_bounded_text(value: &str, max_chars: usize) -> String {
    sanitize_chrome_text(value)
        .chars()
        .take(max_chars)
        .collect()
}

/// Cancel any already-started requests in a partially scheduled batch. Keeps
/// the cleanup order identical for fresh and resumed segmented downloads and
/// lets tests verify cancellation without constructing CEF handles.
/// Start a batch of parallel segment requests. Every item is attempted in
/// order; if any request could not be scheduled, every already-started request
/// is cancelled before returning `None` so a partial batch never leaks. Shared
/// by fresh and resumed segmented downloads and exercised directly by tests.
fn schedule_segment_batch<T>(
    items: &[(u8, SegmentRange)],
    mut start: impl FnMut(u8, SegmentRange) -> Option<T>,
    mut cancel: impl FnMut(T),
) -> Option<Vec<Option<T>>> {
    let mut requests = Vec::with_capacity(items.len());
    let mut start_failed = false;
    for (index, range) in items {
        let request = start(*index, *range);
        if request.is_none() {
            start_failed = true;
        }
        requests.push(request);
    }
    if start_failed {
        cancel_scheduled_requests(requests.into_iter(), |request| cancel(request));
        None
    } else {
        Some(requests)
    }
}

fn cancel_scheduled_requests<T, I>(requests: I, mut cancel: impl FnMut(T))
where
    I: IntoIterator<Item = Option<T>>,
{
    for request in requests.into_iter().flatten() {
        cancel(request);
    }
}
use crate::storage::db::{
    BookmarkItem, HistoryItem, SessionTabSnapshot, SitePermission, StorageHandle,
};
use crate::storage::export::export_data;
use crate::storage::import::{read_profile, BrowserProfile, ImportReport, ImportedBrowserData};
use crate::ui::chrome::{
    BookmarkInfo, ChromeState, DisplayMediaPicker, Favicon, InterstitialKind, InterstitialState,
    PermissionPrompt, PermissionPromptKind, PrintDialogState, TabDisplayState, TabInfo, ToastKind,
    WorkspaceInfo,
};
use crate::ui::platform_view::{self, ContentRect};

/// Derive the conventional favicon URL from a page URL. This is the fallback
/// when CEF does not report icon links (some sites only provide them after
/// async hydration, and restored tabs may never fire the callback).
fn fallback_favicon_url(page_url: &str) -> Option<String> {
    let page = page_url.strip_prefix("view-source:").unwrap_or(page_url);
    let parsed = url::Url::parse(page).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    let origin = parsed.origin().ascii_serialization();
    if origin == "null" || origin.is_empty() {
        return None;
    }
    Some(format!("{origin}/favicon.ico"))
}

/// Prefer a real favicon over Apple touch and oversized decorative icons, all
/// of which CEF may report in the same `on_favicon_urlchange` batch.
fn preferred_favicon_url(urls: &[String]) -> Option<String> {
    let mut best: Option<(i32, usize, String)> = None;
    for (index, url) in urls.iter().enumerate() {
        let lower = url.to_ascii_lowercase();
        let score = if lower.contains("/favicon.ico") || lower.ends_with("/favicon.ico") {
            1000
        } else if lower.contains("favicon") {
            900
        } else if lower.contains(".ico") {
            800
        } else if lower.contains("apple-touch-icon") {
            200
        } else {
            100
        };

        let better = best
            .as_ref()
            .map(|(best_score, best_index, _)| {
                score > *best_score || (score == *best_score && index < *best_index)
            })
            .unwrap_or(true);
        if better {
            best = Some((score, index, url.clone()));
        }
    }
    best.map(|(_, _, url)| url)
}

/// Shared-memory pressure ratio. Zero total memory is treated as no pressure.
pub fn ram_pressure(used_bytes: u64, total_bytes: u64) -> f32 {
    if total_bytes == 0 {
        0.0
    } else {
        used_bytes as f32 / total_bytes as f32
    }
}

pub fn is_critical_pressure(ratio: f32) -> bool {
    ratio >= RAM_CRITICAL_PRESSURE_THRESHOLD
}

pub fn idle_timeout_for_pressure(ratio: f32, normal_timeout: Duration) -> Duration {
    if ratio >= RAM_HIGH_PRESSURE_THRESHOLD {
        // Pressure must never make the timeout longer than the user's choice.
        TAB_IDLE_TIMEOUT_PRESSURE.min(normal_timeout)
    } else {
        normal_timeout
    }
}

/// Decide whether the omnibox should be replaced with the active tab URL.
/// Never clobber text while the user is editing.
pub fn should_sync_omnibox(
    omnibox_focused: bool,
    last_synced_tab_id: Option<u64>,
    last_synced_url: &str,
    current_tab_id: Option<u64>,
    current_url: &str,
    current_text: &str,
) -> bool {
    if omnibox_focused {
        return false;
    }
    current_tab_id.is_none()
        || last_synced_tab_id != current_tab_id
        || last_synced_url != current_url
        || current_text != current_url
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TabState {
    Active,
    Background { since: Instant },
    Hibernated,
}

/// A `BrowserClosed` event may only clear a tab's live handle when CEF
/// reports the same concrete browser id; a missing id or a stale id from an
/// older hibernated browser must never clear a newer replacement.
fn browser_identity_matches(current: Option<i32>, closed: Option<i32>) -> bool {
    matches!((current, closed), (Some(current), Some(closed)) if current == closed)
}

/// Whether a close event applies to the tab's current lifecycle state. A stale
/// close with a different id (or no id) must not discard prompts belonging to
/// a newer live browser; tabs that already hold no browser handle can safely
/// drop any leftover prompt state.
fn append_hygiene_failure(target: &mut Option<String>, message: String) {
    tracing::error!("{message}");
    match target.as_mut() {
        Some(existing) => {
            if !existing.contains(&message) {
                existing.push_str("; ");
                existing.push_str(&message);
            }
        }
        None => *target = Some(message),
    }
}

fn browser_close_applies_to_tab(current: Option<i32>, closed: Option<i32>) -> bool {
    match (current, closed) {
        (Some(current), Some(closed)) => current == closed,
        (None, _) => true,
        (Some(_), None) => false,
    }
}

/// Decide whether an asynchronous `BrowserCreated` should be installed.
/// Late creations for closed tabs, hibernated tabs, or during shutdown must be
/// closed by the UI thread instead.
fn browser_created_should_install(
    shutting_down: bool,
    tab_exists: bool,
    tab_has_browser: bool,
    tab_is_hibernated: bool,
) -> bool {
    !shutting_down && tab_exists && !tab_has_browser && !tab_is_hibernated
}

fn browser_created_spawn_matches(
    active_generation: Option<u64>,
    generation: u64,
    expected_bucket: Option<ContextBucket>,
    created_bucket: ContextBucket,
) -> bool {
    active_generation == Some(generation) && expected_bucket == Some(created_bucket)
}

/// Decide whether an in-flight `BrowserCreated` installs using the bucket
/// captured when the spawn was accepted (never the live preference bucket,
/// which may have changed during creation) and the tab's tracked bucket.
fn browser_created_installs_captured_bucket(
    tab_should_install: bool,
    active_generation: Option<u64>,
    generation: u64,
    captured_bucket: ContextBucket,
    tracked_bucket: Option<ContextBucket>,
) -> bool {
    tab_should_install
        && browser_created_spawn_matches(
            active_generation,
            generation,
            Some(captured_bucket),
            captured_bucket,
        )
        && tracked_bucket == Some(captured_bucket)
}

/// Result of the production `BrowserCreated` bookkeeping pass. The handler
/// keeps CEF handle installation/close physically separate so unit tests can
/// drive the exact generation/bucket/requeue logic without a live CEF browser.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BrowserCreatedDisposition {
    Install {
        bucket: ContextBucket,
        browser_id: i32,
    },
    Reject {
        bucket: ContextBucket,
        browser_id: i32,
    },
}

/// Metadata preserved when a tab is closed so `Cmd/Ctrl+Z` can undo the close.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClosedTab {
    pub workspace_id: u64,
    pub url: String,
    pub title: String,
    /// Position the tab occupied before it was closed.
    pub index: usize,
    /// Whether the tab belonged to the compact pinned section.
    pub pinned: bool,
}

/// Clamp a restored tab's original position to the current tab count.
pub fn restore_insert_index(original_index: usize, tab_count: usize) -> usize {
    original_index.min(tab_count)
}

/// Number of pinned tabs that remain after excluding one tab. This is the
/// boundary where a pinned tab is inserted (or where an unpinned tab lands
/// when it leaves the pinned section).
pub fn pinned_insert_index(tabs: &[Tab], workspace_id: u64, exclude_index: Option<usize>) -> usize {
    tabs.iter()
        .enumerate()
        .filter(|(index, tab)| {
            Some(*index) != exclude_index && tab.workspace_id == workspace_id && tab.pinned
        })
        .count()
}

/// Choose an insertion index that preserves the workspace-grouped,
/// pinned-before-unpinned invariant used by the tab model and native rail.
pub fn insertion_index(
    tabs: &[Tab],
    workspace_id: u64,
    requested: Option<usize>,
    pinned: bool,
) -> usize {
    let workspace_end = tabs
        .iter()
        .rposition(|tab| tab.workspace_id == workspace_id)
        .map_or(tabs.len(), |index| index + 1);
    let workspace_start = tabs
        .iter()
        .position(|tab| tab.workspace_id == workspace_id)
        .unwrap_or(workspace_end);
    let boundary = workspace_start + pinned_insert_index(tabs, workspace_id, None);
    let requested = requested.unwrap_or(workspace_end);
    if pinned {
        requested.clamp(workspace_start, boundary)
    } else {
        requested.clamp(boundary, workspace_end)
    }
}

/// Capture the metadata needed to undo a tab close. Keeping this pure makes
/// the closed-tab stack's title, index, and workspace behavior testable.
pub fn closed_tab_from(tab: &Tab, index: usize) -> ClosedTab {
    ClosedTab {
        workspace_id: tab.workspace_id,
        url: tab.url.clone(),
        title: tab.title.clone(),
        index,
        pinned: tab.pinned,
    }
}

/// CEF occasionally reports `about:blank` in `OnAfterCreated` before the
/// initial navigation commits. Reissuing the load in that case prevents a
/// newly spawned or restored browser from staying on an empty document.
pub fn is_blank_navigation_url(url: &str) -> bool {
    let url = url.trim();
    url.is_empty() || url.eq_ignore_ascii_case("about:blank")
}

pub fn needs_initial_navigation(current_url: &str, target_url: &str) -> bool {
    !is_blank_navigation_url(target_url) && is_blank_navigation_url(current_url)
}

/// Grace periods for CEF's own initial navigation before a blank frame is
/// retried. The first is short enough to feel instantaneous; later attempts
/// cover CEF dropping a retry while its render frame is still initializing.
const INITIAL_NAVIGATION_RETRY_DELAYS: [Duration; 3] = [
    Duration::from_millis(750),
    Duration::from_millis(1_500),
    Duration::from_millis(3_000),
];

/// One-shot navigation watchdog state for a freshly spawned browser.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingNavigationCheck {
    pub target_url: String,
    pub deadline: Instant,
    pub attempt: usize,
}

/// Delay before the next blank-frame retry. `None` means all retries are spent.
pub fn next_navigation_retry_delay(attempt: usize) -> Option<Duration> {
    INITIAL_NAVIGATION_RETRY_DELAYS.get(attempt).copied()
}

/// Return a refreshed security snapshot only when the observed CEF status is
/// known and differs from the stored one, so periodic content-status refresh
/// cannot blank a valid lock on a missing/transient SSL summary.
fn refreshed_connection_security(
    current: ConnectionSecurity,
    observed: ConnectionSecurity,
) -> Option<ConnectionSecurity> {
    (observed != ConnectionSecurity::Unknown && observed != current).then_some(observed)
}

/// Why a browser spawn was queued. Active-only spawns come from focusing a tab;
/// background spawns come from middle-clicking a link and must load even while
/// another tab owns the visible child view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BrowserSpawnMode {
    ActiveOnly,
    Background,
}

impl BrowserSpawnMode {
    fn allows(self, is_active: bool) -> bool {
        match self {
            Self::ActiveOnly => is_active,
            Self::Background => true,
        }
    }
}

/// Pure hibernation decision used by the watchdog. The active tab is never
/// eligible, and only idle background tabs past the timeout are hibernated.
pub fn should_hibernate_tab(
    state: &TabState,
    is_active: bool,
    now: Instant,
    idle_timeout: Duration,
) -> bool {
    if is_active {
        return false;
    }
    match state {
        TabState::Background { since } => now.saturating_duration_since(*since) >= idle_timeout,
        _ => false,
    }
}

/// CEF creates the native child window with `CreateWindowEx` on Windows and
/// X11, both of which take physical pixels. macOS `NSView` frames take logical
/// points. `WindowInfo.bounds` is only the initial size; platform view
/// positioning converts the same way so later resizes stay aligned.
fn cef_window_bounds(rect: ContentRect) -> cef::Rect {
    #[cfg(any(target_os = "windows", target_os = "linux"))]
    let (x, y, width, height) = rect.to_physical();
    #[cfg(target_os = "macos")]
    let (x, y, width, height) = (rect.x, rect.y, rect.width.max(1), rect.height.max(1));
    cef::Rect {
        x: x as i32,
        y: y as i32,
        width: width.max(1) as i32,
        height: height.max(1) as i32,
    }
}

/// How a requested DevTools browser should be hosted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DevToolsMode {
    Docked,
    Windowed,
}

/// Per-tab DevTools lifecycle state. Docked means the embedded bottom panel;
/// windowed tracks an external 960x720 DevTools window so F12 can bring it
/// forward and pop-out can safely close-then-reopen. `pending_create` holds
/// the requested mode until CEF's `DevToolsCreated` event confirms it.
#[derive(Default)]
pub struct TabDevTools {
    pub docked: bool,
    pub docked_browser: Option<cef::Browser>,
    pub windowed: bool,
    pub pending_create: Option<(DevToolsMode, Instant)>,
    pub detach_after_close: bool,
}

impl std::fmt::Debug for TabDevTools {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TabDevTools")
            .field("docked", &self.docked)
            .field("has_docked_browser", &self.docked_browser.is_some())
            .field("windowed", &self.windowed)
            .field("pending_create", &self.pending_create.map(|(mode, _)| mode))
            .field("detach_after_close", &self.detach_after_close)
            .finish()
    }
}

impl TabDevTools {
    /// Clear handles/flags while preserving the mode requested by a still
    /// in-flight creation if `keep_pending` is true.
    pub fn reset_closed(&mut self) {
        self.docked = false;
        self.docked_browser = None;
        self.windowed = false;
        self.detach_after_close = false;
    }
}

pub struct Tab {
    pub id: u64,
    pub workspace_id: u64,
    pub url: String,
    pub title: String,
    pub is_loading: bool,
    pub can_go_back: bool,
    pub can_go_forward: bool,
    pub blocked_requests: u32,
    /// This tab's own ad-blocking switch (default on). Shared lock-free with
    /// the tab's CEF request handler; effective enforcement also requires the
    /// global `TabManager::adblock_enabled` preference. Runtime-only state that
    /// survives reloads, navigations, and hibernation wake for the tab.
    pub adblock_enabled: Arc<AtomicBool>,
    pub connection_security: ConnectionSecurity,
    pub pinned: bool,
    pub state: TabState,
    pub browser: Option<cef::Browser>,
    pub favicon: Option<Favicon>,
    pub devtools: TabDevTools,
}

impl std::fmt::Debug for Tab {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tab")
            .field("id", &self.id)
            .field("workspace_id", &self.workspace_id)
            .field("url", &self.url)
            .field("title", &self.title)
            .field("is_loading", &self.is_loading)
            .field("can_go_back", &self.can_go_back)
            .field("can_go_forward", &self.can_go_forward)
            .field("blocked_requests", &self.blocked_requests)
            .field(
                "adblock_enabled",
                &self.adblock_enabled.load(Ordering::Relaxed),
            )
            .field("connection_security", &self.connection_security)
            .field("pinned", &self.pinned)
            .field("state", &self.state)
            .field("has_browser", &self.browser.is_some())
            .field("has_favicon", &self.favicon.is_some())
            .field("devtools", &self.devtools)
            .finish()
    }
}

struct ParallelSegment {
    range: SegmentRange,
    received: i64,
    complete: bool,
    request: Option<cef::Urlrequest>,
}

struct ParallelRuntime {
    tab_id: u64,
    context_bucket: Option<ContextBucket>,
    context: Option<cef::RequestContext>,
    /// URL shown in history and used by Retry.
    display_url: String,
    /// URL used by CEF URLRequests (may be the post-redirect response URL).
    request_url: String,
    final_path: PathBuf,
    part_path: PathBuf,
    /// Explicit Save-As chose this exact path and the user confirmed overwrite.
    allow_replace: bool,
    total_bytes: i64,
    ranged: bool,
    /// Incremented whenever a new batch of URLRequests starts. Late callbacks
    /// from a canceled batch carry the old generation and are discarded.
    generation: u64,
    segments: Vec<ParallelSegment>,
    probe: Option<cef::Urlrequest>,
    last_bytes: i64,
    last_speed_at: Instant,
    started_at: u64,
}

/// Intended destination and quarantine location for a download that has not
/// reached a terminal scan outcome.
#[derive(Debug, Clone, PartialEq, Eq)]
struct DownloadTarget {
    final_path: PathBuf,
    quarantine_path: PathBuf,
    allow_replace: bool,
}

/// One submitted asynchronous scan awaiting its generation-guarded verdict.
#[derive(Debug, Clone)]
struct PendingDownloadScan {
    generation: u64,
    final_path: PathBuf,
    quarantine_path: PathBuf,
    allow_replace: bool,
    cancel_token: Arc<AtomicBool>,
}

/// One unresolved native media-access prompt. The CEF callback is moved to the
/// main UI thread and kept here until Allow/Deny/dismiss removes this entry,
/// which makes every callback callable at most once.
struct PendingMediaPermission {
    tab_id: u64,
    origin: String,
    permissions: u32,
    private: bool,
    bank: bool,
    callback: MediaPermissionCallback,
    prompt_id: Option<u64>,
    /// A remembered audio grant waits briefly so a simultaneous video request
    /// can start first. Chromium's capture service rejects video when audio is
    /// already starting, but accepts audio immediately after video.
    auto_resolve: Option<(Instant, bool)>,
}

/// Let a camera request overtake a remembered microphone grant from the same
/// page load. Meet requests audio a few milliseconds before video.
const AUDIO_AUTO_RESOLVE_DELAY: Duration = Duration::from_millis(150);

impl std::fmt::Debug for PendingMediaPermission {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PendingMediaPermission")
            .field("tab_id", &self.tab_id)
            .field("origin", &self.origin)
            .field("permissions", &self.permissions)
            .field("private", &self.private)
            .field("bank", &self.bank)
            .field("prompt_id", &self.prompt_id)
            .field("auto_resolve", &self.auto_resolve)
            .finish_non_exhaustive()
    }
}

/// One unresolved native Notification API permission prompt. The renderer token
/// identifies the page promise that must be resolved after the user decides.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PendingNotificationPermission {
    tab_id: u64,
    origin: String,
    token: String,
    private: bool,
    bank: bool,
}

/// A native display picker awaiting a user choice. The renderer's pending
/// Promise is resolved by executing JavaScript back in the originating tab.
#[derive(Debug, Clone)]
struct PendingDisplayMediaPicker {
    tab_id: u64,
    picker: DisplayMediaPicker,
}

/// Origin- and time-bounded grant created only after the native picker's
/// JavaScript successfully delivered a chosen source. The small request budget
/// covers the macOS audio-to-video fallback without authorizing arbitrary later
/// desktop-capture calls.
#[derive(Debug, Clone)]
struct DesktopCaptureAuthorization {
    origin: String,
    remaining: u32,
    expires_at: Instant,
}

const DESKTOP_CAPTURE_AUTHORIZATION_TTL: Duration = Duration::from_secs(12);
const DESKTOP_CAPTURE_AUDIO_FALLBACK_TTL: Duration = Duration::from_secs(4);

impl DesktopCaptureAuthorization {
    fn new(origin: String, now: Instant) -> Self {
        Self {
            origin,
            remaining: 1,
            expires_at: now + DESKTOP_CAPTURE_AUTHORIZATION_TTL,
        }
    }

    fn new_with_audio_fallback(origin: String, now: Instant) -> Self {
        Self {
            origin,
            remaining: 2,
            expires_at: now + DESKTOP_CAPTURE_AUDIO_FALLBACK_TTL,
        }
    }
}

#[derive(Debug, Clone)]
struct PendingDisplayMediaAck {
    tab_id: u64,
    origin: String,
    device_id: String,
    audio_requested: bool,
    expires_at: Instant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PendingBrowserCreate {
    tab_id: u64,
    bucket: ContextBucket,
    since: Instant,
}

/// Consume one request from a tab's desktop-capture authorization. The origin
/// must still match both the committed document and the media request.
fn consume_desktop_capture_authorization(
    authorizations: &mut HashMap<u64, DesktopCaptureAuthorization>,
    tab_id: u64,
    request_origin: &str,
    tab_origin: &str,
    now: Instant,
) -> bool {
    let Some(authorization) = authorizations.get_mut(&tab_id) else {
        return false;
    };
    if now >= authorization.expires_at
        || authorization.origin != request_origin
        || authorization.origin != tab_origin
    {
        authorizations.remove(&tab_id);
        return false;
    }
    if authorization.remaining == 0 {
        authorizations.remove(&tab_id);
        return false;
    }
    authorization.remaining -= 1;
    if authorization.remaining == 0 {
        authorizations.remove(&tab_id);
    }
    true
}

/// Linux's unresolved native print panel. The CEF callback lives only on the
/// main UI thread and is continued or cancelled exactly once.
struct PendingPrintDialog {
    tab_id: u64,
    has_selection: bool,
    options: PrintOptions,
    callback: cef::PrintDialogCallback,
}

impl std::fmt::Debug for PendingPrintDialog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PendingPrintDialog")
            .field("tab_id", &self.tab_id)
            .field("has_selection", &self.has_selection)
            .field("options", &self.options)
            .finish_non_exhaustive()
    }
}

/// Outcome of a CUPS print job waiting to become a native toast.
#[derive(Debug, Clone)]
struct PrintJobToast {
    success: bool,
    message: String,
}

/// Outcome of a portable data export waiting to become a native toast.
#[derive(Debug, Clone)]
struct ExportToast {
    success: bool,
    message: String,
}

#[allow(unused_imports)]
use self::banking::{
    BankCleanupJob, BankContextState, BANK_CONTEXT_INIT_TIMEOUT, BANK_TRACKING_STALE_TIMEOUT,
};
/// Resolve a one-shot CEF callback on the UI thread. MediaAccess callbacks need
/// the exact requested bitmask; Chrome-runtime prompt callbacks are dismissed
/// because CEF's Accept/Deny paths unconditionally consume request callbacks.
/// Content settings are kept in sync separately. Pending entries are removed
/// before this runs, so CEF never sees the same callback twice.
fn resolve_permission_callback(callback: MediaPermissionCallback, granted: bool, permissions: u32) {
    callback.resolve(granted, permissions);
}

/// Remove a pending item and its queue position atomically. Returning the removed
/// value is what guarantees a one-shot callback cannot be resolved twice.
fn take_pending_permission<T>(
    pending: &mut HashMap<u64, T>,
    queue: &mut VecDeque<u64>,
    request_id: u64,
) -> Option<T> {
    let value = pending.remove(&request_id)?;
    queue.retain(|id| *id != request_id);
    Some(value)
}

/// A saved decision only auto-resolves when every recognized permission in the
/// request has the same answer. Mixed rules are shown to the user instead.
fn remembered_permission_decision(
    saved: &BTreeMap<(String, String), bool>,
    origin: &str,
    permissions: u32,
) -> Option<bool> {
    let kinds = MediaAccessPermissions::from_bits(permissions).kinds();
    let mut decision = None;
    for kind in kinds {
        let allowed = *saved.get(&(origin.to_string(), kind.to_string()))?;
        match decision {
            None => decision = Some(allowed),
            Some(previous) if previous != allowed => return None,
            Some(_) => {}
        }
    }
    decision
}

/// Record one explicit site-permission decision. Private decisions only touch
/// the in-memory incognito map; `storage` is deliberately not called for them.
fn record_site_permission_decision(
    saved: &mut BTreeMap<(String, String), bool>,
    private_saved: &mut BTreeMap<(String, String), bool>,
    storage: Option<&StorageHandle>,
    origin: &str,
    kind: &str,
    is_private: bool,
    granted: bool,
) {
    if kind.is_empty() || origin.is_empty() {
        return;
    }
    let target = if is_private { private_saved } else { saved };
    target.insert((origin.to_string(), kind.to_string()), granted);
    if !is_private {
        if let Some(storage) = storage {
            storage.save_site_permission(origin.to_string(), kind.to_string(), granted);
        }
    }
}

/// Record an explicit Allow/Deny decision for every recognized media bit.
fn record_media_permission(
    saved: &mut BTreeMap<(String, String), bool>,
    private_saved: &mut BTreeMap<(String, String), bool>,
    storage: Option<&StorageHandle>,
    origin: &str,
    permissions: u32,
    is_private: bool,
    granted: bool,
) {
    let kinds = MediaAccessPermissions::from_bits(permissions).kinds();
    if kinds.is_empty() || origin.is_empty() {
        return;
    }
    for kind in kinds {
        record_site_permission_decision(
            saved,
            private_saved,
            storage,
            origin,
            kind,
            is_private,
            granted,
        );
    }
}

/// Keep Chromium's own camera/microphone content settings aligned with the
/// decision Kasumi just showed. Letting Chromium auto-approve future requests
/// avoids creating a `PermissionPromptCallback` for them at all, which is the
/// only safe way to grant a content setting without risking CEF's one-shot
/// prompt callback path.
fn sync_media_content_settings(
    context: Option<&cef::RequestContext>,
    origin: &str,
    permissions: u32,
    granted: bool,
) {
    let Some(context) = context else {
        return;
    };
    if origin.is_empty() {
        return;
    }

    let value = if granted {
        ContentSettingValues::ALLOW
    } else {
        ContentSettingValues::BLOCK
    };
    let requesting_url = CefString::from(origin);
    for (bit, content_type) in [
        (
            MediaAccessPermissions::AUDIO,
            ContentSettingTypes::MEDIASTREAM_MIC,
        ),
        (
            MediaAccessPermissions::VIDEO,
            ContentSettingTypes::MEDIASTREAM_CAMERA,
        ),
    ] {
        if MediaAccessPermissions::from_bits(permissions).contains(bit) {
            context.set_content_setting(Some(&requesting_url), None, content_type, value.clone());
        }
    }
}

/// Plain-data mirror of a CEF `OnFindResult` callback.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FindResultSnapshot {
    pub count: i32,
    pub active_ordinal: i32,
    pub final_update: bool,
    /// Our monotonic request id, shared by the native and rich bridges.
    pub request_id: u64,
    /// Advanced queries must ignore in-flight CEF results from an older query.
    pub advanced: bool,
    /// A hibernated tab is queued to run this query when its browser wakes.
    pub pending: bool,
}

/// A find request that must wait until a hibernated tab's browser is recreated.
#[derive(Debug, Clone)]
struct PendingFindRequest {
    query: String,
    match_case: bool,
    options: FindOptions,
}

/// Timeout for one pending main-frame reputation check. The worker bounds
/// remote curl lookups far below this; reaching this deadline means the worker
/// stalled or its channel closed, so the pending CEF callback is canceled
/// fail-closed and the interstitial explains the timeout.
const REPUTATION_CHECK_TIMEOUT: Duration = Duration::from_secs(20);

struct PendingReputationCheck {
    tab_id: u64,
    url: String,
    generation: u64,
    callback: ReputationCheckCallback,
    created_at: Instant,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct InterstitialReturnTarget {
    url: String,
    title: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PendingChromeNavigation {
    url: String,
    key: String,
    generation: Option<u64>,
    return_target: Option<InterstitialReturnTarget>,
}

fn chrome_urls_match(left: &str, right: &str) -> bool {
    if chrome_pages::is_chrome_url(left) && chrome_pages::is_chrome_url(right) {
        match (
            chrome_pages::chrome_url_key(left),
            chrome_pages::chrome_url_key(right),
        ) {
            (Some(left_key), Some(right_key)) => left_key == right_key,
            _ => left == right,
        }
    } else {
        left == right
    }
}

pub struct TabManager {
    pub tabs: Vec<Tab>,
    pub active_tab_id: Option<u64>,
    pub workspaces: Vec<Workspace>,
    pub active_workspace_id: u64,
    /// Remembers the selected tab in each workspace so switching back restores context.
    active_tab_by_workspace: HashMap<u64, u64>,
    /// Globally visible bookmarks, grouped by workspace name in `folder`.
    pub bookmarks: Vec<BookmarkItem>,
    /// Bounded recent history snapshot mirrored from SQLite into native chrome.
    pub history: Vec<HistoryItem>,
    /// Native download snapshots mirrored from CEF into the downloads bubble.
    downloads: Vec<DownloadInfo>,
    /// Set when a genuinely new transfer starts so the shell can reveal the
    /// native downloads bubble without reopening it for restored history.
    download_bubble_requested: bool,
    /// Terminal download outcomes waiting to be shown as native notifications.
    download_notifications: Vec<DownloadNotification>,
    /// CEF item callbacks retained only on the UI thread for native controls.
    download_callbacks: HashMap<u32, cef::DownloadItemCallback>,
    /// CEF ids that Kasumi took over with the native segmented engine. Their
    /// later CEF updates are discarded so they cannot overwrite native progress.
    superseded_cef_downloads: HashSet<u32>,
    /// Live native segmented transfers, keyed by the same id shown in the UI.
    parallel_downloads: HashMap<u32, ParallelRuntime>,
    /// Downloads whose writer has been asked to finalize and whose UI row is
    /// waiting for the acknowledgement tick. Pause/resume/cancel are ignored
    /// until that outcome arrives so the state machine cannot race the rename.
    finalizing_downloads: HashSet<u32>,
    /// Destination paths reserved while their writer finalizes, so a new
    /// same-name download cannot reuse the path during the async finalize
    /// window.
    finalizing_paths: HashMap<u32, PathBuf>,
    /// Intended final destination and quarantine location for transfers that
    /// have not reached a terminal scan outcome. Final destinations stay
    /// reserved while transfers finalize and scans run.
    download_targets: HashMap<u32, DownloadTarget>,
    /// Save-As mode captured at `DownloadBefore` per download so later
    /// preference toggles cannot misroute an in-flight completion.
    download_save_as: HashMap<u32, bool>,
    /// Safe-temp sinks for downloads blocked before CEF accepted a destination;
    /// repeated superseded CEF updates schedule cleanup of any continued write.
    blocked_cef_download_paths: HashMap<u32, PathBuf>,
    /// Scan jobs awaiting `BrowserEvent::DownloadScanCompleted`, guarded by
    /// generation ids so stale verdicts are ignored.
    pending_download_scans: HashMap<u32, PendingDownloadScan>,
    next_scan_generation: u64,
    download_scan_policy: DownloadScanPolicy,
    download_scan_worker: DownloadScanWorker,
    /// Owner-only app data root used to create the quarantine directory.
    quarantine_owned_root: PathBuf,
    quarantine_root: PathBuf,
    /// Cached startup preflight failure for the quarantine root; UI paths only
    /// check this cached readiness and never create/inspect files synchronously.
    quarantine_failure: Option<String>,
    /// Background filesystem actor. CEF and winit callbacks only queue writes.
    download_writer: DownloadWriter,
    /// Monotonic token for native request batches. Stale CEF URLRequest callbacks
    /// are ignored after pause, cancel, retry, or shutdown.
    next_download_generation: u64,
    next_tab_id: u64,

    // Lock-free event channels for CEF callbacks -> UI
    event_sender: BrowserEventSender,
    event_receiver: Receiver<QueuedBrowserEvent>,
    // Sequence-ordered channel/coalesced events waiting for the next pump once
    // a pump batch reaches its per-iteration cap.
    pending_ordered_events: VecDeque<QueuedBrowserEvent>,

    // Native window embedding coordinates
    parent_window_view: *mut std::ffi::c_void,
    content_rect: ContentRect,
    devtools_rect: ContentRect,
    content_covered: bool,

    // System resource watchdog
    sys: Option<System>,
    last_ram_check: Instant,
    last_tick: Instant,
    pub ram_used_bytes: u64,
    pub ram_total_bytes: u64,
    pub ram_process_mb: u64,

    // Brave adblock engine shared across all tabs. The enabled flag is shared
    // with CEF handlers so Settings can toggle blocking without recreating
    // browsers or touching CEF from the UI thread.
    adblock_engine: Arc<adblock::Engine>,
    adblock_enabled: Arc<AtomicBool>,

    // Download preferences shared with CEF handlers. The "ask where to save"
    // flag is an atomic; the directory is only cloned from a short-lived lock.
    download_preferences: client::SharedDownloadPreferences,

    // User-configurable idle timeout for the normal-pressure watchdog.
    idle_timeout: Duration,

    // Landing page for fresh tabs, derived from the selected search provider.
    home_url: String,

    // SQLite persistence worker & closed tab stack
    pub storage: Option<StorageHandle>,
    pub recently_closed: Vec<ClosedTab>,

    // Runtime workspace profile root (`<data_dir>/cache`) used for direct-child
    // per-bucket request-context profiles.
    workspace_cache_root: PathBuf,
    // Fail-closed state set when pre-CEF legacy migration or startup cache
    // hygiene failed: every persistent and Banking spawn is refused while
    // ephemeral private contexts remain allowed.
    workspace_cache_hygiene_failure: Option<String>,
    // Per-tab per-load bridge token shared with the CEF client's renderer
    // shims; rotated on each main-frame load end. Starts at 0 until a shim
    // token is installed.
    tab_bridge_tokens: HashMap<u64, Arc<AtomicU64>>,
    // Last applied sender sequence per tab and per event kind for
    // coalesced/fallback address and title events so older channel-fallback
    // events cannot overwrite newer coalesced values and a newer address never
    // drops an older title.
    address_event_sequences: HashMap<u64, u64>,
    title_event_sequences: HashMap<u64, u64>,
    status_event_sequences: HashMap<u64, u64>,
    // Generation of the currently installed CEF browser per tab. Set on a
    // `BrowserCreated` install and cleared on close, hibernate, rehome, or
    // spawn invalidation so status events from old generations are discarded.
    tab_browser_generations: HashMap<u64, u64>,
    // Lazy CEF request contexts keyed by storage bucket. Created only on the
    // UI thread; live browsers keep their actual context across preference
    // changes and are recreated only when a tab changes buckets.
    workspace_contexts: ContextCache<cef::RequestContext>,
    // Actual request-context bucket of each spawned browser, keyed by tab id.
    // Cleared when its browser closes, hibernates, is re-homed, or on shutdown.
    tab_context_buckets: HashMap<u64, ContextBucket>,
    // Deleted workspace ids whose isolated context/cache dir cleanup waits
    // until no live browser, pending close, or in-flight download can use them.
    pending_workspace_context_cleanups: Vec<u64>,
    // Resolved workspace storage policy from preferences. Changes apply only
    // to browsers spawned afterward; live tabs keep their current context.
    workspace_storage_default: WorkspaceStorageMode,
    workspace_storage_overrides: BTreeMap<u64, WorkspaceStorageMode>,
    // Banking workspace lifecycle. Bank tabs/downloads/permissions never
    // persist; the dedicated context is cleared asynchronously after the last
    // bank tab closes or during shutdown.
    bank_context_state: BankContextState,
    bank_context_token: u64,
    bank_context_failures: u32,
    bank_cleanup_requested: bool,
    bank_context_failure_toasted: bool,
    bank_cleanup: Option<BankCleanupJob>,
    bank_clear_backend: Option<Box<dyn BankClearBackend>>,
    bank_clear_token: u64,
    bank_cleanup_failure_toast_sent: bool,
    bank_exit_failure: Option<String>,
    bank_startup_failure: Option<String>,
    bank_tab_ids: HashSet<u64>,
    bank_download_ids: HashSet<u32>,
    bank_spawn_tabs: HashSet<u64>,
    bank_pending_creates: u32,
    bank_pending_devtools_creates: HashMap<u64, Instant>,
    bank_live_browsers: HashSet<i32>,
    bank_tracking_since: HashMap<i32, Instant>,
    bank_main_browsers: HashMap<u64, i32>,
    bank_devtools_browsers: HashMap<u64, HashSet<i32>>,
    bank_site_permissions: BTreeMap<(String, String), bool>,
    bank_toasts: VecDeque<(ToastKind, String, String)>,
    // Consecutive Banking plain-HTTP -> HTTPS upgrade attempts per tab.
    // Incremented only for accepted Banking upgrades; reset on a committed
    // HTTPS AddressChange and removed on close, shutdown, or Bank removal.
    banking_https_attempts: HashMap<u64, u32>,
    // Banking tabs that already showed the certificate-error toast for their
    // current navigation; cleared when a new navigation starts or commits.
    banking_certificate_error_toast_tabs: HashSet<u64>,
    // Test-only live main-frame seam and recorded HTTPS frame loads for the
    // Banking upgrade path when no CEF browser can be constructed.
    #[cfg(test)]
    banking_upgrade_frame_seam: HashSet<u64>,
    #[cfg(test)]
    banking_upgrade_frame_loads: Vec<(u64, String)>,
    // Normal space to restore on the next launch when the user leaves the
    // incognito space visible. Private state is never persisted.
    last_normal_workspace_id: u64,
    // Download ids originating from incognito tabs. They stay in memory even
    // after the source tab closes so late CEF updates cannot reach SQLite.
    private_download_ids: HashSet<u32>,
    /// Tab ids that belonged to the incognito workspace at any point this
    /// session. Kept after the tab closes so late download/popup events cannot
    /// be misclassified as normal-space traffic.
    private_tab_ids: HashSet<u64>,
    /// Origin-bound authorizations created when the user picks a display
    /// source in the native picker. A desktop-capture media request without an
    /// outstanding authorization is denied before any prompt is shown.
    desktop_capture_authorizations: HashMap<u64, DesktopCaptureAuthorization>,

    // Unresolved WebRTC permission prompts. Both maps and callbacks live only
    // on the main UI thread; CEF handlers send plain events over crossbeam.
    pending_media_permissions: HashMap<u64, PendingMediaPermission>,
    pending_media_permission_queue: VecDeque<u64>,
    pending_notification_permissions: HashMap<u64, PendingNotificationPermission>,
    pending_notification_permission_queue: VecDeque<u64>,
    pending_display_media_pickers: HashMap<String, PendingDisplayMediaPicker>,
    pending_display_media_queue: VecDeque<String>,
    /// Linux print dialog awaiting a user decision. Only one tab can print at
    /// a time, so a single pending entry is sufficient.
    pending_print_dialog: Option<PendingPrintDialog>,
    /// Last native print panel selections, reused for the next print request.
    print_options: PrintOptions,
    /// Per-tab channels carrying the latest selections to CEF's print handler.
    print_options_senders: HashMap<u64, Sender<PrintOptions>>,
    /// CUPS destinations discovered off the UI thread.
    print_printers: Vec<String>,
    print_default_printer: String,
    /// Print outcomes waiting to be shown as native toasts.
    print_toasts: VecDeque<PrintJobToast>,
    /// Export outcomes waiting to be shown as native toasts.
    export_toasts: VecDeque<ExportToast>,
    /// Profiles discovered by the browser-import worker, consumed by chrome.
    browser_import_profiles: Option<Vec<BrowserProfile>>,
    /// Latest import stage message, consumed by chrome on the next UI tick.
    browser_import_progress: Option<String>,
    /// Completed import outcome, consumed by chrome on the next UI tick.
    browser_import_report: Option<ImportReport>,
    /// Shared cooperative cancellation flag for the active import worker.
    browser_import_cancel: Option<Arc<AtomicBool>>,
    /// Native web notifications waiting for the shell to surface them.
    web_notifications: VecDeque<WebNotification>,
    /// Notification ids a page closed before the shell could dismiss them.
    closed_web_notifications: Vec<String>,
    saved_site_permissions: BTreeMap<(String, String), bool>,
    private_site_permissions: BTreeMap<(String, String), bool>,

    /// Latest CEF find result per tab, mirrored into `TabInfo` for the find bar
    /// and cross-tab result list. Kept outside `Tab` so every existing tab
    /// constructor stays small and hibernation never has to reset find state.
    find_results: HashMap<u64, FindResultSnapshot>,
    /// Rich snippets and invalid-regex messages mirrored from the renderer shim.
    find_snippets: HashMap<u64, Vec<FindSnippet>>,
    find_errors: HashMap<u64, String>,
    next_find_request_id: u64,
    /// One owner token per tab's find shim installation.
    find_owners: HashMap<u64, u64>,
    /// (request_id, auth token) for the latest rich find request per tab.
    find_auth: HashMap<u64, (u64, u64)>,
    pending_find_on_wake: HashMap<u64, PendingFindRequest>,

    // Browser ids whose `host.close_browser(1)` call is awaiting `on_before_close`,
    // timestamped so lost/id-less closes expire boundedly.
    pending_browser_closes: HashMap<i32, Instant>,
    // Accepted `browser_host_create_browser` calls whose `BrowserCreated`
    // event has not arrived yet. The generation map carries the source bucket
    // and lets the UI reject stale creations after rehoming/hibernation.
    pending_browser_creates: u32,
    pending_browser_create_info: HashMap<u64, PendingBrowserCreate>,
    tab_active_spawn_generation: HashMap<u64, u64>,
    next_spawn_generation: u64,
    pending_browser_close_buckets: HashMap<i32, ContextBucket>,
    download_context_buckets: HashMap<u32, ContextBucket>,
    private_context_stale: bool,
    private_download_contexts: HashMap<u32, cef::RequestContext>,
    session_sync_pending: bool,
    display_picker_last_enumeration: HashMap<u64, Instant>,
    pending_display_media_acks: HashMap<String, PendingDisplayMediaAck>,
    // Set during shutdown so late browser events and new spawns are torn down
    // instead of installing live browsers or mutating persisted state.
    shutting_down: bool,

    // Browser creation is deferred out of winit window-event callbacks. CEF's
    // external message pump re-enters the run loop on macOS, so creating a
    // browser directly from a key/redraw event can intermittently lose the
    // initial navigation. `tick()` drains this queue from `about_to_wait`.
    pending_browser_spawns: VecDeque<(u64, String, BrowserSpawnMode)>,

    // Retry state for browsers that have not committed their initial URL.
    pending_navigation_checks: HashMap<u64, PendingNavigationCheck>,

    // Set when CEF forwards Cmd/Ctrl+F; consumed by the winit handler.
    find_requested: bool,

    // Set when CEF forwards Cmd/Ctrl+K; consumed by the winit handler.
    command_palette_requested: bool,

    // Set when CEF forwards Cmd/Ctrl+,; consumed by the winit handler.
    settings_requested: bool,

    // Set when CEF forwards Cmd/Ctrl+J; consumed by the winit handler.
    downloads_requested: bool,

    // Set when CEF forwards Cmd/Ctrl+Shift+B; consumed by the winit handler.
    bookmark_manager_requested: bool,

    // Set when CEF forwards Cmd/Ctrl+Y; consumed by the winit handler.
    history_requested: bool,

    // Set when CEF forwards Cmd/Ctrl+Shift+C; consumed by the winit handler.
    copy_url_requested: bool,

    /// Coalesced document.title updates waiting for the next watchdog tick.
    pending_history_titles: HashMap<u64, (String, String)>,
    /// Latest committed top-level URL snapshot per live browser, shared with
    /// the adblocker ResourceRequestHandler on CEF's IO thread.
    top_frame_urls: HashMap<u64, Arc<adblocker::FirstPartyUrl>>,

    // Favicon URLs already requested, and URLs seen before the browser exists.
    requested_favicons: HashSet<(u64, String)>,
    pending_favicon_urls: HashMap<u64, Vec<String>>,
    // Only the first successful favicon per navigation wins. Sites often list
    // several icons (apple-touch-icon, large PNGs) and all of them must not
    // overwrite the tab's actual site icon.
    resolved_favicons: HashSet<u64>,
    last_favicon_urls: HashMap<u64, Vec<String>>,
    favicon_preferences: HashMap<u64, String>,

    /// Dedicated `kasumi-reputation` worker for cached feed lookup and optional
    /// hashed-prefix remote lookups. Never performs I/O on CEF/UI threads.
    reputation_worker: ReputationWorker,
    /// Main-frame navigation callbacks deferred to the reputation worker,
    /// keyed by request id. Callbacks live only on the UI thread and are
    /// resolved or canceled exactly once.
    pending_reputation_checks: HashMap<u64, PendingReputationCheck>,
    /// Native malicious-navigation interstitial per tab. Blocks the tab from
    /// rendering as a visible blank page until the user chooses Back to safety.
    interstitial_by_tab: HashMap<u64, InterstitialState>,
    /// Pre-block tab URL/title remembered per tab so dismissing the
    /// interstitial can return to the previously displayed page.
    interstitial_return_targets: HashMap<u64, InterstitialReturnTarget>,
    /// Previous displayed page captured when a UI navigation overwrites
    /// `tab.url` before CEF requests the new URL.
    pending_navigation_returns: HashMap<u64, InterstitialReturnTarget>,
    /// Per-tab pending supported `chrome://` navigation target, keyed by full
    /// normalized URL identity so stale same-host failures are ignored.
    pending_chrome_navigations: HashMap<u64, PendingChromeNavigation>,
    /// Reputation feed reload/update outcomes waiting for native toasts.
    reputation_toasts: VecDeque<(ToastKind, String, String)>,
}

/// Choose the startup workspace from the persisted preference, then normalize
/// both flags so later snapshots always carry a single active/default space.
fn normalize_workspace_selection(
    workspaces: &mut [Workspace],
    behavior: WorkspaceStartupBehavior,
) -> u64 {
    let default_id = workspaces
        .iter()
        .find(|workspace| workspace.is_default)
        .map_or(Workspace::DEFAULT_ID, |workspace| workspace.id);
    let last_active_id = workspaces
        .iter()
        .find(|workspace| workspace.is_active)
        .map(|workspace| workspace.id);
    let active_id = match behavior {
        WorkspaceStartupBehavior::LastActive => last_active_id
            .or(Some(default_id))
            .or_else(|| workspaces.first().map(|workspace| workspace.id))
            .unwrap_or(Workspace::DEFAULT_ID),
        WorkspaceStartupBehavior::DefaultWorkspace => Some(default_id)
            .or(last_active_id)
            .or_else(|| workspaces.first().map(|workspace| workspace.id))
            .unwrap_or(Workspace::DEFAULT_ID),
    };
    for workspace in workspaces {
        workspace.is_active = workspace.id == active_id;
        workspace.is_default = workspace.id == default_id;
    }
    active_id
}

/// Merge CEF's fresh defaults with the user's durable choices. The printer and
/// paper size are UI-only preferences; copies/orientation/colour come from CEF
/// unless the user has already changed them in a previous dialog.
fn merge_print_defaults(previous: &PrintOptions, defaults: &PrintOptions) -> PrintOptions {
    PrintOptions {
        printer: if defaults.printer.is_empty() {
            previous.printer.clone()
        } else {
            defaults.printer.clone()
        },
        paper: previous.paper,
        copies: defaults.copies.max(1),
        landscape: defaults.landscape,
        color: defaults.color,
        selection_only: false,
    }
}

impl TabManager {
    pub fn new(
        event_sender: BrowserEventSender,
        event_receiver: Receiver<QueuedBrowserEvent>,
        parent_window_view: *mut std::ffi::c_void,
        content_rect: ContentRect,
        storage: Option<StorageHandle>,
        workspace_cache_root: PathBuf,
        preferences: &BrowserPreferences,
        workspaces: Vec<Workspace>,
        bookmarks: Vec<BookmarkItem>,
    ) -> Self {
        Self::new_with_initial_hygiene_failure(
            event_sender,
            event_receiver,
            parent_window_view,
            content_rect,
            storage,
            workspace_cache_root,
            None,
            preferences,
            workspaces,
            bookmarks,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new_with_initial_hygiene_failure(
        event_sender: BrowserEventSender,
        event_receiver: Receiver<QueuedBrowserEvent>,
        parent_window_view: *mut std::ffi::c_void,
        content_rect: ContentRect,
        storage: Option<StorageHandle>,
        workspace_cache_root: PathBuf,
        initial_hygiene_failure: Option<String>,
        preferences: &BrowserPreferences,
        workspaces: Vec<Workspace>,
        bookmarks: Vec<BookmarkItem>,
    ) -> Self {
        let quarantine_failure =
            download_scan::preflight_quarantine_root(&workspace_cache_root).err();
        Self::new_with_initial_failures(
            event_sender,
            event_receiver,
            parent_window_view,
            content_rect,
            storage,
            workspace_cache_root,
            initial_hygiene_failure,
            quarantine_failure,
            preferences,
            workspaces,
            bookmarks,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new_with_initial_failures(
        event_sender: BrowserEventSender,
        event_receiver: Receiver<QueuedBrowserEvent>,
        parent_window_view: *mut std::ffi::c_void,
        content_rect: ContentRect,
        storage: Option<StorageHandle>,
        workspace_cache_root: PathBuf,
        initial_hygiene_failure: Option<String>,
        initial_quarantine_failure: Option<String>,
        preferences: &BrowserPreferences,
        workspaces: Vec<Workspace>,
        bookmarks: Vec<BookmarkItem>,
    ) -> Self {
        let preferences = preferences.clone().normalized();
        let mut sys = System::new().ok();
        if let Some(system) = sys.as_mut() {
            system.refresh_memory();
        }
        let total = sys.as_ref().map_or(0, System::total_memory);
        let used = sys.as_ref().map_or(0, System::used_memory);
        let adblock_engine = adblocker::create_adblock_engine();
        let adblock_enabled = Arc::new(AtomicBool::new(preferences.adblock_enabled));
        let download_preferences =
            client::SharedDownloadPreferences::from_preferences(&preferences);
        let quarantine_owned_root = download_scan::quarantine_owned_root(&workspace_cache_root);
        let quarantine_root = download_scan::quarantine_root_for(&workspace_cache_root);
        let download_scan_worker = DownloadScanWorker::new(event_sender.clone());

        let mut workspaces = workspaces;
        // A private workspace must never be restored from SQLite, even if an
        // older database somehow contains one.
        let devtools_rect = ContentRect {
            x: content_rect.x,
            y: content_rect
                .y
                .saturating_add(content_rect.height)
                .saturating_sub(DEVTOOLS_DEFAULT_HEIGHT as u32),
            width: content_rect.width,
            height: DEVTOOLS_DEFAULT_HEIGHT as u32,
            scale_factor: content_rect.scale_factor,
        };
        workspaces.retain(|workspace| !Workspace::is_reserved_ephemeral_id(workspace.id));
        let mut bookmarks = bookmarks;
        bookmarks.retain(|bookmark| !Workspace::is_reserved_ephemeral_id(bookmark.workspace_id));
        if workspaces.is_empty() {
            workspaces.push(Workspace::default_workspace());
        }
        let workspace_storage_default = preferences.workspace_storage_default;
        let valid_workspace_ids: HashSet<u64> = workspaces
            .iter()
            .filter(|workspace| !Self::is_ephemeral_workspace(workspace.id))
            .map(|workspace| workspace.id)
            .collect();
        let workspace_storage_overrides: BTreeMap<u64, WorkspaceStorageMode> = preferences
            .workspace_storage_overrides
            .iter()
            .filter(|(workspace_id, _)| valid_workspace_ids.contains(workspace_id))
            .map(|(workspace_id, mode)| (*workspace_id, *mode))
            .collect();
        for workspace in &mut workspaces {
            workspace.storage_mode = workspace_storage_overrides.get(&workspace.id).copied();
        }
        let valid_ids: Vec<u64> = valid_workspace_ids.iter().copied().collect();
        let isolated_valid_ids: Vec<u64> = workspaces
            .iter()
            .filter_map(|workspace| {
                if workspace_context::resolve_storage_bucket(
                    workspace.id,
                    false,
                    workspace.storage_mode,
                    workspace_storage_default,
                ) == ContextBucket::Isolated(workspace.id)
                {
                    Some(workspace.id)
                } else {
                    None
                }
            })
            .collect();
        let mut workspace_cache_hygiene_failure: Option<String> = initial_hygiene_failure;
        // Reopen the last active space by default; the configurable default
        // workspace is used when the user prefers a fixed landing space.
        let active_workspace_id =
            normalize_workspace_selection(&mut workspaces, preferences.workspace_startup);

        let mut startup_events: Vec<BrowserEvent> = Vec::new();
        let mut bank_startup_failure: Option<String> = None;
        if workspace_cache_hygiene_failure.is_none() {
            if let Some(max_id) = valid_ids.iter().copied().max() {
                if let Err(error) = workspace_context::ensure_workspace_id_high_water(
                    &workspace_cache_root,
                    max_id.saturating_add(1),
                ) {
                    append_hygiene_failure(
                        &mut workspace_cache_hygiene_failure,
                        format!("Workspace id high-water floor failed at startup: {error}"),
                    );
                }
            }
            if workspace_cache_hygiene_failure.is_none() {
                match workspace_context::purge_orphaned_workspace_caches(
                    &workspace_cache_root,
                    &isolated_valid_ids,
                ) {
                    Ok(removed) if !removed.is_empty() => {
                        tracing::info!(
                            "Purged {} orphaned isolated workspace cache dir(s) at startup",
                            removed.len()
                        );
                    }
                    Ok(_) => {}
                    Err(error) => {
                        append_hygiene_failure(
                            &mut workspace_cache_hygiene_failure,
                            format!(
                                "Workspace cache startup purge failed; persistent and Banking spawns are disabled for this launch: {error}"
                            ),
                        );
                    }
                }
            }
            // Startup Bank hygiene runs before any Banking tab can spawn: surface a
            // prior exit failure report, then purge crash-residue cache residue.
            // A report-read or purge failure is reported and fails closed for
            // Banking spawns.
            if workspace_cache_hygiene_failure.is_none() {
                match workspace_context::take_bank_failure_report(&workspace_cache_root) {
                    Ok(Some(message)) => {
                        let trimmed = message.trim();
                        let report = if trimmed.is_empty() {
                            "Previous Banking cleanup failed before exit".to_string()
                        } else {
                            format!("Previous Banking cleanup failed before exit: {trimmed}")
                        };
                        tracing::error!("{report}");
                        startup_events.push(BrowserEvent::BankStartupReport { message: report });
                    }
                    Ok(None) => {}
                    Err(error) => {
                        let report = format!(
                            "Could not read previous Banking cleanup report; Banking is disabled for this launch: {error}"
                        );
                        tracing::error!("{report}");
                        startup_events.push(BrowserEvent::BankStartupReport {
                            message: report.clone(),
                        });
                        bank_startup_failure = Some(report);
                    }
                }
                if let Err(error) = workspace_context::purge_stale_bank_cache(&workspace_cache_root)
                {
                    let report = format!(
                        "Banking startup purge failed; Banking is disabled for this launch: {error}"
                    );
                    tracing::error!("{report}");
                    startup_events.push(BrowserEvent::BankStartupReport {
                        message: report.clone(),
                    });
                    bank_startup_failure = Some(match bank_startup_failure {
                        Some(previous) => format!("{previous}; {report}"),
                        None => report,
                    });
                    append_hygiene_failure(
                        &mut workspace_cache_hygiene_failure,
                        format!("Workspace cache startup purge failed at Banking hygiene: {error}"),
                    );
                } else {
                    tracing::info!("Banking startup cache hygiene completed");
                }
            }
        } else {
            tracing::warn!(
                "Skipping startup workspace cache hygiene because pre-CEF migration failed; persistent and Banking spawns remain disabled"
            );
        }

        let reputation_feed_dir =
            reputation::threat_feeds_dir_for_cache_root(&workspace_cache_root);
        let reputation_worker = ReputationWorker::new(
            event_sender.clone(),
            storage.clone(),
            reputation_feed_dir,
            preferences.web_risk_config(),
            Vec::new(),
        );
        let manager = Self {
            tabs: Vec::new(),
            active_tab_id: None,
            workspaces,
            active_workspace_id,
            active_tab_by_workspace: HashMap::new(),
            bookmarks,
            history: Vec::new(),
            downloads: Vec::new(),
            download_bubble_requested: false,
            download_notifications: Vec::new(),
            download_callbacks: HashMap::new(),
            superseded_cef_downloads: HashSet::new(),
            parallel_downloads: HashMap::new(),
            finalizing_downloads: HashSet::new(),
            finalizing_paths: HashMap::new(),
            download_targets: HashMap::new(),
            download_save_as: HashMap::new(),
            blocked_cef_download_paths: HashMap::new(),
            pending_download_scans: HashMap::new(),
            next_scan_generation: 1,
            download_scan_policy: DownloadScanPolicy::default(),
            download_scan_worker,
            quarantine_owned_root,
            quarantine_root,
            quarantine_failure: initial_quarantine_failure,
            download_writer: DownloadWriter::new(),
            next_download_generation: 1,
            next_tab_id: 1,
            event_sender,
            event_receiver,
            pending_ordered_events: VecDeque::new(),
            parent_window_view,
            content_rect,
            devtools_rect,
            content_covered: false,
            sys,
            last_ram_check: Instant::now() - RAM_CHECK_INTERVAL,
            last_tick: Instant::now(),
            ram_used_bytes: used,
            ram_total_bytes: total,
            ram_process_mb: 0,
            adblock_engine,
            adblock_enabled,
            download_preferences,
            idle_timeout: preferences.idle_timeout(),
            home_url: preferences.home_url().to_string(),
            storage,
            recently_closed: Vec::new(),
            workspace_cache_root,
            workspace_cache_hygiene_failure,
            tab_bridge_tokens: HashMap::new(),
            address_event_sequences: HashMap::new(),
            title_event_sequences: HashMap::new(),
            status_event_sequences: HashMap::new(),
            tab_browser_generations: HashMap::new(),
            workspace_contexts: ContextCache::new(),
            tab_context_buckets: HashMap::new(),
            pending_workspace_context_cleanups: Vec::new(),
            workspace_storage_default,
            workspace_storage_overrides,
            pending_browser_create_info: HashMap::new(),
            tab_active_spawn_generation: HashMap::new(),
            next_spawn_generation: 1,
            pending_browser_close_buckets: HashMap::new(),
            download_context_buckets: HashMap::new(),
            private_context_stale: false,
            private_download_contexts: HashMap::new(),
            session_sync_pending: false,
            display_picker_last_enumeration: HashMap::new(),
            pending_display_media_acks: HashMap::new(),
            bank_cleanup_requested: false,
            bank_context_state: BankContextState::Uninitialized,
            bank_context_token: 0,
            bank_context_failures: 0,
            bank_context_failure_toasted: false,
            bank_cleanup: None,
            bank_clear_backend: None,
            bank_clear_token: 0,
            bank_cleanup_failure_toast_sent: false,
            bank_exit_failure: None,
            bank_startup_failure,
            bank_tab_ids: HashSet::new(),
            bank_download_ids: HashSet::new(),
            bank_spawn_tabs: HashSet::new(),
            bank_pending_creates: 0,
            bank_pending_devtools_creates: HashMap::new(),
            bank_live_browsers: HashSet::new(),
            bank_tracking_since: HashMap::new(),
            bank_main_browsers: HashMap::new(),
            bank_devtools_browsers: HashMap::new(),
            bank_site_permissions: BTreeMap::new(),
            bank_toasts: VecDeque::new(),
            banking_https_attempts: HashMap::new(),
            banking_certificate_error_toast_tabs: HashSet::new(),
            #[cfg(test)]
            banking_upgrade_frame_seam: HashSet::new(),
            #[cfg(test)]
            banking_upgrade_frame_loads: Vec::new(),
            last_normal_workspace_id: active_workspace_id,
            private_download_ids: HashSet::new(),
            private_tab_ids: HashSet::new(),
            desktop_capture_authorizations: HashMap::new(),
            pending_media_permissions: HashMap::new(),
            pending_media_permission_queue: VecDeque::new(),
            pending_notification_permissions: HashMap::new(),
            pending_notification_permission_queue: VecDeque::new(),
            pending_display_media_pickers: HashMap::new(),
            pending_display_media_queue: VecDeque::new(),
            pending_print_dialog: None,
            print_options: PrintOptions::default(),
            print_options_senders: HashMap::new(),
            print_printers: Vec::new(),
            print_default_printer: String::new(),
            print_toasts: VecDeque::new(),
            export_toasts: VecDeque::new(),
            browser_import_profiles: None,
            browser_import_progress: None,
            browser_import_report: None,
            browser_import_cancel: None,
            web_notifications: VecDeque::new(),
            closed_web_notifications: Vec::new(),
            saved_site_permissions: BTreeMap::new(),
            private_site_permissions: BTreeMap::new(),
            find_results: HashMap::new(),
            find_snippets: HashMap::new(),
            find_errors: HashMap::new(),
            next_find_request_id: 1,
            find_owners: HashMap::new(),
            find_auth: HashMap::new(),
            pending_find_on_wake: HashMap::new(),
            pending_browser_closes: HashMap::new(),
            pending_browser_creates: 0,
            shutting_down: false,
            pending_browser_spawns: VecDeque::new(),
            pending_navigation_checks: HashMap::new(),
            find_requested: false,
            command_palette_requested: false,
            settings_requested: false,
            downloads_requested: false,
            bookmark_manager_requested: false,
            history_requested: false,
            copy_url_requested: false,
            pending_history_titles: HashMap::new(),
            top_frame_urls: HashMap::new(),
            requested_favicons: HashSet::new(),
            pending_favicon_urls: HashMap::new(),
            resolved_favicons: HashSet::new(),
            last_favicon_urls: HashMap::new(),
            favicon_preferences: HashMap::new(),
            reputation_worker,
            pending_reputation_checks: HashMap::new(),
            interstitial_by_tab: HashMap::new(),
            interstitial_return_targets: HashMap::new(),
            pending_navigation_returns: HashMap::new(),
            pending_chrome_navigations: HashMap::new(),
            reputation_toasts: VecDeque::new(),
        };
        for event in startup_events {
            let _ = manager.event_sender.send(event);
        }
        manager
    }

    /// Requeue an active tab whose browser creation/close failed or expired
    /// while it still genuinely wants a live browser.
    fn requeue_active_tab_if_wanted(&mut self, tab_id: u64) {
        if self.shutting_down {
            return;
        }
        let Some(tab) = self.tabs.iter().find(|tab| tab.id == tab_id) else {
            return;
        };
        if self.active_tab_id == Some(tab_id)
            && tab.browser.is_none()
            && tab.state != TabState::Hibernated
        {
            let url = tab.url.clone();
            tracing::warn!("Requeuing active tab {tab_id} browser spawn after lifecycle failure");
            self.queue_browser_spawn(tab_id, url, BrowserSpawnMode::ActiveOnly);
        }
    }

    /// Replace startup metadata from SQLite. Active CEF callbacks never survive
    /// a restart, so restored entries are history only until retried.
    pub fn seed_downloads(&mut self, mut downloads: Vec<DownloadInfo>) {
        for download in &mut downloads {
            if download.state == DownloadState::Scanning {
                // A scan verdict cannot survive a restart; stale scanning rows
                // become Blocked with the file still held in quarantine.
                download.state = DownloadState::Blocked;
                download.current_speed = 0;
            } else if !download.is_finished() {
                download.state = DownloadState::Interrupted;
                download.current_speed = 0;
            }
        }
        downloads.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then(b.id.cmp(&a.id)));
        self.downloads = downloads;
    }

    /// Seed remembered Allow/Deny answers from SQLite. Normal-space requests
    /// can then resolve without showing a prompt; Incognito keeps its own
    /// in-memory map and never reads or writes this cache.
    pub fn seed_site_permissions(&mut self, permissions: Vec<SitePermission>) {
        self.saved_site_permissions.clear();
        for permission in permissions {
            let origin = normalize_permission_origin(&permission.origin);
            if origin.is_empty() {
                continue;
            }
            // Notification decisions live in the same table but do not map to a
            // CEF media bit, so they skip the Chromium content-setting sync.
            if permission.permission != "notifications"
                && MediaAccessPermissions::bits_for_kind(&permission.permission) == 0
            {
                continue;
            }
            self.saved_site_permissions
                .insert((origin, permission.permission), permission.allowed);
        }

        // Never touch CEF's global request context: workspace browsers use
        // dedicated buckets. Any already-created persistent contexts receive
        // the saved content settings; future contexts receive them on creation.
        let masks = self.saved_content_setting_masks();
        let contexts: Vec<cef::RequestContext> = self
            .workspace_contexts
            .iter()
            .filter(|(bucket, _)| !matches!(bucket, ContextBucket::Private | ContextBucket::Bank))
            .map(|(_, context)| context.clone())
            .collect();
        for context in contexts {
            Self::apply_content_setting_masks(&context, &masks);
        }
    }

    /// Copy a download snapshot for shell actions that must not borrow
    /// `TabManager` across a filesystem or navigation call.
    pub fn download_snapshot(&self, download_id: u32) -> Option<DownloadInfo> {
        self.downloads
            .iter()
            .find(|download| download.id == download_id)
            .cloned()
    }

    fn queue_download_notification(&mut self, info: &DownloadInfo, kind: DownloadNotificationKind) {
        if self
            .download_notifications
            .iter()
            .any(|notification| notification.download_id == info.id)
        {
            return;
        }
        self.download_notifications.push(DownloadNotification {
            download_id: info.id,
            file_name: info.display_name(),
            kind,
        });
    }

    /// Resolve the request-context bucket that originated a download. The
    /// bucket captured when `DownloadBefore` was emitted wins even after the
    /// source tab closes or is rehomed; otherwise derive it from live tab
    /// tracking, and fail closed (`None`) instead of assuming `Shared`.
    fn originating_download_bucket(&self, info: &DownloadInfo) -> Option<ContextBucket> {
        if let Some(bucket) = self.download_context_buckets.get(&info.id) {
            return Some(*bucket);
        }
        if self.is_private_download(info) {
            return Some(ContextBucket::Private);
        }
        if self.is_bank_download(info) {
            return Some(ContextBucket::Bank);
        }
        self.tab_context_buckets
            .get(&info.tab_id)
            .copied()
            .or_else(|| {
                self.tabs
                    .iter()
                    .find(|tab| tab.id == info.tab_id)
                    .map(|tab| self.context_bucket_for_workspace(tab.workspace_id))
            })
    }

    fn record_download(
        &mut self,
        info: DownloadInfo,
        callback: Option<cef::DownloadItemCallback>,
    ) -> bool {
        // After the native engine takes over, CEF may deliver one canceled
        // update from the copy we just stopped. It must not be persisted.
        if info.engine == DownloadEngine::Cef && self.superseded_cef_downloads.contains(&info.id) {
            return false;
        }

        // Remember privacy before the tab can close: late CEF updates keep
        // arriving after `on_before_close` and must still bypass SQLite.
        if self.is_private_download(&info) {
            self.private_download_ids.insert(info.id);
        }
        if self.is_bank_download(&info) {
            self.bank_download_ids.insert(info.id);
        }
        if !info.is_finished() && !self.download_context_buckets.contains_key(&info.id) {
            match self.originating_download_bucket(&info) {
                Some(bucket) => {
                    self.download_context_buckets.insert(info.id, bucket);
                }
                None => {
                    // Fail closed for active downloads with no known originating
                    // context bucket: reject/cancel instead of inserting or
                    // persisting a mis-scoped row.
                    tracing::error!(
                        "Refusing active download {}: no recorded originating context bucket",
                        info.id
                    );
                    self.superseded_cef_downloads.insert(info.id);
                    if let Some(callback) = callback {
                        callback.cancel();
                    }
                    self.download_callbacks.remove(&info.id);
                    return false;
                }
            }
        }
        if info.is_finished() {
            self.forget_download_context(info.id);
        }

        let is_new = !self.downloads.iter().any(|download| download.id == info.id);
        let previous_state = self
            .downloads
            .iter()
            .find(|download| download.id == info.id)
            .map(|download| download.state);
        if let Some(existing) = self
            .downloads
            .iter_mut()
            .find(|download| download.id == info.id)
        {
            *existing = info.clone();
        } else {
            self.downloads.push(info.clone());
        }
        self.downloads
            .sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then(b.id.cmp(&a.id)));

        // A transfer can be first observed already in a terminal state (for
        // example, CEF reports a short download as completed on its first
        // update). Treat that like a transition so the outcome is never lost.
        let reached_terminal_state = matches!(
            info.state,
            DownloadState::Completed | DownloadState::Interrupted | DownloadState::Blocked
        ) && previous_state
            .map_or(true, |previous| previous != info.state);
        if reached_terminal_state {
            match info.state {
                DownloadState::Completed => {
                    self.queue_download_notification(&info, DownloadNotificationKind::Completed);
                }
                DownloadState::Interrupted => {
                    self.queue_download_notification(&info, DownloadNotificationKind::Failed);
                }
                DownloadState::Blocked => {
                    self.queue_download_notification(&info, DownloadNotificationKind::Blocked);
                }
                DownloadState::InProgress
                | DownloadState::Paused
                | DownloadState::Canceled
                | DownloadState::Scanning => {}
            }
        }

        if is_new
            && matches!(
                info.state,
                DownloadState::InProgress | DownloadState::Paused
            )
        {
            self.download_bubble_requested = true;
        }

        if let Some(callback) = callback {
            if info.is_finished() {
                self.download_callbacks.remove(&info.id);
            } else {
                self.download_callbacks.insert(info.id, callback);
            }
        } else if info.is_finished() {
            self.download_callbacks.remove(&info.id);
        }

        let finished = info.is_finished();
        let download_id = info.id;
        self.persist_download(info);
        if finished {
            self.download_targets.remove(&download_id);
            self.finalizing_paths.remove(&download_id);
            self.download_save_as.remove(&download_id);
            self.blocked_cef_download_paths.remove(&download_id);
        }
        true
    }

    fn set_download_state(&mut self, download_id: u32, state: DownloadState) {
        let Some(info) = self
            .downloads
            .iter_mut()
            .find(|download| download.id == download_id)
        else {
            return;
        };
        info.state = state;
        if state != DownloadState::InProgress {
            info.current_speed = 0;
        }
        info.updated_at = Self::now_unix_secs();
        let finished = info.is_finished();
        let info = info.clone();
        if finished {
            self.forget_download_context(download_id);
            self.download_targets.remove(&download_id);
            self.finalizing_paths.remove(&download_id);
            self.download_save_as.remove(&download_id);
            self.blocked_cef_download_paths.remove(&download_id);
        }
        self.persist_download(info);
    }

    fn now_unix_secs() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_secs())
            .unwrap_or_default()
    }

    fn active_media_permission_request_id(&self) -> Option<u64> {
        self.pending_media_permission_queue
            .iter()
            .find(|id| {
                self.pending_media_permissions
                    .get(id)
                    .is_some_and(|pending| pending.auto_resolve.is_none())
            })
            .copied()
    }

    /// Resolve remembered audio grants whose short delay expired. Called after
    /// each event drain so a video request can start first.
    fn resolve_ready_auto_media_permissions(&mut self) {
        let now = Instant::now();
        let ready: Vec<(u64, bool)> = self
            .pending_media_permissions
            .iter()
            .filter_map(|(id, pending)| {
                pending
                    .auto_resolve
                    .and_then(|(at, allowed)| (at <= now).then_some((*id, allowed)))
            })
            .collect();
        for (request_id, allowed) in ready {
            self.resolve_media_permission(request_id, allowed, false);
        }
    }

    /// Pending requests from the same tab, origin, and permission mask belong
    /// to one browser request. CEF can deliver both a Chrome-style content
    /// prompt and an Alloy media-access callback for the same getUserMedia
    /// call; one Allow/Deny must resolve both or the camera stays blocked.
    fn media_permission_group_ids(&self, request_id: u64) -> Vec<u64> {
        let Some(active) = self.pending_media_permissions.get(&request_id) else {
            return Vec::new();
        };
        let mut ids: Vec<u64> = self
            .pending_media_permissions
            .iter()
            .filter(|(_, pending)| {
                pending.tab_id == active.tab_id
                    && pending.origin == active.origin
                    && pending.permissions == active.permissions
            })
            .map(|(id, _)| *id)
            .collect();
        ids.sort_unstable();
        ids
    }

    /// Resolve one logical prompt exactly once: remove every callback in its
    /// group first, then call each one-shot callback only if removal succeeded.
    /// Explicit Allow/Deny are remembered; Escape/click-outside dismisses the
    /// current request without saving a rule.
    fn resolve_media_permission(&mut self, request_id: u64, granted: bool, persist: bool) {
        let ids = self.media_permission_group_ids(request_id);
        if ids.is_empty() {
            tracing::warn!("Ignoring stale media permission resolution {request_id}");
            return;
        }
        let pendings: Vec<PendingMediaPermission> = ids
            .into_iter()
            .filter_map(|id| {
                take_pending_permission(
                    &mut self.pending_media_permissions,
                    &mut self.pending_media_permission_queue,
                    id,
                )
            })
            .collect();
        if pendings.is_empty() {
            return;
        }

        let mut permissions = 0;
        let mut origin = String::new();
        let mut private = false;
        let mut tab_id = None;
        for pending in &pendings {
            permissions |= pending.permissions;
            if origin.is_empty() {
                origin = pending.origin.clone();
                private = pending.private;
                tab_id = Some(pending.tab_id);
            }
        }

        // Persist before moving the one-shot callbacks out of `pending`.
        let bank = tab_id.is_some_and(|id| self.is_bank_tab(id));
        if persist {
            if bank {
                record_media_permission(
                    &mut self.saved_site_permissions,
                    &mut self.bank_site_permissions,
                    None,
                    &origin,
                    permissions,
                    true,
                    granted,
                );
            } else {
                record_media_permission(
                    &mut self.saved_site_permissions,
                    &mut self.private_site_permissions,
                    self.storage.as_ref(),
                    &origin,
                    permissions,
                    private,
                    granted,
                );
            }
        }

        // Incognito decisions stay in memory and never reach the shared CEF
        // content settings either. For normal tabs, update Chromium's content
        // settings so the next request for this origin is auto-approved and
        // never produces another one-shot permission prompt callback.
        // Only an explicit Allow/Deny may become a Chromium content setting;
        // a transient dismissal (Escape/click-outside) must leave no rule.
        if persist && !private {
            match tab_id.and_then(|id| self.live_request_context_for_tab(id)) {
                Some(context) => {
                    sync_media_content_settings(Some(&context), &origin, permissions, granted)
                }
                None => tracing::warn!(
                    "Not syncing media content settings for tab {:?}: live browser request context unavailable",
                    tab_id
                ),
            }
        }
        tracing::info!(
            "Resolving {} media callback(s) for tab {} as {}",
            pendings.len(),
            request_id,
            if granted { "allow" } else { "deny" }
        );
        // CEF requires getUserMedia callbacks to grant exactly the requested
        // mask. Unknown future bits are still passed through on explicit Allow;
        // only persistence is limited to permissions Kasumi can describe.
        for pending in pendings {
            resolve_permission_callback(pending.callback, granted, pending.permissions);
        }
    }

    fn active_notification_permission_request_id(&self) -> Option<u64> {
        self.pending_notification_permission_queue
            .iter()
            .find(|id| self.pending_notification_permissions.contains_key(id))
            .copied()
    }

    /// Resolve the renderer's `Notification.requestPermission()` promise. The
    /// pending entry is removed first so navigation or a duplicate action can
    /// never resolve the same request twice.
    fn resolve_notification_permission(&mut self, request_id: u64, granted: bool, persist: bool) {
        let Some(pending) = take_pending_permission(
            &mut self.pending_notification_permissions,
            &mut self.pending_notification_permission_queue,
            request_id,
        ) else {
            tracing::warn!("Ignoring stale notification permission resolution {request_id}");
            return;
        };
        let bank = self.is_bank_tab(pending.tab_id);
        if persist {
            if bank {
                record_site_permission_decision(
                    &mut self.saved_site_permissions,
                    &mut self.bank_site_permissions,
                    None,
                    &pending.origin,
                    "notifications",
                    true,
                    granted,
                );
            } else {
                record_site_permission_decision(
                    &mut self.saved_site_permissions,
                    &mut self.private_site_permissions,
                    self.storage.as_ref(),
                    &pending.origin,
                    "notifications",
                    pending.private,
                    granted,
                );
            }
        }
        // A transient dismissal leaves the page in the askable "default" state;
        // only an explicit Allow/Deny becomes a remembered permission.
        let decision = if granted {
            "granted"
        } else if persist {
            "denied"
        } else {
            "default"
        };
        self.evaluate_notification_permission(pending.tab_id, &pending.token, decision);
    }

    /// Execute a small script in the originating tab. A missing frame means the
    /// page navigated or closed while the prompt was open; the renderer promise
    /// died with the frame, so there is nothing left to resolve.
    fn evaluate_notification_permission(&self, tab_id: u64, token: &str, decision: &str) {
        let token_json = serde_json::to_string(token).unwrap_or_else(|_| "\"\"".to_string());
        let decision_json =
            serde_json::to_string(decision).unwrap_or_else(|_| "\"denied\"".to_string());
        let script = format!(
            "window.__kasumiResolveNotificationPermission && window.__kasumiResolveNotificationPermission({token_json}, {decision_json});"
        );
        let resolved = self
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .and_then(|tab| tab.browser.as_ref())
            .and_then(|browser| browser.main_frame())
            .map(|frame| {
                frame.execute_java_script(Some(&CefString::from(script.as_str())), None, 0);
            })
            .is_some();
        if !resolved {
            tracing::warn!(
                "Could not resolve notification permission for tab {tab_id}: no live frame"
            );
        }
    }

    /// Dispatch a click/close event into the page that owns the notification.
    fn dispatch_web_notification_event(&self, tab_id: u64, notification_id: &str, event: &str) {
        let id_json = serde_json::to_string(notification_id).unwrap_or_else(|_| "\"\"".to_string());
        let event_json = serde_json::to_string(event).unwrap_or_else(|_| "\"close\"".to_string());
        let script = format!(
            "window.__kasumiNotificationEvent && window.__kasumiNotificationEvent({id_json}, {event_json});"
        );
        let dispatched = self
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .and_then(|tab| tab.browser.as_ref())
            .and_then(|browser| browser.main_frame())
            .map(|frame| {
                frame.execute_java_script(Some(&CefString::from(script.as_str())), None, 0);
            })
            .is_some();
        if !dispatched {
            tracing::debug!(
                "Notification {notification_id} event {event} skipped: tab {tab_id} has no live frame"
            );
        }
    }

    fn discard_notification_permissions_for_tab(&mut self, tab_id: u64) {
        let ids: Vec<u64> = self
            .pending_notification_permissions
            .iter()
            .filter(|(_, pending)| pending.tab_id == tab_id)
            .map(|(id, _)| *id)
            .collect();
        for id in ids {
            let _ = take_pending_permission(
                &mut self.pending_notification_permissions,
                &mut self.pending_notification_permission_queue,
                id,
            );
        }
    }

    fn discard_all_notification_permissions(&mut self) {
        self.pending_notification_permissions.clear();
        self.pending_notification_permission_queue.clear();
    }

    /// Drain notifications that arrived since the last UI frame. Closed ids are
    /// also returned so a page-initiated `close()` can dismiss a visible toast.
    pub fn consume_web_notifications(&mut self) -> Vec<WebNotification> {
        self.web_notifications.drain(..).collect()
    }

    pub fn consume_closed_web_notifications(&mut self) -> Vec<String> {
        std::mem::take(&mut self.closed_web_notifications)
    }

    /// Drop prompts whose browser is going away. Calling a CEF permission
    /// callback during navigation or teardown can run against a destroyed
    /// `PermissionRequestManager` and trap inside Chromium. Since the page is
    /// already gone, releasing the callback without invoking it is safer; CEF
    /// disposes the request with its browser.
    fn discard_media_permissions_for_tab(&mut self, tab_id: u64) {
        let ids: Vec<u64> = self
            .pending_media_permissions
            .iter()
            .filter(|(_, pending)| pending.tab_id == tab_id)
            .map(|(id, _)| *id)
            .collect();
        for id in ids {
            let _ = take_pending_permission(
                &mut self.pending_media_permissions,
                &mut self.pending_media_permission_queue,
                id,
            );
        }
        self.discard_notification_permissions_for_tab(tab_id);
        self.discard_display_media_for_tab(tab_id);
    }

    fn discard_all_media_permissions(&mut self) {
        let ids: Vec<u64> = self.pending_media_permissions.keys().copied().collect();
        for id in ids {
            let _ = take_pending_permission(
                &mut self.pending_media_permissions,
                &mut self.pending_media_permission_queue,
                id,
            );
        }
        self.discard_all_notification_permissions();
        self.discard_all_display_media();
    }

    fn active_display_media_token(&self) -> Option<String> {
        self.pending_display_media_queue.front().cloned()
    }

    /// Drop picker state when its page is closing or navigating. No JavaScript is
    /// sent here: the renderer's pending Promise dies with the frame.
    fn discard_display_media_for_tab(&mut self, tab_id: u64) {
        let tokens: Vec<String> = self
            .pending_display_media_pickers
            .iter()
            .filter(|(_, pending)| pending.tab_id == tab_id)
            .map(|(token, _)| token.clone())
            .collect();
        for token in tokens {
            self.pending_display_media_pickers.remove(&token);
            self.pending_display_media_queue
                .retain(|value| value != &token);
        }
        self.desktop_capture_authorizations.remove(&tab_id);
        self.pending_display_media_acks
            .retain(|_, pending| pending.tab_id != tab_id);
    }

    fn discard_all_display_media(&mut self) {
        self.pending_display_media_pickers.clear();
        self.pending_display_media_queue.clear();
        self.desktop_capture_authorizations.clear();
        self.pending_display_media_acks.clear();
    }

    /// Resolve the renderer's `getDisplayMedia` Promise with the selected
    /// Chromium `DesktopMediaID`, or reject it when the user cancels. Desktop
    /// capture authorization is granted only after the script is delivered and
    /// is bound to the tab's current committed origin with a short expiry.
    fn resolve_display_media_picker(&mut self, token: String, device_id: Option<String>) {
        let Some(pending) = self.pending_display_media_pickers.remove(&token) else {
            tracing::warn!("Ignoring stale display media picker {token}");
            return;
        };
        self.pending_display_media_queue
            .retain(|value| value != &token);

        let token_json = serde_json::to_string(&token).unwrap_or_else(|_| "\"\"".to_string());
        let device_json = device_id
            .as_deref()
            .and_then(|value| serde_json::to_string(value).ok())
            .unwrap_or_else(|| "null".to_string());
        let script = format!(
            "window.__kasumiResolveDisplayMedia && window.__kasumiResolveDisplayMedia({token_json}, {device_json});"
        );
        let resolved = self
            .tabs
            .iter()
            .find(|tab| tab.id == pending.tab_id)
            .and_then(|tab| tab.browser.as_ref())
            .and_then(|browser| browser.main_frame())
            .map(|frame| {
                frame.execute_java_script(Some(&CefString::from(script.as_str())), None, 0);
            })
            .is_some();
        if !resolved {
            self.desktop_capture_authorizations.remove(&pending.tab_id);
            tracing::warn!(
                "Could not resolve display media picker {token}: tab {} has no live frame",
                pending.tab_id
            );
            return;
        }
        if let Some(device_id) = device_id {
            let origin = self
                .tabs
                .iter()
                .find(|tab| tab.id == pending.tab_id)
                .map(|tab| normalize_permission_origin(&tab.url))
                .unwrap_or_default();
            if origin.is_empty() || device_id.len() > 128 {
                self.desktop_capture_authorizations.remove(&pending.tab_id);
                return;
            }
            // Grant only after the renderer shim acknowledges that it consumed
            // this token for a real pending getDisplayMedia promise.
            self.desktop_capture_authorizations.remove(&pending.tab_id);
            self.pending_display_media_acks.insert(
                token,
                PendingDisplayMediaAck {
                    tab_id: pending.tab_id,
                    origin,
                    device_id,
                    audio_requested: false,
                    expires_at: Instant::now() + DESKTOP_CAPTURE_AUTHORIZATION_TTL,
                },
            );
        } else {
            self.desktop_capture_authorizations.remove(&pending.tab_id);
        }
    }

    /// Record the outcome of delivering the picker selection to the renderer.
    /// Only a live, non-hibernated tab with a committed origin receives an
    /// origin-bound authorization; failures/cancels always clear it.
    fn apply_display_picker_result_with_mode(
        &mut self,
        tab_id: u64,
        device_id: Option<&str>,
        resolved: bool,
        audio_fallback: bool,
    ) {
        if !resolved || device_id.is_none() {
            self.desktop_capture_authorizations.remove(&tab_id);
            return;
        }
        let origin = self
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id && tab.state != TabState::Hibernated)
            .map(|tab| normalize_permission_origin(&tab.url))
            .unwrap_or_default();
        if origin.is_empty() {
            self.desktop_capture_authorizations.remove(&tab_id);
        } else {
            let auth = if audio_fallback {
                DesktopCaptureAuthorization::new_with_audio_fallback(origin, Instant::now())
            } else {
                DesktopCaptureAuthorization::new(origin, Instant::now())
            };
            self.desktop_capture_authorizations.insert(tab_id, auth);
        }
    }

    /// Single storage boundary for download snapshots. Private and Banking
    /// downloads are shown in the native bubble for the session but never
    /// reach the WAL.
    fn persist_download(&self, info: DownloadInfo) {
        if self.is_ephemeral_download(&info) {
            return;
        }
        if let Some(ref storage) = self.storage {
            storage.save_download(info);
        }
    }

    fn path_exists_case_insensitive(path: &Path) -> bool {
        if std::fs::symlink_metadata(path).is_ok() {
            return true;
        }
        let Some(parent) = path.parent() else {
            return false;
        };
        let Some(name) = path.file_name() else {
            return false;
        };
        let target = name.to_string_lossy().to_lowercase();
        let Ok(entries) = std::fs::read_dir(parent) else {
            return false;
        };
        entries
            .flatten()
            .any(|entry| entry.file_name().to_string_lossy().to_lowercase() == target)
    }

    fn path_is_active_download(&self, candidate: &Path, exclude_download_id: Option<u32>) -> bool {
        let candidate_key = candidate.to_string_lossy().to_lowercase();
        self.parallel_downloads.iter().any(|(id, runtime)| {
            Some(*id) != exclude_download_id
                && runtime.final_path.to_string_lossy().to_lowercase() == candidate_key
        }) || self.finalizing_paths.iter().any(|(id, path)| {
            Some(*id) != exclude_download_id
                && path.to_string_lossy().to_lowercase() == candidate_key
        }) || self.download_targets.iter().any(|(id, target)| {
            Some(*id) != exclude_download_id
                && target.final_path.to_string_lossy().to_lowercase() == candidate_key
        })
    }

    fn download_path_in_use(&self, candidate: &Path, exclude_download_id: Option<u32>) -> bool {
        Self::path_exists_case_insensitive(candidate)
            || self.path_is_active_download(candidate, exclude_download_id)
    }

    fn unique_download_path_for(
        &self,
        directory: &Path,
        suggested_name: &str,
        exclude_download_id: Option<u32>,
    ) -> PathBuf {
        let name = safe_file_name(suggested_name);
        let candidate = directory.join(&name);
        if !self.download_path_in_use(&candidate, exclude_download_id) {
            return candidate;
        }
        let stem = Path::new(&name)
            .file_stem()
            .and_then(|value| value.to_str())
            .unwrap_or("download");
        let extension = Path::new(&name)
            .extension()
            .and_then(|value| value.to_str())
            .unwrap_or("");
        for suffix in 1..10_000 {
            let file_name = if extension.is_empty() {
                format!("{stem}-{suffix}")
            } else {
                format!("{stem}-{suffix}.{extension}")
            };
            let candidate = directory.join(file_name);
            if !self.download_path_in_use(&candidate, exclude_download_id) {
                return candidate;
            }
        }
        let fallback = directory.join(format!("{name}-{}", Self::now_unix_secs()));
        if !self.download_path_in_use(&fallback, exclude_download_id) {
            return fallback;
        }
        directory.join(format!(
            "{name}-{}-{}",
            Self::now_unix_secs(),
            self.next_download_generation
        ))
    }

    /// Resolve the destination and whether explicit Save-As overwrite semantics
    /// apply. A path chosen in CEF's native "Save As" dialog is preserved
    /// exactly; implicit downloads always pick a case-insensitively unique path
    /// that no active download owns (ignoring this download's own retry).
    fn resolve_download_path(&self, info: &DownloadInfo) -> Option<(PathBuf, bool)> {
        self.resolve_download_path_for_mode(info, self.download_preferences.ask_where_to_save())
    }

    fn resolve_download_path_for_mode(
        &self,
        info: &DownloadInfo,
        save_as: bool,
    ) -> Option<(PathBuf, bool)> {
        if save_as && !info.full_path.trim().is_empty() {
            let chosen = info.full_path.trim();
            let path = PathBuf::from(chosen);
            if chosen.contains('\0') || !path.is_absolute() {
                return None;
            }
            return Some((path, true));
        }
        let configured = self.download_preferences.download_directory();
        let trimmed = configured.trim();
        let directory = if trimmed.is_empty() {
            default_download_directory()
        } else {
            let path = PathBuf::from(trimmed);
            if trimmed.contains('\0') || !path.is_absolute() {
                return None;
            }
            path
        };
        if directory.as_os_str().is_empty() || !directory.is_absolute() {
            return None;
        }
        Some((
            self.unique_download_path_for(&directory, &info.suggested_name, Some(info.id)),
            false,
        ))
    }

    fn cancel_native_requests(&mut self, download_id: u32) {
        if let Some(runtime) = self.parallel_downloads.get_mut(&download_id) {
            if let Some(probe) = runtime.probe.take() {
                probe.cancel();
            }
            for segment in &mut runtime.segments {
                if let Some(request) = segment.request.take() {
                    request.cancel();
                }
            }
        }
    }

    fn ensure_quarantine_ready(&self) -> Result<PathBuf, String> {
        match &self.quarantine_failure {
            Some(reason) => Err(reason.clone()),
            None => Ok(self.quarantine_root.clone()),
        }
    }

    fn download_uses_save_as(&self, download_id: u32) -> bool {
        self.download_save_as
            .get(&download_id)
            .copied()
            .unwrap_or_else(|| self.download_preferences.ask_where_to_save())
    }

    fn block_unstarted_download(
        &mut self,
        download_id: u32,
        mut info: DownloadInfo,
        reason: String,
        final_path: Option<PathBuf>,
        quarantine_path: Option<PathBuf>,
    ) {
        tracing::error!("Blocking download {download_id}: {reason}");
        self.parallel_downloads.remove(&download_id);
        self.finalizing_downloads.remove(&download_id);
        self.finalizing_paths.remove(&download_id);
        self.pending_download_scans.remove(&download_id);
        if let Some(callback) = self.download_callbacks.remove(&download_id) {
            callback.cancel();
        }
        info.engine = DownloadEngine::Parallel;
        if let Some(path) = final_path {
            info.full_path = path.to_string_lossy().into_owned();
        }
        if let Some(path) = quarantine_path {
            info.temp_path = path.to_string_lossy().into_owned();
        }
        info.state = DownloadState::Blocked;
        info.current_speed = 0;
        info.updated_at = Self::now_unix_secs();
        self.record_download(info.clone(), None);
        self.queue_download_notification(&info, DownloadNotificationKind::Blocked);
    }

    /// Start a fresh native transfer. CEF has already resolved the destination
    /// path; the actual bytes are fetched through parallel CEF URLRequests into
    /// the app quarantine directory and only moved to their final destination
    /// after a clean scan verdict.
    fn start_native_download(&mut self, mut info: DownloadInfo) {
        let download_id = info.id;
        self.cancel_native_requests(download_id);
        self.download_writer.cancel(download_id);
        self.finalizing_downloads.remove(&download_id);
        self.finalizing_paths.remove(&download_id);
        self.pending_download_scans.remove(&download_id);
        if self.is_bank_download(&info) && !self.bank_context_ready() {
            tracing::error!(
                "Refusing to start Banking download {download_id}: Banking request context is not ready"
            );
            self.parallel_downloads.remove(&download_id);
            if let Some(callback) = self.download_callbacks.remove(&download_id) {
                callback.cancel();
            }
            info.engine = DownloadEngine::Parallel;
            info.state = DownloadState::Interrupted;
            info.current_speed = 0;
            info.updated_at = Self::now_unix_secs();
            self.record_download(info.clone(), None);
            self.queue_download_notification(&info, DownloadNotificationKind::Failed);
            return;
        }
        let existing_target = self.download_targets.get(&download_id).cloned();
        let (final_path, allow_replace, quarantine_file) = if let Some(target) = existing_target {
            match self.ensure_quarantine_ready() {
                Ok(_) => (
                    target.final_path.clone(),
                    target.allow_replace,
                    target.quarantine_path.clone(),
                ),
                Err(reason) => {
                    self.block_unstarted_download(
                        download_id,
                        info,
                        reason,
                        Some(target.final_path),
                        Some(target.quarantine_path),
                    );
                    return;
                }
            }
        } else {
            let save_as = self.download_uses_save_as(download_id);
            let Some((final_path, allow_replace)) =
                self.resolve_download_path_for_mode(&info, save_as)
            else {
                tracing::error!(
                    "No usable download destination is available for download {download_id}"
                );
                self.parallel_downloads.remove(&download_id);
                if let Some(callback) = self.download_callbacks.remove(&download_id) {
                    callback.cancel();
                }
                info.engine = DownloadEngine::Parallel;
                info.state = DownloadState::Interrupted;
                info.current_speed = 0;
                info.updated_at = Self::now_unix_secs();
                self.record_download(info.clone(), None);
                self.queue_download_notification(&info, DownloadNotificationKind::Failed);
                return;
            };
            match self.ensure_quarantine_ready() {
                Ok(root) => {
                    let quarantine = download_scan::quarantine_path_for(
                        &root,
                        download_id,
                        &info.suggested_name,
                    );
                    (final_path, allow_replace, quarantine)
                }
                Err(reason) => {
                    self.block_unstarted_download(
                        download_id,
                        info,
                        reason,
                        Some(final_path),
                        None,
                    );
                    return;
                }
            }
        };
        let part_path = part_path_for_id(&quarantine_file, download_id);

        info.engine = DownloadEngine::Parallel;
        info.full_path = final_path.to_string_lossy().to_string();
        info.temp_path = part_path.to_string_lossy().to_string();
        info.state = DownloadState::InProgress;
        info.received_bytes = 0;
        info.total_bytes = 0;
        info.percent_complete = 0;
        info.current_speed = 0;
        info.segments = 0;
        info.updated_at = Self::now_unix_secs();

        let generation = self.next_download_generation;
        self.next_download_generation = self.next_download_generation.wrapping_add(1);
        let display_url = info.url.clone();
        let runtime = ParallelRuntime {
            tab_id: info.tab_id,
            context_bucket: None,
            context: None,
            request_url: display_url.clone(),
            display_url,
            final_path: quarantine_file.clone(),
            part_path,
            // The writer finalizes the part file inside quarantine; the final
            // destination move happens only on the scan worker after a clean
            // verdict using the target's `allow_replace` semantics.
            allow_replace: true,
            total_bytes: 0,
            ranged: false,
            generation,
            segments: Vec::new(),
            probe: None,
            last_bytes: 0,
            last_speed_at: Instant::now(),
            started_at: info.started_at,
        };
        self.parallel_downloads.insert(info.id, runtime);
        self.download_targets.insert(
            download_id,
            DownloadTarget {
                final_path,
                quarantine_path: quarantine_file,
                allow_replace,
            },
        );
        self.superseded_cef_downloads.insert(info.id);

        let (download_id, _) = (info.id, info.url.clone());
        let private_download = self.is_private_download(&info);
        // Downloads always run through the source browser's actual request
        // context (or the ephemeral incognito context). A missing context
        // fails closed; CEF's global context is never used as a fallback.
        let context = if private_download {
            match self.private_context_for_download(download_id) {
                Some(context) => {
                    self.private_download_contexts
                        .entry(download_id)
                        .or_insert_with(|| context.clone());
                    context
                }
                None => {
                    tracing::error!(
                        "Refusing to start private download {download_id}: incognito request context unavailable"
                    );
                    self.parallel_downloads.remove(&download_id);
                    self.forget_download_context(download_id);
                    if let Some(callback) = self.download_callbacks.remove(&download_id) {
                        callback.cancel();
                    }
                    info.engine = DownloadEngine::Parallel;
                    info.state = DownloadState::Interrupted;
                    info.current_speed = 0;
                    info.updated_at = Self::now_unix_secs();
                    self.record_download(info.clone(), None);
                    self.queue_download_notification(&info, DownloadNotificationKind::Failed);
                    return;
                }
            }
        } else {
            match self.live_request_context_for_tab(info.tab_id) {
                Some(context) => context,
                None => {
                    tracing::error!(
                        "Refusing to start download {download_id}: live browser request context unavailable for tab {}",
                        info.tab_id
                    );
                    self.parallel_downloads.remove(&download_id);
                    self.forget_download_context(download_id);
                    if let Some(callback) = self.download_callbacks.remove(&download_id) {
                        callback.cancel();
                    }
                    info.engine = DownloadEngine::Parallel;
                    info.state = DownloadState::Interrupted;
                    info.current_speed = 0;
                    info.updated_at = Self::now_unix_secs();
                    self.record_download(info.clone(), None);
                    self.queue_download_notification(&info, DownloadNotificationKind::Failed);
                    return;
                }
            }
        };
        let download_bucket = if private_download {
            Some(ContextBucket::Private)
        } else {
            self.originating_download_bucket(&info)
        };
        let Some(download_bucket) = download_bucket else {
            tracing::error!(
                "Refusing to start download {download_id}: originating context bucket is unknown"
            );
            self.parallel_downloads.remove(&download_id);
            self.forget_download_context(download_id);
            if let Some(callback) = self.download_callbacks.remove(&download_id) {
                callback.cancel();
            }
            info.engine = DownloadEngine::Parallel;
            info.state = DownloadState::Interrupted;
            info.current_speed = 0;
            info.updated_at = Self::now_unix_secs();
            self.record_download(info.clone(), None);
            self.queue_download_notification(&info, DownloadNotificationKind::Failed);
            return;
        };
        self.download_context_buckets
            .insert(download_id, download_bucket);
        if let Some(runtime) = self.parallel_downloads.get_mut(&download_id) {
            runtime.context = Some(context.clone());
            runtime.context_bucket = Some(download_bucket);
        }
        let probe = parallel_download::start_probe(
            &self.event_sender,
            info.id,
            generation,
            &info.url,
            context,
        );
        if let Some(runtime) = self.parallel_downloads.get_mut(&info.id) {
            runtime.probe = probe.clone();
        }
        self.record_download(info.clone(), None);
        if probe.is_none() {
            tracing::warn!(
                "HEAD probe unavailable for download {}; using one GET",
                info.id
            );
            self.begin_single_segment(info.id, 0, false);
        }
    }

    fn begin_single_segment(&mut self, download_id: u32, total_bytes: i64, ranged: bool) {
        let paths = self.parallel_downloads.get(&download_id).map(|runtime| {
            (
                runtime.part_path.clone(),
                runtime.final_path.clone(),
                runtime.request_url.clone(),
                runtime.ranged,
                runtime.allow_replace,
            )
        });
        let Some((part_path, final_path, _, _, allow_replace)) = paths else {
            return;
        };
        self.download_writer.start(
            download_id,
            part_path,
            final_path,
            total_bytes,
            true,
            allow_replace,
        );
        let range = if total_bytes > 0 {
            SegmentRange {
                start: 0,
                end: total_bytes - 1,
            }
        } else {
            SegmentRange { start: 0, end: -1 }
        };
        self.start_segment_requests(download_id, vec![range], ranged);
    }

    /// Some servers advertise `Accept-Ranges: bytes` but answer every range
    /// request with the full body. Restart that transfer as one plain GET so
    /// overlapping bytes can never corrupt the output file.
    fn restart_single_non_ranged(&mut self, download_id: u32) {
        let total_bytes = self
            .parallel_downloads
            .get(&download_id)
            .map(|runtime| runtime.total_bytes)
            .unwrap_or(0);
        self.cancel_native_requests(download_id);
        self.download_writer.cancel(download_id);

        let generation = self.next_download_generation;
        self.next_download_generation = self.next_download_generation.wrapping_add(1);
        if let Some(runtime) = self.parallel_downloads.get_mut(&download_id) {
            runtime.generation = generation;
            runtime.ranged = false;
            runtime.segments.clear();
        }
        let snapshot = self
            .downloads
            .iter_mut()
            .find(|item| item.id == download_id)
            .map(|info| {
                info.segments = 1;
                info.total_bytes = total_bytes;
                info.received_bytes = 0;
                info.percent_complete = 0;
                info.state = DownloadState::InProgress;
                info.updated_at = Self::now_unix_secs();
                info.clone()
            });
        if let Some(snapshot) = snapshot {
            self.persist_download(snapshot);
        }
        self.begin_single_segment(download_id, total_bytes, false);
    }

    fn start_segment_requests(
        &mut self,
        download_id: u32,
        ranges: Vec<SegmentRange>,
        ranged: bool,
    ) {
        let (generation, url, expected_total, context) = {
            let Some(runtime) = self.parallel_downloads.get_mut(&download_id) else {
                return;
            };
            runtime.ranged = ranged;
            runtime.total_bytes = ranges
                .last()
                .map(|range| (range.end + 1).max(0))
                .unwrap_or(runtime.total_bytes);
            runtime.segments = ranges
                .iter()
                .map(|range| ParallelSegment {
                    range: *range,
                    received: 0,
                    complete: false,
                    request: None,
                })
                .collect();
            (
                runtime.generation,
                runtime.request_url.clone(),
                runtime.total_bytes,
                runtime.context.clone(),
            )
        };
        let Some(context) = context else {
            tracing::error!("Aborting download {download_id}: request context unavailable");
            self.fail_native_download(download_id);
            return;
        };
        let total_bytes = expected_total;

        let items: Vec<(u8, SegmentRange)> = ranges
            .iter()
            .enumerate()
            .map(|(index, range)| (index as u8, *range))
            .collect();
        let Some(requests) = schedule_segment_batch(
            &items,
            |index, range| {
                parallel_download::start_segment(
                    &self.event_sender,
                    download_id,
                    generation,
                    &url,
                    range,
                    index,
                    expected_total,
                    context.clone(),
                    ranged,
                )
            },
            |request| request.cancel(),
        ) else {
            // Cancel every segment request that was already started before
            // failing and removing the stale runtime.
            tracing::error!(
                "Aborting download {download_id}: could not schedule every segment request"
            );
            self.fail_native_download(download_id);
            return;
        };
        let Some(runtime) = self.parallel_downloads.get_mut(&download_id) else {
            return;
        };
        for (segment, request) in runtime.segments.iter_mut().zip(requests) {
            segment.request = request;
        }

        let snapshot = self
            .downloads
            .iter_mut()
            .find(|item| item.id == download_id)
            .map(|info| {
                info.segments = ranges.len().min(u8::MAX as usize) as u8;
                info.total_bytes = total_bytes;
                info.updated_at = Self::now_unix_secs();
                info.clone()
            });
        if let Some(snapshot) = snapshot {
            self.persist_download(snapshot);
        }
    }

    /// Resume incomplete segments from their last flushed byte. Servers without
    /// Range support restart the whole file rather than corrupting the output.
    fn resume_segment_requests(&mut self, download_id: u32) {
        let (url, ranged, ranges, restart_from_scratch, context, total_bytes) = {
            let Some(runtime) = self.parallel_downloads.get(&download_id) else {
                return;
            };
            let restart_from_scratch = runtime.segments.is_empty()
                || (!runtime.ranged && runtime.segments.iter().any(|segment| segment.received > 0));
            let ranges: Vec<(u8, SegmentRange)> = runtime
                .segments
                .iter()
                .enumerate()
                .filter(|(_, segment)| !segment.complete)
                .map(|(index, segment)| {
                    (
                        index as u8,
                        SegmentRange {
                            start: segment.range.start + segment.received,
                            end: segment.range.end,
                        },
                    )
                })
                .collect();
            (
                runtime.request_url.clone(),
                runtime.ranged,
                ranges,
                restart_from_scratch,
                runtime.context.clone(),
                runtime.total_bytes,
            )
        };
        if restart_from_scratch {
            if let Some(info) = self.download_snapshot(download_id) {
                self.start_native_download(info);
            }
            return;
        }
        let Some(context) = context else {
            tracing::error!("Aborting download {download_id}: request context unavailable");
            self.fail_native_download(download_id);
            return;
        };

        let generation = self.next_download_generation;
        self.next_download_generation = self.next_download_generation.wrapping_add(1);
        let mut already_complete = Vec::new();
        let mut items = Vec::new();
        for (index, range) in ranges {
            if range.start > range.end && range.end >= 0 {
                already_complete.push(index);
                continue;
            }
            items.push((index, range));
        }
        let Some(requests) = schedule_segment_batch(
            &items,
            |index, range| {
                parallel_download::start_segment(
                    &self.event_sender,
                    download_id,
                    generation,
                    &url,
                    range,
                    index,
                    total_bytes,
                    context.clone(),
                    ranged,
                )
            },
            |request| request.cancel(),
        ) else {
            // Cancel already-started resumed segments before failing the
            // transfer and removing its stale runtime.
            tracing::error!(
                "Aborting download {download_id}: could not resume every segment request"
            );
            self.fail_native_download(download_id);
            return;
        };
        let Some(runtime) = self.parallel_downloads.get_mut(&download_id) else {
            return;
        };
        runtime.generation = generation;
        for index in already_complete {
            if let Some(segment) = runtime.segments.get_mut(index as usize) {
                segment.complete = true;
            }
        }
        for ((index, _), request) in items.into_iter().zip(requests) {
            if let Some(segment) = runtime.segments.get_mut(index as usize) {
                segment.request = request;
            }
        }
    }

    /// CEF chooses the destination under `callback.cont`. Once the path is
    /// known, cancel that copy and replace it with native segmented requests.
    fn takeover_cef_download(
        &mut self,
        info: DownloadInfo,
        callback: Option<cef::DownloadItemCallback>,
    ) {
        if !parallel_download::is_segmentable_url(&info.url) {
            return;
        }
        self.superseded_cef_downloads.insert(info.id);
        if let Some(callback) = callback {
            callback.cancel();
        }
        self.download_callbacks.remove(&info.id);
        self.start_native_download(info);
    }

    fn handle_parallel_event(&mut self, event: ParallelDownloadEvent) {
        let download_id = match &event {
            ParallelDownloadEvent::ProbeResult { download_id, .. }
            | ParallelDownloadEvent::SegmentData { download_id, .. }
            | ParallelDownloadEvent::SegmentComplete { download_id, .. }
            | ParallelDownloadEvent::SegmentFailed { download_id, .. } => *download_id,
        };
        let is_active = self
            .downloads
            .iter()
            .find(|download| download.id == download_id)
            .map(|download| download.state == DownloadState::InProgress)
            .unwrap_or(false);
        if !is_active {
            return;
        }

        match event {
            ParallelDownloadEvent::ProbeResult {
                download_id,
                generation,
                status,
                supports_ranges,
                total_bytes,
                final_url,
            } => {
                let plan = {
                    let Some(runtime) = self.parallel_downloads.get_mut(&download_id) else {
                        return;
                    };
                    if runtime.generation != generation {
                        return;
                    }
                    runtime.probe = None;
                    if !final_url.is_empty() {
                        runtime.request_url = final_url;
                    }
                    runtime.total_bytes = total_bytes.max(0);

                    if !(200..300).contains(&status) {
                        // Many servers reject HEAD. Fall back to one plain GET;
                        // this still goes through the native writer and controls.
                        tracing::warn!(
                            "HEAD probe returned {status} for download {download_id}; using one GET"
                        );
                        Some((vec![SegmentRange { start: 0, end: -1 }], false))
                    } else if parallel_download::should_parallelize(
                        status,
                        supports_ranges,
                        total_bytes,
                    ) {
                        Some((
                            parallel_download::plan_segments(
                                total_bytes,
                                PARALLEL_DOWNLOAD_SEGMENTS,
                            ),
                            true,
                        ))
                    } else if total_bytes > 0 {
                        Some((
                            vec![SegmentRange {
                                start: 0,
                                end: total_bytes - 1,
                            }],
                            supports_ranges,
                        ))
                    } else {
                        Some((vec![SegmentRange { start: 0, end: -1 }], false))
                    }
                };
                let Some((ranges, ranged)) = plan else {
                    tracing::warn!("Download probe failed for {download_id} (status {status})");
                    self.fail_native_download(download_id);
                    return;
                };
                let paths = self.parallel_downloads.get(&download_id).map(|runtime| {
                    (
                        runtime.part_path.clone(),
                        runtime.final_path.clone(),
                        runtime.allow_replace,
                    )
                });
                let Some((part_path, final_path, allow_replace)) = paths else {
                    return;
                };
                // Derive the writer's expected length from the chosen segment
                // plan rather than the probe response, so a failed HEAD's
                // Content-Length cannot be preallocated for an unknown-length
                // plain GET fallback.
                let writer_total = ranges
                    .last()
                    .map(|range| (range.end + 1).max(0))
                    .unwrap_or(0);
                self.download_writer.start(
                    download_id,
                    part_path,
                    final_path,
                    writer_total,
                    true,
                    allow_replace,
                );
                self.start_segment_requests(download_id, ranges, ranged);
            }
            ParallelDownloadEvent::SegmentData {
                download_id,
                generation,
                segment_index,
                offset,
                bytes,
            } => {
                let Some(runtime) = self.parallel_downloads.get_mut(&download_id) else {
                    return;
                };
                if runtime.generation != generation {
                    return;
                }
                let Some(segment) = runtime.segments.get_mut(segment_index as usize) else {
                    return;
                };
                let allowed = if segment.range.end >= 0 {
                    (segment.range.end + 1 - offset)
                        .max(0)
                        .min(bytes.len() as i64) as usize
                } else {
                    bytes.len()
                };
                if allowed == 0 {
                    return;
                }
                segment.received += allowed as i64;
                let chunk: Arc<[u8]> = bytes[..allowed].to_vec().into();
                self.download_writer.write(download_id, offset, chunk);
            }
            ParallelDownloadEvent::SegmentComplete {
                download_id,
                generation,
                segment_index,
                received,
                success,
            } => {
                let all_complete = {
                    let Some(runtime) = self.parallel_downloads.get_mut(&download_id) else {
                        return;
                    };
                    if runtime.generation != generation {
                        return;
                    }
                    let Some(segment) = runtime.segments.get_mut(segment_index as usize) else {
                        return;
                    };
                    segment.received = segment.received.max(received);
                    segment.complete = success;
                    segment.request = None;
                    runtime.segments.iter().all(|segment| segment.complete)
                };
                let can_fallback = self
                    .parallel_downloads
                    .get(&download_id)
                    .map(|runtime| runtime.ranged && runtime.segments.len() > 1)
                    .unwrap_or(false);
                if !success && can_fallback {
                    tracing::warn!(
                        "Server ignored Range for download {download_id}; restarting as one GET"
                    );
                    self.restart_single_non_ranged(download_id);
                } else if !success {
                    self.fail_native_download(download_id);
                } else if all_complete {
                    self.finish_native_download(download_id);
                } else {
                    self.sync_native_download_info(download_id, true);
                }
            }
            ParallelDownloadEvent::SegmentFailed {
                download_id,
                generation,
                ..
            } => {
                let stale = self
                    .parallel_downloads
                    .get(&download_id)
                    .map(|runtime| runtime.generation != generation)
                    .unwrap_or(true);
                if !stale {
                    self.fail_native_download(download_id);
                }
            }
        }
    }

    fn sync_native_download_info(&mut self, download_id: u32, persist: bool) {
        let Some(runtime) = self.parallel_downloads.get(&download_id) else {
            return;
        };
        let received = runtime
            .segments
            .iter()
            .map(|segment| segment.received)
            .sum::<i64>();
        let total = if runtime.total_bytes > 0 {
            runtime.total_bytes
        } else {
            received
        };
        let segments = runtime.segments.len().min(u8::MAX as usize) as u8;

        let snapshot = self
            .downloads
            .iter_mut()
            .find(|item| item.id == download_id)
            .map(|info| {
                info.received_bytes = received;
                info.total_bytes = total;
                info.segments = segments;
                info.percent_complete = if total > 0 {
                    ((received.saturating_mul(100)) / total).clamp(0, 100) as i32
                } else {
                    0
                };
                info.updated_at = Self::now_unix_secs();
                info.clone()
            });
        if persist {
            if let Some(snapshot) = snapshot {
                self.persist_download(snapshot);
            }
        }
    }

    fn tick_native_downloads(&mut self, now: Instant) -> bool {
        let ids: Vec<u32> = self.parallel_downloads.keys().copied().collect();
        let mut changed = false;
        for download_id in ids {
            let received = self.parallel_downloads.get(&download_id).map(|runtime| {
                runtime
                    .segments
                    .iter()
                    .map(|segment| segment.received)
                    .sum::<i64>()
            });
            let Some(received) = received else {
                continue;
            };
            let (speed, last_bytes, last_speed_at) = {
                let Some(runtime) = self.parallel_downloads.get_mut(&download_id) else {
                    continue;
                };
                let elapsed = runtime.last_speed_at.elapsed().as_secs_f64();
                if elapsed <= 0.0 {
                    continue;
                }
                let speed = ((received - runtime.last_bytes).max(0) as f64 / elapsed) as i64;
                (speed, received, now)
            };
            if let Some(runtime) = self.parallel_downloads.get_mut(&download_id) {
                runtime.last_bytes = last_bytes;
                runtime.last_speed_at = last_speed_at;
            }
            let before = self
                .downloads
                .iter()
                .find(|item| item.id == download_id)
                .map(|info| {
                    (
                        info.received_bytes,
                        info.total_bytes,
                        info.percent_complete,
                        info.current_speed,
                        info.segments,
                    )
                });
            self.sync_native_download_info(download_id, false);
            let snapshot = self
                .downloads
                .iter_mut()
                .find(|item| item.id == download_id)
                .map(|info| {
                    info.current_speed = speed;
                    info.clone()
                });
            if let Some(snapshot) = snapshot {
                let after = (
                    snapshot.received_bytes,
                    snapshot.total_bytes,
                    snapshot.percent_complete,
                    snapshot.current_speed,
                    snapshot.segments,
                );
                if before != Some(after) {
                    changed = true;
                }
                self.persist_download(snapshot);
            }
        }
        changed
    }

    fn pause_native_download(&mut self, download_id: u32) {
        self.cancel_native_requests(download_id);
        self.download_writer.flush(download_id);
        self.sync_native_download_info(download_id, true);
        self.set_download_state(download_id, DownloadState::Paused);
    }

    fn resume_native_download(&mut self, download_id: u32) {
        if let Some(tab_id) = self
            .parallel_downloads
            .get(&download_id)
            .map(|runtime| runtime.tab_id)
        {
            let private_download =
                self.is_private_download_id(download_id) || self.is_private_tab(tab_id);
            let has_context = if private_download {
                self.private_context().is_some()
            } else {
                self.live_request_context_for_tab(tab_id).is_some()
            };
            if !has_context {
                tracing::error!(
                    "Cannot resume download {download_id}: request context unavailable"
                );
                self.fail_native_download(download_id);
                return;
            }
            self.resume_segment_requests(download_id);
            self.set_download_state(download_id, DownloadState::InProgress);
        }
    }

    fn fail_native_download(&mut self, download_id: u32) {
        self.cancel_native_requests(download_id);
        self.sync_native_download_info(download_id, true);
        self.download_writer.cancel(download_id);
        self.parallel_downloads.remove(&download_id);
        self.finalizing_downloads.remove(&download_id);
        self.finalizing_paths.remove(&download_id);
        self.set_download_state(download_id, DownloadState::Interrupted);
        self.forget_download_context(download_id);
        if let Some(info) = self.download_snapshot(download_id) {
            self.queue_download_notification(&info, DownloadNotificationKind::Failed);
        }
    }

    /// All network segments arrived. Ask the writer to finalize the part file
    /// inside quarantine and keep the row InProgress until the writer
    /// acknowledges the result; only then may it enter Scanning.
    fn finish_native_download(&mut self, download_id: u32) {
        self.sync_native_download_info(download_id, false);
        self.cancel_native_requests(download_id);
        let writer_target = self
            .parallel_downloads
            .remove(&download_id)
            .map(|runtime| runtime.final_path);
        if let Some(writer_target) = writer_target {
            let reserved = self
                .download_targets
                .get(&download_id)
                .map(|target| target.final_path.clone())
                .or_else(|| {
                    self.downloads
                        .iter()
                        .find(|item| item.id == download_id)
                        .map(|item| PathBuf::from(item.full_path.trim()))
                        .filter(|path| path.is_absolute())
                })
                .unwrap_or(writer_target);
            self.finalizing_paths.insert(download_id, reserved);
        }
        self.finalizing_downloads.insert(download_id);
        self.download_writer.flush(download_id);
        self.download_writer.finish(download_id);
    }

    /// Intercept a CEF-managed completion before it can become Completed: the
    /// row enters Scanning (or stays InProgress for source-at-final Save-As until
    /// the worker confirms the quarantine move) and the background worker
    /// performs the scan/verdict.
    fn handle_cef_completed_download(&mut self, mut info: DownloadInfo) {
        let download_id = info.id;
        let (target, source_at_final) =
            if let Some(target) = self.download_targets.get(&download_id).cloned() {
                (target, false)
            } else {
                let save_as = self.download_uses_save_as(download_id);
                let explicit_save_as = save_as && !info.full_path.trim().is_empty();
                let resolved = if explicit_save_as {
                    let chosen = info.full_path.trim();
                    let path = PathBuf::from(chosen);
                    if chosen.contains('\0') || !path.is_absolute() {
                        None
                    } else {
                        Some((path, true))
                    }
                } else {
                    self.resolve_download_path_for_mode(&info, save_as)
                };
                let Some((final_path, allow_replace)) = resolved else {
                    self.record_blocked_cef_completion(
                        info,
                        "no usable final download destination is available".to_string(),
                    );
                    return;
                };
                let root = match self.ensure_quarantine_ready() {
                    Ok(root) => root,
                    Err(reason) => {
                        self.record_blocked_cef_completion(info, reason);
                        return;
                    }
                };
                let quarantine_path =
                    download_scan::quarantine_path_for(&root, download_id, &info.suggested_name);
                let target = DownloadTarget {
                    final_path,
                    quarantine_path,
                    allow_replace,
                };
                self.download_targets.insert(download_id, target.clone());
                (target, explicit_save_as)
            };

        info.full_path = target.final_path.to_string_lossy().into_owned();
        info.temp_path = target.quarantine_path.to_string_lossy().into_owned();
        info.state = if source_at_final {
            DownloadState::InProgress
        } else {
            DownloadState::Scanning
        };
        info.current_speed = 0;
        info.percent_complete = 100;
        if info.total_bytes > 0 {
            info.received_bytes = info.total_bytes;
        }
        info.updated_at = Self::now_unix_secs();
        self.download_callbacks.remove(&download_id);
        if !self.record_download(info.clone(), None) {
            self.download_targets.remove(&download_id);
            if source_at_final {
                self.download_scan_worker
                    .cleanup_paths(vec![target.final_path, target.quarantine_path]);
            }
            return;
        }
        self.submit_download_scan(download_id, &target, source_at_final);
    }

    fn record_blocked_cef_completion(&mut self, mut info: DownloadInfo, reason: String) {
        tracing::error!("Blocking completed CEF download {}: {reason}", info.id);
        let download_id = info.id;
        let mut cleanup_paths = Vec::new();
        if let Some(target) = self.download_targets.remove(&download_id) {
            cleanup_paths.push(target.final_path);
            cleanup_paths.push(target.quarantine_path);
        }
        if let Some(pending) = self.pending_download_scans.remove(&download_id) {
            pending.cancel_token.store(true, Ordering::SeqCst);
            cleanup_paths.push(pending.quarantine_path);
            cleanup_paths.push(pending.final_path);
        }
        let cef_path = info.full_path.trim().to_string();
        let cef_path_buf = PathBuf::from(&cef_path);
        if !cef_path.is_empty() && cef_path_buf.is_absolute() {
            cleanup_paths.push(cef_path_buf.clone());
        }
        self.download_callbacks.remove(&download_id);
        self.finalizing_downloads.remove(&download_id);
        self.finalizing_paths.remove(&download_id);
        info.state = DownloadState::Blocked;
        info.current_speed = 0;
        info.updated_at = Self::now_unix_secs();
        if self.record_download(info.clone(), None) {
            self.queue_download_notification(&info, DownloadNotificationKind::Blocked);
        }
        self.download_save_as.remove(&download_id);
        self.superseded_cef_downloads.insert(download_id);
        if cef_path_buf.is_absolute() && !cef_path.is_empty() {
            self.blocked_cef_download_paths
                .insert(download_id, cef_path_buf);
        }
        self.download_scan_worker.cleanup_paths(cleanup_paths);
    }

    fn submit_download_scan(
        &mut self,
        download_id: u32,
        target: &DownloadTarget,
        source_at_final: bool,
    ) -> bool {
        let generation = self.next_scan_generation;
        self.next_scan_generation = self.next_scan_generation.wrapping_add(1);
        let cancel_token = Arc::new(AtomicBool::new(false));
        let job = ScanJob {
            download_id,
            generation,
            quarantine_path: target.quarantine_path.clone(),
            final_path: target.final_path.clone(),
            allow_replace: target.allow_replace,
            source_at_final,
            cancel_token: Arc::clone(&cancel_token),
            policy: self.download_scan_policy.clone(),
        };
        self.pending_download_scans.insert(
            download_id,
            PendingDownloadScan {
                generation,
                final_path: target.final_path.clone(),
                quarantine_path: target.quarantine_path.clone(),
                allow_replace: target.allow_replace,
                cancel_token,
            },
        );
        if let Err(error) = self.download_scan_worker.submit(job) {
            tracing::error!("Download scan worker unavailable for {download_id}: {error}");
            self.pending_download_scans.remove(&download_id);
            self.finalizing_downloads.remove(&download_id);
            self.finalizing_paths.remove(&download_id);
            self.download_targets.remove(&download_id);
            if source_at_final {
                self.download_scan_worker.cleanup_paths(vec![
                    target.final_path.clone(),
                    target.quarantine_path.clone(),
                ]);
            }
            self.mark_download_blocked(download_id, format!("scan worker unavailable: {error}"));
            return false;
        }
        true
    }

    fn mark_download_blocked(&mut self, download_id: u32, reason: String) {
        tracing::warn!("Download {download_id} blocked: {reason}");
        self.download_save_as.remove(&download_id);
        let snapshot = self
            .downloads
            .iter_mut()
            .find(|item| item.id == download_id)
            .map(|info| {
                info.state = DownloadState::Blocked;
                info.current_speed = 0;
                info.updated_at = Self::now_unix_secs();
                info.clone()
            });
        if let Some(snapshot) = snapshot {
            self.persist_download(snapshot.clone());
            self.forget_download_context(download_id);
            self.queue_download_notification(&snapshot, DownloadNotificationKind::Blocked);
        }
    }

    fn apply_download_scan_quarantined(&mut self, download_id: u32, generation: u64) -> bool {
        let Some(pending) = self.pending_download_scans.get(&download_id).cloned() else {
            return false;
        };
        if pending.generation != generation {
            return false;
        }
        let snapshot = self
            .downloads
            .iter_mut()
            .find(|item| item.id == download_id)
            .map(|info| {
                info.state = DownloadState::Scanning;
                info.full_path = pending.final_path.to_string_lossy().into_owned();
                info.temp_path = pending.quarantine_path.to_string_lossy().into_owned();
                info.percent_complete = 100;
                if info.total_bytes > 0 {
                    info.received_bytes = info.total_bytes;
                }
                info.current_speed = 0;
                info.updated_at = Self::now_unix_secs();
                info.clone()
            });
        let Some(snapshot) = snapshot else {
            return false;
        };
        self.persist_download(snapshot);
        true
    }

    /// Resolve one writer finalize acknowledgement on the UI tick: a failed
    /// finalize demotes to Interrupted + Failed; a successful one enters
    /// Scanning and queues the asynchronous scan job (never Completed yet).
    fn complete_writer_finalize(&mut self, download_id: u32, ok: bool) -> bool {
        self.finalizing_downloads.remove(&download_id);
        if !ok {
            self.finalizing_paths.remove(&download_id);
            self.download_targets.remove(&download_id);
            let snapshot = self
                .downloads
                .iter_mut()
                .find(|item| item.id == download_id)
                .filter(|info| info.state == DownloadState::InProgress)
                .map(|info| {
                    info.state = DownloadState::Interrupted;
                    info.current_speed = 0;
                    info.updated_at = Self::now_unix_secs();
                    info.clone()
                });
            if let Some(snapshot) = snapshot {
                tracing::error!(
                    "Native download {download_id} could not be finalized; marking interrupted"
                );
                self.persist_download(snapshot.clone());
                self.forget_download_context(download_id);
                self.queue_download_notification(&snapshot, DownloadNotificationKind::Failed);
                return true;
            }
            return false;
        }
        let target = self
            .download_targets
            .get(&download_id)
            .cloned()
            .or_else(|| {
                let row = self.downloads.iter().find(|item| item.id == download_id)?;
                let final_path = PathBuf::from(row.full_path.trim());
                let quarantine_path = PathBuf::from(row.temp_path.trim());
                if final_path.is_absolute() && quarantine_path.is_absolute() {
                    Some(DownloadTarget {
                        final_path,
                        quarantine_path,
                        allow_replace: false,
                    })
                } else {
                    None
                }
            });
        let Some(target) = target else {
            self.finalizing_paths.remove(&download_id);
            return false;
        };
        let snapshot = self
            .downloads
            .iter_mut()
            .find(|item| item.id == download_id)
            .filter(|info| info.state == DownloadState::InProgress)
            .map(|info| {
                info.state = DownloadState::Scanning;
                info.full_path = target.final_path.to_string_lossy().into_owned();
                info.temp_path = target.quarantine_path.to_string_lossy().into_owned();
                info.percent_complete = 100;
                if info.total_bytes > 0 {
                    info.received_bytes = info.total_bytes;
                }
                info.current_speed = 0;
                info.updated_at = Self::now_unix_secs();
                info.clone()
            });
        let Some(snapshot) = snapshot else {
            return false;
        };
        self.persist_download(snapshot);
        self.submit_download_scan(download_id, &target, false);
        true
    }

    fn apply_download_scan_completed(
        &mut self,
        download_id: u32,
        generation: u64,
        outcome: DownloadScanOutcome,
    ) -> bool {
        let Some(pending) = self.pending_download_scans.get(&download_id).cloned() else {
            return false;
        };
        if pending.generation != generation {
            tracing::debug!(
                "Ignoring stale download scan verdict for {download_id} generation {generation}"
            );
            return false;
        }
        self.pending_download_scans.remove(&download_id);
        self.finalizing_downloads.remove(&download_id);
        self.finalizing_paths.remove(&download_id);
        self.download_targets.remove(&download_id);
        self.download_save_as.remove(&download_id);
        let quarantine_text = pending.quarantine_path.to_string_lossy().into_owned();
        let snapshot = self
            .downloads
            .iter_mut()
            .find(|item| item.id == download_id)
            .map(|info| {
                match &outcome {
                    DownloadScanOutcome::Allowed => {
                        info.state = DownloadState::Completed;
                        info.percent_complete = 100;
                        if info.total_bytes > 0 {
                            info.received_bytes = info.total_bytes;
                        }
                        info.temp_path = String::new();
                    }
                    DownloadScanOutcome::Blocked { reason } => {
                        info.state = DownloadState::Blocked;
                        info.temp_path = quarantine_text.clone();
                        info.percent_complete = 100;
                        if info.total_bytes > 0 {
                            info.received_bytes = info.total_bytes;
                        }
                        tracing::warn!("Download {download_id} blocked: {reason}");
                    }
                    DownloadScanOutcome::FinalizeFailed { reason } => {
                        info.state = DownloadState::Interrupted;
                        info.temp_path = quarantine_text.clone();
                        tracing::error!(
                            "Clean download {download_id} could not be finalized; marking interrupted: {reason}"
                        );
                    }
                }
                info.current_speed = 0;
                info.updated_at = Self::now_unix_secs();
                info.clone()
            });
        let Some(snapshot) = snapshot else {
            return false;
        };
        self.persist_download(snapshot.clone());
        self.forget_download_context(download_id);
        let kind = match outcome {
            DownloadScanOutcome::Allowed => DownloadNotificationKind::Completed,
            DownloadScanOutcome::Blocked { .. } => DownloadNotificationKind::Blocked,
            DownloadScanOutcome::FinalizeFailed { .. } => DownloadNotificationKind::Failed,
        };
        self.queue_download_notification(&snapshot, kind);
        true
    }

    fn cancel_native_download(&mut self, download_id: u32) {
        self.cancel_native_requests(download_id);
        self.download_writer.cancel(download_id);
        self.parallel_downloads.remove(&download_id);
        self.finalizing_downloads.remove(&download_id);
        self.finalizing_paths.remove(&download_id);
        self.set_download_state(download_id, DownloadState::Canceled);
        self.forget_download_context(download_id);
    }

    /// Cancel live transfers, stop the scan worker before it can move any
    /// scanning file to its final destination, and let the writer flush queued
    /// bytes before exit. Files stay in quarantine; rows that were scanning are
    /// normalized to Blocked (startup also normalizes stale persisted rows).
    pub fn shutdown_downloads(&mut self) {
        self.cancel_bank_downloads_for_cleanup();
        self.download_scan_worker.shutdown();
        let scanning_ids: Vec<u32> = self.pending_download_scans.keys().copied().collect();
        for download_id in scanning_ids {
            self.pending_download_scans.remove(&download_id);
            self.finalizing_downloads.remove(&download_id);
            self.finalizing_paths.remove(&download_id);
            self.download_targets.remove(&download_id);
            let snapshot = self
                .downloads
                .iter_mut()
                .find(|item| item.id == download_id)
                .map(|info| {
                    if matches!(
                        info.state,
                        DownloadState::Scanning | DownloadState::InProgress
                    ) {
                        info.state = DownloadState::Blocked;
                        info.current_speed = 0;
                        info.updated_at = Self::now_unix_secs();
                    }
                    info.clone()
                });
            if let Some(snapshot) = snapshot {
                self.persist_download(snapshot);
            }
        }
        let ids: Vec<u32> = self.parallel_downloads.keys().copied().collect();
        for download_id in ids {
            self.cancel_native_requests(download_id);
            self.download_writer.flush(download_id);
        }
        self.download_writer.shutdown();
    }

    /// Restore previous session tabs (instant startup: only the active tab of
    /// the active workspace is live; everything else starts hibernated).
    /// Persisted session URLs are untrusted input: only web/file documents (or
    /// browser-internal view-source wrappers around them) may be restored.
    fn sanitize_restored_url(url: &str) -> String {
        let trimmed = url.trim();
        if trimmed.is_empty() {
            return crate::config::DEFAULT_HOME_URL.to_string();
        }
        if trimmed.eq_ignore_ascii_case("about:blank") {
            return "about:blank".to_string();
        }
        if chrome_pages::is_supported_chrome_url(trimmed) {
            return trimmed.to_string();
        }
        if let Some(inner) = chrome_pages::strip_view_source_prefix(trimmed) {
            if let Ok(parsed) = url::Url::parse(inner) {
                if matches!(parsed.scheme(), "http" | "https" | "file") {
                    return trimmed.to_string();
                }
            }
            return crate::config::DEFAULT_HOME_URL.to_string();
        }
        if let Ok(parsed) = url::Url::parse(trimmed) {
            if matches!(parsed.scheme(), "http" | "https" | "file") {
                return trimmed.to_string();
            }
        }
        crate::config::DEFAULT_HOME_URL.to_string()
    }

    pub fn restore_session(&mut self, restored: Vec<SessionTabSnapshot>) {
        // Defensive guard: a stale/corrupt database must never resurrect
        // private or Banking navigation into a normal workspace on startup.
        let mut ordered: Vec<SessionTabSnapshot> = restored
            .into_iter()
            .filter(|snapshot| !Self::is_ephemeral_workspace(snapshot.workspace_id))
            .collect();
        if ordered.is_empty() {
            self.create_tab(None, true);
            self.sync_session();
            return;
        }

        let workspace_rank: HashMap<u64, usize> = self
            .workspaces
            .iter()
            .enumerate()
            .map(|(index, workspace)| (workspace.id, index))
            .collect();
        // Group by workspace first, then keep pinned tabs at the top of each group.
        ordered.sort_by_key(|snapshot| {
            (
                workspace_rank
                    .get(&snapshot.workspace_id)
                    .copied()
                    .unwrap_or(usize::MAX),
                !snapshot.is_pinned,
            )
        });

        let mut active_by_workspace: HashMap<u64, u64> = HashMap::new();
        for snapshot in ordered {
            let id = self.next_tab_id;
            self.next_tab_id += 1;
            // A stale session can reference a workspace that no longer exists.
            // Fold those tabs into the active workspace so focus_tab can never
            // activate a workspace id with no metadata behind it.
            let workspace_id = if workspace_rank.contains_key(&snapshot.workspace_id) {
                snapshot.workspace_id
            } else {
                self.active_workspace_id
            };

            let tab = Tab {
                id,
                workspace_id,
                url: Self::sanitize_restored_url(&snapshot.url),
                title: if snapshot.title.is_empty() {
                    "Restored Tab".to_string()
                } else {
                    sanitize_chrome_text(&snapshot.title)
                },
                is_loading: false,
                can_go_back: false,
                can_go_forward: false,
                blocked_requests: 0,
                adblock_enabled: Arc::new(AtomicBool::new(true)),
                connection_security: ConnectionSecurity::Unknown,
                pinned: snapshot.is_pinned,
                state: TabState::Hibernated,
                browser: None,
                favicon: None,
                devtools: TabDevTools::default(),
            };

            self.tabs.push(tab);
            if snapshot.is_active {
                active_by_workspace.entry(workspace_id).or_insert(id);
            }
        }

        self.active_tab_by_workspace = active_by_workspace;

        let first_in_active_workspace = self
            .tabs
            .iter()
            .find(|tab| tab.workspace_id == self.active_workspace_id)
            .map(|tab| tab.id);
        let target_active = self
            .active_tab_by_workspace
            .get(&self.active_workspace_id)
            .copied()
            .or(first_in_active_workspace);

        if let Some(id) = target_active {
            self.focus_tab(id);
        } else {
            // The default workspace may have no saved tabs. Open a fresh tab
            // there instead of focusing another workspace and overriding the
            // user's startup choice.
            self.create_tab(None, true);
        }

        self.sync_session();
    }

    /// Re-open the most recently closed tab in its original position.
    /// Bound to both `Ctrl/Cmd+Shift+T` and `Ctrl/Cmd+Z`.
    pub fn reopen_closed_tab(&mut self) {
        let Some(closed) = self.recently_closed.pop() else {
            return;
        };
        let workspace_id = if Self::is_private_workspace(closed.workspace_id) {
            self.ensure_private_workspace();
            Workspace::PRIVATE_ID
        } else if self.workspaces.iter().any(|w| w.id == closed.workspace_id) {
            closed.workspace_id
        } else {
            self.normal_workspace_fallback()
        };
        let index = restore_insert_index(closed.index, self.tabs.len());
        let logged_url = if Self::is_bank_workspace(workspace_id)
            || Self::is_bank_workspace(closed.workspace_id)
        {
            banking::banking_log_target(&closed.url)
        } else {
            closed.url.clone()
        };
        tracing::info!(
            "Re-opening closed tab at {} in workspace {}: {}",
            index,
            workspace_id,
            logged_url
        );
        self.insert_tab_in_workspace(
            Some(closed.url),
            Some(closed.title),
            Some(index),
            true,
            closed.pinned,
            workspace_id,
        );
    }

    /// Whether there is a closed tab available to restore.
    pub fn can_reopen_closed_tab(&self) -> bool {
        !self.recently_closed.is_empty()
    }

    /// Generate session snapshot for SQLite persistence.
    pub fn session_snapshots(&self) -> Vec<SessionTabSnapshot> {
        let active_id = if Self::is_ephemeral_workspace(self.active_workspace_id) {
            self.active_tab_by_workspace
                .get(&self.normal_workspace_fallback())
                .copied()
        } else {
            self.active_tab_id
        };
        self.tabs
            .iter()
            .filter(|tab| {
                !Self::is_ephemeral_workspace(tab.workspace_id)
                    && !chrome_pages::is_unsupported_chrome_url(&tab.url)
            })
            .map(|t| SessionTabSnapshot {
                workspace_id: t.workspace_id,
                url: t.url.clone(),
                title: t.title.clone(),
                is_active: active_id == Some(t.id),
                is_hibernated: t.state == TabState::Hibernated,
                is_pinned: t.pinned,
            })
            .collect()
    }

    fn workspace_snapshots(&self) -> Vec<Workspace> {
        let active_id = if Self::is_ephemeral_workspace(self.active_workspace_id) {
            self.normal_workspace_fallback()
        } else {
            self.active_workspace_id
        };
        let snapshots: Vec<Workspace> = self
            .workspaces
            .iter()
            .filter(|workspace| !Self::is_ephemeral_workspace(workspace.id))
            .map(|workspace| Workspace {
                is_active: workspace.id == active_id,
                ..workspace.clone()
            })
            .collect();
        if snapshots.is_empty() {
            vec![Workspace::default_workspace()]
        } else {
            snapshots
        }
    }

    /// Sync open tabs and workspace metadata to SQLite.
    pub fn sync_session(&self) {
        if let Some(ref storage) = self.storage {
            storage.save_session(self.session_snapshots());
            storage.save_workspaces(self.workspace_snapshots());
        }
    }

    /// Number of CEF browsers still waiting for their `on_before_close` event,
    /// including accepted creations whose `BrowserCreated` is still in flight.
    pub fn pending_browser_closes(&self) -> u32 {
        (self.pending_browser_closes.len() as u32).saturating_add(self.pending_browser_creates)
    }

    /// Account for one received `BrowserClosed` event. A missing browser id
    /// cannot match a specific entry, so retire one pending close best-effort
    /// instead of leaking the accounting entry forever.
    fn acknowledge_browser_close(&mut self, browser_id: Option<i32>) -> bool {
        match browser_id {
            Some(id) => {
                self.pending_browser_close_buckets.remove(&id);
                self.pending_browser_closes.remove(&id).is_some()
            }
            None => {
                // Id-less closes cannot match a specific entry; pending close
                // tracking expires boundedly in `expire_orphaned_bank_tracking`.
                tracing::warn!(
                    "BrowserClosed without id; pending close accounting expires boundedly"
                );
                false
            }
        }
    }

    /// Production `BrowserCreated` bookkeeping used by `handle_browser_event`.
    /// Tracks pending-create accounting, captured-bucket installation checks,
    /// Bank tracking, active-generation cleanup, and active-tab requeue.
    fn bookkeep_browser_created(
        &mut self,
        tab_id: u64,
        generation: u64,
        context_bucket: ContextBucket,
        browser_id: i32,
    ) -> BrowserCreatedDisposition {
        let Some(pending) = self.pending_browser_create_info.remove(&generation) else {
            tracing::warn!(
                "Closing unknown or duplicate BrowserCreated for tab {tab_id} generation {generation}"
            );
            return BrowserCreatedDisposition::Reject {
                bucket: context_bucket,
                browser_id,
            };
        };
        self.pending_browser_creates = self.pending_browser_creates.saturating_sub(1);
        if pending.bucket == ContextBucket::Bank {
            self.bank_pending_creates = self.bank_pending_creates.saturating_sub(1);
            if !self.pending_browser_create_info.values().any(|create| {
                create.tab_id == pending.tab_id && create.bucket == ContextBucket::Bank
            }) {
                self.bank_spawn_tabs.remove(&pending.tab_id);
            }
        }
        if pending.tab_id != tab_id {
            tracing::warn!(
                "Closing mismatched BrowserCreated for tab {tab_id} (registered for {})",
                pending.tab_id
            );
            let pending_generation_matches =
                self.tab_active_spawn_generation.get(&pending.tab_id) == Some(&generation);
            if pending_generation_matches {
                self.tab_active_spawn_generation.remove(&pending.tab_id);
                if self.tab_context_buckets.get(&pending.tab_id) == Some(&pending.bucket) {
                    self.tab_context_buckets.remove(&pending.tab_id);
                }
                self.pending_navigation_checks.remove(&pending.tab_id);
                self.requeue_active_tab_if_wanted(pending.tab_id);
            }
            return BrowserCreatedDisposition::Reject {
                bucket: pending.bucket,
                browser_id,
            };
        }
        let active_generation = self.tab_active_spawn_generation.get(&tab_id).copied();
        let captured_bucket = pending.bucket;
        tracing::info!(
            "CEF browser created for tab {tab_id} (generation {generation}, bucket {:?})",
            captured_bucket
        );
        let tracked_bucket = self.tab_context_buckets.get(&tab_id).copied();
        let install = self
            .tabs
            .iter()
            .find(|t| t.id == tab_id)
            .is_some_and(|tab| {
                browser_created_installs_captured_bucket(
                    browser_created_should_install(
                        self.shutting_down,
                        true,
                        tab.browser.is_some(),
                        tab.state == TabState::Hibernated,
                    ),
                    active_generation,
                    generation,
                    captured_bucket,
                    tracked_bucket,
                )
            });
        if !install {
            if captured_bucket == ContextBucket::Bank {
                self.bank_live_browsers.remove(&browser_id);
                self.bank_tracking_since.remove(&browser_id);
            }
            tracing::info!(
                "Closing stale CEF browser for tab {tab_id} (shutdown={}, captured_bucket={:?}, active_generation={:?})",
                self.shutting_down,
                captured_bucket,
                active_generation
            );
            if active_generation == Some(generation) {
                self.tab_active_spawn_generation.remove(&tab_id);
                if self.tab_context_buckets.get(&tab_id) == Some(&captured_bucket) {
                    self.tab_context_buckets.remove(&tab_id);
                }
                self.tab_bridge_tokens.remove(&tab_id);
                self.pending_navigation_checks.remove(&tab_id);
                self.requeue_active_tab_if_wanted(tab_id);
            }
            return BrowserCreatedDisposition::Reject {
                bucket: captured_bucket,
                browser_id,
            };
        }
        self.tab_active_spawn_generation.remove(&tab_id);
        self.tab_browser_generations.insert(tab_id, generation);
        if captured_bucket == ContextBucket::Bank {
            self.track_bank_main_browser(tab_id, browser_id);
            self.bank_tracking_since.insert(browser_id, Instant::now());
        }
        BrowserCreatedDisposition::Install {
            bucket: captured_bucket,
            browser_id,
        }
    }

    fn reject_created_browser(
        &mut self,
        tab_id: u64,
        browser: cef::Browser,
        bucket: Option<ContextBucket>,
    ) {
        let browser_id = browser.identifier();
        if let Some(host) = browser.host() {
            self.pending_browser_closes
                .insert(browser_id, Instant::now());
            if let Some(bucket) = bucket {
                self.pending_browser_close_buckets
                    .insert(browser_id, bucket);
            }
            tracing::info!("Closing rejected CEF browser {browser_id} for tab {tab_id}");
            host.close_browser(1);
        }
        self.bank_live_browsers.remove(&browser_id);
        self.bank_tracking_since.remove(&browser_id);
    }

    fn close_tracked_browser(pending: &mut HashMap<i32, Instant>, browser: cef::Browser) {
        if let Some(host) = browser.host() {
            let view_handle = host.window_handle();
            if !platform_view::cef_handle_is_null(view_handle) {
                unsafe {
                    platform_view::undock_devtools_window(platform_view::cef_handle_as_ptr(
                        view_handle,
                    ));
                }
            }
            pending.insert(browser.identifier(), Instant::now());
            host.close_browser(1);
        }
    }

    /// Move the tab->bucket map out of live tracking so shutdown close loops
    /// still attach the originating bucket to each pending close.
    fn capture_open_tab_buckets(&mut self) -> HashMap<u64, ContextBucket> {
        std::mem::take(&mut self.tab_context_buckets)
    }

    /// Close every live browser while preserving tab metadata for session restore.
    pub fn close_all_browsers(&mut self) {
        self.shutting_down = true;
        self.cancel_all_pending_reputation();
        self.reputation_worker.request_shutdown();
        self.interstitial_by_tab.clear();
        self.interstitial_return_targets.clear();
        self.pending_navigation_returns.clear();
        self.pending_chrome_navigations.clear();
        self.flush_pending_history_titles();
        self.pending_browser_spawns.clear();
        self.pending_navigation_checks.clear();
        self.banking_https_attempts.clear();
        self.banking_certificate_error_toast_tabs.clear();
        // Capture every tab's bucket before clearing the live tracking map so
        // pending-close accounting keeps isolated/Banking cleanup deferred until
        // CEF actually delivers on_before_close.
        let open_buckets = self.capture_open_tab_buckets();
        self.tab_bridge_tokens.clear();
        if let Some(pending) = self.pending_print_dialog.take() {
            pending.callback.cancel();
        }
        self.discard_all_media_permissions();
        let has_bank = self
            .workspaces
            .iter()
            .any(|workspace| Self::is_bank_workspace(workspace.id))
            || self
                .tabs
                .iter()
                .any(|tab| Self::is_bank_workspace(tab.workspace_id))
            || self.workspace_contexts.contains(ContextBucket::Bank)
            || self.bank_cleanup.is_some()
            || self.bank_clear_backend.is_some();
        if has_bank {
            self.cancel_bank_downloads_for_cleanup();
        }
        for tab in &mut self.tabs {
            let close_bucket = open_buckets.get(&tab.id).copied();
            if let Some(devtools_browser) = tab.devtools.docked_browser.take() {
                let devtools_id = devtools_browser.identifier();
                Self::hide_devtools_browser_view(&devtools_browser);
                Self::close_tracked_browser(&mut self.pending_browser_closes, devtools_browser);
                if let Some(bucket) = close_bucket {
                    self.pending_browser_close_buckets
                        .insert(devtools_id, bucket);
                }
            }
            tab.devtools.reset_closed();
            tab.devtools.pending_create = None;
            tab.connection_security = ConnectionSecurity::Unknown;
            if let Some(browser) = tab.browser.take() {
                let browser_id = browser.identifier();
                if let Some(host) = browser.host() {
                    self.pending_browser_closes
                        .insert(browser_id, Instant::now());
                    if let Some(bucket) = close_bucket {
                        self.pending_browser_close_buckets
                            .insert(browser_id, bucket);
                    }
                    tracing::info!("Closing CEF browser for tab {}", tab.id);
                    host.close_browser(1);
                }
            }
        }
        self.tab_active_spawn_generation.clear();
        self.tab_browser_generations.clear();
        self.status_event_sequences.clear();
        self.pending_browser_spawns.clear();
        if has_bank {
            // Banking is discarded like Incognito on exit; its context/cache
            // cleanup runs asynchronously and is awaited (bounded) by the
            // shell shutdown loop before CEF shutdown.
            self.tabs
                .retain(|tab| !Self::is_bank_workspace(tab.workspace_id));
            self.workspaces
                .retain(|workspace| !Self::is_bank_workspace(workspace.id));
            self.bank_site_permissions.clear();
            self.active_tab_by_workspace.remove(&Workspace::BANK_ID);
            if Self::is_bank_workspace(self.active_workspace_id) {
                self.active_workspace_id = self.normal_workspace_fallback();
            }
            self.start_bank_cleanup(Instant::now());
        }
    }

    /// Set or update the parent window view handle (e.g. on window recreation).
    pub fn set_parent_window_view(&mut self, parent_view: *mut std::ffi::c_void) {
        self.parent_window_view = parent_view;
    }

    /// Create a new tab in the active workspace. If `make_active` is true,
    /// focuses the new tab immediately.
    pub fn create_tab(&mut self, url: Option<String>, make_active: bool) -> u64 {
        self.insert_tab(url, None, None, make_active, false)
    }

    /// Open a link in a background tab and start loading it immediately.
    /// Unlike restored tabs, the browser is live; unlike the active tab, its
    /// native child view stays hidden until the user selects it.
    pub fn create_background_tab(&mut self, url: String) -> u64 {
        self.create_background_tab_in_workspace(url, self.active_workspace_id)
    }

    /// Open a background tab in a specific workspace, used by incognito popups.
    fn create_background_tab_in_workspace(&mut self, url: String, workspace_id: u64) -> u64 {
        let id =
            self.insert_tab_in_workspace(Some(url.clone()), None, None, false, false, workspace_id);
        if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == id) {
            tab.state = TabState::Background {
                since: Instant::now(),
            };
        }
        self.queue_browser_spawn(id, url, BrowserSpawnMode::Background);
        self.sync_session();
        id
    }

    /// Insert a tab in the active workspace.
    fn insert_tab(
        &mut self,
        url: Option<String>,
        title: Option<String>,
        index: Option<usize>,
        make_active: bool,
        pinned: bool,
    ) -> u64 {
        self.insert_tab_in_workspace(
            url,
            title,
            index,
            make_active,
            pinned,
            self.active_workspace_id,
        )
    }

    /// Insert a tab in a specific workspace with optional restored title,
    /// position, and pin state.
    fn insert_tab_in_workspace(
        &mut self,
        url: Option<String>,
        title: Option<String>,
        index: Option<usize>,
        make_active: bool,
        pinned: bool,
        workspace_id: u64,
    ) -> u64 {
        let workspace_id = if self.workspaces.iter().any(|w| w.id == workspace_id) {
            workspace_id
        } else {
            self.active_workspace_id
        };
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        if Self::is_private_workspace(workspace_id) {
            self.private_tab_ids.insert(id);
        }
        if Self::is_bank_workspace(workspace_id) {
            self.bank_tab_ids.insert(id);
        }

        let target_url = url.unwrap_or_else(|| self.home_url.clone());
        let at = insertion_index(&self.tabs, workspace_id, index, pinned);

        let tab = Tab {
            id,
            workspace_id,
            url: target_url.clone(),
            title: title.unwrap_or_else(|| "New Tab".to_string()),
            is_loading: false,
            can_go_back: false,
            can_go_forward: false,
            blocked_requests: 0,
            adblock_enabled: Arc::new(AtomicBool::new(true)),
            connection_security: ConnectionSecurity::Unknown,
            pinned,
            state: if make_active {
                TabState::Active
            } else {
                TabState::Hibernated
            },
            browser: None,
            favicon: None,
            devtools: TabDevTools::default(),
        };

        self.tabs.insert(at, tab);

        if make_active {
            self.focus_tab(id);
        } else {
            self.sync_session();
        }

        id
    }

    /// Flip one tab's own ad-blocking switch. The global preference always
    /// wins: while it is off this is a no-op that leaves the tab's stored
    /// choice untouched. The choice is runtime tab state only and survives
    /// reloads, navigations, and hibernation wake for this tab.
    pub fn toggle_tab_adblock(&mut self, tab_id: u64) -> bool {
        if !self.adblock_enabled.load(Ordering::Acquire) {
            return false;
        }
        let Some(tab) = self.tabs.iter_mut().find(|tab| tab.id == tab_id) else {
            return false;
        };
        let enabled = !tab.adblock_enabled.load(Ordering::Acquire);
        tab.adblock_enabled.store(enabled, Ordering::Release);
        tracing::info!(
            "Ad blocking for tab {} is now {}",
            tab_id,
            if enabled { "enabled" } else { "disabled" }
        );
        true
    }

    /// Toggle a tab between the compact pinned section and the normal tabs of
    /// its own workspace.
    pub fn toggle_pin_tab(&mut self, id: u64) {
        let Some(index) = self.tabs.iter().position(|tab| tab.id == id) else {
            return;
        };
        let workspace_id = self.tabs[index].workspace_id;
        let pinned = !self.tabs[index].pinned;
        let mut tab = self.tabs.remove(index);
        tab.pinned = pinned;
        let insert_at = insertion_index(&self.tabs, workspace_id, None, pinned);
        self.tabs.insert(insert_at, tab);
        self.sync_session();
    }

    /// Move an unpinned tab into another workspace while preserving its live
    /// CEF browser and its position in the target workspace's normal tab group.
    pub fn move_tab_to_workspace(&mut self, tab_id: u64, workspace_id: u64) {
        if !self
            .workspaces
            .iter()
            .any(|workspace| workspace.id == workspace_id)
        {
            return;
        }
        let Some(index) = self.tabs.iter().position(|tab| tab.id == tab_id) else {
            return;
        };
        if self.tabs[index].pinned
            || self.tabs[index].workspace_id == workspace_id
            || Self::is_ephemeral_workspace(self.tabs[index].workspace_id)
            || Self::is_ephemeral_workspace(workspace_id)
        {
            return;
        }

        let old_workspace = self.tabs[index].workspace_id;
        let destination_bucket = self.context_bucket_for_workspace(workspace_id);
        let live_bucket = self.tab_context_buckets.get(&tab_id).copied();
        let bucket_changed = live_bucket.is_some_and(|bucket| bucket != destination_bucket);
        let was_active = self.active_tab_id == Some(tab_id);
        let mut tab = self.tabs.remove(index);
        tab.workspace_id = workspace_id;
        let old_url = tab.url.clone();
        if bucket_changed {
            // Moving between storage buckets re-homes the live browser: close
            // it (and DevTools) and respawn it in the destination context if it
            // is active; background tabs wake lazily in the new bucket.
            self.invalidate_tab_spawn(tab_id);
            self.cancel_pending_reputation_for_tab(tab_id);
            self.interstitial_by_tab.remove(&tab_id);
            self.interstitial_return_targets.remove(&tab_id);
            self.pending_navigation_returns.remove(&tab_id);
            self.pending_chrome_navigations.remove(&tab_id);
            self.tab_browser_generations.remove(&tab_id);
            self.tab_bridge_tokens.remove(&tab_id);
            self.discard_media_permissions_for_tab(tab_id);
            self.release_print_resources_for_tab(tab_id);
            let close_bucket = self.tab_context_buckets.remove(&tab_id);
            if let Some(devtools_browser) = tab.devtools.docked_browser.take() {
                let devtools_id = devtools_browser.identifier();
                Self::hide_devtools_browser_view(&devtools_browser);
                Self::close_tracked_browser(&mut self.pending_browser_closes, devtools_browser);
                if let Some(bucket) = close_bucket {
                    self.pending_browser_close_buckets
                        .insert(devtools_id, bucket);
                }
            }
            tab.devtools.reset_closed();
            tab.devtools.pending_create = None;
            if let Some(browser) = tab.browser.take() {
                let browser_id = browser.identifier();
                Self::close_tracked_browser(&mut self.pending_browser_closes, browser);
                if let Some(bucket) = close_bucket {
                    self.pending_browser_close_buckets
                        .insert(browser_id, bucket);
                }
            }
            tab.blocked_requests = 0;
            tab.is_loading = false;
            tab.connection_security = ConnectionSecurity::Unknown;
            self.status_event_sequences.remove(&tab_id);
            if was_active {
                tab.state = TabState::Active;
            } else {
                tab.state = TabState::Hibernated;
            }
        }
        let at = insertion_index(&self.tabs, workspace_id, None, false);
        self.tabs.insert(at, tab);

        if self.active_tab_by_workspace.get(&old_workspace) == Some(&tab_id) {
            self.active_tab_by_workspace.remove(&old_workspace);
            if let Some(fallback) = self
                .tabs
                .iter()
                .find(|candidate| candidate.workspace_id == old_workspace)
                .map(|candidate| candidate.id)
            {
                self.active_tab_by_workspace.insert(old_workspace, fallback);
            }
        }

        if was_active {
            self.active_workspace_id = workspace_id;
            self.active_tab_by_workspace.insert(workspace_id, tab_id);
            if bucket_changed {
                self.queue_browser_spawn(tab_id, old_url, BrowserSpawnMode::ActiveOnly);
            }
            self.show_active_tab_view();
        }
        self.sync_session();
    }

    /// Focus an existing tab by ID. Focusing a tab in another workspace also
    /// switches the visible workspace.
    pub fn focus_tab(&mut self, id: u64) {
        if self.active_tab_id == Some(id) {
            // Already active; ensure child view is positioned
            self.show_active_tab_view();
            return;
        }

        // Validate the target before mutating/hiding the current active tab so
        // a stale tab id (for example a clicked notification from a closed
        // tab) cannot leave the active view hidden.
        let Some(target_workspace) = self
            .tabs
            .iter()
            .find(|t| t.id == id)
            .map(|tab| tab.workspace_id)
        else {
            return;
        };
        let target_is_bank = Self::is_bank_workspace(target_workspace);

        // 1. Hide the old active tab's native view and remember its selection.
        if let Some(old_id) = self.active_tab_id {
            if let Some(old_tab) = self.tabs.iter_mut().find(|t| t.id == old_id) {
                let old_workspace = old_tab.workspace_id;
                self.active_tab_by_workspace.insert(old_workspace, old_id);
                if let Some(ref browser) = old_tab.browser {
                    if let Some(host) = browser.host() {
                        let view_handle = host.window_handle();
                        if !platform_view::cef_handle_is_null(view_handle) {
                            let view_ptr = platform_view::cef_handle_as_ptr(view_handle);
                            if let Err(e) = unsafe { platform_view::hide_view(view_ptr) } {
                                tracing::warn!("Could not hide old tab view: {e}");
                            }
                        }
                    }
                }
                if let Some(ref devtools_browser) = old_tab.devtools.docked_browser {
                    Self::hide_devtools_browser_view(devtools_browser);
                }
                old_tab.state = TabState::Background {
                    since: Instant::now(),
                };
            }
        }

        // 2. Activate target tab and its workspace.

        self.active_tab_id = Some(id);
        self.active_workspace_id = target_workspace;
        self.remember_normal_workspace(target_workspace);
        self.active_tab_by_workspace.insert(target_workspace, id);

        let (target_url, is_hibernated, has_browser) = {
            let tab = match self.tabs.iter_mut().find(|t| t.id == id) {
                Some(t) => t,
                None => return,
            };
            let hib = tab.state == TabState::Hibernated;
            let has_b = tab.browser.is_some();
            tab.state = TabState::Active;
            if hib || !has_b {
                tab.connection_security = ConnectionSecurity::Unknown;
                self.status_event_sequences.remove(&id);
            }
            (tab.url.clone(), hib, has_b)
        };

        if is_hibernated || !has_browser {
            if chrome_pages::is_unsupported_chrome_url(&target_url) && !target_is_bank {
                // Intercept unsupported internal pages before any CEF spawn;
                // keep the tab URL/title while the native explanation owns it.
                self.invalidate_tab_spawn(id);
                self.tab_browser_generations.remove(&id);
                self.show_chrome_page_interstitial(
                    id,
                    target_url,
                    InterstitialKind::UnsupportedChromePage,
                    None,
                );
                self.sync_session();
                return;
            }
            // Wake or spawn CEF browser instance. Any earlier accepted
            // creation for this tab is superseded so its late BrowserCreated
            // cannot win over this wake.
            if is_hibernated || !self.tab_active_spawn_generation.contains_key(&id) {
                self.invalidate_tab_spawn(id);
            }
            self.tab_browser_generations.remove(&id);
            // The actual CEF call is deferred to `tick()` so it never runs inside
            // a winit window event callback (see `pending_browser_spawns`).
            self.queue_browser_spawn(id, target_url, BrowserSpawnMode::ActiveOnly);
        } else {
            // Browser already running — make its view visible and resized
            self.show_active_tab_view();
            if chrome_pages::is_unsupported_chrome_url(&target_url) && !target_is_bank {
                self.show_chrome_page_interstitial(
                    id,
                    target_url,
                    InterstitialKind::UnsupportedChromePage,
                    None,
                );
                self.sync_session();
                return;
            }
        }

        self.sync_session();
    }

    /// Close a tab by ID.
    pub fn close_tab(&mut self, id: u64) {
        let index = match self.tabs.iter().position(|t| t.id == id) {
            Some(i) => i,
            None => return,
        };

        let workspace_id = self.tabs[index].workspace_id;
        if Self::is_private_workspace(workspace_id) {
            self.private_tab_ids.insert(id);
        }
        if Self::is_bank_workspace(workspace_id) {
            self.bank_tab_ids.insert(id);
        }
        let mut tab = self.tabs.remove(index);
        let close_bucket = self.tab_context_buckets.remove(&id);
        self.recently_closed.push(closed_tab_from(&tab, index));
        if self.active_tab_by_workspace.get(&tab.workspace_id) == Some(&id) {
            self.active_tab_by_workspace.remove(&tab.workspace_id);
        }
        self.invalidate_tab_spawn(id);
        self.tab_browser_generations.remove(&id);
        self.pending_find_on_wake.remove(&id);
        self.banking_https_attempts.remove(&id);
        self.banking_certificate_error_toast_tabs.remove(&id);
        self.display_picker_last_enumeration.remove(&id);
        self.tab_bridge_tokens.remove(&id);
        self.address_event_sequences.remove(&id);
        self.title_event_sequences.remove(&id);
        self.status_event_sequences.remove(&id);
        self.find_owners.remove(&id);
        self.find_auth.remove(&id);
        self.find_results.remove(&id);
        self.find_snippets.remove(&id);
        self.find_errors.remove(&id);
        self.cancel_pending_reputation_for_tab(id);
        self.interstitial_by_tab.remove(&id);
        self.interstitial_return_targets.remove(&id);
        self.pending_navigation_returns.remove(&id);
        self.pending_chrome_navigations.remove(&id);
        self.release_print_resources_for_tab(id);
        self.top_frame_urls.remove(&id);
        self.discard_media_permissions_for_tab(id);
        self.requested_favicons.retain(|(tab_id, _)| *tab_id != id);
        self.pending_favicon_urls.remove(&id);
        self.resolved_favicons.remove(&id);
        self.last_favicon_urls.remove(&id);
        self.favicon_preferences.remove(&id);

        if let Some(devtools_browser) = tab.devtools.docked_browser.take() {
            let devtools_id = devtools_browser.identifier();
            Self::hide_devtools_browser_view(&devtools_browser);
            Self::close_tracked_browser(&mut self.pending_browser_closes, devtools_browser);
            if let Some(bucket) = close_bucket {
                self.pending_browser_close_buckets
                    .insert(devtools_id, bucket);
            }
        }
        tab.devtools.reset_closed();
        if let Some(browser) = tab.browser.take() {
            let browser_id = browser.identifier();
            if let Some(host) = browser.host() {
                self.pending_browser_closes
                    .insert(browser_id, Instant::now());
                if let Some(bucket) = close_bucket {
                    self.pending_browser_close_buckets
                        .insert(browser_id, bucket);
                }
                host.close_browser(1);
            }
        }

        // Start ephemeral-workspace cleanup only after the tab's pending spawn
        // and browser/DevTools closes have been initiated, so the first CEF
        // cleanup step is deferred until those resources actually release.
        let private_workspace_closed = self.cleanup_private_workspace_if_empty(workspace_id);
        let bank_workspace_closed = self.cleanup_bank_workspace_if_empty(workspace_id);

        if self.active_tab_id == Some(id) {
            self.active_tab_id = None;
            if self.tabs.is_empty() {
                // All tabs closed — open a default tab in the current workspace.
                self.create_tab(None, true);
            } else {
                // Stay in the same workspace when possible. Tabs are grouped by
                // workspace, so the global nearest index can otherwise land in
                // the next workspace after closing that workspace's last tab.
                let same_workspace: Vec<(usize, u64)> = self
                    .tabs
                    .iter()
                    .enumerate()
                    .filter(|(_, tab)| tab.workspace_id == workspace_id)
                    .map(|(i, tab)| (i, tab.id))
                    .collect();
                if same_workspace.is_empty() && (private_workspace_closed || bank_workspace_closed)
                {
                    // Incognito/Banking is gone, so return to the normal space
                    // that was visible before it rather than opening there.
                    let fallback = self
                        .tabs
                        .iter()
                        .find(|tab| tab.workspace_id == self.active_workspace_id)
                        .map(|tab| tab.id);
                    if let Some(id) = fallback {
                        self.focus_tab(id);
                    } else {
                        self.create_tab(None, true);
                    }
                } else if same_workspace.is_empty() {
                    // The workspace still exists but has no tabs left; open a
                    // fresh one there instead of silently jumping workspaces.
                    self.create_tab(None, true);
                } else {
                    let new_id = same_workspace
                        .into_iter()
                        .min_by_key(|(i, _)| i.abs_diff(index))
                        .map(|(_, tab_id)| tab_id)
                        .unwrap_or_else(|| self.tabs[0].id);
                    self.focus_tab(new_id);
                }
            }
        } else {
            self.sync_session();
        }
    }

    /// Hibernate a single background tab (rule: never hibernate active_tab_id).
    /// Returns `true` when the tab state actually changed.
    pub fn hibernate_tab(&mut self, id: u64) -> bool {
        if self.active_tab_id == Some(id) {
            return false;
        }

        if self
            .tabs
            .iter()
            .find(|tab| tab.id == id)
            .is_none_or(|tab| tab.state == TabState::Hibernated)
        {
            return false;
        }

        self.invalidate_tab_spawn(id);
        self.cancel_pending_reputation_for_tab(id);
        self.interstitial_by_tab.remove(&id);
        self.interstitial_return_targets.remove(&id);
        self.pending_navigation_returns.remove(&id);
        self.pending_chrome_navigations.remove(&id);
        self.tab_browser_generations.remove(&id);
        self.tab_bridge_tokens.remove(&id);
        let close_bucket = self.tab_context_buckets.remove(&id);
        self.discard_media_permissions_for_tab(id);
        if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == id) {
            tracing::info!("Hibernating tab {} ({})", id, tab.title);
            if let Some(devtools_browser) = tab.devtools.docked_browser.take() {
                let devtools_id = devtools_browser.identifier();
                Self::hide_devtools_browser_view(&devtools_browser);
                Self::close_tracked_browser(&mut self.pending_browser_closes, devtools_browser);
                if let Some(bucket) = close_bucket {
                    self.pending_browser_close_buckets
                        .insert(devtools_id, bucket);
                }
            }
            tab.devtools.reset_closed();
            tab.devtools.pending_create = None;
            if let Some(browser) = tab.browser.take() {
                let browser_id = browser.identifier();
                if let Some(host) = browser.host() {
                    self.pending_browser_closes
                        .insert(browser_id, Instant::now());
                    if let Some(bucket) = close_bucket {
                        self.pending_browser_close_buckets
                            .insert(browser_id, bucket);
                    }
                    host.close_browser(1);
                }
            }

            tab.state = TabState::Hibernated;
            tab.blocked_requests = 0;
            tab.is_loading = false;
            tab.connection_security = ConnectionSecurity::Unknown;
            self.status_event_sequences.remove(&id);
            self.release_print_resources_for_tab(id);
            self.sync_session();
            true
        } else {
            false
        }
    }

    /// Hibernate all background tabs immediately. Returns `true` when at least
    /// one tab changed state.
    pub fn hibernate_all_background(&mut self) -> bool {
        let active = self.active_tab_id;
        let to_hibernate: Vec<u64> = self
            .tabs
            .iter()
            .filter(|t| Some(t.id) != active && t.state != TabState::Hibernated)
            .map(|t| t.id)
            .collect();

        let mut changed = false;
        for id in to_hibernate {
            changed |= self.hibernate_tab(id);
        }
        changed
    }

    /// Bookmark a tab in a folder named after the tab's workspace.
    pub fn add_bookmark(&mut self, tab_id: u64) {
        let Some(tab) = self.tabs.iter().find(|tab| tab.id == tab_id) else {
            return;
        };
        let workspace_id = tab.workspace_id;
        if Self::is_bank_workspace(workspace_id) {
            tracing::info!("Bookmarks are disabled in the Banking workspace");
            return;
        }
        if Self::is_private_workspace(workspace_id) {
            tracing::info!("Bookmarks are disabled in the incognito space");
            return;
        }
        if chrome_pages::is_unsupported_chrome_url(&tab.url) {
            tracing::info!("Unsupported chrome:// pages cannot be bookmarked");
            return;
        }
        let folder = self.workspace_name(workspace_id);
        let url = tab.url.clone();
        let title = tab.title.clone();

        if let Some(existing) = self
            .bookmarks
            .iter_mut()
            .find(|bookmark| bookmark.workspace_id == workspace_id && bookmark.url == url)
        {
            existing.title = title.clone();
            existing.folder = folder.clone();
        } else {
            self.bookmarks.push(BookmarkItem {
                id: -1,
                workspace_id,
                url: url.clone(),
                title: title.clone(),
                folder: folder.clone(),
            });
        }

        if let Some(storage) = self.storage.as_ref() {
            storage.add_bookmark(workspace_id, url, title, folder);
        }
    }

    /// Apply edits to an existing bookmark, including moving it to a folder.
    pub fn save_bookmark(
        &mut self,
        original_workspace_id: u64,
        original_url: String,
        workspace_id: u64,
        url: String,
        title: String,
        folder: String,
    ) {
        if Self::is_ephemeral_workspace(original_workspace_id)
            || Self::is_ephemeral_workspace(workspace_id)
        {
            return;
        }
        let Some(index) = self.bookmarks.iter().position(|bookmark| {
            bookmark.workspace_id == original_workspace_id && bookmark.url == original_url
        }) else {
            return;
        };
        // The row being edited is allowed to already have this URL; only a
        // *different* row in the target workspace would violate the
        // (workspace_id, url) uniqueness constraint in SQLite.
        let moves_to_existing = self
            .bookmarks
            .iter()
            .enumerate()
            .any(|(other_index, bookmark)| {
                other_index != index && bookmark.workspace_id == workspace_id && bookmark.url == url
            });
        if moves_to_existing {
            tracing::warn!(
                "Bookmark {url} already exists in workspace {workspace_id}; keeping the original"
            );
            return;
        }

        let id = self.bookmarks[index].id;
        self.bookmarks[index] = BookmarkItem {
            id,
            workspace_id,
            url: url.clone(),
            title: title.clone(),
            folder: folder.clone(),
        };
        if let Some(storage) = self.storage.as_ref() {
            storage.save_bookmark(
                original_workspace_id,
                original_url,
                workspace_id,
                url,
                title,
                folder,
            );
        }
    }

    /// Remove a bookmark without touching the page it points to.
    pub fn delete_bookmark(&mut self, workspace_id: u64, url: String) {
        if Self::is_ephemeral_workspace(workspace_id) {
            return;
        }
        let Some(index) = self
            .bookmarks
            .iter()
            .position(|bookmark| bookmark.workspace_id == workspace_id && bookmark.url == url)
        else {
            return;
        };
        self.bookmarks.remove(index);
        if let Some(storage) = self.storage.as_ref() {
            storage.delete_bookmark(workspace_id, url);
        }
    }

    /// Open a bookmark in whichever workspace is currently visible.
    pub fn open_bookmark(&mut self, url: String) {
        if self.reject_bank_chrome_target(&url) {
            return;
        }
        self.create_tab(Some(url), true);
    }

    fn reject_bank_chrome_target(&mut self, url: &str) -> bool {
        if Self::is_bank_workspace(self.active_workspace_id) && chrome_pages::is_chrome_url(url) {
            self.queue_bank_toast(
                ToastKind::Error,
                "Banking",
                "Banking blocked a navigation with an unapproved scheme (chrome)".to_string(),
            );
            return true;
        }
        false
    }

    /// Resize the page content rect and adjust the active page view.
    pub fn resize(&mut self, rect: ContentRect) {
        if self.content_rect == rect {
            return;
        }
        tracing::info!("Page content rect changed: {:?}", rect);
        self.content_rect = rect;
        self.resize_active_tab_view();
    }

    /// Store the docked DevTools view rect and align the active docked view.
    pub fn set_devtools_rect(&mut self, rect: ContentRect) {
        if self.devtools_rect == rect {
            return;
        }
        self.devtools_rect = rect;
        self.resize_active_devtools_view();
    }

    /// True when the active tab has a docked (embedded) DevTools panel open.
    pub fn active_devtools_docked(&self) -> bool {
        self.active_tab_id
            .and_then(|id| self.tabs.iter().find(|tab| tab.id == id))
            .is_some_and(|tab| tab.devtools.docked)
    }

    pub fn content_covered(&self) -> bool {
        self.content_covered
    }

    /// Hide native page/DevTools views while the opaque Settings page owns the
    /// content area, and restore the active view pair when it closes.
    pub fn set_content_covered(&mut self, covered: bool) {
        if self.content_covered == covered {
            return;
        }
        self.content_covered = covered;
        if covered {
            self.hide_active_tab_view();
            self.hide_active_devtools_view();
        } else {
            self.show_active_tab_view();
        }
    }

    /// Drop any not-yet-spawned browser and navigation watchdog for a tab that
    /// is being closed or hibernated.
    fn cancel_pending_browser_spawn(&mut self, tab_id: u64) {
        self.pending_browser_spawns
            .retain(|(id, _, _)| *id != tab_id);
        self.pending_navigation_checks.remove(&tab_id);
    }

    /// Drop queued spawns and invalidate any already-accepted CEF creation for
    /// this tab so its late `BrowserCreated` is closed instead of installed.
    fn invalidate_tab_spawn(&mut self, tab_id: u64) {
        self.cancel_pending_browser_spawn(tab_id);
        self.tab_active_spawn_generation.remove(&tab_id);
        self.find_auth.remove(&tab_id);
    }

    /// Update the adblocker's IO-thread view of a tab's top-level URL.
    fn set_top_frame_url(&self, tab_id: u64, url: &str) {
        if let Some(shared) = self.top_frame_urls.get(&tab_id) {
            shared.store(url);
        }
    }

    /// Load the accepted HTTPS URL into the tab's live main frame, or record
    /// the load through the test-only frame seam when no CEF browser exists.
    fn load_banking_upgrade_url(&mut self, tab_id: u64, accepted_url: &str) -> bool {
        #[cfg(test)]
        if self.banking_upgrade_frame_seam.contains(&tab_id) {
            self.banking_upgrade_frame_loads
                .push((tab_id, accepted_url.to_string()));
            return true;
        }
        let frame = self
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .and_then(|tab| tab.browser.as_ref())
            .and_then(|browser| browser.main_frame());
        if let Some(frame) = frame {
            let cef_url = CefString::from(accepted_url);
            frame.load_url(Some(&cef_url));
            true
        } else {
            false
        }
    }

    /// Load the HTTPS replacement for a Banking plain-HTTP navigation that
    /// the request handler cancelled on the UI thread.
    fn handle_banking_https_upgrade(&mut self, tab_id: u64, url: &str) {
        // Guard first: non-Banking events must not mutate any tab state,
        // attempts, watchdogs, top-frame URLs, spawns, or toasts.
        #[cfg(test)]
        let frame_seam_live = self.banking_upgrade_frame_seam.contains(&tab_id);
        let Some((is_bank, has_live_frame)) =
            self.tabs.iter().find(|tab| tab.id == tab_id).map(|tab| {
                let has_live_frame = tab
                    .browser
                    .as_ref()
                    .and_then(|browser| browser.main_frame())
                    .is_some();
                #[cfg(test)]
                let has_live_frame = has_live_frame || frame_seam_live;
                (Self::is_bank_workspace(tab.workspace_id), has_live_frame)
            })
        else {
            return;
        };
        if !is_bank {
            tracing::debug!("Ignoring Banking HTTPS upgrade for non-Banking tab {tab_id}");
            return;
        }
        let Some(accepted_url) = normalize_banking_https_target(url) else {
            tracing::warn!("Ignoring non-HTTPS Banking upgrade target for tab {tab_id}");
            return;
        };
        let attempts = self
            .banking_https_attempts
            .get(&tab_id)
            .copied()
            .unwrap_or(0);
        if attempts >= MAX_BANKING_HTTPS_UPGRADE_ATTEMPTS {
            tracing::warn!(
                "Banking stopped HTTPS upgrades for tab {tab_id} after {attempts} consecutive attempts"
            );
            self.queue_bank_toast(
                ToastKind::Error,
                "Banking",
                format!(
                    "Banking stopped repeated insecure navigation upgrades after {MAX_BANKING_HTTPS_UPGRADE_ATTEMPTS} attempts"
                ),
            );
            return;
        }
        // Count only after the Bank guard, cap check, and accepted HTTPS
        // target validation all pass. An accepted upgrade starts a new
        // navigation, so the per-navigation certificate-error toast marker
        // resets with it.
        self.banking_https_attempts
            .insert(tab_id, attempts.saturating_add(1));
        self.banking_certificate_error_toast_tabs.remove(&tab_id);
        if has_live_frame {
            // Retarget the initial-navigation watchdog only when its HTTP
            // target upgrades to the accepted HTTPS URL.
            if let Some(check) = self.pending_navigation_checks.get_mut(&tab_id) {
                retarget_pending_http_target(&mut check.target_url, &accepted_url);
            }
            self.set_top_frame_url(tab_id, &accepted_url);
            if let Some(tab) = self.tabs.iter_mut().find(|tab| tab.id == tab_id) {
                tab.url = accepted_url.clone();
            }
            if self.load_banking_upgrade_url(tab_id, &accepted_url) {
                banking::log_banking_navigation_upgraded(tab_id, &accepted_url);
            }
            return;
        }

        // Missing browser or main frame: release any unusable handles and
        // Bank tracking, reset DevTools/tokens/spawn generation, and queue an
        // HTTPS replacement spawn. Recovery counts toward the same attempt cap.
        let close_bucket = self.tab_context_buckets.remove(&tab_id);
        self.invalidate_tab_spawn(tab_id);
        self.tab_browser_generations.remove(&tab_id);
        self.status_event_sequences.remove(&tab_id);
        self.tab_bridge_tokens.remove(&tab_id);
        self.discard_media_permissions_for_tab(tab_id);
        self.release_print_resources_for_tab(tab_id);
        self.untrack_bank_main_browser(tab_id, None);
        self.untrack_bank_devtools_browser(tab_id, None);
        let now = Instant::now();
        let active = self.active_tab_id == Some(tab_id);
        let recovered_url = {
            let Some(tab) = self.tabs.iter_mut().find(|tab| tab.id == tab_id) else {
                return;
            };
            if let Some(devtools_browser) = tab.devtools.docked_browser.take() {
                let devtools_id = devtools_browser.identifier();
                Self::hide_devtools_browser_view(&devtools_browser);
                Self::close_tracked_browser(&mut self.pending_browser_closes, devtools_browser);
                if let Some(bucket) = close_bucket {
                    if self.pending_browser_closes.contains_key(&devtools_id) {
                        self.pending_browser_close_buckets
                            .insert(devtools_id, bucket);
                    }
                }
            }
            tab.devtools.reset_closed();
            tab.devtools.pending_create = None;
            if let Some(browser) = tab.browser.take() {
                let browser_id = browser.identifier();
                Self::close_tracked_browser(&mut self.pending_browser_closes, browser);
                if let Some(bucket) = close_bucket {
                    if self.pending_browser_closes.contains_key(&browser_id) {
                        self.pending_browser_close_buckets
                            .insert(browser_id, bucket);
                    }
                }
            }
            tab.connection_security = ConnectionSecurity::Unknown;
            tab.url = accepted_url.clone();
            if active {
                tab.state = TabState::Active;
            } else if tab.state == TabState::Hibernated {
                // Avoid the drain skip for hibernated tabs while preserving
                // background wake semantics.
                tab.state = TabState::Background { since: now };
            }
            tab.url.clone()
        };
        self.set_top_frame_url(tab_id, &recovered_url);
        let mode = if active {
            BrowserSpawnMode::ActiveOnly
        } else {
            BrowserSpawnMode::Background
        };
        let recovered_target = banking::redact_banking_url(&recovered_url);
        tracing::warn!(
            "Recovering missing Banking browser/main frame for tab {tab_id}: scheme={} host={} reason=missing-browser-or-main-frame",
            recovered_target.scheme,
            recovered_target.host
        );
        self.queue_browser_spawn(tab_id, recovered_url, mode);
    }

    /// Flush coalesced document.title history updates at most once per
    /// watchdog tick so page-driven title changes cannot flood SQLite.
    fn flush_pending_history_titles(&mut self) -> bool {
        if self.pending_history_titles.is_empty() {
            return false;
        }
        let pending = std::mem::take(&mut self.pending_history_titles);
        let Some(storage) = self.storage.as_ref() else {
            return false;
        };
        for (_, (url, title)) in pending {
            if chrome_pages::is_chrome_url(&url) {
                continue;
            }
            storage.update_history_title(url, title);
        }
        true
    }

    /// Queue a browser creation request for the next `about_to_wait` tick.
    fn queue_browser_spawn(&mut self, tab_id: u64, url: String, mode: BrowserSpawnMode) {
        if self.shutting_down {
            return;
        }
        if let Some((_, pending_url, pending_mode)) = self
            .pending_browser_spawns
            .iter_mut()
            .find(|(id, _, _)| *id == tab_id)
        {
            *pending_url = url;
            *pending_mode = mode;
            return;
        }
        let is_bank = self.bank_tab_ids.contains(&tab_id)
            || self
                .tabs
                .iter()
                .find(|tab| tab.id == tab_id)
                .is_some_and(|tab| Self::is_bank_workspace(tab.workspace_id));
        if is_bank {
            tracing::info!(
                "Queued {mode:?} browser spawn for tab {tab_id}: {}",
                banking::banking_log_target(&url)
            );
        } else {
            tracing::info!("Queued {mode:?} browser spawn for tab {tab_id} ({url})");
        }
        self.pending_browser_spawns.push_back((tab_id, url, mode));
    }

    /// Create queued browsers on the UI thread, outside winit window events.
    /// Returns `true` when at least one browser creation was attempted.
    fn drain_browser_spawns(&mut self) -> bool {
        if self.shutting_down {
            self.pending_browser_spawns.clear();
            return false;
        }
        let mut spawned = false;
        let mut examined = 0;
        let initial_len = self.pending_browser_spawns.len();
        while examined < initial_len {
            examined += 1;
            let Some((tab_id, mut url, mode)) = self.pending_browser_spawns.pop_front() else {
                break;
            };
            let still_needed = self.tabs.iter().any(|tab| {
                tab.id == tab_id
                    && tab.browser.is_none()
                    && tab.state != TabState::Hibernated
                    && mode.allows(Some(tab_id) == self.active_tab_id)
            });
            if !still_needed {
                tracing::info!("Skipping stale browser spawn for tab {tab_id}");
                continue;
            }
            let is_bank = self
                .tabs
                .iter()
                .find(|tab| tab.id == tab_id)
                .is_some_and(|tab| Self::is_bank_workspace(tab.workspace_id));
            if !is_bank && chrome_pages::is_unsupported_chrome_url(&url) {
                tracing::info!(
                    "Intercepting unsupported chrome:// browser spawn for tab {tab_id}: {url}"
                );
                self.show_chrome_page_interstitial(
                    tab_id,
                    url,
                    InterstitialKind::UnsupportedChromePage,
                    None,
                );
                spawned = true;
                continue;
            }
            if !is_bank && chrome_pages::is_supported_chrome_url(&url) {
                self.record_pending_chrome_navigation(tab_id, &url, None);
            }
            if is_bank {
                // Validate and normalize the Banking target before acquiring
                // a context, writing the pending check/tab URL, or creating CEF.
                match normalize_banking_spawn_url(&url) {
                    Ok(normalized) => {
                        if normalized != url {
                            tracing::info!(
                                "Normalizing Banking spawn URL for tab {tab_id}: {}",
                                banking::banking_log_target(&normalized)
                            );
                            if let Some(check) = self.pending_navigation_checks.get_mut(&tab_id) {
                                retarget_pending_http_target(&mut check.target_url, &normalized);
                            }
                            if let Some(tab) = self.tabs.iter_mut().find(|tab| tab.id == tab_id) {
                                tab.url = normalized.clone();
                            }
                            self.set_top_frame_url(tab_id, &normalized);
                            url = normalized;
                        }
                    }
                    Err(reason) => {
                        tracing::error!("Refusing Banking spawn for tab {tab_id}: {reason}");
                        self.invalidate_tab_spawn(tab_id);
                        self.queue_bank_toast(ToastKind::Error, "Banking", reason);
                        continue;
                    }
                }
                match self.acquire_bank_context(Instant::now()) {
                    Ok(Some(_)) => {}
                    Ok(None) => {
                        // Context initialization or cleanup is pending; keep
                        // the spawn queued so the tab stays retryable without
                        // exposing an unguarded browser, while still allowing
                        // other workspaces' queued spawns to proceed.
                        self.pending_browser_spawns.push_back((tab_id, url, mode));
                        continue;
                    }
                    Err(error) => {
                        tracing::error!("Refusing Banking spawn for tab {tab_id}: {error}");
                        // Fail closed while the context remains unavailable;
                        // keep the spawn queued without creating a browser.
                        self.pending_browser_spawns.push_back((tab_id, url, mode));
                        continue;
                    }
                }
            }
            self.pending_navigation_checks.insert(
                tab_id,
                PendingNavigationCheck {
                    target_url: url.clone(),
                    deadline: Instant::now()
                        + next_navigation_retry_delay(0).unwrap_or(Duration::from_secs(1)),
                    attempt: 0,
                },
            );
            let created = self.spawn_browser(
                tab_id,
                &url,
                mode == BrowserSpawnMode::Background || self.content_covered,
            );
            spawned |= created;
        }
        spawned
    }

    /// Reissue an initial navigation only when no commit was observed and the
    /// main frame is still blank. This avoids racing CEF's own navigation.
    fn retry_blank_initial_navigations(&mut self, now: Instant) {
        let due: Vec<u64> = self
            .pending_navigation_checks
            .iter()
            .filter_map(|(tab_id, check)| (check.deadline <= now).then_some(*tab_id))
            .collect();

        for tab_id in due {
            if self
                .pending_reputation_checks
                .values()
                .any(|pending| pending.tab_id == tab_id)
            {
                if let Some(check) = self.pending_navigation_checks.get_mut(&tab_id) {
                    check.deadline = now + Duration::from_millis(750);
                }
                continue;
            }
            let Some(check) = self.pending_navigation_checks.get(&tab_id).cloned() else {
                continue;
            };
            let Some(tab) = self.tabs.iter().find(|tab| tab.id == tab_id) else {
                self.pending_navigation_checks.remove(&tab_id);
                continue;
            };
            if tab.state == TabState::Hibernated {
                self.pending_navigation_checks.remove(&tab_id);
                continue;
            }
            let Some(frame) = tab
                .browser
                .as_ref()
                .and_then(|browser| browser.main_frame())
            else {
                // Browser creation may still be in flight; keep the check
                // without spending a retry attempt. If no creation is pending,
                // drop the orphaned watchdog instead of spinning forever.
                if self.pending_browser_creates > 0 {
                    if let Some(pending) = self.pending_navigation_checks.get_mut(&tab_id) {
                        pending.deadline = now + Duration::from_millis(750);
                    }
                } else {
                    self.pending_navigation_checks.remove(&tab_id);
                }
                continue;
            };
            let current_url = CefString::from(&frame.url()).to_string();
            let is_bank = Self::is_bank_workspace(tab.workspace_id);
            let logged_current = if is_bank {
                banking::banking_log_target(&current_url)
            } else {
                current_url.clone()
            };
            if !needs_initial_navigation(&current_url, &check.target_url) {
                tracing::info!("Initial navigation committed for tab {tab_id}: {logged_current}");
                self.pending_navigation_checks.remove(&tab_id);
                continue;
            }

            let target = CefString::from(check.target_url.as_str());
            frame.load_url(Some(&target));
            tracing::warn!(
                "Reissued initial navigation for tab {tab_id} (attempt {}, frame was '{logged_current}')",
                check.attempt + 1
            );

            let next_attempt = check.attempt + 1;
            if let Some(delay) = next_navigation_retry_delay(next_attempt) {
                self.pending_navigation_checks.insert(
                    tab_id,
                    PendingNavigationCheck {
                        target_url: check.target_url,
                        deadline: now + delay,
                        attempt: next_attempt,
                    },
                );
            } else {
                self.pending_navigation_checks.remove(&tab_id);
                tracing::error!(
                    "Initial navigation still blank for tab {tab_id} after {} retries",
                    check.attempt + 1
                );
            }
        }
    }

    /// Spawns a CEF browser for a specific tab ID. `hidden` keeps a
    /// middle-clicked background tab from flashing over the active page.
    /// Returns `true` when CEF accepted the creation request.
    fn spawn_browser(&mut self, tab_id: u64, url: &str, hidden: bool) -> bool {
        if self.shutting_down {
            return false;
        }
        // Every browser receives an explicit request context selected by its
        // workspace's effective storage mode (or the ephemeral private bucket).
        // Missing contexts fail closed; CEF's persistent global context is
        // never used as a fallback.
        let Some((workspace_id, tab_adblock_enabled)) = self
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .map(|tab| (tab.workspace_id, Arc::clone(&tab.adblock_enabled)))
        else {
            tracing::error!("Refusing to spawn browser for missing tab {tab_id}");
            self.pending_navigation_checks.remove(&tab_id);
            return false;
        };
        // A new browser lifecycle always starts Unknown until that generation
        // reports its visible entry status.
        if let Some(tab) = self.tabs.iter_mut().find(|tab| tab.id == tab_id) {
            tab.connection_security = ConnectionSecurity::Unknown;
        }
        self.tab_browser_generations.remove(&tab_id);
        let bucket = self.context_bucket_for_workspace(workspace_id);
        let mut normalized_banking_url: Option<String> = None;
        if bucket == ContextBucket::Bank {
            match normalize_banking_spawn_url(url) {
                Ok(normalized) => {
                    if normalized != url {
                        normalized_banking_url = Some(normalized);
                    }
                }
                Err(reason) => {
                    tracing::error!("Refusing to spawn banking browser for tab {tab_id}: {reason}");
                    self.invalidate_tab_spawn(tab_id);
                    self.queue_bank_toast(ToastKind::Error, "Banking", reason);
                    return false;
                }
            }
        }
        let url = normalized_banking_url.as_deref().unwrap_or(url);
        if let Some(normalized) = normalized_banking_url.as_deref() {
            if let Some(check) = self.pending_navigation_checks.get_mut(&tab_id) {
                retarget_pending_http_target(&mut check.target_url, normalized);
            }
            if let Some(tab) = self.tabs.iter_mut().find(|tab| tab.id == tab_id) {
                tab.url = normalized.to_string();
            }
            self.set_top_frame_url(tab_id, normalized);
            tracing::info!(
                "Normalizing Banking spawn URL for tab {tab_id}: {}",
                banking::banking_log_target(normalized)
            );
        }
        let mut context = if bucket == ContextBucket::Bank {
            match self.acquire_bank_context(Instant::now()) {
                Ok(Some(context)) => context,
                Ok(None) => {
                    self.pending_navigation_checks.remove(&tab_id);
                    return false;
                }
                Err(error) => {
                    tracing::error!("Refusing to spawn banking browser for tab {tab_id}: {error}");
                    self.pending_navigation_checks.remove(&tab_id);
                    return false;
                }
            }
        } else {
            match self.resolve_workspace_context(bucket) {
                Ok(context) => context,
                Err(error) => {
                    tracing::error!(
                        "Refusing to spawn browser for tab {tab_id} in {bucket}: {error}"
                    );
                    self.pending_navigation_checks.remove(&tab_id);
                    return false;
                }
            }
        };
        // Each browser gets a one-way channel for the latest native print
        // options. CEF's Linux print handler drains it on the UI thread when
        // the print-ready PDF is ready, without sharing a mutable lock.
        let (print_options_sender, print_options_receiver) =
            crossbeam_channel::unbounded::<PrintOptions>();
        self.print_options_senders
            .insert(tab_id, print_options_sender);
        let top_frame_url = adblocker::FirstPartyUrl::new(url);
        self.top_frame_urls
            .insert(tab_id, Arc::clone(&top_frame_url));
        let find_owner = *self
            .find_owners
            .entry(tab_id)
            .or_insert_with(find::fresh_bridge_token);
        // Starts at 0 until on_load_end installs a fresh per-load shim token;
        // bridge messages before that point are rejected by the client.
        let bridge_token = Arc::new(AtomicU64::new(0));
        self.tab_bridge_tokens
            .insert(tab_id, Arc::clone(&bridge_token));
        let generation = self.next_spawn_generation;
        self.next_spawn_generation = self.next_spawn_generation.wrapping_add(1).max(1);
        let mut client = client::create_tab_client(
            tab_id,
            generation,
            find_owner,
            bridge_token,
            bucket,
            self.event_sender.clone(),
            self.adblock_engine.clone(),
            Arc::clone(&self.adblock_enabled),
            tab_adblock_enabled,
            top_frame_url,
            self.download_preferences.clone(),
            print_options_receiver,
        );
        let bounds = cef_window_bounds(self.content_rect);
        // CEF exposes different parent fields and handle types per platform.
        // `set_as_child` writes `parent_window` on Windows/Linux and
        // `parent_view` on macOS; Linux uses an XID instead of a pointer.
        let parent_handle = platform_view::ptr_as_cef_handle(self.parent_window_view);
        let mut window_info = cef::WindowInfo::default().set_as_child(parent_handle, &bounds);
        window_info.windowless_rendering_enabled = 0;
        // Keep the embedded child view on Alloy style. Chrome style is the
        // CEF 156 default, but its display-capture flow can capture the whole
        // desktop without offering the screen/window picker. Alloy style is
        // supported with a client-provided parent view and preserves native
        // child-window compositing plus CEF's media callbacks.
        window_info.runtime_style = cef::RuntimeStyle::ALLOY;

        #[cfg(target_os = "macos")]
        {
            window_info.hidden = if hidden { 1 } else { 0 };
        }
        #[cfg(target_os = "windows")]
        {
            if hidden {
                use windows_sys::Win32::UI::WindowsAndMessaging::WS_VISIBLE;
                window_info.style &= !WS_VISIBLE;
            }
        }
        #[cfg(target_os = "linux")]
        {
            // CEF's Linux WindowInfo has no hidden flag. The BrowserCreated
            // handler unmaps the X11 child before it can become visible.
            let _ = hidden;
        }

        let cef_url = cef::CefString::from(url);
        let browser_settings = cef::BrowserSettings::default();

        let success = cef::browser_host_create_browser(
            Some(&window_info),
            Some(&mut client),
            Some(&cef_url),
            Some(&browser_settings),
            None,
            Some(&mut context),
        );

        let created = success == 1;
        if created {
            let now = Instant::now();
            self.pending_browser_creates = self.pending_browser_creates.saturating_add(1);
            self.pending_browser_create_info.insert(
                generation,
                PendingBrowserCreate {
                    tab_id,
                    bucket,
                    since: now,
                },
            );
            self.tab_active_spawn_generation.insert(tab_id, generation);
            self.tab_context_buckets.insert(tab_id, bucket);
            if bucket == ContextBucket::Bank {
                self.bank_spawn_tabs.insert(tab_id);
                self.bank_pending_creates = self.bank_pending_creates.saturating_add(1);
            }
            let logged_url = if bucket == ContextBucket::Bank {
                banking::banking_log_target(url)
            } else {
                url.to_string()
            };
            tracing::info!(
                "Spawned browser for tab {} (url: {}, generation: {})",
                tab_id,
                logged_url,
                generation
            );
        } else {
            tracing::error!("cef::browser_host_create_browser failed for tab {}", tab_id);
            self.tab_active_spawn_generation.remove(&tab_id);
            self.tab_context_buckets.remove(&tab_id);
            self.tab_bridge_tokens.remove(&tab_id);
            self.pending_navigation_checks.remove(&tab_id);
        }
        created
    }

    /// Ask CEF to download favicon bitmaps. Called on the main UI thread only;
    /// the callback sends the decoded pixels back over the existing channel.
    fn request_favicon_downloads(&mut self, tab_id: u64, urls: Vec<String>) {
        let host = self
            .tabs
            .iter()
            .find(|t| t.id == tab_id)
            .and_then(|t| t.browser.as_ref())
            .and_then(|browser| browser.host());

        let Some(host) = host else {
            self.pending_favicon_urls
                .entry(tab_id)
                .or_default()
                .extend(urls);
            return;
        };

        for url in urls {
            if url.is_empty() || !self.requested_favicons.insert((tab_id, url.clone())) {
                continue;
            }

            let cef_url = cef::CefString::from(url.as_str());
            let mut callback = create_favicon_download_callback(tab_id, self.event_sender.clone());
            host.download_image(Some(&cef_url), 1, 64, 0, Some(&mut callback));
        }
    }

    /// Open or focus DevTools for a tab. New DevTools start docked in the
    /// bottom HUD; an already windowed instance is focused by calling
    /// `show_dev_tools` again.
    fn show_dev_tools(&mut self, tab_id: u64) {
        if self.shutting_down {
            return;
        }
        let Some((browser, docked, windowed, pending)) =
            self.tabs.iter().find(|tab| tab.id == tab_id).map(|tab| {
                (
                    tab.browser.clone(),
                    tab.devtools.docked,
                    tab.devtools.windowed,
                    tab.devtools.pending_create.is_some(),
                )
            })
        else {
            return;
        };
        let is_bank_tab = self
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .is_some_and(|tab| Self::is_bank_workspace(tab.workspace_id));
        let Some(host) = browser.and_then(|browser| browser.host()) else {
            return;
        };
        if pending {
            tracing::info!("DevTools creation already pending for tab {tab_id}");
            return;
        }
        if docked {
            tracing::info!("DevTools already docked for tab {tab_id}");
            return;
        }
        if windowed {
            let window_info = Self::windowed_devtools_window_info();
            host.show_dev_tools(Some(&window_info), None, None, None);
            tracing::info!("Focused DevTools window for tab {tab_id}");
            return;
        }

        if !platform_view::supports_docked_devtools() {
            // CEF 158 DevTools popups are Chrome-style only and cannot be
            // reparented as CEF child views. Platforms without a native
            // child-window dock backend open DevTools in its own window.
            self.request_windowed_dev_tools(tab_id);
            return;
        }
        // DevTools must be Chrome style: never set ALLOY or a CEF parent
        // handle here (macOS CEF logs "Alloy style is not supported" and
        // crashes). Create its normal top-level window, then dock that
        // NSWindow under the bottom HUD once CEF reports DevToolsCreated.
        let window_info = Self::windowed_devtools_window_info();
        let mut client = client::create_dev_tools_client(tab_id, self.event_sender.clone());
        host.show_dev_tools(Some(&window_info), Some(&mut client), None, None);
        if is_bank_tab {
            self.bank_pending_devtools_creates
                .insert(tab_id, Instant::now());
        }
        if let Some(tab) = self.tabs.iter_mut().find(|tab| tab.id == tab_id) {
            tab.devtools.docked = false;
            tab.devtools.windowed = false;
            tab.devtools.detach_after_close = false;
            tab.devtools.pending_create = Some((DevToolsMode::Docked, Instant::now()));
        }
        tracing::info!("Requested docked DevTools for tab {tab_id}");
    }

    fn windowed_devtools_window_info() -> cef::WindowInfo {
        let mut window_info = cef::WindowInfo::default();
        window_info.windowless_rendering_enabled = 0;
        window_info.bounds = cef::Rect {
            x: 100,
            y: 100,
            width: 960,
            height: 720,
        };
        window_info
    }

    /// Reopen a tab's DevTools in its own 960x720 window. Used by pop-out
    /// after the docked browser has fully closed (CEF ignores WindowInfo while
    /// DevTools is still open).
    fn request_windowed_dev_tools(&mut self, tab_id: u64) {
        if self.shutting_down {
            return;
        }
        let Some((browser, is_bank_tab)) =
            self.tabs
                .iter()
                .find(|tab| tab.id == tab_id)
                .and_then(|tab| {
                    tab.browser
                        .clone()
                        .map(|browser| (browser, Self::is_bank_workspace(tab.workspace_id)))
                })
        else {
            return;
        };
        let Some(host) = browser.host() else {
            return;
        };
        let window_info = Self::windowed_devtools_window_info();
        let mut client = client::create_dev_tools_client(tab_id, self.event_sender.clone());
        host.show_dev_tools(Some(&window_info), Some(&mut client), None, None);
        if is_bank_tab {
            self.bank_pending_devtools_creates
                .insert(tab_id, Instant::now());
        }
        if let Some(tab) = self.tabs.iter_mut().find(|tab| tab.id == tab_id) {
            tab.devtools.docked = false;
            tab.devtools.windowed = false;
            tab.devtools.detach_after_close = false;
            tab.devtools.pending_create = Some((DevToolsMode::Windowed, Instant::now()));
        }
        tracing::info!("Requested DevTools window for tab {tab_id}");
    }

    /// Close DevTools for a tab (docked or external).
    fn close_dev_tools(&mut self, tab_id: u64) {
        let Some((browser, docked, windowed)) =
            self.tabs.iter().find(|tab| tab.id == tab_id).map(|tab| {
                (
                    tab.browser.clone(),
                    tab.devtools.docked,
                    tab.devtools.windowed,
                )
            })
        else {
            return;
        };
        if !docked && !windowed {
            return;
        }
        if docked {
            if let Some(docked_browser) = self
                .tabs
                .iter()
                .find(|tab| tab.id == tab_id)
                .and_then(|tab| tab.devtools.docked_browser.as_ref())
            {
                Self::hide_devtools_browser_view(docked_browser);
            }
        }
        if let Some(host) = browser.and_then(|browser| browser.host()) {
            if host.has_dev_tools() != 0 {
                host.close_dev_tools();
            }
        }
        if let Some(tab) = self.tabs.iter_mut().find(|tab| tab.id == tab_id) {
            tab.devtools.docked = false;
            tab.devtools.windowed = false;
            tab.devtools.detach_after_close = false;
            if matches!(tab.devtools.pending_create, Some((DevToolsMode::Docked, _))) {
                // A pending creation is closed when its late event arrives.
                tab.devtools.pending_create = None;
            }
        }
        tracing::info!("Closed DevTools for tab {tab_id}");
    }

    /// Pop the docked DevTools panel out into its own window. The close must
    /// complete before reopening because CEF ignores a new WindowInfo while
    /// DevTools is still open.
    fn detach_dev_tools(&mut self, tab_id: u64) {
        let Some((browser, docked, docked_browser)) =
            self.tabs.iter().find(|tab| tab.id == tab_id).map(|tab| {
                (
                    tab.browser.clone(),
                    tab.devtools.docked,
                    tab.devtools.docked_browser.clone(),
                )
            })
        else {
            return;
        };
        if !docked {
            return;
        }
        if let Some(docked_browser) = docked_browser.as_ref() {
            Self::hide_devtools_browser_view(docked_browser);
        }
        if let Some(host) = browser.and_then(|browser| browser.host()) {
            if host.has_dev_tools() != 0 {
                host.close_dev_tools();
            }
        }
        if let Some(tab) = self.tabs.iter_mut().find(|tab| tab.id == tab_id) {
            tab.devtools.docked = false;
            tab.devtools.windowed = false;
            tab.devtools.detach_after_close = true;
        }
        tracing::info!("Detaching DevTools for tab {tab_id}");
    }

    fn hide_devtools_browser_view(browser: &cef::Browser) {
        let Some(host) = browser.host() else {
            return;
        };
        let view_handle = host.window_handle();
        if platform_view::cef_handle_is_null(view_handle) {
            return;
        }
        let view_ptr = platform_view::cef_handle_as_ptr(view_handle);
        if let Err(e) = unsafe { platform_view::hide_docked_devtools(view_ptr) } {
            tracing::warn!("Could not hide DevTools view: {e}");
        }
    }

    fn hide_active_tab_view(&self) {
        let Some(id) = self.active_tab_id else {
            return;
        };
        let Some(tab) = self.tabs.iter().find(|t| t.id == id) else {
            return;
        };
        let Some(browser) = tab.browser.as_ref() else {
            return;
        };
        Self::hide_devtools_browser_view(browser);
    }

    fn hide_active_devtools_view(&self) {
        let Some(id) = self.active_tab_id else {
            return;
        };
        let Some(tab) = self.tabs.iter().find(|t| t.id == id) else {
            return;
        };
        if let Some(browser) = tab.devtools.docked_browser.as_ref() {
            Self::hide_devtools_browser_view(browser);
        }
    }

    /// Position and show the active tab's native page view and, when present,
    /// its docked DevTools view. Covered content (Settings) keeps both hidden.
    pub fn show_active_tab_view(&self) {
        if self.content_covered {
            return;
        }
        let Some(id) = self.active_tab_id else {
            return;
        };
        let Some(tab) = self.tabs.iter().find(|t| t.id == id) else {
            return;
        };
        if let Some(browser) = tab.browser.as_ref() {
            if let Some(host) = browser.host() {
                let view_handle = host.window_handle();
                if !platform_view::cef_handle_is_null(view_handle)
                    && !self.parent_window_view.is_null()
                {
                    let view_ptr = platform_view::cef_handle_as_ptr(view_handle);
                    if let Err(e) = unsafe {
                        platform_view::show_view(
                            self.parent_window_view.cast(),
                            view_ptr,
                            self.content_rect,
                        )
                    } {
                        tracing::warn!("Could not show active tab view: {e}");
                    }
                }
            }
        }
        self.show_active_devtools_view();
    }

    fn show_active_devtools_view(&self) {
        if self.content_covered {
            return;
        }
        let Some(id) = self.active_tab_id else {
            return;
        };
        let Some(tab) = self.tabs.iter().find(|t| t.id == id) else {
            return;
        };
        if !tab.devtools.docked {
            return;
        }
        let Some(browser) = tab.devtools.docked_browser.as_ref() else {
            return;
        };
        let Some(host) = browser.host() else {
            return;
        };
        let view_handle = host.window_handle();
        if platform_view::cef_handle_is_null(view_handle) || self.parent_window_view.is_null() {
            return;
        }
        let view_ptr = platform_view::cef_handle_as_ptr(view_handle);
        if let Err(e) = unsafe {
            platform_view::show_docked_devtools(
                self.parent_window_view.cast(),
                view_ptr,
                self.devtools_rect,
            )
        } {
            tracing::warn!("Could not show active DevTools view: {e}");
        }
    }

    /// Resize the active tab's native page view.
    pub fn resize_active_tab_view(&self) {
        let Some(id) = self.active_tab_id else {
            return;
        };
        let Some(tab) = self.tabs.iter().find(|t| t.id == id) else {
            return;
        };
        let Some(host) = tab.browser.as_ref().and_then(|browser| browser.host()) else {
            return;
        };
        let view_handle = host.window_handle();
        if platform_view::cef_handle_is_null(view_handle) {
            return;
        }
        let view_ptr = platform_view::cef_handle_as_ptr(view_handle);
        if let Err(e) = unsafe { platform_view::resize_view(view_ptr, self.content_rect) } {
            tracing::warn!("Could not resize active tab view: {e}");
        }
        // CEF Windows/Linux requires an explicit WasResized notification after
        // the hosted window is repositioned/resized so the renderer updates its
        // viewport instead of keeping the previous content size.
        #[cfg(any(target_os = "windows", target_os = "linux"))]
        host.was_resized();
    }

    /// Resize the active tab's docked DevTools view when one is open.
    pub fn resize_active_devtools_view(&self) {
        let Some(id) = self.active_tab_id else {
            return;
        };
        let Some(tab) = self.tabs.iter().find(|t| t.id == id) else {
            return;
        };
        if !tab.devtools.docked {
            return;
        }
        let Some(browser) = tab.devtools.docked_browser.as_ref() else {
            return;
        };
        let Some(host) = browser.host() else {
            return;
        };
        let view_handle = host.window_handle();
        if platform_view::cef_handle_is_null(view_handle) {
            return;
        }
        let view_ptr = platform_view::cef_handle_as_ptr(view_handle);
        if let Err(e) = unsafe {
            platform_view::resize_docked_devtools(
                self.parent_window_view.cast(),
                view_ptr,
                self.devtools_rect,
            )
        } {
            tracing::warn!("Could not resize active DevTools view: {e}");
        }
    }

    /// Drain incoming CEF callbacks and update tab states. Returns `true` if
    /// any browser event was handled.
    pub fn pump_events(&mut self) -> bool {
        const MAX_EVENTS_PER_PUMP: usize = 2048;
        const MAX_CHANNEL_DRAIN_PER_PUMP: usize = 2048;
        let mut handled = false;
        let mut processed = 0usize;
        let mut drained_channel = 0usize;
        loop {
            let mut drained_any = false;
            // Drain at most one bounded channel batch per pump so a page flood
            // cannot bypass MAX_PENDING_PAGE_EVENTS or cause UI stalls.
            while drained_channel < MAX_CHANNEL_DRAIN_PER_PUMP {
                match self.event_receiver.try_recv() {
                    Ok(queued) => {
                        self.pending_ordered_events.push_back(queued);
                        drained_channel += 1;
                        drained_any = true;
                    }
                    Err(_) => break,
                }
            }
            // Always merge coalesced page updates before sorting the ordered
            // buffer, even when the pending backlog is already at the pump
            // cap. Otherwise an older coalesced address/title update would be
            // applied after newer channel events once the backlog drains,
            // inverting sequence order and wiping newer page-scoped state. The
            // coalescing map is distinct-tab-bounded, so draining it every
            // batch preserves bounded growth.
            let mut coalesced = self.event_sender.drain_coalesced_page_events();
            if self.shutting_down {
                coalesced.clear();
            } else if !coalesced.is_empty() {
                self.pending_ordered_events.extend(coalesced);
            }
            if self.pending_ordered_events.is_empty() {
                break;
            }
            if self.pending_ordered_events.len() > 1 {
                self.pending_ordered_events
                    .make_contiguous()
                    .sort_by_key(|queued| queued.sequence);
            }
            while processed < MAX_EVENTS_PER_PUMP {
                let Some(queued) = self.pending_ordered_events.pop_front() else {
                    break;
                };
                let event = queued.event;
                // During teardown only browser lifecycle acknowledgements may
                // be processed; page events must not enqueue new persistence
                // writes after the shutdown snapshot.
                if self.shutting_down
                    && !matches!(
                        event,
                        BrowserEvent::BrowserClosed { .. }
                            | BrowserEvent::BrowserCreated { .. }
                            | BrowserEvent::DevToolsCreated { .. }
                            | BrowserEvent::DevToolsClosed { .. }
                            | BrowserEvent::ReputationCheckRequested { .. }
                            | BrowserEvent::PrintJobFinished { .. }
                            | BrowserEvent::BankContextInitialized { .. }
                            | BrowserEvent::BankCleanupProgress { .. }
                            | BrowserEvent::BankCleanupComplete { .. }
                            | BrowserEvent::BankCleanupFailure { .. }
                            | BrowserEvent::BankStartupReport { .. }
                    )
                {
                    continue;
                }
                processed += 1;
                self.handle_browser_event(event);
                handled = true;
            }
            if processed >= MAX_EVENTS_PER_PUMP {
                break;
            }
            if !drained_any && self.pending_ordered_events.is_empty() {
                break;
            }
            if drained_channel >= MAX_CHANNEL_DRAIN_PER_PUMP
                && self.pending_ordered_events.is_empty()
            {
                // Leave any remaining channel backlog for the next pump.
                break;
            }
        }
        self.resolve_ready_auto_media_permissions();
        self.cleanup_private_context_if_idle();
        self.cleanup_pending_workspace_contexts();
        let now = Instant::now();
        self.expire_orphaned_bank_tracking(now);
        self.advance_bank_context(now);
        if self.advance_bank_cleanup(now) {
            handled = true;
        }
        handled
    }

    /// Consume a Cmd/Ctrl+F request forwarded from the CEF web view.
    pub fn consume_find_request(&mut self) -> bool {
        std::mem::take(&mut self.find_requested)
    }

    /// Consume a Cmd/Ctrl+K request forwarded from the CEF web view.
    pub fn consume_command_palette_request(&mut self) -> bool {
        std::mem::take(&mut self.command_palette_requested)
    }

    /// Consume a Cmd/Ctrl+, request forwarded from the CEF web view.
    pub fn consume_settings_request(&mut self) -> bool {
        std::mem::take(&mut self.settings_requested)
    }

    /// Consume a Cmd/Ctrl+J request forwarded from the CEF web view.
    pub fn consume_downloads_request(&mut self) -> bool {
        std::mem::take(&mut self.downloads_requested)
    }

    /// Consume a Cmd/Ctrl+Shift+B request forwarded from the CEF web view.
    pub fn consume_bookmark_manager_request(&mut self) -> bool {
        std::mem::take(&mut self.bookmark_manager_requested)
    }

    /// Consume a Cmd/Ctrl+Shift+C request forwarded from the CEF web view.
    pub fn consume_copy_url_request(&mut self) -> bool {
        std::mem::take(&mut self.copy_url_requested)
    }

    /// Consume a Cmd/Ctrl+Y request forwarded from the CEF web view.
    pub fn consume_history_request(&mut self) -> bool {
        std::mem::take(&mut self.history_requested)
    }

    /// Seed the history snapshot loaded synchronously during shell startup.
    pub fn seed_history(&mut self, history: Vec<HistoryItem>) {
        self.history = history;
    }

    /// Seed cached threat-feed entries loaded from SQLite before the UI loop
    /// starts. The worker swaps its immutable snapshot without re-persisting or
    /// raising a startup toast.
    pub fn seed_threat_feed(&mut self, entries: Vec<ThreatFeedEntry>) {
        if let Err(error) = self.reputation_worker.seed_entries(entries) {
            tracing::warn!("Could not seed cached threat feed snapshot: {error}");
        }
    }

    /// Replace the threat-feed snapshot through the worker API (entries are
    /// persisted to SQLite and applied to subsequent navigation checks).
    pub fn update_threat_feeds(&mut self, entries: Vec<ThreatFeedEntry>) {
        if let Err(error) = self.reputation_worker.update_feeds(entries) {
            self.queue_reputation_toast(
                ToastKind::Error,
                format!("Threat feeds unavailable: {error}"),
            );
        }
    }

    /// Replace the threat-feed snapshot from raw feed text. Parsing happens on
    /// the reputation worker thread, never on the UI/CEF thread.
    pub fn update_threat_feed_text(&mut self, text: &str, source: &str) {
        if let Err(error) = self.reputation_worker.update_feeds_from_text(text, source) {
            self.queue_reputation_toast(
                ToastKind::Error,
                format!("Threat feeds unavailable: {error}"),
            );
        }
    }

    /// Directory scanned by the Settings "Reload local threat feeds" action.
    pub fn threat_feeds_dir(&self) -> PathBuf {
        reputation::threat_feeds_dir_for_cache_root(&self.workspace_cache_root)
    }

    pub fn consume_reputation_toasts(&mut self) -> Vec<(ToastKind, String, String)> {
        self.reputation_toasts.drain(..).collect()
    }

    /// True while the reputation worker is still draining shutdown work. The
    /// shell polls this from the shutdown tick loop instead of blocking the UI
    /// thread inside `close_all_browsers`.
    pub fn reputation_shutdown_pending(&self) -> bool {
        self.reputation_worker.shutdown_pending()
    }

    /// Join the stopped reputation worker once its shutdown work completed.
    pub fn poll_reputation_shutdown(&mut self) -> bool {
        self.reputation_worker.poll_shutdown_complete()
    }

    fn queue_reputation_toast(&mut self, kind: ToastKind, message: String) {
        const MAX_REPUTATION_TOASTS: usize = 8;
        self.reputation_toasts
            .push_back((kind, "Threat feeds".to_string(), message));
        while self.reputation_toasts.len() > MAX_REPUTATION_TOASTS {
            self.reputation_toasts.pop_front();
        }
    }

    fn cancel_pending_reputation_for_tab(&mut self, tab_id: u64) {
        let request_ids: Vec<u64> = self
            .pending_reputation_checks
            .iter()
            .filter(|(_, pending)| pending.tab_id == tab_id)
            .map(|(request_id, _)| *request_id)
            .collect();
        for request_id in request_ids {
            if let Some(pending) = self.pending_reputation_checks.remove(&request_id) {
                pending.callback.cancel();
            }
        }
    }

    fn cancel_all_pending_reputation(&mut self) {
        let pending: Vec<PendingReputationCheck> = self
            .pending_reputation_checks
            .drain()
            .map(|(_, pending)| pending)
            .collect();
        for pending in pending {
            pending.callback.cancel();
        }
    }

    fn tab_is_bank_workspace(&self, tab_id: u64) -> bool {
        self.tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .is_some_and(|tab| Self::is_bank_workspace(tab.workspace_id))
    }

    /// Track the pending full-URL target for a supported `chrome://`
    /// navigation and capture the previous displayed page as its return target
    /// when the tab was on a different page.
    fn record_pending_chrome_navigation(
        &mut self,
        tab_id: u64,
        url: &str,
        generation: Option<u64>,
    ) {
        let url = chrome_pages::bounded_chrome_url(url);
        let Some(key) = chrome_pages::chrome_url_key(&url) else {
            return;
        };
        let Some((tab_url, tab_title)) = self
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .map(|tab| (tab.url.clone(), tab.title.clone()))
        else {
            return;
        };
        if !chrome_urls_match(&tab_url, &url) && !is_blank_navigation_url(&tab_url) {
            self.pending_navigation_returns
                .entry(tab_id)
                .or_insert(InterstitialReturnTarget {
                    url: tab_url,
                    title: tab_title,
                });
        }
        let return_target = self.pending_navigation_returns.get(&tab_id).cloned();
        self.pending_chrome_navigations.insert(
            tab_id,
            PendingChromeNavigation {
                url,
                key,
                generation,
                return_target,
            },
        );
    }

    fn clear_pending_chrome_navigation(&mut self, tab_id: u64, clear_return: bool) {
        let pending = self.pending_chrome_navigations.remove(&tab_id);
        if clear_return {
            if let Some(pending) = pending {
                if pending.return_target.as_ref().is_some()
                    && pending.return_target.as_ref()
                        == self.pending_navigation_returns.get(&tab_id)
                {
                    self.pending_navigation_returns.remove(&tab_id);
                }
            }
        }
    }

    /// True when an event for `tab_id` came from the currently installed CEF
    /// browser generation or its active pending spawn, and the tab is still
    /// live (not hibernated) while the app is not shutting down.
    fn event_matches_live_generation(&self, tab_id: u64, generation: u64) -> bool {
        if self.shutting_down {
            return false;
        }
        let tab_live = self
            .tabs
            .iter()
            .any(|tab| tab.id == tab_id && tab.state != TabState::Hibernated);
        if !tab_live {
            return false;
        }
        let installed = self.tab_browser_generations.get(&tab_id).copied();
        let pending = self.tab_active_spawn_generation.get(&tab_id).copied();
        installed == Some(generation) || pending == Some(generation)
    }

    /// Show the shared native interstitial for an unsupported `chrome://` page
    /// or a supported `chrome://` main-frame load failure. The existing tab URL
    /// and title stay untouched while the opaque overlay owns the content, and
    /// dismissal returns to the remembered previous page or home.
    fn show_chrome_page_interstitial(
        &mut self,
        tab_id: u64,
        url: String,
        kind: InterstitialKind,
        error_text: Option<&str>,
    ) {
        if !self.tabs.iter().any(|tab| tab.id == tab_id) {
            return;
        }
        if self.tab_is_bank_workspace(tab_id) {
            return;
        }
        self.pending_chrome_navigations.remove(&tab_id);
        let url = chrome_pages::bounded_chrome_url(&url);
        let had_interstitial = self.interstitial_by_tab.contains_key(&tab_id);
        if !had_interstitial {
            let previous = self
                .pending_navigation_returns
                .remove(&tab_id)
                .unwrap_or_else(|| {
                    let tab = self.tabs.iter().find(|tab| tab.id == tab_id);
                    InterstitialReturnTarget {
                        url: tab.map(|tab| tab.url.clone()).unwrap_or_default(),
                        title: tab.map(|tab| tab.title.clone()).unwrap_or_default(),
                    }
                });
            if !chrome_urls_match(&previous.url, &url) && !is_blank_navigation_url(&previous.url) {
                self.interstitial_return_targets
                    .entry(tab_id)
                    .or_insert(previous);
            }
        }
        self.cancel_pending_reputation_for_tab(tab_id);
        self.pending_navigation_checks.remove(&tab_id);
        let (source, reason) = match kind {
            InterstitialKind::UnsupportedChromePage => (
                chrome_pages::unsupported_source().to_string(),
                chrome_pages::unsupported_reason(&url),
            ),
            InterstitialKind::ChromePageLoadFailed => (
                chrome_pages::load_failure_source().to_string(),
                chrome_pages::load_failure_reason(&url, error_text.unwrap_or("")),
            ),
            InterstitialKind::MaliciousSite => return,
        };
        if let Some(tab) = self.tabs.iter_mut().find(|tab| tab.id == tab_id) {
            tab.is_loading = false;
            tab.connection_security = ConnectionSecurity::Unknown;
        }
        self.status_event_sequences.remove(&tab_id);
        self.interstitial_by_tab.insert(
            tab_id,
            InterstitialState {
                tab_id,
                url,
                source,
                reason,
                kind,
            },
        );
        self.session_sync_pending = true;
    }

    fn apply_reputation_block(&mut self, tab_id: u64, url: String, verdict: ReputationVerdict) {
        let had_interstitial = self.interstitial_by_tab.contains_key(&tab_id);
        let Some(tab) = self.tabs.iter_mut().find(|tab| tab.id == tab_id) else {
            return;
        };
        let previous_url = tab.url.clone();
        let previous_title = tab.title.clone();
        if !had_interstitial {
            let previous = self.pending_navigation_returns.remove(&tab_id).unwrap_or(
                InterstitialReturnTarget {
                    url: previous_url,
                    title: previous_title,
                },
            );
            if !chrome_urls_match(&previous.url, &url) && !is_blank_navigation_url(&previous.url) {
                self.interstitial_return_targets
                    .entry(tab_id)
                    .or_insert(previous);
            }
        }
        // Keep the blocked target as the tab's URL so it is never persisted or
        // displayed as about:blank; history is intentionally not recorded.
        tab.url = url.clone();
        tab.title = "Blocked site".to_string();
        tab.is_loading = false;
        tab.connection_security = ConnectionSecurity::Unknown;
        self.pending_navigation_checks.remove(&tab_id);
        self.set_top_frame_url(tab_id, &url);
        self.interstitial_by_tab.insert(
            tab_id,
            InterstitialState {
                tab_id,
                url,
                source: verdict.source,
                reason: verdict.reason,
                kind: InterstitialKind::MaliciousSite,
            },
        );
        self.session_sync_pending = true;
    }

    fn expire_pending_reputation_checks(&mut self, now: Instant) -> bool {
        let expired: Vec<u64> = self
            .pending_reputation_checks
            .iter()
            .filter(|(_, pending)| {
                now.saturating_duration_since(pending.created_at) >= REPUTATION_CHECK_TIMEOUT
            })
            .map(|(request_id, _)| *request_id)
            .collect();
        let mut changed = false;
        for request_id in expired {
            let Some(pending) = self.pending_reputation_checks.remove(&request_id) else {
                continue;
            };
            pending.callback.cancel();
            let installed = self.tab_browser_generations.get(&pending.tab_id).copied();
            let active_spawn = self
                .tab_active_spawn_generation
                .get(&pending.tab_id)
                .copied();
            let live = !self.shutting_down
                && self.tabs.iter().any(|tab| {
                    tab.id == pending.tab_id
                        && tab.state != TabState::Hibernated
                        && (installed == Some(pending.generation)
                            || active_spawn == Some(pending.generation))
                });
            if live {
                tracing::warn!(
                    "Reputation check timed out for tab {}; blocking navigation fail-closed",
                    pending.tab_id
                );
                self.apply_reputation_block(
                    pending.tab_id,
                    pending.url,
                    ReputationVerdict {
                        blocked: true,
                        source: "URL reputation check".to_string(),
                        reason: "The navigation was blocked because the reputation check timed out"
                            .to_string(),
                    },
                );
                changed = true;
            }
        }
        changed
    }

    fn dismiss_interstitial(&mut self, tab_id: u64) {
        let Some(interstitial) = self.interstitial_by_tab.remove(&tab_id) else {
            return;
        };
        self.cancel_pending_reputation_for_tab(tab_id);
        self.pending_chrome_navigations.remove(&tab_id);
        let previous = self.interstitial_return_targets.remove(&tab_id);
        self.pending_navigation_returns.remove(&tab_id);
        let target = previous
            .as_ref()
            .map(|previous| previous.url.clone())
            .filter(|url| !is_blank_navigation_url(url))
            .unwrap_or_else(|| self.home_url.clone());
        let Some(tab) = self.tabs.iter_mut().find(|tab| tab.id == tab_id) else {
            return;
        };
        let live_main_frame = tab
            .browser
            .as_ref()
            .and_then(|browser| browser.main_frame())
            .is_some();
        if interstitial.kind == InterstitialKind::UnsupportedChromePage
            && live_main_frame
            && chrome_urls_match(&tab.url, &target)
        {
            // The live page was never navigated away from; clear only the
            // explanation instead of reloading and creating a new visit.
            if let Some(previous) = previous.as_ref() {
                tab.title = previous.title.clone();
            }
            let restored_security = tab
                .browser
                .as_mut()
                .map(|browser| client::connection_security_from_browser(Some(browser)));
            if let Some(status) = restored_security {
                tab.connection_security = status;
            }
            return;
        }
        tab.url = target.clone();
        if interstitial.kind == InterstitialKind::MaliciousSite {
            tab.title = previous
                .as_ref()
                .map(|previous| previous.title.clone())
                .unwrap_or_default();
        } else if let Some(previous) = previous.as_ref() {
            tab.title = previous.title.clone();
        }
        self.handle_ui_action(UiAction::Navigate {
            tab_id,
            url: target,
        });
    }

    /// Ask the SQLite worker for the current bookmark list. Bulk imports commit
    /// on the worker, so this is the only way to keep the manager in sync.
    fn request_bookmark_refresh(&self) {
        let Some(storage) = self.storage.clone() else {
            return;
        };
        let sender = self.event_sender.clone();
        let spawned = std::thread::Builder::new()
            .name("bookmark-refresh-worker".to_string())
            .spawn(move || {
                let (reply_tx, reply_rx) = std::sync::mpsc::sync_channel(1);
                storage.request_bookmarks(reply_tx);
                match reply_rx.recv_timeout(Duration::from_secs(15)) {
                    Ok(bookmarks) => {
                        let _ = sender.send(BrowserEvent::BookmarksReloaded { bookmarks });
                    }
                    Err(error) => tracing::warn!("Could not refresh bookmarks: {error}"),
                }
            });
        if let Err(error) = spawned {
            tracing::warn!("Could not start bookmark refresh: {error}");
        }
    }

    /// Ask the SQLite worker for a fresh bounded history snapshot. The reply is
    /// handled on the UI thread from `BrowserEvent::HistoryLoaded`; no CEF or
    /// winit callback ever waits on SQLite.
    pub fn request_history_refresh(&self) {
        let Some(storage) = self.storage.clone() else {
            return;
        };
        let sender = self.event_sender.clone();
        let spawned = std::thread::Builder::new()
            .name("history-refresh-worker".to_string())
            .spawn(move || {
                let (reply_tx, reply_rx) = std::sync::mpsc::sync_channel(1);
                storage.request_history(reply_tx);
                match reply_rx.recv_timeout(Duration::from_secs(15)) {
                    Ok(items) => {
                        let _ = sender.send(BrowserEvent::HistoryLoaded { items });
                    }
                    Err(error) => tracing::warn!("Could not refresh history: {error}"),
                }
            });
        if let Err(error) = spawned {
            tracing::warn!("Could not start history refresh: {error}");
        }
    }

    /// Consume a request to reveal the downloads bubble after a new transfer.
    pub fn consume_download_bubble_request(&mut self) -> bool {
        std::mem::take(&mut self.download_bubble_requested)
    }

    /// Consume terminal download notifications for the native toast surface.
    pub fn consume_download_notifications(&mut self) -> Vec<DownloadNotification> {
        std::mem::take(&mut self.download_notifications)
    }

    fn handle_browser_event(&mut self, event: BrowserEvent) {
        match event {
            BrowserEvent::DownloadBefore {
                tab_id,
                mut info,
                suggested_name,
                ask_where_to_save,
                directory,
                context_bucket,
                callback,
            } => {
                self.pending_navigation_checks.remove(&tab_id);
                // Capture the Save-As mode at download start so later
                // preference changes cannot misroute an in-flight completion.
                self.download_save_as.insert(info.id, ask_where_to_save);
                if !info.is_finished() {
                    // Capture the originating bucket at emit time before the
                    // source tab can close or rehome.
                    self.download_context_buckets
                        .insert(info.id, context_bucket);
                }
                let show_dialog = i32::from(ask_where_to_save);
                if ask_where_to_save {
                    // The native Save-As dialog chooses the destination and
                    // confirms overwrite itself. That chosen path stays the
                    // intended final destination; completion is moved into
                    // quarantine by the scan worker if CEF wrote directly there.
                    self.record_download(info, None);
                    callback.cont(None, 1);
                    return;
                }
                let download_id = info.id;
                let directory = PathBuf::from(directory);
                let path = if directory.as_os_str().is_empty() || !directory.is_absolute() {
                    None
                } else {
                    let target_name = client::download_target_path(&directory, &suggested_name)
                        .and_then(|path| {
                            path.file_name()
                                .map(|name| name.to_string_lossy().into_owned())
                        })
                        .filter(|name| !name.is_empty())
                        .unwrap_or_else(|| "download".to_string());
                    Some(self.unique_download_path_for(&directory, &target_name, None))
                };
                let Some(final_path) = path else {
                    tracing::error!(
                        "No usable download directory for tab {tab_id}; letting CEF derive destination"
                    );
                    self.record_download(info, None);
                    callback.cont(None, show_dialog);
                    return;
                };
                let quarantine_root = match self.ensure_quarantine_ready() {
                    Ok(root) => root,
                    Err(reason) => {
                        tracing::error!("Blocking download {download_id}: {reason}");
                        // Never hand CEF the rejected quarantine path (which may
                        // be a symlink or non-directory). Supersede all updates
                        // and give CEF a safe system-temp sink that async
                        // cleanup deletes if it continues writing.
                        let safe_sink =
                            download_scan::blocked_download_sink_path(download_id, &suggested_name);
                        let safe_sink_text = safe_sink.to_string_lossy().to_string();
                        self.superseded_cef_downloads.insert(download_id);
                        self.block_unstarted_download(
                            download_id,
                            info,
                            reason,
                            Some(final_path),
                            None,
                        );
                        self.blocked_cef_download_paths
                            .insert(download_id, safe_sink.clone());
                        self.download_scan_worker.cleanup_paths(vec![safe_sink]);
                        let cef_attempt = CefString::from(safe_sink_text.as_str());
                        callback.cont(Some(&cef_attempt), show_dialog);
                        return;
                    }
                };
                let quarantine_path = download_scan::quarantine_path_for(
                    &quarantine_root,
                    download_id,
                    &suggested_name,
                );
                let final_text = final_path.to_string_lossy().to_string();
                let quarantine_text = quarantine_path.to_string_lossy().to_string();
                info.full_path = final_text;
                info.temp_path = quarantine_text.clone();
                self.download_targets.insert(
                    download_id,
                    DownloadTarget {
                        final_path,
                        quarantine_path,
                        allow_replace: false,
                    },
                );
                let cef_path = CefString::from(quarantine_text.as_str());
                self.record_download(info, None);
                callback.cont(Some(&cef_path), show_dialog);
            }
            BrowserEvent::DownloadUpdated { mut info, callback } => {
                // CEF's first update can omit the suggested filename even when
                // `on_before_download` supplied a good one. Keep that name so
                // the native segmented writer never falls back to "download".
                if info.suggested_name.trim().is_empty() {
                    if let Some(existing) = self
                        .downloads
                        .iter()
                        .find(|download| download.id == info.id)
                    {
                        if !existing.suggested_name.trim().is_empty() {
                            info.suggested_name = existing.suggested_name.clone();
                        }
                    }
                }
                if info.engine == DownloadEngine::Cef
                    && self.superseded_cef_downloads.contains(&info.id)
                {
                    if let Some(sink) = self.blocked_cef_download_paths.get(&info.id).cloned() {
                        let mut paths = vec![sink];
                        let reported = info.full_path.trim();
                        if !reported.is_empty() {
                            let path = PathBuf::from(reported);
                            if path.is_absolute() {
                                paths.push(path);
                            }
                        }
                        self.download_scan_worker.cleanup_paths(paths);
                    }
                    return;
                }
                if info.engine == DownloadEngine::Cef && info.state == DownloadState::Completed {
                    self.handle_cef_completed_download(info);
                    return;
                }
                if info.engine == DownloadEngine::Cef {
                    if let Some(target) = self.download_targets.get(&info.id).cloned() {
                        info.full_path = target.final_path.to_string_lossy().into_owned();
                        info.temp_path = target.quarantine_path.to_string_lossy().into_owned();
                    }
                }
                let should_take_over = info.engine == DownloadEngine::Cef
                    && !self.superseded_cef_downloads.contains(&info.id)
                    && !info.full_path.trim().is_empty()
                    && !info.url.trim().is_empty()
                    && parallel_download::is_segmentable_url(&info.url)
                    && matches!(
                        info.state,
                        DownloadState::InProgress | DownloadState::Paused
                    );
                if !self.record_download(info.clone(), callback.clone()) {
                    return;
                }
                if should_take_over {
                    tracing::info!(
                        "Taking over CEF download {} with native segmented engine",
                        info.id
                    );
                    self.takeover_cef_download(info, callback);
                }
            }
            BrowserEvent::DownloadScanQuarantined {
                download_id,
                generation,
            } => {
                self.apply_download_scan_quarantined(download_id, generation);
            }
            BrowserEvent::DownloadScanCompleted {
                download_id,
                generation,
                outcome,
            } => {
                self.apply_download_scan_completed(download_id, generation, outcome);
            }
            BrowserEvent::ParallelDownload(event) => self.handle_parallel_event(event),
            BrowserEvent::MediaAccessPermissionRequested {
                request_id,
                tab_id,
                origin,
                permissions,
                callback,
                prompt_id,
            } => {
                let Some((private, bank)) =
                    self.tabs.iter().find(|tab| tab.id == tab_id).map(|tab| {
                        (
                            Self::is_private_workspace(tab.workspace_id),
                            Self::is_bank_workspace(tab.workspace_id),
                        )
                    })
                else {
                    // A prompt from a browser whose tab metadata is gone must
                    // never open an orphan dialog. Dropping our callback lets
                    // CEF dispose the request with its browser; invoking DENY
                    // here could run against an already torn-down prompt.
                    drop(callback);
                    return;
                };
                let origin = normalize_permission_origin(&origin);
                let requested = MediaAccessPermissions::from_bits(permissions);
                if origin.is_empty() {
                    resolve_permission_callback(callback, false, permissions);
                    return;
                }
                // Desktop capture is authorized only after the user selected a
                // source in the native picker. Denying here blocks legacy
                // chromeMediaSource constraints, page-callable resolvers and
                // unshimmed getDisplayMedia documents before any prompt.
                let desktop_requested = requested.contains(MediaAccessPermissions::DESKTOP_AUDIO)
                    || requested.contains(MediaAccessPermissions::DESKTOP_VIDEO);
                if desktop_requested {
                    let tab_origin = self
                        .tabs
                        .iter()
                        .find(|tab| tab.id == tab_id)
                        .map(|tab| normalize_permission_origin(&tab.url))
                        .unwrap_or_default();
                    let authorized = consume_desktop_capture_authorization(
                        &mut self.desktop_capture_authorizations,
                        tab_id,
                        &origin,
                        &tab_origin,
                        Instant::now(),
                    );
                    if !authorized {
                        tracing::warn!(
                            "Denying desktop capture for tab {tab_id}: no matching, unexpired native picker authorization"
                        );
                        resolve_permission_callback(callback, false, permissions);
                        return;
                    }
                }
                if self.pending_media_permissions.len() >= 64 {
                    tracing::warn!(
                        "Denying media permission {request_id}: too many unresolved prompts"
                    );
                    resolve_permission_callback(callback, false, permissions);
                    return;
                }
                let saved = if private {
                    &self.private_site_permissions
                } else if bank {
                    &self.bank_site_permissions
                } else {
                    &self.saved_site_permissions
                };
                let auto_decision = if requested.has_unrecognized_bits() {
                    None
                } else {
                    remembered_permission_decision(saved, &origin, permissions)
                };
                // A remembered decision resolves the CEF callback directly, but
                // web apps also inspect Chromium's own content-setting state.
                // Sync it here so a restart does not leave Google Meet believing
                // camera/microphone access is still in the "prompt" state.
                if !private {
                    if let Some(allowed) = auto_decision {
                        if let Some(context) = self.live_request_context_for_tab(tab_id) {
                            sync_media_content_settings(
                                Some(&context),
                                &origin,
                                permissions,
                                allowed,
                            );
                        }
                    }
                }
                // Meet requests audio a few milliseconds before video. Let a
                // remembered video grant win that race so Chromium starts the
                // camera first; audio can then start alongside the live camera.
                let auto_resolve = (auto_decision == Some(true)
                    && permissions == MediaAccessPermissions::AUDIO)
                    .then(|| (Instant::now() + AUDIO_AUTO_RESOLVE_DELAY, true));
                self.pending_media_permissions.insert(
                    request_id,
                    PendingMediaPermission {
                        tab_id,
                        origin,
                        permissions,
                        private,
                        bank,
                        callback,
                        prompt_id,
                        auto_resolve,
                    },
                );
                self.pending_media_permission_queue.push_back(request_id);
                if let Some(allowed) = auto_decision {
                    if auto_resolve.is_none() {
                        // Resolve the whole group: CEF may have delivered the
                        // content-setting prompt and media-access callback as
                        // two events for the same getUserMedia call.
                        self.resolve_media_permission(request_id, allowed, false);
                    }
                }
            }
            BrowserEvent::PermissionPromptDismissed { tab_id, prompt_id } => {
                // CEF has already completed a prompt when it reports dismissal
                // (either with our result or with IGNORE after a navigation).
                // Clear the matching Kasumi prompt without calling the callback
                // a second time.
                let stale: Vec<u64> = self
                    .pending_media_permissions
                    .iter()
                    .filter(|(_, pending)| {
                        pending.tab_id == tab_id && pending.prompt_id == Some(prompt_id)
                    })
                    .map(|(id, _)| *id)
                    .collect();
                for id in stale {
                    if take_pending_permission(
                        &mut self.pending_media_permissions,
                        &mut self.pending_media_permission_queue,
                        id,
                    )
                    .is_some()
                    {
                        tracing::info!(
                            "CEF dismissed media permission prompt {prompt_id} for tab {tab_id}"
                        );
                    }
                }
            }
            BrowserEvent::DisplayMediaPickerRequested {
                tab_id,
                token,
                origin,
            } => {
                // Only the visible tab may open the picker, one at a time, and
                // the token is bounded. This stops a background page or a
                // console-loop from repeatedly triggering native window
                // enumeration or stacking picker entries.
                let now = Instant::now();
                let cooling_down = self
                    .display_picker_last_enumeration
                    .get(&tab_id)
                    .is_some_and(|last| {
                        now.saturating_duration_since(*last) < Duration::from_secs(2)
                    });
                if cooling_down
                    || self.pending_display_media_pickers.contains_key(&token)
                    || !self.pending_display_media_pickers.is_empty()
                    || token.len() > 128
                    || self.active_tab_id != Some(tab_id)
                    || !self.tabs.iter().any(|tab| tab.id == tab_id)
                {
                    return;
                }
                self.display_picker_last_enumeration.insert(tab_id, now);
                let sources = display_capture::available_sources();
                tracing::info!(
                    "Display media request from tab {} found {} source(s)",
                    tab_id,
                    sources.len()
                );
                let origin = normalize_permission_origin(&origin);
                if sources.is_empty() {
                    self.pending_display_media_pickers.insert(
                        token.clone(),
                        PendingDisplayMediaPicker {
                            tab_id,
                            picker: DisplayMediaPicker {
                                tab_id,
                                token: token.clone(),
                                origin,
                                sources,
                            },
                        },
                    );
                    self.resolve_display_media_picker(token, None);
                    return;
                }
                self.pending_display_media_pickers.insert(
                    token.clone(),
                    PendingDisplayMediaPicker {
                        tab_id,
                        picker: DisplayMediaPicker {
                            tab_id,
                            token: token.clone(),
                            origin,
                            sources,
                        },
                    },
                );
                self.pending_display_media_queue.push_back(token);
            }
            BrowserEvent::DisplayMediaPickerAcknowledged {
                tab_id,
                token,
                device_id,
                audio_requested,
            } => {
                let now = Instant::now();
                let Some(pending) = self.pending_display_media_acks.remove(&token) else {
                    tracing::info!(
                        "Ignoring unmatched display media acknowledgement for tab {tab_id}"
                    );
                    return;
                };
                if pending.tab_id != tab_id
                    || pending.expires_at <= now
                    || pending.device_id != device_id.clone().unwrap_or_default()
                {
                    tracing::warn!(
                        "Ignoring mismatched or expired display media acknowledgement for tab {tab_id}"
                    );
                    return;
                }
                let origin = self
                    .tabs
                    .iter()
                    .find(|tab| tab.id == tab_id && tab.state != TabState::Hibernated)
                    .map(|tab| normalize_permission_origin(&tab.url))
                    .unwrap_or_default();
                if origin.is_empty() || origin != pending.origin {
                    tracing::warn!(
                        "Ignoring display media acknowledgement for tab {tab_id}: origin changed"
                    );
                    self.desktop_capture_authorizations.remove(&tab_id);
                    return;
                }
                self.apply_display_picker_result_with_mode(
                    tab_id,
                    device_id.as_deref(),
                    true,
                    audio_requested,
                );
            }
            BrowserEvent::NotificationPermissionRequested {
                request_id,
                tab_id,
                origin,
                token,
            } => {
                // The emitter attached the trusted main-frame origin at the
                // moment the page requested permission. Using it here (instead
                // of re-reading the mutable tab URL on the UI thread) prevents
                // navigation between emission and handling from changing the
                // origin bound to the prompt.
                let Some((private, bank)) =
                    self.tabs.iter().find(|tab| tab.id == tab_id).map(|tab| {
                        (
                            Self::is_private_workspace(tab.workspace_id),
                            Self::is_bank_workspace(tab.workspace_id),
                        )
                    })
                else {
                    return;
                };
                let origin = normalize_permission_origin(&origin);
                if token.is_empty() {
                    return;
                }
                if origin.is_empty() {
                    // Still settle the renderer promise so requestPermission()
                    // never hangs for opaque/invalid origins.
                    self.evaluate_notification_permission(tab_id, &token, "denied");
                    return;
                }
                if self.pending_notification_permissions.len() >= 64 {
                    self.evaluate_notification_permission(tab_id, &token, "default");
                    return;
                }
                let saved = if private {
                    &self.private_site_permissions
                } else if bank {
                    &self.bank_site_permissions
                } else {
                    &self.saved_site_permissions
                };
                let decision = saved
                    .get(&(origin.clone(), "notifications".to_string()))
                    .copied();
                if let Some(allowed) = decision {
                    let text = if allowed { "granted" } else { "denied" };
                    self.evaluate_notification_permission(tab_id, &token, text);
                    return;
                }
                self.pending_notification_permissions.insert(
                    request_id,
                    PendingNotificationPermission {
                        tab_id,
                        origin,
                        token,
                        private,
                        bank,
                    },
                );
                self.pending_notification_permission_queue
                    .push_back(request_id);
            }
            BrowserEvent::WebNotificationShown(mut notification) => {
                // The emitter attached the trusted main-frame origin at the
                // moment the notification was shown; never use the payload's
                // historical page-supplied origin or a later navigation.
                let Some((private, bank)) = self
                    .tabs
                    .iter()
                    .find(|tab| tab.id == notification.tab_id)
                    .map(|tab| {
                        (
                            Self::is_private_workspace(tab.workspace_id),
                            Self::is_bank_workspace(tab.workspace_id),
                        )
                    })
                else {
                    return;
                };
                let origin = normalize_permission_origin(&notification.origin);
                let saved = if private {
                    &self.private_site_permissions
                } else if bank {
                    &self.bank_site_permissions
                } else {
                    &self.saved_site_permissions
                };
                if origin.is_empty()
                    || saved.get(&(origin.clone(), "notifications".to_string())) != Some(&true)
                {
                    tracing::warn!(
                        "Dropping notification for tab {}: origin has no notification grant",
                        notification.tab_id
                    );
                    return;
                }
                notification.origin = origin;
                notification.title = sanitize_chrome_text(&notification.title);
                notification.body = sanitize_chrome_text(&notification.body);
                notification.tag = sanitize_chrome_text(&notification.tag);
                // A tag replaces the previous notification from the same tab,
                // matching the Web Notification API's replacement semantics.
                if !notification.tag.is_empty() {
                    self.web_notifications.retain(|existing| {
                        !(existing.tab_id == notification.tab_id
                            && existing.tag == notification.tag)
                    });
                }
                const MAX_WEB_NOTIFICATIONS: usize = 64;
                while self.web_notifications.len() >= MAX_WEB_NOTIFICATIONS {
                    self.web_notifications.pop_front();
                }
                self.web_notifications.push_back(notification);
            }
            BrowserEvent::WebNotificationClosed { id, .. } => {
                const MAX_CLOSED_IDS: usize = 64;
                if self.closed_web_notifications.len() < MAX_CLOSED_IDS {
                    self.closed_web_notifications.push(id);
                }
            }
            BrowserEvent::DevToolsCreated { tab_id, browser } => {
                let is_bank = self.bank_tab_ids.contains(&tab_id)
                    || self
                        .tabs
                        .iter()
                        .find(|tab| tab.id == tab_id)
                        .is_some_and(|tab| Self::is_bank_workspace(tab.workspace_id));
                self.bank_pending_devtools_creates.remove(&tab_id);
                if self.shutting_down {
                    Self::close_tracked_browser(&mut self.pending_browser_closes, browser);
                    return;
                }
                let Some(tab_index) = self.tabs.iter().position(|tab| tab.id == tab_id) else {
                    Self::close_tracked_browser(&mut self.pending_browser_closes, browser);
                    return;
                };
                let Some((mode, _)) = self.tabs[tab_index].devtools.pending_create.take() else {
                    tracing::warn!(
                        "Closing unexpected DevTools browser for tab {tab_id} (no pending request)"
                    );
                    Self::close_tracked_browser(&mut self.pending_browser_closes, browser);
                    return;
                };
                if is_bank {
                    self.track_bank_devtools_browser(tab_id, browser.identifier());
                }
                let mut docked = false;
                match mode {
                    DevToolsMode::Docked => {
                        let parent_view = self.parent_window_view;
                        let rect = self.devtools_rect;
                        let view_handle = browser.host().map(|host| host.window_handle());
                        if let Some(view_handle) = view_handle {
                            if !platform_view::cef_handle_is_null(view_handle) {
                                let view_ptr = platform_view::cef_handle_as_ptr(view_handle);
                                match unsafe {
                                    platform_view::dock_devtools_window(
                                        parent_view.cast(),
                                        view_ptr,
                                        rect,
                                    )
                                } {
                                    Ok(()) => docked = true,
                                    Err(e) => tracing::warn!(
                                        "Could not dock DevTools window for tab {tab_id}: {e}"
                                    ),
                                }
                            }
                        }
                        let tab = &mut self.tabs[tab_index];
                        if docked {
                            tab.devtools.docked = true;
                            tab.devtools.windowed = false;
                            tab.devtools.docked_browser = Some(browser);
                            tracing::info!("Docked DevTools created for tab {tab_id}");
                        } else {
                            // Keep the browser's own window as the fallback
                            // presentation so DevTools remains usable.
                            tab.devtools.docked = false;
                            tab.devtools.windowed = true;
                            tab.devtools.docked_browser = None;
                            tracing::warn!("DevTools for tab {tab_id} opened as a separate window");
                        }
                    }
                    DevToolsMode::Windowed => {
                        let tab = &mut self.tabs[tab_index];
                        tab.devtools.docked = false;
                        tab.devtools.windowed = true;
                        tab.devtools.docked_browser = None;
                        tracing::info!("Windowed DevTools created for tab {tab_id}");
                    }
                }
                if docked {
                    if self.active_tab_id == Some(tab_id) && !self.content_covered {
                        self.show_active_tab_view();
                        self.resize_active_devtools_view();
                    } else if let Some(devtools_browser) =
                        self.tabs[tab_index].devtools.docked_browser.as_ref()
                    {
                        Self::hide_devtools_browser_view(devtools_browser);
                    }
                }
            }
            BrowserEvent::DevToolsClosed { tab_id, browser_id } => {
                if let Some(id) = browser_id {
                    self.pending_browser_closes.remove(&id);
                    self.pending_browser_close_buckets.remove(&id);
                }
                let Some((current_id, _)) =
                    self.tabs.iter().find(|tab| tab.id == tab_id).map(|tab| {
                        (
                            tab.devtools
                                .docked_browser
                                .as_ref()
                                .map(|browser| browser.identifier()),
                            tab.workspace_id,
                        )
                    })
                else {
                    self.untrack_bank_devtools_browser(tab_id, browser_id);
                    return;
                };
                if browser_id.is_some() && current_id.is_some() && browser_id != current_id {
                    tracing::warn!(
                        "Ignoring stale DevToolsClosed for tab {tab_id}: live browser {current_id:?} differs from {browser_id:?}"
                    );
                    return;
                }
                if current_id.is_some() && browser_id.is_none() {
                    tracing::warn!(
                        "Ignoring id-less DevToolsClosed for tab {tab_id}: a DevTools browser is still tracked"
                    );
                    return;
                }
                self.untrack_bank_devtools_browser(tab_id, browser_id);
                let Some(tab) = self.tabs.iter_mut().find(|tab| tab.id == tab_id) else {
                    return;
                };
                tab.devtools.docked_browser = None;
                tab.devtools.docked = false;
                tab.devtools.windowed = false;
                let reopen = std::mem::take(&mut tab.devtools.detach_after_close);
                tracing::info!(
                    "DevTools closed for tab {tab_id} (browser {:?}, reopen_windowed={})",
                    browser_id,
                    reopen
                );
                if reopen {
                    self.request_windowed_dev_tools(tab_id);
                }
            }
            BrowserEvent::BrowserCreated {
                tab_id,
                browser,
                generation,
                context_bucket,
            } => {
                let browser_id = browser.identifier();
                match self.bookkeep_browser_created(tab_id, generation, context_bucket, browser_id)
                {
                    BrowserCreatedDisposition::Reject { bucket, .. } => {
                        self.reject_created_browser(tab_id, browser, Some(bucket));
                        return;
                    }
                    BrowserCreatedDisposition::Install { .. } => {}
                }
                if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
                    tab.browser = Some(browser);
                }
                if self.active_tab_id == Some(tab_id) {
                    if self.content_covered {
                        let view_handle = self
                            .tabs
                            .iter()
                            .find(|t| t.id == tab_id)
                            .and_then(|tab| tab.browser.as_ref())
                            .and_then(|browser| browser.host())
                            .map(|host| host.window_handle());
                        if let Some(view_handle) = view_handle {
                            if !platform_view::cef_handle_is_null(view_handle) {
                                let view_ptr = platform_view::cef_handle_as_ptr(view_handle);
                                if let Err(e) = unsafe { platform_view::hide_view(view_ptr) } {
                                    tracing::warn!("Could not hide covered tab view: {e}");
                                }
                            }
                        }
                    } else {
                        self.show_active_tab_view();
                    }
                } else {
                    // A middle-clicked tab loads in the background. Hide its
                    // native view until `focus_tab` makes it active.
                    let view_handle = self
                        .tabs
                        .iter()
                        .find(|t| t.id == tab_id)
                        .and_then(|tab| tab.browser.as_ref())
                        .and_then(|browser| browser.host())
                        .map(|host| host.window_handle());
                    if let Some(view_handle) = view_handle {
                        if !platform_view::cef_handle_is_null(view_handle) {
                            let view_ptr = platform_view::cef_handle_as_ptr(view_handle);
                            if let Err(e) = unsafe { platform_view::hide_view(view_ptr) } {
                                tracing::warn!("Could not hide background tab view: {e}");
                            }
                        }
                    }
                }
                if let Some(pending) = self.pending_find_on_wake.remove(&tab_id) {
                    self.find_in_page(
                        tab_id,
                        &pending.query,
                        true,
                        pending.match_case,
                        false,
                        pending.options,
                    );
                }
                if let Some(urls) = self.pending_favicon_urls.remove(&tab_id) {
                    if !urls.is_empty() {
                        self.request_favicon_downloads(tab_id, urls);
                        return;
                    }
                }

                // Do not download favicons here. `host.download_image()` can
                // touch a speculative frame before CEF installs its
                // URLLoaderFactoryBundle, which intermittently breaks the
                // initial navigation. `AddressChange` requests the fallback
                // icon only after a real URL has committed.
            }
            BrowserEvent::TitleChange {
                tab_id,
                title,
                sequence,
            } => {
                if sequence != 0 {
                    let last = self
                        .title_event_sequences
                        .get(&tab_id)
                        .copied()
                        .unwrap_or(0);
                    if sequence < last {
                        return;
                    }
                    self.title_event_sequences.insert(tab_id, sequence);
                }
                if self.interstitial_by_tab.contains_key(&tab_id) {
                    return;
                }
                let title = sanitize_chrome_text(&title);
                let ephemeral = self.is_ephemeral_tab(tab_id);
                let mut history_update = None;
                if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
                    tab.title = title.clone();
                    if !ephemeral && !chrome_pages::is_chrome_url(&tab.url) {
                        history_update = Some((tab.url.clone(), title));
                    }
                }
                if let Some(update) = history_update {
                    self.pending_history_titles.insert(tab_id, update);
                }
            }
            BrowserEvent::AddressChange {
                tab_id,
                url,
                sequence,
            } => {
                if sequence != 0 {
                    let last = self
                        .address_event_sequences
                        .get(&tab_id)
                        .copied()
                        .unwrap_or(0);
                    if sequence < last {
                        return;
                    }
                    self.address_event_sequences.insert(tab_id, sequence);
                }
                // A committed navigation invalidates any prompt from the page
                // that was showing before it. Drop the callback here instead of
                // running it while Chromium is tearing down the prompt.
                if self.interstitial_by_tab.contains_key(&tab_id) {
                    // A blocked navigation must never be overwritten by a stale
                    // about:blank/address update or record history.
                    return;
                }
                if !is_blank_navigation_url(&url) {
                    self.pending_chrome_navigations.remove(&tab_id);
                    self.pending_navigation_returns.remove(&tab_id);
                }
                self.find_auth.remove(&tab_id);
                self.discard_media_permissions_for_tab(tab_id);
                let committed_initial = !is_blank_navigation_url(&url)
                    && self.pending_navigation_checks.remove(&tab_id).is_some();
                if committed_initial {
                    let is_bank = self
                        .tabs
                        .iter()
                        .find(|tab| tab.id == tab_id)
                        .is_some_and(|tab| Self::is_bank_workspace(tab.workspace_id));
                    let logged_url = if is_bank {
                        banking::banking_log_target(&url)
                    } else {
                        url.clone()
                    };
                    tracing::info!("Initial navigation committed for tab {tab_id}: {logged_url}");
                }
                self.banking_certificate_error_toast_tabs.remove(&tab_id);
                let ephemeral = self.is_ephemeral_tab(tab_id);
                if let Some((pending_url, pending_title)) =
                    self.pending_history_titles.remove(&tab_id)
                {
                    if !ephemeral && !chrome_pages::is_chrome_url(&pending_url) {
                        if let Some(ref storage) = self.storage {
                            storage.update_history_title(pending_url, pending_title);
                        }
                    }
                }
                let mut fallback = None;
                let mut reset_banking_upgrade_attempts = false;
                self.set_top_frame_url(tab_id, &url);
                if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
                    if tab.url != url {
                        // A new site needs a fresh favicon; stale pixels must not
                        // linger in the tab strip.
                        tab.favicon = None;
                        self.requested_favicons.retain(|(id, _)| *id != tab_id);
                        self.pending_favicon_urls.remove(&tab_id);
                        self.resolved_favicons.remove(&tab_id);
                        self.last_favicon_urls.remove(&tab_id);
                        self.favicon_preferences.remove(&tab_id);
                    }
                    fallback = fallback_favicon_url(&url);
                    tab.url = url.clone();
                    reset_banking_upgrade_attempts =
                        Self::is_bank_workspace(tab.workspace_id) && is_https_navigation_url(&url);
                    if !ephemeral && !chrome_pages::is_chrome_url(&url) {
                        if let Some(ref storage) = self.storage {
                            storage.record_visit(url, tab.title.clone());
                        }
                    }
                }
                if reset_banking_upgrade_attempts {
                    // Reset the consecutive-upgrade cap only on a committed
                    // HTTPS navigation for a live Banking tab.
                    self.banking_https_attempts.remove(&tab_id);
                }
                self.session_sync_pending = true;
                if let Some(fallback) = fallback {
                    self.favicon_preferences.entry(tab_id).or_default();
                    self.request_favicon_downloads(tab_id, vec![fallback]);
                }
            }
            BrowserEvent::LoadingStateChange {
                tab_id,
                is_loading,
                can_go_back,
                can_go_forward,
            } => {
                if is_loading {
                    self.banking_certificate_error_toast_tabs.remove(&tab_id);
                }
                if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
                    tab.is_loading = is_loading;
                    tab.can_go_back = can_go_back;
                    tab.can_go_forward = can_go_forward;
                }
            }
            BrowserEvent::LoadingProgressChange {
                tab_id: _,
                progress: _,
            } => {}
            BrowserEvent::ConnectionStatusChange {
                tab_id,
                status,
                generation,
                sequence,
            } => {
                // Accept status only from the currently installed browser
                // generation or the active pending spawn generation.
                let installed = self.tab_browser_generations.get(&tab_id).copied();
                let pending = self.tab_active_spawn_generation.get(&tab_id).copied();
                if installed != Some(generation) && pending != Some(generation) {
                    return;
                }
                if sequence != 0 {
                    let last = self
                        .status_event_sequences
                        .get(&tab_id)
                        .copied()
                        .unwrap_or(0);
                    if sequence < last {
                        return;
                    }
                    self.status_event_sequences.insert(tab_id, sequence);
                }
                if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
                    tab.connection_security = status;
                }
            }
            BrowserEvent::BankingHttpsUpgrade { tab_id, url } => {
                self.handle_banking_https_upgrade(tab_id, &url);
            }
            BrowserEvent::BankingConnectionBlocked {
                tab_id,
                url,
                reason,
            } => {
                banking::log_banking_navigation_blocked(tab_id, &url, &reason);
                let tab_workspace = self
                    .tabs
                    .iter()
                    .find(|tab| tab.id == tab_id)
                    .map(|tab| tab.workspace_id);
                if banking::is_certificate_error_reason(&reason) {
                    // Certificate-error toasts stay scoped to the active
                    // Banking workspace and to one toast per navigation.
                    let is_bank = tab_workspace.is_some_and(Self::is_bank_workspace);
                    if !is_bank || tab_workspace != Some(self.active_workspace_id) {
                        return;
                    }
                    if !self.banking_certificate_error_toast_tabs.insert(tab_id) {
                        return;
                    }
                }
                self.queue_bank_toast(ToastKind::Error, "Banking", reason);
            }
            BrowserEvent::ChromePageUnsupported {
                tab_id,
                url,
                generation,
            } => {
                if self.tab_is_bank_workspace(tab_id) {
                    return;
                }
                if !self.event_matches_live_generation(tab_id, generation) {
                    return;
                }
                let url = chrome_pages::bounded_chrome_url(&url);
                if !chrome_pages::is_unsupported_chrome_url(&url) {
                    return;
                }
                self.show_chrome_page_interstitial(
                    tab_id,
                    url,
                    InterstitialKind::UnsupportedChromePage,
                    None,
                );
            }
            BrowserEvent::ChromePageNavigationStarted {
                tab_id,
                url,
                generation,
            } => {
                if self.tab_is_bank_workspace(tab_id) {
                    return;
                }
                if !self.event_matches_live_generation(tab_id, generation) {
                    return;
                }
                let url = chrome_pages::bounded_chrome_url(&url);
                if !chrome_pages::is_supported_chrome_url(&url) {
                    return;
                }
                self.record_pending_chrome_navigation(tab_id, &url, Some(generation));
            }
            BrowserEvent::ChromePageLoadFailed {
                tab_id,
                url,
                generation,
                error_text,
            } => {
                if self.tab_is_bank_workspace(tab_id) {
                    return;
                }
                if !self.event_matches_live_generation(tab_id, generation) {
                    return;
                }
                let url = chrome_pages::bounded_chrome_url(&url);
                if !chrome_pages::is_supported_chrome_url(&url) {
                    return;
                }
                let Some(failed_key) = chrome_pages::chrome_url_key(&url) else {
                    return;
                };
                let pending_target = self.pending_chrome_navigations.get(&tab_id).cloned();
                let matches_target = match pending_target.as_ref() {
                    Some(pending) => {
                        pending.key == failed_key
                            && pending
                                .generation
                                .is_none_or(|pending_generation| pending_generation == generation)
                    }
                    None => {
                        self.tabs
                            .iter()
                            .find(|tab| tab.id == tab_id)
                            .and_then(|tab| chrome_pages::chrome_url_key(&tab.url))
                            .as_deref()
                            == Some(failed_key.as_str())
                    }
                };
                if !matches_target {
                    return;
                }
                let (display_url, return_target) = match pending_target {
                    Some(pending) => (pending.url, pending.return_target),
                    None => (url, None),
                };
                self.pending_chrome_navigations.remove(&tab_id);
                if let Some(previous) = return_target {
                    self.pending_navigation_returns
                        .entry(tab_id)
                        .or_insert(previous);
                }
                self.show_chrome_page_interstitial(
                    tab_id,
                    display_url,
                    InterstitialKind::ChromePageLoadFailed,
                    Some(&error_text),
                );
            }
            BrowserEvent::RequestBlocked { tab_id } => {
                // Re-check the effective gate when the event is handled so a
                // stale event queued just before a tab/global toggle does not
                // increment the count after blocking was switched off.
                let global_enabled = self.adblock_enabled.load(Ordering::Acquire);
                if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
                    let tab_enabled = tab.adblock_enabled.load(Ordering::Acquire);
                    if adblocker::effective_tab_adblock_enabled(global_enabled, tab_enabled) {
                        tab.blocked_requests += 1;
                    }
                }
            }
            BrowserEvent::ReputationCheckRequested {
                request_id,
                tab_id,
                url,
                generation,
                callback,
            } => {
                if self.shutting_down {
                    callback.cancel();
                    return;
                }
                let tab_live = self
                    .tabs
                    .iter()
                    .any(|tab| tab.id == tab_id && tab.state != TabState::Hibernated);
                let installed = self.tab_browser_generations.get(&tab_id).copied();
                let pending = self.tab_active_spawn_generation.get(&tab_id).copied();
                if !tab_live || (installed != Some(generation) && pending != Some(generation)) {
                    tracing::debug!(
                        "Canceling stale reputation check request {request_id} for tab {tab_id} generation {generation}"
                    );
                    callback.cancel();
                    return;
                }
                // A new main-frame navigation supersedes any earlier pending
                // check for the same tab. Keep any existing interstitial until
                // an explicit DismissInterstitial action clears it.
                self.cancel_pending_reputation_for_tab(tab_id);
                let allow_remote =
                    self.tabs
                        .iter()
                        .find(|tab| tab.id == tab_id)
                        .is_some_and(|tab| {
                            !Self::is_private_workspace(tab.workspace_id)
                                && !Self::is_bank_workspace(tab.workspace_id)
                        });
                match self.reputation_worker.check_with_remote_policy(
                    request_id,
                    tab_id,
                    url.clone(),
                    generation,
                    allow_remote,
                ) {
                    Ok(()) => {
                        self.pending_reputation_checks.insert(
                            request_id,
                            PendingReputationCheck {
                                tab_id,
                                url,
                                generation,
                                callback,
                                created_at: Instant::now(),
                            },
                        );
                    }
                    Err(error) => {
                        callback.cancel();
                        tracing::warn!(
                            "Reputation worker unavailable for tab {tab_id}; canceling navigation fail-closed: {error}"
                        );
                        self.apply_reputation_block(
                            tab_id,
                            url,
                            ReputationVerdict {
                                blocked: true,
                                source: "URL reputation check".to_string(),
                                reason: "The navigation was blocked because the reputation worker is unavailable".to_string(),
                            },
                        );
                    }
                }
            }
            BrowserEvent::ReputationFailClosed {
                tab_id,
                url,
                generation,
                reason,
            } => {
                if self.shutting_down {
                    return;
                }
                let tab_live = self
                    .tabs
                    .iter()
                    .any(|tab| tab.id == tab_id && tab.state != TabState::Hibernated);
                let installed = self.tab_browser_generations.get(&tab_id).copied();
                let pending = self.tab_active_spawn_generation.get(&tab_id).copied();
                if !tab_live || (installed != Some(generation) && pending != Some(generation)) {
                    return;
                }
                self.cancel_pending_reputation_for_tab(tab_id);
                self.apply_reputation_block(
                    tab_id,
                    url,
                    ReputationVerdict {
                        blocked: true,
                        source: "URL reputation check".to_string(),
                        reason,
                    },
                );
            }
            BrowserEvent::ReputationVerdictReady {
                request_id,
                tab_id,
                generation,
                verdict,
            } => {
                let Some(pending) = self.pending_reputation_checks.remove(&request_id) else {
                    tracing::debug!(
                        "Ignoring late reputation verdict {request_id} for tab {tab_id}"
                    );
                    return;
                };
                if pending.tab_id != tab_id || pending.generation != generation {
                    pending.callback.cancel();
                    return;
                }
                let still_live = !self.shutting_down
                    && self
                        .tabs
                        .iter()
                        .any(|tab| tab.id == tab_id && tab.state != TabState::Hibernated);
                let installed = self.tab_browser_generations.get(&tab_id).copied();
                let active_spawn = self.tab_active_spawn_generation.get(&tab_id).copied();
                let generation_current =
                    installed == Some(generation) || active_spawn == Some(generation);
                if !still_live || !generation_current {
                    pending.callback.cancel();
                    return;
                }
                if verdict.blocked {
                    pending.callback.block();
                    self.apply_reputation_block(tab_id, pending.url, verdict);
                } else if self.interstitial_by_tab.contains_key(&tab_id) {
                    // The underlying page must not navigate itself away while
                    // the warning is displayed; only explicit dismissal clears it.
                    pending.callback.block();
                } else {
                    pending.callback.allow();
                    self.pending_navigation_returns.remove(&tab_id);
                    self.pending_navigation_checks.remove(&tab_id);
                }
            }
            BrowserEvent::ThreatFeedReloaded { count, error } => {
                if let Some(error) = error {
                    self.queue_reputation_toast(
                        ToastKind::Error,
                        format!("Could not reload threat feeds: {error}"),
                    );
                } else {
                    self.queue_reputation_toast(
                        ToastKind::Success,
                        format!("Loaded {count} threat feed entries"),
                    );
                }
            }
            BrowserEvent::FindResult {
                tab_id,
                identifier: _,
                count,
                active_match_ordinal,
                final_update,
            } => {
                // The rich shim owns snippets; CEF remains authoritative for the
                // fast substring count and active match ordinal. `identifier`
                // is CEF's own ordinal and must not replace our shim request id,
                // otherwise late snippet payloads would look stale.
                let Some(current) = self.find_results.get(&tab_id).copied() else {
                    return;
                };
                if current.advanced || current.pending {
                    return;
                }
                self.find_results.insert(
                    tab_id,
                    FindResultSnapshot {
                        count,
                        active_ordinal: active_match_ordinal,
                        final_update,
                        request_id: current.request_id,
                        advanced: false,
                        pending: false,
                    },
                );
            }
            BrowserEvent::FindResultRich {
                tab_id,
                request_id,
                auth,
                count,
                active_ordinal,
                snippets,
                error,
                cleared,
            } => {
                if self.find_auth.get(&tab_id).copied() != Some((request_id, auth)) {
                    return;
                }
                let current = self.find_results.get(&tab_id).copied();
                if cleared {
                    if current.is_some_and(|result| result.request_id == request_id) {
                        self.find_results.remove(&tab_id);
                        self.find_snippets.remove(&tab_id);
                        self.find_errors.remove(&tab_id);
                    }
                    return;
                }
                if !current.is_some_and(|result| result.request_id == request_id) {
                    // Late payload from a superseded query or a page-forged
                    // request id: ignore it completely.
                    return;
                }
                if !snippets.is_empty() {
                    let sanitized: Vec<FindSnippet> = snippets
                        .into_iter()
                        .take(80)
                        .map(|mut snippet| {
                            snippet.before = sanitize_bounded_text(&snippet.before, 120);
                            snippet.matched = sanitize_bounded_text(&snippet.matched, 120);
                            snippet.after = sanitize_bounded_text(&snippet.after, 120);
                            snippet.heading = sanitize_bounded_text(&snippet.heading, 160);
                            snippet.href = sanitize_bounded_text(&snippet.href, 512);
                            snippet.line = sanitize_bounded_text(&snippet.line, 400);
                            snippet.sentence = sanitize_bounded_text(&snippet.sentence, 400);
                            snippet.term_index = snippet.term_index.min(7);
                            snippet
                        })
                        .collect();
                    self.find_snippets.insert(tab_id, sanitized);
                }
                let error = sanitize_bounded_text(&error, 240);
                if !error.is_empty() {
                    self.find_errors.insert(tab_id, error);
                    self.find_results.remove(&tab_id);
                    self.find_snippets.remove(&tab_id);
                    return;
                }
                self.find_errors.remove(&tab_id);
                self.find_results.insert(
                    tab_id,
                    FindResultSnapshot {
                        count,
                        active_ordinal,
                        final_update: true,
                        request_id,
                        advanced: current.is_some_and(|result| result.advanced),
                        pending: false,
                    },
                );
            }
            BrowserEvent::PrintDefaultsLoaded { tab_id: _, options } => {
                let previous = self.print_options.clone();
                self.print_options = merge_print_defaults(&previous, &options);
            }
            BrowserEvent::PrintDialogRequested {
                tab_id,
                has_selection,
                callback,
            } => self.handle_print_dialog_requested(tab_id, has_selection, callback),
            BrowserEvent::PrintersDiscovered {
                printers,
                default_printer,
            } => {
                self.print_printers = printers;
                self.print_default_printer = default_printer;
                if let Some(pending) = self.pending_print_dialog.as_mut() {
                    if pending.options.printer.is_empty() {
                        pending.options.printer = self.print_default_printer.clone();
                    }
                }
            }
            BrowserEvent::PrintJobFinished {
                tab_id,
                success,
                message,
                callback,
            } => self.handle_print_job_finished(tab_id, success, message, callback),
            BrowserEvent::BrowserClosed { tab_id, browser_id } => {
                // CEF browser is gone (user tab close, hibernation, or app shutdown).
                // Never remove the tab metadata here — only release the matching
                // handle and discard its prompts when the identity/lifecycle matches.
                // Never untrack a live Bank browser or pop an unrelated pending
                // close when CEF omits the browser id.
                tracing::info!(
                    "Received BrowserClosed for tab {} browser {:?} (pending before: {})",
                    tab_id,
                    browser_id,
                    self.pending_browser_closes()
                );
                let current_id = self
                    .tabs
                    .iter()
                    .find(|tab| tab.id == tab_id)
                    .and_then(|tab| tab.browser.as_ref())
                    .map(|browser| browser.identifier());
                let identity_applies = browser_close_applies_to_tab(current_id, browser_id);
                // Only untrack Bank main/DevTools tracking when the close
                // identity applies so a stale or id-less close cannot remove a
                // live Bank browser's tracking.
                if identity_applies {
                    self.untrack_bank_main_browser(tab_id, browser_id);
                    if let Some(id) = browser_id {
                        if self
                            .bank_devtools_browsers
                            .get(&tab_id)
                            .is_some_and(|tracked| tracked.contains(&id))
                        {
                            self.untrack_bank_devtools_browser(tab_id, Some(id));
                        }
                    }
                }
                // Still acknowledge pending close bookkeeping for a known
                // stale browser id before returning.
                let tracked = self.acknowledge_browser_close(browser_id);
                if browser_id.is_some() && !tracked {
                    tracing::warn!(
                        "Acknowledged unmatched BrowserClosed for tab {tab_id} browser {browser_id:?}"
                    );
                }
                if !identity_applies {
                    tracing::info!(
                        "Ignoring stale BrowserClosed for tab {tab_id}: live browser {current_id:?} differs from {browser_id:?}"
                    );
                    return;
                }
                if current_id.is_none() && browser_id.is_some() && self.pending_browser_creates > 0
                {
                    tracing::info!(
                        "Ignoring stale BrowserClosed for tab {tab_id} browser {browser_id:?}: replacement browser creation is pending"
                    );
                    return;
                }
                self.pending_navigation_checks.remove(&tab_id);
                self.cancel_pending_reputation_for_tab(tab_id);
                self.discard_media_permissions_for_tab(tab_id);
                self.release_print_resources_for_tab(tab_id);
                let mut respawn_active: Option<(u64, String)> = None;
                if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
                    if browser_identity_matches(current_id, browser_id) {
                        tab.browser = None;
                        tab.connection_security = ConnectionSecurity::Unknown;
                        self.tab_browser_generations.remove(&tab_id);
                        self.status_event_sequences.remove(&tab_id);
                        self.tab_context_buckets.remove(&tab_id);
                        self.tab_bridge_tokens.remove(&tab_id);
                        if let Some(devtools_browser) = tab.devtools.docked_browser.take() {
                            Self::hide_devtools_browser_view(&devtools_browser);
                            Self::close_tracked_browser(
                                &mut self.pending_browser_closes,
                                devtools_browser,
                            );
                        }
                        tab.devtools.reset_closed();
                        tab.devtools.pending_create = None;
                        if !self.shutting_down && tab.state != TabState::Hibernated {
                            if self.active_tab_id == Some(tab_id) {
                                tab.state = TabState::Active;
                                respawn_active = Some((tab_id, tab.url.clone()));
                            } else {
                                tab.state = TabState::Background {
                                    since: Instant::now(),
                                };
                            }
                        }
                    }
                }
                if let Some((id, url)) = respawn_active {
                    self.queue_browser_spawn(id, url, BrowserSpawnMode::ActiveOnly);
                }
            }
            BrowserEvent::BrowserShortcut { tab_id, shortcut } => match shortcut {
                BrowserShortcut::NewTab => {
                    self.create_tab(None, true);
                }
                BrowserShortcut::NewPrivateWindow => {
                    self.new_private_window();
                }
                BrowserShortcut::CloseTab => {
                    self.close_tab(tab_id);
                }
                BrowserShortcut::ReopenClosedTab => {
                    self.reopen_closed_tab();
                }
                BrowserShortcut::ReloadPage { ignore_cache } => {
                    self.handle_ui_action(UiAction::Reload {
                        tab_id,
                        ignore_cache,
                    });
                }
                BrowserShortcut::OpenCommandPalette => {
                    self.command_palette_requested = true;
                }
                BrowserShortcut::OpenDevTools => {
                    self.show_dev_tools(tab_id);
                }
                BrowserShortcut::FindInPage => {
                    self.find_requested = true;
                }
                BrowserShortcut::Print => self.print(tab_id),
                BrowserShortcut::OpenSettings => {
                    self.settings_requested = true;
                }
                BrowserShortcut::OpenDownloads => {
                    // The shell owns the shared overlay and downloads bubble.
                    // This flag makes all shortcut sources converge on one path.
                    self.downloads_requested = true;
                }
                BrowserShortcut::OpenBookmarkManager => {
                    self.bookmark_manager_requested = true;
                }
                BrowserShortcut::OpenHistory => {
                    self.history_requested = true;
                }
                BrowserShortcut::CopyUrl => {
                    // The shell owns the egui clipboard, so hand the request to
                    // the same deferred path used by the winit shortcut.
                    self.copy_url_requested = true;
                }
                BrowserShortcut::Quit => {
                    // The shell exits the event loop from its own shortcut
                    // path; TabManager must never call process::exit().
                }
            },
            BrowserEvent::ViewSource { tab_id, url } => {
                if url.is_empty() {
                    return;
                }
                let base = url.strip_prefix("view-source:").unwrap_or(&url);
                let scheme_ok = url::Url::parse(base)
                    .ok()
                    .is_some_and(|parsed| matches!(parsed.scheme(), "http" | "https" | "file"));
                if !scheme_ok {
                    tracing::warn!("Refusing view-source request for disallowed URL scheme");
                    return;
                }
                let source_url = if url.starts_with("view-source:") {
                    url
                } else {
                    format!("view-source:{}", url)
                };
                // Fail closed if the originating tab is gone: falling back to
                // the active workspace could leak an incognito URL into the
                // normal persistent space.
                let Some(workspace_id) = self
                    .tabs
                    .iter()
                    .find(|tab| tab.id == tab_id)
                    .map(|tab| tab.workspace_id)
                else {
                    return;
                };
                if Self::is_private_workspace(workspace_id) {
                    self.ensure_private_workspace();
                } else if Self::is_bank_workspace(workspace_id) {
                    self.ensure_bank_workspace();
                }
                let existing = self
                    .tabs
                    .iter()
                    .find(|tab| tab.workspace_id == workspace_id && tab.url == source_url)
                    .map(|tab| tab.id);
                if let Some(id) = existing {
                    self.focus_tab(id);
                } else {
                    self.insert_tab_in_workspace(
                        Some(source_url),
                        None,
                        None,
                        true,
                        false,
                        workspace_id,
                    );
                }
            }
            BrowserEvent::FaviconUrlChanged { tab_id, urls } => {
                if self.last_favicon_urls.get(&tab_id) == Some(&urls) {
                    return;
                }
                let preferred = preferred_favicon_url(&urls);
                let mut candidates: Vec<String> = preferred.clone().into_iter().collect();
                if let Some(tab) = self.tabs.iter().find(|t| t.id == tab_id) {
                    if let Some(fallback) = fallback_favicon_url(&tab.url) {
                        if !candidates.contains(&fallback) {
                            candidates.push(fallback);
                        }
                    }
                }
                self.favicon_preferences
                    .insert(tab_id, preferred.unwrap_or_default());
                self.last_favicon_urls.insert(tab_id, urls);
                self.requested_favicons.retain(|(id, _)| *id != tab_id);
                self.resolved_favicons.remove(&tab_id);
                self.request_favicon_downloads(tab_id, candidates);
            }
            BrowserEvent::FaviconLoaded {
                tab_id,
                url,
                rgba,
                width,
                height,
            } => {
                if !self.requested_favicons.contains(&(tab_id, url.clone())) {
                    return;
                }

                let preferred = self
                    .favicon_preferences
                    .get(&tab_id)
                    .cloned()
                    .unwrap_or_default();
                if !preferred.is_empty() {
                    let current_is_preferred = self
                        .tabs
                        .iter()
                        .find(|t| t.id == tab_id)
                        .and_then(|t| t.favicon.as_ref())
                        .map(|favicon| favicon.url == preferred)
                        .unwrap_or(false);
                    if current_is_preferred && url != preferred {
                        return;
                    }
                    if url != preferred && !self.resolved_favicons.insert(tab_id) {
                        return;
                    }
                    if url == preferred {
                        self.resolved_favicons.insert(tab_id);
                    }
                } else if !self.resolved_favicons.insert(tab_id) {
                    return;
                }

                let logged_url = if self
                    .tabs
                    .iter()
                    .find(|tab| tab.id == tab_id)
                    .is_some_and(|tab| Self::is_bank_workspace(tab.workspace_id))
                {
                    banking::banking_log_target(&url)
                } else {
                    url.clone()
                };
                tracing::info!(
                    "Using favicon for tab {} from {} ({}x{})",
                    tab_id,
                    logged_url,
                    width,
                    height
                );
                if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
                    tab.favicon = Some(Favicon {
                        url,
                        rgba,
                        width,
                        height,
                    });
                }
            }
            BrowserEvent::NewWindow { url } => {
                if let Some(url) = client::validate_popup_route_url(&url) {
                    self.create_tab(Some(url), true);
                }
            }
            BrowserEvent::OpenUrlFromTab {
                tab_id,
                url,
                background,
            } => {
                let Some(url) = client::validate_popup_route_url(&url) else {
                    return;
                };
                // Popups and middle-clicks inherit the originating tab's
                // workspace, so an incognito page cannot escape to a normal
                // (persisted) browser context.
                // Fail closed when the source tab is gone so a late incognito
                // event can never open in the currently active normal space.
                let Some(source_workspace) = self
                    .tabs
                    .iter()
                    .find(|tab| tab.id == tab_id)
                    .map(|tab| tab.workspace_id)
                else {
                    return;
                };
                if Self::is_bank_workspace(source_workspace) && chrome_pages::is_chrome_url(&url) {
                    return;
                }
                if Self::is_private_workspace(source_workspace) {
                    self.ensure_private_workspace();
                } else if Self::is_bank_workspace(source_workspace) {
                    self.ensure_bank_workspace();
                }
                if background {
                    self.create_background_tab_in_workspace(url, source_workspace);
                } else {
                    self.insert_tab_in_workspace(
                        Some(url),
                        None,
                        None,
                        true,
                        false,
                        source_workspace,
                    );
                }
            }
            BrowserEvent::BrowserProfilesDetected { profiles } => {
                self.browser_import_profiles = Some(profiles);
            }
            BrowserEvent::BrowserImportProgress { message } => {
                self.browser_import_progress = Some(message);
            }
            BrowserEvent::BrowserImportFinished { report } => {
                self.browser_import_cancel = None;
                self.browser_import_report = Some(report.clone());
                // Imported rows are committed on the SQLite worker, so both
                // in-memory mirrors must be refreshed before the managers can
                // show them. Replies are awaited off-thread; winit never blocks.
                if report.success() && report.bookmarks_found > 0 {
                    self.request_bookmark_refresh();
                }
                if report.success() && report.history_found > 0 {
                    self.request_history_refresh();
                }
            }
            BrowserEvent::BrowserDataExported { files, errors } => {
                let success = errors.is_empty() && !files.is_empty();
                let message = if success {
                    format!(
                        "Saved {} export file(s) to your download folder.",
                        files.len()
                    )
                } else if errors.is_empty() {
                    "No export files were written.".to_string()
                } else {
                    errors.join(" ")
                };
                self.export_toasts
                    .push_back(ExportToast { success, message });
            }
            BrowserEvent::BookmarksReloaded { mut bookmarks } => {
                bookmarks.retain(|bookmark| !Self::is_ephemeral_workspace(bookmark.workspace_id));
                self.bookmarks = bookmarks;
            }
            BrowserEvent::HistoryLoaded { items } => {
                self.history = items;
            }
            BrowserEvent::BankContextInitialized {
                token,
                ready,
                error,
            } => {
                self.handle_bank_context_initialized(token, ready, error, Instant::now());
            }
            BrowserEvent::BankCleanupProgress {
                token,
                step,
                success,
                error,
            } => {
                let now = Instant::now();
                let matching = self.bank_cleanup.as_ref().is_some_and(|job| {
                    job.current_callback_token == Some(token)
                        && job.coordinator.is_awaiting()
                        && job.coordinator.current_step() == Some(step)
                });
                if !matching {
                    tracing::info!(
                        "Ignoring stale Banking cleanup callback for callback token {token} step {step:?}"
                    );
                    return;
                }
                let job_token = self.bank_cleanup.as_ref().map_or(0, |job| job.token);
                if let Some(job) = self.bank_cleanup.as_mut() {
                    job.current_callback_token = None;
                }
                if success {
                    let completed = self
                        .bank_cleanup
                        .as_mut()
                        .is_some_and(|job| job.coordinator.on_step_success(step, now));
                    if completed {
                        self.finish_bank_cleanup_success(job_token);
                    }
                    self.advance_bank_cleanup(now);
                } else {
                    let message = if error.trim().is_empty() {
                        format!("{} failed", step.label())
                    } else {
                        error
                    };
                    let delay = self
                        .bank_cleanup
                        .as_mut()
                        .and_then(|job| job.coordinator.on_step_failure(step, message.clone(), now))
                        .unwrap_or(workspace_context::BANK_CLEAR_RETRY_BASE);
                    self.report_bank_cleanup_failure(job_token, step, message, delay);
                }
            }
            BrowserEvent::BankCleanupComplete { token } => {
                tracing::info!("Banking cleanup notification: token {token} complete");
            }
            BrowserEvent::BankCleanupFailure { token, message } => {
                if !self
                    .bank_cleanup
                    .as_ref()
                    .is_some_and(|job| job.token == token)
                {
                    tracing::info!("Ignoring stale Banking cleanup failure for token {token}");
                    return;
                }
                if !self.bank_cleanup_failure_toast_sent {
                    self.bank_cleanup_failure_toast_sent = true;
                    tracing::error!("Banking cleanup failure for token {token}: {message}");
                    self.queue_bank_toast(
                        ToastKind::Error,
                        "Banking cleanup failed",
                        format!(
                            "{message}. Retrying automatically; Banking data stays isolated until cleanup succeeds."
                        ),
                    );
                }
            }
            BrowserEvent::BankStartupReport { message } => {
                tracing::error!("{message}");
                self.queue_bank_toast(ToastKind::Error, "Banking", message);
            }
        }
    }

    /// Current per-load bridge token for a tab, creating a lazy handle for
    /// test-only tabs that were never spawned through CEF.
    fn bridge_token_for_tab(&mut self, tab_id: u64) -> u64 {
        let token = self
            .tab_bridge_tokens
            .entry(tab_id)
            .or_insert_with(|| Arc::new(AtomicU64::new(find::fresh_bridge_token())));
        let value = token.load(Ordering::Acquire);
        if value == 0 {
            let refreshed = find::fresh_bridge_token();
            token.store(refreshed, Ordering::Release);
            refreshed
        } else {
            value
        }
    }

    /// Execute a small find script in a live tab. A missing frame means the tab
    /// hibernated or navigated while the user was typing; the request is simply
    /// dropped instead of touching CEF from the wrong thread.
    fn execute_find_script(&self, tab_id: u64, script: &str) -> bool {
        self.tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .and_then(|tab| tab.browser.as_ref())
            .and_then(|browser| browser.main_frame())
            .map(|frame| {
                frame.execute_java_script(Some(&CefString::from(script)), None, 0);
            })
            .is_some()
    }

    /// Run find on one tab or, for the cross-tab scope, every live tab.
    ///
    /// Plain substring queries use the fast native CEF matcher and the rich
    /// shim only for snippets. Regex, whole-word, and multi-term queries use the
    /// `TreeWalker`/`CSS.highlights` path exclusively. Hibernated tabs have no
    /// `BrowserHost`, so they are skipped here; clicking one in the results list
    /// wakes it and re-runs the query.
    pub fn find_in_page(
        &mut self,
        tab_id: u64,
        query: &str,
        forward: bool,
        match_case: bool,
        find_next: bool,
        options: FindOptions,
    ) {
        let targets: Vec<u64> = if options.all_tabs {
            // Include hibernated tabs so the query can wait for them to wake;
            // `find_next` and the script executor silently skip tabs with no
            // live frame.
            self.tabs.iter().map(|tab| tab.id).collect()
        } else {
            vec![tab_id]
        };
        if targets.is_empty() {
            return;
        }

        if query.is_empty() {
            for target in targets {
                self.stop_finding(target, true);
                self.pending_find_on_wake.remove(&target);
            }
            return;
        }

        // Move between existing matches without rebuilding the DOM ranges.
        if find_next {
            for target in targets {
                if !options.is_advanced() {
                    let Some(tab) = self.tabs.iter().find(|tab| tab.id == target) else {
                        continue;
                    };
                    if let Some(host) = tab.browser.as_ref().and_then(|browser| browser.host()) {
                        let text = CefString::from(query);
                        host.find(Some(&text), i32::from(forward), i32::from(match_case), 1);
                    }
                }
                let owner = *self
                    .find_owners
                    .entry(target)
                    .or_insert_with(find::fresh_bridge_token);
                let bridge_token = self.bridge_token_for_tab(target);
                let script = find::next_script(owner, bridge_token, forward);
                if !self.execute_find_script(target, &script) {
                    tracing::debug!("Find-next skipped for tab {target}: no live frame");
                }
            }
            return;
        }

        let request_id = self.next_find_request_id;
        self.next_find_request_id = self.next_find_request_id.wrapping_add(1).max(1);

        for target in targets {
            let has_browser = self
                .tabs
                .iter()
                .find(|tab| tab.id == target)
                .is_some_and(|tab| tab.browser.is_some());
            if !has_browser {
                self.pending_find_on_wake.insert(
                    target,
                    PendingFindRequest {
                        query: query.to_string(),
                        match_case,
                        // Waking this tab is a single-tab replay, not a new
                        // cross-tab sweep that would restart every live search.
                        options: FindOptions {
                            all_tabs: false,
                            ..options
                        },
                    },
                );
                self.find_results.insert(
                    target,
                    FindResultSnapshot {
                        count: -1,
                        active_ordinal: -1,
                        final_update: false,
                        request_id,
                        advanced: options.is_advanced(),
                        pending: true,
                    },
                );
                self.find_snippets.remove(&target);
                self.find_errors.remove(&target);
                continue;
            }

            self.find_results.insert(
                target,
                FindResultSnapshot {
                    count: 0,
                    active_ordinal: -1,
                    final_update: false,
                    request_id,
                    advanced: options.is_advanced(),
                    pending: false,
                },
            );
            self.find_snippets.remove(&target);
            self.find_errors.remove(&target);

            if !options.is_advanced() {
                let Some(tab) = self.tabs.iter().find(|tab| tab.id == target) else {
                    continue;
                };
                if let Some(host) = tab.browser.as_ref().and_then(|browser| browser.host()) {
                    let text = CefString::from(query);
                    host.find(Some(&text), i32::from(forward), i32::from(match_case), 0);
                }
            }

            let owner = *self
                .find_owners
                .entry(target)
                .or_insert_with(find::fresh_bridge_token);
            let bridge_token = self.bridge_token_for_tab(target);
            let auth = find::fresh_bridge_token();
            self.find_auth.insert(target, (request_id, auth));
            let script = find::run_script(
                owner,
                bridge_token,
                request_id,
                auth,
                query,
                match_case,
                options.regex,
                options.whole_word,
                options.multi_term,
            );
            if !self.execute_find_script(target, &script) {
                tracing::debug!("Rich find skipped for tab {target}: no live frame");
            }
        }
    }

    /// Focus one rich match ordinal, scrolling it into view.
    pub fn jump_to_find_match(&mut self, tab_id: u64, ordinal: i32) {
        let Some(owner) = self.find_owners.get(&tab_id).copied() else {
            return;
        };
        let bridge_token = self.bridge_token_for_tab(tab_id);
        let script = find::focus_script(owner, bridge_token, ordinal);
        if !self.execute_find_script(tab_id, &script) {
            tracing::debug!("Find jump skipped for tab {tab_id}: no live frame");
        }
    }

    /// Clear find highlights (or just the active selection) on a tab.
    pub fn stop_finding(&mut self, tab_id: u64, clear_selection: bool) {
        if let Some(tab) = self.tabs.iter().find(|tab| tab.id == tab_id) {
            if let Some(host) = tab.browser.as_ref().and_then(|browser| browser.host()) {
                host.stop_finding(i32::from(clear_selection));
            }
        }
        if clear_selection {
            self.find_auth.remove(&tab_id);
            if let Some(owner) = self.find_owners.get(&tab_id).copied() {
                let bridge_token = self.bridge_token_for_tab(tab_id);
                let script = find::clear_script(owner, bridge_token);
                self.execute_find_script(tab_id, &script);
            }
            self.pending_find_on_wake.remove(&tab_id);
            self.find_results.remove(&tab_id);
            self.find_snippets.remove(&tab_id);
            self.find_errors.remove(&tab_id);
        }
    }

    /// Clear every find session when the shared find bar is dismissed.
    pub fn stop_finding_all(&mut self, clear_selection: bool) {
        let ids: Vec<u64> = self.tabs.iter().map(|tab| tab.id).collect();
        for tab_id in ids {
            self.stop_finding(tab_id, clear_selection);
        }
    }

    /// Open the platform print dialog for a live tab's CEF view.
    ///
    /// Printing is driven from the main UI thread through `about_to_wait`; no
    /// filesystem or database work happens here. A hibernated tab has no live
    /// browser host, so the request is ignored with a warning rather than
    /// waking a background page just to print it.
    pub fn print(&self, tab_id: u64) {
        let Some(host) = self
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .and_then(|tab| tab.browser.as_ref())
            .and_then(|browser| browser.host())
        else {
            tracing::warn!("Print skipped for tab {tab_id}: no live browser host");
            return;
        };
        host.print();
    }

    /// Cancel an unresolved print panel belonging to one tab without touching
    /// that tab's option channel. A new dialog for the same browser must still
    /// be able to deliver its selections to CEF.
    fn cancel_print_dialog_for_tab(&mut self, tab_id: u64) {
        let pending = self.pending_print_dialog.take();
        match pending {
            Some(pending) if pending.tab_id == tab_id => pending.callback.cancel(),
            Some(pending) => self.pending_print_dialog = Some(pending),
            None => {}
        }
    }

    /// Drop all print state for a browser that is closing or hibernating.
    fn release_print_resources_for_tab(&mut self, tab_id: u64) {
        self.cancel_print_dialog_for_tab(tab_id);
        self.print_options_senders.remove(&tab_id);
    }

    /// Open Kasumi's native Linux print panel from a CEF `PrintHandler`.
    fn handle_print_dialog_requested(
        &mut self,
        tab_id: u64,
        has_selection: bool,
        callback: cef::PrintDialogCallback,
    ) {
        if !self.tabs.iter().any(|tab| tab.id == tab_id) {
            callback.cancel();
            return;
        }
        // Only one native print panel can own the shared overlay. Cancel any
        // earlier pending prompt so its CEF callback is never dropped.
        if let Some(previous) = self.pending_print_dialog.take() {
            previous.callback.cancel();
        }
        self.print_options.selection_only = false;
        let options = self.print_options.clone().sanitized();
        self.pending_print_dialog = Some(PendingPrintDialog {
            tab_id,
            has_selection,
            options,
            callback,
        });

        // `lpstat` is deliberately off the CEF and winit threads.
        self.print_printers.clear();
        self.print_default_printer.clear();
        let event_sender = self.event_sender.clone();
        if let Err(error) = std::thread::Builder::new()
            .name("kasumi-printers".to_string())
            .spawn(move || {
                let (printers, default_printer) = print::discover_printers();
                let _ = event_sender.send(BrowserEvent::PrintersDiscovered {
                    printers,
                    default_printer,
                });
            })
        {
            tracing::warn!("Could not query CUPS printers: {error}");
        }
    }

    /// Resolve the native print panel on the main UI thread. CEF receives a
    /// fully populated settings object and the CUPS worker receives the same
    /// plain options through the tab's one-way channel.
    fn respond_print_dialog(&mut self, tab_id: u64, accept: bool, options: PrintOptions) {
        let Some(pending) = self.pending_print_dialog.take() else {
            return;
        };
        if pending.tab_id != tab_id {
            self.pending_print_dialog = Some(pending);
            return;
        }
        if !accept {
            pending.callback.cancel();
            return;
        }

        let options = options.sanitized();
        self.print_options = options.clone();
        if let Some(sender) = self.print_options_senders.get(&tab_id) {
            let _ = sender.send(options.clone());
        }

        let Some(mut settings) = cef::print_settings_create() else {
            tracing::error!("CEF could not create print settings for tab {tab_id}");
            pending.callback.cancel();
            self.print_toasts.push_back(PrintJobToast {
                success: false,
                message: "CEF could not create print settings".to_string(),
            });
            return;
        };
        print::apply_print_settings(&mut settings, &options, pending.has_selection);
        pending.callback.cont(Some(&mut settings));
    }

    /// CEF completed the print job on the UI thread; the CUPS worker has already
    /// finished its blocking work. Continue the callback exactly once here.
    fn handle_print_job_finished(
        &mut self,
        tab_id: u64,
        success: bool,
        message: String,
        callback: cef::PrintJobCallback,
    ) {
        callback.cont();
        tracing::info!("Print job for tab {tab_id}: {message}");
        self.print_toasts
            .push_back(PrintJobToast { success, message });
    }

    /// Native toasts raised by Linux print jobs, consumed by the shell.
    pub fn consume_print_toasts(&mut self) -> Vec<(ToastKind, String, String)> {
        self.print_toasts
            .drain(..)
            .map(|toast| {
                let kind = if toast.success {
                    ToastKind::Success
                } else {
                    ToastKind::Error
                };
                let title = if toast.success {
                    "Print sent".to_string()
                } else {
                    "Print failed".to_string()
                };
                (kind, title, toast.message)
            })
            .collect()
    }

    /// Native toasts raised by portable data exports, consumed by the shell.
    pub fn consume_export_toasts(&mut self) -> Vec<(ToastKind, String, String)> {
        self.export_toasts
            .drain(..)
            .map(|toast| {
                let kind = if toast.success {
                    ToastKind::Success
                } else {
                    ToastKind::Error
                };
                let title = if toast.success {
                    "Export complete".to_string()
                } else {
                    "Export failed".to_string()
                };
                (kind, title, toast.message)
            })
            .collect()
    }

    /// Discover local browser profiles on a dedicated thread. Filesystem scans
    /// never run on the winit loop or a CEF callback thread.
    fn detect_browser_profiles(&self) {
        let sender = self.event_sender.clone();
        let spawned = std::thread::Builder::new()
            .name("browser-import-discovery".to_string())
            .spawn(move || {
                let profiles = crate::storage::import::detect_profiles();
                let _ = sender.send(BrowserEvent::BrowserProfilesDetected { profiles });
            });
        if let Err(error) = spawned {
            tracing::warn!("Could not start browser profile discovery: {error}");
        }
    }

    /// Write portable export files on a background thread. Bookmarks and the
    /// full history snapshot come from SQLite workers; winit and CEF never wait
    /// on the filesystem or a large query.
    fn export_browser_data(&self, want_bookmarks: bool, want_history: bool) {
        let sender = self.event_sender.clone();
        if !want_bookmarks && !want_history {
            let _ = sender.send(BrowserEvent::BrowserDataExported {
                files: Vec::new(),
                errors: vec!["Choose bookmarks, history, or both".to_string()],
            });
            return;
        }
        if Self::is_ephemeral_workspace(self.active_workspace_id) {
            let _ = sender.send(BrowserEvent::BrowserDataExported {
                files: Vec::new(),
                errors: vec!["Export is unavailable in a private or Banking space".to_string()],
            });
            return;
        }

        let configured = self.download_preferences.download_directory();
        let trimmed = configured.trim();
        let directory = if trimmed.is_empty() {
            default_download_directory()
        } else {
            let path = PathBuf::from(trimmed);
            if trimmed.contains('\0') || !path.is_absolute() {
                PathBuf::new()
            } else {
                path
            }
        };
        if directory.as_os_str().is_empty() || !directory.is_absolute() {
            let _ = sender.send(BrowserEvent::BrowserDataExported {
                files: Vec::new(),
                errors: vec!["No usable download directory is available for export".to_string()],
            });
            return;
        }
        let storage = self.storage.clone();
        let fallback_bookmarks = self.bookmarks.clone();
        let fallback_history = self.history.clone();
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_secs())
            .unwrap_or(0);

        let worker_sender = sender.clone();
        let spawned = std::thread::Builder::new()
            .name("browser-data-export".to_string())
            .spawn(move || {
                let mut bookmarks_data = None;
                let mut history_data = None;

                if let Some(storage) = storage {
                    if want_bookmarks {
                        let (reply_tx, reply_rx) = std::sync::mpsc::sync_channel(1);
                        storage.request_bookmarks(reply_tx);
                        bookmarks_data = Some(
                            reply_rx
                                .recv_timeout(Duration::from_secs(30))
                                .unwrap_or_else(|error| {
                                    tracing::warn!("Could not load bookmarks for export: {error}");
                                    fallback_bookmarks.clone()
                                }),
                        );
                    }
                    if want_history {
                        let (reply_tx, reply_rx) = std::sync::mpsc::sync_channel(1);
                        storage.request_all_history(reply_tx);
                        history_data = Some(
                            reply_rx
                                .recv_timeout(Duration::from_secs(30))
                                .unwrap_or_else(|error| {
                                    tracing::warn!("Could not load history for export: {error}");
                                    fallback_history.clone()
                                }),
                        );
                    }
                } else {
                    if want_bookmarks {
                        bookmarks_data = Some(fallback_bookmarks);
                    }
                    if want_history {
                        history_data = Some(fallback_history);
                    }
                }

                let result = export_data(
                    &directory,
                    stamp,
                    bookmarks_data.as_deref(),
                    history_data.as_deref(),
                );
                if !result.success() {
                    tracing::warn!("Browser data export did not write every requested file");
                }
                let files = result
                    .files
                    .iter()
                    .map(|path| path.to_string_lossy().into_owned())
                    .collect();
                let _ = worker_sender.send(BrowserEvent::BrowserDataExported {
                    files,
                    errors: result.errors,
                });
            });
        if let Err(error) = spawned {
            tracing::warn!("Could not start browser data export: {error}");
            let _ = sender.send(BrowserEvent::BrowserDataExported {
                files: Vec::new(),
                errors: vec![format!("Could not start export: {error}")],
            });
        }
    }

    /// Parse the selected profile on a background thread, then hand the parsed
    /// batch to the SQLite worker. Both CEF and winit stay responsive while a
    /// large browser profile is being read.
    fn start_browser_import(&mut self, profile: BrowserProfile, bookmarks: bool, history: bool) {
        if self
            .browser_import_cancel
            .as_ref()
            .is_some_and(|flag| !flag.load(Ordering::Relaxed))
        {
            return;
        }

        let sender = self.event_sender.clone();
        let workspace_id = self.active_workspace_id;
        let Some(storage) = self.storage.clone() else {
            let _ = sender.send(BrowserEvent::BrowserImportFinished {
                report: ImportReport {
                    errors: vec!["Browser storage is unavailable".to_string()],
                    ..ImportReport::default()
                },
            });
            return;
        };
        if Self::is_ephemeral_workspace(workspace_id) {
            let _ = sender.send(BrowserEvent::BrowserImportFinished {
                report: ImportReport {
                    errors: vec![
                        "Browser import is unavailable in a private or Banking space".to_string(),
                    ],
                    ..ImportReport::default()
                },
            });
            return;
        }
        if !bookmarks && !history {
            let _ = sender.send(BrowserEvent::BrowserImportFinished {
                report: ImportReport {
                    errors: vec!["Choose bookmarks, history, or both".to_string()],
                    ..ImportReport::default()
                },
            });
            return;
        }

        let cancel = Arc::new(AtomicBool::new(false));
        self.browser_import_cancel = Some(cancel.clone());
        let spawned = std::thread::Builder::new()
            .name("browser-import-worker".to_string())
            .spawn(move || {
                if cancel.load(Ordering::Relaxed) {
                    let _ = sender.send(BrowserEvent::BrowserImportFinished {
                        report: ImportReport::canceled(),
                    });
                    return;
                }

                let parsed = read_profile(&profile, bookmarks, history, |message| {
                    let _ = sender.send(BrowserEvent::BrowserImportProgress {
                        message: message.to_string(),
                    });
                });
                if cancel.load(Ordering::Relaxed) {
                    let _ = sender.send(BrowserEvent::BrowserImportFinished {
                        report: ImportReport::canceled(),
                    });
                    return;
                }
                let data: ImportedBrowserData = match parsed {
                    Ok(data) => data,
                    Err(error) => {
                        let _ = sender.send(BrowserEvent::BrowserImportFinished {
                            report: ImportReport {
                                errors: vec![error],
                                ..ImportReport::default()
                            },
                        });
                        return;
                    }
                };
                if data.is_empty() {
                    let _ = sender.send(BrowserEvent::BrowserImportFinished {
                        report: ImportReport {
                            errors: vec!["No importable bookmarks or history found".to_string()],
                            ..ImportReport::default()
                        },
                    });
                    return;
                }

                let (reply_tx, reply_rx) = std::sync::mpsc::sync_channel(1);
                storage.import_browser_data(
                    workspace_id,
                    data.bookmarks,
                    data.history,
                    cancel.clone(),
                    reply_tx,
                );
                let report = match reply_rx.recv_timeout(Duration::from_secs(60)) {
                    Ok(report) => report,
                    Err(error) => ImportReport {
                        errors: vec![format!("SQLite import timed out: {error}")],
                        ..ImportReport::default()
                    },
                };
                let _ = sender.send(BrowserEvent::BrowserImportFinished { report });
            });
        if let Err(error) = spawned {
            self.browser_import_cancel = None;
            tracing::warn!("Could not start browser import: {error}");
            let _ = self.event_sender.send(BrowserEvent::BrowserImportFinished {
                report: ImportReport {
                    errors: vec![format!("Could not start browser import: {error}")],
                    ..ImportReport::default()
                },
            });
        }
    }

    /// Ask the active import worker to stop before it commits any rows. Parsing
    /// and SQLite writes poll this flag; the shell stays fully responsive.
    fn cancel_browser_import(&self) {
        if self
            .browser_import_cancel
            .as_ref()
            .is_some_and(|flag| !flag.load(Ordering::Relaxed))
        {
            if let Some(flag) = &self.browser_import_cancel {
                flag.store(true, Ordering::Relaxed);
            }
            let _ = self.event_sender.send(BrowserEvent::BrowserImportProgress {
                message: "Canceling import…".to_string(),
            });
        }
    }

    /// Take the latest profile-discovery result for native chrome.
    pub fn consume_browser_profiles(&mut self) -> Option<Vec<BrowserProfile>> {
        self.browser_import_profiles.take()
    }

    /// Take the latest import stage message for native chrome.
    pub fn consume_browser_import_progress(&mut self) -> Option<String> {
        self.browser_import_progress.take()
    }

    /// Take a completed import report for native chrome.
    pub fn consume_browser_import_report(&mut self) -> Option<ImportReport> {
        self.browser_import_report.take()
    }

    /// Dispatch user actions from egui chrome or keyboard shortcuts.
    pub fn handle_ui_action(&mut self, action: UiAction) {
        match action {
            UiAction::NewTab { url } => {
                if url
                    .as_deref()
                    .is_some_and(|url| self.reject_bank_chrome_target(url))
                {
                    return;
                }
                self.create_tab(url, true);
            }
            UiAction::NewPrivateWindow => self.new_private_window(),
            UiAction::NewBankingWorkspace => self.new_banking_workspace(),
            UiAction::ReopenClosedTab => {
                self.reopen_closed_tab();
            }
            UiAction::CloseTab { tab_id } => {
                self.close_tab(tab_id);
            }
            UiAction::CloseOtherTabs { tab_id } => {
                let Some(workspace_id) = self
                    .tabs
                    .iter()
                    .find(|tab| tab.id == tab_id)
                    .map(|tab| tab.workspace_id)
                else {
                    return;
                };
                let ids: Vec<u64> = self
                    .tabs
                    .iter()
                    .rev()
                    .filter(|tab| {
                        tab.workspace_id == workspace_id && tab.id != tab_id && !tab.pinned
                    })
                    .map(|tab| tab.id)
                    .collect();
                for id in ids {
                    self.close_tab(id);
                }
            }
            UiAction::CloseTabsToRight { tab_id } => {
                let Some(index) = self.tabs.iter().position(|tab| tab.id == tab_id) else {
                    return;
                };
                let workspace_id = self.tabs[index].workspace_id;
                let ids: Vec<u64> = self.tabs[index + 1..]
                    .iter()
                    .rev()
                    .filter(|tab| tab.workspace_id == workspace_id)
                    .map(|tab| tab.id)
                    .collect();
                for id in ids {
                    self.close_tab(id);
                }
            }
            UiAction::DuplicateTab { tab_id } => {
                if let Some((index, tab)) = self
                    .tabs
                    .iter()
                    .enumerate()
                    .find(|(_, tab)| tab.id == tab_id)
                {
                    let url = tab.url.clone();
                    let title = tab.title.clone();
                    let pinned = tab.pinned;
                    let workspace_id = tab.workspace_id;
                    self.insert_tab_in_workspace(
                        Some(url),
                        Some(title),
                        Some(index + 1),
                        true,
                        pinned,
                        workspace_id,
                    );
                }
            }
            UiAction::TogglePinTab { tab_id } => {
                self.toggle_pin_tab(tab_id);
            }
            UiAction::ToggleTabAdblock { tab_id } => {
                self.toggle_tab_adblock(tab_id);
            }
            UiAction::SelectTab { tab_id } => {
                self.focus_tab(tab_id);
            }
            UiAction::Navigate { tab_id, url } => {
                if chrome_pages::is_chrome_url(&url) && self.tab_is_bank_workspace(tab_id) {
                    self.clear_pending_chrome_navigation(tab_id, false);
                    let (_, event) = banking::banking_navigation_outcome(
                        true,
                        true,
                        tab_id,
                        Some(("GET", url.as_str())),
                    );
                    if let Some(BrowserEvent::BankingConnectionBlocked {
                        url: blocked_url,
                        reason,
                        ..
                    }) = event
                    {
                        banking::log_banking_navigation_blocked(tab_id, &blocked_url, &reason);
                        self.queue_bank_toast(ToastKind::Error, "Banking", reason);
                    }
                    return;
                }
                if !chrome_pages::is_chrome_url(&url) {
                    self.clear_pending_chrome_navigation(tab_id, false);
                }
                if chrome_pages::is_unsupported_chrome_url(&url)
                    && !self.tab_is_bank_workspace(tab_id)
                {
                    if self.tabs.iter().any(|t| t.id == tab_id) {
                        let has_live_browser = self
                            .tabs
                            .iter()
                            .find(|t| t.id == tab_id)
                            .is_some_and(|tab| tab.browser.is_some());
                        if !has_live_browser {
                            self.invalidate_tab_spawn(tab_id);
                            self.tab_browser_generations.remove(&tab_id);
                        }
                        self.show_chrome_page_interstitial(
                            tab_id,
                            url,
                            InterstitialKind::UnsupportedChromePage,
                            None,
                        );
                    }
                    return;
                }
                let mut live_navigation = false;
                if let Some(tab) = self.tabs.iter().find(|t| t.id == tab_id) {
                    if chrome_urls_match(&tab.url, &url) {
                        if self
                            .pending_navigation_returns
                            .get(&tab_id)
                            .is_some_and(|previous| chrome_urls_match(&previous.url, &url))
                        {
                            self.pending_navigation_returns.remove(&tab_id);
                        }
                    } else if !is_blank_navigation_url(&tab.url) {
                        self.pending_navigation_returns.entry(tab_id).or_insert(
                            InterstitialReturnTarget {
                                url: tab.url.clone(),
                                title: tab.title.clone(),
                            },
                        );
                    }
                }
                if chrome_pages::is_supported_chrome_url(&url)
                    && !self.tab_is_bank_workspace(tab_id)
                {
                    self.record_pending_chrome_navigation(tab_id, &url, None);
                }
                if self.tabs.iter().any(|t| t.id == tab_id) {
                    self.set_top_frame_url(tab_id, &url);
                }
                if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
                    tab.url = url.clone();
                    if let Some(ref browser) = tab.browser {
                        if let Some(frame) = browser.main_frame() {
                            let cef_url = cef::CefString::from(url.as_str());
                            frame.load_url(Some(&cef_url));
                            live_navigation = true;
                        }
                    }
                }
                if !live_navigation && self.tabs.iter().any(|t| t.id == tab_id) {
                    let is_active = self.active_tab_id == Some(tab_id);
                    if is_active {
                        if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
                            tab.state = TabState::Active;
                        }
                        self.invalidate_tab_spawn(tab_id);
                        self.queue_browser_spawn(tab_id, url, BrowserSpawnMode::ActiveOnly);
                    } else {
                        self.focus_tab(tab_id);
                    }
                }
            }
            UiAction::GoBack { tab_id } => {
                self.clear_pending_chrome_navigation(tab_id, true);
                if let Some(tab) = self.tabs.iter().find(|t| t.id == tab_id) {
                    if let Some(ref browser) = tab.browser {
                        browser.go_back();
                    }
                }
            }
            UiAction::GoForward { tab_id } => {
                self.clear_pending_chrome_navigation(tab_id, true);
                if let Some(tab) = self.tabs.iter().find(|t| t.id == tab_id) {
                    if let Some(ref browser) = tab.browser {
                        browser.go_forward();
                    }
                }
            }
            UiAction::Reload {
                tab_id,
                ignore_cache,
            } => {
                self.clear_pending_chrome_navigation(tab_id, true);
                if let Some(tab) = self.tabs.iter().find(|t| t.id == tab_id) {
                    if let Some(ref browser) = tab.browser {
                        if ignore_cache {
                            browser.reload_ignore_cache();
                        } else {
                            browser.reload();
                        }
                    }
                }
            }
            UiAction::Stop { tab_id } => {
                self.clear_pending_chrome_navigation(tab_id, true);
                self.cancel_pending_reputation_for_tab(tab_id);
                self.pending_navigation_checks.remove(&tab_id);
                if let Some(tab) = self.tabs.iter().find(|t| t.id == tab_id) {
                    if let Some(ref browser) = tab.browser {
                        browser.stop_load();
                    }
                }
            }
            UiAction::HibernateAllBackground => {
                self.hibernate_all_background();
            }
            UiAction::OpenDevTools { tab_id } => {
                self.show_dev_tools(tab_id);
            }
            UiAction::CloseDevTools { tab_id } => {
                self.close_dev_tools(tab_id);
            }
            UiAction::DetachDevTools { tab_id } => {
                self.detach_dev_tools(tab_id);
            }
            UiAction::OpenDownloads => {
                // The shell opens the native downloads bubble; TabManager only
                // owns the download runtime state.
            }
            UiAction::OpenHistory => {
                // The shell opens the native history manager; refreshing here
                // keeps its snapshot current for every shortcut source.
                self.request_history_refresh();
            }
            UiAction::OpenHistoryUrl { url } => {
                if self.reject_bank_chrome_target(&url) {
                    return;
                }
                self.create_tab(Some(url), true);
            }
            UiAction::DeleteHistory { url } => {
                if let Some(storage) = &self.storage {
                    storage.delete_history(url);
                }
                self.request_history_refresh();
            }
            UiAction::ClearHistory => {
                if let Some(storage) = &self.storage {
                    storage.clear_history();
                }
                self.request_history_refresh();
            }
            UiAction::PauseDownload { download_id } => {
                if self.finalizing_downloads.contains(&download_id)
                    || self.pending_download_scans.contains_key(&download_id)
                {
                    return;
                }
                if self.parallel_downloads.contains_key(&download_id) {
                    self.pause_native_download(download_id);
                } else {
                    if let Some(callback) = self.download_callbacks.get(&download_id) {
                        callback.pause();
                    }
                    self.set_download_state(download_id, DownloadState::Paused);
                }
            }
            UiAction::ResumeDownload { download_id } => {
                if self.finalizing_downloads.contains(&download_id)
                    || self.pending_download_scans.contains_key(&download_id)
                {
                    return;
                }
                if self.parallel_downloads.contains_key(&download_id) {
                    self.resume_native_download(download_id);
                } else {
                    if let Some(callback) = self.download_callbacks.get(&download_id) {
                        callback.resume();
                    }
                    self.set_download_state(download_id, DownloadState::InProgress);
                }
            }
            UiAction::CancelDownload { download_id } => {
                if self.finalizing_downloads.contains(&download_id)
                    || self.pending_download_scans.contains_key(&download_id)
                {
                    return;
                }
                if self.parallel_downloads.contains_key(&download_id) {
                    self.cancel_native_download(download_id);
                } else {
                    if let Some(callback) = self.download_callbacks.get(&download_id) {
                        callback.cancel();
                    }
                    self.download_callbacks.remove(&download_id);
                    self.set_download_state(download_id, DownloadState::Canceled);
                }
            }
            UiAction::RemoveDownload { download_id } => {
                if self.finalizing_downloads.contains(&download_id) {
                    return;
                }
                self.cancel_native_requests(download_id);
                self.download_writer.cancel(download_id);
                self.parallel_downloads.remove(&download_id);
                self.finalizing_downloads.remove(&download_id);
                self.finalizing_paths.remove(&download_id);
                self.pending_download_scans.remove(&download_id);
                self.download_targets.remove(&download_id);
                self.download_save_as.remove(&download_id);
                self.blocked_cef_download_paths.remove(&download_id);
                self.forget_download_context(download_id);
                let private = self.is_private_download_id(download_id);
                let bank = self.is_bank_download_id(download_id);
                if private {
                    self.private_download_ids.insert(download_id);
                }
                if bank {
                    self.bank_download_ids.insert(download_id);
                }
                if let Some(callback) = self.download_callbacks.remove(&download_id) {
                    callback.cancel();
                }
                // Keep the tombstone for the whole session so a late CEF
                // update cannot resurrect a removed download.
                self.superseded_cef_downloads.insert(download_id);
                self.downloads.retain(|download| download.id != download_id);
                if !private && !bank {
                    if let Some(ref storage) = self.storage {
                        storage.remove_download(download_id);
                    }
                }
            }
            UiAction::ClearCompletedDownloads => {
                // Clearing downloads from an ephemeral workspace must never
                // delete persistent normal-space rows or another ephemeral
                // scope's rows. In a normal workspace, finished Private/Banking
                // rows are memory-only session history and must be preserved
                // too.
                let active_private = Self::is_private_workspace(self.active_workspace_id);
                let active_bank = Self::is_bank_workspace(self.active_workspace_id);
                let restricted = active_private || active_bank;
                let finished: Vec<u32> = self
                    .downloads
                    .iter()
                    .filter(|download| {
                        if !download.is_finished() {
                            return false;
                        }
                        if active_private {
                            self.is_private_download_id(download.id)
                        } else if active_bank {
                            self.is_bank_download_id(download.id)
                        } else {
                            !self.is_ephemeral_download(download)
                        }
                    })
                    .map(|download| download.id)
                    .collect();
                for id in &finished {
                    self.cancel_native_requests(*id);
                    self.download_writer.cancel(*id);
                    self.parallel_downloads.remove(id);
                    self.finalizing_downloads.remove(id);
                    self.finalizing_paths.remove(id);
                    self.pending_download_scans.remove(id);
                    self.download_targets.remove(id);
                    self.download_save_as.remove(id);
                    self.blocked_cef_download_paths.remove(id);
                    self.forget_download_context(*id);
                    if let Some(callback) = self.download_callbacks.remove(id) {
                        callback.cancel();
                    }
                    self.superseded_cef_downloads.insert(*id);
                    self.downloads.retain(|download| download.id != *id);
                }
                if !restricted && !finished.is_empty() {
                    if let Some(ref storage) = self.storage {
                        storage.clear_completed_downloads();
                    }
                }
            }
            UiAction::RetryDownload { download_id } => {
                if self.finalizing_downloads.contains(&download_id)
                    || self.pending_download_scans.contains_key(&download_id)
                {
                    return;
                }
                self.pending_download_scans.remove(&download_id);
                self.finalizing_paths.remove(&download_id);
                self.download_targets.remove(&download_id);
                self.finalizing_downloads.remove(&download_id);
                let private = self.is_private_download_id(download_id);
                let bank = self.is_bank_download_id(download_id);
                if private {
                    self.private_download_ids.insert(download_id);
                }
                if bank {
                    self.bank_download_ids.insert(download_id);
                }
                if let Some(info) = self.download_snapshot(download_id) {
                    if info.engine == DownloadEngine::Parallel {
                        if private {
                            // Lazily recreate the ephemeral context so retry
                            // never falls back to the global profile context.
                            let _ = self.private_context();
                            self.start_native_download(info);
                        } else if bank {
                            if self.bank_cleanup.is_some() || self.bank_startup_failure.is_some() {
                                tracing::warn!(
                                    "Refusing to retry Banking download {download_id}: Banking is unavailable"
                                );
                                return;
                            }
                            if !self.bank_has_active_session() {
                                tracing::warn!(
                                    "Refusing to retry Banking download {download_id}: no active Banking session"
                                );
                                self.discard_orphaned_bank_context();
                                return;
                            }
                            match self.acquire_bank_context(Instant::now()) {
                                Ok(Some(_)) => self.start_native_download(info),
                                Ok(None) => {
                                    tracing::warn!(
                                        "Refusing to retry Banking download {download_id}: Banking request context is not ready"
                                    );
                                    self.discard_orphaned_bank_context();
                                    return;
                                }
                                Err(error) => {
                                    tracing::error!(
                                        "Refusing to retry Banking download {download_id}: {error}"
                                    );
                                    return;
                                }
                            }
                        } else {
                            self.start_native_download(info);
                        }
                    } else if private {
                        // Never replay an incognito URL into the persisted space:
                        // recreate the ephemeral workspace if it was closed.
                        self.ensure_private_workspace();
                        self.insert_tab_in_workspace(
                            Some(info.url),
                            None,
                            None,
                            true,
                            false,
                            Workspace::PRIVATE_ID,
                        );
                    } else if bank {
                        // Never replay a Banking URL into the persisted space.
                        if self.bank_cleanup.is_none() && self.bank_startup_failure.is_none() {
                            self.ensure_bank_workspace();
                            self.insert_tab_in_workspace(
                                Some(info.url),
                                None,
                                None,
                                true,
                                false,
                                Workspace::BANK_ID,
                            );
                        }
                    } else {
                        self.create_tab(Some(info.url), true);
                    }
                }
            }
            UiAction::OpenDownloadFile { .. } | UiAction::RevealDownload { .. } => {
                // Handled by the shell, which can launch the OS file manager
                // without blocking CEF callback threads.
            }
            UiAction::SwitchWorkspace { workspace_id } => {
                self.switch_workspace(workspace_id);
            }
            UiAction::MoveTabToWorkspace {
                tab_id,
                workspace_id,
            } => {
                self.move_tab_to_workspace(tab_id, workspace_id);
            }
            UiAction::CreateWorkspace { name, icon, color } => {
                self.create_workspace(name, icon, color);
            }
            UiAction::UpdateWorkspace {
                workspace_id,
                name,
                icon,
                color,
            } => {
                self.update_workspace(workspace_id, name, icon, color);
            }
            UiAction::DeleteWorkspace { workspace_id } => {
                self.delete_workspace(workspace_id);
            }
            UiAction::SetDefaultWorkspace { workspace_id } => {
                self.set_default_workspace(workspace_id);
            }
            UiAction::AddBookmark { tab_id } => {
                self.add_bookmark(tab_id);
            }
            UiAction::OpenBookmark { url } => {
                self.open_bookmark(url);
            }
            UiAction::SaveBookmark {
                original_workspace_id,
                original_url,
                workspace_id,
                url,
                title,
                folder,
            } => {
                self.save_bookmark(
                    original_workspace_id,
                    original_url,
                    workspace_id,
                    url,
                    title,
                    folder,
                );
            }
            UiAction::DeleteBookmark { workspace_id, url } => {
                self.delete_bookmark(workspace_id, url);
            }
            UiAction::ApplyPreferences(preferences) => {
                self.apply_preferences(&preferences);
            }
            UiAction::DetectBrowserProfiles => self.detect_browser_profiles(),
            UiAction::StartBrowserImport {
                profile,
                bookmarks,
                history,
            } => self.start_browser_import(profile, bookmarks, history),
            UiAction::CancelBrowserImport => self.cancel_browser_import(),
            UiAction::ExportBrowserData { bookmarks, history } => {
                self.export_browser_data(bookmarks, history);
            }
            UiAction::ResolveMediaAccessPermission {
                request_id,
                granted,
                persist,
            } => self.resolve_media_permission(request_id, granted, persist),
            UiAction::ResolveDisplayMediaPicker { token, device_id } => {
                self.resolve_display_media_picker(token, device_id);
            }
            UiAction::ResolveNotificationPermission {
                request_id,
                granted,
                persist,
            } => self.resolve_notification_permission(request_id, granted, persist),
            UiAction::ActivateWebNotification {
                tab_id,
                notification_id,
            } => {
                self.focus_tab(tab_id);
                self.dispatch_web_notification_event(tab_id, &notification_id, "click");
            }
            UiAction::DismissWebNotification {
                tab_id,
                notification_id,
            } => {
                self.dispatch_web_notification_event(tab_id, &notification_id, "close");
            }
            UiAction::FindInPage {
                tab_id,
                query,
                forward,
                match_case,
                find_next,
                options,
            } => self.find_in_page(tab_id, &query, forward, match_case, find_next, options),
            UiAction::JumpToFindMatch { tab_id, ordinal } => {
                self.jump_to_find_match(tab_id, ordinal);
            }
            UiAction::StopFinding {
                tab_id,
                clear_selection,
            } => self.stop_finding(tab_id, clear_selection),
            UiAction::StopFindingAll { clear_selection } => {
                self.stop_finding_all(clear_selection);
            }
            UiAction::Print { tab_id } => self.print(tab_id),
            UiAction::RespondPrintDialog {
                tab_id,
                accept,
                options,
            } => self.respond_print_dialog(tab_id, accept, options),
            UiAction::ReloadThreatFeeds => {
                if let Err(error) = self.reputation_worker.reload_local_feeds() {
                    self.queue_reputation_toast(
                        ToastKind::Error,
                        format!("Threat feeds unavailable: {error}"),
                    );
                }
            }
            UiAction::DismissInterstitial { tab_id } => self.dismiss_interstitial(tab_id),
            // The winit handler persists the live rail toggle; tab state needs
            // no change for a chrome width update.
            UiAction::SetRailExpanded(_) => {}
        }
    }

    /// Watchdog tick: checks RAM pressure and tab idle durations. Returns
    /// `true` only when visible chrome state (RAM readout, downloads, tab
    /// hibernation, or a spawned browser) actually changed.
    /// Re-read the active tab's visible CEF SSL status once per watchdog tick
    /// so late-reported mixed-content state refreshes the tooltip without
    /// requiring another navigation or address change.
    fn refresh_active_connection_security(&mut self) -> bool {
        let Some(active_id) = self.active_tab_id else {
            return false;
        };
        let Some(tab) = self.tabs.iter_mut().find(|tab| tab.id == active_id) else {
            return false;
        };
        if tab.state == TabState::Hibernated {
            return false;
        }
        let Some(browser) = tab.browser.as_mut() else {
            return false;
        };
        let observed = client::connection_security_from_browser(Some(browser));
        let Some(refreshed) = refreshed_connection_security(tab.connection_security, observed)
        else {
            return false;
        };
        tab.connection_security = refreshed;
        true
    }

    pub fn tick(&mut self) -> bool {
        let now = Instant::now();
        let mut changed = false;

        self.expire_orphaned_bank_tracking(now);
        self.advance_bank_context(now);
        if self.advance_bank_cleanup(now) {
            changed = true;
        }

        // Expire DevTools requests that never produced a CEF browser so the
        // bottom HUD never stays stuck and the page keeps its full height.
        const DEVTOOLS_CREATE_TIMEOUT: Duration = Duration::from_secs(5);
        for tab in &mut self.tabs {
            let expired = tab.devtools.pending_create.is_some_and(|(_, since)| {
                now.saturating_duration_since(since) >= DEVTOOLS_CREATE_TIMEOUT
            });
            if expired {
                let mode = tab.devtools.pending_create.take().map(|(mode, _)| mode);
                tab.devtools.docked = false;
                tab.devtools.windowed = false;
                tab.devtools.detach_after_close = false;
                tracing::error!(
                    "Timed out waiting for CEF DevTools ({mode:?}) for tab {}; restoring page layout",
                    tab.id
                );
            }
        }

        // Create browsers only from `about_to_wait`, never from a window event.
        if self.drain_browser_spawns() {
            changed = true;
        }
        self.retry_blank_initial_navigations(now);
        if self.expire_pending_reputation_checks(now) {
            changed = true;
        }

        // Writer finalization is asynchronous. A successful quarantine
        // finalize enters Scanning and queues the scan worker; a failed writer
        // finalize becomes Interrupted + Failed as before.
        for (download_id, ok) in self.download_writer.take_finalized() {
            if self.complete_writer_finalize(download_id, ok) {
                changed = true;
            }
        }

        // 1. Refresh RAM every RAM_CHECK_INTERVAL (5s)
        if now.duration_since(self.last_ram_check) >= RAM_CHECK_INTERVAL {
            self.last_ram_check = now;
            if let Some(system) = self.sys.as_mut() {
                let before_process_mb = self.ram_process_mb;
                system.refresh_memory();
                self.ram_used_bytes = system.used_memory();
                self.ram_total_bytes = system.total_memory();

                // Refresh current process RAM
                if let Ok(pid) = sysinfo::get_current_pid() {
                    system.refresh_processes(ProcessesToUpdate::Some(&[pid]), true);
                    if let Some(proc) = system.process(pid) {
                        self.ram_process_mb = proc.memory() / (1024 * 1024);
                    }
                }
                // Only the process RAM readout is visible in chrome; system
                // pressure changes that do not trigger hibernation stay idle.
                if self.ram_process_mb != before_process_mb {
                    changed = true;
                }
            }
        }

        // 2. Check tab timeouts every TAB_WATCHDOG_TICK_INTERVAL (1s)
        if now.duration_since(self.last_tick) < TAB_WATCHDOG_TICK_INTERVAL {
            return changed;
        }
        self.last_tick = now;

        if self.refresh_active_connection_security() {
            changed = true;
        }

        // Persist coalesced title/address work at most once per watchdog tick.
        if self.flush_pending_history_titles() {
            self.session_sync_pending = true;
            changed = true;
        }
        if self.session_sync_pending {
            self.session_sync_pending = false;
            self.sync_session();
        }

        // Native transfer speeds are sampled once per watchdog tick and then
        // mirrored into the downloads bubble by `update_chrome_state`.
        if self.tick_native_downloads(now) {
            changed = true;
        }

        let ram_ratio = ram_pressure(self.ram_used_bytes, self.ram_total_bytes);

        self.cleanup_private_context_if_idle();
        self.cleanup_pending_workspace_contexts();
        // Critical memory pressure: hibernate ALL background tabs immediately
        if is_critical_pressure(ram_ratio) {
            tracing::warn!(
                "Critical RAM pressure ({:.1}%). Hibernating all background tabs.",
                ram_ratio * 100.0
            );
            if self.hibernate_all_background() {
                changed = true;
            }
            return changed;
        }

        // High memory pressure: shrink timeout to 30s
        let idle_timeout = idle_timeout_for_pressure(ram_ratio, self.idle_timeout);

        let active = self.active_tab_id;
        let expired_ids: Vec<u64> = self
            .tabs
            .iter()
            .filter_map(|t| {
                if should_hibernate_tab(&t.state, Some(t.id) == active, now, idle_timeout) {
                    Some(t.id)
                } else {
                    None
                }
            })
            .collect();

        for id in expired_ids {
            tracing::info!(
                "Tab {} idle timeout reached ({:?}); hibernating.",
                id,
                idle_timeout
            );
            if self.hibernate_tab(id) {
                changed = true;
            }
        }
        changed
    }

    /// Earliest deadline at which the watchdog or a deferred UI task needs to
    /// run again. Used by the Windows event-driven wait loop.
    pub fn next_watchdog_deadline(&self) -> Instant {
        let mut deadline = (self.last_tick + TAB_WATCHDOG_TICK_INTERVAL)
            .min(self.last_ram_check + RAM_CHECK_INTERVAL);
        for check in self.pending_navigation_checks.values() {
            deadline = deadline.min(check.deadline);
        }
        for pending in self.pending_media_permissions.values() {
            if let Some((resolve_at, _)) = pending.auto_resolve {
                deadline = deadline.min(resolve_at);
            }
        }
        for pending in self.pending_reputation_checks.values() {
            deadline = deadline.min(pending.created_at + REPUTATION_CHECK_TIMEOUT);
        }
        deadline
    }

    /// Sync internal tab metadata into egui ChromeState for rendering.
    pub fn update_chrome_state(&self, state: &mut ChromeState) {
        state.tabs = self
            .tabs
            .iter()
            .map(|t| TabInfo {
                id: t.id,
                workspace_id: t.workspace_id,
                workspace_name: sanitize_chrome_text(&self.workspace_name(t.workspace_id)),
                url: t.url.clone(),
                title: sanitize_chrome_text(&t.title),
                is_loading: t.is_loading,
                display_state: match t.state {
                    TabState::Active => TabDisplayState::Active,
                    TabState::Background { .. } => TabDisplayState::Background,
                    TabState::Hibernated => TabDisplayState::Hibernated,
                },
                blocked_requests: t.blocked_requests,
                adblock_enabled: t.adblock_enabled.load(Ordering::Acquire),
                connection_security: t.connection_security,
                can_go_back: t.can_go_back,
                can_go_forward: t.can_go_forward,
                is_pinned: t.pinned,
                favicon: t.favicon.clone(),
                find_count: self
                    .find_results
                    .get(&t.id)
                    .map(|result| result.count)
                    .unwrap_or(-1),
                find_active_ordinal: self
                    .find_results
                    .get(&t.id)
                    .map(|result| result.active_ordinal)
                    .unwrap_or(-1),
                find_pending: self
                    .find_results
                    .get(&t.id)
                    .is_some_and(|result| result.pending),
                find_snippets: self.find_snippets.get(&t.id).cloned().unwrap_or_default(),
                find_error: self.find_errors.get(&t.id).cloned().unwrap_or_default(),
            })
            .collect();

        state.active_tab_id = self.active_tab_id;
        state.interstitial = self
            .active_tab_id
            .and_then(|tab_id| self.interstitial_by_tab.get(&tab_id))
            .cloned();
        state.workspaces = self
            .workspaces
            .iter()
            .map(|workspace| WorkspaceInfo {
                id: workspace.id,
                name: sanitize_chrome_text(&workspace.name),
                icon: workspace.icon,
                color: workspace.color,
                storage_mode: workspace.storage_mode,
                is_default: workspace.is_default,
                is_active: workspace.id == self.active_workspace_id,
            })
            .collect();
        state.active_workspace_id = self.active_workspace_id;
        state.downloads = self.downloads.clone();
        state.history = self
            .history
            .iter()
            .map(|item| HistoryItem {
                url: item.url.clone(),
                title: sanitize_chrome_text(&item.title),
                visit_count: item.visit_count,
                last_visited: item.last_visited,
            })
            .collect();
        state.bookmarks = self
            .bookmarks
            .iter()
            .map(|bookmark| BookmarkInfo {
                id: bookmark.id,
                workspace_id: bookmark.workspace_id,
                url: bookmark.url.clone(),
                title: sanitize_chrome_text(&bookmark.title),
                folder: sanitize_chrome_text(&bookmark.folder),
            })
            .collect();
        state.sync_workspace_draft();
        state.devtools_open = self.active_devtools_docked();
        state.ram_mb = self.ram_process_mb;
        state.can_reopen_tab = self.can_reopen_closed_tab();

        if let Some(id) = self.active_tab_id {
            if let Some(tab) = self.tabs.iter().find(|t| t.id == id) {
                state.is_loading = tab.is_loading;
                // Never clobber text while the user is editing. As soon as the
                // omnibox loses focus, settle back to the active tab's real URL.
                if should_sync_omnibox(
                    state.omnibox_focused,
                    state.last_synced_tab_id,
                    &state.last_synced_url,
                    Some(id),
                    &tab.url,
                    &state.omnibox_text,
                ) {
                    state.omnibox_text = tab.url.clone();
                }
                state.last_synced_tab_id = Some(id);
                state.last_synced_url = tab.url.clone();
            }
        } else {
            state.is_loading = false;
            state.omnibox_text.clear();
            state.last_synced_tab_id = None;
            state.last_synced_url.clear();
        }

        // A live media prompt always wins; notification prompts queue behind it
        // so two modal requests can never fight over the shared overlay.
        state.permission_prompt = if let Some((request_id, pending)) = self
            .active_media_permission_request_id()
            .and_then(|id| self.pending_media_permissions.get(&id).map(|p| (id, p)))
        {
            Some(PermissionPrompt {
                kind: PermissionPromptKind::Media,
                request_id,
                tab_id: pending.tab_id,
                origin: pending.origin.clone(),
                permissions: pending.permissions,
                label: MediaAccessPermissions::from_bits(pending.permissions).label(),
                private: pending.private,
                bank: pending.bank,
            })
        } else if let Some((request_id, pending)) = self
            .active_notification_permission_request_id()
            .and_then(|id| {
                self.pending_notification_permissions
                    .get(&id)
                    .map(|p| (id, p))
            })
        {
            Some(PermissionPrompt {
                kind: PermissionPromptKind::Notifications,
                request_id,
                tab_id: pending.tab_id,
                origin: pending.origin.clone(),
                permissions: 0,
                label: "notifications".to_string(),
                private: pending.private,
                bank: pending.bank,
            })
        } else {
            None
        };
        state.print_dialog = self
            .pending_print_dialog
            .as_ref()
            .map(|pending| PrintDialogState {
                tab_id: pending.tab_id,
                has_selection: pending.has_selection,
                options: pending.options.clone(),
                printers: self.print_printers.clone(),
                default_printer: self.print_default_printer.clone(),
            });
        state.display_media_picker = self
            .active_display_media_token()
            .and_then(|token| self.pending_display_media_pickers.get(&token))
            .map(|pending| pending.picker.clone());
    }
}

#[cfg(test)]
#[path = "hibernation/tests.rs"]
mod tests;
