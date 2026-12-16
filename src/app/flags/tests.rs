use super::{is_main_browser_process, BROWSER_SWITCHES, BROWSER_VALUE_SWITCHES};
use std::collections::HashSet;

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

#[test]
fn gpu_workaround_switches_follow_the_build_target() {
    // Only assert the actual switch list; Windows sandbox state is set by
    // CEF's `Settings.no_sandbox = 1` independently of these CLI switches.
    #[cfg(target_os = "windows")]
    {
        assert!(!BROWSER_SWITCHES.contains(&"in-process-gpu"));
        assert!(!BROWSER_SWITCHES.contains(&"disable-gpu-sandbox"));
        assert!(!BROWSER_SWITCHES.contains(&"no-sandbox"));
    }
    #[cfg(not(target_os = "windows"))]
    {
        assert!(BROWSER_SWITCHES.contains(&"in-process-gpu"));
        assert!(BROWSER_SWITCHES.contains(&"disable-gpu-sandbox"));
        assert!(BROWSER_SWITCHES.contains(&"no-sandbox"));
    }
}
