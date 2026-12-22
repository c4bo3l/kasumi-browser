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

use crate::config::{create_private_dir_all, BrowserPreferences, Workspace, WorkspaceStorageMode};

/// Logical request-context identity. Every live browser resolves one bucket
/// when it is spawned; live tabs keep that bucket even if preferences change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ContextBucket {
    Shared,
    Isolated(u64),
    Private,
}

impl fmt::Display for ContextBucket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Shared => f.write_str("shared workspace context"),
            Self::Isolated(id) => write!(f, "isolated workspace {id} context"),
            Self::Private => f.write_str("private context"),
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
/// Private workspaces are handled separately by the caller as `Private`.
pub fn bucket_for_workspace(workspace_id: u64, mode: WorkspaceStorageMode) -> ContextBucket {
    match mode {
        WorkspaceStorageMode::Shared => ContextBucket::Shared,
        WorkspaceStorageMode::Isolated => ContextBucket::Isolated(workspace_id),
    }
}

/// Production workspace storage-bucket selection shared by `TabManager` and
/// tests: private spaces always resolve to the ephemeral bucket, other
/// workspaces apply their override or the preferences default.
pub fn resolve_storage_bucket(
    workspace_id: u64,
    is_private: bool,
    override_mode: Option<WorkspaceStorageMode>,
    default_mode: WorkspaceStorageMode,
) -> ContextBucket {
    if is_private {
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
            if workspace_id == 0 || Workspace::is_private_id(workspace_id) {
                return Err(WorkspaceContextError::InvalidWorkspaceId(workspace_id));
            }
            validate_cache_root(workspace_cache_root)?;
            Ok(Some(
                workspace_cache_root.join(format!("workspace-{workspace_id}")),
            ))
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

    create_private_dir_all(&cache_path).map_err(|error| WorkspaceContextError::CacheDir {
        path: cache_path.clone(),
        reason: error.to_string(),
    })?;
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
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&cache_path, std::fs::Permissions::from_mode(0o700)).map_err(
            |error| WorkspaceContextError::CacheDir {
                path: cache_path.clone(),
                reason: format!("cannot tighten leaf permissions to 0700: {error}"),
            },
        )?;
    }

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

/// Pick the next workspace id that is not in `existing_ids` and has no
/// leftover isolated cache directory. Returns `None` if no id can be allocated
/// safely instead of ever reusing another workspace's storage.
pub fn next_available_workspace_id(
    workspace_cache_root: &Path,
    existing_ids: &[u64],
) -> Option<u64> {
    let max_id = existing_ids
        .iter()
        .copied()
        .filter(|id| *id != 0 && !Workspace::is_private_id(*id))
        .max()
        .unwrap_or(Workspace::DEFAULT_ID);
    let mut candidate = max_id.checked_add(1)?;
    for _ in 0..4096 {
        if candidate == 0 || Workspace::is_private_id(candidate) {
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

/// Remove a deleted workspace's isolated cache directory. Refuses symlinks and
/// non-directories so a corrupted cache path can never delete anything else.
pub fn remove_context_cache_dir(
    workspace_cache_root: &Path,
    workspace_id: u64,
) -> Result<(), WorkspaceContextError> {
    let Some(path) =
        context_cache_path(workspace_cache_root, ContextBucket::Isolated(workspace_id))?
    else {
        return Ok(());
    };
    match std::fs::symlink_metadata(&path) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                return Err(WorkspaceContextError::CacheDir {
                    path,
                    reason: "refusing to remove a symlink or non-directory".to_string(),
                });
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(WorkspaceContextError::CacheDir {
                path,
                reason: error.to_string(),
            });
        }
    }
    std::fs::remove_dir_all(&path).map_err(|error| WorkspaceContextError::CacheDir {
        path,
        reason: error.to_string(),
    })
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
