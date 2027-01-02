"""Offline regression checks for the RustSec policy."""

from contextlib import redirect_stdout
import io
import unittest
from unittest.mock import patch

import check_audit as audit


class AuditTests(unittest.TestCase):
    def evaluate(self, package, advisory, active=()):
        name, version = package
        finding = {"package": {"name": name, "version": version}, "advisory": {"id": advisory}}
        report = {"vulnerabilities": {"list": [finding], "count": 1}, "warnings": {}}
        builds = {t: {package} if t in active else set() for t in audit.TARGETS}
        with redirect_stdout(io.StringIO()):
            return audit.check(report, builds)

    def test_lock_only_exception_expires_on_either_target(self):
        for key, ids in audit.LOCK_ONLY.items():
            for advisory in ids:
                self.assertEqual(self.evaluate(key, advisory), 0)
                for target in audit.TARGETS:
                    self.assertEqual(self.evaluate(key, advisory, [target]), 1)

    def test_exceptions_require_exact_version_and_id(self):
        for key, ids in (audit.KNOWN_IN_BUILD | audit.LOCK_ONLY).items():
            advisory = next(iter(ids))
            if key in audit.KNOWN_IN_BUILD:
                self.assertEqual(self.evaluate(key, advisory, audit.TARGETS), 0)
            self.assertEqual(self.evaluate(key, "NEW"), 1)
            self.assertEqual(self.evaluate((key[0], "99.99.99"), advisory), 1)

    def test_incomplete_report_cannot_pass_as_clean(self):
        with self.assertRaises(ValueError):
            audit.check({"vulnerabilities": {"list": [], "count": 1}, "warnings": {}}, {})

    @patch("check_audit.subprocess.check_output")
    def test_target_tree_must_be_readable(self, output):
        output.return_value = "porygon-z v0.5.2 (/tmp/path with spaces)\nexample v1.2.3 (*)\n"
        self.assertIn(("example", "1.2.3"), audit.build_packages(audit.TARGETS[0]))
        for invalid in ("", "example v1.2.3", "unexpected output"):
            output.return_value = invalid
            with self.assertRaises(ValueError):
                audit.build_packages(audit.TARGETS[0])
