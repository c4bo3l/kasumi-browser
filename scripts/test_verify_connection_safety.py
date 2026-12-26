#!/usr/bin/env python3
"""Unit tests for scripts/verify-connection-safety.py without network access."""

from __future__ import annotations

import contextlib
import importlib.util
import io
import json
import os
import shutil
import socket
import subprocess
import tempfile
import threading
import time
import unittest
from contextlib import contextmanager
from pathlib import Path
from unittest import mock

SCRIPT = Path(__file__).resolve().parent / "verify-connection-safety.py"


def load_module():
    spec = importlib.util.spec_from_file_location("verify_connection_safety", SCRIPT)
    module = importlib.util.module_from_spec(spec)
    assert spec.loader is not None
    spec.loader.exec_module(module)
    return module


def _openssl_binary() -> str:
    openssl = shutil.which("openssl")
    if not openssl:
        raise unittest.SkipTest("openssl executable not found")
    return openssl


def _free_loopback_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def _generate_self_signed_cert(
    directory: Path,
    *,
    common_name: str = "localhost",
    san: str = "DNS:localhost,IP:127.0.0.1,IP:::1",
) -> tuple[Path, Path]:
    openssl = _openssl_binary()
    cert = directory / f"{common_name}.crt"
    key = directory / f"{common_name}.key"
    command = [
        openssl,
        "req",
        "-x509",
        "-newkey",
        "ec",
        "-pkeyopt",
        "ec_paramgen_curve:P-256",
        "-nodes",
        "-keyout",
        str(key),
        "-out",
        str(cert),
        "-days",
        "1",
        "-subj",
        f"/CN={common_name}",
        "-addext",
        f"subjectAltName={san}",
    ]
    completed = subprocess.run(
        command,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        check=False,
    )
    if completed.returncode != 0:
        raise AssertionError(
            "openssl req failed to generate a fixture certificate: "
            + " ".join(command)
            + "\n"
            + completed.stdout.decode("utf-8", errors="replace")
        )
    return cert, key


def _openssl_supports_group(openssl: str, group: str) -> bool:
    for list_option in ("-kem-algorithms", "-key-exchange-algorithms"):
        completed = subprocess.run(
            [openssl, "list", list_option],
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            check=False,
        )
        if completed.returncode != 0:
            continue
        output = completed.stdout.decode("utf-8", errors="replace")
        tokens = set()
        for line in output.splitlines():
            tokens.update(token.strip("{},") for token in line.split())
        if group in tokens:
            return True
    return False


@contextmanager
def _local_tls_server(
    cert: Path,
    key: Path,
    *,
    groups: str | None = None,
    tls13: bool = True,
):
    openssl = _openssl_binary()
    port = _free_loopback_port()
    command = [
        openssl,
        "s_server",
        "-accept",
        f"127.0.0.1:{port}",
        "-cert",
        str(cert),
        "-key",
        str(key),
        "-www",
    ]
    if tls13:
        command.append("-tls1_3")
    if groups is not None:
        command.extend(["-groups", groups])
    log = tempfile.TemporaryFile()
    process = subprocess.Popen(
        command,
        stdin=subprocess.DEVNULL,
        stdout=log,
        stderr=subprocess.STDOUT,
    )
    try:
        deadline = time.monotonic() + 5.0
        ready = False
        while time.monotonic() < deadline:
            if process.poll() is not None:
                break
            try:
                with socket.create_connection(("127.0.0.1", port), timeout=0.1):
                    ready = True
                    break
            except OSError:
                time.sleep(0.05)
        if not ready:
            returncode = process.poll()
            log.seek(0)
            diagnostics = log.read().decode("utf-8", errors="replace").strip()
            if (
                returncode is not None
                and groups is not None
                and not _openssl_supports_group(openssl, groups)
            ):
                raise unittest.SkipTest(
                    f"openssl lacks -groups {groups} capability (exit {returncode})"
                )
            raise AssertionError(
                f"openssl s_server did not start (exit {returncode}): "
                + " ".join(command)
                + "\n"
                + diagnostics
            )
        yield port
    finally:
        if process.poll() is None:
            process.terminate()
            try:
                process.wait(timeout=2)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait(timeout=2)
        log.close()


@contextmanager
def _trust_cert_file(cert: Path):
    previous = os.environ.get("SSL_CERT_FILE")
    os.environ["SSL_CERT_FILE"] = str(cert)
    try:
        yield
    finally:
        if previous is None:
            os.environ.pop("SSL_CERT_FILE", None)
        else:
            os.environ["SSL_CERT_FILE"] = previous


@contextmanager
def _without_cert_file():
    previous = os.environ.pop("SSL_CERT_FILE", None)
    try:
        yield
    finally:
        if previous is not None:
            os.environ["SSL_CERT_FILE"] = previous


@contextmanager
def _stalled_tcp_server():
    listener = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    listener.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    listener.bind(("127.0.0.1", 0))
    listener.listen(1)
    port = listener.getsockname()[1]
    stop = threading.Event()
    accepted: list[socket.socket] = []

    def serve() -> None:
        listener.settimeout(0.2)
        while not stop.is_set():
            try:
                connection, _ = listener.accept()
            except socket.timeout:
                continue
            except OSError:
                break
            accepted.append(connection)
            while not stop.is_set():
                time.sleep(0.05)
            break

    thread = threading.Thread(target=serve, daemon=True)
    thread.start()
    try:
        yield port
    finally:
        stop.set()
        for connection in accepted:
            try:
                connection.close()
            except OSError:
                pass
        try:
            listener.close()
        except OSError:
            pass
        thread.join(timeout=2)


@contextmanager
def _early_close_tcp_server():
    listener = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    listener.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    listener.bind(("127.0.0.1", 0))
    listener.listen(1)
    port = listener.getsockname()[1]
    stop = threading.Event()

    def serve() -> None:
        listener.settimeout(0.2)
        while not stop.is_set():
            try:
                connection, _ = listener.accept()
            except socket.timeout:
                continue
            except OSError:
                break
            try:
                connection.close()
            except OSError:
                pass

    thread = threading.Thread(target=serve, daemon=True)
    thread.start()
    try:
        yield port
    finally:
        stop.set()
        try:
            listener.close()
        except OSError:
            pass
        thread.join(timeout=2)


def _run_main(module, argv: list[str], runner=None) -> tuple[int, str, str]:
    stdout = io.StringIO()
    stderr = io.StringIO()
    with contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
        if runner is None:
            code = module.main(argv)
        else:
            code = module.main(argv, runner=runner)
    return code, stdout.getvalue(), stderr.getvalue()


class VerifyConnectionSafetyTests(unittest.TestCase):
    def setUp(self) -> None:
        self.module = load_module()

    def test_parse_negotiated_group_handles_pqc_and_classical_output(self) -> None:
        pqc_output = (
            "CONNECTION ESTABLISHED\n"
            "Protocol version: TLSv1.3\n"
            "Negotiated TLS1.3 group: X25519MLKEM768\n"
        )
        self.assertEqual(self.module.parse_negotiated_group(pqc_output), "X25519MLKEM768")
        classical = (
            "CONNECTION ESTABLISHED\n"
            "Protocol version: TLSv1.3\n"
            "Peer Temp Key: X25519, 253 bits\n"
        )
        self.assertEqual(self.module.parse_negotiated_group(classical), "X25519")
        self.assertEqual(self.module.parse_negotiated_group("CONNECTION ESTABLISHED\n"), "unknown")

    def test_parse_certificate_error(self) -> None:
        self.assertEqual(
            self.module.parse_certificate_error(
                "Verification error: self-signed certificate\n"
                "Verify return code: 18 (self-signed certificate)\n"
            ),
            "self-signed certificate",
        )
        self.assertEqual(
            self.module.parse_certificate_error("Verify return code: 0 (ok)\n"),
            "none",
        )

    def test_parse_certificate_error_handles_verify_error_num(self) -> None:
        self.assertEqual(
            self.module.parse_certificate_error(
                "verify error:num=18:self-signed certificate\n"
            ),
            "self-signed certificate",
        )
        self.assertEqual(
            self.module.parse_certificate_error("verify error:num=62:hostname mismatch\n"),
            "hostname mismatch",
        )

    def test_parse_endpoint_handles_ipv6_and_ip_literals(self) -> None:
        parse_endpoint = self.module.parse_endpoint
        self.assertEqual(parse_endpoint("[::1]"), ("::1", 443, "[::1]:443"))
        self.assertEqual(parse_endpoint("[::1]:8443"), ("::1", 8443, "[::1]:8443"))
        self.assertEqual(parse_endpoint("127.0.0.1"), ("127.0.0.1", 443, "127.0.0.1:443"))
        self.assertEqual(
            parse_endpoint("127.0.0.1:8443"),
            ("127.0.0.1", 8443, "127.0.0.1:8443"),
        )
        self.assertEqual(
            parse_endpoint("example.test"),
            ("example.test", 443, "example.test:443"),
        )
        self.assertEqual(
            parse_endpoint("example.test:8443"),
            ("example.test", 8443, "example.test:8443"),
        )
        for malformed in [
            "",
            "   ",
            "[::1",
            "::1",
            "[::1]:",
            "[::1]:abc",
            "[::1]:0",
            "[::1]:70000",
            "example.test:0",
            "example.test:abc",
            "example.test:70000",
            "[::1]extra",
            "[]",
            "[example.test]",
            "[ ::1 ]",
            "[a:b]",
            "[127.0.0.1]",
        ]:
            with self.subTest(endpoint=malformed):
                with self.assertRaises(self.module.ProbeError):
                    parse_endpoint(malformed)

    def test_build_openssl_command_verifies_hosts_and_omits_sni_for_ip_literals(self) -> None:
        ipv6 = self.module.build_openssl_command("openssl", "[::1]")
        self.assertEqual(ipv6[ipv6.index("-connect") + 1], "[::1]:443")
        self.assertEqual(ipv6[ipv6.index("-verify_ip") + 1], "::1")
        self.assertIn("-verify_return_error", ipv6)
        self.assertNotIn("-servername", ipv6)
        self.assertNotIn("-verify_hostname", ipv6)

        ipv4 = self.module.build_openssl_command(
            "openssl",
            "127.0.0.1:8443",
            servername="example.test",
            groups="X25519",
        )
        self.assertEqual(ipv4[ipv4.index("-connect") + 1], "127.0.0.1:8443")
        self.assertEqual(ipv4[ipv4.index("-verify_ip") + 1], "127.0.0.1")
        self.assertEqual(ipv4[ipv4.index("-servername") + 1], "example.test")
        self.assertEqual(ipv4[ipv4.index("-groups") + 1], "X25519")
        self.assertIn("-verify_return_error", ipv4)

        hostname = self.module.build_openssl_command(
            "openssl",
            "example.test",
            groups="X25519",
            verify=False,
        )
        self.assertEqual(hostname[hostname.index("-connect") + 1], "example.test:443")
        self.assertEqual(hostname[hostname.index("-verify_hostname") + 1], "example.test")
        self.assertEqual(hostname[hostname.index("-servername") + 1], "example.test")
        self.assertEqual(hostname[hostname.index("-groups") + 1], "X25519")
        self.assertNotIn("-verify_return_error", hostname)

    def test_probe_pqc_passes_only_for_expected_group(self) -> None:
        def passing_runner(endpoint, **kwargs):
            return 0, (
                "CONNECTION ESTABLISHED\n"
                "Protocol version: TLSv1.3\n"
                "Negotiated TLS1.3 group: X25519MLKEM768\n"
            )

        result = self.module.probe_pqc("cloudflare.com:443", runner=passing_runner)
        self.assertTrue(result.success)
        self.assertEqual(result.negotiated_group, "X25519MLKEM768")
        self.assertEqual(result.protocol, "TLSv1.3")

        def classical_runner(endpoint, **kwargs):
            return 0, (
                "CONNECTION ESTABLISHED\n"
                "Protocol version: TLSv1.3\n"
                "Peer Temp Key: X25519, 253 bits\n"
            )

        failed = self.module.probe_pqc("cloudflare.com:443", runner=classical_runner)
        self.assertFalse(failed.success)
        self.assertEqual(failed.negotiated_group, "X25519")
        self.assertIn("X25519", failed.error)

    def test_probe_pqc_requires_verified_certificate(self) -> None:
        def untrusted_runner(endpoint, **kwargs):
            return 1, "verify error:num=18:self-signed certificate\n"

        result = self.module.probe_pqc("example.test:443", runner=untrusted_runner)
        self.assertFalse(result.success)
        self.assertEqual(result.certificate_error, "self-signed certificate")
        self.assertIn("certificate", result.error)

        def completed_but_unverified_runner(endpoint, **kwargs):
            return 0, (
                "CONNECTION ESTABLISHED\n"
                "Protocol version: TLSv1.3\n"
                "Negotiated TLS1.3 group: X25519MLKEM768\n"
                "Verification error: hostname mismatch\n"
            )

        failed = self.module.probe_pqc(
            "example.test:443", runner=completed_but_unverified_runner
        )
        self.assertFalse(failed.success)
        self.assertEqual(failed.certificate_error, "hostname mismatch")

    def test_probe_pqc_handles_runner_error_and_missing_group(self) -> None:
        def broken_runner(endpoint, **kwargs):
            raise self.module.ProbeError("openssl executable not found")

        result = self.module.probe_pqc("cloudflare.com:443", runner=broken_runner)
        self.assertFalse(result.success)
        self.assertEqual(result.negotiated_group, "unknown")
        self.assertIn("openssl", result.error)

        def no_group_runner(endpoint, **kwargs):
            return 0, "CONNECTION ESTABLISHED\nProtocol version: TLSv1.3\n"

        failed = self.module.probe_pqc("cloudflare.com:443", runner=no_group_runner)
        self.assertFalse(failed.success)
        self.assertEqual(failed.negotiated_group, "unknown")

    def test_probe_certificate_error_requires_connection_and_error(self) -> None:
        def bad_cert_runner(endpoint, **kwargs):
            return 0, (
                "CONNECTION ESTABLISHED\n"
                "Protocol version: TLSv1.2\n"
                "Verification error: self-signed certificate\n"
                "Verify return code: 18 (self-signed certificate)\n"
            )

        result = self.module.probe_certificate_error(
            "self-signed.badssl.com:443", runner=bad_cert_runner
        )
        self.assertTrue(result.success)
        self.assertEqual(result.certificate_error, "self-signed certificate")

        def valid_runner(endpoint, **kwargs):
            return 0, (
                "CONNECTION ESTABLISHED\n"
                "Protocol version: TLSv1.3\n"
                "Verify return code: 0 (ok)\n"
            )

        failed = self.module.probe_certificate_error(
            "example.com:443", runner=valid_runner
        )
        self.assertFalse(failed.success)
        self.assertEqual(failed.certificate_error, "none")

    def test_probe_certificate_error_matches_expectation_case_insensitively(self) -> None:
        def bad_cert_runner(endpoint, **kwargs):
            return 0, (
                "CONNECTION ESTABLISHED\n"
                "Protocol version: TLSv1.3\n"
                "Verification error: self-signed certificate\n"
                "Verify return code: 18 (self-signed certificate)\n"
            )

        expected = self.module.probe_certificate_error(
            "self-signed.badssl.com:443",
            cert_error_expect="SELF-SIGNED",
            runner=bad_cert_runner,
        )
        self.assertTrue(expected.success)

        unexpected = self.module.probe_certificate_error(
            "self-signed.badssl.com:443",
            cert_error_expect="hostname mismatch",
            runner=bad_cert_runner,
        )
        self.assertFalse(unexpected.success)
        self.assertEqual(unexpected.certificate_error, "self-signed certificate")
        self.assertIn("did not match", unexpected.error)

    def test_cli_failure_records_negotiated_group_and_writes_record(self) -> None:
        def runner(endpoint, **kwargs):
            if "badssl" in endpoint:
                return 0, (
                    "CONNECTION ESTABLISHED\n"
                    "Protocol version: TLSv1.2\n"
                    "Verification error: self-signed certificate\n"
                    "Verify return code: 18 (self-signed certificate)\n"
                )
            return 0, (
                "CONNECTION ESTABLISHED\n"
                "Protocol version: TLSv1.3\n"
                "Peer Temp Key: X25519, 253 bits\n"
            )

        with tempfile.TemporaryDirectory() as temp:
            record = Path(temp) / "record.json"
            with mock.patch("sys.stdout"):
                with mock.patch("sys.stderr") as stderr:
                    code = self.module.main(
                        [
                            "--endpoint",
                            "cloudflare.com:443",
                            "--groups",
                            "X25519",
                            "--cert-error-endpoint",
                            "self-signed.badssl.com:443",
                            "--record",
                            str(record),
                        ],
                        runner=runner,
                    )
            self.assertEqual(code, 1)
            written = json.loads(record.read_text(encoding="utf-8"))
            self.assertEqual(written["pqc"]["negotiated_group"], "X25519")
            self.assertFalse(written["pqc"]["success"])
            self.assertTrue(written["cert_error"]["success"])
            stderr_text = "".join(call.args[0] for call in stderr.write.call_args_list)
            self.assertIn("X25519", stderr_text)
            self.assertIn("FAIL", stderr_text)

    def test_cli_passes_with_supporting_endpoint_and_records_result(self) -> None:
        def runner(endpoint, **kwargs):
            if "badssl" in endpoint:
                return 0, (
                    "CONNECTION ESTABLISHED\n"
                    "Protocol version: TLSv1.2\n"
                    "Verification error: self-signed certificate\n"
                    "Verify return code: 18 (self-signed certificate)\n"
                )
            return 0, (
                "CONNECTION ESTABLISHED\n"
                "Protocol version: TLSv1.3\n"
                "Negotiated TLS1.3 group: X25519MLKEM768\n"
            )

        with tempfile.TemporaryDirectory() as temp:
            record = Path(temp) / "record.json"
            with mock.patch("sys.stdout"):
                code = self.module.main(
                    [
                        "--endpoint",
                        "cloudflare.com:443",
                        "--cert-error-endpoint",
                        "self-signed.badssl.com:443",
                        "--platform",
                        "unit-test",
                        "--record",
                        str(record),
                    ],
                    runner=runner,
                )
            self.assertEqual(code, 0)
            written = json.loads(record.read_text(encoding="utf-8"))
            self.assertEqual(written["platform"], "unit-test")
            self.assertEqual(written["pqc"]["negotiated_group"], "X25519MLKEM768")
            self.assertTrue(written["pqc"]["success"])
            self.assertTrue(written["cert_error"]["success"])
            self.assertEqual(written["result"], "PASS")
            self.assertEqual(
                written["endpoints"],
                {"pqc": "cloudflare.com:443", "cert_error": "self-signed.badssl.com:443"},
            )
            self.assertEqual(written["protocol"], "TLSv1.3")
            self.assertEqual(written["negotiated_group"], "X25519MLKEM768")
            self.assertEqual(written["certificate_error"], "self-signed certificate")

    def test_record_prefers_pqc_certificate_error_when_pqc_fails_verification(self) -> None:
        def runner(endpoint, **kwargs):
            if "pqc" in endpoint:
                return 1, "verify error:num=18:self-signed certificate\n"
            return 0, (
                "CONNECTION ESTABLISHED\n"
                "Protocol version: TLSv1.3\n"
                "Verification error: hostname mismatch\n"
                "Verify return code: 62 (hostname mismatch)\n"
            )

        with tempfile.TemporaryDirectory() as temp:
            record = Path(temp) / "record.json"
            code, _stdout, stderr = _run_main(
                self.module,
                [
                    "--endpoint",
                    "pqc.test:443",
                    "--cert-error-endpoint",
                    "certerr.test:443",
                    "--record",
                    str(record),
                ],
                runner=runner,
            )
            self.assertEqual(code, 1)
            self.assertIn("PQC verification: FAIL", stderr)
            written = json.loads(record.read_text(encoding="utf-8"))
            self.assertEqual(written["result"], "FAIL")
            self.assertEqual(written["pqc"]["certificate_error"], "self-signed certificate")
            self.assertEqual(written["cert_error"]["certificate_error"], "hostname mismatch")
            self.assertEqual(written["certificate_error"], "self-signed certificate")

    def test_cli_forwards_groups_servername_and_timeout_unchanged(self) -> None:
        calls = []

        def runner(endpoint, **kwargs):
            calls.append((endpoint, kwargs))
            return 0, (
                "CONNECTION ESTABLISHED\n"
                "Protocol version: TLSv1.3\n"
                "Negotiated TLS1.3 group: X25519MLKEM768\n"
            )

        with tempfile.TemporaryDirectory() as temp:
            record = Path(temp) / "record.json"
            code, _stdout, stderr = _run_main(
                self.module,
                [
                    "--endpoint",
                    "example.test:443",
                    "--groups",
                    "X25519",
                    "--servername",
                    "example.test",
                    "--timeout",
                    "7",
                    "--record",
                    str(record),
                ],
                runner=runner,
            )
            self.assertEqual(code, 0, stderr)
            self.assertEqual(
                calls,
                [
                    (
                        "example.test:443",
                        {
                            "servername": "example.test",
                            "groups": "X25519",
                            "timeout": 7,
                        },
                    )
                ],
            )

    def test_run_openssl_forwards_cli_values_to_real_command(self) -> None:
        captured = {}

        class FakeProcess:
            returncode = 0

            def communicate(self, input=None, timeout=None):
                return b"CONNECTION ESTABLISHED\n", None

            def kill(self):
                pass

        def fake_popen(command, **kwargs):
            captured["command"] = command
            return FakeProcess()

        with mock.patch.object(
            self.module.subprocess, "Popen", side_effect=fake_popen
        ), mock.patch.object(
            self.module.shutil, "which", return_value="/usr/bin/openssl"
        ):
            returncode, output = self.module.run_openssl(
                "example.test:443",
                servername="example.test",
                groups="X25519",
                timeout=7,
            )
        self.assertEqual(returncode, 0)
        self.assertIn("CONNECTION ESTABLISHED", output)
        command = captured["command"]
        self.assertEqual(command[0], "/usr/bin/openssl")
        self.assertEqual(command[command.index("-connect") + 1], "example.test:443")
        self.assertEqual(command[command.index("-servername") + 1], "example.test")
        self.assertEqual(command[command.index("-groups") + 1], "X25519")
        self.assertEqual(command[command.index("-verify_hostname") + 1], "example.test")
        self.assertIn("-verify_return_error", command)

    def test_timeout_kills_child_and_reports_diagnostic(self) -> None:
        class TimeoutProcess:
            def __init__(self):
                self.killed = False
                self.communicate_calls = 0

            def communicate(self, input=None, timeout=None):
                self.communicate_calls += 1
                if self.communicate_calls == 1:
                    raise subprocess.TimeoutExpired(cmd="openssl", timeout=timeout)
                return b"", None

            def kill(self):
                self.killed = True

        process = TimeoutProcess()
        with mock.patch.object(
            self.module.subprocess, "Popen", return_value=process
        ), mock.patch.object(
            self.module.shutil, "which", return_value="/usr/bin/openssl"
        ):
            with self.assertRaises(self.module.ProbeError) as context:
                self.module.run_openssl("example.test:443", timeout=1)
        self.assertTrue(process.killed)
        self.assertGreaterEqual(process.communicate_calls, 2)
        self.assertIn("timed out", str(context.exception))

    def test_timeout_falls_back_to_wait_when_communicate_stays_stuck(self) -> None:
        class StuckProcess:
            def __init__(self):
                self.kill_calls = 0
                self.waited = False

            def communicate(self, input=None, timeout=None):
                raise subprocess.TimeoutExpired(cmd="openssl", timeout=timeout)

            def kill(self):
                self.kill_calls += 1

            def wait(self, timeout=None):
                self.waited = True
                return 0

        process = StuckProcess()
        with mock.patch.object(
            self.module.subprocess, "Popen", return_value=process
        ), mock.patch.object(
            self.module.shutil, "which", return_value="/usr/bin/openssl"
        ):
            with self.assertRaises(self.module.ProbeError):
                self.module.run_openssl("example.test:443", timeout=1)
        self.assertGreaterEqual(process.kill_calls, 2)
        self.assertTrue(process.waited)

    def test_run_openssl_oserror_kills_and_reaps_child(self) -> None:
        class OSErrorProcess:
            def __init__(self):
                self.killed = False
                self.waited = False

            def communicate(self, input=None, timeout=None):
                raise OSError("broken pipe")

            def kill(self):
                self.killed = True

            def wait(self, timeout=None):
                self.waited = True
                return 0

        process = OSErrorProcess()
        with mock.patch.object(
            self.module.subprocess, "Popen", return_value=process
        ), mock.patch.object(
            self.module.shutil, "which", return_value="/usr/bin/openssl"
        ):
            with self.assertRaises(self.module.ProbeError) as context:
                self.module.run_openssl("example.test:443", timeout=1)
        self.assertTrue(process.killed)
        self.assertTrue(process.waited)
        self.assertIn("could not run openssl", str(context.exception))

    def test_real_stalled_endpoint_times_out_and_kills_child(self) -> None:
        with _stalled_tcp_server() as port:
            with tempfile.TemporaryDirectory() as temp:
                record = Path(temp) / "record.json"
                started = time.monotonic()
                code, _stdout, stderr = _run_main(
                    self.module,
                    [
                        "--endpoint",
                        f"127.0.0.1:{port}",
                        "--timeout",
                        "1",
                        "--record",
                        str(record),
                    ],
                )
                elapsed = time.monotonic() - started
                self.assertEqual(code, 1)
                self.assertLess(elapsed, 5.0)
                self.assertIn("PQC verification: FAIL", stderr)
                self.assertIn("timed out", stderr)
                written = json.loads(record.read_text(encoding="utf-8"))
                self.assertEqual(written["result"], "FAIL")
                self.assertIn("timed out", written["pqc"]["error"])

    def test_real_early_close_endpoint_fails_with_diagnostic(self) -> None:
        with _early_close_tcp_server() as port:
            with tempfile.TemporaryDirectory() as temp:
                record = Path(temp) / "record.json"
                code, _stdout, stderr = _run_main(
                    self.module,
                    [
                        "--endpoint",
                        f"127.0.0.1:{port}",
                        "--timeout",
                        "5",
                        "--record",
                        str(record),
                    ],
                )
                self.assertEqual(code, 1)
                self.assertIn("PQC verification: FAIL", stderr)
                written = json.loads(record.read_text(encoding="utf-8"))
                self.assertEqual(written["result"], "FAIL")
                self.assertTrue(written["pqc"]["error"])
                self.assertIn("did not complete", written["pqc"]["error"])

    def test_local_openssl_fixture_trusted_pqc_passes(self) -> None:
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            cert, key = _generate_self_signed_cert(root)
            with _local_tls_server(cert, key, groups="X25519MLKEM768") as port:
                record = root / "record.json"
                with _trust_cert_file(cert):
                    code, stdout, stderr = _run_main(
                        self.module,
                        [
                            "--endpoint",
                            f"localhost:{port}",
                            "--platform",
                            "local-fixture",
                            "--record",
                            str(record),
                        ],
                    )
                self.assertEqual(code, 0, stderr)
                self.assertIn("PQC verification: PASS", stdout)
                written = json.loads(record.read_text(encoding="utf-8"))
                self.assertEqual(written["result"], "PASS")
                self.assertEqual(written["protocol"], "TLSv1.3")
                self.assertEqual(written["negotiated_group"], "X25519MLKEM768")
                self.assertEqual(written["certificate_error"], "none")
                self.assertEqual(written["endpoints"]["pqc"], f"localhost:{port}")
                self.assertIsNone(written["endpoints"]["cert_error"])
                self.assertTrue(written["pqc"]["success"])

    def test_local_openssl_fixture_ip_literal_verifies_without_sni(self) -> None:
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            cert, key = _generate_self_signed_cert(root)
            with _local_tls_server(cert, key, groups="X25519MLKEM768") as port:
                record = root / "record.json"
                with _trust_cert_file(cert):
                    code, stdout, stderr = _run_main(
                        self.module,
                        [
                            "--endpoint",
                            f"127.0.0.1:{port}",
                            "--record",
                            str(record),
                        ],
                    )
                self.assertEqual(code, 0, stderr)
                self.assertIn("PQC verification: PASS", stdout)
                written = json.loads(record.read_text(encoding="utf-8"))
                self.assertEqual(written["result"], "PASS")
                self.assertEqual(written["negotiated_group"], "X25519MLKEM768")

    def test_local_openssl_fixture_untrusted_pqc_fails(self) -> None:
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            cert, key = _generate_self_signed_cert(root)
            with _local_tls_server(cert, key, groups="X25519MLKEM768") as port:
                record = root / "record.json"
                with _without_cert_file():
                    code, _stdout, stderr = _run_main(
                        self.module,
                        [
                            "--endpoint",
                            f"localhost:{port}",
                            "--record",
                            str(record),
                        ],
                    )
                self.assertEqual(code, 1)
                self.assertIn("PQC verification: FAIL", stderr)
                written = json.loads(record.read_text(encoding="utf-8"))
                self.assertEqual(written["result"], "FAIL")
                self.assertFalse(written["pqc"]["success"])
                self.assertNotEqual(written["pqc"]["certificate_error"], "none")
                self.assertEqual(
                    written["certificate_error"], written["pqc"]["certificate_error"]
                )

    def test_local_openssl_fixture_hostname_mismatch_fails(self) -> None:
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            cert, key = _generate_self_signed_cert(
                root,
                common_name="other.test",
                san="DNS:other.test",
            )
            with _local_tls_server(cert, key, groups="X25519MLKEM768") as port:
                record = root / "record.json"
                with _trust_cert_file(cert):
                    code, _stdout, stderr = _run_main(
                        self.module,
                        [
                            "--endpoint",
                            f"localhost:{port}",
                            "--record",
                            str(record),
                        ],
                    )
                self.assertEqual(code, 1)
                self.assertIn("PQC verification: FAIL", stderr)
                written = json.loads(record.read_text(encoding="utf-8"))
                self.assertEqual(written["result"], "FAIL")
                self.assertFalse(written["pqc"]["success"])
                self.assertIn(
                    "hostname mismatch", written["pqc"]["certificate_error"].lower()
                )

    def test_local_openssl_fixture_negative_group_record(self) -> None:
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            cert, key = _generate_self_signed_cert(root)
            with _local_tls_server(cert, key, groups="X25519") as port:
                record = root / "record.json"
                with _trust_cert_file(cert):
                    code, _stdout, stderr = _run_main(
                        self.module,
                        [
                            "--endpoint",
                            f"localhost:{port}",
                            "--record",
                            str(record),
                        ],
                    )
                self.assertEqual(code, 1)
                self.assertIn("X25519", stderr)
                written = json.loads(record.read_text(encoding="utf-8"))
                self.assertEqual(written["result"], "FAIL")
                self.assertEqual(written["negotiated_group"], "X25519")
                self.assertEqual(written["pqc"]["negotiated_group"], "X25519")
                self.assertFalse(written["pqc"]["success"])

    def test_local_openssl_fixture_cert_error_expectation(self) -> None:
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            trusted_cert, trusted_key = _generate_self_signed_cert(root)
            untrusted_cert, untrusted_key = _generate_self_signed_cert(
                root,
                common_name="untrusted",
                san="DNS:localhost,IP:127.0.0.1,IP:::1",
            )
            with _local_tls_server(
                trusted_cert, trusted_key, groups="X25519MLKEM768"
            ) as trusted_port, _local_tls_server(
                untrusted_cert, untrusted_key, groups="X25519MLKEM768"
            ) as untrusted_port:
                expected_record = root / "expected.json"
                with _trust_cert_file(trusted_cert):
                    code, _stdout, stderr = _run_main(
                        self.module,
                        [
                            "--endpoint",
                            f"localhost:{trusted_port}",
                            "--cert-error-endpoint",
                            f"localhost:{untrusted_port}",
                            "--cert-error-expect",
                            "self-signed",
                            "--record",
                            str(expected_record),
                        ],
                    )
                self.assertEqual(code, 0, stderr)
                written = json.loads(expected_record.read_text(encoding="utf-8"))
                self.assertEqual(written["result"], "PASS")
                self.assertTrue(written["cert_error"]["success"])
                self.assertIn(
                    "self-signed", written["cert_error"]["certificate_error"].lower()
                )
                self.assertEqual(
                    written["certificate_error"],
                    written["cert_error"]["certificate_error"],
                )
                self.assertEqual(
                    written["endpoints"]["cert_error"], f"localhost:{untrusted_port}"
                )

                unexpected_record = root / "unexpected.json"
                with _trust_cert_file(trusted_cert):
                    code, _stdout, stderr = _run_main(
                        self.module,
                        [
                            "--endpoint",
                            f"localhost:{trusted_port}",
                            "--cert-error-endpoint",
                            f"localhost:{untrusted_port}",
                            "--cert-error-expect",
                            "hostname mismatch",
                            "--record",
                            str(unexpected_record),
                        ],
                    )
                self.assertEqual(code, 1)
                self.assertIn("Certificate-error verification: FAIL", stderr)
                written = json.loads(unexpected_record.read_text(encoding="utf-8"))
                self.assertEqual(written["result"], "FAIL")
                self.assertFalse(written["cert_error"]["success"])
                self.assertIn(
                    "self-signed", written["cert_error"]["certificate_error"].lower()
                )
                self.assertIn("did not match", written["cert_error"]["error"])

    def test_missing_openssl_is_reported_as_probe_error(self) -> None:
        with mock.patch.object(self.module.shutil, "which", return_value=None):
            with self.assertRaises(self.module.ProbeError):
                self.module.run_openssl("cloudflare.com:443")


if __name__ == "__main__":
    unittest.main()
