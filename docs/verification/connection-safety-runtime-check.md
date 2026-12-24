# Connection safety and PQC runtime verification

This checklist records the connection-safety evidence for HTTPS/TLS status,
post-quantum hybrid key exchange (X25519MLKEM768), and the Banking connection
gate. Unit tests cover the native chrome status mapping and Banking navigation
decisions; this document records the endpoint probe and the checks that still
need a live CEF runtime or hands-on verification.

## Endpoint probe

Script: `scripts/verify-connection-safety.py`

What it does:

- Runs the system `openssl s_client -brief` against a supporting TLS 1.3
  endpoint and reads the negotiated key-exchange group from
  `Negotiated TLS1.3 group:` (or the classical `Peer Temp Key:` line).
- Passes only when the negotiated group is `X25519MLKEM768`; any other or
  missing group fails nonzero and prints/records the negotiated group.
- Optionally probes a certificate-error endpoint and confirms the TLS
  handshake completes while OpenSSL reports a certificate verification error.
- Supports `--groups` to exercise the negative path deterministically (for
  example `--groups X25519` against the same endpoint) and `--record` to write
  the per-platform JSON result.

Run it from the repository root:

```bash
python3 scripts/verify-connection-safety.py \
  --endpoint cloudflare.com:443 \
  --cert-error-endpoint self-signed.badssl.com:443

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

### Platform disclosure

| Platform | Endpoint PQC result | Certificate-error probe | Status |
| --- | --- | --- | --- |
| macOS | Executed: PASS (`X25519MLKEM768`) | Executed: PASS (`self-signed certificate`) | Recorded above |
| Windows | Not executed in this environment | Not executed in this environment | Unrun / owner-required |
| Linux | Not executed; Linux support is not available yet (fail-closed launch gate) | Not executed; Linux support is not available yet | Unrun / unavailable |

## Manual connection-safety checklist

Record each item as run or unrun; do not claim an unexecuted item as passed.

| # | Check | Expected | Status |
| --- | --- | --- | --- |
| 1 | Open an HTTPS page with TLS 1.3 and inspect the URL bar security icon/tooltip. | Lock icon and tooltip name HTTPS and TLS 1.3 with certificate valid. | Automated chrome tooltip test passes; live UI check unrun (owner-required) |
| 2 | Open a plain HTTP page and inspect the URL bar security icon/tooltip. | Lock-open icon and tooltip show `Not secure · HTTP`. | Automated chrome tooltip test passes; live UI check unrun (owner-required) |
| 3 | In the Banking workspace, navigate to a plain `http://` URL. | Original HTTP navigation is cancelled and upgraded to `https://` before credentials can load. | Automated navigation-decision tests pass; live CEF Banking check unrun (owner-required) |
| 4 | In the Banking workspace, open a site with an invalid certificate. | Navigation is cancelled with a native Banking error toast; no page loads. | Automated certificate-error decision/event tests pass; live CEF Banking check unrun (owner-required) |
| 5 | Navigate a normal-workspace tab to a site with an invalid certificate. | Existing normal-workspace certificate behavior is unchanged. | Source/unit coverage only; live check unrun (owner-required) |

## Evidence notes

- The endpoint probe verifies endpoint negotiation with the host OpenSSL
  client; it does not inspect CEF's internal TLS stack. Chromium's hybrid
  post-quantum key exchange stays enabled by default, and the flags tests
  guard against any PQC-disabling switch, value, or feature.
- Live CEF Banking cancellation, the native URL-bar status surface, and
  Windows/Linux runtime probes remain explicitly unrun/owner-required until
  executed and recorded here.
