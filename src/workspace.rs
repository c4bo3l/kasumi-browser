//! Neutral shared workspace/profile types used across the event bridge and
//! the browser workspace-context layer. Keeping these definitions outside
//! `browser` lets `events` describe request-context payloads without depending
//! on browser modules.
#![allow(dead_code)]

use std::fmt;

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
