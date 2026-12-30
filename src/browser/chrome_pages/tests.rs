use super::{
    chrome_url_key, is_chrome_url, is_supported_chrome_url, is_unsupported_chrome_url,
    load_failure_reason, load_failure_source, strip_view_source_prefix, supported_chrome_page,
    unsupported_reason, unsupported_source, INTERSTITIAL_REASON_RENDER_LIMIT,
    SUPPORTED_CHROME_PAGES,
};

#[test]
fn settings_access_supported_chrome_pages_cover_cef_allowlist() {
    let expected_hosts = [
        "version",
        "gpu",
        "net-internals",
        "net-export",
        "webrtc-internals",
        "media-internals",
        "histograms",
        "tracing",
        "accessibility",
        "serviceworker-internals",
        "indexeddb-internals",
        "blob-internals",
        "system",
        "license",
        "webui-hosts",
    ];
    assert_eq!(SUPPORTED_CHROME_PAGES.len(), expected_hosts.len());
    for host in expected_hosts {
        let url = format!("chrome://{host}/");
        let page = supported_chrome_page(&url).expect("allowlisted host resolves");
        assert_eq!(page.url, url);
        assert!(!page.label.is_empty(), "{host} needs a native label");
        assert!(
            !page.description.is_empty(),
            "{host} needs a native description"
        );
        assert!(is_chrome_url(&url));
        assert!(is_supported_chrome_url(&url));
        assert!(!is_unsupported_chrome_url(&url));
    }
    assert!(is_supported_chrome_url("chrome://gpu"));
    assert!(is_supported_chrome_url("CHROME://VERSION/"));
    assert!(is_supported_chrome_url("chrome://net-internals/#events"));
    assert!(is_supported_chrome_url("chrome://gpu/?foo=bar"));
}

#[test]
fn settings_access_supported_and_unsupported_classification() {
    for non_chrome in [
        "",
        "about:blank",
        "https://example.com/",
        "file:///tmp/page.html",
        "chrome-devtools://devtools/bundled/inspector.html",
        "devtools://devtools/bundled/inspector.html",
        "chrome-extension://abc/popup.html",
        "open chrome://settings",
    ] {
        assert!(!is_chrome_url(non_chrome), "{non_chrome:?}");
        assert!(!is_supported_chrome_url(non_chrome), "{non_chrome:?}");
        assert!(!is_unsupported_chrome_url(non_chrome), "{non_chrome:?}");
    }
    for unsupported in [
        "chrome://settings",
        "chrome://settings/",
        "chrome://settings/privacy",
        "CHROME://SETTINGS/",
        "chrome://extensions",
        "chrome://extensions/",
        "chrome://unknown-host/",
        "chrome://",
        "chrome:settings",
        "view-source:chrome://settings",
        "view-source:CHROME://extensions/",
    ] {
        assert!(is_chrome_url(unsupported), "{unsupported:?}");
        assert!(!is_supported_chrome_url(unsupported), "{unsupported:?}");
        assert!(is_unsupported_chrome_url(unsupported), "{unsupported:?}");
    }
    assert!(!is_chrome_url("view-source:https://example.com/"));
}

#[test]
fn settings_access_explanation_helpers_name_requested_url_and_error() {
    let settings = "chrome://settings/";
    let reason = unsupported_reason(settings);
    assert!(reason.contains(settings));
    assert!(reason.contains("native Settings"));
    assert!(reason.to_lowercase().contains("no chrome profile was read"));
    assert!(!unsupported_source().is_empty());

    let extensions = "chrome://extensions/";
    let reason = unsupported_reason(extensions);
    assert!(reason.contains(extensions));
    assert!(reason.to_lowercase().contains("extension"));

    let unknown = "chrome://mystery-page/";
    let reason = unsupported_reason(unknown);
    assert!(reason.contains(unknown));
    assert!(reason.contains("CEF 158"));

    let malformed = "chrome://";
    let reason = unsupported_reason(malformed);
    assert!(reason.contains(malformed));
    assert!(reason.contains("not a valid chrome:// page"));

    let failed = load_failure_reason("chrome://gpu/", "ERR_FAILED");
    assert!(failed.contains("chrome://gpu/"));
    assert!(failed.contains("ERR_FAILED"));
    let fallback = load_failure_reason("chrome://gpu/", "   ");
    assert!(fallback.contains("unknown load error"));
    assert!(!load_failure_source().is_empty());
}

#[test]
fn settings_access_view_source_chrome_layers_are_bounded_and_classified() {
    assert_eq!(
        strip_view_source_prefix("VIEW-SOURCE:https://example.com/"),
        Some("https://example.com/")
    );
    assert_eq!(strip_view_source_prefix("https://example.com/"), None);

    for prefix in [
        "view-source:",
        "VIEW-SOURCE:",
        "view-source:view-source:",
        "view-source:VIEW-SOURCE:view-source:",
    ] {
        let url = format!("{prefix}chrome://settings");
        assert!(is_chrome_url(&url), "{url}");
        assert!(!is_supported_chrome_url(&url), "{url}");
        assert!(is_unsupported_chrome_url(&url), "{url}");
        let reason = unsupported_reason(&url);
        assert!(reason.contains("native Settings"), "{reason}");
    }

    assert!(is_chrome_url("VIEW-SOURCE:chrome://gpu/"));
    assert!(!is_supported_chrome_url("view-source:chrome://gpu/"));
    assert!(is_unsupported_chrome_url("view-source:chrome://gpu/"));

    let eight_layers = format!("{}chrome://settings", "view-source:".repeat(8));
    assert!(is_chrome_url(&eight_layers));
    let nine_layers = format!("{}chrome://settings", "view-source:".repeat(9));
    assert!(is_chrome_url(&nine_layers));
    assert!(is_unsupported_chrome_url(&nine_layers));
    let deep = format!("{}chrome://settings", "view-source:".repeat(20_000));
    assert!(is_chrome_url(&deep));
    assert!(is_unsupported_chrome_url(&deep));
    let oversized_supported = format!("chrome://gpu/{}", "a".repeat(5000));
    assert!(!is_supported_chrome_url(&oversized_supported));
    assert!(is_unsupported_chrome_url(&oversized_supported));
}

#[test]
fn settings_access_long_chrome_reasons_fit_render_limit_and_keep_guidance() {
    let long_settings = format!("chrome://settings/{}", "a".repeat(400));
    let reason = unsupported_reason(&long_settings);
    assert!(reason.chars().count() <= INTERSTITIAL_REASON_RENDER_LIMIT);
    assert!(reason.contains(
        "Use Kasumi's native Settings (Cmd/Ctrl+,) instead; no Chrome profile was read."
    ));

    let view_source = unsupported_reason("view-source:chrome://settings");
    assert!(view_source.contains("native Settings"));
    assert!(view_source.contains("no Chrome profile was read"));

    let long_url = format!("chrome://gpu/{}", "b".repeat(400));
    let long_error = format!("ERR_FAILED: {}", "detail ".repeat(60));
    let reason = load_failure_reason(&long_url, &long_error);
    assert!(reason.chars().count() <= INTERSTITIAL_REASON_RENDER_LIMIT);
    assert!(reason.contains("in Chromium:"));
    assert!(reason.contains("ERR_FAILED: detail detail"));
}

#[test]
fn settings_access_chrome_url_key_tracks_full_url_and_ignores_trailing_slash() {
    assert_eq!(
        chrome_url_key("chrome://gpu"),
        chrome_url_key("chrome://gpu/")
    );
    assert_eq!(
        chrome_url_key("CHROME://GPU/"),
        Some("chrome://gpu".to_string())
    );
    assert_ne!(
        chrome_url_key("chrome://gpu/path-a"),
        chrome_url_key("chrome://gpu/path-b")
    );
    assert_ne!(
        chrome_url_key("chrome://gpu/?view=one"),
        chrome_url_key("chrome://gpu/?view=two")
    );
    assert_ne!(
        chrome_url_key("chrome://gpu/#one"),
        chrome_url_key("chrome://gpu/#two")
    );
    assert_eq!(
        chrome_url_key("https://example.com/"),
        Some("https://example.com".to_string())
    );
    assert_eq!(chrome_url_key("not a url"), None);
}

#[test]
fn settings_access_module_has_no_filesystem_or_profile_access() {
    let source = include_str!("../chrome_pages.rs");
    for forbidden in [
        "std::fs",
        "std::path",
        "std::env",
        "File::",
        "OpenOptions",
        "read_dir",
        "read_to_string",
        "canonicalize",
        "home_dir",
        "Chrome/",
        "User Data",
        "Local State",
        "profile_dir",
        "crate::storage",
        "crate::config",
    ] {
        assert!(
            !source.contains(forbidden),
            "chrome_pages module must stay pure and avoid {forbidden:?}"
        );
    }
}
