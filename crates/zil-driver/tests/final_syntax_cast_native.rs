//! End-to-end dual-backend (`clang-o0`, `clang-o2`, and `llvmapi-o0`/`llvmapi-o2` when enabled),
//! CT `#(...)`, `zil-interp`, independent `zil-check`, and canonical printer preservation tests
//! for the `:>` checked numeric cast suffix (ZIL 0.10 Section 3.3–3.4).

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use zil_base::{FileId, ModuleId, Phase, ResultCategory, SourceUnit};
use zil_driver::{
    CodegenOptions, CompilationSession, CompileOptions, NativeBackend, Optimization, Stage,
};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("zil-010-cast-{name}-{}", std::process::id()));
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
        assert_eq!(report.verification_runs, 1);
        let output = Command::new(&exe)
            .stdin(Stdio::null())
            .output()
            .unwrap_or_else(|e| panic!("[{tag}/{label}] run failed: {e}"));
        let code = output.status.code().unwrap_or(-1);
        if let Some(prev) = expected_code {
            assert_eq!(code, prev, "[{tag}/{label}] exit code diverged");
        } else {
            expected_code = Some(code);
        }
    }
    expected_code.expect("at least one backend")
}

fn build_and_expect_trap_dual(dir: &Path, tag: &str, src: &str) {
    let entry = write_source(dir, &format!("{tag}.zil"), src);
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
            "[{tag}/{label}] expected build success before runtime trap: {:?}",
            report.diagnostics
        );
        let output = Command::new(&exe)
            .stdin(Stdio::null())
            .output()
            .unwrap_or_else(|e| panic!("[{tag}/{label}] run failed: {e}"));
        assert!(
            !output.status.success(),
            "[{tag}/{label}] expected runtime trap on invalid checked numeric cast, got exit 0"
        );
    }
}

fn assert_rejected(dir: &Path, tag: &str, src: &str, phase: Option<Phase>, code_prefix: &str) {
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
    if let Some(p) = phase {
        assert_eq!(
            report.phase, p,
            "[{tag}] wrong phase: {:?}",
            report.diagnostics
        );
    }
    assert!(
        report
            .diagnostics
            .iter()
            .any(|d| d.code.starts_with(code_prefix)),
        "[{tag}] expected code `{code_prefix}`, got {:?}",
        report.diagnostics
    );
}

#[test]
fn numeric_cast_precedence_chains_ct_interp_and_native_consistency() {
    let dir = temp_dir("cast-pos");

    let src = r#"
struct Err {}
struct BoxNum { n: i32, }

trait Tag {
    fn tag(self) -> i32;
}
impl Tag for u8 {
    fn tag(self) -> i32 => self:>i32 + 100;
}

fn get_ok() -> i16!Err => 12i16;
fn id_i64(v: i64) -> i64 => v;

const CT_CAST: i64 = #(10i32 + 32i16:>i32):>i64;
const CT_FLOAT: i32 = #(42.0f64:>i32);

fn main() -> i32 {
    // 1. Precedence: `a + b:>i64` == `a + i64(b)` and `(a + b):>i64`
    let a64: i64 = 100i64;
    let b32: i32 = 23i32;
    let p1 = a64 + b32:>i64;
    let p2 = (10i32 + b32):>i64;

    // 2. Prefix unary `-`: `-x:>i32` == `-(i32(x))` (works on u8!), `(-y):>i32` converts negated y
    let xu8: u8 = 5u8;
    let neg_after = -xu8:>i32;
    let yi16: i16 = 5i16;
    let neg_before = (-yi16):>i32;

    // 3. Chained postfix: `get()!:>i64`, `x:>i32:>f64`, `x:>u8.tag()`, comparisons & bitwise
    let from_try = (fn_try() match { .ok(v) => v, .err(_) => 0i64, });
    let f64_v = xu8:>i32:>f64;
    let meth_v = 7i32:>u8.tag();
    let cmp_ok = xu8:>i32 < 10i32;
    let bit_v = xu8:>i32 | 0x10i32;

    // 4. Conditional chain short-circuiting: `a?.n:>u8` skips cast on None!
    let none_box: BoxNum? = Option.None;
    let some_box: BoxNum? = Option.Some(BoxNum { n: 25i32 });
    let sc_none: u8? = none_box?.n:>u8;
    let sc_some: u8? = some_box?.n:>u8;
    let sc_ok = sc_none.is_none() && (sc_some ?? 0u8) == 25u8;

    // 5. Pipeline precedence: `a + b |> i64` converts the whole sum
    let pipe_sum = 20i32 + 22i32 |> i64;
    let pipe_ok = pipe_sum == id_i64(42i64);

    // 6. Single evaluation of operand
    var evals = 0;
    let once = { evals += 1; 9i16 }:>i64;

    // 7. Borrow auto-read: `p:>i64` works on `i32^` and `i32~`, and `q` remains usable!
    var v = 15i32;
    let pr = v^;
    let c_ref = pr:>i64;
    let qr = v~;
    let c_mut = qr:>i64;
    qr += 1;

    // 8. Rounding parity: `16777217i32:>f32` matches `f32(16777217i32)`
    let round_ok = (16777217i32:>f32) == f32(16777217i32);

    if CT_CAST == 42i64
        && CT_FLOAT == 42i32
        && p1 == 123i64
        && p2 == 33i64
        && neg_after == -5i32
        && neg_before == -5i32
        && from_try == 12i64
        && f64_v == 5.0f64
        && meth_v == 107i32
        && cmp_ok
        && bit_v == 21i32
        && sc_ok
        && pipe_ok
        && evals == 1
        && once == 9i64
        && c_ref == 15i64
        && c_mut == 15i64
        && v == 16i32
        && round_ok
    {
        42
    } else {
        1
    }
}

fn fn_try() -> i64!Err {
    let v = get_ok()!:>i64;
    v
}
"#;
    assert_eq!(build_and_run_dual(&dir, "pos_numeric_cast_full", src), 42);

    // Source form preservation: printer keeps `x:>i64`, `i64(x)`, and `x |> i64` distinct!
    let forms_src = "fn f(x: i32) -> i64 {\n    let a = x:>i64;\n    let b = i64(x);\n    let c = x |> i64;\n    a + b + c\n}\n";
    let unit = SourceUnit::new(FileId(0), ModuleId(0), "forms.zil", forms_src);
    let parsed = zil_syntax::parse(&unit);
    assert!(parsed.is_ok(), "{:?}", parsed.diagnostics);
    let printed = zil_syntax::print::print_module(&parsed.module);
    assert!(printed.contains("x:>i64"), "printed:\n{printed}");
    assert!(printed.contains("i64(x)"), "printed:\n{printed}");
    assert!(printed.contains("x |> i64"), "printed:\n{printed}");
}

#[test]
fn numeric_cast_checked_traps_and_static_rejections() {
    let dir = temp_dir("cast-neg");

    // Runtime checked traps (every case returns 0 if it fails to trap):
    build_and_expect_trap_dual(
        &dir,
        "trap_neg_to_unsigned",
        "fn main() -> i32 { var x: i32 = -1; let _ = x:>u32; 0 }\n",
    );
    build_and_expect_trap_dual(
        &dir,
        "trap_u32_to_i32_overflow",
        "fn main() -> i32 { var x: u32 = 3000000000u32; let _ = x:>i32; 0 }\n",
    );
    build_and_expect_trap_dual(
        &dir,
        "trap_int_overflow",
        "fn main() -> i32 { var x: i32 = 300; let _ = x:>u8; 0 }\n",
    );
    build_and_expect_trap_dual(
        &dir,
        "trap_float_fractional",
        "fn main() -> i32 { var x: f64 = 1.5; let _ = x:>i32; 0 }\n",
    );
    build_and_expect_trap_dual(
        &dir,
        "trap_float_nan",
        "fn main() -> i32 { var z: f64 = 0.0; let nan = z / z; let _ = nan:>i32; 0 }\n",
    );
    build_and_expect_trap_dual(
        &dir,
        "trap_float_inf_to_int",
        "fn main() -> i32 { var z: f64 = 0.0; let inf = 1.0 / z; let _ = inf:>i32; 0 }\n",
    );
    build_and_expect_trap_dual(
        &dir,
        "trap_f64_to_f32_overflow",
        "fn main() -> i32 { var x: f64 = 1.0e100; let _ = x:>f32; 0 }\n",
    );

    // Compile-time `#(...)` checked rejection on invalid cast:
    assert_rejected(
        &dir,
        "ct_neg_to_unsigned",
        "fn main() -> i32 { let _ = #((-1i32):>u32); 0 }\n",
        None,
        "E-",
    );
    assert_rejected(
        &dir,
        "ct_float_frac_to_int",
        "fn main() -> i32 { let _ = #(1.5f64:>i32); 0 }\n",
        None,
        "E-",
    );

    // Static rejections (each compiled independently):
    // 1. `(a?.n):>u8` ends the chain at `)` and MUST NOT auto-unwrap `Option`!
    assert_rejected(
        &dir,
        "neg_parenthesized_opt_cast",
        "struct B { n: i32, }\nfn main() -> i32 { let a: B? = Option.Some(B { n: 1 }); let _ = (a?.n):>u8; 0 }\n",
        Some(Phase::Types),
        "E-",
    );
    // 2. `a |> i64 + b` must NOT silently parse as `i64(a) + b`!
    assert_rejected(
        &dir,
        "neg_pipe_plus_precedence",
        "fn main() -> i32 { let a: i32 = 1; let b: i64 = 2i64; let _ = a |> i64 + b; 0 }\n",
        None,
        "E-",
    );
    // 3. Non-numeric / non-single targets rejected at parse:
    for (tag, src) in [
        ("neg_cast_bool", "fn main() -> i32 { let _ = 1:>bool; 0 }\n"),
        (
            "neg_cast_struct",
            "struct S {}\nfn main() -> i32 { let _ = 1:>S; 0 }\n",
        ),
        (
            "neg_cast_generic",
            "fn main() -> i32 { let _ = 1:>Vec<u8>; 0 }\n",
        ),
        (
            "neg_cast_ptr",
            "fn main() -> i32 { let x = 1; let r = x.^&; let _ = r:>usize; 0 }\n",
        ),
    ] {
        assert_rejected(&dir, tag, src, None, "E-");
    }
}
