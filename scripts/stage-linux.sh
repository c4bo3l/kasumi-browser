#!/usr/bin/env bash
# Stage a sandboxed Linux release layout.
#
# Chromium on Linux sandboxes helpers through unprivileged user namespaces or a
# root-owned mode-4755 `chrome-sandbox` helper beside the executable. This
# script copies the release executable, the explicit CEF runtime list (the
# release directory also contains build artifacts that must not be staged),
# optional SwiftShader/Vulkan runtime files, locales, and optional filter
# lists into the staging directory, then sets the staged `chrome-sandbox`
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

for required in \
    libcef.so \
    chrome-sandbox \
    icudtl.dat \
    v8_context_snapshot.bin \
    chrome_100_percent.pak \
    chrome_200_percent.pak \
    resources.pak; do
    [ -f "$RELEASE_DIR/$required" ] || fail "missing CEF runtime artifact: $RELEASE_DIR/$required"
done
[ -d "$RELEASE_DIR/locales" ] || fail "missing CEF locales directory: $RELEASE_DIR/locales"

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
    resources.pak; do
    cp "$RELEASE_DIR/$runtime" "$STAGING_DIR/"
done
cp -R "$RELEASE_DIR/locales" "$STAGING_DIR/locales"

# Optional pinned SwiftShader/Vulkan graphics runtime files when present in
# the CEF distribution. These are not required for the sandbox layout and are
# covered by the pinned runtime manifest.
for optional in \
    libvk_swiftshader.so \
    libvulkan.so.1 \
    vk_swiftshader_icd.json; do
    if [ -f "$RELEASE_DIR/$optional" ]; then
        cp "$RELEASE_DIR/$optional" "$STAGING_DIR/"
    fi
done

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
    resources.pak; do
    [ -s "$STAGING_DIR/$required" ] || fail "staging is missing $required in $STAGING_DIR"
done
[ -d "$STAGING_DIR/locales" ] || fail "staging is missing locales in $STAGING_DIR"

helper_meta="$(stat -c '%u:%g %a' "$STAGING_DIR/chrome-sandbox")" \
    || fail "could not stat $STAGING_DIR/chrome-sandbox"
[ "$helper_meta" = "0:0 4755" ] \
    || fail "staged chrome-sandbox metadata is '$helper_meta' (expected '0:0 4755' for root:root mode 4755); check ownership/mode or run with root/sudo"

echo "Staged sandboxed Linux layout in $STAGING_DIR"
echo "Sandbox helper: $STAGING_DIR/chrome-sandbox ($helper_meta root:root mode 4755)"
