#!/usr/bin/env bash
# Stage a sandboxed Windows release layout.
#
# CEF 158 on Windows requires the CEF bootstrap executable to load a client DLL
# that exports RunWinMain. cef-dll-sys copies the build-matching CEF runtime
# (including `bootstrap.exe`) into the release directory, and the Rust build
# produces `kasumi_browser_client.dll` (Cargo library names cannot contain
# hyphens). The release step copies that DLL to `kasumi-browser.dll`, and this script
# stages the release directory's `bootstrap.exe` as `kasumi-browser.exe` beside
# it with the matching CEF runtime and Kasumi assets. The staged bootstrap's
# embedded CEF icon is replaced with Kasumi's icon using Python 3.
#
# Usage:
#   scripts/stage-windows.sh [release_dir] [staging_dir]

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
RELEASE_DIR="${1:-$REPO_ROOT/target/x86_64-pc-windows-msvc/release}"
STAGING_DIR="${2:-$REPO_ROOT/target/windows-staging}"

fail() {
    echo "error: $*" >&2
    exit 1
}

BOOTSTRAP="$RELEASE_DIR/bootstrap.exe"
[ -f "$BOOTSTRAP" ] || fail "missing CEF bootstrap executable: $BOOTSTRAP (cef-dll-sys copies bootstrap.exe into the release dir during the build)"
[ ! -L "$BOOTSTRAP" ] || fail "refusing symlinked CEF bootstrap executable: $BOOTSTRAP"

CLIENT_DLL="$RELEASE_DIR/kasumi-browser.dll"
[ -f "$CLIENT_DLL" ] || fail "missing Windows client DLL: $CLIENT_DLL (copy kasumi_browser_client.dll to kasumi-browser.dll after building)"
[ ! -L "$CLIENT_DLL" ] || fail "refusing symlinked Windows client DLL: $CLIENT_DLL"

for required in \
    libcef.dll \
    chrome_elf.dll \
    chrome_100_percent.pak \
    chrome_200_percent.pak \
    resources.pak \
    icudtl.dat \
    v8_context_snapshot.bin \
    d3dcompiler_47.dll \
    vulkan-1.dll \
    vk_swiftshader.dll \
    vk_swiftshader_icd.json \
    dxcompiler.dll; do
    [ -f "$RELEASE_DIR/$required" ] || fail "missing CEF runtime artifact: $RELEASE_DIR/$required"
    [ ! -L "$RELEASE_DIR/$required" ] || fail "refusing symlinked CEF runtime artifact: $RELEASE_DIR/$required"
done
[ -d "$RELEASE_DIR/locales" ] || fail "missing CEF locales directory: $RELEASE_DIR/locales"
[ ! -L "$RELEASE_DIR/locales" ] || fail "refusing symlinked CEF locales directory: $RELEASE_DIR/locales"

ICON="$REPO_ROOT/assets/icons/windows/kasumi-browser.ico"
[ -f "$ICON" ] || fail "missing Windows application icon: $ICON"
ICON_PATCHER="$REPO_ROOT/scripts/embed-windows-icon.py"
[ -f "$ICON_PATCHER" ] || fail "missing Windows icon patcher: $ICON_PATCHER"

PYTHON_BIN="${PYTHON:-}"
if [ -z "$PYTHON_BIN" ]; then
    for candidate in python3 python; do
        if command -v "$candidate" >/dev/null 2>&1 \
            && "$candidate" -c 'import sys; raise SystemExit(0 if sys.version_info[0] == 3 else 1)' >/dev/null 2>&1; then
            PYTHON_BIN="$candidate"
            break
        fi
    done
fi
[ -n "$PYTHON_BIN" ] || fail "Python 3 is required to embed the Windows application icon"

"$PYTHON_BIN" "$REPO_ROOT/scripts/verify-cef-runtime.py" \
    --platform windows-x86_64 --root "$RELEASE_DIR" \
    || fail "CEF runtime integrity verification failed for $RELEASE_DIR"

# Bind the staged executable to the pre-verified bootstrap and icon: apply the
# same deterministic icon patch to a temporary copy of the verified release
# bootstrap, hash the result, and remove the temporary copy. The post-copy
# --staging verifier requires the staged kasumi-browser.exe to match this
# expected digest instead of accepting arbitrary non-empty bytes.
EXPECTED_BOOTSTRAP_DIR="$(mktemp -d)" \
    || fail "could not create a temporary directory for the expected patched bootstrap"
cleanup_expected_bootstrap() {
    if [ -n "${EXPECTED_BOOTSTRAP_DIR:-}" ] && [ -d "$EXPECTED_BOOTSTRAP_DIR" ]; then
        rm -rf "$EXPECTED_BOOTSTRAP_DIR"
    fi
}
trap cleanup_expected_bootstrap EXIT
EXPECTED_BOOTSTRAP="$EXPECTED_BOOTSTRAP_DIR/bootstrap.exe"
cp "$BOOTSTRAP" "$EXPECTED_BOOTSTRAP" \
    || fail "failed to copy verified bootstrap for expected digest computation: $BOOTSTRAP"
"$PYTHON_BIN" "$ICON_PATCHER" --target "$EXPECTED_BOOTSTRAP" --icon "$ICON" \
    || fail "failed to compute expected icon-patched bootstrap digest"
STAGED_BOOTSTRAP_SHA256="$("$PYTHON_BIN" - "$EXPECTED_BOOTSTRAP" <<'PY'
import hashlib
import sys

digest = hashlib.sha256()
with open(sys.argv[1], "rb") as handle:
    for chunk in iter(lambda: handle.read(1024 * 1024), b""):
        digest.update(chunk)
print(digest.hexdigest())
PY
)" || fail "could not hash the expected icon-patched bootstrap"
case "$STAGED_BOOTSTRAP_SHA256" in
    "" | *[!0-9a-f]*)
        fail "expected icon-patched bootstrap digest is not valid lowercase hex"
        ;;
esac
[ "${#STAGED_BOOTSTRAP_SHA256}" -eq 64 ] \
    || fail "expected icon-patched bootstrap digest is not 64 hex characters"
cleanup_expected_bootstrap
trap - EXIT

rm -rf "$STAGING_DIR"
mkdir -p "$STAGING_DIR/assets/icons/windows"

# The bootstrap loads the sibling DLL matching its own executable stem.
cp "$BOOTSTRAP" "$STAGING_DIR/kasumi-browser.exe" \
    || fail "failed to stage CEF bootstrap executable: $BOOTSTRAP"
"$PYTHON_BIN" "$ICON_PATCHER" --target "$STAGING_DIR/kasumi-browser.exe" --icon "$ICON" \
    || fail "failed to embed the Kasumi icon into the staged bootstrap executable"
cp "$CLIENT_DLL" "$STAGING_DIR/kasumi-browser.dll" \
    || fail "failed to stage Windows client DLL: $CLIENT_DLL"
for runtime in \
    libcef.dll \
    chrome_elf.dll \
    chrome_100_percent.pak \
    chrome_200_percent.pak \
    resources.pak \
    icudtl.dat \
    v8_context_snapshot.bin \
    d3dcompiler_47.dll \
    vulkan-1.dll \
    vk_swiftshader.dll \
    vk_swiftshader_icd.json \
    dxcompiler.dll; do
    cp "$RELEASE_DIR/$runtime" "$STAGING_DIR/$runtime" \
        || fail "failed to stage CEF runtime file: $RELEASE_DIR/$runtime"
done

# Copy each verified locale file individually; never recursively copy the
# locales directory. The manifest verifier above already rejected symlinks,
# ancestors, unlisted/extra files, and ambiguous flattened candidates.
mkdir -p "$STAGING_DIR/locales"
bad_locale="$(find "$RELEASE_DIR/locales" -mindepth 1 \( -type l -o ! -type f \) -print -quit)" \
    || fail "could not inspect CEF locales directory: $RELEASE_DIR/locales"
[ -z "$bad_locale" ] || fail "refusing symlink or non-regular CEF locale entry: $bad_locale"
LOCALE_LIST="$(mktemp)"
find "$RELEASE_DIR/locales" -mindepth 1 -maxdepth 1 -type f -print0 >"$LOCALE_LIST" \
    || { rm -f "$LOCALE_LIST"; fail "could not enumerate CEF locales directory: $RELEASE_DIR/locales"; }
while IFS= read -r -d '' locale_file; do
    cp "$locale_file" "$STAGING_DIR/locales/${locale_file##*/}" \
        || { rm -f "$LOCALE_LIST"; fail "failed to stage CEF locale file: $locale_file"; }
done <"$LOCALE_LIST"
rm -f "$LOCALE_LIST"

cp "$ICON" "$STAGING_DIR/assets/icons/windows/kasumi-browser.ico" \
    || fail "failed to stage Windows application icon: $ICON"

if [ -e "$REPO_ROOT/assets/filters" ] || [ -L "$REPO_ROOT/assets/filters" ]; then
    [ -d "$REPO_ROOT/assets/filters" ] && [ ! -L "$REPO_ROOT/assets/filters" ] \
        || fail "refusing symlinked or non-directory filter asset root $REPO_ROOT/assets/filters"
    while IFS= read -r -d '' entry; do
        fail "refusing symlink or non-regular filter asset: $entry"
    done < <(find "$REPO_ROOT/assets/filters" -mindepth 1 \( -type l -o ! -type f \) -print0)
    mkdir -p "$STAGING_DIR/assets/filters"
    for name in easylist.txt easyprivacy.txt; do
        source_filter="$REPO_ROOT/assets/filters/$name"
        if [ -f "$source_filter" ] && [ ! -L "$source_filter" ]; then
            cp "$source_filter" "$STAGING_DIR/assets/filters/$name"
        fi
    done
fi

# Fail closed if the staged sandbox layout is incomplete. CEF's bootstrap has
# an embedded manifest, so no external manifest file is needed or copied.
for required in kasumi-browser.exe kasumi-browser.dll libcef.dll chrome_elf.dll; do
    [ -s "$STAGING_DIR/$required" ] || fail "staging is missing $required in $STAGING_DIR"
done
[ -d "$STAGING_DIR/locales" ] || fail "staging is missing locales in $STAGING_DIR"

# Re-verify the staged CEF runtime and locales after copying: the renamed,
# icon-patched bootstrap must match the expected digest derived from the
# pre-verified inputs, and every remaining pinned file must match its manifest
# digest in the staging directory (the out-of-manifest client DLL is handled
# by the staging-aware verifier). This catches tampering or copy drift after
# the pre-copy release verification.
"$PYTHON_BIN" "$REPO_ROOT/scripts/verify-cef-runtime.py" \
    --platform windows-x86_64 --root "$STAGING_DIR" --staging \
    --staged-bootstrap-sha256 "$STAGED_BOOTSTRAP_SHA256" \
    || fail "staged CEF runtime integrity verification failed for $STAGING_DIR"

inspect_run_win_main() {
    local dll="$1"
    local output
    output="$(mktemp)"
    if command -v llvm-readobj >/dev/null 2>&1 \
        && llvm-readobj --coff-exports "$dll" >"$output" 2>/dev/null; then
        if ! grep -q "RunWinMain" "$output"; then
            rm -f "$output"
            fail "$dll does not export RunWinMain"
        fi
        rm -f "$output"
        return 0
    fi
    if command -v objdump >/dev/null 2>&1 \
        && objdump -p "$dll" >"$output" 2>/dev/null; then
        if ! grep -q "RunWinMain" "$output"; then
            rm -f "$output"
            fail "$dll does not export RunWinMain"
        fi
        rm -f "$output"
        return 0
    fi
    rm -f "$output"
    echo "note: no COFF export inspection tool found; skipping RunWinMain export check"
}

inspect_run_win_main "$STAGING_DIR/kasumi-browser.dll"

echo "Staged sandboxed Windows layout in $STAGING_DIR"
