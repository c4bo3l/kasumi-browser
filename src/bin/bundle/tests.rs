#[cfg(target_os = "macos")]
use super::{add_capture_usage_keys, insert_plist_string_key, xml_escape};
use super::{bundle_version, copy_optional_filter_assets};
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
