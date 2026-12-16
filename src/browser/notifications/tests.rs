use super::{parse_close_message, parse_permission_message, parse_show_message, RENDERER_SHIM};

#[test]
fn permission_messages_require_a_token() {
    assert_eq!(
            parse_permission_message(
                "__KASUMI_NOTIFICATION_PERMISSION__:{\"token\":\"abc\",\"origin\":\"https://example.com\"}"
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
            "__KASUMI_NOTIFICATION_SHOW__:{\"id\":\"kn-1\",\"title\":\"Hello\",\"body\":\"World\",\"tag\":\"chat\",\"requireInteraction\":true,\"origin\":\"https://example.com\"}",
        )
        .expect("valid notification payload");
    assert_eq!(payload.id, "kn-1");
    assert_eq!(payload.title, "Hello");
    assert_eq!(payload.body, "World");
    assert_eq!(payload.tag, "chat");
    assert!(payload.require_interaction);
    assert!(parse_show_message("__KASUMI_NOTIFICATION_SHOW__:{}").is_none());

    let long = "x".repeat(900);
    let truncated = parse_show_message(&format!(
        "__KASUMI_NOTIFICATION_SHOW__:{{\"id\":\"kn-2\",\"title\":\"t\",\"body\":\"{long}\"}}"
    ))
    .expect("long body payload");
    assert!(truncated.body.chars().count() <= 640);

    let oversized = "x".repeat(20 * 1024);
    assert!(parse_show_message(&format!(
        "__KASUMI_NOTIFICATION_SHOW__:{{\"id\":\"kn-3\",\"title\":\"{oversized}\"}}"
    ))
    .is_none());
}

#[test]
fn close_messages_carry_the_notification_id() {
    let payload = parse_close_message("__KASUMI_NOTIFICATION_CLOSE__:{\"id\":\"kn-3\"}")
        .expect("valid close payload");
    assert_eq!(payload.id, "kn-3");
    assert!(parse_close_message("__KASUMI_NOTIFICATION_CLOSE__:{}").is_none());
}

#[test]
fn renderer_shim_replaces_notification_and_keeps_the_api_surface() {
    assert!(RENDERER_SHIM.contains("Object.defineProperty(window, 'Notification'"));
    assert!(RENDERER_SHIM.contains("KasumiNotification.requestPermission"));
    assert!(RENDERER_SHIM.contains("__KASUMI_NOTIFICATION_SHOW__"));
    assert!(RENDERER_SHIM.contains("__kasumiNotificationEvent"));
    assert!(RENDERER_SHIM.contains("prototype.close"));
}

#[test]
fn notification_parsers_reject_malformed_and_missing_fields() {
    for message in [
        "__KASUMI_NOTIFICATION_PERMISSION__:",
        "__KASUMI_NOTIFICATION_PERMISSION__:{",
        "__KASUMI_NOTIFICATION_PERMISSION__:{\"token\":\"   \"}",
        "__KASUMI_NOTIFICATION_PERMISSION__:{\"token\":123}",
        "__KASUMI_NOTIFICATION_SHOW__:{\"id\":\"   \"}",
        "__KASUMI_NOTIFICATION_SHOW__:{\"id\":4}",
        "__KASUMI_NOTIFICATION_SHOW__:{\"id\":\"x\",\"title\":[]}",
        "__KASUMI_NOTIFICATION_CLOSE__:{}",
        "__KASUMI_NOTIFICATION_CLOSE__:{\"id\":\"   \"}",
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
fn notification_parsers_enforce_payload_size_and_trim_whitespace() {
    let oversized = format!(
        "__KASUMI_NOTIFICATION_PERMISSION__:{{\"token\":\"t\",\"origin\":\"{}\"}}",
        "x".repeat(20 * 1024)
    );
    assert!(parse_permission_message(&oversized).is_none());

    let permission = parse_permission_message(
            "__KASUMI_NOTIFICATION_PERMISSION__:  {\"token\":\"  tok  \",\"origin\":\" https://Chat.example/ \"}  ",
        )
        .expect("valid permission");
    assert_eq!(permission.token, "tok");
    assert_eq!(permission.origin, "https://Chat.example/");

    let show = parse_show_message(
            "__KASUMI_NOTIFICATION_SHOW__:{\"id\":\"  kn-1 \",\"title\":\"  hi  \",\"body\":\"\",\"tag\":\"\",\"origin\":\" https://x.example \"}",
        )
        .expect("valid show");
    assert_eq!(show.id, "kn-1");
    assert_eq!(show.title, "hi");
    assert_eq!(show.origin, "https://x.example");
    assert!(!show.require_interaction);
    assert_eq!(show.body, "");
    assert_eq!(show.tag, "");
}

#[test]
fn notification_truncation_respects_character_boundaries() {
    let title = "日本語".repeat(100);
    let body = "😀".repeat(800);
    let message = format!(
            "__KASUMI_NOTIFICATION_SHOW__:{{\"id\":\"kn-2\",\"title\":\"{title}\",\"body\":\"{body}\"}}"
        );
    let payload = parse_show_message(&message).expect("valid multibyte payload");
    assert_eq!(payload.title.chars().count(), 180);
    assert!(payload.title.ends_with('…'));
    assert_eq!(payload.body.chars().count(), 640);
    assert!(payload.body.ends_with('…'));
}

#[test]
fn notification_close_trims_id_and_rejects_empty() {
    let payload = parse_close_message("__KASUMI_NOTIFICATION_CLOSE__:{\"id\":\"  kn-9  \"}")
        .expect("valid close");
    assert_eq!(payload.id, "kn-9");
    assert!(parse_close_message("__KASUMI_NOTIFICATION_CLOSE__:{\"id\":\"  \"}").is_none());
}
