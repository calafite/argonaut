// author: Walter Linhares
// created: 2026-12-20
// modified: 2026-12-20

//! end-to-end compile-and-run integration tests for standard and aggressive minification.

mod common;

use argonaut::bundler::minify::Minifier;
use argonaut::bundler::{MinifyLevel, MinifyOptions};
use common::{TempWorkspace, compile_run};

/// verifies base-62 alias allocation skips existing directive symbols (`a`, `b`) and yields `c`.
#[test]
fn base_collisions() {
    let workspace = TempWorkspace::new("argo_min_base_coll");

    let source = concat!(
        "#include <iostream>\n",
        "#ifdef a\n",
        "#define b 10\n",
        "#endif\n",
        "int helper_accumulator(int item_val) {\n",
        "    return item_val + item_val + item_val + item_val;\n",
        "}\n",
        "int main() {\n",
        "    int item_val = 5;\n",
        "    std::cout << helper_accumulator(item_val) << '\\n';\n",
        "    return 0;\n",
        "}\n",
    );

    let minified = Minifier::minify(source);
    assert!(!minified.contains("#define a "));
    assert!(!minified.contains("#define b item_val"));
    assert!(minified.contains("#define c item_val"));

    let stdout = compile_run(&workspace.path, "base_collisions", &minified);
    assert_eq!(stdout, "20\n");
}

/// verifies exact 10-byte `#define` overhead accounting aliases high-frequency 2-char and
/// 3-char tokens while skipping tokens with zero or negative net savings.
#[test]
fn short_savings() {
    let workspace = TempWorkspace::new("argo_min_short_save");

    let mut body = String::from("#include <iostream>\nint main() {\n    int dp = 1;\n");
    for _ in 0..14 {
        body.push_str("    dp = dp + 1;\n");
    }
    body.push_str("    int zz = 2;\n    zz = zz + 3;\n");
    body.push_str("    std::cout << dp << '|' << zz << '\\n';\n    return 0;\n}\n");

    let minified = Minifier::minify(&body);
    assert!(minified.contains("#define a dp"));
    assert!(!minified.contains(" zz\n"));

    let stdout = compile_run(&workspace.path, "short_savings", &minified);
    assert_eq!(stdout, "15|5\n");
}

/// verifies C++ keywords and `std` are aliased when no trailing `#include` follows the macro
/// insertion point, and conservatively preserved when a late conditional `#include` exists.
#[test]
fn keyword_aliasing() {
    let workspace = TempWorkspace::new("argo_min_keywords");

    let mut open_source = String::from("#include <iostream>\n");
    open_source.push_str("long long add_pair(long long x, long long y) {\n");
    open_source.push_str("    return x + y;\n}\nint main() {\n");
    open_source.push_str("    long long total = 0;\n");
    for index in 0..8 {
        open_source.push_str(&format!("    total += add_pair({index}, {index});\n"));
    }
    open_source.push_str("    std::cout << total << '\\n';\n");
    for _ in 0..8 {
        open_source.push_str("    std::cout << \"\";\n");
    }
    open_source.push_str("    return 0;\n}\n");

    let open_minified = Minifier::minify(&open_source);
    assert!(open_minified.contains("#define ") && open_minified.contains(" long\n"));
    assert!(open_minified.contains(" std\n"));
    assert!(!open_minified.contains(" main\n"));
    let open_out = compile_run(&workspace.path, "kw_open", &open_minified);
    assert_eq!(open_out, "56\n");

    let gated_source = format!(
        "{}\n#ifdef USE_CSTDINT\n#include <cstdint>\n#else\n#include <unistd.h>\n#endif\n",
        open_source
    );
    let gated_minified = Minifier::minify(&gated_source);
    assert!(!gated_minified.contains(" long\n"));
    assert!(!gated_minified.contains(" std\n"));

    let posix_out = compile_run(&workspace.path, "kw_gated_posix", &gated_minified);
    assert_eq!(posix_out, "56\n");

    let alt_source = format!("#define USE_CSTDINT 1\n{gated_minified}");
    let alt_out = compile_run(&workspace.path, "kw_gated_alt", &alt_source);
    assert_eq!(alt_out, "56\n");
}

/// verifies directive compaction keeps object-like vs. function-like `#define` macros intact,
/// strips directive comments, and removes spaces after `#include`.
#[test]
fn directive_compaction() {
    let workspace = TempWorkspace::new("argo_min_directive");

    let source = concat!(
        "#  include   <iostream>   // standard stream\n",
        "#  define   OBJ_PARENS   (40 + 2)   /* object macro */\n",
        "#  define   ADD_ONE(x)   ((x) + 1)  // function macro\n",
        "int main() {\n",
        "    int val = OBJ_PARENS;\n",
        "    std::cout << val << '|' << ADD_ONE(9) << '\\n';\n",
        "    return 0;\n",
        "}\n",
    );

    let minified = Minifier::minify(source);
    assert!(minified.contains("#include<iostream>\n"));
    assert!(minified.contains("#define OBJ_PARENS (40 + 2)\n"));
    assert!(minified.contains("#define ADD_ONE(x) ((x) + 1)\n"));
    assert!(!minified.contains("standard stream"));
    assert!(!minified.contains("object macro"));

    let stdout = compile_run(&workspace.path, "directive_compaction", &minified);
    assert_eq!(stdout, "42|10\n");
}

/// verifies C++11+ mode emits `>>` for nested templates while C++03 mode retains `> >`.
#[test]
fn template_brackets() {
    let workspace = TempWorkspace::new("argo_min_brackets");

    let source = concat!(
        "#include <iostream>\n",
        "#include <vector>\n",
        "int main() {\n",
        "    std::vector<std::vector<int> > grid(2, std::vector<int>(3, 4));\n",
        "    std::cout << grid[1][2] << '\\n';\n",
        "    return 0;\n",
        "}\n",
    );

    let cpp20_out = Minifier::minify_with(
        source,
        &MinifyOptions {
            level: MinifyLevel::Standard,
            std_version: 20,
        },
    );
    assert!(cpp20_out.contains("std::vector<std::vector<int>>"));

    let cpp03_out = Minifier::minify_with(
        source,
        &MinifyOptions {
            level: MinifyLevel::Standard,
            std_version: 3,
        },
    );
    assert!(cpp03_out.contains("std::vector<std::vector<int> >"));

    let stdout = compile_run(&workspace.path, "template_brackets", &cpp20_out);
    assert_eq!(stdout, "4\n");
}

/// verifies aggressive AST alpha-renaming preserves shadowed globals, member accesses after `.`,
/// `->`, and `::`, designated initializers, and macro arguments.
#[test]
fn aggressive_alpha() {
    let workspace = TempWorkspace::new("argo_min_alpha");

    let source = concat!(
        "#include <iostream>\n",
        "#define SCALE_BY(v) ((v) * 2)\n",
        "namespace math_ns { int factor = 3; }\n",
        "int a = 100;\n",
        "struct Item {\n",
        "    int weight;\n",
        "    int bonus;\n",
        "    int eval(int extra) const { return bonus + extra; }\n",
        "};\n",
        "int compute_score(int first_arg, int second_arg) {\n",
        "    int local_sum = first_arg + second_arg;\n",
        "    int saved_sum = local_sum;\n",
        "    {\n",
        "        int local_sum = saved_sum + 5;\n",
        "        local_sum += math_ns::factor;\n",
        "        if (local_sum > 0) {\n",
        "            return SCALE_BY(local_sum) + a;\n",
        "        }\n",
        "    }\n",
        "    return local_sum;\n",
        "}\n",
        "int main() {\n",
        "    Item entry{.weight = 4, .bonus = 6};\n",
        "    Item* entry_ptr = &entry;\n",
        "    int combined = entry.eval(2) + entry_ptr->weight + compute_score(1, 2);\n",
        "    std::cout << combined << '\\n';\n",
        "    return 0;\n",
        "}\n",
    );

    let aggressive = Minifier::minify_with(
        source,
        &MinifyOptions {
            level: MinifyLevel::Aggressive,
            std_version: 20,
        },
    );
    assert!(!aggressive.starts_with("// argo\n"));
    assert!(aggressive.contains(".weight"));
    assert!(aggressive.contains("->weight"));
    assert!(aggressive.contains("math_ns::factor"));

    let expected = compile_run(&workspace.path, "alpha_raw", source);
    let actual = compile_run(&workspace.path, "alpha_min", &aggressive);
    assert_eq!(actual, expected);
}

/// verifies aggressive mode strips digit separators, removes trailing `return 0;` in `main()`,
/// omits the banner, aliases multi-token phrases, and beats standard and unminified sizes.
#[test]
fn size_ordering() {
    let workspace = TempWorkspace::new("argo_min_ordering");

    let mut source = String::from(concat!(
        "#include <iostream>\n",
        "#include <vector>\n",
        "struct Record {\n",
        "    long long left_val;\n",
        "    long long right_val;\n",
        "};\n",
        "long long sum_records(const std::vector<Record>& items) {\n",
        "    long long total_accum = 0;\n",
        "    for (const auto& entry_item : items) {\n",
        "        total_accum += entry_item.left_val + entry_item.right_val;\n",
        "    }\n",
        "    return total_accum;\n",
        "}\n",
    ));

    for index in 0..6 {
        source.push_str(&format!(
            "long long helper_fn_{index}(long long input_value) {{\n\
             \x20   long long doubled_value = input_value + input_value;\n\
             \x20   long long shifted_value = doubled_value + 1'000'000;\n\
             \x20   return shifted_value;\n\
             }}\n"
        ));
    }

    source.push_str(concat!(
        "int main() {\n",
        "    std::vector<Record> records;\n",
        "    for (int step_idx = 0; step_idx < 8; ++step_idx) {\n",
        "        long long base_num = helper_fn_0(step_idx) + helper_fn_1(step_idx)\n",
        "            + helper_fn_2(step_idx) + helper_fn_3(step_idx)\n",
        "            + helper_fn_4(step_idx) + helper_fn_5(step_idx);\n",
        "        records.push_back(Record{base_num, base_num + 1'000'000});\n",
        "    }\n",
        "    std::vector<std::vector<int> > nested(2, std::vector<int>(2, 3));\n",
        "    std::cout << sum_records(records) << '|' << nested[1][1] << '\\n';\n",
        "    return 0;\n",
        "}\n",
    ));

    let standard = Minifier::minify_with(
        &source,
        &MinifyOptions {
            level: MinifyLevel::Standard,
            std_version: 20,
        },
    );
    let aggressive = Minifier::minify_with(
        &source,
        &MinifyOptions {
            level: MinifyLevel::Aggressive,
            std_version: 20,
        },
    );

    assert!(standard.starts_with("// argo\n"));
    assert!(!aggressive.starts_with("// argo\n"));
    assert!(!aggressive.contains("1'000'000"));
    assert!(aggressive.contains("1000000"));
    assert!(!aggressive.contains("return 0;"));
    assert!(
        aggressive.len() < standard.len(),
        "expected aggressive ({}) < standard ({})",
        aggressive.len(),
        standard.len()
    );
    assert!(
        standard.len() < source.len(),
        "expected standard ({}) < raw ({})",
        standard.len(),
        source.len()
    );

    let raw_output = compile_run(&workspace.path, "order_raw", &source);
    let std_output = compile_run(&workspace.path, "order_std", &standard);
    let agg_output = compile_run(&workspace.path, "order_agg", &aggressive);
    assert_eq!(std_output, raw_output);
    assert_eq!(agg_output, raw_output);
}
