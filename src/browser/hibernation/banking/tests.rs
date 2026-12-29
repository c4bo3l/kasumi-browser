use super::super::{
    normalize_banking_spawn_url, retarget_pending_http_target, BrowserSpawnMode,
    PendingMediaPermission, Tab, TabState,
};
use super::{
    banking_frame_is_main, banking_navigation_action, banking_navigation_outcome,
    certificate_error_event, certificate_error_reason, log_banking_navigation_blocked,
    log_banking_navigation_upgraded, redact_banking_url, upgrade_http_to_https,
    BankingNavigationAction,
};
use crate::browser::workspace_context::{BankClearStep, ContextBucket, BANK_CLEAR_RETRY_BASE};
use crate::config::{Workspace, WorkspaceColor, WorkspaceIcon, WorkspaceStorageMode};
use crate::events::{
    BrowserEvent, DownloadEngine, DownloadState, MediaAccessPermissions, MediaPermissionCallback,
    TestPermissionCallback, UiAction,
};
use crate::storage::db::DbCommand;
use crate::ui::chrome::{ChromeState, PermissionPromptKind, ToastKind};
use std::io::{self, Write};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::browser::hibernation::test_support::*;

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
        super::super::PendingNavigationCheck {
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
        super::super::PendingNavigationCheck {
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
        super::super::PendingNavigationCheck {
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
        super::super::PendingNavigationCheck {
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
        super::super::PendingNavigationCheck {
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
            mixed_content: crate::events::MixedContent::None,
        };
        tab.devtools.docked = true;
        tab.devtools.windowed = true;
        tab.devtools.detach_after_close = true;
        tab.devtools.pending_create = Some((super::super::DevToolsMode::Docked, Instant::now()));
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
        super::super::PendingNavigationCheck {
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
            mixed_content: crate::events::MixedContent::None,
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
    manager.bank_context_state = super::super::BankContextState::Failed {
        error: "waiting to retry".to_string(),
        retry_at: Instant::now() + Duration::from_secs(60),
        attempts: 1,
    };
    manager.pending_navigation_checks.insert(
        tab_id,
        super::super::PendingNavigationCheck {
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
        super::super::PendingNavigationCheck {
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
    manager.bank_context_state = super::super::BankContextState::Pending {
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
        super::super::BankContextState::Failed {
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
    manager.bank_context_state = super::super::BankContextState::Pending {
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
    assert_eq!(
        manager.bank_context_state,
        super::super::BankContextState::Ready
    );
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
    manager.bank_context_state = super::super::BankContextState::Pending {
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
        super::super::BankContextState::Pending { .. }
    ));

    manager.bank_context_state = super::super::BankContextState::Failed {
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
    orphaned.bank_context_state = super::super::BankContextState::Pending {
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
        super::super::BankContextState::Uninitialized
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
        super::super::PendingNotificationPermission {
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
fn banking_cleanup_waits_for_pending_context_initialization() {
    let root = test_workspace_cache_root();
    let mut manager = bank_test_manager(root.clone());
    seed_bank_cache_dir(&root);
    let tab_id = add_bank_test_tab(&mut manager);
    let fake_state = install_fake_bank_backend(&mut manager, true);
    manager.bank_context_state = super::super::BankContextState::Pending {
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
    let mut permission = super::super::PendingMediaPermission {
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
    let mut cleanup = super::super::BankCleanupCoordinator::new(false);
    let _ = cleanup.take_ready_step(Instant::now());
    manager.bank_cleanup = Some(super::super::BankCleanupJob {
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
    let expired_since =
        Instant::now() - super::super::BANK_CONTEXT_INIT_TIMEOUT - Duration::from_secs(1);
    manager.bank_context_state = super::super::BankContextState::Pending {
        token: 51,
        since: expired_since,
    };
    let now = Instant::now();
    manager.advance_bank_context(now);
    match &manager.bank_context_state {
        super::super::BankContextState::Failed {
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
        super::super::BankContextState::Failed { .. }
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
        super::super::BankContextState::Uninitialized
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
    manager.bank_context_state = super::super::BankContextState::Pending {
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
    let stale = Instant::now() - super::super::BANK_TRACKING_STALE_TIMEOUT - Duration::from_secs(1);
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
fn ready_bank_context_still_refuses_spawn_after_mid_session_hygiene_failure() {
    let root = test_workspace_cache_root();
    let mut manager = bank_test_manager(root.clone());
    manager.bank_context_state = super::super::BankContextState::Ready;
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
        super::super::BrowserSpawnMode::ActiveOnly,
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
        devtools: super::super::TabDevTools::default(),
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
        super::super::PendingBrowserCreate {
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
        super::super::BrowserCreatedDisposition::Install {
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
        super::super::PendingBrowserCreate {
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
        super::super::BrowserCreatedDisposition::Install {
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
        super::super::BrowserCreatedDisposition::Reject {
            bucket: ContextBucket::Shared,
            browser_id: 902,
        }
    );
    let _ = std::fs::remove_dir_all(&root);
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
        super::super::PendingBrowserCreate {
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
        super::super::PendingDisplayMediaAck {
            tab_id: bank_tab,
            origin: "https://bank.example".to_string(),
            device_id: "screen:1:0".to_string(),
            audio_requested: false,
            expires_at: now - Duration::from_secs(1),
        },
    );
    manager.pending_display_media_acks.insert(
        "fresh-ack".to_string(),
        super::super::PendingDisplayMediaAck {
            tab_id: bank_tab,
            origin: "https://bank.example".to_string(),
            device_id: "screen:1:0".to_string(),
            audio_requested: false,
            expires_at: now + Duration::from_secs(30),
        },
    );
    manager.desktop_capture_authorizations.insert(
        bank_tab,
        super::super::DesktopCaptureAuthorization {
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
fn certificate_error_event_only_blocks_banking_tabs() {
    assert!(certificate_error_event(false, true, 7, "https://example.com", "reason").is_none());
    assert!(certificate_error_event(true, false, 7, "https://bank.example", "reason").is_none());
    let event = certificate_error_event(true, true, 7, "https://bank.example", "certificate error")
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
fn banking_log_redaction_omits_path_query_fragment_port_and_userinfo() {
    let redacted =
        redact_banking_url("https://user:secret@Bank.Example:8443/pay/transfer?token=abc#frag");
    assert_eq!(redacted.scheme, "https");
    assert_eq!(redacted.host, "bank.example");
    let described = redacted.describe();
    assert!(described.contains("scheme=https"));
    assert!(described.contains("host=bank.example"));
    for forbidden in [
        "user", "secret", "8443", "pay", "transfer", "token", "abc", "frag",
    ] {
        assert!(
            !described.contains(forbidden),
            "leaked {forbidden:?}: {described}"
        );
    }

    let view_source =
        redact_banking_url("view-source:http://user:pass@inner.example:8080/secret/path?q=1");
    assert_eq!(view_source.scheme, "http");
    assert_eq!(view_source.host, "inner.example");
    assert!(!view_source.describe().contains("secret"));
    assert!(!view_source.describe().contains("pass"));

    let malformed = redact_banking_url("https://user:secret@[invalid/path?token=1");
    assert_eq!(malformed.scheme, "https");
    assert_eq!(malformed.host, "");
    assert!(!malformed.describe().contains("secret"));
    assert!(!malformed.describe().contains("token"));

    let not_url = redact_banking_url("not a url /secret?token=user:pass");
    assert_eq!(not_url.scheme, "unknown");
    assert_eq!(not_url.host, "");
    assert!(!not_url.describe().contains("secret"));
    assert!(!not_url.describe().contains("pass"));

    for opaque in [
        "alice@bank.example/transfer",
        "supersecret",
        "alice:secret@bank.example/transfer",
    ] {
        let redacted = redact_banking_url(opaque);
        assert_eq!(redacted.scheme, "unknown", "opaque input {opaque:?}");
        assert_eq!(redacted.host, "", "opaque input {opaque:?}");
        let described = redacted.describe();
        assert!(!described.contains("alice"));
        assert!(!described.contains("secret"));
        assert!(!described.contains("supersecret"));
    }
}

struct LogCapture(Arc<Mutex<Vec<u8>>>);
impl Write for LogCapture {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if let Ok(mut captured) = self.0.lock() {
            captured.extend_from_slice(buf);
        }
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogCapture {
    type Writer = LogCapture;
    fn make_writer(&'a self) -> Self::Writer {
        LogCapture(Arc::clone(&self.0))
    }
}

#[test]
fn banking_blocked_and_upgraded_logs_contain_only_tab_scheme_host_and_reason() {
    let captured = Arc::new(Mutex::new(Vec::<u8>::new()));
    let subscriber = tracing_subscriber::fmt()
        .with_writer(LogCapture(Arc::clone(&captured)))
        .with_ansi(false)
        .with_max_level(tracing::Level::TRACE)
        .finish();
    tracing::subscriber::with_default(subscriber, || {
        log_banking_navigation_blocked(
            77,
            "https://user:secret@Bank.Example:8443/pay/transfer?token=abc#frag",
            "Banking blocked a non-GET plain-HTTP navigation",
        );
        log_banking_navigation_upgraded(
            77,
            "http://user:secret@bank.example:80/account?next=secret#frag",
        );
    });
    let output = {
        let guard = captured.lock().expect("capture lock");
        String::from_utf8_lossy(&guard).into_owned()
    };
    assert!(output.contains("tab 77"), "missing tab id: {output}");
    assert!(output.contains("scheme=https"), "missing scheme: {output}");
    assert!(
        output.contains("host=bank.example"),
        "missing host: {output}"
    );
    assert!(
        output.contains("reason=Banking blocked a non-GET plain-HTTP navigation"),
        "missing reason: {output}"
    );
    assert!(
        output.contains("reason=plain-HTTP-to-HTTPS"),
        "missing upgrade reason: {output}"
    );
    for forbidden in [
        "secret",
        "user",
        "8443",
        "pay/transfer",
        "token=abc",
        "#frag",
        "account",
        "next=",
    ] {
        assert!(
            !output.contains(forbidden),
            "log leaked URL part {forbidden:?}: {output}"
        );
    }
}

#[test]
fn banking_certificate_error_toasts_are_active_workspace_scoped_and_deduped_per_navigation() {
    let root = test_workspace_cache_root();
    let mut manager = bank_test_manager(root.clone());
    let tab_id = add_bank_test_tab(&mut manager);
    let first_reason = certificate_error_reason(cef::Errorcode::CERT_DATE_INVALID);
    let second_reason = certificate_error_reason(cef::Errorcode::CERT_COMMON_NAME_INVALID);
    // Different reasons would defeat queue_bank_toast's exact-message dedupe;
    // the per-navigation marker must keep this to one toast.
    for (url, reason) in [
        (
            "https://user:secret@bank.example/login?token=1",
            &first_reason,
        ),
        (
            "https://user:secret@bank.example/login?token=2",
            &second_reason,
        ),
    ] {
        manager
            .event_sender
            .send(BrowserEvent::BankingConnectionBlocked {
                tab_id,
                url: url.to_string(),
                reason: reason.clone(),
            })
            .expect("send certificate error");
    }
    assert!(manager.pump_events());
    let toasts = manager.consume_bank_toasts();
    assert_eq!(toasts.len(), 1, "repeated cert errors must show one toast");
    assert_eq!(toasts[0].1, "Banking");
    assert_eq!(toasts[0].2, first_reason);

    // The marker persists after the toast is consumed, suppressing later
    // certificate errors for the same navigation.
    let third_reason = certificate_error_reason(cef::Errorcode::CERT_AUTHORITY_INVALID);
    manager
        .event_sender
        .send(BrowserEvent::BankingConnectionBlocked {
            tab_id,
            url: "https://bank.example/still-same-navigation".to_string(),
            reason: third_reason,
        })
        .expect("send consumed-navigation cert error");
    assert!(manager.pump_events());
    assert!(
        manager.consume_bank_toasts().is_empty(),
        "same navigation must not toast again after consumption"
    );

    // A new navigation (loading starts) resets the per-navigation marker.
    manager
        .event_sender
        .send(BrowserEvent::LoadingStateChange {
            tab_id,
            is_loading: true,
            can_go_back: false,
            can_go_forward: false,
        })
        .expect("send loading start");
    manager
        .event_sender
        .send(BrowserEvent::BankingConnectionBlocked {
            tab_id,
            url: "https://bank.example/second".to_string(),
            reason: second_reason.clone(),
        })
        .expect("send next cert error");
    assert!(manager.pump_events());
    assert_eq!(
        manager.consume_bank_toasts().len(),
        1,
        "new navigation may show one fresh cert-error toast"
    );

    // While another workspace is active, no Banking cert-error toast appears.
    manager.active_workspace_id = Workspace::DEFAULT_ID;
    manager
        .event_sender
        .send(BrowserEvent::BankingConnectionBlocked {
            tab_id,
            url: "https://bank.example/third".to_string(),
            reason: second_reason,
        })
        .expect("send background cert error");
    assert!(manager.pump_events());
    assert!(
        manager.consume_bank_toasts().is_empty(),
        "background Banking cert error must not toast in active workspace"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn banking_non_certificate_blocks_still_queue_redacted_toast_path() {
    let mut manager = permission_test_manager();
    add_permission_test_tab(&mut manager, 9);
    if let Some(tab) = manager.tabs.iter_mut().find(|tab| tab.id == 9) {
        tab.workspace_id = Workspace::BANK_ID;
        tab.url = "https://bank.example/".to_string();
    }
    manager.active_workspace_id = Workspace::BANK_ID;
    manager
        .event_sender
        .send(BrowserEvent::BankingConnectionBlocked {
            tab_id: 9,
            url: "https://user:secret@bank.example/account?token=1".to_string(),
            reason: "Banking blocked a non-GET plain-HTTP navigation".to_string(),
        })
        .expect("send blocked");
    assert!(manager.pump_events());
    let toasts = manager.consume_bank_toasts();
    assert_eq!(toasts.len(), 1);
    assert_eq!(toasts[0].1, "Banking");
    assert_eq!(
        toasts[0].2,
        "Banking blocked a non-GET plain-HTTP navigation"
    );
}

#[test]
fn banking_event_pump_logs_blocked_and_upgraded_navigation_without_url_parts() {
    let root = test_workspace_cache_root();
    let mut manager = bank_test_manager(root.clone());
    let tab_id = add_bank_test_tab(&mut manager);
    manager.banking_upgrade_frame_seam.insert(tab_id);
    if let Some(tab) = manager.tabs.iter_mut().find(|tab| tab.id == tab_id) {
        tab.url = "http://user:secret@bank.example:80/pay/transfer?token=abc".to_string();
    }
    manager
        .event_sender
        .send(BrowserEvent::BankingConnectionBlocked {
            tab_id,
            url: "https://user:secret@bank.example:8443/account?token=abc#frag".to_string(),
            reason: "Banking blocked a non-GET plain-HTTP navigation".to_string(),
        })
        .expect("send blocked event");
    manager
        .event_sender
        .send(BrowserEvent::BankingHttpsUpgrade {
            tab_id,
            url: "https://user:secret@bank.example:80/pay/transfer?token=abc".to_string(),
        })
        .expect("send upgrade event");

    let captured = Arc::new(Mutex::new(Vec::<u8>::new()));
    let subscriber = tracing_subscriber::fmt()
        .with_writer(LogCapture(Arc::clone(&captured)))
        .with_ansi(false)
        .with_max_level(tracing::Level::TRACE)
        .finish();
    tracing::subscriber::with_default(subscriber, || {
        assert!(manager.pump_events());
    });
    let output = {
        let guard = captured.lock().expect("capture lock");
        String::from_utf8_lossy(&guard).into_owned()
    };
    assert!(
        output.contains(&format!("Banking connection blocked for tab {tab_id}")),
        "missing blocked log: {output}"
    );
    assert!(
        output.contains(&format!(
            "Banking upgraded plain-HTTP navigation for tab {tab_id}"
        )),
        "missing upgrade log: {output}"
    );
    assert!(output.contains("scheme=https"), "missing scheme: {output}");
    assert!(
        output.contains("host=bank.example"),
        "missing host: {output}"
    );
    assert!(
        output.contains("reason=Banking blocked a non-GET plain-HTTP navigation"),
        "missing blocked reason: {output}"
    );
    assert!(
        output.contains("reason=plain-HTTP-to-HTTPS"),
        "missing upgrade reason: {output}"
    );
    for forbidden in [
        "secret", "user", "8443", "account", "pay", "transfer", "token", "abc", "frag",
    ] {
        assert!(
            !output.contains(forbidden),
            "event pump log leaked {forbidden:?}: {output}"
        );
    }
    let _ = std::fs::remove_dir_all(&root);
}
