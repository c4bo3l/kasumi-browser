use super::download_target_path;
use super::media_permissions_for_prompt_types;
use super::new_tab_disposition;
use super::{
    bridge_token_matches, chrome_page_load_failure_event, connection_security_for_entry,
    console_source_matches_main, desktop_capture_frame_allowed, handle_internal_console_message,
    main_frame_or_missing, rotate_load_bridge_token, validate_popup_route_url, validate_popup_url,
};
use super::{
    browser_shortcut, browser_shortcut_from_char, trusted_notification_origin, ConsoleRateLimiter,
    CONSOLE_EVENTS_PER_SECOND,
};
use crate::events::{BrowserEvent, BrowserEventSender};
use crate::events::{
    BrowserShortcut, ConnectionSecurity, MediaAccessPermissions, MixedContent, TlsVersion,
};
use cef::{
    Errorcode, ImplLifeSpanHandler, ImplLoadHandler, PermissionRequestTypes, WindowOpenDisposition,
};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

fn borrowed_cef_string(value: &str, buffer: &mut Vec<u16>) -> cef::CefString {
    *buffer = value.encode_utf16().collect();
    let borrowed = cef::sys::_cef_string_utf16_t {
        str_: buffer.as_mut_ptr(),
        length: buffer.len(),
        dtor: None,
    };
    cef::CefString::from(borrowed)
}

fn drain_queued_events(
    rx: &crossbeam_channel::Receiver<crate::events::QueuedBrowserEvent>,
) -> Vec<BrowserEvent> {
    rx.try_iter().map(|queued| queued.event).collect()
}

#[test]
fn chrome_runtime_prompt_types_map_to_media_permissions() {
    let camera = PermissionRequestTypes::CAMERA_STREAM.get_raw() as u32;
    let camera_ptz = PermissionRequestTypes::CAMERA_PAN_TILT_ZOOM.get_raw() as u32;
    let microphone = PermissionRequestTypes::MIC_STREAM.get_raw() as u32;
    assert_eq!(
        media_permissions_for_prompt_types(camera),
        Some(MediaAccessPermissions::VIDEO)
    );
    assert_eq!(
        media_permissions_for_prompt_types(camera_ptz),
        Some(MediaAccessPermissions::VIDEO)
    );
    assert_eq!(
        media_permissions_for_prompt_types(microphone),
        Some(MediaAccessPermissions::AUDIO)
    );
    assert_eq!(
        media_permissions_for_prompt_types(camera | camera_ptz | microphone),
        Some(MediaAccessPermissions::AUDIO | MediaAccessPermissions::VIDEO)
    );
}

#[test]
fn non_media_and_mixed_prompts_are_left_to_cef() {
    let camera = PermissionRequestTypes::CAMERA_STREAM.get_raw() as u32;
    assert_eq!(media_permissions_for_prompt_types(0), None);
    assert_eq!(
        media_permissions_for_prompt_types(PermissionRequestTypes::GEOLOCATION.get_raw() as u32,),
        None
    );
    assert_eq!(
        media_permissions_for_prompt_types(
            camera | PermissionRequestTypes::GEOLOCATION.get_raw() as u32
        ),
        None
    );
}

#[test]
fn download_target_keeps_suggested_filename_and_extension() {
    let temp = std::env::temp_dir().join("kasumi-downloads");
    let directory = temp.as_path();
    assert_eq!(
        download_target_path(directory, "report (1).pdf"),
        Some(directory.join("report (1).pdf"))
    );
    assert_eq!(
        download_target_path(directory, "../../etc/passwd"),
        Some(directory.join("passwd"))
    );
    assert_eq!(download_target_path(directory, "   "), None);
    assert_eq!(
        download_target_path(Path::new(""), "report.pdf"),
        None,
        "empty directory must not become a relative path"
    );
    assert_eq!(
        download_target_path(Path::new("relative/dir"), "report.pdf"),
        None
    );
}

#[test]
fn settings_access_chrome_load_failure_event_only_for_supported_main_frame() {
    let event = chrome_page_load_failure_event(
        7,
        3,
        Some(true),
        Errorcode::FAILED,
        Some("chrome://gpu/"),
        Some("ERR_FAILED"),
    );
    match event {
        Some(BrowserEvent::ChromePageLoadFailed {
            tab_id,
            url,
            generation,
            error_text,
        }) => {
            assert_eq!(tab_id, 7);
            assert_eq!(url, "chrome://gpu/");
            assert_eq!(generation, 3);
            assert_eq!(error_text, "ERR_FAILED");
        }
        other => panic!("expected ChromePageLoadFailed event, got {other:?}"),
    }

    // ERR_ABORTED is an ordinary navigation cancellation, not a failure.
    assert!(chrome_page_load_failure_event(
        7,
        3,
        Some(true),
        Errorcode::ABORTED,
        Some("chrome://gpu/"),
        Some("ERR_ABORTED"),
    )
    .is_none());

    let missing_frame = chrome_page_load_failure_event(
        8,
        4,
        None,
        Errorcode::FAILED,
        Some("chrome://version"),
        Some("ERR_FAILED"),
    );
    assert!(matches!(
        missing_frame,
        Some(BrowserEvent::ChromePageLoadFailed { tab_id: 8, .. })
    ));
    let fallback = chrome_page_load_failure_event(
        9,
        5,
        Some(true),
        Errorcode::FAILED,
        Some("chrome://histograms/"),
        Some("  "),
    );
    assert!(matches!(
        fallback,
        Some(BrowserEvent::ChromePageLoadFailed { error_text, .. }) if error_text == "Load failed"
    ));

    assert!(chrome_page_load_failure_event(
        7,
        3,
        Some(false),
        Errorcode::FAILED,
        Some("chrome://gpu/"),
        Some("ERR_FAILED")
    )
    .is_none());
    assert!(chrome_page_load_failure_event(
        7,
        3,
        Some(true),
        Errorcode::FAILED,
        Some("chrome://settings/"),
        Some("ERR_FAILED")
    )
    .is_none());
    assert!(chrome_page_load_failure_event(
        7,
        3,
        Some(true),
        Errorcode::FAILED,
        Some("https://example.com/"),
        Some("ERR_FAILED")
    )
    .is_none());
    assert!(chrome_page_load_failure_event(
        7,
        3,
        Some(true),
        Errorcode::FAILED,
        None,
        Some("ERR_FAILED")
    )
    .is_none());
}

#[test]
fn settings_access_popup_route_allows_chrome_urls_for_tabs_or_explanations() {
    assert!(validate_popup_url("chrome://settings").is_none());
    for url in ["chrome://settings", "chrome://gpu/"] {
        assert_eq!(
            validate_popup_route_url(url),
            Some(url.to_string()),
            "popup routing must accept {url}"
        );
    }
    assert_eq!(
        validate_popup_route_url("  chrome://extensions/  "),
        Some("chrome://extensions/".to_string())
    );
    assert!(
        validate_popup_route_url("chrome-devtools://devtools/bundled/inspector.html").is_none()
    );
    assert!(validate_popup_route_url("javascript:alert(1)").is_none());
    assert!(validate_popup_route_url("").is_none());
    assert!(validate_popup_route_url(&format!("chrome://{}", "a".repeat(4096))).is_none());
    assert!(validate_popup_route_url("chrome://settings\0x").is_none());
    assert_eq!(
        validate_popup_route_url("https://example.com/"),
        Some("https://example.com/".to_string())
    );
}

#[test]
fn settings_access_on_before_popup_routes_chrome_targets_to_new_tabs() {
    let (tx, rx) = crossbeam_channel::unbounded();
    let handler = super::life_span_handler_for_test(
        31,
        46,
        crate::workspace::ContextBucket::Shared,
        BrowserEventSender::new(tx, || {}),
    );

    let mut settings_buf = Vec::new();
    let settings = borrowed_cef_string("chrome://settings", &mut settings_buf);
    let code = handler.on_before_popup(
        None,
        None,
        0,
        Some(&settings),
        None,
        WindowOpenDisposition::NEW_FOREGROUND_TAB,
        1,
        None,
        None,
        None,
        None,
        None,
        None,
    );
    assert_eq!(code, 1);
    let events = drain_queued_events(&rx);
    assert_eq!(events.len(), 1);
    assert!(matches!(
        &events[0],
        BrowserEvent::OpenUrlFromTab {
            tab_id: 31,
            url,
            background: false,
        } if url == "chrome://settings"
    ));

    let mut gpu_buf = Vec::new();
    let gpu = borrowed_cef_string("chrome://gpu/", &mut gpu_buf);
    let code = handler.on_before_popup(
        None,
        None,
        0,
        Some(&gpu),
        None,
        WindowOpenDisposition::NEW_BACKGROUND_TAB,
        1,
        None,
        None,
        None,
        None,
        None,
        None,
    );
    assert_eq!(code, 1);
    let events = drain_queued_events(&rx);
    assert_eq!(events.len(), 1);
    assert!(matches!(
        &events[0],
        BrowserEvent::OpenUrlFromTab {
            tab_id: 31,
            url,
            background: true,
        } if url == "chrome://gpu/"
    ));
}

#[test]
fn settings_access_banking_on_before_popup_blocks_chrome_targets() {
    let (tx, rx) = crossbeam_channel::unbounded();
    let handler = super::life_span_handler_for_test(
        33,
        48,
        crate::workspace::ContextBucket::Bank,
        BrowserEventSender::new(tx, || {}),
    );
    let mut gpu_buf = Vec::new();
    let gpu = borrowed_cef_string("chrome://gpu/", &mut gpu_buf);
    let code = handler.on_before_popup(
        None,
        None,
        0,
        Some(&gpu),
        None,
        WindowOpenDisposition::NEW_FOREGROUND_TAB,
        1,
        None,
        None,
        None,
        None,
        None,
        None,
    );
    assert_eq!(code, 1);
    let events = drain_queued_events(&rx);
    assert!(
        events
            .iter()
            .all(|event| !matches!(event, BrowserEvent::OpenUrlFromTab { .. })),
        "Banking popup must not open an untracked tab: {events:?}"
    );
    assert!(events.iter().any(|event| matches!(
        event,
        BrowserEvent::BankingConnectionBlocked { tab_id: 33, url, reason }
            if url == "chrome://gpu/" && reason.contains("unapproved scheme")
    )));
}

#[test]
fn settings_access_on_load_error_emits_supported_chrome_failure_with_fallback() {
    let (tx, rx) = crossbeam_channel::unbounded();
    let handler = super::load_handler_for_test(32, 47, BrowserEventSender::new(tx, || {}), false);
    let mut url_buf = Vec::new();
    let failed_url = borrowed_cef_string("chrome://gpu/", &mut url_buf);

    handler.on_load_error(None, None, Errorcode::FAILED, None, Some(&failed_url));
    let events = drain_queued_events(&rx);
    let failure = events
        .iter()
        .find_map(|event| match event {
            BrowserEvent::ChromePageLoadFailed {
                tab_id,
                url,
                generation,
                error_text,
            } => Some((*tab_id, url.clone(), *generation, error_text.clone())),
            _ => None,
        })
        .expect("ChromePageLoadFailed event");
    assert_eq!(
        failure,
        (
            32,
            "chrome://gpu/".to_string(),
            47,
            "ERR_FAILED".to_string()
        )
    );

    let mut error_buf = Vec::new();
    let error_text = borrowed_cef_string("ERR_FAILED", &mut error_buf);
    handler.on_load_error(
        None,
        None,
        Errorcode::FAILED,
        Some(&error_text),
        Some(&failed_url),
    );
    let events = drain_queued_events(&rx);
    assert!(events.iter().any(|event| matches!(
        event,
        BrowserEvent::ChromePageLoadFailed {
            tab_id: 32,
            url,
            generation: 47,
            error_text,
        } if url == "chrome://gpu/" && error_text == "ERR_FAILED"
    )));
}

#[test]
fn desktop_capture_requests_are_restricted_to_the_main_frame() {
    let desktop_video = MediaAccessPermissions::DESKTOP_VIDEO;
    let desktop_audio = MediaAccessPermissions::DESKTOP_AUDIO;
    let camera = MediaAccessPermissions::VIDEO;
    assert!(desktop_capture_frame_allowed(desktop_video, true));
    assert!(desktop_capture_frame_allowed(desktop_audio, true));
    assert!(desktop_capture_frame_allowed(camera, false));
    assert!(!desktop_capture_frame_allowed(desktop_video, false));
    assert!(!desktop_capture_frame_allowed(
        desktop_video | camera,
        false
    ));
    assert!(!desktop_capture_frame_allowed(desktop_audio, false));
}

#[test]
fn middle_click_disposition_opens_a_background_tab() {
    assert_eq!(
        new_tab_disposition(WindowOpenDisposition::NEW_BACKGROUND_TAB),
        Some(true)
    );
}

#[test]
fn explicit_new_window_dispositions_open_foreground_tabs() {
    for disposition in [
        WindowOpenDisposition::NEW_FOREGROUND_TAB,
        WindowOpenDisposition::NEW_POPUP,
        WindowOpenDisposition::NEW_WINDOW,
    ] {
        assert_eq!(new_tab_disposition(disposition), Some(false));
    }
}

#[test]
fn ordinary_navigations_stay_in_the_source_tab() {
    for disposition in [
        WindowOpenDisposition::UNKNOWN,
        WindowOpenDisposition::CURRENT_TAB,
        WindowOpenDisposition::SINGLETON_TAB,
        WindowOpenDisposition::SWITCH_TO_TAB,
    ] {
        assert_eq!(new_tab_disposition(disposition), None);
    }
}

#[test]
fn console_internal_bridge_requires_same_main_frame_origin() {
    assert!(console_source_matches_main(
        "https://chat.example/room",
        "https://chat.example/subframe"
    ));
    assert!(!console_source_matches_main(
        "https://chat.example/room",
        "https://evil.example/iframe"
    ));
    assert!(!console_source_matches_main(
        "https://chat.example/room",
        ""
    ));
    // file:// pages compare normalized file URLs, not empty opaque origins.
    assert!(console_source_matches_main(
        "file:///tmp/probe.html",
        "file:///tmp/probe.html?ignored=1#frag"
    ));
    assert!(!console_source_matches_main(
        "file:///tmp/probe.html",
        "file:///tmp/other.html"
    ));
    assert!(!console_source_matches_main("file:///tmp/probe.html", ""));
    assert!(!console_source_matches_main(
        "file:///tmp/probe.html",
        "https://evil.example/"
    ));
    // Forged/opaque/injected sources are rejected for http(s) too.
    assert!(!console_source_matches_main("about:blank", "about:blank"));
    assert!(!console_source_matches_main(
        "https://chat.example/",
        "javascript:alert(1)"
    ));
}

#[test]
fn utf8_truncation_never_panics_on_multibyte_boundaries() {
    let text = "é".repeat(3000); // 2 bytes per char, 6000 bytes
    let truncated = super::truncate_utf8_bytes(&text, 4096);
    assert!(truncated.len() <= 4096);
    assert_eq!(truncated.len(), 4096);
    assert!(truncated.chars().all(|ch| ch == 'é'));
    let emoji = "😀".repeat(1500); // 4 bytes per char
    let truncated = super::truncate_utf8_bytes(&emoji, 4095);
    assert!(truncated.len() <= 4095);
    assert_eq!(truncated.len(), 4092);
    assert_eq!(super::truncate_utf8_bytes("short", 4096), "short");
    assert_eq!(super::truncate_utf8_bytes("😀", 1), "");
    assert_eq!(super::truncate_utf8_bytes("é", 1), "");
    assert_eq!(super::truncate_utf8_bytes("aé", 2), "a");
}

#[test]
fn popup_url_validation_blocks_internal_and_script_schemes() {
    for allowed in [
        "https://example.com/a",
        "http://example.com/",
        "about:blank",
    ] {
        assert!(validate_popup_url(allowed).is_some(), "{allowed}");
    }
    for blocked in [
        "",
        "javascript:alert(1)",
        "data:text/html,hi",
        "file:///etc/passwd",
        "view-source:https://example.com/",
        "devtools://devtools/bundled/inspector.html",
        "chrome-devtools://devtools/bundled/inspector.html",
        "https://example.com/\0x",
    ] {
        assert!(validate_popup_url(blocked).is_none(), "{blocked}");
    }
}

#[test]
fn notification_origin_ignores_spoofed_console_payload() {
    assert_eq!(
        trusted_notification_origin("https://chat.example/room", "https://evil.example"),
        "https://chat.example"
    );
    assert_eq!(
        trusted_notification_origin("https://chat.example/", "null"),
        "https://chat.example"
    );
    for main_frame in ["about:blank", "data:text/html,hi", "null", ""] {
        assert_eq!(
            trusted_notification_origin(main_frame, "https://spoof.example"),
            ""
        );
    }
}

#[test]
fn console_rate_limiter_caps_each_window_without_blocking() {
    let limiter = ConsoleRateLimiter::new();
    let window = 1_700_000_000_u64;
    for _ in 0..CONSOLE_EVENTS_PER_SECOND {
        assert!(limiter.allow_at(window));
    }
    assert!(!limiter.allow_at(window));
    assert!(limiter.allow_at(window + 1));
    assert_eq!(
        limiter.state.load(std::sync::atomic::Ordering::Relaxed) >> 32,
        window + 1
    );
}

#[test]
fn web_view_forwards_all_shell_shortcuts() {
    assert_eq!(
        browser_shortcut(true, 0x54, 128),
        Some(BrowserShortcut::NewTab)
    );
    assert_eq!(
        browser_shortcut(true, 0x54, 4),
        Some(BrowserShortcut::NewTab)
    );
    assert_eq!(
        browser_shortcut(true, 0x54, 128 | 2),
        Some(BrowserShortcut::ReopenClosedTab)
    );
    assert_eq!(
        browser_shortcut(true, 0x4E, 128 | 2),
        Some(BrowserShortcut::NewPrivateWindow)
    );
    assert_eq!(browser_shortcut(true, 0x4E, 128), None);
    assert_eq!(
        browser_shortcut(true, 0x5A, 128),
        Some(BrowserShortcut::ReopenClosedTab)
    );
    assert_eq!(
        browser_shortcut(true, 0x57, 128),
        Some(BrowserShortcut::CloseTab)
    );
    assert_eq!(
        browser_shortcut(true, 0x4B, 128),
        Some(BrowserShortcut::OpenCommandPalette)
    );
    assert_eq!(
        browser_shortcut(true, 0x4C, 4),
        Some(BrowserShortcut::OpenCommandPalette)
    );
    assert_eq!(
        browser_shortcut(true, 0x46, 128),
        Some(BrowserShortcut::FindInPage)
    );
    assert_eq!(
        browser_shortcut(true, 0x46, 4),
        Some(BrowserShortcut::FindInPage)
    );
    assert_eq!(browser_shortcut(true, 0x46, 128 | 2), None);
    assert_eq!(
        browser_shortcut(true, 0x50, 128),
        Some(BrowserShortcut::Print)
    );
    assert_eq!(
        browser_shortcut(true, 0x50, 4),
        Some(BrowserShortcut::Print)
    );
    assert_eq!(browser_shortcut(true, 0x50, 128 | 2), None);
    assert_eq!(
        browser_shortcut(true, 0x52, 128),
        Some(BrowserShortcut::ReloadPage {
            ignore_cache: false
        })
    );
    assert_eq!(
        browser_shortcut(true, 0x52, 4),
        Some(BrowserShortcut::ReloadPage {
            ignore_cache: false
        })
    );
    assert_eq!(
        browser_shortcut(true, 0x52, 128 | 2),
        Some(BrowserShortcut::ReloadPage { ignore_cache: true })
    );
    #[cfg(not(target_os = "macos"))]
    {
        assert_eq!(
            browser_shortcut(true, 0x74, 0),
            Some(BrowserShortcut::ReloadPage {
                ignore_cache: false
            })
        );
        assert_eq!(
            browser_shortcut(true, 0x74, 128),
            Some(BrowserShortcut::ReloadPage { ignore_cache: true })
        );
        assert_eq!(
            browser_shortcut(true, 0x74, 2),
            Some(BrowserShortcut::ReloadPage { ignore_cache: true })
        );
        // Alt+F5 stays with the page; macOS does not claim F5 at all.
        assert_eq!(browser_shortcut(true, 0x74, 128 | 8), None);
    }
    #[cfg(target_os = "macos")]
    assert_eq!(browser_shortcut(true, 0x74, 0), None);
    assert_eq!(
        browser_shortcut(true, 0x4A, 128),
        Some(BrowserShortcut::OpenDownloads)
    );
    assert_eq!(
        browser_shortcut(true, 0x59, 128),
        Some(BrowserShortcut::OpenHistory)
    );
    assert_eq!(
        browser_shortcut(true, 0x59, 4),
        Some(BrowserShortcut::OpenHistory)
    );
    // Shift+Y stays with the page so text shortcuts keep working.
    assert_eq!(browser_shortcut(true, 0x59, 128 | 2), None);
    assert_eq!(
        browser_shortcut(true, 0x7B, 0),
        Some(BrowserShortcut::OpenDevTools)
    );
    assert_eq!(
        browser_shortcut(true, 0x43, 128 | 2),
        Some(BrowserShortcut::CopyUrl)
    );
    assert_eq!(
        browser_shortcut(true, 0xBC, 128),
        Some(BrowserShortcut::OpenSettings)
    );
    assert_eq!(
        browser_shortcut(true, 0xBE, 128),
        Some(BrowserShortcut::OpenSettings)
    );
}

#[test]
fn web_view_falls_back_to_utf16_characters_for_settings_shortcut() {
    // CEF's Windows key code is not always populated for `Cmd+,` in a
    // native macOS child view, so the UTF-16 character must also work.
    assert_eq!(
        browser_shortcut_from_char(true, ',' as u16, 128),
        Some(BrowserShortcut::OpenSettings)
    );
    assert_eq!(
        browser_shortcut_from_char(true, '<' as u16, 128),
        Some(BrowserShortcut::OpenSettings)
    );
    assert_eq!(
        browser_shortcut_from_char(true, '.' as u16, 4),
        Some(BrowserShortcut::OpenSettings)
    );
    assert_eq!(
        browser_shortcut_from_char(true, 'T' as u16, 128 | 2),
        Some(BrowserShortcut::ReopenClosedTab)
    );
    assert_eq!(
        browser_shortcut_from_char(true, 'N' as u16, 128 | 2),
        Some(BrowserShortcut::NewPrivateWindow)
    );
    assert_eq!(browser_shortcut_from_char(true, 'n' as u16, 128), None);
    assert_eq!(
        browser_shortcut_from_char(true, 't' as u16, 128),
        Some(BrowserShortcut::NewTab)
    );
    assert_eq!(
        browser_shortcut_from_char(true, 'j' as u16, 128),
        Some(BrowserShortcut::OpenDownloads)
    );
    assert_eq!(
        browser_shortcut_from_char(true, 'y' as u16, 128),
        Some(BrowserShortcut::OpenHistory)
    );
    assert_eq!(browser_shortcut_from_char(true, 'Y' as u16, 128 | 2), None);
    assert_eq!(
        browser_shortcut_from_char(true, 'p' as u16, 128),
        Some(BrowserShortcut::Print)
    );
    assert_eq!(browser_shortcut_from_char(true, 'p' as u16, 128 | 2), None);
    assert_eq!(
        browser_shortcut_from_char(true, 'r' as u16, 128),
        Some(BrowserShortcut::ReloadPage {
            ignore_cache: false
        })
    );
    assert_eq!(
        browser_shortcut_from_char(true, 'R' as u16, 4),
        Some(BrowserShortcut::ReloadPage {
            ignore_cache: false
        })
    );
    assert_eq!(
        browser_shortcut_from_char(true, 'r' as u16, 128 | 2),
        Some(BrowserShortcut::ReloadPage { ignore_cache: true })
    );
    assert_eq!(
        browser_shortcut_from_char(true, 'C' as u16, 128 | 2),
        Some(BrowserShortcut::CopyUrl)
    );
    // Plain Cmd/Ctrl+C stays with the page so text selection copies.
    assert_eq!(browser_shortcut_from_char(true, 'c' as u16, 128), None);
    assert_eq!(browser_shortcut_from_char(false, ',' as u16, 128), None);
    assert_eq!(
        browser_shortcut_from_char(true, ',' as u16, 128 | 8_192),
        None
    );
}

#[test]
fn web_view_ignores_repeats_and_unrelated_modifiers() {
    assert_eq!(browser_shortcut(false, 0x54, 128), None);
    assert_eq!(browser_shortcut(true, 0x54, 128 | 8_192), None);
    assert_eq!(browser_shortcut(true, 0x54, 128 | 8), None);
    assert_eq!(browser_shortcut(true, 0x54, 0), None);
    assert_eq!(browser_shortcut(true, 0x54, 2), None);
    assert_eq!(browser_shortcut(true, 0x57, 128 | 2), None);
    // Plain Cmd/Ctrl+C belongs to the page selection, not the shell.
    assert_eq!(browser_shortcut(true, 0x43, 128), None);
    assert_eq!(browser_shortcut(true, 0x58, 128), None);
    // Quit belongs to the shell so CEF must leave Cmd/Ctrl+Q alone; the
    // native event monitor routes it through graceful winit shutdown.
    assert_eq!(browser_shortcut(true, 0x51, 128), None);
    assert_eq!(browser_shortcut_from_char(true, 'q' as u16, 128), None);
}

fn console_sender() -> (
    BrowserEventSender,
    crossbeam_channel::Receiver<crate::events::QueuedBrowserEvent>,
) {
    let (tx, rx) = crossbeam_channel::unbounded();
    (BrowserEventSender::new(tx, || {}), rx)
}

#[test]
fn bridge_tokens_rotate_per_load_and_reject_zero_or_stale_values() {
    let shared = AtomicU64::new(0);
    assert!(!bridge_token_matches(0, 0));
    assert!(!bridge_token_matches(0, 7));
    let first = rotate_load_bridge_token(&shared);
    assert!(first != 0);
    assert_eq!(shared.load(Ordering::Acquire), first);
    assert!(bridge_token_matches(first, first));
    assert!(!bridge_token_matches(first, first.wrapping_add(1)));
    let second = rotate_load_bridge_token(&shared);
    assert!(second != 0 && second != first);
    assert_eq!(shared.load(Ordering::Acquire), second);
    assert!(bridge_token_matches(second, second));
    assert!(!bridge_token_matches(second, first), "stale token rejected");
}

#[test]
fn internal_console_handler_rejects_uninstalled_mismatched_and_stale_tokens() {
    let (sender, rx) = console_sender();
    let main = "https://chat.example/room";
    let find_with = |token: u64| {
        format!(
            "__KASUMI_FIND_RESULT__:{{\"requestId\":7,\"auth\":99,\"bridgeToken\":{token},\"count\":2,\"activeOrdinal\":1,\"snippets\":[],\"error\":\"\",\"cleared\":false}}"
        )
    };
    // Ordinary page logging is not an internal message.
    assert_eq!(
        handle_internal_console_message("hello page", main, main, 3, 77, &sender),
        None
    );
    // No load token installed yet (token == 0): reject even a well-formed payload.
    assert_eq!(
        handle_internal_console_message(&find_with(77), main, main, 3, 0, &sender),
        Some(1)
    );
    // Mismatched token is rejected.
    assert_eq!(
        handle_internal_console_message(&find_with(78), main, main, 3, 77, &sender),
        Some(1)
    );
    // Cross-origin / subframe source is rejected before dispatch.
    assert_eq!(
        handle_internal_console_message(
            &find_with(77),
            main,
            "https://evil.example/",
            3,
            77,
            &sender
        ),
        Some(1)
    );
    // Old token after rotation is rejected, new token dispatches.
    let rotated = AtomicU64::new(77);
    let new_token = rotate_load_bridge_token(&rotated);
    assert_eq!(
        handle_internal_console_message(
            &find_with(77),
            main,
            main,
            3,
            rotated.load(Ordering::Acquire),
            &sender
        ),
        Some(1)
    );
    assert_eq!(
        handle_internal_console_message(
            &find_with(new_token),
            main,
            main,
            3,
            rotated.load(Ordering::Acquire),
            &sender
        ),
        Some(1)
    );
    match rx.try_recv().map(|queued| queued.event) {
        Ok(BrowserEvent::FindResultRich {
            tab_id,
            request_id,
            auth,
            count,
            active_ordinal,
            cleared,
            ..
        }) => {
            assert_eq!(
                (tab_id, request_id, auth, count, active_ordinal, cleared),
                (3, 7, 99, 2, 1, false)
            );
        }
        other => panic!("unexpected event: {other:?}"),
    }
    assert!(
        rx.try_recv().is_err(),
        "rejected payloads must not emit events"
    );
}

#[test]
fn internal_console_handler_dispatches_notification_and_display_payloads_only_with_current_token() {
    let (sender, rx) = console_sender();
    let main = "https://chat.example/";
    let token = 4242u64;
    let permission = format!(
        "__KASUMI_NOTIFICATION_PERMISSION__:{{\"token\":\"ntok\",\"origin\":\"https://spoof.example\",\"bridgeToken\":{token}}}"
    );
    assert_eq!(
        handle_internal_console_message(&permission, main, main, 5, token, &sender),
        Some(1)
    );
    let show = format!(
        "__KASUMI_NOTIFICATION_SHOW__:{{\"id\":\"kn-1\",\"title\":\"Hi\",\"body\":\"Body\",\"tag\":\"\",\"origin\":\"https://spoof.example\",\"bridgeToken\":{token}}}"
    );
    assert_eq!(
        handle_internal_console_message(&show, main, main, 5, token, &sender),
        Some(1)
    );
    let ack = format!(
        "__KASUMI_DISPLAY_MEDIA_ACK__:{{\"token\":\"kdm-1\",\"deviceId\":\"screen:1:0\",\"audioRequested\":true,\"bridgeToken\":{token}}}"
    );
    assert_eq!(
        handle_internal_console_message(&ack, main, main, 5, token, &sender),
        Some(1)
    );
    let wrong = format!(
        "__KASUMI_DISPLAY_MEDIA_REQUEST__:{{\"token\":\"kdm-2\",\"bridgeToken\":{}}}",
        token + 1
    );
    assert_eq!(
        handle_internal_console_message(&wrong, main, main, 5, token, &sender),
        Some(1)
    );
    match rx.try_recv().map(|queued| queued.event) {
        Ok(BrowserEvent::NotificationPermissionRequested {
            tab_id,
            origin,
            token,
            ..
        }) => {
            assert_eq!(tab_id, 5);
            assert_eq!(origin, "https://chat.example");
            assert_eq!(token, "ntok");
        }
        other => panic!("unexpected permission event: {other:?}"),
    }
    match rx.try_recv().map(|queued| queued.event) {
        Ok(BrowserEvent::WebNotificationShown(notification)) => {
            assert_eq!(notification.id, "kn-1");
            assert_eq!(notification.origin, "https://chat.example");
            assert_eq!(notification.title, "Hi");
        }
        other => panic!("unexpected show event: {other:?}"),
    }
    match rx.try_recv().map(|queued| queued.event) {
        Ok(BrowserEvent::DisplayMediaPickerAcknowledged {
            tab_id,
            token,
            device_id,
            audio_requested,
        }) => {
            assert_eq!(tab_id, 5);
            assert_eq!(token, "kdm-1");
            assert_eq!(device_id.as_deref(), Some("screen:1:0"));
            assert!(audio_requested);
        }
        other => panic!("unexpected ack event: {other:?}"),
    }
    assert!(
        rx.try_recv().is_err(),
        "mismatched payload must not emit events"
    );
}

#[test]
fn connection_security_maps_https_tls_versions_and_certificate_errors() {
    assert_eq!(
        connection_security_for_entry(
            "https://example.com/",
            Some((TlsVersion::Tls13, true)),
            MixedContent::None
        ),
        ConnectionSecurity::Https {
            tls_version: TlsVersion::Tls13,
            certificate_valid: true,
            mixed_content: MixedContent::None,
        }
    );
    assert_eq!(
        connection_security_for_entry(
            "https://example.com/",
            Some((TlsVersion::Tls12, true)),
            MixedContent::None
        ),
        ConnectionSecurity::Https {
            tls_version: TlsVersion::Tls12,
            certificate_valid: true,
            mixed_content: MixedContent::None,
        }
    );
    assert_eq!(
        connection_security_for_entry(
            "https://example.com/",
            Some((TlsVersion::Tls13, false)),
            MixedContent::None
        ),
        ConnectionSecurity::Https {
            tls_version: TlsVersion::Tls13,
            certificate_valid: false,
            mixed_content: MixedContent::None,
        }
    );
}

#[test]
fn connection_security_maps_http_non_http_and_missing_ssl() {
    assert_eq!(
        connection_security_for_entry(
            "http://example.com/",
            Some((TlsVersion::Unknown, false)),
            MixedContent::None
        ),
        ConnectionSecurity::Http
    );
    assert_eq!(
        connection_security_for_entry("http://example.com/", None, MixedContent::None),
        ConnectionSecurity::Http
    );
    assert_eq!(
        connection_security_for_entry("https://example.com/", None, MixedContent::None),
        ConnectionSecurity::Unknown
    );
    for non_http in [
        "about:blank",
        "file:///tmp/page.html",
        "chrome-devtools://devtools/inspector.html",
        "not a url",
        "",
    ] {
        assert_eq!(
            connection_security_for_entry(
                non_http,
                Some((TlsVersion::Tls13, true)),
                MixedContent::None
            ),
            ConnectionSecurity::Unknown,
            "{non_http}"
        );
    }
}

#[test]
fn missing_frame_is_treated_as_main_for_status_resets() {
    assert!(main_frame_or_missing(None));
    assert!(main_frame_or_missing(Some(true)));
    assert!(!main_frame_or_missing(Some(false)));
}

#[test]
fn navigation_start_and_load_failure_resets_emit_unknown_for_generation() {
    let (sender, rx) = console_sender();
    super::send_connection_status_reset(5, 12, &sender);
    let drained = sender.drain_coalesced_page_events();
    assert_eq!(drained.len(), 1);
    match &drained[0].event {
        BrowserEvent::ConnectionStatusChange {
            tab_id,
            status,
            generation,
            ..
        } => {
            assert_eq!(*tab_id, 5);
            assert_eq!(*status, ConnectionSecurity::Unknown);
            assert_eq!(*generation, 12);
        }
        other => panic!("expected reset status event, got {other:?}"),
    }
    // A load end with no browser/visible entry also resets to Unknown.
    super::send_connection_status(6, 13, &sender, None);
    let drained = sender.drain_coalesced_page_events();
    assert_eq!(drained.len(), 1);
    match &drained[0].event {
        BrowserEvent::ConnectionStatusChange {
            tab_id,
            status,
            generation,
            ..
        } => {
            assert_eq!(*tab_id, 6);
            assert_eq!(*status, ConnectionSecurity::Unknown);
            assert_eq!(*generation, 13);
        }
        other => panic!("expected fallback unknown status event, got {other:?}"),
    }
    assert!(rx.try_recv().is_err());
}

#[test]
fn create_tab_client_wires_banking_flag_from_context_bucket() {
    let engine = crate::browser::adblocker::create_adblock_engine();
    let first_party = crate::browser::adblocker::FirstPartyUrl::new("https://example.test/");
    let download_preferences = super::SharedDownloadPreferences::from_preferences(
        &crate::config::BrowserPreferences::default(),
    );
    let (event_sender, _event_rx) = console_sender();
    let (print_sender, print_receiver) = crossbeam_channel::unbounded();
    let adblock_enabled = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let tab_adblock_enabled = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let bridge_token = std::sync::Arc::new(AtomicU64::new(1));
    let cases = [
        (900_001, crate::workspace::ContextBucket::Bank, true),
        (900_002, crate::workspace::ContextBucket::Shared, false),
        (
            900_003,
            crate::workspace::ContextBucket::Isolated(42),
            false,
        ),
        (900_004, crate::workspace::ContextBucket::Private, false),
    ];
    for (index, (tab_id, bucket, expected_is_bank)) in cases.into_iter().enumerate() {
        let generation = 880_000 + index as u64;
        assert_ne!(tab_id, generation);
        let _client = super::create_tab_client(
            tab_id,
            generation,
            tab_id,
            std::sync::Arc::clone(&bridge_token),
            bucket,
            event_sender.clone(),
            std::sync::Arc::clone(&engine),
            std::sync::Arc::clone(&adblock_enabled),
            std::sync::Arc::clone(&tab_adblock_enabled),
            std::sync::Arc::clone(&first_party),
            download_preferences.clone(),
            print_receiver.clone(),
        );
        assert_eq!(
            crate::browser::adblocker::take_created_request_handler_wiring(tab_id),
            Some((tab_id, generation, expected_is_bank)),
            "create_tab_client must wire distinct tab_id/generation/is_bank for {bucket:?}"
        );
    }
    drop(print_sender);
}

#[test]
fn connection_security_maps_mixed_content_status_and_keeps_normal_states() {
    assert_eq!(
        super::mixed_content_from_status(cef::SslContentStatus::NORMAL_CONTENT),
        MixedContent::None
    );
    assert_eq!(
        super::mixed_content_from_status(cef::SslContentStatus::DISPLAYED_INSECURE_CONTENT),
        MixedContent::Displayed
    );
    assert_eq!(
        super::mixed_content_from_status(cef::SslContentStatus::RAN_INSECURE_CONTENT),
        MixedContent::Ran
    );
    for (mixed_content, expected) in [
        (MixedContent::None, MixedContent::None),
        (MixedContent::Displayed, MixedContent::Displayed),
        (MixedContent::Ran, MixedContent::Ran),
    ] {
        assert_eq!(
            connection_security_for_entry(
                "https://example.com/",
                Some((TlsVersion::Tls13, true)),
                mixed_content,
            ),
            ConnectionSecurity::Https {
                tls_version: TlsVersion::Tls13,
                certificate_valid: true,
                mixed_content: expected,
            }
        );
    }
    assert_eq!(
        connection_security_for_entry(
            "http://example.com/",
            Some((TlsVersion::Tls13, true)),
            MixedContent::Ran,
        ),
        ConnectionSecurity::Http
    );
    assert_eq!(
        connection_security_for_entry("https://example.com/", None, MixedContent::Displayed),
        ConnectionSecurity::Unknown
    );
}

#[test]
fn banking_handler_log_helpers_redact_only_banking_urls() {
    let bank_url = "https://user:secret@bank.example:8443/account?token=abc#frag";
    let bank_logged = super::loggable_connection_url(bank_url, true);
    assert_eq!(bank_logged, "scheme=https host=bank.example");
    for forbidden in ["secret", "user", "8443", "account", "token", "frag"] {
        assert!(!bank_logged.contains(forbidden), "leaked {forbidden}");
    }
    assert_eq!(
        super::loggable_connection_url(bank_url, false),
        bank_url,
        "normal-workspace log text stays unchanged"
    );
    let icons = vec![
        "https://user:secret@bank.example:8443/favicon.ico?token=abc".to_string(),
        "https://cdn.bank.example/icon.png?token=def".to_string(),
    ];
    assert_eq!(
        super::loggable_favicon_urls(&icons, true),
        vec![
            "scheme=https host=bank.example".to_string(),
            "scheme=https host=cdn.bank.example".to_string()
        ]
    );
    assert_eq!(
        super::loggable_favicon_urls(&icons, false),
        icons,
        "normal-workspace favicon log text stays unchanged"
    );
}
