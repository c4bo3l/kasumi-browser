//! Persistent request-context buckets for workspace storage isolation.
#![allow(dead_code)]
//!
//! Shared workspaces all map to one persistent bucket under the runtime
//! workspace cache root; each Isolated workspace maps to its own persistent
//! bucket named after the workspace id; private spaces map to an ephemeral
//! in-memory bucket. The helpers here are pure filesystem/planning code with no
//! CEF calls so the isolation behavior can be unit tested without a browser
//! runtime.

use std::collections::BTreeMap;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::config::{
    create_private_dir_all_owned, validate_owned_chain, BrowserPreferences, Workspace,
    WorkspaceStorageMode,
};

/// Logical request-context identity. Every live browser resolves one bucket
/// when it is spawned; live tabs keep that bucket even if preferences change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ContextBucket {
    Shared,
    Isolated(u64),
    Private,
    /// Dedicated on-disk isolated context for the built-in Banking workspace.
    /// It lives at `<workspace_cache_root>/bank` and is cleared asynchronously
    /// and removed when the Banking workspace closes or Kasumi exits.
    Bank,
}

impl fmt::Display for ContextBucket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Shared => f.write_str("shared workspace context"),
            Self::Isolated(id) => write!(f, "isolated workspace {id} context"),
            Self::Private => f.write_str("private context"),
            Self::Bank => f.write_str("banking workspace context"),
        }
    }
}

/// Errors returned while resolving or creating workspace request contexts.
/// Callers must fail closed instead of falling back to CEF's global context.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkspaceContextError {
    InvalidCacheRoot {
        root: PathBuf,
        reason: String,
    },
    InvalidWorkspaceId(u64),
    CacheDir {
        path: PathBuf,
        reason: String,
    },
    CreateContext {
        bucket: ContextBucket,
        reason: String,
    },
    LegacyLayout {
        path: PathBuf,
        reason: String,
    },
}

impl fmt::Display for WorkspaceContextError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidCacheRoot { root, reason } => {
                write!(
                    f,
                    "invalid workspace cache root {}: {reason}",
                    root.display()
                )
            }
            Self::InvalidWorkspaceId(id) => {
                write!(f, "workspace id {id} cannot be used for isolation")
            }
            Self::CacheDir { path, reason } => {
                write!(
                    f,
                    "cannot prepare workspace cache dir {}: {reason}",
                    path.display()
                )
            }
            Self::CreateContext { bucket, reason } => {
                write!(f, "cannot create {bucket}: {reason}")
            }
            Self::LegacyLayout { path, reason } => {
                write!(
                    f,
                    "legacy workspace layout migration failed at {}: {reason}",
                    path.display()
                )
            }
        }
    }
}

impl std::error::Error for WorkspaceContextError {}

/// Pure settings plan for one request-context bucket. `cache_path` is an
/// absolute child of the workspace cache root for persistent buckets and
/// `None` for the ephemeral private bucket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextSpec {
    pub bucket: ContextBucket,
    pub cache_path: Option<PathBuf>,
    pub persist_session_cookies: bool,
}

impl ContextSpec {
    pub fn is_ephemeral(&self) -> bool {
        self.cache_path.is_none()
    }
}

/// Map a normal workspace id and its effective mode to a context bucket.
/// Private workspaces are handled separately by the caller as `Private`;
/// Banking is always a distinct bucket regardless of preference values.
pub fn bucket_for_workspace(workspace_id: u64, mode: WorkspaceStorageMode) -> ContextBucket {
    if Workspace::is_bank_id(workspace_id) {
        return ContextBucket::Bank;
    }
    if Workspace::is_private_id(workspace_id) {
        return ContextBucket::Private;
    }
    match mode {
        WorkspaceStorageMode::Shared => ContextBucket::Shared,
        WorkspaceStorageMode::Isolated => ContextBucket::Isolated(workspace_id),
    }
}

/// Production workspace storage-bucket selection shared by `TabManager` and
/// tests: private spaces always resolve to the ephemeral bucket, Banking
/// always resolves to its dedicated isolated bucket, and every other workspace
/// applies its override or the preferences default.
pub fn resolve_storage_bucket(
    workspace_id: u64,
    is_private: bool,
    override_mode: Option<WorkspaceStorageMode>,
    default_mode: WorkspaceStorageMode,
) -> ContextBucket {
    if Workspace::is_bank_id(workspace_id) {
        ContextBucket::Bank
    } else if is_private || Workspace::is_private_id(workspace_id) {
        ContextBucket::Private
    } else {
        bucket_for_workspace(workspace_id, override_mode.unwrap_or(default_mode))
    }
}

/// Resolve the effective context bucket for a workspace using the preferences
/// override map and default.
pub fn resolve_workspace_bucket(
    workspace: &Workspace,
    preferences: &BrowserPreferences,
) -> ContextBucket {
    if Workspace::is_bank_id(workspace.id) {
        return ContextBucket::Bank;
    }
    if Workspace::is_private_id(workspace.id) {
        return ContextBucket::Private;
    }
    let override_mode = preferences
        .workspace_storage_overrides
        .get(&workspace.id)
        .copied()
        .or(workspace.storage_mode);
    resolve_storage_bucket(
        workspace.id,
        false,
        override_mode,
        preferences.workspace_storage_default,
    )
}

fn owned_root_for_profile_root(root: &Path) -> Result<&Path, WorkspaceContextError> {
    match root.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => Ok(parent),
        _ => Err(WorkspaceContextError::InvalidCacheRoot {
            root: root.to_path_buf(),
            reason: "profile root has no parent data directory".to_string(),
        }),
    }
}

fn validate_cache_root(root: &Path) -> Result<(), WorkspaceContextError> {
    if root.as_os_str().is_empty() {
        return Err(WorkspaceContextError::InvalidCacheRoot {
            root: root.to_path_buf(),
            reason: "path is empty".to_string(),
        });
    }
    if !root.is_absolute() {
        return Err(WorkspaceContextError::InvalidCacheRoot {
            root: root.to_path_buf(),
            reason: "path is not absolute".to_string(),
        });
    }
    if root.to_string_lossy().contains('\0') {
        return Err(WorkspaceContextError::InvalidCacheRoot {
            root: root.to_path_buf(),
            reason: "path contains a NUL byte".to_string(),
        });
    }
    // The profile root is `<data_dir>/cache`. Validate the application-owned
    // chain from `<data_dir>` down through the profile root so a symlinked
    // `<data_dir>` or `<data_dir>/cache` is rejected, while legitimate OS
    // ancestors above `<data_dir>` (for example `/tmp` on macOS) stay allowed.
    let owned_root = owned_root_for_profile_root(root)?;
    validate_owned_chain(owned_root, root).map_err(|error| {
        WorkspaceContextError::InvalidCacheRoot {
            root: root.to_path_buf(),
            reason: error.to_string(),
        }
    })?;
    Ok(())
}

/// Validate that a resolved persistent profile directory is an explicit direct
/// child of the profile root with the expected bucket name. This invariant
/// matches CEF's requirement that a request-context `cache_path` is a direct
/// child profile directory of `CefSettings.root_cache_path`.
pub fn validate_direct_child_profile_path(
    profile_root: &Path,
    bucket: ContextBucket,
    cache_path: &Path,
) -> Result<(), WorkspaceContextError> {
    let expected_name = match bucket {
        ContextBucket::Private => {
            return Err(WorkspaceContextError::CacheDir {
                path: cache_path.to_path_buf(),
                reason: "private bucket must not have a profile path".to_string(),
            });
        }
        ContextBucket::Shared => "shared".to_string(),
        ContextBucket::Isolated(workspace_id) => {
            if workspace_id == 0
                || Workspace::is_private_id(workspace_id)
                || Workspace::is_bank_id(workspace_id)
            {
                return Err(WorkspaceContextError::InvalidWorkspaceId(workspace_id));
            }
            format!("workspace-{workspace_id}")
        }
        ContextBucket::Bank => "bank".to_string(),
    };
    if !cache_path.is_absolute() || cache_path.parent() != Some(profile_root) {
        return Err(WorkspaceContextError::CacheDir {
            path: cache_path.to_path_buf(),
            reason: format!(
                "profile path is not a direct child of {}",
                profile_root.display()
            ),
        });
    }
    if cache_path.file_name().and_then(|name| name.to_str()) != Some(expected_name.as_str()) {
        return Err(WorkspaceContextError::CacheDir {
            path: cache_path.to_path_buf(),
            reason: format!("profile path does not match expected bucket name {expected_name}"),
        });
    }
    Ok(())
}

/// Resolve the cache directory for a persistent bucket. Private returns
/// `Ok(None)` because it must never touch disk. The returned path is always an
/// absolute direct child of `workspace_cache_root`.
pub fn context_cache_path(
    workspace_cache_root: &Path,
    bucket: ContextBucket,
) -> Result<Option<PathBuf>, WorkspaceContextError> {
    match bucket {
        ContextBucket::Private => Ok(None),
        ContextBucket::Shared => {
            validate_cache_root(workspace_cache_root)?;
            Ok(Some(workspace_cache_root.join("shared")))
        }
        ContextBucket::Isolated(workspace_id) => {
            if workspace_id == 0
                || Workspace::is_private_id(workspace_id)
                || Workspace::is_bank_id(workspace_id)
            {
                return Err(WorkspaceContextError::InvalidWorkspaceId(workspace_id));
            }
            validate_cache_root(workspace_cache_root)?;
            Ok(Some(
                workspace_cache_root.join(format!("workspace-{workspace_id}")),
            ))
        }
        ContextBucket::Bank => {
            validate_cache_root(workspace_cache_root)?;
            Ok(Some(workspace_cache_root.join("bank")))
        }
    }
}

/// Build the pure context settings plan and create the persistent cache
/// directory (0700, refusing symlinks/non-directories) when needed.
pub fn resolve_context_spec(
    workspace_cache_root: &Path,
    bucket: ContextBucket,
) -> Result<ContextSpec, WorkspaceContextError> {
    let Some(cache_path) = context_cache_path(workspace_cache_root, bucket)? else {
        return Ok(ContextSpec {
            bucket: ContextBucket::Private,
            cache_path: None,
            persist_session_cookies: false,
        });
    };
    validate_direct_child_profile_path(workspace_cache_root, bucket, &cache_path)?;
    let owned_root = owned_root_for_profile_root(workspace_cache_root)?;
    create_private_dir_all_owned(owned_root, &cache_path).map_err(|error| {
        WorkspaceContextError::CacheDir {
            path: cache_path.clone(),
            reason: error.to_string(),
        }
    })?;
    validate_direct_child_profile_path(workspace_cache_root, bucket, &cache_path)?;
    let metadata = std::fs::symlink_metadata(&cache_path).map_err(|error| {
        WorkspaceContextError::CacheDir {
            path: cache_path.clone(),
            reason: error.to_string(),
        }
    })?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(WorkspaceContextError::CacheDir {
            path: cache_path,
            reason: "path is not a real directory".to_string(),
        });
    }
    if !cache_path.is_absolute() {
        return Err(WorkspaceContextError::CacheDir {
            path: cache_path,
            reason: "cache path is not absolute".to_string(),
        });
    }

    // Persistent leaf cache directories must stay owner-only even when an
    // older or externally created directory already existed.
    crate::config::restrict_private_directory(&cache_path).map_err(|error| {
        WorkspaceContextError::CacheDir {
            path: cache_path.clone(),
            reason: format!("cannot tighten leaf private permissions: {error}"),
        }
    })?;

    Ok(ContextSpec {
        bucket,
        cache_path: Some(cache_path),
        persist_session_cookies: true,
    })
}

/// Whether an isolated workspace cache directory already exists. Used to avoid
/// reusing a workspace id while its old isolated data is still on disk.
pub fn isolated_cache_dir_exists(workspace_cache_root: &Path, workspace_id: u64) -> bool {
    match context_cache_path(workspace_cache_root, ContextBucket::Isolated(workspace_id)) {
        Ok(Some(path)) => std::fs::symlink_metadata(&path).is_ok(),
        Ok(None) => false,
        Err(_) => true,
    }
}

const WORKSPACE_ID_HIGH_WATER_FILE: &str = ".workspace-id-high-water";
pub const LEGACY_WORKSPACES_DIR_NAME: &str = "workspaces";
const LEGACY_BANK_FAILURE_REPORT_FILE: &str = "bank-cleanup-failure.txt";
const MAX_WORKSPACE_ID_FLOOR_BYTES: u64 = 32;

static TEMP_FILE_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn unique_temp_suffix() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = TEMP_FILE_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("{}-{nanos:032x}-{counter:016x}", std::process::id())
}

fn parse_workspace_id_high_water(text: &str) -> Option<u64> {
    let trimmed = text.trim();
    if trimmed.is_empty()
        || trimmed.len() > 20
        || !trimmed.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    trimmed.parse::<u64>().ok()
}

fn read_workspace_id_high_water_file(path: &Path) -> Result<Option<u64>, WorkspaceContextError> {
    let file = match crate::config::open_private_read_file(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(WorkspaceContextError::CacheDir {
                path: path.to_path_buf(),
                reason: format!("cannot read workspace id floor: {error}"),
            });
        }
    };
    let metadata = file
        .metadata()
        .map_err(|error| WorkspaceContextError::CacheDir {
            path: path.to_path_buf(),
            reason: format!("cannot inspect workspace id floor: {error}"),
        })?;
    if !metadata.is_file() || metadata.len() > MAX_WORKSPACE_ID_FLOOR_BYTES {
        return Err(WorkspaceContextError::CacheDir {
            path: path.to_path_buf(),
            reason: "workspace id floor is not a bounded regular file".to_string(),
        });
    }
    use std::io::Read;
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(MAX_WORKSPACE_ID_FLOOR_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| WorkspaceContextError::CacheDir {
            path: path.to_path_buf(),
            reason: format!("cannot read workspace id floor: {error}"),
        })?;
    if bytes.len() as u64 > MAX_WORKSPACE_ID_FLOOR_BYTES {
        return Err(WorkspaceContextError::CacheDir {
            path: path.to_path_buf(),
            reason: "workspace id floor exceeded the byte cap".to_string(),
        });
    }
    let text = std::str::from_utf8(&bytes).map_err(|error| WorkspaceContextError::CacheDir {
        path: path.to_path_buf(),
        reason: format!("workspace id floor is not UTF-8: {error}"),
    })?;
    match parse_workspace_id_high_water(text) {
        Some(value) => Ok(Some(value)),
        None => Err(WorkspaceContextError::CacheDir {
            path: path.to_path_buf(),
            reason: "workspace id floor is corrupt".to_string(),
        }),
    }
}

fn read_workspace_id_high_water(profile_root: &Path) -> Result<Option<u64>, WorkspaceContextError> {
    let path = profile_root.join(WORKSPACE_ID_HIGH_WATER_FILE);
    read_workspace_id_high_water_file(&path)
}

fn write_workspace_id_high_water_atomic(
    profile_root: &Path,
    next_id: u64,
) -> Result<(), WorkspaceContextError> {
    validate_cache_root(profile_root)?;
    let owned_root = owned_root_for_profile_root(profile_root)?;
    create_private_dir_all_owned(owned_root, profile_root).map_err(|error| {
        WorkspaceContextError::CacheDir {
            path: profile_root.to_path_buf(),
            reason: format!("cannot create profile root for id floor: {error}"),
        }
    })?;
    let path = profile_root.join(WORKSPACE_ID_HIGH_WATER_FILE);
    let temp_path = profile_root.join(format!(
        "{WORKSPACE_ID_HIGH_WATER_FILE}.tmp-{}",
        unique_temp_suffix()
    ));
    use std::io::Write;
    let write_result = (|| -> io::Result<()> {
        let mut file = crate::config::open_private_truncate_file(&temp_path)?;
        writeln!(file, "{next_id}")?;
        file.sync_all()?;
        std::fs::rename(&temp_path, &path)?;
        #[cfg(unix)]
        {
            // Best-effort directory sync for durability after the atomic
            // rename; the file itself was already fsynced above.
            if let Ok(directory) = std::fs::File::open(profile_root) {
                if let Err(error) = directory.sync_all() {
                    tracing::warn!("Could not fsync profile root after id floor rename: {error}");
                }
            }
        }
        Ok(())
    })();
    if let Err(error) = write_result {
        let _ = std::fs::remove_file(&temp_path);
        return Err(WorkspaceContextError::CacheDir {
            path,
            reason: format!("could not atomically persist workspace id floor: {error}"),
        });
    }
    Ok(())
}

/// Persist a monotonically increasing workspace-id floor so a deleted highest
/// workspace id is never reused after its cache directory is removed. Fails
/// closed on corrupt/unreadable floors and writes atomically
/// (temp file + fsync + rename).
pub fn ensure_workspace_id_high_water(
    profile_root: &Path,
    next_id: u64,
) -> Result<(), WorkspaceContextError> {
    if next_id == 0 || Workspace::is_reserved_ephemeral_id(next_id) {
        return Ok(());
    }
    validate_cache_root(profile_root)?;
    let owned_root = owned_root_for_profile_root(profile_root)?;
    create_private_dir_all_owned(owned_root, profile_root).map_err(|error| {
        WorkspaceContextError::CacheDir {
            path: profile_root.to_path_buf(),
            reason: format!("cannot create profile root for id floor: {error}"),
        }
    })?;
    if let Some(existing) = read_workspace_id_high_water(profile_root)? {
        if existing >= next_id {
            return Ok(());
        }
    }
    write_workspace_id_high_water_atomic(profile_root, next_id)
}

/// Pick the next workspace id that is not in `existing_ids`, is at or above the
/// persisted high-water mark, and has no leftover isolated cache directory.
/// Returns `None` if no id can be allocated safely instead of ever reusing
/// another workspace's storage (including when the floor is corrupt).
pub fn next_available_workspace_id(
    workspace_cache_root: &Path,
    existing_ids: &[u64],
) -> Option<u64> {
    let max_id = existing_ids
        .iter()
        .copied()
        .filter(|id| *id != 0 && !Workspace::is_reserved_ephemeral_id(*id))
        .max()
        .unwrap_or(Workspace::DEFAULT_ID);
    let floor = match read_workspace_id_high_water(workspace_cache_root) {
        Ok(Some(value)) => value,
        Ok(None) => 0,
        Err(_) => return None,
    };
    let start = max_id.checked_add(1)?.max(floor);
    let mut candidate = start.max(Workspace::DEFAULT_ID + 1);
    for _ in 0..4096 {
        if candidate == 0 || Workspace::is_reserved_ephemeral_id(candidate) {
            candidate = candidate.checked_add(1)?;
            continue;
        }
        if existing_ids.contains(&candidate) {
            candidate = candidate.checked_add(1)?;
            continue;
        }
        if isolated_cache_dir_exists(workspace_cache_root, candidate) {
            candidate = candidate.checked_add(1)?;
            continue;
        }
        return Some(candidate);
    }
    None
}

/// Allocate and persist the next workspace id so the id is retired even after
/// the workspace is later deleted and its cache directory removed. Returns
/// `None` when the floor cannot be read or persisted atomically.
pub fn reserve_next_workspace_id(workspace_cache_root: &Path, existing_ids: &[u64]) -> Option<u64> {
    let id = next_available_workspace_id(workspace_cache_root, existing_ids)?;
    ensure_workspace_id_high_water(workspace_cache_root, id.checked_add(1)?).ok()?;
    Some(id)
}

/// Remove isolated workspace cache directories whose workspace id no longer
/// exists. Startup cleanup fails closed on symlinked/non-directory entries and
/// reports the ids it removed.
pub fn purge_orphaned_workspace_caches(
    workspace_cache_root: &Path,
    valid_ids: &[u64],
) -> Result<Vec<u64>, WorkspaceContextError> {
    validate_cache_root(workspace_cache_root)?;
    let entries = match std::fs::read_dir(workspace_cache_root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(WorkspaceContextError::CacheDir {
                path: workspace_cache_root.to_path_buf(),
                reason: error.to_string(),
            });
        }
    };
    let mut removed = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| WorkspaceContextError::CacheDir {
            path: workspace_cache_root.to_path_buf(),
            reason: error.to_string(),
        })?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let Some(id_text) = name.strip_prefix("workspace-") else {
            continue;
        };
        let Ok(workspace_id) = id_text.parse::<u64>() else {
            continue;
        };
        if valid_ids.contains(&workspace_id) {
            continue;
        }
        let path = entry.path();
        let metadata =
            std::fs::symlink_metadata(&path).map_err(|error| WorkspaceContextError::CacheDir {
                path: path.clone(),
                reason: error.to_string(),
            })?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err(WorkspaceContextError::CacheDir {
                path,
                reason: "refusing to purge a symlink or non-directory".to_string(),
            });
        }
        std::fs::remove_dir_all(&path).map_err(|error| WorkspaceContextError::CacheDir {
            path: path.clone(),
            reason: error.to_string(),
        })?;
        removed.push(workspace_id);
    }
    Ok(removed)
}

/// Summary of a pre-CEF legacy profile-layout migration.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LegacyLayoutMigration {
    pub migrated_floor: bool,
    pub migrated_report: bool,
    pub removed_legacy_tree: bool,
    pub quarantined_path: Option<PathBuf>,
}

fn legacy_tree_is_safe(path: &Path) -> io::Result<bool> {
    let metadata = std::fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() {
        return Ok(false);
    }
    if !metadata.is_dir() {
        return Ok(metadata.is_file());
    }
    for entry in std::fs::read_dir(path)? {
        let entry = entry?;
        if !legacy_tree_is_safe(&entry.path())? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn safe_remove_tree_without_following(path: &Path) -> io::Result<()> {
    let metadata = std::fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("refusing to remove symlink {}", path.display()),
        ));
    }
    if metadata.is_dir() {
        for entry in std::fs::read_dir(path)? {
            let entry = entry?;
            safe_remove_tree_without_following(&entry.path())?;
        }
        std::fs::remove_dir(path)
    } else if metadata.is_file() {
        std::fs::remove_file(path)
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("refusing to remove non-regular entry {}", path.display()),
        ))
    }
}

fn quarantine_legacy_tree(
    profile_root: &Path,
    legacy: &Path,
) -> Result<PathBuf, WorkspaceContextError> {
    for _ in 0..16 {
        let quarantine = profile_root.join(format!(
            ".legacy-workspaces-quarantine-{}",
            unique_temp_suffix()
        ));
        match std::fs::rename(legacy, &quarantine) {
            Ok(()) => return Ok(quarantine),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(WorkspaceContextError::LegacyLayout {
                    path: legacy.to_path_buf(),
                    reason: format!("could not quarantine legacy workspace tree: {error}"),
                });
            }
        }
    }
    Err(WorkspaceContextError::LegacyLayout {
        path: legacy.to_path_buf(),
        reason: "could not allocate a unique quarantine path".to_string(),
    })
}

fn read_legacy_floor_file(path: &Path) -> Result<Option<u64>, WorkspaceContextError> {
    read_workspace_id_high_water_file(path)
}

fn migrate_legacy_floor_and_report(
    profile_root: &Path,
    legacy: &Path,
    outcome: &mut LegacyLayoutMigration,
) -> Result<(), WorkspaceContextError> {
    let legacy_floor = legacy.join(WORKSPACE_ID_HIGH_WATER_FILE);
    match read_legacy_floor_file(&legacy_floor)? {
        Some(value) => {
            let destination_floor = read_workspace_id_high_water(profile_root)?;
            let merged = destination_floor.map_or(value, |existing| existing.max(value));
            write_workspace_id_high_water_atomic(profile_root, merged)?;
            std::fs::remove_file(&legacy_floor).map_err(|error| {
                WorkspaceContextError::LegacyLayout {
                    path: legacy_floor.clone(),
                    reason: format!("could not remove migrated legacy floor file: {error}"),
                }
            })?;
            outcome.migrated_floor = true;
        }
        None => {}
    }

    let destination_report = bank_failure_report_path(profile_root);
    let destination_report_exists = match std::fs::symlink_metadata(&destination_report) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.is_file() {
                return Err(WorkspaceContextError::LegacyLayout {
                    path: destination_report,
                    reason: "existing Banking failure report is not a regular file".to_string(),
                });
            }
            true
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(error) => {
            return Err(WorkspaceContextError::LegacyLayout {
                path: destination_report,
                reason: format!("cannot inspect Banking failure report: {error}"),
            });
        }
    };
    for legacy_name in [LEGACY_BANK_FAILURE_REPORT_FILE, BANK_FAILURE_REPORT_FILE] {
        let legacy_report = legacy.join(legacy_name);
        match std::fs::symlink_metadata(&legacy_report) {
            Ok(metadata) => {
                if metadata.file_type().is_symlink() || !metadata.is_file() {
                    return Err(WorkspaceContextError::LegacyLayout {
                        path: legacy_report,
                        reason: "legacy Banking failure report is not a regular file".to_string(),
                    });
                }
                // Read-validate through the no-follow helper before touching it.
                let _ = crate::config::open_private_read_file(&legacy_report).map_err(|error| {
                    WorkspaceContextError::LegacyLayout {
                        path: legacy_report.clone(),
                        reason: format!("cannot read legacy Banking failure report: {error}"),
                    }
                })?;
                if destination_report_exists {
                    std::fs::remove_file(&legacy_report).map_err(|error| {
                        WorkspaceContextError::LegacyLayout {
                            path: legacy_report.clone(),
                            reason: format!("could not remove duplicate legacy report: {error}"),
                        }
                    })?;
                } else {
                    std::fs::rename(&legacy_report, &destination_report).map_err(|error| {
                        WorkspaceContextError::LegacyLayout {
                            path: legacy_report.clone(),
                            reason: format!("could not move legacy Banking report: {error}"),
                        }
                    })?;
                    outcome.migrated_report = true;
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(WorkspaceContextError::LegacyLayout {
                    path: legacy_report,
                    reason: format!("cannot inspect legacy Banking report: {error}"),
                });
            }
        }
    }
    Ok(())
}

/// Migrate the pre-fix `<data_dir>/cache/workspaces` profile layout before
/// `cef::initialize()` or any request context is created. The legacy
/// workspace-id floor and Banking cleanup report are moved into the profile
/// root at their dot-prefixed locations, then the legacy tree is removed
/// safely. Symlinked or irregular legacy content is renamed to a dot-prefixed
/// quarantine directory and reported as an error so every persistent/Banking
/// spawn fails closed while private contexts remain allowed.
pub fn migrate_legacy_workspace_layout(
    profile_root: &Path,
) -> Result<LegacyLayoutMigration, WorkspaceContextError> {
    validate_cache_root(profile_root)?;
    let owned_root = owned_root_for_profile_root(profile_root)?;
    create_private_dir_all_owned(owned_root, profile_root).map_err(|error| {
        WorkspaceContextError::LegacyLayout {
            path: profile_root.to_path_buf(),
            reason: format!("cannot prepare profile root: {error}"),
        }
    })?;

    let legacy = profile_root.join(LEGACY_WORKSPACES_DIR_NAME);
    let metadata = match std::fs::symlink_metadata(&legacy) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(LegacyLayoutMigration::default());
        }
        Err(error) => {
            return Err(WorkspaceContextError::LegacyLayout {
                path: legacy,
                reason: format!("cannot inspect legacy workspace tree: {error}"),
            });
        }
    };

    let mut outcome = LegacyLayoutMigration::default();
    let safe = !metadata.file_type().is_symlink()
        && metadata.is_dir()
        && legacy_tree_is_safe(&legacy).map_err(|error| WorkspaceContextError::LegacyLayout {
            path: legacy.clone(),
            reason: format!("cannot scan legacy workspace tree: {error}"),
        })?;
    if !safe {
        let quarantine = quarantine_legacy_tree(profile_root, &legacy).map_err(|error| {
            WorkspaceContextError::LegacyLayout {
                path: legacy.clone(),
                reason: error.to_string(),
            }
        })?;
        outcome.quarantined_path = Some(quarantine.clone());
        return Err(WorkspaceContextError::LegacyLayout {
            path: legacy,
            reason: format!(
                "legacy workspace tree contained a symlink or irregular entry; quarantined at {}",
                quarantine.display()
            ),
        });
    }

    if let Err(error) = migrate_legacy_floor_and_report(profile_root, &legacy, &mut outcome) {
        let _ = quarantine_legacy_tree(profile_root, &legacy);
        return Err(error);
    }

    let quarantine = quarantine_legacy_tree(profile_root, &legacy)?;
    outcome.quarantined_path = Some(quarantine.clone());
    match safe_remove_tree_without_following(&quarantine) {
        Ok(()) => {
            outcome.removed_legacy_tree = true;
            outcome.quarantined_path = None;
            Ok(outcome)
        }
        Err(error) => {
            let _ = outcome;
            Err(WorkspaceContextError::LegacyLayout {
                path: quarantine.clone(),
                reason: format!(
                    "legacy workspace tree quarantined at {} but could not be removed: {error}",
                    quarantine.display()
                ),
            })
        }
    }
}

fn remove_cache_dir_at(path: &Path) -> Result<(), WorkspaceContextError> {
    if let Some(parent) = path.parent() {
        validate_cache_root(parent)?;
    }
    match std::fs::symlink_metadata(path) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                return Err(WorkspaceContextError::CacheDir {
                    path: path.to_path_buf(),
                    reason: "refusing to remove a symlink or non-directory".to_string(),
                });
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(WorkspaceContextError::CacheDir {
                path: path.to_path_buf(),
                reason: error.to_string(),
            });
        }
    }
    std::fs::remove_dir_all(path).map_err(|error| WorkspaceContextError::CacheDir {
        path: path.to_path_buf(),
        reason: error.to_string(),
    })
}

/// Remove one bucket's cache directory. Refuses symlinks and non-directories
/// so a corrupted cache path can never delete anything else.
pub fn remove_bucket_cache_dir(
    workspace_cache_root: &Path,
    bucket: ContextBucket,
) -> Result<(), WorkspaceContextError> {
    let Some(path) = context_cache_path(workspace_cache_root, bucket)? else {
        return Ok(());
    };
    remove_cache_dir_at(&path)
}

/// Remove a deleted workspace's isolated cache directory. Refuses symlinks and
/// non-directories so a corrupted cache path can never delete anything else.
pub fn remove_context_cache_dir(
    workspace_cache_root: &Path,
    workspace_id: u64,
) -> Result<(), WorkspaceContextError> {
    remove_bucket_cache_dir(workspace_cache_root, ContextBucket::Isolated(workspace_id))
}

/// Remove the Banking workspace's cache directory after CEF has released its
/// context. Refuses symlinks and non-directories so targets are untouched.
pub fn remove_bank_cache_dir(workspace_cache_root: &Path) -> Result<(), WorkspaceContextError> {
    remove_bucket_cache_dir(workspace_cache_root, ContextBucket::Bank)
}

/// Startup purge for stale Banking data left behind by an earlier crash. It
/// removes only `<workspace_cache_root>/bank`, refuses symlinks/non-directories,
/// and reports whether a directory was removed.
pub fn purge_stale_bank_cache(workspace_cache_root: &Path) -> Result<bool, WorkspaceContextError> {
    let Some(path) = context_cache_path(workspace_cache_root, ContextBucket::Bank)? else {
        return Ok(false);
    };
    match std::fs::symlink_metadata(&path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(WorkspaceContextError::CacheDir {
            path,
            reason: error.to_string(),
        }),
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                return Err(WorkspaceContextError::CacheDir {
                    path,
                    reason: "refusing to purge a symlink or non-directory".to_string(),
                });
            }
            std::fs::remove_dir_all(&path).map_err(|error| WorkspaceContextError::CacheDir {
                path,
                reason: error.to_string(),
            })?;
            Ok(true)
        }
    }
}

// ---------------------------------------------------------------------------
// Banking credential lock-down policy
// ---------------------------------------------------------------------------

/// Credential preferences Chromium must expose and accept before a Banking
/// browser may spawn. Missing or failed values refuse the spawn.
pub const BANKING_REQUIRED_CREDENTIAL_PREFERENCES: [&str; 3] = [
    "credentials_enable_service",
    "autofill.profile_enabled",
    "autofill.credit_card_enabled",
];

/// Optional best-effort preferences that are disabled when the CEF version
/// exposes them. Their absence or failure never blocks a Banking spawn.
pub const BANKING_OPTIONAL_CREDENTIAL_PREFERENCES: [&str; 2] = [
    "credentials_enable_autosignin",
    "credentials_enable_passkeys",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CredentialPreferenceStatus {
    Applied,
    Missing,
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CredentialLockdownReport {
    pub required: Vec<(&'static str, CredentialPreferenceStatus)>,
    pub optional: Vec<(&'static str, CredentialPreferenceStatus)>,
}

impl CredentialLockdownReport {
    pub fn ready(&self) -> bool {
        self.required
            .iter()
            .all(|(_, status)| matches!(status, CredentialPreferenceStatus::Applied))
    }

    /// Human-readable failure reason when a required preference could not be
    /// applied. Optional failures are best-effort and never included.
    pub fn error_summary(&self) -> Option<String> {
        if self.ready() {
            return None;
        }
        let failures: Vec<String> = self
            .required
            .iter()
            .filter_map(|(name, status)| match status {
                CredentialPreferenceStatus::Applied => None,
                CredentialPreferenceStatus::Missing => Some(format!("{name} is unavailable")),
                CredentialPreferenceStatus::Failed(error) => {
                    Some(format!("{name} failed: {error}"))
                }
            })
            .collect();
        Some(format!(
            "Banking credential lock-down incomplete: {}",
            failures.join("; ")
        ))
    }
}

/// Minimal preference surface needed by the pure credential lock-down helper.
pub trait CredentialPreferenceSink {
    fn has_preference(&mut self, name: &str) -> bool;
    fn set_bool_preference(&mut self, name: &str, value: bool) -> Result<(), String>;
}

/// Apply the Banking credential lock-down policy through any preference sink.
/// Every required preference must exist and successfully set to false; optional
/// preferences are set to false when present and otherwise ignored.
pub fn apply_banking_credential_lockdown<S: CredentialPreferenceSink>(
    sink: &mut S,
) -> CredentialLockdownReport {
    let mut required = Vec::with_capacity(BANKING_REQUIRED_CREDENTIAL_PREFERENCES.len());
    for name in BANKING_REQUIRED_CREDENTIAL_PREFERENCES {
        let status = if !sink.has_preference(name) {
            CredentialPreferenceStatus::Missing
        } else {
            match sink.set_bool_preference(name, false) {
                Ok(()) => CredentialPreferenceStatus::Applied,
                Err(error) => CredentialPreferenceStatus::Failed(error),
            }
        };
        required.push((name, status));
    }

    let mut optional = Vec::with_capacity(BANKING_OPTIONAL_CREDENTIAL_PREFERENCES.len());
    for name in BANKING_OPTIONAL_CREDENTIAL_PREFERENCES {
        let status = if !sink.has_preference(name) {
            CredentialPreferenceStatus::Missing
        } else {
            match sink.set_bool_preference(name, false) {
                Ok(()) => CredentialPreferenceStatus::Applied,
                Err(error) => CredentialPreferenceStatus::Failed(error),
            }
        };
        if let CredentialPreferenceStatus::Failed(ref error) = status {
            tracing::warn!("Optional Banking credential preference {name} failed: {error}");
        }
        optional.push((name, status));
    }

    CredentialLockdownReport { required, optional }
}

// ---------------------------------------------------------------------------
// Banking cleanup coordinator
// ---------------------------------------------------------------------------

/// Ordered asynchronous cleanup operations for the Banking context. The final
/// local step removes the cache directory only after CEF callbacks complete.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BankClearStep {
    CloseAllConnections,
    ClearHttpCache,
    ClearHttpAuthCredentials,
    ClearCertificateExceptions,
    DeleteCookies,
    FlushStore,
    RemoveCacheDir,
}

impl BankClearStep {
    pub const ALL: [Self; 7] = [
        Self::CloseAllConnections,
        Self::ClearHttpCache,
        Self::ClearHttpAuthCredentials,
        Self::ClearCertificateExceptions,
        Self::DeleteCookies,
        Self::FlushStore,
        Self::RemoveCacheDir,
    ];

    pub fn is_cef_step(self) -> bool {
        !matches!(self, Self::RemoveCacheDir)
    }

    pub fn index(self) -> u8 {
        Self::ALL
            .iter()
            .position(|step| *step == self)
            .map_or(u8::MAX, |index| index as u8)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::CloseAllConnections => "close all connections",
            Self::ClearHttpCache => "clear HTTP cache",
            Self::ClearHttpAuthCredentials => "clear HTTP auth credentials",
            Self::ClearCertificateExceptions => "clear certificate exceptions",
            Self::DeleteCookies => "delete cookies",
            Self::FlushStore => "flush cookie store",
            Self::RemoveCacheDir => "remove Banking cache directory",
        }
    }
}

pub const BANK_CLEAR_RETRY_BASE: Duration = Duration::from_secs(1);
pub const BANK_CLEAR_RETRY_MAX: Duration = Duration::from_secs(30);
pub const BANK_CLEAR_STEP_TIMEOUT: Duration = Duration::from_secs(30);
/// Bounded wait for async Banking cleanup during application shutdown.
pub const BANK_EXIT_CLEANUP_TIMEOUT: Duration = Duration::from_secs(5);

/// Exponential backoff for retried Banking cleanup steps.
pub fn bank_clear_retry_delay(attempt: u32) -> Duration {
    let shift = attempt.saturating_sub(1).min(16);
    let factor = 1u64 << shift;
    let millis = BANK_CLEAR_RETRY_BASE
        .as_millis()
        .saturating_mul(factor as u128)
        .min(BANK_CLEAR_RETRY_MAX.as_millis());
    Duration::from_millis(millis as u64)
}

/// Pure callback-driven cleanup state machine. CEF callbacks arrive
/// asynchronously; each step stays pending until its callback reports success
/// or failure, and failures retry the same step with exponential backoff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BankCleanupCoordinator {
    steps: Vec<BankClearStep>,
    index: usize,
    awaiting_since: Option<Instant>,
    attempts: u32,
    retry_at: Option<Instant>,
    last_error: Option<String>,
}

impl BankCleanupCoordinator {
    /// `include_context_steps` skips the six CEF operations when no banking
    /// context was ever created and only the cache directory needs removal.
    pub fn new(include_context_steps: bool) -> Self {
        let steps = if include_context_steps {
            BankClearStep::ALL.to_vec()
        } else {
            vec![BankClearStep::RemoveCacheDir]
        };
        Self {
            steps,
            index: 0,
            awaiting_since: None,
            attempts: 0,
            retry_at: None,
            last_error: None,
        }
    }

    pub fn steps(&self) -> &[BankClearStep] {
        &self.steps
    }

    pub fn current_index(&self) -> usize {
        self.index
    }

    pub fn current_step(&self) -> Option<BankClearStep> {
        self.steps.get(self.index).copied()
    }

    pub fn is_complete(&self) -> bool {
        self.index >= self.steps.len()
    }

    pub fn is_awaiting(&self) -> bool {
        self.awaiting_since.is_some()
    }

    pub fn attempts(&self) -> u32 {
        self.attempts
    }

    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    pub fn retry_at(&self) -> Option<Instant> {
        self.retry_at
    }

    /// Return the current step when it is due to be scheduled, marking it as
    /// awaiting its asynchronous callback.
    pub fn take_ready_step(&mut self, now: Instant) -> Option<BankClearStep> {
        if self.is_complete() || self.awaiting_since.is_some() {
            return None;
        }
        if self.retry_at.is_some_and(|retry_at| now < retry_at) {
            return None;
        }
        let step = *self.steps.get(self.index)?;
        self.retry_at = None;
        self.awaiting_since = Some(now);
        Some(step)
    }

    /// Record successful completion for the awaited step. Returns true when
    /// every cleanup step has now completed.
    pub fn on_step_success(&mut self, step: BankClearStep, _now: Instant) -> bool {
        if self.is_complete() || self.awaiting_since.is_none() || self.current_step() != Some(step)
        {
            return false;
        }
        self.awaiting_since = None;
        self.index += 1;
        self.attempts = 0;
        self.retry_at = None;
        self.last_error = None;
        self.is_complete()
    }

    /// Record a scheduling error or callback failure for the current step and
    /// schedule a retry. Returns the backoff delay, or `None` for stale results.
    pub fn on_step_failure(
        &mut self,
        step: BankClearStep,
        error: impl Into<String>,
        now: Instant,
    ) -> Option<Duration> {
        if self.is_complete() || self.current_step() != Some(step) {
            return None;
        }
        self.awaiting_since = None;
        self.attempts = self.attempts.saturating_add(1);
        self.last_error = Some(error.into());
        let delay = bank_clear_retry_delay(self.attempts);
        self.retry_at = Some(now + delay);
        Some(delay)
    }

    /// Detect and fail an awaited callback that never arrived.
    pub fn expire_awaiting(
        &mut self,
        now: Instant,
        timeout: Duration,
    ) -> Option<(BankClearStep, Duration, String)> {
        let step = self.current_step()?;
        let since = self.awaiting_since?;
        if now.saturating_duration_since(since) < timeout {
            return None;
        }
        let error = format!("timed out waiting for Banking cleanup to {}", step.label());
        let delay = self.on_step_failure(step, error.clone(), now)?;
        Some((step, delay, error))
    }

    /// Earliest moment the coordinator needs a timer tick.
    pub fn next_deadline(&self) -> Option<Instant> {
        if self.is_complete() {
            return None;
        }
        match (self.awaiting_since, self.retry_at) {
            (Some(since), _) => Some(since + BANK_CLEAR_STEP_TIMEOUT),
            (None, Some(retry_at)) => Some(retry_at),
            _ => None,
        }
    }
}

/// Injected backend used to schedule one Banking cleanup step on the dedicated
/// request context. The production implementation calls CEF on the UI thread;
/// tests substitute a deterministic fake.
pub trait BankClearBackend {
    fn start_step(&mut self, step: BankClearStep, token: u64) -> Result<(), String>;
    /// Drop the request context after CEF callbacks have completed.
    fn release(&mut self);
}

// ---------------------------------------------------------------------------
// Persisted exit-failure report
// ---------------------------------------------------------------------------

const BANK_FAILURE_REPORT_FILE: &str = ".bank-cleanup-failure.txt";
const MAX_BANK_FAILURE_REPORT_BYTES: u64 = 8 * 1024;
const MAX_BANK_FAILURE_REPORT_CHARS: usize = 2048;

pub fn bank_failure_report_path(workspace_cache_root: &Path) -> PathBuf {
    workspace_cache_root.join(BANK_FAILURE_REPORT_FILE)
}

fn sanitize_report_message(message: &str) -> String {
    message
        .chars()
        .map(|ch| {
            if ch.is_control() || crate::events::is_chrome_format_char(ch) {
                ' '
            } else {
                ch
            }
        })
        .take(MAX_BANK_FAILURE_REPORT_CHARS)
        .collect()
}

/// Persist an exit-time Banking cleanup failure for the next launch to report.
/// Parent directories are created privately; the report is opened with
/// no-follow semantics, verified as a regular file, mode 0600 on Unix, and
/// bounded in size.
pub fn persist_bank_failure_report(workspace_cache_root: &Path, message: &str) -> io::Result<()> {
    validate_cache_root(workspace_cache_root)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error.to_string()))?;
    let owned_root = owned_root_for_profile_root(workspace_cache_root)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error.to_string()))?;
    create_private_dir_all_owned(owned_root, workspace_cache_root)?;
    let path = bank_failure_report_path(workspace_cache_root);
    let mut file = crate::config::open_private_truncate_file(&path)?;
    use std::io::Write;
    let bounded = sanitize_report_message(message);
    file.write_all(bounded.as_bytes())?;
    file.sync_all()
}

/// Read and remove a persisted exit-failure report at startup. Returns `None`
/// when no report exists; symlinked, non-file, or oversized reports fail closed.
pub fn take_bank_failure_report(workspace_cache_root: &Path) -> io::Result<Option<String>> {
    let path = bank_failure_report_path(workspace_cache_root);
    let file = match crate::config::open_private_read_file(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let metadata = file.metadata()?;
    if metadata.len() > MAX_BANK_FAILURE_REPORT_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "Banking failure report {} exceeds {} bytes",
                path.display(),
                MAX_BANK_FAILURE_REPORT_BYTES
            ),
        ));
    }
    use std::io::Read;
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(MAX_BANK_FAILURE_REPORT_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_BANK_FAILURE_REPORT_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Banking failure report grew past the byte cap",
        ));
    }
    let message = sanitize_report_message(&String::from_utf8_lossy(&bytes));
    match std::fs::remove_file(&path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    Ok(Some(message))
}

/// Generic get-or-create cache keyed by context bucket. A failed creation is
/// never cached, so the caller can retry on a later spawn and the cache stays
/// empty until a usable context exists.
#[derive(Debug)]
pub struct ContextCache<T> {
    entries: BTreeMap<ContextBucket, T>,
}

impl<T> Default for ContextCache<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> ContextCache<T> {
    pub fn new() -> Self {
        Self {
            entries: BTreeMap::new(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn contains(&self, bucket: ContextBucket) -> bool {
        self.entries.contains_key(&bucket)
    }

    pub fn get(&self, bucket: ContextBucket) -> Option<T>
    where
        T: Clone,
    {
        self.entries.get(&bucket).cloned()
    }

    pub fn get_or_create<F>(
        &mut self,
        bucket: ContextBucket,
        create: F,
    ) -> Result<T, WorkspaceContextError>
    where
        T: Clone,
        F: FnOnce(&ContextBucket) -> Result<T, WorkspaceContextError>,
    {
        if let Some(existing) = self.entries.get(&bucket) {
            return Ok(existing.clone());
        }
        let created = create(&bucket)?;
        self.entries.insert(bucket, created.clone());
        Ok(created)
    }

    pub fn insert(&mut self, bucket: ContextBucket, value: T) -> Option<T> {
        self.entries.insert(bucket, value)
    }

    pub fn remove(&mut self, bucket: ContextBucket) -> Option<T> {
        self.entries.remove(&bucket)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&ContextBucket, &T)> {
        self.entries.iter()
    }
}

#[cfg(test)]
#[path = "workspace_context/tests.rs"]
mod tests;
