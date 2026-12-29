use super::*;

#[test]
fn rail_widths_match_spec() {
    assert_eq!(RAIL_WIDTH_EXPANDED, 208.0);
    assert_eq!(RAIL_WIDTH_COLLAPSED, 44.0);
    assert_eq!(rail_width(true), RAIL_WIDTH_EXPANDED);
    assert_eq!(rail_width(false), RAIL_WIDTH_COLLAPSED);
    assert!(RAIL_WIDTH_COLLAPSED < RAIL_WIDTH_EXPANDED);
}

#[test]
fn hibernation_timeouts_and_thresholds_are_ordered() {
    assert_eq!(TAB_IDLE_TIMEOUT_NORMAL, Duration::from_secs(600));
    assert_eq!(TAB_IDLE_TIMEOUT_PRESSURE, Duration::from_secs(30));
    assert!(TAB_IDLE_TIMEOUT_PRESSURE < TAB_IDLE_TIMEOUT_NORMAL);
    assert_eq!(RAM_HIGH_PRESSURE_THRESHOLD, 0.80);
    assert_eq!(RAM_CRITICAL_PRESSURE_THRESHOLD, 0.90);
    assert!(RAM_HIGH_PRESSURE_THRESHOLD < RAM_CRITICAL_PRESSURE_THRESHOLD);
    assert_eq!(RAM_CHECK_INTERVAL, Duration::from_secs(5));
    assert_eq!(TAB_WATCHDOG_TICK_INTERVAL, Duration::from_secs(1));
}

#[test]
fn parallel_download_limits_are_sane() {
    assert_eq!(PARALLEL_DOWNLOAD_SEGMENTS, 8);
    assert_eq!(PARALLEL_DOWNLOAD_MIN_BYTES, 1024 * 1024);
}

#[test]
fn default_search_prefix_matches_home_origin() {
    assert!(DEFAULT_SEARCH_URL_PREFIX.starts_with(DEFAULT_HOME_URL));
    assert!(DEFAULT_SEARCH_URL_PREFIX.ends_with("?q="));
}

#[test]
fn hud_and_devtools_geometry_is_sane() {
    assert_eq!(TOP_HUD_HEIGHT, 44.0);
    assert_eq!(DEVTOOLS_HEADER_HEIGHT, 32.0);
    assert!(DEVTOOLS_DEFAULT_HEIGHT > DEVTOOLS_MIN_HEIGHT);
    assert!(DEVTOOLS_MIN_HEIGHT > DEVTOOLS_HEADER_HEIGHT);
    assert_eq!(clamp_devtools_height(500.0, 800.0), 500.0);
    assert_eq!(clamp_devtools_height(10.0, 800.0), DEVTOOLS_MIN_HEIGHT);
    assert_eq!(
        clamp_devtools_height(f32::NAN, 800.0),
        DEVTOOLS_DEFAULT_HEIGHT
    );
    assert_eq!(clamp_devtools_height(500.0, 200.0), 156.0);
    assert_eq!(clamp_devtools_height(500.0, 20.0), 0.0);
}

#[test]
fn command_palette_geometry_is_sane() {
    assert_eq!(COMMAND_PALETTE_WIDTH, 560.0);
    assert_eq!(COMMAND_PALETTE_TOP_OFFSET, 72.0);
    assert!(COMMAND_PALETTE_WIDTH < RAIL_WIDTH_EXPANDED * 4.0);
}

#[test]
fn default_preferences_match_shipped_behavior() {
    let prefs = BrowserPreferences::default();
    assert!(prefs.rail_expanded);
    assert!(prefs.adblock_enabled);
    assert_eq!(prefs.idle_timeout(), TAB_IDLE_TIMEOUT_NORMAL);
    assert_eq!(prefs.search_engine, SearchEngine::Google);
    assert_eq!(prefs.search_url_prefix(), DEFAULT_SEARCH_URL_PREFIX);
    assert_eq!(
        prefs.workspace_startup,
        WorkspaceStartupBehavior::LastActive
    );
    assert_eq!(
        prefs.workspace_storage_default,
        WorkspaceStorageMode::Shared
    );
    assert!(prefs.workspace_storage_overrides.is_empty());
    assert!(prefs.download_directory.is_empty());
    assert!(!prefs.ask_where_to_save);
    assert!(prefs.web_risk_api_key.is_empty());
    assert!(prefs.web_risk_proxy.is_empty());
    assert!(!prefs.web_risk_config().remote_enabled());
    assert!(prefs.download_directory().is_absolute());
}

#[test]
fn workspace_storage_mode_defaults_and_resolution() {
    assert_eq!(
        WorkspaceStorageMode::default(),
        WorkspaceStorageMode::Shared
    );
    assert_eq!(WorkspaceStorageMode::ALL.len(), 2);
    assert_eq!(WorkspaceStorageMode::Shared.label(), "Shared");
    assert_eq!(WorkspaceStorageMode::Isolated.label(), "Isolated");
    assert_eq!(
        WorkspaceStorageMode::from_storage_key("isolated"),
        WorkspaceStorageMode::Isolated
    );
    assert_eq!(
        WorkspaceStorageMode::from_storage_key("shared"),
        WorkspaceStorageMode::Shared
    );
    assert_eq!(
        WorkspaceStorageMode::from_storage_key("anything-else"),
        WorkspaceStorageMode::Shared
    );

    let mut workspace = Workspace::default_workspace();
    let prefs = BrowserPreferences::default();
    assert_eq!(
        workspace.effective_storage_mode(prefs.workspace_storage_default),
        WorkspaceStorageMode::Shared
    );
    assert_eq!(
        prefs.effective_workspace_storage_mode(workspace.storage_mode),
        WorkspaceStorageMode::Shared
    );

    workspace.storage_mode = Some(WorkspaceStorageMode::Isolated);
    assert_eq!(
        workspace.effective_storage_mode(prefs.workspace_storage_default),
        WorkspaceStorageMode::Isolated
    );
    let isolated_default = BrowserPreferences {
        workspace_storage_default: WorkspaceStorageMode::Isolated,
        ..BrowserPreferences::default()
    };
    workspace.storage_mode = Some(WorkspaceStorageMode::Shared);
    assert_eq!(
        workspace.effective_storage_mode(isolated_default.workspace_storage_default),
        WorkspaceStorageMode::Shared
    );
    workspace.storage_mode = None;
    assert_eq!(
        workspace.effective_storage_mode(isolated_default.workspace_storage_default),
        WorkspaceStorageMode::Isolated
    );

    let private = Workspace::private_workspace();
    assert_eq!(private.storage_mode, None);
    assert_eq!(
        private.effective_storage_mode(WorkspaceStorageMode::Shared),
        WorkspaceStorageMode::Isolated,
        "private workspaces must never resolve to the shared persistent bucket"
    );
}

#[test]
fn workspace_storage_preferences_round_trip_and_reject_private_override() {
    let mut overrides = BTreeMap::new();
    overrides.insert(2, WorkspaceStorageMode::Isolated);
    overrides.insert(3, WorkspaceStorageMode::Shared);
    overrides.insert(Workspace::PRIVATE_ID, WorkspaceStorageMode::Isolated);
    let prefs = BrowserPreferences {
        workspace_storage_default: WorkspaceStorageMode::Isolated,
        workspace_storage_overrides: overrides,
        ..BrowserPreferences::default()
    }
    .normalized();
    assert!(!prefs
        .workspace_storage_overrides
        .contains_key(&Workspace::PRIVATE_ID));
    assert_eq!(
        prefs.workspace_storage_overrides.get(&2),
        Some(&WorkspaceStorageMode::Isolated)
    );
    assert_eq!(
        prefs.workspace_storage_overrides.get(&3),
        Some(&WorkspaceStorageMode::Shared)
    );
    let json = prefs.to_json().unwrap_or_default();
    assert!(json.contains("\"workspace_storage_default\":\"isolated\""));
    let loaded = BrowserPreferences::from_json(&json).unwrap_or_default();
    assert_eq!(
        loaded.workspace_storage_default,
        WorkspaceStorageMode::Isolated
    );
    assert_eq!(loaded.workspace_storage_overrides, {
        let mut expected = BTreeMap::new();
        expected.insert(2, WorkspaceStorageMode::Isolated);
        expected.insert(3, WorkspaceStorageMode::Shared);
        expected
    });
}

#[test]
fn preferences_json_round_trip_and_normalize_values() {
    let downloads = std::env::temp_dir().join("kasumi-downloads");
    let downloads_text = downloads.to_string_lossy().into_owned();
    let prefs = BrowserPreferences {
        rail_expanded: false,
        adblock_enabled: false,
        idle_timeout_minutes: 500,
        search_engine: SearchEngine::Bing,
        workspace_startup: WorkspaceStartupBehavior::DefaultWorkspace,
        workspace_storage_default: WorkspaceStorageMode::Isolated,
        workspace_storage_overrides: {
            let mut overrides = BTreeMap::new();
            overrides.insert(2, WorkspaceStorageMode::Isolated);
            overrides
        },
        download_directory: downloads_text.clone(),
        ask_where_to_save: true,
        web_risk_api_key: "  user-key  ".to_string(),
        web_risk_proxy: "https://proxy.example.test/hashes:search".to_string(),
    };
    let json = prefs.to_json().unwrap_or_default();
    assert!(json.contains("\"workspace_startup\":\"default_workspace\""));
    let loaded = BrowserPreferences::from_json(&json).unwrap_or_default();
    assert!(!loaded.rail_expanded);
    assert!(!loaded.adblock_enabled);
    assert_eq!(loaded.idle_timeout_minutes, MAX_IDLE_TIMEOUT_MINUTES);
    assert_eq!(loaded.search_engine, SearchEngine::Bing);
    assert_eq!(loaded.idle_timeout(), Duration::from_secs(3600));
    assert_eq!(
        loaded.workspace_startup,
        WorkspaceStartupBehavior::DefaultWorkspace
    );
    assert_eq!(
        loaded.workspace_storage_default,
        WorkspaceStorageMode::Isolated
    );
    assert_eq!(
        loaded.workspace_storage_overrides.get(&2),
        Some(&WorkspaceStorageMode::Isolated)
    );
    assert_eq!(loaded.download_directory, downloads_text);
    assert!(loaded.ask_where_to_save);
    assert_eq!(loaded.download_directory(), downloads);

    assert_eq!(normalize_idle_timeout_minutes(0), MIN_IDLE_TIMEOUT_MINUTES);
    assert_eq!(normalize_idle_timeout_minutes(12), 12);
    assert_eq!(
        normalize_idle_timeout_minutes(u32::MAX),
        MAX_IDLE_TIMEOUT_MINUTES
    );
    assert!(BrowserPreferences::from_json("not json").is_err());
}

#[test]
fn relative_download_paths_are_rejected_by_normalization() {
    for invalid in ["relative/downloads", "~/Downloads", "  ", "bad\0path"] {
        let prefs = BrowserPreferences {
            download_directory: invalid.to_string(),
            ..BrowserPreferences::default()
        }
        .normalized();
        assert!(
            prefs.download_directory.is_empty(),
            "relative/invalid download directory survived: {invalid:?}"
        );
    }
    let valid = std::env::temp_dir().join("kasumi-valid-downloads");
    let prefs = BrowserPreferences {
        download_directory: format!("  {}  ", valid.to_string_lossy()),
        ..BrowserPreferences::default()
    }
    .normalized();
    assert_eq!(prefs.download_directory, valid.to_string_lossy());
}

#[test]
fn preferred_download_directory_requires_absolute_home_and_xdg() {
    let root = std::env::temp_dir().join("kasumi-home-fixture");
    let root_text = root.to_string_lossy().into_owned();
    assert_eq!(
        resolve_preferred_download_directory(Some(&root_text), Some(&root_text)),
        Some(root.clone())
    );
    assert_eq!(
        resolve_preferred_download_directory(None, Some(&root_text)),
        Some(root.join("Downloads"))
    );
    assert_eq!(
        resolve_preferred_download_directory(Some("relative/xdg"), Some("relative/home")),
        None
    );
    assert_eq!(resolve_preferred_download_directory(Some(""), None), None);
}

#[test]
fn private_temp_directories_are_unique_and_private() {
    let base = create_private_temp_dir_in(&std::env::temp_dir(), "kasumi-config-test")
        .expect("create fixture base");
    let first = create_private_temp_dir_in(&base, "child").expect("first private dir");
    let second = create_private_temp_dir_in(&base, "child").expect("second private dir");
    assert_ne!(first, second);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&first)
            .expect("metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o700);
    }
    // Pre-created paths must be refused rather than reused.
    let existing = base.join("pre-existing");
    std::fs::create_dir(&existing).expect("seed pre-existing directory");
    assert!(create_private_dir_exclusive(&existing).is_err());
    #[cfg(unix)]
    {
        let target = base.join("symlink-target");
        std::fs::create_dir(&target).expect("seed symlink target");
        let link = base.join("symlink-path");
        std::os::unix::fs::symlink(&target, &link).expect("seed symlink");
        assert!(create_private_dir_exclusive(&link).is_err());
        assert!(std::fs::symlink_metadata(&link)
            .expect("symlink still present")
            .file_type()
            .is_symlink());
    }
    let _ = std::fs::remove_dir_all(&base);
}

#[cfg(unix)]
#[test]
fn create_private_dir_all_rejects_symlinked_leaf_directory() {
    let base = create_private_temp_dir_in(&std::env::temp_dir(), "kasumi-private-dir-test")
        .expect("create fixture base");
    let target = base.join("target");
    std::fs::create_dir(&target).expect("create target");
    let link = base.join("link");
    std::os::unix::fs::symlink(&target, &link).expect("create symlink");
    assert!(
        create_private_dir_all(&link).is_err(),
        "symlinked private directory must be rejected"
    );
    assert!(std::fs::symlink_metadata(&link)
        .expect("symlink remains")
        .file_type()
        .is_symlink());
    let _ = std::fs::remove_dir_all(&base);
}

#[cfg(unix)]
#[test]
fn create_private_dir_all_allows_os_parent_symlink_but_owned_chain_rejects_it() {
    let base = create_private_temp_dir_in(&std::env::temp_dir(), "kasumi-private-parent-test")
        .expect("create fixture base");
    let real_parent = base.join("real-parent");
    std::fs::create_dir(&real_parent).expect("create real parent");
    let linked_parent = base.join("linked-parent");
    std::os::unix::fs::symlink(&real_parent, &linked_parent).expect("parent symlink");

    // General caller: a pre-existing OS-style parent symlink is allowed, the
    // leaf itself is still created privately as a real directory.
    let child = linked_parent.join("child");
    create_private_dir_all(&child).expect("general caller allows parent symlink");
    assert!(real_parent.join("child").is_dir());
    assert!(!std::fs::symlink_metadata(&child)
        .expect("child metadata")
        .file_type()
        .is_symlink());

    // Owned-root caller: the same symlinked component inside the owned chain is
    // rejected and no directory is created through it.
    let target = linked_parent.join("owned-child");
    assert!(validate_owned_chain(&linked_parent, &target).is_err());
    assert!(create_private_dir_all_owned(&linked_parent, &target).is_err());
    assert!(!real_parent.join("owned-child").exists());

    // Symlinked data dir above the target is rejected with the data dir owned
    // root, and the target is not created through the symlink.
    let outside = base.join("outside");
    std::fs::create_dir(&outside).expect("outside dir");
    let data = base.join("data");
    std::os::unix::fs::symlink(&outside, &data).expect("data symlink");
    let cache = data.join("cache");
    assert!(validate_owned_chain(&base, &cache).is_err());
    assert!(create_private_dir_all_owned(&base, &cache).is_err());
    assert!(!outside.join("cache").exists());
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn create_private_dir_all_owned_creates_missing_chain_privately() {
    let base = create_private_temp_dir_in(&std::env::temp_dir(), "kasumi-private-owned-test")
        .expect("create fixture base");
    let data_dir = base.join("data");
    let profile_root = data_dir.join("cache");
    create_private_dir_all_owned(&data_dir, &profile_root).expect("create owned profile root");
    assert!(profile_root.is_dir());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&profile_root)
            .expect("metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o700);
    }
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn search_engines_have_distinct_query_prefixes_and_homepages() {
    let prefixes: Vec<_> = SearchEngine::ALL
        .iter()
        .map(|engine| engine.search_url_prefix())
        .collect();
    let homepages: Vec<_> = SearchEngine::ALL
        .iter()
        .map(|engine| engine.home_url())
        .collect();
    assert_eq!(prefixes.len(), 3);
    assert!(prefixes.iter().all(|prefix| prefix.ends_with("?q=")));
    for (index, prefix) in prefixes.iter().enumerate() {
        assert!(!prefixes[index + 1..].contains(prefix));
    }
    assert_eq!(homepages.len(), 3);
    for (index, homepage) in homepages.iter().enumerate() {
        assert!(!homepages[index + 1..].contains(homepage));
        assert!(prefixes[index].starts_with(homepage));
    }
    assert_eq!(
        BrowserPreferences {
            search_engine: SearchEngine::Google,
            ..BrowserPreferences::default()
        }
        .home_url(),
        "https://www.google.com"
    );
}

#[test]
fn default_download_directory_fallback_is_pure_and_fails_closed() {
    let temp_fixture = std::env::temp_dir().join("kasumi-download-fallback-fixture");
    let resolved = resolve_default_download_directory(
        Some("relative/xdg"),
        Some("relative/home"),
        &temp_fixture,
        0x1234,
    );
    assert!(resolved.is_absolute());
    assert!(resolved.starts_with(&temp_fixture));
    assert!(
        !resolved.exists(),
        "resolving the fallback path must not create directories"
    );
    assert_eq!(
        resolve_default_download_directory(None, None, Path::new(""), 1),
        PathBuf::new()
    );
    assert_eq!(
        resolve_default_download_directory(None, None, Path::new("relative/tmp"), 1),
        PathBuf::new()
    );
    let preferred =
        resolve_preferred_download_directory(None, Some(&temp_fixture.to_string_lossy()))
            .expect("absolute home");
    assert_eq!(
        resolve_default_download_directory(
            None,
            Some(&temp_fixture.to_string_lossy()),
            Path::new(""),
            1
        ),
        preferred
    );

    let cell = OnceLock::new();
    let calls = AtomicU64::new(0);
    let first = cached_fallback_download_directory(&cell, || {
        calls.fetch_add(1, Ordering::SeqCst);
        temp_fixture.join("cached")
    });
    let second = cached_fallback_download_directory(&cell, || {
        calls.fetch_add(1, Ordering::SeqCst);
        temp_fixture.join("other")
    });
    assert_eq!(first, second);
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    let failure_cell = OnceLock::new();
    let failed = cached_fallback_download_directory(&failure_cell, PathBuf::new);
    assert!(failed.as_os_str().is_empty());
    assert!(cached_fallback_download_directory(&failure_cell, || {
        temp_fixture.join("should-not-run")
    })
    .as_os_str()
    .is_empty());
}

#[test]
fn banking_workspace_is_reserved_ephemeral_and_not_a_storage_mode_option() {
    let bank = Workspace::bank_workspace();
    assert_eq!(Workspace::BANK_ID, u64::MAX - 1);
    assert_eq!(bank.id, Workspace::BANK_ID);
    assert_eq!(bank.name, "Banking");
    assert!(Workspace::is_bank_id(bank.id));
    assert!(!Workspace::is_private_id(bank.id));
    assert!(Workspace::is_reserved_ephemeral_id(bank.id));
    assert!(Workspace::is_reserved_ephemeral_id(Workspace::PRIVATE_ID));
    assert!(!Workspace::is_reserved_ephemeral_id(Workspace::DEFAULT_ID));
    assert!(!bank.is_default);
    assert!(!bank.is_active);
    assert_eq!(bank.storage_mode, None);
    assert_eq!(
        bank.effective_storage_mode(WorkspaceStorageMode::Shared),
        WorkspaceStorageMode::Isolated,
        "the built-in Banking type is always forced to its isolated cleanup policy"
    );
    assert_eq!(
        WorkspaceStorageMode::ALL,
        [WorkspaceStorageMode::Shared, WorkspaceStorageMode::Isolated]
    );
    for mode in WorkspaceStorageMode::ALL {
        assert!(!mode.label().to_ascii_lowercase().contains("bank"));
        assert!(!mode.storage_key().contains("bank"));
    }
}

#[test]
fn banking_preferences_reject_workspace_storage_overrides() {
    let mut overrides = BTreeMap::new();
    overrides.insert(2, WorkspaceStorageMode::Isolated);
    overrides.insert(Workspace::BANK_ID, WorkspaceStorageMode::Shared);
    overrides.insert(Workspace::PRIVATE_ID, WorkspaceStorageMode::Isolated);
    let prefs = BrowserPreferences {
        workspace_storage_default: WorkspaceStorageMode::Shared,
        workspace_storage_overrides: overrides,
        ..BrowserPreferences::default()
    }
    .normalized();
    assert!(!prefs
        .workspace_storage_overrides
        .contains_key(&Workspace::BANK_ID));
    assert!(!prefs
        .workspace_storage_overrides
        .contains_key(&Workspace::PRIVATE_ID));
    assert_eq!(
        prefs.workspace_storage_overrides.get(&2),
        Some(&WorkspaceStorageMode::Isolated)
    );
    let json = prefs.to_json().unwrap_or_default();
    let loaded = BrowserPreferences::from_json(&json).unwrap_or_default();
    assert!(!loaded
        .workspace_storage_overrides
        .contains_key(&Workspace::BANK_ID));
    assert_eq!(loaded.workspace_storage_overrides, {
        let mut expected = BTreeMap::new();
        expected.insert(2, WorkspaceStorageMode::Isolated);
        expected
    });
}

#[test]
fn web_risk_preferences_normalize_trim_bound_and_never_log_secret() {
    let prefs = BrowserPreferences {
        web_risk_api_key: "  user-secret-key  ".to_string(),
        web_risk_proxy: "  https://proxy.example.test/hashes:search  ".to_string(),
        ..BrowserPreferences::default()
    }
    .normalized();
    assert_eq!(prefs.web_risk_api_key, "user-secret-key");
    assert_eq!(
        prefs.web_risk_proxy,
        "https://proxy.example.test/hashes:search"
    );

    let config = prefs.web_risk_config();
    assert_eq!(config.api_key, "user-secret-key");
    assert_eq!(
        config.endpoint(),
        "https://proxy.example.test/hashes:search"
    );
    assert!(config.remote_enabled());
    let debug = format!("{config:?}");
    assert!(!debug.contains("user-secret-key"));
    assert!(debug.contains("<redacted>"));

    for invalid in [
        "",
        "   ",
        "key with spaces",
        "key\0with-nul",
        &"a".repeat(MAX_WEB_RISK_API_KEY_LEN + 1),
    ] {
        let normalized = BrowserPreferences {
            web_risk_api_key: invalid.to_string(),
            ..BrowserPreferences::default()
        }
        .normalized();
        assert!(
            normalized.web_risk_api_key.is_empty(),
            "invalid api key survived: {invalid:?}"
        );
    }

    for invalid_proxy in [
        "relative/path",
        "ftp://proxy.example.test/hashes:search",
        "javascript:alert(1)",
        "https://proxy.example.test/has space",
        "https://proxy.example.test/\0",
        &format!(
            "https://proxy.example.test/{}",
            "a".repeat(MAX_WEB_RISK_PROXY_LEN)
        ),
    ] {
        let normalized = BrowserPreferences {
            web_risk_proxy: invalid_proxy.to_string(),
            ..BrowserPreferences::default()
        }
        .normalized();
        assert!(
            normalized.web_risk_proxy.is_empty(),
            "invalid proxy survived: {invalid_proxy:?}"
        );
    }

    // Empty key with a valid absolute proxy endpoint stays allowed.
    let proxy_only = BrowserPreferences {
        web_risk_api_key: String::new(),
        web_risk_proxy: "http://127.0.0.1:8080/hashes:search".to_string(),
        ..BrowserPreferences::default()
    }
    .normalized();
    assert!(proxy_only.web_risk_config().remote_enabled());
    assert_eq!(
        proxy_only.web_risk_config().endpoint(),
        "http://127.0.0.1:8080/hashes:search"
    );

    // Legacy preference JSON without the new fields defaults to empty/local-only.
    let legacy = BrowserPreferences::from_json("{}").unwrap_or_default();
    assert!(legacy.web_risk_api_key.is_empty());
    assert!(legacy.web_risk_proxy.is_empty());
}

#[test]
fn web_risk_preferences_round_trip_through_json() {
    let prefs = BrowserPreferences {
        web_risk_api_key: "user-key".to_string(),
        web_risk_proxy: "https://proxy.example.test/hashes:search".to_string(),
        ..BrowserPreferences::default()
    }
    .normalized();
    let json = prefs.to_json().expect("serialize preferences");
    let loaded = BrowserPreferences::from_json(&json).expect("deserialize preferences");
    assert_eq!(loaded.web_risk_api_key, "user-key");
    assert_eq!(
        loaded.web_risk_proxy,
        "https://proxy.example.test/hashes:search"
    );
}

#[test]
fn browser_preferences_debug_redacts_web_risk_api_key_in_actions() {
    let prefs = BrowserPreferences {
        web_risk_api_key: "user-secret-key".to_string(),
        web_risk_proxy: "https://proxy.example.test/hashes:search".to_string(),
        ..BrowserPreferences::default()
    }
    .normalized();
    let debug = format!("{prefs:?}");
    assert!(!debug.contains("user-secret-key"));
    assert!(!debug.contains("proxy.example.test"));
    assert!(debug.contains("<redacted>"));
    assert!(debug.contains("<configured>"));
    let action = crate::events::UiAction::ApplyPreferences(prefs);
    let action_debug = format!("{action:?}");
    assert!(!action_debug.contains("user-secret-key"));
    assert!(action_debug.contains("<redacted>"));
}

#[test]
fn web_risk_validators_accept_complete_values_only() {
    assert!(web_risk_api_key_is_valid("user-key"));
    assert!(!web_risk_api_key_is_valid(""));
    assert!(!web_risk_api_key_is_valid("   "));
    assert!(!web_risk_api_key_is_valid("user key"));
    assert!(web_risk_proxy_is_valid(
        "https://proxy.example.test/hashes:search"
    ));
    assert!(web_risk_proxy_is_valid(
        "http://127.0.0.1:8080/hashes:search"
    ));
    assert!(!web_risk_proxy_is_valid(""));
    assert!(!web_risk_proxy_is_valid("https://"));
    assert!(!web_risk_proxy_is_valid("http://"));
    assert!(!web_risk_proxy_is_valid("ftp://proxy.example.test/"));
    assert!(!web_risk_proxy_is_valid("relative/path"));
}
