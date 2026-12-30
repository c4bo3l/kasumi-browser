# Connection safety and PQC runtime verification

This checklist records the connection-safety evidence for HTTPS/TLS status,
post-quantum hybrid key exchange (X25519MLKEM768), and the Banking connection
gate. Unit tests cover the native chrome status mapping and Banking navigation
decisions; this document records the endpoint probe and the checks that still
need a live CEF runtime or hands-on verification. Trust boundaries, PQC
evidence scope, Banking gate scope, probe limits, logging exposure, unrun
checks, and the security review record are consolidated in the
[connection-safety threat model](../connection-safety-threat-model.md).

## Endpoint probe

Script: `scripts/verify-connection-safety.py`

What it does:

- Parses `HOST[:PORT]` and bracketed IPv6 endpoints (`[::1]` defaults to port
  443; unbracketed multi-colon IPv6 is rejected as malformed). IP literals are
  verified with `-verify_ip` and omit SNI unless `--servername` is given;
  hostnames use `-verify_hostname` and default SNI to the endpoint host.
- Runs the system `openssl s_client -brief` against a supporting TLS 1.3
  endpoint and reads the negotiated key-exchange group from
  `Negotiated TLS1.3 group:` (or the classical `Peer Temp Key:` line).
- Passes only when the negotiated group is `X25519MLKEM768`, the handshake
  completed, and the certificate verified for the requested hostname/IP
  (`-verify_return_error` plus `-verify_hostname`/`-verify_ip`). Any other or
  missing group, an untrusted/expired/hostname-mismatched certificate, or a
  failed handshake fails nonzero and prints/records the negotiated group and
  certificate error.
- Optionally probes a certificate-error endpoint and confirms the TLS
  handshake completes while OpenSSL reports a certificate verification error
  (parsed from `Verification error:`, `verify error:num=`, or a nonzero
  `Verify return code:`). `--cert-error-expect TEXT` matches the observed
  error case-insensitively as a substring; an unexpected error fails and
  records the observed error.
- Supports `--groups` to exercise the negative path deterministically (for
  example `--groups X25519` against the same endpoint), `--timeout SECONDS`
  (default 25) to kill and reap a stalled `s_client` child, and `--record` to
  write the per-platform JSON result.
- The record keeps the nested `pqc`/`cert_error` objects and adds top-level
  `result` (`PASS`/`FAIL`), `endpoints`, `protocol`, `negotiated_group`, and
  `certificate_error`.

Run it from the repository root:

```bash
python3 scripts/verify-connection-safety.py \
  --endpoint cloudflare.com:443 \
  --cert-error-endpoint self-signed.badssl.com:443 \
  --cert-error-expect "self-signed certificate" \
  --timeout 10 \
  --record /tmp/connection-safety.json

python3 scripts/verify-connection-safety.py \
  --endpoint cloudflare.com:443 --groups X25519
```

### Recorded result (macOS development host, v0.25.0)

- Date: 2026-12-25
- Platform label: `Darwin x86_64` (macOS development host)
- OpenSSL: `OpenSSL 3.6.5 29 Sep 2026 (Library: OpenSSL 3.6.5 29 Sep 2026)`
- Supporting endpoint `cloudflare.com:443`: **PASS** — protocol `TLSv1.3`,
  negotiated group `X25519MLKEM768`.
- Negative path `cloudflare.com:443 --groups X25519`: **PASS (expected
  failure)** — exit 1, recorded negotiated group `X25519`.
- Certificate-error endpoint `self-signed.badssl.com:443`: **PASS** —
  protocol `TLSv1.2`, verification error `self-signed certificate`.
- Automated unit tests: `python3 -m unittest discover -s scripts -p 'test_verify_connection_safety.py' -v`
  passed (8 tests).

### Deterministic local fixture tests (v0.26.3)

- Date: 2026-12-26
- Platform label: `Darwin x86_64` (macOS development host)
- OpenSSL: `OpenSSL 3.6.5 29 Sep 2026 (Library: OpenSSL 3.6.5 29 Sep 2026)`
- Command: `python3 -m unittest discover -s scripts -p 'test_verify_connection_safety.py' -v`
- Result: **27 tests passed offline** with no external network endpoints.
  The suite generates ephemeral self-signed certificates with `openssl req`,
  starts local `openssl s_server` loopback fixtures, trusts them through
  `SSL_CERT_FILE`, and covers trusted PQC PASS, untrusted and
  hostname-mismatched PQC FAIL, negative X25519 record, certificate-error
  expected/unexpected `--cert-error-expect` matching, IPv6/IP-literal parsing
  and command construction, CLI `--groups`/`--servername` forwarding, timeout
  child kill/reap, and early-close diagnostics. PQC-group fixtures skip only
  when the host OpenSSL lacks `X25519MLKEM768` support.

### Platform disclosure

| Platform | Endpoint PQC result | Certificate-error probe | Status |
| --- | --- | --- | --- |
| macOS | Executed: PASS (`X25519MLKEM768`) | Executed: PASS (`self-signed certificate`) | Recorded above; deterministic local OpenSSL fixture suite passed (27 tests); owner manual runtime checklist rows 1–13 PASS (macOS v0.26.8, 2026-12-27) |
| Windows | Not executed in this environment | Not executed in this environment | Unrun / owner-required |
| Linux | Not executed; Linux support is not available yet (fail-closed launch gate) | Not executed; Linux support is not available yet | Unrun / unavailable |

### Owner manual runtime check (macOS, v0.26.8)

- Date: 2026-12-27
- Platform: macOS
- App version: Kasumi Browser v0.26.8
- Command: Interactive launch of the built macOS app; the owner manually exercised checklist rows 1–13 against live pages (the exact terminal launch command was not separately reported).
- Result: **PASS** — the owner reported "macos, v0.26.8, 1-13 all good", meaning every checklist row 1–13 was observed matching the expected behavior below.

## Manual connection-safety checklist

Record each item as run or unrun; do not claim an unexecuted item as passed.

The Banking connection gate covers main-frame navigations only: subframe navigations and subresources are not gated by it, Chromium's normal mixed-content handling applies, and native chrome names displayed or ran insecure mixed content in the connection tooltip when CEF reports it (see the [connection-safety threat model](../connection-safety-threat-model.md)).

Rows 1–13 are recorded as PASS from the owner-executed macOS v0.26.8 runtime check on 2026-12-27; the helper/source-level tests listed for each row remain source-level evidence only. Browser CEF/Chromium PQC handshake verification, Windows/Linux probes, and any unrun items elsewhere in this document remain explicitly unrun/owner-required and are not claimed as passed.

| # | Check | Expected | Status |
| --- | --- | --- | --- |
| 1 | Open an HTTPS page with TLS 1.3 and inspect the URL bar security icon/tooltip. | Lock icon and tooltip name HTTPS and displayed TLS 1.3 (or TLS 1.2; other versions show generic TLS) with certificate valid. | Owner manual check PASS (macOS v0.26.8, 2026-12-27); helper/source-level tests: chrome tooltip and top HUD render tests pass |
| 2 | Open a plain HTTP page and inspect the URL bar security icon/tooltip. | Lock-open icon and tooltip show `Not secure · HTTP`. | Owner manual check PASS (macOS v0.26.8, 2026-12-27); helper/source-level tests: chrome tooltip and top HUD render tests pass |
| 3 | In the Banking workspace, navigate to a plain `http://` URL. | Original HTTP navigation is cancelled and upgraded to `https://` before credentials can load. | Owner manual check PASS (macOS v0.26.8, 2026-12-27); helper/source-level tests + CEF handler-seam tests: Banking navigation-decision and handler-seam tests pass |
| 4 | In the Banking workspace, open a site with an invalid certificate. | Navigation is cancelled with a native Banking error toast; no page loads. | Owner manual check PASS (macOS v0.26.8, 2026-12-27); helper/source-level tests + CEF handler-seam tests: certificate-error decision/event and handler-seam tests pass |
| 5 | Navigate a normal-workspace tab to a site with an invalid certificate. | Existing normal-workspace certificate behavior is unchanged. | Owner manual check PASS (macOS v0.26.8, 2026-12-27); helper/source-level tests: source/unit coverage |
| 6 | In the Banking workspace, submit a plain-HTTP POST form. | POST is cancelled before any body leaves with a Banking error toast; no HTTPS upgrade/load and no GET reissue. | Owner manual check PASS (macOS v0.26.8, 2026-12-27); helper/source-level tests + CEF handler-seam tests: classifier/event and handler-seam tests pass |
| 7 | In the Banking workspace, open `view-source:http://example.com`. | Source fetch is blocked with a Banking error toast; no HTTP upgrade occurs. | Owner manual check PASS (macOS v0.26.8, 2026-12-27); helper/source-level tests + CEF handler-seam tests: classifier and handler-seam tests pass |
| 8 | In the Banking workspace, trigger four consecutive HTTPS upgrades without an HTTPS commit, then commit HTTPS. | First three attempts load HTTPS; the fourth is ignored with a Banking error toast and no state mutation; attempts reset only on the committed HTTPS `AddressChange`. | Owner manual check PASS (macOS v0.26.8, 2026-12-27); helper/source-level tests: tab-manager and frame-seam tests pass |
| 9 | Spawn a Banking browser for `http://bank.example`, then try an invalid Banking spawn URL. | Plain-HTTP spawn target normalizes to HTTPS before pending check/tab URL/CEF create; invalid spawn fails closed with a log and one deduped Banking error toast and no requeue loop. | Owner manual check PASS (macOS v0.26.8, 2026-12-27); helper/source-level tests: spawn-seam tests pass |
| 10 | In a normal-workspace tab, navigate to plain HTTP, submit a POST, use an unapproved scheme, or send a Banking upgrade event for that tab. | Existing navigation continues with no Banking event, toast, URL, or watchdog mutation. | Owner manual check PASS (macOS v0.26.8, 2026-12-27); helper/source-level tests + CEF handler-seam tests: classification/tab-manager and handler-seam tests pass |
| 11 | Navigate an HTTPS tab to another URL, then to a failing URL or a non-HTTP page, and inspect the URL bar during and after each navigation. | Lock/certificate state resets to Unknown on main-frame navigation start and failed/non-HTTP load end; no stale lock from the previous page appears. | Owner manual check PASS (macOS v0.26.8, 2026-12-27); helper/source-level tests: source-level mapping/reset/event tests pass |
| 12 | Hibernate an HTTPS tab, wake it, and inspect the URL bar; also move a live HTTPS tab between Shared and Isolated workspaces. | Hibernated/woken and rehomed tabs show Unknown until the new browser generation reports status; old-generation status events are discarded; Shared-to-Shared moves keep live status. | Owner manual check PASS (macOS v0.26.8, 2026-12-27); helper/source-level tests: tab-manager source-level tests pass |
| 13 | Trigger rapid status/page updates and a full coalesced backlog, then inspect the tab status and queue bounds. | Latest current-generation status survives in sender sequence order; stale generation/older sequence updates are discarded; overflow falls back to the bounded channel or drops at the cap. | Owner manual check PASS (macOS v0.26.8, 2026-12-27); helper/source-level tests: source-level coalescing/backlog tests pass |

## Evidence notes

- The evidence-level decision is recorded in
  [ADR: host OpenSSL endpoint probe is the recorded PQC evidence level](../decisions/adr-pqc-evidence-level.md).
  The endpoint probe verifies endpoint negotiation with the host OpenSSL
  client (host OpenSSL 3.6.5) and deterministic local OpenSSL fixtures; it
  does not inspect CEF's internal TLS stack. Browser-side CEF/Chromium PQC
  verification (a real browser handshake observing `X25519MLKEM768`) is
  unrun and owner-required and is not claimed from host OpenSSL or fixture
  evidence. Chromium's hybrid post-quantum key exchange stays enabled by
  default, and the PQC launch-switch guard now runs while Kasumi constructs
  its browser command line: every configured switch and value is inspected
  before CEF applies accepted entries, and disabling entries are rejected
  with a logged `tracing::error!` and omitted.
- Live CEF Banking cancellation, the native URL-bar status surface, and
  Windows/Linux runtime probes remain explicitly unrun/owner-required until
  executed and recorded here.
- v0.26.1 adds automated source-level coverage for missing request/URL and
  non-GET plain-HTTP blocks, the scheme allowlist and `view-source:` HTTP
  block, the three-upgrade cap and HTTPS-commit reset, missing browser/main-frame
  recovery, Banking spawn normalization, invalid-spawn fail-closed handling,
  and unchanged normal tabs. Live CEF checks for rows 6–10 remain
  unrun/owner-required and are not claimed as passed from unit tests.
- v0.26.2 adds automated source-level coverage for rows 11–13: pure
  CEF-entry mapping (TLS 1.3/1.2, certificate error, HTTP, non-HTTP, missing
  SSL/unparseable URL), main-frame load-start/load-error Unknown resets with
  missing frame treated as main, hibernation/wake/spawn/workspace-rehome
  resets, generation/sequence-aware status coalescing and bounded fallback,
  and stale-generation/older-sequence rejection. Live CEF URL-bar checks for
  rows 11–13 remain unrun/owner-required and are not claimed as passed from
  source-level unit tests.
- v0.26.3 hardens the endpoint probe: PQC PASS now requires certificate and
  hostname/IP verification, IPv6/IP-literal endpoints parse correctly
  (bracketed IPv6 defaults to 443, IP literals omit SNI), `--cert-error-expect`
  matches observed certificate errors case-insensitively, `--timeout`
  kills/reaps stalled children, CLI `--groups`/`--servername` values are
  forwarded unchanged, and records include top-level
  `result`/`endpoints`/`protocol`/`negotiated_group`/`certificate_error`.
  The offline suite now runs 27 tests including deterministic local OpenSSL
  fixtures (trusted PQC PASS, untrusted/hostname-mismatch FAIL, negative
  X25519 record, cert-error expected/unexpected, timeout/early-close) without
  external network endpoints. Live CEF checks remain unrun/owner-required and
  are not claimed as passed from local fixture or unit tests.
- v0.26.4 adds source-level regression coverage for the Banking
  request/certificate handler seams and missing-input CEF callbacks (cancel
  codes `1`/`0`, `BankingHttpsUpgrade`/`BankingConnectionBlocked`, missing
  frame treated as main, Banking-only certificate events), `create_tab_client`
  context-bucket `is_bank` wiring (Bank vs Shared/Isolated/Private), real top
  HUD hover render tooltips for HTTPS TLS 1.3 valid, HTTP, and Unknown,
  pending-watchdog HTTPS retargeting, and Banking-only HTTPS frame loads via a
  test-only frame seam. Existing connection-security mapping and missing-browser
  status-reset tests are retained. These are unit/render source-level tests
  only; live CEF and native UI checks in rows 1–13 remain unrun/owner-required
  and are not claimed as passed.
- v0.26.5 records the narrowed PQC evidence level in
  [ADR: host OpenSSL endpoint probe is the recorded PQC evidence level](../decisions/adr-pqc-evidence-level.md):
  host OpenSSL 3.6.5 endpoint probe plus deterministic local OpenSSL fixtures
  only, with browser CEF/Chromium `X25519MLKEM768` handshake verification
  explicitly unrun/owner-required (owner HITL sign-off pending). The PQC guard
  now runs on the actual command-line construction path
  (`build_browser_command_line` before CEF applies entries), covers
  `postquantum`/`post-quantum`/`post_quantum`/`mlkem`/`ml_kem`/`kyber`
  tokens and `ssl-version-max`/`disable-post-quantum-key-exchange`/
  `disable-post-quantum` switches case-insensitively, logs
  `tracing::error!` for rejected entries, and omits them while keeping safe
  siblings. Construction-path regression tests are source-level evidence
  only; live CEF/browser PQC and native UI checks remain unrun/owner-required
  and are not claimed as passed.
- v0.26.6 adds the [connection-safety threat model](../connection-safety-threat-model.md)
  consolidating trust boundaries, PQC evidence scope, Banking gate limits
  (main-frame-only navigation gate, no main-frame filter on certificate-error
  cancellation, mixed-content state not surfaced), probe limits, logging
  exposure (no Banking URL redaction at the listed trace sites), unrun
  owner-required checks, evidence rules, and the security review record with
  security-owner sign-off pending/owner-required. This is a documentation and
  release-coupling change only; no browser, CEF, navigation, TLS, log output,
  or redaction behavior changed, and live CEF/browser PQC, native UI, and
  Windows/Linux runtime checks remain unrun/owner-required and are not claimed
  as passed.
- v0.26.7 reconciles connection-safety documentation wording only: rows 1–13
  above now label every status as helper/source-level tests only (with CEF
  handler-seam tests where applicable) and mark live CEF verification unrun
  (owner-required), the checklist and public docs state the main-frame-only
  Banking gate and subframe/mixed-content limits, and README, release notes,
  and roadmap use the same evidence vocabulary and link the
  [connection-safety threat model](../connection-safety-threat-model.md). No
  new runtime evidence was produced and no browser, CEF, navigation, TLS, log
  output, redaction, test-outcome, or requirement behavior changed; live CEF,
  browser PQC, native UI, and Windows/Linux runtime checks remain
  unrun/owner-required.
- v0.26.8 improves only the download manager row ETA legibility by using the
  same text color as the transfer speed and engine text; no connection-safety
  behavior, runtime evidence, requirement, or test outcome changed, and live
  CEF, browser PQC, native UI, and Windows/Linux runtime checks remain
  unrun/owner-required.
- v0.26.9 records the owner-executed macOS v0.26.8 runtime check for manual
  checklist rows 1–13 (2026-12-27, PASS; the owner reported all thirteen rows
  matched expected behavior). This is owner-observed runtime evidence for those
  rows only; owner closure confirmation was recorded on 2026-12-27, while
  browser CEF/Chromium `X25519MLKEM768` handshake verification, Windows/Linux
  probes, and non-blocking follow-ups remain explicitly unrun/owner-required or
  accepted-open, and helper/source-level tests are not reclassified as runtime
  evidence.
- v0.26.10 adds source-level Windows native chrome surface-recovery handling,
  a vendored `wgpu-hal` DX12 CPU-descriptor workaround for Windows 10 WARP, and
  a separate [Windows native chrome runtime
  checklist](windows-native-chrome-runtime-check.md). Its row 8 is recorded
  PASS from the owner-executed 2026-12-28 Windows 10 WARP run; rows 1–7 remain
  unrun/owner-required. No connection-safety behavior, runtime evidence,
  requirement, or probe result changed; browser CEF/Chromium
  `X25519MLKEM768` handshake verification, Windows/Linux probes, and
  connection-safety runtime checks remain explicitly unrun/owner-required, and
  helper/source-level tests remain source-level evidence only.
- v0.26.11 moves Banking connection policy into
  `src/browser/hibernation/banking.rs` with the CEF request handler as a thin
  adapter, redacts Banking URL trace sites to scheme + host (blocked/upgraded
  logs contain only tab id, scheme, host, and reason; path/query/fragment/port/
  userinfo omitted), scopes and deduplicates Banking certificate-error toasts to
  one per navigation in the active Banking workspace while suppressing
  subresource certificate-error toasts, maps CEF `Sslstatus::content_status()`
  mixed-content state to the connection tooltip (`displayed insecure content` /
  `ran insecure content`, valid HTTPS/HTTP text unchanged), and splits the
  hibernation test suite along module boundaries preserving all 186 pre-split
  test names and 1,151 assertion macros. These are helper/source-level tests
  only: live CEF verification of the new mixed-content tooltip, certificate-
  toast scoping, and Banking log redaction remains unrun/owner-required, and
  existing owner macOS v0.26.8 rows 1–13 evidence is not extended or replaced.
- v0.27.0 adds download quarantine and asynchronous scan verdicts (story #58);
  see [download-quarantine-runtime-check.md](download-quarantine-runtime-check.md).
  Connection-safety behavior, Banking gating, probes, logs, and the owner
  macOS v0.26.8 rows 1–13 evidence are unchanged; download platform manual
  smoke remains unrun/owner-required and automated download scan tests are
  source-level evidence only.
- v0.28.0 adds main-frame URL reputation and cached threat feeds (story #65):
  see [url-reputation-runtime-check.md](url-reputation-runtime-check.md).
  Connection-safety TLS behavior, Banking gating, probes, logs, and the owner
  macOS v0.26.8 rows 1–13 evidence are unchanged; live CEF URL-reputation,
  interstitial, feed reload, optional hashed-prefix lookup, and thread/pump
  checks remain unrun/owner-required and automated reputation tests are
  source-level evidence only.
- v0.28.1 adds the planned P2 Tor-routed private workspace roadmap row
  (documentation only); connection-safety behavior, Banking gating, probes,
  logs, recorded evidence, and all unrun/owner-required rows are unchanged.
- v0.29.0 adds Chromium `chrome://` settings and diagnostics page handling
  (story #53): see [chrome-settings-runtime-check.md](chrome-settings-runtime-check.md).
  Supported `chrome://` page navigation, palette listing/filtering/actions,
  unsupported-page interception, load-failure explanations, history/restore
  rules, private memory-only behavior, and no installed Chrome profile access
  are covered by source-level `settings_access_*` tests only; connection-safety
  TLS behavior, Banking gating, probes, logs, and the owner macOS v0.26.8 rows
  1–13 evidence are unchanged, and live CEF chrome-page checks remain
  unrun/owner-required.
