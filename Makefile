.PHONY: dev dev-release watch check test fmt lint build release build-windows windows-staging windows-installer build-windows-installer bundle clean help

# Windows cross-compilation needs LLVM's clang-cl/lld-link/llvm-lib and a CEF
# distribution for Windows, not the macOS one configured in .cargo/config.toml.
LLVM_BIN ?= $(shell command -v llvm-lib >/dev/null 2>&1 && dirname "$$(command -v llvm-lib)" || echo /opt/local/libexec/llvm-22/bin)
WINDOWS_CEF_PATH ?= $(CURDIR)/.cef/cef_windows_x86_64
WINDOWS_TARGET ?= x86_64-pc-windows-msvc
WINDOWS_RELEASE_DIR = target/$(WINDOWS_TARGET)/release
WINDOWS_STAGING_DIR = target/windows-staging
MAKENSIS ?= makensis
# Keep the installer version in sync with Cargo.toml.
VERSION ?= $(shell sed -n 's/^version = "\([^"]*\)"/\1/p' Cargo.toml | head -n 1)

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
		cargo xwin build --release --target $(WINDOWS_TARGET)
	cp "$(WINDOWS_RELEASE_DIR)/kasumi_browser_client.dll" "$(WINDOWS_RELEASE_DIR)/kasumi-browser.dll"

windows-staging: build-windows
	PATH="$(LLVM_BIN):$$PATH" \
		bash scripts/stage-windows.sh "$(WINDOWS_RELEASE_DIR)" "$(WINDOWS_STAGING_DIR)"

windows-installer:
	@test -f "$(WINDOWS_STAGING_DIR)/kasumi-browser.exe" || { \
		echo "error: $(WINDOWS_STAGING_DIR)/kasumi-browser.exe is missing; run 'make windows-staging' first" >&2; \
		exit 1; \
	}
	@test -f "$(WINDOWS_STAGING_DIR)/kasumi-browser.dll" || { \
		echo "error: $(WINDOWS_STAGING_DIR)/kasumi-browser.dll is missing; run 'make windows-staging' first" >&2; \
		exit 1; \
	}
	@test -n "$(VERSION)" || { echo "error: could not read version from Cargo.toml" >&2; exit 1; }
	$(MAKENSIS) -DAPPVERSION="$(VERSION)" -DSTAGING_DIR="$(CURDIR)/$(WINDOWS_STAGING_DIR)" installer/kasumi-browser.nsi

build-windows-installer: windows-staging
	$(MAKE) windows-installer

bundle:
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
	@echo "  make bundle       Build the macOS .app bundle"
	@echo "  make clean        Remove build artifacts and runtime/CEF caches"
