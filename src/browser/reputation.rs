//! Cached threat-feed storage and off-thread URL reputation checks.
//!
//! Main-frame HTTP(S) navigations are deferred in CEF's
//! `ResourceRequestHandler::on_before_resource_load` and evaluated on a dedicated
//! `kasumi-reputation` worker thread. The worker owns an immutable
//! [`ReputationSnapshot`] rebuilt on feed updates, optional local
//! `<data_dir>/threat-feeds/*.txt` reloads, and optional user-configured
//! hashed-prefix lookup against Safe Browsing/Web Risk. No SQLite, feed parsing,
//! or network work runs on CEF UI/IO threads or the winit tick.
//!
//! Feed entries use `host:<lowercase host>` or `urlhash:<sha256 hex>` keys.
//! Remote lookup sends only the first four SHA-256 bytes as base64url (no
//! padding) plus fixed threat types. A user-supplied API key is attached only
//! to the curl config passed on stdin; it never appears in argv or logs, and no
//! shared key is embedded in shipped source.

#![allow(dead_code)]

use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crossbeam_channel::{unbounded, Receiver, Sender};

use crate::config::{normalize_web_risk_api_key, normalize_web_risk_proxy};
use crate::events::{BrowserEvent, BrowserEventSender, ReputationVerdict};
use crate::storage::db::StorageHandle;

/// Default Web Risk hashed-prefix lookup endpoint. No key is embedded.
pub const DEFAULT_WEB_RISK_ENDPOINT: &str = "https://webrisk.googleapis.com/v1/hashes:search";
/// Fixed threat types requested by the hashed-prefix lookup.
pub const WEB_RISK_THREAT_TYPES: &str = "MALWARE,UNWANTED_SOFTWARE,SOCIAL_ENGINEERING";
/// Upper bound for one local threat-feed text file read by the worker.
pub const MAX_LOCAL_FEED_FILE_BYTES: u64 = 16 * 1024 * 1024;
/// Default curl `--max-time` bound for one remote lookup.
pub const DEFAULT_REMOTE_TIMEOUT: Duration = Duration::from_secs(5);
/// Exact thread name asserted by off-thread tests.
pub const REPUTATION_WORKER_THREAD_NAME: &str = "kasumi-reputation";
/// Upper bound for a captured remote response body.
const MAX_REMOTE_RESPONSE_BYTES: usize = 1024 * 1024;
/// Upper bound for captured curl stderr diagnostics.
const MAX_REMOTE_STDERR_BYTES: usize = 4096;
/// Bounded acknowledgement wait for one SQLite threat-feed save.
const SQLITE_SAVE_TIMEOUT: Duration = Duration::from_secs(5);
/// Maximum characters of a remote error retained in a log line.
const MAX_LOGGED_ERROR_CHARS: usize = 200;

/// Optional user-supplied URL-reputation settings. `Debug` always redacts the
/// API key so accidental logging cannot leak the secret.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct WebRiskConfig {
    pub api_key: String,
    pub proxy: String,
}

impl std::fmt::Debug for WebRiskConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebRiskConfig")
            .field(
                "api_key",
                &if self.api_key.is_empty() {
                    "<empty>"
                } else {
                    "<redacted>"
                },
            )
            .field(
                "proxy",
                &if self.proxy.is_empty() {
                    "<default>"
                } else {
                    "<configured>"
                },
            )
            .finish()
    }
}

impl WebRiskConfig {
    pub fn new(api_key: impl Into<String>, proxy: impl Into<String>) -> Self {
        Self {
            api_key: api_key.into(),
            proxy: proxy.into(),
        }
        .normalized()
    }

    pub fn normalized(mut self) -> Self {
        let raw_proxy = self.proxy.clone();
        self.api_key = normalize_web_risk_api_key(&self.api_key);
        self.proxy = normalize_web_risk_proxy(&self.proxy);
        if !raw_proxy.trim().is_empty() && self.proxy.is_empty() {
            tracing::warn!("Ignoring invalid Web Risk proxy configuration; using local feeds only");
            self.api_key.clear();
        }
        // Never transmit a user-supplied API key (or trust a verdict) over a
        // cleartext non-loopback endpoint. An API key requires HTTPS; keyless
        // proxy-only configuration may use loopback HTTP. Invalid insecure
        // proxy settings fail closed to local feeds only.
        let proxy_secure = if !self.api_key.is_empty() {
            url::Url::parse(&self.proxy)
                .ok()
                .is_some_and(|parsed| parsed.scheme() == "https" && parsed.host().is_some())
        } else {
            endpoint_is_secure(&self.proxy)
        };
        if !self.proxy.is_empty() && !proxy_secure {
            tracing::warn!(
                "Ignoring insecure Web Risk proxy configuration; use https (or keyless loopback http) and local feeds only"
            );
            self.api_key.clear();
            self.proxy.clear();
        }
        self
    }

    pub fn from_preferences(preferences: &crate::config::BrowserPreferences) -> Self {
        Self {
            api_key: preferences.web_risk_api_key.clone(),
            proxy: preferences.web_risk_proxy.clone(),
        }
        .normalized()
    }

    /// Active lookup endpoint: the user proxy when configured, else the
    /// default Web Risk endpoint. Empty key still permits a proxy endpoint.
    pub fn endpoint(&self) -> &str {
        if self.proxy.is_empty() {
            DEFAULT_WEB_RISK_ENDPOINT
        } else {
            &self.proxy
        }
    }

    /// Remote hashed-prefix lookup runs only when the user configured a key or
    /// a proxy endpoint. No shared key exists to enable it implicitly.
    pub fn remote_enabled(&self) -> bool {
        !self.api_key.is_empty() || !self.proxy.is_empty()
    }
}

/// A configured Web Risk endpoint is acceptable only over HTTPS, except for a
/// loopback HTTP proxy (commonly used as a local forwarding/test endpoint).
fn endpoint_is_secure(endpoint: &str) -> bool {
    let Ok(parsed) = url::Url::parse(endpoint) else {
        return false;
    };
    if parsed.scheme() == "https" {
        return parsed.host().is_some();
    }
    if parsed.scheme() != "http" {
        return false;
    }
    match parsed.host_str() {
        Some("localhost") | Some("LOCALHOST") => true,
        Some(host) => host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|address| address.is_loopback()),
        None => false,
    }
}

/// Remove every occurrence of `secret` from log/error text.
pub fn redact_secret(text: &str, secret: &str) -> String {
    if secret.is_empty() {
        text.to_string()
    } else {
        text.replace(secret, "[redacted]")
    }
}

/// One normalized cached threat-feed entry.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ThreatFeedEntry {
    pub key: String,
    pub source: String,
}

impl ThreatFeedEntry {
    pub fn new(key: impl Into<String>, source: impl Into<String>) -> Option<Self> {
        let key = normalize_feed_key(&key.into())?;
        Some(Self {
            key,
            source: source.into(),
        })
    }
}

/// One local feed match returned by [`ReputationSnapshot::check_url`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReputationMatch {
    pub key: String,
    pub source: String,
}

/// Immutable lookup snapshot rebuilt on every feed update. Host entries match
/// the host itself and every parent label suffix; URL-hash entries match the
/// canonical URL SHA-256.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReputationSnapshot {
    hosts: HashMap<String, String>,
    url_hashes: HashMap<String, String>,
}

impl ReputationSnapshot {
    pub fn from_entries(entries: &[ThreatFeedEntry]) -> Self {
        let mut snapshot = Self::default();
        for entry in entries {
            let Some(normalized) = normalize_feed_key(&entry.key) else {
                continue;
            };
            if let Some(host) = normalized.strip_prefix("host:") {
                snapshot
                    .hosts
                    .entry(host.to_string())
                    .or_insert_with(|| entry.source.clone());
            } else if let Some(hash) = normalized.strip_prefix("urlhash:") {
                snapshot
                    .url_hashes
                    .entry(hash.to_string())
                    .or_insert_with(|| entry.source.clone());
            }
        }
        snapshot
    }

    pub fn from_text(text: &str, source: &str) -> Self {
        Self::from_entries(&parse_feed_text(text, source))
    }

    pub fn entry_count(&self) -> usize {
        self.hosts.len().saturating_add(self.url_hashes.len())
    }

    pub fn is_empty(&self) -> bool {
        self.hosts.is_empty() && self.url_hashes.is_empty()
    }

    pub fn host_count(&self) -> usize {
        self.hosts.len()
    }

    pub fn url_hash_count(&self) -> usize {
        self.url_hashes.len()
    }

    /// Check one main-frame HTTP(S) URL against cached feed entries.
    pub fn check_url(&self, url: &str) -> Option<ReputationMatch> {
        let parsed = url::Url::parse(url).ok()?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return None;
        }
        let host = parsed
            .host_str()?
            .trim_end_matches('.')
            .to_ascii_lowercase();
        if let Some(matched) = self.match_host_suffix(&host) {
            return Some(matched);
        }
        let canonical = canonicalize_url_parsed(&parsed)?;
        let hash = crate::sha256::sha256_hex(canonical.as_bytes());
        self.url_hashes.get(&hash).map(|source| ReputationMatch {
            key: format!("urlhash:{hash}"),
            source: source.clone(),
        })
    }

    fn match_host_suffix(&self, host: &str) -> Option<ReputationMatch> {
        let labels: Vec<&str> = host.split('.').filter(|label| !label.is_empty()).collect();
        if labels.is_empty() {
            return None;
        }
        for start in 0..labels.len() {
            let candidate = labels[start..].join(".");
            if let Some(source) = self.hosts.get(&candidate) {
                return Some(ReputationMatch {
                    key: format!("host:{candidate}"),
                    source: source.clone(),
                });
            }
        }
        None
    }
}

fn normalize_host(raw: &str) -> Option<String> {
    let host = raw.trim().trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty() || host.len() > 253 || !host.contains('.') {
        return None;
    }
    if host.starts_with('.') || host.ends_with('.') || host.contains("..") {
        return None;
    }
    if !host
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '.' || ch == '_')
    {
        return None;
    }
    if host
        .split('.')
        .any(|label| label.is_empty() || label.starts_with('-') || label.ends_with('-'))
    {
        return None;
    }
    Some(host)
}

fn normalize_hex_hash(raw: &str) -> Option<String> {
    let hash = raw.trim().to_ascii_lowercase();
    if hash.len() != 64 || !hash.chars().all(|ch| ch.is_ascii_hexdigit()) {
        return None;
    }
    Some(hash)
}

fn normalize_feed_key(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if let Some(host) = trimmed.strip_prefix("host:") {
        return normalize_host(host).map(|host| format!("host:{host}"));
    }
    if let Some(hash) = trimmed
        .strip_prefix("urlhash:")
        .or_else(|| trimmed.strip_prefix("sha256:"))
    {
        return normalize_hex_hash(hash).map(|hash| format!("urlhash:{hash}"));
    }
    None
}

/// Canonical URL string used for URL hashing: parsed http/https URL with any
/// fragment removed. `url` normalizes lowercase scheme/host and default ports.
pub fn canonicalize_url(url: &str) -> Option<String> {
    let mut parsed = url::Url::parse(url).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    parsed.set_fragment(None);
    Some(parsed.to_string())
}

fn canonicalize_url_parsed(parsed: &url::Url) -> Option<String> {
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    let mut normalized = parsed.clone();
    normalized.set_fragment(None);
    Some(normalized.to_string())
}

/// Full lowercase SHA-256 hex hash of the canonical URL.
pub fn url_hash_hex(url: &str) -> Option<String> {
    let canonical = canonicalize_url(url)?;
    Some(crate::sha256::sha256_hex(canonical.as_bytes()))
}

/// First four SHA-256 bytes of the canonical URL as base64url without padding.
pub fn url_hash_prefix_base64url(url: &str) -> Option<String> {
    let canonical = canonicalize_url(url)?;
    let digest = crate::sha256::sha256_hex(canonical.as_bytes());
    let mut bytes = [0u8; 4];
    for (index, byte) in bytes.iter_mut().enumerate() {
        let start = index * 2;
        *byte = u8::from_str_radix(digest.get(start..start + 2)?, 16).ok()?;
    }
    Some(base64url_no_pad(&bytes))
}

fn base64url_no_pad(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    let mut index = 0;
    while index + 3 <= bytes.len() {
        let chunk = ((bytes[index] as u32) << 16)
            | ((bytes[index + 1] as u32) << 8)
            | bytes[index + 2] as u32;
        out.push(ALPHABET[((chunk >> 18) & 0x3f) as usize] as char);
        out.push(ALPHABET[((chunk >> 12) & 0x3f) as usize] as char);
        out.push(ALPHABET[((chunk >> 6) & 0x3f) as usize] as char);
        out.push(ALPHABET[(chunk & 0x3f) as usize] as char);
        index += 3;
    }
    let remaining = bytes.len().saturating_sub(index);
    if remaining == 1 {
        let chunk = (bytes[index] as u32) << 16;
        out.push(ALPHABET[((chunk >> 18) & 0x3f) as usize] as char);
        out.push(ALPHABET[((chunk >> 12) & 0x3f) as usize] as char);
    } else if remaining == 2 {
        let chunk = ((bytes[index] as u32) << 16) | ((bytes[index + 1] as u32) << 8);
        out.push(ALPHABET[((chunk >> 18) & 0x3f) as usize] as char);
        out.push(ALPHABET[((chunk >> 12) & 0x3f) as usize] as char);
        out.push(ALPHABET[((chunk >> 6) & 0x3f) as usize] as char);
    }
    out
}

fn normalize_feed_entries(entries: Vec<ThreatFeedEntry>) -> Vec<ThreatFeedEntry> {
    let mut seen = std::collections::HashSet::new();
    let mut normalized = Vec::with_capacity(entries.len());
    for entry in entries {
        let Some(entry) = ThreatFeedEntry::new(entry.key, entry.source) else {
            continue;
        };
        if seen.insert(entry.key.clone()) {
            normalized.push(entry);
        }
    }
    normalized
}

/// Parse feed text into normalized entries. Supported lines: comments (`#`,
/// `!`), bare host lists, hosts-file `0.0.0.0 host` lines, adblock-style
/// `||host^` entries, `host:<host>`, `sha256:<hex>`/`urlhash:<hex>`, full URLs
/// (host-only URLs become host entries; path/query URLs become canonical URL
/// hashes), and host-only URLs with a trailing slash.
pub fn parse_feed_text(text: &str, source: &str) -> Vec<ThreatFeedEntry> {
    let mut entries = Vec::new();
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with('!') {
            continue;
        }
        // Strip hosts-file/adblock inline comments.
        let line = line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        entries.extend(parse_feed_line(line, source));
    }
    entries
}

fn parse_feed_line(line: &str, source: &str) -> Vec<ThreatFeedEntry> {
    let mut entries = Vec::new();
    if let Some(body) = line.strip_prefix("||") {
        if body.starts_with('|') {
            return entries;
        }
        let host = body.strip_suffix('^').unwrap_or(body).trim();
        // Only host-scoped `||host^` entries are supported. Path/option rules
        // are ignored rather than widening into a whole-domain block.
        if host.contains(['/', '$', '*', '|', '?', '=']) {
            return entries;
        }
        if let Some(host) = normalize_host(host) {
            entries.push(ThreatFeedEntry {
                key: format!("host:{host}"),
                source: source.to_string(),
            });
        }
        return entries;
    }
    if line.starts_with("host:") || line.starts_with("urlhash:") || line.starts_with("sha256:") {
        if let Some(entry) = ThreatFeedEntry::new(line, source) {
            entries.push(entry);
        }
        return entries;
    }
    if line.contains("://") {
        let Ok(parsed) = url::Url::parse(line) else {
            return entries;
        };
        if !matches!(parsed.scheme(), "http" | "https") {
            return entries;
        }
        let path = parsed.path();
        let has_query = parsed.query().is_some();
        let host_only = (path.is_empty() || path == "/") && !has_query;
        if host_only {
            if let Some(host) = parsed.host_str().and_then(normalize_host) {
                entries.push(ThreatFeedEntry {
                    key: format!("host:{host}"),
                    source: source.to_string(),
                });
            }
            return entries;
        }
        if let Some(canonical) = canonicalize_url_parsed(&parsed) {
            let hash = crate::sha256::sha256_hex(canonical.as_bytes());
            entries.push(ThreatFeedEntry {
                key: format!("urlhash:{hash}"),
                source: source.to_string(),
            });
        }
        return entries;
    }
    let tokens: Vec<&str> = line.split_whitespace().collect();
    if tokens.is_empty() {
        return entries;
    }
    if tokens.len() >= 2 && tokens[0].parse::<std::net::IpAddr>().is_ok() {
        // Hosts-file line: `0.0.0.0 malware.example.test [more...]`.
        for token in &tokens[1..] {
            let lower = token.trim().trim_end_matches('.').to_ascii_lowercase();
            if matches!(
                lower.as_str(),
                "localhost" | "localhost.localdomain" | "broadcast" | "ip6-localhost"
            ) {
                continue;
            }
            if let Some(host) = normalize_host(token) {
                entries.push(ThreatFeedEntry {
                    key: format!("host:{host}"),
                    source: source.to_string(),
                });
            }
        }
        return entries;
    }
    if tokens.len() == 1 {
        if let Some(host) = normalize_host(tokens[0]) {
            entries.push(ThreatFeedEntry {
                key: format!("host:{host}"),
                source: source.to_string(),
            });
        }
    }
    entries
}

/// Remote hashed-prefix lookup transport seam.
pub trait RemoteLookup: Send + Sync {
    /// Look up one already-hashed prefix. Returns `Ok(true)` when the remote
    /// service reports a threat, `Ok(false)` when no threat matched, and
    /// `Err(message)` for transport/timeout/parse failures. Implementations
    /// must never log or include the user API key in returned errors.
    fn lookup(&self, config: &WebRiskConfig, hash_prefix: &str) -> Result<bool, String>;

    /// Interruptible variant used by the worker during shutdown. The default
    /// checks the cancellation flag before/after calling `lookup`.
    fn lookup_with_cancel(
        &self,
        config: &WebRiskConfig,
        hash_prefix: &str,
        cancel: &AtomicBool,
    ) -> Result<bool, String> {
        if cancel.load(Ordering::Acquire) {
            return Err("reputation lookup canceled".to_string());
        }
        let result = self.lookup(config, hash_prefix);
        if cancel.load(Ordering::Acquire) {
            return Err("reputation lookup canceled".to_string());
        }
        result
    }
}

/// Real curl-based Web Risk `hashes:search` transport.
///
/// The URL query (including any user key) is written to curl config on stdin;
/// argv carries only flags and `--max-time`, so the key never appears in the
/// process list or logs.
pub struct CurlRemoteLookup {
    timeout: Duration,
    program: String,
}

fn default_curl_program() -> String {
    #[cfg(windows)]
    {
        let root = std::env::var_os("SystemRoot")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        root.join("System32")
            .join("curl.exe")
            .to_string_lossy()
            .into_owned()
    }
    #[cfg(not(windows))]
    {
        for candidate in ["/usr/bin/curl", "/bin/curl", "/usr/local/bin/curl"] {
            if Path::new(candidate).is_file() {
                return candidate.to_string();
            }
        }
        "/usr/bin/curl".to_string()
    }
}

impl CurlRemoteLookup {
    pub fn new(timeout: Duration) -> Self {
        Self {
            timeout,
            program: default_curl_program(),
        }
    }

    pub fn with_program(timeout: Duration, program: impl Into<String>) -> Self {
        Self {
            timeout,
            program: program.into(),
        }
    }

    pub fn timeout_seconds(&self) -> u64 {
        let seconds = self.timeout.as_secs();
        if seconds == 0 {
            1
        } else {
            seconds
        }
    }

    /// Curl argv. Never contains the endpoint query or API key. `--max-time`
    /// bounds wall-clock time and `--max-filesize` bounds the HTTP body while
    /// stdout/stderr are also read through bounded buffers below.
    pub fn arguments(&self) -> Vec<String> {
        vec![
            "--disable".to_string(),
            "--silent".to_string(),
            "--show-error".to_string(),
            "--fail".to_string(),
            "--max-time".to_string(),
            self.timeout_seconds().to_string(),
            "--max-filesize".to_string(),
            MAX_REMOTE_RESPONSE_BYTES.to_string(),
            "--config".to_string(),
            "-".to_string(),
        ]
    }

    /// Build the curl config written to stdin with the endpoint, hashed prefix
    /// and repeated threat types. The user key is appended only when non-empty.
    pub fn config_stdin(
        &self,
        config: &WebRiskConfig,
        hash_prefix: &str,
    ) -> Result<String, String> {
        let mut endpoint = url::Url::parse(config.endpoint())
            .map_err(|error| format!("invalid reputation endpoint: {error}"))?;
        {
            let mut pairs = endpoint.query_pairs_mut();
            pairs.append_pair("hashPrefix", hash_prefix);
            for threat_type in WEB_RISK_THREAT_TYPES.split(',') {
                pairs.append_pair("threatTypes", threat_type);
            }
            if !config.api_key.is_empty() {
                pairs.append_pair("key", &config.api_key);
            }
        }
        let escaped = endpoint.as_str().replace('\\', "\\\\").replace('"', "\\\"");
        Ok(format!("url = \"{escaped}\"\n"))
    }

    /// Parse a Web Risk `hashes:search` JSON body. Non-empty `threats` means a
    /// match; missing/empty `threats` means allowed.
    pub fn parse_response(body: &str) -> Result<bool, String> {
        let value: serde_json::Value =
            serde_json::from_str(body).map_err(|_| "invalid JSON response".to_string())?;
        let Some(object) = value.as_object() else {
            return Err("invalid response shape".to_string());
        };
        match object.get("threats") {
            None => Ok(false),
            Some(serde_json::Value::Array(threats)) => Ok(!threats.is_empty()),
            Some(_) => Err("invalid threats field".to_string()),
        }
    }
}

fn read_stream_bounded(mut reader: impl Read, limit: usize) -> (Vec<u8>, bool) {
    let mut kept = Vec::new();
    let mut buf = [0u8; 8192];
    let mut total = 0usize;
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(count) => {
                total = total.saturating_add(count);
                if kept.len() < limit {
                    let take = (limit - kept.len()).min(count);
                    kept.extend_from_slice(&buf[..take]);
                }
            }
            Err(_) => break,
        }
    }
    (kept, total > limit)
}

impl CurlRemoteLookup {
    fn run_lookup(
        &self,
        config: &WebRiskConfig,
        hash_prefix: &str,
        cancel: &AtomicBool,
    ) -> Result<bool, String> {
        if cancel.load(Ordering::Acquire) {
            return Err("reputation lookup canceled".to_string());
        }
        let stdin_config = self.config_stdin(config, hash_prefix)?;
        let mut child = Command::new(&self.program)
            .args(self.arguments())
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| {
                redact_secret(
                    &format!("could not start curl transport: {error}"),
                    &config.api_key,
                )
            })?;
        if let Some(mut stdin) = child.stdin.take() {
            if let Err(error) = stdin.write_all(stdin_config.as_bytes()) {
                let _ = child.kill();
                let _ = child.wait();
                return Err(redact_secret(
                    &format!("could not send curl configuration: {error}"),
                    &config.api_key,
                ));
            }
        }
        let stdout_reader = child.stdout.take().map(|stdout| {
            thread::spawn(move || read_stream_bounded(stdout, MAX_REMOTE_RESPONSE_BYTES))
        });
        let stderr_reader = child.stderr.take().map(|stderr| {
            thread::spawn(move || read_stream_bounded(stderr, MAX_REMOTE_STDERR_BYTES))
        });
        let status = loop {
            if cancel.load(Ordering::Acquire) {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            match child.try_wait() {
                Ok(Some(status)) => break Some(status),
                Ok(None) => thread::sleep(Duration::from_millis(20)),
                Err(error) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(redact_secret(
                        &format!("curl transport failed: {error}"),
                        &config.api_key,
                    ));
                }
            }
        };
        let (stdout, stdout_overflow) = stdout_reader
            .and_then(|reader| reader.join().ok())
            .unwrap_or_else(|| (Vec::new(), true));
        let (stderr, _stderr_overflow) = stderr_reader
            .and_then(|reader| reader.join().ok())
            .unwrap_or_else(|| (Vec::new(), false));
        let Some(status) = status else {
            return Err("reputation lookup canceled".to_string());
        };
        if stdout_overflow {
            return Err("remote reputation response exceeded size limit".to_string());
        }
        if !status.success() {
            let stderr_text = String::from_utf8_lossy(&stderr);
            let trimmed = stderr_text.trim();
            let detail: String = trimmed.chars().take(160).collect();
            return Err(redact_secret(
                &format!("curl exited with {status}: {detail}"),
                &config.api_key,
            ));
        }
        let body = String::from_utf8_lossy(&stdout);
        Self::parse_response(&body).map_err(|error| redact_secret(&error, &config.api_key))
    }
}

impl RemoteLookup for CurlRemoteLookup {
    fn lookup(&self, config: &WebRiskConfig, hash_prefix: &str) -> Result<bool, String> {
        let cancel = AtomicBool::new(false);
        self.run_lookup(config, hash_prefix, &cancel)
    }

    fn lookup_with_cancel(
        &self,
        config: &WebRiskConfig,
        hash_prefix: &str,
        cancel: &AtomicBool,
    ) -> Result<bool, String> {
        self.run_lookup(config, hash_prefix, cancel)
    }
}

/// Remote lookup outcome carried into verdict combination.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteOutcome {
    NotConfigured,
    Allowed,
    Matched,
    Failed(String),
}

/// Build the final verdict from local snapshot match plus optional remote
/// outcome. Local matches always stay blocked even when remote fails; unmatched
/// URLs stay allowed on remote failure/timeout.
pub fn combine_reputation_verdict(
    local: Option<ReputationMatch>,
    remote: RemoteOutcome,
) -> ReputationVerdict {
    if let Some(local) = local {
        let source_label = if local.source.trim().is_empty() {
            "local threat feed".to_string()
        } else {
            local.source.clone()
        };
        return ReputationVerdict {
            blocked: true,
            source: format!("Cached threat feed ({source_label})"),
            reason: format!("Matched local threat entry {}", local.key),
        };
    }
    if matches!(remote, RemoteOutcome::Matched) {
        return ReputationVerdict {
            blocked: true,
            source: "Web Risk hash-prefix lookup".to_string(),
            reason: "The URL hash prefix matched the remote Safe Browsing/Web Risk list"
                .to_string(),
        };
    }
    ReputationVerdict {
        blocked: false,
        source: String::new(),
        reason: String::new(),
    }
}

/// Host-only target for failure logs so full paths/queries never leak.
pub fn log_safe_target(url: &str) -> String {
    url::Url::parse(url)
        .ok()
        .and_then(|parsed| parsed.host_str().map(|host| host.to_string()))
        .filter(|host| !host.is_empty())
        .unwrap_or_else(|| "unknown".to_string())
}

/// Format a remote failure log line using only a host-only target and a
/// bounded, key-redacted error.
pub fn format_remote_failure_log(url: &str, error: &str, api_key: &str) -> String {
    let sanitized = redact_secret(error, api_key);
    let bounded: String = sanitized
        .chars()
        .filter(|ch| !ch.is_control())
        .take(MAX_LOGGED_ERROR_CHARS)
        .collect();
    format!(
        "Remote reputation lookup failed for host {}: {bounded}",
        log_safe_target(url)
    )
}

/// Derive `<data_dir>/threat-feeds` from `<data_dir>/cache`.
pub fn threat_feeds_dir_for_cache_root(workspace_cache_root: &Path) -> PathBuf {
    match workspace_cache_root.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join("threat-feeds"),
        _ => workspace_cache_root.join("threat-feeds"),
    }
}

/// Read and parse `<data_dir>/threat-feeds/*.txt` on the caller's thread (the
/// reputation worker). Missing, unreadable, oversized, or entry-less inputs
/// return an error so the caller keeps its prior snapshot.
pub fn load_local_feed_directory(dir: &Path) -> Result<Vec<ThreatFeedEntry>, String> {
    let read_dir = std::fs::read_dir(dir).map_err(|error| {
        format!(
            "could not read threat feed directory {}: {error}",
            dir.display()
        )
    })?;
    let mut paths: Vec<PathBuf> = Vec::new();
    for entry in read_dir {
        let entry = entry.map_err(|error| format!("could not read threat feed entry: {error}"))?;
        let path = entry.path();
        let is_txt = path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("txt"));
        if is_txt {
            paths.push(path);
        }
    }
    paths.sort();
    if paths.is_empty() {
        return Err(format!(
            "no .txt threat feed files found in {}",
            dir.display()
        ));
    }
    let mut entries: Vec<ThreatFeedEntry> = Vec::new();
    for path in paths {
        let file = crate::config::open_private_read_file(&path).map_err(|error| {
            format!(
                "could not open threat feed file {}: {error}",
                path.display()
            )
        })?;
        let metadata = file.metadata().map_err(|error| {
            format!(
                "could not inspect threat feed file {}: {error}",
                path.display()
            )
        })?;
        if !metadata.is_file() {
            return Err(format!(
                "threat feed path {} is not a regular file",
                path.display()
            ));
        }
        if metadata.len() > MAX_LOCAL_FEED_FILE_BYTES {
            return Err(format!(
                "threat feed file {} exceeds the {} byte limit",
                path.display(),
                MAX_LOCAL_FEED_FILE_BYTES
            ));
        }
        let mut bytes = Vec::with_capacity(metadata.len() as usize);
        file.take(MAX_LOCAL_FEED_FILE_BYTES.saturating_add(1))
            .read_to_end(&mut bytes)
            .map_err(|error| {
                format!(
                    "could not read threat feed file {}: {error}",
                    path.display()
                )
            })?;
        if bytes.len() as u64 > MAX_LOCAL_FEED_FILE_BYTES {
            return Err(format!(
                "threat feed file {} exceeds the {} byte limit",
                path.display(),
                MAX_LOCAL_FEED_FILE_BYTES
            ));
        }
        let text = String::from_utf8_lossy(&bytes);
        let source = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("local feed")
            .to_string();
        entries.extend(parse_feed_text(&text, &source));
    }
    if entries.is_empty() {
        return Err(format!(
            "threat feed files in {} contained no usable entries",
            dir.display()
        ));
    }
    Ok(entries)
}

/// Feed update payload parsed on the worker thread so no feed parsing runs on
/// CEF or UI threads.
pub enum FeedUpdate {
    Entries(Vec<ThreatFeedEntry>),
    Text { text: String, source: String },
}

impl std::fmt::Debug for FeedUpdate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Entries(entries) => f.debug_tuple("Entries").field(&entries.len()).finish(),
            Self::Text { source, .. } => f
                .debug_struct("Text")
                .field("source", source)
                .field("bytes", &self.text_len())
                .finish(),
        }
    }
}

impl FeedUpdate {
    fn text_len(&self) -> usize {
        match self {
            Self::Entries(_) => 0,
            Self::Text { text, .. } => text.len(),
        }
    }
}

/// Worker commands processed in FIFO order on the `kasumi-reputation` thread.
pub enum ReputationCommand {
    Check {
        request_id: u64,
        tab_id: u64,
        url: String,
        generation: u64,
        allow_remote: bool,
    },
    UpdateFeeds {
        update: FeedUpdate,
        persist: bool,
        notify: bool,
    },
    ReloadLocalFeeds,
    Configure {
        config: WebRiskConfig,
    },
    Shutdown,
}

impl std::fmt::Debug for ReputationCommand {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Check {
                request_id,
                tab_id,
                generation,
                allow_remote,
                ..
            } => f
                .debug_struct("Check")
                .field("request_id", request_id)
                .field("tab_id", tab_id)
                .field("generation", generation)
                .field("allow_remote", allow_remote)
                .finish(),
            Self::UpdateFeeds {
                notify, persist, ..
            } => f
                .debug_struct("UpdateFeeds")
                .field("notify", notify)
                .field("persist", persist)
                .finish(),
            Self::ReloadLocalFeeds => f.write_str("ReloadLocalFeeds"),
            Self::Configure { .. } => f.write_str("Configure"),
            Self::Shutdown => f.write_str("Shutdown"),
        }
    }
}

/// Dedicated `kasumi-reputation` worker thread. All feed parsing, snapshot
/// rebuilding, local directory scanning, SQLite persistence, and remote lookups
/// happen on this thread.
pub struct ReputationWorker {
    sender: Sender<ReputationCommand>,
    unavailable: Option<String>,
    join: Option<JoinHandle<()>>,
    done: Receiver<()>,
    cancel: Arc<AtomicBool>,
    stopped: Arc<AtomicBool>,
    shutdown_sent: bool,
}

impl ReputationWorker {
    pub fn new(
        event_sender: BrowserEventSender,
        storage: Option<StorageHandle>,
        feed_dir: PathBuf,
        config: WebRiskConfig,
        initial_entries: Vec<ThreatFeedEntry>,
    ) -> Self {
        Self::new_with_remote_lookup(
            event_sender,
            storage,
            feed_dir,
            config,
            initial_entries,
            None,
        )
    }

    pub fn new_with_remote_lookup(
        event_sender: BrowserEventSender,
        storage: Option<StorageHandle>,
        feed_dir: PathBuf,
        config: WebRiskConfig,
        initial_entries: Vec<ThreatFeedEntry>,
        remote_override: Option<Arc<dyn RemoteLookup>>,
    ) -> Self {
        let (sender, receiver) = unbounded::<ReputationCommand>();
        let (done_sender, done) = crossbeam_channel::bounded(1);
        let cancel = Arc::new(AtomicBool::new(false));
        let stopped = Arc::new(AtomicBool::new(false));
        let worker_cancel = Arc::clone(&cancel);
        let worker_stopped = Arc::clone(&stopped);
        let state = WorkerState {
            event_sender,
            storage,
            feed_dir,
            config: config.normalized(),
            snapshot: ReputationSnapshot::from_entries(&initial_entries),
            remote: remote_override
                .unwrap_or_else(|| Arc::new(CurlRemoteLookup::new(DEFAULT_REMOTE_TIMEOUT))),
        };
        let spawned = thread::Builder::new()
            .name(REPUTATION_WORKER_THREAD_NAME.to_string())
            .spawn(move || {
                run_worker_loop(receiver, state, done_sender, worker_cancel, worker_stopped)
            });
        let (join, unavailable) = match spawned {
            Ok(handle) => (Some(handle), None),
            Err(error) => {
                tracing::error!("Could not start reputation worker thread: {error}");
                stopped.store(true, Ordering::Release);
                (
                    None,
                    Some(format!("could not start reputation worker: {error}")),
                )
            }
        };
        Self {
            sender,
            unavailable,
            join,
            done,
            cancel,
            stopped,
            shutdown_sent: false,
        }
    }

    #[cfg(test)]
    pub fn spawn_failed_for_tests(reason: &str) -> Self {
        let (sender, _receiver) = unbounded::<ReputationCommand>();
        let (_done_sender, done) = crossbeam_channel::bounded(1);
        Self {
            sender,
            unavailable: Some(reason.to_string()),
            join: None,
            done,
            cancel: Arc::new(AtomicBool::new(true)),
            stopped: Arc::new(AtomicBool::new(true)),
            shutdown_sent: false,
        }
    }

    pub fn unavailable_reason(&self) -> Option<&str> {
        self.unavailable.as_deref()
    }

    fn send_command(&self, command: ReputationCommand) -> Result<(), String> {
        if let Some(reason) = &self.unavailable {
            return Err(reason.clone());
        }
        if self.shutdown_sent {
            return Err("reputation worker is shut down".to_string());
        }
        self.sender
            .send(command)
            .map_err(|error| format!("reputation worker unavailable: {error}"))
    }

    pub fn check(
        &self,
        request_id: u64,
        tab_id: u64,
        url: impl Into<String>,
        generation: u64,
    ) -> Result<(), String> {
        self.check_with_remote_policy(request_id, tab_id, url, generation, true)
    }

    /// Queue a check with the caller's remote-lookup policy. Private and
    /// Banking tabs pass `allow_remote = false` so local feeds still block but
    /// hash prefixes are never sent to a configured external endpoint.
    pub fn check_with_remote_policy(
        &self,
        request_id: u64,
        tab_id: u64,
        url: impl Into<String>,
        generation: u64,
        allow_remote: bool,
    ) -> Result<(), String> {
        self.send_command(ReputationCommand::Check {
            request_id,
            tab_id,
            url: url.into(),
            generation,
            allow_remote,
        })
    }

    pub fn update_feeds(&self, entries: Vec<ThreatFeedEntry>) -> Result<(), String> {
        self.send_command(ReputationCommand::UpdateFeeds {
            update: FeedUpdate::Entries(entries),
            persist: true,
            notify: true,
        })
    }

    pub fn update_feeds_from_text(&self, text: &str, source: &str) -> Result<(), String> {
        self.send_command(ReputationCommand::UpdateFeeds {
            update: FeedUpdate::Text {
                text: text.to_string(),
                source: source.to_string(),
            },
            persist: true,
            notify: true,
        })
    }

    /// Seed the cached snapshot loaded at startup without re-persisting it or
    /// raising a user-facing toast.
    pub fn seed_entries(&self, entries: Vec<ThreatFeedEntry>) -> Result<(), String> {
        self.send_command(ReputationCommand::UpdateFeeds {
            update: FeedUpdate::Entries(entries),
            persist: false,
            notify: false,
        })
    }

    pub fn reload_local_feeds(&self) -> Result<(), String> {
        self.send_command(ReputationCommand::ReloadLocalFeeds)
    }

    pub fn configure(&self, config: WebRiskConfig) -> Result<(), String> {
        self.send_command(ReputationCommand::Configure { config })
    }

    /// Begin non-blocking worker shutdown: cancel any in-flight remote lookup,
    /// queue the Shutdown marker behind already-queued commands so feed
    /// updates still persist, and return immediately. Poll with
    /// `shutdown_pending`/`poll_shutdown_complete` from the shell tick loop.
    pub fn request_shutdown(&mut self) {
        if self.shutdown_sent {
            return;
        }
        self.shutdown_sent = true;
        self.cancel.store(true, Ordering::SeqCst);
        let _ = self.sender.send(ReputationCommand::Shutdown);
    }

    pub fn shutdown_pending(&self) -> bool {
        !self.stopped.load(Ordering::Acquire)
    }

    /// Join the worker once `stopped` is published. Returns true when the
    /// worker has finished stopping.
    pub fn poll_shutdown_complete(&mut self) -> bool {
        if self.shutdown_pending() {
            return false;
        }
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
        true
    }

    /// Blocking bounded shutdown helper for tests/tools that are not the winit
    /// UI thread. Production shutdown uses `request_shutdown` plus tick polling.
    pub fn shutdown(&mut self) {
        self.request_shutdown();
        let deadline = Instant::now() + Duration::from_secs(2);
        while !self.poll_shutdown_complete() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        if self.shutdown_pending() {
            tracing::warn!("Reputation worker did not stop within the shutdown bound");
            self.join.take();
        }
    }
}

impl Drop for ReputationWorker {
    fn drop(&mut self) {
        self.request_shutdown();
    }
}

struct WorkerState {
    event_sender: BrowserEventSender,
    storage: Option<StorageHandle>,
    feed_dir: PathBuf,
    config: WebRiskConfig,
    snapshot: ReputationSnapshot,
    remote: Arc<dyn RemoteLookup>,
}

struct WorkerStoppedGuard(Arc<AtomicBool>);

impl Drop for WorkerStoppedGuard {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

fn persist_threat_feed(
    storage: Option<&StorageHandle>,
    entries: Vec<ThreatFeedEntry>,
) -> Result<(), String> {
    match storage {
        Some(storage) => storage.save_threat_feed_confirmed(entries, SQLITE_SAVE_TIMEOUT),
        None => Ok(()),
    }
}

fn run_worker_loop(
    receiver: Receiver<ReputationCommand>,
    mut state: WorkerState,
    done: Sender<()>,
    cancel: Arc<AtomicBool>,
    stopped: Arc<AtomicBool>,
) {
    let _stopped_guard = WorkerStoppedGuard(stopped);
    while let Ok(command) = receiver.recv() {
        match command {
            ReputationCommand::Shutdown => break,
            ReputationCommand::Check {
                request_id,
                tab_id,
                url,
                generation,
                allow_remote,
            } => {
                if cancel.load(Ordering::Acquire) {
                    continue;
                }
                let verdict = evaluate_url(&mut state, &url, &cancel, allow_remote);
                if cancel.load(Ordering::Acquire) {
                    continue;
                }
                let _ = state
                    .event_sender
                    .send(BrowserEvent::ReputationVerdictReady {
                        request_id,
                        tab_id,
                        generation,
                        verdict,
                    });
            }
            ReputationCommand::UpdateFeeds {
                update,
                persist,
                notify,
            } => {
                let entries = match update {
                    FeedUpdate::Entries(entries) => entries,
                    FeedUpdate::Text { text, source } => parse_feed_text(&text, &source),
                };
                let entries = normalize_feed_entries(entries);
                let snapshot = ReputationSnapshot::from_entries(&entries);
                let count = snapshot.entry_count();
                if persist {
                    if let Err(error) = persist_threat_feed(state.storage.as_ref(), entries) {
                        if notify {
                            let _ = state.event_sender.send(BrowserEvent::ThreatFeedReloaded {
                                count: state.snapshot.entry_count(),
                                error: Some(format!("could not save threat feed entries: {error}")),
                            });
                        }
                        continue;
                    }
                }
                state.snapshot = snapshot;
                if notify {
                    let _ = state
                        .event_sender
                        .send(BrowserEvent::ThreatFeedReloaded { count, error: None });
                }
            }
            ReputationCommand::ReloadLocalFeeds => match load_local_feed_directory(&state.feed_dir)
            {
                Ok(entries) if !entries.is_empty() => {
                    let entries = normalize_feed_entries(entries);
                    let snapshot = ReputationSnapshot::from_entries(&entries);
                    let count = snapshot.entry_count();
                    if count == 0 {
                        let error = format!(
                            "threat feed files in {} contained no usable entries",
                            state.feed_dir.display()
                        );
                        let _ = state.event_sender.send(BrowserEvent::ThreatFeedReloaded {
                            count: state.snapshot.entry_count(),
                            error: Some(error),
                        });
                    } else if let Err(error) = persist_threat_feed(state.storage.as_ref(), entries)
                    {
                        let _ = state.event_sender.send(BrowserEvent::ThreatFeedReloaded {
                            count: state.snapshot.entry_count(),
                            error: Some(format!("could not save threat feed entries: {error}")),
                        });
                    } else {
                        state.snapshot = snapshot;
                        let _ = state
                            .event_sender
                            .send(BrowserEvent::ThreatFeedReloaded { count, error: None });
                    }
                }
                Ok(_) => {
                    let error = format!(
                        "threat feed files in {} contained no usable entries",
                        state.feed_dir.display()
                    );
                    let _ = state.event_sender.send(BrowserEvent::ThreatFeedReloaded {
                        count: state.snapshot.entry_count(),
                        error: Some(error),
                    });
                }
                Err(error) => {
                    let _ = state.event_sender.send(BrowserEvent::ThreatFeedReloaded {
                        count: state.snapshot.entry_count(),
                        error: Some(error),
                    });
                }
            },
            ReputationCommand::Configure { config } => {
                state.config = config.normalized();
            }
        }
    }
    let _ = done.send(());
}

fn evaluate_url(
    state: &WorkerState,
    url: &str,
    cancel: &AtomicBool,
    allow_remote: bool,
) -> ReputationVerdict {
    let local = state.snapshot.check_url(url);
    let remote = if allow_remote && state.config.remote_enabled() {
        match url_hash_prefix_base64url(url) {
            Some(prefix) => {
                match state
                    .remote
                    .lookup_with_cancel(&state.config, &prefix, cancel)
                {
                    Ok(true) => RemoteOutcome::Matched,
                    Ok(false) => RemoteOutcome::Allowed,
                    Err(error) => {
                        if !cancel.load(Ordering::Acquire) {
                            tracing::warn!(
                                "{}",
                                format_remote_failure_log(url, &error, &state.config.api_key)
                            );
                        }
                        RemoteOutcome::Failed(error)
                    }
                }
            }
            None => RemoteOutcome::Failed("invalid URL for hashed lookup".to_string()),
        }
    } else {
        RemoteOutcome::NotConfigured
    };
    combine_reputation_verdict(local, remote)
}

#[cfg(test)]
#[path = "reputation/tests.rs"]
mod tests;
