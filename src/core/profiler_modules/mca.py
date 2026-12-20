# author: Walter Linhares
# created: 2026-12-19
# modified: 2026-12-19
"""static microarchitecture analysis and region parsing."""

import os
import re

from .common import check_tool, run_tool


def sanitize_segment(name):
    """normalize a label into a lowercase metric-key segment."""
    return re.sub(r"[^a-zA-Z0-9]+", "_", name).strip("_").lower()


def parse_mca(stdout):
    """parse output into named regions and their numeric measurements."""
    header_pattern = re.compile(r"^\[\d+\]\s+Code Region(?:\s*-\s*(.+))?$")
    metric_keys = ("Total Cycles", "Total uOps", "IPC", "Block RThroughput")

    regions = []
    current_name = None
    current_metrics = None

    for line in stdout.splitlines():
        stripped = line.strip()
        if not stripped:
            continue

        header_match = header_pattern.match(stripped)
        if header_match:
            if current_metrics is not None:
                regions.append((current_name, current_metrics))
            raw_name = header_match.group(1)
            cleaned_name = raw_name.strip() if raw_name else ""
            current_name = cleaned_name if cleaned_name else None
            current_metrics = {}
            continue

        for key in metric_keys:
            prefix = f"{key}:"
            if stripped.startswith(prefix):
                raw_value = stripped.split(":", 1)[1].strip().replace(",", "")
                try:
                    metric_value = float(raw_value)
                except ValueError:
                    break
                if current_metrics is None:
                    current_name = None
                    current_metrics = {}
                current_metrics[key] = metric_value
                break

    if current_metrics is not None:
        regions.append((current_name, current_metrics))

    return regions


def format_stat(key, value):
    """format a numeric measurement for display."""
    if key in ("Total Cycles", "Total uOps") and value.is_integer():
        return str(int(value))
    return f"{value}"


def emit_regions(prefix, metrics):
    """emit available measurements with a region-specific key prefix."""
    metric_map = (
        ("Total Cycles", "cycles"),
        ("IPC", "ipc"),
        ("Block RThroughput", "rthroughput"),
    )
    for metric_name, suffix in metric_map:
        if metric_name in metrics:
            print(f"@@ARGO_METRIC@@{prefix}_{suffix}@@{metrics[metric_name]}")


def run_mca(asm_file):
    """run static microarchitecture analysis and emit region measurements."""
    if not check_tool("llvm-mca"):
        print("@@ARGO_ERR@@'llvm-mca' is not installed or not in PATH.")
        return

    if not asm_file or not os.path.exists(asm_file):
        print("@@ARGO_ERR@@No valid assembly file found for llvm-mca.")
        return

    print("@@ARGO_SECTION@@Static Microarchitectural Analysis (llvm-mca)")

    command = ["llvm-mca", asm_file]
    result = run_tool(command, timeout=10)
    if not result:
        return

    if result.returncode != 0:
        print(
            f"@@ARGO_ERR@@llvm-mca failed (exit code {result.returncode}): {result.stderr.strip()}"
        )
        return

    regions = parse_mca(result.stdout)
    stat_keys = ("Total Cycles", "Total uOps", "IPC", "Block RThroughput")

    for region_index, (region_name, metrics) in enumerate(regions):
        label_prefix = f"[{region_name}] " if region_name else ""
        for key in stat_keys:
            if key in metrics:
                formatted = format_stat(key, metrics[key])
                print(f"@@ARGO_STAT@@{label_prefix}{key}@@{formatted}")

        if region_index == 0:
            emit_regions("mca", metrics)
        if region_name:
            segment = sanitize_segment(region_name) or f"region_{region_index}"
            emit_regions(f"mca_{segment}", metrics)
