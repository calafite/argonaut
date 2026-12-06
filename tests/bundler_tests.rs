use argonaut::bundler::comment::strip_comments;
use argonaut::bundler::minify::Minifier;
use argonaut::bundler::{BundleStrategyKind, Bundler};
use argonaut::config::settings::Configuration;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

/// Counter used to guarantee unique temporary directory paths across concurrent tests.
static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(0);

/// RAII temporary workspace directory created under `std::env::temp_dir()` and removed on drop.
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

/// Writes `source` into `dir/<stem>.cpp`, compiles it with `g++ -std=c++20`, executes the
/// resulting binary, and returns its captured standard output.
fn compile_and_run_cpp(dir: &Path, stem: &str, source: &str) -> String {
    let source_path = dir.join(format!("{stem}.cpp"));
    let binary_path = dir.join(format!("{stem}.out"));
    fs::write(&source_path, source).expect("failed to write C++ test source");

    let compile = Command::new("g++")
        .arg("-std=c++20")
        .arg(&source_path)
        .arg("-o")
        .arg(&binary_path)
        .output()
        .expect("failed to invoke g++");
    assert!(
        compile.status.success(),
        "g++ failed to compile {stem}:\nstdout:\n{}\nstderr:\n{}\nsource:\n{}",
        String::from_utf8_lossy(&compile.stdout),
        String::from_utf8_lossy(&compile.stderr),
        source
    );

    let run = Command::new(&binary_path)
        .output()
        .expect("failed to run compiled C++ test binary");
    assert!(
        run.status.success(),
        "compiled binary {stem} exited with failure:\nstderr:\n{}",
        String::from_utf8_lossy(&run.stderr)
    );

    String::from_utf8_lossy(&run.stdout).into_owned()
}

/// Verifies `strip_comments` removes line and block comments while preserving escaped quotes,
/// C++14 digit separators, prefixed character literals, and C++11 raw strings.
#[test]
fn strip_comments_handles_literals_separators_and_raw_strings() {
    let input = concat!(
        "int a = 1; // line comment\n",
        "const char* q = \"escaped \\\" // not comment /* still string */ \\\"\"; /* block\n",
        "comment */\n",
        "long long dec = 1'000'000 + 1'000; // c1\n",
        "int bits = 0xFF'AA + 0b1010'0101; // c2\n",
        "char16_t u16 = u'a'; // c3\n",
        "char32_t u32 = U'a'; // c4\n",
        "wchar_t wc = L'a'; // c5\n",
        "auto u8c = u8'a'; // c6\n",
        "const char* raw1 = R\"(http://a/*b*/)\"; // c7\n",
        "const char* raw2 = R\"tag(//keep)tag\"; // c8\n",
        "const char* raw3 = u8R\"(//keep)\"; // c9\n",
    );

    let stripped = strip_comments(input);

    assert!(stripped.contains("int a = 1; "));
    assert!(stripped.contains("\"escaped \\\" // not comment /* still string */ \\\"\""));
    assert!(stripped.contains("1'000'000 + 1'000;"));
    assert!(stripped.contains("0xFF'AA + 0b1010'0101;"));
    assert!(stripped.contains("u'a';"));
    assert!(stripped.contains("U'a';"));
    assert!(stripped.contains("L'a';"));
    assert!(stripped.contains("u8'a';"));
    assert!(stripped.contains("R\"(http://a/*b*/)\";"));
    assert!(stripped.contains("R\"tag(//keep)tag\";"));
    assert!(stripped.contains("u8R\"(//keep)\";"));
    assert!(!stripped.contains("line comment"));
    assert!(!stripped.contains("block\ncomment"));
    for idx in 1..=9 {
        assert!(!stripped.contains(&format!("// c{idx}")));
    }
}

/// Verifies `Minifier::minify` preserves literals and keywords, avoids preprocessor collisions,
/// emits generated `#define` macros after the last `#include`, prevents punctuation collisions,
/// and produces C++ code that compiles and runs cleanly.
#[test]
fn minifier_preserves_tokens_prevents_collisions_and_runs_end_to_end() {
    let workspace = TempWorkspace::new("argo_int_minify");
    let source = concat!(
        "#include <iostream>\n",
        "#include <string>\n",
        "#ifdef Z0\n",
        "#define Z1 1\n",
        "#endif\n",
        "constexpr long long large_decimal_constant = 1'000'000;\n",
        "template <typename ValueType> int check_type() { return 7; }\n",
        "int compute_values(int* pointer_value) {\n",
        "    int first_term = 8;\n",
        "    int second_term = 3;\n",
        "    int result = first_term / *pointer_value + first_term + +second_term - -second_term;\n",
        "    return result + first_term + second_term;\n",
        "}\n",
        "int main() {\n",
        "    int divisor = 2;\n",
        "    int total = compute_values(&divisor) + check_type< ::std::string>();\n",
        "    const char* raw_text = R\"tag(//keep/*keep*/)tag\";\n",
        "    long long sum = large_decimal_constant + large_decimal_constant + large_decimal_constant;\n",
        "    std::cout << total << '|' << sum << '|' << raw_text << '\\n';\n",
        "    return 0;\n",
        "}\n",
    );

    let minified = Minifier::minify(source);

    let last_include = minified.rfind("#include <string>").unwrap();
    let first_define = minified.find("#define Z2 ").unwrap();
    assert!(first_define > last_include);
    assert!(!minified.contains("#define Z0 "));
    assert!(!minified.contains("#define Z1 large_decimal_constant"));
    assert!(!minified.contains("#define Z1 first_term"));
    assert!(minified.contains("#define Z2 large_decimal_constant"));
    assert!(minified.contains("1'000'000"));
    assert!(minified.contains("R\"tag(//keep/*keep*/)tag\""));
    assert!(minified.contains("constexpr"));
    assert!(minified.contains("int main()"));
    assert!(minified.contains("std::cout"));
    assert!(minified.contains("/ *"));
    assert!(minified.contains("+ +"));
    assert!(minified.contains("- -"));
    assert!(minified.contains("< ::std::string>"));

    let stdout = compile_and_run_cpp(&workspace.path, "minified_prog", &minified);
    assert_eq!(stdout, "36|3000000|//keep/*keep*/\n");
}

/// Verifies `Bundler` with `BundleStrategyKind::TreeSitter` shakes unused items, preserves
/// transitive dependencies, namespaces, include-guarded nested headers, and live operator
/// overloads, and compiles and executes cleanly with `g++ -std=c++20`.
#[test]
fn tree_sitter_bundler_shakes_unused_code_and_compiles_end_to_end() {
    let workspace = TempWorkspace::new("argo_int_ts_bundle");
    let include_dir = workspace.path.join("include");
    fs::create_dir_all(&include_dir).unwrap();

    let math_h = include_dir.join("math_core.hpp");
    let geom_h = include_dir.join("geom.hpp");
    let main_cpp = workspace.path.join("main.cpp");

    fs::write(
        &math_h,
        concat!(
            "#ifndef MATH_CORE_HPP\n",
            "#define MATH_CORE_HPP\n",
            "namespace algo {\n",
            "int scale_value(int v) { return v * 2; }\n",
            "int dead_helper(int v) { return v * 99; }\n",
            "}\n",
            "#endif\n",
        ),
    )
    .unwrap();

    fs::write(
        &geom_h,
        concat!(
            "#ifndef GEOM_HPP\n",
            "#define GEOM_HPP\n",
            "#include <iostream>\n",
            "#include \"math_core.hpp\"\n",
            "struct Vec2 {\n",
            "    int x;\n",
            "    int y;\n",
            "};\n",
            "Vec2 operator+(const Vec2& a, const Vec2& b) {\n",
            "    return {algo::scale_value(a.x + b.x), a.y + b.y};\n",
            "}\n",
            "std::ostream& operator<<(std::ostream& os, const Vec2& v) {\n",
            "    return os << v.x << ',' << v.y;\n",
            "}\n",
            "struct UnusedBox {\n",
            "    int side;\n",
            "};\n",
            "UnusedBox operator+(const UnusedBox& a, const UnusedBox& b) {\n",
            "    return {a.side + b.side};\n",
            "}\n",
            "int unused_geom_fn() { return 12345; }\n",
            "#endif\n",
        ),
    )
    .unwrap();

    fs::write(
        &main_cpp,
        concat!(
            "#include \"geom.hpp\"\n",
            "int main() {\n",
            "    Vec2 a{1, 2};\n",
            "    Vec2 b{3, 4};\n",
            "    Vec2 c = a + b;\n",
            "    std::cout << c << '\\n';\n",
            "    return 0;\n",
            "}\n",
        ),
    )
    .unwrap();

    let bundler = Bundler::new(vec![include_dir]);
    let bundled = bundler
        .bundle_with_strategy(&main_cpp, BundleStrategyKind::TreeSitter)
        .expect("tree-sitter bundling should succeed");

    assert!(bundled.contains("namespace algo"));
    assert!(bundled.contains("scale_value"));
    assert!(bundled.contains("struct Vec2"));
    assert!(bundled.contains("operator+("));
    assert!(bundled.contains("operator<<("));
    assert!(!bundled.contains("dead_helper"));
    assert!(!bundled.contains("UnusedBox"));
    assert!(!bundled.contains("unused_geom_fn"));

    let stdout = compile_and_run_cpp(&workspace.path, "bundled_ts", &bundled);
    assert_eq!(stdout, "8,6\n");
}

/// Verifies `Bundler` with `BundleStrategyKind::Topological` emits dependencies in deterministic
/// post-order and returns an explicit error when a circular `#include` graph is encountered.
#[test]
fn topological_bundler_inlines_post_order_and_rejects_cycles() {
    let workspace = TempWorkspace::new("argo_int_topo_bundle");
    let inc = workspace.path.join("inc");
    fs::create_dir_all(&inc).unwrap();

    fs::write(inc.join("base.hpp"), "int base_fn() { return 1; }\n").unwrap();
    fs::write(
        inc.join("left.hpp"),
        "#include \"base.hpp\"\nint left_fn() { return base_fn() + 1; }\n",
    )
    .unwrap();
    fs::write(
        inc.join("right.hpp"),
        "#include \"base.hpp\"\nint right_fn() { return base_fn() + 2; }\n",
    )
    .unwrap();
    let main_cpp = workspace.path.join("main.cpp");
    fs::write(
        &main_cpp,
        "#include \"left.hpp\"\n#include \"right.hpp\"\nint main() { return left_fn() + right_fn(); }\n",
    )
    .unwrap();

    let bundler = Bundler::new(vec![inc.clone()]);
    let bundled = bundler
        .bundle_with_strategy(&main_cpp, BundleStrategyKind::Topological)
        .expect("topological bundling should succeed");

    let base_pos = bundled.find("base_fn").unwrap();
    let left_pos = bundled.find("left_fn").unwrap();
    let right_pos = bundled.find("right_fn").unwrap();
    let main_pos = bundled.find("int main()").unwrap();

    assert_eq!(bundled.matches("base_fn() {").count(), 1);
    assert!(base_pos < left_pos);
    assert!(left_pos < right_pos);
    assert!(right_pos < main_pos);

    fs::write(
        inc.join("cycle_a.hpp"),
        "#include \"cycle_b.hpp\"\nint ca() { return 1; }\n",
    )
    .unwrap();
    fs::write(
        inc.join("cycle_b.hpp"),
        "#include \"cycle_a.hpp\"\nint cb() { return 2; }\n",
    )
    .unwrap();
    let cycle_main = workspace.path.join("cycle_main.cpp");
    fs::write(&cycle_main, "#include \"cycle_a.hpp\"\nint main() {}\n").unwrap();

    let cycle_err = bundler
        .bundle_with_strategy(&cycle_main, BundleStrategyKind::Topological)
        .expect_err("circular include should return an error");
    assert!(cycle_err.to_string().contains("Circular #include"));
}

/// Verifies `Bundler::verify_bundle` succeeds on valid C++ source and returns an error on
/// syntactically or semantically malformed C++.
#[test]
fn verify_bundle_accepts_valid_and_rejects_malformed_cpp() {
    let config = Configuration::default();
    let valid = "#include <iostream>\nint main() { std::cout << 42; return 0; }\n";
    assert!(Bundler::verify_bundle(valid, &config).is_ok());

    let malformed = "int main() { return undefined_symbol_xyz; }\n";
    let err = Bundler::verify_bundle(malformed, &config)
        .expect_err("malformed C++ should fail bundle syntax verification");
    assert!(
        err.to_string()
            .contains("Bundle syntax verification failed:")
    );
}
