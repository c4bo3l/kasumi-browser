use super::{
    browser_close_applies_to_tab, browser_created_should_install, browser_identity_matches,
    cef_window_bounds, closed_tab_from, consume_desktop_capture_authorization,
    fallback_favicon_url, idle_timeout_for_pressure, insertion_index, is_blank_navigation_url,
    is_critical_pressure, merge_print_defaults, needs_initial_navigation,
    next_navigation_retry_delay, pinned_insert_index, preferred_favicon_url, ram_pressure,
    remembered_permission_decision, restore_insert_index, should_hibernate_tab,
    should_sync_omnibox, take_pending_permission, BrowserSpawnMode, DesktopCaptureAuthorization,
    FindResultSnapshot, Tab, TabManager, TabState,
};
use crate::browser::download_scan::{
    DownloadScanPolicy, DownloadScanWorker, ScanDecision, ScanFinding,
};
use crate::browser::workspace_context::ContextBucket;
use crate::config::{
    BrowserPreferences, Workspace, WorkspaceColor, WorkspaceIcon, WorkspaceStorageMode,
    TAB_IDLE_TIMEOUT_NORMAL, TAB_IDLE_TIMEOUT_PRESSURE,
};
use crate::events::{
    BrowserEvent, BrowserEventSender, BrowserShortcut, DownloadEngine, DownloadNotificationKind,
    DownloadState, MediaAccessPermissions, MediaPermissionCallback, PrintOptions, PrintPaperSize,
    TestPermissionCallback, UiAction, WebNotification,
};
use crate::events::{FindSnippet, ParallelDownloadEvent};
use crate::storage::db::{BookmarkItem, DbCommand, HistoryItem, SessionTabSnapshot};
use crate::ui::chrome::{ChromeState, InterstitialKind, InterstitialState, PermissionPromptKind};
use crate::ui::platform_view::ContentRect;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::browser::hibernation::test_support::*;

#[test]
fn print_defaults_keep_ui_choices_but_refresh_cef_values() {
    let previous = PrintOptions {
        printer: "Office".to_string(),
        paper: PrintPaperSize::A4,
        copies: 7,
        landscape: true,
        color: false,
        selection_only: true,
    };
    let defaults = PrintOptions {
        printer: "Lab".to_string(),
        paper: PrintPaperSize::Letter,
        copies: 2,
        landscape: false,
        color: true,
        selection_only: true,
    };

    let merged = merge_print_defaults(&previous, &defaults);
    assert_eq!(merged.printer, "Lab");
    assert_eq!(merged.paper, PrintPaperSize::A4);
    assert_eq!(merged.copies, 2);
    assert!(!merged.landscape);
    assert!(merged.color);
    assert!(!merged.selection_only);
}

#[test]
fn pending_permission_is_taken_once_and_removed_from_queue() {
    let mut pending = HashMap::new();
    pending.insert(9, "callback");
    let mut queue = VecDeque::from(vec![8, 9, 10]);

    assert_eq!(
        take_pending_permission(&mut pending, &mut queue, 9),
        Some("callback")
    );
    assert_eq!(queue, VecDeque::from(vec![8, 10]));
    assert_eq!(take_pending_permission(&mut pending, &mut queue, 9), None);
}

#[test]
fn cef_browser_bounds_use_native_pixels_at_high_dpi() {
    let rect = ContentRect {
        x: 208,
        y: 0,
        width: 852,
        height: 760,
        scale_factor: 1.5,
    };
    let bounds = cef_window_bounds(rect);
    #[cfg(any(target_os = "windows", target_os = "linux"))]
    assert_eq!(
        (bounds.x, bounds.y, bounds.width, bounds.height),
        (312, 0, 1278, 1140)
    );
    #[cfg(target_os = "macos")]
    assert_eq!(
        (bounds.x, bounds.y, bounds.width, bounds.height),
        (208, 0, 852, 760)
    );
}

#[test]
fn pump_events_reports_whether_any_event_was_handled() {
    let mut manager = permission_test_manager();
    assert!(!manager.pump_events());
    manager
        .event_sender
        .send(BrowserEvent::RequestBlocked { tab_id: 9 })
        .expect("send event");
    assert!(manager.pump_events());
    assert!(!manager.pump_events());
}

#[test]
fn connection_status_change_event_updates_tab_and_chrome_state() {
    let mut manager = permission_test_manager();
    add_permission_test_tab(&mut manager, 9);
    manager.tab_browser_generations.insert(9, 4);
    let status = crate::events::ConnectionSecurity::Https {
        tls_version: crate::events::TlsVersion::Tls13,
        certificate_valid: true,
        mixed_content: crate::events::MixedContent::None,
    };
    manager
        .event_sender
        .send(BrowserEvent::ConnectionStatusChange {
            tab_id: 9,
            status,
            generation: 4,
            sequence: 0,
        })
        .expect("send status");
    assert!(manager.pump_events());
    assert_eq!(
        manager
            .tabs
            .iter()
            .find(|tab| tab.id == 9)
            .map(|tab| tab.connection_security),
        Some(status)
    );
    let mut state = ChromeState::default();
    manager.update_chrome_state(&mut state);
    assert_eq!(
        state
            .tabs
            .iter()
            .find(|tab| tab.id == 9)
            .map(|tab| tab.connection_security),
        Some(status)
    );
}

#[test]
fn stale_connection_status_generation_and_sequence_are_discarded() {
    use crate::events::ConnectionSecurity;
    let mut manager = permission_test_manager();
    add_permission_test_tab(&mut manager, 9);
    manager.tab_browser_generations.insert(9, 4);
    // Unknown generation before any installed status is discarded.
    manager
        .event_sender
        .send(BrowserEvent::ConnectionStatusChange {
            tab_id: 9,
            status: ConnectionSecurity::Http,
            generation: 3,
            sequence: 0,
        })
        .expect("send stale generation status");
    assert!(manager.pump_events());
    assert_eq!(
        manager.tabs[0].connection_security,
        ConnectionSecurity::Unknown
    );

    let https = ConnectionSecurity::Https {
        tls_version: crate::events::TlsVersion::Tls13,
        certificate_valid: true,
        mixed_content: crate::events::MixedContent::None,
    };
    manager
        .event_sender
        .send(BrowserEvent::ConnectionStatusChange {
            tab_id: 9,
            status: https,
            generation: 4,
            sequence: 0,
        })
        .expect("send current generation status");
    assert!(manager.pump_events());
    assert_eq!(manager.tabs[0].connection_security, https);

    // An older sender sequence for the same generation is discarded.
    manager.handle_browser_event(BrowserEvent::ConnectionStatusChange {
        tab_id: 9,
        status: ConnectionSecurity::Http,
        generation: 4,
        sequence: 1,
    });
    assert_eq!(manager.tabs[0].connection_security, https);
    // An older browser generation is discarded even with a higher sequence.
    manager.handle_browser_event(BrowserEvent::ConnectionStatusChange {
        tab_id: 9,
        status: ConnectionSecurity::Http,
        generation: 3,
        sequence: 999,
    });
    assert_eq!(manager.tabs[0].connection_security, https);
    // Current generation with a newer sequence is accepted.
    manager.handle_browser_event(BrowserEvent::ConnectionStatusChange {
        tab_id: 9,
        status: ConnectionSecurity::Http,
        generation: 4,
        sequence: 999,
    });
    assert_eq!(
        manager.tabs[0].connection_security,
        ConnectionSecurity::Http
    );

    // A status is also accepted from the active pending spawn generation
    // before BrowserCreated installs that generation.
    add_permission_test_tab(&mut manager, 10);
    manager.tab_active_spawn_generation.insert(10, 7);
    manager
        .event_sender
        .send(BrowserEvent::ConnectionStatusChange {
            tab_id: 10,
            status: https,
            generation: 7,
            sequence: 0,
        })
        .expect("send pending generation status");
    assert!(manager.pump_events());
    assert_eq!(
        manager
            .tabs
            .iter()
            .find(|tab| tab.id == 10)
            .map(|tab| tab.connection_security),
        Some(https)
    );
}

#[test]
fn rapid_status_events_keep_latest_current_generation_with_page_fields() {
    use crate::events::ConnectionSecurity;
    let mut manager = permission_test_manager();
    add_permission_test_tab(&mut manager, 9);
    manager.tab_browser_generations.insert(9, 4);
    let https = ConnectionSecurity::Https {
        tls_version: crate::events::TlsVersion::Tls12,
        certificate_valid: true,
        mixed_content: crate::events::MixedContent::None,
    };
    for event in [
        BrowserEvent::TitleChange {
            tab_id: 9,
            title: "Final Title".to_string(),
            sequence: 0,
        },
        BrowserEvent::AddressChange {
            tab_id: 9,
            url: "https://final.example/".to_string(),
            sequence: 0,
        },
        BrowserEvent::ConnectionStatusChange {
            tab_id: 9,
            status: ConnectionSecurity::Http,
            generation: 3,
            sequence: 0,
        },
        BrowserEvent::ConnectionStatusChange {
            tab_id: 9,
            status: https,
            generation: 4,
            sequence: 0,
        },
        BrowserEvent::ConnectionStatusChange {
            tab_id: 9,
            status: ConnectionSecurity::Http,
            generation: 4,
            sequence: 0,
        },
    ] {
        manager.event_sender.send(event).expect("send event");
    }
    assert!(manager.pump_events());
    let tab = manager.tabs.iter().find(|tab| tab.id == 9).expect("tab");
    assert_eq!(tab.title, "Final Title");
    assert_eq!(tab.url, "https://final.example/");
    assert_eq!(tab.connection_security, ConnectionSecurity::Http);
}

#[test]
fn connection_status_resets_and_stale_generation_discarded_on_hibernate_and_wake() {
    use crate::events::ConnectionSecurity;
    let https = ConnectionSecurity::Https {
        tls_version: crate::events::TlsVersion::Tls13,
        certificate_valid: true,
        mixed_content: crate::events::MixedContent::None,
    };
    let mut manager = permission_test_manager();
    add_permission_test_tab(&mut manager, 9);
    manager.tabs[0].state = TabState::Background {
        since: Instant::now(),
    };
    manager.tabs[0].connection_security = https;
    manager.tab_browser_generations.insert(9, 4);
    assert!(manager.hibernate_tab(9));
    assert_eq!(manager.tabs[0].state, TabState::Hibernated);
    assert_eq!(
        manager.tabs[0].connection_security,
        ConnectionSecurity::Unknown
    );
    assert!(!manager.tab_browser_generations.contains_key(&9));
    assert!(!manager.status_event_sequences.contains_key(&9));
    // Late status from the hibernated browser generation is discarded.
    manager
        .event_sender
        .send(BrowserEvent::ConnectionStatusChange {
            tab_id: 9,
            status: https,
            generation: 4,
            sequence: 0,
        })
        .expect("send stale after hibernate");
    assert!(manager.pump_events());
    assert_eq!(
        manager.tabs[0].connection_security,
        ConnectionSecurity::Unknown
    );

    // A hibernated tab with stale stored state wakes showing Unknown until
    // the new browser generation reports its own status.
    manager.tabs[0].connection_security = https;
    manager.tab_browser_generations.insert(9, 4);
    manager.focus_tab(9);
    assert_eq!(manager.tabs[0].state, TabState::Active);
    assert_eq!(
        manager.tabs[0].connection_security,
        ConnectionSecurity::Unknown
    );
    assert!(!manager.tab_browser_generations.contains_key(&9));
    manager
        .event_sender
        .send(BrowserEvent::ConnectionStatusChange {
            tab_id: 9,
            status: https,
            generation: 4,
            sequence: 0,
        })
        .expect("send stale after wake");
    assert!(manager.pump_events());
    assert_eq!(
        manager.tabs[0].connection_security,
        ConnectionSecurity::Unknown
    );
}

#[test]
fn spawn_browser_resets_connection_status_and_discards_old_generation() {
    use crate::events::ConnectionSecurity;
    let root = test_workspace_cache_root();
    std::fs::write(root.join("shared"), b"blocked").expect("seed shared blocker");
    let (tx, rx) = crossbeam_channel::unbounded();
    let mut manager = TabManager::new(
        BrowserEventSender::new(tx, || {}),
        rx,
        std::ptr::null_mut(),
        ContentRect {
            x: 0,
            y: 0,
            width: 800,
            height: 600,
            scale_factor: 1.0,
        },
        None,
        root.clone(),
        &BrowserPreferences::default(),
        vec![Workspace::default_workspace()],
        vec![],
    );
    add_permission_test_tab(&mut manager, 1);
    let https = ConnectionSecurity::Https {
        tls_version: crate::events::TlsVersion::Tls13,
        certificate_valid: true,
        mixed_content: crate::events::MixedContent::None,
    };
    manager.tabs[0].connection_security = https;
    manager.tab_browser_generations.insert(1, 4);
    assert!(!manager.spawn_browser(1, "https://example.com", false));
    assert_eq!(
        manager.tabs[0].connection_security,
        ConnectionSecurity::Unknown
    );
    assert!(!manager.tab_browser_generations.contains_key(&1));
    manager
        .event_sender
        .send(BrowserEvent::ConnectionStatusChange {
            tab_id: 1,
            status: https,
            generation: 4,
            sequence: 0,
        })
        .expect("send stale after spawn reset");
    assert!(manager.pump_events());
    assert_eq!(
        manager.tabs[0].connection_security,
        ConnectionSecurity::Unknown
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn idle_tick_does_not_request_a_redraw() {
    let mut manager = permission_test_manager();
    manager.sys = None;
    let now = Instant::now();
    manager.last_ram_check = now + Duration::from_secs(60);
    manager.last_tick = now;
    assert!(!manager.tick());
    assert!(!manager.tick());
}

#[test]
fn tick_reports_visible_change_only_when_a_tab_hibernates() {
    let mut manager = permission_test_manager();
    manager.sys = None;
    add_permission_test_tab(&mut manager, 1);
    manager.active_tab_id = Some(1);
    add_permission_test_tab(&mut manager, 2);
    if let Some(tab) = manager.tabs.iter_mut().find(|tab| tab.id == 2) {
        tab.state = TabState::Background {
            since: Instant::now() - Duration::from_secs(5),
        };
    }
    manager.idle_timeout = Duration::from_secs(1);
    manager.ram_used_bytes = 0;
    manager.ram_total_bytes = 1;
    let now = Instant::now();
    manager.last_ram_check = now + Duration::from_secs(60);
    manager.last_tick = now - Duration::from_secs(2);

    assert!(manager.tick());
    assert_eq!(
        manager
            .tabs
            .iter()
            .find(|tab| tab.id == 2)
            .map(|tab| &tab.state),
        Some(&TabState::Hibernated)
    );
    assert!(
        !manager.tick(),
        "a subsequent idle tick must not report a visible change"
    );
}

#[test]
fn critical_ram_pressure_hibernates_background_tabs_and_reports_change() {
    let mut manager = permission_test_manager();
    manager.sys = None;
    add_permission_test_tab(&mut manager, 1);
    manager.active_tab_id = Some(1);
    add_permission_test_tab(&mut manager, 2);
    if let Some(tab) = manager.tabs.iter_mut().find(|tab| tab.id == 2) {
        tab.state = TabState::Background {
            since: Instant::now(),
        };
    }
    // Critical threshold is >= 90% used RAM; high-pressure timeout shrinking
    // does not apply to this immediate-hibernate path.
    manager.ram_used_bytes = 90;
    manager.ram_total_bytes = 100;
    let now = Instant::now();
    manager.last_ram_check = now + Duration::from_secs(60);
    manager.last_tick = now - Duration::from_secs(2);

    assert!(
        manager.tick(),
        "critical RAM-pressure hibernation must request a visible chrome redraw"
    );
    assert_eq!(
        manager
            .tabs
            .iter()
            .find(|tab| tab.id == 1)
            .map(|tab| &tab.state),
        Some(&TabState::Active),
        "the active tab must never be hibernated"
    );
    assert_eq!(
        manager
            .tabs
            .iter()
            .find(|tab| tab.id == 2)
            .map(|tab| &tab.state),
        Some(&TabState::Hibernated)
    );

    // With only the active tab left, pressing the same critical pressure must
    // not report a visible change anymore.
    let now = Instant::now();
    manager.last_ram_check = now - Duration::from_secs(10);
    manager.last_tick = now - Duration::from_secs(2);
    assert!(!manager.tick());
}

#[test]
fn notification_permission_requests_queue_a_native_prompt() {
    let mut manager = permission_test_manager();
    add_permission_test_tab(&mut manager, 7);
    manager
        .event_sender
        .send(BrowserEvent::NotificationPermissionRequested {
            request_id: 11,
            tab_id: 7,
            origin: "https://chat.example/".to_string(),
            token: "token-1".to_string(),
        })
        .expect("send notification permission");
    manager.pump_events();

    assert_eq!(manager.pending_notification_permissions.len(), 1);
    assert_eq!(
        manager.active_notification_permission_request_id(),
        Some(11)
    );
    let mut state = ChromeState::default();
    manager.update_chrome_state(&mut state);
    let prompt = state.permission_prompt.expect("notification prompt");
    assert_eq!(prompt.kind, PermissionPromptKind::Notifications);
    assert_eq!(prompt.origin, "https://chat.example");
    assert_eq!(prompt.label, "notifications");

    manager.handle_ui_action(UiAction::ResolveNotificationPermission {
        request_id: 11,
        granted: true,
        persist: true,
    });
    assert!(manager.pending_notification_permissions.is_empty());
    assert_eq!(
        manager.saved_site_permissions.get(&(
            "https://chat.example".to_string(),
            "notifications".to_string()
        )),
        Some(&true)
    );
}

#[test]
fn saved_notification_permission_resolves_without_a_prompt() {
    let mut manager = permission_test_manager();
    add_permission_test_tab(&mut manager, 7);
    manager.saved_site_permissions.insert(
        (
            "https://chat.example".to_string(),
            "notifications".to_string(),
        ),
        true,
    );
    manager
        .event_sender
        .send(BrowserEvent::NotificationPermissionRequested {
            request_id: 12,
            tab_id: 7,
            origin: "https://chat.example".to_string(),
            token: "token-2".to_string(),
        })
        .expect("send notification permission");
    manager.pump_events();

    assert!(manager.pending_notification_permissions.is_empty());
}

#[test]
fn notifications_without_a_saved_grant_are_dropped() {
    let mut manager = permission_test_manager();
    add_permission_test_tab(&mut manager, 7);
    let notification = WebNotification {
        id: "kn-1".to_string(),
        tab_id: 7,
        origin: "https://chat.example".to_string(),
        title: "Build finished".to_string(),
        body: String::new(),
        tag: String::new(),
        require_interaction: false,
    };
    manager
        .event_sender
        .send(BrowserEvent::WebNotificationShown(notification.clone()))
        .expect("send notification");
    manager.pump_events();
    assert!(manager.consume_web_notifications().is_empty());

    manager.saved_site_permissions.insert(
        (
            "https://chat.example".to_string(),
            "notifications".to_string(),
        ),
        true,
    );
    manager
        .event_sender
        .send(BrowserEvent::WebNotificationShown(notification))
        .expect("send granted notification");
    manager.pump_events();
    let shown = manager.consume_web_notifications();
    assert_eq!(shown.len(), 1);
    assert_eq!(shown[0].origin, "https://chat.example");
}

#[test]
fn committed_navigation_discards_permission_callback() {
    let mut manager = permission_test_manager();
    add_permission_test_tab(&mut manager, 1);
    let callback = add_pending_permission(&mut manager, 10, 1);

    manager.handle_browser_event(BrowserEvent::AddressChange {
        tab_id: 1,
        url: "https://meet.example/call".to_string(),
        sequence: 0,
    });

    assert_permission_discarded(&manager, &callback);
}

#[test]
fn browser_closed_discards_permission_callback() {
    let mut manager = permission_test_manager();
    add_permission_test_tab(&mut manager, 1);
    let callback = add_pending_permission(&mut manager, 11, 1);

    manager.handle_browser_event(BrowserEvent::BrowserClosed {
        tab_id: 1,
        browser_id: None,
    });

    assert_permission_discarded(&manager, &callback);
}

#[test]
fn hibernation_discards_permission_callback() {
    let mut manager = permission_test_manager();
    add_permission_test_tab(&mut manager, 1);
    let callback = add_pending_permission(&mut manager, 12, 1);

    manager.hibernate_tab(1);

    assert_permission_discarded(&manager, &callback);
}

#[test]
fn shutdown_and_tab_close_discard_permission_callbacks() {
    let mut manager = permission_test_manager();
    add_permission_test_tab(&mut manager, 1);
    add_permission_test_tab(&mut manager, 2);
    let first = add_pending_permission(&mut manager, 13, 1);
    let second = add_pending_permission(&mut manager, 14, 2);

    manager.close_tab(1);
    assert_eq!(first.calls(), 0);
    assert!(manager
        .pending_media_permissions
        .values()
        .all(|pending| pending.tab_id != 1));

    manager.close_all_browsers();
    assert_eq!(second.calls(), 0);
    assert!(manager.pending_media_permissions.is_empty());
    assert!(manager.pending_media_permission_queue.is_empty());
}

#[test]
fn explicit_permission_resolution_invokes_callback_once() {
    let mut manager = permission_test_manager();
    add_permission_test_tab(&mut manager, 1);
    let callback = add_pending_permission(&mut manager, 15, 1);

    manager.resolve_media_permission(15, true, true);
    assert_eq!(
        callback.granted.load(std::sync::atomic::Ordering::SeqCst),
        1
    );
    assert_eq!(callback.calls(), 1);

    manager.resolve_media_permission(15, false, true);
    assert_eq!(callback.calls(), 1);
    assert!(manager.pending_media_permissions.is_empty());
}

#[test]
fn one_decision_resolves_the_matching_permission_group() {
    let mut manager = permission_test_manager();
    add_permission_test_tab(&mut manager, 1);
    let content_prompt = add_pending_permission_with(
        &mut manager,
        16,
        1,
        MediaAccessPermissions::AUDIO | MediaAccessPermissions::VIDEO,
        Some(7),
    );
    let media_access = add_pending_permission_with(
        &mut manager,
        17,
        1,
        MediaAccessPermissions::AUDIO | MediaAccessPermissions::VIDEO,
        None,
    );
    let unrelated =
        add_pending_permission_with(&mut manager, 18, 1, MediaAccessPermissions::VIDEO, None);

    manager.resolve_media_permission(16, true, true);

    assert_eq!(
        content_prompt
            .granted
            .load(std::sync::atomic::Ordering::SeqCst),
        1
    );
    assert_eq!(
        media_access
            .granted
            .load(std::sync::atomic::Ordering::SeqCst),
        1
    );
    assert_eq!(unrelated.calls(), 0);
    assert_eq!(
        manager.pending_media_permission_queue,
        VecDeque::from(vec![18])
    );
}

#[test]
fn remembered_audio_waits_for_a_video_request_before_resolving() {
    let mut manager = permission_test_manager();
    add_permission_test_tab(&mut manager, 1);
    let audio =
        add_pending_permission_with(&mut manager, 19, 1, MediaAccessPermissions::AUDIO, None);
    manager
        .pending_media_permissions
        .get_mut(&19)
        .expect("audio request")
        .auto_resolve = Some((Instant::now() + Duration::from_secs(60), true));

    manager.resolve_ready_auto_media_permissions();
    assert_eq!(audio.calls(), 0);
    assert_eq!(manager.active_media_permission_request_id(), None);

    manager
        .pending_media_permissions
        .get_mut(&19)
        .expect("audio request")
        .auto_resolve = Some((Instant::now() - Duration::from_millis(1), true));
    manager.resolve_ready_auto_media_permissions();
    assert_eq!(audio.granted.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert!(manager.pending_media_permissions.is_empty());
}

#[test]
fn saved_permission_decision_requires_a_uniform_answer() {
    let mut saved = BTreeMap::new();
    saved.insert(
        ("https://example.com".to_string(), "camera".to_string()),
        true,
    );
    saved.insert(
        ("https://example.com".to_string(), "microphone".to_string()),
        true,
    );

    assert_eq!(
        remembered_permission_decision(&saved, "https://example.com", 3),
        Some(true)
    );
    assert_eq!(
        remembered_permission_decision(&saved, "https://other.example", 3),
        None
    );
    assert_eq!(
        remembered_permission_decision(&saved, "https://example.com", 0),
        None
    );

    saved.insert(
        ("https://example.com".to_string(), "microphone".to_string()),
        false,
    );
    assert_eq!(
        remembered_permission_decision(&saved, "https://example.com", 3),
        None
    );
}

#[test]
fn terminal_downloads_queue_native_notifications_once() {
    let (tx, rx) = crossbeam_channel::unbounded();
    let mut manager = TabManager::new(
        BrowserEventSender::new(tx, || {}),
        rx,
        std::ptr::null_mut(),
        ContentRect {
            x: 0,
            y: 0,
            width: 800,
            height: 600,
            scale_factor: 1.0,
        },
        None,
        test_workspace_cache_root(),
        &BrowserPreferences::default(),
        vec![Workspace::default_workspace()],
        vec![],
    );

    manager.tab_context_buckets.insert(1, ContextBucket::Shared);
    manager.record_download(test_download_info(DownloadState::InProgress), None);
    assert!(manager.consume_download_notifications().is_empty());

    manager.record_download(test_download_info(DownloadState::Completed), None);
    let notifications = manager.consume_download_notifications();
    assert_eq!(notifications.len(), 1);
    assert_eq!(notifications[0].download_id, 7);
    assert_eq!(notifications[0].file_name, "file.zip");
    assert_eq!(notifications[0].kind, DownloadNotificationKind::Completed);
    assert!(manager.consume_download_notifications().is_empty());

    manager.record_download(test_download_info(DownloadState::Interrupted), None);
    let notifications = manager.consume_download_notifications();
    assert_eq!(notifications.len(), 1);
    assert_eq!(notifications[0].kind, DownloadNotificationKind::Failed);
}

#[test]
fn first_observed_terminal_download_still_notifies() {
    let (tx, rx) = crossbeam_channel::unbounded();
    let mut manager = TabManager::new(
        BrowserEventSender::new(tx, || {}),
        rx,
        std::ptr::null_mut(),
        ContentRect {
            x: 0,
            y: 0,
            width: 800,
            height: 600,
            scale_factor: 1.0,
        },
        None,
        test_workspace_cache_root(),
        &BrowserPreferences::default(),
        vec![Workspace::default_workspace()],
        vec![],
    );

    manager.record_download(
        test_download_info_with_id(8, DownloadState::Completed),
        None,
    );
    let notifications = manager.consume_download_notifications();
    assert_eq!(notifications.len(), 1);
    assert_eq!(notifications[0].download_id, 8);
    assert_eq!(notifications[0].kind, DownloadNotificationKind::Completed);
}

#[test]
fn background_browser_spawns_run_while_another_tab_is_active() {
    assert!(BrowserSpawnMode::Background.allows(false));
    assert!(BrowserSpawnMode::Background.allows(true));
    assert!(!BrowserSpawnMode::ActiveOnly.allows(false));
    assert!(BrowserSpawnMode::ActiveOnly.allows(true));
}

#[test]
fn ram_pressure_handles_normal_and_zero_total_memory() {
    assert_eq!(ram_pressure(50, 100), 0.5);
    assert_eq!(ram_pressure(0, 100), 0.0);
    assert_eq!(ram_pressure(10, 0), 0.0);
    assert_eq!(ram_pressure(120, 100), 1.2);
}

#[test]
fn memory_pressure_thresholds_use_exact_boundaries() {
    assert!(!is_critical_pressure(0.899_999));
    assert!(is_critical_pressure(0.9));
    assert!(is_critical_pressure(1.0));

    assert_eq!(
        idle_timeout_for_pressure(0.0, TAB_IDLE_TIMEOUT_NORMAL),
        TAB_IDLE_TIMEOUT_NORMAL
    );
    assert_eq!(
        idle_timeout_for_pressure(0.799_999, TAB_IDLE_TIMEOUT_NORMAL),
        TAB_IDLE_TIMEOUT_NORMAL
    );
    assert_eq!(
        idle_timeout_for_pressure(0.8, TAB_IDLE_TIMEOUT_NORMAL),
        TAB_IDLE_TIMEOUT_PRESSURE
    );
    assert_eq!(
        idle_timeout_for_pressure(0.95, TAB_IDLE_TIMEOUT_NORMAL),
        TAB_IDLE_TIMEOUT_PRESSURE
    );
    assert_ne!(TAB_IDLE_TIMEOUT_NORMAL, Duration::from_secs(30));

    // A shorter user timeout is never lengthened by RAM pressure.
    let short = Duration::from_secs(20);
    assert_eq!(idle_timeout_for_pressure(0.95, short), short);
    assert_eq!(idle_timeout_for_pressure(0.1, short), short);
}

#[test]
fn omnibox_sync_respects_focus_and_identity_changes() {
    assert!(!should_sync_omnibox(
        true,
        Some(1),
        "https://old.example",
        Some(1),
        "https://new.example",
        "typing"
    ));
    assert!(!should_sync_omnibox(
        false,
        Some(1),
        "https://example.com",
        Some(1),
        "https://example.com",
        "https://example.com"
    ));
    assert!(should_sync_omnibox(
        false,
        Some(1),
        "https://old.example",
        Some(2),
        "https://new.example",
        "https://old.example"
    ));
    assert!(should_sync_omnibox(
        false,
        Some(1),
        "https://old.example",
        Some(1),
        "https://new.example",
        "https://old.example"
    ));
    assert!(should_sync_omnibox(
        false,
        Some(1),
        "https://example.com",
        Some(1),
        "https://example.com",
        "https://typed.example"
    ));
    assert!(should_sync_omnibox(
        false,
        Some(1),
        "https://example.com",
        None,
        "",
        ""
    ));
}

#[test]
fn hibernation_decision_respects_active_state_and_idle_boundary() {
    let now = Instant::now();
    let timeout = Duration::from_secs(30);

    assert!(!should_hibernate_tab(
        &TabState::Active,
        false,
        now,
        timeout
    ));
    assert!(!should_hibernate_tab(
        &TabState::Hibernated,
        false,
        now,
        timeout
    ));

    let fresh = TabState::Background {
        since: now - Duration::from_secs(10),
    };
    assert!(!should_hibernate_tab(&fresh, false, now, timeout));

    let expired = TabState::Background {
        since: now - Duration::from_secs(30),
    };
    assert!(should_hibernate_tab(&expired, false, now, timeout));
    assert!(!should_hibernate_tab(&expired, true, now, timeout));

    let long_idle = TabState::Background {
        since: now - TAB_IDLE_TIMEOUT_NORMAL,
    };
    assert!(!should_hibernate_tab(
        &long_idle,
        false,
        now,
        TAB_IDLE_TIMEOUT_NORMAL + Duration::from_secs(1)
    ));
}

#[test]
fn fallback_favicon_url_only_uses_http_origins() {
    assert_eq!(
        fallback_favicon_url("https://www.youtube.com/watch?v=x"),
        Some("https://www.youtube.com/favicon.ico".to_string())
    );
    assert_eq!(
        fallback_favicon_url("http://example.com:8080/path?q=1"),
        Some("http://example.com:8080/favicon.ico".to_string())
    );
    assert_eq!(
        fallback_favicon_url("view-source:https://example.com/"),
        Some("https://example.com/favicon.ico".to_string())
    );
    assert_eq!(fallback_favicon_url("ftp://example.com"), None);
    assert_eq!(fallback_favicon_url("file:///tmp/page.html"), None);
    assert_eq!(fallback_favicon_url("not a url"), None);
}

#[test]
fn blank_navigation_urls_are_detected_case_insensitively() {
    assert!(is_blank_navigation_url(""));
    assert!(is_blank_navigation_url("   "));
    assert!(is_blank_navigation_url("about:blank"));
    assert!(is_blank_navigation_url(" ABOUT:BLANK "));
    assert!(!is_blank_navigation_url("https://example.com"));
}

#[test]
fn navigation_retry_delays_are_finite_and_increase() {
    assert_eq!(
        next_navigation_retry_delay(0),
        Some(Duration::from_millis(750))
    );
    assert_eq!(
        next_navigation_retry_delay(1),
        Some(Duration::from_millis(1_500))
    );
    assert_eq!(
        next_navigation_retry_delay(2),
        Some(Duration::from_millis(3_000))
    );
    assert_eq!(next_navigation_retry_delay(3), None);
}

#[test]
fn initial_navigation_is_reissued_only_for_blank_frames() {
    assert!(needs_initial_navigation("", "https://example.com"));
    assert!(needs_initial_navigation("   ", "https://example.com"));
    assert!(needs_initial_navigation(
        "about:blank",
        "https://example.com"
    ));
    assert!(needs_initial_navigation(
        "ABOUT:BLANK",
        "https://example.com"
    ));
    assert!(!needs_initial_navigation(
        "https://example.com",
        "https://example.com"
    ));
    assert!(!needs_initial_navigation("about:blank", ""));
}

#[test]
fn restore_insert_index_clamps_to_current_tab_count() {
    assert_eq!(restore_insert_index(0, 0), 0);
    assert_eq!(restore_insert_index(2, 5), 2);
    assert_eq!(restore_insert_index(5, 5), 5);
    assert_eq!(restore_insert_index(99, 3), 3);
}

#[test]
fn closed_tab_captures_url_title_and_original_position() {
    let tab = Tab {
        id: 7,
        workspace_id: 1,
        url: "https://example.com/article".to_string(),
        title: "Example Article".to_string(),
        is_loading: false,
        can_go_back: true,
        can_go_forward: false,
        blocked_requests: 12,
        adblock_enabled: Arc::new(AtomicBool::new(true)),
        connection_security: crate::events::ConnectionSecurity::Unknown,
        pinned: true,
        state: TabState::Background {
            since: Instant::now(),
        },
        browser: None,
        favicon: None,
        devtools: super::TabDevTools::default(),
    };

    let closed = closed_tab_from(&tab, 3);
    assert_eq!(closed.url, tab.url);
    assert_eq!(closed.title, tab.title);
    assert_eq!(closed.index, 3);
    assert!(closed.pinned);
}

#[test]
fn pinned_insertion_indexes_preserve_section_order() {
    let tabs = vec![
        Tab {
            id: 1,
            workspace_id: 1,
            url: "https://pinned.example".to_string(),
            title: "Pinned".to_string(),
            is_loading: false,
            can_go_back: false,
            can_go_forward: false,
            blocked_requests: 0,
            adblock_enabled: Arc::new(AtomicBool::new(true)),
            connection_security: crate::events::ConnectionSecurity::Unknown,
            pinned: true,
            state: TabState::Active,
            browser: None,
            favicon: None,
            devtools: super::TabDevTools::default(),
        },
        Tab {
            id: 2,
            workspace_id: 1,
            url: "https://pinned-two.example".to_string(),
            title: "Pinned Two".to_string(),
            is_loading: false,
            can_go_back: false,
            can_go_forward: false,
            blocked_requests: 0,
            adblock_enabled: Arc::new(AtomicBool::new(true)),
            connection_security: crate::events::ConnectionSecurity::Unknown,
            pinned: true,
            state: TabState::Hibernated,
            browser: None,
            favicon: None,
            devtools: super::TabDevTools::default(),
        },
        Tab {
            id: 3,
            workspace_id: 1,
            url: "https://regular.example".to_string(),
            title: "Regular".to_string(),
            is_loading: false,
            can_go_back: false,
            can_go_forward: false,
            blocked_requests: 0,
            adblock_enabled: Arc::new(AtomicBool::new(true)),
            connection_security: crate::events::ConnectionSecurity::Unknown,
            pinned: false,
            state: TabState::Hibernated,
            browser: None,
            favicon: None,
            devtools: super::TabDevTools::default(),
        },
    ];

    assert_eq!(pinned_insert_index(&tabs, 1, None), 2);
    assert_eq!(pinned_insert_index(&tabs, 1, Some(0)), 1);
    assert_eq!(insertion_index(&tabs, 1, None, true), 2);
    assert_eq!(insertion_index(&tabs, 1, Some(99), true), 2);
    assert_eq!(insertion_index(&tabs, 1, None, false), 3);
    assert_eq!(insertion_index(&tabs, 1, Some(0), false), 2);
}

#[test]
fn close_other_tabs_never_closes_pinned_tabs() {
    let (mut manager, mut db_rx, active_id) = test_manager_with_storage();
    let pinned_id = manager.create_tab(Some("https://pinned.example".to_string()), false);
    manager.toggle_pin_tab(pinned_id);
    let other_id = manager.create_tab(Some("https://other.example".to_string()), false);
    let _ = drain_db_commands(&mut db_rx);

    manager.handle_ui_action(UiAction::CloseOtherTabs { tab_id: active_id });

    let mut remaining: Vec<u64> = manager.tabs.iter().map(|tab| tab.id).collect();
    remaining.sort_unstable();
    let mut expected = vec![active_id, pinned_id];
    expected.sort_unstable();
    assert_eq!(remaining, expected, "pinned tab must survive close-other");
    assert!(!remaining.contains(&other_id));

    // A pinned source tab may still close the other unpinned tabs.
    manager.handle_ui_action(UiAction::CloseOtherTabs { tab_id: pinned_id });
    let remaining: Vec<u64> = manager.tabs.iter().map(|tab| tab.id).collect();
    assert_eq!(remaining, vec![pinned_id]);
}

#[test]
fn moving_a_bookmark_onto_an_existing_url_is_rejected() {
    let (tx, rx) = crossbeam_channel::unbounded();
    let mut workspaces = vec![Workspace::default_workspace()];
    let mut work = Workspace::default_workspace();
    work.id = 2;
    work.name = "Work".to_string();
    work.is_default = false;
    work.is_active = false;
    workspaces.push(work);

    let mut manager = TabManager::new(
        BrowserEventSender::new(tx, || {}),
        rx,
        std::ptr::null_mut(),
        ContentRect {
            x: 0,
            y: 0,
            width: 800,
            height: 600,
            scale_factor: 1.0,
        },
        None,
        test_workspace_cache_root(),
        &BrowserPreferences::default(),
        workspaces,
        vec![],
    );
    // Same URL in two workspaces. Moving the Personal row into Work must
    // be rejected because Work already owns that URL.
    manager.bookmarks.push(BookmarkItem {
        id: -1,
        workspace_id: 1,
        url: "https://shared.example".to_string(),
        title: "Old".to_string(),
        folder: "Personal".to_string(),
    });
    manager.bookmarks.push(BookmarkItem {
        id: -1,
        workspace_id: 2,
        url: "https://shared.example".to_string(),
        title: "Target".to_string(),
        folder: "Work".to_string(),
    });

    manager.save_bookmark(
        1,
        "https://shared.example".to_string(),
        2,
        "https://shared.example".to_string(),
        "Edited".to_string(),
        "Work".to_string(),
    );

    assert_eq!(manager.bookmarks.len(), 2);
    assert_eq!(manager.bookmarks[0].workspace_id, 1);
    assert_eq!(manager.bookmarks[0].url, "https://shared.example");
    assert_eq!(manager.bookmarks[0].title, "Old");
    assert_eq!(manager.bookmarks[1].workspace_id, 2);
    assert_eq!(manager.bookmarks[1].title, "Target");
}

#[test]
fn preferred_favicon_url_prefers_site_icon_candidates() {
    assert_eq!(preferred_favicon_url(&[]), None);

    let urls = vec![
        "https://example.com/apple-touch-icon.png".to_string(),
        "https://example.com/icon-512.png".to_string(),
        "https://example.com/favicon.ico".to_string(),
    ];
    assert_eq!(
        preferred_favicon_url(&urls),
        Some("https://example.com/favicon.ico".to_string())
    );

    let urls = vec![
        "https://example.com/apple-touch-icon.png".to_string(),
        "https://example.com/theme-icon.png".to_string(),
    ];
    assert_eq!(
        preferred_favicon_url(&urls),
        Some("https://example.com/apple-touch-icon.png".to_string())
    );

    let urls = vec![
        "https://example.com/favicon-32x32.png".to_string(),
        "https://example.com/legacy.ico".to_string(),
    ];
    assert_eq!(
        preferred_favicon_url(&urls),
        Some("https://example.com/favicon-32x32.png".to_string())
    );

    let urls = vec![
        "https://cdn.example.com/a.png".to_string(),
        "https://cdn.example.com/b.png".to_string(),
    ];
    assert_eq!(
        preferred_favicon_url(&urls),
        Some("https://cdn.example.com/a.png".to_string())
    );
}

#[test]
fn reloaded_bookmarks_and_history_mirror_into_chrome_state() {
    let mut manager = permission_test_manager();
    manager
        .event_sender
        .send(BrowserEvent::BookmarksReloaded {
            bookmarks: vec![
                BookmarkItem {
                    id: 1,
                    workspace_id: Workspace::DEFAULT_ID,
                    url: "https://docs.example".to_string(),
                    title: "Docs".to_string(),
                    folder: "Personal".to_string(),
                },
                BookmarkItem {
                    id: 2,
                    workspace_id: Workspace::PRIVATE_ID,
                    url: "https://secret.example".to_string(),
                    title: "Secret".to_string(),
                    folder: "Private".to_string(),
                },
            ],
        })
        .expect("send bookmark reload");
    manager
        .event_sender
        .send(BrowserEvent::HistoryLoaded {
            items: vec![HistoryItem {
                url: "https://docs.example".to_string(),
                title: "Docs".to_string(),
                visit_count: 2,
                last_visited: 100,
            }],
        })
        .expect("send history load");
    manager.pump_events();

    let mut state = ChromeState::default();
    manager.update_chrome_state(&mut state);
    assert_eq!(state.bookmarks.len(), 1);
    assert_eq!(state.bookmarks[0].url, "https://docs.example");
    assert_eq!(state.history.len(), 1);
    assert_eq!(state.history[0].url, "https://docs.example");
}

#[test]
fn history_shortcut_event_is_consumed_once() {
    let mut manager = permission_test_manager();
    manager
        .event_sender
        .send(BrowserEvent::BrowserShortcut {
            tab_id: 0,
            shortcut: BrowserShortcut::OpenHistory,
        })
        .expect("send history shortcut");
    manager.pump_events();

    assert!(manager.consume_history_request());
    assert!(!manager.consume_history_request());
}

#[test]
fn desktop_capture_authorization_is_origin_bound_expiring_and_limited() {
    let now = Instant::now();
    let mut authorizations = HashMap::new();
    authorizations.insert(
        4,
        DesktopCaptureAuthorization::new("https://meet.example".to_string(), now),
    );
    // Wrong request origin is rejected and clears the grant.
    assert!(!consume_desktop_capture_authorization(
        &mut authorizations,
        4,
        "https://evil.example",
        "https://meet.example",
        now
    ));
    assert!(authorizations.is_empty());

    authorizations.insert(
        4,
        DesktopCaptureAuthorization::new("https://meet.example".to_string(), now),
    );
    // A navigation changes the committed tab origin, invalidating the grant.
    assert!(!consume_desktop_capture_authorization(
        &mut authorizations,
        4,
        "https://meet.example",
        "https://other.example",
        now
    ));
    assert!(authorizations.is_empty());

    authorizations.insert(
        4,
        DesktopCaptureAuthorization::new("https://meet.example".to_string(), now),
    );
    assert!(consume_desktop_capture_authorization(
        &mut authorizations,
        4,
        "https://meet.example",
        "https://meet.example",
        now
    ));
    assert!(!authorizations.contains_key(&4));

    authorizations.insert(
        4,
        DesktopCaptureAuthorization::new_with_audio_fallback(
            "https://meet.example".to_string(),
            now,
        ),
    );
    for _ in 0..2 {
        assert!(consume_desktop_capture_authorization(
            &mut authorizations,
            4,
            "https://meet.example",
            "https://meet.example",
            now
        ));
    }
    assert!(!authorizations.contains_key(&4));
    assert!(!consume_desktop_capture_authorization(
        &mut authorizations,
        4,
        "https://meet.example",
        "https://meet.example",
        now
    ));

    authorizations.insert(
        4,
        DesktopCaptureAuthorization::new("https://meet.example".to_string(), now),
    );
    assert!(!consume_desktop_capture_authorization(
        &mut authorizations,
        4,
        "https://meet.example",
        "https://meet.example",
        now + Duration::from_secs(300)
    ));
    assert!(authorizations.is_empty());
}

#[test]
fn display_picker_only_authorizes_after_script_delivery_and_clears_on_lifecycle() {
    let mut manager = permission_test_manager();
    add_permission_test_tab(&mut manager, 7);
    manager.pending_display_media_pickers.insert(
        "kdm-1".to_string(),
        super::PendingDisplayMediaPicker {
            tab_id: 7,
            picker: crate::ui::chrome::DisplayMediaPicker {
                tab_id: 7,
                token: "kdm-1".to_string(),
                origin: "https://chat.example".to_string(),
                sources: Vec::new(),
            },
        },
    );
    manager
        .pending_display_media_queue
        .push_back("kdm-1".to_string());
    // No live CEF frame: script delivery fails, so no authorization is issued.
    manager.resolve_display_media_picker("kdm-1".to_string(), Some("screen:1:0".to_string()));
    assert!(manager.desktop_capture_authorizations.is_empty());

    manager.desktop_capture_authorizations.insert(
        7,
        DesktopCaptureAuthorization::new("https://chat.example".to_string(), Instant::now()),
    );
    manager.handle_browser_event(BrowserEvent::AddressChange {
        tab_id: 7,
        url: "https://chat.example/room".to_string(),
        sequence: 0,
    });
    assert!(manager.desktop_capture_authorizations.is_empty());

    manager.desktop_capture_authorizations.insert(
        7,
        DesktopCaptureAuthorization::new("https://chat.example".to_string(), Instant::now()),
    );
    manager.hibernate_tab(7);
    assert!(manager.desktop_capture_authorizations.is_empty());

    manager.desktop_capture_authorizations.insert(
        7,
        DesktopCaptureAuthorization::new("https://chat.example".to_string(), Instant::now()),
    );
    manager.close_tab(7);
    assert!(manager.desktop_capture_authorizations.is_empty());
}

#[test]
fn desktop_capture_without_picker_authorization_is_denied() {
    let mut manager = permission_test_manager();
    add_permission_test_tab(&mut manager, 7);
    let callback = TestPermissionCallback::default();
    manager.handle_browser_event(BrowserEvent::MediaAccessPermissionRequested {
        request_id: 1,
        tab_id: 7,
        origin: "https://chat.example".to_string(),
        permissions: MediaAccessPermissions::DESKTOP_VIDEO,
        callback: MediaPermissionCallback::Test(callback.clone()),
        prompt_id: None,
    });
    assert_eq!(callback.calls(), 1);
    assert_eq!(callback.denied.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert!(manager.pending_media_permissions.is_empty());
}

#[test]
fn desktop_capture_with_authorization_survives_audio_fallback_and_revokes() {
    let mut manager = permission_test_manager();
    add_permission_test_tab(&mut manager, 7);
    manager.desktop_capture_authorizations.insert(
        7,
        DesktopCaptureAuthorization::new_with_audio_fallback(
            "https://chat.example".to_string(),
            Instant::now(),
        ),
    );
    for request_id in [1_u64, 2_u64] {
        manager.handle_browser_event(BrowserEvent::MediaAccessPermissionRequested {
            request_id,
            tab_id: 7,
            origin: "https://chat.example".to_string(),
            permissions: MediaAccessPermissions::DESKTOP_VIDEO,
            callback: MediaPermissionCallback::Test(TestPermissionCallback::default()),
            prompt_id: None,
        });
    }
    assert_eq!(manager.pending_media_permissions.len(), 2);

    let denied = TestPermissionCallback::default();
    manager.handle_browser_event(BrowserEvent::MediaAccessPermissionRequested {
        request_id: 3,
        tab_id: 7,
        origin: "https://chat.example".to_string(),
        permissions: MediaAccessPermissions::DESKTOP_VIDEO,
        callback: MediaPermissionCallback::Test(denied.clone()),
        prompt_id: None,
    });
    assert_eq!(denied.denied.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(manager.pending_media_permissions.len(), 2);
}

#[test]
fn notification_permission_uses_emitted_origin_and_settles_empty_origin() {
    let mut manager = permission_test_manager();
    add_permission_test_tab(&mut manager, 7);
    manager.saved_site_permissions.insert(
        (
            "https://old.example".to_string(),
            "notifications".to_string(),
        ),
        true,
    );
    // The committed tab URL has already moved on; the origin attached at
    // emission remains authoritative for the queued request.
    manager.tabs[0].url = "https://new.example/".to_string();
    manager
        .event_sender
        .send(BrowserEvent::NotificationPermissionRequested {
            request_id: 40,
            tab_id: 7,
            origin: "https://old.example".to_string(),
            token: "token-old".to_string(),
        })
        .expect("send notification permission");
    manager.pump_events();
    assert!(manager.pending_notification_permissions.is_empty());

    manager
        .event_sender
        .send(BrowserEvent::NotificationPermissionRequested {
            request_id: 41,
            tab_id: 7,
            origin: "null".to_string(),
            token: "token-null".to_string(),
        })
        .expect("send invalid origin permission");
    manager.pump_events();
    assert!(manager.pending_notification_permissions.is_empty());
}

#[test]
fn notification_prompt_queue_is_capped() {
    let mut manager = permission_test_manager();
    add_permission_test_tab(&mut manager, 7);
    for request_id in 0..70_u64 {
        manager
            .event_sender
            .send(BrowserEvent::NotificationPermissionRequested {
                request_id,
                tab_id: 7,
                origin: "https://chat.example".to_string(),
                token: format!("token-{request_id}"),
            })
            .expect("send notification permission");
    }
    manager.pump_events();
    assert_eq!(manager.pending_notification_permissions.len(), 64);
}

#[test]
fn browser_created_and_closed_identity_checks_are_strict() {
    assert!(browser_created_should_install(false, true, false, false));
    assert!(!browser_created_should_install(true, true, false, false));
    assert!(!browser_created_should_install(false, false, false, false));
    assert!(!browser_created_should_install(false, true, true, false));
    assert!(!browser_created_should_install(false, true, false, true));

    assert!(browser_identity_matches(Some(9), Some(9)));
    assert!(!browser_identity_matches(Some(9), Some(10)));
    assert!(!browser_identity_matches(Some(9), None));
    assert!(!browser_identity_matches(None, Some(9)));
    assert!(!browser_identity_matches(None, None));

    let mut manager = permission_test_manager();
    add_permission_test_tab(&mut manager, 7);
    manager.pending_browser_closes.insert(77, Instant::now());
    manager.handle_browser_event(BrowserEvent::BrowserClosed {
        tab_id: 7,
        browser_id: Some(99),
    });
    assert!(manager.pending_browser_closes.contains_key(&77));
    manager.handle_browser_event(BrowserEvent::BrowserClosed {
        tab_id: 7,
        browser_id: Some(77),
    });
    assert!(manager.pending_browser_closes.is_empty());
    assert_eq!(manager.pending_browser_closes(), 0);
}

#[test]
fn pending_browser_spawns_are_purged_on_close_hibernate_and_shutdown() {
    let mut manager = permission_test_manager();
    let first = manager.create_background_tab("https://bg.example/".to_string());
    assert!(manager
        .pending_browser_spawns
        .iter()
        .any(|(id, _, _)| *id == first));
    manager.hibernate_tab(first);
    assert!(!manager
        .pending_browser_spawns
        .iter()
        .any(|(id, _, _)| *id == first));
    assert!(!manager.pending_navigation_checks.contains_key(&first));

    let second = manager.create_background_tab("https://bg2.example/".to_string());
    manager.close_tab(second);
    assert!(!manager
        .pending_browser_spawns
        .iter()
        .any(|(id, _, _)| *id == second));

    let _third = manager.create_background_tab("https://bg3.example/".to_string());
    manager.close_all_browsers();
    assert!(manager.pending_browser_spawns.is_empty());
    assert!(manager.pending_navigation_checks.is_empty());

    // Page events arriving during shutdown are ignored entirely.
    manager
        .event_sender
        .send(BrowserEvent::TitleChange {
            tab_id: first,
            title: "Late title".to_string(),
            sequence: 0,
        })
        .expect("queue late title");
    let _ = manager.pump_events();
    let title = manager
        .tabs
        .iter()
        .find(|tab| tab.id == first)
        .map(|tab| tab.title.clone());
    assert_ne!(title.as_deref(), Some("Late title"));
}

#[test]
fn restored_urls_and_titles_are_sanitized() {
    assert_eq!(
        TabManager::sanitize_restored_url("https://example.com/path"),
        "https://example.com/path"
    );
    assert_eq!(
        TabManager::sanitize_restored_url("about:blank"),
        "about:blank"
    );
    assert_eq!(
        TabManager::sanitize_restored_url("view-source:https://example.com/"),
        "view-source:https://example.com/"
    );
    for bad in [
        "javascript:alert(1)",
        "data:text/html,<script>alert(1)</script>",
        "chrome://settings",
        "view-source:javascript:alert(1)",
        "file:///tmp/x",
        "",
    ] {
        if bad == "file:///tmp/x" {
            assert_eq!(TabManager::sanitize_restored_url(bad), bad);
        } else {
            assert_eq!(
                TabManager::sanitize_restored_url(bad),
                crate::config::DEFAULT_HOME_URL,
                "unsafe restored URL survived: {bad:?}"
            );
        }
    }

    let mut manager = permission_test_manager();
    manager.restore_session(vec![SessionTabSnapshot {
        workspace_id: Workspace::DEFAULT_ID,
        url: "javascript:alert(1)".to_string(),
        title: "Safe\u{202E}spoof\u{202C}\nTitle".to_string(),
        is_active: true,
        is_hibernated: true,
        is_pinned: false,
    }]);
    let tab = manager.tabs.first().expect("restored tab");
    assert_eq!(tab.url, crate::config::DEFAULT_HOME_URL);
    assert_eq!(tab.title, "Safe spoof  Title");
    assert!(!tab.title.contains('\n'));
    assert!(!tab.title.contains('\u{202E}'));
}

fn unique_download_test_dir(label: &str) -> std::path::PathBuf {
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let directory = std::env::temp_dir().join(format!(
        "kasumi-hibernation-{label}-{}-{unique}",
        std::process::id()
    ));
    std::fs::create_dir_all(&directory).expect("download test dir");
    directory
}

/// Drive a native transfer through the writer and writer-ack tick using the
/// production quarantine orientation: the writer finalizes `part` into the
/// quarantine target and the intended final destination stays absent.
fn simulate_completed_parallel_download(
    manager: &mut TabManager,
    download_id: u32,
    final_path: &std::path::Path,
    bytes: &[u8],
) -> std::path::PathBuf {
    let qroot = manager
        .ensure_quarantine_ready()
        .expect("quarantine root ready");
    let file_name = final_path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("download.bin");
    let quarantine_path =
        crate::browser::download_scan::quarantine_path_for(&qroot, download_id, file_name);
    let part_path = super::part_path_for_id(&quarantine_path, download_id);
    let mut info = test_download_info_with_id(download_id, DownloadState::InProgress);
    info.engine = DownloadEngine::Parallel;
    info.full_path = final_path.to_string_lossy().into_owned();
    info.temp_path = part_path.to_string_lossy().into_owned();
    info.total_bytes = bytes.len() as i64;
    manager.downloads.push(info);
    manager.download_targets.insert(
        download_id,
        super::DownloadTarget {
            final_path: final_path.to_path_buf(),
            quarantine_path: quarantine_path.clone(),
            allow_replace: false,
        },
    );
    manager.parallel_downloads.insert(
        download_id,
        test_parallel_runtime(1, quarantine_path.clone(), part_path.clone(), true),
    );
    manager.download_writer.start(
        download_id,
        part_path,
        quarantine_path.clone(),
        bytes.len() as i64,
        true,
        true,
    );
    manager
        .download_writer
        .write(download_id, 0, Arc::from(bytes));
    manager.finish_native_download(download_id);
    quarantine_path
}

#[test]
fn native_download_finalization_waits_for_writer_and_notifies_outcome() {
    let directory = unique_download_test_dir("download");
    let mut manager = permission_test_manager();
    let backend = ControlledScanBackend::new(ScanFinding::Clean);
    install_test_scan_backend(&mut manager, backend.clone(), test_scan_policy());

    // Successful finalize inside quarantine: row stays InProgress until the
    // writer ack tick, then enters Scanning before the clean verdict finalizes.
    let success_final = directory.join("ok.bin");
    let quarantine = simulate_completed_parallel_download(&mut manager, 50, &success_final, b"OK!");
    assert_eq!(
        manager.download_snapshot(50).map(|item| item.state),
        Some(DownloadState::InProgress)
    );
    assert!(manager.consume_download_notifications().is_empty());
    assert!(
        !success_final.exists(),
        "final destination must stay absent until clean verdict"
    );
    for _ in 0..500 {
        if quarantine.exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(
        quarantine.exists(),
        "completed bytes must be staged in quarantine"
    );
    assert_eq!(
        manager.download_snapshot(50).map(|item| item.state),
        Some(DownloadState::InProgress),
        "row waits for writer acknowledgement before scanning"
    );

    poll_until_download_finished(&mut manager, 50);
    let finished = manager.download_snapshot(50).expect("finished download");
    assert_eq!(finished.state, DownloadState::Completed);
    assert_eq!(std::fs::read(&success_final).expect("final file"), b"OK!");
    assert!(!quarantine.exists());
    assert_eq!(backend.hook_calls(), 1);
    let notifications = manager.consume_download_notifications();
    assert_eq!(notifications.len(), 1);
    assert_eq!(notifications[0].download_id, 50);
    assert_eq!(notifications[0].kind, DownloadNotificationKind::Completed);

    // Writer finalize failure: existing destination stays intact and the user
    // gets an Interrupted row + Failed notification (never Completed).
    let failed_final = directory.join("blocked.bin");
    let failed_part = super::part_path_for_id(&failed_final, 51);
    std::fs::write(&failed_final, b"ORIGINAL").expect("seed existing destination");
    let mut failure_info = test_download_info_with_id(51, DownloadState::InProgress);
    failure_info.engine = DownloadEngine::Parallel;
    failure_info.full_path = failed_final.to_string_lossy().into_owned();
    failure_info.temp_path = failed_part.to_string_lossy().into_owned();
    manager.downloads.push(failure_info);
    manager.parallel_downloads.insert(
        51,
        test_parallel_runtime(1, failed_final.clone(), failed_part.clone(), false),
    );
    manager.download_writer.start(
        51,
        failed_part.clone(),
        failed_final.clone(),
        3,
        true,
        false,
    );
    manager.download_writer.write(51, 0, Arc::from(&b"NEW"[..]));
    manager.finish_native_download(51);
    poll_until_download_finished(&mut manager, 51);
    let failed = manager.download_snapshot(51).expect("failed download");
    assert_eq!(failed.state, DownloadState::Interrupted);
    assert_eq!(
        std::fs::read(&failed_final).expect("existing destination"),
        b"ORIGINAL"
    );
    let notifications = manager.consume_download_notifications();
    assert_eq!(notifications.len(), 1);
    assert_eq!(notifications[0].download_id, 51);
    assert_eq!(notifications[0].kind, DownloadNotificationKind::Failed);
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn download_collision_checks_are_case_insensitive_and_skip_own_download() {
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let directory = std::env::temp_dir().join(format!(
        "kasumi-hibernation-collision-{}-{unique}",
        std::process::id()
    ));
    std::fs::create_dir_all(&directory).expect("collision dir");
    std::fs::write(directory.join("Report.txt"), b"existing").expect("seed existing file");

    let mut manager = permission_test_manager();
    assert_eq!(
        manager
            .unique_download_path_for(&directory, "report.txt", None)
            .file_name()
            .and_then(|name| name.to_str()),
        Some("report-1.txt")
    );

    let final_path = directory.join("active.txt");
    let part_path = super::part_path_for_id(&final_path, 5);
    manager.parallel_downloads.insert(
        5,
        test_parallel_runtime(1, final_path.clone(), part_path, false),
    );
    assert_eq!(
        manager
            .unique_download_path_for(&directory, "active.txt", Some(5))
            .file_name()
            .and_then(|name| name.to_str()),
        Some("active.txt"),
        "own download must not collide with its retry"
    );
    assert_eq!(
        manager
            .unique_download_path_for(&directory, "active.txt", None)
            .file_name()
            .and_then(|name| name.to_str()),
        Some("active-1.txt")
    );

    let explicit = directory.join("Report.txt");
    let mut info = test_download_info_with_id(6, DownloadState::InProgress);
    info.full_path = explicit.to_string_lossy().into_owned();
    let mut prefs = BrowserPreferences::default();
    prefs.ask_where_to_save = true;
    manager.apply_preferences(&prefs);
    let (resolved, allow_replace) = manager
        .resolve_download_path(&info)
        .expect("explicit Save-As path resolves");
    assert_eq!(resolved, explicit);
    assert!(allow_replace);
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn title_changes_coalesce_into_history_title_updates() {
    let (mut manager, mut db_rx, tab_id) = test_manager_with_storage();
    manager.handle_browser_event(BrowserEvent::TitleChange {
        tab_id,
        title: "Loading".to_string(),
        sequence: 0,
    });
    manager.handle_browser_event(BrowserEvent::TitleChange {
        tab_id,
        title: "Final".to_string(),
        sequence: 0,
    });
    let before_tick = drain_db_commands(&mut db_rx);
    assert!(before_tick.iter().all(|command| !matches!(
        command,
        DbCommand::RecordVisit { .. } | DbCommand::UpdateHistoryTitle { .. }
    )));
    manager.pending_browser_spawns.clear();
    manager.pending_navigation_checks.clear();
    manager.last_tick = Instant::now() - Duration::from_secs(2);
    manager.tick();
    let commands = drain_db_commands(&mut db_rx);
    let updates: Vec<_> = commands
        .iter()
        .filter_map(|command| match command {
            DbCommand::UpdateHistoryTitle { url, title } => Some((url.clone(), title.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0].1, "Final");
    assert!(commands
        .iter()
        .all(|command| !matches!(command, DbCommand::RecordVisit { .. })));
}

#[test]
fn navigate_on_active_tab_without_browser_replaces_queued_spawn() {
    let mut manager = permission_test_manager();
    let tab_id = manager.create_tab(Some("https://old.example/".to_string()), true);
    manager.handle_ui_action(UiAction::Navigate {
        tab_id,
        url: "https://new.example/".to_string(),
    });
    let tab = manager.tabs.iter().find(|tab| tab.id == tab_id).unwrap();
    assert_eq!(tab.url, "https://new.example/");
    let queued = manager
        .pending_browser_spawns
        .iter()
        .filter(|(id, _, _)| *id == tab_id)
        .collect::<Vec<_>>();
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].1, "https://new.example/");
}

#[test]
fn finalizing_download_path_is_reserved_from_new_downloads() {
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let directory = std::env::temp_dir().join(format!(
        "kasumi-finalizing-reservation-{}-{unique}",
        std::process::id()
    ));
    std::fs::create_dir_all(&directory).expect("fixture dir");
    let mut manager = permission_test_manager();
    manager
        .finalizing_paths
        .insert(9, directory.join("reserved.bin"));
    let chosen = manager.unique_download_path_for(&directory, "reserved.bin", None);
    assert_eq!(
        chosen.file_name().and_then(|name| name.to_str()),
        Some("reserved-1.bin")
    );
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn rich_find_snippets_are_sanitized_and_bounded() {
    let mut manager = permission_test_manager();
    add_permission_test_tab(&mut manager, 1);
    manager.find_results.insert(
        1,
        FindResultSnapshot {
            count: 1,
            active_ordinal: 0,
            final_update: true,
            request_id: 5,
            advanced: false,
            pending: false,
        },
    );
    manager.find_auth.insert(1, (5, 0));
    manager.handle_browser_event(BrowserEvent::FindResultRich {
        tab_id: 1,
        request_id: 5,
        auth: 0,
        count: 1,
        active_ordinal: 0,
        snippets: vec![FindSnippet {
            ordinal: 1,
            before: "a\u{202E}b".to_string(),
            matched: "M".repeat(400),
            after: "c".to_string(),
            heading: "h\nheading".to_string(),
            href: "https://x.example/".to_string(),
            line: "l".to_string(),
            sentence: "s".to_string(),
            term_index: 99,
        }],
        error: String::new(),
        cleared: false,
    });
    let snippet = &manager.find_snippets[&1][0];
    assert_eq!(snippet.before, "a b");
    assert!(snippet.matched.chars().count() <= 120);
    assert_eq!(snippet.heading, "h heading");
    assert_eq!(snippet.term_index, 7);
}

#[test]
fn title_ingestion_sanitizes_control_and_bidi_text() {
    let mut manager = permission_test_manager();
    add_permission_test_tab(&mut manager, 7);
    manager.handle_browser_event(BrowserEvent::TitleChange {
        tab_id: 7,
        title: "Doc\u{202E}txt.exe\u{202C}\nLine".to_string(),
        sequence: 0,
    });
    let title = manager
        .tabs
        .iter()
        .find(|tab| tab.id == 7)
        .map(|tab| tab.title.clone());
    assert_eq!(title.as_deref(), Some("Doc txt.exe  Line"));
}

#[test]
fn no_destination_download_failure_marks_interrupted_and_notifies() {
    let mut manager = permission_test_manager();
    if let Ok(mut directory) = manager.download_preferences.download_directory.write() {
        *directory = "relative/downloads".to_string();
    }
    let mut info = test_download_info_with_id(60, DownloadState::InProgress);
    info.engine = DownloadEngine::Cef;
    manager.record_download(info.clone(), None);
    assert!(manager.consume_download_notifications().is_empty());

    let stale_final = std::env::temp_dir().join("kasumi-stale-download.bin");
    let stale_part = super::part_path_for_id(&stale_final, 60);
    manager
        .parallel_downloads
        .insert(60, test_parallel_runtime(1, stale_final, stale_part, false));
    manager.start_native_download(info);

    let row = manager.download_snapshot(60).expect("failed download row");
    assert_eq!(row.state, DownloadState::Interrupted);
    assert_eq!(row.engine, DownloadEngine::Parallel);
    assert!(!manager.parallel_downloads.contains_key(&60));
    assert!(!manager.finalizing_downloads.contains(&60));
    let notifications = manager.consume_download_notifications();
    assert_eq!(notifications.len(), 1);
    assert_eq!(notifications[0].download_id, 60);
    assert_eq!(notifications[0].kind, DownloadNotificationKind::Failed);
}

#[test]
fn stale_browser_closed_does_not_discard_newer_browser_prompts() {
    assert!(!browser_close_applies_to_tab(Some(2), Some(1)));
    assert!(!browser_close_applies_to_tab(Some(2), None));
    assert!(browser_close_applies_to_tab(Some(2), Some(2)));
    assert!(browser_close_applies_to_tab(None, Some(1)));
    assert!(browser_close_applies_to_tab(None, None));

    let mut manager = permission_test_manager();
    add_permission_test_tab(&mut manager, 7);
    manager.pending_browser_closes.insert(77, Instant::now());
    let callback = add_pending_permission(&mut manager, 30, 7);
    manager.handle_browser_event(BrowserEvent::BrowserClosed {
        tab_id: 7,
        browser_id: None,
    });
    // An id-less close must not pop an unrelated pending close entry, but can
    // still discard stale prompts once no live browser identifier exists.
    assert!(manager.pending_browser_closes.contains_key(&77));
    assert_eq!(manager.pending_browser_closes(), 1);
    assert_permission_discarded(&manager, &callback);
}

#[test]
fn display_picker_ack_grants_origin_bound_authorization() {
    let mut manager = permission_test_manager();
    add_permission_test_tab(&mut manager, 7);
    let future = Instant::now() + Duration::from_secs(30);
    seed_pending_display_ack(
        &mut manager,
        "tok-ok",
        7,
        "screen:1:0",
        "https://chat.example",
        future,
    );
    manager.handle_browser_event(BrowserEvent::DisplayMediaPickerAcknowledged {
        tab_id: 7,
        token: "tok-ok".to_string(),
        device_id: Some("screen:1:0".to_string()),
        audio_requested: false,
    });
    let authorization = manager
        .desktop_capture_authorizations
        .get(&7)
        .expect("authorization granted after acknowledgement");
    assert_eq!(authorization.origin, "https://chat.example");
    assert_eq!(authorization.remaining, 1);

    // Audio fallback acknowledgement grants the bounded two-request budget.
    manager.desktop_capture_authorizations.clear();
    seed_pending_display_ack(
        &mut manager,
        "tok-audio",
        7,
        "screen:1:0",
        "https://chat.example",
        future,
    );
    manager.handle_browser_event(BrowserEvent::DisplayMediaPickerAcknowledged {
        tab_id: 7,
        token: "tok-audio".to_string(),
        device_id: Some("screen:1:0".to_string()),
        audio_requested: true,
    });
    assert_eq!(
        manager
            .desktop_capture_authorizations
            .get(&7)
            .map(|a| a.remaining),
        Some(2)
    );

    // Unmatched token, device mismatch, tab mismatch, expired ack, changed
    // origin, and hibernated tab must never grant authorization.
    manager.desktop_capture_authorizations.clear();
    manager.handle_browser_event(BrowserEvent::DisplayMediaPickerAcknowledged {
        tab_id: 7,
        token: "unknown".to_string(),
        device_id: Some("screen:1:0".to_string()),
        audio_requested: false,
    });
    assert!(manager.desktop_capture_authorizations.is_empty());

    seed_pending_display_ack(
        &mut manager,
        "tok-device",
        7,
        "screen:1:0",
        "https://chat.example",
        future,
    );
    manager.handle_browser_event(BrowserEvent::DisplayMediaPickerAcknowledged {
        tab_id: 7,
        token: "tok-device".to_string(),
        device_id: Some("screen:2:0".to_string()),
        audio_requested: false,
    });
    assert!(manager.desktop_capture_authorizations.is_empty());

    seed_pending_display_ack(
        &mut manager,
        "tok-tab",
        8,
        "screen:1:0",
        "https://chat.example",
        future,
    );
    manager.handle_browser_event(BrowserEvent::DisplayMediaPickerAcknowledged {
        tab_id: 7,
        token: "tok-tab".to_string(),
        device_id: Some("screen:1:0".to_string()),
        audio_requested: false,
    });
    assert!(manager.desktop_capture_authorizations.is_empty());

    seed_pending_display_ack(
        &mut manager,
        "tok-expired",
        7,
        "screen:1:0",
        "https://chat.example",
        Instant::now() - Duration::from_secs(1),
    );
    manager.handle_browser_event(BrowserEvent::DisplayMediaPickerAcknowledged {
        tab_id: 7,
        token: "tok-expired".to_string(),
        device_id: Some("screen:1:0".to_string()),
        audio_requested: false,
    });
    assert!(manager.desktop_capture_authorizations.is_empty());

    seed_pending_display_ack(
        &mut manager,
        "tok-origin",
        7,
        "screen:1:0",
        "https://other.example",
        future,
    );
    manager.handle_browser_event(BrowserEvent::DisplayMediaPickerAcknowledged {
        tab_id: 7,
        token: "tok-origin".to_string(),
        device_id: Some("screen:1:0".to_string()),
        audio_requested: false,
    });
    assert!(manager.desktop_capture_authorizations.is_empty());

    seed_pending_display_ack(
        &mut manager,
        "tok-hibernated",
        7,
        "screen:1:0",
        "https://chat.example",
        future,
    );
    if let Some(tab) = manager.tabs.iter_mut().find(|tab| tab.id == 7) {
        tab.state = TabState::Hibernated;
    }
    manager.handle_browser_event(BrowserEvent::DisplayMediaPickerAcknowledged {
        tab_id: 7,
        token: "tok-hibernated".to_string(),
        device_id: Some("screen:1:0".to_string()),
        audio_requested: false,
    });
    assert!(manager.desktop_capture_authorizations.is_empty());
}

#[test]
fn fast_find_results_update_current_query_and_ignore_advanced_queries() {
    let mut manager = permission_test_manager();
    add_permission_test_tab(&mut manager, 1);
    manager.find_results.insert(
        1,
        FindResultSnapshot {
            count: 1,
            active_ordinal: 0,
            final_update: false,
            request_id: 3,
            advanced: false,
            pending: false,
        },
    );
    manager.handle_browser_event(BrowserEvent::FindResult {
        tab_id: 1,
        identifier: 99,
        count: 4,
        active_match_ordinal: 2,
        final_update: true,
    });
    let snapshot = manager.find_results.get(&1).expect("snapshot");
    assert_eq!(
        snapshot.request_id, 3,
        "identifier must not replace request id"
    );
    assert_eq!(snapshot.count, 4);
    assert_eq!(snapshot.active_ordinal, 2);
    assert!(snapshot.final_update);

    manager.find_results.insert(
        1,
        FindResultSnapshot {
            advanced: true,
            ..snapshot.clone()
        },
    );
    manager.handle_browser_event(BrowserEvent::FindResult {
        tab_id: 1,
        identifier: 1,
        count: 99,
        active_match_ordinal: 9,
        final_update: true,
    });
    assert_eq!(manager.find_results[&1].count, 4);
    // Unknown tab is ignored.
    manager.handle_browser_event(BrowserEvent::FindResult {
        tab_id: 999,
        identifier: 1,
        count: 1,
        active_match_ordinal: 1,
        final_update: true,
    });
}

#[test]
fn rich_find_results_store_snippets_errors_and_clear_only_matching_request() {
    let mut manager = permission_test_manager();
    add_permission_test_tab(&mut manager, 1);
    manager.find_results.insert(
        1,
        FindResultSnapshot {
            count: 1,
            active_ordinal: 0,
            final_update: true,
            request_id: 5,
            advanced: false,
            pending: false,
        },
    );
    let snippet = FindSnippet {
        ordinal: 1,
        before: "a".to_string(),
        matched: "b".to_string(),
        after: "c".to_string(),
        heading: "h".to_string(),
        href: "https://x.example/".to_string(),
        line: "l".to_string(),
        sentence: "s".to_string(),
        term_index: 0,
    };
    manager.find_auth.insert(1, (5, 0));
    manager.handle_browser_event(BrowserEvent::FindResultRich {
        tab_id: 1,
        request_id: 5,
        auth: 0,
        count: 3,
        active_ordinal: 2,
        snippets: vec![snippet],
        error: String::new(),
        cleared: false,
    });
    assert_eq!(manager.find_results[&1].count, 3);
    assert_eq!(manager.find_snippets[&1].len(), 1);
    assert!(!manager.find_errors.contains_key(&1));

    // A mismatched cleared event must not erase live state.
    manager.handle_browser_event(BrowserEvent::FindResultRich {
        tab_id: 1,
        request_id: 4,
        auth: 0,
        count: 0,
        active_ordinal: 0,
        snippets: Vec::new(),
        error: String::new(),
        cleared: true,
    });
    assert!(manager.find_results.contains_key(&1));

    // Matching error clears result/snippets but keeps the error message.
    manager.handle_browser_event(BrowserEvent::FindResultRich {
        tab_id: 1,
        request_id: 5,
        auth: 0,
        count: 0,
        active_ordinal: 0,
        snippets: Vec::new(),
        error: "invalid regex".to_string(),
        cleared: false,
    });
    assert_eq!(
        manager.find_errors.get(&1).map(String::as_str),
        Some("invalid regex")
    );
    assert!(!manager.find_results.contains_key(&1));
    assert!(!manager.find_snippets.contains_key(&1));

    manager.find_results.insert(
        1,
        FindResultSnapshot {
            count: 2,
            active_ordinal: 1,
            final_update: true,
            request_id: 6,
            advanced: false,
            pending: false,
        },
    );
    manager.find_auth.insert(1, (6, 0));
    manager.handle_browser_event(BrowserEvent::FindResultRich {
        tab_id: 1,
        request_id: 6,
        auth: 0,
        count: 0,
        active_ordinal: 0,
        snippets: Vec::new(),
        error: String::new(),
        cleared: true,
    });
    assert!(!manager.find_results.contains_key(&1));
    assert!(!manager.find_errors.contains_key(&1));
}

#[test]
fn stop_finding_with_clear_selection_clears_tab_find_state() {
    let mut manager = permission_test_manager();
    add_permission_test_tab(&mut manager, 1);
    manager.find_results.insert(
        1,
        FindResultSnapshot {
            count: 2,
            active_ordinal: 1,
            final_update: true,
            request_id: 1,
            advanced: false,
            pending: false,
        },
    );
    manager.find_snippets.insert(1, Vec::new());
    manager.find_errors.insert(1, "err".to_string());
    manager.stop_finding(1, true);
    assert!(!manager.find_results.contains_key(&1));
    assert!(!manager.find_snippets.contains_key(&1));
    assert!(!manager.find_errors.contains_key(&1));

    manager.find_results.insert(
        1,
        FindResultSnapshot {
            count: 2,
            active_ordinal: 1,
            final_update: true,
            request_id: 2,
            advanced: false,
            pending: false,
        },
    );
    manager.stop_finding(1, false);
    assert!(
        manager.find_results.contains_key(&1),
        "incremental stop keeps results"
    );
}

#[test]
fn parallel_segment_data_clamps_and_ignores_stale_generations() {
    let mut manager = permission_test_manager();
    install_parallel_test_download(&mut manager, 70, 3, &[(0, 1), (2, 3)], true);
    manager.handle_parallel_event(ParallelDownloadEvent::SegmentData {
        download_id: 70,
        generation: 3,
        segment_index: 0,
        offset: 0,
        bytes: std::sync::Arc::from(&b"ab"[..]),
    });
    manager.handle_parallel_event(ParallelDownloadEvent::SegmentData {
        download_id: 70,
        generation: 2,
        segment_index: 0,
        offset: 2,
        bytes: std::sync::Arc::from(&b"zz"[..]),
    });
    manager.handle_parallel_event(ParallelDownloadEvent::SegmentData {
        download_id: 70,
        generation: 3,
        segment_index: 9,
        offset: 0,
        bytes: std::sync::Arc::from(&b"no"[..]),
    });
    manager.handle_parallel_event(ParallelDownloadEvent::SegmentData {
        download_id: 70,
        generation: 3,
        segment_index: 1,
        offset: 10_000,
        bytes: std::sync::Arc::from(&b"no"[..]),
    });
    let runtime = &manager.parallel_downloads[&70];
    assert_eq!(runtime.segments[0].received, 2);
    assert_eq!(runtime.segments[1].received, 0);
    assert_eq!(runtime.generation, 3);
}

#[test]
fn parallel_segment_failure_marks_interrupted_and_notifies_only_current_generation() {
    let mut manager = permission_test_manager();
    install_parallel_test_download(&mut manager, 71, 4, &[(0, 3)], false);
    manager.handle_parallel_event(ParallelDownloadEvent::SegmentFailed {
        download_id: 71,
        generation: 3,
        segment_index: 0,
    });
    assert_eq!(
        manager.download_snapshot(71).unwrap().state,
        DownloadState::InProgress
    );

    manager.handle_parallel_event(ParallelDownloadEvent::SegmentComplete {
        download_id: 71,
        generation: 4,
        segment_index: 0,
        received: 1,
        success: false,
    });
    assert_eq!(
        manager.download_snapshot(71).unwrap().state,
        DownloadState::Interrupted
    );
    let notifications = manager.consume_download_notifications();
    assert_eq!(notifications.len(), 1);
    assert_eq!(notifications[0].download_id, 71);
    assert_eq!(notifications[0].kind, DownloadNotificationKind::Failed);
}

#[test]
fn parallel_segment_partial_success_updates_progress_without_completing() {
    let mut manager = permission_test_manager();
    install_parallel_test_download(&mut manager, 72, 1, &[(0, 3)], true);
    manager.handle_parallel_event(ParallelDownloadEvent::SegmentComplete {
        download_id: 72,
        generation: 1,
        segment_index: 0,
        received: 4,
        success: true,
    });
    let row = manager.download_snapshot(72).expect("row");
    assert_ne!(row.state, DownloadState::Completed);
    // Segment successes alone no longer call finish; completion waits for the
    // writer acknowledgement when the single segment is marked complete.
    // This case transitions to finalizing (runtime stays until writer ack).
    assert!(manager
        .parallel_downloads
        .get(&72)
        .map_or(true, |r| !r.segments[0].complete
            || manager.finalizing_downloads.contains(&72)));
}

#[test]
fn cancel_and_pause_native_download_do_not_leave_active_runtime() {
    let mut manager = permission_test_manager();
    install_parallel_test_download(&mut manager, 73, 1, &[(0, 3)], true);
    manager.pause_native_download(73);
    assert_eq!(
        manager.download_snapshot(73).unwrap().state,
        DownloadState::Paused
    );

    manager.cancel_native_download(73);
    assert!(!manager.parallel_downloads.contains_key(&73));
    assert_eq!(
        manager.download_snapshot(73).unwrap().state,
        DownloadState::Canceled
    );
}

#[test]
fn print_resource_release_drops_per_tab_sender() {
    let mut manager = permission_test_manager();
    manager
        .print_options_senders
        .insert(9, crossbeam_channel::unbounded().0);
    manager.release_print_resources_for_tab(9);
    assert!(!manager.print_options_senders.contains_key(&9));
}

#[test]
fn export_success_writes_files_into_configured_absolute_directory() {
    let (mut manager, rx) = manager_with_event_receiver();
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let directory = std::env::temp_dir().join(format!(
        "kasumi-hibernation-export-{}-{unique}",
        std::process::id()
    ));
    if let Ok(mut guard) = manager.download_preferences.download_directory.write() {
        *guard = directory.to_string_lossy().into_owned();
    }
    manager.bookmarks.push(BookmarkItem {
        id: 1,
        workspace_id: 1,
        url: "https://export.example/".to_string(),
        title: "Export".to_string(),
        folder: "Personal".to_string(),
    });
    manager.export_browser_data(true, false);
    let event = rx
        .recv_timeout(Duration::from_secs(5))
        .expect("export event");
    match event.event {
        BrowserEvent::BrowserDataExported { files, errors } => {
            assert!(errors.is_empty(), "export errors: {errors:?}");
            assert_eq!(files.len(), 1);
            assert!(std::path::Path::new(&files[0]).exists());
        }
        other => panic!("unexpected event: {other:?}"),
    }
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn cancel_browser_import_sets_requested_flag_without_panicking() {
    let manager = permission_test_manager();
    manager.cancel_browser_import();
    // No active import: no state is corrupted.
    assert!(manager.browser_import_cancel.is_none());
}

#[test]
fn devtools_docked_state_is_tracked_per_active_tab_and_synced_to_chrome() {
    let mut manager = permission_test_manager();
    add_permission_test_tab(&mut manager, 1);
    add_permission_test_tab(&mut manager, 2);
    manager.active_tab_id = Some(1);

    let first = manager
        .tabs
        .iter_mut()
        .find(|tab| tab.id == 1)
        .expect("tab 1");
    first.devtools.docked = true;
    assert!(manager.active_devtools_docked());

    let mut state = ChromeState::default();
    manager.update_chrome_state(&mut state);
    assert!(state.devtools_open);

    manager.active_tab_id = Some(2);
    assert!(!manager.active_devtools_docked());
    manager.update_chrome_state(&mut state);
    assert!(!state.devtools_open);

    manager.active_tab_id = Some(1);
    manager.handle_browser_event(BrowserEvent::DevToolsClosed {
        tab_id: 1,
        browser_id: None,
    });
    assert!(!manager.active_devtools_docked());
    let first = manager.tabs.iter().find(|tab| tab.id == 1).expect("tab 1");
    assert!(!first.devtools.docked);
    assert!(!first.devtools.windowed);
    assert!(!first.devtools.detach_after_close);
}

#[test]
fn devtools_actions_fail_closed_without_a_live_browser() {
    let mut manager = permission_test_manager();
    add_permission_test_tab(&mut manager, 7);

    manager.handle_ui_action(UiAction::OpenDevTools { tab_id: 7 });
    manager.handle_ui_action(UiAction::OpenDevTools { tab_id: 999 });
    let tab = manager.tabs.iter().find(|tab| tab.id == 7).expect("tab 7");
    assert!(!tab.devtools.docked);
    assert!(!tab.devtools.windowed);
    assert!(tab.devtools.pending_create.is_none());

    manager.handle_ui_action(UiAction::CloseDevTools { tab_id: 7 });
    manager.handle_ui_action(UiAction::DetachDevTools { tab_id: 7 });
    manager.handle_ui_action(UiAction::CloseDevTools { tab_id: 999 });
    let tab = manager.tabs.iter().find(|tab| tab.id == 7).expect("tab 7");
    assert!(!tab.devtools.docked);
    assert!(!tab.devtools.detach_after_close);
}

#[test]
fn devtools_pending_creation_times_out_and_restores_layout() {
    let mut manager = permission_test_manager();
    add_permission_test_tab(&mut manager, 5);
    let tab = manager
        .tabs
        .iter_mut()
        .find(|tab| tab.id == 5)
        .expect("tab 5");
    tab.devtools.pending_create = Some((
        super::DevToolsMode::Docked,
        Instant::now() - Duration::from_secs(6),
    ));
    tab.devtools.docked = true;

    let _ = manager.tick();
    let tab = manager.tabs.iter().find(|tab| tab.id == 5).expect("tab 5");
    assert!(tab.devtools.pending_create.is_none());
    assert!(!tab.devtools.docked);
    assert!(!tab.devtools.windowed);
    assert!(!manager.active_devtools_docked());
}

#[test]
fn settings_coverage_and_layout_rects_update_tab_manager() {
    let mut manager = permission_test_manager();
    assert!(!manager.content_covered());
    manager.set_content_covered(true);
    assert!(manager.content_covered());
    manager.set_content_covered(false);
    assert!(!manager.content_covered());

    let devtools_rect = ContentRect {
        x: 44,
        y: 500,
        width: 1236,
        height: 268,
        scale_factor: 1.0,
    };
    manager.set_devtools_rect(devtools_rect);
    assert_eq!(manager.devtools_rect, devtools_rect);
    let page_rect = ContentRect {
        x: 44,
        y: 44,
        width: 1236,
        height: 600,
        scale_factor: 1.0,
    };
    manager.resize(page_rect);
    assert_eq!(manager.content_rect, page_rect);
}

#[test]
fn detach_devtools_marks_reopen_and_clears_once_closed() {
    let mut manager = permission_test_manager();
    add_permission_test_tab(&mut manager, 4);
    manager.active_tab_id = Some(4);
    let tab = manager
        .tabs
        .iter_mut()
        .find(|tab| tab.id == 4)
        .expect("tab 4");
    tab.devtools.docked = true;

    manager.handle_ui_action(UiAction::DetachDevTools { tab_id: 4 });
    let tab = manager.tabs.iter().find(|tab| tab.id == 4).expect("tab 4");
    assert!(!tab.devtools.docked);
    assert!(tab.devtools.detach_after_close);

    manager.handle_browser_event(BrowserEvent::DevToolsClosed {
        tab_id: 4,
        browser_id: None,
    });
    let tab = manager.tabs.iter().find(|tab| tab.id == 4).expect("tab 4");
    assert!(!tab.devtools.docked);
    assert!(!tab.devtools.windowed);
    assert!(!tab.devtools.detach_after_close);
    assert!(tab.devtools.pending_create.is_none());
}

#[test]
fn display_picker_authorization_requires_renderer_ack_for_selected_source() {
    let mut manager = permission_test_manager();
    add_permission_test_tab(&mut manager, 7);
    manager.pending_display_media_pickers.insert(
        "kdm-1".to_string(),
        super::PendingDisplayMediaPicker {
            tab_id: 7,
            picker: crate::ui::chrome::DisplayMediaPicker {
                tab_id: 7,
                token: "kdm-1".to_string(),
                origin: "https://chat.example".to_string(),
                sources: Vec::new(),
            },
        },
    );
    manager.pending_display_media_acks.insert(
        "kdm-1".to_string(),
        super::PendingDisplayMediaAck {
            tab_id: 7,
            origin: "https://chat.example".to_string(),
            device_id: "screen:1:0".to_string(),
            audio_requested: false,
            expires_at: Instant::now() + Duration::from_secs(30),
        },
    );
    manager.handle_browser_event(BrowserEvent::DisplayMediaPickerAcknowledged {
        tab_id: 7,
        token: "kdm-1".to_string(),
        device_id: Some("screen:9:0".to_string()),
        audio_requested: false,
    });
    assert!(manager.desktop_capture_authorizations.is_empty());
    manager.pending_display_media_acks.insert(
        "kdm-1".to_string(),
        super::PendingDisplayMediaAck {
            tab_id: 7,
            origin: "https://chat.example".to_string(),
            device_id: "screen:1:0".to_string(),
            audio_requested: false,
            expires_at: Instant::now() + Duration::from_secs(30),
        },
    );
    manager.handle_browser_event(BrowserEvent::DisplayMediaPickerAcknowledged {
        tab_id: 7,
        token: "kdm-1".to_string(),
        device_id: Some("screen:1:0".to_string()),
        audio_requested: false,
    });
    let auth = manager
        .desktop_capture_authorizations
        .get(&7)
        .expect("acknowledged picker selection authorizes one capture");
    assert_eq!(auth.remaining, 1);
    let _ = std::fs::remove_dir_all(&manager.workspace_cache_root);
}

#[test]
fn find_auth_rejects_wrong_token_and_accepts_matching() {
    let mut manager = permission_test_manager();
    add_permission_test_tab(&mut manager, 1);
    manager.find_results.insert(
        1,
        FindResultSnapshot {
            count: 1,
            active_ordinal: 0,
            final_update: false,
            request_id: 5,
            advanced: true,
            pending: false,
        },
    );
    manager.find_auth.insert(1, (5, 99));
    let mut snippets = vec![FindSnippet {
        ordinal: 1,
        before: "a".to_string(),
        matched: "b".to_string(),
        after: "c".to_string(),
        heading: String::new(),
        href: String::new(),
        line: "l".to_string(),
        sentence: "s".to_string(),
        term_index: 0,
    }];
    manager.handle_browser_event(BrowserEvent::FindResultRich {
        tab_id: 1,
        request_id: 5,
        auth: 100,
        count: 1,
        active_ordinal: 1,
        snippets: snippets.clone(),
        error: String::new(),
        cleared: false,
    });
    assert!(
        !manager.find_snippets.contains_key(&1),
        "wrong auth token must be ignored"
    );
    manager.handle_browser_event(BrowserEvent::FindResultRich {
        tab_id: 1,
        request_id: 5,
        auth: 99,
        count: 2,
        active_ordinal: 1,
        snippets: std::mem::take(&mut snippets),
        error: String::new(),
        cleared: false,
    });
    assert!(manager.find_snippets.contains_key(&1));
    assert_eq!(
        manager.find_results.get(&1).map(|result| result.count),
        Some(2)
    );
    let _ = std::fs::remove_dir_all(&manager.workspace_cache_root);
}

#[test]
fn display_picker_enumeration_cooldown_suppresses_rapid_requests() {
    let mut manager = permission_test_manager();
    let tab_id = manager.create_tab(None, true);
    manager.tabs.iter_mut().for_each(|tab| tab.browser = None);
    manager.handle_browser_event(BrowserEvent::DisplayMediaPickerRequested {
        tab_id,
        token: "kdm-1".to_string(),
        origin: "https://example.com".to_string(),
    });
    assert!(manager
        .display_picker_last_enumeration
        .contains_key(&tab_id));
    // Clear any pending picker state so the second request is rejected solely
    // by the enumeration cooldown. The first request performs real display
    // enumeration, which can itself take wall-clock time on a loaded host, so
    // pin the cooldown timestamp immediately before the second request.
    manager.pending_display_media_pickers.clear();
    manager.pending_display_media_queue.clear();
    manager
        .display_picker_last_enumeration
        .insert(tab_id, Instant::now());
    manager.handle_browser_event(BrowserEvent::DisplayMediaPickerRequested {
        tab_id,
        token: "kdm-2".to_string(),
        origin: "https://example.com".to_string(),
    });
    assert!(
        !manager.pending_display_media_pickers.contains_key("kdm-2"),
        "rapid enumeration inside cooldown must be ignored"
    );
    let _ = std::fs::remove_dir_all(&manager.workspace_cache_root);
}

#[test]
fn pending_display_ack_cleanup_on_close_and_rehome() {
    let mut manager = permission_test_manager();
    add_permission_test_tab(&mut manager, 1);
    let future = Instant::now() + Duration::from_secs(30);
    manager.pending_display_media_acks.insert(
        "ack-close".to_string(),
        super::PendingDisplayMediaAck {
            tab_id: 1,
            origin: "https://chat.example".to_string(),
            device_id: "screen:1:0".to_string(),
            audio_requested: false,
            expires_at: future,
        },
    );
    manager.close_tab(1);
    assert!(
        manager.pending_display_media_acks.is_empty(),
        "closing a tab must discard its pending display acks"
    );

    let mut manager = permission_test_manager();
    add_permission_test_tab(&mut manager, 1);
    manager.workspaces.push(Workspace {
        id: 2,
        name: "Work".to_string(),
        icon: WorkspaceIcon::Code,
        color: WorkspaceColor::Green,
        storage_mode: Some(WorkspaceStorageMode::Isolated),
        is_default: false,
        is_active: false,
    });
    manager
        .workspace_storage_overrides
        .insert(2, WorkspaceStorageMode::Isolated);
    manager.tab_context_buckets.insert(1, ContextBucket::Shared);
    manager.pending_display_media_acks.insert(
        "ack-rehome".to_string(),
        super::PendingDisplayMediaAck {
            tab_id: 1,
            origin: "https://chat.example".to_string(),
            device_id: "screen:1:0".to_string(),
            audio_requested: false,
            expires_at: future,
        },
    );
    manager.move_tab_to_workspace(1, 2);
    assert!(
        manager.pending_display_media_acks.is_empty(),
        "rehoming across buckets must discard pending display acks"
    );
    let _ = std::fs::remove_dir_all(&manager.workspace_cache_root);
}

#[test]
fn handler_popup_and_view_source_events_validate_schemes() {
    let mut manager = permission_test_manager();
    let tab_id = manager.create_tab(Some("https://example.com".to_string()), true);
    let before = manager.tabs.len();
    manager.handle_browser_event(BrowserEvent::NewWindow {
        url: "javascript:alert(1)".to_string(),
    });
    manager.handle_browser_event(BrowserEvent::NewWindow {
        url: "file:///tmp/x".to_string(),
    });
    manager.handle_browser_event(BrowserEvent::OpenUrlFromTab {
        tab_id,
        url: "data:text/html,hi".to_string(),
        background: false,
    });
    manager.handle_browser_event(BrowserEvent::ViewSource {
        tab_id,
        url: "javascript:alert(1)".to_string(),
    });
    manager.handle_browser_event(BrowserEvent::ViewSource {
        tab_id,
        url: "data:text/html,hi".to_string(),
    });
    assert_eq!(manager.tabs.len(), before);
    manager.handle_browser_event(BrowserEvent::ViewSource {
        tab_id,
        url: "https://example.com".to_string(),
    });
    assert_eq!(manager.tabs.len(), before + 1);
    assert!(manager
        .tabs
        .iter()
        .any(|tab| tab.url == "view-source:https://example.com"));
    let _ = std::fs::remove_dir_all(&manager.workspace_cache_root);
}

#[test]
fn coalesced_address_title_flush_marks_session_sync_pending_and_save_session() {
    let (mut manager, mut db_rx, normal_tab_id) = test_manager_with_storage();
    // Prevent the watchdog tick from spawning a real CEF browser in this unit test.
    manager.pending_browser_spawns.clear();
    manager.pending_navigation_checks.clear();
    let _ = drain_db_commands(&mut db_rx);
    manager
        .event_sender
        .send(BrowserEvent::AddressChange {
            tab_id: normal_tab_id,
            url: "https://final.example/page".to_string(),
            sequence: 0,
        })
        .expect("queue address");
    manager
        .event_sender
        .send(BrowserEvent::TitleChange {
            tab_id: normal_tab_id,
            title: "Final title".to_string(),
            sequence: 0,
        })
        .expect("queue title");
    manager.pump_events();
    let tab = manager
        .tabs
        .iter()
        .find(|tab| tab.id == normal_tab_id)
        .expect("tab");
    assert_eq!(tab.url, "https://final.example/page");
    assert_eq!(tab.title, "Final title");
    assert!(manager.session_sync_pending);
    manager.sys = None;
    manager.last_ram_check = Instant::now() + Duration::from_secs(60);
    manager.last_tick = Instant::now() - crate::config::TAB_WATCHDOG_TICK_INTERVAL;
    let _ = manager.tick();
    assert!(!manager.session_sync_pending);
    let commands = drain_db_commands(&mut db_rx);
    assert!(
        commands
            .iter()
            .any(|command| matches!(command, DbCommand::SaveSession { tabs } if tabs.iter().any(|tab| tab.url == "https://final.example/page" && tab.title == "Final title"))),
        "coalesced address/title must reach SaveSession: {commands:?}"
    );
    let _ = std::fs::remove_dir_all(&manager.workspace_cache_root);
}

#[test]
fn download_record_keeps_captured_bucket_after_tab_closed_and_fails_closed_without_one() {
    let (mut manager, mut db_rx, _tab_id) = test_manager_with_storage();
    manager.pending_browser_spawns.clear();
    let root = manager.workspace_cache_root.clone();
    let _ = drain_db_commands(&mut db_rx);
    let mut info = test_download_info_with_id(61, DownloadState::InProgress);
    info.tab_id = 404;
    manager
        .download_context_buckets
        .insert(61, ContextBucket::Isolated(2));
    manager.record_download(info, None);
    assert_eq!(
        manager.download_context_buckets.get(&61),
        Some(&ContextBucket::Isolated(2)),
        "captured originating bucket must not be overwritten with Shared"
    );

    let mut orphan = test_download_info_with_id(62, DownloadState::InProgress);
    orphan.tab_id = 405;
    assert!(!manager.record_download(orphan, None));
    assert!(
        !manager.download_context_buckets.contains_key(&62),
        "download without a captured bucket or live tab must fail closed"
    );
    assert!(
        manager.download_snapshot(62).is_none(),
        "rejected active download must not be inserted"
    );
    let commands = drain_db_commands(&mut db_rx);
    assert!(
        !commands
            .iter()
            .any(|command| matches!(command, DbCommand::SaveDownload { item } if item.id == 62)),
        "rejected active download must not be persisted: {commands:?}"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn older_channel_fallback_address_cannot_overwrite_newer_coalesced_value() {
    let (mut manager, mut db_rx, tab_id) = test_manager_with_storage();
    manager.pending_browser_spawns.clear();
    manager.pending_navigation_checks.clear();
    let _ = drain_db_commands(&mut db_rx);
    let sender = manager.event_sender.clone();
    // Fill one capped pump batch with cosmetic events so the fallback event
    // sits beyond the 2048-event per-pump channel batch.
    for index in 0..2048u64 {
        sender
            .send(BrowserEvent::RequestBlocked {
                tab_id: 900_000 + index,
            })
            .expect("queue cosmetic backlog");
    }
    // Fill the bounded coalescing slots to force the next new-tab address to
    // fall back to the reliable channel.
    for index in 0..crate::events::MAX_COALESCED_PAGE_TABS as u64 {
        sender
            .send(BrowserEvent::AddressChange {
                tab_id: 100_000 + index,
                url: format!("https://slot.example/{index}"),
                sequence: 0,
            })
            .expect("fill coalescing slots");
    }
    sender
        .send(BrowserEvent::AddressChange {
            tab_id,
            url: "https://older-fallback.example/".to_string(),
            sequence: 0,
        })
        .expect("queue channel-fallback address");
    // Free the coalescing slots (discarding unrelated drained events), then
    // send a newer coalesced address for the same tab.
    let drained = sender.drain_coalesced_page_events();
    assert_eq!(drained.len(), crate::events::MAX_COALESCED_PAGE_TABS);
    drop(drained);
    sender
        .send(BrowserEvent::AddressChange {
            tab_id,
            url: "https://newer-coalesced.example/".to_string(),
            sequence: 0,
        })
        .expect("queue newer coalesced address");

    // Pumping drains the merged sequence-ordered stream in bounded batches:
    // the older channel-fallback address is applied first and the newer
    // coalesced value wins, never the reverse.
    let expected_final_sequence = 2048 + crate::events::MAX_COALESCED_PAGE_TABS as u64 + 2;
    for _ in 0..4 {
        manager.pump_events();
        if manager.pending_ordered_events.is_empty() && manager.event_sender.coalesced_len() == 0 {
            break;
        }
    }
    assert_eq!(
        manager
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .map(|tab| tab.url.as_str()),
        Some("https://newer-coalesced.example/")
    );
    assert_eq!(
        manager.address_event_sequences.get(&tab_id).copied(),
        Some(expected_final_sequence),
        "newer coalesced sequence must be applied after the older fallback"
    );
    let _ = std::fs::remove_dir_all(&manager.workspace_cache_root);
}

#[test]
fn cancel_scheduled_requests_cancels_all_started_and_skips_missing() {
    let mut canceled = Vec::new();
    super::cancel_scheduled_requests(vec![Some(4), None, Some(9)], |request| {
        canceled.push(request);
    });
    assert_eq!(canceled, vec![4, 9]);
}

#[test]
fn segment_resume_without_context_removes_stale_runtime_once() {
    let mut manager = permission_test_manager();
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let dir = std::env::temp_dir().join(format!(
        "kasumi-segment-fail-{}-{unique}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let final_path = dir.join("file.bin");
    let part_path = super::part_path_for_id(&final_path, 71);
    let mut info = test_download_info_with_id(71, DownloadState::Paused);
    info.full_path = final_path.to_string_lossy().to_string();
    info.temp_path = part_path.to_string_lossy().to_string();
    manager
        .tab_context_buckets
        .insert(info.tab_id, ContextBucket::Shared);
    manager.record_download(info.clone(), None);
    manager.parallel_downloads.insert(
        71,
        test_parallel_runtime(1, final_path.clone(), part_path.clone(), false),
    );
    manager.resume_segment_requests(71);
    assert!(!manager.parallel_downloads.contains_key(&71));
    assert_eq!(
        manager.download_snapshot(71).map(|row| row.state),
        Some(DownloadState::Interrupted)
    );
    let notifications = manager.consume_download_notifications();
    assert_eq!(notifications.len(), 1);
    assert_eq!(notifications[0].download_id, 71);
    assert_eq!(notifications[0].kind, DownloadNotificationKind::Failed);
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&manager.workspace_cache_root);
}

#[test]
fn address_title_backlog_over_cap_preserves_final_state_and_adblock_url() {
    let (mut manager, mut db_rx, tab_id) = test_manager_with_storage();
    let _ = drain_db_commands(&mut db_rx);
    let first_party = super::adblocker::FirstPartyUrl::new("https://old.example/");
    manager
        .top_frame_urls
        .insert(tab_id, Arc::clone(&first_party));
    for index in 0..5000u32 {
        manager
            .event_sender
            .send(BrowserEvent::AddressChange {
                tab_id,
                url: format!("https://rapid.example/{index}"),
                sequence: 0,
            })
            .expect("queue address change");
        manager
            .event_sender
            .send(BrowserEvent::TitleChange {
                tab_id,
                title: format!("Title {index}"),
                sequence: 0,
            })
            .expect("queue title change");
    }
    assert!(
        manager.event_sender.coalesced_len() <= 2,
        "per-tab updates must coalesce to latest values"
    );
    manager.pump_events();
    let tab = manager
        .tabs
        .iter()
        .find(|tab| tab.id == tab_id)
        .expect("tab");
    assert_eq!(tab.url, "https://rapid.example/4999");
    assert_eq!(tab.title, "Title 4999");
    assert_eq!(first_party.snapshot(), "https://rapid.example/4999");
    assert!(manager.session_sync_pending);
    assert_eq!(manager.event_sender.coalesced_len(), 0);
    // History records the final URL and, after the bounded title flush, final
    // title.
    manager.flush_pending_history_titles();
    let commands = drain_db_commands(&mut db_rx);
    assert!(commands.iter().any(|command| matches!(
        command,
        DbCommand::RecordVisit { url, .. } if url == "https://rapid.example/4999"
    )));
    assert!(commands.iter().any(|command| matches!(
        command,
        DbCommand::UpdateHistoryTitle { url, title }
            if url == "https://rapid.example/4999" && title == "Title 4999"
    )));
    let _ = std::fs::remove_dir_all(&manager.workspace_cache_root);
}

#[test]
fn mixed_title_before_address_order_preserves_title_and_final_url() {
    let (mut manager, mut db_rx, tab_id) = test_manager_with_storage();
    let _ = drain_db_commands(&mut db_rx);
    let sender = manager.event_sender.clone();
    sender
        .send(BrowserEvent::TitleChange {
            tab_id,
            title: "Committed Title".to_string(),
            sequence: 0,
        })
        .expect("queue title");
    sender
        .send(BrowserEvent::AddressChange {
            tab_id,
            url: "https://ordered.example/page".to_string(),
            sequence: 0,
        })
        .expect("queue address");
    manager.pump_events();
    let tab = manager
        .tabs
        .iter()
        .find(|tab| tab.id == tab_id)
        .expect("tab");
    assert_eq!(tab.url, "https://ordered.example/page");
    assert_eq!(tab.title, "Committed Title");
    manager.flush_pending_history_titles();
    let commands = drain_db_commands(&mut db_rx);
    assert!(commands.iter().any(|command| matches!(
        command,
        DbCommand::RecordVisit { url, .. } if url == "https://ordered.example/page"
    )));
    let _ = std::fs::remove_dir_all(&manager.workspace_cache_root);
}

#[test]
fn coalesced_address_applies_before_newer_channel_permission_event() {
    let mut manager = permission_test_manager();
    add_permission_test_tab(&mut manager, 1);
    let sender = manager.event_sender.clone();
    // Older coalesced address resets page-scoped permission state; a newer
    // channel permission request for the new page must remain pending after
    // the pump instead of being wiped by the older address.
    sender
        .send(BrowserEvent::AddressChange {
            tab_id: 1,
            url: "https://new-page.example/".to_string(),
            sequence: 0,
        })
        .expect("queue address");
    sender
        .send(BrowserEvent::MediaAccessPermissionRequested {
            request_id: 41,
            tab_id: 1,
            origin: "https://new-page.example".to_string(),
            permissions: 1,
            callback: crate::events::MediaPermissionCallback::Test(
                crate::events::TestPermissionCallback::default(),
            ),
            prompt_id: None,
        })
        .expect("queue permission request");
    manager.pump_events();
    assert_eq!(
        manager
            .tabs
            .iter()
            .find(|tab| tab.id == 1)
            .map(|tab| tab.url.as_str()),
        Some("https://new-page.example/")
    );
    assert!(
        manager.pending_media_permissions.contains_key(&41),
        "newer page permission state must survive the older address reset"
    );
    manager.discard_all_media_permissions();
    let _ = std::fs::remove_dir_all(&manager.workspace_cache_root);
}

#[test]
fn coalesced_address_merges_under_ordered_backlog_before_newer_channel_permission() {
    let mut manager = permission_test_manager();
    add_permission_test_tab(&mut manager, 1);
    let sender = manager.event_sender.clone();
    // Fill the ordered channel with 4095 events, then queue an older coalesced
    // address update and a newer channel permission request for the same tab.
    for _ in 0..4095 {
        sender
            .send(BrowserEvent::RequestBlocked { tab_id: 999 })
            .expect("queue backlog event");
    }
    sender
        .send(BrowserEvent::AddressChange {
            tab_id: 1,
            url: "https://backlog-page.example/".to_string(),
            sequence: 0,
        })
        .expect("queue coalesced address");
    sender
        .send(BrowserEvent::MediaAccessPermissionRequested {
            request_id: 42,
            tab_id: 1,
            origin: "https://backlog-page.example".to_string(),
            permissions: 1,
            callback: crate::events::MediaPermissionCallback::Test(
                crate::events::TestPermissionCallback::default(),
            ),
            prompt_id: None,
        })
        .expect("queue permission request");
    // Move the channel backlog into the pending ordered buffer so the pump
    // starts at/above its 2048-event cap with the coalesced address still
    // waiting in the coalescing map.
    while let Ok(queued) = manager.event_receiver.try_recv() {
        manager.pending_ordered_events.push_back(queued);
    }
    assert!(manager.pending_ordered_events.len() >= 2048);
    assert_eq!(manager.event_sender.coalesced_len(), 1);
    let mut pumps = 0;
    while !manager.pending_ordered_events.is_empty() || manager.event_sender.coalesced_len() > 0 {
        manager.pump_events();
        pumps += 1;
        assert!(pumps <= 10, "bounded pumps must drain the backlog");
    }
    assert_eq!(
        manager
            .tabs
            .iter()
            .find(|tab| tab.id == 1)
            .map(|tab| tab.url.as_str()),
        Some("https://backlog-page.example/")
    );
    assert!(
        manager.pending_media_permissions.contains_key(&42),
        "newer page permission state must survive the older coalesced address reset"
    );
    manager.discard_all_media_permissions();
    let _ = std::fs::remove_dir_all(&manager.workspace_cache_root);
}

#[test]
fn schedule_segment_batch_cancels_started_requests_when_any_start_fails() {
    let items = vec![
        (0u8, super::SegmentRange { start: 0, end: 9 }),
        (1u8, super::SegmentRange { start: 10, end: 19 }),
        (3u8, super::SegmentRange { start: 30, end: 39 }),
    ];
    let mut canceled = Vec::new();
    let result = super::schedule_segment_batch(
        &items,
        |index, _range| if index == 1 { None } else { Some(index) },
        |request| canceled.push(request),
    );
    assert!(result.is_none(), "any failed start must fail the batch");
    assert_eq!(
        canceled,
        vec![0, 3],
        "already-started requests are cancelled and the missing one skipped"
    );

    // A complete batch preserves request alignment with the input items.
    let complete = super::schedule_segment_batch(
        &items,
        |index, _range| Some(index * 10),
        |_| panic!("complete batch must not cancel requests"),
    );
    assert_eq!(complete, Some(vec![Some(0), Some(10), Some(30)]));
}

#[test]
fn per_tab_adblock_starts_enabled_for_new_restored_and_duplicated_tabs() {
    let (mut manager, _db_rx, active_id) = test_manager_with_storage();
    assert!(tab_adblock_enabled(&manager, active_id));

    let background_id = manager.create_tab(Some("https://background.example".to_string()), false);
    assert!(tab_adblock_enabled(&manager, background_id));

    // Duplicating a disabled tab still creates a fresh enabled tab.
    manager.handle_ui_action(UiAction::ToggleTabAdblock { tab_id: active_id });
    assert!(!tab_adblock_enabled(&manager, active_id));
    let ids_before: Vec<u64> = manager.tabs.iter().map(|tab| tab.id).collect();
    manager.handle_ui_action(UiAction::DuplicateTab { tab_id: active_id });
    let duplicate_id = manager
        .tabs
        .iter()
        .find(|tab| !ids_before.contains(&tab.id))
        .map(|tab| tab.id)
        .expect("duplicate tab");
    assert!(tab_adblock_enabled(&manager, duplicate_id));
    assert!(!tab_adblock_enabled(&manager, active_id));

    // Restored session tabs start enabled.
    let (tx, rx) = crossbeam_channel::unbounded();
    let mut restored_manager = TabManager::new(
        BrowserEventSender::new(tx, || {}),
        rx,
        std::ptr::null_mut(),
        ContentRect {
            x: 0,
            y: 0,
            width: 800,
            height: 600,
            scale_factor: 1.0,
        },
        None,
        test_workspace_cache_root(),
        &BrowserPreferences::default(),
        vec![Workspace::default_workspace()],
        vec![],
    );
    restored_manager.restore_session(vec![
        SessionTabSnapshot {
            workspace_id: Workspace::DEFAULT_ID,
            url: "https://restored-one.example".to_string(),
            title: "Restored One".to_string(),
            is_active: true,
            is_hibernated: true,
            is_pinned: false,
        },
        SessionTabSnapshot {
            workspace_id: Workspace::DEFAULT_ID,
            url: "https://restored-two.example".to_string(),
            title: "Restored Two".to_string(),
            is_active: false,
            is_hibernated: true,
            is_pinned: false,
        },
    ]);
    assert_eq!(restored_manager.tabs.len(), 2);
    assert!(restored_manager
        .tabs
        .iter()
        .all(|tab| tab.adblock_enabled.load(Ordering::Acquire)));
}

#[test]
fn toggle_tab_adblock_is_isolated_per_tab_and_projected_to_chrome_state() {
    let (mut manager, _db_rx, tab_a) = test_manager_with_storage();
    let tab_b = manager.create_tab(Some("https://sibling.example".to_string()), false);
    assert!(tab_adblock_enabled(&manager, tab_a));
    assert!(tab_adblock_enabled(&manager, tab_b));

    manager.handle_ui_action(UiAction::ToggleTabAdblock { tab_id: tab_a });
    assert!(!tab_adblock_enabled(&manager, tab_a));
    assert!(tab_adblock_enabled(&manager, tab_b));
    assert!(!effective_tab_adblock(&manager, tab_a));
    assert!(effective_tab_adblock(&manager, tab_b));

    let mut chrome = ChromeState::default();
    manager.update_chrome_state(&mut chrome);
    assert_eq!(
        chrome
            .tabs
            .iter()
            .find(|tab| tab.id == tab_a)
            .map(|tab| tab.adblock_enabled),
        Some(false)
    );
    assert_eq!(
        chrome
            .tabs
            .iter()
            .find(|tab| tab.id == tab_b)
            .map(|tab| tab.adblock_enabled),
        Some(true)
    );

    // Clicking again re-enables only the target tab.
    manager.handle_ui_action(UiAction::ToggleTabAdblock { tab_id: tab_a });
    assert!(tab_adblock_enabled(&manager, tab_a));
    assert!(tab_adblock_enabled(&manager, tab_b));
    assert!(effective_tab_adblock(&manager, tab_a));
    let mut chrome = ChromeState::default();
    manager.update_chrome_state(&mut chrome);
    assert_eq!(
        chrome
            .tabs
            .iter()
            .find(|tab| tab.id == tab_a)
            .map(|tab| tab.adblock_enabled),
        Some(true)
    );
}

#[test]
fn global_adblock_off_makes_toggle_a_noop_and_preserves_tab_flags() {
    let (mut manager, _db_rx, tab_a) = test_manager_with_storage();
    let tab_b = manager.create_tab(Some("https://sibling.example".to_string()), false);
    manager.handle_ui_action(UiAction::ToggleTabAdblock { tab_id: tab_a });
    assert!(!tab_adblock_enabled(&manager, tab_a));
    assert!(tab_adblock_enabled(&manager, tab_b));

    let global_off = BrowserPreferences {
        adblock_enabled: false,
        ..BrowserPreferences::default()
    };
    manager.apply_preferences(&global_off);
    assert!(!manager.adblock_enabled.load(Ordering::Acquire));
    assert!(!tab_adblock_enabled(&manager, tab_a));
    assert!(tab_adblock_enabled(&manager, tab_b));

    // Global off wins for every tab; toggles are no-ops leaving flags untouched.
    manager.handle_ui_action(UiAction::ToggleTabAdblock { tab_id: tab_a });
    manager.handle_ui_action(UiAction::ToggleTabAdblock { tab_id: tab_b });
    assert!(!tab_adblock_enabled(&manager, tab_a));
    assert!(tab_adblock_enabled(&manager, tab_b));
    assert!(!effective_tab_adblock(&manager, tab_a));
    assert!(!effective_tab_adblock(&manager, tab_b));
}

#[test]
fn global_adblock_restore_enforces_enabled_tabs_and_keeps_disabled_tab_off() {
    let (mut manager, _db_rx, tab_a) = test_manager_with_storage();
    let tab_b = manager.create_tab(Some("https://sibling.example".to_string()), false);
    manager.handle_ui_action(UiAction::ToggleTabAdblock { tab_id: tab_a });
    assert!(!tab_adblock_enabled(&manager, tab_a));

    let mut prefs = BrowserPreferences::default();
    prefs.adblock_enabled = false;
    manager.apply_preferences(&prefs);
    assert!(!tab_adblock_enabled(&manager, tab_a));
    assert!(tab_adblock_enabled(&manager, tab_b));

    prefs.adblock_enabled = true;
    manager.apply_preferences(&prefs);
    assert!(!tab_adblock_enabled(&manager, tab_a));
    assert!(tab_adblock_enabled(&manager, tab_b));
    assert!(!effective_tab_adblock(&manager, tab_a));
    assert!(effective_tab_adblock(&manager, tab_b));
}

#[test]
fn tab_adblock_choice_survives_hibernation_and_wake() {
    let (mut manager, _db_rx, active_id) = test_manager_with_storage();
    let tab_id = manager.create_background_tab("https://disabled.example".to_string());
    assert_eq!(manager.active_tab_id, Some(active_id));
    manager.handle_ui_action(UiAction::ToggleTabAdblock { tab_id });
    assert!(!tab_adblock_enabled(&manager, tab_id));
    let flag = Arc::clone(
        &manager
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .expect("tab")
            .adblock_enabled,
    );
    assert!(!flag.load(Ordering::Acquire));

    assert!(manager.hibernate_tab(tab_id));
    let hibernated = manager
        .tabs
        .iter()
        .find(|tab| tab.id == tab_id)
        .expect("tab");
    assert_eq!(hibernated.state, TabState::Hibernated);
    assert!(!hibernated.adblock_enabled.load(Ordering::Acquire));
    assert!(Arc::ptr_eq(&flag, &hibernated.adblock_enabled));

    manager.focus_tab(tab_id);
    let awake = manager
        .tabs
        .iter()
        .find(|tab| tab.id == tab_id)
        .expect("tab");
    assert_eq!(awake.state, TabState::Active);
    assert!(!awake.adblock_enabled.load(Ordering::Acquire));
    assert!(Arc::ptr_eq(&flag, &awake.adblock_enabled));

    // Reload and navigation keep the same per-tab choice and Arc.
    manager.handle_ui_action(UiAction::Reload {
        tab_id,
        ignore_cache: false,
    });
    assert!(!tab_adblock_enabled(&manager, tab_id));
    manager.handle_ui_action(UiAction::Navigate {
        tab_id,
        url: "https://navigated.example/".to_string(),
    });
    assert!(!tab_adblock_enabled(&manager, tab_id));
    let navigated = manager
        .tabs
        .iter()
        .find(|tab| tab.id == tab_id)
        .expect("tab");
    assert!(Arc::ptr_eq(&flag, &navigated.adblock_enabled));

    // Sibling tabs keep their own enabled default.
    assert!(tab_adblock_enabled(&manager, active_id));
}

#[test]
fn request_blocked_count_freezes_while_tab_or_global_adblock_is_off() {
    let (mut manager, _db_rx, tab_a) = test_manager_with_storage();
    let tab_b = manager.create_tab(Some("https://sibling.example".to_string()), false);

    // Disable tab A, then queue stale RequestBlocked events before pumping.
    manager.handle_ui_action(UiAction::ToggleTabAdblock { tab_id: tab_a });
    manager
        .event_sender
        .send(BrowserEvent::RequestBlocked { tab_id: tab_a })
        .expect("send stale event");
    manager
        .event_sender
        .send(BrowserEvent::RequestBlocked { tab_id: tab_b })
        .expect("send sibling event");
    assert!(manager.pump_events());
    assert_eq!(tab_blocked_requests(&manager, tab_a), 0);
    assert_eq!(tab_blocked_requests(&manager, tab_b), 1);

    // Global off freezes the enabled tab too.
    let mut prefs = BrowserPreferences::default();
    prefs.adblock_enabled = false;
    manager.apply_preferences(&prefs);
    manager.handle_browser_event(BrowserEvent::RequestBlocked { tab_id: tab_b });
    assert_eq!(tab_blocked_requests(&manager, tab_b), 1);

    // Global on resumes counting; the disabled tab stays frozen.
    prefs.adblock_enabled = true;
    manager.apply_preferences(&prefs);
    manager.handle_browser_event(BrowserEvent::RequestBlocked { tab_id: tab_a });
    assert_eq!(tab_blocked_requests(&manager, tab_a), 0);
    manager.handle_browser_event(BrowserEvent::RequestBlocked { tab_id: tab_b });
    assert_eq!(tab_blocked_requests(&manager, tab_b), 2);

    // Re-enabling the tab resumes counting for it.
    manager.handle_ui_action(UiAction::ToggleTabAdblock { tab_id: tab_a });
    manager.handle_browser_event(BrowserEvent::RequestBlocked { tab_id: tab_a });
    assert_eq!(tab_blocked_requests(&manager, tab_a), 1);
}

#[test]
fn periodic_connection_refresh_updates_known_changes_only() {
    use crate::events::{ConnectionSecurity, MixedContent, TlsVersion};
    let plain = ConnectionSecurity::Https {
        tls_version: TlsVersion::Tls13,
        certificate_valid: true,
        mixed_content: MixedContent::None,
    };
    let mixed = ConnectionSecurity::Https {
        tls_version: TlsVersion::Tls13,
        certificate_valid: true,
        mixed_content: MixedContent::Displayed,
    };
    assert_eq!(
        super::refreshed_connection_security(plain, mixed),
        Some(mixed)
    );
    assert_eq!(super::refreshed_connection_security(plain, plain), None);
    assert_eq!(
        super::refreshed_connection_security(plain, ConnectionSecurity::Unknown),
        None
    );
}

#[test]
fn scanning_download_stays_quarantined_and_keeps_ui_responsive_until_clean_verdict() {
    let directory = unique_download_test_dir("scanning-clean");
    let mut manager = permission_test_manager();
    let (backend, release_scan, started_rx) = ControlledScanBackend::gated(ScanFinding::Clean);
    install_test_scan_backend(&mut manager, backend.clone(), test_scan_policy());
    let final_path = directory.join("clean.bin");
    let quarantine =
        simulate_completed_parallel_download(&mut manager, 40, &final_path, b"clean-bytes");

    assert!(wait_for_download_state(
        &mut manager,
        40,
        DownloadState::Scanning
    ));
    let started = started_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("scan backend started");
    assert_eq!(started, quarantine);
    assert_eq!(
        manager.download_snapshot(40).unwrap().state,
        DownloadState::Scanning
    );
    assert!(
        !final_path.exists(),
        "final must stay absent while scanning"
    );
    assert!(
        quarantine.exists(),
        "bytes stay only in quarantine while scanning"
    );
    assert!(manager.consume_download_notifications().is_empty());

    // UI tick and CEF event pump stay responsive while the scan backend runs.
    let tick_start = Instant::now();
    let _ = manager.tick();
    let _ = manager.pump_events();
    assert!(
        tick_start.elapsed() < Duration::from_millis(100),
        "tick/pump blocked on a slow scan: {:?}",
        tick_start.elapsed()
    );
    assert_eq!(
        manager.download_snapshot(40).unwrap().state,
        DownloadState::Scanning
    );

    release_scan.send(()).expect("release scan backend");
    assert!(wait_for_download_state(
        &mut manager,
        40,
        DownloadState::Completed
    ));
    assert_eq!(std::fs::read(&final_path).unwrap(), b"clean-bytes");
    assert!(!quarantine.exists());
    assert_eq!(backend.scan_calls(), 1);
    assert_eq!(backend.hook_calls(), 1);
    let notifications = manager.consume_download_notifications();
    assert_eq!(notifications.len(), 1);
    assert_eq!(notifications[0].download_id, 40);
    assert_eq!(notifications[0].kind, DownloadNotificationKind::Completed);
    manager.shutdown_downloads();
    let _ = std::fs::remove_dir_all(&directory);
}

fn run_blocked_download_case(
    label: &str,
    backend: Arc<ControlledScanBackend>,
    scan_policy: DownloadScanPolicy,
    release_scan: Option<std::sync::mpsc::Sender<()>>,
) {
    let directory = unique_download_test_dir(&format!("blocked-{label}"));
    let mut manager = permission_test_manager();
    install_test_scan_backend(&mut manager, backend, scan_policy);
    let final_path = directory.join(format!("{label}.bin"));
    let quarantine =
        simulate_completed_parallel_download(&mut manager, 41, &final_path, b"blocked-bytes");
    let blocked = wait_for_download_state(&mut manager, 41, DownloadState::Blocked);
    if let Some(release) = release_scan {
        let _ = release.send(());
    }
    assert!(
        blocked,
        "case {label}: expected Blocked, got {:?}",
        manager.download_snapshot(41).map(|row| row.state)
    );
    let row = manager.download_snapshot(41).expect("blocked row");
    assert_eq!(row.state, DownloadState::Blocked);
    assert!(!final_path.exists(), "case {label}: final must stay absent");
    assert!(
        quarantine.exists(),
        "case {label}: quarantined file must remain isolated"
    );
    assert_eq!(row.temp_path, quarantine.to_string_lossy());
    let notifications = manager.consume_download_notifications();
    assert_eq!(notifications.len(), 1, "case {label}");
    assert_eq!(notifications[0].download_id, 41);
    assert_eq!(notifications[0].kind, DownloadNotificationKind::Blocked);
    manager.shutdown_downloads();
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn infected_timeout_large_file_and_backend_failure_block_without_final_destination() {
    run_blocked_download_case(
        "infected",
        ControlledScanBackend::new(ScanFinding::Infected("EICAR".to_string())),
        test_scan_policy(),
        None,
    );

    let (timeout_backend, release_timeout, _started) =
        ControlledScanBackend::gated(ScanFinding::Clean);
    let mut timeout_policy = test_scan_policy();
    timeout_policy.timeout = Duration::from_millis(40);
    timeout_policy.timeout_verdict = ScanDecision::Block;
    run_blocked_download_case(
        "timeout",
        timeout_backend,
        timeout_policy,
        Some(release_timeout),
    );

    let mut large_policy = test_scan_policy();
    large_policy.max_scan_bytes = 2;
    large_policy.large_file_verdict = ScanDecision::Block;
    run_blocked_download_case(
        "large-file",
        ControlledScanBackend::new(ScanFinding::Clean),
        large_policy,
        None,
    );

    run_blocked_download_case(
        "backend-failure",
        ControlledScanBackend::new(ScanFinding::Failed("unavailable".to_string())),
        test_scan_policy(),
        None,
    );

    let mut large_allow_policy = test_scan_policy();
    large_allow_policy.max_scan_bytes = 2;
    large_allow_policy.large_file_verdict = ScanDecision::Allow;
    let directory = unique_download_test_dir("large-allow");
    let mut manager = permission_test_manager();
    let backend = ControlledScanBackend::new(ScanFinding::Failed("must not scan".into()));
    install_test_scan_backend(&mut manager, backend.clone(), large_allow_policy);
    let final_path = directory.join("large-allow.bin");
    let quarantine =
        simulate_completed_parallel_download(&mut manager, 42, &final_path, b"oversized-bytes");
    assert!(wait_for_download_state(
        &mut manager,
        42,
        DownloadState::Completed
    ));
    assert_eq!(std::fs::read(&final_path).unwrap(), b"oversized-bytes");
    assert!(!quarantine.exists());
    assert_eq!(backend.scan_calls(), 0);
    let notifications = manager.consume_download_notifications();
    assert_eq!(notifications.len(), 1);
    assert_eq!(notifications[0].kind, DownloadNotificationKind::Completed);
    manager.shutdown_downloads();
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn cef_completed_download_is_intercepted_into_scanning_and_scan_verdict() {
    let directory = unique_download_test_dir("cef-intercept");
    let mut manager = permission_test_manager();
    let backend = ControlledScanBackend::new(ScanFinding::Clean);
    install_test_scan_backend(&mut manager, backend.clone(), test_scan_policy());
    let download_id = 95;
    manager
        .download_context_buckets
        .insert(download_id, ContextBucket::Shared);
    let final_path = directory.join("cef.bin");
    let qroot = manager.ensure_quarantine_ready().expect("quarantine root");
    let quarantine =
        crate::browser::download_scan::quarantine_path_for(&qroot, download_id, "cef.bin");
    std::fs::write(&quarantine, b"cef-bytes").expect("seed quarantine file");
    manager.download_targets.insert(
        download_id,
        super::DownloadTarget {
            final_path: final_path.clone(),
            quarantine_path: quarantine.clone(),
            allow_replace: false,
        },
    );
    let mut info = test_download_info_with_id(download_id, DownloadState::Completed);
    info.engine = DownloadEngine::Cef;
    info.full_path = quarantine.to_string_lossy().into_owned();
    info.temp_path = String::new();
    manager.handle_browser_event(BrowserEvent::DownloadUpdated {
        info,
        callback: None,
    });
    let row = manager
        .download_snapshot(download_id)
        .expect("scanning row");
    assert_eq!(row.state, DownloadState::Scanning);
    assert_eq!(row.full_path, final_path.to_string_lossy());
    assert_eq!(row.temp_path, quarantine.to_string_lossy());
    assert!(!final_path.exists());
    assert!(manager.consume_download_notifications().is_empty());

    assert!(wait_for_download_state(
        &mut manager,
        download_id,
        DownloadState::Completed
    ));
    assert_eq!(std::fs::read(&final_path).unwrap(), b"cef-bytes");
    assert!(!quarantine.exists());
    let notifications = manager.consume_download_notifications();
    assert_eq!(notifications.len(), 1);
    assert_eq!(notifications[0].download_id, download_id);
    assert_eq!(notifications[0].kind, DownloadNotificationKind::Completed);
    manager.shutdown_downloads();
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn cef_save_as_completion_moves_into_quarantine_and_blocks_when_infected() {
    let directory = unique_download_test_dir("cef-save-as");
    let mut manager = permission_test_manager();
    let mut prefs = BrowserPreferences::default();
    prefs.ask_where_to_save = true;
    prefs.download_directory = directory.to_string_lossy().into_owned();
    manager.apply_preferences(&prefs);
    let (backend, release_scan, started_rx) =
        ControlledScanBackend::gated(ScanFinding::Infected("bad".to_string()));
    install_test_scan_backend(&mut manager, backend.clone(), test_scan_policy());
    let download_id = 96;
    manager
        .download_context_buckets
        .insert(download_id, ContextBucket::Shared);
    let chosen_final = directory.join("chosen.bin");
    std::fs::write(&chosen_final, b"save-as-bytes").expect("seed chosen destination");
    let mut info = test_download_info_with_id(download_id, DownloadState::Completed);
    info.engine = DownloadEngine::Cef;
    info.full_path = chosen_final.to_string_lossy().into_owned();
    info.temp_path = String::new();
    manager.handle_browser_event(BrowserEvent::DownloadUpdated {
        info,
        callback: None,
    });
    let immediate = manager.download_snapshot(download_id).expect("row");
    assert_eq!(
        immediate.state,
        DownloadState::InProgress,
        "Save-As row must not show Scanning before the worker quarantines the file"
    );

    assert!(wait_for_download_state(
        &mut manager,
        download_id,
        DownloadState::Scanning
    ));
    started_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("scan started after quarantine move");
    let row = manager
        .download_snapshot(download_id)
        .expect("scanning row");
    assert_eq!(row.state, DownloadState::Scanning);
    assert!(
        !chosen_final.exists(),
        "final is absent before the row enters Scanning and scan verdict"
    );
    let quarantine = std::path::PathBuf::from(&row.temp_path);
    assert_eq!(std::fs::read(&quarantine).unwrap(), b"save-as-bytes");

    release_scan.send(()).expect("release scan");
    assert!(wait_for_download_state(
        &mut manager,
        download_id,
        DownloadState::Blocked
    ));
    assert!(
        !chosen_final.exists(),
        "blocked Save-As file leaves final absent"
    );
    assert_eq!(std::fs::read(&quarantine).unwrap(), b"save-as-bytes");
    let notifications = manager.consume_download_notifications();
    assert_eq!(notifications.len(), 1);
    assert_eq!(notifications[0].kind, DownloadNotificationKind::Blocked);
    manager.shutdown_downloads();
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn captured_save_as_mode_routes_completion_even_after_preference_toggle() {
    let directory = unique_download_test_dir("cef-save-as-toggle");
    let mut manager = permission_test_manager();
    let mut prefs = BrowserPreferences::default();
    prefs.ask_where_to_save = false;
    prefs.download_directory = directory.to_string_lossy().into_owned();
    manager.apply_preferences(&prefs);
    let (backend, release_scan, _started_rx) =
        ControlledScanBackend::gated(ScanFinding::Infected("bad".to_string()));
    install_test_scan_backend(&mut manager, backend.clone(), test_scan_policy());
    let download_id = 97;
    manager
        .download_context_buckets
        .insert(download_id, ContextBucket::Shared);
    manager.download_save_as.insert(download_id, true);
    let chosen_final = directory.join("chosen-toggle.bin");
    std::fs::write(&chosen_final, b"toggle-bytes").expect("seed chosen destination");
    let mut info = test_download_info_with_id(download_id, DownloadState::Completed);
    info.engine = DownloadEngine::Cef;
    info.full_path = chosen_final.to_string_lossy().into_owned();
    info.temp_path = String::new();
    manager.handle_browser_event(BrowserEvent::DownloadUpdated {
        info,
        callback: None,
    });
    assert_eq!(
        manager.download_snapshot(download_id).map(|row| row.state),
        Some(DownloadState::InProgress)
    );
    assert!(wait_for_download_state(
        &mut manager,
        download_id,
        DownloadState::Scanning
    ));
    assert!(
        !chosen_final.exists(),
        "captured Save-As final was quarantined"
    );
    let _ = release_scan.send(());
    assert!(wait_for_download_state(
        &mut manager,
        download_id,
        DownloadState::Blocked
    ));
    manager.shutdown_downloads();
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn shutdown_keeps_scanning_file_quarantined_and_normalizes_row() {
    let directory = unique_download_test_dir("shutdown-scan");
    let mut manager = permission_test_manager();
    let (backend, release_scan, started_rx) = ControlledScanBackend::gated(ScanFinding::Clean);
    install_test_scan_backend(&mut manager, backend.clone(), test_scan_policy());
    let final_path = directory.join("shutdown.bin");
    let quarantine =
        simulate_completed_parallel_download(&mut manager, 43, &final_path, b"shutdown-bytes");
    assert!(wait_for_download_state(
        &mut manager,
        43,
        DownloadState::Scanning
    ));
    started_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("scan backend started");

    manager.shutdown_downloads();
    assert_eq!(
        manager.download_snapshot(43).map(|row| row.state),
        Some(DownloadState::Blocked)
    );
    assert!(!final_path.exists());
    assert!(quarantine.exists());

    let _ = release_scan.send(());
    std::thread::sleep(Duration::from_millis(60));
    let _ = manager.pump_events();
    assert_eq!(
        manager.download_snapshot(43).map(|row| row.state),
        Some(DownloadState::Blocked)
    );
    assert!(
        !final_path.exists(),
        "late verdict after shutdown must not finalize"
    );
    assert!(quarantine.exists());
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn scan_worker_spawn_failure_marks_completed_download_blocked() {
    let directory = unique_download_test_dir("worker-spawn-fail");
    let mut manager = permission_test_manager();
    manager.download_scan_worker = DownloadScanWorker::spawn_failed_for_tests("spawn failed");
    manager.download_scan_policy = test_scan_policy();
    let final_path = directory.join("spawn-fail.bin");
    let quarantine =
        simulate_completed_parallel_download(&mut manager, 44, &final_path, b"spawn-fail-bytes");
    assert!(wait_for_download_state(
        &mut manager,
        44,
        DownloadState::Blocked
    ));
    assert!(!final_path.exists());
    assert!(quarantine.exists());
    let notifications = manager.consume_download_notifications();
    assert_eq!(notifications.len(), 1);
    assert_eq!(notifications[0].kind, DownloadNotificationKind::Blocked);
    manager.shutdown_downloads();
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn unusable_quarantine_directory_blocks_downloads_without_final_destination() {
    let directory = unique_download_test_dir("unusable-quarantine");
    let mut manager = permission_test_manager();
    let mut prefs = BrowserPreferences::default();
    prefs.download_directory = directory.to_string_lossy().into_owned();
    manager.apply_preferences(&prefs);

    // Make the configured quarantine path a regular file so directory
    // preparation fails closed before any bytes can reach the final path.
    let blocked_root = directory.join("quarantine-is-a-file");
    std::fs::write(&blocked_root, b"not a directory").unwrap();
    manager.quarantine_owned_root = directory.clone();
    manager.quarantine_root = blocked_root;
    // Startup preflight is cached; represent the failed preflight result so UI
    // paths never touch the filesystem synchronously.
    manager.quarantine_failure = Some("quarantine directory is not usable".to_string());

    let download_id = 48;
    manager
        .download_context_buckets
        .insert(download_id, ContextBucket::Shared);
    let mut info = test_download_info_with_id(download_id, DownloadState::Completed);
    info.engine = DownloadEngine::Cef;
    info.full_path = directory
        .join("should-stay-absent.bin")
        .to_string_lossy()
        .into_owned();
    manager.download_targets.remove(&download_id);
    // CEF completion with no usable quarantine directory blocks immediately.
    manager.apply_preferences(&prefs);
    let completed_id = download_id + 1;
    manager
        .download_context_buckets
        .insert(completed_id, ContextBucket::Shared);
    let mut cef_info = test_download_info_with_id(completed_id, DownloadState::Completed);
    cef_info.engine = DownloadEngine::Cef;
    cef_info.full_path = directory
        .join("cef-should-stay-absent.bin")
        .to_string_lossy()
        .into_owned();
    manager.handle_browser_event(BrowserEvent::DownloadUpdated {
        info: cef_info.clone(),
        callback: None,
    });
    let row = manager
        .download_snapshot(completed_id)
        .expect("blocked CEF row");
    assert_eq!(row.state, DownloadState::Blocked);
    assert!(!directory.join("cef-should-stay-absent.bin").exists());
    let notifications = manager.consume_download_notifications();
    assert_eq!(notifications.len(), 1);
    assert_eq!(notifications[0].kind, DownloadNotificationKind::Blocked);

    // Native transfer start also fails closed when quarantine is unusable.
    info.state = DownloadState::InProgress;
    manager.record_download(info.clone(), None);
    manager.start_native_download(info);
    assert_eq!(
        manager.download_snapshot(download_id).map(|row| row.state),
        Some(DownloadState::Blocked)
    );
    assert!(!directory.join("should-stay-absent.bin").exists());
    let notifications = manager.consume_download_notifications();
    assert_eq!(notifications.len(), 1);
    assert_eq!(notifications[0].kind, DownloadNotificationKind::Blocked);
    manager.shutdown_downloads();
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn seed_downloads_normalizes_stale_scanning_rows_to_blocked() {
    let mut manager = permission_test_manager();
    manager.seed_downloads(vec![
        test_download_info_with_id(45, DownloadState::Scanning),
        test_download_info_with_id(46, DownloadState::Completed),
        test_download_info_with_id(47, DownloadState::InProgress),
    ]);
    assert_eq!(
        manager.download_snapshot(45).map(|row| row.state),
        Some(DownloadState::Blocked)
    );
    assert_eq!(
        manager.download_snapshot(46).map(|row| row.state),
        Some(DownloadState::Completed)
    );
    assert_eq!(
        manager.download_snapshot(47).map(|row| row.state),
        Some(DownloadState::Interrupted)
    );
}

#[test]
fn reputation_block_shows_interstitial_keeps_blocked_url_and_never_records_history() {
    let (mut manager, mut db_rx, _normal_tab) = test_manager_with_storage();
    add_reputation_test_tab(&mut manager, 50, "about:blank");
    seed_reputation_generation(&mut manager, 50, 5);
    manager.seed_threat_feed(crate::browser::reputation::parse_feed_text(
        "malware.fixture.test\n",
        "fixture.txt",
    ));

    let target = "https://malware.fixture.test/landing";
    let callback = send_reputation_request(&mut manager, 501, 50, target, 5);
    assert!(
        wait_for_reputation_callback(&mut manager, &callback),
        "worker verdict should resolve callback"
    );
    assert_eq!(callback.calls(), 1);
    assert_eq!(callback.blocked_calls(), 1);
    assert_eq!(callback.allowed_calls(), 0);

    let tab = manager
        .tabs
        .iter()
        .find(|tab| tab.id == 50)
        .expect("blocked tab");
    assert_eq!(tab.url, target);
    assert_ne!(tab.url, "about:blank");
    let interstitial = manager
        .interstitial_by_tab
        .get(&50)
        .expect("interstitial state");
    assert_eq!(interstitial.url, target);
    assert!(interstitial.source.contains("Cached threat feed"));
    assert!(interstitial.reason.contains("host:malware.fixture.test"));

    let mut chrome = ChromeState::default();
    manager.update_chrome_state(&mut chrome);
    assert_eq!(
        chrome.interstitial,
        Some(InterstitialState {
            tab_id: 50,
            url: target.to_string(),
            source: interstitial.source.clone(),
            reason: interstitial.reason.clone(),
            kind: InterstitialKind::MaliciousSite,
        })
    );
    assert!(chrome.has_modal_overlay());
    assert!(chrome.has_overlay());

    // Stale about:blank address updates cannot overwrite the blocked target or
    // record history while the interstitial owns the tab.
    manager
        .event_sender
        .send(BrowserEvent::AddressChange {
            tab_id: 50,
            url: "about:blank".to_string(),
            sequence: 0,
        })
        .expect("send stale address");
    assert!(manager.pump_events());
    let tab = manager
        .tabs
        .iter()
        .find(|tab| tab.id == 50)
        .expect("blocked tab");
    assert_eq!(tab.url, target);

    let commands = drain_db_commands(&mut db_rx);
    assert!(
        commands.iter().all(|command| !matches!(
            command,
            DbCommand::RecordVisit { url, .. } if url == target || url == "about:blank"
        )),
        "blocked navigation must never record history: {commands:?}"
    );
    let snapshots = manager.session_snapshots();
    assert!(snapshots
        .iter()
        .any(|snapshot| snapshot.url == target && snapshot.url != "about:blank"));
}

#[test]
fn reputation_allow_continues_navigation_and_normal_history_recording() {
    let (mut manager, mut db_rx, _normal_tab) = test_manager_with_storage();
    add_reputation_test_tab(&mut manager, 51, "about:blank");
    seed_reputation_generation(&mut manager, 51, 6);
    manager.seed_threat_feed(crate::browser::reputation::parse_feed_text(
        "malware.fixture.test\n",
        "fixture.txt",
    ));

    let safe = "https://safe.fixture.test/page";
    let callback = send_reputation_request(&mut manager, 502, 51, safe, 6);
    assert!(wait_for_reputation_callback(&mut manager, &callback));
    assert_eq!(callback.calls(), 1);
    assert_eq!(callback.allowed_calls(), 1);
    assert_eq!(callback.blocked_calls(), 0);
    assert!(manager.interstitial_by_tab.get(&51).is_none());

    manager
        .event_sender
        .send(BrowserEvent::AddressChange {
            tab_id: 51,
            url: safe.to_string(),
            sequence: 1,
        })
        .expect("send safe address");
    manager.pump_events();
    let tab = manager.tabs.iter().find(|tab| tab.id == 51).expect("tab");
    assert_eq!(tab.url, safe);
    let commands = drain_db_commands(&mut db_rx);
    assert!(
        commands
            .iter()
            .any(|command| matches!(command, DbCommand::RecordVisit { url, .. } if url == safe)),
        "allowed navigation should still record normal history every other flow uses"
    );
}

#[test]
fn blocked_tab_close_cancels_pending_callback_and_ignores_late_verdict() {
    let mut manager = permission_test_manager();
    add_reputation_test_tab(&mut manager, 60, "about:blank");
    seed_reputation_generation(&mut manager, 60, 7);
    manager.update_threat_feed_text("malware.fixture.test\n", "fixture.txt");
    assert!(wait_until(&mut manager, |manager| !manager
        .reputation_toasts
        .is_empty()));
    let callback = send_reputation_request(
        &mut manager,
        503,
        60,
        "https://malware.fixture.test/closed",
        7,
    );
    assert_eq!(manager.pending_reputation_checks.len(), 1);
    manager.close_tab(60);
    assert_eq!(callback.calls(), 1);
    assert_eq!(callback.blocked_calls(), 1);
    assert!(manager.pending_reputation_checks.is_empty());
    // Pump any late verdict event; it must be ignored without a second callback.
    let _ = manager.pump_events();
    assert_eq!(callback.calls(), 1);
    assert!(manager.interstitial_by_tab.get(&60).is_none());
}

#[test]
fn hibernating_tab_cancels_pending_reputation_callback() {
    let mut manager = permission_test_manager();
    add_reputation_test_tab(&mut manager, 61, "https://malware.fixture.test/hibernate");
    seed_reputation_generation(&mut manager, 61, 8);
    let callback = send_reputation_request(
        &mut manager,
        504,
        61,
        "https://malware.fixture.test/hibernate",
        8,
    );
    assert_eq!(manager.pending_reputation_checks.len(), 1);
    manager.active_tab_id = None;
    assert!(manager.hibernate_tab(61));
    assert_eq!(callback.calls(), 1);
    assert_eq!(callback.blocked_calls(), 1);
    let _ = manager.pump_events();
    assert_eq!(callback.calls(), 1);
    assert!(manager.interstitial_by_tab.get(&61).is_none());
}

#[test]
fn rehoming_tab_across_buckets_cancels_pending_reputation_callback() {
    let mut manager = permission_test_manager();
    let mut isolated = Workspace::default_workspace();
    isolated.id = 2;
    isolated.name = "Isolated".to_string();
    isolated.is_default = false;
    isolated.is_active = false;
    manager.workspaces.push(isolated);
    manager
        .workspace_storage_overrides
        .insert(2, WorkspaceStorageMode::Isolated);
    add_reputation_test_tab(&mut manager, 62, "https://malware.fixture.test/rehome");
    manager
        .tab_context_buckets
        .insert(62, ContextBucket::Shared);
    seed_reputation_generation(&mut manager, 62, 9);
    manager.interstitial_by_tab.insert(
        62,
        InterstitialState {
            tab_id: 62,
            url: "https://stale.fixture.test/".to_string(),
            source: "stale".to_string(),
            reason: "stale".to_string(),
            kind: InterstitialKind::MaliciousSite,
        },
    );
    let callback = send_reputation_request(
        &mut manager,
        505,
        62,
        "https://malware.fixture.test/rehome",
        9,
    );
    assert_eq!(manager.pending_reputation_checks.len(), 1);
    manager.move_tab_to_workspace(62, 2);
    assert_eq!(callback.calls(), 1);
    assert_eq!(callback.blocked_calls(), 1);
    let _ = manager.pump_events();
    assert_eq!(callback.calls(), 1);
    assert!(manager.interstitial_by_tab.get(&62).is_none());
    let tab = manager.tabs.iter().find(|tab| tab.id == 62).expect("tab");
    assert_eq!(tab.workspace_id, 2);
}

#[test]
fn shutdown_cancels_all_pending_reputation_callbacks() {
    let mut manager = permission_test_manager();
    add_reputation_test_tab(&mut manager, 63, "https://malware.fixture.test/shutdown");
    seed_reputation_generation(&mut manager, 63, 10);
    let callback = send_reputation_request(
        &mut manager,
        506,
        63,
        "https://malware.fixture.test/shutdown",
        10,
    );
    assert_eq!(manager.pending_reputation_checks.len(), 1);
    manager.close_all_browsers();
    assert_eq!(callback.calls(), 1);
    assert_eq!(callback.blocked_calls(), 1);
    assert!(manager.pending_reputation_checks.is_empty());
    let _ = manager.pump_events();
    assert_eq!(callback.calls(), 1);
    assert!(manager.interstitial_by_tab.is_empty());
}

#[test]
fn queued_reputation_request_arriving_during_shutdown_is_cancelled() {
    let mut manager = permission_test_manager();
    add_reputation_test_tab(&mut manager, 64, "https://malware.fixture.test/late");
    seed_reputation_generation(&mut manager, 64, 18);
    manager.close_all_browsers();
    let callback = crate::events::TestReputationCheckCallback::default();
    manager
        .event_sender
        .send(BrowserEvent::ReputationCheckRequested {
            request_id: 940,
            tab_id: 64,
            url: "https://malware.fixture.test/late".to_string(),
            generation: 18,
            callback: crate::events::ReputationCheckCallback::Test(callback.clone()),
        })
        .expect("send late shutdown request");
    manager.pump_events();
    assert_eq!(callback.calls(), 1);
    assert_eq!(callback.blocked_calls(), 1);
    assert!(manager.pending_reputation_checks.is_empty());
    assert!(manager.interstitial_by_tab.is_empty());
}

#[test]
fn reputation_timeout_sweep_cancels_pending_and_shows_interstitial() {
    let mut manager = permission_test_manager();
    add_reputation_test_tab(&mut manager, 70, "about:blank");
    seed_reputation_generation(&mut manager, 70, 11);
    let callback = crate::events::TestReputationCheckCallback::default();
    let url = "https://slow.fixture.test/";
    seed_pending_reputation_check(
        &mut manager,
        901,
        70,
        url,
        11,
        Instant::now() - super::REPUTATION_CHECK_TIMEOUT - Duration::from_secs(1),
        callback.clone(),
    );
    manager.sys = None;
    let now = Instant::now();
    manager.last_ram_check = now + Duration::from_secs(60);
    manager.last_tick = now;
    let changed = manager.tick();
    assert!(changed);
    assert_eq!(callback.calls(), 1);
    assert_eq!(callback.blocked_calls(), 1);
    assert!(manager.pending_reputation_checks.is_empty());
    assert_eq!(
        manager.interstitial_by_tab.get(&70).map(|i| i.url.as_str()),
        Some(url)
    );
    let tab = manager.tabs.iter().find(|tab| tab.id == 70).expect("tab");
    assert_eq!(tab.url, url);
    assert_ne!(tab.url, "about:blank");
}

#[test]
fn unavailable_reputation_worker_fails_closed_with_interstitial() {
    let mut manager = permission_test_manager();
    install_failed_reputation_worker(&mut manager, "worker spawn failed");
    add_reputation_test_tab(&mut manager, 71, "about:blank");
    seed_reputation_generation(&mut manager, 71, 12);
    let target = "https://malware.fixture.test/unavailable";
    let callback = send_reputation_request(&mut manager, 507, 71, target, 12);
    assert_eq!(callback.calls(), 1);
    assert_eq!(callback.blocked_calls(), 1);
    let interstitial = manager
        .interstitial_by_tab
        .get(&71)
        .expect("fail-closed interstitial");
    assert_eq!(interstitial.url, target);
    assert!(interstitial.reason.contains("unavailable"));
    let tab = manager.tabs.iter().find(|tab| tab.id == 71).expect("tab");
    assert_eq!(tab.url, target);
}

#[test]
fn feed_update_and_local_reload_action_apply_to_next_navigation() {
    let mut manager = permission_test_manager();
    add_reputation_test_tab(&mut manager, 72, "about:blank");
    seed_reputation_generation(&mut manager, 72, 13);

    let first = "https://updated.fixture.test/";
    let allowed = send_reputation_request(&mut manager, 508, 72, first, 13);
    assert!(wait_for_reputation_callback(&mut manager, &allowed));
    assert_eq!(allowed.allowed_calls(), 1);

    manager.update_threat_feed_text("updated.fixture.test\n", "update.txt");
    assert!(wait_until(&mut manager, |manager| !manager
        .reputation_toasts
        .is_empty()));
    let toasts = manager.consume_reputation_toasts();
    assert!(
        toasts.iter().any(|(kind, _, message)| matches!(
            kind,
            crate::ui::chrome::ToastKind::Success
        ) && message.contains('1')),
        "update toast should report entry count: {toasts:?}"
    );
    let blocked = send_reputation_request(&mut manager, 509, 72, first, 13);
    assert!(wait_for_reputation_callback(&mut manager, &blocked));
    assert_eq!(blocked.blocked_calls(), 1);

    // User-triggered local reload scans the manager's threat-feeds directory.
    let feed_dir = manager.threat_feeds_dir();
    std::fs::create_dir_all(&feed_dir).expect("create threat feeds dir");
    std::fs::write(feed_dir.join("local.txt"), b"reloaded.fixture.test\n")
        .expect("write local feed");
    manager.handle_ui_action(UiAction::ReloadThreatFeeds);
    assert!(wait_until(&mut manager, |manager| !manager
        .reputation_toasts
        .is_empty()));
    let toasts = manager.consume_reputation_toasts();
    assert!(toasts
        .iter()
        .any(|(kind, _, _)| matches!(kind, crate::ui::chrome::ToastKind::Success)));
    let target = "https://reloaded.fixture.test/";
    let callback = send_reputation_request(&mut manager, 510, 72, target, 13);
    assert!(wait_for_reputation_callback(&mut manager, &callback));
    assert_eq!(callback.blocked_calls(), 1);
    assert_eq!(
        manager.interstitial_by_tab.get(&72).map(|i| i.url.as_str()),
        Some(target)
    );
    let _ = std::fs::remove_dir_all(&feed_dir);
}

#[test]
fn reputation_lookup_runs_on_worker_thread_and_ui_pump_stays_responsive() {
    let (tx, rx) = crossbeam_channel::unbounded();
    let wake_thread = Arc::new(Mutex::new(None::<String>));
    let recorded = Arc::clone(&wake_thread);
    let sender = BrowserEventSender::new(tx, move || {
        if let Ok(mut guard) = recorded.lock() {
            *guard = std::thread::current().name().map(|name| name.to_string());
        }
    });
    let mut manager = TabManager::new(
        sender,
        rx,
        std::ptr::null_mut(),
        ContentRect {
            x: 0,
            y: 0,
            width: 800,
            height: 600,
            scale_factor: 1.0,
        },
        None,
        test_workspace_cache_root(),
        &BrowserPreferences::default(),
        vec![Workspace::default_workspace()],
        vec![],
    );
    add_reputation_test_tab(&mut manager, 80, "about:blank");
    seed_reputation_generation(&mut manager, 80, 14);
    manager.update_threat_feed_text("thread.fixture.test\n", "thread.txt");
    assert!(wait_until(&mut manager, |manager| !manager
        .reputation_toasts
        .is_empty()));
    let _ = manager.consume_reputation_toasts();
    *wake_thread.lock().expect("wake lock") = None;

    let target = "https://thread.fixture.test/";
    let started = Instant::now();
    let callback = send_reputation_request(&mut manager, 511, 80, target, 14);
    assert!(started.elapsed() < Duration::from_secs(1));
    assert!(wait_for_reputation_callback(&mut manager, &callback));
    assert_eq!(callback.blocked_calls(), 1);
    assert_eq!(
        wake_thread.lock().expect("wake lock").as_deref(),
        Some(crate::browser::reputation::REPUTATION_WORKER_THREAD_NAME)
    );
}

#[test]
fn stale_generation_verdict_is_cancelled_and_ignored() {
    let mut manager = permission_test_manager();
    add_reputation_test_tab(&mut manager, 81, "about:blank");
    seed_reputation_generation(&mut manager, 81, 15);
    let callback = crate::events::TestReputationCheckCallback::default();
    manager.pending_reputation_checks.insert(
        950,
        super::PendingReputationCheck {
            tab_id: 81,
            url: "https://malware.fixture.test/stale".to_string(),
            generation: 15,
            callback: crate::events::ReputationCheckCallback::Test(callback.clone()),
            created_at: Instant::now(),
        },
    );
    // Simulate the browser generation changing before the verdict arrives.
    manager.tab_active_spawn_generation.insert(81, 16);
    manager
        .event_sender
        .send(BrowserEvent::ReputationVerdictReady {
            request_id: 950,
            tab_id: 81,
            generation: 15,
            verdict: crate::events::ReputationVerdict {
                blocked: true,
                source: "Cached threat feed".to_string(),
                reason: "stale".to_string(),
            },
        })
        .expect("send stale verdict");
    manager.pump_events();
    assert_eq!(callback.calls(), 1);
    assert_eq!(callback.blocked_calls(), 1);
    assert!(manager.interstitial_by_tab.get(&81).is_none());
}

#[test]
fn dismissing_interstitial_clears_overlay_and_returns_home_without_history() {
    let mut manager = permission_test_manager();
    add_reputation_test_tab(&mut manager, 82, "about:blank");
    seed_reputation_generation(&mut manager, 82, 17);
    manager.update_threat_feed_text("malware.fixture.test\n", "fixture.txt");
    assert!(wait_until(&mut manager, |manager| !manager
        .reputation_toasts
        .is_empty()));
    let _ = manager.consume_reputation_toasts();
    let target = "https://malware.fixture.test/blocked";
    let callback = send_reputation_request(&mut manager, 512, 82, target, 17);
    assert!(wait_for_reputation_callback(&mut manager, &callback));
    assert!(manager.interstitial_by_tab.contains_key(&82));

    manager.handle_ui_action(UiAction::DismissInterstitial { tab_id: 82 });
    assert!(manager.interstitial_by_tab.get(&82).is_none());
    let tab = manager.tabs.iter().find(|tab| tab.id == 82).expect("tab");
    assert_eq!(tab.url, manager.home_url);
    assert_ne!(tab.url, target);
    let mut chrome = ChromeState::default();
    manager.update_chrome_state(&mut chrome);
    assert!(chrome.interstitial.is_none());
}

#[test]
fn reputation_block_clears_pending_initial_navigation_and_keeps_interstitial_on_new_request() {
    let mut manager = permission_test_manager();
    add_reputation_test_tab(&mut manager, 84, "about:blank");
    seed_reputation_generation(&mut manager, 84, 19);
    manager.pending_navigation_checks.insert(
        84,
        super::PendingNavigationCheck {
            target_url: "https://malware.fixture.test/initial".to_string(),
            deadline: Instant::now() + Duration::from_secs(1),
            attempt: 0,
        },
    );
    manager.update_threat_feed_text("malware.fixture.test\n", "fixture.txt");
    assert!(wait_until(&mut manager, |manager| !manager
        .reputation_toasts
        .is_empty()));
    let _ = manager.consume_reputation_toasts();

    let target = "https://malware.fixture.test/initial";
    let callback = send_reputation_request(&mut manager, 601, 84, target, 19);
    assert!(wait_for_reputation_callback(&mut manager, &callback));
    assert!(
        !manager.pending_navigation_checks.contains_key(&84),
        "blocking must clear the initial-navigation watchdog so load_url is not reissued"
    );
    assert!(manager.interstitial_by_tab.contains_key(&84));

    // A new reputation check request for the tab must not clear the existing
    // interstitial before its verdict replaces or clears it.
    let next_callback = crate::events::TestReputationCheckCallback::default();
    manager.handle_browser_event(BrowserEvent::ReputationCheckRequested {
        request_id: 602,
        tab_id: 84,
        url: "https://malware.fixture.test/next".to_string(),
        generation: 19,
        callback: crate::events::ReputationCheckCallback::Test(next_callback.clone()),
    });
    assert!(
        manager.interstitial_by_tab.contains_key(&84),
        "a new check request must keep the existing interstitial until the verdict"
    );
    assert_eq!(
        manager
            .interstitial_by_tab
            .get(&84)
            .map(|state| state.url.as_str()),
        Some(target)
    );
    assert_eq!(manager.pending_reputation_checks.len(), 1);
    // Clean up the worker callback deterministically.
    manager.close_tab(84);
    let _ = manager.pump_events();
}

#[test]
fn dismissing_interstitial_restores_previous_page_url_and_title_when_available() {
    let mut manager = permission_test_manager();
    add_reputation_test_tab(&mut manager, 85, "https://previous.example/page");
    if let Some(tab) = manager.tabs.iter_mut().find(|tab| tab.id == 85) {
        tab.title = "Previous page".to_string();
    }
    seed_reputation_generation(&mut manager, 85, 20);
    manager.update_threat_feed_text("malware.fixture.test\n", "fixture.txt");
    assert!(wait_until(&mut manager, |manager| !manager
        .reputation_toasts
        .is_empty()));
    let _ = manager.consume_reputation_toasts();
    let target = "https://malware.fixture.test/blocked";
    let callback = send_reputation_request(&mut manager, 603, 85, target, 20);
    assert!(wait_for_reputation_callback(&mut manager, &callback));
    assert!(manager.interstitial_by_tab.contains_key(&85));
    let blocked = manager.tabs.iter().find(|tab| tab.id == 85).expect("tab");
    assert_eq!(blocked.url, target);
    assert_eq!(blocked.title, "Blocked site");

    manager.handle_ui_action(UiAction::DismissInterstitial { tab_id: 85 });
    assert!(manager.interstitial_by_tab.get(&85).is_none());
    let restored = manager.tabs.iter().find(|tab| tab.id == 85).expect("tab");
    assert_eq!(restored.url, "https://previous.example/page");
    assert_eq!(restored.title, "Previous page");
}

#[test]
fn ui_navigate_to_blocked_url_returns_to_displayed_page_on_dismissal() {
    let mut manager = permission_test_manager();
    add_reputation_test_tab(&mut manager, 88, "https://previous.example/omnibox");
    if let Some(tab) = manager.tabs.iter_mut().find(|tab| tab.id == 88) {
        tab.title = "Previous page".to_string();
    }
    seed_reputation_generation(&mut manager, 88, 23);
    manager.update_threat_feed_text("malware.fixture.test\n", "fixture.txt");
    assert!(wait_until(&mut manager, |manager| !manager
        .reputation_toasts
        .is_empty()));
    let _ = manager.consume_reputation_toasts();
    let target = "https://malware.fixture.test/omnibox";
    manager.handle_ui_action(UiAction::Navigate {
        tab_id: 88,
        url: target.to_string(),
    });
    seed_reputation_generation(&mut manager, 88, 23);
    let callback = send_reputation_request(&mut manager, 605, 88, target, 23);
    assert!(wait_for_reputation_callback(&mut manager, &callback));
    assert!(manager.interstitial_by_tab.contains_key(&88));
    manager.handle_ui_action(UiAction::DismissInterstitial { tab_id: 88 });
    let restored = manager.tabs.iter().find(|tab| tab.id == 88).expect("tab");
    assert_eq!(restored.url, "https://previous.example/omnibox");
    assert_eq!(restored.title, "Previous page");
}

#[test]
fn allowed_navigation_does_not_clear_existing_interstitial_until_dismissal() {
    let mut manager = permission_test_manager();
    add_reputation_test_tab(&mut manager, 89, "https://previous.example/page");
    seed_reputation_generation(&mut manager, 89, 24);
    manager.update_threat_feed_text("malware.fixture.test\n", "fixture.txt");
    assert!(wait_until(&mut manager, |manager| !manager
        .reputation_toasts
        .is_empty()));
    let _ = manager.consume_reputation_toasts();
    let blocked_target = "https://malware.fixture.test/blocked";
    let first = send_reputation_request(&mut manager, 606, 89, blocked_target, 24);
    assert!(wait_for_reputation_callback(&mut manager, &first));
    assert!(manager.interstitial_by_tab.contains_key(&89));
    let allowed_target = "https://safe.fixture.test/next";
    let second = send_reputation_request(&mut manager, 607, 89, allowed_target, 24);
    assert!(wait_for_reputation_callback(&mut manager, &second));
    assert_eq!(second.blocked_calls(), 1);
    assert!(manager.interstitial_by_tab.contains_key(&89));
}

#[test]
fn close_all_browsers_requests_reputation_shutdown_without_blocking() {
    let mut manager = permission_test_manager();
    add_reputation_test_tab(&mut manager, 86, "about:blank");
    seed_reputation_generation(&mut manager, 86, 21);
    let callback = send_reputation_request(&mut manager, 604, 86, "https://slow.fixture.test/", 21);
    let started = Instant::now();
    manager.close_all_browsers();
    assert!(
        started.elapsed() < Duration::from_millis(200),
        "close_all_browsers must not block waiting for worker shutdown: {:?}",
        started.elapsed()
    );
    assert_eq!(callback.calls(), 1);
    assert_eq!(callback.blocked_calls(), 1);
    let deadline = Instant::now() + Duration::from_secs(2);
    while manager.reputation_shutdown_pending() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(manager.poll_reputation_shutdown());
    assert!(!manager.reputation_shutdown_pending());
}

#[test]
fn fail_closed_reputation_event_shows_interstitial_without_blank_navigation() {
    let mut manager = permission_test_manager();
    add_reputation_test_tab(&mut manager, 87, "about:blank");
    seed_reputation_generation(&mut manager, 87, 22);
    manager
        .event_sender
        .send(BrowserEvent::ReputationFailClosed {
            tab_id: 87,
            url: "https://malware.fixture.test/fail-closed".to_string(),
            generation: 22,
            reason: "The navigation was blocked because no CEF callback was available".to_string(),
        })
        .expect("send fail-closed event");
    assert!(manager.pump_events());
    let tab = manager.tabs.iter().find(|tab| tab.id == 87).expect("tab");
    assert_eq!(tab.url, "https://malware.fixture.test/fail-closed");
    let interstitial = manager
        .interstitial_by_tab
        .get(&87)
        .expect("fail-closed interstitial");
    assert!(interstitial.reason.contains("no CEF callback"));
    assert_eq!(interstitial.url, tab.url);
}

#[test]
fn settings_access_ui_navigate_unsupported_chrome_shows_explanation_without_spawn() {
    let (mut manager, mut db_rx, tab_id) = test_manager_with_storage();
    manager.pending_browser_spawns.clear();
    manager.pending_navigation_checks.clear();
    if let Some(tab) = manager.tabs.iter_mut().find(|tab| tab.id == tab_id) {
        tab.url = "https://previous.example/page".to_string();
        tab.title = "Previous page".to_string();
    }
    // Simulate a new/restored active tab that already has a queued spawn and
    // accepted-generation tracking before the unsupported navigation arrives.
    manager.queue_browser_spawn(
        tab_id,
        "https://previous.example/page".to_string(),
        BrowserSpawnMode::ActiveOnly,
    );
    manager.tab_active_spawn_generation.insert(tab_id, 41);
    manager.tab_browser_generations.insert(tab_id, 40);
    assert!(manager
        .pending_browser_spawns
        .iter()
        .any(|(id, _, _)| *id == tab_id));
    let _ = drain_db_commands(&mut db_rx);

    manager.handle_ui_action(UiAction::Navigate {
        tab_id,
        url: "chrome://settings".to_string(),
    });

    let interstitial = manager
        .interstitial_by_tab
        .get(&tab_id)
        .expect("unsupported chrome explanation");
    assert_eq!(interstitial.kind, InterstitialKind::UnsupportedChromePage);
    assert_eq!(interstitial.url, "chrome://settings");
    assert!(interstitial.reason.contains("chrome://settings"));
    assert!(interstitial.reason.contains("Settings"));
    assert!(!interstitial.source.is_empty());
    let tab = manager
        .tabs
        .iter()
        .find(|tab| tab.id == tab_id)
        .expect("tab");
    assert_eq!(tab.url, "https://previous.example/page");
    assert_eq!(tab.title, "Previous page");
    assert!(
        !manager
            .pending_browser_spawns
            .iter()
            .any(|(id, _, _)| *id == tab_id),
        "unsupported chrome UI navigation must clear queued CEF spawns"
    );
    assert!(
        !manager.tab_active_spawn_generation.contains_key(&tab_id),
        "unsupported chrome UI navigation must clear accepted spawn generations"
    );
    assert!(
        !manager.tab_browser_generations.contains_key(&tab_id),
        "unsupported chrome UI navigation must clear installed browser generations"
    );
    assert!(!manager.pending_navigation_checks.contains_key(&tab_id));
    let commands = drain_db_commands(&mut db_rx);
    assert!(
        commands.iter().all(|command| !matches!(
            command,
            DbCommand::RecordVisit { url, .. } if url.contains("chrome://")
        )),
        "unsupported chrome page must never enter history: {commands:?}"
    );

    let mut chrome = ChromeState::default();
    manager.update_chrome_state(&mut chrome);
    assert_eq!(
        chrome.interstitial.as_ref().map(|state| state.kind),
        Some(InterstitialKind::UnsupportedChromePage)
    );
    assert!(chrome.has_modal_overlay());

    manager.handle_ui_action(UiAction::DismissInterstitial { tab_id });
    assert!(manager.interstitial_by_tab.get(&tab_id).is_none());
    let restored = manager
        .tabs
        .iter()
        .find(|tab| tab.id == tab_id)
        .expect("tab");
    assert_eq!(restored.url, "https://previous.example/page");
    assert_eq!(restored.title, "Previous page");
}

#[test]
fn settings_access_unsupported_chrome_event_uses_generation_and_keeps_previous_page() {
    let mut manager = permission_test_manager();
    add_reputation_test_tab(&mut manager, 91, "https://previous.example/page");
    if let Some(tab) = manager.tabs.iter_mut().find(|tab| tab.id == 91) {
        tab.title = "Previous page".to_string();
    }
    seed_reputation_generation(&mut manager, 91, 31);

    manager
        .event_sender
        .send(BrowserEvent::ChromePageUnsupported {
            tab_id: 91,
            url: "chrome://settings/".to_string(),
            generation: 30,
        })
        .expect("send stale unsupported event");
    manager.pump_events();
    assert!(
        manager.interstitial_by_tab.get(&91).is_none(),
        "stale generation event must be ignored"
    );

    manager
        .event_sender
        .send(BrowserEvent::ChromePageUnsupported {
            tab_id: 91,
            url: "chrome://extensions/".to_string(),
            generation: 31,
        })
        .expect("send unsupported event");
    assert!(manager.pump_events());
    let interstitial = manager
        .interstitial_by_tab
        .get(&91)
        .expect("unsupported interstitial");
    assert_eq!(interstitial.kind, InterstitialKind::UnsupportedChromePage);
    assert_eq!(interstitial.url, "chrome://extensions/");
    assert!(interstitial.reason.contains("chrome://extensions/"));
    let tab = manager.tabs.iter().find(|tab| tab.id == 91).expect("tab");
    assert_eq!(tab.url, "https://previous.example/page");
    assert_eq!(tab.title, "Previous page");

    manager.handle_ui_action(UiAction::DismissInterstitial { tab_id: 91 });
    assert!(manager.interstitial_by_tab.get(&91).is_none());
    let restored = manager.tabs.iter().find(|tab| tab.id == 91).expect("tab");
    assert_eq!(restored.url, "https://previous.example/page");
    assert_eq!(restored.title, "Previous page");
}

#[test]
fn settings_access_supported_chrome_load_failure_shows_explanation_and_clears_retries() {
    let mut manager = permission_test_manager();
    add_reputation_test_tab(&mut manager, 90, "https://previous.example/page");
    if let Some(tab) = manager.tabs.iter_mut().find(|tab| tab.id == 90) {
        tab.title = "Previous page".to_string();
    }
    manager.handle_ui_action(UiAction::Navigate {
        tab_id: 90,
        url: "chrome://gpu/".to_string(),
    });
    assert!(manager.interstitial_by_tab.get(&90).is_none());
    seed_reputation_generation(&mut manager, 90, 32);
    manager.pending_navigation_checks.insert(
        90,
        super::PendingNavigationCheck {
            target_url: "chrome://gpu/".to_string(),
            deadline: Instant::now() + Duration::from_secs(1),
            attempt: 1,
        },
    );

    manager
        .event_sender
        .send(BrowserEvent::ChromePageLoadFailed {
            tab_id: 90,
            url: "chrome://gpu/".to_string(),
            generation: 31,
            error_text: "stale".to_string(),
        })
        .expect("send stale load failure");
    manager.pump_events();
    assert!(manager.interstitial_by_tab.get(&90).is_none());
    assert!(manager.pending_navigation_checks.contains_key(&90));

    manager
        .event_sender
        .send(BrowserEvent::ChromePageLoadFailed {
            tab_id: 90,
            url: "chrome://gpu/".to_string(),
            generation: 32,
            error_text: "ERR_FAILED".to_string(),
        })
        .expect("send load failure");
    assert!(manager.pump_events());
    let interstitial = manager
        .interstitial_by_tab
        .get(&90)
        .expect("load failure interstitial");
    assert_eq!(interstitial.kind, InterstitialKind::ChromePageLoadFailed);
    assert_eq!(interstitial.url, "chrome://gpu/");
    assert!(interstitial.reason.contains("chrome://gpu/"));
    assert!(interstitial.reason.contains("ERR_FAILED"));
    assert!(
        !manager.pending_navigation_checks.contains_key(&90),
        "load failure must clear pending navigation retries"
    );

    manager.handle_ui_action(UiAction::DismissInterstitial { tab_id: 90 });
    assert!(manager.interstitial_by_tab.get(&90).is_none());
    let restored = manager.tabs.iter().find(|tab| tab.id == 90).expect("tab");
    assert_eq!(restored.url, "https://previous.example/page");
    assert_eq!(restored.title, "Previous page");
}

#[test]
fn settings_access_chrome_load_failure_ignores_superseded_navigation() {
    let mut manager = permission_test_manager();
    add_reputation_test_tab(&mut manager, 94, "https://previous.example/page");
    manager.handle_ui_action(UiAction::Navigate {
        tab_id: 94,
        url: "chrome://gpu/".to_string(),
    });
    manager.handle_ui_action(UiAction::Navigate {
        tab_id: 94,
        url: "chrome://version/".to_string(),
    });
    let tab = manager.tabs.iter().find(|tab| tab.id == 94).expect("tab");
    assert_eq!(tab.url, "chrome://version/");
    seed_reputation_generation(&mut manager, 94, 34);

    manager
        .event_sender
        .send(BrowserEvent::ChromePageLoadFailed {
            tab_id: 94,
            url: "chrome://gpu/".to_string(),
            generation: 34,
            error_text: "ERR_FAILED".to_string(),
        })
        .expect("send superseded failure");
    manager.pump_events();
    assert!(
        manager.interstitial_by_tab.get(&94).is_none(),
        "a failure from an earlier chrome page must not cover the newer page"
    );

    manager
        .event_sender
        .send(BrowserEvent::ChromePageLoadFailed {
            tab_id: 94,
            url: "chrome://version/".to_string(),
            generation: 34,
            error_text: "ERR_FAILED".to_string(),
        })
        .expect("send current failure");
    assert!(manager.pump_events());
    assert_eq!(
        manager
            .interstitial_by_tab
            .get(&94)
            .map(|state| state.url.as_str()),
        Some("chrome://version/")
    );
}

#[test]
fn settings_access_chrome_history_and_title_updates_are_suppressed() {
    let (mut manager, mut db_rx, tab_id) = test_manager_with_storage();
    manager.pending_browser_spawns.clear();
    manager.pending_navigation_checks.clear();
    let _ = drain_db_commands(&mut db_rx);

    manager.handle_browser_event(BrowserEvent::AddressChange {
        tab_id,
        url: "chrome://gpu/".to_string(),
        sequence: 0,
    });
    manager.handle_browser_event(BrowserEvent::TitleChange {
        tab_id,
        title: "GPU status".to_string(),
        sequence: 0,
    });
    assert!(
        manager.pending_history_titles.is_empty(),
        "chrome:// title updates must not queue history writes"
    );
    manager.flush_pending_history_titles();
    let commands = drain_db_commands(&mut db_rx);
    assert!(
        commands.iter().all(|command| !matches!(
            command,
            DbCommand::RecordVisit { url, .. } if url.starts_with("chrome://")
        )),
        "chrome:// pages must not record history: {commands:?}"
    );
    assert!(
        commands.iter().all(|command| !matches!(
            command,
            DbCommand::UpdateHistoryTitle { url, .. } if url.starts_with("chrome://")
        )),
        "chrome:// titles must not update history: {commands:?}"
    );
    let tab = manager
        .tabs
        .iter()
        .find(|tab| tab.id == tab_id)
        .expect("tab");
    assert_eq!(tab.url, "chrome://gpu/");
    assert_eq!(tab.title, "GPU status");

    // Normal web navigation still records history and title updates.
    manager.handle_browser_event(BrowserEvent::AddressChange {
        tab_id,
        url: "https://after-chrome.example/page".to_string(),
        sequence: 0,
    });
    manager.handle_browser_event(BrowserEvent::TitleChange {
        tab_id,
        title: "After Chrome".to_string(),
        sequence: 0,
    });
    manager.flush_pending_history_titles();
    let commands = drain_db_commands(&mut db_rx);
    assert!(commands.iter().any(|command| matches!(
        command,
        DbCommand::RecordVisit { url, .. } if url == "https://after-chrome.example/page"
    )));
    assert!(commands.iter().any(|command| matches!(
        command,
        DbCommand::UpdateHistoryTitle { url, title }
            if url == "https://after-chrome.example/page" && title == "After Chrome"
    )));
}

#[test]
fn settings_access_private_supported_chrome_page_stays_memory_only() {
    let (mut manager, mut db_rx, _normal_tab_id) = test_manager_with_storage();
    manager.new_private_window();
    let private_id = private_tab_id(&manager);
    manager.pending_browser_spawns.clear();
    let _ = drain_db_commands(&mut db_rx);

    manager.handle_browser_event(BrowserEvent::AddressChange {
        tab_id: private_id,
        url: "chrome://gpu/".to_string(),
        sequence: 0,
    });
    manager.handle_browser_event(BrowserEvent::TitleChange {
        tab_id: private_id,
        title: "Private GPU".to_string(),
        sequence: 0,
    });
    manager.flush_pending_history_titles();
    manager.session_sync_pending = true;
    manager.sync_session();

    let commands = drain_db_commands(&mut db_rx);
    assert!(
        commands.iter().all(|command| !matches!(
            command,
            DbCommand::RecordVisit { .. } | DbCommand::UpdateHistoryTitle { .. }
        )),
        "private chrome:// pages must not write history: {commands:?}"
    );
    assert_public_snapshots(&commands);
    let private_tab = manager
        .tabs
        .iter()
        .find(|tab| tab.id == private_id)
        .expect("private tab");
    assert_eq!(private_tab.url, "chrome://gpu/");
    assert_eq!(private_tab.title, "Private GPU");
    assert!(manager
        .session_snapshots()
        .iter()
        .all(|snapshot| snapshot.url != "chrome://gpu/"));

    // Unsupported pages are explained natively in private spaces too.
    manager.handle_ui_action(UiAction::Navigate {
        tab_id: private_id,
        url: "chrome://settings".to_string(),
    });
    let interstitial = manager
        .interstitial_by_tab
        .get(&private_id)
        .expect("private unsupported explanation");
    assert_eq!(interstitial.kind, InterstitialKind::UnsupportedChromePage);
    assert!(interstitial.reason.contains("chrome://settings"));
    assert!(!manager
        .pending_browser_spawns
        .iter()
        .any(|(id, _, _)| *id == private_id));
    let commands = drain_db_commands(&mut db_rx);
    assert!(commands.iter().all(|command| !matches!(
        command,
        DbCommand::RecordVisit { .. } | DbCommand::UpdateHistoryTitle { .. }
    )));
    assert_public_snapshots(&commands);
}

#[test]
fn settings_access_chrome_restore_accepts_supported_and_rejects_unsupported() {
    assert_eq!(
        TabManager::sanitize_restored_url("chrome://gpu/"),
        "chrome://gpu/"
    );
    assert_eq!(
        TabManager::sanitize_restored_url("chrome://version"),
        "chrome://version"
    );
    assert_eq!(
        TabManager::sanitize_restored_url("chrome://net-internals/#events"),
        "chrome://net-internals/#events"
    );
    assert_eq!(
        TabManager::sanitize_restored_url("chrome://settings"),
        crate::config::DEFAULT_HOME_URL
    );
    assert_eq!(
        TabManager::sanitize_restored_url("chrome://extensions/"),
        crate::config::DEFAULT_HOME_URL
    );

    let mut manager = permission_test_manager();
    manager.restore_session(vec![SessionTabSnapshot {
        workspace_id: Workspace::DEFAULT_ID,
        url: "chrome://gpu/".to_string(),
        title: "GPU".to_string(),
        is_active: true,
        is_hibernated: true,
        is_pinned: false,
    }]);
    let tab = manager.tabs.first().expect("restored tab");
    assert_eq!(tab.url, "chrome://gpu/");
    assert!(
        manager
            .pending_browser_spawns
            .iter()
            .any(|(id, url, _)| *id == tab.id && url == "chrome://gpu/"),
        "supported chrome restore should spawn through the CEF path"
    );
    assert!(manager.interstitial_by_tab.is_empty());
}

#[test]
fn settings_access_focus_and_drain_intercept_unsupported_chrome_without_spawn() {
    let mut manager = permission_test_manager();
    let active_id = manager.create_tab(Some("chrome://settings".to_string()), true);
    assert!(
        manager.pending_browser_spawns.is_empty(),
        "focus_tab must intercept unsupported chrome before queueing a spawn"
    );
    assert_eq!(
        manager
            .interstitial_by_tab
            .get(&active_id)
            .map(|state| state.kind),
        Some(InterstitialKind::UnsupportedChromePage)
    );

    let background_id = manager.create_background_tab("chrome://extensions/".to_string());
    assert!(manager
        .pending_browser_spawns
        .iter()
        .any(|(id, _, _)| *id == background_id));
    assert!(manager.drain_browser_spawns());
    assert!(
        manager.pending_browser_spawns.is_empty(),
        "drain_browser_spawns must not spawn unsupported chrome:// URLs"
    );
    assert!(!manager
        .pending_navigation_checks
        .contains_key(&background_id));
    let interstitial = manager
        .interstitial_by_tab
        .get(&background_id)
        .expect("background unsupported explanation");
    assert_eq!(interstitial.kind, InterstitialKind::UnsupportedChromePage);
    assert_eq!(interstitial.url, "chrome://extensions/");

    manager.focus_tab(background_id);
    assert_eq!(manager.active_tab_id, Some(background_id));
    assert!(manager.pending_browser_spawns.is_empty());
    assert!(manager.interstitial_by_tab.contains_key(&background_id));
}

#[test]
fn settings_access_supported_chrome_ui_navigation_uses_cef_spawn_path() {
    let mut manager = permission_test_manager();
    let tab_id = manager.create_tab(Some("https://start.example/".to_string()), true);
    manager.pending_browser_spawns.clear();
    manager.pending_navigation_checks.clear();

    manager.handle_ui_action(UiAction::Navigate {
        tab_id,
        url: "chrome://gpu/".to_string(),
    });

    assert!(manager.interstitial_by_tab.get(&tab_id).is_none());
    let tab = manager
        .tabs
        .iter()
        .find(|tab| tab.id == tab_id)
        .expect("tab");
    assert_eq!(tab.url, "chrome://gpu/");
    assert!(manager
        .pending_browser_spawns
        .iter()
        .any(|(id, url, _)| *id == tab_id && url == "chrome://gpu/"));
}

#[test]
fn settings_access_unsupported_chrome_popup_routes_to_explanation_tab() {
    let mut manager = permission_test_manager();
    let source_id = manager.create_tab(Some("https://example.com/".to_string()), true);
    manager.pending_browser_spawns.clear();
    manager.pending_navigation_checks.clear();

    manager.handle_browser_event(BrowserEvent::OpenUrlFromTab {
        tab_id: source_id,
        url: "chrome://settings".to_string(),
        background: false,
    });
    let foreground_id = manager
        .tabs
        .iter()
        .find(|tab| tab.id != source_id && tab.url == "chrome://settings")
        .map(|tab| tab.id)
        .expect("foreground explanation tab");
    assert_eq!(manager.active_tab_id, Some(foreground_id));
    assert_eq!(
        manager
            .interstitial_by_tab
            .get(&foreground_id)
            .map(|state| state.kind),
        Some(InterstitialKind::UnsupportedChromePage)
    );
    assert!(!manager
        .pending_browser_spawns
        .iter()
        .any(|(id, _, _)| *id == foreground_id));

    let before = manager.tabs.len();
    manager.handle_browser_event(BrowserEvent::OpenUrlFromTab {
        tab_id: source_id,
        url: "chrome://extensions/".to_string(),
        background: true,
    });
    assert_eq!(manager.tabs.len(), before + 1);
    let background_id = manager
        .tabs
        .iter()
        .find(|tab| tab.url == "chrome://extensions/")
        .map(|tab| tab.id)
        .expect("background explanation tab");
    assert_eq!(
        manager
            .tabs
            .iter()
            .find(|tab| tab.id == background_id)
            .map(|tab| tab.workspace_id),
        Some(Workspace::DEFAULT_ID)
    );
    assert!(manager
        .pending_browser_spawns
        .iter()
        .any(|(id, _, _)| *id == background_id));
    assert!(manager.drain_browser_spawns());
    assert!(!manager
        .pending_browser_spawns
        .iter()
        .any(|(id, _, _)| *id == background_id));
    assert_eq!(
        manager
            .interstitial_by_tab
            .get(&background_id)
            .map(|state| state.kind),
        Some(InterstitialKind::UnsupportedChromePage)
    );
}

#[test]
fn settings_access_banking_chrome_navigation_uses_banking_gate_not_explanation() {
    let mut manager = bank_test_manager(test_workspace_cache_root());
    let tab_id = add_bank_test_tab(&mut manager);
    manager.pending_browser_spawns.clear();
    if let Some(tab) = manager.tabs.iter_mut().find(|tab| tab.id == tab_id) {
        tab.url = "https://bank.example/account".to_string();
        tab.title = "Bank".to_string();
    }

    manager.handle_ui_action(UiAction::Navigate {
        tab_id,
        url: "chrome://settings".to_string(),
    });
    assert!(
        manager.interstitial_by_tab.get(&tab_id).is_none(),
        "Banking navigation must not use the chrome explanation intercept"
    );
    assert_eq!(
        manager
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .map(|tab| tab.url.as_str()),
        Some("https://bank.example/account"),
        "Banking chrome navigation must not mutate the tab URL"
    );
    assert!(
        !manager
            .pending_browser_spawns
            .iter()
            .any(|(id, _, _)| *id == tab_id),
        "Banking chrome navigation must fail closed before spawning"
    );
    assert!(
        manager
            .bank_toasts
            .iter()
            .any(|(_, _, message)| { message.contains("unapproved scheme") }),
        "Banking chrome navigation must queue the existing unapproved-scheme toast: {:?}",
        manager.bank_toasts
    );

    let before_tabs = manager.tabs.len();
    manager.handle_browser_event(BrowserEvent::OpenUrlFromTab {
        tab_id,
        url: "chrome://gpu/".to_string(),
        background: false,
    });
    assert_eq!(
        manager.tabs.len(),
        before_tabs,
        "Banking OpenUrlFromTab chrome defense must ignore the popup"
    );
    assert!(manager.interstitial_by_tab.get(&tab_id).is_none());

    manager.tab_browser_generations.insert(tab_id, 77);
    manager.tab_active_spawn_generation.remove(&tab_id);
    manager
        .event_sender
        .send(BrowserEvent::ChromePageUnsupported {
            tab_id,
            url: "chrome://settings".to_string(),
            generation: 77,
        })
        .expect("send bank unsupported event");
    manager
        .event_sender
        .send(BrowserEvent::ChromePageLoadFailed {
            tab_id,
            url: "chrome://gpu/".to_string(),
            generation: 77,
            error_text: "ERR_FAILED".to_string(),
        })
        .expect("send bank load failure");
    manager.pump_events();
    assert!(
        manager.interstitial_by_tab.get(&tab_id).is_none(),
        "Banking tabs must ignore chrome explanation events"
    );

    if let Some(tab) = manager.tabs.iter_mut().find(|tab| tab.id == tab_id) {
        tab.url = "chrome://settings".to_string();
        tab.state = TabState::Hibernated;
    }
    manager.active_tab_id = None;
    manager.focus_tab(tab_id);
    assert!(
        manager.interstitial_by_tab.get(&tab_id).is_none(),
        "Banking focus must not show the chrome explanation"
    );

    // Non-Banking navigation keeps the chrome explanation behavior.
    let mut normal = permission_test_manager();
    add_reputation_test_tab(&mut normal, 5, "https://previous.example/");
    normal.pending_browser_spawns.clear();
    normal.handle_ui_action(UiAction::Navigate {
        tab_id: 5,
        url: "chrome://settings".to_string(),
    });
    assert_eq!(
        normal.interstitial_by_tab.get(&5).map(|state| state.kind),
        Some(InterstitialKind::UnsupportedChromePage)
    );
}

#[test]
fn settings_access_session_snapshots_exclude_unsupported_chrome_urls() {
    let (mut manager, _db_rx, _normal_tab_id) = test_manager_with_storage();
    manager.pending_browser_spawns.clear();
    add_reputation_test_tab(&mut manager, 96, "chrome://settings");
    add_reputation_test_tab(&mut manager, 97, "chrome://gpu/");
    let snapshots = manager.session_snapshots();
    assert!(
        snapshots
            .iter()
            .all(|snapshot| snapshot.url != "chrome://settings"),
        "unsupported chrome URLs must not persist in session snapshots"
    );
    assert!(snapshots
        .iter()
        .any(|snapshot| snapshot.url == "chrome://gpu/"));
}

#[test]
fn settings_access_unsupported_dismissal_without_browser_navigates_and_preserves_title() {
    let (mut manager, mut db_rx, tab_id) = test_manager_with_storage();
    manager.pending_browser_spawns.clear();
    manager.pending_navigation_checks.clear();
    if let Some(tab) = manager.tabs.iter_mut().find(|tab| tab.id == tab_id) {
        tab.url = "https://previous.example/page".to_string();
        tab.title = "Previous page".to_string();
    }
    let _ = drain_db_commands(&mut db_rx);

    manager.handle_ui_action(UiAction::Navigate {
        tab_id,
        url: "chrome://settings".to_string(),
    });
    assert!(manager.interstitial_by_tab.contains_key(&tab_id));
    manager.handle_ui_action(UiAction::DismissInterstitial { tab_id });
    assert!(manager.interstitial_by_tab.get(&tab_id).is_none());
    let tab = manager
        .tabs
        .iter()
        .find(|tab| tab.id == tab_id)
        .expect("tab");
    assert_eq!(tab.url, "https://previous.example/page");
    assert_eq!(tab.title, "Previous page");
    assert!(
        manager
            .pending_browser_spawns
            .iter()
            .any(|(id, url, _)| *id == tab_id && url == "https://previous.example/page"),
        "dismissing without a live browser must navigate/recreate the previous page"
    );
    let commands = drain_db_commands(&mut db_rx);
    assert!(
        commands.iter().all(|command| !matches!(
            command,
            DbCommand::RecordVisit { .. } | DbCommand::UpdateHistoryTitle { .. }
        )),
        "dismissal navigation must not commit a visit without an AddressChange: {commands:?}"
    );

    let new_id = manager.create_tab(Some("chrome://settings".to_string()), true);
    manager.pending_browser_spawns.clear();
    let new_tab = manager
        .tabs
        .iter()
        .find(|tab| tab.id == new_id)
        .expect("new tab");
    assert_eq!(new_tab.title, "New Tab");
    assert!(manager.interstitial_by_tab.contains_key(&new_id));
    manager.handle_ui_action(UiAction::DismissInterstitial { tab_id: new_id });
    let dismissed = manager
        .tabs
        .iter()
        .find(|tab| tab.id == new_id)
        .expect("new tab");
    assert_eq!(dismissed.url, manager.home_url);
    assert_eq!(
        dismissed.title, "New Tab",
        "no-return chrome dismissal must preserve the tab title"
    );
    assert!(manager
        .pending_browser_spawns
        .iter()
        .any(|(id, url, _)| *id == new_id && url == &manager.home_url));
}

#[test]
fn settings_access_in_page_supported_chrome_load_failure_restores_previous_page() {
    let mut manager = permission_test_manager();
    add_reputation_test_tab(&mut manager, 96, "https://previous.example/page");
    if let Some(tab) = manager.tabs.iter_mut().find(|tab| tab.id == 96) {
        tab.title = "Previous page".to_string();
    }
    seed_reputation_generation(&mut manager, 96, 40);
    manager.pending_browser_spawns.clear();

    manager.handle_browser_event(BrowserEvent::ChromePageNavigationStarted {
        tab_id: 96,
        url: "chrome://gpu/".to_string(),
        generation: 40,
    });
    assert!(manager.pending_chrome_navigations.contains_key(&96));
    manager
        .event_sender
        .send(BrowserEvent::ChromePageLoadFailed {
            tab_id: 96,
            url: "chrome://gpu".to_string(),
            generation: 40,
            error_text: "ERR_FAILED".to_string(),
        })
        .expect("send in-page load failure");
    assert!(manager.pump_events());
    let interstitial = manager
        .interstitial_by_tab
        .get(&96)
        .expect("in-page load failure explanation");
    assert_eq!(interstitial.kind, InterstitialKind::ChromePageLoadFailed);
    assert_eq!(
        interstitial.url, "chrome://gpu/",
        "load-failure copy must use the tracked pending requested URL"
    );
    let tab = manager.tabs.iter().find(|tab| tab.id == 96).expect("tab");
    assert_eq!(tab.url, "https://previous.example/page");

    manager.handle_ui_action(UiAction::DismissInterstitial { tab_id: 96 });
    assert!(manager.interstitial_by_tab.get(&96).is_none());
    let restored = manager.tabs.iter().find(|tab| tab.id == 96).expect("tab");
    assert_eq!(restored.url, "https://previous.example/page");
    assert_eq!(restored.title, "Previous page");
    assert!(
        manager
            .pending_browser_spawns
            .iter()
            .any(|(id, url, _)| *id == 96 && url == "https://previous.example/page"),
        "ChromePageLoadFailed dismissal must navigate/reload even without a live browser"
    );
}

#[test]
fn settings_access_same_host_different_path_chrome_failure_is_ignored() {
    let mut manager = permission_test_manager();
    add_reputation_test_tab(&mut manager, 97, "https://previous.example/page");
    seed_reputation_generation(&mut manager, 97, 41);
    manager.pending_browser_spawns.clear();

    manager.handle_browser_event(BrowserEvent::ChromePageNavigationStarted {
        tab_id: 97,
        url: "chrome://gpu/path-a".to_string(),
        generation: 41,
    });
    manager.handle_browser_event(BrowserEvent::ChromePageNavigationStarted {
        tab_id: 97,
        url: "chrome://gpu/path-b".to_string(),
        generation: 41,
    });
    manager
        .event_sender
        .send(BrowserEvent::ChromePageLoadFailed {
            tab_id: 97,
            url: "chrome://gpu/path-a".to_string(),
            generation: 41,
            error_text: "ERR_FAILED".to_string(),
        })
        .expect("send stale same-host failure");
    manager.pump_events();
    assert!(
        manager.interstitial_by_tab.get(&97).is_none(),
        "same-host different-path superseded failure must be ignored"
    );

    manager
        .event_sender
        .send(BrowserEvent::ChromePageLoadFailed {
            tab_id: 97,
            url: "chrome://gpu/path-b".to_string(),
            generation: 41,
            error_text: "ERR_FAILED".to_string(),
        })
        .expect("send current same-host failure");
    assert!(manager.pump_events());
    assert_eq!(
        manager
            .interstitial_by_tab
            .get(&97)
            .map(|state| state.url.as_str()),
        Some("chrome://gpu/path-b")
    );
}

#[test]
fn settings_access_pending_chrome_navigation_clears_on_lifecycle() {
    let mut manager = permission_test_manager();
    let tab_id = manager.create_tab(Some("https://example.com/".to_string()), true);
    manager.pending_browser_spawns.clear();
    manager.record_pending_chrome_navigation(tab_id, "chrome://gpu/", Some(5));
    assert!(manager.pending_chrome_navigations.contains_key(&tab_id));
    assert!(manager.pending_navigation_returns.contains_key(&tab_id));

    manager.handle_browser_event(BrowserEvent::AddressChange {
        tab_id,
        url: "about:blank".to_string(),
        sequence: 0,
    });
    assert!(
        manager.pending_chrome_navigations.contains_key(&tab_id),
        "stale blank AddressChange must keep the pending chrome target"
    );
    assert!(manager.pending_navigation_returns.contains_key(&tab_id));

    manager.handle_browser_event(BrowserEvent::AddressChange {
        tab_id,
        url: "chrome://gpu/".to_string(),
        sequence: 0,
    });
    assert!(!manager.pending_chrome_navigations.contains_key(&tab_id));
    assert!(!manager.pending_navigation_returns.contains_key(&tab_id));

    if let Some(tab) = manager.tabs.iter_mut().find(|tab| tab.id == tab_id) {
        tab.url = "https://current.example/page".to_string();
    }
    manager.record_pending_chrome_navigation(tab_id, "chrome://gpu/", Some(5));
    assert!(manager.pending_navigation_returns.contains_key(&tab_id));
    manager.handle_ui_action(UiAction::Navigate {
        tab_id,
        url: "https://next.example/page".to_string(),
    });
    assert!(
        !manager.pending_chrome_navigations.contains_key(&tab_id),
        "non-chrome Navigate must clear the pending chrome target"
    );

    for action in [
        UiAction::Reload {
            tab_id,
            ignore_cache: false,
        },
        UiAction::Stop { tab_id },
        UiAction::GoBack { tab_id },
        UiAction::GoForward { tab_id },
    ] {
        if let Some(tab) = manager.tabs.iter_mut().find(|tab| tab.id == tab_id) {
            tab.url = "https://current.example/page".to_string();
        }
        manager.record_pending_chrome_navigation(tab_id, "chrome://gpu/", Some(5));
        assert!(manager.pending_navigation_returns.contains_key(&tab_id));
        manager.handle_ui_action(action);
        assert!(
            !manager.pending_chrome_navigations.contains_key(&tab_id),
            "navigation action must clear the pending chrome target"
        );
        assert!(
            !manager.pending_navigation_returns.contains_key(&tab_id),
            "navigation action must clear the associated pending return target"
        );
    }

    if let Some(tab) = manager.tabs.iter_mut().find(|tab| tab.id == tab_id) {
        tab.url = "https://current.example/page".to_string();
    }
    manager.record_pending_chrome_navigation(tab_id, "chrome://gpu/", Some(5));
    manager.active_tab_id = None;
    if let Some(tab) = manager.tabs.iter_mut().find(|tab| tab.id == tab_id) {
        tab.state = TabState::Background {
            since: Instant::now(),
        };
    }
    assert!(manager.hibernate_tab(tab_id));
    assert!(!manager.pending_chrome_navigations.contains_key(&tab_id));

    if let Some(tab) = manager.tabs.iter_mut().find(|tab| tab.id == tab_id) {
        tab.url = "https://current.example/page".to_string();
    }
    manager.record_pending_chrome_navigation(tab_id, "chrome://gpu/", Some(5));
    let mut isolated = Workspace::default_workspace();
    isolated.id = 2;
    isolated.name = "Isolated".to_string();
    isolated.is_default = false;
    isolated.is_active = false;
    manager.workspaces.push(isolated);
    manager
        .workspace_storage_overrides
        .insert(2, WorkspaceStorageMode::Isolated);
    manager
        .tab_context_buckets
        .insert(tab_id, ContextBucket::Shared);
    manager.move_tab_to_workspace(tab_id, 2);
    assert!(!manager.pending_chrome_navigations.contains_key(&tab_id));

    if let Some(tab) = manager.tabs.iter_mut().find(|tab| tab.id == tab_id) {
        tab.url = "https://current.example/page".to_string();
    }
    manager.record_pending_chrome_navigation(tab_id, "chrome://gpu/", Some(5));
    manager.close_all_browsers();
    assert!(manager.pending_chrome_navigations.is_empty());
}

#[test]
fn settings_access_chrome_events_use_installed_generation_branch() {
    let mut manager = permission_test_manager();
    add_reputation_test_tab(&mut manager, 98, "https://previous.example/page");
    manager.tab_browser_generations.insert(98, 55);
    manager.tab_active_spawn_generation.remove(&98);

    manager
        .event_sender
        .send(BrowserEvent::ChromePageUnsupported {
            tab_id: 98,
            url: "chrome://settings".to_string(),
            generation: 54,
        })
        .expect("send mismatched installed generation");
    manager.pump_events();
    assert!(manager.interstitial_by_tab.get(&98).is_none());

    manager
        .event_sender
        .send(BrowserEvent::ChromePageUnsupported {
            tab_id: 98,
            url: "chrome://settings".to_string(),
            generation: 55,
        })
        .expect("send matching installed generation");
    assert!(manager.pump_events());
    assert_eq!(
        manager.interstitial_by_tab.get(&98).map(|state| state.kind),
        Some(InterstitialKind::UnsupportedChromePage)
    );

    manager.interstitial_by_tab.remove(&98);
    if let Some(tab) = manager.tabs.iter_mut().find(|tab| tab.id == 98) {
        tab.url = "chrome://gpu/".to_string();
    }
    manager
        .event_sender
        .send(BrowserEvent::ChromePageLoadFailed {
            tab_id: 98,
            url: "chrome://gpu/".to_string(),
            generation: 54,
            error_text: "stale".to_string(),
        })
        .expect("send mismatched load failure");
    manager.pump_events();
    assert!(manager.interstitial_by_tab.get(&98).is_none());

    manager
        .event_sender
        .send(BrowserEvent::ChromePageLoadFailed {
            tab_id: 98,
            url: "chrome://gpu/".to_string(),
            generation: 55,
            error_text: "ERR_FAILED".to_string(),
        })
        .expect("send matching load failure");
    assert!(manager.pump_events());
    assert_eq!(
        manager.interstitial_by_tab.get(&98).map(|state| state.kind),
        Some(InterstitialKind::ChromePageLoadFailed)
    );
}

#[test]
fn settings_access_chrome_interstitial_cancels_pending_reputation_for_tab() {
    let mut manager = permission_test_manager();
    add_reputation_test_tab(&mut manager, 99, "https://previous.example/page");
    seed_reputation_generation(&mut manager, 99, 60);
    let callback = crate::events::TestReputationCheckCallback::default();
    seed_pending_reputation_check(
        &mut manager,
        901,
        99,
        "https://slow.example/",
        60,
        Instant::now(),
        callback.clone(),
    );
    manager.handle_ui_action(UiAction::Navigate {
        tab_id: 99,
        url: "chrome://settings".to_string(),
    });
    assert_eq!(callback.calls(), 1);
    assert_eq!(callback.blocked_calls(), 1);
    assert!(manager.pending_reputation_checks.is_empty());

    add_reputation_test_tab(&mut manager, 100, "https://previous.example/page");
    seed_reputation_generation(&mut manager, 100, 61);
    let callback = crate::events::TestReputationCheckCallback::default();
    seed_pending_reputation_check(
        &mut manager,
        902,
        100,
        "https://slow.example/",
        61,
        Instant::now(),
        callback.clone(),
    );
    manager
        .event_sender
        .send(BrowserEvent::ChromePageUnsupported {
            tab_id: 100,
            url: "chrome://extensions/".to_string(),
            generation: 61,
        })
        .expect("send unsupported chrome event");
    manager.pump_events();
    assert_eq!(callback.calls(), 1);
    assert_eq!(callback.blocked_calls(), 1);
    assert!(manager.pending_reputation_checks.is_empty());
}

#[test]
fn settings_access_add_bookmark_accepts_supported_chrome_and_rejects_unsupported() {
    let (mut manager, mut db_rx, tab_id) = test_manager_with_storage();
    manager.pending_browser_spawns.clear();
    let _ = drain_db_commands(&mut db_rx);
    if let Some(tab) = manager.tabs.iter_mut().find(|tab| tab.id == tab_id) {
        tab.url = "chrome://gpu/".to_string();
        tab.title = "GPU".to_string();
    }
    manager.add_bookmark(tab_id);
    assert!(manager
        .bookmarks
        .iter()
        .any(|bookmark| bookmark.url == "chrome://gpu/"));
    let commands = drain_db_commands(&mut db_rx);
    assert!(commands.iter().any(|command| matches!(
        command,
        DbCommand::AddBookmark { url, .. } if url == "chrome://gpu/"
    )));

    if let Some(tab) = manager.tabs.iter_mut().find(|tab| tab.id == tab_id) {
        tab.url = "chrome://settings".to_string();
    }
    manager.add_bookmark(tab_id);
    assert!(!manager
        .bookmarks
        .iter()
        .any(|bookmark| bookmark.url == "chrome://settings"));
    let commands = drain_db_commands(&mut db_rx);
    assert!(commands.iter().all(|command| !matches!(
        command,
        DbCommand::AddBookmark { url, .. } if url == "chrome://settings"
    )));
}

#[test]
fn settings_access_malicious_dismissal_resets_blocked_title() {
    let (mut manager, _db_rx, tab_id) = test_manager_with_storage();
    manager.pending_browser_spawns.clear();
    if let Some(tab) = manager.tabs.iter_mut().find(|tab| tab.id == tab_id) {
        tab.url = "https://malware.fixture.test/landing".to_string();
        tab.title = "Blocked site".to_string();
    }
    manager.interstitial_by_tab.insert(
        tab_id,
        InterstitialState {
            tab_id,
            url: "https://malware.fixture.test/landing".to_string(),
            source: "Cached threat feed".to_string(),
            reason: "Matched local threat entry".to_string(),
            kind: InterstitialKind::MaliciousSite,
        },
    );
    manager.handle_ui_action(UiAction::DismissInterstitial { tab_id });
    assert!(manager.interstitial_by_tab.get(&tab_id).is_none());
    let tab = manager
        .tabs
        .iter()
        .find(|tab| tab.id == tab_id)
        .expect("tab");
    assert_eq!(tab.url, manager.home_url);
    assert_eq!(
        tab.title, "",
        "malicious no-return dismissal must not leave 'Blocked site' behind"
    );
}

#[test]
fn settings_access_chrome_trailing_slash_failure_uses_pending_url_and_skips_self_return() {
    let mut manager = permission_test_manager();
    add_reputation_test_tab(&mut manager, 101, "chrome://gpu");
    if let Some(tab) = manager.tabs.iter_mut().find(|tab| tab.id == 101) {
        tab.title = "GPU".to_string();
    }
    seed_reputation_generation(&mut manager, 101, 70);
    manager.pending_browser_spawns.clear();

    manager.handle_browser_event(BrowserEvent::ChromePageNavigationStarted {
        tab_id: 101,
        url: "chrome://gpu/".to_string(),
        generation: 70,
    });
    let pending = manager
        .pending_chrome_navigations
        .get(&101)
        .expect("pending chrome target");
    assert_eq!(pending.url, "chrome://gpu/");
    assert!(
        pending.return_target.is_none(),
        "trailing-slash equivalent page must not be stored as its own return target"
    );
    assert!(!manager.pending_navigation_returns.contains_key(&101));

    manager
        .event_sender
        .send(BrowserEvent::ChromePageLoadFailed {
            tab_id: 101,
            url: "chrome://gpu".to_string(),
            generation: 70,
            error_text: "ERR_FAILED".to_string(),
        })
        .expect("send trailing-slash load failure");
    assert!(manager.pump_events());
    let interstitial = manager
        .interstitial_by_tab
        .get(&101)
        .expect("trailing-slash failure explanation");
    assert_eq!(
        interstitial.url, "chrome://gpu/",
        "failure copy must use the tracked pending requested URL"
    );
    assert!(!manager.interstitial_return_targets.contains_key(&101));
}

#[test]
fn settings_access_chrome_navigation_started_generation_and_bank_checks() {
    let mut manager = permission_test_manager();
    add_reputation_test_tab(&mut manager, 102, "https://previous.example/page");
    manager.tab_browser_generations.insert(102, 55);
    manager.tab_active_spawn_generation.remove(&102);

    manager.handle_browser_event(BrowserEvent::ChromePageNavigationStarted {
        tab_id: 102,
        url: "chrome://gpu/".to_string(),
        generation: 54,
    });
    assert!(
        !manager.pending_chrome_navigations.contains_key(&102),
        "stale navigation-started generation must be ignored"
    );
    manager.handle_browser_event(BrowserEvent::ChromePageNavigationStarted {
        tab_id: 102,
        url: "chrome://gpu/".to_string(),
        generation: 55,
    });
    assert_eq!(
        manager
            .pending_chrome_navigations
            .get(&102)
            .map(|pending| (pending.url.as_str(), pending.generation)),
        Some(("chrome://gpu/", Some(55)))
    );

    let mut bank_manager = bank_test_manager(test_workspace_cache_root());
    let bank_id = add_bank_test_tab(&mut bank_manager);
    bank_manager.tab_browser_generations.insert(bank_id, 77);
    bank_manager.tab_active_spawn_generation.remove(&bank_id);
    bank_manager.handle_browser_event(BrowserEvent::ChromePageNavigationStarted {
        tab_id: bank_id,
        url: "chrome://gpu/".to_string(),
        generation: 77,
    });
    assert!(
        !bank_manager
            .pending_chrome_navigations
            .contains_key(&bank_id),
        "Banking tabs must ignore ChromePageNavigationStarted"
    );
}

#[test]
fn settings_access_chrome_interstitial_and_pending_urls_are_bounded() {
    let max_chars = crate::browser::chrome_pages::MAX_CHROME_URL_CHARS;
    let mut manager = permission_test_manager();
    add_reputation_test_tab(&mut manager, 103, "https://previous.example/page");
    seed_reputation_generation(&mut manager, 103, 80);
    let huge_unsupported = format!("chrome://settings/{}", "a".repeat(8000));
    manager.handle_browser_event(BrowserEvent::ChromePageUnsupported {
        tab_id: 103,
        url: huge_unsupported,
        generation: 80,
    });
    let interstitial = manager
        .interstitial_by_tab
        .get(&103)
        .expect("bounded unsupported interstitial");
    assert_eq!(interstitial.url.chars().count(), max_chars);
    assert!(interstitial.url.starts_with("chrome://settings/"));

    add_reputation_test_tab(&mut manager, 104, "https://previous.example/page");
    seed_reputation_generation(&mut manager, 104, 81);
    let huge_supported = format!("chrome://gpu/{}", "b".repeat(8000));
    manager.handle_browser_event(BrowserEvent::ChromePageNavigationStarted {
        tab_id: 104,
        url: huge_supported,
        generation: 81,
    });
    let pending = manager
        .pending_chrome_navigations
        .get(&104)
        .expect("bounded pending chrome target");
    assert_eq!(pending.url.chars().count(), max_chars);
    assert!(pending.url.starts_with("chrome://gpu/"));
}

#[test]
fn settings_access_restore_accepts_uppercase_view_source() {
    assert_eq!(
        TabManager::sanitize_restored_url("VIEW-SOURCE:https://example.com/"),
        "VIEW-SOURCE:https://example.com/"
    );
    assert_eq!(
        TabManager::sanitize_restored_url("View-Source:http://example.com/path"),
        "View-Source:http://example.com/path"
    );
    assert_eq!(
        TabManager::sanitize_restored_url("VIEW-SOURCE:file:///tmp/page.html"),
        "VIEW-SOURCE:file:///tmp/page.html"
    );
    assert_eq!(
        TabManager::sanitize_restored_url("VIEW-SOURCE:javascript:alert(1)"),
        crate::config::DEFAULT_HOME_URL
    );
    assert_eq!(
        TabManager::sanitize_restored_url("view-source:chrome://settings"),
        crate::config::DEFAULT_HOME_URL
    );
}
