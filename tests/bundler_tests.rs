// author: Walter Linhares
// created: 2026-12-06
// modified: 2026-12-20

mod common;

use argonaut::bundler::comment::strip_comments;
use argonaut::bundler::minify::Minifier;
use argonaut::bundler::{BundleOptions, BundleStrategyKind, Bundler};
use argonaut::config::settings::Configuration;
use common::{TempWorkspace, compile_run};
use std::fs;

/// verifies comment removal preserves escaped quotes and literal contents while deleting comments,
/// C++14 digit separators, prefixed character literals, and C++11 raw strings.
#[test]
fn comment_literals() {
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

/// verifies minification preserves language tokens, avoids macro collisions, and compiles
/// generated output with representative operator spacing.
#[test]
fn minifier_compiles() {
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

    let stdout = compile_run(&workspace.path, "minified_prog", &minified);
    assert_eq!(stdout, "36|3000000|//keep/*keep*/\n");
}

/// verifies tree-based bundling retains dependencies and live operators while removing
/// unreachable declarations, then compiles and runs the resulting translation unit.
#[test]
fn tree_bundle() {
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
        .bundle_with(&main_cpp, BundleStrategyKind::TreeSitter)
        .expect("tree-sitter bundling should succeed");
    assert!(bundled.contains("namespace algo"));
    assert!(bundled.contains("scale_value"));
    assert!(bundled.contains("struct Vec2"));
    assert!(bundled.contains("operator+("));
    assert!(bundled.contains("operator<<("));
    assert!(!bundled.contains("dead_helper"));
    assert!(!bundled.contains("UnusedBox"));
    assert!(!bundled.contains("unused_geom_fn"));

    let stdout = compile_run(&workspace.path, "bundled_ts", &bundled);
    assert_eq!(stdout, "8,6\n");
}

/// verifies dependency post-order is deterministic and circular dependencies return errors.
#[test]
fn topological_order() {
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
        .bundle_with(&main_cpp, BundleStrategyKind::Topological)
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
        .bundle_with(&cycle_main, BundleStrategyKind::Topological)
        .expect_err("circular include should return an error");
    assert!(cycle_err.to_string().contains("Circular #include"));
}

/// verifies compiler-based bundle validation accepts valid source and rejects malformed input.
#[test]
fn verify_cpp() {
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

/// verifies generated macros remain before source code and outside conditional include blocks
/// in both compile-time branches.
#[test]
fn minifier_conditionals() {
    let workspace = TempWorkspace::new("argo_int_late_cond");

    let source = concat!(
        "#include <iostream>\n",
        "#if defined(__GNUC__) || defined(__clang__)\n",
        "#define CUSTOM_INLINE inline\n",
        "#else\n",
        "#define CUSTOM_INLINE\n",
        "#endif\n",
        "namespace custom_lib {\n",
        "CUSTOM_INLINE int compute_scaled_result(int very_long_input_value) {\n",
        "    int intermediate_accumulator = very_long_input_value * 2;\n",
        "    return intermediate_accumulator + very_long_input_value;\n",
        "}\n",
        "}\n",
        "#if defined(SIMULATE_WIN32)\n",
        "#include <cstdint>\n",
        "#define PLATFORM_TAG 101\n",
        "#else\n",
        "#include <unistd.h>\n",
        "#define PLATFORM_TAG 202\n",
        "#endif\n",
        "int main() {\n",
        "    int very_long_input_value = 7;\n",
        "    int intermediate_accumulator = custom_lib::compute_scaled_result(very_long_input_value);\n",
        "    int second_result = custom_lib::compute_scaled_result(intermediate_accumulator);\n",
        "    std::cout << second_result << '|' << PLATFORM_TAG << '\\n';\n",
        "    return 0;\n",
        "}\n",
    );

    let minified = Minifier::minify(source);

    let code_pos = minified.find("namespace").unwrap();

    let cond_pos = minified.find("#if defined(SIMULATE_WIN32)").unwrap();

    let define_matches: Vec<_> = minified.match_indices("#define Z").collect();
    assert!(!define_matches.is_empty());
    for (define_pos, _) in define_matches {
        assert!(define_pos < code_pos);
        assert!(define_pos < cond_pos);
    }

    let posix_out = compile_run(&workspace.path, "late_cond_posix", &minified);
    assert_eq!(posix_out, "63|202\n");

    let win_source = format!("#define SIMULATE_WIN32 1\n{minified}");

    let win_out = compile_run(&workspace.path, "late_cond_win", &win_source);
    assert_eq!(win_out, "63|101\n");
}

/// verifies pre-parse `--strip-local` prevents debug headers and calls inside `#ifdef LOCAL`
/// from leaking into the bundle.
#[test]
fn preparse_local() {
    let workspace = TempWorkspace::new("argo_int_preparse_local");
    let inc = workspace.path.join("inc");
    fs::create_dir_all(&inc).unwrap();

    fs::write(
        inc.join("dbg.hpp"),
        "#include <cassert>\nvoid dbg_print() { assert(false); }\n",
    )
    .unwrap();
    fs::write(
        inc.join("math.hpp"),
        concat!(
            "#ifdef LOCAL\n",
            "int secret_debug_math() { return 999; }\n",
            "#endif\n",
            "int live_math() { return 42; }\n",
        ),
    )
    .unwrap();

    let main_cpp = workspace.path.join("main.cpp");
    fs::write(
        &main_cpp,
        concat!(
            "#include <iostream>\n",
            "#include \"math.hpp\"\n",
            "#ifdef LOCAL\n",
            "#include \"dbg.hpp\"\n",
            "#endif\n",
            "int main() {\n",
            "#ifdef LOCAL\n",
            "    dbg_print();\n",
            "    std::cout << secret_debug_math();\n",
            "#endif\n",
            "    std::cout << live_math() << '\\n';\n",
            "    return 0;\n",
            "}\n",
        ),
    )
    .unwrap();

    let bundler = Bundler::new(vec![inc]);
    let options = BundleOptions {
        strip_local: true,
        strategy: BundleStrategyKind::TreeSitter,
        ..BundleOptions::default()
    };
    let bundled = bundler
        .bundle_configured(&main_cpp, &options, &Configuration::default())
        .expect("pre-parse strip-local bundle should succeed");

    assert!(bundled.contains("live_math"));
    assert!(!bundled.contains("dbg_print"));
    assert!(!bundled.contains("secret_debug_math"));
    assert!(!bundled.contains("<cassert>"));

    let stdout = compile_run(&workspace.path, "preparse_local", &bundled);
    assert_eq!(stdout, "42\n");
}

/// verifies header `#define` macro shaking, `#undef` retention, system include pruning,
/// `<bits/stdc++.h>` deduplication, and library comment hygiene end to end.
#[test]
fn shared_passes() {
    let workspace = TempWorkspace::new("argo_int_shared_passes");
    let inc = workspace.path.join("inc");
    fs::create_dir_all(&inc).unwrap();

    fs::write(
        inc.join("dead.hpp"),
        concat!("#include <map>\n", "int completely_dead() { return 1; }\n",),
    )
    .unwrap();

    fs::write(
        inc.join("macros.hpp"),
        concat!(
            "#include <vector>\n",
            "#include <unistd.h>\n",
            "#define UNUSED_MAC 123\n",
            "#undef UNUSED_MAC\n",
            "#define ADD_ONE(val) ((val) + 1)\n",
            "#define DOUBLE_NEXT(val) (ADD_ONE(val) * 2)\n",
            "#undef ADD_ONE\n",
            "// helper comment that should be stripped\n",
            "int val() { return 9999; }\n",
            "int live_value() {\n",
            "    /* internal comment */\n",
            "    return DOUBLE_NEXT(20);\n",
            "}\n",
        ),
    )
    .unwrap();

    let main_cpp = workspace.path.join("main.cpp");
    fs::write(
        &main_cpp,
        concat!(
            "#include <bits/stdc++.h>\n",
            "#include \"dead.hpp\"\n",
            "#include \"macros.hpp\"\n",
            "int main() {\n",
            "    std::cout << live_value() << '\\n';\n",
            "    return 0;\n",
            "}\n",
        ),
    )
    .unwrap();

    let bundler = Bundler::new(vec![inc]);
    let dedup_options = BundleOptions {
        strategy: BundleStrategyKind::TreeSitter,
        ..BundleOptions::default()
    };
    let bundled = bundler
        .bundle_configured(&main_cpp, &dedup_options, &Configuration::default())
        .expect("shared passes bundle should succeed");

    assert!(bundled.contains("<bits/stdc++.h>"));
    assert!(bundled.contains("<unistd.h>"));
    assert!(!bundled.contains("<map>"));
    assert!(!bundled.contains("<vector>"));
    assert!(bundled.contains("ADD_ONE"));
    assert!(bundled.contains("DOUBLE_NEXT"));
    assert!(bundled.contains("#undef ADD_ONE"));
    assert!(!bundled.contains("UNUSED_MAC"));
    assert!(!bundled.contains("int val()"));
    assert!(!bundled.contains("helper comment"));
    assert!(!bundled.contains("internal comment"));
    assert!(!bundled.contains("\n\n\n"));

    let keep_options = BundleOptions {
        strategy: BundleStrategyKind::TreeSitter,
        no_dedup_includes: true,
        ..BundleOptions::default()
    };
    let kept_std = bundler
        .bundle_configured(&main_cpp, &keep_options, &Configuration::default())
        .expect("no-dedup bundle should succeed");
    assert!(kept_std.contains("<vector>"));
    assert!(!kept_std.contains("<map>"));
}
