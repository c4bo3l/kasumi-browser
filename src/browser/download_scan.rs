//! Download quarantine policy, platform scan hooks, and the asynchronous scan
//! worker.
//!
//! Completed downloads are staged under `<data_dir>/quarantine` and scanned by
//! a dedicated background thread (`kasumi-download-scan`). No CEF handler, CEF
//! IO/UI thread, or winit tick performs scan, network, or quarantine->final
//! filesystem work synchronously: callers submit a `ScanJob` over a crossbeam
//! channel and receive owned `BrowserEvent::DownloadScanCompleted` events.
//!
//! Platform hooks are policy-selected so deterministic policy/backend tests
//! run on every host:
//! - macOS: clean files receive the `com.apple.quarantine` xattr.
//! - Windows: Mark-of-the-Web (`Zone.Identifier` ADS) or Defender scanning.
//! - Linux: optional local `clamd` INSTREAM submission; an unconfigured or
//!   unreachable endpoint fails closed.

use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crossbeam_channel::{unbounded, RecvTimeoutError, Sender};

use crate::browser::parallel_download::{
    finalize_staged_file_with_hook, safe_file_name, StagedFinalizeError,
};
use crate::events::{BrowserEvent, BrowserEventSender};

/// Bounded default deadline for one backend scan call.
pub const DEFAULT_SCAN_TIMEOUT: Duration = Duration::from_secs(30);
/// Bounded default maximum file size submitted to a backend scanner. Larger
/// files follow `large_file_verdict`.
pub const DEFAULT_MAX_SCAN_BYTES: u64 = 512 * 1024 * 1024;

/// macOS quarantine extended attribute name.
pub const MACOS_QUARANTINE_XATTR: &str = "com.apple.quarantine";
/// macOS quarantine flags for a browser-downloaded file (`LSQuarantineTypeWebDownload`).
pub const MACOS_QUARANTINE_FLAGS: &str = "0083";
/// Windows Mark-of-the-Web alternate data stream name.
pub const WINDOWS_MOTW_STREAM: &str = "Zone.Identifier";
/// Windows Mark-of-the-Web content marking the file as Internet-zone (ZoneId=3).
pub const WINDOWS_MOTW_CONTENT: &str = "[ZoneTransfer]\r\nZoneId=3\r\n";
/// clamd stream command prefix.
pub const CLAMD_INSTREAM_COMMAND: &[u8] = b"zINSTREAM\0";

/// Verdict applied by a scan policy outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScanDecision {
    Allow,
    Block,
}

/// How the platform scan/hook stage is performed for a policy.
#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlatformScanMode {
    /// No platform hook (explicit policy/tests only).
    None,
    /// macOS quarantine xattr hook; scanning itself is policy-only.
    MacOsQuarantine,
    /// Windows Mark-of-the-Web hook; scanning itself is policy-only.
    WindowsMotw,
    /// Windows Defender command-line scan. `command` is an injectable seam for
    /// tests and custom installations; `None` resolves the default MpCmdRun.exe.
    WindowsDefender { command: Option<PathBuf> },
    /// Local Linux clamd INSTREAM scan. `None`/empty endpoint fails closed.
    LinuxClamd { endpoint: Option<String> },
}

/// Resolved scanning policy used for every completed download.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadScanPolicy {
    /// Maximum time a backend scan may run before `timeout_verdict` applies.
    pub timeout: Duration,
    /// Files larger than this fail into `large_file_verdict`.
    pub max_scan_bytes: u64,
    /// Verdict applied when a backend scan exceeds `timeout`.
    pub timeout_verdict: ScanDecision,
    /// Verdict applied when file metadata exceeds `max_scan_bytes`.
    pub large_file_verdict: ScanDecision,
    /// Platform selection and injectable command/endpoint seams.
    pub platform_mode: PlatformScanMode,
}

impl Default for DownloadScanPolicy {
    fn default() -> Self {
        Self {
            timeout: DEFAULT_SCAN_TIMEOUT,
            max_scan_bytes: DEFAULT_MAX_SCAN_BYTES,
            timeout_verdict: ScanDecision::Block,
            large_file_verdict: ScanDecision::Block,
            platform_mode: default_platform_scan_mode(),
        }
    }
}

#[cfg(target_os = "macos")]
fn default_platform_scan_mode() -> PlatformScanMode {
    PlatformScanMode::MacOsQuarantine
}

#[cfg(windows)]
fn default_platform_scan_mode() -> PlatformScanMode {
    PlatformScanMode::WindowsMotw
}

#[cfg(target_os = "linux")]
fn default_platform_scan_mode() -> PlatformScanMode {
    let endpoint = std::env::var("KASUMI_CLAMD_ENDPOINT")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    PlatformScanMode::LinuxClamd { endpoint }
}

#[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
fn default_platform_scan_mode() -> PlatformScanMode {
    PlatformScanMode::None
}

/// Owned result reported by the scan backend for one quarantined file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScanFinding {
    Clean,
    Infected(String),
    Failed(String),
}

/// Injectable scanning/hook backend seam. Implementations run on the worker's
/// check thread, never in a CEF callback or UI tick.
pub trait ScanBackend: Send + Sync {
    fn scan(&self, path: &Path) -> ScanFinding;
    fn apply_hook(&self, path: &Path) -> Result<(), String>;
}

/// Owned outcome delivered on `BrowserEvent::DownloadScanCompleted`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DownloadScanOutcome {
    /// Clean/allow verdict, platform hook applied, file moved to final path.
    Allowed,
    /// Blocked for any policy/backend/hook reason; file stays quarantined.
    Blocked { reason: String },
    /// Clean verdict and hook succeeded but the final move failed; callers
    /// demote the row to Interrupted/Failed (never Completed).
    FinalizeFailed { reason: String },
}

/// One scan request for a completed download.
#[derive(Debug, Clone)]
pub struct ScanJob {
    pub download_id: u32,
    pub generation: u64,
    /// File inside the app-owned quarantine directory.
    pub quarantine_path: PathBuf,
    /// Intended final destination (must stay absent until a clean verdict).
    pub final_path: PathBuf,
    /// Explicit Save-As overwrite semantics for the final move.
    pub allow_replace: bool,
    /// True when CEF wrote the completed bytes directly to `final_path`
    /// (non-segmentable Save-As). The worker moves them into quarantine before
    /// the row enters Scanning.
    pub source_at_final: bool,
    /// Per-job cancellation token set by Banking cleanup; a cancelled job must
    /// never apply its hook/finalize and cleans both quarantine/final paths.
    pub cancel_token: Arc<AtomicBool>,
    pub policy: DownloadScanPolicy,
}

/// Derive `<data_dir>/quarantine` from `<data_dir>/cache` (the workspace cache
/// root), with a safe fallback when no parent exists.
pub fn quarantine_root_for(workspace_cache_root: &Path) -> PathBuf {
    match workspace_cache_root.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join("quarantine"),
        _ => workspace_cache_root.join("quarantine"),
    }
}

/// Application-owned root under which the quarantine directory is created.
pub fn quarantine_owned_root(workspace_cache_root: &Path) -> PathBuf {
    match workspace_cache_root.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
        _ => workspace_cache_root.to_path_buf(),
    }
}

/// Quarantine file name derived from the safe suggested file name plus the
/// download id, allowing same-name downloads to remain isolated.
pub fn quarantine_path_for(root: &Path, download_id: u32, file_name: &str) -> PathBuf {
    root.join(format!("{download_id}-{}", safe_file_name(file_name)))
}

/// Create the quarantine directory private/owner-only below the app-owned data
/// root, rejecting symlinks and non-directories. Callers block the download
/// when this fails.
pub fn ensure_quarantine_root(owned_root: &Path, quarantine_root: &Path) -> Result<(), String> {
    crate::config::create_private_dir_all_owned(owned_root, quarantine_root).map_err(|error| {
        format!(
            "could not prepare quarantine directory {}: {error}",
            quarantine_root.display()
        )
    })?;
    crate::config::restrict_private_directory(quarantine_root).map_err(|error| {
        format!(
            "could not restrict quarantine directory {}: {error}",
            quarantine_root.display()
        )
    })
}

/// Preflight the app quarantine root during startup before the UI loop. UI
/// paths only check the cached readiness result; they never create directories
/// or inspect/chmod filesystem metadata.
pub fn preflight_quarantine_root(workspace_cache_root: &Path) -> Result<(), String> {
    let owned_root = quarantine_owned_root(workspace_cache_root);
    let quarantine_root = quarantine_root_for(workspace_cache_root);
    ensure_quarantine_root(&owned_root, &quarantine_root)
}

/// Safe system-temp sink used only when the quarantine root is rejected and a
/// CEF `on_before_download` callback must be completed fail-closed without
/// pointing CEF at the rejected quarantine target or the user's final path.
/// The caller supersedes updates and schedules this path for cleanup.
pub fn blocked_download_sink_path(download_id: u32, file_name: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "kasumi-blocked-{}-{download_id}-{}",
        std::process::id(),
        safe_file_name(file_name)
    ))
}

/// Build a valid macOS quarantine payload:
/// `flags;hex_timestamp;agent_name;UUID`.
pub fn macos_quarantine_payload(timestamp_secs: u64, token: u64) -> String {
    let part_a = (token & 0xFFFF_FFFF) as u32;
    let part_b = ((token >> 32) & 0xFFFF) as u16;
    let part_c = ((token >> 16) & 0x0FFF) as u16;
    let part_d = ((token >> 48) & 0x0FFF) as u16;
    let part_e = token & 0xFFFF_FFFF_FFFF;
    format!(
        "{MACOS_QUARANTINE_FLAGS};{timestamp_secs:x};Kasumi;{part_a:08X}-{part_b:04X}-4{part_c:03X}-8{part_d:03X}-{part_e:012X}"
    )
}

/// Arguments for `/usr/bin/xattr` writing the quarantine xattr.
pub fn macos_xattr_arguments(payload: &str, path: &Path) -> Vec<String> {
    vec![
        "-w".to_string(),
        MACOS_QUARANTINE_XATTR.to_string(),
        payload.to_string(),
        path.to_string_lossy().into_owned(),
    ]
}

fn apply_macos_quarantine_xattr(path: &Path) -> Result<(), String> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    static QUARANTINE_COUNTER: AtomicU64 = AtomicU64::new(1);
    let counter = QUARANTINE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let token = ((std::process::id() as u64) << 32) ^ (now.rotate_left(17)) ^ counter;
    let payload = macos_quarantine_payload(now, token);
    let arguments = macos_xattr_arguments(&payload, path);
    let output = std::process::Command::new("/usr/bin/xattr")
        .args(&arguments)
        .output()
        .map_err(|error| format!("could not run /usr/bin/xattr: {error}"))?;
    if output.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        Err(format!(
            "/usr/bin/xattr exited with {}: {}",
            output.status,
            stderr.trim()
        ))
    }
}

/// Windows `Zone.Identifier` alternate data stream path for a file.
pub fn windows_motw_ads_path(path: &Path) -> PathBuf {
    let mut value = path.as_os_str().to_os_string();
    value.push(":");
    value.push(WINDOWS_MOTW_STREAM);
    PathBuf::from(value)
}

/// Write Mark-of-the-Web (`Zone.Identifier`) content to the alternate data
/// stream path. Works on Windows ADS; on Unix the helper tests write the same
/// colon-suffixed sibling name so the pure payload/path logic is testable.
pub fn write_windows_motw(path: &Path) -> Result<(), String> {
    let ads_path = windows_motw_ads_path(path);
    let mut file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(&ads_path)
        .map_err(|error| format!("could not open MOTW stream {}: {error}", ads_path.display()))?;
    file.write_all(WINDOWS_MOTW_CONTENT.as_bytes())
        .map_err(|error| {
            format!(
                "could not write MOTW stream {}: {error}",
                ads_path.display()
            )
        })?;
    file.flush().map_err(|error| {
        format!(
            "could not flush MOTW stream {}: {error}",
            ads_path.display()
        )
    })
}

/// Resolve the Defender command path, failing closed when none is configured.
pub fn defender_command_path(command: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(command) = command {
        if command.as_os_str().is_empty() {
            return Err("Windows Defender command path is empty".to_string());
        }
        return Ok(command.to_path_buf());
    }
    #[cfg(windows)]
    {
        let default = PathBuf::from(r"C:\Program Files\Windows Defender\MpCmdRun.exe");
        if default.is_file() {
            return Ok(default);
        }
        Err("Windows Defender command is not installed at the default path".to_string())
    }
    #[cfg(not(windows))]
    {
        Err("Windows Defender scan mode requires a configured command".to_string())
    }
}

/// Arguments passed to `MpCmdRun.exe` for a file scan.
pub fn defender_arguments(path: &Path) -> Vec<String> {
    vec![
        "-Scan".to_string(),
        "-ScanType".to_string(),
        "3".to_string(),
        "-File".to_string(),
        path.to_string_lossy().into_owned(),
    ]
}

/// Map a Defender process exit code to a scan finding. `0` means no threat,
/// `2` means a threat was found; any other/missing exit is a failure.
pub fn interpret_defender_exit_code(code: Option<i32>) -> ScanFinding {
    match code {
        Some(0) => ScanFinding::Clean,
        Some(2) => ScanFinding::Infected("Windows Defender reported a threat".to_string()),
        Some(other) => ScanFinding::Failed(format!("Windows Defender exited with code {other}")),
        None => ScanFinding::Failed("Windows Defender terminated without an exit code".to_string()),
    }
}

fn run_defender_scan(command: Option<&Path>, path: &Path) -> ScanFinding {
    let command = match defender_command_path(command) {
        Ok(command) => command,
        Err(error) => return ScanFinding::Failed(error),
    };
    let output = match std::process::Command::new(&command)
        .args(defender_arguments(path))
        .output()
    {
        Ok(output) => output,
        Err(error) => {
            return ScanFinding::Failed(format!(
                "could not run Windows Defender command {}: {error}",
                command.display()
            ))
        }
    };
    interpret_defender_exit_code(output.status.code())
}

/// Parsed local clamd endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClamdEndpoint {
    Tcp { host: String, port: u16 },
    Unix(PathBuf),
}

/// Parse `host:port`, `tcp://host:port`, or `unix:///path` clamd endpoints.
pub fn parse_clamd_endpoint(endpoint: &str) -> Result<ClamdEndpoint, String> {
    let trimmed = endpoint.trim();
    if trimmed.is_empty() {
        return Err("clamd endpoint is empty".to_string());
    }
    if let Some(path) = trimmed.strip_prefix("unix://") {
        if path.is_empty() {
            return Err("clamd unix endpoint path is empty".to_string());
        }
        return Ok(ClamdEndpoint::Unix(PathBuf::from(path)));
    }
    let host_port = trimmed.strip_prefix("tcp://").unwrap_or(trimmed);
    let (host, port) = host_port
        .rsplit_once(':')
        .ok_or_else(|| format!("clamd endpoint {trimmed:?} must be host:port"))?;
    let host = host.trim().trim_start_matches('[').trim_end_matches(']');
    if host.is_empty() {
        return Err(format!("clamd endpoint {trimmed:?} has no host"));
    }
    let port = port
        .parse::<u16>()
        .map_err(|_| format!("clamd endpoint {trimmed:?} has an invalid port"))?;
    if port == 0 {
        return Err(format!("clamd endpoint {trimmed:?} has port 0"));
    }
    Ok(ClamdEndpoint::Tcp {
        host: host.to_string(),
        port,
    })
}

/// Encode one INSTREAM chunk (`u32` big-endian length + bytes).
pub fn clamd_instream_chunk(chunk: &[u8]) -> Vec<u8> {
    let mut encoded = Vec::with_capacity(4 + chunk.len());
    encoded.extend_from_slice(&(chunk.len() as u32).to_be_bytes());
    encoded.extend_from_slice(chunk);
    encoded
}

/// Encode a complete byte slice as an INSTREAM payload for helper tests.
#[allow(dead_code)]
pub fn encode_clamd_instream(payload: &[u8]) -> Vec<u8> {
    let mut encoded = Vec::new();
    encoded.extend_from_slice(CLAMD_INSTREAM_COMMAND);
    if !payload.is_empty() {
        encoded.extend_from_slice(&clamd_instream_chunk(payload));
    }
    encoded.extend_from_slice(&0u32.to_be_bytes());
    encoded
}

/// Parse a clamd response (`stream: OK`, `stream: <name> FOUND`, errors).
pub fn parse_clamd_response(response: &[u8]) -> ScanFinding {
    let text = String::from_utf8_lossy(response);
    let first = text.split('\0').next().unwrap_or("").trim();
    if first.is_empty() {
        return ScanFinding::Failed("clamd returned an empty response".to_string());
    }
    if first.ends_with(" OK") || first.eq_ignore_ascii_case("OK") {
        return ScanFinding::Clean;
    }
    if first.ends_with("FOUND") {
        return ScanFinding::Infected(first.to_string());
    }
    ScanFinding::Failed(format!("clamd returned an unexpected response: {first}"))
}

fn clamd_exchange<S: Read + Write>(mut stream: S, file: &mut File) -> std::io::Result<Vec<u8>> {
    stream.write_all(CLAMD_INSTREAM_COMMAND)?;
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        stream.write_all(&clamd_instream_chunk(&buffer[..read]))?;
    }
    stream.write_all(&0u32.to_be_bytes())?;
    stream.flush()?;
    let mut response = Vec::new();
    let mut reply = [0u8; 1024];
    loop {
        match stream.read(&mut reply) {
            Ok(0) => break,
            Ok(read) => {
                response.extend_from_slice(&reply[..read]);
                if response.contains(&0) || response.contains(&b'\n') {
                    break;
                }
            }
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                break;
            }
            Err(error) => return Err(error),
        }
    }
    Ok(response)
}

fn run_clamd_scan(endpoint: Option<&str>, path: &Path, policy_timeout: Duration) -> ScanFinding {
    let Some(endpoint) = endpoint.map(str::trim).filter(|value| !value.is_empty()) else {
        return ScanFinding::Failed("clamd endpoint is not configured".to_string());
    };
    let endpoint = match parse_clamd_endpoint(endpoint) {
        Ok(endpoint) => endpoint,
        Err(error) => return ScanFinding::Failed(error),
    };
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(error) => {
            return ScanFinding::Failed(format!("could not open file for clamd: {error}"))
        }
    };
    // Let the worker's policy deadline fire first so the configured
    // timeout_verdict applies instead of a backend-only failure. The socket
    // timeout still bounds a detached checker thread after a timeout verdict.
    let socket_timeout = Some(policy_timeout.saturating_add(Duration::from_secs(1)));
    let result = match endpoint {
        ClamdEndpoint::Tcp { host, port } => match TcpStream::connect((host.as_str(), port)) {
            Ok(stream) => {
                let _ = stream.set_read_timeout(socket_timeout);
                let _ = stream.set_write_timeout(socket_timeout);
                clamd_exchange(stream, &mut file)
            }
            Err(error) => {
                return ScanFinding::Failed(format!(
                    "could not connect to clamd at {host}:{port}: {error}"
                ))
            }
        },
        ClamdEndpoint::Unix(path) => {
            #[cfg(unix)]
            {
                use std::os::unix::net::UnixStream;
                match UnixStream::connect(&path) {
                    Ok(stream) => {
                        let _ = stream.set_read_timeout(socket_timeout);
                        let _ = stream.set_write_timeout(socket_timeout);
                        clamd_exchange(stream, &mut file)
                    }
                    Err(error) => {
                        return ScanFinding::Failed(format!(
                            "could not connect to clamd socket {}: {error}",
                            path.display()
                        ))
                    }
                }
            }
            #[cfg(not(unix))]
            {
                let _ = path;
                return ScanFinding::Failed(
                    "clamd unix socket endpoints are unavailable on this platform".to_string(),
                );
            }
        }
    };
    match result {
        Ok(response) => parse_clamd_response(&response),
        Err(error) => ScanFinding::Failed(format!("clamd exchange failed: {error}")),
    }
}

/// Real platform backend driven by `PlatformScanMode`.
pub struct PlatformScanBackend {
    mode: PlatformScanMode,
    timeout: Duration,
}

impl PlatformScanBackend {
    #[allow(dead_code)]
    pub fn new(mode: PlatformScanMode) -> Self {
        Self {
            mode,
            timeout: Duration::from_secs(15),
        }
    }

    pub fn with_timeout(mode: PlatformScanMode, timeout: Duration) -> Self {
        Self { mode, timeout }
    }
}

impl ScanBackend for PlatformScanBackend {
    fn scan(&self, path: &Path) -> ScanFinding {
        match &self.mode {
            PlatformScanMode::None
            | PlatformScanMode::MacOsQuarantine
            | PlatformScanMode::WindowsMotw => ScanFinding::Clean,
            PlatformScanMode::WindowsDefender { command } => {
                run_defender_scan(command.as_deref(), path)
            }
            PlatformScanMode::LinuxClamd { endpoint } => {
                run_clamd_scan(endpoint.as_deref(), path, self.timeout)
            }
        }
    }

    fn apply_hook(&self, path: &Path) -> Result<(), String> {
        match &self.mode {
            PlatformScanMode::MacOsQuarantine => apply_macos_quarantine_xattr(path),
            PlatformScanMode::WindowsMotw => write_windows_motw(path),
            PlatformScanMode::None
            | PlatformScanMode::WindowsDefender { .. }
            | PlatformScanMode::LinuxClamd { .. } => Ok(()),
        }
    }
}

enum ScanCommand {
    Job(ScanJob),
    Cleanup(Vec<PathBuf>),
    Shutdown,
}

/// Background coordinator with crossbeam job/event channels.
pub struct DownloadScanWorker {
    sender: Sender<ScanCommand>,
    cancel: Arc<AtomicBool>,
    finalize_gate: Arc<Mutex<()>>,
    unavailable: Option<String>,
    join: Option<JoinHandle<()>>,
    done: crossbeam_channel::Receiver<()>,
}

impl DownloadScanWorker {
    /// Spawn the named coordinator thread with production platform backends.
    pub fn new(event_sender: BrowserEventSender) -> Self {
        Self::new_with_backend(event_sender, None)
    }

    /// Spawn the coordinator with an injectable backend seam used by tests and
    /// deterministic fixtures.
    pub fn new_with_backend(
        event_sender: BrowserEventSender,
        backend_override: Option<Arc<dyn ScanBackend>>,
    ) -> Self {
        let (sender, receiver) = unbounded::<ScanCommand>();
        let (done_sender, done) = crossbeam_channel::bounded(1);
        let cancel = Arc::new(AtomicBool::new(false));
        let finalize_gate = Arc::new(Mutex::new(()));
        let worker_cancel = Arc::clone(&cancel);
        let worker_gate = Arc::clone(&finalize_gate);
        let worker_backend = backend_override.clone();
        let spawned = thread::Builder::new()
            .name("kasumi-download-scan".to_string())
            .spawn(move || {
                run_coordinator(
                    receiver,
                    event_sender,
                    worker_cancel,
                    worker_gate,
                    worker_backend,
                    done_sender,
                )
            });
        let (join, unavailable) = match spawned {
            Ok(handle) => (Some(handle), None),
            Err(error) => {
                tracing::error!("Could not start download scan worker thread: {error}");
                (None, Some(format!("could not start scan worker: {error}")))
            }
        };
        Self {
            sender,
            cancel,
            finalize_gate,
            unavailable,
            join,
            done,
        }
    }

    /// Test seam: simulate a coordinator thread spawn failure so callers can
    /// verify fail-closed Blocked handling.
    #[cfg(test)]
    pub fn spawn_failed_for_tests(reason: &str) -> Self {
        let (sender, _receiver) = unbounded::<ScanCommand>();
        let (_done_sender, done) = crossbeam_channel::bounded(1);
        Self {
            sender,
            cancel: Arc::new(AtomicBool::new(true)),
            finalize_gate: Arc::new(Mutex::new(())),
            unavailable: Some(reason.to_string()),
            join: None,
            done,
        }
    }

    /// Queue a scan job without blocking; the worker thread runs the backend.
    pub fn submit(&self, job: ScanJob) -> Result<(), String> {
        if let Some(reason) = &self.unavailable {
            return Err(reason.clone());
        }
        if self.cancel.load(Ordering::SeqCst) {
            return Err("download scan worker is shutting down".to_string());
        }
        self.sender
            .send(ScanCommand::Job(job))
            .map_err(|error| format!("download scan worker unavailable: {error}"))
    }

    /// Remove files asynchronously on the worker thread (or a one-off cleanup
    /// thread if the worker is unavailable/shutting down). UI callers never
    /// unlink user/final/quarantine paths synchronously.
    pub fn cleanup_paths(&self, paths: Vec<PathBuf>) {
        let paths: Vec<PathBuf> = paths
            .into_iter()
            .filter(|path| !path.as_os_str().is_empty())
            .collect();
        if paths.is_empty() {
            return;
        }
        if self.unavailable.is_none()
            && !self.cancel.load(Ordering::SeqCst)
            && self
                .sender
                .send(ScanCommand::Cleanup(paths.clone()))
                .is_ok()
        {
            return;
        }
        let _ = thread::Builder::new()
            .name("kasumi-download-cleanup".to_string())
            .spawn(move || {
                for path in paths {
                    let _ = std::fs::remove_file(path);
                }
            });
    }

    /// Stop accepting/finalizing work promptly and join the coordinator with a
    /// bounded wait. No finalize can occur after this returns: the coordinator
    /// polls cancellation during scans and checks the shutdown flag under the
    /// finalize gate immediately before moving a file to its final path.
    pub fn shutdown(&mut self) {
        self.cancel.store(true, Ordering::SeqCst);
        let _ = self.sender.send(ScanCommand::Shutdown);
        if self.done.recv_timeout(Duration::from_secs(2)).is_ok() {
            if let Some(join) = self.join.take() {
                let _ = join.join();
            }
        } else {
            tracing::warn!("Download scan worker did not stop within the shutdown bound");
            self.join.take();
        }
        // If a finalize started before cancellation, wait for it to finish so
        // shutdown never returns while a final move is still in progress.
        match self.finalize_gate.lock() {
            Ok(_guard) => {}
            Err(poisoned) => drop(poisoned.into_inner()),
        }
    }
}

impl Drop for DownloadScanWorker {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::SeqCst);
        let _ = self.sender.send(ScanCommand::Shutdown);
    }
}

fn run_coordinator(
    receiver: crossbeam_channel::Receiver<ScanCommand>,
    event_sender: BrowserEventSender,
    cancel: Arc<AtomicBool>,
    finalize_gate: Arc<Mutex<()>>,
    backend_override: Option<Arc<dyn ScanBackend>>,
    done: crossbeam_channel::Sender<()>,
) {
    while let Ok(command) = receiver.recv() {
        match command {
            ScanCommand::Shutdown => break,
            ScanCommand::Cleanup(paths) => {
                for path in paths {
                    let _ = std::fs::remove_file(path);
                }
            }
            ScanCommand::Job(job) => {
                let outcome = process_scan_job(
                    &job,
                    backend_override.as_ref(),
                    &cancel,
                    &finalize_gate,
                    &event_sender,
                );
                let _ = event_sender.send(BrowserEvent::DownloadScanCompleted {
                    download_id: job.download_id,
                    generation: job.generation,
                    outcome,
                });
            }
        }
    }
    let _ = done.send(());
}

fn move_final_into_quarantine(job: &ScanJob) -> Result<(), String> {
    if let Some(parent) = job.quarantine_path.parent() {
        crate::config::create_private_dir_all(parent).map_err(|error| {
            format!(
                "could not prepare quarantine directory {}: {error}",
                parent.display()
            )
        })?;
    }
    if job.quarantine_path.exists() {
        let _ = std::fs::remove_file(&job.quarantine_path);
    }
    match std::fs::rename(&job.final_path, &job.quarantine_path) {
        Ok(()) => Ok(()),
        Err(rename_error) => {
            if let Err(copy_error) = std::fs::copy(&job.final_path, &job.quarantine_path) {
                return Err(format!(
                    "could not move Save-As download into quarantine: {rename_error}; copy fallback failed: {copy_error}"
                ));
            }
            if let Err(remove_error) = std::fs::remove_file(&job.final_path) {
                let _ = std::fs::remove_file(&job.quarantine_path);
                return Err(format!(
                    "could not remove Save-As source after quarantining: {remove_error}"
                ));
            }
            Ok(())
        }
    }
}

fn remove_job_paths(job: &ScanJob) {
    let _ = std::fs::remove_file(&job.quarantine_path);
    let _ = std::fs::remove_file(&job.final_path);
}

fn canceled_outcome(job: &ScanJob, worker_cancel: &AtomicBool) -> Option<DownloadScanOutcome> {
    if job.cancel_token.load(Ordering::SeqCst) {
        remove_job_paths(job);
        return Some(DownloadScanOutcome::Blocked {
            reason: "scan cancelled".to_string(),
        });
    }
    if worker_cancel.load(Ordering::SeqCst) {
        return Some(DownloadScanOutcome::Blocked {
            reason: "scan cancelled during shutdown".to_string(),
        });
    }
    None
}

fn process_scan_job(
    job: &ScanJob,
    backend_override: Option<&Arc<dyn ScanBackend>>,
    worker_cancel: &AtomicBool,
    finalize_gate: &Mutex<()>,
    event_sender: &BrowserEventSender,
) -> DownloadScanOutcome {
    if job.source_at_final {
        // Always move Save-As bytes into quarantine before honoring any
        // cancellation; on move failure remove the final path fail-closed.
        if let Err(reason) = move_final_into_quarantine(job) {
            let _ = std::fs::remove_file(&job.quarantine_path);
            let _ = std::fs::remove_file(&job.final_path);
            tracing::error!(
                "Download {} could not be moved into quarantine: {reason}",
                job.download_id
            );
            return DownloadScanOutcome::Blocked { reason };
        }
        if !job.cancel_token.load(Ordering::SeqCst) && !worker_cancel.load(Ordering::SeqCst) {
            let _ = event_sender.send(BrowserEvent::DownloadScanQuarantined {
                download_id: job.download_id,
                generation: job.generation,
            });
        }
    }
    if let Some(outcome) = canceled_outcome(job, worker_cancel) {
        return outcome;
    }

    let metadata = match std::fs::metadata(&job.quarantine_path) {
        Ok(metadata) => metadata,
        Err(error) => {
            if let Some(outcome) = canceled_outcome(job, worker_cancel) {
                return outcome;
            }
            return DownloadScanOutcome::Blocked {
                reason: format!(
                    "could not read quarantined file metadata {}: {error}",
                    job.quarantine_path.display()
                ),
            };
        }
    };
    let backend: Arc<dyn ScanBackend> = match backend_override {
        Some(backend) => Arc::clone(backend),
        None => Arc::new(PlatformScanBackend::with_timeout(
            job.policy.platform_mode.clone(),
            job.policy.timeout,
        )),
    };

    let (decision, reason) = if metadata.len() > job.policy.max_scan_bytes {
        (
            job.policy.large_file_verdict,
            format!(
                "file size {} bytes exceeds scan limit of {} bytes",
                metadata.len(),
                job.policy.max_scan_bytes
            ),
        )
    } else {
        match run_backend_scan(
            Arc::clone(&backend),
            &job.quarantine_path,
            job.policy.timeout,
            worker_cancel,
            &job.cancel_token,
        ) {
            BackendScanResult::Finding(ScanFinding::Clean) => {
                (ScanDecision::Allow, "clean".to_string())
            }
            BackendScanResult::Finding(ScanFinding::Infected(detail)) => {
                (ScanDecision::Block, format!("infected: {detail}"))
            }
            BackendScanResult::Finding(ScanFinding::Failed(detail)) => {
                (ScanDecision::Block, format!("scan failed: {detail}"))
            }
            BackendScanResult::Timeout => (
                job.policy.timeout_verdict,
                format!("scan timed out after {:?}", job.policy.timeout),
            ),
            BackendScanResult::SpawnFailed(detail) => {
                (ScanDecision::Block, format!("scan unavailable: {detail}"))
            }
            BackendScanResult::Cancelled => {
                return canceled_outcome(job, worker_cancel).unwrap_or(
                    DownloadScanOutcome::Blocked {
                        reason: "scan cancelled".to_string(),
                    },
                );
            }
        }
    };
    if decision == ScanDecision::Block {
        if let Some(outcome) = canceled_outcome(job, worker_cancel) {
            return outcome;
        }
        return DownloadScanOutcome::Blocked { reason };
    }
    if let Some(outcome) = canceled_outcome(job, worker_cancel) {
        return outcome;
    }
    if let Err(error) = backend.apply_hook(&job.quarantine_path) {
        if let Some(outcome) = canceled_outcome(job, worker_cancel) {
            return outcome;
        }
        return DownloadScanOutcome::Blocked {
            reason: format!("platform hook failed: {error}"),
        };
    }
    if let Some(outcome) = canceled_outcome(job, worker_cancel) {
        return outcome;
    }

    // Hold the finalize gate across the cancellation re-check and the move so
    // shutdown cannot return while finalization is in flight, and cancellation
    // cannot race past the check into finalize.
    let guard = match finalize_gate.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    if let Some(outcome) = canceled_outcome(job, worker_cancel) {
        drop(guard);
        return outcome;
    }
    let hook = |path: &Path| backend.apply_hook(path);
    let result = finalize_staged_file_with_hook(
        &job.quarantine_path,
        &job.final_path,
        job.allow_replace,
        Some(&hook),
    );
    drop(guard);
    match result {
        Ok(()) => DownloadScanOutcome::Allowed,
        Err(StagedFinalizeError::Hook(error)) => DownloadScanOutcome::Blocked {
            reason: format!("platform hook failed: {error}"),
        },
        Err(StagedFinalizeError::Io(error)) => DownloadScanOutcome::FinalizeFailed {
            reason: format!(
                "could not finalize quarantined file into {}: {error}",
                job.final_path.display()
            ),
        },
    }
}

enum BackendScanResult {
    Finding(ScanFinding),
    Timeout,
    SpawnFailed(String),
    Cancelled,
}

fn run_backend_scan(
    backend: Arc<dyn ScanBackend>,
    path: &Path,
    timeout: Duration,
    worker_cancel: &AtomicBool,
    job_cancel: &AtomicBool,
) -> BackendScanResult {
    let (sender, receiver) = crossbeam_channel::bounded(1);
    let scan_path = path.to_path_buf();
    let spawned = thread::Builder::new()
        .name("kasumi-download-scan-check".to_string())
        .spawn(move || {
            let finding = backend.scan(&scan_path);
            let _ = sender.send(finding);
        });
    if let Err(error) = spawned {
        return BackendScanResult::SpawnFailed(error.to_string());
    }
    let deadline = Instant::now() + timeout;
    loop {
        if worker_cancel.load(Ordering::SeqCst) || job_cancel.load(Ordering::SeqCst) {
            return BackendScanResult::Cancelled;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return BackendScanResult::Timeout;
        }
        match receiver.recv_timeout(remaining.min(Duration::from_millis(20))) {
            Ok(finding) => return BackendScanResult::Finding(finding),
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => {
                return BackendScanResult::Finding(ScanFinding::Failed(
                    "scan thread ended without a result".to_string(),
                ))
            }
        }
    }
}

#[cfg(test)]
#[path = "download_scan/tests.rs"]
mod tests;
