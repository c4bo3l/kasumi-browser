use super::{
    canonicalize_url, combine_reputation_verdict, format_remote_failure_log,
    load_local_feed_directory, log_safe_target, parse_feed_text, read_stream_bounded,
    redact_secret, threat_feeds_dir_for_cache_root, url_hash_hex, url_hash_prefix_base64url,
    CurlRemoteLookup, FeedUpdate, RemoteLookup, RemoteOutcome, ReputationSnapshot,
    ReputationWorker, ThreatFeedEntry, WebRiskConfig, DEFAULT_WEB_RISK_ENDPOINT,
    MAX_LOCAL_FEED_FILE_BYTES, MAX_REMOTE_RESPONSE_BYTES, REPUTATION_WORKER_THREAD_NAME,
    WEB_RISK_THREAT_TYPES,
};
use crate::events::{BrowserEvent, BrowserEventSender, QueuedBrowserEvent, ReputationVerdict};
use crate::storage::db::{DbCommand, StorageHandle};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn test_sender() -> (
    BrowserEventSender,
    crossbeam_channel::Receiver<QueuedBrowserEvent>,
) {
    let (tx, rx) = crossbeam_channel::unbounded();
    (BrowserEventSender::new(tx, || {}), rx)
}

fn wait_for_event(
    rx: &crossbeam_channel::Receiver<QueuedBrowserEvent>,
    predicate: impl Fn(&BrowserEvent) -> bool,
) -> BrowserEvent {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        while let Ok(queued) = rx.try_recv() {
            if predicate(&queued.event) {
                return queued.event;
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("timed out waiting for expected reputation event");
}

fn wait_for_reload(
    rx: &crossbeam_channel::Receiver<QueuedBrowserEvent>,
) -> (usize, Option<String>) {
    match wait_for_event(rx, |event| {
        matches!(event, BrowserEvent::ThreatFeedReloaded { .. })
    }) {
        BrowserEvent::ThreatFeedReloaded { count, error } => (count, error),
        _ => unreachable!(),
    }
}

fn wait_for_verdict(
    rx: &crossbeam_channel::Receiver<QueuedBrowserEvent>,
    request_id: u64,
) -> ReputationVerdict {
    match wait_for_event(rx, |event| {
        matches!(
            event,
            BrowserEvent::ReputationVerdictReady { request_id: id, .. } if *id == request_id
        )
    }) {
        BrowserEvent::ReputationVerdictReady { verdict, .. } => verdict,
        _ => unreachable!(),
    }
}

struct RecordingRemote {
    result: Result<bool, String>,
    prefixes: Mutex<Vec<String>>,
    endpoints: Mutex<Vec<String>>,
    keys_empty: Mutex<Vec<bool>>,
    threads: Mutex<Vec<String>>,
}

impl RecordingRemote {
    fn new(result: Result<bool, String>) -> Arc<Self> {
        Arc::new(Self {
            result,
            prefixes: Mutex::new(Vec::new()),
            endpoints: Mutex::new(Vec::new()),
            keys_empty: Mutex::new(Vec::new()),
            threads: Mutex::new(Vec::new()),
        })
    }
}

impl RemoteLookup for RecordingRemote {
    fn lookup(&self, config: &WebRiskConfig, hash_prefix: &str) -> Result<bool, String> {
        self.prefixes
            .lock()
            .expect("prefix lock")
            .push(hash_prefix.to_string());
        self.endpoints
            .lock()
            .expect("endpoint lock")
            .push(config.endpoint().to_string());
        self.keys_empty
            .lock()
            .expect("key lock")
            .push(config.api_key.is_empty());
        self.threads.lock().expect("thread lock").push(
            std::thread::current()
                .name()
                .unwrap_or("unnamed")
                .to_string(),
        );
        self.result.clone()
    }
}

fn worker_with_remote(
    remote: Arc<RecordingRemote>,
    config: WebRiskConfig,
    initial_entries: Vec<ThreatFeedEntry>,
    feed_dir: std::path::PathBuf,
) -> (
    ReputationWorker,
    crossbeam_channel::Receiver<QueuedBrowserEvent>,
) {
    let (sender, rx) = test_sender();
    let worker = ReputationWorker::new_with_remote_lookup(
        sender,
        None,
        feed_dir,
        config,
        initial_entries,
        Some(remote as Arc<dyn RemoteLookup>),
    );
    (worker, rx)
}

#[test]
fn parse_feed_text_supports_all_documented_entry_formats() {
    let url = "https://example.test/path?q=1";
    let hash = url_hash_hex(url).expect("url hash");
    let text = format!(
        "# comment\n! adblock comment\n\
         malware.fixture.test\n\
         0.0.0.0 hosts-file.fixture.test also.fixture.test # inline\n\
         ||adblock.fixture.test^\n\
         host:prefixed.fixture.test\n\
         https://host-only.fixture.test/\n\
         https://host-only-path.fixture.test\n\
         {url}\n\
         sha256:{hash}\n"
    );
    let entries = parse_feed_text(&text, "fixture.txt");
    let keys: Vec<&str> = entries.iter().map(|entry| entry.key.as_str()).collect();
    assert!(keys.contains(&"host:malware.fixture.test"));
    assert!(keys.contains(&"host:hosts-file.fixture.test"));
    assert!(keys.contains(&"host:also.fixture.test"));
    assert!(keys.contains(&"host:adblock.fixture.test"));
    assert!(keys.contains(&"host:prefixed.fixture.test"));
    assert!(keys.contains(&"host:host-only.fixture.test"));
    assert!(keys.contains(&"host:host-only-path.fixture.test"));
    assert!(keys.contains(&format!("urlhash:{hash}").as_str()));
    assert!(entries.iter().all(|entry| entry.source == "fixture.txt"));
    assert_eq!(
        entries
            .iter()
            .filter(|entry| entry.key == format!("urlhash:{hash}"))
            .count(),
        2,
        "explicit URL and sha256 line both map to the canonical URL hash"
    );
    // Invalid/comment/localhost lines are ignored.
    assert!(entries.iter().all(|entry| !entry.key.contains("localhost")));
    assert!(parse_feed_text("not a valid line with spaces", "x").is_empty());
    assert!(parse_feed_text("sha256:not-hex", "x").is_empty());
    assert!(parse_feed_text("://broken", "x").is_empty());
    // Path/option-specific adblock rules must not widen into host blocks.
    assert!(parse_feed_text("||path-specific.fixture.test/ads^", "x").is_empty());
    assert!(parse_feed_text("||option.fixture.test^$third-party", "x").is_empty());
}

#[test]
fn insecure_web_risk_proxy_configuration_fails_closed_to_local_feeds() {
    let insecure = WebRiskConfig::new("user-secret-key", "http://proxy.example.test/hashes:search");
    assert!(!insecure.remote_enabled());
    assert!(insecure.api_key.is_empty());
    assert!(insecure.proxy.is_empty());
    let insecure_key_loopback =
        WebRiskConfig::new("user-secret-key", "http://127.0.0.1:8080/hashes:search");
    assert!(!insecure_key_loopback.remote_enabled());
    let malformed_with_key = WebRiskConfig::new("user-secret-key", "not a url");
    assert!(!malformed_with_key.remote_enabled());
    assert!(malformed_with_key.api_key.is_empty());
    assert!(malformed_with_key.proxy.is_empty());
    let secure = WebRiskConfig::new(
        "user-secret-key",
        "https://proxy.example.test/hashes:search",
    );
    assert!(secure.remote_enabled());
}

#[test]
fn curl_uses_fixed_absolute_program_and_ignores_ambient_config() {
    let program = super::default_curl_program();
    assert!(std::path::Path::new(&program).is_absolute());
    assert_ne!(program, "curl");
    let lookup = CurlRemoteLookup::new(Duration::from_secs(5));
    let args = lookup.arguments();
    assert_eq!(args.first().map(String::as_str), Some("--disable"));
}

#[test]
fn private_banking_policy_skips_remote_lookup_but_keeps_local_feed_block() {
    let remote = RecordingRemote::new(Ok(true));
    let config = WebRiskConfig::new(
        "user-secret-key",
        "https://proxy.example.test/hashes:search",
    );
    let (worker, rx) = worker_with_remote(
        Arc::clone(&remote),
        config,
        parse_feed_text("malware.fixture.test\n", "seed.txt"),
        std::env::temp_dir().join("kasumi-unused-threat-feeds"),
    );
    worker
        .check_with_remote_policy(1, 2, "https://safe.fixture.test/", 3, false)
        .expect("private policy check");
    assert!(!wait_for_verdict(&rx, 1).blocked);
    assert!(remote.prefixes.lock().expect("prefix lock").is_empty());
    worker
        .check_with_remote_policy(2, 2, "https://malware.fixture.test/", 3, false)
        .expect("private local block");
    assert!(wait_for_verdict(&rx, 2).blocked);
    assert!(remote.prefixes.lock().expect("prefix lock").is_empty());
}

#[test]
fn snapshot_matches_host_suffixes_and_canonical_url_hashes_only() {
    let url_hash = url_hash_hex("https://hash-only.example.test/a?b=1").expect("url hash");
    let text = format!("host:malware.fixture.test\npath.example.test\nsha256:{url_hash}\n");
    let snapshot = ReputationSnapshot::from_text(&text, "cached");
    assert_eq!(snapshot.host_count(), 2);
    assert_eq!(snapshot.url_hash_count(), 1);
    assert_eq!(snapshot.entry_count(), 3);

    let exact = snapshot
        .check_url("https://malware.fixture.test/path")
        .expect("exact host match");
    assert_eq!(exact.key, "host:malware.fixture.test");
    let subdomain = snapshot
        .check_url("https://a.b.MALWARE.fixture.test:443/path")
        .expect("suffix host match");
    assert_eq!(subdomain.key, "host:malware.fixture.test");
    let hash_match = snapshot
        .check_url("https://hash-only.example.test/a?b=1#fragment")
        .expect("canonical URL hash match");
    assert_eq!(hash_match.key, format!("urlhash:{url_hash}"));

    assert!(snapshot.check_url("https://safe.fixture.test/").is_none());
    assert!(snapshot
        .check_url("https://malware.fixture.test.evil.test/")
        .is_none());
    assert!(snapshot.check_url("ftp://malware.fixture.test/").is_none());
    assert!(snapshot.check_url("about:blank").is_none());
    assert!(snapshot.check_url("not a url").is_none());
    assert_eq!(
        canonicalize_url("HTTPS://Example.test:443/path#frag"),
        Some("https://example.test/path".to_string())
    );
}

#[test]
fn fixture_malicious_domain_yields_blocked_interstitial_verdict() {
    let snapshot = ReputationSnapshot::from_text("malware.fixture.test\n", "fixtures.txt");
    let matched = snapshot
        .check_url("https://malware.fixture.test/landing")
        .expect("fixture domain matches");
    let verdict = combine_reputation_verdict(Some(matched), RemoteOutcome::NotConfigured);
    assert!(verdict.blocked);
    assert!(verdict.source.contains("Cached threat feed"));
    assert!(verdict.source.contains("fixtures.txt"));
    assert!(verdict.reason.contains("host:malware.fixture.test"));

    let safe = combine_reputation_verdict(
        snapshot.check_url("https://safe.fixture.test/"),
        RemoteOutcome::NotConfigured,
    );
    assert!(!safe.blocked);
    assert!(safe.source.is_empty());
    assert!(safe.reason.is_empty());
}

#[test]
fn update_feeds_applies_to_next_navigation_check() {
    let (sender, rx) = test_sender();
    let feed_dir = std::env::temp_dir().join("kasumi-unused-threat-feeds");
    let worker =
        ReputationWorker::new(sender, None, feed_dir, WebRiskConfig::default(), Vec::new());

    worker
        .check(1, 10, "https://new-malware.fixture.test/", 7)
        .expect("first check");
    assert!(!wait_for_verdict(&rx, 1).blocked);

    worker
        .update_feeds_from_text("new-malware.fixture.test\n", "update.txt")
        .expect("feed update");
    let (count, error) = wait_for_reload(&rx);
    assert_eq!(error, None);
    assert_eq!(count, 1);

    worker
        .check(2, 10, "https://new-malware.fixture.test/", 7)
        .expect("second check");
    let verdict = wait_for_verdict(&rx, 2);
    assert!(verdict.blocked);
    assert!(verdict.reason.contains("host:new-malware.fixture.test"));
}

#[test]
fn worker_runs_on_named_kasumi_reputation_thread() {
    let (tx, rx) = crossbeam_channel::unbounded();
    let wake_thread = Arc::new(Mutex::new(String::new()));
    let recorded = Arc::clone(&wake_thread);
    let sender = BrowserEventSender::new(tx, move || {
        *recorded.lock().expect("thread lock") = std::thread::current()
            .name()
            .unwrap_or("unnamed")
            .to_string();
    });
    let worker = ReputationWorker::new(
        sender,
        None,
        std::env::temp_dir().join("kasumi-unused-threat-feeds"),
        WebRiskConfig::default(),
        parse_feed_text("malware.fixture.test\n", "seed.txt"),
    );
    assert_ne!(
        std::thread::current().name().unwrap_or("unnamed"),
        REPUTATION_WORKER_THREAD_NAME
    );
    worker
        .check(1, 4, "https://malware.fixture.test/", 9)
        .expect("check queued");
    assert!(wait_for_verdict(&rx, 1).blocked);
    assert_eq!(
        wake_thread.lock().expect("thread lock").as_str(),
        REPUTATION_WORKER_THREAD_NAME
    );
}

#[test]
fn remote_lookup_sends_only_hashed_prefix_and_threat_types() {
    let remote = RecordingRemote::new(Ok(true));
    let config = WebRiskConfig::new(
        "user-secret-key",
        "https://proxy.example.test/hashes:search",
    );
    let (worker, rx) = worker_with_remote(
        Arc::clone(&remote),
        config,
        Vec::new(),
        std::env::temp_dir().join("kasumi-unused-threat-feeds"),
    );
    let url = "https://malware.fixture.test/private path?secret=1";
    worker.check(7, 3, url, 12).expect("remote check");
    let verdict = wait_for_verdict(&rx, 7);
    assert!(verdict.blocked);
    assert!(verdict.source.contains("Web Risk"));
    let prefixes = remote.prefixes.lock().expect("prefix lock");
    assert_eq!(prefixes.len(), 1);
    let expected = url_hash_prefix_base64url(url).expect("prefix");
    assert_eq!(prefixes[0], expected);
    assert_eq!(prefixes[0].len(), 6);
    assert!(!prefixes[0].contains('='));
    assert!(!prefixes[0].contains('+'));
    assert!(!prefixes[0].contains('/'));
    assert!(!prefixes[0].contains(url));
    assert_eq!(
        remote.endpoints.lock().expect("endpoint lock").as_slice(),
        ["https://proxy.example.test/hashes:search"]
    );
    assert_eq!(
        remote.keys_empty.lock().expect("key lock").as_slice(),
        [false]
    );
    assert_eq!(
        remote.threads.lock().expect("thread lock").as_slice(),
        [REPUTATION_WORKER_THREAD_NAME]
    );
    assert_eq!(
        url_hash_prefix_base64url("https://example.com/").as_deref(),
        Some("DxFdsA")
    );
}

#[test]
fn empty_key_with_proxy_still_performs_hashed_lookup() {
    let remote = RecordingRemote::new(Ok(false));
    let config = WebRiskConfig::new("", "http://127.0.0.1:8080/hashes:search");
    let (worker, rx) = worker_with_remote(
        Arc::clone(&remote),
        config,
        Vec::new(),
        std::env::temp_dir().join("kasumi-unused-threat-feeds"),
    );
    worker
        .check(3, 2, "https://example.com/", 1)
        .expect("proxy-only check");
    let verdict = wait_for_verdict(&rx, 3);
    assert!(!verdict.blocked);
    assert_eq!(remote.prefixes.lock().expect("prefix lock").len(), 1);
    assert_eq!(
        remote.endpoints.lock().expect("endpoint lock").as_slice(),
        ["http://127.0.0.1:8080/hashes:search"]
    );
    assert_eq!(
        remote.keys_empty.lock().expect("key lock").as_slice(),
        [true]
    );
}

#[test]
fn local_verdict_survives_remote_failure_and_unmatched_allows() {
    let failing = RecordingRemote::new(Err(
        "curl exited with 28: operation timed out with key user-secret-key".to_string(),
    ));
    let config = WebRiskConfig::new("user-secret-key", "");
    let (worker, rx) = worker_with_remote(
        failing,
        config,
        parse_feed_text("malware.fixture.test\n", "seed.txt"),
        std::env::temp_dir().join("kasumi-unused-threat-feeds"),
    );
    worker
        .check(4, 1, "https://malware.fixture.test/", 1)
        .expect("local + failing remote");
    let blocked = wait_for_verdict(&rx, 4);
    assert!(blocked.blocked);
    assert!(blocked.source.contains("Cached threat feed"));

    worker
        .check(5, 1, "https://safe.fixture.test/", 1)
        .expect("unmatched + failing remote");
    let allowed = wait_for_verdict(&rx, 5);
    assert!(!allowed.blocked);
}

#[test]
fn remote_failure_log_redacts_key_and_keeps_host_only_target() {
    let line = format_remote_failure_log(
        "https://malware.fixture.test/private/path?token=abc",
        "curl failed for https://x.test?key=user-secret-key with user-secret-key",
        "user-secret-key",
    );
    assert!(line.contains("host malware.fixture.test"));
    assert!(line.contains("[redacted]"));
    assert!(!line.contains("user-secret-key"));
    assert!(!line.contains("private/path"));
    assert!(!line.contains("token=abc"));
    assert_eq!(log_safe_target("https://a.test:8443/secret"), "a.test");
    assert_eq!(
        redact_secret("value user-secret-key", "user-secret-key"),
        "value [redacted]"
    );
    assert_eq!(redact_secret("unchanged", ""), "unchanged");
}

#[test]
fn curl_transport_config_keeps_key_off_argv_and_bounds_timeout() {
    let lookup = CurlRemoteLookup::new(Duration::from_millis(1500));
    assert_eq!(lookup.timeout_seconds(), 1);
    let args = lookup.arguments();
    assert!(args.windows(2).any(|pair| pair == ["--max-time", "1"]));
    assert!(args.windows(2).any(|pair| pair
        == [
            "--max-filesize",
            MAX_REMOTE_RESPONSE_BYTES.to_string().as_str()
        ]));
    assert!(args.contains(&"--config".to_string()));
    assert!(args.contains(&"-".to_string()));
    assert!(
        args.iter()
            .all(|arg| !arg.contains("key") && !arg.contains("https://")),
        "curl argv must never contain the endpoint URL or API key: {args:?}"
    );

    let empty_key_config = WebRiskConfig::default();
    let stdin = lookup
        .config_stdin(&empty_key_config, "DxFdsA")
        .expect("config");
    assert!(stdin.contains("url = \""));
    assert!(stdin.contains(DEFAULT_WEB_RISK_ENDPOINT));
    assert!(stdin.contains("hashPrefix=DxFdsA"));
    assert!(stdin.contains(
        "threatTypes=MALWARE&threatTypes=UNWANTED_SOFTWARE&threatTypes=SOCIAL_ENGINEERING"
    ));
    assert!(!stdin.contains("threatTypes=MALWARE%2C"));
    assert!(!stdin.contains("key="));
    assert!(!stdin.contains("&key"));

    let keyed = WebRiskConfig::new("user-secret-key", "");
    let keyed_stdin = lookup.config_stdin(&keyed, "DxFdsA").expect("keyed config");
    assert!(keyed_stdin.contains("key=user-secret-key"));
    assert!(!lookup
        .arguments()
        .iter()
        .any(|arg| arg.contains("user-secret-key")));
    let debug = format!("{keyed:?}");
    assert!(!debug.contains("user-secret-key"));
    assert!(debug.contains("<redacted>"));
    assert_eq!(
        keyed.endpoint(),
        "https://webrisk.googleapis.com/v1/hashes:search"
    );
    assert_eq!(
        WebRiskConfig::new("", "https://proxy.example.test/hashes:search").endpoint(),
        "https://proxy.example.test/hashes:search"
    );
}

#[test]
fn curl_response_parser_handles_matches_empty_and_invalid_json() {
    assert_eq!(
        CurlRemoteLookup::parse_response(r#"{"threats":[{"threatType":"MALWARE"}]}"#),
        Ok(true)
    );
    assert_eq!(
        CurlRemoteLookup::parse_response(r#"{"threats":[]}"#),
        Ok(false)
    );
    assert_eq!(CurlRemoteLookup::parse_response("{}"), Ok(false));
    assert!(CurlRemoteLookup::parse_response("not json").is_err());
    assert!(CurlRemoteLookup::parse_response(r#"{"threats":3}"#).is_err());
    assert!(CurlRemoteLookup::parse_response("[]").is_err());
    assert_eq!(
        WEB_RISK_THREAT_TYPES,
        "MALWARE,UNWANTED_SOFTWARE,SOCIAL_ENGINEERING"
    );
}

#[test]
fn curl_transport_errors_redact_key() {
    let lookup =
        CurlRemoteLookup::with_program(Duration::from_secs(1), "/nonexistent/kasumi-curl-fixture");
    let config = WebRiskConfig::new("user-secret-key", "");
    let error = lookup
        .lookup(&config, "DxFdsA")
        .expect_err("missing curl program must fail");
    assert!(!error.contains("user-secret-key"));
    assert!(error.contains("curl"));
}

#[test]
fn no_shared_web_risk_key_is_embedded_in_source_or_defaults() {
    let source = include_str!("../reputation.rs");
    let config_source = include_str!("../../config.rs");
    assert!(WebRiskConfig::default().api_key.is_empty());
    assert!(!DEFAULT_WEB_RISK_ENDPOINT.contains("key="));
    assert!(!DEFAULT_WEB_RISK_ENDPOINT.contains("key"));
    for needle in [
        "key=AIza",
        "AIzaSy",
        "DEFAULT_WEB_RISK_KEY",
        "shared_api_key",
    ] {
        assert!(
            !source.contains(needle),
            "shipped reputation source must not embed a shared key marker {needle:?}"
        );
        assert!(
            !config_source.contains(needle),
            "shipped config source must not embed a shared key marker {needle:?}"
        );
    }
    let empty_config = WebRiskConfig::default();
    assert!(!empty_config.remote_enabled());
    assert_eq!(
        CurlRemoteLookup::new(Duration::from_secs(5))
            .config_stdin(&empty_config, "DxFdsA")
            .expect("config")
            .matches("key=")
            .count(),
        0
    );
}

#[test]
fn local_reload_missing_or_empty_directory_keeps_prior_snapshot_and_reports_error() {
    let (sender, rx) = test_sender();
    let missing = std::env::temp_dir().join(format!(
        "kasumi-missing-threat-feeds-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&missing);
    let worker = ReputationWorker::new(
        sender,
        None,
        missing.clone(),
        WebRiskConfig::default(),
        parse_feed_text("malware.fixture.test\n", "seed.txt"),
    );
    worker.reload_local_feeds().expect("reload request");
    let (count, error) = wait_for_reload(&rx);
    assert_eq!(count, 1);
    assert!(error.is_some());
    worker
        .check(1, 1, "https://malware.fixture.test/", 1)
        .expect("check after failed reload");
    assert!(wait_for_verdict(&rx, 1).blocked);

    let empty_dir = crate::config::create_private_temp_dir("kasumi-empty-threat-feeds")
        .expect("empty temp dir");
    let (sender, rx) = test_sender();
    let worker = ReputationWorker::new(
        sender,
        None,
        empty_dir.clone(),
        WebRiskConfig::default(),
        parse_feed_text("keep.fixture.test\n", "seed.txt"),
    );
    worker.reload_local_feeds().expect("reload request");
    let (count, error) = wait_for_reload(&rx);
    assert_eq!(count, 1);
    assert!(error.is_some());
    worker
        .check(2, 1, "https://keep.fixture.test/", 1)
        .expect("check after empty reload");
    assert!(wait_for_verdict(&rx, 2).blocked);
    let _ = std::fs::remove_dir_all(&empty_dir);
}

#[test]
fn local_reload_reads_txt_feeds_bounds_files_persists_and_blocks_next_navigation() {
    let feed_dir =
        crate::config::create_private_temp_dir("kasumi-threat-feeds").expect("feed temp dir");
    std::fs::write(
        feed_dir.join("a.txt"),
        b"new.fixture.test\n0.0.0.0 hosts.fixture.test\n",
    )
    .expect("write feed");
    std::fs::write(feed_dir.join("ignore.bin"), b"bin.fixture.test\n").expect("write bin");
    let loaded = load_local_feed_directory(&feed_dir).expect("load feeds");
    assert_eq!(loaded.len(), 2);
    assert!(loaded.iter().all(|entry| entry.source == "a.txt"));

    let (event_tx, rx) = test_sender();
    let (db_tx, mut db_rx) = tokio::sync::mpsc::unbounded_channel();
    let storage = StorageHandle::from_sender(db_tx);
    let responder = std::thread::spawn(move || {
        match db_rx.blocking_recv().expect("threat feed save command") {
            DbCommand::SaveThreatFeed { entries, reply } => {
                let len = entries.len();
                if let Some(reply) = reply {
                    let _ = reply.send(Ok(()));
                }
                len
            }
            other => panic!("expected SaveThreatFeed, got {other:?}"),
        }
    });
    let worker = ReputationWorker::new(
        event_tx,
        Some(storage),
        feed_dir.clone(),
        WebRiskConfig::default(),
        Vec::new(),
    );
    worker.reload_local_feeds().expect("reload");
    let (count, error) = wait_for_reload(&rx);
    assert_eq!(error, None);
    assert_eq!(count, 2);
    assert_eq!(responder.join().expect("responder join"), 2);
    worker
        .check(9, 1, "https://new.fixture.test/", 1)
        .expect("check new feed");
    assert!(wait_for_verdict(&rx, 9).blocked);

    // Oversized file: keep prior snapshot and report an error.
    let oversized = crate::config::create_private_temp_dir("kasumi-oversized-threat-feeds")
        .expect("oversized temp dir");
    let oversized_file = oversized.join("big.txt");
    let mut data = vec![b'#'; MAX_LOCAL_FEED_FILE_BYTES as usize + 16];
    data.extend_from_slice(b"\nbig.fixture.test\n");
    std::fs::write(&oversized_file, data).expect("write oversized feed");
    assert!(load_local_feed_directory(&oversized).is_err());

    let _ = std::fs::remove_dir_all(&feed_dir);
    let _ = std::fs::remove_dir_all(&oversized);
}

#[test]
fn helper_directory_and_unavailable_worker_fail_closed() {
    let cache = std::path::Path::new("/tmp/kasumi-data/cache");
    assert_eq!(
        threat_feeds_dir_for_cache_root(cache),
        std::path::PathBuf::from("/tmp/kasumi-data/threat-feeds")
    );
    let mut worker = ReputationWorker::spawn_failed_for_tests("spawn failed for fixture");
    assert_eq!(
        worker.unavailable_reason(),
        Some("spawn failed for fixture")
    );
    assert!(worker.check(1, 1, "https://example.com/", 1).is_err());
    assert!(worker.update_feeds(Vec::new()).is_err());
    assert!(worker.reload_local_feeds().is_err());
    assert!(worker.configure(WebRiskConfig::default()).is_err());
    worker.shutdown();
    // FeedUpdate debug never includes raw feed text beyond length.
    let debug = format!(
        "{:?}",
        FeedUpdate::Text {
            text: "malware.fixture.test".to_string(),
            source: "fixture.txt".to_string(),
        }
    );
    assert!(debug.contains("fixture.txt"));
    assert!(!debug.contains("malware.fixture.test"));
}

#[test]
fn read_stream_bounded_caps_memory_and_reports_overflow() {
    let data = vec![b'x'; 4096];
    let (kept, overflow) = read_stream_bounded(std::io::Cursor::new(&data), 64);
    assert_eq!(kept.len(), 64);
    assert!(overflow);
    let small = vec![b'y'; 10];
    let (kept, overflow) = read_stream_bounded(std::io::Cursor::new(&small), 64);
    assert_eq!(kept.len(), 10);
    assert!(!overflow);
}

struct CancelAwareSlowRemote {
    started: crossbeam_channel::Sender<()>,
}

impl RemoteLookup for CancelAwareSlowRemote {
    fn lookup(&self, _config: &WebRiskConfig, _hash_prefix: &str) -> Result<bool, String> {
        Err("slow lookup must use cancellation".to_string())
    }

    fn lookup_with_cancel(
        &self,
        _config: &WebRiskConfig,
        _hash_prefix: &str,
        cancel: &AtomicBool,
    ) -> Result<bool, String> {
        let _ = self.started.send(());
        let deadline = Instant::now() + Duration::from_secs(5);
        while !cancel.load(Ordering::Acquire) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        if cancel.load(Ordering::Acquire) {
            Err("reputation lookup canceled".to_string())
        } else {
            Ok(false)
        }
    }
}

#[test]
fn reputation_shutdown_is_nonblocking_cancels_slow_remote_and_persists_queued_updates() {
    let (event_tx, _rx) = test_sender();
    let (db_tx, mut db_rx) = tokio::sync::mpsc::unbounded_channel();
    let storage = StorageHandle::from_sender(db_tx);
    let (saved_tx, saved_rx) = crossbeam_channel::bounded(1);
    let responder = std::thread::spawn(move || {
        if let Some(DbCommand::SaveThreatFeed { entries, reply }) = db_rx.blocking_recv() {
            if let Some(reply) = reply {
                let _ = reply.send(Ok(()));
            }
            let _ = saved_tx.send(entries);
        }
    });
    let (started_tx, started_rx) = crossbeam_channel::bounded(1);
    let mut worker = ReputationWorker::new_with_remote_lookup(
        event_tx,
        Some(storage),
        std::env::temp_dir().join("kasumi-unused-threat-feeds"),
        WebRiskConfig::new("user-secret-key", ""),
        Vec::new(),
        Some(Arc::new(CancelAwareSlowRemote {
            started: started_tx,
        })),
    );
    worker
        .check(1, 1, "https://slow.fixture.test/", 1)
        .expect("enqueue slow check");
    started_rx
        .recv_timeout(Duration::from_secs(1))
        .expect("slow remote lookup should start on the worker thread");
    worker
        .update_feeds_from_text("queued.fixture.test\n", "queued.txt")
        .expect("enqueue feed update during in-flight lookup");
    let started = Instant::now();
    worker.request_shutdown();
    assert!(
        started.elapsed() < Duration::from_millis(100),
        "request_shutdown must not block the UI thread: {:?}",
        started.elapsed()
    );
    let deadline = Instant::now() + Duration::from_secs(2);
    while worker.shutdown_pending() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(worker.poll_shutdown_complete());
    assert!(
        !worker.shutdown_pending(),
        "worker should stop promptly after canceling the slow lookup"
    );
    let saved = saved_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("queued feed update must persist before worker exit");
    assert!(saved
        .iter()
        .any(|entry| entry.key == "host:queued.fixture.test"));
    responder.join().expect("responder join");
}

#[test]
fn sqlite_save_failure_keeps_prior_snapshot_and_reports_error_toast() {
    let (event_tx, rx) = test_sender();
    let (db_tx, mut db_rx) = tokio::sync::mpsc::unbounded_channel();
    let storage = StorageHandle::from_sender(db_tx);
    let responder = std::thread::spawn(move || {
        if let Some(DbCommand::SaveThreatFeed { reply, .. }) = db_rx.blocking_recv() {
            if let Some(reply) = reply {
                let _ = reply.send(Err("disk full".to_string()));
            }
        }
    });
    let worker = ReputationWorker::new(
        event_tx,
        Some(storage),
        std::env::temp_dir().join("kasumi-unused-threat-feeds"),
        WebRiskConfig::default(),
        parse_feed_text("keep.fixture.test\n", "seed.txt"),
    );
    worker
        .update_feeds_from_text("new.fixture.test\n", "new.txt")
        .expect("update queued");
    let (count, error) = wait_for_reload(&rx);
    assert_eq!(
        count, 1,
        "prior snapshot count must be kept on save failure"
    );
    let error = error.expect("save failure must produce an error event");
    assert!(error.contains("disk full"), "error: {error}");
    responder.join().expect("responder join");

    worker
        .check(1, 1, "https://keep.fixture.test/", 1)
        .expect("check prior feed");
    assert!(wait_for_verdict(&rx, 1).blocked);
    worker
        .check(2, 1, "https://new.fixture.test/", 1)
        .expect("check rejected new feed");
    assert!(!wait_for_verdict(&rx, 2).blocked);
}

#[cfg(unix)]
#[test]
fn curl_lookup_is_interruptible_by_cancellation_flag() {
    use std::os::unix::fs::PermissionsExt;
    let dir = crate::config::create_private_temp_dir("kasumi-slow-curl").expect("temp dir");
    let script = dir.join("slow-curl-fixture.sh");
    std::fs::write(&script, b"#!/bin/sh\nexec /bin/sleep 30\n").expect("write script");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700))
        .expect("chmod script");
    let lookup = CurlRemoteLookup::with_program(
        Duration::from_secs(30),
        script.to_string_lossy().into_owned(),
    );
    let config = WebRiskConfig::new("user-secret-key", "");
    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_thread = Arc::clone(&cancel);
    let started = Instant::now();
    let handle = std::thread::spawn(move || lookup.lookup_with_cancel(&config, "DxFdsA", &cancel));
    std::thread::sleep(Duration::from_millis(80));
    cancel_thread.store(true, Ordering::SeqCst);
    let error = handle
        .join()
        .expect("lookup thread join")
        .expect_err("canceled lookup must fail");
    assert!(error.contains("canceled"), "error: {error}");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "cancellation must interrupt the child promptly: {:?}",
        started.elapsed()
    );
    let _ = std::fs::remove_dir_all(&dir);
}
