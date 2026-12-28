# Connection-safety threat model

Applies to Kasumi Browser v0.26.10. This document consolidates trust boundaries,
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
  navigation entry in `src/browser/client.rs:63-86`
  (`connection_security_from_browser`): TLS 1.3/1.2/Other from `sslversion`,
  `certificate_valid = cert_status error == 0 && is_secure_connection != 0`, and
  missing SSL status or non-HTTP URLs map to `Unknown`
  (`connection_security_for_entry`, `client.rs:37-52`).
- **Host OpenSSL probe.** `scripts/verify-connection-safety.py` runs host
  `openssl s_client` (`OpenSSL 3.6.5` on the recorded macOS development host) in
  a separate process against an external endpoint or local `openssl s_server`
  fixtures. It observes the host OpenSSL stack, not CEF/Chromium, and uses host
  OpenSSL trust configuration (or `SSL_CERT_FILE` for local fixtures).
- **Banking profile.** Banking uses a dedicated isolated CEF request context at
  `<data_dir>/cache/bank`, a direct child of the profile root created
  owner-only `0700` and refusing symlinks/non-directories (`context_cache_path`
  / `resolve_context_spec` / `validate_direct_child_profile_path`,
  `src/browser/workspace_context.rs:205-331`). Credential lock-down requires
  `credentials_enable_service`, `autofill.profile_enabled`, and
  `autofill.credit_card_enabled` false, with best-effort
  `credentials_enable_autosignin` and `credentials_enable_passkeys`
  (`BANKING_REQUIRED_CREDENTIAL_PREFERENCES`,
  `BANKING_OPTIONAL_CREDENTIAL_PREFERENCES`, `apply_banking_credential_lockdown`,
  `workspace_context.rs:958-1055`; applied from `on_request_context_initialized`,
  `client.rs:634`). Banking workspace/tab/session/history/bookmark/download/
  site-permission state is ephemeral in the app database (`is_bank_workspace` /
  `is_ephemeral_workspace` / `is_ephemeral_tab`,
  `src/browser/hibernation/workspace_state.rs:236-270`; `session_snapshots`
  filters ephemeral workspaces, `src/browser/hibernation.rs:3458-3478`). On
  last-tab close or exit, asynchronous cleanup clears connections, cache, auth
  credentials, certificate exceptions, cookies, and the store before removing
  the context and `bank` directory (`start_bank_cleanup` /
  `finish_bank_cleanup_success`, `src/browser/hibernation/banking.rs:746-795`);
  failures log, show one deduped toast (`queue_bank_toast`, `banking.rs:679-701`),
  stay fail-closed, and persist a next-launch report with nonzero exit
  (`fail_incomplete_bank_cleanup_on_exit`, `banking.rs:909-960`).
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
| PQC launch-switch guard (`build_browser_command_line`, `pqc_disabling_match`, `pqc_disabling_entries`, `src/app/flags.rs:36-160`) | Kasumi source plus automated source-level/unit tests | Disabling tokens `postquantum`/`post-quantum`/`post_quantum`/`mlkem`/`ml_kem`/`kyber` and switches `ssl-version-max`/`disable-post-quantum-key-exchange`/`disable-post-quantum` rejected case-insensitively with `tracing::error!` and omitted, keeping safe siblings | Automated source-level tests only (v0.26.5). Not runtime verification. |
| Browser CEF/Chromium TLS handshake | Browser/CEF TLS stack | Whether a real browser handshake negotiates `X25519MLKEM768` and which certificate/trust path it uses | **Unobserved / unrun / owner-required.** Native URL-bar status reports only TLS 1.3/1.2/Other from CEF's SSL summary, not the key-exchange group, so it cannot prove PQC. |

No browser-side PQC verification is claimed from the host OpenSSL probe or
local fixtures. The ADR records this narrowed evidence level with owner HITL
sign-off pending (ticket #88).

## Banking connection gate scope

The gate lives in `TabRequestHandler::on_before_browse`
(`src/browser/adblocker.rs:602-621`) and the pure classifier
`banking_navigation_action` / `banking_navigation_outcome`
(`adblocker.rs:458-566`). `banking_frame_is_main` (`adblocker.rs:450-452`)
treats a missing frame as the main frame so it cannot bypass the gate.
`create_tab_client` passes `is_bank = matches!(context_bucket, ContextBucket::Bank)`
(`src/browser/client.rs:1800-1870`); non-Banking tabs and non-main-frame
navigations return `Continue` with no Banking event.

- **Main-frame plain-HTTP GET upgrade.** `upgrade_http_to_https`
  (`adblocker.rs:435-446`) switches only `http` to `https` and strips an
  explicit `:80`. The outcome returns cancel code `1` plus
  `BrowserEvent::BankingHttpsUpgrade`; `handle_banking_https_upgrade`
  (`src/browser/hibernation.rs:4507-4636`) validates the target with
  `normalize_banking_https_target` (HTTPS only), retargets the pending
  navigation watchdog (`retarget_pending_http_target`), updates top-frame/tab
  URL, and loads HTTPS into the live main frame, or recovers a missing
  browser/main frame with cleanup and an HTTPS spawn that counts toward the same
  cap. Consecutive upgrades are capped at three per tab
  (`MAX_BANKING_HTTPS_UPGRADE_ATTEMPTS = 3`, `hibernation.rs:398`); the next
  upgrade logs a warning and queues one deduped Banking error toast without
  mutating tab, attempt, or watchdog state. Attempts reset only on a committed
  HTTPS `AddressChange` for a live Banking tab (`is_https_navigation_url`,
  `hibernation.rs:1251`, and the `AddressChange` handler around
  `hibernation.rs:6315-6380`) and are removed on close, shutdown, or Bank
  removal.
- **Blocks.** Cancel code `1` plus `BankingConnectionBlocked` (URL and reason)
  is emitted for: non-GET plain-HTTP navigations (for example POST, which never
  upgrades and never reissues as GET); missing request or empty URL; unapproved
  or malformed schemes. Approved internal schemes are exact ASCII-case-insensitive
  `about:blank`, parseable `chrome-devtools:`/`devtools:`, and `view-source:`
  only over an independently parsed `https:` URL; `view-source:` over `http:`
  or another/malformed scheme and malformed plain-HTTP URLs are blocked.
- **Certificate errors.** `on_certificate_error` (`adblocker.rs:623-635`)
  returns `0` (cancel immediately). `certificate_error_event`
  (`adblocker.rs:570-581`) emits `BankingConnectionBlocked` only for Banking
  tabs; normal tabs emit no Banking event and keep existing behavior. CEF's
  certificate-error callback has no frame parameter, so this cancel has no
  main-frame filter: certificate errors in any frame of a Banking browser are
  cancelled.
- **Spawn normalization.** Banking spawns pass through
  `normalize_banking_spawn_url` (`hibernation.rs:1258-1285`) in
  `queue_browser_spawn` / `drain_browser_spawns` / `spawn_browser`
  (`hibernation.rs:4654-4920`): plain-HTTP spawn targets normalize to HTTPS
  before context acquisition, pending-check/tab URL updates, or CEF creation;
  invalid or blocked spawns cancel pending spawn state, log an error, queue one
  deduped Banking toast, and fail closed without a requeue loop. Normal
  workspace spawns never use this helper.
- **Subframe and mixed-content limits.** The Banking classifier gates
  main-frame navigations only; subframe navigations and subresource requests
  are not classified by the Banking scheme gate (`!is_main_frame` returns
  `Continue`; the adblock `ResourceRequestHandler` is independent). The gate
  does not implement mixed-content blocking or upgrading for HTTP subresources
  on an HTTPS Banking page; Chromium's normal mixed-content handling applies.
  Native status mapping (`client.rs:74-84`) reads `sslversion`, `cert_status`,
  and `is_secure_connection` but does not inspect `Sslstatus::content_status()`,
  so mixed-content state is not surfaced in native chrome.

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
  `tracing_subscriber::fmt::init()` (`src/lib.rs:4309`), which writes tracing
  records to stdout/stderr as configured by the host process/log capture. These
  logs are not written to the app SQLite database (`kasumi_browser.db`).
- **Persistence boundaries.** Banking workspaces and tabs are ephemeral
  (`is_ephemeral_*`, `workspace_state.rs:236-270`) and excluded from session
  snapshots (`session_snapshots`, `hibernation.rs:3458-3478`), workspace
  snapshots, and history/visit recording (`AddressChange` skips ephemeral tabs,
  `hibernation.rs:6342-6377`); Banking bookmarks, downloads, and site
  permissions stay memory-only. The dedicated CEF Banking profile under
  `<data_dir>/cache/bank` exists on disk only until close/exit cleanup removes
  it. The next-launch cleanup failure report
  `<data_dir>/cache/.bank-cleanup-failure.txt` (`workspace_context.rs:1235-1275`)
  is mode `0600`, bounded to 8 KiB/2048 characters, and
  `sanitize_report_message` replaces control/format characters with spaces;
  current callers persist cleanup step/error text (which can contain local
  paths/OS errors), not browsing URLs, but this is not a URL redaction boundary.
- **Source log sites where Banking URLs can appear.** All URL-bearing trace
  sites retain the full URL unredacted (scheme, host, path, query, fragment):

  | Source site | Logged fields | Redaction |
  | --- | --- | --- |
  | `src/browser/hibernation.rs:4567` (`handle_banking_https_upgrade`) | upgraded HTTPS Banking URL, tab id | none; full URL |
  | `src/browser/hibernation.rs:4632` (missing browser/frame recovery) | recovered HTTPS Banking URL, spawn mode | none; full URL |
  | `src/browser/hibernation.rs:4668` (`queue_browser_spawn`) | queued spawn URL (including Banking), mode | none; full URL |
  | `src/browser/hibernation.rs:4708` (`drain_browser_spawns`) | original and normalized Banking spawn URLs | none; both URLs |
  | `src/browser/hibernation.rs:4806`, `:4813` (`retry_blank_initial_navigations`) | current frame URL on committed/reissued initial navigation | none; full URL |
  | `src/browser/hibernation.rs:4891`, `:5015` (`spawn_browser`) | normalized Banking spawn URL; spawned browser URL, tab id, generation | none; full URL |
  | `src/browser/hibernation.rs:3436` (`reopen_closed_tab`) | reopened closed-tab URL (`closed.url`; Banking entries can remain in `recently_closed` while another Banking tab stays open) | none; full URL |
  | `src/browser/hibernation.rs:6340` (`AddressChange`) | committed initial navigation URL (includes Banking) | no URL redaction; capped at 4096 UTF-8 bytes at `on_address_change` (`client.rs:1164`) |
  | `src/browser/hibernation.rs:6439` (`BankingConnectionBlocked`) | blocked Banking URL, reason, tab id | none; full URL and reason |
  | `src/browser/client.rs:1039` (`on_load_end`) | main-frame URL, HTTP status, tab id | none; full URL |
  | `src/browser/client.rs:1095` (`on_load_error`) | error code/text and failed URL (Banking URL) | none; full URL |
  | `src/browser/client.rs:1201` (`on_favicon_urlchange`) | favicon URL list for the tab | none; full URLs |
  | Additional: `hibernation.rs:6833` (favicon loaded URL), `adblocker.rs:408` (debug-only blocked request URL for any tab), `client.rs:842` (media permission requesting origin) | favicon URL / blocked resource URL / origin | none; retained (`:842` logs origin, not full path/query) |

- **Retained vs redacted.** Retained unredacted: full URLs, tab ids, HTTP
  status codes, error codes/text, blocked reason strings, favicon URLs, and
  requesting origins. Redacted: none of the URL-bearing trace sites redact,
  hash, or strip query strings. The only transformations are the 4096-byte URL
  truncation at `AddressChange` ingestion (`client.rs:1164`) and control/format
  character sanitization plus length caps in `.bank-cleanup-failure.txt`. Native
  Banking toasts show the classifier reason without the URL. Treat
  stdout/stderr logs as sensitive when Banking is used.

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
- **Security-owner sign-off:** accepted for epic closure by the project
  owner's recorded confirmation (2026-12-27) after reviewing the documented gaps
  — no Banking URL redaction at the listed trace sites, main-frame-only Banking
  navigation gating, no main-frame filter in `on_certificate_error`,
  mixed-content state not inspected or surfaced, the unrun browser CEF PQC
  handshake, and the non-blocking findings above. No human security-owner
  approval beyond that owner closure decision is claimed; browser CEF/Chromium
  PQC handshake, Windows/Linux runtime checks, and non-blocking follow-ups
  remain pending / owner-required or accepted-open until executed or tracked.
