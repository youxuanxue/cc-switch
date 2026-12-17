"""PATH-resistant lsof resolution for agent / LaunchAgent shells."""

from __future__ import annotations

import os
import unittest
from unittest.mock import patch

from cargo_boundary.unix import resolve_lsof


class ResolveLsofTests(unittest.TestCase):
    def test_falls_back_to_usr_sbin_when_which_misses(self):
        with patch("cargo_boundary.unix.shutil.which", return_value=None):
            with patch(
                "cargo_boundary.unix.os.path.isfile",
                side_effect=lambda p: p == "/usr/sbin/lsof",
            ):
                with patch(
                    "cargo_boundary.unix.os.access",
                    side_effect=lambda p, mode: p == "/usr/sbin/lsof" and mode == os.X_OK,
                ):
                    self.assertEqual(resolve_lsof(), "/usr/sbin/lsof")

    def test_prefers_which_when_present(self):
        with patch("cargo_boundary.unix.shutil.which", return_value="/opt/bin/lsof"):
            self.assertEqual(resolve_lsof(), "/opt/bin/lsof")

    def test_returns_none_when_absent(self):
        with patch("cargo_boundary.unix.shutil.which", return_value=None):
            with patch("cargo_boundary.unix.os.path.isfile", return_value=False):
                self.assertIsNone(resolve_lsof())


if __name__ == "__main__":
    unittest.main()
