# author: Walter Linhares
# created: 2026-12-19
# modified: 2026-12-19
"""compiler diagnostics and executable size reporting."""

import json
import os
import subprocess

from .common import check_tool, locale_env, run_command, run_tool


def build_command(compiler, source_file, cpp_std="20", mode="", include_dirs=None):
    """build compiler arguments for vectorization diagnostics."""
    compiler_parts = compiler.split()
    if not compiler_parts:
        return []

    base_compiler = compiler_parts[0]
    is_clang = "clang" in base_compiler.lower()

    mode_key = (mode or "").lower()
    if mode_key == "o3":
        opt_flags = ["-O3"]
    elif mode_key == "ofast":
        opt_flags = ["-O3", "-ffast-math"]
    else:
        opt_flags = ["-O2"]

    command = list(compiler_parts)
    command.append(f"-std=c++{cpp_std}")
    command.append("-DLOCAL")
    for include_directory in include_dirs or []:
        command.extend(["-I", include_directory])
    command.extend(opt_flags)

    if is_clang:
        command.append("-Rpass-missed=loop-vectorize")
    else:
        command.extend(["-ftree-vectorize", "-fopt-info-vec-missed"])

    command.extend(["-c", source_file, "-o", os.devnull])
    return command


def report_vectorization(compiler, source_file):
    """compile the source and report missed vectorization opportunities."""
    if (
        not compiler
        or not compiler.strip()
        or not source_file
        or not os.path.exists(source_file)
    ):
        return

    print("@@ARGO_SECTION@@Compiler Vectorization Diagnostics")

    cpp_std = os.environ.get("ARGO_CPP_STD", "20").strip() or "20"
    mode = os.environ.get("ARGO_BUILD_MODE", "").strip()
    raw_includes = os.environ.get("ARGO_INCLUDE_DIRS", "[]")
    try:
        parsed_includes = json.loads(raw_includes)
        include_dirs = (
            [str(include_directory) for include_directory in parsed_includes]
            if isinstance(parsed_includes, list)
            else []
        )
    except (ValueError, TypeError):
        include_dirs = []

    command = build_command(
        compiler,
        source_file,
        cpp_std=cpp_std,
        mode=mode,
        include_dirs=include_dirs,
    )
    if not command:
        return

    try:
        result = run_command(
            command,
            capture_output=True,
            text=True,
            timeout=10,
            env=locale_env(),
        )
        if result.returncode != 0:
            first_err = next(
                (line.strip() for line in result.stderr.splitlines() if line.strip()),
                f"exit code {result.returncode}",
            )
            print(
                f"@@ARGO_ERR@@Vectorization diagnostics failed to compile: {first_err}"
            )
            return

        report = result.stderr

        issues = 0
        for line in report.splitlines():
            if any(
                keyword in line.lower()
                for keyword in ["missed", "not vectorized", "failed", "remark:"]
            ):
                clean_line = line.strip()
                if source_file in clean_line:
                    clean_line = clean_line.split(source_file)[-1].strip(" :")
                print(f"@@ARGO_INFO@@{clean_line}")
                issues += 1
                if issues >= 10:
                    print("@@ARGO_INFO@@... (diagnostic report truncated)")
                    break
        if issues == 0:
            print(
                "@@ARGO_STAT@@Vectorization Blocks@@Passed (Clean SIMD auto-vectorization)"
            )
    except (OSError, subprocess.TimeoutExpired) as error:
        print(f"@@ARGO_ERR@@Failed to run vectorization diagnostics: {error}")


def analyze_size(binary):
    """report executable section sizes and their structured measurements."""
    if not check_tool("size"):
        return

    print("@@ARGO_SECTION@@Binary Memory Footprint")
    command = ["size", binary]
    result = run_tool(command, timeout=5)
    if not result or result.returncode != 0:
        return

    lines = result.stdout.splitlines()
    if len(lines) >= 2:
        headers = lines[0].split()
        values = lines[1].split()
        stats = dict(zip(headers, values, strict=False))

        if "text" in stats:
            text_bytes = int(stats["text"])
            print(
                f"@@ARGO_STAT@@Code (.text) segment@@{text_bytes:,} bytes (Instructions)"
            )
            print(f"@@ARGO_METRIC@@text_bytes@@{text_bytes}")
        if "data" in stats:
            data_bytes = int(stats["data"])
            print(
                f"@@ARGO_STAT@@Data (.data) segment@@{data_bytes:,} bytes (Initialized globals)"
            )
            print(f"@@ARGO_METRIC@@data_bytes@@{data_bytes}")
        if "bss" in stats:
            bss_bytes = int(stats["bss"])
            bss_mb = bss_bytes / (1024 * 1024)
            print(
                f"@@ARGO_STAT@@BSS (.bss) segment@@{bss_bytes:,} bytes ({bss_mb:.2f} MB globals)"
            )
            print(f"@@ARGO_METRIC@@bss_bytes@@{bss_bytes}")
