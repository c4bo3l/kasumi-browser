use super::{
    browser_close_applies_to_tab, browser_created_installs_captured_bucket,
    browser_created_should_install, browser_created_spawn_matches, browser_identity_matches,
    cef_window_bounds, closed_tab_from, consume_desktop_capture_authorization,
    fallback_favicon_url, idle_timeout_for_pressure, insertion_index, is_blank_navigation_url,
    is_critical_pressure, merge_print_defaults, needs_initial_navigation,
    next_navigation_retry_delay, normalize_banking_spawn_url, normalize_workspace_selection,
    pinned_insert_index, preferred_favicon_url, ram_pressure, record_media_permission,
    record_site_permission_decision, remembered_permission_decision, restore_insert_index,
    retarget_pending_http_target, should_hibernate_tab, should_sync_omnibox,
    take_pending_permission, BrowserSpawnMode, DesktopCaptureAuthorization, FindResultSnapshot,
    ParallelRuntime, ParallelSegment, PendingMediaPermission, Tab, TabManager, TabState,
};
use crate::browser::parallel_download::SegmentRange;
use crate::browser::workspace_context::{
    BankClearBackend, BankClearStep, ContextBucket, BANK_CLEAR_RETRY_BASE,
};
use crate::config::{
    BrowserPreferences, Workspace, WorkspaceColor, WorkspaceIcon, WorkspaceStartupBehavior,
    WorkspaceStorageMode, TAB_IDLE_TIMEOUT_NORMAL, TAB_IDLE_TIMEOUT_PRESSURE,
};
use crate::events::{
    BrowserEvent, BrowserEventSender, BrowserShortcut, DownloadEngine, DownloadInfo,
    DownloadNotificationKind, DownloadState, MediaAccessPermissions, MediaPermissionCallback,
    PrintOptions, PrintPaperSize, TestPermissionCallback, UiAction, WebNotification,
};
use crate::events::{FindSnippet, ParallelDownloadEvent};
use crate::storage::db::{BookmarkItem, DbCommand, HistoryItem, SessionTabSnapshot, StorageHandle};
use crate::storage::import::BrowserProfile;
use crate::ui::chrome::{ChromeState, PermissionPromptKind, ToastKind};
use crate::ui::platform_view::ContentRect;
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::mpsc::UnboundedReceiver;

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

fn test_workspace_cache_root() -> PathBuf {
    crate::config::create_private_temp_dir("kasumi-test-workspace-cache")
        .unwrap_or_else(|error| panic!("create workspace cache root: {error}"))
}

fn permission_test_manager() -> TabManager {
    let (tx, rx) = crossbeam_channel::unbounded();
    TabManager::new(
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
    )
}

fn add_permission_test_tab(manager: &mut TabManager, id: u64) {
    manager.tabs.push(Tab {
        id,
        workspace_id: Workspace::DEFAULT_ID,
        url: "https://chat.example/".to_string(),
        title: "Chat".to_string(),
        is_loading: false,
        can_go_back: false,
        can_go_forward: false,
        blocked_requests: 0,
        adblock_enabled: Arc::new(AtomicBool::new(true)),
        connection_security: crate::events::ConnectionSecurity::Unknown,
        pinned: false,
        state: TabState::Active,
        browser: None,
        favicon: None,
        devtools: super::TabDevTools::default(),
    });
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
fn workspace_rehome_resets_status_only_when_bucket_changes() {
    use crate::events::ConnectionSecurity;
    let mut manager = permission_test_manager();
    manager.workspaces.push(Workspace {
        id: 2,
        name: "Work".to_string(),
        icon: WorkspaceIcon::Code,
        color: WorkspaceColor::Green,
        storage_mode: Some(WorkspaceStorageMode::Isolated),
        is_default: false,
        is_active: false,
    });
    manager.workspaces.push(Workspace {
        id: 3,
        name: "Shared Work".to_string(),
        icon: WorkspaceIcon::Code,
        color: WorkspaceColor::Blue,
        storage_mode: Some(WorkspaceStorageMode::Shared),
        is_default: false,
        is_active: false,
    });
    manager
        .workspace_storage_overrides
        .insert(2, WorkspaceStorageMode::Isolated);
    manager
        .workspace_storage_overrides
        .insert(3, WorkspaceStorageMode::Shared);
    let https = ConnectionSecurity::Https {
        tls_version: crate::events::TlsVersion::Tls13,
        certificate_valid: true,
    };

    add_permission_test_tab(&mut manager, 1);
    manager.tabs[0].connection_security = https;
    manager.tab_browser_generations.insert(1, 4);
    manager.tab_context_buckets.insert(1, ContextBucket::Shared);
    manager.move_tab_to_workspace(1, 2);
    let rehomed = manager
        .tabs
        .iter()
        .find(|tab| tab.id == 1)
        .expect("rehomed tab");
    assert_eq!(rehomed.connection_security, ConnectionSecurity::Unknown);
    assert!(!manager.tab_browser_generations.contains_key(&1));
    manager
        .event_sender
        .send(BrowserEvent::ConnectionStatusChange {
            tab_id: 1,
            status: https,
            generation: 4,
            sequence: 0,
        })
        .expect("send stale after rehome");
    assert!(manager.pump_events());
    assert_eq!(
        manager
            .tabs
            .iter()
            .find(|tab| tab.id == 1)
            .map(|tab| tab.connection_security),
        Some(ConnectionSecurity::Unknown)
    );

    add_permission_test_tab(&mut manager, 2);
    manager
        .tabs
        .iter_mut()
        .find(|tab| tab.id == 2)
        .expect("tab 2")
        .connection_security = https;
    manager.tab_browser_generations.insert(2, 9);
    manager.tab_context_buckets.insert(2, ContextBucket::Shared);
    manager.move_tab_to_workspace(2, 3);
    assert_eq!(
        manager
            .tabs
            .iter()
            .find(|tab| tab.id == 2)
            .map(|tab| tab.connection_security),
        Some(https)
    );
    assert_eq!(manager.tab_browser_generations.get(&2), Some(&9));
    manager
        .event_sender
        .send(BrowserEvent::ConnectionStatusChange {
            tab_id: 2,
            status: ConnectionSecurity::Http,
            generation: 9,
            sequence: 0,
        })
        .expect("send live status after shared move");
    assert!(manager.pump_events());
    assert_eq!(
        manager
            .tabs
            .iter()
            .find(|tab| tab.id == 2)
            .map(|tab| tab.connection_security),
        Some(ConnectionSecurity::Http)
    );
}

#[test]
fn banking_https_upgrade_event_updates_banking_tab_url_only() {
    let mut manager = permission_test_manager();
    add_permission_test_tab(&mut manager, 9);
    if let Some(tab) = manager.tabs.iter_mut().find(|tab| tab.id == 9) {
        tab.workspace_id = Workspace::BANK_ID;
        tab.url = "http://bank.example/".to_string();
    }
    manager
        .event_sender
        .send(BrowserEvent::BankingHttpsUpgrade {
            tab_id: 9,
            url: "https://bank.example/".to_string(),
        })
        .expect("send upgrade");
    assert!(manager.pump_events());
    assert_eq!(
        manager
            .tabs
            .iter()
            .find(|tab| tab.id == 9)
            .map(|tab| tab.url.as_str()),
        Some("https://bank.example/")
    );

    add_permission_test_tab(&mut manager, 10);
    if let Some(tab) = manager.tabs.iter_mut().find(|tab| tab.id == 10) {
        tab.url = "http://normal.example/".to_string();
    }
    manager
        .event_sender
        .send(BrowserEvent::BankingHttpsUpgrade {
            tab_id: 10,
            url: "https://normal.example/".to_string(),
        })
        .expect("send upgrade");
    assert!(manager.pump_events());
    assert_eq!(
        manager
            .tabs
            .iter()
            .find(|tab| tab.id == 10)
            .map(|tab| tab.url.as_str()),
        Some("http://normal.example/")
    );
}

#[test]
fn banking_connection_blocked_event_queues_native_error_toast() {
    let mut manager = permission_test_manager();
    manager
        .event_sender
        .send(BrowserEvent::BankingConnectionBlocked {
            tab_id: 9,
            url: "https://bank.example/".to_string(),
            reason: "certificate error".to_string(),
        })
        .expect("send blocked");
    assert!(manager.pump_events());
    let toasts = manager.consume_bank_toasts();
    assert_eq!(toasts.len(), 1);
    assert_eq!(toasts[0].1, "Banking");
    assert_eq!(toasts[0].2, "certificate error");
}

fn send_banking_upgrade(manager: &mut TabManager, tab_id: u64, url: &str) {
    manager
        .event_sender
        .send(BrowserEvent::BankingHttpsUpgrade {
            tab_id,
            url: url.to_string(),
        })
        .expect("send Banking upgrade");
    manager.pump_events();
}

#[test]
fn banking_https_upgrade_caps_at_three_attempts_and_resets_on_https_commit() {
    let root = test_workspace_cache_root();
    let mut manager = bank_test_manager(root.clone());
    let tab_id = add_bank_test_tab(&mut manager);
    if let Some(tab) = manager.tabs.iter_mut().find(|tab| tab.id == tab_id) {
        tab.url = "http://bank.example/start".to_string();
        tab.state = TabState::Active;
    }

    for (index, url) in [
        "https://bank.example/one",
        "https://bank.example/two",
        "https://bank.example/three",
    ]
    .into_iter()
    .enumerate()
    {
        send_banking_upgrade(&mut manager, tab_id, url);
        assert_eq!(
            manager.banking_https_attempts.get(&tab_id),
            Some(&(index as u32 + 1))
        );
        assert_eq!(
            manager
                .tabs
                .iter()
                .find(|tab| tab.id == tab_id)
                .map(|tab| tab.url.as_str()),
            Some(url)
        );
    }
    assert_eq!(manager.pending_browser_spawns.len(), 1);
    assert_eq!(
        manager.pending_browser_spawns.front(),
        Some(&(
            tab_id,
            "https://bank.example/three".to_string(),
            BrowserSpawnMode::ActiveOnly
        ))
    );

    // Prepare an HTTP watchdog target that the fourth upgrade would retarget
    // if it were accepted; the cap must leave every piece of state unchanged.
    manager.pending_navigation_checks.insert(
        tab_id,
        super::PendingNavigationCheck {
            target_url: "http://bank.example/four".to_string(),
            deadline: Instant::now() + Duration::from_secs(60),
            attempt: 0,
        },
    );
    send_banking_upgrade(&mut manager, tab_id, "https://bank.example/four");
    assert_eq!(manager.banking_https_attempts.get(&tab_id), Some(&3));
    assert_eq!(
        manager
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .map(|tab| tab.url.as_str()),
        Some("https://bank.example/three")
    );
    assert_eq!(
        manager
            .pending_navigation_checks
            .get(&tab_id)
            .map(|check| check.target_url.as_str()),
        Some("http://bank.example/four")
    );
    assert_eq!(
        manager.pending_browser_spawns.front(),
        Some(&(
            tab_id,
            "https://bank.example/three".to_string(),
            BrowserSpawnMode::ActiveOnly
        ))
    );
    let toasts = manager.consume_bank_toasts();
    assert_eq!(toasts.len(), 1);
    assert_eq!(toasts[0].0, ToastKind::Error);
    assert_eq!(toasts[0].1, "Banking");
    assert!(
        toasts[0].2.contains("3 attempts"),
        "cap toast should explain the limit: {:?}",
        toasts[0].2
    );

    manager
        .event_sender
        .send(BrowserEvent::AddressChange {
            tab_id,
            url: "https://bank.example/committed".to_string(),
            sequence: 0,
        })
        .expect("send HTTPS commit");
    manager.pump_events();
    assert!(!manager.banking_https_attempts.contains_key(&tab_id));
    assert_eq!(
        manager
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .map(|tab| tab.url.as_str()),
        Some("https://bank.example/committed")
    );
    send_banking_upgrade(&mut manager, tab_id, "https://bank.example/after-reset");
    assert_eq!(manager.banking_https_attempts.get(&tab_id), Some(&1));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn banking_https_upgrade_retargets_pending_check_and_records_frame_load() {
    let root = test_workspace_cache_root();
    let mut manager = bank_test_manager(root.clone());
    let tab_id = add_bank_test_tab(&mut manager);
    if let Some(tab) = manager.tabs.iter_mut().find(|tab| tab.id == tab_id) {
        tab.url = "http://bank.example/start".to_string();
    }
    let first_party = crate::browser::adblocker::FirstPartyUrl::new("http://bank.example/start");
    manager
        .top_frame_urls
        .insert(tab_id, Arc::clone(&first_party));
    manager.banking_upgrade_frame_seam.insert(tab_id);
    manager.pending_navigation_checks.insert(
        tab_id,
        super::PendingNavigationCheck {
            target_url: "http://bank.example/start".to_string(),
            deadline: Instant::now() + Duration::from_secs(60),
            attempt: 0,
        },
    );

    send_banking_upgrade(&mut manager, tab_id, "https://bank.example/start");

    assert_eq!(
        manager
            .pending_navigation_checks
            .get(&tab_id)
            .map(|check| check.target_url.as_str()),
        Some("https://bank.example/start")
    );
    assert_eq!(
        manager
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .map(|tab| tab.url.as_str()),
        Some("https://bank.example/start")
    );
    assert_eq!(first_party.snapshot(), "https://bank.example/start");
    assert_eq!(manager.banking_https_attempts.get(&tab_id), Some(&1));
    assert_eq!(
        manager.banking_upgrade_frame_loads,
        vec![(tab_id, "https://bank.example/start".to_string())]
    );
    assert!(manager.pending_browser_spawns.is_empty());
    assert!(manager.consume_bank_toasts().is_empty());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn banking_https_upgrade_loads_frame_seam_only_for_banking_tabs() {
    let root = test_workspace_cache_root();
    let mut manager = bank_test_manager(root.clone());
    let bank_id = add_bank_test_tab(&mut manager);
    add_permission_test_tab(&mut manager, 42);
    if let Some(tab) = manager.tabs.iter_mut().find(|tab| tab.id == 42) {
        tab.url = "http://normal.example/old".to_string();
    }
    if let Some(tab) = manager.tabs.iter_mut().find(|tab| tab.id == bank_id) {
        tab.url = "http://bank.example/pay".to_string();
    }
    let normal_first_party =
        crate::browser::adblocker::FirstPartyUrl::new("http://normal.example/old");
    manager
        .top_frame_urls
        .insert(42, Arc::clone(&normal_first_party));
    manager.pending_navigation_checks.insert(
        42,
        super::PendingNavigationCheck {
            target_url: "http://normal.example/old".to_string(),
            deadline: Instant::now() + Duration::from_secs(60),
            attempt: 0,
        },
    );
    manager.banking_upgrade_frame_seam.insert(bank_id);
    manager.banking_upgrade_frame_seam.insert(42);

    send_banking_upgrade(&mut manager, 42, "https://normal.example/new");

    assert!(manager.banking_upgrade_frame_loads.is_empty());
    assert_eq!(normal_first_party.snapshot(), "http://normal.example/old");
    assert_eq!(
        manager
            .tabs
            .iter()
            .find(|tab| tab.id == 42)
            .map(|tab| tab.url.as_str()),
        Some("http://normal.example/old")
    );
    assert_eq!(
        manager
            .pending_navigation_checks
            .get(&42)
            .map(|check| check.target_url.as_str()),
        Some("http://normal.example/old")
    );
    assert!(!manager.banking_https_attempts.contains_key(&42));

    send_banking_upgrade(&mut manager, bank_id, "https://bank.example/pay");

    assert_eq!(
        manager.banking_upgrade_frame_loads,
        vec![(bank_id, "https://bank.example/pay".to_string())]
    );
    assert_eq!(
        manager
            .tabs
            .iter()
            .find(|tab| tab.id == bank_id)
            .map(|tab| tab.url.as_str()),
        Some("https://bank.example/pay")
    );
    assert_eq!(manager.banking_https_attempts.get(&bank_id), Some(&1));
    assert!(manager.pending_browser_spawns.is_empty());
    assert!(manager.consume_bank_toasts().is_empty());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn banking_upgrade_events_ignore_non_banking_tabs_and_invalid_targets() {
    let mut manager = permission_test_manager();
    add_permission_test_tab(&mut manager, 1);
    if let Some(tab) = manager.tabs.iter_mut().find(|tab| tab.id == 1) {
        tab.url = "http://normal.example/old".to_string();
        tab.state = TabState::Active;
    }
    manager.active_tab_id = Some(1);
    let first_party = crate::browser::adblocker::FirstPartyUrl::new("http://normal.example/old");
    manager.top_frame_urls.insert(1, Arc::clone(&first_party));
    manager.pending_navigation_checks.insert(
        1,
        super::PendingNavigationCheck {
            target_url: "http://normal.example/old".to_string(),
            deadline: Instant::now() + Duration::from_secs(60),
            attempt: 2,
        },
    );

    send_banking_upgrade(&mut manager, 1, "https://normal.example/new");
    assert_eq!(
        manager
            .tabs
            .iter()
            .find(|tab| tab.id == 1)
            .map(|tab| tab.url.as_str()),
        Some("http://normal.example/old")
    );
    assert_eq!(first_party.snapshot(), "http://normal.example/old");
    assert_eq!(
        manager
            .pending_navigation_checks
            .get(&1)
            .map(|check| (check.target_url.as_str(), check.attempt)),
        Some(("http://normal.example/old", 2))
    );
    assert!(!manager.banking_https_attempts.contains_key(&1));
    assert!(manager.pending_browser_spawns.is_empty());
    assert!(manager.consume_bank_toasts().is_empty());

    send_banking_upgrade(&mut manager, 99_999, "https://ghost.example/");
    assert!(manager.banking_https_attempts.is_empty());
    assert!(manager.pending_browser_spawns.is_empty());
    assert!(manager.consume_bank_toasts().is_empty());

    // Invalid non-HTTPS targets on a Banking tab are ignored before any
    // attempt, URL, watchdog, spawn, or toast mutation.
    let root = test_workspace_cache_root();
    let mut manager = bank_test_manager(root.clone());
    let bank_id = add_bank_test_tab(&mut manager);
    if let Some(tab) = manager.tabs.iter_mut().find(|tab| tab.id == bank_id) {
        tab.url = "http://bank.example/old".to_string();
    }
    let bank_first_party = crate::browser::adblocker::FirstPartyUrl::new("http://bank.example/old");
    manager
        .top_frame_urls
        .insert(bank_id, Arc::clone(&bank_first_party));
    manager.pending_navigation_checks.insert(
        bank_id,
        super::PendingNavigationCheck {
            target_url: "http://bank.example/old".to_string(),
            deadline: Instant::now() + Duration::from_secs(60),
            attempt: 0,
        },
    );
    for bad_url in ["http://bank.example/not-https", "not a url", ""] {
        send_banking_upgrade(&mut manager, bank_id, bad_url);
        assert_eq!(
            manager
                .tabs
                .iter()
                .find(|tab| tab.id == bank_id)
                .map(|tab| tab.url.as_str()),
            Some("http://bank.example/old")
        );
        assert_eq!(bank_first_party.snapshot(), "http://bank.example/old");
        assert_eq!(
            manager
                .pending_navigation_checks
                .get(&bank_id)
                .map(|check| check.target_url.as_str()),
            Some("http://bank.example/old")
        );
        assert!(!manager.banking_https_attempts.contains_key(&bank_id));
        assert!(manager.pending_browser_spawns.is_empty());
        assert!(manager.consume_bank_toasts().is_empty());
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn banking_https_upgrade_recovers_missing_browser_and_hibernated_state() {
    let root = test_workspace_cache_root();
    let mut manager = bank_test_manager(root.clone());
    let tab_id = add_bank_test_tab(&mut manager);
    if let Some(tab) = manager.tabs.iter_mut().find(|tab| tab.id == tab_id) {
        tab.url = "http://bank.example/".to_string();
        tab.state = TabState::Hibernated;
        tab.connection_security = crate::events::ConnectionSecurity::Https {
            tls_version: crate::events::TlsVersion::Tls13,
            certificate_valid: true,
        };
        tab.devtools.docked = true;
        tab.devtools.windowed = true;
        tab.devtools.detach_after_close = true;
        tab.devtools.pending_create = Some((super::DevToolsMode::Docked, Instant::now()));
    }
    manager.active_tab_id = None;
    manager.tab_browser_generations.insert(tab_id, 77);
    manager.status_event_sequences.insert(tab_id, 50);
    manager.track_bank_main_browser(tab_id, 901);
    manager.track_bank_devtools_browser(tab_id, 902);
    manager.bank_spawn_tabs.insert(tab_id);
    manager
        .tab_bridge_tokens
        .insert(tab_id, Arc::new(std::sync::atomic::AtomicU64::new(9)));
    manager.find_auth.insert(tab_id, (1, 2));
    manager.pending_navigation_checks.insert(
        tab_id,
        super::PendingNavigationCheck {
            target_url: "http://bank.example/".to_string(),
            deadline: Instant::now() + Duration::from_secs(60),
            attempt: 0,
        },
    );

    send_banking_upgrade(&mut manager, tab_id, "https://bank.example/");
    let tab = manager
        .tabs
        .iter()
        .find(|tab| tab.id == tab_id)
        .expect("bank tab");
    assert_eq!(tab.url, "https://bank.example/");
    assert!(matches!(tab.state, TabState::Background { .. }));
    assert_eq!(
        tab.connection_security,
        crate::events::ConnectionSecurity::Unknown
    );
    assert!(!manager.tab_browser_generations.contains_key(&tab_id));
    assert!(!manager.status_event_sequences.contains_key(&tab_id));
    assert!(!tab.devtools.docked);
    assert!(!tab.devtools.windowed);
    assert!(!tab.devtools.detach_after_close);
    assert!(tab.devtools.pending_create.is_none());
    assert_eq!(manager.banking_https_attempts.get(&tab_id), Some(&1));
    assert!(manager.pending_navigation_checks.is_empty());
    assert!(!manager.tab_bridge_tokens.contains_key(&tab_id));
    assert!(!manager.find_auth.contains_key(&tab_id));
    assert!(!manager.bank_main_browsers.contains_key(&tab_id));
    assert!(!manager.bank_devtools_browsers.contains_key(&tab_id));
    assert!(!manager.bank_live_browsers.contains(&901));
    assert!(!manager.bank_live_browsers.contains(&902));
    assert!(!manager.bank_spawn_tabs.contains(&tab_id));
    assert_eq!(manager.pending_browser_spawns.len(), 1);
    assert_eq!(
        manager.pending_browser_spawns.front(),
        Some(&(
            tab_id,
            "https://bank.example/".to_string(),
            BrowserSpawnMode::Background
        ))
    );
    assert!(manager.consume_bank_toasts().is_empty());

    // An active hibernated tab recovers into Active and queues an ActiveOnly
    // spawn so drain does not skip it.
    manager.active_tab_id = Some(tab_id);
    if let Some(tab) = manager.tabs.iter_mut().find(|tab| tab.id == tab_id) {
        tab.state = TabState::Hibernated;
        tab.connection_security = crate::events::ConnectionSecurity::Https {
            tls_version: crate::events::TlsVersion::Tls13,
            certificate_valid: true,
        };
    }
    manager.tab_browser_generations.insert(tab_id, 78);
    manager.status_event_sequences.insert(tab_id, 51);
    send_banking_upgrade(&mut manager, tab_id, "https://bank.example/active");
    let tab = manager
        .tabs
        .iter()
        .find(|tab| tab.id == tab_id)
        .expect("bank tab");
    assert_eq!(tab.state, TabState::Active);
    assert_eq!(
        tab.connection_security,
        crate::events::ConnectionSecurity::Unknown
    );
    assert!(!manager.tab_browser_generations.contains_key(&tab_id));
    assert!(!manager.status_event_sequences.contains_key(&tab_id));
    assert_eq!(manager.banking_https_attempts.get(&tab_id), Some(&2));
    assert_eq!(manager.pending_browser_spawns.len(), 1);
    assert_eq!(
        manager.pending_browser_spawns.front(),
        Some(&(
            tab_id,
            "https://bank.example/active".to_string(),
            BrowserSpawnMode::ActiveOnly
        ))
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn banking_https_attempts_reset_only_on_fresh_banking_https_commit() {
    let root = test_workspace_cache_root();
    let mut manager = bank_test_manager(root.clone());
    let bank_id = add_bank_test_tab(&mut manager);
    add_permission_test_tab(&mut manager, 50);
    manager.banking_https_attempts.insert(bank_id, 3);
    manager.banking_https_attempts.insert(50, 2);

    manager.address_event_sequences.insert(bank_id, 100);
    manager.handle_browser_event(BrowserEvent::AddressChange {
        tab_id: bank_id,
        url: "https://bank.example/stale".to_string(),
        sequence: 50,
    });
    assert_eq!(
        manager.banking_https_attempts.get(&bank_id),
        Some(&3),
        "stale sequence must not reset upgrade attempts"
    );

    manager.handle_browser_event(BrowserEvent::AddressChange {
        tab_id: 50,
        url: "https://normal.example/".to_string(),
        sequence: 0,
    });
    assert_eq!(
        manager.banking_https_attempts.get(&50),
        Some(&2),
        "normal tab commit must not reset Banking attempts"
    );

    manager.handle_browser_event(BrowserEvent::AddressChange {
        tab_id: bank_id,
        url: "http://bank.example/insecure".to_string(),
        sequence: 101,
    });
    assert_eq!(
        manager.banking_https_attempts.get(&bank_id),
        Some(&3),
        "plain-HTTP commit must not reset upgrade attempts"
    );

    manager.banking_https_attempts.insert(777, 3);
    manager.handle_browser_event(BrowserEvent::AddressChange {
        tab_id: 777,
        url: "https://bank.example/missing".to_string(),
        sequence: 0,
    });
    assert_eq!(
        manager.banking_https_attempts.get(&777),
        Some(&3),
        "missing tab must not reset upgrade attempts"
    );

    manager.handle_browser_event(BrowserEvent::AddressChange {
        tab_id: bank_id,
        url: "https://bank.example/committed".to_string(),
        sequence: 102,
    });
    assert!(!manager.banking_https_attempts.contains_key(&bank_id));
    assert_eq!(manager.banking_https_attempts.get(&50), Some(&2));
    assert_eq!(manager.banking_https_attempts.get(&777), Some(&3));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn pending_navigation_retarget_only_matches_upgraded_http_target() {
    let mut matching = "http://bank.example:80/a".to_string();
    assert!(retarget_pending_http_target(
        &mut matching,
        "https://bank.example/a"
    ));
    assert_eq!(matching, "https://bank.example/a");

    let mut mismatch = "http://other.example/a".to_string();
    assert!(!retarget_pending_http_target(
        &mut mismatch,
        "https://bank.example/a"
    ));
    assert_eq!(mismatch, "http://other.example/a");

    let mut already_https = "https://bank.example/a".to_string();
    assert!(!retarget_pending_http_target(
        &mut already_https,
        "https://bank.example/a"
    ));
    assert_eq!(already_https, "https://bank.example/a");

    assert_eq!(
        normalize_banking_spawn_url("http://Bank.Example:80/x").expect("normalize"),
        "https://bank.example/x"
    );
    assert_eq!(
        normalize_banking_spawn_url("https://bank.example/").expect("https"),
        "https://bank.example/"
    );
    assert_eq!(
        normalize_banking_spawn_url("  HTTPS://Bank.Example:443/path  ").expect("padded https"),
        "https://bank.example/path"
    );
    assert_eq!(
        normalize_banking_spawn_url("  ABOUT:BLANK  ").expect("about blank"),
        "about:blank"
    );
    assert_eq!(
        normalize_banking_spawn_url("  CHROME-DEVTOOLS://devtools/inspector.html  ")
            .expect("devtools"),
        "chrome-devtools://devtools/inspector.html"
    );
    assert_eq!(
        normalize_banking_spawn_url("  VIEW-SOURCE:HTTPS://Example.COM/a  ")
            .expect("view-source https"),
        "view-source:https://example.com/a"
    );
    assert!(normalize_banking_spawn_url("file:///etc/passwd").is_err());
    assert!(normalize_banking_spawn_url("view-source:http://bank.example/").is_err());
}

#[test]
fn banking_spawn_normalization_precedes_pending_check_and_context() {
    let root = test_workspace_cache_root();
    let mut manager = bank_test_manager(root.clone());
    let tab_id = add_bank_test_tab(&mut manager);
    if let Some(tab) = manager.tabs.iter_mut().find(|tab| tab.id == tab_id) {
        tab.url = "http://bank.example".to_string();
        tab.state = TabState::Active;
    }
    manager.bank_context_state = super::BankContextState::Failed {
        error: "waiting to retry".to_string(),
        retry_at: Instant::now() + Duration::from_secs(60),
        attempts: 1,
    };
    manager.pending_navigation_checks.insert(
        tab_id,
        super::PendingNavigationCheck {
            target_url: "http://bank.example:80/".to_string(),
            deadline: Instant::now() + Duration::from_secs(60),
            attempt: 0,
        },
    );
    manager.queue_browser_spawn(
        tab_id,
        "http://bank.example".to_string(),
        BrowserSpawnMode::ActiveOnly,
    );

    assert!(!manager.drain_browser_spawns());
    assert_eq!(
        manager
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .map(|tab| tab.url.as_str()),
        Some("https://bank.example/")
    );
    assert_eq!(
        manager
            .pending_navigation_checks
            .get(&tab_id)
            .map(|check| check.target_url.as_str()),
        Some("https://bank.example/")
    );
    assert_eq!(manager.pending_browser_spawns.len(), 1);
    assert_eq!(
        manager.pending_browser_spawns.front(),
        Some(&(
            tab_id,
            "https://bank.example/".to_string(),
            BrowserSpawnMode::ActiveOnly
        ))
    );
    assert!(manager.consume_bank_toasts().is_empty());

    // A context failure still fails closed without creating a browser and
    // keeps the already-normalized HTTPS target queued.
    manager.workspace_cache_hygiene_failure = Some("workspace cache hygiene failed".to_string());
    assert!(!manager.drain_browser_spawns());
    assert_eq!(manager.pending_browser_spawns.len(), 1);
    assert_eq!(
        manager.pending_browser_spawns.front(),
        Some(&(
            tab_id,
            "https://bank.example/".to_string(),
            BrowserSpawnMode::ActiveOnly
        ))
    );
    assert_eq!(
        manager
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .map(|tab| tab.url.as_str()),
        Some("https://bank.example/")
    );
    assert!(manager.tabs.iter().all(|tab| tab.browser.is_none()));
    assert!(manager.consume_bank_toasts().is_empty());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn banking_invalid_spawn_fails_closed_without_requeue_loop_and_dedupes_toast() {
    let root = test_workspace_cache_root();
    let mut manager = bank_test_manager(root.clone());
    let tab_id = add_bank_test_tab(&mut manager);
    if let Some(tab) = manager.tabs.iter_mut().find(|tab| tab.id == tab_id) {
        tab.url = "http://bank.example/keep".to_string();
        tab.state = TabState::Active;
    }
    manager.pending_navigation_checks.insert(
        tab_id,
        super::PendingNavigationCheck {
            target_url: "http://bank.example/old".to_string(),
            deadline: Instant::now() + Duration::from_secs(60),
            attempt: 0,
        },
    );
    manager.queue_browser_spawn(
        tab_id,
        "file:///etc/passwd".to_string(),
        BrowserSpawnMode::ActiveOnly,
    );
    assert!(!manager.drain_browser_spawns());
    assert!(manager.pending_browser_spawns.is_empty());
    assert!(!manager.pending_navigation_checks.contains_key(&tab_id));
    assert_eq!(
        manager
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .map(|tab| tab.url.as_str()),
        Some("http://bank.example/keep")
    );

    // Repeating the same invalid spawn keeps one deduped Banking error toast.
    manager.queue_browser_spawn(
        tab_id,
        "file:///etc/passwd".to_string(),
        BrowserSpawnMode::ActiveOnly,
    );
    assert!(!manager.drain_browser_spawns());
    assert!(manager.pending_browser_spawns.is_empty());
    let toasts = manager.consume_bank_toasts();
    assert_eq!(toasts.len(), 1);
    assert_eq!(toasts[0].0, ToastKind::Error);
    assert_eq!(toasts[0].1, "Banking");
    assert!(
        toasts[0].2.contains("unapproved scheme"),
        "toast: {:?}",
        toasts[0].2
    );

    // Defensive validation inside spawn_browser also fails closed with toast.
    assert!(!manager.spawn_browser(tab_id, "view-source:http://bank.example/", false));
    assert!(!manager.pending_navigation_checks.contains_key(&tab_id));
    let toasts = manager.consume_bank_toasts();
    assert_eq!(toasts.len(), 1);
    assert_eq!(toasts[0].1, "Banking");
    assert!(
        toasts[0].2.contains("view-source"),
        "toast: {:?}",
        toasts[0].2
    );
    assert_eq!(
        manager
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .map(|tab| tab.url.as_str()),
        Some("http://bank.example/keep")
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn non_banking_spawn_urls_are_not_normalized_or_toasted() {
    let mut manager = permission_test_manager();
    add_permission_test_tab(&mut manager, 1);
    if let Some(tab) = manager.tabs.iter_mut().find(|tab| tab.id == 1) {
        tab.url = "http://normal.example/".to_string();
        tab.state = TabState::Active;
    }
    manager.active_tab_id = Some(1);
    manager.workspace_cache_hygiene_failure = Some("blocked context".to_string());
    manager.queue_browser_spawn(
        1,
        "http://normal.example/".to_string(),
        BrowserSpawnMode::ActiveOnly,
    );
    assert!(!manager.drain_browser_spawns());
    assert_eq!(
        manager
            .tabs
            .iter()
            .find(|tab| tab.id == 1)
            .map(|tab| tab.url.as_str()),
        Some("http://normal.example/")
    );
    assert!(manager.pending_browser_spawns.is_empty());
    assert!(manager.pending_navigation_checks.is_empty());
    assert!(manager.consume_bank_toasts().is_empty());
    let _ = std::fs::remove_dir_all(&manager.workspace_cache_root);
}

#[test]
fn banking_https_attempts_are_removed_on_close_and_shutdown() {
    let root = test_workspace_cache_root();
    let mut manager = bank_test_manager(root.clone());
    let first = add_bank_test_tab(&mut manager);
    let second = add_bank_test_tab(&mut manager);
    manager.active_tab_id = Some(second);
    manager.banking_https_attempts.insert(first, 2);
    manager.banking_https_attempts.insert(second, 1);

    manager.close_tab(first);
    assert!(!manager.banking_https_attempts.contains_key(&first));
    assert_eq!(manager.banking_https_attempts.get(&second), Some(&1));

    manager.close_all_browsers();
    assert!(manager.banking_https_attempts.is_empty());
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
fn notification_permission_record_respects_private_spaces() {
    let mut saved = BTreeMap::new();
    let mut private = BTreeMap::new();
    record_site_permission_decision(
        &mut saved,
        &mut private,
        None,
        "https://chat.example",
        "notifications",
        true,
        true,
    );
    assert!(saved.is_empty());
    assert_eq!(
        private.get(&(
            "https://chat.example".to_string(),
            "notifications".to_string()
        )),
        Some(&true)
    );
}

fn add_pending_permission(
    manager: &mut TabManager,
    request_id: u64,
    tab_id: u64,
) -> TestPermissionCallback {
    add_pending_permission_with(
        manager,
        request_id,
        tab_id,
        MediaAccessPermissions::AUDIO | MediaAccessPermissions::VIDEO,
        None,
    )
}

fn add_pending_permission_with(
    manager: &mut TabManager,
    request_id: u64,
    tab_id: u64,
    permissions: u32,
    prompt_id: Option<u64>,
) -> TestPermissionCallback {
    let callback = TestPermissionCallback::default();
    manager.pending_media_permissions.insert(
        request_id,
        PendingMediaPermission {
            tab_id,
            origin: "https://meet.example".to_string(),
            permissions,
            private: false,
            bank: false,
            callback: MediaPermissionCallback::Test(callback.clone()),
            prompt_id,
            auto_resolve: None,
        },
    );
    manager.pending_media_permission_queue.push_back(request_id);
    callback
}

fn assert_permission_discarded(manager: &TabManager, callback: &TestPermissionCallback) {
    assert_eq!(callback.calls(), 0);
    assert!(manager.pending_media_permissions.is_empty());
    assert!(manager.pending_media_permission_queue.is_empty());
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
fn incognito_media_permissions_bypass_sqlite() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let storage = StorageHandle::from_sender(tx);
    let mut saved = BTreeMap::new();
    let mut private = BTreeMap::new();

    record_media_permission(
        &mut saved,
        &mut private,
        Some(&storage),
        "https://meet.example",
        3,
        true,
        true,
    );
    assert!(saved.is_empty());
    assert_eq!(private.len(), 2);
    assert!(rx.try_recv().is_err());

    record_media_permission(
        &mut saved,
        &mut private,
        Some(&storage),
        "https://meet.example",
        3,
        false,
        true,
    );
    assert_eq!(saved.len(), 2);
    let mut written = Vec::new();
    for _ in 0..2 {
        match rx.try_recv().expect("site permission command") {
            DbCommand::SaveSitePermission {
                origin,
                permission,
                allowed,
            } => {
                assert_eq!(origin, "https://meet.example");
                assert!(allowed);
                written.push(permission);
            }
            other => panic!("unexpected command: {other:?}"),
        }
    }
    assert_eq!(written, vec!["microphone", "camera"]);
}

fn test_download_info_with_id(id: u32, state: DownloadState) -> DownloadInfo {
    DownloadInfo {
        id,
        tab_id: 1,
        url: "https://example.com/file.zip".to_string(),
        suggested_name: "file.zip".to_string(),
        full_path: "/Downloads/file.zip".to_string(),
        received_bytes: 10,
        total_bytes: 10,
        percent_complete: 100,
        current_speed: 0,
        state,
        engine: DownloadEngine::Cef,
        segments: 0,
        temp_path: String::new(),
        started_at: 1,
        updated_at: 2,
    }
}

fn test_download_info(state: DownloadState) -> DownloadInfo {
    test_download_info_with_id(7, state)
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
fn insertion_indexes_respect_workspace_groups() {
    let tabs = vec![
        Tab {
            id: 1,
            workspace_id: 1,
            url: "https://one.example".to_string(),
            title: "One".to_string(),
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
            id: 2,
            workspace_id: 1,
            url: "https://two.example".to_string(),
            title: "Two".to_string(),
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
        Tab {
            id: 3,
            workspace_id: 2,
            url: "https://three.example".to_string(),
            title: "Three".to_string(),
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
            id: 4,
            workspace_id: 2,
            url: "https://four.example".to_string(),
            title: "Four".to_string(),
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

    assert_eq!(pinned_insert_index(&tabs, 2, None), 1);
    assert_eq!(insertion_index(&tabs, 2, None, true), 3);
    assert_eq!(insertion_index(&tabs, 2, None, false), 4);
    assert_eq!(insertion_index(&tabs, 1, None, true), 1);
    assert_eq!(insertion_index(&tabs, 1, None, false), 2);
}

#[test]
fn workspaces_own_tabs_and_bookmark_folders() {
    let (tx, rx) = crossbeam_channel::unbounded();
    let mut manager = TabManager::new(
        BrowserEventSender::new(tx, || {}),
        rx,
        std::ptr::null_mut(),
        ContentRect {
            x: 180,
            y: 0,
            width: 1100,
            height: 800,
            scale_factor: 1.0,
        },
        None,
        test_workspace_cache_root(),
        &BrowserPreferences::default(),
        vec![Workspace::default_workspace()],
        vec![],
    );

    manager.create_tab(Some("https://personal.example".to_string()), true);
    manager.create_workspace(
        "Work".to_string(),
        WorkspaceIcon::Code,
        WorkspaceColor::Green,
    );

    assert_eq!(manager.active_workspace_id, 2);
    let work_tab_id = manager
        .active_tab_id
        .expect("new workspace has an active tab");
    assert_eq!(
        manager
            .tabs
            .iter()
            .find(|tab| tab.id == work_tab_id)
            .map(|tab| tab.workspace_id),
        Some(2)
    );

    manager.add_bookmark(work_tab_id);
    assert_eq!(manager.bookmarks[0].folder, "Work");

    manager.update_workspace(
        2,
        "Studio".to_string(),
        WorkspaceIcon::Palette,
        WorkspaceColor::Purple,
    );
    assert_eq!(manager.bookmarks[0].folder, "Studio");

    manager.switch_workspace(1);
    assert_eq!(manager.active_workspace_id, 1);

    manager.delete_workspace(2);
    assert!(manager.workspaces.iter().all(|workspace| workspace.id != 2));
    assert_eq!(
        manager
            .tabs
            .iter()
            .filter(|tab| tab.workspace_id == 1)
            .count(),
        manager.tabs.len()
    );
    assert_eq!(manager.bookmarks[0].folder, "Archived Studio");

    let original_url = manager.bookmarks[0].url.clone();
    manager.save_bookmark(
        2,
        original_url,
        1,
        "https://edited.example".to_string(),
        "Edited title".to_string(),
        "Personal".to_string(),
    );
    assert_eq!(manager.bookmarks[0].workspace_id, 1);
    assert_eq!(manager.bookmarks[0].folder, "Personal");
    assert_eq!(manager.bookmarks[0].title, "Edited title");
    assert_eq!(manager.bookmarks[0].url, "https://edited.example");

    manager.delete_bookmark(1, "https://edited.example".to_string());
    assert!(manager.bookmarks.is_empty());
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
fn closing_the_last_tab_stays_in_the_same_workspace() {
    let (tx, rx) = crossbeam_channel::unbounded();
    let mut manager = TabManager::new(
        BrowserEventSender::new(tx, || {}),
        rx,
        std::ptr::null_mut(),
        ContentRect {
            x: 180,
            y: 0,
            width: 1100,
            height: 800,
            scale_factor: 1.0,
        },
        None,
        test_workspace_cache_root(),
        &BrowserPreferences::default(),
        vec![Workspace::default_workspace()],
        vec![],
    );

    manager.create_tab(Some("https://personal.example".to_string()), true);
    manager.create_workspace(
        "Work".to_string(),
        WorkspaceIcon::Code,
        WorkspaceColor::Green,
    );
    manager.switch_workspace(1);

    let personal_id = manager.active_tab_id.expect("personal tab is active");
    manager.close_tab(personal_id);

    assert_eq!(manager.active_workspace_id, 1);
    let active = manager
        .tabs
        .iter()
        .find(|tab| Some(tab.id) == manager.active_tab_id)
        .expect("a replacement tab is opened");
    assert_eq!(active.workspace_id, 1);
}

#[test]
fn restore_session_normalizes_unknown_workspace_ids() {
    let (tx, rx) = crossbeam_channel::unbounded();
    let mut manager = TabManager::new(
        BrowserEventSender::new(tx, || {}),
        rx,
        std::ptr::null_mut(),
        ContentRect {
            x: 180,
            y: 0,
            width: 1100,
            height: 800,
            scale_factor: 1.0,
        },
        None,
        test_workspace_cache_root(),
        &BrowserPreferences::default(),
        vec![Workspace::default_workspace()],
        vec![],
    );

    manager.restore_session(vec![SessionTabSnapshot {
        workspace_id: 99,
        url: "https://stale.example".to_string(),
        title: "Stale".to_string(),
        is_active: true,
        is_hibernated: true,
        is_pinned: false,
    }]);

    assert_eq!(manager.active_workspace_id, 1);
    assert!(manager.tabs.iter().all(|tab| tab.workspace_id == 1));
}

#[test]
fn workspace_selection_prefers_last_active_over_default() {
    let mut workspaces = vec![
        Workspace {
            id: 1,
            name: "Personal".to_string(),
            icon: WorkspaceIcon::Work,
            color: WorkspaceColor::Blue,
            storage_mode: None,
            is_default: true,
            is_active: false,
        },
        Workspace {
            id: 2,
            name: "Studio".to_string(),
            icon: WorkspaceIcon::Palette,
            color: WorkspaceColor::Purple,
            storage_mode: None,
            is_default: false,
            is_active: true,
        },
    ];
    assert_eq!(
        normalize_workspace_selection(&mut workspaces, WorkspaceStartupBehavior::LastActive),
        2
    );
    assert!(!workspaces[0].is_active);
    assert!(workspaces[1].is_active);
    assert!(workspaces[0].is_default);
    assert!(!workspaces[1].is_default);
}

#[test]
fn workspace_selection_can_prefer_the_default_space() {
    let mut workspaces = vec![
        Workspace {
            id: 1,
            name: "Personal".to_string(),
            icon: WorkspaceIcon::Work,
            color: WorkspaceColor::Blue,
            storage_mode: None,
            is_default: true,
            is_active: false,
        },
        Workspace {
            id: 2,
            name: "Studio".to_string(),
            icon: WorkspaceIcon::Palette,
            color: WorkspaceColor::Purple,
            storage_mode: None,
            is_default: false,
            is_active: true,
        },
    ];
    assert_eq!(
        normalize_workspace_selection(&mut workspaces, WorkspaceStartupBehavior::DefaultWorkspace),
        1
    );
    assert!(workspaces[0].is_active);
    assert!(!workspaces[1].is_active);
    assert!(workspaces[0].is_default);
}

#[test]
fn last_active_workspace_restores_and_default_stays_separate() {
    let (tx, rx) = crossbeam_channel::unbounded();
    let mut manager = TabManager::new(
        BrowserEventSender::new(tx, || {}),
        rx,
        std::ptr::null_mut(),
        ContentRect {
            x: 180,
            y: 0,
            width: 1100,
            height: 800,
            scale_factor: 1.0,
        },
        None,
        test_workspace_cache_root(),
        &BrowserPreferences::default(),
        vec![
            Workspace {
                is_active: false,
                ..Workspace::default_workspace()
            },
            Workspace {
                id: 2,
                name: "Studio".to_string(),
                icon: WorkspaceIcon::Palette,
                color: WorkspaceColor::Purple,
                storage_mode: None,
                is_default: false,
                is_active: true,
            },
        ],
        vec![],
    );

    // The workspace open at shutdown, not the default, opens at startup.
    assert_eq!(manager.active_workspace_id, 2);
    assert!(manager.workspaces[0].is_default);
    assert!(!manager.workspaces[1].is_default);

    manager.set_default_workspace(2);
    assert!(!manager.workspaces[0].is_default);
    assert!(manager.workspaces[1].is_default);
    assert_eq!(manager.active_workspace_id, 2);

    let snapshots = manager.workspace_snapshots();
    assert!(!snapshots[0].is_default);
    assert!(snapshots[1].is_default);
    assert!(!snapshots[0].is_active);
    assert!(snapshots[1].is_active);

    let (restart_tx, restart_rx) = crossbeam_channel::unbounded();
    let restarted = TabManager::new(
        BrowserEventSender::new(restart_tx, || {}),
        restart_rx,
        std::ptr::null_mut(),
        ContentRect {
            x: 180,
            y: 0,
            width: 1100,
            height: 800,
            scale_factor: 1.0,
        },
        None,
        test_workspace_cache_root(),
        &BrowserPreferences::default(),
        snapshots,
        vec![],
    );
    assert_eq!(restarted.active_workspace_id, 2);
}

#[test]
fn restore_keeps_default_workspace_when_it_has_no_saved_tabs() {
    let (tx, rx) = crossbeam_channel::unbounded();
    let mut manager = TabManager::new(
        BrowserEventSender::new(tx, || {}),
        rx,
        std::ptr::null_mut(),
        ContentRect {
            x: 180,
            y: 0,
            width: 1100,
            height: 800,
            scale_factor: 1.0,
        },
        None,
        test_workspace_cache_root(),
        &BrowserPreferences::default(),
        vec![
            Workspace {
                is_default: false,
                is_active: false,
                ..Workspace::default_workspace()
            },
            Workspace {
                id: 2,
                name: "Studio".to_string(),
                icon: WorkspaceIcon::Palette,
                color: WorkspaceColor::Purple,
                storage_mode: None,
                is_default: true,
                is_active: false,
            },
        ],
        vec![],
    );

    manager.restore_session(vec![SessionTabSnapshot {
        workspace_id: 1,
        url: "https://personal.example".to_string(),
        title: "Personal".to_string(),
        is_active: true,
        is_hibernated: true,
        is_pinned: false,
    }]);

    assert_eq!(manager.active_workspace_id, 2);
    let active = manager
        .tabs
        .iter()
        .find(|tab| Some(tab.id) == manager.active_tab_id)
        .expect("fresh tab is created");
    assert_eq!(active.workspace_id, 2);
}

#[test]
fn deleting_the_default_workspace_reassigns_it() {
    let (tx, rx) = crossbeam_channel::unbounded();
    let mut manager = TabManager::new(
        BrowserEventSender::new(tx, || {}),
        rx,
        std::ptr::null_mut(),
        ContentRect {
            x: 180,
            y: 0,
            width: 1100,
            height: 800,
            scale_factor: 1.0,
        },
        None,
        test_workspace_cache_root(),
        &BrowserPreferences::default(),
        vec![
            Workspace::default_workspace(),
            Workspace {
                id: 2,
                name: "Studio".to_string(),
                icon: WorkspaceIcon::Palette,
                color: WorkspaceColor::Purple,
                storage_mode: None,
                is_default: false,
                is_active: false,
            },
        ],
        vec![],
    );

    manager.delete_workspace(1);

    assert_eq!(manager.workspaces.len(), 1);
    assert_eq!(manager.workspaces[0].id, 2);
    assert!(manager.workspaces[0].is_default);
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

type DbReceiver = UnboundedReceiver<DbCommand>;

fn test_manager_with_storage() -> (TabManager, DbReceiver, u64) {
    let (event_tx, event_rx) = crossbeam_channel::unbounded();
    let (db_tx, mut db_rx) = tokio::sync::mpsc::unbounded_channel();
    let mut manager = TabManager::new(
        BrowserEventSender::new(event_tx, || {}),
        event_rx,
        std::ptr::null_mut(),
        ContentRect {
            x: 0,
            y: 0,
            width: 800,
            height: 600,
            scale_factor: 1.0,
        },
        Some(StorageHandle::from_sender(db_tx)),
        test_workspace_cache_root(),
        &BrowserPreferences::default(),
        vec![Workspace::default_workspace()],
        vec![],
    );
    let normal_tab_id = manager.create_tab(Some("https://personal.example".to_string()), true);
    let _ = drain_db_commands(&mut db_rx);
    (manager, db_rx, normal_tab_id)
}

fn drain_db_commands(receiver: &mut DbReceiver) -> Vec<DbCommand> {
    let mut commands = Vec::new();
    while let Ok(command) = receiver.try_recv() {
        commands.push(command);
    }
    commands
}

fn private_tab_id(manager: &TabManager) -> u64 {
    manager
        .tabs
        .iter()
        .find(|tab| Workspace::is_private_id(tab.workspace_id))
        .map(|tab| tab.id)
        .expect("incognito tab should exist")
}

fn assert_public_snapshots(commands: &[DbCommand]) {
    for command in commands {
        match command {
            DbCommand::SaveSession { tabs } => assert!(
                tabs.iter()
                    .all(|tab| !Workspace::is_private_id(tab.workspace_id)),
                "private tab reached the session snapshot"
            ),
            DbCommand::SaveWorkspaces { workspaces } => assert!(
                workspaces
                    .iter()
                    .all(|workspace| !Workspace::is_private_id(workspace.id)),
                "private workspace reached the workspace snapshot"
            ),
            DbCommand::AddBookmark { workspace_id, .. }
            | DbCommand::DeleteBookmark { workspace_id, .. } => assert!(
                !Workspace::is_private_id(*workspace_id),
                "private bookmark reached SQLite"
            ),
            DbCommand::SaveBookmark {
                original_workspace_id,
                workspace_id,
                ..
            } => assert!(
                !Workspace::is_private_id(*original_workspace_id)
                    && !Workspace::is_private_id(*workspace_id),
                "private bookmark edit reached SQLite"
            ),
            _ => {}
        }
    }
}

#[test]
fn incognito_shortcut_reuses_one_private_workspace() {
    let (mut manager, mut db_rx, _normal_tab_id) = test_manager_with_storage();

    manager.new_private_window();
    assert_eq!(manager.active_workspace_id, Workspace::PRIVATE_ID);
    assert_eq!(
        manager
            .workspaces
            .iter()
            .filter(|workspace| Workspace::is_private_id(workspace.id))
            .count(),
        1
    );
    let first_private = private_tab_id(&manager);

    manager.new_private_window();
    assert_eq!(
        manager
            .tabs
            .iter()
            .filter(|tab| Workspace::is_private_id(tab.workspace_id))
            .count(),
        2
    );
    assert_eq!(
        manager
            .workspaces
            .iter()
            .filter(|workspace| Workspace::is_private_id(workspace.id))
            .count(),
        1
    );
    let private_ids: Vec<u64> = manager
        .tabs
        .iter()
        .filter(|tab| Workspace::is_private_id(tab.workspace_id))
        .map(|tab| tab.id)
        .collect();
    assert_eq!(private_ids.len(), 2);
    assert_ne!(private_ids[0], private_ids[1]);
    assert!(private_ids.contains(&first_private));
    assert_public_snapshots(&drain_db_commands(&mut db_rx));
}

#[test]
fn incognito_navigation_and_snapshots_never_emit_history_writes() {
    let (mut manager, mut db_rx, _normal_tab_id) = test_manager_with_storage();
    manager.new_private_window();
    let private_id = private_tab_id(&manager);
    let _ = drain_db_commands(&mut db_rx);

    manager.handle_browser_event(BrowserEvent::AddressChange {
        tab_id: private_id,
        url: "https://secret.example/path".to_string(),
        sequence: 0,
    });
    manager.handle_browser_event(BrowserEvent::TitleChange {
        tab_id: private_id,
        title: "Secret title".to_string(),
        sequence: 0,
    });
    manager.sync_session();

    let commands = drain_db_commands(&mut db_rx);
    assert!(
        commands
            .iter()
            .all(|command| !matches!(command, DbCommand::RecordVisit { .. })),
        "incognito navigation wrote a history visit"
    );
    assert_public_snapshots(&commands);
    assert!(manager
        .session_snapshots()
        .iter()
        .all(|tab| !Workspace::is_private_id(tab.workspace_id)
            && tab.url != "https://secret.example/path"));
    assert!(manager
        .workspace_snapshots()
        .iter()
        .all(|workspace| !Workspace::is_private_id(workspace.id)));
}

#[test]
fn incognito_popups_and_view_source_inherit_private_workspace() {
    let (mut manager, mut db_rx, normal_tab_id) = test_manager_with_storage();
    manager.new_private_window();
    let private_id = private_tab_id(&manager);
    let _ = drain_db_commands(&mut db_rx);

    manager.handle_browser_event(BrowserEvent::OpenUrlFromTab {
        tab_id: private_id,
        url: "https://popup.example".to_string(),
        background: false,
    });
    manager.handle_browser_event(BrowserEvent::OpenUrlFromTab {
        tab_id: private_id,
        url: "https://background.example".to_string(),
        background: true,
    });
    manager.handle_browser_event(BrowserEvent::ViewSource {
        tab_id: private_id,
        url: "https://secret.example".to_string(),
    });

    let private_tabs: Vec<_> = manager
        .tabs
        .iter()
        .filter(|tab| Workspace::is_private_id(tab.workspace_id))
        .collect();
    assert_eq!(private_tabs.len(), 4);
    assert_eq!(
        manager
            .tabs
            .iter()
            .filter(|tab| tab.id == normal_tab_id)
            .count(),
        1
    );
    assert!(private_tabs
        .iter()
        .any(|tab| tab.url == "https://popup.example"));
    assert!(private_tabs
        .iter()
        .any(|tab| tab.url == "https://background.example"));
    assert!(private_tabs
        .iter()
        .any(|tab| tab.url == "view-source:https://secret.example"));

    let commands = drain_db_commands(&mut db_rx);
    assert!(
        commands
            .iter()
            .all(|command| !matches!(command, DbCommand::RecordVisit { .. })),
        "incognito popup wrote a history visit"
    );
    assert_public_snapshots(&commands);
}

#[test]
fn closing_last_incognito_tab_returns_to_the_previous_workspace() {
    let (mut manager, mut db_rx, normal_tab_id) = test_manager_with_storage();
    manager.new_private_window();
    let private_id = private_tab_id(&manager);
    let _ = drain_db_commands(&mut db_rx);

    manager.close_tab(private_id);

    assert!(!manager
        .workspaces
        .iter()
        .any(|workspace| Workspace::is_private_id(workspace.id)));
    assert_eq!(manager.active_workspace_id, Workspace::DEFAULT_ID);
    assert_eq!(manager.active_tab_id, Some(normal_tab_id));
    assert!(manager.workspace_contexts.is_empty());
    assert_eq!(
        manager.recently_closed.last().map(|tab| tab.workspace_id),
        Some(Workspace::PRIVATE_ID)
    );
    assert_public_snapshots(&drain_db_commands(&mut db_rx));
}

#[test]
fn incognito_bookmarks_and_downloads_bypass_sqlite() {
    let (mut manager, mut db_rx, normal_tab_id) = test_manager_with_storage();
    manager.new_private_window();
    let private_id = private_tab_id(&manager);
    let _ = drain_db_commands(&mut db_rx);

    let mut info = test_download_info_with_id(91, DownloadState::InProgress);
    info.tab_id = private_id;
    manager.record_download(info, None);
    manager.add_bookmark(private_id);
    manager.save_bookmark(
        Workspace::PRIVATE_ID,
        "https://secret.example".to_string(),
        Workspace::PRIVATE_ID,
        "https://secret.example".to_string(),
        "Secret".to_string(),
        Workspace::PRIVATE_NAME.to_string(),
    );
    manager.delete_bookmark(Workspace::PRIVATE_ID, "https://secret.example".to_string());

    let commands = drain_db_commands(&mut db_rx);
    assert!(
        commands.iter().all(|command| !matches!(
            command,
            DbCommand::SaveDownload { .. }
                | DbCommand::AddBookmark { .. }
                | DbCommand::SaveBookmark { .. }
                | DbCommand::DeleteBookmark { .. }
        )),
        "incognito bookmark or download reached SQLite"
    );
    assert_public_snapshots(&commands);

    // The same channel still carries normal writes, so the assertions above
    // prove privacy rather than a disconnected storage handle.
    manager.add_bookmark(normal_tab_id);
    assert!(drain_db_commands(&mut db_rx)
        .iter()
        .any(|command| matches!(command, DbCommand::AddBookmark { .. })));
}

#[test]
fn retrying_a_private_download_reopens_it_incognito() {
    let (mut manager, mut db_rx, _normal_tab_id) = test_manager_with_storage();
    manager.new_private_window();
    let private_id = private_tab_id(&manager);
    let _ = drain_db_commands(&mut db_rx);

    let mut info = test_download_info_with_id(92, DownloadState::Interrupted);
    info.tab_id = private_id;
    manager.record_download(info, None);
    let _ = drain_db_commands(&mut db_rx);

    manager.close_tab(private_id);
    let _ = drain_db_commands(&mut db_rx);
    assert_eq!(manager.active_workspace_id, Workspace::DEFAULT_ID);

    manager.handle_ui_action(UiAction::RetryDownload { download_id: 92 });

    let active_id = manager.active_tab_id.expect("retry opens a tab");
    let active = manager
        .tabs
        .iter()
        .find(|tab| tab.id == active_id)
        .expect("active tab exists");
    assert_eq!(active.workspace_id, Workspace::PRIVATE_ID);
    assert_eq!(active.url, "https://example.com/file.zip");
    assert_public_snapshots(&drain_db_commands(&mut db_rx));
}

#[test]
fn restore_ignores_private_rows_from_a_stale_database() {
    let (mut manager, mut db_rx, _normal_tab_id) = test_manager_with_storage();

    manager.restore_session(vec![SessionTabSnapshot {
        workspace_id: Workspace::PRIVATE_ID,
        url: "https://secret.example".to_string(),
        title: "Secret".to_string(),
        is_active: true,
        is_hibernated: true,
        is_pinned: false,
    }]);

    assert!(manager
        .tabs
        .iter()
        .all(|tab| !Workspace::is_private_id(tab.workspace_id)
            && tab.url != "https://secret.example"));
    assert_ne!(manager.active_workspace_id, Workspace::PRIVATE_ID);
    assert_public_snapshots(&drain_db_commands(&mut db_rx));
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
fn stale_browser_created_generation_and_bucket_are_rejected() {
    assert!(browser_created_spawn_matches(
        Some(4),
        4,
        Some(ContextBucket::Isolated(2)),
        ContextBucket::Isolated(2)
    ));
    assert!(!browser_created_spawn_matches(
        Some(4),
        3,
        Some(ContextBucket::Isolated(2)),
        ContextBucket::Isolated(2)
    ));
    assert!(!browser_created_spawn_matches(
        None,
        4,
        Some(ContextBucket::Isolated(2)),
        ContextBucket::Isolated(2)
    ));
    assert!(!browser_created_spawn_matches(
        Some(4),
        4,
        Some(ContextBucket::Shared),
        ContextBucket::Isolated(2)
    ));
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
fn focus_workspace_and_stale_events_fail_closed() {
    let mut manager = permission_test_manager();
    add_permission_test_tab(&mut manager, 1);
    manager.active_tab_id = Some(1);
    manager.active_workspace_id = Workspace::DEFAULT_ID;
    manager.focus_tab(999);
    manager.switch_workspace(999);
    assert_eq!(manager.active_tab_id, Some(1));
    assert_eq!(manager.active_workspace_id, Workspace::DEFAULT_ID);

    // A stale popup/view-source event from a closed tab creates nothing.
    let before = manager.tabs.len();
    manager.handle_browser_event(BrowserEvent::OpenUrlFromTab {
        tab_id: 999,
        url: "https://popup.example/".to_string(),
        background: false,
    });
    manager.handle_browser_event(BrowserEvent::ViewSource {
        tab_id: 999,
        url: "https://secret.example/".to_string(),
    });
    assert_eq!(manager.tabs.len(), before);

    // Stale rich find results with a superseded request id are ignored.
    manager.find_results.insert(
        1,
        super::FindResultSnapshot {
            count: 2,
            active_ordinal: 1,
            final_update: true,
            request_id: 5,
            advanced: true,
            pending: false,
        },
    );
    manager.handle_browser_event(BrowserEvent::FindResultRich {
        tab_id: 1,
        request_id: 4,
        auth: 0,
        count: 99,
        active_ordinal: 9,
        snippets: Vec::new(),
        error: "stale error".to_string(),
        cleared: false,
    });
    let result = manager.find_results.get(&1).expect("current find result");
    assert_eq!(result.request_id, 5);
    assert_eq!(result.count, 2);
    assert!(!manager.find_errors.contains_key(&1));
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

fn test_parallel_runtime(
    tab_id: u64,
    final_path: PathBuf,
    part_path: PathBuf,
    allow_replace: bool,
) -> ParallelRuntime {
    ParallelRuntime {
        tab_id,
        context_bucket: None,
        context: None,
        display_url: "https://example.com/file.zip".to_string(),
        request_url: "https://example.com/file.zip".to_string(),
        final_path,
        part_path,
        allow_replace,
        total_bytes: 3,
        ranged: false,
        generation: 1,
        segments: Vec::new(),
        probe: None,
        last_bytes: 0,
        last_speed_at: Instant::now(),
        started_at: 1,
    }
}

fn poll_until_download_finished(manager: &mut TabManager, download_id: u32) {
    manager.sys = None;
    let now = Instant::now();
    manager.last_ram_check = now + Duration::from_secs(60);
    manager.last_tick = now;
    for _ in 0..400 {
        let _ = manager.tick();
        let state = manager
            .downloads
            .iter()
            .find(|item| item.id == download_id)
            .map(|item| item.state);
        if !matches!(state, Some(DownloadState::InProgress)) {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("download {download_id} did not finish after writer acknowledgement");
}

#[test]
fn native_download_finalization_waits_for_writer_and_notifies_outcome() {
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let directory = std::env::temp_dir().join(format!(
        "kasumi-hibernation-download-{}-{unique}",
        std::process::id()
    ));
    std::fs::create_dir_all(&directory).expect("download test dir");

    // Successful finalize: row stays InProgress until the writer ack tick.
    let success_final = directory.join("ok.bin");
    let success_part = super::part_path_for_id(&success_final, 50);
    let mut manager = permission_test_manager();
    let mut info = test_download_info_with_id(50, DownloadState::InProgress);
    info.engine = DownloadEngine::Parallel;
    info.full_path = success_final.to_string_lossy().into_owned();
    info.temp_path = success_part.to_string_lossy().into_owned();
    manager.downloads.push(info);
    manager.parallel_downloads.insert(
        50,
        test_parallel_runtime(1, success_final.clone(), success_part.clone(), false),
    );
    manager.download_writer.start(
        50,
        success_part.clone(),
        success_final.clone(),
        3,
        true,
        false,
    );
    manager.download_writer.write(50, 0, Arc::from(&b"OK!"[..]));
    manager.finish_native_download(50);
    let immediate_state = manager
        .downloads
        .iter()
        .find(|item| item.id == 50)
        .map(|item| item.state);
    assert_eq!(immediate_state, Some(DownloadState::InProgress));
    assert!(manager.consume_download_notifications().is_empty());

    poll_until_download_finished(&mut manager, 50);
    let finished = manager.download_snapshot(50).expect("finished download");
    assert_eq!(finished.state, DownloadState::Completed);
    assert_eq!(std::fs::read(&success_final).expect("final file"), b"OK!");
    let notifications = manager.consume_download_notifications();
    assert_eq!(notifications.len(), 1);
    assert_eq!(notifications[0].download_id, 50);
    assert_eq!(notifications[0].kind, DownloadNotificationKind::Completed);

    // Failed finalize: existing destination stays intact and the user gets
    // an Interrupted row + Failed notification (never Completed).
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
fn toggle_pin_in_second_workspace_stays_in_its_group() {
    let mut manager = permission_test_manager();
    manager.create_workspace(
        "Studio".to_string(),
        WorkspaceIcon::Palette,
        WorkspaceColor::Purple,
    );
    let workspace_id = manager.active_workspace_id;
    assert_ne!(workspace_id, Workspace::DEFAULT_ID);
    let target = manager.create_tab(Some("https://pin.example/".to_string()), true);
    manager.toggle_pin_tab(target);
    let tab = manager
        .tabs
        .iter()
        .find(|tab| tab.id == target)
        .expect("pinned tab");
    assert_eq!(tab.workspace_id, workspace_id);
    assert!(tab.pinned);
    let workspace_ids: Vec<u64> = manager
        .tabs
        .iter()
        .filter(|tab| tab.id == target)
        .map(|tab| tab.workspace_id)
        .collect();
    assert_eq!(workspace_ids, vec![workspace_id]);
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

fn seed_pending_display_ack(
    manager: &mut TabManager,
    token: &str,
    tab_id: u64,
    device_id: &str,
    origin: &str,
    expires_at: Instant,
) {
    manager.pending_display_media_acks.insert(
        token.to_string(),
        super::PendingDisplayMediaAck {
            tab_id,
            origin: origin.to_string(),
            device_id: device_id.to_string(),
            audio_requested: false,
            expires_at,
        },
    );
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

fn manager_with_event_receiver() -> (
    TabManager,
    crossbeam_channel::Receiver<crate::events::QueuedBrowserEvent>,
) {
    let (tx, rx) = crossbeam_channel::unbounded();
    let manager = TabManager::new(
        BrowserEventSender::new(tx, || {}),
        rx.clone(),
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
    (manager, rx)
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

fn install_parallel_test_download(
    manager: &mut TabManager,
    id: u32,
    generation: u64,
    ranges: &[(i64, i64)],
    ranged: bool,
) {
    let mut info = test_download_info_with_id(id, DownloadState::InProgress);
    info.engine = DownloadEngine::Parallel;
    manager
        .tab_context_buckets
        .entry(info.tab_id)
        .or_insert(ContextBucket::Shared);
    manager.record_download(info, None);
    let mut runtime = test_parallel_runtime(
        1,
        std::env::temp_dir().join(format!("kasumi-test-final-{id}.bin")),
        std::env::temp_dir().join(format!("kasumi-test-part-{id}.part")),
        false,
    );
    runtime.generation = generation;
    runtime.ranged = ranged;
    runtime.total_bytes = ranges.iter().map(|(start, end)| end - start + 1).sum();
    runtime.segments = ranges
        .iter()
        .map(|(start, end)| ParallelSegment {
            range: SegmentRange {
                start: *start,
                end: *end,
            },
            received: 0,
            complete: false,
            request: None,
        })
        .collect();
    manager.parallel_downloads.insert(id, runtime);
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
fn export_rejects_private_workspace_and_missing_directory_reporting_errors() {
    let (mut manager, rx) = manager_with_event_receiver();
    manager.active_workspace_id = Workspace::PRIVATE_ID;
    manager.export_browser_data(true, false);
    let event = rx
        .recv_timeout(Duration::from_secs(1))
        .expect("private export event");
    match event.event {
        BrowserEvent::BrowserDataExported { files, errors } => {
            assert!(files.is_empty());
            assert!(errors.iter().any(|e| e.contains("private")));
        }
        other => panic!("unexpected event: {other:?}"),
    }

    let (mut manager, rx) = manager_with_event_receiver();
    manager.active_workspace_id = Workspace::DEFAULT_ID;
    if let Ok(mut directory) = manager.download_preferences.download_directory.write() {
        *directory = "relative/downloads".to_string();
    }
    manager.export_browser_data(true, false);
    let event = rx
        .recv_timeout(Duration::from_secs(1))
        .expect("invalid export event");
    match event.event {
        BrowserEvent::BrowserDataExported { files, errors } => {
            assert!(files.is_empty());
            assert!(errors
                .iter()
                .any(|e| e.contains("usable download directory")));
        }
        other => panic!("unexpected event: {other:?}"),
    }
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
fn browser_import_rejects_private_workspace_and_missing_selection() {
    let (event_tx, rx) = crossbeam_channel::unbounded();
    let (db_tx, _db_rx) = tokio::sync::mpsc::unbounded_channel();
    let mut manager = TabManager::new(
        BrowserEventSender::new(event_tx, || {}),
        rx.clone(),
        std::ptr::null_mut(),
        ContentRect {
            x: 0,
            y: 0,
            width: 800,
            height: 600,
            scale_factor: 1.0,
        },
        Some(StorageHandle::from_sender(db_tx)),
        test_workspace_cache_root(),
        &BrowserPreferences::default(),
        vec![Workspace::default_workspace()],
        vec![],
    );
    manager.active_workspace_id = Workspace::PRIVATE_ID;
    manager.start_browser_import(
        BrowserProfile {
            source: crate::storage::import::BrowserSource::Chrome,
            bookmarks_path: None,
            history_path: None,
        },
        true,
        false,
    );
    let event = rx
        .recv_timeout(Duration::from_secs(1))
        .expect("private import event");
    match event.event {
        BrowserEvent::BrowserImportFinished { report } => {
            assert!(!report.errors.is_empty());
            assert!(report.errors[0].contains("private"));
        }
        other => panic!("unexpected event: {other:?}"),
    }

    manager.active_workspace_id = Workspace::DEFAULT_ID;
    manager.start_browser_import(
        BrowserProfile {
            source: crate::storage::import::BrowserSource::Firefox,
            bookmarks_path: None,
            history_path: None,
        },
        false,
        false,
    );
    let event = rx
        .recv_timeout(Duration::from_secs(1))
        .expect("empty selection event");
    match event.event {
        BrowserEvent::BrowserImportFinished { report } => {
            assert!(report.errors.iter().any(|e| e.contains("Choose bookmarks")));
        }
        other => panic!("unexpected event: {other:?}"),
    }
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
fn workspace_storage_modes_resolve_per_workspace_and_private_stays_ephemeral() {
    let root = test_workspace_cache_root();
    let mut prefs = BrowserPreferences {
        workspace_storage_default: WorkspaceStorageMode::Shared,
        ..BrowserPreferences::default()
    };
    prefs
        .workspace_storage_overrides
        .insert(2, WorkspaceStorageMode::Isolated);
    prefs
        .workspace_storage_overrides
        .insert(3, WorkspaceStorageMode::Isolated);
    prefs
        .workspace_storage_overrides
        .insert(Workspace::PRIVATE_ID, WorkspaceStorageMode::Isolated);
    let workspaces = vec![
        Workspace::default_workspace(),
        Workspace {
            id: 2,
            name: "Work".to_string(),
            icon: WorkspaceIcon::Code,
            color: WorkspaceColor::Green,
            storage_mode: None,
            is_default: false,
            is_active: false,
        },
        Workspace {
            id: 3,
            name: "Study".to_string(),
            icon: WorkspaceIcon::School,
            color: WorkspaceColor::Purple,
            storage_mode: None,
            is_default: false,
            is_active: false,
        },
        Workspace {
            id: 4,
            name: "Home".to_string(),
            icon: WorkspaceIcon::Book,
            color: WorkspaceColor::Teal,
            storage_mode: None,
            is_default: false,
            is_active: false,
        },
    ];
    let (tx, rx) = crossbeam_channel::unbounded();
    let manager = TabManager::new(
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
        &prefs,
        workspaces,
        vec![],
    );

    assert!(!manager
        .workspace_storage_overrides
        .contains_key(&Workspace::PRIVATE_ID));
    assert_eq!(
        manager.workspace_storage_default,
        WorkspaceStorageMode::Shared
    );
    assert_eq!(manager.workspaces[0].storage_mode, None);
    assert_eq!(
        manager.workspaces[1].storage_mode,
        Some(WorkspaceStorageMode::Isolated)
    );
    assert_eq!(
        manager.workspaces[2].storage_mode,
        Some(WorkspaceStorageMode::Isolated)
    );
    assert_eq!(manager.workspaces[3].storage_mode, None);
    let shared_a = manager.context_bucket_for_workspace(1);
    let shared_b = manager.context_bucket_for_workspace(4);
    let isolated_a = manager.context_bucket_for_workspace(2);
    let isolated_b = manager.context_bucket_for_workspace(3);
    let private = manager.context_bucket_for_workspace(Workspace::PRIVATE_ID);
    assert_eq!(shared_a, ContextBucket::Shared);
    assert_eq!(shared_a, shared_b);
    assert_eq!(isolated_a, ContextBucket::Isolated(2));
    assert_eq!(isolated_b, ContextBucket::Isolated(3));
    assert_ne!(isolated_a, isolated_b);
    assert_eq!(private, ContextBucket::Private);

    let shared_spec =
        super::workspace_context::resolve_context_spec(&root, shared_a).expect("shared spec");
    let shared_spec_b =
        super::workspace_context::resolve_context_spec(&root, shared_b).expect("shared spec b");
    let isolated_spec_a =
        super::workspace_context::resolve_context_spec(&root, isolated_a).expect("isolated spec a");
    let isolated_spec_b =
        super::workspace_context::resolve_context_spec(&root, isolated_b).expect("isolated spec b");
    let private_spec =
        super::workspace_context::resolve_context_spec(&root, private).expect("private spec");
    assert_eq!(shared_spec, shared_spec_b);
    assert_eq!(shared_spec.cache_path, Some(root.join("shared")));
    assert_eq!(isolated_spec_a.cache_path, Some(root.join("workspace-2")));
    assert_eq!(isolated_spec_b.cache_path, Some(root.join("workspace-3")));
    assert_ne!(isolated_spec_a.cache_path, isolated_spec_b.cache_path);
    assert_eq!(private_spec.cache_path, None);
    assert!(!private_spec.persist_session_cookies);
    let root_entries: Vec<String> = std::fs::read_dir(&root)
        .expect("root readable")
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    assert!(!root_entries
        .iter()
        .any(|name| name.to_ascii_lowercase().contains("private")));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn preference_changes_update_future_buckets_without_respawning_live_tabs() {
    let mut manager = permission_test_manager();
    manager.workspaces.push(Workspace {
        id: 2,
        name: "Work".to_string(),
        icon: WorkspaceIcon::Code,
        color: WorkspaceColor::Green,
        storage_mode: None,
        is_default: false,
        is_active: false,
    });
    let tab_id = manager.create_tab(Some("https://live.example".to_string()), true);
    assert!(manager
        .pending_browser_spawns
        .iter()
        .any(|(id, _, _)| *id == tab_id));
    let pending_before = manager.pending_browser_spawns.len();
    let tab_state_before = manager
        .tabs
        .iter()
        .find(|tab| tab.id == tab_id)
        .map(|tab| tab.state.clone());
    let url_before = manager
        .tabs
        .iter()
        .find(|tab| tab.id == tab_id)
        .map(|tab| tab.url.clone());

    let mut next = BrowserPreferences {
        workspace_storage_default: WorkspaceStorageMode::Isolated,
        ..BrowserPreferences::default()
    };
    next.workspace_storage_overrides
        .insert(2, WorkspaceStorageMode::Shared);
    manager.apply_preferences(&next);

    assert_eq!(manager.pending_browser_spawns.len(), pending_before);
    assert_eq!(
        manager.context_bucket_for_workspace(1),
        ContextBucket::Isolated(1)
    );
    assert_eq!(
        manager.context_bucket_for_workspace(2),
        ContextBucket::Shared
    );
    assert_eq!(
        manager.workspaces[1].storage_mode,
        Some(WorkspaceStorageMode::Shared)
    );
    assert!(manager.workspace_contexts.is_empty());
    assert_eq!(
        manager
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .map(|tab| tab.state.clone()),
        tab_state_before
    );
    assert_eq!(
        manager
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .map(|tab| tab.url.clone()),
        url_before
    );
}

#[test]
fn spawn_browser_fails_closed_when_workspace_context_dir_is_blocked() {
    let root = test_workspace_cache_root();
    std::fs::write(root.join("shared"), b"blocked").expect("seed shared blocker");
    let mut prefs = BrowserPreferences::default();
    prefs
        .workspace_storage_overrides
        .insert(2, WorkspaceStorageMode::Isolated);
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
        &prefs,
        vec![
            Workspace::default_workspace(),
            Workspace {
                id: 2,
                name: "Work".to_string(),
                icon: WorkspaceIcon::Code,
                color: WorkspaceColor::Green,
                storage_mode: None,
                is_default: false,
                is_active: false,
            },
        ],
        vec![],
    );
    assert_eq!(
        manager.context_bucket_for_workspace(2),
        ContextBucket::Isolated(2)
    );
    add_permission_test_tab(&mut manager, 1);
    assert!(
        !manager.spawn_browser(1, "https://example.com", false),
        "blocked shared cache dir must refuse spawn without touching CEF"
    );
    assert!(manager.workspace_contexts.is_empty());
    assert!(!manager.pending_navigation_checks.contains_key(&1));

    std::fs::write(root.join("workspace-2"), b"blocked").expect("seed isolated blocker");
    assert!(
        super::workspace_context::resolve_context_spec(&root, ContextBucket::Isolated(2)).is_err()
    );
    add_permission_test_tab(&mut manager, 2);
    if let Some(tab) = manager.tabs.iter_mut().find(|tab| tab.id == 2) {
        tab.workspace_id = 2;
    }
    assert!(
        !manager.spawn_browser(2, "https://example.com", false),
        "blocked isolated cache dir must refuse spawn without touching CEF"
    );
    assert!(manager.workspace_contexts.is_empty());
    assert!(!manager.pending_navigation_checks.contains_key(&2));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn normal_download_without_live_context_fails_closed() {
    let mut manager = permission_test_manager();
    let download_dir = crate::config::create_private_temp_dir("kasumi-dl-fail-closed")
        .expect("create temp download dir");
    if let Ok(mut guard) = manager.download_preferences.download_directory.write() {
        *guard = download_dir.to_string_lossy().into_owned();
    }
    add_permission_test_tab(&mut manager, 1);
    let mut info = test_download_info_with_id(61, DownloadState::InProgress);
    info.tab_id = 1;
    info.engine = DownloadEngine::Cef;
    manager.record_download(info.clone(), None);
    manager.start_native_download(info);

    let row = manager.download_snapshot(61).expect("failed download row");
    assert_eq!(row.state, DownloadState::Interrupted);
    assert!(!manager.parallel_downloads.contains_key(&61));
    assert!(manager
        .consume_download_notifications()
        .iter()
        .any(|notification| {
            notification.download_id == 61 && notification.kind == DownloadNotificationKind::Failed
        }));
    let _ = std::fs::remove_dir_all(&download_dir);
}

#[test]
fn moving_tab_rehomes_only_when_live_bucket_differs_from_destination() {
    let mut prefs = BrowserPreferences::default();
    prefs
        .workspace_storage_overrides
        .insert(2, WorkspaceStorageMode::Isolated);
    let root = test_workspace_cache_root();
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
        &prefs,
        vec![
            Workspace::default_workspace(),
            Workspace {
                id: 2,
                name: "Work".to_string(),
                icon: WorkspaceIcon::Code,
                color: WorkspaceColor::Green,
                storage_mode: None,
                is_default: false,
                is_active: false,
            },
        ],
        vec![],
    );
    let active_id = manager.create_tab(Some("https://move.example".to_string()), true);
    let background_id = manager.insert_tab_in_workspace(
        Some("https://bg.example".to_string()),
        None,
        None,
        false,
        false,
        Workspace::DEFAULT_ID,
    );
    if let Some(tab) = manager.tabs.iter_mut().find(|tab| tab.id == background_id) {
        tab.state = TabState::Background {
            since: Instant::now(),
        };
    }
    manager.pending_browser_spawns.clear();
    manager
        .tab_context_buckets
        .insert(active_id, ContextBucket::Shared);
    manager
        .tab_context_buckets
        .insert(background_id, ContextBucket::Shared);

    manager.move_tab_to_workspace(active_id, 2);
    assert_eq!(
        manager
            .tabs
            .iter()
            .find(|tab| tab.id == active_id)
            .map(|tab| tab.workspace_id),
        Some(2)
    );
    assert!(manager
        .pending_browser_spawns
        .iter()
        .any(|(id, _, _)| *id == active_id));
    assert!(!manager.tab_context_buckets.contains_key(&active_id));

    manager.move_tab_to_workspace(background_id, 2);
    let background = manager
        .tabs
        .iter()
        .find(|tab| tab.id == background_id)
        .expect("background tab");
    assert_eq!(background.workspace_id, 2);
    assert_eq!(background.state, TabState::Hibernated);
    assert!(!manager
        .pending_browser_spawns
        .iter()
        .any(|(id, _, _)| *id == background_id));
    assert!(!manager.tab_context_buckets.contains_key(&background_id));

    // A live isolated browser whose workspace policy later changes to Shared
    // must still rehome when moved into another Shared workspace.
    manager.active_workspace_id = 2;
    manager
        .tab_context_buckets
        .insert(active_id, ContextBucket::Isolated(2));
    manager.pending_browser_spawns.clear();
    manager.apply_preferences(&BrowserPreferences::default());
    assert_eq!(
        manager.context_bucket_for_workspace(2),
        ContextBucket::Shared
    );
    manager.move_tab_to_workspace(active_id, Workspace::DEFAULT_ID);
    assert_eq!(
        manager
            .tabs
            .iter()
            .find(|tab| tab.id == active_id)
            .map(|tab| tab.workspace_id),
        Some(Workspace::DEFAULT_ID)
    );
    assert!(manager
        .pending_browser_spawns
        .iter()
        .any(|(id, _, _)| *id == active_id));
    assert!(!manager.tab_context_buckets.contains_key(&active_id));

    // Moving a live Shared browser between Shared workspaces keeps its context.
    manager
        .tab_context_buckets
        .insert(active_id, ContextBucket::Shared);
    manager.pending_browser_spawns.clear();
    manager.move_tab_to_workspace(active_id, 2);
    assert_eq!(
        manager
            .tabs
            .iter()
            .find(|tab| tab.id == active_id)
            .map(|tab| tab.workspace_id),
        Some(2)
    );
    assert!(!manager
        .pending_browser_spawns
        .iter()
        .any(|(id, _, _)| *id == active_id));
    assert_eq!(
        manager.tab_context_buckets.get(&active_id),
        Some(&ContextBucket::Shared)
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn deleting_isolated_workspace_rehomes_tabs_and_removes_cache_dir_and_override() {
    let root = test_workspace_cache_root();
    let mut prefs = BrowserPreferences::default();
    prefs
        .workspace_storage_overrides
        .insert(2, WorkspaceStorageMode::Isolated);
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
        &prefs,
        vec![
            Workspace::default_workspace(),
            Workspace {
                id: 2,
                name: "Work".to_string(),
                icon: WorkspaceIcon::Code,
                color: WorkspaceColor::Green,
                storage_mode: None,
                is_default: false,
                is_active: false,
            },
        ],
        vec![],
    );
    let spec = super::workspace_context::resolve_context_spec(&root, ContextBucket::Isolated(2))
        .expect("prepare isolated cache dir");
    assert!(spec.cache_path.expect("isolated path").is_dir());

    manager.active_workspace_id = 2;
    let active_id = manager.insert_tab_in_workspace(
        Some("https://active.example".to_string()),
        None,
        None,
        true,
        false,
        2,
    );
    let background_id = manager.insert_tab_in_workspace(
        Some("https://bg.example".to_string()),
        None,
        None,
        false,
        false,
        2,
    );
    if let Some(tab) = manager.tabs.iter_mut().find(|tab| tab.id == background_id) {
        tab.state = TabState::Background {
            since: Instant::now(),
        };
    }
    manager
        .tab_context_buckets
        .insert(active_id, ContextBucket::Isolated(2));
    manager
        .tab_context_buckets
        .insert(background_id, ContextBucket::Isolated(2));
    manager.pending_browser_spawns.clear();
    // Simulate a closing browser so isolated cleanup must be deferred.
    manager.pending_browser_closes.insert(77, Instant::now());
    manager
        .pending_browser_close_buckets
        .insert(77, ContextBucket::Isolated(2));

    manager.delete_workspace(2);

    assert!(!manager.workspaces.iter().any(|workspace| workspace.id == 2));
    assert!(!manager.workspace_storage_overrides.contains_key(&2));
    assert!(
        root.join("workspace-2").exists(),
        "cache dir must stay while a pending close can still use the context"
    );
    assert!(manager.pending_workspace_context_cleanups.contains(&2));
    assert_eq!(
        super::workspace_context::next_available_workspace_id(&root, &[1]),
        Some(3),
        "deleted id must not be reused while its cache dir remains"
    );
    assert_eq!(manager.active_workspace_id, Workspace::DEFAULT_ID);
    assert!(manager
        .tabs
        .iter()
        .all(|tab| tab.workspace_id == Workspace::DEFAULT_ID));
    let active = manager
        .tabs
        .iter()
        .find(|tab| tab.id == active_id)
        .expect("active tab");
    assert_eq!(active.state, TabState::Active);
    let background = manager
        .tabs
        .iter()
        .find(|tab| tab.id == background_id)
        .expect("background tab");
    assert_eq!(background.state, TabState::Hibernated);
    assert!(manager
        .pending_browser_spawns
        .iter()
        .any(|(id, _, _)| *id == active_id));
    assert!(!manager
        .pending_browser_spawns
        .iter()
        .any(|(id, _, _)| *id == background_id));
    assert!(!manager.tab_context_buckets.contains_key(&active_id));
    assert!(!manager.tab_context_buckets.contains_key(&background_id));

    manager.pending_browser_closes.clear();
    manager.pending_browser_close_buckets.clear();
    manager.pump_events();
    assert!(!root.join("workspace-2").exists());
    assert!(!manager.pending_workspace_context_cleanups.contains(&2));
    assert_eq!(
        super::workspace_context::next_available_workspace_id(&root, &[1]),
        Some(3),
        "retired workspace ids stay monotonic even after cache cleanup"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn deleted_workspace_context_cleanup_waits_for_live_browser_close_and_download() {
    let root = test_workspace_cache_root();
    let mut prefs = BrowserPreferences::default();
    prefs
        .workspace_storage_overrides
        .insert(2, WorkspaceStorageMode::Isolated);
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
        &prefs,
        vec![
            Workspace::default_workspace(),
            Workspace {
                id: 2,
                name: "Work".to_string(),
                icon: WorkspaceIcon::Code,
                color: WorkspaceColor::Green,
                storage_mode: None,
                is_default: false,
                is_active: false,
            },
        ],
        vec![],
    );
    let spec = super::workspace_context::resolve_context_spec(&root, ContextBucket::Isolated(2))
        .expect("prepare isolated cache dir");
    assert!(spec.cache_path.expect("isolated path").is_dir());

    let live_tab = manager.insert_tab_in_workspace(
        Some("https://live.example".to_string()),
        None,
        None,
        true,
        false,
        1,
    );
    manager.pending_browser_spawns.clear();
    manager
        .tab_context_buckets
        .insert(live_tab, ContextBucket::Isolated(2));
    manager.pending_browser_closes.insert(77, Instant::now());
    manager
        .pending_browser_close_buckets
        .insert(77, ContextBucket::Isolated(2));
    let active_download = test_download_info_with_id(90, DownloadState::InProgress);
    manager.record_download(active_download, None);

    manager.delete_workspace(2);
    assert!(root.join("workspace-2").exists());
    assert!(manager.pending_workspace_context_cleanups.contains(&2));

    manager.tab_context_buckets.remove(&live_tab);
    manager.pump_events();
    assert!(
        root.join("workspace-2").exists(),
        "pending close and in-flight download still block cleanup"
    );

    manager.pending_browser_closes.clear();
    manager.pending_browser_close_buckets.clear();
    manager.pump_events();
    assert!(
        root.join("workspace-2").exists(),
        "in-flight download still blocks cleanup"
    );

    manager.set_download_state(90, DownloadState::Completed);
    manager.pump_events();
    assert!(!root.join("workspace-2").exists());
    assert!(!manager.pending_workspace_context_cleanups.contains(&2));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn deleting_workspace_with_same_bucket_keeps_pending_spawn() {
    let root = test_workspace_cache_root();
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
        vec![
            Workspace::default_workspace(),
            Workspace {
                id: 2,
                name: "Work".to_string(),
                icon: WorkspaceIcon::Code,
                color: WorkspaceColor::Green,
                storage_mode: None,
                is_default: false,
                is_active: false,
            },
        ],
        vec![],
    );
    manager.active_workspace_id = 2;
    let active_id = manager.insert_tab_in_workspace(
        Some("https://pending.example".to_string()),
        None,
        None,
        true,
        false,
        2,
    );
    assert!(manager
        .pending_browser_spawns
        .iter()
        .any(|(id, _, _)| *id == active_id));

    manager.delete_workspace(2);

    assert_eq!(
        manager
            .tabs
            .iter()
            .find(|tab| tab.id == active_id)
            .map(|tab| tab.workspace_id),
        Some(Workspace::DEFAULT_ID)
    );
    assert!(
        manager
            .pending_browser_spawns
            .iter()
            .any(|(id, _, _)| *id == active_id),
        "unchanged destination bucket must keep the pending spawn"
    );
    assert_eq!(manager.active_workspace_id, Workspace::DEFAULT_ID);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn can_delete_workspace_matches_delete_workspace_rejections() {
    let mut manager = permission_test_manager();
    assert!(!manager.can_delete_workspace(Workspace::DEFAULT_ID));
    assert!(!manager.can_delete_workspace(Workspace::PRIVATE_ID));
    assert!(!manager.can_delete_workspace(99));
    manager.workspaces.push(Workspace {
        id: 2,
        name: "Work".to_string(),
        icon: WorkspaceIcon::Code,
        color: WorkspaceColor::Green,
        storage_mode: None,
        is_default: false,
        is_active: false,
    });
    assert!(manager.can_delete_workspace(2));
    manager.delete_workspace(2);
    assert!(!manager.can_delete_workspace(2));
}

fn bank_test_manager(root: PathBuf) -> TabManager {
    bank_test_manager_with_workspaces(root, vec![Workspace::default_workspace()])
}

fn bank_test_manager_with_workspaces(root: PathBuf, workspaces: Vec<Workspace>) -> TabManager {
    let (tx, rx) = crossbeam_channel::unbounded();
    TabManager::new(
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
        root,
        &BrowserPreferences::default(),
        workspaces,
        vec![],
    )
}

fn add_bank_test_tab(manager: &mut TabManager) -> u64 {
    manager.ensure_bank_workspace();
    let id = manager.next_tab_id;
    manager.next_tab_id += 1;
    manager.bank_tab_ids.insert(id);
    manager.tabs.push(Tab {
        id,
        workspace_id: Workspace::BANK_ID,
        url: "https://bank.example/".to_string(),
        title: "Bank".to_string(),
        is_loading: false,
        can_go_back: false,
        can_go_forward: false,
        blocked_requests: 0,
        adblock_enabled: Arc::new(AtomicBool::new(true)),
        connection_security: crate::events::ConnectionSecurity::Unknown,
        pinned: false,
        state: TabState::Active,
        browser: None,
        favicon: None,
        devtools: super::TabDevTools::default(),
    });
    manager.active_workspace_id = Workspace::BANK_ID;
    manager.active_tab_id = Some(id);
    manager
        .active_tab_by_workspace
        .insert(Workspace::BANK_ID, id);
    id
}

fn seed_bank_cache_dir(root: &std::path::Path) {
    let dir = root.join("bank");
    std::fs::create_dir_all(&dir).expect("seed bank cache");
    std::fs::write(dir.join("Cookies"), b"encrypted-session").expect("seed bank file");
}

#[derive(Default)]
struct FakeBankState {
    started: Vec<(u64, BankClearStep)>,
    released: usize,
    schedule_failures: VecDeque<(BankClearStep, String)>,
    callback_failures: VecDeque<(BankClearStep, String)>,
}

struct FakeBankBackend {
    state: Rc<RefCell<FakeBankState>>,
    sender: BrowserEventSender,
    auto_respond: bool,
}

impl BankClearBackend for FakeBankBackend {
    fn start_step(&mut self, step: BankClearStep, token: u64) -> Result<(), String> {
        let mut state = self.state.borrow_mut();
        state.started.push((token, step));
        if let Some((failed_step, message)) = state.schedule_failures.front() {
            if *failed_step == step {
                let message = message.clone();
                state.schedule_failures.pop_front();
                return Err(message);
            }
        }
        let callback_failure = if let Some((failed_step, message)) = state.callback_failures.front()
        {
            if *failed_step == step {
                let message = message.clone();
                state.callback_failures.pop_front();
                Some(message)
            } else {
                None
            }
        } else {
            None
        };
        drop(state);
        if self.auto_respond {
            let (success, error) = match callback_failure {
                Some(message) => (false, message),
                None => (true, String::new()),
            };
            let _ = self.sender.send(BrowserEvent::BankCleanupProgress {
                token,
                step,
                success,
                error,
            });
        }
        Ok(())
    }

    fn release(&mut self) {
        self.state.borrow_mut().released += 1;
    }
}

fn install_fake_bank_backend(
    manager: &mut TabManager,
    auto_respond: bool,
) -> Rc<RefCell<FakeBankState>> {
    let state = Rc::new(RefCell::new(FakeBankState::default()));
    manager.bank_clear_backend = Some(Box::new(FakeBankBackend {
        state: Rc::clone(&state),
        sender: manager.event_sender.clone(),
        auto_respond,
    }));
    state
}

#[test]
fn banking_cleanup_success_is_callback_driven_and_waits_for_browser_release() {
    let root = test_workspace_cache_root();
    let mut manager = bank_test_manager(root.clone());
    seed_bank_cache_dir(&root);
    for dir in ["shared", "workspace-2"] {
        let path = root.join(dir);
        std::fs::create_dir_all(&path).expect("seed normal bucket");
        std::fs::write(path.join("keep.txt"), b"keep").expect("seed normal file");
    }
    let tab_id = add_bank_test_tab(&mut manager);
    let fake_state = install_fake_bank_backend(&mut manager, true);
    manager.track_bank_main_browser(tab_id, 99);

    manager.close_tab(tab_id);
    assert!(!manager
        .workspaces
        .iter()
        .any(|workspace| Workspace::is_bank_id(workspace.id)));
    assert!(!manager
        .tabs
        .iter()
        .any(|tab| tab.workspace_id == Workspace::BANK_ID));
    assert!(manager.bank_cleanup_pending());
    assert!(root.join("bank").exists());

    // The first CEF cleanup step stays deferred while the Banking browser is
    // still live; nothing runs before the browser releases its context.
    manager.pump_events();
    assert!(manager.bank_cleanup_pending());
    assert!(root.join("bank").exists());
    assert!(fake_state.borrow().started.is_empty());
    assert_eq!(fake_state.borrow().released, 0);

    manager
        .event_sender
        .send(BrowserEvent::BrowserClosed {
            tab_id,
            browser_id: Some(99),
        })
        .expect("send close");
    manager.pump_events();
    assert!(fake_state.borrow().started.len() <= 1);
    manager.pump_events();
    assert!(!manager.bank_cleanup_pending());
    assert!(!root.join("bank").exists());
    {
        let state = fake_state.borrow();
        let steps: Vec<BankClearStep> = state.started.iter().map(|(_, step)| *step).collect();
        assert_eq!(&steps[..], &BankClearStep::ALL[..6]);
        let tokens: Vec<u64> = state.started.iter().map(|(token, _)| *token).collect();
        let unique: std::collections::HashSet<u64> = tokens.iter().copied().collect();
        assert_eq!(
            unique.len(),
            tokens.len(),
            "each cleanup attempt needs a unique callback token"
        );
        assert_eq!(tokens.last().copied(), Some(manager.bank_clear_token));
        assert!(state.released >= 1);
    }
    assert!(root.join("shared/keep.txt").is_file());
    assert!(root.join("workspace-2/keep.txt").is_file());
    assert!(manager.consume_bank_toasts().is_empty());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn banking_cleanup_failures_retry_with_backoff_and_only_one_toast() {
    let root = test_workspace_cache_root();
    let mut manager = bank_test_manager(root.clone());
    seed_bank_cache_dir(&root);
    let tab_id = add_bank_test_tab(&mut manager);
    let fake_state = install_fake_bank_backend(&mut manager, true);
    {
        let mut state = fake_state.borrow_mut();
        state.callback_failures.push_back((
            BankClearStep::ClearHttpCache,
            "cache clear callback failed".to_string(),
        ));
        state.schedule_failures.push_back((
            BankClearStep::DeleteCookies,
            "missing cookie manager".to_string(),
        ));
    }

    manager.close_tab(tab_id);
    manager.pump_events();
    assert!(manager.bank_cleanup_pending());
    assert!(root.join("bank").exists());
    assert_eq!(
        manager
            .bank_cleanup
            .as_ref()
            .and_then(|job| job.coordinator.current_step()),
        Some(BankClearStep::ClearHttpCache)
    );
    let toasts = manager.consume_bank_toasts();
    assert_eq!(toasts.len(), 1, "failure toast must be deduped");
    assert_eq!(toasts[0].0, ToastKind::Error);
    assert_eq!(toasts[0].1, "Banking cleanup failed");

    // No retry happens before the backoff deadline.
    assert!(!manager.advance_bank_cleanup(Instant::now()));
    assert!(manager.consume_bank_toasts().is_empty());

    // Retry the failed callback step, then hit the DeleteCookies scheduling
    // failure. Both must report/log without emitting a second toast.
    assert!(manager
        .advance_bank_cleanup(Instant::now() + BANK_CLEAR_RETRY_BASE + Duration::from_secs(1)));
    manager.pump_events();
    assert!(manager.bank_cleanup_pending());
    assert!(root.join("bank").exists());
    assert_eq!(
        manager
            .bank_cleanup
            .as_ref()
            .and_then(|job| job.coordinator.current_step()),
        Some(BankClearStep::DeleteCookies)
    );
    assert!(manager.consume_bank_toasts().is_empty());

    // Retry DeleteCookies; the rest of the pipeline completes and removes the
    // Banking cache directory.
    assert!(manager
        .advance_bank_cleanup(Instant::now() + BANK_CLEAR_RETRY_BASE + Duration::from_secs(1)));
    manager.pump_events();
    assert!(!manager.bank_cleanup_pending());
    assert!(!root.join("bank").exists());
    let steps: Vec<BankClearStep> = fake_state
        .borrow()
        .started
        .iter()
        .map(|(_, step)| *step)
        .collect();
    assert_eq!(
        steps,
        vec![
            BankClearStep::CloseAllConnections,
            BankClearStep::ClearHttpCache,
            BankClearStep::ClearHttpCache,
            BankClearStep::ClearHttpAuthCredentials,
            BankClearStep::ClearCertificateExceptions,
            BankClearStep::DeleteCookies,
            BankClearStep::DeleteCookies,
            BankClearStep::FlushStore,
        ]
    );
    assert!(fake_state.borrow().released >= 1);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn banking_exit_failure_persists_report_and_fails_closed_next_launch() {
    let root = test_workspace_cache_root();
    let mut manager = bank_test_manager(root.clone());
    seed_bank_cache_dir(&root);
    for dir in ["shared", "workspace-2"] {
        let path = root.join(dir);
        std::fs::create_dir_all(&path).expect("seed normal bucket");
        std::fs::write(path.join("keep.txt"), b"keep").expect("seed normal file");
    }
    let tab_id = add_bank_test_tab(&mut manager);
    let _fake_state = install_fake_bank_backend(&mut manager, false);
    manager.close_tab(tab_id);
    assert!(manager.bank_cleanup_pending());
    assert!(root.join("bank").exists());

    let message = manager
        .fail_incomplete_bank_cleanup_on_exit()
        .expect("incomplete Banking cleanup reports failure");
    assert!(message.contains("Banking cleanup did not complete before exit"));
    assert_eq!(manager.bank_exit_failure(), Some(message.as_str()));
    assert!(!manager.bank_cleanup_pending());
    let report_path = crate::browser::workspace_context::bank_failure_report_path(&root);
    assert!(report_path.is_file());
    let report = std::fs::read_to_string(&report_path).expect("read report");
    assert!(report.contains("Banking cleanup did not complete before exit"));
    // Residue stays on disk until a later startup purges it.
    assert!(root.join("bank").exists());
    assert!(root.join("shared/keep.txt").is_file());
    assert!(root.join("workspace-2/keep.txt").is_file());

    // Next launch surfaces the persisted failure report, purges stale Bank
    // residue, purges a stale workspace-2 isolated cache for the now-Shared
    // workspace, and preserves the Shared bucket.
    let mut restarted = bank_test_manager_with_workspaces(
        root.clone(),
        vec![
            Workspace::default_workspace(),
            Workspace {
                id: 2,
                name: "Work".to_string(),
                icon: WorkspaceIcon::Code,
                color: WorkspaceColor::Green,
                storage_mode: None,
                is_default: false,
                is_active: false,
            },
        ],
    );
    restarted.pump_events();
    let toasts = restarted.consume_bank_toasts();
    assert!(toasts.iter().any(|(kind, title, message)| {
        *kind == ToastKind::Error
            && title == "Banking"
            && message.contains("Previous Banking cleanup failed before exit")
            && message.contains("Banking cleanup did not complete before exit")
    }));
    assert!(!root.join("bank").exists());
    assert!(!report_path.exists());
    assert!(root.join("shared/keep.txt").is_file());
    assert!(
        !root.join("workspace-2").exists(),
        "stale isolated cache for a Shared workspace must be purged at startup"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[test]
fn banking_startup_purge_failure_reports_and_refuses_bank_workspace() {
    let root = test_workspace_cache_root();
    let outside = root.join("outside-bank-target");
    std::fs::create_dir_all(&outside).expect("seed outside target");
    std::fs::write(outside.join("keep.txt"), b"keep").expect("seed outside file");
    let link = root.join("bank");
    std::os::unix::fs::symlink(&outside, &link).expect("seed bank symlink");

    let mut manager = bank_test_manager(root.clone());
    assert!(manager.bank_startup_failure.is_some());
    manager.pump_events();
    let toasts = manager.consume_bank_toasts();
    assert!(toasts.iter().any(|(kind, title, message)| {
        *kind == ToastKind::Error
            && title == "Banking"
            && message.contains("Banking startup purge failed")
    }));

    manager.new_banking_workspace();
    assert!(
        !manager
            .workspaces
            .iter()
            .any(|workspace| Workspace::is_bank_id(workspace.id)),
        "purge failure must fail closed for Banking"
    );
    assert!(manager.tabs.is_empty());
    assert!(manager.pending_browser_spawns.is_empty());
    assert!(outside.join("keep.txt").is_file());
    assert!(std::fs::symlink_metadata(&link)
        .expect("symlink remains")
        .file_type()
        .is_symlink());
    let _ = std::fs::remove_file(&link);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn banking_workspace_is_ephemeral_and_spawn_waits_for_locked_context() {
    let root = test_workspace_cache_root();
    let mut manager = bank_test_manager(root.clone());
    manager.new_banking_workspace();
    let tab_id = manager
        .tabs
        .iter()
        .find(|tab| Workspace::is_bank_id(tab.workspace_id))
        .map(|tab| tab.id)
        .expect("bank tab created");
    assert!(manager
        .workspaces
        .iter()
        .any(|workspace| Workspace::is_bank_id(workspace.id)));
    assert!(manager.bank_tab_ids.contains(&tab_id));
    assert!(manager.session_snapshots().is_empty());
    let snapshots = manager.workspace_snapshots();
    assert!(snapshots
        .iter()
        .all(|workspace| !Workspace::is_bank_id(workspace.id)));
    assert!(snapshots
        .iter()
        .any(|workspace| workspace.id == Workspace::DEFAULT_ID));

    manager.add_bookmark(tab_id);
    assert!(manager.bookmarks.is_empty());
    let mut info = test_download_info(DownloadState::InProgress);
    info.id = 777;
    info.tab_id = tab_id;
    manager.record_download(info, None);
    assert!(manager.bank_download_ids.contains(&777));
    assert!(manager.downloads.iter().any(|download| download.id == 777));
    assert!(manager.session_snapshots().is_empty());

    // A queued Banking spawn waits while context initialization is pending
    // and never creates an unguarded browser.
    assert!(manager
        .pending_browser_spawns
        .iter()
        .any(|(id, _, _)| *id == tab_id));
    manager.bank_context_state = super::BankContextState::Pending {
        token: 11,
        since: Instant::now(),
    };
    manager.tick();
    assert!(manager
        .pending_browser_spawns
        .iter()
        .any(|(id, _, _)| *id == tab_id));
    assert!(manager.tabs.iter().all(|tab| tab.browser.is_none()));

    // Required credential lock-down failure reports once, refuses spawn, and
    // leaves the tab/spawn queued for a later retry.
    manager
        .event_sender
        .send(BrowserEvent::BankContextInitialized {
            token: 11,
            ready: false,
            error: "credentials_enable_service is unavailable".to_string(),
        })
        .expect("send bank init failure");
    manager.pump_events();
    match &manager.bank_context_state {
        super::BankContextState::Failed {
            error,
            retry_at,
            attempts,
        } => {
            assert!(error.contains("credentials_enable_service"));
            assert_eq!(*attempts, 1);
            assert!(*retry_at > Instant::now());
        }
        other => panic!("expected failed bank context state, got {other:?}"),
    }
    let toasts = manager.consume_bank_toasts();
    assert_eq!(toasts.len(), 1);
    assert_eq!(toasts[0].0, ToastKind::Error);
    assert_eq!(toasts[0].1, "Banking unavailable");
    assert!(toasts[0].2.contains("credentials_enable_service"));
    assert!(manager
        .pending_browser_spawns
        .iter()
        .any(|(id, _, _)| *id == tab_id));
    assert!(manager.tabs.iter().all(|tab| tab.browser.is_none()));

    // A stale/duplicate failure does not duplicate the toast.
    manager
        .event_sender
        .send(BrowserEvent::BankContextInitialized {
            token: 11,
            ready: false,
            error: "duplicate stale failure".to_string(),
        })
        .expect("send stale bank init failure");
    manager.pump_events();
    assert!(manager.consume_bank_toasts().is_empty());

    // Once initialized, the context state becomes ready and the spawn remains
    // queued for the normal spawn drain path.
    manager.bank_context_state = super::BankContextState::Pending {
        token: 12,
        since: Instant::now(),
    };
    manager
        .event_sender
        .send(BrowserEvent::BankContextInitialized {
            token: 12,
            ready: true,
            error: String::new(),
        })
        .expect("send bank init ready");
    manager.pump_events();
    assert_eq!(manager.bank_context_state, super::BankContextState::Ready);
    assert!(manager
        .pending_browser_spawns
        .iter()
        .any(|(id, _, _)| *id == tab_id));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn banking_exit_teardown_starts_cleanup_and_preserves_other_workspaces() {
    let root = test_workspace_cache_root();
    let mut manager = bank_test_manager(root.clone());
    seed_bank_cache_dir(&root);
    for dir in ["shared", "workspace-2"] {
        let path = root.join(dir);
        std::fs::create_dir_all(&path).expect("seed normal bucket");
        std::fs::write(path.join("keep.txt"), b"keep").expect("seed normal file");
    }
    let _tab_id = add_bank_test_tab(&mut manager);
    let fake_state = install_fake_bank_backend(&mut manager, true);

    // Application shutdown closes all browsers and starts Banking cleanup.
    manager.close_all_browsers();
    assert!(manager.shutting_down);
    assert!(manager.pending_browser_spawns.is_empty());
    assert!(!manager
        .workspaces
        .iter()
        .any(|workspace| Workspace::is_bank_id(workspace.id)));
    assert!(!manager
        .tabs
        .iter()
        .any(|tab| tab.workspace_id == Workspace::BANK_ID));
    assert!(manager.bank_cleanup_pending());
    assert!(root.join("bank").exists());

    manager.pump_events();
    assert!(!manager.bank_cleanup_pending());
    assert!(!root.join("bank").exists());
    assert_eq!(manager.fail_incomplete_bank_cleanup_on_exit(), None);
    assert!(fake_state.borrow().released >= 1);
    assert!(root.join("shared/keep.txt").is_file());
    assert!(root.join("workspace-2/keep.txt").is_file());
    let _ = std::fs::remove_dir_all(&root);
}

fn install_test_bank_download(
    manager: &mut TabManager,
    download_id: u32,
    tab_id: u64,
    state: DownloadState,
) {
    let mut info = test_download_info_with_id(download_id, state);
    info.engine = DownloadEngine::Parallel;
    info.tab_id = tab_id;
    info.state = state;
    manager.record_download(info, None);
    let runtime = test_parallel_runtime(
        tab_id,
        std::env::temp_dir().join(format!("kasumi-bank-dl-{download_id}.bin")),
        std::env::temp_dir().join(format!("kasumi-bank-dl-{download_id}.part")),
        false,
    );
    manager.parallel_downloads.insert(download_id, runtime);
    manager.bank_download_ids.insert(download_id);
}

#[test]
fn banking_active_and_paused_downloads_are_canceled_before_close_and_exit_cleanup() {
    let root = test_workspace_cache_root();
    let mut manager = bank_test_manager(root.clone());
    seed_bank_cache_dir(&root);
    let tab_id = add_bank_test_tab(&mut manager);
    let fake_state = install_fake_bank_backend(&mut manager, true);
    install_test_bank_download(&mut manager, 810, tab_id, DownloadState::InProgress);
    install_test_bank_download(&mut manager, 811, tab_id, DownloadState::Paused);

    manager.close_tab(tab_id);
    assert!(manager.parallel_downloads.is_empty());
    for id in [810, 811] {
        let row = manager
            .downloads
            .iter()
            .find(|info| info.id == id)
            .expect("bank download row");
        assert!(row.is_finished());
        assert_eq!(row.state, DownloadState::Canceled);
        assert!(manager.bank_download_ids.contains(&id));
    }
    assert!(manager.bank_cleanup_pending());
    assert!(root.join("bank").exists());
    manager.pump_events();
    assert!(!manager.bank_cleanup_pending());
    assert!(!root.join("bank").exists());
    assert_eq!(manager.fail_incomplete_bank_cleanup_on_exit(), None);
    assert!(fake_state.borrow().released >= 1);
    let _ = std::fs::remove_dir_all(&root);

    let root = test_workspace_cache_root();
    let mut manager = bank_test_manager(root.clone());
    seed_bank_cache_dir(&root);
    let tab_id = add_bank_test_tab(&mut manager);
    let fake_state = install_fake_bank_backend(&mut manager, true);
    install_test_bank_download(&mut manager, 820, tab_id, DownloadState::InProgress);
    install_test_bank_download(&mut manager, 821, tab_id, DownloadState::Paused);

    manager.shutdown_downloads();
    assert!(manager.parallel_downloads.is_empty());
    for id in [820, 821] {
        let row = manager
            .downloads
            .iter()
            .find(|info| info.id == id)
            .expect("bank download row");
        assert_eq!(row.state, DownloadState::Canceled);
        assert!(row.is_finished());
    }
    manager.close_all_browsers();
    assert!(manager.bank_cleanup_pending());
    assert!(root.join("bank").exists());
    manager.pump_events();
    assert!(!manager.bank_cleanup_pending());
    assert!(!root.join("bank").exists());
    assert_eq!(manager.fail_incomplete_bank_cleanup_on_exit(), None);
    assert!(fake_state.borrow().released >= 1);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn banking_download_paths_require_ready_context_and_retry_is_safe() {
    let root = test_workspace_cache_root();
    let mut manager = bank_test_manager(root.clone());
    let tab_id = add_bank_test_tab(&mut manager);
    manager.bank_context_state = super::BankContextState::Pending {
        token: 31,
        since: Instant::now(),
    };
    assert!(manager.live_request_context_for_tab(tab_id).is_none());

    let mut info = test_download_info_with_id(901, DownloadState::Interrupted);
    info.engine = DownloadEngine::Parallel;
    info.tab_id = tab_id;
    manager.bank_download_ids.insert(901);
    manager.start_native_download(info);
    assert!(!manager.parallel_downloads.contains_key(&901));
    assert_eq!(
        manager
            .downloads
            .iter()
            .find(|info| info.id == 901)
            .map(|info| info.state),
        Some(DownloadState::Interrupted),
        "Banking download must fail closed when the context is not ready"
    );

    let mut retry = test_download_info_with_id(902, DownloadState::Interrupted);
    retry.engine = DownloadEngine::Parallel;
    retry.tab_id = tab_id;
    manager.bank_download_ids.insert(902);
    manager.record_download(retry, None);
    manager.handle_ui_action(UiAction::RetryDownload { download_id: 902 });
    assert!(!manager.parallel_downloads.contains_key(&902));
    assert_eq!(
        manager
            .downloads
            .iter()
            .find(|info| info.id == 902)
            .map(|info| info.state),
        Some(DownloadState::Interrupted),
        "pending Banking context must leave retry safe without starting"
    );
    assert!(matches!(
        manager.bank_context_state,
        super::BankContextState::Pending { .. }
    ));

    manager.bank_context_state = super::BankContextState::Failed {
        error: "lockdown failed".to_string(),
        retry_at: Instant::now() + Duration::from_secs(60),
        attempts: 1,
    };
    assert!(manager.live_request_context_for_tab(tab_id).is_none());
    let _ = std::fs::remove_dir_all(&root);

    // Retrying a Banking download with a pending context and no active
    // Banking session must not start a transfer and must discard the
    // orphaned pending context.
    let root = test_workspace_cache_root();
    let mut orphaned = bank_test_manager(root.clone());
    orphaned.bank_context_state = super::BankContextState::Pending {
        token: 41,
        since: Instant::now(),
    };
    orphaned.bank_download_ids.insert(903);
    let mut info = test_download_info_with_id(903, DownloadState::Interrupted);
    info.engine = DownloadEngine::Parallel;
    info.tab_id = 1;
    orphaned.record_download(info, None);
    orphaned.handle_ui_action(UiAction::RetryDownload { download_id: 903 });
    assert!(!orphaned.parallel_downloads.contains_key(&903));
    assert_eq!(
        orphaned.bank_context_state,
        super::BankContextState::Uninitialized
    );
    assert!(!orphaned.workspace_contexts.contains(ContextBucket::Bank));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn banking_permission_prompts_flag_bank_and_keep_memory_permissions() {
    let root = test_workspace_cache_root();
    let mut manager = bank_test_manager(root.clone());
    let tab_id = add_bank_test_tab(&mut manager);
    let callback = TestPermissionCallback::default();
    manager.pending_media_permissions.insert(
        401,
        PendingMediaPermission {
            tab_id,
            origin: "https://bank.example".to_string(),
            permissions: MediaAccessPermissions::AUDIO,
            private: false,
            bank: true,
            callback: MediaPermissionCallback::Test(callback.clone()),
            prompt_id: None,
            auto_resolve: None,
        },
    );
    manager.pending_media_permission_queue.push_back(401);
    manager.pending_notification_permissions.insert(
        402,
        super::PendingNotificationPermission {
            tab_id,
            origin: "https://bank.example".to_string(),
            token: "bank-token".to_string(),
            private: false,
            bank: true,
        },
    );
    manager.pending_notification_permission_queue.push_back(402);

    let mut state = ChromeState::default();
    manager.update_chrome_state(&mut state);
    let prompt = state.permission_prompt.expect("bank media prompt");
    assert!(prompt.bank);
    assert!(!prompt.private);
    assert_eq!(prompt.kind, PermissionPromptKind::Media);

    manager.resolve_media_permission(401, true, true);
    assert_eq!(
        callback.granted.load(std::sync::atomic::Ordering::SeqCst),
        1
    );
    assert_eq!(
        manager
            .bank_site_permissions
            .get(&("https://bank.example".to_string(), "microphone".to_string())),
        Some(&true)
    );
    assert!(!manager
        .saved_site_permissions
        .contains_key(&("https://bank.example".to_string(), "microphone".to_string())));
    assert!(!manager
        .private_site_permissions
        .contains_key(&("https://bank.example".to_string(), "microphone".to_string())));

    let mut state = ChromeState::default();
    manager.update_chrome_state(&mut state);
    let prompt = state.permission_prompt.expect("bank notification prompt");
    assert!(prompt.bank);
    assert!(!prompt.private);
    assert_eq!(prompt.kind, PermissionPromptKind::Notifications);
    manager.resolve_notification_permission(402, true, true);
    assert_eq!(
        manager.bank_site_permissions.get(&(
            "https://bank.example".to_string(),
            "notifications".to_string()
        )),
        Some(&true)
    );
    assert!(!manager.saved_site_permissions.contains_key(&(
        "https://bank.example".to_string(),
        "notifications".to_string()
    )));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn banking_browser_id_less_close_and_devtools_tracking_are_scoped() {
    let root = test_workspace_cache_root();
    let mut manager = bank_test_manager(root.clone());
    let first = add_bank_test_tab(&mut manager);
    let second = add_bank_test_tab(&mut manager);
    manager.active_tab_id = None;
    for tab in &mut manager.tabs {
        tab.state = TabState::Hibernated;
        tab.browser = None;
    }
    manager.track_bank_main_browser(first, 101);
    manager.track_bank_main_browser(second, 202);
    manager.bank_spawn_tabs.insert(first);

    manager
        .event_sender
        .send(BrowserEvent::BrowserClosed {
            tab_id: first,
            browser_id: None,
        })
        .expect("send id-less close");
    manager.pump_events();
    assert!(!manager.bank_live_browsers.contains(&101));
    assert!(manager.bank_live_browsers.contains(&202));
    assert!(!manager.bank_main_browsers.contains_key(&first));
    assert_eq!(manager.bank_main_browsers.get(&second), Some(&202));
    assert!(!manager.bank_spawn_tabs.contains(&first));

    manager
        .event_sender
        .send(BrowserEvent::BrowserClosed {
            tab_id: 9999,
            browser_id: None,
        })
        .expect("send unknown-tab close");
    manager.pump_events();
    assert!(
        manager.bank_live_browsers.contains(&202),
        "unknown tab close must not retire another tab's Banking browser"
    );

    manager
        .event_sender
        .send(BrowserEvent::BrowserClosed {
            tab_id: second,
            browser_id: Some(202),
        })
        .expect("send tracked close");
    manager.pump_events();
    assert!(!manager.bank_live_browsers.contains(&202));
    assert!(manager.bank_main_browsers.is_empty());

    let third = add_bank_test_tab(&mut manager);
    manager.track_bank_devtools_browser(third, 303);
    assert!(manager.bank_context_in_use());
    manager
        .event_sender
        .send(BrowserEvent::DevToolsClosed {
            tab_id: third,
            browser_id: Some(303),
        })
        .expect("send devtools close");
    manager.pump_events();
    assert!(!manager.bank_live_browsers.contains(&303));
    assert!(!manager.bank_devtools_browsers.contains_key(&third));
    let _ = std::fs::remove_dir_all(&root);

    // DevTools browsers block Banking cleanup release until DevToolsClosed.
    let root = test_workspace_cache_root();
    let mut manager = bank_test_manager(root.clone());
    seed_bank_cache_dir(&root);
    let tab_id = add_bank_test_tab(&mut manager);
    let fake_state = install_fake_bank_backend(&mut manager, true);
    manager.track_bank_devtools_browser(tab_id, 404);
    manager.close_tab(tab_id);
    assert!(manager.bank_cleanup_pending());
    assert!(root.join("bank").exists());
    assert!(
        fake_state.borrow().started.is_empty(),
        "Banking cleanup must wait for tracked DevTools browser release"
    );
    manager.pump_events();
    assert!(fake_state.borrow().started.is_empty());
    manager
        .event_sender
        .send(BrowserEvent::DevToolsClosed {
            tab_id,
            browser_id: Some(404),
        })
        .expect("send devtools release");
    manager.pump_events();
    manager.pump_events();
    assert!(!manager.bank_cleanup_pending());
    assert!(!root.join("bank").exists());
    assert!(manager.bank_live_browsers.is_empty());
    assert!(manager.bank_devtools_browsers.is_empty());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn banking_report_path_errors_fail_closed_and_refused_open_toasts() {
    let root = test_workspace_cache_root();
    let report_path = crate::browser::workspace_context::bank_failure_report_path(&root);
    std::fs::create_dir_all(&report_path).expect("directory at report path");
    let mut manager = bank_test_manager(root.clone());
    assert!(manager.bank_startup_failure.is_some());
    manager.pump_events();
    let toasts = manager.consume_bank_toasts();
    assert!(toasts.iter().any(|(kind, title, message)| {
        *kind == ToastKind::Error
            && title == "Banking"
            && message.contains("Could not read previous Banking cleanup report")
    }));
    manager.new_banking_workspace();
    assert!(!manager
        .workspaces
        .iter()
        .any(|workspace| Workspace::is_bank_id(workspace.id)));
    assert!(manager.tabs.is_empty());
    let refused = manager.consume_bank_toasts();
    assert!(refused.iter().any(|(kind, title, message)| {
        *kind == ToastKind::Error
            && title == "Banking unavailable"
            && message.contains("Banking is disabled for this launch")
    }));
    std::fs::remove_dir(&report_path).expect("remove report directory");
    let _ = std::fs::remove_dir_all(&root);

    #[cfg(unix)]
    {
        let root = test_workspace_cache_root();
        let outside = root.join("outside-report-target");
        std::fs::write(&outside, b"untouched").expect("seed outside");
        let report_path = crate::browser::workspace_context::bank_failure_report_path(&root);
        std::os::unix::fs::symlink(&outside, &report_path).expect("seed report symlink");
        let manager = bank_test_manager(root.clone());
        assert!(manager.bank_startup_failure.is_some());
        assert_eq!(
            std::fs::read(&outside).expect("outside readable"),
            b"untouched"
        );
        std::fs::remove_file(&report_path).expect("remove symlink");
        let _ = std::fs::remove_dir_all(&root);
    }

    // Refusal while cleanup is pending must also surface a native toast.
    let root = test_workspace_cache_root();
    let mut manager = bank_test_manager(root.clone());
    seed_bank_cache_dir(&root);
    let tab_id = add_bank_test_tab(&mut manager);
    let _fake_state = install_fake_bank_backend(&mut manager, false);
    manager.close_tab(tab_id);
    assert!(manager.bank_cleanup_pending());
    let tab_count = manager.tabs.len();
    let _ = manager.consume_bank_toasts();
    manager.new_banking_workspace();
    assert!(!manager
        .workspaces
        .iter()
        .any(|workspace| Workspace::is_bank_id(workspace.id)));
    assert_eq!(manager.tabs.len(), tab_count);
    let toasts = manager.consume_bank_toasts();
    assert!(toasts.iter().any(|(kind, title, message)| {
        *kind == ToastKind::Error
            && title == "Banking unavailable"
            && message.contains("cleanup is still pending")
    }));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn rehome_discards_pending_permission_picker_and_capture_state() {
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
    let callback = add_pending_permission(&mut manager, 10, 1);
    manager.desktop_capture_authorizations.insert(
        1,
        DesktopCaptureAuthorization::new("https://chat.example".to_string(), Instant::now()),
    );
    manager.pending_display_media_pickers.insert(
        "kdm-1".to_string(),
        super::PendingDisplayMediaPicker {
            tab_id: 1,
            picker: crate::ui::chrome::DisplayMediaPicker {
                tab_id: 1,
                token: "kdm-1".to_string(),
                origin: "https://chat.example".to_string(),
                sources: Vec::new(),
            },
        },
    );
    manager.move_tab_to_workspace(1, 2);
    assert!(manager.pending_media_permissions.is_empty());
    assert!(manager.pending_display_media_pickers.is_empty());
    assert!(manager.desktop_capture_authorizations.is_empty());
    assert_eq!(callback.calls(), 0, "discarded callbacks are never invoked");
    assert_eq!(manager.tabs[0].workspace_id, 2);
    let _ = std::fs::remove_dir_all(&manager.workspace_cache_root);
}

#[test]
fn stale_cleanup_tombstone_never_deletes_recreated_isolated_workspace() {
    let mut manager = permission_test_manager();
    let root = manager.workspace_cache_root.clone();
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
    let cache_dir = root.join("workspace-2");
    std::fs::create_dir_all(&cache_dir).expect("seed isolated cache");
    std::fs::write(cache_dir.join("Cookies"), b"new-workspace").expect("seed cache file");
    manager.pending_workspace_context_cleanups.push(2);
    manager.cleanup_pending_workspace_contexts();
    assert!(
        !manager.pending_workspace_context_cleanups.contains(&2),
        "stale tombstone must be dropped for a live isolated workspace"
    );
    assert!(cache_dir.join("Cookies").is_file());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn isolated_download_cleanup_is_scoped_to_its_bucket() {
    let mut manager = permission_test_manager();
    let root = manager.workspace_cache_root.clone();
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
    let cache_dir = root.join("workspace-2");
    std::fs::create_dir_all(&cache_dir).expect("seed isolated cache");
    let normal_download = test_download_info_with_id(55, DownloadState::InProgress);
    manager.record_download(normal_download, None);
    assert_eq!(
        manager.download_context_buckets.get(&55),
        Some(&ContextBucket::Shared)
    );
    manager.delete_workspace(2);
    assert!(
        !cache_dir.exists(),
        "a download in the Shared bucket must not block cleanup of Isolated(2)"
    );
    assert!(!manager.pending_workspace_context_cleanups.contains(&2));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn leaving_isolated_storage_schedules_old_cache_cleanup() {
    let mut manager = permission_test_manager();
    let root = manager.workspace_cache_root.clone();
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
    let cache_dir = root.join("workspace-2");
    std::fs::create_dir_all(&cache_dir).expect("seed isolated cache");
    manager.apply_preferences(&BrowserPreferences::default());
    assert_eq!(
        manager.context_bucket_for_workspace(2),
        ContextBucket::Shared
    );
    assert!(!cache_dir.exists());
    assert!(!manager.pending_workspace_context_cleanups.contains(&2));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn clearing_completed_downloads_preserves_ephemeral_rows() {
    let mut manager = permission_test_manager();
    let root = manager.workspace_cache_root.clone();
    let mut normal = test_download_info_with_id(1, DownloadState::Completed);
    normal.tab_id = 1;
    let mut private = test_download_info_with_id(2, DownloadState::Completed);
    private.tab_id = 10;
    let mut bank = test_download_info_with_id(3, DownloadState::Completed);
    bank.tab_id = 11;
    manager.downloads = vec![normal, private, bank];
    manager.private_download_ids.insert(2);
    manager.bank_download_ids.insert(3);
    manager.active_workspace_id = Workspace::DEFAULT_ID;
    manager.handle_ui_action(UiAction::ClearCompletedDownloads);
    assert!(manager.downloads.iter().all(|download| download.id != 1));
    assert!(manager.downloads.iter().any(|download| download.id == 2));
    assert!(manager.downloads.iter().any(|download| download.id == 3));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn banking_cleanup_waits_for_pending_context_initialization() {
    let root = test_workspace_cache_root();
    let mut manager = bank_test_manager(root.clone());
    seed_bank_cache_dir(&root);
    let tab_id = add_bank_test_tab(&mut manager);
    let fake_state = install_fake_bank_backend(&mut manager, true);
    manager.bank_context_state = super::BankContextState::Pending {
        token: 7,
        since: Instant::now(),
    };
    manager.close_tab(tab_id);
    assert!(manager.bank_cleanup_pending());
    assert!(manager.bank_cleanup.is_none());
    manager.pump_events();
    assert!(fake_state.borrow().started.is_empty());
    manager
        .event_sender
        .send(BrowserEvent::BankContextInitialized {
            token: 7,
            ready: true,
            error: String::new(),
        })
        .expect("send context initialized");
    for _ in 0..6 {
        manager.pump_events();
    }
    assert!(!manager.bank_cleanup_pending());
    assert!(root.join("bank").exists() == false);
    assert!(!fake_state.borrow().started.is_empty());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn banking_cleanup_waits_for_in_flight_devtools_creation() {
    let root = test_workspace_cache_root();
    let mut manager = bank_test_manager(root.clone());
    seed_bank_cache_dir(&root);
    let tab_id = add_bank_test_tab(&mut manager);
    let fake_state = install_fake_bank_backend(&mut manager, true);
    manager
        .bank_pending_devtools_creates
        .insert(tab_id, Instant::now());
    manager.close_tab(tab_id);
    manager.pump_events();
    assert!(manager.bank_cleanup_pending());
    assert!(fake_state.borrow().started.is_empty());
    manager.bank_pending_devtools_creates.remove(&tab_id);
    for _ in 0..6 {
        manager.pump_events();
    }
    assert!(!manager.bank_cleanup_pending());
    assert!(!root.join("bank").exists());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn banking_cleanup_ignores_stale_callback_tokens_and_steps() {
    let root = test_workspace_cache_root();
    let mut manager = bank_test_manager(root.clone());
    seed_bank_cache_dir(&root);
    let tab_id = add_bank_test_tab(&mut manager);
    let fake_state = install_fake_bank_backend(&mut manager, false);
    manager.close_tab(tab_id);
    manager.pump_events();
    let (token, step) = fake_state
        .borrow()
        .started
        .first()
        .copied()
        .expect("cleanup scheduled first step");
    assert_eq!(step, BankClearStep::CloseAllConnections);
    manager
        .event_sender
        .send(BrowserEvent::BankCleanupProgress {
            token: token.wrapping_add(999),
            step,
            success: true,
            error: String::new(),
        })
        .expect("send stale token callback");
    manager.pump_events();
    assert_eq!(fake_state.borrow().started.len(), 1);
    assert_eq!(
        manager
            .bank_cleanup
            .as_ref()
            .and_then(|job| job.current_callback_token),
        Some(token)
    );
    manager
        .event_sender
        .send(BrowserEvent::BankCleanupProgress {
            token,
            step: BankClearStep::FlushStore,
            success: true,
            error: String::new(),
        })
        .expect("send wrong-step callback");
    manager.pump_events();
    assert_eq!(fake_state.borrow().started.len(), 1);
    manager
        .event_sender
        .send(BrowserEvent::BankCleanupProgress {
            token,
            step,
            success: true,
            error: String::new(),
        })
        .expect("send matching callback");
    manager.pump_events();
    assert_eq!(fake_state.borrow().started.len(), 2);
    assert_eq!(
        fake_state.borrow().started[1].1,
        BankClearStep::ClearHttpCache
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn banking_navigation_titles_and_downloads_never_emit_sqlite_writes() {
    let (mut manager, mut db_rx, _normal_tab_id) = test_manager_with_storage();
    manager.new_banking_workspace();
    let bank_tab_id = manager
        .tabs
        .iter()
        .find(|tab| Workspace::is_bank_id(tab.workspace_id))
        .map(|tab| tab.id)
        .expect("banking tab created");
    let _ = drain_db_commands(&mut db_rx);

    manager.handle_browser_event(BrowserEvent::AddressChange {
        tab_id: bank_tab_id,
        url: "https://bank.example/account".to_string(),
        sequence: 0,
    });
    manager.handle_browser_event(BrowserEvent::TitleChange {
        tab_id: bank_tab_id,
        title: "Bank Account".to_string(),
        sequence: 0,
    });
    let mut download = test_download_info_with_id(700, DownloadState::InProgress);
    download.tab_id = bank_tab_id;
    manager.record_download(download, None);
    let mut permission = super::PendingMediaPermission {
        tab_id: bank_tab_id,
        origin: "https://bank.example".to_string(),
        permissions: MediaAccessPermissions::AUDIO,
        private: false,
        bank: true,
        callback: MediaPermissionCallback::Test(TestPermissionCallback::default()),
        prompt_id: None,
        auto_resolve: None,
    };
    permission.bank = true;
    manager.pending_media_permissions.insert(7000, permission);
    manager.pending_media_permission_queue.push_back(7000);
    manager.resolve_media_permission(7000, true, true);
    manager.flush_pending_history_titles();

    let commands = drain_db_commands(&mut db_rx);
    for command in &commands {
        assert!(
            !matches!(
                command,
                DbCommand::RecordVisit { .. }
                    | DbCommand::UpdateHistoryTitle { .. }
                    | DbCommand::SaveDownload { .. }
                    | DbCommand::SaveSitePermission { .. }
            ),
            "Banking activity reached SQLite: {command:?}"
        );
    }
    assert!(manager
        .session_snapshots()
        .iter()
        .all(|tab| !Workspace::is_bank_id(tab.workspace_id)
            && tab.url != "https://bank.example/account"));
    assert!(manager
        .workspace_snapshots()
        .iter()
        .all(|workspace| !Workspace::is_bank_id(workspace.id)));
    assert!(manager
        .bank_site_permissions
        .contains_key(&("https://bank.example".to_string(), "microphone".to_string())));
    assert!(!manager
        .saved_site_permissions
        .contains_key(&("https://bank.example".to_string(), "microphone".to_string())));
    let _ = std::fs::remove_dir_all(&manager.workspace_cache_root);
}

#[test]
fn banking_permission_events_derive_bank_flag_and_keep_decisions_in_memory() {
    let (mut manager, mut db_rx, _normal) = test_manager_with_storage();
    manager.new_banking_workspace();
    let bank_tab_id = manager
        .tabs
        .iter()
        .find(|tab| Workspace::is_bank_id(tab.workspace_id))
        .map(|tab| tab.id)
        .expect("banking tab");
    let _ = drain_db_commands(&mut db_rx);

    let media_callback = TestPermissionCallback::default();
    manager
        .event_sender
        .send(BrowserEvent::MediaAccessPermissionRequested {
            request_id: 801,
            tab_id: bank_tab_id,
            origin: "https://bank.example".to_string(),
            permissions: MediaAccessPermissions::AUDIO,
            callback: MediaPermissionCallback::Test(media_callback.clone()),
            prompt_id: None,
        })
        .expect("queue media permission");
    manager.pump_events();
    let mut state = ChromeState::default();
    manager.update_chrome_state(&mut state);
    let prompt = state.permission_prompt.as_ref().expect("media prompt");
    assert!(prompt.bank);
    assert!(!prompt.private);
    manager.handle_ui_action(UiAction::ResolveMediaAccessPermission {
        request_id: 801,
        granted: true,
        persist: true,
    });
    assert_eq!(media_callback.calls(), 1);
    assert!(manager
        .bank_site_permissions
        .contains_key(&("https://bank.example".to_string(), "microphone".to_string())));
    assert!(manager.saved_site_permissions.is_empty());
    assert!(manager.private_site_permissions.is_empty());

    manager
        .event_sender
        .send(BrowserEvent::NotificationPermissionRequested {
            request_id: 802,
            tab_id: bank_tab_id,
            origin: "https://bank.example".to_string(),
            token: "bank-token".to_string(),
        })
        .expect("queue notification permission");
    manager.pump_events();
    manager.update_chrome_state(&mut state);
    let prompt = state
        .permission_prompt
        .as_ref()
        .expect("notification prompt");
    assert!(prompt.bank);
    assert!(!prompt.private);
    manager.handle_ui_action(UiAction::ResolveNotificationPermission {
        request_id: 802,
        granted: false,
        persist: true,
    });
    assert!(manager.bank_site_permissions.contains_key(&(
        "https://bank.example".to_string(),
        "notifications".to_string()
    )));
    let commands = drain_db_commands(&mut db_rx);
    assert!(
        commands
            .iter()
            .all(|command| !matches!(command, DbCommand::SaveSitePermission { .. })),
        "Banking permission decisions reached SQLite"
    );
    let _ = std::fs::remove_dir_all(&manager.workspace_cache_root);
}

#[test]
fn cef_engine_banking_download_retry_reopens_only_in_banking_workspace() {
    let root = test_workspace_cache_root();
    let mut manager = bank_test_manager(root.clone());
    let bank_tab_id = add_bank_test_tab(&mut manager);
    let mut info = test_download_info_with_id(905, DownloadState::Interrupted);
    info.engine = DownloadEngine::Cef;
    info.tab_id = bank_tab_id;
    info.url = "https://bank.example/statement".to_string();
    manager.bank_download_ids.insert(905);
    manager.record_download(info, None);
    let before_tabs = manager.tabs.len();

    manager.handle_ui_action(UiAction::RetryDownload { download_id: 905 });
    assert_eq!(manager.tabs.len(), before_tabs + 1);
    let new_tab = manager
        .tabs
        .iter()
        .find(|tab| tab.url == "https://bank.example/statement")
        .expect("banking URL reopened");
    assert_eq!(new_tab.workspace_id, Workspace::BANK_ID);
    assert!(manager.bank_tab_ids.contains(&new_tab.id));
    assert!(manager
        .session_snapshots()
        .iter()
        .all(|tab| !Workspace::is_bank_id(tab.workspace_id)));

    // Retry is refused while Banking cleanup is pending.
    let mut cleanup = super::BankCleanupCoordinator::new(false);
    let _ = cleanup.take_ready_step(Instant::now());
    manager.bank_cleanup = Some(super::BankCleanupJob {
        token: 1,
        coordinator: cleanup,
        current_callback_token: None,
    });
    let tabs_before_cleanup = manager.tabs.len();
    let mut info2 = test_download_info_with_id(906, DownloadState::Interrupted);
    info2.engine = DownloadEngine::Cef;
    info2.tab_id = bank_tab_id;
    info2.url = "https://bank.example/second".to_string();
    manager.bank_download_ids.insert(906);
    manager.record_download(info2, None);
    manager.handle_ui_action(UiAction::RetryDownload { download_id: 906 });
    assert_eq!(manager.tabs.len(), tabs_before_cleanup);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn bank_context_initialization_times_out_and_ignores_stale_callback() {
    let root = test_workspace_cache_root();
    let mut manager = bank_test_manager(root.clone());
    let expired_since = Instant::now() - super::BANK_CONTEXT_INIT_TIMEOUT - Duration::from_secs(1);
    manager.bank_context_state = super::BankContextState::Pending {
        token: 51,
        since: expired_since,
    };
    let now = Instant::now();
    manager.advance_bank_context(now);
    match &manager.bank_context_state {
        super::BankContextState::Failed {
            attempts, retry_at, ..
        } => {
            assert_eq!(*attempts, 1);
            assert!(*retry_at > now);
        }
        other => panic!("expected Failed bank context state, got {other:?}"),
    }
    let toasts = manager.consume_bank_toasts();
    assert!(toasts
        .iter()
        .any(|(kind, title, _)| *kind == ToastKind::Error && title == "Banking unavailable"));
    let before = manager.bank_context_state.clone();
    manager.handle_browser_event(BrowserEvent::BankContextInitialized {
        token: 51,
        ready: true,
        error: String::new(),
    });
    assert_eq!(manager.bank_context_state, before);
    assert!(manager.bank_cleanup.is_none());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn banking_cleanup_without_context_uses_cache_only_and_succeeds() {
    let root = test_workspace_cache_root();
    let mut manager = bank_test_manager(root.clone());
    seed_bank_cache_dir(&root);
    let tab_id = add_bank_test_tab(&mut manager);
    manager.close_tab(tab_id);
    for _ in 0..4 {
        manager.pump_events();
    }
    assert!(!manager.bank_cleanup_pending());
    assert!(!root.join("bank").exists());
    assert!(manager.consume_bank_toasts().is_empty());
    assert!(manager.fail_incomplete_bank_cleanup_on_exit().is_none());
    let _ = std::fs::remove_dir_all(&root);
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
fn create_workspace_skips_leftover_cache_dirs_and_retired_ids() {
    let mut manager = permission_test_manager();
    let root = manager.workspace_cache_root.clone();
    std::fs::create_dir_all(root.join("workspace-2")).expect("leftover workspace cache dir");
    manager.create_workspace(
        "Alpha".to_string(),
        WorkspaceIcon::Code,
        WorkspaceColor::Teal,
    );
    let first_id = manager
        .workspaces
        .iter()
        .find(|workspace| workspace.name == "Alpha")
        .map(|workspace| workspace.id)
        .expect("created workspace");
    assert_eq!(first_id, 3, "leftover workspace-2 dir must be skipped");
    manager.delete_workspace(first_id);
    manager.create_workspace(
        "Beta".to_string(),
        WorkspaceIcon::Code,
        WorkspaceColor::Teal,
    );
    let second_id = manager
        .workspaces
        .iter()
        .find(|workspace| workspace.name == "Beta")
        .map(|workspace| workspace.id)
        .expect("second created workspace");
    assert_eq!(second_id, 4, "deleted workspace id must remain retired");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn pending_browser_close_and_create_tracking_expire_and_requeue_active_tab() {
    let mut manager = permission_test_manager();
    add_permission_test_tab(&mut manager, 5);
    manager.active_tab_id = Some(5);
    manager
        .pending_browser_closes
        .insert(77, Instant::now() - Duration::from_secs(60));
    manager
        .pending_browser_close_buckets
        .insert(77, ContextBucket::Isolated(2));
    manager.pending_browser_closes.insert(78, Instant::now());
    manager
        .tab_bridge_tokens
        .insert(5, Arc::new(std::sync::atomic::AtomicU64::new(42)));
    manager.pending_browser_create_info.insert(
        9,
        super::PendingBrowserCreate {
            tab_id: 5,
            bucket: ContextBucket::Shared,
            since: Instant::now() - Duration::from_secs(60),
        },
    );
    manager.pending_browser_creates = 1;
    manager.tab_active_spawn_generation.insert(5, 9);
    manager.tab_context_buckets.insert(5, ContextBucket::Shared);
    manager.pending_browser_spawns.clear();

    manager.expire_orphaned_bank_tracking(Instant::now());

    assert!(!manager.pending_browser_closes.contains_key(&77));
    assert!(!manager.pending_browser_close_buckets.contains_key(&77));
    assert!(
        manager.pending_browser_closes.contains_key(&78),
        "fresh pending closes must remain tracked"
    );
    assert!(manager.pending_browser_create_info.is_empty());
    assert_eq!(manager.pending_browser_creates, 0);
    assert!(!manager.tab_active_spawn_generation.contains_key(&5));
    assert!(!manager.tab_context_buckets.contains_key(&5));
    assert!(
        manager
            .pending_browser_spawns
            .iter()
            .any(|(tab_id, _, _)| *tab_id == 5),
        "expired active creation must requeue the still-active tab"
    );
    let _ = std::fs::remove_dir_all(&manager.workspace_cache_root);
}

#[test]
fn bank_context_in_use_includes_pending_close_buckets() {
    let root = test_workspace_cache_root();
    let mut manager = bank_test_manager(root.clone());
    assert!(!manager.bank_context_in_use());
    manager.bank_pending_creates = 0;
    manager
        .pending_browser_close_buckets
        .insert(91, ContextBucket::Bank);
    assert!(
        manager.bank_context_in_use(),
        "pending Bank close must keep Banking context in use"
    );
    manager.pending_browser_close_buckets.clear();
    assert!(!manager.bank_context_in_use());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn record_bank_context_failure_removes_bank_cache_dir() {
    let root = test_workspace_cache_root();
    let mut manager = bank_test_manager(root.clone());
    seed_bank_cache_dir(&root);
    assert!(root.join("bank").exists());
    manager.record_bank_context_failure("lockdown failed".to_string(), Instant::now());
    assert!(!root.join("bank").exists());
    assert!(manager
        .workspace_contexts
        .get(ContextBucket::Bank)
        .is_none());
    assert!(matches!(
        manager.bank_context_state,
        super::BankContextState::Failed { .. }
    ));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn fail_incomplete_bank_cleanup_on_exit_handles_pending_context_branch() {
    let root = test_workspace_cache_root();
    let mut manager = bank_test_manager(root.clone());
    seed_bank_cache_dir(&root);
    manager.bank_cleanup_requested = true;
    assert!(manager.bank_cleanup_pending());
    let message = manager
        .fail_incomplete_bank_cleanup_on_exit()
        .expect("pending cleanup context reports exit failure");
    assert!(message.contains("pending context initialization"));
    assert!(!manager.bank_cleanup_pending());
    assert_eq!(manager.bank_exit_failure(), Some(message.as_str()));
    assert_eq!(
        manager.bank_context_state,
        super::BankContextState::Uninitialized
    );
    let report = crate::browser::workspace_context::bank_failure_report_path(&root);
    assert!(report.is_file());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn repeated_bank_cleanup_deferral_keeps_pending_state() {
    let root = test_workspace_cache_root();
    let mut manager = bank_test_manager(root.clone());
    seed_bank_cache_dir(&root);
    let tab_id = add_bank_test_tab(&mut manager);
    manager.bank_context_state = super::BankContextState::Pending {
        token: 11,
        since: Instant::now(),
    };
    manager.start_bank_cleanup(Instant::now());
    assert!(manager.bank_cleanup_requested);
    assert!(manager.bank_cleanup.is_none());
    assert!(manager.bank_cleanup_pending());

    // A second request while the context stays pending remains deferred and
    // does not drop the pending flag or start a job early.
    manager.start_bank_cleanup(Instant::now());
    assert!(manager.bank_cleanup_requested);
    assert!(manager.bank_cleanup.is_none());
    assert!(manager.bank_cleanup_pending());
    let _ = manager.tabs.iter().map(|tab| tab.id).collect::<Vec<_>>();
    let _ = tab_id;
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn expire_orphaned_bank_tracking_expires_seeded_stale_devtools_and_live_entries() {
    let root = test_workspace_cache_root();
    let mut manager = bank_test_manager(root.clone());
    let tab_id = add_bank_test_tab(&mut manager);
    let stale = Instant::now() - super::BANK_TRACKING_STALE_TIMEOUT - Duration::from_secs(1);
    manager.bank_pending_devtools_creates.insert(tab_id, stale);
    manager.bank_live_browsers.insert(404);
    manager.bank_tracking_since.insert(404, stale);
    manager.bank_main_browsers.insert(tab_id, 404);
    manager.expire_orphaned_bank_tracking(Instant::now());
    assert!(!manager.bank_pending_devtools_creates.contains_key(&tab_id));
    assert!(!manager.bank_live_browsers.contains(&404));
    assert!(manager.bank_main_browsers.is_empty());
    assert!(!manager.bank_tracking_since.contains_key(&404));

    // Fresh tracking is retained.
    let fresh_tab = add_bank_test_tab(&mut manager);
    manager
        .bank_pending_devtools_creates
        .insert(fresh_tab, Instant::now());
    manager.expire_orphaned_bank_tracking(Instant::now());
    assert!(manager
        .bank_pending_devtools_creates
        .contains_key(&fresh_tab));
    let _ = std::fs::remove_dir_all(&root);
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
fn pre_cef_hygiene_failure_skips_startup_cache_mutation() {
    let root = test_workspace_cache_root();
    std::fs::create_dir_all(root.join("workspace-9")).expect("seed orphan workspace dir");
    std::fs::create_dir_all(root.join("bank")).expect("seed bank cache dir");
    std::fs::write(root.join("bank/Cookies"), b"bank-data").expect("seed bank file");
    let report_path = crate::browser::workspace_context::bank_failure_report_path(&root);
    std::fs::write(&report_path, b"previous cleanup failure").expect("seed report");
    let (tx, rx) = crossbeam_channel::unbounded();
    let mut manager = TabManager::new_with_initial_hygiene_failure(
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
        Some("pre-CEF legacy migration failed".to_string()),
        &BrowserPreferences::default(),
        vec![Workspace::default_workspace()],
        vec![],
    );
    assert!(manager.workspace_cache_hygiene_failure.is_some());
    assert!(
        !root.join(".workspace-id-high-water").exists(),
        "floor must not be written after pre-CEF hygiene failure"
    );
    assert!(
        root.join("workspace-9").exists(),
        "orphan purge must be skipped after pre-CEF hygiene failure"
    );
    assert!(
        root.join("bank/Cookies").is_file(),
        "bank startup purge must be skipped after pre-CEF hygiene failure"
    );
    assert!(
        report_path.is_file(),
        "bank failure report must not be consumed after pre-CEF hygiene failure"
    );
    assert!(manager
        .resolve_workspace_context(ContextBucket::Shared)
        .is_err());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn new_banking_workspace_refuses_when_cache_hygiene_failed() {
    let root = test_workspace_cache_root();
    let mut manager = bank_test_manager(root.clone());
    manager.record_workspace_cache_hygiene_failure("legacy profile migration failed".to_string());
    manager.new_banking_workspace();
    assert!(
        !manager
            .workspaces
            .iter()
            .any(|workspace| Workspace::is_bank_id(workspace.id)),
        "hygiene failure must block creating a Banking workspace"
    );
    assert!(manager.tabs.is_empty());
    assert!(manager.pending_browser_spawns.is_empty());
    let toasts = manager.consume_bank_toasts();
    assert!(toasts.iter().any(|(kind, title, message)| {
        *kind == ToastKind::Error
            && title == "Banking unavailable"
            && message.contains("legacy profile migration failed")
    }));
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
fn startup_purge_keeps_only_currently_isolated_cache_dirs() {
    let root = test_workspace_cache_root();
    for dir in ["workspace-2", "workspace-3"] {
        std::fs::create_dir_all(root.join(dir)).expect("seed cache");
        std::fs::write(root.join(dir).join("Cookies"), b"stale").expect("seed file");
    }
    let mut prefs = BrowserPreferences::default();
    prefs
        .workspace_storage_overrides
        .insert(3, WorkspaceStorageMode::Isolated);
    let (tx, rx) = crossbeam_channel::unbounded();
    let manager = TabManager::new(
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
        &prefs,
        vec![
            Workspace::default_workspace(),
            Workspace {
                id: 2,
                name: "Shared".to_string(),
                icon: WorkspaceIcon::Code,
                color: WorkspaceColor::Green,
                storage_mode: Some(WorkspaceStorageMode::Shared),
                is_default: false,
                is_active: false,
            },
            Workspace {
                id: 3,
                name: "Isolated".to_string(),
                icon: WorkspaceIcon::Code,
                color: WorkspaceColor::Blue,
                storage_mode: Some(WorkspaceStorageMode::Isolated),
                is_default: false,
                is_active: false,
            },
        ],
        vec![],
    );
    assert!(
        !root.join("workspace-2").exists(),
        "stale isolated cache for a Shared workspace must be purged"
    );
    assert!(
        root.join("workspace-3/Cookies").is_file(),
        "currently Isolated workspace cache must be retained"
    );
    assert!(manager.workspace_cache_hygiene_failure.is_none());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn workspace_cache_hygiene_failure_blocks_persistent_and_bank_spawns() {
    let mut manager = permission_test_manager();
    let root = manager.workspace_cache_root.clone();
    manager.record_workspace_cache_hygiene_failure("legacy migration failed".to_string());
    assert!(manager.workspace_cache_hygiene_failure.is_some());
    assert!(manager
        .resolve_workspace_context(ContextBucket::Shared)
        .is_err());
    assert!(manager
        .resolve_workspace_context(ContextBucket::Isolated(2))
        .is_err());
    assert!(manager.create_bank_context(Instant::now()).is_err());
    // The combined failure message keeps both startup and recorded reasons.
    manager.record_workspace_cache_hygiene_failure("second failure".to_string());
    let combined = manager
        .workspace_cache_hygiene_failure
        .as_deref()
        .unwrap_or_default();
    assert!(combined.contains("legacy migration failed"));
    assert!(combined.contains("second failure"));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn close_all_browsers_captures_open_buckets_before_clearing() {
    let mut manager = permission_test_manager();
    manager
        .tab_context_buckets
        .insert(7, ContextBucket::Isolated(2));
    manager.tab_context_buckets.insert(8, ContextBucket::Bank);
    let captured = manager.capture_open_tab_buckets();
    assert_eq!(captured.get(&7), Some(&ContextBucket::Isolated(2)));
    assert_eq!(captured.get(&8), Some(&ContextBucket::Bank));
    assert!(
        manager.tab_context_buckets.is_empty(),
        "live tracking map is cleared after capture"
    );
    let _ = std::fs::remove_dir_all(&manager.workspace_cache_root);
}

#[test]
fn browser_created_uses_captured_spawn_bucket_not_live_preferences() {
    assert!(browser_created_installs_captured_bucket(
        true,
        Some(7),
        7,
        ContextBucket::Isolated(2),
        Some(ContextBucket::Isolated(2)),
    ));
    assert!(
        !browser_created_installs_captured_bucket(
            true,
            Some(8),
            7,
            ContextBucket::Isolated(2),
            Some(ContextBucket::Isolated(2)),
        ),
        "superseded generation must not install"
    );
    assert!(
        !browser_created_installs_captured_bucket(
            true,
            Some(7),
            7,
            ContextBucket::Isolated(2),
            Some(ContextBucket::Shared),
        ),
        "tab tracked bucket mismatch must reject the captured creation"
    );
    assert!(!browser_created_installs_captured_bucket(
        false,
        Some(7),
        7,
        ContextBucket::Shared,
        Some(ContextBucket::Shared),
    ));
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
fn shared_policy_switch_keeps_live_isolated_bucket_until_release() {
    let mut manager = permission_test_manager();
    let root = manager.workspace_cache_root.clone();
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
    let cache_dir = root.join("workspace-2");
    std::fs::create_dir_all(&cache_dir).expect("isolated cache dir");
    manager
        .tab_context_buckets
        .insert(42, ContextBucket::Isolated(2));
    manager.apply_preferences(&BrowserPreferences::default());
    assert_eq!(
        manager.context_bucket_for_workspace(2),
        ContextBucket::Shared
    );
    assert!(
        cache_dir.exists(),
        "live tab buckets keep the old isolated cache until released"
    );
    assert!(manager.pending_workspace_context_cleanups.contains(&2));
    manager.tab_context_buckets.remove(&42);
    manager.pump_events();
    assert!(!cache_dir.exists());
    assert!(!manager.pending_workspace_context_cleanups.contains(&2));
    let _ = std::fs::remove_dir_all(&root);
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
fn ready_bank_context_still_refuses_spawn_after_mid_session_hygiene_failure() {
    let root = test_workspace_cache_root();
    let mut manager = bank_test_manager(root.clone());
    manager.bank_context_state = super::BankContextState::Ready;
    // A mid-session floor write failure (for example during workspace
    // create/delete) sets the fail-closed hygiene state while the Bank context
    // was already Ready.
    manager.record_workspace_cache_hygiene_failure(
        "workspace id high-water floor write failed".to_string(),
    );
    let error = match manager.acquire_bank_context(Instant::now()) {
        Err(error) => error,
        Ok(_) => panic!("ready Banking context must still be refused after hygiene failure"),
    };
    assert!(error.contains("workspace id high-water floor write failed"));
    assert!(
        manager.workspace_cache_hygiene_blocks_bucket(ContextBucket::Shared),
        "persistent buckets stay blocked"
    );
    assert!(
        manager.workspace_cache_hygiene_blocks_bucket(ContextBucket::Bank),
        "Banking stays blocked"
    );
    assert!(
        !manager.workspace_cache_hygiene_blocks_bucket(ContextBucket::Private),
        "private contexts remain allowed under hygiene failure"
    );
    // A queued Bank spawn must not create a browser while hygiene is failed.
    let tab_id = add_bank_test_tab(&mut manager);
    manager.active_tab_id = Some(tab_id);
    manager.pending_browser_spawns.push_back((
        tab_id,
        "https://bank.example/".to_string(),
        super::BrowserSpawnMode::ActiveOnly,
    ));
    assert!(!manager.drain_browser_spawns());
    assert!(
        manager
            .pending_browser_spawns
            .iter()
            .any(|(id, _, _)| *id == tab_id),
        "refused spawn remains queued and retryable"
    );
    assert!(manager.tabs.iter().all(|tab| tab.browser.is_none()));
    let _ = std::fs::remove_dir_all(&root);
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
fn bookkeep_browser_created_installs_captured_bucket_and_handles_bank_tracking() {
    let root = test_workspace_cache_root();
    let mut manager = bank_test_manager_with_workspaces(
        root.clone(),
        vec![
            Workspace::default_workspace(),
            Workspace {
                id: 2,
                name: "Isolated".to_string(),
                icon: WorkspaceIcon::Code,
                color: WorkspaceColor::Green,
                storage_mode: Some(WorkspaceStorageMode::Isolated),
                is_default: false,
                is_active: true,
            },
        ],
    );
    manager.pending_browser_spawns.clear();
    manager.pending_navigation_checks.clear();
    manager.workspaces[1].is_active = true;
    manager.active_workspace_id = 2;
    let tab_id = manager.next_tab_id;
    manager.next_tab_id += 1;
    manager.tabs.push(Tab {
        id: tab_id,
        workspace_id: 2,
        url: "https://isolated.example/".to_string(),
        title: "Isolated".to_string(),
        is_loading: false,
        can_go_back: false,
        can_go_forward: false,
        blocked_requests: 0,
        adblock_enabled: Arc::new(AtomicBool::new(true)),
        connection_security: crate::events::ConnectionSecurity::Unknown,
        pinned: false,
        state: TabState::Active,
        browser: None,
        favicon: None,
        devtools: super::TabDevTools::default(),
    });
    manager.active_tab_id = Some(tab_id);
    // Preferences change to Shared while creation is in flight; the captured
    // spawn bucket must still be installed.
    manager
        .workspace_storage_overrides
        .insert(2, WorkspaceStorageMode::Shared);
    manager.sync_workspace_storage_modes();
    assert_eq!(
        manager.context_bucket_for_workspace(2),
        ContextBucket::Shared
    );
    manager.pending_browser_creates = 1;
    manager.pending_browser_create_info.insert(
        7,
        super::PendingBrowserCreate {
            tab_id,
            bucket: ContextBucket::Isolated(2),
            since: Instant::now(),
        },
    );
    manager.tab_active_spawn_generation.insert(tab_id, 7);
    manager
        .tab_context_buckets
        .insert(tab_id, ContextBucket::Isolated(2));
    let disposition = manager.bookkeep_browser_created(tab_id, 7, ContextBucket::Isolated(2), 900);
    assert_eq!(
        disposition,
        super::BrowserCreatedDisposition::Install {
            bucket: ContextBucket::Isolated(2),
            browser_id: 900,
        }
    );
    assert_eq!(manager.pending_browser_creates, 0);
    assert!(manager.pending_browser_create_info.is_empty());
    assert!(!manager.tab_active_spawn_generation.contains_key(&tab_id));
    assert_eq!(manager.tab_browser_generations.get(&tab_id), Some(&7));
    assert_eq!(
        manager.tab_context_buckets.get(&tab_id),
        Some(&ContextBucket::Isolated(2))
    );

    // Bank captured creation installs and tracks the live main browser.
    let bank_tab = add_bank_test_tab(&mut manager);
    manager.pending_browser_creates = 1;
    manager.pending_browser_create_info.insert(
        8,
        super::PendingBrowserCreate {
            tab_id: bank_tab,
            bucket: ContextBucket::Bank,
            since: Instant::now(),
        },
    );
    manager.bank_pending_creates = 1;
    manager.bank_spawn_tabs.insert(bank_tab);
    manager.tab_active_spawn_generation.insert(bank_tab, 8);
    manager
        .tab_context_buckets
        .insert(bank_tab, ContextBucket::Bank);
    assert_eq!(
        manager.bookkeep_browser_created(bank_tab, 8, ContextBucket::Bank, 901),
        super::BrowserCreatedDisposition::Install {
            bucket: ContextBucket::Bank,
            browser_id: 901,
        }
    );
    assert_eq!(manager.bank_pending_creates, 0);
    assert!(!manager.bank_spawn_tabs.contains(&bank_tab));
    assert_eq!(manager.tab_browser_generations.get(&bank_tab), Some(&8));
    assert_eq!(manager.bank_main_browsers.get(&bank_tab), Some(&901));
    assert!(manager.bank_live_browsers.contains(&901));
    assert!(manager.bank_tracking_since.contains_key(&901));

    // Unknown/duplicate generation is rejected with the replayed bucket.
    assert_eq!(
        manager.bookkeep_browser_created(tab_id, 999, ContextBucket::Shared, 902),
        super::BrowserCreatedDisposition::Reject {
            bucket: ContextBucket::Shared,
            browser_id: 902,
        }
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn bookkeep_browser_created_rejects_mismatched_and_stale_creations_and_requeues_active_tab() {
    let mut manager = permission_test_manager();
    add_permission_test_tab(&mut manager, 5);
    manager.active_tab_id = Some(5);
    manager.pending_browser_spawns.clear();

    // Mismatched tab id rejects with the registered pending bucket and
    // requeues the still-active original tab.
    manager.pending_browser_creates = 1;
    manager.pending_browser_create_info.insert(
        11,
        super::PendingBrowserCreate {
            tab_id: 5,
            bucket: ContextBucket::Shared,
            since: Instant::now(),
        },
    );
    manager.tab_active_spawn_generation.insert(5, 11);
    manager.tab_context_buckets.insert(5, ContextBucket::Shared);
    manager
        .tab_bridge_tokens
        .insert(5, Arc::new(std::sync::atomic::AtomicU64::new(42)));
    assert_eq!(
        manager.bookkeep_browser_created(6, 11, ContextBucket::Shared, 910),
        super::BrowserCreatedDisposition::Reject {
            bucket: ContextBucket::Shared,
            browser_id: 910,
        }
    );
    assert_eq!(manager.pending_browser_creates, 0);
    assert!(!manager.tab_active_spawn_generation.contains_key(&5));
    assert!(!manager.tab_context_buckets.contains_key(&5));
    assert!(
        !manager.pending_navigation_checks.is_empty()
            || manager
                .pending_browser_spawns
                .iter()
                .any(|(id, _, _)| *id == 5)
    );
    assert!(manager
        .pending_browser_spawns
        .iter()
        .any(|(id, _, _)| *id == 5));

    // Hibernated tab rejects stale creation without requeueing.
    manager.pending_browser_spawns.clear();
    if let Some(tab) = manager.tabs.iter_mut().find(|tab| tab.id == 5) {
        tab.state = TabState::Hibernated;
    }
    manager.pending_browser_creates = 1;
    manager.pending_browser_create_info.insert(
        12,
        super::PendingBrowserCreate {
            tab_id: 5,
            bucket: ContextBucket::Shared,
            since: Instant::now(),
        },
    );
    manager.tab_active_spawn_generation.insert(5, 12);
    manager.tab_context_buckets.insert(5, ContextBucket::Shared);
    assert_eq!(
        manager.bookkeep_browser_created(5, 12, ContextBucket::Shared, 911),
        super::BrowserCreatedDisposition::Reject {
            bucket: ContextBucket::Shared,
            browser_id: 911,
        }
    );
    assert!(!manager.tab_active_spawn_generation.contains_key(&5));
    assert!(!manager.tab_context_buckets.contains_key(&5));
    assert!(manager.pending_browser_spawns.is_empty());
    let _ = std::fs::remove_dir_all(&manager.workspace_cache_root);
}

#[test]
fn expire_orphaned_tracking_handles_bank_creates_and_display_retention() {
    let root = test_workspace_cache_root();
    let mut manager = bank_test_manager(root.clone());
    let bank_tab = add_bank_test_tab(&mut manager);
    manager.active_tab_id = Some(bank_tab);
    manager.pending_browser_spawns.clear();
    manager.pending_browser_creates = 1;
    manager.bank_pending_creates = 1;
    manager.bank_spawn_tabs.insert(bank_tab);
    manager.pending_browser_create_info.insert(
        21,
        super::PendingBrowserCreate {
            tab_id: bank_tab,
            bucket: ContextBucket::Bank,
            since: Instant::now() - Duration::from_secs(60),
        },
    );
    manager.tab_active_spawn_generation.insert(bank_tab, 21);
    manager
        .tab_context_buckets
        .insert(bank_tab, ContextBucket::Bank);
    let now = Instant::now();
    manager.pending_display_media_acks.insert(
        "expired-ack".to_string(),
        super::PendingDisplayMediaAck {
            tab_id: bank_tab,
            origin: "https://bank.example".to_string(),
            device_id: "screen:1:0".to_string(),
            audio_requested: false,
            expires_at: now - Duration::from_secs(1),
        },
    );
    manager.pending_display_media_acks.insert(
        "fresh-ack".to_string(),
        super::PendingDisplayMediaAck {
            tab_id: bank_tab,
            origin: "https://bank.example".to_string(),
            device_id: "screen:1:0".to_string(),
            audio_requested: false,
            expires_at: now + Duration::from_secs(30),
        },
    );
    manager.desktop_capture_authorizations.insert(
        bank_tab,
        super::DesktopCaptureAuthorization {
            origin: "https://bank.example".to_string(),
            remaining: 1,
            expires_at: now - Duration::from_secs(1),
        },
    );

    manager.expire_orphaned_bank_tracking(now);

    assert!(manager.pending_browser_create_info.is_empty());
    assert_eq!(manager.pending_browser_creates, 0);
    assert_eq!(manager.bank_pending_creates, 0);
    assert!(!manager.bank_spawn_tabs.contains(&bank_tab));
    assert!(!manager.tab_active_spawn_generation.contains_key(&bank_tab));
    assert!(!manager.tab_context_buckets.contains_key(&bank_tab));
    assert!(
        manager.pending_display_media_acks.contains_key("fresh-ack"),
        "unexpired display ack must be retained"
    );
    assert!(
        !manager
            .pending_display_media_acks
            .contains_key("expired-ack"),
        "expired display ack must be removed"
    );
    assert!(
        manager.desktop_capture_authorizations.is_empty(),
        "expired desktop capture authorization must be removed"
    );
    assert!(
        manager
            .pending_browser_spawns
            .iter()
            .any(|(id, _, _)| *id == bank_tab),
        "expired active Bank creation requeues retryably"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn close_all_browsers_production_path_captures_and_clears_bucket_tracking() {
    let root = test_workspace_cache_root();
    let mut manager = bank_test_manager(root.clone());
    seed_bank_cache_dir(&root);
    add_permission_test_tab(&mut manager, 1);
    let bank_tab = add_bank_test_tab(&mut manager);
    manager.active_workspace_id = Workspace::BANK_ID;
    manager.active_tab_id = Some(bank_tab);
    manager
        .tab_context_buckets
        .insert(1, ContextBucket::Isolated(2));
    manager
        .tab_context_buckets
        .insert(bank_tab, ContextBucket::Bank);
    manager
        .tab_bridge_tokens
        .insert(1, Arc::new(std::sync::atomic::AtomicU64::new(77)));
    manager.pending_browser_spawns.push_back((
        1,
        "https://example.com/".to_string(),
        super::BrowserSpawnMode::ActiveOnly,
    ));

    manager.close_all_browsers();

    assert!(manager.shutting_down);
    assert!(
        manager.tab_context_buckets.is_empty(),
        "production shutdown path captures and clears live bucket tracking"
    );
    assert!(manager.pending_browser_spawns.is_empty());
    assert!(manager.pending_navigation_checks.is_empty());
    assert!(manager.tab_bridge_tokens.is_empty());
    assert!(!manager
        .tabs
        .iter()
        .any(|tab| Workspace::is_bank_id(tab.workspace_id)));
    assert!(!manager
        .workspaces
        .iter()
        .any(|workspace| Workspace::is_bank_id(workspace.id)));
    assert!(!Workspace::is_bank_id(manager.active_workspace_id));
    assert!(
        !root.join("bank").exists(),
        "Banking cache cleanup runs from production close_all_browsers"
    );
    let _ = std::fs::remove_dir_all(&root);
}

fn tab_adblock_enabled(manager: &TabManager, tab_id: u64) -> bool {
    manager
        .tabs
        .iter()
        .find(|tab| tab.id == tab_id)
        .map(|tab| tab.adblock_enabled.load(Ordering::Acquire))
        .unwrap_or_else(|| panic!("missing tab {tab_id}"))
}

fn tab_blocked_requests(manager: &TabManager, tab_id: u64) -> u32 {
    manager
        .tabs
        .iter()
        .find(|tab| tab.id == tab_id)
        .map(|tab| tab.blocked_requests)
        .unwrap_or_else(|| panic!("missing tab {tab_id}"))
}

fn effective_tab_adblock(manager: &TabManager, tab_id: u64) -> bool {
    crate::browser::adblocker::effective_tab_adblock_enabled(
        manager.adblock_enabled.load(Ordering::Acquire),
        tab_adblock_enabled(manager, tab_id),
    )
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
