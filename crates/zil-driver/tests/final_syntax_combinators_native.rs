use std::path::{Path, PathBuf};
use std::process::Command;

use zil_base::ResultCategory;
use zil_driver::{
    CodegenOptions, CompilationSession, CompileOptions, NativeBackend, Optimization, Stage,
};

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("zil-final-comb-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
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
    let entry = dir.join(format!("{tag}.zil"));
    std::fs::write(&entry, src).expect("write source");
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
            "[{tag}/{label}] expected compile success, got {:?}: {:#?}",
            report.status,
            report.diagnostics
        );
        assert_eq!(report.verification_runs, 1);
        let output = Command::new(&out).output().expect("run binary");
        assert!(
            output.status.success() || output.status.code().is_some(),
            "[{tag}/{label}] terminated by signal: {:?}\nstderr: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
        let code = output.status.code().unwrap();
        if let Some(prev) = exit_code {
            assert_eq!(prev, code, "[{tag}/{label}] exit mismatch across configs");
        }
        exit_code = Some(code);
    }
    exit_code.unwrap()
}

fn check_rejected(dir: &Path, name: &str, source: &str) -> Vec<zil_base::Diagnostic> {
    let entry = dir.join(format!("{name}.zil"));
    std::fs::write(&entry, source).expect("write source");
    let mut session = CompilationSession::new();
    let report = session.compile_path(
        &entry,
        &CompileOptions {
            stop_after: Stage::Verify,
            ..CompileOptions::default()
        },
    );
    assert_ne!(
        report.status,
        ResultCategory::Success,
        "{name} should have been rejected but compiled cleanly"
    );
    report.diagnostics
}

#[test]
fn option_and_error_union_combinators_native() {
    let src = r#"
enum ErrA { Bad(i32) }
enum ErrB { Wrapped(i32) }

struct Boxed {
    v: i32,
}

fn inc(x: i32) -> i32 => x + 1;

fn make_err(counter: i32~) -> ErrA {
    counter += 1;
    ErrA.Bad(counter.*)
}

fn test_option_combinators() -> i32 {
    var eager_count = 0;
    var lazy_count = 0;

    // 1. map preserves layer vs and_then flattens
    let opt1: i32? = Some(10);
    let nested: i32?? = opt1.map((x) => Some(x + 2));
    let flat_from_nested: i32? = nested.flatten();
    let chained: i32? = flat_from_nested.and_then((x) => if x > 5 { Some(x * 2) } else { None });
    let mapped_fn: i32? = chained.map(inc); // Some(25)

    // 2. ok_or (eager) vs ok_or_else (lazy)
    let none_i: i32? = None;
    let r_eager: i32!ErrA = Some(7).ok_or(make_err(eager_count~));
    let r_lazy_some: i32!ErrA = Some(7).ok_or_else(() => make_err(lazy_count~));
    let r_lazy_none: i32!ErrA = none_i.ok_or_else(() => make_err(lazy_count~));

    // eager_count == 1 (evaluated even on Some); lazy_count == 1 (only on None)
    var score = 0;
    if eager_count == 1 && lazy_count == 1 {
        score += 10;
    }
    if r_eager.is_ok() && r_lazy_some.is_ok() && r_lazy_none.is_err() {
        score += 10;
    }

    // 3. or_else is lazy
    var or_calls = 0;
    let keep = Some(4).or_else(() => { or_calls += 1; Some(99) });
    let none_i2: i32? = None;
    let recover = none_i2.or_else(() => { or_calls += 1; Some(6) });
    if or_calls == 1 && keep.unwrap() == 4 && recover.unwrap() == 6 {
        score += 10;
    }

    // 4. as_ref & as_mut preserve storage and allow mutation without moving
    var slot: Boxed? = Some(Boxed { v: 15 });
    let ref_v = slot.as_ref().map((b) => b.v).unwrap_or(0);
    let mut_opt = slot.as_mut();
    mut_opt match {
        Some(b) => { b.v += 5; },
        None => {},
    };
    let after_v = slot.as_ref().map((b) => b.v).unwrap_or(0);
    if ref_v == 15 && after_v == 20 {
        score += 10;
    }

    // 5. filter takes T^ and skips predicate on None
    var pred_calls = 0;
    let kept = Some(8).filter((x) => { pred_calls += 1; x > 5 });
    let dropped = Some(2).filter((x) => { pred_calls += 1; x > 5 });
    let none_i3: i32? = None;
    let none_filt = none_i3.filter((x) => { pred_calls += 1; x > 5 });
    if pred_calls == 2 && kept.unwrap_or(0) == 8 && dropped.is_none() && none_filt.is_none() {
        score += 10;
    }

    // 6. Option.transpose: (T!E)? -> (T?)!E
    let o_ok: (i32!ErrA)? = Some(.ok(3));
    let o_err: (i32!ErrA)? = Some(.err(ErrA.Bad(9)));
    let o_none: (i32!ErrA)? = None;
    let t1: (i32?)!ErrA = o_ok.transpose();
    let t2: (i32?)!ErrA = o_err.transpose();
    let t3: (i32?)!ErrA = o_none.transpose();
    if t1.unwrap().unwrap() == 3 && t2.is_err() && t3.unwrap().is_none() {
        score += 10;
    }

    // 7. Single-use consuming `Fn` closure accepted
    let own = Boxed { v: 7 };
    let once_cb = move (x: i32) -> i32 => x + own.v;
    let once_res = Some(3).map(once_cb);
    if once_res.unwrap() == 10 {
        score += 5;
    }

    score + mapped_fn.unwrap() // 65 + 25 = 90
}

fn test_error_union_combinators() -> i32 {
    var score = 0;

    // 1. map (preserves layer) vs and_then
    let r0: i32!ErrA = .ok(5);
    let r_nested: (i32!ErrA)!ErrA = r0.map((x) => .ok(x + 1));
    let r_flat: i32!ErrA = r_nested.flatten();
    let r_chain: i32!ErrA = r_flat.and_then((x) => if x == 6 { .ok(x * 3) } else { .err(ErrA.Bad(0)) });
    if r_chain.unwrap() == 18 {
        score += 10;
    }

    // 2. map_err & or_else (lazy on ok)
    var err_calls = 0;
    let ok12: i32!ErrA = .ok(12);
    let ok_skip: i32!ErrB = ok12.map_err((e) => {
        err_calls += 1;
        e match { ErrA.Bad(n) => ErrB.Wrapped(n) }
    });
    let err4: i32!ErrA = .err(ErrA.Bad(4));
    let err_mapped: i32!ErrB = err4.map_err((e) => {
        err_calls += 1;
        e match { ErrA.Bad(n) => ErrB.Wrapped(n + 1) }
    });
    let recovered: i32!ErrB = err_mapped.or_else((e) => e match {
        ErrB.Wrapped(n) => .ok(n * 2),
    });
    if err_calls == 1 && ok_skip.unwrap() == 12 && recovered.unwrap() == 10 {
        score += 10;
    }

    // 3. as_ref & as_mut on ErrorUnion
    var res_slot: Boxed!ErrA = .ok(Boxed { v: 4 });
    let r_read = res_slot.as_ref().map((b) => b.v).unwrap_or(0);
    res_slot.as_mut() match {
        .ok(b) => { b.v += 6; },
        .err(_) => {},
    };
    let r_after = res_slot.as_ref().map((b) => b.v).unwrap_or(0);
    if r_read == 4 && r_after == 10 {
        score += 10;
    }

    // 4. ok() and err()
    let r_ok7: i32!ErrA = .ok(7);
    let r_err3: i32!ErrA = .err(ErrA.Bad(3));
    let r_err3b: i32!ErrA = .err(ErrA.Bad(3));
    let r_ok7b: i32!ErrA = .ok(7);
    let ok_opt: i32? = r_ok7.ok();
    let err_opt: ErrA? = r_err3.err();
    let none_ok: i32? = r_err3b.ok();
    let none_err: ErrA? = r_ok7b.err();
    if ok_opt.unwrap() == 7 && err_opt.is_some() && none_ok.is_none() && none_err.is_none() {
        score += 10;
    }

    // 5. ErrorUnion.transpose: T?!E -> (T!E)?
    let e_some: (i32?)!ErrA = .ok(Some(11));
    let e_none: (i32?)!ErrA = .ok(None);
    let e_fail: (i32?)!ErrA = .err(ErrA.Bad(2));
    let tr1: (i32!ErrA)? = e_some.transpose();
    let tr2: (i32!ErrA)? = e_none.transpose();
    let tr3: (i32!ErrA)? = e_fail.transpose();
    if tr1.unwrap().unwrap() == 11 && tr2.is_none() && tr3.unwrap().is_err() {
        score += 10;
    }

    score // 50
}

fn main() -> i32 {
    test_option_combinators() + test_error_union_combinators() // 90 + 50 = 140
}
"#;
    let dir = temp_dir("all_combinators");
    let code = build_and_run(&dir, "all_combinators", src);
    assert_eq!(code, 140);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn option_and_error_union_combinator_rejections() {
    let dir = temp_dir("rejections");

    // 1. Option.as_mut on immutable let binding
    let d1 = check_rejected(
        &dir,
        "opt_as_mut_immutable",
        "fn main() -> i32 { let o: i32? = Some(1); let _ = o.as_mut(); 0 }",
    );
    assert!(
        d1.iter().any(|d| d.code == "E-ASSIGN-IMMUTABLE"),
        "expected E-ASSIGN-IMMUTABLE, got: {d1:#?}"
    );

    // 2. Option.as_mut through shared ref
    let d2 = check_rejected(
        &dir,
        "opt_as_mut_shared_ref",
        "fn f(o: (i32?)^) { let _ = o.as_mut(); } fn main() -> i32 { 0 }",
    );
    assert!(
        d2.iter().any(|d| d.code == "E-ASSIGN-IMMUTABLE"),
        "expected E-ASSIGN-IMMUTABLE, got: {d2:#?}"
    );

    // 3. ErrorUnion.as_mut on immutable let binding
    let d3 = check_rejected(
        &dir,
        "err_as_mut_immutable",
        "enum E { Fail } fn main() -> i32 { let r: i32!E = .ok(1); _ = r.as_mut(); 0 }",
    );
    assert!(
        d3.iter().any(|d| d.code == "E-ASSIGN-IMMUTABLE"),
        "expected E-ASSIGN-IMMUTABLE, got: {d3:#?}"
    );

    // 4. ErrorUnion.as_mut through shared ref
    let d4 = check_rejected(
        &dir,
        "err_as_mut_shared_ref",
        "enum E { Fail } fn f(r: (i32!E)^) { _ = r.as_mut(); } fn main() -> i32 { 0 }",
    );
    assert!(
        d4.iter().any(|d| d.code == "E-ASSIGN-IMMUTABLE"),
        "expected E-ASSIGN-IMMUTABLE, got: {d4:#?}"
    );

    // 5. Option.and_then callback returning non-Option
    let d5 = check_rejected(
        &dir,
        "opt_and_then_non_option",
        "fn main() -> i32 { let _ = Some(1).and_then((x) => x + 1); 0 }",
    );
    assert!(
        d5.iter().any(|d| d.code == "E-TYPE-MISMATCH"),
        "expected E-TYPE-MISMATCH, got: {d5:#?}"
    );

    // 6. ErrorUnion.and_then callback returning mismatched error type
    let d6 = check_rejected(
        &dir,
        "err_and_then_mismatch",
        "enum A { X } enum B { Y } fn mk_b(x: i32) -> i32!B { .err(B.Y) } fn main() -> i32 { let r: i32!A = .ok(1); _ = r.and_then(mk_b); 0 }",
    );
    assert!(
        d6.iter().any(|d| d.code == "E-TYPE-MISMATCH"),
        "expected E-TYPE-MISMATCH, got: {d6:#?}"
    );

    // 7. Option.flatten on non-nested Option
    let d7 = check_rejected(
        &dir,
        "opt_flatten_non_nested",
        "fn main() -> i32 { let _ = Some(1).flatten(); 0 }",
    );
    assert!(
        d7.iter().any(|d| d.code == "E-TYPE-MISMATCH"),
        "expected E-TYPE-MISMATCH, got: {d7:#?}"
    );

    // 8. ErrorUnion.transpose on non-Option payload
    let d8 = check_rejected(
        &dir,
        "err_transpose_non_option",
        "enum E { Fail } fn main() -> i32 { let r: i32!E = .ok(1); let _ = r.transpose(); 0 }",
    );
    assert!(
        d8.iter().any(|d| d.code == "E-TYPE-MISMATCH"),
        "expected E-TYPE-MISMATCH, got: {d8:#?}"
    );

    // 9. Option.as_ref reference cannot escape local storage
    let _d9 = check_rejected(
        &dir,
        "opt_as_ref_escape",
        "fn bad() -> (i32^)? { let o: i32? = Some(1); o.as_ref() } fn main() -> i32 { 0 }",
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn consuming_fn_closures_and_untaken_drop_counts_native() {
    let dir = temp_dir("combinators_fn_once_drops");

    let src = r#"
struct Guard {
    id: i32,
    counter: i32~&,
}

impl Drop for Guard {
    fn drop(self: Self~) {
        trust {
            self.counter.* += self.id;
        }
    }
}

fn consume(g: Guard) -> i32 => g.id;

fn main() -> i32 {
    var drops = 0;
    let ptr = drops.~&;

    // 1. Taken `Some(1).map(f)` moves captured `Guard` into `consume(g)` and drops once.
    let g1 = Guard { id: 4, counter: ptr };
    let f1 = move (x: i32) -> i32 => consume(g1) + x;
    let r1 = Some(1).map(f1) ?? 0; // 5, drops == 4
    let d1 = drops;

    // 2. Untaken `None.map(f)` MUST drop the uncalled consuming closure's captured `Guard` once!
    let g2 = Guard { id: 10, counter: ptr };
    let f2 = move (x: i32) -> i32 => consume(g2) + x;
    let none_i: i32? = None;
    let r2 = none_i.map(f2) ?? 99; // 99, drops == 14
    let d2 = drops;

    // 3. Untaken `Some(7).or_else(f)` MUST drop captured `Guard` once!
    let g3 = Guard { id: 8, counter: ptr };
    let f3 = move () -> i32? => Some(consume(g3));
    let r3 = Some(7).or_else(f3) ?? 0; // 7, drops == 22
    let d3 = drops;

    // 4. Untaken `Some(7).ok_or_else(f)` MUST drop captured `Guard` once!
    let g4 = Guard { id: 20, counter: ptr };
    let f4 = move () -> i32 => consume(g4);
    let r4 = Some(7).ok_or_else(f4) ?? 0; // 7, drops == 42
    let d4 = drops;

    if r1 == 5 && d1 == 4 && r2 == 99 && d2 == 14 && r3 == 7 && d3 == 22 && r4 == 7 && d4 == 42 {
        42
    } else {
        1
    }
}
"#;
    assert_eq!(build_and_run(&dir, "pos_combinators_fn_once", src), 42);
    let _ = std::fs::remove_dir_all(&dir);
}
