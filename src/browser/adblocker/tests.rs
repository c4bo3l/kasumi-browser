use super::{
    adblock_applies_to, banking_frame_is_main, banking_navigation_action,
    banking_navigation_outcome, certificate_error_event, create_adblock_engine,
    effective_tab_adblock_enabled, filter_list_candidates, filter_list_hash_matches,
    load_filter_list_from_candidates, map_resource_type, read_filter_list_limited, route_open_url,
    upgrade_http_to_https, BankingNavigationAction, FirstPartyUrl, TabRequestHandler,
    MAX_FILTER_LIST_BYTES, STARTER_RULES,
};
use crate::events::{BrowserEvent, BrowserEventSender, QueuedBrowserEvent};
use adblock::lists::{FilterSet, ParseOptions};
use adblock::request::Request;
use cef::{Errorcode, ImplRequestHandler, ResourceType, WindowOpenDisposition};
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Barrier};

fn handler_test_sender() -> (
    BrowserEventSender,
    crossbeam_channel::Receiver<QueuedBrowserEvent>,
) {
    let (tx, rx) = crossbeam_channel::unbounded();
    (BrowserEventSender::new(tx, || {}), rx)
}

fn drain_handler_events(rx: &crossbeam_channel::Receiver<QueuedBrowserEvent>) -> Vec<BrowserEvent> {
    rx.try_iter().map(|queued| queued.event).collect()
}

fn assert_banking_block(action: BankingNavigationAction, expected_reason: &str) {
    match action {
        BankingNavigationAction::Block(reason) => {
            assert!(
                reason.contains(expected_reason),
                "expected block reason containing {expected_reason:?}, got {reason:?}"
            );
        }
        other => panic!("expected Banking block containing {expected_reason:?}, got {other:?}"),
    }
}

#[test]
fn effective_tab_adblock_gate_requires_global_and_tab_enabled() {
    // Global on + tab on -> the request handler enforces matching rules.
    assert!(effective_tab_adblock_enabled(true, true));
    // Global on + tab off -> the request handler continues without blocking.
    assert!(!effective_tab_adblock_enabled(true, false));
    // Global off always wins over a per-tab on, and stays off when both are off.
    assert!(!effective_tab_adblock_enabled(false, true));
    assert!(!effective_tab_adblock_enabled(false, false));
}

#[test]
fn resource_types_map_to_adblock_names() {
    assert_eq!(map_resource_type(ResourceType::MAIN_FRAME), "main_frame");
    assert_eq!(map_resource_type(ResourceType::SUB_FRAME), "sub_frame");
    assert_eq!(map_resource_type(ResourceType::STYLESHEET), "stylesheet");
    assert_eq!(map_resource_type(ResourceType::SCRIPT), "script");
    assert_eq!(map_resource_type(ResourceType::IMAGE), "image");
    assert_eq!(map_resource_type(ResourceType::FAVICON), "image");
    assert_eq!(map_resource_type(ResourceType::FONT_RESOURCE), "font");
    assert_eq!(map_resource_type(ResourceType::MEDIA), "media");
    assert_eq!(map_resource_type(ResourceType::XHR), "xmlhttprequest");
    assert_eq!(map_resource_type(ResourceType::PING), "ping");
    assert_eq!(map_resource_type(ResourceType::WORKER), "other");
    assert_eq!(map_resource_type(ResourceType::SUB_RESOURCE), "other");
}

#[test]
fn banking_navigation_upgrades_plain_http_only_in_banking_main_frames() {
    assert_eq!(
        banking_navigation_action(false, true, Some(("GET", "http://example.com/login"))),
        BankingNavigationAction::Continue
    );
    assert_eq!(
        banking_navigation_action(true, false, Some(("GET", "http://example.com/login"))),
        BankingNavigationAction::Continue
    );
    assert_eq!(
        banking_navigation_action(true, true, Some(("GET", "https://example.com/login"))),
        BankingNavigationAction::Continue
    );
    assert_eq!(
        banking_navigation_action(true, true, Some(("GET", "http://Example.com:80/a?b=1"))),
        BankingNavigationAction::Upgrade("https://example.com/a?b=1".to_string())
    );
    assert_eq!(
        banking_navigation_action(true, true, Some(("GET", "HTTP://Bank.Example:80/a?b=1"))),
        BankingNavigationAction::Upgrade("https://bank.example/a?b=1".to_string())
    );
    assert_eq!(
        banking_navigation_action(true, true, Some(("GET", "http://bank.example:8080/path"))),
        BankingNavigationAction::Upgrade("https://bank.example:8080/path".to_string())
    );
    assert_eq!(
        banking_navigation_action(true, true, Some(("GET", "  http://bank.example/x  "))),
        BankingNavigationAction::Upgrade("https://bank.example/x".to_string())
    );
    assert_banking_block(
        banking_navigation_action(true, true, Some(("GET", "http://[invalid"))),
        "malformed plain-HTTP",
    );
    assert_banking_block(
        banking_navigation_action(true, true, Some(("GET", "http://"))),
        "malformed plain-HTTP",
    );
}

#[test]
fn banking_navigation_blocks_missing_request_empty_url_and_non_get_http() {
    assert_banking_block(
        banking_navigation_action(true, true, None),
        "missing request",
    );
    assert_banking_block(
        banking_navigation_action(true, true, Some(("GET", "   \t "))),
        "empty URL",
    );
    assert_banking_block(
        banking_navigation_action(true, true, Some(("POST", "http://bank.example/transfer"))),
        "non-GET plain-HTTP",
    );
    assert_banking_block(
        banking_navigation_action(true, true, Some(("get", "http://bank.example/transfer"))),
        "non-GET plain-HTTP",
    );
    assert_banking_block(
        banking_navigation_action(true, true, Some(("", "http://bank.example/"))),
        "non-GET plain-HTTP",
    );
    // HTTPS still permits non-GET methods (for example a login form POST).
    assert_eq!(
        banking_navigation_action(true, true, Some(("POST", "https://bank.example/transfer"))),
        BankingNavigationAction::Continue
    );
}

#[test]
fn banking_navigation_scheme_allowlist_blocks_unapproved_and_view_source_http() {
    for (url, method) in [
        ("https://bank.example/", "GET"),
        ("https://bank.example/transfer", "POST"),
        ("  https://bank.example/  ", "GET"),
        ("about:blank", "GET"),
        ("ABOUT:BLANK", "GET"),
        ("  about:blank  ", "GET"),
        ("chrome-devtools://devtools/bundled/inspector.html", "GET"),
        ("devtools://devtools/bundled/inspector.html", "GET"),
        ("view-source:https://example.com/", "GET"),
        ("view-source:HTTPS://Example.COM/", "GET"),
    ] {
        assert_eq!(
            banking_navigation_action(true, true, Some((method, url))),
            BankingNavigationAction::Continue,
            "{method} {url} must be allowed in Banking"
        );
    }
    for url in [
        "file:///etc/passwd",
        "data:text/html,<p>bank</p>",
        "chrome://settings",
        "about:srcdoc",
        "about:blank?next=1",
        "view-source:http://example.com",
        "view-source:http://example.com:80/account",
        "view-source:view-source:https://example.com/",
        "view-source:file:///etc/passwd",
        "view-source:not a url",
        "view-source:",
        "javascript:alert(1)",
        "mailto:user@example.com",
        "not a url",
    ] {
        assert_banking_block(
            banking_navigation_action(true, true, Some(("GET", url))),
            if url.starts_with("view-source:") {
                "view-source"
            } else if url == "not a url" {
                "malformed"
            } else {
                "unapproved scheme"
            },
        );
    }
}

#[test]
fn banking_navigation_treats_missing_frame_as_main_frame() {
    assert!(banking_frame_is_main(None));
    assert!(banking_frame_is_main(Some(true)));
    assert!(!banking_frame_is_main(Some(false)));
    let is_main_frame = banking_frame_is_main(None);
    assert_eq!(
        banking_navigation_action(true, is_main_frame, Some(("GET", "http://bank.example/"))),
        BankingNavigationAction::Upgrade("https://bank.example/".to_string())
    );
    assert_banking_block(
        banking_navigation_action(true, is_main_frame, Some(("POST", "http://bank.example/"))),
        "non-GET",
    );
}

#[test]
fn banking_navigation_outcome_seam_returns_event_and_return_code() {
    // Normal tabs continue without any Banking event across every matrix row.
    for request in [
        None,
        Some(("GET", "http://normal.example/")),
        Some(("POST", "http://normal.example/")),
        Some(("GET", "")),
        Some(("GET", "file:///etc/passwd")),
        Some(("GET", "view-source:http://normal.example/")),
    ] {
        let (code, event) = banking_navigation_outcome(false, true, 7, request);
        assert_eq!(code, 0, "normal tab must continue for {request:?}");
        assert!(
            event.is_none(),
            "normal tab must not emit a Banking event for {request:?}"
        );
        let (code, event) = banking_navigation_outcome(true, false, 7, request);
        assert_eq!(code, 0, "non-main-frame must continue for {request:?}");
        assert!(
            event.is_none(),
            "non-main-frame must not emit a Banking event for {request:?}"
        );
    }

    let (code, event) = banking_navigation_outcome(
        true,
        true,
        7,
        Some(("GET", "http://bank.example:80/account")),
    );
    assert_eq!(code, 1);
    match event {
        Some(crate::events::BrowserEvent::BankingHttpsUpgrade { tab_id, url }) => {
            assert_eq!(tab_id, 7);
            assert_eq!(url, "https://bank.example/account");
        }
        other => panic!("expected banking upgrade event, got {other:?}"),
    }

    let (code, event) = banking_navigation_outcome(
        true,
        true,
        7,
        Some(("POST", "http://bank.example/transfer")),
    );
    assert_eq!(code, 1);
    match event {
        Some(crate::events::BrowserEvent::BankingConnectionBlocked {
            tab_id,
            url,
            reason,
        }) => {
            assert_eq!(tab_id, 7);
            assert_eq!(url, "http://bank.example/transfer");
            assert!(reason.contains("non-GET"), "reason: {reason}");
        }
        other => panic!("expected banking blocked event, got {other:?}"),
    }

    let (code, event) = banking_navigation_outcome(true, true, 7, None);
    assert_eq!(code, 1);
    match event {
        Some(crate::events::BrowserEvent::BankingConnectionBlocked {
            tab_id,
            url,
            reason,
        }) => {
            assert_eq!(tab_id, 7);
            assert!(url.is_empty());
            assert!(reason.contains("missing request"), "reason: {reason}");
        }
        other => panic!("expected banking blocked event, got {other:?}"),
    }

    let (code, event) = banking_navigation_outcome(
        true,
        true,
        7,
        Some(("GET", "view-source:http://bank.example/")),
    );
    assert_eq!(code, 1);
    match event {
        Some(crate::events::BrowserEvent::BankingConnectionBlocked {
            tab_id,
            url,
            reason,
        }) => {
            assert_eq!(tab_id, 7);
            assert_eq!(url, "view-source:http://bank.example/");
            assert!(
                reason.contains("plain-HTTP view-source"),
                "reason: {reason}"
            );
        }
        other => panic!("expected banking blocked event, got {other:?}"),
    }

    let (code, event) =
        banking_navigation_outcome(true, true, 7, Some(("GET", "https://bank.example/")));
    assert_eq!(code, 0);
    assert!(event.is_none());
    let (code, event) = banking_navigation_outcome(
        true,
        true,
        7,
        Some(("GET", "view-source:https://bank.example/")),
    );
    assert_eq!(code, 0);
    assert!(event.is_none());
}

#[test]
fn upgrade_http_to_https_preserves_path_and_rejects_non_http() {
    assert_eq!(
        upgrade_http_to_https("http://bank.example/sign-in?next=1"),
        Some("https://bank.example/sign-in?next=1".to_string())
    );
    assert_eq!(
        upgrade_http_to_https("http://bank.example:8080/path"),
        Some("https://bank.example:8080/path".to_string())
    );
    assert_eq!(upgrade_http_to_https("https://bank.example/"), None);
    assert_eq!(upgrade_http_to_https("about:blank"), None);
    assert_eq!(upgrade_http_to_https("not a url"), None);
}

#[test]
fn tab_request_handler_upgrades_banking_main_frame_http_get() {
    let (sender, rx) = handler_test_sender();
    let handler = TabRequestHandler::for_test(21, sender, true);
    let code =
        handler.decide_before_browse(Some(true), Some(("GET", "http://bank.example:80/account")));
    assert_eq!(code, 1);
    let events = drain_handler_events(&rx);
    assert_eq!(events.len(), 1);
    match &events[0] {
        BrowserEvent::BankingHttpsUpgrade { tab_id, url } => {
            assert_eq!(*tab_id, 21);
            assert_eq!(url, "https://bank.example/account");
        }
        other => panic!("expected banking upgrade event, got {other:?}"),
    }
}

#[test]
fn tab_request_handler_treats_missing_frame_as_main_frame() {
    let (sender, rx) = handler_test_sender();
    let handler = TabRequestHandler::for_test(22, sender, true);

    let code = handler.decide_before_browse(None, Some(("GET", "http://bank.example/login")));
    assert_eq!(code, 1);
    let events = drain_handler_events(&rx);
    assert_eq!(events.len(), 1);
    match &events[0] {
        BrowserEvent::BankingHttpsUpgrade { tab_id, url } => {
            assert_eq!(*tab_id, 22);
            assert_eq!(url, "https://bank.example/login");
        }
        other => panic!("expected banking upgrade event, got {other:?}"),
    }

    let code = handler.decide_before_browse(None, Some(("POST", "http://bank.example/transfer")));
    assert_eq!(code, 1);
    let events = drain_handler_events(&rx);
    assert_eq!(events.len(), 1);
    match &events[0] {
        BrowserEvent::BankingConnectionBlocked {
            tab_id,
            url,
            reason,
        } => {
            assert_eq!(*tab_id, 22);
            assert_eq!(url, "http://bank.example/transfer");
            assert!(reason.contains("non-GET"), "reason: {reason}");
        }
        other => panic!("expected banking blocked event, got {other:?}"),
    }
}

#[test]
fn tab_request_handler_blocks_banking_missing_request() {
    let (sender, rx) = handler_test_sender();
    let handler = TabRequestHandler::for_test(23, sender, true);
    let code = handler.decide_before_browse(Some(true), None);
    assert_eq!(code, 1);
    let events = drain_handler_events(&rx);
    assert_eq!(events.len(), 1);
    match &events[0] {
        BrowserEvent::BankingConnectionBlocked {
            tab_id,
            url,
            reason,
        } => {
            assert_eq!(*tab_id, 23);
            assert!(url.is_empty());
            assert!(reason.contains("missing request"), "reason: {reason}");
        }
        other => panic!("expected banking blocked event, got {other:?}"),
    }
}

#[test]
fn tab_request_handler_certificate_error_blocks_only_banking() {
    let (sender, rx) = handler_test_sender();
    let bank = TabRequestHandler::for_test(24, sender.clone(), true);
    let code = bank.decide_certificate_error(
        Errorcode::CERT_COMMON_NAME_INVALID,
        Some("https://bank.example/"),
    );
    assert_eq!(code, 0);
    let events = drain_handler_events(&rx);
    assert_eq!(events.len(), 1);
    match &events[0] {
        BrowserEvent::BankingConnectionBlocked {
            tab_id,
            url,
            reason,
        } => {
            assert_eq!(*tab_id, 24);
            assert_eq!(url, "https://bank.example/");
            assert!(reason.contains("insecure connection"), "reason: {reason}");
        }
        other => panic!("expected banking blocked event, got {other:?}"),
    }

    let non_bank = TabRequestHandler::for_test(240, sender, false);
    let code = non_bank.decide_certificate_error(
        Errorcode::CERT_COMMON_NAME_INVALID,
        Some("https://example.com/"),
    );
    assert_eq!(code, 0);
    assert!(
        drain_handler_events(&rx).is_empty(),
        "non-Banking certificate errors must not emit Banking events"
    );
}

#[test]
fn tab_request_handler_callbacks_fail_closed_for_missing_cef_inputs() {
    let (sender, rx) = handler_test_sender();
    let handler = TabRequestHandler::for_test(25, sender, true);

    let code = handler.on_before_browse(None, None, None, 0, 0);
    assert_eq!(code, 1);
    let events = drain_handler_events(&rx);
    assert_eq!(events.len(), 1);
    match &events[0] {
        BrowserEvent::BankingConnectionBlocked {
            tab_id,
            url,
            reason,
        } => {
            assert_eq!(*tab_id, 25);
            assert!(url.is_empty());
            assert!(reason.contains("missing request"), "reason: {reason}");
        }
        other => panic!("expected banking blocked event, got {other:?}"),
    }

    let code = handler.on_certificate_error(None, Errorcode::CERT_DATE_INVALID, None, None, None);
    assert_eq!(code, 0);
    let events = drain_handler_events(&rx);
    assert_eq!(events.len(), 1);
    match &events[0] {
        BrowserEvent::BankingConnectionBlocked {
            tab_id,
            url,
            reason,
        } => {
            assert_eq!(*tab_id, 25);
            assert!(url.is_empty());
            assert!(reason.contains("insecure connection"), "reason: {reason}");
        }
        other => panic!("expected banking blocked event, got {other:?}"),
    }
}

#[test]
fn certificate_error_event_only_blocks_banking_tabs() {
    assert!(certificate_error_event(false, 7, "https://example.com", "reason").is_none());
    let event = certificate_error_event(true, 7, "https://bank.example", "certificate error")
        .expect("banking event");
    match event {
        crate::events::BrowserEvent::BankingConnectionBlocked {
            tab_id,
            url,
            reason,
        } => {
            assert_eq!(tab_id, 7);
            assert_eq!(url, "https://bank.example");
            assert_eq!(reason, "certificate error");
        }
        other => panic!("unexpected event: {other:?}"),
    }
}

#[test]
fn main_frame_navigations_are_never_blocked() {
    assert!(!adblock_applies_to("main_frame"));
    for resource_type in [
        "script",
        "image",
        "stylesheet",
        "xmlhttprequest",
        "sub_frame",
        "media",
        "font",
        "other",
    ] {
        assert!(
            adblock_applies_to(resource_type),
            "{resource_type} should still be filterable"
        );
    }
}

fn starter_engine() -> adblock::Engine {
    let mut filter_set = adblock::lists::FilterSet::default();
    filter_set.add_filter_list(
        STARTER_RULES.join("\n"),
        adblock::lists::ParseOptions::default(),
    );
    adblock::Engine::new_with_filter_set(filter_set)
}

#[test]
fn starter_rules_block_known_trackers() {
    let engine = starter_engine();

    for (url, source) in [
        (
            "https://doubleclick.net/pagead/ad.js",
            "https://example.com/",
        ),
        (
            "https://www.google-analytics.com/analytics.js",
            "https://example.com/",
        ),
        (
            "https://adnxs.com/ads?callback=1",
            "https://news.example.org/",
        ),
        ("https://facebook.com/tr?ev=PageView", "https://blog.test/"),
    ] {
        let request = Request::new(url, source, "script", "GET")
            .unwrap_or_else(|err| panic!("valid test request {url}: {err:?}"));
        let result = engine.check_network_request(&request);
        assert!(result.filter.is_some(), "expected block for {url}");
        assert!(result.exception.is_none(), "unexpected exception for {url}");
    }
}

#[test]
fn starter_rules_allow_first_party_resources() {
    let engine = starter_engine();
    let request = Request::new(
        "https://example.com/app.js",
        "https://example.com/",
        "script",
        "GET",
    )
    .expect("valid first-party request");
    let result = engine.check_network_request(&request);
    assert!(result.filter.is_none());
    assert!(result.exception.is_none());
}

#[test]
fn release_filter_paths_do_not_include_manifest_dir() {
    let exe = Path::new("/opt/kasumi");
    let manifest = Path::new("/home/dev/repo");
    let release = filter_list_candidates("easylist.txt", Some(exe), None);
    assert_eq!(release, vec![exe.join("assets/filters/easylist.txt")]);
    let debug = filter_list_candidates("easylist.txt", Some(exe), Some(manifest));
    assert_eq!(debug.len(), 2);
    assert!(debug[1].starts_with(manifest));
    assert!(filter_list_candidates("easylist.txt", None, None).is_empty());
}

#[test]
fn filter_list_reads_are_bounded_and_single_file() {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let directory = std::env::temp_dir().join(format!(
        "kasumi-adblock-test-{}-{unique}",
        std::process::id()
    ));
    std::fs::create_dir_all(&directory).expect("temp dir");
    let path = directory.join("rules.txt");
    std::fs::write(&path, b"||ads.example^").expect("write rules");
    assert_eq!(
        read_filter_list_limited(&path, 64)
            .expect("read")
            .as_deref(),
        Some("||ads.example^")
    );
    assert_eq!(
        read_filter_list_limited(&path, 4).expect("over limit"),
        None
    );
    assert_eq!(
        read_filter_list_limited(&directory.join("missing.txt"), 64).expect("missing"),
        None
    );
    assert!(MAX_FILTER_LIST_BYTES >= 1024);
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn internal_views_route_through_the_tab_manager_too() {
    for dangerous in [
        "view-source:https://example.com/",
        "devtools://devtools/bundled/inspector.html",
        "javascript:alert(1)",
        "file:///etc/passwd",
        "data:text/html,hi",
    ] {
        assert_eq!(
            route_open_url(dangerous, WindowOpenDisposition::NEW_FOREGROUND_TAB),
            None,
            "popup route must reject {dangerous}"
        );
    }
    assert_eq!(
        route_open_url("about:blank", WindowOpenDisposition::NEW_FOREGROUND_TAB),
        Some(("about:blank".to_string(), false))
    );
    assert_eq!(
        route_open_url("https://example.com/", WindowOpenDisposition::CURRENT_TAB),
        None
    );
}

#[test]
fn route_open_url_handles_popup_window_and_unknown_dispositions() {
    for disposition in [
        WindowOpenDisposition::NEW_POPUP,
        WindowOpenDisposition::NEW_WINDOW,
        WindowOpenDisposition::NEW_FOREGROUND_TAB,
    ] {
        assert_eq!(
            route_open_url("https://example.com/", disposition),
            Some(("https://example.com/".to_string(), false))
        );
    }
    assert_eq!(
        route_open_url(
            "https://example.com/",
            WindowOpenDisposition::NEW_BACKGROUND_TAB
        ),
        Some(("https://example.com/".to_string(), true))
    );
    for disposition in [
        WindowOpenDisposition::CURRENT_TAB,
        WindowOpenDisposition::SINGLETON_TAB,
        WindowOpenDisposition::SWITCH_TO_TAB,
        WindowOpenDisposition::UNKNOWN,
        WindowOpenDisposition::SAVE_TO_DISK,
    ] {
        assert_eq!(route_open_url("https://example.com/", disposition), None);
    }
    assert_eq!(route_open_url("", WindowOpenDisposition::NEW_POPUP), None);
}

#[test]
fn bounded_filter_reader_rejects_empty_invalid_and_directories() {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let directory = std::env::temp_dir().join(format!(
        "kasumi-adblock-reader-{}-{unique}",
        std::process::id()
    ));
    std::fs::create_dir_all(&directory).expect("temp dir");

    let empty = directory.join("empty.txt");
    std::fs::write(&empty, b"").expect("empty rules");
    assert_eq!(
        read_filter_list_limited(&empty, 64).expect("empty read"),
        None
    );

    let invalid_utf8 = directory.join("invalid.txt");
    std::fs::write(&invalid_utf8, [0xff, 0xfe, 0xfd]).expect("invalid utf8");
    assert!(read_filter_list_limited(&invalid_utf8, 64).is_err());

    let subdir = directory.join("rules-dir");
    std::fs::create_dir_all(&subdir).expect("rules dir");
    match read_filter_list_limited(&subdir, 64) {
        Ok(None) | Err(_) => {}
        Ok(Some(_)) => panic!("directory must not be read as rules"),
    }

    assert_eq!(
        read_filter_list_limited(&directory.join("missing.txt"), 64).expect("missing"),
        None
    );
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn malformed_urls_do_not_panic() {
    let engine = create_adblock_engine();
    assert!(Request::new("not a url", "https://example.com/", "script", "GET").is_err());
    // Defensive check: a valid but unmatched query must not panic.
    let request = Request::new(
        "https://example.com/",
        "https://example.com/",
        "other",
        "GET",
    )
    .expect("valid unmatched request");
    let _ = engine.check_network_request(&request);
}

fn shipped_filter_list(name: &str) -> Vec<u8> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("assets/filters")
        .join(name);
    std::fs::read(&path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()))
}

fn temp_filter_dir(prefix: &str) -> std::path::PathBuf {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    std::env::temp_dir().join(format!("kasumi-{prefix}-{}-{unique}", std::process::id()))
}

#[test]
fn filter_list_hash_accepts_pinned_lists_and_rejects_mutations() {
    let pinned = [
        ("easylist.txt", env!("KASUMI_EASYLIST_SHA256")),
        ("easyprivacy.txt", env!("KASUMI_EASYPRIVACY_SHA256")),
    ];
    for (name, expected_hash) in pinned {
        assert!(
            !expected_hash.is_empty(),
            "build script must pin the {name} SHA-256"
        );
        let content = shipped_filter_list(name);
        assert_eq!(crate::sha256::sha256_hex(&content), expected_hash);
        assert!(
            filter_list_hash_matches(name, &content),
            "{name} must match its compile-time pin"
        );

        let mut appended = content.clone();
        appended.extend_from_slice(b"\n||mutated.example^");
        assert!(
            !filter_list_hash_matches(name, &appended),
            "appended {name} must be rejected"
        );

        let mut flipped = content.clone();
        if let Some(byte) = flipped.get_mut(content.len() / 2) {
            *byte ^= 0x01;
        }
        assert!(
            !filter_list_hash_matches(name, &flipped),
            "flipped-byte {name} must be rejected"
        );
    }
    assert!(!filter_list_hash_matches("unknown.txt", b"||ads.example^"));
    assert!(!filter_list_hash_matches("easylist.txt", b""));
}

#[test]
fn filter_loader_accepts_pinned_candidates_and_rejects_mutated_or_unknown_ones() {
    let directory = temp_filter_dir("adblock-pin");
    let filter_dir = directory.join("assets/filters");
    std::fs::create_dir_all(&filter_dir).expect("create filter dir");
    std::fs::write(
        filter_dir.join("easylist.txt"),
        shipped_filter_list("easylist.txt"),
    )
    .expect("write pinned list");

    let candidates = filter_list_candidates("easylist.txt", Some(&directory), None);
    let mut filter_set = FilterSet::default();
    assert!(
        load_filter_list_from_candidates(
            "easylist.txt",
            &candidates,
            &mut filter_set,
            ParseOptions::default()
        ),
        "pinned list must load"
    );
    let engine = adblock::Engine::new_with_filter_set(filter_set);
    let request = Request::new(
        "https://ad.doubleclick.net/pagead/ad.js",
        "https://example.com/",
        "script",
        "GET",
    )
    .expect("valid request");
    assert!(
        engine.check_network_request(&request).filter.is_some(),
        "verified list rules must be active"
    );

    let mut mutated = shipped_filter_list("easylist.txt");
    mutated.extend_from_slice(b"\n||mutated.example^");
    std::fs::write(filter_dir.join("easylist.txt"), &mutated).expect("write mutated list");
    let mut mutated_set = FilterSet::default();
    assert!(
        !load_filter_list_from_candidates(
            "easylist.txt",
            &candidates,
            &mut mutated_set,
            ParseOptions::default()
        ),
        "mutated list must be refused"
    );
    let mutated_engine = adblock::Engine::new_with_filter_set(mutated_set);
    assert!(
        mutated_engine
            .check_network_request(&request)
            .filter
            .is_none(),
        "refused list must not add rules"
    );

    std::fs::write(
        filter_dir.join("unknown.txt"),
        shipped_filter_list("easylist.txt"),
    )
    .expect("write unknown list");
    let unknown_candidates = filter_list_candidates("unknown.txt", Some(&directory), None);
    let mut unknown_set = FilterSet::default();
    assert!(
        !load_filter_list_from_candidates(
            "unknown.txt",
            &unknown_candidates,
            &mut unknown_set,
            ParseOptions::default()
        ),
        "unknown list names have no pin and must be refused"
    );

    // First candidate (mutated) is refused; second candidate (pinned) loads.
    std::fs::write(
        filter_dir.join("easylist.txt"),
        shipped_filter_list("easylist.txt"),
    )
    .expect("restore pinned list");
    let mutated_exe = directory.join("mutated-exe");
    let mutated_exe_filters = mutated_exe.join("assets/filters");
    std::fs::create_dir_all(&mutated_exe_filters).expect("create mutated exe filter dir");
    std::fs::write(mutated_exe_filters.join("easylist.txt"), &mutated)
        .expect("write mutated exe list");
    let fallthrough_candidates =
        filter_list_candidates("easylist.txt", Some(&mutated_exe), Some(&directory));
    let mut fallthrough_set = FilterSet::default();
    assert!(
        load_filter_list_from_candidates(
            "easylist.txt",
            &fallthrough_candidates,
            &mut fallthrough_set,
            ParseOptions::default()
        ),
        "a later pinned candidate must still load after a rejected one"
    );
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn first_party_url_store_reclaims_retired_strings_without_readers() {
    let url = FirstPartyUrl::new("https://example.com/0");
    let freed = url.freed_allocations_handle();
    assert_eq!(url.snapshot(), "https://example.com/0");
    assert_eq!(url.retained_allocations(), 1);
    assert_eq!(freed.load(Ordering::Relaxed), 0);

    for i in 1..=256 {
        let next = format!("https://example.com/{i}");
        url.store(&next);
        assert_eq!(url.snapshot(), next);
        assert_eq!(
            url.retained_allocations(),
            1,
            "old strings must be reclaimed on a later store"
        );
    }
    assert_eq!(freed.load(Ordering::Relaxed), 256);
    drop(url);
    assert_eq!(freed.load(Ordering::Relaxed), 257);
}

#[test]
fn first_party_url_defers_reclamation_while_readers_are_active() {
    let url = FirstPartyUrl::new("https://example.com/a");
    let freed = url.freed_allocations_handle();
    // Simulate an in-flight reader that already loaded the old pointer.
    url.readers.fetch_add(1, Ordering::SeqCst);
    url.store("https://example.com/b");
    assert_eq!(url.retained_allocations(), 2);
    assert_eq!(freed.load(Ordering::Relaxed), 0);
    url.store("https://example.com/c");
    assert_eq!(url.retained_allocations(), 3);
    assert_eq!(freed.load(Ordering::Relaxed), 0);

    // Releasing the reader lets the next store reclaim every retired string.
    url.readers.fetch_sub(1, Ordering::Release);
    url.store("https://example.com/d");
    assert_eq!(url.retained_allocations(), 1);
    assert_eq!(freed.load(Ordering::Relaxed), 3);
    assert_eq!(url.snapshot(), "https://example.com/d");
    drop(url);
    assert_eq!(freed.load(Ordering::Relaxed), 4);
}

#[test]
fn first_party_url_concurrent_store_and_snapshot_is_safe_and_bounded() {
    let url = FirstPartyUrl::new("https://example.com/seed/path");
    let freed = url.freed_allocations_handle();
    let readers = 4usize;
    let reader_iterations = 4_000usize;
    let writer_iterations = 1_500usize;
    let barrier = Arc::new(Barrier::new(readers + 1));

    std::thread::scope(|scope| {
        for _ in 0..readers {
            let url = &url;
            let barrier = Arc::clone(&barrier);
            scope.spawn(move || {
                barrier.wait();
                for _ in 0..reader_iterations {
                    let snapshot = url.snapshot();
                    assert!(!snapshot.is_empty(), "snapshot must never be empty");
                    let rest = snapshot
                        .strip_prefix("https://example.com/")
                        .unwrap_or_else(|| panic!("corrupt snapshot {snapshot:?}"));
                    if rest == "seed/path" {
                        continue;
                    }
                    let index = rest
                        .strip_suffix("/path")
                        .and_then(|value| value.parse::<usize>().ok())
                        .unwrap_or_else(|| panic!("torn snapshot {snapshot:?}"));
                    assert!(index < writer_iterations);
                }
            });
        }
        {
            let url = &url;
            let barrier = Arc::clone(&barrier);
            scope.spawn(move || {
                barrier.wait();
                for i in 0..writer_iterations {
                    url.store(&format!("https://example.com/{i}/path"));
                }
            });
        }
    });

    // Once the readers have joined, one more store must reclaim everything
    // retired while they were active.
    url.store("https://example.com/final/path");
    assert_eq!(url.retained_allocations(), 1);
    assert_eq!(url.snapshot(), "https://example.com/final/path");
    assert_eq!(freed.load(Ordering::Relaxed), writer_iterations + 1);
    drop(url);
    assert_eq!(freed.load(Ordering::Relaxed), writer_iterations + 2);
}
