/// Parse the package version at compile time so the bundle can never drift
/// from `Cargo.toml`.
#[allow(dead_code)]
fn bundle_version() -> Result<semver::Version, semver::Error> {
    semver::Version::parse(env!("CARGO_PKG_VERSION"))
}

/// Copy optional user-downloaded adblock filter lists next to the executable
/// so release builds can find `assets/filters` relative to the bundle.
fn copy_optional_filter_assets(
    manifest_dir: &std::path::Path,
    executable_dir: &std::path::Path,
) -> std::io::Result<bool> {
    let filters = manifest_dir.join("assets/filters");
    if !filters.is_dir() {
        return Ok(false);
    }
    let destination = executable_dir.join("assets/filters");
    std::fs::create_dir_all(&destination)?;
    let mut copied = false;
    for entry in std::fs::read_dir(&filters)? {
        let entry = entry?;
        let path = entry.path();
        if !path.is_file() || path.extension().and_then(|ext| ext.to_str()) != Some("txt") {
            continue;
        }
        let Some(name) = path.file_name() else {
            continue;
        };
        std::fs::copy(&path, destination.join(name))?;
        copied = true;
    }
    Ok(copied)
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

        let executable_dir = bundle_path.join("Contents/MacOS");
        if copy_optional_filter_assets(
            &std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")),
            &executable_dir,
        )? {
            println!("Copied optional adblock filter lists into the app bundle");
        }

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
#[path = "bundle/tests.rs"]
mod tests;
