#!/usr/bin/env python3
"""Unit tests for scripts/verify-connection-safety.py without network access."""

from __future__ import annotations

import importlib.util
import json
import tempfile
import unittest
from pathlib import Path
from unittest import mock

SCRIPT = Path(__file__).resolve().parent / "verify-connection-safety.py"


def load_module():
    spec = importlib.util.spec_from_file_location("verify_connection_safety", SCRIPT)
    module = importlib.util.module_from_spec(spec)
    assert spec.loader is not None
    spec.loader.exec_module(module)
    return module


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

    def test_missing_openssl_is_reported_as_probe_error(self) -> None:
        with mock.patch.object(self.module.shutil, "which", return_value=None):
            with self.assertRaises(self.module.ProbeError):
                self.module.run_openssl("cloudflare.com:443")


if __name__ == "__main__":
    unittest.main()
