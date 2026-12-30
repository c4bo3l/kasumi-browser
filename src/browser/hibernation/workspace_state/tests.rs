use super::super::{
    browser_created_installs_captured_bucket, browser_created_spawn_matches, insertion_index,
    normalize_workspace_selection, pinned_insert_index, record_media_permission,
    record_site_permission_decision, DesktopCaptureAuthorization, Tab, TabManager, TabState,
};
use crate::browser::workspace_context::ContextBucket;
use crate::config::{
    BrowserPreferences, Workspace, WorkspaceColor, WorkspaceIcon, WorkspaceStartupBehavior,
    WorkspaceStorageMode,
};
use crate::events::{
    BrowserEvent, BrowserEventSender, DownloadEngine, DownloadNotificationKind, DownloadState,
    UiAction,
};
use crate::storage::db::{DbCommand, SessionTabSnapshot, StorageHandle};
use crate::storage::import::BrowserProfile;
use crate::ui::platform_view::ContentRect;
use std::collections::BTreeMap;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::browser::hibernation::test_support::*;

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
        mixed_content: crate::events::MixedContent::None,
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
            devtools: super::super::TabDevTools::default(),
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
            devtools: super::super::TabDevTools::default(),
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
            devtools: super::super::TabDevTools::default(),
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
            devtools: super::super::TabDevTools::default(),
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
        super::super::FindResultSnapshot {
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

    let shared_spec = super::super::workspace_context::resolve_context_spec(&root, shared_a)
        .expect("shared spec");
    let shared_spec_b = super::super::workspace_context::resolve_context_spec(&root, shared_b)
        .expect("shared spec b");
    let isolated_spec_a = super::super::workspace_context::resolve_context_spec(&root, isolated_a)
        .expect("isolated spec a");
    let isolated_spec_b = super::super::workspace_context::resolve_context_spec(&root, isolated_b)
        .expect("isolated spec b");
    let private_spec = super::super::workspace_context::resolve_context_spec(&root, private)
        .expect("private spec");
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
    assert!(super::super::workspace_context::resolve_context_spec(
        &root,
        ContextBucket::Isolated(2)
    )
    .is_err());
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
    let spec =
        super::super::workspace_context::resolve_context_spec(&root, ContextBucket::Isolated(2))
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
        super::super::workspace_context::next_available_workspace_id(&root, &[1]),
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
        super::super::workspace_context::next_available_workspace_id(&root, &[1]),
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
    let spec =
        super::super::workspace_context::resolve_context_spec(&root, ContextBucket::Isolated(2))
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
        super::super::PendingDisplayMediaPicker {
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
        super::super::PendingBrowserCreate {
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
        super::super::PendingBrowserCreate {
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
        super::super::BrowserCreatedDisposition::Reject {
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
        super::super::PendingBrowserCreate {
            tab_id: 5,
            bucket: ContextBucket::Shared,
            since: Instant::now(),
        },
    );
    manager.tab_active_spawn_generation.insert(5, 12);
    manager.tab_context_buckets.insert(5, ContextBucket::Shared);
    assert_eq!(
        manager.bookkeep_browser_created(5, 12, ContextBucket::Shared, 911),
        super::super::BrowserCreatedDisposition::Reject {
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
        super::super::BrowserSpawnMode::ActiveOnly,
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

#[test]
fn deleting_workspace_rehome_cancels_pending_reputation_and_clears_interstitial_state() {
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
        root,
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
                is_active: true,
            },
        ],
        vec![],
    );
    manager.active_workspace_id = 2;
    manager
        .workspace_storage_overrides
        .insert(2, WorkspaceStorageMode::Isolated);
    let tab_id = manager.insert_tab_in_workspace(
        Some("https://rehome.fixture.test/".to_string()),
        None,
        None,
        true,
        false,
        2,
    );
    manager
        .tab_context_buckets
        .insert(tab_id, ContextBucket::Isolated(2));
    manager.tab_browser_generations.insert(tab_id, 5);
    manager
        .tab_bridge_tokens
        .insert(tab_id, Arc::new(std::sync::atomic::AtomicU64::new(0)));
    manager.status_event_sequences.insert(tab_id, 9);
    manager.interstitial_by_tab.insert(
        tab_id,
        crate::ui::chrome::InterstitialState {
            tab_id,
            url: "https://malware.fixture.test/".to_string(),
            source: "Cached threat feed".to_string(),
            reason: "fixture".to_string(),
            kind: crate::ui::chrome::InterstitialKind::MaliciousSite,
        },
    );
    manager.interstitial_return_targets.insert(
        tab_id,
        super::super::InterstitialReturnTarget {
            url: "https://rehome.fixture.test/".to_string(),
            title: "Rehome".to_string(),
        },
    );
    let callback = crate::events::TestReputationCheckCallback::default();
    seed_pending_reputation_check(
        &mut manager,
        990,
        tab_id,
        "https://rehome.fixture.test/",
        5,
        Instant::now(),
        callback.clone(),
    );
    manager.pending_browser_spawns.clear();

    manager.delete_workspace(2);

    assert_eq!(callback.calls(), 1);
    assert_eq!(callback.blocked_calls(), 1);
    assert!(manager.pending_reputation_checks.is_empty());
    assert!(!manager.interstitial_by_tab.contains_key(&tab_id));
    assert!(!manager.interstitial_return_targets.contains_key(&tab_id));
    assert!(!manager.tab_browser_generations.contains_key(&tab_id));
    assert!(!manager.tab_bridge_tokens.contains_key(&tab_id));
    assert!(!manager.status_event_sequences.contains_key(&tab_id));
    let tab = manager
        .tabs
        .iter()
        .find(|tab| tab.id == tab_id)
        .expect("tab");
    assert_eq!(tab.workspace_id, Workspace::DEFAULT_ID);
    assert!(manager.recently_closed.is_empty());
}
