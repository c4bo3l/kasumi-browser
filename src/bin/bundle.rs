include!("../sha256.rs");

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn validate_manifest_relative_path(relative: &str) -> Result<(), String> {
    if relative.is_empty() || relative.starts_with('/') || relative.contains('\\') {
        return Err(format!("invalid CEF runtime manifest path {relative:?}"));
    }
    if relative
        .split('/')
        .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return Err(format!(
            "un-normalized or escaping CEF runtime manifest path {relative:?}"
        ));
    }
    Ok(())
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn parse_macos_manifest(manifest: &str) -> Result<Vec<(String, String)>, String> {
    let mut entries = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for line in manifest.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut fields = line.split('|');
        let (Some(platform), Some(expected), Some(relative), None) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            return Err("malformed CEF runtime manifest entry".into());
        };
        if expected.len() != 64 || !expected.chars().all(|ch| ch.is_ascii_hexdigit()) {
            return Err(format!(
                "invalid CEF runtime manifest SHA-256 for {relative}"
            ));
        }
        validate_manifest_relative_path(relative)?;
        if platform != "macos-x86_64" {
            continue;
        }
        if !seen.insert(relative.to_string()) {
            return Err(format!(
                "duplicate CEF runtime manifest entry for {relative}"
            ));
        }
        entries.push((relative.to_string(), expected.to_ascii_lowercase()));
    }
    if entries.is_empty() {
        return Err("no pinned macOS CEF runtime entries were verified".into());
    }
    Ok(entries)
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn collect_bundled_framework_tree(
    framework_dir: &std::path::Path,
) -> Result<
    (
        std::collections::BTreeSet<String>,
        std::collections::BTreeSet<String>,
    ),
    String,
> {
    fn visit(
        dir: &std::path::Path,
        prefix: &str,
        files: &mut std::collections::BTreeSet<String>,
        dirs: &mut std::collections::BTreeSet<String>,
    ) -> Result<(), String> {
        let entries = std::fs::read_dir(dir).map_err(|error| {
            format!(
                "cannot read CEF framework directory {}: {error}",
                dir.display()
            )
        })?;
        for entry in entries {
            let entry = entry.map_err(|error| {
                format!(
                    "cannot read entry in CEF framework directory {}: {error}",
                    dir.display()
                )
            })?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                return Err(format!(
                    "non-UTF-8 entry name in CEF framework directory {}",
                    dir.display()
                ));
            };
            let path = entry.path();
            let relative = if prefix.is_empty() {
                name.to_string()
            } else {
                format!("{prefix}/{name}")
            };
            let metadata = std::fs::symlink_metadata(&path).map_err(|error| {
                format!(
                    "cannot inspect bundled CEF runtime entry {}: {error}",
                    path.display()
                )
            })?;
            if metadata.file_type().is_symlink() {
                return Err(format!(
                    "refusing symlink in bundled CEF framework tree: {}",
                    path.display()
                ));
            }
            if metadata.is_dir() {
                if prefix.is_empty() && name == "_CodeSignature" {
                    continue;
                }
                dirs.insert(relative.clone());
                visit(&path, &relative, files, dirs)?;
            } else if metadata.is_file() {
                if name == ".DS_Store" {
                    continue;
                }
                files.insert(relative);
            } else {
                return Err(format!(
                    "refusing non-regular bundled CEF runtime entry {}",
                    path.display()
                ));
            }
        }
        Ok(())
    }

    let mut files = std::collections::BTreeSet::new();
    let mut dirs = std::collections::BTreeSet::new();
    visit(framework_dir, "", &mut files, &mut dirs)?;
    Ok((files, dirs))
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn verify_framework_tree(
    framework_dir: &std::path::Path,
    entries: &[(String, String)],
) -> Result<(), String> {
    let metadata = std::fs::symlink_metadata(framework_dir).map_err(|error| {
        format!(
            "missing bundled CEF framework directory {}: {error}",
            framework_dir.display()
        )
    })?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(format!(
            "refusing symlinked or non-directory bundled CEF framework {}",
            framework_dir.display()
        ));
    }

    let mut expected_files = std::collections::BTreeSet::new();
    let mut expected_dirs = std::collections::BTreeSet::new();
    for (relative, _) in entries {
        validate_manifest_relative_path(relative)?;
        expected_files.insert(relative.clone());
        let parts: Vec<&str> = relative.split('/').collect();
        for depth in 1..parts.len() {
            expected_dirs.insert(parts[..depth].join("/"));
        }
    }

    let (actual_files, actual_dirs) = collect_bundled_framework_tree(framework_dir)?;
    if let Some(extra) = actual_files.difference(&expected_files).next() {
        return Err(format!(
            "unlisted bundled CEF runtime file {} under {}",
            extra,
            framework_dir.display()
        ));
    }
    if let Some(missing) = expected_files.difference(&actual_files).next() {
        return Err(format!(
            "missing bundled CEF runtime file {} under {}",
            missing,
            framework_dir.display()
        ));
    }
    if let Some(extra_dir) = actual_dirs.difference(&expected_dirs).next() {
        return Err(format!(
            "unexpected bundled CEF framework directory {} under {}",
            extra_dir,
            framework_dir.display()
        ));
    }

    for (relative, expected) in entries {
        let path = framework_dir.join(relative);
        let bytes = std::fs::read(&path).map_err(|error| {
            format!(
                "missing bundled CEF runtime file {}: {error}",
                path.display()
            )
        })?;
        let actual = sha256_hex(&bytes);
        if !actual.eq_ignore_ascii_case(expected) {
            return Err(format!(
                "bundled CEF runtime file {} SHA-256 {actual} does not match pinned {expected}",
                path.display()
            ));
        }
    }
    Ok(())
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn verify_framework_manifest(
    framework_dir: &std::path::Path,
    manifest: &str,
) -> Result<usize, String> {
    let entries = parse_macos_manifest(manifest)?;
    verify_framework_tree(framework_dir, &entries)?;
    Ok(entries.len())
}

/// Verify every pinned macOS CEF framework runtime file before code signing.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn verify_bundled_cef_framework(
    framework_dir: &std::path::Path,
) -> Result<(), Box<dyn std::error::Error>> {
    const MANIFEST: &str = include_str!("../../assets/cef-runtime.sha256");
    verify_framework_manifest(framework_dir, MANIFEST)
        .map(|_| ())
        .map_err(|error| -> Box<dyn std::error::Error> { error.into() })
}

/// Parse the package version at compile time so the bundle can never drift
/// from `Cargo.toml`.
#[allow(dead_code)]
fn bundle_version() -> Result<semver::Version, semver::Error> {
    semver::Version::parse(env!("CARGO_PKG_VERSION"))
}

/// Copy optional user-downloaded adblock filter lists next to the executable
/// so release builds can find `assets/filters` relative to the bundle.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn copy_optional_filter_assets(
    manifest_dir: &std::path::Path,
    executable_dir: &std::path::Path,
) -> std::io::Result<bool> {
    const ALLOWED_FILTER_FILES: [&str; 2] = ["easylist.txt", "easyprivacy.txt"];
    let filters = manifest_dir.join("assets/filters");
    let filter_metadata = match std::fs::symlink_metadata(&filters) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    if filter_metadata.file_type().is_symlink() || !filter_metadata.is_dir() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!(
                "refusing non-directory filter asset path {}",
                filters.display()
            ),
        ));
    }
    let destination = executable_dir.join("assets/filters");
    std::fs::create_dir_all(&destination)?;
    let mut copied = false;
    for entry in std::fs::read_dir(&filters)? {
        let entry = entry?;
        let path = entry.path();
        let metadata = std::fs::symlink_metadata(&path)?;
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!(
                    "refusing symlink or non-regular filter asset {}",
                    path.display()
                ),
            ));
        }
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if !ALLOWED_FILTER_FILES.contains(&name) {
            continue;
        }
        let destination_path = destination.join(name);
        if let Ok(metadata) = std::fs::symlink_metadata(&destination_path) {
            if metadata.file_type().is_symlink() || !metadata.is_file() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    format!("refusing filter destination {}", destination_path.display()),
                ));
            }
        }
        std::fs::copy(&path, &destination_path)?;
        copied = true;
    }
    Ok(copied)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(target_os = "macos")]
    {
        use std::path::PathBuf;

        use cef::build_util::mac::{bundle, BundleInfo};
        let target_root = std::env::var_os("CARGO_TARGET_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("target"));
        let target_dir = target_root.join("release");
        let output_dir = target_root.join("bundle");
        let executable = target_dir.join("kasumi-browser");
        if !executable.is_file() {
            return Err(format!(
                "missing release browser binary {}; run `cargo build --release` first",
                executable.display()
            )
            .into());
        }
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
        for key in [
            "NSScreenCaptureUsageDescription",
            "NSAudioCaptureUsageDescription",
            "CFBundleIconName",
        ] {
            if !contents.contains(&format!("<key>{key}</key>")) {
                return Err(format!(
                    "Info.plist is missing required key {key} after bundle generation"
                )
                .into());
            }
        }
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

        verify_bundled_cef_framework(
            &bundle_path.join("Contents/Frameworks/Chromium Embedded Framework.framework"),
        )?;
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

#[cfg(any(target_os = "macos", test))]
const BUNDLE_MAIN_ENTITLEMENTS: &str = "assets/macos/KasumiBrowser.entitlements";
#[cfg(any(target_os = "macos", test))]
const HELPER_ALLOW_JIT_ENTITLEMENTS: &str = "assets/macos/KasumiHelperAllowJit.entitlements";
#[cfg(any(target_os = "macos", test))]
const HELPER_EMPTY_ENTITLEMENTS: &str = "assets/macos/KasumiHelper.entitlements";
#[cfg(any(target_os = "macos", test))]
const CEF_FRAMEWORK_NAME: &str = "Chromium Embedded Framework.framework";

#[cfg(any(target_os = "macos", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HelperRole {
    Gpu,
    Renderer,
    Plugin,
    Alerts,
    Generic,
}

#[cfg(any(target_os = "macos", test))]
impl HelperRole {
    fn suffix(self) -> &'static str {
        match self {
            Self::Gpu => "Helper (GPU)",
            Self::Renderer => "Helper (Renderer)",
            Self::Plugin => "Helper (Plugin)",
            Self::Alerts => "Helper (Alerts)",
            Self::Generic => "Helper",
        }
    }

    fn entitlements_file(self) -> &'static str {
        match self {
            Self::Gpu | Self::Renderer => HELPER_ALLOW_JIT_ENTITLEMENTS,
            Self::Plugin | Self::Alerts | Self::Generic => HELPER_EMPTY_ENTITLEMENTS,
        }
    }
}

#[cfg(any(target_os = "macos", test))]
const HELPER_SIGN_ORDER: &[HelperRole] = &[
    HelperRole::Gpu,
    HelperRole::Renderer,
    HelperRole::Plugin,
    HelperRole::Alerts,
    HelperRole::Generic,
];

#[cfg(any(target_os = "macos", test))]
#[derive(Debug, Clone, PartialEq, Eq)]
enum SignTargetKind {
    FrameworkLibrary,
    FrameworkBundle,
    Helper(HelperRole),
    MainApp,
}

#[cfg(any(target_os = "macos", test))]
#[derive(Debug, Clone, PartialEq, Eq)]
struct SignTarget {
    path: std::path::PathBuf,
    entitlements: Option<std::path::PathBuf>,
    kind: SignTargetKind,
}

/// True for files carrying a Mach-O magic number (thin or fat, either byte
/// order). The framework `Libraries` directory also contains a JSON Vulkan ICD
/// file that codesign does not sign.
#[cfg(any(target_os = "macos", test))]
fn is_macho_file(path: &std::path::Path) -> bool {
    use std::io::Read;
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let mut magic = [0u8; 4];
    if file.read_exact(&mut magic).is_err() {
        return false;
    }
    matches!(
        u32::from_be_bytes(magic),
        0xfeed_face
            | 0xfeed_facf
            | 0xcefa_edfe
            | 0xcffa_edfe
            | 0xcafe_babe
            | 0xcafe_babf
            | 0xbeba_feca
            | 0xbfba_feca
    )
}

#[cfg(any(target_os = "macos", test))]
fn framework_library_macho_files(
    framework_dir: &std::path::Path,
) -> Result<Vec<std::path::PathBuf>, String> {
    let libraries = framework_dir.join("Libraries");
    let entries = std::fs::read_dir(&libraries).map_err(|error| {
        format!(
            "cannot read CEF framework Libraries directory {}: {error}",
            libraries.display()
        )
    })?;
    let mut files = Vec::new();
    for entry in entries {
        let entry = entry
            .map_err(|error| format!("cannot read entry in {}: {error}", libraries.display()))?;
        let path = entry.path();
        if path.is_file() && is_macho_file(&path) {
            files.push(path);
        }
    }
    files.sort();
    Ok(files)
}

/// Build the inside-out signing plan: framework Libraries Mach-O files, the
/// framework bundle, each helper app with its role entitlements, then the main
/// app with its camera/audio-input entitlements.
#[cfg(any(target_os = "macos", test))]
fn signing_plan(
    bundle_path: &std::path::Path,
    manifest_dir: &std::path::Path,
) -> Result<Vec<SignTarget>, String> {
    let main_name = bundle_path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .filter(|stem| !stem.is_empty())
        .ok_or_else(|| format!("cannot derive app name from {}", bundle_path.display()))?;
    let frameworks_dir = bundle_path.join("Contents/Frameworks");
    let framework_bundle = frameworks_dir.join(CEF_FRAMEWORK_NAME);
    let framework_binary = framework_bundle.join("Chromium Embedded Framework");
    if !framework_binary.is_file() {
        return Err(format!(
            "CEF framework binary is missing: {}",
            framework_binary.display()
        ));
    }

    let mut targets = Vec::new();
    for library in framework_library_macho_files(&framework_bundle)? {
        targets.push(SignTarget {
            path: library,
            entitlements: None,
            kind: SignTargetKind::FrameworkLibrary,
        });
    }
    targets.push(SignTarget {
        path: framework_bundle,
        entitlements: None,
        kind: SignTargetKind::FrameworkBundle,
    });

    for role in HELPER_SIGN_ORDER {
        let helper_app = frameworks_dir.join(format!("{main_name} {}.app", role.suffix()));
        if !helper_app.is_dir() {
            return Err(format!(
                "CEF helper app is missing: {}",
                helper_app.display()
            ));
        }
        let entitlements = manifest_dir.join(role.entitlements_file());
        if !entitlements.is_file() {
            return Err(format!(
                "helper entitlements file is missing: {}",
                entitlements.display()
            ));
        }
        targets.push(SignTarget {
            path: helper_app,
            entitlements: Some(entitlements),
            kind: SignTargetKind::Helper(*role),
        });
    }

    let main_entitlements = manifest_dir.join(BUNDLE_MAIN_ENTITLEMENTS);
    if !main_entitlements.is_file() {
        return Err(format!(
            "main app entitlements file is missing: {}",
            main_entitlements.display()
        ));
    }
    targets.push(SignTarget {
        path: bundle_path.to_path_buf(),
        entitlements: Some(main_entitlements),
        kind: SignTargetKind::MainApp,
    });

    Ok(targets)
}

/// Targets checked with `codesign --verify --deep --strict`: the main app and
/// every helper bundle. Framework libraries are covered by the app's deep
/// verification and were signed first.
#[cfg(any(target_os = "macos", test))]
fn verification_targets(targets: &[SignTarget]) -> impl Iterator<Item = &SignTarget> {
    targets.iter().filter(|target| {
        matches!(
            target.kind,
            SignTargetKind::MainApp | SignTargetKind::Helper(_)
        )
    })
}

#[cfg(any(target_os = "macos", test))]
fn codesign_sign_args(
    identity: Option<&str>,
    entitlements: Option<&std::path::Path>,
    target: &std::path::Path,
) -> Vec<std::ffi::OsString> {
    let mut args: Vec<std::ffi::OsString> = vec![
        "--force".into(),
        "--sign".into(),
        identity.unwrap_or("-").into(),
    ];
    if identity.is_some() {
        args.push("--options".into());
        args.push("runtime".into());
        args.push("--timestamp".into());
    }
    if let Some(entitlements) = entitlements {
        args.push("--entitlements".into());
        args.push(entitlements.as_os_str().to_os_string());
    }
    args.push(target.as_os_str().to_os_string());
    args
}

#[cfg(any(target_os = "macos", test))]
fn codesign_verify_args(target: &std::path::Path) -> Vec<std::ffi::OsString> {
    vec![
        "--verify".into(),
        "--deep".into(),
        "--strict".into(),
        target.as_os_str().to_os_string(),
    ]
}

#[cfg(any(target_os = "macos", test))]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn run_codesign(args: &[std::ffi::OsString], action: &str) -> Result<(), String> {
    let output = std::process::Command::new("codesign")
        .args(args)
        .output()
        .map_err(|error| format!("failed to run codesign for {action}: {error}"))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "codesign {action} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }
}

/// Sign the generated app inside-out without `--deep`. Ad-hoc signing is the
/// development default; per-role entitlements always apply. Set
/// `CODESIGN_IDENTITY` to a Developer ID Application identity to add hardened
/// runtime and secure timestamps for release signing. Any signing or
/// verification failure aborts the bundle.
#[cfg(target_os = "macos")]
fn sign_bundle(bundle_path: &std::path::Path) -> Result<(), Box<dyn std::error::Error>> {
    let manifest_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let identity = std::env::var("CODESIGN_IDENTITY")
        .ok()
        .filter(|value| !value.trim().is_empty());
    let signer = identity.as_deref().unwrap_or("-");
    let label = if identity.is_some() { signer } else { "ad-hoc" };
    let targets = signing_plan(bundle_path, &manifest_dir)?;

    for target in &targets {
        let args = codesign_sign_args(
            identity.as_deref(),
            target.entitlements.as_deref(),
            &target.path,
        );
        println!("Signing {} as {}...", target.path.display(), label);
        run_codesign(&args, &format!("signing {}", target.path.display()))?;
    }

    for target in verification_targets(&targets) {
        let args = codesign_verify_args(&target.path);
        run_codesign(&args, &format!("verifying {}", target.path.display()))?;
    }
    println!("Verified code signatures for the app and all helpers");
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
