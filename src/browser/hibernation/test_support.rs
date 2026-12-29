use super::{
    ParallelRuntime, ParallelSegment, PendingMediaPermission, PendingReputationCheck, Tab,
    TabManager, TabState,
};
use crate::browser::download_scan::{
    DownloadScanPolicy, DownloadScanWorker, PlatformScanMode, ScanBackend, ScanDecision,
    ScanFinding,
};
use crate::browser::parallel_download::SegmentRange;
use crate::browser::workspace_context::{BankClearBackend, BankClearStep, ContextBucket};
use crate::config::{BrowserPreferences, Workspace};
use crate::events::{
    BrowserEvent, BrowserEventSender, DownloadEngine, DownloadInfo, DownloadState,
    MediaAccessPermissions, MediaPermissionCallback, ReputationCheckCallback,
    TestPermissionCallback, TestReputationCheckCallback,
};
use crate::storage::db::{DbCommand, StorageHandle};
use crate::ui::platform_view::ContentRect;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc::UnboundedReceiver;

pub(super) fn test_workspace_cache_root() -> PathBuf {
    // A unique data dir keeps the sibling `<data_dir>/quarantine` root isolated
    // per test while still matching production's `<data_dir>/cache` layout.
    let data_root = crate::config::create_private_temp_dir("kasumi-test-data")
        .unwrap_or_else(|error| panic!("create test data root: {error}"));
    let cache = data_root.join("cache");
    crate::config::create_private_dir_all(&cache)
        .unwrap_or_else(|error| panic!("create workspace cache root: {error}"));
    cache
}

pub(super) struct ControlledScanBackend {
    pub(super) finding: Mutex<ScanFinding>,
    pub(super) hook_error: Mutex<Option<String>>,
    pub(super) scan_calls: AtomicUsize,
    pub(super) hook_calls: AtomicUsize,
    started: Mutex<Option<std::sync::mpsc::Sender<PathBuf>>>,
    release: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
}

impl ControlledScanBackend {
    pub(super) fn new(finding: ScanFinding) -> Arc<Self> {
        Arc::new(Self {
            finding: Mutex::new(finding),
            hook_error: Mutex::new(None),
            scan_calls: AtomicUsize::new(0),
            hook_calls: AtomicUsize::new(0),
            started: Mutex::new(None),
            release: Mutex::new(None),
        })
    }

    pub(super) fn gated(
        finding: ScanFinding,
    ) -> (
        Arc<Self>,
        std::sync::mpsc::Sender<()>,
        std::sync::mpsc::Receiver<PathBuf>,
    ) {
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let backend = Arc::new(Self {
            finding: Mutex::new(finding),
            hook_error: Mutex::new(None),
            scan_calls: AtomicUsize::new(0),
            hook_calls: AtomicUsize::new(0),
            started: Mutex::new(Some(started_tx)),
            release: Mutex::new(Some(release_rx)),
        });
        (backend, release_tx, started_rx)
    }

    pub(super) fn scan_calls(&self) -> usize {
        self.scan_calls.load(Ordering::SeqCst)
    }

    pub(super) fn hook_calls(&self) -> usize {
        self.hook_calls.load(Ordering::SeqCst)
    }
}

impl ScanBackend for ControlledScanBackend {
    fn scan(&self, path: &std::path::Path) -> ScanFinding {
        self.scan_calls.fetch_add(1, Ordering::SeqCst);
        if let Some(started) = self.started.lock().expect("started lock").take() {
            let _ = started.send(path.to_path_buf());
        }
        if let Some(release) = self.release.lock().expect("release lock").take() {
            let _ = release.recv_timeout(Duration::from_secs(10));
        }
        self.finding.lock().expect("finding lock").clone()
    }

    fn apply_hook(&self, _path: &std::path::Path) -> Result<(), String> {
        self.hook_calls.fetch_add(1, Ordering::SeqCst);
        match self.hook_error.lock().expect("hook lock").clone() {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }
}

pub(super) fn test_scan_policy() -> DownloadScanPolicy {
    DownloadScanPolicy {
        timeout: Duration::from_secs(2),
        max_scan_bytes: 1024 * 1024,
        timeout_verdict: ScanDecision::Block,
        large_file_verdict: ScanDecision::Block,
        platform_mode: PlatformScanMode::None,
    }
}

pub(super) fn install_test_scan_backend(
    manager: &mut TabManager,
    backend: Arc<ControlledScanBackend>,
    policy: DownloadScanPolicy,
) {
    manager.download_scan_policy = policy;
    manager.download_scan_worker = DownloadScanWorker::new_with_backend(
        manager.event_sender.clone(),
        Some(backend as Arc<dyn ScanBackend>),
    );
}

pub(super) fn wait_for_download_state(
    manager: &mut TabManager,
    download_id: u32,
    expected: DownloadState,
) -> bool {
    manager.sys = None;
    let now = Instant::now();
    manager.last_ram_check = now + Duration::from_secs(60);
    manager.last_tick = now;
    for _ in 0..800 {
        let _ = manager.tick();
        let _ = manager.pump_events();
        if manager
            .downloads
            .iter()
            .find(|item| item.id == download_id)
            .map(|item| item.state)
            == Some(expected)
        {
            return true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    manager
        .downloads
        .iter()
        .find(|item| item.id == download_id)
        .map(|item| item.state)
        == Some(expected)
}

pub(super) fn permission_test_manager() -> TabManager {
    let (tx, rx) = crossbeam_channel::unbounded();
    TabManager::new(
        BrowserEventSender::new(tx, || {}),
        rx,
        std::ptr::null_mut(),
        ContentRect {
            x: 0,
            y: 0,
            width: 800,
            height: 600,
            scale_factor: 1.0,
        },
        None,
        test_workspace_cache_root(),
        &BrowserPreferences::default(),
        vec![Workspace::default_workspace()],
        vec![],
    )
}

pub(super) fn add_permission_test_tab(manager: &mut TabManager, id: u64) {
    manager.tabs.push(Tab {
        id,
        workspace_id: Workspace::DEFAULT_ID,
        url: "https://chat.example/".to_string(),
        title: "Chat".to_string(),
        is_loading: false,
        can_go_back: false,
        can_go_forward: false,
        blocked_requests: 0,
        adblock_enabled: Arc::new(AtomicBool::new(true)),
        connection_security: crate::events::ConnectionSecurity::Unknown,
        pinned: false,
        state: TabState::Active,
        browser: None,
        favicon: None,
        devtools: super::TabDevTools::default(),
    });
}

pub(super) fn send_banking_upgrade(manager: &mut TabManager, tab_id: u64, url: &str) {
    manager
        .event_sender
        .send(BrowserEvent::BankingHttpsUpgrade {
            tab_id,
            url: url.to_string(),
        })
        .expect("send Banking upgrade");
    manager.pump_events();
}

pub(super) fn add_pending_permission(
    manager: &mut TabManager,
    request_id: u64,
    tab_id: u64,
) -> TestPermissionCallback {
    add_pending_permission_with(
        manager,
        request_id,
        tab_id,
        MediaAccessPermissions::AUDIO | MediaAccessPermissions::VIDEO,
        None,
    )
}

pub(super) fn add_pending_permission_with(
    manager: &mut TabManager,
    request_id: u64,
    tab_id: u64,
    permissions: u32,
    prompt_id: Option<u64>,
) -> TestPermissionCallback {
    let callback = TestPermissionCallback::default();
    manager.pending_media_permissions.insert(
        request_id,
        PendingMediaPermission {
            tab_id,
            origin: "https://meet.example".to_string(),
            permissions,
            private: false,
            bank: false,
            callback: MediaPermissionCallback::Test(callback.clone()),
            prompt_id,
            auto_resolve: None,
        },
    );
    manager.pending_media_permission_queue.push_back(request_id);
    callback
}

pub(super) fn assert_permission_discarded(manager: &TabManager, callback: &TestPermissionCallback) {
    assert_eq!(callback.calls(), 0);
    assert!(manager.pending_media_permissions.is_empty());
    assert!(manager.pending_media_permission_queue.is_empty());
}

pub(super) fn test_download_info_with_id(id: u32, state: DownloadState) -> DownloadInfo {
    DownloadInfo {
        id,
        tab_id: 1,
        url: "https://example.com/file.zip".to_string(),
        suggested_name: "file.zip".to_string(),
        full_path: "/Downloads/file.zip".to_string(),
        received_bytes: 10,
        total_bytes: 10,
        percent_complete: 100,
        current_speed: 0,
        state,
        engine: DownloadEngine::Cef,
        segments: 0,
        temp_path: String::new(),
        started_at: 1,
        updated_at: 2,
    }
}

pub(super) fn test_download_info(state: DownloadState) -> DownloadInfo {
    test_download_info_with_id(7, state)
}

pub(super) type DbReceiver = UnboundedReceiver<DbCommand>;

pub(super) fn test_manager_with_storage() -> (TabManager, DbReceiver, u64) {
    let (event_tx, event_rx) = crossbeam_channel::unbounded();
    let (db_tx, mut db_rx) = tokio::sync::mpsc::unbounded_channel();
    let mut manager = TabManager::new(
        BrowserEventSender::new(event_tx, || {}),
        event_rx,
        std::ptr::null_mut(),
        ContentRect {
            x: 0,
            y: 0,
            width: 800,
            height: 600,
            scale_factor: 1.0,
        },
        Some(StorageHandle::from_sender(db_tx)),
        test_workspace_cache_root(),
        &BrowserPreferences::default(),
        vec![Workspace::default_workspace()],
        vec![],
    );
    let normal_tab_id = manager.create_tab(Some("https://personal.example".to_string()), true);
    let _ = drain_db_commands(&mut db_rx);
    (manager, db_rx, normal_tab_id)
}

pub(super) fn drain_db_commands(receiver: &mut DbReceiver) -> Vec<DbCommand> {
    let mut commands = Vec::new();
    while let Ok(command) = receiver.try_recv() {
        commands.push(command);
    }
    commands
}

pub(super) fn private_tab_id(manager: &TabManager) -> u64 {
    manager
        .tabs
        .iter()
        .find(|tab| Workspace::is_private_id(tab.workspace_id))
        .map(|tab| tab.id)
        .expect("incognito tab should exist")
}

pub(super) fn assert_public_snapshots(commands: &[DbCommand]) {
    for command in commands {
        match command {
            DbCommand::SaveSession { tabs } => assert!(
                tabs.iter()
                    .all(|tab| !Workspace::is_private_id(tab.workspace_id)),
                "private tab reached the session snapshot"
            ),
            DbCommand::SaveWorkspaces { workspaces } => assert!(
                workspaces
                    .iter()
                    .all(|workspace| !Workspace::is_private_id(workspace.id)),
                "private workspace reached the workspace snapshot"
            ),
            DbCommand::AddBookmark { workspace_id, .. }
            | DbCommand::DeleteBookmark { workspace_id, .. } => assert!(
                !Workspace::is_private_id(*workspace_id),
                "private bookmark reached SQLite"
            ),
            DbCommand::SaveBookmark {
                original_workspace_id,
                workspace_id,
                ..
            } => assert!(
                !Workspace::is_private_id(*original_workspace_id)
                    && !Workspace::is_private_id(*workspace_id),
                "private bookmark edit reached SQLite"
            ),
            _ => {}
        }
    }
}

pub(super) fn test_parallel_runtime(
    tab_id: u64,
    final_path: PathBuf,
    part_path: PathBuf,
    allow_replace: bool,
) -> ParallelRuntime {
    ParallelRuntime {
        tab_id,
        context_bucket: None,
        context: None,
        display_url: "https://example.com/file.zip".to_string(),
        request_url: "https://example.com/file.zip".to_string(),
        final_path,
        part_path,
        allow_replace,
        total_bytes: 3,
        ranged: false,
        generation: 1,
        segments: Vec::new(),
        probe: None,
        last_bytes: 0,
        last_speed_at: Instant::now(),
        started_at: 1,
    }
}

pub(super) fn poll_until_download_finished(manager: &mut TabManager, download_id: u32) {
    manager.sys = None;
    let now = Instant::now();
    manager.last_ram_check = now + Duration::from_secs(60);
    manager.last_tick = now;
    for _ in 0..800 {
        let _ = manager.tick();
        let _ = manager.pump_events();
        let state = manager
            .downloads
            .iter()
            .find(|item| item.id == download_id)
            .map(|item| item.state);
        if state.is_none() || state.is_some_and(DownloadState::is_finished) {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("download {download_id} did not finish after writer acknowledgement and scan");
}

pub(super) fn seed_pending_display_ack(
    manager: &mut TabManager,
    token: &str,
    tab_id: u64,
    device_id: &str,
    origin: &str,
    expires_at: Instant,
) {
    manager.pending_display_media_acks.insert(
        token.to_string(),
        super::PendingDisplayMediaAck {
            tab_id,
            origin: origin.to_string(),
            device_id: device_id.to_string(),
            audio_requested: false,
            expires_at,
        },
    );
}

pub(super) fn manager_with_event_receiver() -> (
    TabManager,
    crossbeam_channel::Receiver<crate::events::QueuedBrowserEvent>,
) {
    let (tx, rx) = crossbeam_channel::unbounded();
    let manager = TabManager::new(
        BrowserEventSender::new(tx, || {}),
        rx.clone(),
        std::ptr::null_mut(),
        ContentRect {
            x: 0,
            y: 0,
            width: 800,
            height: 600,
            scale_factor: 1.0,
        },
        None,
        test_workspace_cache_root(),
        &BrowserPreferences::default(),
        vec![Workspace::default_workspace()],
        vec![],
    );
    (manager, rx)
}

pub(super) fn install_parallel_test_download(
    manager: &mut TabManager,
    id: u32,
    generation: u64,
    ranges: &[(i64, i64)],
    ranged: bool,
) {
    let mut info = test_download_info_with_id(id, DownloadState::InProgress);
    info.engine = DownloadEngine::Parallel;
    manager
        .tab_context_buckets
        .entry(info.tab_id)
        .or_insert(ContextBucket::Shared);
    manager.record_download(info, None);
    let mut runtime = test_parallel_runtime(
        1,
        std::env::temp_dir().join(format!("kasumi-test-final-{id}.bin")),
        std::env::temp_dir().join(format!("kasumi-test-part-{id}.part")),
        false,
    );
    runtime.generation = generation;
    runtime.ranged = ranged;
    runtime.total_bytes = ranges.iter().map(|(start, end)| end - start + 1).sum();
    runtime.segments = ranges
        .iter()
        .map(|(start, end)| ParallelSegment {
            range: SegmentRange {
                start: *start,
                end: *end,
            },
            received: 0,
            complete: false,
            request: None,
        })
        .collect();
    manager.parallel_downloads.insert(id, runtime);
}

pub(super) fn bank_test_manager(root: PathBuf) -> TabManager {
    bank_test_manager_with_workspaces(root, vec![Workspace::default_workspace()])
}

pub(super) fn bank_test_manager_with_workspaces(
    root: PathBuf,
    workspaces: Vec<Workspace>,
) -> TabManager {
    let (tx, rx) = crossbeam_channel::unbounded();
    TabManager::new(
        BrowserEventSender::new(tx, || {}),
        rx,
        std::ptr::null_mut(),
        ContentRect {
            x: 0,
            y: 0,
            width: 800,
            height: 600,
            scale_factor: 1.0,
        },
        None,
        root,
        &BrowserPreferences::default(),
        workspaces,
        vec![],
    )
}

pub(super) fn add_bank_test_tab(manager: &mut TabManager) -> u64 {
    manager.ensure_bank_workspace();
    let id = manager.next_tab_id;
    manager.next_tab_id += 1;
    manager.bank_tab_ids.insert(id);
    manager.tabs.push(Tab {
        id,
        workspace_id: Workspace::BANK_ID,
        url: "https://bank.example/".to_string(),
        title: "Bank".to_string(),
        is_loading: false,
        can_go_back: false,
        can_go_forward: false,
        blocked_requests: 0,
        adblock_enabled: Arc::new(AtomicBool::new(true)),
        connection_security: crate::events::ConnectionSecurity::Unknown,
        pinned: false,
        state: TabState::Active,
        browser: None,
        favicon: None,
        devtools: super::TabDevTools::default(),
    });
    manager.active_workspace_id = Workspace::BANK_ID;
    manager.active_tab_id = Some(id);
    manager
        .active_tab_by_workspace
        .insert(Workspace::BANK_ID, id);
    id
}

pub(super) fn seed_bank_cache_dir(root: &std::path::Path) {
    let dir = root.join("bank");
    std::fs::create_dir_all(&dir).expect("seed bank cache");
    std::fs::write(dir.join("Cookies"), b"encrypted-session").expect("seed bank file");
}

#[derive(Default)]
pub(super) struct FakeBankState {
    pub(super) started: Vec<(u64, BankClearStep)>,
    pub(super) released: usize,
    pub(super) schedule_failures: VecDeque<(BankClearStep, String)>,
    pub(super) callback_failures: VecDeque<(BankClearStep, String)>,
}

pub(super) struct FakeBankBackend {
    state: Rc<RefCell<FakeBankState>>,
    sender: BrowserEventSender,
    auto_respond: bool,
}

impl BankClearBackend for FakeBankBackend {
    fn start_step(&mut self, step: BankClearStep, token: u64) -> Result<(), String> {
        let mut state = self.state.borrow_mut();
        state.started.push((token, step));
        if let Some((failed_step, message)) = state.schedule_failures.front() {
            if *failed_step == step {
                let message = message.clone();
                state.schedule_failures.pop_front();
                return Err(message);
            }
        }
        let callback_failure = if let Some((failed_step, message)) = state.callback_failures.front()
        {
            if *failed_step == step {
                let message = message.clone();
                state.callback_failures.pop_front();
                Some(message)
            } else {
                None
            }
        } else {
            None
        };
        drop(state);
        if self.auto_respond {
            let (success, error) = match callback_failure {
                Some(message) => (false, message),
                None => (true, String::new()),
            };
            let _ = self.sender.send(BrowserEvent::BankCleanupProgress {
                token,
                step,
                success,
                error,
            });
        }
        Ok(())
    }

    fn release(&mut self) {
        self.state.borrow_mut().released += 1;
    }
}

pub(super) fn install_fake_bank_backend(
    manager: &mut TabManager,
    auto_respond: bool,
) -> Rc<RefCell<FakeBankState>> {
    let state = Rc::new(RefCell::new(FakeBankState::default()));
    manager.bank_clear_backend = Some(Box::new(FakeBankBackend {
        state: Rc::clone(&state),
        sender: manager.event_sender.clone(),
        auto_respond,
    }));
    state
}

pub(super) fn install_test_bank_download(
    manager: &mut TabManager,
    download_id: u32,
    tab_id: u64,
    state: DownloadState,
) {
    let mut info = test_download_info_with_id(download_id, state);
    info.engine = DownloadEngine::Parallel;
    info.tab_id = tab_id;
    info.state = state;
    manager.record_download(info, None);
    let runtime = test_parallel_runtime(
        tab_id,
        std::env::temp_dir().join(format!("kasumi-bank-dl-{download_id}.bin")),
        std::env::temp_dir().join(format!("kasumi-bank-dl-{download_id}.part")),
        false,
    );
    manager.parallel_downloads.insert(download_id, runtime);
    manager.bank_download_ids.insert(download_id);
}

pub(super) fn tab_adblock_enabled(manager: &TabManager, tab_id: u64) -> bool {
    manager
        .tabs
        .iter()
        .find(|tab| tab.id == tab_id)
        .map(|tab| tab.adblock_enabled.load(Ordering::Acquire))
        .unwrap_or_else(|| panic!("missing tab {tab_id}"))
}

pub(super) fn tab_blocked_requests(manager: &TabManager, tab_id: u64) -> u32 {
    manager
        .tabs
        .iter()
        .find(|tab| tab.id == tab_id)
        .map(|tab| tab.blocked_requests)
        .unwrap_or_else(|| panic!("missing tab {tab_id}"))
}

pub(super) fn effective_tab_adblock(manager: &TabManager, tab_id: u64) -> bool {
    crate::browser::adblocker::effective_tab_adblock_enabled(
        manager.adblock_enabled.load(Ordering::Acquire),
        tab_adblock_enabled(manager, tab_id),
    )
}

pub(super) fn add_reputation_test_tab(manager: &mut TabManager, id: u64, url: &str) {
    manager.tabs.push(Tab {
        id,
        workspace_id: Workspace::DEFAULT_ID,
        url: url.to_string(),
        title: "Reputation fixture".to_string(),
        is_loading: false,
        can_go_back: false,
        can_go_forward: false,
        blocked_requests: 0,
        adblock_enabled: Arc::new(AtomicBool::new(true)),
        connection_security: crate::events::ConnectionSecurity::Unknown,
        pinned: false,
        state: TabState::Active,
        browser: None,
        favicon: None,
        devtools: super::TabDevTools::default(),
    });
    manager.active_tab_id = Some(id);
    manager.active_workspace_id = Workspace::DEFAULT_ID;
    manager
        .active_tab_by_workspace
        .insert(Workspace::DEFAULT_ID, id);
}

pub(super) fn seed_reputation_generation(manager: &mut TabManager, tab_id: u64, generation: u64) {
    manager
        .tab_active_spawn_generation
        .insert(tab_id, generation);
}

pub(super) fn send_reputation_request(
    manager: &mut TabManager,
    request_id: u64,
    tab_id: u64,
    url: &str,
    generation: u64,
) -> TestReputationCheckCallback {
    let callback = TestReputationCheckCallback::default();
    manager
        .event_sender
        .send(BrowserEvent::ReputationCheckRequested {
            request_id,
            tab_id,
            url: url.to_string(),
            generation,
            callback: ReputationCheckCallback::Test(callback.clone()),
        })
        .expect("send reputation check request");
    manager.pump_events();
    callback
}

pub(super) fn wait_until(
    manager: &mut TabManager,
    mut predicate: impl FnMut(&TabManager) -> bool,
) -> bool {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        let _ = manager.pump_events();
        if predicate(manager) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let _ = manager.pump_events();
    predicate(manager)
}

pub(super) fn wait_for_reputation_callback(
    manager: &mut TabManager,
    callback: &TestReputationCheckCallback,
) -> bool {
    wait_until(manager, |_| callback.calls() > 0)
}

pub(super) fn install_failed_reputation_worker(manager: &mut TabManager, reason: &str) {
    manager.reputation_worker =
        crate::browser::reputation::ReputationWorker::spawn_failed_for_tests(reason);
}

pub(super) fn seed_pending_reputation_check(
    manager: &mut TabManager,
    request_id: u64,
    tab_id: u64,
    url: &str,
    generation: u64,
    created_at: Instant,
    callback: TestReputationCheckCallback,
) {
    manager.pending_reputation_checks.insert(
        request_id,
        PendingReputationCheck {
            tab_id,
            url: url.to_string(),
            generation,
            callback: ReputationCheckCallback::Test(callback),
            created_at,
        },
    );
}
