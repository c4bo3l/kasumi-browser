use super::{
    apply_command, DbCommand, SessionTabSnapshot, SitePermission, StorageHandle, StorageManager,
};
use crate::config::{BrowserPreferences, Workspace, WorkspaceColor, WorkspaceIcon};
use crate::events::{DownloadEngine, DownloadInfo, DownloadState};
use crate::storage::import::{ImportedBookmark, ImportedVisit};
use rusqlite::{params, Connection};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::sync_channel;
use std::sync::Arc;
use std::time::Duration;
use std::time::{SystemTime, UNIX_EPOCH};

fn test_db_path(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    std::env::temp_dir().join(format!(
        "kasumi-db-test-{label}-{}-{nanos}.db",
        std::process::id()
    ))
}

fn remove_test_db(path: &Path) {
    for suffix in ["", "-wal", "-shm"] {
        let mut candidate = path.as_os_str().to_os_string();
        candidate.push(suffix);
        let _ = std::fs::remove_file(PathBuf::from(candidate));
    }
}

fn fresh_db(label: &str) -> (PathBuf, rusqlite::Connection) {
    let path = test_db_path(label);
    let conn = StorageManager::init_db(&path).expect("test database should initialize");
    (path, conn)
}

#[test]
fn init_db_creates_schema_in_wal_mode() {
    let (path, conn) = fresh_db("schema");
    let mode: String = conn
        .query_row("PRAGMA journal_mode", [], |row| row.get(0))
        .expect("journal mode query");
    assert_eq!(mode, "wal");

    let tables: Vec<String> = conn
        .prepare(
            "SELECT name FROM sqlite_master
                 WHERE type = 'table' AND name NOT LIKE 'sqlite_%'
                 ORDER BY name",
        )
        .expect("sqlite_master query")
        .query_map([], |row| row.get(0))
        .expect("table rows")
        .filter_map(Result::ok)
        .collect();
    assert_eq!(
        tables,
        vec![
            "bookmarks",
            "downloads",
            "history",
            "preferences",
            "session_tabs",
            "site_permissions",
            "threat_feed_entries",
            "workspaces",
        ]
    );

    drop(conn);
    remove_test_db(&path);
}

#[test]
fn init_db_migrates_workspaces_without_default_flag() {
    let path = test_db_path("default-workspace-migration");
    {
        // This is the schema shipped by the first Workspaces build.
        let conn = rusqlite::Connection::open(&path).expect("legacy database");
        conn.execute_batch(
            "CREATE TABLE workspaces (
                     id INTEGER PRIMARY KEY AUTOINCREMENT,
                     name TEXT NOT NULL UNIQUE,
                     icon TEXT NOT NULL DEFAULT 'work',
                     color TEXT NOT NULL DEFAULT 'blue',
                     is_active INTEGER NOT NULL DEFAULT 0,
                     sort_index INTEGER NOT NULL DEFAULT 0
                 );
                 INSERT INTO workspaces (id, name, icon, color, is_active, sort_index)
                 VALUES
                     (1, 'Atreus', 'work', 'blue', 0, 0),
                     (2, 'Atreus 2', 'school', 'purple', 1, 1);",
        )
        .expect("legacy workspaces schema");
    }

    let workspaces = StorageManager::load_workspaces(&path).expect("migrated workspaces load");
    assert_eq!(workspaces.len(), 2);
    assert_eq!(workspaces[0].name, "Atreus");
    assert!(!workspaces[0].is_default);
    assert!(!workspaces[0].is_active);
    assert_eq!(workspaces[1].name, "Atreus 2");
    assert!(workspaces[1].is_default);
    assert!(workspaces[1].is_active);

    remove_test_db(&path);
}

#[test]
fn init_db_migrates_legacy_session_tabs_with_pinned_column() {
    let path = test_db_path("session-migration");
    {
        let conn = rusqlite::Connection::open(&path).expect("legacy database");
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
                 CREATE TABLE session_tabs (
                     tab_index INTEGER PRIMARY KEY,
                     url TEXT NOT NULL,
                     title TEXT NOT NULL DEFAULT '',
                     is_active INTEGER NOT NULL DEFAULT 0,
                     is_hibernated INTEGER NOT NULL DEFAULT 0
                 );
                 INSERT INTO session_tabs (tab_index, url, title, is_active, is_hibernated)
                 VALUES (0, 'https://legacy.example', 'Legacy', 1, 0);",
        )
        .expect("legacy schema");
    }

    let snapshots = StorageManager::load_session(&path).expect("migrated session load");
    assert_eq!(snapshots.len(), 1);
    assert_eq!(snapshots[0].url, "https://legacy.example");
    assert!(!snapshots[0].is_pinned);

    remove_test_db(&path);
}

#[test]
fn session_saves_and_loads_flags_in_order() {
    let (path, mut conn) = fresh_db("session");
    assert!(StorageManager::load_session(&path)
        .expect("empty load")
        .is_empty());

    apply_command(
        &mut conn,
        DbCommand::SaveSession {
            tabs: vec![
                SessionTabSnapshot {
                    workspace_id: 1,
                    url: "https://active.example".to_string(),
                    title: "Active".to_string(),
                    is_active: true,
                    is_hibernated: false,
                    is_pinned: true,
                },
                SessionTabSnapshot {
                    workspace_id: 1,
                    url: "view-source:https://example.com".to_string(),
                    title: "Source".to_string(),
                    is_active: false,
                    is_hibernated: true,
                    is_pinned: false,
                },
            ],
        },
    );

    let snapshots = StorageManager::load_session(&path).expect("saved session load");
    assert_eq!(snapshots.len(), 2);
    assert_eq!(snapshots[0].url, "https://active.example");
    assert!(snapshots[0].is_active);
    assert!(!snapshots[0].is_hibernated);
    assert!(snapshots[0].is_pinned);
    assert_eq!(snapshots[1].url, "view-source:https://example.com");
    assert!(!snapshots[1].is_active);
    assert!(snapshots[1].is_hibernated);
    assert!(!snapshots[1].is_pinned);

    apply_command(
        &mut conn,
        DbCommand::SaveSession {
            tabs: vec![SessionTabSnapshot {
                workspace_id: 1,
                url: "https://only.example".to_string(),
                title: "Only".to_string(),
                is_active: true,
                is_hibernated: false,
                is_pinned: false,
            }],
        },
    );
    let replaced = StorageManager::load_session(&path).expect("replaced session load");
    assert_eq!(replaced.len(), 1);
    assert_eq!(replaced[0].url, "https://only.example");

    drop(conn);
    remove_test_db(&path);
}

#[test]
fn workspaces_save_and_load_with_active_state() {
    let (path, mut conn) = fresh_db("workspaces");
    let default = StorageManager::load_workspaces(&path).expect("default workspace");
    assert_eq!(default.len(), 1);
    assert_eq!(default[0].name, Workspace::DEFAULT_NAME);
    assert!(default[0].is_default);
    assert!(default[0].is_active);

    apply_command(
        &mut conn,
        DbCommand::SaveWorkspaces {
            workspaces: vec![
                Workspace {
                    id: 1,
                    name: "Personal".to_string(),
                    icon: WorkspaceIcon::Work,
                    color: WorkspaceColor::Blue,
                    storage_mode: None,
                    is_default: false,
                    is_active: false,
                },
                Workspace {
                    id: 2,
                    name: "Studio".to_string(),
                    icon: WorkspaceIcon::Palette,
                    color: WorkspaceColor::Purple,
                    storage_mode: None,
                    is_default: true,
                    is_active: true,
                },
            ],
        },
    );

    let saved = StorageManager::load_workspaces(&path).expect("saved workspaces");
    assert_eq!(saved.len(), 2);
    assert_eq!(saved[1].name, "Studio");
    assert_eq!(saved[1].icon, WorkspaceIcon::Palette);
    assert_eq!(saved[1].color, WorkspaceColor::Purple);
    assert!(saved[1].is_default);
    assert!(saved[1].is_active);
    assert!(!saved[0].is_default);
    assert!(!saved[0].is_active);

    drop(conn);
    remove_test_db(&path);
}

#[test]
fn bookmarks_are_grouped_by_workspace_folder() {
    let (path, mut conn) = fresh_db("bookmark-folders");
    apply_command(
        &mut conn,
        DbCommand::AddBookmark {
            workspace_id: 2,
            url: "https://one.example".to_string(),
            title: "One".to_string(),
            folder: "Work".to_string(),
        },
    );
    apply_command(
        &mut conn,
        DbCommand::AddBookmark {
            workspace_id: 1,
            url: "https://two.example".to_string(),
            title: "Two".to_string(),
            folder: "Personal".to_string(),
        },
    );
    apply_command(
        &mut conn,
        DbCommand::AddBookmark {
            workspace_id: 1,
            url: "https://archived.example".to_string(),
            title: "Archived".to_string(),
            folder: "Archived Work".to_string(),
        },
    );
    apply_command(
        &mut conn,
        DbCommand::RenameBookmarkFolder {
            workspace_id: 2,
            from: "Work".to_string(),
            to: "Studio".to_string(),
        },
    );

    let bookmarks = StorageManager::load_bookmarks(&path).expect("bookmarks");
    assert_eq!(bookmarks.len(), 3);
    assert!(bookmarks
        .iter()
        .any(|bookmark| { bookmark.folder == "Studio" && bookmark.url == "https://one.example" }));
    assert!(bookmarks.iter().any(|bookmark| {
        bookmark.folder == "Personal" && bookmark.url == "https://two.example"
    }));
    assert!(bookmarks.iter().any(|bookmark| {
        bookmark.folder == "Archived Work" && bookmark.url == "https://archived.example"
    }));

    drop(conn);
    remove_test_db(&path);
}

#[test]
fn bookmarks_can_be_edited_moved_and_deleted() {
    let (path, mut conn) = fresh_db("bookmark-edits");
    apply_command(
        &mut conn,
        DbCommand::AddBookmark {
            workspace_id: 1,
            url: "https://old.example/page".to_string(),
            title: "Old title".to_string(),
            folder: "Personal".to_string(),
        },
    );
    apply_command(
        &mut conn,
        DbCommand::SaveBookmark {
            original_workspace_id: 1,
            original_url: "https://old.example/page".to_string(),
            workspace_id: 2,
            url: "https://new.example/page".to_string(),
            title: "New title".to_string(),
            folder: "Work".to_string(),
        },
    );

    let bookmarks = StorageManager::load_bookmarks(&path).expect("saved bookmarks");
    assert_eq!(bookmarks.len(), 1);
    assert_eq!(bookmarks[0].workspace_id, 2);
    assert_eq!(bookmarks[0].url, "https://new.example/page");
    assert_eq!(bookmarks[0].title, "New title");
    assert_eq!(bookmarks[0].folder, "Work");

    apply_command(
        &mut conn,
        DbCommand::DeleteBookmark {
            workspace_id: 2,
            url: "https://new.example/page".to_string(),
        },
    );
    assert!(StorageManager::load_bookmarks(&path)
        .expect("bookmarks after delete")
        .is_empty());

    drop(conn);
    remove_test_db(&path);
}

#[test]
fn preferences_save_and_load_with_fallback() {
    let (path, mut conn) = fresh_db("preferences");
    assert_eq!(
        StorageManager::load_preferences(&path),
        BrowserPreferences::default()
    );

    let downloads = std::env::temp_dir().join("downloads");
    let prefs = BrowserPreferences {
        rail_expanded: false,
        adblock_enabled: false,
        idle_timeout_minutes: 15,
        search_engine: crate::config::SearchEngine::Google,
        workspace_startup: crate::config::WorkspaceStartupBehavior::DefaultWorkspace,
        workspace_storage_default: Default::default(),
        workspace_storage_overrides: Default::default(),
        download_directory: downloads.to_string_lossy().into_owned(),
        ask_where_to_save: true,
        web_risk_api_key: String::new(),
        web_risk_proxy: String::new(),
    };
    apply_command(
        &mut conn,
        DbCommand::SavePreferences {
            preferences: prefs.clone(),
        },
    );
    assert_eq!(StorageManager::load_preferences(&path), prefs);

    conn.execute(
        "UPDATE preferences SET value = 'not json' WHERE key = ?1",
        params![crate::config::PREFERENCES_DB_KEY],
    )
    .expect("corrupt preferences row");
    assert_eq!(
        StorageManager::load_preferences(&path),
        BrowserPreferences::default()
    );

    drop(conn);
    remove_test_db(&path);
}

#[test]
fn visits_increment_count_and_preserve_title_when_blank() {
    let (path, mut conn) = fresh_db("visits");

    apply_command(
        &mut conn,
        DbCommand::RecordVisit {
            url: "https://example.com/a".to_string(),
            title: "Example A".to_string(),
        },
    );
    apply_command(
        &mut conn,
        DbCommand::RecordVisit {
            url: "https://example.com/a".to_string(),
            title: String::new(),
        },
    );
    apply_command(
        &mut conn,
        DbCommand::RecordVisit {
            url: "https://example.com/b".to_string(),
            title: "Example B".to_string(),
        },
    );
    apply_command(
        &mut conn,
        DbCommand::RecordVisit {
            url: "https://example.com/100%_done".to_string(),
            title: "100% done".to_string(),
        },
    );

    let items =
        StorageManager::query_history_prefix(&path, "https://example.com", 10).expect("history");
    assert_eq!(items.len(), 3);
    assert_eq!(items[0].url, "https://example.com/a");
    assert_eq!(items[0].visit_count, 2);
    assert_eq!(items[0].title, "Example A");

    let limited =
        StorageManager::query_history_prefix(&path, "https://example.com", 1).expect("limit");
    assert_eq!(limited.len(), 1);
    assert_eq!(limited[0].url, "https://example.com/a");

    let miss =
        StorageManager::query_history_prefix(&path, "https://missing", 10).expect("missing prefix");
    assert!(miss.is_empty());

    // LIKE metacharacters in the query are literal prefix characters, not
    // wildcards from the caller.
    let exact = StorageManager::query_history_prefix(&path, "https://example.com/100%", 10)
        .expect("literal percent prefix");
    assert_eq!(exact.len(), 1);
    assert_eq!(exact[0].url, "https://example.com/100%_done");
    let wildcard = StorageManager::query_history_prefix(&path, "https://example.com/1%0", 10)
        .expect("escaped-looking prefix");
    assert!(wildcard.is_empty());
    let underscore = StorageManager::query_history_prefix(&path, "https://example.com/100_", 10)
        .expect("underscore prefix");
    assert!(underscore.is_empty());

    drop(conn);
    remove_test_db(&path);
}

#[test]
fn update_history_title_does_not_increment_visits() {
    let (path, mut conn) = fresh_db("update-title");
    apply_command(
        &mut conn,
        DbCommand::RecordVisit {
            url: "https://example.com/page".to_string(),
            title: "Loading".to_string(),
        },
    );
    apply_command(
        &mut conn,
        DbCommand::UpdateHistoryTitle {
            url: "https://example.com/page".to_string(),
            title: "Final title".to_string(),
        },
    );
    let (title, count): (String, i64) = conn
        .query_row(
            "SELECT title, visit_count FROM history WHERE url = ?1",
            params!["https://example.com/page"],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("history row");
    assert_eq!(title, "Final title");
    assert_eq!(count, 1);
    drop(conn);
    remove_test_db(&path);
}

#[test]
fn save_workspaces_rolls_back_when_a_row_fails() {
    let (path, mut conn) = fresh_db("workspace-rollback");
    apply_command(
        &mut conn,
        DbCommand::SaveWorkspaces {
            workspaces: vec![
                Workspace {
                    id: 2,
                    name: "Duplicate".to_string(),
                    icon: WorkspaceIcon::Work,
                    color: WorkspaceColor::Blue,
                    storage_mode: None,
                    is_default: false,
                    is_active: true,
                },
                Workspace {
                    id: 3,
                    name: "Duplicate".to_string(),
                    icon: WorkspaceIcon::Code,
                    color: WorkspaceColor::Purple,
                    storage_mode: None,
                    is_default: true,
                    is_active: false,
                },
            ],
        },
    );
    let count: i64 = conn
        .query_row("SELECT COUNT(*) FROM workspaces", [], |row| row.get(0))
        .expect("workspace count");
    assert_eq!(count, 1, "failed save must roll back without deleting rows");
    let name: String = conn
        .query_row("SELECT name FROM workspaces WHERE id = 1", [], |row| {
            row.get(0)
        })
        .expect("default workspace intact");
    assert_eq!(name, "Personal");
    drop(conn);
    remove_test_db(&path);
}

#[cfg(unix)]
#[test]
fn init_db_restricts_database_file_permissions() {
    use std::os::unix::fs::PermissionsExt;
    let (path, conn) = fresh_db("private-mode");
    for suffix in ["", "-wal", "-shm"] {
        let mut candidate = path.as_os_str().to_os_string();
        candidate.push(suffix);
        let candidate = PathBuf::from(candidate);
        if let Ok(metadata) = std::fs::metadata(&candidate) {
            let mode = metadata.permissions().mode() & 0o077;
            assert_eq!(
                mode,
                0,
                "{} must not be group/world accessible",
                candidate.display()
            );
        }
    }
    drop(conn);
    remove_test_db(&path);
}

#[cfg(unix)]
#[test]
fn init_db_never_chmods_an_existing_parent_directory() {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let parent = std::env::temp_dir().join(format!(
            "kasumi-db-shared-parent-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir(&parent).expect("create shared parent");
        std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o755))
            .expect("seed shared parent mode");
        let before = std::fs::metadata(&parent)
            .expect("parent metadata")
            .permissions()
            .mode()
            & 0o777;

        let db_path = parent.join("leaf").join("kasumi.db");
        let conn = StorageManager::init_db(&db_path).expect("database in private leaf");
        let after = std::fs::metadata(&parent)
            .expect("parent metadata after")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(before, after, "existing shared parent was chmodded");
        let leaf_mode = std::fs::metadata(parent.join("leaf"))
            .expect("leaf metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(leaf_mode, 0o700);

        drop(conn);
        let _ = std::fs::remove_dir_all(&parent);
    }
}

#[test]
fn worker_flush_wal_acknowledges_checkpoint_result() {
    let path = test_db_path("worker-flush");
    let handle = StorageManager::new(path.clone())
        .start_worker()
        .expect("worker should start");
    handle.record_visit("https://flush.example/".to_string(), "Flush".to_string());
    let result = handle.flush_wal_blocking(std::time::Duration::from_secs(5));
    assert!(
        result.is_ok(),
        "worker WAL flush should succeed: {result:?}"
    );
    let conn = Connection::open(&path).expect("open flushed database");
    let count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM history WHERE url = 'https://flush.example/'",
            [],
            |row| row.get(0),
        )
        .expect("history count");
    assert_eq!(count, 1);
    drop(conn);

    let (reply_tx, reply_rx) = sync_channel(1);
    let mut direct = Connection::open(&path).expect("direct connection");
    apply_command(&mut direct, DbCommand::FlushWalAck(reply_tx));
    assert!(matches!(reply_rx.try_recv(), Ok(Ok(()))));
    drop(direct);
    drop(handle);
    remove_test_db(&path);
}

#[test]
fn bookmarks_upsert_by_url() {
    let (path, mut conn) = fresh_db("bookmarks");

    apply_command(
        &mut conn,
        DbCommand::AddBookmark {
            workspace_id: 1,
            url: "https://example.com".to_string(),
            title: "First".to_string(),
            folder: "Toolbar".to_string(),
        },
    );
    apply_command(
        &mut conn,
        DbCommand::AddBookmark {
            workspace_id: 1,
            url: "https://example.com".to_string(),
            title: "Updated".to_string(),
            folder: "Reading".to_string(),
        },
    );

    let count: i64 = conn
        .query_row("SELECT COUNT(*) FROM bookmarks", [], |row| row.get(0))
        .expect("bookmark count");
    assert_eq!(count, 1);

    let (title, folder): (String, String) = conn
        .query_row(
            "SELECT title, folder FROM bookmarks WHERE url = ?1",
            params!["https://example.com"],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("bookmark row");
    assert_eq!(title, "Updated");
    assert_eq!(folder, "Reading");

    apply_command(&mut conn, DbCommand::FlushWal);
    drop(conn);
    remove_test_db(&path);
}

#[test]
fn browser_import_applies_bookmarks_and_history_in_one_batch() {
    let (path, mut conn) = fresh_db("browser-import");
    let (tx, rx) = std::sync::mpsc::sync_channel(1);

    apply_command(
        &mut conn,
        DbCommand::ImportBrowserData {
            workspace_id: 7,
            bookmarks: vec![
                ImportedBookmark {
                    url: "https://example.com/".to_string(),
                    title: "Example".to_string(),
                    folder: "Imported Browser / Bookmarks bar".to_string(),
                },
                ImportedBookmark {
                    url: "https://example.com/".to_string(),
                    title: "Duplicate".to_string(),
                    folder: "Imported Browser / Other".to_string(),
                },
            ],
            history: vec![ImportedVisit {
                url: "https://example.com/".to_string(),
                title: "Example".to_string(),
                visit_count: 4,
                last_visited: 1_700_000_000,
            }],
            cancel: Arc::new(AtomicBool::new(false)),
            reply: tx,
        },
    );

    let report = rx.try_recv().expect("import report");
    assert!(report.success());
    assert_eq!(report.bookmarks_found, 2);
    assert_eq!(report.bookmarks_added, 2);
    assert_eq!(report.history_added, 1);

    let bookmark_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM bookmarks", [], |row| row.get(0))
        .expect("bookmark count");
    assert_eq!(bookmark_count, 1);

    let (workspace_id, folder): (i64, String) = conn
        .query_row(
            "SELECT workspace_id, folder FROM bookmarks WHERE url = ?1",
            params!["https://example.com/"],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("bookmark row");
    assert_eq!(workspace_id, 7);
    assert_eq!(folder, "Imported Browser / Other");

    let (visits, last_visited): (i64, i64) = conn
        .query_row(
            "SELECT visit_count, last_visited FROM history WHERE url = ?1",
            params!["https://example.com/"],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("history row");
    assert_eq!(visits, 4);
    assert_eq!(last_visited, 1_700_000_000);

    drop(conn);
    remove_test_db(&path);
}

#[test]
fn browser_import_cancel_rolls_back_the_batch() {
    let (path, mut conn) = fresh_db("browser-import-cancel");
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let cancel = Arc::new(AtomicBool::new(true));

    apply_command(
        &mut conn,
        DbCommand::ImportBrowserData {
            workspace_id: 7,
            bookmarks: vec![ImportedBookmark {
                url: "https://cancel.example".to_string(),
                title: "Canceled".to_string(),
                folder: "Imported Browser".to_string(),
            }],
            history: vec![ImportedVisit {
                url: "https://cancel.example".to_string(),
                title: "Canceled".to_string(),
                visit_count: 1,
                last_visited: 1_700_000_000,
            }],
            cancel,
            reply: tx,
        },
    );

    let report = rx.try_recv().expect("canceled import report");
    assert!(report.canceled);
    assert!(!report.success());
    let bookmark_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM bookmarks", [], |row| row.get(0))
        .expect("bookmark count");
    let history_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM history", [], |row| row.get(0))
        .expect("history count");
    assert_eq!(bookmark_count, 0);
    assert_eq!(history_count, 0);

    drop(conn);
    remove_test_db(&path);
}

fn download(state: DownloadState, id: u32, updated_at: u64) -> DownloadInfo {
    DownloadInfo {
        id,
        tab_id: 4,
        url: "https://example.com/file.zip".to_string(),
        suggested_name: "file.zip".to_string(),
        full_path: "/Downloads/file.zip".to_string(),
        received_bytes: 50,
        total_bytes: 100,
        percent_complete: 50,
        current_speed: 2048,
        state,
        engine: DownloadEngine::Parallel,
        segments: 4,
        temp_path: "/Downloads/file.zip.kasumi.part".to_string(),
        started_at: 100,
        updated_at,
    }
}

#[test]
fn downloads_upsert_and_load_in_update_order() {
    let (path, mut conn) = fresh_db("downloads-upsert");
    apply_command(
        &mut conn,
        DbCommand::SaveDownload {
            item: download(DownloadState::InProgress, 1, 10),
        },
    );
    apply_command(
        &mut conn,
        DbCommand::SaveDownload {
            item: download(DownloadState::Paused, 2, 30),
        },
    );
    apply_command(
        &mut conn,
        DbCommand::SaveDownload {
            item: download(DownloadState::Completed, 1, 40),
        },
    );

    let loaded = StorageManager::load_downloads(&path).expect("load downloads");
    assert_eq!(loaded.len(), 2);
    assert_eq!(loaded[0].id, 1);
    assert_eq!(loaded[0].state, DownloadState::Completed);
    assert_eq!(loaded[0].updated_at, 40);
    assert_eq!(loaded[0].engine, DownloadEngine::Parallel);
    assert_eq!(loaded[0].segments, 4);
    assert_eq!(loaded[0].temp_path, "/Downloads/file.zip.kasumi.part");
    assert_eq!(loaded[1].id, 2);

    apply_command(&mut conn, DbCommand::FlushWal);
    drop(conn);
    remove_test_db(&path);
}

#[test]
fn init_db_migrates_legacy_downloads_with_parallel_columns() {
    let path = test_db_path("downloads-migration");
    {
        let conn = rusqlite::Connection::open(&path).expect("legacy database");
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
                 CREATE TABLE downloads (
                     download_id INTEGER PRIMARY KEY,
                     tab_id INTEGER NOT NULL DEFAULT 0,
                     url TEXT NOT NULL,
                     suggested_name TEXT NOT NULL DEFAULT '',
                     full_path TEXT NOT NULL DEFAULT '',
                     state TEXT NOT NULL DEFAULT 'in_progress',
                     received_bytes INTEGER NOT NULL DEFAULT 0,
                     total_bytes INTEGER NOT NULL DEFAULT 0,
                     percent_complete INTEGER NOT NULL DEFAULT 0,
                     current_speed INTEGER NOT NULL DEFAULT 0,
                     started_at INTEGER NOT NULL DEFAULT 0,
                     updated_at INTEGER NOT NULL DEFAULT 0
                 );
                 INSERT INTO downloads
                     (download_id, url, suggested_name, full_path, state, updated_at)
                 VALUES (7, 'https://legacy.example/file.zip', 'file.zip',
                         '/Downloads/file.zip', 'completed', 9);",
        )
        .expect("legacy downloads schema");
    }

    let loaded = StorageManager::load_downloads(&path).expect("migrated downloads load");
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].id, 7);
    assert_eq!(loaded[0].engine, DownloadEngine::Cef);
    assert_eq!(loaded[0].segments, 1);
    assert_eq!(loaded[0].temp_path, "");

    remove_test_db(&path);
}

#[test]
fn stale_downloads_are_marked_interrupted_on_restart() {
    let (path, mut conn) = fresh_db("downloads-restart");
    apply_command(
        &mut conn,
        DbCommand::SaveDownload {
            item: download(DownloadState::InProgress, 1, 10),
        },
    );
    apply_command(
        &mut conn,
        DbCommand::SaveDownload {
            item: download(DownloadState::Paused, 2, 20),
        },
    );
    apply_command(
        &mut conn,
        DbCommand::SaveDownload {
            item: download(DownloadState::Completed, 3, 30),
        },
    );
    apply_command(
        &mut conn,
        DbCommand::SaveDownload {
            item: download(DownloadState::Scanning, 4, 40),
        },
    );

    let loaded = StorageManager::load_downloads(&path).expect("load downloads");
    assert_eq!(loaded.len(), 4);
    assert!(loaded
        .iter()
        .all(|item| item.state != DownloadState::InProgress
            && item.state != DownloadState::Paused
            && item.state != DownloadState::Scanning));
    assert_eq!(loaded[0].id, 4);
    assert_eq!(loaded[0].state, DownloadState::Blocked);
    assert_eq!(loaded[0].current_speed, 0);
    assert_eq!(loaded[1].id, 3);
    assert_eq!(loaded[1].state, DownloadState::Completed);
    assert!(loaded[2..]
        .iter()
        .all(|item| item.state == DownloadState::Interrupted && item.current_speed == 0));

    apply_command(&mut conn, DbCommand::FlushWal);
    drop(conn);
    remove_test_db(&path);
}

#[test]
fn completed_downloads_can_be_removed_or_cleared() {
    let (path, mut conn) = fresh_db("downloads-cleanup");
    apply_command(
        &mut conn,
        DbCommand::SaveDownload {
            item: download(DownloadState::InProgress, 1, 10),
        },
    );
    apply_command(
        &mut conn,
        DbCommand::SaveDownload {
            item: download(DownloadState::Completed, 2, 20),
        },
    );
    apply_command(
        &mut conn,
        DbCommand::SaveDownload {
            item: download(DownloadState::Blocked, 4, 25),
        },
    );

    apply_command(&mut conn, DbCommand::ClearCompletedDownloads);
    let loaded = StorageManager::load_downloads(&path).expect("load downloads");
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].id, 1);

    apply_command(
        &mut conn,
        DbCommand::SaveDownload {
            item: download(DownloadState::Canceled, 3, 30),
        },
    );
    apply_command(&mut conn, DbCommand::RemoveDownload { download_id: 3 });
    let loaded = StorageManager::load_downloads(&path).expect("load downloads");
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].id, 1);

    apply_command(&mut conn, DbCommand::FlushWal);
    drop(conn);
    remove_test_db(&path);
}

#[test]
fn site_permissions_upsert_load_and_clear() {
    let (path, mut conn) = fresh_db("site-permissions");
    apply_command(
        &mut conn,
        DbCommand::SaveSitePermission {
            origin: "https://example.com".to_string(),
            permission: "camera".to_string(),
            allowed: true,
        },
    );
    apply_command(
        &mut conn,
        DbCommand::SaveSitePermission {
            origin: "https://example.com".to_string(),
            permission: "microphone".to_string(),
            allowed: false,
        },
    );

    let loaded = StorageManager::load_site_permissions(&path).expect("load permissions");
    assert_eq!(
        loaded,
        vec![
            SitePermission {
                origin: "https://example.com".to_string(),
                permission: "camera".to_string(),
                allowed: true,
                updated_at: loaded[0].updated_at,
            },
            SitePermission {
                origin: "https://example.com".to_string(),
                permission: "microphone".to_string(),
                allowed: false,
                updated_at: loaded[1].updated_at,
            },
        ]
    );

    apply_command(
        &mut conn,
        DbCommand::SaveSitePermission {
            origin: "https://example.com".to_string(),
            permission: "camera".to_string(),
            allowed: false,
        },
    );
    let loaded = StorageManager::load_site_permissions(&path).expect("load permissions");
    assert_eq!(loaded.len(), 2);
    assert!(!loaded[0].allowed);

    apply_command(
        &mut conn,
        DbCommand::ClearSitePermission {
            origin: "https://example.com".to_string(),
            permission: "camera".to_string(),
        },
    );
    let loaded = StorageManager::load_site_permissions(&path).expect("load permissions");
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].permission, "microphone");

    apply_command(&mut conn, DbCommand::FlushWal);
    drop(conn);
    remove_test_db(&path);
}

#[test]
fn load_bookmarks_command_returns_fresh_rows() {
    let (path, mut conn) = fresh_db("bookmark-reload");
    apply_command(
        &mut conn,
        DbCommand::AddBookmark {
            workspace_id: 1,
            url: "https://fresh.example".to_string(),
            title: "Fresh".to_string(),
            folder: "Personal".to_string(),
        },
    );

    let (reply_tx, reply_rx) = sync_channel(1);
    apply_command(&mut conn, DbCommand::LoadBookmarks { reply: reply_tx });
    let bookmarks = reply_rx.try_recv().expect("bookmark reload reply");
    assert_eq!(bookmarks.len(), 1);
    assert_eq!(bookmarks[0].url, "https://fresh.example");

    drop(conn);
    remove_test_db(&path);
}

#[test]
fn history_commands_load_delete_and_clear_entries() {
    let (path, mut conn) = fresh_db("history-manager");
    for (url, title, visits, visited) in [
        ("https://old.example", "Old", 1_i64, 100_i64),
        ("https://new.example", "New", 3_i64, 200_i64),
    ] {
        conn.execute(
            "INSERT INTO history (url, title, visit_count, last_visited)
                 VALUES (?1, ?2, ?3, ?4)",
            params![url, title, visits, visited],
        )
        .expect("insert history fixture");
    }

    let (reply_tx, reply_rx) = sync_channel(1);
    apply_command(&mut conn, DbCommand::LoadHistory { reply: reply_tx });
    let items = reply_rx.try_recv().expect("history load reply");
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].url, "https://new.example");
    assert_eq!(items[0].visit_count, 3);

    let (reply_tx, reply_rx) = sync_channel(1);
    apply_command(&mut conn, DbCommand::LoadAllHistory { reply: reply_tx });
    let all_items = reply_rx.try_recv().expect("full history load reply");
    assert_eq!(all_items.len(), 2);

    apply_command(
        &mut conn,
        DbCommand::DeleteHistory {
            url: "https://old.example".to_string(),
        },
    );
    let (reply_tx, reply_rx) = sync_channel(1);
    apply_command(&mut conn, DbCommand::LoadHistory { reply: reply_tx });
    let items = reply_rx.try_recv().expect("history load reply");
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].url, "https://new.example");

    apply_command(&mut conn, DbCommand::ClearHistory);
    let (reply_tx, reply_rx) = sync_channel(1);
    apply_command(&mut conn, DbCommand::LoadHistory { reply: reply_tx });
    let items = reply_rx.try_recv().expect("history load reply");
    assert!(items.is_empty());

    apply_command(&mut conn, DbCommand::FlushWal);
    drop(conn);
    remove_test_db(&path);
}

#[test]
fn init_db_migrates_legacy_bookmarks_atomically() {
    let path = test_db_path("legacy-bookmarks");
    {
        let conn = Connection::open(&path).expect("open legacy db");
        conn.execute_batch(
            "CREATE TABLE bookmarks (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    url TEXT NOT NULL UNIQUE,
                    title TEXT NOT NULL DEFAULT '',
                    folder TEXT NOT NULL DEFAULT 'Toolbar',
                    created_at INTEGER NOT NULL
                 );
                 CREATE INDEX idx_bookmarks_folder ON bookmarks(folder);
                 INSERT INTO bookmarks (url, title, folder, created_at)
                 VALUES ('https://preserved.example', 'Preserved', 'Toolbar', 123);",
        )
        .expect("seed legacy bookmarks");
    }

    let conn = StorageManager::init_db(&path).expect("migrate legacy bookmarks");
    let legacy_exists: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master
                 WHERE type = 'table' AND name = 'bookmarks_legacy'",
            [],
            |row| row.get(0),
        )
        .expect("legacy table check");
    assert_eq!(legacy_exists, 0, "bookmarks_legacy was not dropped");

    let (workspace_id, url, title, folder, created_at): (i64, String, String, String, i64) = conn
        .query_row(
            "SELECT workspace_id, url, title, folder, created_at FROM bookmarks",
            [],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )
        .expect("migrated bookmark");
    assert_eq!(workspace_id, Workspace::DEFAULT_ID as i64);
    assert_eq!(url, "https://preserved.example");
    assert_eq!(title, "Preserved");
    assert_eq!(folder, "Personal");
    assert_eq!(created_at, 123);

    // The new UNIQUE(workspace_id, url) allows the same URL in another
    // workspace even though legacy URLs were globally unique.
    conn.execute(
        "INSERT INTO bookmarks (workspace_id, url, title, folder, created_at)
             VALUES (?1, 'https://preserved.example', 'Other', 'Personal', 456)",
        params![9_i64],
    )
    .expect("same URL in another workspace");
    drop(conn);
    remove_test_db(&path);
}

#[test]
fn apply_browser_import_error_mid_batch_rolls_back_entire_batch() {
    let (path, mut conn) = fresh_db("import-error-rollback");
    conn.execute_batch(
        "CREATE TRIGGER abort_second_history_insert
             BEFORE INSERT ON history
             WHEN NEW.url = 'https://fail.example'
             BEGIN
                 SELECT RAISE(ABORT, 'forced mid-batch failure');
             END;",
    )
    .expect("create failure trigger");

    let (reply_tx, reply_rx) = sync_channel(1);
    apply_command(
        &mut conn,
        DbCommand::ImportBrowserData {
            workspace_id: 7,
            bookmarks: vec![ImportedBookmark {
                url: "https://rolled-back.example".to_string(),
                title: "Rolled Back".to_string(),
                folder: "Imported Browser".to_string(),
            }],
            history: vec![
                ImportedVisit {
                    url: "https://first.example".to_string(),
                    title: "First".to_string(),
                    visit_count: 1,
                    last_visited: 100,
                },
                ImportedVisit {
                    url: "https://fail.example".to_string(),
                    title: "Fail".to_string(),
                    visit_count: 1,
                    last_visited: 200,
                },
            ],
            cancel: Arc::new(AtomicBool::new(false)),
            reply: reply_tx,
        },
    );
    let report = reply_rx.try_recv().expect("import report");
    assert!(!report.success());
    assert!(!report.errors.is_empty());

    let bookmarks: i64 = conn
        .query_row("SELECT COUNT(*) FROM bookmarks", [], |row| row.get(0))
        .expect("bookmark count");
    let history: i64 = conn
        .query_row("SELECT COUNT(*) FROM history", [], |row| row.get(0))
        .expect("history count");
    assert_eq!(bookmarks, 0, "bookmark inserted before failure survived");
    assert_eq!(history, 0, "history row survived rollback");
    drop(conn);
    remove_test_db(&path);
}

#[test]
fn save_bookmark_conflict_keeps_existing_rows_intact() {
    let (path, mut conn) = fresh_db("save-bookmark-conflict");
    apply_command(
        &mut conn,
        DbCommand::AddBookmark {
            workspace_id: 1,
            url: "https://a.example".to_string(),
            title: "A".to_string(),
            folder: "Personal".to_string(),
        },
    );
    apply_command(
        &mut conn,
        DbCommand::AddBookmark {
            workspace_id: 1,
            url: "https://b.example".to_string(),
            title: "B".to_string(),
            folder: "Personal".to_string(),
        },
    );
    apply_command(
        &mut conn,
        DbCommand::SaveBookmark {
            original_workspace_id: 1,
            original_url: "https://a.example".to_string(),
            workspace_id: 1,
            url: "https://b.example".to_string(),
            title: "Renamed".to_string(),
            folder: "Personal".to_string(),
        },
    );
    let rows: Vec<(String, String)> = conn
        .prepare("SELECT url, title FROM bookmarks ORDER BY url")
        .expect("prepare bookmarks")
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .expect("query map")
        .map(|row| row.expect("row"))
        .collect();
    assert_eq!(
        rows,
        vec![
            ("https://a.example".to_string(), "A".to_string()),
            ("https://b.example".to_string(), "B".to_string()),
        ],
        "a conflicting rename must not corrupt or drop existing rows"
    );
    drop(conn);
    remove_test_db(&path);
}

#[test]
fn worker_start_reports_sqlite_initialization_failure() {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let path = std::env::temp_dir().join(format!(
        "kasumi-db-init-failure-dir-{}-{unique}",
        std::process::id()
    ));
    std::fs::create_dir_all(&path).expect("create directory fixture");
    let manager = StorageManager::new(path.clone());
    assert!(
        manager.start_worker().is_err(),
        "a directory path must fail worker initialization acknowledgement"
    );
    let _ = std::fs::remove_dir_all(&path);
}

#[test]
fn storage_handle_flush_ack_fails_when_worker_is_gone() {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    drop(rx);
    let handle = StorageHandle::from_sender(tx);
    handle.save_preferences(BrowserPreferences::default());
    assert!(handle
        .flush_wal_blocking(Duration::from_millis(20))
        .is_err());
}

#[test]
fn threat_feed_entries_replace_atomically_and_reload() {
    use crate::browser::reputation::ThreatFeedEntry;

    let (path, mut conn) = fresh_db("threat-feed");
    assert!(StorageManager::load_threat_feed(&path)
        .expect("empty threat feed")
        .is_empty());

    apply_command(
        &mut conn,
        DbCommand::SaveThreatFeed {
            entries: vec![
                ThreatFeedEntry {
                    key: "host:malware.fixture.test".to_string(),
                    source: "local.txt".to_string(),
                },
                ThreatFeedEntry {
                    key: format!("urlhash:{}", "a".repeat(64)),
                    source: "hashes.txt".to_string(),
                },
            ],
            reply: None,
        },
    );
    let loaded = StorageManager::load_threat_feed(&path).expect("saved threat feed");
    assert_eq!(loaded.len(), 2);
    assert!(loaded
        .iter()
        .any(|entry| entry.key == "host:malware.fixture.test" && entry.source == "local.txt"));
    assert!(loaded
        .iter()
        .any(|entry| entry.key == format!("urlhash:{}", "a".repeat(64))));

    apply_command(
        &mut conn,
        DbCommand::SaveThreatFeed {
            entries: vec![ThreatFeedEntry {
                key: "host:new-malware.fixture.test".to_string(),
                source: "reload.txt".to_string(),
            }],
            reply: None,
        },
    );
    let replaced = StorageManager::load_threat_feed(&path).expect("replaced threat feed");
    assert_eq!(replaced.len(), 1);
    assert_eq!(replaced[0].key, "host:new-malware.fixture.test");
    assert_eq!(replaced[0].source, "reload.txt");

    apply_command(&mut conn, DbCommand::FlushWal);
    drop(conn);
    remove_test_db(&path);
}

#[test]
fn threat_feed_save_rolls_back_when_a_row_fails() {
    use crate::browser::reputation::ThreatFeedEntry;

    let (path, mut conn) = fresh_db("threat-feed-rollback");
    apply_command(
        &mut conn,
        DbCommand::SaveThreatFeed {
            entries: vec![ThreatFeedEntry {
                key: "host:existing.fixture.test".to_string(),
                source: "seed.txt".to_string(),
            }],
            reply: None,
        },
    );
    conn.execute_batch(
        "CREATE TRIGGER abort_threat_feed_insert
             BEFORE INSERT ON threat_feed_entries
             WHEN NEW.key = 'host:blocked.fixture.test'
             BEGIN
                 SELECT RAISE(ABORT, 'forced threat feed failure');
             END;",
    )
    .expect("create failure trigger");
    apply_command(
        &mut conn,
        DbCommand::SaveThreatFeed {
            entries: vec![
                ThreatFeedEntry {
                    key: "host:new.fixture.test".to_string(),
                    source: "new.txt".to_string(),
                },
                ThreatFeedEntry {
                    key: "host:blocked.fixture.test".to_string(),
                    source: "new.txt".to_string(),
                },
            ],
            reply: None,
        },
    );
    let loaded = StorageManager::load_threat_feed(&path).expect("rolled back threat feed");
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].key, "host:existing.fixture.test");
    drop(conn);
    remove_test_db(&path);
}

#[test]
fn threat_feed_save_confirmation_reports_success_and_failure() {
    use crate::browser::reputation::ThreatFeedEntry;

    let (path, mut conn) = fresh_db("threat-feed-ack");
    let (tx, rx) = sync_channel(1);
    apply_command(
        &mut conn,
        DbCommand::SaveThreatFeed {
            entries: vec![ThreatFeedEntry {
                key: "host:ack.fixture.test".to_string(),
                source: "ack.txt".to_string(),
            }],
            reply: Some(tx),
        },
    );
    assert_eq!(rx.try_recv().expect("save ack"), Ok(()));
    assert_eq!(
        StorageManager::load_threat_feed(&path)
            .expect("saved feed")
            .len(),
        1
    );

    conn.execute_batch(
        "CREATE TRIGGER abort_threat_feed_ack_failure
             BEFORE INSERT ON threat_feed_entries
             WHEN NEW.key = 'host:fail.fixture.test'
             BEGIN
                 SELECT RAISE(ABORT, 'forced ack failure');
             END;",
    )
    .expect("create failure trigger");
    let (tx, rx) = sync_channel(1);
    apply_command(
        &mut conn,
        DbCommand::SaveThreatFeed {
            entries: vec![ThreatFeedEntry {
                key: "host:fail.fixture.test".to_string(),
                source: "ack.txt".to_string(),
            }],
            reply: Some(tx),
        },
    );
    let result = rx.try_recv().expect("failure ack");
    assert!(result.is_err());
    assert_eq!(
        StorageManager::load_threat_feed(&path)
            .expect("prior feed kept")
            .len(),
        1
    );
    drop(conn);
    remove_test_db(&path);
}

#[test]
fn storage_handle_confirmed_threat_feed_save_round_trips_through_worker() {
    use crate::browser::reputation::ThreatFeedEntry;

    let path = test_db_path("threat-feed-worker-ack");
    let handle = StorageManager::new(path.clone())
        .start_worker()
        .expect("worker should start");
    let entries = vec![ThreatFeedEntry {
        key: "host:worker.fixture.test".to_string(),
        source: "worker.txt".to_string(),
    }];
    handle
        .save_threat_feed_confirmed(entries, Duration::from_secs(5))
        .expect("confirmed save");
    let loaded = StorageManager::load_threat_feed(&path).expect("loaded from worker db");
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].key, "host:worker.fixture.test");
    drop(handle);
    remove_test_db(&path);
}
