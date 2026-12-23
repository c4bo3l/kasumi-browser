use super::download_target_path;
use super::media_permissions_for_prompt_types;
use super::new_tab_disposition;
use super::{
    browser_shortcut, browser_shortcut_from_char, trusted_notification_origin, ConsoleRateLimiter,
    CONSOLE_EVENTS_PER_SECOND,
};
use super::{console_source_matches_main, desktop_capture_frame_allowed, validate_popup_url};
use crate::events::{BrowserShortcut, MediaAccessPermissions};
use cef::{PermissionRequestTypes, WindowOpenDisposition};
use std::path::Path;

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
