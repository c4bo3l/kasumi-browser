use super::{
    clear_script, focus_script, next_script, parse_result, run_script, shim_script, RENDERER_SHIM,
};

#[test]
fn parses_bounded_rich_find_payloads() {
    let message = concat!(
        "__KASUMI_FIND_RESULT__:",
        r#"{"requestId":7,"count":2,"activeOrdinal":1,"snippets":[],"error":"","cleared":false}"#
    );
    let payload = parse_result(message).expect("valid payload");
    assert_eq!(payload.request_id, 7);
    assert_eq!(payload.count, 2);
    assert_eq!(payload.active_ordinal, 1);
    assert!(parse_result("ordinary page logging").is_none());
}

#[test]
fn rejects_oversized_payloads() {
    let oversized = format!(
        "__KASUMI_FIND_RESULT__:{}",
        "x".repeat(super::MAX_PAYLOAD_BYTES + 1)
    );
    assert!(parse_result(&oversized).is_none());
}

#[test]
fn renderer_scripts_target_the_installed_shim() {
    let run = run_script(11, 3, 99, "error|timeout", true, false, false, true);
    assert!(run.contains("f.run("));
    assert!(run.contains("requestId"));
    assert!(run.contains("f.__kasumiOwner!==11"));
    assert!(clear_script(11).contains("f.clear()"));
    assert!(
        run.contains("clear(false)"),
        "internal reset must stay silent"
    );
    assert!(focus_script(11, 4).contains("f.focus(3)"));
    assert!(next_script(11, true).contains("f.next(true)"));
    assert!(RENDERER_SHIM.contains("CSS.highlights"));
    assert!(RENDERER_SHIM.contains("createTreeWalker"));
    assert!(shim_script(42).contains("const OWNER = 42;"));
    assert!(shim_script(42).contains("__kasumiFind"));
}

#[test]
fn parse_result_rejects_malformed_and_wrong_typed_payloads() {
    for invalid in [
        "__KASUMI_FIND_RESULT__:",
        "__KASUMI_FIND_RESULT__:   ",
        "__KASUMI_FIND_RESULT__:{",
        "__KASUMI_FIND_RESULT__:null",
        "__KASUMI_FIND_RESULT__:[]",
        "__KASUMI_FIND_RESULT__:{\"requestId\":\"not-a-number\"}",
        "__KASUMI_FIND_RESULT__:{\"snippets\":\"not-an-array\"}",
        "__KASUMI_FIND_RESULT__:{\"cleared\":\"yes\"}",
    ] {
        assert!(parse_result(invalid).is_none(), "accepted {invalid:?}");
    }
}

#[test]
fn parse_result_preserves_cleared_error_and_snippets() {
    let payload = parse_result(
            "__KASUMI_FIND_RESULT__:{\"requestId\":9,\"count\":0,\"activeOrdinal\":0,\"snippets\":[{\"ordinal\":1,\"before\":\"a\",\"matched\":\"b\",\"after\":\"c\",\"heading\":\"h\",\"href\":\"https://x.example/\",\"line\":\"l\",\"sentence\":\"s\"}],\"error\":\"bad regex\",\"cleared\":true,\"unknown\":123}",
        )
        .expect("valid payload");
    assert_eq!(payload.request_id, 9);
    assert!(payload.cleared);
    assert_eq!(payload.error, "bad regex");
    assert_eq!(payload.snippets.len(), 1);
    assert_eq!(payload.snippets[0].matched, "b");
}

#[test]
fn run_script_escapes_untrusted_queries_into_json_literals() {
    let query = "line1\nline2 \"quote\" \\slash \\u{2028} 日本語";
    let script = run_script(11, 4, 98, query, false, true, true, false);
    let escaped = serde_json::to_string(query).expect("serialize query");
    assert!(
        script.contains(&format!("\"query\":{escaped}")),
        "query was not JSON-escaped: {script}"
    );
    assert!(!script.contains("line1\nline2"), "raw newline injected");
    // Numeric/boolean option values are JSON literals, never raw input.
    assert!(script.contains("\"requestId\":4"));
    assert!(script.contains("\"regex\":true"));
    assert!(script.contains("\"multiTerm\":false"));
}

#[test]
fn find_script_ordinals_saturate_at_zero() {
    assert!(focus_script(11, 0).contains("f.focus(0)"));
    assert!(focus_script(11, -7).contains("f.focus(0)"));
    assert!(focus_script(11, i32::MIN).contains("f.focus(0)"));
    assert!(next_script(11, false).contains("f.next(false)"));
    assert!(next_script(11, true).contains("f.next(true)"));
}

#[test]
fn find_payload_size_limit_is_enforced_at_boundary() {
    let prefix = "__KASUMI_FIND_RESULT__:";
    let over = format!(
        "{prefix}{{\"error\":\"{}\"}}",
        "x".repeat(super::MAX_PAYLOAD_BYTES)
    );
    assert!(parse_result(&over).is_none());
    let near = format!(
        "{prefix}{{\"requestId\":1,\"error\":\"{}\"}}",
        "x".repeat(super::MAX_PAYLOAD_BYTES - 64)
    );
    assert!(
        parse_result(&near).is_some(),
        "payload just under cap should parse"
    );
}
