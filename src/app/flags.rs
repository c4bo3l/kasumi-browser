use cef::{CefString, CommandLine, ImplCommandLine};

/// Switches without values, kept in one place so tests can verify the exact
/// browser-process configuration.
///
/// The final three switches are unsigned-development non-Windows workarounds:
/// without entitlements the macOS GPU helper fails to launch (`error_code=1003`)
/// and the Mach service bootstrap fails. On Windows they are skipped so the GPU
/// helper stays out-of-process and does not share wgpu's process. Windows still
/// disables CEF's sandbox through `Settings.no_sandbox = 1` because no sandbox
/// bootstrap/library is staged; the absence of a `no-sandbox` CLI switch does
/// not mean the Windows sandbox is enabled.
pub const BROWSER_SWITCHES: &[&str] = &[
    // Process consolidation
    "process-per-site",
    // WebRTC display capture. This only enables getDisplayMedia; it does not
    // auto-grant camera, microphone, or desktop access.
    "enable-usermedia-screen-capturing",
    // Telemetry/background service removal
    "disable-background-networking",
    "disable-component-update",
    "disable-domain-reliability",
    "disable-sync",
    "disable-speech-api",
    "disable-breakpad",
    // Unsigned-development GPU/sandbox workarounds (macOS/Linux). On Windows,
    // running Chromium's GPU thread in-process shares the process with wgpu
    // and can break ANGLE/D3D11 compositing, leaving the child view blank.
    #[cfg(not(target_os = "windows"))]
    "disable-gpu-sandbox",
    #[cfg(not(target_os = "windows"))]
    "in-process-gpu",
    // Mirrors CEF's `no_sandbox = 1` setting on non-Windows development builds.
    // On Windows `Settings.no_sandbox = 1` already disables the sandbox.
    #[cfg(not(target_os = "windows"))]
    "no-sandbox",
];

/// Switches with values, kept in one place so tests can verify the exact
/// browser-process configuration.
pub const BROWSER_VALUE_SWITCHES: &[(&str, &str)] = &[
    ("renderer-process-limit", "6"),
    (
        "disable-features",
        "Translate,OptimizationHints,MediaRouter,CalculateNativeWinOcclusion",
    ),
    ("blink-settings", "decodedImageCacheLimitMB=32"),
];

/// CEF passes `None` or an empty string for the main browser process. Renderer,
/// GPU, and utility subprocesses re-exec the binary with a non-empty type and
/// must never receive the browser-only switches.
pub fn is_main_browser_process(process_type: Option<&str>) -> bool {
    process_type.map_or(true, str::is_empty)
}

/// Injects memory-saving, process-consolidation, and telemetry-removal switches
/// into the Chromium command line for the main browser process.
pub fn configure_command_line(command_line: &mut CommandLine) {
    for switch in BROWSER_SWITCHES {
        command_line.append_switch(Some(&CefString::from(*switch)));
    }

    for (switch, value) in BROWSER_VALUE_SWITCHES {
        command_line.append_switch_with_value(
            Some(&CefString::from(*switch)),
            Some(&CefString::from(*value)),
        );
    }
}

#[cfg(test)]
#[path = "flags/tests.rs"]
mod tests;
