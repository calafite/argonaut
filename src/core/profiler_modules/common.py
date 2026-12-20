# author: Walter Linhares
# created: 2026-12-19
# modified: 2026-12-19
"""shared process and input helpers for profiler modules."""

import os
import re
import shutil
import subprocess


def locale_env():
    """copy the process environment and set the C locale."""
    environment = os.environ.copy()
    environment["LC_ALL"] = "C"
    return environment


def check_tool(tool_name):
    """check whether an executable is available on the search path."""
    return shutil.which(tool_name) is not None


def run_tool(command, stdin_file=None, timeout=10):
    """run a child command with captured output and a bounded timeout."""
    options = {
        "capture_output": True,
        "text": True,
        "timeout": timeout,
        "env": locale_env(),
    }
    try:
        if stdin_file:
            with open(stdin_file, encoding="utf-8") as input_file:
                return run_command(command, stdin=input_file, **options)
        return run_command(command, **options)
    except subprocess.TimeoutExpired:
        print(f"@@ARGO_ERR@@Profiler execution timed out (limit: {timeout}s).")
        return None
    except OSError as error:
        print(f"@@ARGO_ERR@@Failed to execute {' '.join(command[:2])}: {error}")
        return None


def run_command(command, **options):
    """run a trusted argument vector with a resolved executable and no shell.

    the executable is resolved before launch, and arguments remain separate values. callers must supply trusted commands and arguments; this helper is not a boundary for untrusted process requests.
    """
    if not command:
        raise ValueError("command cannot be empty")
    executable = shutil.which(command[0])
    if executable is None:
        raise FileNotFoundError(f"executable was not found: {command[0]}")
    return subprocess.run(  # noqa: S603, RUF100
        [executable, *command[1:]], check=False, shell=False, **options
    )


def input_key(path):
    """sort input paths by their numeric filename segments."""
    return [
        int(character) if character.isdigit() else character
        for character in re.split(r"(\d+)", path)
    ]


def list_inputs(input_path):
    """find input files in a directory or return one existing input file."""
    if not input_path:
        return []
    if os.path.isdir(input_path):
        file_paths = []
        for filename in os.listdir(input_path):
            if filename.startswith("in_") and filename.endswith(".txt"):
                file_paths.append(os.path.join(input_path, filename))
        file_paths.sort(key=input_key)
        return file_paths
    elif os.path.exists(input_path):
        return [input_path]
    return []
