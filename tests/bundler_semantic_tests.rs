// author: Walter Linhares
// created: 2026-12-20
// modified: 2026-12-20

mod common;

use argonaut::bundler::{BundleOptions, BundleStrategyKind, Bundler};
use argonaut::config::settings::Configuration;
use common::{TempWorkspace, compile_run};
use std::fs;
use std::path::Path;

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
