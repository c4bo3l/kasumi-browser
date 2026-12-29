use super::*;
use crate::events::QueuedBrowserEvent;
use std::sync::atomic::AtomicUsize;
use std::sync::Mutex;

struct TestBackend {
    finding: ScanFinding,
    hook_result: Result<(), String>,
    delay: Duration,
    scan_calls: AtomicUsize,
    hook_calls: AtomicUsize,
    scan_threads: Mutex<Vec<String>>,
    slow_marker: Option<String>,
    gate: Option<Mutex<std::sync::mpsc::Receiver<()>>>,
}

impl TestBackend {
    fn new(finding: ScanFinding) -> Arc<Self> {
        Arc::new(Self {
            finding,
            hook_result: Ok(()),
            delay: Duration::ZERO,
            scan_calls: AtomicUsize::new(0),
            hook_calls: AtomicUsize::new(0),
            scan_threads: Mutex::new(Vec::new()),
            slow_marker: None,
            gate: None,
        })
    }

    fn with_delay(mut self: Arc<Self>, delay: Duration) -> Arc<Self> {
        Arc::get_mut(&mut self).expect("unique").delay = delay;
        self
    }

    fn with_hook_error(mut self: Arc<Self>, error: &str) -> Arc<Self> {
        Arc::get_mut(&mut self).expect("unique").hook_result = Err(error.to_string());
        self
    }

    fn with_slow_marker(
        mut self: Arc<Self>,
        marker: &str,
    ) -> (Arc<Self>, std::sync::mpsc::Sender<()>) {
        let (tx, rx) = std::sync::mpsc::channel();
        let inner = Arc::get_mut(&mut self).expect("unique");
        inner.slow_marker = Some(marker.to_string());
        inner.gate = Some(Mutex::new(rx));
        (self, tx)
    }

    fn scan_calls(&self) -> usize {
        self.scan_calls.load(Ordering::SeqCst)
    }

    fn hook_calls(&self) -> usize {
        self.hook_calls.load(Ordering::SeqCst)
    }

    fn scan_threads(&self) -> Vec<String> {
        self.scan_threads.lock().expect("threads lock").clone()
    }
}

impl ScanBackend for TestBackend {
    fn scan(&self, path: &Path) -> ScanFinding {
        self.scan_calls.fetch_add(1, Ordering::SeqCst);
        self.scan_threads
            .lock()
            .expect("threads lock")
            .push(thread::current().name().unwrap_or("unnamed").to_string());
        if let Some(marker) = &self.slow_marker {
            if path.to_string_lossy().contains(marker) {
                if let Some(gate) = &self.gate {
                    let receiver = gate.lock().expect("gate lock");
                    let _ = receiver.recv_timeout(Duration::from_secs(2));
                }
            }
        }
        if !self.delay.is_zero() {
            thread::sleep(self.delay);
        }
        self.finding.clone()
    }

    fn apply_hook(&self, _path: &Path) -> Result<(), String> {
        self.hook_calls.fetch_add(1, Ordering::SeqCst);
        self.hook_result.clone()
    }
}

fn test_root(name: &str) -> PathBuf {
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let root = std::env::temp_dir().join(format!(
        "kasumi-scan-test-{name}-{}-{unique}",
        std::process::id()
    ));
    std::fs::create_dir_all(&root).expect("test root");
    root
}

fn worker_channel() -> (
    BrowserEventSender,
    crossbeam_channel::Receiver<QueuedBrowserEvent>,
) {
    let (tx, rx) = crossbeam_channel::unbounded();
    (BrowserEventSender::new(tx, || {}), rx)
}

fn next_scan_event(
    rx: &crossbeam_channel::Receiver<QueuedBrowserEvent>,
    timeout: Duration,
) -> (u32, u64, DownloadScanOutcome) {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        let queued = rx
            .recv_timeout(remaining)
            .expect("expected download scan completion event");
        if let BrowserEvent::DownloadScanCompleted {
            download_id,
            generation,
            outcome,
        } = queued.event
        {
            return (download_id, generation, outcome);
        }
    }
}

fn policy(mode: PlatformScanMode) -> DownloadScanPolicy {
    DownloadScanPolicy {
        timeout: Duration::from_secs(2),
        max_scan_bytes: 1024 * 1024,
        timeout_verdict: ScanDecision::Block,
        large_file_verdict: ScanDecision::Block,
        platform_mode: mode,
    }
}

fn job(
    id: u32,
    generation: u64,
    quarantine: &Path,
    final_path: &Path,
    policy: DownloadScanPolicy,
) -> ScanJob {
    ScanJob {
        download_id: id,
        generation,
        quarantine_path: quarantine.to_path_buf(),
        final_path: final_path.to_path_buf(),
        allow_replace: false,
        source_at_final: false,
        cancel_token: Arc::new(AtomicBool::new(false)),
        policy,
    }
}

#[test]
fn default_policy_is_bounded_and_fail_closed() {
    let policy = DownloadScanPolicy::default();
    assert_eq!(policy.timeout, Duration::from_secs(30));
    assert_eq!(policy.max_scan_bytes, 512 * 1024 * 1024);
    assert_eq!(policy.timeout_verdict, ScanDecision::Block);
    assert_eq!(policy.large_file_verdict, ScanDecision::Block);
    #[cfg(target_os = "macos")]
    assert_eq!(policy.platform_mode, PlatformScanMode::MacOsQuarantine);
    #[cfg(windows)]
    assert_eq!(policy.platform_mode, PlatformScanMode::WindowsMotw);
    #[cfg(target_os = "linux")]
    assert!(matches!(
        policy.platform_mode,
        PlatformScanMode::LinuxClamd { .. }
    ));
}

#[test]
fn quarantine_root_and_path_helpers_stay_private_and_sanitized() {
    let root = test_root("paths");
    let cache = root.join("cache");
    assert_eq!(quarantine_root_for(&cache), root.join("quarantine"));
    assert_eq!(quarantine_owned_root(&cache), root);
    let filename = quarantine_path_for(&root.join("quarantine"), 7, "../../evil\r\nname?*.exe");
    assert_eq!(filename.parent(), Some(root.join("quarantine").as_path()));
    let name = filename.file_name().unwrap().to_string_lossy();
    assert!(name.starts_with("7-"));
    assert!(!name.contains('/'));
    assert!(!name.contains('\n'));
    assert!(!name.contains('?'));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn ensure_quarantine_root_creates_private_directory_and_rejects_symlinks() {
    let root = test_root("ensure");
    let quarantine = root.join("quarantine");
    ensure_quarantine_root(&root, &quarantine).expect("create quarantine");
    let metadata = std::fs::symlink_metadata(&quarantine).expect("metadata");
    assert!(metadata.is_dir());
    assert!(!metadata.file_type().is_symlink());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(metadata.permissions().mode() & 0o777, 0o700);
    }
    #[cfg(unix)]
    {
        let other = test_root("ensure-link");
        let target = other.join("target");
        std::fs::create_dir_all(&target).unwrap();
        let link = other.join("quarantine");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(ensure_quarantine_root(&other, &link).is_err());
        let _ = std::fs::remove_dir_all(&other);
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn clean_scan_applies_platform_hook_then_moves_file_to_final() {
    let root = test_root("clean");
    let quarantine = root.join("7-file.bin");
    let final_path = root.join("final").join("file.bin");
    std::fs::create_dir_all(final_path.parent().unwrap()).unwrap();
    std::fs::write(&quarantine, b"clean-bytes").unwrap();
    let backend = TestBackend::new(ScanFinding::Clean);
    let (sender, rx) = worker_channel();
    let mut worker = DownloadScanWorker::new_with_backend(sender, Some(backend.clone()));
    let start = std::time::Instant::now();
    worker
        .submit(job(
            7,
            11,
            &quarantine,
            &final_path,
            policy(PlatformScanMode::None),
        ))
        .expect("submit");
    assert!(start.elapsed() < Duration::from_millis(100));
    let (id, generation, outcome) = next_scan_event(&rx, Duration::from_secs(2));
    assert_eq!((id, generation), (7, 11));
    assert_eq!(outcome, DownloadScanOutcome::Allowed);
    assert_eq!(std::fs::read(&final_path).unwrap(), b"clean-bytes");
    assert!(!quarantine.exists());
    assert_eq!(backend.scan_calls(), 1);
    assert_eq!(backend.hook_calls(), 1);
    assert!(backend
        .scan_threads()
        .iter()
        .all(|name| name == "kasumi-download-scan-check"));
    worker.shutdown();
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn infected_verdict_never_creates_final_and_keeps_quarantine() {
    let root = test_root("infected");
    let quarantine = root.join("8-virus.bin");
    let final_path = root.join("final-virus.bin");
    std::fs::write(&quarantine, b"eicar").unwrap();
    let backend = TestBackend::new(ScanFinding::Infected("EICAR-Test".to_string()));
    let (sender, rx) = worker_channel();
    let mut worker = DownloadScanWorker::new_with_backend(sender, Some(backend.clone()));
    worker
        .submit(job(
            8,
            12,
            &quarantine,
            &final_path,
            policy(PlatformScanMode::None),
        ))
        .expect("submit");
    let (_, _, outcome) = next_scan_event(&rx, Duration::from_secs(2));
    match outcome {
        DownloadScanOutcome::Blocked { reason } => assert!(reason.contains("infected")),
        other => panic!("expected Blocked, got {other:?}"),
    }
    assert!(!final_path.exists());
    assert!(quarantine.exists());
    assert_eq!(backend.hook_calls(), 0);
    worker.shutdown();
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn backend_failure_and_hook_failure_block_and_keep_quarantine() {
    let root = test_root("failure");
    // Backend failure.
    let quarantine = root.join("9-fail.bin");
    let final_path = root.join("final-fail.bin");
    std::fs::write(&quarantine, b"data").unwrap();
    let backend = TestBackend::new(ScanFinding::Failed("backend unavailable".to_string()));
    let (sender, rx) = worker_channel();
    let mut worker = DownloadScanWorker::new_with_backend(sender, Some(backend));
    worker
        .submit(job(
            9,
            13,
            &quarantine,
            &final_path,
            policy(PlatformScanMode::None),
        ))
        .unwrap();
    let (_, _, outcome) = next_scan_event(&rx, Duration::from_secs(2));
    assert!(matches!(outcome, DownloadScanOutcome::Blocked { .. }));
    assert!(!final_path.exists());
    assert!(quarantine.exists());
    worker.shutdown();

    // Clean scan but platform hook failure.
    let quarantine2 = root.join("10-hook.bin");
    let final2 = root.join("final-hook.bin");
    std::fs::write(&quarantine2, b"data").unwrap();
    let backend = TestBackend::new(ScanFinding::Clean).with_hook_error("xattr failed");
    let (sender, rx) = worker_channel();
    let mut worker = DownloadScanWorker::new_with_backend(sender, Some(backend.clone()));
    worker
        .submit(job(
            10,
            14,
            &quarantine2,
            &final2,
            policy(PlatformScanMode::None),
        ))
        .unwrap();
    let (_, _, outcome) = next_scan_event(&rx, Duration::from_secs(2));
    match outcome {
        DownloadScanOutcome::Blocked { reason } => assert!(reason.contains("hook failed")),
        other => panic!("expected Blocked, got {other:?}"),
    }
    assert!(!final2.exists());
    assert!(quarantine2.exists());
    assert_eq!(backend.hook_calls(), 1);
    worker.shutdown();
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn timeout_verdict_applies_for_block_and_allow_settings() {
    let root = test_root("timeout");
    // Block on timeout.
    let quarantine = root.join("11-slow.bin");
    let final_path = root.join("final-slow.bin");
    std::fs::write(&quarantine, b"slow").unwrap();
    let backend = TestBackend::new(ScanFinding::Clean).with_delay(Duration::from_millis(300));
    let mut block_policy = policy(PlatformScanMode::None);
    block_policy.timeout = Duration::from_millis(30);
    block_policy.timeout_verdict = ScanDecision::Block;
    let (sender, rx) = worker_channel();
    let mut worker = DownloadScanWorker::new_with_backend(sender, Some(backend));
    let submit_start = std::time::Instant::now();
    worker
        .submit(job(11, 15, &quarantine, &final_path, block_policy))
        .unwrap();
    assert!(submit_start.elapsed() < Duration::from_millis(25));
    let (_, _, outcome) = next_scan_event(&rx, Duration::from_secs(2));
    match outcome {
        DownloadScanOutcome::Blocked { reason } => assert!(reason.contains("timed out")),
        other => panic!("expected timeout Blocked, got {other:?}"),
    }
    assert!(!final_path.exists());
    assert!(quarantine.exists());
    worker.shutdown();

    // Allow on timeout.
    let quarantine2 = root.join("12-slow-allow.bin");
    let final2 = root.join("final-slow-allow.bin");
    std::fs::write(&quarantine2, b"slow-allow").unwrap();
    let backend = TestBackend::new(ScanFinding::Clean).with_delay(Duration::from_millis(300));
    let mut allow_policy = policy(PlatformScanMode::None);
    allow_policy.timeout = Duration::from_millis(30);
    allow_policy.timeout_verdict = ScanDecision::Allow;
    let (sender, rx) = worker_channel();
    let mut worker = DownloadScanWorker::new_with_backend(sender, Some(backend));
    worker
        .submit(job(12, 16, &quarantine2, &final2, allow_policy))
        .unwrap();
    let (_, _, outcome) = next_scan_event(&rx, Duration::from_secs(2));
    assert_eq!(outcome, DownloadScanOutcome::Allowed);
    assert_eq!(std::fs::read(&final2).unwrap(), b"slow-allow");
    assert!(!quarantine2.exists());
    worker.shutdown();
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn timed_out_backend_is_detached_and_later_jobs_continue() {
    let root = test_root("detach");
    let slow_quarantine = root.join("13-slow-marker.bin");
    let slow_final = root.join("slow-final.bin");
    let fast_quarantine = root.join("14-fast.bin");
    let fast_final = root.join("fast-final.bin");
    std::fs::write(&slow_quarantine, b"slow").unwrap();
    std::fs::write(&fast_quarantine, b"fast").unwrap();
    let backend = TestBackend::new(ScanFinding::Clean);
    let (backend, release_slow) = backend.with_slow_marker("slow-marker");
    let mut policy = policy(PlatformScanMode::None);
    policy.timeout = Duration::from_millis(40);
    policy.timeout_verdict = ScanDecision::Block;
    let (sender, rx) = worker_channel();
    let mut worker = DownloadScanWorker::new_with_backend(sender, Some(backend));
    worker
        .submit(job(13, 17, &slow_quarantine, &slow_final, policy.clone()))
        .unwrap();
    let (_, _, outcome) = next_scan_event(&rx, Duration::from_secs(2));
    assert!(matches!(outcome, DownloadScanOutcome::Blocked { .. }));
    assert!(!slow_final.exists());

    // The slow backend thread is still blocked, yet a later job completes.
    worker
        .submit(job(14, 18, &fast_quarantine, &fast_final, policy))
        .unwrap();
    let (id, generation, outcome) = next_scan_event(&rx, Duration::from_secs(2));
    assert_eq!((id, generation), (14, 18));
    assert_eq!(outcome, DownloadScanOutcome::Allowed);
    assert_eq!(std::fs::read(&fast_final).unwrap(), b"fast");
    let _ = release_slow.send(());
    worker.shutdown();
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn large_file_policy_applies_configured_verdict_without_backend_scan() {
    let root = test_root("large");
    let quarantine = root.join("15-large.bin");
    let final_path = root.join("final-large.bin");
    std::fs::write(&quarantine, b"12345").unwrap();
    let backend = TestBackend::new(ScanFinding::Infected("should not run".into()));
    let mut block_policy = policy(PlatformScanMode::None);
    block_policy.max_scan_bytes = 4;
    block_policy.large_file_verdict = ScanDecision::Block;
    let (sender, rx) = worker_channel();
    let mut worker = DownloadScanWorker::new_with_backend(sender, Some(backend.clone()));
    worker
        .submit(job(15, 19, &quarantine, &final_path, block_policy))
        .unwrap();
    let (_, _, outcome) = next_scan_event(&rx, Duration::from_secs(2));
    match outcome {
        DownloadScanOutcome::Blocked { reason } => assert!(reason.contains("exceeds")),
        other => panic!("expected large-file Blocked, got {other:?}"),
    }
    assert!(!final_path.exists());
    assert!(quarantine.exists());
    assert_eq!(backend.scan_calls(), 0);
    worker.shutdown();

    let quarantine2 = root.join("16-large-allow.bin");
    let final2 = root.join("final-large-allow.bin");
    std::fs::write(&quarantine2, b"12345").unwrap();
    let backend = TestBackend::new(ScanFinding::Failed("should not run".into()));
    let mut allow_policy = policy(PlatformScanMode::None);
    allow_policy.max_scan_bytes = 4;
    allow_policy.large_file_verdict = ScanDecision::Allow;
    let (sender, rx) = worker_channel();
    let mut worker = DownloadScanWorker::new_with_backend(sender, Some(backend.clone()));
    worker
        .submit(job(16, 20, &quarantine2, &final2, allow_policy))
        .unwrap();
    let (_, _, outcome) = next_scan_event(&rx, Duration::from_secs(2));
    assert_eq!(outcome, DownloadScanOutcome::Allowed);
    assert_eq!(std::fs::read(&final2).unwrap(), b"12345");
    assert_eq!(backend.scan_calls(), 0);
    assert_eq!(backend.hook_calls(), 1);
    worker.shutdown();
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn metadata_error_blocks_and_missing_source_at_final_blocks() {
    let root = test_root("metadata");
    let missing_quarantine = root.join("19-missing.bin");
    let final_path = root.join("final-missing.bin");
    let (sender, rx) = worker_channel();
    let mut worker =
        DownloadScanWorker::new_with_backend(sender, Some(TestBackend::new(ScanFinding::Clean)));
    worker
        .submit(job(
            19,
            21,
            &missing_quarantine,
            &final_path,
            policy(PlatformScanMode::None),
        ))
        .unwrap();
    let (_, _, outcome) = next_scan_event(&rx, Duration::from_secs(2));
    match outcome {
        DownloadScanOutcome::Blocked { reason } => assert!(reason.contains("metadata")),
        other => panic!("expected metadata Blocked, got {other:?}"),
    }
    assert!(!final_path.exists());
    worker.shutdown();

    let source_final = root.join("source-final.bin");
    let quarantine = root.join("20-source.bin");
    let (sender, rx) = worker_channel();
    let mut worker =
        DownloadScanWorker::new_with_backend(sender, Some(TestBackend::new(ScanFinding::Clean)));
    let mut save_as_job = job(
        20,
        22,
        &quarantine,
        &source_final,
        policy(PlatformScanMode::None),
    );
    save_as_job.source_at_final = true;
    worker.submit(save_as_job).unwrap();
    let (_, _, outcome) = next_scan_event(&rx, Duration::from_secs(2));
    assert!(matches!(outcome, DownloadScanOutcome::Blocked { .. }));
    assert!(!source_final.exists());
    worker.shutdown();
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn save_as_source_at_final_is_quarantined_before_scan_and_never_left_final_when_blocked() {
    let root = test_root("save-as");
    let final_path = root.join("chosen.bin");
    let quarantine = root.join("21-chosen.bin");
    std::fs::write(&final_path, b"save-as-bytes").unwrap();
    let (sender, rx) = worker_channel();
    let mut worker = DownloadScanWorker::new_with_backend(
        sender,
        Some(TestBackend::new(ScanFinding::Infected("bad".into()))),
    );
    let mut save_as_job = job(
        21,
        23,
        &quarantine,
        &final_path,
        policy(PlatformScanMode::None),
    );
    save_as_job.source_at_final = true;
    save_as_job.allow_replace = true;
    worker.submit(save_as_job).unwrap();
    let (_, _, outcome) = next_scan_event(&rx, Duration::from_secs(2));
    assert!(matches!(outcome, DownloadScanOutcome::Blocked { .. }));
    assert!(!final_path.exists());
    assert_eq!(std::fs::read(&quarantine).unwrap(), b"save-as-bytes");
    worker.shutdown();
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn finalize_race_failure_reports_finalize_failed_and_preserves_existing_destination() {
    let root = test_root("race");
    let quarantine = root.join("22-race.bin");
    let final_path = root.join("race-final.bin");
    std::fs::write(&quarantine, b"NEW").unwrap();
    std::fs::write(&final_path, b"ORIGINAL").unwrap();
    let backend = TestBackend::new(ScanFinding::Clean);
    let (sender, rx) = worker_channel();
    let mut worker = DownloadScanWorker::new_with_backend(sender, Some(backend.clone()));
    worker
        .submit(job(
            22,
            24,
            &quarantine,
            &final_path,
            policy(PlatformScanMode::None),
        ))
        .unwrap();
    let (_, _, outcome) = next_scan_event(&rx, Duration::from_secs(2));
    match outcome {
        DownloadScanOutcome::FinalizeFailed { reason } => assert!(reason.contains("finalize")),
        other => panic!("expected FinalizeFailed, got {other:?}"),
    }
    assert_eq!(std::fs::read(&final_path).unwrap(), b"ORIGINAL");
    assert_eq!(std::fs::read(&quarantine).unwrap(), b"NEW");
    assert_eq!(backend.hook_calls(), 1);
    worker.shutdown();

    // Explicit Save-As allow_replace replaces the existing destination.
    let backend = TestBackend::new(ScanFinding::Clean);
    let (sender, rx) = worker_channel();
    let mut worker = DownloadScanWorker::new_with_backend(sender, Some(backend));
    let mut replace_job = job(
        22,
        25,
        &quarantine,
        &final_path,
        policy(PlatformScanMode::None),
    );
    replace_job.allow_replace = true;
    worker.submit(replace_job).unwrap();
    let (_, _, outcome) = next_scan_event(&rx, Duration::from_secs(2));
    assert_eq!(outcome, DownloadScanOutcome::Allowed);
    assert_eq!(std::fs::read(&final_path).unwrap(), b"NEW");
    assert!(!quarantine.exists());
    worker.shutdown();
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn unavailable_worker_reports_submit_failure() {
    let worker = DownloadScanWorker::spawn_failed_for_tests("thread spawn failed");
    let result = worker.submit(job(
        30,
        1,
        Path::new("/tmp/quarantine-file"),
        Path::new("/tmp/final-file"),
        policy(PlatformScanMode::None),
    ));
    let error = result.expect_err("unavailable worker must reject jobs");
    assert!(error.contains("thread spawn failed"), "{error}");
}

#[test]
fn clamd_protocol_helpers_parse_endpoints_and_responses() {
    assert_eq!(
        parse_clamd_endpoint("127.0.0.1:3310").unwrap(),
        ClamdEndpoint::Tcp {
            host: "127.0.0.1".to_string(),
            port: 3310
        }
    );
    assert_eq!(
        parse_clamd_endpoint("tcp://clamd.local:3310").unwrap(),
        ClamdEndpoint::Tcp {
            host: "clamd.local".to_string(),
            port: 3310
        }
    );
    assert_eq!(
        parse_clamd_endpoint("tcp://[::1]:3310").unwrap(),
        ClamdEndpoint::Tcp {
            host: "::1".to_string(),
            port: 3310
        }
    );
    assert_eq!(
        parse_clamd_endpoint("unix:///run/clamav/clamd.sock").unwrap(),
        ClamdEndpoint::Unix(PathBuf::from("/run/clamav/clamd.sock"))
    );
    assert!(parse_clamd_endpoint("").is_err());
    assert!(parse_clamd_endpoint("localhost").is_err());
    assert!(parse_clamd_endpoint("localhost:0").is_err());
    assert!(parse_clamd_endpoint("unix://").is_err());

    let encoded = encode_clamd_instream(b"hello");
    assert!(encoded.starts_with(CLAMD_INSTREAM_COMMAND));
    assert!(encoded.ends_with(&[0, 0, 0, 0]));
    assert_eq!(&encoded[10..14], &5u32.to_be_bytes());

    assert_eq!(parse_clamd_response(b"stream: OK\0"), ScanFinding::Clean);
    assert!(matches!(
        parse_clamd_response(b"stream: Eicar-Signature FOUND\0"),
        ScanFinding::Infected(_)
    ));
    assert!(matches!(
        parse_clamd_response(b"stream: ERROR\0"),
        ScanFinding::Failed(_)
    ));
    assert!(matches!(parse_clamd_response(b""), ScanFinding::Failed(_)));
}

fn run_clamd_fixture(reply: &'static [u8], expected_payload: &'static [u8]) -> ScanFinding {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind clamd fixture");
    let address = listener.local_addr().expect("local addr");
    let server = thread::spawn(move || {
        use std::io::{Read, Write};
        let (mut stream, _) = listener.accept().expect("accept clamd client");
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut command = Vec::new();
        let mut byte = [0u8; 1];
        loop {
            let read = stream.read(&mut byte).expect("read command");
            if read == 0 {
                break;
            }
            command.push(byte[0]);
            if command.ends_with(b"\0") {
                break;
            }
        }
        assert_eq!(command, CLAMD_INSTREAM_COMMAND);
        let mut payload = Vec::new();
        loop {
            let mut length_bytes = [0u8; 4];
            stream.read_exact(&mut length_bytes).expect("chunk length");
            let length = u32::from_be_bytes(length_bytes) as usize;
            if length == 0 {
                break;
            }
            let mut chunk = vec![0u8; length];
            stream.read_exact(&mut chunk).expect("chunk data");
            payload.extend_from_slice(&chunk);
        }
        assert_eq!(payload, expected_payload);
        let _ = stream.write_all(reply);
        let _ = stream.flush();
    });
    let root = test_root("clamd");
    let file = root.join("15-sample.bin");
    std::fs::write(&file, expected_payload).unwrap();
    let backend = PlatformScanBackend::new(PlatformScanMode::LinuxClamd {
        endpoint: Some(format!("127.0.0.1:{}", address.port())),
    });
    let finding = backend.scan(&file);
    server.join().expect("fixture server");
    let _ = std::fs::remove_dir_all(&root);
    finding
}

#[test]
fn clamd_instream_tcp_fixture_reports_clean_infected_and_malformed() {
    assert_eq!(
        run_clamd_fixture(b"stream: OK\0", b"clean-file-content"),
        ScanFinding::Clean
    );
    match run_clamd_fixture(b"stream: Eicar-Signature FOUND\0", b"infected-content") {
        ScanFinding::Infected(detail) => assert!(detail.contains("FOUND")),
        other => panic!("expected Infected, got {other:?}"),
    }
    assert!(matches!(
        run_clamd_fixture(b"garbage\0", b"malformed-response"),
        ScanFinding::Failed(_)
    ));
}

#[test]
fn clamd_unconfigured_and_unreachable_endpoints_fail_closed() {
    let root = test_root("clamd-fail");
    let file = root.join("file.bin");
    std::fs::write(&file, b"data").unwrap();
    assert!(matches!(
        PlatformScanBackend::new(PlatformScanMode::LinuxClamd { endpoint: None }).scan(&file),
        ScanFinding::Failed(_)
    ));
    assert!(matches!(
        PlatformScanBackend::new(PlatformScanMode::LinuxClamd {
            endpoint: Some("   ".to_string())
        })
        .scan(&file),
        ScanFinding::Failed(_)
    ));
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    assert!(matches!(
        PlatformScanBackend::new(PlatformScanMode::LinuxClamd {
            endpoint: Some(format!("127.0.0.1:{port}"))
        })
        .scan(&file),
        ScanFinding::Failed(_)
    ));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn platform_payload_and_command_helpers_are_valid() {
    let payload = macos_quarantine_payload(0x6800_0000, 0x1234_5678_9ABC_DEF0);
    let parts: Vec<&str> = payload.split(';').collect();
    assert_eq!(parts.len(), 4);
    assert_eq!(parts[0], MACOS_QUARANTINE_FLAGS);
    assert_eq!(parts[1], "68000000");
    assert_eq!(parts[2], "Kasumi");
    let uuid: Vec<&str> = parts[3].split('-').collect();
    assert_eq!(uuid.len(), 5);
    assert_eq!(
        uuid.iter().map(|part| part.len()).collect::<Vec<_>>(),
        vec![8, 4, 4, 4, 12]
    );
    assert!(uuid
        .iter()
        .all(|part| part.chars().all(|ch| ch.is_ascii_hexdigit())));

    let args = macos_xattr_arguments(&payload, Path::new("/tmp/file.bin"));
    assert_eq!(args[0], "-w");
    assert_eq!(args[1], "com.apple.quarantine");
    assert_eq!(args[2], payload);
    assert_eq!(args[3], "/tmp/file.bin");

    assert_eq!(WINDOWS_MOTW_CONTENT, "[ZoneTransfer]\r\nZoneId=3\r\n");
    assert_eq!(
        windows_motw_ads_path(Path::new("C:\\Users\\a\\file.bin")),
        PathBuf::from("C:\\Users\\a\\file.bin:Zone.Identifier")
    );
    let root = test_root("motw");
    let file = root.join("motw.bin");
    std::fs::write(&file, b"content").unwrap();
    write_windows_motw(&file).expect("write MOTW");
    let ads = windows_motw_ads_path(&file);
    assert_eq!(
        std::fs::read_to_string(&ads).expect("read MOTW stream"),
        WINDOWS_MOTW_CONTENT
    );
    let _ = std::fs::remove_file(&ads);
    let _ = std::fs::remove_dir_all(&root);

    assert_eq!(
        defender_arguments(Path::new("/tmp/sample.exe")),
        vec![
            "-Scan".to_string(),
            "-ScanType".to_string(),
            "3".to_string(),
            "-File".to_string(),
            "/tmp/sample.exe".to_string()
        ]
    );
    assert_eq!(interpret_defender_exit_code(Some(0)), ScanFinding::Clean);
    assert!(matches!(
        interpret_defender_exit_code(Some(2)),
        ScanFinding::Infected(_)
    ));
    assert!(matches!(
        interpret_defender_exit_code(Some(1)),
        ScanFinding::Failed(_)
    ));
    assert!(matches!(
        interpret_defender_exit_code(None),
        ScanFinding::Failed(_)
    ));
    assert!(defender_command_path(Some(Path::new("/tmp/MpCmdRun.exe"))).is_ok());
    assert!(defender_command_path(Some(Path::new(""))).is_err());

    assert_eq!(
        PlatformScanBackend::new(PlatformScanMode::MacOsQuarantine)
            .scan(Path::new("/tmp/anything")),
        ScanFinding::Clean
    );
    assert_eq!(
        PlatformScanBackend::new(PlatformScanMode::WindowsMotw).scan(Path::new("/tmp/anything")),
        ScanFinding::Clean
    );
    assert_eq!(
        PlatformScanBackend::new(PlatformScanMode::None).apply_hook(Path::new("/tmp/x")),
        Ok(())
    );
}

#[cfg(target_os = "macos")]
#[test]
fn macos_quarantine_xattr_is_written_on_a_clean_file_and_missing_path_fails() {
    let root = test_root("macos-xattr");
    let file = root.join("clean.bin");
    std::fs::write(&file, b"clean").unwrap();
    PlatformScanBackend::new(PlatformScanMode::MacOsQuarantine)
        .apply_hook(&file)
        .expect("write macOS quarantine xattr");
    let output = std::process::Command::new("/usr/bin/xattr")
        .arg("-p")
        .arg(MACOS_QUARANTINE_XATTR)
        .arg(&file)
        .output()
        .expect("read macOS quarantine xattr");
    assert!(
        output.status.success(),
        "xattr read failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let value = String::from_utf8_lossy(&output.stdout);
    let parts: Vec<&str> = value.trim().split(';').collect();
    assert_eq!(parts.len(), 4, "unexpected quarantine payload: {value:?}");
    assert_eq!(parts[0], MACOS_QUARANTINE_FLAGS);
    assert!(u64::from_str_radix(parts[1], 16).is_ok());
    assert_eq!(parts[2], "Kasumi");
    assert_eq!(parts[3].split('-').count(), 5);
    assert!(PlatformScanBackend::new(PlatformScanMode::MacOsQuarantine)
        .apply_hook(&root.join("missing.bin"))
        .is_err());
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[test]
fn defender_command_exit_codes_map_to_verdicts() {
    use std::os::unix::fs::PermissionsExt;
    let root = test_root("defender");
    let file = root.join("download.exe");
    std::fs::write(&file, b"payload").unwrap();
    for (exit_code, expect_clean, expect_infected) in
        [(0, true, false), (2, false, true), (1, false, false)]
    {
        let script = root.join(format!("mpcmdrun-{exit_code}.sh"));
        std::fs::write(&script, format!("#!/bin/sh\nexit {exit_code}\n")).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let backend = PlatformScanBackend::new(PlatformScanMode::WindowsDefender {
            command: Some(script),
        });
        let finding = backend.scan(&file);
        assert_eq!(finding == ScanFinding::Clean, expect_clean, "{finding:?}");
        assert!(
            matches!(finding, ScanFinding::Infected(_)) == expect_infected,
            "{finding:?}"
        );
        if !expect_clean && !expect_infected {
            assert!(matches!(finding, ScanFinding::Failed(_)));
        }
    }
    let backend = PlatformScanBackend::new(PlatformScanMode::WindowsDefender {
        command: Some(root.join("missing-MpCmdRun.exe")),
    });
    assert!(matches!(backend.scan(&file), ScanFinding::Failed(_)));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn source_at_final_cancel_token_removes_quarantine_and_final_paths() {
    let root = test_root("cancel-token");
    let final_path = root.join("chosen.bin");
    let quarantine = root.join("cancelled-chosen.bin");
    std::fs::write(&final_path, b"cancel-me").unwrap();
    let (sender, rx) = worker_channel();
    let mut worker =
        DownloadScanWorker::new_with_backend(sender, Some(TestBackend::new(ScanFinding::Clean)));
    let mut job = job(
        31,
        31,
        &quarantine,
        &final_path,
        policy(PlatformScanMode::None),
    );
    job.source_at_final = true;
    job.cancel_token.store(true, Ordering::SeqCst);
    worker.submit(job).unwrap();
    let (_, _, outcome) = next_scan_event(&rx, Duration::from_secs(2));
    assert!(matches!(outcome, DownloadScanOutcome::Blocked { .. }));
    assert!(!final_path.exists());
    assert!(!quarantine.exists());
    worker.shutdown();
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn shutdown_moves_source_at_final_into_quarantine_and_never_finalizes() {
    let root = test_root("shutdown-source");
    let final_path = root.join("shutdown-chosen.bin");
    let quarantine = root.join("shutdown-quarantine.bin");
    std::fs::write(&final_path, b"shutdown-bytes").unwrap();
    let (backend, release_scan) =
        TestBackend::new(ScanFinding::Clean).with_slow_marker("shutdown-quarantine");
    let mut worker = DownloadScanWorker::new_with_backend(worker_channel().0, Some(backend));
    let mut job = job(
        32,
        32,
        &quarantine,
        &final_path,
        policy(PlatformScanMode::None),
    );
    job.source_at_final = true;
    worker.submit(job).unwrap();
    // Wait until the worker has moved the source into quarantine and entered
    // the gated backend scan.
    for _ in 0..200 {
        if quarantine.exists() && !final_path.exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!final_path.exists());
    assert!(quarantine.exists());
    worker.shutdown();
    assert!(!final_path.exists(), "shutdown must not finalize");
    assert_eq!(std::fs::read(&quarantine).unwrap(), b"shutdown-bytes");
    let _ = release_scan.send(());
    let _ = std::fs::remove_dir_all(&root);
}
