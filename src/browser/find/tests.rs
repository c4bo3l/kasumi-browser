use super::{
    clear_script, focus_script, fresh_bridge_token, next_script, parse_result, run_script,
    safe_bridge_token, shim_script, JS_MAX_SAFE_INTEGER, RENDERER_SHIM,
};

#[test]
fn parses_bounded_rich_find_payloads() {
    let message = concat!(
        "__KASUMI_FIND_RESULT__:",
        r#"{"requestId":7,"auth":99,"bridgeToken":12345,"count":2,"activeOrdinal":1,"snippets":[],"error":"","cleared":false}"#
    );
    let payload = parse_result(message).expect("valid payload");
    assert_eq!(payload.request_id, 7);
    assert_eq!(payload.auth, 99);
    assert_eq!(payload.bridge_token, 12345);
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
    let bridge_token = fresh_bridge_token();
    let run = run_script(
        11,
        bridge_token,
        3,
        99,
        "error|timeout",
        true,
        false,
        false,
        true,
    );
    assert!(run.contains("f.run("));
    assert!(run.contains("requestId"));
    assert!(run.contains("f.__kasumiOwner!==11"));
    assert!(run.contains(&format!("f.__kasumiBridgeToken!=={bridge_token}")));
    assert!(run.contains(&format!("const BRIDGE_TOKEN = {bridge_token};")));
    assert!(clear_script(11, bridge_token).contains("f.clear()"));
    assert!(
        run.contains("clear(false)"),
        "internal reset must stay silent"
    );
    assert!(focus_script(11, bridge_token, 4).contains("f.focus(3)"));
    assert!(next_script(11, bridge_token, true).contains("f.next(true)"));
    assert!(RENDERER_SHIM.contains("CSS.highlights"));
    assert!(RENDERER_SHIM.contains("createTreeWalker"));
    assert!(RENDERER_SHIM.contains("__KASUMI_FIND_BRIDGE_TOKEN__"));
    assert!(RENDERER_SHIM.contains("payload.bridgeToken = BRIDGE_TOKEN;"));
    assert!(shim_script(42, 77).contains("const OWNER = 42;"));
    assert!(shim_script(42, 77).contains("const BRIDGE_TOKEN = 77;"));
    assert!(shim_script(42, 77).contains("__kasumiFind"));
}

#[test]
fn shim_script_embeds_per_load_bridge_token_and_reinstalls_on_new_token() {
    let first = shim_script(42, 77);
    assert!(first.contains("const OWNER = 42;"));
    assert!(first.contains("const BRIDGE_TOKEN = 77;"));
    assert!(!first.contains("__KASUMI_FIND_BRIDGE_TOKEN__"));
    assert!(first.contains("existing.__kasumiBridgeToken === BRIDGE_TOKEN"));
    assert!(
        first.contains("existing.__kasumiShim !== true"),
        "page-seeded objects must not be clobbered"
    );
    assert!(
        first.contains("__kasumiShim: true"),
        "our shim must be recognizable for reinstall"
    );
    assert!(
        first.contains("configurable: true"),
        "a new per-load token must be able to replace the previous shim"
    );

    let second = shim_script(42, 78);
    assert!(second.contains("const BRIDGE_TOKEN = 78;"));
    assert!(!second.contains("const BRIDGE_TOKEN = 77;"));

    for script in [
        run_script(42, 77, 1, 77, "x", false, false, false, false),
        clear_script(42, 77),
        focus_script(42, 77, 1),
        next_script(42, 77, false),
    ] {
        assert!(script.contains("f.__kasumiOwner===42") || script.contains("f.__kasumiOwner!==42"));
        assert!(script.contains("f.__kasumiBridgeToken"));
        assert!(script.contains("77"));
    }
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
        "__KASUMI_FIND_RESULT__:{\"bridgeToken\":\"not-a-number\"}",
        "__KASUMI_FIND_RESULT__:{\"bridgeToken\":-1}",
        "__KASUMI_FIND_RESULT__:{\"snippets\":\"not-an-array\"}",
        "__KASUMI_FIND_RESULT__:{\"cleared\":\"yes\"}",
    ] {
        assert!(parse_result(invalid).is_none(), "accepted {invalid:?}");
    }
}

#[test]
fn parse_result_preserves_cleared_error_and_snippets() {
    let payload = parse_result(
            "__KASUMI_FIND_RESULT__:{\"requestId\":9,\"auth\":7,\"bridgeToken\":456,\"count\":0,\"activeOrdinal\":0,\"snippets\":[{\"ordinal\":1,\"before\":\"a\",\"matched\":\"b\",\"after\":\"c\",\"heading\":\"h\",\"href\":\"https://x.example/\",\"line\":\"l\",\"sentence\":\"s\"}],\"error\":\"bad regex\",\"cleared\":true,\"unknown\":123}",
        )
        .expect("valid payload");
    assert_eq!(payload.request_id, 9);
    assert_eq!(payload.auth, 7);
    assert_eq!(payload.bridge_token, 456);
    assert!(payload.cleared);
    assert_eq!(payload.error, "bad regex");
    assert_eq!(payload.snippets.len(), 1);
    assert_eq!(payload.snippets[0].matched, "b");
}

#[test]
fn run_script_escapes_untrusted_queries_into_json_literals() {
    let query = "line1\nline2 \"quote\" \\slash \\u{2028} 日本語";
    let script = run_script(11, 77, 4, 98, query, false, true, true, false);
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
    assert!(focus_script(11, 77, 0).contains("f.focus(0)"));
    assert!(focus_script(11, 77, -7).contains("f.focus(0)"));
    assert!(focus_script(11, 77, i32::MIN).contains("f.focus(0)"));
    assert!(next_script(11, 77, false).contains("f.next(false)"));
    assert!(next_script(11, 77, true).contains("f.next(true)"));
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

#[test]
fn fresh_bridge_tokens_are_nonzero_js_safe_and_round_trip() {
    assert_eq!(JS_MAX_SAFE_INTEGER, (1u64 << 53) - 1);
    assert_eq!(
        (JS_MAX_SAFE_INTEGER as f64) as u64,
        JS_MAX_SAFE_INTEGER,
        "the maximum safe integer must survive a JS Number round-trip"
    );
    assert!(!safe_bridge_token(0));
    assert!(safe_bridge_token(JS_MAX_SAFE_INTEGER));
    assert!(!safe_bridge_token(JS_MAX_SAFE_INTEGER + 1));

    let mut previous = 0u64;
    for _ in 0..10_000 {
        let token = fresh_bridge_token();
        assert_ne!(token, 0, "bridge tokens must be nonzero");
        assert!(
            token <= JS_MAX_SAFE_INTEGER,
            "token {token} exceeds JS Number.MAX_SAFE_INTEGER"
        );
        assert!(safe_bridge_token(token));
        // Exact IEEE-754 double / JavaScript number round-trip.
        let as_number = token as f64;
        assert_eq!(as_number as u64, token);
        // JSON number round-trip, as used by the console bridge.
        let json = serde_json::to_string(&token).expect("serialize token");
        let parsed: u64 = serde_json::from_str(&json).expect("parse token");
        assert_eq!(parsed, token);
        let value: serde_json::Value = serde_json::from_str(&json).expect("json value");
        assert_eq!(value.as_u64(), Some(token));
        assert_eq!(value.as_f64(), Some(as_number));
        if previous != 0 {
            assert_ne!(token, previous, "consecutive tokens must differ");
        }
        previous = token;
    }
}

#[test]
fn tokens_above_js_safe_integer_do_not_round_trip_and_are_not_generated() {
    // 2^53 + 1 is the classic integer JavaScript cannot represent exactly.
    let unsafe_token = JS_MAX_SAFE_INTEGER + 2;
    assert!(!safe_bridge_token(unsafe_token));
    assert_ne!(
        (unsafe_token as f64) as u64,
        unsafe_token,
        "test premise: token must be unrepresentable as a JS Number"
    );

    // Parsing stays permissive, but the client compares it against a safe
    // current token, so an unsafe or forged payload can never match.
    let payload = parse_result(&format!(
        "__KASUMI_FIND_RESULT__:{{\"requestId\":1,\"bridgeToken\":{unsafe_token}}}"
    ))
    .expect("permissive parse");
    assert_eq!(payload.bridge_token, unsafe_token);
    assert!(!safe_bridge_token(payload.bridge_token));

    // A legacy payload without bridgeToken defaults to 0 and is rejected by
    // the same safe-token predicate.
    let missing =
        parse_result("__KASUMI_FIND_RESULT__:{\"requestId\":1}").expect("legacy payload parses");
    assert_eq!(missing.bridge_token, 0);
    assert!(!safe_bridge_token(missing.bridge_token));
}

#[test]
fn find_result_payload_round_trips_bridge_token_and_auth() {
    let bridge_token = fresh_bridge_token();
    let auth = fresh_bridge_token();
    let message = format!(
        "__KASUMI_FIND_RESULT__:{{\"requestId\":7,\"auth\":{auth},\"bridgeToken\":{bridge_token},\"count\":2,\"activeOrdinal\":1,\"snippets\":[],\"error\":\"\",\"cleared\":false}}"
    );
    let payload = parse_result(&message).expect("valid payload");
    assert_eq!(payload.request_id, 7);
    assert_eq!(payload.auth, auth);
    assert_eq!(payload.bridge_token, bridge_token);
    assert_eq!(payload.bridge_token, bridge_token as f64 as u64);
    assert!(safe_bridge_token(payload.bridge_token));
    assert!(safe_bridge_token(payload.auth));
}

#[test]
fn find_shim_executes_under_node_and_round_trips_per_load_bridge_tokens() {
    const HARNESS: &str = r#"
const assert = require('assert');
global.window = global;
global.Node = { DOCUMENT_POSITION_PRECEDING: 2 };
global.NodeFilter = { SHOW_TEXT: 4, FILTER_REJECT: 2, FILTER_ACCEPT: 1 };
const parent = { closest: () => null };
const textNode = { nodeValue: 'Hello world Hello', parentElement: parent, compareDocumentPosition: () => 0 };
global.document = {
  body: {},
  querySelectorAll: () => [],
  createTreeWalker: () => {
    let done = false;
    return { nextNode: () => { if (done) return null; done = true; return textNode; } };
  },
  createRange: () => ({
    startContainer: textNode,
    endContainer: textNode,
    startOffset: 0,
    endOffset: 0,
    setStart(node, offset) { this.startContainer = node; this.startOffset = offset; },
    setEnd(node, offset) { this.endContainer = node; this.endOffset = offset; }
  })
};
window.getSelection = () => null;
const logs = [];
console.log = (...args) => logs.push(args.join(' '));
const PREFIX = '__KASUMI_FIND_RESULT__:';
const parseLogs = () => logs.filter((line) => line.startsWith(PREFIX))
  .map((line) => JSON.parse(line.slice(PREFIX.length)));
__SHIM_77__
const api77 = window.__kasumiFind;
assert.strictEqual(api77.__kasumiOwner, 42);
assert.strictEqual(api77.__kasumiBridgeToken, 77);
api77.run({ requestId: 7, query: 'Hello', matchCase: true, regex: false, wholeWord: false, multiTerm: false }, 99);
let payloads = parseLogs();
assert.ok(payloads.length >= 1);
const result = payloads[0];
assert.strictEqual(result.requestId, 7);
assert.strictEqual(result.auth, 99);
assert.strictEqual(result.bridgeToken, 77);
assert.strictEqual(result.count, 2);
assert.strictEqual(result.cleared, false);
assert.strictEqual(result.snippets.length, 2);
assert.strictEqual(result.snippets[0].matched, 'Hello');
__SHIM_88__
assert.strictEqual(window.__kasumiFind.__kasumiOwner, 42);
assert.strictEqual(window.__kasumiFind.__kasumiBridgeToken, 88);
const beforeStale = logs.length;
__FOCUS_77__
assert.strictEqual(logs.length, beforeStale, 'stale token focus script must be rejected');
__CLEAR_88__
payloads = parseLogs();
const cleared = payloads[payloads.length - 1];
assert.strictEqual(cleared.bridgeToken, 88);
assert.strictEqual(cleared.cleared, true);
process.stdout.write('ok\n');
"#;
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "kasumi-find-shim-test-{}-{unique}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("create harness dir");
    let path = dir.join("harness.js");
    let script = HARNESS
        .replace("__SHIM_77__", &shim_script(42, 77))
        .replace("__SHIM_88__", &shim_script(42, 88))
        .replace("__FOCUS_77__", &focus_script(42, 77, 1))
        .replace("__CLEAR_88__", &clear_script(42, 88));
    std::fs::write(&path, script).expect("write harness");
    let output = std::process::Command::new("node")
        .arg(&path)
        .output()
        .expect("node is required to execute the find shim test");
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        output.status.success(),
        "node find shim harness failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
