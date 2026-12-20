# author: Walter Linhares
# created: 2026-07-11
# modified: 2026-12-19
"""coordinate profiler modules and preserve direct script imports."""

import importlib
import importlib.util
import os
import sys
import tempfile
import uuid
from pathlib import Path


def load_modules():
    """load modules from this bundle under a private package name."""
    package_root = Path(__file__).resolve().parent / "profiler_modules"
    package_name = f"_argonaut_profiler_{uuid.uuid4().hex}"
    package_file = package_root / "__init__.py"
    package_spec = importlib.util.spec_from_file_location(
        package_name,
        package_file,
        submodule_search_locations=[str(package_root)],
    )
    if package_spec is None or package_spec.loader is None:
        raise ImportError(f"profiler package could not be loaded from {package_root}")

    package_module = importlib.util.module_from_spec(package_spec)
    sys.modules[package_name] = package_module
    package_spec.loader.exec_module(package_module)
    common_module = importlib.import_module(f"{package_name}.common")
    perf_module = importlib.import_module(f"{package_name}.perf")
    mca_module = importlib.import_module(f"{package_name}.mca")
    report_module = importlib.import_module(f"{package_name}.report")
    return common_module, perf_module, mca_module, report_module


COMMON_MODULE, PERF_MODULE, MCA_MODULE, REPORT_MODULE = load_modules()

locale_env = COMMON_MODULE.locale_env
check_tool = COMMON_MODULE.check_tool
list_inputs = COMMON_MODULE.list_inputs
run_command = COMMON_MODULE.run_command
run_tool = COMMON_MODULE.run_tool

parse_stats = PERF_MODULE.parse_stats
run_perf = PERF_MODULE.run_perf
sample_perf = PERF_MODULE.sample_perf
run_valgrind = PERF_MODULE.run_valgrind

sanitize_segment = MCA_MODULE.sanitize_segment
parse_mca = MCA_MODULE.parse_mca
format_stat = MCA_MODULE.format_stat
emit_regions = MCA_MODULE.emit_regions
run_mca = MCA_MODULE.run_mca

build_command = REPORT_MODULE.build_command
report_vectorization = REPORT_MODULE.report_vectorization
analyze_size = REPORT_MODULE.analyze_size


def main():
    """coordinate all configured profiling reports and clean temporary input."""
    if len(sys.argv) < 6:
        print("@@ARGO_ERR@@Insufficient arguments supplied to profiler script.")
        return

    binary = sys.argv[1]
    input_path = sys.argv[2] if sys.argv[2] != "none" else None
    asm_file = sys.argv[3] if sys.argv[3] != "none" else None
    source_file = sys.argv[4] if sys.argv[4] != "none" else None
    compiler = sys.argv[5] if sys.argv[5] != "none" else None

    input_files = list_inputs(input_path)
    interactive_temp = None

    try:
        if input_path is None:
            stdin_data = sys.stdin.read()
            with tempfile.NamedTemporaryFile(
                mode="w", suffix=".txt", delete=False
            ) as tmp:
                tmp.write(stdin_data)
                interactive_temp = tmp.name
            input_files = [interactive_temp]

        run_perf(binary, input_files)
        sample_perf(binary, input_files)
        run_valgrind(binary, input_files)
        run_mca(asm_file)
        report_vectorization(compiler, source_file)
        analyze_size(binary)
    finally:
        if interactive_temp and os.path.exists(interactive_temp):
            try:
                os.remove(interactive_temp)
            except OSError as error:
                print(f"@@ARGO_ERR@@Failed to remove temporary profiler file: {error}")


if __name__ == "__main__":
    main()
