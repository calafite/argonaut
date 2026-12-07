import json
import os
import re
import shutil
import subprocess
import sys
import tempfile


def c_locale_env():
    """Return a copy of the process environment with LC_ALL forced to C."""
    env = os.environ.copy()
    env["LC_ALL"] = "C"
    return env


def check_tool(name):
    """Return True if an executable named ``name`` is available in PATH."""
    return shutil.which(name) is not None


def run_tool(cmd, stdin_file=None, timeout=10):
    """Execute ``cmd`` under LC_ALL=C with optional stdin redirection and timeout."""
    input_fd = open(stdin_file, "r") if stdin_file else None
    try:
        res = subprocess.run(
            cmd,
            stdin=input_fd,
            capture_output=True,
            text=True,
            timeout=timeout,
            env=c_locale_env(),
        )
        return res
    except subprocess.TimeoutExpired:
        print("@@ARGO_ERR@@Profiler execution timed out (limit: 10s).")
        return None
    except Exception as e:
        print(f"@@ARGO_ERR@@Failed to execute {' '.join(cmd[:2])}: {e}")
        return None
    finally:
        if input_fd:
            input_fd.close()


def get_input_files(input_path):
    """Resolve ``input_path`` to a sorted list of test input files or a single file path."""
    if not input_path:
        return []
    if os.path.isdir(input_path):
        files = []
        for f in os.listdir(input_path):
            if f.startswith("in_") and f.endswith(".txt"):
                files.append(os.path.join(input_path, f))
        files.sort(
            key=lambda x: [int(c) if c.isdigit() else c for c in re.split(r"(\d+)", x)]
        )
        return files
    elif os.path.exists(input_path):
        return [input_path]
    return []


def parse_perf_stat_lines(lines):
    """Parse ``perf stat -x;`` output lines into a mapping of event names to integer counts."""
    parsed = {}
    for line in lines:
        if line.startswith("#"):
            continue
        parts = line.split(";")
        if len(parts) < 3:
            continue
        val = parts[0].strip()
        clean_event = parts[2].strip().split(":")[0]
        if (
            not val
            or not clean_event
            or "not supported" in val.lower()
            or "<not counted>" in val.lower()
        ):
            continue
        try:
            numeric_val = int(float(val.replace(",", "")))
            parsed[clean_event] = parsed.get(clean_event, 0) + numeric_val
        except (ValueError, OverflowError):
            pass
    return parsed


def run_perf(binary, input_files):
    """Collect and emit cumulative hardware performance counters and structured metrics via ``perf stat``."""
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
    files_to_run = input_files if input_files else [None]

    for inp in files_to_run:
        cmd = ["perf", "stat", "-x;", "-e", ",".join(events), binary]
        res = run_tool(cmd, inp, timeout=10)
        if not res:
            continue

        if res.returncode != 0:
            if (
                "Permission denied" in res.stderr
                or "Access to performance monitoring" in res.stderr
            ):
                print(
                    "@@ARGO_ERR@@Permission denied for perf counters. Run with sudo or set kernel.perf_event_paranoid=-1."
                )
                return
            else:
                print(
                    f"@@ARGO_ERR@@perf failed on {inp} (exit code {res.returncode}): {res.stderr.strip()}"
                )
                continue

        for event, numeric_val in parse_perf_stat_lines(res.stderr.splitlines()).items():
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


def run_perf_sampling(binary, input_files):
    """Sample CPU hotspots via ``perf record`` and report top functions and instructions."""
    if not check_tool("perf"):
        return

    print("@@ARGO_SECTION@@Instruction-Level CPU Hotspots (perf sampling)")

    with tempfile.NamedTemporaryFile(suffix=".data", delete=False) as tmp_data:
        perf_data_path = tmp_data.name

    try:
        files_to_run = input_files if input_files else [None]
        first = True

        for inp in files_to_run:
            if first:
                record_cmd = [
                    "perf",
                    "record",
                    "-q",
                    "-e",
                    "cycles:u",
                    "-o",
                    perf_data_path,
                    "--",
                    binary,
                ]
            else:
                record_cmd = [
                    "perf",
                    "record",
                    "-q",
                    "-e",
                    "cycles:u",
                    "-o",
                    perf_data_path,
                    "--append",
                    "--",
                    binary,
                ]

            res = run_tool(record_cmd, inp, timeout=12)
            if not res or res.returncode != 0:
                if first:
                    record_cmd = [
                        "perf",
                        "record",
                        "-q",
                        "-e",
                        "cycles",
                        "-o",
                        perf_data_path,
                        "--",
                        binary,
                    ]
                else:
                    record_cmd = [
                        "perf",
                        "record",
                        "-q",
                        "-e",
                        "cycles",
                        "-o",
                        perf_data_path,
                        "--append",
                        "--",
                        binary,
                    ]
                res = run_tool(record_cmd, inp, timeout=12)

            if res and res.returncode == 0:
                first = False

        if first:
            print(
                "@@ARGO_ERR@@perf record failed. Hotspot sampling is restricted on this environment."
            )
            return

        report_cmd = [
            "perf",
            "report",
            "-i",
            perf_data_path,
            "--stdio",
            "--no-children",
            "-n",
        ]
        report_res = subprocess.run(
            report_cmd,
            capture_output=True,
            text=True,
            timeout=5,
            env=c_locale_env(),
        )

        if report_res.returncode == 0:
            print("@@ARGO_INFO@@Top Function Hotspots:")
            printed_symbols = 0
            for line in report_res.stdout.splitlines():
                if line.strip().startswith("#"):
                    continue
                collapsed = re.sub(r"\s+", " ", line.strip())
                parts = collapsed.split()
                if parts and "%" in parts[0]:
                    try:
                        pct = float(parts[0].replace("%", ""))
                        if pct > 0.5:
                            print(f"@@ARGO_INFO@@  {collapsed}")
                            printed_symbols += 1
                            if printed_symbols >= 5:
                                break
                    except ValueError:
                        pass
            if printed_symbols == 0:
                print("@@ARGO_INFO@@  No distinct function hotspots captured.")

        annotate_cmd = [
            "perf",
            "annotate",
            "-i",
            perf_data_path,
            "--stdio",
            "--no-source",
        ]
        annotate_res = subprocess.run(
            annotate_cmd,
            capture_output=True,
            text=True,
            timeout=5,
            env=c_locale_env(),
        )

        if annotate_res.returncode == 0:
            print("@@ARGO_INFO@@")
            print("@@ARGO_INFO@@Top Instruction-Level Assembly Hotspots:")

            hot_instructions = []
            for line in annotate_res.stdout.splitlines():
                parts = line.split(":")
                if len(parts) >= 3:
                    pct_str = parts[0].strip()
                    addr = parts[1].strip()
                    insn = ":".join(parts[2:]).strip()

                    try:
                        pct = float(pct_str)
                        if pct > 1.0:
                            hot_instructions.append((pct, addr, insn))
                    except ValueError:
                        pass

            hot_instructions.sort(key=lambda x: x[0], reverse=True)

            printed_insns = 0
            for pct, addr, insn in hot_instructions:
                clean_insn = re.sub(r"\s+", " ", insn)
                print(f"@@ARGO_INFO@@  {pct:5.2f}% at 0x{addr}: {clean_insn}")
                printed_insns += 1
                if printed_insns >= 5:
                    break
            if printed_insns == 0:
                print(
                    "@@ARGO_INFO@@  No single instruction exceeded the 1.0% threshold."
                )

    except Exception as e:
        print(f"@@ARGO_ERR@@Failed to run micro-sampling profile: {e}")
    finally:
        if os.path.exists(perf_data_path):
            try:
                os.remove(perf_data_path)
            except OSError:
                pass


def run_valgrind(binary, input_files):
    """Run Valgrind Cachegrind across ``input_files`` and emit cache miss summaries."""
    if not check_tool("valgrind"):
        print("@@ARGO_ERR@@'valgrind' is not installed or not in PATH.")
        return

    print("@@ARGO_SECTION@@Cache Locality Estimates (Cachegrind)")

    total_metrics = {}
    files_to_run = input_files if input_files else [None]

    for inp in files_to_run:
        with tempfile.NamedTemporaryFile() as tmp:
            cmd = [
                "valgrind",
                "--tool=cachegrind",
                f"--cachegrind-out-file={tmp.name}",
                binary,
            ]
            res = run_tool(cmd, inp, timeout=15)
            if not res or res.returncode != 0:
                continue

            for line in res.stderr.splitlines():
                clean = re.sub(r"==\d+==\s*", "", line).strip()
                collapsed = re.sub(r"\s+", " ", clean)

                if ":" in collapsed:
                    parts = collapsed.split(":", 1)
                    key = parts[0].strip()
                    val_str = parts[1].strip()

                    num_match = re.search(r"([\d,]+)", val_str)
                    if num_match:
                        try:
                            val = int(num_match.group(1).replace(",", ""))
                            total_metrics[key] = total_metrics.get(key, 0) + val
                        except ValueError:
                            pass

    if not total_metrics:
        print("@@ARGO_ERR@@No cache metrics captured.")
        return

    for key, val in total_metrics.items():
        if any(kw in key for kw in ["refs", "misses"]):
            print(f"@@ARGO_INFO@@{key} (cumulative): {val:,}")

    def get_metric(pattern):
        """Return the first aggregated Cachegrind metric matching ``pattern``, or 0."""
        for k, v in total_metrics.items():
            if re.search(pattern, k):
                return v
        return 0

    i_refs = get_metric(r"^I\s+refs")
    i1_misses = get_metric(r"^I1\s+misses")
    d_refs = get_metric(r"^D\s+refs")
    d1_misses = get_metric(r"^D1\s+misses")

    ll_refs = get_metric(r"^(LL|L2|L3)\s+refs")
    ll_misses = get_metric(r"^(LL|L2|L3)\s+misses")

    if i_refs > 0 and i1_misses > 0:
        rate = (i1_misses / i_refs) * 100
        print(f"@@ARGO_INFO@@I1 miss rate: {rate:.2f}%")
        print(f"@@ARGO_METRIC@@i1_miss_pct@@{rate:.6f}")
    if d_refs > 0 and d1_misses > 0:
        rate = (d1_misses / d_refs) * 100
        print(f"@@ARGO_INFO@@D1 miss rate: {rate:.2f}%")
        print(f"@@ARGO_METRIC@@d1_miss_pct@@{rate:.6f}")
    if ll_refs > 0 and ll_misses > 0:
        rate = (ll_misses / ll_refs) * 100
        print(f"@@ARGO_INFO@@Last-level miss rate: {rate:.2f}%")
        print(f"@@ARGO_METRIC@@ll_miss_pct@@{rate:.6f}")


def sanitize_metric_segment(name):
    """Normalize a region label into a lowercase alphanumeric-and-underscore metric key segment."""
    return re.sub(r"[^a-zA-Z0-9]+", "_", name).strip("_").lower()


def parse_mca_output(stdout):
    """Parse ``llvm-mca`` stdout into a list of ``(region_name, metrics_dict)`` tuples."""
    region_header_re = re.compile(r"^\[\d+\]\s+Code Region(?:\s*-\s*(.+))?$")
    metric_keys = ("Total Cycles", "Total uOps", "IPC", "Block RThroughput")

    regions = []
    current_name = None
    current_metrics = None

    for line in stdout.splitlines():
        stripped = line.strip()
        if not stripped:
            continue

        header_match = region_header_re.match(stripped)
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
                raw_val = stripped.split(":", 1)[1].strip().replace(",", "")
                try:
                    numeric_val = float(raw_val)
                except ValueError:
                    break
                if current_metrics is None:
                    current_name = None
                    current_metrics = {}
                current_metrics[key] = numeric_val
                break

    if current_metrics is not None:
        regions.append((current_name, current_metrics))

    return regions


def format_mca_stat_value(key, value):
    """Format a parsed ``llvm-mca`` numeric metric for human-readable stat output."""
    if key in ("Total Cycles", "Total uOps") and value.is_integer():
        return str(int(value))
    return f"{value}"


def emit_mca_region_metrics(prefix, metrics):
    """Emit structured ``@@ARGO_METRIC@@`` lines for a single ``llvm-mca`` region using ``prefix``."""
    metric_map = (
        ("Total Cycles", "cycles"),
        ("IPC", "ipc"),
        ("Block RThroughput", "rthroughput"),
    )
    for src_key, suffix in metric_map:
        if src_key in metrics:
            print(f"@@ARGO_METRIC@@{prefix}_{suffix}@@{metrics[src_key]}")


def run_mca(asm_file):
    """Run ``llvm-mca`` on ``asm_file`` and emit per-region throughput stats and structured metrics."""
    if not check_tool("llvm-mca"):
        print("@@ARGO_ERR@@'llvm-mca' is not installed or not in PATH.")
        return

    if not asm_file or not os.path.exists(asm_file):
        print("@@ARGO_ERR@@No valid assembly file found for llvm-mca.")
        return

    print("@@ARGO_SECTION@@Static Microarchitectural Analysis (llvm-mca)")

    cmd = ["llvm-mca", asm_file]
    res = run_tool(cmd, timeout=10)
    if not res:
        return

    if res.returncode != 0:
        print(
            f"@@ARGO_ERR@@llvm-mca failed (exit code {res.returncode}): {res.stderr.strip()}"
        )
        return

    regions = parse_mca_output(res.stdout)
    stat_keys = ("Total Cycles", "Total uOps", "IPC", "Block RThroughput")

    for idx, (region_name, metrics) in enumerate(regions):
        label_prefix = f"[{region_name}] " if region_name else ""
        for key in stat_keys:
            if key in metrics:
                formatted = format_mca_stat_value(key, metrics[key])
                print(f"@@ARGO_STAT@@{label_prefix}{key}@@{formatted}")

        if idx == 0:
            emit_mca_region_metrics("mca", metrics)
        if region_name:
            segment = sanitize_metric_segment(region_name) or f"region_{idx}"
            emit_mca_region_metrics(f"mca_{segment}", metrics)


def build_vectorization_command(
    compiler, source_file, cpp_std="20", mode="", include_dirs=None
):
    """Construct the compiler command for loop auto-vectorization diagnostics."""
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

    cmd = list(compiler_parts)
    cmd.append(f"-std=c++{cpp_std}")
    cmd.append("-DLOCAL")
    for inc_dir in include_dirs or []:
        cmd.extend(["-I", inc_dir])
    cmd.extend(opt_flags)

    if is_clang:
        cmd.append("-Rpass-missed=loop-vectorize")
    else:
        cmd.extend(["-ftree-vectorize", "-fopt-info-vec-missed"])

    cmd.extend(["-c", source_file, "-o", os.devnull])
    return cmd


def run_vectorization_report(compiler, source_file):
    """Compile ``source_file`` with vectorization remarks enabled and emit missed vectorization info."""
    if not compiler or not compiler.strip() or not source_file or not os.path.exists(source_file):
        return

    print("@@ARGO_SECTION@@Compiler Vectorization Diagnostics")

    cpp_std = os.environ.get("ARGO_CPP_STD", "20").strip() or "20"
    mode = os.environ.get("ARGO_BUILD_MODE", "").strip()
    raw_includes = os.environ.get("ARGO_INCLUDE_DIRS", "[]")
    try:
        parsed_includes = json.loads(raw_includes)
        include_dirs = (
            [str(d) for d in parsed_includes]
            if isinstance(parsed_includes, list)
            else []
        )
    except (ValueError, TypeError):
        include_dirs = []

    cmd = build_vectorization_command(
        compiler,
        source_file,
        cpp_std=cpp_std,
        mode=mode,
        include_dirs=include_dirs,
    )
    if not cmd:
        return

    try:
        res = subprocess.run(
            cmd,
            capture_output=True,
            text=True,
            timeout=10,
            env=c_locale_env(),
        )
        if res.returncode != 0:
            first_err = next(
                (line.strip() for line in res.stderr.splitlines() if line.strip()),
                f"exit code {res.returncode}",
            )
            print(
                f"@@ARGO_ERR@@Vectorization diagnostics failed to compile: {first_err}"
            )
            return

        report = res.stderr

        issues = 0
        for line in report.splitlines():
            if any(
                kw in line.lower()
                for kw in ["missed", "not vectorized", "failed", "remark:"]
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
    except Exception as e:
        print(f"@@ARGO_ERR@@Failed to run vectorization diagnostics: {e}")


def run_size_analysis(binary):
    """Inspect ELF section sizes via ``size`` and emit text, data, and bss footprints and metrics."""
    if not check_tool("size"):
        return

    print("@@ARGO_SECTION@@Binary Memory Footprint")
    cmd = ["size", binary]
    res = run_tool(cmd, timeout=5)
    if not res or res.returncode != 0:
        return

    lines = res.stdout.splitlines()
    if len(lines) >= 2:
        headers = lines[0].split()
        values = lines[1].split()
        stats = dict(zip(headers, values))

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


def main():
    """Entry point orchestrating perf, Cachegrind, llvm-mca, vectorization, and size checks."""
    if len(sys.argv) < 6:
        print("@@ARGO_ERR@@Insufficient arguments supplied to profiler script.")
        return

    binary = sys.argv[1]
    input_path = sys.argv[2] if sys.argv[2] != "none" else None
    asm_file = sys.argv[3] if sys.argv[3] != "none" else None
    source_file = sys.argv[4] if sys.argv[4] != "none" else None
    compiler = sys.argv[5] if sys.argv[5] != "none" else None

    input_files = get_input_files(input_path)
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
        run_perf_sampling(binary, input_files)
        run_valgrind(binary, input_files)
        run_mca(asm_file)
        run_vectorization_report(compiler, source_file)
        run_size_analysis(binary)
    finally:
        if interactive_temp and os.path.exists(interactive_temp):
            try:
                os.remove(interactive_temp)
            except OSError:
                pass


if __name__ == "__main__":
    main()
