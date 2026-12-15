/// Parse the package version at compile time so the bundle can never drift
/// from `Cargo.toml`.
#[allow(dead_code)]
fn bundle_version() -> Result<semver::Version, semver::Error> {
    semver::Version::parse(env!("CARGO_PKG_VERSION"))
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(target_os = "macos")]
    {
        use std::path::PathBuf;

        use cef::build_util::mac::{bundle, BundleInfo};
        let target_dir = PathBuf::from("target/release");
        let output_dir = PathBuf::from("target/bundle");
        std::fs::create_dir_all(&output_dir)?;

        let resources_path = Some(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("assets/icons"));
        let version =
            bundle_version().map_err(|error| format!("invalid CARGO_PKG_VERSION: {error}"))?;
        let bundle_info = BundleInfo::new(
            "KasumiBrowser",
            "com.kasumi.browser",
            "KasumiBrowser",
            "en",
            version,
        );

        println!("Bundling kasumi-browser.app for macOS...");
        let bundle_path = bundle(
            &output_dir,
            &target_dir,
            "kasumi-browser",
            "kasumi-browser",
            resources_path,
            bundle_info,
        )?;

        // cef::build_util generates camera and microphone usage descriptions,
        // but Chromium's macOS screen/audio capture also needs these TCC keys.
        // Without them getDisplayMedia cannot offer second screens, windows,
        // or system audio even after the native Kasumi prompt is allowed.
        let info_plist = bundle_path.join("Contents/Info.plist");
        let contents = std::fs::read_to_string(&info_plist)?;
        let contents = add_capture_usage_keys(&contents);
        // CEF's helper writes `CFBundleIconFile`, but macOS also consults
        // `CFBundleIconName` when resolving the Dock/Finder icon. Declaring both
        // keeps unsigned development bundles from falling back to a generic icon.
        let contents = insert_plist_string_key(&contents, "CFBundleIconName", "kasumi-browser");
        std::fs::write(&info_plist, contents)?;

        // Chromium runs capture work in helper apps. macOS may attribute a TCC
        // check to the helper's bundle rather than the main app, so every helper
        // needs the same screen/audio usage descriptions or the request can be
        // denied without a useful prompt.
        let frameworks = bundle_path.join("Contents/Frameworks");
        if let Ok(entries) = std::fs::read_dir(frameworks) {
            for entry in entries.flatten() {
                let helper = entry.path();
                if helper.extension().and_then(|ext| ext.to_str()) != Some("app") {
                    continue;
                }
                let helper_plist = helper.join("Contents/Info.plist");
                if !helper_plist.is_file() {
                    continue;
                }
                let contents = std::fs::read_to_string(&helper_plist)?;
                std::fs::write(&helper_plist, add_capture_usage_keys(&contents))?;
            }
        }

        sign_bundle(&bundle_path)?;

        println!(
            "Successfully generated application bundle: {}",
            bundle_path.display()
        );
    }

    #[cfg(not(target_os = "macos"))]
    {
        println!("App bundling is primarily required on macOS. On this platform, run target/release/kasumi-browser directly.");
    }

    Ok(())
}

/// Add the screen and system-audio usage descriptions required by Chromium's
/// macOS capture path. CEF only generates camera/microphone keys, and macOS may
/// attribute the TCC check to the main app or any helper app.
#[cfg(target_os = "macos")]
fn add_capture_usage_keys(contents: &str) -> String {
    let contents = insert_plist_string_key(
        contents,
        "NSScreenCaptureUsageDescription",
        "Kasumi Browser needs screen recording access so web apps can share a screen, window, or tab when you choose to present.",
    );
    insert_plist_string_key(
        &contents,
        "NSAudioCaptureUsageDescription",
        "Kasumi Browser needs system audio access so web apps can share computer audio when you choose to present.",
    )
}

/// Sign the generated app. Ad-hoc signing is the development default because
/// macOS will not reliably present Camera/Microphone TCC prompts for an
/// unsigned bundle. Set `CODESIGN_IDENTITY` to a Developer ID Application
/// identity for release signing; the camera/audio entitlements are added for
/// hardened-runtime builds.
#[cfg(target_os = "macos")]
fn sign_bundle(bundle_path: &std::path::Path) -> Result<(), Box<dyn std::error::Error>> {
    let identity = std::env::var("CODESIGN_IDENTITY")
        .ok()
        .filter(|value| !value.trim().is_empty());
    let signer = identity.as_deref().unwrap_or("-");

    let mut command = std::process::Command::new("codesign");
    command
        .arg("--force")
        .arg("--deep")
        .arg("--sign")
        .arg(signer);

    if identity.is_some() {
        command.arg("--options").arg("runtime");
        command.arg("--timestamp");
        let entitlements = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("assets/macos/KasumiBrowser.entitlements");
        if entitlements.is_file() {
            command.arg("--entitlements").arg(entitlements);
        }
    }

    command.arg(bundle_path);
    println!(
        "Signing {} as {}...",
        bundle_path.display(),
        if identity.is_some() { signer } else { "ad-hoc" }
    );
    let output = command.output()?;
    if !output.status.success() {
        return Err(format!(
            "codesign failed: {}",
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }
    Ok(())
}

/// Add a string-valued Info.plist key unless it is already present.
///
/// The CEF bundle helper writes a small XML plist and does not expose a way to
/// add arbitrary keys, so this keeps the generated file intact and appends only
/// the missing TCC descriptions before its final `</dict>`.
#[cfg(target_os = "macos")]
fn insert_plist_string_key(contents: &str, key: &str, value: &str) -> String {
    let key_tag = format!("<key>{key}</key>");
    if contents.contains(&key_tag) {
        return contents.to_owned();
    }
    let Some(dict_close) = contents.rfind("</dict>") else {
        return contents.to_owned();
    };

    let mut updated = String::with_capacity(contents.len() + key_tag.len() + value.len() + 32);
    updated.push_str(&contents[..dict_close]);
    updated.push('\t');
    updated.push_str(&key_tag);
    updated.push('\n');
    updated.push_str("\t<string>");
    updated.push_str(&xml_escape(value));
    updated.push_str("</string>\n");
    updated.push_str(&contents[dict_close..]);
    updated
}

#[cfg(target_os = "macos")]
fn xml_escape(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&apos;"),
            _ => escaped.push(ch),
        }
    }
    escaped
}

#[cfg(test)]
mod tests {
    use super::bundle_version;
    #[cfg(target_os = "macos")]
    use super::{add_capture_usage_keys, insert_plist_string_key, xml_escape};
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
        assert!(installer.contains("WriteRegStr HKLM \"${UNINSTALLKEY}\" \"UninstallString\" '\"$INSTDIR\\Uninstall.exe\"'"));
        assert!(installer.contains("MessageBox MB_YESNO"));
        assert!(installer.contains("RMDir /r \"$UserDataDir\""));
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
        let plist =
            "<dict>\n\t<key>NSCameraUsageDescription</key>\n\t<string>Camera</string>\n</dict>";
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
}
