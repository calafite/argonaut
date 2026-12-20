# Changelog

## Unreleased

- Split CLI arguments, bundling, profiling, compiler execution, assembly diffs, test evaluation, and case display into focused modules while retaining their command interfaces.
- Run each embedded profiler package from its own temporary directory. Report missing tools and process failures without interrupting unrelated profiler reports.
- On Linux, include pipe drainage in subprocess timeouts and limit captured stdout and stderr to 16 MiB combined. Bound forced cleanup and report failures.
- Report GDB Python tracer diagnostics without discarding stack frames already collected.
- Reject unknown configuration keys. Report unexpected filesystem and HTTP response errors rather than silently discarding them.
- Add CI checks for source headers, Python formatting and linting, and strict Rust documentation. Add an optional hook that validates staged source headers without changing the index.
