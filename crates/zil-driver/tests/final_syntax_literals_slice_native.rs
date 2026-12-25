//! Dual-backend native tests for ZIL-0.10 Section 6.1–6.2:
//! `[v; N]` repeat array literals (single eval even when N == 0, Copy check, nesting, capacity),
//! `b'A'` / `b'\n'` / `b'\xFF'` u8 byte character literals,
//! unified indexing & slicing (`a[i ?? 0]`, `a?[i ?? 0]`, `a[lo..=hi]^`, `a?[lo..hi]^`, `a?[lo..=hi]^`),
//! pre-increment inclusive bounds check, and `.get` / `.get_mut` on arrays, slices, and Vec.

use std::path::{Path, PathBuf};
use std::process::Command;
use zil_base::{Phase, ResultCategory};
use zil_driver::{
    CodegenOptions, CompilationSession, CompileOptions, NativeBackend, Optimization, Stage,
};

fn temp_dir(tag: &str) -> PathBuf {
    let dir =
        std::env::temp_dir().join(format!("zil-final-lit-slice-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn write_source(dir: &Path, name: &str, src: &str) -> PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, src).expect("write source");
    p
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

fn build_and_run(dir: &Path, tag: &str, src: &str) -> i32 {
    let entry = write_source(dir, &format!("{tag}.zil"), src);
    let mut exit_code = None;
    for (label, backend, opt) in dual_configs() {
        let out = dir.join(format!("{tag}_{label}{}", std::env::consts::EXE_SUFFIX));
        let mut session = CompilationSession::new();
        let report = session.compile_path(
            &entry,
            &CompileOptions {
                stop_after: Stage::Build,
                output: Some(out.clone()),
                backend,
                optimization: opt,
                codegen: CodegenOptions { units: 1, jobs: 1 },
                ..CompileOptions::default()
            },
        );
        assert_eq!(
            report.status,
            ResultCategory::Success,
            "[{tag}/{label}] expected compile success, got {:?}: {:?}",
            report.status,
            report.diagnostics
        );
        assert_eq!(report.verification_runs, 1);
        let output = Command::new(&out).output().expect("run binary");
        let code = output.status.code().unwrap_or(-1);
        if let Some(prev) = exit_code {
            assert_eq!(prev, code, "[{tag}/{label}] exit code mismatch");
        } else {
            exit_code = Some(code);
        }
    }
    exit_code.unwrap()
}

fn build_and_expect_trap(dir: &Path, tag: &str, src: &str) {
    let entry = write_source(dir, &format!("{tag}.zil"), src);
    for (label, backend, opt) in dual_configs() {
        let out = dir.join(format!("{tag}_{label}{}", std::env::consts::EXE_SUFFIX));
        let mut session = CompilationSession::new();
        let report = session.compile_path(
            &entry,
            &CompileOptions {
                stop_after: Stage::Build,
                output: Some(out.clone()),
                backend,
                optimization: opt,
                codegen: CodegenOptions { units: 1, jobs: 1 },
                ..CompileOptions::default()
            },
        );
        assert_eq!(
            report.status,
            ResultCategory::Success,
            "[{tag}/{label}] expected compile success for trap test, got {:?}: {:?}",
            report.status,
            report.diagnostics
        );
        let output = Command::new(&out).output().expect("run binary");
        assert!(
            !output.status.success(),
            "[{tag}/{label}] expected runtime bounds trap, got exit {:?}",
            output.status.code()
        );
    }
}

fn check_rejected(dir: &Path, tag: &str, src: &str) -> Vec<zil_base::Diagnostic> {
    let entry = write_source(dir, &format!("{tag}.zil"), src);
    let mut session = CompilationSession::new();
    let report = session.compile_path(
        &entry,
        &CompileOptions {
            stop_after: Stage::Verify,
            ..CompileOptions::default()
        },
    );
    assert!(
        matches!(
            report.status,
            ResultCategory::SafeReject | ResultCategory::Unsupported
        ),
        "[{tag}] expected rejection, got {:?}: {:?}",
        report.status,
        report.diagnostics
    );
    report.diagnostics
}

#[test]
fn repeat_array_byte_char_unified_slice_and_get_native() {
    let dir = temp_dir("pos");
    let src = r#"
fn next_val(c: i32~) -> i32 {
    c += 1;
    c.* * 10
}

fn main() -> i32 {
    // 1. `[v; N]` evaluates `v` strictly ONCE (even when N == 0!) and supports nested `[ [0; 2]; 3 ]`.
    var calls = 0;
    let rep = [next_val(calls~); 3]; // calls=1, rep=[10, 10, 10]
    let zero_rep = [next_val(calls~); 0]; // calls=2, zero_rep=[] (len 0)
    let grid: [[i32; 2]; 2] = [[3; 2]; 2];
    let rep_sum = rep[0] + rep[2] + grid[1][1] + (zero_rep.len():>i32); // 10 + 10 + 3 + 0 = 23

    // 2. `b'A'`, `b'\n'`, `b'\xFF'` u8 byte literals (expressions & patterns).
    let b1: u8 = b'A';      // 65
    let b2: u8 = b'\n';     // 10
    let b3: u8 = b'\xFF';   // 255
    let b_ok = b1 match {
        b'A' => 1,
        _ => 0,
    };
    let b_sum = if b1 == 65u8 && b2 == 10u8 && b3 == 255u8 { b_ok } else { 0 }; // 1

    // 3. Unified indexing & slicing: `a[i ?? 0]`, `a?[i ?? 0]`, `a[lo..=hi]^`, `a?[lo..hi]^`, `a?[lo..=hi]^`.
    var arr = [1, 2, 3, 4, 5];
    let idx_none: usize? = None;
    let idx_some: usize? = Some(2usize);
    let i1 = arr[idx_none ?? 1usize]; // 2
    let opt_arr: [i32; 5]? = Some(arr);
    let i2 = opt_arr?[idx_some ?? 0usize] ?? 0; // 3
    let sl_inc = arr[1usize..=3usize]^; // [2, 3, 4] -> len 3, sum 9
    let sl_opt = opt_arr?[0usize..2usize]^; // Some([1, 2])
    let sl_opt_inc = opt_arr?[2usize..=4usize]^; // Some([3, 4, 5])
    let sl_sum = sl_inc[0] + sl_inc[2]
        + (sl_opt match { Some(s) => s[0] + s[1], None => 0 })
        + (sl_opt_inc match { Some(s) => s[0] + s[2], None => 0 }); // (2+4) + (1+2) + (3+5) = 6 + 3 + 8 = 17

    // 4. `.get` and `.get_mut` on arrays, slices, and Vec!
    if let Some(slot) = arr.get_mut(0usize) {
        slot += 10; // arr[0] becomes 11
    }
    let a_hit = arr.get(0usize) match { Some(r) => r.*, None => 0 }; // 11
    let a_miss = arr.get(99usize) match { Some(r) => r.*, None => 4 }; // 4
    let sl_ref = arr[0usize..=1usize]^;
    let s_hit = sl_ref.get(1usize) match { Some(r) => r.*, None => 0 }; // 2
    let s_miss = sl_ref.get(5usize) match { Some(r) => r.*, None => 3 }; // 3

    var v: Vec<i32> = Vec.new();
    v.push(7);
    v.push(8);
    if let Some(vr) = v.get_mut(1i64) {
        vr += 2; // v[1] becomes 10
    }
    let v_hit = v.get(1i64) match { Some(r) => r.*, None => 0 }; // 10
    let v_neg = v.get(-1i64) match { Some(r) => r.*, None => 5 }; // 5
    let v_oob = v.get(2i64) match { Some(r) => r.*, None => 6 }; // 6

    // Total:
    // calls(2) + rep_sum(23) + b_sum(1) + i1(2) + i2(3) + sl_sum(17)
    // + a_hit(11) + a_miss(4) + s_hit(2) + s_miss(3) + v_hit(10) + v_neg(5) + v_oob(6)
    // = 2 + 23 + 1 + 2 + 3 + 17 + 11 + 4 + 2 + 3 + 10 + 5 + 6 = 89
    calls + rep_sum + b_sum + i1 + i2 + sl_sum + a_hit + a_miss + s_hit + s_miss + v_hit + v_neg + v_oob
}
"#;
    assert_eq!(build_and_run(&dir, "pos_lit_slice", src), 89);
}

#[test]
fn repeat_array_byte_char_and_inclusive_slice_rejections_and_traps() {
    let dir = temp_dir("neg");

    // 1. Inclusive slice `a[0usize..=usize_max]^` checks `hi < len` BEFORE `+ 1` (traps on bounds, never overflows!).
    build_and_expect_trap(
        &dir,
        "trap_inclusive_usize_max",
        "fn main() -> i32 { let a = [1, 2, 3]; let max_u: usize = 0usize -% 1usize; let _ = a[0usize..=max_u]^; 0 }\n",
    );
    // 2. `a?[oob]` short-circuits only on receiver None, does NOT waive bounds when Some!
    build_and_expect_trap(
        &dir,
        "trap_opt_index_oob",
        "fn main() -> i32 { let a: [i32; 2]? = Some([1, 2]); let _ = a?[5usize]; 0 }\n",
    );

    // 3. Non-Copy element rejected in `[v; N]` (even when N == 0 or N == 1!).
    let diags = check_rejected(
        &dir,
        "neg_repeat_non_copy_zero",
        "struct NC { v: Vec<i32>, }\nfn main() -> i32 { let _ = [NC { v: Vec.new() }; 0]; 0 }\n",
    );
    assert!(
        diags.iter().any(|d| d.code == "E-TYPE-MISMATCH"),
        "{diags:?}"
    );

    // 4. Negative or non-CT repeat count rejected.
    let diags = check_rejected(
        &dir,
        "neg_repeat_non_ct",
        "fn main() -> i32 { let n = 3; let _ = [0; n]; 0 }\n",
    );
    assert!(
        diags.iter().any(|d| d.code == "E-ARRAY-LENGTH"),
        "{diags:?}"
    );

    // 5. Inclusive slice without upper bound `a[1..=]^` rejected at parse.
    let diags = check_rejected(
        &dir,
        "neg_inclusive_no_upper",
        "fn main() -> i32 { let a = [1, 2, 3]; let _ = a[1usize..=]^; 0 }\n",
    );
    assert!(diags.iter().any(|d| d.phase == Phase::Parse), "{diags:?}");

    // 6. Non-ASCII raw byte literal `b'中'` and invalid `\u{...}` rejected at lex.
    let diags = check_rejected(
        &dir,
        "neg_byte_non_ascii",
        "fn main() -> i32 { let _ = b'中'; 0 }\n",
    );
    assert!(diags.iter().any(|d| d.phase == Phase::Lex), "{diags:?}");

    let diags = check_rejected(
        &dir,
        "neg_byte_unicode_escape",
        "fn main() -> i32 { let _ = b'\\u{41}'; 0 }\n",
    );
    assert!(diags.iter().any(|d| d.phase == Phase::Lex), "{diags:?}");

    // 7. Local parameter `n` shadowing module `const n` MUST be rejected with E-ARRAY-LENGTH.
    let diags = check_rejected(
        &dir,
        "neg_repeat_shadowed_const_param",
        "const n: usize = 3;\nfn f(n: usize) -> i32 { let a = [4i32; n]; a.len():>i32 + n:>i32 }\nfn main() -> i32 => f(8usize);\n",
    );
    assert!(
        diags.iter().any(|d| d.code == "E-ARRAY-LENGTH"),
        "expected E-ARRAY-LENGTH when local param shadows module const, got: {diags:?}"
    );
}

#[test]
fn repeat_array_inference_const_generic_and_slice_eval_order_native() {
    let dir = temp_dir("repeat_infer_const_slice_order");

    let src = r#"
const N: usize = 99;

fn fill_const<#N: usize>(v: i32) -> [i32; N] { [v; N] }
fn uninstantiated_const<#N: usize>() -> [i32; N] { [4; N] }
fn side_const<#N: usize>(cnt: i32~) -> [i32; N] { [{ cnt += 1; 7 }; N] }

fn main() -> i32 {
    // 1. Unannotated integer literal in `[0; 3]` defaults to `i32` before `Copy` check.
    let a = [0; 3];
    let r1 = a.len():>i32; // 3

    // 2. Nested/tuple literal inference in `[(0, 1); 2]`.
    let pairs = [(0, 1); 2];
    let r2 = pairs[1usize].1; // 1

    // 3. Const-generic repeat array `[v; N]` shadows module `const N` and instantiates cleanly.
    let filled = fill_const.<5>(4);
    var sum = 0;
    var k = 0usize;
    while k < filled.len():>usize {
        sum += filled[k];
        k += 1usize;
    } // 20

    // 4. Const-generic zero-length repeat evaluates initializer strictly once.
    var cnt = 0;
    let z = side_const.<0>(cnt~);
    let _ = z; // cnt == 1

    // 5. Slice lower bound snapshots index before upper bound mutates it.
    let nums = [10, 20];
    var i = 0usize;
    let sl = nums[i..={ i = 1usize; 1usize }]^;
    let r5 = sl[0usize]; // 10

    // Total: 3 + 1 + 20 + 1 + 10 + 7 = 42
    if r1 == 3 && r2 == 1 && sum == 20 && cnt == 1 && r5 == 10 {
        42
    } else {
        1
    }
}
"#;
    assert_eq!(build_and_run(&dir, "pos_repeat_infer_const_slice", src), 42);
}
