//! Dual-backend native acceptance, soundness, and benchmark tests for G10.10
//! Domain-Erased Generic Code Sharing:
//! - Native 16-scope generic sharing (`<@w>`, placing `<@w>`, `<T>`, `Vec<Node@w>`, `Wrapper<@w>`)
//! - Compact `: u32` and `: u16` scope sharing within repr without ever conflating reprs
//! - Aliasing-equivalence preservation (`f<@s1, @s2>` vs `f<@s1, @s1>`) + `-O2` TBAA soundness
//! - Different trait witnesses and different `Drop` impls never merged
//! - 32-scope A/B measurement of IR function count, compile time, and stripped binary size

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;
use zil_base::{FileId, ModuleId, ResultCategory, SourceUnit};
use zil_driver::{
    CodegenOptions, CompilationSession, CompileOptions, NativeBackend, Optimization, Stage,
};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("zil-gen-share-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn backend_configs() -> Vec<(&'static str, NativeBackend, Optimization)> {
    let mut configs = vec![
        ("clang-o0", NativeBackend::Clang, Optimization::O0),
        ("clang-o2", NativeBackend::Clang, Optimization::O2),
    ];
    if cfg!(feature = "llvm-api") {
        configs.push(("llvmapi-o0", NativeBackend::LlvmApi, Optimization::O0));
        configs.push(("llvmapi-o2", NativeBackend::LlvmApi, Optimization::O2));
    }
    configs
}

fn lower_verify_and_emit_ir(
    label: &str,
    src: &str,
    limits: zil_typeck::Limits,
) -> (zil_typeck::Lowered, String) {
    let unit = SourceUnit::new(FileId(0), ModuleId(0), format!("{label}.zil"), src);
    let parsed = zil_syntax::parse(&unit)
        .into_result()
        .unwrap_or_else(|d| panic!("parse failed for {label}: {d:?}"));
    let lowered = zil_typeck::lower_module(&parsed, limits)
        .unwrap_or_else(|d| panic!("lower_module failed for {label}: {d:?}"));
    let cert = zil_solve::solve_module(&lowered.module, zil_solve::Budget { steps: 600_000 })
        .unwrap_or_else(|e| panic!("solve failed for {label}: {e:?}"));
    let verified = zil_check::check_module(
        lowered.module.clone(),
        &cert,
        zil_check::CheckBudget { steps: 600_000 },
    )
    .unwrap_or_else(|e| panic!("check failed for {label}: {e:?}"));
    let ir = zil_backend_llvm::emit_verified_body(&verified, true)
        .unwrap_or_else(|e| panic!("emit_verified_body failed for {label}: {e:?}"));
    zil_backend_llvm::build_structured_module(
        &ir,
        &zil_base::TargetProfile::host_llvm().triple,
        "test-fp",
    )
    .unwrap_or_else(|e| panic!("build_structured_module failed for {label}: {e:?}"));
    (lowered, ir)
}

fn count_llvm_defines_matching(ir: &str, needle: &str) -> usize {
    ir.lines()
        .filter(|line| line.starts_with("define ") && line.contains(needle))
        .count()
}

fn count_all_llvm_defines(ir: &str) -> usize {
    ir.lines()
        .filter(|line| line.starts_with("define "))
        .count()
}

fn run_dual_native(dir: &Path, label: &str, src: &str, expected_exit: i32) {
    let entry = dir.join(format!("{label}.zil"));
    std::fs::write(&entry, src).expect("write source");

    for (cfg_label, backend, opt) in backend_configs() {
        let exe = dir.join(format!(
            "{label}_{cfg_label}{}",
            std::env::consts::EXE_SUFFIX
        ));
        let mut session = CompilationSession::new();
        let opts = CompileOptions {
            stop_after: Stage::Build,
            optimization: opt,
            backend,
            output: Some(exe.clone()),
            codegen: CodegenOptions { units: 1, jobs: 1 },
            ..CompileOptions::default()
        };
        let report = session.compile_path(&entry, &opts);
        assert_eq!(
            report.status,
            ResultCategory::Success,
            "build failed for {label} ({cfg_label}): {:?}",
            report.diagnostics
        );
        let status = Command::new(&exe)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .status()
            .unwrap_or_else(|e| panic!("failed to run {}: {e}", exe.display()));
        assert_eq!(
            status.code(),
            Some(expected_exit),
            "unexpected exit code for {label} ({cfg_label})"
        );
    }
}

fn build_n_scope_source(n: usize) -> (String, i32) {
    let mut s = String::new();
    s.push_str(
        r#"
struct Node {
    val: i64,
    next: Node@?,
}

struct Wrapper<@w> {
    node: Node@w,
    bias: i64,
}

impl<@w> Wrapper<@w> {
    fn weighted(self: Self) -> i64 {
        return self.node.val + self.bias;
    }
}

fn push_node<@w>(head: Node@w?, v: i64) -> Node@w {
    return Node { val: v, next: head }@w;
}

fn sum_chain<@w>(start: Node@w?) -> i64 {
    var cur = start;
    var acc: i64 = 0;
    while true {
        cur match {
            Option.Some(n) => {
                acc = acc + n.val;
                cur = n.next;
            }
            Option.None() => { break; }
        };
    }
    return acc;
}

fn bump_node<@w>(n: Node@w, d: i64) -> i64 {
    n.val = n.val + d;
    return n.val;
}

fn id_generic<T>(x: T) -> T {
    return x;
}

fn vec_len_generic<T>(v: Vec<T>) -> i64 {
    return i64(v.len());
}

fn wrap_pass<T>(w: T) -> T {
    return w;
}

"#,
    );

    for i in 0..n {
        s.push_str(&format!("struct @Scope{i} {{\n    head: Node@?,\n}}\n"));
    }

    // Generic multi-scope worker taking 16 (or `n` in chunks of 8) distinct scope parameters
    // to exercise `<T>` instantiations with `ScopePtr { scope: Some(0..k) }`,
    // `Vec<Node@s_k>`, and `Wrapper<@s_k>`.
    let chunk = n.min(16);
    s.push_str("\nfn process_chunk<");
    for i in 0..chunk {
        if i > 0 {
            s.push_str(", ");
        }
        s.push_str(&format!("@s{i}"));
    }
    s.push_str(">(");
    for i in 0..chunk {
        if i > 0 {
            s.push_str(", ");
        }
        s.push_str(&format!("n{i}: Node@s{i}"));
    }
    s.push_str(") -> i64 {\n    var total: i64 = 0;\n");
    for i in 0..chunk {
        s.push_str(&format!(
            "    let a{i}: Node@s{i} = id_generic(n{i});\n\
             \x20   let b{i}: i64 = bump_node(a{i}, 1);\n\
             \x20   var v{i}: Vec<Node@s{i}> = Vec.new();\n\
             \x20   v{i}.push(a{i});\n\
             \x20   let len{i}: i64 = vec_len_generic(v{i});\n\
             \x20   let w{i}: Wrapper<@s{i}> = wrap_pass(Wrapper {{ node: a{i}, bias: len{i} }});\n\
             \x20   total = total + b{i} + w{i}.weighted();\n"
        ));
    }
    s.push_str("    return total;\n}\n\nfn main() -> i32 {\n    var acc: i64 = 0;\n");
    for i in 0..n {
        let base_val = (i as i64 % 7) + 1;
        s.push_str(&format!(
            "    var s{i} = Scope{i} {{ head: Option.None }};\n\
             \x20   let h{i}_a = Node {{ val: {base_val}, next: Option.None }}@s{i};\n\
             \x20   let h{i}_b = push_node(Option.Some(h{i}_a), 2);\n\
             \x20   s{i}.head = Option.Some(h{i}_b);\n\
             \x20   acc = acc + sum_chain(s{i}.head);\n"
        ));
    }
    // Invoke process_chunk across every chunk of `chunk` distinct scopes.
    let mut start = 0;
    while start + chunk <= n {
        s.push_str("    acc = acc + process_chunk(");
        for j in 0..chunk {
            if j > 0 {
                s.push_str(", ");
            }
            s.push_str(&format!("h{}_b", start + j));
        }
        s.push_str(");\n");
        start += chunk;
    }
    s.push_str("    return i32(acc % 127);\n}\n");

    // Compute exact expected exit code independently in Rust.
    let mut expected: i64 = 0;
    for i in 0..n {
        let base_val = (i as i64 % 7) + 1;
        // sum_chain: h_b (2) + h_a (base_val)
        expected += 2 + base_val;
    }
    let chunks = n / chunk;
    for _ in 0..chunks {
        for _ in 0..chunk {
            // bump_node(h_b, 1): h_b.val becomes 3, b = 3
            // len = 1, weighted = 3 + 1 = 4, total += 3 + 4 = 7
            expected += 7;
        }
    }
    (s, (expected % 127) as i32)
}

// ============================================================================
// 1. Positive sharing test: 16 distinct native scopes -> 1 shared definition
// ============================================================================

#[test]
fn native_16_scopes_generic_sharing_emits_single_definition_dual_native() {
    let dir = temp_dir("native_16_scopes");
    let (src, expected_exit) = build_n_scope_source(16);

    let (lowered, ir) =
        lower_verify_and_emit_ir("native_16_scopes", &src, zil_typeck::Limits::default());

    assert!(
        lowered.mono_shared_hits >= 60,
        "expected substantial generic sharing hits across 16 scopes, got {}",
        lowered.mono_shared_hits
    );

    // Every generic helper/method must compile to EXACTLY 1 LLVM function definition,
    // NOT 16 duplicates!
    for fn_stem in [
        "push_node",
        "sum_chain",
        "bump_node",
        "weighted",
        "id_generic",
        "vec_len_generic",
        "wrap_pass",
    ] {
        let count = count_llvm_defines_matching(&ir, fn_stem);
        assert_eq!(
            count, 1,
            "expected EXACTLY 1 shared LLVM definition matching `{fn_stem}` across 16 native scopes, got {count}"
        );
    }

    run_dual_native(&dir, "native_16_scopes", &src, expected_exit);
}

// ============================================================================
// 2. Positive sharing test: Compact `: u32` and `: u16` scopes share within
//    representation and NEVER conflate Native vs U32 vs U16
// ============================================================================

#[test]
fn compact_u32_and_u16_scopes_share_within_repr_and_never_conflate_dual_native() {
    let dir = temp_dir("compact_repr_share");
    let src = r#"
struct Node {
    val: i64,
    next: Node@?,
}

struct @Nat0 { head: Node@?, }
struct @Nat1 { head: Node@?, }
struct @Nat2 { head: Node@?, }
struct @Nat3 { head: Node@?, }

struct @C32_0: u32 { head: Node@?, }
struct @C32_1: u32 { head: Node@?, }
struct @C32_2: u32 { head: Node@?, }
struct @C32_3: u32 { head: Node@?, }

struct @C16_0: u16 { head: Node@?, }
struct @C16_1: u16 { head: Node@?, }
struct @C16_2: u16 { head: Node@?, }
struct @C16_3: u16 { head: Node@?, }

fn make_node<@w>(v: i64) -> Node@w {
    return Node { val: v, next: Option.None }@w;
}

fn sum_chain<@w>(start: Node@w?) -> i64 {
    var cur = start;
    var acc: i64 = 0;
    while true {
        cur match {
            Option.Some(n) => {
                acc = acc + n.val;
                cur = n.next;
            }
            Option.None() => { break; }
        };
    }
    return acc;
}

fn id_generic<T>(x: T) -> T {
    return x;
}

fn roundtrip_4<@a, @b, @c, @d>(n0: Node@a, n1: Node@b, n2: Node@c, n3: Node@d) -> i64 {
    let r0: Node@a = id_generic(n0);
    let r1: Node@b = id_generic(n1);
    let r2: Node@c = id_generic(n2);
    let r3: Node@d = id_generic(n3);
    return r0.val + r1.val + r2.val + r3.val;
}

fn main() -> i32 {
    var n0 = Nat0 { head: Option.None };
    var n1 = Nat1 { head: Option.None };
    var n2 = Nat2 { head: Option.None };
    var n3 = Nat3 { head: Option.None };
    let np0 = make_node.<@n0>(1);
    let np1 = make_node.<@n1>(2);
    let np2 = make_node.<@n2>(3);
    let np3 = make_node.<@n3>(4);

    var c0 = C32_0 { head: Option.None };
    var c1 = C32_1 { head: Option.None };
    var c2 = C32_2 { head: Option.None };
    var c3 = C32_3 { head: Option.None };
    let cp0 = make_node.<@c0>(2);
    let cp1 = make_node.<@c1>(2);
    let cp2 = make_node.<@c2>(2);
    let cp3 = make_node.<@c3>(2);

    var u0 = C16_0 { head: Option.None };
    var u1 = C16_1 { head: Option.None };
    var u2 = C16_2 { head: Option.None };
    var u3 = C16_3 { head: Option.None };
    let up0 = make_node.<@u0>(1);
    let up1 = make_node.<@u1>(1);
    let up2 = make_node.<@u2>(1);
    let up3 = make_node.<@u3>(1);

    let s_nat = sum_chain(Option.Some(np0)) + sum_chain(Option.Some(np1)) +
        sum_chain(Option.Some(np2)) + sum_chain(Option.Some(np3));
    let s_u32 = sum_chain(Option.Some(cp0)) + sum_chain(Option.Some(cp1)) +
        sum_chain(Option.Some(cp2)) + sum_chain(Option.Some(cp3));
    let s_u16 = sum_chain(Option.Some(up0)) + sum_chain(Option.Some(up1)) +
        sum_chain(Option.Some(up2)) + sum_chain(Option.Some(up3));

    let rt = roundtrip_4(np0, np1, np2, np3) +
        roundtrip_4(cp0, cp1, cp2, cp3) +
        roundtrip_4(up0, up1, up2, up3);

    // s_nat = 10, s_u32 = 8, s_u16 = 4 -> 22; rt = 22 -> 44 - 2 = 42
    return i32(s_nat + s_u32 + s_u16 + rt - 2);
}
"#;

    let (lowered, ir) =
        lower_verify_and_emit_ir("compact_repr_share", src, zil_typeck::Limits::default());
    assert!(
        lowered.mono_shared_hits >= 25,
        "expected sharing hits across native/u32/u16 scopes, got {}",
        lowered.mono_shared_hits
    );

    // Exactly 3 representations (1 native + 1 u32 + 1 u16), NEVER 12 and NEVER 1!
    for fn_stem in ["make_node", "sum_chain", "id_generic", "roundtrip_4"] {
        let count = count_llvm_defines_matching(&ir, fn_stem);
        assert_eq!(
            count, 3,
            "expected EXACTLY 3 LLVM definitions (native + u32 + u16) for `{fn_stem}`, got {count}"
        );
    }

    // Verify u32 and u16 specialized symbols exist distinctly in LLVM IR.
    assert!(
        ir.contains("sum_chain") && ir.contains("sa_u32") && ir.contains("sa_u16"),
        "expected distinct native, sa_u32, and sa_u16 symbols in LLVM IR"
    );

    run_dual_native(&dir, "compact_repr_share", src, 42);
}

// ============================================================================
// 3. Aliasing-equivalence negative/soundness test: `f<@a, @b>` vs `f<@a, @a>`
//    and `-O2` TBAA soundness under aliased handle mutation
// ============================================================================

#[test]
fn aliasing_equivalence_preserves_distinct_vs_aliased_scopes_and_tbaa_soundness_at_o2() {
    let dir = temp_dir("aliasing_eq_o2");
    let src = r#"
struct Boxed<@w> {
    val: i64,
    tag: i64,
}

struct @S1 { marker: i64, }
struct @S2 { marker: i64, }
struct @S3 { marker: i64, }
struct @S4 { marker: i64, }

// When `@a` and `@b` are aliased (`p1 == p2`), writing `p2.*.val` MUST be visible
// to the subsequent load `p1.*.val` even under `-O2` TBAA!
fn mutate_pair<@a, @b>(p1: Boxed<@a>@a, p2: Boxed<@b>@b, delta: i64) -> i64 {
    let before: i64 = p1.*.val;
    p2.*.val = before + delta;
    return p1.*.val;
}

fn pick_second<T, U>(a: T, b: U) -> U {
    let _keep = a;
    return b;
}

fn forward_pair<@x, @y>(p1: Boxed<@x>@x, p2: Boxed<@y>@y) -> i64 {
    // Distinct call `(x, y)` and swapped `(y, x)` share 1 `pick_second`,
    // while aliased `(x, x)` stays distinct from `(x, y)`.
    let r1 = pick_second(p1, p2);
    let r2 = pick_second(p2, p1);
    let r3 = pick_second(p1, p1);
    return r1.*.tag + r2.*.tag + r3.*.tag;
}

fn main() -> i32 {
    var s1 = S1 { marker: 1 };
    var s2 = S2 { marker: 2 };
    var s3 = S3 { marker: 3 };
    var s4 = S4 { marker: 4 };

    let b1: Boxed<@s1>@s1 = Boxed { val: 10, tag: 1 }@s1;
    let b2: Boxed<@s2>@s2 = Boxed { val: 20, tag: 2 }@s2;
    let b3: Boxed<@s3>@s3 = Boxed { val: 5, tag: 3 }@s3;
    let b4: Boxed<@s4>@s4 = Boxed { val: 7, tag: 4 }@s4;

    // Two distinct-scope calls: MUST share 1 `mutate_pair` instance (`eq = [0, 1]`).
    let d1 = mutate_pair(b1, b2, 3);   // b2.val = 13, returns b1.val = 10
    let d2 = mutate_pair(b3, b4, 4);   // b4.val = 9, returns b3.val = 5

    // Two aliased-scope calls: MUST get a SEPARATE `$seq_0_0` instance (`eq = [0, 0]`)
    // and share it between `@s1` and `@s2`!
    // Under `-O2`, TBAA MUST NOT forward stale `before` past `p2.*.val = before + delta`.
    let a1 = mutate_pair(b1, b1, 7);   // b1.val = 17, returns 17
    let a2 = mutate_pair(b2, b2, -8);  // b2.val = 13 - 8 = 5, returns 5

    // forward_pair with distinct scopes: r1.tag(2) + r2.tag(1) + r3.tag(1) = 4
    let fp = forward_pair(b1, b2);

    // d1(10) + d2(5) + a1(17) + a2(5) + fp(4) + 1 = 42
    return i32(d1 + d2 + a1 + a2 + fp + 1);
}
"#;

    let (_lowered, ir) =
        lower_verify_and_emit_ir("aliasing_eq_o2", src, zil_typeck::Limits::default());

    // `mutate_pair` MUST have EXACTLY 2 definitions: 1 for distinct `(0, 1)` and
    // 1 for aliased `(0, 0)` (`$seq_0_0`) — NOT 1 (unsafe conflation) and NOT 4 (unshared)!
    let mutate_defs: Vec<&str> = ir
        .lines()
        .filter(|l| l.starts_with("define ") && l.contains("mutate_pair"))
        .collect();
    assert_eq!(
        mutate_defs.len(),
        2,
        "expected EXACTLY 2 mutate_pair definitions (distinct + aliased seq_0_0), got:\n{}",
        mutate_defs.join("\n")
    );
    assert!(
        mutate_defs.iter().any(|l| l.contains("seq_0_0")),
        "expected distinct `$seq_0_0` aliased specialization for mutate_pair, got:\n{}",
        mutate_defs.join("\n")
    );
    for def in &mutate_defs {
        assert!(
            !def.contains("noalias"),
            "mutate_pair on ScopePtr must NEVER carry noalias: {def}"
        );
    }

    // `pick_second` inside `forward_pair`: `(p1, p2)` and `(p2, p1)` share 1 definition,
    // while aliased `(p1, p1)` produces a 2nd distinct definition -> EXACTLY 2 definitions!
    let pick_count = count_llvm_defines_matching(&ir, "pick_second");
    assert_eq!(
        pick_count, 2,
        "expected EXACTLY 2 pick_second definitions (distinct (0,1) + aliased (0,0)), got {pick_count}"
    );

    // Execute natively across Clang & LLVM-API at BOTH O0 and O2!
    run_dual_native(&dir, "aliasing_eq_o2", src, 42);
}

// ============================================================================
// 4. Negative sharing test: different trait witnesses and different `Drop`
//    implementations MUST NEVER be merged even with identical layouts
// ============================================================================

#[test]
fn different_trait_witnesses_and_drop_glue_are_never_merged_dual_native() {
    let dir = temp_dir("diff_witness_drop");
    let src = r#"
trait Score {
    fn score(self: Self^) -> i64;
}

struct Alpha { v: i64, }
struct Beta { v: i64, }

impl Score for Alpha {
    fn score(self: Self^) -> i64 {
        return self.v + 10;
    }
}

impl Score for Beta {
    fn score(self: Self^) -> i64 {
        return self.v * 3;
    }
}

fn eval_score<T: Score>(x: T^) -> i64 {
    return x.score();
}

struct Node { val: i64, }
struct @DA { marker: i64, }
struct @DB { marker: i64, }

struct DropAddOne<@w> { node: Node@w, }
struct DropAddTen<@w> { node: Node@w, }

impl<@w> Drop for DropAddOne<@w> {
    fn drop(self: Self~) {
        self.node.val = self.node.val + 1;
    }
}

impl<@w> Drop for DropAddTen<@w> {
    fn drop(self: Self~) {
        self.node.val = self.node.val + 10;
    }
}

fn consume_generic<T>(x: T) {
    let _gone = x;
}

fn drop_in_two_scopes<@a, @b>(na: Node@a, nb: Node@b) {
    consume_generic(DropAddOne { node: na });
    consume_generic(DropAddOne { node: nb });
    consume_generic(DropAddTen { node: na });
    consume_generic(DropAddTen { node: nb });
}

fn main() -> i32 {
    let a = Alpha { v: 2 };   // score = 12
    let b = Beta { v: 3 };    // score = 9
    let sc = eval_score(a^) + eval_score(b^); // 21

    var da = DA { marker: 0 };
    var db = DB { marker: 0 };
    let na = Node { val: 0 }@da;
    let nb = Node { val: 0 }@db;
    drop_in_two_scopes(na, nb);
    // na.val = 1 + 10 = 11, nb.val = 1 + 10 = 11 -> 22
    // sc(21) + na(11) + nb(11) - 1 = 42
    return i32(sc + na.val + nb.val - 1);
}
"#;

    let (_lowered, ir) =
        lower_verify_and_emit_ir("diff_witness_drop", src, zil_typeck::Limits::default());

    // `Alpha` and `Beta` have identical `{ i64 }` layout but different `Score` impls -> 2 defs!
    let eval_count = count_llvm_defines_matching(&ir, "eval_score");
    assert_eq!(
        eval_count, 2,
        "Alpha and Beta have different trait impls and must emit 2 eval_score defs, got {eval_count}"
    );

    // `DropAddOne<@a/@b>` shares 1 def across both scopes; `DropAddTen<@a/@b>` shares 1 def
    // across both scopes; DropAddOne vs DropAddTen NEVER merge -> EXACTLY 2 consume_generic defs!
    let consume_count = count_llvm_defines_matching(&ir, "consume_generic");
    assert_eq!(
        consume_count, 2,
        "DropAddOne and DropAddTen have different Drop impls (each shared across 2 scopes) -> expected 2 consume_generic defs, got {consume_count}"
    );

    run_dual_native(&dir, "diff_witness_drop", src, 42);
}

// ============================================================================
// 5. Regression test (P1-A): Wrapper struct same-scope vs distinct-scope
//    (GPT-6 counterexample) + Conservative-on-Unknown rule at `-O2`
// ============================================================================

#[test]
fn wrapper_same_scope_vs_distinct_and_conservative_unknown_dual_native() {
    let dir = temp_dir("wrapper_same_vs_distinct");
    let src = r#"
struct Node {
    val: i64,
}

struct Wrapper<@w> {
    node: Node@w,
}

struct @S1 { marker: i64, }
struct @S2 { marker: i64, }
struct @S3 { marker: i64, }
struct @S4 { marker: i64, }

// Distinct-vs-aliased wrapper mutation: when `a` and `b` wrap the SAME scope
// (`let a = Wrapper { node: n }; let b = Wrapper { node: n }`), this MUST call
// the aliased `$seq_0_0` specialization so `-O2` TBAA sees `b.node.val` write!
fn pair_wrap<@a, @b>(a: Wrapper<@a>, b: Wrapper<@b>, delta: i64) -> i64 {
    let before: i64 = a.node.val;
    b.node.val = before + delta;
    return a.node.val;
}

// Separate helper called ONLY with unknown/mutable provenance (`var` wrappers
// and cross-scope `match`) to prove Conservative-on-Unknown emits ONLY `$seq_0_0`!
fn pair_wrap_unknown<@a, @b>(a: Wrapper<@a>, b: Wrapper<@b>, delta: i64) -> i64 {
    let before: i64 = a.node.val;
    b.node.val = before + delta;
    return a.node.val;
}

// Separate helper called ONLY with a reassigned `var` ScopePtr (`p1 = n2`) to prove
// mutable unpinned pointer locals conservatively collapse to `$seq_0_0`!
fn pair_ptr_reassigned<@a, @b>(p1: Node@a, p2: Node@b, delta: i64) -> i64 {
    let before: i64 = p1.val;
    p2.val = before + delta;
    return p1.val;
}

fn pick_flag(flag: bool) -> bool {
    return flag;
}

fn main() -> i32 {
    var s1 = S1 { marker: 1 };
    var s2 = S2 { marker: 2 };
    var s3 = S3 { marker: 3 };
    var s4 = S4 { marker: 4 };

    let n1 = Node { val: 10 }@s1;
    let n2 = Node { val: 20 }@s2;
    let n3 = Node { val: 5 }@s3;
    let n4 = Node { val: 7 }@s4;

    // GPT-6 counterexample: two distinct local variables wrapping the SAME scope!
    let a = Wrapper { node: n1 };
    let b = Wrapper { node: n1 };
    let same_res = pair_wrap(a, b, 5); // n1.val becomes 15, returns 15

    // Distinct lexical scopes wrapped in immutable Wrapper bindings -> distinct specialization!
    let w1 = Wrapper { node: n1 };
    let w2 = Wrapper { node: n2 };
    let w3 = Wrapper { node: n3 };
    let w4 = Wrapper { node: n4 };
    let dist1 = pair_wrap(w1, w2, 3); // n2.val = 18, returns n1.val = 15
    let dist2 = pair_wrap(w3, w4, 1); // n4.val = 6, returns n3.val = 5

    // Unknown provenance 1: mutable `var` wrappers (could be reassigned to alias!)
    var mv1 = Wrapper { node: n3 };
    var mv2 = Wrapper { node: n4 };
    mv1 = Wrapper { node: n4 };
    let unk1 = pair_wrap_unknown(mv1, mv2, 2); // n4.val = 6 + 2 = 8, returns 8

    // Unknown provenance 2: cross-scope `match` whose arms come from `@s1` vs `@s2`
    let picked = pick_flag(false) match {
        true => n1,
        false => n2,
    };
    let unk2 = pair_wrap_unknown(Wrapper { node: picked }, Wrapper { node: n2 }, 1); // n2.val = 19, returns 19

    // Unknown provenance 3: reassigned `var` ScopePtr (`mp1` starts `@s1`, reassigned to `@s2`)
    var mp1 = n1;
    mp1 = n2;
    let unk3 = pair_ptr_reassigned(mp1, n2, -19); // n2.val = 0, returns 0

    // same_res(15) + dist1(15) + dist2(5) + unk1(8) + unk2(19) + unk3(0) - 20 = 42
    return i32(same_res + dist1 + dist2 + unk1 + unk2 + unk3 - 20);
}
"#;

    let (_lowered, ir) = lower_verify_and_emit_ir(
        "wrapper_same_vs_distinct",
        src,
        zil_typeck::Limits::default(),
    );

    // `pair_wrap` MUST emit EXACTLY 2 definitions: distinct `(0, 1)` + aliased `$seq_0_0`.
    let pair_wrap_defs: Vec<&str> = ir
        .lines()
        .filter(|l| l.starts_with("define ") && l.contains("pair_wrap") && !l.contains("unknown"))
        .collect();
    assert_eq!(
        pair_wrap_defs.len(),
        2,
        "expected EXACTLY 2 pair_wrap defs (distinct + aliased seq_0_0), got:\n{}",
        pair_wrap_defs.join("\n")
    );
    assert!(
        pair_wrap_defs.iter().any(|l| l.contains("seq_0_0")),
        "GPT-6 counterexample `let a = Wrapper{{node:n}}; let b = Wrapper{{node:n}}; pair_wrap(a,b)` MUST emit seq_0_0, got:\n{}",
        pair_wrap_defs.join("\n")
    );

    // `pair_wrap_unknown` MUST emit ONLY 1 definition, and it MUST be `$seq_0_0`!
    let unknown_defs: Vec<&str> = ir
        .lines()
        .filter(|l| l.starts_with("define ") && l.contains("pair_wrap_unknown"))
        .collect();
    assert_eq!(
        unknown_defs.len(),
        1,
        "expected ONLY 1 conservative seq_0_0 def for pair_wrap_unknown, got:\n{}",
        unknown_defs.join("\n")
    );
    assert!(
        unknown_defs[0].contains("seq_0_0"),
        "pair_wrap_unknown MUST conservatively use seq_0_0, got: {}",
        unknown_defs[0]
    );

    // `pair_ptr_reassigned` MUST emit ONLY 1 definition, and it MUST be `$seq_0_0`!
    let reassigned_defs: Vec<&str> = ir
        .lines()
        .filter(|l| l.starts_with("define ") && l.contains("pair_ptr_reassigned"))
        .collect();
    assert_eq!(
        reassigned_defs.len(),
        1,
        "expected ONLY 1 conservative seq_0_0 def for pair_ptr_reassigned, got:\n{}",
        reassigned_defs.join("\n")
    );
    assert!(
        reassigned_defs[0].contains("seq_0_0"),
        "pair_ptr_reassigned MUST conservatively use seq_0_0, got: {}",
        reassigned_defs[0]
    );

    run_dual_native(&dir, "wrapper_same_vs_distinct", src, 42);
}

// ============================================================================
// 6. Regression test (P1-A): Closures capturing wrapped & direct scope handles
//    propagate owner `scope_addrs` and `scope_eq` across distinct, aliased,
//    and compact `: u32` / `: u16` scopes
// ============================================================================

#[test]
fn closures_propagate_owner_scope_addrs_and_scope_eq_dual_native() {
    let dir = temp_dir("closure_scope_ctx");
    let src = r#"
struct Node {
    val: i64,
}

struct Wrapper<@w> {
    node: Node@w,
}

struct @Nat1 { m: i64, }
struct @Nat2 { m: i64, }
struct @Nat3 { m: i64, }
struct @Nat4 { m: i64, }

struct @U32A: u32 { m: i64, }
struct @U32B: u32 { m: i64, }
struct @U16A: u16 { m: i64, }
struct @U16B: u16 { m: i64, }

fn mutate_pair_inner<@a, @b>(p1: Node@a, p2: Node@b, delta: i64) -> i64 {
    let before: i64 = p1.val;
    p2.val = before + delta;
    return p1.val;
}

fn mutate_wrap_inner<@a, @b>(w1: Wrapper<@a>, w2: Wrapper<@b>, delta: i64) -> i64 {
    let before: i64 = w1.node.val;
    w2.node.val = before + delta;
    return w1.node.val;
}

fn run_closure_direct<@a, @b>(p1: Node@a, p2: Node@b, delta: i64) -> i64 {
    let f = (d: i64) => mutate_pair_inner(p1, p2, d);
    return f(delta);
}

fn run_closure_wrapped<@a, @b>(w1: Wrapper<@a>, w2: Wrapper<@b>, delta: i64) -> i64 {
    let g = (d: i64) => mutate_wrap_inner(w1, w2, d);
    return g(delta);
}

fn read_via_closure<@w>(p: Node@w, bias: i64) -> i64 {
    let h = (b: i64) => p.val + b;
    return h(bias);
}

fn main() -> i32 {
    var n1s = Nat1 { m: 0 };
    var n2s = Nat2 { m: 0 };
    var n3s = Nat3 { m: 0 };
    var n4s = Nat4 { m: 0 };
    let n1 = Node { val: 4 }@n1s;
    let n2 = Node { val: 5 }@n2s;
    let n3 = Node { val: 6 }@n3s;
    let n4 = Node { val: 7 }@n4s;

    // Distinct pairs share 1 closure instance; aliased pair gets `$seq_0_0` closure
    // which propagates `scope_eq = [0, 0]` to `mutate_pair_inner$seq_0_0`!
    let d1 = run_closure_direct(n1, n2, 2);  // n2.val = 6, returns n1.val = 4
    let d2 = run_closure_direct(n3, n4, 2);  // n4.val = 8, returns n3.val = 6
    let a1 = run_closure_direct(n1, n1, 3);  // n1.val = 7, returns 7

    // Same test with closures capturing `Wrapper<@a>` and `Wrapper<@b>`!
    let wd = run_closure_wrapped(Wrapper { node: n3 }, Wrapper { node: n4 }, 1); // n4.val = 7, returns 6
    let wa = run_closure_wrapped(Wrapper { node: n2 }, Wrapper { node: n2 }, 4); // n2.val = 10, returns 10

    // Compact `: u32` and `: u16` scopes captured by closures MUST NOT conflate with Native!
    var c32a = U32A { m: 0 };
    var c32b = U32B { m: 0 };
    var c16a = U16A { m: 0 };
    var c16b = U16B { m: 0 };
    let p32a = Node { val: 2 }@c32a;
    let p32b = Node { val: 3 }@c32b;
    let p16a = Node { val: 1 }@c16a;
    let p16b = Node { val: 2 }@c16b;

    let r_nat = read_via_closure(n1, 0) + read_via_closure(n3, 0);   // 7 + 6 = 13 (Wait: adjust sum below)
    let r_u32 = read_via_closure(p32a, 1) + read_via_closure(p32b, 1); // 3 + 4 = 7
    let r_u16 = read_via_closure(p16a, 0) + read_via_closure(p16b, 0); // 1 + 2 = 3

    // d1(4) + d2(6) + a1(7) + wd(6) + wa(10) + r_nat(13) + r_u32(7) + r_u16(3) - 14 = 42
    return i32(d1 + d2 + a1 + wd + wa + r_nat + r_u32 + r_u16 - 14);
}
"#;

    let (_lowered, ir) =
        lower_verify_and_emit_ir("closure_scope_ctx", src, zil_typeck::Limits::default());

    // `run_closure_direct`'s closure MUST have 2 definitions: distinct + `$seq_0_0`!
    let direct_closures: Vec<&str> = ir
        .lines()
        .filter(|l| {
            l.starts_with("define ")
                && l.contains("run_closure_direct")
                && l.contains("___closure_")
        })
        .collect();
    assert_eq!(
        direct_closures.len(),
        2,
        "expected EXACTLY 2 closure defs for run_closure_direct (distinct + seq_0_0), got:\n{}",
        direct_closures.join("\n")
    );
    assert!(
        direct_closures.iter().any(|l| l.contains("seq_0_0")),
        "aliased closure inside run_closure_direct MUST carry seq_0_0, got:\n{}",
        direct_closures.join("\n")
    );

    // `run_closure_wrapped`'s closure MUST also have 2 definitions: distinct + `$seq_0_0`!
    let wrapped_closures: Vec<&str> = ir
        .lines()
        .filter(|l| {
            l.starts_with("define ")
                && l.contains("run_closure_wrapped")
                && l.contains("___closure_")
        })
        .collect();
    assert_eq!(
        wrapped_closures.len(),
        2,
        "expected EXACTLY 2 closure defs for run_closure_wrapped (distinct + seq_0_0), got:\n{}",
        wrapped_closures.join("\n")
    );
    assert!(
        wrapped_closures.iter().any(|l| l.contains("seq_0_0")),
        "aliased closure inside run_closure_wrapped MUST carry seq_0_0, got:\n{}",
        wrapped_closures.join("\n")
    );

    // Both callees invoked FROM INSIDE the closures must also have 2 defs (distinct + seq_0_0),
    // proving the closure Builder inherited `scope_eq` from its enclosing owner!
    for callee in ["mutate_pair_inner", "mutate_wrap_inner"] {
        let defs: Vec<&str> = ir
            .lines()
            .filter(|l| l.starts_with("define ") && l.contains(callee))
            .collect();
        assert_eq!(
            defs.len(),
            2,
            "expected EXACTLY 2 defs (distinct + seq_0_0) for closure callee `{callee}`, got:\n{}",
            defs.join("\n")
        );
        assert!(
            defs.iter().any(|l| l.contains("seq_0_0")),
            "expected seq_0_0 def for closure callee `{callee}`, got:\n{}",
            defs.join("\n")
        );
    }

    // `read_via_closure`'s closure MUST have EXACTLY 3 defs (Native, sa_u32, sa_u16), NOT 6 and NOT 1!
    let read_closures: Vec<&str> = ir
        .lines()
        .filter(|l| {
            l.starts_with("define ") && l.contains("read_via_closure") && l.contains("___closure_")
        })
        .collect();
    assert_eq!(
        read_closures.len(),
        3,
        "expected EXACTLY 3 closure defs for read_via_closure (native + u32 + u16), got:\n{}",
        read_closures.join("\n")
    );
    assert!(
        read_closures.iter().any(|l| l.contains("sa_u32"))
            && read_closures.iter().any(|l| l.contains("sa_u16")),
        "read_via_closure closures MUST keep u32 and u16 separate, got:\n{}",
        read_closures.join("\n")
    );

    run_dual_native(&dir, "closure_scope_ctx", src, 42);
}

// ============================================================================
// 7. Regression test (P1-A): Mixed compact + native scopes (`pair<@nat, @u32>`
//    vs `pair<@u32, @u32>` distinct vs `pair<@u32, @u32>` aliased)
// ============================================================================

#[test]
fn mixed_compact_and_native_scopes_preserve_repr_and_aliasing_dual_native() {
    let dir = temp_dir("mixed_compact_native");
    let src = r#"
struct Node {
    val: i64,
}

struct @Nat0 { m: i64, }
struct @Nat1 { m: i64, }
struct @U32_0: u32 { m: i64, }
struct @U32_1: u32 { m: i64, }
struct @U16_0: u16 { m: i64, }

fn pair_mixed<@a, @b>(p1: Node@a, p2: Node@b, delta: i64) -> i64 {
    let before: i64 = p1.val;
    p2.val = before + delta;
    return p1.val;
}

fn main() -> i32 {
    var nat0 = Nat0 { m: 0 };
    var nat1 = Nat1 { m: 0 };
    var u32_0 = U32_0 { m: 0 };
    var u32_1 = U32_1 { m: 0 };
    var u16_0 = U16_0 { m: 0 };

    let pn0 = Node { val: 5 }@nat0;
    let pn1 = Node { val: 6 }@nat1;
    let pc0 = Node { val: 7 }@u32_0;
    let pc1 = Node { val: 8 }@u32_1;
    let pu0 = Node { val: 9 }@u16_0;

    // Two mixed `(native, u32)` calls -> MUST share 1 `sa_nat_u32` specialization!
    let m1 = pair_mixed(pn0, pc0, 2); // pc0.val = 7, returns pn0.val = 5
    let m2 = pair_mixed(pn1, pc1, 2); // pc1.val = 8, returns pn1.val = 6

    // Distinct `(u32, u32)` -> `sa_u32_u32` (non-aliased)
    let c_dist = pair_mixed(pc0, pc1, 3); // pc1.val = 10, returns pc0.val = 7

    // Aliased `(u32, u32)` -> `sa_u32_u32$seq_0_0` (aliased!)
    let c_alias = pair_mixed(pc0, pc0, 4); // pc0.val = 11, returns 11

    // Mixed `(u16, u32)` -> `sa_u16_u32`
    let m3 = pair_mixed(pu0, pc1, 1); // pc1.val = 10, returns pu0.val = 9

    // m1(5) + m2(6) + c_dist(7) + c_alias(11) + m3(9) + 4 = 42
    return i32(m1 + m2 + c_dist + c_alias + m3 + 4);
}
"#;

    let (_lowered, ir) =
        lower_verify_and_emit_ir("mixed_compact_native", src, zil_typeck::Limits::default());

    let defs: Vec<&str> = ir
        .lines()
        .filter(|l| l.starts_with("define ") && l.contains("pair_mixed"))
        .collect();
    assert_eq!(
        defs.len(),
        4,
        "expected EXACTLY 4 pair_mixed defs (nat_u32, u32_u32 distinct, u32_u32 aliased seq_0_0, u16_u32), got:\n{}",
        defs.join("\n")
    );
    assert!(
        defs.iter()
            .any(|l| l.contains("sa_nat_u32") && !l.contains("seq_0_0")),
        "expected shared sa_nat_u32 def, got:\n{}",
        defs.join("\n")
    );
    assert!(
        defs.iter()
            .any(|l| l.contains("sa_u32_u32") && !l.contains("seq_0_0")),
        "expected distinct sa_u32_u32 def, got:\n{}",
        defs.join("\n")
    );
    assert!(
        defs.iter()
            .any(|l| l.contains("sa_u32_u32") && l.contains("seq_0_0")),
        "expected aliased sa_u32_u32$seq_0_0 def, got:\n{}",
        defs.join("\n")
    );
    assert!(
        defs.iter()
            .any(|l| l.contains("sa_u16_u32") && !l.contains("seq_0_0")),
        "expected sa_u16_u32 def, got:\n{}",
        defs.join("\n")
    );

    run_dual_native(&dir, "mixed_compact_native", src, 42);
}

// ============================================================================
// 8. In-Tree Sharing Unit Check: `share_generics=true` vs `simulated_no_sharing`
//    (`share_generics=false` synthetic baseline; NOT a `main` baseline!)
// ============================================================================

#[test]
fn benchmark_32_scope_generic_sharing_ir_compile_and_binary_size() {
    let dir = temp_dir("bench_32_scopes");
    let (src, expected_exit) = build_n_scope_source(32);

    let compile_variant =
        |tag: &str, share_generics: bool, opt_flag: &str| -> (usize, usize, usize, u128, u64) {
            let limits = zil_typeck::Limits {
                instances: 4096,
                share_generics,
                ..zil_typeck::Limits::default()
            };
            let t0 = Instant::now();
            let (lowered, ir) = lower_verify_and_emit_ir(tag, &src, limits);
            let ll_path = dir.join(format!("{tag}.ll"));
            let exe_path = dir.join(format!("{tag}{}", std::env::consts::EXE_SUFFIX));
            std::fs::write(&ll_path, &ir).expect("write llvm ir");

            let clang = std::env::var("ZIL_CLANG").unwrap_or_else(|_| "clang".to_string());
            let status = Command::new(&clang)
                .arg(opt_flag)
                .arg(&ll_path)
                .arg("-o")
                .arg(&exe_path)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .status()
                .expect("invoke clang");
            assert!(status.success(), "clang {opt_flag} failed for {tag}");
            let elapsed_ms = t0.elapsed().as_millis();

            // Execute and verify exact semantic output.
            let run_status = Command::new(&exe_path)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .status()
                .expect("run benchmark exe");
            assert_eq!(
                run_status.code(),
                Some(expected_exit),
                "unexpected exit code for {tag}"
            );

            // Strip binary (best-effort; falls back to unstripped size if `strip` absent).
            let stripped = dir.join(format!("{tag}_stripped{}", std::env::consts::EXE_SUFFIX));
            std::fs::copy(&exe_path, &stripped).expect("copy exe for strip");
            let _ = Command::new("strip").arg(&stripped).status();
            let bin_bytes = std::fs::metadata(&stripped)
                .map(|m| m.len())
                .unwrap_or_else(|_| std::fs::metadata(&exe_path).unwrap().len());

            let ir_defines = count_all_llvm_defines(&ir);
            (
                lowered.module.functions.len(),
                ir_defines,
                lowered.mono_shared_hits,
                elapsed_ms,
                bin_bytes,
            )
        };

    let (sim_mod_fns, sim_ir_defs, sim_hits, sim_o0_ms, sim_o0_bytes) =
        compile_variant("bench32_simulated_no_sharing_o0", false, "-O0");
    let (shared_mod_fns, shared_ir_defs, shared_hits, shared_o0_ms, shared_o0_bytes) =
        compile_variant("bench32_shared_o0", true, "-O0");
    let (_, _, _, sim_o2_ms, sim_o2_bytes) =
        compile_variant("bench32_simulated_no_sharing_o2", false, "-O2");
    let (_, _, _, shared_o2_ms, shared_o2_bytes) =
        compile_variant("bench32_shared_o2", true, "-O2");

    eprintln!(
        "\n[G10.10 32-scope in-tree unit check (share_generics=true vs simulated_no_sharing)]\n\
         \x20 simulated_no_sharing: module_fns={sim_mod_fns}, llvm_defines={sim_ir_defs}, shared_hits={sim_hits}, O0_ms={sim_o0_ms}, O0_bytes={sim_o0_bytes}, O2_ms={sim_o2_ms}, O2_bytes={sim_o2_bytes}\n\
         \x20 share_generics=true:  module_fns={shared_mod_fns}, llvm_defines={shared_ir_defs}, shared_hits={shared_hits}, O0_ms={shared_o0_ms}, O0_bytes={shared_o0_bytes}, O2_ms={shared_o2_ms}, O2_bytes={shared_o2_bytes}"
    );

    // Sharing MUST dramatically reduce emitted IR function definitions vs simulated_no_sharing.
    assert!(
        shared_ir_defs * 4 <= sim_ir_defs,
        "expected >=4x reduction in LLVM IR definitions vs simulated_no_sharing: shared={shared_ir_defs}, simulated_no_sharing={sim_ir_defs}"
    );
    assert!(
        shared_hits >= 100,
        "expected >=100 sharing hits across 32 scopes, got {shared_hits}"
    );
    assert!(
        shared_o0_bytes < sim_o0_bytes,
        "expected shared O0 stripped binary ({shared_o0_bytes} B) < simulated_no_sharing ({sim_o0_bytes} B)"
    );
    assert!(
        shared_o2_bytes <= sim_o2_bytes,
        "expected shared O2 stripped binary ({shared_o2_bytes} B) <= simulated_no_sharing ({sim_o2_bytes} B)"
    );
}

// ============================================================================
// 9. Regression test: Root scope provenance across reassignment, immutable
//    copies, field-mutated wrappers, mutable borrows, loop-carried writes,
//    and same-arena compact (: u32 / : u16) reassignments + copies
// ============================================================================

#[test]
fn provenance_reassignment_copy_borrow_loop_and_compact_dual_native() {
    let dir = temp_dir("provenance_root_fix");
    let src = r#"
struct Node {
    val: i64,
}

struct Wrapper<@w> {
    node: Node@w,
}

struct @S1 { m: i64, }
struct @S2 { m: i64, }
struct @C32: u32 { m: i64, }
struct @C16: u16 { m: i64, }

fn pair_reassigned_copy<@a, @b>(p1: Node@a, p2: Node@b, delta: i64) -> i64 {
    let before: i64 = p1.val;
    p2.val = before + delta;
    return p1.val;
}

fn pair_field_mut_wrapper_copy<@a, @b>(w1: Wrapper<@a>, w2: Wrapper<@b>, delta: i64) -> i64 {
    let before: i64 = w1.node.val;
    w2.node.val = before + delta;
    return w1.node.val;
}

fn pair_mut_borrowed_copy<@a, @b>(p1: Node@a, p2: Node@b, delta: i64) -> i64 {
    let before: i64 = p1.val;
    p2.val = before + delta;
    return p1.val;
}

fn pair_loop_carried_copy<@a, @b>(p1: Node@a, p2: Node@b, delta: i64) -> i64 {
    let before: i64 = p1.val;
    p2.val = before + delta;
    return p1.val;
}

fn overwrite_ptr<T>(slot: T~, val: T) {
    slot.* = val;
}

fn read_compact_node<@w>(n: Node@w) -> i64 {
    return n.val;
}

fn pair_compact_same_arena<@a, @b>(p1: Node@a, p2: Node@b, delta: i64) -> i64 {
    let before: i64 = p1.val;
    p2.val = before + delta;
    return p1.val;
}

fn main() -> i32 {
    var s1 = S1 { m: 1 };
    var s2 = S2 { m: 2 };
    let n1 = Node { val: 10 }@s1;
    let n2 = Node { val: 25 }@s2;

    // 1. Exact counterexample: reassigned `var` copied into immutable `let q`!
    var mp1 = n1;
    mp1 = n2;
    let q = mp1;
    let r1 = pair_reassigned_copy(q, n2, -19); // n2.val = 25 - 19 = 6, returns 6

    // 2. Field-mutated wrapper copied into immutable `let qw`!
    var w = Wrapper { node: n1 };
    w.node = n2;
    let qw = w;
    let r2 = pair_field_mut_wrapper_copy(qw, Wrapper { node: n2 }, 2); // n2.val = 8, returns 8

    // 3. Mutably borrowed local (`mb~`) copied into immutable `let qm`!
    var mb = n1;
    overwrite_ptr(mb~, n2);
    let qm = mb;
    let r3 = pair_mut_borrowed_copy(qm, n2, 3); // n2.val = 11, returns 11

    // 4. Loop-carried reassignment where immutable copy `let ql = lp` appears
    //    BEFORE `lp = n2` in source order!
    var lp = n1;
    var i: i64 = 0;
    var r4: i64 = 0;
    while i < 2 {
        let ql = lp;
        // iter 0: ql=n1(10), n2.val becomes 11, returns n1.val=10
        // iter 1: ql=n2(11), n2.val becomes 12, returns n2.val=12 (MUST see alias!)
        r4 = r4 + pair_loop_carried_copy(ql, n2, 1);
        lp = n2;
        i = i + 1;
    }

    // 5. Same-arena compact (: u32 and : u16) reassignment + immutable copy:
    //    MUST preserve exact hidden arena base AND detect same-arena aliasing (`$seq_0_0`)!
    var c32 = C32 { m: 0 };
    let c32_a = Node { val: 3 }@c32;
    let c32_b = Node { val: 4 }@c32;
    var cp32 = c32_a;
    cp32 = c32_b;
    let cq32 = cp32;
    let rc32 = read_compact_node(cq32) + pair_compact_same_arena(cq32, c32_b, 2); // 4 + 6 = 10

    var c16 = C16 { m: 0 };
    let c16_a = Node { val: 1 }@c16;
    let c16_b = Node { val: 2 }@c16;
    var cp16 = c16_a;
    cp16 = c16_b;
    let cq16 = cp16;
    let rc16 = read_compact_node(cq16) + pair_compact_same_arena(cq16, c16_b, 3); // 2 + 5 = 7

    // r1(6) + r2(8) + r3(11) + r4(22) + rc32(10) + rc16(7) - 22 = 42
    return i32(r1 + r2 + r3 + r4 + rc32 + rc16 - 22);
}
"#;

    let (_lowered, ir) =
        lower_verify_and_emit_ir("provenance_root_fix", src, zil_typeck::Limits::default());

    // Every single unknown/poisoned immutable-copy call site MUST emit ONLY `$seq_0_0`
    // (ZERO distinct-scope specialization!).
    for stem in [
        "pair_reassigned_copy",
        "pair_field_mut_wrapper_copy",
        "pair_mut_borrowed_copy",
        "pair_loop_carried_copy",
    ] {
        let defs: Vec<&str> = ir
            .lines()
            .filter(|l| l.starts_with("define ") && l.contains(stem))
            .collect();
        assert_eq!(
            defs.len(),
            1,
            "expected ONLY 1 conservative seq_0_0 def for `{stem}`, got:\n{}",
            defs.join("\n")
        );
        assert!(
            defs[0].contains("seq_0_0"),
            "`{stem}` MUST select seq_0_0 (never distinct), got: {}",
            defs[0]
        );
    }

    // Compact same-arena reassignment + copy MUST emit `sa_u32_u32` + `seq_0_0` and
    // `sa_u16_u16` + `seq_0_0` (2 defs total, both aliased, distinct compact reprs!).
    let compact_pair_defs: Vec<&str> = ir
        .lines()
        .filter(|l| l.starts_with("define ") && l.contains("pair_compact_same_arena"))
        .collect();
    assert_eq!(
        compact_pair_defs.len(),
        2,
        "expected 2 aliased compact defs (u32 + u16) for pair_compact_same_arena, got:\n{}",
        compact_pair_defs.join("\n")
    );
    assert!(
        compact_pair_defs
            .iter()
            .any(|l| l.contains("sa_u32_u32") && l.contains("seq_0_0")),
        "expected sa_u32_u32$seq_0_0 for compact u32 same-arena copy, got:\n{}",
        compact_pair_defs.join("\n")
    );
    assert!(
        compact_pair_defs
            .iter()
            .any(|l| l.contains("sa_u16_u16") && l.contains("seq_0_0")),
        "expected sa_u16_u16$seq_0_0 for compact u16 same-arena copy, got:\n{}",
        compact_pair_defs.join("\n")
    );

    run_dual_native(&dir, "provenance_root_fix", src, 42);
}

// ============================================================================
// 10. Regression test: Closures passed through generic functions (`id_generic`)
//     preserve owner `scope_addrs` (Native / : u32 / : u16) and `scope_eq`
//     (distinct vs `$seq_0_0` aliased) end-to-end
// ============================================================================

#[test]
fn closure_passed_through_generic_compact_and_aliased_dual_native() {
    let dir = temp_dir("closure_through_generic");
    let src = r#"
struct Node {
    val: i64,
}

struct @Nat0 { m: i64, }
struct @Nat1 { m: i64, }
struct @U32A: u32 { m: i64, }
struct @U32B: u32 { m: i64, }
struct @U16A: u16 { m: i64, }
struct @U16B: u16 { m: i64, }

fn id_generic<T>(x: T) -> T {
    return x;
}

fn read_via_closure<@w>(p: Node@w, bias: i64) -> i64 {
    let h = (b: i64) => p.val + b;
    let g = id_generic(h);
    return g(bias);
}

fn mutate_pair_inner<@a, @b>(p1: Node@a, p2: Node@b, delta: i64) -> i64 {
    let before: i64 = p1.val;
    p2.val = before + delta;
    return p1.val;
}

fn read_pair_via_closure<@a, @b>(p1: Node@a, p2: Node@b, delta: i64) -> i64 {
    let h = (d: i64) => mutate_pair_inner(p1, p2, d);
    let g = id_generic(h);
    return g(delta);
}

fn main() -> i32 {
    var nat0 = Nat0 { m: 0 };
    var nat1 = Nat1 { m: 0 };
    let pn0 = Node { val: 4 }@nat0;
    let pn1 = Node { val: 5 }@nat1;

    var c32a = U32A { m: 0 };
    var c32b = U32B { m: 0 };
    let p32a = Node { val: 6 }@c32a;
    let p32b = Node { val: 7 }@c32b;

    var c16a = U16A { m: 0 };
    var c16b = U16B { m: 0 };
    let p16a = Node { val: 2 }@c16a;
    let p16b = Node { val: 3 }@c16b;

    // Passing closure through `id_generic<T>` across Native, : u32, and : u16 scopes!
    let r_nat = read_via_closure(pn0, 1) + read_via_closure(pn1, 1);   // 5 + 6 = 11
    let r_u32 = read_via_closure(p32a, 1) + read_via_closure(p32b, 1); // 7 + 8 = 15
    let r_u16 = read_via_closure(p16a, 0) + read_via_closure(p16b, 0); // 2 + 3 = 5

    // Passing 2-scope closure through `id_generic<T>` for distinct AND aliased scopes!
    let p_dist = read_pair_via_closure(pn0, pn1, 2);  // pn1.val = 6, returns pn0.val = 4
    let p_alias = read_pair_via_closure(pn0, pn0, 3); // pn0.val = 7, returns 7

    // r_nat(11) + r_u32(15) + r_u16(5) + p_dist(4) + p_alias(7) = 42
    return i32(r_nat + r_u32 + r_u16 + p_dist + p_alias);
}
"#;

    let (_lowered, ir) = lower_verify_and_emit_ir(
        "closure_through_generic",
        src,
        zil_typeck::Limits::default(),
    );

    // `read_via_closure` closure MUST have 3 distinct defs: Native, sa_u32, sa_u16.
    let read_closures: Vec<&str> = ir
        .lines()
        .filter(|l| {
            l.starts_with("define ") && l.contains("read_via_closure") && l.contains("___closure_")
        })
        .collect();
    assert_eq!(
        read_closures.len(),
        3,
        "expected 3 read_via_closure closure defs (native + u32 + u16), got:\n{}",
        read_closures.join("\n")
    );

    // `id_generic` MUST specialize distinctly for all 5 closure instantiations:
    // 3 from `read_via_closure` (Native, sa_u32, sa_u16) + 2 from `read_pair_via_closure` (distinct + seq_0_0)!
    let id_defs: Vec<&str> = ir
        .lines()
        .filter(|l| l.starts_with("define ") && l.contains("id_generic"))
        .collect();
    assert_eq!(
        id_defs.len(),
        5,
        "expected 5 id_generic defs (read_via_closure nat/u32/u16 + read_pair_via_closure distinct/seq_0_0), got:\n{}",
        id_defs.join("\n")
    );
    assert!(
        id_defs.iter().any(|l| l.contains("sa_u32"))
            && id_defs.iter().any(|l| l.contains("sa_u16"))
            && id_defs.iter().any(|l| l.contains("seq_0_0")),
        "id_generic MUST preserve sa_u32, sa_u16, and seq_0_0 closure layouts, got:\n{}",
        id_defs.join("\n")
    );

    // `mutate_pair_inner` invoked inside the `id_generic`-returned closure MUST have 2 defs (distinct + seq_0_0).
    let mutate_defs: Vec<&str> = ir
        .lines()
        .filter(|l| l.starts_with("define ") && l.contains("mutate_pair_inner"))
        .collect();
    assert_eq!(
        mutate_defs.len(),
        2,
        "expected 2 mutate_pair_inner defs (distinct + seq_0_0), got:\n{}",
        mutate_defs.join("\n")
    );
    assert!(
        mutate_defs.iter().any(|l| l.contains("seq_0_0")),
        "expected seq_0_0 def for mutate_pair_inner via id_generic closure, got:\n{}",
        mutate_defs.join("\n")
    );

    run_dual_native(&dir, "closure_through_generic", src, 42);
}

// ============================================================================
// 11. Regression test: Compact (: u32 and : u16) read before later mutable
//     borrow (`cp~`) preserves exact use-point compact arena base while still
//     enforcing conservative `$seq_0_0` aliasing
// ============================================================================

#[test]
fn compact_read_before_mut_borrow_preserves_base_and_conservative_alias_dual_native() {
    let dir = temp_dir("compact_read_before_mut_borrow");
    let src = r#"
struct Node {
    val: i64,
}

struct @C32A: u32 { m: i64, }
struct @C32B: u32 { m: i64, }
struct @C16A: u16 { m: i64, }
struct @C16B: u16 { m: i64, }

fn overwrite_ptr<T>(slot: T~, val: T) {
    slot.* = val;
}

fn read_compact_node<@w>(n: Node@w) -> i64 {
    return n.val;
}

fn pair_compact_before_borrow<@a, @b>(p1: Node@a, p2: Node@b, delta: i64) -> i64 {
    let before: i64 = p1.val;
    p2.val = before + delta;
    return p1.val;
}

fn main() -> i32 {
    // Compact : u32 — exact counterexample (read + direct deref + 2-arg call BEFORE `cp32~`)
    var c32a = C32A { m: 0 };
    var c32b = C32B { m: 0 };
    let n32_a = Node { val: 5 }@c32a;
    let n32_b = Node { val: 7 }@c32a;
    let n32_other = Node { val: 9 }@c32b;

    var cp32 = n32_a;
    let before32 = read_compact_node(cp32);                      // 5
    let before32_val = cp32.val;                                 // 5
    let before32_same = pair_compact_before_borrow(cp32, n32_a, 2);  // n32_a.val = 7, returns 7
    let before32_diff = pair_compact_before_borrow(cp32, n32_other, 1); // n32_other.val = 8, returns 7
    overwrite_ptr(cp32~, n32_b);

    // Compact : u16 — exact counterexample (read + direct deref + 2-arg call BEFORE `cp16~`)
    var c16a = C16A { m: 0 };
    var c16b = C16B { m: 0 };
    let n16_a = Node { val: 3 }@c16a;
    let n16_b = Node { val: 4 }@c16a;
    let n16_other = Node { val: 6 }@c16b;

    var cp16 = n16_a;
    let before16 = read_compact_node(cp16);                      // 3
    let before16_val = cp16.val;                                 // 3
    let before16_same = pair_compact_before_borrow(cp16, n16_a, 3);  // n16_a.val = 6, returns 6
    let before16_diff = pair_compact_before_borrow(cp16, n16_other, 1); // n16_other.val = 7, returns 6
    overwrite_ptr(cp16~, n16_b);

    // (5 + 5 + 7 + 7) + (3 + 3 + 6 + 6) = 24 + 18 = 42
    return i32(before32 + before32_val + before32_same + before32_diff + before16 + before16_val + before16_same + before16_diff);
}
"#;

    let (_lowered, ir) = lower_verify_and_emit_ir(
        "compact_read_before_mut_borrow",
        src,
        zil_typeck::Limits::default(),
    );

    // `read_compact_node` must emit 2 valid compact definitions (`sa_u32` and `sa_u16`).
    let read_defs: Vec<&str> = ir
        .lines()
        .filter(|l| l.starts_with("define ") && l.contains("read_compact_node"))
        .collect();
    assert_eq!(
        read_defs.len(),
        2,
        "expected 2 read_compact_node defs (sa_u32 + sa_u16), got:\n{}",
        read_defs.join("\n")
    );
    assert!(
        read_defs.iter().any(|l| l.contains("sa_u32"))
            && read_defs.iter().any(|l| l.contains("sa_u16")),
        "expected both sa_u32 and sa_u16 read_compact_node defs, got:\n{}",
        read_defs.join("\n")
    );

    // `pair_compact_before_borrow` is called with `cp32`/`cp16` (which are later mutably borrowed
    // via `cp32~`/`cp16~`), so even the `(cp32, n32_other)` and `(cp16, n16_other)` calls MUST
    // collapse conservatively to `sa_u32_u32$seq_0_0` and `sa_u16_u16$seq_0_0` (2 defs total,
    // ZERO non-seq_0_0 defs!), while keeping valid compact arena bases at the earlier read point!
    let pair_defs: Vec<&str> = ir
        .lines()
        .filter(|l| l.starts_with("define ") && l.contains("pair_compact_before_borrow"))
        .collect();
    assert_eq!(
        pair_defs.len(),
        2,
        "expected ONLY 2 conservative seq_0_0 defs (sa_u32_u32$seq_0_0 + sa_u16_u16$seq_0_0), got:\n{}",
        pair_defs.join("\n")
    );
    assert!(
        pair_defs
            .iter()
            .any(|l| l.contains("sa_u32_u32") && l.contains("seq_0_0"))
            && pair_defs
                .iter()
                .any(|l| l.contains("sa_u16_u16") && l.contains("seq_0_0")),
        "both compact pair_compact_before_borrow defs MUST carry seq_0_0, got:\n{}",
        pair_defs.join("\n")
    );

    run_dual_native(&dir, "compact_read_before_mut_borrow", src, 42);
}

// ============================================================================
// 12. Regression test: Uncapped fixpoint convergence on a 260-variable
//     reverse propagation chain (`p0 = p1; ...; p258 = p259; p259 = n2`)
// ============================================================================

#[test]
fn reverse_chain_beyond_previous_cap_converges_to_conservative_alias_dual_native() {
    let dir = temp_dir("reverse_chain_uncapped");
    let chain_len = 260usize;

    let mut src = String::from(
        r#"
struct Node {
    val: i64,
}

struct @S1 { m: i64, }
struct @S2 { m: i64, }

fn pair_reverse_chain_straight<@a, @b>(p1: Node@a, p2: Node@b, delta: i64) -> i64 {
    let before: i64 = p1.val;
    p2.val = before + delta;
    return p1.val;
}

fn pair_reverse_chain_loop<@a, @b>(p1: Node@a, p2: Node@b, delta: i64) -> i64 {
    let before: i64 = p1.val;
    p2.val = before + delta;
    return p1.val;
}

fn run_straight() -> i64 {
    var s1 = S1 { m: 1 };
    var s2 = S2 { m: 2 };
    let n1 = Node { val: 15 }@s1;
    let n2 = Node { val: 20 }@s2;
"#,
    );
    for i in 0..chain_len {
        src.push_str(&format!("    var p{i} = n1;\n"));
    }
    for i in 0..(chain_len - 1) {
        src.push_str(&format!("    p{i} = p{};\n", i + 1));
    }
    src.push_str(&format!("    p{} = n2;\n", chain_len - 1));
    src.push_str(
        r#"    return pair_reverse_chain_straight(p0, n2, 3);
}

fn run_looped() -> i64 {
    var s1 = S1 { m: 1 };
    var s2 = S2 { m: 2 };
    let n1 = Node { val: 10 }@s1;
    let n2 = Node { val: 20 }@s2;
"#,
    );
    for i in 0..chain_len {
        src.push_str(&format!("    var q{i} = n1;\n"));
    }
    src.push_str(&format!(
        "    var step: i64 = 0;\n    while step < {chain_len} {{\n"
    ));
    for i in 0..(chain_len - 1) {
        src.push_str(&format!("        q{i} = q{};\n", i + 1));
    }
    src.push_str(&format!("        q{} = n2;\n", chain_len - 1));
    src.push_str(
        r#"        step = step + 1;
    }
    // After 260 loop iterations, `q0` genuinely aliases `n2` at runtime!
    // `n2.val` starts at 20 -> becomes 27 -> returns 27 (even under `-O2` TBAA!).
    return pair_reverse_chain_loop(q0, n2, 7);
}

fn main() -> i32 {
    // run_straight: p0 is n1(15), returns 15
    // run_looped:   q0 is n2(20), mutates n2.val to 27, returns 27
    // 15 + 27 = 42
    return i32(run_straight() + run_looped());
}
"#,
    );

    let (_lowered, ir) = lower_verify_and_emit_ir(
        "reverse_chain_uncapped",
        &src,
        zil_typeck::Limits::default(),
    );

    for stem in ["pair_reverse_chain_straight", "pair_reverse_chain_loop"] {
        let defs: Vec<&str> = ir
            .lines()
            .filter(|l| l.starts_with("define ") && l.contains(stem))
            .collect();
        assert_eq!(
            defs.len(),
            1,
            "expected ONLY 1 conservative seq_0_0 def for `{stem}` after 260-var reverse chain, got:\n{}",
            defs.join("\n")
        );
        assert!(
            defs[0].contains("seq_0_0"),
            "`{stem}` MUST converge to Unknown and select seq_0_0, got: {}",
            defs[0]
        );
    }

    run_dual_native(&dir, "reverse_chain_uncapped", &src, 42);
}

// ============================================================================
// 13. Regression test: True CFG control flow for `break`, `continue`,
//     loop-exit `defer`, and ambiguous multi-`break` rejection on compact arenas
// ============================================================================

#[test]
fn cfg_break_continue_and_ambiguous_break_compact_dual_native() {
    let dir = temp_dir("cfg_break_continue_compact");
    let src = r#"
struct Node {
    val: i64,
}

struct @C32A: u32 { m: i64, }
struct @C32B: u32 { m: i64, }
struct @C16A: u16 { m: i64, }
struct @C16B: u16 { m: i64, }

fn read_compact_node<@w>(n: Node@w) -> i64 {
    return n.val;
}

fn break_to_b_u32() -> i64 {
    var a_arena = C32A { m: 0 };
    var b_arena = C32B { m: 0 };
    // Place padding nodes so C32A and C32B have distinct offsets and values.
    let _pad_a = Node { val: 1001 }@a_arena;
    let a = Node { val: 3 }@a_arena;
    let _pad_b1 = Node { val: 2001 }@b_arena;
    let _pad_b2 = Node { val: 2002 }@b_arena;
    let b = Node { val: 15 }@b_arena;

    var p = a;
    var i: i64 = 0;
    loop {
        if i == 1 {
            p = b;
            break;
        }
        p = a;
        i += 1;
    }
    // Exit is ONLY reachable from `p = b; break`: MUST use C32B's base and return 15!
    return read_compact_node(p);
}

fn continue_skips_overwrite_u16() -> i64 {
    var a_arena = C16A { m: 0 };
    var b_arena = C16B { m: 0 };
    let a = Node { val: 4 }@a_arena;
    let _pad_b = Node { val: 3001 }@b_arena;
    let b = Node { val: 13 }@b_arena;

    var p = a;
    var i: i64 = 0;
    loop {
        if i == 0 {
            i = 1;
            continue;
        }
        p = b;
        break;
    }
    return read_compact_node(p);
}

fn break_runs_loop_defer_u32() -> i64 {
    var a_arena = C32A { m: 0 };
    var b_arena = C32B { m: 0 };
    let a = Node { val: 5 }@a_arena;
    let _pad_b = Node { val: 4001 }@b_arena;
    let b = Node { val: 14 }@b_arena;

    var p = a;
    loop {
        defer { p = b; }
        break;
    }
    // `defer { p = b }` ran on the `break` exit edge: MUST use C32B's base and return 14!
    return read_compact_node(p);
}

fn main() -> i32 {
    // 15 + 13 + 14 = 42
    return i32(break_to_b_u32() + continue_skips_overwrite_u16() + break_runs_loop_defer_u32());
}
"#;

    let (_lowered, ir) = lower_verify_and_emit_ir(
        "cfg_break_continue_compact",
        src,
        zil_typeck::Limits::default(),
    );
    let read_defs: Vec<&str> = ir
        .lines()
        .filter(|l| l.starts_with("define ") && l.contains("read_compact_node"))
        .collect();
    assert_eq!(
        read_defs.len(),
        2,
        "expected 2 compact read_compact_node defs (sa_u32 + sa_u16), got:\n{}",
        read_defs.join("\n")
    );
    run_dual_native(&dir, "cfg_break_continue_compact", src, 42);

    // Negative check: ambiguous multi-break from two distinct compact arenas MUST NOT
    // silently select stale arena A; compiler must reject unknown compact base.
    let ambig_src = r#"
struct Node { val: i64, }
struct @C32A: u32 { m: i64, }
struct @C32B: u32 { m: i64, }

fn read_compact_node<@w>(n: Node@w) -> i64 {
    return n.val;
}

fn main() -> i32 {
    var a_arena = C32A { m: 0 };
    var b_arena = C32B { m: 0 };
    let a = Node { val: 1 }@a_arena;
    let b = Node { val: 2 }@b_arena;
    var p = a;
    var i: i64 = 0;
    loop {
        if i == 0 {
            p = a;
            break;
        }
        if i == 1 {
            p = b;
            break;
        }
        i += 1;
    }
    return i32(read_compact_node(p));
}
"#;
    let ambig_entry = dir.join("ambig_break_compact.zil");
    std::fs::write(&ambig_entry, ambig_src).expect("write ambig break test");
    let mut session = CompilationSession::new();
    let report = session.compile_path(
        &ambig_entry,
        &CompileOptions {
            stop_after: Stage::Verify,
            ..CompileOptions::default()
        },
    );
    assert_ne!(
        report.status,
        ResultCategory::Success,
        "ambiguous multi-break across C32A and C32B MUST be rejected instead of using stale arena A"
    );
    assert!(
        report
            .diagnostics
            .iter()
            .all(|d| !d.code.starts_with("E-PARSE-")),
        "ambig_break_compact must fail semantically, not at parse: {:?}",
        report.diagnostics
    );
}

// ============================================================================
// 14. Regression test: `defer` executes on scope exit (AFTER return/tail value),
//     never at registration time, on compact `: u32` / `: u16` arenas
// ============================================================================

#[test]
fn cfg_defer_return_and_block_exit_compact_dual_native() {
    let dir = temp_dir("cfg_defer_compact");
    let src = r#"
struct Node {
    val: i64,
}

struct @C32A: u32 { m: i64, }
struct @C32B: u32 { m: i64, }
struct @C16A: u16 { m: i64, }
struct @C16B: u16 { m: i64, }

fn overwrite_ptr<T>(slot: T~, val: T) {
    slot.* = val;
}

fn read_compact_node<@w>(n: Node@w) -> i64 {
    return n.val;
}

fn return_before_defer_u32() -> i64 {
    var a_arena = C32A { m: 0 };
    var b_arena = C32B { m: 0 };
    let c32_a = Node { val: 11 }@a_arena;
    let _pad_b = Node { val: 9001 }@b_arena;
    let c32_b = Node { val: 99 }@b_arena;
    var cp = c32_a;
    defer { overwrite_ptr(cp~, c32_b); }
    // Return expression evaluates BEFORE defer runs: MUST keep exact C32A base and return 11!
    return read_compact_node(cp);
}

fn return_before_defer_u16() -> i64 {
    var a_arena = C16A { m: 0 };
    var b_arena = C16B { m: 0 };
    let c16_a = Node { val: 7 }@a_arena;
    let _pad_b = Node { val: 9002 }@b_arena;
    let c16_b = Node { val: 88 }@b_arena;
    var cp = c16_a;
    defer { overwrite_ptr(cp~, c16_b); }
    return read_compact_node(cp);
}

fn nested_block_defer_switches_arena() -> i64 {
    var a_arena = C32A { m: 0 };
    var b_arena = C32B { m: 0 };
    let c32_a = Node { val: 10 }@a_arena;
    let _pad_b1 = Node { val: 7001 }@b_arena;
    let _pad_b2 = Node { val: 7002 }@b_arena;
    let c32_b = Node { val: 14 }@b_arena;

    var cp = c32_a;
    var before: i64 = 0;
    blk: {
        defer { cp = c32_b; }
        // Inside block before exit: cp is still C32A (10).
        before = read_compact_node(cp);
    }
    // After inner block exit: defer reassigned cp to C32B (14)!
    let after = read_compact_node(cp);
    return before + after;
}

fn main() -> i32 {
    // 11 + 7 + (10 + 14) = 42
    return i32(return_before_defer_u32() + return_before_defer_u16() + nested_block_defer_switches_arena());
}
"#;

    let (_lowered, ir) =
        lower_verify_and_emit_ir("cfg_defer_compact", src, zil_typeck::Limits::default());
    let read_defs: Vec<&str> = ir
        .lines()
        .filter(|l| l.starts_with("define ") && l.contains("read_compact_node"))
        .collect();
    assert_eq!(
        read_defs.len(),
        2,
        "expected 2 compact read_compact_node defs (sa_u32 + sa_u16), got:\n{}",
        read_defs.join("\n")
    );
    run_dual_native(&dir, "cfg_defer_compact", src, 42);

    // Negative check: a read AFTER a nested block whose `defer` mutably borrowed `cp~`
    // MUST be rejected (proving the defer ran on block exit and invalidated `cp`'s base).
    let post_defer_borrow_src = r#"
struct Node { val: i64, }
struct @C32A: u32 { m: i64, }
struct @C32B: u32 { m: i64, }

fn overwrite_ptr<T>(slot: T~, val: T) {
    slot.* = val;
}

fn read_compact_node<@w>(n: Node@w) -> i64 {
    return n.val;
}

fn main() -> i32 {
    var a_arena = C32A { m: 0 };
    var b_arena = C32B { m: 0 };
    let c32_a = Node { val: 1 }@a_arena;
    let c32_b = Node { val: 2 }@b_arena;
    var cp = c32_a;
    blk: {
        defer { overwrite_ptr(cp~, c32_b); }
        let _ = read_compact_node(cp);
    }
    return i32(read_compact_node(cp));
}
"#;
    let post_entry = dir.join("post_defer_borrow_compact.zil");
    std::fs::write(&post_entry, post_defer_borrow_src).expect("write post defer test");
    let mut session = CompilationSession::new();
    let report = session.compile_path(
        &post_entry,
        &CompileOptions {
            stop_after: Stage::Verify,
            ..CompileOptions::default()
        },
    );
    assert_ne!(
        report.status,
        ResultCategory::Success,
        "compact read AFTER a nested block whose defer mutably borrowed `cp~` MUST be rejected"
    );
    assert!(
        report
            .diagnostics
            .iter()
            .all(|d| !d.code.starts_with("E-PARSE-")),
        "post_defer_borrow_compact must fail semantically, not at parse: {:?}",
        report.diagnostics
    );
}
