# author: Walter Linhares
# created: 2026-12-19
# modified: 2026-12-19
"""check the GDB tracer protocol at a controlled debugger boundary."""

import contextlib
import io
import runpy
import sys
import types
import unittest
from pathlib import Path

TRACER_PATH = Path(__file__).parents[1] / "src/core/tracer.py"


class FakeFrame:
    """provide a controlled frame boundary for tracer tests."""

    def __init__(self, *, fail_name=False, older=None):
        """store frame behavior and its next frame."""
        self.fail_name = fail_name
        self.next_frame = older

    def name(self):
        """return a fake symbol name or raise a GDB boundary error."""
        if self.fail_name:
            raise FakeGdbError("symbol lookup failed")
        return "main"

    def find_sal(self):
        """return no source location for this fake frame."""
        return

    def older(self):
        """return the next older frame."""
        return self.next_frame


class FakeGdbError(Exception):
    """represent an error raised by the GDB Python API."""


class FakeGdb(types.ModuleType):
    """supply the minimal GDB API needed by the embedded tracer."""

    def __init__(self, frame):
        """initialize the fake module with a frame chain."""
        super().__init__("gdb")
        self.error = FakeGdbError
        self.frame = frame

    def execute(self, command):
        """accept GDB commands without launching a process."""
        return

    def newest_frame(self):
        """return the configured newest frame."""
        return self.frame


def run_tracer(frame):
    """run the tracer with a fake GDB module and capture its protocol output."""
    output = io.StringIO()
    previous_gdb = sys.modules.get("gdb")
    sys.modules["gdb"] = FakeGdb(frame)
    try:
        with contextlib.redirect_stdout(output):
            runpy.run_path(str(TRACER_PATH), run_name="__main__")
    finally:
        if previous_gdb is None:
            del sys.modules["gdb"]
        else:
            sys.modules["gdb"] = previous_gdb
    return output.getvalue()


class TracerTests(unittest.TestCase):
    """check observable tracer output using only a fake GDB boundary."""

    def test_frame_error(self):
        """retain emitted frames and diagnose a later GDB frame error."""
        output = run_tracer(FakeFrame(older=FakeFrame(fail_name=True)))

        self.assertIn("@@ARGO_FRAME@@main@@??@@0@@", output)
        self.assertIn(
            "@@ARGO_ERR@@Trace frame collection failed: symbol lookup failed", output
        )


if __name__ == "__main__":
    unittest.main()
