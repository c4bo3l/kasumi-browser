use super::{
    apply_sandbox_settings, is_helper_process_args, is_main_browser_process, BROWSER_SWITCHES,
    BROWSER_VALUE_SWITCHES,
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
