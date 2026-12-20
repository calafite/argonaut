# author: Walter Linhares
# created: 2026-12-19
# modified: 2026-12-19
"""check source headers, mod.rs indexes and staged files without modifying them."""

import argparse
import datetime
import pathlib
import re
import shutil
import subprocess
import sys

HEADER_FIELDS = (
    "author: Walter Linhares",
    "created: ",
    "modified: ",
)
HEADER_PREFIXES = {
    ".py": ("# ", "", ""),
    ".rs": ("// ", "", ""),
    ".go": (" * ", "/*", " */"),
    ".c": (" * ", "/*", " */"),
    ".h": (" * ", "/*", " */"),
    ".cc": (" * ", "/*", " */"),
    ".cpp": (" * ", "/*", " */"),
    ".hpp": (" * ", "/*", " */"),
    ".ts": (" * ", "/*", " */"),
    ".tsx": (" * ", "/*", " */"),
    ".js": (" * ", "/*", " */"),
    ".jsx": (" * ", "/*", " */"),
    ".toml": ("# ", "", ""),
    ".yml": ("# ", "", ""),
    ".yaml": ("# ", "", ""),
    ".sh": ("# ", "", ""),
    ".bash": ("# ", "", ""),
    ".dockerfile": ("# ", "", ""),
    ".clang-format": ("# ", "", ""),
}
VISIBILITY = r"(?:pub(?:\s*\([^)]*\))?\s+)?"
MODULE_DECLARATION = re.compile(rf"{VISIBILITY}mod\s+[A-Za-z_][A-Za-z0-9_]*")
USE_DECLARATION = re.compile(rf"{VISIBILITY}use\s+[A-Za-z0-9_\s:{{}},*]+")


def parse_args(arguments):
    """parse changed-path or staged-index validation options."""
    parser = argparse.ArgumentParser(description=__doc__)
    selection = parser.add_mutually_exclusive_group(required=True)
    selection.add_argument("--paths", nargs="+", help="source paths to validate")
    selection.add_argument(
        "--staged", action="store_true", help="validate staged source contents"
    )
    return parser.parse_args(arguments)


def is_source(path):
    """return whether a path is a hand-authored source or build definition."""
    source_path = pathlib.PurePosixPath(path)
    suffix = source_path.suffix.lower()
    return (
        suffix in HEADER_PREFIXES
        or source_path.name == "pre-commit"
        or source_path.name.lower() == "dockerfile"
    )


def valid_date(value):
    """accept only real ISO calendar dates, independent of the runner clock."""
    try:
        datetime.date.fromisoformat(value)
    except ValueError:
        return False
    return len(value) == 10 and value[4] == "-" and value[7] == "-"


def header_error(path, content):
    """return a diagnostic when the required header layout is invalid."""
    source_path = pathlib.PurePosixPath(path)
    suffix = source_path.suffix.lower()
    if source_path.name == "pre-commit":
        suffix = ".sh"
    elif source_path.name.lower() == "dockerfile":
        suffix = ".dockerfile"
    rule = HEADER_PREFIXES.get(suffix)
    if rule is None:
        return None
    prefix, opening, closing = rule
    lines = content.decode("utf-8", errors="replace").splitlines()
    offset = (
        1 if suffix in {".sh", ".py"} and lines and lines[0].startswith("#!") else 0
    )
    expected = ([opening] if opening else []) + [
        prefix + field for field in HEADER_FIELDS
    ]
    if closing:
        expected.append(closing)
    actual = lines[offset : offset + len(expected)]
    if len(actual) != len(expected):
        return f"{path}: missing or malformed header"
    if opening and actual[0] != opening:
        return f"{path}: missing or malformed header"
    if closing and actual[-1] != closing:
        return f"{path}: missing or malformed header"
    date_index = 1 if opening else 0
    author_line = actual[date_index]
    created_line = actual[date_index + 1]
    modified_line = actual[date_index + 2]
    if author_line != prefix + HEADER_FIELDS[0]:
        return f"{path}: missing or malformed header"
    if not created_line.startswith(prefix + HEADER_FIELDS[1]):
        return f"{path}: missing or malformed header"
    if not modified_line.startswith(prefix + HEADER_FIELDS[2]):
        return f"{path}: missing or malformed header"
    created = created_line[len(prefix + HEADER_FIELDS[1]) :]
    modified = modified_line[len(prefix + HEADER_FIELDS[2]) :]
    if not valid_date(created) or not valid_date(modified):
        return f"{path}: header dates must be valid ISO dates"
    if modified < created:
        return f"{path}: modified date precedes created date"
    return None


def mask_comments(text):
    """blank out comments while keeping strings, newlines and offsets intact.

    block comments nest as in rust. an unterminated comment or string runs to the
    end of the text, which the caller then reports as a non-index statement.
    """
    masked = []
    position = 0
    depth = 0
    in_string = False
    while position < len(text):
        pair = text[position : position + 2]
        character = text[position]
        if depth:
            if pair == "/*":
                depth += 1
            elif pair == "*/":
                depth -= 1
            masked.append(character if character == "\n" else " ")
            if pair in {"/*", "*/"}:
                masked.append(" ")
                position += 1
        elif in_string:
            masked.append(character)
            if character == "\\" and position + 1 < len(text):
                masked.append(text[position + 1])
                position += 1
            elif character == '"':
                in_string = False
        elif pair == "//":
            end = text.find("\n", position)
            end = len(text) if end == -1 else end
            masked.append(" " * (end - position))
            position = end - 1
        elif pair == "/*":
            depth = 1
            masked.append("  ")
            position += 1
        else:
            masked.append(character)
            in_string = character == '"'
        position += 1
    return "".join(masked)


def skip_attribute(text, position):
    """return the offset after the attribute that starts at the given offset.

    returns None when the text at that offset is not a complete attribute. brackets
    inside string literals do not count towards nesting.
    """
    opening = text.find("[", position)
    prefix = text[position:opening].strip() if opening != -1 else ""
    if prefix not in {"#", "#!"}:
        return None
    depth = 0
    in_string = False
    index = opening
    while index < len(text):
        character = text[index]
        if in_string:
            index += 2 if character == "\\" else 1
            in_string = in_string and character != '"'
            continue
        in_string = character == '"'
        depth += character == "["
        depth -= character == "]"
        index += 1
        if depth == 0 and not in_string:
            return index
    return None


def find_terminator(text, position):
    """return the offset of the next semicolon outside strings, or -1 if none."""
    in_string = False
    index = position
    while index < len(text):
        character = text[index]
        if in_string and character == "\\":
            index += 2
            continue
        if character == '"':
            in_string = not in_string
        elif character == ";" and not in_string:
            return index
        index += 1
    return -1


def index_error(path, content):
    """return a diagnostic when a mod.rs holds more than a module index.

    a module index may contain only comments, attributes, out-of-line module
    declarations and use declarations. the first other statement is reported with
    its one-based line number.
    """
    text = mask_comments(content.decode("utf-8", errors="replace"))
    position = 0
    while True:
        remainder = text[position:]
        position += len(remainder) - len(remainder.lstrip())
        if position >= len(text):
            return None
        skipped = skip_attribute(text, position) if text[position] == "#" else None
        if skipped is not None:
            position = skipped
            continue
        end = find_terminator(text, position)
        statement = text[position:end] if end != -1 else text[position:]
        allowed = MODULE_DECLARATION.fullmatch(
            statement.strip()
        ) or USE_DECLARATION.fullmatch(statement.strip())
        if end == -1 or not allowed:
            line = text.count("\n", 0, position) + 1
            found = statement.strip().splitlines()[0][:40]
            return f"{path}:{line}: mod.rs must be an index (found: {found})"
        position = end + 1


def git_output(arguments, input_bytes=None):
    """run git without a shell and return stdout or a clear failure."""
    git_binary = shutil.which("git")
    if git_binary is None:
        raise RuntimeError("git executable was not found")
    result = subprocess.run(  # noqa: S603
        [git_binary, *arguments],
        input=input_bytes,
        capture_output=True,
        check=False,
    )
    if result.returncode != 0:
        message = result.stderr.decode("utf-8", errors="replace").strip()
        raise RuntimeError(message or "git command failed")
    return result.stdout


def staged_files():
    """read changed paths and exact contents from the git index."""
    changed = git_output(
        ["diff", "--cached", "--name-only", "--diff-filter=ACMR", "-z"]
    )
    paths = [path.decode("utf-8") for path in changed.split(b"\0") if path]
    staged = []
    for path in paths:
        if is_source(path):
            content = git_output(["show", f":{path}"])
            staged.append((path, content))
    return staged


def working_files(paths):
    """read explicitly selected source paths from the worktree."""
    selected = []
    for path in paths:
        if is_source(path):
            selected.append((path, pathlib.Path(path).read_bytes()))
    return selected


def file_errors(path, content):
    """return every diagnostic for one file, header first and index second."""
    errors = [header_error(path, content)]
    if pathlib.PurePosixPath(path).name == "mod.rs":
        errors.append(index_error(path, content))
    return [error for error in errors if error]


def run(arguments=None):
    """validate selected headers and return a process status without side effects."""
    options = parse_args(sys.argv[1:] if arguments is None else arguments)
    try:
        selected = staged_files() if options.staged else working_files(options.paths)
    except (OSError, RuntimeError, UnicodeDecodeError) as error:
        print(f"standards check: {error}", file=sys.stderr)
        return 2
    failures = [
        error for path, content in selected for error in file_errors(path, content)
    ]
    if failures:
        print("\n".join(failures), file=sys.stderr)
        return 1
    print(f"standards check: {len(selected)} source header(s) valid")
    return 0


def main():
    """run the command-line check and return its exit status."""
    return run()


if __name__ == "__main__":
    raise SystemExit(main())
