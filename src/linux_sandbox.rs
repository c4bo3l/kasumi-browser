//! Linux CEF sandbox readiness decision logic and probes.
//!
//! Chromium on Linux can sandbox helpers either through unprivileged user
//! namespaces or through a root-owned mode-4755 `chrome-sandbox` helper beside
//! the executable. This module evaluates positive evidence for the namespace
//! path first and otherwise requires a valid helper, failing closed with
//! actionable remediation instead of ever running unsandboxed.

use std::path::{Path, PathBuf};

/// User-facing reason when Linux support is disabled in the current release.
pub const LINUX_SUPPORT_UNAVAILABLE: &str =
    "Linux support is not available yet; Kasumi currently supports macOS and Windows, and Linux support is planned for a future release.";

/// Fail-closed launch gate for the Linux target.
///
/// Linux support is deferred until manual Linux verification can be performed.
/// The sandbox preflight, staging, and X11/XWayland groundwork remains compiled
/// and tested for a future release, but every Linux browser-main launch stops
/// here before CEF initializes.
pub fn linux_support_gate() -> Result<(), String> {
    Err(LINUX_SUPPORT_UNAVAILABLE.to_string())
}

/// Evidence from the Linux sysctls that control unprivileged user namespaces.
///
/// `None` means the sysctl was missing or unreadable, which is treated as
/// blocking evidence (fail closed).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct UsernsEvidence {
    /// `/proc/sys/user/max_user_namespaces`
    pub max_user_namespaces: Option<u32>,
    /// `/proc/sys/kernel/unprivileged_userns_clone` (Debian/Ubuntu kernels)
    pub unprivileged_userns_clone: Option<bool>,
    /// `/proc/sys/kernel/apparmor_restrict_unprivileged_userns` (Ubuntu 24.04+)
    pub apparmor_restrict_unprivileged_userns: Option<bool>,
}

/// Metadata for the `chrome-sandbox` helper beside the executable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HelperMetadata {
    pub symlink: bool,
    pub is_file: bool,
    pub uid: u32,
    pub gid: u32,
    pub mode: u32,
}

/// Which Linux sandbox mechanism the host satisfies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinuxSandboxMechanism {
    UserNamespaces,
    ChromeSandboxHelper,
}

impl LinuxSandboxMechanism {
    /// Human-readable mechanism label for startup logging and docs.
    pub fn label(self) -> &'static str {
        match self {
            Self::UserNamespaces => "unprivileged user namespaces",
            Self::ChromeSandboxHelper => "chrome-sandbox helper (root:root 4755)",
        }
    }
}

/// Return the `chrome-sandbox` path beside `exe`.
pub fn helper_path_beside_exe(exe: &Path) -> PathBuf {
    match exe.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir.join("chrome-sandbox"),
        _ => PathBuf::from("chrome-sandbox"),
    }
}

/// Positive evidence for unprivileged user namespaces without blockers.
///
/// A host accepts the namespace sandbox only when at least one positive sysctl
/// evidence source is present (`max_user_namespaces > 0` or
/// `unprivileged_userns_clone == 1`) and no blocker is set
/// (`max_user_namespaces == 0`, `unprivileged_userns_clone == 0`, or
/// `apparmor_restrict_unprivileged_userns == 1`). Missing evidence is blocked.
fn userns_blocker(userns: &UsernsEvidence) -> Option<String> {
    let mut blockers = Vec::new();
    if userns.max_user_namespaces == Some(0) {
        blockers.push("user.max_user_namespaces=0".to_string());
    }
    if userns.unprivileged_userns_clone == Some(false) {
        blockers.push("kernel.unprivileged_userns_clone=0".to_string());
    }
    if userns.apparmor_restrict_unprivileged_userns == Some(true) {
        blockers.push("kernel.apparmor_restrict_unprivileged_userns=1".to_string());
    }
    if !blockers.is_empty() {
        return Some(blockers.join(", "));
    }

    let positive_max = userns.max_user_namespaces.is_some_and(|value| value > 0);
    let positive_clone = userns.unprivileged_userns_clone == Some(true);
    if positive_max || positive_clone {
        None
    } else {
        Some("no readable unprivileged user-namespace sysctl evidence".to_string())
    }
}

fn helper_defect(helper: &HelperMetadata) -> Option<String> {
    if helper.symlink {
        return Some("is a symlink".to_string());
    }
    if !helper.is_file {
        return Some("is not a regular file".to_string());
    }
    if helper.uid != 0 {
        return Some(format!("is owned by uid {} (must be root)", helper.uid));
    }
    if helper.gid != 0 {
        return Some(format!("is owned by gid {} (must be root)", helper.gid));
    }
    let mode = helper.mode & 0o7777;
    if mode != 0o4755 {
        return Some(format!("has mode {:04o} (must be 4755)", mode));
    }
    None
}

/// Decide whether the host can run CEF sandboxed.
///
/// Prefers permitted unprivileged user namespaces (valid even when the helper
/// is absent or invalid). Otherwise requires `helper` to be a regular
/// non-symlink file owned by uid 0 and gid 0 (`root:root`) with mode 4755. Any
/// failure returns a remediation error naming the helper path, the blocking
/// sysctl, and the commands to fix ownership/mode or enable user namespaces.
pub fn evaluate_linux_sandbox(
    userns: &UsernsEvidence,
    helper: Option<&HelperMetadata>,
    helper_path: &Path,
) -> Result<LinuxSandboxMechanism, String> {
    let blocker = match userns_blocker(userns) {
        None => return Ok(LinuxSandboxMechanism::UserNamespaces),
        Some(blocker) => blocker,
    };

    let defect = match helper {
        Some(metadata) => match helper_defect(metadata) {
            None => return Ok(LinuxSandboxMechanism::ChromeSandboxHelper),
            Some(defect) => defect,
        },
        None => "is missing".to_string(),
    };

    let path = helper_path.display();
    Err(format!(
        "Linux CEF sandbox unavailable: unprivileged user namespaces are blocked ({blocker}) and chrome-sandbox helper {path} {defect}. \
         Remediation: run `sudo chown root:root {path} && sudo chmod 4755 {path}` or enable unprivileged user namespaces \
         (for example `sudo sysctl -w kernel.unprivileged_userns_clone=1`, \
         `sudo sysctl -w kernel.apparmor_restrict_unprivileged_userns=0`, or \
         `sudo sysctl -w user.max_user_namespaces=65536` as appropriate for this host). \
         Kasumi never falls back to an unsandboxed launch."
    ))
}

#[cfg(target_os = "linux")]
fn read_u32_sysctl(path: &str) -> Option<u32> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|value| value.trim().parse::<u32>().ok())
}

#[cfg(target_os = "linux")]
fn read_bool_sysctl(path: &str) -> Option<bool> {
    match std::fs::read_to_string(path).ok()?.trim() {
        "1" => Some(true),
        "0" => Some(false),
        _ => None,
    }
}

/// Read the Linux user-namespace sysctls. Missing or unreadable files map to
/// `None` and are treated as blocking evidence.
#[cfg(target_os = "linux")]
pub fn probe_userns_evidence() -> UsernsEvidence {
    UsernsEvidence {
        max_user_namespaces: read_u32_sysctl("/proc/sys/user/max_user_namespaces"),
        unprivileged_userns_clone: read_bool_sysctl("/proc/sys/kernel/unprivileged_userns_clone"),
        apparmor_restrict_unprivileged_userns: read_bool_sysctl(
            "/proc/sys/kernel/apparmor_restrict_unprivileged_userns",
        ),
    }
}

/// Inspect `path` with `symlink_metadata` so symlinked helpers are detected
/// and rejected rather than followed.
#[cfg(target_os = "linux")]
pub fn probe_helper_metadata(path: &Path) -> Option<HelperMetadata> {
    use std::os::unix::fs::MetadataExt;

    let metadata = std::fs::symlink_metadata(path).ok()?;
    let file_type = metadata.file_type();
    Some(HelperMetadata {
        symlink: file_type.is_symlink(),
        is_file: file_type.is_file(),
        uid: metadata.uid(),
        gid: metadata.gid(),
        mode: metadata.mode(),
    })
}

/// Preflight the Linux sandbox in the main browser process before
/// `cef::initialize()`. Returns the mechanism Kasumi expects to use or a
/// remediation error; callers must fail closed on `Err`.
#[cfg(target_os = "linux")]
pub fn preflight_linux_sandbox() -> Result<LinuxSandboxMechanism, String> {
    let exe = std::env::current_exe().map_err(|error| {
        format!("cannot resolve current executable for Linux sandbox preflight: {error}")
    })?;
    let helper_path = helper_path_beside_exe(&exe);
    let userns = probe_userns_evidence();
    let helper = probe_helper_metadata(&helper_path);
    evaluate_linux_sandbox(&userns, helper.as_ref(), &helper_path)
}

#[cfg(test)]
mod tests {
    use super::{
        evaluate_linux_sandbox, helper_path_beside_exe, HelperMetadata, LinuxSandboxMechanism,
        UsernsEvidence,
    };
    use std::path::Path;

    fn valid_helper() -> HelperMetadata {
        HelperMetadata {
            symlink: false,
            is_file: true,
            uid: 0,
            gid: 0,
            mode: 0o4755,
        }
    }

    fn allowed_userns() -> UsernsEvidence {
        UsernsEvidence {
            max_user_namespaces: Some(65536),
            unprivileged_userns_clone: None,
            apparmor_restrict_unprivileged_userns: None,
        }
    }

    fn blocked_userns() -> UsernsEvidence {
        UsernsEvidence {
            max_user_namespaces: Some(0),
            unprivileged_userns_clone: None,
            apparmor_restrict_unprivileged_userns: None,
        }
    }

    #[test]
    fn launch_gate_reports_linux_support_unavailable() {
        let error = super::linux_support_gate().expect_err("Linux gate must fail closed");
        assert!(error.contains("Linux support is not available yet"));
        assert!(error.contains("planned for a future release"));
    }

    #[test]
    fn helper_path_sits_beside_the_executable() {
        assert_eq!(
            helper_path_beside_exe(Path::new("/opt/kasumi/kasumi-browser")),
            Path::new("/opt/kasumi/chrome-sandbox")
        );
        assert_eq!(
            helper_path_beside_exe(Path::new("kasumi-browser")),
            Path::new("chrome-sandbox")
        );
    }

    #[test]
    fn mechanism_labels_name_the_active_path() {
        assert!(LinuxSandboxMechanism::UserNamespaces
            .label()
            .contains("user namespaces"));
        let helper = LinuxSandboxMechanism::ChromeSandboxHelper.label();
        assert!(helper.contains("chrome-sandbox"));
        assert!(helper.contains("4755"));
    }

    #[test]
    fn user_namespaces_are_accepted_on_positive_evidence_even_without_helper() {
        let path = Path::new("/opt/kasumi/chrome-sandbox");
        assert_eq!(
            evaluate_linux_sandbox(&allowed_userns(), None, path),
            Ok(LinuxSandboxMechanism::UserNamespaces)
        );

        // Positive evidence from the Debian/Ubuntu clone sysctl alone.
        let clone = UsernsEvidence {
            max_user_namespaces: None,
            unprivileged_userns_clone: Some(true),
            apparmor_restrict_unprivileged_userns: Some(false),
        };
        assert_eq!(
            evaluate_linux_sandbox(&clone, None, path),
            Ok(LinuxSandboxMechanism::UserNamespaces)
        );

        // An invalid helper does not block the permitted namespace path.
        let broken = HelperMetadata {
            symlink: true,
            is_file: false,
            uid: 1000,
            gid: 1000,
            mode: 0o0644,
        };
        assert_eq!(
            evaluate_linux_sandbox(&allowed_userns(), Some(&broken), path),
            Ok(LinuxSandboxMechanism::UserNamespaces)
        );
    }

    #[test]
    fn user_namespaces_require_positive_evidence_when_sysctls_are_missing() {
        let path = Path::new("/opt/kasumi/chrome-sandbox");
        let empty = UsernsEvidence::default();
        let error =
            evaluate_linux_sandbox(&empty, None, path).expect_err("missing evidence blocks");
        assert!(
            error.contains("missing")
                || error.contains("unreadable")
                || error.contains("no readable")
        );
        assert!(error.contains("/opt/kasumi/chrome-sandbox"));
        assert!(!error.contains("user.max_user_namespaces=0"));

        // A zero max alone is not positive evidence.
        let zero = UsernsEvidence {
            max_user_namespaces: Some(0),
            unprivileged_userns_clone: None,
            apparmor_restrict_unprivileged_userns: None,
        };
        let error = evaluate_linux_sandbox(&zero, None, path).expect_err("zero max blocks");
        assert!(error.contains("user.max_user_namespaces=0"));
    }

    #[test]
    fn each_sysctl_blocker_rejects_user_namespaces() {
        let path = Path::new("/opt/kasumi/chrome-sandbox");

        let clone_disabled = UsernsEvidence {
            max_user_namespaces: Some(65536),
            unprivileged_userns_clone: Some(false),
            apparmor_restrict_unprivileged_userns: None,
        };
        let error =
            evaluate_linux_sandbox(&clone_disabled, None, path).expect_err("clone=0 blocks");
        assert!(error.contains("kernel.unprivileged_userns_clone=0"));

        let apparmor_restricted = UsernsEvidence {
            max_user_namespaces: Some(65536),
            unprivileged_userns_clone: Some(true),
            apparmor_restrict_unprivileged_userns: Some(true),
        };
        let error = evaluate_linux_sandbox(&apparmor_restricted, None, path)
            .expect_err("AppArmor userns restriction blocks");
        assert!(error.contains("kernel.apparmor_restrict_unprivileged_userns=1"));

        let zero_max = UsernsEvidence {
            max_user_namespaces: Some(0),
            unprivileged_userns_clone: Some(true),
            apparmor_restrict_unprivileged_userns: None,
        };
        let error = evaluate_linux_sandbox(&zero_max, None, path)
            .expect_err("max_user_namespaces=0 blocks even with clone=1");
        assert!(error.contains("user.max_user_namespaces=0"));
    }

    #[test]
    fn valid_helper_is_accepted_when_user_namespaces_are_blocked() {
        let path = Path::new("/opt/kasumi/chrome-sandbox");
        assert_eq!(
            evaluate_linux_sandbox(&blocked_userns(), Some(&valid_helper()), path),
            Ok(LinuxSandboxMechanism::ChromeSandboxHelper)
        );
    }

    #[test]
    fn missing_or_invalid_helper_fails_closed_with_remediation() {
        let path = Path::new("/opt/kasumi/chrome-sandbox");
        let matrix: Vec<(Option<HelperMetadata>, &str)> = vec![
            (None, "is missing"),
            (
                Some(HelperMetadata {
                    symlink: true,
                    is_file: true,
                    uid: 0,
                    gid: 0,
                    mode: 0o4755,
                }),
                "is a symlink",
            ),
            (
                Some(HelperMetadata {
                    symlink: false,
                    is_file: false,
                    uid: 0,
                    gid: 0,
                    mode: 0o4755,
                }),
                "is not a regular file",
            ),
            (
                Some(HelperMetadata {
                    symlink: false,
                    is_file: true,
                    uid: 1000,
                    gid: 0,
                    mode: 0o4755,
                }),
                "owned by uid 1000",
            ),
            (
                Some(HelperMetadata {
                    symlink: false,
                    is_file: true,
                    uid: 0,
                    gid: 1000,
                    mode: 0o4755,
                }),
                "owned by gid 1000",
            ),
            (
                Some(HelperMetadata {
                    symlink: false,
                    is_file: true,
                    uid: 0,
                    gid: 0,
                    mode: 0o0755,
                }),
                "has mode 0755",
            ),
            (
                Some(HelperMetadata {
                    symlink: false,
                    is_file: true,
                    uid: 0,
                    gid: 0,
                    mode: 0o4754,
                }),
                "has mode 4754",
            ),
        ];

        for (helper, defect) in matrix {
            let error = evaluate_linux_sandbox(&blocked_userns(), helper.as_ref(), path)
                .expect_err("invalid helper must fail closed");
            assert!(
                error.contains("chrome-sandbox helper /opt/kasumi/chrome-sandbox"),
                "{error}"
            );
            assert!(error.contains(defect), "expected {defect:?} in {error:?}");
            assert!(error.contains("user.max_user_namespaces=0"), "{error}");
            assert!(
                error.contains(
                    "sudo chown root:root /opt/kasumi/chrome-sandbox && sudo chmod 4755 /opt/kasumi/chrome-sandbox"
                ),
                "{error}"
            );
            assert!(
                error.contains("enable unprivileged user namespaces"),
                "{error}"
            );
            assert!(error.contains("never falls back"), "{error}");
        }
    }
}
