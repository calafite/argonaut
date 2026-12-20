# author: Walter Linhares
# created: 2026-12-19
# modified: 2026-12-19
"""check direct profiler imports and extracted module behavior."""

import contextlib
import importlib
import importlib.util
import io
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

CORE_PATH = Path(__file__).parents[1] / "src/core"
PROFILER_PATH = CORE_PATH / "profiler.py"
FIXTURE_PATH = Path(__file__).parent / "fixtures/profiler"


class ProfilerModuleTests(unittest.TestCase):
    """verify direct imports and separated profiler responsibilities."""

    @classmethod
    def setUpClass(cls):
        """load the facade and extracted modules from the donor source tree."""
        sys.path.insert(0, str(CORE_PATH))
        spec = importlib.util.spec_from_file_location(
            "argonaut_profiler", PROFILER_PATH
        )
        if spec is None or spec.loader is None:
            raise ImportError("profiler module could not be loaded")
        cls.profiler = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(cls.profiler)
        cls.perf = cls.profiler.PERF_MODULE
        cls.mca = cls.profiler.MCA_MODULE
        cls.report = cls.profiler.REPORT_MODULE

    @classmethod
    def tearDownClass(cls):
        """remove the donor source path after all module checks complete."""
        sys.path.remove(str(CORE_PATH))

    def test_report_fixture(self):
        """parse function hotspots from a deterministic report fixture."""
        report_text = (FIXTURE_PATH / "perf_report.txt").read_text(encoding="utf-8")
        self.assertEqual(
            self.perf.parse_report(report_text),
            [
                "70.00% app app [.] main_loop",
                "20.00% app app [.] parse_input",
                "10.00% app app [.] hash_data",
                "5.00% app app [.] allocate",
                "2.00% app app [.] cleanup",
            ],
        )

    def test_annotation_fixture(self):
        """parse and rank instruction hotspots from a fixed fixture."""
        annotation_text = (FIXTURE_PATH / "perf_annotation.txt").read_text(
            encoding="utf-8"
        )
        self.assertEqual(
            self.perf.parse_annotation(annotation_text),
            [
                (5.0, "0x1000", "add eax, ebx"),
                (4.0, "0x1002", "call worker"),
                (3.0, "0x1004", "sub eax, 1"),
                (2.0, "0x1001", "mov eax, [rbx + 4]"),
                (1.5, "0x1005", "cmp eax, 0"),
            ],
        )

    def test_sampling_baseline(self):
        """preserve the recorded marker output and remove temporary data."""
        report_result = SimpleNamespace(returncode=0, stdout="", stderr="")
        command_results = [
            SimpleNamespace(
                returncode=0,
                stdout=(FIXTURE_PATH / "perf_report.txt").read_text(encoding="utf-8"),
                stderr="",
            ),
            SimpleNamespace(
                returncode=0,
                stdout=(FIXTURE_PATH / "perf_annotation.txt").read_text(
                    encoding="utf-8"
                ),
                stderr="",
            ),
        ]
        captured = io.StringIO()
        with (
            contextlib.redirect_stdout(captured),
            patch.object(self.perf, "check_tool", return_value=True),
            patch.object(self.perf, "run_tool", return_value=report_result),
            patch.object(
                self.perf, "run_command", side_effect=command_results
            ) as command_run,
        ):
            self.perf.sample_perf("/fixtures/app", ["/fixtures/input.txt"])

        baseline = (FIXTURE_PATH / "perf_sampling_baseline.txt").read_text(
            encoding="utf-8"
        )
        self.assertEqual(captured.getvalue(), baseline)
        self.assertEqual(command_run.call_count, 2)
        data_paths = [call.args[0][3] for call in command_run.call_args_list]
        self.assertEqual(data_paths[0], data_paths[1])
        self.assertFalse(Path(data_paths[0]).exists())

    def test_sampling_fallback(self):
        """retry cycle sampling and clean temporary data after report failure."""
        failed_result = SimpleNamespace(returncode=1, stdout="", stderr="restricted")
        passed_result = SimpleNamespace(returncode=0, stdout="", stderr="")
        captured = io.StringIO()
        with (
            contextlib.redirect_stdout(captured),
            patch.object(self.perf, "check_tool", return_value=True),
            patch.object(
                self.perf,
                "run_tool",
                side_effect=[failed_result, passed_result],
            ) as tool_run,
            patch.object(
                self.perf,
                "run_command",
                return_value=failed_result,
            ) as command_run,
        ):
            self.perf.sample_perf("/fixtures/app", ["/fixtures/input.txt"])

        first_record = tool_run.call_args_list[0].args[0]
        fallback_record = tool_run.call_args_list[1].args[0]
        self.assertIn("cycles:u", first_record)
        event_index = fallback_record.index("-e") + 1
        self.assertEqual(fallback_record[event_index], "cycles")
        data_path = command_run.call_args.args[0][3]
        self.assertFalse(Path(data_path).exists())
        self.assertEqual(
            captured.getvalue(),
            "@@ARGO_SECTION@@Instruction-Level CPU Hotspots (perf sampling)\n",
        )

    def test_facade(self):
        """keep direct facade imports used by existing profiler tests."""
        self.assertEqual(self.profiler.parse_stats(["12;u;cycles"]), {"cycles": 12})

    def test_foreign(self):
        """prefer bundled modules when a foreign package is cached first."""
        with tempfile.TemporaryDirectory() as temp_dir:
            package_dir = Path(temp_dir) / "profiler_modules"
            package_dir.mkdir()
            (package_dir / "__init__.py").write_text("foreign = True\n")
            script = (
                "import runpy, sys; "
                "sys.path.insert(0, sys.argv[1]); "
                "import profiler_modules; "
                "runpy.run_path(sys.argv[2], run_name='direct_profiler')"
            )
            result = subprocess.run(  # noqa: S603, RUF100
                [sys.executable, "-c", script, temp_dir, str(PROFILER_PATH)],
                capture_output=True,
                text=True,
                check=False,
                shell=False,
            )

        self.assertEqual(result.returncode, 0, result.stderr)

    def test_bare_start(self):
        """load the facade without site so implicit submodule imports fail."""
        result = subprocess.run(  # noqa: S603, RUF100
            [sys.executable, "-S", "-B", str(PROFILER_PATH)],
            capture_output=True,
            text=True,
            check=False,
            shell=False,
        )

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("@@ARGO_ERR@@Insufficient arguments", result.stdout)

    def test_domains(self):
        """expose perf, MCA, and report operations from their own modules."""
        self.assertTrue(callable(self.perf.run_perf))
        self.assertEqual(self.mca.parse_mca(""), [])
        self.assertTrue(callable(self.report.analyze_size))

    def test_cleanup_error(self):
        """report a failed temporary-file removal without hiding it."""
        with tempfile.NamedTemporaryFile(delete=False) as temp_data:
            data_path = Path(temp_data.name)
        output = io.StringIO()
        with (
            contextlib.redirect_stdout(output),
            patch.object(self.perf.os, "remove", side_effect=OSError("locked")),
        ):
            self.perf.remove_data(str(data_path))

        self.assertTrue(data_path.exists())
        self.assertIn(
            "Failed to remove temporary profiler file: locked", output.getvalue()
        )
        data_path.unlink()

    def test_input_sort(self):
        """sort numbered fixture files by their numeric segments."""
        with tempfile.TemporaryDirectory() as temp_dir:
            for filename in ("in_10.txt", "in_2.txt", "in_1.txt"):
                (Path(temp_dir) / filename).write_text("", encoding="utf-8")
            file_paths = self.profiler.list_inputs(temp_dir)

        self.assertEqual(
            [Path(file_path).name for file_path in file_paths],
            ["in_1.txt", "in_2.txt", "in_10.txt"],
        )

    def test_stdout(self):
        """return captured stdout for a successful child process."""
        result = self.profiler.run_tool(
            [sys.executable, "-c", "print('ready')"], timeout=2
        )

        self.assertIsNotNone(result)
        self.assertEqual(result.returncode, 0)
        self.assertEqual(result.stdout, "ready\n")

    def test_missing(self):
        """report a missing executable and return no child result."""
        output = io.StringIO()
        with contextlib.redirect_stdout(output):
            result = self.profiler.run_tool(
                ["argonaut_missing_tool_20261219"], timeout=2
            )

        self.assertIsNone(result)
        self.assertIn("executable was not found", output.getvalue())

    def test_timeout(self):
        """report a timed-out child and return no child result."""
        output = io.StringIO()
        with contextlib.redirect_stdout(output):
            result = self.profiler.run_tool(
                [sys.executable, "-c", "import time; time.sleep(1)"], timeout=0.01
            )

        self.assertIsNone(result)
        self.assertIn("timed out", output.getvalue())


if __name__ == "__main__":
    unittest.main()
