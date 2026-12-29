//! Native segmented HTTP downloader.
//!
//! CEF resolves the configured download destination, then Kasumi cancels the
//! CEF copy and takes over with `cef::Urlrequest` HTTP Range segments. All data
//! events are forwarded to the main UI thread; disk I/O happens on a dedicated
//! worker thread, so no CEF callback ever blocks on SQLite or the filesystem.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use cef::*;
use crossbeam_channel::{unbounded, Receiver, Sender};

use crate::config::PARALLEL_DOWNLOAD_MIN_BYTES;
use crate::events::{BrowserEvent, BrowserEventSender, ParallelDownloadEvent};

/// Inclusive byte range assigned to one native HTTP request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SegmentRange {
    pub start: i64,
    pub end: i64,
}

/// Split a known content length into balanced ranges. Small files use a single
/// request; otherwise the fan-out is capped by `PARALLEL_DOWNLOAD_SEGMENTS`.
pub fn plan_segments(total_bytes: i64, max_segments: u8) -> Vec<SegmentRange> {
    if total_bytes <= 0 || max_segments == 0 {
        return Vec::new();
    }
    let count = (max_segments as i64).min(total_bytes).max(1) as usize;
    let chunk = total_bytes / count as i64;
    let remainder = total_bytes % count as i64;

    let mut ranges = Vec::with_capacity(count);
    let mut cursor = 0_i64;
    for index in 0..count {
        let length = chunk + if index < remainder as usize { 1 } else { 0 };
        if length <= 0 {
            break;
        }
        ranges.push(SegmentRange {
            start: cursor,
            end: cursor + length - 1,
        });
        cursor += length;
    }
    ranges
}

/// Parse `Content-Range: bytes start-end/total` into its range and total.
pub fn parse_content_range_parts(value: &str) -> Option<(i64, i64, Option<i64>)> {
    let value = value.trim();
    let rest = value.strip_prefix("bytes ")?;
    let (range, total) = rest.split_once('/')?;
    let (start, end) = range.split_once('-')?;
    let start = start.trim().parse::<i64>().ok()?;
    let end = end.trim().parse::<i64>().ok()?;
    let total = if total.trim() == "*" {
        None
    } else {
        Some(total.trim().parse::<i64>().ok()?)
    };
    (start >= 0 && end >= start).then_some((start, end, total))
}

/// Parse `Content-Range: bytes 0-0/1234` into the total resource length.
pub fn parse_content_range(value: &str) -> Option<i64> {
    parse_content_range_parts(value)
        .and_then(|(_, _, total)| total)
        .filter(|total| *total > 0)
}

/// Parse a plain `Content-Length` header.
pub fn parse_content_length(value: &str) -> Option<i64> {
    value.trim().parse::<i64>().ok().filter(|len| *len > 0)
}

/// Only byte-capable servers get multiple segments. HEAD is not universally
/// supported, so a missing header still allows a single native GET.
pub fn supports_byte_ranges(value: &str) -> bool {
    value
        .split(',')
        .any(|part| part.trim().eq_ignore_ascii_case("bytes"))
}

/// Decide whether a HEAD probe should fan out or use one request.
pub fn should_parallelize(status: i32, supports_ranges: bool, total_bytes: i64) -> bool {
    (200..300).contains(&status) && supports_ranges && total_bytes >= PARALLEL_DOWNLOAD_MIN_BYTES
}

/// A ranged GET must return `206 Partial Content`; a plain GET accepts any
/// success code. This prevents a server ignoring `Range` from being treated as
/// a valid segment.
pub fn segment_status_is_success(status: i32, ranged: bool) -> bool {
    if ranged {
        status == 206
    } else {
        (200..300).contains(&status)
    }
}

/// Maximum UTF-8 length of a sanitized download filename. Keeping headroom
/// under common filesystem limits prevents finalization failures and avoids
/// path-length attacks from an oversized Content-Disposition name.
const MAX_SAFE_FILE_NAME_BYTES: usize = 200;

fn is_bidi_or_format_char(ch: char) -> bool {
    matches!(
        ch as u32,
        0x00AD
            | 0x061C
            | 0x180E
            | 0x200B..=0x200F
            | 0x202A..=0x202E
            | 0x2060..=0x2064
            | 0x2066..=0x206F
            | 0xFEFF
            | 0xFFF9..=0xFFFB
            | 0xE0001
            | 0xE0020..=0xE007F
    )
}

fn truncate_file_name(name: &str) -> String {
    if name.len() <= MAX_SAFE_FILE_NAME_BYTES {
        return name.to_string();
    }
    let extension = Path::new(name)
        .extension()
        .and_then(|value| value.to_str())
        .filter(|extension| !extension.is_empty() && extension.len() <= 32);
    let suffix = extension
        .map(|extension| format!(".{extension}"))
        .unwrap_or_default();
    let stem = Path::new(name)
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or("download");
    let budget = MAX_SAFE_FILE_NAME_BYTES.saturating_sub(suffix.len());
    let mut truncated_stem = String::new();
    for ch in stem.chars() {
        if truncated_stem.len() + ch.len_utf8() > budget {
            break;
        }
        truncated_stem.push(ch);
    }
    truncated_stem = truncated_stem
        .trim_end_matches(|ch| ch == '.' || ch == ' ')
        .to_string();
    if truncated_stem.is_empty() {
        truncated_stem = "download".to_string();
    }
    format!("{truncated_stem}{suffix}")
}

/// Strip directory components and unsafe/ambiguous characters from a
/// server-provided name. Windows reserved device names, alternate-data-stream
/// colons, trailing dots/spaces, control and bidi/format characters and shell
/// metacharacters are neutralized on every platform, and the result is length
/// bounded.
pub fn safe_file_name(name: &str) -> String {
    let trimmed = name.trim();
    let base = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed).trim();
    let sanitized: String = base
        .chars()
        .map(|ch| {
            if ch.is_control()
                || is_bidi_or_format_char(ch)
                || matches!(
                    ch,
                    '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' | '&' | '%' | '^' | '!'
                )
            {
                '_'
            } else {
                ch
            }
        })
        .collect();
    let mut cleaned = truncate_file_name(
        &sanitized
            .trim_end_matches(|ch| ch == '.' || ch == ' ')
            .to_string(),
    );
    cleaned = cleaned
        .trim_end_matches(|ch| ch == '.' || ch == ' ')
        .to_string();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        cleaned = "download".to_string();
    }
    let stem = cleaned.split('.').next().unwrap_or("").to_ascii_uppercase();
    let reserved = matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$" | "CLOCK$"
    ) || ((stem.starts_with("COM") || stem.starts_with("LPT"))
        && stem.len() == 4
        && stem.as_bytes()[3].is_ascii_digit());
    if reserved {
        cleaned.insert(0, '_');
    }
    cleaned
}

#[cfg(test)]
pub fn part_path_for(final_path: &Path) -> PathBuf {
    PathBuf::from(format!("{}.kasumi.part", final_path.display()))
}

/// Unique temporary path per download so concurrent same-name downloads can
/// never truncate or finalize each other's in-progress data.
pub fn part_path_for_id(final_path: &Path, download_id: u32) -> PathBuf {
    let file_name = final_path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("download");
    let unique = format!(".{file_name}.{download_id}.kasumi.part");
    match final_path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(unique),
        _ => PathBuf::from(unique),
    }
}

/// HTTP(S) downloads can be segmented. CEF keeps ownership of exotic schemes
/// such as `blob:`, `data:`, and `file:`.
pub fn is_segmentable_url(url: &str) -> bool {
    matches!(
        url::Url::parse(url),
        Ok(parsed) if matches!(parsed.scheme(), "http" | "https")
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RequestKind {
    Probe,
    Segment { index: u8, ranged: bool },
}

/// Validate that a ranged response body's `Content-Range` matches the
/// requested segment and the total length learned by the probe. A mismatched
/// or wildcard total must not be accepted as a valid partial body.
pub fn segment_body_matches(
    content_range: &str,
    segment_start: i64,
    expected_len: i64,
    expected_total: i64,
    received: i64,
) -> bool {
    let Some((start, end, total)) = parse_content_range_parts(content_range) else {
        return false;
    };
    if start != segment_start
        || expected_len <= 0
        || end != segment_start + expected_len - 1
        || received != expected_len
    {
        return false;
    }
    match total {
        Some(total) if total > end => expected_total <= 0 || total == expected_total,
        _ => false,
    }
}

// URLRequest client for the probe and each segment. It only copies bytes into
// owned events; the `Urlrequest` handle itself lives on the UI thread.
wrap_urlrequest_client! {
    pub struct SegmentRequestClient {
        event_sender: BrowserEventSender,
        download_id: u32,
        generation: u64,
        kind: RequestKind,
        segment_start: i64,
        expected_len: i64,
        expected_total: i64,
        received: std::cell::Cell<i64>,
    }

    impl UrlrequestClient {
        fn on_request_complete(&self, request: Option<&mut Urlrequest>) {
            let Some(request) = request else {
                return;
            };
            let succeeded = request.request_status() == UrlrequestStatus::SUCCESS;
            let response = request.response();
            let status = response.as_ref().map(|value| value.status()).unwrap_or(0);

            match self.kind {
                RequestKind::Probe => {
                    let (accept_ranges, content_range, content_length, final_url) = response
                        .as_ref()
                        .map(|value| {
                            (
                                CefString::from(&value.header_by_name(Some(&CefString::from(
                                    "Accept-Ranges",
                                ))))
                                .to_string(),
                                CefString::from(&value.header_by_name(Some(&CefString::from(
                                    "Content-Range",
                                ))))
                                .to_string(),
                                CefString::from(&value.header_by_name(Some(&CefString::from(
                                    "Content-Length",
                                ))))
                                .to_string(),
                                CefString::from(&value.url()).to_string(),
                            )
                        })
                        .unwrap_or_default();
                    let total_bytes = parse_content_range(&content_range)
                        .or_else(|| parse_content_length(&content_length))
                        .unwrap_or(0);
                    let _ = self.event_sender.send(BrowserEvent::ParallelDownload(
                        ParallelDownloadEvent::ProbeResult {
                            download_id: self.download_id,
                            generation: self.generation,
                            status: if succeeded { status } else { -1 },
                            supports_ranges: supports_byte_ranges(&accept_ranges),
                            total_bytes,
                            final_url,
                        },
                    ));
                }
                RequestKind::Segment { index, ranged } => {
                    // A ranged request must actually return a partial body with
                    // a Content-Range matching the requested segment, and the
                    // byte count must match the range length. Otherwise a short
                    // or misaligned 206 could be marked complete and leave
                    // preallocated zeros in the final file.
                    let content_range = response
                        .as_ref()
                        .map(|value| {
                            CefString::from(&value.header_by_name(Some(&CefString::from(
                                "Content-Range",
                            ))))
                            .to_string()
                        })
                        .unwrap_or_default();
                    let received = self.received.get();
                    let body_ok = if ranged {
                        segment_body_matches(
                            &content_range,
                            self.segment_start,
                            self.expected_len,
                            self.expected_total,
                            received,
                        )
                    } else {
                        self.expected_len <= 0 || received == self.expected_len
                    };
                    // A ranged request must actually return a partial body.
                    // If the server ignored `Range`, restarting as one plain
                    // GET avoids writing overlapping copies of the full file.
                    let success =
                        succeeded && segment_status_is_success(status, ranged) && body_ok;
                    let _ = self.event_sender.send(BrowserEvent::ParallelDownload(
                        ParallelDownloadEvent::SegmentComplete {
                            download_id: self.download_id,
                            generation: self.generation,
                            segment_index: index,
                            received,
                            success,
                        },
                    ));
                }
            }
        }

        fn on_download_data(
            &self,
            _request: Option<&mut Urlrequest>,
            data: *const u8,
            data_length: usize,
        ) {
            let RequestKind::Segment { index, .. } = self.kind else {
                return;
            };
            if data.is_null() || data_length == 0 {
                return;
            }
            let bytes: Arc<[u8]> = unsafe { std::slice::from_raw_parts(data, data_length) }
                .to_vec()
                .into();
            let offset = self.segment_start + self.received.get();
            self.received.set(self.received.get() + data_length as i64);
            let _ = self.event_sender.send(BrowserEvent::ParallelDownload(
                ParallelDownloadEvent::SegmentData {
                    download_id: self.download_id,
                    generation: self.generation,
                    segment_index: index,
                    offset,
                    bytes,
                },
            ));
        }
    }
}

fn new_request(
    url: &str,
    method: &str,
    range: Option<SegmentRange>,
    client: &mut UrlrequestClient,
    request_context: Option<&mut RequestContext>,
) -> Option<Urlrequest> {
    let mut request = request_create()?;
    request.set_url(Some(&CefString::from(url)));
    request.set_method(Some(&CefString::from(method)));
    if let Some(range) = range {
        let header = format!("bytes={}-{}", range.start, range.end);
        request.set_header_by_name(
            Some(&CefString::from("Range")),
            Some(&CefString::from(header.as_str())),
            1,
        );
    }
    urlrequest_create(Some(&mut request), Some(client), request_context)
}

/// Start a lightweight HEAD probe to learn length and Range support.
pub fn start_probe(
    event_sender: &BrowserEventSender,
    download_id: u32,
    generation: u64,
    url: &str,
    mut request_context: RequestContext,
) -> Option<Urlrequest> {
    let mut client = SegmentRequestClient::new(
        event_sender.clone(),
        download_id,
        generation,
        RequestKind::Probe,
        0,
        -1,
        -1,
        std::cell::Cell::new(0),
    );
    new_request(url, "HEAD", None, &mut client, Some(&mut request_context))
}

/// Start a single segment. Passing a range for every segment (including a
/// whole-file range when ranges are unsupported) keeps the data path uniform.
pub fn start_segment(
    event_sender: &BrowserEventSender,
    download_id: u32,
    generation: u64,
    url: &str,
    segment: SegmentRange,
    index: u8,
    expected_total: i64,
    mut request_context: RequestContext,
    ranged: bool,
) -> Option<Urlrequest> {
    let expected_len = if segment.end >= segment.start {
        segment.end - segment.start + 1
    } else {
        -1
    };
    let mut client = SegmentRequestClient::new(
        event_sender.clone(),
        download_id,
        generation,
        RequestKind::Segment { index, ranged },
        segment.start,
        expected_len,
        expected_total,
        std::cell::Cell::new(0),
    );
    new_request(
        url,
        "GET",
        ranged.then_some(segment),
        &mut client,
        Some(&mut request_context),
    )
    .or_else(|| {
        tracing::warn!(
            "Could not create URL request for segment {index} of download {download_id}"
        );
        None
    })
}

#[derive(Debug)]
enum WriterCommand {
    Start {
        download_id: u32,
        part_path: PathBuf,
        final_path: PathBuf,
        total_bytes: i64,
        truncate: bool,
        allow_replace: bool,
    },
    Write {
        download_id: u32,
        offset: i64,
        bytes: Arc<[u8]>,
    },
    Flush {
        download_id: u32,
    },
    Finish {
        download_id: u32,
    },
    Cancel {
        download_id: u32,
    },
    Shutdown,
}

struct OpenDownload {
    file: Option<File>,
    part_path: PathBuf,
    final_path: PathBuf,
    total_bytes: i64,
    /// Merged, non-overlapping byte ranges successfully written so far.
    covered: Vec<(i64, i64)>,
    allow_replace: bool,
    error: bool,
}

impl OpenDownload {
    fn record_coverage(&mut self, offset: i64, len: i64) {
        if len <= 0 {
            return;
        }
        let Some(end) = offset.checked_add(len) else {
            self.error = true;
            return;
        };
        if offset < 0 || (self.total_bytes > 0 && end > self.total_bytes) {
            self.error = true;
            return;
        }
        // Parallel segments must be disjoint; an overlap indicates a
        // corrupted/restarted request batch.
        if self
            .covered
            .iter()
            .any(|&(existing_start, existing_end)| offset < existing_end && existing_start < end)
        {
            self.error = true;
            return;
        }
        let mut idx = self
            .covered
            .partition_point(|&(_, existing_end)| existing_end <= offset);
        self.covered.insert(idx, (offset, end));
        if idx > 0 && self.covered[idx - 1].1 == self.covered[idx].0 {
            self.covered[idx - 1].1 = self.covered[idx].1;
            self.covered.remove(idx);
            idx -= 1;
        }
        if idx + 1 < self.covered.len() && self.covered[idx].1 == self.covered[idx + 1].0 {
            self.covered[idx].1 = self.covered[idx + 1].1;
            self.covered.remove(idx + 1);
        }
    }

    fn coverage_is_complete(&self) -> bool {
        if self.total_bytes > 0 {
            self.covered.len() == 1
                && self.covered[0].0 == 0
                && self.covered[0].1 == self.total_bytes
        } else {
            // Unknown total: accept an empty zero-byte file or one contiguous
            // covered range starting at byte 0 (record_coverage merges adjacent
            // writes, so any gap leaves more than one interval).
            self.covered.len() <= 1 && self.covered.first().is_none_or(|range| range.0 == 0)
        }
    }
}

/// Background filesystem actor. Downloads never write from a CEF or winit
/// callback thread; commands are queued in arrival order over crossbeam.
pub struct DownloadWriter {
    sender: Sender<WriterCommand>,
    done: Receiver<()>,
    finalized: Receiver<(u32, bool)>,
}

impl DownloadWriter {
    pub fn new() -> Self {
        let (sender, receiver) = unbounded::<WriterCommand>();
        let (done_sender, done) = unbounded::<()>();
        let (finalized_sender, finalized) = unbounded::<(u32, bool)>();
        if let Err(error) = thread::Builder::new()
            .name("kasumi-download-writer".to_string())
            .spawn(move || run_writer(receiver, done_sender, finalized_sender))
        {
            tracing::warn!("Could not start download writer thread: {error}");
        }
        Self {
            sender,
            done,
            finalized,
        }
    }

    /// Drain finalize outcomes produced since the last UI tick. A failed
    /// rename must demote the row from "Completed" so the user never tries to
    /// open a file that was never written.
    pub fn take_finalized(&self) -> Vec<(u32, bool)> {
        self.finalized.try_iter().collect()
    }

    pub fn start(
        &self,
        download_id: u32,
        part_path: PathBuf,
        final_path: PathBuf,
        total_bytes: i64,
        truncate: bool,
        allow_replace: bool,
    ) {
        let _ = self.sender.send(WriterCommand::Start {
            download_id,
            part_path,
            final_path,
            total_bytes,
            truncate,
            allow_replace,
        });
    }

    pub fn write(&self, download_id: u32, offset: i64, bytes: Arc<[u8]>) {
        let _ = self.sender.send(WriterCommand::Write {
            download_id,
            offset,
            bytes,
        });
    }

    pub fn flush(&self, download_id: u32) {
        let _ = self.sender.send(WriterCommand::Flush { download_id });
    }

    pub fn finish(&self, download_id: u32) {
        let _ = self.sender.send(WriterCommand::Finish { download_id });
    }

    pub fn cancel(&self, download_id: u32) {
        let _ = self.sender.send(WriterCommand::Cancel { download_id });
    }

    /// Called once during shell shutdown. Waits briefly for queued flushes so
    /// an interrupted transfer still leaves a consistent `.kasumi.part` file.
    pub fn shutdown(&self) {
        if self.sender.send(WriterCommand::Shutdown).is_ok() {
            if let Err(error) = self.done.recv_timeout(Duration::from_secs(5)) {
                tracing::warn!("Download writer did not stop cleanly: {error}");
            }
        }
    }
}

impl Default for DownloadWriter {
    fn default() -> Self {
        Self::new()
    }
}

/// Atomically finalize an implicit download without replacing an existing
/// destination. `hard_link` fails with `AlreadyExists` if another file appears
/// at the destination during finalization, unlike a check-then-rename race.
fn finalize_without_overwrite(part_path: &Path, final_path: &Path) -> std::io::Result<()> {
    std::fs::hard_link(part_path, final_path)?;
    if let Err(error) = std::fs::remove_file(part_path) {
        tracing::warn!(
            "Finalized {:?} but could not remove temporary part {:?}: {error}",
            final_path,
            part_path
        );
    }
    Ok(())
}

/// Finalize an explicit Save-As download, replacing the path the user chose
/// after the overwrite confirmation in the native save dialog.
fn replace_destination(part_path: &Path, final_path: &Path) -> std::io::Result<()> {
    match std::fs::rename(part_path, final_path) {
        Ok(()) => Ok(()),
        #[cfg(windows)]
        Err(error) => {
            // Cross-device rename must be handed to the copy fallback before
            // touching an existing destination; deleting it first would lose
            // the user's file when the fallback later fails.
            if is_cross_device_error(&error) {
                return Err(error);
            }
            // Windows rename does not replace an existing destination file.
            if final_path.is_file() {
                std::fs::remove_file(final_path)?;
                std::fs::rename(part_path, final_path)
            } else {
                Err(error)
            }
        }
        #[cfg(not(windows))]
        Err(error) => Err(error),
    }
}

fn is_cross_device_error(error: &std::io::Error) -> bool {
    match error.raw_os_error() {
        #[cfg(unix)]
        Some(code) if code == 18 => true,
        #[cfg(windows)]
        Some(code) if code == 17 => true,
        _ => false,
    }
}

/// Failure from staged finalization, distinguishing a platform-hook failure
/// (fail closed, file remains quarantined) from an I/O/finalize race failure.
#[derive(Debug)]
pub(crate) enum StagedFinalizeError {
    Hook(String),
    Io(std::io::Error),
}

impl From<std::io::Error> for StagedFinalizeError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

/// Copy a quarantined file onto the destination filesystem through a sibling
/// staging file, then apply the same no-overwrite/replace semantics without
/// ever exposing a partially written final path. Used when the quarantine
/// directory and the user's destination are on different volumes. The platform
/// hook is re-applied to the staged destination before publishing because a
/// byte copy alone drops xattrs/alternate data streams.
fn finalize_cross_device_copy_with_hook(
    source_path: &Path,
    destination_path: &Path,
    allow_replace: bool,
    reapply_hook: Option<&dyn Fn(&Path) -> Result<(), String>>,
) -> Result<(), StagedFinalizeError> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COPY_COUNTER: AtomicU64 = AtomicU64::new(1);
    let Some(parent) = destination_path.parent() else {
        return Err(StagedFinalizeError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!(
                "final destination {} has no parent directory",
                destination_path.display()
            ),
        )));
    };
    // Open the source before creating a destination-side candidate so an
    // source-open error can never leak a `.kasumi-finalize-*.tmp` file.
    let mut source = File::open(source_path)?;
    let mut staged = None;
    for _ in 0..100 {
        let token = COPY_COUNTER.fetch_add(1, Ordering::Relaxed);
        let candidate = parent.join(format!(
            ".kasumi-finalize-{}-{token}.tmp",
            std::process::id()
        ));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(mut file) => {
                let copy_result = std::io::copy(&mut source, &mut file).and_then(|_| {
                    file.flush()?;
                    file.sync_all()
                });
                if let Err(error) = copy_result {
                    drop(file);
                    let _ = std::fs::remove_file(&candidate);
                    return Err(error.into());
                }
                drop(file);
                if let Some(hook) = reapply_hook {
                    if let Err(error) = hook(&candidate) {
                        let _ = std::fs::remove_file(&candidate);
                        return Err(StagedFinalizeError::Hook(error));
                    }
                }
                staged = Some(candidate);
                break;
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                let _ = source.seek(std::io::SeekFrom::Start(0));
                continue;
            }
            Err(error) => return Err(error.into()),
        }
    }
    let Some(staged) = staged else {
        return Err(StagedFinalizeError::Io(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "could not allocate a temporary finalization path",
        )));
    };
    let publish = if allow_replace {
        replace_destination(&staged, destination_path)
    } else {
        std::fs::hard_link(&staged, destination_path).map(|_| {
            let _ = std::fs::remove_file(&staged);
        })
    };
    if let Err(error) = publish {
        let _ = std::fs::remove_file(&staged);
        return Err(error.into());
    }
    if let Err(error) = std::fs::remove_file(source_path) {
        tracing::warn!(
            "Finalized {:?} across volumes but could not remove quarantined source {:?}: {error}",
            destination_path,
            source_path
        );
    }
    Ok(())
}

#[allow(dead_code)]
fn finalize_cross_device_copy(
    source_path: &Path,
    destination_path: &Path,
    allow_replace: bool,
) -> std::io::Result<()> {
    finalize_cross_device_copy_with_hook(source_path, destination_path, allow_replace, None)
        .map_err(|error| match error {
            StagedFinalizeError::Io(error) => error,
            StagedFinalizeError::Hook(error) => std::io::Error::other(error),
        })
}

/// Finalize a staged file (already inside quarantine) by moving it to the
/// requested destination. Implicit downloads refuse to overwrite an existing
/// destination via hard-link semantics; explicit Save-As downloads replace the
/// user-chosen path. A cross-volume failure falls back to a sibling staged copy
/// and re-applies the platform hook to that staged destination before
/// publishing. Callers must invoke this from a background worker, never a CEF
/// handler or the winit UI thread.
pub(crate) fn finalize_staged_file_with_hook(
    source_path: &Path,
    destination_path: &Path,
    allow_replace: bool,
    reapply_hook: Option<&dyn Fn(&Path) -> Result<(), String>>,
) -> Result<(), StagedFinalizeError> {
    let result = if allow_replace {
        replace_destination(source_path, destination_path)
    } else {
        finalize_without_overwrite(source_path, destination_path)
    };
    match result {
        Ok(()) => Ok(()),
        Err(error) if is_cross_device_error(&error) => finalize_cross_device_copy_with_hook(
            source_path,
            destination_path,
            allow_replace,
            reapply_hook,
        ),
        Err(error) => Err(StagedFinalizeError::Io(error)),
    }
}

/// Compatibility wrapper for callers/tests without a platform hook callback.
#[allow(dead_code)]
pub(crate) fn finalize_staged_file(
    source_path: &Path,
    destination_path: &Path,
    allow_replace: bool,
) -> std::io::Result<()> {
    finalize_staged_file_with_hook(source_path, destination_path, allow_replace, None).map_err(
        |error| match error {
            StagedFinalizeError::Io(error) => error,
            StagedFinalizeError::Hook(error) => std::io::Error::other(error),
        },
    )
}

fn run_writer(receiver: Receiver<WriterCommand>, done: Sender<()>, finalized: Sender<(u32, bool)>) {
    let mut downloads: HashMap<u32, OpenDownload> = HashMap::new();

    while let Ok(command) = receiver.recv() {
        match command {
            WriterCommand::Start {
                download_id,
                part_path,
                final_path,
                total_bytes,
                truncate,
                allow_replace,
            } => {
                let paths_valid = !final_path.as_os_str().is_empty()
                    && final_path.is_absolute()
                    && !part_path.as_os_str().is_empty()
                    && part_path.is_absolute();
                if !paths_valid {
                    tracing::warn!(
                        "Refusing download {download_id} with non-absolute paths {part_path:?} -> {final_path:?}"
                    );
                    downloads.insert(
                        download_id,
                        OpenDownload {
                            file: None,
                            part_path,
                            final_path,
                            total_bytes: total_bytes.max(0),
                            covered: Vec::new(),
                            allow_replace,
                            error: true,
                        },
                    );
                    continue;
                }
                let mut start_error = false;
                if let Some(parent) = part_path.parent() {
                    if let Err(error) = crate::config::create_private_dir_all(parent) {
                        tracing::warn!("Could not create download directory {parent:?}: {error}");
                        start_error = true;
                    }
                }
                if start_error {
                    downloads.insert(
                        download_id,
                        OpenDownload {
                            file: None,
                            part_path,
                            final_path,
                            total_bytes: total_bytes.max(0),
                            covered: Vec::new(),
                            allow_replace,
                            error: true,
                        },
                    );
                    continue;
                }
                if truncate {
                    let _ = std::fs::remove_file(&part_path);
                }
                let mut options = OpenOptions::new();
                options.create(true).write(true);
                if truncate {
                    options.truncate(true);
                }
                match options.open(&part_path) {
                    Ok(file) => {
                        let mut error = start_error;
                        if truncate && total_bytes > 0 && file.set_len(total_bytes as u64).is_err()
                        {
                            tracing::warn!("Could not preallocate native download file");
                            error = true;
                        }
                        downloads.insert(
                            download_id,
                            OpenDownload {
                                file: Some(file),
                                part_path,
                                final_path,
                                total_bytes: total_bytes.max(0),
                                covered: Vec::new(),
                                allow_replace,
                                error,
                            },
                        );
                    }
                    Err(error) => {
                        tracing::warn!("Could not open {part_path:?}: {error}");
                        // Keep an errored entry so Finish reports failure and
                        // the UI demotes the Completed row to Interrupted.
                        downloads.insert(
                            download_id,
                            OpenDownload {
                                file: None,
                                part_path,
                                final_path,
                                total_bytes: total_bytes.max(0),
                                covered: Vec::new(),
                                allow_replace,
                                error: true,
                            },
                        );
                    }
                }
            }
            WriterCommand::Write {
                download_id,
                offset,
                bytes,
            } => {
                if let Some(download) = downloads.get_mut(&download_id) {
                    if download.file.is_none() {
                        download.error = true;
                        continue;
                    }
                    if let Some(file) = download.file.as_mut() {
                        if let Err(error) = file.seek(SeekFrom::Start(offset.max(0) as u64)) {
                            tracing::warn!("Could not seek native download {download_id}: {error}");
                            download.error = true;
                            continue;
                        }
                        if let Err(error) = file.write_all(&bytes) {
                            tracing::warn!(
                                "Could not write native download {download_id}: {error}"
                            );
                            download.error = true;
                        } else {
                            download.record_coverage(offset, bytes.len() as i64);
                        }
                    }
                }
            }
            WriterCommand::Flush { download_id } => {
                if let Some(download) = downloads.get_mut(&download_id) {
                    let flush_error = match download.file.as_mut() {
                        Some(file) => file.flush().map_err(|error| {
                            tracing::warn!(
                                "Could not flush native download {download_id}: {error}"
                            );
                            error
                        }),
                        None => Ok(()),
                    };
                    if flush_error.is_err() {
                        download.error = true;
                    }
                }
            }
            WriterCommand::Finish { download_id } => {
                if let Some(mut download) = downloads.remove(&download_id) {
                    drop(download.file.take());
                    let coverage_ok = download.coverage_is_complete();
                    let mut finalized_ok = !download.error && coverage_ok;
                    if finalized_ok {
                        let finalize = if download.allow_replace {
                            replace_destination(&download.part_path, &download.final_path)
                        } else {
                            finalize_without_overwrite(&download.part_path, &download.final_path)
                        };
                        if let Err(error) = finalize {
                            tracing::warn!(
                                "Could not finalize {:?} from {:?}: {error}",
                                download.final_path,
                                download.part_path
                            );
                            finalized_ok = false;
                        }
                    } else {
                        tracing::warn!(
                            "Download {download_id} failed finalization (coverage complete: {}, writer error: {})",
                            coverage_ok,
                            download.error
                        );
                    }
                    let _ = finalized.send((download_id, finalized_ok));
                }
            }
            WriterCommand::Cancel { download_id } => {
                if let Some(mut download) = downloads.remove(&download_id) {
                    drop(download.file.take());
                    let _ = std::fs::remove_file(&download.part_path);
                }
            }
            WriterCommand::Shutdown => {
                for download in downloads.values_mut() {
                    if let Some(file) = download.file.as_mut() {
                        let _ = file.flush();
                    }
                }
                break;
            }
        }
    }
    let _ = done.send(());
}

#[cfg(test)]
#[path = "parallel_download/tests.rs"]
mod tests;
