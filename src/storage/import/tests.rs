use super::{
    chrome_time_to_unix, chromium_profile_dirs, join_folder, normalize_url,
    parse_chromium_bookmarks, parse_chromium_history, parse_firefox_bookmarks,
    parse_firefox_history, push_visit, walk_safari_value, with_readonly_copy, BrowserProfile,
    BrowserSource, ImportedBrowserData,
};
use rusqlite::Connection;
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

#[test]
fn chrome_time_converts_from_1601_epoch() {
    assert_eq!(chrome_time_to_unix(0), 0);
    assert_eq!(chrome_time_to_unix(11_644_473_600_000_000), 0);
    assert_eq!(chrome_time_to_unix(13_000_000_000_000_000), 1_355_526_400);
}

#[test]
fn parses_chromium_bookmark_tree_and_skips_non_web_urls() {
    let json = r#"{
            "roots": {
                "bookmark_bar": {
                    "name": "Bookmarks bar",
                    "type": "folder",
                    "children": [
                        {"type": "url", "name": "Rust", "url": "https://www.rust-lang.org/"},
                        {"type": "folder", "name": "Dev", "children": [
                            {"type": "url", "name": "Docs", "url": "https://doc.rust-lang.org/book/"},
                            {"type": "url", "name": "Bad", "url": "javascript:alert(1)"}
                        ]}
                    ]
                }
            }
        }"#;
    let path = std::env::temp_dir().join(format!(
        "kasumi-import-bookmarks-{}.json",
        std::process::id()
    ));
    std::fs::write(&path, json).expect("write fixture");
    let bookmarks = parse_chromium_bookmarks(&path).expect("parse bookmarks");
    std::fs::remove_file(&path).expect("remove fixture");

    assert_eq!(bookmarks.len(), 2);
    assert_eq!(bookmarks[0].url, "https://www.rust-lang.org/");
    assert_eq!(bookmarks[0].folder, "Imported Browser / Bookmarks bar");
    assert_eq!(bookmarks[1].title, "Docs");
    assert!(bookmarks[1].folder.ends_with("Bookmarks bar / Dev"));
}

#[test]
fn parses_chromium_history_and_deduplicates_by_url() {
    let conn = Connection::open_in_memory().expect("open db");
    conn.execute_batch(
        "CREATE TABLE urls (url TEXT, title TEXT, visit_count INTEGER, last_visit_time INTEGER);
             INSERT INTO urls VALUES
               ('https://example.com/', 'Example', 2, 13300000000000000),
               ('https://example.com/', 'Example Again', 3, 13400000000000000),
               ('file:///tmp/nope', 'Nope', 1, 13400000000000000);",
    )
    .expect("seed db");
    let history = parse_chromium_history(&conn).expect("parse history");
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].visit_count, 5);
    assert_eq!(history[0].last_visited, 1_755_526_400);
}

#[test]
fn parses_firefox_bookmarks_with_folder_paths() {
    let conn = Connection::open_in_memory().expect("open db");
    conn.execute_batch(
        "CREATE TABLE moz_places (id INTEGER PRIMARY KEY, url TEXT);
             CREATE TABLE moz_bookmarks (
                id INTEGER PRIMARY KEY, parent INTEGER, title TEXT, type INTEGER, fk INTEGER);
             INSERT INTO moz_places VALUES (1, 'https://example.com/a');
             INSERT INTO moz_bookmarks VALUES
                (1, 0, 'menu', 2, NULL),
                (2, 1, 'Reading', 2, NULL),
                (3, 2, 'Example', 1, 1);",
    )
    .expect("seed db");
    let bookmarks = parse_firefox_bookmarks(&conn).expect("parse bookmarks");
    assert_eq!(bookmarks.len(), 1);
    assert_eq!(bookmarks[0].folder, "Imported Firefox / Reading");
}

#[test]
fn parses_firefox_history_with_unix_microseconds() {
    let conn = Connection::open_in_memory().expect("open db");
    conn.execute_batch(
            "CREATE TABLE moz_places (url TEXT, title TEXT, visit_count INTEGER, last_visit_date INTEGER);
             INSERT INTO moz_places VALUES
               ('https://example.com/', 'Example', 4, 1700000000000000);",
        )
        .expect("seed db");
    let history = parse_firefox_history(&conn).expect("parse history");
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].visit_count, 4);
    assert_eq!(history[0].last_visited, 1_700_000_000);
}

#[test]
fn folder_joins_are_bounded() {
    let folder = join_folder("Imported Browser", &["A".repeat(100).into()]);
    assert!(folder.chars().count() <= 256);
    assert!(folder.starts_with("Imported Browser / "));
}

#[test]
fn canceled_report_is_not_a_success() {
    let report = super::ImportReport::canceled();
    assert!(report.canceled);
    assert!(!report.success());
    assert!(report.errors.is_empty());
}

#[test]
fn imported_data_reports_emptiness() {
    assert!(ImportedBrowserData::default().is_empty());
    let mut seen = HashMap::new();
    let mut data = ImportedBrowserData::default();
    push_visit(
        &mut data.history,
        &mut seen,
        "https://example.com".to_string(),
        "Example",
        1,
        1,
    );
    assert!(!data.is_empty());
}

#[test]
fn readonly_copy_includes_wal_snapshot_and_reports_sidecar_errors() {
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let directory = std::env::temp_dir().join(format!(
        "kasumi-import-copy-test-{}-{unique}",
        std::process::id()
    ));
    std::fs::create_dir_all(&directory).expect("temp dir");
    let source = directory.join("profile.sqlite");
    let conn = Connection::open(&source).expect("source db");
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
             CREATE TABLE urls (url TEXT, title TEXT, visit_count INTEGER, last_visit_time INTEGER);
             INSERT INTO urls VALUES ('https://wal.example/', 'Wal', 1, 13300000000000000);",
    )
    .expect("seed wal db");
    // Keep the WAL sidecar present while copying.
    let count = with_readonly_copy(&source, |conn| {
        conn.query_row("SELECT COUNT(*) FROM urls", [], |row| row.get::<_, i64>(0))
            .map_err(|error| error.to_string())
    })
    .expect("readonly snapshot");
    assert_eq!(count, 1);
    drop(conn);

    // A sidecar that exists but cannot be copied must fail the import
    // instead of silently dropping WAL data.
    let broken = directory.join("broken.sqlite");
    std::fs::write(&broken, b"not a database").expect("seed broken db");
    let mut wal_dir = broken.as_os_str().to_os_string();
    wal_dir.push("-wal");
    std::fs::create_dir(PathBuf::from(&wal_dir)).expect("directory sidecar");
    let result = with_readonly_copy(&broken, |_| Ok(()));
    assert!(result.is_err(), "sidecar copy error was swallowed");
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn safari_profiles_have_no_history_path() {
    let profile = BrowserProfile {
        source: BrowserSource::Safari,
        bookmarks_path: None,
        history_path: None,
    };
    assert!(!profile.supports_bookmarks());
    assert!(!profile.supports_history());
}

#[test]
fn walks_nested_safari_bookmarks_and_skips_non_web_urls() {
    let value = json!([
        {
            "WebBookmarkType": "WebBookmarkTypeList",
            "Title": "Reading List",
            "Children": [
                {
                    "WebBookmarkType": "WebBookmarkTypeLeaf",
                    "URLString": "https://nested.example/path",
                    "URIDictionary": { "title": "Nested Title" }
                },
                {
                    "WebBookmarkType": "WebBookmarkTypeLeaf",
                    "URLString": "javascript:alert(1)",
                    "Title": "Bad"
                },
                {
                    "WebBookmarkType": "WebBookmarkTypeLeaf",
                    "URLString": "https://nested.example/path",
                    "Title": "Duplicate"
                }
            ]
        },
        {
            "WebBookmarkType": "WebBookmarkTypeLeaf",
            "URLString": "http://top.example/",
            "Title": "  Top  "
        }
    ]);
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    walk_safari_value(&value, "Imported Safari", &mut out, &mut seen);
    assert_eq!(out.len(), 2);
    assert_eq!(out[0].url, "https://nested.example/path");
    assert_eq!(out[0].title, "Nested Title");
    assert!(out[0].folder.ends_with("Reading List"));
    assert_eq!(out[1].url, "http://top.example/");
    assert_eq!(out[1].title, "Top");
}

#[test]
fn normalize_url_rejects_non_web_and_normalizes_web_urls() {
    assert_eq!(
        normalize_url("  HTTPS://Example.com/a?b=1  "),
        Some("https://example.com/a?b=1".to_string())
    );
    for invalid in [
        "",
        "javascript:alert(1)",
        "file:///tmp/x",
        "data:text/html,hi",
        "ftp://example.com/file",
        "not a url",
    ] {
        assert_eq!(normalize_url(invalid), None, "{invalid:?}");
    }
}

#[test]
fn chromium_profile_dirs_lists_default_and_profile_entries_only() {
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let root = std::env::temp_dir().join(format!(
        "kasumi-profile-dirs-{}-{unique}",
        std::process::id()
    ));
    std::fs::create_dir_all(root.join("Profile 1")).expect("profile 1");
    std::fs::create_dir_all(root.join("System Profile")).expect("system profile");
    std::fs::write(root.join("Local State"), b"{}").expect("state file");
    let dirs = chromium_profile_dirs(&root);
    let names: Vec<String> = dirs
        .iter()
        .map(|path| {
            path.file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    assert_eq!(names, vec!["Default".to_string(), "Profile 1".to_string()]);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn push_visit_deduplicates_accumulates_and_bounds_history() {
    let mut out = Vec::new();
    let mut seen = HashMap::new();
    push_visit(
        &mut out,
        &mut seen,
        "https://a.example/".into(),
        "A",
        2,
        100,
    );
    push_visit(&mut out, &mut seen, "https://b.example/".into(), "", 1, 50);
    push_visit(
        &mut out,
        &mut seen,
        "https://a.example/".into(),
        "A2",
        3,
        200,
    );
    assert_eq!(out.len(), 2);
    assert_eq!(out[0].visit_count, 5);
    assert_eq!(out[0].last_visited, 200);
    assert_eq!(out[0].title, "A");
}
