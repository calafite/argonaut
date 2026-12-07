# Argonaut Style Standard

This document defines the architectural, naming, control flow, and documentation standards enforced across the Argonaut codebase.

## Architecture and Modularity

- Service namespaces: group stateless operations on unit structs (such as `Compiler`, `Formatter`, `Tester`, `Ui`, and `ProcessUtil`) rather than scattering free functions across modules.
- Options and builders: pass multi-field operation parameters through dedicated options or builder structs (such as `BuildArguments`, `CleanOptions`, and `StressConfig`) rather than long positional argument lists.
- Workspace layout: resolve all `.argo/` cache paths, binaries, metadata, test directories, and scripts through `ProjectLayout` instead of joining `.argo` strings ad hoc.
- Shared utilities: use the RAII temporary file/directory guards (`TempFile`, `TempDir`, `TempGuard`) in `src/utils/temp.rs` and the process helpers (`ProcessUtil`) in `src/utils/process.rs` instead of reimplementing temp cleanup, atomic writes, `PATH` probing, or timeout polling.

## Naming Conventions

- Maximum two words: every function, method, parameter, and local variable name uses `snake_case` with at most two underscore-separated words (for example, `from_source`, `include_dirs`, `push_env`, `parent_dir`, `config_path`, `test_metric`, `render_result`, `format_bytes`, `find_binary`, `is_executable`, `run_timeout`, `shell_quote`, `write_atomic`).
- No single-letter or clipped identifiers: spell out clear short names rather than abbreviations (`err` instead of `e`, `file` instead of `f`, `text` instead of `s`, `path` instead of `p`, `dir` instead of `d`, `meta` instead of `m`, `ch` instead of `c`, `idx` instead of `i`, `developer` instead of `dev`).
- Constant names: use `SCREAMING_SNAKE_CASE` with concise domain-specific names.

## Functional Style and Line Density

- Sparse readability: prefer sparse, low-cognitive-load code with clear intermediate bindings even when it takes more lines, rather than dense multi-step expressions packed onto one line. Only chain multi-step transformations when they read cleanly and idiomatically as a functional iterator pipeline.
- Iterator pipelines: prefer clean iterator chains split across readable lines with named intermediate bindings when a chain carries multiple transforms or filters.
- Error context bindings: extract error messages or formatting closures into named intermediate variables before passing them to `.context(...)` or `.with_context(...)`. Do not write inline `.with_context(|| ...)` lambdas inside `src/` files.
- Shallow functions: keep functions focused on a single responsibility with early returns and extracted helpers for repeated logic.

## Control Flow

- No chained `if let`: avoid `if let ... && let ...` and long `if let ... else if let ...` chains. Use explicit `match` expressions, early returns, or tuple matches instead.
- Explicit error propagation: convert missing paths, failed spawns, and invalid user inputs into contextual `anyhow::Result` errors at module boundaries.

## Documentation and Purity

- Rustdoc coverage: every struct, enum, trait, field, constant, module, and function (both `pub` and private) must carry `///` Rustdoc comments. Builds are checked with `RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --document-private-items`.
- Python docstrings: every Python function and module in embedded or repository scripts must carry a docstring explaining its contract.
- Pure function bodies: keep function bodies free of obvious or redundant inline `//` comments. Reserve comments strictly for non-obvious invariants or external protocol constraints when required.
