# Contributing

This guide describes the local build, validation, and style checks used for Argonaut changes. The CI workflow in `.github/workflows/ci.yml` is the authoritative command list.

## Prerequisites

Install the Rust stable toolchain with `rustfmt` and `clippy`, Python 3.13 or newer, and Ruff 0.16.4. The Rust build also needs `libseccomp-dev` and `pkg-config`. Integration tests use `g++` and `clang-format`.

## Project style

- Group stateless operations by domain and pass multi-field options through named option or builder types.
- Resolve cache, binary, metadata, and test paths through `ProjectLayout`; use the shared RAII temporary-file and process helpers rather than reimplementing cleanup or timeout handling.
- Prefer clear `snake_case` names with at most two words when practical. Avoid clipped names, keep constants in `SCREAMING_SNAKE_CASE`, and use explicit error context.
- Keep functions focused, use guard clauses, and avoid chained `if let` expressions. Document every Rust item with Rustdoc and every Python module and function with a docstring.
- Keep Rust `mod.rs` files as module indexes: headers, module docs, out-of-line module declarations, and re-exports only. Put types, constants, traits, implementations, functions, and tests in named source files. Preserve public paths with re-exports. `scripts/check_standards.py` rejects a `mod.rs` that contains anything else.

## Validate a change

Run these from the repository root before requesting review:

```sh
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --document-private-items
cargo test --locked
python3 -m unittest discover -s tests/tooling -p 'test_*.py' -v
python3 -m unittest discover -s tests -p 'test_*.py' -v
```

Discover Python files from the Git index rather than maintaining a list that can go stale:

```bash
mapfile -d '' python_files < <(git ls-files -z -- '*.py')
python3 -m py_compile "${python_files[@]}"
ruff check --select E4,E7,E9,F,I,UP,B,BLE,S603,S607,S110,SIM105,SIM115,PLW1510 --target-version py313 "${python_files[@]}"
ruff format --check "${python_files[@]}"
```

The Ruff selection includes syntax and name errors, import ordering, modernization, common correctness checks, broad-exception checks (`BLE`), and subprocess audits (`S603`, `S607`). The standards checker uses an explicit, shell-free Git invocation; its narrowly scoped `S603` exception documents that boundary. Do not add blanket ignores or remove rules to silence a finding.

CI checks headers on changed paths only. To check selected files locally, pass the paths directly:

```sh
python3 scripts/check_standards.py --paths Cargo.toml tests/common/mod.rs
```

The checker requires the author and dates in the first comment lines, validates real ISO calendar dates and chronological order, and does not compare dates to the current machine clock. Source headers use the repository's required language comment syntax. For existing files, retain the true first-add date from Git history and update only the modification date.

## Optional staged-file hook

`scripts/pre-commit` checks staged source contents from the Git index. It does not format files, alter the index, or stage worktree changes. Run it manually when desired, or configure it as a local hook in your own clone. Its fixtures verify both a valid staged file with malformed unstaged edits and a malformed staged file with a valid worktree copy.

## Change boundaries

Keep behavior changes and style-only changes separate where practical. Do not reformat unrelated files. Update the README and this guide when developer workflows change. Preserve CLI behavior and public fixture APIs unless the change explicitly requires otherwise.
