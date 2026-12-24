use cef::{CefString, CommandLine, ImplCommandLine, Settings};

/// Switches without values, kept in one place so tests can verify the exact
/// browser-process configuration.
///
/// The CEF sandbox stays enabled on every target. Sandbox-disabling switches
/// (`no-sandbox`, `disable-gpu-sandbox`, `in-process-gpu`) are forbidden and
/// must never be reintroduced; `apply_sandbox_settings` keeps
/// `Settings.no_sandbox = 0` as well.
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

/// Tokens and switches that would disable Chromium's hybrid post-quantum TLS
/// key exchange (X25519MLKEM768). Kasumi must never ship any of them.
#[cfg_attr(not(test), allow(dead_code))]
pub const PQC_DISABLING_TOKENS: &[&str] = &["postquantum", "post-quantum", "mlkem", "kyber"];
#[cfg_attr(not(test), allow(dead_code))]
pub const PQC_DISABLING_SWITCHES: &[&str] = &[
    "disable-post-quantum-key-exchange",
    "disable-post-quantum",
    "ssl-version-max",
];

/// Return every configured switch, value, or disabled feature that would
/// disable hybrid post-quantum key exchange. Empty means PQC defaults are
/// preserved on every target.
#[cfg_attr(not(test), allow(dead_code))]
pub fn pqc_disabling_entries(plain: &[&str], valued: &[(&str, &str)]) -> Vec<String> {
    let mut found = Vec::new();
    let mut inspect = |candidate: &str| {
        let lower = candidate.to_ascii_lowercase();
        if PQC_DISABLING_TOKENS
            .iter()
            .any(|token| lower.contains(token))
            || PQC_DISABLING_SWITCHES.iter().any(|switch| lower == *switch)
        {
            found.push(candidate.to_string());
        }
    };
    for switch in plain {
        inspect(switch);
    }
    for (switch, value) in valued {
        inspect(switch);
        if *switch == "disable-features" || *switch == "enable-features" {
            for feature in value.split(',') {
                inspect(feature.trim());
            }
        } else {
            inspect(value);
        }
    }
    found
}

/// CEF passes `None` or an empty string for the main browser process. Renderer,
/// GPU, and utility subprocesses re-exec the binary with a non-empty type and
/// must never receive the browser-only switches.
pub fn is_main_browser_process(process_type: Option<&str>) -> bool {
    process_type.map_or(true, str::is_empty)
}

/// Returns true when the process arguments identify a CEF/Chromium helper
/// subprocess: a `--type=<value>` switch with a non-empty value. The macOS
/// entry point uses this before loading CEF so helpers can initialize
/// `libcef_sandbox.dylib` first while the main process stays framework-first.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn is_helper_process_args<I, S>(args: I) -> bool
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    args.into_iter().any(|arg| {
        arg.as_ref()
            .strip_prefix("--type=")
            .map_or(false, |value| !value.is_empty())
    })
}

/// Enforce the sandbox-on setting on every platform. Kept as a helper so unit
/// tests can assert the sandbox field without initializing CEF.
pub fn apply_sandbox_settings(settings: &mut Settings) {
    settings.no_sandbox = 0;
}

/// Apply Windows-specific CEF settings.
///
/// Windows keeps CEF's multi-threaded message loop because pumping from winit
/// re-enters Win32 dispatch and stalls browser creation. The sandboxed
/// bootstrap launches helpers through `kasumi-browser.exe` (the CEF bootstrap
/// loading `kasumi-browser.dll`), so `browser_subprocess_path` must stay unset.
/// Kept as a helper so unit tests can assert these settings without
/// initializing CEF.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub fn apply_windows_settings(settings: &mut Settings) {
    settings.external_message_pump = 0;
    settings.multi_threaded_message_loop = 1;
    settings.browser_subprocess_path = CefString::default();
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
