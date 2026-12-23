use super::{
    adblock_applies_to, create_adblock_engine, filter_list_candidates, map_resource_type,
    read_filter_list_limited, route_open_url, MAX_FILTER_LIST_BYTES, STARTER_RULES,
};
use adblock::request::Request;
use cef::{ResourceType, WindowOpenDisposition};
use std::path::Path;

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
