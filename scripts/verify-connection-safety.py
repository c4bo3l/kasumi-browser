#!/usr/bin/env python3
"""Connection-safety probe for Kasumi's PQC and certificate-error checks.

Runs the system OpenSSL ``s_client`` against a supporting TLS 1.3 endpoint,
parses the negotiated key-exchange group, and passes only when the handshake
negotiated X25519MLKEM768 *and* the endpoint certificate verified for the
requested hostname/IP. Any other or missing group, an untrusted or
hostname-mismatched certificate, or a failed handshake fails nonzero and is
printed and recorded so a non-PQC or untrusted endpoint is never silently
accepted.

An optional certificate-error endpoint check confirms OpenSSL observes a
certificate verification failure while the TLS handshake itself completes
(for example a self-signed test host), optionally matching the observed error
against ``--cert-error-expect``. The script is a manual/runtime smoke helper
and is safe to unit-test with an injected runner or local OpenSSL fixtures.
"""

from __future__ import annotations

import argparse
import ipaddress
import json
import platform
import shutil
import subprocess
import sys
from dataclasses import asdict, dataclass
from pathlib import Path

EXPECTED_GROUP = "X25519MLKEM768"
DEFAULT_ENDPOINT = "cloudflare.com:443"
DEFAULT_PORT = 443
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
        lower = stripped.lower()
        if lower.startswith("verify error:num="):
            # OpenSSL non-brief output: ``verify error:num=18:self-signed certificate``.
            rest = stripped.split("=", 1)[1]
            if ":" in rest:
                detail = rest.split(":", 1)[1].strip()
                if detail:
                    return detail
            return stripped or "certificate error"
    for line in output.splitlines():
        stripped = line.strip()
        if stripped.startswith("Verify return code:") and "0 (ok)" not in stripped:
            return stripped.split(":", 1)[1].strip() or "certificate error"
    return "none"


def _parse_port(port_text: str, endpoint: str) -> int:
    if not port_text or not port_text.isdigit():
        raise ProbeError(f"malformed endpoint {endpoint!r}: invalid port")
    port = int(port_text)
    if not 1 <= port <= 65535:
        raise ProbeError(f"malformed endpoint {endpoint!r}: port out of range")
    return port


def parse_endpoint(endpoint: str) -> tuple[str, int, str]:
    """Parse ``HOST[:PORT]`` or ``[IPv6][:PORT]`` into (host, port, connect).

    Bracketed IPv6 without a port defaults to 443 and keeps the brackets in
    the ``connect`` value. Unbracketed multi-colon IPv6 fails closed as
    malformed rather than being mis-split on the last colon.
    """
    raw = endpoint.strip()
    if not raw:
        raise ProbeError("endpoint must not be empty")
    if raw.startswith("["):
        end = raw.find("]")
        if end == -1:
            raise ProbeError(f"malformed endpoint {endpoint!r}: missing closing bracket")
        host = raw[1:end]
        if not host:
            raise ProbeError(f"malformed endpoint {endpoint!r}: empty host")
        if any(character.isspace() for character in host):
            raise ProbeError(f"malformed endpoint {endpoint!r}: invalid IPv6 host")
        try:
            ipaddress.IPv6Address(host)
        except ValueError as error:
            raise ProbeError(
                f"malformed endpoint {endpoint!r}: bracketed host must be an IPv6 literal"
            ) from error
        rest = raw[end + 1:]
        if rest == "":
            port = DEFAULT_PORT
        elif rest.startswith(":"):
            port = _parse_port(rest[1:], endpoint)
        else:
            raise ProbeError(f"malformed endpoint {endpoint!r}: unexpected text after ']'")
        connect = f"[{host}]:{port}"
        return host, port, connect
    if raw.count(":") > 1:
        raise ProbeError(
            f"malformed endpoint {endpoint!r}: bracket IPv6 literals as [address]"
        )
    if ":" in raw:
        host, port_text = raw.rsplit(":", 1)
        if not host:
            raise ProbeError(f"malformed endpoint {endpoint!r}: empty host")
        port = _parse_port(port_text, endpoint)
    else:
        host = raw
        port = DEFAULT_PORT
    if any(character.isspace() for character in host):
        raise ProbeError(f"malformed endpoint {endpoint!r}: invalid host")
    connect = f"[{host}]:{port}" if ":" in host else f"{host}:{port}"
    return host, port, connect


def is_ip_literal(host: str) -> bool:
    try:
        ipaddress.ip_address(host)
    except ValueError:
        return False
    return True


def build_openssl_command(
    openssl: str,
    endpoint: str,
    *,
    servername: str | None = None,
    groups: str | None = None,
    verify: bool = True,
) -> list[str]:
    """Build the OpenSSL s_client command for an endpoint.

    IP literals are verified with ``-verify_ip`` and omit SNI unless
    ``servername`` is explicitly supplied; hostnames use ``-verify_hostname``
    and default SNI to the endpoint host. ``verify`` adds
    ``-verify_return_error`` so a failed certificate verification aborts the
    handshake (used by the PQC probe, not the certificate-error probe).
    """
    host, _port, connect = parse_endpoint(endpoint)
    ip_literal = is_ip_literal(host)
    command = [openssl, "s_client", "-connect", connect, "-brief"]
    if verify:
        command.append("-verify_return_error")
    if ip_literal:
        command.extend(["-verify_ip", host])
    else:
        command.extend(["-verify_hostname", host])
    if servername is not None:
        command.extend(["-servername", servername])
    elif not ip_literal:
        command.extend(["-servername", host])
    if groups is not None:
        command.extend(["-groups", groups])
    return command


def _terminate_and_reap(process: subprocess.Popen) -> None:
    """Kill a child process and make sure it is reaped."""
    try:
        process.kill()
    except OSError:
        pass
    try:
        process.communicate(timeout=5)
        return
    except (subprocess.TimeoutExpired, OSError):
        pass
    try:
        process.kill()
    except OSError:
        pass
    try:
        process.wait(timeout=5)
    except (subprocess.TimeoutExpired, OSError):
        pass


def run_openssl(
    endpoint: str,
    *,
    servername: str | None = None,
    groups: str | None = None,
    timeout: int = OPENSSL_TIMEOUT_SECONDS,
    verify: bool = True,
) -> tuple[int, str]:
    openssl = shutil.which("openssl")
    if not openssl:
        raise ProbeError("openssl executable not found")
    command = build_openssl_command(
        openssl,
        endpoint,
        servername=servername,
        groups=groups,
        verify=verify,
    )
    try:
        process = subprocess.Popen(
            command,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
        )
    except OSError as error:
        raise ProbeError(f"could not run openssl: {error}") from error
    try:
        stdout, _ = process.communicate(input=b"", timeout=timeout)
    except subprocess.TimeoutExpired as error:
        _terminate_and_reap(process)
        raise ProbeError(f"openssl s_client timed out after {timeout}s") from error
    except OSError as error:
        _terminate_and_reap(process)
        raise ProbeError(f"could not run openssl: {error}") from error
    output = (stdout or b"").decode("utf-8", errors="replace")
    returncode = process.returncode if process.returncode is not None else -1
    return returncode, output


def probe_pqc(
    endpoint: str,
    *,
    servername: str | None = None,
    groups: str | None = None,
    timeout: int = OPENSSL_TIMEOUT_SECONDS,
    runner=run_openssl,
) -> ProbeResult:
    try:
        returncode, output = runner(
            endpoint,
            servername=servername,
            groups=groups,
            timeout=timeout,
        )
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
    cert_error = parse_certificate_error(output)
    connected = "CONNECTION ESTABLISHED" in output or protocol != "unknown"
    success = (
        returncode == 0
        and connected
        and group.upper() == EXPECTED_GROUP
        and cert_error == "none"
    )
    error = ""
    if not success:
        if cert_error != "none":
            error = f"certificate verification failed: {cert_error}"
        elif not connected:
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
        certificate_error=cert_error,
        error=error,
    )


def probe_certificate_error(
    endpoint: str,
    *,
    cert_error_expect: str | None = None,
    timeout: int = OPENSSL_TIMEOUT_SECONDS,
    runner=run_openssl,
) -> ProbeResult:
    try:
        returncode, output = runner(endpoint, timeout=timeout, verify=False)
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
    expectation_matches = True
    if cert_error_expect is not None:
        expectation_matches = cert_error_expect.lower() in cert_error.lower()
    success = (
        returncode == 0
        and connected
        and cert_error != "none"
        and expectation_matches
    )
    error = ""
    if not success:
        if not connected:
            error = "TLS connection did not complete"
        elif cert_error == "none":
            error = "endpoint presented a valid certificate; expected a certificate error"
        elif not expectation_matches:
            error = (
                f"certificate error {cert_error!r} did not match expected "
                f"{cert_error_expect!r}"
            )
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


def _positive_timeout(value: str) -> int:
    try:
        parsed = int(value)
    except ValueError as error:
        raise argparse.ArgumentTypeError(f"invalid int value: {value!r}") from error
    if parsed <= 0:
        raise argparse.ArgumentTypeError("timeout must be positive")
    return parsed


def main(argv: list[str] | None = None, *, runner=run_openssl) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--endpoint",
        default=DEFAULT_ENDPOINT,
        help=f"supporting TLS 1.3 endpoint HOST[:PORT] or [IPv6][:PORT] (default: {DEFAULT_ENDPOINT})",
    )
    parser.add_argument(
        "--servername",
        default=None,
        help="SNI name override for the PQC endpoint (default: endpoint host; omitted for IP literals)",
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
        "--cert-error-expect",
        default=None,
        help="optional expected certificate error text (case-insensitive substring) for --cert-error-endpoint",
    )
    parser.add_argument(
        "--timeout",
        type=_positive_timeout,
        default=OPENSSL_TIMEOUT_SECONDS,
        help=f"OpenSSL subprocess timeout in seconds (default: {OPENSSL_TIMEOUT_SECONDS})",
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

    pqc = probe_pqc(
        args.endpoint,
        servername=args.servername,
        groups=args.groups,
        timeout=args.timeout,
        runner=runner,
    )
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
        cert_result = probe_certificate_error(
            args.cert_error_endpoint,
            cert_error_expect=args.cert_error_expect,
            timeout=args.timeout,
            runner=runner,
        )
        print(f"Certificate-error endpoint: {cert_result.endpoint}")
        print(f"Certificate-error result: {cert_result.certificate_error}")
        if cert_result.success:
            print("Certificate-error verification: PASS")
        else:
            print(
                f"Certificate-error verification: FAIL ({cert_result.error})",
                file=sys.stderr,
            )

    overall_success = pqc.success and (cert_result is None or cert_result.success)
    if not pqc.success and pqc.certificate_error != "none":
        summary_certificate_error = pqc.certificate_error
    elif cert_result is not None:
        summary_certificate_error = cert_result.certificate_error
    else:
        summary_certificate_error = pqc.certificate_error
    record = {
        "platform": args.platform,
        "expected_group": EXPECTED_GROUP,
        "result": "PASS" if overall_success else "FAIL",
        "endpoints": {
            "pqc": pqc.endpoint,
            "cert_error": cert_result.endpoint if cert_result else None,
        },
        "protocol": pqc.protocol,
        "negotiated_group": pqc.negotiated_group,
        "certificate_error": summary_certificate_error,
        "pqc": asdict(pqc),
        "cert_error": asdict(cert_result) if cert_result else None,
    }
    if args.record is not None:
        write_record(args.record, record)
        print(f"Record: {args.record}")

    return 0 if overall_success else 1


if __name__ == "__main__":
    sys.exit(main())
