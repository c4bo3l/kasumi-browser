//! Static CEF-supported `chrome://` page allowlist and classifier.
//!
//! This module deliberately contains no filesystem or browser-profile access:
//! unsupported `chrome://` pages are explained natively, and Kasumi never reads
//! or imports an installed Chrome profile to render these pages.

/// One supported CEF diagnostic page shown in the command palette.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChromePage {
    pub url: &'static str,
    pub label: &'static str,
    pub description: &'static str,
}

/// CEF 158-supported diagnostic pages. `chrome://settings` and
/// `chrome://extensions` are intentionally absent because CEF does not
/// implement Chromium's WebUI settings or extension pages.
pub const SUPPORTED_CHROME_PAGES: &[ChromePage] = &[
    ChromePage {
        url: "chrome://version/",
        label: "Version",
        description: "Browser, Chromium, and CEF version details",
    },
    ChromePage {
        url: "chrome://gpu/",
        label: "GPU status",
        description: "Graphics feature status, drivers, and diagnostics",
    },
    ChromePage {
        url: "chrome://net-internals/",
        label: "Network internals",
        description: "Network logs, DNS, sockets, and request diagnostics",
    },
    ChromePage {
        url: "chrome://net-export/",
        label: "Network export",
        description: "Capture and export network logs",
    },
    ChromePage {
        url: "chrome://webrtc-internals/",
        label: "WebRTC internals",
        description: "WebRTC sessions, media stats, and capture diagnostics",
    },
    ChromePage {
        url: "chrome://media-internals/",
        label: "Media internals",
        description: "Active players, codecs, and playback diagnostics",
    },
    ChromePage {
        url: "chrome://histograms/",
        label: "Histograms",
        description: "Recorded performance and usage histograms",
    },
    ChromePage {
        url: "chrome://tracing/",
        label: "Tracing",
        description: "Capture and inspect Chromium performance traces",
    },
    ChromePage {
        url: "chrome://accessibility/",
        label: "Accessibility",
        description: "Accessibility tree and platform accessibility diagnostics",
    },
    ChromePage {
        url: "chrome://serviceworker-internals/",
        label: "Service Worker internals",
        description: "Registered service workers and lifecycle state",
    },
    ChromePage {
        url: "chrome://indexeddb-internals/",
        label: "IndexedDB internals",
        description: "IndexedDB databases and storage diagnostics",
    },
    ChromePage {
        url: "chrome://blob-internals/",
        label: "Blob internals",
        description: "In-memory blob storage and references",
    },
    ChromePage {
        url: "chrome://system/",
        label: "System diagnostics",
        description: "System, process, and environment diagnostics",
    },
    ChromePage {
        url: "chrome://license/",
        label: "Licenses",
        description: "Chromium open-source licenses and credits",
    },
    ChromePage {
        url: "chrome://webui-hosts/",
        label: "WebUI hosts",
        description: "Internal WebUI hosts available in this build",
    },
];

/// Maximum characters rendered for an interstitial reason field. The reason
/// helpers below bound their URL/error budgets so their complete output always
/// fits inside this UI limit.
pub const INTERSTITIAL_REASON_RENDER_LIMIT: usize = 480;
/// Maximum characters stored for chrome-page URLs in pending/interstitial state.
pub const MAX_CHROME_URL_CHARS: usize = 4096;
const MAX_VIEW_SOURCE_LAYERS: usize = 8;
const REASON_URL_BUDGET: usize = 96;
const REASON_ERROR_BUDGET: usize = 160;

/// Bound a chrome-page URL for storage, trimming surrounding whitespace and
/// truncating on a UTF-8 character boundary.
pub fn bounded_chrome_url(raw: &str) -> String {
    raw.trim().chars().take(MAX_CHROME_URL_CHARS).collect()
}

/// Strip one case-insensitive `view-source:` prefix and return the trimmed
/// inner URL.
pub fn strip_view_source_prefix(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    trimmed
        .get(.."view-source:".len())
        .filter(|prefix| prefix.eq_ignore_ascii_case("view-source:"))
        .and_then(|_| trimmed.get("view-source:".len()..))
        .map(str::trim)
}

fn strip_view_source_layers(raw: &str) -> &str {
    let mut current = raw.trim();
    for _ in 0..MAX_VIEW_SOURCE_LAYERS {
        match strip_view_source_prefix(current) {
            Some(inner) => current = inner,
            None => break,
        }
    }
    current
}

/// True when `raw` uses the `chrome:` URL scheme (including malformed
/// `chrome://` inputs and bounded `view-source:` wrappers around chrome URLs
/// that must be explained instead of sent to CEF).
pub fn is_chrome_url(raw: &str) -> bool {
    let trimmed = strip_view_source_layers(raw);
    // Exhausting the bounded layer cap with another view-source: prefix must
    // fail closed as chrome-derived instead of letting deep wrappers reach CEF.
    if strip_view_source_prefix(trimmed).is_some() {
        return true;
    }
    let has_chrome_scheme = trimmed
        .get(.."chrome:".len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("chrome:"));
    if !has_chrome_scheme {
        return false;
    }
    match url::Url::parse(trimmed) {
        Ok(parsed) => parsed.scheme().eq_ignore_ascii_case("chrome"),
        Err(_) => true,
    }
}

/// Full URL identity key (scheme, host, path, query, fragment) with trailing
/// slashes trimmed from the path so `chrome://gpu` and `chrome://gpu/` match
/// while different paths/queries/fragments on the same host remain distinct.
pub fn chrome_url_key(raw: &str) -> Option<String> {
    let parsed = url::Url::parse(raw.trim()).ok()?;
    let scheme = parsed.scheme().to_ascii_lowercase();
    let host = parsed
        .host_str()
        .filter(|host| !host.is_empty())?
        .to_ascii_lowercase();
    let path = parsed.path().trim_end_matches('/');
    let mut key = format!("{scheme}://{host}{path}");
    if let Some(query) = parsed.query() {
        key.push('?');
        key.push_str(query);
    }
    if let Some(fragment) = parsed.fragment() {
        key.push('#');
        key.push_str(fragment);
    }
    Some(key)
}

fn chrome_host(raw: &str) -> Option<String> {
    let parsed = url::Url::parse(raw.trim()).ok()?;
    if parsed.scheme() != "chrome" {
        return None;
    }
    parsed
        .host_str()
        .filter(|host| !host.is_empty())
        .map(|host| host.to_ascii_lowercase())
}

fn page_host(page: &ChromePage) -> &'static str {
    page.url
        .strip_prefix("chrome://")
        .map(|rest| rest.trim_end_matches('/'))
        .unwrap_or(page.url)
}

/// Resolve one supported page from its URL. Matching is by `chrome://` host
/// so paths, queries, hashes, trailing slashes, and host case are accepted
/// while only allowlisted hosts resolve.
pub fn supported_chrome_page(raw: &str) -> Option<&'static ChromePage> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > MAX_CHROME_URL_CHARS
        || trimmed.contains('\0')
    {
        return None;
    }
    let host = chrome_host(trimmed)?;
    SUPPORTED_CHROME_PAGES
        .iter()
        .find(|page| page_host(page).eq_ignore_ascii_case(&host))
}

/// True for an allowlisted CEF `chrome://` page.
pub fn is_supported_chrome_url(raw: &str) -> bool {
    supported_chrome_page(raw).is_some()
}

/// True for any `chrome://` URL that is not in the allowlist, including
/// `chrome://settings`, `chrome://extensions`, unknown hosts, and malformed
/// `chrome://` inputs.
pub fn is_unsupported_chrome_url(raw: &str) -> bool {
    is_chrome_url(raw) && !is_supported_chrome_url(raw)
}

/// Source label shown in the native explanation card for unsupported pages.
pub fn unsupported_source() -> &'static str {
    "CEF chrome:// pages"
}

/// Source label shown in the native explanation card for load failures.
pub fn load_failure_source() -> &'static str {
    "Chromium page load"
}

/// Native explanation naming the requested unsupported page and, where
/// relevant, pointing at Kasumi's own Settings UI instead of fabricated WebUI.
pub fn unsupported_reason(raw: &str) -> String {
    let requested: String = raw.trim().chars().take(REASON_URL_BUDGET).collect();
    let requested = if requested.is_empty() {
        "an empty chrome:// URL".to_string()
    } else {
        requested
    };
    let host_source = strip_view_source_layers(raw);
    match chrome_host(host_source).as_deref() {
        Some("settings") => format!(
            "Kasumi cannot open {requested} because CEF does not implement Chromium's WebUI settings page. Use Kasumi's native Settings (Cmd/Ctrl+,) instead; no Chrome profile was read."
        ),
        Some("extensions") => format!(
            "Kasumi cannot open {requested} because extension support is unavailable and Chrome profiles are never read."
        ),
        Some(_) => format!(
            "Kasumi cannot open {requested} because this CEF 158 build does not provide that internal page. No Chrome profile was read."
        ),
        None => format!(
            "Kasumi cannot open {requested} because it is not a valid chrome:// page."
        ),
    }
}

/// Native explanation for a supported `chrome://` main-frame load failure,
/// preserving the requested URL and bounded CEF error detail.
pub fn load_failure_reason(raw: &str, error_text: &str) -> String {
    let requested: String = raw.trim().chars().take(REASON_URL_BUDGET).collect();
    let requested = if requested.is_empty() {
        "the requested chrome:// page".to_string()
    } else {
        requested
    };
    let detail: String = error_text
        .trim()
        .chars()
        .take(REASON_ERROR_BUDGET)
        .collect();
    let detail = if detail.is_empty() {
        "unknown load error".to_string()
    } else {
        detail
    };
    format!("Kasumi could not load {requested} in Chromium: {detail}")
}

#[cfg(test)]
#[path = "chrome_pages/tests.rs"]
mod tests;
