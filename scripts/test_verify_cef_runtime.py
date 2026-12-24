#!/usr/bin/env python3
"""Negative and positive tests for scripts/verify-cef-runtime.py and staging."""

from __future__ import annotations

import hashlib
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
VERIFIER = REPO / "scripts" / "verify-cef-runtime.py"
MACOS_FRAMEWORK = "Chromium Embedded Framework.framework"

MACOS_FILES = {
    "Chromium Embedded Framework": b"framework-binary",
    "Libraries/libcef_sandbox.dylib": b"sandbox-dylib",
    "Libraries/vk_swiftshader_icd.json": b"{}",
    "Resources/icudtl.dat": b"icudtl",
    "Resources/Info.plist": b"<plist/>",
    "Resources/en.lproj/locale.pak": b"en-locale",
    "Resources/en_GB.lproj/locale.pak": b"gb-locale",
}
WINDOWS_FILES = {
    "bootstrap.exe": b"bootstrap",
    "libcef.dll": b"libcef",
    "chrome_elf.dll": b"chrome-elf",
    "chrome_100_percent.pak": b"pak100",
    "chrome_200_percent.pak": b"pak200",
    "resources.pak": b"pakres",
    "icudtl.dat": b"icudtl",
    "v8_context_snapshot.bin": b"v8",
    "d3dcompiler_47.dll": b"d3d",
    "vulkan-1.dll": b"vulkan",
    "vk_swiftshader.dll": b"swiftshader",
    "vk_swiftshader_icd.json": b"{\"file_format_version\":\"1.0.0\"}",
    "dxcompiler.dll": b"dxcompiler",
    "locales/af.pak": b"af",
    "locales/en-US.pak": b"en",
}
LINUX_DIST_FILES = {
    "Release/libcef.so": b"libcef",
    "Release/chrome-sandbox": b"sandbox",
    "Release/v8_context_snapshot.bin": b"v8",
    "Resources/icudtl.dat": b"icudtl",
    "Resources/chrome_100_percent.pak": b"pak100",
    "Resources/chrome_200_percent.pak": b"pak200",
    "Resources/resources.pak": b"pakres",
    "Resources/locales/af.pak": b"af",
    "Resources/locales/en-US.pak": b"en",
    "Release/libvk_swiftshader.so": b"swiftshader",
    "Release/libvulkan.so.1": b"vulkan",
    "Release/vk_swiftshader_icd.json": b"{\"file_format_version\":\"1.0.0\"}",
}
LINUX_FLAT_FILES = {
    "libcef.so": b"libcef",
    "chrome-sandbox": b"sandbox",
    "v8_context_snapshot.bin": b"v8",
    "icudtl.dat": b"icudtl",
    "chrome_100_percent.pak": b"pak100",
    "chrome_200_percent.pak": b"pak200",
    "resources.pak": b"pakres",
    "locales/af.pak": b"af",
    "locales/en-US.pak": b"en",
    "libvk_swiftshader.so": b"swiftshader",
    "libvulkan.so.1": b"vulkan",
    "vk_swiftshader_icd.json": b"{\"file_format_version\":\"1.0.0\"}",
}


def sha256_hex(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def manifest_lines(platform: str, files: dict[str, bytes]) -> list[str]:
    return [
        f"{platform}|{sha256_hex(data)}|{relative}"
        for relative, data in files.items()
    ]


def standard_manifest_lines() -> list[str]:
    return (
        manifest_lines("macos-x86_64", MACOS_FILES)
        + manifest_lines("windows-x86_64", WINDOWS_FILES)
        + manifest_lines("linux-x86_64", LINUX_DIST_FILES)
    )


def write_files(root: Path, files: dict[str, bytes]) -> None:
    for relative, data in files.items():
        path = root / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data)


def setup_verifier_repo(
    temp_root: Path, lines: list[str] | None = None
) -> Path:
    repo = temp_root / "repo"
    scripts = repo / "scripts"
    scripts.mkdir(parents=True)
    shutil.copy2(VERIFIER, scripts / "verify-cef-runtime.py")
    assets = repo / "assets"
    assets.mkdir(parents=True)
    manifest = ["# fixture manifest"] + (lines if lines is not None else standard_manifest_lines())
    (assets / "cef-runtime.sha256").write_text(
        "\n".join(manifest) + "\n", encoding="utf-8"
    )
    return repo


def run_verifier(
    repo: Path, platform: str, root: Path, *extra: str
) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [
            sys.executable,
            str(repo / "scripts" / "verify-cef-runtime.py"),
            "--platform",
            platform,
            "--root",
            str(root),
            *extra,
        ],
        cwd=repo,
        capture_output=True,
        text=True,
        check=False,
    )


class VerifierPositiveTests(unittest.TestCase):
    def test_macos_framework_root_and_distribution_root_verify(self) -> None:
        with tempfile.TemporaryDirectory() as temp:
            temp_path = Path(temp)
            repo = setup_verifier_repo(temp_path)

            framework_root = temp_path / "framework"
            write_files(framework_root, MACOS_FILES)
            signature = framework_root / "_CodeSignature"
            signature.mkdir()
            (signature / "CodeResources").write_bytes(b"signature")
            (framework_root / ".DS_Store").write_bytes(b"finder")
            result = run_verifier(repo, "macos-x86_64", framework_root)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn(
                f"Verified {len(MACOS_FILES)} pinned CEF runtime file(s)", result.stdout
            )

            distribution_root = temp_path / "distribution"
            write_files(
                distribution_root / MACOS_FRAMEWORK,
                MACOS_FILES,
            )
            write_files(distribution_root, {"include/cef.h": b"header"})
            result = run_verifier(repo, "macos-x86_64", distribution_root)
            self.assertEqual(result.returncode, 0, result.stderr)

    def test_windows_and_linux_layouts_verify_owned_sets_only(self) -> None:
        with tempfile.TemporaryDirectory() as temp:
            temp_path = Path(temp)
            repo = setup_verifier_repo(temp_path)

            windows_root = temp_path / "windows-release"
            write_files(windows_root, WINDOWS_FILES)
            write_files(
                windows_root,
                {
                    "kasumi-browser.dll": b"app",
                    "assets/filters/easylist.txt": b"filter",
                },
            )
            result = run_verifier(repo, "windows-x86_64", windows_root)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn(
                f"Verified {len(WINDOWS_FILES)} pinned CEF runtime file(s)",
                result.stdout,
            )

            linux_dist = temp_path / "linux-distribution"
            write_files(linux_dist, LINUX_DIST_FILES)
            write_files(linux_dist, {"CMakeLists.txt": b"cmake", "include/cef.h": b"h"})
            result = run_verifier(repo, "linux-x86_64", linux_dist)
            self.assertEqual(result.returncode, 0, result.stderr)

            linux_flat = temp_path / "linux-release"
            write_files(linux_flat, LINUX_FLAT_FILES)
            write_files(
                linux_flat,
                {
                    "kasumi-browser": b"app",
                    "assets/filters/namelist.txt": b"filter",
                },
            )
            result = run_verifier(repo, "linux-x86_64", linux_flat)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn(
                f"Verified {len(LINUX_DIST_FILES)} pinned CEF runtime file(s)",
                result.stdout,
            )


class VerifierNegativeTests(unittest.TestCase):
    def make_symlink(self, target: Path, link: Path) -> None:
        try:
            os.symlink(target, link)
        except (OSError, NotImplementedError) as error:
            self.skipTest(f"symlinks unavailable on this platform: {error}")

    def test_rejects_extra_or_unlisted_framework_files(self) -> None:
        with tempfile.TemporaryDirectory() as temp:
            temp_path = Path(temp)
            repo = setup_verifier_repo(temp_path)
            root = temp_path / "framework"
            write_files(root, MACOS_FILES)
            write_files(root, {"Resources/extra.pak": b"extra"})
            result = run_verifier(repo, "macos-x86_64", root)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("unlisted", result.stderr)

            (root / "Resources/extra.pak").unlink()
            # Flattened copy at the framework root is not an accepted candidate.
            write_files(root, {"icudtl.dat": b"icudtl"})
            result = run_verifier(repo, "macos-x86_64", root)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("unlisted", result.stderr)

    def test_rejects_symlinked_leaf_and_ancestor(self) -> None:
        with tempfile.TemporaryDirectory() as temp:
            temp_path = Path(temp)
            repo = setup_verifier_repo(temp_path)
            root = temp_path / "framework"
            write_files(root, MACOS_FILES)

            outside_file = temp_path / "outside.dat"
            outside_file.write_bytes(MACOS_FILES["Resources/icudtl.dat"])
            target = root / "Resources/icudtl.dat"
            target.unlink()
            self.make_symlink(outside_file, target)
            result = run_verifier(repo, "macos-x86_64", root)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("symlink", result.stderr.lower())

            # Rebuild with a symlinked ancestor directory inside the root.
            shutil.rmtree(root)
            write_files(root, MACOS_FILES)
            outside_dir = temp_path / "outside-resources"
            write_files(
                outside_dir,
                {
                    "icudtl.dat": MACOS_FILES["Resources/icudtl.dat"],
                    "Info.plist": MACOS_FILES["Resources/Info.plist"],
                    "en.lproj/locale.pak": MACOS_FILES["Resources/en.lproj/locale.pak"],
                    "en_GB.lproj/locale.pak": MACOS_FILES[
                        "Resources/en_GB.lproj/locale.pak"
                    ],
                },
            )
            shutil.rmtree(root / "Resources")
            self.make_symlink(outside_dir, root / "Resources")
            result = run_verifier(repo, "macos-x86_64", root)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("symlink", result.stderr.lower())

    def test_rejects_flattened_ambiguous_fallbacks(self) -> None:
        with tempfile.TemporaryDirectory() as temp:
            temp_path = Path(temp)
            repo = setup_verifier_repo(temp_path)

            # A valid distribution layout plus a legacy flattened basename alias
            # must fail rather than accept ambiguous candidates.
            mac_dist = temp_path / "mac-dist"
            write_files(mac_dist / MACOS_FRAMEWORK, MACOS_FILES)
            write_files(mac_dist, {"icudtl.dat": b"icudtl"})
            result = run_verifier(repo, "macos-x86_64", mac_dist)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("ambiguous flattened", result.stderr)

            # Linux distribution layout with flattened locale alias is ambiguous.
            linux_dist = temp_path / "linux-dist"
            write_files(linux_dist, LINUX_DIST_FILES)
            write_files(linux_dist, {"locales/af.pak": b"af"})
            result = run_verifier(repo, "linux-x86_64", linux_dist)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("ambiguous", result.stderr.lower())

            # Windows release layout with a legacy flattened basename alias.
            windows_root = temp_path / "windows-release"
            write_files(windows_root, WINDOWS_FILES)
            write_files(windows_root, {"af.pak": b"af"})
            result = run_verifier(repo, "windows-x86_64", windows_root)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("ambiguous flattened", result.stderr)

    def test_rejects_extra_locale_and_symlinked_platform_files(self) -> None:
        with tempfile.TemporaryDirectory() as temp:
            temp_path = Path(temp)
            repo = setup_verifier_repo(temp_path)
            windows_root = temp_path / "windows-release"
            write_files(windows_root, WINDOWS_FILES)
            write_files(windows_root, {"locales/extra.pak": b"extra"})
            result = run_verifier(repo, "windows-x86_64", windows_root)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("unlisted", result.stderr)

            linux_flat = temp_path / "linux-release"
            write_files(linux_flat, LINUX_FLAT_FILES)
            write_files(linux_flat, {"locales/extra.pak": b"extra"})
            result = run_verifier(repo, "linux-x86_64", linux_flat)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("unlisted", result.stderr)

            windows_symlink = temp_path / "windows-symlink"
            write_files(windows_symlink, WINDOWS_FILES)
            outside = temp_path / "outside.pak"
            outside.write_bytes(b"en")
            target = windows_symlink / "locales/en-US.pak"
            target.unlink()
            self.make_symlink(outside, target)
            result = run_verifier(repo, "windows-x86_64", windows_symlink)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("symlink", result.stderr.lower())

    def test_rejects_malformed_and_escaping_manifest_entries(self) -> None:
        with tempfile.TemporaryDirectory() as temp:
            temp_path = Path(temp)
            repo = setup_verifier_repo(
                temp_path,
                [
                    f"macos-x86_64|{sha256_hex(b'x')}|../escape",
                ],
            )
            root = temp_path / "framework"
            write_files(root, MACOS_FILES)
            result = run_verifier(repo, "macos-x86_64", root)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("escaping", result.stderr)

    def test_generate_prints_sorted_manifest_entries(self) -> None:
        with tempfile.TemporaryDirectory() as temp:
            temp_path = Path(temp)
            repo = setup_verifier_repo(temp_path)
            root = temp_path / "framework"
            write_files(root, MACOS_FILES)
            result = run_verifier(repo, "macos-x86_64", root, "--generate")
            self.assertEqual(result.returncode, 0, result.stderr)
            lines = result.stdout.strip().splitlines()
            self.assertEqual(len(lines), len(MACOS_FILES))
            self.assertEqual(len({line.split("|", 2)[2] for line in lines}), len(MACOS_FILES))
            relative_paths = [line.split("|", 2)[2] for line in lines]
            self.assertEqual(relative_paths, sorted(relative_paths))
            expected = sorted(manifest_lines("macos-x86_64", MACOS_FILES))
            self.assertEqual(sorted(lines), expected)

    def test_mutated_macos_manifest_digest_fails_verification(self) -> None:
        with tempfile.TemporaryDirectory() as temp:
            temp_path = Path(temp)
            lines = standard_manifest_lines()
            mutated = []
            for line in lines:
                if line.startswith("macos-x86_64|") and "|Resources/icudtl.dat" in line:
                    _, _, rel = line.split("|", 2)
                    mutated.append(f"macos-x86_64|{'0' * 64}|{rel}")
                else:
                    mutated.append(line)
            self.assertNotEqual(lines, mutated)
            repo = setup_verifier_repo(temp_path, mutated)
            root = temp_path / "framework"
            write_files(root, MACOS_FILES)
            result = run_verifier(repo, "macos-x86_64", root)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("does not match pinned", result.stderr)

    def test_staging_verifier_requires_and_enforces_staged_bootstrap_digest(self) -> None:
        with tempfile.TemporaryDirectory() as temp:
            temp_path = Path(temp)
            repo = setup_verifier_repo(temp_path)
            staging = temp_path / "staging"
            write_files(staging, WINDOWS_FILES)
            # Rename bootstrap to the staged application name, change its bytes
            # (icon patch), and add out-of-manifest app artifacts.
            (staging / "bootstrap.exe").rename(staging / "kasumi-browser.exe")
            patched_bootstrap = b"patched-bootstrap"
            (staging / "kasumi-browser.exe").write_bytes(patched_bootstrap)
            write_files(
                staging,
                {
                    "kasumi-browser.dll": b"client",
                    "assets/icons/windows/kasumi-browser.ico": b"icon",
                },
            )
            expected_digest = sha256_hex(patched_bootstrap)
            result = run_verifier(
                repo,
                "windows-x86_64",
                staging,
                "--staging",
                "--staged-bootstrap-sha256",
                expected_digest,
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn(
                f"Verified {len(WINDOWS_FILES) - 1} pinned CEF runtime file(s)",
                result.stdout,
            )

            # Missing digest, malformed digest, wrong digest, and arbitrary
            # non-empty bootstrap bytes are all rejected.
            result = run_verifier(repo, "windows-x86_64", staging, "--staging")
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("--staged-bootstrap-sha256", result.stderr)
            result = run_verifier(
                repo,
                "windows-x86_64",
                staging,
                "--staging",
                "--staged-bootstrap-sha256",
                "not-a-digest",
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("64-character hex", result.stderr)
            result = run_verifier(
                repo,
                "windows-x86_64",
                staging,
                "--staging",
                "--staged-bootstrap-sha256",
                "0" * 64,
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("does not match expected icon-patched digest", result.stderr)
            result = run_verifier(
                repo,
                "windows-x86_64",
                staging,
                "--staged-bootstrap-sha256",
                expected_digest,
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("requires --staging", result.stderr)
            (staging / "kasumi-browser.exe").write_bytes(b"arbitrary-replacement")
            result = run_verifier(
                repo,
                "windows-x86_64",
                staging,
                "--staging",
                "--staged-bootstrap-sha256",
                expected_digest,
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("does not match expected icon-patched digest", result.stderr)
            (staging / "kasumi-browser.exe").write_bytes(b"")
            result = run_verifier(
                repo,
                "windows-x86_64",
                staging,
                "--staging",
                "--staged-bootstrap-sha256",
                expected_digest,
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("empty staged Windows bootstrap", result.stderr)

            # Restore the good staged bootstrap, then a tampered pinned staging
            # file still fails.
            (staging / "kasumi-browser.exe").write_bytes(patched_bootstrap)
            (staging / "libcef.dll").write_bytes(b"tampered")
            result = run_verifier(
                repo,
                "windows-x86_64",
                staging,
                "--staging",
                "--staged-bootstrap-sha256",
                expected_digest,
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("does not match pinned", result.stderr)

            # A symlinked renamed bootstrap is refused.
            staging2 = temp_path / "staging2"
            write_files(staging2, WINDOWS_FILES)
            (staging2 / "bootstrap.exe").unlink()
            outside = temp_path / "outside.exe"
            outside.write_bytes(patched_bootstrap)
            self.make_symlink(outside, staging2 / "kasumi-browser.exe")
            result = run_verifier(
                repo,
                "windows-x86_64",
                staging2,
                "--staging",
                "--staged-bootstrap-sha256",
                expected_digest,
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("symlink", result.stderr.lower())


def find_pinned_macos_framework() -> Path | None:
    """Locate the pinned macOS CEF framework from supported locations.

    CEF_PATH may point at a distribution/version root, the repo-local .cef tree
    may exist from a local config, or cef-dll-sys may have extracted the binary
    under target/.../build/cef-dll-sys*/out/cef_macos_x86_64 during CI builds.
    """
    candidates: list[Path] = []

    def add_root(root: Path) -> None:
        if not root.exists():
            return
        for pattern in (
            MACOS_FRAMEWORK,
            f"*/{MACOS_FRAMEWORK}",
            f"*/cef_macos_x86_64/{MACOS_FRAMEWORK}",
            f"cef_macos_x86_64/{MACOS_FRAMEWORK}",
        ):
            try:
                candidates.extend(sorted(root.glob(pattern)))
            except OSError:
                continue

    cef_path = os.environ.get("CEF_PATH")
    if cef_path:
        add_root(Path(cef_path))
    add_root(REPO / ".cef")
    add_root(REPO / ".cef" / "cef_macos_x86_64")

    target_root = Path(os.environ.get("CARGO_TARGET_DIR", "target"))
    if not target_root.is_absolute():
        target_root = REPO / target_root
    for build_prefix in ("build", "*/build", "*/*/build"):
        for cef_out in (
            "cef-dll-sys-*/out/cef_macos_x86_64",
            "cef-dll-sys/*/out/cef_macos_x86_64",
        ):
            try:
                candidates.extend(
                    sorted(
                        target_root.glob(
                            f"{build_prefix}/{cef_out}/{MACOS_FRAMEWORK}"
                        )
                    )
                )
            except OSError:
                continue
    for candidate in candidates:
        if candidate.is_dir():
            return candidate
    return None


class RepoManifestTests(unittest.TestCase):
    def test_repo_manifest_macos_set_matches_pinned_framework_tree(self) -> None:
        lines = (REPO / "assets" / "cef-runtime.sha256").read_text(
            encoding="utf-8"
        ).splitlines()
        macos_lines = [line for line in lines if line.startswith("macos-x86_64|")]
        macos_paths = {line.split("|", 2)[2] for line in macos_lines}
        self.assertEqual(len(macos_paths), 233)
        pinned = find_pinned_macos_framework()
        if pinned is None:
            if sys.platform == "darwin" and os.environ.get("CI"):
                self.fail(
                    "macOS CI must have the pinned CEF framework tree present to "
                    "verify checked-in digests (checked CEF_PATH, .cef, and "
                    "target/.../build/cef-dll-sys*/out/cef_macos_x86_64)"
                )
            self.skipTest(
                "pinned macOS CEF framework tree not present in CEF_PATH, .cef, "
                "or target/.../build/cef-dll-sys*/out/cef_macos_x86_64"
            )
        actual = set()
        for directory, dirs, files in os.walk(pinned, followlinks=False):
            dirs[:] = [name for name in dirs if name != "_CodeSignature"]
            for name in files:
                if name == ".DS_Store":
                    continue
                rel = (Path(directory) / name).relative_to(pinned).as_posix()
                actual.add(rel)
        self.assertEqual(macos_paths, actual)

        # Regeneration from the pinned framework tree must reproduce the
        # checked-in macOS manifest lines (paths and SHA-256 digests) exactly.
        generated = subprocess.run(
            [
                sys.executable,
                str(VERIFIER),
                "--platform",
                "macos-x86_64",
                "--root",
                str(pinned),
                "--generate",
            ],
            cwd=REPO,
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(generated.returncode, 0, generated.stderr)
        self.assertEqual(
            sorted(generated.stdout.strip().splitlines()), sorted(macos_lines)
        )

        # And the verifier must confirm every pinned digest against the tree.
        verified = subprocess.run(
            [
                sys.executable,
                str(VERIFIER),
                "--platform",
                "macos-x86_64",
                "--root",
                str(pinned),
            ],
            cwd=REPO,
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(verified.returncode, 0, verified.stderr)
        self.assertIn("Verified 233 pinned CEF runtime file(s)", verified.stdout)


class StagingScriptTests(unittest.TestCase):
    def test_stage_scripts_are_bash_valid_and_copy_verified_files_individually(self) -> None:
        if os.name == "nt" or shutil.which("bash") is None:
            self.skipTest("bash is unavailable")
        linux = (REPO / "scripts" / "stage-linux.sh").read_text(encoding="utf-8")
        windows = (REPO / "scripts" / "stage-windows.sh").read_text(encoding="utf-8")
        for text in (linux, windows):
            self.assertNotIn("cp -R", text)
            self.assertIn("verify-cef-runtime.py", text)
            self.assertIn('find "$RELEASE_DIR/locales"', text)
            self.assertIn("while IFS= read -r -d '' locale_file; do", text)
            self.assertIn('cp "$locale_file" "$STAGING_DIR/locales/${locale_file##*/}"', text)
            self.assertIn("refusing symlink", text)
        self.assertLess(
            linux.index("verify-cef-runtime.py"), linux.index('cp "$BINARY"')
        )
        self.assertIn('--platform linux-x86_64 --root "$STAGING_DIR"', linux)
        self.assertNotIn("for optional in", linux)
        self.assertIn("libvk_swiftshader.so", linux)
        self.assertIn("libvulkan.so.1", linux)
        self.assertIn("vk_swiftshader_icd.json", linux)
        self.assertLess(
            windows.index("verify-cef-runtime.py"), windows.index('cp "$BOOTSTRAP"')
        )
        self.assertIn('--platform windows-x86_64 --root "$RELEASE_DIR"', windows)
        self.assertIn('--platform windows-x86_64 --root "$STAGING_DIR" --staging', windows)
        self.assertIn(
            '--staged-bootstrap-sha256 "$STAGED_BOOTSTRAP_SHA256"', windows
        )
        self.assertGreaterEqual(windows.count('"$ICON_PATCHER"'), 2)
        self.assertLess(
            windows.index("cleanup_expected_bootstrap"),
            windows.index('rm -rf "$STAGING_DIR"'),
        )
        self.assertIn('find "$RELEASE_DIR/locales" -mindepth 1 -maxdepth 1 -type f -print0 >"$LOCALE_LIST"', windows)
        self.assertIn('while IFS= read -r -d \'\' locale_file; do', windows)
        self.assertIn('done <"$LOCALE_LIST"', windows)
        self.assertNotIn('done < <(find "$RELEASE_DIR/locales"', windows)
        result = subprocess.run(
            ["bash", "-n", "scripts/stage-linux.sh", "scripts/stage-windows.sh"],
            cwd=REPO,
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(result.returncode, 0, result.stderr)

    def _copy_stage_repo(
        self, repo: Path, script_name: str, platform_lines: list[str]
    ) -> None:
        scripts = repo / "scripts"
        scripts.mkdir(parents=True)
        shutil.copy2(REPO / "scripts" / script_name, scripts / script_name)
        shutil.copy2(VERIFIER, scripts / "verify-cef-runtime.py")
        assets = repo / "assets"
        assets.mkdir(parents=True)
        (assets / "cef-runtime.sha256").write_text(
            "\n".join(["# fixture manifest"] + platform_lines) + "\n",
            encoding="utf-8",
        )
        write_files(
            repo,
            {
                "assets/icons/windows/kasumi-browser.ico": b"icon",
                "scripts/embed-windows-icon.py": b"# fixture patcher\n",
            },
        )

    def test_stage_linux_rejects_extra_and_symlinked_locales_before_staging(self) -> None:
        if os.name == "nt" or shutil.which("bash") is None:
            self.skipTest("bash is unavailable")
        stage_files = dict(LINUX_FLAT_FILES)
        stage_files["kasumi-browser"] = b"app"
        manifest = manifest_lines("linux-x86_64", LINUX_DIST_FILES)
        for scenario in ("extra", "symlink"):
            with self.subTest(scenario=scenario), tempfile.TemporaryDirectory() as temp:
                temp_path = Path(temp)
                repo = temp_path / "repo"
                self._copy_stage_repo(repo, "stage-linux.sh", manifest)
                release = temp_path / "release"
                write_files(release, stage_files)
                (release / "kasumi-browser").chmod(0o755)
                if scenario == "extra":
                    write_files(release, {"locales/extra.pak": b"extra"})
                else:
                    outside = temp_path / "outside.pak"
                    outside.write_bytes(b"af")
                    target = release / "locales/af.pak"
                    target.unlink()
                    os.symlink(outside, target)
                staging = temp_path / "staging"
                result = subprocess.run(
                    [
                        "bash",
                        str(repo / "scripts" / "stage-linux.sh"),
                        str(release),
                        str(staging),
                    ],
                    cwd=repo,
                    capture_output=True,
                    text=True,
                    check=False,
                )
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("error:", result.stderr.lower())
                self.assertFalse(staging.exists())

    def test_stage_windows_rejects_extra_locales_before_staging(self) -> None:
        if os.name == "nt" or shutil.which("bash") is None:
            self.skipTest("bash is unavailable")
        windows_release_files = dict(WINDOWS_FILES)
        windows_release_files["kasumi-browser.dll"] = b"client"
        windows_release_files["locales/extra.pak"] = b"extra"
        manifest = manifest_lines("windows-x86_64", WINDOWS_FILES)
        with tempfile.TemporaryDirectory() as temp:
            temp_path = Path(temp)
            repo = temp_path / "repo"
            self._copy_stage_repo(repo, "stage-windows.sh", manifest)
            release = temp_path / "release"
            write_files(release, windows_release_files)
            staging = temp_path / "staging"
            env = dict(os.environ)
            env["PYTHON"] = sys.executable
            result = subprocess.run(
                [
                    "bash",
                    str(repo / "scripts" / "stage-windows.sh"),
                    str(release),
                    str(staging),
                ],
                cwd=repo,
                env=env,
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("error:", result.stderr.lower())
            self.assertFalse(staging.exists())

    def _valid_windows_stage_release(self, temp_path: Path) -> Path:
        release = temp_path / "release"
        write_files(release, WINDOWS_FILES)
        write_files(release, {"kasumi-browser.dll": b"client"})
        return release

    def _run_stage_windows(
        self,
        repo: Path,
        release: Path,
        staging: Path,
        *,
        env: dict[str, str] | None = None,
    ) -> subprocess.CompletedProcess[str]:
        run_env = dict(os.environ if env is None else env)
        run_env.setdefault("PYTHON", sys.executable)
        return subprocess.run(
            [
                "bash",
                str(repo / "scripts" / "stage-windows.sh"),
                str(release),
                str(staging),
            ],
            cwd=repo,
            env=run_env,
            capture_output=True,
            text=True,
            check=False,
        )

    def _write_fake_readobj(self, bin_dir: Path) -> None:
        bin_dir.mkdir(parents=True, exist_ok=True)
        fake = bin_dir / "llvm-readobj"
        fake.write_text("#!/usr/bin/env bash\necho RunWinMain\nexit 0\n", encoding="utf-8")
        fake.chmod(0o755)

    def test_stage_windows_positive_reverifies_staged_runtime_and_locales(self) -> None:
        if os.name == "nt" or shutil.which("bash") is None:
            self.skipTest("bash is unavailable")
        manifest = manifest_lines("windows-x86_64", WINDOWS_FILES)
        with tempfile.TemporaryDirectory() as temp:
            temp_path = Path(temp)
            repo = temp_path / "repo"
            self._copy_stage_repo(repo, "stage-windows.sh", manifest)
            release = self._valid_windows_stage_release(temp_path)
            staging = temp_path / "staging"
            bin_dir = temp_path / "bin"
            self._write_fake_readobj(bin_dir)
            env = dict(os.environ)
            env["PYTHON"] = sys.executable
            env["PATH"] = f"{bin_dir}:{env.get('PATH', '')}"
            result = self._run_stage_windows(repo, release, staging, env=env)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertTrue((staging / "kasumi-browser.exe").is_file())
            self.assertEqual(
                (staging / "libcef.dll").read_bytes(), WINDOWS_FILES["libcef.dll"]
            )
            self.assertEqual(
                (staging / "locales/en-US.pak").read_bytes(),
                WINDOWS_FILES["locales/en-US.pak"],
            )

    def test_stage_windows_rejects_staged_bootstrap_tampered_relative_to_expected_digest(self) -> None:
        if os.name == "nt" or shutil.which("bash") is None:
            self.skipTest("bash is unavailable")
        manifest = manifest_lines("windows-x86_64", WINDOWS_FILES)
        with tempfile.TemporaryDirectory() as temp:
            temp_path = Path(temp)
            repo = temp_path / "repo"
            self._copy_stage_repo(repo, "stage-windows.sh", manifest)
            release = self._valid_windows_stage_release(temp_path)
            # Patch the temporary expected-digest copy deterministically, but
            # write different bytes into the actual staged executable.
            (repo / "scripts" / "embed-windows-icon.py").write_text(
                "import pathlib, sys\n"
                "target = pathlib.Path(sys.argv[sys.argv.index('--target') + 1])\n"
                "if target.parent.name == 'staging':\n"
                "    target.write_bytes(b'tampered-staged-bootstrap')\n"
                "else:\n"
                "    target.write_bytes(b'expected-patched-bootstrap')\n",
                encoding="utf-8",
            )
            staging = temp_path / "staging"
            result = self._run_stage_windows(repo, release, staging)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("error:", result.stderr.lower())
            self.assertIn("staged CEF runtime integrity verification failed", result.stderr)
            self.assertIn("does not match expected icon-patched digest", result.stderr)

    def test_stage_windows_rejects_runtime_tampered_after_pre_copy_verify(self) -> None:
        if os.name == "nt" or shutil.which("bash") is None:
            self.skipTest("bash is unavailable")
        manifest = manifest_lines("windows-x86_64", WINDOWS_FILES)
        with tempfile.TemporaryDirectory() as temp:
            temp_path = Path(temp)
            repo = temp_path / "repo"
            self._copy_stage_repo(repo, "stage-windows.sh", manifest)
            release = self._valid_windows_stage_release(temp_path)
            (repo / "scripts" / "embed-windows-icon.py").write_text(
                "import pathlib, sys\n"
                f"release = pathlib.Path({str(release)!r})\n"
                "(release / 'libcef.dll').write_bytes(b'tampered-after-verify')\n",
                encoding="utf-8",
            )
            staging = temp_path / "staging"
            result = self._run_stage_windows(repo, release, staging)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("error:", result.stderr.lower())
            self.assertIn("staged CEF runtime integrity verification failed", result.stderr)

    def test_stage_windows_rejects_extra_locale_created_after_pre_copy_verify(self) -> None:
        if os.name == "nt" or shutil.which("bash") is None:
            self.skipTest("bash is unavailable")
        manifest = manifest_lines("windows-x86_64", WINDOWS_FILES)
        with tempfile.TemporaryDirectory() as temp:
            temp_path = Path(temp)
            repo = temp_path / "repo"
            self._copy_stage_repo(repo, "stage-windows.sh", manifest)
            release = self._valid_windows_stage_release(temp_path)
            (repo / "scripts" / "embed-windows-icon.py").write_text(
                "import pathlib, sys\n"
                "target = pathlib.Path(sys.argv[sys.argv.index('--target') + 1])\n"
                "extra_dir = target.parent / 'locales'\n"
                "extra_dir.mkdir(parents=True, exist_ok=True)\n"
                "(extra_dir / 'extra.pak').write_bytes(b'extra')\n",
                encoding="utf-8",
            )
            staging = temp_path / "staging"
            result = self._run_stage_windows(repo, release, staging)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("error:", result.stderr.lower())
            self.assertIn("staged CEF runtime integrity verification failed", result.stderr)

    def test_stage_windows_propagates_locale_find_failure(self) -> None:
        if os.name == "nt" or shutil.which("bash") is None:
            self.skipTest("bash is unavailable")
        manifest = manifest_lines("windows-x86_64", WINDOWS_FILES)
        with tempfile.TemporaryDirectory() as temp:
            temp_path = Path(temp)
            repo = temp_path / "repo"
            self._copy_stage_repo(repo, "stage-windows.sh", manifest)
            release = self._valid_windows_stage_release(temp_path)
            bin_dir = temp_path / "bin"
            bin_dir.mkdir(parents=True, exist_ok=True)
            real_find = shutil.which("find")
            self.assertIsNotNone(real_find, "real find binary is required for the fixture")
            fake_find = bin_dir / "find"
            fake_find.write_text(
                "#!/usr/bin/env bash\n"
                "for arg in \"$@\"; do\n"
                "  if [ \"$arg\" = \"-print0\" ]; then\n"
                "    exit 1\n"
                "  fi\n"
                "done\n"
                f"exec {real_find} \"$@\"\n",
                encoding="utf-8",
            )
            fake_find.chmod(0o755)
            staging = temp_path / "staging"
            env = dict(os.environ)
            env["PYTHON"] = sys.executable
            env["PATH"] = f"{bin_dir}:{env.get('PATH', '')}"
            result = self._run_stage_windows(repo, release, staging, env=env)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("error:", result.stderr.lower())
            self.assertIn("could not enumerate CEF locales directory", result.stderr)
            self.assertNotIn("could not inspect CEF locales directory", result.stderr)


if __name__ == "__main__":
    unittest.main()
