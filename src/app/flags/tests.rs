use super::{
    apply_sandbox_settings, apply_windows_settings, is_helper_process_args,
    is_main_browser_process, pqc_disabling_entries, BROWSER_SWITCHES, BROWSER_VALUE_SWITCHES,
};
use std::collections::HashSet;

const FORBIDDEN_SANDBOX_SWITCHES: &[&str] =
    &["no-sandbox", "disable-gpu-sandbox", "in-process-gpu"];

#[test]
fn only_main_browser_process_gets_switches() {
    assert!(is_main_browser_process(None));
    assert!(is_main_browser_process(Some("")));
    assert!(!is_main_browser_process(Some("renderer")));
    assert!(!is_main_browser_process(Some("gpu-process")));
    assert!(!is_main_browser_process(Some("utility")));
    assert!(!is_main_browser_process(Some(" ")));
}

#[test]
fn helper_process_args_require_a_non_empty_type_value() {
    assert!(!is_helper_process_args(Vec::<String>::new()));
    assert!(!is_helper_process_args(["--type"]));
    assert!(!is_helper_process_args(["--type="]));
    assert!(!is_helper_process_args(["--typerenderer"]));
    assert!(!is_helper_process_args(["--type-=renderer"]));
    assert!(!is_helper_process_args(["--type", "renderer"]));
    assert!(!is_helper_process_args(["--remote-debugging-port=0"]));
    assert!(is_helper_process_args(["--type=renderer"]));
    assert!(is_helper_process_args(["--type=gpu-process"]));
    assert!(is_helper_process_args(["--type=utility"]));
    assert!(is_helper_process_args([
        "kasumi-browser",
        "--type=renderer",
        "--lang=en-US"
    ]));
    assert!(is_helper_process_args(["--foo", "--type=utility", "--bar"]));
}

#[test]
fn browser_switches_cover_process_consolidation_and_telemetry() {
    for expected in [
        "process-per-site",
        "enable-usermedia-screen-capturing",
        "disable-background-networking",
        "disable-component-update",
        "disable-domain-reliability",
        "disable-sync",
        "disable-speech-api",
        "disable-breakpad",
    ] {
        assert!(
            BROWSER_SWITCHES.contains(&expected),
            "missing switch: {expected}"
        );
    }
}

#[test]
fn sandbox_disabling_switches_are_absent_on_every_target() {
    for forbidden in FORBIDDEN_SANDBOX_SWITCHES {
        assert!(
            !BROWSER_SWITCHES.contains(forbidden),
            "forbidden sandbox-disabling switch present: {forbidden}"
        );
        assert!(
            !BROWSER_VALUE_SWITCHES
                .iter()
                .any(|(switch, _)| switch == forbidden),
            "forbidden sandbox-disabling value switch present: {forbidden}"
        );
    }
}

#[test]
fn sandbox_settings_keep_no_sandbox_zero() {
    let mut settings = cef::Settings::default();
    settings.no_sandbox = 1;
    apply_sandbox_settings(&mut settings);
    assert_eq!(settings.no_sandbox, 0);

    let mut default_settings = cef::Settings::default();
    apply_sandbox_settings(&mut default_settings);
    assert_eq!(default_settings.no_sandbox, 0);
}

#[test]
fn windows_settings_clear_subprocess_path_and_keep_multithreaded_message_loop() {
    let mut settings = cef::Settings::default();
    settings.no_sandbox = 1;
    // Use a borrowed CEF string so this settings-only test never calls into
    // the unloaded libcef string helpers.
    let mut wide: [u16; 4] = [b'C' as u16, b':' as u16, b'\\' as u16, b'x' as u16];
    let borrowed = cef::sys::_cef_string_utf16_t {
        str_: wide.as_mut_ptr(),
        length: wide.len(),
        dtor: None,
    };
    settings.browser_subprocess_path = cef::CefString::from(borrowed);
    assert!(settings.browser_subprocess_path.as_slice().is_some());
    settings.external_message_pump = 1;
    settings.multi_threaded_message_loop = 0;

    apply_sandbox_settings(&mut settings);
    apply_windows_settings(&mut settings);

    assert_eq!(settings.no_sandbox, 0);
    assert_eq!(settings.external_message_pump, 0);
    assert_eq!(settings.multi_threaded_message_loop, 1);
    assert!(
        settings.browser_subprocess_path.as_slice().is_none(),
        "Windows sandboxed bootstrap must not set browser_subprocess_path"
    );

    let mut default_settings = cef::Settings::default();
    apply_windows_settings(&mut default_settings);
    assert_eq!(default_settings.external_message_pump, 0);
    assert_eq!(default_settings.multi_threaded_message_loop, 1);
    assert!(default_settings
        .browser_subprocess_path
        .as_slice()
        .is_none());
}

#[test]
fn browser_value_switches_match_the_spec() {
    let values: std::collections::HashMap<&str, &str> =
        BROWSER_VALUE_SWITCHES.iter().copied().collect();
    assert_eq!(values.get("renderer-process-limit"), Some(&"6"));
    assert_eq!(
        values.get("blink-settings"),
        Some(&"decodedImageCacheLimitMB=32")
    );
    let disabled_features = values.get("disable-features").copied().unwrap_or_default();
    for feature in [
        "Translate",
        "OptimizationHints",
        "MediaRouter",
        "CalculateNativeWinOcclusion",
    ] {
        assert!(
            disabled_features.contains(feature),
            "missing disabled feature: {feature}"
        );
    }
}

#[test]
fn pqc_disabling_switches_and_features_are_absent_on_every_target() {
    assert!(
        pqc_disabling_entries(BROWSER_SWITCHES, BROWSER_VALUE_SWITCHES).is_empty(),
        "shipped launch switches must not disable hybrid post-quantum key exchange"
    );
}

#[test]
fn pqc_guard_rejects_disabling_switches_values_and_features() {
    assert_eq!(
        pqc_disabling_entries(
            &["disable-post-quantum-key-exchange"],
            &[("ssl-version-max", "tls1.2")]
        ),
        vec![
            "disable-post-quantum-key-exchange".to_string(),
            "ssl-version-max".to_string()
        ]
    );
    assert_eq!(
        pqc_disabling_entries(
            &[],
            &[
                ("disable-features", "Translate,PostQuantumKyber,MLKEM"),
                ("enable-features", "UseMLKEM"),
            ]
        )
        .len(),
        3
    );
    assert!(pqc_disabling_entries(
        &["process-per-site"],
        &[("disable-features", "Translate,OptimizationHints")]
    )
    .is_empty());
}

#[test]
fn switch_lists_have_no_duplicates() {
    let plain: HashSet<_> = BROWSER_SWITCHES.iter().collect();
    assert_eq!(plain.len(), BROWSER_SWITCHES.len());

    let valued: HashSet<_> = BROWSER_VALUE_SWITCHES
        .iter()
        .map(|(switch, _)| *switch)
        .collect();
    assert_eq!(valued.len(), BROWSER_VALUE_SWITCHES.len());

    for switch in &valued {
        assert!(
            !plain.contains(switch),
            "switch appears with and without a value: {switch}"
        );
    }
}
