# Argonaut

Argonaut (`argo`) is a CLI toolkit (v0.5.0) for C++ competitive programming.

Online judges expect single-file submissions, which pushes competitive programmers toward large boilerplate headers or manual copy-pasting during contests. Argonaut lets you organize modular C++ across local `#include` headers and handles dependency resolution, AST-based dead-code elimination, and minification before submission.

Beyond bundling, it compiles solutions, isolates test runs with Linux seccomp sandboxing, catches crashes with GDB backtraces, stress-tests against brute-force references, runs interactive judges, and wraps performance profilers.

## Overview

- AST-based bundling supports Level 1 semantic `tree-sitter` reachability (the zero-dependency default) and Level 2 hybrid `clang` analysis (with `auto` fallback), tracing symbols reachable from `main()` and stripping unused declarations, methods, macros, and redundant includes.
- Kernel sandboxing wraps local test execution in `libseccomp` BPF filters to block network sockets, process cloning, and filesystem writes.
- Crash tracing intercepts runtime faults during test runs and invokes an embedded GDB Python script to report the offending source line.
- Hardware profiling combines Linux `perf`, perf sampling, Valgrind Cachegrind, `llvm-mca`, and compiler vectorization reports, with named baseline snapshots for before-and-after comparisons.
- The profiler is embedded in the `argo` binary. Each run prepares its own temporary copy; you do not need to install the Python scripts separately.
- Stress testing and interactive judging automate randomized counterexample discovery and line-by-line stdio interaction against custom judges.
- Browser ingestion runs a local HTTP daemon that receives problem limits and sample test cases from the Competitive Companion extension.

## Dependencies

Argonaut is written in Rust and relies on `g++` (or `clang++`) and `libseccomp` on Linux, plus optional system tools depending on which subcommands you use.

```bash
# ubuntu/debian
sudo apt install g++ gdb libseccomp-dev linux-tools-common linux-tools-generic valgrind llvm clang-format python3 binutils

# fedora
sudo dnf install gcc-c++ gdb libseccomp-devel perf valgrind llvm clang-tools-extra python3 binutils
```

Optional tools used by specific flags:

- `riscv64-linux-gnu-g++` (or `clang++`) for RISC-V 64 assembly output with `argo peek --reduced`
- `c++filt` (from `binutils`) for symbol demangling with `argo peek --demangle`
- `wl-copy`, `xclip`, `xsel`, or `pbcopy` (macOS) for clipboard export with `argo bundle --copy`

Run `argo doctor` after installation to check tool availability, `perf_event_paranoid` permissions, and clipboard support.

*Note: Seccomp BPF sandboxing and `perf` profiling are supported on Linux only.*

## Installation

Clone the repository and install with Cargo:

```bash
git clone https://github.com/calafite/argonaut.git
cd argonaut
cargo install --path .
```

## Workflow

### 1. Ingest or scaffold a problem

Run the listener and trigger the Competitive Companion extension on a problem page to create the directory, scaffold the C++ file, and save sample test cases. You can also scaffold a directory manually with `argo new`.

```bash
argo listen
argo new A
```

### 2. Build the solution

Compile with `-O2` by default (enabling `-Wall -Wextra -Wshadow` and `-DLOCAL`), switch optimization profiles with `-m`, or use `debug` for `-g -O1` with AddressSanitizer and UndefinedBehaviorSanitizer.

```bash
argo build A.cpp
argo debug A.cpp
```

### 3. Add or inspect test cases

Add custom fixtures from files or stdin, list saved cases, or delete a case by ID.

```bash
argo case add -i in.txt -o out.txt A
argo case ls A
argo case rm 2 A
```

### 4. Run sandboxed tests

Execute the compiled binary against saved test cases in `.argo/tests/<name>/` under the seccomp sandbox, enforcing the memory limit parsed from the source header. If no target is given, Argonaut picks the most recently compiled binary.

On Linux, the timeout covers both execution and capture, so inherited output pipes cannot keep a timed run waiting indefinitely. Captured stdout and stderr share a 16 MiB limit. Argonaut reports a capture error if the limit is exceeded.

```bash
argo test
```

### 5. Stress-test against a brute-force reference

Compare your solution against a brute-force binary and a generator that accepts a 1-based seed argument. When a mismatch occurs, Argonaut saves the lowest failing counterexample to `.argo/tests/<solution>/`.

```bash
argo stress sol.cpp brute.cpp gen.cpp --cases 200
```

### 6. Test interactive problems

Pipe stdio line-by-line between a sandboxed candidate solution and an interactor executable while printing a live `>` / `<` transcript.

```bash
argo interact sol.cpp interactor.cpp --time-limit 2000
```

### 7. Bundle for submission

Parse the AST, strip unused library code, and write a single file ready for submission. Pass `-M` to apply macro-based identifier minification or `--copy` to send the output to the clipboard.

```bash
argo bundle A.cpp -o submit.cpp -M --verify
```

## Command Reference

| Command | Description | Main Flags |
| :--- | :--- | :--- |
| `argo build <FILE>` | Compiles `.cpp`, `.s`, or `.asm` with `-Wall -Wextra -Wshadow` and `-DLOCAL`. | `-m default\|o3\|ofast`, `-s <STD>`, `-I <DIR>`, `--pch`, `--no-pch` |
| `argo debug <FILE>` | Compiles with `-g -O1` and `-fsanitize=address,undefined` (ASan + UBSan). | `-I <DIR>`, `-s <STD>`, `--pch`, `--no-pch` |
| `argo test [TARGET]` | Runs tests under seccomp (picks newest binary if omitted) with GDB crash traces. | `--input`, `--no-input`, `--eps <EPS>`, `--ignore-case`, `--checker <BIN>`, `--case <ID>`, `-r`/`--rebuild` |
| `argo new <NAME>` | Scaffolds a problem directory and `<name>.cpp` from your template. | `-f`/`--force` |
| `argo bundle <FILE>` | Bundles local `#include` headers into a single submission file. | `-o <OUT>`, `-I <DIR>`, `-M`/`--minify`, `--minify-level standard\|aggressive`, `--aggressive-minify`, `--strategy tree-sitter\|clang\|auto\|topological`, `--fallback`, `--keep-entry`, `--keep-methods`, `--no-dedup-includes`, `--verify`, `--strip-local`, `--copy` |
| `argo format <FILE>` | Formats C++ source files via `clang-format` using `.clang-format` or the built-in CP profile. | |
| `argo peek <FILE>` | Emits compiled assembly (`-S`) and optionally cross-compiles to RISC-V 64. | `-o <OUT>`, `--debug`, `--reduced`, `-m <MODE>`, `-s <STD>`, `-I <DIR>`, `--clean`, `--demangle`, `--compare <MODE>` |
| `argo listen` | Starts the HTTP daemon for Competitive Companion payloads. | `-p`/`--port <PORT>` (default `10045`), `-s`/`--short`, `--group-batch`, `--exit-after-batch` |
| `argo profile [TARGET]` | Runs `perf` PMU counters, sampling, Cachegrind, `llvm-mca`, and vectorization diagnostics. | `-i`/`--input <PATH>`, `--save <NAME>`, `--diff <NAME>` |
| `argo stress <SOL> <BRUTE> <GEN>` | Runs concurrent stress tests (1-based seed) and saves counterexamples to `.argo/tests/<solution>/`. | `--cases <N>` (default `100`), `-j`/`--jobs <N>`, `--time-limit <MS>`, `--memory-limit <MB>`, `--eps <EPS>`, `--ignore-case`, `--checker <BIN>`, `--no-save` |
| `argo interact <SOL> <JUDGE>` | Connects candidate solution and interactor over piped stdio. | `--time-limit <MS>` (default `5000`), `--memory-limit <MB>`, `-q`/`--quiet`, `--args <ARG>` |
| `argo case add [TARGET]` | Adds a numbered test case from files or stdin. | `-i`/`--input <FILE>`, `-o`/`--output <FILE>` |
| `argo case ls [TARGET]` | Lists saved test cases with sizes and output previews. | |
| `argo case rm <ID> [TARGET]` | Removes a saved test case by ID. | |
| `argo compdb` | Generates `compile_commands.json` for clangd and LSP integration. | `--dir <DIR>`, `-o`/`--out <OUT>` |
| `argo doctor` | Checks compiler, debugger, profiler, `perf_event_paranoid`, and clipboard availability. | |
| `argo clean` | Removes regenerable `.argo/` build artifacts while keeping tests and profile snapshots. | `--all`, `-r`/`--recursive`, `--dry-run` |
| `argo config` | Initializes, locates, or prints the active `Config.toml`. | `--init`, `--path`, `--show`, `-f`/`--force` |

For `argo test` and `argo stress`, a custom `--checker` (`.cpp` source or compiled executable) is invoked with `<in> <actual> <expected>`.

## Project Layout

Argonaut keeps generated binaries, build metadata, helper scripts, test fixtures, and profile snapshots inside a hidden `.argo/` directory in the problem root.

```text
├── A.cpp
├── include/
└── .argo/
    ├── A.out
    ├── A.meta.json
    ├── A.errors
    ├── A.s
    ├── tracer.py
    ├── profiles/
    │   └── A/
    │       └── baseline.json
    └── tests/
        └── A/
            ├── in_1.txt
            └── out_1.txt
```

## Configuration

Argonaut reads settings from `Config.toml` in your platform config directory (such as `~/.config/argo/Config.toml` on Linux). Run `argo config --init` to generate a default configuration file, or `argo config --path` to print its resolved location.

Argonaut rejects unknown settings rather than silently ignoring them. See the [configuration guide](docs/configuration.md) for the supported keys and an example file.

## Development

See [CONTRIBUTING.md](CONTRIBUTING.md) for the clean-checkout build, strict Rust and Python checks, source-header rules, and the optional staged-file hook.
