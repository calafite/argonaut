# author: Walter Linhares
# created: 2026-12-19
# modified: 2026-12-19
"""tests for profiler process execution and failure handling."""

import contextlib
import importlib.util
import io
import pathlib
import sys
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[2]
PROFILER_PATH = ROOT / "src" / "core" / "profiler.py"
PROFILER_SPEC = importlib.util.spec_from_file_location(
    "argonaut_profiler", PROFILER_PATH
)
if PROFILER_SPEC is None or PROFILER_SPEC.loader is None:
    raise ImportError("profiler module could not be loaded")
PROFILER = importlib.util.module_from_spec(PROFILER_SPEC)
PROFILER_SPEC.loader.exec_module(PROFILER)


class ProfilerTests(unittest.TestCase):
    """verify bounded process execution and diagnostic behavior."""

    def test_stdout(self):
        """capture child output when a command succeeds."""
        result = PROFILER.run_tool([sys.executable, "-c", "print('ready')"], timeout=2)

        self.assertIsNotNone(result)
        self.assertEqual(result.returncode, 0)
        self.assertEqual(result.stdout, "ready\n")

    def test_missing_executable(self):
        """report a missing executable and return no child result."""
        output = io.StringIO()
        with contextlib.redirect_stdout(output):
            result = PROFILER.run_tool(["argonaut_missing_tool_20261219"], timeout=2)

        self.assertIsNone(result)
        self.assertIn("executable was not found", output.getvalue())

    def test_timeout(self):
        """report a timed-out child and return no child result."""
        output = io.StringIO()
        with contextlib.redirect_stdout(output):
            result = PROFILER.run_tool(
                [sys.executable, "-c", "import time; time.sleep(1)"], timeout=0.01
            )

        self.assertIsNone(result)
        self.assertIn("timed out", output.getvalue())


if __name__ == "__main__":
    unittest.main()
