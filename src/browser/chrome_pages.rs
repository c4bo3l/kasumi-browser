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

/// True when `raw` uses the `chrome:` URL scheme (including malformed
/// `chrome://` inputs that must be explained instead of sent to CEF).
pub fn is_chrome_url(raw: &str) -> bool {
    let trimmed = raw.trim();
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
    let host = chrome_host(raw)?;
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
    let requested: String = raw.trim().chars().take(180).collect();
    let requested = if requested.is_empty() {
        "an empty chrome:// URL".to_string()
    } else {
        requested
    };
    match chrome_host(raw).as_deref() {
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
    let requested: String = raw.trim().chars().take(180).collect();
    let requested = if requested.is_empty() {
        "the requested chrome:// page".to_string()
    } else {
        requested
    };
    let detail: String = error_text.trim().chars().take(200).collect();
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
