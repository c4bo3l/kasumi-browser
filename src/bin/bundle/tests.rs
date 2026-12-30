#[cfg(target_os = "macos")]
use super::{add_capture_usage_keys, insert_plist_string_key, xml_escape};
use super::{
    bundle_version, codesign_sign_args, codesign_verify_args, copy_optional_filter_assets,
    framework_library_macho_files, sha256_hex, signing_plan, verification_targets,
    verify_framework_manifest, HelperRole, SignTargetKind,
};
use std::path::Path;

const PACKAGE_VERSION: &str = env!("CARGO_PKG_VERSION");

fn repo_file(relative: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(relative);
    std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("could not read {}: {error}", path.display()))
}

#[test]
fn bundle_version_is_derived_from_cargo_package_version() {
    let version = bundle_version().expect("valid package version");
    assert_eq!(version.to_string(), PACKAGE_VERSION);
}

#[test]
fn clean_scripts_remove_runtime_and_legacy_cef_caches() {
    let makefile = repo_file("Makefile");
    assert!(makefile.contains("rm -rf target/cache target/cef_cache"));
    let dev_sh = repo_file("scripts/dev.sh");
    assert!(dev_sh.contains("rm -rf target/cache target/cef_cache"));
    let dev_bat = repo_file("scripts/dev.bat");
    assert!(dev_bat.contains("if exist target\\cache rmdir /s /q target\\cache"));
    assert!(dev_bat.contains("if exist target\\cef_cache rmdir /s /q target\\cef_cache"));
}

#[test]
fn installer_script_has_required_safety_guards() {
    let installer = repo_file("installer/kasumi-browser.nsi");
    assert!(installer.contains("Unicode True"));
    assert!(installer.contains("SetRegView 64"));
    assert!(installer.contains("SetShellVarContext all"));
    assert!(installer.contains("CheckKasumiNotRunning"));
    assert!(installer.contains("IfErrors"));
    assert!(installer.contains(
        "WriteRegStr HKLM \"${UNINSTALLKEY}\" \"UninstallString\" '\"$INSTDIR\\Uninstall.exe\"'"
    ));
    assert!(installer.contains("MessageBox MB_YESNO"));
    assert!(installer.contains("Call un.RemoveTreeSafe"));
    assert!(!installer.contains("RMDir /r \"$UserDataDir\""));
    assert!(installer.contains("ReparsePoint"));
    assert!(installer.contains("InitPluginsDir"));
    assert!(installer.contains("WriteRemoveTreeScript"));
    assert!(installer.contains("SetOutPath \"$PLUGINSDIR\""));
    assert!(installer.contains("WindowsPowerShell\\v1.0\\powershell.exe"));
    assert!(installer.contains("-File \"${REMOVE_TREE_SCRIPT}\""));
    assert!(installer.contains("Start-Sleep -Milliseconds 400"));
    assert!(installer.contains("exit 4"));
    assert!(installer.contains("exit 5"));
    assert!(!installer.contains("-Command \"try {"));

    // Every install phase checks errors and routes through the rollback
    // handler; ordering keeps registration/uninstaller behind file copy.
    for label in [
        "IfErrors 0 install_files_ok",
        "IfErrors 0 install_uninstaller_ok",
        "IfErrors 0 install_shortcuts_ok",
        "IfErrors 0 install_registry_ok",
        "Goto install_abort",
        "install_abort:",
    ] {
        assert!(installer.contains(label), "missing installer guard {label}");
    }
    let file_pos = installer
        .find("File /r \"${STAGING_DIR}\\*.*\"")
        .expect("staging copy");
    let uninstaller_pos = installer
        .find("WriteUninstaller \"$INSTDIR\\Uninstall.exe\"")
        .expect("uninstaller write");
    let shortcut_pos = installer
        .find("CreateShortcut \"$SMPROGRAMS\\Kasumi Browser\\Kasumi Browser.lnk\"")
        .expect("shortcut creation");
    let registry_pos = installer
        .find("WriteRegStr HKLM \"${APPREGKEY}\" \"Install_Dir\"")
        .expect("registry write");
    assert!(file_pos < uninstaller_pos);
    assert!(uninstaller_pos < shortcut_pos);
    assert!(shortcut_pos < registry_pos);

    // Upgrade detection prevents rollback from deleting the previous
    // installation's shortcuts/uninstaller/registration.
    assert!(installer.contains("StrCpy $PreExistingInstall \"0\""));
    assert!(installer.contains("StrCmp $PreExistingInstall \"1\" install_cleanup_done"));
    assert!(installer.contains("StrCpy $InstallDirCreated \"1\""));
    assert!(installer.contains("Call RemoveTreeSafe"));
    assert!(!installer.contains("RMDir /r \"$INSTDIR\""));
    // Uninstall keeps shortcuts/registry when program files cannot be safely
    // removed, and both trees go through the reparse-point-refusing helper.
    let uninstall_start = installer
        .find("Section \"Uninstall\"")
        .expect("uninstall section");
    let uninstall = &installer[uninstall_start..];
    assert!(uninstall.contains("Call un.RemoveTreeSafe"));
    assert!(uninstall.contains("StrCmp $0 \"0\" un_files_removed"));
    assert!(uninstall.contains("Abort"));
}

fn cargo_toml_package_version(cargo_toml: &str) -> String {
    let mut in_package = false;
    for line in cargo_toml.lines() {
        let trimmed = line.trim();
        if trimmed == "[package]" {
            in_package = true;
            continue;
        }
        if trimmed.starts_with('[') {
            in_package = false;
            continue;
        }
        if in_package {
            if let Some(rest) = trimmed.strip_prefix("version = \"") {
                if let Some(version) = rest.strip_suffix('"') {
                    return version.to_string();
                }
            }
        }
    }
    panic!("Cargo.toml is missing a [package] version");
}

#[test]
fn documented_and_installer_versions_match_cargo_toml() {
    let cargo_toml = repo_file("Cargo.toml");
    // Read the version from Cargo.toml at test time so documentation checks
    // follow a version bump even if the test binary predates a concurrent edit.
    let version = cargo_toml_package_version(&cargo_toml);
    assert!(cargo_toml.contains(&format!("version = \"{version}\"")));

    let agents = repo_file("AGENTS.md");
    assert!(agents.contains(&format!("version = \"{version}\"")));

    let readme = repo_file("README.md");
    assert!(readme.contains(&format!("Current version: **{version}**")));

    let release_notes = repo_file("RELEASE_NOTES.md");
    let latest_heading = release_notes
        .lines()
        .find(|line| line.starts_with("## v"))
        .unwrap_or_default();
    assert!(
        latest_heading.starts_with(&format!("## v{version}")),
        "latest release-notes heading was {latest_heading:?}, expected v{version}"
    );

    let installer = repo_file("installer/kasumi-browser.nsi");
    assert!(
        installer.contains(&format!("!define APPVERSION \"{version}\"")),
        "NSIS default version must match Cargo.toml"
    );
}

#[test]
fn windows_staging_script_stages_bootstrap_beside_client_dll_and_fails_closed() {
    let script = repo_file("scripts/stage-windows.sh");
    assert!(script.contains("bootstrap.exe"));
    assert!(script.contains("kasumi-browser.exe"));
    assert!(script.contains("kasumi-browser.dll"));
    assert!(script.contains("libcef.dll"));
    assert!(script.contains("chrome_elf.dll"));
    assert!(script.contains("locales"));
    assert!(script.contains("assets/icons/windows/kasumi-browser.ico"));
    assert!(script.contains("assets/filters"));
    assert!(script.contains("embed-windows-icon.py"));
    assert!(script.contains("--target \"$STAGING_DIR/kasumi-browser.exe\" --icon \"$ICON\""));
    assert!(script.contains("Python 3 is required to embed the Windows application icon"));

    // The build-matching release bootstrap is copied as kasumi-browser.exe,
    // never selected from a separate CEF version directory, and the client DLL
    // must exist in both the release input and the staged result.
    assert!(script.contains("BOOTSTRAP=\"$RELEASE_DIR/bootstrap.exe\""));
    assert!(script.contains("missing CEF bootstrap executable"));
    assert!(!script.contains("resolve_cef_dir"));
    assert!(!script.contains("CEF_DIR"));
    assert!(!script.contains("CEF_PATH"));
    assert!(script.contains("cp \"$BOOTSTRAP\" \"$STAGING_DIR/kasumi-browser.exe\""));
    assert!(script.contains("cp \"$CLIENT_DLL\" \"$STAGING_DIR/kasumi-browser.dll\""));
    assert!(script.contains("CLIENT_DLL=\"$RELEASE_DIR/kasumi-browser.dll\""));
    assert!(script.contains("missing Windows client DLL"));
    assert!(script.contains("staging is missing $required in $STAGING_DIR"));
    assert!(script.contains(
        "for required in kasumi-browser.exe kasumi-browser.dll libcef.dll chrome_elf.dll; do"
    ));
    assert!(script.contains("--platform windows-x86_64 --root \"$STAGING_DIR\" --staging"));
    assert!(script.contains("LOCALE_LIST"));
    assert!(script.contains("could not enumerate CEF locales directory"));

    // CEF's bootstrap carries an embedded manifest; no external manifest is
    // copied or required.
    assert!(!script.contains(".exe.manifest"));

    let patcher = repo_file("scripts/embed-windows-icon.py");
    assert!(patcher.contains("BOOTSTRAP_ICON_GROUP_ID = 32512"));
    assert!(patcher.contains("RT_ICON = 3"));
    assert!(patcher.contains("RT_GROUP_ICON = 14"));
    assert!(patcher.contains("DEFAULT_MAX_ICON_SIZE = 48"));
    assert!(patcher.contains("def decode_png_rgba"));
    assert!(patcher.contains("def rgba_to_icon_dib"));
    assert!(patcher.contains("def replace_bootstrap_icon"));
}

#[test]
fn windows_build_and_ci_wire_lib_tests_and_sandbox_staging() {
    let makefile = repo_file("Makefile");
    assert!(makefile.contains("cargo check --lib"));
    assert!(makefile.contains("cargo test --lib"));
    assert!(makefile.contains("cp \"$(WINDOWS_PROFILE_DIR)/kasumi_browser_client.dll\" \"$(WINDOWS_PROFILE_DIR)/kasumi-browser.dll\""));
    assert!(makefile.contains("WINDOWS_PROFILE ?= release"));
    assert!(makefile.contains("ifneq ($(filter 1 true yes,$(DEBUG)),)"));
    assert!(makefile.contains("WINDOWS_STAGING_DIR ?="));
    assert!(makefile.contains("WINDOWS_INSTALLER_VERSION = $(VERSION)"));
    assert!(makefile.contains("-DAPPVERSION=\"$(WINDOWS_INSTALLER_VERSION)\""));
    assert!(makefile.contains("build-windows-debug-installer:"));
    assert!(makefile.contains("bash scripts/stage-windows.sh"));
    assert!(makefile.contains("$(WINDOWS_STAGING_DIR)/kasumi-browser.exe"));
    assert!(makefile.contains("$(WINDOWS_STAGING_DIR)/kasumi-browser.dll"));

    let ci = repo_file(".github/workflows/pr.yml");
    assert!(ci.contains("cargo test --all-targets"));
    assert!(!ci.contains("cargo check"));
    assert!(!ci.contains("windows-installer:"));
    assert!(ci.contains("cargo test --release --all-targets --target x86_64-pc-windows-msvc"));
    assert!(ci.contains("cargo build --release --target x86_64-pc-windows-msvc"));
    assert!(ci.contains("RUSTFLAGS: \"-C target-feature=+crt-static\""));
    assert!(ci.contains(
        "cp \"$release_dir/kasumi_browser_client.dll\" \"$release_dir/kasumi-browser.dll\""
    ));
    assert!(ci.contains("bash scripts/stage-windows.sh"));
    assert!(ci.contains("\"$staging_dir/kasumi-browser.exe\""));
    assert!(ci.contains("\"$staging_dir/kasumi-browser.dll\""));
    assert!(ci.contains("RunWinMain"));
    assert!(ci.contains("test_verify_cef_runtime.py"));
    assert!(ci.contains("\"$staging_dir/kasumi-browser.dll\"") && ci.contains("VCRUNTIME"));
    assert!(!ci.contains("VCRUNTIME\" \"$release_dir/kasumi-browser.exe\""));
}

#[test]
fn installer_payload_recursively_includes_staged_bootstrap_and_dll() {
    let installer = repo_file("installer/kasumi-browser.nsi");
    assert!(installer.contains("File /r \"${STAGING_DIR}\\*.*\""));
    assert!(installer.contains("!define APPEXE \"kasumi-browser.exe\""));
    assert!(installer.contains("assets\\icons\\windows\\kasumi-browser.ico"));
    assert!(!installer.contains("CreateShortcut \"$SMPROGRAMS\\Kasumi Browser\\Kasumi Browser.lnk\" \"$INSTDIR\\${APPEXE}\" \"\" \"$INSTDIR\\${APPEXE}\""));
    // The installer copies the staging directory unchanged; it does not
    // rebuild or omit the sandbox client DLL and does not require an external
    // bootstrap manifest.
    assert!(!installer.contains("kasumi-browser.dll"));
    assert!(!installer.contains(".exe.manifest"));

    let dev_bat = repo_file("scripts/dev.bat");
    assert!(dev_bat.contains("cargo build %CARGO_PROFILE% --lib"));
    assert!(dev_bat.contains("bootstrap.exe"));
    assert!(dev_bat.contains("kasumi_browser_client.dll"));
    assert!(dev_bat.contains("kasumi-browser.dll"));
    assert!(dev_bat.contains("embed-windows-icon.py"));
    assert!(dev_bat.contains("\"%TARGET_DIR%\\kasumi-browser.exe\""));
    assert!(!dev_bat.contains("cargo run --bin kasumi-browser"));
    assert!(!dev_bat.contains("cargo run --release --bin kasumi-browser"));
}

#[cfg(target_os = "macos")]
#[test]
fn adds_screen_and_audio_capture_keys_for_helpers() {
    let plist = "<dict>\n\t<key>NSCameraUsageDescription</key>\n\t<string>Camera</string>\n</dict>";
    let updated = add_capture_usage_keys(plist);
    assert!(updated.contains("<key>NSScreenCaptureUsageDescription</key>"));
    assert!(updated.contains("<key>NSAudioCaptureUsageDescription</key>"));
    assert!(updated.contains("<key>NSCameraUsageDescription</key>"));
}

#[cfg(target_os = "macos")]
#[test]
fn adds_missing_usage_description_before_the_plist_dictionary_closes() {
    let plist = "<?xml version=\"1.0\"?>\n<plist><dict>\n\t<key>CFBundleName</key>\n\t<string>KasumiBrowser</string>\n</dict></plist>\n";
    let updated =
        insert_plist_string_key(plist, "NSScreenCaptureUsageDescription", "Share a screen");
    assert!(updated.contains(
        "\t<key>NSScreenCaptureUsageDescription</key>\n\t<string>Share a screen</string>\n</dict>"
    ));
    assert!(updated.ends_with("</dict></plist>\n"));
}

#[cfg(target_os = "macos")]
#[test]
fn existing_usage_description_is_not_duplicated() {
    let plist = "<dict>\n\t<key>NSScreenCaptureUsageDescription</key>\n\t<string>Original</string>\n</dict>";
    assert_eq!(
        insert_plist_string_key(plist, "NSScreenCaptureUsageDescription", "Replacement"),
        plist
    );
}

#[cfg(target_os = "macos")]
#[test]
fn usage_descriptions_are_xml_escaped() {
    assert_eq!(xml_escape("A & B < C"), "A &amp; B &lt; C");
}

#[test]
fn optional_filter_assets_copy_into_executable_directory_when_present() {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let root = std::env::temp_dir().join(format!(
        "kasumi-bundle-filters-test-{}-{unique}",
        std::process::id()
    ));
    let manifest = root.join("repo");
    let executable = root.join("bundle/Contents/MacOS");
    assert!(
        !copy_optional_filter_assets(&manifest, &executable).expect("missing filters are optional")
    );
    let filters = manifest.join("assets/filters");
    std::fs::create_dir_all(&filters).expect("seed filters dir");
    std::fs::write(filters.join("easylist.txt"), "||ads.example^\n").expect("seed easylist");
    std::fs::write(filters.join("notes.md"), "ignore").expect("seed non-filter");
    assert!(copy_optional_filter_assets(&manifest, &executable).expect("filter copy succeeds"));
    assert_eq!(
        std::fs::read_to_string(executable.join("assets/filters/easylist.txt"))
            .expect("copied easylist"),
        "||ads.example^\n"
    );
    assert!(!executable.join("assets/filters/notes.md").exists());
    let _ = std::fs::remove_dir_all(&root);
}

fn signing_fixture(name: &str) -> std::path::PathBuf {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    std::env::temp_dir().join(format!(
        "kasumi-bundle-signing-{name}-{}-{unique}",
        std::process::id()
    ))
}

fn seed_signing_bundle(root: &Path, helper_suffixes: &[&str]) -> std::path::PathBuf {
    let bundle = root.join("kasumi-browser.app");
    let frameworks = bundle.join("Contents/Frameworks");
    let framework = frameworks.join("Chromium Embedded Framework.framework");
    let libraries = framework.join("Libraries");
    std::fs::create_dir_all(&libraries).expect("seed framework libraries");
    std::fs::write(
        framework.join("Chromium Embedded Framework"),
        b"\xcf\xfa\xed\xfe fixture",
    )
    .expect("seed framework binary");
    let macho = [0xcf, 0xfa, 0xed, 0xfe, 0, 0, 0, 0];
    for name in [
        "libcef_sandbox.dylib",
        "libvk_swiftshader.dylib",
        "libvulkan.dylib",
    ] {
        std::fs::write(libraries.join(name), macho).expect("seed framework mach-o");
    }
    std::fs::write(
        libraries.join("vk_swiftshader_icd.json"),
        b"{\"file_format_version\":\"1.0.0\"}\n",
    )
    .expect("seed icd json");
    for suffix in helper_suffixes {
        let helper = frameworks.join(format!("kasumi-browser {suffix}.app/Contents/MacOS"));
        std::fs::create_dir_all(helper).expect("seed helper app");
    }
    bundle
}

const ALL_HELPER_SUFFIXES: &[&str] = &[
    "Helper (GPU)",
    "Helper (Renderer)",
    "Helper (Plugin)",
    "Helper (Alerts)",
    "Helper",
];

#[test]
fn signing_plan_is_inside_out_with_role_entitlements() {
    let root = signing_fixture("plan");
    let bundle = seed_signing_bundle(&root, ALL_HELPER_SUFFIXES);
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let plan = signing_plan(&bundle, manifest).expect("valid signing plan");

    // 3 framework Mach-O libraries + framework bundle + 5 helpers + main app.
    assert_eq!(plan.len(), 10);
    let framework_dir = bundle.join("Contents/Frameworks/Chromium Embedded Framework.framework");
    let libraries = framework_library_macho_files(&framework_dir).expect("framework libraries");
    assert_eq!(libraries.len(), 3);
    assert!(libraries
        .iter()
        .all(|path| path.extension().and_then(|ext| ext.to_str()) == Some("dylib")));
    for (target, expected) in plan[..3].iter().zip(&libraries) {
        assert_eq!(target.kind, SignTargetKind::FrameworkLibrary);
        assert_eq!(&target.path, expected);
        assert!(target.entitlements.is_none());
    }
    assert_eq!(plan[3].kind, SignTargetKind::FrameworkBundle);
    assert_eq!(plan[3].path, framework_dir);
    assert!(plan[3].entitlements.is_none());

    let expected_roles = [
        HelperRole::Gpu,
        HelperRole::Renderer,
        HelperRole::Plugin,
        HelperRole::Alerts,
        HelperRole::Generic,
    ];
    for (target, role) in plan[4..9].iter().zip(expected_roles) {
        assert_eq!(target.kind, SignTargetKind::Helper(role));
        let expected_entitlements = manifest.join(role.entitlements_file());
        assert_eq!(target.entitlements.as_ref(), Some(&expected_entitlements));
        let expected_file = match role {
            HelperRole::Gpu | HelperRole::Renderer => "KasumiHelperAllowJit.entitlements",
            HelperRole::Plugin | HelperRole::Alerts | HelperRole::Generic => {
                "KasumiHelper.entitlements"
            }
        };
        assert_eq!(
            target
                .entitlements
                .as_ref()
                .and_then(|path| path.file_name()),
            Some(std::ffi::OsStr::new(expected_file))
        );
    }

    assert_eq!(plan[9].kind, SignTargetKind::MainApp);
    assert_eq!(plan[9].path, bundle);
    assert_eq!(
        plan[9].entitlements.as_ref(),
        Some(&manifest.join("assets/macos/KasumiBrowser.entitlements"))
    );

    let framework_positions = plan
        .iter()
        .enumerate()
        .filter(|(_, target)| {
            matches!(
                target.kind,
                SignTargetKind::FrameworkLibrary | SignTargetKind::FrameworkBundle
            )
        })
        .map(|(index, _)| index)
        .collect::<Vec<_>>();
    let helper_positions = plan
        .iter()
        .enumerate()
        .filter(|(_, target)| matches!(target.kind, SignTargetKind::Helper(_)))
        .map(|(index, _)| index)
        .collect::<Vec<_>>();
    let main_position = plan
        .iter()
        .position(|target| target.kind == SignTargetKind::MainApp)
        .expect("main app target");
    assert!(framework_positions.iter().max() < helper_positions.iter().min());
    assert!(helper_positions.iter().max() < Some(&main_position));

    let verified = verification_targets(&plan).collect::<Vec<_>>();
    assert_eq!(verified.len(), 6);
    assert!(verified.iter().all(|target| matches!(
        target.kind,
        SignTargetKind::Helper(_) | SignTargetKind::MainApp
    )));
    assert_eq!(
        verified.last().map(|target| &target.kind),
        Some(&SignTargetKind::MainApp)
    );

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn signing_plan_fails_closed_on_missing_helpers_or_framework() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));

    let root = signing_fixture("missing-helper");
    let bundle = seed_signing_bundle(
        &root,
        &[
            "Helper (GPU)",
            "Helper (Renderer)",
            "Helper (Plugin)",
            "Helper (Alerts)",
        ],
    );
    assert!(signing_plan(&bundle, manifest).is_err());
    let _ = std::fs::remove_dir_all(&root);

    let root = signing_fixture("missing-framework");
    let bundle = seed_signing_bundle(&root, ALL_HELPER_SUFFIXES);
    let framework_binary = bundle
        .join("Contents/Frameworks/Chromium Embedded Framework.framework")
        .join("Chromium Embedded Framework");
    std::fs::remove_file(framework_binary).expect("remove framework binary");
    assert!(signing_plan(&bundle, manifest).is_err());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn codesign_arguments_follow_identity_and_entitlement_rules() {
    let target = Path::new("/tmp/KasumiBrowser.app");
    let entitlements = Path::new("/repo/assets/macos/KasumiHelper.entitlements");

    let ad_hoc = codesign_sign_args(None, Some(entitlements), target);
    let ad_hoc_strings: Vec<String> = ad_hoc
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        ad_hoc_strings,
        vec![
            "--force",
            "--sign",
            "-",
            "--entitlements",
            "/repo/assets/macos/KasumiHelper.entitlements",
            "/tmp/KasumiBrowser.app",
        ]
    );
    assert!(!ad_hoc_strings
        .iter()
        .any(|arg| arg == "--deep" || arg == "--options" || arg == "--timestamp"));

    let identity = "Developer ID Application: Example (TEAM123)";
    let release = codesign_sign_args(Some(identity), None, target);
    let release_strings: Vec<String> = release
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        release_strings,
        vec![
            "--force",
            "--sign",
            identity,
            "--options",
            "runtime",
            "--timestamp",
            "/tmp/KasumiBrowser.app",
        ]
    );

    let release_with_entitlements = codesign_sign_args(Some(identity), Some(entitlements), target);
    assert!(release_with_entitlements
        .iter()
        .any(|arg| arg == "--entitlements"));
    assert!(!release_with_entitlements.iter().any(|arg| arg == "--deep"));

    let verify = codesign_verify_args(target);
    let verify_strings: Vec<String> = verify
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        verify_strings,
        vec!["--verify", "--deep", "--strict", "/tmp/KasumiBrowser.app"]
    );
}

#[test]
fn signing_entitlement_files_match_the_role_matrix() {
    let main = repo_file("assets/macos/KasumiBrowser.entitlements");
    assert!(main.contains("<key>com.apple.security.device.camera</key>"));
    assert!(main.contains("<key>com.apple.security.device.audio-input</key>"));
    assert!(!main.contains("allow-jit"));
    assert!(!main.contains("allow-unsigned-executable-memory"));
    assert!(!main.contains("disable-library-validation"));

    let allow_jit = repo_file("assets/macos/KasumiHelperAllowJit.entitlements");
    assert!(allow_jit.contains("<key>com.apple.security.cs.allow-jit</key>"));
    assert!(allow_jit.contains("<true/>"));
    assert_eq!(allow_jit.matches("<key>").count(), 1);
    assert!(!allow_jit.contains("device.camera"));
    assert!(!allow_jit.contains("device.audio-input"));

    let empty = repo_file("assets/macos/KasumiHelper.entitlements");
    assert!(!empty.contains("<key>"));
    assert!(empty.contains("<dict/>"));
}

#[test]
fn linux_switches_and_sandbox_setting_remain_enabled_in_source() {
    let flags = repo_file("src/app/flags.rs");
    assert!(flags.contains("settings.no_sandbox = 0;"));

    let plain_start = flags
        .find("pub const BROWSER_SWITCHES")
        .expect("BROWSER_SWITCHES declaration");
    let plain_end = flags[plain_start..]
        .find("];")
        .map(|offset| plain_start + offset)
        .expect("BROWSER_SWITCHES end");
    let plain = &flags[plain_start..plain_end];

    let valued_start = flags
        .find("pub const BROWSER_VALUE_SWITCHES")
        .expect("BROWSER_VALUE_SWITCHES declaration");
    let valued_end = flags[valued_start..]
        .find("];")
        .map(|offset| valued_start + offset)
        .expect("BROWSER_VALUE_SWITCHES end");
    let valued = &flags[valued_start..valued_end];

    for forbidden in ["no-sandbox", "disable-gpu-sandbox", "in-process-gpu"] {
        let literal = format!("\"{forbidden}\"");
        assert!(
            !plain.contains(&literal),
            "plain switch list has {forbidden}"
        );
        assert!(
            !valued.contains(&literal),
            "valued switch list has {forbidden}"
        );
    }

    let lib = repo_file("src/lib.rs");
    assert!(lib.contains("app::flags::apply_sandbox_settings(&mut settings);"));
    assert!(lib.contains("settings.external_message_pump = 1;"));
    assert!(lib.contains("settings.multi_threaded_message_loop = 0;"));
}

#[test]
fn linux_staging_script_gates_root_owned_setuid_helper() {
    let script = repo_file("scripts/stage-linux.sh");
    assert!(script.contains("BINARY=\"$RELEASE_DIR/kasumi-browser\""));
    assert!(script.contains("missing Linux executable"));
    assert!(script.contains("missing CEF runtime artifact"));
    assert!(script.contains("missing CEF locales directory"));

    for required in [
        "libcef.so",
        "chrome-sandbox",
        "icudtl.dat",
        "v8_context_snapshot.bin",
        "chrome_100_percent.pak",
        "chrome_200_percent.pak",
        "resources.pak",
        "locales",
        "libvk_swiftshader.so",
        "libvulkan.so.1",
        "vk_swiftshader_icd.json",
        "assets/filters",
    ] {
        assert!(
            script.contains(required),
            "Linux staging script is missing {required}"
        );
    }

    // The release directory contains build artifacts too; staging copies the
    // explicit runtime list instead of the whole directory.
    assert!(!script.contains("cp -R \"$RELEASE_DIR\""));
    assert!(!script.contains("cp -R \"$RELEASE_DIR/\""));

    // Ownership/mode enforcement runs through root or sudo, then verifies the
    // staged helper metadata with stat and fails closed on mismatch.
    assert!(script.contains("chown root:root \"$STAGING_DIR/chrome-sandbox\""));
    assert!(script.contains("chmod 4755 \"$STAGING_DIR/chrome-sandbox\""));
    assert!(script.contains("\"$SUDO_BIN\" chown root:root \"$STAGING_DIR/chrome-sandbox\""));
    assert!(script.contains("\"$SUDO_BIN\" chmod 4755 \"$STAGING_DIR/chrome-sandbox\""));
    assert!(script.contains("command -v \"$SUDO_BIN\""));
    assert!(script.contains("stat -c '%u:%g %a' \"$STAGING_DIR/chrome-sandbox\""));
    assert!(script.contains("\"0:0 4755\""));
    assert!(script.contains("staging is missing $required in $STAGING_DIR"));
    assert!(script.contains("Staged sandboxed Linux layout"));
}

#[test]
fn linux_staging_makefile_and_ci_verify_sandbox_helper_metadata() {
    let makefile = repo_file("Makefile");
    assert!(makefile.contains("linux-staging: release"));
    assert!(makefile
        .contains("bash scripts/stage-linux.sh \"$(LINUX_RELEASE_DIR)\" \"$(LINUX_STAGING_DIR)\""));
    assert!(makefile.contains("LINUX_ARCH ?= $(shell uname -m)"));
    assert!(makefile
        .contains("LINUX_TARBALL = target/kasumi-browser-$(VERSION)-linux-$(LINUX_ARCH).tar.gz"));
    assert!(makefile.contains(
        "tar --owner=0 --group=0 --numeric-owner -C \"$(LINUX_STAGING_DIR)\" -czf \"$(LINUX_TARBALL)\" ."
    ));
    assert!(makefile.contains("test -s \"$(LINUX_TARBALL)\""));
    assert!(makefile.contains("linux-tarball: linux-staging"));
    assert!(makefile.contains("linux-staging linux-tarball linux-sandbox-helper"));
    assert!(makefile.contains("linux-sandbox-helper:"));
    assert!(makefile.contains("LINUX_PROFILE ?= debug"));
    assert!(makefile.contains("target/$(LINUX_PROFILE)/chrome-sandbox"));
    assert!(makefile.contains("chown root:root"));
    assert!(makefile.contains("chmod 4755"));
    assert!(makefile.contains("stat -c '%u:%g %a'"));
    assert!(makefile.contains("@echo \"  make linux-staging"));
    assert!(makefile.contains("@echo \"  make linux-tarball"));
    assert!(makefile.contains("@echo \"  make linux-sandbox-helper"));

    let ci = repo_file(".github/workflows/pr.yml");
    assert!(ci.contains("linux: true"));
    assert!(ci.contains("linux: false"));
    assert!(ci.contains("if: ${{ matrix.linux }}"));
    assert!(ci.contains(
        "make linux-staging LINUX_RELEASE_DIR=\"$release_dir\" LINUX_STAGING_DIR=\"$staging_dir\""
    ));
    assert!(ci.contains("test -s \"$staging_dir/kasumi-browser\""));
    assert!(ci.contains("test -s \"$staging_dir/libcef.so\""));
    assert!(ci.contains("test -s \"$staging_dir/chrome-sandbox\""));
    assert!(ci.contains("stat -c '%u:%g %a' \"$staging_dir/chrome-sandbox\""));
    assert!(ci.contains("test \"$helper_meta\" = \"0:0 4755\""));
    assert!(ci.contains("tarball=\"target/kasumi-browser-$version-linux-$(uname -m).tar.gz\""));
    assert!(ci.contains("test -s \"$tarball\""));
    assert!(ci.contains("tar -tzf \"$tarball\" >/dev/null"));
    assert!(ci.contains("tar -tvzf \"$tarball\" | grep -F 'chrome-sandbox' | grep -F 'rwsr-xr-x'"));
    assert!(ci.contains(
        "rpath_info=\"$(readelf -d \"$staging_dir/kasumi-browser\" | grep -E '\\((RPATH|RUNPATH)\\)')\""
    ));
    assert!(ci.contains("printf '%s\\n' \"$rpath_info\" | grep -Fq '$ORIGIN'"));
}

#[test]
fn linux_build_sets_origin_rpath_for_adjacent_libcef() {
    let build = repo_file("build.rs");
    let rpath_pos = build
        .find("cargo:rustc-link-arg=-Wl,-rpath,$ORIGIN")
        .expect("Linux build script emits $ORIGIN rpath");
    let windows_return_pos = build
        .find("if target_os != \"windows\"")
        .expect("Windows-only early return");
    assert!(
        build.contains("if target_os == \"linux\""),
        "origin rpath must be Linux-targeted"
    );
    assert!(
        rpath_pos < windows_return_pos,
        "Linux rpath must be emitted before the Windows-only early return"
    );

    let ci = repo_file(".github/workflows/pr.yml");
    assert!(ci.contains("readelf -d \"$staging_dir/kasumi-browser\""));
    assert!(ci.contains("grep -Fq '$ORIGIN'"));
}

#[test]
fn linux_sandbox_docs_cover_staging_xwayland_and_manual_smoke() {
    let readme = repo_file("README.md");
    for needle in [
        "make linux-staging",
        "make linux-tarball",
        "kasumi-browser-<version>-linux-<arch>.tar.gz",
        "scripts/stage-linux.sh",
        "make linux-sandbox-helper",
        "LINUX_PROFILE=release",
        "unprivileged user namespaces",
        "XWayland",
        "DISPLAY",
        "chrome-sandbox",
        "root:root",
        "4755",
        "--no-sandbox",
        "--disable-gpu-sandbox",
        "--in-process-gpu",
    ] {
        assert!(
            readme.contains(needle),
            "README must document Linux sandbox detail {needle:?}"
        );
    }
    let readme_lower = readme.to_ascii_lowercase();
    assert!(!readme_lower.contains("linux `chrome-sandbox` layout remains a follow-up"));
    assert!(!readme_lower.contains("linux needs `chrome-sandbox` beside the binary"));
    assert!(readme.contains("Linux support is not available yet"));
    assert!(readme.contains("support-unavailable error"));

    let agents = repo_file("AGENTS.md");
    assert!(agents.contains("Linux Launch Gate"));
    assert!(agents.contains("Linux support is not available yet"));
    assert!(agents.contains("support-unavailable error"));
    assert!(agents.contains("linux_support_gate"));
    assert!(agents.contains("with_x11"));
    assert!(agents.contains("chrome-sandbox"));
    assert!(agents.contains("4755"));

    let release_notes = repo_file("RELEASE_NOTES.md");
    let heading = format!("## v{PACKAGE_VERSION}");
    let section_start = release_notes
        .find(&heading)
        .unwrap_or_else(|| panic!("RELEASE_NOTES.md is missing latest section {heading}"));
    let after_heading = &release_notes[section_start + heading.len()..];
    let section_end = after_heading
        .find("\n## v")
        .map(|offset| section_start + heading.len() + offset)
        .unwrap_or(release_notes.len());
    let latest_section = &release_notes[section_start..section_end];
    assert!(latest_section.contains("Linux"));
    assert!(latest_section.contains("not available yet"));
    assert!(latest_section.contains("chrome-sandbox"));
    assert!(latest_section.contains("4755"));
    assert!(latest_section.contains("XWayland") || latest_section.contains("X11"));
}

#[test]
fn filter_asset_copy_only_includes_allowlisted_regular_files() {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let root = std::env::temp_dir().join(format!(
        "kasumi-bundle-filters-{}-{unique}",
        std::process::id()
    ));
    let filters = root.join("assets/filters");
    let output = root.join("bundle");
    std::fs::create_dir_all(&filters).expect("create filter fixture");
    std::fs::write(filters.join("easylist.txt"), b"||ads.example^").expect("allowlisted fixture");
    std::fs::write(filters.join("other.txt"), b"||other.example^")
        .expect("non-allowlisted fixture");
    assert!(copy_optional_filter_assets(&root, &output).expect("copy allowlisted"));
    assert!(output.join("assets/filters/easylist.txt").is_file());
    assert!(!output.join("assets/filters/other.txt").exists());
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[test]
fn filter_asset_copy_rejects_symlinks() {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let root = std::env::temp_dir().join(format!(
        "kasumi-bundle-symlink-{}-{unique}",
        std::process::id()
    ));
    let filters = root.join("assets/filters");
    let output = root.join("bundle");
    std::fs::create_dir_all(&filters).expect("create filter fixture");
    let secret = root.join("outside.txt");
    std::fs::write(&secret, b"outside data").expect("outside fixture");
    std::os::unix::fs::symlink(&secret, filters.join("easylist.txt")).expect("symlink fixture");
    assert!(copy_optional_filter_assets(&root, &output).is_err());
    assert!(!output.join("assets/filters/easylist.txt").exists());
    let _ = std::fs::remove_dir_all(&root);
}

fn framework_fixture_root(name: &str) -> std::path::PathBuf {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let root = std::env::temp_dir().join(format!(
        "kasumi-bundle-framework-{name}-{}-{unique}",
        std::process::id()
    ));
    std::fs::create_dir_all(&root).expect("create framework fixture root");
    root
}

fn seed_framework_fixture(
    root: &Path,
) -> (
    std::path::PathBuf,
    Vec<(&'static str, &'static [u8])>,
    String,
) {
    let framework = root.join("Test.framework");
    let files: Vec<(&'static str, &'static [u8])> = vec![
        ("Chromium Embedded Framework", b"framework binary"),
        ("Libraries/libcef_sandbox.dylib", b"dylib"),
        ("Resources/icudtl.dat", b"icudtl"),
        ("Resources/en.lproj/locale.pak", b"locale"),
    ];
    let mut manifest = String::from("# fixture manifest\n");
    for (relative, bytes) in &files {
        let path = framework.join(relative);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("create framework fixture directory");
        }
        std::fs::write(&path, bytes).expect("write framework fixture file");
        manifest.push_str(&format!("macos-x86_64|{}|{relative}\n", sha256_hex(bytes)));
    }
    // Other platform lines must be parsed/validated but ignored by the macOS verifier.
    manifest.push_str(&format!("windows-x86_64|{}|libcef.dll\n", "0".repeat(64)));
    (framework, files, manifest)
}

#[test]
fn bundled_cef_framework_verification_accepts_complete_tree_and_signing_metadata() {
    let root = framework_fixture_root("accept");
    let (framework, _, manifest) = seed_framework_fixture(&root);
    assert_eq!(verify_framework_manifest(&framework, &manifest), Ok(4));

    // Signing-created metadata and Finder metadata are not part of the pinned
    // CEF-owned runtime set and must not fail verification.
    let signature = framework.join("_CodeSignature");
    std::fs::create_dir_all(&signature).expect("create signature dir");
    std::fs::write(signature.join("CodeResources"), b"signature").expect("write signature");
    std::fs::write(framework.join(".DS_Store"), b"finder").expect("write root DS_Store");
    std::fs::write(framework.join("Resources/.DS_Store"), b"finder")
        .expect("write resource DS_Store");
    assert_eq!(verify_framework_manifest(&framework, &manifest), Ok(4));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn bundled_cef_framework_verification_rejects_extra_and_unlisted_files() {
    let root = framework_fixture_root("extra");
    let (framework, _, manifest) = seed_framework_fixture(&root);

    std::fs::write(framework.join("Resources/extra.pak"), b"extra").expect("write extra file");
    let error = verify_framework_manifest(&framework, &manifest).expect_err("extra file rejected");
    assert!(error.contains("unlisted"), "{error}");
    std::fs::remove_file(framework.join("Resources/extra.pak")).expect("remove extra file");

    // A flattened copy at the framework root is ambiguous/unlisted.
    std::fs::write(framework.join("icudtl.dat"), b"icudtl").expect("write flattened file");
    let error =
        verify_framework_manifest(&framework, &manifest).expect_err("flattened file rejected");
    assert!(error.contains("unlisted"), "{error}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn bundled_cef_framework_verification_rejects_missing_and_unexpected_directory() {
    let root = framework_fixture_root("missing");
    let (framework, _, manifest) = seed_framework_fixture(&root);
    std::fs::remove_file(framework.join("Resources/icudtl.dat")).expect("remove pinned file");
    let error =
        verify_framework_manifest(&framework, &manifest).expect_err("missing file rejected");
    assert!(error.contains("missing"), "{error}");

    std::fs::write(framework.join("Resources/icudtl.dat"), b"icudtl").expect("restore file");
    std::fs::create_dir_all(framework.join("Resources/empty.lproj")).expect("create extra dir");
    let error = verify_framework_manifest(&framework, &manifest)
        .expect_err("unexpected directory rejected");
    assert!(error.contains("unexpected"), "{error}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn bundled_cef_framework_verification_rejects_escaping_manifest_paths() {
    let root = framework_fixture_root("escaping");
    let (framework, _, manifest) = seed_framework_fixture(&root);
    let escaping = format!("macos-x86_64|{}|../outside\n", sha256_hex(b"outside"));
    let error = verify_framework_manifest(&framework, &format!("{manifest}{escaping}"))
        .expect_err("escaping path rejected");
    assert!(error.contains("escaping"), "{error}");
    let absolute = format!("macos-x86_64|{}|/etc/passwd\n", sha256_hex(b"outside"));
    let error = verify_framework_manifest(&framework, &format!("{manifest}{absolute}"))
        .expect_err("absolute path rejected");
    assert!(error.contains("invalid"), "{error}");
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[test]
fn bundled_cef_framework_verification_rejects_symlinked_leaf() {
    let root = framework_fixture_root("leaf-symlink");
    let (framework, _, manifest) = seed_framework_fixture(&root);
    let outside = root.join("outside.dat");
    std::fs::write(&outside, b"icudtl").expect("write outside file");
    let target = framework.join("Resources/icudtl.dat");
    std::fs::remove_file(&target).expect("remove pinned file");
    std::os::unix::fs::symlink(&outside, &target).expect("create leaf symlink");
    let error =
        verify_framework_manifest(&framework, &manifest).expect_err("leaf symlink rejected");
    assert!(error.contains("symlink"), "{error}");
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[test]
fn bundled_cef_framework_verification_rejects_symlinked_ancestor() {
    let root = framework_fixture_root("ancestor-symlink");
    let (framework, _, manifest) = seed_framework_fixture(&root);
    let outside = root.join("outside-resources");
    std::fs::create_dir_all(outside.join("en.lproj")).expect("create outside resources");
    std::fs::write(outside.join("icudtl.dat"), b"icudtl").expect("write outside icudtl");
    std::fs::write(outside.join("en.lproj/locale.pak"), b"locale").expect("write outside locale");
    std::fs::remove_dir_all(framework.join("Resources")).expect("remove resources dir");
    std::os::unix::fs::symlink(&outside, framework.join("Resources"))
        .expect("create ancestor symlink");
    let error =
        verify_framework_manifest(&framework, &manifest).expect_err("ancestor symlink rejected");
    assert!(error.contains("symlink"), "{error}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn workspace_profile_probe_guards_and_evidence_docs_couple_to_release() {
    let probe = repo_file("scripts/verify-workspace-profiles.py");
    assert!(probe.contains("--allow-non-macos"));
    assert!(probe.contains("does not contain the debug-only KASUMI_DATA_DIR override"));
    assert!(probe.contains("assert_absent"));
    assert!(probe.contains("cache/workspace-2"));
    assert!(probe.contains("cache/workspace-3"));
    assert!(probe.contains("cache-probe.js"));
    assert!(probe.contains("cache_loaded"));
    assert!(probe.contains("public, max-age=31536000, immutable"));
    assert!(probe.contains("--use-mock-keychain"));
    assert!(probe.contains("os.name == \"nt\""));
    assert!(probe.contains("process.terminate()"));
    assert!(probe.contains("process.kill()"));
    assert!(probe.contains("after_cookie"));
    assert!(probe.contains("before_storage"));
    assert!(probe.contains("KASUMI_PROBE_EXIT_FILE"));
    assert!(probe.contains("process.returncode != 0"));
    let docs = repo_file("docs/verification/workspace-banking-runtime-check.md");
    for needle in [
        "cookie",
        "localStorage",
        "Unrun",
        "owner-required",
        "Windows",
        "Linux",
        "Cannot create profile at path",
        "cache/shared",
        "cache/workspace-2",
        "cache/workspace-3",
        "cache-probe.js",
        "two Isolated",
        "| 10 |",
        "Private",
        "handler-wiring",
    ] {
        assert!(
            docs.contains(needle),
            "runtime checklist missing {needle:?}"
        );
    }
    let agents = repo_file("AGENTS.md");
    assert!(agents.contains("### 2.6 Process Guardrails"));
    assert!(agents.contains("Settle semantics before approval"));
    assert!(agents.contains("Name the evidence level"));
    assert!(agents.contains("Rerun the whole-codebase gate after remediation"));
}

#[test]
fn connection_safety_probe_docs_and_ci_couple_to_release() {
    let probe = repo_file("scripts/verify-connection-safety.py");
    for needle in [
        "X25519MLKEM768",
        "--endpoint",
        "--groups",
        "--cert-error-endpoint",
        "--cert-error-expect",
        "--timeout",
        "--record",
        "Negotiated TLS1.3 group:",
        "Peer Temp Key:",
        "verify error:num=",
        "-verify_return_error",
        "-verify_ip",
        "-verify_hostname",
        "parse_endpoint",
        "build_openssl_command",
        "openssl",
    ] {
        assert!(probe.contains(needle), "probe missing {needle:?}");
    }
    let tests = repo_file("scripts/test_verify_connection_safety.py");
    for needle in [
        "test_parse_negotiated_group_handles_pqc_and_classical_output",
        "test_cli_failure_records_negotiated_group_and_writes_record",
        "test_probe_certificate_error_requires_connection_and_error",
        "test_parse_endpoint_handles_ipv6_and_ip_literals",
        "test_build_openssl_command_verifies_hosts_and_omits_sni_for_ip_literals",
        "test_cli_forwards_groups_servername_and_timeout_unchanged",
        "test_timeout_kills_child_and_reports_diagnostic",
        "test_real_early_close_endpoint_fails_with_diagnostic",
        "test_local_openssl_fixture_trusted_pqc_passes",
        "test_local_openssl_fixture_untrusted_pqc_fails",
        "test_local_openssl_fixture_negative_group_record",
        "test_local_openssl_fixture_cert_error_expectation",
    ] {
        assert!(tests.contains(needle), "probe tests missing {needle:?}");
    }
    let docs = repo_file("docs/verification/connection-safety-runtime-check.md");
    for needle in [
        "X25519MLKEM768",
        "Darwin x86_64",
        "Windows",
        "Linux",
        "Unrun",
        "owner-required",
        "self-signed certificate",
        "Banking",
        "TLS 1.3",
        "Not secure",
        "--cert-error-expect",
        "--timeout",
        "verify error:num=",
        "Deterministic local fixture tests",
        "27 tests",
        "X25519",
    ] {
        assert!(
            docs.contains(needle),
            "runtime checklist missing {needle:?}"
        );
    }
    let ci = repo_file(".github/workflows/pr.yml");
    assert!(ci.contains("test_verify_connection_safety.py"));
    let readme = repo_file("README.md");
    assert!(readme.contains("docs/verification/connection-safety-runtime-check.md"));
    assert!(readme.contains("verify-connection-safety.py"));
    let agents = repo_file("AGENTS.md");
    assert!(agents.contains("PQC & connection safety"));
    assert!(agents.contains("ssl-version-max"));
}

#[test]
fn connection_safety_threat_model_docs_and_links_couple_to_release() {
    let cargo_toml = repo_file("Cargo.toml");
    let version = cargo_toml_package_version(&cargo_toml);

    let threat_model = repo_file("docs/connection-safety-threat-model.md");
    for section in [
        "## Trust boundaries",
        "## PQC evidence scope",
        "## Banking connection gate scope",
        "## Probe limits",
        "## Logging exposure",
        "## Unrun owner-required checks",
        "## Evidence rules",
        "## Security review record",
    ] {
        assert!(
            threat_model.contains(section),
            "threat model missing section {section:?}"
        );
    }
    for needle in [
        "Browser/CEF TLS stack",
        "Host OpenSSL probe",
        "Banking profile",
        "OS trust store",
        "OpenSSL 3.6.5",
        "X25519MLKEM768",
        "Deterministic local fixture",
        "Browser CEF/Chromium TLS handshake",
        "Unobserved / unrun / owner-required",
        "source-level",
        "build_browser_command_line",
        "MAX_BANKING_HTTPS_UPGRADE_ATTEMPTS = 3",
        "committed",
        "AddressChange",
        "view-source:",
        "on_certificate_error",
        "certificate_error_event",
        "!is_main_frame",
        "mixed-content",
        "Sslstatus::content_status()",
        "normalize_banking_spawn_url",
        "-verify_return_error",
        "-verify_hostname",
        "-verify_ip",
        "probe_certificate_error",
        "verify=False",
        "--cert-error-expect",
        "tracing_subscriber::fmt::init()",
        "stdout/stderr",
        "not written to the app SQLite database",
        "redact_banking_url",
        "scheme and host",
        "path, query, fragment, port, and userinfo",
        "log_banking_navigation_blocked",
        "log_banking_navigation_upgraded",
        "handle_banking_https_upgrade",
        "reopen_closed_tab",
        "on_load_end",
        "on_load_error",
        "on_favicon_urlchange",
        "redacted",
        "sanitize_report_message",
        ".bank-cleanup-failure.txt",
        "verification/connection-safety-runtime-check.md",
        "decisions/adr-pqc-evidence-level.md",
        "unrun / owner-required",
        "Security-owner sign-off",
        "pending / owner-required",
        "No human",
    ] {
        assert!(
            threat_model.contains(needle),
            "threat model missing {needle:?}"
        );
    }
    assert!(
        threat_model.contains(&format!("v{version}")),
        "threat model must reference current package version v{version}"
    );

    let readme = repo_file("README.md");
    assert!(
        readme.contains("](docs/connection-safety-threat-model.md)"),
        "README must link the connection-safety threat model"
    );
    assert!(readme.contains(&format!("Current version: **{version}**")));

    let checklist = repo_file("docs/verification/connection-safety-runtime-check.md");
    assert!(
        checklist.contains("](../connection-safety-threat-model.md)"),
        "runtime checklist must link the connection-safety threat model"
    );
    assert!(
        checklist.contains(&format!("v{version}")),
        "runtime checklist must reference current package version v{version}"
    );
    assert!(checklist.contains("unrun/owner-required"));

    let roadmap = repo_file("ROADMAP.md");
    assert!(roadmap.contains(&format!("Current release line: **{version}**")));
    assert!(roadmap.contains(
        "**Latest:** v0.29.0 delivers story [#53 Chromium settings and diagnostics pages open inside Kasumi](https://github.com/c4bo3l/kasumi-browser/issues/53)"
    ));
    assert!(roadmap.contains(
        "v0.26.10 adds source-level handling for the Windows native chrome blank-out report"
    ));
    assert!(roadmap.contains(
        "v0.26.9 closed epic [#31 Connection safety and PQC verification](https://github.com/c4bo3l/kasumi-browser/issues/31)"
    ));
    assert!(
        roadmap.contains("| Story [#89](https://github.com/c4bo3l/kasumi-browser/issues/89) done")
    );
    assert!(
        roadmap.contains("| Story [#90](https://github.com/c4bo3l/kasumi-browser/issues/90) done")
    );
    assert!(roadmap.contains("connection-safety-threat-model.md"));
}

#[test]
fn connection_safety_docs_evidence_level_matches_release() {
    // Source-string coupling checks only: these assertions pin documentation
    // wording and links, not live CEF or browser runtime verification.
    let cargo_toml = repo_file("Cargo.toml");
    let version = cargo_toml_package_version(&cargo_toml);
    assert_eq!(version, PACKAGE_VERSION, "package version must be current");
    let agents = repo_file("AGENTS.md");
    assert!(agents.contains(&format!("version = \"{version}\"")));
    let installer = repo_file("installer/kasumi-browser.nsi");
    assert!(installer.contains(&format!("!define APPVERSION \"{version}\"")));
    let threat_model = repo_file("docs/connection-safety-threat-model.md");
    assert!(
        threat_model.contains(&format!("v{version}")),
        "threat model must reference current version v{version}"
    );

    let checklist = repo_file("docs/verification/connection-safety-runtime-check.md");
    assert!(
        checklist.contains("The Banking connection gate covers main-frame navigations only"),
        "checklist must state main-frame-only Banking scope"
    );
    assert!(checklist.contains("subframe navigations and subresources are not gated"));
    assert!(checklist.contains("mixed-content handling applies"));
    assert!(checklist
        .contains("names displayed or ran insecure mixed content in the connection tooltip"));
    assert!(checklist.contains("](../connection-safety-threat-model.md)"));
    for row in 1..=13 {
        let prefix = format!("| {row} |");
        let line = checklist
            .lines()
            .find(|line| line.starts_with(&prefix))
            .unwrap_or_else(|| panic!("checklist missing row {row}"));
        assert!(
            line.contains("Owner manual check PASS (macOS v0.26.8, 2026-12-27)"),
            "checklist row {row} must record the owner macOS v0.26.8 runtime check: {line}"
        );
        assert!(
            line.contains("helper/source-level tests"),
            "checklist row {row} must label helper/source-level tests: {line}"
        );
        assert!(
            !line.contains("live CEF verification unrun (owner-required)"),
            "checklist row {row} must not still claim unrun after owner runtime check: {line}"
        );
        assert!(
            !line.contains("Automated "),
            "checklist row {row} must not use bare Automated test-pass wording: {line}"
        );
    }

    let readme = repo_file("README.md");
    assert!(
        readme.contains(
            "tooltip naming the displayed TLS 1.3 or TLS 1.2 version (other versions show generic TLS)"
        ),
        "README must limit the TLS tooltip claim to displayed TLS 1.3/1.2"
    );
    assert!(readme.contains("The Banking connection gate covers main-frame navigations only"));
    assert!(readme.contains("subframe navigations and subresources are not gated"));
    assert!(readme.contains("Chromium's normal mixed-content handling applies"));
    assert!(
        readme.contains("names displayed or ran insecure mixed content in the connection tooltip")
    );
    assert!(readme.contains("remain explicitly unrun/owner-required"));
    assert!(readme.contains("browser CEF/Chromium PQC handshake"));
    assert!(readme.contains("](docs/connection-safety-threat-model.md)"));
    assert!(readme.contains("](docs/verification/connection-safety-runtime-check.md)"));
    assert!(readme.contains(&format!("Current version: **{version}**")));

    let notes = repo_file("RELEASE_NOTES.md");
    assert!(
        notes.contains(&format!("## v{version}")),
        "release notes missing current version section v{version}"
    );
    assert!(notes.contains("](docs/connection-safety-threat-model.md)"));
    assert!(notes.contains("helper/source-level tests"));
    assert!(notes.contains("unrun/owner-required"));
    assert!(notes.contains("displayed TLS 1.3 or TLS 1.2"));
    assert!(notes.contains("main-frame navigations only"));
    assert!(notes.contains("subframe navigations and subresources are not gated"));
    assert!(notes.contains("mixed-content state"));
    assert!(
        notes.contains("executed macOS host OpenSSL endpoint probe"),
        "release notes must state the executed host OpenSSL evidence level"
    );

    let roadmap = repo_file("ROADMAP.md");
    assert!(roadmap.contains(&format!("Current release line: **{version}**")));
    let story93_row = roadmap
        .lines()
        .find(|line| {
            line.starts_with(
                "| Banking connection policy, privacy, and test structure stay maintainable | v0.26.11 |",
            )
        })
        .expect("ROADMAP missing story #93 row");
    assert!(story93_row.contains("Story [#93]"));
    assert!(story93_row.contains("helper/source-level"));
    assert!(story93_row.contains("unrun/owner-required"));
    assert!(story93_row.contains("connection-safety-threat-model.md"));
    assert!(story93_row.contains("connection-safety-runtime-check.md"));
    assert!(story93_row.contains("tab id, scheme, host, and reason"));
    assert!(story93_row.contains("displayed insecure content"));
    assert!(notes.contains("displayed insecure content"));
    assert!(notes.contains("tab id, scheme, host, and reason"));
    let v025_row = roadmap
        .lines()
        .find(|line| line.starts_with("| Connection safety and PQC verification | v0.25.0 |"))
        .expect("ROADMAP missing v0.25.0 connection-safety row");
    assert!(v025_row.contains("helper/source-level tests"));
    assert!(v025_row.contains("unrun/owner-required"));
    assert!(v025_row.contains("connection-safety-threat-model.md"));
    assert!(v025_row.contains("displayed TLS 1.3 or TLS 1.2"));
    assert!(v025_row.contains("main-frame navigations only"));
    assert!(v025_row.contains("subframe navigations and subresources are not gated"));
    let story90_row = roadmap
        .lines()
        .find(|line| {
            line.starts_with(
                "| Connection-safety docs and acceptance wording match evidence level | v0.26.7 |",
            )
        })
        .expect("ROADMAP missing story #90 connection-safety row");
    assert!(story90_row.contains("documentation-only/source-level evidence"));
    assert!(story90_row.contains("unrun/owner-required"));
    assert!(story90_row.contains("connection-safety-threat-model.md"));
    assert!(story90_row.contains("connection-safety-runtime-check.md"));
    assert!(story90_row.contains("Story [#90]"));
    for marker in ["#84", "#85", "#86", "#87", "#88", "#89"] {
        assert!(
            roadmap.lines().any(|line| {
                let lower = line.to_ascii_lowercase();
                line.starts_with('|')
                    && line.contains(&format!("Story [{marker}]"))
                    && line.contains("connection-safety-threat-model.md")
                    && line.contains("unrun/owner-required")
                    && (lower.contains("source-level")
                        || lower.contains("source-only")
                        || lower.contains("documentation-only"))
            }),
            "ROADMAP row for {marker} must distinguish source-level evidence from unrun runtime verification and link the threat model"
        );
    }
}

#[test]
fn windows_native_chrome_runtime_check_docs_couple_to_release() {
    // Source-string coupling checks only: these assertions pin documentation
    // wording, links, and the unrun/owner-required evidence level. They are not
    // Windows runtime verification.
    let cargo_toml = repo_file("Cargo.toml");
    let version = cargo_toml_package_version(&cargo_toml);
    assert_eq!(version, PACKAGE_VERSION, "package version must be current");

    let checklist = repo_file("docs/verification/windows-native-chrome-runtime-check.md");
    for needle in [
        "Windows 10",
        "2 GB",
        "RUST_LOG=debug",
        "Occluded",
        "Lost",
        "Outdated",
        "Timeout",
        "Validation",
        "post-blank-chrome recovery",
        "hibernat",
        "painted",
        "clickable",
        "unrun/owner-required",
        "source-level",
        "Instance::create_surface()",
        "uninstaller",
        "PowerShell exit code",
        "keepalive",
        "Microsoft Basic Render Driver",
        "vendor/wgpu-hal",
        "CopyDescriptors",
        "v0.26.10",
    ] {
        assert!(
            checklist.contains(needle),
            "Windows native chrome runtime checklist missing {needle:?}"
        );
    }
    for row in 1..=7 {
        let prefix = format!("| {row} |");
        let line = checklist
            .lines()
            .find(|line| line.starts_with(&prefix))
            .unwrap_or_else(|| panic!("Windows checklist missing row {row}"));
        assert!(
            line.contains("Unrun / owner-required"),
            "Windows checklist row {row} must stay unrun/owner-required: {line}"
        );
    }
    let row8 = checklist
        .lines()
        .find(|line| line.starts_with("| 8 |"))
        .expect("Windows checklist missing row 8");
    assert!(
        row8.contains("**PASS**") && row8.contains("owner-confirmed 2026-12-28"),
        "Windows checklist row 8 must record the owner-confirmed WARP PASS: {row8}"
    );

    let readme = repo_file("README.md");
    assert!(readme.contains("windows-native-chrome-runtime-check.md"));
    assert!(readme.contains("source-level handling"));
    assert!(readme.contains("not a verified Windows runtime fix"));
    assert!(readme.contains("reparse-point-safe PowerShell script"));
    assert!(readme.contains("switches the working directory to `$PLUGINSDIR`"));
    assert!(readme.contains("one-second idle keepalive chrome presentation"));
    assert!(readme.contains(&format!("Current version: **{version}**")));

    let roadmap = repo_file("ROADMAP.md");
    assert!(roadmap.contains("| Windows native chrome WARP fix and surface recovery | v0.26.10 |"));
    assert!(roadmap.contains("windows-native-chrome-runtime-check.md"));
    assert!(roadmap.contains("row 8 Windows runtime PASS"));
    assert!(roadmap.contains("remaining rows unrun/owner-required"));
    assert!(roadmap.contains("user-directed Windows uninstaller hardening"));
    assert!(roadmap.contains("one-second idle keepalive"));
    assert!(roadmap.contains(&format!("Current release line: **{version}**")));

    let notes = repo_file("RELEASE_NOTES.md");
    let heading = "## v0.26.10";
    let section_start = notes
        .find(heading)
        .unwrap_or_else(|| panic!("RELEASE_NOTES.md missing Windows release section {heading}"));
    let after_heading = &notes[section_start + heading.len()..];
    let section_end = after_heading
        .find("\n## v")
        .map(|offset| section_start + heading.len() + offset)
        .unwrap_or(notes.len());
    let latest_section = &notes[section_start..section_end];
    assert!(
        latest_section.contains("windows-native-chrome-runtime-check.md"),
        "current release notes must link the Windows runtime checklist"
    );
    assert!(latest_section.contains("source-level"));
    assert!(latest_section.contains("unrun/owner-required"));
    assert!(latest_section.contains("not verified fixed"));
    assert!(latest_section.contains("Hardened the NSIS uninstaller"));
    assert!(latest_section.contains("keepalive"));
    assert!(latest_section.contains("vendor/wgpu-hal"));
    assert!(latest_section.contains("CopyDescriptors"));
    assert!(
        !latest_section.contains("### Fixed"),
        "current release notes must not claim a verified Windows fix"
    );
}

#[test]
fn download_quarantine_docs_and_roadmap_couple_to_release() {
    // Source-string coupling checks only: these assertions pin docs, evidence
    // wording, and roadmap placement, not live platform runtime verification.
    let cargo_toml = repo_file("Cargo.toml");
    let version = cargo_toml_package_version(&cargo_toml);
    assert_eq!(version, PACKAGE_VERSION, "package version must be current");

    let checklist = repo_file("docs/verification/download-quarantine-runtime-check.md");
    for needle in [
        "Download quarantine runtime check",
        "Unrun / owner-required",
        "source-level",
        "Scanning",
        "Blocked",
        "final destination",
        "quarantine",
        "com.apple.quarantine",
        "Zone.Identifier",
        "MpCmdRun.exe",
        "clamd",
        "zINSTREAM",
        "clean",
        "infected",
        "oversized",
        "timeout",
        "macOS",
        "Windows",
        "Linux",
        "download-quarantine-runtime-check.md",
        "v0.27.0",
        "No PASS claim is recorded",
    ] {
        assert!(
            checklist.contains(needle),
            "download quarantine runtime checklist missing {needle:?}"
        );
    }
    for row in 1..=10 {
        let prefix = format!("| {row} |");
        let line = checklist
            .lines()
            .find(|line| line.starts_with(&prefix))
            .unwrap_or_else(|| panic!("download quarantine checklist missing row {row}"));
        assert!(
            line.contains("Unrun / owner-required"),
            "download quarantine row {row} must stay unrun/owner-required: {line}"
        );
    }

    let roadmap = repo_file("ROADMAP.md");
    assert!(roadmap.contains(&format!("Current release line: **{version}**")));
    assert!(roadmap.contains(
        "v0.27.0 delivered story [#58 Download quarantine and scanning](https://github.com/c4bo3l/kasumi-browser/issues/58)"
    ));
    let done_row = roadmap
        .lines()
        .find(|line| line.starts_with("| Download quarantine and scanning | v0.27.0 |"))
        .expect("ROADMAP Done missing download quarantine row");
    assert!(done_row.contains("Story [#58]"));
    assert!(done_row.contains("unrun/owner-required"));
    assert!(done_row.contains("source-level"));
    assert!(done_row.contains("download-quarantine-runtime-check.md"));
    assert!(!roadmap.contains("| Pending | P1 | Download quarantine and scanning |"));

    let readme = repo_file("README.md");
    assert!(readme.contains(&format!("Current version: **{version}**")));
    assert!(readme.contains("Quarantine and scan verdicts"));
    assert!(readme.contains("docs/verification/download-quarantine-runtime-check.md"));
    assert!(readme.contains("unrun/owner-required"));
    assert!(readme.contains("source-level"));
    assert!(readme.contains("<data dir>/quarantine"));
    assert!(readme.contains("download_scan.rs"));

    let notes = repo_file("RELEASE_NOTES.md");
    assert!(notes.contains("## v0.27.0"));
    assert!(notes.contains("download-quarantine-runtime-check.md"));
    assert!(notes.contains("source-level"));
    assert!(notes.contains("unrun/owner-required"));
    assert!(notes.contains("Download quarantine and asynchronous scan verdicts"));
}

#[test]
fn url_reputation_docs_and_roadmap_couple_to_release() {
    // Source-string coupling checks only: these assertions pin documentation
    // wording, links, and the source-level/unrun evidence boundary. They are
    // not live CEF runtime verification.
    let cargo_toml = repo_file("Cargo.toml");
    let version = cargo_toml_package_version(&cargo_toml);
    assert_eq!(version, PACKAGE_VERSION, "package version must be current");

    let checklist = repo_file("docs/verification/url-reputation-runtime-check.md");
    for needle in [
        "URL reputation runtime check",
        "Unrun / owner-required",
        "No PASS claim is recorded",
        "source-level",
        "E06-REQ-01",
        "E06-REQ-02",
        "E06-REQ-03",
        "E06-REQ-04",
        "E06-REQ-05",
        "E06-REQ-06",
        "E06-REQ-07",
        "E06-REQ-08",
        "E06-REQ-09",
        "INV-2",
        "INV-5",
        "INV-11",
        "CONTINUE_ASYNC",
        "kasumi-reputation",
        "about:blank",
        "interstitial",
        "threat_feed_entries",
        "threat-feeds",
        "hashPrefix",
        "base64url",
        "Web Risk",
        "Safe Browsing",
        "no shared key is embedded",
        "Back to safety",
        "Reload local threat feeds",
        "password-masked",
        "url-reputation-runtime-check.md",
        "v0.28.0",
    ] {
        assert!(
            checklist.contains(needle),
            "URL reputation runtime checklist missing {needle:?}"
        );
    }
    for row in 1..=8 {
        let prefix = format!("| {row} |");
        let line = checklist
            .lines()
            .find(|line| line.starts_with(&prefix))
            .unwrap_or_else(|| panic!("URL reputation checklist missing row {row}"));
        assert!(
            line.contains("Unrun / owner-required"),
            "URL reputation row {row} must stay unrun/owner-required: {line}"
        );
    }

    let roadmap = repo_file("ROADMAP.md");
    assert!(roadmap.contains(&format!("Current release line: **{version}**")));
    assert!(roadmap.contains("**In progress:** None."));
    assert!(roadmap.contains(
        "**Latest:** v0.29.0 delivers story [#53 Chromium settings and diagnostics pages open inside Kasumi](https://github.com/c4bo3l/kasumi-browser/issues/53)"
    ));
    assert!(roadmap.contains("url-reputation-runtime-check.md"));
    assert!(!roadmap.contains("| Pending | P1 | URL reputation and malicious-domain blocking |"));
    assert!(!roadmap
        .contains("| URL reputation and malicious-domain blocking | v0.28.0 (in progress) |"));
    let done_section = roadmap
        .split("## Done")
        .nth(1)
        .and_then(|rest| rest.split("## In progress").next())
        .expect("ROADMAP missing Done section");
    let done_row = done_section
        .lines()
        .find(|line| line.starts_with("| URL reputation and malicious-domain blocking | v0.28.0 |"))
        .expect("ROADMAP missing URL reputation done row in Done");
    assert!(done_row.contains("Story [#65]"));
    assert!(done_row.contains("done"));
    assert!(done_row.contains("Epic [#34]"));
    assert!(done_row.contains("PR [#110]"));
    assert!(done_row.contains("unrun/owner-required"));
    assert!(done_row.contains("source-level"));
    assert!(done_row.contains("url-reputation-runtime-check.md"));

    let readme = repo_file("README.md");
    assert!(readme.contains(&format!("Current version: **{version}**")));
    assert!(readme.contains("URL reputation and malicious-navigation blocking"));
    assert!(readme.contains("docs/verification/url-reputation-runtime-check.md"));
    assert!(readme.contains("url-reputation-runtime-check.md"));
    assert!(readme.contains("kasumi-reputation"));
    assert!(readme.contains("CONTINUE_ASYNC"));
    assert!(readme.contains("source-level evidence only"));
    assert!(readme.contains("remain unrun/owner-required"));

    let notes = repo_file("RELEASE_NOTES.md");
    assert!(notes.contains("## v0.28.0"));
    assert!(notes.contains("url-reputation-runtime-check.md"));
    assert!(notes.contains("kasumi-reputation"));
    assert!(notes.contains("source-level evidence only"));
    assert!(notes.contains("unrun/owner-required"));

    let threat_model = repo_file("docs/connection-safety-threat-model.md");
    assert!(threat_model.contains(&format!("v{version}")));
    assert!(threat_model.contains("URL reputation and threat feeds"));
    assert!(threat_model.contains("url-reputation-runtime-check.md"));
    assert!(threat_model.contains("kasumi-reputation"));

    let connection_checklist = repo_file("docs/verification/connection-safety-runtime-check.md");
    assert!(connection_checklist.contains(&format!("v{version}")));
    assert!(connection_checklist.contains("url-reputation-runtime-check.md"));
    assert!(connection_checklist.contains("unrun/owner-required"));

    let agents = repo_file("AGENTS.md");
    assert!(agents.contains(&format!("version = \"{version}\"")));
    let installer = repo_file("installer/kasumi-browser.nsi");
    assert!(installer.contains(&format!("!define APPVERSION \"{version}\"")));
}

#[test]
fn chrome_settings_docs_and_roadmap_couple_to_release() {
    // Source-string coupling checks only: these assertions pin documentation
    // wording, links, and the source-level/unrun evidence boundary. They are
    // not live CEF runtime verification.
    let cargo_toml = repo_file("Cargo.toml");
    let version = cargo_toml_package_version(&cargo_toml);
    assert_eq!(version, PACKAGE_VERSION, "package version must be current");

    let checklist = repo_file("docs/verification/chrome-settings-runtime-check.md");
    for needle in [
        "Chrome settings and diagnostics runtime check",
        "Unrun / owner-required",
        "No PASS claim is recorded",
        "source-level",
        "settings_access",
        "E07-REQ-01",
        "E07-REQ-02",
        "E07-REQ-03",
        "E07-REQ-04",
        "E07-REQ-05",
        "E07-REQ-06",
        "E07-REQ-07",
        "E07-REQ-08",
        "OKR-7",
        "INV-8",
        "chrome_pages.rs",
        "chrome://gpu",
        "chrome://settings",
        "chrome://extensions",
        "palette",
        "private",
        "Chrome profile",
        "Back",
        "chrome-settings-runtime-check.md",
        "v0.29.0",
    ] {
        assert!(
            checklist.contains(needle),
            "chrome settings runtime checklist missing {needle:?}"
        );
    }
    for row in 1..=9 {
        let prefix = format!("| {row} |");
        let line = checklist
            .lines()
            .find(|line| line.starts_with(&prefix))
            .unwrap_or_else(|| panic!("chrome settings checklist missing row {row}"));
        assert!(
            line.contains("Unrun / owner-required"),
            "chrome settings row {row} must stay unrun/owner-required: {line}"
        );
    }

    let roadmap = repo_file("ROADMAP.md");
    assert!(roadmap.contains(&format!("Current release line: **{version}**")));
    assert!(roadmap.contains("**In progress:** None."));
    assert!(roadmap.contains(
        "**Latest:** v0.29.0 delivers story [#53 Chromium settings and diagnostics pages open inside Kasumi](https://github.com/c4bo3l/kasumi-browser/issues/53)"
    ));
    assert!(roadmap.contains("chrome-settings-runtime-check.md"));
    assert!(!roadmap.contains("| Pending | P1 | Chrome settings access |"));
    assert!(!roadmap.contains("| Chrome settings access | v0.29.0 (in progress) |"));
    assert!(roadmap.contains(
        "Epic [#35](https://github.com/c4bo3l/kasumi-browser/issues/35) done (completion gate recorded)"
    ));
    let done_section = roadmap
        .split("## Done")
        .nth(1)
        .and_then(|rest| rest.split("## In progress").next())
        .expect("ROADMAP missing Done section");
    let done_row = done_section
        .lines()
        .find(|line| line.starts_with("| Chrome settings access | v0.29.0 |"))
        .expect("ROADMAP missing chrome settings done row in Done");
    assert!(done_row.contains("Story [#53]"));
    assert!(done_row.contains("done"));
    assert!(done_row.contains("Epic [#35]"));
    assert!(done_row.contains("done (completion gate recorded)"));
    assert!(done_row.contains("PR [#112]"));
    assert!(done_row.contains("unrun/owner-required"));
    assert!(done_row.contains("source-level"));
    assert!(done_row.contains("chrome-settings-runtime-check.md"));

    let readme = repo_file("README.md");
    assert!(readme.contains(&format!("Current version: **{version}**")));
    assert!(readme.contains("Chromium `chrome://` diagnostic pages"));
    assert!(readme.contains("docs/verification/chrome-settings-runtime-check.md"));
    assert!(readme.contains("unrun/owner-required"));
    assert!(readme.contains("source-level evidence only"));
    assert!(readme.contains("no installed Chrome profile is read"));
    assert!(readme.contains("chrome_pages.rs"));
    assert!(readme.contains("settings_access"));

    let notes = repo_file("RELEASE_NOTES.md");
    assert!(notes.contains("## v0.29.0"));
    assert!(notes.contains("chrome-settings-runtime-check.md"));
    assert!(notes.contains("chrome_pages.rs"));
    assert!(notes.contains("settings_access"));
    assert!(notes.contains("source-level evidence only"));
    assert!(notes.contains("unrun/owner-required"));

    let threat_model = repo_file("docs/connection-safety-threat-model.md");
    assert!(threat_model.contains(&format!("v{version}")));
    assert!(threat_model.contains("Chrome internal pages"));
    assert!(threat_model.contains("chrome-settings-runtime-check.md"));
    assert!(threat_model.contains("chrome_pages.rs"));

    let connection_checklist = repo_file("docs/verification/connection-safety-runtime-check.md");
    assert!(connection_checklist.contains(&format!("v{version}")));
    assert!(connection_checklist.contains("chrome-settings-runtime-check.md"));
    assert!(connection_checklist.contains("unrun/owner-required"));

    let agents = repo_file("AGENTS.md");
    assert!(agents.contains(&format!("version = \"{version}\"")));
    let installer = repo_file("installer/kasumi-browser.nsi");
    assert!(installer.contains(&format!("!define APPVERSION \"{version}\"")));
}
