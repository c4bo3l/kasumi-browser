use super::{
    normalize_permission_origin, permission_prompt_result_for_decision, sanitize_chrome_text,
    BrowserEvent, BrowserEventSender, DownloadEngine, DownloadInfo, DownloadState, FindOptions,
    MediaAccessPermissions,
};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

fn info(state: DownloadState) -> DownloadInfo {
    DownloadInfo {
        id: 7,
        tab_id: 3,
        url: "https://example.com/file.zip".to_string(),
        suggested_name: "file.zip".to_string(),
        full_path: "/Downloads/file.zip".to_string(),
        received_bytes: 5,
        total_bytes: 10,
        percent_complete: 50,
        current_speed: 1024,
        state,
        engine: DownloadEngine::Parallel,
        segments: 8,
        temp_path: "/Downloads/file.zip.kasumi.part".to_string(),
        started_at: 100,
        updated_at: 200,
    }
}

#[test]
fn browser_event_sender_wakes_after_successful_sends_only() {
    let (tx, rx) = crossbeam_channel::unbounded();
    let wake_count = Arc::new(AtomicUsize::new(0));
    let wake_counter = Arc::clone(&wake_count);
    let sender = BrowserEventSender::new(tx, move || {
        wake_counter.fetch_add(1, Ordering::SeqCst);
    });

    sender
        .send(BrowserEvent::RequestBlocked { tab_id: 3 })
        .expect("send event");
    assert!(matches!(
        rx.try_recv(),
        Ok(BrowserEvent::RequestBlocked { tab_id: 3 })
    ));
    assert_eq!(wake_count.load(Ordering::SeqCst), 1);

    drop(rx);
    assert!(sender
        .send(BrowserEvent::RequestBlocked { tab_id: 3 })
        .is_err());
    assert_eq!(wake_count.load(Ordering::SeqCst), 1);
}

#[test]
fn download_state_round_trips_through_storage_keys() {
    for state in [
        DownloadState::InProgress,
        DownloadState::Paused,
        DownloadState::Completed,
        DownloadState::Canceled,
        DownloadState::Interrupted,
    ] {
        assert_eq!(DownloadState::from_str(state.as_str()), state);
    }
    assert_eq!(
        DownloadState::from_str("unknown"),
        DownloadState::InProgress
    );
}

#[test]
fn download_engine_round_trips_through_storage_keys() {
    for engine in [DownloadEngine::Cef, DownloadEngine::Parallel] {
        assert_eq!(DownloadEngine::from_str(engine.as_str()), engine);
    }
    assert_eq!(DownloadEngine::from_str("unknown"), DownloadEngine::Cef);
}

#[test]
fn only_finished_downloads_are_cleared() {
    assert!(!info(DownloadState::InProgress).is_finished());
    assert!(!info(DownloadState::Paused).is_finished());
    assert!(info(DownloadState::Completed).is_finished());
    assert!(info(DownloadState::Canceled).is_finished());
    assert!(info(DownloadState::Interrupted).is_finished());
}

#[test]
fn media_permission_labels_and_storage_keys_match_cef_bits() {
    assert_eq!(MediaAccessPermissions::AUDIO, 1);
    assert_eq!(MediaAccessPermissions::VIDEO, 2);
    assert_eq!(MediaAccessPermissions::DESKTOP_AUDIO, 4);
    assert_eq!(MediaAccessPermissions::DESKTOP_VIDEO, 8);

    let combined = MediaAccessPermissions::from_bits(3);
    assert_eq!(combined.label(), "microphone and camera");
    assert_eq!(combined.kinds(), vec!["microphone", "camera"]);
    assert_eq!(
        MediaAccessPermissions::from_bits(MediaAccessPermissions::DESKTOP_VIDEO).label(),
        "screen recording"
    );
    assert_eq!(MediaAccessPermissions::bits_for_kind("camera"), 2);
    assert_eq!(MediaAccessPermissions::bits_for_kind("unknown"), 0);
    assert!(MediaAccessPermissions::from_bits(0).kinds().is_empty());
    assert!(!combined.has_unrecognized_bits());
    assert!(MediaAccessPermissions::from_bits(1 << 12).has_unrecognized_bits());
    assert_eq!(
        MediaAccessPermissions::from_bits(1 << 12).recognized_bits(),
        0
    );
}

#[test]
fn permission_prompt_callback_is_always_dismissed() {
    // Accept/Deny run Chromium's unconditional callback path and have
    // already trapped on a consumed one-shot callback. Dismiss is the only
    // guarded result; real media access is granted separately.
    assert_eq!(
        permission_prompt_result_for_decision(true),
        cef::PermissionRequestResult::DISMISS
    );
    assert_eq!(
        permission_prompt_result_for_decision(false),
        cef::PermissionRequestResult::DISMISS
    );
}

#[test]
fn scope_alone_stays_on_the_native_find_path() {
    assert!(!FindOptions::default().is_advanced());
    assert!(!FindOptions {
        all_tabs: true,
        ..FindOptions::default()
    }
    .is_advanced());
    for options in [
        FindOptions {
            regex: true,
            ..FindOptions::default()
        },
        FindOptions {
            whole_word: true,
            ..FindOptions::default()
        },
        FindOptions {
            multi_term: true,
            ..FindOptions::default()
        },
    ] {
        assert!(options.is_advanced());
    }
}

#[test]
fn permission_origins_normalize_to_a_stable_key() {
    assert_eq!(
        normalize_permission_origin("https://Example.com/meeting/"),
        "https://example.com"
    );
    assert_eq!(
        normalize_permission_origin("https://example.com"),
        "https://example.com"
    );
    assert_eq!(normalize_permission_origin("  "), "");
}

#[test]
fn permission_origins_reject_non_http_and_opaque_values() {
    for invalid in [
        "",
        "null",
        "file:///tmp/x",
        "javascript:alert(1)",
        "data:text/html,hi",
        "blob:https://example.com/uuid",
        "chrome://settings",
        "example.com",
        "not a url",
    ] {
        assert_eq!(
            normalize_permission_origin(invalid),
            "",
            "{invalid:?} must not become a permission origin"
        );
    }
}

#[test]
fn browser_event_sender_delivers_bursts_without_dropping() {
    let (tx, rx) = crossbeam_channel::unbounded();
    let sender = BrowserEventSender::new(tx, || {});
    let count = 2000;
    for index in 0..count {
        sender
            .send(BrowserEvent::RequestBlocked {
                tab_id: index as u64,
            })
            .expect("event must be enqueued");
    }
    for index in 0..count {
        match rx.try_recv() {
            Ok(BrowserEvent::RequestBlocked { tab_id }) => assert_eq!(tab_id, index as u64),
            other => panic!("unexpected event or drop: {other:?}"),
        }
    }
}

#[test]
fn chrome_text_sanitizer_strips_controls_and_bidi_format_characters() {
    let raw = "Safe\u{202E}gnp.exe\u{202C}\nline\u{0000}\u{2066}x\u{2069}";
    let sanitized = sanitize_chrome_text(raw);
    assert_eq!(sanitized, "Safe gnp.exe  line  x ");
    assert!(!sanitized.chars().any(
        |ch| ch.is_control() || matches!(ch, '\u{202E}' | '\u{202C}' | '\u{2066}' | '\u{2069}')
    ));
}

#[test]
fn devtools_events_and_actions_debug_without_browser_handles() {
    let closed = BrowserEvent::DevToolsClosed {
        tab_id: 9,
        browser_id: Some(44),
    };
    let debug = format!("{closed:?}");
    assert!(debug.contains("DevToolsClosed"));
    assert!(debug.contains("tab_id: 9"));
    assert!(debug.contains("browser_id: Some(44)"));

    let close = crate::events::UiAction::CloseDevTools { tab_id: 9 };
    let detach = crate::events::UiAction::DetachDevTools { tab_id: 9 };
    assert_ne!(close, detach);
    assert!(format!("{close:?}").contains("CloseDevTools"));
    assert!(format!("{detach:?}").contains("DetachDevTools"));
}

#[test]
fn banking_events_and_action_carry_cleanup_and_startup_state() {
    use super::UiAction;
    use crate::browser::workspace_context::BankClearStep;

    let action = UiAction::NewBankingWorkspace;
    assert_eq!(action.clone(), action);
    assert_eq!(format!("{action:?}"), "NewBankingWorkspace");

    let progress = BrowserEvent::BankCleanupProgress {
        token: 7,
        step: BankClearStep::DeleteCookies,
        success: false,
        error: "missing cookie manager".to_string(),
    };
    let debug = format!("{progress:?}");
    assert!(debug.contains("BankCleanupProgress"));
    assert!(debug.contains("DeleteCookies"));
    assert!(debug.contains("missing cookie manager"));

    for event in [
        BrowserEvent::BankContextInitialized {
            token: 1,
            ready: false,
            error: "credentials_enable_service is unavailable".to_string(),
        },
        BrowserEvent::BankCleanupComplete { token: 2 },
        BrowserEvent::BankCleanupFailure {
            token: 3,
            message: "flush failed".to_string(),
        },
        BrowserEvent::BankStartupReport {
            message: "previous cleanup failed".to_string(),
        },
    ] {
        let cloned = event.clone();
        let _ = format!("{event:?}");
        assert_eq!(format!("{cloned:?}"), format!("{event:?}"));
    }
}
