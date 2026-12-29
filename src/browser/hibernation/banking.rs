//! Banking workspace lifecycle, connection policy, privacy, and cleanup state
//! machine for `TabManager`.
//!
//! Owns the Banking connection decision policy (navigation classifier,
//! upgrade/spawn normalization, certificate-error scope, redacted logging) as
//! well as the dedicated request context state, credential lock-down
//! readiness, browser/download tracking, asynchronous cleanup coordinator
//! driver, failure reporting, and Banking workspace open/close helpers.

use super::*;

/// Maximum consecutive Banking plain-HTTP -> HTTPS upgrade attempts per tab.
pub(crate) const MAX_BANKING_HTTPS_UPGRADE_ATTEMPTS: u32 = 3;

const VIEW_SOURCE_PREFIX: &str = "view-source:";

/// Decision for a main-frame navigation observed by the Banking connection
/// gate. Only Banking main-frame navigations are gated; every other
/// navigation continues unchanged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BankingNavigationAction {
    Continue,
    Upgrade(String),
    Block(String),
}

fn strip_view_source_prefix(raw: &str) -> Option<&str> {
    raw.get(..VIEW_SOURCE_PREFIX.len())
        .filter(|prefix| prefix.eq_ignore_ascii_case(VIEW_SOURCE_PREFIX))
        .map(|_| raw[VIEW_SOURCE_PREFIX.len()..].trim())
}

/// Upgrade a plain-HTTP URL to HTTPS. Returns `None` for non-HTTP or
/// unparseable URLs.
pub(crate) fn upgrade_http_to_https(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let mut parsed = url::Url::parse(trimmed).ok()?;
    if parsed.scheme() != "http" {
        return None;
    }
    parsed.set_scheme("https").ok()?;
    if parsed.port() == Some(80) {
        let _ = parsed.set_port(None);
    }
    Some(parsed.to_string())
}

/// Treat an absent CEF frame as the main frame so a missing frame can never
/// bypass the Banking connection gate.
pub(crate) fn banking_frame_is_main(observed_main_frame: Option<bool>) -> bool {
    observed_main_frame.unwrap_or(true)
}

/// Resolve the Banking navigation action for a main-frame request. `request`
/// carries the CEF HTTP method and URL; `None` models a missing CEF request
/// and fails closed. Every non-Banking or non-main-frame navigation continues
/// unchanged without a Banking event.
pub(crate) fn banking_navigation_action(
    is_bank: bool,
    is_main_frame: bool,
    request: Option<(&str, &str)>,
) -> BankingNavigationAction {
    if !is_bank || !is_main_frame {
        return BankingNavigationAction::Continue;
    }
    let Some((method, raw_url)) = request else {
        return BankingNavigationAction::Block(
            "Banking blocked a navigation with a missing request".to_string(),
        );
    };
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return BankingNavigationAction::Block(
            "Banking blocked a navigation with an empty URL".to_string(),
        );
    }
    if trimmed.eq_ignore_ascii_case("about:blank") {
        return BankingNavigationAction::Continue;
    }
    if let Some(inner) = strip_view_source_prefix(trimmed) {
        let Ok(source) = url::Url::parse(inner) else {
            return BankingNavigationAction::Block(
                "Banking blocked a malformed view-source navigation".to_string(),
            );
        };
        return match source.scheme() {
            "https" => BankingNavigationAction::Continue,
            "http" => BankingNavigationAction::Block(
                "Banking blocked a plain-HTTP view-source navigation".to_string(),
            ),
            _ => BankingNavigationAction::Block(
                "Banking blocked a view-source navigation to an unapproved scheme".to_string(),
            ),
        };
    }
    match url::Url::parse(trimmed) {
        Ok(parsed) => match parsed.scheme() {
            "http" => {
                if method.trim() != "GET" {
                    BankingNavigationAction::Block(
                        "Banking blocked a non-GET plain-HTTP navigation".to_string(),
                    )
                } else {
                    match upgrade_http_to_https(trimmed) {
                        Some(url) => BankingNavigationAction::Upgrade(url),
                        None => BankingNavigationAction::Block(
                            "Banking blocked a malformed plain-HTTP navigation".to_string(),
                        ),
                    }
                }
            }
            "https" => BankingNavigationAction::Continue,
            "chrome-devtools" | "devtools" => BankingNavigationAction::Continue,
            scheme => BankingNavigationAction::Block(format!(
                "Banking blocked a navigation with an unapproved scheme ({scheme})"
            )),
        },
        Err(_) => {
            if trimmed
                .get(.."http:".len())
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("http:"))
            {
                BankingNavigationAction::Block(
                    "Banking blocked a malformed plain-HTTP navigation".to_string(),
                )
            } else {
                BankingNavigationAction::Block(
                    "Banking blocked a navigation with a malformed URL".to_string(),
                )
            }
        }
    }
}

/// Convert the classifier decision into CEF's `on_before_browse` return code
/// and the optional native event. Normal-tab and non-main-frame requests
/// return Continue with no event.
pub(crate) fn banking_navigation_outcome(
    is_bank: bool,
    is_main_frame: bool,
    tab_id: u64,
    request: Option<(&str, &str)>,
) -> (i32, Option<BrowserEvent>) {
    match banking_navigation_action(is_bank, is_main_frame, request) {
        BankingNavigationAction::Continue => (0, None),
        BankingNavigationAction::Upgrade(url) => {
            (1, Some(BrowserEvent::BankingHttpsUpgrade { tab_id, url }))
        }
        BankingNavigationAction::Block(reason) => {
            let url = request.map(|(_, url)| url.to_string()).unwrap_or_default();
            (
                1,
                Some(BrowserEvent::BankingConnectionBlocked {
                    tab_id,
                    url,
                    reason,
                }),
            )
        }
    }
}

pub(crate) fn certificate_error_reason(cert_error: cef::Errorcode) -> String {
    format!("Banking blocked an insecure connection ({cert_error:?})")
}

pub(crate) fn is_certificate_error_reason(reason: &str) -> bool {
    reason.starts_with("Banking blocked an insecure connection")
}

/// Return the native event for a Banking main-frame certificate error, or
/// `None` outside Banking/non-main-frame scopes so normal certificate handling
/// stays unchanged and subresource errors never show a top-level toast.
pub(crate) fn certificate_error_event(
    is_bank: bool,
    is_main_frame: bool,
    tab_id: u64,
    request_url: &str,
    reason: &str,
) -> Option<BrowserEvent> {
    (is_bank && is_main_frame).then(|| BrowserEvent::BankingConnectionBlocked {
        tab_id,
        url: request_url.to_string(),
        reason: reason.to_string(),
    })
}

/// Retarget a pending navigation watchdog only when its plain-HTTP target
/// upgrades to the accepted HTTPS URL. HTTPS or mismatched targets stay
/// unchanged.
pub(crate) fn retarget_pending_http_target(
    target_url: &mut String,
    accepted_https_url: &str,
) -> bool {
    if upgrade_http_to_https(target_url).as_deref() == Some(accepted_https_url) {
        *target_url = accepted_https_url.to_string();
        true
    } else {
        false
    }
}

/// Validate and normalize a Banking HTTPS upgrade target. Non-HTTPS or
/// unparseable targets are rejected.
pub(crate) fn normalize_banking_https_target(raw: &str) -> Option<String> {
    let parsed = url::Url::parse(raw.trim()).ok()?;
    (parsed.scheme() == "https").then(|| parsed.to_string())
}

/// True for a parseable HTTPS URL. Used to confirm committed Banking
/// navigations before resetting the consecutive-upgrade attempt count.
pub(crate) fn is_https_navigation_url(raw: &str) -> bool {
    url::Url::parse(raw.trim()).is_ok_and(|parsed| parsed.scheme() == "https")
}

/// Normalize a Banking browser-spawn target through the same fail-closed
/// classifier used for live navigations. Applies only to Banking spawns;
/// normal-workspace spawns never call this helper.
pub(crate) fn normalize_banking_spawn_url(raw: &str) -> Result<String, String> {
    match banking_navigation_action(true, true, Some(("GET", raw))) {
        BankingNavigationAction::Continue => {
            let trimmed = raw.trim();
            if trimmed.eq_ignore_ascii_case("about:blank") {
                return Ok("about:blank".to_string());
            }
            if let Some(inner) = strip_view_source_prefix(trimmed) {
                let parsed = url::Url::parse(inner).map_err(|_| {
                    "Banking blocked a malformed view-source navigation".to_string()
                })?;
                return Ok(format!("view-source:{parsed}"));
            }
            let parsed = url::Url::parse(trimmed)
                .map_err(|_| "Banking blocked a navigation with a malformed URL".to_string())?;
            Ok(parsed.to_string())
        }
        BankingNavigationAction::Upgrade(normalized) => Ok(normalized),
        BankingNavigationAction::Block(reason) => Err(reason),
    }
}

/// A Banking URL reduced to the only parts safe to emit in logs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BankingLogTarget {
    pub(crate) scheme: String,
    pub(crate) host: String,
}

impl BankingLogTarget {
    pub(crate) fn describe(&self) -> String {
        format!("scheme={} host={}", self.scheme, self.host)
    }
}

const SAFE_LOG_SCHEMES: &[&str] = &[
    "http",
    "https",
    "about",
    "chrome",
    "chrome-devtools",
    "devtools",
    "file",
    "data",
    "javascript",
    "mailto",
    "blob",
    "view-source",
    "ftp",
];

fn is_safe_log_scheme(scheme: &str) -> bool {
    SAFE_LOG_SCHEMES.contains(&scheme)
}

/// Reduce any URL to scheme and host only, omitting path, query, fragment,
/// port, and userinfo. Malformed or opaque credential-looking input yields at
/// most a known safe scheme token and an empty host; arbitrary tokens are never
/// echoed as a scheme.
pub(crate) fn redact_banking_url(raw: &str) -> BankingLogTarget {
    let trimmed = raw.trim();
    let candidate = strip_view_source_prefix(trimmed).unwrap_or(trimmed);
    if let Ok(parsed) = url::Url::parse(candidate) {
        let scheme = parsed.scheme().to_ascii_lowercase();
        let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
        if !host.is_empty() || is_safe_log_scheme(&scheme) {
            return BankingLogTarget { scheme, host };
        }
        return BankingLogTarget {
            scheme: "unknown".to_string(),
            host: String::new(),
        };
    }
    let scheme = trimmed
        .split_once(':')
        .map(|(prefix, _)| prefix.to_ascii_lowercase())
        .filter(|prefix| {
            prefix
                .as_bytes()
                .first()
                .is_some_and(|byte| byte.is_ascii_alphabetic())
                && prefix
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.'))
                && is_safe_log_scheme(prefix)
        })
        .unwrap_or_else(|| "unknown".to_string());
    BankingLogTarget {
        scheme,
        host: String::new(),
    }
}

pub(crate) fn banking_log_target(raw: &str) -> String {
    redact_banking_url(raw).describe()
}

pub(crate) fn log_banking_navigation_blocked(tab_id: u64, url: &str, reason: &str) {
    let target = redact_banking_url(url);
    tracing::warn!(
        "Banking connection blocked for tab {tab_id}: scheme={} host={} reason={reason}",
        target.scheme,
        target.host
    );
}

pub(crate) fn log_banking_navigation_upgraded(tab_id: u64, accepted_url: &str) {
    let target = redact_banking_url(accepted_url);
    tracing::info!(
        "Banking upgraded plain-HTTP navigation for tab {tab_id}: scheme={} host={} reason=plain-HTTP-to-HTTPS",
        target.scheme,
        target.host
    );
}

/// Lifecycle state of the dedicated Banking request context. Creation and
/// credential lock-down happen asynchronously on CEF's UI thread through
/// `BankRequestContextHandler`; browsers may spawn only in `Ready`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum BankContextState {
    Uninitialized,
    Pending {
        token: u64,
        since: Instant,
    },
    Ready,
    Failed {
        error: String,
        retry_at: Instant,
        attempts: u32,
    },
}

/// One active Banking cleanup job. The coordinator owns step/retry state; the
/// token isolates late CEF callbacks from older jobs.
pub(super) struct BankCleanupJob {
    pub(super) token: u64,
    pub(super) coordinator: BankCleanupCoordinator,
    pub(super) current_callback_token: Option<u64>,
}

pub(super) const BANK_TRACKING_STALE_TIMEOUT: Duration = Duration::from_secs(30);
/// Bound on how long pending browser close/create tracking entries may wait
/// for a CEF acknowledgement before being expired so cleanup cannot wedge.
pub(super) const BROWSER_LIFECYCLE_STALE_TIMEOUT: Duration = Duration::from_secs(30);

/// How long a Banking context may wait for `on_request_context_initialized`
/// before the attempt is failed and made retryable.
pub(super) const BANK_CONTEXT_INIT_TIMEOUT: Duration = Duration::from_secs(15);

// Completion callback shared by the CEF Banking cleanup operations that use
// `CefCompletionCallback`.
wrap_completion_callback! {
    struct BankCleanupCompletionCallback {
        token: u64,
        step: BankClearStep,
        event_sender: BrowserEventSender,
    }

    impl CompletionCallback {
        fn on_complete(&self) {
            let _ = self.event_sender.send(BrowserEvent::BankCleanupProgress {
                token: self.token,
                step: self.step,
                success: true,
                error: String::new(),
            });
        }
    }
}

// Completion callback for `CookieManager::delete_cookies`. CEF reports a
// negative deleted count on failure.
wrap_delete_cookies_callback! {
    struct BankDeleteCookiesCompletion {
        token: u64,
        step: BankClearStep,
        event_sender: BrowserEventSender,
    }

    impl DeleteCookiesCallback {
        fn on_complete(&self, num_deleted: i32) {
            let (success, error) = if num_deleted < 0 {
                (
                    false,
                    format!("delete_cookies reported failure ({num_deleted})"),
                )
            } else {
                (true, String::new())
            };
            let _ = self.event_sender.send(BrowserEvent::BankCleanupProgress {
                token: self.token,
                step: self.step,
                success,
                error,
            });
        }
    }
}

/// Production Banking cleanup backend. It owns the dedicated on-disk CEF
/// request context until cleanup callbacks complete, then drops it before the
/// cache directory is removed.
struct CefBankClearBackend {
    context: Option<cef::RequestContext>,
    event_sender: BrowserEventSender,
}

impl CefBankClearBackend {
    fn new(context: cef::RequestContext, event_sender: BrowserEventSender) -> Self {
        Self {
            context: Some(context),
            event_sender,
        }
    }

    fn cookie_manager(context: &cef::RequestContext) -> Result<CookieManager, String> {
        context
            .cookie_manager(None)
            .ok_or_else(|| "missing cookie manager".to_string())
    }
}

impl BankClearBackend for CefBankClearBackend {
    fn start_step(&mut self, step: BankClearStep, token: u64) -> Result<(), String> {
        let Some(context) = self.context.as_ref() else {
            return Err("Banking request context unavailable".to_string());
        };
        match step {
            BankClearStep::CloseAllConnections => {
                let mut callback =
                    BankCleanupCompletionCallback::new(token, step, self.event_sender.clone());
                context.close_all_connections(Some(&mut callback));
                Ok(())
            }
            BankClearStep::ClearHttpCache => {
                let mut callback =
                    BankCleanupCompletionCallback::new(token, step, self.event_sender.clone());
                context.clear_http_cache(Some(&mut callback));
                Ok(())
            }
            BankClearStep::ClearHttpAuthCredentials => {
                let mut callback =
                    BankCleanupCompletionCallback::new(token, step, self.event_sender.clone());
                context.clear_http_auth_credentials(Some(&mut callback));
                Ok(())
            }
            BankClearStep::ClearCertificateExceptions => {
                let mut callback =
                    BankCleanupCompletionCallback::new(token, step, self.event_sender.clone());
                context.clear_certificate_exceptions(Some(&mut callback));
                Ok(())
            }
            BankClearStep::DeleteCookies => {
                let manager = Self::cookie_manager(context)?;
                let mut callback =
                    BankDeleteCookiesCompletion::new(token, step, self.event_sender.clone());
                if manager.delete_cookies(None, None, Some(&mut callback)) == 0 {
                    Err("delete_cookies could not be scheduled".to_string())
                } else {
                    Ok(())
                }
            }
            BankClearStep::FlushStore => {
                let manager = Self::cookie_manager(context)?;
                let mut callback =
                    BankCleanupCompletionCallback::new(token, step, self.event_sender.clone());
                if manager.flush_store(Some(&mut callback)) == 0 {
                    Err("flush_store could not be scheduled".to_string())
                } else {
                    Ok(())
                }
            }
            BankClearStep::RemoveCacheDir => {
                Err("RemoveCacheDir is a local step, not a CEF callback".to_string())
            }
        }
    }

    fn release(&mut self) {
        self.context = None;
    }
}

impl TabManager {
    pub(super) fn create_bank_context(
        &mut self,
        now: Instant,
    ) -> Result<(), workspace_context::WorkspaceContextError> {
        if let Some(error) = self.workspace_cache_hygiene_failure.clone() {
            return Err(workspace_context::WorkspaceContextError::CreateContext {
                bucket: ContextBucket::Bank,
                reason: format!(
                    "workspace cache hygiene failed at startup; refusing Banking profile: {error}"
                ),
            });
        }
        if let Some(error) = self.bank_startup_failure.clone() {
            return Err(workspace_context::WorkspaceContextError::CreateContext {
                bucket: ContextBucket::Bank,
                reason: error,
            });
        }
        let root = self.workspace_cache_root.clone();
        let spec = workspace_context::resolve_context_spec(&root, ContextBucket::Bank)?;
        self.workspace_contexts.remove(ContextBucket::Bank);
        self.bank_context_token = self.bank_context_token.wrapping_add(1);
        let token = self.bank_context_token;
        let mut handler =
            client::create_bank_request_context_handler(token, self.event_sender.clone());
        let context = Self::create_cef_request_context(&spec, Some(&mut handler))?;
        self.workspace_contexts.insert(ContextBucket::Bank, context);
        self.bank_context_state = BankContextState::Pending { token, since: now };
        tracing::info!("Requested Banking request context {token} initialization");
        Ok(())
    }

    pub(super) fn record_bank_context_failure(&mut self, message: String, now: Instant) {
        self.workspace_contexts.remove(ContextBucket::Bank);
        if let Err(error) = workspace_context::remove_bank_cache_dir(&self.workspace_cache_root) {
            tracing::warn!("Could not clear Banking cache after initialization failure: {error}");
        }
        self.bank_context_failures = self.bank_context_failures.saturating_add(1);
        let delay = bank_clear_retry_delay(self.bank_context_failures);
        self.bank_context_state = BankContextState::Failed {
            error: message.clone(),
            retry_at: now + delay,
            attempts: self.bank_context_failures,
        };
        tracing::error!("Banking context initialization failed: {message}; retrying in {delay:?}");
        if !self.bank_context_failure_toasted {
            self.bank_context_failure_toasted = true;
            self.queue_bank_toast(ToastKind::Error, "Banking unavailable", message);
        }
    }

    /// Acquire the initialized Banking context for a spawn. `Ok(None)` means
    /// initialization is pending or waiting for retry; the spawn stays queued
    /// and retryable while never exposing an unguarded browser.
    pub(super) fn acquire_bank_context(
        &mut self,
        now: Instant,
    ) -> Result<Option<cef::RequestContext>, String> {
        if let Some(error) = self
            .workspace_cache_hygiene_failure
            .clone()
            .filter(|_| self.workspace_cache_hygiene_blocks_bucket(ContextBucket::Bank))
        {
            return Err(format!(
                "workspace cache hygiene failed; refusing Banking context: {error}"
            ));
        }
        if let Some(error) = self.bank_startup_failure.clone() {
            return Err(format!(
                "Banking startup purge/report failed; refusing Banking context: {error}"
            ));
        }
        if self.bank_cleanup.is_some() {
            return Ok(None);
        }
        match self.bank_context_state.clone() {
            BankContextState::Ready => match self.workspace_contexts.get(ContextBucket::Bank) {
                Some(context) => Ok(Some(context)),
                None => {
                    self.record_bank_context_failure(
                        "Banking request context disappeared after initialization".to_string(),
                        now,
                    );
                    Ok(None)
                }
            },
            BankContextState::Pending { token, since } => {
                if now.saturating_duration_since(since) >= BANK_CONTEXT_INIT_TIMEOUT {
                    self.record_bank_context_failure(
                        format!(
                            "timed out waiting for Banking request context {token} to initialize"
                        ),
                        now,
                    );
                }
                Ok(None)
            }
            BankContextState::Failed { retry_at, .. } if now < retry_at => Ok(None),
            BankContextState::Uninitialized | BankContextState::Failed { .. } => {
                match self.create_bank_context(now) {
                    Ok(()) => Ok(None),
                    Err(error) => {
                        self.record_bank_context_failure(error.to_string(), now);
                        Ok(None)
                    }
                }
            }
        }
    }

    pub(super) fn start_deferred_bank_cleanup_if_ready(&mut self, now: Instant) {
        if self.bank_cleanup_requested
            && !matches!(self.bank_context_state, BankContextState::Pending { .. })
        {
            self.bank_cleanup_requested = false;
            self.start_bank_cleanup(now);
        }
    }

    pub(super) fn advance_bank_context(&mut self, now: Instant) {
        if let BankContextState::Pending { token, since } = self.bank_context_state {
            if now.saturating_duration_since(since) >= BANK_CONTEXT_INIT_TIMEOUT {
                self.record_bank_context_failure(
                    format!("timed out waiting for Banking request context {token} to initialize"),
                    now,
                );
            }
        }
        self.discard_orphaned_bank_context();
        self.start_deferred_bank_cleanup_if_ready(now);
    }

    /// Expire tracking records whose CEF creation/close callback was lost so a
    /// single dropped callback cannot permanently wedge workspace/Banking
    /// cleanup or leave an active tab browserless forever.
    pub(super) fn expire_orphaned_bank_tracking(&mut self, now: Instant) {
        // Pending closes (including id-less/stale close acknowledgements) bound
        // their accounting so they cannot leak or block isolated cleanup.
        let stale_closes: Vec<i32> = self
            .pending_browser_closes
            .iter()
            .filter(|(_, since)| {
                now.saturating_duration_since(**since) >= BROWSER_LIFECYCLE_STALE_TIMEOUT
            })
            .map(|(browser_id, _)| *browser_id)
            .collect();
        for browser_id in stale_closes {
            self.pending_browser_closes.remove(&browser_id);
            self.pending_browser_close_buckets.remove(&browser_id);
            tracing::error!(
                "Expiring stale pending browser close tracking for browser {browser_id}"
            );
        }

        // Every bucket's pending create carries a timestamp and expires boundedly.
        let stale_creates: Vec<(u64, PendingBrowserCreate)> = self
            .pending_browser_create_info
            .iter()
            .filter(|(_, create)| {
                now.saturating_duration_since(create.since) >= BROWSER_LIFECYCLE_STALE_TIMEOUT
            })
            .map(|(generation, create)| (*generation, *create))
            .collect();
        for (generation, pending) in stale_creates {
            if self
                .pending_browser_create_info
                .remove(&generation)
                .is_none()
            {
                continue;
            }
            self.pending_browser_creates = self.pending_browser_creates.saturating_sub(1);
            if pending.bucket == ContextBucket::Bank {
                self.bank_pending_creates = self.bank_pending_creates.saturating_sub(1);
                if !self.pending_browser_create_info.values().any(|create| {
                    create.tab_id == pending.tab_id && create.bucket == ContextBucket::Bank
                }) {
                    self.bank_spawn_tabs.remove(&pending.tab_id);
                }
            }
            tracing::error!(
                "Expiring orphaned browser creation {generation} for tab {} (bucket {})",
                pending.tab_id,
                pending.bucket
            );
            if self.tab_active_spawn_generation.get(&pending.tab_id) == Some(&generation) {
                self.tab_active_spawn_generation.remove(&pending.tab_id);
                if self.tab_context_buckets.get(&pending.tab_id) == Some(&pending.bucket) {
                    self.tab_context_buckets.remove(&pending.tab_id);
                }
                self.pending_navigation_checks.remove(&pending.tab_id);
                self.requeue_active_tab_if_wanted(pending.tab_id);
            }
        }

        let stale_devtools: Vec<u64> = self
            .bank_pending_devtools_creates
            .iter()
            .filter(|(_, since)| {
                now.saturating_duration_since(**since) >= BANK_TRACKING_STALE_TIMEOUT
            })
            .map(|(tab_id, _)| *tab_id)
            .collect();
        for tab_id in stale_devtools {
            if self.bank_pending_devtools_creates.remove(&tab_id).is_some() {
                tracing::error!(
                    "Expiring orphaned Banking DevTools creation tracking for tab {tab_id}"
                );
            }
        }
        let stale_live: Vec<i32> =
            self.bank_live_browsers
                .iter()
                .copied()
                .filter(|browser_id| {
                    let too_old = self
                        .bank_tracking_since
                        .get(browser_id)
                        .is_some_and(|since| {
                            now.saturating_duration_since(*since) >= BANK_TRACKING_STALE_TIMEOUT
                        });
                    if !too_old {
                        return false;
                    }
                    let main_live = self.bank_main_browsers.iter().any(|(tab_id, id)| {
                        *id == *browser_id
                            && self.tabs.iter().any(|tab| {
                                tab.id == *tab_id
                                    && tab
                                        .browser
                                        .as_ref()
                                        .is_some_and(|browser| browser.identifier() == *browser_id)
                            })
                    });
                    let devtools_live = self.bank_devtools_browsers.iter().any(|(tab_id, ids)| {
                        ids.contains(browser_id)
                            && self.tabs.iter().any(|tab| {
                                tab.id == *tab_id
                                    && (tab.devtools.windowed
                                        || tab.devtools.docked_browser.as_ref().is_some_and(
                                            |browser| browser.identifier() == *browser_id,
                                        ))
                            })
                    });
                    !main_live && !devtools_live
                })
                .collect();
        for browser_id in stale_live {
            self.bank_live_browsers.remove(&browser_id);
            self.bank_tracking_since.remove(&browser_id);
            self.bank_main_browsers.retain(|_, id| *id != browser_id);
            for ids in self.bank_devtools_browsers.values_mut() {
                ids.remove(&browser_id);
            }
            self.bank_devtools_browsers.retain(|_, ids| !ids.is_empty());
            tracing::error!(
                "Expiring orphaned Banking live-browser tracking for browser {browser_id}"
            );
        }
        // Expire stale display-capture acknowledgements and authorizations.
        self.pending_display_media_acks
            .retain(|_, ack| ack.expires_at > now);
        self.desktop_capture_authorizations
            .retain(|_, authorization| authorization.expires_at > now);
    }

    pub(super) fn handle_bank_context_initialized(
        &mut self,
        token: u64,
        ready: bool,
        error: String,
        now: Instant,
    ) {
        let current = matches!(
            self.bank_context_state,
            BankContextState::Pending { token: current, .. } if current == token
        );
        if !current {
            tracing::info!("Ignoring stale Banking context initialization {token}");
            return;
        }
        if ready {
            self.bank_context_state = BankContextState::Ready;
            self.bank_context_failures = 0;
            self.bank_context_failure_toasted = false;
            tracing::info!("Banking request context {token} initialized with credential lock-down");
        } else {
            let message = if error.trim().is_empty() {
                "required credential preferences could not be applied".to_string()
            } else {
                error
            };
            self.record_bank_context_failure(message, now);
        }
        self.start_deferred_bank_cleanup_if_ready(now);
    }

    pub(super) fn bank_context_ready(&self) -> bool {
        self.bank_cleanup.is_none()
            && self.bank_startup_failure.is_none()
            && self.bank_context_state == BankContextState::Ready
            && self.workspace_contexts.get(ContextBucket::Bank).is_some()
    }

    pub(super) fn bank_has_active_session(&self) -> bool {
        self.tabs
            .iter()
            .any(|tab| Self::is_bank_workspace(tab.workspace_id))
            || !self.bank_main_browsers.is_empty()
            || !self.bank_devtools_browsers.is_empty()
            || self
                .pending_browser_spawns
                .iter()
                .any(|(tab_id, _, _)| self.bank_tab_ids.contains(tab_id))
            || self.bank_pending_creates > 0
    }

    pub(super) fn track_bank_main_browser(&mut self, tab_id: u64, browser_id: i32) {
        self.bank_live_browsers.insert(browser_id);
        self.bank_tracking_since
            .entry(browser_id)
            .or_insert_with(Instant::now);
        self.bank_main_browsers.insert(tab_id, browser_id);
    }

    pub(super) fn untrack_bank_main_browser(&mut self, tab_id: u64, browser_id: Option<i32>) {
        let tracked = match browser_id {
            Some(id) => self
                .bank_main_browsers
                .get(&tab_id)
                .copied()
                .filter(|tracked| *tracked == id),
            None => self.bank_main_browsers.get(&tab_id).copied(),
        };
        if let Some(id) = tracked {
            self.bank_main_browsers.remove(&tab_id);
            self.bank_live_browsers.remove(&id);
            self.bank_tracking_since.remove(&id);
        }
        self.bank_spawn_tabs.remove(&tab_id);
    }

    pub(super) fn track_bank_devtools_browser(&mut self, tab_id: u64, browser_id: i32) {
        self.bank_live_browsers.insert(browser_id);
        self.bank_tracking_since
            .entry(browser_id)
            .or_insert_with(Instant::now);
        self.bank_devtools_browsers
            .entry(tab_id)
            .or_default()
            .insert(browser_id);
    }

    pub(super) fn untrack_bank_devtools_browser(&mut self, tab_id: u64, browser_id: Option<i32>) {
        match browser_id {
            Some(id) => {
                let mut remove_entry = false;
                if let Some(tracked) = self.bank_devtools_browsers.get_mut(&tab_id) {
                    if tracked.remove(&id) {
                        self.bank_live_browsers.remove(&id);
                        self.bank_tracking_since.remove(&id);
                    }
                    remove_entry = tracked.is_empty();
                }
                if remove_entry {
                    self.bank_devtools_browsers.remove(&tab_id);
                }
            }
            None => {
                if let Some(tracked) = self.bank_devtools_browsers.remove(&tab_id) {
                    for id in tracked {
                        self.bank_live_browsers.remove(&id);
                        self.bank_tracking_since.remove(&id);
                    }
                }
            }
        }
    }

    pub(super) fn discard_orphaned_bank_context(&mut self) {
        if matches!(
            self.bank_context_state,
            BankContextState::Pending { .. } | BankContextState::Ready
        ) && !self.bank_has_active_session()
            && self.bank_cleanup.is_none()
            && !self.bank_cleanup_requested
        {
            tracing::info!("Discarding orphaned Banking request context");
            self.workspace_contexts.remove(ContextBucket::Bank);
            self.bank_context_state = BankContextState::Uninitialized;
        }
    }

    /// Cancel and finalize every Banking download before Banking cleanup or
    /// shutdown can wait on resource release. Banking rows remain memory-only.
    pub(super) fn cancel_bank_downloads_for_cleanup(&mut self) {
        let mut ids: Vec<u32> = self
            .parallel_downloads
            .iter()
            .filter(|(id, runtime)| {
                self.is_bank_download_id(**id) || self.is_bank_tab(runtime.tab_id)
            })
            .map(|(id, _)| *id)
            .collect();
        for info in &self.downloads {
            if self.is_bank_download(info) && !ids.contains(&info.id) {
                ids.push(info.id);
            }
        }
        let mut cleanup_paths: Vec<PathBuf> = Vec::new();
        for download_id in ids {
            self.bank_download_ids.insert(download_id);
            // Per-job cancellation is checked by the scan worker around
            // hook/finalize; canceled Banking jobs remove both paths themselves.
            if let Some(pending) = self.pending_download_scans.remove(&download_id) {
                pending
                    .cancel_token
                    .store(true, std::sync::atomic::Ordering::SeqCst);
                cleanup_paths.push(pending.quarantine_path);
                cleanup_paths.push(pending.final_path);
            }
            if let Some(target) = self.download_targets.remove(&download_id) {
                cleanup_paths.push(target.quarantine_path);
                cleanup_paths.push(target.final_path);
            }
            if let Some(path) = self.finalizing_paths.remove(&download_id) {
                cleanup_paths.push(path);
            }
            self.cancel_native_requests(download_id);
            self.download_writer.cancel(download_id);
            self.parallel_downloads.remove(&download_id);
            self.finalizing_downloads.remove(&download_id);
            if let Some(callback) = self.download_callbacks.remove(&download_id) {
                callback.cancel();
            }
            self.superseded_cef_downloads.insert(download_id);
            if let Some(info) = self
                .downloads
                .iter_mut()
                .find(|info| info.id == download_id)
            {
                for raw in [&info.full_path, &info.temp_path] {
                    let trimmed = raw.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let path = PathBuf::from(trimmed);
                    if path.is_absolute() {
                        cleanup_paths.push(path);
                    }
                }
                if !info.is_finished() {
                    info.state = DownloadState::Canceled;
                    info.current_speed = 0;
                    info.updated_at = Self::now_unix_secs();
                }
            }
            self.download_save_as.remove(&download_id);
            self.blocked_cef_download_paths.remove(&download_id);
            self.forget_download_context(download_id);
        }
        cleanup_paths.sort();
        cleanup_paths.dedup();
        // All file removals stay off the winit/UI thread.
        self.download_scan_worker.cleanup_paths(cleanup_paths);
    }

    /// True while any live Banking browser, DevTools browser, pending creation,
    /// queued spawn, or in-flight Banking download can still reference the
    /// Banking bucket. The check is scoped to the Bank bucket so unrelated
    /// workspaces never block or endanger Banking cleanup.
    pub(super) fn bank_context_in_use(&self) -> bool {
        if self.bank_pending_creates > 0
            || !self.bank_live_browsers.is_empty()
            || !self.bank_pending_devtools_creates.is_empty()
        {
            return true;
        }
        if !self.bank_main_browsers.is_empty() || !self.bank_devtools_browsers.is_empty() {
            return true;
        }
        if self
            .tab_context_buckets
            .values()
            .any(|bucket| *bucket == ContextBucket::Bank)
        {
            return true;
        }
        if self
            .pending_browser_close_buckets
            .values()
            .any(|bucket| *bucket == ContextBucket::Bank)
        {
            return true;
        }
        if self
            .pending_browser_create_info
            .values()
            .any(|create| create.bucket == ContextBucket::Bank)
        {
            return true;
        }
        if self.pending_browser_spawns.iter().any(|(tab_id, _, _)| {
            self.bank_spawn_tabs.contains(tab_id)
                || self.bank_tab_ids.contains(tab_id)
                || self
                    .tabs
                    .iter()
                    .any(|tab| tab.id == *tab_id && Self::is_bank_workspace(tab.workspace_id))
        }) {
            return true;
        }
        if self
            .parallel_downloads
            .keys()
            .any(|id| self.is_bank_download_id(*id))
        {
            return true;
        }
        if self
            .downloads
            .iter()
            .any(|info| !info.is_finished() && self.is_bank_download(info))
        {
            return true;
        }
        self.tabs.iter().any(|tab| {
            Self::is_bank_workspace(tab.workspace_id)
                && (tab.browser.is_some() || tab.devtools.docked_browser.is_some())
        })
    }

    pub(super) fn queue_bank_toast(
        &mut self,
        kind: ToastKind,
        title: impl Into<String>,
        message: impl Into<String>,
    ) {
        let title = title.into();
        let message = message.into();
        if self
            .bank_toasts
            .iter()
            .any(|(queued_kind, queued_title, queued_message)| {
                *queued_kind == kind && *queued_title == title && *queued_message == message
            })
        {
            return;
        }
        self.bank_toasts.push_back((kind, title, message));
    }

    /// Consume native Banking cleanup/availability toasts for the shell.
    pub fn consume_bank_toasts(&mut self) -> Vec<(ToastKind, String, String)> {
        self.bank_toasts.drain(..).collect()
    }

    pub(super) fn report_bank_cleanup_failure(
        &mut self,
        token: u64,
        step: BankClearStep,
        error: String,
        delay: Duration,
    ) {
        tracing::error!(
            "Banking cleanup {token} failed at {}: {error}; retrying in {delay:?}",
            step.label()
        );
        let message = format!("{} failed: {error}", step.label());
        let _ = self
            .event_sender
            .send(BrowserEvent::BankCleanupFailure { token, message });
    }

    pub(super) fn begin_bank_cleanup_job(
        &mut self,
        now: Instant,
        include_context_steps: bool,
        backend: Option<Box<dyn BankClearBackend>>,
    ) {
        if self.bank_cleanup.is_some() {
            return;
        }
        self.bank_cleanup_failure_toast_sent = false;
        self.bank_clear_token = self.bank_clear_token.wrapping_add(1);
        let token = self.bank_clear_token;
        self.bank_clear_backend = backend;
        let coordinator = BankCleanupCoordinator::new(include_context_steps);
        if include_context_steps && self.bank_clear_backend.is_none() {
            tracing::error!(
                "Banking cleanup {token} requires a backend but none is available; failing closed"
            );
            self.bank_clear_backend = None;
        }
        self.bank_cleanup = Some(BankCleanupJob {
            token,
            coordinator,
            current_callback_token: None,
        });
        tracing::info!("Started Banking cleanup {token} (context_steps={include_context_steps})");
        let _ = self.advance_bank_cleanup(now);
    }

    /// Start asynchronous cleanup of the dedicated Banking context and cache
    /// directory. Safe to call from close-last-tab or shutdown paths.
    pub(super) fn start_bank_cleanup(&mut self, now: Instant) {
        self.cancel_bank_downloads_for_cleanup();
        if self.bank_cleanup.is_some() {
            return;
        }
        if matches!(self.bank_context_state, BankContextState::Pending { .. }) {
            // CEF has not finished initializing/lock-down yet; starting clear
            // callbacks now could run against an uninitialized context.
            self.bank_cleanup_requested = true;
            tracing::info!(
                "Deferring Banking cleanup until request context initialization completes"
            );
            return;
        }
        self.bank_cleanup_requested = false;
        self.bank_context_state = BankContextState::Uninitialized;
        let context = self.workspace_contexts.remove(ContextBucket::Bank);
        let backend: Option<Box<dyn BankClearBackend>> = match self.bank_clear_backend.take() {
            Some(existing) => Some(existing),
            None => context.map(|context| {
                Box::new(CefBankClearBackend::new(context, self.event_sender.clone()))
                    as Box<dyn BankClearBackend>
            }),
        };
        let include_context_steps = backend.is_some();
        self.begin_bank_cleanup_job(now, include_context_steps, backend);
    }

    pub(super) fn finish_bank_cleanup_success(&mut self, token: u64) {
        if !self
            .bank_cleanup
            .as_ref()
            .is_some_and(|job| job.token == token)
        {
            return;
        }
        self.bank_cleanup = None;
        if let Some(mut backend) = self.bank_clear_backend.take() {
            backend.release();
        }
        self.bank_cleanup_failure_toast_sent = false;
        self.bank_context_failures = 0;
        self.bank_context_failure_toasted = false;
        tracing::info!("Banking cleanup {token} completed; Banking cache removed");
        let _ = self
            .event_sender
            .send(BrowserEvent::BankCleanupComplete { token });
    }

    /// Drive the Banking cleanup state machine from the UI thread. Called
    /// after event draining and from watchdog ticks; also runs during shutdown.
    pub(super) fn advance_bank_cleanup(&mut self, now: Instant) -> bool {
        let mut changed = false;
        loop {
            let Some(job) = self.bank_cleanup.as_ref() else {
                break;
            };
            if job.coordinator.is_complete() {
                let token = job.token;
                self.finish_bank_cleanup_success(token);
                changed = true;
                continue;
            }
            let expired = self.bank_cleanup.as_mut().and_then(|job| {
                let expired = job
                    .coordinator
                    .expire_awaiting(now, workspace_context::BANK_CLEAR_STEP_TIMEOUT);
                if expired.is_some() {
                    job.current_callback_token = None;
                }
                expired
            });
            if let Some((step, delay, error)) = expired {
                let token = self.bank_cleanup.as_ref().map_or(0, |job| job.token);
                self.report_bank_cleanup_failure(token, step, error, delay);
                changed = true;
                break;
            }
            let awaiting = self
                .bank_cleanup
                .as_ref()
                .is_some_and(|job| job.coordinator.is_awaiting());
            if !awaiting && self.bank_context_in_use() {
                // Defer even the first CEF cleanup step until every Bank
                // browser/DevTools browser/spawn/download has released its
                // reference to the dedicated context.
                break;
            }
            let Some(job) = self.bank_cleanup.as_mut() else {
                break;
            };
            let Some(step) = job.coordinator.take_ready_step(now) else {
                break;
            };
            let token = job.token;
            changed = true;
            if step.is_cef_step() {
                self.bank_clear_token = self.bank_clear_token.wrapping_add(1);
                let callback_token = self.bank_clear_token;
                if let Some(job) = self.bank_cleanup.as_mut() {
                    job.current_callback_token = Some(callback_token);
                }
                let result = match self.bank_clear_backend.as_mut() {
                    Some(backend) => backend.start_step(step, callback_token),
                    None => Err("Banking cleanup backend unavailable".to_string()),
                };
                if let Err(error) = result {
                    if let Some(job) = self.bank_cleanup.as_mut() {
                        job.current_callback_token = None;
                    }
                    let delay = self
                        .bank_cleanup
                        .as_mut()
                        .and_then(|job| job.coordinator.on_step_failure(step, error.clone(), now))
                        .unwrap_or(workspace_context::BANK_CLEAR_RETRY_BASE);
                    self.report_bank_cleanup_failure(token, step, error, delay);
                }
                break;
            }
            if let Some(backend) = self.bank_clear_backend.as_mut() {
                backend.release();
            }
            match workspace_context::remove_bank_cache_dir(&self.workspace_cache_root) {
                Ok(()) => {
                    let completed = self
                        .bank_cleanup
                        .as_mut()
                        .is_some_and(|job| job.coordinator.on_step_success(step, now));
                    if completed {
                        self.finish_bank_cleanup_success(token);
                    }
                    continue;
                }
                Err(error) => {
                    let message = error.to_string();
                    let delay = self
                        .bank_cleanup
                        .as_mut()
                        .and_then(|job| job.coordinator.on_step_failure(step, message.clone(), now))
                        .unwrap_or(workspace_context::BANK_CLEAR_RETRY_BASE);
                    self.report_bank_cleanup_failure(token, step, message, delay);
                    break;
                }
            }
        }
        changed
    }

    /// True while a Banking cleanup job (including retry/backoff) has not
    /// completed or been reported as an exit failure.
    pub fn bank_cleanup_pending(&self) -> bool {
        self.bank_cleanup.is_some() || self.bank_cleanup_requested
    }

    /// Called at the bounded end of shutdown when Banking cleanup did not
    /// finish. Persists a failure report for the next launch and keeps the
    /// residue fail-closed so the shell exits nonzero.
    pub fn fail_incomplete_bank_cleanup_on_exit(&mut self) -> Option<String> {
        if self.bank_cleanup_requested && self.bank_cleanup.is_none() {
            let message =
                "Banking cleanup did not complete before exit at pending context initialization"
                    .to_string();
            tracing::error!("{message}");
            match workspace_context::persist_bank_failure_report(
                &self.workspace_cache_root,
                &message,
            ) {
                Ok(()) => {
                    tracing::error!("Persisted Banking cleanup failure report for next launch")
                }
                Err(error) => {
                    tracing::error!("Could not persist Banking cleanup failure report: {error}")
                }
            }
            self.bank_cleanup_requested = false;
            self.bank_context_state = BankContextState::Uninitialized;
            self.bank_exit_failure = Some(message.clone());
            return Some(message);
        }
        let job = self.bank_cleanup.as_ref()?;
        let step = job.coordinator.current_step();
        let last_error = job.coordinator.last_error().map(str::to_string);
        let message = match (step, last_error) {
            (Some(step), Some(error)) => format!(
                "Banking cleanup did not complete before exit at {}: {error}",
                step.label()
            ),
            (Some(step), None) => format!(
                "Banking cleanup did not complete before exit at {}",
                step.label()
            ),
            (None, Some(error)) => {
                format!("Banking cleanup did not complete before exit: {error}")
            }
            (None, None) => "Banking cleanup did not complete before exit".to_string(),
        };
        tracing::error!("{message}");
        match workspace_context::persist_bank_failure_report(&self.workspace_cache_root, &message) {
            Ok(()) => tracing::error!("Persisted Banking cleanup failure report for next launch"),
            Err(error) => {
                tracing::error!("Could not persist Banking cleanup failure report: {error}")
            }
        }
        if let Some(mut backend) = self.bank_clear_backend.take() {
            backend.release();
        }
        self.bank_cleanup = None;
        self.bank_cleanup_requested = false;
        self.bank_context_state = BankContextState::Uninitialized;
        self.bank_exit_failure = Some(message.clone());
        Some(message)
    }

    pub fn bank_exit_failure(&self) -> Option<&str> {
        self.bank_exit_failure.as_deref()
    }

    pub(super) fn ensure_bank_workspace(&mut self) {
        if !self
            .workspaces
            .iter()
            .any(|workspace| Self::is_bank_workspace(workspace.id))
        {
            self.workspaces.push(Workspace::bank_workspace());
            self.regroup_tabs();
        }
    }

    /// Remove the Banking workspace metadata when its last tab closes and
    /// start asynchronous cleanup of its dedicated context/cache directory.
    pub(super) fn cleanup_bank_workspace_if_empty(&mut self, workspace_id: u64) -> bool {
        if !Self::is_bank_workspace(workspace_id)
            || self
                .tabs
                .iter()
                .any(|tab| Self::is_bank_workspace(tab.workspace_id))
        {
            return false;
        }
        self.workspaces
            .retain(|workspace| !Self::is_bank_workspace(workspace.id));
        self.bank_site_permissions.clear();
        self.banking_https_attempts.clear();
        self.banking_certificate_error_toast_tabs.clear();
        self.active_tab_by_workspace.remove(&Workspace::BANK_ID);
        self.recently_closed
            .retain(|closed| !Self::is_bank_workspace(closed.workspace_id));
        if Self::is_bank_workspace(self.active_workspace_id) {
            self.active_workspace_id = self.normal_workspace_fallback();
        }
        self.start_bank_cleanup(Instant::now());
        true
    }

    /// Open the built-in Banking workspace from the workspace dropdown or
    /// command palette. Like Incognito it is ephemeral; unlike Incognito its
    /// dedicated on-disk context is cleared asynchronously when the last tab
    /// closes or on exit.
    pub fn new_banking_workspace(&mut self) {
        if let Some(error) = self
            .workspace_cache_hygiene_failure
            .clone()
            .or_else(|| self.bank_startup_failure.clone())
        {
            tracing::error!("Refusing to open Banking: {error}");
            self.queue_bank_toast(ToastKind::Error, "Banking unavailable", error);
            return;
        }
        if self.bank_cleanup_pending() {
            let message =
                "Banking cleanup is still pending; try again after cleanup completes".to_string();
            tracing::warn!("Refusing to open Banking: {message}");
            self.queue_bank_toast(ToastKind::Error, "Banking unavailable", message);
            return;
        }
        self.ensure_bank_workspace();
        if Workspace::is_bank_id(self.active_workspace_id) {
            tracing::info!("Opening another tab in the Banking workspace");
            self.create_tab(None, true);
            return;
        }
        tracing::info!("Opening Banking workspace with dedicated isolated request context");
        self.switch_workspace(Workspace::BANK_ID);
    }
}

#[cfg(test)]
mod tests;
