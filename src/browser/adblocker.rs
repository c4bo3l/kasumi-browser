//! Ad and tracker blocking engine powered by Brave's native `adblock-rust`.
//!
//! Evaluates network requests in CEF's `ResourceRequestHandler::on_before_resource_load`
//! on `TID_IO` and cancels matches before scripts/media are downloaded.

#![allow(dead_code)]

use std::io::Read;
use std::path::{Path, PathBuf};

use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crate::browser::client::new_tab_disposition;
use crate::browser::hibernation::banking;
use crate::events::{BrowserEvent, BrowserEventSender, ReputationCheckCallback};
use adblock::lists::{FilterSet, ParseOptions};
use adblock::request::Request;
use adblock::Engine;
use cef::*;

/// Built-in fallback starter rules covering prominent ad networks and telemetry
const STARTER_RULES: &[&str] = &[
    "||doubleclick.net^",
    "||googlesyndication.com^",
    "||google-analytics.com^",
    "||adservice.google.com^",
    "||facebook.com/tr^",
    "||adnxs.com^",
    "||criteo.com^",
    "||criteo.net^",
    "||taboola.com^",
    "||outbrain.com^",
    "||amazon-adsystem.com^",
    "||scorecardresearch.com^",
    "||quantserve.com^",
    "||popads.net^",
    "||propellerads.com^",
    "||rubiconproject.com^",
    "||pubmatic.com^",
    "||openx.net^",
    "||adroll.com^",
    "||casalemedia.com^",
    "||moatads.com^",
    "||advertising.com^",
];

/// Maximum size of an optional filter list loaded from disk.
const MAX_FILTER_LIST_BYTES: u64 = 16 * 1024 * 1024;

/// Compile-time SHA-256 pins for the repository's shipped filter lists. The
/// build script derives these from checked-in assets, so runtime files found
/// beside the executable must match the exact lists the binary was built with.
fn expected_filter_list_hash(name: &str) -> &'static str {
    match name {
        "easylist.txt" => env!("KASUMI_EASYLIST_SHA256"),
        "easyprivacy.txt" => env!("KASUMI_EASYPRIVACY_SHA256"),
        _ => "",
    }
}

/// Lock-free UI-thread -> CEF IO-thread top-level URL snapshot.
///
/// Readers (CEF IO thread) increment `readers` with `SeqCst` before loading
/// and cloning the current pointer, then decrement with `Release` after the
/// clone completes. The writer (browser UI thread) swaps in a new pointer,
/// pushes the old pointer onto a writer-only retired list, and frees retired
/// allocations only when `readers` is zero on a later `store` or on `Drop`.
/// There is no UI-thread wait loop and retired strings stay valid for every
/// concurrent reader.
pub struct FirstPartyUrl {
    current: AtomicPtr<String>,
    readers: AtomicUsize,
    retired: Mutex<Vec<*mut String>>,
    #[cfg(test)]
    freed_allocations: Arc<std::sync::atomic::AtomicUsize>,
}

// SAFETY: `current` and every retired allocation point at immutable Strings.
// The writer swaps `current` and mutates `retired`; readers only touch
// `readers` and read `current` under the deferred-free protocol above.
unsafe impl Send for FirstPartyUrl {}
unsafe impl Sync for FirstPartyUrl {}

impl FirstPartyUrl {
    pub fn new(url: &str) -> Arc<Self> {
        let ptr = Box::into_raw(Box::new(url.to_string()));
        Arc::new(Self {
            current: AtomicPtr::new(ptr),
            readers: AtomicUsize::new(0),
            retired: Mutex::new(Vec::new()),
            #[cfg(test)]
            freed_allocations: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        })
    }

    pub fn store(&self, url: &str) {
        let new = Box::into_raw(Box::new(url.to_string()));
        let old = self.current.swap(new, Ordering::SeqCst);
        let mut retired = match self.retired.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        if !old.is_null() {
            retired.push(old);
        }
        // Readers that increment after this check load the already-swapped
        // `new` pointer; readers still holding an old pointer keep the count
        // nonzero so the retired list is reclaimed on a later store or Drop.
        if self.readers.load(Ordering::SeqCst) == 0 {
            self.free_retired(&mut retired);
        }
    }

    pub fn snapshot(&self) -> String {
        // Publish the reader before loading the pointer. The CAS loop avoids
        // wrapping the count (which could let a writer free an in-use string).
        let mut readers = self.readers.load(Ordering::SeqCst);
        loop {
            let Some(next) = readers.checked_add(1) else {
                return String::new();
            };
            match self.readers.compare_exchange_weak(
                readers,
                next,
                Ordering::SeqCst,
                Ordering::SeqCst,
            ) {
                Ok(_) => break,
                Err(observed) => readers = observed,
            }
        }
        let ptr = self.current.load(Ordering::SeqCst);
        let snapshot = if ptr.is_null() {
            String::new()
        } else {
            // SAFETY: being counted as a reader prevents the writer from
            // reclaiming this pointer until after the clone and decrement.
            unsafe { (*ptr).clone() }
        };
        self.readers.fetch_sub(1, Ordering::Release);
        snapshot
    }

    fn free_retired(&self, retired: &mut Vec<*mut String>) {
        for ptr in retired.drain(..) {
            self.free_pointer(ptr);
        }
    }

    fn free_pointer(&self, ptr: *mut String) {
        if ptr.is_null() {
            return;
        }
        #[cfg(test)]
        self.freed_allocations.fetch_add(1, Ordering::Relaxed);
        // SAFETY: every pointer came from Box::into_raw and is no longer
        // reachable by any reader when this is called.
        unsafe {
            drop(Box::from_raw(ptr));
        }
    }

    #[cfg(test)]
    pub(crate) fn retained_allocations(&self) -> usize {
        let retired = match self.retired.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        let current = if self.current.load(Ordering::SeqCst).is_null() {
            0
        } else {
            1
        };
        current + retired.len()
    }

    #[cfg(test)]
    pub(crate) fn freed_allocations_handle(&self) -> Arc<std::sync::atomic::AtomicUsize> {
        self.freed_allocations.clone()
    }
}

impl Drop for FirstPartyUrl {
    fn drop(&mut self) {
        let current = self.current.swap(std::ptr::null_mut(), Ordering::SeqCst);
        // No reader can be active while the owning Arc is dropped.
        self.free_pointer(current);
        let mut retired = match self.retired.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        self.free_retired(&mut retired);
    }
}

/// Candidate filter-list paths anchored to the executable directory and, for
/// development builds only, the build manifest. The process working directory
/// is never consulted, and release builds never read source-tree assets.
pub fn filter_list_candidates(
    name: &str,
    executable_dir: Option<&Path>,
    manifest_dir: Option<&Path>,
) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Some(dir) = executable_dir {
        paths.push(dir.join("assets/filters").join(name));
    }
    if let Some(dir) = manifest_dir {
        paths.push(dir.join("assets/filters").join(name));
    }
    paths
}

fn current_filter_list_candidates(name: &str) -> Vec<PathBuf> {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf));
    let manifest_dir = if cfg!(debug_assertions) {
        Some(PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"))))
    } else {
        None
    };
    filter_list_candidates(name, exe_dir.as_deref(), manifest_dir.as_deref())
}

/// Open the file once, verify the handle's metadata, and read at most
/// `max_bytes + 1` bytes from that same handle so a path swap or growth after
/// the metadata check cannot bypass the size cap.
pub fn read_filter_list_limited(path: &Path, max_bytes: u64) -> std::io::Result<Option<String>> {
    let file = match crate::config::open_private_read_file(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() == 0 || metadata.len() > max_bytes {
        return Ok(None);
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)?;
    if bytes.is_empty() || bytes.len() as u64 > max_bytes {
        return Ok(None);
    }
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))
}

/// Check `content` against the compile-time SHA-256 pin for `name`. Unknown
/// lists (no pin) and mismatched content are refused.
pub(crate) fn filter_list_hash_matches(name: &str, content: &[u8]) -> bool {
    let expected = expected_filter_list_hash(name);
    !expected.is_empty() && crate::sha256::sha256_hex(content).eq_ignore_ascii_case(expected)
}

fn load_filter_list_from_candidates(
    name: &str,
    candidates: &[PathBuf],
    filter_set: &mut FilterSet,
    parse_opts: ParseOptions,
) -> bool {
    for path in candidates {
        match read_filter_list_limited(path, MAX_FILTER_LIST_BYTES) {
            Ok(Some(content)) => {
                if !filter_list_hash_matches(name, content.as_bytes()) {
                    tracing::error!(
                        "Refusing adblock filter list {}: SHA-256 does not match the pinned build manifest",
                        path.display()
                    );
                    continue;
                }
                filter_set.add_filter_list(content, parse_opts);
                tracing::info!(
                    "Loaded integrity-verified adblock filter list {}",
                    path.display()
                );
                return true;
            }
            Ok(None) => {}
            Err(error) => tracing::warn!(
                "Could not read adblock filter list {}: {error}",
                path.display()
            ),
        }
    }
    false
}

fn load_filter_list(name: &str, filter_set: &mut FilterSet, parse_opts: ParseOptions) -> bool {
    load_filter_list_from_candidates(
        name,
        &current_filter_list_candidates(name),
        filter_set,
        parse_opts,
    )
}

/// Create and compile the adblock engine.
pub fn create_adblock_engine() -> Arc<Engine> {
    let mut filter_set = FilterSet::default();
    let parse_opts = ParseOptions::default();

    let mut rules_loaded = 0;

    if load_filter_list("easylist.txt", &mut filter_set, parse_opts) {
        rules_loaded += 1;
    }
    if load_filter_list("easyprivacy.txt", &mut filter_set, parse_opts) {
        rules_loaded += 1;
    }

    if rules_loaded == 0 {
        tracing::info!(
            "No filter lists found on disk; initializing built-in starter rules ({} domains)",
            STARTER_RULES.len()
        );
        let combined = STARTER_RULES.join("\n");
        filter_set.add_filter_list(combined, parse_opts);
    }

    let engine = Engine::new_with_filter_set(filter_set);
    Arc::new(engine)
}

/// Main-frame navigations must never be cancelled: a filter rule that matches
/// a page URL would otherwise leave the new/ restored tab on `about:blank`.
/// Only subresources are eligible for network-level blocking.
pub fn adblock_applies_to(resource_type: &str) -> bool {
    resource_type != "main_frame"
}

/// Effective ad-blocking gate for one tab: the global preference and the tab's
/// own switch must both be on. Global-off always wins over a per-tab on.
pub fn effective_tab_adblock_enabled(global_enabled: bool, tab_enabled: bool) -> bool {
    global_enabled && tab_enabled
}

/// Only parseable main-frame HTTP(S) navigations are deferred for reputation
/// checks. Subresources keep the adblock path and non-HTTP(S) schemes continue
/// normally.
pub fn should_defer_main_frame_to_reputation(resource_type: ResourceType, url: &str) -> bool {
    if resource_type != ResourceType::MAIN_FRAME {
        return false;
    }
    url::Url::parse(url)
        .ok()
        .is_some_and(|parsed| matches!(parsed.scheme(), "http" | "https"))
}

static NEXT_REPUTATION_REQUEST_ID: AtomicU64 = AtomicU64::new(1);

fn map_resource_type(rt: ResourceType) -> &'static str {
    match rt {
        ResourceType::SCRIPT => "script",
        ResourceType::IMAGE => "image",
        ResourceType::STYLESHEET => "stylesheet",
        ResourceType::XHR => "xmlhttprequest",
        ResourceType::SUB_FRAME => "sub_frame",
        ResourceType::MEDIA => "media",
        ResourceType::FONT_RESOURCE => "font",
        ResourceType::FAVICON => "image",
        ResourceType::PING => "ping",
        ResourceType::MAIN_FRAME => "main_frame",
        _ => "other",
    }
}

wrap_resource_request_handler! {
    pub struct TabResourceRequestHandler {
        tab_id: u64,
        generation: u64,
        event_sender: BrowserEventSender,
        engine: Arc<Engine>,
        enabled: Arc<AtomicBool>,
        tab_enabled: Arc<AtomicBool>,
        first_party_url: Arc<FirstPartyUrl>,
        is_bank: bool,
    }

    impl ResourceRequestHandler {
        fn on_before_resource_load(
            &self,
            _browser: Option<&mut cef::Browser>,
            frame: Option<&mut Frame>,
            request: Option<&mut cef::Request>,
            callback: Option<&mut Callback>,
        ) -> ReturnValue {
            let req = match request {
                Some(r) => r,
                None => return ReturnValue::CONTINUE,
            };

            let url = CefString::from(&req.url()).to_string();
            if url.is_empty() {
                return ReturnValue::CONTINUE;
            }

            // Main-frame HTTP(S) navigations are deferred asynchronously to the
            // dedicated reputation worker before any adblock/feed/network work.
            // This runs before the adblock gate so disabling adblocking never
            // bypasses malicious-navigation blocking, while subresources keep
            // the existing adblock path below unchanged.
            if should_defer_main_frame_to_reputation(req.resource_type(), &url) {
                let callback = match callback {
                    Some(callback) => Some(ReputationCheckCallback::Cef(callback.clone())),
                    None => {
                        tracing::warn!(
                            "Main-frame reputation check for tab {} lacked a CEF callback; canceling fail-closed",
                            self.tab_id
                        );
                        None
                    }
                };
                return begin_reputation_check_request(
                    self.tab_id,
                    self.generation,
                    &self.event_sender,
                    &url,
                    callback,
                );
            }

            let global_enabled = self.enabled.load(Ordering::Acquire);
            let tab_enabled = self.tab_enabled.load(Ordering::Acquire);
            if !effective_tab_adblock_enabled(global_enabled, tab_enabled) {
                return ReturnValue::CONTINUE;
            }

            // Third-party/domain rules must be evaluated against the top-level
            // document, not the subframe that issued the request. This callback
            // runs on CEF's IO thread, so read the lock-free UI-thread snapshot
            // and never touch the `Frame` object from this thread.
            let first_party_url = self.first_party_url.snapshot();
            let _ = frame;

            let req_type = map_resource_type(req.resource_type());
            if !adblock_applies_to(req_type) {
                return ReturnValue::CONTINUE;
            }

            let method = CefString::from(&req.method()).to_string();
            if let Ok(adblock_req) = Request::new(&url, &first_party_url, req_type, &method) {
                let result = self.engine.check_network_request(&adblock_req);
                if result.filter.is_some() && result.exception.is_none() {
                    let _ = self.event_sender.send(BrowserEvent::RequestBlocked {
                        tab_id: self.tab_id,
                    });
                    let logged_url = if self.is_bank {
                        banking::banking_log_target(&url)
                    } else {
                        url
                    };
                    tracing::debug!(
                        "[Adblock] Tab {}: blocked {} ({})",
                        self.tab_id,
                        logged_url,
                        req_type
                    );
                    return ReturnValue::CANCEL;
                }
            }

            ReturnValue::CONTINUE
        }
    }
}

/// Emit one async reputation check request and return `CONTINUE_ASYNC`.
/// On channel failure the pending CEF callback is canceled fail-closed so the
/// navigation cannot hang or load unchecked. Extracted from the CEF handler
/// wrapper so handler-seam tests can exercise the exact decision path without
/// constructing live CEF objects.
pub(crate) fn begin_reputation_check_request(
    tab_id: u64,
    generation: u64,
    event_sender: &BrowserEventSender,
    url: &str,
    callback: Option<ReputationCheckCallback>,
) -> ReturnValue {
    let Some(callback) = callback else {
        emit_reputation_fail_closed(
            event_sender,
            tab_id,
            generation,
            url,
            "The navigation was blocked because no CEF callback was available for the reputation check",
        );
        return ReturnValue::CANCEL;
    };
    let request_id = NEXT_REPUTATION_REQUEST_ID.fetch_add(1, Ordering::Relaxed);
    let event = BrowserEvent::ReputationCheckRequested {
        request_id,
        tab_id,
        url: url.to_string(),
        generation,
        callback,
    };
    match event_sender.send(event) {
        Ok(()) => ReturnValue::CONTINUE_ASYNC,
        Err(error) => {
            if let BrowserEvent::ReputationCheckRequested { callback, .. } = error.0 {
                callback.cancel();
            }
            tracing::error!(
                "Could not queue reputation check for tab {tab_id}; canceling navigation fail-closed"
            );
            emit_reputation_fail_closed(
                event_sender,
                tab_id,
                generation,
                url,
                "The navigation was blocked because the reputation check could not be queued",
            );
            ReturnValue::CANCEL
        }
    }
}

fn emit_reputation_fail_closed(
    event_sender: &BrowserEventSender,
    tab_id: u64,
    generation: u64,
    url: &str,
    reason: &str,
) {
    let _ = event_sender.send(BrowserEvent::ReputationFailClosed {
        tab_id,
        url: url.to_string(),
        generation,
        reason: reason.to_string(),
    });
}

/// Translate an `on_open_urlfrom_tab` request into a Kasumi tab event.
/// Chromium internal views (view-source/devtools) are routed through the same
/// verified tab manager path as ordinary popups so no untracked CEF popup can
/// inherit this tab's client. Unsupported `chrome://` targets route to a new
/// explanation tab, or explain on the source tab when the disposition has no
/// new-tab mapping.
pub fn route_open_url(url: &str, disposition: WindowOpenDisposition) -> Option<(String, bool)> {
    let background = new_tab_disposition(disposition)?;
    let url = crate::browser::client::validate_popup_route_url(url)?;
    Some((url, background))
}

fn route_open_urlfrom_tab_request(
    tab_id: u64,
    generation: u64,
    is_bank: bool,
    target_url: Option<&str>,
    disposition: WindowOpenDisposition,
    event_sender: &BrowserEventSender,
) -> i32 {
    let Some(target_url) = target_url else {
        return 0;
    };
    if is_bank && crate::browser::chrome_pages::is_chrome_url(target_url) {
        let trimmed = target_url.trim();
        if trimmed.is_empty() || trimmed.len() > 4096 || trimmed.contains('\0') {
            let _ = event_sender.send(BrowserEvent::BankingConnectionBlocked {
                tab_id,
                url: String::new(),
                reason: "Banking blocked a malformed chrome:// popup target".to_string(),
            });
            return 1;
        }
        let (code, event) =
            banking::banking_navigation_outcome(true, true, tab_id, Some(("GET", trimmed)));
        if let Some(event) = event {
            let _ = event_sender.send(event);
        }
        return code;
    }
    let Some((url, background)) = route_open_url(target_url, disposition) else {
        if crate::browser::chrome_pages::is_unsupported_chrome_url(target_url) {
            let trimmed = target_url.trim();
            if !trimmed.is_empty() && trimmed.len() <= 4096 && !trimmed.contains('\0') {
                let _ = event_sender.send(BrowserEvent::ChromePageUnsupported {
                    tab_id,
                    url: trimmed.to_string(),
                    generation,
                });
                return 1;
            }
        }
        return 0;
    };

    // Cancel the source-tab navigation. The main UI thread opens a real Kasumi
    // tab instead, preserving middle-click's background behavior and Ctrl+click's
    // foreground behavior.
    let _ = event_sender.send(BrowserEvent::OpenUrlFromTab {
        tab_id,
        url,
        background,
    });
    1
}

wrap_request_handler! {
    pub struct TabRequestHandler {
        resource_request_handler: ResourceRequestHandler,
        event_sender: BrowserEventSender,
        tab_id: u64,
        generation: u64,
        is_bank: bool,
    }

    impl RequestHandler {
        fn on_before_browse(
            &self,
            _browser: Option<&mut cef::Browser>,
            frame: Option<&mut Frame>,
            request: Option<&mut cef::Request>,
            _user_gesture: i32,
            _is_redirect: i32,
        ) -> i32 {
            let frame_is_main = frame.map(|frame| frame.is_main() != 0);
            let request_parts = request.map(|request| {
                (
                    CefString::from(&request.method()).to_string(),
                    CefString::from(&request.url()).to_string(),
                )
            });
            let request = request_parts
                .as_ref()
                .map(|(method, url)| (method.as_str(), url.as_str()));
            self.decide_before_browse(frame_is_main, request)
        }

        fn on_certificate_error(
            &self,
            _browser: Option<&mut cef::Browser>,
            cert_error: Errorcode,
            request_url: Option<&CefString>,
            _ssl_info: Option<&mut Sslinfo>,
            _callback: Option<&mut Callback>,
        ) -> i32 {
            let request_url = request_url.map(|url| url.to_string());
            // Returning 0 cancels the request immediately, preserving CEF's
            // default certificate handling outside Banking as well.
            self.decide_certificate_error(cert_error, request_url.as_deref())
        }

        fn on_open_urlfrom_tab(
            &self,
            _browser: Option<&mut cef::Browser>,
            _frame: Option<&mut Frame>,
            target_url: Option<&CefString>,
            target_disposition: WindowOpenDisposition,
            _user_gesture: i32,
        ) -> i32 {
            let target_url = target_url.map(crate::browser::client::cef_string_to_string);
            route_open_urlfrom_tab_request(
                self.tab_id,
                self.generation,
                self.is_bank,
                target_url.as_deref(),
                target_disposition,
                &self.event_sender,
            )
        }

        fn resource_request_handler(
            &self,
            _browser: Option<&mut cef::Browser>,
            _frame: Option<&mut Frame>,
            _request: Option<&mut cef::Request>,
            _is_navigation: i32,
            _is_download: i32,
            _request_initiator: Option<&CefStringUtf16>,
            _disable_default_handling: Option<&mut i32>,
        ) -> Option<ResourceRequestHandler> {
            Some(self.resource_request_handler.clone())
        }
    }
}

impl TabRequestHandler {
    /// Decide and emit the Banking navigation outcome from extracted CEF
    /// inputs. A missing frame is treated as the main frame so a Banking HTTP
    /// request can never bypass the connection gate.
    fn decide_before_browse(
        &self,
        frame_is_main: Option<bool>,
        request: Option<(&str, &str)>,
    ) -> i32 {
        let is_main_frame = banking::banking_frame_is_main(frame_is_main);
        let (return_code, event) =
            banking::banking_navigation_outcome(self.is_bank, is_main_frame, self.tab_id, request);
        if let Some(event) = event {
            let _ = self.event_sender.send(event);
        }
        if return_code != 0 {
            return return_code;
        }
        if !self.is_bank && is_main_frame {
            if let Some((_, url)) = request {
                if crate::browser::chrome_pages::is_unsupported_chrome_url(url) {
                    let bounded = crate::browser::chrome_pages::bounded_chrome_url(url);
                    if !bounded.is_empty() {
                        let _ = self.event_sender.send(BrowserEvent::ChromePageUnsupported {
                            tab_id: self.tab_id,
                            url: bounded,
                            generation: self.generation,
                        });
                    }
                    return 1;
                }
                if crate::browser::chrome_pages::is_supported_chrome_url(url) {
                    let bounded = crate::browser::chrome_pages::bounded_chrome_url(url);
                    if !bounded.is_empty() {
                        let _ = self
                            .event_sender
                            .send(BrowserEvent::ChromePageNavigationStarted {
                                tab_id: self.tab_id,
                                url: bounded,
                                generation: self.generation,
                            });
                    }
                }
            }
        }
        0
    }

    /// Decide and emit the Banking certificate-error outcome for a given
    /// request scope. CEF invokes `OnCertificateError` only for main-frame
    /// requests (subresource certificate errors are hard-denied by CEF before
    /// the callback), so production uses `is_main_frame = true`; the scope
    /// parameter keeps the thin adapter testable.
    fn decide_certificate_error_for_scope(
        &self,
        cert_error: Errorcode,
        request_url: Option<&str>,
        is_main_frame: bool,
    ) -> i32 {
        let url = request_url.unwrap_or_default();
        let reason = banking::certificate_error_reason(cert_error);
        if let Some(event) =
            banking::certificate_error_event(self.is_bank, is_main_frame, self.tab_id, url, &reason)
        {
            let _ = self.event_sender.send(event);
        }
        // Returning 0 cancels the request immediately, preserving CEF's
        // default certificate handling outside Banking as well.
        0
    }

    /// Decide and emit the Banking certificate-error outcome from extracted
    /// CEF inputs.
    fn decide_certificate_error(&self, cert_error: Errorcode, request_url: Option<&str>) -> i32 {
        self.decide_certificate_error_for_scope(cert_error, request_url, true)
    }
}

#[cfg(test)]
impl TabRequestHandler {
    /// Test-only constructor with a null `cef_object` so handler seams and
    /// missing-input fail-closed behavior can be exercised without live CEF.
    fn for_test(tab_id: u64, event_sender: BrowserEventSender, is_bank: bool) -> Self {
        Self::for_test_with_generation(tab_id, 1, event_sender, is_bank)
    }

    fn for_test_with_generation(
        tab_id: u64,
        generation: u64,
        event_sender: BrowserEventSender,
        is_bank: bool,
    ) -> Self {
        let engine = Arc::new(Engine::new_with_filter_set(FilterSet::default()));
        let resource_request_handler = TabResourceRequestHandler::new(
            tab_id,
            generation,
            event_sender.clone(),
            engine,
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicBool::new(false)),
            FirstPartyUrl::new("https://example.test/"),
            is_bank,
        );
        Self {
            resource_request_handler,
            event_sender,
            tab_id,
            generation,
            is_bank,
            cef_object: std::ptr::null_mut(),
        }
    }
}

#[cfg(test)]
fn request_handler_bank_flag_recorder() -> &'static Mutex<Vec<(u64, u64, bool)>> {
    static RECORDER: Mutex<Vec<(u64, u64, bool)>> = Mutex::new(Vec::new());
    &RECORDER
}

#[cfg(test)]
pub(crate) fn take_created_request_handler_wiring(tab_id: u64) -> Option<(u64, u64, bool)> {
    let mut recorder = match request_handler_bank_flag_recorder().lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    let index = recorder.iter().rposition(|(id, _, _)| *id == tab_id)?;
    Some(recorder.remove(index))
}

pub fn create_tab_request_handler(
    tab_id: u64,
    generation: u64,
    event_sender: BrowserEventSender,
    engine: Arc<Engine>,
    enabled: Arc<AtomicBool>,
    tab_enabled: Arc<AtomicBool>,
    first_party_url: Arc<FirstPartyUrl>,
    is_bank: bool,
) -> RequestHandler {
    #[cfg(test)]
    {
        let mut recorder = match request_handler_bank_flag_recorder().lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        recorder.push((tab_id, generation, is_bank));
    }
    let res_handler = TabResourceRequestHandler::new(
        tab_id,
        generation,
        event_sender.clone(),
        engine,
        enabled,
        tab_enabled,
        first_party_url,
        is_bank,
    );
    TabRequestHandler::new(
        res_handler.into(),
        event_sender,
        tab_id,
        generation,
        is_bank,
    )
}

#[cfg(test)]
#[path = "adblocker/tests.rs"]
mod tests;
