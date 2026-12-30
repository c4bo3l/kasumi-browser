//! Workspace storage policy and request-context lifecycle methods for
//! `TabManager`: Shared/Isolated/private bucket resolution, profile context
//! creation, cache hygiene failure state, private context retirement, and
//! workspace metadata/move/create/delete operations.

use super::*;

impl TabManager {
    /// Record a pre-CEF/startup workspace cache hygiene failure from the shell.
    /// Persistent and Banking spawns fail closed while private stays allowed.
    pub fn record_workspace_cache_hygiene_failure(&mut self, error: String) {
        tracing::error!(
            "Workspace cache hygiene failure blocks persistent and Banking spawns: {error}"
        );
        match self.workspace_cache_hygiene_failure.as_mut() {
            Some(existing) => {
                if !existing.contains(&error) {
                    existing.push_str("; ");
                    existing.push_str(&error);
                }
            }
            None => self.workspace_cache_hygiene_failure = Some(error),
        }
    }

    /// Apply live preference changes. Shared CEF state uses atomics so no CEF
    /// handler ever waits on a UI lock. Workspace storage policy changes affect
    /// only browsers spawned or woken from now on; live tabs keep their current
    /// CEF request context.
    pub fn apply_preferences(&mut self, preferences: &BrowserPreferences) {
        let preferences = preferences.clone().normalized();
        let old_buckets: HashMap<u64, ContextBucket> = self
            .workspaces
            .iter()
            .filter(|workspace| !Self::is_ephemeral_workspace(workspace.id))
            .map(|workspace| {
                (
                    workspace.id,
                    self.context_bucket_for_workspace(workspace.id),
                )
            })
            .collect();
        self.adblock_enabled
            .store(preferences.adblock_enabled, Ordering::Release);
        self.download_preferences.apply(&preferences);
        if let Err(error) = self
            .reputation_worker
            .configure(preferences.web_risk_config())
        {
            tracing::warn!("Could not apply URL reputation preferences: {error}");
        }
        self.idle_timeout = preferences.idle_timeout();
        self.home_url = preferences.home_url().to_string();
        self.workspace_storage_default = preferences.workspace_storage_default;
        let valid_ids: HashSet<u64> = self
            .workspaces
            .iter()
            .filter(|workspace| !Self::is_ephemeral_workspace(workspace.id))
            .map(|workspace| workspace.id)
            .collect();
        self.workspace_storage_overrides = preferences
            .workspace_storage_overrides
            .iter()
            .filter(|(workspace_id, _)| valid_ids.contains(workspace_id))
            .map(|(workspace_id, mode)| (*workspace_id, *mode))
            .collect();
        self.sync_workspace_storage_modes();
        for workspace in &self.workspaces {
            if Self::is_ephemeral_workspace(workspace.id) {
                continue;
            }
            let old = old_buckets.get(&workspace.id).copied();
            let new = self.context_bucket_for_workspace(workspace.id);
            if let (Some(ContextBucket::Isolated(id)), current) = (old, new) {
                if current != ContextBucket::Isolated(id)
                    && !self.pending_workspace_context_cleanups.contains(&id)
                {
                    tracing::info!(
                        "Workspace {id} storage left Isolated; scheduling old cache cleanup"
                    );
                    self.pending_workspace_context_cleanups.push(id);
                }
            }
        }
        self.cleanup_pending_workspace_contexts();
    }

    pub(super) fn sync_workspace_storage_modes(&mut self) {
        for workspace in &mut self.workspaces {
            if Self::is_ephemeral_workspace(workspace.id) {
                workspace.storage_mode = None;
            } else {
                workspace.storage_mode =
                    self.workspace_storage_overrides.get(&workspace.id).copied();
            }
        }
    }

    pub(super) fn context_bucket_for_workspace(&self, workspace_id: u64) -> ContextBucket {
        if Self::is_bank_workspace(workspace_id) {
            return ContextBucket::Bank;
        }
        let is_private = Self::is_private_workspace(workspace_id);
        let override_mode = self
            .workspace_storage_overrides
            .get(&workspace_id)
            .copied()
            .or_else(|| {
                self.workspaces
                    .iter()
                    .find(|workspace| workspace.id == workspace_id)
                    .and_then(|workspace| workspace.storage_mode)
            });
        workspace_context::resolve_storage_bucket(
            workspace_id,
            is_private,
            override_mode,
            self.workspace_storage_default,
        )
    }

    pub(super) fn saved_content_setting_masks(&self) -> Vec<(String, u32, u32)> {
        let mut masks: BTreeMap<String, (u32, u32)> = BTreeMap::new();
        for ((origin, permission), allowed) in &self.saved_site_permissions {
            let bit = MediaAccessPermissions::bits_for_kind(permission);
            if bit == 0 {
                continue;
            }
            let entry = masks.entry(origin.clone()).or_insert((0, 0));
            if *allowed {
                entry.0 |= bit;
            } else {
                entry.1 |= bit;
            }
        }
        masks
            .into_iter()
            .map(|(origin, (allowed, blocked))| (origin, allowed, blocked))
            .collect()
    }

    pub(super) fn apply_content_setting_masks(
        context: &cef::RequestContext,
        masks: &[(String, u32, u32)],
    ) {
        for (origin, allowed, blocked) in masks {
            if *allowed != 0 {
                sync_media_content_settings(Some(context), origin, *allowed, true);
            }
            if *blocked != 0 {
                sync_media_content_settings(Some(context), origin, *blocked, false);
            }
        }
    }

    /// Resolve or lazily create the request context for one bucket. Persistent
    /// buckets get a private 0700 directory under the runtime workspace cache
    /// root; the private bucket is always ephemeral. Any failure returns an
    /// error and leaves the cache empty so a later spawn can retry; callers
    /// must fail closed rather than using CEF's global context.
    pub(crate) fn workspace_cache_hygiene_blocks_bucket(&self, bucket: ContextBucket) -> bool {
        bucket != ContextBucket::Private && self.workspace_cache_hygiene_failure.is_some()
    }

    pub(super) fn resolve_workspace_context(
        &mut self,
        bucket: ContextBucket,
    ) -> Result<cef::RequestContext, workspace_context::WorkspaceContextError> {
        if let Some(error) = self
            .workspace_cache_hygiene_failure
            .as_ref()
            .filter(|_| self.workspace_cache_hygiene_blocks_bucket(bucket))
        {
            return Err(workspace_context::WorkspaceContextError::CreateContext {
                bucket,
                reason: format!(
                    "workspace cache hygiene failed at startup; refusing persistent profile: {error}"
                ),
            });
        }
        if bucket == ContextBucket::Bank {
            return Err(workspace_context::WorkspaceContextError::CreateContext {
                bucket,
                reason: "Banking contexts must use the credential lock-down initialization path"
                    .to_string(),
            });
        }
        if let Some(context) = self.workspace_contexts.get(bucket) {
            return Ok(context);
        }
        let root = self.workspace_cache_root.clone();
        let spec = workspace_context::resolve_context_spec(&root, bucket)?;
        let saved_masks = if matches!(bucket, ContextBucket::Private) {
            Vec::new()
        } else {
            self.saved_content_setting_masks()
        };
        let mut handler = if matches!(bucket, ContextBucket::Private) {
            None
        } else {
            Some(client::create_workspace_request_context_handler(
                saved_masks,
            ))
        };
        self.workspace_contexts.get_or_create(bucket, |_| {
            Self::create_cef_request_context(&spec, handler.as_mut())
        })
    }

    pub(super) fn create_cef_request_context(
        spec: &ContextSpec,
        handler: Option<&mut RequestContextHandler>,
    ) -> Result<cef::RequestContext, workspace_context::WorkspaceContextError> {
        let mut settings = cef::RequestContextSettings::default();
        match spec.cache_path.as_ref() {
            Some(path) => {
                let Some(cache_path) = path.to_str() else {
                    return Err(workspace_context::WorkspaceContextError::CreateContext {
                        bucket: spec.bucket,
                        reason: "cache path is not valid UTF-8".to_string(),
                    });
                };
                settings.cache_path = CefString::from(cache_path);
                settings.persist_session_cookies = if spec.persist_session_cookies { 1 } else { 0 };
            }
            None => {
                settings.cache_path = CefString::from("");
                settings.persist_session_cookies = 0;
            }
        }
        cef::request_context_create_context(Some(&settings), handler).ok_or_else(|| {
            workspace_context::WorkspaceContextError::CreateContext {
                bucket: spec.bucket,
                reason: "request_context_create_context returned null".to_string(),
            }
        })
    }

    /// Reserved incognito and Banking spaces must never touch SQLite. Keeping
    /// the checks in one place avoids accidental persistence when new tab
    /// actions are added.
    pub(super) fn is_private_workspace(workspace_id: u64) -> bool {
        Workspace::is_private_id(workspace_id)
    }

    pub(super) fn is_bank_workspace(workspace_id: u64) -> bool {
        Workspace::is_bank_id(workspace_id)
    }

    pub(super) fn is_ephemeral_workspace(workspace_id: u64) -> bool {
        Self::is_private_workspace(workspace_id) || Self::is_bank_workspace(workspace_id)
    }

    pub(super) fn is_private_tab(&self, tab_id: u64) -> bool {
        self.private_tab_ids.contains(&tab_id)
            || self
                .tabs
                .iter()
                .find(|tab| tab.id == tab_id)
                .is_some_and(|tab| Self::is_private_workspace(tab.workspace_id))
    }

    pub(super) fn is_bank_tab(&self, tab_id: u64) -> bool {
        self.bank_tab_ids.contains(&tab_id)
            || self
                .tabs
                .iter()
                .find(|tab| tab.id == tab_id)
                .is_some_and(|tab| Self::is_bank_workspace(tab.workspace_id))
    }

    pub(super) fn is_ephemeral_tab(&self, tab_id: u64) -> bool {
        self.is_private_tab(tab_id) || self.is_bank_tab(tab_id)
    }

    /// Lazily create CEF's in-memory incognito request context. An empty cache
    /// path puts the browser into Chromium's incognito mode: cookies, HTTP
    /// cache, IndexedDB, localStorage, and service workers stay off disk.
    pub(super) fn private_context(&mut self) -> Option<cef::RequestContext> {
        match self.resolve_workspace_context(ContextBucket::Private) {
            Ok(context) => Some(context),
            Err(error) => {
                tracing::error!("Could not create CEF incognito request context: {error}");
                None
            }
        }
    }

    /// Return the request context actually owned by a live browser, or the
    /// ephemeral private/banking context for their origins. Normal tabs
    /// without a live browser return `None` so downloads and permission syncs
    /// fail closed instead of falling back to CEF's global context.
    pub(super) fn live_request_context_for_tab(&self, tab_id: u64) -> Option<cef::RequestContext> {
        if self.is_private_tab(tab_id) {
            return self.workspace_contexts.get(ContextBucket::Private);
        }
        if self.is_bank_tab(tab_id) {
            return if self.bank_context_ready() {
                self.workspace_contexts.get(ContextBucket::Bank)
            } else {
                None
            };
        }
        self.tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .and_then(|tab| tab.browser.as_ref())
            .and_then(|browser| browser.host())
            .and_then(|host| host.request_context())
    }

    /// Drop the incognito request context only once no private tab or private
    /// download can still issue a request through it. Deferring this until after
    /// event draining keeps a download whose source tab just closed from falling
    /// back to any persistent context.
    pub(super) fn active_private_download_ids(&self) -> Vec<u32> {
        let mut ids: Vec<u32> = self
            .downloads
            .iter()
            .filter(|info| !info.is_finished() && self.is_private_download(info))
            .map(|info| info.id)
            .collect();
        for id in self.parallel_downloads.keys() {
            if self.is_private_download_id(*id) && !ids.contains(id) {
                ids.push(*id);
            }
        }
        ids
    }

    /// Detach a closed private session's request context from future private
    /// tabs. If a private download is still running, the old context remains
    /// reachable only for those download ids; the next Incognito session always
    /// creates a fresh ephemeral context.
    pub(super) fn retire_private_context(&mut self) {
        let active_downloads = self.active_private_download_ids();
        if let Some(context) = self.workspace_contexts.remove(ContextBucket::Private) {
            if !active_downloads.is_empty() {
                for id in active_downloads {
                    self.private_download_contexts
                        .entry(id)
                        .or_insert_with(|| context.clone());
                }
            }
        }
    }

    pub(super) fn private_context_for_download(
        &mut self,
        download_id: u32,
    ) -> Option<cef::RequestContext> {
        if let Some(context) = self.private_download_contexts.get(&download_id) {
            return Some(context.clone());
        }
        self.private_context()
    }

    pub(super) fn forget_download_context(&mut self, download_id: u32) {
        self.private_download_contexts.remove(&download_id);
        self.download_context_buckets.remove(&download_id);
    }

    pub(super) fn cleanup_private_context_if_idle(&mut self) {
        if self.shutting_down
            || self
                .tabs
                .iter()
                .any(|tab| Self::is_private_workspace(tab.workspace_id))
        {
            return;
        }
        self.retire_private_context();
        if self.active_private_download_ids().is_empty() {
            self.private_download_contexts.clear();
            self.private_site_permissions.clear();
        }
    }

    pub(super) fn workspace_context_in_use(&self, workspace_id: u64) -> bool {
        let bucket = ContextBucket::Isolated(workspace_id);
        self.tab_context_buckets
            .values()
            .any(|tracked| *tracked == bucket)
            || self
                .pending_browser_create_info
                .values()
                .any(|create| create.bucket == bucket)
            || self
                .pending_browser_close_buckets
                .values()
                .any(|close_bucket| *close_bucket == bucket)
            || self.downloads.iter().any(|info| {
                !info.is_finished() && self.download_context_buckets.get(&info.id) == Some(&bucket)
            })
            || self
                .parallel_downloads
                .keys()
                .any(|id| self.download_context_buckets.get(id) == Some(&bucket))
    }

    /// Clean up deleted workspaces' isolated contexts and cache directories
    /// only once no live browser, pending create/close, or in-flight download
    /// tied to that bucket can still use them. A workspace id that has been
    /// re-created in Isolated mode keeps its cache; stale tombstones are dropped.
    pub(super) fn cleanup_pending_workspace_contexts(&mut self) {
        if self.pending_workspace_context_cleanups.is_empty() {
            return;
        }
        let pending = std::mem::take(&mut self.pending_workspace_context_cleanups);
        for workspace_id in pending {
            if self
                .workspaces
                .iter()
                .any(|workspace| workspace.id == workspace_id)
                && self.context_bucket_for_workspace(workspace_id)
                    == ContextBucket::Isolated(workspace_id)
            {
                tracing::info!(
                    "Dropping stale workspace cleanup tombstone for re-created isolated workspace {workspace_id}"
                );
                continue;
            }
            if self.workspace_context_in_use(workspace_id) {
                self.pending_workspace_context_cleanups.push(workspace_id);
                continue;
            }
            self.workspace_contexts
                .remove(ContextBucket::Isolated(workspace_id));
            if let Err(error) = workspace_context::remove_context_cache_dir(
                &self.workspace_cache_root,
                workspace_id,
            ) {
                tracing::warn!(
                    "Could not remove isolated cache dir for deleted workspace {workspace_id}: {error}"
                );
                self.pending_workspace_context_cleanups.push(workspace_id);
            }
        }
    }

    pub(super) fn is_private_download(&self, info: &DownloadInfo) -> bool {
        self.private_download_ids.contains(&info.id) || self.is_private_tab(info.tab_id)
    }

    pub(super) fn is_private_download_id(&self, download_id: u32) -> bool {
        self.private_download_ids.contains(&download_id)
            || self
                .downloads
                .iter()
                .any(|info| info.id == download_id && self.is_private_tab(info.tab_id))
    }

    pub(super) fn is_bank_download(&self, info: &DownloadInfo) -> bool {
        self.bank_download_ids.contains(&info.id) || self.is_bank_tab(info.tab_id)
    }

    pub(super) fn is_bank_download_id(&self, download_id: u32) -> bool {
        self.bank_download_ids.contains(&download_id)
            || self
                .downloads
                .iter()
                .any(|info| info.id == download_id && self.is_bank_tab(info.tab_id))
    }

    pub(super) fn is_ephemeral_download(&self, info: &DownloadInfo) -> bool {
        self.is_private_download(info) || self.is_bank_download(info)
    }

    pub(super) fn normal_workspace_fallback(&self) -> u64 {
        if !Self::is_ephemeral_workspace(self.last_normal_workspace_id)
            && self
                .workspaces
                .iter()
                .any(|workspace| workspace.id == self.last_normal_workspace_id)
        {
            return self.last_normal_workspace_id;
        }
        self.workspaces
            .iter()
            .find(|workspace| !Self::is_ephemeral_workspace(workspace.id))
            .map(|workspace| workspace.id)
            .unwrap_or(Workspace::DEFAULT_ID)
    }

    pub(super) fn remember_normal_workspace(&mut self, workspace_id: u64) {
        if !Self::is_ephemeral_workspace(workspace_id) {
            self.last_normal_workspace_id = workspace_id;
        }
    }

    pub(super) fn ensure_private_workspace(&mut self) {
        if !self
            .workspaces
            .iter()
            .any(|workspace| Self::is_private_workspace(workspace.id))
        {
            self.workspaces.push(Workspace::private_workspace());
            self.regroup_tabs();
        }
    }

    /// Remove the ephemeral workspace and CEF request context after the last
    /// private tab closes. Download ids are retained until their CEF callbacks
    /// finish so late updates still bypass SQLite.
    pub(super) fn cleanup_private_workspace_if_empty(&mut self, workspace_id: u64) -> bool {
        if !Self::is_private_workspace(workspace_id)
            || self
                .tabs
                .iter()
                .any(|tab| Self::is_private_workspace(tab.workspace_id))
        {
            return false;
        }
        self.workspaces
            .retain(|workspace| !Self::is_private_workspace(workspace.id));
        // Detach the closed session's context immediately so reopening
        // Incognito always creates a fresh ephemeral context, while active
        // private downloads retain the old context by download id.
        self.retire_private_context();
        self.private_site_permissions.clear();
        if Self::is_private_workspace(self.active_workspace_id) {
            self.active_workspace_id = self.normal_workspace_fallback();
        }
        true
    }

    /// Open the incognito space from a shell shortcut, native menu, or palette.
    /// Pressing it again while incognito is visible opens another private tab,
    /// matching the familiar browser behavior without spawning a second native
    /// window.
    pub fn new_private_window(&mut self) {
        self.ensure_private_workspace();
        if Workspace::is_private_id(self.active_workspace_id) {
            tracing::info!("Opening another tab in the incognito space");
            self.create_tab(None, true);
            return;
        }
        tracing::info!("Opening incognito space with isolated CEF request context");
        self.switch_workspace(Workspace::PRIVATE_ID);
    }

    /// Name of a workspace, falling back to the default if it was removed.
    pub fn workspace_name(&self, workspace_id: u64) -> String {
        self.workspaces
            .iter()
            .find(|workspace| workspace.id == workspace_id)
            .map(|workspace| workspace.name.clone())
            .unwrap_or_else(|| Workspace::DEFAULT_NAME.to_string())
    }

    /// Keep the flat tab vector grouped by workspace and pinned-first inside
    /// each group after a workspace is deleted.
    pub(super) fn regroup_tabs(&mut self) {
        let rank: HashMap<u64, usize> = self
            .workspaces
            .iter()
            .enumerate()
            .map(|(index, workspace)| (workspace.id, index))
            .collect();
        self.tabs.sort_by_key(|tab| {
            (
                rank.get(&tab.workspace_id).copied().unwrap_or(usize::MAX),
                !tab.pinned,
            )
        });
    }

    /// Switch the visible workspace, preserving each workspace's selected tab.
    pub fn switch_workspace(&mut self, workspace_id: u64) {
        if !self
            .workspaces
            .iter()
            .any(|workspace| workspace.id == workspace_id)
        {
            return;
        }
        if self.active_workspace_id == workspace_id {
            if self.active_tab_id.is_some() {
                self.show_active_tab_view();
            }
            return;
        }

        self.active_workspace_id = workspace_id;
        self.remember_normal_workspace(workspace_id);
        let target = self
            .active_tab_by_workspace
            .get(&workspace_id)
            .copied()
            .or_else(|| {
                self.tabs
                    .iter()
                    .find(|tab| tab.workspace_id == workspace_id)
                    .map(|tab| tab.id)
            });

        match target {
            Some(tab_id) => self.focus_tab(tab_id),
            None => {
                self.create_tab(None, true);
            }
        }
    }

    /// Choose the workspace that opens at startup. This does not change which
    /// workspace is visible in the current session.
    pub fn set_default_workspace(&mut self, workspace_id: u64) {
        if Self::is_ephemeral_workspace(workspace_id)
            || !self
                .workspaces
                .iter()
                .any(|workspace| workspace.id == workspace_id)
        {
            return;
        }
        for workspace in &mut self.workspaces {
            workspace.is_default = workspace.id == workspace_id;
        }
        self.sync_session();
    }

    /// Choose a unique workspace name. Names double as bookmark folder names,
    /// so collisions would merge two workspaces' bookmarks in the UI.
    pub(super) fn unique_workspace_name(&self, requested: &str, exclude_id: Option<u64>) -> String {
        let base = Workspace::normalize_name(requested);
        let collides = |candidate: &str| {
            self.workspaces.iter().any(|workspace| {
                Some(workspace.id) != exclude_id && workspace.name.eq_ignore_ascii_case(candidate)
            })
        };
        if !collides(&base) {
            return base;
        }

        let mut suffix = 2_u32;
        loop {
            let suffix_text = suffix.to_string();
            let room = Workspace::MAX_NAME_LEN.saturating_sub(suffix_text.len() + 1);
            let root: String = base.chars().take(room).collect();
            let candidate = format!("{root} {suffix_text}");
            if !collides(&candidate) {
                return candidate;
            }
            suffix += 1;
        }
    }

    /// Create a workspace and make it active.
    pub fn create_workspace(&mut self, name: String, icon: WorkspaceIcon, color: WorkspaceColor) {
        let name = self.unique_workspace_name(&name, None);

        let mut existing_ids: Vec<u64> = self
            .workspaces
            .iter()
            .filter(|workspace| !Self::is_ephemeral_workspace(workspace.id))
            .map(|workspace| workspace.id)
            .collect();
        existing_ids.extend(self.pending_workspace_context_cleanups.iter().copied());
        existing_ids.extend(
            self.recently_closed
                .iter()
                .map(|closed| closed.workspace_id)
                .filter(|id| !Self::is_ephemeral_workspace(*id)),
        );
        existing_ids.extend(
            self.bookmarks
                .iter()
                .map(|bookmark| bookmark.workspace_id)
                .filter(|id| !Self::is_ephemeral_workspace(*id)),
        );
        let Some(id) =
            workspace_context::reserve_next_workspace_id(&self.workspace_cache_root, &existing_ids)
        else {
            tracing::error!(
                "Could not create workspace {name:?}: no unused workspace id available"
            );
            return;
        };
        self.workspaces.push(Workspace {
            id,
            name,
            icon,
            color,
            storage_mode: None,
            is_default: false,
            is_active: false,
        });
        if let Err(error) = workspace_context::ensure_workspace_id_high_water(
            &self.workspace_cache_root,
            id.saturating_add(1),
        ) {
            self.record_workspace_cache_hygiene_failure(format!(
                "Could not persist workspace id floor after creating workspace {id}: {error}"
            ));
        }
        self.switch_workspace(id);
        self.sync_session();
    }

    /// Rename, re-icon, or recolour a workspace. Renaming also updates its
    /// bookmark folder so saved pages stay grouped under the new name.
    pub fn update_workspace(
        &mut self,
        workspace_id: u64,
        name: String,
        icon: WorkspaceIcon,
        color: WorkspaceColor,
    ) {
        if Self::is_ephemeral_workspace(workspace_id) {
            return;
        }
        let name = self.unique_workspace_name(&name, Some(workspace_id));
        let Some(workspace) = self
            .workspaces
            .iter_mut()
            .find(|workspace| workspace.id == workspace_id)
        else {
            return;
        };
        let old_name = workspace.name.clone();
        let name_changed = old_name != name;
        workspace.name = name.clone();
        workspace.icon = icon;
        workspace.color = color;

        if name_changed {
            if let Some(storage) = self.storage.as_ref() {
                storage.rename_bookmark_folder(workspace_id, old_name.clone(), name.clone());
            }
            for bookmark in &mut self.bookmarks {
                if bookmark.workspace_id == workspace_id && bookmark.folder == old_name {
                    bookmark.folder = name.clone();
                }
            }
        }
        self.sync_session();
    }

    /// True when `delete_workspace` will accept the request: the workspace
    /// exists, is not the private space, and another normal workspace remains.
    pub fn can_delete_workspace(&self, workspace_id: u64) -> bool {
        !Self::is_ephemeral_workspace(workspace_id)
            && self
                .workspaces
                .iter()
                .filter(|workspace| !Self::is_ephemeral_workspace(workspace.id))
                .count()
                > 1
            && self
                .workspaces
                .iter()
                .any(|workspace| workspace.id == workspace_id)
    }

    /// Delete a workspace without losing its tabs or bookmarks. Tabs move to
    /// the first remaining workspace; bookmarks move to an archived folder.
    pub fn delete_workspace(&mut self, workspace_id: u64) {
        if !self.can_delete_workspace(workspace_id) {
            return;
        }

        // Never migrate normal tabs into the ephemeral Incognito/Banking spaces.
        let Some(target_id) = self
            .workspaces
            .iter()
            .find(|workspace| {
                workspace.id != workspace_id && !Self::is_ephemeral_workspace(workspace.id)
            })
            .map(|workspace| workspace.id)
        else {
            return;
        };
        let old_bucket = self.context_bucket_for_workspace(workspace_id);
        let old_name = self.workspace_name(workspace_id);
        let archived = Workspace::archived_folder(&old_name);
        let default_was_deleted = self
            .workspaces
            .iter()
            .find(|workspace| workspace.id == workspace_id)
            .is_some_and(|workspace| workspace.is_default);
        let active_was_deleted = self.active_workspace_id == workspace_id;
        let active_tab_in_deleted = self
            .active_tab_id
            .and_then(|id| self.tabs.iter().find(|tab| tab.id == id))
            .is_some_and(|tab| tab.workspace_id == workspace_id);
        let target_bucket = self.context_bucket_for_workspace(target_id);
        let active_tab_id = self.active_tab_id;

        let mut active_tab_url: Option<String> = None;
        let mut rehomed_ids: Vec<u64> = Vec::new();
        for tab in &mut self.tabs {
            if tab.workspace_id != workspace_id {
                continue;
            }
            tab.workspace_id = target_id;
            let destination_differs = self
                .tab_context_buckets
                .get(&tab.id)
                .is_some_and(|bucket| *bucket != target_bucket);
            if !destination_differs {
                continue;
            }
            // Re-home only live browsers whose actual context bucket differs
            // from the destination bucket: close the old browser and let the
            // active tab respawn in the destination context.
            let close_bucket = self.tab_context_buckets.remove(&tab.id);
            rehomed_ids.push(tab.id);
            if let Some(devtools_browser) = tab.devtools.docked_browser.take() {
                let devtools_id = devtools_browser.identifier();
                Self::hide_devtools_browser_view(&devtools_browser);
                Self::close_tracked_browser(&mut self.pending_browser_closes, devtools_browser);
                if let Some(bucket) = close_bucket {
                    self.pending_browser_close_buckets
                        .insert(devtools_id, bucket);
                }
            }
            tab.devtools.reset_closed();
            tab.devtools.pending_create = None;
            if let Some(browser) = tab.browser.take() {
                let browser_id = browser.identifier();
                Self::close_tracked_browser(&mut self.pending_browser_closes, browser);
                if let Some(bucket) = close_bucket {
                    self.pending_browser_close_buckets
                        .insert(browser_id, bucket);
                }
            }
            tab.blocked_requests = 0;
            tab.is_loading = false;
            if Some(tab.id) == active_tab_id {
                tab.state = TabState::Active;
                active_tab_url = Some(tab.url.clone());
            } else {
                tab.state = TabState::Hibernated;
            }
        }
        for tab_id in &rehomed_ids {
            self.invalidate_tab_spawn(*tab_id);
            self.cancel_pending_reputation_for_tab(*tab_id);
            self.interstitial_by_tab.remove(tab_id);
            self.interstitial_return_targets.remove(tab_id);
            self.pending_navigation_returns.remove(tab_id);
            self.pending_chrome_navigations.remove(tab_id);
            self.tab_browser_generations.remove(tab_id);
            self.tab_bridge_tokens.remove(tab_id);
            self.status_event_sequences.remove(tab_id);
            self.discard_media_permissions_for_tab(*tab_id);
            self.release_print_resources_for_tab(*tab_id);
        }
        self.active_tab_by_workspace.remove(&workspace_id);
        if active_tab_in_deleted {
            if let Some(active_id) = self.active_tab_id {
                self.active_tab_by_workspace.insert(target_id, active_id);
            }
        }
        self.workspaces
            .retain(|workspace| workspace.id != workspace_id);
        self.workspace_storage_overrides.remove(&workspace_id);
        if let Err(error) = workspace_context::ensure_workspace_id_high_water(
            &self.workspace_cache_root,
            workspace_id.saturating_add(1),
        ) {
            self.record_workspace_cache_hygiene_failure(format!(
                "Could not persist retired workspace id floor after deleting workspace {workspace_id}: {error}"
            ));
        }
        for closed in &mut self.recently_closed {
            if closed.workspace_id == workspace_id {
                closed.workspace_id = target_id;
            }
        }
        self.regroup_tabs();

        // Defer dropping an isolated context and removing its cache directory
        // while live browsers, pending creates/closes, or bucket-associated
        // downloads can still use it. Shared workspaces never owned an isolated
        // cache, so only isolated buckets schedule cleanup.
        if (old_bucket == ContextBucket::Isolated(workspace_id)
            || workspace_context::isolated_cache_dir_exists(
                &self.workspace_cache_root,
                workspace_id,
            ))
            && !self
                .pending_workspace_context_cleanups
                .contains(&workspace_id)
        {
            self.pending_workspace_context_cleanups.push(workspace_id);
        }
        self.cleanup_pending_workspace_contexts();

        if active_was_deleted {
            self.active_workspace_id = target_id;
            if let Some(url) = active_tab_url {
                if let Some(active_id) = self.active_tab_id {
                    self.queue_browser_spawn(active_id, url, BrowserSpawnMode::ActiveOnly);
                }
            }
            if self.active_tab_id.is_some() {
                self.show_active_tab_view();
            }
        } else if let (Some(url), Some(active_id)) = (active_tab_url, active_tab_id) {
            // The active tab moved even if the visible workspace flag was
            // inconsistent; respawn it in the destination bucket.
            self.queue_browser_spawn(active_id, url, BrowserSpawnMode::ActiveOnly);
        }
        if default_was_deleted {
            // Never leave the browser without a startup workspace.
            for workspace in &mut self.workspaces {
                workspace.is_default = workspace.id == target_id;
            }
        }

        if let Some(storage) = self.storage.as_ref() {
            storage.rename_bookmark_folder(workspace_id, old_name.clone(), archived.clone());
        }
        for bookmark in &mut self.bookmarks {
            if bookmark.workspace_id == workspace_id && bookmark.folder == old_name {
                bookmark.folder = archived.clone();
            }
        }
        self.sync_session();
    }
}

#[cfg(test)]
mod tests;
