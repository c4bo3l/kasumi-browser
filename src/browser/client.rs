use crate::browser::find::{
    parse_result as parse_find_result, shim_script as find_shim_script, FIND_RESULT_CONSOLE_PREFIX,
    MAX_PAYLOAD_BYTES,
};
use crate::browser::hibernation::banking;
use crate::browser::notifications::{
    parse_close_message, parse_permission_message, parse_show_message,
    NOTIFICATION_CLOSE_CONSOLE_PREFIX, NOTIFICATION_PERMISSION_CONSOLE_PREFIX,
    NOTIFICATION_SHOW_CONSOLE_PREFIX,
};
use crate::events::{
    normalize_permission_origin, BrowserEvent, BrowserEventSender, BrowserShortcut,
    ConnectionSecurity, DownloadEngine, DownloadInfo, DownloadState, MediaAccessPermissions,
    MediaPermissionCallback, MixedContent, PrintOptions, TlsVersion, WebNotification,
    DISPLAY_MEDIA_ACK_CONSOLE_PREFIX, DISPLAY_MEDIA_CONSOLE_PREFIX,
};
use crate::workspace::ContextBucket;
use cef::*;
use crossbeam_channel::Receiver;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

/// Cap on page-supplied console payloads accepted from one tab. Internal
/// control messages share this budget, so a console flood cannot enqueue an
/// unbounded stream of renderer events on the UI channel.
const MAX_CONSOLE_MESSAGE_BYTES: usize = 64 * 1024;
const CONSOLE_EVENTS_PER_SECOND: u64 = 64;
const PAGE_EVENTS_PER_SECOND: u64 = 24;
/// Rich find payloads legitimately exceed ordinary console message caps.
const MAX_FIND_MESSAGE_BYTES: usize = MAX_PAYLOAD_BYTES + 64;

/// Map a navigation entry's URL and optional SSL summary to native chrome
/// connection security. Pure so unit tests can cover every mapping case:
/// HTTP is `Http`; HTTPS requires an SSL summary, otherwise `Unknown`;
/// absent/unparseable/non-HTTP URLs are `Unknown`.
fn connection_security_for_entry(
    url: &str,
    ssl: Option<(TlsVersion, bool)>,
    mixed_content: MixedContent,
) -> ConnectionSecurity {
    let Ok(parsed) = url::Url::parse(url) else {
        return ConnectionSecurity::Unknown;
    };
    match parsed.scheme() {
        "http" => ConnectionSecurity::Http,
        "https" => match ssl {
            Some((tls_version, certificate_valid)) => ConnectionSecurity::Https {
                tls_version,
                certificate_valid,
                mixed_content,
            },
            None => ConnectionSecurity::Unknown,
        },
        _ => ConnectionSecurity::Unknown,
    }
}

/// Format a URL for client-handler logs, redacting Banking targets to
/// scheme+host while leaving normal-workspace log text unchanged.
fn loggable_connection_url(url: &str, is_bank: bool) -> String {
    if is_bank {
        banking::banking_log_target(url)
    } else {
        url.to_string()
    }
}

fn loggable_favicon_urls(urls: &[String], is_bank: bool) -> Vec<String> {
    if is_bank {
        urls.iter()
            .map(|url| banking::banking_log_target(url))
            .collect()
    } else {
        urls.to_vec()
    }
}

fn mixed_content_from_status(status: SslContentStatus) -> MixedContent {
    if status.get_raw() == SslContentStatus::RAN_INSECURE_CONTENT.get_raw() {
        MixedContent::Ran
    } else if status.get_raw() == SslContentStatus::DISPLAYED_INSECURE_CONTENT.get_raw() {
        MixedContent::Displayed
    } else {
        MixedContent::None
    }
}

/// CEF may omit the frame on load callbacks; a missing frame is treated as the
/// main frame so status resets still fail closed to `Unknown`.
fn main_frame_or_missing(is_main: Option<bool>) -> bool {
    is_main.unwrap_or(true)
}

/// Build a native load-failure event only for main-frame failures of supported
/// `chrome://` pages. Kept pure so CEF handler-seam tests can cover it without
/// constructing live CEF objects.
pub(crate) fn chrome_page_load_failure_event(
    tab_id: u64,
    generation: u64,
    frame_is_main: Option<bool>,
    error_code: Errorcode,
    failed_url: Option<&str>,
    error_text: Option<&str>,
) -> Option<BrowserEvent> {
    if !main_frame_or_missing(frame_is_main) || error_code == Errorcode::ABORTED {
        return None;
    }
    let url = failed_url?.trim();
    if !crate::browser::chrome_pages::is_supported_chrome_url(url) {
        return None;
    }
    let detail = error_text
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .unwrap_or("Load failed");
    Some(BrowserEvent::ChromePageLoadFailed {
        tab_id,
        url: url.to_string(),
        generation,
        error_text: detail.to_string(),
    })
}

/// Read the active page's HTTPS/TLS connection status from CEF's visible
/// navigation entry. Called only from UI-thread CEF callbacks with a borrowed
/// browser handle; returns `Unknown` when the entry or SSL status is absent.
pub(crate) fn connection_security_from_browser(
    browser: Option<&mut Browser>,
) -> ConnectionSecurity {
    let Some(browser) = browser else {
        return ConnectionSecurity::Unknown;
    };
    let Some(host) = browser.host() else {
        return ConnectionSecurity::Unknown;
    };
    let Some(entry) = host.visible_navigation_entry() else {
        return ConnectionSecurity::Unknown;
    };
    let url = CefString::from(&entry.url()).to_string();
    let mut mixed_content = MixedContent::None;
    let ssl = entry.sslstatus().map(|ssl| {
        let tls_version = match ssl.sslversion() {
            SslVersion::TLS1_3 => TlsVersion::Tls13,
            SslVersion::TLS1_2 => TlsVersion::Tls12,
            SslVersion::UNKNOWN => TlsVersion::Unknown,
            _ => TlsVersion::Other,
        };
        let certificate_valid =
            is_cert_status_error(ssl.cert_status()) == 0 && ssl.is_secure_connection() != 0;
        mixed_content = mixed_content_from_status(ssl.content_status());
        (tls_version, certificate_valid)
    });
    connection_security_for_entry(&url, ssl, mixed_content)
}

fn send_connection_status(
    tab_id: u64,
    generation: u64,
    event_sender: &BrowserEventSender,
    browser: Option<&mut Browser>,
) {
    let status = connection_security_from_browser(browser);
    let _ = event_sender.send(BrowserEvent::ConnectionStatusChange {
        tab_id,
        status,
        generation,
        sequence: 0,
    });
}

fn send_connection_status_reset(tab_id: u64, generation: u64, event_sender: &BrowserEventSender) {
    let _ = event_sender.send(BrowserEvent::ConnectionStatusChange {
        tab_id,
        status: ConnectionSecurity::Unknown,
        generation,
        sequence: 0,
    });
}

/// Per-window token cap stored in one atomic so CEF's UI thread never takes a
/// mutex or blocks under a page console flood.
struct ConsoleRateLimiter {
    state: AtomicU64,
    limit: u64,
}

impl ConsoleRateLimiter {
    fn new() -> Self {
        Self::with_limit(CONSOLE_EVENTS_PER_SECOND)
    }

    fn with_limit(limit: u64) -> Self {
        Self {
            state: AtomicU64::new(0),
            limit: limit.max(1),
        }
    }

    fn allow_at(&self, window_secs: u64) -> bool {
        loop {
            let state = self.state.load(Ordering::Relaxed);
            let window = state >> 32;
            let count = state & 0xffff_ffff;
            let next = if window != window_secs {
                (window_secs << 32) | 1
            } else if count >= self.limit {
                return false;
            } else {
                state + 1
            };
            if self
                .state
                .compare_exchange_weak(state, next, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
            {
                return true;
            }
        }
    }

    fn allow_now(&self) -> bool {
        let window = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_secs())
            .unwrap_or(0);
        self.allow_at(window)
    }
}

/// The page-supplied console payload is untrusted. The origin stored on
/// permission and notification events always comes from the browser's
/// main-frame URL when the event is emitted.
pub(crate) fn trusted_notification_origin(main_frame_url: &str, _payload_origin: &str) -> String {
    normalize_permission_origin(main_frame_url)
}

/// Internal console control messages are accepted only when the reported
/// console source matches the tab's main frame. http(s) pages compare
/// normalized origins; file:// pages compare normalized file URLs. Empty,
/// cross-origin, opaque, or forged sources are rejected. This blocks a
/// cross-origin subframe from borrowing the main-frame identity to mint a
/// notification or display-capture prompt.
pub(crate) fn console_source_matches_main(main_frame_url: &str, source_url: &str) -> bool {
    let main = normalize_permission_origin(main_frame_url);
    let source = normalize_permission_origin(source_url);
    !main.is_empty() && main == source
}

/// Convert a CEF UTF-16 string to an owned Rust string without calling into
/// libcef string helpers so borrowed strings in handler seams/tests are safe.
pub(crate) fn cef_string_to_string(value: &CefString) -> String {
    value
        .as_slice()
        .map(String::from_utf16_lossy)
        .unwrap_or_default()
}

/// Truncate a string to at most `max_bytes` UTF-8 bytes on a char boundary.
pub(crate) fn truncate_utf8_bytes(value: &str, max_bytes: usize) -> String {
    if value.len() <= max_bytes {
        return value.to_string();
    }
    let mut end = max_bytes.min(value.len());
    while end > 0 && !value.is_char_boundary(end) {
        end -= 1;
    }
    value[..end].to_string()
}

/// Only ordinary web navigations may be opened through renderer popup routes.
/// Internal/privileged schemes (javascript:, data:, file:, view-source:,
/// devtools:, chrome-devtools:) must never become a new tab's initial URL.
pub(crate) fn validate_popup_url(url: &str) -> Option<String> {
    let trimmed = url.trim();
    if trimmed.is_empty() || trimmed.len() > 4096 || trimmed.contains('\0') {
        return None;
    }
    if trimmed.eq_ignore_ascii_case("about:blank") {
        return Some("about:blank".to_string());
    }
    match url::Url::parse(trimmed) {
        Ok(parsed) if matches!(parsed.scheme(), "http" | "https") => Some(trimmed.to_string()),
        _ => None,
    }
}

/// Popup routing allows ordinary web URLs plus any `chrome://` target so
/// TabManager can open supported chrome pages through the normal tab spawn path
/// and unsupported ones as explanation tabs without letting CEF inherit a popup.
pub(crate) fn validate_popup_route_url(url: &str) -> Option<String> {
    let trimmed = url.trim();
    if trimmed.is_empty() || trimmed.len() > 4096 || trimmed.contains('\0') {
        return None;
    }
    if crate::browser::chrome_pages::is_chrome_url(trimmed) {
        return Some(trimmed.to_string());
    }
    validate_popup_url(trimmed)
}

/// Whether a bridge payload echoed the currently installed per-load token.
/// Token 0 means no shim has been installed for this load yet, so every
/// bridge payload is rejected.
pub(crate) fn bridge_token_matches(load_token: u64, provided: u64) -> bool {
    load_token != 0 && provided == load_token
}

/// Allocate a fresh JS-safe bridge token for a main-frame load and publish it
/// to the CEF handler's shared atomic so console payloads from older documents
/// are rejected after rotation.
pub(crate) fn rotate_load_bridge_token(bridge_token: &AtomicU64) -> u64 {
    let load_token = crate::browser::find::fresh_bridge_token();
    bridge_token.store(load_token, Ordering::Release);
    load_token
}

/// Production seam for internal console bridge payloads (rich find,
/// notifications, display capture). Returns `Some(return_code)` when the
/// message starts with an internal prefix, or `None` for ordinary page
/// console logging. Tests drive this exact handler logic without constructing
/// a live CEF browser/frame.
pub(crate) fn handle_internal_console_message(
    message: &str,
    main_frame_url: &str,
    source_url: &str,
    tab_id: u64,
    load_token: u64,
    event_sender: &BrowserEventSender,
) -> Option<i32> {
    let trusted_origin = trusted_notification_origin(main_frame_url, "");
    let internal_source_allowed = console_source_matches_main(main_frame_url, source_url);
    let is_internal = message.starts_with(DISPLAY_MEDIA_CONSOLE_PREFIX)
        || message.starts_with(DISPLAY_MEDIA_ACK_CONSOLE_PREFIX)
        || message.starts_with(FIND_RESULT_CONSOLE_PREFIX)
        || message.starts_with(NOTIFICATION_PERMISSION_CONSOLE_PREFIX)
        || message.starts_with(NOTIFICATION_SHOW_CONSOLE_PREFIX)
        || message.starts_with(NOTIFICATION_CLOSE_CONSOLE_PREFIX);
    if !is_internal {
        return None;
    }
    if !internal_source_allowed {
        tracing::warn!(
            "Ignoring internal console bridge message for tab {tab_id} from non-main-frame source"
        );
        return Some(1);
    }
    if load_token == 0 {
        // No shim has been installed for the current load yet; reject bridge
        // payloads rather than trusting a page-forged token.
        tracing::warn!(
            "Ignoring internal console bridge message for tab {tab_id} before a load token was installed"
        );
        return Some(1);
    }

    if message.starts_with(DISPLAY_MEDIA_ACK_CONSOLE_PREFIX) {
        let Some(payload) = crate::browser::display_capture::parse_ack_message(message) else {
            return Some(0);
        };
        if !bridge_token_matches(load_token, payload.bridge_token) {
            tracing::warn!(
                "Ignoring display-capture ack with mismatched bridge token for tab {tab_id}"
            );
            return Some(1);
        }
        let device_id = if payload.device_id.is_empty() {
            None
        } else {
            Some(payload.device_id)
        };
        let _ = event_sender.send(BrowserEvent::DisplayMediaPickerAcknowledged {
            tab_id,
            token: payload.token,
            device_id,
            audio_requested: payload.audio_requested,
        });
        return Some(1);
    }

    if message.starts_with(DISPLAY_MEDIA_CONSOLE_PREFIX) {
        let Some(payload) = crate::browser::display_capture::parse_request_message(message) else {
            return Some(0);
        };
        if !bridge_token_matches(load_token, payload.bridge_token) {
            tracing::warn!(
                "Ignoring display-capture request with mismatched bridge token for tab {tab_id}"
            );
            return Some(1);
        }
        let _ = event_sender.send(BrowserEvent::DisplayMediaPickerRequested {
            tab_id,
            token: payload.token,
            origin: trusted_origin,
        });
        // This is an internal control message, not useful page logging.
        return Some(1);
    }

    if message.starts_with(FIND_RESULT_CONSOLE_PREFIX) {
        let Some(payload) = parse_find_result(message) else {
            return Some(0);
        };
        if !bridge_token_matches(load_token, payload.bridge_token) {
            tracing::warn!(
                "Ignoring rich find result with mismatched bridge token for tab {tab_id}"
            );
            return Some(1);
        }
        let _ = event_sender.send(BrowserEvent::FindResultRich {
            tab_id,
            request_id: payload.request_id,
            auth: payload.auth,
            count: payload.count,
            active_ordinal: payload.active_ordinal,
            snippets: payload.snippets,
            error: payload.error,
            cleared: payload.cleared,
        });
        return Some(1);
    }

    if message.starts_with(NOTIFICATION_PERMISSION_CONSOLE_PREFIX) {
        let Some(payload) = parse_permission_message(message) else {
            return Some(0);
        };
        if !bridge_token_matches(load_token, payload.bridge_token) {
            tracing::warn!(
                "Ignoring notification permission request with mismatched bridge token for tab {tab_id}"
            );
            return Some(1);
        }
        if payload.token.len() > 256 {
            return Some(0);
        }
        let _ = event_sender.send(BrowserEvent::NotificationPermissionRequested {
            request_id: next_notification_permission_request_id(),
            tab_id,
            origin: trusted_origin,
            token: payload.token,
        });
        return Some(1);
    }

    if message.starts_with(NOTIFICATION_SHOW_CONSOLE_PREFIX) {
        let Some(payload) = parse_show_message(message) else {
            return Some(0);
        };
        if !bridge_token_matches(load_token, payload.bridge_token) {
            tracing::warn!(
                "Ignoring web notification with mismatched bridge token for tab {tab_id}"
            );
            return Some(1);
        }
        let _ = event_sender.send(BrowserEvent::WebNotificationShown(WebNotification {
            id: payload.id,
            tab_id,
            origin: trusted_origin,
            title: payload.title,
            body: payload.body,
            tag: payload.tag,
            require_interaction: payload.require_interaction,
        }));
        return Some(1);
    }

    if message.starts_with(NOTIFICATION_CLOSE_CONSOLE_PREFIX) {
        let Some(payload) = parse_close_message(message) else {
            return Some(0);
        };
        if !bridge_token_matches(load_token, payload.bridge_token) {
            tracing::warn!(
                "Ignoring notification close with mismatched bridge token for tab {tab_id}"
            );
            return Some(1);
        }
        let _ = event_sender.send(BrowserEvent::WebNotificationClosed {
            tab_id,
            id: payload.id,
        });
        return Some(1);
    }

    Some(1)
}

/// Apply saved media content-setting masks to a request context. Called from
/// `WorkspaceRequestContextHandler::on_request_context_initialized` on CEF's
/// UI thread for Shared/Isolated contexts, matching Banking initialization.
pub(crate) fn apply_content_setting_masks_to_context(
    context: &RequestContext,
    masks: &[(String, u32, u32)],
) {
    for (origin, allowed, blocked) in masks {
        if origin.is_empty() {
            continue;
        }
        let requesting_url = CefString::from(origin.as_str());
        for (bits, content_type) in [
            (*allowed, ContentSettingTypes::MEDIASTREAM_MIC),
            (*allowed, ContentSettingTypes::MEDIASTREAM_CAMERA),
        ] {
            if bits & MediaAccessPermissions::AUDIO != 0
                && content_type == ContentSettingTypes::MEDIASTREAM_MIC
            {
                context.set_content_setting(
                    Some(&requesting_url),
                    None,
                    content_type,
                    ContentSettingValues::ALLOW,
                );
            }
            if bits & MediaAccessPermissions::VIDEO != 0
                && content_type == ContentSettingTypes::MEDIASTREAM_CAMERA
            {
                context.set_content_setting(
                    Some(&requesting_url),
                    None,
                    content_type,
                    ContentSettingValues::ALLOW,
                );
            }
        }
        if *blocked != 0 {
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
                if *blocked & bit != 0 {
                    context.set_content_setting(
                        Some(&requesting_url),
                        None,
                        content_type,
                        ContentSettingValues::BLOCK,
                    );
                }
            }
        }
    }
}

wrap_request_context_handler! {
    pub struct WorkspaceRequestContextHandler {
        masks: Vec<(String, u32, u32)>,
    }

    impl RequestContextHandler {
        fn on_request_context_initialized(&self, request_context: Option<&mut RequestContext>) {
            if let Some(context) = request_context {
                apply_content_setting_masks_to_context(context, &self.masks);
            }
        }
    }
}

/// Build the initialization handler for a Shared/Isolated workspace context so
/// saved media content settings are applied once CEF finishes creating it.
pub fn create_workspace_request_context_handler(
    masks: Vec<(String, u32, u32)>,
) -> RequestContextHandler {
    WorkspaceRequestContextHandler::new(masks).into()
}

/// Shared snapshot of download preferences exposed to the CEF download
/// handler. `ask_where_to_save` is an atomic flag (like `adblock_enabled`), and
/// the directory is guarded by a short-lived read lock: the callback only
/// clones a small string, and writes happen exclusively on the UI thread when
/// the user applies Settings, so there is no cross-thread contention.
#[derive(Clone, Default)]
pub struct SharedDownloadPreferences {
    pub ask_where_to_save: Arc<AtomicBool>,
    pub download_directory: Arc<RwLock<String>>,
}

impl SharedDownloadPreferences {
    pub fn from_preferences(prefs: &crate::config::BrowserPreferences) -> Self {
        Self {
            ask_where_to_save: Arc::new(AtomicBool::new(prefs.ask_where_to_save)),
            download_directory: Arc::new(RwLock::new(prefs.download_directory.clone())),
        }
    }

    pub fn apply(&self, prefs: &crate::config::BrowserPreferences) {
        self.ask_where_to_save
            .store(prefs.ask_where_to_save, Ordering::Release);
        match self.download_directory.write() {
            Ok(mut directory) => *directory = prefs.download_directory.clone(),
            Err(poisoned) => *poisoned.into_inner() = prefs.download_directory.clone(),
        }
    }

    pub fn ask_where_to_save(&self) -> bool {
        self.ask_where_to_save.load(Ordering::Acquire)
    }

    pub fn download_directory(&self) -> String {
        match self.download_directory.read() {
            Ok(directory) => directory.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }
}

wrap_life_span_handler! {
    pub struct TabLifeSpanHandler {
        tab_id: u64,
        generation: u64,
        context_bucket: ContextBucket,
        event_sender: BrowserEventSender,
    }

    impl LifeSpanHandler {
        fn on_after_created(&self, browser: Option<&mut Browser>) {
            if let Some(browser) = browser {
                let _ = self.event_sender.send(BrowserEvent::BrowserCreated {
                    tab_id: self.tab_id,
                    browser: browser.clone(),
                    generation: self.generation,
                    context_bucket: self.context_bucket,
                });
            }
        }

        fn do_close(&self, browser: Option<&mut Browser>) -> i32 {
            // Returning true tells CEF that the host window needs a custom close
            // notification. We must then complete the browser close ourselves;
            // otherwise the browser object lingers and page media keeps playing.
            let completed = browser
                .as_ref()
                .and_then(|browser| browser.host())
                .map(|host| {
                    // Returning true means the embedder owns native view
                    // teardown. Remove the child view before asking CEF to
                    // finish closing, otherwise the browser stays alive and
                    // page media keeps playing.
                    let view_handle = host.window_handle();
                    if !crate::ui::platform_view::cef_handle_is_null(view_handle) {
                        unsafe {
                            crate::ui::platform_view::detach_view(
                                crate::ui::platform_view::cef_handle_as_ptr(view_handle),
                            );
                        }
                    }
                    host.try_close_browser()
                })
                .unwrap_or(0);
            tracing::info!(
                "CEF do_close for tab {} (detached view, try_close_browser={})",
                self.tab_id,
                completed
            );
            1
        }
        fn on_before_close(&self, browser: Option<&mut Browser>) {
            // Only report that the CEF browser is gone. Do NOT remove the tab here:
            // hibernation also closes browsers, and the tab metadata must survive.
            let browser_id = browser.as_ref().map(|browser| browser.identifier());
            tracing::info!(
                "CEF on_before_close for tab {} (browser id {:?})",
                self.tab_id,
                browser_id
            );
            let _ = self.event_sender.send(BrowserEvent::BrowserClosed {
                tab_id: self.tab_id,
                browser_id,
            });
        }
        fn on_before_popup(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _popup_id: i32,
            target_url: Option<&CefStringUtf16>,
            _target_frame_name: Option<&CefStringUtf16>,
            target_disposition: WindowOpenDisposition,
            _user_gesture: i32,
            _popup_features: Option<&PopupFeatures>,
            _window_info: Option<&mut WindowInfo>,
            _client: Option<&mut Option<Client>>,
            _settings: Option<&mut BrowserSettings>,
            _extra_info: Option<&mut Option<DictionaryValue>>,
            _no_javascript_access: Option<&mut i32>,
        ) -> i32 {
            if let Some(url) = target_url {
                let target_url = cef_string_to_string(url);
                if matches!(self.context_bucket, ContextBucket::Bank)
                    && crate::browser::chrome_pages::is_chrome_url(&target_url)
                {
                    let trimmed = target_url.trim();
                    if !trimmed.is_empty() && trimmed.len() <= 4096 && !trimmed.contains('\0') {
                        let (_, event) = banking::banking_navigation_outcome(
                            true,
                            true,
                            self.tab_id,
                            Some(("GET", trimmed)),
                        );
                        if let Some(event) = event {
                            let _ = self.event_sender.send(event);
                        }
                    } else {
                        let _ = self.event_sender.send(BrowserEvent::BankingConnectionBlocked {
                            tab_id: self.tab_id,
                            url: String::new(),
                            reason: "Banking blocked a malformed chrome:// popup target".to_string(),
                        });
                    }
                    return 1;
                }
                let Some(url_str) = validate_popup_route_url(&target_url) else {
                    tracing::warn!(
                        "Blocked popup for tab {} with disallowed target scheme",
                        self.tab_id
                    );
                    return 1;
                };
                // Never allow CEF to create an untracked popup that inherits
                // this tab's client and tab_id (its BrowserCreated would
                // overwrite tab.browser). Route validated web targets through
                // Kasumi's tab manager.
                let background = new_tab_disposition(target_disposition).unwrap_or(false);
                let _ = self.event_sender.send(BrowserEvent::OpenUrlFromTab {
                    tab_id: self.tab_id,
                    url: url_str,
                    background,
                });
            }
            1 // Cancel ordinary popup windows; open them as Kasumi tabs instead.
        }
    }
}

// Request-context lifecycle bridge for the Banking workspace. CEF invokes
// `on_request_context_initialized` on the UI thread once the dedicated
// on-disk context is ready. Credential lock-down is applied there before any
// Banking browser is allowed to spawn; the result travels over the lock-free
// event channel so the UI thread can refuse or retry the spawn.
wrap_request_context_handler! {
    pub struct BankRequestContextHandler {
        token: u64,
        event_sender: BrowserEventSender,
    }

    impl RequestContextHandler {
        fn on_request_context_initialized(&self, request_context: Option<&mut RequestContext>) {
            let outcome = match request_context {
                Some(context) => {
                    apply_banking_lockdown_to_cef_context(context)
                }
                None => Err("CEF did not provide an initialized request context".to_string()),
            };
            let (ready, error) = match outcome {
                Ok(()) => (true, String::new()),
                Err(error) => (false, error),
            };
            if !ready {
                tracing::error!(
                    "Banking request context {} credential lock-down failed: {error}",
                    self.token
                );
            }
            let _ = self.event_sender.send(BrowserEvent::BankContextInitialized {
                token: self.token,
                ready,
                error,
            });
        }
    }
}

struct CefCredentialPreferenceSink<'a> {
    context: &'a RequestContext,
}

impl crate::browser::workspace_context::CredentialPreferenceSink
    for CefCredentialPreferenceSink<'_>
{
    fn has_preference(&mut self, name: &str) -> bool {
        let name = CefString::from(name);
        self.context.has_preference(Some(&name)) != 0
    }

    fn set_bool_preference(&mut self, name: &str, value: bool) -> Result<(), String> {
        let mut cef_value =
            value_create().ok_or_else(|| "cef_value_create returned null".to_string())?;
        if cef_value.set_bool(i32::from(value)) == 0 {
            return Err("could not construct a boolean preference value".to_string());
        }
        let name = CefString::from(name);
        let mut error = CefString::from("");
        let result =
            self.context
                .set_preference(Some(&name), Some(&mut cef_value), Some(&mut error));
        if result == 0 {
            let message = error.to_string();
            Err(if message.is_empty() {
                "CEF rejected set_preference".to_string()
            } else {
                message
            })
        } else {
            Ok(())
        }
    }
}

fn apply_banking_lockdown_to_cef_context(context: &RequestContext) -> Result<(), String> {
    let mut sink = CefCredentialPreferenceSink { context };
    let report = crate::browser::workspace_context::apply_banking_credential_lockdown(&mut sink);
    if report.ready() {
        Ok(())
    } else {
        Err(report
            .error_summary()
            .unwrap_or_else(|| "Banking credential lock-down failed".to_string()))
    }
}

/// Build the request-context handler that initializes the Banking credential
/// lock-down on CEF's UI thread and reports readiness to `TabManager`.
pub fn create_bank_request_context_handler(
    token: u64,
    event_sender: BrowserEventSender,
) -> RequestContextHandler {
    BankRequestContextHandler::new(token, event_sender).into()
}

// Lifecycle bridge for the dedicated DevTools browser created by
// `show_dev_tools`. It reports creation/close over the lock-free channel
// and detaches the docked native view during `do_close`, matching the tab
// browser teardown contract.
wrap_life_span_handler! {
    pub struct DevToolsLifeSpanHandler {
        tab_id: u64,
        event_sender: BrowserEventSender,
    }

    impl LifeSpanHandler {
        fn on_after_created(&self, browser: Option<&mut Browser>) {
            if let Some(browser) = browser {
                let _ = self.event_sender.send(BrowserEvent::DevToolsCreated {
                    tab_id: self.tab_id,
                    browser: browser.clone(),
                });
            }
        }

        fn do_close(&self, _browser: Option<&mut Browser>) -> i32 {
            // CEF creates Chrome-style DevTools windows itself (Alloy style
            // is not supported for DevTools). Let CEF run its normal window
            // close path so the NSWindow/HWND and browser are destroyed
            // together, including when a docked child window is closed.
            tracing::info!("CEF do_close for DevTools of tab {}", self.tab_id);
            0
        }

        fn on_before_close(&self, browser: Option<&mut Browser>) {
            let browser_id = browser.as_ref().map(|browser| browser.identifier());
            tracing::info!(
                "CEF on_before_close for DevTools of tab {} (browser id {:?})",
                self.tab_id,
                browser_id
            );
            let _ = self.event_sender.send(BrowserEvent::DevToolsClosed {
                tab_id: self.tab_id,
                browser_id,
            });
        }
    }
}

// Minimal client passed to `BrowserHost::show_dev_tools`. Only lifecycle
// events are needed so Kasumi can host the docked native view and track
// pop-out/closures without touching page request handlers.
wrap_client! {
    pub struct DevToolsClient {
        life_span_handler: LifeSpanHandler,
    }

    impl Client {
        fn life_span_handler(&self) -> Option<LifeSpanHandler> {
            Some(self.life_span_handler.clone())
        }
    }
}

/// Build the dedicated client for a tab's docked or popped-out DevTools
/// browser. Events carry the owning tab id and the same lock-free sender used
/// by normal tab browsers.
pub fn create_dev_tools_client(tab_id: u64, event_sender: BrowserEventSender) -> Client {
    let life_span_handler = DevToolsLifeSpanHandler::new(tab_id, event_sender);
    DevToolsClient::new(life_span_handler.into())
}

/// Monotonic ids for media-access prompts. CEF handlers are per browser, so a
/// process-wide counter is the simplest way to keep concurrent prompts distinct
/// without sharing any mutable state across Chromium threads.
static NEXT_MEDIA_PERMISSION_REQUEST_ID: AtomicU64 = AtomicU64::new(1);

fn next_media_permission_request_id() -> u64 {
    NEXT_MEDIA_PERMISSION_REQUEST_ID.fetch_add(1, Ordering::Relaxed)
}

/// Monotonic ids for Web Notification permission prompts. Kept separate from
/// media prompts so the UI can route a resolution to the right queue.
static NEXT_NOTIFICATION_PERMISSION_REQUEST_ID: AtomicU64 = AtomicU64::new(1);

fn next_notification_permission_request_id() -> u64 {
    NEXT_NOTIFICATION_PERMISSION_REQUEST_ID.fetch_add(1, Ordering::Relaxed)
}

/// Translate Chrome-runtime permission request types into Kasumi's media bits.
///
/// `on_show_permission_prompt` uses `cef_permission_request_types_t`, not the
/// `cef_media_access_permission_types_t` passed to
/// `on_request_media_access_permission`. Treating the two as the same bitmask
/// made camera/microphone prompts unreadable and caused grants that Chromium
/// later discarded. Google Meet can also request camera pan/tilt/zoom together
/// with the camera stream; that is still a camera permission and must not send
/// the whole prompt to CEF's default IGNORE handling. Non-media prompts are
/// left to CEF's default handling.
fn media_permissions_for_prompt_types(requested: u32) -> Option<u32> {
    let camera = PermissionRequestTypes::CAMERA_STREAM.get_raw() as u32;
    let camera_ptz = PermissionRequestTypes::CAMERA_PAN_TILT_ZOOM.get_raw() as u32;
    let microphone = PermissionRequestTypes::MIC_STREAM.get_raw() as u32;
    let supported = camera | camera_ptz | microphone;

    if requested == 0 || requested & !supported != 0 {
        return None;
    }

    let mut permissions = 0;
    if requested & (camera | camera_ptz) != 0 {
        permissions |= MediaAccessPermissions::VIDEO;
    }
    if requested & microphone != 0 {
        permissions |= MediaAccessPermissions::AUDIO;
    }
    (permissions != 0).then_some(permissions)
}

/// Hand a CEF permission callback to the main UI thread. Returning 1 tells CEF
/// that Kasumi owns the prompt, so no Chrome-runtime or Alloy fallback UI runs.
fn send_media_permission_request(
    tab_id: u64,
    event_sender: &BrowserEventSender,
    origin: String,
    permissions: u32,
    callback: MediaPermissionCallback,
    prompt_id: Option<u64>,
) -> i32 {
    let request_id = next_media_permission_request_id();
    tracing::info!(
        "Media access request {} from {} for tab {} (permissions={}, prompt_id={:?})",
        request_id,
        origin,
        tab_id,
        permissions,
        prompt_id
    );
    let event = BrowserEvent::MediaAccessPermissionRequested {
        request_id,
        tab_id,
        origin,
        permissions,
        callback: callback.clone(),
        prompt_id,
    };
    if event_sender.send(event).is_err() {
        // Taking ownership means the callback must still be resolved if the UI
        // thread disappeared before it could show the prompt.
        tracing::warn!(
            "UI receiver dropped before media permission {} could be shown",
            request_id
        );
        callback.resolve(false, permissions);
    }
    1
}

/// Desktop capture is only ever authorized for a top-level document. Keeping
/// this check in the permission handler rejects legacy desktop constraints
/// invoked from same-origin subframes whose native getUserMedia is not wrapped
/// by the main-frame renderer shim.
pub(crate) fn desktop_capture_frame_allowed(
    requested_permissions: u32,
    is_main_frame: bool,
) -> bool {
    let requested = MediaAccessPermissions::from_bits(requested_permissions);
    let desktop_requested = requested.contains(MediaAccessPermissions::DESKTOP_AUDIO)
        || requested.contains(MediaAccessPermissions::DESKTOP_VIDEO);
    !desktop_requested || is_main_frame
}

wrap_permission_handler! {
    pub struct TabPermissionHandler {
        tab_id: u64,
        event_sender: BrowserEventSender,
    }

    impl PermissionHandler {
        fn on_request_media_access_permission(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            requesting_origin: Option<&CefString>,
            requested_permissions: u32,
            callback: Option<&mut MediaAccessCallback>,
        ) -> i32 {
            let Some(callback) = callback else {
                return 0;
            };
            // Kasumi's embedded browsers use Alloy style, where this is the
            // only media permission callback. Chrome-style windows (for
            // example DevTools) use on_show_permission_prompt instead; both
            // paths feed the same native prompt.
            let requested = MediaAccessPermissions::from_bits(requested_permissions);
            if requested.bits() == 0 {
                return 0;
            }
            let is_main_frame = frame.map(|frame| frame.is_main() != 0).unwrap_or(false);
            if !desktop_capture_frame_allowed(requested_permissions, is_main_frame) {
                tracing::warn!(
                    "Denying desktop capture for tab {}: request did not come from the main frame",
                    self.tab_id
                );
                MediaPermissionCallback::MediaAccess(callback.clone())
                    .resolve(false, requested_permissions);
                return 1;
            }
            let origin = requesting_origin
                .map(|origin| origin.to_string())
                .unwrap_or_default();
            send_media_permission_request(
                self.tab_id,
                &self.event_sender,
                origin,
                requested_permissions,
                MediaPermissionCallback::MediaAccess(callback.clone()),
                None,
            )
        }

        fn on_show_permission_prompt(
            &self,
            _browser: Option<&mut Browser>,
            prompt_id: u64,
            requesting_origin: Option<&CefString>,
            requested_permissions: u32,
            callback: Option<&mut PermissionPromptCallback>,
        ) -> i32 {
            let Some(callback) = callback else {
                return 0;
            };
            let Some(permissions) = media_permissions_for_prompt_types(requested_permissions) else {
                tracing::debug!(
                    "Leaving non-media permission prompt {} (types={}) to CEF",
                    prompt_id,
                    requested_permissions
                );
                return 0;
            };
            let origin = requesting_origin
                .map(|origin| origin.to_string())
                .unwrap_or_default();
            send_media_permission_request(
                self.tab_id,
                &self.event_sender,
                origin,
                permissions,
                MediaPermissionCallback::PermissionPrompt(callback.clone()),
                Some(prompt_id),
            )
        }

        fn on_dismiss_permission_prompt(
            &self,
            _browser: Option<&mut Browser>,
            prompt_id: u64,
            _result: PermissionRequestResult,
        ) {
            let _ = self.event_sender.send(BrowserEvent::PermissionPromptDismissed {
                tab_id: self.tab_id,
                prompt_id,
            });
        }
    }
}

wrap_load_handler! {
    pub struct TabLoadHandler {
        tab_id: u64,
        generation: u64,
        find_owner: u64,
        bridge_token: Arc<AtomicU64>,
        event_sender: BrowserEventSender,
        is_bank: bool,
    }

    impl LoadHandler {
        fn on_load_start(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            _transition_type: TransitionType,
        ) {
            let is_main = main_frame_or_missing(frame.map(|frame| frame.is_main() != 0));
            if !is_main {
                return;
            }
            send_connection_status_reset(self.tab_id, self.generation, &self.event_sender);
        }

        fn on_loading_state_change(
            &self,
            _browser: Option<&mut Browser>,
            is_loading: i32,
            can_go_back: i32,
            can_go_forward: i32,
        ) {
            tracing::info!(
                "CEF loading state for tab {}: loading={} back={} forward={}",
                self.tab_id,
                is_loading != 0,
                can_go_back != 0,
                can_go_forward != 0
            );
            let _ = self.event_sender.send(BrowserEvent::LoadingStateChange {
                tab_id: self.tab_id,
                is_loading: is_loading != 0,
                can_go_back: can_go_back != 0,
                can_go_forward: can_go_forward != 0,
            });
        }

        fn on_load_end(
            &self,
            browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            _http_status_code: i32,
        ) {
            let Some(frame) = frame else {
                send_connection_status_reset(self.tab_id, self.generation, &self.event_sender);
                return;
            };
            if frame.is_main() == 0 {
                return;
            }
            send_connection_status(self.tab_id, self.generation, &self.event_sender, browser);
            let url = CefStringUtf16::from(&frame.url()).to_string();
            let logged_url = loggable_connection_url(&url, self.is_bank);
            tracing::info!(
                "CEF main-frame load ended for tab {}: {} (status {})",
                self.tab_id,
                logged_url,
                _http_status_code
            );
            if !(url.starts_with("http://")
                || url.starts_with("https://")
                || url.starts_with("file://"))
            {
                return;
            }
            // Rotate a per-load JS-safe bridge token and embed it in every
            // renderer shim. Console payloads must echo this token, so a stale
            // page or subframe cannot forge bridge messages from an earlier
            // document load.
            let load_token = rotate_load_bridge_token(&self.bridge_token);
            // Install the display-source shim on the browser's UI thread after
            // the document is ready. Doing this from a renderer context hook
            // made CEF's initial navigation fail and could re-enter V8 when
            // DevTools attached.
            let display_shim = crate::browser::display_capture::shim_script(load_token);
            frame.execute_java_script(
                Some(&CefString::from(display_shim.as_str())),
                None,
                0,
            );
            // CEF has no native Web Notification presenter. Replace the API
            // with a shim that forwards permission requests and payloads to the
            // native chrome through the same internal console channel.
            let notification_shim = crate::browser::notifications::shim_script(load_token);
            frame.execute_java_script(
                Some(&CefString::from(notification_shim.as_str())),
                None,
                0,
            );
            // Install the non-destructive find highlighter with this tab's
            // one-token owner marker and the current per-load bridge token. It
            // is also re-installed by each find request, so a search typed
            // during the initial navigation still works.
            let find_shim = find_shim_script(self.find_owner, load_token);
            frame.execute_java_script(Some(&CefString::from(find_shim.as_str())), None, 0);
        }

        fn on_load_error(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            error_code: Errorcode,
            error_text: Option<&CefString>,
            failed_url: Option<&CefString>,
        ) {
            let is_main = main_frame_or_missing(frame.map(|frame| frame.is_main() != 0));
            if !is_main {
                return;
            }
            let error_text_string = error_text.map(cef_string_to_string);
            let failed_url_string = failed_url.map(cef_string_to_string);
            tracing::info!(
                "CEF main-frame load error for tab {}: {:?} {:?} {:?}",
                self.tab_id,
                error_code,
                error_text_string,
                failed_url
                    .map(|url| loggable_connection_url(&cef_string_to_string(url), self.is_bank))
            );
            send_connection_status_reset(self.tab_id, self.generation, &self.event_sender);
            let error_detail = match error_text_string.as_deref().map(str::trim) {
                Some(text) if !text.is_empty() => text.to_string(),
                _ => {
                    let debug = format!("{error_code:?}");
                    debug
                        .strip_prefix("Errorcode(")
                        .and_then(|text| text.strip_suffix(')'))
                        .unwrap_or(&debug)
                        .to_string()
                }
            };
            if let Some(event) = chrome_page_load_failure_event(
                self.tab_id,
                self.generation,
                Some(is_main),
                error_code,
                failed_url_string.as_deref(),
                Some(&error_detail),
            ) {
                let _ = self.event_sender.send(event);
            }
        }
    }
}

// Streams CEF find results to the main UI thread. The `selection_rect` is
// deliberately ignored: it is a browser-viewport rectangle that belongs to
// the page and must never be retained outside the callback.
wrap_find_handler! {
    pub struct TabFindHandler {
        tab_id: u64,
        event_sender: BrowserEventSender,
    }

    impl FindHandler {
        fn on_find_result(
            &self,
            _browser: Option<&mut Browser>,
            identifier: i32,
            count: i32,
            _selection_rect: Option<&Rect>,
            active_match_ordinal: i32,
            final_update: i32,
        ) {
            let _ = self.event_sender.send(BrowserEvent::FindResult {
                tab_id: self.tab_id,
                identifier,
                count,
                active_match_ordinal,
                final_update: final_update != 0,
            });
        }
    }
}

wrap_display_handler! {
    pub struct TabDisplayHandler {
        tab_id: u64,
        generation: u64,
        event_sender: BrowserEventSender,
        bridge_token: Arc<AtomicU64>,
        console_limiter: Arc<ConsoleRateLimiter>,
        progress_limiter: Arc<ConsoleRateLimiter>,
        is_bank: bool,
    }

    impl DisplayHandler {
        fn on_address_change(
            &self,
            browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            url: Option<&CefString>,
        ) {
            let is_main = main_frame_or_missing(frame.map(|frame| frame.is_main() != 0));
            if !is_main {
                return;
            }
            let Some(url) = url else {
                return;
            };
            // Address changes are never rate-limited or dropped; the
            // sender coalesces the latest value per tab. Truncation is
            // on a UTF-8 character boundary so multibyte URLs never panic.
            let url_text = truncate_utf8_bytes(&url.to_string(), 4096);
            let _ = self.event_sender.send(BrowserEvent::AddressChange {
                tab_id: self.tab_id,
                url: url_text,
                sequence: 0,
            });
            send_connection_status(self.tab_id, self.generation, &self.event_sender, browser);
        }

        fn on_title_change(
            &self,
            _browser: Option<&mut Browser>,
            title: Option<&CefString>,
        ) {
            if let Some(title) = title {
                // Title changes are never rate-limited or dropped; the sender
                // coalesces the latest value per tab.
                let bounded: String = title
                    .to_string()
                    .chars()
                    .take(crate::events::MAX_CHROME_TEXT_CHARS)
                    .collect();
                let _ = self.event_sender.send(BrowserEvent::TitleChange {
                    tab_id: self.tab_id,
                    title: bounded,
                    sequence: 0,
                });
            }
        }

        fn on_favicon_urlchange(
            &self,
            _browser: Option<&mut Browser>,
            icon_urls: Option<&mut CefStringList>,
        ) {
            if let Some(icon_urls) = icon_urls {
                let urls: Vec<String> = icon_urls.clone().into_iter().collect();
                let logged_urls = loggable_favicon_urls(&urls, self.is_bank);
                tracing::info!("Favicon URLs for tab {}: {:?}", self.tab_id, logged_urls);
                if !urls.is_empty() {
                    let _ = self.event_sender.send(BrowserEvent::FaviconUrlChanged {
                        tab_id: self.tab_id,
                        urls,
                    });
                }
            }
        }

        fn on_loading_progress_change(
            &self,
            _browser: Option<&mut Browser>,
            progress: f64,
        ) {
            if !self.progress_limiter.allow_now() {
                return;
            }
            let _ = self.event_sender.send(BrowserEvent::LoadingProgressChange {
                tab_id: self.tab_id,
                progress,
            });
        }

        fn on_console_message(
            &self,
            browser: Option<&mut Browser>,
            _level: LogSeverity,
            message: Option<&CefString>,
            source: Option<&CefString>,
            _line: i32,
        ) -> i32 {
            let Some(message) = message else {
                return 0;
            };
            // Charge the per-tab budget before copying/handling anything so a
            // flood of oversized console messages cannot bypass the limiter.
            if !self.console_limiter.allow_now() {
                return 1;
            }
            // Hard absolute cap before converting to a String. Rich find
            // payloads get a larger cap than ordinary console messages.
            let byte_len = message.as_slice().map_or(0, |slice| slice.len());
            if byte_len > MAX_FIND_MESSAGE_BYTES {
                return 1;
            }
            let message = message.to_string();
            let allowed_len = if message.starts_with(FIND_RESULT_CONSOLE_PREFIX) {
                MAX_FIND_MESSAGE_BYTES
            } else {
                MAX_CONSOLE_MESSAGE_BYTES
            };
            if message.len() > allowed_len {
                return 1;
            }
            let main_frame_url = browser
                .and_then(|browser| browser.main_frame())
                .map(|frame| CefString::from(&frame.url()).to_string())
                .unwrap_or_default();
            let source_url = source
                .map(|value| value.to_string())
                .unwrap_or_default();
            let load_token = self.bridge_token.load(Ordering::Acquire);
            if let Some(return_code) = handle_internal_console_message(
                &message,
                &main_frame_url,
                &source_url,
                self.tab_id,
                load_token,
                &self.event_sender,
            ) {
                return return_code;
            }

            0
        }
    }
}

/// CEF event flags. Values come from `cef_event_flags_t`.
const SHIFT_MODIFIER_FLAG: u32 = 2;
const PRIMARY_MODIFIER_FLAGS: u32 = 4 | 128; // EVENTFLAG_CONTROL_DOWN | EVENTFLAG_COMMAND_DOWN
const ALT_MODIFIER_FLAG: u32 = 8;
const REPEAT_EVENT_FLAG: u32 = 8_192;

/// Virtual key codes, using CEF's platform-independent Windows key codes.
const VK_B: i32 = 0x42;
const VK_C: i32 = 0x43;
const VK_F: i32 = 0x46;
#[cfg(not(target_os = "macos"))]
const VK_F5: i32 = 0x74;
const VK_J: i32 = 0x4A;
const VK_K: i32 = 0x4B;
const VK_L: i32 = 0x4C;
const VK_N: i32 = 0x4E;
const VK_P: i32 = 0x50;
const VK_R: i32 = 0x52;
const VK_T: i32 = 0x54;
const VK_W: i32 = 0x57;
const VK_Y: i32 = 0x59;
const VK_Z: i32 = 0x5A;
const VK_OEM_COMMA: i32 = 0xBC;
const VK_OEM_PERIOD: i32 = 0xBE;
const VK_F12: i32 = 0x7B;

/// Translate a Chromium link-activation disposition into a Kasumi tab request.
///
/// `Some(true)` means a new background tab, `Some(false)` a new foreground
/// tab, and `None` leaves the navigation in the source tab to CEF.
pub(crate) fn new_tab_disposition(disposition: WindowOpenDisposition) -> Option<bool> {
    match disposition {
        WindowOpenDisposition::NEW_BACKGROUND_TAB => Some(true),
        WindowOpenDisposition::NEW_FOREGROUND_TAB
        | WindowOpenDisposition::NEW_POPUP
        | WindowOpenDisposition::NEW_WINDOW => Some(false),
        _ => None,
    }
}

/// Classify a key event forwarded from the CEF web view.
///
/// Native child views do not deliver key events to the winit parent, so the
/// browser has to mirror the shell shortcuts itself. Keeping the mapping in a
/// pure helper makes the cross-platform behavior unit-testable.
pub(crate) fn browser_shortcut(
    key_down: bool,
    key_code: i32,
    modifiers: u32,
) -> Option<BrowserShortcut> {
    let is_repeat = modifiers & REPEAT_EVENT_FLAG != 0;
    if !key_down || is_repeat {
        return None;
    }

    let primary = modifiers & PRIMARY_MODIFIER_FLAGS != 0;
    let shift = modifiers & SHIFT_MODIFIER_FLAG != 0;
    let alt = modifiers & ALT_MODIFIER_FLAG != 0;

    if key_code == VK_F12 {
        return Some(BrowserShortcut::OpenDevTools);
    }

    // F5 is the Windows/Linux reload convention. macOS leaves F5 to the
    // system's brightness/media keys and uses Cmd+R instead.
    #[cfg(not(target_os = "macos"))]
    if key_code == VK_F5 && !alt {
        return Some(BrowserShortcut::ReloadPage {
            ignore_cache: primary || shift,
        });
    }

    if !primary || alt {
        return None;
    }

    match key_code {
        VK_T if shift => Some(BrowserShortcut::ReopenClosedTab),
        VK_N if shift => Some(BrowserShortcut::NewPrivateWindow),
        VK_T => Some(BrowserShortcut::NewTab),
        VK_W if !shift => Some(BrowserShortcut::CloseTab),
        VK_F if !shift => Some(BrowserShortcut::FindInPage),
        VK_P if !shift => Some(BrowserShortcut::Print),
        VK_R => Some(BrowserShortcut::ReloadPage {
            ignore_cache: shift,
        }),
        VK_L | VK_K if !shift => Some(BrowserShortcut::OpenCommandPalette),
        VK_B if shift => Some(BrowserShortcut::OpenBookmarkManager),
        VK_C if shift => Some(BrowserShortcut::CopyUrl),
        VK_J if !shift => Some(BrowserShortcut::OpenDownloads),
        VK_Y if !shift => Some(BrowserShortcut::OpenHistory),
        VK_OEM_COMMA | VK_OEM_PERIOD if !shift => Some(BrowserShortcut::OpenSettings),
        VK_Z if !shift => Some(BrowserShortcut::ReopenClosedTab),
        _ => None,
    }
}

/// Fallback shortcut classification for platforms where CEF's
/// `windows_key_code` is not populated reliably (notably `Cmd+,` inside a
/// native macOS child view). CEF still supplies UTF-16 character data, so
/// matching that as well makes the shell shortcuts work while a page has
/// keyboard focus.
fn browser_shortcut_from_char(
    key_down: bool,
    key_char: u16,
    modifiers: u32,
) -> Option<BrowserShortcut> {
    let is_repeat = modifiers & REPEAT_EVENT_FLAG != 0;
    if !key_down || is_repeat {
        return None;
    }

    let primary = modifiers & PRIMARY_MODIFIER_FLAGS != 0;
    let shift = modifiers & SHIFT_MODIFIER_FLAG != 0;
    let alt = modifiers & ALT_MODIFIER_FLAG != 0;
    if !primary || alt {
        return None;
    }

    match key_char {
        c if c == ',' as u16 || c == '<' as u16 || c == '.' as u16 || c == '>' as u16 => {
            Some(BrowserShortcut::OpenSettings)
        }
        c if c == 'T' as u16 || c == 't' as u16 => {
            if shift {
                Some(BrowserShortcut::ReopenClosedTab)
            } else {
                Some(BrowserShortcut::NewTab)
            }
        }
        c if c == 'N' as u16 || c == 'n' as u16 => {
            if shift {
                Some(BrowserShortcut::NewPrivateWindow)
            } else {
                None
            }
        }
        c if c == 'W' as u16 || c == 'w' as u16 => Some(BrowserShortcut::CloseTab),
        c if c == 'F' as u16 || c == 'f' as u16 => Some(BrowserShortcut::FindInPage),
        c if (c == 'P' as u16 || c == 'p' as u16) && !shift => Some(BrowserShortcut::Print),
        c if c == 'R' as u16 || c == 'r' as u16 => Some(BrowserShortcut::ReloadPage {
            ignore_cache: shift,
        }),
        c if c == 'L' as u16 || c == 'l' as u16 || c == 'K' as u16 || c == 'k' as u16 => {
            Some(BrowserShortcut::OpenCommandPalette)
        }
        c if c == 'B' as u16 || c == 'b' as u16 => {
            if shift {
                Some(BrowserShortcut::OpenBookmarkManager)
            } else {
                None
            }
        }
        c if c == 'C' as u16 || c == 'c' as u16 => {
            if shift {
                Some(BrowserShortcut::CopyUrl)
            } else {
                None
            }
        }
        c if c == 'J' as u16 || c == 'j' as u16 => Some(BrowserShortcut::OpenDownloads),
        c if (c == 'Y' as u16 || c == 'y' as u16) && !shift => Some(BrowserShortcut::OpenHistory),
        c if c == 'Z' as u16 || c == 'z' as u16 => Some(BrowserShortcut::ReopenClosedTab),
        _ => None,
    }
}

fn handle_pre_key_event(
    tab_id: u64,
    event_sender: &BrowserEventSender,
    event: Option<&KeyEvent>,
) -> i32 {
    let Some(event) = event else {
        return 0;
    };
    let is_key_down =
        event.type_ == KeyEventType::KEYDOWN || event.type_ == KeyEventType::RAWKEYDOWN;
    let shortcut = browser_shortcut(is_key_down, event.windows_key_code, event.modifiers)
        .or_else(|| {
            browser_shortcut_from_char(is_key_down, event.unmodified_character, event.modifiers)
        })
        .or_else(|| browser_shortcut_from_char(is_key_down, event.character, event.modifiers));
    if let Some(shortcut) = shortcut {
        let _ = event_sender.send(BrowserEvent::BrowserShortcut { tab_id, shortcut });
        return 1;
    }
    0
}

/// Convert CEF's Windows-epoch microsecond timestamp into Unix seconds. A
/// zero/invalid value falls back to the current time so the native list always
/// has a usable value.
fn basetime_unix_secs(value: cef::Basetime) -> u64 {
    const WINDOWS_TO_UNIX_MICROS: i64 = 11_644_473_600_000_000;
    if value.val <= WINDOWS_TO_UNIX_MICROS {
        return now_unix_secs();
    }
    ((value.val - WINDOWS_TO_UNIX_MICROS) / 1_000_000) as u64
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or_default()
}

fn userfree_string(value: cef::CefStringUserfree) -> String {
    CefString::from(&value).to_string()
}

fn download_state(item: &DownloadItem) -> DownloadState {
    if item.is_canceled() != 0 {
        DownloadState::Canceled
    } else if item.is_interrupted() != 0 {
        DownloadState::Interrupted
    } else if item.is_complete() != 0 {
        DownloadState::Completed
    } else if item.is_paused() != 0 {
        DownloadState::Paused
    } else {
        DownloadState::InProgress
    }
}

/// Build the absolute path CEF should hand to the native save dialog. CEF
/// expects a full file path (not just a directory); without the filename it
/// can lose the suggested extension and fall back to an extensionless name.
pub(crate) fn download_target_path(directory: &Path, suggested_name: &str) -> Option<PathBuf> {
    if directory.as_os_str().is_empty()
        || !directory.is_absolute()
        || suggested_name.trim().is_empty()
    {
        return None;
    }
    let file_name = crate::browser::parallel_download::safe_file_name(suggested_name);
    if file_name.is_empty() || file_name == "download" {
        return None;
    }
    Some(directory.join(file_name))
}

/// Snapshot only owned values. CEF forbids retaining the `DownloadItem`
/// outside its callback, so native chrome never sees the CEF object itself.
fn snapshot_download(
    tab_id: u64,
    item: &DownloadItem,
    suggested_name: Option<&CefString>,
) -> DownloadInfo {
    let name = suggested_name
        .map(|name| name.to_string())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| userfree_string(item.suggested_file_name()));
    let full_path = userfree_string(item.full_path());
    let started_at = basetime_unix_secs(item.start_time());
    let updated_at = if download_state(item).is_finished() {
        basetime_unix_secs(item.end_time())
    } else {
        now_unix_secs()
    };

    DownloadInfo {
        id: item.id(),
        tab_id,
        url: userfree_string(item.url()),
        suggested_name: name,
        full_path: if full_path.is_empty() {
            String::new()
        } else {
            full_path
        },
        received_bytes: item.received_bytes(),
        total_bytes: item.total_bytes(),
        percent_complete: item.percent_complete(),
        current_speed: item.current_speed(),
        state: download_state(item),
        engine: DownloadEngine::Cef,
        segments: 1,
        temp_path: String::new(),
        started_at,
        updated_at,
    }
}

wrap_download_handler! {
    pub struct TabDownloadHandler {
        tab_id: u64,
        event_sender: BrowserEventSender,
        download_preferences: SharedDownloadPreferences,
        context_bucket: ContextBucket,
    }

    impl DownloadHandler {
        fn can_download(
            &self,
            _browser: Option<&mut Browser>,
            _url: Option<&CefString>,
            _request_method: Option<&CefString>,
        ) -> i32 {
            // Downloads are accepted into Chromium's configured directory and
            // presented in Kasumi's native downloads bubble. Returning 0 here
            // would cancel every download before `on_before_download` ran.
            1
        }

        fn on_before_download(
            &self,
            _browser: Option<&mut Browser>,
            download_item: Option<&mut DownloadItem>,
            suggested_name: Option<&CefString>,
            callback: Option<&mut BeforeDownloadCallback>,
        ) -> i32 {
            let (Some(item), Some(callback)) = (download_item, callback) else {
                return 0;
            };
            let info = snapshot_download(self.tab_id, item, suggested_name);
            let suggested_name = suggested_name
                .map(|name| name.to_string())
                .filter(|name| !name.trim().is_empty())
                .unwrap_or_else(|| info.suggested_name.clone());
            let ask = self.download_preferences.ask_where_to_save();
            let configured = self.download_preferences.download_directory();
            let trimmed = configured.trim();
            let directory = if !trimmed.is_empty() {
                let path = PathBuf::from(trimmed);
                if path.is_absolute() && !trimmed.contains('\0') {
                    path
                } else {
                    tracing::warn!("Ignoring non-absolute configured download directory");
                    PathBuf::new()
                }
            } else if ask {
                PathBuf::new()
            } else {
                crate::config::default_download_directory()
            };
            let show_dialog = if ask { 1 } else { 0 };
            if !ask && (directory.as_os_str().is_empty() || !directory.is_absolute()) {
                tracing::error!("No usable download directory is available; canceling download");
                return 0;
            }
            // Resolve the destination on the main UI thread so no filesystem
            // existence/symlink checks run inside a CEF callback. The callback
            // is retained only by the UI event and continued on that thread:
            // auto-save destinations are redirected to the app quarantine path
            // there while the intended final destination is preserved on the
            // download row; Save-As keeps the dialog-chosen path as the final
            // destination and the scan worker moves completed bytes into
            // quarantine before scanning. No scan/filesystem work runs here.
            let directory_text = if ask {
                String::new()
            } else {
                directory.to_string_lossy().to_string()
            };
            if self
                .event_sender
                .send(BrowserEvent::DownloadBefore {
                    tab_id: self.tab_id,
                    info,
                    suggested_name,
                    ask_where_to_save: ask,
                    directory: directory_text,
                    context_bucket: self.context_bucket,
                    callback: (*callback).clone(),
                })
                .is_err()
            {
                tracing::warn!(
                    "UI receiver dropped before download destination could be chosen for tab {}",
                    self.tab_id
                );
                (*callback).cont(None, show_dialog);
            }
            1
        }

        fn on_download_updated(
            &self,
            _browser: Option<&mut Browser>,
            download_item: Option<&mut DownloadItem>,
            callback: Option<&mut DownloadItemCallback>,
        ) {
            let Some(item) = download_item else {
                return;
            };
            let info = snapshot_download(self.tab_id, item, None);
            let item_callback = callback.map(|callback| (*callback).clone());
            let _ = self.event_sender.send(BrowserEvent::DownloadUpdated {
                info,
                callback: item_callback,
            });
        }
    }
}

wrap_keyboard_handler! {
    pub struct TabKeyboardHandler {
        tab_id: u64,
        event_sender: BrowserEventSender,
    }

    impl KeyboardHandler {
        #[cfg(target_os = "macos")]
        fn on_pre_key_event(
            &self,
            _browser: Option<&mut Browser>,
            event: Option<&KeyEvent>,
            _os_event: *mut u8,
            _is_keyboard_shortcut: Option<&mut ::std::os::raw::c_int>,
        ) -> i32 {
            handle_pre_key_event(self.tab_id, &self.event_sender, event)
        }

        #[cfg(windows)]
        fn on_pre_key_event(
            &self,
            _browser: Option<&mut Browser>,
            event: Option<&KeyEvent>,
            _os_event: Option<&mut cef::sys::MSG>,
            _is_keyboard_shortcut: Option<&mut ::std::os::raw::c_int>,
        ) -> i32 {
            handle_pre_key_event(self.tab_id, &self.event_sender, event)
        }

        #[cfg(target_os = "linux")]
        fn on_pre_key_event(
            &self,
            _browser: Option<&mut Browser>,
            event: Option<&KeyEvent>,
            _os_event: Option<&mut cef::sys::XEvent>,
            _is_keyboard_shortcut: Option<&mut ::std::os::raw::c_int>,
        ) -> i32 {
            handle_pre_key_event(self.tab_id, &self.event_sender, event)
        }
    }
}

wrap_context_menu_handler! {
    pub struct TabContextMenuHandler {
        tab_id: u64,
        event_sender: BrowserEventSender,
    }

    impl ContextMenuHandler {
        fn on_context_menu_command(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            params: Option<&mut ContextMenuParams>,
            command_id: ::std::os::raw::c_int,
            _event_flags: EventFlags,
        ) -> i32 {
            let view_source_id = cef::sys::cef_menu_id_t::MENU_ID_VIEW_SOURCE as i32;
            if command_id != view_source_id {
                return 0;
            }

            let Some(params) = params else {
                return 0;
            };
            let page_url_userfree = params.page_url();
            let page_url = CefStringUtf16::from(&page_url_userfree).to_string();
            if page_url.is_empty() {
                return 0;
            }

            let _ = self.event_sender.send(BrowserEvent::ViewSource {
                tab_id: self.tab_id,
                url: page_url,
            });
            1
        }
    }
}

wrap_client! {
    pub struct TabClient {
        life_span_handler: LifeSpanHandler,
        load_handler: LoadHandler,
        display_handler: DisplayHandler,
        find_handler: FindHandler,
        request_handler: RequestHandler,
        download_handler: DownloadHandler,
        keyboard_handler: KeyboardHandler,
        context_menu_handler: ContextMenuHandler,
        permission_handler: PermissionHandler,
        // Linux overrides CEF's missing platform dialog; macOS/Windows keep
        // the default handler by leaving this `None`.
        print_handler: Option<PrintHandler>,
    }

    impl Client {
        fn life_span_handler(&self) -> Option<LifeSpanHandler> {
            Some(self.life_span_handler.clone())
        }
        fn load_handler(&self) -> Option<LoadHandler> {
            Some(self.load_handler.clone())
        }
        fn display_handler(&self) -> Option<DisplayHandler> {
            Some(self.display_handler.clone())
        }
        fn find_handler(&self) -> Option<FindHandler> {
            Some(self.find_handler.clone())
        }
        fn request_handler(&self) -> Option<RequestHandler> {
            Some(self.request_handler.clone())
        }
        fn download_handler(&self) -> Option<DownloadHandler> {
            Some(self.download_handler.clone())
        }
        fn keyboard_handler(&self) -> Option<KeyboardHandler> {
            Some(self.keyboard_handler.clone())
        }
        fn context_menu_handler(&self) -> Option<ContextMenuHandler> {
            Some(self.context_menu_handler.clone())
        }
        fn permission_handler(&self) -> Option<PermissionHandler> {
            Some(self.permission_handler.clone())
        }
        fn print_handler(&self) -> Option<PrintHandler> {
            self.print_handler.clone()
        }
    }
}

pub fn create_tab_client(
    tab_id: u64,
    generation: u64,
    find_owner: u64,
    bridge_token: Arc<AtomicU64>,
    context_bucket: ContextBucket,
    event_sender: BrowserEventSender,
    adblock_engine: std::sync::Arc<adblock::Engine>,
    adblock_enabled: std::sync::Arc<std::sync::atomic::AtomicBool>,
    tab_adblock_enabled: std::sync::Arc<std::sync::atomic::AtomicBool>,
    first_party_url: std::sync::Arc<super::adblocker::FirstPartyUrl>,
    download_preferences: SharedDownloadPreferences,
    print_options_receiver: Receiver<PrintOptions>,
) -> Client {
    let life_span_handler =
        TabLifeSpanHandler::new(tab_id, generation, context_bucket, event_sender.clone());
    let is_bank = matches!(context_bucket, ContextBucket::Bank);
    let load_handler = TabLoadHandler::new(
        tab_id,
        generation,
        find_owner,
        Arc::clone(&bridge_token),
        event_sender.clone(),
        is_bank,
    );
    let display_handler = TabDisplayHandler::new(
        tab_id,
        generation,
        event_sender.clone(),
        bridge_token,
        Arc::new(ConsoleRateLimiter::new()),
        Arc::new(ConsoleRateLimiter::with_limit(PAGE_EVENTS_PER_SECOND)),
        is_bank,
    );
    let find_handler = TabFindHandler::new(tab_id, event_sender.clone());
    let keyboard_handler = TabKeyboardHandler::new(tab_id, event_sender.clone());
    let context_menu_handler = TabContextMenuHandler::new(tab_id, event_sender.clone());
    let permission_handler = TabPermissionHandler::new(tab_id, event_sender.clone());
    let print_handler =
        super::print::create_print_handler(tab_id, event_sender.clone(), print_options_receiver);
    let download_handler = TabDownloadHandler::new(
        tab_id,
        event_sender.clone(),
        download_preferences,
        context_bucket,
    );
    let request_handler = super::adblocker::create_tab_request_handler(
        tab_id,
        generation,
        event_sender,
        adblock_engine,
        adblock_enabled,
        tab_adblock_enabled,
        first_party_url,
        is_bank,
    );

    TabClient::new(
        life_span_handler.into(),
        load_handler.into(),
        display_handler.into(),
        find_handler.into(),
        request_handler.into(),
        download_handler.into(),
        keyboard_handler.into(),
        context_menu_handler.into(),
        permission_handler.into(),
        print_handler,
    )
}

#[cfg(test)]
pub(crate) fn life_span_handler_for_test(
    tab_id: u64,
    generation: u64,
    context_bucket: ContextBucket,
    event_sender: BrowserEventSender,
) -> LifeSpanHandler {
    TabLifeSpanHandler::new(tab_id, generation, context_bucket, event_sender)
}

#[cfg(test)]
pub(crate) fn load_handler_for_test(
    tab_id: u64,
    generation: u64,
    event_sender: BrowserEventSender,
    is_bank: bool,
) -> LoadHandler {
    TabLoadHandler::new(
        tab_id,
        generation,
        tab_id,
        Arc::new(AtomicU64::new(0)),
        event_sender,
        is_bank,
    )
}

#[cfg(test)]
#[path = "client/tests.rs"]
mod tests;
