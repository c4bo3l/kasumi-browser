use super::*;

fn bookmark(id: i64, folder: &str, url: &str, title: &str) -> BookmarkItem {
    BookmarkItem {
        id,
        workspace_id: 1,
        url: url.to_string(),
        title: title.to_string(),
        folder: folder.to_string(),
    }
}

#[test]
fn bookmarks_html_nests_folders_and_escapes_fields() {
    let bookmarks = vec![
        bookmark(2, "Imported / Dev", "https://a.example/?x=1&y=2", "A & B"),
        bookmark(1, "Imported / Dev", "https://b.example", "B <C>"),
        bookmark(3, "", "https://c.example", ""),
    ];
    let html = bookmarks_html(&bookmarks);

    assert!(html.starts_with("<!DOCTYPE NETSCAPE-Bookmark-file-1>"));
    assert!(html.contains("<DT><H3>Imported</H3>"));
    assert!(html.contains("<DT><H3>Dev</H3>"));
    assert!(html.contains("HREF=\"https://a.example/?x=1&amp;y=2\""));
    assert!(html.contains("A &amp; B"));
    assert!(html.contains("B &lt;C&gt;"));
    assert!(html.contains("<H3>Bookmarks</H3>"));
    assert!(html.contains("https://c.example</A>"));
    assert!(html.ends_with("</DL><p>\n"));
}

#[test]
fn history_csv_quotes_fields_and_formats_utc() {
    assert_eq!(format_iso_utc(0), "1970-01-01T00:00:00Z");
    assert_eq!(format_iso_utc(1_700_000_000), "2023-11-14T22:13:20Z");

    let history = vec![HistoryItem {
        url: "https://a.example/?x=1,y=2".to_string(),
        title: "A \"quote\"\nline".to_string(),
        visit_count: 3,
        last_visited: 1_700_000_000,
    }];
    let csv = history_csv(&history);
    assert!(csv.starts_with("url,title,visit_count,last_visited_epoch,last_visited_utc\n"));
    assert!(csv.contains("\"https://a.example/?x=1,y=2\""));
    assert!(csv.contains("\"A \"\"quote\"\"\nline\""));
    assert!(csv.contains("3,1700000000,2023-11-14T22:13:20Z"));
}

#[test]
fn history_csv_neutralizes_spreadsheet_formulas() {
    let history = vec![HistoryItem {
        url: "https://x.example/".to_string(),
        title: "=cmd|' /C calc'!A0".to_string(),
        visit_count: 1,
        last_visited: 0,
    }];
    let csv = history_csv(&history);
    assert!(csv.contains("'=cmd|' /C calc'!A0"));
    for title in ["=1+1", "+SUM(A1:A2)", "-2+3", "@SUM(1,2)", "\tTAB", "\rCR"] {
        let escaped = escape_csv(title);
        assert!(
            escaped.starts_with('\'') || escaped.starts_with("\"'"),
            "formula trigger not neutralized: {title:?} -> {escaped:?}"
        );
    }
}

#[test]
fn export_data_writes_only_requested_files() {
    let directory = std::env::temp_dir().join(format!(
        "kasumi-export-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_secs())
            .unwrap_or(0)
    ));
    let bookmarks = vec![bookmark(1, "Personal", "https://example", "Example")];
    let result = export_data(&directory, 42, Some(&bookmarks), None);

    assert!(result.success());
    assert_eq!(result.files.len(), 1);
    assert_eq!(
        result.files[0].file_name().and_then(|name| name.to_str()),
        Some("kasumi-bookmarks-42.html")
    );
    let contents = fs::read_to_string(&result.files[0]).expect("read exported bookmarks");
    assert!(contents.contains("https://example"));
    fs::remove_dir_all(&directory).ok();
}

#[cfg(unix)]
#[test]
fn export_never_overwrites_existing_files_or_follows_symlinks() {
    use std::os::unix::fs::PermissionsExt;

    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let directory = std::env::temp_dir().join(format!(
        "kasumi-export-collision-{}-{unique}",
        std::process::id()
    ));
    fs::create_dir_all(&directory).expect("export dir");
    let existing = directory.join("kasumi-bookmarks-42.html");
    fs::write(&existing, "ORIGINAL").expect("seed existing");
    let victim = directory.join("kasumi-history-42.csv");
    fs::write(&victim, "VICTIM").expect("seed victim");
    let link = directory.join("kasumi-history-42.csv");
    fs::remove_file(&link).expect("remove seed link placeholder");
    // Use a separate symlink target for the timestamped history export.
    let target = directory.join("victim-target");
    fs::write(&target, "VICTIM").expect("seed symlink victim");
    std::os::unix::fs::symlink(&target, &link).expect("seed symlink");

    let bookmarks = vec![bookmark(1, "Personal", "https://example", "Example")];
    let history = vec![HistoryItem {
        url: "https://example".to_string(),
        title: "Example".to_string(),
        visit_count: 1,
        last_visited: 1,
    }];
    let result = export_data(&directory, 42, Some(&bookmarks), Some(&history));

    assert!(result.success(), "{:?}", result.errors);
    assert_eq!(
        fs::read_to_string(&existing).expect("existing unchanged"),
        "ORIGINAL"
    );
    assert_eq!(
        fs::read_to_string(&target).expect("symlink target unchanged"),
        "VICTIM"
    );
    let bookmark_file = result
        .files
        .iter()
        .find(|path| path.to_string_lossy().contains("bookmarks"))
        .expect("bookmark export file");
    assert_eq!(
        bookmark_file.file_name().and_then(|name| name.to_str()),
        Some("kasumi-bookmarks-42-1.html")
    );
    let history_file = result
        .files
        .iter()
        .find(|path| path.to_string_lossy().contains("history"))
        .expect("history export file");
    assert_eq!(
        history_file.file_name().and_then(|name| name.to_str()),
        Some("kasumi-history-42-1.csv")
    );
    for path in &result.files {
        let mode = fs::metadata(path)
            .expect("export metadata")
            .permissions()
            .mode();
        assert_eq!(mode & 0o077, 0, "export must be private");
    }
    let _ = fs::remove_dir_all(&directory);
}

#[test]
fn export_data_reports_directory_failure() {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let blocker = std::env::temp_dir().join(format!(
        "kasumi-export-blocker-{}-{unique}",
        std::process::id()
    ));
    fs::write(&blocker, b"file, not directory").expect("seed file blocker");
    let result = export_data(
        &blocker.join("nested"),
        42,
        Some(&[bookmark(1, "Personal", "https://example", "Example")]),
        None,
    );
    assert!(!result.success());
    assert!(result.files.is_empty());
    assert!(!result.errors.is_empty());
    fs::remove_file(&blocker).ok();
}

#[test]
fn bookmarks_html_escapes_quotes_and_apostrophes() {
    let bookmarks = vec![BookmarkItem {
        id: 1,
        workspace_id: 1,
        url: "https://example.com/?q=\"x\"".to_string(),
        title: "Bob's \"Quoted\" <Title>".to_string(),
        folder: "Personal 'Quotes'".to_string(),
    }];
    let html = bookmarks_html(&bookmarks);
    assert!(html.contains("&quot;Quoted&quot;"), "{html}");
    assert!(html.contains("Bob&#39;s"), "{html}");
    assert!(html.contains("Personal &#39;Quotes&#39;"), "{html}");
    assert!(html.contains("q=&quot;x&quot;"), "{html}");
}

#[test]
fn history_csv_formula_guard_combines_with_quoting() {
    let history = vec![HistoryItem {
        url: "https://x.example/".to_string(),
        title: "=1+1,\"quoted\"\nline".to_string(),
        visit_count: 1,
        last_visited: 0,
    }];
    let csv = history_csv(&history);
    assert!(
        csv.contains("\"'=1+1,\"\"quoted\"\"\nline\""),
        "formula prefix + CSV quoting wrong: {csv:?}"
    );
}

#[test]
fn export_data_rejects_relative_and_empty_directories() {
    let invalid = export_data(Path::new(""), 1, None, Some(&[]));
    assert!(!invalid.success());
    let relative = export_data(Path::new("relative/dir"), 1, None, Some(&[]));
    assert!(!relative.success());
    assert!(relative.files.is_empty());
}
