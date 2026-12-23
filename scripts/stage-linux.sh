#!/usr/bin/env bash
# Stage a sandboxed Linux release layout.
#
# Chromium on Linux sandboxes helpers through unprivileged user namespaces or a
# root-owned mode-4755 `chrome-sandbox` helper beside the executable. This
# script copies the release executable, the explicit CEF runtime list (the
# release directory also contains build artifacts that must not be staged),
# required manifest-pinned SwiftShader/Vulkan runtime files, locales, and
# optional filter lists into the staging directory, then sets the staged `chrome-sandbox`
# owner to `root:root` and mode to `4755` via root or sudo, and verifies the
# metadata with `stat` before succeeding. Any missing artifact, sudo failure,
# or metadata mismatch exits nonzero.
#
# Usage:
#   scripts/stage-linux.sh [release_dir] [staging_dir]

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
RELEASE_DIR="${1:-$REPO_ROOT/target/release}"
STAGING_DIR="${2:-$REPO_ROOT/target/linux-staging}"
SUDO_BIN="${SUDO:-sudo}"

fail() {
    echo "error: $*" >&2
    exit 1
}

BINARY="$RELEASE_DIR/kasumi-browser"
[ -f "$BINARY" ] || fail "missing Linux executable: $BINARY (run cargo build --release first)"
[ -x "$BINARY" ] || fail "Linux executable is not executable: $BINARY"
[ ! -L "$BINARY" ] || fail "refusing symlinked Linux executable: $BINARY"

for required in \
    libcef.so \
    chrome-sandbox \
    icudtl.dat \
    v8_context_snapshot.bin \
    chrome_100_percent.pak \
    chrome_200_percent.pak \
    resources.pak \
    libvk_swiftshader.so \
    libvulkan.so.1 \
    vk_swiftshader_icd.json; do
    [ -f "$RELEASE_DIR/$required" ] || fail "missing CEF runtime artifact: $RELEASE_DIR/$required"
    [ ! -L "$RELEASE_DIR/$required" ] || fail "refusing symlinked CEF runtime artifact: $RELEASE_DIR/$required"
done
[ -d "$RELEASE_DIR/locales" ] || fail "missing CEF locales directory: $RELEASE_DIR/locales"
[ ! -L "$RELEASE_DIR/locales" ] || fail "refusing symlinked CEF locales directory: $RELEASE_DIR/locales"

python3 "$REPO_ROOT/scripts/verify-cef-runtime.py" \
    --platform linux-x86_64 --root "$RELEASE_DIR" \
    || fail "CEF runtime integrity verification failed for $RELEASE_DIR"

rm -rf "$STAGING_DIR"
mkdir -p "$STAGING_DIR"

cp "$BINARY" "$STAGING_DIR/kasumi-browser"
cp "$RELEASE_DIR/chrome-sandbox" "$STAGING_DIR/chrome-sandbox"
for runtime in \
    libcef.so \
    icudtl.dat \
    v8_context_snapshot.bin \
    chrome_100_percent.pak \
    chrome_200_percent.pak \
    resources.pak \
    libvk_swiftshader.so \
    libvulkan.so.1 \
    vk_swiftshader_icd.json; do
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
while IFS= read -r -d '' locale_file; do
    cp "$locale_file" "$STAGING_DIR/locales/${locale_file##*/}" \
        || fail "failed to stage CEF locale file: $locale_file"
done < <(find "$RELEASE_DIR/locales" -mindepth 1 -maxdepth 1 -type f -print0)

# Verify the staged flattened layout as well so only manifest-pinned files
# were copied into the CEF-owned runtime/locales sets.
python3 "$REPO_ROOT/scripts/verify-cef-runtime.py" \
    --platform linux-x86_64 --root "$STAGING_DIR" \
    || fail "staged CEF runtime integrity verification failed for $STAGING_DIR"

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

# Enforce Chromium's SUID helper ownership/mode. chown runs before chmod
# because changing ownership may clear the setuid bit.
if [ "$(id -u)" -eq 0 ]; then
    chown root:root "$STAGING_DIR/chrome-sandbox" \
        || fail "failed to chown $STAGING_DIR/chrome-sandbox to root:root"
    chmod 4755 "$STAGING_DIR/chrome-sandbox" \
        || fail "failed to chmod $STAGING_DIR/chrome-sandbox to 4755"
else
    command -v "$SUDO_BIN" >/dev/null 2>&1 \
        || fail "root or sudo ($SUDO_BIN) is required to set $STAGING_DIR/chrome-sandbox owner root:root and mode 4755"
    "$SUDO_BIN" chown root:root "$STAGING_DIR/chrome-sandbox" \
        || fail "sudo chown root:root failed for $STAGING_DIR/chrome-sandbox"
    "$SUDO_BIN" chmod 4755 "$STAGING_DIR/chrome-sandbox" \
        || fail "sudo chmod 4755 failed for $STAGING_DIR/chrome-sandbox"
fi

# Fail closed if the staged layout is incomplete.
for required in \
    kasumi-browser \
    libcef.so \
    chrome-sandbox \
    icudtl.dat \
    v8_context_snapshot.bin \
    chrome_100_percent.pak \
    chrome_200_percent.pak \
    resources.pak \
    libvk_swiftshader.so \
    libvulkan.so.1 \
    vk_swiftshader_icd.json; do
    [ -s "$STAGING_DIR/$required" ] || fail "staging is missing $required in $STAGING_DIR"
done
[ -d "$STAGING_DIR/locales" ] || fail "staging is missing locales in $STAGING_DIR"

helper_meta="$(stat -c '%u:%g %a' "$STAGING_DIR/chrome-sandbox")" \
    || fail "could not stat $STAGING_DIR/chrome-sandbox"
[ "$helper_meta" = "0:0 4755" ] \
    || fail "staged chrome-sandbox metadata is '$helper_meta' (expected '0:0 4755' for root:root mode 4755); check ownership/mode or run with root/sudo"

echo "Staged sandboxed Linux layout in $STAGING_DIR"
echo "Sandbox helper: $STAGING_DIR/chrome-sandbox ($helper_meta root:root mode 4755)"
