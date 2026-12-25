//! End-to-end dual-backend (`clang-o0`, `clang-o2`, and `llvmapi-o0`/`llvmapi-o2` when enabled)
//! and independent `zil-check` verification tests for ZIL 0.10 assignment & borrow semantics:
//! - Plain `=` always writes the selected LHS place (never auto-derefs by RHS/expected/var)
//! - Explicit `.*` diagnostics on `p = 0;`, `p = q + 0;`, `let n: i32 = p;`
//! - 1-level scalar borrow auto-read (`T^`/`T~` for ints, floats, `bool`) across built-in
//!   arithmetic, wrapping, bitwise, prefix unary, logical short-circuit, comparison, conditions,
//!   indexing, slicing, and checked numeric conversions (with typed & inferred literals)
//! - In-place compound assignment (`p += x` ≡ `p.* += x`) with single LHS/index evaluation and
//!   preserved overflow checks
//! - Reference containers (`items[i] = q;` vs `items[i].* = v;` vs `items[idx()] += 1;`)
//! - Strict boundaries: no recursive deref (`i32^^`), no raw/scope/option/error/generic auto-read,
//!   shared write rejection, borrow escape rejection, generic forwarding, closure capture, and
//!   handle vs target borrowing (`p^` vs `p.*^`, `h^` vs `h.*^` vs `h.x^`).

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use zil_base::{Phase, ResultCategory};
use zil_driver::{
    CodegenOptions, CompilationSession, CompileOptions, NativeBackend, Optimization, Stage,
};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("zil-010-borrow-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn write_source(dir: &Path, filename: &str, src: &str) -> PathBuf {
    let path = dir.join(filename);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("create parent dirs");
    }
    std::fs::write(&path, src).expect("write source");
    path
}

fn dual_configs() -> Vec<(&'static str, NativeBackend, Optimization)> {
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

fn build_and_run_dual(dir: &Path, tag: &str, src: &str) -> i32 {
    let entry = write_source(dir, &format!("{tag}.zil"), src);
    let mut expected_code: Option<i32> = None;
    for (label, backend, opt) in dual_configs() {
        let exe = dir.join(format!("bin-{tag}-{label}{}", std::env::consts::EXE_SUFFIX));
        let mut session = CompilationSession::new();
        let report = session.compile_path(
            &entry,
            &CompileOptions {
                stop_after: Stage::Build,
                optimization: opt,
                backend,
                output: Some(exe.clone()),
                codegen: CodegenOptions { units: 1, jobs: 1 },
                ..CompileOptions::default()
            },
        );
        assert_eq!(
            report.status,
            ResultCategory::Success,
            "[{tag}/{label}] build failed at {:?}: {:?}",
            report.phase,
            report.diagnostics
        );
        assert_eq!(
            report.verification_runs, 1,
            "[{tag}/{label}] expected independent zil-check run"
        );
        let output = Command::new(&exe)
            .stdin(Stdio::null())
            .output()
            .unwrap_or_else(|e| panic!("[{tag}/{label}] run failed: {e}"));
        let code = output.status.code().unwrap_or(-1);
        if let Some(prev) = expected_code {
            assert_eq!(
                code, prev,
                "[{tag}/{label}] exit code diverged from previous backend"
            );
        } else {
            expected_code = Some(code);
        }
    }
    expected_code.expect("at least one backend")
}

fn assert_rejected_with(
    dir: &Path,
    tag: &str,
    src: &str,
    expected_phase: Option<Phase>,
    expected_code_prefix: &str,
    expected_note_substr: Option<&str>,
) {
    let entry = write_source(dir, &format!("{tag}.zil"), src);
    let mut session = CompilationSession::new();
    let report = session.compile_path(
        &entry,
        &CompileOptions {
            stop_after: Stage::Verify,
            ..CompileOptions::default()
        },
    );
    assert_eq!(
        report.status,
        ResultCategory::SafeReject,
        "[{tag}] expected SafeReject, got {:?}: {:?}",
        report.status,
        report.diagnostics
    );
    if let Some(phase) = expected_phase {
        assert_eq!(
            report.phase, phase,
            "[{tag}] wrong phase: {:?}",
            report.diagnostics
        );
    }
    assert!(
        report
            .diagnostics
            .iter()
            .any(|d| d.code.starts_with(expected_code_prefix)),
        "[{tag}] expected diagnostic prefix `{expected_code_prefix}`, got {:?}",
        report.diagnostics
    );
    if let Some(substr) = expected_note_substr {
        assert!(
            report
                .diagnostics
                .iter()
                .any(|d| d.notes.iter().any(|n| n.contains(substr)) || d.message.contains(substr)),
            "[{tag}] expected guidance `{substr}`, got {:?}",
            report.diagnostics
        );
    }
}

#[test]
fn plain_assign_vs_compound_assign_and_snapshot_semantics() {
    let dir = temp_dir("assign-vs-compound");

    // Scenario 1: `var x = 10; let p = x~; p += 1; p.* = 0;` + snapshot `let n = p.*;`
    let pos1 = r#"
fn main() -> i32 {
    var x = 10;
    let p = x~;
    p += 1;
    let n = p.*;
    p.* = 0;
    if x == 0 && n == 11 { 42 } else { 1 }
}
"#;
    assert_eq!(
        build_and_run_dual(&dir, "pos_let_mut_ref_compound", pos1),
        42
    );

    // Scenario 2a: `var x = 10; var y = 42; var p = x~; let q = y~; p = q; p += 1;` -> x=10, y=43
    let pos2a = r#"
fn main() -> i32 {
    var x = 10;
    var y = 42;
    var p = x~;
    let q = y~;
    p = q;
    p += 1;
    if x == 10 && y == 43 { 42 } else { 1 }
}
"#;
    assert_eq!(
        build_and_run_dual(&dir, "pos_rebind_then_compound", pos2a),
        42
    );

    // Scenario 2b: `p.* = q + 0; p += 1;` -> x=43, y=42
    let pos2b = r#"
fn main() -> i32 {
    var x = 10;
    var y = 42;
    var p = x~;
    let q = y~;
    p.* = q + 0;
    p += 1;
    if x == 43 && y == 42 { 42 } else { 1 }
}
"#;
    assert_eq!(
        build_and_run_dual(&dir, "pos_deref_assign_rhs_scalar_read", pos2b),
        42
    );

    // Separate rejections (each compiled independently so none masks another):
    // 1. `let p = x~; p = 0;` -> rejected with explicit `.*` suggestion.
    assert_rejected_with(
        &dir,
        "neg_let_p_assign_zero",
        "fn main() -> i32 { var x = 10; let p = x~; p = 0; 0 }\n",
        Some(Phase::Types),
        "E-",
        Some(".*"),
    );

    // 2. `var p = x~; p = 0;` -> rejected with explicit `.*` suggestion.
    assert_rejected_with(
        &dir,
        "neg_var_p_assign_zero",
        "fn main() -> i32 { var x = 10; var p = x~; p = 0; 0 }\n",
        Some(Phase::Types),
        "E-TYPE-MISMATCH",
        Some(".*"),
    );

    // 3. `let n: i32 = p;` -> rejected with explicit `.*` suggestion.
    assert_rejected_with(
        &dir,
        "neg_let_n_from_mut_ref",
        "fn main() -> i32 { var x = 10; let p = x~; let n: i32 = p; n }\n",
        Some(Phase::Types),
        "E-TYPE-MISMATCH",
        Some(".*"),
    );

    // 4. `let n: i32 = p;` for shared ref -> rejected with explicit `.*` suggestion.
    assert_rejected_with(
        &dir,
        "neg_let_n_from_shared_ref",
        "fn main() -> i32 { let x = 10; let p = x^; let n: i32 = p; n }\n",
        Some(Phase::Types),
        "E-TYPE-MISMATCH",
        Some(".*"),
    );

    // 5. `p = q + 0;` -> rejected with explicit `.*` suggestion.
    assert_rejected_with(
        &dir,
        "neg_rebind_p_with_q_plus_zero",
        "fn main() -> i32 { var x = 10; var y = 42; var p = x~; let q = y~; p = q + 0; p += 1; 0 }\n",
        Some(Phase::Types),
        "E-TYPE-MISMATCH",
        Some(".*"),
    );
}

#[test]
fn reference_containers_single_eval_generic_forwarding_and_closure_capture() {
    let dir = temp_dir("ref-containers");

    // Reference container slot assign vs target assign + single evaluation of index in `+=`
    // + generic forwarding + closure capture + handle/target borrow distinction (`p^` vs `p.*^`,
    // `h^` vs `h.*^` vs `h.x^`, domain pointer identity `==`).
    let pos = r#"
struct Node { x: i32, }

fn bump<@a>(p: i32~a) {
    p += 5;
}

fn read_nested<@a, @b>(pp: (i32~a)^b) -> i32 {
    pp.*.*
}

fn read_handle_slot<@s, @a>(hp: (Node@s)^a) -> i32 {
    hp.*.x
}

fn main() -> i32 {
    var a = 10;
    var b = 20;
    var c = 30;
    var items: [i32~; 2] = [a~, b~];
    let q = c~;
    // Slot rebinding: items[0] now borrows c (30), a stays 10.
    items[0usize] = q;
    // Target write: writes through items[0] into c -> 35.
    items[0usize].* = 35;
    // Single-eval index in compound assignment: idx_calls must be 1!
    var idx_calls = 0;
    items[{ idx_calls += 1; 1usize }] += 7;
    // Now c == 35, b == 27, a == 10, idx_calls == 1.
    // Test generic forwarding and closure capture on `let r = ...~`.
    var acc = 0;
    {
        let r = acc~;
        bump(r);
        var inc = () => { r += 3; };
        inc();
        // `r^` borrows `r` itself (`(i32~)^`), `r.*^` borrows target (`i32^`).
        let rr = r^;
        let tv = r.*^;
        let check1 = read_nested(rr) + tv;
        if check1 != 16 { return 2; }
    }
    // Domain pointer handle borrow vs target borrow vs field borrow + identity equality.
    var scope_ok = 0;
    s: {
        let h1 = Node { x: 11 }@s;
        let h2 = Node { x: 11 }@s;
        let same_id = h1 == h1;
        let diff_id = h1 != h2;
        let slot_ref = h1^;
        let target_ref = h1.*^;
        let field_ref = h1.x^;
        if same_id && diff_id && read_handle_slot(slot_ref) == 11 && target_ref.x == 11 && field_ref == 11 {
            scope_ok = 1;
        }
    }
    if a == 10 && b == 27 && c == 35 && idx_calls == 1 && acc == 8 && scope_ok == 1 {
        42
    } else {
        1
    }
}
"#;
    assert_eq!(
        build_and_run_dual(&dir, "pos_ref_containers_and_handles", pos),
        42
    );
}

#[test]
fn scalar_auto_read_all_builtin_ops_and_strict_boundaries() {
    let dir = temp_dir("scalar-ops");

    // All permitted 1-level scalar borrow operations (typed & inferred literals included).
    let pos = r#"
fn main() -> i32 {
    var a: i32 = 10;
    var b: i32 = 3;
    var flag: bool = true;
    var other: bool = false;
    var bits: u32 = 0x0Fu32;
    var idx_v: usize = 1usize;
    var hi_v: usize = 3usize;
    var flt: f64 = 2.5f64;

    let pa = a^;
    let pb = b~;
    let pf = flag^;
    let po = other~;
    let pbits = bits~;
    let pidx = idx_v^;
    let phi = hi_v^;
    let pflt = flt^;

    // Arithmetic + inferred/typed literals + wrapping + unary neg
    let s1 = pa + pb + 1 + (2 + pa);
    let s2 = (pa +% 5) -% (pb *% 2);
    let s3 = -pa;
    // Bitwise + unary not + compound bitwise/xor
    pbits &= 0x07u32;
    pbits |= 0x10u32;
    pbits |^= 0x01u32;
    let b1 = (pbits << 1u32) >> 1u32;
    let b2 = !pbits;
    // Logical short-circuit + unary not + conditions + match guard
    var sc_hit = 0;
    let l1 = pf || { sc_hit = 1; true };
    let l2 = po && { sc_hit = 1; true };
    let l3 = !po;
    var cond_sum = 0;
    if pf { cond_sum += 1; }
    var countdown = 2;
    let pc = countdown~;
    while pc > 0 {
        pc -= 1;
        cond_sum += 1;
    }
    let guard_ok = 7 match {
        v if pf == true => v,
        _ => 0,
    };
    // Index & slice bounds + checked numeric conversion
    let arr: [i32; 4] = [10, 20, 30, 40];
    let elem = arr[pidx];
    let sl = arr[pidx..phi]^;
    let conv_i64 = i64(pa) + i64(pb);
    let flt_ok = (pflt + 1.5f64) == 4.0f64;

    if s1 == 26
        && s2 == 9
        && s3 == -10
        && b1 == 0x16u32
        && b2 == !0x16u32
        && l1 && !l2 && l3 && sc_hit == 0
        && cond_sum == 3
        && guard_ok == 7
        && elem == 20
        && sl.len() == 2i64
        && conv_i64 == 13i64
        && flt_ok
    {
        42
    } else {
        1
    }
}
"#;
    assert_eq!(build_and_run_dual(&dir, "pos_scalar_all_ops", pos), 42);

    // All strict boundary rejections (each compiled separately!).
    let neg_cases: &[(&str, &str, Option<Phase>, &str)] = &[
        // Shared write rejected for both `let` and `var` bindings holding `T^`
        (
            "neg_shared_let_compound",
            "fn main() -> i32 { let x = 10; let p = x^; p += 1; 0 }\n",
            Some(Phase::Types),
            "E-ASSIGN-IMMUTABLE",
        ),
        (
            "neg_shared_var_compound",
            "fn main() -> i32 { let x = 10; var p = x^; p += 1; 0 }\n",
            Some(Phase::Types),
            "E-ASSIGN-IMMUTABLE",
        ),
        // No recursive auto-deref (`i32^^`)
        (
            "neg_double_ref_arith",
            "fn main() -> i32 { let x = 10; let p = x^; let pp = p^; pp + 1 }\n",
            Some(Phase::Types),
            "E-",
        ),
        (
            "neg_double_ref_compound",
            "fn main() -> i32 { var x = 10; var p = x~; let pp = p~; pp += 1; 0 }\n",
            Some(Phase::Types),
            "E-",
        ),
        // Raw pointer does not auto-read
        (
            "neg_raw_ptr_arith",
            "fn main() -> i32 { let x = 10; let r = x.^&; trust { r + 1 } }\n",
            Some(Phase::Types),
            "E-",
        ),
        // Scope pointer does not auto-read
        (
            "neg_scope_ptr_arith",
            "fn main() -> i32 { s: { let h = 10@s; h + 1 } }\n",
            Some(Phase::Types),
            "E-",
        ),
        // Optional / ErrorUnion / `??` / `!` / `??=` do not scalar-auto-deref
        (
            "neg_ref_to_option_coalesce",
            "fn main() -> i32 { let o: i32? = Option.Some(1); let r = o^; r ?? 0 }\n",
            Some(Phase::Types),
            "E-OPERATOR-TYPE",
        ),
        (
            "neg_ref_to_option_coalesce_assign",
            "fn main() -> i32 { var o: i32? = Option.None; let r = o~; r ??= 1; 0 }\n",
            Some(Phase::Types),
            "E-OPERATOR-TYPE",
        ),
        (
            "neg_ref_to_err_propagate",
            "struct E {}\nfn f() -> i32!E { let v: i32!E = 1; let r = v^; r! }\nfn main() -> i32 { 0 }\n",
            Some(Phase::Types),
            "E-",
        ),
        // Unproved generic `T^` does not auto-read
        (
            "neg_unproved_generic_arith",
            "fn add<T>(a: T^, b: T^) -> T { a + b }\nfn main() -> i32 { let x = 1; add(x^, x^) }\n",
            Some(Phase::Types),
            "E-",
        ),
        // Shared borrow cannot call consuming `Fn`
        (
            "neg_shared_ref_consuming_fn",
            "fn call_once<F: Fn() -> i32>(f: F^) -> i32 { f() }\nfn main() -> i32 { 0 }\n",
            Some(Phase::Types),
            "E-",
        ),
        // Borrow escape rejected
        (
            "neg_borrow_escape",
            "fn escape() -> i32^ { let x = 10; x^ }\nfn main() -> i32 { 0 }\n",
            None,
            "E-",
        ),
    ];

    for &(tag, src, phase, code) in neg_cases {
        assert_rejected_with(&dir, tag, src, phase, code, None);
    }
}

#[test]
fn eval_order_and_domain_handle_slot_writes_native() {
    let dir = temp_dir("eval_order_and_domain_slot");

    let pos_eval = r#"
struct Node { x: i32, }

fn main() -> i32 {
    // 1. Plain index assignment snapshots LHS index before RHS mutates it.
    var a = [1, 2];
    var i = 0usize;
    a[i] = { i = 1usize; 9 };
    let r1 = a[0usize] * 10 + a[1usize]; // 92

    // 2. Compound assignment on ref array snapshots index before RHS mutates it.
    var x = 10;
    var y = 20;
    let refs = [x~, y~];
    var j = 0usize;
    refs[j] += { j = 1usize; 2 };
    let r2 = x * 100 + y; // 1220

    // 3. Binary scalar read snapshots LHS before RHS mutates the same borrow.
    var sx = 10;
    let sp = sx~;
    let r3 = sp + { sp += 2; 0 }; // 10 (and sx == 12)

    // 4. Domain handle slot exclusive borrow write (`r.* = Node{...}@s`).
    let r4 = s: {
        var h = Node { x: 10 }@s;
        let r = h~;
        r.* = Node { x: 42 }@s;
        h.x
    }; // 42

    if r1 == 92 && r2 == 1220 && r3 == 10 && sx == 12 && r4 == 42 {
        42
    } else {
        1
    }
}
"#;
    assert_eq!(
        build_and_run_dual(&dir, "pos_eval_order_domain_slot", pos_eval),
        42
    );
}

#[test]
fn eval_order_operands_handle_pinning_and_rebind_conflict_regressions() {
    let dir = temp_dir("eval_order_pinning_audit");

    let pos_eval = r#"
struct BoxI { v: i32, }
struct Node { x: i32, }

fn first_i32(a: i32, b: i32) -> i32 { a }
fn first_box(a: BoxI, b: i32) -> i32 { a.v }
fn ret_ten(x: i32) -> i32 { 10 }
fn ret_twenty(x: i32) -> i32 { 20 }
fn plus_ten(x: i32) -> i32 { x + 10 }
fn plus_hundred(x: i32) -> i32 { x + 100 }
fn make_adder(k: i32) -> #Fn^(i32) -> i32 => move (x: i32) -> i32 => x + k;

fn main() -> i32 {
    // 1. Call arg snapshot (Copy & non-Copy).
    var x1 = 10;
    let r_arg = first_i32(x1, { x1 = 20; 1 }); // 10

    var b1 = BoxI { v: 10 };
    let r_arg_nc = first_box(b1, { b1 = BoxI { v: 20 }; 1 }); // 10

    // 2. Indirect callee snapshot before impure argument mutates callee variable.
    var fp: fn(i32) -> i32 = ret_ten;
    let r_callee = fp({ fp = ret_twenty; 0 }); // 10

    // 3. Tuple & record operand left-to-right snapshots (Copy & non-Copy).
    var x2 = 10;
    let t1 = (x2, { x2 = 20; 1 }); // t1.0 == 10
    var b2 = BoxI { v: 10 };
    let t2 = (b2, { b2 = BoxI { v: 20 }; 1 }); // t2.0.v == 10
    var x3 = 10;
    let rec = Node { x: x3 };
    let t3 = (rec.x, { x3 = 20; 1 }); // 10

    // 4. Scope handle rebind during compound assign pins original target handle!
    let r_handle = s: {
        var hx = Node { x: 10 }@s;
        let hy = Node { x: 20 }@s;
        var h = hx;
        h.x += { h = hy; 1 };
        hx.x * 100 + hy.x
    }; // 1120 (hx.x == 11, hy.x == 20)

    // 5. Pipeline left-to-right evaluation with mutation, indirect callee, and factory.
    var pm = 10;
    let r_pipe_mut = pm |> ((v: i32) -> i32 => { pm = 20; v + 13 }); // 23
    var pf: fn(i32) -> i32 = plus_ten;
    let r_pipe_ind = 10 |> { let g = pf; pf = plus_hundred; g }; // 20
    var pk = 10;
    let r_pipe_fac = 10 |> make_adder({ let k = pk; pk = 100; k }); // 20

    if r_arg == 10
        && r_arg_nc == 10
        && r_callee == 10
        && t1.0 == 10
        && t2.0.v == 10
        && t3.0 == 10
        && r_handle == 1120
        && r_pipe_mut == 23
        && r_pipe_ind == 20
        && r_pipe_fac == 20
    {
        42
    } else {
        1
    }
}
"#;
    assert_eq!(
        build_and_run_dual(&dir, "pos_eval_order_pinning", pos_eval),
        42
    );

    // 6. Rebinding a mutable reference while pinned for LHS compound/plain assign
    //    must be safely rejected by the borrow solver (never silently writing to wrong target!).
    let rebind_negs: &[(&str, &str)] = &[
        (
            "neg_pin_ref_compound_rebind",
            "fn main() -> i32 { var x = 10; var y = 20; var p = x~; p += { p = y~; 1 }; x }\n",
        ),
        (
            "neg_pin_ref_explicit_deref_rebind",
            "fn main() -> i32 { var x = 10; var y = 20; var p = x~; p.* += { p = y~; 1 }; x }\n",
        ),
        (
            "neg_pin_ref_array_rebind",
            "fn main() -> i32 { var x = 10; var y = 20; var a = [x~]; a[0usize] += { a = [y~]; 1 }; x }\n",
        ),
    ];
    for &(tag, src) in rebind_negs {
        assert_rejected_with(&dir, tag, src, None, "E-SAFETY-SOLVE", None);
    }
}

#[test]
fn closure_factory_eval_order_immediate_move_and_shared_slot_pin_regressions() {
    let dir = temp_dir("eval_order_move_slot_pin_audit");

    let pos_cases: &[(&str, &str, i32)] = &[
        (
            "pos_var_ref_self_deref_add",
            r#"
fn bump(v: i32) -> i32 => v + 1;
fn main() -> i32 {
    var x = 10;
    var p = x~;
    p += bump(p.*);
    x
}
"#,
            21,
        ),
        (
            "pos_let_ref_self_deref_add_ctl",
            r#"
fn bump(v: i32) -> i32 => v + 1;
fn main() -> i32 {
    var x = 10;
    let p = x~;
    p += bump(p.*);
    x
}
"#,
            21,
        ),
        (
            "pos_var_ref_sibling_field_add",
            r#"
struct Pair { a: i32, b: i32, }
fn bump(v: i32) -> i32 => v + 1;
fn main() -> i32 {
    var x = Pair { a: 10, b: 20 };
    var p = x~;
    p.a += bump(p.b);
    x.a
}
"#,
            31,
        ),
        (
            "pos_let_ref_sibling_field_add_ctl",
            r#"
struct Pair { a: i32, b: i32, }
fn bump(v: i32) -> i32 => v + 1;
fn main() -> i32 {
    var x = Pair { a: 10, b: 20 };
    let p = x~;
    p.a += bump(p.b);
    x.a
}
"#,
            31,
        ),
        (
            "pos_closure_factory_eval_before_args",
            r#"
fn make(k: i32) -> #Fn^(i32) -> i32 => move (x: i32) -> i32 => k + x;
fn main() -> i32 {
    var n = 10;
    make(n)({ n = 20; 1 })
}
"#,
            11,
        ),
        (
            "pos_closure_factory_block_eval_before_args",
            r#"
fn make(k: i32) -> #Fn^(i32) -> i32 => move (x: i32) -> i32 => k + x;
fn main() -> i32 {
    var n = 10;
    { let c = make(n); n = 11; c }({ n = 20; 2 })
}
"#,
            12,
        ),
        (
            "pos_closure_factory_early_return_runs_factory_side_effects",
            r#"
struct Guard { log: Cell<i32>^, }
impl Drop for Guard { fn drop(self~) { self.log.set(self.log.get() + 10); } }
fn make(c: Cell<i32>^) -> #Fn(i32) -> i32 {
    let g = Guard { log: c };
    move (x: i32) -> i32 => { _ = g.log; x }
}
fn run(c: Cell<i32>^) -> i32 {
    make(c)({ return 0; })
}
fn main() -> i32 {
    let c = Cell.new(0);
    _ = run(c^);
    c.get()
}
"#,
            10,
        ),
        (
            "pos_drop_arg_eval_order_and_early_return",
            r#"
struct Guard { v: i32, log: Cell<i32>^, }
impl Drop for Guard { fn drop(self~) { self.log.set(self.log.get() + self.v); } }
fn take_two(a: Guard, b: i32) -> i32 => a.v + b;
fn run_early(c: Cell<i32>^) -> i32 {
    take_two(Guard { v: 10, log: c }, { return 2; })
}
fn main() -> i32 {
    let c = Cell.new(0);
    let early = run_early(c^) + c.get();
    let c2 = Cell.new(0);
    let both = take_two(Guard { v: 10, log: c2^ }, 21);
    if early == 12 && both == 31 && c2.get() == 10 { 42 } else { 1 }
}
"#,
            42,
        ),
        (
            "pos_move_saved_before_consume_ctl",
            r#"
struct Guard { n: i32, }
impl Drop for Guard { fn drop(self~) {} }
fn consume(g: Guard, k: i32) -> i32 => g.n + k;
fn main() -> i32 {
    let g = Guard { n: 10 };
    let v = g.n;
    consume(g, v - 9)
}
"#,
            11,
        ),
        (
            "pos_fn_mut_nested_apply_twice",
            r#"
fn apply_twice(x: i32, var f: #Fn~(i32) -> i32) -> i32 => f(f(x));
fn main() -> i32 {
    var step = 3;
    var adder = (v: i32) -> i32 => {
        step += 1;
        v + step
    };
    let r_ref = apply_twice(1, adder~);
    let r_own = apply_twice(1, adder);
    if r_ref == 10 && r_own == 14 { 42 } else { 1 }
}
"#,
            42,
        ),
    ];
    for &(tag, src, want) in pos_cases {
        assert_eq!(build_and_run_dual(&dir, tag, src), want, "case {tag}");
    }

    // Immediate Move materialization + mutable closure slot pinning rejections.
    let neg_cases: &[(&str, &str)] = &[
        (
            "neg_move_then_read_bare",
            "struct G { n: i32, }\nimpl Drop for G { fn drop(self~) {} }\nfn consume(g: G, k: i32) -> i32 => g.n + k;\nfn main() -> i32 { let g = G { n: 10 }; consume(g, g.n) }\n",
        ),
        (
            "neg_move_then_read_block",
            "struct G { n: i32, }\nimpl Drop for G { fn drop(self~) {} }\nfn consume(g: G, k: i32) -> i32 => g.n + k;\nfn main() -> i32 { let g = G { n: 10 }; consume(g, { g.n }) }\n",
        ),
        (
            "neg_move_then_read_call",
            "struct G { n: i32, }\nimpl Drop for G { fn drop(self~) {} }\nfn id(x: i32) -> i32 => x;\nfn consume(g: G, k: i32) -> i32 => g.n + k;\nfn main() -> i32 { let g = G { n: 10 }; consume(g, id(g.n)) }\n",
        ),
        (
            "neg_move_then_read_binary",
            "struct G { n: i32, }\nimpl Drop for G { fn drop(self~) {} }\nfn consume(g: G, k: i32) -> i32 => g.n + k;\nfn main() -> i32 { let g = G { n: 10 }; consume(g, g.n + 1) }\n",
        ),
        (
            "neg_move_then_read_convert",
            "struct G { n: i32, }\nimpl Drop for G { fn drop(self~) {} }\nfn consume(g: G, k: i32) -> i32 => g.n + k;\nfn main() -> i32 { let g = G { n: 10 }; consume(g, g.n:>i32) }\n",
        ),
        (
            "neg_move_then_read_tuple",
            "struct G { n: i32, }\nimpl Drop for G { fn drop(self~) {} }\nfn main() -> i32 { let g = G { n: 10 }; let t = (g, g.n + 1); t.0.n + t.1 }\n",
        ),
        (
            "neg_closure_slot_rebind_in_arg",
            "fn make(k: i32) -> #Fn^(i32) -> i32 => move (x: i32) -> i32 => k + x;\nfn main() -> i32 { var c = make(10); c({ c = make(20); 1 }) }\n",
        ),
    ];
    for &(tag, src) in neg_cases {
        assert_rejected_with(&dir, tag, src, None, "E-SAFETY-SOLVE", None);
    }
}

#[test]
fn record_source_order_read_before_move_pool_and_fnmut_pinning_regressions() {
    let dir = temp_dir("eval_order_and_pinning");

    let pos_cases: &[(&str, &str, i32)] = &[
        (
            "pos_record_source_order_ba",
            r#"
struct S { a: i32, b: i32, }
fn main() -> i32 {
    var n = 0;
    let s = S { b: { n = n * 10 + 1; 1 }, a: { n = n * 10 + 2; 2 } };
    if s.a == 2 && s.b == 1 { n } else { 0 }
}
"#,
            12,
        ),
        (
            "pos_record_contextual_and_enum_source_order",
            r#"
struct S { a: i32, b: i32, }
enum E { Pair { a: i32, b: i32, }, }
fn main() -> i32 {
    var n1 = 0;
    let s: S = .{ b: { n1 = n1 * 10 + 1; 1 }, a: { n1 = n1 * 10 + 2; 2 } };
    var n2 = 0;
    let e = E.Pair { b: { n2 = n2 * 10 + 1; 1 }, a: { n2 = n2 * 10 + 2; 2 } };
    _ = s;
    _ = e;
    if n1 == 12 && n2 == 12 { 42 } else { 0 }
}
"#,
            42,
        ),
        (
            "pos_record_defaults_after_explicit_source_order",
            r#"
struct Log { v: Cell<i32>, }
fn record_step(log: Log^, digit: i32) -> i32 {
    log.v.set(log.v.get() * 10 + digit);
    digit
}
struct S { a: i32 = 10, b: i32 = 20, c: i32 = 30, }
fn main() -> i32 {
    var n = 0;
    let s = S { c: { n = n * 10 + 1; 3 }, a: { n = n * 10 + 2; 1 } };
    let log = Log { v: Cell.<i32>.new(0) };
    _ = record_step(log^, 4);
    if n == 12 && s.a == 1 && s.b == 20 && s.c == 3 && log.v.get() == 4 { 42 } else { 0 }
}
"#,
            42,
        ),
        (
            "pos_record_read_before_move_and_partial_drop",
            r#"
struct G { n: i32, }
impl Drop for G { fn drop(self~) {} }
struct T { g: G, v: i32, }
fn run_early(flag: bool) -> i32 {
    let s = T {
        g: G { n: 10 },
        v: { if flag { return 42; } 1 },
    };
    s.g.n + s.v
}
fn main() -> i32 {
    let g = G { n: 10 };
    let t = T { v: g.n + 1, g: g };
    if t.v == 11 && t.g.n == 10 && run_early(true) == 42 { 42 } else { 0 }
}
"#,
            42,
        ),
        (
            "pos_read_before_move_triple_and_tuple",
            r#"
struct G { n: i32, }
impl Drop for G { fn drop(self~) {} }
fn triple(x: i32, g: G, y: i32) -> i32 { _ = g; x + y }
fn main() -> i32 {
    let g1 = G { n: 20 };
    let a = triple(g1.n, g1, 1);
    let g2 = G { n: 20 };
    let t = (g2.n, g2, 1);
    let b = t.0 + t.2;
    if a == 21 && b == 21 { 42 } else { 0 }
}
"#,
            42,
        ),
        (
            "pos_fnmut_nested_and_array_idx_pin",
            r#"
fn make(k: i32) -> #Fn~(i32) -> i32 { var n = k; move (x: i32) -> i32 => { n += x; n } }
fn apply_twice(x: i64, var f: #Fn~(i64) -> i64) -> i64 { return f(f(x)); }
fn main() -> i32 {
    var c = make(10);
    let r1 = c(c(1));
    var d = make(10);
    var p = d~;
    let r2 = p(p(1));
    var step: i64 = 3;
    var adder = (v: i64) -> i64 => { step += 1; return v + step; };
    let r3 = apply_twice(1, adder~):>i32;
    var a = [make(10), make(20)];
    var i = 0usize;
    let r4 = a[i]({ i = 1usize; 1 });
    if r1 == 22 && r2 == 22 && r3 == 10 && r4 == 11 { 42 } else { 0 }
}
"#,
            42,
        ),
        (
            "pos_pool_receiver_first_and_nested_calls",
            r#"
fn main() -> i32 {
    var n1 = 0;
    var a1 = [Pool.<i32>.new()];
    let k1 = a1[{ n1 = n1 * 10 + 1; 0usize }].put({ n1 = n1 * 10 + 2; 42 });
    var n2 = 0;
    let r2 = a1[{ n2 = n2 * 10 + 1; 0usize }].get({ n2 = n2 * 10 + 2; k1 });
    _ = r2;
    var n3 = 0;
    let r3 = a1[{ n3 = n3 * 10 + 1; 0usize }].get_mut({ n3 = n3 * 10 + 2; k1 });
    _ = r3;
    var n4 = 0;
    let r4 = a1[{ n4 = n4 * 10 + 1; 0usize }].remove({ n4 = n4 * 10 + 2; k1 });
    _ = r4;
    var n5 = 0;
    let k5 = a1[{ n5 = n5 * 10 + 1; 0usize }]~.put({ n5 = n5 * 10 + 2; 9 });
    _ = k5;
    var p = Pool.<i32>.new();
    _ = p.put(10);
    let kp = p.put(p.len():>i32 + 41);
    let v_len = p.get(kp) match { Some(v) => v.*, None => 0 };
    let v_nested = p.remove(p.put(42)) ?? 0;
    if n1 == 12 && n2 == 12 && n3 == 12 && n4 == 12 && n5 == 12 && v_len == 42 && v_nested == 42 {
        42
    } else {
        0
    }
}
"#,
            42,
        ),
    ];
    for &(tag, src, want) in pos_cases {
        assert_eq!(build_and_run_dual(&dir, tag, src), want, "case {tag}");
    }

    let neg_cases: &[(&str, &str)] = &[
        (
            "neg_record_move_then_read_source_order",
            "struct G { n: i32, }\nimpl Drop for G { fn drop(self~) {} }\nstruct T { v: i32, g: G, }\nfn main() -> i32 { let g = G { n: 10 }; let t = T { g: g, v: g.n + 1 }; t.v }\n",
        ),
        (
            "neg_fnmut_rebind_owned",
            "fn make(k: i32) -> #Fn~(i32) -> i32 { var n = k; move (x: i32) -> i32 => { n += x; n } }\nfn main() -> i32 { var c = make(10); c({ c = make(20); 1 }) }\n",
        ),
        (
            "neg_fnmut_rebind_ref",
            "fn make(k: i32) -> #Fn~(i32) -> i32 { var n = k; move (x: i32) -> i32 => { n += x; n } }\nfn main() -> i32 { var c = make(10); var d = make(20); var p = c~; p({ p = d~; 1 }) }\n",
        ),
        (
            "neg_fnmut_deref_overwrite_let_ref",
            "fn make(k: i32) -> #Fn~(i32) -> i32 { var n = k; move (x: i32) -> i32 => { n += x; n } }\nfn main() -> i32 { var c = make(10); let p = c~; p({ p.* = make(30); 1 }) }\n",
        ),
        (
            "neg_fnmut_rebind_array",
            "fn make(k: i32) -> #Fn~(i32) -> i32 { var n = k; move (x: i32) -> i32 => { n += x; n } }\nfn main() -> i32 { var a = [make(10)]; a[0usize]({ a = [make(20)]; 1 }) }\n",
        ),
        (
            "neg_fnmut_rebind_array_elem",
            "fn make(k: i32) -> #Fn~(i32) -> i32 { var n = k; move (x: i32) -> i32 => { n += x; n } }\nfn main() -> i32 { var a = [make(10)]; a[0usize]({ a[0usize] = make(20); 1 }) }\n",
        ),
        (
            "neg_fnmut_nested_plus_rebind",
            "fn make(k: i32) -> #Fn~(i32) -> i32 { var n = k; move (x: i32) -> i32 => { n += x; n } }\nfn main() -> i32 { var c = make(10); c({ let v = c(1); c = make(20); v }) }\n",
        ),
        (
            "neg_pool_rebind_owned",
            "fn main() -> i32 { var p = Pool.<i32>.new(); let k = p.put({ p = Pool.<i32>.new(); 42 }); _ = k; 0 }\n",
        ),
        (
            "neg_pool_rebind_ref",
            "fn main() -> i32 { var p1 = Pool.<i32>.new(); var p2 = Pool.<i32>.new(); var r = p1~; let k = r.put({ r = p2~; 42 }); _ = k; 0 }\n",
        ),
        (
            "neg_pool_deref_overwrite_let_ref",
            "fn main() -> i32 { var p1 = Pool.<i32>.new(); let r = p1~; let k = r.put({ r.* = Pool.<i32>.new(); 42 }); _ = k; 0 }\n",
        ),
    ];
    for &(tag, src) in neg_cases {
        assert_rejected_with(&dir, tag, src, None, "E-SAFETY-SOLVE", None);
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn two_phase_reserve_domain_aliases_disjoint_siblings_and_methods() {
    let dir = temp_dir("two_phase_reserve_unified");

    let pos_cases: &[(&str, &str, i32)] = &[
        (
            "pos_struct_disjoint_sibling_with_nested_fnmut",
            r#"
struct Boxed<T> { cb: T, n: i32, }
fn make(k: i32) -> #Fn~(i32) -> i32 { var n = k; move (x: i32) -> i32 => { n += x; n } }
fn main() -> i32 {
    var pair = Boxed { cb: make(10), n: 1 };
    pair.cb({ pair.n = 2; pair.cb(pair.n) })
}
"#,
            24,
        ),
        (
            "pos_tuple_disjoint_sibling_with_nested_fnmut",
            r#"
fn make(k: i32) -> #Fn~(i32) -> i32 { var n = k; move (x: i32) -> i32 => { n += x; n } }
fn main() -> i32 {
    var pair = (make(10), 1);
    pair.0({ pair.1 = 2; pair.0(pair.1) })
}
"#,
            24,
        ),
        (
            "pos_domain_disjoint_sibling_and_alias_nested_fnmut",
            r#"
struct Boxed<T> { cb: T, n: i32, }
fn make(k: i32) -> #Fn~(i32) -> i32 { var n = k; move (x: i32) -> i32 => { n += x; n } }
fn main() -> i32 {
    s: {
        let x = Boxed { cb: make(10), n: 1 }@s;
        let y = x;
        let a = x.cb({ y.n = 2; x.cb(x.n) });
        let z = Boxed { cb: make(10), n: 1 }@s;
        let b = z.cb({ z.n = 1; z.cb(z.n) });
        if a == 24 && b == 22 { 42 } else { 0 }
    }
}
"#,
            42,
        ),
        (
            "pos_pool_disjoint_sibling_and_alias_nested",
            r#"
struct Boxed<T> { cb: T, n: i32, }
fn main() -> i32 {
    var pair = Boxed { cb: Pool.<i32>.new(), n: 1 };
    let a = pair.cb.remove({ pair.n = 2; pair.cb.put(40 + pair.n) }) ?? 0;
    let b = s: {
        let x = Boxed { cb: Pool.<i32>.new(), n: 1 }@s;
        let y = x;
        x.cb.remove(y.cb.put(42)) ?? 0
    };
    if a == 42 && b == 42 { 42 } else { 0 }
}
"#,
            42,
        ),
        (
            "pos_ordinary_method_two_phase_sync_and_go",
            r#"
struct Counter { n: i32, }
impl Counter {
    fn add(self~, v: i32) -> i32 { self.n += v; self.n }
}
fn main() -> i32 {
    var s1 = Counter { n: 21 };
    let r1 = s1.add(s1.n);

    var s2 = Counter { n: 21 };
    let p2 = s2~;
    let r2 = p2.add(p2.n);

    var s3 = Counter { n: 21 };
    let t3 = go s3.add(s3.n);
    let r3 = t3.wait();

    var s4 = Counter { n: 21 };
    let p4 = s4~;
    let t4 = go p4.add(p4.n);
    let r4 = t4.wait();

    if r1 == 42 && r2 == 42 && r3 == 42 && r4 == 42 && p4.n == 42 { 42 } else { 0 }
}
"#,
            42,
        ),
        (
            "pos_reserved_method_field_footprint",
            r#"
struct S { n: i32, m: i32 }
impl S {
    fn add(self~, delta: i32) -> i32 { self.n += delta; self.n }
    fn bump(self~) -> i32 { self.m += 2; self.m }
}
fn main() -> i32 {
    var s = S { n: 40, m: 0 };
    let a = s.add({ s.m = 2; s.m });
    let b = s.add(s.bump());
    let p = s~;
    let r = p.m~;
    let c = p.add(r.*) + r.*;
    let d = arena: {
        let x = S { n: 40, m: 0 }@arena;
        let y = x;
        x.add({ y.m = 2; y.m })
    };
    var dispatched = S { n: 40, m: 0 };
    let task = go dispatched.add({ dispatched.m = 2; dispatched.m });
    let e = task.wait();
    if a == 42 && b == 46 && c == 54 && d == 42 && e == 42 { 42 } else { 0 }
}
"#,
            42,
        ),
        (
            "pos_bounded_receiver_field_summary_with_two_phase_helper",
            r#"
struct State {
    items: Vec<i32>,
    dirty: i32,
}
impl State {
    fn mark_dirty(self~, delta: i32) {
        self.dirty += delta;
    }
    fn touch_with_live_item_loan(self~) -> i32 {
        let first = self.items[0usize]^;
        self.mark_dirty(self.dirty + 1);
        first.* + self.dirty
    }
}
fn main() -> i32 {
    var st = State { items: Vec.<i32>.new(), dirty: 1 };
    st.items.push(40);
    // first.* == 40, dirty becomes 1 + (1 + 1) = 3 => 43 - 1 == 42
    st.touch_with_live_item_loan() - 1
}
"#,
            42,
        ),
    ];
    for &(tag, src, want) in pos_cases {
        assert_eq!(build_and_run_dual(&dir, tag, src), want, "case {tag}");
    }

    let neg_cases: &[(&str, &str)] = &[
        (
            "neg_fnmut_replace_via_domain_alias",
            r#"
struct Boxed<T> { cb: T, n: i32, }
fn make(k: i32) -> #Fn~(i32) -> i32 { var n = k; move (x: i32) -> i32 => { n += x; n } }
fn main() -> i32 {
    s: {
        let x = Boxed { cb: make(10), n: 1 }@s;
        let y = x;
        x.cb({ let v = x.cb(1); y.cb = make(20); v })
    }
}
"#,
        ),
        (
            "neg_pool_replace_via_domain_alias",
            r#"
struct Boxed<T> { cb: T, n: i32, }
fn main() -> i32 {
    s: {
        let x = Boxed { cb: Pool.<i32>.new(), n: 1 }@s;
        let y = x;
        x.cb.remove({ let key = x.cb.put(42); y.cb = Pool.<i32>.new(); key }) ?? 0
    }
}
"#,
        ),
        (
            "neg_reserved_method_live_exclusive_field",
            r#"
struct S { n: i32, m: i32 }
impl S { fn add(self~, v: i32) -> i32 { self.n += v; self.n } }
fn main() -> i32 {
    var s = S { n: 40, m: 2 };
    let r = s.n~;
    s.add(r.*) + r.*
}
"#,
        ),
        (
            "neg_reserved_method_overlapping_field",
            r#"
struct S { n: i32, m: i32 }
impl S { fn add(self~, v: i32) -> i32 { self.n += v; self.n } }
fn main() -> i32 {
    d: {
        let x = S { n: 40, m: 0 }@d;
        let y = x;
        x.add({ y.n = 2; y.m })
    }
}
"#,
        ),
        (
            "neg_task_receiver_write_during_args",
            r#"
struct S { n: i32, m: i32 }
impl S { fn add(self~, v: i32) -> i32 { self.n += v; self.n } }
fn main() -> i32 {
    var s = S { n: 40, m: 2 };
    let task = go s.add({ s.n = 2; s.m });
    task.wait()
}
"#,
        ),
        (
            "neg_reserved_unused_receiver_replaced",
            r#"
struct S { n: i32 }
impl S { fn accept(self~, v: i32) -> i32 { v } }
fn main() -> i32 {
    var s = S { n: 1 };
    s.accept({ s = S { n: 2 }; 42 })
}
"#,
        ),
        (
            "neg_method_receiver_rebind_owned",
            r#"
struct Counter { n: i32, }
impl Counter { fn add(self~, v: i32) -> i32 { self.n += v; self.n } }
fn main() -> i32 {
    var s = Counter { n: 10 };
    s.add({ s = Counter { n: 100 }; 1 })
}
"#,
        ),
        (
            "neg_method_receiver_rebind_ref",
            r#"
struct Counter { n: i32, }
impl Counter { fn add(self~, v: i32) -> i32 { self.n += v; self.n } }
fn main() -> i32 {
    var s1 = Counter { n: 10 };
    var s2 = Counter { n: 100 };
    var p = s1~;
    p.add({ p = s2~; 1 })
}
"#,
        ),
        (
            "neg_method_receiver_replace_via_domain_alias",
            r#"
struct Counter { n: i32, }
impl Counter { fn add(self~, v: i32) -> i32 { self.n += v; self.n } }
struct Boxed { c: Counter, }
fn main() -> i32 {
    s: {
        let x = Boxed { c: Counter { n: 10 } }@s;
        let y = x;
        x.c.add({ y.c = Counter { n: 100 }; 1 })
    }
}
"#,
        ),
    ];
    for &(tag, src) in neg_cases {
        assert_rejected_with(&dir, tag, src, None, "E-SAFETY-SOLVE", None);
    }

    let _ = std::fs::remove_dir_all(&dir);
}
