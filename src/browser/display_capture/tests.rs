use super::{
    parse_ack_message, parse_request_message, screen_device_id, shim_script, window_device_id,
    RENDERER_SHIM,
};
use crate::browser::find::JS_MAX_SAFE_INTEGER;

#[test]
fn desktop_media_ids_match_chromium_serialization() {
    assert_eq!(screen_device_id(37), "screen:37:0");
    assert_eq!(window_device_id(91234), "window:91234:0");
}

#[test]
fn renderer_shim_uses_legacy_desktop_capture_constraints() {
    assert!(RENDERER_SHIM.contains("chromeMediaSource: 'desktop'"));
    assert!(RENDERER_SHIM.contains("chromeMediaSourceId: String(deviceId)"));
    assert!(!RENDERER_SHIM.contains("deviceId: { ideal"));
    assert!(RENDERER_SHIM.contains("__KASUMI_DISPLAY_MEDIA_REQUEST__"));
}

#[test]
fn renderer_shim_retries_display_capture_without_system_audio() {
    assert!(RENDERER_SHIM.contains("capture(true).catch(() => capture(false))"));
}

#[test]
fn renderer_shim_serializes_audio_and_video_requests() {
    assert!(RENDERER_SHIM.contains("getUserMediaChain"));
    assert!(RENDERER_SHIM.contains("mediaDevices.getUserMedia = serializedGetUserMedia"));
}

#[test]
fn renderer_shim_guard_cannot_be_preempted_by_page_flag() {
    assert!(!RENDERER_SHIM.contains("hasOwnProperty.call(window, SHIM_FLAG)"));
    assert!(!RENDERER_SHIM.contains("__kasumiShimMarker"));
    assert!(!RENDERER_SHIM.contains("if (existingResolve"));
    assert!(RENDERER_SHIM.contains("configurable: false"));
    assert!(RENDERER_SHIM.contains("writable: false"));
}

#[test]
fn page_legacy_desktop_constraints_are_rejected() {
    assert!(RENDERER_SHIM.contains("hasLegacyDesktopConstraints"));
    assert!(RENDERER_SHIM.contains("part.chromeMediaSource"));
    assert!(RENDERER_SHIM.contains("mandatory.chromeMediaSourceId"));
    assert!(RENDERER_SHIM.contains("Desktop capture requires the native source picker"));
    assert!(RENDERER_SHIM.contains("'NotAllowedError'"));
}

#[test]
fn renderer_shim_embeds_bridge_token_and_json_bridge_payloads() {
    assert!(RENDERER_SHIM.contains("const BRIDGE_TOKEN = __KASUMI_DISPLAY_BRIDGE_TOKEN__;"));
    assert!(RENDERER_SHIM.contains("bridgeToken: BRIDGE_TOKEN"));
    let shim = shim_script(77);
    assert!(shim.contains("const BRIDGE_TOKEN = 77;"));
    assert!(!shim.contains("__KASUMI_DISPLAY_BRIDGE_TOKEN__"));
    assert!(shim.contains("'__KASUMI_DISPLAY_MEDIA_REQUEST__:' + JSON.stringify({"));
    assert!(shim.contains("'__KASUMI_DISPLAY_MEDIA_ACK__:' + JSON.stringify({"));
}

#[test]
fn display_media_request_parser_accepts_bounded_json_payloads() {
    let payload = parse_request_message(
        "__KASUMI_DISPLAY_MEDIA_REQUEST__:{\"token\":\"  kdm-abc  \",\"bridgeToken\":77}",
    )
    .expect("valid request payload");
    assert_eq!(payload.token, "kdm-abc");
    assert_eq!(payload.bridge_token, 77);

    let max_safe = parse_request_message(&format!(
        "__KASUMI_DISPLAY_MEDIA_REQUEST__:{{\"token\":\"kdm-max\",\"bridgeToken\":{JS_MAX_SAFE_INTEGER}}}"
    ))
    .expect("max safe bridge token");
    assert_eq!(max_safe.bridge_token, JS_MAX_SAFE_INTEGER);
}

#[test]
fn display_media_request_parser_rejects_invalid_payloads() {
    let oversized_token = "k".repeat(129);
    let oversized_payload = format!(
        "__KASUMI_DISPLAY_MEDIA_REQUEST__:{{\"token\":\"kdm-1\",\"bridgeToken\":77,\"pad\":\"{}\"}}",
        "x".repeat(2048)
    );
    for invalid in [
        "__KASUMI_DISPLAY_MEDIA_REQUEST__:".to_string(),
        "__KASUMI_OTHER__:{\"token\":\"kdm-1\",\"bridgeToken\":77}".to_string(),
        "__KASUMI_DISPLAY_MEDIA_REQUEST__:{".to_string(),
        "__KASUMI_DISPLAY_MEDIA_REQUEST__:[]".to_string(),
        "__KASUMI_DISPLAY_MEDIA_REQUEST__:{\"bridgeToken\":77}".to_string(),
        "__KASUMI_DISPLAY_MEDIA_REQUEST__:{\"token\":\"   \",\"bridgeToken\":77}".to_string(),
        format!("__KASUMI_DISPLAY_MEDIA_REQUEST__:{{\"token\":\"{oversized_token}\",\"bridgeToken\":77}}"),
        "__KASUMI_DISPLAY_MEDIA_REQUEST__:{\"token\":\"kdm-1\"}".to_string(),
        "__KASUMI_DISPLAY_MEDIA_REQUEST__:{\"token\":\"kdm-1\",\"bridgeToken\":0}".to_string(),
        format!(
            "__KASUMI_DISPLAY_MEDIA_REQUEST__:{{\"token\":\"kdm-1\",\"bridgeToken\":{}}}",
            JS_MAX_SAFE_INTEGER + 1
        ),
        format!(
            "__KASUMI_DISPLAY_MEDIA_REQUEST__:{{\"token\":\"kdm-1\",\"bridgeToken\":{}}}",
            JS_MAX_SAFE_INTEGER + 2
        ),
        "__KASUMI_DISPLAY_MEDIA_REQUEST__:{\"token\":\"kdm-1\",\"bridgeToken\":-1}".to_string(),
        "__KASUMI_DISPLAY_MEDIA_REQUEST__:{\"token\":\"kdm-1\",\"bridgeToken\":\"77\"}".to_string(),
        oversized_payload,
    ] {
        assert!(
            parse_request_message(&invalid).is_none(),
            "accepted invalid request {invalid:?}"
        );
    }
}

#[test]
fn display_media_ack_parser_accepts_bounded_json_payloads() {
    let payload = parse_ack_message(
            "__KASUMI_DISPLAY_MEDIA_ACK__:{\"token\":\"  kdm-abc  \",\"deviceId\":\" screen:1:0 \",\"audioRequested\":true,\"bridgeToken\":77}",
        )
        .expect("valid ack payload");
    assert_eq!(payload.token, "kdm-abc");
    assert_eq!(payload.device_id, "screen:1:0");
    assert!(payload.audio_requested);
    assert_eq!(payload.bridge_token, 77);

    let empty_device = parse_ack_message(
        "__KASUMI_DISPLAY_MEDIA_ACK__:{\"token\":\"kdm-abc\",\"deviceId\":\"\",\"bridgeToken\":77}",
    )
    .expect("empty device id is allowed");
    assert_eq!(empty_device.device_id, "");

    let max_safe = parse_ack_message(&format!(
        "__KASUMI_DISPLAY_MEDIA_ACK__:{{\"token\":\"kdm-max\",\"bridgeToken\":{JS_MAX_SAFE_INTEGER}}}"
    ))
    .expect("max safe bridge token");
    assert_eq!(max_safe.bridge_token, JS_MAX_SAFE_INTEGER);
}

#[test]
fn display_media_ack_parser_rejects_invalid_payloads() {
    let oversized_token = "k".repeat(129);
    let oversized_device = format!("screen:{}:0", "9".repeat(130));
    let oversized_payload = format!(
        "__KASUMI_DISPLAY_MEDIA_ACK__:{{\"token\":\"kdm-1\",\"bridgeToken\":77,\"pad\":\"{}\"}}",
        "x".repeat(2048)
    );
    for invalid in [
        "__KASUMI_DISPLAY_MEDIA_ACK__:".to_string(),
        "__KASUMI_OTHER__:{\"token\":\"kdm-1\",\"bridgeToken\":77}".to_string(),
        "__KASUMI_DISPLAY_MEDIA_ACK__:{".to_string(),
        "__KASUMI_DISPLAY_MEDIA_ACK__:[]".to_string(),
        "__KASUMI_DISPLAY_MEDIA_ACK__:{\"bridgeToken\":77}".to_string(),
        "__KASUMI_DISPLAY_MEDIA_ACK__:{\"token\":\"   \",\"bridgeToken\":77}".to_string(),
        format!("__KASUMI_DISPLAY_MEDIA_ACK__:{{\"token\":\"{oversized_token}\",\"bridgeToken\":77}}"),
        format!("__KASUMI_DISPLAY_MEDIA_ACK__:{{\"token\":\"kdm-1\",\"deviceId\":\"{oversized_device}\",\"bridgeToken\":77}}"),
        "__KASUMI_DISPLAY_MEDIA_ACK__:{\"token\":\"kdm-1\"}".to_string(),
        "__KASUMI_DISPLAY_MEDIA_ACK__:{\"token\":\"kdm-1\",\"bridgeToken\":0}".to_string(),
        format!(
            "__KASUMI_DISPLAY_MEDIA_ACK__:{{\"token\":\"kdm-1\",\"bridgeToken\":{}}}",
            JS_MAX_SAFE_INTEGER + 1
        ),
        format!(
            "__KASUMI_DISPLAY_MEDIA_ACK__:{{\"token\":\"kdm-1\",\"bridgeToken\":{}}}",
            JS_MAX_SAFE_INTEGER + 2
        ),
        "__KASUMI_DISPLAY_MEDIA_ACK__:{\"token\":\"kdm-1\",\"bridgeToken\":-1}".to_string(),
        "__KASUMI_DISPLAY_MEDIA_ACK__:{\"token\":\"kdm-1\",\"bridgeToken\":\"77\"}".to_string(),
        oversized_payload,
    ] {
        assert!(
            parse_ack_message(&invalid).is_none(),
            "accepted invalid ack {invalid:?}"
        );
    }
}

/// Execute the injected renderer shim in a JavaScript runtime and verify
/// the legacy-constraint rejection, picker token resolution, audio fallback,
/// hostile page-flag preemption behavior, and JSON bridge payloads end to end.
#[test]
fn renderer_shim_executes_against_stubbed_dom() {
    const HARNESS: &str = r#"
const assert = require('assert');
const BRIDGE_TOKEN = 77;
let originalCalls = [];
let requestPayload = null;
let ackPayload = null;
const REQUEST_PREFIX = '__KASUMI_DISPLAY_MEDIA_REQUEST__:';
const ACK_PREFIX = '__KASUMI_DISPLAY_MEDIA_ACK__:';
global.window = global;
class DOMException extends Error {
  constructor(message, name) { super(message); this.name = name || 'Error'; }
}
global.DOMException = DOMException;
class MediaDevices {}
global.MediaDevices = MediaDevices;
function RTCPeerConnection() {}
RTCPeerConnection.prototype.setLocalDescription = async function (d) { return d; };
RTCPeerConnection.prototype.setRemoteDescription = async function (d) { return d; };
global.RTCPeerConnection = RTCPeerConnection;
const originalGetUserMedia = async function (constraints) {
  originalCalls.push(constraints);
  if (constraints && constraints.audio && constraints.audio.mandatory &&
      constraints.audio.mandatory.chromeMediaSource === 'desktop') {
    throw new DOMException('system audio denied', 'NotAllowedError');
  }
  return { stream: true };
};
const originalGetDisplayMedia = function () {};
const mediaDevices = {
  getUserMedia: originalGetUserMedia,
  getDisplayMedia: originalGetDisplayMedia
};
MediaDevices.prototype.getUserMedia = originalGetUserMedia;
MediaDevices.prototype.getDisplayMedia = originalGetDisplayMedia;
Object.defineProperty(global, 'navigator', { value: { mediaDevices }, configurable: true });
// A hostile page pre-seeds a non-configurable flag before the shim runs.
Object.defineProperty(global, '__kasumiBrowserShimInstalled__', {
  value: true, configurable: false, writable: false
});
console.log = (...args) => {
  const message = args.join(' ');
  if (message.startsWith(REQUEST_PREFIX)) {
    requestPayload = JSON.parse(message.slice(REQUEST_PREFIX.length));
  } else if (message.startsWith(ACK_PREFIX)) {
    ackPayload = JSON.parse(message.slice(ACK_PREFIX.length));
  }
};
__KASUMI_SHIM_SOURCE__
(async () => {
  assert.notStrictEqual(mediaDevices.getUserMedia, originalGetUserMedia,
    'shim must install even when the page pre-seeds the guard flag');
  await assert.rejects(
    mediaDevices.getUserMedia({ video: { mandatory: {
      chromeMediaSource: 'desktop', chromeMediaSourceId: 'screen:1:0'
    } } }),
    (error) => error.name === 'NotAllowedError'
  );
  assert.strictEqual(originalCalls.length, 0,
    'legacy desktop constraints must not reach the native getUserMedia');

  const normal = await mediaDevices.getUserMedia({ audio: true });
  assert.deepStrictEqual(normal, { stream: true });
  assert.strictEqual(originalCalls.length, 1);

  requestPayload = null;
  ackPayload = null;
  const videoOnly = mediaDevices.getDisplayMedia({ video: true, audio: false });
  assert.ok(requestPayload, 'getDisplayMedia must emit a picker request payload');
  assert.strictEqual(typeof requestPayload.token, 'string');
  assert.ok(requestPayload.token.length > 0, 'picker token must be non-empty');
  assert.strictEqual(requestPayload.bridgeToken, BRIDGE_TOKEN);
  window.__kasumiResolveDisplayMedia(requestPayload.token, 'screen:42:0');
  await videoOnly;
  assert.ok(ackPayload, 'resolution must emit an ack payload');
  assert.strictEqual(ackPayload.token, requestPayload.token);
  assert.strictEqual(ackPayload.deviceId, 'screen:42:0');
  assert.strictEqual(ackPayload.audioRequested, false);
  assert.strictEqual(ackPayload.bridgeToken, BRIDGE_TOKEN);
  assert.strictEqual(originalCalls.length, 2);
  let request = originalCalls[1];
  assert.strictEqual(request.audio, false);
  assert.strictEqual(request.video.mandatory.chromeMediaSource, 'desktop');
  assert.strictEqual(request.video.mandatory.chromeMediaSourceId, 'screen:42:0');

  requestPayload = null;
  ackPayload = null;
  const withAudio = mediaDevices.getDisplayMedia({ video: true, audio: true });
  assert.ok(requestPayload, 'audio fallback request must emit a request payload');
  assert.strictEqual(requestPayload.bridgeToken, BRIDGE_TOKEN);
  window.__kasumiResolveDisplayMedia(requestPayload.token, 'window:7:0');
  await withAudio;
  assert.ok(ackPayload, 'audio fallback must emit an ack payload');
  assert.strictEqual(ackPayload.token, requestPayload.token);
  assert.strictEqual(ackPayload.deviceId, 'window:7:0');
  assert.strictEqual(ackPayload.bridgeToken, BRIDGE_TOKEN);
  // capture(true) rejects on denied system audio and retries video-only.
  assert.strictEqual(originalCalls.length, 4);
  const rejectedAudio = originalCalls[2];
  const fallbackVideo = originalCalls[3];
  assert.strictEqual(rejectedAudio.audio.mandatory.chromeMediaSource, 'desktop');
  assert.strictEqual(fallbackVideo.audio, false);
  assert.strictEqual(fallbackVideo.video.mandatory.chromeMediaSourceId, 'window:7:0');

  ackPayload = null;
  window.__kasumiResolveDisplayMedia('unknown-token', 'screen:1:0');
  assert.strictEqual(ackPayload, null, 'unknown token must not emit an ack');
  assert.strictEqual(originalCalls.length, 4, 'unknown token must be ignored');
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
        "kasumi-display-shim-test-{}-{unique}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("create harness dir");
    let path = dir.join("harness.js");
    let script = HARNESS.replace("__KASUMI_SHIM_SOURCE__", &shim_script(77));
    std::fs::write(&path, script).expect("write harness");
    let output = std::process::Command::new("node")
        .arg(&path)
        .output()
        .expect("node is required to execute the display-capture shim test");
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        output.status.success(),
        "node shim harness failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
