//! Dual-backend native tests for ZIL-0.10 Section 5.5:
//! pre-imported `Some(v)` / `None` constructors & patterns, shadowing diagnostics,
//! custom `E.None` qualification, and payload-less enum `E.A` vs `E.A()` vs `E.A(())` vs `E.Zero()`.

use std::path::{Path, PathBuf};
use std::process::Command;
use zil_base::ResultCategory;
use zil_driver::{
    CodegenOptions, CompilationSession, CompileOptions, NativeBackend, Optimization, Stage,
};

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("zil-final-opt-enum-{tag}-{}", std::process::id()));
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
fn preimported_some_none_and_unit_enum_patterns_native() {
    let dir = temp_dir("pos");
    let src = r#"
enum Custom {
    None,
    A,
    Zero(),
    UnitPayload(()),
    Val(i32),
}

fn main() -> i32 {
    // 1. Pre-imported `Some(v)` and `None`: `Some(42)` MUST NOT match `None`!
    let a: i32? = Some(42);
    let b: i32? = None;
    let r1 = a match {
        None => 99,
        Some(v) => v,
    }; // 42
    let r2 = b match {
        Some(v) => v,
        None => 3,
    }; // 3

    // 2. Qualified `Option.Some`, `Option.None` (without parens!), `v?`, `v^?`, `v~?` all preserved!
    var c: i32? = Option.Some(5);
    let r3 = c match {
        v~? => {
            v += 2;
            v.*
        }
        Option.None => 0,
    }; // 7
    let r4 = c match {
        v^? => v.*,
        None => 0,
    }; // 7
    let d: i32? = Option.None;
    let r5 = d match {
        v? => v,
        Option.None => 4,
    }; // 4

    // 3. `let x:i32??=None;` with pre-imported `None`!
    let nested:i32??=None;
    let r6 = nested match {
        None => 1,
        Some(None) => 2,
        Some(Some(_)) => 3,
    }; // 1

    // 4. Custom `Custom.None`, unit `Custom.A` (both `Custom.A` and compatible `Custom.A()`),
    //    explicit 0-tuple `Custom.Zero()`, and 1-field unit payload `Custom.UnitPayload(())`!
    let c0 = Custom.None;
    let c1 = Custom.A;
    let c2 = Custom.A();
    let c3 = Custom.Zero();
    let c4 = Custom.UnitPayload(());
    let c5 = Custom.Val(6);

    let s0 = c0 match {
        Custom.None => 1,
        _ => 0,
    };
    let s1 = c1 match {
        Custom.A => 2,
        _ => 0,
    };
    let s2 = c2 match {
        Custom.A() => 3,
        _ => 0,
    };
    let s3 = c3 match {
        Custom.Zero() => 4,
        _ => 0,
    };
    let s4 = c4 match {
        Custom.UnitPayload(()) => 5,
        _ => 0,
    };
    let s5 = c5 match {
        Custom.Val(n) => n,
        _ => 0,
    };

    // Total: r1(42)+r2(3)+r3(7)+r4(7)+r5(4)+r6(1) + s0(1)+s1(2)+s2(3)+s3(4)+s4(5)+s5(6) = 64 + 21 = 85
    r1 + r2 + r3 + r4 + r5 + r6 + s0 + s1 + s2 + s3 + s4 + s5
}
"#;
    assert_eq!(build_and_run(&dir, "pos_opt_enum", src), 85);
}

#[test]
fn some_none_shadowing_and_zero_tuple_distinction_rejections() {
    let dir = temp_dir("neg");

    // 1. `let None = opt;` is refutable (NOT a wildcard variable binding!).
    let diags = check_rejected(
        &dir,
        "neg_let_none_refutable",
        "fn main() -> i32 { let opt: i32? = Some(1); let None = opt; 0 }\n",
    );
    assert!(
        diags.iter().any(|d| d.code == "E-PATTERN-REFUTABLE"),
        "{diags:?}"
    );

    // 2. `let Some = 1;` is rejected (conflicts with pre-imported `Some`).
    let diags = check_rejected(
        &dir,
        "neg_let_some_shadow",
        "fn main() -> i32 { let Some = 1; 0 }\n",
    );
    assert!(
        diags.iter().any(|d| d.code == "E-NAME-DUPLICATE"),
        "{diags:?}"
    );

    // 3. Function param named `None` is rejected.
    let diags = check_rejected(
        &dir,
        "neg_param_none_shadow",
        "fn f(None: i32) -> i32 => 0;\nfn main() -> i32 => 0;\n",
    );
    assert!(
        diags.iter().any(|d| d.code == "E-NAME-DUPLICATE"),
        "{diags:?}"
    );

    // 4. Top-level item named `None` or `Some` is rejected.
    let diags = check_rejected(
        &dir,
        "neg_item_none_shadow",
        "struct None {}\nfn main() -> i32 => 0;\n",
    );
    assert!(
        diags.iter().any(|d| d.code == "E-NAME-DUPLICATE"),
        "{diags:?}"
    );

    // 5. Explicit 0-tuple variant `Zero()` cannot be constructed or matched as bare `E.Zero`.
    let diags = check_rejected(
        &dir,
        "neg_zero_tuple_bare_ctor",
        "enum E { Zero(), }\nfn main() -> i32 { let _ = E.Zero; 0 }\n",
    );
    assert!(diags.iter().any(|d| d.code == "E-ENUM-ARITY"), "{diags:?}");

    let diags = check_rejected(
        &dir,
        "neg_zero_tuple_bare_pat",
        "enum E { Zero(), }\nfn main() -> i32 { let e = E.Zero(); e match { E.Zero => 1 } }\n",
    );
    assert!(diags.iter().any(|d| d.code == "E-MATCH-ARITY"), "{diags:?}");

    // 6. 1-field unit payload `U(())` cannot match bare `E.U` or `E.U()`.
    let diags = check_rejected(
        &dir,
        "neg_unit_payload_bare_pat",
        "enum E { U(()), }\nfn main() -> i32 { let e = E.U(()); e match { E.U => 1 } }\n",
    );
    assert!(diags.iter().any(|d| d.code == "E-MATCH-ARITY"), "{diags:?}");
}
