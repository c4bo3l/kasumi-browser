use super::*;
use crate::config::{create_private_temp_dir, BrowserPreferences, WorkspaceColor, WorkspaceIcon};

fn temp_cache_root(label: &str) -> PathBuf {
    create_private_temp_dir(label).unwrap_or_else(|error| panic!("create temp root: {error}"))
}

fn test_workspace(id: u64, name: &str, prefs: &BrowserPreferences) -> Workspace {
    Workspace {
        id,
        name: name.to_string(),
        icon: WorkspaceIcon::Work,
        color: WorkspaceColor::Blue,
        storage_mode: prefs.workspace_storage_overrides.get(&id).copied(),
        is_default: false,
        is_active: false,
    }
}

#[test]
fn shared_workspaces_reuse_one_shared_bucket_and_cache_dir() {
    let root = temp_cache_root("kasumi-ws-context-shared");
    let first = bucket_for_workspace(1, WorkspaceStorageMode::Shared);
    let second = bucket_for_workspace(2, WorkspaceStorageMode::Shared);
    assert_eq!(first, ContextBucket::Shared);
    assert_eq!(first, second);

    let spec_one = resolve_context_spec(&root, first).unwrap_or_else(|e| panic!("spec: {e}"));
    let spec_two = resolve_context_spec(&root, second).unwrap_or_else(|e| panic!("spec: {e}"));
    assert_eq!(spec_one, spec_two);
    assert_eq!(spec_one.cache_path, Some(root.join("shared")));
    assert!(spec_one.persist_session_cookies);
    assert!(!spec_one.is_ephemeral());
    let path = spec_one.cache_path.as_ref().expect("shared cache path");
    assert!(path.is_absolute());
    assert!(path.starts_with(&root));
    assert!(path.is_dir());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(path)
            .expect("metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o700);
    }

    let mut cache: ContextCache<String> = ContextCache::new();
    let mut created = 0;
    for _ in 0..2 {
        let value = cache
            .get_or_create(first, |bucket| {
                assert_eq!(*bucket, ContextBucket::Shared);
                created += 1;
                Ok("shared-context".to_string())
            })
            .unwrap_or_else(|e| panic!("cache: {e}"));
        assert_eq!(value, "shared-context");
    }
    assert_eq!(created, 1);
    assert_eq!(cache.len(), 1);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn isolated_workspaces_get_distinct_private_cache_dirs() {
    let root = temp_cache_root("kasumi-ws-context-isolated");
    let first = bucket_for_workspace(2, WorkspaceStorageMode::Isolated);
    let second = bucket_for_workspace(3, WorkspaceStorageMode::Isolated);
    assert_eq!(first, ContextBucket::Isolated(2));
    assert_eq!(second, ContextBucket::Isolated(3));
    assert_ne!(first, second);

    let first_spec = resolve_context_spec(&root, first).unwrap_or_else(|e| panic!("spec: {e}"));
    let second_spec = resolve_context_spec(&root, second).unwrap_or_else(|e| panic!("spec: {e}"));
    let first_path = first_spec.cache_path.expect("isolated cache path");
    let second_path = second_spec.cache_path.expect("isolated cache path");
    assert_eq!(first_path, root.join("workspace-2"));
    assert_eq!(second_path, root.join("workspace-3"));
    assert_ne!(first_path, second_path);
    assert!(first_path.is_absolute() && second_path.is_absolute());
    assert!(first_path.starts_with(&root) && second_path.starts_with(&root));
    assert!(first_path.is_dir() && second_path.is_dir());
    assert!(first_spec.persist_session_cookies && second_spec.persist_session_cookies);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for path in [&first_path, &second_path] {
            let mode = std::fs::metadata(path)
                .expect("metadata")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o700);
        }
    }

    let mut cache: ContextCache<u64> = ContextCache::new();
    let a = cache
        .get_or_create(first, |_| Ok(22))
        .unwrap_or_else(|e| panic!("cache: {e}"));
    let b = cache
        .get_or_create(second, |_| Ok(33))
        .unwrap_or_else(|e| panic!("cache: {e}"));
    assert_eq!((a, b), (22, 33));
    assert_eq!(cache.len(), 2);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn private_bucket_is_ephemeral_and_ignores_workspace_roots() {
    let root = temp_cache_root("kasumi-ws-context-private");
    let spec = resolve_context_spec(&root, ContextBucket::Private)
        .unwrap_or_else(|e| panic!("private spec: {e}"));
    assert_eq!(spec.bucket, ContextBucket::Private);
    assert_eq!(spec.cache_path, None);
    assert!(!spec.persist_session_cookies);
    assert!(spec.is_ephemeral());
    assert_eq!(
        context_cache_path(&root, ContextBucket::Private).unwrap_or_else(|e| panic!("path: {e}")),
        None
    );
    assert_eq!(
        std::fs::read_dir(&root).expect("root readable").count(),
        0,
        "private context resolution must not create cache directories"
    );

    // A private context is a distinct cache entry from persisted buckets and
    // can be dropped without disturbing shared or isolated contexts.
    let mut cache: ContextCache<String> = ContextCache::new();
    cache
        .get_or_create(ContextBucket::Shared, |_| Ok("shared".to_string()))
        .expect("shared");
    cache
        .get_or_create(ContextBucket::Private, |_| Ok("private".to_string()))
        .expect("private");
    assert_eq!(
        cache.get(ContextBucket::Private).as_deref(),
        Some("private")
    );
    assert_eq!(
        cache.remove(ContextBucket::Private).as_deref(),
        Some("private")
    );
    assert!(cache.get(ContextBucket::Private).is_none());
    assert_eq!(cache.get(ContextBucket::Shared).as_deref(), Some("shared"));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn context_creation_failure_leaves_cache_empty_and_allows_retry() {
    let root = temp_cache_root("kasumi-ws-context-failure");

    // A file blocking the shared cache path makes directory preparation fail.
    let blocked = root.join("shared");
    std::fs::write(&blocked, b"not a directory").expect("seed blocking file");
    let error = resolve_context_spec(&root, ContextBucket::Shared)
        .expect_err("blocked cache directory must fail");
    assert!(matches!(error, WorkspaceContextError::CacheDir { .. }));

    // Invalid roots also fail closed.
    assert!(resolve_context_spec(Path::new("relative/workspaces"), ContextBucket::Shared).is_err());
    assert!(resolve_context_spec(Path::new(""), ContextBucket::Isolated(2)).is_err());
    assert!(matches!(
        resolve_context_spec(Path::new("/tmp/ws"), ContextBucket::Isolated(0)),
        Err(WorkspaceContextError::InvalidWorkspaceId(0))
    ));
    assert!(matches!(
        resolve_context_spec(
            Path::new("/tmp/ws"),
            ContextBucket::Isolated(Workspace::PRIVATE_ID)
        ),
        Err(WorkspaceContextError::InvalidWorkspaceId(id)) if id == Workspace::PRIVATE_ID
    ));

    // Generic cache creation failure leaves the cache empty.
    let mut cache: ContextCache<String> = ContextCache::new();
    let failed = cache.get_or_create(ContextBucket::Shared, |_| {
        Err(WorkspaceContextError::CreateContext {
            bucket: ContextBucket::Shared,
            reason: "simulated failure".to_string(),
        })
    });
    assert!(failed.is_err());
    assert!(cache.is_empty());
    assert!(cache.get(ContextBucket::Shared).is_none());

    // The next spawn retries and succeeds once the failure is gone.
    let mut calls = 0;
    let created = cache
        .get_or_create(ContextBucket::Shared, |_| {
            calls += 1;
            Ok("recovered".to_string())
        })
        .unwrap_or_else(|e| panic!("retry: {e}"));
    assert_eq!(created, "recovered");
    let reused = cache
        .get_or_create(ContextBucket::Shared, |_| {
            calls += 1;
            Err(WorkspaceContextError::CreateContext {
                bucket: ContextBucket::Shared,
                reason: "must not run".to_string(),
            })
        })
        .unwrap_or_else(|e| panic!("reuse: {e}"));
    assert_eq!(reused, "recovered");
    assert_eq!(calls, 1);
    assert_eq!(cache.len(), 1);

    let _ = std::fs::remove_file(&blocked);
    let retried = resolve_context_spec(&root, ContextBucket::Shared)
        .unwrap_or_else(|e| panic!("retry spec: {e}"));
    assert!(retried.cache_path.is_some());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn isolation_suite_reports_zero_cross_workspace_leaks() {
    let root = temp_cache_root("kasumi-ws-context-suite");

    // Simulated per-bucket cookie, cache, and storage stores. Each simulated
    // browser writes through its resolved context bucket only.
    #[derive(Default)]
    struct Store {
        cookies: BTreeMap<(ContextBucket, String), String>,
        cache: BTreeMap<(ContextBucket, String), Vec<String>>,
        storage: BTreeMap<(ContextBucket, String), String>,
    }
    impl Store {
        fn visit(&mut self, bucket: ContextBucket, origin: &str, token: &str) {
            self.cookies
                .insert((bucket, origin.to_string()), token.to_string());
            self.cache
                .entry((bucket, origin.to_string()))
                .or_default()
                .push(format!("{origin}/app.js"));
            self.storage
                .insert((bucket, origin.to_string()), token.to_string());
        }
        fn token(&self, bucket: ContextBucket, origin: &str) -> Option<&str> {
            self.cookies
                .get(&(bucket, origin.to_string()))
                .map(String::as_str)
        }
        fn cache_for(&self, bucket: ContextBucket, origin: &str) -> &[String] {
            self.cache
                .get(&(bucket, origin.to_string()))
                .map(Vec::as_slice)
                .unwrap_or(&[])
        }
        fn storage_for(&self, bucket: ContextBucket, origin: &str) -> Option<&str> {
            self.storage
                .get(&(bucket, origin.to_string()))
                .map(String::as_str)
        }
    }

    let mut reports: Vec<String> = Vec::new();
    let origin = "https://bank.example";

    // Resolve buckets through the production workspace/preference policy path.
    let prefs = BrowserPreferences {
        workspace_storage_default: WorkspaceStorageMode::Shared,
        workspace_storage_overrides: BTreeMap::from([
            (2, WorkspaceStorageMode::Isolated),
            (3, WorkspaceStorageMode::Isolated),
        ]),
        ..BrowserPreferences::default()
    }
    .normalized();
    let workspace_1 = test_workspace(1, "Personal", &prefs);
    let workspace_2 = test_workspace(2, "Bank A", &prefs);
    let workspace_3 = test_workspace(3, "Bank B", &prefs);
    let workspace_4 = test_workspace(4, "Work", &prefs);
    let private_workspace = Workspace::private_workspace();

    let isolated_a = resolve_workspace_bucket(&workspace_2, &prefs);
    let isolated_b = resolve_workspace_bucket(&workspace_3, &prefs);
    let shared_a = resolve_workspace_bucket(&workspace_1, &prefs);
    let shared_b = resolve_workspace_bucket(&workspace_4, &prefs);
    let private = resolve_workspace_bucket(&private_workspace, &prefs);
    assert_eq!(isolated_a, ContextBucket::Isolated(2));
    assert_eq!(isolated_b, ContextBucket::Isolated(3));
    assert_eq!(shared_a, ContextBucket::Shared);
    assert_eq!(private, ContextBucket::Private);

    let spec_a = resolve_context_spec(&root, isolated_a).expect("isolated a");
    let spec_b = resolve_context_spec(&root, isolated_b).expect("isolated b");
    let spec_shared = resolve_context_spec(&root, shared_a).expect("shared");
    let spec_shared_b = resolve_context_spec(&root, shared_b).expect("shared b");
    let spec_private = resolve_context_spec(&root, private).expect("private");
    if spec_a.cache_path == spec_b.cache_path {
        reports.push("isolated workspaces share a cache path".to_string());
    }
    if spec_a.cache_path != Some(root.join("workspace-2"))
        || spec_b.cache_path != Some(root.join("workspace-3"))
    {
        reports.push("isolated cache paths do not match workspace ids".to_string());
    }
    if spec_private.cache_path.is_some() {
        reports.push("private context has a disk cache path".to_string());
    }
    if shared_a != shared_b || spec_shared != spec_shared_b {
        reports.push("shared workspaces do not reuse the shared bucket".to_string());
    }
    if spec_shared.cache_path != Some(root.join("shared")) {
        reports.push("shared workspace did not resolve to shared cache dir".to_string());
    }
    let root_entries: Vec<String> = std::fs::read_dir(&root)
        .expect("root readable")
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    if root_entries
        .iter()
        .any(|name| name.to_ascii_lowercase().contains("private"))
    {
        reports.push("private context created a disk cache directory".to_string());
    }

    // Context keys come from the production buckets; isolated workspaces get
    // distinct keys while shared workspaces reuse one key.
    let mut contexts: ContextCache<u64> = ContextCache::new();
    let context_a = contexts
        .get_or_create(isolated_a, |_| Ok(102))
        .expect("context a");
    let context_b = contexts
        .get_or_create(isolated_b, |_| Ok(103))
        .expect("context b");
    contexts
        .get_or_create(shared_a, |_| Ok(101))
        .expect("shared context");
    let shared_context_b = contexts
        .get_or_create(shared_b, |_| Ok(999))
        .expect("shared context reuse");
    if context_a == context_b {
        reports.push("isolated workspaces share a context key".to_string());
    }
    if shared_context_b != 101 {
        reports.push("shared workspaces created a second context".to_string());
    }

    let mut store = Store::default();
    store.visit(isolated_a, origin, "cookie-a");
    store.visit(isolated_b, origin, "cookie-b");
    store.visit(shared_a, origin, "shared-session");
    store.visit(private, origin, "private-session");

    // Zero leaks: each isolated workspace sees only its own cookie, cache, and
    // storage entries, and the shared session is intentionally shared.
    if store.token(isolated_a, origin) != Some("cookie-a") {
        reports.push("isolated workspace A lost its cookie".to_string());
    }
    if store.token(isolated_b, origin) != Some("cookie-b") {
        reports.push("isolated workspace B lost its cookie".to_string());
    }
    if store.token(isolated_a, origin) == store.token(isolated_b, origin) {
        reports.push("cookie crossed between isolated workspaces".to_string());
    }
    if store.cache_for(isolated_a, origin) != [format!("{origin}/app.js")]
        || store.cache_for(isolated_b, origin) != [format!("{origin}/app.js")]
    {
        reports.push("cache crossed between isolated workspaces".to_string());
    }
    if store.storage_for(isolated_a, origin) != Some("cookie-a")
        || store.storage_for(isolated_b, origin) != Some("cookie-b")
    {
        reports.push("storage crossed between isolated workspaces".to_string());
    }
    for ((bucket, _origin), value) in &store.cookies {
        if *bucket == isolated_a && value == "cookie-b" {
            reports.push("isolated A observed B's cookie".to_string());
        }
        if *bucket == isolated_b && value == "cookie-a" {
            reports.push("isolated B observed A's cookie".to_string());
        }
    }
    if store.token(shared_b, origin) != Some("shared-session") {
        reports.push("shared workspaces did not reuse the shared session".to_string());
    }
    if [isolated_a, isolated_b, shared_a]
        .iter()
        .any(|bucket| store.token(*bucket, origin) == Some("private-session"))
    {
        reports.push("private cookie leaked into a persistent bucket".to_string());
    }

    // Ending the private session drops its ephemeral context; nothing private
    // remains in the persistent stores or on disk.
    let mut cache: ContextCache<&str> = ContextCache::new();
    cache
        .get_or_create(private, |_| Ok("ephemeral"))
        .expect("private cache");
    assert!(cache.remove(private).is_some());
    assert!(cache.get(private).is_none());
    let mut remaining_private = 0;
    if let Ok(entries) = std::fs::read_dir(&root) {
        for entry in entries.flatten() {
            if entry.file_name().to_string_lossy().contains("private") {
                remaining_private += 1;
            }
        }
    }
    if remaining_private != 0 {
        reports.push("private cache directory survived".to_string());
    }

    assert!(
        reports.is_empty(),
        "workspace isolation suite reported leaks: {reports:?}"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[test]
fn pre_existing_persistent_cache_dirs_are_tightened_to_0700() {
    use std::os::unix::fs::PermissionsExt;
    let root = temp_cache_root("kasumi-ws-context-perms");
    let shared = root.join("shared");
    let isolated = root.join("workspace-2");
    for path in [&shared, &isolated] {
        std::fs::create_dir(path).expect("seed pre-existing cache dir");
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o777))
            .expect("make pre-existing dir permissive");
        assert_eq!(
            std::fs::metadata(path)
                .expect("metadata")
                .permissions()
                .mode()
                & 0o777,
            0o777
        );
    }

    let shared_spec = resolve_context_spec(&root, ContextBucket::Shared)
        .unwrap_or_else(|e| panic!("shared spec: {e}"));
    let isolated_spec = resolve_context_spec(&root, ContextBucket::Isolated(2))
        .unwrap_or_else(|e| panic!("isolated spec: {e}"));
    assert_eq!(shared_spec.cache_path.as_deref(), Some(shared.as_path()));
    assert_eq!(
        isolated_spec.cache_path.as_deref(),
        Some(isolated.as_path())
    );
    for path in [&shared, &isolated] {
        let mode = std::fs::metadata(path)
            .expect("metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o700, "persistent leaf dir must be tightened to 0700");
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn workspace_ids_are_not_reused_while_cache_dir_exists() {
    let root = temp_cache_root("kasumi-ws-context-ids");
    assert_eq!(next_available_workspace_id(&root, &[1]), Some(2));
    assert_eq!(next_available_workspace_id(&root, &[1, 2]), Some(3));

    let leftover = root.join("workspace-3");
    std::fs::create_dir(&leftover).expect("seed leftover cache dir");
    assert_eq!(
        next_available_workspace_id(&root, &[1, 2]),
        Some(4),
        "id with an existing isolated cache dir must not be reused"
    );

    let leftover_four = root.join("workspace-4");
    std::fs::create_dir(&leftover_four).expect("seed second leftover");
    assert_eq!(next_available_workspace_id(&root, &[1, 2]), Some(5));

    remove_context_cache_dir(&root, 3).expect("remove leftover");
    assert!(!leftover.exists());
    assert_eq!(next_available_workspace_id(&root, &[1, 2]), Some(3));

    // Deleting a missing directory is a no-op.
    remove_context_cache_dir(&root, 99).expect("missing cache dir is fine");
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[test]
fn deleting_cache_dir_refuses_symlink_targets() {
    let root = temp_cache_root("kasumi-ws-context-symlink");
    let outside = root.join("outside-target");
    std::fs::create_dir(&outside).expect("seed outside target");
    std::fs::write(outside.join("keep.txt"), b"keep").expect("seed file");
    let link = root.join("workspace-2");
    std::os::unix::fs::symlink(&outside, &link).expect("seed symlink");

    let error = remove_context_cache_dir(&root, 2).expect_err("symlink must be refused");
    assert!(matches!(error, WorkspaceContextError::CacheDir { .. }));
    assert!(outside.join("keep.txt").is_file());
    assert!(std::fs::symlink_metadata(&link)
        .expect("symlink remains")
        .file_type()
        .is_symlink());

    // A symlinked bucket dir also cannot be prepared for use.
    assert!(resolve_context_spec(&root, ContextBucket::Isolated(2)).is_err());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn banking_bucket_is_distinct_root_bound_private_dir_and_policy_is_forced() {
    let root = temp_cache_root("kasumi-ws-context-bank");
    let prefs = BrowserPreferences {
        workspace_storage_default: WorkspaceStorageMode::Shared,
        ..BrowserPreferences::default()
    }
    .normalized();
    let bank = Workspace::bank_workspace();
    assert_eq!(bank.id, Workspace::BANK_ID);
    assert!(Workspace::is_bank_id(bank.id));
    assert!(Workspace::is_reserved_ephemeral_id(bank.id));
    assert_eq!(resolve_workspace_bucket(&bank, &prefs), ContextBucket::Bank);
    assert_eq!(
        resolve_storage_bucket(
            Workspace::BANK_ID,
            false,
            Some(WorkspaceStorageMode::Shared),
            WorkspaceStorageMode::Shared
        ),
        ContextBucket::Bank
    );
    assert_eq!(
        bucket_for_workspace(Workspace::BANK_ID, WorkspaceStorageMode::Shared),
        ContextBucket::Bank
    );
    // Normal workspace policy stays Shared/Isolated only.
    assert_eq!(
        resolve_storage_bucket(
            2,
            false,
            Some(WorkspaceStorageMode::Shared),
            WorkspaceStorageMode::Shared
        ),
        ContextBucket::Shared
    );
    assert_eq!(
        resolve_storage_bucket(
            2,
            false,
            Some(WorkspaceStorageMode::Isolated),
            WorkspaceStorageMode::Shared
        ),
        ContextBucket::Isolated(2)
    );

    let spec = resolve_context_spec(&root, ContextBucket::Bank)
        .unwrap_or_else(|error| panic!("bank spec: {error}"));
    let path = spec.cache_path.clone().expect("bank cache path");
    assert_eq!(path, root.join("bank"));
    assert!(path.is_absolute() && path.starts_with(&root));
    assert!(spec.persist_session_cookies);
    assert!(!spec.is_ephemeral());
    assert!(path.is_dir());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path)
            .expect("metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o700);
    }
    // A bank context never creates shared or isolated cache directories.
    let entries: Vec<String> = std::fs::read_dir(&root)
        .expect("root readable")
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(entries, vec!["bank".to_string()]);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn banking_startup_purge_and_removal_only_touch_bank_and_refuse_symlinks() {
    let root = temp_cache_root("kasumi-ws-context-bank-purge");
    let bank = root.join("bank");
    let shared = root.join("shared");
    let isolated = root.join("workspace-2");
    for dir in [&bank, &shared, &isolated] {
        std::fs::create_dir(dir).expect("seed cache dir");
        std::fs::write(dir.join("keep.txt"), b"keep").expect("seed cache file");
    }
    assert!(purge_stale_bank_cache(&root).expect("purge bank"));
    assert!(!bank.exists());
    assert!(shared.join("keep.txt").is_file());
    assert!(isolated.join("keep.txt").is_file());
    assert!(!purge_stale_bank_cache(&root).expect("second purge is a no-op"));

    // Removing the bank cache directory preserves other workspace buckets.
    std::fs::create_dir(&bank).expect("reseed bank");
    std::fs::write(bank.join("cookie"), b"secret").expect("seed bank file");
    remove_bank_cache_dir(&root).expect("remove bank cache");
    assert!(!bank.exists());
    assert!(shared.join("keep.txt").is_file());
    assert!(isolated.join("keep.txt").is_file());

    #[cfg(unix)]
    {
        let outside = root.join("outside-target");
        std::fs::create_dir(&outside).expect("seed outside");
        std::fs::write(outside.join("keep.txt"), b"keep").expect("seed outside file");
        let link = root.join("bank");
        std::os::unix::fs::symlink(&outside, &link).expect("seed symlink");
        assert!(purge_stale_bank_cache(&root).is_err());
        assert!(remove_bank_cache_dir(&root).is_err());
        assert!(outside.join("keep.txt").is_file());
        assert!(std::fs::symlink_metadata(&link)
            .expect("symlink remains")
            .file_type()
            .is_symlink());
        std::fs::remove_file(&link).expect("remove symlink");
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn banking_failure_report_round_trips_and_refuses_non_files() {
    let root = temp_cache_root("kasumi-ws-context-bank-report");
    assert_eq!(take_bank_failure_report(&root).expect("no report"), None);
    persist_bank_failure_report(&root, "cleanup failed at FlushStore").expect("persist report");
    let path = bank_failure_report_path(&root);
    assert!(path.is_file());
    assert_eq!(
        take_bank_failure_report(&root).expect("take report"),
        Some("cleanup failed at FlushStore".to_string())
    );
    assert!(!path.exists());
    assert_eq!(
        take_bank_failure_report(&root).expect("removed report"),
        None
    );

    std::fs::create_dir(&path).expect("seed directory at report path");
    assert!(persist_bank_failure_report(&root, "should fail").is_err());
    assert!(take_bank_failure_report(&root).is_err());
    std::fs::remove_dir(&path).expect("remove directory");

    #[cfg(unix)]
    {
        let outside = root.join("outside-report");
        std::fs::write(&outside, b"untouched").expect("seed outside");
        std::os::unix::fs::symlink(&outside, &path).expect("seed report symlink");
        assert!(persist_bank_failure_report(&root, "must not write").is_err());
        assert!(take_bank_failure_report(&root).is_err());
        assert_eq!(
            std::fs::read(&outside).expect("outside readable"),
            b"untouched"
        );
        std::fs::remove_file(&path).expect("remove symlink");
    }
    let _ = std::fs::remove_dir_all(&root);
}

struct FakeCredentialSink {
    available: Vec<&'static str>,
    fail: Vec<&'static str>,
    set_calls: Vec<(String, bool)>,
}

impl CredentialPreferenceSink for FakeCredentialSink {
    fn has_preference(&mut self, name: &str) -> bool {
        self.available.iter().any(|candidate| *candidate == name)
    }

    fn set_bool_preference(&mut self, name: &str, value: bool) -> Result<(), String> {
        self.set_calls.push((name.to_string(), value));
        if self.fail.iter().any(|candidate| *candidate == name) {
            Err(format!("{name} rejected"))
        } else {
            Ok(())
        }
    }
}

#[test]
fn banking_credential_lockdown_requires_all_required_prefs_and_is_best_effort_for_optional() {
    assert_eq!(
        BANKING_REQUIRED_CREDENTIAL_PREFERENCES,
        [
            "credentials_enable_service",
            "autofill.profile_enabled",
            "autofill.credit_card_enabled",
        ]
    );
    assert_eq!(
        BANKING_OPTIONAL_CREDENTIAL_PREFERENCES,
        [
            "credentials_enable_autosignin",
            "credentials_enable_passkeys",
        ]
    );

    let mut all_available = FakeCredentialSink {
        available: BANKING_REQUIRED_CREDENTIAL_PREFERENCES
            .into_iter()
            .chain(BANKING_OPTIONAL_CREDENTIAL_PREFERENCES)
            .collect(),
        fail: Vec::new(),
        set_calls: Vec::new(),
    };
    let report = apply_banking_credential_lockdown(&mut all_available);
    assert!(report.ready());
    assert_eq!(report.required.len(), 3);
    assert_eq!(report.optional.len(), 2);
    assert!(report
        .required
        .iter()
        .all(|(_, status)| { *status == CredentialPreferenceStatus::Applied }));
    assert!(report
        .optional
        .iter()
        .all(|(_, status)| *status == CredentialPreferenceStatus::Applied));
    assert_eq!(all_available.set_calls.len(), 5);
    assert!(all_available.set_calls.iter().all(|(_, value)| !*value));

    // Missing optional prefs are ignored.
    let mut optional_missing = FakeCredentialSink {
        available: BANKING_REQUIRED_CREDENTIAL_PREFERENCES.to_vec(),
        fail: Vec::new(),
        set_calls: Vec::new(),
    };
    let report = apply_banking_credential_lockdown(&mut optional_missing);
    assert!(report.ready());
    assert_eq!(report.optional.len(), 2);
    assert!(report
        .optional
        .iter()
        .all(|(_, status)| { *status == CredentialPreferenceStatus::Missing }));
    assert_eq!(optional_missing.set_calls.len(), 3);

    // Optional failures do not block Banking spawns.
    let mut optional_fail = FakeCredentialSink {
        available: BANKING_REQUIRED_CREDENTIAL_PREFERENCES
            .into_iter()
            .chain(BANKING_OPTIONAL_CREDENTIAL_PREFERENCES)
            .collect(),
        fail: vec!["credentials_enable_passkeys"],
        set_calls: Vec::new(),
    };
    let report = apply_banking_credential_lockdown(&mut optional_fail);
    assert!(report.ready());
    assert!(report.optional.iter().any(|(name, status)| {
        *name == "credentials_enable_passkeys"
            && matches!(status, CredentialPreferenceStatus::Failed(_))
    }));

    // Missing or failed required prefs fail closed with a clear summary.
    let mut missing_required = FakeCredentialSink {
        available: vec!["credentials_enable_service", "autofill.profile_enabled"],
        fail: Vec::new(),
        set_calls: Vec::new(),
    };
    let report = apply_banking_credential_lockdown(&mut missing_required);
    assert!(!report.ready());
    let summary = report.error_summary().expect("required failure summary");
    assert!(summary.contains("autofill.credit_card_enabled"));

    let mut failed_required = FakeCredentialSink {
        available: BANKING_REQUIRED_CREDENTIAL_PREFERENCES.to_vec(),
        fail: vec!["credentials_enable_service"],
        set_calls: Vec::new(),
    };
    let report = apply_banking_credential_lockdown(&mut failed_required);
    assert!(!report.ready());
    let summary = report.error_summary().expect("failed required summary");
    assert!(summary.contains("credentials_enable_service"));
}

#[test]
fn banking_cleanup_coordinator_runs_steps_in_order_and_is_callback_driven() {
    let start = Instant::now();
    let mut coordinator = BankCleanupCoordinator::new(true);
    assert_eq!(coordinator.steps(), &BankClearStep::ALL);
    assert_eq!(
        coordinator.current_step(),
        Some(BankClearStep::CloseAllConnections)
    );
    assert!(!coordinator.is_complete());
    assert!(!coordinator.on_step_success(BankClearStep::CloseAllConnections, start));

    for (index, step) in BankClearStep::ALL.iter().enumerate() {
        let now = start + Duration::from_millis(index as u64);
        assert_eq!(coordinator.take_ready_step(now), Some(*step));
        assert!(
            coordinator.take_ready_step(now).is_none(),
            "step must not run twice while awaiting its callback"
        );
        let completed = coordinator.on_step_success(*step, now);
        assert_eq!(completed, index + 1 == BankClearStep::ALL.len());
    }
    assert!(coordinator.is_complete());
    assert_eq!(coordinator.current_step(), None);
    assert_eq!(coordinator.take_ready_step(start), None);
    assert_eq!(coordinator.next_deadline(), None);
    // Stale results are ignored after completion.
    assert!(!coordinator.on_step_success(BankClearStep::FlushStore, start));
    assert_eq!(
        coordinator.on_step_failure(BankClearStep::FlushStore, "late", start),
        None
    );

    let cache_only = BankCleanupCoordinator::new(false);
    assert_eq!(cache_only.steps(), &[BankClearStep::RemoveCacheDir]);
}

#[test]
fn banking_cleanup_coordinator_retries_with_backoff_and_expires_missing_callbacks() {
    let start = Instant::now();
    assert_eq!(bank_clear_retry_delay(0), BANK_CLEAR_RETRY_BASE);
    assert_eq!(bank_clear_retry_delay(1), BANK_CLEAR_RETRY_BASE);
    assert_eq!(bank_clear_retry_delay(2), BANK_CLEAR_RETRY_BASE * 2);
    assert_eq!(bank_clear_retry_delay(64), BANK_CLEAR_RETRY_MAX);

    let mut coordinator = BankCleanupCoordinator::new(true);
    let step = coordinator
        .take_ready_step(start)
        .expect("first step ready");
    assert_eq!(step, BankClearStep::CloseAllConnections);
    let delay = coordinator
        .on_step_failure(step, "schedule failed", start)
        .expect("failure schedules retry");
    assert_eq!(delay, bank_clear_retry_delay(1));
    assert_eq!(coordinator.attempts(), 1);
    assert_eq!(coordinator.last_error(), Some("schedule failed"));
    assert!(coordinator
        .take_ready_step(start + delay - Duration::from_millis(1))
        .is_none());
    assert_eq!(
        coordinator.take_ready_step(start + delay),
        Some(step),
        "retry must target the same step"
    );
    assert!(coordinator.is_awaiting());

    // A callback that never arrives fails the step on timeout and backs off.
    let timed_out_at = start + delay + BANK_CLEAR_STEP_TIMEOUT;
    let (expired_step, retry_delay, error) = coordinator
        .expire_awaiting(timed_out_at, BANK_CLEAR_STEP_TIMEOUT)
        .expect("timeout expires the awaited callback");
    assert_eq!(expired_step, step);
    assert_eq!(retry_delay, bank_clear_retry_delay(2));
    assert!(error.contains("timed out"));
    assert_eq!(coordinator.attempts(), 2);
    assert!(coordinator
        .expire_awaiting(timed_out_at, BANK_CLEAR_STEP_TIMEOUT)
        .is_none());
    assert_eq!(
        coordinator.next_deadline(),
        Some(timed_out_at + retry_delay)
    );
}

#[cfg(unix)]
#[test]
fn symlinked_cache_ancestors_are_rejected() {
    use std::os::unix::fs::symlink;

    let base = temp_cache_root("kasumi-ws-symlink");
    let outside = base.join("outside");
    std::fs::create_dir_all(outside.join("workspaces")).expect("outside workspaces");
    let cache = base.join("cache");
    symlink(&base.join("outside"), &cache).expect("cache symlink");
    let root = cache.join("workspaces");
    assert!(
        resolve_context_spec(&root, ContextBucket::Isolated(2)).is_err(),
        "cache ancestor symlink must be rejected"
    );

    let base2 = temp_cache_root("kasumi-ws-symlink-leaf");
    let cache2 = base2.join("cache");
    std::fs::create_dir_all(&cache2).expect("cache dir");
    symlink(outside.join("workspaces"), cache2.join("workspaces")).expect("workspaces symlink");
    let root2 = cache2.join("workspaces");
    assert!(
        resolve_context_spec(&root2, ContextBucket::Shared).is_err(),
        "workspaces symlink must be rejected"
    );
    let _ = std::fs::remove_dir_all(&base);
    let _ = std::fs::remove_dir_all(&base2);
}

#[test]
fn failure_reports_are_bounded_private_and_refuse_symlinks() {
    let root = temp_cache_root("kasumi-bank-report");
    persist_bank_failure_report(&root, "cleanup failed").expect("persist report");
    let path = bank_failure_report_path(&root);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path)
            .expect("report metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }
    assert_eq!(
        take_bank_failure_report(&root).expect("read report"),
        Some("cleanup failed".to_string())
    );
    assert!(!path.exists());

    std::fs::write(&path, vec![b'x'; 16 * 1024]).expect("oversized report");
    assert!(
        take_bank_failure_report(&root).is_err(),
        "oversized failure report must fail closed"
    );
    std::fs::remove_file(&path).expect("remove oversized report");

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let target = root.join("target.txt");
        std::fs::write(&target, b"not a report").expect("target");
        symlink(&target, &path).expect("report symlink");
        assert!(take_bank_failure_report(&root).is_err());
        assert!(persist_bank_failure_report(&root, "x").is_err());
        assert_eq!(
            std::fs::read(&target).expect("target intact"),
            b"not a report"
        );
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn startup_orphan_purge_removes_only_unknown_workspace_dirs() {
    let root = temp_cache_root("kasumi-ws-orphan");
    for dir in ["shared", "workspace-2", "workspace-9"] {
        std::fs::create_dir_all(root.join(dir)).expect("seed dir");
    }
    std::fs::write(root.join("workspace-9/old.txt"), b"old").expect("seed orphan file");
    let removed = purge_orphaned_workspace_caches(&root, &[1, 2]).expect("purge");
    assert_eq!(removed, vec![9]);
    assert!(root.join("shared").exists());
    assert!(root.join("workspace-2").exists());
    assert!(!root.join("workspace-9").exists());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn workspace_id_high_water_prevents_reuse_after_delete_and_cleanup() {
    let root = temp_cache_root("kasumi-ws-highwater");
    assert_eq!(reserve_next_workspace_id(&root, &[1, 2]), Some(3));
    assert_eq!(next_available_workspace_id(&root, &[1]), Some(4));
    ensure_workspace_id_high_water(&root, 9).expect("persist high water floor");
    assert_eq!(next_available_workspace_id(&root, &[1]), Some(9));
    let floor_path = root.join(".workspace-id-high-water");
    assert_eq!(
        std::fs::read_to_string(&floor_path).expect("floor readable"),
        "9\n"
    );
    // Atomic replace leaves no temporary files behind.
    let temp_leftovers: Vec<String> = std::fs::read_dir(&root)
        .expect("root readable")
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.contains(".tmp-"))
        .collect();
    assert!(
        temp_leftovers.is_empty(),
        "temp leftovers: {temp_leftovers:?}"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn corrupt_or_unwritable_high_water_floor_fails_closed() {
    let root = temp_cache_root("kasumi-ws-highwater-corrupt");
    let floor_path = root.join(".workspace-id-high-water");
    assert_eq!(next_available_workspace_id(&root, &[1]), Some(2));
    std::fs::write(&floor_path, b"not-a-number").expect("seed corrupt floor");
    assert!(ensure_workspace_id_high_water(&root, 5).is_err());
    assert_eq!(
        next_available_workspace_id(&root, &[1]),
        None,
        "corrupt floor must not fall back to 0 and reuse ids"
    );
    assert_eq!(reserve_next_workspace_id(&root, &[1]), None);

    // A directory at the floor path is also corrupt and fails closed.
    std::fs::remove_file(&floor_path).expect("remove corrupt floor");
    std::fs::create_dir(&floor_path).expect("seed directory floor");
    assert!(ensure_workspace_id_high_water(&root, 5).is_err());
    assert_eq!(next_available_workspace_id(&root, &[1]), None);
    std::fs::remove_dir(&floor_path).expect("remove directory floor");

    #[cfg(unix)]
    {
        let target = root.join("target-floor");
        std::fs::write(&target, b"11\n").expect("seed symlink target");
        std::os::unix::fs::symlink(&target, &floor_path).expect("symlink floor");
        assert!(ensure_workspace_id_high_water(&root, 5).is_err());
        assert_eq!(next_available_workspace_id(&root, &[1]), None);
        assert_eq!(std::fs::read(&target).expect("target intact"), b"11\n");
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn profile_paths_are_explicit_direct_children_of_the_profile_root() {
    let root = temp_cache_root("kasumi-ws-direct-child");
    for (bucket, expected_name) in [
        (ContextBucket::Shared, "shared"),
        (ContextBucket::Isolated(2), "workspace-2"),
        (ContextBucket::Bank, "bank"),
    ] {
        let path = context_cache_path(&root, bucket)
            .expect("direct child path")
            .expect("persistent path");
        assert_eq!(path.parent(), Some(root.as_path()));
        assert_eq!(
            path.file_name().and_then(|name| name.to_str()),
            Some(expected_name)
        );
        validate_direct_child_profile_path(&root, bucket, &path).expect("valid direct child");
    }
    let nested = root.join("workspaces").join("shared");
    assert!(
        validate_direct_child_profile_path(&root, ContextBucket::Shared, &nested).is_err(),
        "nested legacy path must be rejected before any CEF call"
    );
    let wrong_name = root.join("workspace-3");
    assert!(
        validate_direct_child_profile_path(&root, ContextBucket::Isolated(2), &wrong_name).is_err()
    );
    assert!(validate_direct_child_profile_path(
        &root,
        ContextBucket::Isolated(2),
        &root.join("shared")
    )
    .is_err());
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[test]
fn symlinked_data_dir_is_rejected_while_os_parent_symlink_is_allowed() {
    use std::os::unix::fs::symlink;

    let base = temp_cache_root("kasumi-ws-data-symlink");
    let outside = base.join("outside");
    std::fs::create_dir_all(&outside).expect("outside dir");
    let data = base.join("data");
    symlink(&outside, &data).expect("data symlink");
    let profile_root = data.join("cache");
    assert!(
        resolve_context_spec(&profile_root, ContextBucket::Shared).is_err(),
        "symlinked data dir above the profile root must be rejected"
    );
    assert!(!outside.join("cache").exists());
    let _ = std::fs::remove_dir_all(&base);

    // A real data dir reached through a legitimate OS parent symlink (/tmp on
    // macOS) still works.
    let data_dir = crate::config::create_private_temp_dir_in(Path::new("/tmp"), "kasumi-ws-tmp")
        .expect("create /tmp data dir");
    let profile_root = data_dir.join("cache");
    resolve_context_spec(&profile_root, ContextBucket::Shared)
        .expect("OS parent symlink must remain allowed");
    let _ = std::fs::remove_dir_all(&data_dir);
}

#[test]
fn legacy_layout_migration_moves_floor_and_report_and_removes_tree() {
    let root = temp_cache_root("kasumi-ws-legacy-migrate");
    let legacy = root.join(LEGACY_WORKSPACES_DIR_NAME);
    std::fs::create_dir_all(legacy.join("shared")).expect("legacy shared");
    std::fs::create_dir_all(legacy.join("workspace-2")).expect("legacy isolated");
    std::fs::create_dir_all(legacy.join("bank")).expect("legacy bank");
    std::fs::write(legacy.join("shared/profile-file"), b"legacy").expect("legacy file");
    std::fs::write(legacy.join(".workspace-id-high-water"), b"9\n").expect("legacy floor");
    std::fs::write(
        legacy.join("bank-cleanup-failure.txt"),
        b"cleanup failed at FlushStore",
    )
    .expect("legacy report");
    ensure_workspace_id_high_water(&root, 4).expect("existing floor");

    let outcome = migrate_legacy_workspace_layout(&root).expect("migration succeeds");
    assert!(outcome.migrated_floor);
    assert!(outcome.migrated_report);
    assert!(outcome.removed_legacy_tree);
    assert!(outcome.quarantined_path.is_none());
    assert!(!legacy.exists());
    assert_eq!(
        std::fs::read_to_string(root.join(".workspace-id-high-water")).expect("floor moved"),
        "9\n"
    );
    assert_eq!(next_available_workspace_id(&root, &[1]), Some(9));
    assert_eq!(
        take_bank_failure_report(&root).expect("report moved"),
        Some("cleanup failed at FlushStore".to_string())
    );
    // No quarantine residue remains after a clean removal.
    let residue: Vec<String> = std::fs::read_dir(&root)
        .expect("root readable")
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.contains("quarantine"))
        .collect();
    assert!(
        residue.is_empty(),
        "unexpected quarantine residue: {residue:?}"
    );

    // Fresh profile root is a no-op.
    let fresh = temp_cache_root("kasumi-ws-legacy-fresh");
    let noop = migrate_legacy_workspace_layout(&fresh).expect("fresh migration");
    assert_eq!(noop, LegacyLayoutMigration::default());
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&fresh);
}

#[cfg(unix)]
#[test]
fn legacy_layout_symlink_or_irregular_content_quarantines_and_fails_closed() {
    use std::os::unix::fs::symlink;

    let root = temp_cache_root("kasumi-ws-legacy-quarantine");
    let outside = temp_cache_root("kasumi-ws-legacy-outside");
    std::fs::write(outside.join("keep.txt"), b"keep").expect("outside file");
    let legacy = root.join(LEGACY_WORKSPACES_DIR_NAME);
    std::fs::create_dir_all(&legacy).expect("legacy dir");
    symlink(outside.join("keep.txt"), legacy.join("linked-profile")).expect("legacy symlink");
    let error = migrate_legacy_workspace_layout(&root).expect_err("symlink must fail closed");
    assert!(matches!(error, WorkspaceContextError::LegacyLayout { .. }));
    assert!(!legacy.exists());
    let quarantined: Vec<PathBuf> = std::fs::read_dir(&root)
        .expect("root readable")
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(".legacy-workspaces-quarantine-"))
        })
        .collect();
    assert_eq!(quarantined.len(), 1);
    assert!(
        std::fs::symlink_metadata(quarantined[0].join("linked-profile"))
            .expect("quarantine symlink preserved")
            .file_type()
            .is_symlink()
    );
    assert_eq!(
        std::fs::read(outside.join("keep.txt")).expect("outside readable"),
        b"keep"
    );

    // A symlinked legacy tree itself is quarantined without following it.
    let root2 = temp_cache_root("kasumi-ws-legacy-root-symlink");
    symlink(&outside, root2.join(LEGACY_WORKSPACES_DIR_NAME)).expect("legacy root symlink");
    assert!(migrate_legacy_workspace_layout(&root2).is_err());
    assert_eq!(
        std::fs::read(outside.join("keep.txt")).expect("outside still readable"),
        b"keep"
    );

    // Destination report symlink is refused before moving legacy data.
    let root3 = temp_cache_root("kasumi-ws-legacy-dest-report");
    std::fs::create_dir_all(root3.join(LEGACY_WORKSPACES_DIR_NAME)).expect("legacy dir 3");
    let target = root3.join("target-report");
    std::fs::write(&target, b"target").expect("target report");
    symlink(&target, bank_failure_report_path(&root3)).expect("destination report symlink");
    assert!(migrate_legacy_workspace_layout(&root3).is_err());
    assert_eq!(std::fs::read(&target).expect("target intact"), b"target");
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&outside);
    let _ = std::fs::remove_dir_all(&root2);
    let _ = std::fs::remove_dir_all(&root3);
}

#[test]
fn bank_failure_report_uses_dot_prefixed_name() {
    let root = temp_cache_root("kasumi-ws-bank-report-name");
    let path = bank_failure_report_path(&root);
    assert_eq!(
        path.file_name().and_then(|name| name.to_str()),
        Some(".bank-cleanup-failure.txt")
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn legacy_layout_with_both_report_names_moves_one_and_removes_duplicate() {
    let root = temp_cache_root("kasumi-ws-legacy-both-reports");
    let legacy = root.join(LEGACY_WORKSPACES_DIR_NAME);
    std::fs::create_dir_all(&legacy).expect("legacy dir");
    std::fs::write(
        legacy.join(LEGACY_BANK_FAILURE_REPORT_FILE),
        b"first legacy report",
    )
    .expect("legacy report");
    std::fs::write(
        legacy.join(BANK_FAILURE_REPORT_FILE),
        b"duplicate legacy report",
    )
    .expect("second legacy report");
    let destination = bank_failure_report_path(&root);
    assert!(!destination.exists());

    let outcome = migrate_legacy_workspace_layout(&root).expect("migration succeeds");
    assert!(outcome.migrated_report);
    assert!(outcome.removed_legacy_tree);
    assert!(!legacy.exists());
    assert_eq!(
        std::fs::read_to_string(&destination).expect("destination report exists"),
        "first legacy report"
    );
    assert_eq!(
        take_bank_failure_report(&root).expect("report readable"),
        Some("first legacy report".to_string())
    );
    assert!(!destination.exists());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn legacy_layout_report_only_migration_and_duplicate_with_existing_destination() {
    let root = temp_cache_root("kasumi-ws-legacy-report-only");
    let legacy = root.join(LEGACY_WORKSPACES_DIR_NAME);
    std::fs::create_dir_all(&legacy).expect("legacy dir");
    std::fs::write(
        legacy.join(LEGACY_BANK_FAILURE_REPORT_FILE),
        b"older legacy report",
    )
    .expect("legacy report");
    std::fs::write(bank_failure_report_path(&root), b"current report")
        .expect("existing destination report");

    let outcome = migrate_legacy_workspace_layout(&root).expect("migration succeeds");
    assert!(!outcome.migrated_report);
    assert!(outcome.removed_legacy_tree);
    assert!(!legacy.exists());
    assert_eq!(
        take_bank_failure_report(&root).expect("current report intact"),
        Some("current report".to_string())
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[test]
fn legacy_layout_symlinked_or_corrupt_report_fails_migration_closed() {
    use std::os::unix::fs::symlink;

    let root = temp_cache_root("kasumi-ws-legacy-bad-report");
    let legacy = root.join(LEGACY_WORKSPACES_DIR_NAME);
    std::fs::create_dir_all(&legacy).expect("legacy dir");
    let outside = temp_cache_root("kasumi-ws-legacy-report-outside");
    std::fs::write(outside.join("target.txt"), b"target").expect("outside target");
    symlink(
        outside.join("target.txt"),
        legacy.join(LEGACY_BANK_FAILURE_REPORT_FILE),
    )
    .expect("legacy report symlink");
    let error = migrate_legacy_workspace_layout(&root).expect_err("symlink report refused");
    assert!(matches!(error, WorkspaceContextError::LegacyLayout { .. }));
    assert!(!legacy.exists(), "unsafe legacy tree must be quarantined");
    assert_eq!(
        std::fs::read(outside.join("target.txt")).expect("target intact"),
        b"target"
    );
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&outside);

    // A corrupt legacy floor fails migration and quarantines the tree.
    let root2 = temp_cache_root("kasumi-ws-legacy-corrupt-floor");
    let legacy2 = root2.join(LEGACY_WORKSPACES_DIR_NAME);
    std::fs::create_dir_all(&legacy2).expect("legacy dir 2");
    std::fs::write(legacy2.join(WORKSPACE_ID_HIGH_WATER_FILE), b"not-a-number")
        .expect("corrupt legacy floor");
    assert!(
        migrate_legacy_workspace_layout(&root2).is_err(),
        "corrupt floor refused"
    );
    assert!(!legacy2.exists());
    let _ = std::fs::remove_dir_all(&root2);
}

#[test]
fn legacy_layout_quarantine_removal_failure_reports_and_preserves_quarantine() {
    let root = temp_cache_root("kasumi-ws-legacy-remove-fail");
    let legacy = root.join(LEGACY_WORKSPACES_DIR_NAME);
    std::fs::create_dir_all(legacy.join("shared")).expect("legacy shared dir");
    std::fs::write(legacy.join("shared/profile-file"), b"legacy-profile")
        .expect("legacy profile file");
    let attempted = std::cell::RefCell::new(Vec::new());
    let result = migrate_legacy_workspace_layout_with_remover(&root, |path| {
        attempted.borrow_mut().push(path.to_path_buf());
        Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "injected quarantine removal failure",
        ))
    });
    let error = result.expect_err("injected removal failure must fail migration closed");
    let quarantined: Vec<PathBuf> = std::fs::read_dir(&root)
        .expect("root readable")
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(".legacy-workspaces-quarantine-"))
        })
        .collect();
    assert_eq!(
        quarantined.len(),
        1,
        "quarantine directory must be preserved"
    );
    let quarantine = &quarantined[0];
    assert_eq!(*attempted.borrow(), vec![quarantine.clone()]);
    match &error {
        WorkspaceContextError::LegacyLayout { path, reason } => {
            assert_eq!(path, quarantine);
            assert!(reason.contains("quarantined at"), "{reason}");
            assert!(reason.contains("could not be removed"), "{reason}");
            assert!(
                reason.contains(&quarantine.display().to_string()),
                "error must name the preserved quarantine directory: {reason}"
            );
        }
        other => panic!("expected LegacyLayout error, got {other:?}"),
    }
    assert!(
        !legacy.exists() && !legacy.is_symlink(),
        "legacy path must be gone after quarantine"
    );
    assert_eq!(
        std::fs::read(quarantine.join("shared/profile-file")).expect("quarantined content"),
        b"legacy-profile"
    );
    let root_entries: Vec<PathBuf> = std::fs::read_dir(&root)
        .expect("root readable")
        .flatten()
        .map(|entry| entry.path())
        .collect();
    assert_eq!(
        root_entries,
        vec![quarantine.clone()],
        "no unrelated cleanup residue may remain after a failed quarantine removal"
    );
    let _ = std::fs::remove_dir_all(&root);
}
