use super::{
    adblock_applies_to, begin_reputation_check_request, create_adblock_engine,
    create_tab_request_handler, effective_tab_adblock_enabled, filter_list_candidates,
    filter_list_hash_matches, load_filter_list_from_candidates, map_resource_type,
    read_filter_list_limited, route_open_url, route_open_urlfrom_tab_request,
    should_defer_main_frame_to_reputation, FirstPartyUrl, TabRequestHandler, MAX_FILTER_LIST_BYTES,
    STARTER_RULES,
};
use crate::events::{
    BrowserEvent, BrowserEventSender, QueuedBrowserEvent, ReputationCheckCallback,
    TestReputationCheckCallback,
};
use adblock::lists::{FilterSet, ParseOptions};
use adblock::request::Request;
use cef::{Errorcode, ImplRequestHandler, ResourceType, ReturnValue, WindowOpenDisposition};
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Barrier};

fn borrowed_cef_string(value: &str, buffer: &mut Vec<u16>) -> cef::CefString {
    *buffer = value.encode_utf16().collect();
    let borrowed = cef::sys::_cef_string_utf16_t {
        str_: buffer.as_mut_ptr(),
        length: buffer.len(),
        dtor: None,
    };
    cef::CefString::from(borrowed)
}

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
fn settings_access_request_handler_cancels_unsupported_chrome_pages() {
    let (sender, rx) = handler_test_sender();
    let handler = TabRequestHandler::for_test_with_generation(27, 42, sender.clone(), false);

    let code = handler.decide_before_browse(Some(true), Some(("GET", "chrome://settings")));
    assert_eq!(code, 1);
    let events = drain_handler_events(&rx);
    assert_eq!(events.len(), 1);
    match &events[0] {
        BrowserEvent::ChromePageUnsupported {
            tab_id,
            url,
            generation,
        } => {
            assert_eq!(*tab_id, 27);
            assert_eq!(url, "chrome://settings");
            assert_eq!(*generation, 42);
        }
        other => panic!("expected ChromePageUnsupported event, got {other:?}"),
    }

    let code = handler.decide_before_browse(None, Some(("GET", "chrome://extensions/")));
    assert_eq!(code, 1);
    let events = drain_handler_events(&rx);
    assert_eq!(events.len(), 1);
    assert!(matches!(
        &events[0],
        BrowserEvent::ChromePageUnsupported { tab_id: 27, url, generation: 42 }
            if url == "chrome://extensions/"
    ));
}

#[test]
fn settings_access_request_handler_allows_supported_chrome_pages_and_subframes() {
    let (sender, rx) = handler_test_sender();
    let handler = TabRequestHandler::for_test_with_generation(28, 43, sender, false);

    for url in [
        "chrome://gpu/",
        "chrome://net-internals/#events",
        "chrome://version/",
    ] {
        let code = handler.decide_before_browse(Some(true), Some(("GET", url)));
        assert_eq!(code, 0, "supported chrome page must pass: {url}");
        let events = drain_handler_events(&rx);
        assert_eq!(
            events.len(),
            1,
            "supported chrome page navigation must announce its pending target: {url}"
        );
        assert!(matches!(
            &events[0],
            BrowserEvent::ChromePageNavigationStarted {
                tab_id: 28,
                url: event_url,
                generation: 43,
            } if event_url == url
        ));
    }

    // Subframe navigations are not top-level chrome:// page requests.
    let code = handler.decide_before_browse(Some(false), Some(("GET", "chrome://settings")));
    assert_eq!(code, 0);
    assert!(drain_handler_events(&rx).is_empty());

    // Ordinary web navigations and missing requests are unchanged.
    let code = handler.decide_before_browse(Some(true), Some(("GET", "https://example.com/")));
    assert_eq!(code, 0);
    let code = handler.decide_before_browse(Some(true), None);
    assert_eq!(code, 0);
    assert!(drain_handler_events(&rx).is_empty());
}

#[test]
fn settings_access_banking_outcome_precedes_chrome_page_interception() {
    let (sender, rx) = handler_test_sender();
    let banking = TabRequestHandler::for_test_with_generation(29, 44, sender, true);

    // Banking plain-HTTP GET still upgrades first.
    let code =
        banking.decide_before_browse(Some(true), Some(("GET", "http://bank.example/account")));
    assert_eq!(code, 1);
    let events = drain_handler_events(&rx);
    assert_eq!(events.len(), 1);
    assert!(matches!(
        &events[0],
        BrowserEvent::BankingHttpsUpgrade { tab_id: 29, url }
            if url == "https://bank.example/account"
    ));

    // Banking's unapproved-scheme block wins over the chrome-page event.
    let code = banking.decide_before_browse(Some(true), Some(("GET", "chrome://settings")));
    assert_eq!(code, 1);
    let events = drain_handler_events(&rx);
    assert_eq!(events.len(), 1);
    assert!(matches!(
        &events[0],
        BrowserEvent::BankingConnectionBlocked { tab_id: 29, url, reason }
            if url == "chrome://settings" && reason.contains("unapproved scheme")
    ));
    assert!(
        events
            .iter()
            .all(|event| !matches!(event, BrowserEvent::ChromePageUnsupported { .. })),
        "Banking policy must return before chrome page classification"
    );
}

#[test]
fn settings_access_unsupported_chrome_popup_targets_route_or_explain() {
    assert_eq!(
        route_open_url(
            "chrome://settings",
            WindowOpenDisposition::NEW_FOREGROUND_TAB
        ),
        Some(("chrome://settings".to_string(), false))
    );
    assert_eq!(
        route_open_url(
            "chrome://extensions/",
            WindowOpenDisposition::NEW_BACKGROUND_TAB
        ),
        Some(("chrome://extensions/".to_string(), true))
    );
    assert_eq!(
        route_open_url("chrome://gpu/", WindowOpenDisposition::NEW_FOREGROUND_TAB),
        Some(("chrome://gpu/".to_string(), false))
    );
    assert_eq!(
        route_open_url("chrome://settings", WindowOpenDisposition::CURRENT_TAB),
        None
    );
    assert_eq!(
        route_open_url("chrome://gpu/", WindowOpenDisposition::CURRENT_TAB),
        None
    );

    let (sender, rx) = handler_test_sender();
    let handler = TabRequestHandler::for_test_with_generation(30, 45, sender, false);

    let mut settings_buf = Vec::new();
    let settings = borrowed_cef_string("chrome://settings", &mut settings_buf);
    let code = handler.on_open_urlfrom_tab(
        None,
        None,
        Some(&settings),
        WindowOpenDisposition::NEW_FOREGROUND_TAB,
        1,
    );
    assert_eq!(code, 1);
    let events = drain_handler_events(&rx);
    assert_eq!(events.len(), 1);
    assert!(matches!(
        &events[0],
        BrowserEvent::OpenUrlFromTab {
            tab_id: 30,
            url,
            background: false,
        } if url == "chrome://settings"
    ));

    let mut extensions_buf = Vec::new();
    let extensions = borrowed_cef_string("chrome://extensions/", &mut extensions_buf);
    let code = handler.on_open_urlfrom_tab(
        None,
        None,
        Some(&extensions),
        WindowOpenDisposition::NEW_BACKGROUND_TAB,
        1,
    );
    assert_eq!(code, 1);
    let events = drain_handler_events(&rx);
    assert_eq!(events.len(), 1);
    assert!(matches!(
        &events[0],
        BrowserEvent::OpenUrlFromTab {
            tab_id: 30,
            url,
            background: true,
        } if url == "chrome://extensions/"
    ));

    // Supported chrome targets route to new tabs through the normal path.
    let mut gpu_buf = Vec::new();
    let gpu = borrowed_cef_string("chrome://gpu/", &mut gpu_buf);
    let code = handler.on_open_urlfrom_tab(
        None,
        None,
        Some(&gpu),
        WindowOpenDisposition::NEW_FOREGROUND_TAB,
        1,
    );
    assert_eq!(code, 1);
    let events = drain_handler_events(&rx);
    assert_eq!(events.len(), 1);
    assert!(matches!(
        &events[0],
        BrowserEvent::OpenUrlFromTab {
            tab_id: 30,
            url,
            background: false,
        } if url == "chrome://gpu/"
    ));

    // A disposition without a new-tab mapping explains unsupported chrome on
    // the source tab but keeps supported chrome non-cancelled/no-event.
    let mut settings_buf = Vec::new();
    let settings = borrowed_cef_string("chrome://settings", &mut settings_buf);
    let code = handler.on_open_urlfrom_tab(
        None,
        None,
        Some(&settings),
        WindowOpenDisposition::CURRENT_TAB,
        1,
    );
    assert_eq!(code, 1);
    let events = drain_handler_events(&rx);
    assert_eq!(events.len(), 1);
    assert!(matches!(
        &events[0],
        BrowserEvent::ChromePageUnsupported {
            tab_id: 30,
            url,
            generation: 45,
        } if url == "chrome://settings"
    ));

    let mut gpu_buf = Vec::new();
    let gpu = borrowed_cef_string("chrome://gpu/", &mut gpu_buf);
    let code = handler.on_open_urlfrom_tab(
        None,
        None,
        Some(&gpu),
        WindowOpenDisposition::CURRENT_TAB,
        1,
    );
    assert_eq!(code, 0);
    let code = handler.on_open_urlfrom_tab(
        None,
        None,
        None,
        WindowOpenDisposition::NEW_FOREGROUND_TAB,
        1,
    );
    assert_eq!(code, 0);
    assert!(drain_handler_events(&rx).is_empty());
}

#[test]
fn settings_access_create_tab_request_handler_records_distinct_wiring() {
    let (sender, rx) = handler_test_sender();
    let handler = create_tab_request_handler(
        71,
        72,
        sender,
        create_adblock_engine(),
        Arc::new(std::sync::atomic::AtomicBool::new(false)),
        Arc::new(std::sync::atomic::AtomicBool::new(false)),
        FirstPartyUrl::new("https://example.test/"),
        false,
    );
    let mut settings_buf = Vec::new();
    let settings = borrowed_cef_string("chrome://settings", &mut settings_buf);
    let code = handler.on_open_urlfrom_tab(
        None,
        None,
        Some(&settings),
        WindowOpenDisposition::CURRENT_TAB,
        1,
    );
    assert_eq!(code, 1);
    let events = drain_handler_events(&rx);
    assert!(
        events.iter().any(|event| matches!(
            event,
            BrowserEvent::ChromePageUnsupported {
                tab_id: 71,
                url,
                generation: 72,
            } if url == "chrome://settings"
        )),
        "constructed handler must emit its own tab_id/generation: {events:?}"
    );
}

#[test]
fn settings_access_banking_popup_routes_emit_banking_block_not_tabs() {
    let (sender, rx) = handler_test_sender();
    let handler = TabRequestHandler::for_test_with_generation(34, 49, sender, true);
    let mut gpu_buf = Vec::new();
    let gpu = borrowed_cef_string("chrome://gpu/", &mut gpu_buf);
    for disposition in [
        WindowOpenDisposition::NEW_FOREGROUND_TAB,
        WindowOpenDisposition::NEW_BACKGROUND_TAB,
        WindowOpenDisposition::CURRENT_TAB,
    ] {
        let code = handler.on_open_urlfrom_tab(None, None, Some(&gpu), disposition, 1);
        assert_eq!(code, 1);
        let events = drain_handler_events(&rx);
        assert!(
            events
                .iter()
                .all(|event| !matches!(event, BrowserEvent::OpenUrlFromTab { .. })),
            "Banking popup must not create a tab for {disposition:?}: {events:?}"
        );
        assert!(
            events.iter().any(|event| matches!(
                event,
                BrowserEvent::BankingConnectionBlocked { tab_id: 34, url, reason }
                    if url == "chrome://gpu/" && reason.contains("unapproved scheme")
            )),
            "Banking popup must emit BankingConnectionBlocked for {disposition:?}: {events:?}"
        );
    }
}

#[test]
fn settings_access_oversized_unsupported_chrome_events_are_bounded() {
    let (sender, rx) = handler_test_sender();
    let handler = TabRequestHandler::for_test_with_generation(35, 50, sender, false);
    let huge = format!("chrome://{}", "u".repeat(10_000));
    let code = handler.decide_before_browse(Some(true), Some(("GET", &huge)));
    assert_eq!(code, 1);
    let events = drain_handler_events(&rx);
    assert_eq!(events.len(), 1);
    match &events[0] {
        BrowserEvent::ChromePageUnsupported { url, .. } => {
            assert!(url.chars().count() <= crate::browser::chrome_pages::MAX_CHROME_URL_CHARS);
            assert!(url.starts_with("chrome://"));
        }
        other => panic!("expected bounded ChromePageUnsupported, got {other:?}"),
    }
}

#[test]
fn settings_access_current_tab_fallback_rejects_oversized_and_nul_chrome_urls() {
    let (sender, rx) = handler_test_sender();
    let oversized = format!("chrome://settings/{}", "a".repeat(5000));
    assert_eq!(
        route_open_urlfrom_tab_request(
            36,
            51,
            false,
            Some(&oversized),
            WindowOpenDisposition::CURRENT_TAB,
            &sender,
        ),
        0
    );
    let nul = "chrome://settings\0x";
    assert_eq!(
        route_open_urlfrom_tab_request(
            36,
            51,
            false,
            Some(nul),
            WindowOpenDisposition::CURRENT_TAB,
            &sender,
        ),
        0
    );
    assert!(drain_handler_events(&rx).is_empty());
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

#[test]
fn tab_request_handler_suppresses_subresource_certificate_error_event() {
    let (sender, rx) = handler_test_sender();
    let bank = TabRequestHandler::for_test(26, sender, true);
    let code = bank.decide_certificate_error_for_scope(
        Errorcode::CERT_DATE_INVALID,
        Some("https://cdn.bank.example/image.png"),
        false,
    );
    assert_eq!(code, 0);
    assert!(
        drain_handler_events(&rx).is_empty(),
        "a subresource certificate error must not emit a top-level Banking event or toast"
    );
}

#[test]
fn only_main_frame_http_s_navigations_defer_to_reputation() {
    assert!(should_defer_main_frame_to_reputation(
        ResourceType::MAIN_FRAME,
        "https://malware.fixture.test/path"
    ));
    assert!(should_defer_main_frame_to_reputation(
        ResourceType::MAIN_FRAME,
        "http://malware.fixture.test/path"
    ));
    assert!(!should_defer_main_frame_to_reputation(
        ResourceType::MAIN_FRAME,
        "about:blank"
    ));
    assert!(!should_defer_main_frame_to_reputation(
        ResourceType::MAIN_FRAME,
        "chrome://settings"
    ));
    assert!(!should_defer_main_frame_to_reputation(
        ResourceType::MAIN_FRAME,
        "view-source:https://example.test/"
    ));
    assert!(!should_defer_main_frame_to_reputation(
        ResourceType::MAIN_FRAME,
        "not a url"
    ));
    assert!(!should_defer_main_frame_to_reputation(
        ResourceType::SUB_FRAME,
        "https://malware.fixture.test/frame"
    ));
    assert!(!should_defer_main_frame_to_reputation(
        ResourceType::SCRIPT,
        "https://malware.fixture.test/script.js"
    ));
    assert!(!should_defer_main_frame_to_reputation(
        ResourceType::XHR,
        "https://malware.fixture.test/api"
    ));
}

#[test]
fn main_frame_reputation_handler_emits_async_request_with_generation() {
    let (sender, rx) = handler_test_sender();
    let callback = TestReputationCheckCallback::default();
    let value = begin_reputation_check_request(
        41,
        1,
        &sender,
        "https://malware.fixture.test/path",
        Some(ReputationCheckCallback::Test(callback.clone())),
    );
    assert_eq!(value.get_raw(), ReturnValue::CONTINUE_ASYNC.get_raw());
    let events = drain_handler_events(&rx);
    assert_eq!(events.len(), 1);
    match &events[0] {
        BrowserEvent::ReputationCheckRequested {
            request_id,
            tab_id,
            url,
            generation,
            callback: event_callback,
        } => {
            assert!(*request_id >= 1);
            assert_eq!(*tab_id, 41);
            assert_eq!(url, "https://malware.fixture.test/path");
            assert_eq!(*generation, 1);
            assert!(format!("{event_callback:?}").contains("Test"));
        }
        other => panic!("expected reputation check request, got {other:?}"),
    }
    if let BrowserEvent::ReputationCheckRequested { callback, .. } =
        events.into_iter().next().expect("event")
    {
        callback.block();
    }
    assert_eq!(callback.calls(), 1);
    assert_eq!(callback.blocked_calls(), 1);
    assert_eq!(callback.allowed_calls(), 0);
}

#[test]
fn reputation_handler_cancels_fail_closed_when_event_channel_closed() {
    let (sender, rx) = handler_test_sender();
    let callback = TestReputationCheckCallback::default();
    drop(rx);
    let value = begin_reputation_check_request(
        42,
        2,
        &sender,
        "https://malware.fixture.test/path",
        Some(ReputationCheckCallback::Test(callback.clone())),
    );
    assert_eq!(value.get_raw(), ReturnValue::CANCEL.get_raw());
    assert_eq!(callback.calls(), 1);
    assert_eq!(callback.blocked_calls(), 1);
}

#[test]
fn missing_reputation_callback_emits_fail_closed_block_event() {
    let (sender, rx) = handler_test_sender();
    let value = begin_reputation_check_request(
        43,
        5,
        &sender,
        "https://malware.fixture.test/no-callback",
        None,
    );
    assert_eq!(value.get_raw(), ReturnValue::CANCEL.get_raw());
    let events = drain_handler_events(&rx);
    assert_eq!(events.len(), 1);
    match &events[0] {
        BrowserEvent::ReputationFailClosed {
            tab_id,
            url,
            generation,
            reason,
        } => {
            assert_eq!(*tab_id, 43);
            assert_eq!(url, "https://malware.fixture.test/no-callback");
            assert_eq!(*generation, 5);
            assert!(reason.contains("no CEF callback"));
            assert!(!reason.is_empty());
        }
        other => panic!("expected fail-closed reputation event, got {other:?}"),
    }
}

#[test]
fn closed_channel_reputation_request_emits_nothing_and_cancels_once() {
    let (sender, rx) = handler_test_sender();
    let callback = TestReputationCheckCallback::default();
    drop(rx);
    let value = begin_reputation_check_request(
        44,
        6,
        &sender,
        "https://malware.fixture.test/send-failure",
        Some(ReputationCheckCallback::Test(callback.clone())),
    );
    assert_eq!(value.get_raw(), ReturnValue::CANCEL.get_raw());
    assert_eq!(callback.calls(), 1);
    assert_eq!(callback.blocked_calls(), 1);
}
