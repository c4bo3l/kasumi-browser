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
