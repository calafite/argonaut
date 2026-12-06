use argonaut::config::settings::Configuration;
use argonaut::core::compiler::{Compiler, PeekOptions};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

/// Monotonic counter ensuring unique temporary directory names across parallel tests.
static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(0);

/// RAII temporary workspace directory created under `std::env::temp_dir()` and deleted on drop.
struct TempWorkspace {
    /// Filesystem path of the temporary workspace directory.
    path: PathBuf,
}

impl TempWorkspace {
    /// Creates a uniquely named temporary directory prefixed with `prefix`.
    fn new(prefix: &str) -> Self {
        let pid = std::process::id();
        loop {
            let seq = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
            let candidate = std::env::temp_dir().join(format!("{prefix}_{pid}_{seq}"));
            if !candidate.exists() {
                fs::create_dir_all(&candidate).expect("failed to create temporary test workspace");
                return Self { path: candidate };
            }
        }
    }
}

impl Drop for TempWorkspace {
    /// Recursively removes the temporary workspace directory on scope exit.
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Checks whether an external CLI executable is available on `PATH`.
fn has_tool(name: &str, flag: &str) -> bool {
    match Command::new(name).arg(flag).output() {
        Ok(output) => output.status.success(),
        Err(_) => false,
    }
}

/// Recursively counts files with a `.s` extension inside `dir`.
fn count_assembly_files(dir: &Path) -> usize {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(_) => return 0,
    };
    let mut total = 0usize;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            total += count_assembly_files(&path);
        } else if path.extension().is_some_and(|ext| ext == "s") {
            total += 1;
        }
    }
    total
}

/// Verifies `Compiler::clean_assembly` strips metadata directives while preserving instructions, labels, and data.
#[test]
fn clean_assembly_strips_metadata_and_collapses_blank_lines() {
    let raw = concat!(
        "\t.file\t\"solution.cpp\"\n",
        "\t.loc 1 12 0\n",
        "\t.section\t.rodata\n",
        ".LC0:\n",
        "\t.string\t\"hello\"\n",
        "\t.asciz\t\"world\"\n",
        "\t.text\n",
        "\t.globl\tmain\n",
        "\t.type\tmain, @function\n",
        "main:\n",
        ".LFB0:\n",
        "\t.cfi_startproc\n",
        "\n\n\n\n",
        "\tmovl\t$0, %eax\n",
        "\tret\n",
        "\t.cfi_endproc\n",
        "\t.size\tmain, .-main\n",
        "\t.addrsig\n",
        "\t.addrsig_sym\tmain\n",
        "\t.ident\t\"GCC: (GNU) 14.2.1\"\n",
        "\t.section\t.note.GNU-stack,\"\",@progbits\n",
        "\t.section .note.gnu.property,\"a\"\n",
    );

    let cleaned = Compiler::clean_assembly(raw);

    assert!(!cleaned.contains(".file"));
    assert!(!cleaned.contains(".loc"));
    assert!(!cleaned.contains(".type"));
    assert!(!cleaned.contains(".cfi_startproc"));
    assert!(!cleaned.contains(".cfi_endproc"));
    assert!(!cleaned.contains(".size"));
    assert!(!cleaned.contains(".addrsig"));
    assert!(!cleaned.contains(".ident"));
    assert!(!cleaned.contains(".note."));
    assert!(!cleaned.contains("\n\n\n"));

    assert!(cleaned.contains(".section\t.rodata"));
    assert!(cleaned.contains(".LC0:"));
    assert!(cleaned.contains(".string\t\"hello\""));
    assert!(cleaned.contains(".asciz\t\"world\""));
    assert!(cleaned.contains("main:"));
    assert!(cleaned.contains("\tmovl\t$0, %eax"));
    assert!(cleaned.contains("\tret"));
}

/// Verifies `Compiler::clean_assembly` returns an empty string when given only metadata or whitespace.
#[test]
fn clean_assembly_handles_empty_and_metadata_only_inputs() {
    assert_eq!(Compiler::clean_assembly(""), "");
    assert_eq!(
        Compiler::clean_assembly("\t.cfi_startproc\n\t.cfi_endproc\n\t.ident\t\"gcc\"\n"),
        ""
    );
}

/// Verifies `Compiler::diff_assembly` and `Compiler::diff_assembly_fallback` handle identical and modified inputs.
#[test]
fn diff_assembly_handles_identical_and_modified_inputs() {
    let identical = "main:\n\tmovl\t$0, %eax\n\tret\n";
    assert_eq!(
        Compiler::diff_assembly(identical, identical, "default", "o3"),
        ""
    );
    assert_eq!(
        Compiler::diff_assembly_fallback(identical, identical, "default", "o3"),
        ""
    );

    let left = "main:\n\tpushq\t%rbp\n\tmovl\t$1, %eax\n\tpopq\t%rbp\n\tret\n";
    let right = "main:\n\tpushq\t%rbp\n\tmovl\t$2, %eax\n\taddl\t$1, %eax\n\tpopq\t%rbp\n\tret\n";

    let sys_diff = Compiler::diff_assembly(left, right, "default", "o3");
    assert!(sys_diff.contains("--- default"));
    assert!(sys_diff.contains("+++ o3"));
    assert!(sys_diff.contains("@@"));
    assert!(sys_diff.contains("-\tmovl\t$1, %eax"));
    assert!(sys_diff.contains("+\tmovl\t$2, %eax"));
    assert!(sys_diff.contains("+\taddl\t$1, %eax"));

    let fallback_diff = Compiler::diff_assembly_fallback(left, right, "default", "o3");
    assert!(fallback_diff.contains("--- default"));
    assert!(fallback_diff.contains("+++ o3"));
    assert!(fallback_diff.contains("@@ -1,5 +1,6 @@"));
    assert!(fallback_diff.contains("-\tmovl\t$1, %eax"));
    assert!(fallback_diff.contains("+\tmovl\t$2, %eax"));
    assert!(fallback_diff.contains("+\taddl\t$1, %eax"));
}

/// Verifies pure-Rust LCS diff fallback handles pure insertions at the beginning of empty input and multi-hunk diffs.
#[test]
fn diff_assembly_fallback_handles_empty_left_and_multiple_hunks() {
    let inserted = Compiler::diff_assembly_fallback("", "alpha\nbeta\n", "empty", "new");
    assert!(inserted.contains("--- empty"));
    assert!(inserted.contains("+++ new"));
    assert!(inserted.contains("@@ -0,0 +1,2 @@"));
    assert!(inserted.contains("+alpha"));
    assert!(inserted.contains("+beta"));

    let left = "L1\nL2\nL3\nL4\nL5\nL6\nL7\nL8\nL9\nL10\nL11\nL12\n";
    let right = "L1\nX2\nL3\nL4\nL5\nL6\nL7\nL8\nL9\nL10\nX11\nL12\n";
    let multi = Compiler::diff_assembly_fallback(left, right, "left", "right");
    assert_eq!(multi.matches("@@").count(), 4);
    assert!(multi.contains("-L2"));
    assert!(multi.contains("+X2"));
    assert!(multi.contains("-L11"));
    assert!(multi.contains("+X11"));
}

/// Verifies `Compiler::execute_peek_with_options` with `--clean` and `--demangle` strips CFI directives and demangles symbols.
#[test]
fn execute_peek_with_options_clean_and_demangle_integration() {
    if !has_tool("g++", "--version") {
        return;
    }

    let workspace = TempWorkspace::new("argo_peek_clean_demangle");
    let source = workspace.path.join("sample.cpp");
    let out_asm = workspace.path.join("custom.s");
    fs::write(
        &source,
        concat!(
            "int compute_pair_sum(int alpha, int beta) {\n",
            "    return alpha + beta;\n",
            "}\n",
            "int main() {\n",
            "    return compute_pair_sum(3, 4);\n",
            "}\n",
        ),
    )
    .expect("failed to write C++ source");

    let config = Configuration::default();
    let options = PeekOptions {
        out: Some(&out_asm),
        clean: true,
        demangle: true,
        ..PeekOptions::default()
    };

    Compiler::execute_peek_with_options(&source, options, &config)
        .expect("execute_peek_with_options should succeed");

    let asm = fs::read_to_string(&out_asm).expect("failed to read generated assembly");
    assert!(!asm.contains(".cfi_"));
    assert!(!asm.contains(".file"));
    assert!(!asm.contains(".ident"));
    assert!(asm.contains("main:"));
    if has_tool("c++filt", "--version") {
        assert!(asm.contains("compute_pair_sum(int, int):"));
        assert!(!asm.contains("_Z16compute_pair_sumii"));
    }
}

/// Verifies `Compiler::execute_peek_with_options` with `--compare o3` diffs modes without leaving `.s` files in workspace.
#[test]
fn execute_peek_with_options_compare_o3_leaves_no_stray_assembly_files() {
    if !has_tool("g++", "--version") {
        return;
    }

    let workspace = TempWorkspace::new("argo_peek_compare");
    let source = workspace.path.join("dot.cpp");
    fs::write(
        &source,
        concat!(
            "#include <cstddef>\n",
            "int dot_product(const int* a, const int* b, std::size_t n) {\n",
            "    int acc = 0;\n",
            "    for (std::size_t i = 0; i < n; ++i) {\n",
            "        acc += a[i] * b[i];\n",
            "    }\n",
            "    return acc;\n",
            "}\n",
            "int main() {\n",
            "    return dot_product(nullptr, nullptr, 0);\n",
            "}\n",
        ),
    )
    .expect("failed to write C++ source");

    let config = Configuration::default();
    let options = PeekOptions {
        clean: true,
        demangle: true,
        compare: Some("o3"),
        ..PeekOptions::default()
    };

    Compiler::execute_peek_with_options(&source, options, &config)
        .expect("compare peek mode should succeed");

    assert_eq!(
        count_assembly_files(&workspace.path),
        0,
        "compare mode must not leave any .s files in the workspace"
    );
}
