#![allow(dead_code)]

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// Default landing page URL
pub const DEFAULT_HOME_URL: &str = "https://www.google.com";

/// Default omnibox search query prefix
pub const DEFAULT_SEARCH_URL_PREFIX: &str = "https://www.google.com/search?q=";

/// Expanded width of the collapsible vertical workspace rail, in logical points.
pub const RAIL_WIDTH_EXPANDED: f32 = 208.0;

/// Width of the favicon-only strip left visible when the rail is collapsed.
pub const RAIL_WIDTH_COLLAPSED: f32 = 44.0;

/// Width of the floating Cmd/Ctrl+K command palette.
pub const COMMAND_PALETTE_WIDTH: f32 = 560.0;

/// Vertical offset of the command palette from the top of the window.
pub const COMMAND_PALETTE_TOP_OFFSET: f32 = 72.0;

/// Maximum number of recent history rows mirrored into native chrome. Keeping
/// the snapshot bounded preserves the low-RAM shell goal while still covering
/// the history manager and import results.
pub const HISTORY_LOAD_LIMIT: usize = 2000;

/// Number of history rows the native manager lays out at once. Egui's scroll
/// area still visits every row it is given, so paging keeps large snapshots
/// from doing thousands of widget allocations on every animation frame.
pub const HISTORY_VISIBLE_PAGE_SIZE: usize = 100;

/// Height of the native top HUD above the CEF page, in logical points.
pub const TOP_HUD_HEIGHT: f32 = 44.0;

/// Height of the docked DevTools header strip inside the bottom panel.
pub const DEVTOOLS_HEADER_HEIGHT: f32 = 32.0;

/// Default total height of the docked DevTools panel, including its header.
pub const DEVTOOLS_DEFAULT_HEIGHT: f32 = 320.0;

/// Minimum total height of the docked DevTools panel, including its header.
pub const DEVTOOLS_MIN_HEIGHT: f32 = 140.0;

/// SQLite key under which the full preferences JSON document is stored.
pub const PREFERENCES_DB_KEY: &str = "browser_preferences";

/// Upper bounds for optional user-supplied URL-reputation lookup settings.
/// Secrets are trimmed, bounded, NUL/control/whitespace-free, and never logged.
pub const MAX_WEB_RISK_API_KEY_LEN: usize = 512;
pub const MAX_WEB_RISK_PROXY_LEN: usize = 2048;

/// Non-empty API key validation without logging or revealing the value.
pub fn web_risk_api_key_is_valid(raw: &str) -> bool {
    let trimmed = raw.trim();
    !trimmed.is_empty()
        && trimmed.len() <= MAX_WEB_RISK_API_KEY_LEN
        && !trimmed
            .chars()
            .any(|ch| ch == '\0' || ch.is_control() || ch.is_whitespace())
}

/// Non-empty proxy validation without logging or mutating the input. Only
/// absolute http/https URLs with a host and no whitespace/control characters
/// are accepted.
pub fn web_risk_proxy_is_valid(raw: &str) -> bool {
    let trimmed = raw.trim();
    trimmed.len() <= MAX_WEB_RISK_PROXY_LEN
        && !trimmed.is_empty()
        && !trimmed
            .chars()
            .any(|ch| ch == '\0' || ch.is_control() || ch.is_whitespace())
        && url::Url::parse(trimmed).ok().is_some_and(|parsed| {
            matches!(parsed.scheme(), "http" | "https") && parsed.host().is_some()
        })
}

/// Normalize an optional user-supplied Safe Browsing/Web Risk API key. Empty
/// or malformed values become an empty string (which still allows a proxy
/// endpoint with no key). Secrets are never logged here.
pub fn normalize_web_risk_api_key(raw: &str) -> String {
    let trimmed = raw.trim();
    if !web_risk_api_key_is_valid(trimmed) {
        return String::new();
    }
    trimmed.to_string()
}

/// Normalize an optional proxy/Safe Browsing endpoint. Invalid values are
/// ignored (empty) with a non-secret warning; only absolute http/https URLs
/// with a host are accepted.
pub fn normalize_web_risk_proxy(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if !web_risk_proxy_is_valid(trimmed) {
        tracing::warn!(
            "Ignoring invalid Web Risk proxy configuration; enter an absolute http/https URL"
        );
        return String::new();
    }
    trimmed.to_string()
}

/// Range accepted by the hibernation timeout setting.
pub const MIN_IDLE_TIMEOUT_MINUTES: u32 = 1;
pub const MAX_IDLE_TIMEOUT_MINUTES: u32 = 60;

/// Search provider used for omnibox text that is not a URL or domain.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SearchEngine {
    DuckDuckGo,
    Google,
    Bing,
}

impl SearchEngine {
    pub const ALL: [Self; 3] = [Self::DuckDuckGo, Self::Google, Self::Bing];

    pub fn label(self) -> &'static str {
        match self {
            Self::DuckDuckGo => "DuckDuckGo",
            Self::Google => "Google",
            Self::Bing => "Bing",
        }
    }

    pub fn search_url_prefix(self) -> &'static str {
        match self {
            Self::DuckDuckGo => "https://duckduckgo.com/?q=",
            Self::Google => DEFAULT_SEARCH_URL_PREFIX,
            Self::Bing => "https://www.bing.com/search?q=",
        }
    }

    /// Landing page used by a fresh tab. It follows the selected provider so
    /// changing the default search engine changes both search and new tabs.
    pub fn home_url(self) -> &'static str {
        match self {
            Self::DuckDuckGo => "https://duckduckgo.com",
            Self::Google => DEFAULT_HOME_URL,
            Self::Bing => "https://www.bing.com",
        }
    }
}

impl Default for SearchEngine {
    fn default() -> Self {
        Self::Google
    }
}

/// Material Symbols icon chosen by the user for a workspace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceIcon {
    Work,
    Code,
    School,
    Rocket,
    Palette,
    Music,
    Book,
    Public,
}

impl WorkspaceIcon {
    pub const ALL: [Self; 8] = [
        Self::Work,
        Self::Code,
        Self::School,
        Self::Rocket,
        Self::Palette,
        Self::Music,
        Self::Book,
        Self::Public,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Work => "Work",
            Self::Code => "Code",
            Self::School => "Study",
            Self::Rocket => "Launch",
            Self::Palette => "Design",
            Self::Music => "Music",
            Self::Book => "Reading",
            Self::Public => "Web",
        }
    }

    pub fn storage_key(self) -> &'static str {
        match self {
            Self::Work => "work",
            Self::Code => "code",
            Self::School => "school",
            Self::Rocket => "rocket",
            Self::Palette => "palette",
            Self::Music => "music",
            Self::Book => "book",
            Self::Public => "public",
        }
    }

    pub fn from_storage_key(key: &str) -> Self {
        Self::ALL
            .into_iter()
            .find(|icon| icon.storage_key() == key)
            .unwrap_or_default()
    }
}

impl Default for WorkspaceIcon {
    fn default() -> Self {
        Self::Work
    }
}

/// Accent colour chosen by the user for a workspace. It tints the native
/// chrome only; page content keeps Chromium's own colours.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceColor {
    Blue,
    Purple,
    Green,
    Orange,
    Red,
    Teal,
    Pink,
    Slate,
}

impl WorkspaceColor {
    pub const ALL: [Self; 8] = [
        Self::Blue,
        Self::Purple,
        Self::Green,
        Self::Orange,
        Self::Red,
        Self::Teal,
        Self::Pink,
        Self::Slate,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Blue => "Blue",
            Self::Purple => "Purple",
            Self::Green => "Green",
            Self::Orange => "Orange",
            Self::Red => "Red",
            Self::Teal => "Teal",
            Self::Pink => "Pink",
            Self::Slate => "Slate",
        }
    }

    pub fn storage_key(self) -> &'static str {
        match self {
            Self::Blue => "blue",
            Self::Purple => "purple",
            Self::Green => "green",
            Self::Orange => "orange",
            Self::Red => "red",
            Self::Teal => "teal",
            Self::Pink => "pink",
            Self::Slate => "slate",
        }
    }

    pub fn rgb(self) -> (u8, u8, u8) {
        match self {
            Self::Blue => (96, 165, 250),
            Self::Purple => (167, 139, 250),
            Self::Green => (74, 222, 128),
            Self::Orange => (251, 146, 60),
            Self::Red => (248, 113, 113),
            Self::Teal => (45, 212, 191),
            Self::Pink => (244, 114, 182),
            Self::Slate => (148, 163, 184),
        }
    }

    pub fn from_storage_key(key: &str) -> Self {
        Self::ALL
            .into_iter()
            .find(|color| color.storage_key() == key)
            .unwrap_or_default()
    }
}

impl Default for WorkspaceColor {
    fn default() -> Self {
        Self::Blue
    }
}

/// Storage policy for normal workspaces. Shared workspaces reuse one
/// persistent CEF request context; Isolated workspaces each get their own
/// persistent request context and cache directory. Private spaces are always
/// ephemeral regardless of this preference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceStorageMode {
    Shared,
    Isolated,
}

impl WorkspaceStorageMode {
    pub const ALL: [Self; 2] = [Self::Shared, Self::Isolated];

    pub fn label(self) -> &'static str {
        match self {
            Self::Shared => "Shared",
            Self::Isolated => "Isolated",
        }
    }

    pub fn storage_key(self) -> &'static str {
        match self {
            Self::Shared => "shared",
            Self::Isolated => "isolated",
        }
    }

    pub fn from_storage_key(key: &str) -> Self {
        match key {
            "isolated" => Self::Isolated,
            _ => Self::Shared,
        }
    }
}

impl Default for WorkspaceStorageMode {
    fn default() -> Self {
        Self::Shared
    }
}

/// A native workspace. Workspaces own their tab lists, pinned tabs, and a
/// bookmark folder named after the workspace. Bookmarks stay globally visible
/// so a page saved in one workspace can be opened from another.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Workspace {
    pub id: u64,
    pub name: String,
    pub icon: WorkspaceIcon,
    pub color: WorkspaceColor,
    /// Per-workspace storage override. `None` follows the settings default.
    /// The durable copy lives in `BrowserPreferences.workspace_storage_overrides`;
    /// this field is synchronized on startup and preference updates.
    pub storage_mode: Option<WorkspaceStorageMode>,
    /// Fallback workspace when no last-active workspace is available, and the
    /// choice offered to new windows. `is_active` follows the workspace open at
    /// shutdown and wins on startup.
    pub is_default: bool,
    pub is_active: bool,
}

impl Workspace {
    pub const DEFAULT_ID: u64 = 1;
    pub const DEFAULT_NAME: &'static str = "Personal";
    pub const MAX_NAME_LEN: usize = 32;

    /// Reserved id for the ephemeral incognito workspace. It is deliberately
    /// outside the range used by persisted workspaces and is never written to
    /// SQLite.
    pub const PRIVATE_ID: u64 = u64::MAX;
    pub const PRIVATE_NAME: &'static str = "Incognito";

    /// Reserved id for the built-in Banking workspace. Like Incognito it is
    /// never persisted, but it owns a dedicated on-disk isolated request
    /// context that is cleared when the workspace closes or Kasumi exits.
    pub const BANK_ID: u64 = u64::MAX - 1;
    pub const BANK_NAME: &'static str = "Banking";

    pub fn default_workspace() -> Self {
        Self {
            id: Self::DEFAULT_ID,
            name: Self::DEFAULT_NAME.to_string(),
            icon: WorkspaceIcon::Work,
            color: WorkspaceColor::Blue,
            storage_mode: None,
            is_default: true,
            is_active: true,
        }
    }

    /// Ephemeral workspace used by incognito tabs. It shares the native rail
    /// with regular workspaces but never participates in session persistence.
    pub fn private_workspace() -> Self {
        Self {
            id: Self::PRIVATE_ID,
            name: Self::PRIVATE_NAME.to_string(),
            icon: WorkspaceIcon::Public,
            color: WorkspaceColor::Slate,
            storage_mode: None,
            is_default: false,
            is_active: false,
        }
    }

    /// True for the reserved incognito workspace id.
    pub fn is_private_id(id: u64) -> bool {
        id == Self::PRIVATE_ID
    }

    /// Reserved built-in Banking workspace. It is not a storage-mode option
    /// for normal workspaces; it is a distinct ephemeral workspace type that
    /// owns its own on-disk isolated context and always clears on close/exit.
    pub fn bank_workspace() -> Self {
        Self {
            id: Self::BANK_ID,
            name: Self::BANK_NAME.to_string(),
            icon: WorkspaceIcon::Work,
            color: WorkspaceColor::Green,
            storage_mode: None,
            is_default: false,
            is_active: false,
        }
    }

    /// True for the reserved Banking workspace id.
    pub fn is_bank_id(id: u64) -> bool {
        id == Self::BANK_ID
    }

    /// True for any built-in workspace that is never persisted and never
    /// listed as an editable normal workspace.
    pub fn is_reserved_ephemeral_id(id: u64) -> bool {
        Self::is_private_id(id) || Self::is_bank_id(id)
    }

    /// Resolve this workspace's storage mode against the settings default.
    /// Private workspaces ignore both and are always handled as ephemeral by
    /// the request-context resolver; Banking is always forced to isolation and
    /// cleared after use regardless of preferences.
    pub fn effective_storage_mode(&self, default: WorkspaceStorageMode) -> WorkspaceStorageMode {
        if Self::is_reserved_ephemeral_id(self.id) {
            return WorkspaceStorageMode::Isolated;
        }
        self.storage_mode.unwrap_or(default)
    }

    /// Trim and clamp names coming from the UI or persisted storage.
    pub fn normalize_name(name: &str) -> String {
        let trimmed = name.trim();
        let mut normalized = String::with_capacity(trimmed.len().min(Self::MAX_NAME_LEN));
        for (index, ch) in trimmed.chars().enumerate() {
            if index >= Self::MAX_NAME_LEN {
                break;
            }
            normalized.push(ch);
        }
        if normalized.is_empty() {
            Self::DEFAULT_NAME.to_string()
        } else {
            normalized
        }
    }

    pub fn archived_folder(name: &str) -> String {
        format!("Archived {name}")
    }
}

/// Which workspace Kasumi opens when the browser launches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceStartupBehavior {
    /// Reopen the space that was active when the last session closed.
    LastActive,
    /// Always open the space marked as default in Settings.
    DefaultWorkspace,
}

impl Default for WorkspaceStartupBehavior {
    fn default() -> Self {
        Self::LastActive
    }
}

impl WorkspaceStartupBehavior {
    pub const ALL: [Self; 2] = [Self::LastActive, Self::DefaultWorkspace];

    pub fn label(self) -> &'static str {
        match self {
            Self::LastActive => "Last used space",
            Self::DefaultWorkspace => "Default space",
        }
    }
}

/// User-configurable browser preferences. The whole document is persisted as
/// JSON by the background SQLite worker so adding a field never requires a
/// schema migration or writes from a CEF callback.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BrowserPreferences {
    pub rail_expanded: bool,
    pub adblock_enabled: bool,
    pub idle_timeout_minutes: u32,
    pub search_engine: SearchEngine,
    /// Workspace selected when the browser launches.
    pub workspace_startup: WorkspaceStartupBehavior,
    /// Storage policy for workspaces without an explicit override.
    pub workspace_storage_default: WorkspaceStorageMode,
    /// Per-workspace storage overrides keyed by workspace id. Persisted inside
    /// the existing preferences JSON document; private ids are rejected.
    pub workspace_storage_overrides: BTreeMap<u64, WorkspaceStorageMode>,
    /// Custom download directory. Empty means the OS default Downloads folder.
    pub download_directory: String,
    /// Show the native save dialog for each download instead of auto-saving.
    pub ask_where_to_save: bool,
    /// Optional user-supplied Safe Browsing/Web Risk API key for hashed-prefix
    /// URL reputation lookups. Empty by default; no shared key is embedded.
    pub web_risk_api_key: String,
    /// Optional absolute http/https proxy/endpoint replacing the default Web
    /// Risk `hashes:search` endpoint. Empty means the default endpoint.
    pub web_risk_proxy: String,
}

impl std::fmt::Debug for BrowserPreferences {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BrowserPreferences")
            .field("rail_expanded", &self.rail_expanded)
            .field("adblock_enabled", &self.adblock_enabled)
            .field("idle_timeout_minutes", &self.idle_timeout_minutes)
            .field("search_engine", &self.search_engine)
            .field("workspace_startup", &self.workspace_startup)
            .field("workspace_storage_default", &self.workspace_storage_default)
            .field(
                "workspace_storage_overrides",
                &self.workspace_storage_overrides,
            )
            .field("download_directory", &self.download_directory)
            .field("ask_where_to_save", &self.ask_where_to_save)
            .field(
                "web_risk_api_key",
                &if self.web_risk_api_key.is_empty() {
                    "<empty>"
                } else {
                    "<redacted>"
                },
            )
            .field(
                "web_risk_proxy",
                &if self.web_risk_proxy.is_empty() {
                    "<empty>"
                } else {
                    "<configured>"
                },
            )
            .finish()
    }
}

impl Default for BrowserPreferences {
    fn default() -> Self {
        Self {
            rail_expanded: true,
            adblock_enabled: true,
            idle_timeout_minutes: 10,
            search_engine: SearchEngine::default(),
            workspace_startup: WorkspaceStartupBehavior::default(),
            workspace_storage_default: WorkspaceStorageMode::default(),
            workspace_storage_overrides: BTreeMap::new(),
            download_directory: String::new(),
            ask_where_to_save: false,
            web_risk_api_key: String::new(),
            web_risk_proxy: String::new(),
        }
    }
}

impl BrowserPreferences {
    /// Clamp values that could have been edited outside the Settings UI.
    pub fn normalized(mut self) -> Self {
        self.idle_timeout_minutes = normalize_idle_timeout_minutes(self.idle_timeout_minutes);
        // The reserved incognito and banking ids are never configurable through
        // normal workspace storage overrides; such values can never affect a
        // context and must not survive persistence.
        self.workspace_storage_overrides
            .remove(&Workspace::PRIVATE_ID);
        self.workspace_storage_overrides.remove(&Workspace::BANK_ID);
        // Only an absolute, NUL-free, bounded directory path may be persisted
        // as the download/export destination. Relative values would otherwise
        // resolve against the process working directory (for example a literal
        // `~/Downloads` typed into Settings).
        let trimmed = self.download_directory.trim();
        let valid_directory = !trimmed.is_empty()
            && trimmed.len() <= 4096
            && !trimmed.contains('\0')
            && std::path::Path::new(trimmed).is_absolute();
        self.download_directory = if valid_directory {
            trimmed.to_string()
        } else {
            String::new()
        };
        self.web_risk_api_key = normalize_web_risk_api_key(&self.web_risk_api_key);
        self.web_risk_proxy = normalize_web_risk_proxy(&self.web_risk_proxy);
        let reputation = crate::browser::reputation::WebRiskConfig {
            api_key: std::mem::take(&mut self.web_risk_api_key),
            proxy: std::mem::take(&mut self.web_risk_proxy),
        }
        .normalized();
        self.web_risk_api_key = reputation.api_key;
        self.web_risk_proxy = reputation.proxy;
        self
    }

    /// Convert URL-reputation settings into the worker's configuration without
    /// logging secret values. The API key is redacted by `Debug`.
    pub fn web_risk_config(&self) -> crate::browser::reputation::WebRiskConfig {
        crate::browser::reputation::WebRiskConfig::from_preferences(self)
    }

    pub fn idle_timeout(&self) -> Duration {
        Duration::from_secs(self.idle_timeout_minutes as u64 * 60)
    }

    pub fn search_url_prefix(&self) -> &'static str {
        self.search_engine.search_url_prefix()
    }

    pub fn home_url(&self) -> &'static str {
        self.search_engine.home_url()
    }

    /// Effective storage mode for a workspace with an optional override.
    pub fn effective_workspace_storage_mode(
        &self,
        workspace_override: Option<WorkspaceStorageMode>,
    ) -> WorkspaceStorageMode {
        workspace_override.unwrap_or(self.workspace_storage_default)
    }

    /// Resolve the folder downloads should be written into. The explicit
    /// preference wins; otherwise use the platform's standard Downloads
    /// location, falling back to a `Downloads` folder under the home directory.
    pub fn download_directory(&self) -> std::path::PathBuf {
        let trimmed = self.download_directory.trim();
        if !trimmed.is_empty()
            && !trimmed.contains('\0')
            && std::path::Path::new(trimmed).is_absolute()
        {
            return std::path::PathBuf::from(trimmed);
        }
        default_download_directory()
    }

    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(self)
    }

    pub fn from_json(json: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(json).map(Self::normalized)
    }
}

fn validate_directory_path_syntax(path: &Path) -> io::Result<()> {
    if path.as_os_str().is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "refusing to create an empty directory path",
        ));
    }
    if path.to_string_lossy().contains('\0') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "refusing a directory path containing a NUL byte",
        ));
    }
    Ok(())
}

/// Validate that `target` stays inside the application-owned `owned_root`
/// directory chain and that no existing component from `owned_root` down to
/// `target` (inclusive) is a symlink or non-directory. Legitimate OS parents
/// above `owned_root` (for example `/tmp` or `/var` on macOS) are deliberately
/// not inspected here.
pub fn validate_owned_chain(owned_root: &Path, target: &Path) -> io::Result<()> {
    validate_directory_path_syntax(owned_root)?;
    validate_directory_path_syntax(target)?;
    if !owned_root.is_absolute() || !target.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "owned directory paths must be absolute",
        ));
    }
    let relative = target.strip_prefix(owned_root).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "{} is not inside owned root {}",
                target.display(),
                owned_root.display()
            ),
        )
    })?;

    let check = |path: &Path| -> io::Result<()> {
        match std::fs::symlink_metadata(path) {
            Ok(metadata) if metadata.file_type().is_symlink() => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("symlinked owned directory component {}", path.display()),
            )),
            Ok(metadata) if !metadata.is_dir() => Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("{} exists and is not a directory", path.display()),
            )),
            Ok(_) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    };

    check(owned_root)?;
    let mut current = owned_root.to_path_buf();
    for component in relative.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::Normal(part) => {
                current.push(part);
                check(&current)?;
            }
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("ambiguous owned directory path {}", target.display()),
                ));
            }
        }
    }
    Ok(())
}

/// Create `target` below `owned_root` while validating the whole owned chain
/// before and after creation. Use this for workspace/cache paths where every
/// component from the owned root must be a real directory.
pub fn create_private_dir_all_owned(owned_root: &Path, target: &Path) -> io::Result<()> {
    validate_owned_chain(owned_root, target)?;
    create_private_dir_all(target)?;
    validate_owned_chain(owned_root, target)
}

/// Create a directory tree, applying private `0700` permissions only to the
/// directory components this call actually creates. Existing components are
/// never chmodded: a path may legitimately sit under a shared parent such as
/// `/tmp`, and tightening that parent would break the rest of the system.
///
/// The final path component must never be a symlink. Pre-existing OS parent
/// symlinks that resolve to directories (for example `/tmp` on macOS) are
/// permitted for general callers; callers that own a root chain must use
/// [`create_private_dir_all_owned`] / [`validate_owned_chain`] instead.
pub fn create_private_dir_all(path: &Path) -> io::Result<()> {
    validate_directory_path_syntax(path)?;
    match std::fs::symlink_metadata(path) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("refusing symlinked directory path {}", path.display()),
                ));
            }
            if !metadata.is_dir() {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("{} exists and is not a directory", path.display()),
                ));
            }
            return Ok(());
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }

    let mut missing = Vec::new();
    let mut current = path.to_path_buf();
    loop {
        match std::fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                // Permit a pre-existing OS parent symlink only when it resolves
                // to a directory; owned-root callers validate their own chain.
                match std::fs::metadata(&current) {
                    Ok(target) if target.is_dir() => break,
                    Ok(_) => {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidInput,
                            format!(
                                "refusing symlinked directory ancestor {} that is not a directory",
                                current.display()
                            ),
                        ));
                    }
                    Err(error) => return Err(error),
                }
            }
            Ok(metadata) if metadata.is_dir() => break,
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("{} exists and is not a directory", current.display()),
                ));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                missing.push(current.clone());
                match current.parent() {
                    Some(parent) if !parent.as_os_str().is_empty() => {
                        current = parent.to_path_buf();
                    }
                    _ => break,
                }
            }
            Err(error) => return Err(error),
        }
    }

    for directory in missing.into_iter().rev() {
        #[cfg(unix)]
        let builder = {
            let mut builder = std::fs::DirBuilder::new();
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
            builder
        };
        #[cfg(not(unix))]
        let builder = std::fs::DirBuilder::new();
        match builder.create(&directory) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                let is_real_directory = std::fs::symlink_metadata(&directory)
                    .map(|metadata| metadata.is_dir() && !metadata.file_type().is_symlink())
                    .unwrap_or(false);
                if !is_real_directory {
                    return Err(error);
                }
            }
            Err(error) => return Err(error),
        }
        restrict_private_directory(&directory)?;
    }
    if let Ok(metadata) = std::fs::symlink_metadata(path) {
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{} is not a real directory", path.display()),
            ));
        }
    }
    Ok(())
}

/// Enforce owner-only access on a private directory (0700 on Unix; a protected
/// owner/SYSTEM/Administrators DACL on Windows). Existing directories are
/// tightened too, so an externally-created permissive cache leaf cannot keep
/// broad access.
pub fn restrict_private_directory(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
    }
    #[cfg(windows)]
    {
        apply_windows_owner_only_dacl(path)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = path;
        Ok(())
    }
}

#[cfg(windows)]
fn apply_windows_owner_only_dacl(path: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{LocalFree, ERROR_SUCCESS};
    use windows_sys::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SetNamedSecurityInfoW, SE_FILE_OBJECT,
    };
    use windows_sys::Win32::Security::{
        GetSecurityDescriptorDacl, ACL, DACL_SECURITY_INFORMATION,
        PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR,
    };

    // Owner Rights (OW) gets full access, with SYSTEM and Administrators for
    // service/backup compatibility. The DACL is protected from inherited ACEs.
    let sddl: Vec<u16> = "D:P(A;;FA;;;OW)(A;;FA;;;SY)(A;;FA;;;BA)"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    let ok = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            1,
            &mut descriptor,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 || descriptor.is_null() {
        return Err(io::Error::last_os_error());
    }
    let mut present = 0;
    let mut dacl: *mut ACL = std::ptr::null_mut();
    let mut defaulted = 0;
    let got_dacl =
        unsafe { GetSecurityDescriptorDacl(descriptor, &mut present, &mut dacl, &mut defaulted) };
    if got_dacl == 0 || present == 0 {
        unsafe {
            LocalFree(descriptor as _);
        }
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "could not extract owner-only DACL",
        ));
    }
    let mut wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let result = unsafe {
        SetNamedSecurityInfoW(
            wide.as_mut_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            dacl,
            std::ptr::null(),
        )
    };
    unsafe {
        LocalFree(descriptor as _);
    }
    if result != ERROR_SUCCESS {
        Err(io::Error::from_raw_os_error(result as i32))
    } else {
        Ok(())
    }
}

#[cfg(target_os = "macos")]
const O_NOFOLLOW_FLAG: i32 = 0x0100;
#[cfg(target_os = "linux")]
const O_NOFOLLOW_FLAG: i32 = 0x20000;
#[cfg(windows)]
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;

fn reject_symlink_or_non_file(path: &Path) -> io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.is_file() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("refusing non-regular file path {}", path.display()),
                ));
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    Ok(())
}

fn verify_opened_regular_file(file: &std::fs::File, path: &Path) -> io::Result<()> {
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} is not a regular file", path.display()),
        ));
    }
    Ok(())
}

/// Open a private file for reading without following a final-component symlink.
pub fn open_private_read_file(path: &Path) -> io::Result<std::fs::File> {
    reject_symlink_or_non_file(path)?;
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(O_NOFOLLOW_FLAG);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(path)?;
    verify_opened_regular_file(&file, path)?;
    Ok(file)
}

/// Open a private file for append without following a final-component symlink.
pub fn open_private_append_file(path: &Path) -> io::Result<std::fs::File> {
    reject_symlink_or_non_file(path)?;
    let mut options = std::fs::OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
        options.custom_flags(O_NOFOLLOW_FLAG);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(path)?;
    verify_opened_regular_file(&file, path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(file)
}

/// Open a private file for truncated writing without following a symlink.
pub fn open_private_truncate_file(path: &Path) -> io::Result<std::fs::File> {
    reject_symlink_or_non_file(path)?;
    let mut options = std::fs::OpenOptions::new();
    options.create(true).truncate(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
        options.custom_flags(O_NOFOLLOW_FLAG);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(path)?;
    verify_opened_regular_file(&file, path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(file)
}

static PRIVATE_TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn random_temp_nonce() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    hasher.write_u128(nanos);
    hasher.write_u32(std::process::id());
    hasher.write_u64(PRIVATE_TEMP_COUNTER.fetch_add(1, Ordering::Relaxed));
    hasher.finish()
}

/// Atomically create one new directory with private permissions. Fails if the
/// path already exists (including a dangling or live symlink).
fn create_private_dir_exclusive(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    let builder = {
        let mut builder = std::fs::DirBuilder::new();
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
        builder
    };
    #[cfg(not(unix))]
    let builder = std::fs::DirBuilder::new();
    builder.create(path)?;
    let metadata = std::fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        let _ = std::fs::remove_dir(path);
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "private temp path is not a real directory",
        ));
    }
    Ok(())
}

/// Create a uniquely named private (`0700`) directory below `base`. Refuses to
/// reuse pre-existing or symlinked paths; each retry gets a fresh random name.
pub fn create_private_temp_dir_in(base: &Path, prefix: &str) -> io::Result<PathBuf> {
    for _ in 0..64 {
        let nonce = random_temp_nonce();
        let candidate = base.join(format!("{prefix}-{}-{nonce:016x}", std::process::id()));
        match create_private_dir_exclusive(&candidate) {
            Ok(()) => return Ok(candidate),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not create a unique private temporary directory",
    ))
}

/// Create a unique private temporary directory below the platform temp dir.
pub fn create_private_temp_dir(prefix: &str) -> io::Result<PathBuf> {
    create_private_temp_dir_in(&std::env::temp_dir(), prefix)
}

fn valid_absolute_directory(value: Option<&str>) -> Option<PathBuf> {
    let trimmed = value?.trim();
    if trimmed.is_empty()
        || trimmed.len() > 4096
        || trimmed.contains('\0')
        || !Path::new(trimmed).is_absolute()
    {
        return None;
    }
    Some(PathBuf::from(trimmed))
}

/// Resolve the user-configured download location from environment values
/// without touching the filesystem. Relative or missing values are ignored.
pub fn resolve_preferred_download_directory(
    xdg_download_dir: Option<&str>,
    home: Option<&str>,
) -> Option<PathBuf> {
    if let Some(downloads) = valid_absolute_directory(xdg_download_dir) {
        return Some(downloads);
    }
    valid_absolute_directory(home).map(|home| home.join("Downloads"))
}

/// Build a unique fallback download path without touching the filesystem.
/// Returns an empty path when the temp root is missing, relative, or malformed
/// so callers can fail closed instead of writing relative to the CWD.
fn fallback_download_directory_path(temp_root: &Path, nonce: u64) -> PathBuf {
    if temp_root.as_os_str().is_empty()
        || !temp_root.is_absolute()
        || temp_root.to_string_lossy().contains('\0')
    {
        return PathBuf::new();
    }
    temp_root.join(format!(
        "KasumiBrowser-Downloads-{}-{nonce:016x}",
        std::process::id()
    ))
}

pub(crate) fn resolve_default_download_directory(
    xdg_download_dir: Option<&str>,
    home: Option<&str>,
    temp_root: &Path,
    fallback_nonce: u64,
) -> PathBuf {
    if let Some(directory) = resolve_preferred_download_directory(xdg_download_dir, home) {
        return directory;
    }
    fallback_download_directory_path(temp_root, fallback_nonce)
}

fn cached_fallback_download_directory(
    cell: &OnceLock<PathBuf>,
    init: impl FnOnce() -> PathBuf,
) -> PathBuf {
    cell.get_or_init(init).clone()
}

static FALLBACK_DOWNLOAD_DIRECTORY: OnceLock<PathBuf> = OnceLock::new();

/// Pure platform default download folder, used when no custom directory is
/// set. Honors an absolute `XDG_DOWNLOAD_DIR` and an absolute
/// `$HOME`/`USERPROFILE`, then returns a single process-cached unique fallback
/// path without performing any filesystem I/O. Writer/export worker paths
/// create the directory when they actually write a file.
pub fn default_download_directory() -> PathBuf {
    let xdg = std::env::var("XDG_DOWNLOAD_DIR").ok();
    let home = std::env::var("HOME")
        .ok()
        .or_else(|| std::env::var("USERPROFILE").ok());
    if let Some(directory) = resolve_preferred_download_directory(xdg.as_deref(), home.as_deref()) {
        return directory;
    }
    cached_fallback_download_directory(&FALLBACK_DOWNLOAD_DIRECTORY, || {
        fallback_download_directory_path(&std::env::temp_dir(), random_temp_nonce())
    })
}

pub fn normalize_idle_timeout_minutes(minutes: u32) -> u32 {
    minutes.clamp(MIN_IDLE_TIMEOUT_MINUTES, MAX_IDLE_TIMEOUT_MINUTES)
}

/// Default idle timeout before a background tab is eligible for hibernation
pub const TAB_IDLE_TIMEOUT_NORMAL: Duration = Duration::from_secs(600); // 10 minutes

/// Shrunk idle timeout when system memory is under high pressure (>= 80%)
pub const TAB_IDLE_TIMEOUT_PRESSURE: Duration = Duration::from_secs(30); // 30 seconds

/// RAM usage ratio (used / total) considered high pressure
pub const RAM_HIGH_PRESSURE_THRESHOLD: f32 = 0.80;

/// RAM usage ratio (used / total) considered critical pressure (triggers instant hibernation of all background tabs)
pub const RAM_CRITICAL_PRESSURE_THRESHOLD: f32 = 0.90;

/// How often system RAM is queried via sysinfo
pub const RAM_CHECK_INTERVAL: Duration = Duration::from_secs(5);

/// How often the tab manager watchdog tick runs
pub const TAB_WATCHDOG_TICK_INTERVAL: Duration = Duration::from_secs(1);

/// Simultaneous HTTP Range requests used by the native download manager.
pub const PARALLEL_DOWNLOAD_SEGMENTS: u8 = 8;

/// Files below this size are downloaded with one request; segment overhead
/// costs more than it saves for small payloads.
pub const PARALLEL_DOWNLOAD_MIN_BYTES: i64 = 1024 * 1024;

/// Upper bound on event-loop iterations spent draining CEF events during
/// shutdown. On macOS `on_before_close` is delivered by `cef::shutdown()`
/// itself, so waiting for it before shutdown would never complete.
pub const SHUTDOWN_MAX_WAIT_TICKS: u32 = 30;

/// Logical width of the native chrome rail for the current expansion state.
pub fn rail_width(expanded: bool) -> f32 {
    if expanded {
        RAIL_WIDTH_EXPANDED
    } else {
        RAIL_WIDTH_COLLAPSED
    }
}

/// Clamp the docked DevTools panel height so it always fits below the top HUD
/// while keeping the minimum usable view height whenever the window allows it.
pub fn clamp_devtools_height(requested: f32, logical_height: f32) -> f32 {
    let height = if logical_height.is_finite() {
        logical_height.max(0.0)
    } else {
        0.0
    };
    let available = (height - TOP_HUD_HEIGHT).max(0.0);
    let requested = if requested.is_finite() {
        requested
    } else {
        DEVTOOLS_DEFAULT_HEIGHT
    };
    let min = DEVTOOLS_MIN_HEIGHT.min(available);
    requested.clamp(min, available)
}

#[cfg(test)]
#[path = "config/tests.rs"]
mod tests;
