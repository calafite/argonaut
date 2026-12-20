// author: Walter Linhares
// created: 2026-12-20
// modified: 2026-12-20

mod common;

use argonaut::bundler::resolver::Resolver;
use argonaut::bundler::strategies::BundleStrategy;
use argonaut::bundler::strategies::clang::{ClangConfig, ClangShaker};
use argonaut::bundler::{BundleOptions, BundleStrategyKind, Bundler, ShakeOptions};
use argonaut::config::settings::{BundleConfig, Configuration};
use common::{TempWorkspace, compile_run};
use std::fs;
use std::path::Path;
use std::process::Command;

/// bundles `entry` with the Tree-sitter semantic strategy using explicit `options`.
fn bundle_semantic(inc_dir: &Path, entry: &Path, options: BundleOptions) -> String {
    let bundler = Bundler::new(vec![inc_dir.to_path_buf()]);
    bundler
        .bundle_configured(entry, &options, &Configuration::default())
        .expect("semantic bundling should succeed")
}

/// verifies local variable, parameter, loop, catch, lambda, and structured-binding shadowing
/// suppresses external value references without suppressing type or qualified references.
#[test]
fn lexical_shadowing() {
    let workspace = TempWorkspace::new("argo_sem_shadow");
    let inc = workspace.path.join("inc");
    fs::create_dir_all(&inc).unwrap();

    fs::write(
        inc.join("shadow_lib.hpp"),
        concat!(
            "struct tree { int dead_val; };\n",
            "int mod() { return 777; }\n",
            "int loop_item() { return 888; }\n",
            "int caught_err() { return 999; }\n",
            "int cap_val() { return 555; }\n",
            "int pair_first() { return 444; }\n",
            "struct SegTree {\n",
            "    int size_val;\n",
            "    explicit SegTree(int count) : size_val(count) {}\n",
            "};\n",
            "namespace ns { int tree() { return 10; } }\n",
        ),
    )
    .unwrap();

    let main_cpp = workspace.path.join("main.cpp");
    fs::write(
        &main_cpp,
        concat!(
            "#include <iostream>\n",
            "#include <utility>\n",
            "#include \"shadow_lib.hpp\"\n",
            "int compute(int mod) {\n",
            "    int tree = 5;\n",
            "    int total = tree + mod;\n",
            "    for (int loop_item = 0; loop_item < 2; ++loop_item) {\n",
            "        total += loop_item;\n",
            "    }\n",
            "    try {\n",
            "        auto [pair_first, second_val] = std::pair<int, int>{3, 4};\n",
            "        total += pair_first + second_val;\n",
            "    } catch (int caught_err) {\n",
            "        total += caught_err;\n",
            "    }\n",
            "    auto lambda_fn = [cap_val = 6](int step) { return cap_val + step; };\n",
            "    SegTree seg_obj(4);\n",
            "    return total + lambda_fn(1) + seg_obj.size_val + ns::tree();\n",
            "}\n",
            "int main() {\n",
            "    std::cout << compute(7) << '\\n';\n",
            "    return 0;\n",
            "}\n",
        ),
    )
    .unwrap();

    let bundled = bundle_semantic(
        &inc,
        &main_cpp,
        BundleOptions {
            strategy: BundleStrategyKind::TreeSitter,
            ..BundleOptions::default()
        },
    );

    assert!(bundled.contains("struct SegTree"));
    assert!(bundled.contains("int tree() { return 10; }"));
    assert!(!bundled.contains("struct tree"));
    assert!(!bundled.contains("int mod()"));
    assert!(!bundled.contains("loop_item()"));
    assert!(!bundled.contains("caught_err()"));
    assert!(!bundled.contains("cap_val()"));
    assert!(!bundled.contains("pair_first()"));

    let stdout = compile_run(&workspace.path, "shadow_prog", &bundled);
    assert_eq!(stdout, "41\n");
}

/// verifies `.field`, `->method`, and `.*ptr` member accesses never activate free functions
/// or unrelated classes of the same name.
#[test]
fn member_isolation() {
    let workspace = TempWorkspace::new("argo_sem_member");
    let inc = workspace.path.join("inc");
    fs::create_dir_all(&inc).unwrap();

    fs::write(
        inc.join("member_lib.hpp"),
        concat!(
            "int build() { return 1000; }\n",
            "struct Other {\n",
            "    static int build() { return 2000; }\n",
            "};\n",
            "struct Builder {\n",
            "    int val;\n",
            "    int build() const { return val + 5; }\n",
            "    int read_val() const { return val; }\n",
            "};\n",
        ),
    )
    .unwrap();

    let main_cpp = workspace.path.join("main.cpp");
    fs::write(
        &main_cpp,
        concat!(
            "#include <iostream>\n",
            "#include \"member_lib.hpp\"\n",
            "int main() {\n",
            "    Builder obj{10};\n",
            "    Builder* ptr = &obj;\n",
            "    int (Builder::*mem_ptr)() const = &Builder::read_val;\n",
            "    std::cout << obj.build() << ',' << ptr->build() << ',' << (obj.*mem_ptr)() << '\\n';\n",
            "    return 0;\n",
            "}\n",
        ),
    )
    .unwrap();

    let bundled = bundle_semantic(
        &inc,
        &main_cpp,
        BundleOptions {
            strategy: BundleStrategyKind::TreeSitter,
            ..BundleOptions::default()
        },
    );

    assert!(bundled.contains("struct Builder"));
    assert!(!bundled.contains("int build() { return 1000; }"));
    assert!(!bundled.contains("struct Other"));

    let stdout = compile_run(&workspace.path, "member_prog", &bundled);
    assert_eq!(stdout, "15,15,10\n");
}

/// verifies C++17 nested namespaces, inline namespaces, anonymous namespaces, and namespace
/// aliases isolate matching targets from identically named symbols in other namespaces.
#[test]
fn namespace_isolation() {
    let workspace = TempWorkspace::new("argo_sem_ns");
    let inc = workspace.path.join("inc");
    fs::create_dir_all(&inc).unwrap();

    fs::write(
        inc.join("ns_lib.hpp"),
        concat!(
            "namespace algo::segtree {\n",
            "inline namespace v1 {\n",
            "int build() { return 42; }\n",
            "}\n",
            "int dead() { return 99; }\n",
            "}\n",
            "namespace algo { int dead() { return 88; } }\n",
            "namespace other { int build() { return 77; } }\n",
            "namespace dead_ns { int orphan() { return 1; } }\n",
            "namespace unused_alias = dead_ns;\n",
        ),
    )
    .unwrap();

    let main_cpp = workspace.path.join("main.cpp");
    fs::write(
        &main_cpp,
        concat!(
            "#include <iostream>\n",
            "#include \"ns_lib.hpp\"\n",
            "namespace st = algo::segtree;\n",
            "namespace {\n",
            "int local_anon() { return 8; }\n",
            "int dead_anon() { return 55; }\n",
            "}\n",
            "int main() {\n",
            "    std::cout << st::build() + local_anon() << '\\n';\n",
            "    return 0;\n",
            "}\n",
        ),
    )
    .unwrap();

    let bundled = bundle_semantic(
        &inc,
        &main_cpp,
        BundleOptions {
            strategy: BundleStrategyKind::TreeSitter,
            ..BundleOptions::default()
        },
    );

    assert!(bundled.contains("inline namespace v1"));
    assert!(bundled.contains("int build() { return 42; }"));
    assert!(bundled.contains("namespace st = algo::segtree;"));
    assert!(bundled.contains("local_anon"));
    assert!(!bundled.contains("namespace other"));
    assert!(!bundled.contains("dead_ns"));
    assert!(!bundled.contains("unused_alias"));
    assert!(!bundled.contains("dead()"));
    assert!(!bundled.contains("dead_anon"));

    let stdout = compile_run(&workspace.path, "ns_prog", &bundled);
    assert_eq!(stdout, "50\n");
}

/// verifies arity-based overload pruning across fixed, defaulted, variadic pack, and indirect
/// function-pointer call sites.
#[test]
fn overload_arity() {
    let workspace = TempWorkspace::new("argo_sem_arity");
    let inc = workspace.path.join("inc");
    fs::create_dir_all(&inc).unwrap();

    fs::write(
        inc.join("arity_lib.hpp"),
        concat!(
            "int dead_three() { return 300; }\n",
            "int solve(int alpha, int beta) { return alpha + beta; }\n",
            "int solve(int alpha, int beta, int gamma) { return alpha + beta + gamma + dead_three(); }\n",
            "int with_def(int base, int extra = 10) { return base + extra; }\n",
            "int with_def(int first, int second, int third) { return first + second + third + 900; }\n",
            "template <typename... Args>\n",
            "int sum_pack(int head, Args... rest) { return (head + ... + rest); }\n",
            "int indirect_cb(int val) { return val * 3; }\n",
        ),
    )
    .unwrap();

    let main_cpp = workspace.path.join("main.cpp");
    fs::write(
        &main_cpp,
        concat!(
            "#include <iostream>\n",
            "#include \"arity_lib.hpp\"\n",
            "int apply(int (*func_ptr)(int), int input) { return func_ptr(input); }\n",
            "int main() {\n",
            "    int res_one = solve(4, 5);\n",
            "    int res_two = with_def(7);\n",
            "    int res_three = sum_pack(1, 2, 3, 4);\n",
            "    int res_four = apply(indirect_cb, 6);\n",
            "    std::cout << res_one << ',' << res_two << ',' << res_three << ',' << res_four << '\\n';\n",
            "    return 0;\n",
            "}\n",
        ),
    )
    .unwrap();

    let bundled = bundle_semantic(
        &inc,
        &main_cpp,
        BundleOptions {
            strategy: BundleStrategyKind::TreeSitter,
            ..BundleOptions::default()
        },
    );

    assert!(bundled.contains("int solve(int alpha, int beta)"));
    assert!(!bundled.contains("int gamma"));
    assert!(!bundled.contains("dead_three"));
    assert!(bundled.contains("int extra = 10"));
    assert!(!bundled.contains("int third"));
    assert!(bundled.contains("sum_pack"));
    assert!(bundled.contains("indirect_cb"));

    let stdout = compile_run(&workspace.path, "arity_prog", &bundled);
    assert_eq!(stdout, "9,17,10,18\n");
}

/// verifies signature-only and STL-implicit operator retention keeps `operator<` for `std::sort`
/// while pruning unused `operator+` and preventing dead operators from resurrecting dead types.
#[test]
fn operator_precision() {
    let workspace = TempWorkspace::new("argo_sem_ops");
    let inc = workspace.path.join("inc");
    fs::create_dir_all(&inc).unwrap();

    fs::write(
        inc.join("ops_lib.hpp"),
        concat!(
            "int live_op_helper(int val) { return val + 1; }\n",
            "struct Point {\n",
            "    int x;\n",
            "    int y;\n",
            "    Point operator+(const Point& other) const { return {x + other.x, y + other.y}; }\n",
            "};\n",
            "bool operator<(const Point& left, const Point& right) {\n",
            "    return left.x < right.x || (left.x == right.x && left.y < right.y);\n",
            "}\n",
            "struct DeadPoint {\n",
            "    int z;\n",
            "};\n",
            "DeadPoint operator+(const DeadPoint& left, const DeadPoint& right) {\n",
            "    return {live_op_helper(left.z + right.z)};\n",
            "}\n",
        ),
    )
    .unwrap();

    let main_cpp = workspace.path.join("main.cpp");
    fs::write(
        &main_cpp,
        concat!(
            "#include <algorithm>\n",
            "#include <iostream>\n",
            "#include <vector>\n",
            "#include \"ops_lib.hpp\"\n",
            "int main() {\n",
            "    std::vector<Point> pts{{3, 1}, {1, 2}};\n",
            "    std::sort(pts.begin(), pts.end());\n",
            "    std::cout << live_op_helper(pts[0].x) << ',' << pts[1].x << '\\n';\n",
            "    return 0;\n",
            "}\n",
        ),
    )
    .unwrap();

    let bundled = bundle_semantic(
        &inc,
        &main_cpp,
        BundleOptions {
            strategy: BundleStrategyKind::TreeSitter,
            ..BundleOptions::default()
        },
    );

    assert!(bundled.contains("struct Point"));
    assert!(bundled.contains("operator<("));
    assert!(!bundled.contains("operator+("));
    assert!(!bundled.contains("DeadPoint"));

    let stdout = compile_run(&workspace.path, "ops_prog", &bundled);
    assert_eq!(stdout, "2,3\n");
}

/// verifies `using ns::sym;` declarations are shaken individually and `using namespace ns;`
/// directives survive only for external namespaces or namespaces with live declarations.
#[test]
fn using_precision() {
    let workspace = TempWorkspace::new("argo_sem_using");
    let inc = workspace.path.join("inc");
    fs::create_dir_all(&inc).unwrap();

    fs::write(
        inc.join("using_lib.hpp"),
        concat!(
            "namespace algo {\n",
            "struct UsedType { int code; };\n",
            "struct UnusedHelper { int junk; };\n",
            "}\n",
            "namespace dead_ns {\n",
            "int dead_member() { return 1; }\n",
            "}\n",
            "using algo::UnusedHelper;\n",
            "using algo::UsedType;\n",
        ),
    )
    .unwrap();

    let main_cpp = workspace.path.join("main.cpp");
    fs::write(
        &main_cpp,
        concat!(
            "#include <iostream>\n",
            "#include \"using_lib.hpp\"\n",
            "using namespace std;\n",
            "using namespace dead_ns;\n",
            "int main() {\n",
            "    UsedType item{21};\n",
            "    cout << item.code << '\\n';\n",
            "    return 0;\n",
            "}\n",
        ),
    )
    .unwrap();

    let bundled = bundle_semantic(
        &inc,
        &main_cpp,
        BundleOptions {
            strategy: BundleStrategyKind::TreeSitter,
            ..BundleOptions::default()
        },
    );

    assert!(bundled.contains("using algo::UsedType;"));
    assert!(bundled.contains("struct UsedType"));
    assert!(bundled.contains("using namespace std;"));
    assert!(!bundled.contains("UnusedHelper"));
    assert!(!bundled.contains("dead_ns"));

    let stdout = compile_run(&workspace.path, "using_prog", &bundled);
    assert_eq!(stdout, "21\n");
}

/// verifies entry-file dead declarations are pruned by default while side-effect roots survive,
/// and `--keep-entry` preserves the entry body verbatim.
#[test]
fn entry_shaking() {
    let workspace = TempWorkspace::new("argo_sem_entry");
    let inc = workspace.path.join("inc");
    fs::create_dir_all(&inc).unwrap();

    fs::write(
        inc.join("empty_lib.hpp"),
        "int lib_unused() { return 0; }\n",
    )
    .unwrap();

    let main_cpp = workspace.path.join("main.cpp");
    fs::write(
        &main_cpp,
        concat!(
            "#include <iostream>\n",
            "#include \"empty_lib.hpp\"\n",
            "static_assert(sizeof(int) >= 4, \"32-bit int\");\n",
            "int entry_side_effect() { return 5; }\n",
            "int global_init = entry_side_effect();\n",
            "int dead_entry_helper() { return 404; }\n",
            "struct DeadEntryStruct { int field; };\n",
            "static int ctor_flag = 0;\n",
            "__attribute__((constructor)) void init_hook() { ctor_flag = 3; }\n",
            "int main() {\n",
            "    std::cout << global_init + ctor_flag << '\\n';\n",
            "    return 0;\n",
            "}\n",
        ),
    )
    .unwrap();

    let shaken = bundle_semantic(
        &inc,
        &main_cpp,
        BundleOptions {
            strategy: BundleStrategyKind::TreeSitter,
            ..BundleOptions::default()
        },
    );

    assert!(shaken.contains("static_assert"));
    assert!(shaken.contains("entry_side_effect"));
    assert!(shaken.contains("global_init"));
    assert!(shaken.contains("init_hook"));
    assert!(!shaken.contains("dead_entry_helper"));
    assert!(!shaken.contains("DeadEntryStruct"));
    assert!(!shaken.contains("lib_unused"));

    let stdout = compile_run(&workspace.path, "entry_shaken", &shaken);
    assert_eq!(stdout, "8\n");

    let kept = bundle_semantic(
        &inc,
        &main_cpp,
        BundleOptions {
            strategy: BundleStrategyKind::TreeSitter,
            keep_entry: true,
            ..BundleOptions::default()
        },
    );

    assert!(kept.contains("dead_entry_helper"));
    assert!(kept.contains("DeadEntryStruct"));

    let kept_out = compile_run(&workspace.path, "entry_kept", &kept);
    assert_eq!(kept_out, "8\n");
}

/// verifies conservative intra-class method pruning drops unused non-virtual methods and their
/// exclusive helpers while keeping called, ctor/dtor, field, virtual, and protocol members, and
/// `--keep-methods` disables pruning.
#[test]
fn class_methods() {
    let workspace = TempWorkspace::new("argo_sem_methods");
    let inc = workspace.path.join("inc");
    fs::create_dir_all(&inc).unwrap();

    fs::write(
        inc.join("class_lib.hpp"),
        concat!(
            "int dump_only_helper() { return 9999; }\n",
            "int query_helper(int val) { return val * 2; }\n",
            "struct Base {\n",
            "    virtual int tag() const { return 1; }\n",
            "    int base_keep() const { return 10; }\n",
            "    int base_drop() const { return 20; }\n",
            "    virtual ~Base() = default;\n",
            "};\n",
            "struct Box : Base {\n",
            "    int data_arr[2];\n",
            "    Box(int first, int second) : data_arr{first, second} {}\n",
            "    int tag() const override { return 2; }\n",
            "    const int* begin() const { return data_arr; }\n",
            "    const int* end() const { return data_arr + 2; }\n",
            "    int size() const { return 2; }\n",
            "    int query() const { return query_helper(internal_sum()) + base_keep(); }\n",
            "    int internal_sum() const { return data_arr[0] + data_arr[1]; }\n",
            "    int ptr_target() const { return data_arr[1]; }\n",
            "    int dump() const { return dump_only_helper(); }\n",
            "    int out_used() const;\n",
            "    int out_dead() const;\n",
            "};\n",
            "int Box::out_used() const { return data_arr[0]; }\n",
            "int Box::out_dead() const { return dump_only_helper(); }\n",
        ),
    )
    .unwrap();

    let main_cpp = workspace.path.join("main.cpp");
    fs::write(
        &main_cpp,
        concat!(
            "#include <iostream>\n",
            "#include \"class_lib.hpp\"\n",
            "int main() {\n",
            "    Box box(3, 4);\n",
            "    int (Box::*ptr_fn)() const = &Box::ptr_target;\n",
            "    int range_sum = 0;\n",
            "    for (int elem : box) range_sum += elem;\n",
            "    std::cout << box.query() << ',' << box.tag() << ',' << box.size() << ',' << range_sum << ',' << box.out_used() << ',' << (box.*ptr_fn)() << '\\n';\n",
            "    return 0;\n",
            "}\n",
        ),
    )
    .unwrap();

    let pruned = bundle_semantic(
        &inc,
        &main_cpp,
        BundleOptions {
            strategy: BundleStrategyKind::TreeSitter,
            ..BundleOptions::default()
        },
    );

    assert!(pruned.contains("struct Box"));
    assert!(pruned.contains("query()"));
    assert!(pruned.contains("internal_sum()"));
    assert!(pruned.contains("base_keep()"));
    assert!(!pruned.contains("base_drop()"));
    assert!(pruned.contains("ptr_target()"));
    assert!(pruned.contains("begin()"));
    assert!(pruned.contains("end()"));
    assert!(pruned.contains("size()"));
    assert!(pruned.contains("tag()"));
    assert!(pruned.contains("Box::out_used()"));
    assert!(!pruned.contains("dump()"));
    assert!(!pruned.contains("dump_only_helper"));
    assert!(!pruned.contains("Box::out_dead()"));

    let stdout = compile_run(&workspace.path, "methods_pruned", &pruned);
    assert_eq!(stdout, "24,2,2,7,3,4\n");

    let kept = bundle_semantic(
        &inc,
        &main_cpp,
        BundleOptions {
            strategy: BundleStrategyKind::TreeSitter,
            keep_methods: true,
            ..BundleOptions::default()
        },
    );

    assert!(kept.contains("dump()"));
    assert!(kept.contains("dump_only_helper"));
    assert!(kept.contains("Box::out_dead()"));

    let kept_out = compile_run(&workspace.path, "methods_kept", &kept);
    assert_eq!(kept_out, "24,2,2,7,3,4\n");
}

/// verifies C++20 concepts and explicit `std::hash<Point>` specializations survive when `Point`
/// is live while specializations for dead types are pruned.
#[test]
fn concepts_specs() {
    let workspace = TempWorkspace::new("argo_sem_concepts");
    let inc = workspace.path.join("inc");
    fs::create_dir_all(&inc).unwrap();

    fs::write(
        inc.join("concepts_lib.hpp"),
        concat!(
            "#include <cstddef>\n",
            "#include <functional>\n",
            "template <typename Type>\n",
            "concept HasX = requires(Type item) { item.x; };\n",
            "template <typename Type>\n",
            "concept DeadConcept = requires(Type item) { item.z; };\n",
            "struct Point {\n",
            "    int x;\n",
            "    bool operator==(const Point& other) const = default;\n",
            "};\n",
            "struct DeadPoint {\n",
            "    int z;\n",
            "};\n",
            "template <>\n",
            "struct std::hash<Point> {\n",
            "    std::size_t operator()(const Point& point) const noexcept {\n",
            "        return std::hash<int>{}(point.x);\n",
            "    }\n",
            "};\n",
            "template <>\n",
            "struct std::hash<DeadPoint> {\n",
            "    std::size_t operator()(const DeadPoint& point) const noexcept {\n",
            "        return std::hash<int>{}(point.z);\n",
            "    }\n",
            "};\n",
            "template <typename Type> requires HasX<Type>\n",
            "int read_x(const Type& val) { return val.x; }\n",
        ),
    )
    .unwrap();

    let main_cpp = workspace.path.join("main.cpp");
    fs::write(
        &main_cpp,
        concat!(
            "#include <iostream>\n",
            "#include <unordered_set>\n",
            "#include \"concepts_lib.hpp\"\n",
            "int main() {\n",
            "    std::unordered_set<Point> point_set;\n",
            "    Point item{7};\n",
            "    point_set.insert(item);\n",
            "    std::cout << read_x(item) << ',' << point_set.size() << '\\n';\n",
            "    return 0;\n",
            "}\n",
        ),
    )
    .unwrap();

    let bundled = bundle_semantic(
        &inc,
        &main_cpp,
        BundleOptions {
            strategy: BundleStrategyKind::TreeSitter,
            ..BundleOptions::default()
        },
    );

    assert!(bundled.contains("concept HasX"));
    assert!(bundled.contains("struct std::hash<Point>"));
    assert!(bundled.contains("read_x"));
    assert!(!bundled.contains("DeadConcept"));
    assert!(!bundled.contains("DeadPoint"));

    let stdout = compile_run(&workspace.path, "concepts_prog", &bundled);
    assert_eq!(stdout, "7,1\n");
}

/// checks whether `clang++` is available on `PATH` for Level 2 Clang integration tests.
fn has_clang() -> bool {
    ClangShaker::is_available("clang++")
}

/// verifies Level 2 Clang prunes same-arity overloads by parameter type along with dead
/// parameter types themselves.
#[test]
fn clang_type_overload() {
    if !has_clang() {
        return;
    }

    let workspace = TempWorkspace::new("argo_clang_overload");
    let inc = workspace.path.join("inc");
    fs::create_dir_all(&inc).unwrap();

    fs::write(
        inc.join("overload_lib.hpp"),
        concat!(
            "#include <iostream>\n",
            "struct Matrix {\n",
            "    int rows;\n",
            "    int cols;\n",
            "};\n",
            "void print_val(int value) {\n",
            "    std::cout << value << '\\n';\n",
            "}\n",
            "void print_val(const Matrix& mat) {\n",
            "    std::cout << mat.rows << 'x' << mat.cols << '\\n';\n",
            "}\n",
        ),
    )
    .unwrap();

    let main_cpp = workspace.path.join("main.cpp");
    fs::write(
        &main_cpp,
        concat!(
            "#include \"overload_lib.hpp\"\n",
            "int main() {\n",
            "    print_val(42);\n",
            "    return 0;\n",
            "}\n",
        ),
    )
    .unwrap();

    let bundled = bundle_semantic(
        &inc,
        &main_cpp,
        BundleOptions {
            strategy: BundleStrategyKind::Clang,
            ..BundleOptions::default()
        },
    );

    assert!(bundled.contains("void print_val(int value)"));
    assert!(!bundled.contains("const Matrix&"));
    assert!(!bundled.contains("struct Matrix"));

    let stdout = compile_run(&workspace.path, "clang_overload", &bundled);
    assert_eq!(stdout, "42\n");
}

/// verifies Level 2 Clang attributes `auto` deduced method calls to the exact class method
/// while pruning identically named methods on other classes and unused methods on the live class.
#[test]
fn clang_auto_methods() {
    if !has_clang() {
        return;
    }

    let workspace = TempWorkspace::new("argo_clang_auto");
    let inc = workspace.path.join("inc");
    fs::create_dir_all(&inc).unwrap();

    fs::write(
        inc.join("boxes.hpp"),
        concat!(
            "int unused_only_helper() { return 999; }\n",
            "struct BoxA {\n",
            "    int val;\n",
            "    int query() const { return val * 2; }\n",
            "    int unused() const { return unused_only_helper(); }\n",
            "};\n",
            "struct BoxB {\n",
            "    int val;\n",
            "    int query() const { return val * 3; }\n",
            "};\n",
            "BoxA make_box_a() { return BoxA{21}; }\n",
            "BoxB make_box_b() { return BoxB{10}; }\n",
        ),
    )
    .unwrap();

    let main_cpp = workspace.path.join("main.cpp");
    fs::write(
        &main_cpp,
        concat!(
            "#include <iostream>\n",
            "#include \"boxes.hpp\"\n",
            "int main() {\n",
            "    auto box = make_box_a();\n",
            "    std::cout << box.query() << '\\n';\n",
            "    return 0;\n",
            "}\n",
        ),
    )
    .unwrap();

    let bundled = bundle_semantic(
        &inc,
        &main_cpp,
        BundleOptions {
            strategy: BundleStrategyKind::Clang,
            ..BundleOptions::default()
        },
    );

    assert!(bundled.contains("struct BoxA"));
    assert!(bundled.contains("query()"));
    assert!(!bundled.contains("unused()"));
    assert!(!bundled.contains("unused_only_helper"));
    assert!(!bundled.contains("struct BoxB"));
    assert!(!bundled.contains("make_box_b"));

    let stdout = compile_run(&workspace.path, "clang_auto", &bundled);
    assert_eq!(stdout, "42\n");
}

/// verifies Level 2 Clang prunes dependent helpers in discarded `if constexpr` branches while
/// preserving phase-1 non-dependent helpers referenced in discarded branches.
#[test]
fn clang_if_constexpr() {
    if !has_clang() {
        return;
    }

    let workspace = TempWorkspace::new("argo_clang_constexpr");
    let inc = workspace.path.join("inc");
    fs::create_dir_all(&inc).unwrap();

    fs::write(
        inc.join("meta_lib.hpp"),
        concat!(
            "template <typename Type>\n",
            "int helper_phase1(Type val) { return static_cast<int>(val) + 5; }\n",
            "template <typename Type>\n",
            "int helper_phase2(Type val) { return static_cast<int>(val) + 12345; }\n",
            "template <typename Type>\n",
            "int compute(Type input) {\n",
            "    if constexpr (sizeof(Type) > 100) {\n",
            "        return helper_phase1(0) + helper_phase2(input);\n",
            "    } else {\n",
            "        return static_cast<int>(input) + 10;\n",
            "    }\n",
            "}\n",
        ),
    )
    .unwrap();

    let main_cpp = workspace.path.join("main.cpp");
    fs::write(
        &main_cpp,
        concat!(
            "#include <iostream>\n",
            "#include \"meta_lib.hpp\"\n",
            "int main() {\n",
            "    std::cout << compute(7) << '\\n';\n",
            "    return 0;\n",
            "}\n",
        ),
    )
    .unwrap();

    let bundled = bundle_semantic(
        &inc,
        &main_cpp,
        BundleOptions {
            strategy: BundleStrategyKind::Clang,
            ..BundleOptions::default()
        },
    );

    assert!(bundled.contains("int helper_phase1"));
    assert!(!bundled.contains("int helper_phase2"));
    assert!(!bundled.contains("12345"));

    let gcc_out = compile_run(&workspace.path, "clang_constexpr_gcc", &bundled);
    assert_eq!(gcc_out, "17\n");

    let clang_src = workspace.path.join("clang_constexpr_clang.cpp");
    let clang_bin = workspace.path.join("clang_constexpr_clang.out");
    fs::write(&clang_src, &bundled).unwrap();
    let compile_status = Command::new("clang++")
        .arg("-std=c++20")
        .arg(&clang_src)
        .arg("-o")
        .arg(&clang_bin)
        .output()
        .expect("failed to run clang++");
    assert!(
        compile_status.status.success(),
        "clang++ failed to compile bundle:\n{}\n{}",
        String::from_utf8_lossy(&compile_status.stderr),
        bundled
    );
    let run_out = Command::new(&clang_bin).output().unwrap();
    assert!(run_out.status.success());
    assert_eq!(String::from_utf8_lossy(&run_out.stdout), "17\n");
}

/// verifies `<bits/stdc++.h>` triggers Clang PCH creation in `cache_dir` and reuses it on
/// subsequent runs while producing a valid runnable bundle.
#[test]
fn clang_bits_pch() {
    if !has_clang() {
        return;
    }

    let workspace = TempWorkspace::new("argo_clang_pch");
    let inc = workspace.path.join("inc");
    let pch_cache = workspace.path.join("pch_cache");
    fs::create_dir_all(&inc).unwrap();

    fs::write(
        inc.join("bits_lib.hpp"),
        concat!(
            "#include <bits/stdc++.h>\n",
            "int live_sum(const std::vector<int>& nums) {\n",
            "    return std::accumulate(nums.begin(), nums.end(), 0);\n",
            "}\n",
            "int dead_bits_fn() { return 12345; }\n",
        ),
    )
    .unwrap();

    let main_cpp = workspace.path.join("main.cpp");
    fs::write(
        &main_cpp,
        concat!(
            "#include \"bits_lib.hpp\"\n",
            "int main() {\n",
            "    std::vector<int> vals{2, 4, 6};\n",
            "    std::cout << live_sum(vals) << '\\n';\n",
            "    return 0;\n",
            "}\n",
        ),
    )
    .unwrap();

    let resolver = Resolver::new(vec![inc]);
    let config = ClangConfig {
        compiler: String::from("clang++"),
        std_version: 20,
        cache_dir: Some(pch_cache.clone()),
    };
    let mut shaker = ClangShaker::with_options(ShakeOptions::default(), config.clone());
    let first_bundle = shaker
        .bundle(&main_cpp, &resolver)
        .expect("cold PCH Clang bundle should succeed");

    let mut pch_files = Vec::new();
    for entry in fs::read_dir(&pch_cache).unwrap().flatten() {
        let candidate = entry.path().join("stdc++.h.pch");
        if candidate.is_file() {
            pch_files.push(candidate);
        }
    }
    assert_eq!(pch_files.len(), 1, "expected one cached stdc++.h.pch");
    let first_mtime = fs::metadata(&pch_files[0]).unwrap().modified().unwrap();

    let mut warm_shaker = ClangShaker::with_options(ShakeOptions::default(), config);
    let second_bundle = warm_shaker
        .bundle(&main_cpp, &resolver)
        .expect("warm PCH Clang bundle should succeed");
    let second_mtime = fs::metadata(&pch_files[0]).unwrap().modified().unwrap();

    assert_eq!(first_mtime, second_mtime);
    assert_eq!(first_bundle, second_bundle);
    assert!(first_bundle.contains("#include <bits/stdc++.h>"));
    assert!(first_bundle.contains("live_sum"));
    assert!(!first_bundle.contains("dead_bits_fn"));

    let stdout = compile_run(&workspace.path, "clang_pch_prog", &first_bundle);
    assert_eq!(stdout, "12\n");
}

/// verifies `--strip-local` creates a stripped mirror before Clang AST parsing so `#ifdef LOCAL`
/// debug headers and calls never enter the bundle.
#[test]
fn clang_strip_local() {
    if !has_clang() {
        return;
    }

    let workspace = TempWorkspace::new("argo_clang_local");
    let inc = workspace.path.join("inc");
    fs::create_dir_all(&inc).unwrap();

    fs::write(
        inc.join("debug_only.hpp"),
        "void debug_dump(int val) { (void)val; }\n",
    )
    .unwrap();
    fs::write(
        inc.join("math_lib.hpp"),
        concat!(
            "int add_one(int val) { return val + 1; }\n",
            "int local_helper(int val) { return val * 10; }\n",
        ),
    )
    .unwrap();

    let main_cpp = workspace.path.join("main.cpp");
    fs::write(
        &main_cpp,
        concat!(
            "#include <iostream>\n",
            "#include \"math_lib.hpp\"\n",
            "#ifdef LOCAL\n",
            "#include \"debug_only.hpp\"\n",
            "#endif\n",
            "int main() {\n",
            "    int ans = add_one(9);\n",
            "#ifdef LOCAL\n",
            "    debug_dump(local_helper(ans));\n",
            "#endif\n",
            "    std::cout << ans << '\\n';\n",
            "    return 0;\n",
            "}\n",
        ),
    )
    .unwrap();

    let bundled = bundle_semantic(
        &inc,
        &main_cpp,
        BundleOptions {
            strategy: BundleStrategyKind::Clang,
            strip_local: true,
            ..BundleOptions::default()
        },
    );

    assert!(bundled.contains("add_one"));
    assert!(!bundled.contains("debug_dump"));
    assert!(!bundled.contains("local_helper"));
    assert!(!bundled.contains("LOCAL"));

    let stdout = compile_run(&workspace.path, "clang_local_prog", &bundled);
    assert_eq!(stdout, "10\n");
}

/// verifies missing `clang++` returns an actionable error by default and falls back cleanly to
/// `tree-sitter` under `--fallback` or `--strategy auto`.
#[test]
fn clang_missing_fallback() {
    let workspace = TempWorkspace::new("argo_clang_missing");
    let inc = workspace.path.join("inc");
    fs::create_dir_all(&inc).unwrap();

    fs::write(
        inc.join("lib.hpp"),
        "int keep_me() { return 7; }\nint drop_me() { return 9; }\n",
    )
    .unwrap();
    let main_cpp = workspace.path.join("main.cpp");
    fs::write(
        &main_cpp,
        concat!(
            "#include <iostream>\n",
            "#include \"lib.hpp\"\n",
            "int main() {\n",
            "    std::cout << keep_me() << '\\n';\n",
            "    return 0;\n",
            "}\n",
        ),
    )
    .unwrap();

    let bundler = Bundler::new(vec![inc]);
    let config = Configuration {
        bundle: BundleConfig {
            clang_compiler: Some(String::from("definitely-missing-clang-argonaut")),
            ..BundleConfig::default()
        },
        ..Configuration::default()
    };

    let err = bundler
        .bundle_configured(
            &main_cpp,
            &BundleOptions {
                strategy: BundleStrategyKind::Clang,
                fallback: false,
                ..BundleOptions::default()
            },
            &config,
        )
        .unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("--strategy tree-sitter"));
    assert!(msg.contains("argo doctor"));

    let fb_bundle = bundler
        .bundle_configured(
            &main_cpp,
            &BundleOptions {
                strategy: BundleStrategyKind::Clang,
                fallback: true,
                ..BundleOptions::default()
            },
            &config,
        )
        .expect("fallback should succeed with tree-sitter");
    assert!(fb_bundle.contains("keep_me"));
    assert!(!fb_bundle.contains("drop_me"));

    let auto_bundle = bundler
        .bundle_configured(
            &main_cpp,
            &BundleOptions {
                strategy: BundleStrategyKind::Auto,
                ..BundleOptions::default()
            },
            &config,
        )
        .expect("auto should fall back to tree-sitter");
    assert!(auto_bundle.contains("keep_me"));
    assert!(!auto_bundle.contains("drop_me"));
}

/// verifies nested type aliases (`iterator`, `value_type`) inside unrelated dead classes are not
/// indexed globally and `std::vector<int>::iterator` never resurrects dead containers under Clang.
#[test]
fn clang_nested_isolation() {
    if !has_clang() {
        return;
    }

    let workspace = TempWorkspace::new("argo_clang_nested");
    let inc = workspace.path.join("inc");
    fs::create_dir_all(&inc).unwrap();

    fs::write(
        inc.join("containers.hpp"),
        concat!(
            "namespace lib {\n",
            "template <typename Type>\n",
            "class LiveVec {\n",
            "public:\n",
            "    using iterator = Type*;\n",
            "    using value_type = Type;\n",
            "    Type data[4]{};\n",
            "    iterator begin() { return data; }\n",
            "};\n",
            "template <typename Type>\n",
            "class DeadList {\n",
            "public:\n",
            "    using iterator = Type*;\n",
            "    using value_type = Type;\n",
            "    struct Entry { Type item; };\n",
            "    int dead_marker = 99999;\n",
            "};\n",
            "struct DeadMap {\n",
            "    using iterator = int*;\n",
            "    using value_type = int;\n",
            "    int map_marker = 88888;\n",
            "};\n",
            "}\n",
        ),
    )
    .unwrap();

    let main_cpp = workspace.path.join("main.cpp");
    fs::write(
        &main_cpp,
        concat!(
            "#include <iostream>\n",
            "#include <vector>\n",
            "#include \"containers.hpp\"\n",
            "int main() {\n",
            "    std::vector<int> std_vec{5, 6};\n",
            "    std::vector<int>::iterator std_it = std_vec.begin();\n",
            "    lib::LiveVec<int> vec_obj;\n",
            "    lib::LiveVec<int>::iterator live_it = vec_obj.begin();\n",
            "    *live_it = *std_it;\n",
            "    std::cout << vec_obj.data[0] << '\\n';\n",
            "    return 0;\n",
            "}\n",
        ),
    )
    .unwrap();

    let bundled = bundle_semantic(
        &inc,
        &main_cpp,
        BundleOptions {
            strategy: BundleStrategyKind::Clang,
            ..BundleOptions::default()
        },
    );

    assert!(bundled.contains("class LiveVec"));
    assert!(!bundled.contains("DeadList"));
    assert!(!bundled.contains("DeadMap"));
    assert!(!bundled.contains("99999"));
    assert!(!bundled.contains("88888"));

    let stdout = compile_run(&workspace.path, "clang_nested_prog", &bundled);
    assert_eq!(stdout, "5\n");
}

/// verifies Clang prunes uncalled constructors/`operator=` on class templates while keeping
/// phase-1 non-dependent methods (`clear()`) called by live template methods.
#[test]
fn clang_template_phase1() {
    if !has_clang() {
        return;
    }

    let workspace = TempWorkspace::new("argo_clang_phase1");
    let inc = workspace.path.join("inc");
    fs::create_dir_all(&inc).unwrap();

    fs::write(
        inc.join("vec_tmpl.hpp"),
        concat!(
            "int uncalled_helper() { return 54321; }\n",
            "template <typename Type>\n",
            "class MiniVec {\n",
            "    Type data[4]{};\n",
            "    int count = 0;\n",
            "    void clear() { count = 0; }\n",
            "public:\n",
            "    MiniVec() = default;\n",
            "    explicit MiniVec(int init_count) : count(init_count) {}\n",
            "    MiniVec& operator=(const MiniVec& other) {\n",
            "        count = other.count + uncalled_helper();\n",
            "        return *this;\n",
            "    }\n",
            "    void push_val(Type item) { data[count++] = item; }\n",
            "    void reset_all() { clear(); }\n",
            "    int len() const { return count; }\n",
            "};\n",
        ),
    )
    .unwrap();

    let main_cpp = workspace.path.join("main.cpp");
    fs::write(
        &main_cpp,
        concat!(
            "#include <iostream>\n",
            "#include \"vec_tmpl.hpp\"\n",
            "int main() {\n",
            "    MiniVec<int> vec(2);\n",
            "    vec.reset_all();\n",
            "    vec.push_val(9);\n",
            "    std::cout << vec.len() << '\\n';\n",
            "    return 0;\n",
            "}\n",
        ),
    )
    .unwrap();

    let bundled = bundle_semantic(
        &inc,
        &main_cpp,
        BundleOptions {
            strategy: BundleStrategyKind::Clang,
            ..BundleOptions::default()
        },
    );

    assert!(bundled.contains("class MiniVec"));
    assert!(bundled.contains("void clear()"));
    assert!(bundled.contains("void reset_all()"));
    assert!(bundled.contains("void push_val("));
    assert!(!bundled.contains("operator=("));
    assert!(!bundled.contains("uncalled_helper"));
    assert!(!bundled.contains("54321"));

    let stdout = compile_run(&workspace.path, "clang_phase1_prog", &bundled);
    assert_eq!(stdout, "1\n");
}

/// verifies header setup and global `operator new`/`delete` macros expand, retain transitive
/// targets, and prune unrelated headers cleanly under both Tree-sitter and Clang.
#[test]
fn macro_expansion_roots() {
    let workspace = TempWorkspace::new("argo_macro_roots");
    let inc = workspace.path.join("inc");
    fs::create_dir_all(&inc).unwrap();

    fs::write(
        inc.join("dead_mod.hpp"),
        concat!(
            "namespace lib::dead {\n",
            "int unused_secret() { return 77777; }\n",
            "}\n",
        ),
    )
    .unwrap();

    fs::write(
        inc.join("setup_lib.hpp"),
        concat!(
            "#include <cstdlib>\n",
            "#include <new>\n",
            "#include \"dead_mod.hpp\"\n",
            "namespace lib {\n",
            "namespace arena {\n",
            "inline bool is_active = false;\n",
            "inline void* alloc_mem(std::size_t bytes) {\n",
            "    return std::malloc(bytes);\n",
            "}\n",
            "inline void free_mem(void* ptr) noexcept {\n",
            "    std::free(ptr);\n",
            "}\n",
            "}\n",
            "namespace io {\n",
            "inline int read_magic() { return 41; }\n",
            "inline int bonus_val() { return 1; }\n",
            "}\n",
            "}\n",
            "#define SETUP_MAC \\\n",
            "    using namespace lib; \\\n",
            "    using lib::io::read_magic; \\\n",
            "    using lib::io::bonus_val;\n",
            "#define MAKE_ARENA_MAC \\\n",
            "    void* operator new(std::size_t bytes) { \\\n",
            "        if (lib::arena::is_active) return lib::arena::alloc_mem(bytes); \\\n",
            "        return std::malloc(bytes); \\\n",
            "    } \\\n",
            "    void operator delete(void* ptr) noexcept { \\\n",
            "        lib::arena::free_mem(ptr); \\\n",
            "    }\n",
        ),
    )
    .unwrap();

    let main_cpp = workspace.path.join("main.cpp");
    fs::write(
        &main_cpp,
        concat!(
            "#include <iostream>\n",
            "#include \"setup_lib.hpp\"\n",
            "SETUP_MAC\n",
            "MAKE_ARENA_MAC\n",
            "int main() {\n",
            "    arena::is_active = true;\n",
            "    int* boxed = new int(read_magic() + bonus_val());\n",
            "    std::cout << *boxed << '\\n';\n",
            "    delete boxed;\n",
            "    return 0;\n",
            "}\n",
        ),
    )
    .unwrap();

    let ts_bundle = bundle_semantic(
        &inc,
        &main_cpp,
        BundleOptions {
            strategy: BundleStrategyKind::TreeSitter,
            ..BundleOptions::default()
        },
    );
    assert!(ts_bundle.contains("SETUP_MAC"));
    assert!(ts_bundle.contains("MAKE_ARENA_MAC"));
    assert!(ts_bundle.contains("read_magic"));
    assert!(ts_bundle.contains("alloc_mem"));
    assert!(!ts_bundle.contains("unused_secret"));
    assert!(!ts_bundle.contains("77777"));
    let ts_out = compile_run(&workspace.path, "macro_roots_ts", &ts_bundle);
    assert_eq!(ts_out, "42\n");

    if has_clang() {
        let clang_bundle = bundle_semantic(
            &inc,
            &main_cpp,
            BundleOptions {
                strategy: BundleStrategyKind::Clang,
                ..BundleOptions::default()
            },
        );
        assert!(clang_bundle.contains("SETUP_MAC"));
        assert!(clang_bundle.contains("MAKE_ARENA_MAC"));
        assert!(clang_bundle.contains("read_magic"));
        assert!(clang_bundle.contains("alloc_mem"));
        assert!(!clang_bundle.contains("unused_secret"));
        assert!(!clang_bundle.contains("77777"));
        let clang_out = compile_run(&workspace.path, "macro_roots_clang", &clang_bundle);
        assert_eq!(clang_out, "42\n");
    }
}

/// verifies helper functions called solely inside a lambda passed to `std::sort` survive
/// under Level 2 Clang.
#[test]
fn clang_lambda_capture() {
    if !has_clang() {
        return;
    }

    let workspace = TempWorkspace::new("argo_clang_lambda");
    let inc = workspace.path.join("inc");
    fs::create_dir_all(&inc).unwrap();

    fs::write(
        inc.join("lambda_lib.hpp"),
        concat!(
            "int cmp_key(int val) { return val % 10; }\n",
            "int dead_key(int val) { return val * 100; }\n",
        ),
    )
    .unwrap();

    let main_cpp = workspace.path.join("main.cpp");
    fs::write(
        &main_cpp,
        concat!(
            "#include <algorithm>\n",
            "#include <iostream>\n",
            "#include <vector>\n",
            "#include \"lambda_lib.hpp\"\n",
            "int main() {\n",
            "    std::vector<int> nums{23, 11, 32};\n",
            "    std::sort(nums.begin(), nums.end(), [](int left, int right) {\n",
            "        return cmp_key(left) < cmp_key(right);\n",
            "    });\n",
            "    std::cout << nums[0] << ',' << nums[1] << ',' << nums[2] << '\\n';\n",
            "    return 0;\n",
            "}\n",
        ),
    )
    .unwrap();

    let bundled = bundle_semantic(
        &inc,
        &main_cpp,
        BundleOptions {
            strategy: BundleStrategyKind::Clang,
            ..BundleOptions::default()
        },
    );

    assert!(bundled.contains("cmp_key"));
    assert!(!bundled.contains("dead_key"));

    let stdout = compile_run(&workspace.path, "clang_lambda_prog", &bundled);
    assert_eq!(stdout, "11,32,23\n");
}
