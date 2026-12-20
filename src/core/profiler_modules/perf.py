# author: Walter Linhares
# created: 2026-12-19
# modified: 2026-12-19
"""performance counter, sampling, and cache profiling."""

import os
import re
import subprocess
import tempfile

from .common import check_tool, locale_env, run_command, run_tool


def parse_stats(lines):
    """parse performance counter lines into event totals."""
    parsed = {}
    for line in lines:
        if line.startswith("#"):
            continue
        parts = line.split(";")
        if len(parts) < 3:
            continue
        value_text = parts[0].strip()
        clean_event = parts[2].strip().split(":")[0]
        if (
            not value_text
            or not clean_event
            or "not supported" in value_text.lower()
            or "<not counted>" in value_text.lower()
        ):
            continue
        try:
            numeric_val = int(float(value_text.replace(",", "")))
            parsed[clean_event] = parsed.get(clean_event, 0) + numeric_val
        except (ValueError, OverflowError):
            continue
    return parsed


def run_perf(binary, input_files):
    """collect hardware counters and emit structured measurements."""
    if not check_tool("perf"):
        print("@@ARGO_ERR@@'perf' is not installed or not in PATH.")
        return

    events = [
        "cycles",
        "instructions",
        "cache-references",
        "cache-misses",
        "L1-dcache-loads",
        "L1-dcache-load-misses",
        "branches",
        "branch-misses",
    ]

    print("@@ARGO_SECTION@@Hardware Performance Counters (perf)")

    stats = {}
    run_files = input_files if input_files else [None]

    for input_path in run_files:
        command = ["perf", "stat", "-x;", "-e", ",".join(events), binary]
        result = run_tool(command, input_path, timeout=10)
        if not result:
            continue

        if result.returncode != 0:
            if (
                "Permission denied" in result.stderr
                or "Access to performance monitoring" in result.stderr
            ):
                print(
                    "@@ARGO_ERR@@Permission denied for perf counters. Run with sudo or set kernel.perf_event_paranoid=-1."
                )
                return
            else:
                print(
                    f"@@ARGO_ERR@@perf failed on {input_path} (exit code {result.returncode}): {result.stderr.strip()}"
                )
                continue

        for event, numeric_val in parse_stats(result.stderr.splitlines()).items():
            stats[event] = stats.get(event, 0) + numeric_val

    if not stats:
        print("@@ARGO_ERR@@No counter values collected.")
        return

    for event in events:
        if event in stats:
            print(f"@@ARGO_STAT@@{event} (cumulative)@@{stats[event]:,}")
            if event == "cycles":
                print(f"@@ARGO_METRIC@@cycles@@{stats['cycles']}")
            elif event == "instructions":
                print(f"@@ARGO_METRIC@@instructions@@{stats['instructions']}")

    if "cycles" in stats and "instructions" in stats and stats["cycles"] > 0:
        ipc = stats["instructions"] / stats["cycles"]
        print(f"@@ARGO_STAT@@Calculated IPC@@{ipc:.2f} (Target: >1.50)")
        print(f"@@ARGO_METRIC@@ipc@@{ipc:.6f}")
    if "branches" in stats and "branch-misses" in stats and stats["branches"] > 0:
        branch_rate = (stats["branch-misses"] / stats["branches"]) * 100
        print(
            f"@@ARGO_STAT@@Branch Mispredict Rate@@{branch_rate:.2f}% (Target: <3.00%)"
        )
        print(f"@@ARGO_METRIC@@branch_mispredict_pct@@{branch_rate:.6f}")
    if (
        "cache-references" in stats
        and "cache-misses" in stats
        and stats["cache-references"] > 0
    ):
        cache_rate = (stats["cache-misses"] / stats["cache-references"]) * 100
        print(f"@@ARGO_STAT@@LLC Cache Miss Rate@@{cache_rate:.2f}% (Target: <5.00%)")
        print(f"@@ARGO_METRIC@@llc_miss_pct@@{cache_rate:.6f}")
    if (
        "L1-dcache-loads" in stats
        and "L1-dcache-load-misses" in stats
        and stats["L1-dcache-loads"] > 0
    ):
        l1d_rate = (stats["L1-dcache-load-misses"] / stats["L1-dcache-loads"]) * 100
        print(f"@@ARGO_STAT@@L1D Cache Miss Rate@@{l1d_rate:.2f}% (Target: <5.00%)")
        print(f"@@ARGO_METRIC@@l1d_miss_pct@@{l1d_rate:.6f}")


def build_record(binary, data_path, append_input, precise_cycles):
    """build a record command for one input run.

    preserve the existing append and cycle-event choices. return an argv list
    without invoking a process.
    """
    event_name = "cycles:u" if precise_cycles else "cycles"
    command = ["perf", "record", "-q", "-e", event_name, "-o", data_path]
    if append_input:
        command.append("--append")
    command.extend(["--", binary])
    return command


def record_samples(binary, input_files, data_path):
    """record every input, falling back to non-user cycles when needed.

    keep append mode after the first successful recording. return whether at
    least one recording succeeded; process errors remain observable via the
    shared tool runner.
    """
    run_files = input_files if input_files else [None]
    first_input = True
    for input_path in run_files:
        command = build_record(binary, data_path, not first_input, True)
        result = run_tool(command, input_path, timeout=12)
        if not result or result.returncode != 0:
            fallback = build_record(binary, data_path, not first_input, False)
            result = run_tool(fallback, input_path, timeout=12)
        if result and result.returncode == 0:
            first_input = False
    return not first_input


def parse_report(report_text):
    """normalize at most five report rows above the sampling threshold.

    ignore comments, malformed percentages, and values at or below 0.5 percent.
    preserve report order so marker output remains stable.
    """
    hotspots = []
    for report_line in report_text.splitlines():
        if report_line.strip().startswith("#"):
            continue
        normalized_line = re.sub(r"\s+", " ", report_line.strip())
        fields = normalized_line.split()
        if not fields or "%" not in fields[0]:
            continue
        try:
            percentage = float(fields[0].replace("%", ""))
        except ValueError:
            continue
        if percentage > 0.5:
            hotspots.append(normalized_line)
            if len(hotspots) >= 5:
                break
    return hotspots


def annotation_key(instruction):
    """return a descending sort key while preserving ties in source order."""
    return -instruction[0]


def parse_annotation(annotation_text):
    """parse and rank up to five instructions above one percent.

    ignore malformed rows and retain source order for equal percentages.
    return tuples containing percentage, address, and instruction text.
    """
    instructions = []
    for annotation_line in annotation_text.splitlines():
        fields = annotation_line.split(":")
        if len(fields) < 3:
            continue
        percentage_text = fields[0].strip()
        address = fields[1].strip()
        instruction_text = ":".join(fields[2:]).strip()
        try:
            percentage = float(percentage_text)
        except ValueError:
            continue
        if percentage > 1.0:
            instructions.append((percentage, address, instruction_text))
    instructions.sort(key=annotation_key)
    return instructions[:5]


def run_report(data_path):
    """run perf report and emit its stable function-hotspot markers.

    emit no report markers when perf exits unsuccessfully, matching the prior
    sampling protocol. Parsing and output formatting remain separate stages.
    """
    command = [
        "perf",
        "report",
        "-i",
        data_path,
        "--stdio",
        "--no-children",
        "-n",
    ]
    result = run_command(
        command,
        capture_output=True,
        text=True,
        timeout=5,
        env=locale_env(),
    )
    if result.returncode != 0:
        return
    print("@@ARGO_INFO@@Top Function Hotspots:")
    hotspots = parse_report(result.stdout)
    if hotspots:
        for hotspot in hotspots:
            print(f"@@ARGO_INFO@@  {hotspot}")
    else:
        print("@@ARGO_INFO@@  No distinct function hotspots captured.")


def run_annotation(data_path):
    """run perf annotate and emit ranked instruction markers.

    print the same heading before rows, including when no instruction exceeds
    the threshold. A failed command emits no annotation markers.
    """
    command = ["perf", "annotate", "-i", data_path, "--stdio", "--no-source"]
    result = run_command(
        command,
        capture_output=True,
        text=True,
        timeout=5,
        env=locale_env(),
    )
    if result.returncode != 0:
        return
    print("@@ARGO_INFO@@")
    print("@@ARGO_INFO@@Top Instruction-Level Assembly Hotspots:")
    instructions = parse_annotation(result.stdout)
    for percentage, address, instruction_text in instructions:
        normalized_instruction = re.sub(r"\s+", " ", instruction_text)
        print(
            f"@@ARGO_INFO@@  {percentage:5.2f}% at 0x{address}: "
            f"{normalized_instruction}"
        )
    if not instructions:
        print("@@ARGO_INFO@@  No single instruction exceeded the 1.0% threshold.")


def remove_data(data_path):
    """remove a temporary perf file and report cleanup failures."""
    if os.path.exists(data_path):
        try:
            os.remove(data_path)
        except OSError as error:
            print(f"@@ARGO_ERR@@Failed to remove temporary profiler file: {error}")


def sample_perf(binary, input_files):
    """coordinate sampling, reports, annotation, and durable cleanup.

    retain the public facade entry point and marker sequence. temporary data is
    removed on success, recording failure, and handled process exceptions.
    """
    if not check_tool("perf"):
        return

    print("@@ARGO_SECTION@@Instruction-Level CPU Hotspots (perf sampling)")
    with tempfile.NamedTemporaryFile(suffix=".data", delete=False) as temp_data:
        data_path = temp_data.name

    try:
        if not record_samples(binary, input_files, data_path):
            print(
                "@@ARGO_ERR@@perf record failed. Hotspot sampling is restricted on this environment."
            )
            return
        run_report(data_path)
        run_annotation(data_path)
    except (OSError, subprocess.TimeoutExpired, ValueError) as error:
        print(f"@@ARGO_ERR@@Failed to run micro-sampling profile: {error}")
    finally:
        remove_data(data_path)


def run_valgrind(binary, input_files):
    """collect cache metrics from each input fixture."""
    if not check_tool("valgrind"):
        print("@@ARGO_ERR@@'valgrind' is not installed or not in PATH.")
        return

    print("@@ARGO_SECTION@@Cache Locality Estimates (Cachegrind)")
    total_metrics = {}
    run_files = input_files if input_files else [None]

    for input_path in run_files:
        with tempfile.NamedTemporaryFile() as temp_data:
            command = [
                "valgrind",
                "--tool=cachegrind",
                f"--cachegrind-out-file={temp_data.name}",
                binary,
            ]
            result = run_tool(command, input_path, timeout=15)
            if not result or result.returncode != 0:
                continue

            for output_line in result.stderr.splitlines():
                cleaned_line = re.sub(r"==\d+==\s*", "", output_line).strip()
                collapsed_line = re.sub(r"\s+", " ", cleaned_line)
                if ":" not in collapsed_line:
                    continue
                metric_key, metric_text = collapsed_line.split(":", 1)
                number_match = re.search(r"([\d,]+)", metric_text)
                if not number_match:
                    continue
                try:
                    metric_value = int(number_match.group(1).replace(",", ""))
                except ValueError:
                    continue
                metric_key = metric_key.strip()
                total_metrics[metric_key] = (
                    total_metrics.get(metric_key, 0) + metric_value
                )

    if not total_metrics:
        print("@@ARGO_ERR@@No cache metrics captured.")
        return

    for metric_key, metric_value in total_metrics.items():
        if any(keyword in metric_key for keyword in ["refs", "misses"]):
            print(f"@@ARGO_INFO@@{metric_key} (cumulative): {metric_value:,}")

    def get_metric(pattern):
        """find an aggregated cache metric by its regular expression."""
        for metric_key, metric_value in total_metrics.items():
            if re.search(pattern, metric_key):
                return metric_value
        return 0

    instruction_references = get_metric(r"^I\s+refs")
    instruction_misses = get_metric(r"^I1\s+misses")
    data_references = get_metric(r"^D\s+refs")
    data_misses = get_metric(r"^D1\s+misses")
    shared_references = get_metric(r"^(LL|L2|L3)\s+refs")
    shared_misses = get_metric(r"^(LL|L2|L3)\s+misses")

    if instruction_references > 0 and instruction_misses > 0:
        instruction_rate = instruction_misses / instruction_references * 100
        print(f"@@ARGO_INFO@@I1 miss rate: {instruction_rate:.2f}%")
        print(f"@@ARGO_METRIC@@i1_miss_pct@@{instruction_rate:.6f}")
    if data_references > 0 and data_misses > 0:
        data_rate = data_misses / data_references * 100
        print(f"@@ARGO_INFO@@D1 miss rate: {data_rate:.2f}%")
        print(f"@@ARGO_METRIC@@d1_miss_pct@@{data_rate:.6f}")
    if shared_references > 0 and shared_misses > 0:
        shared_rate = shared_misses / shared_references * 100
        print(f"@@ARGO_INFO@@Last-level miss rate: {shared_rate:.2f}%")
        print(f"@@ARGO_METRIC@@ll_miss_pct@@{shared_rate:.6f}")
