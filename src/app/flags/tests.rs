use super::{
    apply_sandbox_settings, apply_windows_settings, build_browser_command_line,
    is_helper_process_args, is_main_browser_process, pqc_disabling_entries, BROWSER_SWITCHES,
    BROWSER_VALUE_SWITCHES, PQC_DISABLING_SWITCHES, PQC_DISABLING_TOKENS,
};
use std::cell::RefCell;
use std::collections::HashSet;
use std::io::Write;
use std::sync::Once;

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

fn mixed_case_variants(value: &str) -> Vec<String> {
    vec![
        value.to_string(),
        value.to_ascii_uppercase(),
        value
            .chars()
            .enumerate()
            .map(|(index, ch)| {
                if index % 2 == 0 {
                    ch.to_ascii_uppercase()
                } else {
                    ch.to_ascii_lowercase()
                }
            })
            .collect(),
    ]
}

#[test]
fn pqc_guard_covers_all_six_required_tokens_case_insensitively() {
    let required = [
        "postquantum",
        "post-quantum",
        "post_quantum",
        "mlkem",
        "ml_kem",
        "kyber",
    ];
    for token in required {
        assert!(
            PQC_DISABLING_TOKENS.contains(&token),
            "missing PQC-disabling token: {token}"
        );
    }
    assert_eq!(PQC_DISABLING_TOKENS.len(), required.len());

    for token in required {
        for variant in mixed_case_variants(token) {
            let plain_switch = format!("disable-{variant}-exchange");
            let plain_line = build_browser_command_line(&[plain_switch.as_str()], &[]);
            assert!(
                plain_line.plain.is_empty(),
                "plain token accepted: {variant}"
            );
            assert_eq!(plain_line.rejected, vec![plain_switch.clone()]);

            let value = format!("Use{variant}KeyExchange");
            let valued_line =
                build_browser_command_line(&[], &[("some-feature-switch", value.as_str())]);
            assert!(
                valued_line.valued.is_empty(),
                "value token accepted: {variant}"
            );
            assert_eq!(
                valued_line.rejected,
                vec![format!("some-feature-switch={value}")]
            );

            let features = format!("Translate,{variant}Feature");
            let feature_line =
                build_browser_command_line(&[], &[("disable-features", features.as_str())]);
            assert!(
                feature_line.valued.is_empty(),
                "feature token accepted: {variant}"
            );
            assert_eq!(
                feature_line.rejected,
                vec![format!("disable-features={features}")]
            );

            let enable_line =
                build_browser_command_line(&[], &[("enable-features", variant.as_str())]);
            assert!(
                enable_line.valued.is_empty(),
                "enable feature accepted: {variant}"
            );
            assert_eq!(
                enable_line.rejected,
                vec![format!("enable-features={variant}")]
            );
        }
    }
}

#[test]
fn pqc_guard_rejects_disabling_switch_names_case_insensitively() {
    for required in [
        "ssl-version-max",
        "disable-post-quantum-key-exchange",
        "disable-post-quantum",
    ] {
        assert!(
            PQC_DISABLING_SWITCHES.contains(&required),
            "missing PQC-disabling switch: {required}"
        );
    }

    for switch in PQC_DISABLING_SWITCHES {
        for variant in mixed_case_variants(switch) {
            let plain_line = build_browser_command_line(&[variant.as_str()], &[]);
            assert!(
                plain_line.plain.is_empty(),
                "plain switch accepted: {variant}"
            );
            assert_eq!(plain_line.rejected, vec![variant.clone()]);

            let valued_line = build_browser_command_line(&[], &[(variant.as_str(), "tls1.2")]);
            assert!(
                valued_line.valued.is_empty(),
                "valued switch accepted: {variant}"
            );
            assert_eq!(valued_line.rejected, vec![format!("{variant}=tls1.2")]);

            assert_eq!(
                pqc_disabling_entries(&[variant.as_str()], &[]),
                vec![variant.clone()]
            );
            assert_eq!(
                pqc_disabling_entries(&[], &[(variant.as_str(), "tls1.2")]),
                vec![variant.clone()]
            );
        }
    }
}

#[test]
fn shipped_command_line_construction_accepts_every_configured_entry() {
    let line = build_browser_command_line(BROWSER_SWITCHES, BROWSER_VALUE_SWITCHES);
    assert!(
        line.rejected.is_empty(),
        "shipped entries rejected by PQC guard: {:?}",
        line.rejected
    );
    for switch in BROWSER_SWITCHES {
        assert!(
            line.plain.contains(&(*switch).to_string()),
            "shipped switch missing from constructed command line: {switch}"
        );
    }
    for (switch, value) in BROWSER_VALUE_SWITCHES {
        assert!(
            line.valued
                .contains(&((*switch).to_string(), (*value).to_string())),
            "shipped valued switch missing from constructed command line: {switch}={value}"
        );
    }
    let accepted_plain: Vec<&str> = line.plain.iter().map(String::as_str).collect();
    let accepted_valued: Vec<(&str, &str)> = line
        .valued
        .iter()
        .map(|(switch, value)| (switch.as_str(), value.as_str()))
        .collect();
    assert!(
        pqc_disabling_entries(&accepted_plain, &accepted_valued).is_empty(),
        "constructed shipped command line must not contain a PQC-disabling entry"
    );
}

#[test]
fn command_line_construction_rejects_disabling_entries_and_keeps_safe_siblings() {
    let line = build_browser_command_line(
        &[
            "process-per-site",
            "disable-post-quantum",
            "disable-background-networking",
        ],
        &[
            ("renderer-process-limit", "6"),
            ("ssl-version-max", "tls1.2"),
            ("disable-features", "Translate,PostQuantumKyber,MediaRouter"),
            ("enable-features", "UseMLKEM"),
            ("blink-settings", "decodedImageCacheLimitMB=32"),
        ],
    );

    assert_eq!(
        line.plain,
        vec![
            "process-per-site".to_string(),
            "disable-background-networking".to_string()
        ]
    );
    assert_eq!(
        line.valued,
        vec![
            ("renderer-process-limit".to_string(), "6".to_string()),
            (
                "blink-settings".to_string(),
                "decodedImageCacheLimitMB=32".to_string()
            ),
        ]
    );
    assert_eq!(
        line.rejected,
        vec![
            "disable-post-quantum".to_string(),
            "ssl-version-max=tls1.2".to_string(),
            "disable-features=Translate,PostQuantumKyber,MediaRouter".to_string(),
            "enable-features=UseMLKEM".to_string(),
        ]
    );
}

thread_local! {
    static CAPTURED_ERRORS: RefCell<Option<Vec<u8>>> = const { RefCell::new(None) };
}

struct ThreadLocalErrorWriter;

impl Write for ThreadLocalErrorWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        CAPTURED_ERRORS.with(|slot| {
            if let Some(buffer) = slot.borrow_mut().as_mut() {
                buffer.extend_from_slice(buf);
            }
        });
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for ThreadLocalErrorWriter {
    type Writer = ThreadLocalErrorWriter;

    fn make_writer(&'a self) -> Self::Writer {
        ThreadLocalErrorWriter
    }
}

fn install_global_error_capture() {
    static INSTALL: Once = Once::new();
    INSTALL.call_once(|| {
        let subscriber = tracing_subscriber::fmt()
            .with_writer(ThreadLocalErrorWriter)
            .with_ansi(false)
            .with_max_level(tracing::Level::ERROR)
            .finish();
        let _ = tracing::subscriber::set_global_default(subscriber);
    });
}

#[test]
fn command_line_construction_logs_an_error_for_rejected_entries() {
    // Install one global error-capturing subscriber so tracing's callsite
    // interest cache is not raced by parallel tests sharing this call site;
    // only the current thread's buffer receives events.
    install_global_error_capture();
    CAPTURED_ERRORS.with(|slot| *slot.borrow_mut() = Some(Vec::new()));

    let line = build_browser_command_line(
        &["process-per-site"],
        &[
            ("ssl-version-max", "tls1.2"),
            ("disable-features", "StopMLKEM"),
        ],
    );

    assert_eq!(line.plain, vec!["process-per-site".to_string()]);
    assert!(line.valued.is_empty());
    assert_eq!(line.rejected.len(), 2);

    let output = CAPTURED_ERRORS
        .with(|slot| slot.borrow_mut().take())
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .unwrap_or_default();
    assert!(
        output.contains("ERROR"),
        "missing error level in log: {output}"
    );
    assert!(
        output.contains("ssl-version-max"),
        "missing switch in log: {output}"
    );
    assert!(output.contains("tls1.2"), "missing value in log: {output}");
    assert!(
        output.contains("StopMLKEM"),
        "missing feature in log: {output}"
    );
    assert!(
        output.contains("disables hybrid post-quantum key exchange"),
        "missing rejection reason in log: {output}"
    );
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
