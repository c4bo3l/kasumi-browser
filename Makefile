.PHONY: dev dev-release watch check test fmt lint build release build-windows windows-staging windows-installer build-windows-installer build-windows-debug windows-debug-staging windows-debug-installer build-windows-debug-installer linux-staging linux-tarball linux-sandbox-helper bundle clean help

# Windows cross-compilation needs LLVM's clang-cl/lld-link/llvm-lib and a CEF
# distribution for Windows, not the macOS one configured in .cargo/config.toml.
LLVM_BIN ?= $(shell command -v llvm-lib >/dev/null 2>&1 && dirname "$$(command -v llvm-lib)" || echo /opt/local/libexec/llvm-22/bin)
WINDOWS_CEF_PATH ?= $(CURDIR)/.cef/cef_windows_x86_64
WINDOWS_TARGET ?= x86_64-pc-windows-msvc
# Windows profile: release (default) or debug for diagnostic installers/logs.
# `DEBUG=1` is accepted as a shortcut for WINDOWS_PROFILE=debug.
WINDOWS_PROFILE ?= release
ifneq ($(filter 1 true yes,$(DEBUG)),)
WINDOWS_PROFILE := debug
endif
WINDOWS_PROFILE_DIR = target/$(WINDOWS_TARGET)/$(WINDOWS_PROFILE)
WINDOWS_STAGING_DIR ?= $(if $(filter debug,$(WINDOWS_PROFILE)),target/windows-debug-staging,target/windows-staging)
WINDOWS_CARGO_PROFILE_FLAG = $(if $(filter release,$(WINDOWS_PROFILE)),--release,)
WINDOWS_INSTALLER_VERSION = $(VERSION)$(if $(filter debug,$(WINDOWS_PROFILE)),-debug,)
LINUX_RELEASE_DIR = target/release
LINUX_STAGING_DIR = target/linux-staging
LINUX_ARCH ?= $(shell uname -m)
# Profile directory for `make linux-sandbox-helper`: debug or release.
LINUX_PROFILE ?= debug
MAKENSIS ?= makensis
# Keep the installer version in sync with Cargo.toml.
VERSION ?= $(shell sed -n 's/^version = "\([^"]*\)"/\1/p' Cargo.toml | head -n 1)
LINUX_TARBALL = target/kasumi-browser-$(VERSION)-linux-$(LINUX_ARCH).tar.gz

# Default target: same as `npm run dev`
dev:
	@./scripts/dev.sh

dev-release:
	@./scripts/dev.sh --release

watch:
	@./scripts/dev.sh --watch

check:
	cargo check --bins
	cargo check --lib

test:
	cargo test --bins
	cargo test --lib

fmt:
	cargo fmt --all

lint:
	cargo fmt --all -- --check
	cargo check --bins
	cargo check --lib
	cargo test --bins
	cargo test --lib

build: check test

release:
	cargo build --release

build-windows:
	PATH="$(LLVM_BIN):$$PATH" \
		CEF_PATH="$(WINDOWS_CEF_PATH)" \
		RUSTFLAGS="$${RUSTFLAGS:-} -C target-feature=+crt-static" \
		cargo xwin build $(WINDOWS_CARGO_PROFILE_FLAG) --target $(WINDOWS_TARGET)
	cp "$(WINDOWS_PROFILE_DIR)/kasumi_browser_client.dll" "$(WINDOWS_PROFILE_DIR)/kasumi-browser.dll"

windows-staging: build-windows
	PATH="$(LLVM_BIN):$$PATH" \
		bash scripts/stage-windows.sh "$(WINDOWS_PROFILE_DIR)" "$(WINDOWS_STAGING_DIR)"

windows-installer:
	@test -f "$(WINDOWS_STAGING_DIR)/kasumi-browser.exe" || { \
		echo "error: $(WINDOWS_STAGING_DIR)/kasumi-browser.exe is missing; run 'make windows-staging' first" >&2; \
		exit 1; \
	}
	@test -f "$(WINDOWS_STAGING_DIR)/kasumi-browser.dll" || { \
		echo "error: $(WINDOWS_STAGING_DIR)/kasumi-browser.dll is missing; run 'make windows-staging' first" >&2; \
		exit 1; \
	}
	@test -n "$(WINDOWS_INSTALLER_VERSION)" || { echo "error: could not read version from Cargo.toml" >&2; exit 1; }
	$(MAKENSIS) -DAPPVERSION="$(WINDOWS_INSTALLER_VERSION)" -DSTAGING_DIR="$(CURDIR)/$(WINDOWS_STAGING_DIR)" installer/kasumi-browser.nsi

build-windows-installer: windows-staging
	$(MAKE) windows-installer WINDOWS_PROFILE="$(WINDOWS_PROFILE)" WINDOWS_STAGING_DIR="$(WINDOWS_STAGING_DIR)"

build-windows-debug:
	$(MAKE) build-windows WINDOWS_PROFILE=debug

windows-debug-staging:
	$(MAKE) windows-staging WINDOWS_PROFILE=debug

windows-debug-installer:
	$(MAKE) windows-installer WINDOWS_PROFILE=debug

build-windows-debug-installer:
	$(MAKE) build-windows-installer WINDOWS_PROFILE=debug

linux-staging: release
	bash scripts/stage-linux.sh "$(LINUX_RELEASE_DIR)" "$(LINUX_STAGING_DIR)"
	rm -f "$(LINUX_TARBALL)"
	tar --owner=0 --group=0 --numeric-owner -C "$(LINUX_STAGING_DIR)" -czf "$(LINUX_TARBALL)" .
	test -s "$(LINUX_TARBALL)"
	@echo "Created Linux tarball: $(LINUX_TARBALL)"

linux-tarball: linux-staging

linux-sandbox-helper:
	@case "$(LINUX_PROFILE)" in debug|release) ;; *) echo "error: LINUX_PROFILE must be debug or release (got '$(LINUX_PROFILE)')" >&2; exit 1 ;; esac
	@helper="target/$(LINUX_PROFILE)/chrome-sandbox"; \
	if [ -L "$$helper" ]; then \
		echo "error: $$helper is a symlink; refusing to change ownership/mode" >&2; \
		exit 1; \
	fi; \
	if [ ! -f "$$helper" ]; then \
		echo "error: missing $$helper; build the $(LINUX_PROFILE) profile first" >&2; \
		exit 1; \
	fi; \
	if [ "$$(id -u)" -ne 0 ] && [ ! -O "$$helper" ]; then \
		echo "error: $$helper is not owned by the current user" >&2; \
		exit 1; \
	fi; \
	if [ "$$(id -u)" -eq 0 ]; then \
		chown root:root "$$helper" && chmod 4755 "$$helper"; \
	else \
		command -v sudo >/dev/null 2>&1 || { echo "error: root or sudo is required to set root:root 4755 on $$helper" >&2; exit 1; }; \
		sudo chown root:root "$$helper" && sudo chmod 4755 "$$helper"; \
	fi || { echo "error: failed to set root:root 4755 on $$helper" >&2; exit 1; }; \
	meta="$$(stat -c '%u:%g %a' "$$helper")" || { echo "error: could not stat $$helper" >&2; exit 1; }; \
	[ "$$meta" = "0:0 4755" ] || { echo "error: $$helper metadata is '$$meta' (expected '0:0 4755')" >&2; exit 1; }; \
	echo "Configured dev sandbox helper: $$helper ($$meta root:root mode 4755)"

bundle: release
	cargo run --release --bin bundle

clean:
	cargo clean
	rm -rf target/cache target/cef_cache

help:
	@echo "Kasumi Browser development targets:"
	@echo "  make dev          Build and run in debug mode (RUST_LOG=info)"
	@echo "  make dev-release  Build and run in release mode"
	@echo "  make watch        Auto-restart on source changes (needs cargo-watch)"
	@echo "  make check        cargo check --bins and cargo check --lib"
	@echo "  make test         Run bin and lib unit tests"
	@echo "  make fmt          Format all Rust sources"
	@echo "  make lint         Verify formatting, check, and test"
	@echo "  make build        Run checks and tests"
	@echo "  make release      Optimized release build"
	@echo "  make build-windows  Cross-compile a Windows app with cargo-xwin (static CRT)"
	@echo "  make windows-staging  Build and stage Windows release files for signing"
	@echo "  make windows-installer  Compile NSIS installer from existing staging dir"
	@echo "  make build-windows-installer  Build, stage, and compile the NSIS installer"
	@echo "  make build-windows-debug-installer  Build/stage/compile a debug Windows installer (outputs *-debug-setup.exe, KASUMI_LOG_FILE-friendly)"
	@echo "  (also: make windows-staging DEBUG=1 / make windows-installer WINDOWS_PROFILE=debug)"
	@echo "  make linux-staging  Build release, stage sandboxed Linux layout, and create target/kasumi-browser-<version>-linux-<arch>.tar.gz"
	@echo "  make linux-tarball  Alias for linux-staging (stages and creates the Linux tarball)"
	@echo "  make linux-sandbox-helper  Set root:root 4755 on target/<LINUX_PROFILE>/chrome-sandbox for dev on userns-blocked hosts"
	@echo "  make bundle       Build the macOS .app bundle"
	@echo "  make clean        Remove build artifacts and runtime/CEF caches"
