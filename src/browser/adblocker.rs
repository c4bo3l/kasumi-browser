//! Ad and tracker blocking engine powered by Brave's native `adblock-rust`.
//!
//! Evaluates network requests in CEF's `ResourceRequestHandler::on_before_resource_load`
//! on `TID_IO` and cancels matches before scripts/media are downloaded.

#![allow(dead_code)]

use std::io::Read;
use std::path::{Path, PathBuf};

use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use std::sync::{Arc, Mutex};

use crate::browser::client::new_tab_disposition;
use crate::events::{BrowserEvent, BrowserEventSender};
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

/// Lock-free UI-thread -> CEF IO-thread top-level URL snapshot. Readers load
/// one atomic pointer and clone the immutable string; retired allocations stay
/// owned by this snapshot and are freed only when the browser client drops.
pub struct FirstPartyUrl {
    current: AtomicPtr<String>,
    allocations: Mutex<Vec<*mut String>>,
}

// SAFETY: the current pointer and every retired allocation are immutable
// Strings; writers serialize only in `allocations` and readers never mutate.
unsafe impl Send for FirstPartyUrl {}
unsafe impl Sync for FirstPartyUrl {}

impl FirstPartyUrl {
    pub fn new(url: &str) -> Arc<Self> {
        let ptr = Box::into_raw(Box::new(url.to_string()));
        Arc::new(Self {
            current: AtomicPtr::new(ptr),
            allocations: Mutex::new(vec![ptr]),
        })
    }

    pub fn store(&self, url: &str) {
        let new = Box::into_raw(Box::new(url.to_string()));
        let old = self.current.swap(new, Ordering::AcqRel);
        let mut allocations = match self.allocations.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        allocations.push(new);
        if !old.is_null() {
            allocations.push(old);
        }
    }

    pub fn snapshot(&self) -> String {
        let ptr = self.current.load(Ordering::Acquire);
        if ptr.is_null() {
            String::new()
        } else {
            // SAFETY: allocations are retained until `Drop`, which cannot run
            // while this `&self` borrow is live.
            unsafe { (*ptr).clone() }
        }
    }
}

impl Drop for FirstPartyUrl {
    fn drop(&mut self) {
        let mut allocations = match self.allocations.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        allocations.sort_unstable();
        allocations.dedup();
        for ptr in allocations.drain(..) {
            if !ptr.is_null() {
                // SAFETY: every pointer came from Box::into_raw and is freed
                // once when the owning snapshot is dropped.
                unsafe {
                    drop(Box::from_raw(ptr));
                }
            }
        }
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

fn load_filter_list(name: &str, filter_set: &mut FilterSet, parse_opts: ParseOptions) -> bool {
    let expected = expected_filter_list_hash(name);
    for path in current_filter_list_candidates(name) {
        match read_filter_list_limited(&path, MAX_FILTER_LIST_BYTES) {
            Ok(Some(content)) => {
                if expected.is_empty()
                    || !crate::sha256::sha256_hex(content.as_bytes()).eq_ignore_ascii_case(expected)
                {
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
        event_sender: BrowserEventSender,
        engine: Arc<Engine>,
        enabled: Arc<AtomicBool>,
        first_party_url: Arc<FirstPartyUrl>,
    }

    impl ResourceRequestHandler {
        fn on_before_resource_load(
            &self,
            _browser: Option<&mut cef::Browser>,
            frame: Option<&mut Frame>,
            request: Option<&mut cef::Request>,
            _callback: Option<&mut Callback>,
        ) -> ReturnValue {
            if !self.enabled.load(Ordering::Acquire) {
                return ReturnValue::CONTINUE;
            }

            let req = match request {
                Some(r) => r,
                None => return ReturnValue::CONTINUE,
            };

            let url = CefString::from(&req.url()).to_string();
            if url.is_empty() {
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
                    tracing::debug!(
                        "[Adblock] Tab {}: blocked {} ({})",
                        self.tab_id,
                        url,
                        req_type
                    );
                    return ReturnValue::CANCEL;
                }
            }

            ReturnValue::CONTINUE
        }
    }
}

/// Translate an `on_open_urlfrom_tab` request into a Kasumi tab event.
/// Chromium internal views (view-source/devtools) are routed through the same
/// verified tab manager path as ordinary popups so no untracked CEF popup can
/// inherit this tab's client.
pub fn route_open_url(url: &str, disposition: WindowOpenDisposition) -> Option<(String, bool)> {
    let url = crate::browser::client::validate_popup_url(url)?;
    let background = new_tab_disposition(disposition)?;
    Some((url, background))
}

wrap_request_handler! {
    pub struct TabRequestHandler {
        resource_request_handler: ResourceRequestHandler,
        event_sender: BrowserEventSender,
        tab_id: u64,
    }

    impl RequestHandler {
        fn on_open_urlfrom_tab(
            &self,
            _browser: Option<&mut cef::Browser>,
            _frame: Option<&mut Frame>,
            target_url: Option<&CefString>,
            target_disposition: WindowOpenDisposition,
            _user_gesture: i32,
        ) -> i32 {
            let Some(url) = target_url else {
                return 0;
            };
            let url = url.to_string();
            let Some((url, background)) = route_open_url(&url, target_disposition) else {
                return 0;
            };

            // Cancel the source-tab navigation. The main UI thread opens a
            // real Kasumi tab instead, preserving middle-click's background
            // behavior and Ctrl+click's foreground behavior.
            let _ = self.event_sender.send(BrowserEvent::OpenUrlFromTab {
                tab_id: self.tab_id,
                url,
                background,
            });
            1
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

pub fn create_tab_request_handler(
    tab_id: u64,
    event_sender: BrowserEventSender,
    engine: Arc<Engine>,
    enabled: Arc<AtomicBool>,
    first_party_url: Arc<FirstPartyUrl>,
) -> RequestHandler {
    let res_handler = TabResourceRequestHandler::new(
        tab_id,
        event_sender.clone(),
        engine,
        enabled,
        first_party_url,
    );
    TabRequestHandler::new(res_handler.into(), event_sender, tab_id)
}

#[cfg(test)]
#[path = "adblocker/tests.rs"]
mod tests;
