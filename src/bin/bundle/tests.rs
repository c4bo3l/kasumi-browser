#[cfg(target_os = "macos")]
use super::{add_capture_usage_keys, insert_plist_string_key, xml_escape};
use super::{
    bundle_version, codesign_sign_args, codesign_verify_args, copy_optional_filter_assets,
    framework_library_macho_files, signing_plan, verification_targets, HelperRole, SignTargetKind,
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
    assert!(installer.contains("RMDir /r \"$UserDataDir\""));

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
    assert!(installer.contains("RMDir /r \"$INSTDIR\""));
    // Uninstall keeps shortcuts/registry when program files cannot be removed.
    let uninstall_start = installer
        .find("Section \"Uninstall\"")
        .expect("uninstall section");
    let uninstall = &installer[uninstall_start..];
    assert!(uninstall.contains("IfErrors 0 un_files_removed"));
    assert!(uninstall.contains("Goto un_files_removed") || uninstall.contains("Abort"));
}

#[test]
fn documented_and_installer_versions_match_cargo_toml() {
    let cargo_toml = repo_file("Cargo.toml");
    assert!(cargo_toml.contains(&format!("version = \"{PACKAGE_VERSION}\"")));

    let agents = repo_file("AGENTS.md");
    assert!(agents.contains(&format!("version = \"{PACKAGE_VERSION}\"")));

    let readme = repo_file("README.md");
    assert!(readme.contains(&format!("Current version: **{PACKAGE_VERSION}**")));

    let release_notes = repo_file("RELEASE_NOTES.md");
    let latest_heading = release_notes
        .lines()
        .find(|line| line.starts_with("## v"))
        .unwrap_or_default();
    assert!(
        latest_heading.starts_with(&format!("## v{PACKAGE_VERSION}")),
        "latest release-notes heading was {latest_heading:?}, expected v{PACKAGE_VERSION}"
    );

    let installer = repo_file("installer/kasumi-browser.nsi");
    assert!(
        installer.contains(&format!("!define APPVERSION \"{PACKAGE_VERSION}\"")),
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
    assert!(makefile.contains("cp \"$(WINDOWS_RELEASE_DIR)/kasumi_browser_client.dll\" \"$(WINDOWS_RELEASE_DIR)/kasumi-browser.dll\""));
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
