use super::{screen_device_id, window_device_id, RENDERER_SHIM};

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

/// Execute the injected renderer shim in a JavaScript runtime and verify
/// the legacy-constraint rejection, picker token resolution, audio fallback,
/// and hostile page-flag preemption behavior end to end.
#[test]
fn renderer_shim_executes_against_stubbed_dom() {
    const HARNESS: &str = r#"
const assert = require('assert');
let originalCalls = [];
let tokenLogged = null;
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
  const prefix = '__KASUMI_DISPLAY_MEDIA_REQUEST__:';
  if (message.startsWith(prefix)) tokenLogged = message.slice(prefix.length);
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

  tokenLogged = null;
  const videoOnly = mediaDevices.getDisplayMedia({ video: true, audio: false });
  assert.ok(tokenLogged, 'getDisplayMedia must emit a picker token');
  window.__kasumiResolveDisplayMedia(tokenLogged, 'screen:42:0');
  await videoOnly;
  assert.strictEqual(originalCalls.length, 2);
  let request = originalCalls[1];
  assert.strictEqual(request.audio, false);
  assert.strictEqual(request.video.mandatory.chromeMediaSource, 'desktop');
  assert.strictEqual(request.video.mandatory.chromeMediaSourceId, 'screen:42:0');

  tokenLogged = null;
  const withAudio = mediaDevices.getDisplayMedia({ video: true, audio: true });
  assert.ok(tokenLogged, 'audio fallback request must emit a token');
  window.__kasumiResolveDisplayMedia(tokenLogged, 'window:7:0');
  await withAudio;
  // capture(true) rejects on denied system audio and retries video-only.
  assert.strictEqual(originalCalls.length, 4);
  const rejectedAudio = originalCalls[2];
  const fallbackVideo = originalCalls[3];
  assert.strictEqual(rejectedAudio.audio.mandatory.chromeMediaSource, 'desktop');
  assert.strictEqual(fallbackVideo.audio, false);
  assert.strictEqual(fallbackVideo.video.mandatory.chromeMediaSourceId, 'window:7:0');

  window.__kasumiResolveDisplayMedia('unknown-token', 'screen:1:0');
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
    let script = HARNESS.replace("__KASUMI_SHIM_SOURCE__", RENDERER_SHIM);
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
