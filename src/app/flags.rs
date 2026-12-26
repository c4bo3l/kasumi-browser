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
pub const PQC_DISABLING_TOKENS: &[&str] = &[
    "postquantum",
    "post-quantum",
    "post_quantum",
    "mlkem",
    "ml_kem",
    "kyber",
];
pub const PQC_DISABLING_SWITCHES: &[&str] = &[
    "disable-post-quantum-key-exchange",
    "disable-post-quantum",
    "ssl-version-max",
];

/// Return the offending token or switch for a candidate entered on the
/// browser command line, matching tokens as case-insensitive substrings and
/// switches as case-insensitive whole names.
pub fn pqc_disabling_match(candidate: &str) -> Option<&'static str> {
    let lower = candidate.to_ascii_lowercase();
    if let Some(token) = PQC_DISABLING_TOKENS
        .iter()
        .find(|token| lower.contains(**token))
    {
        return Some(token);
    }
    PQC_DISABLING_SWITCHES
        .iter()
        .find(|switch| lower == **switch)
        .copied()
}

/// Candidate strings inspected for one configured command-line entry. Feature
/// list switches are split so each feature name is checked independently.
fn inspected_candidates<'a>(switch: &'a str, value: &'a str) -> Vec<&'a str> {
    let switch_lower = switch.to_ascii_lowercase();
    let mut candidates = vec![switch];
    if switch_lower == "disable-features" || switch_lower == "enable-features" {
        candidates.extend(value.split(',').map(str::trim));
    } else {
        candidates.push(value);
    }
    candidates
}

/// Return every configured switch, value, or disabled feature that would
/// disable hybrid post-quantum key exchange. Empty means PQC defaults are
/// preserved on every target.
#[cfg_attr(not(test), allow(dead_code))]
pub fn pqc_disabling_entries(plain: &[&str], valued: &[(&str, &str)]) -> Vec<String> {
    let mut found = Vec::new();
    for switch in plain {
        if pqc_disabling_match(switch).is_some() {
            found.push((*switch).to_string());
        }
    }
    for (switch, value) in valued {
        let switch_lower = switch.to_ascii_lowercase();
        if pqc_disabling_match(switch).is_some() {
            found.push((*switch).to_string());
        }
        if switch_lower == "disable-features" || switch_lower == "enable-features" {
            for feature in value.split(',') {
                let feature = feature.trim();
                if pqc_disabling_match(feature).is_some() {
                    found.push(feature.to_string());
                }
            }
        } else if pqc_disabling_match(value).is_some() {
            found.push((*value).to_string());
        }
    }
    found
}

/// Accepted switches returned by [`build_browser_command_line`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BrowserCommandLine {
    /// Accepted switches without values.
    pub plain: Vec<String>,
    /// Accepted switches with values.
    pub valued: Vec<(String, String)>,
    /// Configured entries rejected by the PQC guard, formatted as the switch
    /// name or `switch=value`.
    pub rejected: Vec<String>,
}

/// Inspect every configured switch and value with the PQC guard before CEF
/// receives it. Any entry that disables hybrid post-quantum key exchange is
/// logged with `tracing::error!` and omitted from the accepted command line.
pub fn build_browser_command_line(plain: &[&str], valued: &[(&str, &str)]) -> BrowserCommandLine {
    let mut line = BrowserCommandLine::default();
    for switch in plain {
        if let Some(matched) = pqc_disabling_match(switch) {
            tracing::error!(
                switch = %switch,
                offending = %matched,
                "rejecting browser switch that disables hybrid post-quantum key exchange"
            );
            line.rejected.push((*switch).to_string());
        } else {
            line.plain.push((*switch).to_string());
        }
    }
    for (switch, value) in valued {
        let offending = inspected_candidates(switch, value)
            .into_iter()
            .find_map(|candidate| {
                pqc_disabling_match(candidate).map(|matched| (candidate, matched))
            });
        if let Some((candidate, matched)) = offending {
            tracing::error!(
                switch = %switch,
                value = %value,
                offending = %candidate,
                matched = %matched,
                "rejecting browser switch value that disables hybrid post-quantum key exchange"
            );
            line.rejected.push(format!("{switch}={value}"));
        } else {
            line.valued
                .push(((*switch).to_string(), (*value).to_string()));
        }
    }
    line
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
/// into the Chromium command line for the main browser process. Every
/// configured switch and value passes through the PQC guard first; rejected
/// entries are logged and never applied to CEF.
pub fn configure_command_line(command_line: &mut CommandLine) {
    let line = build_browser_command_line(BROWSER_SWITCHES, BROWSER_VALUE_SWITCHES);

    for switch in &line.plain {
        command_line.append_switch(Some(&CefString::from(switch.as_str())));
    }

    for (switch, value) in &line.valued {
        command_line.append_switch_with_value(
            Some(&CefString::from(switch.as_str())),
            Some(&CefString::from(value.as_str())),
        );
    }
}

#[cfg(test)]
#[path = "flags/tests.rs"]
mod tests;
