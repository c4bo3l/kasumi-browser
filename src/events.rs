#![allow(dead_code)]

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::browser::download_scan::DownloadScanOutcome;
use crate::config::{BrowserPreferences, WorkspaceColor, WorkspaceIcon};
use crate::storage::import::{BrowserProfile, ImportReport};
use crate::workspace::{BankClearStep, ContextBucket};
use cef::{ImplCallback, ImplMediaAccessCallback, ImplPermissionPromptCallback};
use crossbeam_channel::{SendError, Sender};

/// CEF media-access bit values (`cef_media_access_permission_types_t`).
///
/// Keeping them here lets the UI and persistence layer describe a WebRTC
/// request without depending on CEF's generated enum in every module.
pub const MEDIA_PERMISSION_AUDIO: u32 = 1;
pub const MEDIA_PERMISSION_VIDEO: u32 = 2;
pub const MEDIA_PERMISSION_DESKTOP_AUDIO: u32 = 4;
pub const MEDIA_PERMISSION_DESKTOP_VIDEO: u32 = 8;

/// TLS protocol version reported by CEF for the active page connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TlsVersion {
    #[default]
    Unknown,
    Tls13,
    Tls12,
    Other,
}

/// Insecure mixed content reported by CEF for an HTTPS page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MixedContent {
    #[default]
    None,
    Displayed,
    Ran,
}

/// Connection security snapshot shown by native chrome for the active page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ConnectionSecurity {
    #[default]
    Unknown,
    Http,
    Https {
        tls_version: TlsVersion,
        certificate_valid: bool,
        mixed_content: MixedContent,
    },
}

/// Console marker used by the renderer shim to request Kasumi's native
/// screen/window picker before CEF builds a `getDisplayMedia` stream.
pub const DISPLAY_MEDIA_CONSOLE_PREFIX: &str = "__KASUMI_DISPLAY_MEDIA_REQUEST__:";
/// Renderer acknowledgement that the shim consumed a picker token and started
/// the selected desktop-capture request. Authorization is minted only on this
/// acknowledgement, so a page cannot mint one by spoofing a picker token alone.
pub const DISPLAY_MEDIA_ACK_CONSOLE_PREFIX: &str = "__KASUMI_DISPLAY_MEDIA_ACK__:";

/// A CEF media permission bitmask with small helpers shared by the permission
/// handler, the native prompt, and SQLite persistence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MediaAccessPermissions(pub u32);

impl MediaAccessPermissions {
    pub const AUDIO: u32 = MEDIA_PERMISSION_AUDIO;
    pub const VIDEO: u32 = MEDIA_PERMISSION_VIDEO;
    pub const DESKTOP_AUDIO: u32 = MEDIA_PERMISSION_DESKTOP_AUDIO;
    pub const DESKTOP_VIDEO: u32 = MEDIA_PERMISSION_DESKTOP_VIDEO;
    const KNOWN_BITS: u32 = Self::AUDIO | Self::VIDEO | Self::DESKTOP_AUDIO | Self::DESKTOP_VIDEO;

    pub fn from_bits(bits: u32) -> Self {
        Self(bits)
    }

    pub fn bits(self) -> u32 {
        self.0
    }

    pub fn contains(self, bit: u32) -> bool {
        self.0 & bit != 0
    }

    /// Remove CEF bits this browser does not know how to describe or persist.
    /// Unknown bits are never granted from a saved decision.
    pub fn recognized_bits(self) -> u32 {
        self.0 & Self::KNOWN_BITS
    }

    /// True when a newer CEF milestone requested a bit Kasumi cannot describe.
    /// Such a request is always shown to the user instead of auto-resolving.
    pub fn has_unrecognized_bits(self) -> bool {
        self.0 & !Self::KNOWN_BITS != 0
    }

    /// Storage keys for every recognized requested permission, in a stable
    /// order. Unknown bits are deliberately ignored: they cannot be described
    /// in the prompt and therefore must not be auto-granted from SQLite.
    pub fn kinds(self) -> Vec<&'static str> {
        let mut kinds = Vec::new();
        for (bit, kind) in [
            (Self::AUDIO, "microphone"),
            (Self::VIDEO, "camera"),
            (Self::DESKTOP_AUDIO, "desktop-audio"),
            (Self::DESKTOP_VIDEO, "desktop-video"),
        ] {
            if self.contains(bit) {
                kinds.push(kind);
            }
        }
        kinds
    }

    /// Bit value belonging to a persisted permission key.
    pub fn bits_for_kind(kind: &str) -> u32 {
        match kind {
            "microphone" => Self::AUDIO,
            "camera" => Self::VIDEO,
            "desktop-audio" => Self::DESKTOP_AUDIO,
            "desktop-video" => Self::DESKTOP_VIDEO,
            _ => 0,
        }
    }

    /// Human-readable prompt text, for example "microphone and camera".
    pub fn label(self) -> String {
        let mut parts = Vec::new();
        if self.contains(Self::AUDIO) {
            parts.push("microphone");
        }
        if self.contains(Self::VIDEO) {
            parts.push("camera");
        }
        if self.contains(Self::DESKTOP_AUDIO) {
            parts.push("system audio");
        }
        if self.contains(Self::DESKTOP_VIDEO) {
            parts.push("screen recording");
        }
        match parts.len() {
            0 => "media access".to_string(),
            1 => parts[0].to_string(),
            _ => {
                let last = parts.pop().unwrap_or("");
                format!("{} and {last}", parts.join(", "))
            }
        }
    }
}

/// One-shot CEF callback owned by the UI thread until a native prompt resolves.
///
/// Chrome-style CEF windows deliver camera/microphone requests through
/// `on_show_permission_prompt`; Kasumi's Alloy-style embedded tabs use
/// `on_request_media_access_permission` for all media bits. Both paths feed the
/// same Kasumi prompt, so the callback variant is kept next to the event.
#[derive(Clone)]
pub enum MediaPermissionCallback {
    MediaAccess(cef::MediaAccessCallback),
    PermissionPrompt(cef::PermissionPromptCallback),
    #[cfg(test)]
    Test(TestPermissionCallback),
}

/// Test-only callback whose invocations can be counted without loading CEF.
#[cfg(test)]
#[derive(Clone, Default)]
pub struct TestPermissionCallback {
    pub granted: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    pub denied: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

#[cfg(test)]
impl TestPermissionCallback {
    pub fn calls(&self) -> usize {
        use std::sync::atomic::Ordering;
        self.granted.load(Ordering::SeqCst) + self.denied.load(Ordering::SeqCst)
    }
}

/// Result used for Chrome-runtime permission prompts.
///
/// CEF's `PermissionPromptCallback` routes ACCEPT/DENY through
/// `PermissionRequestManager::Accept/Deny`, which unconditionally moves every
/// request's one-shot callback and traps when a prompt has already been
/// decided (navigation, preemption, duplicate request, or a content-setting
/// grant). `DISMISS` uses the guarded cancellation path instead. Kasumi grants
/// the actual camera/microphone access through `MediaAccessCallback` and keeps
/// Chromium's content settings in sync separately, so dismissing this prompt
/// cannot leave WebRTC blocked.
fn permission_prompt_result_for_decision(_granted: bool) -> cef::PermissionRequestResult {
    cef::PermissionRequestResult::DISMISS
}

impl MediaPermissionCallback {
    /// Resolve a one-shot callback. Callers must remove it from pending state
    /// before invoking this so CEF never sees the same callback twice.
    pub fn resolve(self, granted: bool, permissions: u32) {
        match self {
            Self::MediaAccess(callback) => {
                if granted {
                    callback.cont(permissions);
                } else {
                    callback.cancel();
                }
            }
            // Dismiss the prompt wrapper instead of accepting/denying it.
            // The real WebRTC grant comes from `MediaAccessCallback`, and
            // `TabManager` updates the request context's content settings so
            // future requests are auto-approved by Chromium itself.
            Self::PermissionPrompt(callback) => {
                callback.cont(permission_prompt_result_for_decision(granted))
            }
            #[cfg(test)]
            Self::Test(callback) => {
                use std::sync::atomic::{AtomicUsize, Ordering};
                let counter: &AtomicUsize = if granted {
                    &callback.granted
                } else {
                    &callback.denied
                };
                counter.fetch_add(1, Ordering::SeqCst);
            }
        }
    }
}

impl std::fmt::Debug for MediaPermissionCallback {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MediaAccess(_) => f.write_str("MediaAccessCallback"),
            Self::PermissionPrompt(_) => f.write_str("PermissionPromptCallback"),
            #[cfg(test)]
            Self::Test(_) => f.write_str("TestPermissionCallback"),
        }
    }
}

/// Owned reputation verdict returned by the dedicated `kasumi-reputation`
/// worker for one main-frame navigation. Only plain data crosses threads; the
/// CEF callback stays on the UI thread in `pending_reputation_checks`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ReputationVerdict {
    pub blocked: bool,
    /// Human-readable label for the verdict source shown by the interstitial,
    /// for example `Cached threat feed (local.txt)` or `Web Risk hash-prefix lookup`.
    pub source: String,
    /// Human-readable reason naming the blocked target or remote match.
    pub reason: String,
}

/// One-shot CEF `on_before_resource_load` callback for a main-frame navigation
/// deferred to the reputation worker. Kept on the UI thread until the verdict
/// arrives or the tab lifecycle cancels it.
#[derive(Clone)]
pub enum ReputationCheckCallback {
    Cef(cef::Callback),
    #[cfg(test)]
    Test(TestReputationCheckCallback),
}

/// Test-only callback whose allow/block decisions can be counted without
/// constructing a live CEF callback.
#[cfg(test)]
#[derive(Clone, Default)]
pub struct TestReputationCheckCallback {
    pub allowed: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    pub blocked: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

#[cfg(test)]
impl TestReputationCheckCallback {
    pub fn calls(&self) -> usize {
        use std::sync::atomic::Ordering;
        self.allowed.load(Ordering::SeqCst) + self.blocked.load(Ordering::SeqCst)
    }

    pub fn allowed_calls(&self) -> usize {
        use std::sync::atomic::Ordering;
        self.allowed.load(Ordering::SeqCst)
    }

    pub fn blocked_calls(&self) -> usize {
        use std::sync::atomic::Ordering;
        self.blocked.load(Ordering::SeqCst)
    }
}

impl ReputationCheckCallback {
    /// Resolve a one-shot callback by continuing the deferred load. Callers
    /// must remove it from pending state before invoking this so CEF never sees
    /// the same callback twice.
    pub fn allow(self) {
        match self {
            Self::Cef(callback) => callback.cont(),
            #[cfg(test)]
            Self::Test(callback) => {
                use std::sync::atomic::Ordering;
                callback.allowed.fetch_add(1, Ordering::SeqCst);
            }
        }
    }

    /// Resolve a one-shot callback by cancelling the deferred load. Tab
    /// lifecycle cancellation uses the same cancel path so a closed/hibernated
    /// tab never leaves CEF waiting on a deferred navigation.
    pub fn block(self) {
        match self {
            Self::Cef(callback) => callback.cancel(),
            #[cfg(test)]
            Self::Test(callback) => {
                use std::sync::atomic::Ordering;
                callback.blocked.fetch_add(1, Ordering::SeqCst);
            }
        }
    }

    /// Cancel a pending check on tab close/hibernate/rehome/shutdown.
    pub fn cancel(self) {
        self.block();
    }
}

impl std::fmt::Debug for ReputationCheckCallback {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cef(_) => f.write_str("CefCallback"),
            #[cfg(test)]
            Self::Test(_) => f.write_str("TestReputationCheckCallback"),
        }
    }
}

/// Normalize a CEF requesting origin into the key used by `site_permissions`.
/// CEF may supply either `https://example.com` or `https://example.com/`; both
/// must resolve to the same saved decision. For local `file://` documents the
/// normalized file URL (without query or fragment) is the stable identity so
/// file-page notifications and display capture have a defined origin key;
/// opaque/non-web schemes still normalize to an empty string.
pub fn normalize_permission_origin(origin: &str) -> String {
    let trimmed = origin.trim();
    let Ok(mut parsed) = url::Url::parse(trimmed) else {
        return String::new();
    };
    if parsed.scheme() == "file" {
        parsed.set_query(None);
        parsed.set_fragment(None);
        if parsed.path().is_empty() || parsed.path() == "/" {
            return String::new();
        }
        return parsed.to_string();
    }
    if !matches!(parsed.scheme(), "http" | "https") {
        return String::new();
    }
    let serialized = parsed.origin().ascii_serialization();
    if serialized == "null" || serialized.is_empty() {
        String::new()
    } else {
        serialized
    }
}

/// Return true for Unicode bidirectional/format controls that can visually
/// reorder or hide native chrome text (for example a page title that spoofs a
/// URL suffix). These are replaced alongside ASCII control characters.
pub(crate) fn is_chrome_format_char(ch: char) -> bool {
    matches!(
        ch as u32,
        0x00AD
            | 0x061C
            | 0x180E
            | 0x200B..=0x200F
            | 0x202A..=0x202E
            | 0x2060..=0x2064
            | 0x2066..=0x206F
            | 0xFEFF
            | 0xFFF9..=0xFFFB
            | 0xE0001
            | 0xE0020..=0xE007F
    )
}

/// Shared sanitizer for page-controlled text rendered in native chrome,
/// notifications, tab titles, bookmarks, history, and dialogs. Control and
/// bidi/format characters are collapsed to spaces so text cannot break out of
/// single-line rows or spoof the surrounding UI.
pub const MAX_CHROME_TEXT_CHARS: usize = 1024;

pub fn sanitize_chrome_text(raw: &str) -> String {
    raw.chars()
        .take(MAX_CHROME_TEXT_CHARS)
        .map(|ch| {
            if ch.is_control() || is_chrome_format_char(ch) {
                ' '
            } else {
                ch
            }
        })
        .collect()
}

/// Which engine owns a download. CEF handles non-HTTP downloads and the brief
/// path-resolution handshake; Kasumi's native segmented engine owns HTTP(S)
/// downloads so pause/resume/parallel transfers stay in Rust.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadEngine {
    Cef,
    Parallel,
}

impl DownloadEngine {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cef => "cef",
            Self::Parallel => "parallel",
        }
    }

    pub fn from_str(value: &str) -> Self {
        match value {
            "parallel" => Self::Parallel,
            _ => Self::Cef,
        }
    }
}

/// Lifecycle state of a native download. Stored as text in SQLite and mirrored
/// into the native downloads bubble without exposing CEF objects to the UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadState {
    InProgress,
    Paused,
    Completed,
    Canceled,
    Interrupted,
    Scanning,
    Blocked,
}

impl DownloadState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::InProgress => "in_progress",
            Self::Paused => "paused",
            Self::Completed => "completed",
            Self::Canceled => "canceled",
            Self::Interrupted => "interrupted",
            Self::Scanning => "scanning",
            Self::Blocked => "blocked",
        }
    }

    pub fn from_str(value: &str) -> Self {
        match value {
            "paused" => Self::Paused,
            "completed" => Self::Completed,
            "canceled" => Self::Canceled,
            "interrupted" => Self::Interrupted,
            "scanning" => Self::Scanning,
            "blocked" => Self::Blocked,
            _ => Self::InProgress,
        }
    }

    /// Terminal states stop progress and releases download resources.
    /// `Scanning` is still in-flight, while `Blocked` is terminal: the file stays
    /// in quarantine and the final destination is never created.
    pub fn is_finished(self) -> bool {
        matches!(
            self,
            Self::Completed | Self::Canceled | Self::Interrupted | Self::Blocked
        )
    }
}

/// Owned snapshot of a CEF download item. Only plain data crosses the CEF/UI
/// boundary; the CEF `DownloadItem` itself must never be retained outside its
/// callback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadInfo {
    pub id: u32,
    pub tab_id: u64,
    pub url: String,
    pub suggested_name: String,
    pub full_path: String,
    pub received_bytes: i64,
    pub total_bytes: i64,
    pub percent_complete: i32,
    pub current_speed: i64,
    pub state: DownloadState,
    pub engine: DownloadEngine,
    /// Number of simultaneous HTTP Range segments. `0` before probing, `1` when
    /// the server cannot do ranges, otherwise the configured parallel fan-out.
    pub segments: u8,
    /// Scratch file used by the native engine while a download is active.
    pub temp_path: String,
    pub started_at: u64,
    pub updated_at: u64,
}

impl DownloadInfo {
    pub fn is_finished(&self) -> bool {
        self.state.is_finished()
    }

    /// File name used in native completion/error notifications.
    pub fn display_name(&self) -> String {
        let name = self.suggested_name.trim();
        if !name.is_empty() {
            return name.to_string();
        }
        std::path::Path::new(self.full_path.trim())
            .file_name()
            .map(|value| value.to_string_lossy().into_owned())
            .unwrap_or_else(|| "download".to_string())
    }
}

/// Outcome of a download that should be surfaced as a native notification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadNotificationKind {
    Completed,
    Failed,
    Blocked,
}

/// Plain-data notification emitted when a transfer reaches a terminal outcome.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadNotification {
    pub download_id: u32,
    pub file_name: String,
    pub kind: DownloadNotificationKind,
}

/// Paper size used by Kasumi's Linux print dialog. CEF only needs the physical
/// dimensions in device units, so the UI keeps this as plain data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrintPaperSize {
    Letter,
    A4,
}

impl PrintPaperSize {
    /// Width and height in inches in portrait orientation.
    pub fn inches(self) -> (f64, f64) {
        match self {
            Self::Letter => (8.5, 11.0),
            Self::A4 => (8.27, 11.69),
        }
    }
}

/// Plain-data print settings shared between the native print dialog, the CEF
/// `PrintHandler`, and the CUPS spooler. No CEF objects are retained outside the
/// main UI thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrintOptions {
    /// CUPS destination name. Empty means the system default printer.
    pub printer: String,
    pub paper: PrintPaperSize,
    pub copies: u32,
    pub landscape: bool,
    pub color: bool,
    pub selection_only: bool,
}

impl Default for PrintOptions {
    fn default() -> Self {
        Self {
            printer: String::new(),
            paper: PrintPaperSize::Letter,
            copies: 1,
            landscape: false,
            color: true,
            selection_only: false,
        }
    }
}

impl PrintOptions {
    /// Clamp UI input before it reaches CEF or `lp`.
    pub fn sanitized(&self) -> Self {
        Self {
            printer: self.printer.trim().to_string(),
            copies: self.copies.clamp(1, 999),
            selection_only: self.selection_only,
            ..*self
        }
    }
}

/// A Web Notification API notification mirrored from the renderer shim.
/// Kept as plain owned data so CEF handler threads never retain page objects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebNotification {
    pub id: String,
    pub tab_id: u64,
    pub origin: String,
    pub title: String,
    pub body: String,
    pub tag: String,
    pub require_interaction: bool,
}

/// Progress and control results from Kasumi's native segmented downloader.
/// These are plain owned values so a CEF `UrlRequestClient` callback never
/// retains a request or performs disk I/O on a Chromium thread.
#[derive(Clone)]
pub enum ParallelDownloadEvent {
    ProbeResult {
        download_id: u32,
        generation: u64,
        status: i32,
        supports_ranges: bool,
        total_bytes: i64,
        final_url: String,
    },
    SegmentData {
        download_id: u32,
        generation: u64,
        segment_index: u8,
        offset: i64,
        bytes: std::sync::Arc<[u8]>,
    },
    SegmentComplete {
        download_id: u32,
        generation: u64,
        segment_index: u8,
        received: i64,
        success: bool,
    },
    SegmentFailed {
        download_id: u32,
        generation: u64,
        segment_index: u8,
    },
}

impl std::fmt::Debug for ParallelDownloadEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ProbeResult {
                download_id,
                generation,
                status,
                supports_ranges,
                total_bytes,
                final_url,
            } => f
                .debug_struct("ProbeResult")
                .field("download_id", download_id)
                .field("generation", generation)
                .field("status", status)
                .field("supports_ranges", supports_ranges)
                .field("total_bytes", total_bytes)
                .field("final_url", final_url)
                .finish(),
            Self::SegmentData {
                download_id,
                generation,
                segment_index,
                offset,
                bytes,
            } => f
                .debug_struct("SegmentData")
                .field("download_id", download_id)
                .field("generation", generation)
                .field("segment_index", segment_index)
                .field("offset", offset)
                .field("bytes", &bytes.len())
                .finish(),
            Self::SegmentComplete {
                download_id,
                generation,
                segment_index,
                received,
                success,
            } => f
                .debug_struct("SegmentComplete")
                .field("download_id", download_id)
                .field("generation", generation)
                .field("segment_index", segment_index)
                .field("received", received)
                .field("success", success)
                .finish(),
            Self::SegmentFailed {
                download_id,
                generation,
                segment_index,
            } => f
                .debug_struct("SegmentFailed")
                .field("download_id", download_id)
                .field("generation", generation)
                .field("segment_index", segment_index)
                .finish(),
        }
    }
}

/// Events sent from CEF handler callbacks (TID_UI / TID_IO) to the main UI thread
#[derive(Clone)]
pub enum BrowserEvent {
    TitleChange {
        tab_id: u64,
        title: String,
        /// Sender-assigned ordering sequence (0 for directly constructed test
        /// events) so stale channel-fallback updates never overwrite newer
        /// coalesced values.
        sequence: u64,
    },
    AddressChange {
        tab_id: u64,
        url: String,
        sequence: u64,
    },
    LoadingStateChange {
        tab_id: u64,
        is_loading: bool,
        can_go_back: bool,
        can_go_forward: bool,
    },
    LoadingProgressChange {
        tab_id: u64,
        progress: f64,
    },
    /// Updated HTTPS/TLS status for the active page, derived from CEF's
    /// visible navigation entry SSL status. `generation` identifies the
    /// browser instance that reported the status; `sequence` is the
    /// sender-assigned ordering sequence.
    ConnectionStatusChange {
        tab_id: u64,
        status: ConnectionSecurity,
        generation: u64,
        sequence: u64,
    },
    /// A Banking plain-HTTP main-frame navigation was cancelled so the main
    /// UI thread can upgrade it to HTTPS before credentials can load.
    BankingHttpsUpgrade {
        tab_id: u64,
        url: String,
    },
    /// Banking cancelled an insecure connection (certificate error or an
    /// unupgradable plain-HTTP navigation).
    BankingConnectionBlocked {
        tab_id: u64,
        url: String,
        reason: String,
    },
    /// CEF canceled a main-frame navigation to a `chrome://` page that is not
    /// in Kasumi's CEF-supported diagnostic allowlist. `generation` identifies
    /// the browser instance that requested the navigation.
    ChromePageUnsupported {
        tab_id: u64,
        url: String,
        generation: u64,
    },
    /// A non-Banking main-frame navigation to a supported `chrome://` page
    /// started in CEF. `url` is the full requested URL used to match a later
    /// load failure for the same pending target.
    ChromePageNavigationStarted {
        tab_id: u64,
        url: String,
        generation: u64,
    },
    /// A supported `chrome://` main-frame page failed to load in CEF. The
    /// native explanation shows the requested URL and bounded error detail.
    ChromePageLoadFailed {
        tab_id: u64,
        url: String,
        generation: u64,
        error_text: String,
    },
    RequestBlocked {
        tab_id: u64,
    },
    /// A CEF browser instance finished closing (from `on_before_close`).
    /// Distinct from a UI tab close: the tab metadata may still be alive
    /// because the browser was hibernated or the whole app is shutting down.
    BrowserClosed {
        tab_id: u64,
        browser_id: Option<i32>,
    },
    NewWindow {
        url: String,
    },
    /// Chromium asked to open a link in another tab (middle-click, Ctrl+click,
    /// or a popup disposition). The source navigation is cancelled and the main
    /// UI thread opens a native Kasumi tab instead. `tab_id` is the originating
    /// browser so incognito popups inherit private isolation.
    OpenUrlFromTab {
        tab_id: u64,
        url: String,
        background: bool,
    },
    /// A browser shortcut was pressed while the CEF web view had focus. It is
    /// forwarded here because child web views do not propagate key events to
    /// the native winit parent window.
    BrowserShortcut {
        tab_id: u64,
        shortcut: BrowserShortcut,
    },
    /// Context menu "View page source" was selected.
    ViewSource {
        tab_id: u64,
        url: String,
    },
    /// CEF discovered one or more favicon URLs for a page.
    FaviconUrlChanged {
        tab_id: u64,
        urls: Vec<String>,
    },
    /// A favicon image finished downloading on CEF's UI thread.
    FaviconLoaded {
        tab_id: u64,
        url: String,
        rgba: std::sync::Arc<[u8]>,
        width: u32,
        height: u32,
    },
    BrowserCreated {
        tab_id: u64,
        browser: cef::Browser,
        generation: u64,
        /// Originating request-context bucket captured by the tab client, used
        /// when rejecting unknown/expired creations so cleanup stays scoped.
        context_bucket: ContextBucket,
    },
    /// CEF accepted a download and supplied its UI-thread confirmation callback.
    /// Destination selection is deferred to the main UI thread so the CEF
    /// callback never performs filesystem checks itself.
    DownloadBefore {
        tab_id: u64,
        info: DownloadInfo,
        suggested_name: String,
        ask_where_to_save: bool,
        directory: String,
        /// Request-context bucket of the originating browser captured when CEF
        /// accepted the download, before the source tab can close or rehome.
        context_bucket: ContextBucket,
        callback: cef::BeforeDownloadCallback,
    },
    /// A dedicated docked or windowed DevTools browser was created for a tab.
    DevToolsCreated {
        tab_id: u64,
        browser: cef::Browser,
    },
    /// A DevTools browser finished closing (dock close, pop-out, or window X).
    DevToolsClosed {
        tab_id: u64,
        browser_id: Option<i32>,
    },
    /// A download item changed state, bytes, speed, or destination. The CEF
    /// callback is retained only on the UI thread so pause/resume/cancel can be
    /// dispatched from native chrome without touching CEF handler threads.
    DownloadUpdated {
        info: DownloadInfo,
        callback: Option<cef::DownloadItemCallback>,
    },
    /// Native segmented downloader event. Always consumed on the main UI thread.
    ParallelDownload(ParallelDownloadEvent),
    /// The dedicated download scan worker moved a Save-As source-at-final file
    /// into quarantine. The UI transitions the row to Scanning only after this
    /// event so completed bytes are not shown as Scanning while still at the
    /// user's final destination.
    DownloadScanQuarantined {
        download_id: u32,
        generation: u64,
    },
    /// The dedicated download scan worker finished a quarantine scan job and
    /// reported an owned outcome for the main UI thread to apply. `generation`
    /// guards against stale verdicts after a retry, remove, or shutdown.
    DownloadScanCompleted {
        download_id: u32,
        generation: u64,
        outcome: DownloadScanOutcome,
    },
    /// A page asked for camera/microphone/desktop capture access. The CEF
    /// callback is retained only on the main UI thread until the native prompt
    /// is resolved, so the decision can never be made on a Chromium thread.
    MediaAccessPermissionRequested {
        request_id: u64,
        tab_id: u64,
        origin: String,
        permissions: u32,
        callback: MediaPermissionCallback,
        /// Present for Chrome-runtime `on_show_permission_prompt` requests so
        /// CEF-initiated dismissals can cancel the matching Kasumi prompt.
        prompt_id: Option<u64>,
    },
    /// CEF dismissed a Chrome-runtime permission prompt before Kasumi resolved
    /// it. No site rule is saved for this case.
    PermissionPromptDismissed {
        tab_id: u64,
        prompt_id: u64,
    },
    /// Renderer shim reported a `getDisplayMedia` call. The main UI thread owns
    /// the native source picker and later resolves the page promise by token.
    DisplayMediaPickerRequested {
        tab_id: u64,
        token: String,
        origin: String,
    },
    /// The renderer shim consumed the picker selection for `token` and is
    /// starting the selected desktop capture.
    DisplayMediaPickerAcknowledged {
        tab_id: u64,
        token: String,
        device_id: Option<String>,
        audio_requested: bool,
    },

    /// A main-frame HTTP(S) resource load was deferred (`CONTINUE_ASYNC`) on
    /// CEF's IO thread so the dedicated reputation worker can evaluate cached
    /// threat feeds and optional hashed-prefix lookup off CEF threads. The CEF
    /// callback stays on the UI thread until resolved or cancelled.
    ReputationCheckRequested {
        request_id: u64,
        tab_id: u64,
        url: String,
        generation: u64,
        callback: ReputationCheckCallback,
    },
    /// A main-frame navigation had to be canceled fail-closed before a
    /// reputation check could be queued (missing CEF callback or event-channel
    /// send failure). TabManager shows the native interstitial for the blocked
    /// target instead of leaving a blank page.
    ReputationFailClosed {
        tab_id: u64,
        url: String,
        generation: u64,
        reason: String,
    },
    /// The reputation worker finished evaluating a pending main-frame
    /// navigation check. Only owned data crosses back to the UI thread.
    ReputationVerdictReady {
        request_id: u64,
        tab_id: u64,
        generation: u64,
        verdict: ReputationVerdict,
    },
    /// The reputation worker reloaded or updated cached threat feeds. `error`
    /// is present when a local feed reload failed and the prior snapshot was
    /// kept (reported as a non-fatal toast).
    ThreatFeedReloaded {
        count: usize,
        error: Option<String>,
    },
    /// A page called `Notification.requestPermission()`. `token` identifies the
    /// renderer promise that the native prompt resolves.
    NotificationPermissionRequested {
        request_id: u64,
        tab_id: u64,
        origin: String,
        token: String,
    },
    /// A page constructed a notification and the renderer shim forwarded its
    /// content for native display.
    WebNotificationShown(WebNotification),
    /// A page called `notification.close()` for a notification that may still be
    /// visible in the native notification window.
    WebNotificationClosed {
        tab_id: u64,
        id: String,
    },

    /// Result of a CEF `find()` operation on a tab.
    FindResult {
        tab_id: u64,
        identifier: i32,
        count: i32,
        active_match_ordinal: i32,
        final_update: bool,
    },
    /// Result from the rich find shim installed in the renderer. This carries
    /// context snippets and advanced-mode match metadata that CEF's native
    /// `FindHandler` does not expose.
    FindResultRich {
        tab_id: u64,
        request_id: u64,
        auth: u64,
        count: i32,
        active_ordinal: i32,
        snippets: Vec<FindSnippet>,
        error: String,
        cleared: bool,
    },
    /// CEF supplied the default Linux print settings. The UI merges them with
    /// the last used options before opening Kasumi's native print panel.
    PrintDefaultsLoaded {
        tab_id: u64,
        options: PrintOptions,
    },
    /// Linux `PrintHandler` needs a native print panel. The callback is kept on
    /// the main UI thread until the user confirms or cancels.
    PrintDialogRequested {
        tab_id: u64,
        has_selection: bool,
        callback: cef::PrintDialogCallback,
    },
    /// Available CUPS destinations discovered off the UI thread.
    PrintersDiscovered {
        printers: Vec<String>,
        default_printer: String,
    },
    /// The CUPS worker finished a print job. `callback` is continued on the
    /// main UI thread so no Chromium callback fires from the worker.
    PrintJobFinished {
        tab_id: u64,
        success: bool,
        message: String,
        callback: cef::PrintJobCallback,
    },
    /// Local browser profiles discovered on a background thread.
    BrowserProfilesDetected {
        profiles: Vec<BrowserProfile>,
    },
    /// Stage message emitted by the browser-import worker before SQLite writes.
    BrowserImportProgress {
        message: String,
    },
    /// Final import outcome after the SQLite worker committed its batch.
    BrowserImportFinished {
        report: ImportReport,
    },
    /// Export files written by the background export worker.
    BrowserDataExported {
        files: Vec<String>,
        errors: Vec<String>,
    },
    /// Fresh bookmark snapshot read on the SQLite worker after a bulk import.
    BookmarksReloaded {
        bookmarks: Vec<crate::storage::db::BookmarkItem>,
    },
    /// Fresh bounded history snapshot read on the SQLite worker.
    HistoryLoaded {
        items: Vec<crate::storage::db::HistoryItem>,
    },
    /// CEF's request-context handler finished initializing the Banking context
    /// and applied (or failed to apply) the required credential lock-down.
    BankContextInitialized {
        token: u64,
        ready: bool,
        error: String,
    },
    /// One asynchronous Banking cleanup callback completed. Scheduling
    /// failures use the same variant with `success: false`.
    BankCleanupProgress {
        token: u64,
        step: BankClearStep,
        success: bool,
        error: String,
    },
    /// The Banking cleanup coordinator completed every step and removed the
    /// dedicated cache directory.
    BankCleanupComplete {
        token: u64,
    },
    /// A Banking cleanup attempt/exit wait failed; the running app logs,
    /// toasts, retries, and persists exit failures.
    BankCleanupFailure {
        token: u64,
        message: String,
    },
    /// A previous launch's persisted cleanup failure or a startup purge
    /// failure that must be surfaced to the user on this launch.
    BankStartupReport {
        message: String,
    },
}

/// Options for a find request shared by the native CEF path and the rich
/// JavaScript highlighter path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FindOptions {
    pub regex: bool,
    pub whole_word: bool,
    pub multi_term: bool,
    pub all_tabs: bool,
}

impl FindOptions {
    /// True when the query needs the rich renderer shim instead of CEF's plain
    /// substring matcher.
    pub fn is_advanced(self) -> bool {
        self.regex || self.whole_word || self.multi_term
    }
}

/// One context snippet emitted by the rich find shim. All text is bounded by
/// the renderer before it crosses the CEF bridge.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FindSnippet {
    #[serde(default)]
    pub ordinal: i32,
    #[serde(default)]
    pub before: String,
    #[serde(default)]
    pub matched: String,
    #[serde(default)]
    pub after: String,
    #[serde(default)]
    pub heading: String,
    #[serde(default)]
    pub href: String,
    #[serde(default)]
    pub line: String,
    #[serde(default)]
    pub sentence: String,
    #[serde(default)]
    pub term_index: usize,
}

/// Native browser shortcuts mirrored from CEF's `on_pre_key_event`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrowserShortcut {
    NewTab,
    /// Open an isolated incognito space in the native window.
    NewPrivateWindow,
    CloseTab,
    ReopenClosedTab,
    /// Reload the active tab. `ignore_cache` performs a hard reload.
    ReloadPage {
        ignore_cache: bool,
    },
    OpenCommandPalette,
    OpenDevTools,
    FindInPage,
    Print,
    OpenSettings,
    OpenDownloads,
    OpenBookmarkManager,
    OpenHistory,
    /// Copy the active page URL to the system clipboard. The clipboard is owned
    /// by egui, so the shell defers the write to the next chrome frame.
    CopyUrl,
    /// Gracefully close all CEF browsers and exit. Handled by the shell; CEF
    /// key forwarding deliberately never emits it because TabManager cannot
    /// exit the winit event loop.
    Quit,
}

impl std::fmt::Debug for BrowserEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TitleChange {
                tab_id,
                title,
                sequence,
            } => f
                .debug_struct("TitleChange")
                .field("tab_id", tab_id)
                .field("title", title)
                .field("sequence", sequence)
                .finish(),
            Self::AddressChange {
                tab_id,
                url,
                sequence,
            } => f
                .debug_struct("AddressChange")
                .field("tab_id", tab_id)
                .field("url", url)
                .field("sequence", sequence)
                .finish(),
            Self::LoadingStateChange {
                tab_id,
                is_loading,
                can_go_back,
                can_go_forward,
            } => f
                .debug_struct("LoadingStateChange")
                .field("tab_id", tab_id)
                .field("is_loading", is_loading)
                .field("can_go_back", can_go_back)
                .field("can_go_forward", can_go_forward)
                .finish(),
            Self::LoadingProgressChange { tab_id, progress } => f
                .debug_struct("LoadingProgressChange")
                .field("tab_id", tab_id)
                .field("progress", progress)
                .finish(),
            Self::ConnectionStatusChange {
                tab_id,
                status,
                generation,
                sequence,
            } => f
                .debug_struct("ConnectionStatusChange")
                .field("tab_id", tab_id)
                .field("status", status)
                .field("generation", generation)
                .field("sequence", sequence)
                .finish(),
            Self::BankingHttpsUpgrade { tab_id, url } => f
                .debug_struct("BankingHttpsUpgrade")
                .field("tab_id", tab_id)
                .field("url", url)
                .finish(),
            Self::BankingConnectionBlocked {
                tab_id,
                url,
                reason,
            } => f
                .debug_struct("BankingConnectionBlocked")
                .field("tab_id", tab_id)
                .field("url", url)
                .field("reason", reason)
                .finish(),
            Self::ChromePageUnsupported {
                tab_id,
                url,
                generation,
            } => f
                .debug_struct("ChromePageUnsupported")
                .field("tab_id", tab_id)
                .field("url", url)
                .field("generation", generation)
                .finish(),
            Self::ChromePageNavigationStarted {
                tab_id,
                url,
                generation,
            } => f
                .debug_struct("ChromePageNavigationStarted")
                .field("tab_id", tab_id)
                .field("url", url)
                .field("generation", generation)
                .finish(),
            Self::ChromePageLoadFailed {
                tab_id,
                url,
                generation,
                error_text,
            } => f
                .debug_struct("ChromePageLoadFailed")
                .field("tab_id", tab_id)
                .field("url", url)
                .field("generation", generation)
                .field("error_text", error_text)
                .finish(),
            Self::RequestBlocked { tab_id } => f
                .debug_struct("RequestBlocked")
                .field("tab_id", tab_id)
                .finish(),
            Self::BrowserClosed { tab_id, browser_id } => f
                .debug_struct("BrowserClosed")
                .field("tab_id", tab_id)
                .field("browser_id", browser_id)
                .finish(),
            Self::NewWindow { url } => f.debug_struct("NewWindow").field("url", url).finish(),
            Self::OpenUrlFromTab {
                tab_id,
                url,
                background,
            } => f
                .debug_struct("OpenUrlFromTab")
                .field("tab_id", tab_id)
                .field("url", url)
                .field("background", background)
                .finish(),
            Self::BrowserShortcut { tab_id, shortcut } => f
                .debug_struct("BrowserShortcut")
                .field("tab_id", tab_id)
                .field("shortcut", shortcut)
                .finish(),
            Self::ViewSource { tab_id, url } => f
                .debug_struct("ViewSource")
                .field("tab_id", tab_id)
                .field("url", url)
                .finish(),
            Self::FaviconUrlChanged { tab_id, urls } => f
                .debug_struct("FaviconUrlChanged")
                .field("tab_id", tab_id)
                .field("urls", urls)
                .finish(),
            Self::FaviconLoaded {
                tab_id,
                url,
                rgba,
                width,
                height,
            } => f
                .debug_struct("FaviconLoaded")
                .field("tab_id", tab_id)
                .field("url", url)
                .field("bytes", &rgba.len())
                .field("width", width)
                .field("height", height)
                .finish(),
            Self::BrowserCreated { tab_id, .. } => f
                .debug_struct("BrowserCreated")
                .field("tab_id", tab_id)
                .finish(),
            Self::DevToolsCreated { tab_id, .. } => f
                .debug_struct("DevToolsCreated")
                .field("tab_id", tab_id)
                .finish(),
            Self::DevToolsClosed { tab_id, browser_id } => f
                .debug_struct("DevToolsClosed")
                .field("tab_id", tab_id)
                .field("browser_id", browser_id)
                .finish(),
            Self::DownloadUpdated { info, .. } => f
                .debug_struct("DownloadUpdated")
                .field("id", &info.id)
                .field("tab_id", &info.tab_id)
                .field("state", &info.state)
                .field("percent_complete", &info.percent_complete)
                .finish(),
            Self::MediaAccessPermissionRequested {
                request_id,
                tab_id,
                origin,
                permissions,
                callback: _,
                prompt_id,
            } => f
                .debug_struct("MediaAccessPermissionRequested")
                .field("request_id", request_id)
                .field("tab_id", tab_id)
                .field("origin", origin)
                .field("permissions", permissions)
                .field("prompt_id", prompt_id)
                .finish(),
            Self::PermissionPromptDismissed { tab_id, prompt_id } => f
                .debug_struct("PermissionPromptDismissed")
                .field("tab_id", tab_id)
                .field("prompt_id", prompt_id)
                .finish(),
            Self::DisplayMediaPickerRequested { tab_id, token, .. } => f
                .debug_struct("DisplayMediaPickerRequested")
                .field("tab_id", tab_id)
                .field("token", token)
                .finish(),
            Self::DisplayMediaPickerAcknowledged {
                tab_id,
                token,
                device_id,
                audio_requested,
            } => f
                .debug_struct("DisplayMediaPickerAcknowledged")
                .field("tab_id", tab_id)
                .field("token", token)
                .field("device_id", device_id)
                .field("audio_requested", audio_requested)
                .finish(),
            Self::ReputationCheckRequested {
                request_id,
                tab_id,
                url,
                generation,
                callback: _,
            } => f
                .debug_struct("ReputationCheckRequested")
                .field("request_id", request_id)
                .field("tab_id", tab_id)
                .field("url", url)
                .field("generation", generation)
                .finish(),
            Self::ReputationFailClosed {
                tab_id,
                url,
                generation,
                reason,
            } => f
                .debug_struct("ReputationFailClosed")
                .field("tab_id", tab_id)
                .field("url", url)
                .field("generation", generation)
                .field("reason", reason)
                .finish(),
            Self::ReputationVerdictReady {
                request_id,
                tab_id,
                generation,
                verdict,
            } => f
                .debug_struct("ReputationVerdictReady")
                .field("request_id", request_id)
                .field("tab_id", tab_id)
                .field("generation", generation)
                .field("verdict", verdict)
                .finish(),
            Self::ThreatFeedReloaded { count, error } => f
                .debug_struct("ThreatFeedReloaded")
                .field("count", count)
                .field("error", error)
                .finish(),
            Self::NotificationPermissionRequested {
                request_id,
                tab_id,
                origin,
                token,
            } => f
                .debug_struct("NotificationPermissionRequested")
                .field("request_id", request_id)
                .field("tab_id", tab_id)
                .field("origin", origin)
                .field("token", token)
                .finish(),
            Self::WebNotificationShown(notification) => f
                .debug_struct("WebNotificationShown")
                .field("tab_id", &notification.tab_id)
                .field("id", &notification.id)
                .field("title", &notification.title)
                .finish(),
            Self::WebNotificationClosed { tab_id, id } => f
                .debug_struct("WebNotificationClosed")
                .field("tab_id", tab_id)
                .field("id", id)
                .finish(),

            Self::FindResult {
                tab_id,
                identifier,
                count,
                active_match_ordinal,
                final_update,
            } => f
                .debug_struct("FindResult")
                .field("tab_id", tab_id)
                .field("identifier", identifier)
                .field("count", count)
                .field("active_match_ordinal", active_match_ordinal)
                .field("final_update", final_update)
                .finish(),
            Self::FindResultRich {
                tab_id,
                request_id,
                auth,
                count,
                active_ordinal,
                snippets,
                error,
                cleared,
            } => f
                .debug_struct("FindResultRich")
                .field("tab_id", tab_id)
                .field("request_id", request_id)
                .field("auth", auth)
                .field("count", count)
                .field("active_ordinal", active_ordinal)
                .field("snippets", &snippets.len())
                .field("error", error)
                .field("cleared", cleared)
                .finish(),
            Self::PrintDefaultsLoaded { tab_id, options } => f
                .debug_struct("PrintDefaultsLoaded")
                .field("tab_id", tab_id)
                .field("options", options)
                .finish(),
            Self::PrintDialogRequested {
                tab_id,
                has_selection,
                callback: _,
            } => f
                .debug_struct("PrintDialogRequested")
                .field("tab_id", tab_id)
                .field("has_selection", has_selection)
                .finish(),
            Self::PrintersDiscovered {
                printers,
                default_printer,
            } => f
                .debug_struct("PrintersDiscovered")
                .field("printers", &printers.len())
                .field("default_printer", default_printer)
                .finish(),
            Self::PrintJobFinished {
                tab_id,
                success,
                message,
                callback: _,
            } => f
                .debug_struct("PrintJobFinished")
                .field("tab_id", tab_id)
                .field("success", success)
                .field("message", message)
                .finish(),
            Self::BrowserProfilesDetected { profiles } => f
                .debug_struct("BrowserProfilesDetected")
                .field("profiles", profiles)
                .finish(),
            Self::BrowserImportProgress { message } => f
                .debug_struct("BrowserImportProgress")
                .field("message", message)
                .finish(),
            Self::BrowserImportFinished { report } => f
                .debug_struct("BrowserImportFinished")
                .field("report", report)
                .finish(),
            Self::BrowserDataExported { files, errors } => f
                .debug_struct("BrowserDataExported")
                .field("files", files)
                .field("errors", errors)
                .finish(),
            Self::BookmarksReloaded { bookmarks } => f
                .debug_struct("BookmarksReloaded")
                .field("bookmarks", bookmarks)
                .finish(),
            Self::HistoryLoaded { items } => f
                .debug_struct("HistoryLoaded")
                .field("items", items)
                .finish(),
            Self::BankContextInitialized {
                token,
                ready,
                error,
            } => f
                .debug_struct("BankContextInitialized")
                .field("token", token)
                .field("ready", ready)
                .field("error", error)
                .finish(),
            Self::BankCleanupProgress {
                token,
                step,
                success,
                error,
            } => f
                .debug_struct("BankCleanupProgress")
                .field("token", token)
                .field("step", step)
                .field("success", success)
                .field("error", error)
                .finish(),
            Self::BankCleanupComplete { token } => f
                .debug_struct("BankCleanupComplete")
                .field("token", token)
                .finish(),
            Self::BankCleanupFailure { token, message } => f
                .debug_struct("BankCleanupFailure")
                .field("token", token)
                .field("message", message)
                .finish(),
            Self::BankStartupReport { message } => f
                .debug_struct("BankStartupReport")
                .field("message", message)
                .finish(),
            Self::ParallelDownload(event) => {
                f.debug_tuple("ParallelDownload").field(event).finish()
            }
            Self::DownloadScanQuarantined {
                download_id,
                generation,
            } => f
                .debug_struct("DownloadScanQuarantined")
                .field("download_id", download_id)
                .field("generation", generation)
                .finish(),
            Self::DownloadScanCompleted {
                download_id,
                generation,
                outcome,
            } => f
                .debug_struct("DownloadScanCompleted")
                .field("download_id", download_id)
                .field("generation", generation)
                .field("outcome", outcome)
                .finish(),
            Self::DownloadBefore {
                tab_id,
                info,
                suggested_name,
                ask_where_to_save,
                directory,
                context_bucket,
                ..
            } => f
                .debug_struct("DownloadBefore")
                .field("tab_id", tab_id)
                .field("info", info)
                .field("suggested_name", suggested_name)
                .field("ask_where_to_save", ask_where_to_save)
                .field("directory", directory)
                .field("context_bucket", context_bucket)
                .finish_non_exhaustive(),
        }
    }
}

impl BrowserEvent {
    /// High-frequency page-driven events that may be dropped when the UI
    /// channel is under pressure. Lifecycle, callback and download events are
    /// never dropped.
    pub fn is_droppable_page_event(&self) -> bool {
        matches!(
            self,
            Self::LoadingProgressChange { .. }
                | Self::RequestBlocked { .. }
                | Self::FaviconUrlChanged { .. }
                // Connection status normally coalesces into the latest value
                // per tab; it only reaches the channel when the coalescing tab
                // union is full, where the bounded backlog caps it.
                | Self::ConnectionStatusChange { .. }
        )
    }
}

/// One event plus its sender-assigned monotonic sequence. Every event posted
/// through `BrowserEventSender` carries a sequence so coalesced page updates
/// and channel events can be merged into one ordered UI stream.
#[derive(Clone)]
pub struct QueuedBrowserEvent {
    pub sequence: u64,
    pub event: BrowserEvent,
}

impl std::fmt::Debug for QueuedBrowserEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("QueuedBrowserEvent")
            .field("sequence", &self.sequence)
            .field("event", &self.event)
            .finish()
    }
}

/// Bounded per-tab latest-value coalescing slots for address and title
/// updates. Address/title events are the sole updaters of URL, history,
/// session, adblock and prompt state, so they must never be rate-limited or
/// dropped; the sender keeps only the latest value per tab and the UI drains
/// them on the next pump/tick.
pub(crate) const MAX_COALESCED_PAGE_TABS: usize = 4096;

#[derive(Default)]
struct CoalescedPageUpdates {
    titles: HashMap<u64, (u64, String)>,
    addresses: HashMap<u64, (u64, String)>,
    /// Latest connection status per tab: `(generation, sequence, status)`.
    statuses: HashMap<u64, (u64, u64, ConnectionSecurity)>,
    /// Distinct tab ids across all maps so the cap bounds the union of tabs
    /// rather than allowing `3 * MAX_COALESCED_PAGE_TABS` distinct tabs.
    tabs: std::collections::HashSet<u64>,
}

impl CoalescedPageUpdates {
    fn tracked_tabs(&self) -> usize {
        self.tabs.len()
    }

    fn total_entries(&self) -> usize {
        self.titles
            .len()
            .saturating_add(self.addresses.len())
            .saturating_add(self.statuses.len())
    }

    fn has_tab(&self, tab_id: u64) -> bool {
        self.tabs.contains(&tab_id)
    }

    fn clear_tabs(&mut self) {
        self.tabs.clear();
    }
}

/// Cloneable CEF/worker -> UI event sender that wakes the winit event loop
/// after a successful send. Without the wake callback, Windows' event-driven
/// `ControlFlow::WaitUntil` loop would not notice cross-thread browser events
/// until the next watchdog deadline.
#[derive(Clone)]
pub struct BrowserEventSender {
    sender: Sender<QueuedBrowserEvent>,
    wake: Arc<dyn Fn() + Send + Sync>,
    coalesced: Arc<Mutex<CoalescedPageUpdates>>,
    event_sequence: Arc<AtomicU64>,
}

impl BrowserEventSender {
    pub fn new(
        sender: Sender<QueuedBrowserEvent>,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        Self {
            sender,
            wake: Arc::new(wake),
            coalesced: Arc::new(Mutex::new(CoalescedPageUpdates::default())),
            event_sequence: Arc::new(AtomicU64::new(0)),
        }
    }

    fn next_sequence(&self) -> u64 {
        loop {
            let current = self.event_sequence.load(Ordering::Relaxed);
            let next = current.wrapping_add(1).max(1);
            if self
                .event_sequence
                .compare_exchange_weak(current, next, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
            {
                return next;
            }
        }
    }

    fn send_through_channel(
        &self,
        event: BrowserEvent,
        sequence: u64,
    ) -> Result<(), SendError<BrowserEvent>> {
        // Lifecycle and callback-bearing events must never be dropped. Cosmetic
        // page-driven events are bounded once the backlog grows so a
        // misbehaving page cannot grow the UI queue without bound.
        const MAX_PENDING_PAGE_EVENTS: usize = 4096;
        if event.is_droppable_page_event() && self.sender.len() >= MAX_PENDING_PAGE_EVENTS {
            tracing::debug!("Dropping page event while UI event backlog is full");
            return Ok(());
        }
        self.sender
            .send(QueuedBrowserEvent { sequence, event })
            .map_err(|error| SendError(error.0.event))?;
        (self.wake)();
        Ok(())
    }

    fn coalesce_or_return(&self, event: BrowserEvent) -> Result<(), BrowserEvent> {
        let mut state = match self.coalesced.try_lock() {
            Ok(guard) => guard,
            Err(_) => return Err(event),
        };
        match event {
            BrowserEvent::TitleChange {
                tab_id,
                title,
                sequence,
            } => {
                if let Some((stored_sequence, _)) = state.titles.get(&tab_id) {
                    // A concurrent sender allocated a newer sequence before
                    // taking the lock; never let the older value overwrite it.
                    if sequence < *stored_sequence {
                        return Ok(());
                    }
                } else if !state.has_tab(tab_id) && state.tracked_tabs() >= MAX_COALESCED_PAGE_TABS
                {
                    return Err(BrowserEvent::TitleChange {
                        tab_id,
                        title,
                        sequence,
                    });
                }
                state.tabs.insert(tab_id);
                state.titles.insert(tab_id, (sequence, title));
                Ok(())
            }
            BrowserEvent::AddressChange {
                tab_id,
                url,
                sequence,
            } => {
                if let Some((stored_sequence, _)) = state.addresses.get(&tab_id) {
                    if sequence < *stored_sequence {
                        return Ok(());
                    }
                } else if !state.has_tab(tab_id) && state.tracked_tabs() >= MAX_COALESCED_PAGE_TABS
                {
                    return Err(BrowserEvent::AddressChange {
                        tab_id,
                        url,
                        sequence,
                    });
                }
                state.tabs.insert(tab_id);
                state.addresses.insert(tab_id, (sequence, url));
                Ok(())
            }
            BrowserEvent::ConnectionStatusChange {
                tab_id,
                status,
                generation,
                sequence,
            } => {
                if let Some((stored_generation, stored_sequence, _)) = state.statuses.get(&tab_id) {
                    // Generation takes precedence over sender sequence: an
                    // older browser generation never overwrites a newer one,
                    // and an older sequence cannot overwrite a newer entry for
                    // the same generation.
                    if generation < *stored_generation
                        || (generation == *stored_generation && sequence < *stored_sequence)
                    {
                        return Ok(());
                    }
                } else if !state.has_tab(tab_id) && state.tracked_tabs() >= MAX_COALESCED_PAGE_TABS
                {
                    return Err(BrowserEvent::ConnectionStatusChange {
                        tab_id,
                        status,
                        generation,
                        sequence,
                    });
                }
                state.tabs.insert(tab_id);
                state
                    .statuses
                    .insert(tab_id, (generation, sequence, status));
                Ok(())
            }
            other => Err(other),
        }
    }

    pub fn send(&self, event: BrowserEvent) -> Result<(), SendError<BrowserEvent>> {
        let sequence = self.next_sequence();
        match event {
            BrowserEvent::TitleChange { tab_id, title, .. } => {
                let event = BrowserEvent::TitleChange {
                    tab_id,
                    title,
                    sequence,
                };
                match self.coalesce_or_return(event) {
                    Ok(()) => {
                        (self.wake)();
                        Ok(())
                    }
                    Err(event) => self.send_through_channel(event, sequence),
                }
            }
            BrowserEvent::AddressChange { tab_id, url, .. } => {
                let event = BrowserEvent::AddressChange {
                    tab_id,
                    url,
                    sequence,
                };
                match self.coalesce_or_return(event) {
                    Ok(()) => {
                        (self.wake)();
                        Ok(())
                    }
                    Err(event) => self.send_through_channel(event, sequence),
                }
            }
            BrowserEvent::ConnectionStatusChange {
                tab_id,
                status,
                generation,
                ..
            } => {
                let event = BrowserEvent::ConnectionStatusChange {
                    tab_id,
                    status,
                    generation,
                    sequence,
                };
                match self.coalesce_or_return(event) {
                    Ok(()) => {
                        (self.wake)();
                        Ok(())
                    }
                    Err(event) => self.send_through_channel(event, sequence),
                }
            }
            other => self.send_through_channel(other, sequence),
        }
    }

    /// Drain coalesced latest-value address/title/status updates as one
    /// sequence-ordered stream across all kinds. Called by the UI
    /// pump/tick on the main thread.
    pub fn drain_coalesced_page_events(&self) -> Vec<QueuedBrowserEvent> {
        let mut state = match self.coalesced.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        let mut events: Vec<QueuedBrowserEvent> = Vec::new();
        for (tab_id, (sequence, url)) in state.addresses.drain() {
            events.push(QueuedBrowserEvent {
                sequence,
                event: BrowserEvent::AddressChange {
                    tab_id,
                    url,
                    sequence,
                },
            });
        }
        for (tab_id, (sequence, title)) in state.titles.drain() {
            events.push(QueuedBrowserEvent {
                sequence,
                event: BrowserEvent::TitleChange {
                    tab_id,
                    title,
                    sequence,
                },
            });
        }
        for (tab_id, (generation, sequence, status)) in state.statuses.drain() {
            events.push(QueuedBrowserEvent {
                sequence,
                event: BrowserEvent::ConnectionStatusChange {
                    tab_id,
                    status,
                    generation,
                    sequence,
                },
            });
        }
        state.clear_tabs();
        events.sort_by(|left, right| {
            left.sequence.cmp(&right.sequence).then_with(|| {
                left.event
                    .matching_tab_id()
                    .cmp(&right.event.matching_tab_id())
            })
        });
        events
    }

    /// Number of currently buffered coalesced (address + title + status) entries.
    pub fn coalesced_len(&self) -> usize {
        match self.coalesced.lock() {
            Ok(guard) => guard.total_entries(),
            Err(poisoned) => poisoned.into_inner().total_entries(),
        }
    }
}

impl BrowserEvent {
    fn matching_tab_id(&self) -> u64 {
        match self {
            Self::TitleChange { tab_id, .. }
            | Self::AddressChange { tab_id, .. }
            | Self::ConnectionStatusChange { tab_id, .. } => *tab_id,
            _ => 0,
        }
    }
}

/// Actions initiated by the native Rust UI or keyboard shortcuts, dispatched to TabManager
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiAction {
    NewTab {
        url: Option<String>,
    },
    /// Open an incognito space. Private tabs share one ephemeral CEF request
    /// context and are excluded from every SQLite write.
    NewPrivateWindow,
    /// Open the built-in Banking workspace with its dedicated isolated context
    /// and credential lock-down. Never persisted and cleared on close/exit.
    NewBankingWorkspace,
    ReopenClosedTab,
    CloseTab {
        tab_id: u64,
    },
    CloseOtherTabs {
        tab_id: u64,
    },
    CloseTabsToRight {
        tab_id: u64,
    },
    DuplicateTab {
        tab_id: u64,
    },
    TogglePinTab {
        tab_id: u64,
    },
    /// Flip one tab's own ad-blocking switch. Runtime tab state only; the
    /// handler ignores this while the global ad blocking preference is off.
    ToggleTabAdblock {
        tab_id: u64,
    },
    SelectTab {
        tab_id: u64,
    },
    Navigate {
        tab_id: u64,
        url: String,
    },
    GoBack {
        tab_id: u64,
    },
    GoForward {
        tab_id: u64,
    },
    Reload {
        tab_id: u64,
        ignore_cache: bool,
    },
    Stop {
        tab_id: u64,
    },
    HibernateAllBackground,
    OpenDevTools {
        tab_id: u64,
    },
    /// Close the docked or external DevTools owned by the active tab.
    CloseDevTools {
        tab_id: u64,
    },
    /// Close the docked DevTools panel and reopen it in its own 960x720 window.
    DetachDevTools {
        tab_id: u64,
    },
    /// Open the platform print dialog for one tab's live CEF view.
    Print {
        tab_id: u64,
    },
    /// Resolve Kasumi's native Linux print panel. `accept: false` cancels the
    /// pending CEF callback without sending a job to CUPS.
    RespondPrintDialog {
        tab_id: u64,
        accept: bool,
        options: PrintOptions,
    },
    /// Switch the visible native workspace and its active tab.
    SwitchWorkspace {
        workspace_id: u64,
    },
    /// Move an unpinned tab to another workspace without reloading it.
    MoveTabToWorkspace {
        tab_id: u64,
        workspace_id: u64,
    },
    /// Create a workspace with the user's chosen name, icon, and accent colour.
    CreateWorkspace {
        name: String,
        icon: WorkspaceIcon,
        color: WorkspaceColor,
    },
    /// Update the name, icon, and accent colour of an existing workspace.
    UpdateWorkspace {
        workspace_id: u64,
        name: String,
        icon: WorkspaceIcon,
        color: WorkspaceColor,
    },
    /// Delete a workspace. Its tabs move to another workspace and its bookmark
    /// folder is archived rather than discarded.
    DeleteWorkspace {
        workspace_id: u64,
    },
    /// Choose the workspace that opens at startup; the current session stays put.
    SetDefaultWorkspace {
        workspace_id: u64,
    },
    /// Save the active tab in a folder named after the active workspace.
    AddBookmark {
        tab_id: u64,
    },
    /// Open a bookmark in the current workspace, regardless of its folder.
    OpenBookmark {
        url: String,
    },
    /// Edit a bookmark's metadata and optionally move it to another folder.
    /// The original workspace/URL pair identifies the row being changed.
    SaveBookmark {
        original_workspace_id: u64,
        original_url: String,
        workspace_id: u64,
        url: String,
        title: String,
        folder: String,
    },
    /// Remove a bookmark identified by its workspace and URL.
    DeleteBookmark {
        workspace_id: u64,
        url: String,
    },
    /// Open the native downloads bubble.
    OpenDownloads,
    /// Open the standalone native history manager and refresh its snapshot.
    OpenHistory,
    /// Open a history entry in a new tab.
    OpenHistoryUrl {
        url: String,
    },
    /// Remove one visited URL from SQLite history.
    DeleteHistory {
        url: String,
    },
    /// Remove every visited URL from SQLite history.
    ClearHistory,
    /// Pause an active download through its CEF item callback.
    PauseDownload {
        download_id: u32,
    },
    /// Resume a paused download through its CEF item callback.
    ResumeDownload {
        download_id: u32,
    },
    /// Cancel an active or paused download through its CEF item callback.
    CancelDownload {
        download_id: u32,
    },
    /// Forget a finished download entry without touching the downloaded file.
    RemoveDownload {
        download_id: u32,
    },
    /// Remove every finished download entry from the native history.
    ClearCompletedDownloads,
    /// Retry an interrupted or canceled download by reopening its source URL.
    RetryDownload {
        download_id: u32,
    },
    /// Open a completed download with the operating system's default handler.
    OpenDownloadFile {
        download_id: u32,
    },
    /// Reveal a completed download in the operating system's file manager.
    RevealDownload {
        download_id: u32,
    },
    /// Persist a live rail expand/collapse change so the next launch restores it.
    SetRailExpanded(bool),
    /// Apply preferences changed in the native Settings overlay. Workspace
    /// storage preference/override edits are included and apply to browsers
    /// spawned afterward only.
    ApplyPreferences(BrowserPreferences),
    /// Discover local Chrome, Edge, Firefox, and Safari profiles off-thread.
    DetectBrowserProfiles,
    /// Parse one discovered profile and apply the selected data through the
    /// SQLite worker. All filesystem work happens on a dedicated thread.
    StartBrowserImport {
        profile: BrowserProfile,
        bookmarks: bool,
        history: bool,
    },
    /// Cooperatively cancel the active browser import. Parsing and SQLite
    /// writes check the shared flag before applying any partial batch.
    CancelBrowserImport,
    /// Write portable bookmark/history export files into the download folder.
    /// All SQLite reads and disk writes happen on a background thread.
    ExportBrowserData {
        bookmarks: bool,
        history: bool,
    },
    /// Resolve a native media-access prompt. `TabManager` owns the one-shot CEF
    /// callback; this action carries only its request id so UI state stays Clone.
    /// `persist` is false for Escape/click-outside dismissal so a transient
    /// dismissal never becomes a permanent site rule.
    ResolveMediaAccessPermission {
        request_id: u64,
        granted: bool,
        persist: bool,
    },
    /// Resolve the native source picker. `device_id` is a Chromium
    /// `DesktopMediaID`; `None` rejects the pending `getDisplayMedia` promise.
    ResolveDisplayMediaPicker {
        token: String,
        device_id: Option<String>,
    },
    /// Resolve a native Web Notification permission prompt. `persist` is false
    /// for Escape/click-outside dismissal so a transient close never becomes a
    /// permanent site rule.
    ResolveNotificationPermission {
        request_id: u64,
        granted: bool,
        persist: bool,
    },
    /// Activate the notification's source tab and dispatch its `click` handler.
    ActivateWebNotification {
        tab_id: u64,
        notification_id: String,
    },
    /// Dismiss a native web notification and dispatch its `close` handler.
    DismissWebNotification {
        tab_id: u64,
        notification_id: String,
    },
    /// Run find on a tab (or every live tab when `all_tabs` is set).
    FindInPage {
        tab_id: u64,
        query: String,
        forward: bool,
        match_case: bool,
        find_next: bool,
        options: FindOptions,
    },
    /// Focus and scroll to one rich find match.
    JumpToFindMatch {
        tab_id: u64,
        ordinal: i32,
    },
    /// Stop an in-page find on a tab.
    StopFinding {
        tab_id: u64,
        clear_selection: bool,
    },
    /// Stop every find session, used when the shared find bar closes.
    StopFindingAll {
        clear_selection: bool,
    },
    /// Reload cached threat feeds from `<data_dir>/threat-feeds/*.txt` on the
    /// dedicated reputation worker and persist the updated snapshot to SQLite.
    ReloadThreatFeeds,
    /// Dismiss the native malicious-navigation interstitial for one tab and
    /// return that tab to its previous page (or home when there is no history).
    DismissInterstitial {
        tab_id: u64,
    },
}

#[cfg(test)]
#[path = "events/tests.rs"]
mod tests;
