# author: Walter Linhares
# created: 2026-06-23
# modified: 2026-12-19
"""emit structured crash frames from the active GDB session."""

import os
import shlex

import gdb


def read_source(sal):
    """return the first frame's source line and diagnose unavailable source text."""
    if not sal or not sal.symtab or sal.line <= 0:
        return ""
    try:
        with open(sal.symtab.fullname(), encoding="utf-8") as source_file:
            for line_number, source_line in enumerate(source_file, start=1):
                if line_number == sal.line:
                    return source_line.strip()
    except (OSError, UnicodeError, gdb.error) as error:
        print(f"@@ARGO_ERR@@Trace source line unavailable: {error}")
    return ""


def emit_frames(frame, limit):
    """emit available frames up to the limit and report GDB traversal failures."""
    count = 0
    first = True
    while frame and count < limit:
        try:
            name = frame.name() or "??"
            sal = frame.find_sal()
            code = read_source(sal) if first else ""
            if sal and sal.symtab:
                filename = sal.symtab.filename
                line = sal.line
            else:
                filename = "??"
                line = 0
            print(f"@@ARGO_FRAME@@{name}@@{filename}@@{line}@@{code}")
            frame = frame.older()
        except gdb.error as error:
            print(f"@@ARGO_ERR@@Trace frame collection failed: {error}")
            return
        first = False
        count += 1


def main():
    """run the target and emit its termination reason and available stack frames."""
    input_redirect = os.environ.get("ARGO_INPUT_REDIRECT", "/dev/null")
    bt_limit = int(os.environ.get("ARGO_BT_LIMIT", "15"))
    gdb.execute("set pagination off")
    gdb.execute("set print address off")
    try:
        gdb.execute(f"run < {shlex.quote(input_redirect)} > /dev/null 2>&1")
    except gdb.error as error:
        print(f"@@ARGO_REASON@@{error}")
    try:
        emit_frames(gdb.newest_frame(), bt_limit)
    except gdb.error as error:
        print(f"@@ARGO_ERR@@Trace frame collection failed: {error}")


main()
