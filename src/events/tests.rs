use super::{
    normalize_permission_origin, permission_prompt_result_for_decision, sanitize_chrome_text,
    BrowserEvent, BrowserEventSender, DownloadEngine, DownloadInfo, DownloadNotificationKind,
    DownloadState, FindOptions, MediaAccessPermissions, MixedContent, ReputationCheckCallback,
    ReputationVerdict, TestReputationCheckCallback, UiAction,
};
use crate::browser::download_scan::DownloadScanOutcome;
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
        rx.try_recv().map(|queued| queued.event),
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
        DownloadState::Scanning,
        DownloadState::Blocked,
    ] {
        assert_eq!(DownloadState::from_str(state.as_str()), state);
    }
    assert_eq!(DownloadState::Scanning.as_str(), "scanning");
    assert_eq!(DownloadState::Blocked.as_str(), "blocked");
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
    assert!(!info(DownloadState::Scanning).is_finished());
    assert!(info(DownloadState::Blocked).is_finished());
}

#[test]
fn download_scan_completed_event_has_owned_debug_and_round_trip_fields() {
    let events = [
        DownloadScanOutcome::Allowed,
        DownloadScanOutcome::Blocked {
            reason: "infected".to_string(),
        },
        DownloadScanOutcome::FinalizeFailed {
            reason: "race".to_string(),
        },
    ];
    for outcome in events {
        let event = BrowserEvent::DownloadScanCompleted {
            download_id: 7,
            generation: 42,
            outcome: outcome.clone(),
        };
        let debug = format!("{event:?}");
        assert!(debug.contains("DownloadScanCompleted"));
        assert!(debug.contains("download_id: 7"));
        assert!(debug.contains("generation: 42"));
        match event {
            BrowserEvent::DownloadScanCompleted {
                download_id,
                generation,
                outcome: decoded,
            } => {
                assert_eq!((download_id, generation), (7, 42));
                assert_eq!(decoded, outcome);
            }
            _ => panic!("wrong event variant"),
        }
    }
    assert_eq!(
        DownloadNotificationKind::Blocked,
        DownloadNotificationKind::Blocked
    );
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
fn file_permission_origins_normalize_to_a_stable_file_url_without_query_or_fragment() {
    assert_eq!(
        normalize_permission_origin("file:///tmp/page.html?token=1#hash"),
        "file:///tmp/page.html"
    );
    assert_eq!(
        normalize_permission_origin("file:///tmp/page.html"),
        "file:///tmp/page.html"
    );
    assert_eq!(normalize_permission_origin("file://"), "");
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
        match rx.try_recv().map(|queued| queued.event) {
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
fn chrome_text_sanitizer_caps_length_at_max_chars() {
    use super::MAX_CHROME_TEXT_CHARS;
    let raw = format!("{}\u{202E}tail", "é".repeat(MAX_CHROME_TEXT_CHARS + 500));
    let sanitized = sanitize_chrome_text(&raw);
    assert_eq!(sanitized.chars().count(), MAX_CHROME_TEXT_CHARS);
    assert!(!sanitized.contains('\u{202E}'));
    let exact = "x".repeat(MAX_CHROME_TEXT_CHARS);
    assert_eq!(
        sanitize_chrome_text(&exact).chars().count(),
        MAX_CHROME_TEXT_CHARS
    );
}

#[test]
fn address_and_title_events_are_not_droppable_or_rate_limited() {
    assert!(!BrowserEvent::AddressChange {
        tab_id: 1,
        url: "https://example.com/".to_string(),
        sequence: 0,
    }
    .is_droppable_page_event());
    assert!(!BrowserEvent::TitleChange {
        tab_id: 1,
        title: "Example".to_string(),
        sequence: 0,
    }
    .is_droppable_page_event());
    for cosmetic in [
        BrowserEvent::LoadingProgressChange {
            tab_id: 1,
            progress: 0.5,
        },
        BrowserEvent::RequestBlocked { tab_id: 1 },
        BrowserEvent::FaviconUrlChanged {
            tab_id: 1,
            urls: vec!["https://example.com/favicon.ico".to_string()],
        },
        BrowserEvent::ConnectionStatusChange {
            tab_id: 1,
            status: super::ConnectionSecurity::Http,
            generation: 1,
            sequence: 0,
        },
    ] {
        assert!(cosmetic.is_droppable_page_event());
    }
}

#[test]
fn page_event_backlog_caps_only_cosmetic_events() {
    let (tx, rx) = crossbeam_channel::unbounded();
    let sender = BrowserEventSender::new(tx, || {});
    let cap = 4096usize;
    for index in 0..cap {
        sender
            .send(BrowserEvent::RequestBlocked {
                tab_id: index as u64,
            })
            .expect("queue cosmetic event");
    }
    assert_eq!(rx.len(), cap);
    // Cosmetic events at the cap are dropped.
    sender
        .send(BrowserEvent::RequestBlocked { tab_id: 99999 })
        .expect("drop cosmetic event");
    assert_eq!(rx.len(), cap);

    // Address/title are never dropped even at the backlog cap; they coalesce.
    sender
        .send(BrowserEvent::AddressChange {
            tab_id: 7,
            url: "https://first.example/".to_string(),
            sequence: 0,
        })
        .expect("coalesce address");
    sender
        .send(BrowserEvent::AddressChange {
            tab_id: 7,
            url: "https://final.example/".to_string(),
            sequence: 0,
        })
        .expect("coalesce final address");
    sender
        .send(BrowserEvent::TitleChange {
            tab_id: 7,
            title: "Final".to_string(),
            sequence: 0,
        })
        .expect("coalesce title");
    assert_eq!(rx.len(), cap, "coalesced events stay out of the channel");
    assert_eq!(sender.coalesced_len(), 2);
    let drained = sender.drain_coalesced_page_events();
    assert_eq!(drained.len(), 2);
    match &drained[0].event {
        BrowserEvent::AddressChange { tab_id, url, .. } => {
            assert_eq!(*tab_id, 7);
            assert_eq!(url, "https://final.example/");
        }
        other => panic!("expected address event, got {other:?}"),
    }
    match &drained[1].event {
        BrowserEvent::TitleChange { tab_id, title, .. } => {
            assert_eq!(*tab_id, 7);
            assert_eq!(title, "Final");
        }
        other => panic!("expected title event, got {other:?}"),
    }
    assert_eq!(sender.coalesced_len(), 0);
}

#[test]
fn coalescing_slots_are_bounded_and_overflow_falls_back_to_channel() {
    let (tx, rx) = crossbeam_channel::unbounded();
    let sender = BrowserEventSender::new(tx, || {});
    for tab_id in 0..super::MAX_COALESCED_PAGE_TABS as u64 {
        sender
            .send(BrowserEvent::AddressChange {
                tab_id,
                url: format!("https://example.com/{tab_id}"),
                sequence: 0,
            })
            .expect("coalesce address");
    }
    assert_eq!(sender.coalesced_len(), super::MAX_COALESCED_PAGE_TABS);
    // Existing tabs still coalesce to the latest value.
    sender
        .send(BrowserEvent::AddressChange {
            tab_id: 0,
            url: "https://example.com/updated".to_string(),
            sequence: 0,
        })
        .expect("update existing tab");
    assert_eq!(sender.coalesced_len(), super::MAX_COALESCED_PAGE_TABS);
    assert!(rx.is_empty());

    // A new tab beyond the bound is never dropped: it falls back to the
    // reliable channel instead of growing the coalescing map.
    sender
        .send(BrowserEvent::AddressChange {
            tab_id: 999_999,
            url: "https://example.com/overflow".to_string(),
            sequence: 0,
        })
        .expect("overflow event sent through channel");
    assert_eq!(rx.len(), 1);
    assert!(matches!(
        rx.try_recv().map(|queued| queued.event),
        Ok(BrowserEvent::AddressChange {
            tab_id: 999_999,
            ..
        })
    ));
    let drained = sender.drain_coalesced_page_events();
    assert_eq!(drained.len(), super::MAX_COALESCED_PAGE_TABS);
    assert!(matches!(
        drained.iter().find(|queued| matches!(queued.event, BrowserEvent::AddressChange { tab_id: 0, .. })),
        Some(queued) if matches!(&queued.event, BrowserEvent::AddressChange { url, .. } if url == "https://example.com/updated")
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
    use crate::workspace::BankClearStep;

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

#[test]
fn coalesced_drain_preserves_mixed_address_title_sequence_order() {
    let (tx, _rx) = crossbeam_channel::unbounded();
    let sender = BrowserEventSender::new(tx, || {});
    // Title is emitted before address; draining must keep sender sequence
    // order instead of forcing addresses ahead of newer/older titles.
    sender
        .send(BrowserEvent::TitleChange {
            tab_id: 7,
            title: "Old Title".to_string(),
            sequence: 0,
        })
        .expect("queue title");
    sender
        .send(BrowserEvent::AddressChange {
            tab_id: 7,
            url: "https://example.com/final".to_string(),
            sequence: 0,
        })
        .expect("queue address");
    sender
        .send(BrowserEvent::TitleChange {
            tab_id: 7,
            title: "New Title".to_string(),
            sequence: 0,
        })
        .expect("update title");
    let drained = sender.drain_coalesced_page_events();
    assert_eq!(drained.len(), 2);
    let sequences: Vec<u64> = drained.iter().map(|queued| queued.sequence).collect();
    assert!(sequences[0] < sequences[1]);
    assert!(matches!(
        &drained[0].event,
        BrowserEvent::AddressChange { tab_id: 7, url, .. } if url == "https://example.com/final"
    ));
    assert!(matches!(
        &drained[1].event,
        BrowserEvent::TitleChange { tab_id: 7, title, .. } if title == "New Title"
    ));
}

#[test]
fn older_coalesced_sequence_cannot_overwrite_newer_entry() {
    let (tx, _rx) = crossbeam_channel::unbounded();
    let sender = BrowserEventSender::new(tx, || {});
    // Simulate two concurrent senders: the sequence-2 insert takes the lock
    // first, then the older sequence-1 insert arrives.
    sender
        .coalesce_or_return(BrowserEvent::AddressChange {
            tab_id: 9,
            url: "https://newer.example/".to_string(),
            sequence: 2,
        })
        .expect("newer coalesced insert");
    sender
        .coalesce_or_return(BrowserEvent::AddressChange {
            tab_id: 9,
            url: "https://older.example/".to_string(),
            sequence: 1,
        })
        .expect("older coalesced insert accepted as stale");
    let drained = sender.drain_coalesced_page_events();
    assert_eq!(drained.len(), 1);
    assert_eq!(drained[0].sequence, 2);
    assert!(matches!(
        &drained[0].event,
        BrowserEvent::AddressChange { url, .. } if url == "https://newer.example/"
    ));
}

#[test]
fn coalescing_cap_tracks_distinct_tab_union_across_kinds() {
    let (tx, rx) = crossbeam_channel::unbounded();
    let sender = BrowserEventSender::new(tx, || {});
    let max_tabs = super::MAX_COALESCED_PAGE_TABS as u64;
    for tab_id in 0..max_tabs {
        sender
            .send(BrowserEvent::AddressChange {
                tab_id,
                url: format!("https://example.com/{tab_id}"),
                sequence: 0,
            })
            .expect("fill address slots");
    }
    // Adding a title for an already-tracked tab fits in the same distinct-tab
    // union instead of being rejected by a doubled entry count.
    for tab_id in 0..max_tabs {
        sender
            .send(BrowserEvent::TitleChange {
                tab_id,
                title: format!("Tab {tab_id}"),
                sequence: 0,
            })
            .expect("title for tracked tab");
    }
    assert_eq!(sender.coalesced_len(), 2 * super::MAX_COALESCED_PAGE_TABS);
    // A new distinct tab beyond the union cap falls back to the channel in
    // either kind rather than growing either map beyond the bound.
    sender
        .send(BrowserEvent::TitleChange {
            tab_id: max_tabs + 5,
            title: "Overflow".to_string(),
            sequence: 0,
        })
        .expect("overflow title falls back to channel");
    assert_eq!(rx.len(), 1);
    let drained = sender.drain_coalesced_page_events();
    assert_eq!(drained.len(), 2 * super::MAX_COALESCED_PAGE_TABS);
}

#[test]
fn coalesced_drain_orders_latest_status_with_address_and_title() {
    use super::{ConnectionSecurity, TlsVersion};
    let (tx, _rx) = crossbeam_channel::unbounded();
    let sender = BrowserEventSender::new(tx, || {});
    sender
        .send(BrowserEvent::TitleChange {
            tab_id: 7,
            title: "Initial".to_string(),
            sequence: 0,
        })
        .expect("queue title");
    sender
        .send(BrowserEvent::AddressChange {
            tab_id: 7,
            url: "https://example.com/".to_string(),
            sequence: 0,
        })
        .expect("queue address");
    sender
        .send(BrowserEvent::ConnectionStatusChange {
            tab_id: 7,
            status: ConnectionSecurity::Http,
            generation: 1,
            sequence: 0,
        })
        .expect("queue old generation status");
    let https_13 = ConnectionSecurity::Https {
        tls_version: TlsVersion::Tls13,
        certificate_valid: true,
        mixed_content: MixedContent::None,
    };
    sender
        .send(BrowserEvent::ConnectionStatusChange {
            tab_id: 7,
            status: https_13,
            generation: 1,
            sequence: 0,
        })
        .expect("queue latest gen1 status");
    let https_12 = ConnectionSecurity::Https {
        tls_version: TlsVersion::Tls12,
        certificate_valid: true,
        mixed_content: MixedContent::None,
    };
    sender
        .send(BrowserEvent::ConnectionStatusChange {
            tab_id: 7,
            status: https_12,
            generation: 2,
            sequence: 0,
        })
        .expect("queue gen2 status");
    // An older generation arriving later must not overwrite the newer one.
    sender
        .send(BrowserEvent::ConnectionStatusChange {
            tab_id: 7,
            status: ConnectionSecurity::Http,
            generation: 1,
            sequence: 0,
        })
        .expect("stale gen1 status is discarded");
    let drained = sender.drain_coalesced_page_events();
    assert_eq!(drained.len(), 3);
    assert!(matches!(
        &drained[0].event,
        BrowserEvent::TitleChange { tab_id: 7, title, .. } if title == "Initial"
    ));
    assert!(matches!(
        &drained[1].event,
        BrowserEvent::AddressChange { tab_id: 7, url, .. } if url == "https://example.com/"
    ));
    match &drained[2].event {
        BrowserEvent::ConnectionStatusChange {
            tab_id,
            status,
            generation,
            ..
        } => {
            assert_eq!(*tab_id, 7);
            assert_eq!(*status, https_12);
            assert_eq!(*generation, 2);
        }
        other => panic!("expected latest connection status, got {other:?}"),
    }
    assert!(drained[0].sequence < drained[1].sequence);
    assert!(drained[1].sequence < drained[2].sequence);
}

#[test]
fn status_coalescing_prefers_newer_generation_then_sequence() {
    use super::ConnectionSecurity;
    let (tx, _rx) = crossbeam_channel::unbounded();
    let sender = BrowserEventSender::new(tx, || {});
    sender
        .coalesce_or_return(BrowserEvent::ConnectionStatusChange {
            tab_id: 9,
            status: ConnectionSecurity::Http,
            generation: 2,
            sequence: 5,
        })
        .expect("insert gen2 seq5");
    sender
        .coalesce_or_return(BrowserEvent::ConnectionStatusChange {
            tab_id: 9,
            status: ConnectionSecurity::Https {
                tls_version: super::TlsVersion::Tls13,
                certificate_valid: true,
                mixed_content: MixedContent::None,
            },
            generation: 1,
            sequence: 99,
        })
        .expect("older generation accepted as stale");
    sender
        .coalesce_or_return(BrowserEvent::ConnectionStatusChange {
            tab_id: 9,
            status: ConnectionSecurity::Http,
            generation: 2,
            sequence: 4,
        })
        .expect("older sequence accepted as stale");
    let mut drained = sender.drain_coalesced_page_events();
    assert_eq!(drained.len(), 1);
    assert!(matches!(
        &drained[0].event,
        BrowserEvent::ConnectionStatusChange {
            status: ConnectionSecurity::Http,
            generation: 2,
            sequence: 5,
            ..
        }
    ));
    // A newer sequence within the same generation replaces it.
    sender
        .coalesce_or_return(BrowserEvent::ConnectionStatusChange {
            tab_id: 9,
            status: ConnectionSecurity::Https {
                tls_version: super::TlsVersion::Tls12,
                certificate_valid: false,
                mixed_content: MixedContent::None,
            },
            generation: 2,
            sequence: 6,
        })
        .expect("newer sequence replaces");
    drained = sender.drain_coalesced_page_events();
    assert_eq!(drained.len(), 1);
    assert!(matches!(
        &drained[0].event,
        BrowserEvent::ConnectionStatusChange {
            status: ConnectionSecurity::Https {
                tls_version: super::TlsVersion::Tls12,
                certificate_valid: false,
                mixed_content: MixedContent::None,
            },
            generation: 2,
            sequence: 6,
            ..
        }
    ));
}

#[test]
fn status_overflow_uses_bounded_channel_and_drops_at_backlog_cap() {
    use super::ConnectionSecurity;
    let (tx, rx) = crossbeam_channel::unbounded();
    let sender = BrowserEventSender::new(tx, || {});
    let max_tabs = super::MAX_COALESCED_PAGE_TABS as u64;
    for tab_id in 0..max_tabs {
        sender
            .send(BrowserEvent::ConnectionStatusChange {
                tab_id,
                status: ConnectionSecurity::Http,
                generation: 1,
                sequence: 0,
            })
            .expect("coalesce status");
    }
    assert_eq!(sender.coalesced_len(), super::MAX_COALESCED_PAGE_TABS);
    assert!(rx.is_empty());
    // A new distinct tab beyond the coalescing bound falls back to the
    // bounded channel instead of growing the coalescing map.
    sender
        .send(BrowserEvent::ConnectionStatusChange {
            tab_id: max_tabs,
            status: ConnectionSecurity::Http,
            generation: 1,
            sequence: 0,
        })
        .expect("overflow status sent through channel");
    assert_eq!(rx.len(), 1);
    assert!(matches!(
        rx.try_recv().map(|queued| queued.event),
        Ok(BrowserEvent::ConnectionStatusChange { tab_id, .. }) if tab_id == max_tabs
    ));
    // Fill the channel backlog to its cap; further overflow status events are
    // dropped instead of growing the queue without bound.
    let cap = 4096usize;
    for index in 0..cap {
        sender
            .send(BrowserEvent::RequestBlocked {
                tab_id: index as u64,
            })
            .expect("fill channel");
    }
    assert_eq!(rx.len(), cap);
    sender
        .send(BrowserEvent::ConnectionStatusChange {
            tab_id: max_tabs + 1,
            status: ConnectionSecurity::Http,
            generation: 1,
            sequence: 0,
        })
        .expect("drop overflow status at cap");
    assert_eq!(rx.len(), cap);
    assert_eq!(
        sender.drain_coalesced_page_events().len(),
        super::MAX_COALESCED_PAGE_TABS
    );
}

#[test]
fn connection_status_debug_includes_generation_and_sequence() {
    let event = BrowserEvent::ConnectionStatusChange {
        tab_id: 3,
        status: super::ConnectionSecurity::Http,
        generation: 8,
        sequence: 12,
    };
    let debug = format!("{event:?}");
    assert!(debug.contains("ConnectionStatusChange"));
    assert!(debug.contains("generation: 8"));
    assert!(debug.contains("sequence: 12"));
}

#[test]
fn reputation_events_are_debuggable_ordered_and_never_dropped() {
    let callback = TestReputationCheckCallback::default();
    let requested = BrowserEvent::ReputationCheckRequested {
        request_id: 11,
        tab_id: 4,
        url: "https://malware.fixture.test/path".to_string(),
        generation: 9,
        callback: ReputationCheckCallback::Test(callback.clone()),
    };
    assert!(!requested.is_droppable_page_event());
    let debug = format!("{requested:?}");
    assert!(debug.contains("ReputationCheckRequested"));
    assert!(debug.contains("request_id: 11"));
    assert!(debug.contains("tab_id: 4"));
    assert!(debug.contains("generation: 9"));
    assert!(debug.contains("malware.fixture.test"));

    let verdict = ReputationVerdict {
        blocked: true,
        source: "Cached threat feed (fixture.txt)".to_string(),
        reason: "Matched local threat entry host:malware.fixture.test".to_string(),
    };
    let ready = BrowserEvent::ReputationVerdictReady {
        request_id: 11,
        tab_id: 4,
        generation: 9,
        verdict: verdict.clone(),
    };
    assert!(!ready.is_droppable_page_event());
    let ready_debug = format!("{ready:?}");
    assert!(ready_debug.contains("ReputationVerdictReady"));
    assert!(ready_debug.contains("Cached threat feed"));
    match ready {
        BrowserEvent::ReputationVerdictReady {
            request_id,
            tab_id,
            generation,
            verdict: decoded,
        } => {
            assert_eq!(request_id, 11);
            assert_eq!(tab_id, 4);
            assert_eq!(generation, 9);
            assert_eq!(decoded, verdict);
        }
        other => panic!("unexpected event {other:?}"),
    }

    let reloaded = BrowserEvent::ThreatFeedReloaded {
        count: 3,
        error: Some("missing feed directory".to_string()),
    };
    assert!(!reloaded.is_droppable_page_event());
    let reload_debug = format!("{reloaded:?}");
    assert!(reload_debug.contains("ThreatFeedReloaded"));
    assert!(reload_debug.contains("count: 3"));
    assert!(reload_debug.contains("missing feed directory"));

    // Callback seam counts allow/block decisions exactly once per consumed callback.
    let allow_cb = TestReputationCheckCallback::default();
    ReputationCheckCallback::Test(allow_cb.clone()).allow();
    assert_eq!(allow_cb.allowed_calls(), 1);
    assert_eq!(allow_cb.blocked_calls(), 0);
    assert_eq!(allow_cb.calls(), 1);
    let block_cb = TestReputationCheckCallback::default();
    ReputationCheckCallback::Test(block_cb.clone()).block();
    assert_eq!(block_cb.allowed_calls(), 0);
    assert_eq!(block_cb.blocked_calls(), 1);
    let cancel_cb = TestReputationCheckCallback::default();
    ReputationCheckCallback::Test(cancel_cb.clone()).cancel();
    assert_eq!(cancel_cb.calls(), 1);

    // Reputation events keep sender ordering through the channel.
    let (tx, rx) = crossbeam_channel::unbounded();
    let sender = BrowserEventSender::new(tx, || {});
    sender
        .send(BrowserEvent::ThreatFeedReloaded {
            count: 1,
            error: None,
        })
        .expect("send reload");
    sender
        .send(BrowserEvent::ReputationVerdictReady {
            request_id: 1,
            tab_id: 2,
            generation: 3,
            verdict,
        })
        .expect("send verdict");
    let events: Vec<BrowserEvent> = rx.try_iter().map(|queued| queued.event).collect();
    assert!(matches!(
        events.as_slice(),
        [
            BrowserEvent::ThreatFeedReloaded { count: 1, .. },
            BrowserEvent::ReputationVerdictReady { request_id: 1, .. }
        ]
    ));
}

#[test]
fn reputation_ui_actions_are_owned_and_comparable() {
    assert_eq!(
        UiAction::ReloadThreatFeeds,
        UiAction::ReloadThreatFeeds.clone()
    );
    assert_eq!(
        UiAction::DismissInterstitial { tab_id: 7 },
        UiAction::DismissInterstitial { tab_id: 7 }
    );
    assert_ne!(
        UiAction::DismissInterstitial { tab_id: 7 },
        UiAction::DismissInterstitial { tab_id: 8 }
    );
    assert!(format!("{:?}", UiAction::ReloadThreatFeeds).contains("ReloadThreatFeeds"));
    assert!(format!("{:?}", UiAction::DismissInterstitial { tab_id: 7 })
        .contains("DismissInterstitial"));
}
