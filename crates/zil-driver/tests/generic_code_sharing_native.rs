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
        return self.node.val + self.bias
    }
}

fn push_node<@w>(head: Node@w?, v: i64) -> Node@w {
    return Node { val: v, next: head }@w
}

fn sum_chain<@w>(start: Node@w?) -> i64 {
    var cur = start
    var acc: i64 = 0
    while true {
        cur match {
            Option.Some(n) => {
                acc = acc + n.val
                cur = n.next
            }
            Option.None() => { break }
        }
    }
    return acc
}

fn bump_node<@w>(n: Node@w, d: i64) -> i64 {
    n.val = n.val + d
    return n.val
}

fn id_generic<T>(x: T) -> T {
    return x
}

fn vec_len_generic<T>(v: Vec<T>) -> i64 {
    return i64(v.len())
}

fn wrap_pass<T>(w: T) -> T {
    return w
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
    s.push_str(") -> i64 {\n    var total: i64 = 0\n");
    for i in 0..chunk {
        s.push_str(&format!(
            "    let a{i}: Node@s{i} = id_generic(n{i})\n\
             \x20   let b{i}: i64 = bump_node(a{i}, 1)\n\
             \x20   var v{i}: Vec<Node@s{i}> = Vec.new()\n\
             \x20   v{i}.push(a{i})\n\
             \x20   let len{i}: i64 = vec_len_generic(v{i})\n\
             \x20   let w{i}: Wrapper<@s{i}> = wrap_pass(Wrapper {{ node: a{i}, bias: len{i} }})\n\
             \x20   total = total + b{i} + w{i}.weighted()\n"
        ));
    }
    s.push_str("    return total\n}\n\nfn main() -> i32 {\n    var acc: i64 = 0\n");
    for i in 0..n {
        let base_val = (i as i64 % 7) + 1;
        s.push_str(&format!(
            "    var s{i} = Scope{i} {{ head: Option.None }}\n\
             \x20   let h{i}_a = Node {{ val: {base_val}, next: Option.None }}@s{i}\n\
             \x20   let h{i}_b = push_node(Option.Some(h{i}_a), 2)\n\
             \x20   s{i}.head = Option.Some(h{i}_b)\n\
             \x20   acc = acc + sum_chain(s{i}.head)\n"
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
        s.push_str(")\n");
        start += chunk;
    }
    s.push_str("    return i32(acc % 127)\n}\n");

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

struct @Nat0 { head: Node@? }
struct @Nat1 { head: Node@? }
struct @Nat2 { head: Node@? }
struct @Nat3 { head: Node@? }

struct @C32_0: u32 { head: Node@? }
struct @C32_1: u32 { head: Node@? }
struct @C32_2: u32 { head: Node@? }
struct @C32_3: u32 { head: Node@? }

struct @C16_0: u16 { head: Node@? }
struct @C16_1: u16 { head: Node@? }
struct @C16_2: u16 { head: Node@? }
struct @C16_3: u16 { head: Node@? }

fn make_node<@w>(v: i64) -> Node@w {
    return Node { val: v, next: Option.None }@w
}

fn sum_chain<@w>(start: Node@w?) -> i64 {
    var cur = start
    var acc: i64 = 0
    while true {
        cur match {
            Option.Some(n) => {
                acc = acc + n.val
                cur = n.next
            }
            Option.None() => { break }
        }
    }
    return acc
}

fn id_generic<T>(x: T) -> T {
    return x
}

fn roundtrip_4<@a, @b, @c, @d>(n0: Node@a, n1: Node@b, n2: Node@c, n3: Node@d) -> i64 {
    let r0: Node@a = id_generic(n0)
    let r1: Node@b = id_generic(n1)
    let r2: Node@c = id_generic(n2)
    let r3: Node@d = id_generic(n3)
    return r0.val + r1.val + r2.val + r3.val
}

fn main() -> i32 {
    var n0 = Nat0 { head: Option.None }
    var n1 = Nat1 { head: Option.None }
    var n2 = Nat2 { head: Option.None }
    var n3 = Nat3 { head: Option.None }
    let np0 = make_node::<@n0>(1)
    let np1 = make_node::<@n1>(2)
    let np2 = make_node::<@n2>(3)
    let np3 = make_node::<@n3>(4)

    var c0 = C32_0 { head: Option.None }
    var c1 = C32_1 { head: Option.None }
    var c2 = C32_2 { head: Option.None }
    var c3 = C32_3 { head: Option.None }
    let cp0 = make_node::<@c0>(2)
    let cp1 = make_node::<@c1>(2)
    let cp2 = make_node::<@c2>(2)
    let cp3 = make_node::<@c3>(2)

    var u0 = C16_0 { head: Option.None }
    var u1 = C16_1 { head: Option.None }
    var u2 = C16_2 { head: Option.None }
    var u3 = C16_3 { head: Option.None }
    let up0 = make_node::<@u0>(1)
    let up1 = make_node::<@u1>(1)
    let up2 = make_node::<@u2>(1)
    let up3 = make_node::<@u3>(1)

    let s_nat = sum_chain(Option.Some(np0)) + sum_chain(Option.Some(np1)) +
        sum_chain(Option.Some(np2)) + sum_chain(Option.Some(np3))
    let s_u32 = sum_chain(Option.Some(cp0)) + sum_chain(Option.Some(cp1)) +
        sum_chain(Option.Some(cp2)) + sum_chain(Option.Some(cp3))
    let s_u16 = sum_chain(Option.Some(up0)) + sum_chain(Option.Some(up1)) +
        sum_chain(Option.Some(up2)) + sum_chain(Option.Some(up3))

    let rt = roundtrip_4(np0, np1, np2, np3) +
        roundtrip_4(cp0, cp1, cp2, cp3) +
        roundtrip_4(up0, up1, up2, up3)

    // s_nat = 10, s_u32 = 8, s_u16 = 4 -> 22; rt = 22 -> 44 - 2 = 42
    return i32(s_nat + s_u32 + s_u16 + rt - 2)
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

struct @S1 { marker: i64 }
struct @S2 { marker: i64 }
struct @S3 { marker: i64 }
struct @S4 { marker: i64 }

// When `@a` and `@b` are aliased (`p1 == p2`), writing `p2.*.val` MUST be visible
// to the subsequent load `p1.*.val` even under `-O2` TBAA!
fn mutate_pair<@a, @b>(p1: Boxed<@a>@a, p2: Boxed<@b>@b, delta: i64) -> i64 {
    let before: i64 = p1.*.val
    p2.*.val = before + delta
    return p1.*.val
}

fn pick_second<T, U>(a: T, b: U) -> U {
    let _keep = a
    return b
}

fn forward_pair<@x, @y>(p1: Boxed<@x>@x, p2: Boxed<@y>@y) -> i64 {
    // Distinct call `(x, y)` and swapped `(y, x)` share 1 `pick_second`,
    // while aliased `(x, x)` stays distinct from `(x, y)`.
    let r1 = pick_second(p1, p2)
    let r2 = pick_second(p2, p1)
    let r3 = pick_second(p1, p1)
    return r1.*.tag + r2.*.tag + r3.*.tag
}

fn main() -> i32 {
    var s1 = S1 { marker: 1 }
    var s2 = S2 { marker: 2 }
    var s3 = S3 { marker: 3 }
    var s4 = S4 { marker: 4 }

    let b1: Boxed<@s1>@s1 = Boxed { val: 10, tag: 1 }@s1
    let b2: Boxed<@s2>@s2 = Boxed { val: 20, tag: 2 }@s2
    let b3: Boxed<@s3>@s3 = Boxed { val: 5, tag: 3 }@s3
    let b4: Boxed<@s4>@s4 = Boxed { val: 7, tag: 4 }@s4

    // Two distinct-scope calls: MUST share 1 `mutate_pair` instance (`eq = [0, 1]`).
    let d1 = mutate_pair(b1, b2, 3)   // b2.val = 13, returns b1.val = 10
    let d2 = mutate_pair(b3, b4, 4)   // b4.val = 9, returns b3.val = 5

    // Two aliased-scope calls: MUST get a SEPARATE `$seq_0_0` instance (`eq = [0, 0]`)
    // and share it between `@s1` and `@s2`!
    // Under `-O2`, TBAA MUST NOT forward stale `before` past `p2.*.val = before + delta`.
    let a1 = mutate_pair(b1, b1, 7)   // b1.val = 17, returns 17
    let a2 = mutate_pair(b2, b2, -8)  // b2.val = 13 - 8 = 5, returns 5

    // forward_pair with distinct scopes: r1.tag(2) + r2.tag(1) + r3.tag(1) = 4
    let fp = forward_pair(b1, b2)

    // d1(10) + d2(5) + a1(17) + a2(5) + fp(4) + 1 = 42
    return i32(d1 + d2 + a1 + a2 + fp + 1)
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

struct Alpha { v: i64 }
struct Beta { v: i64 }

impl Score for Alpha {
    fn score(self: Self^) -> i64 {
        return self.v + 10
    }
}

impl Score for Beta {
    fn score(self: Self^) -> i64 {
        return self.v * 3
    }
}

fn eval_score<T: Score>(x: T^) -> i64 {
    return x.score()
}

struct Node { val: i64 }
struct @DA { marker: i64 }
struct @DB { marker: i64 }

struct DropAddOne<@w> { node: Node@w }
struct DropAddTen<@w> { node: Node@w }

impl<@w> Drop for DropAddOne<@w> {
    fn drop(self: Self~) {
        self.node.val = self.node.val + 1
    }
}

impl<@w> Drop for DropAddTen<@w> {
    fn drop(self: Self~) {
        self.node.val = self.node.val + 10
    }
}

fn consume_generic<T>(x: T) {
    let _gone = x
}

fn drop_in_two_scopes<@a, @b>(na: Node@a, nb: Node@b) {
    consume_generic(DropAddOne { node: na })
    consume_generic(DropAddOne { node: nb })
    consume_generic(DropAddTen { node: na })
    consume_generic(DropAddTen { node: nb })
}

fn main() -> i32 {
    let a = Alpha { v: 2 }   // score = 12
    let b = Beta { v: 3 }    // score = 9
    let sc = eval_score(a^) + eval_score(b^) // 21

    var da = DA { marker: 0 }
    var db = DB { marker: 0 }
    let na = Node { val: 0 }@da
    let nb = Node { val: 0 }@db
    drop_in_two_scopes(na, nb)
    // na.val = 1 + 10 = 11, nb.val = 1 + 10 = 11 -> 22
    // sc(21) + na(11) + nb(11) - 1 = 42
    return i32(sc + na.val + nb.val - 1)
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
// 5. Measured Compile-Time, IR Function Count, and Stripped Binary Size A/B
//    Benchmark on a 32-Scope Generic Program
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

    let (unshared_mod_fns, unshared_ir_defs, unshared_hits, unshared_o0_ms, unshared_o0_bytes) =
        compile_variant("bench32_unshared_o0", false, "-O0");
    let (shared_mod_fns, shared_ir_defs, shared_hits, shared_o0_ms, shared_o0_bytes) =
        compile_variant("bench32_shared_o0", true, "-O0");
    let (_, _, _, unshared_o2_ms, unshared_o2_bytes) =
        compile_variant("bench32_unshared_o2", false, "-O2");
    let (_, _, _, shared_o2_ms, shared_o2_bytes) =
        compile_variant("bench32_shared_o2", true, "-O2");

    eprintln!(
        "\n[G10.10 32-scope A/B benchmark]\n\
         \x20 UNSHARED: module_fns={unshared_mod_fns}, llvm_defines={unshared_ir_defs}, shared_hits={unshared_hits}, O0_ms={unshared_o0_ms}, O0_bytes={unshared_o0_bytes}, O2_ms={unshared_o2_ms}, O2_bytes={unshared_o2_bytes}\n\
         \x20 SHARED:   module_fns={shared_mod_fns}, llvm_defines={shared_ir_defs}, shared_hits={shared_hits}, O0_ms={shared_o0_ms}, O0_bytes={shared_o0_bytes}, O2_ms={shared_o2_ms}, O2_bytes={shared_o2_bytes}"
    );

    // Sharing MUST dramatically reduce emitted IR function definitions (at least 4x fewer!).
    assert!(
        shared_ir_defs * 4 <= unshared_ir_defs,
        "expected >=4x reduction in LLVM IR definitions with sharing enabled: shared={shared_ir_defs}, unshared={unshared_ir_defs}"
    );
    assert!(
        shared_hits >= 100,
        "expected >=100 sharing hits across 32 scopes, got {shared_hits}"
    );
    assert!(
        shared_o0_bytes < unshared_o0_bytes,
        "expected shared O0 stripped binary ({shared_o0_bytes} B) < unshared ({unshared_o0_bytes} B)"
    );
    assert!(
        shared_o2_bytes <= unshared_o2_bytes,
        "expected shared O2 stripped binary ({shared_o2_bytes} B) <= unshared ({unshared_o2_bytes} B)"
    );
}
