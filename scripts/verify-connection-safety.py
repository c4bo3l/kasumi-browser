#!/usr/bin/env python3
"""Connection-safety probe for Kasumi's PQC and certificate-error checks.

Runs the system OpenSSL ``s_client`` against a supporting TLS 1.3 endpoint,
parses the negotiated key-exchange group, and passes only when the handshake
negotiated X25519MLKEM768. Any other or missing group fails nonzero and is
printed and recorded so a non-PQC endpoint is never silently accepted.

An optional certificate-error endpoint check confirms OpenSSL observes a
certificate verification failure while the TLS handshake itself completes
(for example a self-signed test host). The script is a manual/runtime smoke
helper and is safe to unit-test with an injected runner.
"""

from __future__ import annotations

import argparse
import json
import platform
import shutil
import subprocess
import sys
from dataclasses import asdict, dataclass
from pathlib import Path

EXPECTED_GROUP = "X25519MLKEM768"
DEFAULT_ENDPOINT = "cloudflare.com:443"
OPENSSL_TIMEOUT_SECONDS = 25


class ProbeError(Exception):
    """A probe setup or execution failure."""


@dataclass
class ProbeResult:
    kind: str
    endpoint: str
    success: bool
    protocol: str
    negotiated_group: str
    certificate_error: str
    error: str


def parse_protocol(output: str) -> str:
    for line in output.splitlines():
        stripped = line.strip()
        for prefix in ("Protocol version:", "Protocol:"):
            if stripped.startswith(prefix):
                return stripped[len(prefix):].strip() or "unknown"
    return "unknown"


def parse_negotiated_group(output: str) -> str:
    """Extract the negotiated TLS 1.3 group from OpenSSL s_client output.

    OpenSSL 3.6 prints ``Negotiated TLS1.3 group: X25519MLKEM768`` for the
    hybrid group and ``Peer Temp Key: X25519, 253 bits`` for classical groups.
    Unknown or absent output returns ``unknown``.
    """
    for line in output.splitlines():
        stripped = line.strip()
        lower = stripped.lower()
        if lower.startswith("negotiated tls") and " group:" in lower:
            return stripped.split(":", 1)[1].strip() or "unknown"
    for prefix in ("Peer Temp Key:", "Server Temp Key:"):
        for line in output.splitlines():
            stripped = line.strip()
            if stripped.lower().startswith(prefix.lower()):
                value = stripped.split(":", 1)[1].strip()
                return value.split(",", 1)[0].strip() or "unknown"
    return "unknown"


def parse_certificate_error(output: str) -> str:
    for line in output.splitlines():
        stripped = line.strip()
        if stripped.startswith("Verification error:"):
            return stripped.split(":", 1)[1].strip() or "certificate error"
    for line in output.splitlines():
        stripped = line.strip()
        if stripped.startswith("Verify return code:") and "0 (ok)" not in stripped:
            return stripped.split(":", 1)[1].strip() or "certificate error"
    return "none"


def _endpoint_host(endpoint: str) -> str:
    endpoint = endpoint.strip()
    if not endpoint:
        raise ProbeError("endpoint must not be empty")
    if endpoint.startswith("["):
        end = endpoint.find("]")
        if end == -1:
            raise ProbeError(f"malformed endpoint {endpoint!r}")
        return endpoint[1:end]
    if ":" in endpoint:
        return endpoint.rsplit(":", 1)[0]
    return endpoint


def run_openssl(
    endpoint: str,
    *,
    servername: str | None = None,
    groups: str | None = None,
    timeout: int = OPENSSL_TIMEOUT_SECONDS,
) -> tuple[int, str]:
    openssl = shutil.which("openssl")
    if not openssl:
        raise ProbeError("openssl executable not found")
    host = _endpoint_host(endpoint)
    connect = endpoint if ":" in endpoint else f"{endpoint}:443"
    server_name = servername or host
    command = [
        openssl,
        "s_client",
        "-connect",
        connect,
        "-servername",
        server_name,
        "-brief",
    ]
    if groups:
        command.extend(["-groups", groups])
    try:
        completed = subprocess.run(
            command,
            input=b"",
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            timeout=timeout,
            check=False,
        )
    except subprocess.TimeoutExpired as error:
        raise ProbeError(f"openssl s_client timed out after {timeout}s") from error
    except OSError as error:
        raise ProbeError(f"could not run openssl: {error}") from error
    output = completed.stdout.decode("utf-8", errors="replace")
    return completed.returncode, output


def probe_pqc(
    endpoint: str,
    *,
    groups: str | None = None,
    runner=run_openssl,
) -> ProbeResult:
    try:
        returncode, output = runner(endpoint, groups=groups)
    except ProbeError as error:
        return ProbeResult(
            kind="pqc",
            endpoint=endpoint,
            success=False,
            protocol="unknown",
            negotiated_group="unknown",
            certificate_error="none",
            error=str(error),
        )
    protocol = parse_protocol(output)
    group = parse_negotiated_group(output)
    connected = "CONNECTION ESTABLISHED" in output or protocol != "unknown"
    success = returncode == 0 and connected and group.upper() == EXPECTED_GROUP
    error = ""
    if not success:
        if not connected:
            error = "TLS connection did not complete"
        elif group.upper() != EXPECTED_GROUP:
            error = f"endpoint negotiated {group}, expected {EXPECTED_GROUP}"
        else:
            error = f"openssl exited with status {returncode}"
    return ProbeResult(
        kind="pqc",
        endpoint=endpoint,
        success=success,
        protocol=protocol,
        negotiated_group=group,
        certificate_error="none",
        error=error,
    )


def probe_certificate_error(endpoint: str, *, runner=run_openssl) -> ProbeResult:
    try:
        returncode, output = runner(endpoint)
    except ProbeError as error:
        return ProbeResult(
            kind="cert_error",
            endpoint=endpoint,
            success=False,
            protocol="unknown",
            negotiated_group="unknown",
            certificate_error="unknown",
            error=str(error),
        )
    protocol = parse_protocol(output)
    group = parse_negotiated_group(output)
    cert_error = parse_certificate_error(output)
    connected = "CONNECTION ESTABLISHED" in output or protocol != "unknown"
    success = returncode == 0 and connected and cert_error != "none"
    error = ""
    if not success:
        if not connected:
            error = "TLS connection did not complete"
        elif cert_error == "none":
            error = "endpoint presented a valid certificate; expected a certificate error"
        else:
            error = f"openssl exited with status {returncode}"
    return ProbeResult(
        kind="cert_error",
        endpoint=endpoint,
        success=success,
        protocol=protocol,
        negotiated_group=group,
        certificate_error=cert_error,
        error=error,
    )


def default_platform_label() -> str:
    return f"{platform.system()} {platform.machine()}"


def write_record(path: Path, record: dict) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(record, indent=2, sort_keys=True) + "\n", encoding="utf-8")


def main(argv: list[str] | None = None, *, runner=run_openssl) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--endpoint",
        default=DEFAULT_ENDPOINT,
        help=f"supporting TLS 1.3 endpoint HOST[:PORT] (default: {DEFAULT_ENDPOINT})",
    )
    parser.add_argument(
        "--servername",
        default=None,
        help="SNI name override for the PQC endpoint (default: endpoint host)",
    )
    parser.add_argument(
        "--groups",
        default=None,
        help="optional OpenSSL -groups override used to exercise the negative path",
    )
    parser.add_argument(
        "--cert-error-endpoint",
        default=None,
        help="optional endpoint expected to present an invalid certificate",
    )
    parser.add_argument(
        "--platform",
        default=default_platform_label(),
        help="platform label recorded in the smoke output",
    )
    parser.add_argument(
        "--record",
        type=Path,
        default=None,
        help="optional JSON file path for the recorded per-platform probe result",
    )
    args = parser.parse_args(argv)

    pqc_runner = runner
    if args.servername:
        def pqc_runner(endpoint, *, groups=None, _runner=runner, _servername=args.servername):
            return _runner(endpoint, servername=_servername, groups=groups)

    pqc = probe_pqc(args.endpoint, groups=args.groups, runner=pqc_runner)
    print(f"Platform: {args.platform}")
    print(f"PQC endpoint: {pqc.endpoint}")
    print(f"PQC protocol: {pqc.protocol}")
    print(f"Negotiated group: {pqc.negotiated_group}")
    if pqc.success:
        print(f"PQC verification: PASS ({EXPECTED_GROUP})")
    else:
        print(f"PQC verification: FAIL ({pqc.error})", file=sys.stderr)

    cert_result = None
    if args.cert_error_endpoint:
        cert_result = probe_certificate_error(args.cert_error_endpoint, runner=runner)
        print(f"Certificate-error endpoint: {cert_result.endpoint}")
        print(f"Certificate-error result: {cert_result.certificate_error}")
        if cert_result.success:
            print("Certificate-error verification: PASS")
        else:
            print(
                f"Certificate-error verification: FAIL ({cert_result.error})",
                file=sys.stderr,
            )

    record = {
        "platform": args.platform,
        "expected_group": EXPECTED_GROUP,
        "pqc": asdict(pqc),
        "cert_error": asdict(cert_result) if cert_result else None,
    }
    if args.record is not None:
        write_record(args.record, record)
        print(f"Record: {args.record}")

    return 0 if pqc.success and (cert_result is None or cert_result.success) else 1


if __name__ == "__main__":
    sys.exit(main())
