//! Async SQLite persistence layer (WAL mode).
//!
//! Handles:
//! - Crash-safe session tab restore on startup.
//! - Visited URL recording (`history`).
//! - Bookmarks.
//! - Background worker via `tokio::sync::mpsc::UnboundedSender<DbCommand>` to ensure
//!   zero disk contention on the UI thread or CEF threads.

#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{params, Connection};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};

use crate::browser::reputation::ThreatFeedEntry;
use crate::config::{
    create_private_dir_all, BrowserPreferences, Workspace, WorkspaceColor, WorkspaceIcon,
    PREFERENCES_DB_KEY,
};
use crate::events::{DownloadEngine, DownloadInfo, DownloadState};
use crate::storage::import::{ImportReport, ImportedBookmark, ImportedVisit};

#[derive(Debug, Clone)]
pub struct SessionTabSnapshot {
    pub workspace_id: u64,
    pub url: String,
    pub title: String,
    pub is_active: bool,
    pub is_hibernated: bool,
    pub is_pinned: bool,
}

/// A globally visible bookmark. `folder` is the owning workspace's name, so a
/// saved page stays reachable from every other workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BookmarkItem {
    pub id: i64,
    pub workspace_id: u64,
    pub url: String,
    pub title: String,
    pub folder: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryItem {
    pub url: String,
    pub title: String,
    pub visit_count: u32,
    pub last_visited: u64,
}

/// A remembered media permission decision for one origin. `permission` is a
/// stable key such as `microphone` or `camera`; `allowed` is the user's answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SitePermission {
    pub origin: String,
    pub permission: String,
    pub allowed: bool,
    pub updated_at: u64,
}

#[derive(Debug)]
pub enum DbCommand {
    RecordVisit {
        url: String,
        title: String,
    },
    /// Update the cached title of an existing history row without counting a
    /// new visit (document.title updates arrive independently of navigation).
    UpdateHistoryTitle {
        url: String,
        title: String,
    },
    SaveSession {
        tabs: Vec<SessionTabSnapshot>,
    },
    SaveWorkspaces {
        workspaces: Vec<Workspace>,
    },
    AddBookmark {
        workspace_id: u64,
        url: String,
        title: String,
        folder: String,
    },
    SaveBookmark {
        original_workspace_id: u64,
        original_url: String,
        workspace_id: u64,
        url: String,
        title: String,
        folder: String,
    },
    DeleteBookmark {
        workspace_id: u64,
        url: String,
    },
    RenameBookmarkFolder {
        workspace_id: u64,
        from: String,
        to: String,
    },
    /// Read the current bookmark list on the SQLite worker and return it to a
    /// background waiter. Never block the winit or CEF threads on this reply.
    LoadBookmarks {
        reply: std::sync::mpsc::SyncSender<Vec<BookmarkItem>>,
    },
    /// Read a bounded recent history snapshot on the SQLite worker.
    LoadHistory {
        reply: std::sync::mpsc::SyncSender<Vec<HistoryItem>>,
    },
    /// Read every history row for a portable export. The caller waits off-thread.
    LoadAllHistory {
        reply: std::sync::mpsc::SyncSender<Vec<HistoryItem>>,
    },
    DeleteHistory {
        url: String,
    },
    ClearHistory,
    SavePreferences {
        preferences: BrowserPreferences,
    },
    /// Replace the cached threat-feed snapshot atomically on the SQLite worker.
    /// An optional bounded acknowledgement reports success or the SQLite error
    /// to the caller (the reputation worker waits off the UI/CEF threads).
    SaveThreatFeed {
        entries: Vec<ThreatFeedEntry>,
        reply: Option<std::sync::mpsc::SyncSender<Result<(), String>>>,
    },
    SaveDownload {
        item: DownloadInfo,
    },
    RemoveDownload {
        download_id: u32,
    },
    ClearCompletedDownloads,
    SaveSitePermission {
        origin: String,
        permission: String,
        allowed: bool,
    },
    ClearSitePermission {
        origin: String,
        permission: String,
    },
    /// Apply one parsed browser-import batch in a single transaction. The reply
    /// channel is waited on by the import worker thread, never by the UI or CEF
    /// threads.
    ImportBrowserData {
        workspace_id: u64,
        bookmarks: Vec<ImportedBookmark>,
        history: Vec<ImportedVisit>,
        cancel: Arc<AtomicBool>,
        reply: std::sync::mpsc::SyncSender<ImportReport>,
    },
    FlushWal,
    FlushWalAck(std::sync::mpsc::SyncSender<Result<(), String>>),
}

#[derive(Clone)]
pub struct StorageHandle {
    sender: UnboundedSender<DbCommand>,
}

impl StorageHandle {
    pub fn send(&self, cmd: DbCommand) {
        if self.sender.send(cmd).is_err() {
            tracing::warn!("SQLite worker unavailable; dropping persistence update");
        }
    }

    /// Build a handle backed by an in-memory channel so tests can assert which
    /// persistence commands the UI layer emits without starting a worker.
    #[cfg(test)]
    pub(crate) fn from_sender(sender: UnboundedSender<DbCommand>) -> Self {
        Self { sender }
    }

    pub fn record_visit(&self, url: String, title: String) {
        self.send(DbCommand::RecordVisit { url, title });
    }

    pub fn update_history_title(&self, url: String, title: String) {
        self.send(DbCommand::UpdateHistoryTitle { url, title });
    }

    pub fn save_session(&self, tabs: Vec<SessionTabSnapshot>) {
        self.send(DbCommand::SaveSession { tabs });
    }

    pub fn save_workspaces(&self, workspaces: Vec<Workspace>) {
        self.send(DbCommand::SaveWorkspaces { workspaces });
    }

    pub fn add_bookmark(&self, workspace_id: u64, url: String, title: String, folder: String) {
        self.send(DbCommand::AddBookmark {
            workspace_id,
            url,
            title,
            folder,
        });
    }

    pub fn import_browser_data(
        &self,
        workspace_id: u64,
        bookmarks: Vec<ImportedBookmark>,
        history: Vec<ImportedVisit>,
        cancel: Arc<AtomicBool>,
        reply: std::sync::mpsc::SyncSender<ImportReport>,
    ) {
        self.send(DbCommand::ImportBrowserData {
            workspace_id,
            bookmarks,
            history,
            cancel,
            reply,
        });
    }

    pub fn save_bookmark(
        &self,
        original_workspace_id: u64,
        original_url: String,
        workspace_id: u64,
        url: String,
        title: String,
        folder: String,
    ) {
        self.send(DbCommand::SaveBookmark {
            original_workspace_id,
            original_url,
            workspace_id,
            url,
            title,
            folder,
        });
    }

    pub fn delete_bookmark(&self, workspace_id: u64, url: String) {
        self.send(DbCommand::DeleteBookmark { workspace_id, url });
    }

    pub fn rename_bookmark_folder(&self, workspace_id: u64, from: String, to: String) {
        self.send(DbCommand::RenameBookmarkFolder {
            workspace_id,
            from,
            to,
        });
    }

    /// Queue a bookmark refresh. The caller waits on `reply` from a background
    /// thread, so the SQLite worker can answer without stalling chrome or CEF.
    pub fn request_bookmarks(&self, reply: std::sync::mpsc::SyncSender<Vec<BookmarkItem>>) {
        self.send(DbCommand::LoadBookmarks { reply });
    }

    /// Queue a bounded history refresh. The caller waits off-thread.
    pub fn request_history(&self, reply: std::sync::mpsc::SyncSender<Vec<HistoryItem>>) {
        self.send(DbCommand::LoadHistory { reply });
    }

    /// Queue a full history export snapshot. The caller waits off-thread.
    pub fn request_all_history(&self, reply: std::sync::mpsc::SyncSender<Vec<HistoryItem>>) {
        self.send(DbCommand::LoadAllHistory { reply });
    }

    pub fn delete_history(&self, url: String) {
        self.send(DbCommand::DeleteHistory { url });
    }

    pub fn clear_history(&self) {
        self.send(DbCommand::ClearHistory);
    }

    pub fn save_preferences(&self, preferences: BrowserPreferences) {
        self.send(DbCommand::SavePreferences { preferences });
    }

    pub fn save_threat_feed(&self, entries: Vec<ThreatFeedEntry>) {
        self.send(DbCommand::SaveThreatFeed {
            entries,
            reply: None,
        });
    }

    /// Queue a threat-feed save and wait off the UI/CEF threads for the SQLite
    /// worker to confirm the transaction (or report an error/timeout).
    pub fn save_threat_feed_confirmed(
        &self,
        entries: Vec<ThreatFeedEntry>,
        timeout: std::time::Duration,
    ) -> Result<(), String> {
        let (reply, ack) = std::sync::mpsc::sync_channel(1);
        if self
            .sender
            .send(DbCommand::SaveThreatFeed {
                entries,
                reply: Some(reply),
            })
            .is_err()
        {
            return Err("SQLite worker channel disconnected".to_string());
        }
        match ack.recv_timeout(timeout) {
            Ok(result) => result,
            Err(error) => Err(format!(
                "SQLite threat feed save acknowledgement failed: {error}"
            )),
        }
    }

    pub fn save_download(&self, item: DownloadInfo) {
        self.send(DbCommand::SaveDownload { item });
    }

    pub fn remove_download(&self, download_id: u32) {
        self.send(DbCommand::RemoveDownload { download_id });
    }

    pub fn clear_completed_downloads(&self) {
        self.send(DbCommand::ClearCompletedDownloads);
    }

    pub fn save_site_permission(&self, origin: String, permission: String, allowed: bool) {
        self.send(DbCommand::SaveSitePermission {
            origin,
            permission,
            allowed,
        });
    }

    pub fn clear_site_permission(&self, origin: String, permission: String) {
        self.send(DbCommand::ClearSitePermission { origin, permission });
    }

    pub fn flush_wal(&self) {
        self.send(DbCommand::FlushWal);
    }

    /// Queue a WAL checkpoint and wait up to `timeout` for the SQLite worker
    /// to finish applying every earlier queued command and the checkpoint.
    /// Returns the checkpoint's own result, including a busy/incomplete
    /// checkpoint rather than treating the acknowledgement as success.
    pub fn flush_wal_blocking(&self, timeout: std::time::Duration) -> Result<(), String> {
        let (ack_tx, ack_rx) = std::sync::mpsc::sync_channel(1);
        if self.sender.send(DbCommand::FlushWalAck(ack_tx)).is_err() {
            return Err("SQLite worker channel disconnected".to_string());
        }
        match ack_rx.recv_timeout(timeout) {
            Ok(result) => result,
            Err(error) => Err(format!("SQLite WAL flush acknowledgement failed: {error}")),
        }
    }
}

pub struct StorageManager {
    db_path: PathBuf,
}

impl StorageManager {
    pub fn new(db_path: PathBuf) -> Self {
        Self { db_path }
    }

    /// Initialize SQLite connection and apply WAL schema, including in-place
    /// migrations for databases created before workspaces existed.
    pub fn init_db(db_path: &Path) -> Result<Connection, rusqlite::Error> {
        if let Some(parent) = db_path.parent() {
            // Only newly created Kasumi leaf directories receive 0700; an
            // existing shared parent (for example `/tmp`) is left untouched.
            if let Err(error) = create_private_dir_all(parent) {
                tracing::warn!(
                    "Could not prepare database directory {}: {error}",
                    parent.display()
                );
            }
        }

        restrict_database_file_permissions(db_path);
        let conn = Connection::open(db_path)?;
        conn.execute_batch(include_str!("schema.sql"))?;
        restrict_database_file_permissions(db_path);
        for suffix in ["-wal", "-shm"] {
            let mut sidecar = db_path.as_os_str().to_os_string();
            sidecar.push(suffix);
            restrict_database_file_permissions(Path::new(&sidecar));
        }

        // The native segmented engine was added in the same 0.7 release as the
        // downloads table. Existing development databases still get an in-place
        // migration so `SaveDownload` never references a missing column.
        if !table_has_column(&conn, "downloads", "engine")? {
            conn.execute_batch(
                "ALTER TABLE downloads ADD COLUMN engine TEXT NOT NULL DEFAULT 'cef';",
            )?;
        }
        if !table_has_column(&conn, "downloads", "segments")? {
            conn.execute_batch(
                "ALTER TABLE downloads ADD COLUMN segments INTEGER NOT NULL DEFAULT 1;",
            )?;
        }
        if !table_has_column(&conn, "downloads", "temp_path")? {
            conn.execute_batch(
                "ALTER TABLE downloads ADD COLUMN temp_path TEXT NOT NULL DEFAULT '';",
            )?;
        }

        // Databases created by the first Workspaces build predate the default
        // workspace flag. Add it before any statement references the column;
        // otherwise the INSERT below fails with "table workspaces has no
        // column named is_default" and the storage worker never starts.
        if !table_has_column(&conn, "workspaces", "is_default")? {
            conn.execute_batch(
                "ALTER TABLE workspaces ADD COLUMN is_default INTEGER NOT NULL DEFAULT 0;",
            )?;
        }

        // Every database, fresh or legacy, gets a stable default workspace.
        // Existing tabs and bookmarks are assigned to it below.
        conn.execute(
            "INSERT OR IGNORE INTO workspaces
             (id, name, icon, color, is_default, is_active, sort_index)
             VALUES (?1, ?2, ?3, ?4, 1, 1, 0)",
            params![
                Workspace::DEFAULT_ID as i64,
                Workspace::DEFAULT_NAME,
                WorkspaceIcon::default().storage_key(),
                WorkspaceColor::default().storage_key(),
            ],
        )?;

        if !table_has_column(&conn, "session_tabs", "is_pinned")? {
            conn.execute_batch(
                "ALTER TABLE session_tabs ADD COLUMN is_pinned INTEGER NOT NULL DEFAULT 0;",
            )?;
        }
        if !table_has_column(&conn, "session_tabs", "workspace_id")? {
            conn.execute_batch(
                "ALTER TABLE session_tabs ADD COLUMN workspace_id INTEGER NOT NULL DEFAULT 1;",
            )?;
        }

        if !table_has_column(&conn, "bookmarks", "workspace_id")? {
            // Legacy bookmarks used a global UNIQUE(url) constraint. Recreate
            // the table so the same URL can be saved once per workspace; run
            // every step in one transaction so a crash cannot strand rows in
            // bookmarks_legacy or leave an empty bookmarks table.
            let tx = conn.unchecked_transaction()?;
            tx.execute_batch(
                "DROP INDEX IF EXISTS idx_bookmarks_folder;
                 ALTER TABLE bookmarks RENAME TO bookmarks_legacy;
                 CREATE TABLE bookmarks (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    workspace_id INTEGER NOT NULL DEFAULT 1,
                    url TEXT NOT NULL,
                    title TEXT NOT NULL DEFAULT '',
                    folder TEXT NOT NULL DEFAULT 'Personal',
                    created_at INTEGER NOT NULL,
                    UNIQUE(workspace_id, url)
                 );
                 INSERT OR REPLACE INTO bookmarks
                    (workspace_id, url, title, folder, created_at)
                 SELECT 1, url, title, 'Personal', created_at FROM bookmarks_legacy;
                 DROP TABLE bookmarks_legacy;
                 CREATE INDEX IF NOT EXISTS idx_bookmarks_folder ON bookmarks(folder);",
            )?;
            tx.commit()?;
        }

        // Older releases used a "Toolbar" folder; workspaces use the workspace
        // name as the folder so bookmarks remain globally browsable.
        conn.execute(
            "UPDATE bookmarks SET folder = ?1
             WHERE workspace_id = ?2 AND folder = 'Toolbar'",
            params![Workspace::DEFAULT_NAME, Workspace::DEFAULT_ID as i64],
        )?;

        // Keep exactly one active workspace even if an older session wrote
        // several active flags or none at all.
        let active_count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM workspaces WHERE is_active = 1",
            [],
            |row| row.get(0),
        )?;
        if active_count != 1 {
            conn.execute_batch("UPDATE workspaces SET is_active = 0;")?;
            conn.execute(
                "UPDATE workspaces SET is_active = 1 WHERE id = ?1",
                params![Workspace::DEFAULT_ID as i64],
            )?;
        }

        // Keep exactly one default workspace. Unlike `is_active`, this flag is
        // only changed when the user picks a startup workspace in Settings.
        let default_count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM workspaces WHERE is_default = 1",
            [],
            |row| row.get(0),
        )?;
        if default_count != 1 {
            conn.execute_batch("UPDATE workspaces SET is_default = 0;")?;
            let fallback_id: i64 = conn
                .query_row(
                    "SELECT id FROM workspaces WHERE is_active = 1 ORDER BY id LIMIT 1",
                    [],
                    |row| row.get(0),
                )
                .unwrap_or(Workspace::DEFAULT_ID as i64);
            conn.execute(
                "UPDATE workspaces SET is_default = 1 WHERE id = ?1",
                params![fallback_id],
            )?;
        }

        // Created after migrations so legacy databases gain the column first.
        conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_session_tabs_workspace
             ON session_tabs(workspace_id, tab_index);",
        )?;

        Ok(conn)
    }

    /// Load the previous session tabs on startup (instant startup with hibernated tabs).
    pub fn load_session(db_path: &Path) -> Result<Vec<SessionTabSnapshot>, rusqlite::Error> {
        let conn = Self::init_db(db_path)?;
        let mut stmt = conn.prepare(
            "SELECT workspace_id, url, title, is_active, is_hibernated, is_pinned
             FROM session_tabs ORDER BY workspace_id ASC, tab_index ASC",
        )?;

        let rows = stmt.query_map([], |row| {
            Ok(SessionTabSnapshot {
                workspace_id: row.get::<_, i64>(0)? as u64,
                url: row.get(1)?,
                title: row.get(2)?,
                is_active: row.get::<_, i32>(3)? != 0,
                is_hibernated: row.get::<_, i32>(4)? != 0,
                is_pinned: row.get::<_, i32>(5)? != 0,
            })
        })?;

        let mut snapshots = Vec::new();
        for r in rows {
            if let Ok(item) = r {
                snapshots.push(item);
            }
        }
        Ok(snapshots)
    }

    /// Load all workspaces. A missing database still yields the default workspace.
    pub fn load_workspaces(db_path: &Path) -> Result<Vec<Workspace>, rusqlite::Error> {
        let conn = Self::init_db(db_path)?;
        let mut stmt = conn.prepare(
            "SELECT id, name, icon, color, is_default, is_active
             FROM workspaces ORDER BY sort_index ASC, id ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(Workspace {
                id: row.get::<_, i64>(0)? as u64,
                name: row.get(1)?,
                icon: WorkspaceIcon::from_storage_key(&row.get::<_, String>(2)?),
                color: WorkspaceColor::from_storage_key(&row.get::<_, String>(3)?),
                storage_mode: None,
                is_default: row.get::<_, i32>(4)? != 0,
                is_active: row.get::<_, i32>(5)? != 0,
            })
        })?;

        let mut workspaces = Vec::new();
        for row in rows {
            if let Ok(workspace) = row {
                workspaces.push(workspace);
            }
        }
        if workspaces.is_empty() {
            workspaces.push(Workspace::default_workspace());
        }
        Ok(workspaces)
    }

    /// Load bookmarks across every workspace folder.
    pub fn load_bookmarks(db_path: &Path) -> Result<Vec<BookmarkItem>, rusqlite::Error> {
        let conn = Self::init_db(db_path)?;
        Self::load_bookmarks_from(&conn)
    }

    /// Query bookmarks from an already-open connection. The SQLite worker uses
    /// this to refresh the UI after a bulk import commits.
    fn load_bookmarks_from(conn: &Connection) -> Result<Vec<BookmarkItem>, rusqlite::Error> {
        let mut stmt = conn.prepare(
            "SELECT id, workspace_id, url, title, folder
             FROM bookmarks ORDER BY folder ASC, id ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(BookmarkItem {
                id: row.get(0)?,
                workspace_id: row.get::<_, i64>(1)? as u64,
                url: row.get(2)?,
                title: row.get(3)?,
                folder: row.get(4)?,
            })
        })?;

        let mut bookmarks = Vec::new();
        for row in rows {
            if let Ok(bookmark) = row {
                bookmarks.push(bookmark);
            }
        }
        Ok(bookmarks)
    }

    fn load_history_from(
        conn: &Connection,
        limit: usize,
    ) -> Result<Vec<HistoryItem>, rusqlite::Error> {
        // Keep the ordering identical to `idx_history_last_visited` so SQLite
        // can stream the newest rows without building a temporary sort table.
        let mut stmt = conn.prepare(
            "SELECT url, title, visit_count, last_visited FROM history
             ORDER BY last_visited DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map([limit as i64], |row| {
            Ok(HistoryItem {
                url: row.get(0)?,
                title: row.get(1)?,
                visit_count: row.get::<_, i64>(2)? as u32,
                last_visited: row.get::<_, i64>(3)? as u64,
            })
        })?;
        let mut history = Vec::new();
        for row in rows {
            if let Ok(item) = row {
                history.push(item);
            }
        }
        Ok(history)
    }

    fn load_all_history_from(conn: &Connection) -> Result<Vec<HistoryItem>, rusqlite::Error> {
        let mut stmt = conn.prepare(
            "SELECT url, title, visit_count, last_visited FROM history
             ORDER BY last_visited DESC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(HistoryItem {
                url: row.get(0)?,
                title: row.get(1)?,
                visit_count: row.get::<_, i64>(2)? as u32,
                last_visited: row.get::<_, i64>(3)? as u64,
            })
        })?;
        let mut history = Vec::new();
        for row in rows {
            if let Ok(item) = row {
                history.push(item);
            }
        }
        Ok(history)
    }

    /// Load persisted downloads, newest first, for the native downloads bubble.
    pub fn load_downloads(db_path: &Path) -> Result<Vec<DownloadInfo>, rusqlite::Error> {
        let conn = Self::init_db(db_path)?;
        // CEF download callbacks and scan verdicts never survive a restart.
        // Stale scanning rows stay quarantined and become Blocked; stale active
        // transfers become Interrupted so the bubble offers Retry.
        conn.execute(
            "UPDATE downloads
             SET state = 'blocked', current_speed = 0
             WHERE state = 'scanning'",
            [],
        )?;
        conn.execute(
            "UPDATE downloads
             SET state = 'interrupted', current_speed = 0
             WHERE state IN ('in_progress', 'paused')",
            [],
        )?;
        let mut stmt = conn.prepare(
            "SELECT download_id, tab_id, url, suggested_name, full_path, state,
                    received_bytes, total_bytes, percent_complete, current_speed,
                    engine, segments, temp_path, started_at, updated_at
             FROM downloads ORDER BY updated_at DESC, download_id DESC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(DownloadInfo {
                id: row.get::<_, i64>(0)? as u32,
                tab_id: row.get::<_, i64>(1)? as u64,
                url: row.get(2)?,
                suggested_name: row.get(3)?,
                full_path: row.get(4)?,
                state: DownloadState::from_str(&row.get::<_, String>(5)?),
                received_bytes: row.get(6)?,
                total_bytes: row.get(7)?,
                percent_complete: row.get::<_, i64>(8)? as i32,
                current_speed: row.get(9)?,
                engine: DownloadEngine::from_str(&row.get::<_, String>(10)?),
                segments: row.get::<_, i64>(11)? as u8,
                temp_path: row.get(12)?,
                started_at: row.get::<_, i64>(13)? as u64,
                updated_at: row.get::<_, i64>(14)? as u64,
            })
        })?;

        let mut downloads = Vec::new();
        for row in rows {
            if let Ok(item) = row {
                downloads.push(item);
            }
        }
        Ok(downloads)
    }

    /// Load persisted preferences. Corrupt or legacy data falls back to the
    /// shipped defaults instead of blocking startup.
    pub fn load_preferences(db_path: &Path) -> BrowserPreferences {
        let Ok(conn) = Self::init_db(db_path) else {
            return BrowserPreferences::default();
        };
        let Ok(json) = conn.query_row(
            "SELECT value FROM preferences WHERE key = ?1",
            params![PREFERENCES_DB_KEY],
            |row| row.get::<_, String>(0),
        ) else {
            return BrowserPreferences::default();
        };

        match BrowserPreferences::from_json(&json) {
            Ok(preferences) => preferences,
            Err(e) => {
                tracing::warn!("Ignoring invalid stored preferences: {e}");
                BrowserPreferences::default()
            }
        }
    }

    /// Load remembered site permission decisions. A missing database yields an
    /// empty list; the schema creates the table on `init_db`.
    pub fn load_site_permissions(db_path: &Path) -> Result<Vec<SitePermission>, rusqlite::Error> {
        let conn = Self::init_db(db_path)?;
        let mut stmt = conn.prepare(
            "SELECT origin, permission, allowed, updated_at
             FROM site_permissions ORDER BY origin ASC, permission ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(SitePermission {
                origin: row.get(0)?,
                permission: row.get(1)?,
                allowed: row.get::<_, i32>(2)? != 0,
                updated_at: row.get::<_, i64>(3)? as u64,
            })
        })?;
        let mut permissions = Vec::new();
        for row in rows {
            if let Ok(permission) = row {
                permissions.push(permission);
            }
        }
        Ok(permissions)
    }

    /// Load the cached threat-feed entries persisted by the reputation worker.
    /// A missing table/database yields an empty snapshot after `init_db`.
    pub fn load_threat_feed(db_path: &Path) -> Result<Vec<ThreatFeedEntry>, rusqlite::Error> {
        let conn = Self::init_db(db_path)?;
        Self::load_threat_feed_from(&conn)
    }

    fn load_threat_feed_from(conn: &Connection) -> Result<Vec<ThreatFeedEntry>, rusqlite::Error> {
        let mut stmt =
            conn.prepare("SELECT key, source FROM threat_feed_entries ORDER BY key ASC")?;
        let rows = stmt.query_map([], |row| {
            Ok(ThreatFeedEntry {
                key: row.get(0)?,
                source: row.get(1)?,
            })
        })?;
        let mut entries = Vec::new();
        for row in rows {
            if let Ok(entry) = row {
                entries.push(entry);
            }
        }
        Ok(entries)
    }

    /// Search history by prefix for omnibox autocomplete.
    pub fn query_history_prefix(
        db_path: &Path,
        prefix: &str,
        limit: usize,
    ) -> Result<Vec<HistoryItem>, rusqlite::Error> {
        let conn = Connection::open(db_path)?;
        let escaped = prefix
            .replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_");
        let pattern = format!("{escaped}%");
        let mut stmt = conn.prepare(
            "SELECT url, title, visit_count, last_visited FROM history 
             WHERE url LIKE ?1 ESCAPE '\\' OR title LIKE ?1 ESCAPE '\\' 
             ORDER BY visit_count DESC, last_visited DESC LIMIT ?2",
        )?;

        let rows = stmt.query_map(params![pattern, limit as i64], |row| {
            Ok(HistoryItem {
                url: row.get(0)?,
                title: row.get(1)?,
                visit_count: row.get(2)?,
                last_visited: row.get::<_, i64>(3)? as u64,
            })
        })?;

        let mut items = Vec::new();
        for r in rows {
            if let Ok(item) = r {
                items.push(item);
            }
        }
        Ok(items)
    }

    /// Spawn dedicated background database worker thread.
    pub fn start_worker(&self) -> Result<StorageHandle, String> {
        let (tx, rx) = unbounded_channel::<DbCommand>();
        let db_path = self.db_path.clone();
        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<Result<(), String>>(1);

        std::thread::Builder::new()
            .name("sqlite-worker".to_string())
            .spawn(move || {
                run_worker_loop(db_path, rx, ready_tx);
            })
            .map_err(|error| format!("Failed to spawn sqlite worker thread: {error}"))?;

        match ready_rx.recv_timeout(Duration::from_secs(10)) {
            Ok(Ok(())) => Ok(StorageHandle { sender: tx }),
            Ok(Err(error)) => Err(format!("SQLite worker failed to initialize: {error}")),
            Err(error) => Err(format!(
                "SQLite worker did not acknowledge initialization: {error}"
            )),
        }
    }
}

/// Tighten the SQLite database and sidecar files to owner-only permissions on
/// Unix. The parent component may be shared (such as `/tmp`), so only the
/// database files themselves are restricted.
fn restrict_database_file_permissions(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

        // Pre-create with 0600 before SQLite creates WAL/SHM sidecars so they
        // inherit the database's private mode rather than the process umask.
        if !path.exists() {
            if let Ok(file) = std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .mode(0o600)
                .open(path)
            {
                drop(file);
            }
        }
        if path.exists() {
            if let Err(error) =
                std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            {
                tracing::warn!(
                    "Could not set private permissions on {}: {error}",
                    path.display()
                );
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
}

fn table_has_column(conn: &Connection, table: &str, column: &str) -> Result<bool, rusqlite::Error> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let columns = stmt.query_map([], |row| row.get::<_, String>(1))?;
    for name in columns {
        if name? == column {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(crate) fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Apply one persisted command. Kept synchronous and side-effect-free outside
/// SQLite so the worker loop and unit tests exercise identical behavior.
fn apply_command(conn: &mut Connection, cmd: DbCommand) {
    match cmd {
        DbCommand::RecordVisit { url, title } => {
            let now = now_epoch_secs();
            let res = conn.execute(
                "INSERT INTO history (url, title, visit_count, last_visited)
                 VALUES (?1, ?2, 1, ?3)
                 ON CONFLICT(url) DO UPDATE SET
                     visit_count = visit_count + 1,
                     last_visited = ?3,
                     title = CASE WHEN ?2 != '' THEN ?2 ELSE title END",
                params![url, title, now as i64],
            );
            if let Err(e) = res {
                tracing::warn!("Failed to record history visit: {}", e);
            }
        }
        DbCommand::UpdateHistoryTitle { url, title } => {
            let res = conn.execute(
                "UPDATE history
                 SET title = CASE WHEN ?2 != '' THEN ?2 ELSE title END
                 WHERE url = ?1",
                params![url, title],
            );
            if let Err(e) = res {
                tracing::warn!("Failed to update history title: {}", e);
            }
        }
        DbCommand::SaveSession { tabs } => {
            let result = (|| -> Result<(), rusqlite::Error> {
                let tx = conn.transaction()?;
                tx.execute("DELETE FROM session_tabs", [])?;

                for (idx, tab) in tabs.iter().enumerate() {
                    tx.execute(
                        "INSERT INTO session_tabs
                         (tab_index, workspace_id, url, title, is_active, is_hibernated, is_pinned)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                        params![
                            idx as i64,
                            tab.workspace_id as i64,
                            tab.url,
                            tab.title,
                            if tab.is_active { 1 } else { 0 },
                            if tab.is_hibernated { 1 } else { 0 },
                            if tab.is_pinned { 1 } else { 0 },
                        ],
                    )?;
                }

                tx.commit()
            })();
            if let Err(e) = result {
                tracing::warn!("Failed to save session: {e}");
            }
        }
        DbCommand::SaveWorkspaces { workspaces } => {
            let result = (|| -> Result<(), rusqlite::Error> {
                let tx = conn.transaction()?;
                tx.execute("DELETE FROM workspaces", [])?;
                for workspace in &workspaces {
                    tx.execute(
                        "INSERT INTO workspaces
                         (id, name, icon, color, is_default, is_active, sort_index)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                        params![
                            workspace.id as i64,
                            Workspace::normalize_name(&workspace.name),
                            workspace.icon.storage_key(),
                            workspace.color.storage_key(),
                            if workspace.is_default { 1 } else { 0 },
                            if workspace.is_active { 1 } else { 0 },
                            workspace.id as i64,
                        ],
                    )?;
                }
                tx.commit()
            })();
            if let Err(e) = result {
                tracing::warn!("Failed to save workspaces: {e}");
            }
        }
        DbCommand::AddBookmark {
            workspace_id,
            url,
            title,
            folder,
        } => {
            let now = now_epoch_secs();
            let res = conn.execute(
                "INSERT INTO bookmarks (workspace_id, url, title, folder, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(workspace_id, url) DO UPDATE SET title = ?3, folder = ?4",
                params![workspace_id as i64, url, title, folder, now as i64],
            );
            if let Err(e) = res {
                tracing::warn!("Failed to add bookmark: {}", e);
            }
        }
        DbCommand::SaveBookmark {
            original_workspace_id,
            original_url,
            workspace_id,
            url,
            title,
            folder,
        } => {
            let res = conn.execute(
                "UPDATE bookmarks
                 SET workspace_id = ?1, url = ?2, title = ?3, folder = ?4
                 WHERE workspace_id = ?5 AND url = ?6",
                params![
                    workspace_id as i64,
                    url,
                    title,
                    folder,
                    original_workspace_id as i64,
                    original_url
                ],
            );
            if let Err(e) = res {
                tracing::warn!("Failed to save bookmark edits: {}", e);
            }
        }
        DbCommand::DeleteBookmark { workspace_id, url } => {
            let res = conn.execute(
                "DELETE FROM bookmarks WHERE workspace_id = ?1 AND url = ?2",
                params![workspace_id as i64, url],
            );
            if let Err(e) = res {
                tracing::warn!("Failed to delete bookmark: {}", e);
            }
        }
        DbCommand::RenameBookmarkFolder {
            workspace_id,
            from,
            to,
        } => {
            let res = conn.execute(
                "UPDATE bookmarks SET folder = ?3
                 WHERE workspace_id = ?1 AND folder = ?2",
                params![workspace_id as i64, from, to],
            );
            if let Err(e) = res {
                tracing::warn!("Failed to rename bookmark folder: {}", e);
            }
        }
        DbCommand::LoadBookmarks { reply } => match StorageManager::load_bookmarks_from(conn) {
            Ok(bookmarks) => {
                let _ = reply.send(bookmarks);
            }
            Err(error) => {
                tracing::warn!("Failed to reload bookmarks: {error}");
                let _ = reply.send(Vec::new());
            }
        },
        DbCommand::LoadHistory { reply } => {
            match StorageManager::load_history_from(conn, crate::config::HISTORY_LOAD_LIMIT) {
                Ok(history) => {
                    let _ = reply.send(history);
                }
                Err(error) => {
                    tracing::warn!("Failed to reload history: {error}");
                    let _ = reply.send(Vec::new());
                }
            }
        }
        DbCommand::LoadAllHistory { reply } => match StorageManager::load_all_history_from(conn) {
            Ok(history) => {
                let _ = reply.send(history);
            }
            Err(error) => {
                tracing::warn!("Failed to load history for export: {error}");
                let _ = reply.send(Vec::new());
            }
        },
        DbCommand::DeleteHistory { url } => {
            if let Err(error) = conn.execute("DELETE FROM history WHERE url = ?1", params![url]) {
                tracing::warn!("Failed to delete history entry: {error}");
            }
        }
        DbCommand::ClearHistory => {
            if let Err(error) = conn.execute("DELETE FROM history", []) {
                tracing::warn!("Failed to clear history: {error}");
            }
        }
        DbCommand::SavePreferences { preferences } => {
            let json = match preferences.to_json() {
                Ok(json) => json,
                Err(e) => {
                    tracing::warn!("Failed to serialize preferences: {e}");
                    return;
                }
            };
            let res = conn.execute(
                "INSERT INTO preferences (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![PREFERENCES_DB_KEY, json],
            );
            if let Err(e) = res {
                tracing::warn!("Failed to save preferences: {e}");
            }
        }
        DbCommand::SaveThreatFeed { entries, reply } => {
            let result = (|| -> Result<(), rusqlite::Error> {
                let tx = conn.transaction()?;
                tx.execute("DELETE FROM threat_feed_entries", [])?;
                for entry in &entries {
                    tx.execute(
                        "INSERT OR REPLACE INTO threat_feed_entries (key, source)
                         VALUES (?1, ?2)",
                        params![entry.key, entry.source],
                    )?;
                }
                tx.commit()
            })();
            match result {
                Ok(()) => {
                    if let Some(reply) = reply {
                        let _ = reply.send(Ok(()));
                    }
                }
                Err(error) => {
                    let message = format!("Failed to save threat feed entries: {error}");
                    tracing::warn!("{message}");
                    if let Some(reply) = reply {
                        let _ = reply.send(Err(message));
                    }
                }
            }
        }
        DbCommand::SaveDownload { item } => {
            let res = conn.execute(
                "INSERT INTO downloads
                 (download_id, tab_id, url, suggested_name, full_path, state,
                  received_bytes, total_bytes, percent_complete, current_speed,
                  engine, segments, temp_path, started_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)
                 ON CONFLICT(download_id) DO UPDATE SET
                     tab_id = excluded.tab_id,
                     url = excluded.url,
                     suggested_name = excluded.suggested_name,
                     full_path = excluded.full_path,
                     state = excluded.state,
                     received_bytes = excluded.received_bytes,
                     total_bytes = excluded.total_bytes,
                     percent_complete = excluded.percent_complete,
                     current_speed = excluded.current_speed,
                     engine = excluded.engine,
                     segments = excluded.segments,
                     temp_path = excluded.temp_path,
                     started_at = excluded.started_at,
                     updated_at = excluded.updated_at",
                params![
                    item.id as i64,
                    item.tab_id as i64,
                    item.url,
                    item.suggested_name,
                    item.full_path,
                    item.state.as_str(),
                    item.received_bytes,
                    item.total_bytes,
                    item.percent_complete as i64,
                    item.current_speed,
                    item.engine.as_str(),
                    item.segments as i64,
                    item.temp_path,
                    item.started_at as i64,
                    item.updated_at as i64,
                ],
            );
            if let Err(e) = res {
                tracing::warn!("Failed to save download: {}", e);
            }
        }
        DbCommand::RemoveDownload { download_id } => {
            let res = conn.execute(
                "DELETE FROM downloads WHERE download_id = ?1",
                params![download_id as i64],
            );
            if let Err(e) = res {
                tracing::warn!("Failed to remove download: {}", e);
            }
        }
        DbCommand::ClearCompletedDownloads => {
            let res = conn.execute(
                "DELETE FROM downloads WHERE state IN ('completed', 'canceled', 'interrupted', 'blocked')",
                [],
            );
            if let Err(e) = res {
                tracing::warn!("Failed to clear completed downloads: {}", e);
            }
        }
        DbCommand::SaveSitePermission {
            origin,
            permission,
            allowed,
        } => {
            let now = now_epoch_secs();
            let res = conn.execute(
                "INSERT INTO site_permissions (origin, permission, allowed, updated_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(origin, permission) DO UPDATE SET
                     allowed = excluded.allowed,
                     updated_at = excluded.updated_at",
                params![origin, permission, if allowed { 1 } else { 0 }, now as i64],
            );
            if let Err(e) = res {
                tracing::warn!("Failed to save site permission: {}", e);
            }
        }
        DbCommand::ClearSitePermission { origin, permission } => {
            let res = conn.execute(
                "DELETE FROM site_permissions WHERE origin = ?1 AND permission = ?2",
                params![origin, permission],
            );
            if let Err(e) = res {
                tracing::warn!("Failed to clear site permission: {}", e);
            }
        }
        DbCommand::ImportBrowserData {
            workspace_id,
            bookmarks,
            history,
            cancel,
            reply,
        } => apply_browser_import(conn, workspace_id, bookmarks, history, cancel, reply),
        DbCommand::FlushWal => {
            if let Err(error) = checkpoint_wal(conn) {
                tracing::warn!("SQLite WAL checkpoint failed: {error}");
            }
        }
        DbCommand::FlushWalAck(reply) => {
            let _ = reply.send(checkpoint_wal(conn));
        }
    }
}

/// Run a truncating WAL checkpoint and inspect SQLite's `(busy, log, checkpointed)`
/// result row. A busy checkpoint means some frames were not flushed.
fn checkpoint_wal(conn: &mut Connection) -> Result<(), String> {
    let busy: i64 = conn
        .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get(0))
        .map_err(|error| format!("WAL checkpoint failed: {error}"))?;
    if busy != 0 {
        return Err(format!("WAL checkpoint busy (busy={busy})"));
    }
    Ok(())
}

/// Apply all imported rows atomically. The caller performs this on the SQLite
/// worker thread and waits on `reply` from a separate import thread.
fn apply_browser_import(
    conn: &mut Connection,
    workspace_id: u64,
    bookmarks: Vec<ImportedBookmark>,
    history: Vec<ImportedVisit>,
    cancel: Arc<AtomicBool>,
    reply: std::sync::mpsc::SyncSender<ImportReport>,
) {
    let mut report = ImportReport {
        bookmarks_found: bookmarks.len(),
        history_found: history.len(),
        ..ImportReport::default()
    };
    let mut canceled = false;

    let result = (|| -> Result<(), String> {
        if cancel.load(Ordering::Relaxed) {
            canceled = true;
            return Ok(());
        }

        let tx = conn
            .transaction()
            .map_err(|error| format!("Could not begin import transaction: {error}"))?;

        for bookmark in &bookmarks {
            if cancel.load(Ordering::Relaxed) {
                canceled = true;
                return Ok(());
            }
            let changed = tx
                .execute(
                    "INSERT INTO bookmarks (workspace_id, url, title, folder, created_at)
                     VALUES (?1, ?2, ?3, ?4, ?5)
                     ON CONFLICT(workspace_id, url) DO UPDATE SET
                         title = CASE WHEN excluded.title != '' THEN excluded.title ELSE bookmarks.title END,
                         folder = excluded.folder",
                    params![
                        workspace_id as i64,
                        bookmark.url,
                        bookmark.title,
                        bookmark.folder,
                        now_epoch_secs() as i64,
                    ],
                )
                .map_err(|error| format!("Could not import a bookmark: {error}"))?;
            report.bookmarks_added += changed;
        }

        for visit in &history {
            if cancel.load(Ordering::Relaxed) {
                canceled = true;
                return Ok(());
            }
            let changed = tx
                .execute(
                    "INSERT INTO history (url, title, visit_count, last_visited)
                     VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(url) DO UPDATE SET
                         visit_count = history.visit_count + excluded.visit_count,
                         last_visited = MAX(history.last_visited, excluded.last_visited),
                         title = CASE WHEN excluded.title != '' THEN excluded.title ELSE history.title END",
                    params![
                        visit.url,
                        visit.title,
                        visit.visit_count as i64,
                        visit.last_visited,
                    ],
                )
                .map_err(|error| format!("Could not import a history entry: {error}"))?;
            report.history_added += changed;
        }

        if cancel.load(Ordering::Relaxed) {
            canceled = true;
            return Ok(());
        }
        tx.commit()
            .map_err(|error| format!("Could not commit import transaction: {error}"))?;
        Ok(())
    })();

    if canceled {
        report = ImportReport::canceled();
        report.bookmarks_found = bookmarks.len();
        report.history_found = history.len();
    } else if let Err(error) = result {
        report.bookmarks_added = 0;
        report.history_added = 0;
        report.errors.push(error);
    }
    let _ = reply.send(report);
}

fn run_worker_loop(
    db_path: PathBuf,
    mut rx: UnboundedReceiver<DbCommand>,
    ready: std::sync::mpsc::SyncSender<Result<(), String>>,
) {
    let mut conn = match StorageManager::init_db(&db_path) {
        Ok(c) => {
            let _ = ready.send(Ok(()));
            c
        }
        Err(e) => {
            let message = format!("Failed to open SQLite database at {:?}: {}", db_path, e);
            tracing::error!("{message}");
            let _ = ready.send(Err(message));
            return;
        }
    };

    tracing::info!("SQLite storage worker started at {:?}", db_path);

    while let Some(cmd) = rx.blocking_recv() {
        apply_command(&mut conn, cmd);
    }

    if let Err(error) = checkpoint_wal(&mut conn) {
        tracing::warn!("SQLite WAL checkpoint during shutdown failed: {error}");
    }
    tracing::info!("SQLite storage worker shut down cleanly");
}

#[cfg(test)]
#[path = "db/tests.rs"]
mod tests;
