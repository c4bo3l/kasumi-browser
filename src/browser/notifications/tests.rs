use super::{
    parse_close_message, parse_permission_message, parse_show_message, shim_script, RENDERER_SHIM,
};
use crate::browser::find::JS_MAX_SAFE_INTEGER;

#[test]
fn permission_messages_require_a_token() {
    assert_eq!(
            parse_permission_message(
                "__KASUMI_NOTIFICATION_PERMISSION__:{\"token\":\"abc\",\"origin\":\"https://example.com\",\"bridgeToken\":12345}"
            )
            .expect("valid permission payload")
            .token,
            "abc"
        );
    assert!(parse_permission_message("__KASUMI_NOTIFICATION_PERMISSION__:{}").is_none());
    assert!(parse_permission_message("ordinary console output").is_none());
}

#[test]
fn notification_messages_require_an_id_and_are_truncated() {
    let payload = parse_show_message(
            "__KASUMI_NOTIFICATION_SHOW__:{\"id\":\"kn-1\",\"title\":\"Hello\",\"body\":\"World\",\"tag\":\"chat\",\"requireInteraction\":true,\"origin\":\"https://example.com\",\"bridgeToken\":12345}",
        )
        .expect("valid notification payload");
    assert_eq!(payload.id, "kn-1");
    assert_eq!(payload.title, "Hello");
    assert_eq!(payload.body, "World");
    assert_eq!(payload.tag, "chat");
    assert_eq!(payload.bridge_token, 12345);
    assert!(payload.require_interaction);
    assert!(parse_show_message("__KASUMI_NOTIFICATION_SHOW__:{}").is_none());

    let long = "x".repeat(900);
    let truncated = parse_show_message(&format!(
        "__KASUMI_NOTIFICATION_SHOW__:{{\"id\":\"kn-2\",\"title\":\"t\",\"body\":\"{long}\",\"bridgeToken\":12345}}"
    ))
    .expect("long body payload");
    assert!(truncated.body.chars().count() <= 640);

    let oversized = "x".repeat(20 * 1024);
    assert!(parse_show_message(&format!(
        "__KASUMI_NOTIFICATION_SHOW__:{{\"id\":\"kn-3\",\"title\":\"{oversized}\",\"bridgeToken\":12345}}"
    ))
    .is_none());
}

#[test]
fn close_messages_carry_the_notification_id() {
    let payload = parse_close_message(
        "__KASUMI_NOTIFICATION_CLOSE__:{\"id\":\"kn-3\",\"bridgeToken\":12345}",
    )
    .expect("valid close payload");
    assert_eq!(payload.id, "kn-3");
    assert_eq!(payload.bridge_token, 12345);
    assert!(parse_close_message("__KASUMI_NOTIFICATION_CLOSE__:{}").is_none());
}

#[test]
fn renderer_shim_replaces_notification_and_keeps_the_api_surface() {
    assert!(RENDERER_SHIM.contains("Object.defineProperty(window, 'Notification'"));
    assert!(RENDERER_SHIM.contains("KasumiNotification.requestPermission"));
    assert!(RENDERER_SHIM.contains("__KASUMI_NOTIFICATION_SHOW__"));
    assert!(RENDERER_SHIM.contains("__kasumiNotificationEvent"));
    assert!(RENDERER_SHIM.contains("prototype.close"));
    assert!(RENDERER_SHIM.contains("const BRIDGE_TOKEN = __KASUMI_NOTIFICATION_BRIDGE_TOKEN__;"));
    assert!(RENDERER_SHIM.contains("payload.bridgeToken = BRIDGE_TOKEN;"));
}

#[test]
fn shim_script_embeds_the_bridge_token_in_every_payload() {
    let shim = shim_script(4242);
    assert!(shim.contains("const BRIDGE_TOKEN = 4242;"));
    assert!(!shim.contains("__KASUMI_NOTIFICATION_BRIDGE_TOKEN__"));
    assert!(shim.contains("payload.bridgeToken = BRIDGE_TOKEN;"));
    // The single `post` helper is used for permission, show, and close.
    assert!(shim.contains("post(PERMISSION_PREFIX,"));
    assert!(shim.contains("post(SHOW_PREFIX,"));
    assert!(shim.contains("post(CLOSE_PREFIX,"));
    assert!(shim.contains("const post = (prefix, payload)"));
}

#[test]
fn notification_parsers_reject_malformed_and_missing_fields() {
    for message in [
        "__KASUMI_NOTIFICATION_PERMISSION__:",
        "__KASUMI_NOTIFICATION_PERMISSION__:{",
        "__KASUMI_NOTIFICATION_PERMISSION__:{\"token\":\"   \",\"bridgeToken\":12345}",
        "__KASUMI_NOTIFICATION_PERMISSION__:{\"token\":123,\"bridgeToken\":12345}",
        "__KASUMI_NOTIFICATION_PERMISSION__:{\"token\":\"abc\"}",
        "__KASUMI_NOTIFICATION_PERMISSION__:{\"token\":\"abc\",\"bridgeToken\":0}",
        "__KASUMI_NOTIFICATION_PERMISSION__:{\"token\":\"abc\",\"bridgeToken\":-1}",
        "__KASUMI_NOTIFICATION_PERMISSION__:{\"token\":\"abc\",\"bridgeToken\":\"123\"}",
        "__KASUMI_NOTIFICATION_SHOW__:{\"id\":\"   \",\"bridgeToken\":12345}",
        "__KASUMI_NOTIFICATION_SHOW__:{\"id\":4,\"bridgeToken\":12345}",
        "__KASUMI_NOTIFICATION_SHOW__:{\"id\":\"x\",\"title\":[],\"bridgeToken\":12345}",
        "__KASUMI_NOTIFICATION_SHOW__:{\"id\":\"x\"}",
        "__KASUMI_NOTIFICATION_SHOW__:{\"id\":\"x\",\"bridgeToken\":0}",
        "__KASUMI_NOTIFICATION_CLOSE__:{}",
        "__KASUMI_NOTIFICATION_CLOSE__:{\"id\":\"   \",\"bridgeToken\":12345}",
        "__KASUMI_NOTIFICATION_CLOSE__:{\"id\":\"kn-1\"}",
        "__KASUMI_NOTIFICATION_CLOSE__:{\"id\":\"kn-1\",\"bridgeToken\":0}",
        "__KASUMI_NOTIFICATION_CLOSE__:[]",
        "plain console message",
    ] {
        // The right parser family must reject each case.
        if message.starts_with("__KASUMI_NOTIFICATION_PERMISSION__:") {
            assert!(parse_permission_message(message).is_none(), "{message:?}");
        } else if message.starts_with("__KASUMI_NOTIFICATION_SHOW__:") {
            assert!(parse_show_message(message).is_none(), "{message:?}");
        } else if message.starts_with("__KASUMI_NOTIFICATION_CLOSE__:") {
            assert!(parse_close_message(message).is_none(), "{message:?}");
        } else {
            assert!(parse_show_message(message).is_none());
        }
    }
}

#[test]
fn notification_parsers_require_js_safe_bridge_tokens() {
    let unsafe_tokens = [
        String::new(),
        ",\"bridgeToken\":0".to_string(),
        format!(",\"bridgeToken\":{}", JS_MAX_SAFE_INTEGER + 1),
        format!(",\"bridgeToken\":{}", JS_MAX_SAFE_INTEGER + 2),
        ",\"bridgeToken\":-1".to_string(),
        ",\"bridgeToken\":\"123\"".to_string(),
    ];
    for bad in &unsafe_tokens {
        assert!(
            parse_permission_message(&format!(
                "__KASUMI_NOTIFICATION_PERMISSION__:{{\"token\":\"abc\"{bad}}}"
            ))
            .is_none(),
            "permission accepted bridge token {bad:?}"
        );
        assert!(
            parse_show_message(&format!(
                "__KASUMI_NOTIFICATION_SHOW__:{{\"id\":\"kn-1\"{bad}}}"
            ))
            .is_none(),
            "show accepted bridge token {bad:?}"
        );
        assert!(
            parse_close_message(&format!(
                "__KASUMI_NOTIFICATION_CLOSE__:{{\"id\":\"kn-1\"{bad}}}"
            ))
            .is_none(),
            "close accepted bridge token {bad:?}"
        );
    }

    for token in [1u64, JS_MAX_SAFE_INTEGER] {
        assert_eq!(
            parse_permission_message(&format!(
                "__KASUMI_NOTIFICATION_PERMISSION__:{{\"token\":\"abc\",\"bridgeToken\":{token}}}"
            ))
            .expect("valid permission bridge token")
            .bridge_token,
            token
        );
        assert_eq!(
            parse_show_message(&format!(
                "__KASUMI_NOTIFICATION_SHOW__:{{\"id\":\"kn-1\",\"bridgeToken\":{token}}}"
            ))
            .expect("valid show bridge token")
            .bridge_token,
            token
        );
        assert_eq!(
            parse_close_message(&format!(
                "__KASUMI_NOTIFICATION_CLOSE__:{{\"id\":\"kn-1\",\"bridgeToken\":{token}}}"
            ))
            .expect("valid close bridge token")
            .bridge_token,
            token
        );
    }
}

#[test]
fn notification_parsers_enforce_payload_size_and_trim_whitespace() {
    let oversized = format!(
        "__KASUMI_NOTIFICATION_PERMISSION__:{{\"token\":\"t\",\"origin\":\"{}\",\"bridgeToken\":12345}}",
        "x".repeat(20 * 1024)
    );
    assert!(parse_permission_message(&oversized).is_none());

    let permission = parse_permission_message(
            "__KASUMI_NOTIFICATION_PERMISSION__:  {\"token\":\"  tok  \",\"origin\":\" https://Chat.example/ \",\"bridgeToken\":12345}  ",
        )
        .expect("valid permission");
    assert_eq!(permission.token, "tok");
    assert_eq!(permission.origin, "https://Chat.example/");
    assert_eq!(permission.bridge_token, 12345);

    let show = parse_show_message(
            "__KASUMI_NOTIFICATION_SHOW__:{\"id\":\"  kn-1 \",\"title\":\"  hi  \",\"body\":\"\",\"tag\":\"\",\"origin\":\" https://x.example \",\"bridgeToken\":12345}",
        )
        .expect("valid show");
    assert_eq!(show.id, "kn-1");
    assert_eq!(show.title, "hi");
    assert_eq!(show.origin, "https://x.example");
    assert!(!show.require_interaction);
    assert_eq!(show.body, "");
    assert_eq!(show.tag, "");
    assert_eq!(show.bridge_token, 12345);
}

#[test]
fn notification_truncation_respects_character_boundaries() {
    let title = "日本語".repeat(100);
    let body = "😀".repeat(800);
    let message = format!(
            "__KASUMI_NOTIFICATION_SHOW__:{{\"id\":\"kn-2\",\"title\":\"{title}\",\"body\":\"{body}\",\"bridgeToken\":12345}}"
        );
    let payload = parse_show_message(&message).expect("valid multibyte payload");
    assert_eq!(payload.title.chars().count(), 180);
    assert!(payload.title.ends_with('…'));
    assert_eq!(payload.body.chars().count(), 640);
    assert!(payload.body.ends_with('…'));
}

#[test]
fn notification_close_trims_id_and_rejects_empty() {
    let payload = parse_close_message(
        "__KASUMI_NOTIFICATION_CLOSE__:{\"id\":\"  kn-9  \",\"bridgeToken\":12345}",
    )
    .expect("valid close");
    assert_eq!(payload.id, "kn-9");
    assert_eq!(payload.bridge_token, 12345);
    assert!(parse_close_message(
        "__KASUMI_NOTIFICATION_CLOSE__:{\"id\":\"  \",\"bridgeToken\":12345}"
    )
    .is_none());
}

#[test]
fn notification_shim_executes_under_node_and_round_trips_per_load_bridge_tokens() {
    const HARNESS: &str = r#"
const assert = require('assert');
global.window = global;
global.location = { origin: 'https://chat.example' };
function NativeNotification() {}
global.Notification = NativeNotification;
global.setTimeout = (fn) => { queueMicrotask(fn); return 0; };
global.clearTimeout = () => {};
const logs = [];
console.log = (...args) => logs.push(args.join(' '));
const PERMISSION = '__KASUMI_NOTIFICATION_PERMISSION__:';
const SHOW = '__KASUMI_NOTIFICATION_SHOW__:';
const CLOSE = '__KASUMI_NOTIFICATION_CLOSE__:';
const parsePrefix = (prefix) => logs.filter((line) => line.startsWith(prefix))
  .map((line) => JSON.parse(line.slice(prefix.length)));
__SHIM_4242__
(async () => {
  const api = window.Notification;
  const promise = api.requestPermission();
  assert.strictEqual(api.permission, 'default');
  const permission = parsePrefix(PERMISSION)[0];
  assert.ok(permission);
  assert.strictEqual(permission.bridgeToken, 4242);
  assert.ok(typeof permission.token === 'string' && permission.token.length > 0);
  assert.strictEqual(permission.origin, 'https://chat.example');
  window.__kasumiResolveNotificationPermission(permission.token, true);
  assert.strictEqual(await promise, 'granted');
  assert.strictEqual(api.permission, 'granted');

  const notification = new api('Hello', { body: 'Body', tag: 'chat' });
  const show = parsePrefix(SHOW)[0];
  assert.ok(show);
  assert.strictEqual(show.bridgeToken, 4242);
  assert.strictEqual(show.id, notification.__kasumiId);
  assert.strictEqual(show.title, 'Hello');
  assert.strictEqual(show.body, 'Body');
  let clicked = false;
  notification.addEventListener('click', () => { clicked = true; });
  window.__kasumiNotificationEvent(show.id, 'click');
  assert.strictEqual(clicked, true);
  const closed = parsePrefix(CLOSE)[0];
  assert.ok(closed);
  assert.strictEqual(closed.bridgeToken, 4242);
  assert.strictEqual(closed.id, show.id);

  __SHIM_9999__
  const nextApi = window.Notification;
  assert.notStrictEqual(nextApi, api);
  const nextPromise = nextApi.requestPermission();
  const nextPermission = parsePrefix(PERMISSION).slice(-1)[0];
  assert.strictEqual(nextPermission.bridgeToken, 9999);
  window.__kasumiResolveNotificationPermission(nextPermission.token, true);
  assert.strictEqual(await nextPromise, 'granted');
  assert.strictEqual(parsePrefix(PERMISSION)[0].bridgeToken, 4242);
  process.stdout.write('ok\n');
})().catch((error) => {
  console.error(error && error.stack ? error.stack : String(error));
  process.exit(1);
});
"#;
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "kasumi-notification-shim-test-{}-{unique}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("create harness dir");
    let path = dir.join("harness.js");
    let script = HARNESS
        .replace("__SHIM_4242__", &shim_script(4242))
        .replace("__SHIM_9999__", &shim_script(9999));
    std::fs::write(&path, script).expect("write harness");
    let output = std::process::Command::new("node")
        .arg(&path)
        .output()
        .expect("node is required to execute the notification shim test");
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        output.status.success(),
        "node notification shim harness failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
