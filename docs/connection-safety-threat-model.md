# Connection-safety threat model

Applies to Kasumi Browser v0.29.0. This document consolidates trust boundaries,
evidence scope, probe limits, log exposure, unrun runtime checks, and the
security review record for connection safety: native HTTPS/TLS status, the
Banking connection gate, Chromium hybrid post-quantum key exchange
(X25519MLKEM768), and the host OpenSSL probe. The
[connection-safety runtime checklist](verification/connection-safety-runtime-check.md)
and normative epic/story requirements remain authoritative; the
[PQC evidence-level ADR](decisions/adr-pqc-evidence-level.md) governs the
recorded PQC evidence level. This document describes current source and changes
no browser, CEF, navigation, TLS, log output, or redaction behavior.

## Trust boundaries

- **Browser/CEF TLS stack.** Page TLS handshakes and certificate validation run
  inside CEF/Chromium (`tauri-apps/cef-rs`) in the sandboxed browser/helper
  processes, not in Rust chrome. Chromium launch switches, including the PQC
  guard, are built in `src/app/flags.rs` (`build_browser_command_line`,
  `pqc_disabling_match`, lines 38-160). Native chrome only reads CEF's visible
  navigation entry in `src/browser/client.rs`
  (`connection_security_from_browser`): TLS 1.3/1.2/Other from `sslversion`,
  `certificate_valid = cert_status error == 0 && is_secure_connection != 0`,
  `Sslstatus::content_status()` mixed-content state (`Normal`, `Displayed`, or
  `Ran`), and missing SSL status or non-HTTP URLs map to `Unknown`
  (`connection_security_for_entry`). Native chrome names displayed or ran
  insecure mixed content in the tooltip when reported; valid HTTPS and HTTP
  tooltip text stays unchanged.
- **Host OpenSSL probe.** `scripts/verify-connection-safety.py` runs host
  `openssl s_client` (`OpenSSL 3.6.5` on the recorded macOS development host) in
  a separate process against an external endpoint or local `openssl s_server`
  fixtures. It observes the host OpenSSL stack, not CEF/Chromium, and uses host
  OpenSSL trust configuration (or `SSL_CERT_FILE` for local fixtures).
- **Banking profile.** Banking uses a dedicated isolated CEF request context at
  `<data_dir>/cache/bank`, a direct child of the profile root created
  owner-only `0700` and refusing symlinks/non-directories (`context_cache_path`
  / `resolve_context_spec` / `validate_direct_child_profile_path`,
  `src/browser/workspace_context.rs`). Credential lock-down requires
  `credentials_enable_service`, `autofill.profile_enabled`, and
  `autofill.credit_card_enabled` false, with best-effort
  `credentials_enable_autosignin` and `credentials_enable_passkeys`
  (`BANKING_REQUIRED_CREDENTIAL_PREFERENCES`,
  `BANKING_OPTIONAL_CREDENTIAL_PREFERENCES`, `apply_banking_credential_lockdown`,
  `workspace_context.rs`; applied from `on_request_context_initialized`,
  `client.rs`). Banking workspace/tab/session/history/bookmark/download/
  site-permission state is ephemeral in the app database (`is_bank_workspace` /
  `is_ephemeral_workspace` / `is_ephemeral_tab`,
  `src/browser/hibernation/workspace_state.rs`; `session_snapshots`
  filters ephemeral workspaces, `src/browser/hibernation.rs`). On
  last-tab close or exit, asynchronous cleanup clears connections, cache, auth
  credentials, certificate exceptions, cookies, and the store before removing
  the context and `bank` directory (`start_bank_cleanup` /
  `finish_bank_cleanup_success`, `src/browser/hibernation/banking.rs`);
  failures log, show one deduped toast (`queue_bank_toast`, `banking.rs`),
  stay fail-closed, and persist a next-launch report with nonzero exit
  (`fail_incomplete_bank_cleanup_on_exit`, `banking.rs`).
- **URL reputation and threat feeds.** Cached threat-feed entries live in SQLite
  `threat_feed_entries` and are mirrored into an immutable snapshot owned by the
  dedicated `kasumi-reputation` worker thread (`src/browser/reputation.rs`,
  `src/browser/adblocker.rs` main-frame deferral, `src/browser/hibernation.rs`
  pending callback/interstitial lifecycle). Local feeds come from cached entries
  or `<data_dir>/threat-feeds/*.txt` scanned on the worker with a per-file size
  bound; no feed parsing, SQLite, or network work runs on CEF UI/IO threads.
  Optional hashed-prefix lookup is disabled unless the user supplies a Web Risk
  / Safe Browsing API key or proxy endpoint; it sends only the first four
  SHA-256 bytes as base64url plus fixed threat types. The user API key is
  attached only in curl config on stdin, never argv or logs, and no shared key
  is embedded in shipped source/build/config (INV-11). Remote failures/timeouts
  keep the local verdict and log a host-only target plus a key-redacted short
  error. A matched main-frame navigation is canceled into a native interstitial
  (never a visible `about:blank`) and does not record history (INV-5).
- **Chrome internal pages.** `src/browser/chrome_pages.rs` owns a static CEF 158
  allowlist/classifier for supported `chrome://` diagnostic pages and contains
  no filesystem or browser-profile access; Kasumi never reads, discovers, or
  imports an installed Chrome/Chromium/Edge profile for these pages. Supported
  `chrome://` URLs pass through CEF after Banking policy checks, unsupported or
  malformed `chrome://` navigations are canceled before CEF spawn/load into the
  shared native explanation interstitial naming the requested URL
  (`chrome://settings` points to Kasumi's native Settings rather than fabricated
  WebUI), and supported main-frame load failures show the native explanation
  with URL/error detail. `chrome://` pages never record history/title updates,
  session restore accepts only supported `chrome://` URLs, and private tabs keep
  their state in memory only (INV-8). Live checks remain documented unrun /
  owner-required in
  [docs/verification/chrome-settings-runtime-check.md](verification/chrome-settings-runtime-check.md).
- **OS trust store.** CEF/Chromium certificate trust and revocation decisions
  use platform trust configuration (macOS Keychain, Windows certificate store,
  or a Linux CA bundle if Linux support is enabled later). Kasumi adds no
  custom CA validation, pinning, or trust override. Host OpenSSL probe trust
  decisions are separate from the browser's OS trust store. Banking
  certificate-error cancellation runs after CEF detects an error
  (`on_certificate_error`); it does not validate certificates itself.
  Normal-workspace certificate handling stays unchanged.

## PQC evidence scope

Hybrid post-quantum key exchange (X25519MLKEM768) stays enabled by default
(INV-9), and the launch-switch guard keeps disabling switches out of the browser
command line (INV-10). Each verification method observes a different stack:

| Method | Observed stack | What it establishes | Evidence level / limits |
| --- | --- | --- | --- |
| Host OpenSSL endpoint probe (`scripts/verify-connection-safety.py`) | Host `OpenSSL 3.6.5` on the macOS development host | Recorded endpoint negotiated TLS 1.3 `X25519MLKEM768` with certificate/hostname verification; `--groups X25519` negative path failed as expected; `--cert-error-endpoint` observed a certificate error | Executed and recorded in the checklist (v0.25.0, macOS). Host OpenSSL only; does not inspect CEF/Chromium. |
| Deterministic local fixture suite (`test_verify_connection_safety.py`, 27 offline tests) | Host `OpenSSL 3.6.5` plus local `openssl s_server` loopback fixtures with ephemeral `openssl req` self-signed certs trusted via `SSL_CERT_FILE` | Trusted PQC PASS, untrusted/hostname-mismatch FAIL, negative X25519 record, `--cert-error-expect` matching, IPv6/SNI rules, timeout kill/reap, early-close diagnostics | Executed and recorded (v0.26.3, macOS, offline). Fixture-level evidence only; PQC-group fixtures skip when host OpenSSL lacks `X25519MLKEM768`. |
| PQC launch-switch guard (`build_browser_command_line`, `pqc_disabling_match`, `pqc_disabling_entries`, `src/app/flags.rs`) | Kasumi source plus automated source-level/unit tests | Disabling tokens `postquantum`/`post-quantum`/`post_quantum`/`mlkem`/`ml_kem`/`kyber` and switches `ssl-version-max`/`disable-post-quantum-key-exchange`/`disable-post-quantum` rejected case-insensitively with `tracing::error!` and omitted, keeping safe siblings | Automated source-level tests only (v0.26.5). Not runtime verification. |
| Browser CEF/Chromium TLS handshake | Browser/CEF TLS stack | Whether a real browser handshake negotiates `X25519MLKEM768` and which certificate/trust path it uses | **Unobserved / unrun / owner-required.** Native URL-bar status reports only TLS 1.3/1.2/Other from CEF's SSL summary, not the key-exchange group, so it cannot prove PQC. |

No browser-side PQC verification is claimed from the host OpenSSL probe or
local fixtures. The ADR records this narrowed evidence level with owner HITL
sign-off pending (ticket #88).

## Banking connection gate scope

Banking connection policy lives in the owning Banking module
`src/browser/hibernation/banking.rs` (classifier
`banking_navigation_action` / metadata `banking_frame_is_main`, outcome
`banking_navigation_outcome`, upgrade/spawn normalizers, certificate-error
`certificate_error_event`, redaction logs). `TabRequestHandler` in
`src/browser/adblocker.rs` is a thin CEF adapter that extracts CEF inputs,
calls that policy, emits the returned event, and returns the cancel code.
`banking_frame_is_main` treats a missing frame as the main frame so it cannot
bypass the gate. `create_tab_client` passes
`is_bank = matches!(context_bucket, ContextBucket::Bank)`; non-Banking tabs and
non-main-frame navigations return `Continue` with no Banking event.

- **Main-frame plain-HTTP GET upgrade.** `upgrade_http_to_https` switches only
  `http` to `https` and strips an explicit `:80`. The outcome returns cancel
  code `1` plus `BrowserEvent::BankingHttpsUpgrade`;
  `handle_banking_https_upgrade` validates the target with
  `normalize_banking_https_target` (HTTPS only), retargets the pending
  navigation watchdog (`retarget_pending_http_target`), updates top-frame/tab
  URL, and loads HTTPS into the live main frame, or recovers a missing
  browser/main frame with cleanup and an HTTPS spawn that counts toward the same
  cap. Consecutive upgrades are capped at three per tab
  (`MAX_BANKING_HTTPS_UPGRADE_ATTEMPTS = 3`); the next upgrade logs a warning
  and queues one deduped Banking error toast without mutating tab, attempt, or
  watchdog state. Attempts reset only on a committed HTTPS `AddressChange` for
  a live Banking tab (`is_https_navigation_url`) and are removed on close,
  shutdown, or Bank removal.
- **Blocks.** Cancel code `1` plus `BankingConnectionBlocked` (URL and reason)
  is emitted for: non-GET plain-HTTP navigations (for example POST, which never
  upgrades and never reissues as GET); missing request or empty URL; unapproved
  or malformed schemes. Approved internal schemes are exact ASCII-case-insensitive
  `about:blank`, parseable `chrome-devtools:`/`devtools:`, and `view-source:`
  only over an independently parsed `https:` URL; `view-source:` over `http:`
  or another/malformed scheme and malformed plain-HTTP URLs are blocked.
- **Certificate errors.** `on_certificate_error` returns `0` (cancel
  immediately). `certificate_error_event` takes an explicit main-frame scope
  and emits `BankingConnectionBlocked` only for Banking main-frame requests;
  normal tabs emit no Banking event and keep existing behavior. CEF's
  `certificate_query.cc` already hard-denies non-main-frame certificate errors
  before calling `on_certificate_error`, so Banking subresource certificate
  errors never reach the handler or produce a top-level Banking toast; the
  handler seam also rejects non-main-frame events defensively. Certificate-error
  toasts are deduplicated to one per Banking navigation and shown only when the
  Banking workspace is active.
- **Spawn normalization.** Banking spawns pass through
  `normalize_banking_spawn_url` in `queue_browser_spawn` /
  `drain_browser_spawns` / `spawn_browser`: plain-HTTP spawn targets normalize
  to HTTPS before context acquisition, pending-check/tab URL updates, or CEF
  creation; invalid or blocked spawns cancel pending spawn state, log an error,
  queue one deduped Banking toast, and fail closed without a requeue loop.
  Normal workspace spawns never use this helper.
- **Subframe and mixed-content limits.** The Banking classifier gates
  main-frame navigations only; subframe navigations and subresource requests
  are not classified by the Banking scheme gate (`!is_main_frame` returns
  `Continue`; the adblock `ResourceRequestHandler` is independent). The gate
  does not implement mixed-content blocking or upgrading for HTTP subresources
  on an HTTPS Banking page; Chromium's normal mixed-content handling applies.
  Native status mapping reads `sslversion`, `cert_status`,
  `is_secure_connection`, and `Sslstatus::content_status()`, and native chrome
  names displayed or ran insecure mixed content in the connection tooltip when
  CEF reports it; mixed-content state is never reported as a Banking gate block.

## Probe limits

`scripts/verify-connection-safety.py` is a host-side manual smoke helper, not
a browser test.

- **Command construction and endpoint verification.** `build_openssl_command`
  passes `-verify_return_error` for the PQC probe (`verify=True`), verifies
  hostnames with `-verify_hostname` and IP literals with `-verify_ip`, defaults
  SNI to the endpoint host for hostnames, omits SNI for IP literals unless
  `--servername` is given, and parses bracketed IPv6 (default port 443);
  unbracketed multi-colon IPv6 fails closed as malformed. `probe_pqc` passes
  only when `openssl` exits 0, the handshake completed, the negotiated group is
  `X25519MLKEM768`, and no certificate error was reported
  (`parse_certificate_error == "none"`). Untrusted, expired,
  hostname-mismatched, or otherwise unverifiable endpoints fail nonzero and
  record the observed group and certificate error.
- **Certificate-error probe scope.** `probe_certificate_error` runs with
  `verify=False` (no `-verify_return_error`) and passes when the handshake
  completes and OpenSSL reports any non-`none` certificate error from
  `Verification error:`, `verify error:num=`, or a nonzero
  `Verify return code:` line. `--cert-error-expect TEXT` optionally matches the
  observed error case-insensitively as a substring; when omitted, any
  certificate error is accepted generically. An unexpected error or no error
  fails nonzero and records the observed error. The probe deliberately does not
  validate trust; it only observes that OpenSSL reports an error.
- **Other limits.** `run_openssl` applies `--timeout` (default 25s) and
  kills/reaps a stalled child (`_terminate_and_reap`); `--groups` exercises the
  negative path; `--record` writes JSON (`result`, `endpoints`, `protocol`,
  `negotiated_group`, `certificate_error`, nested `pqc`/`cert_error`). The
  script observes host OpenSSL only: it cannot prove what CEF/Chromium trusts,
  how Chromium handles certificate exceptions, or which group a browser
  handshake negotiates. External endpoints depend on host network, host OpenSSL
  version, and time; local fixtures cover the script only. Browser CEF PQC
  verification and Windows/Linux probes remain unrun.

## Logging exposure

- **Destination.** The main browser process initializes logging with
  `tracing_subscriber::fmt::init()` (`src/lib.rs`), which writes tracing
  records to stdout/stderr as configured by the host process/log capture. These
  logs are not written to the app SQLite database (`kasumi_browser.db`).
- **Persistence boundaries.** Banking workspaces and tabs are ephemeral
  (`is_ephemeral_*`, `workspace_state.rs`) and excluded from session
  snapshots (`session_snapshots`, `hibernation.rs`), workspace
  snapshots, and history/visit recording (`AddressChange` skips ephemeral tabs,
  `hibernation.rs`); Banking bookmarks, downloads, and site
  permissions stay memory-only. The dedicated CEF Banking profile under
  `<data_dir>/cache/bank` exists on disk only until close/exit cleanup removes
  it. The next-launch cleanup failure report
  `<data_dir>/cache/.bank-cleanup-failure.txt` (`workspace_context.rs`)
  is mode `0600`, bounded to 8 KiB/2048 characters, and
  `sanitize_report_message` replaces control/format characters with spaces;
  current callers persist cleanup step/error text (which can contain local
  paths/OS errors), not browsing URLs, but this is not a URL redaction boundary.
- **Source log sites where Banking URLs can appear.** Banking URL trace sites
  now reduce URLs with `redact_banking_url` in
  `src/browser/hibernation/banking.rs`: only lowercased scheme and host are
  emitted, while path, query, fragment, port, and userinfo are omitted. Blocked
  and upgraded navigation logs contain only tab id, scheme, host, and reason
  (`log_banking_navigation_blocked` / `log_banking_navigation_upgraded`).
  Malformed URLs emit at most a safe scheme token and an empty host.

  | Source site | Logged fields | Redaction |
  | --- | --- | --- |
  | `handle_banking_https_upgrade` (`hibernation.rs`) | upgraded Banking target, tab id, reason | redacted: scheme + host only |
  | missing browser/frame recovery (`hibernation.rs`) | recovered Banking target, spawn mode | redacted: scheme + host only |
  | `queue_browser_spawn` (`hibernation.rs`) | queued Banking spawn URL, mode | redacted: scheme + host only |
  | `drain_browser_spawns` (`hibernation.rs`) | normalized Banking spawn URL | redacted: scheme + host only |
  | `retry_blank_initial_navigations` (`hibernation.rs`) | current frame URL on committed/reissued Banking initial navigation | redacted: scheme + host only |
  | `spawn_browser` (`hibernation.rs`) | normalized/spawned Banking URL, tab id, generation | redacted: scheme + host only |
  | `reopen_closed_tab` (`hibernation.rs`) | reopened Banking closed-tab URL | redacted: scheme + host only |
  | `AddressChange` (`hibernation.rs`) | committed initial Banking navigation URL | redacted: scheme + host only |
  | `BankingConnectionBlocked` (`hibernation.rs`) | blocked Banking URL, reason, tab id | redacted: tab id, scheme, host, reason only |
  | `on_load_end` (`client.rs`) | main-frame URL, HTTP status, tab id (Banking redacted) | redacted: scheme + host only for Banking; normal tabs retain URL |
  | `on_load_error` (`client.rs`) | error code/text and failed URL (Banking redacted) | redacted: scheme + host only for Banking; normal tabs retain URL |
  | `on_favicon_urlchange` (`client.rs`) | favicon URL list for the tab (Banking redacted) | redacted: scheme + host only for Banking; normal tabs retain URLs |
  | Additional: favicon loaded URL (`hibernation.rs`), debug blocked resource URL (`adblocker.rs`), media permission requesting origin (`client.rs`, origin without path/query) | favicon URL / blocked resource URL / origin | Banking favicon URLs redacted to scheme + host; adblock debug URL redacted to scheme + host for Banking tabs only (normal tabs retain existing text); media origin already omits path/query |

- **Retained vs redacted.** Banking blocked/upgraded logs retain only tab id,
  scheme, host, and reason; all listed Banking URL trace sites redact path,
  query, fragment, port, and userinfo (scheme + host only). Normal-workspace
  URLs in those generic trace sites keep their existing text, and retained
  non-URL context includes tab ids, HTTP status codes, error codes/text,
  blocked reason strings, and requesting origins. The 4096-byte URL truncation
  at `AddressChange` ingestion and control/format character sanitization plus
  length caps in `.bank-cleanup-failure.txt` remain. Native Banking toasts show
  the classifier reason without the URL. Treat stdout/stderr logs as sensitive
  when Banking is used, but Banking URL paths/queries/credentials are no longer
  emitted by these trace sites.

## Unrun owner-required checks

Unless a recorded executed result appears in the
[connection-safety runtime checklist](verification/connection-safety-runtime-check.md),
the following runtime checks are **unrun / owner-required** and are not claimed
as passed:

- **Browser CEF/Chromium PQC handshake** observing `X25519MLKEM768` — unrun /
  owner-required; ADR owner HITL sign-off pending (ticket #88). Do not infer it
  from the host OpenSSL probe or fixtures.
- **Platform probes:** Windows endpoint/certificate-error probes and Windows
  runtime checks — unrun / owner-required. Linux support is unavailable behind
  the fail-closed launch gate; no Linux runtime verification is claimed.
- **Banking credential lock-down and cleanup runtime callbacks** — recorded as
  unrun items in the
  [workspace/Banking runtime checklist](verification/workspace-banking-runtime-check.md);
  keep that checklist's markers authoritative.
- **URL reputation live CEF/runtime checks** — the dedicated
  `kasumi-reputation` worker, main-frame `CONTINUE_ASYNC` interception, native
  malicious-navigation interstitial, feed reload, optional real hashed-prefix
  lookup, and thread/pump observation are recorded as **unrun / owner-required**
  in the [URL reputation runtime checklist](verification/url-reputation-runtime-check.md);
  automated tests are source-level evidence only.
- **Chrome settings and diagnostics live CEF/runtime checks** — supported
  `chrome://` pages from the omnibox/palette in normal and private tabs,
  unsupported `chrome://settings`/`chrome://extensions` explanation and
  in-page-link interception, forced supported-page load failure, private
  restart, and no installed Chrome profile access are recorded as
  **unrun / owner-required** in the
  [chrome settings runtime checklist](verification/chrome-settings-runtime-check.md);
  automated `settings_access_*` tests are source-level evidence only.
- **Executed evidence that does exist:** the owner-executed macOS v0.26.8
  manual runtime checklist rows 1–13 (PASS, 2026-12-27; live Banking gate and
  native URL-bar/status checks), the macOS host OpenSSL endpoint probe (v0.25.0),
  the 27-test deterministic local fixture suite (v0.26.3), and automated
  source-level/unit/render tests (v0.26.1-v0.26.5). The manual macOS rows cover
  only that platform's live behavior; they are not browser PQC handshake
  verification and do not cover Windows or Linux.

## Evidence rules

- Per [AGENTS.md](../AGENTS.md) section 2.6, every claim must name its evidence
  level: executed host OpenSSL probe, deterministic local OpenSSL fixtures,
  automated source-level/unit/render tests, or unrun/owner-required. Synthetic,
  fake-backed, source-string, fixture, or host-OpenSSL evidence must never be
  recorded as browser/CEF runtime verification.
- A runtime claim must cite a recorded executed check (version, date, platform,
  result) in the verification checklist. Unrun checks stay explicitly marked
  and must not be presented as passed; platform disclosure (macOS executed,
  Windows unrun, Linux unavailable) stays authoritative.
- The verification checklist and normative epic/story requirements remain
  authoritative over this summary. Update this document when cited source,
  checklist rows, or the ADR change; do not copy unrun items into passed
  columns.

## Security review record

- **Date and scope:** 2026-12-27, story #89 (v0.26.6). Documentation-only
  change: this threat model, README/checklist links, a release-coupling test,
  and version/roadmap sync. No browser, CEF, navigation, TLS, log output, or
  redaction behavior changed.
- **Documentation review outcome:** prepared and cross-checked against current
  source (`src/browser/adblocker.rs`, `client.rs`, `hibernation.rs`,
  `hibernation/banking.rs`, `hibernation/workspace_state.rs`,
  `workspace_context.rs`, `src/app/flags.rs`, `src/lib.rs`), the PQC ADR, and
  the runtime checklist. Automated coupling assertions pin the required links,
  sections, and evidence markers. This is source/documentation review only.
- **v0.26.9 completion-gate update (2026-12-27):** the owner executed manual
  checklist rows 1–13 on macOS v0.26.8 (PASS), and the epic #31 completion-gate
  record (`_bmad-output/initiative-hardening-and-integrations/tickets/epic-connection-safety-pqc/epic-connection-safety-pqc-completion-gate.md`)
  records the whole-codebase `bmad-review` lens outcomes and source-only
  `security-audit` outcome: no blocking or high-severity findings were
  confirmed; non-blocking source findings (including the medium desktop-capture
  authorization source-binding gap and low download/CI/installer hardening
  items) and unrun browser CEF/Chromium PQC handshake and Windows/Linux checks
  remain explicit accepted-open or `needs_validation` items. Source-only
  outcomes are not runtime validation; runtime-validated evidence is limited to
  the owner macOS v0.26.8 rows 1–13 and the recorded macOS host OpenSSL probe
  plus fixtures. Owner closure confirmation was recorded on 2026-12-27 after
  the project owner reviewed this gate outcome and directed closure.
- **v0.26.10 version sync (2026-12-27; updated 2026-12-28):** source-level
  Windows native chrome surface-recovery handling, a vendored `wgpu-hal` DX12
  CPU-descriptor workaround for Windows 10 WARP, and the separated Windows
  runtime checklist (issue #102) were added. Checklist row 8 (WARP
  tooltip/sidebar chrome scaling) is recorded PASS from an owner-executed
  Windows 10 WARP run on 2026-12-28; rows 1–7 remain unrun/owner-required. No
  connection-safety behavior, trust boundary, probe, log exposure, or runtime
  evidence changed, and browser CEF/Chromium PQC and Windows/Linux
  connection-safety probes remain unrun/owner-required.
- **v0.26.11 hardening update (2026-12-29, story #93):** Banking connection
  policy moved into `src/browser/hibernation/banking.rs` with the CEF request
  handler kept as a thin adapter; Banking URL trace sites now redact path,
  query, fragment, port, and userinfo (blocked/upgraded logs retain only tab
  id, scheme, host, and reason); Banking certificate-error toasts are scoped to
  one per navigation and only the active Banking workspace, and subresource
  certificate errors produce no top-level Banking toast; CEF
  `Sslstatus::content_status()` mixed-content state is inspected and named in
  the connection tooltip while valid HTTPS/HTTP tooltip text is unchanged; and
  the hibernation test suite is split along module boundaries with preserved
  coverage. This is source-level/helper-test evidence only: live CEF
  verification of the new mixed-content tooltip, toast scoping, and Banking
  log redaction remains unrun/owner-required, and no new runtime verification is
  claimed.
- **v0.27.0 version sync (2026-12-29, story #58):** download quarantine and
  asynchronous scan verdicts were added (`src/browser/download_scan.rs`,
  `<data_dir>/quarantine`, Scanning/Blocked download states, and macOS xattr /
  Windows MOTW or Defender / Linux local `clamd` hooks). This does not change
  connection-safety trust boundaries, Banking navigation gating, probes,
  logging exposure, or the executed v0.26.8 owner checklist rows; download
  platform runtime smoke remains unrun/owner-required in
  [docs/verification/download-quarantine-runtime-check.md](verification/download-quarantine-runtime-check.md)
  and its automated tests are source-level evidence only.
- **v0.28.0 version sync (2026-12-29, story #65):** URL reputation and cached
  threat feeds were added (`src/browser/reputation.rs`,
  SQLite `threat_feed_entries`, main-frame `CONTINUE_ASYNC` deferral, native
  malicious-navigation interstitial, optional user-key/proxy hashed-prefix
  lookup, and Settings privacy controls). This adds a new threat-data boundary
  (local cached feeds plus opt-in remote hash-prefix lookup) without changing
  connection-safety TLS, Banking gating, probes, or the executed v0.26.8 owner
  checklist rows; live CEF/runtime URL-reputation checks remain
  unrun/owner-required in
  [docs/verification/url-reputation-runtime-check.md](verification/url-reputation-runtime-check.md)
  and automated tests are source-level evidence only. No shared API key is
  embedded; user keys are redacted from Debug/logs and never placed in argv.
- **v0.28.1 version sync (2026-12-30, roadmap):** added the planned P2
  Tor-routed private workspace roadmap row (epic #107, stories #108/#109).
  This is a roadmap/documentation change only and does not change
  connection-safety trust boundaries, Banking gating, probes, logging
  exposure, or the recorded runtime evidence.
- **v0.29.0 version sync (2026-12-30, story #53):** added the static CEF 158
  `chrome://` page allowlist/classifier (`src/browser/chrome_pages.rs`), native
  command-palette rows, native explanations for unsupported pages and supported
  load failures, history/restore/private handling, and the
  [chrome settings runtime checklist](verification/chrome-settings-runtime-check.md).
  No Chrome profile is read or imported; this does not change connection-safety
  TLS, Banking gating, probes, logging exposure, or the executed v0.26.8 owner
  checklist rows. Live CEF chrome-page checks remain unrun/owner-required and
  automated `settings_access_*` tests are source-level evidence only.
- **Security-owner sign-off:** accepted for epic closure by the project
  owner's recorded confirmation (2026-12-27) after reviewing the documented gaps
  — no Banking URL redaction at the listed trace sites, main-frame-only Banking
  navigation gating, no main-frame filter in `on_certificate_error`,
  mixed-content state not inspected or surfaced, the unrun browser CEF PQC
  handshake, and the non-blocking findings above. The later v0.26.11 hardening
  update above closes the Banking URL redaction and mixed-content-surfacing
  gaps at helper/source-level and documents CEF's main-frame-only certificate-
  error callback plus the handler scope seam; the Banking navigation gate
  remains intentionally main-frame-only, and no runtime verification is added.
  No human security-owner approval beyond that owner closure decision and this
  source-level update is claimed. Browser CEF/Chromium PQC handshake,
  Windows/Linux runtime checks, and non-blocking follow-ups remain
  pending / owner-required or accepted-open until executed or tracked.
