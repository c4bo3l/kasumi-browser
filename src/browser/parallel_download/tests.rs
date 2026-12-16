use super::*;
use crate::config::PARALLEL_DOWNLOAD_SEGMENTS;

#[test]
fn segment_plan_covers_every_byte_exactly_once() {
    let ranges = plan_segments(1000, 4);
    assert_eq!(ranges.len(), 4);
    assert_eq!(ranges.first().unwrap().start, 0);
    assert_eq!(ranges.last().unwrap().end, 999);
    let covered: i64 = ranges.iter().map(|range| range.end - range.start + 1).sum();
    assert_eq!(covered, 1000);
    for pair in ranges.windows(2) {
        assert_eq!(pair[0].end + 1, pair[1].start);
    }
}

#[test]
fn degenerate_segment_requests_are_ignored() {
    // `should_parallelize` keeps sub-threshold files out of this planner;
    // the planner itself still covers any positive length exactly once.
    let ranges = plan_segments(3, PARALLEL_DOWNLOAD_SEGMENTS);
    let covered: i64 = ranges.iter().map(|range| range.end - range.start + 1).sum();
    assert_eq!(covered, 3);
    assert!(plan_segments(0, 8).is_empty());
    assert!(plan_segments(100, 0).is_empty());
}

#[test]
fn range_and_length_headers_are_parsed() {
    assert_eq!(parse_content_range("bytes 0-0/4096"), Some(4096));
    assert_eq!(parse_content_range("bytes 0-0/*"), None);
    assert_eq!(parse_content_length(" 2048 "), Some(2048));
    assert_eq!(parse_content_length("nope"), None);
}

#[test]
fn only_byte_ranges_are_parallelized() {
    assert!(supports_byte_ranges("bytes"));
    assert!(supports_byte_ranges("none, bytes"));
    assert!(!supports_byte_ranges("none"));
    assert!(should_parallelize(206, true, PARALLEL_DOWNLOAD_MIN_BYTES));
    assert!(!should_parallelize(206, false, PARALLEL_DOWNLOAD_MIN_BYTES));
    assert!(!should_parallelize(404, true, PARALLEL_DOWNLOAD_MIN_BYTES));
    assert!(!should_parallelize(
        206,
        true,
        PARALLEL_DOWNLOAD_MIN_BYTES - 1
    ));
    assert!(segment_status_is_success(206, true));
    assert!(!segment_status_is_success(200, true));
    assert!(segment_status_is_success(200, false));
    assert!(!segment_status_is_success(404, false));
}

#[test]
fn server_file_names_cannot_escape_the_download_directory() {
    assert_eq!(safe_file_name("archive.zip"), "archive.zip");
    assert_eq!(safe_file_name("../../etc/passwd"), "passwd");
    assert_eq!(safe_file_name("  "), "download");
}

#[test]
fn safe_file_name_neutralizes_windows_and_shell_hazards() {
    assert_eq!(safe_file_name("CON"), "_CON");
    assert_eq!(safe_file_name("NUL.txt"), "_NUL.txt");
    assert_eq!(safe_file_name("com1"), "_com1");
    assert_eq!(safe_file_name("CONIN$"), "_CONIN$");
    assert_eq!(safe_file_name("foo.txt:stream"), "foo.txt_stream");
    assert_eq!(safe_file_name("foo.exe."), "foo.exe");
    assert_eq!(safe_file_name("report&calc%.txt"), "report_calc_.txt");
    assert_eq!(safe_file_name("..\\..\\evil.txt"), "evil.txt");
}

#[test]
fn safe_file_name_strips_bidi_controls_and_bounds_length() {
    let spoofed = safe_file_name("invoice\u{202E}fdp.exe");
    assert!(!spoofed.contains('\u{202E}'));
    assert_eq!(spoofed, "invoice_fdp.exe");

    let long = safe_file_name(&format!("{}.zip", "a".repeat(500)));
    assert!(long.len() <= MAX_SAFE_FILE_NAME_BYTES);
    assert!(long.ends_with(".zip"));
    let long_bidi = safe_file_name(&format!("{}\u{2066}.txt", "b".repeat(500)));
    assert!(long_bidi.len() <= MAX_SAFE_FILE_NAME_BYTES);
    assert!(long_bidi.ends_with(".txt"));
    assert!(!long_bidi.contains('\u{2066}'));
    assert_eq!(safe_file_name("..."), "download");
}

#[test]
fn unique_part_paths_do_not_collide() {
    let final_path = Path::new("/Downloads/report.bin");
    let first = part_path_for_id(final_path, 1);
    let second = part_path_for_id(final_path, 2);
    assert_ne!(first, second);
    assert_eq!(first.parent(), Some(Path::new("/Downloads")));
    assert!(first.to_string_lossy().contains("report.bin"));
}

#[test]
fn writer_does_not_overwrite_existing_destination() {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let directory = std::env::temp_dir().join(format!("kasumi-download-noclobber-{unique}"));
    let _ = std::fs::create_dir_all(&directory);
    let final_path = directory.join("existing.bin");
    std::fs::write(&final_path, b"ORIGINAL").expect("seed destination");
    let part_path = part_path_for_id(&final_path, 7);

    let writer = DownloadWriter::new();
    writer.start(7, part_path.clone(), final_path.clone(), 3, true, false);
    writer.write(7, 0, Arc::from(&b"NEW"[..]));
    writer.flush(7);
    writer.finish(7);
    writer.shutdown();

    assert_eq!(
        std::fs::read(&final_path).expect("existing file"),
        b"ORIGINAL"
    );
    let finalized = writer.take_finalized();
    assert!(finalized.iter().any(|(id, ok)| *id == 7 && !*ok));
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn only_http_urls_are_segmentable() {
    assert!(is_segmentable_url("https://example.com/file.zip"));
    assert!(is_segmentable_url("http://example.com/file.zip"));
    assert!(!is_segmentable_url("blob:https://example.com/uuid"));
    assert!(!is_segmentable_url("file:///tmp/file.zip"));
    assert!(!is_segmentable_url("not a url"));
}

#[test]
fn part_path_keeps_the_original_file_name() {
    let part = part_path_for(Path::new("/Downloads/archive.zip"));
    assert_eq!(part, PathBuf::from("/Downloads/archive.zip.kasumi.part"));
}

#[test]
fn writer_replaces_explicit_save_as_destination() {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let directory = std::env::temp_dir().join(format!("kasumi-download-replace-{unique}"));
    let _ = std::fs::create_dir_all(&directory);
    let final_path = directory.join("existing.bin");
    std::fs::write(&final_path, b"ORIGINAL").expect("seed destination");
    let part_path = part_path_for_id(&final_path, 17);

    let writer = DownloadWriter::new();
    writer.start(17, part_path.clone(), final_path.clone(), 3, true, true);
    writer.write(17, 0, Arc::from(&b"NEW"[..]));
    writer.flush(17);
    writer.finish(17);
    writer.shutdown();

    assert_eq!(std::fs::read(&final_path).expect("replaced file"), b"NEW");
    assert!(!part_path.exists());
    let finalized = writer.take_finalized();
    assert!(finalized.iter().any(|(id, ok)| *id == 17 && *ok));
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn writer_rejects_gaps_overlaps_and_destination_created_during_finish() {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let directory = std::env::temp_dir().join(format!("kasumi-download-coverage-{unique}"));
    let _ = std::fs::create_dir_all(&directory);

    // Gap: only the first half of an 8-byte file was written.
    let gap_final = directory.join("gap.bin");
    let gap_part = part_path_for_id(&gap_final, 21);
    let writer = DownloadWriter::new();
    writer.start(21, gap_part.clone(), gap_final.clone(), 8, true, false);
    writer.write(21, 0, Arc::from(&b"abcd"[..]));
    writer.finish(21);
    writer.shutdown();
    assert!(!gap_final.exists());
    assert!(writer
        .take_finalized()
        .iter()
        .any(|(id, ok)| *id == 21 && !*ok));

    // Overlap: two writes both claim byte 0.
    let overlap_final = directory.join("overlap.bin");
    let overlap_part = part_path_for_id(&overlap_final, 22);
    let writer = DownloadWriter::new();
    writer.start(22, overlap_part, overlap_final.clone(), 4, true, false);
    writer.write(22, 0, Arc::from(&b"ab"[..]));
    writer.write(22, 1, Arc::from(&b"bc"[..]));
    writer.finish(22);
    writer.shutdown();
    assert!(!overlap_final.exists());
    assert!(writer
        .take_finalized()
        .iter()
        .any(|(id, ok)| *id == 22 && !*ok));

    // Implicit finalization must not overwrite a destination created while
    // the transfer was in progress.
    let race_final = directory.join("race.bin");
    let race_part = part_path_for_id(&race_final, 23);
    let writer = DownloadWriter::new();
    writer.start(23, race_part.clone(), race_final.clone(), 3, true, false);
    writer.write(23, 0, Arc::from(&b"NEW"[..]));
    std::fs::write(&race_final, b"OTHER").expect("destination appears during finish");
    writer.finish(23);
    writer.shutdown();
    assert_eq!(
        std::fs::read(&race_final).expect("existing destination"),
        b"OTHER"
    );
    assert!(writer
        .take_finalized()
        .iter()
        .any(|(id, ok)| *id == 23 && !*ok));
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn segment_body_requires_matching_range_and_total() {
    assert!(segment_body_matches("bytes 0-3/8", 0, 4, 8, 4));
    assert!(!segment_body_matches("bytes 0-3/9", 0, 4, 8, 4));
    assert!(!segment_body_matches("bytes 0-3/*", 0, 4, 8, 4));
    assert!(!segment_body_matches("bytes 0-3/0", 0, 4, 8, 4));
    assert!(!segment_body_matches("bytes 1-4/8", 0, 4, 8, 4));
    assert!(!segment_body_matches("bytes 0-3/8", 0, 4, 8, 3));
    assert!(!segment_body_matches("bytes 0-3/4", 0, 4, 8, 4));
}

#[test]
fn part_writer_finalizes_at_exact_offsets() {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let directory = std::env::temp_dir().join(format!("kasumi-download-writer-{unique}"));
    let _ = std::fs::create_dir_all(&directory);
    let final_path = directory.join("blob.bin");
    let part_path = part_path_for(&final_path);

    let writer = DownloadWriter::new();
    writer.start(99, part_path.clone(), final_path.clone(), 8, true, false);
    writer.write(99, 0, Arc::from(&b"abcd"[..]));
    writer.write(99, 4, Arc::from(&b"efgh"[..]));
    writer.flush(99);
    writer.finish(99);
    writer.shutdown();

    assert_eq!(
        std::fs::read(&final_path).expect("finalized file"),
        b"abcdefgh"
    );
    assert!(!part_path.exists());
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn header_parsers_reject_malformed_values() {
    for invalid in [
        "bytes 5-4/10",
        "bytes -1-5/10",
        "bytes 0-5/x",
        "bytes 0-5",
        "0-5/10",
        "",
        "items 0-5/10",
    ] {
        assert!(
            parse_content_range_parts(invalid).is_none(),
            "accepted malformed Content-Range {invalid:?}"
        );
        assert_eq!(parse_content_range(invalid), None);
    }
    assert_eq!(parse_content_range("bytes 0-5/*"), None);
    assert_eq!(parse_content_range_parts("bytes 0-5/*"), Some((0, 5, None)));
    assert_eq!(parse_content_range("  bytes 0-5/10  "), Some(10));
    assert_eq!(parse_content_length("0"), None);
    assert_eq!(parse_content_length("-3"), None);
    assert_eq!(parse_content_length("abc"), None);
    assert_eq!(parse_content_length("9223372036854775808"), None);
    for ranges in ["", "none", "Bytes", "none, bytes"] {
        assert_eq!(
            supports_byte_ranges(ranges),
            ranges.to_ascii_lowercase().contains("bytes")
        );
    }
    assert_eq!(
        should_parallelize(206, true, PARALLEL_DOWNLOAD_MIN_BYTES),
        true
    );
    assert_eq!(
        should_parallelize(206, true, PARALLEL_DOWNLOAD_MIN_BYTES - 1),
        false
    );
    assert_eq!(
        should_parallelize(199, true, PARALLEL_DOWNLOAD_MIN_BYTES),
        false
    );
    assert_eq!(
        should_parallelize(300, true, PARALLEL_DOWNLOAD_MIN_BYTES),
        false
    );
}

#[test]
fn writer_reports_failure_when_part_cannot_be_opened() {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let directory = std::env::temp_dir().join(format!("kasumi-download-openfail-{unique}"));
    let _ = std::fs::create_dir_all(&directory);

    // Parent of the part path is a regular file: directory creation/open fails.
    let blocker = directory.join("blocker");
    std::fs::write(&blocker, b"not a directory").expect("blocker file");
    let final_path = directory.join("never.bin");
    let writer = DownloadWriter::new();
    writer.start(
        30,
        blocker.join("inner.part"),
        final_path.clone(),
        3,
        true,
        false,
    );
    writer.write(30, 0, Arc::from(&b"abc"[..]));
    writer.finish(30);
    writer.shutdown();
    assert!(!final_path.exists());
    assert!(writer
        .take_finalized()
        .iter()
        .any(|(id, ok)| *id == 30 && !*ok));

    // A directory at the part path cannot be opened as a file either.
    let part_dir = directory.join("part-as-dir");
    std::fs::create_dir_all(&part_dir).expect("part dir");
    let writer = DownloadWriter::new();
    writer.start(31, part_dir, directory.join("never2.bin"), 3, true, false);
    writer.finish(31);
    writer.shutdown();
    assert!(writer
        .take_finalized()
        .iter()
        .any(|(id, ok)| *id == 31 && !*ok));

    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn writer_cancel_removes_part_and_shutdown_flushes_partial_data() {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let directory = std::env::temp_dir().join(format!("kasumi-download-cancel-{unique}"));
    let _ = std::fs::create_dir_all(&directory);

    let cancel_final = directory.join("cancel.bin");
    let cancel_part = part_path_for_id(&cancel_final, 40);
    let writer = DownloadWriter::new();
    writer.start(
        40,
        cancel_part.clone(),
        cancel_final.clone(),
        3,
        true,
        false,
    );
    writer.write(40, 0, Arc::from(&b"abc"[..]));
    writer.cancel(40);
    writer.shutdown();
    assert!(!cancel_part.exists());
    assert!(!cancel_final.exists());
    assert!(writer.take_finalized().is_empty());

    let partial_final = directory.join("partial.bin");
    let partial_part = part_path_for_id(&partial_final, 41);
    let writer = DownloadWriter::new();
    writer.start(
        41,
        partial_part.clone(),
        partial_final.clone(),
        8,
        true,
        false,
    );
    writer.write(41, 0, Arc::from(&b"abcd"[..]));
    writer.shutdown();
    assert!(!partial_final.exists());
    assert!(partial_part.exists(), "shutdown must keep partial data");
    // Start preallocates total_bytes (8); shutdown flushes instead of
    // finalizing, so the destination never appears.
    assert_eq!(
        std::fs::metadata(&partial_part)
            .expect("part metadata")
            .len(),
        8
    );
    assert!(writer.take_finalized().is_empty());
    let _ = std::fs::remove_dir_all(&directory);
}
